//! Doctor findings composition: the snapshot scope, plus the full
//! command's ported findings.
//!
//! `parse_doctor` composes the tolerant per-record status diagnosis
//! with the snapshot findings, while `doctor_cli` adds storage,
//! identity, image, harness, Eden, and journal findings in Python's
//! order. It doesn't claim whole-doctor parity; `doctor_cli` names
//! the groups that stay with Python. Read-only, except that the
//! Eden discovery probes run `sl` and `git` the way Python's do.

use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::active_state::load_cfg;
use crate::config_validate::load_config;
use crate::journals_state::parse_journals;
use crate::status_state::status_records;

type Result<T> = std::result::Result<T, String>;

const REMEDY: &str = "inspect the named condition; diagnosis alone authorizes no mutation";

fn harness_findings(cfg: &crate::active_state::Cfg, records: &[Value]) -> Vec<Value> {
    let Some(harness) = cfg.harness_repo.as_deref() else {
        return Vec::new();
    };
    let mut findings = Vec::new();
    for record in records {
        if record.get("harness_checkout").and_then(Value::as_bool) != Some(true) {
            continue;
        }
        let info = crate::audit_state::harness_unpushed_state(cfg, record);
        let label = match info.get("has_unpushed_work") {
            Some(Value::Bool(true)) => "yes",
            Some(Value::Bool(false)) => "no",
            _ => "unknown",
        };
        findings.push(note(
            "harness-checkout-slot",
            record.get("slot").and_then(Value::as_str),
            record.get("machine").and_then(Value::as_str),
            format!(
                "slot includes harness repo {harness:?} reason={:?} has_unpushed_work={label} (stored refs, no fetch); retire clean ones first: publish work, wrkslots finish, normal remove, then recreate product-only; never delete work by hand",
                record.get("harness_checkout_reason").and_then(Value::as_str)
            ),
        ));
    }
    findings
}

fn note(kind: &str, slot: Option<&str>, machine: Option<&str>, detail: String) -> Value {
    json!({
        "kind": kind,
        "scope": "operational",
        "slot": slot,
        "slot_type": Value::Null,
        "machine": machine,
        "checkout": Value::Null,
        "detail": detail,
        "remedy": REMEDY,
    })
}

/// One Eden probe: argv in, `(returncode, stdout, stderr)` out,
/// mirroring Python's `eden.Runner`. Doctor takes runners as
/// parameters so its tests never need a real Sapling or manager.
type EdenRunner<'a> = &'a dyn Fn(&[String]) -> Result<(i32, String, String)>;

fn run_eden_command(
    argv: &[String],
    remove_reader_lock: bool,
    close_stdin: bool,
) -> Result<(i32, String, String)> {
    use std::os::unix::process::ExitStatusExt as _;
    use std::process::{Command, Stdio};
    let Some((program, args)) = argv.split_first() else {
        return Err("cannot run an empty Eden probe".to_string());
    };
    let mut command = Command::new(program);
    command.args(args);
    if remove_reader_lock {
        command.env_remove("WRKSLOTS_HELD_READER_LOCK");
    }
    // `output` would close stdin by itself; Python's ordinary
    // runner inherits it, and only the manager runner closes it.
    command.stdin(if close_stdin {
        Stdio::null()
    } else {
        Stdio::inherit()
    });
    // No timeout, as in Python: doctor's probes aren't the bounded
    // identity-drift Git reads, and a missing `sl` propagates the
    // way Python's traceback does rather than reading as a finding.
    let output = command
        .output()
        .map_err(|error| format!("cannot run {program}: {error}"))?;
    let code = output
        .status
        .code()
        .unwrap_or_else(|| -output.status.signal().unwrap_or(1));
    Ok((
        code,
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    ))
}

/// Python `_eden_runner` without a timeout: the caller's
/// environment, minus the reader-lock re-entrancy token.
fn eden_runner(argv: &[String]) -> Result<(i32, String, String)> {
    run_eden_command(argv, true, false)
}

/// The transient user-manager service that runs one probe in the
/// host mount namespace, mirroring Python `_eden_host_runner`.
fn eden_host_argv(probe_slice: Option<&str>, argv: &[String]) -> Vec<String> {
    let mut command: Vec<String> = [
        "systemd-run",
        "--user",
        "--wait",
        "--pipe",
        "--collect",
        "-p",
        "PrivateMounts=no",
    ]
    .iter()
    .map(|item| item.to_string())
    .collect();
    if let Some(slice) = probe_slice {
        command.push("-p".to_string());
        command.push(format!("Slice={slice}"));
    }
    command.push("--".to_string());
    command.extend(argv.iter().cloned());
    command
}

/// Python `_eden_manager_runner`: stdin is /dev/null, because a
/// transient probe service must never read the caller's terminal,
/// and the environment stands as it is.
fn eden_host_runner(probe_slice: Option<&str>, argv: &[String]) -> Result<(i32, String, String)> {
    run_eden_command(&eden_host_argv(probe_slice, argv), false, true)
}

/// Whether `path` is `root` or lives beneath it, lexically,
/// mirroring Python `eden.is_inside`.
fn eden_is_inside(path: &str, root: &str) -> bool {
    path == root || path.starts_with(&format!("{}/", root.trim_end_matches('/')))
}

fn eden_realpath(path: &Path) -> String {
    crate::config_validate::resolve_existing_prefix(path)
        .to_string_lossy()
        .into_owned()
}

/// Why `mount` does not discover as itself, or None when it does,
/// mirroring Python `_eden_discovery_problem`. The answers are
/// judged as exact strings here; only the in-image proof
/// canonicalizes them.
fn eden_discovery_problem(mount: &str, runner: EdenRunner<'_>) -> Result<Option<String>> {
    let argv = |items: &[&str]| {
        items
            .iter()
            .map(|item| item.to_string())
            .collect::<Vec<_>>()
    };
    let (rc, stdout, stderr) = runner(&argv(&["sl", "--cwd", mount, "root"]))?;
    if rc != 0 {
        let detail = [stderr.trim(), stdout.trim(), "sl root failed"]
            .into_iter()
            .find(|item| !item.is_empty())
            .unwrap_or_default();
        return Ok(Some(format!(
            "sl root does not answer at Eden mount {mount}: {detail}"
        )));
    }
    let reported = stdout.trim();
    if reported != mount {
        return Ok(Some(format!(
            "sl root at Eden mount {mount} reports {}; mutating through it would move the outer checkout",
            crate::storage_state::py_repr(reported)
        )));
    }
    let git_marker = Path::new(mount).join(".git");
    if git_marker.exists() || git_marker.is_symlink() {
        let (rc, stdout, stderr) =
            runner(&argv(&["git", "-C", mount, "rev-parse", "--show-toplevel"]))?;
        if rc != 0 {
            let detail = [stderr.trim(), stdout.trim(), "git rev-parse failed"]
                .into_iter()
                .find(|item| !item.is_empty())
                .unwrap_or_default();
            return Ok(Some(format!(
                "git toplevel does not answer at Eden mount {mount}: {detail}"
            )));
        }
        let reported = stdout.trim();
        if reported != mount {
            return Ok(Some(format!(
                "git toplevel at Eden mount {mount} reports {}; mutating through it would move the outer checkout",
                crate::storage_state::py_repr(reported)
            )));
        }
    }
    Ok(None)
}

/// Prove `mount` discovers as itself in both sl forms, mirroring
/// Python `eden.discovery_proof`: `(proven, detail)`, first
/// failure wins, and there's no Git probe on this route.
fn eden_discovery_proof(mount: &str, runner: EdenRunner<'_>) -> Result<(bool, String)> {
    let canonical = eden_realpath(Path::new(mount));
    for (form, argv) in [
        ("sl -R", vec!["sl", "-R", mount, "root"]),
        ("sl --cwd", vec!["sl", "--cwd", mount, "root"]),
    ] {
        let argv: Vec<String> = argv.iter().map(|item| item.to_string()).collect();
        let (rc, stdout, stderr) = runner(&argv)?;
        if rc != 0 {
            let detail = [stderr.trim(), stdout.trim(), "sl root failed"]
                .into_iter()
                .find(|item| !item.is_empty())
                .unwrap_or_default();
            return Ok((
                false,
                format!("{form} root does not answer at {mount}: {detail}"),
            ));
        }
        let reported = eden_realpath(Path::new(stdout.trim()));
        if reported != canonical {
            return Ok((
                false,
                format!(
                    "{form} root at {mount} reports {}, not the mount itself",
                    crate::storage_state::py_repr(&reported)
                ),
            ));
        }
    }
    Ok((true, canonical))
}

/// Whether `mount` is an in-image Eden mount, mirroring Python
/// `_eden_mount_in_image` exactly: the binds mount directory is
/// judged in every layout, so a direct layout's mounts read as
/// outer ones here too.
fn eden_mount_in_image(cfg: &crate::active_state::Cfg, mount: &Path) -> bool {
    cfg.eden_in_image_mounts
        && eden_is_inside(
            &eden_realpath(mount),
            &eden_realpath(&crate::worktrees_image::image_mount_dir(&cfg.control)),
        )
}

fn eden_checkouts<'a>(
    cfg: &crate::active_state::Cfg,
    records: &[&'a Value],
) -> Vec<(&'a Value, &'a Value)> {
    let mut found = Vec::new();
    for record in records {
        if record.get("machine").and_then(Value::as_str) != Some(cfg.machine.as_str()) {
            continue;
        }
        for checkout in record
            .get("checkouts")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            if checkout.get("vcs").and_then(Value::as_str) == Some("eden") {
                found.push((*record, checkout));
            }
        }
    }
    found
}

/// Doctor re-check: live Eden mounts must discover as themselves
/// (#1555), mirroring Python `_eden_discovery_doctor_findings`.
/// Only the selected machine is judged, even under
/// `--all-machines`, and a mount that isn't a directory is skipped
/// without a word.
fn eden_discovery_findings(
    cfg: &crate::active_state::Cfg,
    records: &[&Value],
    runner: EdenRunner<'_>,
    host_runner: EdenRunner<'_>,
) -> Result<Vec<Value>> {
    let mut findings = Vec::new();
    for (record, checkout) in eden_checkouts(cfg, records) {
        let raw = checkout
            .get("path")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let mount = crate::finish_write::stored_path(cfg, raw, "checkout path")?;
        if !mount.is_dir() {
            continue;
        }
        let mount_text = mount.to_string_lossy().into_owned();
        let (problem, prefix) = if eden_mount_in_image(cfg, &mount) {
            // An in-image mismatch is an ERROR, judged by the
            // host-namespace proof, not the caller's namespace view.
            let (proven, detail) = eden_discovery_proof(&mount_text, host_runner)?;
            (
                if proven { None } else { Some(detail) },
                "ERROR: in-image Eden mount: ",
            )
        } else {
            (eden_discovery_problem(&mount_text, runner)?, "")
        };
        if let Some(problem) = problem {
            let mut finding = note(
                "eden-discovery-mismatch",
                record.get("slot").and_then(Value::as_str),
                record.get("machine").and_then(Value::as_str),
                format!(
                    "{prefix}{problem}; use 'sl -R {}' until the mount discovers as itself again",
                    mount.display()
                ),
            );
            finding["checkout"] = checkout.get("name").cloned().unwrap_or(Value::Null);
            findings.push(finding);
        }
    }
    Ok(findings)
}

/// One backing's leftover seed staging, by its exact generated
/// shape, mirroring Python `_eden_staging_leftovers`: seeding's own
/// scan, so doctor can't claim staging seeding wouldn't. A root
/// that isn't a real directory holds nothing, while an unreadable
/// real root propagates.
fn eden_staging_leftovers(root: &Path, name: &str) -> Result<Vec<String>> {
    if !crate::active_state::real_directory(root) {
        return Ok(Vec::new());
    }
    let prefix = format!(".seeding-{name}-");
    let mut found = Vec::new();
    let entries = std::fs::read_dir(root)
        .map_err(|error| format!("cannot list Eden backing root {}: {error}", root.display()))?;
    for entry in entries {
        let entry = entry.map_err(|error| {
            format!("cannot list Eden backing root {}: {error}", root.display())
        })?;
        let item = entry.file_name().to_string_lossy().into_owned();
        if let Some(token) = item.strip_prefix(&prefix) {
            if token.chars().count() == 8
                && token
                    .chars()
                    .all(|item| item.is_ascii_digit() || ('a'..='f').contains(&item))
            {
                found.push(item);
            }
        }
    }
    found.sort();
    Ok(found)
}

/// Doctor findings for the in-image Eden backing (#1567),
/// read-only, mirroring Python `_eden_backing_doctor_findings`.
///
/// The configured store comes first -- one unmounted finding, or a
/// first problem per entry in configuration order, then the sorted
/// union of seed staging -- and Eden repositories recorded inside
/// slot storage come last, whether or not an image is configured
/// or mounted. Doctor never creates the cache it judges.
fn eden_backing_findings(
    cfg: &crate::active_state::Cfg,
    settings: Option<&crate::worktrees_image::WorktreesImageSettings>,
    records: &[&Value],
) -> Result<Vec<Value>> {
    let mut findings = Vec::new();
    if let Some(settings) = settings {
        if let Some(entries) = settings
            .eden_backing_repos
            .as_ref()
            .filter(|entries| !entries.is_empty())
        {
            let names = entries
                .iter()
                .map(|(name, _suffix)| name.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            if cfg.worktrees_image_state != crate::worktrees_image::MOUNTED {
                findings.push(note(
                    "eden-backing",
                    None,
                    Some(cfg.machine.as_str()),
                    format!(
                        "configuration.worktrees_image.eden_backing_repo={} cannot be checked: worktrees image is {}; remedy: wrkslots worktrees-image mount",
                        crate::storage_state::py_repr(&names),
                        cfg.worktrees_image_state
                    ),
                ));
            } else {
                let mount_point = settings.mount_point(&cfg.control, &cfg.worktrees);
                let backing_root = mount_point.join(crate::worktrees_image::EDEN_BACKING_SUBDIR);
                for (_name, suffix) in entries {
                    // The lexical path, judged the way a launch
                    // judges it: a resolved reading followed a
                    // linked root onto the host and called the store
                    // healthy (#1567).
                    let lexical = backing_root.join(suffix);
                    if let Some(shape) = crate::active_state::eden_store_shape_problem(
                        &mount_point,
                        &backing_root,
                        &lexical,
                        true,
                    ) {
                        findings.push(note(
                            "eden-backing",
                            None,
                            Some(cfg.machine.as_str()),
                            shape,
                        ));
                        continue;
                    }
                    if let Some(problem) = crate::active_state::backing_repo_problem(&lexical) {
                        // A destination that already stands isn't
                        // seeded past, so the seed verb alone would
                        // send the operator to a refusal.
                        let detail = if std::fs::symlink_metadata(&lexical).is_ok() {
                            format!(
                                "{problem}; remedy: inspect it and remove it by hand first, because seeding refuses an existing destination, then wrkslots worktrees-image seed-eden-backing --from <host backing repo>"
                            )
                        } else {
                            format!(
                                "{problem}; remedy: wrkslots worktrees-image seed-eden-backing --from <host backing repo>"
                            )
                        };
                        findings.push(note(
                            "eden-backing",
                            None,
                            Some(cfg.machine.as_str()),
                            detail,
                        ));
                        continue;
                    }
                    let (_writable, _cache, launch_problem) =
                        crate::active_state::writable_eden(cfg, Some(&lexical), false);
                    if let Some(launch_problem) = launch_problem {
                        findings.push(note(
                            "eden-backing",
                            None,
                            Some(cfg.machine.as_str()),
                            launch_problem,
                        ));
                    }
                }
                let mut staging = std::collections::BTreeSet::new();
                for (name, _suffix) in entries {
                    staging.extend(eden_staging_leftovers(&backing_root, name)?);
                }
                for item in staging {
                    let entry = backing_root.join(&item);
                    let detail = if crate::active_state::real_directory(&entry) {
                        format!(
                            "interrupted seed staging left at {}; inspect it, then rerun seed-eden-backing --yes --clean-staging",
                            entry.display()
                        )
                    } else {
                        format!(
                            "interrupted seed staging left at {} is linked or not a directory; remove it by hand before seeding",
                            entry.display()
                        )
                    };
                    findings.push(note(
                        "eden-backing",
                        None,
                        Some(cfg.machine.as_str()),
                        detail,
                    ));
                }
            }
        }
    }
    for (record, checkout) in eden_checkouts(cfg, records) {
        let repository = checkout
            .get("repository")
            .and_then(Value::as_str)
            .unwrap_or_default();
        // The in-image root is exempt whenever a section applies on
        // this host, as Python has it: no configured backing and an
        // unmounted image don't change where that root belongs.
        if let Some(settings) = settings {
            let backing_root = settings
                .mount_point(&cfg.control, &cfg.worktrees)
                .join(crate::worktrees_image::EDEN_BACKING_SUBDIR);
            if Path::new(repository).parent() == Some(backing_root.as_path())
                || eden_is_inside(repository, &backing_root.to_string_lossy())
            {
                continue;
            }
        }
        let mut roots = vec![cfg.worktrees.clone()];
        roots.extend(crate::active_state::validate_bases(cfg));
        for root_path in roots {
            if eden_is_inside(repository, &root_path.to_string_lossy()) {
                let mut finding = note(
                    "eden-backing",
                    record.get("slot").and_then(Value::as_str),
                    record.get("machine").and_then(Value::as_str),
                    format!(
                        "Eden backing repository {repository} lives inside slot storage; backings belong outside slots (host store or the in-image .eden-backing root)"
                    ),
                );
                finding["checkout"] = checkout.get("name").cloned().unwrap_or(Value::Null);
                findings.push(finding);
                break;
            }
        }
    }
    Ok(findings)
}

fn glob_match(pattern: &str, name: &str) -> bool {
    let parts: Vec<&str> = pattern.split('*').collect();
    if parts.len() == 1 {
        return pattern == name;
    }
    let mut rest = name;
    for (index, part) in parts.iter().enumerate() {
        if part.is_empty() {
            continue;
        }
        if index == 0 {
            match rest.strip_prefix(part) {
                Some(stripped) => rest = stripped,
                None => return false,
            }
        } else if index == parts.len() - 1 {
            if !rest.ends_with(part) {
                return false;
            }
            rest = &rest[..rest.len() - part.len()];
        } else {
            match rest.find(part) {
                Some(position) => rest = &rest[position + part.len()..],
                None => return false,
            }
        }
    }
    true
}

fn partial_leftovers(control: &Path) -> Result<Vec<String>> {
    let patterns = [
        "ACTIVE.*.json.tmp.*",
        "ARCHIVED.*.json.tmp.*",
        "ACTIVE.*.journal.tmp.*",
        "CREATE.*.journal.tmp.*",
        "FINISH.*.journal.tmp.*",
    ];
    let entries = std::fs::read_dir(control).map_err(|error| {
        format!(
            "cannot list control directory {}: {error}",
            control.display()
        )
    })?;
    let mut names: Vec<(String, bool, std::path::PathBuf)> = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|error| {
            format!(
                "cannot list control directory {}: {error}",
                control.display()
            )
        })?;
        let path = entry.path();
        let is_real_dir = path
            .symlink_metadata()
            .map(|meta| meta.is_dir())
            .unwrap_or(false);
        names.push((
            entry.file_name().to_string_lossy().into_owned(),
            is_real_dir,
            path,
        ));
    }
    let mut leftovers: Vec<String> = Vec::new();
    for pattern in patterns {
        let mut matched: Vec<String> = names
            .iter()
            .filter(|(name, _, _)| glob_match(pattern, name))
            .map(|(name, _, _)| name.clone())
            .collect();
        matched.sort();
        leftovers.extend(matched);
    }
    let mut event_dirs: Vec<&(String, bool, std::path::PathBuf)> = names
        .iter()
        .filter(|(name, is_dir, _)| name.starts_with("EVENTS.") && *is_dir)
        .collect();
    event_dirs.sort();
    for (_, _, directory) in event_dirs {
        let entries = std::fs::read_dir(directory)
            .map_err(|error| format!("cannot list event log {}: {error}", directory.display()))?;
        let mut matched: Vec<String> = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|error| {
                format!("cannot list event log {}: {error}", directory.display())
            })?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if glob_match("*.json.tmp.*", &name) {
                matched.push(name);
            }
        }
        matched.sort();
        leftovers.extend(matched);
    }
    Ok(leftovers)
}

/// Diagnose the registry the way the existing doctor does: tolerant
/// status records plus operational findings. Scoped to the selected
/// machine unless `all_machines`, like the existing command.
pub(crate) fn parse_doctor(
    root: Option<&Path>,
    machine_override: Option<&str>,
    all_machines: bool,
) -> Result<Value> {
    let (cfg, selected) = load_cfg(root, machine_override)?;
    let config = load_config(root, machine_override)?;
    let cap = config
        .get("max_active_slots")
        .cloned()
        .unwrap_or(Value::Null);
    let (all_machines_list, all_records) = status_records(root, true)?;
    let (machines, records): (Vec<String>, Vec<Value>) = if all_machines {
        (all_machines_list, all_records)
    } else {
        (
            all_machines_list
                .into_iter()
                .filter(|machine| machine == &selected)
                .collect(),
            all_records
                .into_iter()
                .filter(|record| {
                    record.get("machine").and_then(Value::as_str) == Some(selected.as_str())
                })
                .collect(),
        )
    };
    let mut findings: Vec<Value> = Vec::new();
    for record in &records {
        let slot = record.get("slot").and_then(Value::as_str);
        let machine = record.get("machine").and_then(Value::as_str);
        if let Some(error) = record.get("hold_error").and_then(Value::as_str) {
            findings.push(note("invalid-hold", slot, machine, error.to_string()));
        }
        if record.get("owner_state").and_then(Value::as_str) == Some("dead") {
            let detail = record
                .get("owner_detail")
                .and_then(Value::as_str)
                .unwrap_or_default();
            findings.push(note(
                "dead-owner",
                slot,
                machine,
                format!(
                    "recorded owner is not running ({detail}); the slot is held by a row whose owner has exited"
                ),
            ));
        } else if let Some(finding) = owner_live_heartbeat_expired(record, slot, machine) {
            findings.push(finding);
        }
        if let Some(finding) = unbound_owner(record, slot, machine) {
            findings.push(finding);
        }
    }
    let journals = parse_journals(root)?;
    if let Some(names) = journals.get("journals").and_then(Value::as_array) {
        for name in names.iter().filter_map(|name| name.as_str()) {
            findings.push(note(
                "unfinished-journal",
                None,
                None,
                format!("recovery required: {name}"),
            ));
        }
    }
    for row in crate::quarantine_write::quarantined_rows(&cfg) {
        let age = match row.get("age_seconds").and_then(Value::as_u64) {
            Some(seconds) => format!("{seconds}s"),
            None => "unknown".to_string(),
        };
        findings.push(note(
            "quarantined-journal",
            row.get("slot").and_then(Value::as_str),
            row.get("machine").and_then(Value::as_str),
            format!(
                "quarantined journal {} retained for inspection (age {age}); report-only in v1, hand restore is in the user guide",
                row.get("journal").and_then(Value::as_str).unwrap_or_default()
            ),
        ));
    }
    for name in partial_leftovers(&cfg.control)? {
        findings.push(note(
            "partial-atomic-update",
            None,
            None,
            format!("interrupted write left {name}; preserve it and run 'wrkslots recover'"),
        ));
    }
    if let Some(cap_value) = cap.as_i64() {
        let mine = records
            .iter()
            .filter(|record| record.get("machine").and_then(Value::as_str) == Some(&selected))
            .count();
        if mine as i64 > cap_value {
            findings.push(note(
                "cap-breach",
                None,
                Some(&selected),
                format!(
                    "{mine} active slot(s) against max_active_slots={cap_value} (excess {})",
                    mine as i64 - cap_value
                ),
            ));
        }
    }
    findings.extend(harness_findings(&cfg, &records));
    Ok(json!({
        "machines": machines,
        "active": records,
        "max_active_slots": cap,
        "findings": findings,
    }))
}

/// How long past its time-to-live a live owner's heartbeat must have lapsed
/// before doctor reports it (#2466), as the Python edition's
/// `_OWNER_LIVE_EXPIRED_FINDING_FLOOR_SECONDS`.
const OWNER_LIVE_EXPIRED_FINDING_FLOOR_SECONDS: i64 = 3600;

/// Heartbeat age past which doctor reports a live owner: one more
/// time-to-live, never less than the floor.
fn owner_live_expired_finding_threshold(ttl: i64) -> i64 {
    ttl + ttl.max(OWNER_LIVE_EXPIRED_FINDING_FLOOR_SECONDS)
}

/// Doctor's finding for a live owner whose heartbeat lapsed (#2466), as the
/// Python edition's `_owner_live_heartbeat_expired_finding`: only past the
/// threshold, measured from the recorded heartbeat, and keyed by its slot;
/// the detail never carries the command line (consumers relay details into
/// posts), which stays in the row's `owner_process`.
/// The status row carries `owner_process` whenever its owner is live and
/// the heartbeat expired.
fn owner_live_heartbeat_expired(
    record: &Value,
    slot: Option<&str>,
    machine: Option<&str>,
) -> Option<Value> {
    if record.get("owner_state").and_then(Value::as_str) != Some("live") {
        return None;
    }
    let process = record
        .get("owner_process")
        .filter(|value| !value.is_null())?;
    let heartbeat_at = record.get("heartbeat_at").and_then(Value::as_str)?;
    let ttl = record
        .get("heartbeat_ttl_seconds")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let stamp = crate::schema::parse_timestamp_instant(heartbeat_at, "heartbeat_at").ok()?;
    let now_millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as i64)
        .unwrap_or(0);
    let age = ((now_millis - stamp.timestamp_millis()) as f64 / 1000.0).max(0.0);
    let threshold = owner_live_expired_finding_threshold(ttl);
    if age <= threshold as f64 {
        return None;
    }
    let shown = |key: &str| crate::status_state::display_value(process.get(key));
    let mut finding = note(
        "owner-live-heartbeat-expired",
        slot,
        machine,
        format!(
            "recorded owner PID {} ({}, started {}, cgroup {}) is still running although its heartbeat lapsed (last {heartbeat_at}, time-to-live {ttl}s, reported past {threshold}s)",
            shown("pid"),
            shown("comm"),
            shown("started_at"),
            shown("cgroup"),
        ),
    );
    finding["remedy"] = json!(
        "if that process is a leftover of the slot's agent, stop it by its PID (never by a name pattern) or have the owner release the slot; if it is the real owner, have it renew its heartbeat; diagnosis alone authorizes no mutation"
    );
    Some(finding)
}

/// An agent slot still unbound this long after its create is reported
/// (#2645), as the Python edition's `_UNBOUND_OWNER_FINDING_SECONDS`.
const UNBOUND_OWNER_FINDING_SECONDS: i64 = 15 * 60;

/// Python `_unbound_owner_finding`: an `unbound-owner` note for an agent
/// slot whose owner is still unbound more than
/// [`UNBOUND_OWNER_FINDING_SECONDS`] after create. The words depend only on
/// the stored row (no live age, no liveness probe), so both editions and
/// both doctor forms print the same finding. adopt is offered only for a
/// slot whose liveness_state in `status --format json` is "alive" (the text
/// form does not print that field, and "live" is not one of its values),
/// never for "dead" or "unverifiable", and never once a handoff is recorded.
fn unbound_owner(record: &Value, slot: Option<&str>, machine: Option<&str>) -> Option<Value> {
    if !crate::status_state::owner_unbound(record) {
        return None;
    }
    let created_at = record.get("created_at").and_then(Value::as_str)?;
    let stamp = crate::schema::parse_timestamp_instant(created_at, "created_at").ok()?;
    let now_millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as i64)
        .unwrap_or(0);
    let age = (now_millis - stamp.timestamp_millis()) as f64 / 1000.0;
    if age <= UNBOUND_OWNER_FINDING_SECONDS as f64 {
        return None;
    }
    let head = format!(
        "owner unbound more than {UNBOUND_OWNER_FINDING_SECONDS}s after create (created {created_at}): the owner process is unknown (never bound); a null owner is not evidence of death; liveness_state decides"
    );
    let handoff_recorded_at = record
        .get("handoff")
        .filter(|handoff| !handoff.is_null())
        .map(|handoff| {
            handoff
                .get("recorded_at")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned()
        });
    let (detail, remedy) = if let Some(recorded_at) = handoff_recorded_at {
        (
            format!("{head}; handoff pending (recorded {recorded_at}): the slot awaits removal"),
            "a handoff is recorded, so the slot awaits removal (see 'wrkslots remove --help'); do not adopt it, which would bind a live owner and block that removal; diagnosis alone authorizes no mutation".to_string(),
        )
    } else {
        let adopt = format!(
            "wrkslots adopt {} --agent {} --owner-pid \"$PPID\" --expected-generation {}",
            slot.unwrap_or_default(),
            record
                .get("agent")
                .and_then(Value::as_str)
                .unwrap_or_default(),
            record
                .get("generation")
                .and_then(Value::as_i64)
                .unwrap_or(0),
        );
        (
            format!(
                "{head}; if this slot's liveness_state in 'wrkslots status --format json' is \"alive\", bind it from the agent's own tool shell with: {adopt}"
            ),
            format!(
                "read this slot's liveness_state in 'wrkslots status --format json' (the text form does not print it): if it is \"alive\", from the agent's own tool shell ($PPID is its harness process): {adopt}; if it is \"dead\", never adopt: see 'wrkslots recover-unbound-owner --help'; if it is \"unverifiable\", neither adopt nor recover it on this evidence: see liveness_detail, resolve why the liveness authority could not answer, then read it again; diagnosis alone authorizes no mutation"
            ),
        )
    };
    let mut finding = note("unbound-owner", slot, machine, detail);
    finding["remedy"] = json!(remedy);
    Some(finding)
}

/// The Python `doctor` command's output, envelope and human form.
///
/// Unlike the scoped [`parse_doctor`], this composes the ported
/// findings in the Python doctor's order — registry storage
/// inconsistencies first, then per-record operational notes
/// including event-derived owner releases, identity drift,
/// slot-image attachment findings, journals, interrupted atomic
/// writes, the cap breach, harness checkouts, Eden discovery and
/// backing, validation exclusion, and interrupted mutations — and
/// the envelope (`schema`, roots, `event_counts`). Whole-doctor
/// parity isn't claimed: proof-mirror, shared-submodule,
/// worktree-config, Eden-cap (with its `eden` section and the rows'
/// `eden_discovery` field), partial scan, and kache findings stay
/// with Python.
pub(crate) fn doctor_cli(
    root: Option<&Path>,
    machine_override: Option<&str>,
    all_machines: bool,
    human: bool,
    quick: bool,
    stray_worktrees: bool,
    repositories: &[String],
) -> Result<String> {
    if stray_worktrees {
        return crate::reap_strays::doctor_stray_worktrees(
            root,
            machine_override,
            repositories,
            !human,
        );
    }
    if quick {
        return doctor_quick(root, machine_override, all_machines, human);
    }
    // Published only from a read the registry did not change under
    // (#1200 rust-status-consistency).
    let (cfg, _selected) = load_cfg(root, machine_override)?;
    crate::global_state::consistent_read(&cfg.control, || {
        doctor_cli_once(root, machine_override, all_machines, human)
    })
}

/// Snapshot-only doctor for periodic gates (#1706), mirroring the
/// Python `doctor --quick`: scoped snapshot findings plus interrupted
/// journals, with per-class counts and the skipped list. No Git census
/// and no liveness probe runs.
fn doctor_quick(
    root: Option<&Path>,
    machine_override: Option<&str>,
    all_machines: bool,
    human: bool,
) -> Result<String> {
    let started = std::time::Instant::now();
    let (cfg, _selected) = load_cfg(root, machine_override)?;
    let config = load_config(root, machine_override)?;
    let envelope = parse_doctor(root, machine_override, all_machines)?;
    let mut findings = envelope
        .get("findings")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let journals = parse_journals(root)?;
    let names: Vec<String> = journals
        .get("journals")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|name| name.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let reports = crate::journals_state::journal_reports(&cfg, &names);
    for report in &reports {
        let kind = if report.get("state").and_then(Value::as_str) == Some("in-progress") {
            "journal-in-progress"
        } else {
            "interrupted-mutation"
        };
        let mut finding = note(
            kind,
            report.get("slot").and_then(Value::as_str),
            Some(cfg.machine.as_str()),
            format!(
                "{} ({})",
                crate::journals_state::format_journal_report(report),
                report
                    .get("reason")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
            ),
        );
        finding["remedy"] = json!(format!(
            "run '{}' to resume the recorded operation; diagnosis alone authorizes no mutation",
            report
                .get("recover_command")
                .and_then(Value::as_str)
                .unwrap_or_default()
        ));
        findings.push(finding);
    }
    let mut counts = serde_json::Map::new();
    for item in &findings {
        if let Some(kind) = item.get("kind").and_then(Value::as_str) {
            let entry = counts.entry(kind.to_string()).or_insert_with(|| json!(0));
            if let Some(number) = entry.as_i64() {
                *entry = json!(number + 1);
            }
        }
    }
    let total = started.elapsed().as_secs_f64();
    let skipped = json!([
        "storage census (filesystem and Git registration checks)",
        "identity drift",
        "slot-image lock findings",
        "owner liveness probes (rows report liveness unverifiable)",
        "proof-mirror findings",
        "shared-submodule findings",
        "worktree-config findings",
        "harness-checkout findings",
        "Eden discovery and backing findings",
        "kache store identity findings",
    ]);
    if !human {
        let mut quick_envelope = json!({
            "schema": 2,
            "quick": true,
            "project_root": cfg.root.to_string_lossy(),
            "worktrees_dir": cfg.worktrees.to_string_lossy(),
            "control_dir": cfg.control.to_string_lossy(),
            "layout": cfg.layout,
            "machines": envelope.get("machines").cloned().unwrap_or(json!([])),
            "active": envelope.get("active").cloned().unwrap_or(json!([])),
            "max_active_slots": envelope.get("max_active_slots").cloned().unwrap_or(Value::Null),
            "reader_floor": config.get("reader_floor").cloned().unwrap_or(json!(1)),
            "writer_ceiling": config.get("writer_ceiling").cloned().unwrap_or(json!(3)),
            "findings": findings,
            "counts_by_kind": counts,
            "interrupted_journals": reports,
            "skipped": skipped,
            "slowest_check": "snapshot",
            "timings": {"snapshot": total, "total": total},
            "subprocesses": 0,
        });
        if let (Some(local), Some(object)) =
            (config.get("local_override"), quick_envelope.as_object_mut())
        {
            object.insert("local_override".to_string(), local.clone());
        }
        return Ok(format!(
            "{}\n",
            serde_json::to_string_pretty(&crate::batch_text::sort_keys(&quick_envelope))
                .map_err(|error| format!("cannot encode doctor: {error}"))?
        ));
    }
    let active = envelope
        .get("active")
        .and_then(Value::as_array)
        .map_or(0, Vec::len);
    let mut out = format!(
        "project={} worktrees={} control={} layout={} active={} findings={} quick=true\n",
        cfg.root.display(),
        cfg.worktrees.display(),
        cfg.control.display(),
        cfg.layout,
        active,
        findings.len(),
    );
    if let Some(line) = crate::config_validate::local_override_line(&config) {
        out.push_str(&format!("{line}\n"));
    }
    let mut kinds: Vec<(&String, &Value)> = counts.iter().collect();
    kinds.sort_by(|a, b| a.0.cmp(b.0));
    for (kind, number) in kinds {
        out.push_str(&format!("  {number:>4}  {kind}\n"));
    }
    for report in &reports {
        out.push_str(&format!(
            "{}\n",
            crate::journals_state::format_journal_report(report)
        ));
    }
    out.push_str(
        "SKIPPED: storage census (filesystem and Git registration checks); identity drift; slot-image lock findings; owner liveness probes (rows report liveness unverifiable); proof-mirror findings; shared-submodule findings; worktree-config findings; harness-checkout findings; Eden discovery and backing findings; kache store identity findings\n",
    );
    out.push_str(&format!(
        "timing: total={total:.3}s slowest=total subprocesses=0\n"
    ));
    Ok(out)
}

fn doctor_cli_once(
    root: Option<&Path>,
    machine_override: Option<&str>,
    all_machines: bool,
    human: bool,
) -> Result<String> {
    let doctor_started = std::time::Instant::now();
    let (mut cfg, selected) = load_cfg(root, machine_override)?;
    let config = load_config(root, machine_override)?;
    // The section is parsed once, from the normalized config, and
    // its state comes from the host mount table the way Python
    // classifies it at load. `load_cfg` reads `/proc/self`, so
    // doctor's own `cfg` carries the host answer for the scope line
    // and every Eden finding alike; the loader itself doesn't move.
    let wt_settings = match config.get("worktrees_image").filter(|v| v.is_object()) {
        Some(raw) => Some(crate::worktrees_image::settings_from_normalized_obj(raw)?),
        None => None,
    };
    if let Some(settings) = &wt_settings {
        let entries = crate::image_dispatch::host_mount_entries()?;
        cfg.worktrees_image_state =
            crate::worktrees_image::current_state(settings, &cfg.control, &cfg.worktrees, &entries)
                .to_string();
    }
    let cap = config
        .get("max_active_slots")
        .cloned()
        .unwrap_or(Value::Null);
    let (all_machine_names, records_all, live) =
        crate::status_state::status_records_with_live_owned(root, true)?;
    // The Python doctor validates the global state first (active and
    // archived overlap, duplicate slots or agents refuse), as
    // `status-text` does.
    crate::hold_write::validate_global(root, &cfg)?;
    let machines: Vec<String> = if all_machines {
        all_machine_names.clone()
    } else {
        all_machine_names
            .iter()
            .filter(|machine| *machine == &selected)
            .cloned()
            .collect()
    };
    // Event chains per machine: release lookups and the envelope's
    // event counts both read them, like the Python doctor.
    let mut events_by_machine: std::collections::HashMap<String, Vec<Value>> =
        std::collections::HashMap::new();
    for machine in &all_machine_names {
        let dir = cfg.control.join(format!("EVENTS.{machine}"));
        let events = if dir.is_dir() {
            crate::global_state::load_event_chain(&dir, machine)?
        } else {
            Vec::new()
        };
        events_by_machine.insert(machine.clone(), events);
    }
    // Release lookups are computed once per record; a malformed
    // release event refuses the doctor, as the Python edition's
    // release-state loading raises instead of skipping it.
    let mut releases: std::collections::HashMap<(String, String), Value> =
        std::collections::HashMap::new();
    for record in &records_all {
        let (Some(machine), Some(slot)) = (
            record.get("machine").and_then(Value::as_str),
            record.get("slot").and_then(Value::as_str),
        ) else {
            continue;
        };
        let events = events_by_machine
            .get(machine)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let (release, void) = crate::audit_state::release_state(&cfg, record, events)?;
        if let Some(release) = release {
            releases.insert(
                (machine.to_string(), slot.to_string()),
                crate::audit_state::release_obj(&release, void.as_deref()),
            );
        }
    }
    let release_for = |record: &Value| -> Option<Value> {
        let machine = record.get("machine").and_then(Value::as_str)?;
        let slot = record.get("slot").and_then(Value::as_str)?;
        releases
            .get(&(machine.to_string(), slot.to_string()))
            .cloned()
    };
    // Findings, in the Python doctor's composition order. #2790: a
    // live-owned slot's nested worktrees are rows, not findings (output
    // only; the census is unchanged).
    let (mut findings, nested_rows) = crate::status_state::present_nested_registrations(
        crate::status_state::storage_inconsistencies(root, &records_all)?,
        &live,
    );
    let nested: Vec<Value> = nested_rows
        .into_iter()
        .filter(|row| {
            all_machines || row.get("machine").and_then(Value::as_str) == Some(selected.as_str())
        })
        .collect();
    for record in &records_all {
        let slot = record.get("slot").and_then(Value::as_str);
        let machine = record.get("machine").and_then(Value::as_str);
        if let Some(error) = record.get("hold_error").and_then(Value::as_str) {
            findings.push(note("invalid-hold", slot, machine, error.to_string()));
        }
        if record.get("owner_state").and_then(Value::as_str) == Some("dead") {
            let detail = record
                .get("owner_detail")
                .and_then(Value::as_str)
                .unwrap_or_default();
            findings.push(note(
                "dead-owner",
                slot,
                machine,
                format!(
                    "recorded owner is not running ({detail}); the slot is held by a row whose owner has exited"
                ),
            ));
        } else if let Some(finding) = owner_live_heartbeat_expired(record, slot, machine) {
            findings.push(finding);
        }
        if let Some(finding) = unbound_owner(record, slot, machine) {
            findings.push(finding);
        }
        if let Some(release) = release_for(record) {
            let state = release
                .get("state")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let summary = release
                .get("summary")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let sequence = release
                .get("event_sequence")
                .and_then(Value::as_i64)
                .unwrap_or(0);
            if state == "released" {
                let generation = record
                    .get("generation")
                    .and_then(Value::as_i64)
                    .unwrap_or(0);
                findings.push(note(
                    "owner-released",
                    slot,
                    machine,
                    format!(
                        "{summary} (event {sequence}, generation {generation}); remove no longer waits for the owner's exit or the heartbeat time-to-live, and still requires the handoff read and an unused slot"
                    ),
                ));
            } else {
                let recorded_at = release
                    .get("recorded_at")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let void_reason = release
                    .get("void_reason")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                findings.push(note(
                    "owner-release-void",
                    slot,
                    machine,
                    format!(
                        "release at {recorded_at} (event {sequence}) no longer applies: {void_reason}"
                    ),
                ));
            }
        }
    }
    findings.extend(identity_drift_findings(root, &cfg, &config, &selected)?);
    findings.extend(crate::storage_state::image_findings(&cfg, &selected));
    let mut journal_report_names: Vec<String> = Vec::new();
    let journals = parse_journals(root)?;
    if let Some(names) = journals.get("journals").and_then(Value::as_array) {
        let name_strings: Vec<String> = names
            .iter()
            .filter_map(|name| name.as_str().map(str::to_string))
            .collect();
        for name in &name_strings {
            findings.push(note(
                "unfinished-journal",
                None,
                None,
                format!("recovery required: {name}"),
            ));
        }
        // Reports are built here; the findings are appended after
        // every other finding, in the Python doctor's order (#1700).
        journal_report_names = name_strings.clone();
    }
    for row in crate::quarantine_write::quarantined_rows(&cfg) {
        let age = match row.get("age_seconds").and_then(Value::as_u64) {
            Some(seconds) => format!("{seconds}s"),
            None => "unknown".to_string(),
        };
        findings.push(note(
            "quarantined-journal",
            row.get("slot").and_then(Value::as_str),
            row.get("machine").and_then(Value::as_str),
            format!(
                "quarantined journal {} retained for inspection (age {age}); report-only in v1, hand restore is in the user guide",
                row.get("journal").and_then(Value::as_str).unwrap_or_default()
            ),
        ));
    }
    for name in partial_leftovers(&cfg.control)? {
        findings.push(note(
            "partial-atomic-update",
            None,
            None,
            format!("interrupted write left {name}; preserve it and run 'wrkslots recover'"),
        ));
    }
    if let Some(cap_value) = cap.as_i64() {
        let mine = records_all
            .iter()
            .filter(|record| {
                record.get("machine").and_then(Value::as_str) == Some(selected.as_str())
            })
            .count();
        if mine as i64 > cap_value {
            findings.push(note(
                "cap-breach",
                None,
                Some(&selected),
                format!(
                    "{mine} active slot(s) against max_active_slots={cap_value} (excess {})",
                    mine as i64 - cap_value
                ),
            ));
        }
    }
    findings.extend(harness_findings(&cfg, &records_all));
    // Eden discovery, then backing, in Python's order. Only the
    // selected machine is judged, even under `--all-machines`, and
    // the records keep shard order.
    let eden_records: Vec<&Value> = records_all
        .iter()
        .filter(|record| record.get("machine").and_then(Value::as_str) == Some(selected.as_str()))
        .collect();
    let probe_slice = config
        .get("eden_probe_slice")
        .and_then(Value::as_str)
        .map(str::to_string);
    let ordinary = |argv: &[String]| eden_runner(argv);
    let host = |argv: &[String]| eden_host_runner(probe_slice.as_deref(), argv);
    findings.extend(eden_discovery_findings(
        &cfg,
        &eden_records,
        &ordinary,
        &host,
    )?);
    findings.extend(eden_backing_findings(
        &cfg,
        wt_settings.as_ref(),
        &eden_records,
    )?);
    for detail in crate::validation_exclusion::doctor_details(&cfg) {
        let mut finding = note("validation-exclusion-root", None, Some(&selected), detail);
        finding["remedy"] = json!(
            "provision a root-owned 01777 directory on the same filesystem as the named path (for example 'sudo install -d -o root -g root -m 1777 <mountpoint>/.wrkslots-exclusion') and add it to validation_exclusion_roots in .wrkslots.yml; diagnosis alone authorizes no mutation"
        );
        findings.push(finding);
    }
    // Interrupted mutations last, as status reports them (#1700).
    for report in crate::journals_state::journal_reports(&cfg, &journal_report_names) {
        let kind = if report.get("state").and_then(Value::as_str) == Some("in-progress") {
            "journal-in-progress"
        } else {
            "interrupted-mutation"
        };
        let mut finding = note(
            kind,
            report.get("slot").and_then(Value::as_str),
            Some(selected.as_str()),
            format!(
                "{} ({})",
                crate::journals_state::format_journal_report(&report),
                report
                    .get("reason")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
            ),
        );
        finding["remedy"] = json!(format!(
            "run '{}' to resume the recorded operation; diagnosis alone authorizes no mutation",
            report
                .get("recover_command")
                .and_then(Value::as_str)
                .unwrap_or_default()
        ));
        findings.push(finding);
    }
    // Informational hook drift (#1436): a create journal whose
    // recorded hooks differ from the current configuration, naming
    // its slot. The journal's recorded hooks govern its recovery.
    if let Ok(entries) = std::fs::read_dir(&cfg.control) {
        let mut journal_paths: Vec<PathBuf> = entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with("CREATE.") && name.ends_with(".journal"))
            })
            .collect();
        journal_paths.sort();
        for path in journal_paths {
            let Ok(bytes) = std::fs::read(&path) else {
                continue;
            };
            let Ok(raw) = serde_json::from_slice::<Value>(&bytes) else {
                continue;
            };
            if raw.get("kind").and_then(Value::as_str) != Some("create") {
                continue;
            }
            let Some(slot) = raw.get("slot").and_then(Value::as_str) else {
                continue;
            };
            let slot_type = raw
                .get("slot_type")
                .and_then(Value::as_str)
                .unwrap_or("agent");
            if !matches!(slot_type, "agent" | "validate") {
                continue;
            }
            let journal_hooks: Vec<String> = raw
                .get("post_provision_hooks")
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|v| v.as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default();
            if journal_hooks == crate::config_validate::post_provision_hooks_for(&config, slot_type)
            {
                continue;
            }
            let mut finding = note(
                "create-journal-hook-drift",
                Some(slot),
                Some(selected.as_str()),
                format!(
                    "create journal for slot {slot} records post-provision hooks that differ from the current configuration; the journal's recorded hooks govern its classification, completion and abort"
                ),
            );
            finding["remedy"] = json!(
                "informational: recover resumes or aborts the create with the hooks its journal recorded"
            );
            findings.push(finding);
        }
    }
    if !all_machines {
        findings.retain(|item| {
            item.get("machine").is_none_or(|machine| {
                machine.is_null() || machine.as_str() == Some(selected.as_str())
            })
        });
    }
    let mut records: Vec<Value> = Vec::new();
    for mut record in records_all {
        if !machines
            .iter()
            .any(|machine| Some(machine.as_str()) == record.get("machine").and_then(Value::as_str))
        {
            continue;
        }
        if let Some(release) = release_for(&record) {
            if let Some(object) = record.as_object_mut() {
                object.insert("owner_release".to_string(), release);
            }
        }
        records.push(record);
    }
    let machine_note = match config.get("machine_source").and_then(Value::as_str) {
        Some(source) if source.starts_with("host name") => Some(format!(
            "{} ({source})",
            config
                .get("machine")
                .and_then(Value::as_str)
                .unwrap_or(&selected)
        )),
        _ => None,
    };
    // The worktrees-image scope line, only when a section is
    // configured, with the Python doctor's exact strings.
    let wt_scope = if let Some(reason) = config
        .get("worktrees_image_skipped")
        .and_then(Value::as_str)
    {
        Some(format!("skipped: {reason}"))
    } else if wt_settings.is_some() {
        Some(format!("applies: state={}", cfg.worktrees_image_state))
    } else {
        None
    };
    if !human {
        let mut counts_by_kind = serde_json::Map::new();
        for item in &findings {
            if let Some(kind) = item.get("kind").and_then(Value::as_str) {
                let entry = counts_by_kind
                    .entry(kind.to_string())
                    .or_insert_with(|| json!(0));
                if let Some(number) = entry.as_i64() {
                    *entry = json!(number + 1);
                }
            }
        }
        let event_counts: serde_json::Map<String, Value> = machines
            .iter()
            .map(|machine| {
                (
                    machine.clone(),
                    json!(events_by_machine.get(machine).map_or(0, Vec::len)),
                )
            })
            .collect();
        let mut envelope = json!({
            "schema": 2,
            "project_root": cfg.root.to_string_lossy(),
            "worktrees_dir": cfg.worktrees.to_string_lossy(),
            "control_dir": cfg.control.to_string_lossy(),
            "layout": cfg.layout,
            "machines": machines,
            "event_counts": event_counts,
            "active": records,
            "max_active_slots": cap,
            "findings": findings,
            "counts_by_kind": counts_by_kind,
            "nested_worktrees": nested,
            "timings": {"total": doctor_started.elapsed().as_secs_f64()},
            "subprocesses": Value::Null,
        });
        if let (Some(local), Some(object)) =
            (config.get("local_override"), envelope.as_object_mut())
        {
            object.insert("local_override".to_string(), local.clone());
        }
        if let (Some(scope), Some(object)) = (&wt_scope, envelope.as_object_mut()) {
            object.insert("worktrees_image".to_string(), json!(scope));
        }
        if let (Some(note), Some(object)) = (&machine_note, envelope.as_object_mut()) {
            object.insert("machine".to_string(), json!(note));
        }
        let ssh_rows = cfg.ssh_doctor_rows();
        if !ssh_rows.is_empty() {
            if let Some(object) = envelope.as_object_mut() {
                object.insert("remote_ssh_commands".to_string(), json!(ssh_rows));
            }
        }
        return Ok(format!(
            "{}\n",
            serde_json::to_string_pretty(&crate::batch_text::sort_keys(&envelope))
                .map_err(|error| format!("cannot encode doctor: {error}"))?
        ));
    }
    let cap_text = if cap.is_null() {
        "none".to_string()
    } else {
        cap.to_string()
    };
    let mut out = format!(
        "project={} worktrees={} control={} layout={} active={} cap={} findings={}\n",
        cfg.root.display(),
        cfg.worktrees.display(),
        cfg.control.display(),
        cfg.layout,
        records.len(),
        cap_text,
        findings.len(),
    );
    if let Some(line) = crate::config_validate::local_override_line(&config) {
        out.push_str(&format!("{line}\n"));
    }
    if let Some(scope) = &wt_scope {
        out.push_str(&format!("worktrees-image: {scope}\n"));
    }
    if let Some(note) = &machine_note {
        out.push_str(&format!("machine: {note}\n"));
    }
    for row in cfg.ssh_doctor_rows() {
        let text = |key: &str| row.get(key).and_then(Value::as_str).unwrap_or("-");
        out.push_str(&format!(
            "remote-ssh: remote={} identity_file={} identity_agent={} proxy_command={}\n",
            text("remote"),
            text("identity_file"),
            text("identity_agent"),
            text("proxy_command"),
        ));
    }
    let mut counts: std::collections::BTreeMap<String, usize> = std::collections::BTreeMap::new();
    for item in &findings {
        if let Some(kind) = item.get("kind").and_then(Value::as_str) {
            *counts.entry(kind.to_string()).or_default() += 1;
        }
    }
    for (kind, count) in &counts {
        out.push_str(&format!("  {count:4}  {kind}\n"));
    }
    for item in &findings {
        let text = |key: &str| item.get(key).and_then(Value::as_str).unwrap_or_default();
        let slot = text("slot");
        out.push_str(&format!(
            "{}: {}: {}\n",
            text("kind"),
            if slot.is_empty() { "-" } else { slot },
            text("detail"),
        ));
    }
    if !nested.is_empty() {
        out.push_str(&format!(
            "nested-worktrees: {} (rows of live-owned slots, not findings)\n",
            nested.len()
        ));
    }
    for row in &nested {
        out.push_str(&format!(
            "nested-worktree: {}: {}\n",
            row.get("slot").and_then(Value::as_str).unwrap_or_default(),
            crate::status_state::format_nested_row(row)
        ));
    }
    Ok(out)
}

/// Bound on each `git config` read doctor makes for identity drift (#1097).
const IDENTITY_DRIFT_GIT_SECONDS: u64 = 10;

/// What Git reports for one setting in a checkout, as a user sees it.
enum EffectiveSetting {
    Set { origin: String, value: String },
    Unset,
    Unreadable(String),
}

/// The value of `key` in the checkout at `path`, every scope applying; see
/// the Python edition's `_effective_git_setting`.
fn effective_git_setting(path: &Path, key: &str) -> EffectiveSetting {
    use std::io::Read;
    use std::process::{Command, Stdio};
    let mut command = Command::new("git");
    command
        .arg("-C")
        .arg(path)
        .args(["config", "--show-origin", "--get", key])
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (name, _value) in std::env::vars_os() {
        if name.to_string_lossy().starts_with("GIT_") {
            command.env_remove(name);
        }
    }
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            return EffectiveSetting::Unreadable(format!("cannot run git config: {error}"))
        }
    };
    let deadline =
        std::time::Instant::now() + std::time::Duration::from_secs(IDENTITY_DRIFT_GIT_SECONDS);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return EffectiveSetting::Unreadable(format!(
                    "git config did not answer within {IDENTITY_DRIFT_GIT_SECONDS} seconds"
                ));
            }
            Err(error) => {
                return EffectiveSetting::Unreadable(format!("cannot run git config: {error}"))
            }
        }
    };
    let mut stdout = String::new();
    let mut stderr = String::new();
    if let Some(mut pipe) = child.stdout.take() {
        let _ = pipe.read_to_string(&mut stdout);
    }
    if let Some(mut pipe) = child.stderr.take() {
        let _ = pipe.read_to_string(&mut stderr);
    }
    let code = status.code().unwrap_or(-1);
    if code == 1 && stdout.is_empty() {
        return EffectiveSetting::Unset;
    }
    if code != 0 {
        let first = stderr.trim().lines().next().map(str::to_owned);
        return EffectiveSetting::Unreadable(match first {
            Some(line) => format!("git config exited {code}: {line}"),
            None => format!("git config exited {code}"),
        });
    }
    let line = stdout.strip_suffix('\n').unwrap_or(&stdout);
    let (origin, value) = line.split_once('\t').unwrap_or((line, ""));
    EffectiveSetting::Set {
        origin: origin.to_string(),
        value: value.to_string(),
    }
}

/// Checkouts of this machine's slots whose effective Git identity differs
/// from `configuration.identity` (#1097); see the Python edition's
/// `_identity_drift_findings`.  Advisory only.
fn identity_drift_findings(
    root: Option<&Path>,
    cfg: &crate::active_state::Cfg,
    config: &Value,
    selected: &str,
) -> Result<Vec<Value>> {
    let Some(identity) = config.get("identity").filter(|value| !value.is_null()) else {
        return Ok(Vec::new());
    };
    let expected = |key: &str| {
        identity
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    };
    let settings = [
        ("user.name", expected("name")),
        ("user.email", expected("email")),
    ];
    let active = crate::hold_write::active_document(root, cfg, selected)?;
    let mut findings = Vec::new();
    for record in active
        .get("slots")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        for checkout in record
            .get("checkouts")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let Some(raw) = checkout.get("path").and_then(Value::as_str) else {
                continue;
            };
            // Absolute scratch/Eden spellings too (#2698), as
            // Python's `_stored_path`.
            let Ok(path) = crate::finish_write::stored_path(cfg, raw, "identity checkout path")
            else {
                continue;
            };
            if !path.is_dir() || path.is_symlink() {
                continue;
            }
            let mut drift = Vec::new();
            for (key, expected) in &settings {
                let wanted = crate::storage_state::py_repr(expected);
                match effective_git_setting(&path, key) {
                    EffectiveSetting::Unset => {
                        drift.push(format!("{key} is unset, configured {wanted}"))
                    }
                    EffectiveSetting::Unreadable(why) => {
                        drift.push(format!("{key} cannot be read ({why}), configured {wanted}"));
                    }
                    EffectiveSetting::Set { origin, value } if &value != expected => {
                        drift.push(format!(
                            "{key} is {} from {origin}, configured {wanted}",
                            crate::storage_state::py_repr(&value)
                        ))
                    }
                    EffectiveSetting::Set { .. } => {}
                }
            }
            if !drift.is_empty() {
                let name = checkout
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                findings.push(json!({
                    "kind": "identity-drift",
                    "scope": "row",
                    "slot": record.get("slot").cloned().unwrap_or(Value::Null),
                    "slot_type": record.get("slot_type").cloned().unwrap_or(Value::Null),
                    "machine": record.get("machine").cloned().unwrap_or(Value::Null),
                    "checkout": name,
                    "detail": format!("checkout {name}: {}", drift.join("; ")),
                    "remedy": "advisory: doctor never rewrites Git configuration; set user.name and user.email in this checkout's worktree configuration (git config --worktree), or keep an intended override",
                }));
            }
        }
    }
    Ok(findings)
}

#[cfg(test)]
mod eden_tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt as _;
    use std::process::Command;

    const DRIVER: &str = r####"import json, os, sys
from pathlib import Path
sys.path.insert(0, os.environ["WRKSLOTS_PY_ROOT"])
from wrkslots import cli, worktreesimage
worktreesimage.current_state = lambda *a: worktreesimage.MOUNTED
worktreesimage.quota_mode_at = lambda *a: "simple"
answers = {}
for case in json.loads(Path(sys.argv[1]).read_text()):
    root = Path(case["root"])
    settings = worktreesimage.WorktreesImageSettings(
        relative_path="worktrees.img", size_bytes=1024**3,
        eden_backing_repos=tuple(
            worktreesimage.EdenBacking(name, suffix)
            for name, suffix in case["entries"]))
    config = cli.Config(
        config_path=root / ".wrkslots.yml", root=root,
        worktrees=root / "worktrees", control=root / "worktrees",
        machine="node-a", default_remote="origin",
        default_landed_ref="refs/remotes/origin/main",
        heartbeat_ttl_seconds=60, liveness_command=root / "live.py",
        worktrees_image=settings, worktrees_image_state="mounted")
    answers[case["label"]] = {
        "findings": cli._eden_backing_doctor_findings(config, []),
        "eden_backing": worktreesimage.status_report(
            root, config.control, config.worktrees, settings)["eden_backing"]}
print(json.dumps(answers))
"####;

    fn fake_backing(path: &Path) {
        std::fs::create_dir_all(path.join(".hg/store")).unwrap();
        std::fs::write(path.join(".hg/requires"), "remotefilelog\nstore\n").unwrap();
        std::fs::write(path.join(".hg/store/requires"), "lazychangelog\n").unwrap();
    }

    fn leftover(root: &Path, name: &str) {
        let path = root.join(name);
        std::fs::create_dir_all(&path).unwrap();
        std::fs::write(path.join("keep"), "evidence").unwrap();
    }

    /// The mounted store in every shape the #1567 reviews drove,
    /// through Python's `_eden_backing_doctor_findings` and
    /// `status_report` as the oracle, whole. There's no environment
    /// mount seam and this doesn't add one, so a CLI differential
    /// can't see these shapes without mounting btrfs; the unmounted
    /// CLI cases cover the wiring instead.
    #[test]
    fn eden_backing_mounted_shapes_match_python() {
        type Case<'a> = (&'a str, Vec<(&'a str, &'a str)>, usize);
        let cases: Vec<Case> = vec![
            ("healthy", vec![("repo", "repo")], 0),
            ("missing-cache", vec![("repo", "repo")], 0),
            ("missing-mount", vec![("repo", "repo")], 1),
            ("missing-root", vec![("repo", "repo")], 1),
            ("missing-backing", vec![("repo", "repo")], 1),
            ("empty-destination", vec![("repo", "repo")], 1),
            ("shared-clone", vec![("repo", "repo")], 1),
            ("linked-root", vec![("repo", "repo")], 1),
            ("internal-link", vec![("repo", "repo")], 1),
            ("nested-internal", vec![("repo", "team/repo")], 1),
            ("nested-host", vec![("repo", "team/repo")], 1),
            ("file-backing", vec![("repo", "repo")], 1),
            ("broken-backing", vec![("repo", "repo")], 1),
            ("linked-cache", vec![("repo", "repo")], 1),
            ("file-cache", vec![("repo", "repo")], 1),
            ("readonly-backing", vec![("repo", "repo")], 1),
            ("readonly-cache", vec![("repo", "repo")], 1),
            ("readonly-mount-missing-cache", vec![("repo", "repo")], 1),
            ("staging", vec![("repo", "repo")], 3),
            (
                "several-entries",
                vec![
                    ("repo-z", "repo-z"),
                    ("repo-a", "repo-a"),
                    ("repo-m", "repo-m"),
                ],
                4,
            ),
        ];
        let base =
            std::env::temp_dir().join(format!("wrkslots-eden-doctor-1567-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let base = base.canonicalize().unwrap();
        let mut manifest = Vec::new();
        let mut mine = serde_json::Map::new();
        let mut readonly: Vec<PathBuf> = Vec::new();
        for (label, entries, want) in &cases {
            let root = base.join(label).join("project");
            let worktrees = root.join("worktrees");
            let mount = worktrees.join(".slots-image");
            let backing_root = mount.join(".eden-backing");
            let cache = mount.join(".hgcache");
            let repo = backing_root.join(entries[0].1);
            std::fs::create_dir_all(&worktrees).unwrap();
            if *label != "missing-mount" {
                std::fs::create_dir_all(&mount).unwrap();
            }
            match *label {
                "missing-mount" | "missing-root" => {}
                "missing-backing" => {
                    std::fs::create_dir_all(&backing_root).unwrap();
                    std::fs::create_dir_all(&cache).unwrap();
                }
                "empty-destination" => {
                    std::fs::create_dir_all(&repo).unwrap();
                    std::fs::create_dir_all(&cache).unwrap();
                }
                "linked-root" => {
                    let host = base.join(label).join("hostroot");
                    fake_backing(&host.join("repo"));
                    leftover(&host, ".seeding-repo-aaaa1111");
                    std::fs::create_dir_all(&cache).unwrap();
                    std::os::unix::fs::symlink(&host, &backing_root).unwrap();
                }
                "internal-link" => {
                    fake_backing(&backing_root.join("other"));
                    std::os::unix::fs::symlink(backing_root.join("other"), &repo).unwrap();
                    std::fs::create_dir_all(&cache).unwrap();
                }
                "nested-internal" | "nested-host" => {
                    let target = if *label == "nested-internal" {
                        backing_root.join("other")
                    } else {
                        base.join(label).join("host")
                    };
                    fake_backing(&target.join("repo"));
                    std::fs::create_dir_all(&backing_root).unwrap();
                    std::os::unix::fs::symlink(&target, backing_root.join("team")).unwrap();
                    std::fs::create_dir_all(&cache).unwrap();
                }
                "file-backing" => {
                    std::fs::create_dir_all(&backing_root).unwrap();
                    std::fs::write(&repo, "x").unwrap();
                    std::fs::create_dir_all(&cache).unwrap();
                }
                "broken-backing" => {
                    std::fs::create_dir_all(&backing_root).unwrap();
                    std::os::unix::fs::symlink(base.join(label).join("gone"), &repo).unwrap();
                    std::fs::create_dir_all(&cache).unwrap();
                }
                "several-entries" => {
                    std::fs::create_dir_all(backing_root.join("repo-z")).unwrap();
                    fake_backing(&backing_root.join("repo-m"));
                    std::fs::create_dir_all(&cache).unwrap();
                    leftover(&backing_root, ".seeding-repo-z-bbbb2222");
                    leftover(&backing_root, ".seeding-repo-a-aaaa1111");
                }
                _ => {
                    fake_backing(&repo);
                    if *label != "missing-cache" && *label != "readonly-mount-missing-cache" {
                        std::fs::create_dir_all(&cache).unwrap();
                    }
                }
            }
            match *label {
                "shared-clone" => {
                    std::fs::write(repo.join(".hg/sharedpath"), "/elsewhere\n").unwrap()
                }
                "linked-cache" => {
                    std::fs::remove_dir(&cache).unwrap();
                    let host = base.join(label).join("host");
                    std::fs::create_dir_all(&host).unwrap();
                    std::os::unix::fs::symlink(&host, &cache).unwrap();
                }
                "file-cache" => {
                    std::fs::remove_dir(&cache).unwrap();
                    std::fs::write(&cache, "x").unwrap();
                }
                "readonly-backing" => {
                    std::fs::set_permissions(&repo, std::fs::Permissions::from_mode(0o555))
                        .unwrap();
                    readonly.push(repo.clone());
                }
                "readonly-cache" => {
                    std::fs::set_permissions(&cache, std::fs::Permissions::from_mode(0o555))
                        .unwrap();
                    readonly.push(cache.clone());
                }
                "readonly-mount-missing-cache" => {
                    std::fs::set_permissions(&mount, std::fs::Permissions::from_mode(0o555))
                        .unwrap();
                    readonly.push(mount.clone());
                }
                "staging" => {
                    leftover(&backing_root, ".seeding-repo-aaaa1111");
                    leftover(&backing_root, ".seeding-repo-2-aaaa1111");
                    for decoy in [
                        ".seeding-repo-zzzz",
                        ".seeding-repo-zzzz1111",
                        ".seeding-repo-AAAA1111",
                    ] {
                        std::fs::create_dir(backing_root.join(decoy)).unwrap();
                    }
                    let host = base.join(label).join("hoststaging");
                    std::fs::create_dir_all(&host).unwrap();
                    std::os::unix::fs::symlink(&host, backing_root.join(".seeding-repo-bbbb2222"))
                        .unwrap();
                    std::fs::write(backing_root.join(".seeding-repo-cccc3333"), "x").unwrap();
                }
                _ => {}
            }
            if label.starts_with("readonly") {
                let held = readonly.last().expect("read-only path");
                if rustix::fs::access(held, rustix::fs::Access::WRITE_OK).is_ok() {
                    // Root writes through 0o555, so this shape isn't
                    // read-only for the process judging it.
                    continue;
                }
            }
            let settings = crate::worktrees_image::WorktreesImageSettings {
                relative_path: "worktrees.img".to_string(),
                size_bytes: 1_073_741_824,
                filesystem: "btrfs".to_string(),
                mount: "kernel".to_string(),
                slot_quota_bytes: None,
                machines: None,
                mount_at: "binds".to_string(),
                quota_mode: "simple".to_string(),
                eden_backing_repos: Some(
                    entries
                        .iter()
                        .map(|(name, suffix)| (name.to_string(), suffix.to_string()))
                        .collect(),
                ),
            };
            let mut cfg = crate::active_state::test_cfg(root.clone());
            cfg.eden_backing_root = Some(backing_root.clone());
            cfg.eden_backing_paths = entries
                .iter()
                .map(|(_name, suffix)| backing_root.join(suffix))
                .collect();
            cfg.worktrees_image_state = "mounted".to_string();
            let findings = eden_backing_findings(&cfg, Some(&settings), &[]).expect("findings");
            assert_eq!(findings.len(), *want, "{label}: {findings:?}");
            assert_eq!(
                std::fs::symlink_metadata(&cache).is_ok(),
                !matches!(
                    *label,
                    "missing-cache"
                        | "missing-mount"
                        | "missing-root"
                        | "readonly-mount-missing-cache"
                ),
                "{label}: doctor created or removed the cache"
            );
            let mounted = [crate::image_mounts::MountEntry {
                mount_point: mount.clone(),
                fstype: "btrfs".to_string(),
                source: "/dev/loop0".to_string(),
                device: "0:7".to_string(),
                root: "/".to_string(),
                propagation: String::new(),
                options: String::new(),
            }];
            let ctx = crate::worktrees_image::WtCtx {
                root: &root,
                control: &worktrees,
                worktrees: &worktrees,
                entries: &mounted,
                skipped: None,
            };
            let report =
                crate::worktrees_image::status_report_with_quota(&ctx, &settings, Some("simple"));
            mine.insert(
                label.to_string(),
                json!({"findings": findings, "eden_backing": report["eden_backing"]}),
            );
            manifest.push(json!({
                "label": label,
                "root": root.to_string_lossy(),
                "entries": entries,
            }));
        }
        let manifest_path = base.join("manifest.json");
        std::fs::write(&manifest_path, Value::Array(manifest).to_string()).unwrap();
        let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(|path| path.parent())
            .expect("repo root")
            .to_path_buf();
        let output = Command::new("python3")
            .arg("-c")
            .arg(DRIVER)
            .arg(&manifest_path)
            .env("WRKSLOTS_PY_ROOT", repo_root.join("py"))
            .output()
            .expect("python oracle runs");
        for path in &readonly {
            let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755));
        }
        assert!(
            output.status.success(),
            "python oracle: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let python: Value = serde_json::from_slice(&output.stdout).expect("python answers");
        for (label, answer) in &mine {
            assert_eq!(python.get(label), Some(answer), "{label}");
        }
        assert_eq!(python.as_object().map(|map| map.len()), Some(mine.len()));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn eden_staging_unreadable_root_propagates() {
        let base = std::env::temp_dir().join(format!(
            "wrkslots-eden-doctor-unreadable-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let base = base.canonicalize().unwrap();
        std::fs::set_permissions(&base, std::fs::Permissions::from_mode(0o0)).unwrap();
        if std::fs::read_dir(&base).is_err() {
            assert!(eden_staging_leftovers(&base, "repo").is_err());
        }
        std::fs::set_permissions(&base, std::fs::Permissions::from_mode(0o755)).unwrap();
        // A root that isn't a real directory holds nothing, quietly.
        assert_eq!(
            eden_staging_leftovers(&base.join("gone"), "repo").unwrap(),
            Vec::<String>::new()
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn eden_runners_mirror_python() {
        assert_eq!(
            eden_host_argv(
                Some("app.slice"),
                &["sl".into(), "-R".into(), "/m".into(), "root".into()]
            ),
            [
                "systemd-run",
                "--user",
                "--wait",
                "--pipe",
                "--collect",
                "-p",
                "PrivateMounts=no",
                "-p",
                "Slice=app.slice",
                "--",
                "sl",
                "-R",
                "/m",
                "root"
            ]
        );
        assert_eq!(
            eden_host_argv(None, &["sl".into()]),
            [
                "systemd-run",
                "--user",
                "--wait",
                "--pipe",
                "--collect",
                "-p",
                "PrivateMounts=no",
                "--",
                "sl"
            ]
        );
        // A signalled child is its negative signal, and a missing
        // program propagates instead of reading as a finding.
        let (rc, _out, _err) =
            eden_runner(&["sh".into(), "-c".into(), "kill -TERM $$".into()]).unwrap();
        assert_eq!(rc, -15);
        assert!(eden_runner(&["wrkslots-no-such-sl-1567".into()]).is_err());
        // The ordinary runner drops the reader-lock token and keeps
        // the rest of the environment; the manager runner's shape
        // (no removal, stdin closed) keeps both, and `cat` meeting
        // EOF at once is the closed stdin. The re-entry claim is
        // taken first, so setting the token here can't poison it for
        // a test running beside this one.
        crate::ensure_states::take_reader_reentry_claim();
        std::env::set_var("WRKSLOTS_HELD_READER_LOCK", "held-1567");
        std::env::set_var("WRKSLOTS_EDEN_PROBE_TEST_1567", "kept");
        let show = "printf %s \"$WRKSLOTS_HELD_READER_LOCK/$WRKSLOTS_EDEN_PROBE_TEST_1567\"";
        let ordinary = eden_runner(&["sh".into(), "-c".into(), show.into()]);
        let host = run_eden_command(
            &["sh".into(), "-c".into(), format!("cat; {show}")],
            false,
            true,
        );
        std::env::remove_var("WRKSLOTS_HELD_READER_LOCK");
        std::env::remove_var("WRKSLOTS_EDEN_PROBE_TEST_1567");
        assert_eq!(ordinary.unwrap().1, "/kept");
        assert_eq!(host.unwrap().1, "held-1567/kept");
        // First failure wins in the in-image proof, and Git never runs.
        let calls = std::cell::RefCell::new(Vec::new());
        let runner = |argv: &[String]| {
            calls.borrow_mut().push(argv.to_vec());
            Ok((1, String::new(), String::new()))
        };
        let (proven, detail) = eden_discovery_proof("/mount", &runner).unwrap();
        assert!(!proven);
        assert_eq!(
            detail,
            "sl -R root does not answer at /mount: sl root failed"
        );
        assert_eq!(calls.borrow().len(), 1);
    }

    #[test]
    fn eden_slot_storage_covers_validate_bases_and_the_direct_exemption() {
        let root = PathBuf::from("/tmp/wrkslots-eden-doctor-storage");
        let mut cfg = crate::active_state::test_cfg(root.clone());
        cfg.worktrees = root.join("worktrees/slots");
        cfg.control = root.join("worktrees");
        let record = |slot: &str, repository: PathBuf| {
            json!({"slot": slot, "machine": "node-a", "checkouts": [
                {"name": "main", "vcs": "eden",
                 "path": format!("worktrees/slots/{slot}/checkout"),
                 "repository": repository.to_string_lossy()}]})
        };
        let records = [
            record("val", root.join("worktrees/validate/val/backing")),
            record("sibling", root.join("worktrees/slots-2/backing")),
            record("direct", cfg.worktrees.join(".eden-backing/repo")),
        ];
        let refs: Vec<&Value> = records.iter().collect();
        // No section: the validate base counts, a prefix sibling
        // doesn't, and nothing exempts the direct spelling.
        let findings = eden_backing_findings(&cfg, None, &refs).unwrap();
        assert_eq!(
            findings
                .iter()
                .map(|item| item["slot"].as_str().unwrap_or_default())
                .collect::<Vec<_>>(),
            ["val", "direct"]
        );
        // A direct section with no configured backing still exempts
        // its own root, as Python has it.
        let settings = crate::worktrees_image::WorktreesImageSettings {
            relative_path: "worktrees.img".to_string(),
            size_bytes: 1_073_741_824,
            filesystem: "btrfs".to_string(),
            mount: "kernel".to_string(),
            slot_quota_bytes: None,
            machines: None,
            mount_at: "worktrees_dir".to_string(),
            quota_mode: "simple".to_string(),
            eden_backing_repos: None,
        };
        let findings = eden_backing_findings(&cfg, Some(&settings), &refs).unwrap();
        assert_eq!(findings.len(), 1, "{findings:?}");
        assert_eq!(findings[0]["slot"], "val");
        // A stored path the loader would refuse propagates, rather
        // than reading as a mount that isn't there.
        let bad = [json!({"slot": "bad", "machine": "node-a", "checkouts": [
            {"name": "main", "vcs": "eden", "path": "../escape",
             "repository": "/backing"}]})];
        let runner = |_argv: &[String]| Ok((0, String::new(), String::new()));
        assert!(
            eden_discovery_findings(&cfg, &bad.iter().collect::<Vec<_>>(), &runner, &runner)
                .is_err()
        );
    }
}
