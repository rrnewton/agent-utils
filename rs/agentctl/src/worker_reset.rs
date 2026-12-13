//! Ordered-JSON registry rows for native Rust `repair`.
//!
//! This module was the top-level `reset`, a second registry
//! implementation beside the headless runtime's canonical one. #3038
//! removed that reset: `reset` and `migrate` now run the runtime's
//! own operations in process, whose
//! reader alone knows the sidecars, validation, scalar rules and
//! durable save. What remains is only the row reader `repair` still
//! uses. It knows none of those things, so no new operation may grow
//! on it; routing repair itself to the canonical runtime is the
//! residual #3038 names.

use std::fs::OpenOptions;
use std::path::Path;

use fs2::FileExt;
use serde_json::{json, Map, Value};

const ROW_FIELDS: [&str; 18] = [
    "name",
    "harness",
    "backend",
    "tmux_target",
    "cwd",
    "model",
    "session_id",
    "status",
    "runner_pid",
    "runner_started_at",
    "next_seq",
    "created_at",
    "last_turn_at",
    "mode",
    "presentation_pane",
    "codex_bypass_permissions",
    "harness_args",
    "runner_boot_id",
];

pub(crate) fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .next()
            .is_some_and(|byte| byte.is_ascii_alphanumeric())
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

/// One normalized registry row, in the field order the registry writes.
pub(crate) fn normalize_row(raw: &Map<String, Value>) -> Map<String, Value> {
    let text = |key: &str| raw.get(key).and_then(Value::as_str).map(str::to_owned);
    let target = text("tmux_target").unwrap_or_default();
    let herdr_tab = {
        let bytes = target.as_bytes();
        bytes.len() >= 4 && bytes[0] == b'w' && bytes[1].is_ascii_digit() && target.contains(":t")
    };
    let backend = text("backend").unwrap_or_else(|| {
        if herdr_tab {
            "herdr".to_owned()
        } else {
            "tmux".to_owned()
        }
    });
    let mut row = Map::new();
    for field in ROW_FIELDS {
        let value = match field {
            "backend" => Value::String(backend.clone()),
            "mode" => Value::String(text("mode").unwrap_or_else(|| "headless".to_owned())),
            "presentation_pane" => raw.get("presentation_pane").cloned().unwrap_or(Value::Null),
            "runner_started_at" => raw.get("runner_started_at").cloned().unwrap_or(Value::Null),
            "codex_bypass_permissions" => raw
                .get("codex_bypass_permissions")
                .cloned()
                .unwrap_or(Value::Bool(false)),
            "harness_args" => raw
                .get("harness_args")
                .cloned()
                .unwrap_or_else(|| json!([])),
            "runner_boot_id" => raw.get("runner_boot_id").cloned().unwrap_or(Value::Null),
            _ => raw.get(field).cloned().unwrap_or(Value::Null),
        };
        row.insert(field.to_owned(), value);
    }
    row
}

/// Load the runtime registry rows under the registry lock, for repair.
pub(crate) fn load_rows(
    home: &Path,
) -> std::result::Result<(Vec<Map<String, Value>>, std::fs::File), String> {
    std::fs::create_dir_all(home)
        .map_err(|error| format!("cannot create runtime home {}: {error}", home.display()))?;
    let lock_path = home.join(".registry.lock");
    let lock_file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock_path)
        .map_err(|error| format!("cannot open runtime registry lock: {error}"))?;
    FileExt::lock_exclusive(&lock_file)
        .map_err(|error| format!("cannot lock runtime registry: {error}"))?;
    let registry_path = home.join("registry.json");
    let mut rows: Vec<Map<String, Value>> = Vec::new();
    if registry_path.exists() {
        let text = std::fs::read_to_string(&registry_path)
            .map_err(|error| format!("cannot read runtime registry: {error}"))?;
        let parsed: Value = serde_json::from_str(&text).map_err(|error| {
            format!(
                "registry.json is corrupt ({error}); inspect {} by hand",
                registry_path.display()
            )
        })?;
        let array = parsed
            .as_array()
            .ok_or_else(|| "registry.json must be a JSON array".to_owned())?;
        for row in array {
            let object = row
                .as_object()
                .ok_or_else(|| "registry.json rows must be JSON objects".to_owned())?;
            rows.push(normalize_row(object));
        }
    }
    Ok((rows, lock_file))
}

/// Save rows sorted by name, without the boot-id field, for repair.
pub(crate) fn save_rows(
    home: &Path,
    rows: &[Map<String, Value>],
) -> std::result::Result<(), String> {
    let registry_path = home.join("registry.json");
    let mut sorted = rows.to_vec();
    sorted.sort_by(|a, b| {
        a.get("name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .cmp(b.get("name").and_then(Value::as_str).unwrap_or_default())
    });
    let payload = Value::Array(
        sorted
            .into_iter()
            .map(|mut row| {
                row.remove("runner_boot_id");
                Value::Object(row)
            })
            .collect::<Vec<_>>(),
    );
    let text = serde_json::to_string_pretty(&payload)
        .map_err(|error| format!("cannot encode runtime registry: {error}"))?;
    let temporary = home.join("registry.json.tmp");
    std::fs::write(&temporary, format!("{text}\n"))
        .map_err(|error| format!("cannot write runtime registry: {error}"))?;
    std::fs::rename(&temporary, &registry_path)
        .map_err(|error| format!("cannot replace runtime registry: {error}"))
}
