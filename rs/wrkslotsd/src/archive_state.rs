//! `ARCHIVED.<machine>.json` validation parity: read one archived-slot shard.
//!
//! Reproduces the existing archive loader for a fixture root: strict JSON
//! reading with symlink refusal, exact keys, per-record retirement evidence
//! checks, historical-import consistency, and checkout path/authority
//! against the validated configuration, emitting records as stored.
//! Read-only; no repository or storage existence is inspected.

use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::active_state::{
    as_int, as_list, as_mapping, as_str, checkout_from_obj, exact_keys,
    historical_task_and_purpose, import_from_obj, landed_ref_for_remote, load_cfg, parse_timestamp,
    slot_directory, Cfg,
};
use crate::config_validate::{refuse_symlink, validate_layout, validate_name};

type Result<T> = std::result::Result<T, String>;

const SCHEMA: i64 = 2;

pub(crate) fn normalize_archive_value(
    cfg: &Cfg,
    value: &Value,
    selected: &str,
    label_prefix: &str,
) -> Result<Value> {
    Ok(archive_from_obj(cfg, value, selected, label_prefix)?.0)
}

fn archive_from_obj(
    cfg: &Cfg,
    value: &Value,
    selected: &str,
    label_prefix: &str,
) -> Result<(Value, Vec<Value>)> {
    let raw = as_mapping(value, label_prefix)?;
    exact_keys(
        raw,
        &["schema", "machine", "revision", "records"],
        &[],
        "archive state",
    )?;
    if as_int(&raw["schema"], "archive state.schema", 0)? != SCHEMA {
        return Err(format!(
            "unsupported archive state schema in {label_prefix}"
        ));
    }
    let actual_machine = as_str(&raw["machine"], "archive state.machine")?;
    if actual_machine != selected {
        return Err(format!(
            "archive state machine mismatch: filename says {selected}, content says {actual_machine}"
        ));
    }
    let mut records: Vec<Value> = Vec::new();
    let mut quarantined: Vec<Value> = Vec::new();
    let mut quarantined_raw: Vec<Value> = Vec::new();
    let mut archive_ids: Vec<String> = Vec::new();
    let mut archived_slots: Vec<String> = Vec::new();
    'records: for (index, item) in as_list(&raw["records"], "archive state.records")?
        .iter()
        .enumerate()
    {
        let label = format!("archive state.records[{index}]");
        let mapping = as_mapping(item, &label)?;
        exact_keys(
            mapping,
            &[
                "archive_id",
                "slot",
                "agent",
                "task",
                "purpose",
                "machine",
                "generation",
                "created_at",
                "finished_at",
                "mode",
                "actor",
                "physical_storage",
                "validation",
                "limitations",
                "continuation",
                "checkouts",
            ],
            crate::schema::ARCHIVE_RECORD_OPTIONAL,
            &label,
        )?;
        let archive_id = as_str(&mapping["archive_id"], &format!("{label}.archive_id"))?;
        if archive_ids.iter().any(|seen| seen == archive_id) {
            return Err(format!(
                "duplicate archive_id in {label_prefix}: {archive_id}"
            ));
        }
        archive_ids.push(archive_id.to_owned());
        let slot = validate_name(
            as_str(&mapping["slot"], &format!("{label}.slot"))?,
            "archived slot",
        )?;
        if archived_slots.contains(&slot) {
            return Err(format!("duplicate archived slot in {label_prefix}: {slot}"));
        }
        archived_slots.push(slot.clone());
        let agent = validate_name(
            as_str(&mapping["agent"], &format!("{label}.agent"))?,
            "archived agent",
        )?;
        let task = as_str(&mapping["task"], &format!("{label}.task"))?;
        let purpose = as_str(&mapping["purpose"], &format!("{label}.purpose"))?;
        if task.is_empty() || purpose.is_empty() {
            return Err(format!("{label} has an empty task or purpose"));
        }
        let slot_type = match mapping.get("slot_type") {
            None => "agent".to_owned(),
            Some(value) => as_str(value, &format!("{label}.slot_type"))?.to_owned(),
        };
        if !matches!(slot_type.as_str(), "agent" | "validate") {
            return Err(format!("{label}.slot_type must be one of agent, validate"));
        }
        let record_layout = match mapping.get("layout") {
            None => cfg.layout.clone(),
            Some(value) => validate_layout(as_str(value, &format!("{label}.layout"))?)?,
        };
        let import_source = import_from_obj(
            mapping.get("import_source"),
            &format!("{label}.import_source"),
        )?;
        if let Some(salvage) = mapping.get("salvage") {
            for (salvage_index, item) in as_list(salvage, &format!("{label}.salvage"))?
                .iter()
                .enumerate()
            {
                as_mapping(item, &format!("{label}.salvage[{salvage_index}]"))?;
            }
        }
        let record_machine = as_str(&mapping["machine"], &format!("{label}.machine"))?;
        if record_machine != selected {
            return Err(format!(
                "archived slot {slot} says machine {record_machine}, expected {selected}"
            ));
        }
        let generation = as_int(&mapping["generation"], &format!("{label}.generation"), 1)?;
        let created_at = as_str(&mapping["created_at"], &format!("{label}.created_at"))?;
        parse_timestamp(created_at, &label)?;
        let finished_at = as_str(&mapping["finished_at"], &format!("{label}.finished_at"))?;
        parse_timestamp(finished_at, &label)?;
        let expected_archive_id = format!("{selected}:{slot}:{generation}:{finished_at}");
        if archive_id != expected_archive_id {
            return Err(format!("{label}.archive_id does not match its record"));
        }
        let mode = as_str(&mapping["mode"], &format!("{label}.mode"))?;
        if mode != "remove" {
            return Err(format!("{label}.mode is invalid: {mode:?}"));
        }
        let actor = as_str(&mapping["actor"], &format!("{label}.actor"))?;
        if actor != "coordinator" {
            return Err(format!("{label}.actor does not match its operation"));
        }
        if as_str(
            &mapping["physical_storage"],
            &format!("{label}.physical_storage"),
        )? != "removed"
        {
            return Err(format!("{label} does not record removed physical storage"));
        }
        let validation = as_list(&mapping["validation"], &format!("{label}.validation"))?;
        if validation.is_empty() {
            return Err(format!("{label} has no validation evidence"));
        }
        for (evidence_index, evidence) in validation.iter().enumerate() {
            as_str(evidence, &format!("{label}.validation[{evidence_index}]"))?;
        }
        for (limitation_index, limitation) in
            as_list(&mapping["limitations"], &format!("{label}.limitations"))?
                .iter()
                .enumerate()
        {
            as_str(
                limitation,
                &format!("{label}.limitations[{limitation_index}]"),
            )?;
        }
        if as_str(&mapping["continuation"], &format!("{label}.continuation"))?.is_empty() {
            return Err(format!("{label} has no continuation"));
        }
        for raw_checkout in as_list(&mapping["checkouts"], &format!("{label}.checkouts"))? {
            let raw_map = as_mapping(raw_checkout, &format!("{label}.checkouts"))?;
            let raw_vcs = raw_map.get("vcs").and_then(Value::as_str).unwrap_or("git");
            if raw_vcs != "git" && raw_vcs != "eden" {
                quarantined.push(json!({
                    "slot": slot,
                    "archive_id": archive_id,
                    "reason": format!(
                        "{label} checkout {} uses a VCS this reader does not know: '{raw_vcs}'",
                        raw_map.get("name").and_then(Value::as_str).unwrap_or("")
                    ),
                }));
                quarantined_raw.push(item.clone());
                continue 'records;
            }
        }
        let mut checkouts = Vec::new();
        for (checkout_index, item) in as_list(&mapping["checkouts"], &format!("{label}.checkouts"))?
            .iter()
            .enumerate()
        {
            checkouts.push(checkout_from_obj(
                item,
                &format!("{label}.checkouts[{checkout_index}]"),
            )?);
        }
        let mut names: Vec<&str> = checkouts.iter().map(|item| item.name.as_str()).collect();
        let total = names.len();
        names.sort_unstable();
        names.dedup();
        if names.len() != total {
            return Err(format!("{label} has duplicate checkout names"));
        }
        if checkouts.is_empty() && (import_source.is_none() || record_layout != "nested") {
            return Err(format!("{label} has no checkouts"));
        }
        if record_layout == "flat" && checkouts.len() != 1 {
            return Err(format!("{label} has multiple checkouts under flat layout"));
        }
        if let Some(source) = &import_source {
            let row_label = format!("{label}.import_source.row");
            let source_owner = as_mapping(
                source.row.get("owner_sidecar").unwrap_or(&Value::Null),
                &format!("{row_label}.owner_sidecar"),
            )?;
            let (source_task, source_purpose) =
                historical_task_and_purpose(&source.row, &row_label, &agent)?;
            if record_layout != "nested"
                || source_task != task
                || source_purpose != purpose
                || source.row.get("allocated").and_then(Value::as_str) != Some(created_at)
                || source_owner.get("slot").and_then(Value::as_str) != Some(slot.as_str())
                || source_owner.get("agent").and_then(Value::as_str) != Some(agent.as_str())
            {
                return Err(format!("{label} differs from its historical source row"));
            }
        }
        // Decode a validate entry under its recorded root (#2698),
        // like Python: the current root cannot spell its paths after
        // an unset or change, and the refusal belongs to global load.
        let recorded_root: Option<PathBuf> = match mapping.get("validate_root") {
            None | Some(Value::Null) => None,
            Some(value) => {
                Some(PathBuf::from(value.as_str().ok_or_else(|| {
                    format!("{label}.validate_root must be a string")
                })?))
            }
        };
        let owned_cfg;
        let cfg = if slot_type == "validate" {
            if let Some(root) = &recorded_root {
                owned_cfg = {
                    let mut cloned = cfg.clone();
                    cloned.validate_root = Some(root.clone());
                    cloned
                };
                &owned_cfg
            } else {
                cfg
            }
        } else {
            cfg
        };
        for checkout in &checkouts {
            // Archived rows keep their creation path (#1183): validate may
            // name worktrees/validate or slots/validate; identity checks stay.
            let slot_path = slot_directory(cfg, &slot, &slot_type)?;
            let alt_slot_path = cfg.worktrees.join("validate").join(&slot);
            let legacy_slot_path =
                crate::storage_state::legacy_validate_slots_directory(cfg).join(&slot);
            let mut candidates = vec![slot_path.clone(), alt_slot_path.clone()];
            if !candidates.contains(&legacy_slot_path) {
                candidates.push(legacy_slot_path);
            }
            if let Some(recorded) = &recorded_root {
                candidates.insert(0, recorded.join(&slot));
            }
            let mut expecteds = Vec::new();
            for candidate in &candidates {
                // Eden mounts live at <slot>/checkout; pre-fix rows
                // recorded the legacy form too, and both stay valid.
                if checkout.vcs == "eden" {
                    expecteds.push(crate::active_state::stored_spelling(
                        cfg,
                        &candidate.join("checkout"),
                    )?);
                }
                let destination = if record_layout == "flat" {
                    candidate.clone()
                } else {
                    candidate.join(&checkout.name)
                };
                expecteds.push(crate::active_state::stored_spelling(cfg, &destination)?);
            }
            // Outside Eden mounts (#1730) keep their absolute path.
            if checkout.vcs == "eden" {
                expecteds.push(
                    crate::active_state::eden_mount_path(cfg, &slot, &slot_type)
                        .to_string_lossy()
                        .into_owned(),
                );
            }
            if !expecteds.iter().any(|expected| &checkout.path == expected) {
                let contained = candidates.iter().any(|candidate| {
                    let rel =
                        crate::active_state::stored_spelling(cfg, candidate).unwrap_or_default();
                    checkout.path == rel || checkout.path.starts_with(&format!("{rel}/"))
                });
                if checkout.vcs != "git" && contained {
                    quarantined.push(json!({
                        "slot": slot,
                        "archive_id": archive_id,
                        "reason": format!(
                            "{label} checkout {} path uses a layout this reader does not know: '{}'",
                            checkout.name, checkout.path
                        ),
                    }));
                    quarantined_raw.push(item.clone());
                    continue 'records;
                }
                return Err(format!(
                    "{label} checkout {} path escaped its archived slot",
                    checkout.name
                ));
            }
            if checkout.landed_ref != landed_ref_for_remote(cfg, &checkout.remote)? {
                return Err(format!(
                    "{label} checkout {} differs from configured authority",
                    checkout.name
                ));
            }
        }
        records.push(item.clone());
    }
    let revision = as_int(&raw["revision"], "archive state.revision", 0)?;
    let mut all_records = records;
    all_records.extend(quarantined_raw);
    Ok((
        json!({
            "schema": SCHEMA,
            "machine": actual_machine,
            "revision": revision,
            "records": all_records,
        }),
        quarantined,
    ))
}

/// Read and validate `ARCHIVED.<machine>.json` under a project's control
/// directory, printing the archive document with records as stored.
pub(crate) fn parse_archive(root: Option<&Path>, machine_override: Option<&str>) -> Result<Value> {
    let (cfg, selected) = load_cfg(root, machine_override)?;
    validate_name(&selected, "machine")?;
    let path: PathBuf = cfg.control.join(format!("ARCHIVED.{selected}.json"));
    refuse_symlink(&path, "archive state")?;
    let text = std::fs::read_to_string(&path).map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            format!("missing archive state: {}", path.display())
        } else {
            format!("cannot read archive state {}: {error}", path.display())
        }
    })?;
    let value: Value = serde_json::from_str(&text)
        .map_err(|error| format!("archive state is malformed JSON: {error}"))?;
    let (mut document, quarantined) =
        archive_from_obj(&cfg, &value, &selected, &path.to_string_lossy())?;
    document["quarantined_records"] = json!(quarantined);
    Ok(document)
}
