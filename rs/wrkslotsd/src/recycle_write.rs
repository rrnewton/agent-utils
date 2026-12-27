//! Writer: `recycle`, and the recovery execution for its journal.
//!
//! This is the Rust port of Python's `_cmd_recycle`, `_recycle_admission`,
//! `_recycle_execute` and `_recover_recycle` (the Python edition at
//! `43c55c872` is the oracle). A coordinator hands a slot whose owner is
//! provably dead to a new agent without paying for a fresh slot: finish's
//! per-commit accounting proves nothing is unpushed, gitignored cruft goes
//! to a verified tar, `git clean` spares the concrete cache directories
//! and provisioned symlinks, each checkout takes a fresh branch at its
//! recorded landed ref, the post-provision hooks run again, and the row
//! advances to a new unbound generation with no handoff. Admission
//! also records the exact delete set `git clean -ndx` names, hashed
//! object by object in a manifest beside the tars, and execute
//! rechecks the gates, the slot-use census and every pending
//! repository against that set before it cleans any of them. The one
//! pane shell a caller records with `--allow-shell-*` may sit in the
//! slot through all of it, because a boxed shell's working directory
//! is the slot by construction; nothing else it holds is excused.
//! `--preflight` judges everything except owner death and slot use,
//! so a coordinator hears the refusals while the old lane still runs.
//! Recycle does no network of its own (#3137): the caller fetches
//! first, admission judges the local remote-tracking refs as they
//! stand, and the manifest names the exact base commit with when its
//! ref last moved. Finish keeps its fetch.
//! The journal carries the whole plan, the allowed shell and the
//! manifest receipt, so recovery needs no flags of its own.
//!
//! `recycle_command` returns the whole outcome
//! (exit code, stdout, stderr) so the wiring stays a flag translation,
//! and `recover_recycle` expects the caller to hold the mutation locks
//! and to have chosen the journal; emitting `recovery-started` also
//! belongs to that caller, because only it knows the runner and the
//! coordinator authorization. Fixture registries only until the edition
//! cutover (see `ensure_states::require_fixture`).
//!
//! A few cases refuse explicitly instead of matching Python. An
//! image-backed slot stays with the Python edition, as it does for
//! finish, and a configured `share_submodules` refuses because submodule
//! sharing has no Rust counterpart yet. A standing mutation journal of
//! any kind also refuses, as does any validation seal, because
//! recovery refuses every seal and a disjoint one would otherwise
//! block this recycle's own recovery.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use crate::active_state::{
    as_int, as_list, as_mapping, as_str, assert_record_actable, exact_keys, is_digest, load_cfg,
    record_from_obj, record_value_slot_directory, validate_ref, Cfg,
};
use crate::audit_state::{nested_cargo_targets, plan_one_checkout, read_plan_mounts, PlanBudget};
use crate::config_validate::{
    load_config, post_provision_hooks_for, relative_inside, validate_full_ref, validate_name,
};
use crate::ensure_states::{
    append_event, atomic_write_json, ensure_event_log, refuse_partial_state, require_fixture,
    utc_now,
};
use crate::finish_write::{
    accounting_refusal, accounting_totals, assert_record_paths, assert_slot_contents,
    cache_globs_for, describe_provisioned, fetched_tracking_tip, gather_finish_accounting_judged,
    git, git_run, git_stdin, no_git_network, provisioned_changed_refusal, provisioned_unchanged,
    record_layout, register_foreign_commons, remote_authority, status_line_path,
    status_outside_provisioned, stored_path, stored_repository_path, submodule_worktree_populated,
    unpushed_refusal, verify_existing_worktree, GitOutput, OPERATION_STATE_NAMES,
};
use crate::global_state::{discover_machines, load_event_chain};
use crate::handoff_state::{identity_to_obj, load_sidecar_artifact, read_regular_file_identity};
use crate::handoff_write::committed_project_file;
use crate::heartbeat_write::{assert_caller, seal_paths};
use crate::hold_write::{
    acquire_mutation_locks, active_document, active_document_unguarded, current_hold,
    report_dead_findings, validate_global,
};
use crate::journal_state::{
    journal_forward_compatible, journal_legacy_path, json_equal, validate_journal_provenance,
};
use crate::journals_state::{
    failed_create_cleanup_command, journal_actor_identities, journal_since, parse_journals,
    recover_command, verified_failed_create_slot,
};
use crate::recycle_journal::{
    allowed_shell_from_journal, recycle_snapshot_from_obj, shrink_recycle_journal,
    validate_recycle_journal, RECYCLE_JOURNAL_OPTIONAL, RECYCLE_JOURNAL_REQUIRED,
    RECYCLE_MIN_VERSION,
};
use crate::remove_write::{
    archive_ignored_files, assert_no_symlink_components, assert_sidecar_publication,
    assert_slot_unused_exempting, finish_ignored_subset, ignored_files_outside_caches,
    ignored_path_is_cache, is_cargo_target_dir, latest_handoff_read,
    prepare_local_salvage_directory, read_ignored_manifest, read_matches_artifact,
    write_ignored_manifest, write_journal, IgnoredContext, IgnoredFile, IgnoredMode,
    IGNORED_ARCHIVE_LIMIT_BYTES,
};
use crate::sandbox_state::{py_json_compact_sorted, py_json_indented_sorted};
use crate::status_state::{
    allowed_shell_is_live, identity_from_value, identity_to_value, process_state,
    read_process_identity, AllowedShell, Identity,
};
use crate::storage_state::py_repr;

pub(crate) struct RecycleArgs {
    pub slot: String,
    pub agent: String,
    pub to_agent: String,
    pub task: String,
    pub purpose: String,
    pub expected_generation: i64,
    pub coordinator_authorized: bool,
    pub coordinator_pid: i64,
    pub base: Vec<String>,
    pub branch: Vec<String>,
    pub dry_run: bool,
    pub preflight: bool,
    pub allow_shell_pid: Option<i64>,
    pub allow_shell_start_ticks: Option<i64>,
    pub allow_shell_boot_id: Option<String>,
    pub allow_shell_executable_device: Option<i64>,
    pub allow_shell_executable_inode: Option<i64>,
}

/// The five `--allow-shell-*` flags as one recorded pane shell, and
/// the mode refusals Python makes before it looks at a registry. The
/// flags name one generation together or not at all: a partial
/// identity could only be completed by guessing, and the exemption
/// it earns is not one to guess at.
fn allowed_shell_from_args(args: &RecycleArgs) -> R<Option<AllowedShell>> {
    if args.preflight && args.dry_run {
        return refusal(
            "--preflight and --dry-run cannot be combined; --preflight already changes nothing"
                .to_string(),
        );
    }
    let given = [
        args.allow_shell_pid.is_some(),
        args.allow_shell_start_ticks.is_some(),
        args.allow_shell_boot_id.is_some(),
        args.allow_shell_executable_device.is_some(),
        args.allow_shell_executable_inode.is_some(),
    ];
    if given.iter().all(|present| !present) {
        return Ok(None);
    }
    if !given.iter().all(|present| *present) {
        return refusal(
            "the --allow-shell-* flags name one pane shell and must be given together: \
             --allow-shell-pid, --allow-shell-start-ticks, --allow-shell-boot-id, \
             --allow-shell-executable-device and --allow-shell-executable-inode"
                .to_string(),
        );
    }
    let shell = AllowedShell {
        pid: args.allow_shell_pid.unwrap_or_default(),
        start_ticks: args.allow_shell_start_ticks.unwrap_or_default(),
        boot_id: args.allow_shell_boot_id.clone().unwrap_or_default(),
        executable_device: args.allow_shell_executable_device.unwrap_or_default(),
        executable_inode: args.allow_shell_executable_inode.unwrap_or_default(),
    };
    if !shell.names_one_generation() {
        return refusal(
            "--allow-shell-* does not name one process generation: pid, start ticks, \
             executable device and inode must be positive and the boot id a canonical UUID"
                .to_string(),
        );
    }
    Ok(Some(shell))
}

pub(crate) struct RecycleOutcome {
    pub exit: i32,
    pub stdout: String,
    pub stderr: String,
}

/// One refusal, carrying what Python's `main` needs to render it. The
/// shared Rust helpers return plain strings, so those become operator
/// refusals; recycle's own owner and busy classes, and the two busy
/// shapes, stay typed rather than sniffed back out of message text.
#[derive(Debug)]
enum Fail {
    Refusal {
        message: String,
        class: &'static str,
    },
    JournalBusy {
        kind: String,
        pid: i64,
        journal: String,
        since: Option<String>,
    },
    LockBusy(String),
}

impl From<String> for Fail {
    fn from(message: String) -> Self {
        Fail::Refusal {
            message,
            class: "operator",
        }
    }
}

impl Fail {
    fn operator(message: String) -> Self {
        Fail::Refusal {
            message,
            class: "operator",
        }
    }

    fn classed(message: String, class: &'static str) -> Self {
        Fail::Refusal { message, class }
    }

    fn message(&self) -> String {
        match self {
            Fail::Refusal { message, .. } => message.clone(),
            Fail::LockBusy(message) => message.clone(),
            Fail::JournalBusy {
                kind,
                pid,
                journal,
                since,
            } => format!(
                "busy: live {} mutation {journal} by pid {pid}{}; retry",
                py_repr(kind),
                since
                    .as_ref()
                    .map(|value| format!(" since {value}"))
                    .unwrap_or_default()
            ),
        }
    }
}

type R<T> = std::result::Result<T, Fail>;

fn refusal<T>(message: String) -> R<T> {
    Err(Fail::operator(message))
}

/// Python's `_refusal_remedy` for `wrkslots recycle`, without the explicit
/// `remedy=` no Rust helper can carry. The regex it uses,
/// `(?:^|[.] )remedy: (.+)$` case-insensitively, can't cross a newline,
/// so an inline remedy only counts on the final line.
fn refusal_remedy(message: &str) -> String {
    let lower = message.to_ascii_lowercase();
    let mut instruction: Option<String> = None;
    if lower.starts_with("remedy: ") && !message[8..].contains('\n') && message.len() > 8 {
        instruction = Some(message[8..].to_string());
    } else {
        // The regex finds the earliest ". remedy: " whose tail reaches
        // the end of the message, which means the tail holds no newline.
        let mut from = 0;
        while let Some(found) = lower[from..].find(". remedy: ") {
            let start = from + found;
            let tail = &message[start + 10..];
            if !tail.is_empty() && !tail.contains('\n') {
                instruction = Some(tail.to_string());
                break;
            }
            from = start + 1;
        }
    }
    match instruction {
        Some(text) if text.contains("wrkslots") => text,
        Some(text) => format!("{text}; then rerun 'wrkslots recycle' with the required arguments"),
        None => "run 'wrkslots recycle --help', correct the named condition, then rerun \
                 'wrkslots recycle' with the required arguments"
            .to_string(),
    }
}

/// Render one failure exactly as Python's `main` does, busy shapes
/// included. `prior` is stderr the command already produced, such as
/// hook progress, which Python prints before the refusal.
fn render_failure(failure: &Fail, json: bool, mut prior: String) -> RecycleOutcome {
    match failure {
        Fail::JournalBusy {
            kind,
            pid,
            journal,
            since,
        } => {
            let stdout = if json {
                format!(
                    "{}\n",
                    py_json_compact_sorted(&json!({
                        "blocking": true,
                        "busy": {"journal": journal, "kind": kind, "pid": pid, "since": since},
                        "refusal_class": "busy",
                        "retryable": true,
                        "status": "busy",
                    }))
                )
            } else {
                String::new()
            };
            prior.push_str(&format!("BUSY: {}\n", failure.message()));
            RecycleOutcome {
                exit: 75,
                stdout,
                stderr: prior,
            }
        }
        Fail::LockBusy(message) => {
            let remedy = refusal_remedy(message);
            let stdout = if json {
                format!(
                    "{}\n",
                    py_json_compact_sorted(&json!({
                        "status": "refused",
                        "reason": "lock-busy",
                        "message": message,
                        "refusal_class": "busy",
                        "remedy": remedy,
                        "retryable": true,
                    }))
                )
            } else {
                String::new()
            };
            prior.push_str(&format!("REFUSED: {message}\nREMEDY: {remedy}\n"));
            RecycleOutcome {
                exit: 3,
                stdout,
                stderr: prior,
            }
        }
        Fail::Refusal { message, class } => {
            let remedy = refusal_remedy(message);
            let stdout = if json {
                format!(
                    "{}\n",
                    py_json_compact_sorted(&json!({
                        "message": message,
                        "refusal_class": class,
                        "remedy": remedy,
                        "retryable": *class != "row",
                        "schema": 1,
                        "status": "refused",
                    }))
                )
            } else {
                String::new()
            };
            prior.push_str(&format!("REFUSED: {message}\nREMEDY: {remedy}\n"));
            RecycleOutcome {
                exit: 3,
                stdout,
                stderr: prior,
            }
        }
    }
}

/// Python's `_interrupt_for_test`: `WRKSLOTS_TEST_INTERRUPT=<point>` exits
/// 86 on the hit `WRKSLOTS_TEST_INTERRUPT_HIT` names. `process::exit` runs
/// no destructors, which is the point; the locks drop with the process.
fn interrupt_for_test(point: &str) {
    use std::sync::Mutex;
    static HITS: Mutex<Option<HashMap<String, i64>>> = Mutex::new(None);
    if std::env::var("WRKSLOTS_TEST_INTERRUPT").ok().as_deref() != Some(point) {
        return;
    }
    let hit = {
        let mut guard = HITS.lock().expect("interrupt hits");
        let map = guard.get_or_insert_with(HashMap::new);
        let entry = map.entry(point.to_string()).or_insert(0);
        *entry += 1;
        *entry
    };
    let wanted = std::env::var("WRKSLOTS_TEST_INTERRUPT_HIT")
        .ok()
        .and_then(|value| value.parse::<i64>().ok())
        .unwrap_or(1);
    if hit >= wanted.max(1) {
        std::process::exit(86);
    }
}

/// What one recycle or recovery carries around. Helpers that already
/// print warnings of their own still do; this buffer holds the lines
/// recycle itself owns, so a refusal can report hook progress first.
struct Ctx {
    cfg: Cfg,
    config: Value,
    selected: String,
    root: Option<PathBuf>,
    stderr: RefCell<String>,
}

impl Ctx {
    fn note(&self, line: &str) {
        let mut buffer = self.stderr.borrow_mut();
        buffer.push_str(line);
        if !line.ends_with('\n') {
            buffer.push('\n');
        }
    }

    fn journal_path(&self) -> PathBuf {
        journal_legacy_path(&self.cfg, &self.selected)
    }

    fn events(&self) -> R<Vec<Value>> {
        let directory = self.cfg.control.join(format!("EVENTS.{}", self.selected));
        Ok(load_event_chain(&directory, &self.selected)?)
    }

    /// One journal write: shrink first, then the progress event and the
    /// file take the same returned map, as Python's `_write_journal` does.
    fn write_journal(&self, journal: &Map<String, Value>) -> R<()> {
        let shrunk = shrink_recycle_journal(&self.cfg, &self.config, journal)?;
        Ok(write_journal(
            &self.cfg,
            &self.selected,
            &Value::Object(shrunk),
        )?)
    }

    /// Python's `_clear_journal`, with its interrupt point: the completion
    /// event is durable before the file goes away.
    fn clear_journal(&self, journal: &Map<String, Value>) -> R<()> {
        ensure_event_log(Some(&self.cfg.root), &self.cfg, &self.selected)?;
        append_event(
            &self.cfg,
            &self.selected,
            "operation-completed",
            json!({
                "slot": journal.get("slot").cloned().unwrap_or(Value::Null),
                "operation": journal.get("kind").cloned().unwrap_or(Value::Null),
                "journal_path": format!("ACTIVE.{}.journal", self.selected),
            }),
        )?;
        interrupt_for_test("after-operation-completed");
        let path = self.journal_path();
        if path.exists() || path.is_symlink() {
            std::fs::remove_file(&path).map_err(|error| {
                Fail::operator(format!(
                    "cannot clear operation journal {}: {error}",
                    path.display()
                ))
            })?;
        }
        Ok(())
    }
}

/// The validated configuration, plus the three keys `load_config` drops.
/// Python's `Config` carries `reader_floor`, `writer_ceiling` and
/// `share_submodules`, and the journal shrinker reads the ceiling out of
/// this document, so the raw values go back in here rather than leaving
/// every ceiling check silently satisfied.
fn load_recycle_config(root: Option<&Path>, machine: Option<&str>) -> R<Value> {
    let mut config = load_config(root, machine)?;
    let raw = config
        .get("config_path")
        .and_then(Value::as_str)
        .and_then(|path| std::fs::read_to_string(path).ok())
        .and_then(|text| crate::yamlconfig::load_document(&text).ok())
        .map(|(document, _)| document)
        .unwrap_or(Value::Null);
    if let Some(object) = config.as_object_mut() {
        object.insert(
            "reader_floor".to_string(),
            raw.get("reader_floor").cloned().unwrap_or(json!(1)),
        );
        object.insert(
            "writer_ceiling".to_string(),
            raw.get("writer_ceiling")
                .cloned()
                .unwrap_or(json!(crate::remove_write::SCHEMA_LEVEL)),
        );
        object.insert(
            "share_submodules".to_string(),
            json!(raw
                .get("share_submodules")
                .and_then(Value::as_bool)
                .unwrap_or(false)),
        );
    }
    Ok(config)
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or_default()
}

fn integer(value: &Value, key: &str) -> i64 {
    value.get(key).and_then(Value::as_i64).unwrap_or_default()
}

fn items(value: &Value, key: &str) -> Vec<Value> {
    value
        .get(key)
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

/// One row as Python's `_record_to_obj` writes it: parsed, with
/// `slot_type` defaulted, absent optional fields omitted rather than
/// null, and no empty `provisioned` list. Journal comparisons against
/// ACTIVE go through this on both sides.
fn normalized_record(value: &Value, label: &str) -> R<Value> {
    let mut record = record_from_obj(value, label)?.normalized;
    if let Some(object) = record.as_object_mut() {
        for key in [
            "layout",
            "import_source",
            "task_scope",
            "harness_checkout_reason",
            "validate_root",
        ] {
            if object.get(key).is_some_and(Value::is_null) {
                object.remove(key);
            }
        }
        if let Some(checkouts) = object.get_mut("checkouts").and_then(Value::as_array_mut) {
            for checkout in checkouts {
                if let Some(entry) = checkout.as_object_mut() {
                    if entry
                        .get("provisioned")
                        .and_then(Value::as_array)
                        .is_some_and(|list| list.is_empty())
                    {
                        entry.remove("provisioned");
                    }
                }
            }
        }
    }
    Ok(record)
}

fn path_within(path: &Path, parent: &Path) -> bool {
    path == parent || path.starts_with(parent)
}

fn path_within_relative(path: &str, prefix: &str) -> bool {
    path == prefix || path.starts_with(&format!("{}/", prefix.trim_end_matches('/')))
}

/// Python's `_assignments`: `NAME=VALUE`, split on the first `=`, with an
/// empty value refused and later `=` characters kept.
fn assignments(values: &[String], label: &str) -> R<BTreeMap<String, String>> {
    let mut result: BTreeMap<String, String> = BTreeMap::new();
    for raw in values {
        let Some((name, value)) = raw.split_once('=') else {
            return refusal(format!("{label} must use NAME=VALUE, got {}", py_repr(raw)));
        };
        if value.is_empty() {
            return refusal(format!("{label} must use NAME=VALUE, got {}", py_repr(raw)));
        }
        validate_name(name, &format!("{label} name"))?;
        if result.insert(name.to_string(), value.to_string()).is_some() {
            return refusal(format!("duplicate {label} for {}", py_repr(name)));
        }
    }
    Ok(result)
}

/// Python's `_assert_writer_level`. The operation refuses rather than
/// writing a less safe older form to satisfy the ceiling.
fn assert_writer_level(config: &Value, level: i64, what: &str) -> R<()> {
    let ceiling = integer(config, "writer_ceiling");
    if level > ceiling {
        return refusal(format!(
            "NEWER WRITER: {what} needs record schema level {level}, above this project's \
             writer_ceiling {ceiling} (reader_floor {}); refusing rather than writing a less \
             safe older form. Raise reader_floor and writer_ceiling deliberately with `wrkslots \
             init --repair` once every reader that must keep working understands the new level",
            integer(config, "reader_floor")
        ));
    }
    Ok(())
}

fn assert_not_held(ctx: &Ctx, record: &Value) -> R<()> {
    let slot = text(record, "slot");
    let hold = current_hold(ctx.root.as_deref(), &ctx.cfg, &ctx.selected, slot)?;
    if !hold.is_null() {
        return refusal(format!(
            "slot {slot} is held: {}; run 'wrkslots unhold {slot}' only when the hold is no \
             longer needed",
            text(&hold, "reason")
        ));
    }
    Ok(())
}

/// An image-backed slot stays with the Python edition, as it does for
/// finish. Naming recycle here beats inheriting finish's wording from
/// `assert_slot_contents`.
fn assert_not_image_backed(ctx: &Ctx, record: &Value) -> R<()> {
    let slot = text(record, "slot");
    // A worktrees image holds every slot of the project, so it counts
    // whether or not any per-slot IMAGE.json exists.
    if ctx
        .config
        .get("worktrees_image")
        .is_some_and(Value::is_object)
    {
        return refusal(format!(
            "slot {slot} is image-backed; recycle stays with the Python edition for \
             image-backed slots. state: REFUSED -- nothing changed"
        ));
    }
    let slot_type = record
        .get("slot_type")
        .and_then(Value::as_str)
        .unwrap_or("agent");
    let image = ctx
        .cfg
        .control
        .join("slot-images")
        .join(slot_type)
        .join(slot)
        .join("IMAGE.json");
    if image.exists() || image.is_symlink() {
        return refusal(format!(
            "slot {slot} is image-backed; recycle stays with the Python edition for \
             image-backed slots. state: REFUSED -- nothing changed"
        ));
    }
    Ok(())
}

// The `_GitVcs` methods recycle calls, on finish's Git boundary. That
// runner refuses network commands under recycle and matches Python's refusal spelling,
// although it doesn't pin `GIT_WORK_TREE` and it decodes lossily where
// Python uses surrogateescape, so a non-UTF-8 path can still differ.

fn is_sha(value: &str) -> bool {
    value.len() == 40
        && value
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
}

fn git_failure_detail(output: &GitOutput) -> String {
    let status = if output.code < 0 {
        format!("signal {}", -output.code)
    } else {
        format!("exit {}", output.code)
    };
    let detail = if output.stderr.is_empty() {
        &output.stdout
    } else {
        &output.stderr
    };
    let detail = detail.trim();
    format!(
        " ({status}){}",
        if detail.is_empty() {
            String::new()
        } else {
            format!(": {detail}")
        }
    )
}

fn git_head(checkout: &Path) -> R<String> {
    let sha = git(checkout, &["rev-parse", "--verify", "HEAD^{commit}"])?;
    let sha = sha.trim().to_string();
    if !is_sha(&sha) {
        return refusal(format!(
            "checkout HEAD is not a full commit: {}",
            checkout.display()
        ));
    }
    Ok(sha)
}

fn git_branch(checkout: &Path) -> R<String> {
    let output = git_run(
        checkout,
        &["symbolic-ref", "--quiet", "--short", "HEAD"],
        false,
    )?;
    if output.code == 1 && output.stdout.is_empty() && output.stderr.is_empty() {
        return refusal(format!(
            "checkout must be on its registered branch, not detached: {}",
            checkout.display()
        ));
    }
    if output.code != 0 {
        return refusal(format!(
            "cannot read the branch of checkout {}: git symbolic-ref failed{}",
            checkout.display(),
            git_failure_detail(&output)
        ));
    }
    let branch = output.stdout.trim().to_string();
    validate_ref(&branch, "branch")?;
    Ok(branch)
}

/// Python's `verify_ref`, on the local refs as they stand.
fn verify_ref(repository: &Path, reference: &str, label: &str) -> R<String> {
    validate_ref(reference, label)?;
    if let Some(fetched) = fetched_tracking_tip(repository, reference) {
        return Ok(fetched);
    }
    let sha = git(
        repository,
        &["rev-parse", "--verify", &format!("{reference}^{{commit}}")],
    )?;
    let sha = sha.trim().to_string();
    if !is_sha(&sha) {
        return refusal(format!(
            "{label} did not resolve to one full commit: {reference}"
        ));
    }
    Ok(sha)
}

fn commit_present(repository: &Path, commit: &str) -> R<bool> {
    if !is_sha(commit) {
        return refusal(format!("cannot look up invalid commit {}", py_repr(commit)));
    }
    let observed = git_stdin(
        repository,
        &["cat-file", "--batch-check=%(objectname) %(objecttype)"],
        &format!("{commit}\n"),
    )?;
    let observed = observed.trim();
    if observed == format!("{commit} commit") {
        Ok(true)
    } else if observed == format!("{commit} missing") {
        Ok(false)
    } else {
        refusal(format!(
            "Git reported {commit} as something other than a commit: {}",
            py_repr(observed)
        ))
    }
}

fn local_branch_head(repository: &Path, branch_ref: &str) -> R<Option<String>> {
    validate_full_ref(branch_ref, "local branch ref")?;
    if !branch_ref.starts_with("refs/heads/") {
        return refusal(format!(
            "local branch ref is outside refs/heads: {}",
            py_repr(branch_ref)
        ));
    }
    let symbolic = git_run(repository, &["symbolic-ref", "--quiet", branch_ref], false)?;
    if symbolic.code == 0 {
        return refusal(format!(
            "local branch ref {} is symbolic; recovery requires a direct branch ref or proven \
             absence",
            py_repr(branch_ref)
        ));
    }
    if symbolic.code != 1 || !symbolic.stdout.is_empty() || !symbolic.stderr.is_empty() {
        return refusal(format!(
            "cannot classify whether local branch {} is symbolic in {}",
            py_repr(branch_ref),
            repository.display()
        ));
    }
    let existence = git_run(repository, &["show-ref", "--exists", branch_ref], false)?;
    if existence.code == 2 && existence.stdout.is_empty() {
        return Ok(None);
    }
    if existence.code != 0 || !existence.stdout.is_empty() || !existence.stderr.is_empty() {
        return refusal(format!(
            "cannot classify local branch existence for {} in {}",
            py_repr(branch_ref),
            repository.display()
        ));
    }
    let read_ref = |repository: &Path| -> R<String> {
        let output = git_run(
            repository,
            &["show-ref", "--verify", "--hash", "--", branch_ref],
            false,
        )?;
        let lines: Vec<&str> = output.stdout.lines().collect();
        if output.code != 0 || !output.stderr.is_empty() || lines.len() != 1 || !is_sha(lines[0]) {
            return refusal(format!(
                "cannot read exact local branch state for {} in {}",
                py_repr(branch_ref),
                repository.display()
            ));
        }
        Ok(lines[0].to_string())
    };
    let first = read_ref(repository)?;
    if verify_ref(repository, &first, "local branch object")? != first {
        return refusal(format!(
            "local branch {} does not name one commit",
            py_repr(branch_ref)
        ));
    }
    if read_ref(repository)? != first {
        return refusal(format!(
            "local branch {} changed while its state was read",
            py_repr(branch_ref)
        ));
    }
    Ok(Some(first))
}

fn check_branch_name(repository: &Path, branch: &str) -> R<()> {
    validate_ref(branch, "branch")?;
    let output = git_run(repository, &["check-ref-format", "--branch", branch], false)?;
    if output.code == 0 {
        return Ok(());
    }
    if output.code == 128 && output.stderr.contains("is not a valid branch name") {
        return refusal(format!("invalid Git branch name {}", py_repr(branch)));
    }
    refusal(format!(
        "cannot check Git branch name {}{}",
        py_repr(branch),
        git_failure_detail(&output)
    ))
}

fn branch_exists(repository: &Path, branch: &str) -> R<bool> {
    let output = git_run(
        repository,
        &[
            "show-ref",
            "--verify",
            "--quiet",
            &format!("refs/heads/{branch}"),
        ],
        false,
    )?;
    if output.code != 0 && output.code != 1 {
        return refusal(format!(
            "cannot determine whether branch {} exists in {}{}",
            py_repr(branch),
            repository.display(),
            git_failure_detail(&output)
        ));
    }
    Ok(output.code == 0)
}

fn tree_entries(repository: &Path, commit: &str) -> R<Vec<(String, String, String)>> {
    let output = git(repository, &["ls-tree", "-r", "-z", commit])?;
    let mut entries = Vec::new();
    for record in output.split('\0') {
        if record.is_empty() {
            continue;
        }
        let Some((metadata, path)) = record.split_once('\t') else {
            return refusal(format!(
                "Git reported an unreadable tree entry in {}",
                repository.display()
            ));
        };
        let parts: Vec<&str> = metadata.split(' ').collect();
        if parts.len() != 3 {
            return refusal(format!(
                "Git reported an unreadable tree entry in {}",
                repository.display()
            ));
        }
        entries.push((parts[0].to_string(), parts[2].to_string(), path.to_string()));
    }
    Ok(entries)
}

fn gitlinks(repository: &Path, commit: &str) -> R<BTreeMap<String, String>> {
    Ok(tree_entries(repository, commit)?
        .into_iter()
        .filter(|(mode, _, _)| mode == "160000")
        .map(|(_, oid, path)| (path, oid))
        .collect())
}

/// Python's `status`. The stale-submodule fallback isn't ported, since a
/// slot being recycled hasn't been renamed under a fence; a status that
/// fails in a submodule refuses with Git's own message instead.
fn git_status(checkout: &Path, cache_globs: &[String], include_ignored: bool) -> R<String> {
    let mut arguments: Vec<String> = vec![
        "status".into(),
        "--porcelain=v2".into(),
        "--untracked-files=all".into(),
    ];
    if include_ignored {
        arguments.push("--ignored=matching".into());
    }
    arguments.push("--".into());
    arguments.push(".".into());
    for pattern in cache_globs {
        arguments.push(format!(":(exclude,glob){pattern}"));
        arguments.push(format!(":(exclude,glob){pattern}/**"));
    }
    let borrowed: Vec<&str> = arguments.iter().map(String::as_str).collect();
    Ok(git(checkout, &borrowed)?)
}

fn operation_paths(checkout: &Path) -> R<Vec<PathBuf>> {
    let mut arguments: Vec<&str> = vec!["rev-parse"];
    for name in OPERATION_STATE_NAMES {
        arguments.push("--git-path");
        arguments.push(name);
    }
    let output = git(checkout, &arguments)?;
    let paths: Vec<&str> = output.lines().collect();
    if paths.len() != OPERATION_STATE_NAMES.len() {
        return refusal("Git returned an incomplete operation-path inventory".to_string());
    }
    let mut found = Vec::new();
    for raw in paths {
        let candidate = Path::new(raw);
        let candidate = if candidate.is_absolute() {
            candidate.to_path_buf()
        } else {
            checkout.join(candidate)
        };
        if candidate.exists() || candidate.is_symlink() {
            found.push(candidate);
        }
    }
    Ok(found)
}

fn assert_ordinary_index(checkout: &Path) -> R<()> {
    let listed = git(checkout, &["ls-files", "-v"])?;
    for line in listed.lines() {
        if line.chars().next().is_some_and(|ch| ch.is_lowercase()) {
            return refusal(format!(
                "checkout has assume-unchanged index state: {}",
                line.get(2..).unwrap_or_default()
            ));
        }
    }
    for line in listed.lines() {
        if let Some(rest) = line.strip_prefix("S ") {
            return refusal(format!("checkout has skip-worktree index state: {rest}"));
        }
    }
    Ok(())
}

/// One `git clean -fdx` exemption. Exemptions are concrete anchored
/// paths, never globs, with wildcard characters in real names escaped; a
/// kept directory carries a trailing slash and a kept symlink doesn't.
fn clean_exemption(relative: &str, directory: bool) -> String {
    let escaped: String = relative
        .chars()
        .map(|ch| {
            if "\\*?[".contains(ch) {
                format!("\\{ch}")
            } else {
                ch.to_string()
            }
        })
        .collect();
    if directory {
        format!("/{escaped}/")
    } else {
        format!("/{escaped}")
    }
}

/// The one `git clean` invocation recycle makes, dry or real, so the
/// recorded delete set and the clean that runs later can't drift
/// apart in their exemptions.
fn clean_arguments(
    dry_run: bool,
    keep_directories: &[String],
    keep_paths: &[String],
) -> Vec<String> {
    // One `-f` on purpose: Git then refuses an embedded repository rather
    // than deleting work nobody judged, and it never follows a symlink.
    let mut arguments: Vec<String> =
        vec!["clean".into(), if dry_run { "-ndx" } else { "-fdx" }.into()];
    for relative in keep_directories {
        arguments.push("-e".into());
        arguments.push(clean_exemption(relative, true));
    }
    for relative in keep_paths {
        arguments.push("-e".into());
        arguments.push(clean_exemption(relative, false));
    }
    arguments.push("--".into());
    arguments.push(".".into());
    arguments
}

fn clean_worktree(checkout: &Path, keep_directories: &[String], keep_paths: &[String]) -> R<()> {
    let arguments = clean_arguments(false, keep_directories, keep_paths);
    let borrowed: Vec<&str> = arguments.iter().map(String::as_str).collect();
    git(checkout, &borrowed)?;
    Ok(())
}

/// One collapsed `git clean -ndx` entry: a path Git would remove,
/// with no trailing slash, and whether Git named it as a directory.
#[derive(Clone, Debug, PartialEq, Eq)]
struct CleanEntry {
    path: String,
    directory: bool,
}

/// Every filesystem object one clean entry covers, hashed. The
/// collapsed list alone can't catch a file edited inside a wholly
/// ignored `scratch/`, which is exactly the edit the recheck exists
/// for, so the manifest carries each object under each entry.
#[derive(Clone, Debug, PartialEq, Eq)]
struct CleanRecord {
    path: String,
    kind: String,
    bytes: u64,
    sha256: Option<String>,
}

fn clean_entry_value(entry: &CleanEntry) -> Value {
    json!({"path": entry.path, "directory": entry.directory})
}

fn clean_record_value(record: &CleanRecord) -> Value {
    json!({
        "path": record.path, "kind": record.kind,
        "bytes": record.bytes, "sha256": record.sha256,
    })
}

/// Decode one path `git clean` spelled, C-quoted or plain, back to
/// the bytes on disk. `None` is a spelling recycle can't read whole.
fn decode_clean_path(raw: &[u8]) -> Option<Vec<u8>> {
    if !raw.starts_with(b"\"") {
        return Some(raw.to_vec());
    }
    if raw.len() < 2 || !raw.ends_with(b"\"") {
        return None;
    }
    let body = &raw[1..raw.len() - 1];
    let mut decoded = Vec::with_capacity(body.len());
    let mut index = 0;
    while index < body.len() {
        if body[index] != b'\\' {
            if body[index] == b'"' {
                return None;
            }
            decoded.push(body[index]);
            index += 1;
            continue;
        }
        index += 1;
        let escape = *body.get(index)?;
        index += 1;
        match escape {
            b'a' => decoded.push(7),
            b'b' => decoded.push(8),
            b'f' => decoded.push(12),
            b'n' => decoded.push(b'\n'),
            b'r' => decoded.push(b'\r'),
            b't' => decoded.push(b'\t'),
            b'v' => decoded.push(11),
            b'\\' => decoded.push(b'\\'),
            b'"' => decoded.push(b'"'),
            b'0'..=b'7' => {
                let digits = body.get(index - 1..index + 2)?;
                if digits.len() != 3 || !digits.iter().all(|byte| (b'0'..=b'7').contains(byte)) {
                    return None;
                }
                let value = digits
                    .iter()
                    .fold(0u16, |total, byte| total * 8 + u16::from(byte - b'0'));
                decoded.push(u8::try_from(value).ok()?);
                index += 2;
            }
            _ => return None,
        }
    }
    Some(decoded)
}

/// What a clean of one repository would remove, judged strictly.
///
/// `git clean` has no `-z`, so the raw bytes are read and each line
/// has to be `Would remove <path>` whole: a skipped repository, a
/// warning or anything on stderr means the delete set isn't the one
/// this list claims. A non-UTF-8 name refuses by name rather than
/// recording a mangled spelling the recheck could never match.
fn clean_list(
    name: &str,
    checkout: &Path,
    keep_directories: &[String],
    keep_paths: &[String],
) -> R<Vec<CleanEntry>> {
    let arguments = clean_arguments(true, keep_directories, keep_paths);
    // `core.quotePath` is pinned for the dry run alone, because a
    // checkout's own config can set it and the list's spelling
    // shouldn't depend on what the old lane configured. It stays
    // out of `arguments`, so a Git refusal names the command the
    // Python edition names.
    let mut invocation: Vec<&str> = vec!["-c", "core.quotePath=true"];
    invocation.extend(arguments.iter().map(String::as_str));
    let output = git_run(checkout, &invocation, false)?;
    if output.code != 0 {
        let detail = if output.stderr.is_empty() {
            output.stdout.trim()
        } else {
            output.stderr.trim()
        };
        return refusal(format!(
            "Git refused in {}: git {}{}",
            checkout.display(),
            arguments.join(" "),
            if detail.is_empty() {
                String::new()
            } else {
                format!(": {detail}")
            }
        ));
    }
    if !output.stderr.is_empty() {
        return refusal(format!(
            "Git clean dry run in {} reported: {}",
            checkout.display(),
            output.stderr.trim().lines().next().unwrap_or_default()
        ));
    }
    let mut entries: Vec<CleanEntry> = Vec::new();
    let stdout = output
        .stdout_bytes
        .strip_suffix(b"\n")
        .unwrap_or(&output.stdout_bytes);
    if !stdout.is_empty() {
        for line in stdout.split(|byte| *byte == b'\n') {
            let Some(raw) = line
                .strip_prefix(b"Would remove ".as_slice())
                .filter(|raw| !raw.is_empty())
            else {
                return refusal(format!(
                    "Git clean dry run in {} reported an unreadable line: {}",
                    checkout.display(),
                    py_repr(&String::from_utf8_lossy(line))
                ));
            };
            let Some(bytes) = decode_clean_path(raw) else {
                return refusal(format!(
                    "Git clean dry run in {} reported an unreadable quoted path: {}",
                    checkout.display(),
                    py_repr(&String::from_utf8_lossy(raw))
                ));
            };
            let path = String::from_utf8(bytes).map_err(|_| {
                Fail::operator(format!(
                    "checkout {} holds a path a clean would remove that is not valid UTF-8: \
                     {}; rename it before recycling",
                    checkout.display(),
                    py_repr(&String::from_utf8_lossy(raw))
                ))
            })?;
            let directory = path.ends_with('/');
            let path = path.trim_end_matches('/').to_string();
            if path.is_empty()
                || path.starts_with('/')
                || path.contains('\0')
                || path.split('/').any(|part| matches!(part, "" | "." | ".."))
            {
                return refusal(format!(
                    "clean list of {name} is not a safe relative path: {}",
                    py_repr(&path)
                ));
            }
            entries.push(CleanEntry { path, directory });
        }
    }
    entries.sort_by(|a, b| a.path.cmp(&b.path));
    if entries.windows(2).any(|pair| pair[0].path == pair[1].path) {
        return refusal(format!("Git clean dry run in {name} named one path twice"));
    }
    Ok(entries)
}

/// Expand collapsed clean entries to every object under them,
/// without following a symlink. Anything that isn't a directory, a
/// regular file or a symlink refuses: a fifo or a socket in the
/// delete set is a live thing's endpoint, not cruft.
fn expand_clean_list(name: &str, checkout: &Path, entries: &[CleanEntry]) -> R<Vec<CleanRecord>> {
    use std::os::unix::ffi::OsStrExt as _;
    fn visit(name: &str, checkout: &Path, relative: &str, records: &mut Vec<CleanRecord>) -> R<()> {
        let path = checkout.join(relative);
        let metadata = std::fs::symlink_metadata(&path).map_err(|error| {
            Fail::operator(format!(
                "cannot inspect {relative} in {name}, which a clean would remove: {error}"
            ))
        })?;
        let kind = metadata.file_type();
        if kind.is_symlink() {
            let target = std::fs::read_link(&path).map_err(|error| {
                Fail::operator(format!(
                    "cannot read symlink {relative} in {name}, which a clean would remove: \
                     {error}"
                ))
            })?;
            let target = target.as_os_str().as_bytes();
            if target.len() as u64 != metadata.len() {
                return refusal(format!(
                    "symlink {relative} in {name} changed while its clean list was read"
                ));
            }
            records.push(CleanRecord {
                path: relative.to_string(),
                kind: "symlink".to_string(),
                bytes: target.len() as u64,
                sha256: Some(format!("{:x}", Sha256::digest(target))),
            });
        } else if kind.is_dir() {
            records.push(CleanRecord {
                path: relative.to_string(),
                kind: "directory".to_string(),
                bytes: 0,
                sha256: None,
            });
            let listing = std::fs::read_dir(&path).map_err(|error| {
                Fail::operator(format!(
                    "cannot list {relative} in {name}, which a clean would remove: {error}"
                ))
            })?;
            for entry in listing {
                let entry = entry.map_err(|error| {
                    Fail::operator(format!(
                        "cannot list {relative} in {name}, which a clean would remove: {error}"
                    ))
                })?;
                let child = entry.file_name();
                let Some(child) = child.to_str() else {
                    return refusal(format!(
                        "checkout {name} holds a path a clean would remove that is not valid \
                         UTF-8: {relative}/{}; rename it before recycling",
                        py_repr(&child.to_string_lossy())
                    ));
                };
                visit(name, checkout, &format!("{relative}/{child}"), records)?;
            }
        } else if kind.is_file() {
            let (sha256, bytes) = sha256_regular_file(&path, "recycle clean file")?;
            records.push(CleanRecord {
                path: relative.to_string(),
                kind: "file".to_string(),
                bytes,
                sha256: Some(sha256),
            });
        } else {
            return refusal(format!(
                "checkout {name} holds {relative}, which a clean would remove but which is not \
                 a directory, regular file or symlink; remove it by hand before recycling"
            ));
        }
        Ok(())
    }
    let mut records = Vec::new();
    for entry in entries {
        visit(name, checkout, &entry.path, &mut records)?;
    }
    records.sort_by(|a, b| a.path.cmp(&b.path));
    if records.windows(2).any(|pair| pair[0].path == pair[1].path) {
        return refusal(format!("the clean list of {name} names one path twice"));
    }
    Ok(records)
}

/// One repository's delete set, collapsed and expanded.
fn repository_clean_list(
    name: &str,
    checkout: &Path,
    keep_directories: &[String],
    keep_paths: &[String],
) -> R<(Vec<CleanEntry>, Vec<CleanRecord>)> {
    let entries = clean_list(name, checkout, keep_directories, keep_paths)?;
    let records = expand_clean_list(name, checkout, &entries)?;
    Ok((entries, records))
}

/// Hold one clean list to the archive inventory admission took earlier.
///
/// Admission inventories the ignored files first and reads Git's clean
/// list later, with tree and gitlink checks in between. Without this
/// pass a file created in that window would enter the journaled delete
/// set without entering the tar, and execute's recheck would approve
/// it precisely because the manifest records it. Every expanded
/// record therefore needs an explanation: a file or symlink is the
/// archived tuple exactly (kind, size and hash), or it lies inside a
/// provisioned path that still matches its recorded state, and a
/// directory is an ancestor of explained records or holds no file at
/// all. The check runs the other way too, so an archived file that
/// vanished in the window refuses rather than leaving the manifest
/// promising a tar member the tree no longer has.
fn reconcile_clean_list(
    checkout: &Value,
    checkout_path: &Path,
    repo_name: &str,
    relative: &str,
    archives: &[IgnoredFile],
    clean_files: &[CleanRecord],
) -> R<()> {
    // A new file inside a provisioned directory is covered by that
    // directory's path, so coverage alone proves nothing there. The
    // recorded state is the proof, rechecked at clean-list time.
    let mut provisioned: Vec<(String, Value)> = items(checkout, "provisioned")
        .into_iter()
        .filter(|entry| {
            relative.is_empty() || text(entry, "path").starts_with(&format!("{relative}/"))
        })
        .map(|entry| {
            let path = text(&entry, "path");
            let local = if relative.is_empty() {
                path.to_string()
            } else {
                path[relative.len() + 1..].to_string()
            };
            (local, entry)
        })
        .collect();
    provisioned.sort_by(|a, b| a.0.cmp(&b.0));
    for (_, entry) in &provisioned {
        if !provisioned_unchanged(checkout_path, entry) {
            return refusal(provisioned_changed_refusal(text(checkout, "name"), entry));
        }
    }
    let tolerated: Vec<&str> = provisioned
        .iter()
        .map(|(local, _)| local.as_str())
        .collect();
    let archived: BTreeMap<&str, (&str, u64, &str)> = archives
        .iter()
        .map(|item| {
            (
                item.path.as_str(),
                (
                    if item.link_target.is_some() {
                        "symlink"
                    } else {
                        "file"
                    },
                    item.size,
                    item.sha256.as_str(),
                ),
            )
        })
        .collect();
    let clean: BTreeSet<&str> = clean_files.iter().map(|item| item.path.as_str()).collect();
    let mut unexplained: Vec<(&str, &str)> = Vec::new();
    for item in clean_files {
        if item.kind == "directory" {
            continue;
        }
        if let Some(expected) = archived.get(item.path.as_str()) {
            if *expected
                != (
                    item.kind.as_str(),
                    item.bytes,
                    item.sha256.as_deref().unwrap_or_default(),
                )
            {
                unexplained.push((&item.path, "changed"));
            }
            continue;
        }
        if tolerated
            .iter()
            .any(|entry| path_within_relative(&item.path, entry))
        {
            continue;
        }
        unexplained.push((&item.path, "appeared"));
    }
    for path in archived.keys() {
        if !clean.contains(path) {
            unexplained.push((path, "disappeared"));
        }
    }
    // Directory records need no refusal of their own once the records
    // above pass. The expanded walk lists everything below a
    // collapsed entry, so a directory here either holds explained
    // files or holds no file at all, and an empty tree is exactly what
    // the clean may remove because nothing lives there to lose.
    if let Some((path, how)) = unexplained.into_iter().min() {
        return refusal(format!(
            "checkout {repo_name} changed while recycle admission inventoried it: {path} \
             {how}, so the clean list and the ignored-files archive don't agree. state: \
             REFUSED -- nothing changed. remedy: preserve or remove the named path, then \
             rerun recycle"
        ));
    }
    Ok(())
}

/// What an unpopulated gitlink's path holds, or `None` when it's empty.
///
/// Missing and empty-directory paths are what Git itself leaves for a
/// submodule nobody populated. Anything else -- a file, a symlink, a
/// directory with entries, a dangling `.git` -- is content status,
/// `ls-files` and a clean all fail to see, because Git treats the
/// whole gitlink as one tracked entry.
fn gitlink_content(path: &Path) -> Option<String> {
    if !path.exists() && !path.is_symlink() {
        return None;
    }
    if path.is_symlink() || !path.is_dir() {
        return Some(String::new());
    }
    let mut entries: Vec<String> = match std::fs::read_dir(path) {
        Ok(found) => found
            .filter_map(|entry| {
                entry
                    .ok()
                    .map(|e| e.file_name().to_string_lossy().into_owned())
            })
            .collect(),
        Err(_) => return Some(String::new()),
    };
    entries.sort();
    entries.into_iter().next()
}

fn refuse_unpopulated_gitlink(repo_name: &str, link_path: &str, content: &str, tail: &str) -> Fail {
    let holds = if content.is_empty() {
        link_path.to_string()
    } else {
        format!("{link_path}/{content}")
    };
    Fail::operator(format!(
        "submodule {repo_name}/{link_path} is unpopulated but its path holds {holds}; status \
         and a clean can't see inside an unpopulated gitlink, so those contents would ride \
         into the new lane unseen{tail}"
    ))
}

/// Each gitlink of one planned repository is planned, or truly empty.
///
/// Admission and the pending recheck share this. A gitlink that became
/// populated after planning carries commits nobody accounted for, and
/// one that's still unpopulated may hold only the empty directory Git
/// leaves behind.
fn assert_planned_gitlinks(
    repo_name: &str,
    repo_path: &Path,
    head: &str,
    relative: &str,
    relatives: &BTreeSet<String>,
    tail: &str,
) -> R<()> {
    for link_path in gitlinks(repo_path, head)?.keys() {
        let child = if relative.is_empty() {
            link_path.clone()
        } else {
            format!("{relative}/{link_path}")
        };
        if relatives.contains(&child) {
            continue;
        }
        let full = repo_path.join(link_path);
        if submodule_worktree_populated(&full) {
            return refusal(format!(
                "submodule {repo_name}/{link_path} is populated, but it wasn't populated when \
                 recycle planned {repo_name}; its commits and contents aren't accounted \
                 for{tail}"
            ));
        }
        if let Some(content) = gitlink_content(&full) {
            return Err(refuse_unpopulated_gitlink(
                repo_name, link_path, &content, tail,
            ));
        }
    }
    Ok(())
}

/// Every unpopulated gitlink below one repository is truly empty.
///
/// Populated children are walked by their actual heads, because after
/// the switch sharing or a hook may have populated a submodule the
/// plan didn't carry, and its own gitlinks need the same judgement.
fn assert_unpopulated_gitlinks(repo_name: &str, repo_path: &Path, tail: &str) -> R<()> {
    let head = git_head(repo_path)?;
    for link_path in gitlinks(repo_path, &head)?.keys() {
        let full = repo_path.join(link_path);
        if submodule_worktree_populated(&full) {
            assert_unpopulated_gitlinks(&format!("{repo_name}/{link_path}"), &full, tail)?;
            continue;
        }
        if let Some(content) = gitlink_content(&full) {
            return Err(refuse_unpopulated_gitlink(
                repo_name, link_path, &content, tail,
            ));
        }
    }
    Ok(())
}

fn checkout_new_branch(checkout: &Path, branch: &str, start_point: &str) -> R<()> {
    check_branch_name(checkout, branch)?;
    if branch_exists(checkout, branch)? {
        return refusal(format!("local branch already exists: {branch}"));
    }
    verify_ref(checkout, start_point, "start point")?;
    git(checkout, &["checkout", "-b", branch, start_point])?;
    git_head(checkout)?;
    Ok(())
}

fn update_submodules(checkout: &Path) {
    // No `--init`, and no fetch under the registry locks. The result is
    // ignored both times; final gitlink verification judges it.
    let _ = git_run(
        checkout,
        &["submodule", "update", "--no-fetch", "--recursive"],
        false,
    );
}

/// Populated submodule paths below one checkout, recursively, as Python's
/// `initialized_submodules` lists them. This stays local rather than
/// reusing finish's version, which unions index and `HEAD` gitlinks and
/// walks breadth-first; recycle needs the index alone, parents first,
/// because a populated submodule the branch dropped is exactly the case
/// it refuses by name.
fn initialized_submodules(checkout: &Path) -> R<Vec<String>> {
    fn visit(repository: &Path, prefix: &str, found: &mut Vec<String>) -> R<()> {
        let indexed = git(repository, &["ls-files", "--stage", "-z"])?;
        let mut relatives: Vec<String> = Vec::new();
        for record in indexed.split('\0') {
            if record.is_empty() {
                continue;
            }
            if let Some((metadata, path)) = record.split_once('\t') {
                if metadata.starts_with("160000 ") && !relatives.iter().any(|item| item == path) {
                    relatives.push(path.to_string());
                }
            }
        }
        for relative in relatives {
            let nested = repository.join(&relative);
            if nested.is_symlink() {
                return refusal(format!(
                    "nested repository path is unsafe: {}",
                    nested.display()
                ));
            }
            if !submodule_worktree_populated(&nested) {
                continue;
            }
            let display = format!("{prefix}{relative}");
            found.push(display.clone());
            visit(&nested, &format!("{display}/"), found)?;
        }
        Ok(())
    }
    let mut found = Vec::new();
    visit(checkout, "", &mut found)?;
    for path in &found {
        if path.starts_with('/') || path.split('/').any(|part| part == "..") {
            return refusal(format!(
                "Git reported an unsafe initialized submodule path: {}",
                py_repr(path)
            ));
        }
    }
    let mut seen: Vec<String> = Vec::new();
    for path in found {
        if !seen.contains(&path) {
            seen.push(path);
        }
    }
    Ok(seen)
}

fn ensure_no_symlink_components(root: &Path, path: &Path, label: &str) -> R<()> {
    let Ok(relative) = path.strip_prefix(root) else {
        return refusal(format!(
            "{label} escapes the project root: {}",
            path.display()
        ));
    };
    let mut current = root.to_path_buf();
    for part in relative.components() {
        current.push(part);
        if current.is_symlink() {
            return refusal(format!("{label} crosses a symlink: {}", current.display()));
        }
    }
    Ok(())
}

/// A local path one remote URL names, when it's plainly a path. Python
/// reads more spellings through `_remote_url_local_text`; a spelling this
/// doesn't recognise reads as a network remote and then has to match the
/// source URL exactly, which is the conservative direction.
fn local_remote_path(repository: &Path, url: &str) -> Option<PathBuf> {
    if url.contains("://") || (url.contains(':') && !url.starts_with('/') && !url.starts_with('.'))
    {
        return None;
    }
    let candidate = Path::new(url);
    Some(if candidate.is_absolute() {
        candidate.to_path_buf()
    } else {
        repository.join(candidate)
    })
}

fn same_repository_remote(left: &str, right: &str) -> bool {
    fn github(url: &str) -> Option<(String, String)> {
        let rest = [
            "https://github.com/",
            "git@github.com:",
            "ssh://git@github.com/",
        ]
        .iter()
        .find_map(|prefix| url.strip_prefix(prefix))?;
        let rest = rest.trim_end_matches('/');
        let rest = rest.strip_suffix(".git").unwrap_or(rest);
        let (owner, repo) = rest.split_once('/')?;
        if repo.contains('/') || owner.is_empty() || repo.is_empty() {
            return None;
        }
        Some((owner.to_lowercase(), repo.to_lowercase()))
    }
    left == right || (github(left).is_some() && github(left) == github(right))
}

fn repository_root(path: &Path) -> R<PathBuf> {
    let root = git(path, &["rev-parse", "--show-toplevel"])?;
    Ok(PathBuf::from(root.trim()))
}

/// Judge one populated submodule's remote against its source, following
/// Python's `_submodule_salvage_checkouts` and `_submodule_network_authority`
/// as far as recycle needs them. Only the name and path ride into the
/// plan, but the refusals are safety checks, so they aren't skipped: a
/// missing remote, a self-sourced module outside the project, a local
/// module mirror without authority, and a remote naming a different
/// repository all stop the recycle. The no-checkout source clone fallback
/// isn't ported, so that layout takes the self-sourced path here.
fn assert_submodule_authority(
    ctx: &Ctx,
    checkout: &Value,
    checkout_path: &Path,
    relative: &str,
) -> R<()> {
    let managed = checkout_path.join(relative);
    let (_, source_repository) = stored_repository_path(&ctx.cfg, text(checkout, "repository"))?;
    let source = source_repository.join(relative);
    ensure_no_symlink_components(checkout_path, &managed, "submodule checkout")?;
    ensure_no_symlink_components(&ctx.cfg.root, &source, "source submodule")?;
    let remote = ctx.cfg.default_remote.clone();
    let (_, managed_url) = remote_authority(&managed, &remote)?;
    git_head(&managed)?;
    let source_is_root = source.is_dir()
        && !source.is_symlink()
        && repository_root(&source)
            .map(|root| root == source)
            .unwrap_or(false);
    let name = format!("{}/{relative}", text(checkout, "name"));
    if !source_is_root {
        let git_directory = PathBuf::from(
            git(&managed, &["rev-parse", "--absolute-git-dir"])?
                .trim()
                .to_string(),
        );
        if git_directory.strip_prefix(&ctx.cfg.root).is_err() {
            return refusal(format!(
                "source submodule is unavailable for {name}: {}, and its own repository {} is \
                 outside the project root; preserve the slot until its remote authority can be \
                 established",
                source.display(),
                git_directory.display()
            ));
        }
        if let Some(mirror) = local_remote_path(&managed, &managed_url)
            .filter(|_| Path::new(&managed_url).is_absolute())
            .and_then(|path| path.canonicalize().ok())
            .filter(|path| path.is_dir())
        {
            let bare = git_run(&mirror, &["rev-parse", "--is-bare-repository"], false)
                .map(|output| output.stdout.trim() == "true")
                .unwrap_or(false);
            if !bare {
                return refusal(format!(
                    "source submodule is unavailable for {name}: {}. Preserve the slot until \
                     its remote authority can be established",
                    source.display()
                ));
            }
        }
        return Ok(());
    }
    let (_, source_url) = remote_authority(&source, &remote)?;
    if same_repository_remote(&source_url, &managed_url) {
        return Ok(());
    }
    // A local mirror of the source's remote also passes: the source
    // submodule's own directory or Git directory, or another local
    // repository whose remote names the same repository.
    if let Some(mirror) = local_remote_path(&managed, &managed_url)
        .filter(|_| Path::new(&managed_url).is_absolute())
        .and_then(|path| path.canonicalize().ok())
        .filter(|path| path.is_dir())
    {
        let source_git = git(&source, &["rev-parse", "--absolute-git-dir"])
            .ok()
            .map(|value| PathBuf::from(value.trim()));
        let mirror_remote = remote_authority(&mirror, &remote).map(|(_, url)| url).ok();
        if mirror == source.canonicalize().unwrap_or_else(|_| source.clone())
            || source_git
                .as_ref()
                .is_some_and(|dir| dir.canonicalize().map(|dir| dir == mirror).unwrap_or(false))
            || mirror_remote
                .as_deref()
                .is_some_and(|url| same_repository_remote(&source_url, url))
        {
            return Ok(());
        }
    }
    refusal(format!(
        "submodule {name} remote {remote} differs from its configured source: the slot's remote \
         URL {managed_url} names a different repository than the source remote {source_url}; \
         preserve the slot for inspection. Remedy: set the slot submodule's origin to the \
         .gitmodules URL (git -C {} remote set-url {remote} {source_url}), or point the mirror at \
         that repository",
        managed.display()
    ))
}

/// Populated submodule worktrees one checkout no longer lists, in walk
/// order, as Python's `_unlisted_submodule_checkouts`. Recycle only names
/// the first, but it walks the whole checkout the way Python does, caches
/// included, so the first one is the same one.
fn unlisted_submodules(ctx: &Ctx, checkout: &Value, checkout_path: &Path) -> R<Vec<String>> {
    let listed: HashSet<String> = initialized_submodules(checkout_path)?.into_iter().collect();
    let git_directory = PathBuf::from(
        git(checkout_path, &["rev-parse", "--absolute-git-dir"])?
            .trim()
            .to_string(),
    );
    let modules_root = git_directory.join("modules");
    let mut found = Vec::new();
    let mut stack = vec![checkout_path.to_path_buf()];
    while let Some(worktree) = stack.pop() {
        // `os.walk` order: a directory before its children, children in
        // listing order. The stack keeps that by pushing in reverse.
        let mut directories: Vec<PathBuf> = Vec::new();
        if let Ok(entries) = std::fs::read_dir(&worktree) {
            for entry in entries.flatten() {
                if entry.file_name() == ".git" {
                    continue;
                }
                if entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false) {
                    directories.push(entry.path());
                }
            }
        }
        for directory in directories.into_iter().rev() {
            stack.push(directory);
        }
        if worktree == checkout_path {
            continue;
        }
        let gitfile = worktree.join(".git");
        if !gitfile.is_file() {
            continue;
        }
        let Ok(target) = std::fs::read_to_string(&gitfile) else {
            continue;
        };
        let target = target.trim();
        let Some(target) = target.strip_prefix("gitdir:") else {
            continue;
        };
        let module_dir = Path::new(target.trim());
        let module_dir = if module_dir.is_absolute() {
            module_dir.to_path_buf()
        } else {
            worktree
                .join(module_dir)
                .canonicalize()
                .unwrap_or_else(|_| worktree.join(module_dir))
        };
        if !module_dir.starts_with(&modules_root) || module_dir == modules_root {
            continue;
        }
        if !submodule_worktree_populated(&worktree) {
            continue;
        }
        let Ok(relative) = worktree.strip_prefix(checkout_path) else {
            continue;
        };
        let relative = relative.to_string_lossy().replace('\\', "/");
        if listed.contains(&relative) {
            continue;
        }
        remote_authority(&worktree, &ctx.cfg.default_remote)?;
        git_head(&worktree)?;
        if module_dir.strip_prefix(&ctx.cfg.root).is_err() {
            let (_, source_repository) =
                stored_repository_path(&ctx.cfg, text(checkout, "repository"))?;
            let source = source_repository.join(&relative);
            if !(source.is_dir() && !source.is_symlink()) {
                return refusal(format!(
                    "unlisted submodule repository {} is outside the project root; preserve it",
                    module_dir.display()
                ));
            }
        }
        found.push(format!("{}/{relative}", text(checkout, "name")));
    }
    Ok(found)
}

/// Python's `_gate_admission_dir`, resolved as `scripts/gate.py` does.
fn gate_admission_dir() -> PathBuf {
    if let Some(configured) = std::env::var("GATE_ADMISSION_DIR")
        .ok()
        .filter(|v| !v.is_empty())
    {
        return PathBuf::from(configured);
    }
    let legacy = Path::new("/tmp/dev-agent-utils-gate-admission");
    if legacy.is_dir() && !legacy.is_symlink() {
        return legacy.to_path_buf();
    }
    PathBuf::from(std::env::var("HOME").unwrap_or_default())
        .join(".local/state/agent-utils/gate-admission")
}

/// Where a gate check runs, which decides only what its refusal may
/// claim. An execute refusal can't say nothing changed, because an
/// earlier run may already have cleaned part of the slot.
#[derive(Clone, Copy)]
enum GateContext {
    Admission,
    Execute,
}

/// Refuse while a gate runs, queues or waits deferred in one slot.
///
/// Recycle reads the admission tickets strictly, where clean-caches
/// keeps its forgiving scan: for a cache a missed gate costs a
/// rebuild, and here it costs whatever that gate was writing. A
/// ticket that can't be read or doesn't hold the shape gate.py
/// writes is indeterminate rather than invisible, and a live ticket
/// counts when either its recorded cwd or its pid's live cwd lies
/// in the slot, so a gate that moved since it queued still counts.
/// A dead pid is a finished gate whose ticket lingers. There is no
/// `/proc` token scan here: the census already sees any process in
/// the slot, which means a preflight -- the one mode that skips the
/// census -- relies on the tickets alone.
fn assert_no_gate(slot: &str, slot_path: &Path, context: GateContext) -> R<()> {
    assert_no_gate_at(slot, slot_path, context, &gate_admission_dir())
}

fn assert_no_gate_at(slot: &str, slot_path: &Path, context: GateContext, base: &Path) -> R<()> {
    let indeterminate = |path: &Path| {
        Fail::classed(
            match context {
                GateContext::Admission => format!(
                    "a gate admission ticket cannot be read ({}), so recycle cannot prove no \
                     gate uses slot {slot}; state: REFUSED -- nothing changed. remedy: wait \
                     for the gate to finish or clear the ticket, then rerun recycle",
                    path.display()
                ),
                GateContext::Execute => format!(
                    "a gate admission ticket cannot be read ({}), so recycle cannot prove no \
                     gate uses slot {slot}; the recycle journal is preserved and nothing was \
                     cleaned by this run. remedy: wait for the gate to finish or clear the \
                     ticket, then run 'wrkslots recover'",
                    path.display()
                ),
            },
            "busy",
        )
    };
    let resolved = slot_path
        .canonicalize()
        .unwrap_or_else(|_| slot_path.to_path_buf());
    // A ticket may spell the slot either way a process entered it.
    let containing = |cwd: &Path| {
        cwd == slot_path
            || cwd.starts_with(slot_path)
            || cwd == resolved
            || cwd.starts_with(&resolved)
    };
    for (state, folder) in [
        ("running", "runs"),
        ("queued", "queue"),
        ("deferred", "deferred"),
    ] {
        let directory = base.join(folder);
        let entries = match std::fs::read_dir(&directory) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => return Err(indeterminate(&directory)),
        };
        let mut tickets: Vec<PathBuf> = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|_| indeterminate(&directory))?;
            if entry.file_name().to_string_lossy().ends_with(".json") {
                tickets.push(entry.path());
            }
        }
        tickets.sort();
        for ticket in tickets {
            let data = std::fs::read_to_string(&ticket)
                .ok()
                .and_then(|text| serde_json::from_str::<Value>(&text).ok())
                .filter(Value::is_object)
                .ok_or_else(|| indeterminate(&ticket))?;
            let Some(pid) = data
                .get("pid")
                .and_then(Value::as_i64)
                .filter(|pid| *pid > 0)
            else {
                return Err(indeterminate(&ticket));
            };
            let recorded = match data.get("cwd") {
                None => None,
                Some(value) => Some(
                    value
                        .as_str()
                        .map(PathBuf::from)
                        .ok_or_else(|| indeterminate(&ticket))?,
                ),
            };
            if !Path::new(&format!("/proc/{pid}")).exists() {
                continue;
            }
            let live = std::fs::read_link(format!("/proc/{pid}/cwd")).ok();
            if live.is_none() && recorded.is_none() {
                return Err(indeterminate(&ticket));
            }
            if recorded.as_deref().is_some_and(containing)
                || live.as_deref().is_some_and(containing)
            {
                return Err(Fail::classed(
                    match context {
                        GateContext::Admission => format!(
                            "slot {slot} has a gate {state} (pid {pid}); recycle would clean \
                             the tree under it. state: REFUSED -- nothing changed. remedy: \
                             wait for the gate to finish, then rerun recycle"
                        ),
                        GateContext::Execute => format!(
                            "slot {slot} has a gate {state} (pid {pid}); the recycle journal is \
                             preserved and nothing was cleaned by this run. remedy: wait for \
                             the gate to finish, then run 'wrkslots recover'"
                        ),
                    },
                    "busy",
                ));
            }
        }
    }
    Ok(())
}

/// Whether the slot-root `HANDOFF.md` is the repository's own committed
/// file. A symlink never is, which is the guard Python's wrapper puts in
/// front of the Git check.
fn legacy_handoff_is_committed_project_file(slot_path: &Path) -> bool {
    let path = slot_path.join("HANDOFF.md");
    if path.is_symlink() || !path.is_file() {
        return false;
    }
    committed_project_file(&path)
}

/// Python's `_assert_no_uncommitted_handoffs`. Ignored handoffs aren't
/// visible to this pair of Git calls; admission catches those through its
/// raw ignored listing.
fn assert_no_uncommitted_handoffs(ctx: &Ctx, record: &Value, slot_path: &Path) -> R<()> {
    let legacy = slot_path.join("HANDOFF.md");
    let layout = record_layout(&ctx.cfg, record)?;
    let mut unprotected: BTreeSet<String> = BTreeSet::new();
    for checkout in items(record, "checkouts") {
        if text(&checkout, "vcs") == "eden" {
            continue;
        }
        let checkout_path = if layout == "flat" {
            slot_path.to_path_buf()
        } else {
            slot_path.join(text(&checkout, "name"))
        };
        let mut repositories = vec![(text(&checkout, "name").to_string(), checkout_path.clone())];
        for submodule in initialized_submodules(&checkout_path)? {
            repositories.push((
                format!("{}/{submodule}", text(&checkout, "name")),
                checkout_path.join(&submodule),
            ));
        }
        for (name, repository) in repositories {
            let mut pathspecs: Vec<String> =
                vec![":(glob)HANDOFF*".into(), ":(glob)**/HANDOFF*".into()];
            for pattern in cache_globs_for(&ctx.config, &name) {
                pathspecs.push(format!(":(exclude,glob){pattern}"));
                pathspecs.push(format!(":(exclude,glob){pattern}/**"));
            }
            let mut reported: Vec<String> = Vec::new();
            for base in [
                vec!["diff", "--name-only", "-z", "HEAD", "--"],
                vec!["ls-files", "--others", "--exclude-standard", "-z", "--"],
            ] {
                let mut arguments: Vec<String> = base.iter().map(|v| v.to_string()).collect();
                arguments.extend(pathspecs.iter().cloned());
                let borrowed: Vec<&str> = arguments.iter().map(String::as_str).collect();
                let output = git(&repository, &borrowed)?;
                reported.extend(
                    output
                        .split('\0')
                        .filter(|v| !v.is_empty())
                        .map(str::to_string),
                );
            }
            reported.sort();
            for relative in reported {
                let candidate = repository.join(&relative);
                if text(record, "slot_type") == "agent" && candidate == legacy {
                    continue;
                }
                if !path_within(&candidate, slot_path) {
                    return refusal(format!(
                        "Git reported handoff path outside slot {}: {}",
                        text(record, "slot"),
                        candidate.display()
                    ));
                }
                if candidate.exists() || candidate.is_symlink() {
                    unprotected.insert(
                        candidate
                            .strip_prefix(slot_path)
                            .map(|v| v.to_string_lossy().replace('\\', "/"))
                            .unwrap_or_default(),
                    );
                }
            }
        }
    }
    if !unprotected.is_empty() {
        return refusal(format!(
            "slot {} contains uncommitted handoff path(s): {}. state: REFUSED -- the slot and \
             every checkout were retained. remedy: preserve each handoff outside the checkout \
             or move its contents into the generation-bound handoff before retrying removal; \
             salvage never publishes handoffs",
            text(record, "slot"),
            unprotected.into_iter().collect::<Vec<_>>().join(", ")
        ));
    }
    Ok(())
}

/// The current handoff artifact, following Python's
/// `_resolve_handoff_artifact`: a vanished owner-authenticated sidecar
/// refuses, a legacy file that disagrees with the sidecar refuses, and a
/// committed project `HANDOFF.md` isn't a handoff at all.
fn resolve_handoff_artifact(
    ctx: &Ctx,
    record: &Value,
    slot_path: &Path,
    events: &[Value],
) -> R<Option<Value>> {
    let slot = text(record, "slot");
    let generation = integer(record, "generation");
    let sidecar = load_sidecar_artifact(&ctx.cfg, &ctx.selected, slot, slot_path, generation)?
        .map(|artifact| artifact.value);
    let published = crate::handoff_write::publication(events, slot, generation);
    if sidecar.is_none() {
        if let Some((_, _, completed)) = &published {
            let (state, remedy) = if *completed {
                ("completed", "restore the exact completed sidecar")
            } else {
                (
                    "outstanding",
                    "have the exact owner retry write-handoff or recover its authenticated temp",
                )
            };
            return refusal(format!(
                "slot {slot} has a {state} owner-authenticated handoff write intent but no \
                 canonical sidecar; preserve the slot and {remedy}"
            ));
        }
    }
    if let Some(artifact) = &sidecar {
        if text(artifact, "source") == "legacy-slot-file" {
            if let Some((_, _, completed)) = &published {
                let state = if *completed {
                    "completed"
                } else {
                    "outstanding"
                };
                return refusal(format!(
                    "slot {slot} has a {state} owner-authenticated write intent; a legacy \
                     projection cannot supersede it"
                ));
            }
        }
        assert_sidecar_publication(events, slot, generation, artifact)?;
    }
    let legacy_path = slot_path.join("HANDOFF.md");
    let legacy = if !legacy_path.exists() && !legacy_path.is_symlink() {
        None
    } else {
        let (contents, identity) = read_regular_file_identity(
            &legacy_path,
            &format!("slot {slot} HANDOFF.md"),
            1024 * 1024,
        )?;
        let contents_text = String::from_utf8(contents.clone()).map_err(|error| {
            Fail::operator(format!(
                "slot {slot} HANDOFF.md cannot be read as UTF-8: {error}"
            ))
        })?;
        if legacy_handoff_is_committed_project_file(slot_path) {
            None
        } else {
            let source_path = record_value_slot_directory(
                &ctx.cfg,
                slot,
                record
                    .get("slot_type")
                    .and_then(Value::as_str)
                    .unwrap_or("agent"),
                record,
            )?
            .join("HANDOFF.md");
            let source_path = source_path.canonicalize().unwrap_or_else(|_| {
                source_path
                    .parent()
                    .and_then(|parent| parent.canonicalize().ok())
                    .map(|parent| parent.join("HANDOFF.md"))
                    .unwrap_or(source_path)
            });
            Some(json!({
                "source": "legacy-slot-file",
                "source_path": source_path.to_string_lossy(),
                "source_identity": identity_to_obj(&identity),
                "contents_utf8": contents_text,
                "sha256": format!("{:x}", Sha256::digest(&contents)),
            }))
        }
    };
    match (sidecar, legacy) {
        (Some(sidecar), Some(legacy)) => {
            if sidecar.get("contents_utf8") != legacy.get("contents_utf8")
                || sidecar.get("sha256") != legacy.get("sha256")
            {
                return refusal(format!(
                    "slot {slot} contains an unread HANDOFF.md: its handoff sidecar disagrees \
                     with the legacy file; preserve both files and reconcile their exact contents"
                ));
            }
            if text(&sidecar, "source") == "legacy-slot-file"
                && (sidecar.get("source_path") != legacy.get("source_path")
                    || sidecar.get("source_identity") != legacy.get("source_identity"))
            {
                return refusal(format!(
                    "slot {slot} contains an unread HANDOFF.md: its legacy file identity changed \
                     even though its bytes are unchanged; preserve both files for manual \
                     recovery; published sidecars are immutable"
                ));
            }
            Ok(Some(sidecar))
        }
        (Some(sidecar), None) => Ok(Some(sidecar)),
        (None, legacy) => Ok(legacy),
    }
}

/// Python's `_assert_handoff_read`, removal wording and all, because
/// that's what a refused recycle prints there too.
fn assert_handoff_read(ctx: &Ctx, record: &Value, slot_path: &Path, events: &[Value]) -> R<()> {
    if text(record, "slot_type") != "agent" {
        return Ok(());
    }
    let slot = text(record, "slot");
    let latest = latest_handoff_read(events, record)?;
    let artifact = resolve_handoff_artifact(ctx, record, slot_path, events)?;
    let Some(artifact) = artifact else {
        if latest.is_some() && legacy_handoff_is_committed_project_file(slot_path) {
            return Ok(());
        }
        if latest.is_some()
            && matches!(
                std::fs::symlink_metadata(slot_path),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound
            )
        {
            return Ok(());
        }
        if latest.is_some() {
            return refusal(format!(
                "slot {slot} handoff artifact disappeared after it was read. state: REFUSED -- \
                 no checkout was salvaged or removed. remedy: restore the exact \
                 generation-bound sidecar or legacy HANDOFF.md"
            ));
        }
        return Ok(());
    };
    if !latest
        .as_ref()
        .is_some_and(|read| read_matches_artifact(read, &artifact))
    {
        return refusal(format!(
            "slot {slot} contains an unread HANDOFF.md or handoff sidecar. state: REFUSED -- no \
             checkout was salvaged or removed. remedy: run 'wrkslots read-handoff {slot} \
             --coordinator-authorized --coordinator-pid <current-coordinator-pid>' and read its \
             output, then retry remove"
        ));
    }
    Ok(())
}

#[derive(Clone)]
struct RepoPlan {
    name: String,
    relative: String,
    kept_caches: Vec<String>,
    kept_symlinks: Vec<(String, String)>,
    /// The delete set admission recorded. A journal plan leaves both
    /// empty, because the clean manifest beside the tars carries
    /// them and the journal is copied into every progress event.
    clean_list: Vec<CleanEntry>,
    clean_files: Vec<CleanRecord>,
}

#[derive(Clone)]
struct CheckoutPlan {
    name: String,
    old_branch: String,
    old_head: String,
    new_branch: String,
    base_ref: String,
    base_sha: String,
    repositories: Vec<RepoPlan>,
    /// When the local base ref last moved, and how long ago admission
    /// saw that. Admission fills these for the manifest; a journal
    /// doesn't carry them, because recovery acts on `base_sha` and an
    /// age recorded days earlier would only mislead.
    base_ref_updated_at: Option<String>,
    base_ref_age_seconds: Option<i64>,
}

struct IgnoredRepo {
    name: String,
    path: PathBuf,
    files: Vec<IgnoredFile>,
}

struct Plan {
    slot_path: PathBuf,
    checkouts: Vec<CheckoutPlan>,
    accounting: (i64, i64, i64),
    ignored: Vec<IgnoredRepo>,
    release: Value,
    hooks: Vec<String>,
    owner_state: String,
}

fn repo_cache_globs_configured(config: &Value) -> bool {
    config
        .get("repo_cache_globs")
        .and_then(Value::as_array)
        .is_some_and(|v| !v.is_empty())
}

/// Configured cache directories for one repository, through audit's
/// planner with no budget. A submodule gets no source repository, which
/// makes the planner prove the checkout root the way Python does.
fn cache_directories(ctx: &Ctx, path: &Path, name: &str, source: Option<&Path>) -> R<Vec<PathBuf>> {
    let mounts = read_plan_mounts();
    let mut budget = PlanBudget::unlimited();
    let (found, error) = plan_one_checkout(
        &ctx.config,
        path,
        &cache_globs_for(&ctx.config, name),
        name,
        source,
        &mut budget,
        &mounts,
    );
    match error {
        Some(error) => refusal(error),
        None => Ok(found),
    }
}

/// Python's `_cache_slot_directories` for an active slot: each checkout's
/// glob caches, its default `target` when no per-repository policy exists
/// anywhere, and marker-proven nested cargo targets below the slot root.
/// A nested target that contains a selected cache isn't taken, so the
/// glob cache survives.
fn top_cache_directories(ctx: &Ctx, record: &Value, slot_path: &Path) -> R<Vec<PathBuf>> {
    let mut registered: Vec<(PathBuf, PathBuf)> = Vec::new();
    for checkout in items(record, "checkouts") {
        let path = stored_path(&ctx.cfg, text(&checkout, "path"), "checkout path")?;
        let (_, repository) = stored_repository_path(&ctx.cfg, text(&checkout, "repository"))?;
        for cache in cache_directories(ctx, &path, text(&checkout, "name"), Some(&repository))? {
            registered.push((cache, path.clone()));
        }
    }
    let mut selected: Vec<PathBuf> = registered.iter().map(|(cache, _)| cache.clone()).collect();
    for checkout in items(record, "checkouts") {
        let path = stored_path(&ctx.cfg, text(&checkout, "path"), "checkout path")?;
        let target = path.join("target");
        let glob_covered = registered
            .iter()
            .any(|(cache, root)| *root == path && path_within(&target, cache));
        if target.is_dir()
            && !target.is_symlink()
            && !glob_covered
            && !repo_cache_globs_configured(&ctx.config)
            && !selected.iter().any(|cache| path_within(&target, cache))
        {
            selected.push(target);
        }
    }
    if slot_path.is_dir() && !slot_path.is_symlink() {
        for target in nested_cargo_targets(slot_path) {
            if selected.iter().any(|cache| path_within(&target, cache)) {
                continue;
            }
            if selected.iter().any(|cache| path_within(cache, &target)) {
                continue;
            }
            selected.push(target);
        }
    }
    Ok(selected)
}

/// Whether any ancestor of one ignored path is itself a repository
/// directory, as Python's `_ignored_ancestor_is_repository`.
fn ignored_ancestor_is_repository(checkout: &Path, relative: &str) -> bool {
    let parts: Vec<&str> = relative.split('/').collect();
    (1..parts.len()).any(|end| {
        let ancestor = checkout.join(parts[..end].join("/"));
        ancestor.join("HEAD").is_file()
            && ancestor.join("objects").is_dir()
            && ancestor.join("refs").is_dir()
    })
}

fn default_branch(
    new_agent: &str,
    slot: &str,
    generation: i64,
    checkout: &str,
    many: bool,
) -> String {
    format!(
        "{new_agent}/{slot}-g{}{}",
        generation + 1,
        if many {
            format!("-{checkout}")
        } else {
            String::new()
        }
    )
}

/// The provisioned paths one repository's status tolerates, spelled
/// relative to that repository. Admission and execute's recheck
/// share this, so the recheck judges status by the rule admission
/// admitted it under.
fn tolerated_provisioned(checkout: &Value, relative: &str) -> Vec<String> {
    items(checkout, "provisioned")
        .iter()
        .map(|entry| text(entry, "path").to_string())
        .filter(|path| relative.is_empty() || path.starts_with(&format!("{relative}/")))
        .map(|path| {
            if relative.is_empty() {
                path
            } else {
                path[relative.len() + 1..].to_string()
            }
        })
        .collect()
}

/// When the local base ref last moved, as (UTC stamp, age seconds).
///
/// The evidence is the ref's own reflog, because that's the only
/// local record of the ref moving: a packed ref shares its file's
/// mtime with every other ref, and the base commit's date says when
/// the work was made, not when this checkout learned about it. A
/// fetch that found the ref already current writes no reflog entry,
/// so the age says when the ref last moved here, not when the caller
/// last fetched.
///
/// Anything without one usable entry naming this exact base reads
/// as unknown rather than refusing, since the age only informs the
/// manifest: a bare commit or a revision expression, a tag or a
/// repository with reflogs off, a malformed last line, or a ref that
/// moved between resolving the base and reading its log.
fn base_ref_age(path: &Path, base_ref: &str, base_sha: &str) -> (Option<String>, Option<i64>) {
    let unknown = (None, None);
    let run = |args: &[&str]| git_run(path, args, false).ok().filter(|out| out.code == 0);
    let Some(symbolic) = run(&["rev-parse", "--symbolic-full-name", base_ref]) else {
        return unknown;
    };
    let Ok(full) = validate_full_ref(symbolic.stdout.trim(), "base ref") else {
        return unknown;
    };
    let (Some(shown), Some(peeled)) = (
        run(&["show-ref", "--hash", &full]),
        run(&["rev-parse", "--verify", &format!("{full}^{{commit}}")]),
    ) else {
        return unknown;
    };
    let shown = shown.stdout.trim();
    if !is_sha(shown) || peeled.stdout.trim() != base_sha {
        return unknown;
    }
    let Some(located) = run(&[
        "rev-parse",
        "--path-format=absolute",
        "--git-path",
        &format!("logs/{full}"),
    ]) else {
        return unknown;
    };
    if located.stdout.trim().is_empty() {
        return unknown;
    }
    let Ok(contents) = std::fs::read(located.stdout.trim()) else {
        return unknown;
    };
    let contents = String::from_utf8_lossy(&contents);
    let Some(line) = contents.lines().last() else {
        return unknown;
    };
    let fields: Vec<&str> = line
        .split('\t')
        .next()
        .unwrap_or_default()
        .split(' ')
        .collect();
    if fields.len() < 4 || !is_sha(fields[0]) || fields[1] != shown {
        return unknown;
    }
    let raw = fields[fields.len() - 2];
    let digits = raw.strip_prefix('-').unwrap_or(raw);
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return unknown;
    }
    let Ok(moved) = raw.parse::<i64>() else {
        return unknown;
    };
    if !(0..=253_402_300_799).contains(&moved) {
        return unknown;
    }
    let Some(stamp) = chrono::DateTime::from_timestamp(moved, 0) else {
        return unknown;
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs() as i64)
        .unwrap_or(0);
    (
        Some(stamp.format("%Y-%m-%dT%H:%M:%S+00:00").to_string()),
        Some((now - moved).max(0)),
    )
}

/// Prove a slot may be recycled, and name exactly what would move.
///
/// Finish's accounting carries the commit proof, but it can't be the
/// whole judge: it tolerates allowlisted paths whatever their state, its
/// ignored collector skips handoffs and repository contents, and the
/// caches it excludes from the archive aren't quite the directories a
/// clean can keep. Each repository therefore gets its own status,
/// handoff, repository and cache judgement below, submodules included.
/// Nothing here writes registry state or a checkout, and nothing here
/// reaches the network: the caller fetches first, so the accounting
/// classifies against the local remote-tracking refs exactly as they
/// stand and the base resolves from those same refs. Finish keeps its
/// own fetch, because a handoff is a claim about the remote now;
/// recycle only needs a base the caller chose, and the old branch
/// stays put whatever the local refs say. The manifest names the base
/// commit and when its ref last moved, so a stale base is visible
/// before anything is cleaned.
///
/// A preflight judges everything except owner death and slot use, so
/// a coordinator learns about a dirty tree or a taken branch while
/// the old lane still runs, rather than after it has exited. An
/// unbound or indeterminate owner still refuses there, because
/// stopping the lane wouldn't settle either one.
#[allow(clippy::too_many_arguments)]
fn admission(
    ctx: &Ctx,
    record: &Value,
    new_agent: &str,
    bases: &BTreeMap<String, String>,
    branches: &BTreeMap<String, String>,
    coordinator_pid: i64,
    preflight: bool,
    allowed_shell: Option<&AllowedShell>,
) -> R<Plan> {
    assert_writer_level(&ctx.config, 3, "slot recycle")?;
    assert_not_image_backed(ctx, record)?;
    let slot_path = assert_slot_contents(&ctx.cfg, record)?;
    assert_not_held(ctx, record)?;
    let slot = text(record, "slot");
    let Some(owner) = record.get("owner").and_then(identity_from_value) else {
        return Err(Fail::classed(
            format!(
                "slot {slot} has no bound owner process; recycle only replaces an owner that is \
                 provably dead. state: REFUSED -- nothing changed. remedy: adopt the slot for \
                 its lane first, or remove and recreate it"
            ),
            "owner",
        ));
    };
    let (owner_state, owner_detail) = process_state(Some(&owner));
    if owner_state != "dead" && !(preflight && owner_state == "live") {
        return Err(Fail::classed(
            format!(
                "slot {slot} owner is {owner_state}: {owner_detail}; recycle only replaces an \
                 owner that is provably dead. state: REFUSED -- nothing changed. remedy: stop \
                 the lane, then rerun recycle"
            ),
            "owner",
        ));
    }
    let events = ctx.events()?;
    // A release in effect doesn't block a recycle, because the generation
    // advances past it either way; it rides along as evidence. The
    // heartbeat TTL and the registered liveness command aren't imported
    // from removal either, since they'd make an immediate replace
    // impossible for a lane the coordinator just stopped.
    let (released, void_reason) = crate::audit_state::release_state(&ctx.cfg, record, &events)?;
    let release = released
        .as_ref()
        .map(|value| crate::audit_state::release_obj(value, void_reason.as_deref()))
        .unwrap_or(Value::Null);
    // The recorded pane shell has to be that shell, live now, in
    // every mode. The census drops its exemption silently when the
    // shell has gone, so without this proof a stale identity would
    // surface as a stranger in the slot rather than as itself.
    if let Some(shell) = allowed_shell.filter(|shell| !allowed_shell_is_live(shell)) {
        return Err(Fail::classed(
            format!(
                "the allowed pane shell (pid {}) is not the live shell generation the caller \
                 recorded; state: REFUSED -- nothing changed. remedy: capture the pane shell \
                 identity again, then rerun recycle",
                shell.pid
            ),
            "owner",
        ));
    }
    assert_no_gate(slot, &slot_path, GateContext::Admission)?;
    if !preflight {
        assert_slot_unused_exempting(&slot_path, coordinator_pid, false, allowed_shell)?;
    }
    let home = crate::reclaim_state::state_home(
        &ctx.cfg.control,
        record
            .get("slot_type")
            .and_then(Value::as_str)
            .unwrap_or("agent"),
        slot,
    );
    if (home.exists() || home.is_symlink())
        && (home.is_symlink()
            || !home.is_dir()
            || std::fs::read_dir(&home)
                .map(|mut entries| entries.next().is_some())
                .unwrap_or(true))
    {
        return refusal(format!(
            "slot {slot} still holds its old agent's private state home {}; recycle won't hand \
             that to a new agent. state: REFUSED -- nothing changed. remedy: preserve or \
             reclaim the state home first",
            home.display()
        ));
    }
    assert_record_paths(&ctx.cfg, record)?;
    let slot_path = assert_slot_contents(&ctx.cfg, record)?;
    // No refresh here, where finish asks for one: the caller fetches
    // first, and the no-network guard would refuse the fetch and its
    // ls-remote if this ever asked for one again.
    let (final_checkouts, entries, _) = gather_finish_accounting_judged(
        &ctx.cfg,
        &ctx.config,
        record,
        &slot_path,
        IgnoredMode::Archive,
        false,
    )?;
    if let Some(nested) = entries
        .iter()
        .find(|entry| entry.checkout.contains("+nested:"))
    {
        return refusal(format!(
            "slot {slot} holds a nested linked worktree ({}); a clean would silently leave it \
             for the next agent. state: REFUSED -- nothing changed. remedy: remove the nested \
             worktree first",
            nested.checkout
        ));
    }
    let (landed, opened, unaccounted) = accounting_totals(&entries);
    if !unaccounted.is_empty() {
        let mut message = accounting_refusal(slot, &entries);
        let bad_heads: HashSet<&str> = unaccounted.iter().map(|(sha, _)| sha.as_str()).collect();
        for final_checkout in &final_checkouts {
            if bad_heads.contains(text(final_checkout, "head")) {
                let path = stored_path(&ctx.cfg, text(final_checkout, "path"), "checkout path")?;
                message.push('\n');
                message.push_str(&unpushed_refusal(
                    &path,
                    final_checkout,
                    text(final_checkout, "head"),
                )?);
            }
        }
        return refusal(format!(
            "{message}\nstate: REFUSED -- nothing changed, and recycle has no discard option. \
             Recycle judges the local remote-tracking refs and does no network of its own. \
             remedy: land or publish the named commits, fetch the recorded remote, then rerun \
             recycle"
        ));
    }
    assert_no_uncommitted_handoffs(ctx, record, &slot_path)?;
    assert_handoff_read(ctx, record, &slot_path, &events)?;
    let root_handoff = slot_path.join("HANDOFF.md");
    if (root_handoff.exists() || root_handoff.is_symlink())
        && !legacy_handoff_is_committed_project_file(&slot_path)
    {
        return refusal(format!(
            "slot {slot} still holds a slot-root HANDOFF.md; recycle won't delete it or hand it \
             to the next agent. state: REFUSED -- nothing changed. remedy: read it with \
             'wrkslots read-handoff', move it outside the slot, then rerun recycle"
        ));
    }

    // Every repository of every checkout, with the caches a clean could
    // keep. clean-caches expands the top checkouts and finds nested cargo
    // targets; a submodule needs its own glob and default-target pass,
    // because the archive collector excludes both there.
    let recorded_slot = record_value_slot_directory(
        &ctx.cfg,
        slot,
        record
            .get("slot_type")
            .and_then(Value::as_str)
            .unwrap_or("agent"),
        record,
    )?;
    let mut all_caches = top_cache_directories(ctx, record, &recorded_slot)?;
    // (checkout, path, [(name, path, relative)])
    type CheckoutRepositories = Vec<(Value, PathBuf, Vec<(String, PathBuf, String)>)>;
    let mut checkout_repositories: CheckoutRepositories = Vec::new();
    for checkout in &final_checkouts {
        let path = stored_path(&ctx.cfg, text(checkout, "path"), "checkout path")?;
        let unlisted = unlisted_submodules(ctx, checkout, &path)?;
        if let Some(first) = unlisted.first() {
            return refusal(format!(
                "checkout {} holds populated submodule {first} that its index no longer lists; \
                 a clean can't remove an embedded repository, so it would linger for the next \
                 agent. state: REFUSED -- nothing changed. remedy: preserve or remove it by \
                 hand first",
                text(checkout, "name")
            ));
        }
        let mut repositories = vec![(
            text(checkout, "name").to_string(),
            path.clone(),
            String::new(),
        )];
        for relative in initialized_submodules(&path)? {
            let submodule_path = path.join(&relative);
            if !submodule_worktree_populated(&submodule_path) {
                ctx.note(&format!(
                    "wrkslots: skipping uninitialised submodule {}/{relative}: nothing is checked out",
                    text(checkout, "name")
                ));
                continue;
            }
            assert_submodule_authority(ctx, checkout, &path, &relative)?;
            let name = format!("{}/{relative}", text(checkout, "name"));
            repositories.push((name.clone(), submodule_path.clone(), relative));
            all_caches.extend(cache_directories(ctx, &submodule_path, &name, None)?);
            let target = submodule_path.join("target");
            if !repo_cache_globs_configured(&ctx.config) && target.is_dir() && !target.is_symlink()
            {
                all_caches.push(target);
            }
        }
        checkout_repositories.push((checkout.clone(), path, repositories));
    }
    let mut candidates: Vec<PathBuf> = all_caches;
    candidates.sort_by(|a, b| {
        a.components()
            .count()
            .cmp(&b.components().count())
            .then_with(|| a.cmp(b))
    });
    candidates.dedup();
    let mut kept_directories: Vec<PathBuf> = Vec::new();
    for candidate in candidates {
        if !kept_directories
            .iter()
            .any(|parent| path_within(&candidate, parent))
        {
            kept_directories.push(candidate);
        }
    }

    let mut plans: Vec<CheckoutPlan> = Vec::new();
    let mut planned_branches: HashSet<(String, String)> = HashSet::new();
    let mut ignored: Vec<IgnoredRepo> = Vec::new();
    for (checkout, path, repositories) in &checkout_repositories {
        let name = text(checkout, "name");
        let base_ref = bases
            .get(name)
            .cloned()
            .unwrap_or_else(|| text(checkout, "landed_ref").to_string());
        let base_sha = verify_ref(path, &base_ref, &format!("base for checkout {name}"))?;
        let (base_ref_updated_at, base_ref_age_seconds) = base_ref_age(path, &base_ref, &base_sha);
        let new_branch = branches.get(name).cloned().unwrap_or_else(|| {
            default_branch(
                new_agent,
                slot,
                integer(record, "generation"),
                name,
                items(record, "checkouts").len() > 1,
            )
        });
        if !planned_branches.insert((text(checkout, "repository").to_string(), new_branch.clone()))
        {
            return refusal(format!(
                "two checkouts of {} would both take branch {new_branch}; the second checkout \
                 would fail halfway. state: REFUSED -- nothing changed. remedy: pass a distinct \
                 --branch for each checkout",
                text(checkout, "repository")
            ));
        }
        check_branch_name(path, &new_branch)?;
        if branch_exists(path, &new_branch)? {
            return refusal(format!(
                "checkout {name} already has a local branch {new_branch}; recycle starts a \
                 fresh branch and won't reuse one. state: REFUSED -- nothing changed. remedy: \
                 pass another --branch, or delete that branch once its work is accounted for"
            ));
        }
        let mut targets: BTreeMap<String, String> = BTreeMap::new();
        targets.insert(String::new(), base_sha.clone());
        let mut repository_plans: Vec<RepoPlan> = Vec::new();
        for (repo_name, repo_path, relative) in repositories {
            repository_plans.push(judge_repository(
                ctx,
                checkout,
                path,
                repositories,
                repo_name,
                repo_path,
                relative,
                &kept_directories,
                &mut targets,
                &mut ignored,
            )?);
        }
        // A moved submodule head can hide behind provisioned output in
        // the superproject's status, so compare each one with its gitlink.
        for (_, repo_path, relative) in repositories {
            for (link_path, oid) in gitlinks(repo_path, &git_head(repo_path)?)? {
                let child = if relative.is_empty() {
                    link_path.clone()
                } else {
                    format!("{relative}/{link_path}")
                };
                if let Some(populated) = repositories.iter().find(|entry| entry.2 == child) {
                    let head = git_head(&populated.1)?;
                    if head != oid {
                        return refusal(format!(
                            "submodule {} sits at {head}, not its recorded gitlink {oid}; its \
                             commits aren't accounted for. state: REFUSED -- nothing changed. \
                             remedy: land or publish that work and update the gitlink, or restore \
                             the submodule first",
                            populated.0
                        ));
                    }
                }
            }
        }
        plans.push(CheckoutPlan {
            name: name.to_string(),
            old_branch: text(checkout, "branch").to_string(),
            old_head: text(checkout, "head").to_string(),
            new_branch,
            base_ref,
            base_sha,
            repositories: repository_plans,
            base_ref_updated_at,
            base_ref_age_seconds,
        });
    }
    let total_ignored: u64 = ignored
        .iter()
        .flat_map(|repo| &repo.files)
        .map(|file| file.size)
        .sum();
    if total_ignored > IGNORED_ARCHIVE_LIMIT_BYTES {
        return refusal(format!(
            "gitignored files outside the known regenerable caches total {total_ignored} bytes, \
             above the {IGNORED_ARCHIVE_LIMIT_BYTES}-byte archive limit. state: REFUSED -- \
             nothing changed. remedy: preserve or remove the large ignored files by hand, then \
             rerun recycle"
        ));
    }
    Ok(Plan {
        slot_path,
        checkouts: plans,
        accounting: (landed as i64, opened as i64, 0),
        ignored,
        release,
        hooks: post_provision_hooks_for(&ctx.config, "agent"),
        owner_state,
    })
}

/// One repository's own judgement, and the caches and symlinks its clean
/// keeps. The allowlist is deliberately empty here: an allowlisted
/// tracked file reads as clean to finish, but a clean would still lose it.
#[allow(clippy::too_many_arguments)]
fn judge_repository(
    ctx: &Ctx,
    checkout: &Value,
    checkout_path: &Path,
    repositories: &[(String, PathBuf, String)],
    repo_name: &str,
    repo_path: &Path,
    relative: &str,
    kept_directories: &[PathBuf],
    targets: &mut BTreeMap<String, String>,
    ignored: &mut Vec<IgnoredRepo>,
) -> R<RepoPlan> {
    if !relative.is_empty() {
        let operations = operation_paths(repo_path)?;
        if let Some(first) = operations.first() {
            return refusal(format!(
                "submodule {repo_name} has an unfinished Git operation: {}",
                first.display()
            ));
        }
        assert_ordinary_index(repo_path)?;
    }
    let head = git_head(repo_path)?;
    let tolerated = tolerated_provisioned(checkout, relative);
    let status = status_outside_provisioned(
        &git_status(repo_path, &cache_globs_for(&ctx.config, repo_name), true)?,
        &tolerated,
        &[],
    );
    if let Some(first) = status
        .lines()
        .find(|line| !line.is_empty() && !line.starts_with("! "))
    {
        return refusal(format!(
            "checkout {repo_name} is dirty or has untracked files ({first}); recycle archives \
             gitignored files only. state: REFUSED -- nothing changed. remedy: commit and \
             publish intended work, or remove the named paths, then rerun recycle"
        ));
    }
    // The caches this repository's own clean keeps: the deepest
    // repository containing a directory owns it, since a superproject's
    // clean never enters a submodule.
    let deeper: Vec<&PathBuf> = repositories
        .iter()
        .filter(|(_, other, other_relative)| {
            other_relative != relative && path_within(other, repo_path)
        })
        .map(|(_, other, _)| other)
        .collect();
    let mut kept: Vec<String> = kept_directories
        .iter()
        .filter(|cache| {
            path_within(cache, repo_path)
                && cache.as_path() != repo_path
                && !deeper.iter().any(|other| path_within(cache, other))
        })
        .map(|cache| {
            cache
                .strip_prefix(repo_path)
                .map(|v| v.to_string_lossy().replace('\\', "/"))
                .unwrap_or_default()
        })
        .collect();
    kept.sort();
    for cache in &kept {
        if deeper
            .iter()
            .any(|other| path_within(other, &repo_path.join(cache)))
        {
            return refusal(format!(
                "kept cache {cache} in {repo_name} contains a submodule; recycle can't keep one \
                 inside the other"
            ));
        }
    }
    let raw = git(
        repo_path,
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
    let raw_ignored: Vec<String> = raw
        .split('\0')
        .filter(|v| !v.is_empty())
        .map(str::to_string)
        .collect();
    // An exact routed link (#3472) is a kept cache link: its store lives in
    // the build cache root, so recycle neither archives nor refuses it. The
    // clean keeps it exactly as it keeps a provisioned symlink, and the
    // journal records it among the kept symlinks.
    let routed: Vec<(String, String)> = raw_ignored
        .iter()
        .map(|name| name.trim_end_matches('/'))
        .filter(|clean| crate::routed_link::exact_routed_link(&ctx.config, repo_path, clean))
        .filter_map(|clean| {
            std::fs::read_link(repo_path.join(clean))
                .ok()
                .map(|target| (clean.to_string(), target.to_string_lossy().into_owned()))
        })
        .collect();
    for name in &raw_ignored {
        let clean = name.trim_end_matches('/');
        if clean
            .rsplit('/')
            .next()
            .unwrap_or_default()
            .starts_with("HANDOFF")
        {
            return refusal(format!(
                "checkout {repo_name} holds gitignored handoff {clean}; recycle won't archive or \
                 delete a handoff. state: REFUSED -- nothing changed. remedy: move it into the \
                 generation-bound handoff or outside the slot first"
            ));
        }
        if (name.ends_with('/') || ignored_ancestor_is_repository(repo_path, clean))
            && !kept.iter().any(|entry| path_within_relative(clean, entry))
        {
            return refusal(format!(
                "checkout {repo_name} holds an embedded or bare repository at {clean}; its \
                 commits aren't accounted for and a clean would leave or delete it unseen. \
                 state: REFUSED -- nothing changed. remedy: preserve it elsewhere first"
            ));
        }
    }
    let archives = finish_ignored_subset(
        ignored_files_outside_caches(&ctx.config, repo_name, repo_path)?,
        &tolerated,
        &[],
    );
    let archive_paths: HashSet<String> = archives.iter().map(|file| file.path.clone()).collect();
    if !archives.is_empty() {
        ignored.push(IgnoredRepo {
            name: repo_name.to_string(),
            path: repo_path.to_path_buf(),
            files: archives.clone(),
        });
    }
    let mut cargo_targets: HashMap<String, bool> = HashMap::new();
    for name in &raw_ignored {
        let clean = name.trim_end_matches('/');
        if archive_paths.contains(clean)
            || tolerated
                .iter()
                .any(|entry| path_within_relative(clean, entry))
            || kept.iter().any(|entry| path_within_relative(clean, entry))
            || routed.iter().any(|(link, _)| link == clean)
        {
            continue;
        }
        // A marker-proven cargo target the depth-bounded walk missed is
        // still a cache to keep, not cruft to lose.
        let parts: Vec<&str> = clean.split('/').collect();
        let discovered = (1..parts.len())
            .map(|end| parts[..end].join("/"))
            .find(|ancestor| is_cargo_target_dir(&repo_path.join(ancestor)));
        if let Some(discovered) = discovered {
            if ignored_path_is_cache(&ctx.config, repo_name, repo_path, clean, &mut cargo_targets) {
                kept.push(discovered);
                kept.sort();
                continue;
            }
        }
        return refusal(format!(
            "gitignored path {clean} in {repo_name} is neither archived, provisioned, nor inside \
             a kept cache directory (a cache glob or target that's a file or symlink reads this \
             way); a clean would delete it unarchived. state: REFUSED -- nothing changed. \
             remedy: preserve or remove it, or fix the cache policy, then rerun recycle"
        ));
    }
    let mut symlinks: Vec<(String, String)> = Vec::new();
    for entry in items(checkout, "provisioned") {
        if text(&entry, "kind") != "symlink" {
            continue;
        }
        let path = text(&entry, "path");
        let owner = repositories
            .iter()
            .map(|(_, _, other)| other.as_str())
            .filter(|other| other.is_empty() || path.starts_with(&format!("{other}/")))
            .max_by_key(|other| other.len())
            .unwrap_or_default();
        if owner != relative {
            continue;
        }
        let link = if relative.is_empty() {
            path
        } else {
            &path[relative.len() + 1..]
        };
        let full = repo_path.join(link);
        if !full.is_symlink() {
            return refusal(format!(
                "provisioned symlink {link} in {repo_name} is no longer a symlink; preserve the \
                 slot for inspection"
            ));
        }
        let target = std::fs::read_link(&full).map_err(|error| {
            Fail::operator(format!(
                "cannot read provisioned symlink {}: {error}",
                full.display()
            ))
        })?;
        symlinks.push((link.to_string(), target.to_string_lossy().into_owned()));
    }
    for entry in routed {
        if !symlinks.iter().any(|(link, _)| *link == entry.0) {
            symlinks.push(entry);
        }
    }
    let Some(target_commit) = targets.get(relative).cloned() else {
        return refusal(format!(
            "checkout {repo_name} has no gitlink in the recycle base of its superproject; \
             recycle can't judge where it would move. state: REFUSED -- nothing changed. \
             remedy: remove and recreate this slot"
        ));
    };
    if !commit_present(repo_path, &target_commit)? {
        // The hooks might fetch this commit later, but later is after
        // the clean. Refusing here is what lets a preflight predict it,
        // and it's the only point where the submodule set and the
        // kept-path collisions below can still be judged against an
        // untouched tree.
        return refusal(format!(
            "the recycle base of {repo_name} names submodule commit {target_commit}, which \
             isn't in that submodule's local object store; recycle does no network, so it \
             can't judge the submodule set or kept-path collisions before the clean. state: \
             REFUSED -- nothing changed. remedy: fetch the submodules first (git -C {} fetch \
             --all), then rerun recycle",
            repo_path.display()
        ));
    }
    let old_links = gitlinks(repo_path, &head)?;
    let new_links = gitlinks(repo_path, &target_commit)?;
    if old_links.keys().collect::<Vec<_>>() != new_links.keys().collect::<Vec<_>>() {
        let changed: BTreeSet<&String> = old_links
            .keys()
            .filter(|key| !new_links.contains_key(*key))
            .chain(new_links.keys().filter(|key| !old_links.contains_key(*key)))
            .collect();
        return refusal(format!(
            "the submodule set of {repo_name} changes between its head and the recycle \
             base ({}); a removed submodule would linger as an embedded repository. \
             state: REFUSED -- nothing changed. remedy: remove and recreate this slot, \
             or recycle onto a base with the same submodules",
            changed.into_iter().cloned().collect::<Vec<_>>().join(", ")
        ));
    }
    for (link_path, oid) in &new_links {
        targets.insert(
            if relative.is_empty() {
                link_path.clone()
            } else {
                format!("{relative}/{link_path}")
            },
            oid.clone(),
        );
    }
    let tracked: Vec<String> = tree_entries(repo_path, &target_commit)?
        .into_iter()
        .map(|(_, _, path)| path)
        .collect();
    for keep in kept.iter().chain(symlinks.iter().map(|(link, _)| link)) {
        if let Some(conflict) = tracked
            .iter()
            .find(|entry| path_within_relative(entry, keep) || path_within_relative(keep, entry))
        {
            return refusal(format!(
                "the recycle base of {repo_name} tracks {conflict}, which collides with \
                 kept path {keep}; the checkout would fail halfway. state: REFUSED -- \
                 nothing changed. remedy: clean that cache or choose another base"
            ));
        }
    }
    // Last, once the caches and symlinks are final and before any
    // tar is written: a file that appears during archiving must not
    // join the list unarchived and then pass its own recheck.
    let (clean_list, clean_files) = repository_clean_list(
        repo_name,
        repo_path,
        &kept,
        &symlinks
            .iter()
            .map(|(link, _)| link.clone())
            .collect::<Vec<_>>(),
    )?;
    reconcile_clean_list(
        checkout,
        checkout_path,
        repo_name,
        relative,
        &archives,
        &clean_files,
    )?;
    assert_planned_gitlinks(
        repo_name,
        repo_path,
        &head,
        relative,
        &repositories.iter().map(|entry| entry.2.clone()).collect(),
        ". state: REFUSED -- nothing changed. remedy: preserve or remove those contents, then \
         rerun recycle",
    )?;
    Ok(RepoPlan {
        name: repo_name.to_string(),
        relative: relative.to_string(),
        kept_caches: kept,
        kept_symlinks: symlinks,
        clean_list,
        clean_files,
    })
}

/// Python's `_default_salvage_archive_root`: the control directory,
/// validated as an operator-owned real directory.
fn archive_root(ctx: &Ctx) -> R<PathBuf> {
    checked_archive_root(&ctx.cfg.control).map_err(|failure| {
        Fail::operator(format!(
            "cannot use the default local salvage archive root {}: {}; pass \
             --salvage-archive-root DIR, or list the remote in salvage_push_remotes",
            ctx.cfg.control.display(),
            failure.message()
        ))
    })
}

/// One salvage root, validated as Python validates a receipt's.
fn checked_archive_root(root: &Path) -> R<PathBuf> {
    use std::os::unix::fs::MetadataExt as _;
    if !root.is_absolute() || root.components().any(|p| p.as_os_str() == "..") {
        return refusal("--salvage-archive-root must be an absolute path without '..'".to_string());
    }
    if root == Path::new("/") {
        return refusal("--salvage-archive-root must not be the filesystem root".to_string());
    }
    let mut current = PathBuf::from("/");
    for part in root.components().skip(1) {
        current.push(part);
        let metadata = std::fs::symlink_metadata(&current).map_err(|error| {
            Fail::operator(format!(
                "--salvage-archive-root must already exist as a real directory: {}: {error}",
                root.display()
            ))
        })?;
        if metadata.file_type().is_symlink() {
            return refusal(format!(
                "--salvage-archive-root crosses a symlink: {}",
                current.display()
            ));
        }
    }
    if !root.is_dir() {
        return refusal(format!(
            "--salvage-archive-root is not a directory: {}",
            root.display()
        ));
    }
    let metadata =
        std::fs::symlink_metadata(root).map_err(|error| Fail::operator(error.to_string()))?;
    if metadata.uid() != rustix::process::getuid().as_raw() || metadata.mode() & 0o022 != 0 {
        return refusal(
            "--salvage-archive-root must be owned by the current user and not group/world \
                 writable"
                .to_string(),
        );
    }
    Ok(root.to_path_buf())
}

/// One repository's recorded delete set, as the clean manifest
/// holds it.
struct CleanManifestRepo {
    name: String,
    entries: Vec<CleanEntry>,
    files: Vec<CleanRecord>,
}

fn safe_clean_path(path: &str) -> bool {
    !path.is_empty()
        && !path.starts_with('/')
        && !path.contains('\0')
        && !path.split('/').any(|part| matches!(part, "" | "." | ".."))
}

/// Read the clean manifest one journal receipt names, whole.
///
/// The receipt's digest and size bind the file, and the contents
/// still have to be this recycle's: the same machine, slot and old
/// generation, and the plan's repositories in plan order. Anything
/// else is corrupt state, not a delete set to clean against.
fn read_clean_manifest(
    receipt: &Value,
    machine: &str,
    slot: &str,
    generation: i64,
    repositories: &[String],
) -> R<Vec<CleanManifestRepo>> {
    let root = checked_archive_root(Path::new(text(receipt, "archive_root")))?;
    let (_, path) = relative_inside(&root, text(receipt, "path"), "recycle clean manifest")?;
    let metadata = std::fs::symlink_metadata(&path).map_err(|error| {
        Fail::operator(format!(
            "cannot read recycle clean manifest {}: {error}",
            path.display()
        ))
    })?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return refusal(format!(
            "recycle clean manifest is not a regular file: {}",
            path.display()
        ));
    }
    if metadata.len() > 512 * 1024 * 1024 {
        return refusal(format!(
            "recycle clean manifest exceeds the {}-byte safety bound: {}",
            512 * 1024 * 1024,
            path.display()
        ));
    }
    let contents = std::fs::read(&path).map_err(|error| {
        Fail::operator(format!(
            "cannot read recycle clean manifest {}: {error}",
            path.display()
        ))
    })?;
    if contents.len() as u64 != receipt.get("bytes").and_then(Value::as_u64).unwrap_or(0)
        || format!("{:x}", Sha256::digest(&contents)) != text(receipt, "sha256")
    {
        return refusal(format!(
            "recycle clean manifest changed after it was recorded: {}",
            path.display()
        ));
    }
    let document: Value = serde_json::from_slice(&contents).map_err(|error| {
        Fail::operator(format!("recycle clean manifest is malformed JSON: {error}"))
    })?;
    let document = as_mapping(&document, "recycle clean manifest")?.clone();
    exact_keys(
        &document,
        &[
            "generation",
            "kind",
            "machine",
            "repositories",
            "schema",
            "slot",
        ],
        &[],
        "recycle clean manifest",
    )?;
    if as_int(&document["schema"], "recycle clean manifest.schema", 0)? != 1
        || as_str(&document["kind"], "recycle clean manifest.kind")?
            != "wrkslots-recycle-clean-manifest"
        || as_str(&document["machine"], "recycle clean manifest.machine")? != machine
        || as_str(&document["slot"], "recycle clean manifest.slot")? != slot
        || as_int(
            &document["generation"],
            "recycle clean manifest.generation",
            0,
        )? != generation
    {
        return refusal(format!(
            "recycle clean manifest does not name slot {slot} generation {generation}: {}",
            path.display()
        ));
    }
    let mut found: Vec<CleanManifestRepo> = Vec::new();
    for (index, item) in as_list(
        &document["repositories"],
        "recycle clean manifest.repositories",
    )?
    .iter()
    .enumerate()
    {
        let label = format!("recycle clean manifest.repositories[{index}]");
        let repo = as_mapping(item, &label)?;
        exact_keys(repo, &["entries", "files", "name"], &[], &label)?;
        let name = as_str(&repo["name"], &format!("{label}.name"))?.to_string();
        let mut entries: Vec<CleanEntry> = Vec::new();
        for (entry_index, value) in as_list(&repo["entries"], &format!("{label}.entries"))?
            .iter()
            .enumerate()
        {
            let entry_label = format!("{label}.entries[{entry_index}]");
            let entry = as_mapping(value, &entry_label)?;
            exact_keys(entry, &["directory", "path"], &[], &entry_label)?;
            let entry_path = as_str(&entry["path"], &format!("{entry_label}.path"))?;
            let Some(directory) = entry["directory"].as_bool() else {
                return refusal(format!("{entry_label}.directory must be a boolean"));
            };
            if !safe_clean_path(entry_path) {
                return refusal(format!(
                    "{entry_label}.path is not a safe relative path: {}",
                    py_repr(entry_path)
                ));
            }
            entries.push(CleanEntry {
                path: entry_path.to_string(),
                directory,
            });
        }
        let mut files: Vec<CleanRecord> = Vec::new();
        for (file_index, value) in as_list(&repo["files"], &format!("{label}.files"))?
            .iter()
            .enumerate()
        {
            let file_label = format!("{label}.files[{file_index}]");
            let file = as_mapping(value, &file_label)?;
            exact_keys(file, &["bytes", "kind", "path", "sha256"], &[], &file_label)?;
            let file_path = as_str(&file["path"], &format!("{file_label}.path"))?;
            let kind = as_str(&file["kind"], &format!("{file_label}.kind"))?;
            let bytes = as_int(&file["bytes"], &format!("{file_label}.bytes"), 0)?;
            let sha256 = file["sha256"].as_str().map(str::to_string);
            match kind {
                "directory" => {
                    if bytes != 0 || !file["sha256"].is_null() {
                        return refusal(format!("{file_label} is not a directory record"));
                    }
                }
                "file" | "symlink" => {
                    if !sha256.as_deref().is_some_and(is_digest) {
                        return refusal(format!(
                            "{file_label} holds an invalid sha256: {}",
                            py_repr(sha256.as_deref().unwrap_or_default())
                        ));
                    }
                }
                _ => {
                    return refusal(format!(
                        "{file_label} has an unknown kind {}",
                        py_repr(kind)
                    ));
                }
            }
            if !safe_clean_path(file_path) {
                return refusal(format!(
                    "{file_label}.path is not a safe relative path: {}",
                    py_repr(file_path)
                ));
            }
            files.push(CleanRecord {
                path: file_path.to_string(),
                kind: kind.to_string(),
                bytes: bytes as u64,
                sha256,
            });
        }
        let sorted = |paths: Vec<&String>| paths.windows(2).all(|pair| pair[0] < pair[1]);
        if !sorted(entries.iter().map(|entry| &entry.path).collect()) {
            return refusal(format!("{label}.entries aren't sorted by path once each"));
        }
        if !sorted(files.iter().map(|file| &file.path).collect()) {
            return refusal(format!("{label}.files aren't sorted by path once each"));
        }
        found.push(CleanManifestRepo {
            name,
            entries,
            files,
        });
    }
    if found
        .iter()
        .map(|repo| repo.name.as_str())
        .collect::<Vec<_>>()
        != repositories.iter().map(String::as_str).collect::<Vec<_>>()
    {
        return refusal(format!(
            "recycle clean manifest does not cover the plan's repositories in order: {}",
            path.display()
        ));
    }
    if found.iter().map(|repo| repo.files.len()).sum::<usize>() as i64 != integer(receipt, "count")
    {
        return refusal(format!(
            "recycle clean manifest does not hold its recorded record count: {}",
            path.display()
        ));
    }
    Ok(found)
}

/// The clean manifest beside the tars, written even when the delete
/// set is empty, then read back and verified before the journal
/// names it. The per-object list lives here for the same reason the
/// ignored list does: the journal is copied into every progress
/// event, hooks included.
fn write_clean_manifest(root: &Path, record: &Value, plan: &Plan) -> R<Value> {
    let machine = text(record, "machine");
    let slot = text(record, "slot");
    let generation = integer(record, "generation");
    let directory = root
        .join("wrkslots-salvage")
        .join(machine)
        .join(slot)
        .join(generation.to_string());
    prepare_local_salvage_directory(root, &directory)?;
    assert_no_symlink_components(root, &directory)?;
    let repositories: Vec<&RepoPlan> = plan
        .checkouts
        .iter()
        .flat_map(|checkout| &checkout.repositories)
        .collect();
    let payload = json!({
        "schema": 1,
        "kind": "wrkslots-recycle-clean-manifest",
        "machine": machine,
        "slot": slot,
        "generation": generation,
        "repositories": repositories.iter().map(|repo| json!({
            "name": repo.name,
            "entries": repo.clean_list.iter().map(clean_entry_value).collect::<Vec<_>>(),
            "files": repo.clean_files.iter().map(clean_record_value).collect::<Vec<_>>(),
        })).collect::<Vec<_>>(),
    });
    let path = directory.join("recycle-clean-manifest.json");
    atomic_write_json(&path, &payload)?;
    let (sha256, bytes) = sha256_regular_file(&path, "recycle clean manifest")?;
    let receipt = json!({
        "archive_root": root.display().to_string(),
        "path": path.strip_prefix(root)
            .map(|value| value.to_string_lossy().replace('\\', "/"))
            .unwrap_or_default(),
        "bytes": bytes,
        "sha256": sha256,
        "count": repositories.iter().map(|repo| repo.clean_files.len()).sum::<usize>(),
    });
    let names: Vec<String> = repositories.iter().map(|repo| repo.name.clone()).collect();
    let read_back = read_clean_manifest(&receipt, machine, slot, generation, &names)?;
    if read_back
        .iter()
        .zip(&repositories)
        .any(|(found, repo)| found.entries != repo.clean_list || found.files != repo.clean_files)
    {
        return refusal(format!(
            "recycle clean manifest did not read back as written: {}",
            path.display()
        ));
    }
    Ok(receipt)
}

/// Archives before the journal: each tar is deterministic and read back,
/// so a crash here leaves nothing to recover. The per-file list always
/// lives in the manifest rather than the journal that's copied into every
/// progress event.
fn write_archives(ctx: &Ctx, record: &Value, plan: &Plan) -> R<(Vec<Value>, Value, Value)> {
    let root = archive_root(ctx)?;
    let mut ordered: Vec<&IgnoredRepo> = plan.ignored.iter().collect();
    ordered.sort_by(|a, b| a.name.cmp(&b.name));
    let mut archives = Vec::new();
    for repo in ordered {
        let context = IgnoredContext {
            machine: text(record, "machine"),
            slot: text(record, "slot"),
            generation: integer(record, "generation"),
            archive_root: &root,
        };
        let archived = archive_ignored_files(&context, &repo.name, &repo.path, &repo.files)?;
        archives.push(json!({
            "checkout": repo.name,
            "archive_root": archived.get("archive_root").cloned().unwrap_or(Value::Null),
            "path": archived.get("path").cloned().unwrap_or(Value::Null),
            "bytes": archived.get("bytes").cloned().unwrap_or(Value::Null),
            "sha256": archived.get("sha256").cloned().unwrap_or(Value::Null),
        }));
    }
    let summary = if plan.ignored.is_empty() {
        Value::Null
    } else {
        let entries: Vec<Value> = plan
            .ignored
            .iter()
            .flat_map(|repo| {
                repo.files.iter().map(move |file| {
                    json!({
                        "checkout": repo.name,
                        "path": file.path,
                        "bytes": file.size,
                        "sha256": file.sha256,
                        "disposition": "archived",
                    })
                })
            })
            .collect();
        write_ignored_manifest(
            &root,
            text(record, "machine"),
            text(record, "slot"),
            Some(integer(record, "generation")),
            "recycle",
            &entries,
        )?
    };
    let clean_manifest = write_clean_manifest(&root, record, plan)?;
    Ok((archives, summary, clean_manifest))
}

fn repositories_value(plan: &CheckoutPlan) -> Value {
    json!(plan
        .repositories
        .iter()
        .map(|repo| json!({
            "name": repo.name,
            "relative": repo.relative,
            "kept_caches": repo.kept_caches,
            "kept_symlinks": repo.kept_symlinks.iter()
                .map(|(path, target)| json!({"path": path, "target": target})).collect::<Vec<_>>(),
        }))
        .collect::<Vec<_>>())
}

/// The journal's repositories plus the recorded delete set, for the
/// command's output. The journal itself keeps the smaller shape.
fn repositories_output_value(plan: &CheckoutPlan) -> Value {
    let mut value = repositories_value(plan);
    if let Some(repositories) = value.as_array_mut() {
        for (found, repo) in repositories.iter_mut().zip(&plan.repositories) {
            found["clean_list"] = json!(repo
                .clean_list
                .iter()
                .map(clean_entry_value)
                .collect::<Vec<_>>());
            found["clean_files"] = json!(repo
                .clean_files
                .iter()
                .map(clean_record_value)
                .collect::<Vec<_>>());
        }
    }
    value
}

/// Python's `_recycle_journal_payload`. The top-level `owner` is this
/// process, never the dead agent inside `record`, because the liveness
/// classifiers read the top-level owner first.
#[allow(clippy::too_many_arguments)]
fn journal_payload(
    record: &Value,
    plan: &Plan,
    new_agent: &str,
    task: &str,
    purpose: &str,
    coordinator: &Identity,
    archives: &[Value],
    summary: &Value,
    allowed_shell: Option<&AllowedShell>,
    clean_manifest: &Value,
) -> R<Map<String, Value>> {
    let value = json!({
        "schema": 2,
        "kind": "recycle",
        "machine": text(record, "machine"),
        "slot": text(record, "slot"),
        "slot_type": "agent",
        "recorded_at": utc_now(),
        "phase": "prepared",
        "owner": identity_to_value(&read_process_identity(i64::from(std::process::id()))?),
        "coordinator": identity_to_value(coordinator),
        "coordinator_authorized": true,
        "record": record,
        "new_agent": new_agent,
        "task": task,
        "purpose": purpose,
        "checkouts": plan.checkouts.iter().map(|item| json!({
            "name": item.name,
            "old_branch": item.old_branch,
            "old_head": item.old_head,
            "new_branch": item.new_branch,
            "base_ref": item.base_ref,
            "base_sha": item.base_sha,
            "repositories": repositories_value(item),
        })).collect::<Vec<_>>(),
        "accounting": {
            "landed": plan.accounting.0, "open": plan.accounting.1,
            "unaccounted": plan.accounting.2,
        },
        "ignored_archives": archives,
        "ignored_summary": summary,
        "allowed_shell": allowed_shell.map(AllowedShell::to_value),
        "clean_manifest": clean_manifest,
        "release": plan.release,
        "post_provision_hooks": plan.hooks,
        "hook_progress": 0,
        "hook_failure": Value::Null,
        "provisioning_snapshots": [],
        "submodule_update_running": Value::Null,
        "x": {"min_wrkslots_version": RECYCLE_MIN_VERSION},
    });
    Ok(value.as_object().cloned().unwrap_or_default())
}

/// Python's `_instead_of_diagnosis`, probing with the invoking user's Git
/// configuration on purpose. The probes are local config reads, so this
/// doesn't reproduce Python's 30-second timeout.
fn instead_of_diagnosis(checkout: &Path, output: &str) -> Option<String> {
    let probe = |arguments: &[&str]| -> Option<String> {
        let mut command = Command::new("git");
        command.arg("-C").arg(checkout).args(arguments).env_clear();
        for (key, value) in std::env::vars() {
            if !key.starts_with("GIT_") || key.starts_with("GIT_CONFIG") {
                command.env(key, value);
            }
        }
        let done = command
            .env("LC_ALL", "C")
            .env("GIT_NO_LAZY_FETCH", "1")
            .env("GIT_TERMINAL_PROMPT", "0")
            .output()
            .ok()?;
        done.status
            .success()
            .then(|| String::from_utf8_lossy(&done.stdout).trim().to_string())
    };
    let raw_url = probe(&["config", "--get", "remote.origin.url"]).filter(|v| !v.is_empty())?;
    let effective = probe(&["remote", "get-url", "origin"]).filter(|v| !v.is_empty())?;
    if raw_url == effective {
        return None;
    }
    let mut rule = "an url.*.insteadOf rule".to_string();
    if let Some(listed) = probe(&[
        "config",
        "--show-origin",
        "--get-regexp",
        r"^url\..*\.insteadof$",
    ]) {
        let mut best: Option<(usize, String)> = None;
        for line in listed.lines() {
            let Some((origin, rest)) = line.split_once('\t') else {
                continue;
            };
            let Some((key, value)) = rest.split_once(' ') else {
                continue;
            };
            if value.is_empty() || !raw_url.starts_with(value) {
                continue;
            }
            if best
                .as_ref()
                .is_none_or(|(length, _)| value.len() > *length)
            {
                best = Some((
                    value.len(),
                    format!(
                        "{key} (in {})",
                        origin.strip_prefix("file:").unwrap_or(origin)
                    ),
                ));
            }
        }
        if let Some((_, found)) = best {
            rule = found;
        }
    }
    let mut causes: Vec<String> = Vec::new();
    let target = Path::new(&effective);
    let git_dir = if target.is_dir() && target.join("HEAD").is_file() {
        Some(target.to_path_buf())
    } else if target.is_dir() && target.join(".git").is_dir() {
        Some(target.join(".git"))
    } else {
        None
    };
    if let Some(dir) = &git_dir {
        let mut command = Command::new("git");
        command.arg(format!("--git-dir={}", dir.display())).args([
            "config",
            "--get",
            "core.worktree",
        ]);
        if let Ok(done) = command.output() {
            let worktree = String::from_utf8_lossy(&done.stdout).trim().to_string();
            if done.status.success() && !worktree.is_empty() && !Path::new(&worktree).exists() {
                causes.push(format!("its core.worktree {worktree} does not exist"));
            }
        }
        let commit = output
            .split(|ch: char| !ch.is_ascii_hexdigit())
            .find(|word| word.len() == 40 && is_sha(word))
            .map(str::to_string)
            .or_else(|| probe(&["rev-parse", "HEAD"]));
        if let Some(commit) = commit.filter(|v| !v.is_empty()) {
            let present = Command::new("git")
                .env("GIT_NO_LAZY_FETCH", "1")
                .arg(format!("--git-dir={}", dir.display()))
                .args(["cat-file", "-e", &format!("{commit}^{{commit}}")])
                .output()
                .map(|done| done.status.success())
                .unwrap_or(false);
            if !present {
                causes.push(format!("it lacks commit {commit}"));
            }
        }
    }
    let mut diagnosis = format!("the origin URL {raw_url} was rewritten by {rule} to {effective}");
    if !causes.is_empty() {
        diagnosis.push_str(&format!(": {}", causes.join("; ")));
    }
    Some(diagnosis)
}

fn hook_skip_reason(stderr: &str) -> Option<String> {
    for line in stderr.lines() {
        if let Some(rest) = line.strip_prefix("wrkslots-hook-skip:") {
            let reason: String = rest
                .trim()
                .chars()
                .filter(|ch| !ch.is_control())
                .take(200)
                .collect();
            return Some(if reason.is_empty() {
                "no reason given".to_string()
            } else {
                reason
            });
        }
    }
    None
}

/// Snapshot one checkout into `snapshots` and the journal, in plan
/// order, ready for the caller's next journal write.
fn record_snapshot(
    config: &Value,
    journal: &mut Map<String, Value>,
    snapshots: &mut BTreeMap<String, Value>,
    plans: &[CheckoutPlan],
    paths: &BTreeMap<String, PathBuf>,
    name: &str,
) -> R<()> {
    let Some(plan) = plans.iter().find(|entry| entry.name == name) else {
        return refusal(format!("recycle plan names no checkout {name}"));
    };
    snapshots.insert(name.to_string(), tree_snapshot(config, &paths[name], plan)?);
    journal.insert(
        "provisioning_snapshots".to_string(),
        Value::Array(
            plans
                .iter()
                .filter_map(|entry| snapshots.get(&entry.name).cloned())
                .collect(),
        ),
    );
    Ok(())
}

/// The journaled post-provision hooks from `start`, as Python's
/// `_run_post_provision_hooks`. Steps are checkout-major, `running` is
/// journaled before each hook starts, and a failure journals its exact
/// status — `failed` carries a returncode and no detail, which is what
/// the recycle journal validator requires. Every finished, failed or
/// failed-to-start step snapshots its checkout just before that write,
/// so the tree and the outcome reach the journal together; a step
/// interrupted while `running` gets no snapshot, because nobody knows
/// how far it got.
#[allow(clippy::too_many_arguments)]
fn run_hooks(
    ctx: &Ctx,
    created: &[Value],
    journal: &mut Map<String, Value>,
    start: i64,
    snapshots: &mut BTreeMap<String, Value>,
    plans: &[CheckoutPlan],
    paths: &BTreeMap<String, PathBuf>,
) -> R<()> {
    let slot_type = journal
        .get("slot_type")
        .and_then(Value::as_str)
        .unwrap_or("agent")
        .to_string();
    let hooks: Vec<String> = journal
        .get("post_provision_hooks")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_else(|| post_provision_hooks_for(&ctx.config, &slot_type));
    let total = (created.len() * hooks.len()) as i64;
    if start < 0 || start > total {
        return refusal("create journal hook progress is out of range".to_string());
    }
    for step in start..total {
        let checkout = &created[(step as usize) / hooks.len()];
        let hook_index = (step as usize) % hooks.len();
        let command_text = &hooks[hook_index];
        let name = text(checkout, "name");
        let path = stored_path(&ctx.cfg, text(checkout, "path"), "hook checkout path")?;
        if text(checkout, "vcs") == "eden" || !path.join(".git").exists() {
            ctx.note(&format!(
                "post-provision hook {}/{total} checkout={name}: skipped (no Git working tree at {})",
                step + 1,
                path.display()
            ));
            journal.insert("hook_progress".to_string(), json!(step + 1));
            journal.insert("hook_failure".to_string(), Value::Null);
            record_snapshot(&ctx.config, journal, snapshots, plans, paths, name)?;
            ctx.write_journal(journal)?;
            continue;
        }
        let mut attempt = json!({
            "checkout": name, "hook_index": hook_index,
            "command": command_text, "status": "running",
        });
        journal.insert("hook_failure".to_string(), attempt.clone());
        ctx.write_journal(journal)?;
        interrupt_for_test("during-post-provision-hook");
        let cleared = [
            "GIT_DIR",
            "GIT_WORK_TREE",
            "GIT_INDEX_FILE",
            "GIT_COMMON_DIR",
            "GIT_OBJECT_DIRECTORY",
            "GIT_ALTERNATE_OBJECT_DIRECTORIES",
            "GIT_NAMESPACE",
            "GIT_PREFIX",
        ];
        let slot_name = if ctx.cfg.layout == "nested" {
            path.parent()
                .and_then(|p| p.file_name())
                .map(|v| v.to_string_lossy().into_owned())
        } else {
            path.file_name().map(|v| v.to_string_lossy().into_owned())
        }
        .unwrap_or_default();
        ctx.note(&format!(
            "post-provision hook {}/{total} checkout={name}: {command_text}",
            step + 1
        ));
        // `with-proxy` when the host installs it, without a direct retry.
        let wrapper = std::env::var("PATH")
            .unwrap_or_default()
            .split(':')
            .find_map(|dir| {
                let candidate = Path::new(dir).join("with-proxy");
                (candidate.is_file()).then_some(candidate)
            });
        let mut command = match &wrapper {
            Some(wrapper) => {
                let mut command = Command::new(wrapper);
                command.arg("/bin/sh");
                command
            }
            None => Command::new("/bin/sh"),
        };
        command
            .args(["-c", command_text])
            .current_dir(&path)
            .env_clear();
        for (key, value) in std::env::vars() {
            if !cleared.contains(&key.as_str()) {
                command.env(key, value);
            }
        }
        command
            .env("WRKSLOTS_PROJECT_ROOT", &ctx.cfg.root)
            .env("WRKSLOTS_SLOT", &slot_name)
            .env("WRKSLOTS_CHECKOUT", &path)
            .env("WRKSLOTS_CHECKOUT_NAME", name)
            .env("WRKSLOTS_SLOT_TYPE", &slot_type);
        let completed = match command.output() {
            Ok(done) => done,
            Err(error) => {
                attempt["status"] = json!("failed-to-start");
                attempt["detail"] = json!(error.to_string());
                journal.insert("hook_failure".to_string(), attempt);
                record_snapshot(&ctx.config, journal, snapshots, plans, paths, name)?;
                ctx.write_journal(journal)?;
                return refusal(format!(
                    "post-provision hook {} for checkout {name} could not start: {error}; slot \
                     was left for inspection with journal {}. Fix the cause and run 'wrkslots \
                     recover'",
                    hook_index + 1,
                    ctx.journal_path().display()
                ));
            }
        };
        use std::os::unix::process::ExitStatusExt as _;
        let returncode = completed
            .status
            .code()
            .map(i64::from)
            .unwrap_or_else(|| -i64::from(completed.status.signal().unwrap_or(0)));
        let stdout = String::from_utf8_lossy(&completed.stdout).into_owned();
        let stderr = String::from_utf8_lossy(&completed.stderr).into_owned();
        if returncode != 0 {
            attempt["status"] = json!("failed");
            attempt["returncode"] = json!(returncode);
            journal.insert("hook_failure".to_string(), attempt);
            record_snapshot(&ctx.config, journal, snapshots, plans, paths, name)?;
            ctx.write_journal(journal)?;
            if !stdout.is_empty() {
                ctx.note("post-provision hook stdout:");
                ctx.note(&stdout);
            }
            if !stderr.is_empty() {
                ctx.note("post-provision hook stderr:");
                ctx.note(&stderr);
            }
            let diagnosis = instead_of_diagnosis(&path, &format!("{stderr}\n{stdout}"));
            return refusal(format!(
                "post-provision hook {} for checkout {name} failed with rc {returncode}; slot was \
                 left for inspection with journal {}. Fix the cause and run 'wrkslots recover'{}",
                hook_index + 1,
                ctx.journal_path().display(),
                diagnosis
                    .map(|text| format!("; {text}"))
                    .unwrap_or_default()
            ));
        }
        if let Some(reason) = hook_skip_reason(&stderr) {
            ctx.note(&format!(
                "post-provision hook {}/{total} checkout={name}: skipped ({reason})",
                step + 1
            ));
        }
        journal.insert("hook_progress".to_string(), json!(step + 1));
        journal.insert("hook_failure".to_string(), Value::Null);
        record_snapshot(&ctx.config, journal, snapshots, plans, paths, name)?;
        ctx.write_journal(journal)?;
    }
    Ok(())
}

struct Inputs {
    record: Value,
    coordinator: Value,
    new_agent: String,
    task: String,
    purpose: String,
    checkouts: Vec<CheckoutPlan>,
    accounting: (i64, i64, i64),
    archives: Vec<Value>,
    summary: Value,
    allowed_shell: Option<AllowedShell>,
    clean_manifest: Value,
    phase: String,
    release: Value,
    hook_progress: i64,
    hook_count: i64,
    hook_failure_status: Option<String>,
    /// Checkout name to its journaled tree snapshot, rebuilt by the
    /// journal validator so recovery compares understood fields alone.
    snapshots: BTreeMap<String, Value>,
    /// The checkout whose final submodule update was running.
    submodule_update_running: Option<String>,
    final_record: Option<Value>,
}

/// One validated recycle journal, parsed whole. The journal slice owns
/// the checking, in Python's order; this only reads the fields back out.
fn journal_inputs(journal: &Map<String, Value>) -> R<Inputs> {
    validate_recycle_journal(journal)?;
    let value = Value::Object(journal.clone());
    let checkouts = items(&value, "checkouts")
        .iter()
        .map(|item| CheckoutPlan {
            name: text(item, "name").to_string(),
            old_branch: text(item, "old_branch").to_string(),
            old_head: text(item, "old_head").to_string(),
            new_branch: text(item, "new_branch").to_string(),
            base_ref: text(item, "base_ref").to_string(),
            base_sha: text(item, "base_sha").to_string(),
            repositories: items(item, "repositories")
                .iter()
                .map(|repo| RepoPlan {
                    name: text(repo, "name").to_string(),
                    relative: text(repo, "relative").to_string(),
                    kept_caches: items(repo, "kept_caches")
                        .iter()
                        .filter_map(|v| v.as_str().map(str::to_string))
                        .collect(),
                    kept_symlinks: items(repo, "kept_symlinks")
                        .iter()
                        .map(|link| {
                            (
                                text(link, "path").to_string(),
                                text(link, "target").to_string(),
                            )
                        })
                        .collect(),
                    clean_list: Vec::new(),
                    clean_files: Vec::new(),
                })
                .collect(),
            base_ref_updated_at: None,
            base_ref_age_seconds: None,
        })
        .collect();
    let accounting = value.get("accounting").cloned().unwrap_or(Value::Null);
    Ok(Inputs {
        record: normalized_record(
            value.get("record").unwrap_or(&Value::Null),
            "recycle journal.record",
        )?,
        coordinator: value.get("coordinator").cloned().unwrap_or(Value::Null),
        new_agent: text(&value, "new_agent").to_string(),
        task: text(&value, "task").to_string(),
        purpose: text(&value, "purpose").to_string(),
        checkouts,
        accounting: (
            integer(&accounting, "landed"),
            integer(&accounting, "open"),
            integer(&accounting, "unaccounted"),
        ),
        archives: items(&value, "ignored_archives"),
        summary: value.get("ignored_summary").cloned().unwrap_or(Value::Null),
        allowed_shell: allowed_shell_from_journal(
            value.get("allowed_shell").unwrap_or(&Value::Null),
        )?,
        clean_manifest: value.get("clean_manifest").cloned().unwrap_or(Value::Null),
        phase: text(&value, "phase").to_string(),
        release: value.get("release").cloned().unwrap_or(Value::Null),
        hook_progress: integer(&value, "hook_progress"),
        hook_count: items(&value, "post_provision_hooks").len() as i64,
        hook_failure_status: value
            .get("hook_failure")
            .and_then(|v| v.get("status"))
            .and_then(Value::as_str)
            .map(str::to_string),
        snapshots: items(&value, "provisioning_snapshots")
            .iter()
            .enumerate()
            .map(|(index, item)| {
                let snapshot = recycle_snapshot_from_obj(
                    item,
                    &format!("recycle journal.provisioning_snapshots[{index}]"),
                )?;
                Ok((text(&snapshot, "checkout").to_string(), snapshot))
            })
            .collect::<R<BTreeMap<_, _>>>()?,
        submodule_update_running: value
            .get("submodule_update_running")
            .and_then(Value::as_str)
            .map(str::to_string),
        final_record: match journal.get("final_record") {
            Some(final_record) => Some(normalized_record(
                final_record,
                "recycle journal.final_record",
            )?),
            None => None,
        },
    })
}

/// Hash a stable regular file without following a replacement symlink,
/// as Python's `_sha256_regular_file`.
fn sha256_regular_file(path: &Path, label: &str) -> R<(String, u64)> {
    use std::io::Read as _;
    use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _};
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc_o_nofollow())
        .open(path)
        .map_err(|error| {
            Fail::operator(format!("cannot open {label} {}: {error}", path.display()))
        })?;
    let before = file.metadata().map_err(|e| Fail::operator(e.to_string()))?;
    if !before.is_file() {
        return refusal(format!("{label} is not a regular file: {}", path.display()));
    }
    let mut digest = Sha256::new();
    let mut size: u64 = 0;
    let mut buffer = [0_u8; 1024 * 1024];
    loop {
        let read = file.read(&mut buffer).map_err(|error| {
            Fail::operator(format!("cannot read {label} {}: {error}", path.display()))
        })?;
        if read == 0 {
            break;
        }
        digest.update(&buffer[..read]);
        size += read as u64;
    }
    let after = file.metadata().map_err(|e| Fail::operator(e.to_string()))?;
    let path_after = std::fs::symlink_metadata(path).map_err(|error| {
        Fail::operator(format!("cannot read {label} {}: {error}", path.display()))
    })?;
    let stable = |a: &std::fs::Metadata, b: &std::fs::Metadata| {
        a.dev() == b.dev()
            && a.ino() == b.ino()
            && a.mode() == b.mode()
            && a.len() == b.len()
            && a.mtime() == b.mtime()
            && a.ctime() == b.ctime()
            && a.mtime_nsec() == b.mtime_nsec()
            && a.ctime_nsec() == b.ctime_nsec()
    };
    if !stable(&before, &after) || !stable(&after, &path_after) {
        return refusal(format!(
            "{label} changed while it was read: {}",
            path.display()
        ));
    }
    if size != after.len() {
        return refusal(format!(
            "{label} size changed while it was read: {}",
            path.display()
        ));
    }
    Ok((format!("{:x}", digest.finalize()), size))
}

fn libc_o_nofollow() -> i32 {
    rustix::fs::OFlags::NOFOLLOW.bits() as i32
}

/// Read the manifest and every tar receipt back before a clean relies on
/// them. The shared manifest reader carries no label, so its own refusals
/// don't say "recycle ignored manifest".
fn verify_archives(inputs: &Inputs) -> R<()> {
    if !inputs.summary.is_null() {
        read_ignored_manifest(&inputs.summary, true)?;
    }
    for archive in &inputs.archives {
        let (_, path) = relative_inside(
            Path::new(text(archive, "archive_root")),
            text(archive, "path"),
            "recycle ignored archive",
        )?;
        let (digest, size) = sha256_regular_file(&path, "recycle ignored archive")?;
        if digest != text(archive, "sha256")
            || size != archive.get("bytes").and_then(Value::as_u64).unwrap_or(0)
        {
            return refusal(format!(
                "ignored-files archive for {} no longer matches its receipt: {}; the recycle \
                 journal is preserved and no checkout was cleaned by this run",
                text(archive, "checkout"),
                path.display()
            ));
        }
    }
    Ok(())
}

/// What provisioning made, minus everything a kept cache explains. An
/// unfiltered snapshot would record a kept `target` as provisioned output,
/// and the next finish would refuse it as changed; an entry that's an
/// ancestor of a cache goes too, because recording it would fingerprint
/// the cache inside it.
fn snapshot_recycled_provisioned(
    config: &Value,
    path: &Path,
    plan: &CheckoutPlan,
) -> R<Vec<Value>> {
    let caches: Vec<String> = plan
        .repositories
        .iter()
        .flat_map(|repo| {
            repo.kept_caches.iter().map(move |cache| {
                if repo.relative.is_empty() {
                    cache.clone()
                } else {
                    format!("{}/{cache}", repo.relative)
                }
            })
        })
        .collect();
    // Finish's snapshot walks its own broader submodule set; this one
    // uses the index-only list Python uses, with the same status lines.
    let mut roots = vec![(String::new(), path.to_path_buf())];
    for submodule in initialized_submodules(path)? {
        roots.push((submodule.clone(), path.join(&submodule)));
    }
    let mut entries: Vec<Value> = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    for (prefix, root) in roots {
        for line in git_status(&root, &[], true)?.lines() {
            if !line.starts_with("? ") && !line.starts_with("! ") {
                continue;
            }
            let Some(found) = status_line_path(line).filter(|v| !v.is_empty()) else {
                continue;
            };
            let relative = if prefix.is_empty() {
                found
            } else {
                format!("{prefix}/{found}")
            };
            let relative = relative.trim_end_matches('/').to_string();
            if seen.contains(&relative) {
                continue;
            }
            if let Ok(entry) = describe_provisioned(path, &relative) {
                seen.push(relative);
                entries.push(entry);
            }
        }
    }
    entries.sort_by(|a, b| text(a, "path").cmp(text(b, "path")));
    Ok(entries
        .into_iter()
        .filter(|entry| {
            let root = path;
            let path = text(entry, "path");
            // A routed link (#3472) is a kept cache link, never provisioned
            // output: recording it would make the next finish refuse a
            // `cargo clean`, which removes the link until the next build. Only an
            // EXACT link: a foreign link a hook made is provisioned output and
            // stays recorded.
            if text(entry, "kind") == "symlink"
                && crate::routed_link::exact_routed_link(config, root, path)
            {
                return false;
            }
            !caches
                .iter()
                .any(|cache| path_within_relative(path, cache) || path_within_relative(cache, path))
        })
        .collect())
}

fn describe_snapshot_path(name: &str, base: &Path, relative: &str) -> R<Value> {
    let entry = describe_provisioned(base, relative).map_err(|error| {
        Fail::operator(format!(
            "cannot inspect {relative} in {name} for its provisioning snapshot: {error}"
        ))
    })?;
    if entry.get("sha256").and_then(Value::as_str) == Some("other") {
        return refusal(format!(
            "checkout {name} holds {relative}, which is not a directory, regular file or \
             symlink; remove it by hand before recycling continues"
        ));
    }
    Ok(entry)
}

/// One switched checkout as provisioning left it, as Python's
/// `_recycle_tree_snapshot`.
///
/// This is the judgement a hook used to erase. Before a hook runs the
/// expected tree is the switch's, but a hook may write anything, so
/// each finished or failed step journals the tree it actually left in
/// the same write as its outcome, and recovery compares the whole
/// thing instead of trusting that whatever it finds is hook output.
///
/// Per repository -- the checkout and every populated submodule, the
/// ones a hook populated included -- that's the head, any unfinished
/// operation, index lines that aren't ordinary, every tracked status
/// line with a hash of what sits there now, and every untracked or
/// ignored path outside a kept cache. The untracked set is the union
/// of Git's clean entries and its status lines, because neither sees
/// the whole tree alone: status misses an empty directory and
/// collapses a cache's ignored parent over the files beside the
/// cache, while a clean silently skips an embedded repository. A
/// directory hashes its recursive manifest as a provisioned path
/// does, so a vendor tree costs one entry rather than the tens of
/// thousands an expanded clean list would copy into every event.
/// That hash has the provisioned path's own limit, though: a
/// directory past 512 files or 16 MiB carries its file count, total
/// bytes and latest mtime rather than a manifest, so an edit that
/// preserves all three won't show here.
/// Kept caches stay out, as they are before the hooks, and contents
/// inside an unpopulated gitlink aren't here either: no status line
/// names them, so that judgement runs beside this one.
fn tree_snapshot(config: &Value, path: &Path, plan: &CheckoutPlan) -> R<Value> {
    let planned: BTreeMap<&str, &RepoPlan> = plan
        .repositories
        .iter()
        .map(|repo| (repo.relative.as_str(), repo))
        .collect();
    let mut relatives: Vec<String> = vec![String::new()];
    relatives.extend(initialized_submodules(path)?);
    relatives.sort_unstable();
    relatives.dedup();
    let mut repositories: Vec<Value> = Vec::new();
    for relative in relatives {
        let repo_path = if relative.is_empty() {
            path.to_path_buf()
        } else {
            path.join(&relative)
        };
        let name = if relative.is_empty() {
            plan.name.clone()
        } else {
            format!("{}/{relative}", plan.name)
        };
        let repo = planned.get(relative.as_str());
        let kept_caches: Vec<String> = repo.map(|r| r.kept_caches.clone()).unwrap_or_default();
        let kept_links: Vec<String> = repo
            .map(|r| {
                r.kept_symlinks
                    .iter()
                    .map(|(link, _)| link.clone())
                    .collect()
            })
            .unwrap_or_default();
        let head = git_head(&repo_path)?;
        let links = gitlinks(&repo_path, &head)?;
        let status = git_status(&repo_path, &[], true)?;
        let mut tracked: Vec<Value> = Vec::new();
        let mut untracked_paths: BTreeSet<String> =
            clean_list(&name, &repo_path, &kept_caches, &kept_links)?
                .into_iter()
                .map(|entry| entry.path)
                .collect();
        for line in status.lines() {
            let Some(found) = status_line_path(line).filter(|v| !v.is_empty()) else {
                continue;
            };
            if line.starts_with("? ") || line.starts_with("! ") {
                let candidate = found.trim_end_matches('/');
                if !candidate.is_empty()
                    && !kept_caches.iter().any(|cache| {
                        path_within_relative(candidate, cache)
                            || path_within_relative(cache, candidate)
                    })
                {
                    untracked_paths.insert(candidate.to_string());
                }
                continue;
            }
            if !(line.starts_with("1 ") || line.starts_with("2 ") || line.starts_with("u ")) {
                continue;
            }
            let full = repo_path.join(&found);
            let state = if links.contains_key(&found)
                || std::fs::symlink_metadata(&full).is_err()
                || submodule_worktree_populated(&full)
            {
                Value::Null
            } else {
                describe_snapshot_path(&name, &repo_path, &found)?
            };
            tracked.push(json!({"line": line, "state": state}));
        }
        let mut operations: Vec<String> = operation_paths(&repo_path)?
            .iter()
            .filter_map(|item| item.file_name().map(|v| v.to_string_lossy().into_owned()))
            .collect();
        operations.sort_unstable();
        repositories.push(json!({
            "relative": relative,
            "head": head,
            "operations": operations,
            "index_flags": git(&repo_path, &["ls-files", "-v"])?
                .lines()
                .filter(|line| !line.is_empty() && !line.starts_with("H "))
                .collect::<Vec<_>>(),
            "tracked": tracked,
            "untracked": untracked_paths
                .iter()
                .map(|candidate| describe_snapshot_path(&name, &repo_path, candidate))
                .collect::<R<Vec<_>>>()?,
        }));
    }
    Ok(json!({
        "checkout": plan.name,
        "provisioned": snapshot_recycled_provisioned(config, path, plan)?,
        "repositories": repositories,
    }))
}

/// The first place, by path, where a tree left its journaled snapshot.
///
/// Final verification takes the snapshot whole. A resume -- the
/// judgement before anything provisions again, while no final row
/// exists -- accepts the differences provisioning itself will
/// settle, and only those. A journaled tracked change that's gone
/// is the operator's restore, which final verification asked for
/// when a hook rewrote a lockfile; clean is the one tracked state
/// recycle may publish, and the index lines beside it still refuse
/// a change hidden with skip-worktree. The checkout whose final
/// submodule update was running may also hold that update's own
/// work: submodule heads and tracked state inside a submodule or
/// on a gitlink, which the rerun update and final verification hold
/// to the gitlinks and a clean tree, and untracked or provisioned
/// paths inside a submodule that disappeared, as an ignored file
/// does when the commit checking out tracks it. Work that arrived
/// still refuses, because nothing here accepts a path that appeared
/// or changed outside those tracked lines.
fn snapshot_difference(
    expected: &Value,
    current: &Value,
    resume: bool,
    submodule_update_running: bool,
) -> Option<String> {
    let mut found: Vec<(String, String)> = Vec::new();
    fn compare_paths(
        found: &mut Vec<(String, String)>,
        prefix: &str,
        before: &[Value],
        after: &[Value],
        accept_disappeared: &dyn Fn(&str) -> bool,
    ) {
        let old: BTreeMap<&str, &Value> = before
            .iter()
            .map(|item| (text(item, "path"), item))
            .collect();
        let new: BTreeMap<&str, &Value> = after
            .iter()
            .map(|item| (text(item, "path"), item))
            .collect();
        for candidate in old.keys().chain(new.keys()).collect::<BTreeSet<_>>() {
            let shown = if prefix.is_empty() {
                (*candidate).to_string()
            } else {
                format!("{prefix}/{candidate}")
            };
            match (old.get(candidate), new.get(candidate)) {
                (None, Some(_)) => found.push((shown.clone(), format!("{shown} appeared"))),
                (Some(_), None) if !accept_disappeared(candidate) => {
                    found.push((shown.clone(), format!("{shown} disappeared")));
                }
                (Some(before), Some(after)) if before != after => {
                    found.push((shown.clone(), format!("{shown} changed")));
                }
                _ => {}
            }
        }
    }
    let expected_repos = items(expected, "repositories");
    let current_repos = items(current, "repositories");
    let old_repos: BTreeMap<&str, &Value> = expected_repos
        .iter()
        .map(|item| (text(item, "relative"), item))
        .collect();
    let new_repos: BTreeMap<&str, &Value> = current_repos
        .iter()
        .map(|item| (text(item, "relative"), item))
        .collect();
    compare_paths(
        &mut found,
        "",
        &items(expected, "provisioned"),
        &items(current, "provisioned"),
        &|candidate| {
            submodule_update_running
                && old_repos.keys().any(|relative| {
                    !relative.is_empty() && path_within_relative(candidate, relative)
                })
        },
    );
    for relative in old_repos
        .keys()
        .chain(new_repos.keys())
        .collect::<BTreeSet<_>>()
    {
        let shown_repo = if relative.is_empty() {
            "the checkout"
        } else {
            relative
        };
        let (Some(before), Some(after)) = (old_repos.get(relative), new_repos.get(relative)) else {
            if old_repos.contains_key(relative) {
                found.push((
                    (*relative).to_string(),
                    format!("repository {shown_repo} disappeared"),
                ));
            } else {
                found.push((
                    (*relative).to_string(),
                    format!("repository {shown_repo} appeared"),
                ));
            }
            continue;
        };
        if before["head"] != after["head"] && !(submodule_update_running && !relative.is_empty()) {
            found.push((
                (*relative).to_string(),
                format!(
                    "{shown_repo} sits at {}, not its journaled {}",
                    text(after, "head"),
                    text(before, "head")
                ),
            ));
        }
        for (field, noun) in [
            ("operations", "Git operation"),
            ("index_flags", "index line"),
        ] {
            let lines = |repo: &Value| -> BTreeSet<String> {
                items(repo, field)
                    .iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect()
            };
            let (old_lines, new_lines) = (lines(before), lines(after));
            for line in new_lines.difference(&old_lines) {
                found.push((
                    (*relative).to_string(),
                    format!("{noun} {line} appeared in {shown_repo}"),
                ));
            }
            for line in old_lines.difference(&new_lines) {
                found.push((
                    (*relative).to_string(),
                    format!("{noun} {line} disappeared in {shown_repo}"),
                ));
            }
        }
        let tracked_by_path = |repo: &Value| -> BTreeMap<String, Vec<Value>> {
            let mut grouped: BTreeMap<String, Vec<Value>> = BTreeMap::new();
            for item in items(repo, "tracked") {
                grouped
                    .entry(status_line_path(text(&item, "line")).unwrap_or_default())
                    .or_default()
                    .push(item);
            }
            grouped
        };
        let (old_tracked, new_tracked) = (tracked_by_path(before), tracked_by_path(after));
        // Porcelain v2 names the submodule state third, on an
        // ordinary, renamed or unmerged line alike.
        let gitlink = |items: Option<&Vec<Value>>| {
            items.is_some_and(|items| {
                items.iter().any(|item| {
                    text(item, "line")
                        .split(' ')
                        .nth(2)
                        .is_some_and(|field| field.starts_with('S'))
                })
            })
        };
        for candidate in old_tracked
            .keys()
            .chain(new_tracked.keys())
            .collect::<BTreeSet<_>>()
        {
            let shown = if relative.is_empty() {
                candidate.clone()
            } else {
                format!("{relative}/{candidate}")
            };
            if submodule_update_running
                && (!relative.is_empty()
                    || gitlink(old_tracked.get(candidate))
                    || gitlink(new_tracked.get(candidate)))
            {
                continue;
            }
            match (old_tracked.get(candidate), new_tracked.get(candidate)) {
                (None, Some(_)) => {
                    found.push((shown.clone(), format!("{shown} has a tracked change")));
                }
                (Some(_), None) if !resume => found.push((
                    shown.clone(),
                    format!("{shown} lost its journaled tracked change"),
                )),
                (Some(before), Some(after)) if before != after => {
                    found.push((shown.clone(), format!("{shown} tracked state changed")));
                }
                _ => {}
            }
        }
        compare_paths(
            &mut found,
            relative,
            &items(before, "untracked"),
            &items(after, "untracked"),
            &|_| submodule_update_running && !relative.is_empty(),
        );
    }
    found.into_iter().min().map(|(_, detail)| detail)
}

/// Hold one checkout to its journaled snapshot, touching nothing.
fn assert_snapshot(
    config: &Value,
    path: &Path,
    plan: &CheckoutPlan,
    expected: &Value,
    resume: bool,
    submodule_update_running: bool,
) -> R<Value> {
    assert_unpopulated_gitlinks(
        &plan.name,
        path,
        "; the recycle journal is preserved. remedy: preserve or remove those contents, \
         then run 'wrkslots recover'",
    )?;
    for repo in &plan.repositories {
        let repo_path = if repo.relative.is_empty() {
            path.to_path_buf()
        } else {
            path.join(&repo.relative)
        };
        if !repo.relative.is_empty() && !submodule_worktree_populated(&repo_path) {
            return refusal(format!(
                "submodule {} is no longer populated after its provisioning was journaled; the \
                 recycle journal is preserved and nothing was cleaned or provisioned by this run",
                repo.name
            ));
        }
        assert_kept_paths(repo, &repo_path)?;
    }
    let current = tree_snapshot(config, path, plan)?;
    if let Some(difference) =
        snapshot_difference(expected, &current, resume, submodule_update_running)
    {
        return refusal(format!(
            "checkout {} changed after its provisioning was journaled: {difference}; recovery \
             won't snapshot or publish work it didn't provision; the recycle journal is \
             preserved and nothing was cleaned or provisioned by this run. remedy: preserve or \
             remove the named path, or restore it exactly, then run 'wrkslots recover'",
            plan.name
        ));
    }
    Ok(current)
}

/// The journaled tree, clean of tracked changes, submodules on gitlinks.
///
/// The snapshot comes first, so a file that arrived after the hooks
/// finished -- after the final row reached the journal, or after
/// ACTIVE itself -- refuses instead of riding in as provisioning
/// output nobody recorded. The final row's own provisioned paths get
/// compared by name too, rather than untracked status lines simply
/// being dropped. What remains is the hooks' own work: a tracked
/// change there is still not provisioning, and recycle never resets
/// one away, because the operator should see it. Contents inside an
/// unpopulated gitlink aren't in the snapshot either, since no status
/// line names them, so the snapshot judgement checks them beside it.
fn verify_recycled_checkouts(
    ctx: &Ctx,
    record: &Value,
    plans: &[CheckoutPlan],
    snapshots: &BTreeMap<String, Value>,
) -> R<()> {
    for (checkout, plan) in items(record, "checkouts").into_iter().zip(plans) {
        let path = stored_path(&ctx.cfg, text(&checkout, "path"), "checkout path")?;
        let Some(expected) = snapshots.get(text(&checkout, "name")) else {
            return refusal(format!(
                "recycle journal records no provisioning snapshot for {}",
                text(&checkout, "name")
            ));
        };
        let current = assert_snapshot(&ctx.config, &path, plan, expected, false, false)?;
        if current["provisioned"] != Value::Array(items(&checkout, "provisioned")) {
            return refusal(format!(
                "checkout {} no longer holds the provisioned paths its final row records; the \
                 recycle journal is preserved. remedy: preserve or remove the work that \
                 arrived, then run 'wrkslots recover'",
                text(&checkout, "name")
            ));
        }
        let mut repositories = vec![(
            text(&checkout, "name").to_string(),
            path.clone(),
            String::new(),
        )];
        for relative in initialized_submodules(&path)? {
            repositories.push((
                format!("{}/{relative}", text(&checkout, "name")),
                path.join(&relative),
                relative,
            ));
        }
        let mut untracked_only: HashSet<String> = HashSet::new();
        let mut ordered = repositories.clone();
        ordered.sort_by_key(|entry| std::cmp::Reverse(entry.1.components().count()));
        for (name, repo_path, relative) in &ordered {
            for (link_path, oid) in gitlinks(repo_path, &git_head(repo_path)?)? {
                let child = if relative.is_empty() {
                    link_path.clone()
                } else {
                    format!("{relative}/{link_path}")
                };
                if let Some(populated) = repositories.iter().find(|entry| entry.2 == child) {
                    let head = git_head(&populated.1)?;
                    if head != oid {
                        return refusal(format!(
                            "submodule {} sits at {head} after recycling, not its recorded \
                             gitlink {oid}; the recycle journal is preserved. remedy: fetch the \
                             missing submodule commits or fix the post-provision hooks, then run \
                             'wrkslots recover'",
                            populated.0
                        ));
                    }
                }
            }
            let status = git_status(repo_path, &cache_globs_for(&ctx.config, name), false)?;
            let lines: Vec<&str> = status
                .lines()
                .filter(|line| !line.is_empty() && !line.starts_with("? "))
                .collect();
            if lines.is_empty() {
                if !relative.is_empty() {
                    let parts: Vec<&str> = relative.split('/').collect();
                    for start in 0..parts.len() {
                        untracked_only.insert(parts[start..].join("/"));
                    }
                }
                continue;
            }
            let lines: Vec<&str> = lines
                .into_iter()
                .filter(|line| {
                    status_line_path(line).is_none_or(|path| !untracked_only.contains(&path))
                })
                .collect();
            if let Some(first) = lines.first() {
                return refusal(format!(
                    "checkout {name} is not clean after recycling ({first}); the recycle journal \
                     is preserved and nothing was reset, because a post-provision hook made this \
                     change. remedy: inspect it, restore the tracked change and fix the hook \
                     for next time, then run 'wrkslots recover', which accepts a journaled \
                     tracked change that's gone"
                ));
            }
        }
    }
    Ok(())
}

fn assert_checkout_identity_unchanged(ctx: &Ctx, checkout: &Value) -> R<()> {
    let path = stored_path(&ctx.cfg, text(checkout, "path"), "checkout path")?;
    let (_, repository) = stored_repository_path(&ctx.cfg, text(checkout, "repository"))?;
    let head = verify_existing_worktree(&repository, &path)?;
    let branch = git_branch(&path)?;
    let digest = crate::register_write::remote_url_sha256(&path, text(checkout, "remote"))?;
    if head != text(checkout, "head")
        || branch != text(checkout, "branch")
        || digest != text(checkout, "remote_url_sha256")
    {
        return refusal(format!(
            "checkout {} identity changed before state publication; preserve it for inspection",
            text(checkout, "name")
        ));
    }
    Ok(())
}

fn recycle_evidence(inputs: &Inputs, recovery_actor: Option<&Identity>) -> Value {
    let mut evidence = json!({
        "slot_type": "agent",
        "coordinator_authorized": true,
        "coordinator": inputs.coordinator,
        "previous_agent": text(&inputs.record, "agent"),
        "previous_generation": integer(&inputs.record, "generation"),
        "previous_owner": inputs.record.get("owner").cloned().unwrap_or(Value::Null),
        "previous_owner_state": "dead",
        "release": inputs.release,
        "accounting": {
            "landed": inputs.accounting.0, "open": inputs.accounting.1,
            "unaccounted": inputs.accounting.2,
        },
        "checkouts": inputs.checkouts.iter().map(|item| json!({
            "name": item.name, "old_branch": item.old_branch, "old_head": item.old_head,
            "new_branch": item.new_branch, "base_ref": item.base_ref, "base_sha": item.base_sha,
            "kept_caches": item.repositories.iter().flat_map(|repo| {
                repo.kept_caches.iter().map(move |cache| {
                    if repo.relative.is_empty() { cache.clone() }
                    else { format!("{}/{cache}", repo.relative) }
                })
            }).collect::<Vec<_>>(),
        })).collect::<Vec<_>>(),
        "ignored_archives": inputs.archives,
        "ignored_summary": inputs.summary,
    });
    if let Some(actor) = recovery_actor {
        evidence["recovery_actor"] = identity_to_value(actor);
    }
    evidence
}

/// The first path, by sorted path, where a repository's current
/// delete set differs from the recorded one, and how.
///
/// Expanded records judge first, because they hash what the
/// collapsed entries only name; the entries get their say only when
/// the records agree. At `prepared` nothing has been cleaned yet,
/// so a missing path is a change too. From `cleaning` on, the clean
/// itself may have removed part of the set, so the current set has
/// to be a subset of the recorded tuples -- and a changed file is a
/// different tuple, so it refuses under either rule.
fn clean_difference(
    recorded: &CleanManifestRepo,
    entries: &[CleanEntry],
    files: &[CleanRecord],
    exact: bool,
) -> Option<(String, &'static str)> {
    fn difference<T: PartialEq>(
        recorded: &BTreeMap<&str, &T>,
        current: &BTreeMap<&str, &T>,
        exact: bool,
    ) -> Option<(String, &'static str)> {
        let mut found: Vec<(String, &'static str)> = Vec::new();
        for (path, value) in current {
            match recorded.get(path) {
                None => found.push((path.to_string(), "appeared")),
                Some(before) if *before != *value => {
                    found.push((path.to_string(), "changed"));
                }
                Some(_) => {}
            }
        }
        if exact {
            for path in recorded.keys() {
                if !current.contains_key(path) {
                    found.push((path.to_string(), "disappeared"));
                }
            }
        }
        found.sort();
        found.into_iter().next()
    }
    let recorded_files: BTreeMap<&str, &CleanRecord> = recorded
        .files
        .iter()
        .map(|file| (file.path.as_str(), file))
        .collect();
    let current_files: BTreeMap<&str, &CleanRecord> = files
        .iter()
        .map(|file| (file.path.as_str(), file))
        .collect();
    if let Some(found) = difference(&recorded_files, &current_files, exact) {
        return Some(found);
    }
    let recorded_entries: BTreeMap<&str, &CleanEntry> = recorded
        .entries
        .iter()
        .map(|entry| (entry.path.as_str(), entry))
        .collect();
    let current_entries: BTreeMap<&str, &CleanEntry> = entries
        .iter()
        .map(|entry| (entry.path.as_str(), entry))
        .collect();
    difference(&recorded_entries, &current_entries, exact)
}

fn assert_kept_paths(repo: &RepoPlan, repo_path: &Path) -> R<()> {
    for cache in &repo.kept_caches {
        let full = repo_path.join(cache);
        if full.is_symlink() || !full.is_dir() {
            return refusal(format!(
                "kept cache {cache} in {} is no longer a real directory; the recycle journal \
                 is preserved",
                repo.name
            ));
        }
    }
    for (link, target) in &repo.kept_symlinks {
        let full = repo_path.join(link);
        let current = std::fs::read_link(&full)
            .map(|value| value.to_string_lossy().into_owned())
            .unwrap_or_default();
        if !full.is_symlink() || current != *target {
            return refusal(format!(
                "provisioned symlink {link} in {} changed; the recycle journal is preserved",
                repo.name
            ));
        }
    }
    Ok(())
}

/// Whether the standing step was running in this checkout when it stopped.
///
/// That's the one tree no snapshot can judge, since nobody knows how
/// far the hook got. Recovery has already required the operator's
/// `--retry-running-hook` by the time execute runs, so the operator
/// inspected exactly this checkout; every other one still answers to
/// its snapshot or to the switch.
fn hook_running(inputs: &Inputs, index: i64) -> bool {
    let count = inputs.hook_count;
    count != 0
        && inputs.hook_failure_status.as_deref() == Some("running")
        && inputs.hook_progress / count == index
}

/// Judge a checkout that already switched, before anything resumes.
///
/// The pending recheck only sees checkouts still on their old branch,
/// so without this pass a file left in a switched tree after a crash
/// would be snapshotted as provisioning output. Before a hook ran for
/// this checkout the expected tree is exact, though: the clean removed
/// everything except tracked files, kept caches and kept symlinks,
/// sharing may have populated a submodule at its gitlink, and the
/// best-effort submodule update may have moved a planned submodule
/// from its old gitlink to the recycle one. Each repository therefore
/// has an empty clean list under its own exemptions, no tracked change
/// outside its gitlinks, no unfinished operation, and no contents
/// inside an unpopulated gitlink.
///
/// A hook doesn't end the judgement, it moves it. Every finished or
/// failed step journaled the tree it left, so a checkout whose hooks
/// completed, and one whose hook failed and will retry on its own,
/// must still hold that tree, apart from what this resume will
/// settle itself: a journaled tracked change the operator restored,
/// and, for the checkout whose final submodule update was running,
/// that update's own work. Work that arrived in between still
/// refuses by path instead of becoming provisioning output. The one
/// hook exception is a step left running, whose effects nobody recorded:
/// recovery required `--retry-running-hook` for that checkout alone,
/// and it keeps the gitlink and kept-path judgements, because no hook
/// output is recordable inside an unpopulated gitlink and a kept cache
/// isn't the hook's to remove.
fn assert_switched_tree(
    ctx: &Ctx,
    plan: &CheckoutPlan,
    path: &Path,
    snapshot: Option<&Value>,
    running: bool,
    update_running: bool,
) -> R<()> {
    const TAIL: &str = "; the recycle journal is preserved and nothing was cleaned or \
                        provisioned by this run. remedy: preserve or remove the named path, \
                        then run 'wrkslots recover'";
    const GITLINK_TAIL: &str = "; the recycle journal is preserved and nothing was cleaned or \
                                provisioned by this run. remedy: preserve or remove those \
                                contents, then run 'wrkslots recover'";
    if let (Some(snapshot), false) = (snapshot, running) {
        assert_snapshot(&ctx.config, path, plan, snapshot, true, update_running)?;
        return Ok(());
    }
    if running {
        assert_unpopulated_gitlinks(&plan.name, path, GITLINK_TAIL)?;
        for repo in &plan.repositories {
            assert_kept_paths(
                repo,
                &if repo.relative.is_empty() {
                    path.to_path_buf()
                } else {
                    path.join(&repo.relative)
                },
            )?;
        }
        return Ok(());
    }
    #[allow(clippy::too_many_arguments)]
    fn visit(
        ctx: &Ctx,
        planned: &BTreeMap<String, RepoPlan>,
        name: &str,
        repo_path: &Path,
        relative: &str,
        allowed: &[String],
        old_head: Option<&str>,
        new_head: &str,
    ) -> R<()> {
        let head = git_head(repo_path)?;
        if !allowed.contains(&head) {
            return refusal(format!(
                "checkout {name} sits at {head} after the recycle switch, not {}, before any \
                 post-provision hook ran for it{TAIL}",
                allowed.join(" or ")
            ));
        }
        let operations = operation_paths(repo_path)?;
        if let Some(first) = operations.first() {
            return refusal(format!(
                "checkout {name} has an unfinished Git operation: {}; the recycle journal is \
                 preserved and nothing was cleaned or provisioned by this run",
                first.display()
            ));
        }
        assert_ordinary_index(repo_path)?;
        let repo = planned.get(relative);
        let kept_caches: Vec<String> = repo.map(|r| r.kept_caches.clone()).unwrap_or_default();
        let kept_links: Vec<String> = repo
            .map(|r| {
                r.kept_symlinks
                    .iter()
                    .map(|(link, _)| link.clone())
                    .collect()
            })
            .unwrap_or_default();
        if let Some(repo) = repo {
            assert_kept_paths(repo, repo_path)?;
        }
        let (_, files) = repository_clean_list(name, repo_path, &kept_caches, &kept_links)?;
        if !files.is_empty() {
            let named = files
                .iter()
                .find(|item| item.kind != "directory")
                .map(|item| item.path.clone())
                .unwrap_or_else(|| files[0].path.clone());
            return refusal(format!(
                "checkout {name} holds {named} after the recycle switch, before any \
                 post-provision hook ran for it; recovery won't snapshot work it didn't \
                 provision{TAIL}"
            ));
        }
        let links = gitlinks(repo_path, &head)?;
        let status = git_status(repo_path, &cache_globs_for(&ctx.config, name), false)?;
        if let Some(line) = status.lines().find(|line| {
            !line.is_empty()
                && !line.starts_with("? ")
                && status_line_path(line).is_none_or(|path| !links.contains_key(&path))
        }) {
            return refusal(format!(
                "checkout {name} has a tracked change after the recycle switch ({line}), \
                 before any post-provision hook ran for it{TAIL}"
            ));
        }
        let old_links = match old_head {
            Some(old) if commit_present(repo_path, old)? => gitlinks(repo_path, old)?,
            _ => BTreeMap::new(),
        };
        let new_links = if commit_present(repo_path, new_head)? {
            gitlinks(repo_path, new_head)?
        } else {
            BTreeMap::new()
        };
        for link_path in links.keys() {
            let child = if relative.is_empty() {
                link_path.clone()
            } else {
                format!("{relative}/{link_path}")
            };
            let full = repo_path.join(link_path);
            if !submodule_worktree_populated(&full) {
                if planned.contains_key(&child) {
                    return refusal(format!(
                        "submodule {name}/{link_path} is no longer populated after the recycle \
                         switch, before any post-provision hook ran for it{TAIL}"
                    ));
                }
                if let Some(content) = gitlink_content(&full) {
                    return Err(refuse_unpopulated_gitlink(
                        name,
                        link_path,
                        &content,
                        GITLINK_TAIL,
                    ));
                }
                continue;
            }
            let child_new = new_links
                .get(link_path)
                .cloned()
                .unwrap_or_else(|| links[link_path].clone());
            let child_old = if planned.contains_key(&child) {
                old_links.get(link_path).cloned()
            } else {
                None
            };
            let child_allowed: Vec<String> = match &child_old {
                Some(old) if *old != child_new => vec![old.clone(), child_new.clone()],
                _ => vec![child_new.clone()],
            };
            visit(
                ctx,
                planned,
                &format!("{name}/{link_path}"),
                &full,
                &child,
                &child_allowed,
                child_old.as_deref(),
                &child_new,
            )?;
        }
        Ok(())
    }
    let planned: BTreeMap<String, RepoPlan> = plan
        .repositories
        .iter()
        .map(|repo| (repo.relative.clone(), repo.clone()))
        .collect();
    visit(
        ctx,
        &planned,
        &plan.name,
        path,
        "",
        std::slice::from_ref(&plan.base_sha),
        Some(&plan.old_head),
        &plan.base_sha,
    )
}

/// Judge every pending repository again, before any of them is
/// cleaned.
///
/// Admission's proof goes stale the moment it finishes: a file can
/// appear during admission, during archiving, or in the days
/// between a crash and `wrkslots recover`, and an archived file can
/// be edited after its tar was verified. This pass touches nothing,
/// so a refusal in the last repository can't land after the first
/// one is already clean. Tracked status rides along because
/// `git clean` won't touch a tracked change -- the switch would
/// carry it, or refuse halfway through.
fn recheck_pending(
    ctx: &Ctx,
    inputs: &Inputs,
    pending: &[CheckoutPlan],
    paths: &BTreeMap<String, PathBuf>,
) -> R<()> {
    let record = &inputs.record;
    let names: Vec<String> = inputs
        .checkouts
        .iter()
        .flat_map(|checkout| checkout.repositories.iter().map(|repo| repo.name.clone()))
        .collect();
    let manifest = read_clean_manifest(
        &inputs.clean_manifest,
        text(record, "machine"),
        text(record, "slot"),
        integer(record, "generation"),
        &names,
    )?;
    let recorded_checkouts = items(record, "checkouts");
    for plan in pending {
        let path = &paths[&plan.name];
        let checkout = recorded_checkouts
            .iter()
            .find(|item| text(item, "name") == plan.name)
            .cloned()
            .unwrap_or(Value::Null);
        for repo in &plan.repositories {
            let repo_path = if repo.relative.is_empty() {
                path.clone()
            } else {
                path.join(&repo.relative)
            };
            let Some(recorded) = manifest.iter().find(|item| item.name == repo.name) else {
                return refusal(format!(
                    "recycle clean manifest names no repository {}; the recycle journal is \
                     preserved and nothing was cleaned by this run",
                    repo.name
                ));
            };
            let links: Vec<String> = repo
                .kept_symlinks
                .iter()
                .map(|(link, _)| link.clone())
                .collect();
            let (entries, files) =
                repository_clean_list(&repo.name, &repo_path, &repo.kept_caches, &links)?;
            if let Some((changed, how)) =
                clean_difference(recorded, &entries, &files, inputs.phase == "prepared")
            {
                return refusal(format!(
                    "checkout {} changed after recycle admission: {changed} {how}; the recycle \
                     journal is preserved and nothing was cleaned by this run. remedy: preserve \
                     or remove the named path, then run 'wrkslots recover'",
                    repo.name
                ));
            }
            let tolerated = tolerated_provisioned(&checkout, &repo.relative);
            let status = status_outside_provisioned(
                &git_status(&repo_path, &cache_globs_for(&ctx.config, &repo.name), true)?,
                &tolerated,
                &[],
            );
            if let Some(line) = status
                .lines()
                .find(|line| !line.is_empty() && !line.starts_with("! "))
            {
                return refusal(format!(
                    "checkout {} changed after recycle admission: {line}; the recycle journal \
                     is preserved and nothing was cleaned by this run. remedy: restore the \
                     checkout, then run 'wrkslots recover'",
                    repo.name
                ));
            }
            let operations = operation_paths(&repo_path)?;
            if let Some(first) = operations.first() {
                return refusal(format!(
                    "checkout {} has an unfinished Git operation: {}; the recycle journal is \
                     preserved and nothing was cleaned by this run",
                    repo.name,
                    first.display()
                ));
            }
            assert_ordinary_index(&repo_path)?;
            assert_kept_paths(repo, &repo_path)?;
            assert_planned_gitlinks(
                &repo.name,
                &repo_path,
                &git_head(&repo_path)?,
                &repo.relative,
                &plan
                    .repositories
                    .iter()
                    .map(|entry| entry.relative.clone())
                    .collect(),
                "; the recycle journal is preserved and nothing was cleaned by this run. \
                 remedy: preserve or remove those contents, then run 'wrkslots recover'",
            )?;
        }
    }
    Ok(())
}

/// Clean, switch, provision and publish one journaled recycle.
///
/// Shared by the command and its recovery, because Git already shows how
/// far the work got: a checkout still on the old branch at the old head
/// hasn't switched, one on the new branch at the base has, and anything
/// else refuses. Cleaning again is safe while no hook has run, and the
/// journaled final row, once it exists, is published as written rather
/// than re-judged. The caller passes the active document it loaded under
/// the locks, since reloading at publication would change which
/// stale-state refusal fires.
///
/// Until that final row exists, every run rechecks the gate tickets
/// and the slot-use census, and a run with anything pending rechecks
/// each pending repository against the recorded delete set before
/// it cleans any of them (`recheck_pending`). A fresh run pays that
/// census twice, once in admission and once here; the journal and
/// the archiving sit between them, which is exactly the window the
/// second one closes.
fn execute(
    ctx: &Ctx,
    journal: &mut Map<String, Value>,
    active: &Value,
    action: &str,
    recovery_actor: Option<&Identity>,
    coordinator_pid: i64,
) -> R<Value> {
    let inputs = journal_inputs(journal)?;
    let record = &inputs.record;
    verify_archives(&inputs)?;
    assert_record_paths(&ctx.cfg, record)?;
    assert_not_image_backed(ctx, record)?;
    let slot_path = assert_slot_contents(&ctx.cfg, record)?;
    assert_not_held(ctx, record)?;
    register_foreign_commons(&ctx.cfg, record);
    let mut paths: BTreeMap<String, PathBuf> = BTreeMap::new();
    for checkout in items(record, "checkouts") {
        paths.insert(
            text(&checkout, "name").to_string(),
            stored_path(&ctx.cfg, text(&checkout, "path"), "checkout path")?,
        );
    }
    let mut pending: Vec<CheckoutPlan> = Vec::new();
    for plan in &inputs.checkouts {
        let path = &paths[&plan.name];
        let branch = git_branch(path)?;
        let head = git_head(path)?;
        if branch == plan.old_branch && head == plan.old_head {
            if local_branch_head(path, &format!("refs/heads/{}", plan.new_branch))?.is_some() {
                return refusal(format!(
                    "checkout {} already has branch {} while it still sits on its old branch; the \
                     recycle journal is preserved for inspection",
                    plan.name, plan.new_branch
                ));
            }
            pending.push(plan.clone());
        } else if branch != plan.new_branch || head != plan.base_sha {
            return refusal(format!(
                "checkout {} sits on {branch} at {head}, which is neither its old branch {} at {} \
                 nor its recycle branch {} at {}; the recycle journal is preserved for inspection",
                plan.name, plan.old_branch, plan.old_head, plan.new_branch, plan.base_sha
            ));
        }
    }
    if !pending.is_empty()
        && (inputs.hook_progress != 0
            || inputs.hook_failure_status.is_some()
            || !inputs.snapshots.is_empty()
            || inputs.submodule_update_running.is_some())
    {
        return refusal(
            "recycle journal ran hooks before every checkout switched branches".to_string(),
        );
    }
    if inputs.final_record.is_some() && !pending.is_empty() {
        return refusal(
            "recycle journal records a final row over an unswitched checkout".to_string(),
        );
    }
    if inputs.final_record.is_none() {
        // A gate or a live process that arrived after admission is
        // writing into the tree this run is about to clean or
        // provision. The journal carries the allowed shell, so a
        // recovery needs no flag; a shell that has gone simply earns
        // no exemption. With a final row recorded, only the row
        // publishes, and neither check has anything to protect.
        assert_no_gate(text(record, "slot"), &slot_path, GateContext::Execute)?;
        assert_slot_unused_exempting(
            &slot_path,
            coordinator_pid,
            false,
            inputs.allowed_shell.as_ref(),
        )?;
        // Switched trees first, so work left in one can't be found
        // after a pending checkout is already clean.
        for (index, plan) in inputs.checkouts.iter().enumerate() {
            if !pending.iter().any(|item| item.name == plan.name) {
                assert_switched_tree(
                    ctx,
                    plan,
                    &paths[&plan.name],
                    inputs.snapshots.get(&plan.name),
                    hook_running(&inputs, index as i64),
                    inputs.submodule_update_running.as_deref() == Some(plan.name.as_str()),
                )?;
            }
        }
        if !pending.is_empty() {
            recheck_pending(ctx, &inputs, &pending, &paths)?;
        }
        if ctx
            .config
            .get("share_submodules")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            return refusal(
                "share_submodules is configured; submodule sharing stays with the Python \
                 edition for now, so recycle does too. The recycle journal is preserved; run \
                 'wrkslots recover' with the Python edition"
                    .to_string(),
            );
        }
    }

    let final_record = match &inputs.final_record {
        None => {
            if !pending.is_empty() && inputs.phase == "prepared" {
                // The intent reaches the journal before the first
                // deletion, so a crash mid-clean recovers under the
                // subset rule rather than refusing its own progress.
                journal.insert("phase".to_string(), json!("cleaning"));
                ctx.write_journal(journal)?;
                interrupt_for_test("after-recycle-cleaning-journal");
            }
            for plan in &pending {
                let path = &paths[&plan.name];
                let mut repositories = plan.repositories.clone();
                repositories.sort_by_key(|repo| std::cmp::Reverse(repo.relative.len()));
                for repo in &repositories {
                    let repo_path = if repo.relative.is_empty() {
                        path.clone()
                    } else {
                        path.join(&repo.relative)
                    };
                    clean_worktree(
                        &repo_path,
                        &repo.kept_caches,
                        &repo
                            .kept_symlinks
                            .iter()
                            .map(|(link, _)| link.clone())
                            .collect::<Vec<_>>(),
                    )?;
                    interrupt_for_test("after-recycle-clean-one");
                }
            }
            if !pending.is_empty() {
                journal.insert("phase".to_string(), json!("cleaned"));
                ctx.write_journal(journal)?;
                interrupt_for_test("after-recycle-clean");
                for plan in &pending {
                    checkout_new_branch(&paths[&plan.name], &plan.new_branch, &plan.base_sha)?;
                    interrupt_for_test("after-recycle-switch-one");
                }
                journal.insert("phase".to_string(), json!("switched"));
                ctx.write_journal(journal)?;
                interrupt_for_test("after-recycle-switch");
            }

            let mut tentative: Vec<Value> = Vec::new();
            for (checkout, plan) in items(record, "checkouts").iter().zip(&inputs.checkouts) {
                let mut entry = checkout.clone();
                if let Some(object) = entry.as_object_mut() {
                    object.insert("branch".to_string(), json!(plan.new_branch));
                    object.insert("start_point".to_string(), json!(plan.base_sha));
                    object.insert("head".to_string(), json!(plan.base_sha));
                    object.insert("containing_remote_refs".to_string(), json!([]));
                    object.remove("provisioned");
                }
                tentative.push(entry);
            }
            let mut snapshots = inputs.snapshots.clone();
            if snapshots.is_empty()
                && inputs.hook_progress == 0
                && inputs.hook_failure_status.is_none()
            {
                // The best-effort update runs before the first hook only,
                // from the objects admission already proved are here. A
                // recovery that repeated it would move a tree it just held
                // to its snapshot, and then refuse its own work if it
                // stopped again before the next hook journaled.
                for checkout in &tentative {
                    update_submodules(&paths[text(checkout, "name")]);
                }
            }
            run_hooks(
                ctx,
                &tentative,
                journal,
                inputs.hook_progress,
                &mut snapshots,
                &inputs.checkouts,
                &paths,
            )?;
            interrupt_for_test("after-recycle-hooks");
            // The final update journals itself per checkout, the way a
            // hook does. Each checkout snapshots the tree the update
            // starts from in the same write that names it running, then
            // snapshots the result in the write that clears it, so a crash
            // inside Git leaves recovery a named step to judge and rerun
            // rather than a head nobody recorded. Every execute reruns
            // every update, because a tree the operator just fixed -- a
            // restored tracked file that was blocking a checkout, a
            // fetched submodule commit -- is exactly what a completed
            // update couldn't move last time.
            for checkout in &tentative {
                let name = text(checkout, "name").to_string();
                record_snapshot(
                    &ctx.config,
                    journal,
                    &mut snapshots,
                    &inputs.checkouts,
                    &paths,
                    &name,
                )?;
                journal.insert("submodule_update_running".to_string(), json!(name));
                ctx.write_journal(journal)?;
                update_submodules(&paths[&name]);
                interrupt_for_test("during-recycle-submodule-update");
                record_snapshot(
                    &ctx.config,
                    journal,
                    &mut snapshots,
                    &inputs.checkouts,
                    &paths,
                    &name,
                )?;
                journal.insert("submodule_update_running".to_string(), Value::Null);
                ctx.write_journal(journal)?;
            }
            interrupt_for_test("after-recycle-provisioning-snapshots");
            apply_identity(ctx, &tentative)?;
            let mut created: Vec<Value> = Vec::new();
            for (checkout, plan) in tentative.iter().zip(&inputs.checkouts) {
                let mut entry = checkout.clone();
                let provisioned = items(&snapshots[&plan.name], "provisioned");
                if let Some(object) = entry.as_object_mut() {
                    if provisioned.is_empty() {
                        object.remove("provisioned");
                    } else {
                        object.insert("provisioned".to_string(), json!(provisioned));
                    }
                }
                created.push(entry);
            }
            for checkout in &created {
                assert_checkout_identity_unchanged(ctx, checkout)?;
            }
            let mut final_record = record.clone();
            if let Some(object) = final_record.as_object_mut() {
                object.insert("agent".to_string(), json!(inputs.new_agent));
                object.insert("task".to_string(), json!(inputs.task));
                object.insert("purpose".to_string(), json!(inputs.purpose));
                object.insert(
                    "generation".to_string(),
                    json!(integer(record, "generation") + 1),
                );
                object.insert("heartbeat_at".to_string(), json!(utc_now()));
                object.insert("owner".to_string(), Value::Null);
                object.insert("coordinator_recovery_note".to_string(), Value::Null);
                object.insert("handoff".to_string(), Value::Null);
                object.insert("checkouts".to_string(), json!(created));
                object.remove("task_scope");
            }
            let final_record = normalized_record(&final_record, "recycle final record")?;
            verify_recycled_checkouts(ctx, &final_record, &inputs.checkouts, &snapshots)?;
            // The final row reaches the journal before ACTIVE, so a crash
            // after the active write is recognized as this recycle's own.
            journal.insert("phase".to_string(), json!("provisioned"));
            journal.insert("final_record".to_string(), final_record.clone());
            ctx.write_journal(journal)?;
            interrupt_for_test("after-recycle-final-record");
            final_record
        }
        Some(final_record) => {
            for checkout in items(final_record, "checkouts") {
                assert_checkout_identity_unchanged(ctx, &checkout)?;
            }
            verify_recycled_checkouts(ctx, final_record, &inputs.checkouts, &inputs.snapshots)?;
            final_record.clone()
        }
    };

    publish_active(
        ctx,
        active,
        record,
        &final_record,
        action,
        recycle_evidence(&inputs, recovery_actor),
    )?;
    interrupt_for_test("after-recycle-active-write");
    ctx.clear_journal(journal)?;
    Ok(final_record)
}

/// The configured Git identity, as Python's `_apply_slot_git_identity`.
/// Recovery rechecks support over the stored repositories because it may
/// meet an edited configuration.
fn apply_identity(ctx: &Ctx, created: &[Value]) -> R<()> {
    let Some(author) = crate::create_write::configured_author(&ctx.config) else {
        return Ok(());
    };
    let mut repositories = Vec::new();
    for checkout in created {
        repositories.push(stored_repository_path(&ctx.cfg, text(checkout, "repository"))?.1);
    }
    crate::create_write::assert_author_supported(&repositories)?;
    crate::create_write::apply_author(&ctx.cfg.root, created, &author, &ctx.journal_path())?;
    Ok(())
}

/// One active-state publication: the event first, then the shard, because
/// the log is the authority when it derives the machine.
fn publish_active(
    ctx: &Ctx,
    active: &Value,
    previous: &Value,
    final_record: &Value,
    action: &str,
    evidence: Value,
) -> R<()> {
    ensure_event_log(ctx.root.as_deref(), &ctx.cfg, &ctx.selected)?;
    let previous_revision = integer(active, "revision");
    let slot = text(final_record, "slot");
    let previous_digest = crate::canonical::canonical_sha256(previous)
        .map_err(|error| Fail::operator(error.to_string()))?;
    append_event(
        &ctx.cfg,
        &ctx.selected,
        "active-state-recorded",
        json!({
            "action": action,
            "slot": slot,
            "previous_revision": previous_revision,
            "revision": previous_revision + 1,
            "previous_record_sha256": previous_digest,
            "record": final_record,
            "evidence": evidence,
        }),
    )?;
    let mut slots = items(active, "slots");
    for item in slots.iter_mut() {
        if text(item, "slot") == slot {
            *item = final_record.clone();
        }
    }
    let mut document = active.clone();
    if let Some(object) = document.as_object_mut() {
        object.insert("revision".to_string(), json!(previous_revision + 1));
        object.insert("slots".to_string(), json!(slots));
    }
    atomic_write_json(
        &ctx.cfg
            .control
            .join(format!("ACTIVE.{}.json", ctx.selected)),
        &document,
    )?;
    Ok(())
}

/// Every active and archived row, keyed as Python's `_global_rows` keys
/// them. `validate_global` has already judged these shards; this loads
/// them again only to compare before and after.
fn global_rows(ctx: &Ctx) -> R<BTreeMap<(String, String, String), Value>> {
    let mut rows = BTreeMap::new();
    for machine in discover_machines(&ctx.cfg.control)? {
        let active = active_document_unguarded(ctx.root.as_deref(), &ctx.cfg, &machine)?;
        for record in items(&active, "slots") {
            let record = normalized_record(&record, "active record")?;
            rows.insert(
                (
                    "active".to_string(),
                    machine.clone(),
                    text(&record, "slot").to_string(),
                ),
                record,
            );
        }
        let archive = crate::archive_state::parse_archive(ctx.root.as_deref(), Some(&machine))?;
        for record in items(&archive, "records") {
            rows.insert(
                (
                    "archive".to_string(),
                    machine.clone(),
                    text(&record, "slot").to_string(),
                ),
                record,
            );
        }
    }
    Ok(rows)
}

fn assert_only_slot_changed(
    before: &BTreeMap<(String, String, String), Value>,
    after: &BTreeMap<(String, String, String), Value>,
    slot: &str,
) -> R<()> {
    let keep = |rows: &BTreeMap<(String, String, String), Value>| {
        rows.iter()
            .filter(|(key, _)| key.2 != slot)
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect::<BTreeMap<_, _>>()
    };
    if keep(before) != keep(after) {
        return refusal(format!(
            "mutation of slot {} changed an unrelated registry row",
            py_repr(slot)
        ));
    }
    Ok(())
}

/// Refuse while any mutation journal stands, with Python's busy and
/// interrupted shapes. This is stricter than `_assert_no_journal`, which
/// auto-recovers dead absent-row journals and steps past a dead finish or
/// a failed create scoped to another slot; stepping past a finish in the
/// singleton would let recycle overwrite it. A disjoint validation seal
/// alone doesn't appear here, so it still passes.
fn assert_no_journal(ctx: &Ctx, target_slot: &str) -> R<()> {
    let journals = parse_journals(ctx.root.as_deref())?;
    let names: Vec<String> = items(&journals, "journals")
        .iter()
        .filter_map(|v| v.as_str().map(str::to_string))
        .collect();
    let Some(name) = names.first() else {
        return Ok(());
    };
    let path = ctx.cfg.control.join(name);
    let raw = std::fs::read_to_string(&path)
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|value| value.as_object().cloned());
    let Some(raw) = raw else {
        return refusal(format!(
            "interrupted mutation recorded in {}; run 'wrkslots recover' first",
            path.display()
        ));
    };
    if let Some(failed) = verified_failed_create_slot(&raw, name) {
        if failed == target_slot {
            return refusal(format!(
                "slot {} is a failed create (its post-provision hook failed); clean it up with '{}'",
                py_repr(&failed),
                failed_create_cleanup_command(&failed)
            ));
        }
    }
    let kind = raw
        .get("kind")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let identities = journal_actor_identities(&raw);
    let slot = raw.get("slot").cloned().unwrap_or(Value::Null);
    let slot_text = slot.as_str().map(str::to_string);
    let command = recover_command(slot_text.as_deref(), Some(&kind));
    if identities.is_empty() {
        return refusal(format!(
            "interrupted mutation recorded in {}; unknown actor (legacy journal); if no \
             wrkslots process is running, run 'wrkslots recover' first: {command} (kind {}, \
             slot {}: the journal records no actor process generation)",
            path.display(),
            py_repr(&kind),
            slot.as_str()
                .map(py_repr)
                .unwrap_or_else(|| "None".to_string())
        ));
    }
    // A create or import journal records its slot owner and coordinator,
    // not the process writing it, so their liveness isn't this gate's
    // busy actor.
    if !matches!(kind.as_str(), "create" | "create-eden" | "import-existing") {
        for identity in &identities {
            if process_state(Some(identity)).0 == "live" {
                return Err(Fail::JournalBusy {
                    kind: kind.clone(),
                    pid: identity.pid,
                    journal: name.clone(),
                    since: journal_since(&raw, &path),
                });
            }
        }
    }
    let reason = journal_actor_reason(&identities);
    let detail = format!(
        " (kind {}, slot {}: {reason})",
        py_repr(&kind),
        slot.as_str()
            .map(py_repr)
            .unwrap_or_else(|| "None".to_string())
    );
    match slot_text {
        Some(slot) => refusal(format!(
            "interrupted mutation for slot {} recorded in {}; run '{command}' first{detail}",
            py_repr(&slot),
            path.display()
        )),
        None => refusal(format!(
            "interrupted mutation recorded in {}; run 'wrkslots recover' first{detail}",
            path.display()
        )),
    }
}

/// Python's `_journal_actor_proven_dead` reason. A shared cgroup is
/// cohabitation, not identity, so this process's own cgroup proves
/// nothing about the actor.
fn journal_actor_reason(identities: &[Identity]) -> String {
    let mut reasons = Vec::new();
    for identity in identities {
        let (state, detail) = process_state(Some(identity));
        if state != "dead" {
            return format!("actor PID {} is {state}: {detail}", identity.pid);
        }
        let own = read_process_identity(i64::from(std::process::id()))
            .map(|me| me.cgroup_path)
            .unwrap_or_default();
        let member = if own == identity.cgroup_path {
            Some(false)
        } else {
            let procs = Path::new("/sys/fs/cgroup")
                .join(identity.cgroup_path.trim_start_matches('/'))
                .join("cgroup.procs");
            match std::fs::read_to_string(&procs) {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Some(false),
                Err(_) => None,
                Ok(members) => Some(members.split_whitespace().any(|member| {
                    std::fs::read(format!("/proc/{member}/cmdline"))
                        .map(|cmdline| cmdline.windows(8).any(|window| window == b"wrkslots"))
                        .unwrap_or(false)
                })),
            }
        };
        match member {
            None => return format!("actor cgroup {} cannot be inspected", identity.cgroup_path),
            Some(true) => {
                return format!(
                    "a wrkslots process remains in actor cgroup {}",
                    identity.cgroup_path
                )
            }
            Some(false) => {}
        }
        reasons.push(format!("actor PID {} is dead: {detail}", identity.pid));
    }
    format!(
        "{}; no wrkslots process remains in its cgroup",
        reasons.join("; ")
    )
}

fn recycle_output(
    record: &Value,
    plan: &Plan,
    args: &RecycleArgs,
    archives: &[Value],
    summary: &Value,
) -> Value {
    let files: Vec<Value> = plan
        .ignored
        .iter()
        .flat_map(|repo| {
            repo.files.iter().map(move |file| {
                json!({"checkout": repo.name, "path": file.path, "bytes": file.size,
                       "sha256": file.sha256})
            })
        })
        .collect();
    json!({
        "schema": 1,
        "status": if args.preflight { "preflight" }
                  else if args.dry_run { "dry-run" } else { "recycled" },
        "dry_run": args.dry_run || args.preflight,
        "preflight": args.preflight,
        "owner_state": plan.owner_state,
        "skipped_checks": if args.preflight {
            json!(["owner-death", "slot-use"])
        } else {
            json!([])
        },
        "slot": text(record, "slot"),
        "machine": text(record, "machine"),
        "slot_path": plan.slot_path.to_string_lossy(),
        "previous": {
            "agent": text(record, "agent"), "generation": integer(record, "generation"),
            "task": text(record, "task"),
        },
        "agent": args.to_agent,
        "generation": integer(record, "generation") + 1,
        "task": args.task,
        "purpose": args.purpose,
        "owner_process": "unbound",
        "handoff": Value::Null,
        "accounting": {
            "landed": plan.accounting.0, "open": plan.accounting.1,
            "unaccounted": plan.accounting.2,
        },
        "checkouts": plan.checkouts.iter().map(|item| json!({
            "name": item.name, "old_branch": item.old_branch, "old_head": item.old_head,
            "branch": item.new_branch, "base_ref": item.base_ref, "base_sha": item.base_sha,
            "base_ref_updated_at": item.base_ref_updated_at,
            "base_ref_age_seconds": item.base_ref_age_seconds,
            "repositories": repositories_output_value(item),
        })).collect::<Vec<_>>(),
        "ignored": {
            "count": files.len(),
            "total_bytes": plan.ignored.iter().flat_map(|r| &r.files).map(|f| f.size).sum::<u64>(),
            "files": files,
            "archives": archives,
            "summary": summary,
        },
        "post_provision_hooks": plan.hooks,
        "release": plan.release,
    })
}

fn human_output(output: &Value) -> String {
    let ignored = output.get("ignored").cloned().unwrap_or(Value::Null);
    // The document names its own mode: a preflight is a dry run
    // that judged less, and its last line says exactly what.
    let preflight = output
        .get("preflight")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let dry_run = output
        .get("dry_run")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let mut lines = vec![format!(
        "{} slot={} agent={} generation={} owner=unbound checkouts={}",
        if preflight {
            "preflight: would recycle"
        } else if dry_run {
            "dry-run: would recycle"
        } else {
            "recycled"
        },
        text(output, "slot"),
        text(output, "agent"),
        integer(output, "generation"),
        items(output, "checkouts").len()
    )];
    for item in items(output, "checkouts") {
        // The keeping list flattens each repository's caches without its
        // relative prefix, so a submodule cache prints bare.
        let caches: Vec<String> = items(&item, "repositories")
            .iter()
            .flat_map(|repo| items(repo, "kept_caches"))
            .filter_map(|v| v.as_str().map(str::to_string))
            .collect();
        let ref_age = match item.get("base_ref_updated_at").and_then(Value::as_str) {
            Some(updated) => format!(
                "ref updated {updated}, age {}s",
                integer(&item, "base_ref_age_seconds")
            ),
            None => "ref age unknown".to_string(),
        };
        lines.push(format!(
            "  {}: {}@{} -> {}@{} ({}, {}){}",
            text(&item, "name"),
            text(&item, "old_branch"),
            &text(&item, "old_head")[..12.min(text(&item, "old_head").len())],
            text(&item, "branch"),
            text(&item, "base_sha"),
            text(&item, "base_ref"),
            ref_age,
            if caches.is_empty() {
                String::new()
            } else {
                format!(" keeping {}", caches.join(", "))
            }
        ));
    }
    lines.push(format!(
        "  ignored: {} file(s), {} bytes{}",
        integer(&ignored, "count"),
        integer(&ignored, "total_bytes"),
        if dry_run { " to archive" } else { " archived" }
    ));
    if dry_run {
        for file in items(&ignored, "files") {
            lines.push(format!(
                "    {}/{} {} bytes",
                text(&file, "checkout"),
                text(&file, "path"),
                integer(&file, "bytes")
            ));
        }
        for item in items(output, "checkouts") {
            for repo in items(&item, "repositories") {
                for entry in items(&repo, "clean_list") {
                    lines.push(format!(
                        "    clean {}/{}{}",
                        text(&repo, "name"),
                        text(&entry, "path"),
                        if entry
                            .get("directory")
                            .and_then(Value::as_bool)
                            .unwrap_or(false)
                        {
                            "/"
                        } else {
                            ""
                        }
                    ));
                }
            }
        }
        lines.push(if preflight {
            "preflight: owner death and slot use were not judged; no archive, journal, branch \
             or row was written"
                .to_string()
        } else {
            "dry-run: no archive, journal, branch or row was written".to_string()
        });
    }
    format!("{}\n", lines.join("\n"))
}

/// Recycle one dead agent's slot for a new agent, keeping its caches.
///
/// Admission holds the mutation locks throughout, hooks included, as
/// create does, though recycle itself fetches nothing: the caller
/// fetches first, and wrkslots' own Git stays local for the whole
/// command. A dry run shares the whole plan and stops before the
/// archives, so its manifest is the real one's.
pub(crate) fn recycle_command(
    root: Option<&Path>,
    machine: Option<&str>,
    args: RecycleArgs,
    json: bool,
) -> RecycleOutcome {
    let _local = no_git_network("recycle");
    match recycle_run(root, machine, &args) {
        Ok((output, stderr)) => RecycleOutcome {
            exit: 0,
            stdout: if json {
                format!("{}\n", py_json_indented_sorted(&output))
            } else {
                human_output(&output)
            },
            stderr,
        },
        Err((failure, stderr)) => render_failure(&failure, json, stderr),
    }
}

fn recycle_run(
    root: Option<&Path>,
    machine: Option<&str>,
    args: &RecycleArgs,
) -> std::result::Result<(Value, String), (Fail, String)> {
    let early = |failure: Fail| (failure, String::new());
    // The mode and shell flags first, as Python judges them, so a
    // partial identity refuses as itself whatever else is wrong.
    let allowed_shell = allowed_shell_from_args(args).map_err(early)?;
    require_fixture().map_err(|e| early(Fail::from(e)))?;
    if !args.coordinator_authorized {
        return Err(early(Fail::operator(
            "slot recycle is coordinator-owned. state: REFUSED -- no worktree or lifecycle \
             record was changed. remedy: ask the coordinator to perform the operation; a \
             coordinator-delegated wrapper may rerun it with --coordinator-authorized"
                .to_string(),
        )));
    }
    let (cfg, selected) = load_cfg(root, machine).map_err(|e| early(Fail::from(e)))?;
    let config = load_recycle_config(root, machine).map_err(early)?;
    let ctx = Ctx {
        cfg,
        config,
        selected,
        root: root.map(Path::to_path_buf),
        stderr: RefCell::new(String::new()),
    };
    let outcome = recycle_locked(&ctx, machine, args, allowed_shell.as_ref());
    let stderr = ctx.stderr.borrow().clone();
    match outcome {
        Ok(output) => Ok((output, stderr)),
        Err(failure) => Err((failure, stderr)),
    }
}

fn recycle_locked(
    ctx: &Ctx,
    machine: Option<&str>,
    args: &RecycleArgs,
    allowed_shell: Option<&AllowedShell>,
) -> R<Value> {
    validate_name(&args.slot, "slot")?;
    validate_name(&args.agent, "agent")?;
    crate::adopt_write::validate_agent_name(&args.agent)?;
    validate_name(&args.to_agent, "agent")?;
    crate::adopt_write::validate_agent_name(&args.to_agent)?;
    if args.task.trim().is_empty() || args.purpose.trim().is_empty() {
        return refusal("recycle requires a non-empty --task and --purpose".to_string());
    }
    let bases = assignments(&args.base, "base")?;
    let branches = assignments(&args.branch, "branch")?;
    let coordinator = read_process_identity(args.coordinator_pid)?;
    assert_caller(&coordinator, "coordinator")?;

    let mut output: Value;
    let mut final_record: Option<Value> = None;
    {
        let _locks = acquire_mutation_locks(ctx.root.as_deref(), machine, &ctx.cfg, &ctx.selected)
            .map_err(|error| {
                if error.contains("lock is busy") {
                    Fail::LockBusy(error)
                } else {
                    Fail::operator(error)
                }
            })?;
        // Any validation seal refuses, overlapping or not: recovery
        // already refuses every seal, so a disjoint one let through
        // here would block this recycle's own recovery.
        refuse_partial_state(&ctx.cfg.control)?;
        validate_global(ctx.root.as_deref(), &ctx.cfg)?;
        let active = active_document(ctx.root.as_deref(), &ctx.cfg, &ctx.selected)?;
        let Some(record) = items(&active, "slots")
            .into_iter()
            .find(|item| text(item, "slot") == args.slot)
        else {
            return refusal(format!(
                "slot {} is not active on machine {}",
                py_repr(&args.slot),
                ctx.selected
            ));
        };
        register_foreign_commons(&ctx.cfg, &record);
        assert_record_actable(&record_from_obj(&record, "active record")?, "recycle")?;
        let record = normalized_record(&record, "active record")?;
        report_dead_findings(ctx.root.as_deref(), &args.slot)?;
        if integer(&record, "generation") != args.expected_generation {
            return refusal(format!(
                "stale generation for slot {}: expected {}, current {}",
                args.slot,
                args.expected_generation,
                integer(&record, "generation")
            ));
        }
        if text(&record, "agent") != args.agent {
            return Err(Fail::classed(
                format!(
                    "ownership mismatch for slot {}: expected {}, got {}",
                    args.slot,
                    text(&record, "agent"),
                    args.agent
                ),
                "owner",
            ));
        }
        if text(&record, "slot_type") != "agent" {
            return refusal(format!(
                "slot {} is a {} slot; recycle applies to agent slots only, because a validation \
                 slot's evidence lives outside it and its row exists to be removed. state: \
                 REFUSED -- nothing changed",
                args.slot,
                text(&record, "slot_type")
            ));
        }
        if items(&record, "checkouts")
            .iter()
            .any(|item| text(item, "vcs") != "git")
        {
            return refusal(format!(
                "slot {} holds an Eden checkout; recycle cleans and rebranches Git worktrees \
                 only. state: REFUSED -- nothing changed. remedy: remove and recreate this slot",
                args.slot
            ));
        }
        if record.get("import_source").is_some() {
            return refusal(format!(
                "slot {} was imported from a historical row, whose loader requires its exact \
                 owner; recycle can't advance it. state: REFUSED -- nothing changed",
                args.slot
            ));
        }
        if items(&record, "checkouts").is_empty() {
            return refusal(format!(
                "slot {} records no checkouts to recycle",
                args.slot
            ));
        }
        let checkout_names: BTreeSet<String> = items(&record, "checkouts")
            .iter()
            .map(|item| text(item, "name").to_string())
            .collect();
        for (mapping, label) in [(&bases, "base"), (&branches, "branch")] {
            let unknown: Vec<&String> = mapping
                .keys()
                .filter(|name| !checkout_names.contains(*name))
                .collect();
            if !unknown.is_empty() {
                return refusal(format!(
                    "{label} supplied for unknown checkout: {}; slot {} holds {}",
                    unknown
                        .iter()
                        .map(|v| v.as_str())
                        .collect::<Vec<_>>()
                        .join(", "),
                    args.slot,
                    checkout_names
                        .iter()
                        .cloned()
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            }
        }
        let before = global_rows(ctx)?;
        for ((kind, other_machine, _), other) in &before {
            if kind == "active"
                && text(other, "slot") != args.slot
                && text(other, "agent") == args.to_agent
                && text(other, "slot_type") == "agent"
                && other.get("import_source").is_none()
            {
                return Err(Fail::classed(
                    format!(
                        "agent {} already owns slot {} on {other_machine}; recycle won't give one \
                         agent two slots. state: REFUSED -- nothing changed",
                        args.to_agent,
                        text(other, "slot")
                    ),
                    "owner",
                ));
            }
        }
        assert_no_journal(ctx, &args.slot)?;
        // No tolerating target Git registrations here, unlike finish: a
        // nested linked worktree has to refuse, because a clean would
        // silently leave it for the next agent.
        crate::unpushed_state::assert_registry_storage(
            &ctx.cfg,
            ctx.root.as_deref(),
            Some(&args.slot),
        )?;
        let plan = admission(
            ctx,
            &record,
            &args.to_agent,
            &bases,
            &branches,
            args.coordinator_pid,
            args.preflight,
            allowed_shell,
        )?;
        // Before the mode branch, so a dry run or a preflight never
        // promises a recycle this edition would then refuse. This is
        // also why Rust needs no shared pinned-commit check of its own:
        // a sharing recycle refuses here, before any archive, journal
        // or clean, so an unpopulated gitlink's missing base commit
        // can't be found late the way Python's once was.
        if ctx
            .config
            .get("share_submodules")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            return refusal(
                "share_submodules is configured; submodule sharing stays with the Python \
                 edition for now, so recycle does too. state: REFUSED -- nothing changed"
                    .to_string(),
            );
        }
        if args.dry_run || args.preflight {
            output = recycle_output(&record, &plan, args, &[], &Value::Null);
        } else {
            let (archives, summary, clean_manifest) = write_archives(ctx, &record, &plan)?;
            let mut journal = journal_payload(
                &record,
                &plan,
                &args.to_agent,
                &args.task,
                &args.purpose,
                &coordinator,
                &archives,
                &summary,
                allowed_shell,
                &clean_manifest,
            )?;
            ctx.write_journal(&journal)?;
            interrupt_for_test("after-recycle-journal");
            final_record = Some(execute(
                ctx,
                &mut journal,
                &active,
                "slot-recycled",
                None,
                args.coordinator_pid,
            )?);
            validate_global(ctx.root.as_deref(), &ctx.cfg)?;
            assert_only_slot_changed(&before, &global_rows(ctx)?, &args.slot)?;
            output = recycle_output(&record, &plan, args, &archives, &summary);
        }
    }
    if let Some(final_record) = &final_record {
        // Outside the locks and non-fatal, as at create: a recycled slot
        // usually already has its hooks, and the installer says so.
        let (checked, results) = crate::create_text::run_setup_hook_installers(
            &ctx.cfg,
            &items(final_record, "checkouts"),
        );
        output["setup_hooks"] = json!({
            "script": crate::create_text::SCRIPT,
            "repositories_checked": checked,
            "results": results.iter().map(|result| result.to_obj()).collect::<Vec<_>>(),
        });
        for result in &results {
            if !matches!(
                result.status.as_str(),
                "ran" | "not-run-shared-git-config" | "not-run-hooks-already-configured"
            ) {
                ctx.note(&format!(
                    "hooks: WARNING {} {} ({}); the slot was recycled without these Git hooks",
                    result.path, result.status, result.detail
                ));
            }
        }
    }
    Ok(output)
}

/// Finish one interrupted recycle from its journal, returning Python's
/// success message.
///
/// The caller holds the mutation locks and chose the journal. It still
/// owes the dispatcher work this API can't see: refusing
/// `--abort-create` and the other kind-specific flags, and appending
/// `recovery-started` with the runner and the coordinator authorization
/// before it calls here. Everything else Python's dispatcher does around
/// a recycle happens below — shape and provenance validation, the seal
/// coexistence refusal, global validation, and the only-this-slot-changed
/// check afterwards.
///
/// Recovery never reruns admission, because the tree is legitimately
/// mid-recycle, but execute rechecks the gates, the slot-use census
/// and every pending repository against the recorded delete set, so
/// work that arrived after the crash isn't cleaned unarchived. The
/// row has to be exactly the old one or exactly the journaled final
/// one; anything else means somebody else wrote it. Recovery also
/// doesn't run setup-hook installers or recheck the taken-agent
/// rule. A seal that appeared beside the journal after admission
/// still blocks it here, as it did before.
#[allow(clippy::too_many_arguments)]
pub(crate) fn recover_recycle(
    root: Option<&Path>,
    machine: Option<&str>,
    cfg: &Cfg,
    selected: &str,
    path: &Path,
    raw: &Value,
    coordinator: &Identity,
    retry_running_hook: bool,
) -> std::result::Result<String, String> {
    // Recovery keeps recycle's boundary: the journal names the base
    // commit, so finishing the move needs no remote.
    let _local = no_git_network("recycle");
    let run = |ctx: &Ctx| -> R<String> {
        let mut journal = raw
            .as_object()
            .cloned()
            .ok_or_else(|| Fail::operator("recycle journal must be a JSON object".to_string()))?;
        let mut events_by_machine: BTreeMap<String, Vec<Value>> = BTreeMap::new();
        for name in discover_machines(&ctx.cfg.control)? {
            events_by_machine.insert(
                name.clone(),
                load_event_chain(&ctx.cfg.control.join(format!("EVENTS.{name}")), &name)?,
            );
        }
        validate_journal_provenance(
            &ctx.cfg,
            &ctx.config,
            path,
            &journal,
            &events_by_machine,
            &[],
        )?;
        if journal.get("schema").and_then(Value::as_i64) != Some(2) {
            return refusal("unsupported recovery journal schema".to_string());
        }
        let journal_machine = as_str(
            journal.get("machine").unwrap_or(&Value::Null),
            "journal.machine",
        )?
        .to_string();
        if journal_machine != selected {
            return refusal(format!(
                "journal belongs to machine {journal_machine}; rerun with --machine {journal_machine}"
            ));
        }
        if !seal_paths(&ctx.cfg).is_empty() {
            return refusal(
                "validation-batch seal evidence coexists with a non-finish journal".to_string(),
            );
        }
        validate_global(root, &ctx.cfg)?;
        let before = global_rows(ctx)?;
        let active = active_document(root, &ctx.cfg, selected)?;
        // The stored form may carry containing-refs sidecars; execution
        // works on the expanded journal, and every write shrinks it again.
        crate::classify_journals::expand_finish_sidecars(&ctx.cfg, &mut journal)?;
        journal_forward_compatible(&journal, "recycle journal")?;
        exact_keys(
            &journal,
            &RECYCLE_JOURNAL_REQUIRED,
            &RECYCLE_JOURNAL_OPTIONAL,
            "recycle journal",
        )?;
        let machine_name = as_str(
            journal.get("machine").unwrap_or(&Value::Null),
            "recycle journal.machine",
        )?
        .to_string();
        if machine_name != selected || path != journal_legacy_path(&ctx.cfg, &machine_name) {
            return refusal(format!(
                "recycle journal filename does not match machine {selected}"
            ));
        }
        let inputs = journal_inputs(&journal)?;
        let record = &inputs.record;
        let slot = text(record, "slot").to_string();
        let Some(existing) = items(&active, "slots")
            .into_iter()
            .find(|item| text(item, "slot") == slot)
        else {
            return refusal(format!("recycle journal for slot {slot} has no ACTIVE row"));
        };
        let existing = normalized_record(&existing, "active record")?;
        let message = if inputs
            .final_record
            .as_ref()
            .is_some_and(|final_record| json_equal(&existing, final_record))
        {
            verify_archives(&inputs)?;
            register_foreign_commons(&ctx.cfg, &existing);
            for checkout in items(&existing, "checkouts") {
                assert_checkout_identity_unchanged(ctx, &checkout)?;
            }
            // ACTIVE landing isn't the end of the judgement: work can
            // arrive between that write and this recovery just as it can
            // before it, and clearing the journal is what would make it
            // the new lane's.
            verify_recycled_checkouts(ctx, &existing, &inputs.checkouts, &inputs.snapshots)?;
            ctx.clear_journal(&journal)?;
            format!("recovered recycle: active state was durable; cleared journal for {slot}")
        } else {
            if !json_equal(&existing, record) {
                return refusal(format!(
                    "recycle journal for slot {slot} does not match its durable ACTIVE row"
                ));
            }
            if inputs.hook_failure_status.as_deref() == Some("running") && !retry_running_hook {
                return refusal(
                    "the recycle journal records a hook that was running when provisioning \
                     stopped; it may already have completed. Inspect its effects, then rerun \
                     recover with --retry-running-hook to authorize another execution"
                        .to_string(),
                );
            }
            // The acting process is this recovery now: a classifier that
            // saw the dead original would call a live recovery interrupted.
            journal.insert(
                "owner".to_string(),
                identity_to_value(&read_process_identity(i64::from(std::process::id()))?),
            );
            ctx.write_journal(&journal)?;
            let final_record = execute(
                ctx,
                &mut journal,
                &active,
                "slot-recycled-by-recovery",
                Some(coordinator),
                coordinator.pid,
            )?;
            format!(
                "recovered recycle: slot={} agent={} generation={} owner=unbound",
                text(&final_record, "slot"),
                text(&final_record, "agent"),
                integer(&final_record, "generation")
            )
        };
        validate_global(root, &ctx.cfg)?;
        assert_only_slot_changed(&before, &global_rows(ctx)?, &slot)?;
        Ok(message)
    };
    let config = load_recycle_config(root, machine).map_err(|failure| failure.message())?;
    let ctx = Ctx {
        cfg: cfg.clone(),
        config,
        selected: selected.to_string(),
        root: root.map(Path::to_path_buf),
        stderr: RefCell::new(String::new()),
    };
    let outcome = run(&ctx);
    // Hook progress goes where Python prints it. The success message
    // itself belongs to the caller.
    eprint!("{}", ctx.stderr.borrow());
    outcome.map_err(|failure| failure.message())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exemptions_are_concrete_and_anchored() {
        assert_eq!(clean_exemption("rs/target", true), "/rs/target/");
        assert_eq!(
            clean_exemption("provisioned-link", false),
            "/provisioned-link"
        );
        // Wildcard characters in real names don't widen the exemption.
        assert_eq!(clean_exemption("a*b?c[d\\e", true), "/a\\*b\\?c\\[d\\\\e/");
    }

    #[test]
    fn the_clean_list_reconciles_with_the_archive() {
        // The window between the ignored inventory and the clean list:
        // a late file, an edited archived file and a vanished one each
        // refuse, while the exact archive plus an empty tree passes.
        let checkout = json!({"name": "product", "provisioned": []});
        let archives = vec![IgnoredFile {
            path: "run.log".to_string(),
            size: 4,
            sha256: "a".repeat(64),
            link_target: None,
            executable: false,
        }];
        let record = |path: &str, kind: &str, bytes: u64, sha: Option<String>| CleanRecord {
            path: path.to_string(),
            kind: kind.to_string(),
            bytes,
            sha256: sha,
        };
        let exact = vec![
            record("empty", "directory", 0, None),
            record("run.log", "file", 4, Some("a".repeat(64))),
        ];
        assert!(
            reconcile_clean_list(&checkout, Path::new("/"), "product", "", &archives, &exact)
                .is_ok()
        );
        for (files, needle) in [
            (
                vec![
                    record("late.log", "file", 5, Some("b".repeat(64))),
                    record("run.log", "file", 4, Some("a".repeat(64))),
                ],
                "late.log appeared",
            ),
            (
                vec![record("run.log", "file", 9, Some("b".repeat(64)))],
                "run.log changed",
            ),
            (vec![], "run.log disappeared"),
        ] {
            let refused =
                reconcile_clean_list(&checkout, Path::new("/"), "product", "", &archives, &files)
                    .expect_err("a clean list the archive doesn't explain refuses");
            assert!(refused.message().contains(needle), "{}", refused.message());
            assert!(
                refused
                    .message()
                    .contains("the clean list and the ignored-files archive don't agree"),
                "{}",
                refused.message()
            );
        }
    }

    #[test]
    fn the_git_runner_refuses_the_network_under_recycle() {
        // The boundary itself (#3137), so a missed call site can't
        // fetch quietly. The guard is thread-local, as the runners are.
        {
            let _local = no_git_network("recycle");
            for args in [
                ["fetch", "origin"],
                ["ls-remote", "origin"],
                ["push", "origin"],
            ] {
                let refused = git_run(Path::new("/"), &args, false)
                    .err()
                    .expect("a network command refuses");
                assert!(refused.contains("does no network of its own"), "{refused}");
            }
        }
        // A slot-scoped status read stands inside the same boundary,
        // and a refusal blames it rather than a recycle nobody ran.
        // An ordinary read keeps its command and loses only the lazy
        // fetch; outside the boundary the judge changes nothing.
        let lazy_fetch = |command: &std::process::Command| {
            command
                .get_envs()
                .find(|(key, _value)| *key == "GIT_NO_LAZY_FETCH")
                .and_then(|(_key, value)| value.map(|value| value.to_string_lossy().into_owned()))
        };
        {
            let _local = no_git_network("status --slot");
            let mut command = std::process::Command::new("git");
            let refused =
                crate::finish_write::judge_git_network(&mut command, &["fetch", "origin"])
                    .expect_err("a network command refuses");
            assert!(
                refused.contains("status --slot does no network"),
                "{refused}"
            );
            crate::finish_write::judge_git_network(&mut command, &["status"])
                .expect("an ordinary read runs");
            assert_eq!(lazy_fetch(&command).as_deref(), Some("1"));
        }
        let mut command = std::process::Command::new("git");
        crate::finish_write::judge_git_network(&mut command, &["status"])
            .expect("outside the boundary nothing changes");
        assert_eq!(lazy_fetch(&command), None);
    }

    #[test]
    fn default_branch_names_the_next_generation() {
        assert_eq!(
            default_branch("muse-2", "slot01", 1, "product", false),
            "muse-2/slot01-g2"
        );
        assert_eq!(
            default_branch("muse-2", "slot01", 1, "first", true),
            "muse-2/slot01-g2-first"
        );
    }

    #[test]
    fn remedy_follows_the_python_regex() {
        assert_eq!(
            refusal_remedy("x. remedy: stop the lane, then rerun recycle"),
            "stop the lane, then rerun recycle; then rerun 'wrkslots recycle' with the \
             required arguments"
        );
        // An instruction naming wrkslots stands as written.
        assert_eq!(
            refusal_remedy("x. remedy: run 'wrkslots recover'"),
            "run 'wrkslots recover'"
        );
        // An inline remedy on an earlier line doesn't match, and neither
        // does one without the ". " the regex requires.
        let fallback = refusal_remedy("plain refusal");
        assert!(
            fallback.starts_with("run 'wrkslots recycle --help'"),
            "{fallback}"
        );
        assert_eq!(refusal_remedy("x. remedy: early\nlater line"), fallback);
        assert_eq!(refusal_remedy("x remedy: no dot"), fallback);
        assert_eq!(
            refusal_remedy("Remedy: at the start"),
            "at the start; then rerun \
            'wrkslots recycle' with the required arguments"
                .replace(" \\\n            ", " ")
        );
    }

    #[test]
    fn refusal_json_matches_the_python_shapes() {
        let owner = render_failure(
            &Fail::classed("slot s owner is live. remedy: stop it".into(), "owner"),
            true,
            String::new(),
        );
        assert_eq!(owner.exit, 3);
        assert_eq!(
            owner.stdout,
            "{\"message\": \"slot s owner is live. remedy: stop it\", \"refusal_class\": \
             \"owner\", \"remedy\": \"stop it; then rerun 'wrkslots recycle' with the required \
             arguments\", \"retryable\": true, \"schema\": 1, \"status\": \"refused\"}\n"
                .replace(" \\\n             ", " ")
        );
        assert!(
            owner.stderr.starts_with("REFUSED: slot s"),
            "{}",
            owner.stderr
        );
        assert!(
            owner.stderr.contains("\nREMEDY: stop it"),
            "{}",
            owner.stderr
        );

        let busy = render_failure(
            &Fail::JournalBusy {
                kind: "recycle".into(),
                pid: 7,
                journal: "ACTIVE.m.journal".into(),
                since: Some("2026-12-16T00:00:00+00:00".into()),
            },
            true,
            String::new(),
        );
        assert_eq!(busy.exit, 75);
        assert!(
            busy.stdout.contains("\"blocking\": true"),
            "{}",
            busy.stdout
        );
        assert!(!busy.stdout.contains("schema"), "{}", busy.stdout);
        assert_eq!(
            busy.stderr,
            "BUSY: busy: live 'recycle' mutation ACTIVE.m.journal by pid 7 since \
             2026-12-16T00:00:00+00:00; retry\n"
                .replace(" \\\n             ", " ")
        );

        let lock = render_failure(
            &Fail::LockBusy("state lock is busy".into()),
            true,
            String::new(),
        );
        assert_eq!(lock.exit, 3);
        assert!(
            lock.stdout.contains("\"reason\": \"lock-busy\""),
            "{}",
            lock.stdout
        );
        assert!(!lock.stdout.contains("schema"), "{}", lock.stdout);

        // Human mode prints no JSON, and hook progress comes first.
        let human = render_failure(
            &Fail::operator("nope".into()),
            false,
            "post-provision hook 1/1 checkout=p: x\n".into(),
        );
        assert!(human.stdout.is_empty());
        assert!(
            human.stderr.starts_with("post-provision hook"),
            "{}",
            human.stderr
        );
    }

    #[test]
    fn assignments_split_once_and_refuse_blanks() {
        let parsed = assignments(&["a=refs/x=y".into()], "base").expect("parsed");
        assert_eq!(parsed["a"], "refs/x=y");
        assert!(assignments(&["a=".into()], "base").is_err());
        assert!(assignments(&["a".into()], "base").is_err());
        assert!(assignments(&["a=1".into(), "a=2".into()], "branch").is_err());
    }

    #[test]
    fn relative_containment_is_component_wise() {
        assert!(path_within_relative("rs/target", "rs/target"));
        assert!(path_within_relative("rs/target/debug", "rs/target"));
        assert!(!path_within_relative("rs/targets", "rs/target"));
    }

    fn bare_args() -> RecycleArgs {
        RecycleArgs {
            slot: "slot01".into(),
            agent: "codex-1".into(),
            to_agent: "muse-2".into(),
            task: "task".into(),
            purpose: "work".into(),
            expected_generation: 1,
            coordinator_authorized: true,
            coordinator_pid: 1,
            base: Vec::new(),
            branch: Vec::new(),
            dry_run: false,
            preflight: false,
            allow_shell_pid: None,
            allow_shell_start_ticks: None,
            allow_shell_boot_id: None,
            allow_shell_executable_device: None,
            allow_shell_executable_inode: None,
        }
    }

    #[test]
    fn shell_flags_name_one_generation_together_or_not_at_all() {
        assert!(allowed_shell_from_args(&bare_args())
            .expect("none")
            .is_none());
        let mut partial = bare_args();
        partial.allow_shell_pid = Some(7);
        let error = allowed_shell_from_args(&partial).unwrap_err().message();
        assert_eq!(
            error,
            "the --allow-shell-* flags name one pane shell and must be given together: \
             --allow-shell-pid, --allow-shell-start-ticks, --allow-shell-boot-id, \
             --allow-shell-executable-device and --allow-shell-executable-inode"
                .replace(" \\\n             ", " ")
        );
        let mut both = bare_args();
        both.preflight = true;
        both.dry_run = true;
        assert_eq!(
            allowed_shell_from_args(&both).unwrap_err().message(),
            "--preflight and --dry-run cannot be combined; --preflight already changes nothing"
        );
        let boot = "123e4567-e89b-12d3-a456-426614174000";
        for spoil in [
            |args: &mut RecycleArgs| args.allow_shell_pid = Some(0),
            |args: &mut RecycleArgs| args.allow_shell_pid = Some(2_147_483_648),
            |args: &mut RecycleArgs| args.allow_shell_start_ticks = Some(0),
            |args: &mut RecycleArgs| args.allow_shell_executable_device = Some(0),
            |args: &mut RecycleArgs| args.allow_shell_executable_inode = Some(-1),
            |args: &mut RecycleArgs| {
                args.allow_shell_boot_id = Some("123E4567-E89B-12D3-A456-426614174000".into());
            },
            |args: &mut RecycleArgs| args.allow_shell_boot_id = Some("not-a-uuid".into()),
        ] {
            let mut args = bare_args();
            args.allow_shell_pid = Some(7);
            args.allow_shell_start_ticks = Some(11);
            args.allow_shell_boot_id = Some(boot.into());
            args.allow_shell_executable_device = Some(3);
            args.allow_shell_executable_inode = Some(5);
            spoil(&mut args);
            assert_eq!(
                allowed_shell_from_args(&args).unwrap_err().message(),
                "--allow-shell-* does not name one process generation: pid, start ticks, \
                 executable device and inode must be positive and the boot id a canonical UUID"
                    .replace(" \\\n                 ", " ")
            );
        }
        let mut args = bare_args();
        args.allow_shell_pid = Some(7);
        args.allow_shell_start_ticks = Some(11);
        args.allow_shell_boot_id = Some(boot.into());
        args.allow_shell_executable_device = Some(3);
        args.allow_shell_executable_inode = Some(5);
        let shell = allowed_shell_from_args(&args)
            .expect("valid")
            .expect("some");
        assert_eq!(
            shell.to_value(),
            json!({
                "pid": 7, "start_ticks": 11, "boot_id": boot,
                "executable_device": 3, "executable_inode": 5,
            })
        );
    }

    #[test]
    fn clean_paths_decode_gits_c_quoting() {
        assert_eq!(decode_clean_path(b"scratch/").unwrap(), b"scratch/");
        // Octal bytes are the UTF-8 of the name on disk.
        assert_eq!(
            decode_clean_path(br#""caf\303\251.log""#).unwrap(),
            "café.log".as_bytes()
        );
        assert_eq!(
            decode_clean_path(br#""a\tb\nc\"d\\e""#).unwrap(),
            b"a\tb\nc\"d\\e"
        );
        // A spelling recycle can't read whole is no path at all.
        for raw in [
            &br#""unterminated"#[..],
            br#""bad\qescape""#,
            br#""short\30""#,
            br#""wide\400""#,
            br#""bare"quote""#,
        ] {
            assert!(decode_clean_path(raw).is_none(), "{raw:?}");
        }
        // The dry and real cleans differ only in their one flag.
        let dry = clean_arguments(true, &["rs/target".into()], &["link".into()]);
        let real = clean_arguments(false, &["rs/target".into()], &["link".into()]);
        assert_eq!(dry[1], "-ndx");
        assert_eq!(real[1], "-fdx");
        assert_eq!(dry[2..], real[2..]);
        assert_eq!(dry[0], real[0]);
    }

    #[test]
    fn clean_difference_holds_prepared_exactly_and_later_phases_to_a_subset() {
        let file = |path: &str, bytes: u64| CleanRecord {
            path: path.into(),
            kind: "file".into(),
            bytes,
            sha256: Some("0".repeat(64)),
        };
        let directory = |path: &str| CleanRecord {
            path: path.into(),
            kind: "directory".into(),
            bytes: 0,
            sha256: None,
        };
        let recorded = CleanManifestRepo {
            name: "product".into(),
            entries: vec![
                CleanEntry {
                    path: "run.log".into(),
                    directory: false,
                },
                CleanEntry {
                    path: "scratch".into(),
                    directory: true,
                },
            ],
            files: vec![
                file("run.log", 3),
                directory("scratch"),
                file("scratch/notes.txt", 4),
            ],
        };
        let same_entries = recorded.entries.clone();
        let same_files = recorded.files.clone();
        assert!(clean_difference(&recorded, &same_entries, &same_files, true).is_none());
        // A new file inside a listed directory leaves the collapsed
        // entries alone, which is why the records judge first.
        let mut grown = same_files.clone();
        grown.push(file("scratch/new.txt", 1));
        assert_eq!(
            clean_difference(&recorded, &same_entries, &grown, true),
            Some(("scratch/new.txt".into(), "appeared"))
        );
        assert_eq!(
            clean_difference(&recorded, &same_entries, &grown, false),
            Some(("scratch/new.txt".into(), "appeared"))
        );
        // An appended log is a different tuple under either rule.
        let mut edited = same_files.clone();
        edited[0].bytes = 9;
        assert_eq!(
            clean_difference(&recorded, &same_entries, &edited, false),
            Some(("run.log".into(), "changed"))
        );
        // Missing paths refuse only before the clean may have started,
        // and the first differing path wins in sorted order.
        assert_eq!(
            clean_difference(&recorded, &[], &[], true),
            Some(("run.log".into(), "disappeared"))
        );
        assert!(clean_difference(&recorded, &[], &[], false).is_none());
        let partial_files = vec![directory("scratch")];
        let partial_entries = vec![CleanEntry {
            path: "scratch".into(),
            directory: true,
        }];
        assert!(clean_difference(&recorded, &partial_entries, &partial_files, false).is_none());
        // Entries speak when the records agree: a directory flag that
        // moved, and a new collapsed entry over a recorded record.
        let mut flagged = same_entries.clone();
        flagged[1].directory = false;
        assert_eq!(
            clean_difference(&recorded, &flagged, &same_files, false),
            Some(("scratch".into(), "changed"))
        );
        // A changed early path beats an appeared later one.
        let mut both = same_files.clone();
        both[0].bytes = 9;
        both.push(file("zzz.txt", 1));
        assert_eq!(
            clean_difference(&recorded, &same_entries, &both, true),
            Some(("run.log".into(), "changed"))
        );
    }

    #[test]
    fn gate_tickets_refuse_strictly_and_in_order() {
        let base =
            std::env::temp_dir().join(format!("wrkslots-recycle-gates-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let slot = base.join("slot");
        let admission = base.join("gate-admission");
        std::fs::create_dir_all(&slot).unwrap();
        let slot = slot.canonicalize().unwrap();
        // No admission directory at all is no gate, as is an empty one.
        assert!(assert_no_gate_at("slot01", &slot, GateContext::Admission, &admission).is_ok());
        std::fs::create_dir_all(admission.join("runs")).unwrap();
        let own = i64::from(std::process::id());
        let write = |folder: &str, name: &str, body: &str| {
            let directory = admission.join(folder);
            std::fs::create_dir_all(&directory).unwrap();
            std::fs::write(directory.join(name), body).unwrap();
        };
        let clear = |folder: &str| {
            let _ = std::fs::remove_dir_all(admission.join(folder));
        };
        // A dead pid's lingering ticket is a finished gate.
        write(
            "runs",
            "dead.json",
            &json!({"pid": 2_147_483_647, "cwd": slot}).to_string(),
        );
        assert!(assert_no_gate_at("slot01", &slot, GateContext::Admission, &admission).is_ok());
        clear("runs");
        // Malformed and wrongly shaped tickets are indeterminate, with
        // the wording each context may claim.
        for body in [
            "{not json".to_string(),
            json!(["a list"]).to_string(),
            json!({"cwd": slot}).to_string(),
            json!({"pid": 0}).to_string(),
            json!({"pid": true}).to_string(),
            json!({"pid": own, "cwd": 7}).to_string(),
            json!({"pid": own, "cwd": Value::Null}).to_string(),
        ] {
            write("queue", "ticket.json", &body);
            let error =
                assert_no_gate_at("slot01", &slot, GateContext::Admission, &admission).unwrap_err();
            assert!(
                error
                    .message()
                    .contains("a gate admission ticket cannot be read (")
                    && error
                        .message()
                        .contains("state: REFUSED -- nothing changed"),
                "{}",
                error.message()
            );
            let error =
                assert_no_gate_at("slot01", &slot, GateContext::Execute, &admission).unwrap_err();
            assert!(
                error.message().contains(
                    "the recycle journal is preserved and nothing was cleaned by this run"
                ) && error.message().contains("run 'wrkslots recover'"),
                "{}",
                error.message()
            );
            clear("queue");
        }
        // A recorded cwd in the slot counts for a live pid that has
        // since moved away, in every folder, deferred included.
        for (folder, state) in [
            ("runs", "running"),
            ("queue", "queued"),
            ("deferred", "deferred"),
        ] {
            write(
                folder,
                "ticket.json",
                &json!({"pid": own, "cwd": slot.join("product")}).to_string(),
            );
            let error =
                assert_no_gate_at("slot01", &slot, GateContext::Admission, &admission).unwrap_err();
            assert_eq!(
                error.message(),
                format!(
                    "slot slot01 has a gate {state} (pid {own}); recycle would clean the tree \
                     under it. state: REFUSED -- nothing changed. remedy: wait for the gate to \
                     finish, then rerun recycle"
                )
                .replace(" \\\n                     ", " ")
            );
            clear(folder);
        }
        // A live ticket elsewhere, recorded and live alike, is no gate
        // here; runs judge before queue, so the running one speaks.
        write(
            "queue",
            "a.json",
            &json!({"pid": own, "cwd": slot}).to_string(),
        );
        write(
            "runs",
            "z.json",
            &json!({"pid": own, "cwd": slot}).to_string(),
        );
        let error =
            assert_no_gate_at("slot01", &slot, GateContext::Execute, &admission).unwrap_err();
        assert!(
            error
                .message()
                .starts_with("slot slot01 has a gate running"),
            "{}",
            error.message()
        );
        clear("runs");
        clear("queue");
        write(
            "runs",
            "ticket.json",
            &json!({"pid": own, "cwd": base}).to_string(),
        );
        assert!(assert_no_gate_at("slot01", &slot, GateContext::Admission, &admission).is_ok());
        std::fs::remove_dir_all(&base).unwrap();
    }
}
