//! Agentcloud sessions presented through an attached terminal in the agent's Herdr tab.
//!
//! `agentcloudctl create` owns the session and any node it provisions; `agentterm -s ID`
//! only renders that session in the tab. Input, status, waits, output, and retirement therefore
//! use the durable agentcloud verbs instead of terminal keystrokes or Herdr's harness detection.

use super::*;

/// Registry adapter and harness name for an agentcloud-backed agent.
pub(crate) const CLOUD_HARNESS: &str = "agentcloud";
/// Session drivers accepted by `agentcloudctl create --harness`.
pub(crate) const CLOUD_DRIVERS: [&str; 5] = ["native", "claude-code", "codex", "muse-code", "pi"];
/// First inputs travel as one process argument; stay well below Linux's per-argument limit.
pub(crate) const MAX_CLOUD_TEXT_BYTES: usize = 100 * 1024;
/// `agentcloudctl create` returns once the session exists; provisioning continues server-side.
const CREATE_TIMEOUT: Duration = Duration::from_secs(300);
/// Bound for one ordinary agentcloud control verb.
const CONTROL_TIMEOUT: Duration = Duration::from_secs(120);

#[cfg(not(test))]
fn control_timeout() -> Duration {
    CONTROL_TIMEOUT
}

#[cfg(test)]
thread_local! {
    /// Per-test bound, so timeout paths are exercised without waiting two minutes.
    static CONTROL_TIMEOUT_OVERRIDE: std::cell::Cell<Option<Duration>> =
        const { std::cell::Cell::new(None) };
}

#[cfg(test)]
fn control_timeout() -> Duration {
    CONTROL_TIMEOUT_OVERRIDE
        .with(std::cell::Cell::get)
        .unwrap_or(CONTROL_TIMEOUT)
}
/// Extra process allowance beyond the wait bound passed to `agentcloudctl wait`.
const WAIT_MARGIN: Duration = Duration::from_secs(60);

/// One history read's timeout: the caller's remaining deadline when it
/// carries one (#3073), never past the ordinary control timeout. A
/// journaled send keeps the ordinary timeout, as typing does.
fn history_timeout(timeout: Option<Duration>) -> Duration {
    timeout.map_or_else(control_timeout, |left| left.min(control_timeout()))
}
const MAX_NOTE_CHARS: usize = 2000;
const VALID_EFFORTS: [&str; 8] = [
    "none", "minimal", "low", "medium", "high", "xhigh", "max", "ultra",
];
/// Options that agentctl owns, or that must stay identical for every later verb it runs.
const RESERVED_CREATE_OPTIONS: [&str; 14] = [
    "--prompt",
    "--title",
    "--harness",
    "--model",
    "--effort",
    "--provision",
    "--envspec",
    "--purpose",
    "--workspace",
    "--node-id",
    "--ws-url",
    "--client-cert",
    "--client-key",
    "--as-crewmate",
];

/// Agentcloud-specific settings for `agentctl start --harness agentcloud`.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct CloudLaunch {
    /// Session driver for `agentcloudctl create --harness`; `None` keeps the server default.
    #[serde(default)]
    pub harness: Option<String>,
    /// Provision a fresh node for the session (`agentcloudctl create --provision`).
    #[serde(default)]
    pub provision: bool,
    /// Envspec the provisioned node is reserved from, which decides its checkout.
    #[serde(default)]
    pub envspec: Option<String>,
    /// Roster label for the provisioned node; requires `provision`.
    #[serde(default)]
    pub purpose: Option<String>,
    /// Absolute session working directory on the node; `None` keeps the server default.
    #[serde(default)]
    pub workspace: Option<String>,
    /// Existing node bound at creation; conflicts with `provision`.
    #[serde(default)]
    pub node_id: Option<String>,
    /// Session title for `agentcloudctl create --title`; `None` uses the agent name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Keys a newer agentctl added, kept when this record is written back (#809
    /// chat-bridge-json-forward-compat).
    #[serde(flatten)]
    pub unknown: crate::forward_compat::KeptKeys,
}

fn single_line(value: &str) -> bool {
    !value.trim().is_empty() && !value.contains(['\0', '\n', '\r'])
}

/// Placeholders that `title`, `workspace`, and `node_id` may contain; `agentctl start` expands
/// them, so one profile can name the agent, this host, and the agent's directory.
pub(crate) const CLOUD_PLACEHOLDERS: [&str; 4] = ["{name}", "{host}", "{fqdn}", "{cwd}"];

/// The values the placeholders expand to for one launch.
pub(crate) struct LaunchContext<'a> {
    /// Agent name (`{name}`).
    pub(crate) name: &'a str,
    /// Full local host name (`{fqdn}`); `{host}` is its first label. `None` when unknown.
    pub(crate) hostname: Option<&'a str>,
    /// Absolute agent working directory (`{cwd}`).
    pub(crate) cwd: &'a str,
}

/// Fixed values that check a template's shape without depending on the local host.
const SAMPLE_CONTEXT: LaunchContext<'static> = LaunchContext {
    name: "agent",
    hostname: Some("host.example"),
    cwd: "/directory",
};

fn expand_template(
    label: &str,
    field: &str,
    template: &str,
    context: &LaunchContext<'_>,
) -> Result<String> {
    let mut expanded = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(start) = rest.find('{') {
        expanded.push_str(&rest[..start]);
        let placeholder = rest[start..]
            .find('}')
            .map(|end| &rest[start..=start + end])
            .filter(|candidate| CLOUD_PLACEHOLDERS.contains(candidate))
            .ok_or_else(|| {
                fail(format!(
                    "{label} agentcloud {field} {template:?} has an unknown placeholder; use {}",
                    CLOUD_PLACEHOLDERS.join(", ")
                ))
            })?;
        let host = || {
            context.hostname.ok_or_else(|| {
                fail(format!(
                    "{label} agentcloud {field} uses {placeholder}, but the local host name is unknown"
                ))
            })
        };
        match placeholder {
            "{name}" => expanded.push_str(context.name),
            "{fqdn}" => expanded.push_str(host()?),
            "{host}" => expanded.push_str(host()?.split('.').next().unwrap_or_default()),
            _ => expanded.push_str(context.cwd),
        }
        rest = &rest[start + placeholder.len()..];
    }
    expanded.push_str(rest);
    Ok(expanded)
}

/// The local host name, as `hostname` prints it.
pub(crate) fn local_hostname() -> Option<String> {
    let mut buffer = [0u8; 256];
    // SAFETY: the buffer is valid for its full length and gethostname writes at most that much.
    let status = unsafe { libc::gethostname(buffer.as_mut_ptr().cast(), buffer.len()) };
    if status != 0 {
        return None;
    }
    let length = buffer.iter().position(|byte| *byte == 0)?;
    String::from_utf8(buffer[..length].to_vec())
        .ok()
        .filter(|name| !name.is_empty())
}

impl CloudLaunch {
    /// Refuse contradictory or malformed settings before any registry or remote state exists.
    pub(crate) fn validate(&self, label: &str) -> Result<()> {
        // Placeholders are checked by expanding fixed sample values, so a template is held to
        // exactly the rules its expansion must meet.
        self.expand(label, &SAMPLE_CONTEXT)?
            .validate_expanded(label)
    }

    /// Substitute the placeholders in `title`, `workspace`, and `node_id`.
    pub(crate) fn expand(&self, label: &str, context: &LaunchContext<'_>) -> Result<CloudLaunch> {
        let expand = |field: &str, value: &Option<String>| {
            value
                .as_deref()
                .map(|template| expand_template(label, field, template, context))
                .transpose()
        };
        Ok(CloudLaunch {
            workspace: expand("workspace", &self.workspace)?,
            node_id: expand("node_id", &self.node_id)?,
            title: expand("title", &self.title)?,
            ..self.clone()
        })
    }

    pub(super) fn validate_expanded(&self, label: &str) -> Result<()> {
        if let Some(driver) = self.harness.as_deref() {
            if !CLOUD_DRIVERS.contains(&driver) {
                return Err(fail(format!(
                    "{label} has unsupported agentcloud driver {driver:?}; use one of {}",
                    CLOUD_DRIVERS.join(", ")
                )));
            }
        }
        for (field, value) in [
            ("envspec", self.envspec.as_deref()),
            ("purpose", self.purpose.as_deref()),
            ("workspace", self.workspace.as_deref()),
            ("node_id", self.node_id.as_deref()),
            ("title", self.title.as_deref()),
        ] {
            if value.is_some_and(|value| !single_line(value)) {
                return Err(fail(format!(
                    "{label} agentcloud {field} must be a nonempty single-line string"
                )));
            }
        }
        if !self.provision && (self.envspec.is_some() || self.purpose.is_some()) {
            return Err(fail(format!(
                "{label} sets an agentcloud envspec or purpose without provision; enable provision (--provision) or remove them"
            )));
        }
        if self.provision && self.node_id.is_some() {
            return Err(fail(format!(
                "{label} cannot both provision a fresh node and bind node_id; choose one"
            )));
        }
        if self
            .workspace
            .as_deref()
            .is_some_and(|workspace| !workspace.starts_with('/'))
        {
            return Err(fail(format!(
                "{label} agentcloud workspace must be an absolute path on the session's node"
            )));
        }
        Ok(())
    }
}

/// Validate literal extra `agentcloudctl create` arguments from a profile or `--harness-arg`.
pub(crate) fn validate_create_arguments(label: &str, argv: &[String]) -> Result<()> {
    for item in argv {
        if item.is_empty() || item.contains('\0') {
            return Err(fail(format!(
                "{label} agentcloud arguments must be nonempty and contain no NUL"
            )));
        }
        let key = item.split_once('=').map_or(item.as_str(), |(key, _)| key);
        if !item.starts_with("--") || key == "--" {
            return Err(fail(format!(
                "{label} agentcloud argument {item:?} must be a long option; join values as --option=value because positional values and short options are reserved"
            )));
        }
        if RESERVED_CREATE_OPTIONS.contains(&key) {
            return Err(fail(format!(
                "{label} cannot pass {key} through raw agentcloud arguments; agentctl sets it from the name, brief, model, reasoning effort, or structured agentcloud settings, and endpoint or identity options must match every later agentctl verb"
            )));
        }
    }
    Ok(())
}

/// Executables used by agentcloud-backed agents.
#[derive(Clone, Debug)]
pub struct CloudTools {
    /// `agentcloudctl` name on PATH or explicit path.
    pub agentcloudctl: PathBuf,
    /// `agentterm` name on PATH or explicit path.
    pub agentterm: PathBuf,
    /// Agentcloud session this caller itself runs in. Input for another session is then sent as
    /// an attributed `agentcloudctl send-message` from it, because `agentcloudctl send` refuses
    /// to journal text as the human from inside a different session.
    pub caller_session: Option<String>,
    /// Orchestrator endpoint for new sessions (`--agentcloud-url`, else the environment). It is
    /// recorded at creation and passed as `--ws-url` to agentcloudctl and agentterm alike.
    pub endpoint: Option<String>,
    /// Whether `endpoint` was given explicitly, so a conflicting recorded endpoint is refused.
    pub endpoint_explicit: bool,
    /// The agentcloud session this process runs inside (`$AGENTCLOUD_SESSION_ID`). `Some` is
    /// passed to every agentcloudctl child as that exact value (an empty string meaning "outside
    /// any session"); `None` leaves the inherited environment untouched. Absence is never an
    /// instruction to erase attribution, so agentcloudctl's own guard always sees the real context.
    pub ambient_session: Option<String>,
    /// Local host name that `{host}` and `{fqdn}` in agentcloud settings expand to.
    pub hostname: Option<String>,
}

impl CloudTools {
    /// Settings derived from the agentcloud context variables, exactly as the command line does:
    /// the ambient session is both the sender and the context passed to children, and
    /// `$AGENTCLOUD_ORCHESTRATOR_URL` is the endpoint for new sessions.
    pub fn from_environment(environment: &dyn Fn(&str) -> Option<String>) -> Self {
        // The observed value is kept exactly (an empty variable stays empty) so children get
        // precisely the context this process had; only a sender needs a nonempty ID.
        let observed = environment("AGENTCLOUD_SESSION_ID");
        Self {
            agentcloudctl: PathBuf::from("agentcloudctl"),
            agentterm: PathBuf::from("agentterm"),
            caller_session: observed.clone().filter(|value| !value.is_empty()),
            endpoint: environment("AGENTCLOUD_ORCHESTRATOR_URL").filter(|value| !value.is_empty()),
            endpoint_explicit: false,
            ambient_session: observed,
            hostname: local_hostname(),
        }
    }
}

impl Default for CloudTools {
    /// Reads the real process environment, so no constructor can silently drop the session
    /// context a caller runs in.
    fn default() -> Self {
        Self::from_environment(&|name| std::env::var(name).ok())
    }
}

/// Durable agentcloud facts stored in the agent record. The session ID is `session_value`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(super) struct CloudRecord {
    pub(super) launch: CloudLaunch,
    /// Resolved absolute `agentterm` executable run in the tab.
    pub(super) agentterm: String,
    /// Orchestrator endpoint every agentcloudctl verb and the viewer use for this session.
    /// Absent in records written before endpoints were recorded; the first mutating command
    /// resolves and saves it.
    #[serde(default)]
    pub(super) endpoint: Option<String>,
    #[serde(default)]
    pub(super) create_exit: Option<i32>,
    /// Whether `agentcloudctl create` verified its node clause and queued the brief.
    #[serde(default)]
    pub(super) verified: Option<bool>,
    #[serde(default)]
    pub(super) create_note: Option<String>,
    #[serde(default)]
    pub(super) terminal_identity: Option<CustomProcessIdentity>,
    #[serde(default)]
    pub(super) halted: bool,
    /// The session is the one `agentctl attach-self` ran inside, so stop only closes its viewer
    /// and archives the record; halting or archiving it would end the caller itself.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) attached_self: bool,
    /// Keys a newer agentctl added, kept when this record is written back (#809
    /// chat-bridge-json-forward-compat).
    #[serde(flatten)]
    pub(super) unknown: crate::forward_compat::KeptKeys,
}

impl CloudRecord {
    pub(super) fn valid(&self) -> bool {
        // A record holds expanded settings, whose values may legitimately contain braces.
        self.launch.validate_expanded("agent record").is_ok()
            && self.agentterm.starts_with('/')
            && !self.agentterm.contains('\0')
            && self.endpoint.as_deref().is_none_or(valid_endpoint)
            // Diagnostics such as `create_note` never decide whether a record loads: an
            // unloadable record would strand a live session that status and stop must reach.
            && self
                .terminal_identity
                .as_ref()
                .is_none_or(CustomProcessIdentity::valid)
    }
}

/// A complete canonical session UUID, exactly as `agentcloudctl create` prints it.
///
/// Anything shorter is refused: `agentterm -s` resolves a unique *prefix* against its ledger and
/// the server, so a prefix could attach a different session than the one just created.
pub(super) fn valid_session_id(value: &str) -> bool {
    value.len() == 36
        && value.bytes().enumerate().all(|(index, byte)| match index {
            8 | 13 | 18 | 23 => byte == b'-',
            _ => byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte),
        })
}

/// agentcloudctl's documented production endpoint. `agentcloudctl create --help` states that an
/// unset `--ws-url` falls back to `$AGENTCLOUD_ORCHESTRATOR_URL`, "then to the canonical prod
/// endpoint wss://mm.internalmeta.com/ws/chat"; agentterm documents different fallbacks, so
/// agentctl resolves this chain once and passes the result explicitly to both tools.
pub(crate) const DEFAULT_AGENTCLOUD_ENDPOINT: &str = "wss://mm.internalmeta.com/ws/chat";

/// Quote one word for a POSIX shell; plain words stay readable.
fn shell_quote(value: &str) -> String {
    if !value.is_empty()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_-./:=,+@%".contains(&byte))
    {
        value.to_owned()
    } else {
        format!("'{}'", value.replace('\'', "'\\''"))
    }
}

/// A printable, copy-pasteable shell command.
fn shell_command<S: AsRef<str>>(words: &[S]) -> String {
    words
        .iter()
        .map(|word| shell_quote(word.as_ref()))
        .collect::<Vec<_>>()
        .join(" ")
}

/// A websocket endpoint that can be passed literally as `--ws-url`.
pub(crate) fn valid_endpoint(value: &str) -> bool {
    (value.starts_with("ws://") || value.starts_with("wss://"))
        && value.len() <= 2048
        && !value
            .chars()
            .any(|character| character.is_whitespace() || character.is_control())
}

/// The directory, in an agent's own directory, holding one record for each input sent to its
/// agentcloud session (#896 chat-receipt-needs-evidence).
const CLOUD_INPUTS_DIRECTORY: &str = "cloud-inputs";
/// The schema of one such record.
const CLOUD_INPUT_SCHEMA: &str = "agentctl-cloud-input/v1";
/// How many of a session's newest inputs a history lookup reads for an idempotency key.
const CLOUD_HISTORY_INPUTS: usize = 200;

/// What a record in [`CLOUD_INPUTS_DIRECTORY`] says of an input.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CloudInputState {
    /// The send was started; its outcome is not known.
    Attempted,
    /// agentcloud journaled the input.
    Accepted,
}

impl CloudInputState {
    fn as_str(self) -> &'static str {
        match self {
            Self::Attempted => "attempted",
            Self::Accepted => "accepted",
        }
    }
}

/// The durable seq `agentcloudctl send` prints: its ack line `delivered: input durable at seq N`,
/// or a bare `N` from builds that printed only the number. A resend that agentcloud deduplicated
/// prints `delivered: input already durable (idempotency key K)`, `send-message` a message id, and
/// an applied `/goal` its echo, which journals no input: none of them gives a seq.
fn durable_seq(stdout: &str) -> Option<u64> {
    let line = stdout
        .lines()
        .rev()
        .find(|line| !line.trim().is_empty())?
        .trim();
    let number = line
        .strip_prefix("delivered: input durable at seq ")
        .unwrap_or(line);
    number
        .bytes()
        .all(|byte| byte.is_ascii_digit())
        .then(|| number.parse().ok())
        .flatten()
}

/// The seq of the newest `user_input` with idempotency key `key` in `agentcloudctl history
/// --raw` output, one wire frame per line.
fn history_seq(raw: &str, key: &str) -> Option<u64> {
    raw.lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|frame| {
            frame["event"]["type"] == "user_input" && frame["event"]["idempotency_key"] == key
        })
        .filter_map(|frame| frame["seq"].as_u64())
        .max()
}

/// The seq of the newest `user_input` in `agentcloudctl history --raw` output whose text holds
/// the start of `text` (#852 D): the evidence for a prompt pasted into an agentterm view, which
/// carries no idempotency key. The first [`VIEWED_PROBE`] letters and digits of a prompt (its
/// header names the sender, the time and the reply ID) identify it; text the terminal added
/// around it does not hide it.
fn history_seq_of_text(raw: &str, text: &str) -> Option<u64> {
    use crate::screen_heuristics::squash;
    let probe: String = squash(text).chars().take(VIEWED_PROBE).collect();
    if probe.is_empty() {
        return None;
    }
    raw.lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|frame| {
            frame["event"]["type"] == "user_input"
                && frame["event"]["text"]
                    .as_str()
                    .is_some_and(|input| squash(input).contains(&probe))
        })
        .filter_map(|frame| frame["seq"].as_u64())
        .max()
}

/// How many letters and digits from the start of a prompt identify it in a session's history.
const VIEWED_PROBE: usize = 64;

/// An agentcloud session that a pane shows through `agentterm` (#852 D).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ViewedSession {
    /// The session id agentterm was started with (`-s`, `--session`).
    pub(crate) session: String,
    /// The orchestrator endpoint it was started with (`--ws-url`, else its
    /// `AGENTCLOUD_ORCHESTRATOR_URL`), if any.
    pub(crate) endpoint: Option<String>,
}

#[cfg(test)]
thread_local! {
    /// A stand-in for `/proc` in tests.
    pub(crate) static PROC_ROOT: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}

fn proc_root() -> PathBuf {
    #[cfg(test)]
    if let Some(root) = PROC_ROOT.with(|root| root.borrow().clone()) {
        return root;
    }
    PathBuf::from("/proc")
}

/// The agentcloud session that Herdr pane `pane` shows through `agentterm`, if it does (#852 D).
pub(crate) fn pane_views_session(pane: &str) -> Option<ViewedSession> {
    viewed_session(&proc_root(), pane)
}

/// The session the `agentterm` process in Herdr pane `pane` views: a process whose environment
/// names the pane (`HERDR_PANE_ID`) and whose program is `agentterm` started with a session id.
fn viewed_session(proc_root: &Path, pane: &str) -> Option<ViewedSession> {
    let entries = fs::read_dir(proc_root).ok()?;
    let mut pids: Vec<u32> = entries
        .flatten()
        .filter_map(|entry| entry.file_name().to_str()?.parse().ok())
        .collect();
    pids.sort_unstable();
    pids.into_iter().find_map(|pid| {
        let pid = pid.to_string();
        if crate::inbox::environment_value(proc_root, &pid, "HERDR_PANE_ID").as_deref()
            != Some(pane)
        {
            return None;
        }
        let raw = fs::read(proc_root.join(&pid).join("cmdline")).ok()?;
        let argv: Vec<String> = raw
            .split(|byte| *byte == 0)
            .filter(|arg| !arg.is_empty())
            .map(|arg| String::from_utf8_lossy(arg).into_owned())
            .collect();
        let program = Path::new(argv.first()?).file_name()?.to_str()?;
        if program != "agentterm" {
            return None;
        }
        let value = |short: &str, long: &str| {
            argv.iter().enumerate().skip(1).find_map(|(index, arg)| {
                if arg == short || arg == long {
                    argv.get(index + 1).cloned()
                } else {
                    arg.strip_prefix(&format!("{long}=")).map(str::to_owned)
                }
            })
        };
        let session = value("-s", "--session").filter(|session| !session.is_empty())?;
        let endpoint = value("-w", "--ws-url").or_else(|| {
            crate::inbox::environment_value(proc_root, &pid, "AGENTCLOUD_ORCHESTRATOR_URL")
                .filter(|url| !url.is_empty())
        });
        Some(ViewedSession { session, endpoint })
    })
}

/// Insert the recorded endpoint after the verb, so no fallback can pick another orchestrator.
fn with_endpoint(mut arguments: Vec<String>, endpoint: &str) -> Vec<String> {
    arguments.splice(1..1, ["--ws-url".to_owned(), endpoint.to_owned()]);
    arguments
}

/// Fleet listings fetched during one invocation, keyed by endpoint.
pub(crate) type FleetCache = BTreeMap<String, std::result::Result<Vec<Value>, String>>;

/// The assistant text of a session's journal, from `agentcloudctl history
/// --raw` (one WireFrame JSON per line): every `block` event whose block is
/// text, in journal order. Prompts, tool traffic and thinking are not the
/// agent's printed replies, so only text blocks are the session's output —
/// this is what a chat bridge scans for `<CHAT_REPLY_NNN>` markers, never a
/// scrape of the `agentterm` pane.
pub(super) fn reply_text_from_history(jsonl: &str) -> String {
    let mut blocks = Vec::new();
    for line in jsonl.lines() {
        let Ok(frame) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let event = &frame["event"];
        if event["type"].as_str() != Some("block") {
            continue;
        }
        let block = &event["block"];
        if block["kind"].as_str() == Some("text") {
            if let Some(text) = block["text"].as_str() {
                if !text.is_empty() {
                    blocks.push(text.to_owned());
                }
            }
        }
    }
    blocks.join("\n")
}

/// The journal event kinds that say whether a session's turn runs (#902
/// cloud-coordinator-reminders), as `agentcloudctl history --type` takes them.
pub(crate) fn cloud_identity_ok(token: Option<&str>, record: &str) -> bool {
    token.is_some_and(|t| t == record)
}
pub(crate) fn valid_cloud_journal(raw: &str) -> bool {
    !raw.trim().is_empty()
        && raw.lines().filter(|l| !l.trim().is_empty()).all(|l| {
            serde_json::from_str::<Value>(l).is_ok_and(|f| {
                f["seq"].as_u64().is_some()
                    && TURN_EVENTS.split(',').any(|t| f["event"]["type"] == t)
                    && (!matches!(
                        f["event"]["type"].as_str(),
                        Some("run_started" | "run_finished")
                    ) || f["ctx"]["run"].as_u64().is_some())
                    && (f["event"]["type"] != "run_finished"
                        || f["event"]["outcome"]["outcome"].is_string())
            })
        })
}
const TURN_EVENTS: &str = "run_started,run_finished,user_input,input_applied";
/// How many of the newest [`TURN_EVENTS`] are read.
const TURN_EVENTS_READ: &str = "200";

/// Whether an agentcloud session is `working`, `waiting` or `idle`, by its journal
/// (`agentcloudctl history --raw`, one wire frame per line, oldest first): `working` while a
/// `run_started` has no `run_finished` for its run, `waiting` while an input journaled after the
/// last finished run is not applied yet (a first prompt on a node still being provisioned), and
/// `idle` otherwise.
fn turn_from_history(raw: &str) -> &'static str {
    let mut open = BTreeSet::new();
    let mut unapplied = BTreeSet::new();
    let mut finished_at = 0;
    for frame in raw
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
    {
        let seq = frame["seq"].as_u64();
        let event = &frame["event"];
        match event["type"].as_str() {
            Some("run_started") => {
                if let Some(run) = frame["ctx"]["run"].as_u64().or(seq) {
                    open.insert(run);
                }
            }
            Some("run_finished") => {
                if let Some(run) = frame["ctx"]["run"].as_u64() {
                    open.remove(&run);
                }
                finished_at = finished_at.max(seq.unwrap_or(0));
            }
            Some("user_input") => {
                if let Some(seq) = seq {
                    unapplied.insert(seq);
                }
            }
            Some("input_applied") => {
                if let Some(input) = event["input"].as_u64() {
                    unapplied.remove(&input);
                }
            }
            _ => {}
        }
    }
    if !open.is_empty() {
        "working"
    } else if unapplied.iter().any(|input| *input > finished_at) {
        "waiting"
    } else {
        "idle"
    }
}

/// A fleet-listing activity word such as `waiting`; never a session identity.
fn valid_activity(value: &str) -> bool {
    (1..=32).contains(&value.len())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || matches!(byte, b'_' | b'-'))
}

/// `create` prints only the session ID on stdout; anything else is not a recognizable ID.
fn parse_session_id(stdout: &str) -> Option<String> {
    let mut lines = stdout
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty());
    let first = lines.next()?;
    (lines.next().is_none() && valid_session_id(first)).then(|| first.to_owned())
}

/// The recorded and current image of a re-executed viewer, for `status`'s terminal facts.
fn viewer_change_json(recorded: &CustomProcessIdentity, change: &ReexecutedCommand) -> Value {
    json!({
        "pid": recorded.pid,
        "recorded": {"device": recorded.executable_device, "inode": recorded.executable_inode},
        "current": {
            "device": change.identity.executable_device,
            "inode": change.identity.executable_inode,
            "executable": change.executable_path,
        },
    })
}

/// Bound diagnostic text to `MAX_NOTE_CHARS` characters in total, suffix included, and replace
/// NUL so the value is always safe to store and print.
fn excerpt(text: &str) -> String {
    const SUFFIX: &str = " [truncated]";
    let text = text.trim().replace('\0', "\u{fffd}");
    if text.chars().count() <= MAX_NOTE_CHARS {
        return text;
    }
    let mut kept = text
        .chars()
        .take(MAX_NOTE_CHARS - SUFFIX.len())
        .collect::<String>();
    kept.push_str(SUFFIX);
    kept
}

/// Resolve a configured executable before any registry or remote state changes.
pub(crate) fn resolve_tool(configured: &Path, flag: &str) -> Result<PathBuf> {
    if configured.as_os_str().is_empty() {
        return Err(fail(format!("{flag} must not be empty")));
    }
    let candidates = if configured.components().count() > 1 || configured.is_absolute() {
        vec![configured.to_owned()]
    } else {
        std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
            .map(|directory| directory.join(configured))
            .collect()
    };
    let mut not_executable = None;
    for path in candidates {
        match fs::metadata(&path) {
            Ok(metadata) if metadata.is_file() && metadata.permissions().mode() & 0o111 != 0 => {
                return fs::canonicalize(&path)
                    .map_err(|error| fail(format!("cannot resolve {}: {error}", path.display())));
            }
            Ok(metadata) if metadata.is_file() => not_executable = Some(path),
            _ => {}
        }
    }
    Err(fail(match not_executable {
        Some(path) => format!(
            "{} is not executable; fix its permissions or pass {flag} PATH",
            path.display()
        ),
        None => format!(
            "{} executable not found; install it or pass {flag} PATH",
            configured.display()
        ),
    }))
}

struct ToolRun {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

fn run_tool(
    executable: &Path,
    arguments: &[String],
    timeout: Duration,
    ambient_session: Option<&str>,
) -> Result<ToolRun> {
    let mut command = std::process::Command::new(executable);
    command.args(arguments);
    // A known context is passed exactly; an unknown one is inherited unchanged, never removed.
    if let Some(session) = ambient_session {
        command.env("AGENTCLOUD_SESSION_ID", session);
    }
    let output = crate::client::bounded_output(command, timeout).map_err(|error| {
        AgentError::Client(crate::error::AdapterError::unavailable(format!(
            "cannot run {} {}: {error}",
            executable.display(),
            arguments.first().map_or("", String::as_str)
        )))
    })?;
    Ok(ToolRun {
        code: output.status.code(),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    })
}

/// Describe a failed invocation; 126 and 127 are named as invocation failures, never success.
fn failure(verb: &str, run: &ToolRun) -> String {
    let detail = if run.stderr.trim().is_empty() {
        excerpt(&run.stdout)
    } else {
        excerpt(&run.stderr)
    };
    let detail = if detail.is_empty() {
        String::new()
    } else {
        format!(": {detail}")
    };
    match run.code {
        Some(126) => format!("agentcloudctl {verb} could not execute a command (exit 126){detail}"),
        Some(127) => format!("agentcloudctl {verb} could not find a command (exit 127){detail}"),
        Some(code) => format!("agentcloudctl {verb} exited {code}{detail}"),
        None => format!("agentcloudctl {verb} was terminated by a signal{detail}"),
    }
}

fn client_error(message: impl Into<String>) -> AgentError {
    AgentError::Client(crate::error::AdapterError::unavailable(message))
}

impl AgentRecord {
    pub(super) fn is_cloud(&self) -> bool {
        self.adapter == CLOUD_HARNESS
    }

    fn cloud(&self) -> Result<&CloudRecord> {
        self.agentcloud
            .as_ref()
            .filter(|_| self.is_cloud())
            .ok_or_else(|| {
                fail(format!(
                    "agent {:?} is not an agentcloud session; use the ordinary agentctl commands",
                    self.name
                ))
            })
    }
}

impl<A: ManagedApi + ?Sized> ManagedAgents<'_, A> {
    /// Report whether a registered agent is backed by an agentcloud session.
    pub fn is_cloud(&self, agent_name: &str) -> Result<bool> {
        Ok(self.load(agent_name)?.is_cloud())
    }

    fn cloud_launch_failed(
        &self,
        record: &mut AgentRecord,
        options: &StartOptions,
        error: String,
    ) -> Result<Value> {
        record.lifecycle = "launch_failed".to_owned();
        record.error = Some(if options.environment.is_empty() {
            error.clone()
        } else {
            "launch failed with caller-supplied environment; details omitted from status".to_owned()
        });
        self.save(record)?;
        let directory = self.directory(&record.name)?;
        let stop = self.agentctl_command(&["stop", &record.name]);
        let attached_self = record
            .agentcloud
            .as_ref()
            .is_some_and(|cloud| cloud.attached_self);
        let remedy = match record.session_value.as_deref() {
            Some(_) if attached_self => format!(
                "; run `{stop}` to archive the record, which never halts this session"
            ),
            Some(session) => format!(
                "; agentcloud session {session} exists and may be live: attach with `{}`, or run `{stop}` to halt it and archive the record",
                self.viewer_command(record, session)?
            ),
            None => format!(
                "; no agentcloud session was recorded; run `{stop}` to archive the record"
            ),
        };
        Err(client_error(format!(
            "launch of {:?} failed: {error}; record retained at {}{remedy}",
            record.name,
            directory.display()
        )))
    }

    /// Create the agentcloud session, then attach its terminal in a fresh Herdr tab.
    pub(super) fn start_cloud(
        &self,
        agent_name: &str,
        cwd: PathBuf,
        mut options: StartOptions,
        reasoning_effort: Option<&str>,
    ) -> Result<Value> {
        if self.client.record_backend() != "herdr" {
            return Err(fail(
                "agentcloud sessions are viewed through a Herdr pane; select Herdr with --term-backend herdr",
            ));
        }
        // Before a session can be created in agentcloud. The
        // registration rechecks under the lifecycle lock, and that
        // recheck is the binding one.
        self.refuse_reserved_name(agent_name, "cloud start")?;
        let cwd_text = cwd.display().to_string();
        let launch = options.cloud.clone().unwrap_or_default().expand(
            "agentcloud launch",
            &LaunchContext {
                name: agent_name,
                hostname: self.cloud_tools.hostname.as_deref(),
                cwd: &cwd_text,
            },
        )?;
        launch.validate_expanded("agentcloud launch")?;
        if options.resume.is_some() {
            return Err(fail(
                "--resume does not apply to agentcloud agents; attach an existing session directly with `agentterm --ws-url ENDPOINT -s SESSION_ID`",
            ));
        }
        validate_create_arguments("agentcloud launch", &options.harness_args)?;
        if options
            .model
            .as_deref()
            .is_some_and(|model| !single_line(model))
        {
            return Err(fail("model must be a nonempty single-line string"));
        }
        if reasoning_effort.is_some_and(|effort| !VALID_EFFORTS.contains(&effort)) {
            return Err(fail(format!(
                "unsupported reasoning effort {reasoning_effort:?}; use one of {}",
                VALID_EFFORTS.join(", ")
            )));
        }
        // The brief is the session's first input: the queue's text rule applies to it as to every
        // prompt, before its size is checked (#2804).
        if let Some(brief) = options.brief.take() {
            options.brief = Some(crate::agent::with_shown_note(&brief, None).into_owned());
        }
        // Owner 358: a cloud start is always fresh, so a brief brings
        // the orientation with it. It's composed into a separate
        // prompt and `options.brief` is left alone, because the
        // record's purpose and the cap check below read the caller's
        // own words, and a start with no brief creates exactly what
        // it created before. A leading /goal (the naive predicate
        // below, multiline included) and a single-line slash brief
        // both travel bare, since ingress and the harness act on them
        // only alone; their orientation follows as its own send. The
        // size check runs on the text that will actually travel as
        // the first input, orientation included, before any session
        // exists.
        let orientation = options.brief.as_ref().map(|_| {
            self.orientation_text(
                agent_name,
                self.prepared_manager_edge().as_ref(),
                None,
                true,
            )
        });
        let leading_goal = options
            .brief
            .as_deref()
            .is_some_and(|brief| brief.trim_start().starts_with("/goal"));
        let slash_brief = !leading_goal
            && options
                .brief
                .as_deref()
                .is_some_and(crate::orientation::slash_brief);
        let first_prompt = (!leading_goal)
            .then(|| {
                options.brief.as_deref().map(|brief| {
                    if slash_brief {
                        brief.to_owned()
                    } else {
                        crate::orientation::with_brief(
                            orientation.as_deref().expect("a brief brings one"),
                            brief,
                        )
                    }
                })
            })
            .flatten();
        let first_input_bytes = if leading_goal {
            options.brief.as_deref().map(str::len)
        } else {
            first_prompt.as_deref().map(str::len)
        };
        if first_input_bytes.is_some_and(|bytes| bytes > MAX_CLOUD_TEXT_BYTES) {
            return Err(fail(format!(
                "agentcloud brief exceeds {MAX_CLOUD_TEXT_BYTES} bytes; agentcloudctl takes the first input as one argument, so shorten it and send the remainder with agentctl send"
            )));
        }
        options.environment = environment_entries(&options.environment)?;
        // agentcloudctl and agentterm fall back to different settings when no endpoint is given,
        // so the viewer could otherwise watch another orchestrator than the one controlled.
        let endpoint = self.default_endpoint();
        if !valid_endpoint(&endpoint) {
            return Err(fail(format!(
                "agentcloud endpoint {endpoint:?} must be a ws:// or wss:// URL without whitespace"
            )));
        }
        let agentcloudctl = resolve_tool(&self.cloud_tools.agentcloudctl, "--agentcloudctl-bin")?;
        let agentterm = resolve_tool(&self.cloud_tools.agentterm, "--agentterm-bin")?;

        let mut create = vec![
            "create".to_owned(),
            "--ws-url".to_owned(),
            endpoint.clone(),
            "--title".to_owned(),
            launch
                .title
                .clone()
                .unwrap_or_else(|| agent_name.to_owned()),
        ];
        push_value(&mut create, "--harness", launch.harness.as_deref());
        push_value(&mut create, "--model", options.model.as_deref());
        push_value(&mut create, "--effort", reasoning_effort);
        push_value(&mut create, "--workspace", launch.workspace.as_deref());
        push_value(&mut create, "--node-id", launch.node_id.as_deref());
        if launch.provision {
            create.push("--provision".to_owned());
        }
        push_value(&mut create, "--envspec", launch.envspec.as_deref());
        push_value(&mut create, "--purpose", launch.purpose.as_deref());
        create.extend_from_slice(&options.harness_args);
        let recorded_arguments = create.clone();
        // agentcloudctl refuses a leading /goal in --prompt; it must travel through send.
        let goal_brief = options
            .brief
            .as_deref()
            .filter(|brief| brief.trim_start().starts_with("/goal"));
        if let Some(prompt) = first_prompt {
            create.extend(["--prompt".to_owned(), prompt]);
        }

        // The project workspace policy places the terminal tab exactly as for a local worker,
        // and a mismatched explicit workspace is refused before any session is created.
        let project_workspace = self.start_workspace_policy(&options)?;
        let (_lock, mut record) = self.register_cloud_record(
            agent_name,
            &cwd,
            &options,
            reasoning_effort,
            CloudRecord {
                unknown: Default::default(),
                launch,
                agentterm: agentterm.display().to_string(),
                endpoint: Some(endpoint.clone()),
                create_exit: None,
                verified: None,
                create_note: None,
                terminal_identity: None,
                halted: false,
                attached_self: false,
            },
            recorded_arguments,
            true,
        )?;

        let run = match run_tool(
            &agentcloudctl,
            &create,
            CREATE_TIMEOUT,
            self.child_session(),
        ) {
            Ok(run) => run,
            Err(error) => {
                return self.cloud_launch_failed(&mut record, &options, error.to_string())
            }
        };
        let session = parse_session_id(&run.stdout);
        let verified = match (run.code, session.as_deref()) {
            (Some(0), Some(_)) => true,
            (Some(9), Some(_)) => false,
            (_, Some(session)) => {
                record.session_agent = Some(CLOUD_HARNESS.to_owned());
                record.session_value = Some(session.to_owned());
                record.native_session =
                    Some(NativeSession::new(CLOUD_HARNESS, session, "observed"));
                let message = format!(
                    "{} after printing session ID {session}",
                    failure("create", &run)
                );
                return self.cloud_launch_failed(&mut record, &options, message);
            }
            (Some(0), None) => {
                let message = format!(
                    "agentcloudctl create exited 0 but printed no recognizable session ID on stdout ({:?}); a session may exist, so check `{}` before retrying",
                    excerpt(&run.stdout),
                    self.agentcloudctl_command("list", &endpoint, &[])
                );
                return self.cloud_launch_failed(&mut record, &options, message);
            }
            (_, None) => {
                return self.cloud_launch_failed(&mut record, &options, failure("create", &run))
            }
        };
        let session = session.expect("matched session");
        record.session_agent = Some(CLOUD_HARNESS.to_owned());
        record.session_value = Some(session.clone());
        record.native_session = Some(NativeSession::new(CLOUD_HARNESS, &session, "observed"));
        let cloud = record.agentcloud.as_mut().expect("cloud record");
        cloud.create_exit = run.code;
        cloud.verified = Some(verified);
        cloud.create_note = (!run.stderr.trim().is_empty()).then(|| excerpt(&run.stderr));
        self.save(&record)?;

        if let Err(error) =
            self.create_presentation(&mut record, &options, project_workspace.as_deref())
        {
            return self.cloud_launch_failed(
                &mut record,
                &options,
                format!("cannot create the agent's Herdr tab: {error}"),
            );
        }
        let pane_id = record.pane_id.clone().expect("new tab has pane");
        let arguments = [
            "--ws-url".to_owned(),
            endpoint.clone(),
            "-s".to_owned(),
            session.clone(),
        ];
        match self.client.start_pane_command(
            &pane_id,
            &agentterm,
            &arguments,
            options.startup_timeout,
        ) {
            Ok(identity) => {
                record
                    .agentcloud
                    .as_mut()
                    .expect("cloud record")
                    .terminal_identity = Some(identity);
            }
            Err(error) => {
                return self.cloud_launch_failed(
                    &mut record,
                    &options,
                    format!("agentterm did not attach in pane {pane_id}: {error}"),
                );
            }
        }
        record.lifecycle = "running".to_owned();
        self.save(&record)?;

        // Two stages fail differently here, and the wording keeps
        // them apart. A workspace-policy refusal is definite,
        // because nothing was sent. A send error isn't: after the
        // tool ran, `cloud_send_record`'s own error says the input
        // may or may not have been delivered and prints the retry
        // under its idempotency key, so the outer sentence must not
        // claim it wasn't delivered — an operator who believed that
        // and resent by hand, rather than with the printed key,
        // would teach the agent twice.
        let mut deferred = None;
        if let Some(brief) = goal_brief.filter(|_| verified) {
            // The viewer start can take seconds; recheck placement immediately before delivery,
            // exactly as an ordinary send does. The orientation follows
            // only a goal that actually landed: a refused policy or a
            // failed goal sends no teaching after it. Cloud is the
            // transport for both inputs and the kind of neither, so
            // each record carries what it transported — the goal brief
            // as the work it is, and the teaching as an orientation,
            // which no contact proof may read as work.
            match self.cloud_workspace_policy(&record) {
                Err(error) => {
                    deferred = Some(format!(
                        "session {session} is running and attached, but its /goal brief was not delivered: the workspace policy refused it before anything was sent: {error}"
                    ));
                }
                Ok(()) => match self.cloud_send_record(&record, brief, None, SendKind::Brief) {
                    Ok(_) => {
                        if let Err(error) = self.cloud_send_record(
                            &record,
                            orientation.as_deref().expect("a brief brings one"),
                            None,
                            SendKind::Orientation,
                        ) {
                            deferred = Some(format!(
                                "session {session} is running and attached and its /goal brief was delivered, but sending the orientation after it didn't succeed: {error}"
                            ));
                        }
                    }
                    Err(error) => {
                        deferred = Some(format!(
                            "session {session} is running and attached, but sending its /goal brief didn't succeed, and no orientation followed it: {error}"
                        ));
                    }
                },
            }
        } else if slash_brief && verified {
            // The slash brief rode --prompt bare, so no cloud-input
            // record stands for the work itself; its orientation is
            // the next input, under the same placement recheck an
            // ordinary send gets, and it records only itself. The
            // teaching must not borrow the brief's kind to fill that
            // gap, since the lane may never have taken the prompt.
            match self.cloud_workspace_policy(&record) {
                Err(error) => {
                    deferred = Some(format!(
                        "session {session} is running and attached and its slash brief was its first input, but the orientation after it was not delivered: the workspace policy refused it before anything was sent: {error}"
                    ));
                }
                Ok(()) => {
                    if let Err(error) = self.cloud_send_record(
                        &record,
                        orientation.as_deref().expect("a brief brings one"),
                        None,
                        SendKind::Orientation,
                    ) {
                        deferred = Some(format!(
                            "session {session} is running and attached and its slash brief was its first input, but sending the orientation after it didn't succeed: {error}"
                        ));
                    }
                }
            }
        }
        if !verified {
            // Exit 9 verifies no node clause; it says nothing about
            // a prompt create already carried, so each brief shape
            // gets the claim the code can actually make. Only a goal
            // was genuinely withheld. A slash or ordinary brief rode
            // --prompt and may already be running, so those cases
            // send the operator to the tab and offer no send command:
            // that invitation is how the work would run twice.
            let (brief, next) = if leading_goal {
                (
                    "its /goal brief was withheld, because a goal only travels to a verified session, and no orientation was sent; ".to_owned(),
                    format!(
                        "inspect it with `{}`, deliver work with `{}`, or retire it with `{}`",
                        self.agentctl_command(&["status", agent_name]),
                        self.agentctl_command(&["send", agent_name, "--file", "PROMPT"]),
                        self.agentctl_command(&["stop", agent_name]),
                    ),
                )
            } else if slash_brief {
                (
                    "its slash brief rode --prompt into create and may already be running; its orientation was not sent. Look at the attached tab before sending anything, because sending the brief again could run it twice; ".to_owned(),
                    format!(
                        "inspect it with `{}`, or retire it with `{}`",
                        self.agentctl_command(&["status", agent_name]),
                        self.agentctl_command(&["stop", agent_name]),
                    ),
                )
            } else if options.brief.is_some() {
                (
                    "its brief, with its orientation above it, rode --prompt into create, and exit 9 doesn't say whether the session took it, so the work may or may not be running. Look at the attached tab before sending anything, because sending the brief again could run it twice; ".to_owned(),
                    format!(
                        "inspect it with `{}`, or retire it with `{}`",
                        self.agentctl_command(&["status", agent_name]),
                        self.agentctl_command(&["stop", agent_name]),
                    ),
                )
            } else {
                (
                    String::new(),
                    format!(
                        "inspect it with `{}`, deliver work with `{}`, or retire it with `{}`",
                        self.agentctl_command(&["status", agent_name]),
                        self.agentctl_command(&["send", agent_name, "--file", "PROMPT"]),
                        self.agentctl_command(&["stop", agent_name]),
                    ),
                )
            };
            let note = record
                .agentcloud
                .as_ref()
                .and_then(|cloud| cloud.create_note.clone())
                .map_or_else(String::new, |note| format!(" ({note})"));
            deferred = Some(format!(
                "agentcloudctl create exited 9: session {session} exists but its node clause is UNVERIFIED{note}; {brief}the agentterm tab is attached. Do not start it again: {next}"
            ));
        }
        if let Some(message) = deferred {
            return Err(client_error(message));
        }
        self.status(agent_name)
    }

    /// Register the agentcloud session this process runs inside as `agent_name` and present it
    /// through the viewer in a Herdr tab, so it appears beside the agents it starts. Nothing is
    /// created or changed in agentcloud: the session already exists and is the caller itself.
    pub fn attach_self(
        &self,
        agent_name: &str,
        cwd: &Path,
        options: StartOptions,
    ) -> Result<Value> {
        if self.client.record_backend() != "herdr" {
            return Err(fail(
                "attach-self presents the session through a Herdr tab; select Herdr with --term-backend herdr",
            ));
        }
        name(agent_name)?;
        self.refuse_reserved_name(agent_name, "attach-self")?;
        let cwd = fs::canonicalize(cwd)
            .ok()
            .filter(|cwd| cwd.is_dir())
            .ok_or_else(|| fail(format!("cwd is not a directory: {}", cwd.display())))?;
        if options.startup_timeout.is_zero() || options.startup_timeout > Duration::from_secs(300) {
            return Err(fail("startup timeout must be between 0 and 300 seconds"));
        }
        let session = self.ambient().map(str::to_owned).ok_or_else(|| {
            fail(
                "attach-self presents the agentcloud session this process runs in, and $AGENTCLOUD_SESSION_ID is unset or empty; a session in a local terminal cannot be moved into Herdr, so start it in Herdr instead",
            )
        })?;
        if !valid_session_id(&session) {
            return Err(fail(format!(
                "$AGENTCLOUD_SESSION_ID {session:?} is not a complete session ID"
            )));
        }
        if !options.environment.is_empty() {
            return Err(fail(
                "attach-self takes no environment entries; the viewer tab needs none",
            ));
        }
        if let Some(owner) = self.identity_owner(CLOUD_HARNESS, &session, Some(agent_name))? {
            return Err(fail(format!(
                "this session is already registered as {:?}; inspect it with `{}`, or retire that record with `{}` first",
                owner.name,
                self.agentctl_command(&["status", &owner.name]),
                self.agentctl_command(&["stop", &owner.name]),
            )));
        }
        let endpoint = self.default_endpoint();
        if !valid_endpoint(&endpoint) {
            return Err(fail(format!(
                "agentcloud endpoint {endpoint:?} must be a ws:// or wss:// URL without whitespace"
            )));
        }
        let agentterm = resolve_tool(&self.cloud_tools.agentterm, "--agentterm-bin")?;
        let project_workspace = self.start_workspace_policy(&options)?;
        // Without a project workspace, the tab goes to the workspace named after the directory,
        // which is created when absent; agents this session starts later join it.
        let default_label = match project_workspace.clone() {
            Some(label) => label,
            None => cwd
                .file_name()
                .map(|base| base.to_string_lossy().into_owned())
                .filter(|base| !base.trim().is_empty())
                .unwrap_or_else(|| "subagents".to_owned()),
        };
        let (_lock, mut record) = self.register_cloud_record(
            agent_name,
            &cwd,
            &options,
            None,
            CloudRecord {
                unknown: Default::default(),
                launch: CloudLaunch::default(),
                agentterm: agentterm.display().to_string(),
                endpoint: Some(endpoint.clone()),
                create_exit: None,
                verified: None,
                create_note: None,
                terminal_identity: None,
                halted: false,
                attached_self: true,
            },
            Vec::new(),
            false,
        )?;
        record.session_agent = Some(CLOUD_HARNESS.to_owned());
        record.session_value = Some(session.clone());
        record.native_session = Some(NativeSession::new(CLOUD_HARNESS, &session, "observed"));
        self.save(&record)?;
        if let Err(error) = self.create_presentation_in(
            &mut record,
            &options,
            project_workspace.as_deref(),
            &default_label,
        ) {
            return self.cloud_launch_failed(
                &mut record,
                &options,
                format!("cannot create the Herdr tab: {error}"),
            );
        }
        let pane_id = record.pane_id.clone().expect("new tab has pane");
        let arguments = ["--ws-url".to_owned(), endpoint, "-s".to_owned(), session];
        match self.client.start_pane_command(
            &pane_id,
            &agentterm,
            &arguments,
            options.startup_timeout,
        ) {
            Ok(identity) => {
                record
                    .agentcloud
                    .as_mut()
                    .expect("cloud record")
                    .terminal_identity = Some(identity);
            }
            Err(error) => {
                return self.cloud_launch_failed(
                    &mut record,
                    &options,
                    format!("agentterm did not attach in pane {pane_id}: {error}"),
                );
            }
        }
        record.lifecycle = "running".to_owned();
        self.save(&record)?;
        self.status(agent_name)
    }

    /// The live Herdr workspace of the record `attach-self` made for the caller's own session,
    /// so agents that session starts appear beside it.
    pub(super) fn attached_self_workspace(&self) -> Option<String> {
        let session = self.ambient()?;
        let owner = self.identity_owner(CLOUD_HARNESS, session, None).ok()??;
        if !owner
            .agentcloud
            .as_ref()
            .is_some_and(|cloud| cloud.attached_self)
        {
            return None;
        }
        let workspace = owner.workspace_id?;
        self.client
            .panes()
            .ok()?
            .iter()
            .any(|pane| pane.workspace_id == workspace)
            .then_some(workspace)
    }

    /// Reserve the name and save a fresh `starting` record for an agentcloud session; the
    /// returned lock must be held until the launch finishes.
    #[allow(clippy::too_many_arguments)]
    fn register_cloud_record(
        &self,
        agent_name: &str,
        cwd: &Path,
        options: &StartOptions,
        reasoning_effort: Option<&str>,
        cloud: CloudRecord,
        arguments: Vec<String>,
        // #3015: a capped start, never `attach-self` recovery or root
        // registration, which is exempt by this explicit flag.
        cap_check: bool,
    ) -> Result<(super::LifecycleLock, AgentRecord)> {
        let lock = self.lock(agent_name)?;
        self.refuse_reserved_name(agent_name, "cloud registration")?;
        // As the headless and interactive starts do (#3015), and for
        // `attach-self` through this same registration: a name a live
        // alias owns is refused before any directory, or the new
        // record's queue and status would resolve to the renamed agent.
        self.refuse_live_alias(agent_name)?;
        let directory = self.directory(agent_name)?;
        if fs::symlink_metadata(&directory).is_ok() {
            return Err(fail(format!(
                "agent {agent_name:?} already registered; stop it before reusing the name"
            )));
        }
        let direct = if cap_check {
            Some(self.direct_report_authoritative(
                agent_name,
                options.record_edges,
                options.brief.as_deref(),
            )?)
        } else {
            None
        };
        self.create_agent_directory(&directory)?;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|error| fail(error.to_string()))?;
        let mut record = AgentRecord {
            storage_directory: None,
            nested: None,
            adapter: CLOUD_HARNESS.to_owned(),
            mode: interactive_mode(),
            backend: herdr_adapter(),
            paused: false,
            runtime_home: None,
            pane_reported_by_agentctl: false,
            custom_process_identity: None,
            foreign_shell_identity: None,
            terminal_id: None,
            harness_identity: None,
            name_history: Vec::new(),
            anchor_rule: None,
            former_names: Vec::new(),
            native_session: None,
            profile: options.profile.clone(),
            configuration_root: None,
            slot: None,
            slot_project: None,
            slot_isolation: None,
            slot_path: None,
            slot_checkout_alias: None,
            masked_paths: Vec::new(),
            masked_paths_override: None,
            reasoning_effort: reasoning_effort.map(str::to_owned),
            environment_names: environment_names(&options.environment),
            agentcloud: Some(cloud),
            launch_spec: None,
            extra: BTreeMap::new(),
            name: agent_name.to_owned(),
            token: format!("{}-{}", now.as_nanos(), std::process::id()),
            harness: CLOUD_HARNESS.to_owned(),
            cwd: cwd.display().to_string(),
            created_at: now.as_secs_f64(),
            schema: 1,
            lifecycle: "starting".to_owned(),
            workspace_id: None,
            tab_id: None,
            pane_id: None,
            session_agent: None,
            session_value: None,
            model: options.model.clone(),
            model_override: None,
            args_override: None,
            user_args: None,
            args_change: None,
            resolved_model: None,
            resume: None,
            arguments,
            startup_warning: None,
            effective_reasoning_effort: reasoning_effort.map(str::to_owned),
            error: None,
            goal: None,
            goal_delivery: None,
            goal_session_id: None,
            goal_command: None,
            goal_messages: BTreeMap::new(),
            goal_message_id: None,
        };
        match &direct {
            Some((_, prepared)) => self.apply_prepared_edges(&mut record, prepared),
            None => self.creation_edges(&mut record, options.record_edges),
        }
        // #1342 agent-purpose-line: the cloud launch purpose (explicit
        // `--purpose`, else the profile's) is also the recorded purpose.
        let cloud_purpose = options.purpose.clone().or_else(|| {
            options
                .cloud
                .as_ref()
                .and_then(|cloud| cloud.purpose.clone())
        });
        if let Some(purpose) = super::control::resolve_purpose(
            cloud_purpose.as_deref(),
            None,
            options.brief.as_deref(),
        ) {
            record.set_purpose(Some(&purpose));
        }
        self.save(&record)?;
        drop(direct);
        Ok((lock, record))
    }

    fn cloud_fleet<'f>(
        &self,
        fleet: &'f mut FleetCache,
        endpoint: &str,
    ) -> &'f std::result::Result<Vec<Value>, String> {
        fleet
            .entry(endpoint.to_owned())
            .or_insert_with(|| self.fetch_fleet(endpoint))
    }

    fn fetch_fleet(&self, endpoint: &str) -> std::result::Result<Vec<Value>, String> {
        resolve_tool(&self.cloud_tools.agentcloudctl, "--agentcloudctl-bin")
            .map_err(|error| error.to_string())
            .and_then(|executable| {
                run_tool(
                    &executable,
                    &with_endpoint(vec!["list".to_owned()], endpoint),
                    self.cloud_list_timeout
                        .map_or_else(control_timeout, |bound| bound.min(control_timeout())),
                    self.child_session(),
                )
                .map_err(|error| error.to_string())
            })
            .and_then(|run| {
                if run.code != Some(0) {
                    return Err(failure("list", &run));
                }
                serde_json::from_str::<Vec<Value>>(&run.stdout)
                    .map_err(|error| format!("agentcloudctl list printed invalid JSON: {error}"))
            })
    }

    /// The endpoint recorded for this session; an explicit conflicting `--agentcloud-url` is
    /// refused rather than silently ignored.
    fn cloud_endpoint(&self, record: &AgentRecord) -> Result<String> {
        let Some(recorded) = record.cloud()?.endpoint.clone() else {
            // Written before endpoints were recorded: resolve the same chain as a new start, and
            // validate it here so a migration can never save a value the loader rejects.
            let endpoint = self.default_endpoint();
            if !valid_endpoint(&endpoint) {
                return Err(fail(format!(
                    "agentcloud endpoint {endpoint:?} must be a ws:// or wss:// URL without whitespace; agent {:?} records none yet, so pass a valid --agentcloud-url",
                    record.name
                )));
            }
            return Ok(endpoint);
        };
        if let Some(explicit) = self
            .cloud_tools
            .endpoint
            .as_deref()
            .filter(|_| self.cloud_tools.endpoint_explicit)
        {
            if explicit != recorded {
                return Err(fail(format!(
                    "agent {:?} was created on agentcloud endpoint {recorded:?}; drop --agentcloud-url or pass that endpoint",
                    record.name
                )));
            }
        }
        Ok(recorded)
    }

    /// The session this process acts inside, for attribution decisions.
    fn ambient(&self) -> Option<&str> {
        self.cloud_tools
            .ambient_session
            .as_deref()
            .filter(|session| !session.is_empty())
    }

    /// The exact context handed to children: a known value, or `None` to inherit unchanged.
    fn child_session(&self) -> Option<&str> {
        self.cloud_tools.ambient_session.as_deref()
    }

    /// The endpoint for a new session: `--agentcloud-url`, else the environment (both supplied
    /// by the caller), else agentcloudctl's documented production default.
    fn default_endpoint(&self) -> String {
        self.cloud_tools
            .endpoint
            .clone()
            .unwrap_or_else(|| DEFAULT_AGENTCLOUD_ENDPOINT.to_owned())
    }

    /// Resolve the endpoint for a mutating command, saving it into a record that lacks one.
    fn persist_endpoint(&self, record: &mut AgentRecord) -> Result<String> {
        self.persist_endpoint_writing(record, |manager, record| manager.save(record))
    }

    /// [`Self::persist_endpoint`] for the stop that prepared this
    /// lane's departure, which owns the marker standing over it.
    fn persist_endpoint_as_owner(&self, record: &mut AgentRecord) -> Result<String> {
        self.persist_endpoint_writing(record, |manager, record| manager.save_as_owner(record))
    }

    /// [`Self::persist_endpoint`] for a send. The endpoint is the
    /// send's bookkeeping rather than the caller's ask, so a pinned
    /// lane keeps the bytes its journal or stop judged, the send
    /// goes to the resolved endpoint anyway, and the skip is a
    /// warning rather than a prompt nobody delivered.
    fn persist_endpoint_skipping_pinned(&self, record: &mut AgentRecord) -> Result<String> {
        self.persist_endpoint_writing(record, |manager, record| {
            if let Some(reason) = manager.save_skipping_pinned(record)? {
                eprintln!(
                    "agentctl: warning: the agentcloud endpoint wasn't recorded for {:?}, because {reason}",
                    record.name
                );
            }
            Ok(())
        })
    }

    fn persist_endpoint_writing(
        &self,
        record: &mut AgentRecord,
        write: impl FnOnce(&Self, &AgentRecord) -> Result<()>,
    ) -> Result<String> {
        let endpoint = self.cloud_endpoint(record)?;
        let cloud = record.agentcloud.as_mut().expect("cloud record");
        if cloud.endpoint.is_none() {
            cloud.endpoint = Some(endpoint.clone());
            write(self, record)?;
        }
        Ok(endpoint)
    }

    /// `agentctl --registry REGISTRY ...`, so a printed command addresses this exact registry.
    pub(super) fn agentctl_command(&self, arguments: &[&str]) -> String {
        let registry = self.registry.display().to_string();
        let mut words = vec!["agentctl", "--registry", registry.as_str()];
        words.extend_from_slice(arguments);
        shell_command(&words)
    }

    /// `agentcloudctl VERB --ws-url ENDPOINT ...` with the executable agentctl itself runs.
    fn agentcloudctl_command(&self, verb: &str, endpoint: &str, arguments: &[&str]) -> String {
        let executable = resolve_tool(&self.cloud_tools.agentcloudctl, "--agentcloudctl-bin")
            .unwrap_or_else(|_| self.cloud_tools.agentcloudctl.clone())
            .display()
            .to_string();
        let mut words = vec![executable.as_str(), verb, "--ws-url", endpoint];
        words.extend_from_slice(arguments);
        shell_command(&words)
    }

    /// The manual viewer command: the recorded agentterm, endpoint, and complete session ID.
    /// A recorded endpoint always wins, even over a conflicting explicit flag, because the
    /// session lives there; a record without one uses the validated resolution chain.
    fn viewer_command(&self, record: &AgentRecord, session: &str) -> Result<String> {
        let cloud = record.cloud()?;
        let endpoint = match cloud.endpoint.clone() {
            Some(recorded) => recorded,
            None => self.cloud_endpoint(record)?,
        };
        Ok(shell_command(&[
            cloud.agentterm.as_str(),
            "--ws-url",
            &endpoint,
            "-s",
            session,
        ]))
    }

    /// Apply the project workspace policy to automated input and terminal reads, exactly as
    /// for a local agent: the agent's tab must be live in the configured workspace.
    fn cloud_workspace_policy(&self, record: &AgentRecord) -> Result<()> {
        let Some(expected) = self.project_workspace()? else {
            return Ok(());
        };
        let agent_name = &record.name;
        let stop = self.agentctl_command(&["stop", agent_name]);
        let pane = record.pane_id.as_deref().and_then(|pane_id| {
            self.client
                .panes()
                .ok()?
                .into_iter()
                .find(|pane| pane.pane_id == pane_id)
        });
        let Some(pane) = pane else {
            // No terminal tab: nothing can be typed into the wrong
            // workspace, because cloud input travels through the
            // orchestrator, not the tab. A closed `agentterm` tab must
            // never block a send (the tab is only a viewer); operations
            // that truly read the tab refuse on their own.
            return Ok(());
        };
        let actual = self.client.workspace_label(&pane.workspace_id)?;
        if actual != expected {
            return Err(fail(format!(
                "refusing agent {agent_name:?}: its terminal tab is in workspace {actual:?}, but project configuration requires {expected:?}; move the tab into {expected:?} in Herdr, or retire the agent with `{stop}`"
            )));
        }
        Ok(())
    }

    fn cloud_session_of<'r>(&self, record: &'r AgentRecord) -> Result<&'r str> {
        record.cloud()?;
        record.session_value.as_deref().ok_or_else(|| {
            fail(format!(
                "agent {:?} has no recorded agentcloud session; inspect its launch error with `{}`, then archive it with `{}`",
                record.name,
                self.agentctl_command(&["status", &record.name]),
                self.agentctl_command(&["stop", &record.name]),
            ))
        })
    }

    fn cloud_terminal(&self, record: &AgentRecord) -> Value {
        let Some(pane_id) = record.pane_id.as_deref() else {
            return json!({"pane_id": null, "pane_present": false, "agentterm_attached": false});
        };
        let panes = match self.client.panes() {
            Ok(panes) => panes,
            Err(error) => {
                return json!({"pane_id": pane_id, "probe_error": error.to_string()});
            }
        };
        let Some(pane) = panes.iter().find(|pane| pane.pane_id == pane_id) else {
            return json!({"pane_id": pane_id, "pane_present": false, "agentterm_attached": false});
        };
        let identity = record
            .agentcloud
            .as_ref()
            .and_then(|cloud| cloud.terminal_identity.as_ref());
        let mut terminal = json!({
            "pane_id": pane_id,
            "tab_id": pane.tab_id,
            "pane_present": true,
            "in_recorded_tab": Some(&pane.tab_id) == record.tab_id.as_ref(),
            "agentterm_attached": null,
        });
        if let Some(identity) = identity {
            match self.client.pane_runs_command(pane_id, identity) {
                Ok(true) => terminal["agentterm_attached"] = json!(true),
                Ok(false) => match self.cloud_viewer_reexecuted(record, pane_id) {
                    Ok(Some(change)) => {
                        terminal["agentterm_attached"] = json!(true);
                        terminal["viewer_reexecuted"] = viewer_change_json(identity, &change);
                    }
                    Ok(None) => terminal["agentterm_attached"] = json!(false),
                    Err(error) => terminal["probe_error"] = json!(error.to_string()),
                },
                Err(error) => terminal["probe_error"] = json!(error.to_string()),
            }
        }
        terminal
    }

    /// The recorded viewer after it re-executed itself, as an upgrading agentterm does (#933
    /// agentctl-agentcloud-viewer-identity): the same kernel process (boot, PID and start time)
    /// in the pane's foreground, still showing this record's session (`-s SESSION` in its
    /// arguments), with another executable image than the one recorded. Anything else,
    /// including a different program the process exec'd into, is `None`.
    pub(super) fn cloud_viewer_reexecuted(
        &self,
        record: &AgentRecord,
        pane_id: &str,
    ) -> Result<Option<ReexecutedCommand>> {
        let identity = record
            .agentcloud
            .as_ref()
            .and_then(|cloud| cloud.terminal_identity.as_ref());
        let (Some(identity), Some(session)) = (identity, record.session_value.as_deref()) else {
            return Ok(None);
        };
        Ok(self
            .client
            .pane_command_reexecuted(pane_id, identity)?
            .filter(|change| {
                change
                    .argv
                    .windows(2)
                    .any(|pair| pair[0] == "-s" && pair[1] == session)
            }))
    }

    /// One line naming the recorded and current identity of a re-executed viewer, for doctor.
    pub(super) fn cloud_viewer_detail(&self, record: &AgentRecord) -> Option<String> {
        let identity = record.agentcloud.as_ref()?.terminal_identity.as_ref()?;
        let change = self
            .cloud_viewer_reexecuted(record, record.pane_id.as_deref()?)
            .ok()??;
        Some(format!(
            "the agentterm viewer (pid {}) re-executed itself: recorded executable device {} inode {}, now device {} inode {} ({}); `stop` still closes its pane",
            identity.pid,
            identity.executable_device,
            identity.executable_inode,
            change.identity.executable_device,
            change.identity.executable_inode,
            change.executable_path.display()
        ))
    }

    /// Status without attaching to the session: the fleet listing never wakes a dormant session.
    pub(super) fn cloud_status_record(
        &self,
        record: &AgentRecord,
        fleet: &mut FleetCache,
    ) -> Result<Value> {
        let mut result = json!(record);
        result["output"] = json!(self.directory(&record.name)?.join("output.json"));
        result["session_id"] = json!(record.session_value);
        result["terminal"] = self.cloud_terminal(record);
        result["cloud"] = Value::Null;
        // #2990: cloud activity has no established turn semantics, so
        // the idle fields are explicit nulls, never a fabricated clock.
        crate::idle::Measurement::default().apply_to(&mut result);
        let Some(session) = record.session_value.as_deref() else {
            result["agent_status"] = json!("unknown");
            result["probe_error"] = json!("no agentcloud session was recorded for this agent");
            return Ok(result);
        };
        let endpoint = self.cloud_endpoint(record)?;
        match self.cloud_fleet(fleet, &endpoint) {
            Err(error) => {
                result["agent_status"] = json!("unknown");
                result["probe_error"] = json!(error);
            }
            Ok(rows) => match rows.iter().find(|row| row["session_id"] == session) {
                None => {
                    result["agent_status"] = json!("unknown");
                    result["probe_error"] = json!(format!(
                        "session {session} is not in `agentcloudctl list`; the listing is a lagged projection, so retry shortly or run `{}`",
                        self.agentcloudctl_command("inspect", &endpoint, &["--session", session])
                    ));
                }
                Some(row) => {
                    let mut cloud = serde_json::Map::new();
                    for key in [
                        "title",
                        "harness",
                        "workspace",
                        "running",
                        "activity",
                        "attached_nodes",
                        "status",
                        "last_outcome",
                        "resolved_status",
                        "last_activity_unix_ms",
                    ] {
                        if let Some(value) = row.get(key) {
                            cloud.insert(key.to_owned(), value.clone());
                        }
                    }
                    // A queued first prompt on a still-provisioning node is `waiting`, not idle.
                    let activity = row["activity"]
                        .as_str()
                        .filter(|activity| *activity != "idle" && valid_activity(activity));
                    result["agent_status"] = json!(if row["running"] == true {
                        "working"
                    } else {
                        activity.unwrap_or("idle")
                    });
                    result["cloud"] = Value::Object(cloud);
                    result["probe_error"] = Value::Null;
                }
            },
        }
        Ok(result)
    }

    pub(super) fn cloud_send_record(
        &self,
        record: &AgentRecord,
        text: &str,
        message_id: Option<&str>,
        kind: SendKind,
    ) -> Result<Value> {
        let session = self.cloud_session_of(record)?;
        if record.paused {
            return Err(fail(format!(
                "agent {:?} is paused for human input; run `{}` before sending automation input",
                record.name,
                self.agentctl_command(&["resume", &record.name])
            )));
        }
        // The text as a drain would type it (#2804): a chat request's send-time field resolved
        // now, since a journaled send is delivered at once, and the queue's text rule applied, so
        // neither a placeholder nor a NUL or ESC reaches agentcloudctl's argument or the session.
        let resolved = crate::prompt_time::queue_deferred(text, crate::prompt_time::now_millis())
            .map(|queued| queued.text);
        let shown = crate::agent::with_shown_note(resolved.as_deref().unwrap_or(text), None);
        let text: &str = &shown;
        if text.trim().is_empty() {
            return Err(fail("instruction must not be empty"));
        }
        if text.len() > MAX_CLOUD_TEXT_BYTES {
            return Err(fail(format!(
                "agentcloud input exceeds {MAX_CLOUD_TEXT_BYTES} bytes; agentcloudctl sends one argument, so split it into smaller messages"
            )));
        }
        let key = match message_id {
            Some(identifier) if super::message_id(identifier) => identifier.to_owned(),
            Some(_) => {
                return Err(fail(
                    "message id must be 1-255 ASCII letters, digits, dots, underscores, or hyphens and start with a letter or digit",
                ))
            }
            None => {
                let now = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_err(|error| fail(error.to_string()))?;
                format!("agentctl-{}-{}-{}", record.name, now.as_nanos(), std::process::id())
            }
        };
        // Whether this input already stands in `cloud-inputs/`, read
        // under the lifecycle lock every caller holds and before the
        // attempt is noted. A retry of an unknown attempt is a
        // duplicate ID, not new work, however the journal answers it.
        let existed = self
            .cloud_input_path(&record.name, &key)
            .is_ok_and(|path| path.exists());
        let caller = self
            .cloud_tools
            .caller_session
            .as_deref()
            .filter(|caller| *caller != session);
        if caller.is_some_and(|caller| !valid_session_id(caller)) {
            return Err(fail(
                "--from-session must be a complete lowercase agentcloud session UUID",
            ));
        }
        let goal = text.trim_start().starts_with("/goal");
        let endpoint = self.cloud_endpoint(record)?;
        let human_retry = || {
            self.agentctl_command(&[
                "--agentcloud-url",
                &endpoint,
                "--from-session",
                "",
                "send",
                &record.name,
                "--message-id",
                &key,
                "--file",
                "PROMPT_FILE",
            ])
        };
        if caller.is_none() {
            if let Some(ambient) = self.ambient().filter(|ambient| *ambient != session) {
                // agentcloudctl deliberately refuses human input to another session from inside
                // an agentcloud session. agentctl does not strip that context to get around it:
                // an agent session must not speak as the owner.
                return Err(fail(format!(
                    "refusing a human send to agent {:?} from inside agentcloud session {ambient}: agentcloudctl rejects human input to another session there, and agentctl will not bypass that attribution guard. Send it as the human from a terminal outside any agentcloud session with `{}`, where PROMPT_FILE holds the text; or send it attributed to this session with --from-session {ambient}",
                    record.name,
                    human_retry()
                )));
            }
        }
        let (verb, arguments, end_of_turn) = match caller {
            // Inside another session, plain `send` is refused: it would journal the text as the
            // human. The attributed peer message arrives on the target as an ordinary input.
            Some(caller) => (
                "send-message",
                vec![
                    "send-message".to_owned(),
                    "--session".to_owned(),
                    caller.to_owned(),
                    "--to".to_owned(),
                    session.to_owned(),
                    "--body".to_owned(),
                    text.to_owned(),
                    "--idempotency-key".to_owned(),
                    key.clone(),
                ],
                None,
            ),
            // A message-initial /goal is consumed at ingress; everything else waits for the turn
            // to end, matching agentctl's deliver-when-ready contract instead of steering it.
            None => {
                let mut arguments = vec![
                    "send".to_owned(),
                    "--session".to_owned(),
                    session.to_owned(),
                    "--text".to_owned(),
                    text.to_owned(),
                    "--idempotency-key".to_owned(),
                    key.clone(),
                ];
                if !goal {
                    arguments.push("--end-of-turn".to_owned());
                }
                ("send", arguments, Some(!goal))
            }
        };
        // agentcloudctl keeps sender-scoped keys for peer messages apart from human-input keys,
        // so a safe retry must repeat the same verb and sender as well as endpoint and key. An
        // empty --from-session selects human attribution (refused inside another session).
        let retry = format!(
            "Retry with `{}`, where PROMPT_FILE holds the same text; agentcloudctl deduplicates that idempotency key only for the same sender and verb",
            self.agentctl_command(&[
                "--agentcloud-url",
                &endpoint,
                "--from-session",
                caller.unwrap_or(""),
                "send",
                &record.name,
                "--message-id",
                &key,
                "--file",
                "PROMPT_FILE",
            ])
        );
        let executable = resolve_tool(&self.cloud_tools.agentcloudctl, "--agentcloudctl-bin")
            .map_err(|error| {
                client_error(format!(
                    "{error}; nothing was sent (message ID {key}). After fixing it, {}",
                    retry.replacen("Retry with", "retry with", 1)
                ))
            })?;
        // A timeout or capture failure can follow the service's durable acceptance, so every
        // uncertain outcome carries the same key and retry command as a nonzero exit.
        let arguments = with_endpoint(arguments, &endpoint);
        // Noted before the send, so a send whose outcome is unknown is looked up in the session
        // history later rather than taken as delivered or as never sent (#896).
        self.note_cloud_input(
            &record.name,
            &key,
            CloudInputState::Attempted,
            None,
            Some(kind),
        )?;
        let run = run_tool(
            &executable,
            &arguments,
            control_timeout(),
            self.child_session(),
        )
        .map_err(|error| {
            client_error(format!(
                "{error}; the input may or may not have been delivered (message ID {key}). {retry}"
            ))
        })?;
        if run.code != Some(0) {
            return Err(client_error(format!(
                "{}; the input may or may not have been delivered (message ID {key}). {retry}",
                failure(verb, &run)
            )));
        }
        // agentcloudctl exits 0 only once the input is durably journaled, and prints its seq:
        // the input is in the session's history, which is the evidence `message_state` asks for.
        let seq = (verb == "send").then(|| durable_seq(&run.stdout)).flatten();
        self.note_cloud_input(
            &record.name,
            &key,
            CloudInputState::Accepted,
            seq,
            Some(kind),
        )?;
        if !existed {
            self.clear_finished_for_new_work(record, kind);
        }
        Ok(json!({
            "name": record.name,
            "session_id": session,
            "message_id": key,
            "outcome": "journaled",
            "seq": seq,
            "delivery": verb,
            "from_session": caller,
            "end_of_turn": end_of_turn,
            "agentcloud": excerpt(&run.stdout),
        }))
    }

    /// The file that records what became of the input `message_id` sent to agent `agent_name`
    /// (#896 chat-receipt-needs-evidence): one per input, in the agent's `cloud-inputs/`.
    fn cloud_input_path(&self, agent_name: &str, message_id: &str) -> Result<PathBuf> {
        Ok(self
            .directory(agent_name)?
            .join(CLOUD_INPUTS_DIRECTORY)
            .join(format!("{message_id}.json")))
    }

    /// Record that the input `message_id` to agent `agent_name` is about to be sent, or was
    /// journaled by agentcloud at `seq`.
    fn note_cloud_input(
        &self,
        agent_name: &str,
        message_id: &str,
        state: CloudInputState,
        seq: Option<u64>,
        kind: Option<SendKind>,
    ) -> Result<()> {
        let path = self.cloud_input_path(agent_name, message_id)?;
        // Cloud is a transport, never a kind, and this record is the
        // only one contact proof can read for a cloud subject. A
        // later history proof names no kind of its own, so it keeps
        // the one the send recorded rather than erasing the
        // difference between an owner prompt and a digest.
        let kind = kind.or_else(|| {
            agent::read_private_json(&path).ok().and_then(|noted| {
                noted
                    .get("send_kind")
                    .filter(|value| !value.is_null())
                    .map(|value| {
                        value
                            .as_str()
                            .and_then(SendKind::parse)
                            .unwrap_or(SendKind::Unknown)
                    })
            })
        });
        if let Some(parent) = path.parent() {
            use std::os::unix::fs::DirBuilderExt;
            fs::DirBuilder::new()
                .mode(0o700)
                .recursive(true)
                .create(parent)
                .map_err(|error| fail(format!("{}: {error}", parent.display())))?;
        }
        let at = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|error| fail(error.to_string()))?
            .as_millis();
        agent::atomic_json(
            &path,
            &json!({
                "schema": CLOUD_INPUT_SCHEMA,
                "message_id": message_id,
                "state": state.as_str(),
                "seq": seq,
                "send_kind": kind.map(SendKind::as_str),
                "at_millis": u64::try_from(at).unwrap_or(u64::MAX),
            }),
        )
        .map_err(|error| fail(error.to_string()))
    }

    /// Whether a `cloud-inputs/` record proves `message_id` was accepted: this schema, this
    /// message, and the accepted state a journaled send or a session history showing the
    /// input recorded. An attempted, foreign, or malformed record proves nothing.
    fn noted_cloud_input_accepted(noted: &Value, message_id: &str) -> bool {
        noted["schema"] == CLOUD_INPUT_SCHEMA
            && noted["message_id"] == message_id
            && noted["state"] == CloudInputState::Accepted.as_str()
    }

    /// Whether agent `agent_name`'s `cloud-inputs/` proves `message_id` was accepted (#2615
    /// chat-receipt-reaction-missing). This is the whole proof for a prompt no queue record
    /// processed: an unknown TUI's agentterm view, whose failed queue prompt the session
    /// history showed ([`Self::viewed_message_state`]), and a cloud agent's journaled input.
    /// `agent_name` is the agent's current name, as every other `cloud-inputs/`
    /// reader and writer here takes from its record: the one caller holding a
    /// possibly kept old name resolves it first ([`Self::verified_submission`]).
    pub(super) fn cloud_input_accepted(&self, agent_name: &str, message_id: &str) -> bool {
        if !super::message_id(message_id) {
            return false;
        }
        self.cloud_input_path(agent_name, message_id)
            .ok()
            .and_then(|path| agent::read_private_json(&path).ok())
            .is_some_and(|noted| Self::noted_cloud_input_accepted(&noted, message_id))
    }

    /// What became of the input `message_id` to cloud agent `record`, from evidence alone (#896
    /// chat-receipt-needs-evidence): `Processed` once agentcloud journaled it, which a send
    /// that exited 0 recorded, or the session history shows under that idempotency key;
    /// otherwise `None`, as for an input never sent. A send whose outcome was unknown and that
    /// the history does not show is `None` too, so it is sent again under the same idempotency
    /// key, which agentcloud journals at most once.
    pub(super) fn cloud_message_state(
        &self,
        record: &AgentRecord,
        message_id: &str,
        timeout: Option<Duration>,
    ) -> Result<Option<agent::QueueMessageState>> {
        if !super::message_id(message_id) {
            return Ok(None);
        }
        let path = self.cloud_input_path(&record.name, message_id)?;
        let noted = match agent::read_private_json(&path) {
            Ok(document) => document,
            Err(_) => return Ok(None),
        };
        if Self::noted_cloud_input_accepted(&noted, message_id) {
            return Ok(Some(agent::QueueMessageState::Processed));
        }
        match self.cloud_history_seq(record, message_id, timeout) {
            Ok(Some(seq)) => {
                self.note_cloud_input(
                    &record.name,
                    message_id,
                    CloudInputState::Accepted,
                    Some(seq),
                    None,
                )?;
                Ok(Some(agent::QueueMessageState::Processed))
            }
            Ok(None) | Err(_) => Ok(None),
        }
    }

    /// The agentcloud session that unknown-harness `record`'s pane shows through `agentterm`,
    /// if it does (#852 D).
    pub(super) fn viewed_session_of(&self, record: &AgentRecord) -> Option<ViewedSession> {
        if !crate::unknown_harness::is_unknown(&record.harness) {
            return None;
        }
        viewed_session(&proc_root(), record.pane_id.as_deref()?)
    }

    /// `agentcloudctl history ARGUMENTS --session SESSION` against `endpoint` (the default one
    /// when `None`), its standard output.
    fn session_history(
        &self,
        session: &str,
        endpoint: Option<&str>,
        arguments: &[&str],
        timeout: Option<Duration>,
    ) -> Result<String> {
        let executable = resolve_tool(&self.cloud_tools.agentcloudctl, "--agentcloudctl-bin")?;
        let mut words = vec!["history".to_owned()];
        words.extend(arguments.iter().map(|word| (*word).to_owned()));
        words.extend(["--session".to_owned(), session.to_owned()]);
        let endpoint = endpoint.map_or_else(|| self.default_endpoint(), str::to_owned);
        let run = run_tool(
            &executable,
            &with_endpoint(words, &endpoint),
            // Both bounds hold: the caller's remaining deadline (#3073)
            // and the manager's pass budget for cloud reads (#3100),
            // never past the ordinary control timeout.
            history_timeout(timeout).min(self.cloud_list_timeout.unwrap_or_else(control_timeout)),
            self.child_session(),
        )?;
        if run.code != Some(0) {
            return Err(client_error(failure("history", &run)));
        }
        Ok(run.stdout)
    }

    /// The queue state of `message_id` for unknown-harness `record`, as `queued` says, unless
    /// its pane is an agentterm view of an agentcloud session (#852 D): then a prompt the pane
    /// path could not prove submitted (failed, as possibly submitted) is `Processed` once the
    /// session's history shows its text, which `cloud-inputs/` then records.
    pub(super) fn viewed_message_state(
        &self,
        record: &AgentRecord,
        message_id: &str,
        queued: Option<agent::QueueMessageState>,
        timeout: Option<Duration>,
    ) -> Result<Option<agent::QueueMessageState>> {
        if queued != Some(agent::QueueMessageState::Failed) || !super::message_id(message_id) {
            return Ok(queued);
        }
        let Some(view) = self.viewed_session_of(record) else {
            return Ok(queued);
        };
        let noted = agent::read_private_json(&self.cloud_input_path(&record.name, message_id)?);
        if noted.is_ok_and(|noted| Self::noted_cloud_input_accepted(&noted, message_id)) {
            return Ok(Some(agent::QueueMessageState::Processed));
        }
        let failed = agent_queue::queue::QueueDirectories::new(&self.queue(&record.name)?)
            .failed
            .join(format!("{message_id}.json"));
        let Some(document) = agent_queue::queue::load_message(&failed).ok() else {
            return Ok(queued);
        };
        let Some(text) = document
            .get("text")
            .and_then(Value::as_str)
            .map(str::to_owned)
        else {
            return Ok(queued);
        };
        let kind = Some(agent_queue::schema::map_send_kind(&document));
        let limit = CLOUD_HISTORY_INPUTS.to_string();
        let raw = match self.session_history(
            &view.session,
            view.endpoint.as_deref(),
            &["--type", "user_input", "--last", &limit, "--raw"],
            timeout,
        ) {
            Ok(raw) => raw,
            Err(_) => return Ok(queued),
        };
        match history_seq_of_text(&raw, &text) {
            Some(seq) => {
                self.note_cloud_input(
                    &record.name,
                    message_id,
                    CloudInputState::Accepted,
                    Some(seq),
                    kind,
                )?;
                Ok(Some(agent::QueueMessageState::Processed))
            }
            None => Ok(queued),
        }
    }

    /// The reply text of the agentcloud session that unknown-harness `record`'s pane views
    /// through agentterm, from the session's history: its last `lines` rows (#852 D).
    pub(super) fn viewed_capture(
        &self,
        view: &ViewedSession,
        lines: usize,
        timeout: Option<Duration>,
    ) -> Result<String> {
        let raw = self.session_history(
            &view.session,
            view.endpoint.as_deref(),
            &["--raw", "--last", "300"],
            timeout,
        )?;
        let text = reply_text_from_history(&raw);
        let all: Vec<&str> = text.lines().collect();
        let start = all.len().saturating_sub(lines.max(1));
        Ok(all[start..].join("\n"))
    }

    /// The durable seq of the newest input the session history of `record` holds under the
    /// idempotency key `message_id`, among its last [`CLOUD_HISTORY_INPUTS`] inputs.
    fn cloud_history_seq(
        &self,
        record: &AgentRecord,
        message_id: &str,
        timeout: Option<Duration>,
    ) -> Result<Option<u64>> {
        let session = self.cloud_session_of(record)?;
        let endpoint = self.cloud_endpoint(record)?;
        let executable = resolve_tool(&self.cloud_tools.agentcloudctl, "--agentcloudctl-bin")?;
        let arguments = with_endpoint(
            vec![
                "history".to_owned(),
                "--session".to_owned(),
                session.to_owned(),
                "--type".to_owned(),
                "user_input".to_owned(),
                "--last".to_owned(),
                CLOUD_HISTORY_INPUTS.to_string(),
                "--raw".to_owned(),
            ],
            &endpoint,
        );
        let run = run_tool(
            &executable,
            &arguments,
            history_timeout(timeout),
            self.child_session(),
        )?;
        if run.code != Some(0) {
            return Err(client_error(failure("history", &run)));
        }
        Ok(history_seq(&run.stdout, message_id))
    }

    /// Durably journal one input through `agentcloudctl send`.
    pub fn send_cloud(
        &self,
        agent_name: &str,
        text: &str,
        message_id: Option<&str>,
    ) -> Result<Value> {
        self.send_cloud_core(agent_name, text, message_id, None, SendKind::Ordinary)
    }

    /// [`Self::send_cloud`] aimed at one generation (#3015): the token
    /// is checked under the lifecycle lock, so a replacement that won
    /// the lock wait gets no tool call.
    pub(super) fn send_cloud_for_generation(
        &self,
        agent_name: &str,
        text: &str,
        message_id: Option<&str>,
        expected_token: &str,
    ) -> Result<Value> {
        // The delegate roster brief is this path's caller.
        self.send_cloud_for_generation_kind(
            agent_name,
            text,
            message_id,
            expected_token,
            SendKind::Brief,
        )
    }

    /// [`Self::send_cloud_for_generation`] for a prompt of `kind`: a
    /// grant charter is a charter, never a brief.
    pub(super) fn send_cloud_for_generation_kind(
        &self,
        agent_name: &str,
        text: &str,
        message_id: Option<&str>,
        expected_token: &str,
        kind: SendKind,
    ) -> Result<Value> {
        self.send_cloud_core(agent_name, text, message_id, Some(expected_token), kind)
    }

    fn send_cloud_core(
        &self,
        agent_name: &str,
        text: &str,
        message_id: Option<&str>,
        expected_token: Option<&str>,
        kind: SendKind,
    ) -> Result<Value> {
        let _lock = self.lock(agent_name)?;
        let mut record = self.load(agent_name)?;
        check_send_generation(&record, expected_token)?;
        record.cloud()?;
        self.cloud_workspace_policy(&record)?;
        if record.session_value.is_some() && !record.paused {
            self.persist_endpoint_skipping_pinned(&mut record)?;
        }
        self.cloud_send_record(&record, text, message_id, kind)
    }

    /// Wait for the session's current or last run to settle through `agentcloudctl wait`.
    pub(super) fn cloud_wait(&self, agent_name: &str, timeout: Duration) -> Result<Value> {
        let (token, session, endpoint) = {
            let _lock = self.lock(agent_name)?;
            let record = self.load(agent_name)?;
            (
                record.token.clone(),
                self.cloud_session_of(&record)?.to_owned(),
                self.cloud_endpoint(&record)?,
            )
        };
        let milliseconds = u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX);
        let executable = resolve_tool(&self.cloud_tools.agentcloudctl, "--agentcloudctl-bin")?;
        let run = run_tool(
            &executable,
            &with_endpoint(
                vec![
                    "wait".to_owned(),
                    "--session".to_owned(),
                    session.clone(),
                    "--until".to_owned(),
                    "settle".to_owned(),
                    "--timeout-ms".to_owned(),
                    milliseconds.to_string(),
                ],
                &endpoint,
            ),
            timeout.saturating_add(WAIT_MARGIN),
            self.child_session(),
        )?;
        let outcome = run
            .stdout
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .unwrap_or_default()
            .to_owned();
        let _lock = self.lock(agent_name)?;
        let record = self.load(agent_name)?;
        if record.token != token {
            return Err(fail(format!(
                "agent {agent_name:?} was replaced while waiting"
            )));
        }
        match run.code {
            Some(0) => {
                let mut status = self.cloud_status_record(&record, &mut FleetCache::new())?;
                status["cloud_outcome"] = json!(outcome);
                Ok(status)
            }
            Some(1) => Err(fail(format!(
                "agent {agent_name:?} settled without completing its run (agentcloudctl wait printed {outcome:?}, exit 1); read its reply with `{}`",
                self.agentctl_command(&["read", agent_name, "--output", "last"])
            ))),
            Some(2) => Err(fail(format!(
                "agent {agent_name:?}'s run was interrupted (agentcloudctl wait printed {outcome:?}, exit 2); send new input or inspect it with `{}`",
                self.agentctl_command(&["status", agent_name])
            ))),
            Some(3) => Err(fail(format!(
                "timed out or disconnected waiting for agent {agent_name:?} to settle; the outcome is unknown, so run `{}` again or inspect `{}`",
                self.agentctl_command(&["wait", agent_name]),
                self.agentctl_command(&["status", agent_name])
            ))),
            _ => Err(client_error(failure("wait", &run))),
        }
    }

    /// Read the durable final reply (`last`) or the attached terminal (`tail`/`all`).
    pub fn read_cloud(&self, agent_name: &str, lines: usize, output: &str) -> Result<String> {
        let _lock = self.lock(agent_name)?;
        let record = self.load(agent_name)?;
        record.cloud()?;
        let text = match output {
            "last" => {
                let session = self.cloud_session_of(&record)?;
                let executable =
                    resolve_tool(&self.cloud_tools.agentcloudctl, "--agentcloudctl-bin")?;
                let run = run_tool(
                    &executable,
                    &with_endpoint(
                        vec![
                            "output".to_owned(),
                            "--session".to_owned(),
                            session.to_owned(),
                        ],
                        &self.cloud_endpoint(&record)?,
                    ),
                    control_timeout(),
                    self.child_session(),
                )?;
                if run.code != Some(0) {
                    return Err(client_error(format!(
                        "{}; a session with no settled run has no final reply yet, so check `{}`",
                        failure("output", &run),
                        self.agentctl_command(&["status", agent_name])
                    )));
                }
                run.stdout
            }
            "tail" | "all" => {
                self.cloud_workspace_policy(&record)?;
                let pane_id = record
                    .pane_id
                    .as_deref()
                    .filter(|pane_id| {
                        self.client.panes().is_ok_and(|panes| {
                            panes.iter().any(|pane| {
                                pane.pane_id == *pane_id && Some(&pane.tab_id) == record.tab_id.as_ref()
                            })
                        })
                    })
                    .ok_or_else(|| {
                        fail(format!(
                            "agent {agent_name:?} has no live terminal tab; read its durable reply with `{}`",
                            self.agentctl_command(&["read", agent_name, "--output", "last"])
                        ))
                    })?;
                self.client.read(pane_id, "recent", Some(lines))?
            }
            _ => {
                return Err(fail(
                    "agentcloud agents support --output last, tail, or all; since_turn requires a headless transcript",
                ))
            }
        };
        self.snapshot(&record, &text)?;
        Ok(text)
    }

    /// What a chat bridge reads of a cloud agent: the session's own recent
    /// assistant text (its journal's text blocks), bounded to the last
    /// `lines` lines. The caller holds the agent's lock. A session whose
    /// journal cannot be read answers with the probe error, so a bridge
    /// pass fails loudly instead of scanning an empty screen forever.
    pub(super) fn cloud_capture_record(
        &self,
        record: &AgentRecord,
        lines: usize,
        timeout: Option<Duration>,
    ) -> Result<String> {
        let session = self.cloud_session_of(record)?;
        let executable = resolve_tool(&self.cloud_tools.agentcloudctl, "--agentcloudctl-bin")?;
        let run = run_tool(
            &executable,
            &with_endpoint(
                vec![
                    "history".to_owned(),
                    "--raw".to_owned(),
                    "--last".to_owned(),
                    "300".to_owned(),
                    "--session".to_owned(),
                    session.to_owned(),
                ],
                &self.cloud_endpoint(record)?,
            ),
            history_timeout(timeout),
            self.child_session(),
        )?;
        if run.code != Some(0) {
            return Err(client_error(failure("history", &run)));
        }
        let text = reply_text_from_history(&run.stdout);
        let all: Vec<&str> = text.lines().collect();
        let start = all.len().saturating_sub(lines.max(1));
        Ok(all[start..].join("\n"))
    }

    /// The pane a cloud agent's bridge bookkeeping names: its recorded
    /// `agentterm` pane, with the session's orchestrator-reported status in
    /// place of Herdr's harness detection (the pane runs `agentterm`, which
    /// Herdr never reports as a harness). Only the identity fields the
    /// bridge compares are promised; `agent` stays `None`.
    /// [`turn_from_history`] for cloud `record`'s session, or why its history is unreadable.
    /// Budgeted cloud health turn (#3100): journal turn plus typed cause.
    pub(crate) fn cloud_health_turn(
        &self,
        name: &str,
        token: Option<&str>,
        session_id: Option<&str>,
    ) -> Result<Value> {
        let record = self.load(name)?;
        if !cloud_identity_ok(token, &record.token) {
            return Err(fail("cloud record was replaced since the listing"));
        }
        if !matches!(record.lifecycle.as_str(), "running" | "starting") {
            return Err(fail("cloud record is no longer running"));
        }
        let session = self.cloud_session_of(&record)?;
        if session_id.is_none_or(|s| s != session) {
            return Err(fail("cloud session was rebound since the listing"));
        }
        let endpoint = self.cloud_endpoint(&record)?;
        let raw = self.session_history(
            session,
            Some(&endpoint),
            &["--raw", "--type", TURN_EVENTS, "--last", TURN_EVENTS_READ],
            None,
        )?;
        if !valid_cloud_journal(&raw) {
            return Err(fail("cloud journal has no parseable frame"));
        }
        let cause = raw
            .lines()
            .filter(|l| valid_cloud_journal(l))
            .rev()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .find(|f| f["event"]["type"] == "run_finished")
            .and_then(|f| f["event"]["outcome"]["outcome"].as_str().map(str::to_owned))
            .filter(|o| matches!(o.as_str(), "failed" | "error"));
        let validated: Vec<&str> = raw.lines().filter(|l| valid_cloud_journal(l)).collect();
        Ok(json!({"turn": turn_from_history(&validated.join("\n")), "cause": cause}))
    }

    fn cloud_turn(&self, record: &AgentRecord) -> Result<&'static str> {
        let session = self.cloud_session_of(record)?;
        let endpoint = self.cloud_endpoint(record)?;
        let raw = self.session_history(
            session,
            Some(&endpoint),
            &["--raw", "--type", TURN_EVENTS, "--last", TURN_EVENTS_READ],
            None,
        )?;
        Ok(turn_from_history(&raw))
    }

    /// The pane facts of cloud `record` for the chat bridge (#902 cloud-coordinator-reminders):
    /// its recorded agentterm pane, harness `agentcloud`, and the turn its session's own history
    /// shows, `unknown` when that history is unreadable, never a guess from the pane.
    pub(super) fn cloud_pane_info(&self, record: &AgentRecord) -> Result<AgentPaneInfo> {
        let pane_id = record.pane_id.clone().ok_or_else(|| {
            fail(format!(
                "agent {:?} has no recorded agentterm pane; inspect it with `{}`",
                record.name,
                self.agentctl_command(&["status", &record.name])
            ))
        })?;
        let status = self.cloud_turn(record).unwrap_or("unknown");
        Ok(AgentPaneInfo {
            pane_id,
            workspace_id: record.workspace_id.clone().unwrap_or_default(),
            cwd: record.cwd.clone(),
            agent: Some(CLOUD_HARNESS.to_owned()),
            status: status.to_owned(),
            session_agent: Some(record.name.clone()),
            session_value: record.session_value.clone(),
            scroll: None,
            terminal_id: record.terminal_id.clone(),
            tab_id: record.tab_id.clone(),
            reported_status: None,
        })
    }

    /// The registered agentcloud agent running session `session`, when one
    /// is registered here. A best-effort public lookup only: it skips
    /// unreadable records and takes a first duplicate, so it is never
    /// caller proof (#3060 uses the checked caller in `control`).
    pub fn agent_for_cloud_session(&self, session: &str) -> Option<String> {
        if session.is_empty() {
            return None;
        }
        self.registered_names().ok()?.into_iter().find(|name| {
            self.load(name).is_ok_and(|record| {
                record.is_cloud() && record.session_value.as_deref() == Some(session)
            })
        })
    }

    /// Focus the agent's terminal tab after confirming it is still the recorded pane.
    pub(super) fn cloud_attach(&self, record: &AgentRecord) -> Result<Value> {
        let session = self.cloud_session_of(record).ok();
        let pane_id = record.pane_id.as_deref().filter(|pane_id| {
            self.client.panes().is_ok_and(|panes| {
                panes.iter().any(|pane| {
                    pane.pane_id == *pane_id && Some(&pane.tab_id) == record.tab_id.as_ref()
                })
            })
        });
        let Some(pane_id) = pane_id else {
            return Err(fail(match session {
                Some(session) => format!(
                    "agent {:?} has no live terminal tab; attach from any terminal with `{}`",
                    record.name,
                    self.viewer_command(record, session)?
                ),
                None => format!("agent {:?} has no live terminal tab", record.name),
            }));
        };
        self.client.focus_pane(pane_id)?;
        Ok(
            json!({"name": record.name, "pane_id": pane_id, "paused": record.paused, "session_id": session}),
        )
    }

    /// Revalidate the saved pane just before closing it. `Ok(false)` means it already vanished;
    /// a pane that moved or now runs something else is refused so no human's pane is closed.
    fn cloud_pane_still_owned(
        &self,
        record: &AgentRecord,
        saved: &Pane,
        halt_state: &str,
        retry: &str,
    ) -> Result<bool> {
        let agent_name = &record.name;
        let panes = self.client.panes().map_err(|error| {
            fail(format!(
                "cannot recheck the terminal pane before closing it for {agent_name:?}: {error}; {halt_state} and the record retained, so retry `{retry}`"
            ))
        })?;
        let Some(current) = panes.iter().find(|pane| pane.pane_id == saved.pane_id) else {
            return Ok(false);
        };
        if current.tab_id != saved.tab_id || current.workspace_id != saved.workspace_id {
            return Err(fail(format!(
                "refusing to close the terminal pane of {agent_name:?}: it moved to another tab or workspace during stop; {halt_state} and the record retained, so move the pane back or close it yourself, then retry `{retry}`"
            )));
        }
        let identity = record
            .agentcloud
            .as_ref()
            .and_then(|cloud| cloud.terminal_identity.as_ref());
        let viewer = match identity {
            Some(identity) => {
                self.client.pane_runs_command(&saved.pane_id, identity)?
                    || self
                        .cloud_viewer_reexecuted(record, &saved.pane_id)?
                        .is_some()
            }
            None => false,
        };
        if !viewer && !self.client.pane_is_idle_shell(&saved.pane_id)? {
            return Err(fail(format!(
                "refusing to close the terminal pane of {agent_name:?}: it runs something other than the recorded agentterm viewer or its idle shell; {halt_state} and the record retained, so finish or close that process yourself, then retry `{retry}`"
            )));
        }
        Ok(true)
    }

    /// The cloud stop's local guards: the flag that doesn't apply,
    /// Herdr answering, and the recorded pane still where the record
    /// put it. Answers that pane and whether the stop will contact
    /// agentcloud at all.
    fn cloud_stop_guards(
        &self,
        record: &AgentRecord,
        options: &StopOptions,
    ) -> Result<(Option<Pane>, bool)> {
        let agent_name = record.name.clone();
        if options.recover_legacy_adoption {
            return Err(fail(
                "--recover-legacy-adoption applies only to adopted Herdr agents",
            ));
        }
        let panes = self.client.panes().map_err(|error| {
            fail(format!(
                "cannot inspect Herdr before stopping {agent_name:?}: {error}; nothing was halted, closed, or archived"
            ))
        })?;
        let owned = record
            .pane_id
            .as_ref()
            .and_then(|pane_id| panes.iter().find(|pane| &pane.pane_id == pane_id))
            .cloned();
        if let Some(pane) = &owned {
            if Some(&pane.tab_id) != record.tab_id.as_ref()
                || Some(&pane.workspace_id) != record.workspace_id.as_ref()
            {
                return Err(fail(format!(
                    "refusing to stop {agent_name:?}: its terminal pane moved to another tab or workspace; move it back or close it yourself, then retry"
                )));
            }
        }
        // --skip-cloud-halt never contacts agentcloud, so it needs no endpoint and always works.
        // An attach-self record is the caller's own session: halting it would end the caller.
        let attached_self = record
            .agentcloud
            .as_ref()
            .is_some_and(|cloud| cloud.attached_self);
        let contact = record.session_value.is_some() && !options.skip_cloud_halt && !attached_self;
        Ok((owned, contact))
    }

    /// Whether a cloud stop can run, judged without contacting
    /// agentcloud or persisting anything (#3328 review). A handover
    /// asks this before it designates, so the endpoint is resolved
    /// read-only rather than through `persist_endpoint`, and the
    /// archive is checked here even though the stop itself only
    /// reaches it after the halt. The halt, the session archive and
    /// the pane's final ownership proof stay with the stop, because
    /// none of them can be answered without doing them.
    pub(super) fn cloud_stop_preflight(
        &self,
        record: &AgentRecord,
        options: &StopOptions,
    ) -> Result<()> {
        let (_owned, contact) = self.cloud_stop_guards(record, options)?;
        if contact {
            self.cloud_endpoint(record)?;
            resolve_tool(&self.cloud_tools.agentcloudctl, "--agentcloudctl-bin")?;
        }
        self.check_archive_destination(record)?;
        Ok(())
    }

    /// Halt and archive the session, close the recorded terminal pane, and archive the record.
    pub(super) fn cloud_stop(
        &self,
        mut record: AgentRecord,
        options: &StopOptions,
        outcome: &mut StopRouteOutcome,
    ) -> Result<Value> {
        let agent_name = record.name.clone();
        let (owned, contact) = self.cloud_stop_guards(&record, options)?;
        let session = record.session_value.clone();
        let mut retry_arguments = vec!["stop", agent_name.as_str()];
        if options.skip_cloud_halt {
            retry_arguments.push("--skip-cloud-halt");
        }
        let retry = self.agentctl_command(&retry_arguments);
        let attached_self = record
            .agentcloud
            .as_ref()
            .is_some_and(|cloud| cloud.attached_self);
        let endpoint = if contact {
            Some(self.persist_endpoint_as_owner(&mut record)?)
        } else {
            None
        };
        let executable = contact
            .then(|| resolve_tool(&self.cloud_tools.agentcloudctl, "--agentcloudctl-bin"))
            .transpose()?;
        if let (Some(session), Some(executable), Some(endpoint)) = (
            session.as_deref(),
            executable.as_deref(),
            endpoint.as_deref(),
        ) {
            // The halt is irreversible long before archival, and a
            // failed or timed-out halt can't prove the session is
            // still running. A stop that fails after this point keeps
            // its departure marker, and the repeat converges because
            // halt is idempotent. A skipped halt, an attach-self
            // record and a session nobody recorded never reach here,
            // so those routes report only what they do below.
            outcome.crossed();
            let run = run_tool(
                executable,
                &with_endpoint(
                    vec![
                        "halt".to_owned(),
                        "--session".to_owned(),
                        session.to_owned(),
                        "--reason".to_owned(),
                        format!("agentctl stop {agent_name}"),
                    ],
                    endpoint,
                ),
                control_timeout(),
                self.child_session(),
            )?;
            if run.code != Some(0) {
                return Err(client_error(format!(
                    "{}; nothing was closed or archived. Retry `{retry}` (halt is idempotent), or `{}` if the session no longer exists or was retired elsewhere",
                    failure("halt", &run),
                    self.agentctl_command(&["stop", &agent_name, "--skip-cloud-halt"])
                )));
            }
            if let Some(cloud) = record.agentcloud.as_mut() {
                cloud.halted = true;
            }
            self.save_as_owner(&record)?; // the prepared departure is this stop's own pin
        }
        let (archive, destination) = self.archive_destination(&record)?;
        // #2731: every recorded form, conflict and duplicate guards
        // included, under the stop identity lock.
        let native_session_warning = self.last_chance_native_session(&mut record, None);
        let mut snapshot_error = None;
        let mut pane_closed = false;
        if let Some(pane) = &owned {
            match self.bounded_terminal_text(&pane.pane_id) {
                Ok(text) => self.snapshot(&record, &text)?,
                Err(error) => snapshot_error = Some(error.to_string()),
            }
            // The halt and the capture above can take minutes. Prove again, immediately before
            // closing, that the saved pane is still ours: same tab and workspace, running the
            // recorded viewer or back at its idle shell.
            let halt_state = if session.is_none() {
                "no agentcloud session was recorded"
            } else if attached_self {
                "the session was NOT halted (attach-self registered the caller's own session)"
            } else if executable.is_some() {
                "the session is halted"
            } else {
                "the session was NOT halted (--skip-cloud-halt left it untouched)"
            };
            if self.cloud_pane_still_owned(&record, pane, halt_state, &retry)? {
                record.lifecycle = "stopping".to_owned();
                self.save_as_owner(&record)?; // the prepared departure is this stop's own pin
                outcome.crossed();
                self.client.close_pane(&pane.pane_id)?;
                pane_closed = true;
            }
        }
        let mut session_archived = false;
        let mut archive_error = None;
        if let (Some(session), Some(executable), Some(endpoint)) = (
            session.as_deref(),
            executable.as_deref(),
            endpoint.as_deref(),
        ) {
            match run_tool(
                executable,
                &with_endpoint(
                    vec![
                        "archive".to_owned(),
                        "--session".to_owned(),
                        session.to_owned(),
                    ],
                    endpoint,
                ),
                control_timeout(),
                self.child_session(),
            ) {
                Ok(run) if run.code == Some(0) => session_archived = true,
                Ok(run) => archive_error = Some(failure("archive", &run)),
                Err(error) => archive_error = Some(error.to_string()),
            }
        }
        record.lifecycle = "stopped".to_owned();
        self.save_as_owner(&record)?; // the prepared departure is this stop's own pin
                                      // With no pane and no halt, the stopped write is all this
                                      // route does before the rename, and a failed rename can't
                                      // prove it didn't move.
        outcome.crossed();
        self.move_to_archive(&agent_name, &destination, &archive)?;
        outcome.published = true;
        let tab_closed = if !pane_closed {
            Some(false)
        } else {
            self.client.panes().ok().map(|panes| {
                panes
                    .iter()
                    .all(|pane| Some(&pane.tab_id) != record.tab_id.as_ref())
            })
        };
        let halted = executable.is_some();
        let mut stopped = json!({
            "name": agent_name,
            "archive": destination,
            "session_id": session,
            "session_halted": halted,
            "session_archived": session_archived,
            "session_archive_error": archive_error,
            "pane_closed": pane_closed,
            "tab_closed": tab_closed,
            "snapshot_error": snapshot_error,
            "node_lease": match (session.as_deref(), endpoint.as_deref()) {
                (None, _) => "no agentcloud session was recorded".to_owned(),
                (Some(session), Some(endpoint)) => format!(
                    "stop does not release the node reservation; the orchestrator releases a provisioned node's reservation on its own schedule after the halted session goes idle, which can be long after stop returns. Check the reservation line of `{}`",
                    self.agentcloudctl_command("inspect", endpoint, &["--session", session])
                ),
                (Some(_), None) if attached_self => "attach-self registered the caller's own session, so stop left it untouched, including any node reservation".to_owned(),
                (Some(_), None) => "--skip-cloud-halt left the agentcloud session untouched, including any node reservation".to_owned(),
            },
        });
        if let Some(warning) = native_session_warning {
            stopped["native_session_warning"] = json!(warning);
        }
        Ok(stopped)
    }
}

impl<A: ManagedApi + ?Sized> ManagedAgents<'_, A> {
    /// Restart an agentcloud agent in place (R3): halt its session, resume
    /// it from the same session id, and keep the record and pane. Refuses
    /// when no session was recorded.
    pub fn restart_cloud(&self, agent_name: &str) -> Result<Value> {
        // The lifecycle lock this route never took: the session
        // halts and resumes before the record saves, and without
        // the lock neither the pin check nor the save could exclude
        // a journal owner or a departure preparation.
        self.refuse_beside_solo(&self.canonical_name(agent_name)?, "cloud restart")?;
        let _lock = self.lock(agent_name)?;
        let mut record = self.load(agent_name)?;
        // No journal of its own, so no standing pin is this
        // restart's to write beside. It refuses before the halt
        // and its saves below stay guarded.
        self.refuse_pinned_record("cloud restart", &record)?;
        // The one census guards this relaunch too (#2731), on #1603's
        // selection rule: disagreeing selectors refuse by field before
        // anything is halted, and a goal pin or wrapper session alone
        // is no cloud session to halt. The operational pair, top
        // field, launch spec or resume may name it.
        super::revive::refuse_recorded_session_disagreement(&record, "restart")?;
        let Some(session) = record
            .session_value
            .clone()
            .or_else(|| record.effective_native_session().map(|native| native.value))
            .or_else(|| record.resume.clone())
        else {
            let selectors = record.recorded_session_selectors();
            return Err(fail(if selectors.is_empty() {
                format!(
                    "no agentcloud session recorded for '{agent_name}'; refusing to restart without one"
                )
            } else {
                format!(
                    "agent '{agent_name}' names a conversation only in {} and no agentcloud \
                     session this restart can resume; refusing to restart it",
                    selectors
                        .iter()
                        .map(|(field, value)| format!("{field} {value:?}"))
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            }));
        };
        let endpoint = self.persist_endpoint(&mut record)?;
        let executable = resolve_tool(&self.cloud_tools.agentcloudctl, "--agentcloudctl-bin")?;
        for verb in ["halt", "resume"] {
            let run = run_tool(
                &executable,
                &with_endpoint(
                    vec![verb.to_owned(), "--session".to_owned(), session.clone()],
                    &endpoint,
                ),
                control_timeout(),
                self.child_session(),
            )?;
            if run.code != Some(0) {
                return Err(fail(format!(
                    "agentcloud {verb} failed for '{agent_name}': {}; the record was kept",
                    failure(verb, &run)
                )));
            }
        }
        if let Some(cloud) = record.agentcloud.as_mut() {
            cloud.halted = false;
        }
        self.save(&record)?;
        Ok(json!({
            "name": agent_name,
            "action": "restarted",
            "session": session,
            "pane_id": record.pane_id,
        }))
    }
}

fn push_value(arguments: &mut Vec<String>, flag: &str, value: Option<&str>) {
    if let Some(value) = value {
        arguments.extend([flag.to_owned(), value.to_owned()]);
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn a_cloud_send_shows_control_characters_and_resolves_a_send_time_field() {
        // #2804: a NUL failed the agentcloudctl spawn and an ESC was journaled raw; a chat
        // request's send-time placeholder was journaled unresolved.
        let fixture = Fixture::new();
        fixture.list_row(false);
        fixture.start(None).unwrap();
        fixture
            .manager()
            .send_cloud(
                "sub-worker",
                "out: \u{1b}[1mbold\u{1b}[0m\u{0}",
                Some("esc-1"),
            )
            .unwrap();
        let send = fixture.calls().pop().unwrap();
        let text = &send[send.iter().position(|arg| arg == "--text").unwrap() + 1];
        assert!(
            text.starts_with(r"out: \u{1b}[1mbold\u{1b}[0m\u{0}"),
            "{text:?}"
        );
        assert!(
            !text.chars().any(|c| c.is_control() && c != '\n'),
            "{text:?}"
        );
        let request = format!(
            "[from owner via slack C1 · {}]\nplease look",
            crate::prompt_time::deferred_field("2026-10-07T12:45:00Z")
        );
        fixture
            .manager()
            .send_cloud("sub-worker", &request, Some("chat-1"))
            .unwrap();
        let send = fixture.calls().pop().unwrap();
        let text = &send[send.iter().position(|arg| arg == "--text").unwrap() + 1];
        assert!(text.contains("sent: 2026.10.07"), "{text:?}");
        assert!(!text.contains('\u{1}'), "{text:?}");
    }
    use super::*;
    use crate::error::{AdapterError, Result as AdapterResult};
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

    static SEQUENCE: AtomicU64 = AtomicU64::new(0);
    const SESSION: &str = "0b7c9a2e-1f3d-4c5b-8a69-2d4e6f8a0b1c";
    const ENDPOINT: &str = "wss://orchestrator.test/ws/chat";

    /// Herdr stand-in: one tab per start, a pinned terminal identity, and recorded closes.
    #[derive(Default)]
    struct Herdr {
        panes: Mutex<Vec<Pane>>,
        environments: Mutex<Vec<Vec<String>>>,
        commands: Mutex<Vec<(String, PathBuf, Vec<String>)>>,
        closed: Mutex<Vec<String>>,
        focused: Mutex<Vec<String>>,
        fail_command: AtomicBool,
        detached: AtomicBool,
        /// Label reported for every workspace; `None` means `subagents`.
        label: Mutex<Option<String>>,
        /// Label to switch to while the viewer starts, modelling the tab leaving its workspace.
        relabel_on_command: Mutex<Option<String>>,
        labels: Mutex<Vec<String>>,
        /// Move the recorded pane to a human's tab while its output is being captured.
        move_on_read: AtomicBool,
        /// The pane runs some foreground process other than the recorded viewer or a shell.
        busy_foreign: AtomicBool,
        /// The recorded viewer process re-executed itself into this image and argument vector.
        reexecuted: Mutex<Option<Vec<String>>>,
    }

    fn identity() -> CustomProcessIdentity {
        CustomProcessIdentity {
            version: 1,
            boot_id: "11111111-2222-3333-4444-555555555555".to_owned(),
            pid: 4343,
            starttime_ticks: 77,
            executable_device: 5,
            executable_inode: 9,
        }
    }

    fn unused<T>() -> AdapterResult<T> {
        Err(AdapterError::unavailable(
            "agentcloud agents never use Herdr harness control",
        ))
    }

    impl AgentApi for Herdr {
        fn panes(&self) -> AdapterResult<Vec<Pane>> {
            Ok(self.panes.lock().unwrap().clone())
        }
        fn pane_info(&self, _: &str) -> AdapterResult<AgentPaneInfo> {
            unused()
        }
        fn workspace_label(&self, _: &str) -> AdapterResult<String> {
            Ok(self
                .label
                .lock()
                .unwrap()
                .clone()
                .unwrap_or_else(|| "subagents".to_owned()))
        }
        fn run(&self, _: &str, _: &str) -> AdapterResult<()> {
            unused()
        }
        fn wait_agent_status(&self, _: &str, _: &str, _: u64) -> AdapterResult<()> {
            unused()
        }
        fn read(&self, _: &str, _: &str, _: Option<usize>) -> AdapterResult<String> {
            if self.move_on_read.swap(false, Ordering::Relaxed) {
                for pane in self.panes.lock().unwrap().iter_mut() {
                    pane.tab_id = "human-tab".to_owned();
                }
            }
            Ok("agentterm screen".to_owned())
        }
    }

    impl ManagedApi for Herdr {
        fn workspace_id_for_label(&self, label: &str) -> AdapterResult<Option<String>> {
            self.labels.lock().unwrap().push(label.to_owned());
            Ok(Some("workspace".to_owned()))
        }
        fn create_workspace(
            &self,
            _: &str,
            _: &str,
            _: &[String],
        ) -> AdapterResult<(String, String, String)> {
            unused()
        }
        fn create_tab(&self, _: &str, _: &str, _: &str, _: &[String]) -> AdapterResult<String> {
            unused()
        }
        fn create_tab_with_pane(
            &self,
            workspace: &str,
            _: &str,
            _: &str,
            environment: &[String],
        ) -> AdapterResult<(String, String)> {
            self.environments.lock().unwrap().push(environment.to_vec());
            self.panes.lock().unwrap().push(Pane {
                pane_id: "cloud-pane".to_owned(),
                tab_id: "cloud-tab".to_owned(),
                workspace_id: workspace.to_owned(),
            });
            Ok(("cloud-tab".to_owned(), "cloud-pane".to_owned()))
        }
        fn close_pane(&self, pane: &str) -> AdapterResult<()> {
            self.closed.lock().unwrap().push(pane.to_owned());
            self.panes
                .lock()
                .unwrap()
                .retain(|entry| entry.pane_id != pane);
            Ok(())
        }
        fn focus_pane(&self, pane: &str) -> AdapterResult<()> {
            self.focused.lock().unwrap().push(pane.to_owned());
            Ok(())
        }
        fn rename_tab(&self, _: &str, _: &str) -> AdapterResult<()> {
            Ok(())
        }
        fn start_agent(
            &self,
            _: &str,
            _: &str,
            _: &str,
            _: &[String],
            _: Duration,
        ) -> AdapterResult<()> {
            unused()
        }
        fn start_pane_command(
            &self,
            pane: &str,
            executable: &Path,
            arguments: &[String],
            _: Duration,
        ) -> AdapterResult<CustomProcessIdentity> {
            self.commands.lock().unwrap().push((
                pane.to_owned(),
                executable.to_owned(),
                arguments.to_vec(),
            ));
            if self.fail_command.load(Ordering::Relaxed) {
                return Err(AdapterError::unavailable(
                    "agentterm was not the foreground process",
                ));
            }
            if let Some(label) = self.relabel_on_command.lock().unwrap().take() {
                *self.label.lock().unwrap() = Some(label);
            }
            Ok(identity())
        }
        fn pane_runs_command(
            &self,
            _: &str,
            recorded: &CustomProcessIdentity,
        ) -> AdapterResult<bool> {
            Ok(*recorded == identity() && !self.detached.load(Ordering::Relaxed))
        }
        fn pane_is_idle_shell(&self, _: &str) -> AdapterResult<bool> {
            Ok(!self.busy_foreign.load(Ordering::Relaxed))
        }
        fn agent_names(&self) -> AdapterResult<BTreeMap<String, String>> {
            Ok(BTreeMap::new())
        }
        fn tab_labels(&self, _: &str) -> AdapterResult<BTreeMap<String, String>> {
            Ok(BTreeMap::from([(
                "cloud-tab".to_owned(),
                "sub-worker".to_owned(),
            )]))
        }
        fn pane_command_reexecuted(
            &self,
            _: &str,
            recorded: &CustomProcessIdentity,
        ) -> AdapterResult<Option<ReexecutedCommand>> {
            Ok(self.reexecuted.lock().unwrap().clone().map(|argv| {
                let mut identity = recorded.clone();
                identity.executable_inode += 1;
                ReexecutedCommand {
                    identity,
                    executable_path: PathBuf::from("/opt/agentterm/bin/agentterm"),
                    argv,
                }
            }))
        }
        fn agent_pane(&self, _: &str) -> AdapterResult<String> {
            unused()
        }
        fn report_agent_session(&self, _: &str, _: &str, _: &str, _: &str) -> AdapterResult<()> {
            unused()
        }
        fn send_keys(&self, _: &str, _: &str) -> AdapterResult<()> {
            unused()
        }
        fn close_tab(&self, _: &str) -> AdapterResult<()> {
            panic!("agentcloud stop must close exactly the recorded pane")
        }
    }

    /// A fake `agentcloudctl` that records each argv and replays per-verb canned responses.
    const FAKE_AGENTCLOUDCTL: &str = r#"#!/bin/sh
dir=$(cd "$(dirname "$0")" && pwd)
verb=$1
mkdir -p "$dir/calls"
n=$(ls "$dir/calls" | wc -l | tr -d ' ')
for arg in "$@"; do printf '%s\0' "$arg"; done > "$dir/calls/$(printf %04d "$n")-$verb"
mkdir -p "$dir/env"
printf '%s' "${AGENTCLOUD_SESSION_ID-<unset>}" > "$dir/env/$(printf %04d "$n")-$verb"
# agentcloudctl's own guard: inside a session, human `send` may only target that session.
if [ "$verb" = send ] && [ -n "${AGENTCLOUD_SESSION_ID:-}" ]; then
  target=""; previous=""
  for arg in "$@"; do [ "$previous" = --session ] && target=$arg; previous=$arg; done
  if [ "$target" != "$AGENTCLOUD_SESSION_ID" ]; then
    echo "agentcloudctl: refusing this send: it runs inside session $AGENTCLOUD_SESSION_ID and targets session $target" >&2
    exit 1
  fi
fi
if [ -f "$dir/responses/$verb.exit-second" ]; then
  count=$(ls "$dir/calls" | grep -c -- "-$verb$" || true)
  if [ "$count" -ge 2 ]; then
    echo "agentcloudctl: the service didn't answer" >&2
    exit "$(cat "$dir/responses/$verb.exit-second")"
  fi
fi
[ -f "$dir/responses/$verb.stdout" ] && cat "$dir/responses/$verb.stdout"
[ -f "$dir/responses/$verb.sleep" ] && sleep "$(cat "$dir/responses/$verb.sleep")"
[ -f "$dir/responses/$verb.stderr" ] && cat "$dir/responses/$verb.stderr" >&2
[ -f "$dir/responses/$verb.exit" ] && exit "$(cat "$dir/responses/$verb.exit")"
exit 0
"#;

    /// Every agentcloudctl call in these tests is a real subprocess admitted to the process-wide
    /// plugin cleanup registry (32 slots), which the plugin, client, and chat tests also use.
    /// Running the cloud tests one at a time keeps their share to one or two admissions, so a
    /// default parallel `cargo test` cannot saturate it; the product limit is unchanged.
    static SUBPROCESS_TESTS: Mutex<()> = Mutex::new(());

    thread_local! {
        static SUBPROCESS_TURNS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }

    /// One test's turn; re-entrant on its thread, since some tests hold two fixtures.
    struct SubprocessTurn {
        _guard: Option<std::sync::MutexGuard<'static, ()>>,
    }

    impl SubprocessTurn {
        fn take() -> Self {
            let first = SUBPROCESS_TURNS.with(|turns| {
                turns.set(turns.get() + 1);
                turns.get() == 1
            });
            Self {
                _guard: first.then(|| {
                    SUBPROCESS_TESTS
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                }),
            }
        }
    }

    impl Drop for SubprocessTurn {
        fn drop(&mut self) {
            SUBPROCESS_TURNS.with(|turns| turns.set(turns.get() - 1));
        }
    }

    struct Fixture {
        root: PathBuf,
        herdr: Herdr,
        /// Declared last so the turn is released only after everything else is dropped.
        _turn: SubprocessTurn,
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    impl Fixture {
        fn new() -> Self {
            let turn = SubprocessTurn::take();
            let root = std::env::temp_dir().join(format!(
                "agentctl-cloud-{}-{}",
                std::process::id(),
                SEQUENCE.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(root.join("tools/responses")).unwrap();
            fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
            for (name, body) in [
                ("agentcloudctl", FAKE_AGENTCLOUDCTL),
                ("agentterm", "#!/bin/sh\nexit 0\n"),
            ] {
                let path = root.join("tools").join(name);
                fs::write(&path, body).unwrap();
                fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
            }
            let fixture = Self {
                root,
                herdr: Herdr::default(),
                _turn: turn,
            };
            fixture.respond("create", Some(&format!("{SESSION}\n")), None, None);
            fixture.respond(
                "send",
                Some("delivered: input durable at seq 42\n"),
                None,
                None,
            );
            fixture
        }

        fn respond(
            &self,
            verb: &str,
            stdout: Option<&str>,
            stderr: Option<&str>,
            exit: Option<i32>,
        ) {
            let responses = self.root.join("tools/responses");
            for (suffix, value) in [
                ("stdout", stdout.map(str::to_owned)),
                ("stderr", stderr.map(str::to_owned)),
                ("exit", exit.map(|code| code.to_string())),
            ] {
                let path = responses.join(format!("{verb}.{suffix}"));
                match value {
                    Some(value) => fs::write(path, value).unwrap(),
                    None => {
                        let _ = fs::remove_file(path);
                    }
                }
            }
        }

        fn tools(&self) -> CloudTools {
            CloudTools {
                agentcloudctl: self.root.join("tools/agentcloudctl"),
                agentterm: self.root.join("tools/agentterm"),
                caller_session: None,
                endpoint: Some(ENDPOINT.to_owned()),
                endpoint_explicit: false,
                // Explicitly outside any session, whatever this test process inherited.
                ambient_session: Some(String::new()),
                hostname: Some("node-a.example.test".to_owned()),
            }
        }

        fn manager(&self) -> ManagedAgents<'_, Herdr> {
            ManagedAgents::new(&self.herdr, &self.root.join("registry"))
                .unwrap()
                .with_inherited_workspace(None)
                .with_cloud_tools(self.tools())
        }

        fn options(&self, brief: Option<&str>) -> StartOptions {
            StartOptions {
                workspace_id: Some("workspace".to_owned()),
                harness: CLOUD_HARNESS.to_owned(),
                model: Some("claude-opus".to_owned()),
                brief: brief.map(str::to_owned),
                environment: vec!["TAB_ONLY=literal $(value)".to_owned()],
                cloud: Some(CloudLaunch {
                    harness: Some("claude-code".to_owned()),
                    provision: true,
                    envspec: Some("monorepo".to_owned()),
                    purpose: Some("sub-worker checkout".to_owned()),
                    ..CloudLaunch::default()
                }),
                ..StartOptions::default()
            }
        }

        fn start(&self, brief: Option<&str>) -> Result<Value> {
            self.manager().start_with_reasoning_effort(
                "sub-worker",
                &self.root,
                "high",
                self.options(brief),
            )
        }

        /// Every recorded agentcloudctl argv, in invocation order.
        fn calls(&self) -> Vec<Vec<String>> {
            let directory = self.root.join("tools/calls");
            let Ok(entries) = fs::read_dir(&directory) else {
                return Vec::new();
            };
            let mut names = entries
                .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
                .collect::<Vec<_>>();
            names.sort();
            names
                .iter()
                .map(|name| {
                    fs::read(directory.join(name))
                        .unwrap()
                        .split(|byte| *byte == 0)
                        .filter(|value| !value.is_empty())
                        .map(|value| String::from_utf8(value.to_vec()).unwrap())
                        .collect()
                })
                .collect()
        }

        /// The `AGENTCLOUD_SESSION_ID` each agentcloudctl child received, in invocation order.
        fn child_sessions(&self) -> Vec<String> {
            let directory = self.root.join("tools/env");
            let mut names = fs::read_dir(&directory)
                .map(|entries| {
                    entries
                        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            names.sort();
            names
                .iter()
                .map(|name| fs::read_to_string(directory.join(name)).unwrap())
                .collect()
        }

        fn verbs(&self) -> Vec<String> {
            self.calls()
                .into_iter()
                .map(|call| call[0].clone())
                .collect()
        }

        fn record(&self) -> Value {
            agent::read_private_json(&self.root.join("registry/agents/sub-worker/agent.json"))
                .unwrap()
        }

        fn list_row(&self, running: bool) {
            self.respond(
                "list",
                Some(
                    &json!([
                        {"session_id": "someone-else", "running": true},
                        {"session_id": SESSION, "running": running, "attached_nodes": ["node-a"], "title": "sub-worker", "tokens": {"input_durable": 1}}
                    ])
                    .to_string(),
                ),
                None,
                None,
            );
        }
    }

    fn strings(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    /// The kind the cloud-input record for one send call carries.
    /// Cloud is the transport, so the record has to name the prompt
    /// it transported rather than the way it travelled.
    fn noted_kind(fixture: &Fixture, call: &[String]) -> Value {
        let at = call
            .iter()
            .position(|word| word == "--idempotency-key")
            .unwrap();
        let noted: Value = agent::read_private_json(&fixture.root.join(format!(
            "registry/agents/sub-worker/cloud-inputs/{}.json",
            call[at + 1]
        )))
        .unwrap();
        noted["send_kind"].clone()
    }

    #[test]
    fn start_creates_the_session_then_attaches_agentterm_in_a_new_tab() {
        let fixture = Fixture::new();
        fixture.list_row(true);
        let status = fixture
            .start(Some("Run hostname, then reply DONE."))
            .unwrap();

        let calls = fixture.calls();
        // Owner 358: the cloud orientation (no watcher reads it)
        // stands above the brief in the one --prompt, exact bytes.
        let prompt = crate::orientation::with_brief(
            &crate::orientation::render(
                Some("sub-worker"),
                None,
                &crate::orientation::default_markers(),
                true,
            ),
            "Run hostname, then reply DONE.",
        );
        let mut expected = strings(&[
            "create",
            "--ws-url",
            ENDPOINT,
            "--title",
            "sub-worker",
            "--harness",
            "claude-code",
            "--model",
            "claude-opus",
            "--effort",
            "high",
            "--provision",
            "--envspec",
            "monorepo",
            "--purpose",
            "sub-worker checkout",
            "--prompt",
        ]);
        expected.push(prompt);
        assert_eq!(calls[0], expected);
        assert_eq!(calls[1], ["list", "--ws-url", ENDPOINT]);
        let commands = fixture.herdr.commands.lock().unwrap().clone();
        assert_eq!(commands.len(), 1);
        assert_eq!(commands[0].0, "cloud-pane");
        assert_eq!(
            commands[0].1,
            fs::canonicalize(fixture.root.join("tools/agentterm")).unwrap()
        );
        assert_eq!(
            commands[0].2,
            strings(&["--ws-url", ENDPOINT, "-s", SESSION])
        );
        assert_eq!(
            *fixture.herdr.environments.lock().unwrap(),
            [strings(&["TAB_ONLY=literal $(value)"])]
        );

        assert_eq!(status["lifecycle"], "running");
        assert_eq!(status["adapter"], "agentcloud");
        assert_eq!(status["session_id"], SESSION);
        assert_eq!(
            status["native_session"],
            json!({
                "schema": "agentctl-native-session/v1",
                "agent": CLOUD_HARNESS,
                "value": SESSION,
                "source": "observed",
            })
        );
        assert_eq!(status["reasoning_effort"], "high");
        assert_eq!(status["environment_names"], json!(["TAB_ONLY"]));
        assert_eq!(status["agent_status"], "working");
        assert_eq!(status["cloud"]["attached_nodes"], json!(["node-a"]));
        assert!(status["cloud"].get("tokens").is_none());
        assert_eq!(status["terminal"]["agentterm_attached"], true);
        assert_eq!(status["probe_error"], Value::Null);
        assert!(!status.to_string().contains("literal $(value)"));

        let record = fixture.record();
        assert_eq!(record["session_value"], SESSION);
        assert_eq!(record["agentcloud"]["verified"], true);
        assert_eq!(record["agentcloud"]["terminal_identity"]["pid"], 4343);
        assert!(
            !record["arguments"].to_string().contains("reply DONE"),
            "the brief is input, not launch policy"
        );
        assert!(
            !record["arguments"].to_string().contains("orientation"),
            "neither is its orientation"
        );
    }

    #[test]
    fn create_failure_reports_stderr_and_never_opens_a_tab() {
        let fixture = Fixture::new();
        fixture.respond(
            "create",
            None,
            Some("envspec refused: no capacity\n"),
            Some(1),
        );
        let error = fixture.start(Some("task")).unwrap_err();
        let message = error.to_string();
        assert!(message.contains("agentcloudctl create exited 1: envspec refused: no capacity"));
        assert!(message.contains("no agentcloud session was recorded"));
        assert_eq!(error.exit_code(), 69);
        assert!(fixture.herdr.panes.lock().unwrap().is_empty());
        let record = fixture.record();
        assert_eq!(record["lifecycle"], "launch_failed");
        assert_eq!(record["session_value"], Value::Null);

        let stopped = fixture.manager().stop("sub-worker").unwrap();
        assert_eq!(stopped["session_halted"], false);
        assert_eq!(
            fixture.verbs(),
            ["create"],
            "nothing to halt without a session"
        );
    }

    #[test]
    fn invocation_failures_126_and_127_are_failures_not_success() {
        for code in [126, 127] {
            let fixture = Fixture::new();
            fixture.respond("create", Some(&format!("{SESSION}\n")), None, Some(code));
            let message = fixture.start(None).unwrap_err().to_string();
            assert!(
                message.contains(&format!("(exit {code})")),
                "exit {code} was not named: {message}"
            );
            assert_eq!(fixture.record()["lifecycle"], "launch_failed");
            // A printed ID after a failed exit is kept so stop can still halt a possible session.
            assert_eq!(fixture.record()["session_value"], SESSION);
        }
    }

    #[test]
    fn unrecognizable_create_output_is_refused_without_a_tab() {
        let fixture = Fixture::new();
        fixture.respond("create", Some("created!\nsee the inbox\n"), None, None);
        let message = fixture.start(None).unwrap_err().to_string();
        assert!(message.contains("no recognizable session ID"));
        assert!(message.contains("agentcloudctl list"));
        assert!(fixture.herdr.panes.lock().unwrap().is_empty());
    }

    #[test]
    fn a_cloud_prompt_names_the_manager_and_counts_the_orientation() {
        // The record doesn't exist when the prompt is composed, so
        // the manager comes from the prepared edges and the
        // designation (owner 358). A brief that fits alone and
        // doesn't fit taught refuses before any session exists.
        let fixture = Fixture::new();
        fixture.list_row(true);
        fixture.start(None).unwrap();
        let template = fixture.record();
        let mut coord = template.clone();
        coord["name"] = json!("coord");
        coord["token"] = json!("coord-generation");
        coord["pane_id"] = json!("coord-pane");
        coord["tab_id"] = json!("coord-tab");
        coord["session_value"] = Value::Null;
        coord["native_session"] = Value::Null;
        coord.as_object_mut().unwrap().remove("managed_by");
        coord.as_object_mut().unwrap().remove("created_by");
        let directory = fixture.root.join("registry/agents/coord");
        DirBuilder::new().mode(0o700).create(&directory).unwrap();
        agent::atomic_json(&directory.join("agent.json"), &coord).unwrap();
        fixture.manager().coordinator_set("coord").unwrap();
        fixture
            .manager()
            .start_with_reasoning_effort(
                "directed",
                &fixture.root,
                "high",
                fixture.options(Some("the task")),
            )
            .unwrap();
        let calls = fixture.calls();
        let create = calls.iter().rev().find(|call| call[0] == "create").unwrap();
        let prompt = &create[create.iter().position(|arg| arg == "--prompt").unwrap() + 1];
        assert_eq!(
            prompt,
            &crate::orientation::with_brief(
                &crate::orientation::render(
                    Some("directed"),
                    Some("coord"),
                    &crate::orientation::default_markers(),
                    true,
                ),
                "the task",
            )
        );
        let calls = fixture.calls().len();
        let brief = "x".repeat(MAX_CLOUD_TEXT_BYTES - 10);
        let error = fixture
            .manager()
            .start_with_reasoning_effort(
                "oversized",
                &fixture.root,
                "high",
                fixture.options(Some(&brief)),
            )
            .unwrap_err()
            .to_string();
        assert!(error.contains("exceeds"), "{error}");
        assert_eq!(fixture.calls().len(), calls, "a session was created anyway");
    }

    #[test]
    fn unverified_create_keeps_the_session_attached_but_fails_loudly() {
        // An ordinary brief rode --prompt, orientation above it, and
        // exit 9 says nothing about whether the session took it.
        // The old wording claimed neither was queued and offered a
        // send, which is how the work would run twice.
        let fixture = Fixture::new();
        fixture.respond(
            "create",
            Some(&format!("{SESSION}\n")),
            Some("node clause did not land on the attach read\n"),
            Some(9),
        );
        let message = fixture.start(Some("task")).unwrap_err().to_string();
        assert!(message.contains("UNVERIFIED"), "{message}");
        assert!(message.contains("may or may not be running"), "{message}");
        assert!(
            message.contains("Look at the attached tab before sending anything"),
            "{message}"
        );
        assert!(!message.contains("NOT queued"), "{message}");
        assert!(!message.contains("deliver work with"), "{message}");
        assert!(message.contains("Do not start it again"), "{message}");
        let record = fixture.record();
        assert_eq!(record["lifecycle"], "running");
        assert_eq!(record["agentcloud"]["verified"], false);
        assert_eq!(fixture.herdr.commands.lock().unwrap().len(), 1);
        // The prompt really did ride create, which is the point.
        assert!(fixture.calls()[0].contains(&"--prompt".to_owned()));

        // A goal is the one definite case: it was withheld, so the
        // send command is safe to offer.
        let fixture = Fixture::new();
        fixture.respond("create", Some(&format!("{SESSION}\n")), None, Some(9));
        let message = fixture
            .start(Some("/goal finish the migration"))
            .unwrap_err()
            .to_string();
        assert!(message.contains("was withheld"), "{message}");
        assert!(message.contains("no orientation was sent"), "{message}");
        assert!(message.contains("deliver work with"), "{message}");
        assert!(!fixture.calls()[0].contains(&"--prompt".to_owned()));
        assert!(!fixture.verbs().iter().any(|verb| verb == "send"));

        // A slash brief may already be running bare; only its
        // orientation definitely wasn't sent.
        let fixture = Fixture::new();
        fixture.respond("create", Some(&format!("{SESSION}\n")), None, Some(9));
        let message = fixture.start(Some("/help")).unwrap_err().to_string();
        assert!(
            message.contains("slash brief rode --prompt into create and may already be running"),
            "{message}"
        );
        assert!(
            message.contains("its orientation was not sent"),
            "{message}"
        );
        assert!(
            message.contains("Look at the attached tab before sending anything"),
            "{message}"
        );
        assert!(!message.contains("deliver work with"), "{message}");
        assert!(!fixture.verbs().iter().any(|verb| verb == "send"));

        // No brief at all keeps the old next steps.
        let fixture = Fixture::new();
        fixture.respond("create", Some(&format!("{SESSION}\n")), None, Some(9));
        let message = fixture.start(None).unwrap_err().to_string();
        assert!(message.contains("deliver work with"), "{message}");
        assert!(!message.contains("brief"), "{message}");
    }

    #[test]
    fn a_cloud_send_that_didnt_succeed_never_claims_nothing_arrived() {
        // After the tool ran, the inner error says the input may or
        // may not have been delivered and prints the idempotent
        // retry. The outer sentence used to say "was not delivered",
        // inviting a hand resend that teaches the agent twice. A
        // policy refusal stays definite, and its test is
        // `a_deferred_startup_goal_rechecks_the_workspace_policy`.
        let check = |message: &str| {
            assert!(
                message.contains("may or may not have been delivered"),
                "{message}"
            );
            assert!(message.contains("--message-id"), "{message}");
            assert!(message.contains("idempotency key"), "{message}");
            assert!(!message.contains("was not delivered"), "{message}");
            assert!(!message.contains("after it was not:"), "{message}");
        };
        // The slash brief's orientation.
        let fixture = Fixture::new();
        fixture.respond("send", None, Some("orchestrator unavailable\n"), Some(1));
        let message = fixture.start(Some("/help")).unwrap_err().to_string();
        assert!(
            message.contains("sending the orientation after it didn't succeed"),
            "{message}"
        );
        check(&message);
        // The goal itself, with no teaching after it.
        let fixture = Fixture::new();
        fixture.respond("send", None, Some("orchestrator unavailable\n"), Some(1));
        let message = fixture
            .start(Some("/goal finish the migration"))
            .unwrap_err()
            .to_string();
        assert!(
            message.contains("sending its /goal brief didn't succeed"),
            "{message}"
        );
        check(&message);
        assert_eq!(
            fixture
                .verbs()
                .iter()
                .filter(|verb| *verb == "send")
                .count(),
            1,
            "no orientation follows a failed goal"
        );
        // The goal landed and only its orientation didn't succeed.
        let fixture = Fixture::new();
        fs::write(fixture.root.join("tools/responses/send.exit-second"), "1").unwrap();
        let message = fixture
            .start(Some("/goal finish the migration"))
            .unwrap_err()
            .to_string();
        assert!(
            message.contains("/goal brief was delivered, but sending the orientation"),
            "{message}"
        );
        check(&message);
        assert_eq!(
            fixture
                .verbs()
                .iter()
                .filter(|verb| *verb == "send")
                .count(),
            2
        );
    }

    #[test]
    fn terminal_attach_failure_keeps_the_live_session_stoppable() {
        let fixture = Fixture::new();
        fixture.herdr.fail_command.store(true, Ordering::Relaxed);
        let message = fixture.start(None).unwrap_err().to_string();
        assert!(message.contains("agentterm did not attach"));
        assert!(message.contains(&format!("agentterm --ws-url {ENDPOINT} -s {SESSION}")));
        assert_eq!(fixture.record()["lifecycle"], "launch_failed");

        let stopped = fixture.manager().stop("sub-worker").unwrap();
        assert_eq!(stopped["session_halted"], true);
        assert_eq!(stopped["pane_closed"], true);
        assert_eq!(fixture.verbs(), ["create", "halt", "archive"]);
    }

    #[test]
    fn goal_briefs_are_sent_after_create_instead_of_as_a_prompt() {
        let fixture = Fixture::new();
        fixture.list_row(false);
        fixture.start(Some("/goal finish the migration")).unwrap();
        let calls = fixture.calls();
        assert!(!calls[0].contains(&"--prompt".to_owned()));
        assert_eq!(calls[1][0], "send");
        assert_eq!(calls[1][6], "/goal finish the migration");
        assert!(!calls[1].contains(&"--end-of-turn".to_owned()));
        // The goal travels bare, so ingress still consumes it; the
        // orientation is the next input, whole (owner 358).
        assert_eq!(calls[2][0], "send");
        assert_eq!(
            calls[2][6],
            crate::orientation::render(
                Some("sub-worker"),
                None,
                &crate::orientation::default_markers(),
                true,
            )
        );
        // The goal is the work, and the teaching behind it isn't.
        assert_eq!(noted_kind(&fixture, &calls[1]), "brief");
        assert_eq!(noted_kind(&fixture, &calls[2]), "orientation");
    }

    #[test]
    fn a_slash_brief_rides_the_prompt_bare_and_its_orientation_follows() {
        let fixture = Fixture::new();
        fixture.list_row(false);
        fixture.start(Some("/help")).unwrap();
        let calls = fixture.calls();
        let prompt = calls[0].iter().position(|arg| arg == "--prompt").unwrap();
        assert_eq!(calls[0][prompt + 1], "/help");
        assert_eq!(calls[1][0], "send");
        assert_eq!(
            calls[1][6],
            crate::orientation::render(
                Some("sub-worker"),
                None,
                &crate::orientation::default_markers(),
                true,
            )
        );
        // No record stands for a brief create carried, and the
        // teaching doesn't borrow its kind to fill the gap.
        assert_eq!(noted_kind(&fixture, &calls[1]), "orientation");
        // And a start with no brief sends nothing at all.
        let fixture = Fixture::new();
        fixture.list_row(false);
        fixture.start(None).unwrap();
        assert!(
            !fixture.verbs().iter().any(|verb| verb == "send"),
            "{:?}",
            fixture.verbs()
        );
        assert!(!fixture.calls()[0].contains(&"--prompt".to_owned()));
    }

    #[test]
    fn missing_tools_are_refused_before_registry_state() {
        let fixture = Fixture::new();
        let manager = ManagedAgents::new(&fixture.herdr, &fixture.root.join("registry"))
            .unwrap()
            .with_cloud_tools(CloudTools {
                agentcloudctl: fixture.root.join("tools/absent-agentcloudctl"),
                ..fixture.tools()
            });
        let message = manager
            .start("sub-worker", &fixture.root, fixture.options(None))
            .unwrap_err()
            .to_string();
        assert!(message.contains("--agentcloudctl-bin"));
        assert!(!fixture.root.join("registry/agents/sub-worker").exists());
    }

    #[test]
    fn launch_settings_refuse_contradictions_and_reserved_arguments() {
        let fixture = Fixture::new();
        for (launch, expected) in [
            (
                CloudLaunch {
                    envspec: Some("monorepo".to_owned()),
                    ..CloudLaunch::default()
                },
                "without provision",
            ),
            (
                CloudLaunch {
                    provision: true,
                    node_id: Some("node-a".to_owned()),
                    ..CloudLaunch::default()
                },
                "choose one",
            ),
            (
                CloudLaunch {
                    workspace: Some("relative/dir".to_owned()),
                    ..CloudLaunch::default()
                },
                "absolute path",
            ),
            (
                CloudLaunch {
                    harness: Some("claude".to_owned()),
                    ..CloudLaunch::default()
                },
                "claude-code",
            ),
        ] {
            let mut options = fixture.options(None);
            options.cloud = Some(launch);
            let message = fixture
                .manager()
                .start("sub-worker", &fixture.root, options)
                .unwrap_err()
                .to_string();
            assert!(
                message.contains(expected),
                "{expected:?} not in {message:?}"
            );
        }
        for (argv, expected) in [
            (strings(&["--prompt=hi"]), "--prompt"),
            (strings(&["--ws-url=ws://elsewhere"]), "--ws-url"),
            (strings(&["--skill", "builder"]), "--option=value"),
            (strings(&["-p"]), "long option"),
        ] {
            let mut options = fixture.options(None);
            options.harness_args = argv;
            let message = fixture
                .manager()
                .start("sub-worker", &fixture.root, options)
                .unwrap_err()
                .to_string();
            assert!(
                message.contains(expected),
                "{expected:?} not in {message:?}"
            );
        }
        let mut options = fixture.options(None);
        options.resume = Some(SESSION.to_owned());
        assert!(fixture
            .manager()
            .start("sub-worker", &fixture.root, options)
            .unwrap_err()
            .to_string()
            .contains("agentterm --ws-url ENDPOINT -s SESSION_ID"));
        assert!(fixture.calls().is_empty());
        assert!(!fixture.root.join("registry/agents/sub-worker").exists());

        let mut options = fixture.options(None);
        options.harness_args = strings(&["--skill=builder", "--narration"]);
        fixture.list_row(false);
        fixture
            .manager()
            .start("sub-worker", &fixture.root, options)
            .unwrap();
        let create = &fixture.calls()[0];
        assert_eq!(
            &create[create.len() - 2..],
            ["--skill=builder", "--narration"]
        );
    }

    #[test]
    fn direct_report_cloud_roster_brief_never_goes_to_a_replacement_that_won_the_lock_wait() {
        // #3015: the cloud arm of the shared generation check. The
        // send is proved waiting on the lifecycle lock before the
        // record is replaced under it, so a token check made before
        // the wait would pass and journal to the replacement.
        let fixture = Fixture::new();
        fixture.list_row(false);
        fixture.start(None).unwrap();
        let manager = fixture.manager();
        let token = manager.load("sub-worker").unwrap().token;
        manager
            .send_cloud_for_generation("sub-worker", "the roster", Some("roster-0"), &token)
            .unwrap();
        let calls = fixture.calls().len();
        let holder = manager.lock("sub-worker").unwrap();
        let error = std::thread::scope(|scope| {
            let waiting = scope.spawn(|| {
                manager
                    .send_cloud_for_generation("sub-worker", "the roster", Some("roster-1"), &token)
                    .map(|_| ())
                    .map_err(|error| error.to_string())
            });
            let deadline = std::time::Instant::now() + Duration::from_secs(30);
            loop {
                let report =
                    crate::lock_wait::contention(&fixture.root.join("registry"), "sub-worker");
                if report["waiters"]
                    .as_array()
                    .is_some_and(|list| !list.is_empty())
                {
                    break;
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "the send never registered as a waiter: {report}"
                );
                std::thread::sleep(Duration::from_millis(5));
            }
            let mut record = fixture.record();
            record["token"] = json!("replacement-generation");
            agent::atomic_json(
                &fixture.root.join("registry/agents/sub-worker/agent.json"),
                &record,
            )
            .unwrap();
            drop(holder);
            waiting.join().unwrap()
        })
        .unwrap_err();
        assert!(error.contains("was replaced before this send"), "{error}");
        assert_eq!(
            fixture.calls().len(),
            calls,
            "the cloud replacement got a tool call"
        );
    }

    #[test]
    fn send_journals_after_the_turn_with_an_idempotency_key() {
        let fixture = Fixture::new();
        fixture.list_row(false);
        fixture.start(None).unwrap();
        let sent = fixture
            .manager()
            .send_cloud("sub-worker", "follow-up", Some("review-1"))
            .unwrap();
        assert_eq!(sent["outcome"], "journaled");
        assert_eq!(sent["message_id"], "review-1");
        assert_eq!(sent["end_of_turn"], true);
        assert_eq!(sent["delivery"], "send");
        let send = fixture.calls().pop().unwrap();
        assert_eq!(
            send,
            strings(&[
                "send",
                "--ws-url",
                ENDPOINT,
                "--session",
                SESSION,
                "--text",
                "follow-up",
                "--idempotency-key",
                "review-1",
                "--end-of-turn",
            ])
        );

        let generated = fixture
            .manager()
            .send_cloud("sub-worker", "another", None)
            .unwrap();
        assert!(generated["message_id"]
            .as_str()
            .unwrap()
            .starts_with("agentctl-sub-worker-"));

        fixture.respond("send", None, Some("transport lost\n"), Some(3));
        let message = fixture
            .manager()
            .send_cloud("sub-worker", "retry me", Some("retry-1"))
            .unwrap_err()
            .to_string();
        assert!(message.contains("exited 3: transport lost"));
        assert!(message.contains("--message-id retry-1"));

        fixture.manager().pause("sub-worker", true).unwrap();
        let before = fixture.calls().len();
        assert!(fixture
            .manager()
            .send_cloud("sub-worker", "blocked", None)
            .unwrap_err()
            .to_string()
            .contains("paused"));
        assert_eq!(
            fixture.calls().len(),
            before,
            "a paused agent is not contacted"
        );
    }

    #[test]
    fn send_from_inside_another_session_uses_the_attributed_message() {
        let fixture = Fixture::new();
        fixture.list_row(false);
        fixture.start(None).unwrap();
        fixture.respond("send-message", Some("msg-7\n"), None, None);
        let coordinator = "c0ffee00-0000-4000-8000-000000000001";
        let manager = ManagedAgents::new(&fixture.herdr, &fixture.root.join("registry"))
            .unwrap()
            .with_cloud_tools(CloudTools {
                caller_session: Some(coordinator.to_owned()),
                ..fixture.tools()
            });
        let sent = manager
            .send_cloud("sub-worker", "follow-up", Some("review-2"))
            .unwrap();
        assert_eq!(sent["delivery"], "send-message");
        assert_eq!(sent["from_session"], coordinator);
        assert_eq!(sent["end_of_turn"], Value::Null);
        assert_eq!(
            fixture.calls().pop().unwrap(),
            strings(&[
                "send-message",
                "--ws-url",
                ENDPOINT,
                "--session",
                coordinator,
                "--to",
                SESSION,
                "--body",
                "follow-up",
                "--idempotency-key",
                "review-2",
            ])
        );

        // A worker addressing its own session keeps the plain send.
        let own = ManagedAgents::new(&fixture.herdr, &fixture.root.join("registry"))
            .unwrap()
            .with_cloud_tools(CloudTools {
                caller_session: Some(SESSION.to_owned()),
                ..fixture.tools()
            });
        assert_eq!(
            own.send_cloud("sub-worker", "self", None).unwrap()["delivery"],
            "send"
        );

        fixture.respond("send-message", None, Some("not same owner\n"), Some(1));
        let message = manager
            .send_cloud("sub-worker", "again", Some("review-3"))
            .unwrap_err()
            .to_string();
        assert!(message.contains("agentcloudctl send-message exited 1: not same owner"));
        assert!(message.contains("--message-id review-3"));
    }

    #[test]
    fn status_reports_missing_listing_rows_and_detached_terminals_truthfully() {
        let fixture = Fixture::new();
        fixture.list_row(false);
        fixture.start(None).unwrap();
        fixture.respond("list", Some("[]"), None, None);
        fixture.herdr.detached.store(true, Ordering::Relaxed);
        let status = fixture.manager().status("sub-worker").unwrap();
        assert_eq!(status["agent_status"], "unknown");
        assert!(status["probe_error"]
            .as_str()
            .unwrap()
            .contains("lagged projection"));
        assert_eq!(status["terminal"]["agentterm_attached"], false);

        fixture.respond("list", None, Some("unauthenticated\n"), Some(1));
        let status = fixture.manager().status("sub-worker").unwrap();
        assert!(status["probe_error"]
            .as_str()
            .unwrap()
            .contains("agentcloudctl list exited 1: unauthenticated"));

        fixture.list_row(false);
        let listed = fixture.manager().list().unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0]["agent_status"], "idle");

        fixture.respond(
            "list",
            Some(
                &json!([{"session_id": SESSION, "running": false, "activity": "waiting"}])
                    .to_string(),
            ),
            None,
            None,
        );
        let status = fixture.manager().status("sub-worker").unwrap();
        assert_eq!(status["agent_status"], "waiting");
    }

    #[test]
    fn wait_maps_settle_exit_codes_to_readiness_and_failures() {
        let fixture = Fixture::new();
        fixture.list_row(false);
        fixture.start(None).unwrap();
        fixture.respond("wait", Some("completed\n"), None, Some(0));
        let status = fixture
            .manager()
            .wait("sub-worker", Duration::from_secs(90))
            .unwrap();
        assert_eq!(status["cloud_outcome"], "completed");
        let wait = fixture
            .calls()
            .into_iter()
            .find(|call| call[0] == "wait")
            .unwrap();
        assert_eq!(
            wait,
            strings(&[
                "wait",
                "--ws-url",
                ENDPOINT,
                "--session",
                SESSION,
                "--until",
                "settle",
                "--timeout-ms",
                "90000"
            ])
        );
        for (code, expected) in [
            (1, "without completing"),
            (2, "interrupted"),
            (3, "outcome is unknown"),
            (127, "(exit 127)"),
        ] {
            fixture.respond("wait", Some("failed\n"), None, Some(code));
            let message = fixture
                .manager()
                .wait("sub-worker", Duration::from_secs(1))
                .unwrap_err()
                .to_string();
            assert!(
                message.contains(expected),
                "{expected:?} not in {message:?}"
            );
        }
    }

    #[test]
    fn read_last_returns_the_durable_reply_and_tail_reads_the_terminal() {
        let fixture = Fixture::new();
        fixture.list_row(false);
        fixture.start(None).unwrap();
        fixture.respond("output", Some("DONE\n"), None, None);
        let manager = fixture.manager();
        assert_eq!(
            manager.read_cloud("sub-worker", 50, "last").unwrap(),
            "DONE\n"
        );
        let snapshot =
            agent::read_private_json(&fixture.root.join("registry/agents/sub-worker/output.json"))
                .unwrap();
        assert_eq!(snapshot["text"], "DONE\n");
        assert_eq!(
            manager.read_cloud("sub-worker", 50, "tail").unwrap(),
            "agentterm screen"
        );
        assert!(manager
            .read_cloud("sub-worker", 50, "since_turn")
            .unwrap_err()
            .to_string()
            .contains("since_turn"));
        fixture.herdr.panes.lock().unwrap().clear();
        assert!(manager
            .read_cloud("sub-worker", 50, "tail")
            .unwrap_err()
            .to_string()
            .contains("--output last"));
    }

    #[test]
    fn stop_halts_then_closes_the_recorded_pane_and_archives_both() {
        let fixture = Fixture::new();
        fixture.list_row(false);
        fixture.start(None).unwrap();
        let stopped = fixture.manager().stop("sub-worker").unwrap();
        assert_eq!(stopped["session_halted"], true);
        assert_eq!(stopped["session_archived"], true);
        assert_eq!(stopped["pane_closed"], true);
        assert_eq!(stopped["tab_closed"], true);
        assert!(stopped["node_lease"]
            .as_str()
            .unwrap()
            .contains("stop does not release the node reservation"));
        assert_eq!(*fixture.herdr.closed.lock().unwrap(), ["cloud-pane"]);
        let calls = fixture.calls();
        let halt = calls.iter().find(|call| call[0] == "halt").unwrap();
        assert_eq!(
            *halt,
            strings(&[
                "halt",
                "--ws-url",
                ENDPOINT,
                "--session",
                SESSION,
                "--reason",
                "agentctl stop sub-worker"
            ])
        );
        assert!(
            calls
                .iter()
                .any(|call| *call
                    == strings(&["archive", "--ws-url", ENDPOINT, "--session", SESSION]))
        );
        assert!(!fixture.root.join("registry/agents/sub-worker").exists());
        let archived = stopped["archive"].as_str().unwrap();
        let record = agent::read_private_json(&Path::new(archived).join("agent.json")).unwrap();
        assert_eq!(record["lifecycle"], "stopped");
        assert_eq!(record["agentcloud"]["halted"], true);
    }

    #[test]
    fn stop_refuses_to_archive_when_halt_fails_and_offers_the_explicit_skip() {
        let fixture = Fixture::new();
        fixture.list_row(false);
        fixture.start(None).unwrap();
        fixture.respond("halt", None, Some("unknown session\n"), Some(1));
        let message = fixture
            .manager()
            .stop("sub-worker")
            .unwrap_err()
            .to_string();
        assert!(message.contains("exited 1: unknown session"));
        assert!(message.contains("--skip-cloud-halt"));
        assert!(fixture.herdr.closed.lock().unwrap().is_empty());
        assert!(fixture
            .root
            .join("registry/agents/sub-worker/agent.json")
            .exists());

        let stopped = fixture
            .manager()
            .stop_with_options(
                "sub-worker",
                StopOptions {
                    skip_cloud_halt: true,
                    ..StopOptions::default()
                },
            )
            .unwrap();
        assert_eq!(stopped["session_halted"], false);
        assert_eq!(stopped["session_archived"], false);
        assert_eq!(stopped["pane_closed"], true);
        assert_eq!(
            fixture
                .verbs()
                .iter()
                .filter(|verb| *verb == "archive")
                .count(),
            0
        );
    }

    #[test]
    fn stop_reports_a_failed_session_archive_without_hiding_the_halt() {
        let fixture = Fixture::new();
        fixture.list_row(false);
        fixture.start(None).unwrap();
        fixture.respond(
            "archive",
            None,
            Some("archive_v1 not advertised\n"),
            Some(1),
        );
        let stopped = fixture.manager().stop("sub-worker").unwrap();
        assert_eq!(stopped["session_halted"], true);
        assert_eq!(stopped["session_archived"], false);
        assert!(stopped["session_archive_error"]
            .as_str()
            .unwrap()
            .contains("archive_v1 not advertised"));
    }

    #[test]
    fn bridge_paths_deliver_capture_and_name_a_cloud_coordinator() {
        // The chat bridge drives a cloud target through the same manager
        // paths as any other: submission journals into the session, the
        // queue state answers delivered for what was journaled and nothing
        // else (#896), capture reads the session's own
        // text blocks, and the session names its agent.
        let fixture = Fixture::new();
        fixture.list_row(false);
        fixture.start(None).unwrap();
        let manager = fixture.manager();
        let sent = manager
            .send("sub-worker", "bridge prompt", DrainOptions::default())
            .unwrap();
        assert_eq!(sent.outcome, crate::agent::QueueOutcome::Delivered);
        assert_eq!(sent.delivered.len(), 1);
        assert!(fixture.verbs().contains(&"send".to_owned()));
        assert_eq!(
            manager
                .message_state("sub-worker", &sent.delivered[0])
                .unwrap(),
            Some(crate::agent::QueueMessageState::Processed)
        );
        assert_eq!(manager.message_state("sub-worker", "any-id").unwrap(), None);
        let drained = manager
            .drain("sub-worker", DrainOptions::default())
            .unwrap();
        assert!(drained.delivered.is_empty() && drained.pending.is_empty());
        let info = manager.pane_info("sub-worker").unwrap();
        assert_eq!(info.pane_id, "cloud-pane");
        assert_eq!(info.status, "idle");
        fixture.respond(
            "history",
            Some(
                "{\"frame\":\"durable\",\"event\":{\"type\":\"block\",\"block\":{\"kind\":\"thinking\",\"text\":\"secret\"}}}\n\
                 {\"frame\":\"durable\",\"event\":{\"type\":\"block\",\"block\":{\"kind\":\"text\",\"text\":\"<CHAT_REPLY_ABC_1>\\nhi owner\\n</CHAT_REPLY_ABC_1>\"}}}\n",
            ),
            None,
            None,
        );
        let captured = manager.read_capture("sub-worker", 100).unwrap();
        assert!(captured.contains("<CHAT_REPLY_ABC_1>"), "{captured}");
        assert!(!captured.contains("secret"), "{captured}");
        assert_eq!(
            manager.agent_for_cloud_session(SESSION).as_deref(),
            Some("sub-worker")
        );
        assert_eq!(manager.agent_for_cloud_session("no-such-session"), None);
    }

    #[test]
    fn a_session_turn_is_read_from_its_run_and_input_events() {
        assert!(!valid_cloud_journal("{}"));
        assert!(!valid_cloud_journal(r#"{"event":{"type":"run_finished"}}"#));
        assert!(!valid_cloud_journal(
            r#"{"seq":1,"event":{"type":"run_finished","outcome":{"outcome":"failed"}}}"#
        ));
        assert!(!cloud_identity_ok(None, "tok"));
        assert!(!cloud_identity_ok(Some("old"), "tok"));
        assert!(cloud_identity_ok(Some("tok"), "tok"));
        // #902 cloud-coordinator-reminders.
        let frame = |seq: u64, event: Value, run: Option<u64>| {
            let mut frame = json!({"frame": "durable", "seq": seq, "event": event});
            if let Some(run) = run {
                frame["ctx"] = json!({"run": run});
            }
            frame.to_string()
        };
        let input = frame(2, json!({"type": "user_input", "text": "hi"}), None);
        let started = frame(10, json!({"type": "run_started"}), Some(10));
        let applied = frame(11, json!({"type": "input_applied", "input": 2}), Some(10));
        let finished = frame(
            781,
            json!({"type": "run_finished", "run": 10, "outcome": {"outcome": "completed"}}),
            Some(10),
        );
        let lines = |frames: &[&String]| {
            frames
                .iter()
                .map(|frame| {
                    format!(
                        "{frame}
"
                    )
                })
                .collect::<String>()
        };
        assert_eq!(turn_from_history(""), "idle");
        assert_eq!(turn_from_history(&lines(&[&input])), "waiting");
        assert_eq!(
            turn_from_history(&lines(&[&input, &started, &applied])),
            "working"
        );
        assert_eq!(
            turn_from_history(&lines(&[&input, &started, &applied, &finished])),
            "idle"
        );
        // An input never applied before a run that has since finished does not hold the
        // session waiting; one journaled after it does.
        assert_eq!(turn_from_history(&lines(&[&input, &finished])), "idle");
        let later = frame(790, json!({"type": "user_input", "text": "next"}), None);
        assert_eq!(turn_from_history(&lines(&[&finished, &later])), "waiting");
        let mismatched = frame(
            781,
            json!({"type":"run_finished","run":10,"outcome":{"outcome":"completed"}}),
            Some(99),
        );
        assert_eq!(
            turn_from_history(&lines(&[&input, &started, &applied, &mismatched])),
            "working",
            "ctx.run closes, not event.run"
        );
        // Lifecycle and rebind refusals through a real record.
        let fixture = Fixture::new();
        fixture.list_row(false);
        fixture.start(None).unwrap();
        let manager = fixture.manager();
        let record = manager.load("sub-worker").unwrap();
        assert!(manager
            .cloud_health_turn("sub-worker", Some(&record.token), Some("other"))
            .unwrap_err()
            .to_string()
            .contains("rebound"));
        let mut stopped = record.clone();
        stopped.lifecycle = "stopping".into();
        manager.save(&stopped).unwrap();
        assert!(manager
            .cloud_health_turn("sub-worker", Some(&record.token), None)
            .unwrap_err()
            .to_string()
            .contains("no longer running"));
    }

    #[test]
    fn a_cloud_coordinators_pane_facts_come_from_its_session_history() {
        // #902: harness agentcloud, the turn from history, and `unknown`, never a guess, when
        // history is unreadable.
        let fixture = Fixture::new();
        fixture.list_row(false);
        fixture.start(None).unwrap();
        let manager = fixture.manager();
        fixture.respond(
            "history",
            Some(&format!(
                "{}
",
                json!({"frame": "durable", "seq": 10, "event": {"type": "run_started"}, "ctx": {"run": 10}})
            )),
            None,
            None,
        );
        let info = manager.pane_info("sub-worker").unwrap();
        assert_eq!(info.agent.as_deref(), Some("agentcloud"));
        assert_eq!(info.status, "working");
        let call = fixture
            .calls()
            .into_iter()
            .rfind(|call| call[0] == "history")
            .unwrap();
        assert!(call.contains(&TURN_EVENTS.to_owned()), "{call:?}");
        fixture.respond(
            "history",
            None,
            Some(
                "history unavailable
",
            ),
            Some(1),
        );
        assert_eq!(manager.pane_info("sub-worker").unwrap().status, "unknown");
    }

    #[test]
    fn reply_text_keeps_only_text_blocks() {
        let jsonl = concat!(
            "{\"event\":{\"type\":\"input\",\"text\":\"prompt\"}}\n",
            "{\"event\":{\"type\":\"block\",\"block\":{\"kind\":\"tool_use\",\"text\":\"tool\"}}}\n",
            "{\"event\":{\"type\":\"block\",\"block\":{\"kind\":\"text\",\"text\":\"first\"}}}\n",
            "not json\n",
            "{\"event\":{\"type\":\"block\",\"block\":{\"kind\":\"text\",\"text\":\"second\"}}}\n",
        );
        assert_eq!(reply_text_from_history(jsonl), "first\nsecond");
    }

    #[test]
    fn herdr_only_operations_redirect_to_the_cloud_interface() {
        let fixture = Fixture::new();
        fixture.list_row(false);
        fixture.start(None).unwrap();
        let manager = fixture.manager();
        let message = manager
            .goal(
                "sub-worker",
                Some("objective"),
                DrainOptions::default(),
                None,
            )
            .unwrap_err()
            .to_string();
        assert!(message.contains("agentcloud session"), "{message}");
        assert!(message.contains("agentctl send"), "{message}");
        let attached = manager.attach("sub-worker").unwrap();
        assert_eq!(attached["pane_id"], "cloud-pane");
        assert_eq!(*fixture.herdr.focused.lock().unwrap(), ["cloud-pane"]);
    }

    #[test]
    fn set_model_refuses_a_cloud_session_instead_of_recording_success() {
        let fixture = Fixture::new();
        fixture.list_row(false);
        fixture.start(None).unwrap();
        let manager = fixture.manager();
        for error in [
            manager.set_model("sub-worker", "model-second").unwrap_err(),
            manager
                .set_model_live("sub-worker", "model-second")
                .unwrap_err(),
        ] {
            let message = error.to_string();
            assert!(message.contains("agentcloud"), "{message}");
            assert!(message.contains("do not patch"), "{message}");
        }
        assert_eq!(fixture.record()["model_override"], Value::Null);
    }

    #[test]
    fn noisy_create_diagnostics_never_make_the_record_unloadable() {
        for (exit, stderr) in [
            (0, "x".repeat(2001)),
            (0, "warn\0ing: detail".to_owned()),
            (9, format!("{}\0tail", "y".repeat(5000))),
        ] {
            let fixture = Fixture::new();
            fixture.respond(
                "create",
                Some(&format!("{SESSION}\n")),
                Some(&stderr),
                Some(exit),
            );
            fixture.list_row(false);
            let started = fixture.start(Some("task"));
            assert_eq!(started.is_ok(), exit == 0, "exit {exit}: {started:?}");
            let status = fixture
                .manager()
                .status("sub-worker")
                .unwrap_or_else(|error| panic!("exit {exit}: record became unloadable: {error}"));
            let note = status["agentcloud"]["create_note"].as_str().unwrap();
            assert!(
                note.chars().count() <= 2000,
                "exit {exit}: note has {} chars",
                note.chars().count()
            );
            assert!(!note.contains('\0'));
            let stopped = fixture.manager().stop("sub-worker").unwrap();
            assert_eq!(stopped["session_halted"], true);
        }
    }

    #[test]
    fn send_capture_failures_still_report_the_idempotency_key_and_retry_command() {
        let fixture = Fixture::new();
        fixture.list_row(false);
        fixture.start(None).unwrap();
        // The service may already have journaled the input when output capture fails.
        fixture.respond("send", Some("42\n"), Some(&"e".repeat(65_537)), None);
        let message = fixture
            .manager()
            .send_cloud("sub-worker", "follow-up", None)
            .unwrap_err()
            .to_string();
        let sent = fixture.calls().pop().unwrap();
        let key = &sent[sent
            .iter()
            .position(|arg| arg == "--idempotency-key")
            .unwrap()
            + 1];
        assert!(key.starts_with("agentctl-sub-worker-"));
        assert!(
            message.contains(&format!("--message-id {key}")),
            "{message}"
        );
        assert!(message.contains(" send sub-worker "), "{message}");
        assert!(
            message.contains(&format!("--agentcloud-url {ENDPOINT}")),
            "{message}"
        );

        fixture.respond(
            "send-message",
            Some("m-1\n"),
            Some(&"e".repeat(65_537)),
            None,
        );
        let manager = ManagedAgents::new(&fixture.herdr, &fixture.root.join("registry"))
            .unwrap()
            .with_cloud_tools(CloudTools {
                caller_session: Some("c0ffee00-0000-4000-8000-000000000001".to_owned()),
                ..fixture.tools()
            });
        let message = manager
            .send_cloud("sub-worker", "follow-up", Some("retry-9"))
            .unwrap_err()
            .to_string();
        assert!(message.contains("--message-id retry-9"), "{message}");
    }

    #[test]
    fn send_timeouts_after_acceptance_still_report_the_idempotency_key() {
        let fixture = Fixture::new();
        fixture.list_row(false);
        fixture.start(None).unwrap();
        fixture.respond("send", Some("42\n"), None, None);
        fs::write(fixture.root.join("tools/responses/send.sleep"), "30").unwrap();
        CONTROL_TIMEOUT_OVERRIDE.with(|timeout| timeout.set(Some(Duration::from_millis(500))));
        let started = Instant::now();
        let message = fixture
            .manager()
            .send_cloud("sub-worker", "follow-up", Some("slow-1"))
            .unwrap_err()
            .to_string();
        CONTROL_TIMEOUT_OVERRIDE.with(|timeout| timeout.set(None));
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "the bound was not applied"
        );
        assert!(message.contains("timed out"), "{message}");
        assert!(message.contains("--message-id slow-1"), "{message}");
        assert!(
            message.contains("may or may not have been delivered"),
            "{message}"
        );
    }

    #[test]
    fn stop_refuses_to_close_a_pane_that_moved_during_output_capture() {
        let fixture = Fixture::new();
        fixture.list_row(false);
        fixture.start(None).unwrap();
        fixture.herdr.move_on_read.store(true, Ordering::Relaxed);
        let message = fixture
            .manager()
            .stop("sub-worker")
            .unwrap_err()
            .to_string();
        assert!(message.contains("moved"), "{message}");
        assert!(fixture.herdr.closed.lock().unwrap().is_empty());
        let record = fixture.record();
        assert_eq!(
            record["agentcloud"]["halted"], true,
            "the halt is recorded for the retry"
        );
    }

    /// #933 agentctl-agentcloud-viewer-identity: the viewer re-executed itself after an upgrade, so
    /// its image no longer matches the record, but it is the same process showing this session.
    #[test]
    fn stop_closes_the_pane_of_a_viewer_that_reexecuted_and_doctor_reports_it() {
        let fixture = Fixture::new();
        fixture.list_row(false);
        fixture.start(None).unwrap();
        fixture.herdr.detached.store(true, Ordering::Relaxed);
        fixture.herdr.busy_foreign.store(true, Ordering::Relaxed);
        *fixture.herdr.reexecuted.lock().unwrap() = Some(strings(&["agentterm", "-s", SESSION]));

        let status = fixture.manager().status("sub-worker").unwrap();
        assert_eq!(status["terminal"]["agentterm_attached"], true);
        assert_eq!(
            status["terminal"]["viewer_reexecuted"]["recorded"]["inode"],
            9
        );
        assert_eq!(
            status["terminal"]["viewer_reexecuted"]["current"]["inode"],
            10
        );
        let doctor = fixture.manager().doctor(false).unwrap();
        let row = &doctor["records"][0];
        assert_eq!(row["findings"], json!(["viewer-reexecuted"]), "{doctor}");
        assert_eq!(
            doctor["clean"], true,
            "informational: stop still closes the pane"
        );
        let detail = row["detail"].as_str().unwrap();
        assert!(
            detail.contains("inode 9")
                && detail.contains("inode 10")
                && detail.contains("/opt/agentterm/bin/agentterm"),
            "{detail}"
        );

        let stopped = fixture.manager().stop("sub-worker").unwrap();
        assert_eq!(stopped["pane_closed"], true);
        assert_eq!(*fixture.herdr.closed.lock().unwrap(), ["cloud-pane"]);
    }

    /// The recorded process exec'd into something that does not show this session: not the viewer.
    #[test]
    fn stop_refuses_a_recorded_process_that_reexecuted_into_another_program() {
        let fixture = Fixture::new();
        fixture.list_row(false);
        fixture.start(None).unwrap();
        fixture.herdr.detached.store(true, Ordering::Relaxed);
        fixture.herdr.busy_foreign.store(true, Ordering::Relaxed);
        *fixture.herdr.reexecuted.lock().unwrap() = Some(strings(&["vim", "notes.txt"]));
        let message = fixture
            .manager()
            .stop("sub-worker")
            .unwrap_err()
            .to_string();
        assert!(
            message.contains("other than the recorded agentterm viewer"),
            "{message}"
        );
        assert!(fixture.herdr.closed.lock().unwrap().is_empty());
        assert_eq!(
            fixture.manager().doctor(false).unwrap()["records"][0]["findings"],
            json!([])
        );
    }

    #[test]
    fn stop_refuses_to_close_a_pane_running_a_foreign_process() {
        let fixture = Fixture::new();
        fixture.list_row(false);
        fixture.start(None).unwrap();
        fixture.herdr.detached.store(true, Ordering::Relaxed);
        fixture.herdr.busy_foreign.store(true, Ordering::Relaxed);
        let message = fixture
            .manager()
            .stop("sub-worker")
            .unwrap_err()
            .to_string();
        assert!(message.contains("agentterm"), "{message}");
        assert!(fixture.herdr.closed.lock().unwrap().is_empty());
        assert!(fixture
            .root
            .join("registry/agents/sub-worker/agent.json")
            .exists());

        // Once the viewer has exited back to its shell, the owned tab may close.
        fixture.herdr.busy_foreign.store(false, Ordering::Relaxed);
        let stopped = fixture.manager().stop("sub-worker").unwrap();
        assert_eq!(stopped["pane_closed"], true);
    }

    #[test]
    fn viewer_and_every_control_verb_use_the_one_recorded_endpoint() {
        let fixture = Fixture::new();
        // An unset endpoint now resolves to agentcloudctl's documented default (covered by
        // a_legacy_record_without_any_configured_endpoint_uses_the_documented_default); only
        // malformed endpoints are refused.
        for (endpoint, expected) in [
            (Some("https://orchestrator.test"), "ws:// or wss://"),
            (Some("wss://orchestrator.test/ws chat"), "ws:// or wss://"),
        ] {
            let manager = ManagedAgents::new(&fixture.herdr, &fixture.root.join("registry"))
                .unwrap()
                .with_inherited_workspace(None)
                .with_cloud_tools(CloudTools {
                    endpoint: endpoint.map(str::to_owned),
                    ..fixture.tools()
                });
            let message = manager
                .start("sub-worker", &fixture.root, fixture.options(None))
                .unwrap_err()
                .to_string();
            assert!(message.contains(expected), "{endpoint:?}: {message}");
        }
        assert!(
            fixture.calls().is_empty(),
            "no session is created with a malformed endpoint"
        );
        assert!(!fixture.root.join("registry/agents/sub-worker").exists());

        fixture.list_row(false);
        fixture.start(None).unwrap();
        assert_eq!(fixture.record()["agentcloud"]["endpoint"], ENDPOINT);
        let viewer = fixture.herdr.commands.lock().unwrap()[0].2.clone();
        assert_eq!(viewer, strings(&["--ws-url", ENDPOINT, "-s", SESSION]));

        // A later default (for example a changed environment) never redirects a recorded agent.
        let moved = ManagedAgents::new(&fixture.herdr, &fixture.root.join("registry"))
            .unwrap()
            .with_cloud_tools(CloudTools {
                endpoint: Some("wss://elsewhere.test/ws/chat".to_owned()),
                ..fixture.tools()
            });
        fixture.respond("wait", Some("completed\n"), None, None);
        fixture.respond("output", Some("DONE\n"), None, None);
        moved
            .send_cloud("sub-worker", "follow-up", Some("e-1"))
            .unwrap();
        moved.status("sub-worker").unwrap();
        moved.wait("sub-worker", Duration::from_secs(5)).unwrap();
        moved.read_cloud("sub-worker", 10, "last").unwrap();
        moved.stop("sub-worker").unwrap();
        let calls = fixture.calls();
        assert!(calls.len() >= 8);
        for call in &calls {
            assert_eq!(
                call[1..3],
                ["--ws-url".to_owned(), ENDPOINT.to_owned()],
                "{call:?}"
            );
        }
    }

    #[test]
    fn an_explicit_conflicting_endpoint_is_refused_before_any_control_call() {
        let fixture = Fixture::new();
        fixture.list_row(false);
        fixture.start(None).unwrap();
        let before = fixture.calls().len();
        let explicit = ManagedAgents::new(&fixture.herdr, &fixture.root.join("registry"))
            .unwrap()
            .with_cloud_tools(CloudTools {
                endpoint: Some("wss://elsewhere.test/ws/chat".to_owned()),
                endpoint_explicit: true,
                ..fixture.tools()
            });
        for message in [
            explicit
                .send_cloud("sub-worker", "x", None)
                .unwrap_err()
                .to_string(),
            explicit.stop("sub-worker").unwrap_err().to_string(),
            explicit
                .wait("sub-worker", Duration::from_secs(1))
                .unwrap_err()
                .to_string(),
        ] {
            assert!(message.contains(ENDPOINT), "{message}");
            assert!(message.contains("--agentcloud-url"), "{message}");
        }
        assert_eq!(fixture.calls().len(), before);
        assert!(fixture
            .root
            .join("registry/agents/sub-worker/agent.json")
            .exists());
    }

    /// Split a printed POSIX shell command (plain words, single quotes, backslash escapes).
    fn shell_words(command: &str) -> Vec<String> {
        let mut words = Vec::new();
        let mut word = String::new();
        let mut started = false;
        let mut quoted = false;
        let mut characters = command.chars();
        while let Some(character) = characters.next() {
            match character {
                '\'' => {
                    quoted = !quoted;
                    started = true;
                }
                '\\' if !quoted => {
                    word.extend(characters.next());
                    started = true;
                }
                ' ' if !quoted => {
                    if started {
                        words.push(std::mem::take(&mut word));
                        started = false;
                    }
                }
                other => {
                    word.push(other);
                    started = true;
                }
            }
        }
        if started {
            words.push(word);
        }
        words
    }

    /// The command between the backticks that follow `marker` in an error message.
    fn printed_command(message: &str, marker: &str) -> String {
        let start = message
            .find(marker)
            .unwrap_or_else(|| panic!("{marker:?} not in {message}"))
            + marker.len();
        let length = message[start..].find('`').expect("closing backtick");
        message[start..start + length].to_owned()
    }

    /// Run a printed `agentctl ...` retry through the real CLI against this fixture's fakes.
    fn run_printed_retry(fixture: &Fixture, command: &str, text: &str) -> i32 {
        run_printed_retry_in(fixture, command, text, None)
    }

    /// Run a printed retry as if from a terminal inside `session`, or outside any session, which
    /// is modelled as an empty `AGENTCLOUD_SESSION_ID` so children never inherit this process's.
    fn run_printed_retry_in(
        fixture: &Fixture,
        command: &str,
        text: &str,
        session: Option<&str>,
    ) -> i32 {
        let words = shell_words(command);
        assert_eq!(words[0], "agentctl", "{command}");
        let prompt = fixture.root.join("retry-prompt.txt");
        fs::write(&prompt, text).unwrap();
        let mut arguments = vec![
            "--agentcloudctl-bin".to_owned(),
            fixture
                .root
                .join("tools/agentcloudctl")
                .display()
                .to_string(),
            "--herdr-bin".to_owned(),
            "/nonexistent/herdr".to_owned(),
        ];
        arguments.extend(words[1..].iter().map(|word| {
            if word == "PROMPT_FILE" {
                prompt.display().to_string()
            } else {
                word.clone()
            }
        }));
        let session = Some(session.unwrap_or_default().to_owned());
        crate::cli::main_with_environment(
            arguments.into_iter().map(std::ffi::OsString::from),
            &move |name| match name {
                "AGENTCLOUD_SESSION_ID" => session.clone(),
                // A fixed sender, so the header the CLI adds is the same on every host.
                "AGENTCTL_AGENT" => Some("lead".to_owned()),
                _ => None,
            },
        )
    }

    #[test]
    fn a_peer_message_retry_reproduces_the_verb_sender_endpoint_and_key() {
        let fixture = Fixture::new();
        fixture.list_row(false);
        fixture.start(None).unwrap();
        let sender = "c0ffee00-0000-4000-8000-000000000001";
        let manager = ManagedAgents::new(&fixture.herdr, &fixture.root.join("registry"))
            .unwrap()
            .with_cloud_tools(CloudTools {
                caller_session: Some(sender.to_owned()),
                ..fixture.tools()
            });
        fixture.respond("send-message", None, Some("transport lost\n"), Some(3));
        let message = manager
            .send_cloud("sub-worker", "follow-up", Some("retry-7"))
            .unwrap_err()
            .to_string();
        let command = printed_command(&message, "Retry with `");
        let words = shell_words(&command);
        for required in [
            "--from-session",
            sender,
            "--agentcloud-url",
            ENDPOINT,
            "retry-7",
        ] {
            assert!(
                words.iter().any(|word| word == required),
                "{required} missing: {command}"
            );
        }

        // Following the printed retry must repeat the attributed peer message, not a human send.
        fixture.respond("send-message", Some("m-1\n"), None, None);
        assert_eq!(
            run_printed_retry(&fixture, &command, "follow-up"),
            0,
            "{command}"
        );
        // The CLI opens the retried prompt with its sender header (#609 sender-header-mandatory).
        assert_eq!(
            fixture.calls().pop().unwrap(),
            strings(&[
                "send-message",
                "--ws-url",
                ENDPOINT,
                "--session",
                sender,
                "--to",
                SESSION,
                "--body",
                "[from lead via agentctl · reply: agentctl send lead]\nfollow-up",
                "--idempotency-key",
                "retry-7",
            ])
        );
    }

    #[test]
    fn an_explicit_human_send_from_inside_another_session_is_refused_not_impersonated() {
        let fixture = Fixture::new();
        fixture.list_row(false);
        fixture.start(None).unwrap();
        let other = "c0ffee00-0000-4000-8000-000000000002";
        let inside = |caller: Option<&str>, ambient: &str| {
            ManagedAgents::new(&fixture.herdr, &fixture.root.join("registry"))
                .unwrap()
                .with_cloud_tools(CloudTools {
                    caller_session: caller.map(str::to_owned),
                    ambient_session: Some(ambient.to_owned()),
                    ..fixture.tools()
                })
        };
        let calls = fixture.calls().len();
        let message = inside(None, other)
            .send_cloud("sub-worker", "as the owner", Some("human-2"))
            .unwrap_err()
            .to_string();
        assert!(
            message.contains("will not bypass that attribution guard"),
            "{message}"
        );
        assert_eq!(
            fixture.calls().len(),
            calls,
            "agentcloudctl must not be asked to impersonate"
        );
        let command = printed_command(&message, "outside any agentcloud session with `");
        let words = shell_words(&command);
        for required in [
            "--from-session",
            "",
            "send",
            "sub-worker",
            "human-2",
            ENDPOINT,
        ] {
            assert!(
                words.iter().any(|word| word == required),
                "{required:?}: {command}"
            );
        }
        // The printed human retry works from outside a session and is refused from inside one.
        assert_eq!(
            run_printed_retry_in(&fixture, &command, "as the owner", Some(other)),
            75
        );
        assert_eq!(fixture.calls().len(), calls);
        assert_eq!(
            run_printed_retry_in(&fixture, &command, "as the owner", None),
            0
        );
        let retried = fixture.calls().pop().unwrap();
        assert_eq!(retried[0], "send");
        assert!(retried.contains(&"human-2".to_owned()));

        // Attribution to the ambient session is allowed, as is steering the session's own queue.
        fixture.respond("send-message", Some("m-2\n"), None, None);
        let attributed = inside(Some(other), other)
            .send_cloud("sub-worker", "attributed", Some("peer-2"))
            .unwrap();
        assert_eq!(attributed["delivery"], "send-message");
        let own = inside(None, SESSION)
            .send_cloud("sub-worker", "own queue", Some("own-2"))
            .unwrap();
        assert_eq!(own["delivery"], "send");

        // Every child saw exactly the session context agentctl was given: none for the
        // fixture's start (whatever this test process inherited), then each ambient session.
        let sessions = fixture.child_sessions();
        assert_eq!(sessions[0], "", "create ran explicitly outside any session");
        let tail = &sessions[sessions.len() - 2..];
        assert_eq!(tail, [other.to_owned(), SESSION.to_owned()]);
    }

    #[test]
    fn default_tools_read_the_real_session_environment() {
        let inherited = std::env::var("AGENTCLOUD_SESSION_ID").ok();
        let defaults = CloudTools::default();
        assert_eq!(defaults.ambient_session, inherited);
        assert_eq!(
            defaults.caller_session,
            inherited.clone().filter(|session| !session.is_empty())
        );
        let herdr = Herdr::default();
        let manager = ManagedAgents::new(&herdr, Path::new("/nonexistent/registry")).unwrap();
        assert_eq!(manager.cloud_tools.ambient_session, inherited);

        let inside = CloudTools::from_environment(&|name| match name {
            "AGENTCLOUD_SESSION_ID" => Some(SESSION.to_owned()),
            "AGENTCLOUD_ORCHESTRATOR_URL" => Some(ENDPOINT.to_owned()),
            _ => None,
        });
        assert_eq!(inside.ambient_session.as_deref(), Some(SESSION));
        assert_eq!(inside.caller_session.as_deref(), Some(SESSION));
        assert_eq!(inside.endpoint.as_deref(), Some(ENDPOINT));
        let outside = CloudTools::from_environment(&|_| Some(String::new()));
        assert_eq!(outside.ambient_session.as_deref(), Some(""));
        assert_eq!(outside.caller_session, None);
        assert_eq!(outside.endpoint, None);
        let unset = CloudTools::from_environment(&|_| None);
        assert_eq!(
            unset.ambient_session, None,
            "unset means inherit, not remove"
        );
    }

    #[test]
    fn an_unknown_session_context_is_inherited_unchanged_never_removed() {
        const MARKER: &str = "AGENTCTL_TEST_EXPECT_INHERITED_SESSION";
        let Ok(expected) = std::env::var(MARKER) else {
            // Re-run this exact test in a child whose environment carries a known session, so the
            // check is deterministic whatever this process inherited.
            let inherited = "c0ffee00-0000-4000-8000-00000000000b";
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "subagents::cloud::tests::an_unknown_session_context_is_inherited_unchanged_never_removed",
                    "--test-threads=1",
                ])
                .env("AGENTCLOUD_SESSION_ID", inherited)
                .env(MARKER, inherited)
                .output()
                .unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(
                output.status.success(),
                "{stdout}{}",
                String::from_utf8_lossy(&output.stderr)
            );
            assert!(
                stdout.contains("1 passed"),
                "the child did not run the check: {stdout}"
            );
            return;
        };
        let fixture = Fixture::new();
        fixture.list_row(false);
        let manager = ManagedAgents::new(&fixture.herdr, &fixture.root.join("registry"))
            .unwrap()
            .with_inherited_workspace(None)
            .with_cloud_tools(CloudTools {
                ambient_session: None,
                ..fixture.tools()
            });
        manager
            .start("sub-worker", &fixture.root, fixture.options(None))
            .unwrap();
        assert_eq!(fixture.child_sessions()[0], expected);
    }

    #[test]
    fn a_human_send_retry_pins_the_absence_of_a_sender() {
        let fixture = Fixture::new();
        fixture.list_row(false);
        fixture.start(None).unwrap();
        fixture.respond("send", None, Some("transport lost\n"), Some(3));
        let message = fixture
            .manager()
            .send_cloud("sub-worker", "follow-up", Some("human-1"))
            .unwrap_err()
            .to_string();
        let command = printed_command(&message, "Retry with `");
        let words = shell_words(&command);
        let sender = words
            .iter()
            .position(|word| word == "--from-session")
            .expect("pinned sender");
        assert_eq!(
            words[sender + 1],
            "",
            "an empty sender selects human attribution: {command}"
        );
        // Even when the retry runs inside some agentcloud session, it must stay a human send.
        fixture.respond("send", Some("43\n"), None, None);
        assert_eq!(
            run_printed_retry(&fixture, &command, "follow-up"),
            0,
            "{command}"
        );
        let retried = fixture.calls().pop().unwrap();
        assert_eq!(retried[0], "send", "{command}");
        assert!(retried.contains(&"human-1".to_owned()));
        assert!(retried.contains(&"--end-of-turn".to_owned()));
    }

    #[test]
    fn every_printed_recovery_command_names_the_recorded_endpoint() {
        let fixture = Fixture::new();
        let agentterm = fs::canonicalize(fixture.root.join("tools/agentterm")).unwrap();
        let viewer = format!("{} --ws-url {ENDPOINT} -s {SESSION}", agentterm.display());
        fixture.herdr.fail_command.store(true, Ordering::Relaxed);
        let message = fixture.start(None).unwrap_err().to_string();
        assert!(message.contains(&viewer), "{message}");
        let registry = fixture.root.join("registry");
        assert!(
            message.contains(&format!(
                "agentctl --registry {} stop sub-worker",
                registry.display()
            )),
            "{message}"
        );

        fixture.herdr.fail_command.store(false, Ordering::Relaxed);
        fixture.list_row(false);
        fixture.manager().stop("sub-worker").unwrap();
        fixture.start(None).unwrap();
        fixture.herdr.panes.lock().unwrap().clear();
        let message = fixture
            .manager()
            .attach("sub-worker")
            .unwrap_err()
            .to_string();
        assert!(message.contains(&viewer), "{message}");

        fixture.respond("list", Some("[]"), None, None);
        let status = fixture.manager().status("sub-worker").unwrap();
        assert!(status["probe_error"]
            .as_str()
            .unwrap()
            .contains(&format!("inspect --ws-url {ENDPOINT} --session {SESSION}")));
        let stopped = fixture.manager().stop("sub-worker").unwrap();
        assert!(stopped["node_lease"]
            .as_str()
            .unwrap()
            .contains(&format!("inspect --ws-url {ENDPOINT} --session {SESSION}")));

        let fresh = Fixture::new();
        fresh.respond("create", Some("created!\n"), None, None);
        let message = fresh.start(None).unwrap_err().to_string();
        assert!(
            message.contains(&format!("list --ws-url {ENDPOINT}")),
            "{message}"
        );
    }

    #[test]
    fn records_written_before_the_endpoint_field_still_load_and_retire() {
        let fixture = Fixture::new();
        fixture.list_row(false);
        fixture.start(None).unwrap();
        let path = fixture.root.join("registry/agents/sub-worker/agent.json");
        let mut record = agent::read_private_json(&path).unwrap();
        record["agentcloud"]
            .as_object_mut()
            .unwrap()
            .remove("endpoint");
        agent::atomic_json(&path, &record).unwrap();

        let status = fixture.manager().status("sub-worker").unwrap();
        assert_eq!(status["agent_status"], "idle");
        assert!(fixture.manager().list().is_ok());
        // A read-only command does not rewrite the record.
        assert!(fixture.record()["agentcloud"].get("endpoint").is_none());

        // The first mutating command resolves the endpoint once and saves it.
        fixture
            .manager()
            .send_cloud("sub-worker", "x", Some("legacy-1"))
            .unwrap();
        assert_eq!(fixture.record()["agentcloud"]["endpoint"], ENDPOINT);

        // --skip-cloud-halt needs no endpoint at all, even with a conflicting explicit one.
        record["agentcloud"]
            .as_object_mut()
            .unwrap()
            .remove("endpoint");
        agent::atomic_json(&path, &record).unwrap();
        let conflicting = ManagedAgents::new(&fixture.herdr, &fixture.root.join("registry"))
            .unwrap()
            .with_cloud_tools(CloudTools {
                endpoint: Some("wss://elsewhere.test/ws/chat".to_owned()),
                endpoint_explicit: true,
                ..fixture.tools()
            });
        let stopped = conflicting
            .stop_with_options(
                "sub-worker",
                StopOptions {
                    skip_cloud_halt: true,
                    ..StopOptions::default()
                },
            )
            .unwrap();
        assert_eq!(stopped["session_halted"], false);
    }

    #[test]
    fn a_legacy_record_without_any_configured_endpoint_uses_the_documented_default() {
        let fixture = Fixture::new();
        fixture.list_row(false);
        let manager = ManagedAgents::new(&fixture.herdr, &fixture.root.join("registry"))
            .unwrap()
            .with_inherited_workspace(None)
            .with_cloud_tools(CloudTools {
                endpoint: None,
                ..fixture.tools()
            });
        manager
            .start("sub-worker", &fixture.root, fixture.options(None))
            .unwrap();
        let default = "wss://mm.internalmeta.com/ws/chat";
        assert_eq!(fixture.record()["agentcloud"]["endpoint"], default);
        assert_eq!(
            fixture.calls()[0][1..3],
            ["--ws-url".to_owned(), default.to_owned()]
        );
        assert_eq!(
            fixture.herdr.commands.lock().unwrap()[0].2,
            strings(&["--ws-url", default, "-s", SESSION])
        );
    }

    #[test]
    fn a_refusal_after_skip_cloud_halt_says_the_session_was_not_halted() {
        let fixture = Fixture::new();
        fixture.list_row(false);
        fixture.start(None).unwrap();
        fixture.herdr.detached.store(true, Ordering::Relaxed);
        fixture.herdr.busy_foreign.store(true, Ordering::Relaxed);
        let message = fixture
            .manager()
            .stop_with_options(
                "sub-worker",
                StopOptions {
                    skip_cloud_halt: true,
                    ..StopOptions::default()
                },
            )
            .unwrap_err()
            .to_string();
        assert!(!message.contains("the session is halted"), "{message}");
        assert!(message.contains("NOT halted"), "{message}");
        assert!(!fixture.verbs().contains(&"halt".to_owned()));
    }

    #[test]
    fn project_workspace_policy_places_and_guards_the_terminal_tab() {
        let fixture = Fixture::new();
        let mut options = fixture.options(None);
        options.workspace_id = Some("workspace".to_owned());
        let message = fixture
            .manager()
            .with_project_workspace(Some("project-agents"))
            .start("sub-worker", &fixture.root, options)
            .unwrap_err()
            .to_string();
        assert!(message.contains("project configuration requires \"project-agents\""));
        assert!(
            fixture.calls().is_empty(),
            "no session is created on a policy refusal"
        );
        assert!(!fixture.root.join("registry/agents/sub-worker").exists());

        fixture.list_row(false);
        let mut options = fixture.options(None);
        options.workspace_id = None;
        fixture
            .manager()
            .with_project_workspace(Some("project-agents"))
            .start("sub-worker", &fixture.root, options)
            .unwrap();
        assert_eq!(*fixture.herdr.labels.lock().unwrap(), ["project-agents"]);
    }

    #[test]
    fn an_invalid_endpoint_is_never_saved_into_a_record_that_lacks_one() {
        for bad in ["https://bad.invalid", "", "wss://a b", "wss://a\nb"] {
            let fixture = Fixture::new();
            fixture.list_row(false);
            fixture.start(None).unwrap();
            let path = fixture.root.join("registry/agents/sub-worker/agent.json");
            let mut record = agent::read_private_json(&path).unwrap();
            record["agentcloud"]
                .as_object_mut()
                .unwrap()
                .remove("endpoint");
            agent::atomic_json(&path, &record).unwrap();
            let before = fs::read(&path).unwrap();
            let calls = fixture.calls().len();
            let poisoned = ManagedAgents::new(&fixture.herdr, &fixture.root.join("registry"))
                .unwrap()
                .with_cloud_tools(CloudTools {
                    agentcloudctl: fixture.root.join("tools/absent-agentcloudctl"),
                    endpoint: Some(bad.to_owned()),
                    endpoint_explicit: true,
                    ..fixture.tools()
                });
            let message = poisoned
                .send_cloud("sub-worker", "x", Some("bad-1"))
                .unwrap_err()
                .to_string();
            assert!(message.contains("ws:// or wss://"), "{bad:?}: {message}");
            assert!(poisoned.stop("sub-worker").is_err(), "{bad:?}");
            assert_eq!(
                fs::read(&path).unwrap(),
                before,
                "{bad:?}: the record was rewritten"
            );
            assert_eq!(
                fixture.calls().len(),
                calls,
                "{bad:?}: agentcloudctl was contacted"
            );
            // The record stays loadable and retirable.
            fixture.manager().status("sub-worker").unwrap();
            fixture
                .manager()
                .stop_with_options(
                    "sub-worker",
                    StopOptions {
                        skip_cloud_halt: true,
                        ..StopOptions::default()
                    },
                )
                .unwrap();
        }
    }

    #[test]
    fn viewer_recovery_uses_the_recorded_endpoint_despite_a_conflicting_flag() {
        let fixture = Fixture::new();
        fixture.list_row(false);
        fixture.start(None).unwrap();
        fixture.herdr.panes.lock().unwrap().clear();
        let elsewhere = "wss://elsewhere.test/ws/chat";
        let message = ManagedAgents::new(&fixture.herdr, &fixture.root.join("registry"))
            .unwrap()
            .with_cloud_tools(CloudTools {
                endpoint: Some(elsewhere.to_owned()),
                endpoint_explicit: true,
                ..fixture.tools()
            })
            .attach("sub-worker")
            .unwrap_err()
            .to_string();
        assert!(
            message.contains(&format!("--ws-url {ENDPOINT} -s {SESSION}")),
            "{message}"
        );
        assert!(!message.contains(elsewhere), "{message}");
    }

    #[test]
    fn cloud_input_and_terminal_reads_follow_the_project_workspace_policy() {
        let fixture = Fixture::new();
        fixture.list_row(false);
        let manager = || fixture.manager().with_project_workspace(Some("subagents"));
        manager()
            .start("sub-worker", &fixture.root, fixture.options(None))
            .unwrap();
        fixture.respond("output", Some("DONE\n"), None, None);
        manager()
            .send_cloud("sub-worker", "in place", Some("w-1"))
            .unwrap();
        manager().read_cloud("sub-worker", 10, "tail").unwrap();

        // The tab's workspace no longer matches the project policy.
        *fixture.herdr.label.lock().unwrap() = Some("elsewhere".to_owned());
        let calls = fixture.calls().len();
        for message in [
            manager()
                .send_cloud("sub-worker", "misplaced", Some("w-2"))
                .unwrap_err()
                .to_string(),
            manager()
                .read_cloud("sub-worker", 10, "tail")
                .unwrap_err()
                .to_string(),
        ] {
            assert!(message.contains("\"elsewhere\""), "{message}");
            assert!(message.contains("\"subagents\""), "{message}");
        }
        assert_eq!(
            fixture.calls().len(),
            calls,
            "a misplaced agent is not contacted"
        );
        // Observation and retirement stay available.
        manager().status("sub-worker").unwrap();
        assert_eq!(
            manager().read_cloud("sub-worker", 10, "last").unwrap(),
            "DONE\n"
        );
        manager().stop("sub-worker").unwrap();
    }

    #[test]
    fn cloud_send_needs_no_terminal_tab() {
        // Input travels through the orchestrator, not the tab: with the
        // agentterm tab closed, a send still journals, while a terminal
        // read (which does read the tab) keeps refusing.
        let fixture = Fixture::new();
        fixture.list_row(false);
        let manager = || fixture.manager().with_project_workspace(Some("subagents"));
        manager()
            .start("sub-worker", &fixture.root, fixture.options(None))
            .unwrap();
        fixture.herdr.panes.lock().unwrap().clear();
        manager()
            .send_cloud("sub-worker", "no tab needed", Some("w-9"))
            .unwrap();
        assert!(fixture.verbs().contains(&"send".to_owned()));
        let message = manager()
            .read_cloud("sub-worker", 10, "tail")
            .unwrap_err()
            .to_string();
        assert!(message.contains("no live terminal tab"), "{message}");
    }

    /// One `agentcloudctl history --raw` frame: a durable `user_input` under `key` at `seq`.
    fn history_frame(seq: u64, key: &str) -> String {
        json!({"frame": "durable", "seq": seq, "event": {"type": "user_input", "idempotency_key": key, "text": "hello"}})
            .to_string()
    }

    #[test]
    fn a_cloud_input_is_processed_only_with_evidence_it_was_journaled() {
        // #896 chat-receipt-needs-evidence: an input never sent is not delivered, so the bridge
        // sends it rather than giving a receipt for nothing.
        let fixture = Fixture::new();
        fixture.list_row(true);
        let manager = || fixture.manager().with_project_workspace(Some("subagents"));
        manager()
            .start("sub-worker", &fixture.root, fixture.options(None))
            .unwrap();
        let before = fixture.verbs().len();
        assert_eq!(
            manager().message_state("sub-worker", "chat-1").unwrap(),
            None
        );
        assert_eq!(
            fixture.verbs().len(),
            before,
            "nothing sent, nothing looked up"
        );
        // A send that exits 0 journaled the input, at the seq it printed.
        let sent = manager()
            .send_cloud("sub-worker", "hello", Some("chat-1"))
            .unwrap();
        assert_eq!(sent["seq"], 42);
        assert_eq!(
            manager().message_state("sub-worker", "chat-1").unwrap(),
            Some(agent::QueueMessageState::Processed)
        );
        assert!(!fixture.verbs().contains(&"history".to_owned()));
    }

    #[test]
    fn an_uncertain_cloud_send_is_processed_once_the_session_history_shows_it() {
        // #896: a send that timed out or failed may still have been journaled. Until the session
        // history shows its idempotency key it is not delivered, and the bridge may send it again
        // under the same key; once the history shows it, it is delivered, and that is recorded.
        let fixture = Fixture::new();
        fixture.list_row(true);
        let manager = || fixture.manager().with_project_workspace(Some("subagents"));
        manager()
            .start("sub-worker", &fixture.root, fixture.options(None))
            .unwrap();
        fixture.respond("send", None, Some("connection reset\n"), Some(1));
        manager()
            .send_cloud("sub-worker", "hello", Some("chat-2"))
            .unwrap_err();
        fixture.respond(
            "history",
            Some(&format!("{}\n", history_frame(7, "chat-other"))),
            None,
            None,
        );
        assert_eq!(
            manager().message_state("sub-worker", "chat-2").unwrap(),
            None
        );
        let history = fixture
            .calls()
            .into_iter()
            .rfind(|call| call[0] == "history")
            .expect("history read");
        for word in ["--session", SESSION, "--type", "user_input", "--raw"] {
            assert!(history.contains(&word.to_owned()), "{history:?}");
        }
        // A failed history read is no evidence either.
        fixture.respond("history", None, Some("unavailable\n"), Some(1));
        assert_eq!(
            manager().message_state("sub-worker", "chat-2").unwrap(),
            None
        );
        // Evidence appears: the receipt follows, and is kept without reading the history again.
        fixture.respond(
            "history",
            Some(&format!(
                "{}\n{}\n",
                history_frame(8, "chat-other"),
                history_frame(9, "chat-2")
            )),
            None,
            None,
        );
        assert_eq!(
            manager().message_state("sub-worker", "chat-2").unwrap(),
            Some(agent::QueueMessageState::Processed)
        );
        let reads = fixture
            .verbs()
            .iter()
            .filter(|verb| *verb == "history")
            .count();
        assert_eq!(
            manager().message_state("sub-worker", "chat-2").unwrap(),
            Some(agent::QueueMessageState::Processed)
        );
        assert_eq!(
            fixture
                .verbs()
                .iter()
                .filter(|verb| *verb == "history")
                .count(),
            reads
        );
        let noted: Value = agent::read_private_json(
            &fixture
                .root
                .join("registry/agents/sub-worker/cloud-inputs/chat-2.json"),
        )
        .unwrap();
        assert_eq!(noted["state"], "accepted");
        assert_eq!(noted["seq"], 9);
    }

    #[test]
    fn an_agentterm_process_names_the_session_its_pane_views() {
        let proc_root = std::env::temp_dir().join(format!(
            "agentctl-viewed-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        let process = |pid: &str, pane: &str, cmdline: &str, environment: &str| {
            let dir = proc_root.join(pid);
            fs::create_dir_all(&dir).unwrap();
            fs::write(
                dir.join("environ"),
                format!("HERDR_PANE_ID={pane}\0{environment}"),
            )
            .unwrap();
            fs::write(dir.join("cmdline"), cmdline).unwrap();
        };
        process("10", "w1:p1", "/bin/bash\0", "");
        process(
            "11",
            "w1:p1",
            "/usr/local/bin/agentterm\0--session=s-1\0",
            "AGENTCLOUD_ORCHESTRATOR_URL=wss://o.test/ws\0",
        );
        process(
            "12",
            "w1:p2",
            "agentterm\0-w\0wss://p.test/ws\0-s\0s-2\0",
            "",
        );
        process("13", "w1:p3", "claude\0-s\0x\0", "");
        assert_eq!(
            viewed_session(&proc_root, "w1:p1"),
            Some(ViewedSession {
                session: "s-1".into(),
                endpoint: Some("wss://o.test/ws".into())
            })
        );
        assert_eq!(
            viewed_session(&proc_root, "w1:p2"),
            Some(ViewedSession {
                session: "s-2".into(),
                endpoint: Some("wss://p.test/ws".into())
            })
        );
        assert_eq!(viewed_session(&proc_root, "w1:p3"), None);
        assert_eq!(viewed_session(&proc_root, "w9:p9"), None);
        let text = "[from U0OWNER via slack C0CHANNEL · sent: 2026.11.05:14:11 EST · reply: <CHAT_REPLY_052>]";
        let input = |seq: u64, text: &str| {
            json!({"frame": "durable", "seq": seq, "event": {"type": "user_input", "text": text}})
                .to_string()
        };
        let raw = [
            input(5, "something else"),
            input(6, &format!("]10;rgb:dcdc/dcdc/dcdc\\{text}\nbody")),
        ]
        .join("\n");
        assert_eq!(history_seq_of_text(&raw, text), Some(6));
        assert_eq!(history_seq_of_text(&raw, "[from someone else] other"), None);
        fs::remove_dir_all(&proc_root).ok();
    }

    #[test]
    fn history_seq_reads_only_user_inputs_under_the_key() {
        let raw = [
            history_frame(3, "k"),
            json!({"frame": "durable", "seq": 4, "event": {"type": "assistant", "idempotency_key": "k"}}).to_string(),
            "not json".to_owned(),
            history_frame(5, "k"),
        ]
        .join("\n");
        assert_eq!(history_seq(&raw, "k"), Some(5));
        assert_eq!(history_seq(&raw, "other"), None);
        assert_eq!(durable_seq("42\n"), Some(42));
        assert_eq!(
            durable_seq("delivered: input durable at seq 565630\n"),
            Some(565630)
        );
        assert_eq!(
            durable_seq("delivered: input already durable (idempotency key chat-1)\n"),
            None
        );
        assert_eq!(durable_seq("journaled at seq 42\n"), None);
        assert_eq!(durable_seq("applied: goal (active): ship 3 fixes\n"), None);
        assert_eq!(durable_seq("msg-7f3a\n"), None);
        assert_eq!(durable_seq("ok\n"), None);
    }

    /// A bridge state serving the fixture's cloud agent, holding one admitted request.
    fn chat_state(name: &str) -> (crate::chat_runtime::BridgeState, String, PathBuf) {
        use crate::chat_runtime::tests::{config, indexed_delivery, temporary};
        let root = temporary(name);
        let mut configuration = config();
        configuration.agent_name = "sub-worker".to_owned();
        let state = crate::chat_runtime::BridgeState::initialize(&root, configuration).unwrap();
        let key = state
            .admit_batch(&indexed_delivery(1, 1))
            .unwrap()
            .new_request_keys
            .remove(0);
        (state, key, root)
    }

    fn phase(state: &crate::chat_runtime::BridgeState, key: &str) -> &'static str {
        state
            .request_times()
            .unwrap()
            .into_iter()
            .find(|times| times.key == key)
            .expect("request")
            .phase
    }

    #[test]
    fn a_chat_request_to_a_cloud_agent_is_journaled_and_receipted_only_after_the_send() {
        // #896 chat-receipt-needs-evidence, live check: `chat run`'s delivery refused a cloud
        // target outright ("drives Herdr-hosted harnesses only"), so nothing reached the session.
        let fixture = Fixture::new();
        fixture.list_row(true);
        fixture.start(None).unwrap();
        let (state, key, root) = chat_state("cloud-chat-delivered");
        let manager = fixture.manager();
        let sends = |fixture: &Fixture| fixture.verbs().iter().filter(|v| *v == "send").count();
        let before = sends(&fixture);
        let result = crate::chat_service::with_service_delivery(&state, &manager, |delivery| {
            crate::chat_runtime::deliver_request_with(
                &state,
                delivery,
                &key,
                DrainOptions::default(),
            )
        })
        .unwrap();
        assert_eq!(
            result,
            crate::chat_runtime::CoordinatorDeliveryResult::Delivered
        );
        assert_eq!(sends(&fixture), before + 1, "the session got the prompt");
        let send = fixture
            .calls()
            .into_iter()
            .rfind(|call| call[0] == "send")
            .unwrap();
        let message_id = format!("chat-{key}");
        let at = send
            .iter()
            .position(|word| word == "--idempotency-key")
            .unwrap();
        assert_eq!(send[at + 1], message_id);
        let text = &send[send.iter().position(|word| word == "--text").unwrap() + 1];
        assert!(
            text.contains("<chat_message>\nrequest 1\n</chat_message>"),
            "{text}"
        );
        assert_eq!(phase(&state, &key), "delivered");
        let noted: Value = agent::read_private_json(&fixture.root.join(format!(
            "registry/agents/sub-worker/cloud-inputs/{message_id}.json"
        )))
        .unwrap();
        assert_eq!(
            (noted["state"].as_str(), noted["seq"].as_u64()),
            (Some("accepted"), Some(42))
        );
        fs::remove_dir_all(root).ok();
    }

    #[test]
    fn a_failed_cloud_send_leaves_the_chat_request_pending_until_the_history_shows_it() {
        // #896: a send that fails is no evidence. The request stays pending, so the stall alarm
        // counts it and the next pass sends again under the same key; once the session history
        // shows that key, the receipt follows without a second send.
        let fixture = Fixture::new();
        fixture.list_row(true);
        fixture.start(None).unwrap();
        let (state, key, root) = chat_state("cloud-chat-failed");
        let manager = fixture.manager();
        fixture.respond("send", None, Some("orchestrator unavailable\n"), Some(1));
        fixture.respond("history", Some(""), None, None);
        let deliver = || {
            crate::chat_service::with_service_delivery(&state, &manager, |delivery| {
                crate::chat_runtime::deliver_request_with(
                    &state,
                    delivery,
                    &key,
                    DrainOptions::default(),
                )
            })
            .unwrap()
        };
        let result = deliver();
        assert!(
            matches!(result, crate::chat_runtime::CoordinatorDeliveryResult::Pending(ref why) if why.contains("orchestrator unavailable")),
            "{result:?}"
        );
        assert_eq!(phase(&state, &key), "pending");
        assert!(
            state.pending_receipt_reactions().unwrap().is_empty(),
            "an attempted cloud input proves nothing"
        );
        let entries = state.delivery_entries().expect("delivery entries");
        let entry = entries
            .iter()
            .find(|entry| entry.key == key)
            .expect("entry");
        assert!(
            entry.stalled(u64::MAX, crate::chat_runtime::DELIVERY_STALL_AFTER),
            "the stall alarm counts it"
        );
        // The session journaled it after all: the history shows the key.
        let message_id = format!("chat-{key}");
        fixture.respond(
            "history",
            Some(&format!("{}\n", history_frame(43, &message_id))),
            None,
            None,
        );
        let sends = fixture.verbs().iter().filter(|v| *v == "send").count();
        assert_eq!(
            deliver(),
            crate::chat_runtime::CoordinatorDeliveryResult::Delivered
        );
        assert_eq!(
            fixture.verbs().iter().filter(|v| *v == "send").count(),
            sends,
            "not sent twice"
        );
        assert_eq!(phase(&state, &key), "delivered");
        // #2615 chat-receipt-reaction-missing: the accepted cloud input is
        // the proof, so the receipt is saved even though this state was not
        // told to receipt a prompt when the model starts it.
        assert_eq!(
            state.pending_receipt_reactions().unwrap(),
            vec![key.clone()]
        );
        fs::remove_dir_all(root).ok();
    }

    #[test]
    fn a_deferred_startup_goal_rechecks_the_workspace_policy() {
        let fixture = Fixture::new();
        fixture.list_row(false);
        *fixture.herdr.relabel_on_command.lock().unwrap() = Some("elsewhere".to_owned());
        let message = fixture
            .manager()
            .with_project_workspace(Some("subagents"))
            .start(
                "sub-worker",
                &fixture.root,
                fixture.options(Some("/goal finish the migration")),
            )
            .unwrap_err()
            .to_string();
        assert!(
            message.contains("/goal brief was not delivered"),
            "{message}"
        );
        assert!(
            message.contains("before anything was sent"),
            "a policy refusal is the definite stage: {message}"
        );
        assert!(message.contains("\"elsewhere\""), "{message}");
        assert!(
            !fixture.verbs().iter().any(|verb| verb == "send"),
            "the goal, or its orientation, was delivered to a misplaced agent"
        );
        assert_eq!(fixture.record()["lifecycle"], "running");

        // The slash orientation takes the same recheck, with the
        // same definite wording: its brief was the first input, and
        // nothing else was sent.
        let fixture = Fixture::new();
        fixture.list_row(false);
        *fixture.herdr.relabel_on_command.lock().unwrap() = Some("elsewhere".to_owned());
        let message = fixture
            .manager()
            .with_project_workspace(Some("subagents"))
            .start("sub-worker", &fixture.root, fixture.options(Some("/help")))
            .unwrap_err()
            .to_string();
        assert!(
            message.contains("orientation after it was not delivered"),
            "{message}"
        );
        assert!(message.contains("before anything was sent"), "{message}");
        assert!(!fixture.verbs().iter().any(|verb| verb == "send"));
    }

    #[test]
    fn session_prefixes_are_never_recorded_or_attached() {
        for printed in ["0b7c", "0B7C9A2E-1F3D-4C5B-8A69-2D4E6F8A0B1C", "session-7"] {
            let fixture = Fixture::new();
            fixture.respond("create", Some(&format!("{printed}\n")), None, None);
            let message = fixture.start(None).unwrap_err().to_string();
            assert!(
                message.contains("no recognizable session ID"),
                "{printed}: {message}"
            );
            assert!(
                fixture.herdr.commands.lock().unwrap().is_empty(),
                "{printed}"
            );
            assert_eq!(fixture.record()["session_value"], Value::Null, "{printed}");
        }
    }

    #[test]
    fn session_ids_must_be_complete_canonical_uuids() {
        assert_eq!(
            parse_session_id(&format!("  {SESSION}\n")).as_deref(),
            Some(SESSION)
        );
        for invalid in [
            "",
            "\n",
            "two\nlines",
            "has space",
            "-leading",
            "a\0b",
            "0b7c",
            "0b7c9a2e-1f3d-4c5b-8a69",
            "0B7C9A2E-1F3D-4C5B-8A69-2D4E6F8A0B1C",
            "0b7c9a2e-1f3d-4c5b-8a69-2d4e6f8a0b1cz",
            "0b7c9a2e_1f3d_4c5b_8a69_2d4e6f8a0b1c",
            "gb7c9a2e-1f3d-4c5b-8a69-2d4e6f8a0b1c",
        ] {
            assert!(parse_session_id(invalid).is_none(), "{invalid:?}");
        }
    }

    #[test]
    fn launch_placeholders_expand_to_the_name_host_and_directory() {
        let fixture = Fixture::new();
        fixture.list_row(true);
        let mut options = fixture.options(None);
        options.cloud = Some(CloudLaunch {
            harness: Some("claude-code".to_owned()),
            node_id: Some("{fqdn}".to_owned()),
            workspace: Some("{cwd}".to_owned()),
            title: Some("{name}-{host}".to_owned()),
            ..CloudLaunch::default()
        });
        fixture
            .manager()
            .start("sub-worker", &fixture.root, options)
            .unwrap();
        let cwd = fs::canonicalize(&fixture.root).unwrap();
        let create = &fixture.calls()[0];
        let value = |flag: &str| {
            let index = create.iter().position(|item| item == flag).unwrap();
            create[index + 1].clone()
        };
        assert_eq!(value("--title"), "sub-worker-node-a");
        assert_eq!(value("--node-id"), "node-a.example.test");
        assert_eq!(value("--workspace"), cwd.display().to_string());
        // The record keeps the expanded values, which status and every later verb report.
        let launch = &fixture.record()["agentcloud"]["launch"];
        assert_eq!(launch["title"], "sub-worker-node-a");
        assert_eq!(launch["node_id"], "node-a.example.test");
    }

    #[test]
    fn launch_placeholders_refuse_unknown_names_and_unresolvable_hosts() {
        assert!(CloudLaunch::default().validate("profile").is_ok());
        for (launch, expected) in [
            (
                CloudLaunch {
                    title: Some("{nme}".to_owned()),
                    ..CloudLaunch::default()
                },
                "unknown placeholder",
            ),
            (
                CloudLaunch {
                    title: Some("open {name".to_owned()),
                    ..CloudLaunch::default()
                },
                "unknown placeholder",
            ),
            (
                CloudLaunch {
                    workspace: Some("relative{cwd}".to_owned()),
                    ..CloudLaunch::default()
                },
                "absolute path",
            ),
            (
                CloudLaunch {
                    title: Some(" ".to_owned()),
                    ..CloudLaunch::default()
                },
                "title must be a nonempty single-line string",
            ),
        ] {
            let message = launch.validate("profile").unwrap_err().to_string();
            assert!(
                message.contains(expected),
                "{expected:?} not in {message:?}"
            );
        }
        let template = CloudLaunch {
            node_id: Some("{host}".to_owned()),
            ..CloudLaunch::default()
        };
        template.validate("profile").unwrap();
        let unknown_host = LaunchContext {
            name: "sub-worker",
            hostname: None,
            cwd: "/work",
        };
        let message = template
            .expand("profile", &unknown_host)
            .unwrap_err()
            .to_string();
        assert!(message.contains("host name is unknown"), "{message}");
        // Braces that arrive through an expanded value are literal, never re-expanded.
        let braced = CloudLaunch {
            workspace: Some("{cwd}".to_owned()),
            ..CloudLaunch::default()
        }
        .expand(
            "profile",
            &LaunchContext {
                name: "sub-worker",
                hostname: None,
                cwd: "/work/{name}",
            },
        )
        .unwrap();
        assert_eq!(braced.workspace.as_deref(), Some("/work/{name}"));
        braced.validate_expanded("agent record").unwrap();
    }

    fn self_manager(fixture: &Fixture) -> ManagedAgents<'_, Herdr> {
        ManagedAgents::new(&fixture.herdr, &fixture.root.join("registry"))
            .unwrap()
            .with_inherited_workspace(None)
            .with_cloud_tools(CloudTools {
                caller_session: Some(SESSION.to_owned()),
                ambient_session: Some(SESSION.to_owned()),
                ..fixture.tools()
            })
    }

    fn self_options() -> StartOptions {
        StartOptions {
            harness: CLOUD_HARNESS.to_owned(),
            ..StartOptions::default()
        }
    }

    #[test]
    fn attach_self_presents_the_callers_session_without_touching_agentcloud() {
        let fixture = Fixture::new();
        fixture.list_row(true);
        let manager = self_manager(&fixture);
        let status = manager
            .attach_self("sub-worker", &fixture.root, self_options())
            .unwrap();
        assert_eq!(status["name"], "sub-worker");
        // No create, send, or halt: only the status listing ran.
        assert!(
            fixture.verbs().iter().all(|verb| verb == "list"),
            "{:?}",
            fixture.verbs()
        );
        let base = fs::canonicalize(&fixture.root)
            .unwrap()
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        assert_eq!(*fixture.herdr.labels.lock().unwrap(), vec![base]);
        let commands = fixture.herdr.commands.lock().unwrap().clone();
        assert_eq!(
            commands[0].2,
            strings(&["--ws-url", ENDPOINT, "-s", SESSION])
        );
        let record = fixture.record();
        assert_eq!(record["session_value"], SESSION);
        assert_eq!(record["lifecycle"], "running");
        assert_eq!(record["agentcloud"]["attached_self"], true);

        let message = manager
            .attach_self("sub-again", &fixture.root, self_options())
            .unwrap_err()
            .to_string();
        assert!(
            message.contains("already registered as \"sub-worker\""),
            "{message}"
        );
        assert!(!fixture.root.join("registry/agents/sub-again").exists());

        // Agents this session starts without an explicit workspace join the attached one.
        // The fake gives every label the same workspace, so move the attached tab elsewhere.
        fixture.herdr.panes.lock().unwrap()[0].workspace_id = "self-workspace".to_owned();
        let mut attached = manager.load("sub-worker").unwrap();
        attached.workspace_id = Some("self-workspace".to_owned());
        manager.save(&attached).unwrap();
        let mut options = fixture.options(None);
        options.workspace_id = None;
        fixture.respond(
            "create",
            Some("c0ffee00-0000-4000-8000-000000000003\n"),
            None,
            None,
        );
        manager.start("sub-child", &fixture.root, options).unwrap();
        let child: Value =
            agent::read_private_json(&fixture.root.join("registry/agents/sub-child/agent.json"))
                .unwrap();
        assert_eq!(child["workspace_id"], "self-workspace");

        let stopped = manager.stop("sub-worker").unwrap();
        assert_eq!(stopped["session_halted"], false);
        assert_eq!(stopped["session_archived"], false);
        assert_eq!(stopped["pane_closed"], true);
        assert!(
            !fixture
                .verbs()
                .iter()
                .any(|verb| verb == "halt" || verb == "archive"),
            "stop must never halt or archive the caller's own session: {:?}",
            fixture.verbs()
        );
        assert!(!fixture.root.join("registry/agents/sub-worker").exists());
    }

    #[test]
    fn attach_self_is_refused_outside_an_agentcloud_session() {
        let fixture = Fixture::new();
        let message = fixture
            .manager()
            .attach_self("sub-worker", &fixture.root, self_options())
            .unwrap_err()
            .to_string();
        assert!(
            message.contains("$AGENTCLOUD_SESSION_ID is unset"),
            "{message}"
        );
        let partial = ManagedAgents::new(&fixture.herdr, &fixture.root.join("registry"))
            .unwrap()
            .with_cloud_tools(CloudTools {
                ambient_session: Some("0b7c9a2e".to_owned()),
                ..fixture.tools()
            });
        let message = partial
            .attach_self("sub-worker", &fixture.root, self_options())
            .unwrap_err()
            .to_string();
        assert!(message.contains("not a complete session ID"), "{message}");
        assert!(fixture.calls().is_empty());
        assert!(fixture.herdr.commands.lock().unwrap().is_empty());
        assert!(!fixture.root.join("registry/agents/sub-worker").exists());
    }

    #[test]
    fn direct_report_cloud_start_refuses_before_create() {
        let fixture = Fixture::new();
        fixture.list_row(true);
        fixture.start(Some("First.")).unwrap();
        // Copy the running record for a coordinator and eight reports.
        let template = fixture.record();
        for name in [
            "coord", "lane-a", "lane-b", "lane-c", "lane-d", "lane-e", "lane-f", "lane-g", "lane-h",
        ] {
            let mut value = template.clone();
            value["name"] = json!(name);
            value["token"] = json!(format!("{name}-generation"));
            value["pane_id"] = json!(format!("{name}-pane"));
            value["tab_id"] = json!(format!("{name}-tab"));
            value["session_value"] = Value::Null;
            value["native_session"] = Value::Null;
            value.as_object_mut().unwrap().remove("managed_by");
            value.as_object_mut().unwrap().remove("created_by");
            if name != "coord" {
                value["managed_by"] = json!({
                    "agent": "coord",
                    "registry": fs::canonicalize(fixture.root.join("registry")).unwrap().display().to_string(),
                    "token": "coord-generation", "proof": "assigned",
                });
            }
            let directory = fixture.root.join(format!("registry/agents/{name}"));
            DirBuilder::new().mode(0o700).create(&directory).unwrap();
            agent::atomic_json(&directory.join("agent.json"), &value).unwrap();
        }
        let manager = fixture.manager();
        manager.coordinator_set("coord").unwrap();
        let calls = fixture.calls().len();
        let error = manager
            .start_with_reasoning_effort(
                "ninth",
                &fixture.root,
                "high",
                fixture.options(Some("Ninth.")),
            )
            .unwrap_err();
        assert_eq!(error.exit_code(), 1, "{error}");
        assert_eq!(fixture.calls().len(), calls, "no agentcloudctl create call");
        assert!(!fixture.root.join("registry/agents/ninth").exists());
    }

    #[test]
    fn direct_report_cloud_delegate_size_and_other_sender_retry() {
        let fixture = Fixture::new();
        fixture.list_row(true);
        fixture.start(None).unwrap();
        fixture.respond("send-message", Some("msg-7\n"), None, None);
        let template = fixture.record();
        for name in ["coord", "lane-a", "lane-b"] {
            let mut value = template.clone();
            value["name"] = json!(name);
            value["token"] = json!(format!("{name}-generation"));
            value["pane_id"] = json!(format!("{name}-pane"));
            value["tab_id"] = json!(format!("{name}-tab"));
            value["session_value"] = Value::Null;
            value["native_session"] = Value::Null;
            value.as_object_mut().unwrap().remove("managed_by");
            value.as_object_mut().unwrap().remove("created_by");
            let directory = fixture.root.join(format!("registry/agents/{name}"));
            DirBuilder::new().mode(0o700).create(&directory).unwrap();
            agent::atomic_json(&directory.join("agent.json"), &value).unwrap();
        }
        fixture.manager().coordinator_set("coord").unwrap();
        let names = strings(&["lane-a", "lane-b"]);
        let brief = fixture.root.join("brief.md");
        let sender = crate::sender_header::Sender::Agent("coord".to_owned());
        // Raw under the cloud limit; shown as escapes, over it, and
        // refused before any lane moves or tool runs.
        let oversized = format!("Take them.\n{}", "\u{1b}".repeat(20_000));
        fs::write(&brief, &oversized).unwrap();
        let calls = fixture.calls().len();
        let error = fixture
            .manager()
            .delegate("sub-worker", &names, &oversized, &brief, &sender, false)
            .unwrap_err();
        assert_eq!(error.exit_code(), 1, "{error}");
        assert!(error.to_string().contains("shown as escapes"), "{error}");
        assert_eq!(fixture.calls().len(), calls);
        let lane =
            agent::read_private_json(&fixture.root.join("registry/agents/lane-a/agent.json"))
                .unwrap();
        assert!(lane.get("managed_by").is_none(), "{lane}");

        // A peer send succeeds; a human retry of the same brief finds
        // the delivered receipt and journals no second brief, though
        // agentcloud's own key is scoped to the first sender.
        fs::write(&brief, "Take them.\n").unwrap();
        let peer = ManagedAgents::new(&fixture.herdr, &fixture.root.join("registry"))
            .unwrap()
            .with_cloud_tools(CloudTools {
                caller_session: Some("c0ffee00-0000-4000-8000-000000000001".to_owned()),
                ..fixture.tools()
            });
        let result = peer
            .delegate("sub-worker", &names, "Take them.\n", &brief, &sender, false)
            .unwrap();
        assert_eq!(result["moved"], json!(names), "{result}");
        let sends = |fixture: &Fixture| {
            fixture
                .verbs()
                .iter()
                .filter(|verb| matches!(verb.as_str(), "send" | "send-message"))
                .count()
        };
        assert_eq!(sends(&fixture), 1, "{:?}", fixture.verbs());
        let again = fixture
            .manager()
            .delegate("sub-worker", &names, "Take them.\n", &brief, &sender, false)
            .unwrap();
        assert_eq!(again["message"]["state"], "delivered", "{again}");
        assert_eq!(sends(&fixture), 1, "{:?}", fixture.verbs());
    }

    #[test]
    fn a_send_to_a_departing_lane_skips_the_endpoint_and_still_journals() {
        let fixture = Fixture::new();
        fixture.list_row(false);
        fixture.start(None).unwrap();
        let path = fixture.root.join("registry/agents/sub-worker/agent.json");
        let mut document = fixture.record();
        document["agentcloud"]["endpoint"] = Value::Null;
        agent::atomic_json(&path, &document).unwrap();
        let token = document["token"].as_str().unwrap().to_owned();
        crate::subagents::coordination::write_departure(
            &fixture.root.join("registry"),
            "sub-worker",
            &token,
        )
        .unwrap();
        let before = fs::read(&path).unwrap();
        let sent = fixture
            .manager()
            .send_cloud("sub-worker", "please look", Some("pinned-1"))
            .unwrap();
        assert_eq!(sent["outcome"], "journaled", "{sent}");
        let call = fixture.calls().pop().unwrap();
        assert_eq!(call[0], "send");
        assert!(
            call.contains(&ENDPOINT.to_owned()),
            "the send went to the resolved endpoint anyway: {call:?}"
        );
        assert_eq!(fs::read(&path).unwrap(), before);
        assert!(fixture.record()["agentcloud"]["endpoint"].is_null());
        fs::remove_dir_all(fixture.root.join("registry/departures")).unwrap();
        fixture
            .manager()
            .send_cloud("sub-worker", "again", Some("pinned-2"))
            .unwrap();
        assert_eq!(fixture.record()["agentcloud"]["endpoint"], ENDPOINT);
    }

    /// A strictly proved loser for the cloud lane: the filename and
    /// document token are a former generation the lineage names, no
    /// marker names its session, and no queue custody stands beside
    /// it. The cloud fixture has its own record type, so this copies
    /// the launch-spec planter's document shape rather than sharing it.
    fn plant_cloud_loser(fixture: &Fixture, former: &str, ids: &[&str]) -> PathBuf {
        let path = fixture.root.join("registry/agents/sub-worker/agent.json");
        let mut document = fixture.record();
        let mut tokens = document["former_tokens"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        if !tokens.contains(&json!(former)) {
            tokens.push(json!(former));
        }
        document["former_tokens"] = json!(tokens);
        document.as_object_mut().unwrap().remove("harness_switch");
        agent::atomic_json(&path, &document).unwrap();
        let journal = fixture
            .root
            .join(format!("registry/.restarts/{former}.json"));
        agent::create_private_directory(
            journal.parent().unwrap(),
            "test restart journals",
            false,
            false,
        )
        .unwrap();
        agent::atomic_json(
            &journal,
            &json!({
                "schema": "agentctl-restart/v1", "name": "sub-worker",
                "token": former, "session": "superseded-session", "phase": "exited",
                "discarded_queued_input": [], "stopped_background_items": [],
                "harness_switch": {"from": "muse", "from_session": "old-session",
                    "harness": "codex", "profile": "codex-fast",
                    "session": "superseded-session"},
                "replace": {"brief": "the superseded brief", "digest": "0".repeat(64)},
                "old_record": document,
                "orphan_custody_unrestored": ids,
            }),
        )
        .unwrap();
        journal
    }

    fn cloud_loser_row(fixture: &Fixture, token: &str, bytes: &[u8], ids: &[&str]) -> Value {
        let registry = fixture.root.join("registry");
        let digest = format!("{:x}", Sha256::digest(bytes));
        json!({
            "journal": format!("{}/{}.json", registry.join(".restarts").display(),
                super::super::token_marker(token)),
            "journal_sha256": digest,
            "quarantine": format!("{}/{}.json",
                registry.join(".restarts/custody/retired").display(),
                super::super::token_marker(&format!("{token}.{digest}"))),
            "operation": "interrupted replace",
            "phase": "exited",
            "unrestored": ids,
            "dry_run": false,
        })
    }

    #[test]
    fn a_cloud_restart_reports_a_real_retirement_and_keeps_its_carry() {
        // #3437 loser retirement. A cloud lane never reaches the
        // restart's locked block, so the unconditional early cluster
        // is the only retirement it gets. Nothing publishes a
        // generation here, which means the carry stands unspent and
        // a second restart names the prompt again without a
        // retirement field. An empty set takes the judged branch
        // instead, and an owed journal beside the loser still
        // refuses in the cloud route's own pin check.
        let fixture = Fixture::new();
        fixture.list_row(true);
        fixture.start(None).unwrap();
        let token = fixture.record()["token"].as_str().unwrap().to_owned();
        let loser = plant_cloud_loser(&fixture, "former-generation", &["journal-1"]);
        let bytes = fs::read(&loser).unwrap();
        let result = fixture
            .manager()
            .restart(
                "sub-worker",
                false,
                Duration::from_secs(5),
                Duration::from_secs(5),
            )
            .unwrap();
        assert_eq!(result["action"], "restarted", "{result}");
        assert_eq!(
            result["retired_switch_journals"],
            json!([cloud_loser_row(
                &fixture,
                "former-generation",
                &bytes,
                &["journal-1"]
            )]),
            "{result}"
        );
        assert_eq!(
            result["orphan_custody_unrestored"],
            json!(["journal-1"]),
            "{result}"
        );
        assert!(
            !result.to_string().contains("former-generation"),
            "{result}"
        );
        let verbs = fixture.verbs();
        assert_eq!(&verbs[verbs.len() - 2..], ["halt", "resume"], "{verbs:?}");
        assert!(!loser.exists());
        let retired: Vec<_> = fs::read_dir(fixture.root.join("registry/.restarts/custody/retired"))
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .collect();
        assert_eq!(retired.len(), 1, "{retired:?}");
        assert_eq!(fs::read(&retired[0]).unwrap(), bytes);
        let carry = fixture.root.join(format!(
            "registry/.restarts/custody/{token}.unrestored.json"
        ));
        let doc: Value = serde_json::from_slice(&fs::read(&carry).unwrap()).unwrap();
        assert_eq!(
            doc["orphan_custody_unrestored"],
            json!(["journal-1"]),
            "{doc}"
        );
        let again = fixture
            .manager()
            .restart(
                "sub-worker",
                false,
                Duration::from_secs(5),
                Duration::from_secs(5),
            )
            .unwrap();
        assert_eq!(
            again["orphan_custody_unrestored"],
            json!(["journal-1"]),
            "{again}"
        );
        assert!(again.get("retired_switch_journals").is_none(), "{again}");

        // Empty set: the row alone, no custody field.
        let fixture = Fixture::new();
        fixture.list_row(true);
        fixture.start(None).unwrap();
        let loser = plant_cloud_loser(&fixture, "former-generation", &[]);
        let bytes = fs::read(&loser).unwrap();
        let result = fixture
            .manager()
            .restart(
                "sub-worker",
                false,
                Duration::from_secs(5),
                Duration::from_secs(5),
            )
            .unwrap();
        assert_eq!(result["action"], "restarted", "{result}");
        assert_eq!(
            result["retired_switch_journals"],
            json!([cloud_loser_row(&fixture, "former-generation", &bytes, &[])]),
            "{result}"
        );
        assert!(
            result.get("orphan_custody_unrestored").is_none(),
            "{result}"
        );
        assert!(!loser.exists());

        // Owed beside it: the loser retires, then the pin check
        // refuses before any halt, naming the mutation.
        let fixture = Fixture::new();
        fixture.list_row(true);
        fixture.start(None).unwrap();
        let token = fixture.record()["token"].as_str().unwrap().to_owned();
        let loser = plant_cloud_loser(&fixture, "former-generation", &["journal-1"]);
        let document = fixture.record();
        let owed = fixture
            .root
            .join(format!("registry/.restarts/{token}.json"));
        agent::atomic_json(
            &owed,
            &json!({
                "schema": "agentctl-restart/v1", "name": "sub-worker",
                "token": token, "session": "owed-session", "phase": "exited",
                "discarded_queued_input": [], "stopped_background_items": [],
                "harness_switch": {"from": "muse", "from_session": "old-session",
                    "harness": "codex", "profile": "codex-fast", "session": "owed-session"},
                "replace": Value::Null, "old_record": document,
                "orphan_custody_unrestored": ["owed-1"],
            }),
        )
        .unwrap();
        let before = fixture.calls().len();
        let error = fixture
            .manager()
            .restart(
                "sub-worker",
                false,
                Duration::from_secs(5),
                Duration::from_secs(5),
            )
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("superseded switch journal retirement:"),
            "{error}"
        );
        assert!(!loser.exists(), "the loser wasn't retired: {error}");
        assert!(owed.exists(), "the owed journal moved");
        assert_eq!(
            fixture.calls().len(),
            before,
            "a cloud verb ran past the pin: {:?}",
            fixture.verbs()
        );
    }
}
