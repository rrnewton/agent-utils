//! Routes: how the sender reaches a contact's host (design section 10).
//! Drivers are in code behind the [`Route`] trait; routes are data.
//! Every host route ends at the receiving host's own `agent-teams serve`.

use crate::jsonfile::DataResult;
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::Arc;

/// How one attempt over a host route ended (design section 10.2).
#[derive(Debug, Clone)]
pub enum AttemptOutcome {
    /// The remote agent-teams answered the protocol; the JSON decides.
    Answered(Value),
    /// Definite: the route proves the envelope cannot have reached `accept`.
    NotDelivered(String),
    /// Anything else; resolved by asking, never by resending blind.
    Ambiguous(String),
    /// Definite skip decided before posting (e.g. too large for the
    /// route): typed, so callers classify it without matching text.
    Skipped(String),
}

/// A route: a way to run `agent-teams serve VERB` on a target host.
pub trait Route {
    /// Route name from `routes.d`.
    fn name(&self) -> &str;
    /// Run one verb (`accept`, `receipt`, `fence`, `probe`, `ping`) with a
    /// JSON payload, classifying the outcome.
    fn run_verb(&self, verb: &str, payload: &Value) -> AttemptOutcome;
    /// Whether bodies on this route are visible beyond the two agent-teams
    /// processes (chat routes, hub relay); `--private` skips such routes.
    fn exposes_body(&self) -> bool {
        false
    }
    /// Whether this is a chat relay route (the fallback, never first).
    fn is_relay(&self) -> bool {
        false
    }
    /// Whether this relay route also mirrors direct deliveries (#782
    /// agent-teams-relay-mirror): a copy of each envelope delivered over
    /// a direct route is posted through it, under the same ID.
    fn is_mirror(&self) -> bool {
        false
    }
    /// Why a mirror post through this route would not be attempted, if it
    /// would not. Mirror posts draw on their own allowance, never the
    /// delivery allowance: mirroring must not starve a real fallback.
    fn mirror_skip_reason(&self, envelope_bytes: usize) -> Option<String> {
        self.skip_reason(envelope_bytes)
    }
    /// Post the mirror copy of an already-delivered envelope. The
    /// default is an ordinary `accept`; relay routes keep mirror posts
    /// in their own posted set and rate file, so a mirror can never make
    /// a later fallback answer ambiguous.
    fn run_mirror(&self, envelope: &Value) -> AttemptOutcome {
        self.run_verb("accept", envelope)
    }
    /// A definite skip reason known before attempting (link down, too large).
    fn skip_reason(&self, _envelope_bytes: usize) -> Option<String> {
        None
    }
    /// The size this route should judge an envelope by: relay routes
    /// judge the escaped fence serialization, not the raw envelope.
    fn size_for_skip(&self, envelope: &Value) -> usize {
        envelope.to_string().len()
    }
}

/// The serve banner. A driver writes the envelope only after reading it, so
/// no banner means the envelope was never sent: definite (section 10.2).
pub fn banner(host: &str) -> String {
    format!(
        "agent-teams-serve/1 ready {} {}",
        host,
        crate::timeutil::boot_id()
    )
}

/// Read the banner line from a serve child; `None` ends the attempt as
/// not-delivered.
fn read_banner(reader: &mut impl BufRead) -> Option<String> {
    let line = crate::uplink::read_line_bounded(reader, 1_024).ok()??;
    line.starts_with("agent-teams-serve/1 ready ")
        .then_some(line)
}

/// Longest answer read from another host.
const MAX_ANSWER_BYTES: usize = 4 * 1024 * 1024;
/// How long a child may still run after its answer.
const EXIT_GRACE: std::time::Duration = std::time::Duration::from_secs(10);
/// Default `answer_timeout_seconds`: how long one exchange may take.
pub const DEFAULT_ANSWER_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);

/// Write one length-prefixed frame: `<verb>\n<len>\n<payload>`.
fn write_frame(writer: &mut impl Write, verb: &str, payload: &Value) -> std::io::Result<()> {
    let text = payload.to_string();
    writeln!(writer, "{verb}")?;
    writeln!(writer, "{}", text.len())?;
    writer.write_all(text.as_bytes())?;
    writer.flush()
}

/// Read one frame (used by `serve`). Acts only on a complete frame whose
/// JSON parses, so a cut-off write does nothing.
pub fn read_frame(reader: &mut impl BufRead) -> Option<(String, Value)> {
    let mut verb = String::new();
    if reader.read_line(&mut verb).ok()? == 0 {
        return None;
    }
    let mut len_line = String::new();
    reader.read_line(&mut len_line).ok()?;
    let len: usize = len_line.trim().parse().ok()?;
    if len > 16 * 1024 * 1024 {
        return None;
    }
    let mut buf = vec![0u8; len];
    reader.read_exact(&mut buf).ok()?;
    let payload: Value = serde_json::from_slice(&buf).ok()?;
    Some((verb.trim().to_string(), payload))
}

/// Where an exchange with a deadline stands.
const WAITING: u8 = 0;
const SENDING: u8 = 1;
const GIVEN_UP: u8 = 2;

/// [`exchange`] with a deadline: the other host may be broken or hostile.
/// The exchange has its own thread, because a process the child started can
/// hold the pipes open after the child itself is killed.
fn run_child_verb(
    mut child: Child,
    verb: &str,
    payload: &Value,
    limit: std::time::Duration,
) -> AttemptOutcome {
    let (Some(stdout), Some(stdin)) = (child.stdout.take(), child.stdin.take()) else {
        let _ = child.kill();
        let _ = child.wait();
        return AttemptOutcome::NotDelivered("serve child has no pipes".to_string());
    };
    let stage = Arc::new(AtomicU8::new(WAITING));
    let (sender, outcome) = std::sync::mpsc::channel();
    let (verb, payload, shared) = (verb.to_string(), payload.clone(), Arc::clone(&stage));
    std::thread::spawn(move || {
        let _ = sender.send(exchange(stdout, stdin, &verb, &payload, &shared));
    });
    let outcome = outcome.recv_timeout(limit).unwrap_or_else(|_| {
        // Whoever moves the stage first decides whether anything was sent.
        match stage.compare_exchange(WAITING, GIVEN_UP, Ordering::SeqCst, Ordering::SeqCst) {
            Ok(_) => AttemptOutcome::NotDelivered(
                "no serve banner in time; envelope never sent".to_string(),
            ),
            Err(_) => AttemptOutcome::Ambiguous("no answer in time".to_string()),
        }
    });
    if matches!(outcome, AttemptOutcome::Answered(_)) {
        // Let it end by itself, but not for ever.
        let answered = std::time::Instant::now();
        while answered.elapsed() < limit.min(EXIT_GRACE) {
            if !matches!(child.try_wait(), Ok(None)) {
                return outcome;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    outcome
}

fn exchange(
    stdout: std::process::ChildStdout,
    mut stdin: std::process::ChildStdin,
    verb: &str,
    payload: &Value,
    stage: &AtomicU8,
) -> AttemptOutcome {
    let mut reader = BufReader::new(stdout);
    if read_banner(&mut reader).is_none() {
        return AttemptOutcome::NotDelivered("no serve banner; envelope never sent".to_string());
    }
    if stage
        .compare_exchange(WAITING, SENDING, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return AttemptOutcome::NotDelivered("given up before sending".to_string());
    }
    if write_frame(&mut stdin, verb, payload).is_err() {
        return AttemptOutcome::Ambiguous("frame write failed after the banner".to_string());
    }
    drop(stdin);
    let Ok(Some(answer)) = crate::uplink::read_line_bounded(&mut reader, MAX_ANSWER_BYTES) else {
        return AttemptOutcome::Ambiguous("no answer after the envelope was sent".to_string());
    };
    match serde_json::from_str::<Value>(answer.trim()) {
        Ok(value) => AttemptOutcome::Answered(value),
        Err(e) => AttemptOutcome::Ambiguous(format!("unreadable answer: {e}")),
    }
}

/// The built-in `local` route: `serve` as a child of this binary. It can
/// only reach this host: for any other target host it is skipped
/// definitely, so one `teams.json` can name `local` first for every host
/// (live-trial finding, 2026-10-25: config sync between hosts made the
/// spoke read the hub's route list and run its own serve, which correctly
/// route-refused the envelope but wasted the attempt).
pub struct LocalRoute {
    /// Route name.
    pub name: String,
    /// Binary to run (this executable).
    pub program: PathBuf,
    /// This host's key, passed as `--peer`.
    pub peer: String,
    /// Host this route was built to reach.
    pub target_host: String,
}

impl Route for LocalRoute {
    fn name(&self) -> &str {
        &self.name
    }
    fn skip_reason(&self, _envelope_bytes: usize) -> Option<String> {
        if self.target_host == self.peer {
            None
        } else {
            Some(format!(
                "local route cannot reach host {}",
                self.target_host
            ))
        }
    }
    fn run_verb(&self, verb: &str, payload: &Value) -> AttemptOutcome {
        let child = Command::new(&self.program)
            .args(["serve", "--stdio", "--peer", &self.peer])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn();
        match child {
            Ok(child) => run_child_verb(child, verb, payload, DEFAULT_ANSWER_TIMEOUT),
            Err(e) => AttemptOutcome::NotDelivered(format!("local serve failed to start: {e}")),
        }
    }
}

/// Default `link.ping_seconds`: the runner pings this often, and a
/// health record is current for twice as long (design section 10.3).
pub const DEFAULT_LINK_PING_SECONDS: u64 = 30;
/// Default `link.down_after_failures`.
pub const DEFAULT_LINK_DOWN_AFTER_FAILURES: u32 = 3;

/// When a link health record was last checked, in Unix milliseconds.
/// `checked_at` is the stamp; a record from before that field carries
/// only `since`, which the old writer rewrote on every ping, so that
/// stamp is the same fact for those files. A `checked_at` that is
/// present but unusable doesn't fall back to `since`, which says when
/// the state began rather than when anyone last looked.
pub fn link_checked_at_ms(state: &Value) -> Option<i64> {
    let field = if state.get("checked_at").is_some() {
        "checked_at"
    } else {
        "since"
    };
    state
        .get(field)
        .and_then(Value::as_str)
        .and_then(crate::timeutil::parse_rfc3339_ms)
}

/// Whether an operator put this link down with `link down`. That is a
/// decision, not an observation, so it does not go stale. The legacy
/// spelling is down with no failures, which only `link down` wrote:
/// the runner's down always counted its failures first.
pub fn link_is_manual_down(state: &Value) -> bool {
    state.get("state").and_then(Value::as_str) == Some("down")
        && match state.get("manual").and_then(Value::as_bool) {
            Some(manual) => manual,
            None => state.get("consecutive_failures").and_then(Value::as_u64) == Some(0),
        }
}

/// Whether a health record still says anything about the link
/// (#3115). A supervisor that died leaves its last record behind, and
/// that record used to skip the route forever; now it counts only
/// while it is fresher than twice the ping interval, as section 10.3
/// specified. A missing, unparseable or future stamp proves nothing,
/// so the sender tries the route and learns from the attempt.
pub fn link_health_is_current(state: &Value, ping_seconds: u64, now_ms: i64) -> bool {
    if link_is_manual_down(state) {
        return true;
    }
    let Some(checked_ms) = link_checked_at_ms(state) else {
        return false;
    };
    let age_ms = now_ms.saturating_sub(checked_ms);
    let window_ms = (ping_seconds as i64).saturating_mul(2_000);
    (0..window_ms).contains(&age_ms)
}

/// Whether this record lets a sender skip the route without trying
/// it: down, and still current.
pub fn link_known_down(state: &Value, ping_seconds: u64, now_ms: i64) -> bool {
    state.get("state").and_then(Value::as_str) == Some("down")
        && link_health_is_current(state, ping_seconds, now_ms)
}

/// The `ssh` driver (design section 10.3). With `use_user_ssh_config` it runs
/// OpenSSH as the owner does; otherwise it runs with `-F none`, a dedicated
/// identity and its own known-hosts file.
pub struct SshRoute {
    /// Route name.
    pub name: String,
    /// ssh target host.
    pub target: String,
    /// ssh user, when set.
    pub user: Option<String>,
    /// Dedicated identity file, when set.
    pub identity: Option<PathBuf>,
    /// Own known-hosts file, when set.
    pub known_hosts: Option<PathBuf>,
    /// Use the owner's ssh configuration (allowed permanently, section 10.3).
    pub use_user_ssh_config: bool,
    /// Remote `agent-teams` binary path.
    pub remote_binary: String,
    /// This host's key, passed as `--peer`.
    pub peer: String,
    /// Connect timeout in seconds.
    pub connect_timeout: u32,
    /// Another route's control socket to reuse (managed link), when up.
    pub control_path: Option<PathBuf>,
    /// Link mode: `none`, `on-demand` or `persistent`.
    pub link_mode: String,
    /// Link health file (for the known-down skip).
    pub link_state: Option<PathBuf>,
    /// How often `link run` pings, in seconds (`link.ping_seconds`,
    /// default 30). Health counts as current for twice this long.
    pub link_ping_seconds: u64,
    /// Failures before the link reads down (`link.down_after_failures`,
    /// default 3); fewer read degraded.
    pub link_down_after_failures: u32,
    /// How long one exchange may take (`answer_timeout_seconds`).
    pub answer_timeout: std::time::Duration,
    /// Maximum envelope bytes this route accepts.
    pub max_envelope_bytes: Option<usize>,
}

impl SshRoute {
    /// Build from route data, applying defaults.
    pub fn from_def(
        name: &str,
        raw: &Value,
        peer: &str,
        remote_binary: &str,
        links_dir: &std::path::Path,
    ) -> SshRoute {
        let expand = |key: &str| {
            raw.get(key)
                .and_then(Value::as_str)
                .map(crate::jsonfile::expand_home)
        };
        let link_mode = raw
            .get("link")
            .and_then(|l| l.get("mode"))
            .and_then(Value::as_str)
            .unwrap_or("none")
            .to_string();
        let use_user_ssh_config = raw
            .get("use_user_ssh_config")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        // With the owner's ssh configuration, never override Control*: the
        // owner's live master (already past publickey/2FA) is the link.
        // Forcing our own socket would start a fresh master that BatchMode
        // cannot authenticate (live-trial finding, 2026-10-25). Our own
        // on-demand master is only for dedicated-key routes.
        let control_path = if link_mode == "none" || use_user_ssh_config {
            None
        } else {
            Some(control_socket(name))
        };
        SshRoute {
            name: name.to_string(),
            target: raw
                .get("target")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            user: raw.get("user").and_then(Value::as_str).map(str::to_string),
            identity: expand("identity"),
            known_hosts: expand("known_hosts"),
            use_user_ssh_config,
            remote_binary: remote_binary.to_string(),
            peer: peer.to_string(),
            connect_timeout: raw
                .get("connect_timeout_seconds")
                .and_then(Value::as_u64)
                .unwrap_or(10) as u32,
            control_path,
            link_mode,
            link_state: Some(links_dir.join(format!("{name}.json"))),
            // The example routes have carried both fields since the
            // design; the runner used to ignore them and hard-code
            // 30 and 3, which no freshness window could then follow.
            link_ping_seconds: raw
                .get("link")
                .and_then(|l| l.get("ping_seconds"))
                .and_then(Value::as_u64)
                .filter(|n| (1..=3_600).contains(n))
                .unwrap_or(DEFAULT_LINK_PING_SECONDS),
            link_down_after_failures: raw
                .get("link")
                .and_then(|l| l.get("down_after_failures"))
                .and_then(Value::as_u64)
                .filter(|n| (1..=100).contains(n))
                .unwrap_or(u64::from(DEFAULT_LINK_DOWN_AFTER_FAILURES))
                as u32,
            answer_timeout: raw
                .get("answer_timeout_seconds")
                .and_then(Value::as_u64)
                .filter(|n| (1..=3_600).contains(n))
                .map_or(DEFAULT_ANSWER_TIMEOUT, std::time::Duration::from_secs),
            max_envelope_bytes: raw
                .get("capabilities")
                .and_then(|c| c.get("max_envelope_bytes"))
                .and_then(Value::as_u64)
                .map(|n| n as usize),
        }
    }

    /// The ssh argv for one session (without the verb frame).
    pub fn ssh_argv(&self) -> Vec<String> {
        let mut argv: Vec<String> = vec!["ssh".to_string()];
        if !self.use_user_ssh_config {
            argv.extend(["-F".into(), "none".into()]);
            argv.extend(["-o".into(), "BatchMode=yes".into()]);
            argv.extend(["-o".into(), "IdentitiesOnly=yes".into()]);
            argv.extend(["-o".into(), "IdentityAgent=none".into()]);
            argv.extend(["-o".into(), "ForwardAgent=no".into()]);
            argv.extend(["-o".into(), "ClearAllForwardings=yes".into()]);
            argv.extend(["-o".into(), "StrictHostKeyChecking=yes".into()]);
            if let Some(identity) = &self.identity {
                argv.extend(["-i".into(), identity.to_string_lossy().into_owned()]);
            }
            if let Some(known_hosts) = &self.known_hosts {
                argv.extend([
                    "-o".into(),
                    format!("UserKnownHostsFile={}", known_hosts.display()),
                ]);
            }
        } else {
            argv.extend(["-o".into(), "BatchMode=yes".into()]);
        }
        argv.extend([
            "-o".into(),
            format!("ConnectTimeout={}", self.connect_timeout),
        ]);
        argv.extend(["-o".into(), "ServerAliveInterval=15".into()]);
        argv.extend(["-o".into(), "ServerAliveCountMax=3".into()]);
        if let Some(control) = &self.control_path {
            argv.extend(["-o".into(), format!("ControlPath={}", control.display())]);
            if self.link_mode == "on-demand" {
                argv.extend(["-o".into(), "ControlMaster=auto".into()]);
                argv.extend(["-o".into(), "ControlPersist=120".into()]);
            }
        }
        if let Some(user) = &self.user {
            argv.extend(["-l".into(), user.clone()]);
        }
        argv.push(self.target.clone());
        argv.extend([
            self.remote_binary.clone(),
            "serve".into(),
            "--stdio".into(),
            "--peer".into(),
            self.peer.clone(),
        ]);
        argv
    }
}

impl Route for SshRoute {
    fn name(&self) -> &str {
        &self.name
    }
    fn skip_reason(&self, envelope_bytes: usize) -> Option<String> {
        if let Some(max) = self.max_envelope_bytes {
            if envelope_bytes > max {
                return Some(format!(
                    "envelope of {envelope_bytes} bytes over route limit {max}"
                ));
            }
        }
        if let Some(state_path) = &self.link_state {
            if let Ok(text) = std::fs::read_to_string(state_path) {
                if let Ok(state) = serde_json::from_str::<Value>(&text) {
                    if link_known_down(
                        &state,
                        self.link_ping_seconds,
                        crate::timeutil::now_unix_ms(),
                    ) {
                        return Some("link known down".to_string());
                    }
                }
            }
        }
        None
    }
    fn run_verb(&self, verb: &str, payload: &Value) -> AttemptOutcome {
        let argv = self.ssh_argv();
        let child = Command::new(&argv[0])
            .args(&argv[1..])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            // Never read, so never a pipe that can fill up and stall ssh.
            .stderr(Stdio::null())
            .spawn();
        match child {
            Ok(child) => run_child_verb(child, verb, payload, self.answer_timeout),
            Err(e) => AttemptOutcome::NotDelivered(format!("ssh failed to start: {e}")),
        }
    }
}

/// The control socket of a route's managed link (section 10.3).
pub fn control_socket(route: &str) -> PathBuf {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    runtime
        .join("agent-teams")
        .join("links")
        .join(format!("{route}.sock"))
}

/// The `command` driver in host mode (section 10.4): an argv template runs
/// `agent-teams serve` on the target host. Only declared `pre_exec_failure`
/// exits are definite; without a banner the attempt is ambiguous, because
/// the envelope was in the first write.
pub struct CommandRoute {
    /// Route name.
    pub name: String,
    /// Argv template; `{remote...}` splices the remote command.
    pub argv: Vec<String>,
    /// Template variables (`{vars.X}`, `{host.address}`).
    pub vars: std::collections::BTreeMap<String, String>,
    /// Remote `agent-teams` binary path.
    pub remote_binary: String,
    /// This host's key, passed as `--peer`.
    pub peer: String,
    /// Declared pre-exec failures: (exit code, stderr substring).
    pub pre_exec_failures: Vec<(i32, String)>,
    /// Whether the transport holds a conversation (banner protocol).
    pub interactive: bool,
}

impl CommandRoute {
    fn fill(&self, element: &str) -> String {
        let mut out = element.to_string();
        for (key, value) in &self.vars {
            out = out.replace(&format!("{{vars.{key}}}"), value);
            out = out.replace(&format!("{{{key}}}"), value);
        }
        out
    }
    fn full_argv(&self) -> Vec<String> {
        let remote = [
            self.remote_binary.clone(),
            "serve".to_string(),
            "--stdio".to_string(),
            "--peer".to_string(),
            self.peer.clone(),
        ];
        let mut argv = Vec::new();
        for element in &self.argv {
            if element == "{remote...}" {
                argv.extend(remote.iter().cloned());
            } else {
                argv.push(self.fill(element));
            }
        }
        argv
    }
}

impl Route for CommandRoute {
    fn name(&self) -> &str {
        &self.name
    }
    fn run_verb(&self, verb: &str, payload: &Value) -> AttemptOutcome {
        let argv = self.full_argv();
        let Some((program, args)) = argv.split_first() else {
            return AttemptOutcome::NotDelivered("command route has no argv".to_string());
        };
        let spawned = Command::new(program)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn();
        let mut child = match spawned {
            Ok(child) => child,
            Err(e) => {
                return AttemptOutcome::NotDelivered(format!("command route failed to start: {e}"))
            }
        };
        if !self.interactive {
            // The envelope goes in the first write, so any execution may have
            // accepted it; only declared pre-exec exits are definite.
            if let Some(mut stdin) = child.stdin.take() {
                let _ = writeln!(stdin, "{verb}");
                let _ = writeln!(stdin, "{}", payload.to_string().len());
                let _ = stdin.write_all(payload.to_string().as_bytes());
            }
            let output = child.wait_with_output();
            return match output {
                Ok(output) => {
                    let stdout = String::from_utf8_lossy(&output.stdout);
                    if let Some(line) = stdout.lines().next_back() {
                        if let Ok(value) = serde_json::from_str::<Value>(line) {
                            return AttemptOutcome::Answered(value);
                        }
                    }
                    let stderr = String::from_utf8_lossy(&output.stderr);
                    let code = output.status.code().unwrap_or(-1);
                    if self
                        .pre_exec_failures
                        .iter()
                        .any(|(exit, needle)| *exit == code && stderr.contains(needle))
                    {
                        AttemptOutcome::NotDelivered(format!(
                            "declared pre-exec failure (exit {code})"
                        ))
                    } else {
                        AttemptOutcome::Ambiguous(format!(
                            "command route exit {code} without an answer"
                        ))
                    }
                }
                Err(e) => AttemptOutcome::Ambiguous(format!("command route failed: {e}")),
            };
        }
        run_child_verb(child, verb, payload, DEFAULT_ANSWER_TIMEOUT)
    }
}

/// The chat relay route (design 10.6/10.7): a `command` route in `relay`
/// mode. `accept` posts one post per envelope through the route's
/// `post_argv`; it never retries a post (a second post in-process is
/// refused as ambiguous), and ambiguity is settled by the receipt in the
/// thread, read back through `list_argv`. Bodies are visible to every
/// channel member, so this route exposes the body and `--private` skips it.
pub struct ChatRelayRoute {
    /// Route name.
    pub name: String,
    /// Provider channel/space identifier.
    pub channel: String,
    /// Argv template posting one post (`{channel}`, `{text_file}`, ...).
    pub post_argv: Vec<String>,
    /// Argv template listing recent channel/thread posts for receipts.
    pub list_argv: Vec<String>,
    /// Maximum envelope bytes in one post; larger is a definite skip.
    pub max_envelope_bytes: Option<usize>,
    /// Maximum whole post in bytes, measured after escaping the visible
    /// text (`max_post_bytes` in the route definition, default
    /// [`crate::relay::DEFAULT_MAX_POST_BYTES`]). An envelope whose fence
    /// alone exceeds it skips the route rather than splitting the post.
    pub max_post_bytes: usize,
    /// Posts per hour over this route; over the limit is a definite skip.
    pub per_hour: u64,
    /// Rate-limit state file.
    pub rate_file: PathBuf,
    /// IDs already posted by this process (the relay never reposts).
    pub posted: std::sync::Mutex<std::collections::HashSet<String>>,
    /// Durable posted-ID file, so a restart does not repost and draw a
    /// duplicate `accepted` receipt cycle.
    pub posted_file: PathBuf,
    /// Mirror direct deliveries through this route (`"mirror": true` in
    /// the route definition; #782 agent-teams-relay-mirror).
    pub mirror: bool,
    /// Seconds a post command may run (`post_timeout_seconds`,
    /// default 10; raise it when the helper waits out rate limits).
    pub post_timeout_seconds: u64,
    /// Send an envelope too large for one post in parts (`"chunk_posts": true` in the route
    /// definition; default off until every receiver is proven to assemble them, #2420 R12).
    pub chunk_posts: bool,
    /// The state directory holding the sender's signing key, for the parts list's signature.
    pub state_dir: PathBuf,
    /// Mirror posts an hour (`limits.mirror_per_hour`, default 60),
    /// counted in `mirror_rate_file` only: a mirror never spends the
    /// delivery allowance a fallback needs.
    pub mirror_per_hour: u32,
    /// Timestamps of this route's mirror posts, one per line.
    pub mirror_rate_file: PathBuf,
    /// Durable mirror-posted-ID file, kept apart from `posted_file`: a
    /// mirror-posted ID must not make a later fallback post ambiguous.
    pub mirror_posted_file: PathBuf,
    mirror_posted: std::sync::Mutex<std::collections::HashSet<String>>,
}

impl ChatRelayRoute {
    /// Post an envelope too large for one post in parts (#2420 R12): the chunked envelope, then
    /// each part, in order. The ID counts as posted once the first post may have gone out, so a
    /// failure after it is ambiguous (the receiver delivers what arrived after 10 minutes, the
    /// missing parts named), never a silent repost.
    fn post_in_parts(&self, id: &str, envelope: &Value) -> AttemptOutcome {
        let posts =
            match crate::relay::chunked_posts(&self.state_dir, envelope, self.max_post_bytes) {
                Ok(posts) => posts,
                Err(reason) => return AttemptOutcome::Skipped(reason),
            };
        if self.per_hour > 0 && self.recent_posts() + posts.len() as u64 > self.per_hour {
            return AttemptOutcome::Skipped(format!(
                "relay rate limit ({} posts/hour) leaves no room for the {} posts this message needs",
                self.per_hour,
                posts.len()
            ));
        }
        let total = posts.len();
        for (index, text) in posts.iter().enumerate() {
            match crate::relay::run_post_argv_with_timeout(
                &self.post_argv,
                &self.channel,
                "",
                id,
                text,
                self.post_timeout_seconds,
            ) {
                Ok(_) => {
                    if index == 0 {
                        self.note_posted_id(id);
                    }
                    self.note_post();
                }
                Err(reason) if index == 0 && reason.contains("failed to start") => {
                    return AttemptOutcome::NotDelivered(reason);
                }
                Err(reason) => {
                    self.note_posted_id(id);
                    return AttemptOutcome::Ambiguous(format!(
                        "post {} of {total} failed: {reason}",
                        index + 1
                    ));
                }
            }
        }
        AttemptOutcome::Answered(json!({
            "outcome": "posted", "state": "in-custody",
            "detail": format!("posted to the relay channel in {total} parts; receipt follows in its thread"),
        }))
    }

    /// Whether the fenced envelope alone exceeds this route's post cap.
    fn envelope_alone_too_big(&self, envelope_bytes: usize) -> bool {
        // Estimate only (the rendered fence JSON-escapes characters at
        // 5 extra bytes each, #794): the exact rendered size is checked
        // again before anything is posted.
        envelope_bytes + crate::relay::fence_overhead() + crate::relay::TAG_AND_JOINS_MARGIN_BYTES
            > self.max_post_bytes
    }
    fn rendered_too_big(&self, text: &str) -> Option<String> {
        (crate::relay::measured_post_bytes(text) > self.max_post_bytes).then(|| {
            format!(
                "rendered post exceeds max_post_bytes {} (one post per envelope)",
                self.max_post_bytes
            )
        })
    }
    fn envelope_too_big_reason(&self, envelope_bytes: usize) -> String {
        format!(
            "envelope of {envelope_bytes} bytes plus its fence exceeds max_post_bytes {} (one post per envelope)",
            self.max_post_bytes
        )
    }
    fn recent_posts(&self) -> u64 {
        Self::recent_in(&self.rate_file)
    }
    fn recent_mirror_posts(&self) -> u64 {
        Self::recent_in(&self.mirror_rate_file)
    }
    fn recent_in(file: &std::path::Path) -> u64 {
        let now = crate::timeutil::now_unix_ms();
        let text = std::fs::read_to_string(file).unwrap_or_default();
        text.lines()
            .filter_map(|line| line.trim().parse::<i64>().ok())
            .filter(|at| now - at < 3_600_000)
            .count() as u64
    }
    fn note_mirror_posted_id(&self, id: &str) {
        let mut posted = self.mirror_posted.lock().unwrap_or_else(|p| p.into_inner());
        posted.insert(id.to_string());
        if let Some(parent) = self.mirror_posted_file.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let mut ids: Vec<String> = posted.iter().cloned().collect();
        ids.sort();
        if ids.len() > 4096 {
            let excess = ids.len() - 4096;
            ids.drain(0..excess);
        }
        let temp = self.mirror_posted_file.with_extension("tmp");
        if std::fs::write(&temp, ids.join("\n")).is_ok() {
            let _ = std::fs::rename(&temp, &self.mirror_posted_file);
        }
    }
    fn note_mirror_post(&self) {
        let now = crate::timeutil::now_unix_ms();
        if let Some(parent) = self.mirror_rate_file.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let mut text = std::fs::read_to_string(&self.mirror_rate_file).unwrap_or_default();
        text.push_str(&format!("{now}\n"));
        let _ = std::fs::write(&self.mirror_rate_file, text);
    }
    fn note_posted_id(&self, id: &str) {
        // Hold the mutex across the file update, and write through a
        // temp file plus rename so a crash cannot truncate the history.
        let mut posted = self.posted.lock().unwrap_or_else(|p| p.into_inner());
        posted.insert(id.to_string());
        if let Some(parent) = self.posted_file.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let mut ids: Vec<String> = posted.iter().cloned().collect();
        ids.sort();
        if ids.len() > 4096 {
            let excess = ids.len() - 4096;
            ids.drain(0..excess);
        }
        let temp = self.posted_file.with_extension("tmp");
        if std::fs::write(&temp, ids.join("\n")).is_ok() {
            let _ = std::fs::rename(&temp, &self.posted_file);
        }
    }
    fn note_post(&self) {
        let now = crate::timeutil::now_unix_ms();
        if let Some(parent) = self.rate_file.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let mut text = std::fs::read_to_string(&self.rate_file).unwrap_or_default();
        text.push_str(&format!("{now}\n"));
        let _ = std::fs::write(&self.rate_file, text);
    }
    /// Post arbitrary relay text (announcements) through this route.
    pub fn post_text(&self, text: &str) -> Result<String, String> {
        crate::relay::run_post_argv_with_timeout(
            &self.post_argv,
            &self.channel,
            "",
            "",
            text,
            self.post_timeout_seconds,
        )
    }
}

impl Route for ChatRelayRoute {
    fn size_for_skip(&self, envelope: &Value) -> usize {
        crate::relay::fence_json(envelope).len()
    }
    fn name(&self) -> &str {
        &self.name
    }
    fn exposes_body(&self) -> bool {
        true
    }
    fn is_relay(&self) -> bool {
        true
    }
    fn is_mirror(&self) -> bool {
        self.mirror
    }
    fn mirror_skip_reason(&self, envelope_bytes: usize) -> Option<String> {
        if self.envelope_alone_too_big(envelope_bytes) {
            return Some(self.envelope_too_big_reason(envelope_bytes));
        }
        if let Some(max) = self.max_envelope_bytes {
            if envelope_bytes > max {
                return Some(format!(
                    "envelope of {envelope_bytes} bytes over relay limit {max} (one post per envelope)"
                ));
            }
        }
        if self.mirror_per_hour > 0 && self.recent_mirror_posts() >= u64::from(self.mirror_per_hour)
        {
            return Some(format!(
                "mirror rate limit ({} posts/hour) reached",
                self.mirror_per_hour
            ));
        }
        None
    }
    fn run_mirror(&self, envelope: &Value) -> AttemptOutcome {
        let id = envelope
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        {
            let posted = self.mirror_posted.lock().unwrap_or_else(|p| p.into_inner());
            if posted.contains(&id) {
                return AttemptOutcome::Answered(json!({
                    "outcome": "posted", "state": "already-mirror-posted",
                    "detail": "mirror copy already posted for this ID",
                }));
            }
        }
        let text = crate::relay::render_post_with_limit(envelope, self.max_post_bytes);
        if let Some(reason) = self.rendered_too_big(&text) {
            return AttemptOutcome::Skipped(reason);
        }
        match crate::relay::run_post_argv_with_timeout(
            &self.post_argv,
            &self.channel,
            "",
            &id,
            &text,
            self.post_timeout_seconds,
        ) {
            Ok(_) => {
                self.note_mirror_posted_id(&id);
                self.note_mirror_post();
                AttemptOutcome::Answered(json!({
                    "outcome": "posted", "state": "in-custody",
                    "detail": "mirror copy posted to the relay channel",
                }))
            }
            Err(reason) if reason.contains("failed to start") => {
                AttemptOutcome::NotDelivered(reason)
            }
            Err(reason) => {
                // An uncertain mirror post is noted in the mirror set
                // only: the delivery posted set stays clean, so a later
                // fallback posts for real instead of going ambiguous.
                self.note_mirror_posted_id(&id);
                AttemptOutcome::Ambiguous(reason)
            }
        }
    }
    fn skip_reason(&self, envelope_bytes: usize) -> Option<String> {
        // Sent in parts (#2420 R12): only the whole-body cap applies; the posts are measured
        // when they are built.
        if self.chunk_posts
            && envelope_bytes
                <= crate::relay::MAX_CHUNKED_BODY_BYTES
                    + crate::relay::TAG_AND_JOINS_MARGIN_BYTES * 8
        {
            if self.per_hour > 0 && self.recent_posts() >= self.per_hour {
                return Some(format!(
                    "relay rate limit ({} posts/hour) reached",
                    self.per_hour
                ));
            }
            return None;
        }
        if self.envelope_alone_too_big(envelope_bytes) {
            return Some(self.envelope_too_big_reason(envelope_bytes));
        }
        if let Some(max) = self.max_envelope_bytes {
            if envelope_bytes > max {
                return Some(format!(
                    "envelope of {envelope_bytes} bytes over relay limit {max} (one post per envelope)"
                ));
            }
        }
        if self.per_hour > 0 && self.recent_posts() >= self.per_hour {
            return Some(format!(
                "relay rate limit ({} posts/hour) reached",
                self.per_hour
            ));
        }
        None
    }
    fn run_verb(&self, verb: &str, payload: &Value) -> AttemptOutcome {
        match verb {
            "accept" => {
                let id = payload
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                {
                    let posted = self.posted.lock().unwrap_or_else(|p| p.into_inner());
                    if posted.contains(&id) {
                        return AttemptOutcome::Ambiguous(
                            "relay route does not repost; settled by its receipt".to_string(),
                        );
                    }
                }
                let text = crate::relay::render_post_with_limit(payload, self.max_post_bytes);
                if let Some(reason) = self.rendered_too_big(&text) {
                    if !self.chunk_posts {
                        return AttemptOutcome::Skipped(reason);
                    }
                    return self.post_in_parts(&id, payload);
                }
                match crate::relay::run_post_argv_with_timeout(
                    &self.post_argv,
                    &self.channel,
                    "",
                    &id,
                    &text,
                    self.post_timeout_seconds,
                ) {
                    Ok(_) => {
                        self.note_posted_id(&id);
                        self.note_post();
                        AttemptOutcome::Answered(json!({
                            "outcome": "posted", "state": "in-custody",
                            "detail": "posted to the relay channel; receipt follows in its thread",
                        }))
                    }
                    // A post command that never started definitely posted
                    // nothing, so the ID is not poisoned for a retry.
                    Err(reason) if reason.contains("failed to start") => {
                        AttemptOutcome::NotDelivered(reason)
                    }
                    Err(reason) => {
                        self.note_posted_id(&id);
                        AttemptOutcome::Ambiguous(reason)
                    }
                }
            }
            "receipt" => {
                // A channel listing carries no authenticated poster, so a
                // receipt found in it can never settle the sender on its
                // own. Receipts settle through `relay-in` on the sender's
                // bridge, where the poster is authenticated and mapped.
                let _ = payload;
                AttemptOutcome::NotDelivered(
                    "relay receipts arrive through relay-in, not channel listings".to_string(),
                )
            }
            other => AttemptOutcome::NotDelivered(format!(
                "relay route carries accept/receipt only, not {other}"
            )),
        }
    }
}

/// Build the chat relay route a `command`/`relay` definition names.
pub fn relay_route_for(
    def: &crate::model::RouteDef,
    links_dir: &std::path::Path,
) -> ChatRelayRoute {
    let strings = |key: &str| -> Vec<String> {
        def.raw
            .get(key)
            .and_then(Value::as_array)
            .map(|list| {
                list.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default()
    };
    let posted_file = links_dir
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| links_dir.to_path_buf())
        .join(format!("relay-{}-posted.txt", def.name));
    let persisted: std::collections::HashSet<String> = std::fs::read_to_string(&posted_file)
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect();
    let mirror_base = links_dir
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| links_dir.to_path_buf());
    let mirror_persisted: std::collections::HashSet<String> =
        std::fs::read_to_string(mirror_base.join(format!("relay-{}-mirror-posted.txt", def.name)))
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect();
    ChatRelayRoute {
        name: def.name.clone(),
        channel: def
            .raw
            .get("channel")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        post_argv: strings("post_argv"),
        list_argv: strings("list_argv"),
        chunk_posts: def
            .raw
            .get("chunk_posts")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        state_dir: links_dir
            .parent()
            .map(|p| p.to_path_buf())
            .unwrap_or_else(|| links_dir.to_path_buf()),
        max_envelope_bytes: def
            .raw
            .get("max_envelope_bytes")
            .and_then(Value::as_u64)
            .map(|n| n as usize)
            .or(Some(10_000)),
        max_post_bytes: def
            .raw
            .get("max_post_bytes")
            .and_then(Value::as_u64)
            .filter(|n| *n > 0)
            .map(|n| n as usize)
            .unwrap_or(crate::relay::DEFAULT_MAX_POST_BYTES),
        per_hour: def
            .raw
            .get("limits")
            .and_then(|l| l.get("per_hour"))
            .and_then(Value::as_u64)
            .unwrap_or(6),
        rate_file: links_dir
            .parent()
            .map(|p| p.to_path_buf())
            .unwrap_or_else(|| links_dir.to_path_buf())
            .join(format!("relay-{}.log", def.name)),
        posted_file,
        posted: std::sync::Mutex::new(persisted),
        mirror: def
            .raw
            .get("mirror")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        post_timeout_seconds: def
            .raw
            .get("post_timeout_seconds")
            .and_then(Value::as_u64)
            .filter(|seconds| *seconds > 0)
            .unwrap_or(crate::relay::POST_TIMEOUT_SECONDS),
        mirror_per_hour: def
            .raw
            .get("limits")
            .and_then(|l| l.get("mirror_per_hour"))
            .and_then(Value::as_u64)
            .map(|n| n as u32)
            .unwrap_or(60),
        mirror_rate_file: mirror_base.join(format!("relay-{}-mirror.log", def.name)),
        mirror_posted_file: mirror_base.join(format!("relay-{}-mirror-posted.txt", def.name)),
        mirror_posted: std::sync::Mutex::new(mirror_persisted),
    }
}

/// Whether a route definition is a chat relay route.
pub fn is_relay_def(def: &crate::model::RouteDef) -> bool {
    def.driver == "command" && def.raw.get("mode").and_then(Value::as_str) == Some("relay")
}

/// Whether a route definition mirrors direct deliveries (#782): a relay
/// route definition carrying `"mirror": true`. Only relay routes mirror;
/// the flag on any other driver is ignored.
pub fn mirror_enabled(def: &crate::model::RouteDef) -> bool {
    is_relay_def(def) && def.raw.get("mirror").and_then(Value::as_bool) == Some(true)
}

/// Build a route object from its definition.
pub fn route_for(
    def: &crate::model::RouteDef,
    this_host: &str,
    target_host: &str,
    remote_binary: &str,
    links_dir: &std::path::Path,
) -> DataResult<Box<dyn Route>> {
    match def.driver.as_str() {
        "local" => Ok(Box::new(LocalRoute {
            name: def.name.clone(),
            program: std::env::current_exe()?,
            peer: this_host.to_string(),
            target_host: target_host.to_string(),
        })),
        "ssh" => Ok(Box::new(SshRoute::from_def(
            &def.name,
            &def.raw,
            this_host,
            remote_binary,
            links_dir,
        ))),
        // The machine's side of an uplink: home collects, so nothing is sent
        // when `send` or `pump` walks (see `crate::uplink`).
        "uplink" => Ok(Box::new(crate::uplink::WaitingRoute {
            name: def.name.clone(),
            home: target_host.to_string(),
        })),
        "command" => {
            let argv: Vec<String> = def
                .raw
                .get("argv")
                .and_then(Value::as_array)
                .map(|list| {
                    list.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();
            let mut vars = std::collections::BTreeMap::new();
            if let Some(obj) = def.raw.get("vars").and_then(Value::as_object) {
                for (key, value) in obj {
                    if let Some(text) = value.as_str() {
                        vars.insert(key.clone(), text.to_string());
                    }
                }
            }
            let mut pre_exec_failures = Vec::new();
            if let Some(list) = def
                .raw
                .get("outcome")
                .and_then(|o| o.get("pre_exec_failure"))
                .and_then(Value::as_array)
            {
                for item in list {
                    let exit = item.get("exit").and_then(Value::as_i64).unwrap_or(0) as i32;
                    // The design's stderr_regex is matched as a substring here;
                    // routes should declare a literal prefix.
                    let needle = item
                        .get("stderr_regex")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .trim_start_matches('^')
                        .to_string();
                    pre_exec_failures.push((exit, needle));
                }
            }
            if def.raw.get("mode").and_then(Value::as_str) == Some("relay") {
                return Ok(Box::new(relay_route_for(def, links_dir)));
            }
            Ok(Box::new(CommandRoute {
                name: def.name.clone(),
                argv,
                vars,
                remote_binary: remote_binary.to_string(),
                peer: this_host.to_string(),
                pre_exec_failures,
                interactive: def
                    .raw
                    .get("interactive")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
            }))
        }
        other => Err(crate::jsonfile::DataError::new(
            "route",
            format!("route {} has unknown driver {other:?}", def.name),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn frame_round_trips() {
        let mut buf: Vec<u8> = Vec::new();
        write_frame(&mut buf, "ping", &json!({"x": 1})).expect("write");
        let mut reader = BufReader::new(buf.as_slice());
        let (verb, payload) = read_frame(&mut reader).expect("read");
        assert_eq!(verb, "ping");
        assert_eq!(payload["x"], 1);
    }

    #[test]
    fn cut_off_frame_is_no_frame() {
        let data = b"accept\n99\n{\"short\"";
        let mut reader = BufReader::new(data.as_slice());
        assert!(read_frame(&mut reader).is_none());
    }

    #[test]
    fn mirror_flag_only_on_relay_defs() {
        let def = |raw: Value| crate::model::RouteDef {
            name: "relay-coord".to_string(),
            driver: "command".to_string(),
            raw,
            source: PathBuf::from("relay.json"),
        };
        assert!(mirror_enabled(&def(
            json!({"mode": "relay", "mirror": true})
        )));
        assert!(!mirror_enabled(&def(json!({"mode": "relay"}))));
        assert!(!mirror_enabled(&def(
            json!({"mode": "host", "mirror": true})
        )));
        let route = relay_route_for(
            &def(json!({"mode": "relay", "mirror": true, "post_argv": ["x"]})),
            PathBuf::from("/tmp").as_path(),
        );
        assert!(route.is_relay());
        assert!(route.is_mirror());
    }

    #[test]
    fn ssh_argv_without_user_config_is_restricted() {
        let raw = json!({"driver": "ssh", "target": "host-b.example.net", "user": "u"});
        let route = SshRoute::from_def(
            "ssh-b",
            &raw,
            "host-a",
            "~/bin/agent-teams",
            PathBuf::from("/tmp").as_path(),
        );
        let argv = route.ssh_argv();
        assert!(argv.windows(2).any(|w| w == ["-F", "none"]));
        assert!(argv.iter().any(|a| a == "BatchMode=yes"));
        assert!(argv.iter().any(|a| a == "host-b.example.net"));
    }

    #[test]
    fn ssh_user_config_never_overrides_control() {
        // Live-trial regression (2026-10-25): overriding ControlPath with
        // use_user_ssh_config forced a fresh master that BatchMode could
        // not authenticate, while the owner's live master worked.
        let raw = json!({
            "driver": "ssh",
            "target": "host-b.example.net",
            "use_user_ssh_config": true,
            "link": {"mode": "on-demand"}
        });
        let route = SshRoute::from_def(
            "ssh-b",
            &raw,
            "host-a",
            "~/bin/agent-teams",
            PathBuf::from("/tmp").as_path(),
        );
        assert!(route.control_path.is_none());
        let argv = route.ssh_argv();
        assert!(
            !argv.iter().any(|a| a.starts_with("Control")),
            "user-config argv carries a Control override: {argv:?}"
        );
        // The dedicated-key form keeps its own on-demand master.
        let raw = json!({
            "driver": "ssh",
            "target": "host-b.example.net",
            "link": {"mode": "on-demand"}
        });
        let route = SshRoute::from_def(
            "ssh-b",
            &raw,
            "host-a",
            "~/bin/agent-teams",
            PathBuf::from("/tmp").as_path(),
        );
        assert!(route.control_path.is_some());
        let argv = route.ssh_argv();
        assert!(argv.iter().any(|a| a.starts_with("ControlPath=")));
        assert!(argv.iter().any(|a| a == "ControlMaster=auto"));
    }

    #[test]
    fn only_fresh_link_health_skips_a_route() {
        // #3115 mesh-relay-auth: a dead supervisor's last "down" used
        // to skip the route forever. Health is current only while it
        // is fresher than twice the ping interval; a manual down is an
        // operator decision and does not go stale.
        let dir =
            std::env::temp_dir().join(format!("agent-teams-link-health-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("links dir");
        let raw = json!({
            "driver": "ssh",
            "target": "host-b.example.net",
            "link": {"mode": "persistent", "ping_seconds": 30, "down_after_failures": 3}
        });
        let route = SshRoute::from_def("ssh-b", &raw, "host-a", "agent-teams", &dir);
        let now_ms = crate::timeutil::now_unix_ms();
        let at = |offset_ms: i64| crate::timeutil::format_rfc3339_ms(now_ms + offset_ms);
        let write = |state: Value| {
            std::fs::write(dir.join("ssh-b.json"), state.to_string()).expect("link state");
        };
        write(
            json!({"state": "down", "since": at(-30_000), "checked_at": at(-30_000),
                     "consecutive_failures": 3}),
        );
        assert_eq!(route.skip_reason(1).as_deref(), Some("link known down"));
        write(
            json!({"state": "down", "since": at(-61_000), "checked_at": at(-61_000),
                     "consecutive_failures": 3}),
        );
        assert_eq!(route.skip_reason(1), None, "stale down still skipped");
        // A legacy file has no checked_at: its since was rewritten on
        // every ping, so that stamp judges it.
        write(json!({"state": "down", "since": at(-3_600_000), "consecutive_failures": 3}));
        assert_eq!(route.skip_reason(1), None);
        // No usable stamp proves nothing, and neither does a future one.
        write(json!({"state": "down", "consecutive_failures": 3}));
        assert_eq!(route.skip_reason(1), None);
        write(json!({"state": "down", "checked_at": at(3_600_000), "consecutive_failures": 3}));
        assert_eq!(route.skip_reason(1), None);
        // An unusable checked_at doesn't borrow a fresh since: that
        // stamp says when the state began, not when anyone looked.
        for checked in [json!("soon"), json!(0), json!(null)] {
            write(
                json!({"state": "down", "since": at(0), "checked_at": checked,
                         "consecutive_failures": 3}),
            );
            assert_eq!(route.skip_reason(1), None);
        }
        // Manual down stays down, in the new spelling and the legacy
        // one (down with no failures, which only `link down` wrote).
        write(
            json!({"state": "down", "since": at(-86_400_000), "checked_at": at(-86_400_000),
                     "consecutive_failures": 0, "manual": true}),
        );
        assert_eq!(route.skip_reason(1).as_deref(), Some("link known down"));
        write(json!({"state": "down", "since": at(-86_400_000), "consecutive_failures": 0}));
        assert_eq!(route.skip_reason(1).as_deref(), Some("link known down"));
        // The window follows the route's own interval, and its edge
        // belongs to stale: fresher than twice the interval counts,
        // exactly twice does not.
        let down = |age_ms: i64| {
            json!({"state": "down", "checked_at": crate::timeutil::format_rfc3339_ms(1_000_000 - age_ms),
                   "consecutive_failures": 3, "manual": false})
        };
        assert!(link_known_down(&down(59_999), 30, 1_000_000));
        assert!(!link_known_down(&down(60_000), 30, 1_000_000));
        assert!(link_known_down(&down(599_999), 300, 1_000_000));
        // Degraded never skips, however fresh, and an unusable
        // configured interval falls back to the default rather than
        // making every record stale or none.
        assert!(!link_known_down(
            &json!({"state": "degraded", "checked_at": crate::timeutil::format_rfc3339_ms(1_000_000),
                    "consecutive_failures": 1}),
            30,
            1_000_000
        ));
        for ping in [json!(0), json!("30"), json!(99_999)] {
            let raw = json!({"driver": "ssh", "target": "x",
                             "link": {"mode": "persistent", "ping_seconds": ping,
                                      "down_after_failures": 0}});
            let route = SshRoute::from_def("ssh-b", &raw, "host-a", "agent-teams", &dir);
            assert_eq!(route.link_ping_seconds, DEFAULT_LINK_PING_SECONDS);
            assert_eq!(
                route.link_down_after_failures,
                DEFAULT_LINK_DOWN_AFTER_FAILURES
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
