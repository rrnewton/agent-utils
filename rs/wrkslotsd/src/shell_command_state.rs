//! Python `shell-command` parity: print the exec-only line that enters
//! a slot's box (or a coordinator box).
//!
//! Mirrors `_cmd_shell_command`: validate the box name or find the
//! active record, take the slot type from that record when the caller
//! didn't name one, require the systemd user D-Bus (the boxed shell must
//! keep the pane's process ID), then print one quoted line, or the
//! `{command, argv, slot_path, slot_type, isolation, cwd}` JSON envelope with
//! `--format json` (a coordinator box carries no `slot_type` or `cwd`).
//! The words are built once and the line is rendered
//! from them, so `argv` — the same command without the shell's leading
//! `exec`, ending in the COMMAND a caller can append words after —
//! can't drift from the line a pane types (#3328). The printed line
//! still names the Python `run`/`box` entry
//! (`python3 -I py/wrkslots/__main__.py`), exactly as the Python
//! edition prints it: `run` and `box` are not ported yet, so the
//! boxed step stays Python in both editions until they are. The
//! Python interpreter is `python3` resolved on PATH (the differential
//! drives the Python edition as `python3 -m wrkslots`, whose
//! `sys.executable` is that same resolved interpreter), and the
//! `__main__.py` path is located above this executable, in the
//! checkout the binary was built from.

use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{json, Value};

use crate::active_state::{load_cfg, parse_state_ordered};
use crate::global_state::{event_log_status, EventLogStatus};

type Result<T> = std::result::Result<T, String>;

const ISOLATIONS: [&str; 3] = ["userns", "cgroup", "root"];
const COORDINATOR_SCOPES: [&str; 2] = ["worktrees", "project"];

fn name_valid(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_alphanumeric())
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn validate_name(value: &str, label: &str) -> Result<()> {
    if name_valid(value) {
        Ok(())
    } else {
        Err(format!(
            "invalid {label} '{value}'; use 1-64 letters, digits, '.', '_', or '-'"
        ))
    }
}

fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path)
        .map(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

/// `shutil.which`: search PATH (a name containing a slash is used as-is
/// and must itself be executable).
fn which(program: &str) -> Option<PathBuf> {
    if program.contains('/') {
        let path = PathBuf::from(program);
        return is_executable(&path).then_some(path);
    }
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(program);
        if is_executable(&candidate) {
            return Some(candidate);
        }
    }
    None
}

/// `os.path.realpath` for the paths this command prints: resolve every
/// symlink when the path exists; otherwise the lexical absolute form.
fn realpath(path: &Path) -> String {
    if let Ok(resolved) = std::fs::canonicalize(path) {
        return resolved.to_string_lossy().into_owned();
    }
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("/"))
            .join(path)
    };
    crate::storage_state::py_normpath(&absolute.to_string_lossy())
}

/// Whether a process can join a transient scope without forking (the
/// D-Bus path), as `sandbox.scope_in_place_available` probes it.
fn scope_in_place_available() -> bool {
    let Some(busctl) = which("busctl") else {
        return false;
    };
    Command::new(busctl)
        .args(["--user", "status", "org.freedesktop.systemd1"])
        .output()
        .map(|output| output.status.success())
        .unwrap_or(false)
}

/// The interpreter the printed line names: `os.path.realpath(
/// sys.executable)` of a `python3` process. Resolving the PATH entry
/// is not enough on hosts where `python3` is a launcher shim that
/// execs a versioned binary (the Python edition names the versioned
/// binary, a wrapper that forked would change the pane's PID), so ask
/// the interpreter itself, once.
fn python_interpreter() -> Result<String> {
    let Some(python) = which("python3") else {
        return Err(
            "shell-command needs python3 on PATH to name the boxed run interpreter".to_owned(),
        );
    };
    let output = Command::new(&python)
        .args([
            "-c",
            "import os, sys; print(os.path.realpath(sys.executable))",
        ])
        .output()
        .map_err(|error| format!("cannot run python3 to name its interpreter: {error}"))?;
    if !output.status.success() {
        return Err("cannot run python3 to name its interpreter".to_owned());
    }
    let resolved = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    if resolved.is_empty() {
        return Err("python3 named no interpreter".to_owned());
    }
    Ok(resolved)
}

fn python_main() -> Result<String> {
    let exe =
        std::env::current_exe().map_err(|error| format!("cannot locate executable: {error}"))?;
    for ancestor in exe.ancestors() {
        let candidate = ancestor.join("py/wrkslots/__main__.py");
        if candidate.is_file() {
            return Ok(realpath(&candidate));
        }
    }
    Err(format!(
        "cannot locate py/wrkslots/__main__.py above {}",
        exe.display()
    ))
}

fn active_slots(
    root: Option<&Path>,
    cfg: &crate::active_state::Cfg,
    selected: &str,
) -> Result<Vec<Value>> {
    let events_dir = cfg.control.join(format!("EVENTS.{selected}"));
    let document = if matches!(event_log_status(&events_dir), EventLogStatus::Derived) {
        crate::hold_write::active_document(root, cfg, selected)?
    } else {
        parse_state_ordered(root, Some(selected))?.0
    };
    Ok(document
        .get("slots")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default())
}

/// Where the pane lands (#2698): the record's own directory, its
/// type and recorded root, never the requested type under the
/// current configuration.
fn record_slot_path(cfg: &crate::active_state::Cfg, record: &Value) -> Result<PathBuf> {
    crate::active_state::record_value_slot_directory(
        cfg,
        record
            .get("slot")
            .and_then(Value::as_str)
            .unwrap_or_default(),
        record
            .get("slot_type")
            .and_then(Value::as_str)
            .unwrap_or("agent"),
        record,
    )
}

/// An Eden backing repository on its own terms, mirroring Python
/// `_eden_backing_repository`: it lives outside the project by design,
/// so what safety needs is a canonical absolute path with a name.
fn eden_backing_repository(raw: &str) -> Result<PathBuf> {
    let candidate = PathBuf::from(raw);
    if !candidate.is_absolute()
        || crate::storage_state::py_normpath(raw) != raw
        || candidate.file_name().is_none()
    {
        return Err(format!(
            "Eden backing repository must be a canonical absolute path: {}",
            crate::storage_state::py_repr(raw)
        ));
    }
    Ok(candidate)
}

/// Every other slot's `.eden-state` directory under the slot roots,
/// mirroring Python `_other_eden_state_dirs`.
fn other_eden_state_dirs(cfg: &crate::active_state::Cfg, own_slot_path: &Path) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = Vec::new();
    let roots =
        std::iter::once(cfg.worktrees.clone()).chain(crate::active_state::validate_bases(cfg));
    for root in roots {
        let Ok(entries) = std::fs::read_dir(&root) else {
            continue;
        };
        let mut siblings: Vec<PathBuf> = entries
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .collect();
        siblings.sort();
        for sibling in siblings {
            let state = sibling.join(".eden-state");
            if sibling != own_slot_path && state.is_dir() && !found.contains(&state) {
                found.push(state);
            }
        }
    }
    found
}

/// Where a slot pane lands: (slot path, Eden checkout, cwd) (#3195),
/// mirroring Python `_shell_launch`. Root stays printable, because
/// the Rust agentctl may coerce a write-sandbox root launch to userns
/// after this call -- Python doesn't implement that key and refuses it
/// -- and each edition refuses the rest itself. The mount goes through
/// `stored_path`, which looks at the filesystem and refuses a
/// symlinked component, exactly as Python's `_stored_path` does; the
/// reference form printed a line the pane's `run` then refused. An
/// alias goes through `sandbox_state::preflight_eden_launch`, the
/// one store-and-alias check judged against the masks the
/// printed run will apply, never a second copy of the rules here.
fn shell_launch(
    cfg: &crate::active_state::Cfg,
    record: &Value,
    settings: &crate::sandbox_state::SandboxSettings,
    home: &Path,
    mountinfo: Option<&str>,
    alias: Option<&str>,
) -> Result<(PathBuf, Option<PathBuf>, PathBuf)> {
    let slot_path = record_slot_path(cfg, record)?;
    let checkouts = record
        .get("checkouts")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let eden: Vec<&Value> = checkouts
        .iter()
        .filter(|c| c.get("vcs").and_then(Value::as_str) == Some("eden"))
        .collect();
    if !eden.is_empty() && checkouts.len() != 1 {
        return Err(format!(
            "an Eden slot with one checkout is what a launch supports; this slot holds {} checkouts, so no one of them is the landing directory",
            checkouts.len()
        ));
    }
    let checkout = match eden.first() {
        Some(held) => Some(crate::finish_write::stored_path(
            cfg,
            held.get("path").and_then(Value::as_str).unwrap_or_default(),
            "checkout path",
        )?),
        None => None,
    };
    // Parsed in every isolation: a cgroup launch binds nothing, but
    // the printed run still reads this repository, so a relative one
    // refuses here rather than inside the pane.
    let backing = match eden.first() {
        Some(held) => Some(eden_backing_repository(
            held.get("repository")
                .and_then(Value::as_str)
                .unwrap_or_default(),
        )?),
        None => None,
    };
    // One helper call, and it only validates: printing a command
    // doesn't create the cache the printed run will repair. The view
    // carries exactly what `spec_masks` reads, derived the way
    // Python's `slot_view` derives it; the whole view stays the
    // printed run's job (build cache, Git directories, image state),
    // since none of it reaches a mask.
    let (eden_backing_writable, eden_cache, eden_problem) =
        crate::active_state::writable_eden(cfg, backing.as_deref(), false);
    let slot = record
        .get("slot")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let slot_type = record
        .get("slot_type")
        .and_then(Value::as_str)
        .unwrap_or("agent")
        .to_owned();
    let view = crate::sandbox_state::SlotView {
        state_directory: cfg.control.join("slot-state").join(&slot_type).join(&slot),
        slot,
        slot_type,
        slot_path: slot_path.clone(),
        git_directories: Vec::new(),
        control_directory: cfg.control.clone(),
        representation: "shell-command".to_owned(),
        project_root: None,
        coordinator: false,
        writable: Vec::new(),
        propagate: Vec::new(),
        build_cache_root: None,
        kache: false,
        kache_wrapper: "kache".to_owned(),
        kache_store: None,
        eden_checkout: checkout.clone(),
        eden_backing: backing,
        eden_backing_writable,
        eden_cache,
        eden_problem,
        eden_hidden: if eden.is_empty() || alias.is_none() {
            Vec::new()
        } else {
            other_eden_state_dirs(cfg, &slot_path)
        },
        checkout_alias: alias.map(PathBuf::from),
    };
    let bound = crate::sandbox_state::preflight_eden_launch(
        &view, settings, home, mountinfo, "inherit", true,
    )?;
    let cwd = match bound {
        Some((_, target)) => target,
        None => checkout.clone().unwrap_or_else(|| slot_path.clone()),
    };
    Ok((slot_path, checkout, cwd))
}

/// `Path(os.environ.get("HOME", str(Path.home())))` as Python's run
/// reads it: a set $HOME stands even when it's empty (`.`) or
/// relative, for the home check to refuse by name.
fn launch_home() -> PathBuf {
    match std::env::var_os("HOME") {
        Some(home) if home.is_empty() => PathBuf::from("."),
        Some(home) => PathBuf::from(home),
        None => crate::config_validate::user_home().unwrap_or_default(),
    }
}

/// The Python `shell-command` output: one exec line, or its JSON form.
///
/// `command` is the boxed program after the literal `--`; empty means
/// the interactive shell. Validation order mirrors Python: box name or
/// active-record refusal first, then the D-Bus refusal.
#[allow(clippy::too_many_arguments)]
pub(crate) fn shell_command_cli(
    root: Option<&Path>,
    machine_override: Option<&str>,
    slot: Option<&str>,
    slot_type: Option<&str>,
    box_mode: bool,
    name: &str,
    writable: Option<&str>,
    cwd: Option<&Path>,
    isolation: Option<&str>,
    shell: Option<&str>,
    checkout_alias: Option<&str>,
    require_in_place: bool,
    read_write: &[String],
    format_json: bool,
    command: &[String],
    after_separator: &[String],
) -> Result<String> {
    if !ISOLATIONS.contains(&isolation.unwrap_or("userns")) && isolation.is_some() {
        return Err(format!(
            "isolation must be one of {}",
            ISOLATIONS.join(", ")
        ));
    }
    if let Some(scope) = writable {
        if !COORDINATOR_SCOPES.contains(&scope) {
            return Err(format!(
                "writable scope must be one of {}",
                COORDINATOR_SCOPES.join(", ")
            ));
        }
    }
    if box_mode && checkout_alias.is_some() {
        return Err("shell-command --checkout-alias applies to a slot's box, not --box".to_owned());
    }
    if box_mode && slot_type.is_some() {
        return Err("shell-command --slot-type applies to a slot's box, not --box".to_owned());
    }
    if box_mode && require_in_place {
        return Err(
            "shell-command --require-in-place applies to a slot's box, not --box".to_owned(),
        );
    }
    let (cfg, selected) = load_cfg(root, machine_override)?;
    let mut effective_command: Vec<String> = command.to_vec();
    let mut active_record: Option<Value> = None;
    let mut held_slot_type: Option<String> = None;
    let box_cwd: Option<PathBuf> = if box_mode {
        if let Some(slot) = slot {
            // With --box there is no SLOT: the parser hands the first
            // word after `--` to it, as Python's argparse does. A word
            // before `--` is a mistaken SLOT, not a boxed program.
            if after_separator.first().map(String::as_str) != Some(slot) {
                return Err(format!(
                    "shell-command --box takes no SLOT ('{slot}'); put a program to run boxed after a literal --"
                ));
            }
            effective_command = std::iter::once(slot.to_owned())
                .chain(effective_command)
                .collect();
        }
        validate_name(name, "box name")?;
        let cwd = match cwd {
            Some(given) if given.is_absolute() => given.to_path_buf(),
            Some(given) => std::env::current_dir()
                .map_err(|error| format!("cannot resolve box cwd: {error}"))?
                .join(given),
            None => cfg.root.clone(),
        };
        Some(cwd)
    } else {
        let Some(slot) = slot else {
            return Err("shell-command needs a SLOT, or --box for a coordinator box".to_owned());
        };
        let slots = active_slots(root, &cfg, &selected)?;
        // The Python loader resolves every record's source repository
        // while loading (its absence refuses before the slot lookup).
        // An Eden backing isn't one of them: it lives outside the
        // project by design (#1204), so judging it by the Git sibling
        // rule refused every slot's launch once one slot was Eden
        // (#3195). The event fold splices records the snapshot loader
        // never rechecked, so this walk needs its own dispatch.
        for record in &slots {
            if let Some(checkouts) = record.get("checkouts").and_then(Value::as_array) {
                for checkout in checkouts {
                    if checkout.get("vcs").and_then(Value::as_str) == Some("eden") {
                        continue;
                    }
                    if let Some(repository) = checkout.get("repository").and_then(Value::as_str) {
                        crate::finish_write::stored_repository_path(&cfg, repository)?;
                    }
                }
            }
        }
        active_record = slots
            .iter()
            .find(|record| record.get("slot").and_then(Value::as_str) == Some(slot))
            .cloned();
        if active_record.is_none() {
            return Err(format!("slot '{slot}' is not active on machine {selected}"));
        }
        // The record supplies the type a launcher didn't name
        // (#3132): active slot names are unique across types, so
        // there's nothing to guess, while defaulting to `agent`
        // refused every validate slot asked about without the
        // option. An explicit type still has to match. The reply
        // and the printed run line carry the held type, so what a
        // launcher may bind is its judgement to make from evidence.
        let held = active_record
            .as_ref()
            .and_then(|record| record.get("slot_type"))
            .and_then(Value::as_str)
            .unwrap_or("agent");
        if let Some(requested) = slot_type {
            if held != requested {
                return Err(format!("slot '{slot}' is a {held} slot, not {requested}"));
            }
        }
        held_slot_type = Some(held.to_owned());
        None
    };
    let config = crate::config_validate::load_config(root, machine_override)?;
    let isolation_out = isolation
        .map(str::to_owned)
        .or_else(|| {
            config
                .get("sandbox")
                .and_then(|sandbox| sandbox.get("isolation"))
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .unwrap_or_else(|| "userns".to_owned());
    let launch = match &active_record {
        Some(record) => {
            // The configured settings with this call's isolation, so
            // an alias is judged against the masks the printed run
            // will apply (a configured home_hidden entry included).
            let mut settings = crate::sandbox_state::settings_from_obj(
                config.get("sandbox").unwrap_or(&json!({})),
            )?;
            settings.isolation.clone_from(&isolation_out);
            let mountinfo = std::fs::read_to_string("/proc/self/mountinfo").ok();
            Some(shell_launch(
                &cfg,
                record,
                &settings,
                &launch_home(),
                mountinfo.as_deref(),
                checkout_alias,
            )?)
        }
        None => None,
    };
    if !scope_in_place_available() {
        return Err(
            "shell-command needs the systemd user manager's D-Bus API (busctl --user) so the boxed shell keeps the pane's process ID; it is unavailable here"
                .to_owned(),
        );
    }
    let shell_name = shell
        .map(str::to_owned)
        .or_else(|| {
            std::env::var("SHELL")
                .ok()
                .filter(|value| !value.is_empty())
        })
        .unwrap_or_else(|| "/bin/bash".to_owned());
    let python = python_interpreter()?;
    // No leading "exec": that's the shell's builtin, not a program,
    // and spawning argv directly is what the field is for.
    let mut argv: Vec<String> = vec![
        python,
        "-I".to_owned(),
        python_main()?,
        "--project-root".to_owned(),
        cfg.root.to_string_lossy().into_owned(),
    ];
    if box_mode {
        argv.push("box".to_owned());
        argv.push("--name".to_owned());
        argv.push(name.to_owned());
        argv.push("--cwd".to_owned());
        argv.push(
            box_cwd
                .as_deref()
                .unwrap_or(&cfg.root)
                .to_string_lossy()
                .into_owned(),
        );
        if let Some(scope) = writable {
            argv.push("--writable".to_owned());
            argv.push(scope.to_owned());
        }
    } else {
        argv.push("run".to_owned());
        argv.push(slot.unwrap_or_default().to_owned());
        argv.push("--slot-type".to_owned());
        argv.push(held_slot_type.clone().expect("a slot record"));
        if let Some((_, _, cwd)) = &launch {
            argv.push("--cwd".to_owned());
            argv.push(cwd.to_string_lossy().into_owned());
        }
        if let Some(alias) = checkout_alias {
            argv.push("--checkout-alias".to_owned());
            argv.push(alias.to_owned());
        }
    }
    if let Some(value) = isolation {
        argv.push("--isolation".to_owned());
        argv.push(value.to_owned());
    }
    // Passed through only when asked, so a caller that asks for
    // nothing new gets the line it always got, byte for byte.
    if require_in_place {
        argv.push("--require-in-place".to_owned());
    }
    for path in read_write {
        argv.push("--read-write".to_owned());
        argv.push(path.clone());
    }
    // The command stays last, behind the one separator, so a caller
    // spawning argv can append its own launch arguments after it.
    if effective_command.is_empty() {
        let resolved = which(&shell_name)
            .map(|path| realpath(&path))
            .unwrap_or_else(|| realpath(Path::new(&shell_name)));
        argv.push("--".to_owned());
        argv.push(resolved);
        argv.push("-i".to_owned());
    } else {
        argv.push("--".to_owned());
        argv.append(&mut effective_command);
    }
    let line = crate::unpushed_state::shell_join(&argv);
    let line = format!("exec {line}");
    if !format_json {
        return Ok(format!("{line}\n"));
    }
    let payload = if box_mode {
        json!({
            "command": line,
            "argv": argv,
            "slot_path": box_cwd.as_deref().unwrap_or(&cfg.root).to_string_lossy(),
            "isolation": isolation_out,
            "box": name,
        })
    } else {
        let (slot_path, checkout, cwd) = launch.expect("a slot launch");
        let mut payload = json!({
            "command": line,
            "argv": argv,
            "slot_path": slot_path.to_string_lossy(),
            "slot_type": held_slot_type.expect("a slot record"),
            "isolation": isolation_out,
            "cwd": cwd.to_string_lossy(),
        });
        if let Some(checkout) = checkout {
            payload["checkout"] = json!({"kind": "eden", "path": checkout.to_string_lossy()});
            payload["checkout_alias"] = json!(checkout_alias);
        }
        payload
    };
    Ok(format!(
        "{}\n",
        serde_json::to_string(&payload).unwrap_or_default()
    ))
}

#[cfg(test)]
mod validate_root_tests {
    use super::*;

    #[test]
    fn json_slot_path_uses_the_records_own_root() {
        let root = PathBuf::from("/tmp/wrkslots-test/project");
        let scratch = PathBuf::from("/tmp/wrkslots-test/scratch");
        let mut cfg = crate::active_state::test_cfg(root.clone());
        cfg.validate_root = Some(scratch.clone());
        let legacy = json!({"slot": "v1", "slot_type": "validate"});
        assert_eq!(
            record_slot_path(&cfg, &legacy).expect("legacy"),
            root.join("worktrees/validate/v1")
        );
        let scratch_row = json!({
            "slot": "v2", "slot_type": "validate",
            "validate_root": scratch.to_string_lossy(),
        });
        assert_eq!(
            record_slot_path(&cfg, &scratch_row).expect("scratch"),
            scratch.join("v2")
        );
    }

    /// #3195: the launch guard runs for real, containment included.
    /// The mount, backing, control directory and configured settings
    /// are the ones the printed Python run would read, which is the
    /// only way the mask cases can prove anything. No Eden runs.
    #[test]
    fn eden_launch_landing_and_guards() {
        let base = std::env::temp_dir().join(format!("wrkslots-eden-3195-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let root = base.join("project");
        let mounts = base.join("mounts");
        let mount = mounts.join("agent/lane-a");
        let backing = base.join("host-backing/eden-backing");
        let home = base.join("home");
        let alias = base.join("checkout");
        let slot = root.join("worktrees/lane-a");
        for dir in [
            &mount,
            &backing,
            &home,
            &alias,
            &slot.join(".eden-state"),
            &root.join("worktrees/other/.eden-state"),
        ] {
            std::fs::create_dir_all(dir).unwrap();
        }
        let mut cfg = crate::active_state::test_cfg(root.clone());
        cfg.eden_mount_root = Some(mounts);
        let eden = json!({"slot": "lane-a", "slot_type": "agent", "checkouts": [
            {"name": "main", "vcs": "eden", "path": mount.to_string_lossy(),
             "repository": backing.to_string_lossy()}]});
        let configured = crate::sandbox_state::settings_from_obj(
            &json!({"home_hidden": [".ssh", "private-thing"]}),
        )
        .unwrap();
        let launch = |record: &Value, isolation: &str, given: Option<&str>| {
            let mut settings = configured.clone();
            settings.isolation = isolation.to_owned();
            shell_launch(&cfg, record, &settings, &home, None, given)
        };
        let (held_slot, checkout, cwd) = launch(&eden, "cgroup", None).unwrap();
        assert_eq!(held_slot, slot);
        assert_eq!(checkout.as_deref(), Some(mount.as_path()));
        assert_eq!(cwd, mount);
        assert_eq!(launch(&eden, "userns", alias.to_str()).unwrap().2, alias);
        assert!(launch(&eden, "root", None).is_ok(), "root stays printable");
        // Spellings Python's Path collapses mean the same alias here, a
        // leading // included: this edition must never print a line
        // the pane's run then refuses, or refuse one it would take.
        for spelling in [
            format!("/{}", alias.display()),
            format!("{}//checkout/", base.display()),
            format!("{}/./checkout", base.display()),
        ] {
            assert_eq!(
                launch(&eden, "userns", Some(&spelling)).unwrap().2,
                alias,
                "{spelling}"
            );
        }
        // A benign symlinked parent stays allowed, and a missing alias
        // below the fresh /tmp works at any depth.
        std::fs::create_dir_all(base.join("real/checkout")).unwrap();
        std::os::unix::fs::symlink(base.join("real"), base.join("link-real")).unwrap();
        assert_eq!(
            launch(&eden, "userns", base.join("link-real/checkout").to_str())
                .unwrap()
                .2,
            base.join("link-real/checkout")
        );
        let fresh = base.join("fresh/deep/checkout");
        assert_eq!(launch(&eden, "userns", fresh.to_str()).unwrap().2, fresh);

        let empty = |path: PathBuf| {
            std::fs::create_dir_all(&path).unwrap();
            path
        };
        // Each case names the root that's supposed to refuse it, so
        // a guard that stopped reading one of them can't hide behind
        // a neighbouring overlap.
        let masked = [
            (
                empty(backing.join("alias")),
                "must not overlap the Eden backing",
            ),
            (
                empty(cfg.control.join("slot-state/alias")),
                "must not overlap the masked path",
            ),
            (
                empty(home.join("private-thing/alias")),
                "must not overlap the masked path",
            ),
            (
                empty(home.join("local/.eden/alias")),
                "must not overlap the masked path",
            ),
            (
                empty(root.join("worktrees/other/.eden-state/alias")),
                "must not overlap the masked path",
            ),
            (
                backing.parent().unwrap().to_path_buf(),
                "must not overlap the Eden backing",
            ),
        ];
        let nonempty = empty(base.join("nonempty"));
        std::fs::write(nonempty.join("file"), "x\n").unwrap();
        std::os::unix::fs::symlink(&alias, base.join("link-alias")).unwrap();
        for (name, destination) in [
            ("link-slot", &slot),
            ("link-mount", &mount),
            ("link-backing", &backing),
        ] {
            std::os::unix::fs::symlink(destination, base.join(name)).unwrap();
        }
        empty(slot.join("alias"));
        empty(mount.join("alias"));
        let mixed = json!({"slot": "lane-a", "slot_type": "agent", "checkouts": [
            {"name": "main", "vcs": "eden", "path": mount.to_string_lossy(),
             "repository": backing.to_string_lossy()},
            {"name": "repo", "vcs": "git", "path": "worktrees/lane-a/repo"}]});
        let git = json!({"slot": "lane-a", "slot_type": "agent", "checkouts": [
            {"name": "repo", "vcs": "git", "path": "worktrees/lane-a/repo"}]});
        assert_eq!(launch(&git, "cgroup", None).unwrap().1, None);
        let mut cases: Vec<(&Value, &str, Option<String>, &str)> = vec![
            (
                &eden,
                "cgroup",
                Some(alias.to_string_lossy().into_owned()),
                "needs a file-system view",
            ),
            (
                &git,
                "userns",
                Some(alias.to_string_lossy().into_owned()),
                "this slot has none",
            ),
            (&mixed, "cgroup", None, "one checkout"),
            (
                &eden,
                "userns",
                Some(format!("/{}", backing.join("alias").display())),
                "must not overlap the Eden backing",
            ),
            (
                &eden,
                "userns",
                Some(slot.join("alias").to_string_lossy().into_owned()),
                "overlap the slot",
            ),
            (
                &eden,
                "userns",
                Some(mount.join("alias").to_string_lossy().into_owned()),
                "overlap the Eden checkout",
            ),
            // Only the final component used to get a symlink check.
            (
                &eden,
                "userns",
                Some(base.join("link-slot/alias").to_string_lossy().into_owned()),
                "overlap the slot",
            ),
            (
                &eden,
                "userns",
                Some(base.join("link-mount/alias").to_string_lossy().into_owned()),
                "overlap the Eden checkout",
            ),
            (
                &eden,
                "userns",
                Some(
                    base.join("link-backing/alias")
                        .to_string_lossy()
                        .into_owned(),
                ),
                "must not overlap the Eden backing",
            ),
            (
                &eden,
                "userns",
                Some(nonempty.to_string_lossy().into_owned()),
                "not empty",
            ),
            (
                &eden,
                "userns",
                Some(base.join("link-alias").to_string_lossy().into_owned()),
                "not a real directory",
            ),
            (
                &eden,
                "userns",
                Some("/wrkslots-alias-missing-3195".to_owned()),
                "does not exist",
            ),
            (
                &eden,
                "userns",
                Some("relative-alias".to_owned()),
                "absolute path",
            ),
            (
                &eden,
                "userns",
                Some(format!("{}/../checkout", base.display())),
                "absolute path",
            ),
        ];
        // The view masks last, so each of these would lose its bind and
        // the lane's chdir would fail inside the pane.
        for (path, message) in &masked {
            cases.push((
                &eden,
                "userns",
                Some(path.to_string_lossy().into_owned()),
                message,
            ));
        }
        assert!(!Path::new("/wrkslots-alias-missing-3195").exists());
        for (record, isolation, given, message) in &cases {
            let error = launch(record, isolation, given.as_deref()).expect_err("the guard refuses");
            assert!(error.contains(message), "{given:?}: {error}");
        }
        // An unreadable alias directory fails; the copy this replaced
        // treated it as empty and printed the line.
        {
            use std::os::unix::fs::PermissionsExt;
            let unreadable = empty(base.join("unreadable"));
            std::fs::set_permissions(&unreadable, std::fs::Permissions::from_mode(0o0)).unwrap();
            if std::fs::read_dir(&unreadable).is_err() {
                let error =
                    launch(&eden, "userns", unreadable.to_str()).expect_err("unreadable refuses");
                assert!(error.contains("unreadable"), "{error}");
            }
            std::fs::set_permissions(&unreadable, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        // The mount goes through the stored-path rule, which looks at
        // the filesystem: a symlinked component refuses here, as it
        // does at Python preflight, not late in the pane.
        std::fs::remove_dir_all(&mount).unwrap();
        empty(base.join("real-mount"));
        std::os::unix::fs::symlink(base.join("real-mount"), &mount).unwrap();
        let error = launch(&eden, "cgroup", None).expect_err("symlinked mount refuses");
        assert!(error.contains("crosses a symlink"), "{error}");
        let _ = std::fs::remove_dir_all(&base);
    }
    const EDEN_STORE_DRIVER: &str = r####"import json, os, sys
from pathlib import Path
sys.path.insert(0, os.environ["WRKSLOTS_PY_ROOT"])
from wrkslots import cli, imagecmd, worktreesimage
root, recorded, suffix, state = Path(sys.argv[1]), Path(sys.argv[2]), sys.argv[3], sys.argv[4]
config = cli.Config(config_path=root / ".wrkslots.yml", root=root, worktrees=root / "worktrees", control=root / "worktrees", machine="node-a", default_remote="origin", default_landed_ref="refs/remotes/origin/main", heartbeat_ttl_seconds=60, liveness_command=root / "live.py", worktrees_image=worktreesimage.WorktreesImageSettings(relative_path="worktrees.img", size_bytes=1024**3, eden_backing_repos=(worktreesimage.EdenBacking("repo", suffix),)), worktrees_image_state=state)
writable, cache, problem = imagecmd._writable_eden(config, recorded, repair=False)
print(json.dumps([writable, str(cache) if cache is not None else None, problem]))
"####;

    /// #1567: the configured store, in every shape the reviews drove
    /// by hand, through the real `shell_launch`. The resolved
    /// spellings are the point -- a link recorded by its resolved
    /// name and a missing store behind a linked root both have real
    /// directories at every recorded leaf, so only the lexical walk
    /// in `writable_eden` refuses them, in Python's words.
    #[test]
    fn eden_in_image_store_matrix() {
        use std::os::unix::fs::PermissionsExt;
        // (case, the problem a writable view reports, or "")
        let cases: [(&str, &str); 20] = [
            ("healthy", ""),
            ("missing-cache", ""),
            ("host-backing", ""),
            ("unconfigured-sibling", ""),
            ("linked-cache", "Eden cache"),
            ("broken-cache", "[Errno 17] File exists"),
            ("file-cache", "[Errno 17] File exists"),
            ("missing-backing", "Eden backing"),
            ("linked-backing", "Eden backing"),
            ("file-backing", "Eden backing"),
            ("linked-root", "Eden backing root"),
            ("linked-root-missing", "Eden backing root"),
            ("linked-image-mount", "image mount"),
            ("unmounted", "worktrees image is not-mounted"),
            ("readonly-backing", "is not writable"),
            ("readonly-cache", "Eden cache"),
            (
                "readonly-mount-missing-cache",
                "[Errno 13] Permission denied",
            ),
            ("internal-link", "Eden backing"),
            ("nested-internal", "Eden backing"),
            ("relative-repo", "canonical absolute path"),
        ];
        for (case, problem) in cases {
            let base = std::env::temp_dir()
                .join(format!("wrkslots-eden-1567-{}-{case}", std::process::id()));
            let _ = std::fs::remove_dir_all(&base);
            std::fs::create_dir_all(&base).unwrap();
            let base = base.canonicalize().unwrap();
            let root = base.join("project");
            let mounts = base.join("mounts");
            let mount = mounts.join("agent/lane-a");
            let img = root.join("worktrees/.slots-image");
            let backing_root = img.join(".eden-backing");
            let repo = backing_root.join("repo");
            let cache = img.join(".hgcache");
            let home = base.join("home");
            let alias = base.join("checkout");
            for dir in [
                &mount,
                &home,
                &alias,
                &root.join("worktrees/lane-a/.eden-state"),
            ] {
                std::fs::create_dir_all(dir).unwrap();
            }
            let mut state = "mounted";
            let mut repository = repo.clone();
            match case {
                "linked-root" => {
                    std::fs::create_dir_all(base.join("hostroot/repo")).unwrap();
                    std::fs::create_dir_all(&cache).unwrap();
                    std::os::unix::fs::symlink(base.join("hostroot"), &backing_root).unwrap();
                    repository = base.join("hostroot/repo");
                }
                "linked-root-missing" => {
                    std::fs::create_dir_all(base.join("hostroot")).unwrap();
                    std::fs::create_dir_all(&cache).unwrap();
                    std::os::unix::fs::symlink(base.join("hostroot"), &backing_root).unwrap();
                    repository = base.join("hostroot/repo");
                }
                "linked-image-mount" => {
                    std::fs::create_dir_all(base.join("hostimg/.eden-backing/repo")).unwrap();
                    std::fs::create_dir_all(base.join("hostimg/.hgcache")).unwrap();
                    std::fs::create_dir_all(root.join("worktrees")).unwrap();
                    std::os::unix::fs::symlink(base.join("hostimg"), &img).unwrap();
                }
                _ => {
                    std::fs::create_dir_all(&repo).unwrap();
                    std::fs::create_dir_all(&cache).unwrap();
                }
            }
            match case {
                "linked-cache" => {
                    std::fs::remove_dir(&cache).unwrap();
                    std::fs::create_dir_all(base.join("host")).unwrap();
                    std::os::unix::fs::symlink(base.join("host"), &cache).unwrap();
                }
                "broken-cache" => {
                    std::fs::remove_dir(&cache).unwrap();
                    std::os::unix::fs::symlink(base.join("gone"), &cache).unwrap();
                }
                "file-cache" => {
                    std::fs::remove_dir(&cache).unwrap();
                    std::fs::write(&cache, "x").unwrap();
                }
                "missing-cache" => std::fs::remove_dir(&cache).unwrap(),
                "missing-backing" => std::fs::remove_dir(&repo).unwrap(),
                "linked-backing" => {
                    std::fs::remove_dir(&repo).unwrap();
                    std::fs::create_dir_all(base.join("host")).unwrap();
                    std::os::unix::fs::symlink(base.join("host"), &repo).unwrap();
                }
                "file-backing" => {
                    std::fs::remove_dir(&repo).unwrap();
                    std::fs::write(&repo, "x").unwrap();
                }
                "unmounted" => state = "not-mounted",
                "readonly-backing" => {
                    std::fs::set_permissions(&repo, std::fs::Permissions::from_mode(0o555)).unwrap()
                }
                "readonly-cache" => {
                    std::fs::set_permissions(&cache, std::fs::Permissions::from_mode(0o555))
                        .unwrap()
                }
                "readonly-mount-missing-cache" => {
                    std::fs::remove_dir(&cache).unwrap();
                    std::fs::set_permissions(&img, std::fs::Permissions::from_mode(0o555)).unwrap();
                }
                "internal-link" => {
                    std::fs::remove_dir(&repo).unwrap();
                    std::fs::create_dir_all(backing_root.join("other")).unwrap();
                    std::os::unix::fs::symlink(backing_root.join("other"), &repo).unwrap();
                    repository = backing_root.join("other");
                }
                "nested-internal" => {
                    std::fs::remove_dir(&repo).unwrap();
                    std::fs::create_dir_all(backing_root.join("other/repo")).unwrap();
                    std::os::unix::fs::symlink(
                        backing_root.join("other"),
                        backing_root.join("team"),
                    )
                    .unwrap();
                    repository = backing_root.join("other/repo");
                }
                "host-backing" => {
                    std::fs::create_dir_all(base.join("hostrepo")).unwrap();
                    std::fs::remove_dir(&cache).unwrap();
                    std::os::unix::fs::symlink(base.join("hostrepo"), &cache).unwrap();
                    repository = base.join("hostrepo");
                }
                "unconfigured-sibling" => {
                    std::fs::create_dir_all(backing_root.join("sibling")).unwrap();
                    std::fs::remove_dir(&cache).unwrap();
                    repository = backing_root.join("sibling");
                }
                _ => {}
            }
            if case.starts_with("readonly")
                && rustix::fs::access(
                    if case == "readonly-cache" {
                        &cache
                    } else if case == "readonly-backing" {
                        &repo
                    } else {
                        &img
                    },
                    rustix::fs::Access::WRITE_OK,
                )
                .is_ok()
            {
                // Root writes through 0o555, so the shape isn't
                // read-only for this process at all.
                for path in [&repo, &cache, &img] {
                    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755));
                }
                let _ = std::fs::remove_dir_all(&base);
                continue;
            }
            let mut cfg = crate::active_state::test_cfg(root.clone());
            cfg.eden_mount_root = Some(mounts);
            cfg.eden_backing_root = Some(backing_root.clone());
            cfg.eden_backing_paths = vec![if case == "nested-internal" {
                backing_root.join("team/repo")
            } else {
                repo.clone()
            }];
            cfg.worktrees_image_state = state.to_owned();
            let repository_text = if case == "relative-repo" {
                "relative/repo".to_owned()
            } else {
                repository.to_string_lossy().into_owned()
            };
            let record = json!({"slot": "lane-a", "slot_type": "agent", "checkouts": [
                {"name": "main", "vcs": "eden", "path": mount.to_string_lossy(),
                 "repository": repository_text}]});
            // The helper's own answer carries the flag, so a bad store
            // is never writable and a healthy one names its cache.
            if case != "relative-repo" {
                let (writable, held_cache, held_problem) =
                    crate::active_state::writable_eden(&cfg, Some(&repository), false);
                assert_eq!(held_cache.as_deref(), Some(cache.as_path()), "{case}");
                assert_eq!(
                    writable,
                    problem.is_empty() && case != "host-backing" && case != "unconfigured-sibling",
                    "{case}: {held_problem:?}"
                );
                assert_eq!(held_problem.is_some(), !problem.is_empty(), "{case}");
                // The same fixture through Python's helper, whole:
                // substrings here wouldn't notice the mounted wording,
                // its quoting or the named path drifting apart, and a
                // CLI differential can't mount btrfs to see it either.
                let repo_root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                    .parent()
                    .and_then(|path| path.parent())
                    .expect("repo root")
                    .to_path_buf();
                let output = Command::new("python3")
                    .arg("-c")
                    .arg(EDEN_STORE_DRIVER)
                    .arg(&root)
                    .arg(&repository)
                    .arg(if case == "nested-internal" {
                        "team/repo"
                    } else {
                        "repo"
                    })
                    .arg(state)
                    .env("WRKSLOTS_PY_ROOT", repo_root.join("py"))
                    .output()
                    .expect("python helper runs");
                assert!(output.status.success(), "{case}: {:?}", output.stderr);
                let python: Value = serde_json::from_slice(&output.stdout).expect("python answer");
                assert_eq!(
                    python,
                    json!([
                        writable,
                        held_cache.map(|path| path.to_string_lossy().into_owned()),
                        held_problem
                    ]),
                    "{case}"
                );
            }
            for isolation in ["userns", "cgroup", "root"] {
                for given in [None, alias.to_str()] {
                    let cache_before = std::fs::symlink_metadata(&cache).is_ok();
                    let mut settings = crate::sandbox_state::settings_from_obj(&json!({})).unwrap();
                    settings.isolation = isolation.to_owned();
                    let out = shell_launch(&cfg, &record, &settings, &home, None, given);
                    assert_eq!(
                        std::fs::symlink_metadata(&cache).is_ok(),
                        cache_before,
                        "{case} {isolation} {given:?}: printing created the cache"
                    );
                    if case == "relative-repo" {
                        let error = out.expect_err("a relative repository refuses everywhere");
                        assert!(error.contains(problem), "{case} {isolation}: {error}");
                    } else if isolation == "cgroup" && given.is_some() {
                        let error = out.expect_err("a cgroup alias has no view to bind in");
                        assert!(
                            error.contains("needs a file-system view"),
                            "{case} {isolation}: {error}"
                        );
                    } else if problem.is_empty() || isolation == "cgroup" {
                        out.unwrap_or_else(|error| panic!("{case} {isolation} {given:?}: {error}"));
                    } else {
                        let error = out.expect_err("a bad configured store refuses");
                        assert!(error.contains(problem), "{case} {isolation}: {error}");
                        if matches!(case, "internal-link" | "nested-internal") {
                            // The lexical path is the one named, never
                            // the resolved name the record carried.
                            assert!(
                                error.contains(
                                    &cfg.eden_backing_paths[0].to_string_lossy().into_owned()
                                ),
                                "{case}: {error}"
                            );
                        }
                    }
                }
            }
            for path in [&repo, &cache, &img] {
                let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755));
            }
            let _ = std::fs::remove_dir_all(&base);
        }
    }
}
