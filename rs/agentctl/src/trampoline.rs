//! Spawn trampoline: boxed agents ask infrastructure to create siblings.
//!
//! The caller sends one bounded JSON line over a host-side Unix socket.
//! This layer proves the peer from `SO_PEERCRED` and its working
//! directory, checks the allowlist and direct-report cap, applies the
//! strict slot gate, records parentage itself, and audits every request.
//! The caller never receives registry or sibling write access.

use crate::agent::AgentError;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::Command;

type Result<T> = std::result::Result<T, AgentError>;
const MAX_REQUEST: u64 = 16 * 1024;

fn fail(message: impl Into<String>) -> AgentError {
    AgentError::Delivery(message.into())
}

#[derive(Clone, Debug)]
pub(crate) struct Request {
    pub(crate) parent: String,
    pub(crate) child: String,
    pub(crate) profile: String,
    pub(crate) slot: String,
    pub(crate) prompt: String,
}

pub(crate) fn parse_request(text: &str) -> Result<Request> {
    let value: serde_json::Value =
        serde_json::from_str(text).map_err(|e| fail(format!("request isn't JSON: {e}")))?;
    let object = value
        .as_object()
        .ok_or_else(|| fail("request must be an object"))?;
    let allowed = ["parent", "child", "profile", "slot", "prompt"];
    if let Some(key) = object.keys().find(|key| !allowed.contains(&key.as_str())) {
        return Err(fail(format!("unknown request field {key}")));
    }
    let field = |key: &str| -> Result<String> {
        object
            .get(key)
            .and_then(|v| v.as_str())
            .filter(|v| !v.is_empty())
            .map(str::to_owned)
            .ok_or_else(|| fail(format!("request field {key} must be a non-empty string")))
    };
    let request = Request {
        parent: field("parent")?,
        child: field("child")?,
        profile: field("profile")?,
        slot: field("slot")?,
        prompt: object
            .get("prompt")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_owned(),
    };
    for (label, name) in [
        ("parent", &request.parent),
        ("child", &request.child),
        ("slot", &request.slot),
    ] {
        if name.contains('/') || name.contains("..") || name.chars().any(char::is_whitespace) {
            return Err(fail(format!(
                "{label} {name:?} isn't a plain name; paths and slot escapes refuse"
            )));
        }
    }
    Ok(request)
}

fn record(registry: &Path, name: &str) -> Option<serde_json::Value> {
    serde_json::from_str(
        &std::fs::read_to_string(registry.join("agents").join(name).join("agent.json")).ok()?,
    )
    .ok()
}

fn live_identity(identity: &serde_json::Value) -> Option<u32> {
    let pid = u32::try_from(identity["pid"].as_u64()?).ok()?;
    let ticks = identity["starttime_ticks"].as_u64()?;
    let boot = std::fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?;
    if identity["boot_id"].as_str()? != boot.trim() {
        return None;
    }
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let live: u64 = stat
        .rsplit(") ")
        .next()?
        .split_whitespace()
        .nth(19)?
        .parse()
        .ok()?;
    (live == ticks).then_some(pid)
}

fn peer_descends_from_parent(mut pid: u32, parent: &serde_json::Value) -> bool {
    let Some(root) = ["harness_identity", "custom_process_identity"]
        .iter()
        .find_map(|key| live_identity(&parent[*key]))
    else {
        return false;
    };
    for _ in 0..32 {
        if pid == root {
            return true;
        }
        let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
            return false;
        };
        let Some(parent_pid) = stat
            .rsplit(") ")
            .next()
            .and_then(|rest| rest.split_whitespace().nth(1))
            .and_then(|value| value.parse::<u32>().ok())
        else {
            return false;
        };
        if parent_pid <= 1 {
            return false;
        }
        pid = parent_pid;
    }
    false
}

pub(crate) fn validate(
    registry: &Path,
    request: &Request,
    peer_pid: u32,
    peer_cwd: &Path,
    profiles: &[String],
    cap: usize,
) -> Result<PathBuf> {
    if !profiles.iter().any(|p| p == &request.profile) {
        return Err(fail(format!(
            "profile {} isn't allowlisted for trampoline spawns",
            request.profile
        )));
    }
    let parent = record(registry, &request.parent)
        .ok_or_else(|| fail(format!("parent {} isn't registered", request.parent)))?;
    if parent["slot"].as_str().is_none() || parent["lifecycle"] != "running" {
        return Err(fail(
            "the calling parent isn't a running slotted agent, so it can't spawn through the trampoline",
        ));
    }
    // Slot layouts vary (flat worktrees/<slot> as well as
    // worktrees/slots/<slot>), so the record's own path is the proof,
    // never a spelling guessed here. Cwd alone still isn't identity:
    // the peer must descend from the parent's live pinned process.
    let slot_path = parent["slot_path"]
        .as_str()
        .or_else(|| parent["cwd"].as_str())
        .ok_or_else(|| fail("the parent record names no slot path"))?;
    let slot_path = std::fs::canonicalize(slot_path).unwrap_or_else(|_| PathBuf::from(slot_path));
    let peer = std::fs::canonicalize(peer_cwd).unwrap_or_else(|_| peer_cwd.to_path_buf());
    if peer != slot_path && !peer.starts_with(&slot_path) {
        return Err(fail(
            "peer working directory doesn't prove the named parent's slot",
        ));
    }
    if !peer_descends_from_parent(peer_pid, &parent) {
        return Err(fail(
            "peer process doesn't descend from the named parent's live pinned process",
        ));
    }
    if record(registry, &request.child).is_some() {
        return Err(fail(format!("child {} already exists", request.child)));
    }
    let reports = std::fs::read_dir(registry.join("agents"))
        .map(|entries| {
            entries
                .filter_map(|e| e.ok())
                .filter(|e| {
                    std::fs::read_to_string(e.path().join("agent.json"))
                        .ok()
                        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
                        .is_some_and(|r| {
                            matches!(r["lifecycle"].as_str(), Some("running" | "starting"))
                                && r["managed_by"]["agent"] == request.parent
                        })
                })
                .count()
        })
        .unwrap_or(0);
    if cap != 0 && reports >= cap {
        return Err(fail(format!(
            "direct-report cap {cap} reached for {}",
            request.parent
        )));
    }
    let project = registry
        .parent()
        .ok_or_else(|| fail("registry has no project"))?;
    crate::strict_disk::gate_creation(
        registry,
        project,
        &request.child,
        "interactive",
        Some(&request.slot),
        false,
    )?
    .ok_or_else(|| fail("this workspace doesn't declare strict_disk"))?;
    Ok(project.to_path_buf())
}

fn audit(registry: &Path, event: serde_json::Value) {
    let path = registry.join("trampoline-audit.jsonl");
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = writeln!(file, "{event}");
    }
}

pub(crate) fn handle(
    registry: &Path,
    global_args: &[String],
    profiles: &[String],
    cap: usize,
    dry_run: bool,
    mut stream: UnixStream,
) -> Result<()> {
    let (pid, uid) = crate::headless::approval::peer_credentials(&stream)
        .ok_or_else(|| fail("peer identity couldn't be proved"))?;
    if uid != unsafe { libc::getuid() } {
        return Err(fail("peer runs as another user"));
    }
    let peer_cwd = std::fs::read_link(format!("/proc/{pid}/cwd"))
        .map_err(|e| fail(format!("peer cwd couldn't be read: {e}")))?;
    let mut line = String::new();
    BufReader::new(stream.try_clone().map_err(|e| fail(e.to_string()))?)
        .take(MAX_REQUEST)
        .read_line(&mut line)
        .map_err(|e| fail(e.to_string()))?;
    let result = parse_request(&line).and_then(|request| {
        let project = validate(registry, &request, pid, &peer_cwd, profiles, cap)?;
        if !dry_run {
            let exe = std::env::current_exe().map_err(|e| fail(e.to_string()))?;
            let mut command = Command::new(exe);
            command
                .arg("--registry")
                .arg(registry)
                .args(global_args)
                .args(["start", &request.child, "--cwd"])
                .arg(&project)
                .args([
                    "--profile",
                    &request.profile,
                    "--slot",
                    &request.slot,
                    "--managed-by",
                    &request.parent,
                ]);
            if !request.prompt.is_empty() {
                command.args(["--brief", &request.prompt]);
            }
            let run = command
                .current_dir(&project)
                .output()
                .map_err(|e| fail(e.to_string()))?;
            if !run.status.success() {
                return Err(fail(format!(
                    "agentctl start exited {}: {} {}",
                    run.status,
                    String::from_utf8_lossy(&run.stderr).trim(),
                    String::from_utf8_lossy(&run.stdout).trim()
                )));
            }
        }
        Ok(serde_json::json!({"ok": true, "child": request.child,
            "parent": request.parent, "slot": request.slot, "dry_run": dry_run}))
    });
    let document = match &result {
        Ok(value) => value.clone(),
        Err(error) => serde_json::json!({"ok": false, "error": error.to_string()}),
    };
    audit(
        registry,
        serde_json::json!({"peer_pid": pid, "peer_cwd": peer_cwd, "result": document}),
    );
    writeln!(stream, "{document}").map_err(|e| fail(e.to_string()))?;
    result.map(|_| ())
}

use std::io::Read as _;

pub(crate) fn serve(
    registry: &Path,
    global_args: &[String],
    socket: &Path,
    profiles: &[String],
    cap: usize,
    dry_run: bool,
    once: bool,
) -> Result<()> {
    let _ = std::fs::remove_file(socket);
    let listener = UnixListener::bind(socket).map_err(|e| fail(e.to_string()))?;
    for stream in listener.incoming() {
        let stream = stream.map_err(|e| fail(e.to_string()))?;
        let _ = handle(registry, global_args, profiles, cap, dry_run, stream);
        if once {
            break;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn escapes_and_paths_refuse() {
        for text in [
            r#"{"parent":"p","child":"c","profile":"m","slot":"../x"}"#,
            r#"{"parent":"p","child":"c","profile":"m","slot":"s","path":"/etc"}"#,
        ] {
            assert!(parse_request(text).is_err());
        }
    }
}
