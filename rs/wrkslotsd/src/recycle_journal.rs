//! Recycle recovery-journal validation (#3137), mirroring Python's
//! `_recycle_journal_inputs`.
//!
//! The shape check and recovery share this validation in the Python
//! edition, so a journal status can read is exactly a journal recovery
//! can act on. Cross-checks against the embedded old row live here too:
//! a plan that names other checkouts, or a final row that is not the
//! plan's own next generation, is corrupt state rather than a recovery
//! decision. Nothing here touches the journal's tree; callers expand
//! containing-refs sidecars first (see `classify_journals`), as Python's
//! `_validate_journal_shape` does.

use std::collections::BTreeSet;

use serde_json::{json, Map, Value};

use crate::active_state::{
    as_int, as_list, as_mapping, as_str, exact_keys, identity_from_obj, is_digest, is_sha,
    parse_timestamp, record_from_obj, validate_ignored_summary, validate_ref, Cfg,
};
use crate::config_validate::{validate_hook, validate_name, version_tuple};
use crate::journal_state::journal_forward_compatible;
use crate::status_state::AllowedShell;
use crate::storage_state::py_repr;

type Result<T> = std::result::Result<T, String>;

/// The release whose readers understand a recycle journal. Written as
/// `x.min_wrkslots_version`, so an older reader refuses naming both
/// versions instead of misclassifying a tree that disagrees with its row.
pub(crate) const RECYCLE_MIN_VERSION: &str = "0.17.0";

/// Python `_RECYCLE_JOURNAL_REQUIRED`, sorted: the Rust `exact_keys`
/// reports missing keys in the order it is given, while Python sorts
/// them, so a sorted list keeps the refusal text identical. The
/// top-level `owner` is the wrkslots process doing the recycle (#1121's
/// rule), never the dead agent inside `record`.
pub(crate) const RECYCLE_JOURNAL_REQUIRED: [&str; 27] = [
    "accounting",
    "allowed_shell",
    "checkouts",
    "clean_manifest",
    "coordinator",
    "coordinator_authorized",
    "hook_failure",
    "hook_progress",
    "ignored_archives",
    "ignored_summary",
    "kind",
    "machine",
    "new_agent",
    "owner",
    "phase",
    "post_provision_hooks",
    // One tree snapshot per checkout a hook step has finished or
    // failed for, refreshed around the final submodule update. A hook
    // left "running" has none for its own effects, which is why that
    // one recovery still needs the operator's flag.
    "provisioning_snapshots",
    "purpose",
    "record",
    "recorded_at",
    "release",
    "schema",
    "slot",
    "slot_type",
    // The checkout whose final submodule update was running, or null.
    // The update journals itself per checkout the way a hook does, so
    // a crash inside it resumes instead of asking the operator to
    // restore a submodule head by hand.
    "submodule_update_running",
    "task",
    "x",
];

/// Python `_RECYCLE_JOURNAL_OPTIONAL`.
pub(crate) const RECYCLE_JOURNAL_OPTIONAL: [&str; 1] = ["final_record"];

/// Python `_RECYCLE_PHASES`.
pub(crate) const RECYCLE_PHASES: [&str; 5] =
    ["prepared", "cleaning", "cleaned", "switched", "provisioned"];

/// Python `_recycle_relative_path`: not empty unless `allow_empty`, no
/// leading `/`, no NUL, and no empty, `.` or `..` component.
fn recycle_relative_path(value: &Value, label: &str, allow_empty: bool) -> Result<String> {
    let path = as_str(value, label)?;
    if allow_empty && path.is_empty() {
        return Ok(path.to_owned());
    }
    if path.is_empty()
        || path.starts_with('/')
        || path.contains('\0')
        || path.split('/').any(|part| matches!(part, "" | "." | ".."))
    {
        return Err(format!(
            "{label} is not a safe relative path: {}",
            py_repr(path)
        ));
    }
    Ok(path.to_owned())
}

/// The recorded pane shell, if the caller named one. Recovery needs
/// no flag of its own, so the journal carries the whole generation
/// and the census proves it again -- or drops the exemption when
/// that shell has gone.
pub(crate) fn allowed_shell_from_journal(value: &Value) -> Result<Option<AllowedShell>> {
    if value.is_null() {
        return Ok(None);
    }
    let label = "recycle journal.allowed_shell";
    let shell = as_mapping(value, label)?;
    exact_keys(
        shell,
        &[
            "boot_id",
            "executable_device",
            "executable_inode",
            "pid",
            "start_ticks",
        ],
        &[],
        label,
    )?;
    let pid = as_int(&shell["pid"], &format!("{label}.pid"), 1)?;
    if pid > 2_147_483_647 {
        // Python's `_as_int` maximum keeps the minimum's wording.
        return Err(format!("{label}.pid must be an integer >= 1"));
    }
    let shell = AllowedShell {
        pid,
        start_ticks: as_int(&shell["start_ticks"], &format!("{label}.start_ticks"), 1)?,
        boot_id: as_str(&shell["boot_id"], &format!("{label}.boot_id"))?.to_owned(),
        executable_device: as_int(
            &shell["executable_device"],
            &format!("{label}.executable_device"),
            1,
        )?,
        executable_inode: as_int(
            &shell["executable_inode"],
            &format!("{label}.executable_inode"),
            1,
        )?,
    };
    if !shell.names_one_generation() {
        return Err(
            "recycle journal.allowed_shell does not name one process generation".to_owned(),
        );
    }
    Ok(Some(shell))
}

/// One checkout's plan, as much of it as the cross-checks need.
struct CheckoutPlan {
    name: String,
    old_branch: String,
    new_branch: String,
    base_sha: String,
}

/// The raw checkout objects of one already-validated record. The parsed
/// `CheckoutRec` drops branch, start point, head and containing refs,
/// and the recycle cross-checks need exactly those fields, so they are
/// read from the raw value `record_from_obj` just accepted.
fn raw_checkouts<'a>(record: &'a Value, label: &str) -> Result<Vec<&'a Map<String, Value>>> {
    let raw = as_mapping(record, label)?;
    as_list(&raw["checkouts"], &format!("{label}.checkouts"))?
        .iter()
        .enumerate()
        .map(|(index, item)| as_mapping(item, &format!("{label}.checkouts[{index}]")))
        .collect()
}

/// Python's `_provisioned_from_obj`, rebuilt as `_provisioned_to_obj`
/// writes it, with the path held to a safe relative spelling.
fn snapshot_path(value: &Value, label: &str) -> Result<Value> {
    let raw = as_mapping(value, label)?;
    exact_keys(
        raw,
        &["kind", "path"],
        &[
            "file_count",
            "max_mtime_ns",
            "sha256",
            "target",
            "total_bytes",
        ],
        label,
    )?;
    let kind = as_str(&raw["kind"], &format!("{label}.kind"))?;
    if !matches!(kind, "file" | "symlink" | "directory") {
        return Err(format!("{label}.kind is invalid: {}", py_repr(kind)));
    }
    let path = as_str(&raw["path"], &format!("{label}.path"))?;
    recycle_relative_path(&raw["path"], &format!("{label}.path"), false)?;
    let mut entry = json!({"path": path, "kind": kind});
    if let Some(digest) = raw.get("sha256") {
        let digest = as_str(digest, &format!("{label}.sha256"))?;
        if !is_digest(digest) {
            return Err(format!("{label}.sha256 must be a lowercase SHA-256"));
        }
        entry["sha256"] = json!(digest);
    }
    if let Some(target) = raw.get("target") {
        entry["target"] = json!(as_str(target, &format!("{label}.target"))?);
    }
    for field in ["file_count", "total_bytes", "max_mtime_ns"] {
        if let Some(number) = raw.get(field) {
            entry[field] = json!(as_int(number, &format!("{label}.{field}"), 0)?);
        }
    }
    Ok(entry)
}

fn snapshot_paths(value: &Value, label: &str) -> Result<Vec<Value>> {
    let paths = as_list(value, label)?
        .iter()
        .enumerate()
        .map(|(index, item)| snapshot_path(item, &format!("{label}[{index}]")))
        .collect::<Result<Vec<_>>>()?;
    let names: Vec<&str> = paths
        .iter()
        .map(|item| item["path"].as_str().unwrap_or_default())
        .collect();
    let mut sorted = names.clone();
    sorted.sort_unstable();
    sorted.dedup();
    if names != sorted {
        return Err(format!("{label} aren't sorted by path once each"));
    }
    Ok(paths)
}

/// One journaled tree snapshot, validated whole and rebuilt, as
/// Python's `_recycle_snapshot_from_obj`. The rebuild is what recovery
/// compares a fresh snapshot against, so a field the validator didn't
/// understand can't ride along.
pub(crate) fn recycle_snapshot_from_obj(value: &Value, label: &str) -> Result<Value> {
    let entry = as_mapping(value, label)?;
    exact_keys(
        entry,
        &["checkout", "provisioned", "repositories"],
        &[],
        label,
    )?;
    let checkout = validate_name(
        as_str(&entry["checkout"], &format!("{label}.checkout"))?,
        "checkout name",
    )?;
    let provisioned = snapshot_paths(&entry["provisioned"], &format!("{label}.provisioned"))?;
    let mut repositories: Vec<Value> = Vec::new();
    for (index, item) in as_list(&entry["repositories"], &format!("{label}.repositories"))?
        .iter()
        .enumerate()
    {
        let repo_label = format!("{label}.repositories[{index}]");
        let repo = as_mapping(item, &repo_label)?;
        exact_keys(
            repo,
            &[
                "head",
                "index_flags",
                "operations",
                "relative",
                "tracked",
                "untracked",
            ],
            &[],
            &repo_label,
        )?;
        let relative =
            recycle_relative_path(&repo["relative"], &format!("{repo_label}.relative"), true)?;
        let head = as_str(&repo["head"], &format!("{repo_label}.head"))?;
        if !is_sha(head) {
            return Err(format!("{repo_label}.head must be a full lowercase commit"));
        }
        let operations = as_list(&repo["operations"], &format!("{repo_label}.operations"))?
            .iter()
            .enumerate()
            .map(|(name_index, name)| {
                as_str(name, &format!("{repo_label}.operations[{name_index}]")).map(str::to_owned)
            })
            .collect::<Result<Vec<_>>>()?;
        let mut sorted = operations.clone();
        sorted.sort_unstable();
        sorted.dedup();
        if operations != sorted
            || operations
                .iter()
                .any(|name| !crate::finish_write::OPERATION_STATE_NAMES.contains(&name.as_str()))
        {
            return Err(format!(
                "{repo_label}.operations aren't Git operation states once each"
            ));
        }
        let index_flags = as_list(&repo["index_flags"], &format!("{repo_label}.index_flags"))?
            .iter()
            .enumerate()
            .map(|(line_index, line)| {
                as_str(line, &format!("{repo_label}.index_flags[{line_index}]")).map(str::to_owned)
            })
            .collect::<Result<Vec<_>>>()?;
        if index_flags.iter().any(|line| {
            line.len() < 3 || line.as_bytes().get(1) != Some(&b' ') || line.contains('\n')
        }) || index_flags.iter().collect::<BTreeSet<_>>().len() != index_flags.len()
        {
            return Err(format!(
                "{repo_label}.index_flags aren't index lines once each"
            ));
        }
        let mut tracked: Vec<Value> = Vec::new();
        for (line_index, raw_line) in as_list(&repo["tracked"], &format!("{repo_label}.tracked"))?
            .iter()
            .enumerate()
        {
            let line_label = format!("{repo_label}.tracked[{line_index}]");
            let tracked_entry = as_mapping(raw_line, &line_label)?;
            exact_keys(tracked_entry, &["line", "state"], &[], &line_label)?;
            let line = as_str(&tracked_entry["line"], &format!("{line_label}.line"))?;
            if !(line.starts_with("1 ") || line.starts_with("2 ") || line.starts_with("u "))
                || line.contains('\n')
                || crate::finish_write::status_line_path(line).is_none()
            {
                return Err(format!("{line_label}.line is not a tracked status line"));
            }
            let state = &tracked_entry["state"];
            tracked.push(json!({
                "line": line,
                "state": if state.is_null() {
                    Value::Null
                } else {
                    snapshot_path(state, &format!("{line_label}.state"))?
                },
            }));
        }
        let lines: Vec<&str> = tracked
            .iter()
            .map(|item| item["line"].as_str().unwrap_or_default())
            .collect();
        if lines.iter().collect::<BTreeSet<_>>().len() != lines.len() {
            return Err(format!("{repo_label}.tracked names one status line twice"));
        }
        repositories.push(json!({
            "relative": relative,
            "head": head,
            "operations": operations,
            "index_flags": index_flags,
            "tracked": tracked,
            "untracked": snapshot_paths(&repo["untracked"], &format!("{repo_label}.untracked"))?,
        }));
    }
    let relatives: Vec<&str> = repositories
        .iter()
        .map(|item| item["relative"].as_str().unwrap_or_default())
        .collect();
    let mut sorted = relatives.clone();
    sorted.sort_unstable();
    sorted.dedup();
    if relatives.first().is_none_or(|first| !first.is_empty()) || relatives != sorted {
        return Err(format!(
            "{label}.repositories don't start with the checkout itself, once each"
        ));
    }
    Ok(json!({
        "checkout": checkout,
        "provisioned": provisioned,
        "repositories": repositories,
    }))
}

/// Validate one recycle journal whole, without touching its tree:
/// Python's `_recycle_journal_inputs`, check for check and in its order.
///
/// Like the Python function this does not check `schema` or `kind` itself
/// (shape validation and recover already did), it does not validate the
/// `release` mapping beyond its being an object or null, and it does not
/// check phases for monotonicity: a `prepared` journal with hooks
/// complete parses, and execution judges it against what Git shows.
pub(crate) fn validate_recycle_journal(raw: &Map<String, Value>) -> Result<()> {
    journal_forward_compatible(raw, "recycle journal")?;
    exact_keys(
        raw,
        &RECYCLE_JOURNAL_REQUIRED,
        &RECYCLE_JOURNAL_OPTIONAL,
        "recycle journal",
    )?;
    let extension = as_mapping(&raw["x"], "recycle journal.x")?;
    let required = as_str(
        extension
            .get("min_wrkslots_version")
            .unwrap_or(&Value::Null),
        "recycle journal.x.min_wrkslots_version",
    )?;
    if version_tuple(required, "recycle journal.x.min_wrkslots_version")?
        < version_tuple(RECYCLE_MIN_VERSION, "recycle minimum version")?
    {
        return Err(format!(
            "recycle journal requires only wrkslots {required}, below the \
             {RECYCLE_MIN_VERSION} that understands it"
        ));
    }
    let machine = as_str(&raw["machine"], "recycle journal.machine")?;
    let slot = validate_name(as_str(&raw["slot"], "recycle journal.slot")?, "slot")?;
    if as_str(&raw["slot_type"], "recycle journal.slot_type")? != "agent" {
        return Err("recycle journal does not name an agent slot".to_owned());
    }
    parse_timestamp(
        as_str(&raw["recorded_at"], "recycle journal.recorded_at")?,
        "recycle journal.recorded_at",
    )?;
    let phase = as_str(&raw["phase"], "recycle journal.phase")?;
    if !RECYCLE_PHASES.contains(&phase) {
        return Err(format!("unknown recycle phase {}", py_repr(phase)));
    }
    if identity_from_obj(&raw["owner"], "recycle journal.owner")?.is_none() {
        return Err("recycle journal records no acting process".to_owned());
    }
    if identity_from_obj(&raw["coordinator"], "recycle journal.coordinator")?.is_none() {
        return Err("recycle journal has no coordinator".to_owned());
    }
    if raw["coordinator_authorized"] != Value::Bool(true) {
        return Err("recycle journal was not coordinator-authorized".to_owned());
    }
    let record = record_from_obj(&raw["record"], "recycle journal.record")?;
    if record.machine != machine || record.slot != slot {
        return Err("recycle journal record does not match its shard or slot".to_owned());
    }
    // `owner`, `import_source` and `task_scope` aren't on `RecordRec`'s
    // public surface; the normalized copy answers for them (a null
    // import source is removed there, a present task scope was just
    // validated as an object).
    let record_raw = as_mapping(&raw["record"], "recycle journal.record")?;
    if record.slot_type != "agent"
        || record_raw["owner"].is_null()
        || record.normalized.get("import_source").is_some()
        || record.checkouts.is_empty()
        || record.checkouts.iter().any(|item| item.vcs != "git")
    {
        return Err("recycle journal record is not a recyclable agent slot".to_owned());
    }
    let new_agent = validate_name(
        as_str(&raw["new_agent"], "recycle journal.new_agent")?,
        "agent",
    )?;
    crate::adopt_write::validate_agent_name(&new_agent)?;
    let task = as_str(&raw["task"], "recycle journal.task")?;
    let purpose = as_str(&raw["purpose"], "recycle journal.purpose")?;
    if task.trim().is_empty() || purpose.trim().is_empty() {
        return Err("recycle journal has an empty task or purpose".to_owned());
    }

    let mut checkouts: Vec<CheckoutPlan> = Vec::new();
    let mut repository_names: Vec<String> = Vec::new();
    for (index, item) in as_list(&raw["checkouts"], "recycle journal.checkouts")?
        .iter()
        .enumerate()
    {
        let label = format!("recycle journal.checkouts[{index}]");
        let entry = as_mapping(item, &label)?;
        exact_keys(
            entry,
            &[
                "base_ref",
                "base_sha",
                "name",
                "new_branch",
                "old_branch",
                "old_head",
                "repositories",
            ],
            &[],
            &label,
        )?;
        let name = validate_name(
            as_str(&entry["name"], &format!("{label}.name"))?,
            "checkout name",
        )?;
        let old_branch = as_str(&entry["old_branch"], &format!("{label}.old_branch"))?;
        validate_ref(old_branch, "branch")?;
        let new_branch = as_str(&entry["new_branch"], &format!("{label}.new_branch"))?;
        validate_ref(new_branch, "branch")?;
        validate_ref(
            as_str(&entry["base_ref"], &format!("{label}.base_ref"))?,
            "base ref",
        )?;
        let old_head = as_str(&entry["old_head"], &format!("{label}.old_head"))?;
        let base_sha = as_str(&entry["base_sha"], &format!("{label}.base_sha"))?;
        if !is_sha(old_head) || !is_sha(base_sha) {
            return Err(format!("{label} does not name full lowercase Git commits"));
        }
        if new_branch == old_branch {
            return Err(format!("{label} recycles onto its own old branch"));
        }
        let mut relatives: Vec<String> = Vec::new();
        for (repo_index, repo_item) in
            as_list(&entry["repositories"], &format!("{label}.repositories"))?
                .iter()
                .enumerate()
        {
            let repo_label = format!("{label}.repositories[{repo_index}]");
            let repo = as_mapping(repo_item, &repo_label)?;
            exact_keys(
                repo,
                &["kept_caches", "kept_symlinks", "name", "relative"],
                &[],
                &repo_label,
            )?;
            let relative =
                recycle_relative_path(&repo["relative"], &format!("{repo_label}.relative"), true)?;
            let repo_name = as_str(&repo["name"], &format!("{repo_label}.name"))?;
            let expected = if relative.is_empty() {
                name.clone()
            } else {
                format!("{name}/{relative}")
            };
            if repo_name != expected {
                return Err(format!("{repo_label} does not sit inside checkout {name}"));
            }
            let mut kept: Vec<String> = Vec::new();
            for (cache_index, value) in
                as_list(&repo["kept_caches"], &format!("{repo_label}.kept_caches"))?
                    .iter()
                    .enumerate()
            {
                kept.push(recycle_relative_path(
                    value,
                    &format!("{repo_label}.kept_caches[{cache_index}]"),
                    false,
                )?);
            }
            for (link_index, link_item) in as_list(
                &repo["kept_symlinks"],
                &format!("{repo_label}.kept_symlinks"),
            )?
            .iter()
            .enumerate()
            {
                let link_label = format!("{repo_label}.kept_symlinks[{link_index}]");
                let link = as_mapping(link_item, &link_label)?;
                exact_keys(link, &["path", "target"], &[], &link_label)?;
                let target = as_str(&link["target"], &format!("{link_label}.target"))?;
                if target.is_empty() {
                    return Err(format!("{link_label} has an empty symlink target"));
                }
                kept.push(recycle_relative_path(
                    &link["path"],
                    &format!("{link_label}.path"),
                    false,
                )?);
            }
            if kept.iter().collect::<BTreeSet<_>>().len() != kept.len() {
                return Err(format!("{repo_label} keeps one path twice"));
            }
            relatives.push(relative);
            repository_names.push(repo_name.to_owned());
        }
        if relatives.first().is_none_or(|first| !first.is_empty()) {
            return Err(format!("{label} does not start with the checkout itself"));
        }
        if relatives.iter().collect::<BTreeSet<_>>().len() != relatives.len() {
            return Err(format!("{label} names one repository twice"));
        }
        checkouts.push(CheckoutPlan {
            name,
            old_branch: old_branch.to_owned(),
            new_branch: new_branch.to_owned(),
            base_sha: base_sha.to_owned(),
        });
    }
    if checkouts.iter().map(|item| &item.name).collect::<Vec<_>>()
        != record
            .checkouts
            .iter()
            .map(|item| &item.name)
            .collect::<Vec<_>>()
    {
        return Err(
            "recycle journal plan does not cover the record's checkouts in order".to_owned(),
        );
    }
    let old_checkouts = raw_checkouts(&raw["record"], "recycle journal.record")?;
    for (plan, checkout) in checkouts.iter().zip(&old_checkouts) {
        if checkout.get("branch").and_then(Value::as_str) != Some(plan.old_branch.as_str()) {
            return Err(format!(
                "recycle journal plan for {} does not start on the recorded branch",
                plan.name
            ));
        }
    }

    let accounting = as_mapping(&raw["accounting"], "recycle journal.accounting")?;
    exact_keys(
        accounting,
        &["landed", "open", "unaccounted"],
        &[],
        "recycle journal.accounting",
    )?;
    as_int(
        &accounting["landed"],
        "recycle journal.accounting.landed",
        0,
    )?;
    as_int(&accounting["open"], "recycle journal.accounting.open", 0)?;
    if as_int(
        &accounting["unaccounted"],
        "recycle journal.accounting.unaccounted",
        0,
    )? != 0
    {
        return Err("recycle journal records unaccounted commits".to_owned());
    }

    let mut archived: Vec<String> = Vec::new();
    for (index, item) in as_list(&raw["ignored_archives"], "recycle journal.ignored_archives")?
        .iter()
        .enumerate()
    {
        let label = format!("recycle journal.ignored_archives[{index}]");
        let entry = as_mapping(item, &label)?;
        exact_keys(
            entry,
            &["archive_root", "bytes", "checkout", "path", "sha256"],
            &[],
            &label,
        )?;
        let digest = as_str(&entry["sha256"], &format!("{label}.sha256"))?;
        if !is_digest(digest) {
            return Err(format!(
                "{label} holds an invalid sha256: {}",
                py_repr(digest)
            ));
        }
        // `checkout` holds a repository name, so a submodule archive
        // reads `product/component`.
        let archive_checkout = as_str(&entry["checkout"], &format!("{label}.checkout"))?;
        if !repository_names.iter().any(|name| name == archive_checkout) {
            return Err(format!("{label} names a repository outside the plan"));
        }
        as_str(&entry["archive_root"], &format!("{label}.archive_root"))?;
        recycle_relative_path(&entry["path"], &format!("{label}.path"), false)?;
        as_int(&entry["bytes"], &format!("{label}.bytes"), 0)?;
        archived.push(archive_checkout.to_owned());
    }
    if archived.iter().collect::<BTreeSet<_>>().len() != archived.len() {
        return Err("recycle journal archives one repository twice".to_owned());
    }
    let summary = if raw["ignored_summary"].is_null() {
        None
    } else {
        validate_ignored_summary(&raw["ignored_summary"], "recycle journal")?;
        Some(as_mapping(
            &raw["ignored_summary"],
            "recycle journal.ignored_summary",
        )?)
    };
    if archived.is_empty() == summary.is_some() {
        return Err("recycle journal ignored archives do not match their summary".to_owned());
    }
    if let Some(summary) = summary {
        let count = as_int(
            &summary["count"],
            "recycle journal.ignored_summary.count",
            0,
        )?;
        let dispositions = as_mapping(
            &summary["dispositions"],
            "recycle journal.ignored_summary.dispositions",
        )?;
        if dispositions.len() != 1
            || dispositions.get("archived").and_then(Value::as_i64) != Some(count)
        {
            return Err("recycle journal ignored files were not all archived".to_owned());
        }
    }
    allowed_shell_from_journal(&raw["allowed_shell"])?;
    // The clean manifest receipt, always present: the delete set may
    // be empty, but execute still has a recorded set to recheck.
    let clean_manifest = as_mapping(&raw["clean_manifest"], "recycle journal.clean_manifest")?;
    exact_keys(
        clean_manifest,
        &["archive_root", "bytes", "count", "path", "sha256"],
        &[],
        "recycle journal.clean_manifest",
    )?;
    let clean_digest = as_str(
        &clean_manifest["sha256"],
        "recycle journal.clean_manifest.sha256",
    )?;
    if !is_digest(clean_digest) {
        return Err(format!(
            "recycle journal.clean_manifest holds an invalid sha256: {}",
            py_repr(clean_digest)
        ));
    }
    as_str(
        &clean_manifest["archive_root"],
        "recycle journal.clean_manifest.archive_root",
    )?;
    recycle_relative_path(
        &clean_manifest["path"],
        "recycle journal.clean_manifest.path",
        false,
    )?;
    as_int(
        &clean_manifest["bytes"],
        "recycle journal.clean_manifest.bytes",
        0,
    )?;
    as_int(
        &clean_manifest["count"],
        "recycle journal.clean_manifest.count",
        0,
    )?;
    if !raw["release"].is_null() {
        as_mapping(&raw["release"], "recycle journal.release")?;
    }

    let mut hooks: Vec<String> = Vec::new();
    for (index, item) in as_list(
        &raw["post_provision_hooks"],
        "recycle journal.post_provision_hooks",
    )?
    .iter()
    .enumerate()
    {
        // Duplicates are allowed (`unique=False` in Python).
        hooks.push(validate_hook(as_str(
            item,
            &format!("recycle journal.post_provision_hooks[{index}]"),
        )?)?);
    }
    let hook_progress = as_int(&raw["hook_progress"], "recycle journal.hook_progress", 0)?;
    let total_steps = checkouts.len() * hooks.len();
    if hook_progress > total_steps as i64 {
        return Err("recycle journal hook progress exceeds its hook plan".to_owned());
    }
    let mut failure_status: Option<&str> = None;
    if !raw["hook_failure"].is_null() {
        let failure = as_mapping(&raw["hook_failure"], "recycle journal.hook_failure")?;
        exact_keys(
            failure,
            &["checkout", "command", "hook_index", "status"],
            &["detail", "returncode"],
            "recycle journal.hook_failure",
        )?;
        let status = as_str(&failure["status"], "recycle journal.hook_failure.status")?;
        if !matches!(status, "running" | "failed" | "failed-to-start") {
            return Err("recycle journal has an unknown hook failure status".to_owned());
        }
        if hooks.is_empty() || hook_progress >= total_steps as i64 {
            return Err("recycle journal records a failed hook after hook completion".to_owned());
        }
        // Steps are checkout-major, so progress names one exact hook.
        let progress = hook_progress as usize;
        let expected_checkout = &checkouts[progress / hooks.len()].name;
        let expected_index = progress % hooks.len();
        if as_str(
            &failure["checkout"],
            "recycle journal.hook_failure.checkout",
        )? != expected_checkout
            || as_int(
                &failure["hook_index"],
                "recycle journal.hook_failure.hook_index",
                0,
            )? != expected_index as i64
            || as_str(&failure["command"], "recycle journal.hook_failure.command")?
                != hooks[expected_index]
        {
            return Err("recycle journal hook failure does not match its progress".to_owned());
        }
        match status {
            "running" => {
                if failure.contains_key("returncode") || failure.contains_key("detail") {
                    return Err(
                        "running recycle hook records impossible completion details".to_owned()
                    );
                }
            }
            "failed" => {
                let returncode = failure.get("returncode");
                let nonzero_int = matches!(returncode, Some(Value::Number(number))
                    if number.as_i64().is_some_and(|value| value != 0)
                        || number.as_u64().is_some_and(|value| value != 0));
                if !nonzero_int || failure.contains_key("detail") {
                    return Err("failed recycle hook has invalid completion details".to_owned());
                }
            }
            _ => {
                // Python short-circuits: a present returncode refuses
                // without reading `detail`, and a missing detail is the
                // primitive "must be a string", not this refusal.
                if failure.contains_key("returncode")
                    || as_str(
                        failure.get("detail").unwrap_or(&Value::Null),
                        "recycle journal.hook_failure.detail",
                    )?
                    .trim()
                    .is_empty()
                {
                    return Err(
                        "failed-to-start recycle hook has invalid completion details".to_owned(),
                    );
                }
            }
        }
        failure_status = Some(status);
    }

    let mut submodule_update_running: Option<&str> = None;
    if !raw["submodule_update_running"].is_null() {
        let running = as_str(
            &raw["submodule_update_running"],
            "recycle journal.submodule_update_running",
        )?;
        if !checkouts.iter().any(|item| item.name == running)
            || hook_progress != total_steps as i64
            || failure_status.is_some()
        {
            return Err(
                "recycle journal submodule update does not match its hook progress".to_owned(),
            );
        }
        submodule_update_running = Some(running);
    }

    let mut final_provisioned: Option<Vec<Value>> = None;
    if let Some(final_value) = raw.get("final_record") {
        let final_record = record_from_obj(final_value, "recycle journal.final_record")?;
        if phase != "provisioned"
            || hook_progress != total_steps as i64
            || failure_status.is_some()
            || submodule_update_running.is_some()
        {
            return Err(
                "recycle journal records a final row before provisioning finished".to_owned(),
            );
        }
        let final_raw = as_mapping(final_value, "recycle journal.final_record")?;
        if final_record.slot != slot
            || final_record.machine != machine
            || final_record.slot_type != "agent"
            || final_record.agent != new_agent
            || final_record.task != task
            || final_record.purpose != purpose
            || record.generation.checked_add(1) != Some(final_record.generation)
            || !final_raw["owner"].is_null()
            || final_raw.contains_key("task_scope")
            || !final_raw["handoff"].is_null()
            || final_record
                .checkouts
                .iter()
                .map(|item| &item.name)
                .collect::<Vec<_>>()
                != checkouts.iter().map(|item| &item.name).collect::<Vec<_>>()
        {
            return Err("recycle journal final row is not the plan's next generation".to_owned());
        }
        let new_checkouts = raw_checkouts(final_value, "recycle journal.final_record")?;
        for ((plan, old), new) in checkouts.iter().zip(&old_checkouts).zip(&new_checkouts) {
            let same = [
                "path",
                "repository",
                "remote",
                "remote_url_sha256",
                "landed_ref",
                "vcs",
            ]
            .iter()
            .all(|key| new.get(*key) == old.get(*key));
            if !same
                || new.get("branch").and_then(Value::as_str) != Some(plan.new_branch.as_str())
                || new.get("start_point").and_then(Value::as_str) != Some(plan.base_sha.as_str())
                || new.get("head").and_then(Value::as_str) != Some(plan.base_sha.as_str())
                || !new
                    .get("containing_remote_refs")
                    .and_then(Value::as_array)
                    .is_some_and(|refs| refs.is_empty())
            {
                return Err(format!(
                    "recycle journal final checkout {} differs from its plan",
                    plan.name
                ));
            }
        }
        final_provisioned = Some(
            new_checkouts
                .iter()
                .enumerate()
                .map(|(index, new)| {
                    snapshot_paths(
                        new.get("provisioned").unwrap_or(&json!([])),
                        &format!("recycle journal.final_record.checkouts[{index}].provisioned"),
                    )
                    .map(Value::Array)
                })
                .collect::<Result<Vec<_>>>()?,
        );
    } else if phase == "provisioned" {
        return Err("recycle journal reached provisioning without a final row".to_owned());
    }
    let snapshots = as_list(
        &raw["provisioning_snapshots"],
        "recycle journal.provisioning_snapshots",
    )?
    .iter()
    .enumerate()
    .map(|(index, item)| {
        recycle_snapshot_from_obj(
            item,
            &format!("recycle journal.provisioning_snapshots[{index}]"),
        )
    })
    .collect::<Result<Vec<_>>>()?;
    let snapshot_names: Vec<&str> = snapshots
        .iter()
        .map(|item| item["checkout"].as_str().unwrap_or_default())
        .collect();
    // A snapshot exists exactly where a step's outcome was journaled:
    // every checkout a step finished or failed for, and every checkout
    // once the final row exists. The checkout a "running" step names
    // keeps only the snapshot of its step before, and a checkout no
    // hook has reached keeps none, because recovery still judges that
    // tree against what the switch left.
    let expected: Vec<&str> = checkouts
        .iter()
        .enumerate()
        .filter(|(index, _)| {
            let finished = !hooks.is_empty() && hook_progress > (*index * hooks.len()) as i64;
            let failed = !hooks.is_empty()
                && matches!(failure_status, Some("failed" | "failed-to-start"))
                && (hook_progress as usize) / hooks.len() == *index;
            finished || failed || final_provisioned.is_some()
        })
        .map(|(_, plan)| plan.name.as_str())
        .collect();
    // Provisioning's last submodule update snapshots each checkout
    // before and after it runs, which is also how a recycle with no
    // hooks at all gets snapshots to judge its final row against: a
    // plan-order prefix, the running checkout included, since the
    // update reaches the checkouts in that order.
    let checkout_names: Vec<&str> = checkouts.iter().map(|item| item.name.as_str()).collect();
    let finished_provisioning = hook_progress == total_steps as i64
        && failure_status.is_none()
        && snapshot_names == checkout_names;
    let update_snapshots = hooks.is_empty()
        && snapshot_names.len() <= checkout_names.len()
        && snapshot_names == checkout_names[..snapshot_names.len()];
    if snapshot_names != expected && !finished_provisioning && !update_snapshots {
        return Err(
            "recycle journal provisioning snapshots do not match its hook progress".to_owned(),
        );
    }
    if let Some(running) = submodule_update_running {
        if !snapshot_names.contains(&running) {
            return Err(
                "recycle journal submodule update names a checkout with no snapshot".to_owned(),
            );
        }
    }
    if let Some(final_provisioned) = &final_provisioned {
        for ((plan, provisioned), snapshot) in
            checkouts.iter().zip(final_provisioned).zip(&snapshots)
        {
            if provisioned != &snapshot["provisioned"] {
                return Err(format!(
                    "recycle journal final checkout {} differs from its snapshot",
                    plan.name
                ));
            }
        }
    }
    Ok(())
}

/// More containing refs than this go to a sidecar file (#1757).
const CONTAINING_REFS_INLINE_LIMIT: usize = 64;
const CONTAINING_REFS_SIDECAR_DIR: &str = "containing-refs";

/// Move one bulky containment inventory out of a journal (#1757,
/// Python's `_sidecar_containing_refs`).
///
/// Up to the inline limit the list stays in the journal. Beyond it the
/// full list is written and fsynced to a digest-named side file under
/// the control directory before the journal that references it, and the
/// journal keeps the first inline entries plus the sidecar digest,
/// count and path. The side file is content-addressed, so journals
/// sharing a HEAD share it, and an existing one is left as it stands.
fn sidecar_containing_refs(
    cfg: &Cfg,
    config: &Value,
    holder: &mut Map<String, Value>,
) -> Result<()> {
    let Some(refs) = holder
        .get("containing_remote_refs")
        .and_then(Value::as_array)
    else {
        return Ok(());
    };
    if refs.len() <= CONTAINING_REFS_INLINE_LIMIT {
        return Ok(());
    }
    if crate::remove_write::writer_ceiling(config) < 2 {
        // The sidecar key is level 2 (#1788): below the ceiling the full
        // list stays inline, the equally checked older form.
        return Ok(());
    }
    let refs = refs.clone();
    let canonical = crate::canonical::canonical_json(&Value::Array(refs.clone()))
        .map_err(|error| error.to_string())?;
    let digest = {
        use sha2::{Digest as _, Sha256};
        format!("{:x}", Sha256::digest(canonical.as_bytes()))
    };
    let path = cfg
        .control
        .join(CONTAINING_REFS_SIDECAR_DIR)
        .join(format!("{digest}.json"));
    if !path.exists() && !path.is_symlink() {
        crate::ensure_states::atomic_write_bytes(&path, format!("{canonical}\n").as_bytes())?;
    }
    holder.insert(
        "containing_remote_refs".to_owned(),
        Value::Array(refs[..CONTAINING_REFS_INLINE_LIMIT].to_vec()),
    );
    holder.insert(
        "containing_remote_refs_sidecar".to_owned(),
        json!({
            "sha256": digest,
            "count": refs.len(),
            "path": format!("{CONTAINING_REFS_SIDECAR_DIR}/{digest}.json"),
        }),
    );
    Ok(())
}

/// The on-disk form of one recycle journal (#1757, Python's
/// `_shrink_finish_journal` for this kind): side files first.
///
/// Every recycle write shrinks through here, before the progress event
/// and the journal file that reference the sidecars, and both copies
/// take the returned map so provenance comparisons keep matching. Both
/// embedded rows get the treatment, as does a `salvage` list if one is
/// ever present. A payload that isn't a recycle journal comes back
/// unchanged, as in Python.
#[allow(dead_code)] // the recycle writer lands next; readers don't shrink
pub(crate) fn shrink_recycle_journal(
    cfg: &Cfg,
    config: &Value,
    payload: &Map<String, Value>,
) -> Result<Map<String, Value>> {
    let mut shrunk = payload.clone();
    if shrunk.get("kind").and_then(Value::as_str) != Some("recycle") {
        return Ok(shrunk);
    }
    for record_key in ["record", "final_record"] {
        if let Some(checkouts) = shrunk
            .get_mut(record_key)
            .and_then(Value::as_object_mut)
            .and_then(|record| record.get_mut("checkouts"))
            .and_then(Value::as_array_mut)
        {
            for checkout in checkouts {
                if let Some(holder) = checkout.as_object_mut() {
                    sidecar_containing_refs(cfg, config, holder)?;
                }
            }
        }
    }
    if let Some(salvage) = shrunk.get_mut("salvage").and_then(Value::as_array_mut) {
        for entry in salvage {
            if let Some(holder) = entry.as_object_mut() {
                sidecar_containing_refs(cfg, config, holder)?;
            }
        }
    }
    Ok(shrunk)
}
