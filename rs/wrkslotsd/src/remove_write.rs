//! Writer: remove and archive one slot (`remove`).
//!
//! Reproduces the ordinary coordinator-authorized removal: process
//! authorization, partial-state/journal/storage guards, hold and
//! heartbeat/owner checks, the registered-liveness answer, handoff
//! artifact/read checks, salvage of already-published clean
//! checkouts, reclaim evidence, the FINISH journal and path fence,
//! physical worktree removal, and the archive + slot-removed state
//! updates. Gitignored files outside the regenerable caches refuse
//! removal by default; `--archive-ignored` keeps them in a verified
//! deterministic tar beside the salvage bundles and
//! `--discard-ignored` deletes them explicitly, both listed with
//! size and sha256 in the salvage receipt (#1302). Corners that stay
//! with the Python edition for now and
//! refuse explicitly here: host-context removal (runner/proof
//! environment), validate slots, owner consent and attestation,
//! salvage needing a push or local bundle (dirty, unpublished, or
//! drifted work), nested Git repositories inside configured cache
//! directories (their judging and salvage evidence), undeclared
//! nested linked worktrees (their budgeted Python scan; this edition
//! refuses them explicitly by name, #2309), legacy
//! HANDOFF.md quarantine, and slot images. Fixture registries only
//! until the edition cutover (see `ensure_states::require_fixture`).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::active_state::{load_cfg, slot_directory, Cfg};
use crate::canonical::canonical_sha256;
use crate::config_validate::{load_config, validate_name};
use crate::ensure_states::{
    append_event, atomic_write_json, ensure_event_log, refuse_partial_state, require_fixture,
    utc_now,
};
use crate::finish_write::{
    assert_record_paths, assert_slot_contents, cache_globs_for, fetch_remote, record_layout,
    remote_authority, stored_repository_path,
};
use crate::global_state::load_event_chain;
use crate::handoff_state::{
    load_sidecar_artifact, read_regular_file_identity, sidecar_path, validate_sidecar,
    SIDECAR_BYTES_LIMIT,
};
use crate::heartbeat_write::{assert_caller, release_in_effect};
use crate::hold_write::{
    acquire_mutation_locks, active_document, current_hold, refuse_target_storage, validate_global,
};
use crate::journals_state::parse_journals;
use crate::proc_reads;
use crate::status_state::{
    allowed_shell_is_live_at, process_state, read_process_identity, AllowedShell, Identity,
};

type Result<T> = std::result::Result<T, String>;

/// The mount-table entry mounted exactly at `path`, mirroring the
/// Python `_mount_entry_at` (#1318).
fn mount_entry_at(path: &Path) -> Option<crate::image_mounts::MountEntry> {
    // An unreadable host table proves no mount: bind identity then
    // rests on the bind record alone, and an unrecorded mount
    // fails closed in the fence judgement.
    let entries = crate::image_dispatch::host_mount_entries().ok()?;
    crate::image_mounts::top_entry(path, &entries).cloned()
}

/// The mount ID of the mount at `path` in this namespace, mirroring
/// Python `mount_id_at` for the bind record written after a relocation.
fn mount_id_at(path: &Path) -> Option<i64> {
    let text = if crate::image_dispatch::in_host_mount_namespace() {
        std::fs::read_to_string("/proc/self/mountinfo").ok()?
    } else {
        std::fs::read_to_string("/proc/1/mountinfo").ok()?
    };
    let target = crate::image_mounts::normalize_absolute(path);
    for line in text.lines() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() >= 5
            && crate::image_mounts::normalize_absolute(Path::new(fields[4])) == target
        {
            if let Ok(id) = fields[0].parse::<i64>() {
                return Some(id);
            }
        }
    }
    None
}

/// Run one privileged mount command, mirroring Python
/// `worktreesimage._run(argv, sudo=True)` (`sudo -n` + argv).
fn run_mount_command(argv: &[String]) -> Result<()> {
    run_mount_command_checked(argv, &|key| std::env::var(key).ok())
}

/// `run_mount_command` over an injected environment lookup (#2685): a test
/// run refuses here, before anything runs.
fn run_mount_command_checked(argv: &[String], env: &dyn Fn(&str) -> Option<String>) -> Result<()> {
    let mut command = vec!["sudo".to_string(), "-n".to_string()];
    command.extend(argv.iter().cloned());
    if let Some(refused) =
        crate::privexec::refusal_with(&command, "wrkslotsd remove_write::run_mount_command", env)
    {
        return Err(refused);
    }
    let output = Command::new("sudo")
        .arg("-n")
        .args(argv)
        .output()
        .map_err(|error| format!("{} failed to run: {error}", argv.join(" ")))?;
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let detail = if stderr.trim().is_empty() {
        stdout.trim()
    } else {
        stderr.trim()
    };
    Err(format!("sudo -n {} failed: {detail}", argv.join(" ")))
}

/// Establish the path fence, mirroring Python `_rename_slot_path`
/// (#1318): a mount point cannot be renamed, so a recorded worktrees
/// bind — or an unrecorded worktrees-image subvolume mount, recognised
/// by its mount root — is unmounted, the empty mount point renamed, and
/// the subvolume bound again at the fenced path. Any other mount point
/// fails closed here, naming the mount. Failures keep the existing
/// `cannot establish path fence` refusal shape.
fn fence_slot_path(cfg: &Cfg, slot: &str, slot_path: &Path, fenced_path: &Path) -> Result<()> {
    let records = crate::worktrees_image::load_bind_records(&cfg.control)
        .map_err(|error| format!("cannot read worktrees image record: {error}"))?;
    let entry = mount_entry_at(slot_path);
    let mut bind_key: Option<String> = None;
    if records.contains_key(slot) {
        bind_key = Some(slot.to_string());
    } else if let Some(mount) = &entry {
        let subvolume = mount.root.strip_prefix('/').unwrap_or_default();
        if !subvolume.is_empty()
            && !subvolume.contains('/')
            && crate::worktrees_image::image_mount_dir(&cfg.control)
                .join(subvolume)
                .is_dir()
        {
            bind_key = Some(subvolume.to_string());
        }
    }
    if let Some(key) = bind_key {
        let mount_dir = crate::worktrees_image::image_mount_dir(&cfg.control);
        let subvolume = records
            .get(&key)
            .map(|record| record.subvolume.clone())
            .unwrap_or_else(|| key.clone());
        if !records.contains_key(&key) {
            let source = slot_path.to_string_lossy().into_owned();
            let record = crate::worktrees_image::BindRecord {
                subvolume: subvolume.clone(),
                mount_id: None,
                target: Some(source),
            };
            let record_key = key.clone();
            crate::worktrees_image::update_bind_records(&cfg.control, move |mut current| {
                current.entry(record_key).or_insert(record);
                current
            })
            .map_err(|error| {
                format!(
                    "cannot unmount image mount at {} before the path fence: {error}",
                    slot_path.display()
                )
            })?;
        }
        // #1733: privatise before unmounting, as Python
        // `unmount_bind` does after the fence.
        let _ = run_mount_command(&[
            "mount".to_string(),
            "--make-private".to_string(),
            slot_path.to_string_lossy().into_owned(),
        ]);
        run_mount_command(&[
            "umount".to_string(),
            slot_path.to_string_lossy().into_owned(),
        ])
        .map_err(|error| {
            format!(
                "cannot unmount image mount at {} before the path fence: {error}",
                slot_path.display()
            )
        })?;
        if let Err(error) = std::fs::rename(slot_path, fenced_path) {
            let _ = run_mount_command(&[
                "mount".to_string(),
                "--bind".to_string(),
                mount_dir.join(&subvolume).to_string_lossy().into_owned(),
                slot_path.to_string_lossy().into_owned(),
            ]);
            return Err(error.to_string());
        }
        run_mount_command(&[
            "mount".to_string(),
            "--bind".to_string(),
            mount_dir.join(&subvolume).to_string_lossy().into_owned(),
            fenced_path.to_string_lossy().into_owned(),
        ])
        .map_err(|error| {
            format!(
                "cannot unmount image mount at {} before the path fence: {error}",
                slot_path.display()
            )
        })?;
        run_mount_command(&[
            "mount".to_string(),
            "--make-private".to_string(),
            fenced_path.to_string_lossy().into_owned(),
        ])
        .map_err(|error| {
            format!(
                "cannot unmount image mount at {} before the path fence: {error}",
                slot_path.display()
            )
        })?;
        let target = fenced_path.to_string_lossy().into_owned();
        let mount_id = mount_id_at(fenced_path);
        crate::worktrees_image::update_bind_records(&cfg.control, move |mut current| {
            if let Some(record) = current.get_mut(&key) {
                record.mount_id = mount_id;
                record.target = Some(target);
            }
            current
        })?;
        return Ok(());
    }
    if let Some(mount) = entry {
        return Err(format!(
            "cannot fence mounted path {}: it is a mount point ({}); unmount it or record it as an image target before removal",
            slot_path.display(),
            mount.source
        ));
    }
    std::fs::rename(slot_path, fenced_path).map_err(|error| error.to_string())
}

fn identity_of(value: &Value) -> Identity {
    Identity {
        pid: value.get("pid").and_then(Value::as_i64).unwrap_or(0),
        start_ticks: value
            .get("start_ticks")
            .and_then(Value::as_i64)
            .unwrap_or(0),
        boot_id: value
            .get("boot_id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        host_id: value
            .get("host_id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        cgroup_path: value
            .get("cgroup_path")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        namespace_pid: crate::status_state::optional_namespace_pid(value),
        pidns_inode: crate::status_state::optional_pidns_inode(value),
    }
}

fn git(repo: &Path, args: &[&str]) -> Result<String> {
    let (code, stdout, stderr) = git_unchecked(repo, args)?;
    if code != Some(0) {
        return Err(format!(
            "Git refused in {}: git {}: {}",
            repo.display(),
            args.join(" "),
            stderr.trim()
        ));
    }
    Ok(stdout)
}

/// Run Git as `git` does and return its exit code, stdout and stderr,
/// whatever the exit code.
fn git_unchecked(repo: &Path, args: &[&str]) -> Result<(Option<i32>, String, String)> {
    let mut command = Command::new("git");
    command
        .args([
            "--no-replace-objects",
            "-c",
            "core.useReplaceRefs=false",
            "-C",
        ])
        .arg(repo)
        .args(args)
        .env_clear();
    for (key, value) in crate::config_validate::caller_env() {
        if !crate::config_validate::env_key_matches(&key, |name| name.starts_with("GIT_")) {
            command.env(key, value);
        }
    }
    command
        .env("LC_ALL", "C")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_NO_REPLACE_OBJECTS", "1");
    // Lazy fetching is already off here; recycle's boundary also
    // refuses an explicit network command (#3137).
    crate::finish_write::judge_git_network(&mut command, args)?;
    let output = command
        .output()
        .map_err(|error| format!("cannot execute Git: {error}"))?;
    Ok((
        output.status.code(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    ))
}

/// More refs than this go to a sidecar file in the Python edition (#1256).
const REF_INVENTORY_INLINE_LIMIT: usize = 64;

/// The refs removal deletes from one checkout, as the Python edition's
/// `_ref_inventory` records them (#1256): `scope` is `repository` when the
/// checkout's Git directory is its common directory (every ref listed) and
/// `worktree` for a linked worktree (only refs/worktree/, refs/bisect/ and
/// refs/rewritten/); `head` is the ref HEAD names, or null when detached;
/// `sha256` digests the lines "OBJECT REFNAME\n" in ref-name order. A Git
/// failure is recorded as `error`, never a refusal; an inventory too large
/// to list inline needs the sidecar file only the Python edition writes.
fn ref_inventory(path: &Path, name: &str) -> Result<Value> {
    match ref_inventory_fields(path) {
        Ok(inventory) => {
            let count = inventory
                .get("count")
                .and_then(Value::as_u64)
                .unwrap_or_default();
            if count > REF_INVENTORY_INLINE_LIMIT as u64 {
                return Err(format!(
                    "checkout {name} has {count} refs to inventory; the ref inventory sidecar stays with the Python edition for now"
                ));
            }
            Ok(inventory)
        }
        Err(error) => Ok(json!({ "error": error })),
    }
}

fn ref_inventory_fields(path: &Path) -> Result<Value> {
    let git_directory = PathBuf::from(git(path, &["rev-parse", "--absolute-git-dir"])?.trim());
    let common_raw = git(path, &["rev-parse", "--git-common-dir"])?;
    let common = {
        let raw = common_raw.trim();
        if Path::new(raw).is_absolute() {
            PathBuf::from(raw)
        } else {
            path.join(raw)
        }
    };
    let resolve = |candidate: &Path| {
        std::fs::canonicalize(candidate)
            .map_err(|error| format!("cannot resolve {}: {error}", candidate.display()))
    };
    let scope = if resolve(&git_directory)? == resolve(&common)? {
        "repository"
    } else {
        "worktree"
    };
    let (code, stdout, stderr) = git_unchecked(path, &["symbolic-ref", "--quiet", "HEAD"])?;
    let head = match code {
        Some(0) => Value::String(stdout.trim().to_string()),
        Some(1) => Value::Null,
        _ => return Err(format!("cannot read HEAD: {}", stderr.trim())),
    };
    let mut arguments = vec!["for-each-ref", "--format=%(objectname) %(refname)"];
    if scope == "worktree" {
        arguments.extend(["refs/worktree/", "refs/bisect/", "refs/rewritten/"]);
    }
    let listing = git(path, &arguments)?;
    let mut refs: Vec<(String, String)> = Vec::new();
    for line in listing.lines() {
        let (object, refname) = line.split_once(' ').unwrap_or((line, ""));
        // A full SHA-1 object name, as the Python edition's SHA_RE accepts.
        let full_object = object.len() == 40
            && object
                .bytes()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'));
        if !full_object || refname.is_empty() {
            return Err(format!("Git listed an unexpected ref line: {line:?}"));
        }
        refs.push((refname.to_string(), object.to_string()));
    }
    refs.sort();
    let text: String = refs
        .iter()
        .map(|(refname, object)| format!("{object} {refname}\n"))
        .collect();
    Ok(json!({
        "scope": scope,
        "head": head,
        "count": refs.len(),
        "sha256": format!("{:x}", Sha256::digest(text.as_bytes())),
        "refs": refs
            .iter()
            .map(|(refname, object)| json!([refname, object]))
            .collect::<Vec<Value>>(),
    }))
}

fn heartbeat_expired(record: &Value) -> Result<(bool, bool, i64)> {
    let heartbeat_at = record
        .get("heartbeat_at")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let stamp = crate::schema::parse_timestamp_instant(
        heartbeat_at,
        &format!(
            "slot {} heartbeat",
            record
                .get("slot")
                .and_then(Value::as_str)
                .unwrap_or_default()
        ),
    )
    .map_err(|error| error.to_string())?;
    let now_millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as i64)
        .unwrap_or(0);
    let age = ((now_millis - stamp.timestamp_millis()) as f64 / 1000.0).max(0.0);
    let ttl = record
        .get("heartbeat_ttl_seconds")
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    Ok((true, age > ttl, age as i64))
}

pub(crate) struct Liveness {
    pub(crate) state: String,
    pub(crate) detail: String,
    /// True only when the registered command itself answered the one
    /// bound rc-1 line (#2790): not re-anchor, batch or validation.
    pub(crate) bound_rc1: bool,
}

/// The Python edition's liveness detail line: standard error when it is not
/// empty, else standard output, stripped, and its first line as Python's
/// `splitlines` splits; "no detail" when nothing is left.
fn python_first_line(stdout: &str, stderr: &str) -> String {
    let text = if stderr.is_empty() { stdout } else { stderr };
    text.trim_matches(|c: char| c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c))
        .split(|c: char| {
            matches!(
                c,
                '\n' | '\r'
                    | '\u{0b}'
                    | '\u{0c}'
                    | '\u{1c}'
                    | '\u{1d}'
                    | '\u{1e}'
                    | '\u{85}'
                    | '\u{2028}'
                    | '\u{2029}'
            )
        })
        .next()
        .filter(|line| !line.is_empty())
        .unwrap_or("no detail")
        .to_string()
}

/// The action that records an agent removal's dead liveness line (#994); see
/// the Python edition's `REGISTERED_LIVENESS_ACTION`.
const REGISTERED_LIVENESS_ACTION: &str = "registered-liveness-recorded";
const LIVENESS_DETAIL_LIMIT: usize = 1024;

/// The evidence of [`REGISTERED_LIVENESS_ACTION`]: the line escaped to one
/// line and capped at [`LIVENESS_DETAIL_LIMIT`] bytes, never parsed.
fn registered_liveness_evidence(generation: i64, agent: &str, detail: &str) -> Value {
    let mut escaped = String::new();
    for character in detail.chars() {
        let code = character as u32;
        if code < 0x20 || code == 0x7f {
            escaped.push_str(&format!("\\x{code:02x}"));
        } else {
            escaped.push(character);
        }
    }
    let truncated = escaped.len() > LIVENESS_DETAIL_LIMIT;
    if truncated {
        let mut end = LIVENESS_DETAIL_LIMIT;
        while !escaped.is_char_boundary(end) {
            end -= 1;
        }
        escaped.truncate(end);
    }
    json!({
        "generation": generation,
        "agent": agent,
        "registered_liveness": "dead",
        "detail": escaped,
        "detail_truncated": truncated,
    })
}

pub(crate) fn liveness_answer(cfg: &Cfg, config: &Value, record: &Value) -> Result<Liveness> {
    // The registered-liveness protocol: exit 0 is dead; exit 1 is alive
    // only when the whole output is one line binding agent=<agent> and
    // rc=1; exit 2 is unregistered only for the bound
    // reason=no-agentctl-record line; anything else is unverifiable.
    // The command runs with the exact one-subject environment.
    if config
        .get("liveness_batch_command")
        .is_some_and(|value| !value.is_null())
    {
        return Ok(Liveness {
            bound_rc1: false,
            state: "unverifiable".to_string(),
            detail: "batch liveness authority stays with the Python edition for now".to_string(),
        });
    }
    let Some(raw) = config.get("liveness_command").and_then(Value::as_str) else {
        return Ok(Liveness {
            bound_rc1: false,
            state: "unverifiable".to_string(),
            detail: "config has no liveness command".to_string(),
        });
    };
    let agent = record
        .get("agent")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let command_path = if Path::new(raw).is_absolute() {
        PathBuf::from(raw)
    } else {
        cfg.root.join(raw)
    };
    let mut command = if raw.ends_with(".py") {
        let mut command = Command::new("python3");
        command.arg(&command_path).arg(agent);
        command
    } else {
        let mut command = Command::new(&command_path);
        command.arg(agent);
        command
    };
    let slot = record
        .get("slot")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let slot_type = record
        .get("slot_type")
        .and_then(Value::as_str)
        .unwrap_or("agent");
    let slot_path = crate::active_state::record_value_slot_directory(cfg, slot, slot_type, record)
        .unwrap_or_else(|_| cfg.root.join(slot));
    let owner = record.get("owner").cloned().unwrap_or(Value::Null);
    let owner_field = |key: &str| -> String {
        match owner.get(key) {
            Some(Value::String(text)) => text.clone(),
            Some(Value::Number(number)) => number.to_string(),
            _ => String::new(),
        }
    };
    command
        .current_dir(&cfg.root)
        .env_clear()
        .env("LC_ALL", "C")
        .env("PATH", "/usr/bin:/bin")
        .env(
            "WRKSLOTS_PROJECT_ROOT",
            cfg.root.to_string_lossy().into_owned(),
        )
        .env("WRKSLOTS_SLOT", slot)
        .env("WRKSLOTS_SLOT_TYPE", slot_type)
        .env(
            "WRKSLOTS_SLOT_PATH",
            slot_path.to_string_lossy().into_owned(),
        )
        .env("WRKSLOTS_AGENT", agent)
        .env(
            "WRKSLOTS_TASK",
            record
                .get("task")
                .and_then(Value::as_str)
                .unwrap_or_default(),
        )
        .env(
            "WRKSLOTS_MACHINE",
            record
                .get("machine")
                .and_then(Value::as_str)
                .unwrap_or_default(),
        )
        .env(
            "WRKSLOTS_GENERATION",
            record
                .get("generation")
                .and_then(Value::as_i64)
                .unwrap_or_default()
                .to_string(),
        )
        .env("WRKSLOTS_OWNER_PID", owner_field("pid"))
        .env("WRKSLOTS_OWNER_START_TICKS", owner_field("start_ticks"))
        .env("WRKSLOTS_OWNER_BOOT_ID", owner_field("boot_id"))
        .env("WRKSLOTS_OWNER_CGROUP", owner_field("cgroup_path"));
    let output = match command.output() {
        Ok(output) => output,
        Err(error) => {
            return Ok(Liveness {
                bound_rc1: false,
                state: "unverifiable".to_string(),
                detail: format!("registered liveness command could not run: {error}"),
            });
        }
    };
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    let combined_lines: Vec<String> = format!("{stdout}\n{stderr}")
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| line.trim().to_string())
        .collect();
    let first = combined_lines
        .first()
        .cloned()
        .unwrap_or_else(|| "no detail".to_string());
    let bound = |rc: &str, reason: Option<&str>| -> Option<String> {
        if combined_lines.len() != 1 {
            return None;
        }
        let tokens: Vec<&str> = combined_lines[0].split_whitespace().collect();
        let agents: Vec<&str> = tokens
            .iter()
            .filter(|token| token.starts_with("agent="))
            .cloned()
            .collect();
        if agents != vec![format!("agent={agent}").as_str()] {
            return None;
        }
        let rcs: Vec<&str> = tokens
            .iter()
            .filter(|token| token.starts_with("rc="))
            .cloned()
            .collect();
        if rcs != vec![rc] {
            return None;
        }
        if let Some(reason) = reason {
            let reasons: Vec<&str> = tokens
                .iter()
                .filter(|token| token.starts_with("reason="))
                .cloned()
                .collect();
            if reasons != vec![reason] {
                return None;
            }
        }
        Some(combined_lines[0].clone())
    };
    let (state, detail) = match output.status.code() {
        // The dead line is recorded in the history (#994), so it is the
        // line the Python edition records.
        Some(0) => ("dead", python_first_line(&stdout, &stderr)),
        Some(1) => match bound("rc=1", None) {
            Some(line) => ("alive", line),
            None => (
                "unverifiable",
                "registered liveness command exited 1 without a single output line binding the agent to rc=1"
                    .to_string(),
            ),
        },
        Some(2) => match bound("rc=2", Some("reason=no-agentctl-record")) {
            Some(line) => ("unregistered", line),
            None => ("unverifiable", first),
        },
        other => (
            "unverifiable",
            format!(
                "registered liveness command returned unexpected rc {}: {first}",
                other.unwrap_or(-1)
            ),
        ),
    };
    if state == "unverifiable" {
        if let Some(reanchored) = reanchor_liveness(record) {
            return Ok(reanchored);
        }
    }
    Ok(Liveness {
        // `alive` here is only the bound rc-1 branch; re-anchor returns
        // its own answer above.
        bound_rc1: state == "alive",
        state: state.to_string(),
        detail,
    })
}

/// Classify a re-registered pane from agentctl's re-anchor record (#777):
/// the LAST `reanchors` entry in `agents/<name>/agent.json` whose slot
/// and slot_generation match, with a live `current.pid`, is alive.
fn reanchor_liveness(record: &Value) -> Option<Liveness> {
    let agent = record.get("agent").and_then(Value::as_str)?;
    let slot = record.get("slot").and_then(Value::as_str)?;
    let generation = record.get("generation").and_then(Value::as_i64)?;
    let base = match std::env::var_os("WRKSLOTS_AGENTCTL_AGENTS_DIR") {
        Some(dir) => PathBuf::from(dir),
        None => PathBuf::from(std::env::var_os("HOME")?).join(".local/state/agentctl/agents"),
    };
    let document: Value =
        serde_json::from_str(&std::fs::read_to_string(base.join(agent).join("agent.json")).ok()?)
            .ok()?;
    let entries = document.get("reanchors").and_then(Value::as_array)?;
    let created_epoch = record
        .get("created_at")
        .and_then(Value::as_str)
        .and_then(|text| chrono::DateTime::parse_from_rfc3339(text).ok())
        .map(|moment| moment.timestamp());
    let mut matched: Option<&Value> = None;
    for entry in entries {
        if entry.get("slot").and_then(Value::as_str) != Some(slot) {
            continue;
        }
        match entry.get("slot_generation") {
            Some(Value::Number(number)) => {
                if number.as_i64() != Some(generation) {
                    continue;
                }
            }
            Some(Value::Null) | None => {
                let Some(at) = entry.get("at").and_then(Value::as_f64) else {
                    continue;
                };
                if Some(at as i64) <= created_epoch {
                    continue;
                }
            }
            _ => continue,
        }
        matched = Some(entry);
    }
    let entry = matched?;
    let current = entry.get("current")?;
    let pid = current.get("pid").and_then(Value::as_i64)?;
    crate::status_state::read_process_identity(pid).ok()?;
    Some(Liveness {
            bound_rc1: false,
        state: "alive".to_string(),
        detail: format!(
            "re-registered: agent re-anchored to pane {} pid {} at {} ({}); bound to the re-anchored process",
            current.get("pane_id").and_then(Value::as_str).unwrap_or_default(),
            pid,
            entry.get("at").cloned().unwrap_or(Value::Null),
            entry.get("reason").and_then(Value::as_str).unwrap_or_default()
        ),
    })
}

/// The census process's own descendants among `names`, one listing round
/// (#2464): a process whose parent chain, read from `proc_root`, reaches
/// `own`. For the audit these are its own commands (a row's git calls and
/// whatever they run under), never running agents: a pooled audit captured
/// its one shared census while a sibling row's git child worked in that
/// row's slot, and counted it as one. A child never starts before its
/// parent, so a parent pid that was reused by a later process breaks the
/// chain instead of adopting strangers.
fn own_descendants(proc_root: &Path, names: &[String], own: i64) -> BTreeSet<i64> {
    let mut children: HashMap<i64, Vec<(i64, u64)>> = HashMap::new();
    let mut own_start: Option<u64> = None;
    for name in names {
        let Ok(pid) = name.parse::<i64>() else {
            continue;
        };
        let Some((parent, start)) = process_parent_and_start(&proc_root.join(name)) else {
            continue;
        };
        if pid == own {
            own_start = Some(start);
        }
        children.entry(parent).or_default().push((pid, start));
    }
    let mut result = BTreeSet::new();
    let mut pending = vec![(own, own_start.unwrap_or(0))];
    while let Some((parent, parent_start)) = pending.pop() {
        for &(child, start) in children.get(&parent).map(Vec::as_slice).unwrap_or(&[]) {
            if start >= parent_start && child != own && result.insert(child) {
                pending.push((child, start));
            }
        }
    }
    result
}

/// The parent pid and start time (clock ticks) from one process's stat.
fn process_parent_and_start(base: &Path) -> Option<(i64, u64)> {
    let raw = std::fs::read(base.join("stat")).ok()?;
    let text = String::from_utf8_lossy(&raw);
    let closing = text.rfind(") ")?;
    let fields: Vec<&str> = text[closing + 2..].split_whitespace().collect();
    let parent = fields.get(1)?.parse().ok()?;
    let start = fields.get(19)?.parse().ok()?;
    Some((parent, start))
}

fn own_ancestry() -> BTreeSet<i64> {
    let mut result = BTreeSet::new();
    let mut current = std::process::id() as i64;
    loop {
        result.insert(current);
        let Ok(raw) = std::fs::read(format!("/proc/{current}/stat")) else {
            break;
        };
        let text = String::from_utf8_lossy(&raw).into_owned();
        let Some(closing) = text.rfind(") ") else {
            break;
        };
        let Some(ppid) = text[closing + 2..]
            .split_whitespace()
            .nth(1)
            .and_then(|value| value.parse::<i64>().ok())
        else {
            break;
        };
        if ppid <= 0 || result.contains(&ppid) {
            break;
        }
        current = ppid;
    }
    result
}

/// A live process whose argv or environ names `slot_path` (#993),
/// mirroring the oracle's target-naming match: `(pid, kind, token)`.
fn process_naming_slot(slot_path: &Path) -> Option<(i64, String, String)> {
    let needle = slot_path.to_string_lossy().into_owned();
    let entries = std::fs::read_dir("/proc").ok()?;
    let mut pids: Vec<i64> = entries
        .flatten()
        .filter_map(|entry| entry.file_name().to_string_lossy().parse::<i64>().ok())
        .collect();
    pids.sort_unstable();
    for pid in pids {
        if pid == std::process::id() as i64 {
            continue;
        }
        for (kind, name) in [("argv", "cmdline"), ("environ", "environ")] {
            let Ok(raw) = std::fs::read(PathBuf::from("/proc").join(pid.to_string()).join(name))
            else {
                continue;
            };
            for token in raw.split(|byte| *byte == 0) {
                if token.is_empty() {
                    continue;
                }
                let text = String::from_utf8_lossy(token).into_owned();
                let value = text.split('=').nth(1).unwrap_or(&text);
                let hit = value
                    .split(':')
                    .any(|part| part == needle || part.starts_with(&format!("{needle}/")));
                if hit {
                    return Some((pid, kind.to_string(), text));
                }
            }
        }
    }
    None
}

/// One process link as observed by a shared process snapshot.
enum LinkObservation {
    Target(PathBuf),
    NoEvidence,
    Undecided { error: String, device: Option<u64> },
}

struct ProcessLinks {
    pid: i64,
    /// Set when `pid` is a surviving thread read in place of this
    /// leader, which exited while its threads still run.
    leader: Option<i64>,
    links: Vec<(&'static str, LinkObservation)>,
}

impl ProcessLinks {
    /// How a refusal names the holder, as the Python census does.
    fn holder(&self) -> String {
        match self.leader {
            None => format!("process {}", self.pid),
            Some(leader) => format!(
                "thread {} of process {leader} (whose main thread has exited)",
                self.pid
            ),
        }
    }
}

/// One enumeration of `/proc` link targets, captured once and
/// consulted for every slot a caller checks (the audit's shared
/// process census). Capture itself makes no slot decision.
pub(crate) struct ProcessSnapshot {
    processes: Vec<ProcessLinks>,
}

/// Read one /proc link. A link whose process exited (ENOENT or ESRCH)
/// is no evidence and is added to `gone` (#1173 census-vanished-process).
fn observe_link(link: &Path, reader: &mut EntryReader<'_>) -> LinkObservation {
    use std::os::unix::fs::MetadataExt as _;
    match proc_reads::read_link(link) {
        Ok(target) => {
            let shown = target.to_string_lossy().into_owned();
            LinkObservation::Target(PathBuf::from(shown.trim_end_matches(" (deleted)")))
        }
        Err(error) => {
            if proc_reads::is_gone(&error) {
                reader.gone.push((link.to_path_buf(), error));
                return LinkObservation::NoEvidence;
            }
            if matches!(error.raw_os_error(), Some(1 | 13)) {
                return reader.unreadable(link, error);
            }
            // Not a link: no evidence, as in the Python census.
            if error.raw_os_error() == Some(22) {
                return LinkObservation::NoEvidence;
            }
            LinkObservation::Undecided {
                error: format!(
                    "process use is indeterminate because {} failed: {error}",
                    link.display()
                ),
                device: std::fs::metadata(link).ok().map(|metadata| metadata.dev()),
            }
        }
    }
}

fn observation_points_into(
    observation: &LinkObservation,
    slot_path: &Path,
    slot_device: u64,
) -> Result<bool> {
    // Mirrors the Python census (#618): a readlink failure is proven
    // foreign only when stat (which follows the descriptor anyway)
    // lands on a different filesystem device; a same-device target
    // stays indeterminate rather than failing open.
    match observation {
        LinkObservation::Target(target) => Ok(target == slot_path || target.starts_with(slot_path)),
        LinkObservation::NoEvidence => Ok(false),
        LinkObservation::Undecided { error, device } => {
            if device.is_some_and(|device| device != slot_device) {
                Ok(false)
            } else {
                Err(error.clone())
            }
        }
    }
}

#[cfg(test)]
fn link_points_into(link: &Path, slot_path: &Path, slot_device: u64) -> Result<bool> {
    let wait = proc_reads::ExitWait::new();
    let mut reader = EntryReader::new("test link", link, &wait);
    observation_points_into(&observe_link(link, &mut reader), slot_path, slot_device)
}

/// One process's census reads: where they are taken, the reads that
/// found it exited (for the census diagnostics), and how an entry this
/// user may not read is answered.
struct EntryReader<'a> {
    holder: String,
    base: &'a Path,
    owned: Option<bool>,
    gone: Vec<(PathBuf, std::io::Error)>,
    wait: &'a proc_reads::ExitWait,
}

impl<'a> EntryReader<'a> {
    fn new(holder: &str, base: &'a Path, wait: &'a proc_reads::ExitWait) -> Self {
        EntryReader {
            holder: holder.to_string(),
            base,
            owned: None,
            gone: Vec::new(),
            wait,
        }
    }

    /// An entry (link, fd directory or maps) failing with EACCES or
    /// EPERM (#1174, the lead's ruling). A process of this user's uid is
    /// refused to it only once do_exit dropped its mappings, so it is
    /// followed as #1173 follows it: gone or a zombie, at once or within
    /// the snapshot's shared exit wait, uses nothing; still exiting after
    /// that is indeterminate and refuses. A protected (non-dumpable or setuid)
    /// process that is not exiting, or another user's process, is no
    /// evidence, as Python's remove census (lsof's rule) takes it.
    /// Python's audit census reads such a process as root (sudo -n), which
    /// this snapshot cannot: a documented gap.
    fn unreadable(&mut self, path: &Path, error: std::io::Error) -> LinkObservation {
        let owned = *self
            .owned
            .get_or_insert_with(|| proc_reads::owned_by_invoker(self.base));
        if !owned {
            return LinkObservation::NoEvidence;
        }
        let state =
            proc_reads::unreadable_entry_state(&self.holder, self.base, path, &error, self.wait);
        match state {
            proc_reads::UnreadableEntry::Exited => {
                self.gone.push((path.to_path_buf(), error));
                LinkObservation::NoEvidence
            }
            proc_reads::UnreadableEntry::Running => LinkObservation::NoEvidence,
            proc_reads::UnreadableEntry::StillExiting { .. } => LinkObservation::Undecided {
                error: proc_reads::unreadable_refusal(&self.holder, path, &error, &state),
                device: None,
            },
        }
    }
}

/// Most listings of /proc one snapshot takes before it refuses
/// (#1102 wrkslots-census-churn-tolerant). Each listing that is not
/// proven settles at least one more target, so a snapshot of N
/// targets closes within N + 2 listings unless processes keep
/// changing faster than it can read them.
const SNAPSHOT_LISTING_ROUNDS: usize = 64;

/// A process generation's start time (clock ticks after boot) and
/// scheduler state, read from `base`/stat, or None once it has exited.
fn process_stat(base: &Path) -> Option<(u64, char)> {
    let raw = std::fs::read(base.join("stat")).ok()?;
    let text = String::from_utf8_lossy(&raw);
    let closing = text.rfind(") ")?;
    let mut fields = text[closing + 2..].split_whitespace();
    let state = fields.next()?.chars().next()?;
    let start = fields.nth(18)?.parse().ok()?;
    Some((start, state))
}

fn is_terminal_state(state: char) -> bool {
    matches!(state, 'Z' | 'X')
}

/// The threads, with their start times, that still run in `pid`'s
/// thread group after its leader exited (State Z or X) (#1102 part 2).
/// Such a leader's own entries show nothing and /proc readdir lists
/// none of its threads, yet the threads keep its working directory,
/// descriptors and executable: the process is live for slot use, so
/// each thread is read in its place at /proc/PID/task/TID. A leader
/// that still runs, or a group that is gone, has none. A thread
/// listing that cannot be read refuses, as in the Python census.
fn surviving_threads(proc_root: &Path, pid: i64) -> Result<Vec<(i64, u64)>> {
    let base = proc_root.join(pid.to_string());
    match process_stat(&base) {
        Some((_start, state)) if is_terminal_state(state) => {}
        _ => return Ok(Vec::new()),
    }
    let task = base.join("task");
    let entries = match std::fs::read_dir(&task) {
        Ok(entries) => entries,
        Err(error) if matches!(error.raw_os_error(), Some(2 | 3)) => return Ok(Vec::new()),
        Err(error) => {
            return Err(format!(
                "process use is indeterminate because {} failed: {error}",
                task.display()
            ));
        }
    };
    let mut threads = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|error| {
            format!(
                "process use is indeterminate because {} failed: {error}",
                task.display()
            )
        })?;
        let Some(tid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<i64>().ok())
        else {
            continue;
        };
        if tid == pid {
            continue;
        }
        if let Some((start, state)) = process_stat(&entry.path()) {
            if !is_terminal_state(state) {
                threads.push((tid, start));
            }
        }
    }
    Ok(threads)
}

fn list_proc(proc_root: &Path) -> Result<Vec<String>> {
    let entries = std::fs::read_dir(proc_root).map_err(|error| {
        format!(
            "process use is indeterminate because {} failed: {error}",
            proc_root.display()
        )
    })?;
    let mut names: Vec<String> = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|error| {
            format!(
                "process use is indeterminate because {} failed: {error}",
                proc_root.display()
            )
        })?;
        names.push(entry.file_name().to_string_lossy().into_owned());
    }
    Ok(names)
}

/// Read one process (or a surviving thread of `leader`). Every process
/// one snapshot reads shares its `wait`, so their exits share one
/// deadline (#1174).
fn read_process_links(
    proc_root: &Path,
    pid: i64,
    leader: Option<i64>,
    wait: &proc_reads::ExitWait,
) -> ProcessLinks {
    let base = match leader {
        None => proc_root.join(pid.to_string()),
        Some(leader) => proc_root
            .join(leader.to_string())
            .join("task")
            .join(pid.to_string()),
    };
    let holder = ProcessLinks {
        pid,
        leader,
        links: Vec::new(),
    }
    .holder();
    let mut reader = EntryReader::new(&holder, &base, wait);
    let mut links: Vec<(&'static str, LinkObservation)> = Vec::new();
    for (label, link) in [
        ("working directory", base.join("cwd")),
        ("root directory", base.join("root")),
        ("executable", base.join("exe")),
    ] {
        links.push((label, observe_link(&link, &mut reader)));
    }
    let fd_dir = base.join("fd");
    match proc_reads::read_dir(&fd_dir) {
        Ok(fds) => {
            for fd in fds.flatten() {
                links.push(("descriptor", observe_link(&fd.path(), &mut reader)));
            }
        }
        Err(error) if proc_reads::is_gone(&error) => reader.gone.push((fd_dir, error)),
        Err(error) if matches!(error.raw_os_error(), Some(1 | 13)) => {
            links.push(("descriptor", reader.unreadable(&fd_dir, error)));
        }
        Err(_) => {}
    }
    // Mapped files, as the Python census reads them (#1174
    // rust-remove-census-root-maps): a file mapped from the slot, even one
    // deleted since or whose descriptor was closed, uses it.
    let maps_path = base.join("maps");
    match proc_reads::read_bytes(&maps_path) {
        Ok(maps) => {
            for mapped in mapped_paths(&maps) {
                links.push(("mapping", LinkObservation::Target(mapped)));
            }
        }
        Err(error) if proc_reads::is_gone(&error) => reader.gone.push((maps_path, error)),
        Err(error) if matches!(error.raw_os_error(), Some(1 | 13)) => {
            links.push(("mapping", reader.unreadable(&maps_path, error)));
        }
        Err(error) => links.push((
            "mapping",
            LinkObservation::Undecided {
                error: format!(
                    "process use is indeterminate because {} cannot be read: {error}",
                    maps_path.display()
                ),
                device: None,
            },
        )),
    }
    let gone = std::mem::take(&mut reader.gone);
    let process = ProcessLinks { pid, leader, links };
    proc_reads::note_process_gone(&holder, &base, &gone);
    process
}

/// The distinct absolute file paths in one /proc/PID/maps table, each
/// without the kernel's " (deleted)" suffix. A line has five fields and
/// then the path, which may hold spaces; split as the Python census does.
fn mapped_paths(maps: &[u8]) -> std::collections::BTreeSet<PathBuf> {
    use std::os::unix::ffi::OsStrExt as _;
    let mut paths = std::collections::BTreeSet::new();
    for line in maps.split(|byte| *byte == b'\n') {
        let mut rest = line;
        let mut fields = 0;
        while fields < 5 {
            let start = rest
                .iter()
                .position(|byte| !byte.is_ascii_whitespace())
                .unwrap_or(rest.len());
            rest = &rest[start..];
            let end = rest
                .iter()
                .position(u8::is_ascii_whitespace)
                .unwrap_or(rest.len());
            if end == 0 {
                break;
            }
            rest = &rest[end..];
            fields += 1;
        }
        let start = rest
            .iter()
            .position(|byte| !byte.is_ascii_whitespace())
            .unwrap_or(rest.len());
        let path = rest[start..].trim_ascii_end();
        if fields < 5 || !path.starts_with(b"/") {
            continue;
        }
        let path = path.strip_suffix(b" (deleted)").unwrap_or(path);
        paths.insert(PathBuf::from(std::ffi::OsStr::from_bytes(path)));
    }
    paths
}

/// What one snapshot has read so far, across its listings of /proc.
struct SnapshotReads<'a> {
    proc_root: &'a Path,
    targets: &'a [PathBuf],
    exit_wait: proc_reads::ExitWait,
    devices: Vec<Option<u64>>,
    settled: Vec<bool>,
    read: std::collections::HashMap<i64, u64>,
    allowed_shell: Option<AllowedShell>,
    processes: Vec<ProcessLinks>,
    unsettling: Vec<i64>,
    added: usize,
}

impl SnapshotReads<'_> {
    /// Keep `process`, read as generation `start`, settling each target
    /// it is the first seen to use (or that it may use).
    fn admit(&mut self, process: ProcessLinks, start: u64) {
        for (index, target) in self.targets.iter().enumerate() {
            let Some(device) = self.devices[index] else {
                continue;
            };
            if self.settled[index] {
                continue;
            }
            let uses = process.links.iter().any(|(_label, observation)| {
                observation_points_into(observation, target, device).unwrap_or(true)
            });
            if uses {
                self.settled[index] = true;
                self.unsettling.push(process.pid);
            }
        }
        self.processes.retain(|known| known.pid != process.pid);
        self.read.insert(process.pid, start);
        self.processes.push(process);
        self.added += 1;
    }

    /// Read one generation and keep it, dropping the allowed shell's
    /// working directory when this read provably is that shell.
    ///
    /// The proof has to live here, where the generation is still
    /// known: the listing read `start` for this pid, the links were
    /// read next, and `allowed_shell_is_live_at` then re-proves the
    /// whole recorded generation -- boot, start ticks in a live
    /// state, and the shell image's device and inode -- so a pid
    /// some other process reused can never earn the exemption. Only
    /// the working directory drops, because a boxed pane shell sits
    /// in its slot by construction; its root, executable,
    /// descriptors and mappings still count, and its children are
    /// other pids that count whole. A shell that exited or changed
    /// earns nothing, and the process is judged normally. Surviving
    /// threads never qualify: the recorded shell is a thread-group
    /// leader, and a terminal leader can't pass the live proof.
    fn admit_read(&mut self, pid: i64, leader: Option<i64>, start: u64) {
        let mut process = read_process_links(self.proc_root, pid, leader, &self.exit_wait);
        if leader.is_none() {
            if let Some(shell) = &self.allowed_shell {
                if pid == shell.pid
                    && i64::try_from(start).ok() == Some(shell.start_ticks)
                    && allowed_shell_is_live_at(self.proc_root, shell)
                {
                    for (label, observation) in &mut process.links {
                        if *label == "working directory" {
                            *observation = LinkObservation::NoEvidence;
                        }
                    }
                }
            }
        }
        self.admit(process, start);
    }

    /// Read every surviving thread of `leader` not read yet.
    ///
    /// A thread that executes a new program takes over the leader's
    /// PID and start time, and its own ID vanishes: a thread listed
    /// here and then read after its execve shows nothing. So once the
    /// threads are read, a leader that runs again is read too, in this
    /// listing, unless that generation was already read while it ran
    /// (that read showed what the group then shared). The check costs
    /// one stat read, and also catches an execve that came before the
    /// thread listing (#1102).
    fn admit_threads(&mut self, leader: i64) -> Result<()> {
        for (tid, start) in surviving_threads(self.proc_root, leader)? {
            if self.read.get(&tid) == Some(&start) {
                continue;
            }
            self.admit_read(tid, Some(leader), start);
        }
        let base = self.proc_root.join(leader.to_string());
        if let Some((start, state)) = process_stat(&base) {
            if !is_terminal_state(state) && self.read.get(&leader) != Some(&start) {
                self.admit_read(leader, None, start);
            }
        }
        Ok(())
    }
}

/// Capture one shared process snapshot for `targets`, excluding this
/// process's ancestry and the coordinator. Enumeration failure stays
/// fail-closed.
///
/// One semantics with the Python census (#1102): a process that exits
/// while it is read cannot be using a target, so its missing entries
/// are skipped; a process that appears after a listing must still be
/// seen. After reading every listed process generation (PID and start
/// time) the snapshot lists /proc again and reads each generation it
/// has not read yet. A listing that adds no generation closes the
/// snapshot; otherwise a listing is proven when none of its new
/// generations uses, or may use, a target no earlier generation was
/// already seen using, and two proven listings in a row close it. Unrelated births on a busy host therefore do not keep it
/// open. Exhausting SNAPSHOT_LISTING_ROUNDS refuses. A thread-group
/// leader that exited while its threads still run is live: each
/// surviving thread is read in its place (`surviving_threads`), both
/// when a listing finds the leader already exited and when it exits
/// while it is read (#1102 part 2).
pub(crate) fn capture_process_snapshot(
    coordinator_pid: i64,
    targets: &[PathBuf],
) -> Result<ProcessSnapshot> {
    capture_process_snapshot_at(Path::new("/proc"), coordinator_pid, targets)
}

/// One snapshot over `proc_root` instead of the host `/proc`; a test seam
/// so a census test lists only its own fixture processes and can never
/// trip over an unrelated host process mid-exit (#1249).
pub(crate) fn capture_process_snapshot_at(
    proc_root: &Path,
    coordinator_pid: i64,
    targets: &[PathBuf],
) -> Result<ProcessSnapshot> {
    capture_snapshot(proc_root, coordinator_pid, targets, false, None)
}

/// Recycle's census: as `capture_process_snapshot`, and the one pane
/// shell generation the caller recorded doesn't use a target by
/// sitting in it (see `SnapshotReads::admit_read`).
pub(crate) fn capture_process_snapshot_exempting(
    coordinator_pid: i64,
    targets: &[PathBuf],
    allowed_shell: Option<&AllowedShell>,
) -> Result<ProcessSnapshot> {
    capture_snapshot(
        Path::new("/proc"),
        coordinator_pid,
        targets,
        false,
        allowed_shell,
    )
}

/// [`capture_process_snapshot_exempting`] over `proc_root`, for tests.
#[cfg(test)]
pub(crate) fn capture_process_snapshot_exempting_at(
    proc_root: &Path,
    coordinator_pid: i64,
    targets: &[PathBuf],
    allowed_shell: Option<&AllowedShell>,
) -> Result<ProcessSnapshot> {
    capture_snapshot(proc_root, coordinator_pid, targets, false, allowed_shell)
}

/// The audit's census: as `capture_process_snapshot`, and it also skips the
/// audit's own descendants (#2464). The audit captures one shared census
/// for every row; with `--jobs N` a sibling row's git command can be
/// working in its slot at that moment, and it is the audit's own child, not
/// a running agent.
pub(crate) fn capture_audit_snapshot(
    coordinator_pid: i64,
    targets: &[PathBuf],
) -> Result<ProcessSnapshot> {
    capture_audit_snapshot_at(Path::new("/proc"), coordinator_pid, targets)
}

pub(crate) fn capture_audit_snapshot_at(
    proc_root: &Path,
    coordinator_pid: i64,
    targets: &[PathBuf],
) -> Result<ProcessSnapshot> {
    capture_snapshot(proc_root, coordinator_pid, targets, true, None)
}

/// Test seam (#2464): `WRKSLOTS_TEST_CENSUS_OWN_CHILD_CWD` names a directory
/// in which a child of the census's own process works while the snapshot is
/// taken, as a pooled audit's sibling git command does. The child ends when
/// the snapshot does, on every return path.
struct OwnChildSeam(Option<std::process::Child>);

impl OwnChildSeam {
    fn start() -> Self {
        Self(
            std::env::var_os("WRKSLOTS_TEST_CENSUS_OWN_CHILD_CWD").and_then(|dir| {
                std::process::Command::new("sleep")
                    .arg("3600")
                    .current_dir(dir)
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .spawn()
                    .ok()
            }),
        )
    }
}

impl Drop for OwnChildSeam {
    fn drop(&mut self) {
        if let Some(child) = self.0.as_mut() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn capture_snapshot(
    proc_root: &Path,
    coordinator_pid: i64,
    targets: &[PathBuf],
    skip_own_descendants: bool,
    allowed_shell: Option<&AllowedShell>,
) -> Result<ProcessSnapshot> {
    use std::os::unix::fs::MetadataExt as _;
    let _own_child_seam = OwnChildSeam::start();
    let ignored = own_ancestry();
    // A target that cannot be inspected is judged (and refused) by
    // assert_slot_unused_snapshot; here it can settle nothing.
    let devices: Vec<Option<u64>> = targets
        .iter()
        .map(|target| {
            std::fs::metadata(target)
                .ok()
                .map(|metadata| metadata.dev())
        })
        .collect();
    let mut reads = SnapshotReads {
        proc_root,
        targets,
        exit_wait: proc_reads::ExitWait::new(),
        devices,
        settled: vec![false; targets.len()],
        read: std::collections::HashMap::new(),
        allowed_shell: allowed_shell.cloned(),
        processes: Vec::new(),
        unsettling: Vec::new(),
        added: 0,
    };
    let mut proven_rounds = 0;
    for round in 0..SNAPSHOT_LISTING_ROUNDS {
        let names = list_proc(proc_root)?;
        if round == 0 {
            // Test seam (#1084, #1102 wrkslots-census-churn-tolerant): the
            // forced-churn differential makes a listed process vanish and a
            // new one appear between the listing and the reads.
            if let Some(command) = std::env::var_os("WRKSLOTS_TEST_CENSUS_CHURN") {
                let _ = std::process::Command::new("/bin/sh")
                    .arg("-c")
                    .arg(command)
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .status();
            }
        }
        reads.unsettling.clear();
        reads.added = 0;
        let descendants = if skip_own_descendants {
            own_descendants(proc_root, &names, std::process::id() as i64)
        } else {
            BTreeSet::new()
        };
        for name in names {
            let Ok(pid) = name.parse::<i64>() else {
                continue;
            };
            if ignored.contains(&pid) || descendants.contains(&pid) || pid == coordinator_pid {
                continue;
            }
            let base = proc_root.join(pid.to_string());
            let Some((start, state)) = process_stat(&base) else {
                continue;
            };
            if is_terminal_state(state) {
                // A leader that exited while its threads still run is
                // followed through them, however it was read before.
                reads.admit_threads(pid)?;
                continue;
            }
            if reads.read.get(&pid) == Some(&start) {
                continue;
            }
            reads.admit_read(pid, None, start);
            // A leader that exited while it was read showed nothing; its
            // threads still hold what it held, so they are read now, in
            // this listing, not left to one that may never come.
            reads.admit_threads(pid)?;
        }
        if round > 0 && reads.added == 0 {
            // Nothing appeared since the last listing: every later birth
            // descends from a generation already read.
            return Ok(ProcessSnapshot {
                processes: reads.processes,
            });
        }
        if reads.unsettling.is_empty() {
            proven_rounds += 1;
            if proven_rounds >= 2 {
                return Ok(ProcessSnapshot {
                    processes: reads.processes,
                });
            }
        } else {
            proven_rounds = 0;
        }
    }
    let mut unsettling = reads.unsettling;
    unsettling.sort_unstable();
    unsettling.dedup();
    let (pid_clause, next_step) = if unsettling.is_empty() {
        (
            String::new(),
            "retry the remove when fewer processes are starting",
        )
    } else {
        (
            format!(
                " (most recently PIDs {})",
                unsettling
                    .iter()
                    .map(i64::to_string)
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            "check whether the listed PIDs still use a target (they may have exited or been reused), then retry the remove",
        )
    };
    Err(format!(
        "process use is indeterminate because the process snapshot did not close within {SNAPSHOT_LISTING_ROUNDS} listings of /proc{pid_clause}; targets: {}; failure: census not closed; next step: {next_step}",
        targets
            .iter()
            .map(|target| target.display().to_string())
            .collect::<Vec<_>>()
            .join(", ")
    ))
}

impl ProcessSnapshot {
    /// Assert no captured process link names or lives under any
    /// of `paths` (textual, for paths a device check cannot
    /// inspect, such as an excluded payload behind a sealed guard).
    pub(crate) fn assert_unused_paths(&self, paths: &[PathBuf]) -> Result<()> {
        for process in &self.processes {
            for (label, observation) in &process.links {
                if let LinkObservation::Target(target) = observation {
                    if paths
                        .iter()
                        .any(|path| target == path || target.starts_with(path))
                    {
                        return Err(format!(
                            "live {} uses slot {} ({label}); stop it and retry",
                            process.holder(),
                            target.display()
                        ));
                    }
                }
            }
        }
        Ok(())
    }
}

/// Assert no process in `snapshot` uses `slot_path`.
pub(crate) fn assert_slot_unused_snapshot(
    snapshot: &ProcessSnapshot,
    slot_path: &Path,
    ignore_invoking_ancestry: bool,
) -> Result<()> {
    let cwd = std::env::current_dir()
        .map_err(|error| format!("cannot establish the current working directory: {error}"))?;
    let cwd = cwd.canonicalize().unwrap_or(cwd);
    // An owner-invoked removal launches from inside the slot's own
    // lineage: its cwd there is the remover, not a foreign use
    // (the snapshot already excludes the invoking ancestry).
    if !ignore_invoking_ancestry && (cwd == slot_path || cwd.starts_with(slot_path)) {
        return Err(format!(
            "the wrkslots process is running from inside slot {}; change directory and retry",
            slot_path.display()
        ));
    }
    let slot_device = {
        use std::os::unix::fs::MetadataExt as _;
        std::fs::metadata(slot_path)
            .map(|metadata| metadata.dev())
            .map_err(|error| {
                format!(
                    "process use is indeterminate because the slot cannot be inspected: {}: {error}",
                    slot_path.display()
                )
            })?
    };
    for process in &snapshot.processes {
        let mut via: Option<String> = None;
        for (label, observation) in &process.links {
            if observation_points_into(observation, slot_path, slot_device)? {
                via = Some(label.to_string());
                break;
            }
        }
        if let Some(via) = via {
            return Err(format!(
                "live {} uses slot {} ({via}); stop it and retry",
                process.holder(),
                slot_path.display()
            ));
        }
    }
    Ok(())
}

pub(crate) fn assert_slot_unused(
    slot_path: &Path,
    coordinator_pid: i64,
    ignore_invoking_ancestry: bool,
) -> Result<()> {
    let snapshot = capture_process_snapshot(coordinator_pid, &[slot_path.to_path_buf()])?;
    assert_slot_unused_snapshot(&snapshot, slot_path, ignore_invoking_ancestry)
}

/// [`assert_slot_unused`] with recycle's allowed pane shell.
pub(crate) fn assert_slot_unused_exempting(
    slot_path: &Path,
    coordinator_pid: i64,
    ignore_invoking_ancestry: bool,
    allowed_shell: Option<&AllowedShell>,
) -> Result<()> {
    let snapshot = capture_process_snapshot_exempting(
        coordinator_pid,
        &[slot_path.to_path_buf()],
        allowed_shell,
    )?;
    assert_slot_unused_snapshot(&snapshot, slot_path, ignore_invoking_ancestry)
}

/// Make a fenced tree's own directories deletable before removal
/// (#1598), as Python's `_make_removal_tree_writable`.  Build output
/// and module caches leave mode-0555 directories that
/// `git worktree remove --force` cannot empty, after it has already
/// deleted the registration.  Only owner write and execute are
/// added, only to directories this user owns, and only on the fenced
/// root's own mount.  There is no entry cap: deleting the tree is
/// already linear in it.
fn make_removal_tree_writable(root: &Path) -> Result<()> {
    use std::os::unix::io::AsRawFd as _;
    make_removal_tree_writable_with(root, &|dir, _path| {
        crate::audit_state::fd_mount_id(dir.as_raw_fd())
    })
}

fn make_removal_tree_writable_with(
    root: &Path,
    mount_id_of: &dyn Fn(&std::fs::File, &Path) -> Option<i64>,
) -> Result<()> {
    let dir = rustix::fs::open(
        root,
        rustix::fs::OFlags::RDONLY
            | rustix::fs::OFlags::DIRECTORY
            | rustix::fs::OFlags::NOFOLLOW
            | rustix::fs::OFlags::CLOEXEC,
        rustix::fs::Mode::empty(),
    )
    .map(std::fs::File::from)
    .map_err(|error| format!("cannot safely open fenced slot {}: {error}", root.display()))?;
    let metadata = rustix::fs::fstat(&dir)
        .map_err(|error| format!("cannot inspect fenced slot {}: {error}", root.display()))?;
    let mount_id = mount_id_of(&dir, root).ok_or_else(|| {
        format!(
            "cannot determine mount identity for {}: mnt_id is absent",
            root.display()
        )
    })?;
    make_open_directory_writable(&dir, metadata.st_dev, mount_id, root, mount_id_of)
}

/// Add owner write and execute beneath one open directory, on one
/// mount.  The mount identity is checked before this directory is
/// changed, each child is opened `O_NOFOLLOW` from its checked
/// parent, and symlinks are never followed.  Names stay `OsString`,
/// so non-UTF8 entries keep their exact bytes.  A directory another
/// user owns is never chmodded, and one that cannot even be opened
/// is left to the deletion's own refusal.
fn make_open_directory_writable(
    dir: &std::fs::File,
    device: u64,
    mount_id: i64,
    path: &Path,
    mount_id_of: &dyn Fn(&std::fs::File, &Path) -> Option<i64>,
) -> Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    use std::os::unix::io::AsRawFd as _;

    let metadata = rustix::fs::fstat(dir)
        .map_err(|error| format!("cannot inspect removal tree {}: {error}", path.display()))?;
    let observed = mount_id_of(dir, path).ok_or_else(|| {
        format!(
            "cannot determine mount identity for {}: mnt_id is absent",
            path.display()
        )
    })?;
    if metadata.st_dev != device || observed != mount_id {
        return Err(format!(
            "refusing to make {} writable: it is on another mount",
            path.display()
        ));
    }
    if metadata.st_uid == rustix::process::geteuid().as_raw() && metadata.st_mode & 0o300 != 0o300 {
        dir.set_permissions(std::fs::Permissions::from_mode(
            (metadata.st_mode & 0o7777) | 0o300,
        ))
        .map_err(|error| {
            format!(
                "cannot make removal directory writable: {}: {error}",
                path.display()
            )
        })?;
    }
    let listing =
        std::fs::read_dir(format!("/proc/self/fd/{}", dir.as_raw_fd())).map_err(|error| {
            format!(
                "cannot enumerate removal tree directory {}: {error}",
                path.display()
            )
        })?;
    let mut names: Vec<std::ffi::OsString> = Vec::new();
    for entry in listing {
        names.push(
            entry
                .map_err(|error| {
                    format!(
                        "cannot enumerate removal tree directory {}: {error}",
                        path.display()
                    )
                })?
                .file_name(),
        );
    }
    names.sort();
    for name in names {
        let child_path = path.join(&name);
        let child =
            rustix::fs::statat(dir, name.as_os_str(), rustix::fs::AtFlags::SYMLINK_NOFOLLOW)
                .map_err(|error| {
                    format!(
                        "cannot inspect removal tree entry {}: {error}",
                        child_path.display()
                    )
                })?;
        if child.st_mode & 0o170000 != 0o040000 {
            continue;
        }
        let child_file = match crate::audit_state::open_dir_component(dir, name.as_os_str()) {
            Ok(file) => file,
            Err(_error) if child.st_uid != rustix::process::geteuid().as_raw() => continue,
            Err(error) => {
                return Err(format!(
                    "cannot safely open removal tree directory {}: {error}",
                    child_path.display()
                ))
            }
        };
        let opened = rustix::fs::fstat(&child_file).map_err(|error| {
            format!(
                "cannot inspect removal tree entry {}: {error}",
                child_path.display()
            )
        })?;
        if (opened.st_dev, opened.st_ino) != (child.st_dev, child.st_ino) {
            return Err(format!(
                "removal tree directory changed while opening it: {}",
                child_path.display()
            ));
        }
        make_open_directory_writable(&child_file, device, mount_id, &child_path, mount_id_of)?;
    }
    Ok(())
}

fn repair_registration(repository: &Path, checkout_path: &Path) -> Result<()> {
    let git_file = checkout_path.join(".git");
    let metadata = std::fs::symlink_metadata(&git_file).map_err(|error| {
        format!(
            "checkout has no safe .git file to repair: {}: {error}",
            git_file.display()
        )
    })?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(format!(
            "checkout has no safe .git file to repair: {}",
            git_file.display()
        ));
    }
    let raw = std::fs::read_to_string(&git_file).map_err(|error| {
        format!(
            "cannot read checkout .git file {}: {error}",
            git_file.display()
        )
    })?;
    let line = raw.strip_suffix('\n').unwrap_or(&raw);
    let Some(named) = line.strip_prefix("gitdir: ") else {
        return Err(format!(
            "checkout has an invalid .git file: {}",
            git_file.display()
        ));
    };
    if line.contains('\n') || line.contains('\0') {
        return Err(format!(
            "checkout has an invalid .git file: {}",
            git_file.display()
        ));
    }
    let named_path = PathBuf::from(named);
    let admin = if named_path.is_absolute() {
        named_path
    } else {
        checkout_path.join(&named_path)
    };
    let admin = admin.canonicalize().map_err(|error| {
        format!(
            "checkout .git file names an unavailable Git directory: {}: {error}",
            git_file.display()
        )
    })?;
    let common_out = git(
        repository,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )?;
    let common = PathBuf::from(common_out.trim());
    let common = if common.is_absolute() {
        common
    } else {
        repository.join(&common)
    };
    let common = common.canonicalize().unwrap_or(common);
    if admin.parent() != Some(common.join("worktrees").as_path()) || !admin.is_dir() {
        return Err(format!(
            "checkout .git file {} names {}, which is not a linked-worktree directory of {}; refusing to repair it",
            git_file.display(),
            admin.display(),
            repository.display()
        ));
    }
    let commondir = admin.join("commondir");
    if commondir.exists() || commondir.is_symlink() {
        let named_common = std::fs::read_to_string(&commondir)
            .map_err(|error| format!("cannot read linked-worktree commondir: {error}"))?;
        let resolved = admin
            .join(named_common.trim())
            .canonicalize()
            .unwrap_or_default();
        if resolved != common {
            return Err(format!(
                "linked-worktree directory {} belongs to another repository; refusing to repair it",
                admin.display()
            ));
        }
    }
    let desired = format!(
        "{}\n",
        git_file
            .canonicalize()
            .map(|path| path.to_string_lossy().into_owned())
            .unwrap_or_else(|_| git_file.to_string_lossy().into_owned())
    );
    let link = admin.join("gitdir");
    if link.is_symlink() {
        return Err(format!(
            "linked-worktree gitdir is a symlink; refusing to repair it: {}",
            link.display()
        ));
    }
    let current = std::fs::read_to_string(&link).unwrap_or_default();
    if current != desired {
        // Atomic replace beside the destination; never write through
        // a symlink or truncate the existing file in place.
        let temporary = admin.join(format!(".gitdir.wrkslots-{}", operation_id()?));
        std::fs::write(&temporary, &desired)
            .map_err(|error| format!("cannot repair linked-worktree gitdir: {error}"))?;
        if let Err(error) = std::fs::rename(&temporary, &link) {
            let _ = std::fs::remove_file(&temporary);
            return Err(format!("cannot repair linked-worktree gitdir: {error}"));
        }
    }
    let listing = git(repository, &["worktree", "list", "--porcelain", "-z"])?;
    let absolute = checkout_path
        .canonicalize()
        .unwrap_or_else(|_| checkout_path.to_path_buf());
    if !crate::git_storage_state::parse_worktree_list_z(listing.as_bytes())
        .iter()
        .any(|record| {
            crate::git_storage_state::worktree_record_path(record)
                .is_some_and(|path| path == absolute || path == checkout_path)
        })
    {
        return Err(format!(
            "Git did not repair worktree registration for {}",
            checkout_path.display()
        ));
    }
    Ok(())
}

fn salvage_checkout(cfg: &Cfg, checkout: &Value, repository: &Path) -> Result<Value> {
    // Salvage safety: the reclaim identity checks plus graft/shallow
    // and index-flag checks, then publication = the HEAD is contained
    // in at least one remote ref after a scratch-namespace fetch.
    // Unlike finish, salvage needs neither landed-ref ancestry nor
    // an ignored-file-free status (the gate judged ignored files
    // outside the caches separately, without --ignored).
    let name = checkout
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let updated = reclaim_checkout(cfg, checkout, repository)?;
    let raw_path = checkout
        .get("path")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let path = cfg.root.join(raw_path);
    let common_out = git(&path, &["rev-parse", "--git-common-dir"])?;
    let common = {
        let raw = common_out.trim();
        if Path::new(raw).is_absolute() {
            PathBuf::from(raw)
        } else {
            path.join(raw)
        }
    };
    for marker in ["info/grafts", "shallow"] {
        let candidate = common.join(marker);
        if candidate.exists() || candidate.is_symlink() {
            return Err(format!(
                "checkout {name} uses graft or shallow history: {}",
                candidate.display()
            ));
        }
    }
    // One `-v` listing answers both questions (#1284, as in the oracle).
    let listed = git(&path, &["ls-files", "-v"])?;
    if listed.lines().any(|line| {
        line.chars()
            .next()
            .is_some_and(|ch| ch.is_ascii_lowercase())
    }) {
        return Err(format!("checkout {name} has assume-unchanged index state"));
    }
    if listed.lines().any(|line| line.starts_with("S ")) {
        return Err(format!("checkout {name} has skip-worktree index state"));
    }
    let head = updated
        .get("head")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let remote = checkout
        .get("remote")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let landed_ref = checkout
        .get("landed_ref")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let (authority_sha, url) = remote_authority(&path, &remote)?;
    if crate::finish_write::proof_for_url_digest(&authority_sha)?.is_none() {
        fetch_remote(
            &path,
            &remote,
            &landed_ref,
            &url,
            cfg.ssh_command(&remote).as_deref(),
        )?;
        let (after_sha, _after_url) = remote_authority(&path, &remote)?;
        if after_sha != authority_sha {
            return Err(format!(
                "remote {remote:?} changed after authority was captured; preserve the checkout and restore its recorded remote"
            ));
        }
    }
    let remote_refs: Vec<String> =
        crate::finish_write::remote_refs_containing(&path, &remote, &head)?;
    if remote_refs.is_empty() {
        return Err(format!(
            "checkout {name} HEAD {head} is not contained in any {remote} ref"
        ));
    }
    let mut result = updated;
    if let Some(object) = result.as_object_mut() {
        object.insert("containing_remote_refs".to_string(), json!(remote_refs));
    }
    Ok(result)
}

/// Whether `git submodule status` output names an initialized submodule. A line starting with
/// `-` names a submodule with no checked-out worktree, as the Python edition's
/// `submodule foreach` (initialized only) also treats it. That alone does not prove
/// nothing can be lost: a deinitialized submodule keeps its module repository
/// under `modules/<name>` (#1878), so callers must also check
/// `retained_module_store_names` before treating a `-` line as empty.
fn has_initialized_submodule(status: &str) -> bool {
    status
        .lines()
        .any(|line| !line.trim().is_empty() && !line.starts_with('-'))
}

/// Whether `git submodule status` output names a submodule with no worktree.
fn has_uninitialized_submodule(status: &str) -> bool {
    status.lines().any(|line| line.starts_with('-'))
}

/// Names of module repositories retained under one `modules/` directory.
///
/// A retained repository (a `HEAD` file beside an `objects/` directory) can
/// hold private history even when its worktree was deinitialized (#1878).
/// A submodule that was never initialized has no such repository.
fn retained_module_store_names(modules_root: &Path) -> Vec<String> {
    let mut names = Vec::new();
    let Ok(entries) = std::fs::read_dir(modules_root) else {
        return names;
    };
    for entry in entries.flatten() {
        let store = entry.path();
        if store.join("HEAD").is_file() && store.join("objects").is_dir() {
            names.push(entry.file_name().to_string_lossy().into_owned());
        }
    }
    names.sort();
    names
}

/// Retained module repositories of one checkout with no populated worktree.
fn uninitialized_module_stores(checkout_path: &Path, status: &str) -> Vec<String> {
    if !has_uninitialized_submodule(status) {
        return Vec::new();
    }
    let Ok(git_directory) = git(checkout_path, &["rev-parse", "--absolute-git-dir"]) else {
        return Vec::new();
    };
    retained_module_store_names(&Path::new(git_directory.trim()).join("modules"))
}

/// Expand the configured cache globs inside one checkout and judge
/// what removal would reach, failing closed where the oracle's full
/// nested-repository judging has no Rust counterpart yet: a cache
/// path that is (or sits under) a symlink or another mount refuses,
/// and a nested `.git` inside a cache refuses. Ordinary cache
/// contents are regenerable and need no judging.
fn judge_cache_directories(checkout_path: &Path, globs: &[String]) -> Result<()> {
    use std::os::unix::fs::MetadataExt as _;
    let patterns: Vec<Vec<String>> = globs
        .iter()
        .map(|pattern| crate::finish_write::glob_parts(pattern))
        .collect();
    let checkout_device = std::fs::metadata(checkout_path)
        .map(|meta| meta.dev())
        .unwrap_or(0);
    // Collect every directory in the checkout (never descending into
    // the checkout's own .git), then keep those a glob names.
    let mut directories: Vec<PathBuf> = Vec::new();
    let mut pending: Vec<PathBuf> = vec![checkout_path.to_path_buf()];
    while let Some(directory) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&directory) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let file_type = match entry.file_type() {
                Ok(kind) => kind,
                Err(_) => continue,
            };
            if file_type.is_symlink() || !file_type.is_dir() {
                continue;
            }
            if directory == checkout_path && entry.file_name() == ".git" {
                continue;
            }
            directories.push(path.clone());
            pending.push(path);
        }
    }
    for candidate in &directories {
        let relative = candidate
            .strip_prefix(checkout_path)
            .unwrap_or(candidate.as_path());
        let parts: Vec<String> = relative
            .components()
            .map(|part| part.as_os_str().to_string_lossy().into_owned())
            .collect();
        if !patterns
            .iter()
            .any(|pattern| crate::finish_write::glob_parts_match(pattern, &parts))
        {
            continue;
        }
        // No symlink component between the checkout root and the
        // cache, and the cache stays on the checkout's device.
        let mut cursor = checkout_path.to_path_buf();
        for part in &parts {
            cursor.push(part);
            let meta = std::fs::symlink_metadata(&cursor).map_err(|error| {
                format!("cannot inspect cache path {}: {error}", cursor.display())
            })?;
            if meta.file_type().is_symlink() {
                return Err(format!(
                    "configured cache path is a symlink: {}",
                    cursor.display()
                ));
            }
            if meta.dev() != checkout_device {
                return Err(format!(
                    "configured cache path crosses a mount: {}",
                    cursor.display()
                ));
            }
        }
        // A nested Git repository inside the cache needs the oracle's
        // judging (disposable evidence or salvage), not deletion.
        let mut pending: Vec<PathBuf> = vec![candidate.clone()];
        while let Some(directory) = pending.pop() {
            let Ok(entries) = std::fs::read_dir(&directory) else {
                continue;
            };
            for entry in entries.flatten() {
                if entry.file_name() == ".git" {
                    return Err(format!(
                        "cache {} contains nested Git repository at {}; nested-repository judging stays with the Python edition for now",
                        candidate.display(),
                        entry.path().display()
                    ));
                }
                let file_type = match entry.file_type() {
                    Ok(kind) => kind,
                    Err(_) => continue,
                };
                if file_type.is_dir() && !file_type.is_symlink() {
                    pending.push(entry.path());
                }
            }
        }
    }
    Ok(())
}

/// What removal does with ignored files outside the caches (#1302),
/// mirroring the Python edition's ``_IgnoredMode``.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum IgnoredMode {
    Refuse,
    Archive,
    Discard,
}

/// One gitignored regular file or symlink removal would otherwise lose.
#[derive(Clone)]
pub(crate) struct IgnoredFile {
    pub(crate) path: String,
    pub(crate) size: u64,
    pub(crate) sha256: String,
    pub(crate) link_target: Option<String>,
    pub(crate) executable: bool,
}

pub(crate) struct IgnoredContext<'a> {
    pub(crate) machine: &'a str,
    pub(crate) slot: &'a str,
    pub(crate) generation: i64,
    pub(crate) archive_root: &'a Path,
}

pub(crate) const IGNORED_ARCHIVE_LIMIT_BYTES: u64 = 512 * 1024 * 1024;

/// Whether `path` holds a cargo fingerprint, in either layout: the
/// old `.fingerprint`, or cargo 1.100's
/// `build/<package>/<16hex>/fingerprint` (#3001
/// cargo-build-dir-layout), mirroring `_has_cargo_fingerprint`. A
/// fingerprint is required either way: this signature authorises
/// deleting a directory as a cache, so an `out` alone, a malformed
/// hash, or a symlinked layout directory never counts.
fn has_cargo_fingerprint(path: &Path) -> bool {
    let real_dir = |candidate: &Path| candidate.is_dir() && !candidate.is_symlink();
    if real_dir(&path.join(".fingerprint")) {
        return true;
    }
    let build = path.join("build");
    if !real_dir(&build) {
        return false;
    }
    let Ok(packages) = std::fs::read_dir(&build) else {
        return false;
    };
    packages.flatten().any(|package| {
        let package = package.path();
        real_dir(&package)
            && std::fs::read_dir(&package).is_ok_and(|units| {
                units.flatten().any(|unit| {
                    let unit = unit.path();
                    unit.file_name()
                        .and_then(|name| name.to_str())
                        .is_some_and(|name| {
                            name.len() == 16
                                && name.bytes().all(|byte| {
                                    byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)
                                })
                        })
                        && real_dir(&unit)
                        && real_dir(&unit.join("fingerprint"))
                })
            })
    })
}

pub(crate) fn is_cargo_target_dir(path: &Path) -> bool {
    // The Python edition's `_is_cargo_target_dir` (#1042).
    if path.join("CACHEDIR.TAG").is_file() && has_cargo_fingerprint(path) {
        return true;
    }
    let profiles = ["debug", "release", "dev", "test", "bench", "check", "doc"];
    let Ok(entries) = std::fs::read_dir(path) else {
        return false;
    };
    entries.flatten().any(|entry| {
        let child = entry.path();
        profiles.contains(&entry.file_name().to_string_lossy().as_ref())
            && child.is_dir()
            && !child.is_symlink()
            && has_cargo_fingerprint(&child)
    })
}

#[cfg(test)]
mod cargo_layout_tests {
    use super::*;

    #[test]
    fn cargo_target_signature_reads_both_layouts_and_no_weaker_shape() {
        // #3001 cargo-build-dir-layout: a fingerprint in either layout
        // counts; an out/ alone, a malformed hash, and a symlinked
        // layout directory never authorise deleting a cache.
        let base = std::env::temp_dir().join(format!(
            "wrkslots-cargo-layout-remove-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&base);
        let make = |relative: &str| {
            std::fs::create_dir_all(base.join(relative)).unwrap();
        };
        make("old/debug/.fingerprint");
        make("new/debug/build/tick-hub/0123456789abcdef/fingerprint");
        make("direct/build/tick-hub/0123456789abcdef/fingerprint");
        std::fs::write(base.join("direct/CACHEDIR.TAG"), "tag\n").unwrap();
        make("out-only/debug/build/tick-hub/0123456789abcdef/out");
        make("short/debug/build/tick-hub/0123456789abcde/fingerprint");
        make("upper/debug/build/tick-hub/0123456789ABCDEF/fingerprint");
        make("stray/debug/build");
        make("outside/0123456789abcdef/fingerprint");
        make("linked/debug/build/tick-hub");
        std::os::unix::fs::symlink(
            base.join("outside/0123456789abcdef"),
            base.join("linked/debug/build/tick-hub/0123456789abcdef"),
        )
        .unwrap();
        make("linked-old/debug");
        std::os::unix::fs::symlink(
            base.join("old/debug/.fingerprint"),
            base.join("linked-old/debug/.fingerprint"),
        )
        .unwrap();
        for name in ["old", "new", "direct"] {
            assert!(is_cargo_target_dir(&base.join(name)), "{name}");
        }
        for name in [
            "out-only",
            "short",
            "upper",
            "stray",
            "linked",
            "linked-old",
        ] {
            assert!(!is_cargo_target_dir(&base.join(name)), "{name}");
        }
        let _ = std::fs::remove_dir_all(&base);
    }
}

pub(crate) fn ignored_path_is_cache(
    config: &Value,
    checkout_name: &str,
    checkout_path: &Path,
    relative: &str,
    cargo_targets: &mut HashMap<String, bool>,
) -> bool {
    // The Python edition's `_ignored_path_is_cache`: the cache
    // definition `clean-caches` shares.
    if crate::finish_write::cache_globs_for(config, checkout_name)
        .iter()
        .any(|pattern| crate::finish_write::cache_glob_contains_path(pattern, relative))
    {
        return true;
    }
    let parts: Vec<&str> = relative
        .split('/')
        .filter(|part| !part.is_empty())
        .collect();
    let repo_policy_empty = config
        .get("repo_cache_globs")
        .and_then(Value::as_array)
        .is_some_and(|groups| groups.is_empty());
    if parts.first() == Some(&"target") && repo_policy_empty {
        return true;
    }
    for end in 1..parts.len() {
        let ancestor = parts[..end].join("/");
        let cached = *cargo_targets
            .entry(ancestor)
            .or_insert_with(|| is_cargo_target_dir(&checkout_path.join(parts[..end].join("/"))));
        if cached {
            return true;
        }
    }
    false
}

fn hash_regular_file(path: &Path, relative: &str, checkout_name: &str) -> Result<(String, u64)> {
    use std::io::Read as _;
    let mut file = std::fs::File::open(path).map_err(|error| {
        format!("cannot open gitignored file {relative} in checkout {checkout_name}: {error}")
    })?;
    let mut digest = Sha256::new();
    let mut size: u64 = 0;
    let mut buffer = [0u8; 1024 * 1024];
    loop {
        let read = file.read(&mut buffer).map_err(|error| {
            format!("cannot read gitignored file {relative} in checkout {checkout_name}: {error}")
        })?;
        if read == 0 {
            break;
        }
        digest.update(&buffer[..read]);
        size += read as u64;
    }
    Ok((format!("{:x}", digest.finalize()), size))
}

fn record_ignored_file(
    checkout_name: &str,
    checkout_path: &Path,
    relative: &str,
    found: &mut BTreeMap<String, IgnoredFile>,
) -> Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    let full = checkout_path.join(relative);
    let mut cursor = checkout_path.to_path_buf();
    let components: Vec<&str> = relative.split('/').collect();
    for part in &components[..components.len().saturating_sub(1)] {
        cursor.push(part);
        let metadata = std::fs::symlink_metadata(&cursor).map_err(|error| {
            format!(
                "cannot inspect gitignored path {relative} in checkout {checkout_name}: {error}"
            )
        })?;
        if metadata.file_type().is_symlink() {
            return Err(format!(
                "gitignored path crosses a symlink in checkout {checkout_name}: {relative}"
            ));
        }
    }
    let metadata = std::fs::symlink_metadata(&full).map_err(|error| {
        format!("cannot inspect gitignored path {relative} in checkout {checkout_name}: {error}")
    })?;
    if metadata.file_type().is_symlink() {
        let target = std::fs::read_link(&full).map_err(|error| {
            format!(
                "cannot read gitignored symlink {relative} in checkout {checkout_name}: {error}"
            )
        })?;
        let target_text = target.to_str().ok_or_else(|| {
            format!("gitignored symlink target is not valid UTF-8 in checkout {checkout_name}: {relative}")
        })?;
        found.insert(
            relative.to_string(),
            IgnoredFile {
                path: relative.to_string(),
                size: target_text.len() as u64,
                sha256: format!("{:x}", Sha256::digest(target_text.as_bytes())),
                link_target: Some(target_text.to_string()),
                executable: false,
            },
        );
        return Ok(());
    }
    if !metadata.is_file() {
        return Err(format!(
            "checkout {checkout_name} holds gitignored path {relative} that is not a regular file or symlink; remove it by hand before removal"
        ));
    }
    let (sha256, size) = hash_regular_file(&full, relative, checkout_name)?;
    found.insert(
        relative.to_string(),
        IgnoredFile {
            path: relative.to_string(),
            size,
            sha256,
            link_target: None,
            executable: metadata.permissions().mode() & 0o111 != 0,
        },
    );
    Ok(())
}

fn collect_ignored_directory(
    config: &Value,
    checkout_name: &str,
    checkout_path: &Path,
    relative: &str,
    cargo_targets: &mut HashMap<String, bool>,
    found: &mut BTreeMap<String, IgnoredFile>,
) -> Result<()> {
    let directory = checkout_path.join(relative);
    // A bare mirror or repository directory: its own Git checks judge
    // it; its object store is not ignored worktree files.
    if directory.join("HEAD").is_file()
        && directory.join("objects").is_dir()
        && directory.join("refs").is_dir()
    {
        return Ok(());
    }
    if crate::finish_write::is_dangling_gitlink(&directory) {
        // Not a repository (#1774): the gitfile itself is one more ignored
        // file, named in the evidence by its path, and the files beside it
        // are collected below like any other ignored files.
        record_ignored_file(
            checkout_name,
            checkout_path,
            &format!("{relative}/.git"),
            found,
        )?;
    } else if directory.join(".git").exists() || directory.join(".git").is_symlink() {
        return collect_ignored_files(
            config,
            checkout_name,
            checkout_path,
            &directory,
            &format!("{relative}/"),
            cargo_targets,
            found,
        );
    }
    let mut entries: Vec<_> = std::fs::read_dir(&directory)
        .map_err(|error| {
            format!(
                "cannot read gitignored directory {relative} in checkout {checkout_name}: {error}"
            )
        })?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|error| {
            format!(
                "cannot read gitignored directory {relative} in checkout {checkout_name}: {error}"
            )
        })?;
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == ".git" || name.starts_with("HANDOFF") {
            continue;
        }
        let child = format!("{relative}/{name}");
        if ignored_path_is_cache(config, checkout_name, checkout_path, &child, cargo_targets) {
            continue;
        }
        let file_type = entry.file_type().map_err(|error| {
            format!("cannot inspect gitignored path {child} in checkout {checkout_name}: {error}")
        })?;
        if file_type.is_dir() {
            collect_ignored_directory(
                config,
                checkout_name,
                checkout_path,
                &child,
                cargo_targets,
                found,
            )?;
        } else {
            record_ignored_file(checkout_name, checkout_path, &child, found)?;
        }
    }
    Ok(())
}

fn collect_ignored_files(
    config: &Value,
    checkout_name: &str,
    checkout_path: &Path,
    repository: &Path,
    prefix: &str,
    cargo_targets: &mut HashMap<String, bool>,
    found: &mut BTreeMap<String, IgnoredFile>,
) -> Result<()> {
    let raw = git(
        repository,
        &[
            "ls-files",
            "--others",
            "--ignored",
            "--exclude-standard",
            "-z",
            "--",
            ".",
        ],
    )?;
    let mut dangling_seen = std::collections::HashSet::new();
    for name in raw.split('\0') {
        if name.is_empty() {
            continue;
        }
        // HANDOFF* files are the handoff contract's, never salvage
        // evidence (the Python edition's `_collect_ignored_files`).
        if name
            .rsplit('/')
            .next()
            .unwrap_or(name)
            .starts_with("HANDOFF")
        {
            continue;
        }
        let relative = format!("{prefix}{name}");
        // Files inside a bare repository directory are its object
        // store, judged by its own Git checks, not ignored files.
        let parts: Vec<&str> = relative.split('/').collect();
        let mut inside_repository = false;
        for end in 1..parts.len() {
            let ancestor = checkout_path.join(parts[..end].join("/"));
            if ancestor.join("HEAD").is_file()
                && ancestor.join("objects").is_dir()
                && ancestor.join("refs").is_dir()
            {
                inside_repository = true;
                break;
            }
        }
        if inside_repository {
            continue;
        }
        if ignored_path_is_cache(
            config,
            checkout_name,
            checkout_path,
            &relative,
            cargo_targets,
        ) {
            continue;
        }
        let full = checkout_path.join(&relative);
        let metadata = std::fs::symlink_metadata(&full).map_err(|error| {
            format!(
                "cannot inspect gitignored path {relative} in checkout {checkout_name}: {error}"
            )
        })?;
        if metadata.is_dir() {
            collect_ignored_directory(
                config,
                checkout_name,
                checkout_path,
                &relative,
                cargo_targets,
                found,
            )?;
        } else {
            record_ignored_file(checkout_name, checkout_path, &relative, found)?;
            // Git lists the files below a dangling gitlink (#1774) one by
            // one and never lists the gitfile itself; name it here, once,
            // as the ignored file it is.
            let parts: Vec<&str> = relative.split('/').collect();
            for end in 1..parts.len() {
                let ancestor = parts[..end].join("/");
                let gitfile = format!("{ancestor}/.git");
                if dangling_seen.contains(&ancestor) || found.contains_key(&gitfile) {
                    continue;
                }
                dangling_seen.insert(ancestor.clone());
                if crate::finish_write::is_dangling_gitlink(&checkout_path.join(&ancestor)) {
                    record_ignored_file(checkout_name, checkout_path, &gitfile, found)?;
                }
            }
        }
    }
    Ok(())
}

/// Drop collected ignored files a finish decision already tolerates
/// (#1686): unchanged provisioned paths and allowlisted paths, mirroring
/// the Python edition's `_finish_ignored_subset` (nested-worktree
/// prefixes are a finish-status concern and never reach this set).
pub(crate) fn finish_ignored_subset(
    files: Vec<IgnoredFile>,
    tolerated: &[String],
    allowlist: &[String],
) -> Vec<IgnoredFile> {
    files
        .into_iter()
        .filter(|item| {
            let clean = item.path.trim_end_matches('/');
            if tolerated.iter().any(|entry| {
                clean == entry || clean.starts_with(&format!("{}/", entry.trim_end_matches('/')))
            }) {
                return false;
            }
            let parts: Vec<String> = clean
                .split('/')
                .filter(|part| !part.is_empty())
                .map(str::to_string)
                .collect();
            !allowlist.iter().any(|pattern| {
                let pattern_parts = crate::finish_write::glob_parts(pattern);
                (1..=parts.len())
                    .any(|end| crate::finish_write::glob_parts_match(&pattern_parts, &parts[..end]))
            })
        })
        .collect()
}

/// The (path, bytes, sha256) identity a finish decision records (#1686).
pub(crate) fn ignored_triples(files: &[IgnoredFile]) -> Vec<(String, u64, String)> {
    files
        .iter()
        .map(|item| (item.path.clone(), item.size, item.sha256.clone()))
        .collect()
}

/// Every differing ignored path and why (#1798).
pub(crate) fn ignored_diff(
    expected: &[(String, u64, String)],
    current: &[(String, u64, String)],
    checkout: &Path,
) -> String {
    let before: BTreeMap<&str, &(String, u64, String)> =
        expected.iter().map(|x| (x.0.as_str(), x)).collect();
    let after: BTreeMap<&str, &(String, u64, String)> =
        current.iter().map(|x| (x.0.as_str(), x)).collect();
    let mut out = Vec::new();
    for name in before
        .keys()
        .chain(after.keys())
        .collect::<std::collections::BTreeSet<_>>()
    {
        if before.get(name) == after.get(name) {
            continue;
        }
        if let (Some(a), Some(b)) = (before.get(name), after.get(name)) {
            out.push(format!(
                "{name} (content changed: size {}->{}, sha256 {}->{})",
                a.1, b.1, a.2, b.2
            ));
        } else if after.contains_key(name) {
            let rule = git(checkout, &["check-ignore", "-v", "--", name]).unwrap_or_default();
            let rule = rule.trim();
            out.push(format!(
                "{name} (newly in ignored set: new file or rule change{})",
                if rule.is_empty() {
                    String::new()
                } else {
                    format!(
                        "; check-ignore: {}",
                        rule.split('\t').next().unwrap_or(rule)
                    )
                }
            ));
        } else if checkout.join(name).symlink_metadata().is_ok() {
            out.push(format!(
                "{name} (no longer in ignored set: rule, status or filter change)"
            ));
        } else {
            out.push(format!("{name} (removed)"));
        }
    }
    if out.is_empty() && expected != current {
        return "record order, duplicate or disposition mismatch".into();
    }
    out.join("; ")
}

pub(crate) fn ignored_files_outside_caches(
    config: &Value,
    checkout_name: &str,
    checkout_path: &Path,
) -> Result<Vec<IgnoredFile>> {
    let mut found = BTreeMap::new();
    collect_ignored_files(
        config,
        checkout_name,
        checkout_path,
        checkout_path,
        "",
        &mut HashMap::new(),
        &mut found,
    )?;
    Ok(found.into_values().collect())
}

fn ignored_refusal(checkout_name: &str, files: &[IgnoredFile]) -> String {
    let total: u64 = files.iter().map(|item| item.size).sum();
    let mut shown = files
        .iter()
        .take(10)
        .map(|item| format!("{} ({} bytes)", item.path, item.size))
        .collect::<Vec<_>>()
        .join(", ");
    if files.len() > 10 {
        shown += &format!(" and {} more", files.len() - 10);
    }
    format!(
        "checkout {checkout_name} holds {} gitignored file(s) outside the known regenerable caches ({total} bytes) that removal would delete: {shown}; rerun with --archive-ignored to keep them in the salvage archive or --discard-ignored to delete them explicitly. state: REFUSED -- no checkout was salvaged or removed",
        files.len()
    )
}

fn sanitize_archive_name(name: &str) -> String {
    let mapped: String = name
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-') {
                ch
            } else {
                '-'
            }
        })
        .collect();
    let trimmed = mapped.trim_matches(['-', '.']);
    if trimmed.is_empty() {
        "checkout".to_string()
    } else {
        trimmed.to_string()
    }
}

fn ignored_archive_path(
    archive_root: &Path,
    context: &IgnoredContext<'_>,
    checkout_name: &str,
    files: &[IgnoredFile],
) -> PathBuf {
    let name_digest = format!("{:x}", Sha256::digest(checkout_name.as_bytes()));
    let mut listing = Sha256::new();
    for item in files {
        listing.update(item.path.as_bytes());
        listing.update(b"\x00");
        listing.update(item.size.to_string().as_bytes());
        listing.update(b"\x00");
        listing.update(item.sha256.as_bytes());
        listing.update(b"\x00");
        listing.update(item.link_target.as_deref().unwrap_or("").as_bytes());
        listing.update(b"\x00");
    }
    let listing_digest = format!("{:x}", listing.finalize());
    archive_root
        .join("wrkslots-salvage")
        .join(context.machine)
        .join(context.slot)
        .join(context.generation.to_string())
        .join(format!(
            "ignored-{}-{}-{}.tar",
            sanitize_archive_name(checkout_name),
            &name_digest[..12],
            &listing_digest[..12]
        ))
}

pub(crate) fn prepare_local_salvage_directory(root: &Path, directory: &Path) -> Result<()> {
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
    let euid = std::fs::metadata("/proc/self")
        .map(|meta| meta.uid())
        .unwrap_or(0);
    let relative = directory.strip_prefix(root).map_err(|_| {
        format!(
            "local salvage archive directory escapes its root: {}",
            directory.display()
        )
    })?;
    let mut current = root.to_path_buf();
    for part in relative.components() {
        current.push(part.as_os_str());
        match std::fs::create_dir(&current) {
            Ok(()) => {
                let _ = std::fs::set_permissions(&current, std::fs::Permissions::from_mode(0o700));
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => {
                return Err(format!(
                    "cannot create local salvage archive directory {}: {error}",
                    current.display()
                ));
            }
        }
        let metadata = std::fs::symlink_metadata(&current).map_err(|error| {
            format!(
                "cannot inspect local salvage archive directory {}: {error}",
                current.display()
            )
        })?;
        if !metadata.is_dir()
            || metadata.file_type().is_symlink()
            || metadata.uid() != euid
            || metadata.permissions().mode() & 0o022 != 0
        {
            return Err(format!(
                "local salvage archive directory is not private current-user storage: {}",
                current.display()
            ));
        }
    }
    Ok(())
}

pub(crate) fn assert_no_symlink_components(root: &Path, path: &Path) -> Result<()> {
    let relative = path.strip_prefix(root).map_err(|_| {
        format!(
            "local salvage archive path escapes its root: {}",
            path.display()
        )
    })?;
    let mut current = root.to_path_buf();
    for part in relative.components() {
        current.push(part.as_os_str());
        let metadata = std::fs::symlink_metadata(&current).map_err(|error| {
            format!(
                "cannot inspect local salvage archive path {}: {error}",
                current.display()
            )
        })?;
        if metadata.file_type().is_symlink() {
            return Err(format!(
                "local salvage archive path crosses a symlink: {}",
                current.display()
            ));
        }
    }
    Ok(())
}

fn parse_octal(field: &[u8]) -> Result<u64> {
    let text: String = field
        .iter()
        .take_while(|byte| **byte != 0)
        .map(|byte| *byte as char)
        .collect();
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Ok(0);
    }
    u64::from_str_radix(trimmed, 8)
        .map_err(|error| format!("invalid octal field in ignored-files archive: {error}"))
}

/// One tar header block, byte-identical to the Python edition's
/// (#1302): name and linkname fields hold at most 100 bytes each,
/// truncated as Python's tarfile writes them; anything longer rides
/// in a preceding PAX extended header (`pax_block`).
fn ustar_header(
    name: &str,
    size: u64,
    mode: u32,
    typeflag: u8,
    linkname: &str,
) -> Result<[u8; 512]> {
    let short_name = &name.as_bytes()[..name.len().min(100)];
    let short_link = &linkname.as_bytes()[..linkname.len().min(100)];
    let mut header = [0u8; 512];
    let write_field = |header: &mut [u8; 512], start: usize, width: usize, bytes: &[u8]| {
        header[start..start + bytes.len()].copy_from_slice(bytes);
        let _ = width;
    };
    write_field(&mut header, 0, 100, short_name);
    write_field(
        &mut header,
        100,
        8,
        format!("{:07o}\0", mode & 0o7777).as_bytes(),
    );
    write_field(&mut header, 108, 8, b"0000000\0");
    write_field(&mut header, 116, 8, b"0000000\0");
    write_field(&mut header, 124, 12, format!("{size:011o}\0").as_bytes());
    write_field(&mut header, 136, 12, b"00000000000\0");
    header[148..156].copy_from_slice(b"        ");
    header[156] = typeflag;
    write_field(&mut header, 157, 100, short_link);
    header[257..265].copy_from_slice(b"ustar\x0000");
    let checksum: u32 = header.iter().map(|byte| u32::from(*byte)).sum();
    header[148..156].copy_from_slice(format!("{checksum:06o}\0 ").as_bytes());
    Ok(header)
}

/// The PAX extended-header block Python's tarfile writes before a
/// member whose name or link target overflows USTAR (#1873): an
/// `x` header named ././@PaxHeader, then `<len> key=value` records
/// padded to a 512-byte boundary.
fn pax_block(records: &[(&str, &str)]) -> Result<Vec<u8>> {
    let mut data = Vec::new();
    for (key, value) in records {
        let body = format!("{key}={value}\n");
        let mut length = body.len() + 2;
        loop {
            let digits = length.to_string().len();
            if body.len() + 1 + digits == length {
                break;
            }
            length = body.len() + 1 + digits;
        }
        data.extend_from_slice(format!("{length} {body}").as_bytes());
    }
    let header = ustar_header("././@PaxHeader", data.len() as u64, 0, b'x', "")?;
    let mut block = header.to_vec();
    block.extend_from_slice(&data);
    block.resize(block.len() + (512 - (data.len() % 512)) % 512, 0);
    Ok(block)
}

fn verify_ignored_archive(
    tar_path: &Path,
    checkout_name: &str,
    files: &[IgnoredFile],
) -> Result<()> {
    use std::io::Read as _;
    let mut reader = std::fs::File::open(tar_path).map_err(|error| {
        format!(
            "cannot verify ignored-files archive {}: {error}",
            tar_path.display()
        )
    })?;
    let expected: Vec<String> = files
        .iter()
        .map(|item| format!("{checkout_name}/{}", item.path))
        .collect();
    let mut index = 0usize;
    let mut pax_path: Option<String> = None;
    let mut pax_link: Option<String> = None;
    let mut zero_blocks = 0usize;
    loop {
        let mut header = [0u8; 512];
        match reader.read_exact(&mut header) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => {
                return Err(format!(
                    "ignored-files archive is truncated: {}",
                    tar_path.display()
                ));
            }
            Err(error) => {
                return Err(format!(
                    "cannot verify ignored-files archive {}: {error}",
                    tar_path.display()
                ));
            }
        }
        if header.iter().all(|byte| *byte == 0) {
            zero_blocks += 1;
            if zero_blocks == 2 {
                break;
            }
            continue;
        }
        if zero_blocks != 0 {
            return Err(format!(
                "ignored-files archive has data after its end blocks: {}",
                tar_path.display()
            ));
        }
        let stored_checksum = parse_octal(&header[148..156])?;
        let mut checksum_header = header;
        checksum_header[148..156].copy_from_slice(b"        ");
        let checksum: u64 = checksum_header.iter().map(|byte| u64::from(*byte)).sum();
        if checksum != stored_checksum {
            return Err(format!(
                "ignored-files archive header checksum does not match: {}",
                tar_path.display()
            ));
        }
        if header[156] == b'x' {
            // PAX extended header (#1873): its records override the
            // next member's name and link target. Read and discard
            // the data blocks; the member itself follows.
            let data_size = parse_octal(&header[124..136])?;
            let mut data = vec![0u8; usize::try_from(data_size).unwrap_or(0)];
            reader.read_exact(&mut data).map_err(|error| {
                format!(
                    "cannot verify ignored-files archive {}: {error}",
                    tar_path.display()
                )
            })?;
            let mut rest = &data[..];
            while !rest.is_empty() {
                let Some(space) = rest.iter().position(|byte| *byte == b' ') else {
                    break;
                };
                let Ok(length_text) = std::str::from_utf8(&rest[..space]) else {
                    break;
                };
                let Ok(length) = length_text.parse::<usize>() else {
                    break;
                };
                if length == 0 || length > rest.len() {
                    break;
                }
                let record = &rest[..length];
                if let Some(equals) = record.iter().position(|byte| *byte == b'=') {
                    let key = String::from_utf8_lossy(&record[space + 1..equals]).into_owned();
                    let value = String::from_utf8_lossy(
                        record[equals + 1..]
                            .strip_suffix(b"\n")
                            .unwrap_or(&record[equals + 1..]),
                    )
                    .into_owned();
                    match key.as_str() {
                        "path" => pax_path = Some(value),
                        "linkpath" => pax_link = Some(value),
                        _ => {}
                    }
                }
                rest = &rest[length..];
            }
            let padding = (512 - (data_size % 512)) % 512;
            let mut rest_padding = padding;
            let mut buffer = [0u8; 512];
            while rest_padding > 0 {
                let wanted =
                    usize::try_from(rest_padding.min(buffer.len() as u64)).unwrap_or(buffer.len());
                let read = reader.read(&mut buffer[..wanted]).map_err(|error| {
                    format!(
                        "cannot verify ignored-files archive {}: {error}",
                        tar_path.display()
                    )
                })?;
                if read == 0 {
                    return Err(format!(
                        "ignored-files archive is truncated: {}",
                        tar_path.display()
                    ));
                }
                rest_padding -= read as u64;
            }
            continue;
        }
        let name_field = &header[0..100];
        let name_end = name_field.iter().position(|byte| *byte == 0).unwrap_or(100);
        let short_name = String::from_utf8_lossy(&name_field[..name_end]).into_owned();
        let prefix_field = &header[345..500];
        let prefix_end = prefix_field
            .iter()
            .position(|byte| *byte == 0)
            .unwrap_or(155);
        let prefix = String::from_utf8_lossy(&prefix_field[..prefix_end]).into_owned();
        let member_name = pax_path.take().unwrap_or(if prefix.is_empty() {
            short_name
        } else {
            format!("{prefix}/{short_name}")
        });
        if index >= expected.len() || member_name != expected[index] {
            return Err(format!(
                "ignored-files archive does not list the expected files: {}",
                tar_path.display()
            ));
        }
        let item = &files[index];
        let size = parse_octal(&header[124..136])?;
        let typeflag = header[156];
        if let Some(target) = &item.link_target {
            let link_field = &header[157..257];
            let link_end = link_field.iter().position(|byte| *byte == 0).unwrap_or(100);
            let linkname = pax_link
                .take()
                .unwrap_or_else(|| String::from_utf8_lossy(&link_field[..link_end]).into_owned());
            if typeflag != b'2' || linkname != *target || size != 0 {
                return Err(format!(
                    "ignored-files archive member is not the expected symlink {member_name}: {}",
                    tar_path.display()
                ));
            }
        } else {
            if typeflag != b'0' && typeflag != 0 {
                return Err(format!(
                    "ignored-files archive member is not a regular file: {member_name} in {}",
                    tar_path.display()
                ));
            }
            let mut digest = Sha256::new();
            let mut remaining = size;
            let mut buffer = [0u8; 1024 * 1024];
            while remaining > 0 {
                let wanted =
                    usize::try_from(remaining.min(buffer.len() as u64)).unwrap_or(buffer.len());
                let read = reader.read(&mut buffer[..wanted]).map_err(|error| {
                    format!(
                        "cannot verify ignored-files archive {}: {error}",
                        tar_path.display()
                    )
                })?;
                if read == 0 {
                    return Err(format!(
                        "ignored-files archive is truncated: {}",
                        tar_path.display()
                    ));
                }
                digest.update(&buffer[..read]);
                remaining -= read as u64;
            }
            if format!("{:x}", digest.finalize()) != item.sha256 {
                return Err(format!(
                    "ignored-files archive member {member_name} does not match its recorded sha256: {}",
                    tar_path.display()
                ));
            }
        }
        let padding = (512 - (size % 512)) % 512;
        let mut remaining = padding;
        let mut buffer = [0u8; 512];
        while remaining > 0 {
            let wanted =
                usize::try_from(remaining.min(buffer.len() as u64)).unwrap_or(buffer.len());
            let read = reader.read(&mut buffer[..wanted]).map_err(|error| {
                format!(
                    "cannot verify ignored-files archive {}: {error}",
                    tar_path.display()
                )
            })?;
            if read == 0 {
                return Err(format!(
                    "ignored-files archive is truncated: {}",
                    tar_path.display()
                ));
            }
            remaining -= read as u64;
        }
        index += 1;
    }
    if index != expected.len() {
        return Err(format!(
            "ignored-files archive does not list the expected files: {}",
            tar_path.display()
        ));
    }
    Ok(())
}

pub(crate) fn archive_ignored_files(
    context: &IgnoredContext<'_>,
    checkout_name: &str,
    checkout_path: &Path,
    files: &[IgnoredFile],
) -> Result<Value> {
    use std::io::{Read as _, Seek as _, Write as _};
    let tar_path = ignored_archive_path(context.archive_root, context, checkout_name, files);
    let parent = tar_path.parent().ok_or_else(|| {
        format!(
            "ignored-files archive has no parent: {}",
            tar_path.display()
        )
    })?;
    prepare_local_salvage_directory(context.archive_root, parent)?;
    assert_no_symlink_components(context.archive_root, parent)?;
    if tar_path.exists() || tar_path.is_symlink() {
        verify_ignored_archive(&tar_path, checkout_name, files)?;
    } else {
        let temporary = parent.join(format!(
            ".{}.tmp.{}.{}",
            tar_path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default(),
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or(0)
        ));
        let write_result = (|| -> Result<()> {
            let mut output = std::fs::File::create(&temporary).map_err(|error| {
                format!(
                    "cannot create ignored-files archive {}: {error}",
                    temporary.display()
                )
            })?;
            let mut written: u64 = 0;
            for item in files {
                let member_name = format!("{checkout_name}/{}", item.path);
                // PAX extended header for whatever USTAR cannot hold
                // (#1873), byte-identical to the Python edition.
                let mut records: Vec<(&str, &str)> = Vec::new();
                if member_name.len() > 100 {
                    records.push(("path", member_name.as_str()));
                }
                if let Some(target) = &item.link_target {
                    if target.len() > 100 {
                        records.push(("linkpath", target.as_str()));
                    }
                }
                if !records.is_empty() {
                    let block = pax_block(&records)?;
                    output.write_all(&block).map_err(|error| {
                        format!(
                            "cannot write ignored-files archive {}: {error}",
                            temporary.display()
                        )
                    })?;
                    written += block.len() as u64;
                }
                if let Some(target) = &item.link_target {
                    let header = ustar_header(&member_name, 0, 0o777, b'2', target)?;
                    output.write_all(&header).map_err(|error| {
                        format!(
                            "cannot write ignored-files archive {}: {error}",
                            temporary.display()
                        )
                    })?;
                    written += 512;
                } else {
                    let header = ustar_header(
                        &member_name,
                        item.size,
                        if item.executable { 0o755 } else { 0o644 },
                        b'0',
                        "",
                    )?;
                    output.write_all(&header).map_err(|error| {
                        format!(
                            "cannot write ignored-files archive {}: {error}",
                            temporary.display()
                        )
                    })?;
                    written += 512;
                    let source = checkout_path.join(&item.path);
                    let mut input = std::fs::File::open(&source).map_err(|error| {
                        format!(
                            "cannot open gitignored file {} in checkout {checkout_name}: {error}",
                            item.path
                        )
                    })?;
                    let mut buffer = [0u8; 1024 * 1024];
                    let mut copied: u64 = 0;
                    loop {
                        let read = input.read(&mut buffer).map_err(|error| {
                            format!(
                                "cannot read gitignored file {} in checkout {checkout_name}: {error}",
                                item.path
                            )
                        })?;
                        if read == 0 {
                            break;
                        }
                        output.write_all(&buffer[..read]).map_err(|error| {
                            format!(
                                "cannot write ignored-files archive {}: {error}",
                                temporary.display()
                            )
                        })?;
                        copied += read as u64;
                    }
                    if copied != item.size {
                        return Err(format!(
                            "gitignored file changed while it was archived in checkout {checkout_name}: {}",
                            item.path
                        ));
                    }
                    written += copied;
                    let padding = (512 - (copied % 512)) % 512;
                    if padding > 0 {
                        output
                            .write_all(&vec![0u8; padding as usize])
                            .map_err(|error| {
                                format!(
                                    "cannot write ignored-files archive {}: {error}",
                                    temporary.display()
                                )
                            })?;
                        written += padding;
                    }
                }
            }
            output.write_all(&[0u8; 1024]).map_err(|error| {
                format!(
                    "cannot write ignored-files archive {}: {error}",
                    temporary.display()
                )
            })?;
            written += 1024;
            let record_padding = (10240 - (written % 10240)) % 10240;
            if record_padding > 0 {
                output
                    .write_all(&vec![0u8; record_padding as usize])
                    .map_err(|error| {
                        format!(
                            "cannot write ignored-files archive {}: {error}",
                            temporary.display()
                        )
                    })?;
            }
            output.sync_all().map_err(|error| {
                format!(
                    "cannot fsync ignored-files archive {}: {error}",
                    temporary.display()
                )
            })?;
            let _ = output.seek(std::io::SeekFrom::Start(0));
            Ok(())
        })();
        if let Err(error) = write_result {
            let _ = std::fs::remove_file(&temporary);
            return Err(error);
        }
        if let Err(error) = std::fs::rename(&temporary, &tar_path) {
            let _ = std::fs::remove_file(&temporary);
            return Err(format!(
                "cannot publish ignored-files archive {}: {error}",
                tar_path.display()
            ));
        }
        let directory_file = std::fs::File::open(parent)
            .map_err(|error| format!("cannot fsync directory {}: {error}", parent.display()))?;
        directory_file
            .sync_all()
            .map_err(|error| format!("cannot fsync directory {}: {error}", parent.display()))?;
        verify_ignored_archive(&tar_path, checkout_name, files)?;
    }
    let (sha256, size) =
        hash_regular_file(&tar_path, &tar_path.display().to_string(), checkout_name)?;
    let relative = tar_path
        .strip_prefix(context.archive_root)
        .map_err(|_| {
            format!(
                "ignored-files archive escapes its root: {}",
                tar_path.display()
            )
        })?
        .to_string_lossy()
        .replace('\\', "/");
    Ok(json!({
        "archive_root": context.archive_root.display().to_string(),
        "path": relative,
        "bytes": size,
        "sha256": sha256,
    }))
}

/// Highest record schema level this build writes (#1772, #1788).
pub(crate) const SCHEMA_LEVEL: u64 = 4;

/// The project's writer ceiling from its configuration (#1788):
/// absent means this build's level.
pub(crate) fn writer_ceiling(config: &Value) -> u64 {
    config
        .get("writer_ceiling")
        .and_then(Value::as_u64)
        .unwrap_or(SCHEMA_LEVEL)
}

/// Python's `_assert_writer_level`. The operation refuses rather than
/// writing a less safe older form to satisfy the ceiling. The caller
/// loads its configuration through the helper that keeps
/// `reader_floor` and `writer_ceiling`, since `load_config` drops both
/// and a dropped ceiling would silently satisfy every check here.
pub(crate) fn assert_writer_level(config: &Value, level: u64, what: &str) -> Result<()> {
    let ceiling = writer_ceiling(config);
    if level > ceiling {
        return Err(format!(
            "NEWER WRITER: {what} needs record schema level {level}, above this project's \
             writer_ceiling {ceiling} (reader_floor {}); refusing rather than writing a less \
             safe older form. Raise reader_floor and writer_ceiling deliberately with `wrkslots \
             init --repair` once every reader that must keep working understands the new level",
            config
                .get("reader_floor")
                .and_then(Value::as_i64)
                .unwrap_or(1)
        ));
    }
    Ok(())
}

/// Inline entries kept beside an ignored-evidence summary (#1772).
pub(crate) const IGNORED_EVIDENCE_INLINE_LIMIT: usize = 64;
pub(crate) const IGNORED_MANIFEST_BYTES_LIMIT: u64 = 512 * 1024 * 1024;

/// Sha256 of the canonical sorted per-file manifest lines (#1772),
/// mirroring the Python edition's `_ignored_manifest_digest`.
pub(crate) fn ignored_manifest_digest(entries: &[Value]) -> String {
    let mut ordered: Vec<&Value> = entries.iter().collect();
    ordered.sort_by(|left, right| {
        let key = |item: &Value| {
            (
                item.get("checkout")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                item.get("path")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
            )
        };
        key(left).cmp(&key(right))
    });
    let mut digest = Sha256::new();
    for entry in ordered {
        digest.update(
            entry
                .get("checkout")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .as_bytes(),
        );
        digest.update(b"\x00");
        digest.update(
            entry
                .get("path")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .as_bytes(),
        );
        digest.update(b"\x00");
        digest.update(
            entry
                .get("bytes")
                .and_then(Value::as_u64)
                .unwrap_or_default()
                .to_string()
                .as_bytes(),
        );
        digest.update(b"\x00");
        digest.update(
            entry
                .get("sha256")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .as_bytes(),
        );
        digest.update(b"\x00");
        digest.update(
            entry
                .get("disposition")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .as_bytes(),
        );
        digest.update(b"\n");
    }
    format!("{:x}", digest.finalize())
}

/// Write the full ignored-file manifest beside the salvage receipt and
/// return its summary (#1772), mirroring `_write_ignored_manifest`.
pub(crate) fn write_ignored_manifest(
    archive_root: &Path,
    machine: &str,
    slot: &str,
    generation: Option<i64>,
    label: &str,
    entries: &[Value],
) -> Result<Value> {
    let mut ordered: Vec<Value> = entries.to_vec();
    ordered.sort_by(|left, right| {
        let key = |item: &Value| {
            (
                item.get("checkout")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                item.get("path")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
            )
        };
        key(left).cmp(&key(right))
    });
    let canonical = ignored_manifest_digest(&ordered);
    let name_digest = format!("{:x}", Sha256::digest(label.as_bytes()));
    let epoch = generation
        .map(|value| value.to_string())
        .unwrap_or_else(|| "ownerless".to_string());
    let directory = archive_root
        .join("wrkslots-salvage")
        .join(machine)
        .join(slot)
        .join(epoch);
    prepare_local_salvage_directory(archive_root, &directory)?;
    assert_no_symlink_components(archive_root, &directory)?;
    let path = directory.join(format!(
        "ignored-manifest-{}-{}-{}.json",
        sanitize_archive_name(label),
        &name_digest[..12],
        &canonical[..12]
    ));
    let payload = json!({
        "schema": 1,
        "kind": "wrkslots-ignored-manifest",
        "machine": machine,
        "slot": slot,
        "generation": generation,
        "checkout": label,
        "files": ordered,
    });
    if path.exists() || path.is_symlink() {
        let existing = path
            .strip_prefix(archive_root)
            .map_err(|_| format!("ignored manifest escapes its root: {}", path.display()))?
            .to_string_lossy()
            .replace('\\', "/");
        let summary = json!({
            "count": ordered.len(),
            "total_bytes": ordered.iter().map(|item| item.get("bytes").and_then(Value::as_u64).unwrap_or_default()).sum::<u64>(),
            "dispositions": {},
            "manifest_sha256": canonical,
            "manifest": {"archive_root": archive_root.display().to_string(), "path": existing, "bytes": 0, "sha256": "0".repeat(64)},
        });
        read_ignored_manifest(&summary, false)?;
    } else {
        crate::ensure_states::atomic_write_json(&path, &payload)?;
    }
    let (file_sha256, size) = hash_regular_file(&path, &path.display().to_string(), label)?;
    let relative = path
        .strip_prefix(archive_root)
        .map_err(|_| format!("ignored manifest escapes its root: {}", path.display()))?
        .to_string_lossy()
        .replace('\\', "/");
    let mut counts: BTreeMap<String, u64> = BTreeMap::new();
    for item in &ordered {
        *counts
            .entry(
                item.get("disposition")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
            )
            .or_default() += 1;
    }
    let summary = json!({
        "count": ordered.len(),
        "total_bytes": ordered.iter().map(|item| item.get("bytes").and_then(Value::as_u64).unwrap_or_default()).sum::<u64>(),
        "dispositions": counts,
        "manifest_sha256": canonical,
        "manifest": {"archive_root": archive_root.display().to_string(), "path": relative, "bytes": size, "sha256": file_sha256},
    });
    read_ignored_manifest(&summary, true)?;
    Ok(summary)
}

/// Read a manifest receipt back and verify it against its summary
/// (#1772), mirroring `_read_ignored_manifest`; returns its entries.
pub(crate) fn read_ignored_manifest(
    summary: &Value,
    check_file_digest: bool,
) -> Result<Vec<Value>> {
    let manifest = summary
        .get("manifest")
        .ok_or_else(|| "ignored summary holds no manifest".to_string())?;
    let root = PathBuf::from(
        manifest
            .get("archive_root")
            .and_then(Value::as_str)
            .unwrap_or_default(),
    );
    let relative = manifest
        .get("path")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let relative_path = Path::new(relative);
    if relative_path.is_absolute()
        || relative_path
            .components()
            .any(|part| matches!(part, std::path::Component::ParentDir))
    {
        return Err(format!(
            "ignored manifest path escapes its root: {relative}"
        ));
    }
    let path = root.join(relative_path);
    let metadata = std::fs::symlink_metadata(&path)
        .map_err(|error| format!("cannot read ignored manifest {}: {error}", path.display()))?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(format!(
            "ignored manifest is not a regular file: {}",
            path.display()
        ));
    }
    if metadata.len() > IGNORED_MANIFEST_BYTES_LIMIT {
        return Err(format!(
            "ignored manifest exceeds the {IGNORED_MANIFEST_BYTES_LIMIT}-byte safety bound: {}",
            path.display()
        ));
    }
    let contents = std::fs::read(&path)
        .map_err(|error| format!("cannot read ignored manifest {}: {error}", path.display()))?;
    if check_file_digest {
        let expected_bytes = manifest
            .get("bytes")
            .and_then(Value::as_u64)
            .unwrap_or_default();
        let expected_sha = manifest
            .get("sha256")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if contents.len() as u64 != expected_bytes
            || format!("{:x}", Sha256::digest(&contents)) != expected_sha
        {
            return Err(format!(
                "ignored manifest changed after it was recorded: {}",
                path.display()
            ));
        }
    }
    let document: Value = serde_json::from_slice(&contents)
        .map_err(|error| format!("ignored manifest is malformed JSON: {error}"))?;
    if document.get("schema").and_then(Value::as_u64) != Some(1)
        || document.get("kind").and_then(Value::as_str) != Some("wrkslots-ignored-manifest")
    {
        return Err(format!(
            "ignored manifest holds an unsupported schema: {}",
            path.display()
        ));
    }
    let files = document
        .get("files")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if ignored_manifest_digest(&files)
        != summary
            .get("manifest_sha256")
            .and_then(Value::as_str)
            .unwrap_or_default()
    {
        return Err(format!(
            "ignored manifest does not match its recorded manifest sha256: {}",
            path.display()
        ));
    }
    if files.len() as u64
        != summary
            .get("count")
            .and_then(Value::as_u64)
            .unwrap_or(u64::MAX)
    {
        return Err(format!(
            "ignored manifest does not hold its recorded file count: {}",
            path.display()
        ));
    }
    Ok(files)
}

/// The full recorded ignored entries for one handoff: the manifest
/// receipt when a summary is present (#1772), else the inline list.
pub(crate) fn recorded_ignored_entries(handoff: &Value) -> Result<Vec<Value>> {
    if let Some(summary) = handoff.get("ignored_summary") {
        return read_ignored_manifest(summary, true);
    }
    Ok(handoff
        .get("ignored_files")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default())
}
fn is_sha(text: &str) -> bool {
    text.len() == 40
        && text
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

/// The commits of a type-first `cat-file --batch-all-objects`
/// listing, in output order, mirroring Python
/// `_parse_commit_objects` (#3007): `cat-file --filter` is newer
/// than gits wrkslots must run on (2.43 refuses it), so the type is
/// filtered client-side. Type first is load-bearing -- a missing or
/// corrupt object is emitted as `<oid> missing` ignoring the custom
/// format, so validating the second field as a SHA refuses it
/// instead of silently dropping it. Blank lines only are ignored;
/// every other line must be exactly a known object type and a
/// 40-hex name. Tags are excluded by type, never peeled.
fn parse_commit_objects(text: &str) -> Result<Vec<&str>> {
    let mut commits = Vec::new();
    for line in text.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let parsed = line.split_once(' ').filter(|(kind, oid)| {
            matches!(*kind, "commit" | "tree" | "blob" | "tag") && is_sha(oid)
        });
        let Some((kind, oid)) = parsed else {
            return Err("Git returned a malformed object list while listing every \
                 object, so its commits cannot be known"
                .to_string());
        };
        if kind == "commit" {
            commits.push(oid);
        }
    }
    Ok(commits)
}

#[cfg(test)]
mod commit_object_tests {
    use super::parse_commit_objects;

    #[test]
    fn filters_in_order_and_refuses_malformed() {
        let (a, b, c) = ("a".repeat(40), "b".repeat(40), "c".repeat(40));
        let listing = format!("\ncommit {b}\ntree {c}\nblob {c}\ntag {c}\ncommit {a}\n\n");
        assert_eq!(
            parse_commit_objects(&listing).unwrap(),
            vec![b.as_str(), a.as_str()]
        );
        assert!(parse_commit_objects("").unwrap().is_empty());
        for malformed in [
            format!("{a} missing\n"),
            "garbage\n".to_string(),
            format!("unknown {a}\n"),
            format!("commit {a} extra\n"),
            format!("commit {}\n", &a[..39]),
            format!("commit {}\n", "A".repeat(40)),
            format!(" commit {a}\n"),
        ] {
            let error = parse_commit_objects(&malformed).unwrap_err();
            assert!(error.contains("malformed object list"), "{error}");
        }
    }
}

/// Declared submodules of one checkout: (name, relative path)
/// from `.gitmodules`, initialized ones only (a `.git` entry).
fn declared_submodules(checkout_path: &Path) -> Vec<(String, PathBuf)> {
    let Ok(listing) = git(
        checkout_path,
        &[
            "config",
            "--file",
            ".gitmodules",
            "--get-regexp",
            r"^submodule\..*\.path$",
        ],
    ) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for line in listing.lines() {
        let Some((key, value)) = line.split_once(' ') else {
            continue;
        };
        let Some(name) = key
            .strip_prefix("submodule.")
            .and_then(|rest| rest.strip_suffix(".path"))
        else {
            continue;
        };
        let sub_path = checkout_path.join(value.trim());
        if crate::finish_write::submodule_worktree_populated(&sub_path) {
            found.push((name.to_string(), sub_path));
        }
    }
    found.sort();
    found
}

/// Declared submodules below one checkout, recursively (#1741):
/// (path relative to the checkout, absolute path), nested clones
/// included, in relative-path order.
fn declared_submodules_recursive(checkout_path: &Path) -> Vec<(String, PathBuf)> {
    fn visit(top: &Path, current: &Path, out: &mut Vec<(String, PathBuf)>) {
        for (_name, sub_path) in declared_submodules(current) {
            let Ok(relative) = sub_path.strip_prefix(top) else {
                continue;
            };
            out.push((relative.to_string_lossy().into_owned(), sub_path.clone()));
            visit(top, &sub_path, out);
        }
    }
    let mut found = Vec::new();
    visit(checkout_path, checkout_path, &mut found);
    found.sort();
    found
}

/// Audit's private-history block for one checkout (#1741): the first
/// recursive submodule whose own repository holds kept private
/// history, worded exactly as remove's refusal, or None.
pub(crate) fn audit_private_history_reason(
    cfg: &Cfg,
    slot: &str,
    checkout_name: &str,
    checkout_path: &Path,
) -> Option<String> {
    for (relative, sub_path) in declared_submodules_recursive(checkout_path) {
        let kept = match git(&sub_path, &["rev-parse", "--verify", "HEAD"]) {
            Ok(out) if !out.trim().is_empty() => out.trim().to_string(),
            Ok(_) => continue,
            Err(error) => {
                return Some(format!(
                    "submodule {checkout_name}/{relative} cannot be read: {error}; preserve it"
                ))
            }
        };
        match submodule_private_history(cfg, checkout_path, &sub_path, &kept, false) {
            Ok(Some(history)) => {
                let label = format!("{checkout_name}/{relative}");
                return Some(private_history_refusal(slot, &label, &history));
            }
            Ok(None) => continue,
            Err(error) => return Some(error),
        }
    }
    None
}

/// Both object names of every reflog entry under `logs`.
fn reflog_endpoints(logs: &Path) -> std::collections::BTreeSet<String> {
    let mut endpoints = std::collections::BTreeSet::new();
    let mut pending = vec![logs.to_path_buf()];
    while let Some(directory) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&directory) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                pending.push(path);
                continue;
            }
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            for line in text.lines() {
                let mut fields = line.split_whitespace();
                for _ in 0..2 {
                    if let Some(value) = fields.next() {
                        if is_sha(value) && value.chars().any(|c| c != '0') {
                            endpoints.insert(value.to_string());
                        }
                    }
                }
            }
        }
    }
    endpoints
}

/// Peel each object to its commit in one batch check (#1785), with
/// lazy fetching off; a missing or non-commit object maps to None.
/// One Git process for every candidate, not one per ref.
fn peel_to_commits_batch(
    repo: &Path,
    shas: &std::collections::BTreeSet<String>,
) -> Result<std::collections::BTreeMap<String, Option<String>>> {
    let mut peeled = std::collections::BTreeMap::new();
    if shas.is_empty() {
        return Ok(peeled);
    }
    let mut command = Command::new("git");
    command
        .args([
            "--no-replace-objects",
            "-c",
            "core.useReplaceRefs=false",
            "-C",
        ])
        .arg(repo)
        .args(["cat-file", "--batch-check=%(objectname) %(objecttype)"])
        .env_clear();
    for (key, value) in crate::config_validate::caller_env() {
        if !crate::config_validate::env_key_matches(&key, |name| name.starts_with("GIT_")) {
            command.env(key, value);
        }
    }
    command
        .env("LC_ALL", "C")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let mut child = command
        .spawn()
        .map_err(|error| format!("cannot execute Git: {error}"))?;
    // Write stdin on its own thread (#1785): past roughly a pipe
    // buffer of candidates, writing everything before reading would
    // deadlock against the child's batch output.
    let mut input = String::new();
    for sha in shas {
        input.push_str(sha);
        input.push('\n');
        input.push_str(sha);
        input.push_str("^{commit}\n");
    }
    let mut stdin = child.stdin.take().expect("stdin");
    let writer = std::thread::spawn(move || {
        use std::io::Write as _;
        let _ = stdin.write_all(input.as_bytes());
    });
    let output = child
        .wait_with_output()
        .map_err(|error| format!("cannot execute Git: {error}"))?;
    let _ = writer.join();
    let text = String::from_utf8_lossy(&output.stdout);
    let lines: Vec<&str> = text.lines().collect();
    if output.status.code() != Some(0) || lines.len() != 2 * shas.len() {
        // A failed or short batch must never read as "every object
        // is missing" (#1785).
        return Err(format!(
            "cannot batch-check objects at {}: {}",
            repo.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    for (position, sha) in shas.iter().enumerate() {
        let commit_line = lines.get(2 * position + 1).copied().unwrap_or("");
        let commit = commit_line.split(' ').next().unwrap_or("");
        peeled.insert(sha.clone(), is_sha(commit).then(|| commit.to_string()));
    }
    Ok(peeled)
}

struct PrivateHistory {
    commits: usize,
    refs: Vec<String>,
    unreferenced: usize,
    remote_unchecked: Option<(String, String)>,
    /// (name, commit, reason) tips no local store can resolve (#1785);
    /// empty unless the scan proceeded past them with the explicit
    /// --archive-unresolvable-private-history flag.
    unresolvable: Vec<(String, String, String)>,
}

/// The commits only a declared submodule's own repository holds
/// (#1255/#1257, bounded): positives are reflog endpoints,
/// pseudorefs, every ref and every commit object (salvage's own
/// commits excluded); negatives are the kept HEAD plus every ref
/// of a durable repository, with durable object stores as
/// alternates. Remaining tips are then asked of the recorded
/// remote's advertisement when it is a local path.
fn submodule_private_history(
    cfg: &Cfg,
    _checkout_path: &Path,
    sub_path: &Path,
    kept_head: &str,
    allow_unresolvable: bool,
) -> Result<Option<PrivateHistory>> {
    let common = {
        let out = git(sub_path, &["rev-parse", "--git-common-dir"])?;
        let named = PathBuf::from(out.trim());
        if named.is_absolute() {
            named
        } else {
            sub_path.join(named)
        }
    };
    let git_dir = {
        let out = git(sub_path, &["rev-parse", "--absolute-git-dir"])?;
        PathBuf::from(out.trim())
    };
    let mut positives: std::collections::BTreeSet<String> = Default::default();
    positives.extend(reflog_endpoints(&common.join("logs")));
    if git_dir != common {
        positives.extend(reflog_endpoints(&git_dir.join("logs")));
    }
    for pseudo in ["FETCH_HEAD", "ORIG_HEAD", "MERGE_HEAD", "CHERRY_PICK_HEAD"] {
        if let Ok((code, out, _)) =
            git_unchecked(sub_path, &["rev-parse", "--verify", "-q", pseudo])
        {
            if code == Some(0) && is_sha(out.trim()) {
                positives.insert(out.trim().to_string());
            }
        }
    }
    // Refs are listed without the peeled format, which crashes Git
    // on a missing object (#1785); each object is peeled explicitly
    // with lazy fetching off (git_unchecked sets GIT_NO_LAZY_FETCH).
    let mut unresolvable: Vec<(String, String, String)> = Vec::new();
    // One batch peel for every reflog endpoint and ref object (#1785).
    let mut directs: Vec<(String, String)> = Vec::new();
    for line in git(
        sub_path,
        &["for-each-ref", "--format=%(objectname) %(refname)"],
    )?
    .lines()
    {
        let Some((direct, refname)) = line.split_once(' ') else {
            continue;
        };
        if is_sha(direct) && !refname.is_empty() {
            directs.push((direct.to_string(), refname.to_string()));
        }
    }
    let mut candidates: std::collections::BTreeSet<String> = positives.clone();
    candidates.extend(directs.iter().map(|(direct, _)| direct.clone()));
    let peeled = peel_to_commits_batch(sub_path, &candidates)?;
    for endpoint in &candidates {
        if !positives.contains(endpoint) {
            continue;
        }
        if peeled.get(endpoint).cloned().flatten().is_none() {
            unresolvable.push((
                "reflog".to_string(),
                endpoint.clone(),
                "object missing locally or not a commit".to_string(),
            ));
            positives.remove(endpoint);
        }
    }
    let mut ref_commits: Vec<(String, String)> = Vec::new();
    for (direct, refname) in &directs {
        match peeled.get(direct).cloned().flatten() {
            Some(tip) => {
                positives.insert(tip.clone());
                ref_commits.push((refname.clone(), tip));
            }
            None => {
                unresolvable.push((
                    refname.clone(),
                    direct.clone(),
                    "object missing locally or not a commit".to_string(),
                ));
            }
        }
    }
    if !unresolvable.is_empty() && !allow_unresolvable {
        let named = unresolvable
            .iter()
            .map(|(name, commit, reason)| format!("{name} {commit} ({reason})"))
            .collect::<Vec<_>>()
            .join("; ");
        return Err(format!(
            "private history at {} has {} unresolvable tip(s): {named}. Removal would delete the store that names them without knowing what they hold, so nothing was removed. remedy: restore the missing objects, or rerun remove with --archive-unresolvable-private-history to bundle what can be kept and name every unresolvable tip in the salvage receipt",
            sub_path.display(),
            unresolvable.len()
        ));
    }
    // Durable repositories: the checkout's recorded source when
    // it lives outside what removal deletes, and the submodule's
    // own local-path remote outside the slot.
    let mut durable: Vec<PathBuf> = Vec::new();
    let mut negatives: std::collections::BTreeSet<String> = Default::default();
    negatives.insert(kept_head.to_string());
    let deletion_root = cfg.worktrees.clone();
    let remote_url = git_unchecked(sub_path, &["remote", "get-url", "origin"])
        .ok()
        .and_then(|(code, out, _)| (code == Some(0)).then(|| out.trim().to_string()))
        .unwrap_or_default();
    let remote_local: Option<PathBuf> =
        if !remote_url.is_empty() && !remote_url.contains("://") && !remote_url.contains('@') {
            let candidate = if Path::new(&remote_url).is_absolute() {
                PathBuf::from(&remote_url)
            } else {
                sub_path.join(&remote_url)
            };
            let resolved = candidate.canonicalize().unwrap_or(candidate);
            (!resolved.starts_with(&deletion_root)).then_some(resolved)
        } else {
            None
        };
    if let Some(remote) = &remote_local {
        durable.push(remote.clone());
    }
    let mut alternates: Vec<String> = Vec::new();
    for repository in &durable {
        for line in git(repository, &["for-each-ref", "--format=%(objectname)"])?.lines() {
            if is_sha(line.trim()) {
                negatives.insert(line.trim().to_string());
            }
        }
        let objects = {
            let out = git(repository, &["rev-parse", "--git-common-dir"])?;
            let named = PathBuf::from(out.trim());
            let base = if named.is_absolute() {
                named
            } else {
                repository.join(named)
            };
            base.join("objects")
        };
        alternates.push(objects.to_string_lossy().into_owned());
    }
    let env: Vec<(&str, String)> = if alternates.is_empty() {
        Vec::new()
    } else {
        vec![("GIT_ALTERNATE_OBJECT_DIRECTORIES", alternates.join(":"))]
    };
    // Tips in one pass (#1437), as Python `_commit_tips`: list the
    // commits positives reach and negatives do not over stdin, then
    // drop every commit another listed commit names as a parent. The
    // earlier form asked merge-base once per commit pair and passed
    // every commit as an argument.
    let run_stdin = |args: &[&str], input: &str| -> Result<String> {
        let mut command = Command::new("git");
        command
            .args([
                "--no-replace-objects",
                "-c",
                "core.useReplaceRefs=false",
                "-C",
            ])
            .arg(sub_path)
            .args(args)
            .env_clear();
        for (key, value) in crate::config_validate::caller_env() {
            if !crate::config_validate::env_key_matches(&key, |name| name.starts_with("GIT_")) {
                command.env(key, value);
            }
        }
        command
            .env("LC_ALL", "C")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_SYSTEM", "/dev/null")
            .env("GIT_NO_LAZY_FETCH", "1")
            .env("GIT_NO_REPLACE_OBJECTS", "1");
        for (key, value) in &env {
            command.env(key, value);
        }
        command
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        let mut child = command
            .spawn()
            .map_err(|error| format!("cannot execute Git: {error}"))?;
        {
            use std::io::Write as _;
            let mut stdin = child.stdin.take().expect("stdin");
            let _ = stdin.write_all(input.as_bytes());
        }
        let output = child
            .wait_with_output()
            .map_err(|error| format!("cannot execute Git: {error}"))?;
        if output.status.code() != Some(0) {
            return Err(format!(
                "Git refused in {}: git {}: {}",
                sub_path.display(),
                args.join(" "),
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    };
    let compute = |positives: &std::collections::BTreeSet<String>,
                   negatives: &std::collections::BTreeSet<String>|
     -> Result<(Vec<String>, usize)> {
        let mut input = String::new();
        for item in positives {
            input.push_str(item);
            input.push('\n');
        }
        for item in negatives {
            input.push('^');
            input.push_str(item);
            input.push('\n');
        }
        let listing = run_stdin(&["rev-list", "--stdin"], &input)?;
        let commits: Vec<String> = listing
            .lines()
            .filter(|line| is_sha(line.trim()))
            .map(|line| line.trim().to_string())
            .collect();
        if commits.is_empty() {
            return Ok((Vec::new(), 0));
        }
        let mut parents_input = String::new();
        for item in &commits {
            parents_input.push_str(item);
            parents_input.push('\n');
        }
        let walked = run_stdin(
            &["rev-list", "--no-walk=unsorted", "--parents", "--stdin"],
            &parents_input,
        )?;
        let mut parents: std::collections::BTreeSet<&str> = Default::default();
        for line in walked.lines() {
            for parent in line.split_whitespace().skip(1) {
                parents.insert(parent);
            }
        }
        let tips: Vec<String> = commits
            .iter()
            .filter(|commit| !parents.contains(commit.as_str()))
            .cloned()
            .collect();
        Ok((tips, commits.len()))
    };
    // Every commit object, excluding salvage's own commits.
    let all_commits = git(
        sub_path,
        &[
            "cat-file",
            "--batch-all-objects",
            "--unordered",
            "--batch-check=%(objecttype) %(objectname)",
        ],
    )?;
    // Malformed refuses rather than dropping, as in Python (#3007).
    let commit_list: Vec<&str> = parse_commit_objects(&all_commits)?;
    // Decisive early exit (#1794): the full scan's positives are the
    // ref/reflog roots above plus every commit object, and its remote
    // answer can only shrink the tips, so when neither root set
    // reaches past the negatives there is nothing private to judge
    // and the committer filter, classification and remote ask below
    // are all skipped. A root the full scan never walks can name a
    // missing object and make rev-list refuse; that error falls
    // through to the full scan's own refusal, never an early exit.
    {
        let ref_empty = match compute(&positives, &negatives) {
            Ok((ref_tips, _)) => ref_tips.is_empty(),
            Err(_) => false,
        };
        if ref_empty {
            if commit_list.is_empty() && unresolvable.is_empty() {
                return Ok(None);
            }
            let mut all_positives = positives.clone();
            for commit in &commit_list {
                all_positives.insert(commit.trim().to_string());
            }
            if unresolvable.is_empty() {
                if let Ok((all_tips, _)) = compute(&all_positives, &negatives) {
                    if all_tips.is_empty() {
                        return Ok(None);
                    }
                }
            }
        }
    }
    if !commit_list.is_empty() {
        let mut command = Command::new("git");
        command
            .args([
                "--no-replace-objects",
                "-c",
                "core.useReplaceRefs=false",
                "-C",
            ])
            .arg(sub_path)
            .args(["log", "--no-walk=unsorted", "--stdin", "--format=%H %ce"])
            .env_clear();
        for (key, value) in crate::config_validate::caller_env() {
            if !crate::config_validate::env_key_matches(&key, |name| name.starts_with("GIT_")) {
                command.env(key, value);
            }
        }
        command
            .env("LC_ALL", "C")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_SYSTEM", "/dev/null")
            .env("GIT_NO_LAZY_FETCH", "1")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped());
        let mut child = command
            .spawn()
            .map_err(|error| format!("cannot execute Git: {error}"))?;
        {
            use std::io::Write as _;
            let mut stdin = child.stdin.take().expect("stdin");
            let _ = stdin.write_all(commit_list.join("\n").as_bytes());
        }
        let output = child
            .wait_with_output()
            .map_err(|error| format!("cannot execute Git: {error}"))?;
        for line in String::from_utf8_lossy(&output.stdout).lines() {
            let (commit, committer) = line.split_once(' ').unwrap_or((line, ""));
            if committer != "wrkslots@localhost" && is_sha(commit) {
                positives.insert(commit.to_string());
            }
        }
    }
    let (mut tips, mut total) = compute(&positives, &negatives)?;
    let mut remote_unchecked: Option<(String, String)> = None;
    if !tips.is_empty() {
        // Ask the recorded remote's advertisement (local paths
        // only in this slice; a fetched proof store is not built).
        if remote_url.is_empty() {
            remote_unchecked = Some(("origin".to_string(), "no remote is recorded".to_string()));
        } else if crate::finish_write::remote_proofs_active() && remote_url.contains("://") {
            // Under a proof the advertisement comes from the proof's
            // inventory, never the network (#2947); heads only, as
            // captured.
            let digest = format!("{:x}", Sha256::digest(remote_url.as_bytes()));
            match crate::finish_write::proof_for_url_digest(&digest) {
                Ok(Some(proof)) => {
                    let mut covering: std::collections::BTreeSet<String> = Default::default();
                    for oid in proof.refs.values() {
                        if let Ok((code, peeled, _)) = git_unchecked(
                            sub_path,
                            &["cat-file", "--batch-check", &format!("{oid}^{{commit}}")],
                        ) {
                            if code == Some(0) {
                                let commit = peeled.split_whitespace().next().unwrap_or("");
                                if is_sha(commit) {
                                    covering.insert(commit.to_string());
                                }
                            }
                        }
                    }
                    if !covering.is_empty() {
                        negatives.extend(covering);
                        let (new_tips, new_total) = compute(&positives, &negatives)?;
                        tips = new_tips;
                        total = new_total;
                    }
                }
                Ok(None) => {
                    remote_unchecked = Some((
                        "origin".to_string(),
                        "no remote proof covers the recorded remote".to_string(),
                    ));
                }
                Err(error) => {
                    remote_unchecked = Some(("origin".to_string(), error));
                }
            }
        } else if remote_local.is_none() && !remote_url.contains("://") {
            remote_unchecked = Some((
                "origin".to_string(),
                "the recorded remote is not a local repository".to_string(),
            ));
        } else {
            match git_unchecked(
                sub_path,
                &[
                    "ls-remote",
                    "--refs",
                    &remote_url,
                    "refs/heads/*",
                    "refs/tags/*",
                ],
            ) {
                Ok((Some(0), out, _)) => {
                    let mut covering: std::collections::BTreeSet<String> = Default::default();
                    for line in out.lines() {
                        let Some((oid, _ref)) = line.split_once('\t') else {
                            continue;
                        };
                        let oid = oid.trim();
                        if !is_sha(oid) {
                            continue;
                        }
                        if let Ok((code, peeled, _)) = git_unchecked(
                            sub_path,
                            &["cat-file", "--batch-check", &format!("{oid}^{{commit}}")],
                        ) {
                            if code == Some(0) {
                                let commit = peeled.split_whitespace().next().unwrap_or("");
                                if is_sha(commit) {
                                    covering.insert(commit.to_string());
                                }
                            }
                        } else {
                            remote_unchecked = Some((
                                "origin".to_string(),
                                format!("advertised tip {oid} could not be peeled"),
                            ));
                        }
                    }
                    if !covering.is_empty() {
                        negatives.extend(covering);
                        let (new_tips, new_total) = compute(&positives, &negatives)?;
                        tips = new_tips;
                        total = new_total;
                    }
                }
                Ok((_, _, stderr)) => {
                    remote_unchecked = Some((
                        "origin".to_string(),
                        stderr
                            .trim()
                            .lines()
                            .next()
                            .unwrap_or("ls-remote failed")
                            .to_string(),
                    ));
                }
                Err(error) => {
                    remote_unchecked = Some(("origin".to_string(), error));
                }
            }
        }
    }
    if tips.is_empty() {
        if unresolvable.is_empty() {
            return Ok(None);
        }
        return Ok(Some(PrivateHistory {
            commits: 0,
            refs: Vec::new(),
            unreferenced: 0,
            remote_unchecked,
            unresolvable,
        }));
    }
    let _reflog = reflog_endpoints(&common.join("logs"));
    let mut refs: Vec<String> = Vec::new();
    let mut unreferenced = 0usize;
    for tip in &tips {
        let naming: Vec<&String> = ref_commits
            .iter()
            .filter(|(_, commit)| commit == tip)
            .map(|(name, _)| name)
            .collect();
        // A rescue/salvage ref names its commit like a branch or tag
        // (#1785): this edition never age-drops a tip, and a named
        // rescue tip must not fall into the unreferenced count.
        let named = naming.iter().any(|name| {
            name.starts_with("refs/heads/")
                || name.starts_with("refs/tags/")
                || name.starts_with("refs/rescue/")
                || name.starts_with("refs/salvage/")
                || *name == "refs/stash"
        });
        if named {
            for name in naming {
                if !refs.contains(name) {
                    refs.push(name.clone());
                }
            }
        } else {
            unreferenced += 1;
        }
    }
    refs.sort();
    Ok(Some(PrivateHistory {
        commits: total,
        refs,
        unreferenced,
        remote_unchecked,
        unresolvable,
    }))
}

/// The receipt value for dropped private-history commits (#1785),
/// Python `_dropped_history_obj`'s shape: count, canonical digest
/// and inline entries ((commit, ref, reason) triples). Computed
/// from the scans this gate actually ran, never a bare count alone.
fn dropped_history_value(entries: &[(String, String, String)]) -> Value {
    let mut ordered: Vec<&(String, String, String)> = entries.iter().collect();
    ordered.sort();
    let mut lines = String::new();
    for (commit, reference, reason) in &ordered {
        lines.push_str(&format!("{commit} {reference} {reason}\n"));
    }
    json!({
        "count": ordered.len(),
        "sha256": format!("{:x}", Sha256::digest(lines.as_bytes())),
        "entries": ordered
            .iter()
            .take(64)
            .map(|(commit, reference, reason)| {
                json!({"commit": commit, "ref": reference, "reason": reason})
            })
            .collect::<Vec<_>>(),
    })
}

/// Python `_private_history_refusal`'s exact wording (#1255).
fn private_history_refusal(slot: &str, sub_name: &str, history: &PrivateHistory) -> String {
    let found = if history.refs.is_empty() {
        format!(
            "{} commit{} not on any remote, which only reflog entries or no name at all hold",
            history.commits,
            if history.commits == 1 { "" } else { "s" }
        )
    } else {
        let shown: Vec<&String> = history.refs.iter().take(5).collect();
        let mut text = format!(
            "{} commit{} on {} ref{} not on any remote ({})",
            history.commits,
            if history.commits == 1 { "" } else { "s" },
            history.refs.len(),
            if history.refs.len() == 1 { "" } else { "s" },
            shown
                .iter()
                .map(|name| name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        );
        if history.refs.len() > 5 {
            text.push_str(&format!(" and {} more", history.refs.len() - 5));
        }
        if history.unreferenced > 0 {
            text.push_str(&format!(
                "; {} of those commits only a reflog entry or no name at all holds",
                history.unreferenced
            ));
        }
        if !history.unresolvable.is_empty() {
            let named = history
                .unresolvable
                .iter()
                .map(|(name, commit, _reason)| format!("{name} {commit}"))
                .collect::<Vec<_>>()
                .join(", ");
            text.push_str(&format!("; unresolvable tips: {named}"));
        }
        text
    };
    let unchecked = match &history.remote_unchecked {
        Some((remote, reason)) => format!(
            " (remote {remote} could not be asked, so none of its branches or tags counted: {reason})"
        ),
        None => String::new(),
    };
    format!(
        "unpushed private history in submodule {sub_name}: {found}{unchecked}. Removal deletes the slot's own copy of its repository, so it would delete the only copy. remedy: keep that history in a verified local bundle in the salvage archive, never pushed, by rerunning 'wrkslots remove {slot}' with the same options plus --archive-private-history; or publish it by hand and rerun remove"
    )
}

/// Eden removal stays with the Python edition (#2824): its gated
/// dead-owner salvage, the `eden remove` sequence and the archive
/// read-back are implemented there. This edition refuses an Eden
/// checkout removal by name, before any Git salvage is attempted
/// on a Sapling mount, so it never deletes Eden work unpreserved.
fn refuse_eden_remove(record: &Value, slot: &str) -> Result<()> {
    let has_eden = record
        .get("checkouts")
        .and_then(Value::as_array)
        .is_some_and(|checkouts| {
            checkouts
                .iter()
                .any(|checkout| checkout.get("vcs").and_then(Value::as_str) == Some("eden"))
        });
    if has_eden {
        return Err(format!(
            "slot {slot} holds an Eden checkout; Eden removal and its coordinator-authorized dead-owner salvage (#2824) stay with the Python edition. state: REFUSED -- nothing was removed. remedy: rerun remove with the Python edition"
        ));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn salvage_gate(
    cfg: &Cfg,
    config: &Value,
    checkout: &Value,
    repository: &Path,
    ignored_mode: IgnoredMode,
    ignored_context: &IgnoredContext<'_>,
    handoff: &Value,
    slot: &str,
    allow_unresolvable: bool,
    collected_outputs: Option<&[crate::outputs::CollectedEntry]>,
) -> Result<Value> {
    let name = checkout
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let raw_path = checkout
        .get("path")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let path = cfg.root.join(raw_path);
    // Gitignored files outside the regenerable caches are judged before
    // anything else (#1302): refuse, archive, or explicitly discard.
    // The collected outputs come out of the inventory first, by exact
    // triple (#3344), so a report the store holds doesn't need an
    // ignored flag and an undeclared sibling beside it still does.
    let inventory = ignored_files_outside_caches(config, &name, &path)?;
    let ignored_files = match collected_outputs {
        Some(collected) => crate::outputs::without_collected(inventory, collected, |item| {
            (item.path.clone(), item.size, item.sha256.clone())
        }),
        None => inventory,
    };
    // A finish-recorded ignored decision (#1686) is enforced here: the
    // files must still match it exactly, and a remove flag that
    // disagrees with it refuses.
    let mut effective_mode = ignored_mode;
    // With a summary (#1772) the recorded set is the manifest receipt,
    // verified through its sha256; without one the inline list is whole.
    let recorded_all = recorded_ignored_entries(handoff)?;
    let recorded_entries: Vec<&Value> = recorded_all
        .iter()
        .filter(|item| item.get("checkout").and_then(Value::as_str) == Some(name.as_str()))
        .collect();
    if !recorded_entries.is_empty() {
        let disposition = recorded_entries[0]
            .get("disposition")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let recorded_mode = if disposition == "archived" {
            IgnoredMode::Archive
        } else {
            IgnoredMode::Discard
        };
        if ignored_mode != IgnoredMode::Refuse && ignored_mode != recorded_mode {
            return Err(format!(
                "slot {slot} finish recorded ignored files as {disposition}, but remove was given the opposite disposition; rerun remove without an ignored flag so the recorded decision stands. state: REFUSED -- no checkout was salvaged or removed"
            ));
        }
        let tolerated: Vec<String> = checkout
            .get("provisioned")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| item.get("path").and_then(Value::as_str).map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        let allowlist: Vec<String> = config
            .get("provisioned_allowlist")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| item.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        let current = finish_ignored_subset(ignored_files.clone(), &tolerated, &allowlist);
        let mut recorded_triples: Vec<(String, u64, String)> = recorded_entries
            .iter()
            .map(|item| {
                (
                    item.get("path")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                    item.get("bytes")
                        .and_then(Value::as_u64)
                        .unwrap_or_default(),
                    item.get("sha256")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                )
            })
            .collect();
        recorded_triples.sort();
        // A finish from before the gate may have archived a report the
        // store also holds, so the recorded side drops the collected
        // triples too rather than wedging that slot.
        if let Some(collected) = collected_outputs {
            recorded_triples.retain(|triple| !crate::outputs::is_collected(triple, collected));
        }
        if ignored_triples(&current) != recorded_triples {
            return Err(format!(
                "slot {slot} checkout {name} gitignored files changed after finish recorded them: {}; restore the recorded files exactly (path, size and sha256 in the handoff) and rerun remove. state: REFUSED -- no checkout was salvaged or removed",
                ignored_diff(&recorded_triples, &ignored_triples(&current), &path)
            ));
        }
        effective_mode = recorded_mode;
    }
    let mut ignored_archive = Value::Null;
    if !ignored_files.is_empty() {
        match effective_mode {
            IgnoredMode::Refuse => {
                return Err(ignored_refusal(&name, &ignored_files));
            }
            IgnoredMode::Archive => {
                let total: u64 = ignored_files.iter().map(|item| item.size).sum();
                if total > IGNORED_ARCHIVE_LIMIT_BYTES {
                    return Err(format!(
                        "gitignored files outside the known regenerable caches total {total} bytes, above the {IGNORED_ARCHIVE_LIMIT_BYTES}-byte --archive-ignored limit; preserve them by hand or rerun with --discard-ignored. state: REFUSED -- no checkout was salvaged or removed"
                    ));
                }
                ignored_archive =
                    archive_ignored_files(ignored_context, &name, &path, &ignored_files)?;
            }
            IgnoredMode::Discard => {}
        }
    }
    // Cleanliness by salvage semantics: tracked and untracked entries,
    // ignored files do not dirty a checkout.
    let globs = cache_globs_for(config, &name);
    if !globs.is_empty() {
        crate::finish_write::assert_cache_policy_untracked(&path, &name, &globs)?;
        judge_cache_directories(&path, &globs)?;
    }
    let mut status_args: Vec<String> = vec![
        "status".to_string(),
        "--porcelain=v2".to_string(),
        "--untracked-files=all".to_string(),
        "--".to_string(),
        ".".to_string(),
    ];
    for pattern in &globs {
        status_args.push(format!(":(exclude,glob){pattern}"));
        status_args.push(format!(":(exclude,glob){pattern}/**"));
    }
    let status_refs: Vec<&str> = status_args.iter().map(String::as_str).collect();
    let status = git(&path, &status_refs)?;
    if !status.is_empty() {
        return Err(format!(
            "checkout {name} has uncommitted work; salvage stays with the Python edition for now"
        ));
    }
    let submodules = git(&path, &["submodule", "status", "--recursive"])?;
    if has_initialized_submodule(&submodules) {
        // Declared-submodule private history (#1255/#1257): a
        // submodule whose own repository holds commits nothing
        // durable reaches refuses by name before salvage, in
        // both the prepared and the locked judgment.
        let slot = path
            .parent()
            .and_then(|parent| parent.file_name())
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        // Recursive (#1785): a nested submodule's private history
        // must not pass this gate unchecked, as audit judges it.
        for (sub_name, sub_path) in declared_submodules_recursive(&path) {
            let kept = match git(&sub_path, &["rev-parse", "--verify", "HEAD"]) {
                Ok(out) if !out.trim().is_empty() => out.trim().to_string(),
                Ok(_) => {
                    eprintln!(
                        "wrkslots: checkout {name}/{sub_name}: skipping private-history scan: no HEAD is checked out"
                    );
                    continue;
                }
                Err(error) => {
                    return Err(format!(
                        "submodule {name}/{sub_name} cannot be read: {error}; preserve it"
                    ));
                }
            };
            if let Some(history) =
                submodule_private_history(cfg, &path, &sub_path, &kept, allow_unresolvable)?
            {
                let relative = sub_path
                    .strip_prefix(&path)
                    .map(|rel| rel.to_string_lossy().into_owned())
                    .unwrap_or_else(|_| sub_name.clone());
                let label = format!("{name}/{relative}");
                return Err(private_history_refusal(&slot, &label, &history));
            }
        }
        return Err(format!(
            "checkout {name} has initialized submodules; submodule salvage stays with the Python edition for now"
        ));
    }
    // A `-` status line is not proof of an empty submodule (#1878):
    // deinitializing leaves the module repository, and any private
    // history in it, under `modules/<name>`. This edition has no
    // counterpart to the Python nested-module salvage, so fail closed
    // and hand the slot to that edition instead of deleting the store.
    let retained_stores = uninitialized_module_stores(&path, &submodules);
    if !retained_stores.is_empty() {
        return Err(format!(
            "checkout {name} has deinitialized submodule module repositories retained ({}) whose history is not checked out; submodule salvage stays with the Python edition for now; preserve it",
            retained_stores.join(", ")
        ));
    }
    let updated = salvage_checkout(cfg, checkout, repository).map_err(|error| {
        format!(
            "checkout {name} is not fully published; salvage stays with the Python edition for now: {error}"
        )
    })?;
    let head = updated
        .get("head")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let mut receipt = json!({
        "checkout": name,
        "source_head": head,
        "salvage_commit": head,
        "status_sha256": format!("{:x}", Sha256::digest(b"")),
        "disposition": "already-published",
        "remote_ref": Value::Null,
        "excluded_incomplete_history": [],
        // This edition keeps every private-history tip it finds (no
        // age drop); the gate above refused any submodule history, so
        // a receipt emitted here scanned and dropped nothing (#1785).
        "private_history_counts": {
            "named refs": 0,
            "stale pushed": 0,
            "stale fetched recent": 0,
            "stale fetched past prune expiry": 0,
            "dangling, held by source store": 0,
            "dangling, slot-only, kept": 0,
            "dangling, slot-only, past prune expiry": 0,
        },
        "containing_remote_refs": updated
            .get("containing_remote_refs")
            .cloned()
            .unwrap_or(json!([])),
        "ref_inventory": ref_inventory(&path, &name)?,
    });
    // Level 3 (#1788): only at the writer ceiling that admits it.
    if writer_ceiling(config) >= 3 {
        if let Some(object) = receipt.as_object_mut() {
            object.insert(
                "dropped_private_history".to_string(),
                dropped_history_value(&[]),
            );
        }
    }
    if let Some(collected) = collected_outputs {
        // The journaled triples the post-fence recheck enforces at the
        // moved path (#3344), in declaration order.
        if let Some(object) = receipt.as_object_mut() {
            object.insert(
                "collected_outputs".to_string(),
                json!(collected
                    .iter()
                    .map(crate::outputs::CollectedEntry::to_value)
                    .collect::<Vec<_>>()),
            );
        }
    }
    if !ignored_files.is_empty() {
        let disposition = match effective_mode {
            IgnoredMode::Archive => "archived",
            IgnoredMode::Discard => "discarded",
            IgnoredMode::Refuse => unreachable!(),
        };
        // Level 3 (#1772): bounded summary plus manifest receipt.
        // Below the writer ceiling the full list stays inline, the
        // equally checked older form, as with the level-2 sidecar.
        let bounded = writer_ceiling(config) >= 3;
        let entries: Vec<Value> = ignored_files
            .iter()
            .map(|item| {
                json!({
                    "checkout": name,
                    "path": item.path,
                    "bytes": item.size,
                    "sha256": item.sha256,
                    "disposition": disposition,
                })
            })
            .collect();
        if let Some(object) = receipt.as_object_mut() {
            if bounded {
                let summary = write_ignored_manifest(
                    ignored_context.archive_root,
                    ignored_context.machine,
                    ignored_context.slot,
                    Some(ignored_context.generation),
                    &name,
                    &entries,
                )?;
                let inline: Vec<Value> = entries
                    .iter()
                    .take(IGNORED_EVIDENCE_INLINE_LIMIT)
                    .map(|entry| {
                        let mut trimmed = entry.clone();
                        if let Some(object) = trimmed.as_object_mut() {
                            object.remove("checkout");
                        }
                        trimmed
                    })
                    .collect();
                object.insert("ignored_files".to_string(), json!(inline));
                object.insert("ignored_summary".to_string(), summary);
            } else {
                let legacy: Vec<Value> = entries
                    .iter()
                    .map(|entry| {
                        let mut trimmed = entry.clone();
                        if let Some(object) = trimmed.as_object_mut() {
                            object.remove("checkout");
                        }
                        trimmed
                    })
                    .collect();
                object.insert("ignored_files".to_string(), json!(legacy));
            }
            if effective_mode == IgnoredMode::Archive {
                object.insert("ignored_archive".to_string(), ignored_archive);
            }
        }
    }
    Ok(receipt)
}

/// Recheck one journaled receipt's collected outputs at the fenced path.
///
/// Rust has no counterpart to Python's whole `_assert_receipt_ignored_files`
/// yet, so this covers the receipts the gate touched (#3344): each
/// collected file still holds its exact bytes where the fence moved it,
/// and the ignored inventory there, with those triples subtracted,
/// still equals the ignored files the receipt recorded. A sibling that
/// appeared after salvage therefore refuses before anything is deleted,
/// instead of riding through beside a collected report.
fn assert_fenced_collected_outputs(
    config: &Value,
    current: &Value,
    salvage: &[Value],
    fenced_path: &Path,
    layout: &str,
) -> Result<()> {
    for receipt in salvage {
        let collected = crate::outputs::collected_entries_from(
            receipt.get("collected_outputs"),
            "salvage receipt.collected_outputs",
        )?;
        if collected.is_empty() {
            continue;
        }
        let name = receipt
            .get("checkout")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let known = current
            .get("checkouts")
            .and_then(Value::as_array)
            .is_some_and(|items| {
                items
                    .iter()
                    .any(|item| item.get("name").and_then(Value::as_str) == Some(name.as_str()))
            });
        if !known {
            return Err(format!(
                "salvage receipt names checkout {name}, which this slot doesn't hold"
            ));
        }
        let moved_path = if layout == "flat" {
            fenced_path.to_path_buf()
        } else {
            fenced_path.join(&name)
        };
        for entry in &collected {
            if !crate::outputs::collected_still_matches(&moved_path, entry)? {
                return Err(format!(
                    "checkout {name} collected output {}={} changed after salvage; preserve it and rerun remove so the changed files are judged again",
                    entry.root, entry.path
                ));
            }
        }
        let inventory = ignored_files_outside_caches(config, &name, &moved_path)?;
        let remaining = crate::outputs::without_collected(inventory, &collected, |item| {
            (item.path.clone(), item.size, item.sha256.clone())
        });
        let recorded: Vec<Value> = match receipt.get("ignored_summary") {
            Some(summary) => {
                let files = read_ignored_manifest(summary, true)?;
                for item in &files {
                    let held = item
                        .get("checkout")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    if held != name {
                        return Err(format!(
                            "salvage ignored manifest names checkout {held}, not {name}"
                        ));
                    }
                }
                files
            }
            None => receipt
                .get("ignored_files")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default(),
        };
        let mut expected: Vec<(String, u64, String)> = recorded
            .iter()
            .map(|item| {
                (
                    item.get("path")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                    item.get("bytes")
                        .and_then(Value::as_u64)
                        .unwrap_or_default(),
                    item.get("sha256")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                )
            })
            .collect();
        expected.sort();
        let mut found = ignored_triples(&remaining);
        found.sort();
        if found != expected {
            return Err(format!(
                "checkout {name} gitignored files changed after salvage: {}; preserve it and rerun remove so the changed files are judged again",
                ignored_diff(&expected, &found, &moved_path)
            ));
        }
    }
    Ok(())
}

fn checkout_registration_gone(repository: &Path, path: &Path) -> bool {
    // A linked worktree whose .git file names an admin directory that no
    // longer exists, and that its repository no longer lists, has no Git
    // registration left to judge (#995, mirroring the Python edition).
    let git_file = path.join(".git");
    let Ok(raw) = std::fs::read_to_string(&git_file) else {
        return false;
    };
    let Some(named) = raw.trim_end_matches('\n').strip_prefix("gitdir: ") else {
        return false;
    };
    let named_path = PathBuf::from(named);
    let admin = if named_path.is_absolute() {
        named_path
    } else {
        path.join(&named_path)
    };
    if admin.exists() {
        return false;
    }
    let Ok(listing) = git(repository, &["worktree", "list", "--porcelain", "-z"]) else {
        return false;
    };
    !crate::git_storage_state::parse_worktree_list_z(listing.as_bytes())
        .iter()
        .any(|record| {
            crate::git_storage_state::worktree_record_path(record).as_deref() == Some(path)
        })
}

fn reclaim_checkout(cfg: &Cfg, checkout: &Value, repository: &Path) -> Result<Value> {
    // The reclaim refresh: worktree identity, branch, unfinished
    // operations, ordinary history and index, and the recorded remote
    // URL digest. Containing refs stay as recorded; only HEAD moves.
    let name = checkout
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let raw_path = checkout
        .get("path")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let path = cfg.root.join(raw_path);
    let top = git(&path, &["rev-parse", "--show-toplevel"])?;
    if Path::new(top.trim()) != path {
        return Err(format!(
            "checkout path is not its Git worktree root: {}",
            path.display()
        ));
    }
    let head_out = git(&path, &["rev-parse", "--verify", "HEAD^{commit}"])?;
    let head = head_out.trim().to_string();
    if head.len() != 40 || !head.chars().all(|ch| ch.is_ascii_hexdigit()) {
        return Err(format!(
            "checkout HEAD is not a full commit: {}",
            path.display()
        ));
    }
    let branch_out = git(&path, &["symbolic-ref", "--quiet", "--short", "HEAD"])?;
    let branch = branch_out.trim();
    let recorded_branch = checkout
        .get("branch")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if branch != recorded_branch {
        return Err(format!(
            "checkout {name} branch changed: expected {recorded_branch}, found {branch}; preserve it and update the record before reclaim"
        ));
    }
    for state_name in [
        "MERGE_HEAD",
        "CHERRY_PICK_HEAD",
        "REVERT_HEAD",
        "BISECT_LOG",
        "rebase-apply",
        "rebase-merge",
        "sequencer",
    ] {
        let out = git(&path, &["rev-parse", "--git-path", state_name])?;
        let candidate = {
            let raw = out.trim();
            if Path::new(raw).is_absolute() {
                PathBuf::from(raw)
            } else {
                path.join(raw)
            }
        };
        if candidate.exists() || candidate.is_symlink() {
            return Err(format!(
                "checkout {name} has an unfinished Git operation at {}; complete or abort it before reclaim",
                candidate.display()
            ));
        }
    }
    let replacements = git(
        &path,
        &["for-each-ref", "--format=%(refname)", "refs/replace/"],
    )?;
    if !replacements.trim().is_empty() {
        return Err(format!(
            "checkout contains replacement refs: {}",
            replacements.lines().next().unwrap_or_default()
        ));
    }
    let remote = checkout
        .get("remote")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let url_out = git(&path, &["remote", "get-url", "--all", remote])?;
    let urls: Vec<&str> = url_out.lines().collect();
    if urls.len() != 1 {
        return Err(format!(
            "remote {remote:?} must have exactly one non-empty fetch URL"
        ));
    }
    let digest = format!("{:x}", Sha256::digest(urls[0].as_bytes()));
    if digest
        != checkout
            .get("remote_url_sha256")
            .and_then(Value::as_str)
            .unwrap_or_default()
    {
        return Err(format!(
            "checkout {name} remote {remote} URL changed; restore the recorded remote before reclaim"
        ));
    }
    let _ = repository;
    let mut updated = checkout.clone();
    if let Some(object) = updated.as_object_mut() {
        object.insert("head".to_string(), json!(head));
    }
    Ok(updated)
}

pub(crate) fn latest_handoff_read(events: &[Value], record: &Value) -> Result<Option<Value>> {
    let slot = record
        .get("slot")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let generation = record
        .get("generation")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let mut latest: Option<Value> = None;
    for event in events {
        if event.get("kind").and_then(Value::as_str) != Some("handoff-read") {
            continue;
        }
        let payload = event.get("payload").cloned().unwrap_or(Value::Null);
        if payload.get("slot").and_then(Value::as_str) != Some(slot)
            || payload.get("generation").and_then(Value::as_i64) != Some(generation)
        {
            continue;
        }
        let digest = payload
            .get("sha256")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if digest.len() != 64 || !digest.chars().all(|ch| matches!(ch, '0'..='9' | 'a'..='f')) {
            return Err("handoff-read event sha256 is not a SHA-256 digest".to_string());
        }
        let source = payload.get("source").cloned().unwrap_or(Value::Null);
        let source_path = payload.get("source_path").cloned().unwrap_or(Value::Null);
        let source_identity = payload
            .get("source_identity")
            .cloned()
            .unwrap_or(Value::Null);
        let present = [
            !source.is_null(),
            !source_path.is_null(),
            !source_identity.is_null(),
        ];
        if present.iter().any(|flag| *flag) && !present.iter().all(|flag| *flag) {
            return Err("handoff-read event has incomplete source provenance".to_string());
        }
        if present[0] {
            let source_name = source.as_str().unwrap_or_default();
            if !matches!(source_name, "write-handoff" | "legacy-slot-file") {
                return Err("handoff-read event source is invalid".to_string());
            }
            if source_identity.get("sha256").and_then(Value::as_str) != Some(digest) {
                return Err("handoff-read source digest does not match its content".to_string());
            }
        }
        latest = Some(json!({
            "sha256": digest,
            "source": source,
            "source_path": source_path,
            "source_identity": source_identity,
            "sequence": event.get("sequence").cloned().unwrap_or(Value::Null),
        }));
    }
    Ok(latest)
}

pub(crate) fn write_journal(cfg: &Cfg, selected: &str, journal: &Value) -> Result<()> {
    ensure_event_log(Some(&cfg.root), cfg, selected)?;
    append_event(
        cfg,
        selected,
        "operation-progress-recorded",
        json!({
            "slot": journal.get("slot").cloned().unwrap_or(Value::Null),
            "operation": journal.get("kind").cloned().unwrap_or(Value::Null),
            "journal_path": format!("ACTIVE.{selected}.journal"),
            "journal": journal,
        }),
    )?;
    atomic_write_json(
        &cfg.control.join(format!("ACTIVE.{selected}.journal")),
        journal,
    )
}

pub(crate) fn clear_journal(cfg: &Cfg, selected: &str, journal: &Value) -> Result<()> {
    ensure_event_log(Some(&cfg.root), cfg, selected)?;
    append_event(
        cfg,
        selected,
        "operation-completed",
        json!({
            "slot": journal.get("slot").cloned().unwrap_or(Value::Null),
            "operation": journal.get("kind").cloned().unwrap_or(Value::Null),
            "journal_path": format!("ACTIVE.{selected}.journal"),
        }),
    )?;
    let path = cfg.control.join(format!("ACTIVE.{selected}.journal"));
    if path.exists() || path.is_symlink() {
        std::fs::remove_file(&path).map_err(|error| {
            format!("cannot clear operation journal {}: {error}", path.display())
        })?;
    }
    Ok(())
}

fn operation_id() -> Result<String> {
    use std::io::Read as _;
    let mut bytes = [0_u8; 16];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut file| file.read_exact(&mut bytes))
        .map_err(|error| format!("cannot draw a removal fence id: {error}"))?;
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

/// The publication gate the oracle's `_resolve_handoff_artifact`
/// applies before a sidecar may act as removal authority: a
/// write-handoff sidecar must byte-match a completed owner-authenticated
/// write intent; a legacy projection must not supersede an intent and
/// needs its own provenance-bearing read.
pub(crate) fn assert_sidecar_publication(
    events: &[Value],
    slot: &str,
    generation: i64,
    artifact: &Value,
) -> Result<()> {
    let publication = crate::handoff_write::publication(events, slot, generation);
    if artifact.get("source").and_then(Value::as_str) == Some("write-handoff") {
        match publication {
            Some((_sequence, intended, completed)) if intended == *artifact => {
                if !completed {
                    return Err(format!(
                        "slot {slot} handoff publication is incomplete; preserve the sidecar and have its exact owner retry write-handoff"
                    ));
                }
            }
            _ => {
                return Err(format!(
                    "slot {slot} handoff sidecar has no matching owner-authenticated publication intent; preserve it for manual review"
                ));
            }
        }
        return Ok(());
    }
    if let Some((_sequence, _intended, completed)) = publication {
        let state = if completed {
            "completed"
        } else {
            "outstanding"
        };
        return Err(format!(
            "slot {slot} has a {state} owner-authenticated write intent; legacy sidecar recovery cannot supersede it"
        ));
    }
    let matched = events.iter().any(|event| {
        if event.get("kind").and_then(Value::as_str) != Some("handoff-read") {
            return false;
        }
        let payload = event.get("payload").cloned().unwrap_or(Value::Null);
        payload.get("slot").and_then(Value::as_str) == Some(slot)
            && payload.get("generation").and_then(Value::as_i64) == Some(generation)
            && payload.get("sha256") == artifact.get("sha256")
            && payload.get("contents_utf8") == artifact.get("contents_utf8")
            && payload.get("source").and_then(Value::as_str) == Some("legacy-slot-file")
            && payload.get("source_path") == artifact.get("source_path")
            && payload.get("source_identity") == artifact.get("source_identity")
    });
    if !matched {
        return Err(format!(
            "slot {slot} projected legacy sidecar has no matching provenance-bearing read; preserve it for manual review"
        ));
    }
    Ok(())
}

pub(crate) fn read_matches_artifact(read: &Value, artifact: &Value) -> bool {
    read.get("sha256") == artifact.get("sha256")
        && read.get("source") == artifact.get("source")
        && read.get("source_path") == artifact.get("source_path")
        && read.get("source_identity") == artifact.get("source_identity")
}

/// Move an archived slot's read handoff sidecar to durable
/// identity-bound retired storage, mirroring the Python
/// `_remove_handoff_sidecar_after_archive`. Idempotent: an existing
/// retired artifact is validated against the recorded read digest.
#[allow(clippy::too_many_arguments)]
fn retire_handoff_sidecar(
    cfg: &Cfg,
    selected: &str,
    slot: &str,
    slot_path: &Path,
    generation: i64,
    recorded_digest: Option<&str>,
) -> Result<()> {
    let sidecar = sidecar_path(&cfg.control, selected, slot, generation);
    let name = sidecar
        .file_name()
        .map(|item| item.to_string_lossy().into_owned())
        .unwrap_or_default();
    let digest = format!("{:x}", Sha256::digest(name.as_bytes()));
    let prefix = format!("HANDOFF-RETIRED.{}.", &digest[..16]);
    let mut retired_paths: Vec<PathBuf> = std::fs::read_dir(&cfg.control)
        .map_err(|error| format!("cannot list control directory: {error}"))?
        .filter_map(std::result::Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .map(|item| item.to_string_lossy().starts_with(&prefix))
                .unwrap_or(false)
        })
        .collect();
    retired_paths.sort();
    if retired_paths.len() > 1 {
        return Err(format!(
            "multiple retired handoff sidecars exist for slot {slot}"
        ));
    }
    if let Some(retired) = retired_paths.into_iter().next() {
        if sidecar.exists() || sidecar.is_symlink() {
            return Err(format!(
                "handoff sidecar was replaced during archived cleanup for slot {slot}; preserve both {} and {}",
                sidecar.display(),
                retired.display()
            ));
        }
        let retired_name = retired
            .file_name()
            .map(|item| item.to_string_lossy().into_owned())
            .unwrap_or_default();
        let parts: Vec<&str> = retired_name[prefix.len()..].split('.').collect();
        let lower_hex = |text: &str| {
            !text.is_empty() && text.chars().all(|ch| matches!(ch, '0'..='9' | 'a'..='f'))
        };
        let parsed = (parts.len() == 5
            && parts[4] == "json"
            && lower_hex(parts[0])
            && lower_hex(parts[1])
            && parts[2].len() == 64
            && lower_hex(parts[2])
            && parts[3].len() == 64
            && lower_hex(parts[3]))
        .then(|| {
            (
                u64::from_str_radix(parts[0], 16).ok(),
                u64::from_str_radix(parts[1], 16).ok(),
                parts[2].to_string(),
                parts[3].to_string(),
            )
        });
        let Some((Some(device), Some(inode), name_digest, name_file_hash)) = parsed else {
            return Err(format!(
                "invalid retired handoff sidecar: {}",
                retired.display()
            ));
        };
        let (contents, identity) =
            read_regular_file_identity(&retired, "retired handoff sidecar", SIDECAR_BYTES_LIMIT)?;
        if identity.device != device
            || identity.inode != inode
            || recorded_digest != Some(name_digest.as_str())
            || identity.sha256 != name_file_hash
        {
            return Err(format!(
                "retired handoff sidecar identity changed: {}",
                retired.display()
            ));
        }
        let artifact = validate_sidecar(
            cfg, selected, slot, slot_path, generation, &sidecar, &contents, identity,
        )?;
        if recorded_digest != artifact.value.get("sha256").and_then(Value::as_str) {
            return Err(format!(
                "retired handoff sidecar does not match the exact read for slot {slot}; preserve it and run 'wrkslots recover'"
            ));
        }
        return Ok(());
    }
    let Some(artifact) = load_sidecar_artifact(cfg, selected, slot, slot_path, generation)? else {
        return Ok(());
    };
    let artifact_sha = artifact
        .value
        .get("sha256")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    if recorded_digest != Some(artifact_sha.as_str()) {
        return Err(format!(
            "handoff sidecar changed before archived cleanup for slot {slot}; preserve it and run 'wrkslots recover'"
        ));
    }
    let identity = &artifact.storage_identity;
    let retired = cfg.control.join(format!(
        "{prefix}{:x}.{:x}.{}.{}.json",
        identity.device, identity.inode, artifact_sha, identity.sha256
    ));
    if retired.exists() || retired.is_symlink() {
        return Err(format!(
            "retired handoff destination already exists for slot {slot}: {}",
            retired.display()
        ));
    }
    rustix::fs::renameat_with(
        rustix::fs::CWD,
        &sidecar,
        rustix::fs::CWD,
        &retired,
        rustix::fs::RenameFlags::NOREPLACE,
    )
    .map_err(|error| {
        format!(
            "cannot quarantine handoff sidecar {}: {error}",
            sidecar.display()
        )
    })?;
    let directory = std::fs::File::open(&cfg.control)
        .map_err(|error| format!("cannot fsync directory {}: {error}", cfg.control.display()))?;
    directory
        .sync_all()
        .map_err(|error| format!("cannot fsync directory {}: {error}", cfg.control.display()))?;
    let (contents, retired_identity) =
        read_regular_file_identity(&retired, "retired handoff sidecar", SIDECAR_BYTES_LIMIT)?;
    let retired_artifact = validate_sidecar(
        cfg,
        selected,
        slot,
        slot_path,
        generation,
        &sidecar,
        &contents,
        retired_identity,
    )?;
    if retired_artifact.storage_identity.device != identity.device
        || retired_artifact.storage_identity.inode != identity.inode
        || retired_artifact.storage_identity.size != identity.size
        || retired_artifact.storage_identity.sha256 != identity.sha256
        || retired_artifact.value.get("sha256").and_then(Value::as_str)
            != Some(artifact_sha.as_str())
    {
        return Err(format!(
            "retired handoff sidecar identity changed at its archive boundary for slot {slot}; preserved it for inspection"
        ));
    }
    if sidecar.exists() || sidecar.is_symlink() {
        return Err(format!(
            "handoff sidecar pathname was replaced during cleanup for slot {slot}; preserved both identities for recovery"
        ));
    }
    Ok(())
}

/// One removal validated and planned with no mutation locks held (#1287).
struct PreparedRemove {
    record: Value,
    salvage: Vec<Value>,
    answer_state: String,
    answer_detail: String,
    release_present: bool,
    owner_state: String,
    heartbeat_age: i64,
    agent: String,
    latest_read: Option<Value>,
    collected_outputs: Option<crate::outputs::CollectedRecord>,
}

/// One directory's filesystem device, for the mount-boundary seam (#2718).
fn directory_device(path: &Path) -> Option<u64> {
    use std::os::unix::fs::MetadataExt as _;
    std::fs::symlink_metadata(path)
        .ok()
        .map(|metadata| metadata.dev())
}

/// CPU backstop for one scan, mirroring the Python default (#2718).
/// Measured with the Python scan 2026-12-03: 12.118 CPU-seconds worst
/// of two runs over a 255,100-directory same-filesystem fixture; the
/// 600 default is ~49x that (the >=10x rule), in both editions.
const UNDECLARED_SCAN_CPU_SECONDS: f64 = 600.0;

/// What one nested scan found (#2718). Mount and dead entries
/// carry the errno that filed them, when there is one.
struct NestedScanOutcome {
    found: Option<(PathBuf, PathBuf, PathBuf)>,
    mounts: Vec<(PathBuf, Option<i32>)>,
    dead: Vec<(PathBuf, Option<i32>)>,
    budget_refusal: Option<String>,
}

/// Whether one listed entry is a directory for the scan.
///
/// A type that cannot be read counts as a directory, never silently
/// as a non-directory. The caller then reads the entry's device: a
/// failing read files it with its errno (ENOENT for one that
/// vanished). After a read that succeeds it is judged like any
/// directory: on another device it is a crossed mount; otherwise it
/// is listed (through the link, for a symlink), and whatever then
/// cannot be listed, a regular file for one (ENOTDIR), is filed by
/// that listing.
fn entry_is_dir(kind: std::io::Result<std::fs::FileType>) -> bool {
    match kind {
        Ok(kind) => kind.is_dir(),
        Err(_) => true,
    }
}

/// List one directory for the scan: (name, path, is_dir), sorted.
///
/// An entry whose type cannot be read is pushed as a directory (see
/// [`entry_is_dir`]), never silently as a non-directory.
fn read_directory(path: &Path) -> std::io::Result<Vec<(String, PathBuf, bool)>> {
    read_directory_with(path, &open_directory, &std::fs::DirEntry::file_type)
}

/// Open one directory for listing: the lister's production open.
fn open_directory(path: &Path) -> std::io::Result<std::fs::ReadDir> {
    std::fs::read_dir(path)
}

/// The body of [`read_directory`], with its open and its entry-type
/// read passed in, so tests can inject errors that no healthy local
/// filesystem gives (#2757).
fn read_directory_with(
    path: &Path,
    open: &dyn Fn(&Path) -> std::io::Result<std::fs::ReadDir>,
    kind_of: &dyn Fn(&std::fs::DirEntry) -> std::io::Result<std::fs::FileType>,
) -> std::io::Result<Vec<(String, PathBuf, bool)>> {
    let entries = open(path)?;
    let mut names: Vec<(String, PathBuf, bool)> = Vec::new();
    for entry in entries {
        let entry = entry?;
        let entry_path = entry.path();
        let is_dir = entry_is_dir(kind_of(&entry));
        names.push((
            entry.file_name().to_string_lossy().into_owned(),
            entry_path,
            is_dir,
        ));
    }
    names.sort();
    Ok(names)
}

/// The scan's directory lister seam (#2757).
type DirectoryLister = dyn Fn(&Path) -> std::io::Result<Vec<(String, PathBuf, bool)>>;

/// Whether a device-read failure is a dead-mount errno (#2757).
fn device_failure_is_dead(error: &std::io::Error) -> bool {
    crate::storage_state::is_dead_mount_errno(error.raw_os_error())
}

/// The errno suffix of a scan refusal text, when there is one.
fn errno_text(error: Option<i32>) -> String {
    error
        .map(|number| {
            let name = match number {
                1 => " EPERM",
                2 => " ENOENT",
                5 => " EIO",
                13 => " EACCES",
                19 => " ENODEV",
                20 => " ENOTDIR",
                30 => " EROFS",
                36 => " ENAMETOOLONG",
                40 => " ELOOP",
                107 => " ENOTCONN",
                112 => " EHOSTDOWN",
                116 => " ESTALE",
                _ => "",
            };
            format!(" (errno {number}{name})")
        })
        .unwrap_or_default()
}

/// The dead-mount refusal for one scan dead point (#2718, #2757).
fn dead_mount_refusal(point: &Path, slot: &str, error: Option<i32>) -> String {
    format!(
        "dead FUSE entry at {}, owning slot {slot}{}; unmount the dead FUSE entry at {} from this mount namespace (or restart the sandbox that holds the slave copy), then rerun; the entry belongs to its owning slot's lifecycle, so no other slot's command repairs or removes it",
        point.display(),
        errno_text(error),
        point.display()
    )
}

/// The refusal for a slot directory missing when the scan starts
/// (#2757): it may be a mount that vanished, so the removal refuses;
/// a directory that is really gone has its row archived by the
/// absent-row recovery commands, not by a scan.
fn missing_slot_refusal(slot_dir: &Path, slot: &str) -> String {
    format!(
        "slot directory {} of target slot {slot} is missing{}; its contents cannot be proven disposable and nothing was deleted; if it is a mount that vanished, restore it, then rerun the removal; if the slot directory is really gone, archive the slot's row with 'wrkslots recover-absent-agent-row' (an agent slot) or 'wrkslots recover-absent-validate-rows' (a validation slot)",
        slot_dir.display(),
        errno_text(Some(2))
    )
}

/// The refusal for the first filed mount: the missing-slot text for
/// the slot directory itself failing ENOENT, else [`mount_refusal`].
fn filed_mount_refusal(
    mount: &Path,
    error: Option<i32>,
    slot_dir: &Path,
    slot: &str,
    declared: bool,
) -> String {
    if mount == slot_dir && error == Some(2) {
        return missing_slot_refusal(mount, slot);
    }
    mount_refusal(mount, slot, declared, error)
}

/// The refusal for one crossed mount the scan did not walk (#2718).
fn mount_refusal(mount: &Path, slot: &str, declared: bool, error: Option<i32>) -> String {
    if !declared && error.is_some() {
        // Filed by a failed lstat or listing, not by crossing a
        // mount boundary: say so (#2757, Python parity).
        return format!(
            "directory {} inside target slot {slot} could not be listed or inspected{}; its contents cannot be proven disposable and nothing was deleted; restore access to the named directory, then rerun the removal",
            mount.display(),
            errno_text(error)
        );
    }
    if declared {
        format!(
            "declared checkout {} inside target slot {slot} could not be inspected{}; its contents cannot be proven disposable and nothing was deleted; restore access to the named checkout, then rerun the removal",
            mount.display(),
            errno_text(error)
        )
    } else {
        format!(
            "mounted tree {} inside target slot {slot} is declared by no record{}; its contents were not walked and cannot be proven disposable; declare the worktree with 'wrkslots adopt-checkout SLOT --repo <name>=<path> --coordinator-pid PID --expected-generation N' or move it out of the slot with 'git worktree move' before retrying removal; if the mounted tree is not a worktree, delete the mounted tree or move it out of the slot before retrying removal",
            mount.display(),
            errno_text(error)
        )
    }
}

/// Scan for an undeclared nested linked worktree without descending
/// across a mount boundary (#2718, mirroring the Python scan).
///
/// Returns, in a `NestedScanOutcome`, the first candidate
/// `(path, repository, common)`, every undeclared mount root
/// crossed, every dead-mount point found, and a budget refusal when
/// the CPU backstop (or its wall hang backstop) is spent. Only the
/// slot's own *Eden* checkouts may be pruned at a mount boundary
/// (their root `.git` file is still probed, no descent): a declared
/// *Git* checkout on its own mount is walked exactly as before,
/// because teardown deletes through it. Any other crossed mount —
/// and any directory or entry the scan cannot list or inspect (a
/// failed listing, device read, or `.git` marker lstat other than
/// ENOENT; a vanished entry included, a slot root already missing,
/// and a directory whose listing fails ENOENT twice) — is reported
/// so the caller refuses it fail-closed by name. Accepted residual,
/// as in Python: a linked worktree of a repository declared by no
/// record, hidden deep inside a *declared Eden* mount, is not seen.
/// Neither backstop can interrupt one blocked syscall (an lstat into
/// a hung FUSE daemon), which is no worse than before, when the walk
/// had no bound at all.
#[allow(clippy::too_many_arguments)]
fn scan_undeclared_nested_linked(
    slot_dir: &Path,
    declared: &BTreeSet<PathBuf>,
    eden: &BTreeSet<PathBuf>,
    device_of: &dyn Fn(&Path) -> Option<u64>,
    list_of: &DirectoryLister,
    cpu_budget: f64,
) -> NestedScanOutcome {
    let cpu_started = crate::audit_state::process_cpu_seconds();
    let wall_started = std::time::Instant::now();
    let mut candidates: Vec<(PathBuf, PathBuf, PathBuf)> = Vec::new();
    let mut unreadable: Vec<PathBuf> = Vec::new();
    let mut mounts: Vec<(PathBuf, Option<i32>)> = Vec::new();
    let mut dead: Vec<(PathBuf, Option<i32>)> = Vec::new();
    // (directory, its device, its parent's device)
    let mut pending: Vec<(PathBuf, Option<u64>, Option<u64>)> =
        vec![(slot_dir.to_path_buf(), device_of(slot_dir), None)];
    if device_of(slot_dir).is_none() {
        match std::fs::symlink_metadata(slot_dir) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                // A slot root that is simply gone can be a vanished
                // mount: refuse, never pass (#2757, liaison 1720).
                return NestedScanOutcome {
                    found: None,
                    mounts: vec![(slot_dir.to_path_buf(), error.raw_os_error())],
                    dead,
                    budget_refusal: None,
                };
            }
            Err(error) if device_failure_is_dead(&error) => {
                return NestedScanOutcome {
                    found: None,
                    mounts,
                    dead: vec![(slot_dir.to_path_buf(), error.raw_os_error())],
                    budget_refusal: None,
                };
            }
            Err(error) => {
                return NestedScanOutcome {
                    found: None,
                    mounts: vec![(slot_dir.to_path_buf(), error.raw_os_error())],
                    dead,
                    budget_refusal: None,
                }
            }
            _ => {
                return NestedScanOutcome {
                    found: None,
                    mounts: vec![(slot_dir.to_path_buf(), None)],
                    dead,
                    budget_refusal: None,
                }
            }
        }
    }
    let mut visited: usize = 0;
    while let Some((directory, dir_device, parent_device)) = pending.pop() {
        visited += 1;
        if visited % 256 == 0 {
            let cpu = crate::audit_state::process_cpu_seconds() - cpu_started;
            let wall = wall_started.elapsed().as_secs_f64();
            if cpu > cpu_budget {
                return NestedScanOutcome {
                    found: None,
                    mounts,
                    dead,
                    budget_refusal: Some(format!(
                        "this removal's undeclared nested linked worktree scan used its {cpu_budget}-second CPU work budget for work before deletion at the undeclared nested linked worktree scan in target slot (CPU {cpu:.1} seconds, wall {wall:.1} seconds); nothing in the slot was deleted and the slot was kept; retry the removal, or remove it with the Python edition, whose '--scan-seconds' raises this bound"
                    )),
                };
            }
            let wall_budget = (10.0 * cpu_budget).max(300.0);
            if wall > wall_budget {
                return NestedScanOutcome {
                    found: None,
                    mounts,
                    dead,
                    budget_refusal: Some(format!(
                        "this removal's undeclared nested linked worktree scan exceeded its {wall_budget}-second wall-clock hang backstop before deletion at the undeclared nested linked worktree scan in target slot (CPU {cpu:.1} seconds, wall {wall:.1} seconds); nothing in the slot was deleted and the slot was kept; retry the removal, or remove it with the Python edition, whose '--scan-seconds' raises this bound"
                    )),
                };
            }
        }
        if visited % 4096 == 0 {
            eprintln!(
                "wrkslots: scanning {} for undeclared nested linked worktrees: {visited} directories checked",
                slot_dir.display()
            );
        }
        let crossed = matches!(
            (parent_device, dir_device),
            (Some(parent), Some(device)) if parent != device
        );
        if crossed && !eden.contains(&directory) && !declared.contains(&directory) {
            mounts.push((directory, None));
            continue;
        }
        let probe_only = crossed && eden.contains(&directory);
        if !probe_only {
            // A directory that cannot be listed is filed, never
            // skipped (#2757 MUST), a vanished one included.
            let names = match list_of(&directory) {
                Ok(names) => names,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    // A directory removed mid-scan: rescan it once;
                    // a still-failing rescan files it (#2757, 1695).
                    match list_of(&directory) {
                        Ok(names) => names,
                        Err(error) if device_failure_is_dead(&error) => {
                            dead.push((directory.clone(), error.raw_os_error()));
                            continue;
                        }
                        Err(error) => {
                            mounts.push((directory.clone(), error.raw_os_error()));
                            continue;
                        }
                    }
                }
                Err(error) if device_failure_is_dead(&error) => {
                    dead.push((directory.clone(), error.raw_os_error()));
                    continue;
                }
                Err(error) => {
                    mounts.push((directory.clone(), error.raw_os_error()));
                    continue;
                }
            };
            for (name, path, is_dir) in names {
                if is_dir && name != ".git" {
                    match device_of(&path) {
                        Some(device) => pending.push((path, Some(device), dir_device)),
                        None => match std::fs::symlink_metadata(&path) {
                            // Even a vanished entry refuses: it may
                            // have been a worktree a moment ago.
                            Err(error) if device_failure_is_dead(&error) => {
                                dead.push((path, error.raw_os_error()))
                            }
                            Err(error) => mounts.push((path, error.raw_os_error())),
                            _ => mounts.push((path, None)),
                        },
                    }
                }
            }
        }
        let marker = directory.join(".git");
        let metadata = match std::fs::symlink_metadata(&marker) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            // A .git marker that cannot even be stated can hide a
            // nested worktree: file its directory (#2757).
            Err(error) if device_failure_is_dead(&error) => {
                dead.push((directory.clone(), error.raw_os_error()));
                continue;
            }
            Err(error) => {
                mounts.push((directory.clone(), error.raw_os_error()));
                continue;
            }
        };
        if metadata.is_dir() {
            continue;
        }
        if declared.contains(&directory) && !probe_only {
            continue;
        }
        let gitdir = std::fs::read_to_string(&marker).ok().and_then(|text| {
            text.lines().find_map(|line| {
                line.strip_prefix("gitdir:").map(|raw| {
                    let named = PathBuf::from(raw.trim());
                    if named.is_absolute() {
                        named
                    } else {
                        directory.join(named)
                    }
                })
            })
        });
        let Some(gitdir) = gitdir else {
            unreadable.push(directory.clone());
            continue;
        };
        if gitdir.parent().and_then(Path::file_name) != Some(std::ffi::OsStr::new("worktrees")) {
            continue;
        }
        let mut common = gitdir
            .parent()
            .and_then(Path::parent)
            .map(Path::to_path_buf)
            .unwrap_or_default();
        if let Ok(named_common) = std::fs::read_to_string(gitdir.join("commondir")) {
            let named = PathBuf::from(named_common.trim());
            if !named.as_os_str().is_empty() {
                common = if named.is_absolute() {
                    named
                } else {
                    gitdir.join(named)
                };
            }
        }
        if common
            .components()
            .any(|part| part.as_os_str() == std::ffi::OsStr::new("modules"))
        {
            continue;
        }
        let repository = if common.file_name() == Some(std::ffi::OsStr::new(".git")) {
            common.parent().map(Path::to_path_buf).unwrap_or_default()
        } else {
            common.clone()
        };
        candidates.push((directory, repository, common));
    }
    candidates.sort();
    let found = candidates.into_iter().next().or_else(|| {
        unreadable
            .into_iter()
            .min()
            .map(|path| (path.clone(), path.clone(), path))
    });
    NestedScanOutcome {
        found,
        mounts,
        dead,
        budget_refusal: None,
    }
}

/// Refuse an undeclared nested linked worktree inside the slot (#2309).
///
/// A linked worktree is recognised by its `.git` file: the gitdir it
/// names lives under a `worktrees` directory of the owning repository's
/// common directory. Submodule pointers name a gitdir under `modules`
/// instead and keep their existing judging. Declared checkout paths
/// are exempt. This edition runs the same mount-pruned scan as Python
/// with its own CPU backstop (#2718); it refuses explicitly with the
/// same case-A wording so it never deletes cases B, C or D.
fn refuse_undeclared_nested_linked_worktree(
    cfg: &Cfg,
    record: &Value,
    slot: &str,
    slot_type: &str,
) -> Result<()> {
    let slot_dir = crate::active_state::record_value_slot_directory(cfg, slot, slot_type, record)?;
    let mut declared: BTreeSet<PathBuf> = BTreeSet::new();
    let mut eden: BTreeSet<PathBuf> = BTreeSet::new();
    if let Some(checkouts) = record.get("checkouts").and_then(Value::as_array) {
        for checkout in checkouts {
            if let Some(path) = checkout.get("path").and_then(Value::as_str) {
                declared.insert(cfg.root.join(path));
                if checkout.get("vcs").and_then(Value::as_str) == Some("eden") {
                    eden.insert(cfg.root.join(path));
                }
            }
        }
    }
    let outcome = scan_undeclared_nested_linked(
        &slot_dir,
        &declared,
        &eden,
        &directory_device,
        &read_directory,
        UNDECLARED_SCAN_CPU_SECONDS,
    );
    let NestedScanOutcome {
        found,
        mounts,
        dead,
        budget_refusal,
    } = outcome;
    if let Some(refusal) = budget_refusal {
        return Err(refusal);
    }
    if let Some((path, repository, common)) = found {
        return Err(format!(
            "source repository {} (Git common directory {}) registers unexpected path {} inside target slot {slot}; declare the worktree with 'wrkslots adopt-checkout SLOT --repo <name>=<path> --coordinator-pid PID --expected-generation N' or move it out of the slot with 'git worktree move' before retrying removal; undeclared nested linked worktree removal stays with the Python edition for now",
            repository.display(),
            common.display(),
            path.display()
        ));
    }
    if let Some((point, error)) = dead.iter().min() {
        return Err(dead_mount_refusal(point, slot, *error));
    }
    if let Some((mount, error)) = mounts.iter().min() {
        // A declared checkout that could not be inspected is neither
        // a dead FUSE entry nor an undeclared tree.
        let is_declared = declared.contains(mount) || eden.contains(mount);
        return Err(filed_mount_refusal(
            mount,
            *error,
            &slot_dir,
            slot,
            is_declared,
        ));
    }
    Ok(())
}

/// Run the configured `pre_remove_hooks` in every present checkout
/// before any removal mutation. A hook that fails to start or exits
/// non-zero refuses the removal, so nothing is salvaged or removed.
fn run_pre_remove_hooks(
    cfg: &Cfg,
    config: &Value,
    record: &Value,
    slot: &str,
    slot_type: &str,
) -> Result<()> {
    let hooks = crate::config_validate::pre_remove_hooks_for(config, slot_type);
    if hooks.is_empty() {
        return Ok(());
    }
    let checkouts = record
        .get("checkouts")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let agent = record
        .get("agent")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let generation = record
        .get("generation")
        .and_then(Value::as_i64)
        .unwrap_or(0)
        .to_string();
    const CLEARED: [&str; 8] = [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_COMMON_DIR",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_NAMESPACE",
        "GIT_PREFIX",
    ];
    for checkout in &checkouts {
        let name = checkout
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let rel = checkout
            .get("path")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let branch = checkout
            .get("branch")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let head = checkout
            .get("head")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let path = cfg.root.join(rel);
        for (hook_index, hook) in hooks.iter().enumerate() {
            if !path.is_dir() {
                continue;
            }
            let mut command = Command::new("/bin/sh");
            command.args(["-c", hook]).current_dir(&path).env_clear();
            for (key, value) in crate::config_validate::caller_env() {
                if !crate::config_validate::env_key_matches(&key, |name| CLEARED.contains(&name)) {
                    command.env(key, value);
                }
            }
            command
                .env("WRKSLOTS_PROJECT_ROOT", &cfg.root)
                .env("WRKSLOTS_SLOT", slot)
                .env("WRKSLOTS_CHECKOUT", &path)
                .env("WRKSLOTS_CHECKOUT_NAME", name)
                .env("WRKSLOTS_SLOT_TYPE", slot_type)
                .env("WRKSLOTS_AGENT", agent)
                .env("WRKSLOTS_GENERATION", &generation)
                .env("WRKSLOTS_BRANCH", branch)
                .env("WRKSLOTS_HEAD", head);
            let output = command.output().map_err(|error| {
                format!(
                    "pre-remove hook {} for checkout {name} could not start: {error}. state: REFUSED -- no checkout was salvaged or removed",
                    hook_index + 1
                )
            })?;
            if !output.status.success() {
                let code = output.status.code().unwrap_or(-1);
                let stderr = String::from_utf8_lossy(&output.stderr);
                let stdout = String::from_utf8_lossy(&output.stdout);
                let first_line = stderr
                    .trim()
                    .lines()
                    .next()
                    .or_else(|| stdout.trim().lines().next());
                let suffix = match first_line {
                    Some(line) if !line.is_empty() => format!(": {line}"),
                    _ => String::new(),
                };
                return Err(format!(
                    "pre-remove hook {} for checkout {name} failed with rc {code}{suffix}. state: REFUSED -- no checkout was salvaged or removed",
                    hook_index + 1
                ));
            }
        }
    }
    Ok(())
}

/// Lock-free candidate validation for `remove_slot` (#1287): the fleet
/// validation, the state-home reclaim preparation, the storage and
/// handoff gates, the salvage gates and the process-use census all run
/// here, before the mutation locks are taken. The locked commit only
/// re-checks that this slot's record is unchanged (#1857).
#[allow(clippy::too_many_arguments)]
fn prepare_remove(
    root: Option<&Path>,
    cfg: &Cfg,
    selected: &str,
    config: &Value,
    slot: &str,
    expected_generation: i64,
    coordinator_pid: i64,
    ignored_mode: IgnoredMode,
    allow_unresolvable: bool,
    owner: Option<&Identity>,
) -> Result<PreparedRemove> {
    validate_global(root, cfg)?;
    let active = active_document(root, cfg, selected)?;
    let record = active
        .get("slots")
        .and_then(Value::as_array)
        .and_then(|slots| {
            slots
                .iter()
                .find(|item| item.get("slot").and_then(Value::as_str) == Some(slot))
        })
        .cloned()
        .ok_or_else(|| format!("slot '{slot}' is not active on machine {selected}"))?;
    crate::finish_write::register_foreign_commons(cfg, &record);
    // Point-of-use skew check (#1788): refuse before salvage work.
    let parsed = crate::active_state::record_from_obj(&record, "active record")?;
    crate::active_state::assert_record_actable(&parsed, "remove")?;
    let generation = record
        .get("generation")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    if generation != expected_generation {
        return Err(format!(
            "stale generation for slot {slot}: expected {expected_generation}, current {generation}"
        ));
    }
    let slot_type = record
        .get("slot_type")
        .and_then(Value::as_str)
        .unwrap_or("agent")
        .to_string();
    if slot_type != "agent" {
        return Err(format!(
            "remove for slot type '{slot_type}' stays with the Python edition for now"
        ));
    }
    refuse_eden_remove(&record, slot)?;
    crate::reclaim_state::prepare_reclaim(&cfg.control, &slot_type, slot)?;
    refuse_target_storage(root, slot)?;
    refuse_undeclared_nested_linked_worktree(cfg, &record, slot, &slot_type)?;
    let events = load_event_chain(&cfg.control.join(format!("EVENTS.{selected}")), selected)?;
    {
        let hold = current_hold(root, cfg, selected, slot)?;
        if !hold.is_null() {
            return Err(format!(
                "slot {slot} is held: {}",
                hold.get("reason")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
            ));
        }
    }
    run_pre_remove_hooks(cfg, config, &record, slot, &slot_type)?;
    let (_present, expired, heartbeat_age) = heartbeat_expired(&record)?;
    let owner_value = record.get("owner").cloned().unwrap_or(Value::Null);
    let owner_absent = owner_value.is_null();
    let owner_identity: Option<Identity> = if owner_absent {
        None
    } else {
        Some(identity_of(&owner_value))
    };
    if let Some(owner) = owner {
        if owner_identity.as_ref() != Some(owner) {
            return Err(format!(
                "--owner-pid {} is not the assigned owner of slot {slot}; only its recorded owner may invoke removal as owner. state: REFUSED -- no checkout was salvaged or removed",
                owner.pid
            ));
        }
    }
    let (owner_state, owner_detail) = process_state(owner_identity.as_ref());
    let _ = owner_detail;
    let release = release_in_effect(cfg, &record, &events)?;
    let answer = liveness_answer(cfg, config, &record)?;
    if release.is_none() {
        if owner_state == "live" {
            return Err(
                "owner consent and attested removal stay with the Python edition for now"
                    .to_string(),
            );
        }
        if answer.state == "alive" {
            return Err(format!(
                "registered liveness authority reports owner alive: {}; let the owner finish or stop, then rerun remove after the time-to-live expires",
                answer.detail
            ));
        }
        if answer.state != "dead" {
            if answer.state == "unregistered" && owner_state == "dead" && !owner_absent {
                return Err(
                    "coordinator-attested removal of an unregistered agent stays with the Python edition for now"
                        .to_string(),
                );
            }
            let lower_detail = answer.detail.to_lowercase();
            let pane_scoped = answer.state == "unverifiable"
                && lower_detail.contains("pane")
                && !lower_detail.contains("archived-record-pane");
            if !pane_scoped {
                return Err(format!(
                    "registered liveness authority is {}: {}; unknown ownership is not a free slot",
                    answer.state, answer.detail
                ));
            }
            let pane_slot_path =
                crate::active_state::record_value_slot_directory(cfg, slot, &slot_type, &record)?;
            if let Some((pid, kind, token)) = process_naming_slot(&pane_slot_path) {
                return Err(format!(
                    "the unattributed pane may be using slot {slot}: live process {pid} names the slot in its {kind}: {token}; stop it and retry"
                ));
            }
        }
        if owner_state != "dead" && !owner_absent {
            return Err(format!(
                "remove requires a proven-dead recorded owner; owner is {owner_state}: {owner_detail}"
            ));
        }
        if !expired {
            return Err(format!(
                "heartbeat for slot {slot} has not expired; wait for its TTL or have the owner stop cleanly"
            ));
        }
    }
    let slot_path =
        crate::active_state::record_value_slot_directory(cfg, slot, &slot_type, &record)?;
    assert_slot_contents(cfg, &record)?;
    // The output-removal gate (#3344), read from the declaration and the
    // receipt themselves. The dead-owner path needs no handoff, so the
    // handoff's copy can't be what removal trusts, and a file that
    // changed after finish has to refuse here however clean finish found
    // it. This runs before the sidecar and salvage work, so nothing is
    // archived for a slot that isn't going anywhere.
    let collected_outputs = crate::outputs::require_collected(cfg, &record, "nothing was removed")?;
    if collected_outputs
        .as_ref()
        .is_some_and(|collected| !collected.outputs.is_empty())
    {
        // The salvage receipt will carry the collected triples, which is
        // a level-4 record like the handoff field.
        assert_writer_level(config, 4, "handoff collected-outputs accounting")?;
    }
    let sidecar = load_sidecar_artifact(cfg, selected, slot, &slot_path, generation)?;
    let legacy_handoff = slot_path.join("HANDOFF.md");
    if legacy_handoff.exists() || legacy_handoff.is_symlink() {
        return Err(
            "legacy HANDOFF.md quarantine stays with the Python edition for now".to_string(),
        );
    }
    let latest_read = latest_handoff_read(&events, &record)?;
    if sidecar.is_none() {
        if let Some((_sequence, _intended, completed)) =
            crate::handoff_write::publication(&events, slot, generation)
        {
            let (state, remedy) = if completed {
                ("completed", "restore the exact completed sidecar")
            } else {
                (
                    "outstanding",
                    "have the exact owner retry write-handoff or recover its authenticated temp",
                )
            };
            return Err(format!(
                "slot {slot} has a {state} owner-authenticated handoff write intent but no canonical sidecar; preserve the slot and {remedy}"
            ));
        }
    }
    if let Some(artifact) = &sidecar {
        assert_sidecar_publication(&events, slot, generation, &artifact.value)?;
    }
    match (&sidecar, &latest_read) {
        (Some(artifact), Some(read)) if read_matches_artifact(read, &artifact.value) => {}
        (Some(_), _) => {
            return Err(format!(
                "slot {slot} contains an unread HANDOFF.md or handoff sidecar. state: REFUSED -- no checkout was salvaged or removed. remedy: run 'wrkslots read-handoff {slot} --coordinator-authorized --coordinator-pid <current-coordinator-pid>' and read its output, then retry remove"
            ));
        }
        (None, Some(_)) => {
            return Err(format!(
                "slot {slot} handoff artifact disappeared after it was read; restore the exact generation-bound sidecar or legacy HANDOFF.md"
            ));
        }
        (None, None) => {}
    }
    let mut salvage: Vec<Value> = Vec::new();
    let handoff_value = record.get("handoff").cloned().unwrap_or(Value::Null);
    for checkout in record
        .get("checkouts")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
    {
        let repository_raw = checkout
            .get("repository")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let (_stored, repository) = stored_repository_path(cfg, repository_raw)?;
        let ignored_context = IgnoredContext {
            machine: selected,
            slot,
            generation,
            archive_root: &cfg.control,
        };
        let checkout_outputs = crate::outputs::entries_for_checkout(
            collected_outputs.as_ref(),
            checkout
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or_default(),
        );
        salvage.push(salvage_gate(
            cfg,
            config,
            &checkout,
            &repository,
            ignored_mode,
            &ignored_context,
            &handoff_value,
            slot,
            allow_unresolvable,
            checkout_outputs.as_deref(),
        )?);
    }
    assert_slot_unused(&slot_path, coordinator_pid, owner.is_some())?;
    let agent = record
        .get("agent")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    Ok(PreparedRemove {
        record,
        salvage,
        answer_state: answer.state,
        answer_detail: answer.detail,
        release_present: release.is_some(),
        owner_state,
        heartbeat_age,
        agent,
        latest_read,
        collected_outputs,
    })
}

/// One `remove` request: who asks, which slot generation they
/// judged, and how ignored files, unresolvable history, and caller
/// remote proofs (#2947) are handled.
pub(crate) struct RemoveSlotRequest<'a> {
    pub(crate) root: Option<&'a Path>,
    pub(crate) machine_override: Option<&'a str>,
    pub(crate) slot: &'a str,
    pub(crate) coordinator_pid: i64,
    pub(crate) owner_pid: Option<i64>,
    pub(crate) expected_generation: i64,
    pub(crate) ignored_mode: IgnoredMode,
    pub(crate) allow_unresolvable: bool,
    pub(crate) remote_proof_paths: &'a [PathBuf],
}

/// Remove and archive the named slot.
pub(crate) fn remove_slot(request: RemoveSlotRequest<'_>) -> Result<Value> {
    require_fixture()?;
    let proofs: Vec<crate::finish_write::RemoteProof> = request
        .remote_proof_paths
        .iter()
        .map(|path| crate::finish_write::load_remote_proof(path))
        .collect::<Result<Vec<_>>>()?;
    for proof in &proofs {
        eprintln!(
            "remote proof url={} refs={} sha256={} captured_at={}",
            proof.url,
            proof.refs.len(),
            proof.sha256,
            proof.captured_at
        );
    }
    crate::finish_write::set_remote_proofs(proofs);
    let result = remove_slot_inner(request);
    crate::finish_write::clear_remote_proofs();
    result
}

fn remove_slot_inner(request: RemoveSlotRequest<'_>) -> Result<Value> {
    let RemoveSlotRequest {
        root,
        machine_override,
        slot,
        coordinator_pid,
        owner_pid,
        expected_generation,
        ignored_mode,
        allow_unresolvable,
        remote_proof_paths: _,
    } = request;
    let host_context = [
        "WRKSLOTS_REMOVE_RUNNER_PID",
        "WRKSLOTS_REMOVE_COORDINATOR_START_TICKS",
        "WRKSLOTS_REMOVE_PROOF_FD",
        "WRKSLOTS_REMOVE_OWNER_START_TICKS",
        "WRKSLOTS_REMOVE_OWNER_PROOF_FD",
    ]
    .iter()
    .filter(|name| std::env::var_os(name).is_some())
    .count();
    if owner_pid.is_some() && host_context != 0 {
        return Err(
            "host-context removal, owner proof included, stays with the Python edition for now"
                .to_string(),
        );
    }
    if host_context >= 3 {
        return Err("host-context removal stays with the Python edition for now".to_string());
    }
    if host_context != 0 {
        return Err(
            "host-context removal requires runner PID, coordinator generation, and proof FD"
                .to_string(),
        );
    }
    let (cfg, selected) = load_cfg(root, machine_override)?;
    // The helper that keeps reader_floor and writer_ceiling (#3344), so
    // a pinned project doesn't take a level-4 salvage receipt quietly.
    let config = crate::recycle_write::load_recycle_config(root, machine_override)?;
    crate::freeze::assert_not_frozen(&cfg, &config, "remove")?;
    validate_name(&selected, "machine")?;
    validate_name(slot, "slot")?;
    crate::hold_write::report_dead_findings(root, slot)?;
    // --owner-pid mirrors create's self-binding rule: the assigned
    // owner in the invoking ancestry is the runner, and the
    // coordinator is recorded by identity (generation-rechecked
    // below) without an ancestry requirement. The binding to the
    // recorded owner is checked in prepare_remove.
    let owner: Option<Identity> = match owner_pid {
        Some(pid) => {
            let owner = read_process_identity(pid)?;
            assert_caller(&owner, "owner")?;
            Some(owner)
        }
        None => None,
    };
    let coordinator = read_process_identity(coordinator_pid)?;
    if owner.is_none() {
        assert_caller(&coordinator, "coordinator")?;
    }
    // Validate and plan with no lock held (#1287); the locked section
    // below only re-checks this slot's record and commits it.
    let prepared = prepare_remove(
        root,
        &cfg,
        &selected,
        &config,
        slot,
        expected_generation,
        coordinator_pid,
        ignored_mode,
        allow_unresolvable,
        owner.as_ref(),
    )?;
    // --wait-lock also covers a live finish journal (#1755): wait for
    // it here, holding no registry lock, bounded by the same budget,
    // then re-check from the top. A dead owner still refuses at once.
    {
        let budget = crate::ensure_states::lock_wait();
        let deadline = std::time::Instant::now() + budget;
        loop {
            let journals = parse_journals(root)?;
            let first = journals
                .get("journals")
                .and_then(Value::as_array)
                .and_then(|names| names.first())
                .and_then(Value::as_str)
                .map(str::to_owned);
            let Some(first) = first else { break };
            let message = crate::journals_state::journal_blocker_message(&cfg.control, &first);
            if !message.starts_with("busy:") || budget.is_zero() {
                return Err(message);
            }
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            if remaining.is_zero() {
                return Err(message);
            }
            crate::journals_state::wait_for_control_change(&cfg.control, remaining);
        }
    }
    // Keeps the configuration locks while queueing (#2000): the removal deletes and salvages judged from the configuration's layout, salvage remotes and hooks.
    let locks = acquire_mutation_locks(root, machine_override, &cfg, &selected)?;
    refuse_partial_state(&cfg.control)?;
    let journals = parse_journals(root)?;
    if let Some(first) = journals
        .get("journals")
        .and_then(Value::as_array)
        .and_then(|names| names.first())
        .and_then(Value::as_str)
    {
        return Err(crate::journals_state::journal_blocker_message(
            &cfg.control,
            first,
        ));
    }
    let active = active_document(root, &cfg, &selected)?;
    // The archive document is (re)read at completion time, after the
    // out-of-lock deletion (#894); reading it here would go stale.
    let archives_path = cfg.control.join(format!("ARCHIVED.{selected}.json"));
    let record = active
        .get("slots")
        .and_then(Value::as_array)
        .and_then(|slots| {
            slots
                .iter()
                .find(|item| item.get("slot").and_then(Value::as_str) == Some(slot))
        })
        .cloned()
        .ok_or_else(|| format!("slot '{slot}' is not active on machine {selected}"))?;
    if record != prepared.record {
        return Err(format!(
            "slot {slot} changed between the lock-free validation and the registry lock; preserve it and retry"
        ));
    }
    let generation = record
        .get("generation")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    if generation != expected_generation {
        return Err(format!(
            "stale generation for slot {slot}: expected {expected_generation}, current {generation}"
        ));
    }
    let slot_type = record
        .get("slot_type")
        .and_then(Value::as_str)
        .unwrap_or("agent")
        .to_string();
    if slot_type != "agent" {
        return Err(format!(
            "remove for slot type '{slot_type}' stays with the Python edition for now"
        ));
    }
    // The gate again, under the mutation locks and before the first
    // event append (#3344). Prepare ran lock-free, so a file changed
    // between there and here would otherwise die on stale evidence; a
    // fresh collection in that window doesn't pass either, because the
    // salvage receipts journal the triples prepare proved.
    let rechecked = crate::outputs::require_collected(&cfg, &record, "nothing was removed")?;
    if rechecked != prepared.collected_outputs {
        return Err(format!(
            "slot {slot} declared outputs changed between the lock-free validation and the registry lock; preserve it and retry"
        ));
    }
    // Re-verify the coordinator generation under the mutation locks.
    let coordinator_now = read_process_identity(coordinator_pid).map_err(|_| {
        format!("coordinator PID {coordinator_pid} exited before the locked removal boundary")
    })?;
    if coordinator_now != coordinator {
        return Err(format!(
            "coordinator PID {coordinator_pid} generation changed before the locked removal boundary"
        ));
    }
    match &owner {
        Some(owner) => assert_caller(owner, "owner")?,
        None => assert_caller(&coordinator, "coordinator")?,
    }
    // Locked commit (#1287): the slot's record was re-checked above.
    // Foreign event-log growth alone never refuses (#1857): another
    // slot's event does not change this slot's re-read record, and the
    // appends below position at the current chain tip. A change to
    // this slot is already caught by the record comparison.
    let heartbeat_age = prepared.heartbeat_age;
    let owner_state = prepared.owner_state;
    let release: Option<Value> = if prepared.release_present {
        Some(Value::Null)
    } else {
        None
    };
    let answer = Liveness {
        bound_rc1: false,
        state: prepared.answer_state,
        detail: prepared.answer_detail,
    };
    let slot_path = slot_directory(&cfg, slot, &slot_type)?;
    // Salvage gate: every checkout already published and clean (gathered
    // lock-free in prepare_remove; the refresh below re-verifies it).
    let salvage = prepared.salvage;
    let agent = prepared.agent;
    let latest_read = prepared.latest_read;
    ensure_event_log(root, &cfg, &selected)?;
    // The dead liveness line, recorded inside this registry-lock hold before
    // salvage, as the Python edition records it (#994).
    let mut active = active;
    if release.is_none() && answer.state == "dead" {
        let previous_revision = active.get("revision").and_then(Value::as_i64).unwrap_or(0);
        let previous_digest = canonical_sha256(&record).map_err(|error| error.to_string())?;
        append_event(
            &cfg,
            &selected,
            "active-state-recorded",
            json!({
                "action": REGISTERED_LIVENESS_ACTION,
                "slot": slot,
                "previous_revision": previous_revision,
                "revision": previous_revision + 1,
                "previous_record_sha256": previous_digest,
                "record": record,
                "evidence": registered_liveness_evidence(generation, &agent, &answer.detail),
            }),
        )?;
        if let Some(object) = active.as_object_mut() {
            object.insert("revision".to_string(), json!(previous_revision + 1));
        }
        atomic_write_json(
            &cfg.control.join(format!("ACTIVE.{selected}.json")),
            &active,
        )?;
    }
    let coordinator_obj = crate::status_state::identity_to_value(&coordinator);
    append_event(
        &cfg,
        &selected,
        "reclaim-started",
        json!({
            "slot": slot,
            "generation": generation,
            "actor": coordinator_obj,
            "runner": coordinator_obj,
            "handoff_writer": Value::Null,
            "coordinator_authorized": true,
            "owner_state": owner_state,
            "registered_liveness": answer.state,
            "heartbeat_age_seconds": heartbeat_age,
            "heartbeat_ttl_seconds": record
                .get("heartbeat_ttl_seconds")
                .cloned()
                .unwrap_or(json!(0)),
            "validate_complete": false,
            "live_validate_owner": false,
            "salvage_archive_root": Value::Null,
        }),
    )?;
    // Evidence handoff when finish never recorded one.
    let mut current = record.clone();
    if current
        .get("handoff")
        .cloned()
        .unwrap_or(Value::Null)
        .is_null()
    {
        let validation: Vec<String> = salvage
            .iter()
            .map(|item| {
                format!(
                    "checkout {}: already-published commit {} on an existing remote ref",
                    item.get("checkout")
                        .and_then(Value::as_str)
                        .unwrap_or_default(),
                    item.get("salvage_commit")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                )
            })
            .collect();
        let continuation = format!(
            "wrkslots remove {slot} --coordinator-pid <current-coordinator-pid> --expected-generation {generation}"
        );
        if let Some(object) = current.as_object_mut() {
            object.insert(
                "handoff".to_string(),
                json!({
                    "recorded_at": utc_now(),
                    "validation": validation,
                    "limitations": [],
                    "continuation": continuation,
                }),
            );
        }
        let previous_revision = active.get("revision").and_then(Value::as_i64).unwrap_or(0);
        let previous_digest = canonical_sha256(&record).map_err(|error| error.to_string())?;
        append_event(
            &cfg,
            &selected,
            "active-state-recorded",
            json!({
                "action": "reclaim-evidence-recorded",
                "slot": slot,
                "previous_revision": previous_revision,
                "revision": previous_revision + 1,
                "previous_record_sha256": previous_digest,
                "record": current,
                "evidence": {"salvage": salvage},
            }),
        )?;
        let mut slots: Vec<Value> = active
            .get("slots")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        for item in slots.iter_mut() {
            if item.get("slot").and_then(Value::as_str) == Some(slot) {
                *item = current.clone();
            }
        }
        let mut document = active.clone();
        if let Some(object) = document.as_object_mut() {
            object.insert("revision".to_string(), json!(previous_revision + 1));
            object.insert("slots".to_string(), json!(slots));
        }
        atomic_write_json(
            &cfg.control.join(format!("ACTIVE.{selected}.json")),
            &document,
        )?;
    }
    // Reclaim preconditions: refreshed checkout evidence before fencing.
    assert_record_paths(&cfg, &current)?;
    assert_slot_contents(&cfg, &current)?;
    let mut final_checkouts: Vec<Value> = Vec::new();
    for checkout in current
        .get("checkouts")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
    {
        let repository_raw = checkout
            .get("repository")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let (_stored, repository) = stored_repository_path(&cfg, repository_raw)?;
        // #995: a validate checkout whose registration an interrupted
        // removal already deleted is accepted at its recorded evidence;
        // this writer always journals the finish before fencing, which
        // is the proof the removal began. Agent checkouts keep refusing.
        let checkout_path = cfg.root.join(
            checkout
                .get("path")
                .and_then(Value::as_str)
                .unwrap_or_default(),
        );
        if current.get("slot_type").and_then(Value::as_str) == Some("validate")
            && checkout_registration_gone(&repository, &checkout_path)
        {
            final_checkouts.push(checkout);
        } else {
            final_checkouts.push(reclaim_checkout(&cfg, &checkout, &repository)?);
        }
    }
    // Salvage evidence must still match after the refresh.
    for item in &salvage {
        let name = item
            .get("checkout")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let refreshed_item = final_checkouts
            .iter()
            .find(|checkout| checkout.get("name").and_then(Value::as_str) == Some(name))
            .cloned()
            .unwrap_or(Value::Null);
        if refreshed_item.get("head").and_then(Value::as_str)
            != item.get("source_head").and_then(Value::as_str)
        {
            return Err(format!(
                "checkout {name} salvage evidence no longer matches; preserve it and retry"
            ));
        }
    }
    let mut refreshed = current.clone();
    if let Some(object) = refreshed.as_object_mut() {
        object.insert("checkouts".to_string(), json!(final_checkouts));
    }
    {
        let state_now = active_document(root, &cfg, &selected)?;
        let previous_revision = state_now
            .get("revision")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        let previous_record = state_now
            .get("slots")
            .and_then(Value::as_array)
            .and_then(|slots| {
                slots
                    .iter()
                    .find(|item| item.get("slot").and_then(Value::as_str) == Some(slot))
            })
            .cloned()
            .unwrap_or(Value::Null);
        let previous_digest =
            canonical_sha256(&previous_record).map_err(|error| error.to_string())?;
        append_event(
            &cfg,
            &selected,
            "active-state-recorded",
            json!({
                "action": "checkout-evidence-refreshed",
                "slot": slot,
                "previous_revision": previous_revision,
                "revision": previous_revision + 1,
                "previous_record_sha256": previous_digest,
                "record": refreshed,
                "evidence": {},
            }),
        )?;
        let mut slots: Vec<Value> = state_now
            .get("slots")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        for item in slots.iter_mut() {
            if item.get("slot").and_then(Value::as_str) == Some(slot) {
                *item = refreshed.clone();
            }
        }
        let mut document = state_now.clone();
        if let Some(object) = document.as_object_mut() {
            object.insert("revision".to_string(), json!(previous_revision + 1));
            object.insert("slots".to_string(), json!(slots));
        }
        atomic_write_json(
            &cfg.control.join(format!("ACTIVE.{selected}.json")),
            &document,
        )?;
    }
    let current = refreshed;
    // FINISH journal (prepared), then the path fence.
    let finished_at = utc_now();
    let archive_id = format!("{selected}:{slot}:{generation}:{finished_at}");
    let layout = record_layout(&cfg, &current)?;
    let mode = std::fs::symlink_metadata(&slot_path)
        .map(|metadata| {
            use std::os::unix::fs::MetadataExt as _;
            metadata.mode() & 0o7777
        })
        .map_err(|error| {
            format!(
                "cannot inspect slot permissions before fencing: {}: {error}",
                slot_path.display()
            )
        })?;
    let fenced_name = format!(".{slot}.fenced.{generation}.{}", operation_id()?);
    let fenced_relative = slot_path
        .parent()
        .map(|parent| {
            parent
                .join(&fenced_name)
                .strip_prefix(&cfg.root)
                .map(|path| path.to_string_lossy().replace('\\', "/"))
                .unwrap_or_else(|_| fenced_name.clone())
        })
        .unwrap_or_else(|| fenced_name.clone());
    let remover = crate::status_state::read_process_identity(i64::from(std::process::id()))?;
    let mut journal = json!({
        "schema": 2,
        "kind": "finish",
        "machine": selected,
        "slot": slot,
        "mode": "remove",
        "actor": "coordinator",
        "finished_at": finished_at,
        "archive_id": archive_id,
        "phase": "prepared",
        "fenced": fenced_relative,
        "original_mode": mode,
        "removed": [],
        "removing": [],
        "salvage": salvage,
        "validate_complete": false,
        "record": current,
        // The removing process (#1121): a classifier reads the journal as
        // busy while it runs, not interrupted by the removed slot's owner.
        "owner": crate::status_state::identity_to_value(&remover),
    });
    write_journal(&cfg, &selected, &journal)?;
    let fenced_path = cfg.root.join(
        journal
            .get("fenced")
            .and_then(Value::as_str)
            .unwrap_or_default(),
    );
    if slot_path.exists() || slot_path.is_symlink() {
        if fenced_path.exists() || fenced_path.is_symlink() {
            return Err(format!(
                "both canonical and fenced slot paths exist for {slot}"
            ));
        }
        fence_slot_path(&cfg, slot, &slot_path, &fenced_path).map_err(|error| {
            format!(
                "cannot establish path fence {} -> {}: {error}",
                slot_path.display(),
                fenced_path.display()
            )
        })?;
    }
    if !fenced_path.is_dir() || fenced_path.is_symlink() {
        return Err(format!(
            "fenced slot is missing or unsafe: {}",
            fenced_path.display()
        ));
    }
    if slot_path.exists() || slot_path.is_symlink() {
        return Err(format!(
            "canonical slot still exists after path fence: {}",
            slot_path.display()
        ));
    }
    if let Some(object) = journal.as_object_mut() {
        object.insert("phase".to_string(), json!("fenced"));
    }
    write_journal(&cfg, &selected, &journal)?;
    // The journal and the fence are durable, so the registry lock is
    // released before the deletion I/O (#894): the fenced tree is deleted
    // unlocked, and the lock is re-taken only to record completion.  An
    // interruption from here on leaves the journal for recovery.
    drop(locks);
    // Contents re-check at the fenced path.
    {
        let mut expected: BTreeSet<String> = current
            .get("checkouts")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| item.get("name").and_then(Value::as_str).map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        // The fence moved the slot, not the cache, so the exact link
        // still resolves to this slot's own root (#3333). It's judged
        // at the fenced path rather than trusted from the canonical
        // check, and only that symlink joins the expected set.
        if slot_type == "agent"
            && crate::finish_write::exact_build_out_link(&cfg, slot, &fenced_path)
        {
            expected.insert("build-out".to_string());
        }
        if layout == "nested" {
            let actual: BTreeSet<String> = std::fs::read_dir(&fenced_path)
                .map_err(|error| {
                    format!(
                        "cannot inspect fenced slot {}: {error}",
                        fenced_path.display()
                    )
                })?
                .filter_map(|entry| {
                    entry
                        .ok()
                        .map(|item| item.file_name().to_string_lossy().into_owned())
                })
                .collect();
            if actual != expected {
                return Err(format!(
                    "fenced slot contents changed: expected {expected:?}, found {actual:?}"
                ));
            }
        }
    }
    assert_slot_unused(&fenced_path, coordinator_pid, owner.is_some())?;
    // The journaled collected triples, judged where the fence moved
    // them (#3344), before the tree becomes writable or anything dies.
    assert_fenced_collected_outputs(&config, &current, &salvage, &fenced_path, &layout)?;
    // #1598: before the first Git call, so Git cannot delete a
    // registration it then fails to empty.  Forward removal only:
    // finish recovery stays with the Python edition.
    make_removal_tree_writable(&fenced_path)?;
    // Physical removal per checkout, journaling each step.
    let mut removed: Vec<String> = Vec::new();
    for checkout in current
        .get("checkouts")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
    {
        let name = checkout
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let repository_raw = checkout
            .get("repository")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let (_stored, repository) = stored_repository_path(&cfg, repository_raw)?;
        let moved_path = if layout == "flat" {
            fenced_path.clone()
        } else {
            fenced_path.join(&name)
        };
        if moved_path.is_symlink() {
            return Err(format!(
                "interrupted fenced checkout became a symlink: {}",
                moved_path.display()
            ));
        }
        // #995: record intent before the git call, and skip both the
        // repair and the git call when an interrupted removal already
        // deleted the registration (files are deleted with the fence).
        let registration_gone = current.get("slot_type").and_then(Value::as_str)
            == Some("validate")
            && checkout_registration_gone(&repository, &moved_path);
        let mut removing: Vec<String> = journal
            .get("removing")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| item.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        if !removing.contains(&name) {
            removing.push(name.clone());
        }
        if let Some(object) = journal.as_object_mut() {
            object.insert("removing".to_string(), json!(removing));
        }
        write_journal(&cfg, &selected, &journal)?;
        if !registration_gone {
            repair_registration(&repository, &moved_path)?;
            git(
                &repository,
                &[
                    "worktree",
                    "remove",
                    "--force",
                    "--",
                    &moved_path.to_string_lossy(),
                ],
            )?;
        }
        removed.push(name.clone());
        removing.retain(|item| item != &name);
        if let Some(object) = journal.as_object_mut() {
            object.insert("removed".to_string(), json!(removed));
            object.insert("removing".to_string(), json!(removing));
        }
        write_journal(&cfg, &selected, &journal)?;
    }
    if fenced_path.exists() {
        // The link goes first, by unlink (#3333). The writable walk
        // above never follows symlinks, so the cache stood untouched
        // until removal's own cleanup deletes it by identity, and a
        // link that changed since the fenced check refuses here
        // instead of dying recursively as a directory.
        crate::finish_write::dispose_exact_build_out_link(&cfg, slot, &slot_type, &fenced_path)?;
        std::fs::remove_dir_all(&fenced_path).map_err(|error| {
            format!(
                "cannot remove fenced slot directory {}: {error}",
                fenced_path.display()
            )
        })?;
    }
    if let Some(object) = journal.as_object_mut() {
        object.insert("phase".to_string(), json!("removed"));
    }
    write_journal(&cfg, &selected, &journal)?;
    // Re-take the registry lock only to record completion (#894).  Other
    // slots may have changed while the deletion ran unlocked; this slot's
    // record must still be the fenced one.
    // Keeps the configuration locks while queueing (#2000): the removal deletes and salvages judged from the configuration's layout, salvage remotes and hooks.
    let _locks = acquire_mutation_locks(root, machine_override, &cfg, &selected)?;
    let archives_before: Value = if archives_path.exists() {
        serde_json::from_str(
            &std::fs::read_to_string(&archives_path)
                .map_err(|error| format!("cannot read archive state: {error}"))?,
        )
        .map_err(|error| format!("cannot read archive state: {error}"))?
    } else {
        json!({"schema": 2, "machine": selected, "revision": 0, "records": []})
    };
    {
        let state_now = active_document(root, &cfg, &selected)?;
        let record_now = state_now
            .get("slots")
            .and_then(Value::as_array)
            .and_then(|slots| {
                slots
                    .iter()
                    .find(|item| item.get("slot").and_then(Value::as_str) == Some(slot))
            })
            .cloned()
            .ok_or_else(|| format!("slot '{slot}' is not active on machine {selected}"))?;
        if record_now != current {
            return Err(format!(
                "slot {slot} changed during its out-of-lock deletion; preserve the journal and run 'wrkslots recover'"
            ));
        }
    }
    // State update: archive first, then delete the active record.
    let handoff = current.get("handoff").cloned().unwrap_or(Value::Null);
    let mut entry = json!({
        "archive_id": archive_id,
        "slot": slot,
        "agent": current.get("agent").cloned().unwrap_or(Value::Null),
        "task": current.get("task").cloned().unwrap_or(Value::Null),
        "purpose": current.get("purpose").cloned().unwrap_or(Value::Null),
        "slot_type": slot_type,
        "machine": selected,
        "generation": generation,
        "created_at": current.get("created_at").cloned().unwrap_or(Value::Null),
        "finished_at": finished_at,
        "mode": "remove",
        "actor": "coordinator",
        "physical_storage": "removed",
        "validation": handoff.get("validation").cloned().unwrap_or(json!([])),
        "limitations": handoff.get("limitations").cloned().unwrap_or(json!([])),
        "continuation": handoff.get("continuation").cloned().unwrap_or(Value::Null),
        "salvage": salvage,
        "checkouts": current.get("checkouts").cloned().unwrap_or(json!([])),
    });
    if let Some(layout_value) = current.get("layout").cloned() {
        if let Some(object) = entry.as_object_mut() {
            object.insert("layout".to_string(), layout_value);
        }
    }
    if let Some(source) = current.get("import_source").cloned() {
        if let Some(object) = entry.as_object_mut() {
            object.insert("import_source".to_string(), source);
        }
    }
    if let Some(root) = current.get("validate_root").cloned() {
        if !root.is_null() {
            if let Some(object) = entry.as_object_mut() {
                object.insert("validate_root".to_string(), root);
            }
        }
    }
    let archive_records = archives_before
        .get("records")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if archive_records
        .iter()
        .any(|item| item.get("archive_id").and_then(Value::as_str) == Some(archive_id.as_str()))
    {
        return Err(format!(
            "archive_id {archive_id} already exists with different content"
        ));
    }
    let previous_archive_revision = archives_before
        .get("revision")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    append_event(
        &cfg,
        &selected,
        "archive-state-recorded",
        json!({
            "action": "slot-archived",
            "slot": slot,
            "previous_revision": previous_archive_revision,
            "revision": previous_archive_revision + 1,
            "record": entry,
            "evidence": {"archive_id": archive_id},
        }),
    )?;
    let mut updated_records = archive_records.clone();
    updated_records.push(entry.clone());
    let mut archive_document = archives_before.clone();
    if let Some(object) = archive_document.as_object_mut() {
        object.insert("revision".to_string(), json!(previous_archive_revision + 1));
        object.insert("records".to_string(), json!(updated_records));
    }
    atomic_write_json(&archives_path, &archive_document)?;
    // Delete the active record.
    let state_now = active_document(root, &cfg, &selected)?;
    let previous_revision = state_now
        .get("revision")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let previous_record = state_now
        .get("slots")
        .and_then(Value::as_array)
        .and_then(|slots| {
            slots
                .iter()
                .find(|item| item.get("slot").and_then(Value::as_str) == Some(slot))
        })
        .cloned()
        .ok_or_else(|| format!("slot '{slot}' is not active on machine {selected}"))?;
    let previous_digest = canonical_sha256(&previous_record).map_err(|error| error.to_string())?;
    append_event(
        &cfg,
        &selected,
        "active-state-recorded",
        json!({
            "action": "slot-removed",
            "slot": slot,
            "previous_revision": previous_revision,
            "revision": previous_revision + 1,
            "previous_record_sha256": previous_digest,
            "record": Value::Null,
            "evidence": {"archive_id": archive_id},
        }),
    )?;
    let remaining: Vec<Value> = state_now
        .get("slots")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter(|item| item.get("slot").and_then(Value::as_str) != Some(slot))
        .collect();
    let mut document = state_now.clone();
    if let Some(object) = document.as_object_mut() {
        object.insert("revision".to_string(), json!(previous_revision + 1));
        object.insert("slots".to_string(), json!(remaining));
    }
    atomic_write_json(
        &cfg.control.join(format!("ACTIVE.{selected}.json")),
        &document,
    )?;
    retire_handoff_sidecar(
        &cfg,
        &selected,
        slot,
        &slot_path,
        generation,
        latest_read
            .as_ref()
            .and_then(|read| read.get("sha256"))
            .and_then(Value::as_str),
    )?;
    clear_journal(&cfg, &selected, &journal)?;
    validate_global(root, &cfg)?;
    let state_home_reclaimed = crate::reclaim_state::reclaim_home(&cfg.control, &slot_type, slot);
    if let Some(root) = cfg.slot_build_cache_root(slot) {
        if root.is_dir() && !root.is_symlink() {
            if let Err(error) = std::fs::remove_dir_all(&root) {
                eprintln!(
                    "wrkslots: WARNING: slot {slot} was removed but its build cache root {} could not be deleted: {error}; delete it by hand",
                    root.display()
                );
            }
        }
    }
    Ok(json!({
        "machine": selected,
        "slot": slot,
        "generation": generation,
        "outcome": "removed and archived",
        "archive_id": archive_id,
        "state_home_reclaimed": state_home_reclaimed,
    }))
}

#[cfg(test)]
mod link_tests {
    use super::{
        assert_slot_unused_snapshot, capture_audit_snapshot_at, capture_process_snapshot_at,
        capture_process_snapshot_exempting_at, link_points_into,
    };
    use crate::status_state::AllowedShell;

    #[test]
    fn link_points_into_cases() {
        let base = std::env::temp_dir().join(format!("wrkslots-link-{}", std::process::id()));
        let slot = base.join("slot");
        let outside = base.join("outside");
        std::fs::create_dir_all(&slot).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        let device = {
            use std::os::unix::fs::MetadataExt as _;
            std::fs::metadata(&slot).unwrap().dev()
        };
        let into = base.join("into");
        std::os::unix::fs::symlink(&slot, &into).unwrap();
        assert!(link_points_into(&into, &slot, device).unwrap());
        let away = base.join("away");
        std::os::unix::fs::symlink(&outside, &away).unwrap();
        assert!(!link_points_into(&away, &slot, device).unwrap());
        assert!(!link_points_into(&base.join("missing"), &slot, device).unwrap());
        // A regular file is not a link: EINVAL is no evidence.
        let regular = base.join("regular");
        std::fs::write(&regular, b"x").unwrap();
        assert!(!link_points_into(&regular, &slot, device).unwrap());
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn shared_snapshot_detects_live_use_and_allows_unused() {
        let base = std::env::temp_dir().join(format!("wrkslots-snap-{}", std::process::id()));
        let slot = base.join("slot");
        let unused = base.join("unused");
        std::fs::create_dir_all(&slot).unwrap();
        std::fs::create_dir_all(&unused).unwrap();
        let slot = slot.canonicalize().unwrap();
        let unused = unused.canonicalize().unwrap();
        let mut child = std::process::Command::new("sleep")
            .arg("3600")
            .current_dir(&slot)
            .spawn()
            .unwrap();
        // #1482: a fake /proc holding only this test's child, so an
        // unrelated host process mid-exit can never enter the snapshot.
        let proc_root = base.join("proc");
        std::fs::create_dir_all(&proc_root).unwrap();
        std::os::unix::fs::symlink(
            format!("/proc/{}", child.id()),
            proc_root.join(child.id().to_string()),
        )
        .unwrap();
        let snapshot = capture_process_snapshot_at(
            &proc_root,
            std::process::id() as i64,
            &[slot.clone(), unused.clone()],
        )
        .unwrap();
        // One shared capture serves every slot check in an audit.
        assert!(assert_slot_unused_snapshot(&snapshot, &unused, false).is_ok());
        let error = assert_slot_unused_snapshot(&snapshot, &slot, false).unwrap_err();
        assert!(error.contains(&format!("live process {} uses slot", child.id())));
        let error = assert_slot_unused_snapshot(&snapshot, &slot, false).unwrap_err();
        assert!(error.contains("working directory"));
        child.kill().unwrap();
        child.wait().unwrap();
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn audit_snapshot_skips_the_callers_own_children_and_still_counts_a_stranger() {
        // #2464: a pooled audit's one shared census can be captured while a
        // sibling row's git command works in its slot. The audit's census
        // skips its own descendants; a process that is not one still counts.
        use std::io::BufRead as _;
        let base =
            std::env::temp_dir().join(format!("wrkslots-own-children-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let slot = base.join("slot");
        std::fs::create_dir_all(&slot).unwrap();
        let slot = slot.canonicalize().unwrap();
        // The caller's child, and a grandchild through a live intermediate shell.
        let mut child = std::process::Command::new("sleep")
            .arg("3600")
            .current_dir(&slot)
            .spawn()
            .unwrap();
        let mut shell = std::process::Command::new("sh")
            .arg("-c")
            .arg("sleep 3600 & echo $!; wait")
            .current_dir(&slot)
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        std::io::BufReader::new(shell.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        let grandchild: i64 = line.trim().parse().unwrap();
        // A stranger: the shell that starts it exits at once, so the sleep is
        // re-parented to an ancestor of this process, never under it.
        let started = std::process::Command::new("sh")
            .arg("-c")
            .arg("setsid sleep 3600 </dev/null >/dev/null 2>&1 & echo $!")
            .current_dir(&slot)
            .output()
            .unwrap();
        let stranger: i64 = String::from_utf8_lossy(&started.stdout)
            .trim()
            .parse()
            .unwrap();
        let proc_root = base.join("proc");
        std::fs::create_dir_all(&proc_root).unwrap();
        for pid in [
            i64::from(child.id()),
            i64::from(shell.id()),
            grandchild,
            stranger,
        ] {
            std::os::unix::fs::symlink(format!("/proc/{pid}"), proc_root.join(pid.to_string()))
                .unwrap();
        }
        let own = std::process::id() as i64;
        let audit =
            capture_audit_snapshot_at(&proc_root, own, std::slice::from_ref(&slot)).unwrap();
        let error = assert_slot_unused_snapshot(&audit, &slot, false).unwrap_err();
        assert!(
            error.contains(&format!("live process {stranger} uses slot")),
            "{error}"
        );
        // The ordinary census still counts the caller's own child: remove
        // and its tests rely on that, and nothing of remove's own is in
        // flight during its census.
        let ordinary =
            capture_process_snapshot_at(&proc_root, own, std::slice::from_ref(&slot)).unwrap();
        assert!(assert_slot_unused_snapshot(&ordinary, &slot, false).is_err());
        // Without the stranger, the audit's census finds the slot unused.
        std::fs::remove_file(proc_root.join(stranger.to_string())).unwrap();
        let audit =
            capture_audit_snapshot_at(&proc_root, own, std::slice::from_ref(&slot)).unwrap();
        assert!(assert_slot_unused_snapshot(&audit, &slot, false).is_ok());
        for pid in [grandchild, stranger] {
            let _ = std::process::Command::new("kill")
                .args(["-9", &pid.to_string()])
                .status();
        }
        child.kill().unwrap();
        child.wait().unwrap();
        shell.kill().unwrap();
        shell.wait().unwrap();
        std::fs::remove_dir_all(&base).unwrap();
    }

    /// The recorded identity of one live process, as agentctl captures
    /// a pane shell's: generation from `stat`, image from `exe`.
    fn shell_identity(pid: u32) -> AllowedShell {
        use std::os::unix::fs::MetadataExt as _;
        let raw = std::fs::read(format!("/proc/{pid}/stat")).unwrap();
        let text = String::from_utf8_lossy(&raw);
        let closing = text.rfind(") ").unwrap();
        let start_ticks: i64 = text[closing + 2..]
            .split_whitespace()
            .nth(19)
            .unwrap()
            .parse()
            .unwrap();
        let image = std::fs::metadata(format!("/proc/{pid}/exe")).unwrap();
        AllowedShell {
            pid: i64::from(pid),
            start_ticks,
            boot_id: std::fs::read_to_string("/proc/sys/kernel/random/boot_id")
                .unwrap()
                .trim()
                .to_string(),
            executable_device: i64::try_from(image.dev()).unwrap(),
            executable_inode: i64::try_from(image.ino()).unwrap(),
        }
    }

    #[test]
    fn census_exempts_only_the_proven_shells_working_directory() {
        // #3137: a boxed pane shell sits in its own slot, so recycle
        // could never run if that counted. The exemption is the one
        // generation the caller recorded, proved inside the capture,
        // and it covers the working directory alone.
        let base =
            std::env::temp_dir().join(format!("wrkslots-shell-census-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let slot = base.join("slot");
        std::fs::create_dir_all(&slot).unwrap();
        let slot = slot.canonicalize().unwrap();
        std::fs::write(slot.join("run.log"), b"log\n").unwrap();
        // A bare shell reading its stdin, held open by this test.
        let mut shell = std::process::Command::new("bash")
            .current_dir(&slot)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let proc_root = base.join("proc");
        std::fs::create_dir_all(&proc_root).unwrap();
        let list = |pid: u32| {
            std::os::unix::fs::symlink(format!("/proc/{pid}"), proc_root.join(pid.to_string()))
                .unwrap();
        };
        list(shell.id());
        let own = std::process::id() as i64;
        let judge = |allowed: Option<&AllowedShell>| {
            let snapshot = capture_process_snapshot_exempting_at(
                &proc_root,
                own,
                std::slice::from_ref(&slot),
                allowed,
            )
            .unwrap();
            assert_slot_unused_snapshot(&snapshot, &slot, false)
        };
        let identity = shell_identity(shell.id());
        // Unrecorded, the shell is a slot user like any other.
        assert!(judge(None).unwrap_err().contains("working directory"));
        assert!(judge(Some(&identity)).is_ok());
        // Every field of the generation has to match: a reused pid, a
        // previous boot or another image earns nothing, and the
        // process is judged normally rather than refused by name.
        for spoil in [
            |shell: &mut AllowedShell| shell.start_ticks += 1,
            |shell: &mut AllowedShell| {
                shell.boot_id = "123e4567-e89b-12d3-a456-426614174000".into();
            },
            |shell: &mut AllowedShell| shell.executable_device += 1,
            |shell: &mut AllowedShell| shell.executable_inode += 1,
        ] {
            let mut wrong = identity.clone();
            spoil(&mut wrong);
            let error = judge(Some(&wrong)).unwrap_err();
            assert!(error.contains("working directory"), "{error}");
        }
        // A second process in the slot still refuses, and it's the one
        // named; exempting the shell must not hide anybody else.
        let mut stranger = std::process::Command::new("sleep")
            .arg("3600")
            .current_dir(&slot)
            .spawn()
            .unwrap();
        list(stranger.id());
        let error = judge(Some(&identity)).unwrap_err();
        assert!(
            error.contains(&format!("live process {} uses slot", stranger.id())),
            "{error}"
        );
        std::fs::remove_file(proc_root.join(stranger.id().to_string())).unwrap();
        stranger.kill().unwrap();
        stranger.wait().unwrap();
        // A shell holding a descriptor on a slot file isn't bare.
        let mut holder = std::process::Command::new("bash")
            .args(["-c", "exec 3<run.log; echo ready; read -r _line"])
            .current_dir(&slot)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        std::fs::remove_file(proc_root.join(shell.id().to_string())).unwrap();
        list(holder.id());
        // The census can beat bash to the redirect, because a spawn
        // returns at the exec and the script runs after it. Wait on
        // bash's own line rather than polling the descriptor for a
        // fixed spell: the line can't print before the redirect
        // lands, and a hot host can't outrun it the way it could
        // outrun a poll that gave up and judged anyway.
        use std::io::BufRead as _;
        let mut ready = String::new();
        std::io::BufReader::new(holder.stdout.take().unwrap())
            .read_line(&mut ready)
            .unwrap();
        assert_eq!(ready, "ready\n", "the holder shell never opened run.log");
        let error = judge(Some(&shell_identity(holder.id()))).unwrap_err();
        assert!(error.contains("descriptor"), "{error}");
        holder.kill().unwrap();
        holder.wait().unwrap();
        shell.kill().unwrap();
        shell.wait().unwrap();
        std::fs::remove_dir_all(&base).unwrap();
    }
}

#[cfg(test)]
mod private_history_tests {
    use super::{submodule_private_history, Cfg};
    use std::path::Path;

    fn git(repo: &Path, args: &[&str], input: Option<&str>) -> String {
        let mut command = std::process::Command::new("git");
        command
            .args(["-C"])
            .arg(repo)
            .args(args)
            .env("LC_ALL", "C")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_SYSTEM", "/dev/null")
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "test@example.invalid");
        if input.is_some() {
            command.stdin(std::process::Stdio::piped());
        }
        command.stdout(std::process::Stdio::piped());
        let mut child = command.spawn().unwrap();
        if let Some(text) = input {
            use std::io::Write as _;
            let mut stdin = child.stdin.take().expect("stdin");
            let _ = stdin.write_all(text.as_bytes());
        }
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success(), "git {args:?} failed");
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    #[test]
    fn private_history_tips_are_the_maximal_commits() {
        // Python `_commit_tips` parity (#1437): of two dangling commits
        // where one is the other's parent, only the child is a tip.
        let base = std::env::temp_dir().join(format!("wrkslots-history-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let repo = base.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"], None);
        std::fs::write(repo.join("f.txt"), "x\n").unwrap();
        git(&repo, &["add", "f.txt"], None);
        git(&repo, &["commit", "-q", "-m", "base"], None);
        let kept = git(&repo, &["rev-parse", "HEAD"], None);
        let tree = git(&repo, &["rev-parse", "HEAD^{tree}"], None);
        let parent = git(
            &repo,
            &["commit-tree", &tree, "-p", &kept],
            Some("dangling parent\n"),
        );
        let _child = git(
            &repo,
            &["commit-tree", &tree, "-p", &parent],
            Some("dangling child\n"),
        );
        let cfg = Cfg {
            root: base.clone(),
            worktrees: base.clone(),
            control: base.clone(),
            layout: "flat".to_string(),
            default_remote: "origin".to_string(),
            default_landed_ref: "refs/heads/main".to_string(),
            machine: "testhost".to_string(),
            harness_repo: None,
            build_cache_root: None,
            eden_mount_root: None,
            eden_in_image_mounts: false,
            validate_root: None,
            eden_backing_root: None,
            eden_backing_paths: Vec::new(),
            validation_exclusion_roots: Vec::new(),
            remote_ssh_commands: Vec::new(),
            config_sha256: String::new(),
            worktrees_image: None,
            worktrees_image_state: "disabled".to_owned(),
        };
        let history = submodule_private_history(&cfg, &repo, &repo, &kept, false)
            .unwrap()
            .expect("dangling commits are private history");
        assert_eq!(history.commits, 2);
        assert_eq!(history.unreferenced, 1);
        assert!(history.refs.is_empty());
        let _ = std::fs::remove_dir_all(&base);
    }

    fn fixture(name: &str) -> (std::path::PathBuf, std::path::PathBuf, String, super::Cfg) {
        let base = std::env::temp_dir().join(format!(
            "wrkslots-history-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&base);
        let repo = base.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"], None);
        std::fs::write(repo.join("f.txt"), "x\n").unwrap();
        git(&repo, &["add", "f.txt"], None);
        git(&repo, &["commit", "-q", "-m", "base"], None);
        let kept = git(&repo, &["rev-parse", "HEAD"], None);
        let cfg = super::Cfg {
            root: base.clone(),
            worktrees: base.clone(),
            control: base.clone(),
            layout: "flat".to_string(),
            default_remote: "origin".to_string(),
            default_landed_ref: "refs/heads/main".to_string(),
            machine: "testhost".to_string(),
            harness_repo: None,
            build_cache_root: None,
            eden_mount_root: None,
            eden_in_image_mounts: false,
            validate_root: None,
            eden_backing_root: None,
            eden_backing_paths: Vec::new(),
            validation_exclusion_roots: Vec::new(),
            remote_ssh_commands: Vec::new(),
            config_sha256: String::new(),
            worktrees_image: None,
            worktrees_image_state: "disabled".to_owned(),
        };
        (base, repo, kept, cfg)
    }

    #[test]
    fn writer_ceiling_uses_the_schema_level_default() {
        // #1788: absent means this build's level; a project may pin a
        // lower ceiling, and only then is the level-3
        // dropped_private_history receipt key withheld.
        assert_eq!(
            super::writer_ceiling(&serde_json::json!({})),
            super::SCHEMA_LEVEL
        );
        assert_eq!(
            super::writer_ceiling(&serde_json::json!({"writer_ceiling": 3})),
            3
        );
        assert_eq!(
            super::writer_ceiling(&serde_json::json!({"writer_ceiling": 2})),
            2
        );
    }

    #[test]
    fn private_history_names_rescue_refs() {
        let (base, repo, kept, cfg) = fixture("rescue");
        let tree = git(&repo, &["rev-parse", "HEAD^{tree}"], None);
        let dangling = git(
            &repo,
            &["commit-tree", &tree, "-p", &kept],
            Some("rescued\n"),
        );
        git(
            &repo,
            &["update-ref", "refs/rescue/inventory/dangling-1", &dangling],
            None,
        );
        let history = submodule_private_history(&cfg, &repo, &repo, &kept, false)
            .unwrap()
            .expect("rescue-named commits are private history");
        assert_eq!(
            history.refs,
            vec!["refs/rescue/inventory/dangling-1".to_string()]
        );
        assert_eq!(history.unreferenced, 0);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn private_history_refuses_a_missing_rescue_tip_and_proceeds_with_flag() {
        let (base, repo, kept, cfg) = fixture("missing");
        // A commit object is created here, so a loose rescue ref can be
        // planted in the scan repository pointing at an object it does
        // not hold (only writes through Git would refuse) — write the ref
        // file directly, as an inventory written elsewhere would.
        let elsewhere = base.join("elsewhere");
        std::fs::create_dir_all(&elsewhere).unwrap();
        git(&elsewhere, &["init", "-q", "-b", "main"], None);
        std::fs::write(elsewhere.join("e.txt"), "e\n").unwrap();
        git(&elsewhere, &["add", "e.txt"], None);
        git(&elsewhere, &["commit", "-q", "-m", "elsewhere"], None);
        let missing = git(&elsewhere, &["rev-parse", "HEAD"], None);
        let refs_dir = repo.join(".git/refs/rescue");
        std::fs::create_dir_all(&refs_dir).unwrap();
        std::fs::write(refs_dir.join("missing-1"), format!("{missing}\n")).unwrap();
        let error = match submodule_private_history(&cfg, &repo, &repo, &kept, false) {
            Ok(_) => panic!("a missing tip refuses by default"),
            Err(error) => error,
        };
        assert!(error.contains("refs/rescue/missing-1"), "{error}");
        assert!(error.contains(&missing), "{error}");
        assert!(
            error.contains("--archive-unresolvable-private-history"),
            "{error}"
        );
        let history = submodule_private_history(&cfg, &repo, &repo, &kept, true)
            .unwrap()
            .expect("flagged scan proceeds past the missing tip");
        assert_eq!(history.unresolvable.len(), 1);
        assert_eq!(history.unresolvable[0].0, "refs/rescue/missing-1");
        assert_eq!(history.unresolvable[0].1, missing);
        let _ = std::fs::remove_dir_all(&base);
    }
}

#[cfg(test)]
mod mapped_paths_tests {
    use super::mapped_paths;
    use std::path::PathBuf;

    #[test]
    fn mapped_paths_keep_absolute_files_without_the_deleted_suffix() {
        let maps = b"00400000-00452000 r-xp 00000000 08:02 173521 /usr/bin/dbus-daemon\n\
00651000-00652000 r--p 00051000 08:02 173521 /usr/bin/dbus-daemon\n\
7f00-7f01 r--s 00000000 00:2c 42   /slot/a dir/held (deleted)\n\
7ffd-7ffe rw-p 00000000 00:00 0                          [stack]\n\
7ffe-7fff rw-p 00000000 00:00 0\n";
        let found: Vec<PathBuf> = mapped_paths(maps).into_iter().collect();
        assert_eq!(
            found,
            [
                PathBuf::from("/slot/a dir/held"),
                PathBuf::from("/usr/bin/dbus-daemon")
            ]
        );
    }
}

#[cfg(test)]
mod census_gone_tests {
    //! #1173 census-vanished-process: a snapshot read that finds the
    //! process exited is no evidence, and the snapshot completes.
    use super::{assert_slot_unused_snapshot, capture_process_snapshot_at};
    use crate::proc_reads::test_support::{holding_fd, in_cwd, mapping_only, stop, Slot};
    use crate::proc_reads::{inject, reset};

    const ENOENT: i32 = 2;
    const ESRCH: i32 = 3;
    const EACCES: i32 = 13;

    /// A fake /proc listing only the fixture children, each an alias of
    /// its real entry: the census reads them and no unrelated host
    /// process mid-exit can enter the snapshot (#1249).
    fn fake_proc_root(children: &[&std::process::Child]) -> std::path::PathBuf {
        // One root per test: tests in this binary run in parallel
        // threads, and a shared pid-named root lets one test remove
        // another's listing mid-census (#1482).
        let root = std::env::temp_dir().join(format!(
            "wrkslots-census-gone-{}-{:?}-{}",
            std::process::id(),
            std::thread::current().id(),
            children.first().map_or(0, |child| child.id())
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        for child in children.iter() {
            std::os::unix::fs::symlink(
                format!("/proc/{}", child.id()),
                root.join(child.id().to_string()),
            )
            .unwrap();
        }
        root
    }

    fn fake_path(
        root: &std::path::Path,
        child: &std::process::Child,
        entry: &str,
    ) -> std::path::PathBuf {
        root.join(child.id().to_string()).join(entry)
    }

    fn snapshot_with(
        proc_root: &std::path::Path,
        child: &std::process::Child,
        slot: &Slot,
        entries: &[&str],
        errno: i32,
    ) -> (Result<(), String>, Vec<String>) {
        reset();
        for entry in entries {
            inject(&fake_path(proc_root, child, entry), errno);
        }
        let verdict = capture_process_snapshot_at(
            proc_root,
            std::process::id() as i64,
            std::slice::from_ref(&slot.slot),
        )
        .and_then(|snapshot| assert_slot_unused_snapshot(&snapshot, &slot.slot, false));
        let prefix = format!("census: process {} ", child.id());
        let notes = reset()
            .into_iter()
            .filter(|note| note.starts_with(&prefix))
            .collect();
        (verdict, notes)
    }

    #[test]
    fn a_process_gone_on_each_read_is_skipped_and_noted() {
        let slot = Slot::new("snapshot");
        let children = [
            (in_cwd(&slot), vec!["cwd"]),
            (holding_fd(&slot), vec!["fd/3"]),
            (holding_fd(&slot), vec!["fd"]),
        ];
        let proc_root = fake_proc_root(
            &children
                .iter()
                .map(|(child, _entries)| child)
                .collect::<Vec<_>>(),
        );
        for (child, entries) in &children {
            let (verdict, notes) = snapshot_with(&proc_root, child, &slot, &[], ESRCH);
            let error = verdict.unwrap_err();
            assert!(error.contains("uses slot"), "{entries:?}: {error}");
            assert!(notes.is_empty(), "{notes:?}");
        }
        for (child, entries) in &children {
            for errno in [ENOENT, ESRCH] {
                reset();
                // Every other child's use is hidden too, so the slot is
                // unused exactly when this child's gone reads are skipped.
                for (other, other_entries) in &children {
                    for entry in other_entries {
                        inject(&fake_path(&proc_root, other, entry), errno);
                    }
                }
                let verdict = capture_process_snapshot_at(
                    &proc_root,
                    std::process::id() as i64,
                    std::slice::from_ref(&slot.slot),
                )
                .and_then(|snapshot| assert_slot_unused_snapshot(&snapshot, &slot.slot, false));
                let prefix = format!("census: process {} ", child.id());
                let notes: Vec<String> = reset()
                    .into_iter()
                    .filter(|note| note.starts_with(&prefix))
                    .collect();
                assert_eq!(verdict, Ok(()), "{entries:?} errno {errno}");
                if errno == ESRCH {
                    assert_eq!(
                        notes,
                        [format!(
                            "census: process {} exited during the census ({}: ESRCH); skipped",
                            child.id(),
                            fake_path(&proc_root, child, entries[0]).display()
                        )]
                    );
                } else {
                    assert!(notes.is_empty(), "{notes:?}");
                }
            }
        }
        // A gone executable read still completes, with the other evidence.
        let (child, _entries) = &children[0];
        for errno in [ENOENT, ESRCH] {
            let (verdict, _notes) = snapshot_with(&proc_root, child, &slot, &["exe"], errno);
            assert!(verdict.unwrap_err().contains("uses slot"));
        }
        let _ = std::fs::remove_dir_all(&proc_root);
        for (child, _entries) in children {
            stop(child);
        }
    }

    /// `stat` with State D and PF_EXITING set: a task stuck in do_exit.
    fn exiting_stat(stat: &[u8]) -> Vec<u8> {
        let text = String::from_utf8_lossy(stat).into_owned();
        let closing = text.rfind(") ").unwrap();
        let mut fields: Vec<String> = text[closing + 2..]
            .split_whitespace()
            .map(str::to_string)
            .collect();
        fields[0] = "D".to_string();
        let flags: u64 = fields[6].parse().unwrap();
        fields[6] = (flags | 0x4).to_string();
        format!("{}) {}\n", &text[..closing], fields.join(" ")).into_bytes()
    }

    fn snapshot_verdict(
        proc_root: &std::path::Path,
        slot: &Slot,
        _child: &std::process::Child,
    ) -> Result<(), String> {
        capture_process_snapshot_at(
            proc_root,
            std::process::id() as i64,
            std::slice::from_ref(&slot.slot),
        )
        .and_then(|snapshot| assert_slot_unused_snapshot(&snapshot, &slot.slot, false))
    }

    #[test]
    fn a_mapping_is_a_use_and_unreadable_maps_follow_the_owner_rule() {
        // #1174: the slot's only user maps a file from it.
        let slot = Slot::new("snapshot-maps");
        let child = mapping_only(&slot, "600");
        // #1482: read this test's census over the fake root, like the
        // gone-on-each-read test, so no host process can enter it. The
        // fake entry aliases the child's real one; fault injection is
        // keyed at the fake paths the census actually reads.
        let proc_root = fake_proc_root(&[&child]);
        let base = proc_root.join(child.id().to_string());
        let maps = base.join("maps");
        reset();
        let error = snapshot_verdict(&proc_root, &slot, &child).unwrap_err();
        assert!(
            error.contains("uses slot") && error.contains("(mapping)"),
            "{error}"
        );

        // Our own process, still in do_exit past the wait: indeterminate.
        reset();
        inject(&maps, EACCES);
        crate::proc_reads::replace(
            &base.join("stat"),
            &exiting_stat(&std::fs::read(base.join("stat")).unwrap()),
        );
        let started = std::time::Instant::now();
        let error = snapshot_verdict(&proc_root, &slot, &child).unwrap_err();
        let notes = reset();
        assert!(started.elapsed() >= crate::proc_reads::CENSUS_EXIT_WAIT);
        assert!(
            error.contains(&format!("{} is unreadable", maps.display())),
            "{error}"
        );
        assert!(
            error.contains(&format!(
                "; process {} is still exiting (PF_EXITING, its memory already released) after a ",
                child.id()
            )),
            "{error}"
        );
        let prefix = format!("census: process {} still exiting after ", child.id());
        let suffix = format!(" ms ({}: EACCES); indeterminate", maps.display());
        assert!(
            notes
                .iter()
                .any(|note| note.starts_with(&prefix) && note.ends_with(&suffix)),
            "{notes:?}"
        );

        // A protected process that is not exiting (non-dumpable, setuid):
        // no evidence, as Python's remove census takes it. Python's audit
        // reads such a process as root; this snapshot cannot (documented
        // gap), so today the slot reads as unused.
        reset();
        inject(&maps, EACCES);
        assert_eq!(snapshot_verdict(&proc_root, &slot, &child), Ok(()));
        let _ = reset();
        let _ = std::fs::remove_dir_all(&proc_root);
        stop(child);

        // Our own process in do_exit that exits within the wait: gone. Read
        // through the per-process reader, so whole-host snapshot time does
        // not decide whether it is still running when its maps are read.
        let mut child = mapping_only(&slot, "0.1");
        let base = std::path::PathBuf::from(format!("/proc/{}", child.id()));
        let maps = base.join("maps");
        reset();
        inject(&maps, EACCES);
        crate::proc_reads::replace_until_exit(
            &base.join("stat"),
            &exiting_stat(&std::fs::read(base.join("stat")).unwrap()),
        );
        let process = super::read_process_links(
            std::path::Path::new("/proc"),
            child.id() as i64,
            None,
            &crate::proc_reads::ExitWait::new(),
        );
        let notes = reset();
        child.wait().unwrap();
        assert!(
            !process
                .links
                .iter()
                .any(|(label, observation)| *label == "mapping"
                    && !matches!(observation, super::LinkObservation::NoEvidence)),
            "an exited process's unreadable maps is no evidence"
        );
        assert!(
            notes.contains(&format!(
                "census: process {} exited during the census ({}: EACCES); skipped",
                child.id(),
                maps.display()
            )),
            "{notes:?}"
        );
    }

    #[test]
    fn processes_exiting_during_the_snapshot_never_refuse_or_hide_a_user() {
        let slot = Slot::new("snapshot-churn");
        let unused = Slot::new("snapshot-churn-unused");
        let user = in_cwd(&slot);
        let running = std::sync::atomic::AtomicBool::new(true);
        // #1482: the census reads the fake root, not the host table.
        // Every churn child is aliased into it before it is waited on,
        // so exactly this test's own processes can enter the snapshot.
        let proc_root = fake_proc_root(&[&user]);
        let running = &running;
        std::thread::scope(|scope| {
            // Bounded churn: a gate runs this beside other steps under a
            // CPU limit, so the children are few and paced.
            let slot_dir = slot.slot.clone();
            for _ in 0..2 {
                let proc_root = proc_root.clone();
                let slot_dir = slot_dir.clone();
                scope.spawn(move || {
                    for _ in 0..100 {
                        if !running.load(std::sync::atomic::Ordering::Relaxed) {
                            break;
                        }
                        let mut child = std::process::Command::new("true")
                            .current_dir(&slot_dir)
                            .spawn()
                            .unwrap();
                        let _ = std::os::unix::fs::symlink(
                            format!("/proc/{}", child.id()),
                            proc_root.join(child.id().to_string()),
                        );
                        child.wait().unwrap();
                        std::thread::sleep(std::time::Duration::from_millis(5));
                    }
                });
            }
            for _ in 0..5 {
                let snapshot = capture_process_snapshot_at(
                    &proc_root,
                    std::process::id() as i64,
                    &[slot.slot.clone(), unused.slot.clone()],
                )
                .unwrap();
                assert_eq!(
                    assert_slot_unused_snapshot(&snapshot, &unused.slot, false),
                    Ok(())
                );
                let error = assert_slot_unused_snapshot(&snapshot, &slot.slot, false).unwrap_err();
                assert!(error.contains("uses slot"), "{error}");
            }
            running.store(false, std::sync::atomic::Ordering::Relaxed);
        });
        let _ = reset();
        let _ = std::fs::remove_dir_all(&proc_root);
        stop(user);
    }

    #[test]
    fn an_unproven_in_use_census_never_clears() {
        // #2208 pin: a census over an in-use slot under churn never
        // returns an empty success a caller could mistake for
        // "unused" — it names a user or refuses as not closed.
        // Churn threads keep symlinking newborn in-slot processes
        // into the fake /proc (the busy-host outcome, planted).
        let slot = Slot::new("unclosed");
        // Pre-populate live generations so the first listing admits
        // holders before churn even starts.
        let seed: Vec<std::process::Child> = (0..8)
            .map(|_| {
                std::process::Command::new("sleep")
                    .arg("3600")
                    .current_dir(&slot.slot)
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .spawn()
                    .unwrap()
            })
            .collect();
        let seed_refs: Vec<&std::process::Child> = seed.iter().collect();
        let proc_root = fake_proc_root(&seed_refs);
        let running = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
        let children: std::sync::Arc<std::sync::Mutex<Vec<std::process::Child>>> =
            std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let slot_dir = slot.slot.clone();
        std::thread::scope(|scope| {
            for _ in 0..8 {
                let proc_root = proc_root.clone();
                let slot_dir = slot_dir.clone();
                let running = running.clone();
                let children = children.clone();
                scope.spawn(move || {
                    while running.load(std::sync::atomic::Ordering::Relaxed) {
                        // In-slot churn: every newborn generation uses
                        // the target, so no round is ever proven.
                        let child = std::process::Command::new("sleep")
                            .arg("3600")
                            .current_dir(&slot_dir)
                            .stdin(std::process::Stdio::null())
                            .stdout(std::process::Stdio::null())
                            .stderr(std::process::Stdio::null())
                            .spawn()
                            .unwrap();
                        let _ = std::os::unix::fs::symlink(
                            format!("/proc/{}", child.id()),
                            proc_root.join(child.id().to_string()),
                        );
                        children.lock().unwrap().push(child);
                    }
                });
            }
            // Condition-based fixture wait (no wall clock): capture
            // only once churn has planted a population, and churn
            // keeps adding in-slot generations throughout.
            while children.lock().unwrap().len() < 64 {
                std::thread::yield_now();
            }
            // The #2208 property: an in-use, unproven slot is never
            // cleared. Either the snapshot closes and names a user,
            // or it does not close and refuses — never an empty Ok.
            let verdict = capture_process_snapshot_at(
                &proc_root,
                std::process::id() as i64,
                std::slice::from_ref(&slot.slot),
            )
            .and_then(|snapshot| assert_slot_unused_snapshot(&snapshot, &slot.slot, false));
            running.store(false, std::sync::atomic::Ordering::Relaxed);
            let error = verdict.expect_err("an unproven in-use census must refuse, not clear");
            assert!(
                error.contains("uses slot") || error.contains("did not close"),
                "{error}"
            );
        });
        for child in children.lock().unwrap().drain(..) {
            stop(child);
        }
        for child in seed {
            stop(child);
        }
        let _ = std::fs::remove_dir_all(&proc_root);
    }
}

#[cfg(test)]
mod submodule_tests {
    use super::{
        has_initialized_submodule, has_uninitialized_submodule, retained_module_store_names,
    };

    #[test]
    fn deinitialized_submodule_with_retained_store_is_detected() {
        // #1878: a `-` line alone used to read as "nothing to salvage",
        // but deinitializing keeps the module repository on disk.
        let status = "-56714bf4884cdc74b4a0b9d9e2a7b8427bd24fd7 x\n";
        assert!(has_uninitialized_submodule(status));
        assert!(!has_initialized_submodule(status));

        let base = std::env::temp_dir().join(format!("wrkslots-retained-{}", std::process::id()));
        let modules = base.join("modules");
        let store = modules.join("y");
        std::fs::create_dir_all(store.join("objects")).unwrap();
        std::fs::write(store.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        // A bare directory with no repository in it is not a store.
        std::fs::create_dir_all(modules.join("never-initialized")).unwrap();
        assert_eq!(retained_module_store_names(&modules), vec!["y".to_string()]);
        assert!(retained_module_store_names(&base.join("missing")).is_empty());
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn uninitialized_submodules_do_not_block_removal() {
        assert!(!has_initialized_submodule(""));
        assert!(!has_initialized_submodule(
            "-56714bf4884cdc74b4a0b9d9e2a7b8427bd24fd7 ext/minibeads\n"
        ));
        assert!(has_initialized_submodule(
            " 56714bf4884cdc74b4a0b9d9e2a7b8427bd24fd7 ext/minibeads (v0.29.0)\n"
        ));
        assert!(has_initialized_submodule(
            "-1111111111111111111111111111111111111111 a\n+2222222222222222222222222222222222222222 b (heads/main)\n"
        ));
        assert!(has_initialized_submodule(
            "U3333333333333333333333333333333333333333 c\n"
        ));
    }
}

#[cfg(test)]
mod privexec_tests {
    /// #2685: in a test run the privileged mount command refuses before it runs.
    #[test]
    fn a_test_run_refuses_the_mount_command_before_it_runs() {
        let env = |key: &str| (key == crate::privexec::NO_SUDO_ENV).then(|| "1".to_string());
        let argv = vec!["umount".to_string(), "/nonexistent/mount".to_string()];
        let refused = super::run_mount_command_checked(&argv, &env).unwrap_err();
        assert!(
            refused.starts_with(
                "privileged-exec-refused: wrkslotsd remove_write::run_mount_command would run \
                 sudo (sudo -n umount /nonexistent/mount)"
            ),
            "{refused}"
        );
    }
}

#[cfg(test)]
mod nested_scan_tests {
    use super::{scan_undeclared_nested_linked, NestedScanOutcome};
    use std::collections::BTreeSet;
    use std::path::{Path, PathBuf};

    fn fixture(tag: &str) -> (PathBuf, PathBuf, PathBuf, PathBuf) {
        // (base, slot, mount, admin) with mount/deep/linked inside.
        // Unique per test: parallel tests share the process id.
        let base =
            std::env::temp_dir().join(format!("wrkslots-nested-scan-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let slot = base.join("slot");
        let mount = slot.join("checkout");
        let inner = mount.join("deep").join("linked");
        std::fs::create_dir_all(&inner).unwrap();
        let admin = base
            .join("outside")
            .join(".git")
            .join("worktrees")
            .join("linked");
        std::fs::create_dir_all(&admin).unwrap();
        std::fs::write(inner.join(".git"), format!("gitdir: {}\n", admin.display())).unwrap();
        (base, slot, mount, admin)
    }

    #[test]
    fn scan_prunes_only_eden_mounts() {
        // #2718: a fake device seam stands in for a crossed mount (a
        // real second filesystem needs privileges the tests must not).
        let (base, slot, mount, admin) = fixture("prune");
        let inner = mount.join("deep").join("linked");
        let mount_root = mount.clone();
        let fake_device = move |path: &Path| -> Option<u64> {
            if path == mount_root || path.starts_with(&mount_root) {
                Some(2)
            } else {
                Some(1)
            }
        };
        // Undeclared mount: reported, never descended into.
        let NestedScanOutcome {
            found,
            mounts,
            budget_refusal: refusal,
            ..
        } = scan_undeclared_nested_linked(
            &slot,
            &BTreeSet::new(),
            &BTreeSet::new(),
            &fake_device,
            &super::read_directory,
            600.0,
        );
        assert!(found.is_none());
        assert_eq!(mounts, vec![(mount.clone(), None)]);
        assert!(refusal.is_none());
        // Declared Git mount: walked as before, so the nested
        // worktree inside it still refuses (#2718 MUST 2).
        let declared: BTreeSet<PathBuf> = [mount.clone()].into_iter().collect();
        let NestedScanOutcome {
            found,
            mounts,
            budget_refusal: refusal,
            ..
        } = scan_undeclared_nested_linked(
            &slot,
            &declared,
            &BTreeSet::new(),
            &fake_device,
            &super::read_directory,
            600.0,
        );
        assert_eq!(found.map(|item| item.0), Some(inner));
        assert!(mounts.is_empty());
        assert!(refusal.is_none());
        // Eden mount: pruned, but its root .git is probed and an
        // undeclared linked worktree there refuses (Python parity).
        std::fs::write(mount.join(".git"), format!("gitdir: {}\n", admin.display())).unwrap();
        let eden: BTreeSet<PathBuf> = [mount.clone()].into_iter().collect();
        let NestedScanOutcome {
            found,
            mounts,
            budget_refusal: refusal,
            ..
        } = scan_undeclared_nested_linked(
            &slot,
            &declared,
            &eden,
            &fake_device,
            &super::read_directory,
            600.0,
        );
        assert_eq!(found.map(|item| item.0), Some(mount.clone()));
        assert!(mounts.is_empty());
        assert!(refusal.is_none());
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn scan_budget_and_unreadable_device_refuse() {
        let (base, slot, _mount, _admin) = fixture("budget");
        for index in 0..300 {
            std::fs::create_dir_all(slot.join(format!("d{index:03}"))).unwrap();
        }
        let one_device = |_path: &Path| -> Option<u64> { Some(1) };
        let NestedScanOutcome {
            budget_refusal: refusal,
            ..
        } = scan_undeclared_nested_linked(
            &slot,
            &BTreeSet::new(),
            &BTreeSet::new(),
            &one_device,
            &super::read_directory,
            0.0,
        );
        let refusal = refusal.expect("a spent budget must refuse");
        assert!(refusal.contains("CPU work budget"), "{refusal}");
        // A directory whose device cannot be read is filed as a mount.
        let slot_root = slot.clone();
        let flaky = move |path: &Path| -> Option<u64> {
            if path == slot_root {
                Some(1)
            } else if path.file_name().is_some_and(|name| name == "d000") {
                None
            } else {
                Some(1)
            }
        };
        let NestedScanOutcome { mounts, .. } = scan_undeclared_nested_linked(
            &slot,
            &BTreeSet::new(),
            &BTreeSet::new(),
            &flaky,
            &super::read_directory,
            600.0,
        );
        assert_eq!(mounts, vec![(slot.join("d000"), None)]);
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn dead_errno_classification_and_refusal_texts() {
        // #2757: errno 107/5 classify as dead; the refusal texts name
        // the branch (and the errno), as the Python edition does.
        use super::{dead_mount_refusal, device_failure_is_dead, mount_refusal};
        assert!(device_failure_is_dead(&std::io::Error::from_raw_os_error(
            107
        )));
        assert!(device_failure_is_dead(&std::io::Error::from_raw_os_error(
            5
        )));
        assert!(!device_failure_is_dead(&std::io::Error::from_raw_os_error(
            13
        )));
        let path = Path::new("/slot/checkout");
        let dead = dead_mount_refusal(path, "slot01", Some(107));
        assert!(
            dead.contains(
                "dead FUSE entry at /slot/checkout, owning slot slot01 (errno 107 ENOTCONN);"
            ),
            "{dead}"
        );
        let declared = mount_refusal(path, "slot01", true, Some(13));
        assert!(
            declared.contains("could not be inspected (errno 13 EACCES)"),
            "{declared}"
        );
        let undeclared = mount_refusal(path, "slot01", false, None);
        assert!(undeclared.contains("declared by no record"), "{undeclared}");
    }

    #[test]
    fn missing_slot_directory_names_absent_row_recovery() {
        // #2757 (review r6 SHOULD 4): the slot directory itself failing
        // ENOENT names the absent-row recovery commands; any other
        // filed path, or another errno on the slot directory, keeps
        // the restore-access text.
        use super::filed_mount_refusal;
        let slot_dir = Path::new("/slots/slot01");
        let missing = filed_mount_refusal(slot_dir, Some(2), slot_dir, "slot01", false);
        assert!(
            missing.starts_with(
                "slot directory /slots/slot01 of target slot slot01 is missing (errno 2 ENOENT);"
            ),
            "{missing}"
        );
        assert!(
            missing.contains("'wrkslots recover-absent-agent-row' (an agent slot)"),
            "{missing}"
        );
        assert!(
            missing.contains("'wrkslots recover-absent-validate-rows' (a validation slot)"),
            "{missing}"
        );
        let inner = filed_mount_refusal(&slot_dir.join("gone"), Some(2), slot_dir, "slot01", false);
        assert!(
            inner.contains("could not be listed or inspected (errno 2 ENOENT)"),
            "{inner}"
        );
        let refused = filed_mount_refusal(slot_dir, Some(13), slot_dir, "slot01", false);
        assert!(
            refused.contains("could not be listed or inspected (errno 13 EACCES)"),
            "{refused}"
        );
    }

    #[test]
    fn scan_listing_failures_file_fail_closed() {
        // #2757 MUST: a directory that cannot be LISTED is filed, root
        // included. The errors enter at the open seam of the production
        // lister body (read_directory_with), so its own error path is
        // under test; no healthy local filesystem gives ENOTCONN. The
        // base dropped read_dir errors silently (`Err(_) => continue`).
        let (base, slot, _mount, _admin) = fixture("listing");
        let blocked = slot.join("blocked");
        std::fs::create_dir_all(&blocked).unwrap();
        for (failing, errno) in [
            (blocked.clone(), 107),
            (blocked.clone(), 13),
            (slot.clone(), 107),
        ] {
            let refused = failing.clone();
            let list_of = move |path: &Path| -> std::io::Result<Vec<(String, PathBuf, bool)>> {
                super::read_directory_with(
                    path,
                    &|opened: &Path| {
                        if opened == refused {
                            Err(std::io::Error::from_raw_os_error(errno))
                        } else {
                            std::fs::read_dir(opened)
                        }
                    },
                    &std::fs::DirEntry::file_type,
                )
            };
            let outcome = scan_undeclared_nested_linked(
                &slot,
                &BTreeSet::new(),
                &BTreeSet::new(),
                &super::directory_device,
                &list_of,
                600.0,
            );
            let filed = vec![(failing.clone(), Some(errno))];
            if errno == 107 {
                assert_eq!(outcome.dead, filed);
                assert!(outcome.mounts.is_empty(), "{:?}", outcome.mounts);
            } else {
                assert_eq!(outcome.mounts, filed);
                assert!(outcome.dead.is_empty(), "{:?}", outcome.dead);
            }
        }
        std::fs::remove_dir_all(&base).unwrap();
    }

    fn running_as_root() -> bool {
        rustix::process::geteuid().is_root()
    }

    /// Restores a directory's mode even when the test panics.
    struct ModeGuard(PathBuf);
    impl Drop for ModeGuard {
        fn drop(&mut self) {
            use std::os::unix::fs::PermissionsExt as _;
            let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o755));
        }
    }

    #[test]
    fn scan_dead_git_marker_refuses() {
        // #2757 MUST 4: the marker branch itself. Mode 0o400 keeps
        // the directory listable, so only the .git lstat can fail.
        // Skipped when the effective uid is 0, where mode bits do not
        // refuse.
        use std::os::unix::fs::PermissionsExt as _;
        if running_as_root() {
            eprintln!("skipped: the effective uid is 0, where mode bits do not refuse");
            return;
        }
        let (base, slot, _mount, _admin) = fixture("marker");
        let blocked = slot.join("blocked");
        std::fs::create_dir_all(&blocked).unwrap();
        std::fs::write(blocked.join(".git"), "gitdir: /elsewhere/worktrees/x\n").unwrap();
        std::fs::set_permissions(&blocked, std::fs::Permissions::from_mode(0o400)).unwrap();
        let _guard = ModeGuard(blocked.clone());
        let one_device = |_path: &Path| -> Option<u64> { Some(1) };
        let outcome = scan_undeclared_nested_linked(
            &slot,
            &BTreeSet::new(),
            &BTreeSet::new(),
            &one_device,
            &super::read_directory,
            600.0,
        );
        std::fs::set_permissions(&blocked, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(outcome.mounts, vec![(blocked.clone(), Some(13))]);
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn scan_declared_marker_failure_refuses() {
        // #2757 MUST 1: a declared checkout reaches the marker
        // judgement; an unstatable .git refuses there too. Skipped when
        // the effective uid is 0, where mode bits do not refuse.
        use std::os::unix::fs::PermissionsExt as _;
        if running_as_root() {
            eprintln!("skipped: the effective uid is 0, where mode bits do not refuse");
            return;
        }
        let (base, slot, _mount, _admin) = fixture("declmarker");
        let repo = slot.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::write(repo.join(".git"), "gitdir: /elsewhere/worktrees/x\n").unwrap();
        std::fs::set_permissions(&repo, std::fs::Permissions::from_mode(0o400)).unwrap();
        let _guard = ModeGuard(repo.clone());
        let declared: BTreeSet<PathBuf> = [repo.clone()].into_iter().collect();
        let one_device = |_path: &Path| -> Option<u64> { Some(1) };
        let outcome = scan_undeclared_nested_linked(
            &slot,
            &declared,
            &BTreeSet::new(),
            &one_device,
            &super::read_directory,
            600.0,
        );
        std::fs::set_permissions(&repo, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(outcome.mounts, vec![(repo.clone(), Some(13))]);
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn entry_is_dir_counts_unreadable_type_as_directory() {
        use super::entry_is_dir;
        assert!(entry_is_dir(Err(std::io::Error::from_raw_os_error(13))));
        let dir = std::env::temp_dir();
        assert!(entry_is_dir(std::fs::metadata(&dir).map(|m| m.file_type())));
        let file = std::env::current_exe().unwrap();
        assert!(!entry_is_dir(
            std::fs::metadata(&file).map(|m| m.file_type())
        ));
    }

    #[test]
    fn scan_vanished_entry_refuses_and_siblings_still_scan() {
        // #2757 (1695) + r3 MUST 3: the production lister lists `gone`,
        // which is then really removed before its device is read (the
        // race this guards). It refuses with ENOENT, and its sibling
        // subtree is still scanned: the linked worktree in it is found.
        let (base, slot, mount, admin) = fixture("vanish");
        std::fs::remove_dir_all(&mount).unwrap();
        let worktree = slot.join("sibling").join("wt");
        std::fs::create_dir_all(&worktree).unwrap();
        std::fs::write(
            worktree.join(".git"),
            format!("gitdir: {}\n", admin.display()),
        )
        .unwrap();
        let gone = slot.join("gone");
        std::fs::create_dir_all(&gone).unwrap();
        let slot_root = slot.clone();
        let removed = gone.clone();
        let list_of = move |path: &Path| -> std::io::Result<Vec<(String, PathBuf, bool)>> {
            let names = super::read_directory(path)?;
            if path == slot_root {
                std::fs::remove_dir(&removed)?;
            }
            Ok(names)
        };
        let outcome = scan_undeclared_nested_linked(
            &slot,
            &BTreeSet::new(),
            &BTreeSet::new(),
            &super::directory_device,
            &list_of,
            600.0,
        );
        assert!(!gone.exists());
        assert_eq!(outcome.mounts, vec![(gone.clone(), Some(2))]);
        assert!(outcome.dead.is_empty(), "{:?}", outcome.dead);
        assert_eq!(outcome.found.map(|item| item.0), Some(worktree));
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn scan_vanished_entry_type_through_real_lister() {
        // #2757 MUST 2: where a listing carries no entry type, the
        // lister reads it with lstat, and an entry removed in between
        // gives ENOENT there. The type seam of the production lister
        // body really removes `gone`, then returns that ENOENT. The
        // entry counts as a directory, its device read finds it gone,
        // and it refuses; a lister that took the type error for a
        // non-directory would drop it silently.
        let (base, slot, _mount, _admin) = fixture("entrytype");
        let gone = slot.join("gone");
        std::fs::create_dir_all(&gone).unwrap();
        let vanishing = gone.clone();
        let list_of = move |path: &Path| -> std::io::Result<Vec<(String, PathBuf, bool)>> {
            super::read_directory_with(
                path,
                &super::open_directory,
                &|entry: &std::fs::DirEntry| {
                    if entry.path() == vanishing {
                        std::fs::remove_dir(&vanishing)?;
                        return Err(std::io::Error::from_raw_os_error(2));
                    }
                    entry.file_type()
                },
            )
        };
        let outcome = scan_undeclared_nested_linked(
            &slot,
            &BTreeSet::new(),
            &BTreeSet::new(),
            &super::directory_device,
            &list_of,
            600.0,
        );
        assert!(!gone.exists());
        assert_eq!(outcome.mounts, vec![(gone.clone(), Some(2))]);
        assert!(outcome.dead.is_empty(), "{:?}", outcome.dead);
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn scan_missing_root_refuses() {
        // #2757 (liaison 1720): a slot root gone at scan start can
        // be a vanished mount; both editions refuse, never pass.
        let base = std::env::temp_dir().join(format!(
            "wrkslots-nested-scan-missing-{}",
            std::process::id()
        ));
        let slot = base.join("slot");
        let outcome = scan_undeclared_nested_linked(
            &slot,
            &BTreeSet::new(),
            &BTreeSet::new(),
            &super::directory_device,
            &super::read_directory,
            600.0,
        );
        assert_eq!(outcome.mounts, vec![(slot.clone(), Some(2))]);
        assert!(outcome.found.is_none());
    }

    #[test]
    fn scan_unlistable_directory_files_through_real_lister() {
        // #2757 MUST 2: a real EACCES from read_dir, through the
        // production lister, files the directory; it is never
        // swallowed into an empty listing. Mode 0o100 keeps it
        // searchable but unreadable: read_dir fails EACCES while the
        // lstat of its .git marker gets ENOENT, so only the listing
        // failure can file it. Skipped when the effective uid is 0,
        // where mode bits do not refuse.
        use std::os::unix::fs::PermissionsExt as _;
        if running_as_root() {
            eprintln!("skipped: the effective uid is 0, where mode bits do not refuse");
            return;
        }
        let (base, slot, _mount, _admin) = fixture("unlistable");
        let blocked = slot.join("blocked");
        std::fs::create_dir_all(&blocked).unwrap();
        std::fs::set_permissions(&blocked, std::fs::Permissions::from_mode(0o100)).unwrap();
        let guard = ModeGuard(blocked.clone());
        let outcome = scan_undeclared_nested_linked(
            &slot,
            &BTreeSet::new(),
            &BTreeSet::new(),
            &super::directory_device,
            &super::read_directory,
            600.0,
        );
        // Restore the mode first: remove_dir_all cannot list it.
        drop(guard);
        assert_eq!(outcome.mounts, vec![(blocked.clone(), Some(13))]);
        assert!(outcome.dead.is_empty(), "{:?}", outcome.dead);
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn eden_remove_refuses_by_name() {
        // #2824: Eden removal and its dead-owner salvage stay with
        // the Python edition; this edition refuses by name.
        let eden_record = serde_json::json!({
            "checkouts": [{"name": "main", "vcs": "eden"}]
        });
        let error = super::refuse_eden_remove(&eden_record, "eden-a")
            .expect_err("an Eden record must refuse");
        assert!(error.contains("Eden"), "{error}");
        assert!(error.contains("#2824"), "{error}");
        assert!(error.contains("Python edition"), "{error}");
        let git_record = serde_json::json!({
            "checkouts": [{"name": "main", "vcs": "git"}]
        });
        assert!(super::refuse_eden_remove(&git_record, "slot-a").is_ok());
    }

    fn eden_remove_fixture(tag: &str, branch: &str) -> (PathBuf, PathBuf) {
        // A minimal project registry holding one Eden agent slot,
        // mirroring the Python differential fixture's record shape.
        let base = std::env::temp_dir().join(format!(
            "wrkslots-eden-remove-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&base);
        let root = base.join("project");
        let worktrees = root.join("worktrees");
        let checkout = worktrees.join("slot-a").join("repo");
        std::fs::create_dir_all(&checkout).unwrap();
        std::fs::create_dir_all(worktrees.join("slot-a").join(".eden-state")).unwrap();
        std::fs::create_dir_all(base.join("backing").join(".hg").join("store")).unwrap();
        std::fs::write(checkout.join("notes.txt"), "work\n").unwrap();
        std::fs::write(root.join("live.py"), "# probe\n").unwrap();
        std::fs::write(
            root.join(".wrkslots.yml"),
            "schema: 2\nmachine: node-a\nworktrees_dir: worktrees\n\
             default_remote: origin\ndefault_landed_ref: refs/remotes/origin/main\n\
             heartbeat_ttl_seconds: 60\nliveness_command: live.py\n",
        )
        .unwrap();
        let own = super::read_process_identity(std::process::id() as i64).unwrap();
        let dead = serde_json::json!({
            "pid": 2_147_483_647_i64,
            "start_ticks": own.start_ticks,
            "boot_id": own.boot_id,
            "host_id": own.host_id,
            "cgroup_path": own.cgroup_path,
        });
        let head = "a".repeat(40);
        let record = serde_json::json!({
            "slot": "slot-a",
            "agent": "agent-slot-a",
            "task": "do work",
            "purpose": "testing",
            "machine": "node-a",
            "generation": 1,
            "created_at": "2026-10-26T00:00:00Z",
            "heartbeat_at": "2026-10-26T01:00:00Z",
            "heartbeat_ttl_seconds": 60,
            "owner": dead,
            "coordinator_lease": dead,
            "coordinator_recovery_note": null,
            "handoff": null,
            "checkouts": [{
                "name": "repo",
                "path": "worktrees/slot-a/repo",
                "repository": "../backing",
                "branch": branch,
                "start_point": head,
                "remote": "eden",
                "remote_url_sha256": "b".repeat(64),
                "landed_ref": "refs/remotes/eden/main",
                "head": head,
                "containing_remote_refs": [],
                "vcs": "eden",
            }],
        });
        std::fs::write(
            worktrees.join("ACTIVE.node-a.json"),
            serde_json::to_vec(&serde_json::json!({
                "schema": 2, "machine": "node-a", "revision": 7,
                "slots": [record],
            }))
            .unwrap(),
        )
        .unwrap();
        std::fs::write(
            worktrees.join("ARCHIVED.node-a.json"),
            serde_json::to_vec(&serde_json::json!({
                "schema": 2, "machine": "node-a", "revision": 3,
                "records": [],
            }))
            .unwrap(),
        )
        .unwrap();
        (base, root)
    }

    fn eden_remove(root: &Path) -> super::Result<serde_json::Value> {
        super::remove_slot_inner(super::RemoveSlotRequest {
            root: Some(root),
            machine_override: None,
            slot: "slot-a",
            coordinator_pid: std::process::id() as i64,
            owner_pid: None,
            expected_generation: 1,
            ignored_mode: super::IgnoredMode::Refuse,
            allow_unresolvable: false,
            remote_proof_paths: &[],
        })
    }

    #[test]
    fn eden_remove_end_to_end_refuses_by_name() {
        // #2824 cold review: the whole Rust remove, not only the
        // refuse_eden_remove helper, refuses an Eden record by
        // name and removes nothing.
        let (base, root) = eden_remove_fixture("e2e", "eden");
        let error = eden_remove(&root).expect_err("an Eden record must refuse");
        assert!(error.contains("Eden"), "{error}");
        assert!(error.contains("#2824"), "{error}");
        assert!(error.contains("Python edition"), "{error}");
        assert!(root.join("worktrees/slot-a/repo/notes.txt").exists());
        let active: serde_json::Value = serde_json::from_slice(
            &std::fs::read(root.join("worktrees/ACTIVE.node-a.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(active["slots"].as_array().unwrap().len(), 1);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn eden_remove_malformed_record_refuses() {
        // #2824 cold review: a malformed Eden record (branch is
        // not the fixed Eden marker) refuses by name at parse,
        // before any removal.
        let (base, root) = eden_remove_fixture("malformed", "main");
        let error = eden_remove(&root).expect_err("a malformed Eden record must refuse");
        assert!(error.contains("Eden markers"), "{error}");
        assert!(root.join("worktrees/slot-a/repo/notes.txt").exists());
        let _ = std::fs::remove_dir_all(&base);
    }
}

/// The blocker class one checkout refusal names (#2945), matching the
/// Python collector's kinds.
fn blocker_kind(detail: &str) -> &'static str {
    if detail.contains("is dirty") {
        "dirty-checkout"
    } else if detail.contains("branch changed") {
        "branch-changed"
    } else if detail.contains("unfinished Git operation") {
        "unfinished-operation"
    } else if detail.contains("gitignored files changed") {
        "ignored-files-changed"
    } else {
        "checkout-unsafe"
    }
}

/// Every reason remove would refuse this slot now (#2945): the Rust
/// mirror of the Python `slot-blockers` collector. Read-only; an
/// empty blockers list means the preconditions pass.
pub(crate) fn slot_blockers(
    root: Option<&Path>,
    machine_override: Option<&str>,
    slot: &str,
) -> Result<Value> {
    require_fixture()?;
    let (cfg, selected) = load_cfg(root, machine_override)?;
    let config = load_config(root, machine_override)?;
    validate_name(&selected, "machine")?;
    validate_name(slot, "slot")?;
    // Unguarded: Python names the unknown slot before the root.
    let active = crate::hold_write::active_document_unguarded(root, &cfg, &selected)?;
    let record = active
        .get("slots")
        .and_then(Value::as_array)
        .and_then(|slots| {
            slots
                .iter()
                .find(|item| item.get("slot").and_then(Value::as_str) == Some(slot))
        })
        .cloned()
        .ok_or_else(|| format!("slot {slot} is not an active slot on {selected}"))?;
    // #2698: same named refusal as Python/other loaders (after the
    // unknown-slot error), including derived-splice records.
    crate::active_state::assert_validate_root_config_matches_rows(&cfg, &active)?;
    let generation = record
        .get("generation")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let mut blockers: Vec<Value> = Vec::new();
    let slot_path = match assert_record_paths(&cfg, &record)
        .and_then(|()| assert_slot_contents(&cfg, &record))
    {
        Ok(path) => path,
        Err(detail) => {
            return Ok(json!({
                "slot": slot,
                "generation": generation,
                "removable": false,
                "blockers": [{"kind": "slot-inconsistent", "detail": detail}],
            }));
        }
    };
    let handoff = record.get("handoff").cloned().unwrap_or(Value::Null);
    let has_handoff = !handoff.is_null();
    if !has_handoff {
        blockers.push(json!({
            "kind": "no-handoff",
            "detail": format!(
                "slot {slot} has no owner-alive handoff; record one before removal"
            ),
        }));
    }
    // Declared outputs (#3344): the problems ride as blockers in their
    // own kinds, and a verified record partitions the ignored
    // inventories below. The soak serves Python here, but a native
    // caller shouldn't hear removable beside a removal refusal.
    let collected_outputs = match crate::outputs::gate(&cfg, &record)? {
        crate::outputs::Gate::Legacy => None,
        crate::outputs::Gate::Verified(collected) => Some(collected),
        crate::outputs::Gate::Blocked(problems) => {
            for item in problems {
                blockers.push(json!({"kind": item.kind, "detail": item.detail}));
            }
            None
        }
    };
    let recorded_ignored: Vec<Value> = if has_handoff {
        recorded_ignored_entries(&handoff).unwrap_or_default()
    } else {
        Vec::new()
    };
    // Python passes an expected set only when finish recorded ignored
    // files; an empty set would rename a dirty checkout to
    // ignored-files-changed, which a changed collected report exposed.
    let has_recorded_ignored = has_handoff
        && handoff
            .get("ignored_files")
            .and_then(Value::as_array)
            .is_some_and(|items| !items.is_empty());
    let mut accounting: Vec<crate::finish_write::AccountingEntry> = Vec::new();
    let mut final_heads: Vec<String> = Vec::new();
    let mut all_safe = true;
    for checkout in record
        .get("checkouts")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
    {
        let name = checkout
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let repository_raw = checkout
            .get("repository")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let repository = match stored_repository_path(&cfg, repository_raw) {
            Ok((_stored, repository)) => repository,
            Err(detail) => {
                all_safe = false;
                blockers.push(json!({
                    "kind": "checkout-unsafe",
                    "checkout": name,
                    "detail": detail,
                }));
                continue;
            }
        };
        let expected: Vec<(String, u64, String)> = recorded_ignored
            .iter()
            .filter(|entry| entry.get("checkout").and_then(Value::as_str) == Some(name.as_str()))
            .filter_map(|entry| {
                Some((
                    entry.get("path")?.as_str()?.to_string(),
                    entry.get("bytes")?.as_u64()?,
                    entry.get("sha256")?.as_str()?.to_string(),
                ))
            })
            .collect();
        let checkout_outputs =
            crate::outputs::entries_for_checkout(collected_outputs.as_ref(), &name);
        let judged = crate::finish_write::assert_checkout_safe_judged(
            &cfg,
            &config,
            &checkout,
            &repository,
            if has_handoff {
                Some(&mut accounting)
            } else {
                None
            },
            IgnoredMode::Refuse,
            None,
            if has_recorded_ignored {
                Some(&expected)
            } else {
                None
            },
            checkout_outputs.as_deref(),
            true,
        );
        match judged {
            Ok(safe) => {
                final_heads.push(
                    safe.get("head")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                );
            }
            Err(detail) => {
                all_safe = false;
                blockers.push(json!({
                    "kind": blocker_kind(&detail),
                    "checkout": name,
                    "detail": detail,
                }));
            }
        }
    }
    if has_handoff {
        let (_landed, _opened, unaccounted) = crate::finish_write::accounting_totals(&accounting);
        let discarded: Vec<String> = handoff
            .get("discarded_unaccounted")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| item.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        let remaining: Vec<Value> = unaccounted
            .iter()
            .filter(|(sha, _)| !discarded.contains(sha))
            .map(|(sha, subject)| json!({"sha": sha, "subject": subject}))
            .collect();
        if !remaining.is_empty() {
            blockers.push(json!({
                "kind": "unpushed-commits",
                "detail": crate::finish_write::accounting_refusal(slot, &accounting),
                "commits": remaining,
            }));
        }
        let recorded_heads: Vec<String> = record
            .get("checkouts")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .map(|item| {
                        item.get("head")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string()
                    })
                    .collect()
            })
            .unwrap_or_default();
        if all_safe && final_heads != recorded_heads {
            blockers.push(json!({
                "kind": "heads-changed-since-handoff",
                "detail": format!(
                    "slot {slot} changed after its handoff was recorded; preserve it for inspection"
                ),
            }));
        }
    }
    if let Err(detail) = assert_slot_unused(&slot_path, i64::from(std::process::id()), false) {
        blockers.push(json!({"kind": "live-processes", "detail": detail}));
    }
    Ok(json!({
        "slot": slot,
        "generation": generation,
        "removable": blockers.is_empty(),
        "blockers": blockers,
    }))
}

#[cfg(test)]
mod readonly_tree_tests {
    use super::{
        make_open_directory_writable, make_removal_tree_writable, make_removal_tree_writable_with,
    };
    use std::os::unix::ffi::OsStringExt as _;
    use std::os::unix::fs::PermissionsExt as _;
    use std::path::{Path, PathBuf};

    fn fixture(tag: &str) -> PathBuf {
        let base =
            std::env::temp_dir().join(format!("wrkslots-readonly-{tag}-{}", std::process::id()));
        restore(&base);
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        base
    }

    fn restore(path: &Path) {
        if let Ok(metadata) = std::fs::symlink_metadata(path) {
            if metadata.is_dir() {
                let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755));
                if let Ok(entries) = std::fs::read_dir(path) {
                    for entry in entries.flatten() {
                        restore(&entry.path());
                    }
                }
            }
        }
    }

    fn finish(base: &Path) {
        restore(base);
        let _ = std::fs::remove_dir_all(base);
    }

    fn mode(path: &Path) -> u32 {
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    fn chmod(path: &Path, value: u32) {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(value)).unwrap();
    }

    #[test]
    fn writable_walk_skips_symlinks_and_keeps_non_utf8_names() {
        let base = fixture("walk");
        let root = base.join("slot");
        let nested = root.join("a").join("b");
        let non_utf8 = root.join(std::ffi::OsString::from_vec(b"dir-\xff".to_vec()));
        let sentinel = base.join("sentinel");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::create_dir_all(&non_utf8).unwrap();
        std::fs::create_dir_all(&sentinel).unwrap();
        std::fs::write(nested.join("f"), "x").unwrap();
        std::fs::write(sentinel.join("keep"), "keep").unwrap();
        std::os::unix::fs::symlink(&sentinel, root.join("link")).unwrap();
        chmod(&nested.join("f"), 0o444);
        for path in [&nested, &root.join("a"), &non_utf8, &sentinel, &root] {
            chmod(path, 0o555);
        }
        let result = make_removal_tree_writable(&root);
        let observed = (
            mode(&root),
            mode(&root.join("a")),
            mode(&nested),
            mode(&non_utf8),
            mode(&sentinel),
            mode(&nested.join("f")),
            std::fs::read_to_string(sentinel.join("keep")).unwrap(),
        );
        finish(&base);
        assert_eq!(result, Ok(()));
        assert_eq!(
            observed,
            (0o755, 0o755, 0o755, 0o755, 0o555, 0o444, "keep".to_string())
        );
    }

    #[test]
    fn writable_walk_refuses_a_child_mount_before_chmod() {
        let base = fixture("mount");
        let root = base.join("slot");
        let child = root.join("child");
        std::fs::create_dir_all(&child).unwrap();
        chmod(&child, 0o555);
        let result = make_removal_tree_writable_with(&root, &|_dir, path| {
            Some(if path.file_name().is_some_and(|name| name == "child") {
                2
            } else {
                1
            })
        });
        let observed = mode(&child);
        finish(&base);
        assert!(result.unwrap_err().contains("another mount"));
        assert_eq!(observed, 0o555);
    }

    #[test]
    fn writable_walk_refuses_another_device_before_chmod() {
        let base = fixture("device");
        let root = base.join("slot");
        std::fs::create_dir_all(&root).unwrap();
        chmod(&root, 0o555);
        let dir = std::fs::File::open(&root).unwrap();
        let result = make_open_directory_writable(&dir, 0, 1, &root, &|_dir, _path| Some(1));
        let observed = mode(&root);
        finish(&base);
        assert!(result.unwrap_err().contains("another mount"));
        assert_eq!(observed, 0o555);
    }
}
