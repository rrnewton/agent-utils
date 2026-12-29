//! Host relay for slot-box protocol verbs (#2935), mirroring
//! `py/wrkslots/relay.py`.
//!
//! A slot box binds the control directory read-only, so the owner
//! verbs cannot write there directly. The shim frames the request
//! onto the `systemd-run --pipe` stdin; the host entry proves the
//! caller from the pipe itself: a live write holder descended from
//! the slot's recorded owner inside the slot's own cgroup slice,
//! rechecked under the control locks by the ordinary owner checks.
//! The allowlist is the security boundary. No persisted format
//! changes: host writers produce the same events and shards.
//!
//! `finish` (#3493) is the one relayed verb that judges a checkout: the
//! host runs the ordinary finish, whose clean-tree, commit-accounting,
//! remote-identity and path checks read the slot's own checkout from the
//! host side. Those reads trust the checkout's repository-local Git
//! configuration exactly as a coordinator's removal of the same slot does;
//! the box is an accident boundary, not containment.

use std::cell::RefCell;
use std::io::{Read, Write};
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::status_state::{read_process_identity, Identity};

type Result<T> = std::result::Result<T, String>;

pub(crate) const RELAY_VERBS: [&str; 6] = [
    "adopt",
    "heartbeat",
    "write-handoff",
    "finish",
    "release",
    "transfer-owner",
];
/// Flags that make a relayed frame a coordinator claim rather than the
/// slot owner's own request (#3493). transfer-owner has always refused
/// them on the host; finish has no such flags of its own, so a frame
/// carrying one is refused by name instead of reaching the parser.
const COORDINATOR_CLAIM_FLAGS: [&str; 3] =
    ["--reopen", "--coordinator-pid", "--coordinator-authorized"];
const COORDINATOR_CLAIM_VERBS: [&str; 2] = ["transfer-owner", "finish"];
const FRAME_LIMIT: usize = 2 * 1024 * 1024;
const LOG_LIMIT_BYTES: u64 = 1024 * 1024;
const START_FAILURE_MARKERS: [&str; 3] = [
    "Failed to connect to bus",
    "Failed to create bus connection",
    "Failed to start transient service",
];

#[derive(Clone)]
pub(crate) struct RelayProof {
    pub(crate) holder: Identity,
    pub(crate) owner: Identity,
    pub(crate) slot: String,
    pub(crate) slot_type: String,
    pub(crate) proof_fd: i32,
}

#[derive(Clone)]
pub(crate) struct RelayHandoff {
    pub(crate) source_path: String,
    pub(crate) device: u64,
    pub(crate) inode: u64,
    pub(crate) size: u64,
    pub(crate) sha256: String,
    pub(crate) contents: Vec<u8>,
}

thread_local! {
    static RELAY_PROOF: RefCell<Option<RelayProof>> = const { RefCell::new(None) };
    static RELAY_HANDOFF: RefCell<Option<RelayHandoff>> = const { RefCell::new(None) };
}

pub(crate) fn current_proof() -> Option<RelayProof> {
    RELAY_PROOF.with(|proof| proof.borrow().clone())
}

pub(crate) fn current_handoff() -> Option<RelayHandoff> {
    RELAY_HANDOFF.with(|handoff| handoff.borrow().clone())
}

fn parent_pid(pid: i64) -> Option<i64> {
    let raw = std::fs::read(format!("/proc/{pid}/stat")).ok()?;
    let text = String::from_utf8_lossy(&raw);
    let closing = text.rfind(") ")?;
    let fields: Vec<&str> = text[closing + 2..].split_whitespace().collect();
    fields.get(1).and_then(|value| value.parse().ok())
}

pub(crate) fn descends_from(process: &Identity, ancestor: &Identity) -> bool {
    let mut current = Some(process.pid);
    let mut seen: Vec<i64> = Vec::new();
    for _ in 0..256 {
        let Some(pid) = current else { return false };
        if seen.contains(&pid) {
            return false;
        }
        seen.push(pid);
        if let Ok(candidate) = read_process_identity(pid) {
            if candidate == *ancestor {
                return true;
            }
            if pid == process.pid && candidate != *process {
                return false;
            }
        }
        current = parent_pid(pid);
    }
    false
}

pub(crate) fn pipe_write_holders(fd: i32) -> Result<Vec<Identity>> {
    let target = std::fs::read_link(format!("/proc/self/fd/{fd}"))
        .map_err(|error| format!("cannot inspect relay proof FD {fd}: {error}"))?;
    let target_text = target.to_string_lossy();
    let well_formed = target_text.starts_with("pipe:[")
        && target_text.ends_with(']')
        && target_text[6..target_text.len() - 1]
            .chars()
            .all(|ch| ch.is_ascii_digit());
    let metadata = std::fs::metadata(format!("/proc/self/fd/{fd}"))
        .map_err(|error| format!("cannot inspect relay proof FD {fd}: {error}"))?;
    if !well_formed || !metadata.file_type().is_fifo() {
        return Err("relay proof is not an anonymous pipe".to_string());
    }
    let euid = rustix::process::getuid().as_raw();
    let mut holders: Vec<Identity> = Vec::new();
    let entries = std::fs::read_dir("/proc")
        .map_err(|error| format!("cannot enumerate host processes for relay proof: {error}"))?;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Ok(pid) = name.parse::<i64>() else {
            continue;
        };
        let Ok(meta) = entry.metadata() else { continue };
        if meta.uid() != euid {
            continue;
        }
        let Ok(fds) = std::fs::read_dir(entry.path().join("fd")) else {
            continue;
        };
        for candidate in fds.flatten() {
            if std::fs::read_link(candidate.path()).ok().as_deref() != Some(target.as_path()) {
                continue;
            }
            let fd_name = candidate.file_name().to_string_lossy().into_owned();
            let Ok(info) = std::fs::read_to_string(entry.path().join("fdinfo").join(&fd_name))
            else {
                continue;
            };
            let Some(flags_line) = info.lines().find(|line| line.starts_with("flags:")) else {
                continue;
            };
            let Some(flags_text) = flags_line.split_whitespace().nth(1) else {
                continue;
            };
            let Ok(flags) = i64::from_str_radix(flags_text, 8) else {
                continue;
            };
            if flags & 0o3 != 1 && flags & 0o3 != 2 {
                continue;
            }
            if let Ok(identity) = read_process_identity(pid) {
                if !holders.iter().any(|held| held.pid == pid) {
                    holders.push(identity);
                }
            }
        }
    }
    holders.sort_by_key(|identity| identity.pid);
    Ok(holders)
}

pub(crate) fn cgroup_in_slot_box(cgroup_path: &str, slot_type: &str, slot: &str) -> bool {
    let label = if slot_type == "agent" {
        slot.to_string()
    } else {
        format!("{slot_type}:{slot}")
    };
    let own = format!(
        "wrkslots-{}.slice",
        crate::sandbox_state::systemd_escape(&label)
    );
    cgroup_path
        .split('/')
        .any(|component| component == own || component.ends_with(&format!("-{own}")))
}

pub(crate) fn assert_holder_current(proof: &RelayProof) -> Result<()> {
    let holders = pipe_write_holders(proof.proof_fd)?;
    if !holders.contains(&proof.holder) {
        return Err(
            "relay proof holder no longer holds the proof pipe; the relayed command was not run"
                .to_string(),
        );
    }
    if !descends_from(&proof.holder, &proof.owner) {
        return Err(format!(
            "relay holder PID {} is not in the invoking process ancestry",
            proof.holder.pid
        ));
    }
    if !cgroup_in_slot_box(&proof.holder.cgroup_path, &proof.slot_type, &proof.slot) {
        return Err(
            "relay proof holder is outside the slot slice; the relayed command was not run"
                .to_string(),
        );
    }
    Ok(())
}

fn encode_frame(frame: &Value) -> Result<Vec<u8>> {
    let payload = serde_json::to_vec(frame).map_err(|error| error.to_string())?;
    if payload.len() > FRAME_LIMIT {
        return Err("relay frame exceeds the size bound".to_string());
    }
    let mut framed = (payload.len() as u32).to_be_bytes().to_vec();
    framed.extend(payload);
    Ok(framed)
}

fn read_frame() -> Result<Value> {
    let mut stdin = std::io::stdin().lock();
    let mut header = [0u8; 4];
    stdin
        .read_exact(&mut header)
        .map_err(|_| "relay frame is truncated; the relayed command was not run".to_string())?;
    let size = u32::from_be_bytes(header) as usize;
    if size > FRAME_LIMIT {
        return Err("relay frame exceeds the size bound; nothing was run".to_string());
    }
    let mut payload = vec![0u8; size];
    stdin
        .read_exact(&mut payload)
        .map_err(|_| "relay frame is truncated; the relayed command was not run".to_string())?;
    let frame: Value = serde_json::from_slice(&payload)
        .map_err(|error| format!("relay frame is not valid JSON: {error}"))?;
    if frame.get("v").and_then(Value::as_i64) != Some(1) {
        return Err("relay frame has an unknown shape; nothing was run".to_string());
    }
    Ok(frame)
}

/// Whether any word is a coordinator-claim flag, spelled any way the
/// parser accepts: exact, `--flag=value`, or a unique prefix. Words after
/// `--` are operands, not flags.
pub(crate) fn carries_coordinator_claim(raw_arguments: &[String]) -> bool {
    for item in raw_arguments {
        if item == "--" {
            break;
        }
        if !item.starts_with("--") {
            continue;
        }
        let spelled = item.split('=').next().unwrap_or_default();
        if spelled.chars().count() > 2
            && COORDINATOR_CLAIM_FLAGS
                .iter()
                .any(|flag| flag.starts_with(spelled))
        {
            return true;
        }
    }
    false
}

fn which(name: &str) -> Option<PathBuf> {
    std::env::var_os("PATH").and_then(|paths| {
        std::env::split_paths(&paths)
            .map(|dir| dir.join(name))
            .find(|candidate| candidate.is_file())
    })
}

fn refuse(message: &str, remedy: &str) -> u8 {
    eprintln!("REFUSED: {message}");
    eprintln!("REMEDY: {remedy}");
    3
}

fn handoff_frame(from_file: &Path) -> Result<Value> {
    let requested = if from_file.is_absolute() {
        from_file.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|error| error.to_string())?
            .join(from_file)
    };
    let (contents, identity) =
        crate::handoff_state::read_regular_file_identity(&requested, "handoff input", 1024 * 1024)?;
    if std::str::from_utf8(&contents).is_err() {
        return Err(format!(
            "handoff input is not UTF-8 text: {}",
            requested.display()
        ));
    }
    let source = crate::handoff_write::canonical_source(&requested, &contents, &identity)?;
    crate::handoff_write::assert_external(&source)?;
    Ok(json!({
        "source_path": source.to_string_lossy(),
        "identity": {
            "device": identity.device,
            "inode": identity.inode,
            "size": identity.size,
            "sha256": identity.sha256,
        },
        "contents_b64": base64_encode(&contents),
    }))
}

/// The fixture writer's environment for the host service, and nothing
/// for anyone else (#3485). A `systemd-run --user` service inherits
/// almost nothing from the shim, so the host sees the manager's real
/// `HOME` and a standing disk-pool file refuses every Rust writer
/// there, fixture registries included. `$DISK_POOLS_CONFIG` therefore
/// travels, but only beside `WRKSLOTSD_FIXTURE_WRITER=1`, the
/// test-only door `require_fixture` already checks for exactly that
/// value. Forwarding the pool path on its own would let a boxed lane
/// point the host at an absent file and walk around
/// `disk-pool-rust-refused`, so a pool path without the fixture flag
/// forwards nothing, and neither does a flag spelled anything but
/// `1`. An empty pool path counts as unset, the way the pool readers
/// read it, and a fixture with no pool path invents none: the service
/// sees the real home and the refusal stands, which is the honest
/// answer for a fixture nobody isolated.
fn fixture_writer_env_argv(fixture: Option<&str>, disk_pools: Option<&str>) -> Vec<String> {
    if fixture != Some("1") {
        return Vec::new();
    }
    let mut argv = vec!["--setenv=WRKSLOTSD_FIXTURE_WRITER=1".to_string()];
    if let Some(path) = disk_pools.filter(|path| !path.is_empty()) {
        argv.push(format!("--setenv=DISK_POOLS_CONFIG={path}"));
    }
    argv
}

fn systemd_run_argv(cwd: &Path) -> Result<Vec<String>> {
    let systemd_run =
        which("systemd-run").ok_or_else(|| "systemd-run not found on PATH".to_string())?;
    let slot = std::env::var("WRKSLOTS_SLOT").unwrap_or_else(|_| "slot".to_string());
    let unit = format!(
        "wrkslots-relay-{}-{}-{}",
        crate::sandbox_state::systemd_escape(&slot),
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_secs())
            .unwrap_or(0)
    );
    let exe = std::env::current_exe().map_err(|error| error.to_string())?;
    let mut argv = vec![
        systemd_run.to_string_lossy().into_owned(),
        "--user".to_string(),
        "--quiet".to_string(),
        "--collect".to_string(),
        "--wait".to_string(),
        "--pipe".to_string(),
        "--service-type=exec".to_string(),
        "--expand-environment=no".to_string(),
        format!("--unit={unit}"),
        format!("--working-directory={}", cwd.display()),
        "--setenv=WRKSLOTS_RELAY_HOST=1".to_string(),
    ];
    // `var`, not `var_os`: a value that isn't UTF-8 can't ride this
    // argv, so it reads as unset and the host keeps its own home.
    argv.extend(fixture_writer_env_argv(
        std::env::var("WRKSLOTSD_FIXTURE_WRITER").ok().as_deref(),
        std::env::var("DISK_POOLS_CONFIG").ok().as_deref(),
    ));
    argv.extend(["--".to_string(), exe.to_string_lossy().into_owned()]);
    Ok(argv)
}

fn run_host_service(frame_bytes: &[u8], cwd: &Path) -> Result<(i32, Vec<u8>, Vec<u8>)> {
    let argv = systemd_run_argv(cwd)?;
    let (read_fd, write_fd) =
        rustix::pipe::pipe().map_err(|error| format!("relay pipe failed: {error}"))?;
    let mut command = Command::new(&argv[0]);
    command
        .args(&argv[1..])
        .stdin(Stdio::from(read_fd))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let child = command
        .spawn()
        .map_err(|error| format!("relay cannot start the host service: {error}"))?;
    {
        let mut writer = std::fs::File::from(write_fd);
        writer
            .write_all(frame_bytes)
            .map_err(|error| format!("relay frame write failed: {error}"))?;
        let output = child
            .wait_with_output()
            .map_err(|error| format!("relay host service failed: {error}"))?;
        Ok((
            output.status.code().unwrap_or(1),
            output.stdout,
            output.stderr,
        ))
    }
}

pub(crate) fn shim(verb: &str, raw_arguments: &[String], from_file: Option<&Path>) -> u8 {
    if std::env::var_os("WRKSLOTS_RELAY_HOST").is_some() {
        return refuse(
            "relay loop: the host entry never relays again",
            "run the verb outside the slot box",
        );
    }
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/"));
    let mut frame = json!({
        "v": 1,
        "verb": verb,
        "raw_arguments": raw_arguments,
        "cwd": cwd.to_string_lossy(),
        "machine_env": std::env::var("WRKSLOTS_MACHINE").ok(),
    });
    if verb == "write-handoff" {
        let Some(from_file) = from_file else {
            return refuse(
                "write-handoff needs --from-file",
                "pass --from-file and retry",
            );
        };
        match handoff_frame(from_file) {
            Ok(handoff) => {
                frame["handoff"] = handoff;
            }
            Err(error) => return refuse(&error, "fix the handoff source and retry"),
        }
    }
    let frame_bytes = match encode_frame(&frame) {
        Ok(bytes) => bytes,
        Err(error) => return refuse(&error, "shrink the handoff source and retry"),
    };
    for attempt in 1..=2 {
        match run_host_service(&frame_bytes, &cwd) {
            Ok((code, out, err)) => {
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
                        "run the verb from the coordinator or restore the user manager",
                    );
                }
                let _ = std::io::stdout().write_all(&out);
                let _ = std::io::stderr().write_all(&err);
                return u8::try_from(code).unwrap_or(1);
            }
            Err(error) => {
                return refuse(
                    &error,
                    "run the verb from the coordinator or restore the user manager",
                );
            }
        }
    }
    refuse(
        "relay cannot reach the user manager: the connection dropped twice",
        "run the verb from the coordinator or restore the user manager",
    )
}

fn append_log(control: &Path, machine: &str, record: &Value) -> Result<()> {
    let directory = control.join("relay-log");
    std::fs::create_dir_all(&directory).map_err(|error| error.to_string())?;
    let path = directory.join(format!("{machine}.jsonl"));
    if std::fs::metadata(&path).map(|meta| meta.len()).unwrap_or(0) > LOG_LIMIT_BYTES {
        let _ = std::fs::rename(&path, directory.join(format!("{machine}.jsonl.1")));
    }
    let mut line = serde_json::to_vec(record).map_err(|error| error.to_string())?;
    line.push(b'\n');
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|error| error.to_string())?;
    file.write_all(&line).map_err(|error| error.to_string())?;
    file.sync_all().map_err(|error| error.to_string())
}

fn record_identity(record: &Value) -> Option<Identity> {
    let value = record.get("owner")?;
    if value.is_null() {
        return None;
    }
    Some(Identity {
        pid: value.get("pid")?.as_i64()?,
        start_ticks: value.get("start_ticks")?.as_i64()?,
        boot_id: value.get("boot_id")?.as_str()?.to_string(),
        host_id: value.get("host_id")?.as_str()?.to_string(),
        cgroup_path: value.get("cgroup_path")?.as_str()?.to_string(),
        namespace_pid: crate::status_state::optional_namespace_pid(value),
        pidns_inode: crate::status_state::optional_pidns_inode(value),
    })
}

fn capture_proof(record: &Value, owner: &Identity) -> Result<RelayProof> {
    let slot = record
        .get("slot")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let slot_type = record
        .get("slot_type")
        .and_then(Value::as_str)
        .unwrap_or("agent")
        .to_string();
    for holder in pipe_write_holders(0)? {
        if !descends_from(&holder, owner) {
            continue;
        }
        if !cgroup_in_slot_box(&holder.cgroup_path, &slot_type, &slot) {
            continue;
        }
        return Ok(RelayProof {
            holder,
            owner: owner.clone(),
            slot,
            slot_type,
            proof_fd: 0,
        });
    }
    Err(format!(
        "relay proof refused: no live pipe holder descended from the recorded owner of slot {slot} inside its slot slice; the relayed command was not run"
    ))
}

fn verify_handoff(
    frame: &Value,
    proof: &RelayProof,
    control: &Path,
    record: &Value,
) -> Result<RelayHandoff> {
    let raw = frame
        .get("handoff")
        .ok_or_else(|| "relay frame carries no handoff source; nothing was run".to_string())?;
    let contents = base64_decode(
        raw.get("contents_b64")
            .and_then(Value::as_str)
            .unwrap_or_default(),
    )
    .map_err(|error| format!("relay handoff source is malformed: {error}"))?;
    let claimed = raw
        .get("identity")
        .ok_or_else(|| "relay handoff source is malformed".to_string())?;
    let claimed_device = claimed.get("device").and_then(Value::as_u64).unwrap_or(0);
    let claimed_inode = claimed.get("inode").and_then(Value::as_u64).unwrap_or(0);
    let claimed_size = claimed.get("size").and_then(Value::as_u64).unwrap_or(0);
    let claimed_sha = claimed
        .get("sha256")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    if contents.len() > 1024 * 1024 {
        return Err("relay handoff source exceeds the size bound".to_string());
    }
    let digest = format!("{:x}", Sha256::digest(&contents));
    if digest != claimed_sha || contents.len() as u64 != claimed_size {
        return Err(
            "relay handoff source digest mismatch; the relayed command was not run".to_string(),
        );
    }
    if std::str::from_utf8(&contents).is_err() {
        return Err("handoff input is not UTF-8 text".to_string());
    }
    let source_path = raw
        .get("source_path")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let mut candidates = vec![
        PathBuf::from(&source_path),
        PathBuf::from(format!("/proc/{}/root{source_path}", proof.holder.pid)),
    ];
    if let Some(home) = std::env::var_os("HOME") {
        if let Ok(relative) = Path::new(&source_path).strip_prefix(&home) {
            let slot = record
                .get("slot")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let slot_type = record
                .get("slot_type")
                .and_then(Value::as_str)
                .unwrap_or("agent");
            let image_dir = crate::image_record::image_directory(control, slot_type, slot);
            let state_directory = if image_dir.join(crate::image_record::RECORD_NAME).exists() {
                image_dir.join(crate::image_record::STATE_MOUNT_NAME)
            } else {
                control.join("slot-state").join(slot_type).join(slot)
            };
            candidates.insert(0, state_directory.join("home").join(relative));
        }
    }
    for candidate in candidates {
        let Ok((host_contents, host_identity)) = crate::handoff_state::read_regular_file_identity(
            &candidate,
            "handoff input",
            1024 * 1024,
        ) else {
            continue;
        };
        if host_contents == contents
            && host_identity.device == claimed_device
            && host_identity.inode == claimed_inode
            && host_identity.size == claimed_size
            && host_identity.sha256 == claimed_sha
        {
            crate::handoff_write::assert_external(&candidate)?;
            return Ok(RelayHandoff {
                source_path,
                device: host_identity.device,
                inode: host_identity.inode,
                size: host_identity.size,
                sha256: host_identity.sha256,
                contents,
            });
        }
    }
    Err(
        "relay handoff source cannot be verified on the host; the relayed command was not run"
            .to_string(),
    )
}

pub(crate) fn host_entry() -> u8 {
    match host_entry_inner() {
        Ok(code) => code,
        Err(error) => refuse(&error, "fix the relay caller and retry"),
    }
}

fn host_entry_inner() -> Result<u8> {
    let frame = read_frame()?;
    let verb = frame
        .get("verb")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if !RELAY_VERBS.contains(&verb) {
        return Err(format!("relay refuses verb {verb:?}; nothing was run"));
    }
    let raw_arguments: Vec<String> = frame
        .get("raw_arguments")
        .and_then(Value::as_array)
        .ok_or_else(|| "relay frame arguments are malformed; nothing was run".to_string())?
        .iter()
        .map(|item| item.as_str().unwrap_or_default().to_string())
        .collect();
    if COORDINATOR_CLAIM_VERBS.contains(&verb) && carries_coordinator_claim(&raw_arguments) {
        return Err(format!(
            "relay refuses coordinator claims on {verb}; run it from the coordinator"
        ));
    }
    let cwd = frame.get("cwd").and_then(Value::as_str).unwrap_or("/");
    std::env::set_current_dir(cwd).map_err(|error| error.to_string())?;
    if let Some(machine) = frame.get("machine_env").and_then(Value::as_str) {
        std::env::set_var("WRKSLOTS_MACHINE", machine);
    }
    let command = crate::cli::parse_relay_command(&raw_arguments)?;
    let (slot, owner_pid) = crate::cli::relay_command_slot_owner(&command)
        .ok_or_else(|| "relay frame verb does not match its arguments".to_string())?;
    if crate::cli::relay_command_verb(&command) != Some(verb) {
        return Err("relay frame verb does not match its arguments".to_string());
    }
    let (root, machine) = crate::cli::relay_command_root_machine(&command);
    // Every relay verb writes; arm the reservation gate before this
    // host-side config load, not only in dispatch (#2814 S1), so no
    // relay log line is appended for a refused project either.
    crate::config_validate::arm_reservation_writer_gate(crate::cli::reservation_writer_verb(
        &command,
    ));
    let (cfg, selected) = crate::active_state::load_cfg(root.as_deref(), machine.as_deref())?;
    let active = crate::hold_write::active_document(root.as_deref(), &cfg, &selected)?;
    let record = active
        .get("slots")
        .and_then(Value::as_array)
        .and_then(|slots| {
            slots
                .iter()
                .find(|item| item.get("slot").and_then(Value::as_str) == Some(slot.as_str()))
        })
        .cloned()
        .ok_or_else(|| format!("slot {slot} is not in the active records"))?;
    let owner = if matches!(verb, "adopt" | "transfer-owner") {
        read_process_identity(owner_pid)?
    } else {
        let recorded = record_identity(&record)
            .ok_or_else(|| format!("slot {slot} has no bound owner process; adopt it first"))?;
        let supplied = read_process_identity(owner_pid)?;
        if supplied != recorded {
            return Err(format!("owner process generation mismatch for slot {slot}"));
        }
        recorded
    };
    let proof = capture_proof(&record, &owner)?;
    let handoff = if verb == "write-handoff" {
        Some(verify_handoff(&frame, &proof, &cfg.control, &record)?)
    } else {
        None
    };
    append_log(
        &cfg.control,
        &selected,
        &json!({
            "event": "accepted",
            "slot": slot,
            "verb": verb,
            "argv": raw_arguments,
            "holder_pid": proof.holder.pid,
            "holder_start_ticks": proof.holder.start_ticks,
            "owner_pid": owner.pid,
            "cwd": cwd,
            "at": crate::ensure_states::utc_now(),
        }),
    )?;
    RELAY_PROOF.with(|scope| *scope.borrow_mut() = Some(proof));
    RELAY_HANDOFF.with(|scope| *scope.borrow_mut() = handoff);
    let code = crate::cli::dispatch(command);
    RELAY_PROOF.with(|scope| *scope.borrow_mut() = None);
    RELAY_HANDOFF.with(|scope| *scope.borrow_mut() = None);
    if let Err(error) = append_log(
        &cfg.control,
        &selected,
        &json!({
            "event": "verdict",
            "slot": slot,
            "verb": verb,
            "exit_code": code,
            "at": crate::ensure_states::utc_now(),
        }),
    ) {
        eprintln!("wrkslots: note: relay verdict log failed: {error}");
    }
    Ok(code)
}

const BASE64_ALPHABET: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn base64_encode(data: &[u8]) -> String {
    let mut out = String::new();
    for chunk in data.chunks(3) {
        let mut buffer = [0u8; 3];
        buffer[..chunk.len()].copy_from_slice(chunk);
        let value =
            (u32::from(buffer[0]) << 16) | (u32::from(buffer[1]) << 8) | u32::from(buffer[2]);
        out.push(BASE64_ALPHABET[(value >> 18) as usize & 63] as char);
        out.push(BASE64_ALPHABET[(value >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            BASE64_ALPHABET[(value >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            BASE64_ALPHABET[value as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

fn base64_decode(text: &str) -> Result<Vec<u8>> {
    fn digit_value(byte: u8) -> Result<u32> {
        match byte {
            b'A'..=b'Z' => Ok(u32::from(byte - b'A')),
            b'a'..=b'z' => Ok(u32::from(byte - b'a') + 26),
            b'0'..=b'9' => Ok(u32::from(byte - b'0') + 52),
            b'+' => Ok(62),
            b'/' => Ok(63),
            _ => Err("invalid base64 in relay frame".to_string()),
        }
    }
    let bytes = text.as_bytes();
    if bytes.len() % 4 != 0 {
        return Err("invalid base64 in relay frame".to_string());
    }
    let mut out = Vec::new();
    for chunk in bytes.chunks(4) {
        let padding = chunk.iter().filter(|byte| **byte == b'=').count();
        let mut value: u32 = 0;
        for byte in chunk {
            value = (value << 6)
                | if *byte == b'=' {
                    0
                } else {
                    digit_value(*byte)?
                };
        }
        out.push((value >> 16) as u8);
        if padding < 2 {
            out.push((value >> 8) as u8);
        }
        if padding < 1 {
            out.push(value as u8);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_roundtrips() {
        for payload in [b"".as_slice(), b"a", b"ab", b"abc", b"hello relay\n"] {
            let encoded = base64_encode(payload);
            assert_eq!(base64_decode(&encoded).unwrap(), payload);
        }
        assert!(base64_decode("not!base64").is_err());
        assert!(base64_decode("abc").is_err());
    }

    #[test]
    fn frame_codec_roundtrips_and_bounds() {
        let frame = json!({"v": 1, "verb": "heartbeat"});
        let bytes = encode_frame(&frame).unwrap();
        let size = u32::from_be_bytes(bytes[..4].try_into().unwrap()) as usize;
        assert_eq!(size, bytes.len() - 4);
        let decoded: Value = serde_json::from_slice(&bytes[4..]).unwrap();
        assert_eq!(decoded, frame);
    }

    fn words(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| item.to_string()).collect()
    }

    #[test]
    fn finish_joins_the_allowlist_and_nothing_else_does() {
        for verb in [
            "adopt",
            "heartbeat",
            "write-handoff",
            "finish",
            "release",
            "transfer-owner",
        ] {
            assert!(RELAY_VERBS.contains(&verb), "{verb}");
        }
        assert_eq!(RELAY_VERBS.len(), 6);
        for verb in ["create", "remove", "recycle", "hold", "register", "recover"] {
            assert!(!RELAY_VERBS.contains(&verb), "{verb}");
        }
    }

    #[test]
    fn a_coordinator_claim_is_refused_however_it_is_spelled() {
        assert!(carries_coordinator_claim(&words(&[
            "--coordinator-pid",
            "5"
        ])));
        assert!(carries_coordinator_claim(&words(&["--coordinator-pid=5"])));
        assert!(carries_coordinator_claim(&words(&[
            "--coordinator-authorized"
        ])));
        assert!(carries_coordinator_claim(&words(&["--reopen"])));
        // Unique-prefix spellings the parser would accept.
        assert!(carries_coordinator_claim(&words(&["--coordinator-p", "5"])));
        assert!(carries_coordinator_claim(&words(&["--reo"])));
        assert!(carries_coordinator_claim(&words(&["--coordinator-a=yes"])));
        // The owner's own words are not claims, and a value that merely
        // starts like one is longer than the flag it imitates.
        assert!(!carries_coordinator_claim(&words(&[
            "finish",
            "slot-a",
            "--agent",
            "agent-a",
            "--owner-pid",
            "5",
            "--validation",
            "--reopen the thing"
        ])));
        assert!(!carries_coordinator_claim(&words(&["--reason", "x"])));
        assert!(!carries_coordinator_claim(&words(&["--"])));
        // Words after `--` are operands, not flags.
        assert!(!carries_coordinator_claim(&words(&["--", "--reopen"])));
    }

    #[test]
    fn a_finish_command_parses_into_the_relayed_verb_and_identity() {
        let command = crate::cli::parse_relay_command(&words(&[
            "--project-root",
            "/p",
            "--machine",
            "node-a",
            "finish",
            "slot-a",
            "--agent",
            "agent-a",
            "--owner-pid",
            "42",
            "--expected-generation",
            "3",
            "--validation",
            "ran",
        ]))
        .unwrap();
        assert_eq!(crate::cli::relay_command_verb(&command), Some("finish"));
        assert_eq!(
            crate::cli::relay_command_slot_owner(&command),
            Some(("slot-a".to_string(), 42))
        );
        let (root, machine) = crate::cli::relay_command_root_machine(&command);
        assert_eq!(root, Some(PathBuf::from("/p")));
        assert_eq!(machine.as_deref(), Some("node-a"));
    }

    #[test]
    fn the_pool_path_travels_only_through_the_fixture_door() {
        let fixture = "--setenv=WRKSLOTSD_FIXTURE_WRITER=1";
        let pool = "/scratch/absent-disk-pools.toml";
        // The fixture's own pool path reaches the host service whole,
        // spaces and equals signs included, because it rides one argv
        // entry rather than a shell line.
        assert_eq!(
            fixture_writer_env_argv(Some("1"), Some(pool)),
            [
                fixture.to_string(),
                format!("--setenv=DISK_POOLS_CONFIG={pool}")
            ]
        );
        assert_eq!(
            fixture_writer_env_argv(Some("1"), Some("/scratch/a b=c.toml"))[1],
            "--setenv=DISK_POOLS_CONFIG=/scratch/a b=c.toml"
        );
        // A pool path on its own forwards nothing, so a boxed lane
        // can't point the host at an absent file and walk around
        // `disk-pool-rust-refused`. Only the exact `1`
        // `require_fixture` accepts opens the door, so an explicit
        // `0` doesn't either.
        assert!(fixture_writer_env_argv(None, Some(pool)).is_empty());
        for flag in ["", "0", "true", "yes", "1 "] {
            assert!(
                fixture_writer_env_argv(Some(flag), Some(pool)).is_empty(),
                "{flag:?}"
            );
        }
        // A fixture with no pool path invents none, and an empty path
        // counts as unset: the service sees the real home either way.
        assert_eq!(fixture_writer_env_argv(Some("1"), None), [fixture]);
        assert_eq!(fixture_writer_env_argv(Some("1"), Some("")), [fixture]);
        assert!(fixture_writer_env_argv(None, None).is_empty());
    }

    #[test]
    fn slot_slice_matching_is_exact() {
        assert!(cgroup_in_slot_box(
            "/user.slice/user@1000.service/wrkslots.slice/wrkslots-slot\\x2da.slice/run.scope",
            "agent",
            "slot-a"
        ));
        assert!(!cgroup_in_slot_box(
            "/user.slice/user@1000.service/wrkslots.slice/wrkslots-slot\\x2db.slice/run.scope",
            "agent",
            "slot-a"
        ));
        assert!(!cgroup_in_slot_box(
            "/user.slice/user@1000.service/app.slice/run.scope",
            "agent",
            "slot-a"
        ));
    }
}
