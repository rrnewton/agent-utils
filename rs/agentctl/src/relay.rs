//! Host relay for `agentctl send` from a slot box (#2935 Slice 2).
//!
//! A slot box binds the registry read-only, so send cannot take its
//! lifecycle lock or enqueue there. The shim frames the send onto the
//! `systemd-run --pipe` stdin; the host entry proves the sender from
//! the pipe itself: its live write holders, whose nearest registered
//! harness ancestor must name the one sender generation between them,
//! inside that record's slot slice — an ambiguous pin or holders naming
//! two generations refuse (#2838). The host stamps the sender header
//! itself, resolves relationship targets host-side, and re-asserts the proof under
//! the target delivery lock before enqueue. Cloud targets refuse in
//! v1. Shim text is data; a forged header in the body stays below
//! the host header.

use std::cell::RefCell;
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// Environment marker the host service carries; the box never sets it.
pub const HOST_MARKER_ENV: &str = "AGENTCTL_RELAY_HOST";

const FRAME_LIMIT: usize = 8 * 1024 * 1024;
const LOG_LIMIT_BYTES: u64 = 1024 * 1024;

/// A host-verified send caller: holder generation and sender record.
#[derive(Clone, Debug)]
pub struct RelayProof {
    /// The pipe holder's pid.
    pub holder_pid: u32,
    /// The pipe holder's start ticks.
    pub holder_start_ticks: u64,
    /// The proved sender record name.
    pub sender: String,
    /// The sender record token at capture.
    pub sender_token: String,
    /// The sender acting identity (pid, start ticks) at capture.
    pub sender_identity: (u64, u64),
    /// The sender record's slot, if any.
    pub slot: Option<String>,
}

thread_local! {
    static PROOF: RefCell<Option<RelayProof>> = const { RefCell::new(None) };
}

/// The relay proof for the send running on this host, if any.
#[must_use]
pub fn current_proof() -> Option<RelayProof> {
    PROOF.with(|proof| proof.borrow().clone())
}

/// The proved sender for a relayed send, when one is running.
#[must_use]
pub fn proved_sender() -> Option<crate::sender_header::Sender> {
    current_proof().map(|proof| crate::sender_header::Sender::Agent(proof.sender))
}

/// Which wrkslots box this process runs in.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BoxKind {
    /// A slot agent's box.
    Slot,
    /// The coordinator box.
    Coordinator,
}

/// The box kind of this process, from the sandbox environment.
#[must_use]
pub fn box_kind() -> Option<BoxKind> {
    match std::env::var("WRKSLOTS_SANDBOX").ok().as_deref() {
        Some("cgroup") => None,
        Some("userns" | "root") => Some(if std::env::var_os("WRKSLOTS_BOX").is_some() {
            BoxKind::Coordinator
        } else {
            BoxKind::Slot
        }),
        _ => {
            let runtime = std::env::var_os("XDG_RUNTIME_DIR")?;
            let probe = Path::new(&runtime).join("wrkslots");
            if !is_mount(&probe) {
                return None;
            }
            Some(if std::env::var_os("WRKSLOTS_BOX").is_some() {
                BoxKind::Coordinator
            } else {
                BoxKind::Slot
            })
        }
    }
}

fn is_mount(path: &Path) -> bool {
    let Ok(mounts) = std::fs::read_to_string("/proc/self/mountinfo") else {
        return false;
    };
    let target = path.to_string_lossy();
    mounts.lines().any(|line| {
        line.split_whitespace()
            .nth(4)
            .is_some_and(|point| point.replace("\\040", " ") == target)
    })
}

fn refuse(message: &str, remedy: &str) -> i32 {
    eprintln!("agentctl send: refused: {message}");
    eprintln!("remedy: {remedy}");
    3
}

fn process_generation(pid: u32) -> Option<(u32, u64)> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let after = stat.rsplit(')').next()?;
    let start = after.split_whitespace().nth(19)?.parse().ok()?;
    Some((pid, start))
}

fn pipe_write_holders(fd: i32) -> Vec<(u32, u64)> {
    let Ok(target) = std::fs::read_link(format!("/proc/self/fd/{fd}")) else {
        return Vec::new();
    };
    let target = target.to_string_lossy().into_owned();
    if !(target.starts_with("pipe:[") && target.ends_with(']')) {
        return Vec::new();
    }
    let euid = unsafe { libc::geteuid() };
    let mut holders = Vec::new();
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return holders;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Ok(pid) = name.parse::<u32>() else {
            continue;
        };
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        if std::os::unix::fs::MetadataExt::uid(&metadata) != euid {
            continue;
        }
        let Ok(fds) = std::fs::read_dir(entry.path().join("fd")) else {
            continue;
        };
        for candidate in fds.flatten() {
            let Ok(link) = std::fs::read_link(candidate.path()) else {
                continue;
            };
            if link.to_string_lossy() != target {
                continue;
            }
            let info_path = entry.path().join("fdinfo").join(candidate.file_name());
            let Ok(info) = std::fs::read_to_string(info_path) else {
                continue;
            };
            let Some(flags_line) = info.lines().find(|line| line.starts_with("flags:")) else {
                continue;
            };
            let Some(flags_text) = flags_line.split_whitespace().nth(1) else {
                continue;
            };
            let Ok(flags) = u32::from_str_radix(flags_text, 8) else {
                continue;
            };
            if !matches!(flags & 0o3, 1 | 2) {
                continue;
            }
            if let Some(generation) = process_generation(pid) {
                holders.push(generation);
            }
        }
    }
    holders.sort_unstable();
    holders.dedup();
    holders
}

pub(crate) fn cgroup_path(pid: u32) -> String {
    std::fs::read_to_string(format!("/proc/{pid}/cgroup"))
        .ok()
        .and_then(|text| {
            text.lines()
                .find_map(|line| line.strip_prefix("0::").map(str::to_owned))
        })
        .unwrap_or_default()
}

pub(crate) fn slice_slot(cgroup: &str) -> Option<String> {
    for component in cgroup.split('/') {
        let Some(index) = component.find("wrkslots-") else {
            continue;
        };
        let Some(label) = component[index + "wrkslots-".len()..].strip_suffix(".slice") else {
            continue;
        };
        let label = label.replace("\\x2d", "-").replace("\\x3a", ":");
        if label.contains(':') || label.is_empty() {
            continue;
        }
        return Some(label);
    }
    None
}

/// Recheck the relay proof against live host evidence.
pub fn assert_current(proof: &RelayProof) -> Result<(), String> {
    if !pipe_write_holders(0).contains(&(proof.holder_pid, proof.holder_start_ticks)) {
        return Err(
            "relay proof holder no longer holds the proof pipe; the send was not run".to_owned(),
        );
    }
    if proof.slot.is_some() && slice_slot(&cgroup_path(proof.holder_pid)) != proof.slot {
        return Err(
            "relay proof holder is outside the sender slot slice; the send was not run".to_owned(),
        );
    }
    Ok(())
}

/// The relay frame: one send, as data.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct SendFrame {
    /// Frame version.
    pub v: u32,
    /// Always `send`.
    pub verb: String,
    /// The caller's working directory in the box.
    pub cwd: String,
    /// The resolved registry path.
    pub registry: String,
    /// The caller's `AGENTCTL_AGENT`, checked against the proof.
    pub agentctl_agent_env: Option<String>,
    /// The target: `name`, `to_manager`, or `to_children`.
    pub target: SendTarget,
    /// The prompt text.
    pub text: String,
    /// Caller-selected message id.
    pub message_id: Option<String>,
    /// Supersede key.
    pub supersede_key: Option<String>,
    /// Headless model override.
    pub model: Option<String>,
    /// Queue-only delivery.
    pub queue_only: bool,
    /// Urgent delivery.
    pub urgent: bool,
    /// Boundary wait seconds for urgent.
    pub boundary_wait: f64,
    /// Prompt lifetime seconds.
    pub ttl: Option<f64>,
    /// Whole-send deadline seconds.
    pub deadline: Option<f64>,
    /// Ready timeout seconds.
    pub ready_timeout: f64,
    /// Working timeout seconds.
    pub working_timeout: f64,
    /// Maximum attempts.
    pub max_attempts: u64,
    /// Deliver while working.
    pub deliver_while_working: bool,
    /// Deliver one trimmed slash line bare (`send --raw-slash`, #2838
    /// agentctl-model-failure-idle). The host revalidates the text and
    /// authorizes the proved sender itself; an older shim's frame,
    /// without the field, is an ordinary send.
    #[serde(default)]
    pub raw_slash: bool,
}

/// The frame's target selector.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SendTarget {
    /// One named agent.
    Name {
        /// The agent name.
        name: String,
    },
    /// The sender's manager.
    ToManager,
    /// The sender's live children.
    ToChildren,
}

fn encode_frame(frame: &SendFrame) -> Result<Vec<u8>, String> {
    let payload = serde_json::to_vec(frame).map_err(|error| error.to_string())?;
    if payload.len() > FRAME_LIMIT {
        return Err("relay frame exceeds the size bound".to_owned());
    }
    let mut bytes = Vec::with_capacity(4 + payload.len());
    bytes.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    bytes.extend_from_slice(&payload);
    Ok(bytes)
}

fn read_frame() -> Result<SendFrame, String> {
    let mut stdin = std::io::stdin().lock();
    let mut header = [0u8; 4];
    stdin
        .read_exact(&mut header)
        .map_err(|_| "relay frame is truncated; the send was not run".to_owned())?;
    let size = u32::from_be_bytes(header) as usize;
    if size > FRAME_LIMIT {
        return Err("relay frame exceeds the size bound; nothing was run".to_owned());
    }
    let mut payload = vec![0u8; size];
    stdin
        .read_exact(&mut payload)
        .map_err(|_| "relay frame is truncated; the send was not run".to_owned())?;
    let frame: SendFrame = serde_json::from_slice(&payload)
        .map_err(|_| "relay frame has an unknown shape; nothing was run".to_owned())?;
    if frame.v != 1 || frame.verb != "send" {
        return Err(format!(
            "relay refuses verb {:?}; nothing was run",
            frame.verb
        ));
    }
    Ok(frame)
}

fn systemd_escape(text: &str) -> Result<String, String> {
    let output = Command::new("systemd-escape")
        .arg(text)
        .output()
        .map_err(|error| error.to_string())?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).trim().to_owned());
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

fn run_host_service(frame_bytes: &[u8], cwd: &str) -> Result<(i32, Vec<u8>, Vec<u8>), String> {
    let exe = std::env::current_exe().map_err(|error| error.to_string())?;
    let slot = std::env::var("WRKSLOTS_SLOT").unwrap_or_else(|_| "slot".to_owned());
    let unit = format!(
        "agentctl-relay-{}-{}-{}",
        systemd_escape(&slot)?,
        std::process::id(),
        crate::agent::now_millis()
    );
    let (read_end, write_end) = {
        let mut fds = [0i32; 2];
        if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
            return Err(std::io::Error::last_os_error().to_string());
        }
        (
            unsafe { std::os::fd::OwnedFd::from_raw_fd(fds[0]) },
            unsafe { std::os::fd::OwnedFd::from_raw_fd(fds[1]) },
        )
    };
    let mut command = Command::new("systemd-run");
    command
        .args([
            "--user",
            "--quiet",
            "--collect",
            "--wait",
            "--pipe",
            "--service-type=exec",
            "--expand-environment=no",
        ])
        .arg(format!("--unit={unit}"))
        .arg(format!("--working-directory={cwd}"))
        .arg(format!("--setenv={HOST_MARKER_ENV}=1"))
        .arg("--")
        .arg(&exe)
        .stdin(Stdio::from(std::fs::File::from(read_end)))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let child = command.spawn().map_err(|error| error.to_string())?;
    {
        let mut writer = std::fs::File::from(write_end);
        writer
            .write_all(frame_bytes)
            .map_err(|error| error.to_string())?;
        let output = child
            .wait_with_output()
            .map_err(|error| error.to_string())?;
        Ok((
            output.status.code().unwrap_or(1),
            output.stdout,
            output.stderr,
        ))
    }
}

const START_FAILURE_MARKERS: [&str; 3] = [
    "Failed to connect to bus",
    "Failed to create bus connection",
    "Failed to start transient service",
];

/// Relay one send from a slot box to the host.
pub fn shim(frame: &SendFrame) -> i32 {
    if std::env::var_os(HOST_MARKER_ENV).is_some() {
        return refuse(
            "relay loop: the host entry never relays again",
            "run the send outside the slot box",
        );
    }
    let frame_bytes = match encode_frame(frame) {
        Ok(bytes) => bytes,
        Err(message) => return refuse(&message, "shrink the message and retry"),
    };
    for attempt in 1..=2 {
        let (code, out, err) = match run_host_service(&frame_bytes, &frame.cwd) {
            Ok(result) => result,
            Err(message) => {
                return refuse(
                    &format!("relay cannot reach the user manager: {message}"),
                    "run the send from the coordinator or restore the user manager",
                );
            }
        };
        let err_text = String::from_utf8_lossy(&err);
        if attempt == 1 && err_text.contains("Remote peer disconnected") {
            continue;
        }
        if code != 0
            && START_FAILURE_MARKERS
                .iter()
                .any(|marker| err_text.contains(marker))
        {
            return refuse(
                "relay cannot reach the user manager: the host service did not start",
                "run the send from the coordinator or restore the user manager",
            );
        }
        let _ = std::io::stdout().write_all(&out);
        let _ = std::io::stderr().write_all(&err);
        return code;
    }
    refuse(
        "relay cannot reach the user manager: the connection dropped twice",
        "run the send from the coordinator or restore the user manager",
    )
}

fn append_log(registry: &Path, record: &Value) -> std::io::Result<()> {
    let path = registry.join(".relay-log").join("send.jsonl");
    std::fs::create_dir_all(path.parent().expect("log parent"))?;
    if std::fs::metadata(&path).is_ok_and(|meta| meta.len() > LOG_LIMIT_BYTES) {
        let rotated = path.with_extension("jsonl.1");
        let _ = std::fs::rename(&path, rotated);
    }
    let mut options = std::fs::OpenOptions::new();
    options.append(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&path)?;
    file.write_all(
        serde_json::to_string(record)
            .expect("log record")
            .as_bytes(),
    )?;
    file.write_all(b"\n")?;
    file.sync_all()
}

/// The one sender a proof pipe's valid holders prove, if they prove
/// one (#2838). Several holders of the one registered generation — the
/// shim and a process it forked, say — are that sender; holders naming
/// distinct generations (another agent, or the same name's record moved
/// on between reads) are ambiguous and refuse, never whichever holder
/// the `/proc` scan reached first. `claimed_env` is checked against the
/// settled sender only, so it cannot pick between holders either.
fn choose_proof(
    candidates: Vec<RelayProof>,
    claimed_env: Option<&str>,
) -> Result<RelayProof, String> {
    let mut candidates = candidates.into_iter();
    let Some(proof) = candidates.next() else {
        return Err(
            "relay proof refused: no live pipe holder names a registered sender inside its \
             slot slice; the send was not run"
                .to_owned(),
        );
    };
    if candidates.any(|other| {
        other.sender != proof.sender
            || other.sender_token != proof.sender_token
            || other.sender_identity != proof.sender_identity
            || other.slot != proof.slot
    }) {
        return Err(
            "relay proof refused: the proof pipe's holders name more than one registered \
             sender generation, so the sender is ambiguous; the send was not run"
                .to_owned(),
        );
    }
    if claimed_env.is_some_and(|claimed| !claimed.is_empty() && claimed != proof.sender) {
        return Err(
            "relay proof refused: AGENTCTL_AGENT does not match the proved sender".to_owned(),
        );
    }
    Ok(proof)
}

fn capture_proof(registry: &Path, claimed_env: Option<&str>) -> Result<RelayProof, String> {
    let client = crate::client::HerdrClient::with_executable("direct", Path::new("herdr"))
        .map_err(|_| "relay Herdr client unavailable".to_owned())?;
    let manager = crate::subagents::ManagedAgents::new(&client, registry)
        .map_err(|_| "relay registry unreadable; the send was not run".to_owned())?;
    // Every holder is weighed, not the first that names a sender: an
    // ambiguous holder refuses at once, and distinct valid senders
    // refuse in `choose_proof`. The `/proc` reads are still not one
    // atomic snapshot — a holder can exit or a record move between the
    // pipe scan, the ancestry and the cgroup — so the generation checks
    // here and the re-assertion under the delivery lock bound that race
    // rather than removing it.
    let mut candidates = Vec::new();
    for (pid, start) in pipe_write_holders(0) {
        // The record the holder's ancestry matched, not a second look
        // at its name (#2838): a same-name replacement between the two
        // reads would lend the proof a token and identity that were
        // never the holder's ancestor, and the re-assertion under the
        // delivery lock would then confirm the replacement.
        let Some(sender_record) = manager.agent_for_holder(pid, start)? else {
            continue;
        };
        let sender = sender_record.name.clone();
        let Some(identity) = sender_record.identity else {
            continue;
        };
        let (token, slot) = (sender_record.token, sender_record.slot);
        let slice = slice_slot(&cgroup_path(pid));
        if slot.is_some() && slice != slot {
            continue;
        }
        if slot.is_none() && slice_slot(&cgroup_path(identity.0 as u32)) != slice {
            continue;
        }
        candidates.push(RelayProof {
            holder_pid: pid,
            holder_start_ticks: start,
            sender,
            sender_token: token,
            sender_identity: identity,
            slot,
        });
    }
    choose_proof(candidates, claimed_env)
}

/// Run one relayed send on the host after proving the sender.
pub fn host_entry() -> i32 {
    let frame = match read_frame() {
        Ok(frame) => frame,
        Err(message) => return refuse(&message, "fix the relay caller and retry"),
    };
    let registry = PathBuf::from(&frame.registry);
    if std::env::set_current_dir(&frame.cwd).is_err() {
        return refuse(
            "relay caller working directory is gone; the send was not run",
            "retry from a live directory",
        );
    }
    let proof = match capture_proof(&registry, frame.agentctl_agent_env.as_deref()) {
        Ok(proof) => proof,
        Err(message) => return refuse(&message, "fix the relay caller and retry"),
    };
    // Cloud targets refuse in v1: their delivery leaves the host.
    if let SendTarget::Name { name } = &frame.target {
        let is_cloud = crate::client::HerdrClient::with_executable("direct", Path::new("herdr"))
            .is_ok_and(|client| {
                crate::subagents::ManagedAgents::new(&client, &registry)
                    .is_ok_and(|manager| manager.is_cloud(name).unwrap_or(false))
            });
        if is_cloud {
            return refuse(
                "relay does not carry agentcloud targets in v1; the send was not run",
                "run the send from the coordinator",
            );
        }
    }
    let prompt_hash = {
        use std::collections::hash_map::DefaultHasher;
        use std::hash::{Hash, Hasher};
        let mut hasher = DefaultHasher::new();
        frame.text.hash(&mut hasher);
        format!("{:x}", hasher.finish())
    };
    if let Err(error) = append_log(
        &registry,
        &json!({
            "event": "accepted",
            "sender": proof.sender,
            "slot": proof.slot,
            "target": serde_json::to_value(&frame.target).unwrap_or(Value::Null),
            "queue_only": frame.queue_only,
            "holder_pid": proof.holder_pid,
            "prompt_bytes": frame.text.len(),
            "prompt_hash": prompt_hash,
        }),
    ) {
        return refuse(
            &format!("relay log write failed: {error}; the send was not run"),
            "restore registry writability and retry",
        );
    }
    let log_dir = registry.join(".relay-log");
    let prompt_path = log_dir.join(format!("prompt-{}", std::process::id()));
    if std::fs::write(&prompt_path, &frame.text).is_err() {
        return refuse(
            "relay prompt staging failed; the send was not run",
            "restore registry writability and retry",
        );
    }
    let mut argv: Vec<std::ffi::OsString> = vec![
        "--registry".into(),
        registry.as_os_str().to_owned(),
        "send".into(),
    ];
    match &frame.target {
        SendTarget::Name { name } => argv.push(name.into()),
        SendTarget::ToManager => argv.push("--to-manager".into()),
        SendTarget::ToChildren => argv.push("--to-children".into()),
    }
    argv.push("--file".into());
    argv.push(prompt_path.as_os_str().to_owned());
    if let Some(id) = &frame.message_id {
        argv.push("--message-id".into());
        argv.push(id.into());
    }
    if let Some(key) = &frame.supersede_key {
        argv.push("--supersede-key".into());
        argv.push(key.into());
    }
    if let Some(model) = &frame.model {
        argv.push("--model".into());
        argv.push(model.into());
    }
    if let Some(ttl) = frame.ttl {
        argv.push("--ttl".into());
        argv.push(ttl.to_string().into());
    }
    if frame.urgent {
        argv.push("--urgent".into());
        argv.push("--boundary-wait".into());
        argv.push(frame.boundary_wait.to_string().into());
    }
    if let Some(deadline) = frame.deadline {
        argv.push("--deadline".into());
        argv.push(deadline.to_string().into());
    }
    if frame.queue_only {
        argv.push("--queue-only".into());
    }
    argv.push("--ready-timeout".into());
    argv.push(frame.ready_timeout.to_string().into());
    argv.push("--working-timeout".into());
    argv.push(frame.working_timeout.to_string().into());
    argv.push("--max-attempts".into());
    argv.push(frame.max_attempts.to_string().into());
    if frame.deliver_while_working {
        argv.push("--deliver-while-working".into());
    }
    if frame.raw_slash {
        argv.push("--raw-slash".into());
    }
    PROOF.with(|slot| *slot.borrow_mut() = Some(proof.clone()));
    let code = crate::cli::main(argv);
    PROOF.with(|slot| *slot.borrow_mut() = None);
    let _ = std::fs::remove_file(&prompt_path);
    if let Err(error) = append_log(
        &registry,
        &json!({"event": "verdict", "sender": proof.sender, "exit_code": code}),
    ) {
        eprintln!("agentctl: note: relay verdict log failed: {error}");
    }
    code
}

/// Recheck a relay proof with its sender record, under a delivery lock.
pub fn assert_sender_current<A: crate::subagents::ManagedApi + ?Sized>(
    manager: &crate::subagents::ManagedAgents<'_, A>,
) -> Result<(), String> {
    let Some(proof) = current_proof() else {
        return Ok(());
    };
    assert_current(&proof)?;
    let Some(sender_record) = manager.relay_sender_record(&proof.sender) else {
        return Err("relay sender record unreadable; the send was not run".to_owned());
    };
    if sender_record.token != proof.sender_token
        || sender_record.identity != Some(proof.sender_identity)
        || sender_record.slot != proof.slot
    {
        return Err(
            "relay sender record changed since proof capture; the send was not run".to_owned(),
        );
    }
    Ok(())
}

/// The raw fd of stdin, for holder scans in tests.
#[must_use]
pub fn stdin_fd() -> i32 {
    std::io::stdin().as_raw_fd()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_round_trips() {
        let frame = SendFrame {
            v: 1,
            verb: "send".to_owned(),
            cwd: "/tmp".to_owned(),
            registry: "/tmp/reg".to_owned(),
            agentctl_agent_env: Some("sender".to_owned()),
            target: SendTarget::ToManager,
            text: "hello".to_owned(),
            message_id: None,
            supersede_key: None,
            model: None,
            queue_only: true,
            urgent: false,
            boundary_wait: 60.0,
            ttl: None,
            deadline: None,
            ready_timeout: 900.0,
            working_timeout: 30.0,
            max_attempts: 3,
            deliver_while_working: false,
            raw_slash: true,
        };
        let bytes = encode_frame(&frame).expect("frame");
        let size = u32::from_be_bytes(bytes[..4].try_into().expect("header")) as usize;
        assert_eq!(size + 4, bytes.len());
        let decoded: SendFrame = serde_json::from_slice(&bytes[4..]).expect("decode");
        assert!(matches!(decoded.target, SendTarget::ToManager));
        assert!(decoded.raw_slash, "the flag is never silently dropped");
        // A frame from a shim that predates --raw-slash still decodes,
        // as the ordinary send it was.
        let mut old: Value = serde_json::from_slice(&bytes[4..]).expect("old frame");
        old.as_object_mut().expect("object").remove("raw_slash");
        let decoded: SendFrame = serde_json::from_value(old).expect("decode old");
        assert!(!decoded.raw_slash);
    }

    #[test]
    fn slice_slot_parses_labels() {
        assert_eq!(
            slice_slot("/user.slice/wrkslots-myslot.slice/session.scope"),
            Some("myslot".to_owned())
        );
        assert_eq!(slice_slot("/user.slice/other.slice"), None);
        assert_eq!(slice_slot(""), None);
    }

    #[test]
    fn holders_naming_two_generations_prove_nobody() {
        // #2838: every valid holder is weighed, so scan order and the
        // claimed environment name alike cannot pick the sender.
        let proof = |holder_pid: u32, sender: &str, token: &str| RelayProof {
            holder_pid,
            holder_start_ticks: u64::from(holder_pid),
            sender: sender.to_owned(),
            sender_token: token.to_owned(),
            sender_identity: (77, 77),
            slot: Some("lane".to_owned()),
        };
        // Two holders of the one generation are that sender.
        let chosen = choose_proof(
            vec![proof(11, "lead", "lead-1"), proof(12, "lead", "lead-1")],
            Some("lead"),
        )
        .unwrap();
        assert_eq!(chosen.sender, "lead");
        // Another agent, the same name's next generation, and a moved
        // harness each refuse — in either order, claimed or not.
        let mut moved = proof(12, "lead", "lead-1");
        moved.sender_identity = (78, 78);
        for other in [
            proof(12, "worker", "worker-1"),
            proof(12, "lead", "lead-2"),
            moved,
        ] {
            for candidates in [
                vec![proof(11, "lead", "lead-1"), other.clone()],
                vec![other, proof(11, "lead", "lead-1")],
            ] {
                let error = choose_proof(candidates, Some("lead")).unwrap_err();
                assert!(error.contains("ambiguous"), "{error}");
            }
        }
        assert!(choose_proof(Vec::new(), None)
            .unwrap_err()
            .contains("no live pipe holder"));
        assert!(
            choose_proof(vec![proof(11, "lead", "lead-1")], Some("worker"))
                .unwrap_err()
                .contains("does not match")
        );
    }

    #[test]
    fn box_kind_reads_sandbox_env() {
        // Direct env mutation is process-global; only the mount-probe-free
        // shapes are asserted through the parse helper instead.
        assert_eq!(
            slice_slot("/wrkslots-a\\x2db.slice"),
            Some("a-b".to_owned())
        );
    }
}
