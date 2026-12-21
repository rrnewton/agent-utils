//! Pure sandbox settings and slice arithmetic (P9, mu-rsimg,
//! unwired until dispatch).
//!
//! Mirrors the decision half of Python `sandbox.py`: limit
//! validation, `effective_cpu_quota`, systemd unit-name escaping
//! (natively, matching `systemd-escape`), slice naming from an
//! injected cgroup text, and slice limit properties. Nothing here
//! runs `systemctl`, enters a namespace, or touches a cgroup; the
//! exec half lives in a later writer step.

use std::path::{Path, PathBuf};

use serde_json::{json, Value};

pub(crate) const DEFAULT_TASKS_MAX: i64 = 8192;
pub(crate) const ISOLATIONS: [&str; 3] = ["userns", "cgroup", "root"];
pub(crate) const HOME_MODES: [&str; 2] = ["ro", "hidden"];
pub(crate) const COORDINATOR_SCOPES: [&str; 2] = ["worktrees", "project"];
pub(crate) const LIMIT_KEYS: [&str; 8] = [
    "memory_max",
    "memory_high",
    "cpu_quota",
    "tasks_max",
    "io_weight",
    "all_slots_memory_max",
    "all_slots_cpu_quota",
    "slot_cpu_quotas",
];

/// systemd limits for one slot's slice, mirroring Python
/// `SandboxLimits` with its defaults.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SandboxLimits {
    pub(crate) memory_max: Option<String>,
    pub(crate) memory_high: Option<String>,
    pub(crate) cpu_quota: Option<String>,
    pub(crate) tasks_max: Option<i64>,
    pub(crate) io_weight: Option<i64>,
    pub(crate) all_slots_memory_max: Option<String>,
    pub(crate) all_slots_cpu_quota: Option<String>,
    pub(crate) slot_cpu_quotas: Vec<(String, String)>,
}

impl Default for SandboxLimits {
    fn default() -> Self {
        Self {
            memory_max: None,
            memory_high: None,
            cpu_quota: None,
            tasks_max: Some(DEFAULT_TASKS_MAX),
            io_weight: None,
            all_slots_memory_max: None,
            all_slots_cpu_quota: None,
            slot_cpu_quotas: Vec::new(),
        }
    }
}

fn limit_value_ok(value: &str) -> bool {
    // Python `_LIMIT_RE`: ^(infinity|\d+(\.\d+)?[KMGT]?|\d+(\.\d+)?%)$
    if value == "infinity" {
        return true;
    }
    let digits = |text: &str| -> bool {
        let mut parts = text.splitn(2, '.');
        let whole = parts.next().unwrap_or_default();
        if whole.is_empty() || !whole.bytes().all(|byte| byte.is_ascii_digit()) {
            return false;
        }
        match parts.next() {
            None => true,
            Some(frac) => !frac.is_empty() && frac.bytes().all(|byte| byte.is_ascii_digit()),
        }
    };
    if let Some(number) = value.strip_suffix('%') {
        return digits(number);
    }
    let number = value.strip_suffix(['K', 'M', 'G', 'T']).unwrap_or(value);
    digits(number)
}

fn optional_str(value: Option<&Value>, label: &str) -> Result<Option<String>, String> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) if limit_value_ok(text) => Ok(Some(text.clone())),
        Some(other) => Err(format!(
            "{label} must look like 32G, 800%, or infinity, not {}",
            match other {
                Value::String(text) => format!("'{text}'"),
                other => other.to_string(),
            }
        )),
    }
}

fn optional_int(value: Option<&Value>, label: &str) -> Result<Option<i64>, String> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(value) => match value.as_i64() {
            Some(number) if number >= 1 && value.is_i64() => Ok(Some(number)),
            _ => Err(format!("{label} must be a positive integer or null")),
        },
    }
}

/// Validate a `configuration.sandbox.limits` mapping, mirroring
/// Python `limits_from_obj` with its error strings.
pub(crate) fn limits_from_obj(raw: &Value) -> Result<SandboxLimits, String> {
    let Some(map) = raw.as_object() else {
        return Err("configuration.sandbox.limits must be an object".to_string());
    };
    let mut unknown: Vec<&String> = map
        .keys()
        .filter(|key| !LIMIT_KEYS.contains(&key.as_str()))
        .collect();
    unknown.sort();
    if !unknown.is_empty() {
        let names: Vec<&str> = unknown.iter().map(|key| key.as_str()).collect();
        return Err(format!(
            "configuration.sandbox.limits has unknown keys: {}",
            names.join(", ")
        ));
    }
    let label = "configuration.sandbox.limits.";
    let quotas_label = "configuration.sandbox.limits.slot_cpu_quotas";
    let mut slot_cpu_quotas = Vec::new();
    if let Some(value) = map.get("slot_cpu_quotas") {
        if !value.is_null() {
            let Some(items) = value.as_array() else {
                return Err(format!(
                    "{quotas_label} must be a list of {{slot_prefix, cpu_quota}} objects"
                ));
            };
            for item in items {
                let Some(entry) = item.as_object() else {
                    return Err(format!(
                        "{quotas_label} entries must be {{slot_prefix, cpu_quota}} objects"
                    ));
                };
                if entry.len() != 2
                    || !entry.contains_key("slot_prefix")
                    || !entry.contains_key("cpu_quota")
                {
                    return Err(format!(
                        "{quotas_label} entries must be {{slot_prefix, cpu_quota}} objects"
                    ));
                }
                let prefix = entry
                    .get("slot_prefix")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if prefix.is_empty() {
                    return Err(format!(
                        "{quotas_label} slot_prefix must be a non-empty string"
                    ));
                }
                let quota =
                    optional_str(entry.get("cpu_quota"), &format!("{quotas_label}.cpu_quota"))?
                        .ok_or_else(|| format!("{quotas_label} cpu_quota must not be null"))?;
                slot_cpu_quotas.push((prefix.to_string(), quota));
            }
        }
    }
    Ok(SandboxLimits {
        memory_max: optional_str(map.get("memory_max"), &format!("{label}memory_max"))?,
        memory_high: optional_str(map.get("memory_high"), &format!("{label}memory_high"))?,
        cpu_quota: optional_str(map.get("cpu_quota"), &format!("{label}cpu_quota"))?,
        tasks_max: match map.get("tasks_max") {
            None => Some(DEFAULT_TASKS_MAX),
            other => optional_int(other, &format!("{label}tasks_max"))?,
        },
        io_weight: optional_int(map.get("io_weight"), &format!("{label}io_weight"))?,
        all_slots_memory_max: optional_str(
            map.get("all_slots_memory_max"),
            &format!("{label}all_slots_memory_max"),
        )?,
        all_slots_cpu_quota: optional_str(
            map.get("all_slots_cpu_quota"),
            &format!("{label}all_slots_cpu_quota"),
        )?,
        slot_cpu_quotas,
    })
}

/// The limits as a JSON object, mirroring the `limits` half of
/// Python `settings_to_obj`.
pub(crate) fn limits_to_obj(limits: &SandboxLimits) -> Value {
    json!({
        "memory_max": limits.memory_max,
        "memory_high": limits.memory_high,
        "cpu_quota": limits.cpu_quota,
        "tasks_max": limits.tasks_max,
        "io_weight": limits.io_weight,
        "all_slots_memory_max": limits.all_slots_memory_max,
        "all_slots_cpu_quota": limits.all_slots_cpu_quota,
        "slot_cpu_quotas": limits.slot_cpu_quotas.iter().map(|(prefix, quota)| {
            json!({"slot_prefix": prefix, "cpu_quota": quota})
        }).collect::<Vec<_>>(),
    })
}

/// First matching prefix override wins, mirroring Python
/// `effective_cpu_quota`.
pub(crate) fn effective_cpu_quota<'a>(
    limits: &'a SandboxLimits,
    slot: Option<&str>,
) -> Option<&'a str> {
    if let Some(slot) = slot {
        for (prefix, quota) in &limits.slot_cpu_quotas {
            if slot.starts_with(prefix.as_str()) {
                return Some(quota);
            }
        }
    }
    limits.cpu_quota.as_deref()
}

/// Escape a string for a systemd unit name, matching the
/// `systemd-escape` binary Python shells out to: `/` becomes `-`,
/// a leading `.` is escaped, and every byte outside
/// `[A-Za-z0-9:._]` (with `-` itself escaped) becomes `\xHH`.
pub(crate) fn systemd_escape(value: &str) -> String {
    let mut out = String::new();
    for (index, byte) in value.bytes().enumerate() {
        match byte {
            b'/' => out.push('-'),
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b':' | b'_' => {
                out.push(byte as char);
            }
            b'.' if index != 0 => out.push('.'),
            _ => out.push_str(&format!("\\x{byte:02x}")),
        }
    }
    out
}

/// The innermost user-manager slice enclosing the caller, from an
/// injected `/proc/self/cgroup` text, mirroring Python
/// `parent_slice`. `None` text (unreadable file) yields `None`.
pub(crate) fn parent_slice_from_text(text: Option<&str>) -> Option<String> {
    let text = text?;
    for line in text.lines() {
        if !line.starts_with("0::") {
            continue;
        }
        if !line.contains("user@") {
            return None;
        }
        let parts: Vec<&str> = line[3..].split('/').collect();
        let at = parts.iter().position(|part| part.starts_with("user@"))?;
        let slices: Vec<&str> = parts[at + 1..]
            .iter()
            .filter(|part| part.ends_with(".slice"))
            .copied()
            .collect();
        return slices.last().map(|slice| slice.to_string());
    }
    None
}

/// The all-slots slice, mirroring Python `root_slice`. `parent` is
/// the enclosing slice, `Some("")` for none, or `None` text to
/// rediscover from the injected cgroup text.
pub(crate) fn root_slice(parent: Option<&str>, cgroup_text: Option<&str>) -> String {
    let enclosing = match parent {
        Some(parent) => parent.to_string(),
        None => parent_slice_from_text(cgroup_text).unwrap_or_default(),
    };
    if enclosing.is_empty() {
        "wrkslots.slice".to_string()
    } else {
        format!("{}-wrkslots.slice", enclosing.trim_end_matches(".slice"))
    }
}

/// One slot's (or coordinator box's) slice, mirroring Python
/// `slice_name`.
pub(crate) fn slice_name(
    slot_type: &str,
    slot: &str,
    parent: Option<&str>,
    cgroup_text: Option<&str>,
) -> String {
    let root = root_slice(parent, cgroup_text);
    let base = root.trim_end_matches(".slice");
    if slot_type == "box" {
        return format!("{base}-box-{}.slice", systemd_escape(slot));
    }
    let label = if slot_type == "agent" {
        slot.to_string()
    } else {
        format!("{slot_type}:{slot}")
    };
    format!("{base}-{}.slice", systemd_escape(&label))
}

/// systemd properties for the per-slot slice, mirroring Python
/// `slice_limit_properties`.
pub(crate) fn slice_limit_properties(limits: &SandboxLimits, slot: Option<&str>) -> Vec<String> {
    let mut properties = Vec::new();
    if let Some(memory_max) = &limits.memory_max {
        properties.push(format!("MemoryMax={memory_max}"));
        properties.push("MemorySwapMax=0".to_string());
    }
    if let Some(memory_high) = &limits.memory_high {
        properties.push(format!("MemoryHigh={memory_high}"));
    }
    if let Some(cpu_quota) = effective_cpu_quota(limits, slot) {
        properties.push(format!("CPUQuota={cpu_quota}"));
    }
    if let Some(tasks_max) = limits.tasks_max {
        properties.push(format!("TasksMax={tasks_max}"));
    }
    if let Some(io_weight) = limits.io_weight {
        properties.push(format!("IOWeight={io_weight}"));
    }
    properties
}

/// systemd properties for the all-slots slice, mirroring the
/// `root_limits` half of Python `apply_slice_limits`.
pub(crate) fn all_slots_properties(limits: &SandboxLimits) -> Vec<String> {
    let mut properties = Vec::new();
    if let Some(memory_max) = &limits.all_slots_memory_max {
        properties.push(format!("MemoryMax={memory_max}"));
        properties.push("MemorySwapMax=0".to_string());
    }
    if let Some(cpu_quota) = &limits.all_slots_cpu_quota {
        properties.push(format!("CPUQuota={cpu_quota}"));
    }
    properties
}

pub(crate) const SETTING_KEYS: [&str; 14] = [
    "isolation",
    "home",
    "home_shared",
    "home_private",
    "home_private_files",
    "home_hidden",
    "home_expose",
    "outputs",
    "read_write",
    "env",
    "tmp_size",
    "protect_system",
    "coordinator_writable",
    "limits",
];

const RENAMED_KEYS: [(&str, &str); 9] = [
    ("home_writable", "home_private"),
    ("home_paths", "home_expose (with home: hidden)"),
    ("memory_max", "limits.memory_max"),
    ("memory_high", "limits.memory_high"),
    ("cpu_quota", "limits.cpu_quota"),
    ("tasks_max", "limits.tasks_max"),
    ("io_weight", "limits.io_weight"),
    ("all_slots_memory_max", "limits.all_slots_memory_max"),
    ("all_slots_cpu_quota", "limits.all_slots_cpu_quota"),
];

/// The full `configuration.sandbox` section, mirroring Python
/// `SandboxSettings` with its defaults.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SandboxSettings {
    pub(crate) isolation: String,
    pub(crate) home: String,
    pub(crate) home_shared: Vec<String>,
    pub(crate) home_private: Vec<String>,
    pub(crate) home_private_files: Vec<String>,
    pub(crate) home_hidden: Vec<String>,
    pub(crate) home_expose: Vec<String>,
    pub(crate) outputs: Vec<String>,
    pub(crate) read_write: Vec<String>,
    pub(crate) env: Vec<(String, String)>,
    pub(crate) tmp_size: String,
    pub(crate) protect_system: bool,
    pub(crate) coordinator_writable: String,
    pub(crate) limits: SandboxLimits,
}

impl Default for SandboxSettings {
    fn default() -> Self {
        let strings = |items: &[&str]| items.iter().map(|item| item.to_string()).collect();
        Self {
            isolation: "userns".to_string(),
            home: "ro".to_string(),
            home_shared: strings(&[
                ".claude",
                ".codex",
                ".muse",
                ".gemini/antigravity-cli",
                ".config/muse",
                ".config/opencode",
                ".local/share/opencode",
                ".local/state/herdr",
                ".local/share/muse",
                ".cargo/registry",
                ".cargo/git",
            ]),
            home_private: strings(&[".cache", ".buck"]),
            home_private_files: strings(&[".claude.json"]),
            home_hidden: strings(&[
                ".ssh",
                ".gnupg",
                ".aws",
                ".azure",
                ".kube",
                ".docker/config.json",
                ".netrc",
                ".git-credentials",
                ".pgpass",
                ".arcrc",
                ".config/gh/hosts.yml",
                ".config/gcloud",
            ]),
            home_expose: strings(&["bin", ".local/bin"]),
            outputs: strings(&["ai_docs", "experiments"]),
            read_write: Vec::new(),
            env: Vec::new(),
            tmp_size: "16G".to_string(),
            protect_system: true,
            coordinator_writable: "worktrees".to_string(),
            limits: SandboxLimits::default(),
        }
    }
}

fn str_tuple(value: Option<&Value>, label: &str) -> Result<Vec<String>, String> {
    match value {
        None => Ok(Vec::new()),
        Some(Value::Array(items)) => {
            let mut out = Vec::new();
            for item in items {
                let Some(text) = item.as_str() else {
                    return Err(format!("{label} must be a list of strings"));
                };
                out.push(text.to_string());
            }
            Ok(out)
        }
        _ => Err(format!("{label} must be a list of strings")),
    }
}

fn relative_ok(value: &str) -> bool {
    !value.is_empty()
        && !value.starts_with('/')
        && value != "."
        && !value.split('/').any(|part| part == "..")
}

fn relative_list(
    map: &serde_json::Map<String, Value>,
    key: &str,
    default: &[String],
) -> Result<Vec<String>, String> {
    let label = format!("configuration.sandbox.{key}");
    let values = match map.get(key) {
        None => default.to_vec(),
        other => str_tuple(other, &label)?,
    };
    let mut out: Vec<String> = Vec::new();
    for value in values {
        if !relative_ok(&value) {
            return Err(format!(
                "{label} entries must be relative paths without '..': '{value}'"
            ));
        }
        if !out.contains(&value) {
            out.push(value);
        }
    }
    Ok(out)
}

fn host_memory_bytes() -> u128 {
    // Mirror Python `_host_memory_bytes`: MemTotal, else 0 (a percent
    // size with unknown memory is over the cap by construction).
    std::fs::read_to_string("/proc/meminfo")
        .ok()
        .and_then(|text| {
            text.lines().find_map(|line| {
                line.strip_prefix("MemTotal:")?
                    .split_whitespace()
                    .next()?
                    .parse::<u128>()
                    .ok()
            })
        })
        .map(|kib| kib * 1024)
        .unwrap_or(0)
}

fn tmp_size_within_cap(value: &str, host_memory_bytes: u128) -> bool {
    // Mirror Python `_tmp_size_within_cap`: grammar plus the 64 GiB
    // cap on both the absolute and percent forms (#1792).
    let (digits, suffix) = match value.strip_suffix('%') {
        Some(number) => (number, "%"),
        None => match value.strip_suffix(['K', 'M', 'G', 'T']) {
            Some(_) => (&value[..value.len() - 1], &value[value.len() - 1..]),
            None => (value, ""),
        },
    };
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return false;
    }
    let Ok(amount) = digits.parse::<u128>() else {
        return false;
    };
    let cap = 64u128 << 30;
    if suffix == "%" {
        (1..=100).contains(&amount)
            && amount
                .checked_mul(host_memory_bytes)
                .is_some_and(|bytes| bytes / 100 > 0 && bytes / 100 <= cap)
    } else {
        let multiplier = match suffix {
            "" => 1u128,
            "K" => 1 << 10,
            "M" => 1 << 20,
            "G" => 1 << 30,
            "T" => 1 << 40,
            _ => return false,
        };
        amount > 0
            && amount
                .checked_mul(multiplier)
                .is_some_and(|bytes| bytes <= cap)
    }
}

fn tmp_size_ok(value: &str) -> bool {
    tmp_size_within_cap(value, host_memory_bytes())
}

/// Validate a `configuration.sandbox` mapping, mirroring Python
/// `settings_from_obj` with its error strings.
pub(crate) fn settings_from_obj(raw: &Value) -> Result<SandboxSettings, String> {
    let Some(map) = raw.as_object() else {
        return Err("configuration.sandbox must be an object".to_string());
    };
    let mut unknown: Vec<&String> = map
        .keys()
        .filter(|key| !SETTING_KEYS.contains(&key.as_str()))
        .collect();
    unknown.sort();
    if !unknown.is_empty() {
        let hints: Vec<String> = unknown
            .iter()
            .map(
                |key| match RENAMED_KEYS.iter().find(|(old, _)| *old == key.as_str()) {
                    Some((_, new)) => format!("{key} (now {new})"),
                    None => key.to_string(),
                },
            )
            .collect();
        return Err(format!(
            "configuration.sandbox has unknown keys: {}",
            hints.join(", ")
        ));
    }
    let defaults = SandboxSettings::default();
    let isolation = map
        .get("isolation")
        .and_then(Value::as_str)
        .unwrap_or(&defaults.isolation);
    if !ISOLATIONS.contains(&isolation) {
        let hint = if isolation == "namespace" {
            " (namespace was renamed userns)"
        } else {
            ""
        };
        return Err(format!(
            "configuration.sandbox.isolation must be one of {}{hint}",
            ISOLATIONS.join(", ")
        ));
    }
    let home = map
        .get("home")
        .and_then(Value::as_str)
        .unwrap_or(&defaults.home);
    if !HOME_MODES.contains(&home) {
        let hint = if matches!(home, "select" | "none") {
            " (use hidden with home_expose)"
        } else {
            ""
        };
        return Err(format!(
            "configuration.sandbox.home must be one of {}{hint}",
            HOME_MODES.join(", ")
        ));
    }
    let protect = match map.get("protect_system") {
        None => defaults.protect_system,
        Some(Value::Bool(flag)) => *flag,
        _ => return Err("configuration.sandbox.protect_system must be true or false".to_string()),
    };
    let tmp_size = map
        .get("tmp_size")
        .and_then(Value::as_str)
        .unwrap_or(&defaults.tmp_size);
    if !tmp_size_ok(tmp_size) {
        return Err(format!(
            "configuration.sandbox.tmp_size must look like 16G or 50%, not '{tmp_size}'"
        ));
    }
    let scope = map
        .get("coordinator_writable")
        .and_then(Value::as_str)
        .unwrap_or(&defaults.coordinator_writable);
    if !COORDINATOR_SCOPES.contains(&scope) {
        return Err(format!(
            "configuration.sandbox.coordinator_writable must be one of {}",
            COORDINATOR_SCOPES.join(", ")
        ));
    }
    let mut env = defaults.env.clone();
    if let Some(raw_env) = map.get("env") {
        let Some(env_map) = raw_env.as_object() else {
            return Err(
                "configuration.sandbox.env must be an object of NAME: value strings".to_string(),
            );
        };
        env = Vec::new();
        for (key, item) in env_map {
            let valid_name = !key.is_empty()
                && key.bytes().enumerate().all(|(index, byte)| {
                    byte.is_ascii_alphabetic()
                        || byte == b'_'
                        || (index > 0 && byte.is_ascii_digit())
                });
            if !valid_name {
                return Err(format!(
                    "configuration.sandbox.env has an invalid variable name: '{key}'"
                ));
            }
            let Some(text) = item.as_str() else {
                return Err(format!(
                    "configuration.sandbox.env.{key} must be a one-line string"
                ));
            };
            if text.contains('\n') || text.contains('\0') {
                return Err(format!(
                    "configuration.sandbox.env.{key} must be a one-line string"
                ));
            }
            env.push((key.clone(), text.to_string()));
        }
    }
    let limits = match map.get("limits") {
        None => defaults.limits.clone(),
        Some(raw_limits) => limits_from_obj(raw_limits)?,
    };
    let read_write_label = "configuration.sandbox.read_write";
    let mut read_write: Vec<String> = Vec::new();
    for item in str_tuple(map.get("read_write"), read_write_label)? {
        if !(item.starts_with('/') || item == "~" || item.starts_with("~/")) {
            return Err(format!(
                "{read_write_label} entries must be absolute or ~/-relative paths: '{item}'"
            ));
        }
        if !read_write.contains(&item) {
            read_write.push(item);
        }
    }
    Ok(SandboxSettings {
        isolation: isolation.to_string(),
        home: home.to_string(),
        home_shared: relative_list(map, "home_shared", &defaults.home_shared)?,
        home_private: relative_list(map, "home_private", &defaults.home_private)?,
        home_private_files: {
            let values = relative_list(map, "home_private_files", &defaults.home_private_files)?;
            for value in &values {
                if value.contains('/') {
                    return Err(format!(
                        "configuration.sandbox.home_private_files entries must be top-level $HOME names: '{value}'"
                    ));
                }
            }
            values
        },
        home_hidden: relative_list(map, "home_hidden", &defaults.home_hidden)?,
        home_expose: relative_list(map, "home_expose", &defaults.home_expose)?,
        outputs: relative_list(map, "outputs", &defaults.outputs)?,
        read_write,
        env,
        tmp_size: tmp_size.to_string(),
        protect_system: protect,
        coordinator_writable: scope.to_string(),
        limits,
    })
}

/// The full JSON form of the settings, mirroring Python
/// `settings_to_obj` (every key spelled out).
pub(crate) fn settings_to_obj(settings: &SandboxSettings) -> Value {
    json!({
        "isolation": settings.isolation,
        "home": settings.home,
        "home_shared": settings.home_shared,
        "home_private": settings.home_private,
        "home_private_files": settings.home_private_files,
        "home_hidden": settings.home_hidden,
        "home_expose": settings.home_expose,
        "outputs": settings.outputs,
        "read_write": settings.read_write,
        "env": settings
            .env
            .iter()
            .map(|(key, value)| (key.clone(), json!(value)))
            .collect::<serde_json::Map<String, Value>>(),
        "tmp_size": settings.tmp_size,
        "protect_system": settings.protect_system,
        "coordinator_writable": settings.coordinator_writable,
        "limits": limits_to_obj(&settings.limits),
    })
}

pub(crate) fn py_json_string(text: &str) -> String {
    // Python `json.dumps` default escaping (ensure_ascii=True).
    let mut out = String::from("\"");
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            ch if (ch as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", ch as u32)),
            ch if (ch as u32) < 0x7f => out.push(ch),
            ch => {
                let mut buffer = [0_u16; 2];
                for unit in ch.encode_utf16(&mut buffer) {
                    out.push_str(&format!("\\u{unit:04x}"));
                }
            }
        }
    }
    out.push('"');
    out
}

fn render_value(value: &Value, indent: usize) -> String {
    match value {
        Value::Object(map) => {
            if map.is_empty() {
                return "{}".to_string();
            }
            let pad = "  ".repeat(indent + 1);
            let close = "  ".repeat(indent);
            // Keys arrive in the caller's insertion order for the
            // objects built here (serde_json preserves it in this
            // crate's maps only when constructed in order; the
            // settings object below is rendered by explicit order,
            // so this branch serves nested env/limits maps whose
            // Python order is key-sorted by construction).
            let parts: Vec<String> = map
                .iter()
                .map(|(key, item)| {
                    format!(
                        "{pad}{}: {}",
                        py_json_string(key),
                        render_value(item, indent + 1)
                    )
                })
                .collect();
            format!("{{\n{}\n{close}}}", parts.join(",\n"))
        }
        Value::Array(items) => {
            if items.is_empty() {
                return "[]".to_string();
            }
            let rendered: Vec<String> = items
                .iter()
                .map(|item| render_value(item, indent + 1))
                .collect();
            // Python renders short scalar lists multi-line too under
            // indent=2; match its one-item-per-line form.
            let pad = "  ".repeat(indent + 1);
            let close = "  ".repeat(indent);
            let parts: Vec<String> = rendered.iter().map(|item| format!("{pad}{item}")).collect();
            format!("[\n{}\n{close}]", parts.join(",\n"))
        }
        Value::String(text) => py_json_string(text),
        other => other.to_string(),
    }
}

/// Python `json.dumps(value, sort_keys=True)`: one line, `", "`
/// and `": "` separators.
pub(crate) fn py_json_compact_sorted(value: &Value) -> String {
    match value {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let parts: Vec<String> = keys
                .iter()
                .map(|key| {
                    format!(
                        "{}: {}",
                        py_json_string(key),
                        py_json_compact_sorted(&map[*key])
                    )
                })
                .collect();
            format!("{{{}}}", parts.join(", "))
        }
        Value::Array(items) => {
            let parts: Vec<String> = items.iter().map(py_json_compact_sorted).collect();
            format!("[{}]", parts.join(", "))
        }
        Value::String(text) => py_json_string(text),
        other => other.to_string(),
    }
}

/// Python `json.dumps(value, indent=2, sort_keys=True)`.
pub(crate) fn py_json_indented_sorted(value: &Value) -> String {
    fn render(value: &Value, indent: usize) -> String {
        match value {
            Value::Object(map) => {
                if map.is_empty() {
                    return "{}".to_string();
                }
                let mut keys: Vec<&String> = map.keys().collect();
                keys.sort();
                let pad = "  ".repeat(indent + 1);
                let close = "  ".repeat(indent);
                let parts: Vec<String> = keys
                    .iter()
                    .map(|key| {
                        format!(
                            "{pad}{}: {}",
                            py_json_string(key),
                            render(&map[*key], indent + 1)
                        )
                    })
                    .collect();
                format!("{{\n{}\n{close}}}", parts.join(",\n"))
            }
            Value::Array(items) => {
                if items.is_empty() {
                    return "[]".to_string();
                }
                let pad = "  ".repeat(indent + 1);
                let close = "  ".repeat(indent);
                let parts: Vec<String> = items
                    .iter()
                    .map(|item| format!("{pad}{}", render(item, indent + 1)))
                    .collect();
                format!("[\n{}\n{close}]", parts.join(",\n"))
            }
            Value::String(text) => py_json_string(text),
            other => other.to_string(),
        }
    }
    render(value, 0)
}

fn opt_string(value: &Option<String>) -> Value {
    value.clone().map_or(Value::Null, Value::String)
}

fn render_limits(limits: &SandboxLimits) -> String {
    // Python emits limits keys in dataclass field order, and each
    // quota object as {slot_prefix, cpu_quota} in that order.
    let quotas = if limits.slot_cpu_quotas.is_empty() {
        "[]".to_string()
    } else {
        let parts: Vec<String> = limits
            .slot_cpu_quotas
            .iter()
            .map(|(prefix, quota)| {
                format!(
                    "      {{\n        \"slot_prefix\": {},\n        \"cpu_quota\": {}\n      }}",
                    py_json_string(prefix),
                    py_json_string(quota)
                )
            })
            .collect();
        format!("[\n{}\n    ]", parts.join(",\n"))
    };
    let fields: Vec<(&str, String)> = vec![
        (
            "memory_max",
            render_value(&opt_string(&limits.memory_max), 2),
        ),
        (
            "memory_high",
            render_value(&opt_string(&limits.memory_high), 2),
        ),
        ("cpu_quota", render_value(&opt_string(&limits.cpu_quota), 2)),
        (
            "tasks_max",
            render_value(&limits.tasks_max.map_or(Value::Null, Value::from), 2),
        ),
        (
            "io_weight",
            render_value(&limits.io_weight.map_or(Value::Null, Value::from), 2),
        ),
        (
            "all_slots_memory_max",
            render_value(&opt_string(&limits.all_slots_memory_max), 2),
        ),
        (
            "all_slots_cpu_quota",
            render_value(&opt_string(&limits.all_slots_cpu_quota), 2),
        ),
        ("slot_cpu_quotas", quotas),
    ];
    let parts: Vec<String> = fields
        .iter()
        .map(|(key, value)| format!("    {}: {}", py_json_string(key), value))
        .collect();
    format!("{{\n{}\n  }}", parts.join(",\n"))
}

/// Render the settings in the exact key order Python's
/// `settings_to_obj` dict uses (a sorted map would not match).
pub(crate) fn render_settings_json(settings: &SandboxSettings) -> String {
    let strings = |items: &[String]| -> Value {
        Value::Array(
            items
                .iter()
                .map(|item| Value::String(item.clone()))
                .collect(),
        )
    };
    // env appears in the settings' own pair order, as Python's
    // dict(env) does; a map would sort the names.
    let env = if settings.env.is_empty() {
        "{}".to_string()
    } else {
        let parts: Vec<String> = settings
            .env
            .iter()
            .map(|(key, value)| format!("    {}: {}", py_json_string(key), py_json_string(value)))
            .collect();
        format!("{{\n{}\n  }}", parts.join(",\n"))
    };
    let fields: Vec<(&str, String)> = vec![
        (
            "isolation",
            render_value(&Value::String(settings.isolation.clone()), 1),
        ),
        (
            "home",
            render_value(&Value::String(settings.home.clone()), 1),
        ),
        (
            "home_shared",
            render_value(&strings(&settings.home_shared), 1),
        ),
        (
            "home_private",
            render_value(&strings(&settings.home_private), 1),
        ),
        (
            "home_private_files",
            render_value(&strings(&settings.home_private_files), 1),
        ),
        (
            "home_hidden",
            render_value(&strings(&settings.home_hidden), 1),
        ),
        (
            "home_expose",
            render_value(&strings(&settings.home_expose), 1),
        ),
        ("outputs", render_value(&strings(&settings.outputs), 1)),
        (
            "read_write",
            render_value(&strings(&settings.read_write), 1),
        ),
        ("env", env),
        (
            "tmp_size",
            render_value(&Value::String(settings.tmp_size.clone()), 1),
        ),
        (
            "protect_system",
            render_value(&Value::Bool(settings.protect_system), 1),
        ),
        (
            "coordinator_writable",
            render_value(&Value::String(settings.coordinator_writable.clone()), 1),
        ),
        ("limits", render_limits(&settings.limits)),
    ];
    let parts: Vec<String> = fields
        .iter()
        .map(|(key, value)| format!("  {}: {}", py_json_string(key), value))
        .collect();
    format!("{{\n{}\n}}\n", parts.join(",\n"))
}

/// `wrkslots sandbox show-config` (#1101): the dispatch-shaped
/// handler. Input is the raw `sandbox` section (absent = defaults,
/// mirroring `_parse_sandbox_settings`); output is
/// `(exit, stdout, stderr)` byte-identical to the Python edition,
/// whose settings validation failure is a load refusal (exit 3).
pub(crate) fn sandbox_show_config(raw_section: Option<&Value>) -> (i32, String, String) {
    sandbox_show_config_ordered(raw_section, &[])
}

/// `sandbox_show_config` with the configuration document's own
/// `env` key order: the parsed section loses it (sorted maps), but
/// Python renders env in document order, so the glue supplies it.
pub(crate) fn sandbox_show_config_ordered(
    raw_section: Option<&Value>,
    env_order: &[String],
) -> (i32, String, String) {
    let mut settings = match raw_section {
        None => SandboxSettings::default(),
        Some(raw) => match settings_from_obj(raw) {
            Ok(settings) => settings,
            Err(message) => {
                return (
                    3,
                    String::new(),
                    format!(
                        "REFUSED: {message}\nREMEDY: run 'wrkslots sandbox --help', correct the named condition, then rerun 'wrkslots sandbox' with the required arguments\n"
                    ),
                );
            }
        },
    };
    if !env_order.is_empty() {
        let rank = |name: &str| env_order.iter().position(|seen| seen == name);
        settings
            .env
            .sort_by_key(|(name, _)| rank(name).unwrap_or(usize::MAX));
    }
    (0, render_settings_json(&settings), String::new())
}

/// `wrkslots sandbox write-defaults` (#1401): the
/// dispatch-shaped handler. Glue supplies the parsed raw config
/// (read under the config lock) and writes the returned updated
/// config under the same lock when one is returned, mirroring
/// Python `_cmd_sandbox_write_defaults`.
pub(crate) fn sandbox_write_defaults(
    raw_config: &Value,
    config_path: &str,
) -> (i32, String, String, Option<Value>) {
    let refusal = |message: &str| -> (i32, String, String, Option<Value>) {
        (
            3,
            String::new(),
            format!(
                "REFUSED: {message}\nREMEDY: run 'wrkslots sandbox --help', correct the named condition, then rerun 'wrkslots sandbox' with the required arguments\n"
            ),
            None,
        )
    };
    let existing = raw_config.get("sandbox").cloned().unwrap_or(json!({}));
    if !existing.is_object() {
        return refusal("configuration.sandbox must be an object");
    }
    let (merged, added) = match merge_defaults(&existing) {
        Ok(pair) => pair,
        Err(message) => return refusal(&message),
    };
    if added.is_empty() {
        return (
            0,
            format!("configuration.sandbox in {config_path} already has every key\n"),
            String::new(),
            None,
        );
    }
    let mut updated = raw_config.clone();
    if let Some(map) = updated.as_object_mut() {
        map.insert("sandbox".to_string(), merged);
    }
    (
        0,
        format!(
            "added to configuration.sandbox in {config_path}: {}\n",
            added.join(", ")
        ),
        String::new(),
        Some(updated),
    )
}

/// The `sandbox` section for a new project, mirroring Python
/// `default_config_obj`.
pub(crate) fn default_config_obj() -> Value {
    settings_to_obj(&SandboxSettings::default())
}

/// Add every missing default key, mirroring Python `merge_defaults`:
/// present keys are never changed, a present `limits` object gets
/// only its missing limit keys. Returns the merged section and the
/// dotted names added.
pub(crate) fn merge_defaults(existing: &Value) -> Result<(Value, Vec<String>), String> {
    let Some(map) = existing.as_object() else {
        return Err("configuration.sandbox must be an object".to_string());
    };
    let mut merged = map.clone();
    let mut added = Vec::new();
    let defaults = default_config_obj();
    let default_map = defaults.as_object().expect("default object");
    // Python iterates `default_config_obj()` in `settings_to_obj`
    // order (SETTING_KEYS / LIMIT_KEYS), and the `added` report
    // preserves it; serde maps here are key-sorted, so the order
    // is named explicitly.
    for key in SETTING_KEYS {
        let value = &default_map[key];
        match merged.get(key) {
            None => {
                merged.insert(key.to_string(), value.clone());
                added.push(key.to_string());
            }
            Some(current) if key == "limits" => {
                if let (Some(current_map), Some(default_limits)) =
                    (current.as_object(), value.as_object())
                {
                    let mut limits = current_map.clone();
                    for limit_key in LIMIT_KEYS {
                        if !limits.contains_key(limit_key) {
                            limits.insert(limit_key.to_string(), default_limits[limit_key].clone());
                            added.push(format!("limits.{limit_key}"));
                        }
                    }
                    merged.insert(key.to_string(), Value::Object(limits));
                }
            }
            _ => {}
        }
    }
    // The oracle validates the merged section before returning it.
    settings_from_obj(&Value::Object(merged.clone()))?;
    Ok((Value::Object(merged), added))
}

/// Everything about a slot the sandbox must make visible or
/// writable, mirroring Python `SlotView`. The dispatch glue builds
/// it (register record, representation, box scope); this module
/// only describes the view.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SlotView {
    pub(crate) slot: String,
    pub(crate) slot_type: String,
    pub(crate) slot_path: PathBuf,
    pub(crate) state_directory: PathBuf,
    pub(crate) git_directories: Vec<PathBuf>,
    pub(crate) control_directory: PathBuf,
    pub(crate) representation: String,
    pub(crate) project_root: Option<PathBuf>,
    pub(crate) coordinator: bool,
    pub(crate) writable: Vec<PathBuf>,
    pub(crate) propagate: Vec<PathBuf>,
    pub(crate) build_cache_root: Option<PathBuf>,
    pub(crate) kache: bool,
    pub(crate) kache_wrapper: String,
    /// The shared kache store the wrapper must use (#2946); None
    /// exports no wrapper, never kache's default store.
    pub(crate) kache_store: Option<PathBuf>,
    pub(crate) eden_checkout: Option<PathBuf>,
    pub(crate) eden_backing: Option<PathBuf>,
    pub(crate) eden_backing_writable: bool,
    pub(crate) eden_cache: Option<PathBuf>,
    /// Why a configured store can't bind, from `writable_eden`;
    /// the launch preflight decides which routes report it.
    pub(crate) eden_problem: Option<String>,
    pub(crate) eden_hidden: Vec<PathBuf>,
    pub(crate) checkout_alias: Option<PathBuf>,
}

/// Host facts `build_spec` needs, injected so tests never read
/// the real mount table or runtime directory.
#[derive(Clone, Debug, Default)]
pub(crate) struct SpecFacts {
    /// `$USER`; empty means "the home directory's name".
    pub(crate) user: String,
    pub(crate) uid: u32,
    /// `/proc/self/mountinfo` text; `None` means unreadable.
    pub(crate) mountinfo: Option<String>,
    /// Explicitly exported `$GATE_ADMISSION_DIR`, when set.
    pub(crate) gate_dir: Option<PathBuf>,
    /// `$XDG_RUNTIME_DIR`, when set.
    pub(crate) xdg_runtime_dir: Option<PathBuf>,
}

fn unescape_mount(value: &str) -> String {
    value
        .replace("\\040", " ")
        .replace("\\011", "\t")
        .replace("\\012", "\n")
        .replace("\\134", "\\")
}

/// `path` plus other mount paths exposing the same directory,
/// mirroring Python `path_aliases` over an injected mountinfo.
pub(crate) fn path_aliases(path: &Path, mountinfo: Option<&str>) -> Vec<PathBuf> {
    let aliases = vec![path.to_path_buf()];
    let Some(text) = mountinfo else {
        return aliases;
    };
    let mut rows: Vec<(String, String, PathBuf)> = Vec::new();
    for line in text.lines() {
        let head = line.split(" - ").next().unwrap_or("");
        let fields: Vec<&str> = head.split_whitespace().collect();
        if fields.len() >= 5 {
            rows.push((
                fields[2].to_string(),
                unescape_mount(fields[3]),
                PathBuf::from(unescape_mount(fields[4])),
            ));
        }
    }
    let home_rows: Vec<&(String, String, PathBuf)> =
        rows.iter().filter(|row| row.2 == path).collect();
    let Some((device, root, _)) = home_rows.last() else {
        return aliases;
    };
    if root == "/" {
        return aliases;
    }
    let mut aliases = aliases;
    for (other_device, other_root, other_mount) in &rows {
        if other_device != device || other_mount == path {
            continue;
        }
        let trimmed = other_root.trim_end_matches('/');
        if other_root == "/" || root.starts_with(&format!("{trimmed}/")) {
            let relative = root[trimmed.len()..].trim_start_matches('/');
            let alias = if relative.is_empty() {
                other_mount.clone()
            } else {
                other_mount.join(relative)
            };
            if alias.is_dir() && !aliases.contains(&alias) {
                aliases.push(alias);
            }
        }
    }
    aliases
}

/// The slot's persistent private layer over `$HOME`.
pub(crate) fn home_layer(view: &SlotView) -> PathBuf {
    view.state_directory.join("home")
}

pub(crate) fn expand_home(value: &str, home: &str) -> String {
    if value == "~" {
        return home.to_string();
    }
    if let Some(rest) = value.strip_prefix("~/") {
        return format!("{}/{rest}", home.trim_end_matches('/'));
    }
    value.to_string()
}

/// Expand a leading `~` and `$USER`/`${USER}`/`$HOME`/`${HOME}`,
/// mirroring Python `expand_path`.
pub(crate) fn expand_path(value: &str, home: &str, user: &str) -> String {
    fn replace_dollar(text: &str, name: &str, replacement: &str) -> String {
        let braced = format!("${{{name}}}");
        let text = text.replace(&braced, replacement);
        let chars: Vec<char> = text.chars().collect();
        let name_chars: Vec<char> = name.chars().collect();
        let mut out = String::new();
        let mut index = 0;
        while index < chars.len() {
            let is_match = chars[index] == '$'
                && chars[index + 1..].starts_with(&name_chars)
                && chars
                    .get(index + 1 + name_chars.len())
                    .is_none_or(|next| !(next.is_ascii_alphanumeric() || *next == '_'));
            if is_match {
                out.push_str(replacement);
                index += 1 + name_chars.len();
            } else {
                out.push(chars[index]);
                index += 1;
            }
        }
        out
    }
    let value = expand_home(value, home);
    let value = replace_dollar(&value, "USER", user);
    replace_dollar(&value, "HOME", home)
}

/// The real `$HOME` entries bound read-only over the layer, as
/// (relative path, kind), mirroring Python `home_entries`.
pub(crate) fn home_entries(
    settings: &SandboxSettings,
    home: &Path,
) -> Result<Vec<(String, String)>, String> {
    let candidates: Vec<String> = if settings.home == "ro" {
        let mut skip: Vec<&str> = settings
            .home_private
            .iter()
            .filter(|relative| !relative.contains('/'))
            .map(String::as_str)
            .collect();
        skip.extend(settings.home_private_files.iter().map(String::as_str));
        let mut names: Vec<String> = Vec::new();
        let entries = std::fs::read_dir(home)
            .map_err(|error| format!("cannot list $HOME {}: {error}", home.display()))?;
        for entry in entries {
            let entry =
                entry.map_err(|error| format!("cannot list $HOME {}: {error}", home.display()))?;
            names.push(entry.file_name().to_string_lossy().into_owned());
        }
        names.sort();
        names
            .into_iter()
            .filter(|name| !skip.contains(&name.as_str()))
            .collect()
    } else {
        settings.home_expose.clone()
    };
    let mut out = Vec::new();
    for relative in candidates {
        let path = home.join(&relative);
        let is_link = path
            .symlink_metadata()
            .is_ok_and(|meta| meta.file_type().is_symlink());
        if is_link {
            if !relative.contains('/') {
                out.push((relative, "link".to_string()));
            } else if path.exists() {
                out.push((
                    relative,
                    if path.is_dir() { "dir" } else { "file" }.to_string(),
                ));
            }
        } else if path.is_dir() {
            out.push((relative, "dir".to_string()));
        } else if path.is_file() {
            out.push((relative, "file".to_string()));
        }
    }
    Ok(out)
}

/// The isolated Git policy's fixed locations, mirroring Python
/// `git_config_mask_paths` (lexically normalised, de-duplicated).
pub(crate) fn git_config_mask_paths(aliases: &[PathBuf]) -> Vec<String> {
    fn normpath(path: &str) -> String {
        let mut parts: Vec<&str> = Vec::new();
        for part in path.split('/') {
            match part {
                "" | "." => {}
                ".." => {
                    parts.pop();
                }
                other => parts.push(other),
            }
        }
        format!("/{}", parts.join("/"))
    }
    let mut paths: Vec<String> = Vec::new();
    for base in aliases {
        for relative in [".gitconfig", ".config/git"] {
            paths.push(base.join(relative).to_string_lossy().into_owned());
        }
    }
    paths.push("/etc/gitconfig".to_string());
    let mut out: Vec<String> = Vec::new();
    for path in paths {
        let normalised = normpath(&path);
        if !out.contains(&normalised) {
            out.push(normalised);
        }
    }
    out
}

fn ensure_spec_directory(directory: &Path, uid: u32) -> Result<(), String> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
    if !directory.exists() {
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(directory)
            .map_err(|error| {
                format!(
                    "cannot create the root launcher spec directory {}: {error}",
                    directory.display()
                )
            })?;
    }
    let meta = std::fs::symlink_metadata(directory).map_err(|error| {
        format!(
            "cannot create the root launcher spec directory {}: {error}",
            directory.display()
        )
    })?;
    if !meta.is_dir() || meta.uid() != uid || meta.permissions().mode() & 0o077 != 0 {
        return Err(format!(
            "root launcher spec directory {} must be a directory owned by uid {uid} with mode 0700; remove it and retry",
            directory.display()
        ));
    }
    Ok(())
}

/// One spelling for a path, mirroring Python `_lexical_path`:
/// `Path` collapses repeated slashes, `.` components and a trailing
/// slash before Python judges anything, and the leading `//` it keeps
/// collapses too, so `/x/`, `/x//y`, `/x/./y` and `//tmp/x` mean the
/// same here as in the Python `run` the printed line names. `..`
/// survives, for the caller to refuse.
fn lexical_path(path: &Path) -> PathBuf {
    let raw = path.to_string_lossy();
    let parts: Vec<&str> = raw
        .split('/')
        .filter(|part| !part.is_empty() && *part != ".")
        .collect();
    if raw.starts_with('/') {
        PathBuf::from(format!("/{}", parts.join("/")))
    } else if parts.is_empty() {
        PathBuf::from(".")
    } else {
        PathBuf::from(parts.join("/"))
    }
}

/// Validate `view.checkout_alias`, mirroring Python
/// `checkout_alias_bind`: the (Eden checkout, alias target) bind, or
/// None when no alias is set. `masks` is the mask list the view itself
/// will apply (`spec_masks`, never a hand-copied list of prefixes),
/// because the view masks last and an alias at, below or above a
/// masked path would lose its bind. Containment is judged in two
/// spellings -- the target as spelled, and the target with its parents
/// resolved -- with the roots resolved the same way, so a symlinked
/// parent into the slot, the checkout, a mask or the host `/tmp`
/// refuses while a benign one stays allowed. A missing host mount
/// point is refused naming the `sudo mkdir` that creates it; below
/// the fresh `/tmp` the view creates it at any depth. An unreadable
/// alias directory fails rather than reading as empty. This is the
/// one validator: `build_spec` and `shell-command` both call it.
pub(crate) fn checkout_alias_bind(
    view: &SlotView,
    settings: &SandboxSettings,
    slot_writable: bool,
    masks: &[String],
) -> Result<Option<(PathBuf, PathBuf)>, String> {
    let Some(given) = &view.checkout_alias else {
        return Ok(None);
    };
    let Some(checkout) = &view.eden_checkout else {
        return Err("--checkout-alias binds an Eden checkout; this slot has none".to_string());
    };
    if settings.isolation == "cgroup" {
        return Err(
            "--checkout-alias needs a file-system view; isolation cgroup has none".to_string(),
        );
    }
    let target = lexical_path(given);
    let target_text = target.to_string_lossy().into_owned();
    // Python: absolute, `normpath` unchanged (so no `..`), and not `/`.
    if !target.is_absolute()
        || target_text == "/"
        || target_text.split('/').any(|part| part == "..")
    {
        return Err(format!(
            "--checkout-alias must be an absolute path below /, not {target_text}"
        ));
    }
    // Parents resolved, the final component left alone: the alias
    // itself gets its own symlink refusal below.
    let resolved =
        crate::config_validate::resolve_existing_prefix(target.parent().unwrap_or(Path::new("/")))
            .join(target.file_name().unwrap_or_default());
    let detail = if resolved != target {
        format!(" (its parents resolve to {})", resolved.display())
    } else {
        String::new()
    };
    let overlaps = |root: &Path| {
        let lexical = lexical_path(root);
        let real = crate::config_validate::resolve_existing_prefix(root);
        [(target.as_path(), &lexical), (resolved.as_path(), &real)]
            .iter()
            .any(|(path, other)| path.starts_with(other) || other.starts_with(path))
    };
    if overlaps(checkout) {
        return Err(format!(
            "--checkout-alias {target_text}{detail} must not overlap the Eden checkout {}",
            checkout.display()
        ));
    }
    if overlaps(&view.slot_path) {
        return Err(format!(
            "--checkout-alias {target_text}{detail} must not overlap the slot {}",
            view.slot_path.display()
        ));
    }
    for (root, what) in [
        (&view.eden_backing, "the Eden backing"),
        (&view.eden_cache, "the Eden cache"),
    ] {
        if let Some(root) = root {
            if overlaps(root) {
                return Err(format!(
                    "--checkout-alias {target_text}{detail} must not overlap {what} {}",
                    root.display()
                ));
            }
        }
    }
    for mask in masks {
        if overlaps(Path::new(mask)) {
            return Err(format!(
                "--checkout-alias {target_text}{detail} must not overlap the masked path {mask}, which the view masks after binding the alias"
            ));
        }
    }
    let tmp = Path::new("/tmp");
    let below_tmp = target != tmp && target.starts_with(tmp);
    // Resolved too: where /tmp is itself a link, a parent that lands
    // under its destination names a covered host directory just the
    // same. Spelled below /tmp, the alias is the view's own
    // fresh-tmpfs mount point instead.
    if !below_tmp
        && (resolved.starts_with(tmp)
            || resolved.starts_with(crate::config_validate::resolve_existing_prefix(tmp)))
    {
        return Err(format!(
            "--checkout-alias {target_text} resolves into /tmp ({}), which the box replaces with a fresh tmpfs; spell an alias below /tmp itself, or choose a host directory outside /tmp",
            resolved.display()
        ));
    }
    match std::fs::symlink_metadata(&target) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return Err(format!(
                    "--checkout-alias {target_text} is not a real directory; remove it and retry"
                ));
            }
            let mut entries = std::fs::read_dir(&target)
                .map_err(|error| format!("--checkout-alias {target_text}: {error}"))?;
            if entries.next().is_some() {
                return Err(format!(
                    "--checkout-alias {target_text} is not empty; the alias bind needs an empty mount point"
                ));
            }
        }
        Err(_) => {
            if !below_tmp {
                return Err(format!(
                    "--checkout-alias {target_text} does not exist: create the mount point once on the host with `sudo mkdir {target_text}` (an empty root-owned directory), then retry"
                ));
            }
        }
    }
    if !slot_writable {
        return Err(
            "--checkout-alias binds the checkout writable and refuses a closed set".to_string(),
        );
    }
    Ok(Some((checkout.clone(), target)))
}

/// The masks the view applies, in order, plus the isolated Git
/// policy's own paths, mirroring Python `spec_masks`. The one place
/// the mask set is built: `build_spec` puts this list in the spec, and
/// an alias preflight judges the alias against the same list, so the
/// check and the view can't drift apart. `aliases` is $HOME followed
/// by the other mount paths that expose it (`path_aliases`).
pub(crate) fn spec_masks(
    view: &SlotView,
    settings: &SandboxSettings,
    aliases: &[PathBuf],
    git_config_policy: &str,
    slot_writable: bool,
) -> Result<(Vec<String>, Vec<String>), String> {
    let mut masks: Vec<String> = Vec::new();
    for base in aliases {
        for relative in &settings.home_hidden {
            masks.push(base.join(relative).to_string_lossy().into_owned());
        }
    }
    let private_state: [&str; 3] = if view.coordinator {
        ["slot-state", "box-state", ""]
    } else {
        ["slot-images", "slot-state", "box-state"]
    };
    for name in private_state {
        if !name.is_empty() {
            masks.push(
                view.control_directory
                    .join(name)
                    .to_string_lossy()
                    .into_owned(),
            );
        }
    }
    if view.eden_checkout.is_some() {
        for relative in ["local/.eden", ".eden"] {
            for base in aliases {
                masks.push(base.join(relative).to_string_lossy().into_owned());
            }
        }
        for path in &view.eden_hidden {
            masks.push(path.to_string_lossy().into_owned());
        }
        if let Some(backing) = &view.eden_backing {
            // A closed set binds neither Eden path, so it masks even
            // a healthy configured store.
            if !(view.eden_backing_writable && slot_writable) {
                masks.push(backing.to_string_lossy().into_owned());
            }
        }
    }
    let mut git_masks: Vec<String> = Vec::new();
    if git_config_policy == "isolated" {
        git_masks = git_config_mask_paths(aliases);
        for path in &git_masks {
            if !masks.contains(path) {
                masks.push(path.clone());
            }
        }
    } else if git_config_policy != "inherit" {
        return Err(format!(
            "--git-config-policy must be one of inherit, isolated, not '{git_config_policy}'"
        ));
    }
    Ok((masks, git_masks))
}

fn check_home(home: &Path) -> Result<(), String> {
    if home == Path::new("/") || !home.is_absolute() {
        return Err(format!(
            "refusing to box a command with HOME={}",
            home.display()
        ));
    }
    Ok(())
}

/// Judge the store and alias for one whole launch request, mirroring
/// Python `preflight_eden_launch`. A cgroup alias needs a file-system
/// view whatever the store looks like, and a closed set masks the
/// store rather than binding it, so neither route reports the store;
/// a writable view in a file-system isolation does. Only then does an
/// alias go through the home check, `spec_masks` for this view,
/// settings and $HOME (with the injected mount table naming its
/// aliases), and `checkout_alias_bind`, whose closed-set refusal
/// sits last exactly as Python's does.
pub(crate) fn preflight_eden_launch(
    view: &SlotView,
    settings: &SandboxSettings,
    home: &Path,
    mountinfo: Option<&str>,
    git_config_policy: &str,
    slot_writable: bool,
) -> Result<Option<(PathBuf, PathBuf)>, String> {
    if view.checkout_alias.is_some()
        && view.eden_checkout.is_some()
        && settings.isolation == "cgroup"
    {
        return Err(
            "--checkout-alias needs a file-system view; isolation cgroup has none".to_string(),
        );
    }
    if slot_writable && settings.isolation != "cgroup" && view.eden_problem.is_some() {
        return Err(view.eden_problem.clone().unwrap_or_default());
    }
    if view.checkout_alias.is_none() {
        return Ok(None);
    }
    check_home(home)?;
    let (masks, _git_masks) = spec_masks(
        view,
        settings,
        &path_aliases(home, mountinfo),
        git_config_policy,
        slot_writable,
    )?;
    checkout_alias_bind(view, settings, slot_writable, &masks)
}

/// Describe the view the helper must build, as plain JSON,
/// mirroring Python `build_spec`. Filesystem existence checks
/// read the given tree; the only side effect is Python's own:
/// creating the root-launcher spec directory when a runtime
/// directory is present.
#[allow(clippy::too_many_arguments)]
pub(crate) fn build_spec(
    view: &SlotView,
    settings: &SandboxSettings,
    home: &Path,
    cwd: &Path,
    slot_writable: bool,
    git_config_policy: &str,
    facts: &SpecFacts,
) -> Result<Value, String> {
    let alias = preflight_eden_launch(
        view,
        settings,
        home,
        facts.mountinfo.as_deref(),
        git_config_policy,
        slot_writable,
    )?;
    check_home(home)?;
    let user = if facts.user.is_empty() {
        home.file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default()
    } else {
        facts.user.clone()
    };
    let aliases = path_aliases(home, facts.mountinfo.as_deref());
    // Before the binds, because the alias is judged against this
    // very list: the view masks last, so it decides what an alias
    // may name.
    let (masks, git_masks) =
        spec_masks(view, settings, &aliases, git_config_policy, slot_writable)?;
    let mut binds: Vec<[String; 2]> = Vec::new();
    let mut add = |source: &Path, target: &Path| {
        let pair = [
            source.to_string_lossy().into_owned(),
            target.to_string_lossy().into_owned(),
        ];
        if !binds.contains(&pair) {
            binds.push(pair);
        }
    };
    for relative in &settings.home_shared {
        let path = home.join(relative);
        if path.exists() {
            add(&path, &path);
        }
    }
    for relative in &settings.home_private {
        if relative.contains('/') && (settings.home == "hidden" || home.join(relative).is_dir()) {
            add(&home_layer(view).join(relative), &home.join(relative));
        }
    }
    if slot_writable {
        add(&view.slot_path, &view.slot_path);
        if let Some(checkout) = &view.eden_checkout {
            if !checkout.starts_with(&view.slot_path) {
                // An Eden mount outside the slot (#1730) is not under
                // the slot bind; bind it at its own recorded path, as
                // Python does.
                add(checkout, checkout);
            }
        }
        if view.eden_backing_writable {
            if let Some(b) = &view.eden_backing {
                add(b, b);
            }
            if let Some(c) = &view.eden_cache {
                // A print doesn't repair the cache, but its spec still
                // names the bind the real entry will make.
                add(c, c);
            }
        }
        for directory in view.git_directories.iter().chain(view.writable.iter()) {
            add(directory, directory);
        }
    }
    if let Some((checkout, target)) = &alias {
        add(checkout, target);
    }
    if let Some(root) = &view.project_root {
        for relative in &settings.outputs {
            let path = root.join(relative);
            if path.is_dir() {
                add(&path, &path);
            }
        }
    }
    let home_text = home.to_string_lossy();
    for item in &settings.read_write {
        let path = PathBuf::from(expand_path(item, &home_text, &user));
        if path.exists() {
            add(&path, &path);
        }
    }
    if let Some(gate) = &facts.gate_dir {
        if gate.exists() {
            add(gate, gate);
        }
    }
    let entries = home_entries(settings, home)?;
    let mut read_only: Vec<String> = if view.coordinator {
        Vec::new()
    } else {
        vec![view.control_directory.to_string_lossy().into_owned()]
    };
    if let Some(runtime) = &facts.xdg_runtime_dir {
        if runtime.is_dir() {
            let directory = runtime.join("wrkslots");
            ensure_spec_directory(&directory, facts.uid)?;
            read_only.push(directory.to_string_lossy().into_owned());
        }
    }
    let mut spec = json!({
        "home": home.to_string_lossy(),
        "home_aliases": aliases[1..]
            .iter()
            .map(|alias| alias.to_string_lossy().into_owned())
            .collect::<Vec<_>>(),
        "home_mode": settings.home,
        "home_layer": home_layer(view).to_string_lossy(),
        "home_binds": entries
            .iter()
            .filter(|(_, kind)| kind != "link")
            .map(|(relative, _)| relative.clone())
            .collect::<Vec<_>>(),
        "read_only": read_only,
        "binds": binds,
        "masks": masks,
        "tmp_size": settings.tmp_size,
        "protect_system": settings.protect_system,
        "propagate": view
            .propagate
            .iter()
            .map(|path| path.to_string_lossy().into_owned())
            .collect::<Vec<_>>(),
        "cwd": cwd.to_string_lossy(),
        "eden_root_cover": view.eden_checkout.is_some(),
        "eden_checkout": view.eden_checkout.as_ref().map(|path| path.to_string_lossy().into_owned()),
        "eden_backing": view.eden_backing.as_ref().map(|path| path.to_string_lossy().into_owned()),
    });
    if git_config_policy == "isolated" {
        if let Some(map) = spec.as_object_mut() {
            map.insert(
                "git_config_policy".to_string(),
                Value::String("isolated".to_string()),
            );
            map.insert("git_config_masks".to_string(), json!(git_masks));
        }
    }
    Ok(spec)
}

/// Every place a command in the view can write, mirroring
/// Python `writable_set`. Bind sources that do not exist are
/// left out, except `created_sources` (directories
/// `prepare_state` will create).
pub(crate) fn writable_set(spec: &Value, created_sources: &[PathBuf]) -> Value {
    let created: Vec<String> = created_sources
        .iter()
        .map(|path| path.to_string_lossy().into_owned())
        .collect();
    let protect = spec
        .get("protect_system")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let mut binds = Vec::new();
    if let Some(raw) = spec.get("binds").and_then(Value::as_array) {
        for pair in raw {
            let Some(pair) = pair.as_array() else {
                continue;
            };
            if pair.len() != 2 {
                continue;
            }
            let (Some(source), Some(target)) = (pair[0].as_str(), pair[1].as_str()) else {
                continue;
            };
            if Path::new(source).exists() || created.iter().any(|item| item == source) {
                binds.push(json!({"source": source, "target": target}));
            }
        }
    }
    json!({
        "home_layer": {
            "source": spec.get("home_layer").cloned().unwrap_or(Value::Null),
            "target": spec.get("home").cloned().unwrap_or(Value::Null),
        },
        "binds": binds,
        "tmp": {
            "target": "/tmp",
            "size": spec.get("tmp_size").cloned().unwrap_or_else(|| json!("16G")),
        },
        "protect_system": protect,
        "always_writable": if protect {
            json!(["/proc", "/sys", "/dev", "/run/user"])
        } else {
            json!(["/"])
        },
    })
}

/// The masks a view applies, as `--print` reports them,
/// mirroring Python `mask_report`.
pub(crate) fn mask_report(spec: &Value) -> Value {
    let strings = |key: &str| -> Vec<String> {
        spec.get(key)
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| item.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default()
    };
    json!({
        "masks": strings("masks"),
        "git_config_policy": spec
            .get("git_config_policy")
            .and_then(Value::as_str)
            .unwrap_or("inherit"),
        "git_config_masks": strings("git_config_masks"),
    })
}

/// Bind sources a real entry creates before the helper runs,
/// mirroring Python `planned_created_sources`: every
/// `home_private` directory, and a validated in-image Eden cache
/// that's still missing (#1567). The spec names the cache bind
/// either way, so leaving it out made a printed plan hand back
/// expectations the real entry then refused.
pub(crate) fn planned_created_sources(view: &SlotView, settings: &SandboxSettings) -> Vec<PathBuf> {
    let mut created: Vec<PathBuf> = settings
        .home_private
        .iter()
        .map(|relative| home_layer(view).join(relative))
        .collect();
    if view.eden_backing_writable && view.eden_problem.is_none() {
        if let Some(cache) = &view.eden_cache {
            created.push(cache.clone());
        }
    }
    created
}

const PLACEHOLDERS_NAME: &str = "home-placeholders.json";

/// Build the slot's private `$HOME` layer, mirroring Python
/// `prepare_state`: placeholders for bound entries, recreated
/// links, seeded private files, private directories, and
/// stale-placeholder removal. Returns the warnings Python
/// prints to stderr. Runs before any namespace exists, only
/// under the view's state directory.
pub(crate) fn prepare_state(
    view: &SlotView,
    settings: &SandboxSettings,
    home: &Path,
    pid: u32,
) -> Result<Vec<String>, String> {
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
    let mut warnings = Vec::new();
    let layer = home_layer(view);
    if !layer.exists() {
        std::fs::DirBuilder::new()
            .mode(0o700)
            .recursive(true)
            .create(&layer)
            .map_err(|error| error.to_string())?;
    }
    let record = view.state_directory.join(PLACEHOLDERS_NAME);
    let previous: std::collections::BTreeSet<String> = std::fs::read_to_string(&record)
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|value| {
            value.as_array().map(|items| {
                items
                    .iter()
                    .filter_map(|item| item.as_str().map(str::to_string))
                    .collect()
            })
        })
        .unwrap_or_default();
    let mut created: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    fn lexists(path: &Path) -> bool {
        path.symlink_metadata().is_ok()
    }
    let placeholder = |relative: &str,
                       kind: &str,
                       layer: &Path,
                       previous: &std::collections::BTreeSet<String>,
                       created: &mut std::collections::BTreeSet<String>,
                       warnings: &mut Vec<String>|
     -> Result<(), String> {
        let target = layer.join(relative);
        if lexists(&target) {
            let is_link = target
                .symlink_metadata()
                .is_ok_and(|meta| meta.file_type().is_symlink());
            if (kind == "dir") != (target.is_dir() && !is_link) {
                warnings.push(format!(
                    "wrkslots run: {} is in the way of a {kind} mount point",
                    target.display()
                ));
            } else if previous.contains(relative) {
                created.insert(relative.to_string());
            }
            return Ok(());
        }
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        }
        if kind == "dir" {
            std::fs::DirBuilder::new()
                .mode(0o700)
                .create(&target)
                .map_err(|error| error.to_string())?;
        } else {
            std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&target)
                .map_err(|error| error.to_string())?;
        }
        created.insert(relative.to_string());
        Ok(())
    };
    for (relative, kind) in home_entries(settings, home)? {
        if kind == "link" {
            let target = layer.join(&relative);
            if !lexists(&target) {
                let destination =
                    std::fs::read_link(home.join(&relative)).map_err(|error| error.to_string())?;
                std::os::unix::fs::symlink(&destination, &target)
                    .map_err(|error| error.to_string())?;
                created.insert(relative);
            } else if previous.contains(&relative) {
                created.insert(relative);
            }
        } else {
            placeholder(
                &relative,
                &kind,
                &layer,
                &previous,
                &mut created,
                &mut warnings,
            )?;
        }
    }
    for name in &settings.home_private_files {
        let target = layer.join(name);
        let real = home.join(name);
        if !lexists(&target) && real.is_file() {
            std::fs::copy(&real, &target).map_err(|error| error.to_string())?;
            std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o600))
                .map_err(|error| error.to_string())?;
        }
    }
    for relative in &settings.home_private {
        let directory = home_layer(view).join(relative);
        if !directory.exists() {
            std::fs::DirBuilder::new()
                .mode(0o700)
                .recursive(true)
                .create(&directory)
                .map_err(|error| error.to_string())?;
        }
    }
    if settings.home == "hidden" {
        for relative in &settings.home_shared {
            let real = home.join(relative);
            if real.exists() {
                let kind = if real.is_dir() { "dir" } else { "file" };
                placeholder(
                    relative,
                    kind,
                    &layer,
                    &previous,
                    &mut created,
                    &mut warnings,
                )?;
            }
        }
    }
    let mut stale: Vec<String> = previous.difference(&created).cloned().collect();
    stale.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
    for relative in stale {
        let path = layer.join(&relative);
        let result = if path
            .symlink_metadata()
            .is_ok_and(|meta| meta.file_type().is_symlink())
        {
            std::fs::remove_file(&path)
        } else if path.is_dir() {
            std::fs::remove_dir(&path)
        } else if path.is_file() && path.metadata().map(|meta| meta.len()).unwrap_or(1) == 0 {
            std::fs::remove_file(&path)
        } else {
            Ok(())
        };
        if result.is_err() {
            created.insert(relative.clone());
        }
    }
    let record_text = py_json_compact_sorted(&Value::Array(
        created
            .iter()
            .map(|item| Value::String(item.clone()))
            .collect(),
    ));
    let temporary = view
        .state_directory
        .join(format!("{PLACEHOLDERS_NAME}.tmp.{pid}"));
    std::fs::write(&temporary, record_text).map_err(|error| error.to_string())?;
    std::fs::rename(&temporary, &record).map_err(|error| error.to_string())?;
    let legacy_tmp = view.state_directory.join("tmp");
    if legacy_tmp.is_dir()
        && !legacy_tmp
            .symlink_metadata()
            .is_ok_and(|meta| meta.file_type().is_symlink())
    {
        let _ = std::fs::remove_dir_all(&legacy_tmp);
    }
    Ok(warnings)
}

const ENV_DENYLIST: [&str; 8] = [
    "INVOCATION_ID",
    "JOURNAL_STREAM",
    "NOTIFY_SOCKET",
    "LISTEN_FDS",
    "LISTEN_PID",
    "LISTEN_FDNAMES",
    "MANAGERPID",
    "SYSTEMD_EXEC_PID",
];

fn env_set(env: &mut Vec<(String, String)>, key: &str, value: String) {
    if let Some(pair) = env.iter_mut().find(|(name, _)| name == key) {
        pair.1 = value;
    } else {
        env.push((key.to_string(), value));
    }
}

/// The caller's environment minus service-manager (and, with
/// a private /tmp, temp) variables, mirroring Python
/// `forwarded_environment`.
pub(crate) fn forwarded_environment(
    environ: &[(String, String)],
    private_tmp: bool,
) -> Vec<(String, String)> {
    environ
        .iter()
        .filter(|(key, value)| {
            !ENV_DENYLIST.contains(&key.as_str())
                && !(private_tmp && ["TMPDIR", "TMP", "TEMP"].contains(&key.as_str()))
                && !key.contains('=')
                && !value.contains('\n')
                && !value.contains('\0')
        })
        .cloned()
        .collect()
}

/// The complete environment a boxed command starts with,
/// mirroring Python `child_environment` (ordered pairs,
/// Python dict-assignment order). `home` is the caller's
/// `$HOME` (or its default when unset), as the glue resolves.
pub(crate) fn child_environment(
    view: &SlotView,
    settings: &SandboxSettings,
    environ: &[(String, String)],
    home: &str,
) -> Vec<(String, String)> {
    let private_tmp = settings.isolation != "cgroup";
    let mut environment = forwarded_environment(environ, private_tmp);
    if private_tmp {
        env_set(&mut environment, "TMPDIR", "/tmp".to_string());
    }
    env_set(
        &mut environment,
        "WRKSLOTS_SANDBOX",
        settings.isolation.clone(),
    );
    for key in [
        "WRKSLOTS_BOX",
        "WRKSLOTS_BOX_WRITABLE",
        "WRKSLOTS_PROJECT_ROOT",
        "WRKSLOTS_SLOT",
        "WRKSLOTS_SLOT_TYPE",
        "WRKSLOTS_SLOT_PATH",
        "WRKSLOTS_SLOT_REPRESENTATION",
    ] {
        environment.retain(|(name, _)| name != key);
    }
    if view.coordinator {
        env_set(&mut environment, "WRKSLOTS_BOX", view.slot.clone());
        env_set(
            &mut environment,
            "WRKSLOTS_BOX_WRITABLE",
            view.representation.clone(),
        );
        env_set(
            &mut environment,
            "WRKSLOTS_PROJECT_ROOT",
            view.project_root
                .as_ref()
                .map(|root| root.to_string_lossy().into_owned())
                .unwrap_or_default(),
        );
    } else {
        env_set(&mut environment, "WRKSLOTS_SLOT", view.slot.clone());
        env_set(
            &mut environment,
            "WRKSLOTS_SLOT_TYPE",
            view.slot_type.clone(),
        );
        env_set(
            &mut environment,
            "WRKSLOTS_SLOT_PATH",
            view.slot_path.to_string_lossy().into_owned(),
        );
        env_set(
            &mut environment,
            "WRKSLOTS_SLOT_REPRESENTATION",
            view.representation.clone(),
        );
    }
    // A dirty parent environment must never wrap this box's builds
    // or point them at a stale store (#2946): drop every inherited
    // RUSTC_WRAPPER/KACHE_* unconditionally -- kache off, storeless,
    // daemon inactive, no cache root and coordinator boxes included
    // -- then set exactly the configured values when kache is
    // active. The build-cache roots are wrkslots-owned the same way
    // (WRKSLOTS_BUCK_OUT_ROOT in #2973, the other two in #3328): an
    // inherited one is another slot's root, and a box whose slot has
    // no root of its own would otherwise build straight into it, so
    // drop all three and set only this slot's. settings.env below is
    // applied last, so configuration.sandbox.env (and a per-run
    // --env, merged into it) may still re-add any of them
    // deliberately; inheritance alone may not.
    environment.retain(|(name, _)| {
        !matches!(
            name.as_str(),
            "RUSTC_WRAPPER"
                | "WRKSLOTS_BUILD_CACHE_ROOT"
                | "CARGO_TARGET_DIR"
                | "WRKSLOTS_BUCK_OUT_ROOT"
        ) && !name.starts_with("KACHE_")
    });
    if !view.coordinator {
        if let Some(root) = &view.build_cache_root {
            env_set(
                &mut environment,
                "CARGO_TARGET_DIR",
                root.join("cargo").to_string_lossy().into_owned(),
            );
            env_set(
                &mut environment,
                "WRKSLOTS_BUILD_CACHE_ROOT",
                root.to_string_lossy().into_owned(),
            );
            env_set(
                &mut environment,
                "WRKSLOTS_BUCK_OUT_ROOT",
                root.join("buck-out").to_string_lossy().into_owned(),
            );
            if let Some(store) = view.kache_store.as_ref().filter(|_| view.kache) {
                env_set(
                    &mut environment,
                    "RUSTC_WRAPPER",
                    view.kache_wrapper.clone(),
                );
                env_set(
                    &mut environment,
                    "KACHE_RUSTC_PATH_NORMALIZE",
                    "0".to_string(),
                );
                env_set(&mut environment, "KACHE_CC_PATH_NORMALIZE", "0".to_string());
                env_set(
                    &mut environment,
                    "KACHE_BUILD_SCRIPT_CACHE",
                    "0".to_string(),
                );
                env_set(
                    &mut environment,
                    "KACHE_CACHE_DIR",
                    store.to_string_lossy().into_owned(),
                );
                env_set(
                    &mut environment,
                    "KACHE_CONFIG",
                    store.join("kache.toml").to_string_lossy().into_owned(),
                );
                env_set(
                    &mut environment,
                    "KACHE_RUNTIME_DIR",
                    store.join("run").to_string_lossy().into_owned(),
                );
            }
        }
    }
    for (key, value) in &settings.env {
        env_set(&mut environment, key, expand_home(value, home));
    }
    environment
}

#[cfg(test)]
mod tests {
    const DRIVER: &str = r####"import argparse, io, json, os, sys
from contextlib import redirect_stderr, redirect_stdout
sys.path.insert(0, os.environ["WRKSLOTS_PY_ROOT"])
from wrkslots import cli, imagecmd, sandbox

case = sys.argv[1]
raw_cases = {
    "default": None,
    "custom": {
        "isolation": "root",
        "env": {"ALPHA": "~/x", "ZED": "1"},
        "limits": {"memory_max": "32G", "cpu_quota": "800%",
                   "slot_cpu_quotas": [{"slot_prefix": "wide", "cpu_quota": "3200%"}]},
        "home_expose": ["bin"],
    },
    "invalid": {"isolation": "namespace"},
}
raw = raw_cases[case]
full = {} if raw is None else {"sandbox": raw}
try:
    settings = cli._parse_sandbox_settings(full)
except cli.Refusal as exc:
    remedy = cli._refusal_remedy(argparse.Namespace(command="sandbox"), exc)
    sys.stdout.write(f"3\n---STDERR---\nREFUSED: {exc}\nREMEDY: {remedy}\n")
    sys.exit(0)
print = lambda *a, **k: sys.stdout.write(" ".join(str(x) for x in a) + "\n")
sys.stdout.write("0\n" + json.dumps(sandbox.settings_to_obj(settings), indent=2) + "\n---STDERR---\n")
"####;
    use super::*;

    #[test]
    fn escape_matches_systemd_escape() {
        // Observed from /usr/bin/systemd-escape on this host.
        assert_eq!(systemd_escape("kvm-foo"), "kvm\\x2dfoo");
        assert_eq!(systemd_escape("agent:slot-a"), "agent:slot\\x2da");
        assert_eq!(systemd_escape("a/b"), "a-b");
        assert_eq!(systemd_escape(".hidden"), "\\x2ehidden");
        assert_eq!(systemd_escape("a_b"), "a_b");
        assert_eq!(systemd_escape("a@b"), "a\\x40b");
        assert_eq!(systemd_escape("a+b"), "a\\x2bb");
        assert_eq!(systemd_escape("a b"), "a\\x20b");
    }

    #[test]
    fn slices_and_quotas() {
        assert_eq!(root_slice(Some(""), None), "wrkslots.slice");
        assert_eq!(
            root_slice(Some("user-1000.slice"), None),
            "user-1000-wrkslots.slice"
        );
        assert_eq!(
            slice_name("agent", "kvm-foo", Some(""), None),
            "wrkslots-kvm\\x2dfoo.slice"
        );
        assert_eq!(
            slice_name("box", "coordinator", Some(""), None),
            "wrkslots-box-coordinator.slice"
        );
        assert_eq!(
            slice_name("validate", "slot-a", Some(""), None),
            "wrkslots-validate:slot\\x2da.slice"
        );
        let cgroup = "0::/user.slice/user@1000.service/session.slice\n";
        assert_eq!(
            parent_slice_from_text(Some(cgroup)).as_deref(),
            Some("session.slice")
        );
        assert_eq!(parent_slice_from_text(None), None);

        let limits = limits_from_obj(&json!({
            "cpu_quota": "800%",
            "slot_cpu_quotas": [{"slot_prefix": "wide", "cpu_quota": "3200%"}],
            "memory_max": "32G"
        }))
        .expect("limits");
        assert_eq!(effective_cpu_quota(&limits, Some("wide-1")), Some("3200%"));
        assert_eq!(effective_cpu_quota(&limits, Some("narrow")), Some("800%"));
        assert_eq!(
            slice_limit_properties(&limits, Some("wide-1")),
            [
                "MemoryMax=32G",
                "MemorySwapMax=0",
                "CPUQuota=3200%",
                "TasksMax=8192"
            ]
        );
        assert!(limits_from_obj(&json!({"bogus": 1})).is_err());
        assert!(limits_from_obj(&json!({"memory_max": "lots"})).is_err());
    }

    #[test]
    fn tmp_size_cap_matches_python() {
        let host = 128u128 << 30;
        assert!(tmp_size_within_cap("16G", host));
        assert!(tmp_size_within_cap("50%", host));
        assert!(!tmp_size_within_cap("100%", host));
        assert!(!tmp_size_within_cap("1T", host));
        assert!(!tmp_size_within_cap("309485009821345068724781056T", host));
        assert!(!tmp_size_within_cap("0", host));
        assert!(settings_from_obj(&json!({"tmp_size": "1T"})).is_err());
    }

    #[test]
    fn settings_round_trip_and_merge() {
        let settings = settings_from_obj(&json!({})).expect("defaults");
        assert_eq!(settings.isolation, "userns");
        assert_eq!(settings.home, "ro");
        assert_eq!(settings.tmp_size, "16G");
        let obj = settings_to_obj(&settings);
        assert_eq!(obj["limits"]["tasks_max"], 8192);
        assert_eq!(obj["coordinator_writable"], "worktrees");
        let parsed = settings_from_obj(&obj).expect("round trip");
        assert_eq!(parsed, settings);

        let (merged, added) = merge_defaults(&json!({"isolation": "root"})).expect("merge");
        assert_eq!(merged["isolation"], "root");
        assert!(added.contains(&"limits".to_string()), "{added:?}");
        assert!(settings_from_obj(&json!({"isolation": "namespace"})).is_err());
        let renamed = settings_from_obj(&json!({"memory_max": "32G"})).expect_err("renamed");
        assert!(renamed.contains("limits.memory_max"), "{renamed}");
    }

    /// Oracle differential (#1101): Python `_parse_sandbox_settings`
    /// plus `settings_to_obj` as a subprocess vs `sandbox_show_config`
    /// on the same raw section, byte-for-byte including the refusal.
    #[test]
    fn show_config_matches_python_oracle() {
        let repo = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(|p| p.parent())
            .expect("repo root")
            .to_path_buf();
        let dir =
            std::env::temp_dir().join(format!("wrkslotsd-show-config-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let driver_path = dir.join("driver.py");
        std::fs::write(&driver_path, DRIVER).expect("driver");
        let cases: Vec<(&str, Option<Value>)> = vec![
            ("default", None),
            (
                "custom",
                Some(json!({
                    "isolation": "root",
                    "env": {"ALPHA": "~/x", "ZED": "1"},
                    "limits": {"memory_max": "32G", "cpu_quota": "800%",
                               "slot_cpu_quotas": [{"slot_prefix": "wide", "cpu_quota": "3200%"}]},
                    "home_expose": ["bin"]
                })),
            ),
            ("invalid", Some(json!({"isolation": "namespace"}))),
        ];
        for (case, raw) in &cases {
            let output = std::process::Command::new("python3")
                .arg(&driver_path)
                .arg(case)
                .env("WRKSLOTS_PY_ROOT", repo.join("py"))
                .output()
                .expect("python oracle runs");
            let text = String::from_utf8(output.stdout).expect("utf8");
            let (head, rest) = text.split_once('\n').expect("exit line");
            let (stdout, stderr) = rest.split_once("---STDERR---\n").expect("marker");
            let expected = (
                head.trim().parse::<i32>().expect("exit"),
                stdout.to_string(),
                stderr.to_string(),
            );
            assert_eq!(sandbox_show_config(raw.as_ref()), expected, "case {case}");
        }
        std::fs::remove_dir_all(&dir).expect("cleanup");
    }

    const WRITE_DEFAULTS_DRIVER: &str = r####"import argparse, io, json, os, sys
from contextlib import redirect_stderr, redirect_stdout
from pathlib import Path
sys.path.insert(0, os.environ["WRKSLOTS_PY_ROOT"])
from wrkslots import cli, imagecmd

path = Path(sys.argv[1])
stub = argparse.Namespace(config_path=path)
imagecmd._config = lambda args: stub
args = argparse.Namespace(project_root=None, machine=None, wait_lock=5)
out, err = io.StringIO(), io.StringIO()
try:
    with redirect_stdout(out), redirect_stderr(err):
        rc = imagecmd._cmd_sandbox_write_defaults(args)
except cli.Refusal as exc:
    remedy = cli._refusal_remedy(argparse.Namespace(command="sandbox"), exc)
    sys.stdout.write(f"3\n{out.getvalue()}---STDERR---\nREFUSED: {exc}\nREMEDY: {remedy}\n---CONFIG---\n")
    sys.stdout.write(json.dumps(cli._read_config(path), sort_keys=True) + "\n")
    sys.exit(0)
sys.stdout.write(f"{rc}\n{out.getvalue()}---STDERR---\n{err.getvalue()}---CONFIG---\n")
sys.stdout.write(json.dumps(cli._read_config(path), sort_keys=True) + "\n")
"####;

    /// Oracle differential (#1401): Python
    /// `_cmd_sandbox_write_defaults` on a fixture config file
    /// vs `sandbox_write_defaults` on the same raw config.
    #[test]
    fn write_defaults_matches_python_oracle() {
        let repo = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(|p| p.parent())
            .expect("repo root")
            .to_path_buf();
        let root =
            std::env::temp_dir().join(format!("wrkslotsd-write-defaults-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("dir");
        let driver_path = root.join("write_defaults_driver.py");
        std::fs::write(&driver_path, WRITE_DEFAULTS_DRIVER).expect("driver");
        let complete = {
            let mut raw = json!({"name": "fixture"});
            raw["sandbox"] = default_config_obj();
            raw
        };
        for (case, raw) in [
            ("absent", json!({"name": "fixture"})),
            ("partial", json!({"sandbox": {"isolation": "root"}})),
            ("complete", complete),
            ("non-object", json!({"sandbox": "nope"})),
            (
                "partial-limits",
                json!({"sandbox": {"limits": {"memory_max": "1G"}}}),
            ),
        ] {
            let config_path = root.join(format!("config-{case}.json"));
            std::fs::write(&config_path, serde_json::to_string(&raw).expect("raw json"))
                .expect("config");
            let output = std::process::Command::new("python3")
                .arg(&driver_path)
                .arg(&config_path)
                .env("WRKSLOTS_PY_ROOT", repo.join("py"))
                .output()
                .expect("python oracle runs");
            assert!(output.status.success(), "case {case}: {:?}", output.stderr);
            let text = String::from_utf8(output.stdout).expect("utf8");
            let (head, rest) = text.split_once('\n').expect("exit line");
            let (io, final_config) = rest.split_once("---CONFIG---\n").expect("config marker");
            let (stdout, stderr) = io.split_once("---STDERR---\n").expect("marker");
            let (exit, out, err, updated) =
                sandbox_write_defaults(&raw, &config_path.to_string_lossy());
            assert_eq!(
                (exit, out, err),
                (
                    head.trim().parse::<i32>().expect("exit"),
                    stdout.to_string(),
                    stderr.to_string()
                ),
                "case {case}"
            );
            let ours = updated.unwrap_or(raw);
            assert_eq!(
                py_json_compact_sorted(&ours),
                final_config.trim_end(),
                "case {case} config"
            );
        }
        std::fs::remove_dir_all(&root).expect("cleanup");
    }

    const PREPARE_DRIVER: &str = r####"import io, os, sys
from contextlib import redirect_stderr
from pathlib import Path
sys.path.insert(0, os.environ["WRKSLOTS_PY_ROOT"])
from wrkslots import sandbox

base = Path(sys.argv[1])
home = base / "home"
view = sandbox.SlotView(slot="slot-a", slot_type="agent", slot_path=base / "slot-a", state_directory=base / "state" / "slot-a", git_directories=(), control_directory=base / "control", representation="worktrees", project_root=base / "project", coordinator=False, writable=(), propagate=())
settings = sandbox.settings_from_obj({})
err = io.StringIO()
def dump(label):
    state = view.state_directory
    rows = []
    for path in sorted(state.rglob("*")):
        rel = str(path.relative_to(state))
        if path.is_symlink():
            rows.append(f"{rel}|link|{os.readlink(path)}")
        elif path.is_dir():
            rows.append(f"{rel}|dir")
        else:
            rows.append(f"{rel}|file|{path.read_text()}")
    sys.stdout.write(f"== {label}\n" + "\n".join(rows) + "\n")
with redirect_stderr(err):
    sandbox.prepare_state(view, settings, home)
    dump("first")
    sandbox.prepare_state(view, settings, home)
    dump("second")
    (home / "docs").rmdir()
    (home / "newfile.txt").write_text("n")
    sandbox.prepare_state(view, settings, home)
    dump("third")
sys.stdout.write("---STDERR---\n" + err.getvalue())
"####;

    fn prepare_fixture(tag: &str) -> PathBuf {
        let root =
            std::env::temp_dir().join(format!("wrkslotsd-prepare-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let home = root.join("home");
        for dir in [
            home.join(".claude"),
            home.join(".cache"),
            home.join("docs"),
            home.join("bin"),
            root.join("slot-a"),
            root.join("state/slot-a"),
            root.join("control"),
            root.join("project"),
        ] {
            std::fs::create_dir_all(&dir).expect("fixture dir");
        }
        std::fs::write(home.join("plain.txt"), "x").expect("file");
        std::fs::write(home.join(".claude.json"), "{}").expect("private file");
        std::os::unix::fs::symlink(home.join("plain.txt"), home.join("alink")).expect("link");
        root
    }

    fn dump_state(state: &Path) -> Vec<String> {
        let mut paths = Vec::new();
        fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
            let mut entries: Vec<PathBuf> = std::fs::read_dir(dir)
                .expect("read state")
                .map(|entry| entry.expect("entry").path())
                .collect();
            entries.sort();
            for entry in entries {
                out.push(entry.clone());
                if entry.is_dir()
                    && !entry
                        .symlink_metadata()
                        .is_ok_and(|meta| meta.file_type().is_symlink())
                {
                    walk(&entry, out);
                }
            }
        }
        walk(state, &mut paths);
        paths
            .iter()
            .map(|path| {
                let rel = path
                    .strip_prefix(state)
                    .expect("relative")
                    .to_string_lossy()
                    .into_owned();
                if path
                    .symlink_metadata()
                    .is_ok_and(|meta| meta.file_type().is_symlink())
                {
                    format!(
                        "{rel}|link|{}",
                        std::fs::read_link(path)
                            .expect("link target")
                            .to_string_lossy()
                    )
                } else if path.is_dir() {
                    format!("{rel}|dir")
                } else {
                    format!(
                        "{rel}|file|{}",
                        std::fs::read_to_string(path).expect("file text")
                    )
                }
            })
            .collect()
    }

    /// Oracle differential (#1363): Python `prepare_state`
    /// vs the Rust port on identical fixture trees through
    /// build, rebuild, and stale-placeholder removal.
    #[test]
    fn prepare_state_matches_python_oracle() {
        let repo = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(|p| p.parent())
            .expect("repo root")
            .to_path_buf();
        let py_root = prepare_fixture("python");
        let rs_root = prepare_fixture("rust");
        // Normalise the differing roots out of the dumps.
        let driver_path = py_root.join("prepare_driver.py");
        std::fs::write(&driver_path, PREPARE_DRIVER).expect("driver");
        let output = std::process::Command::new("python3")
            .arg(&driver_path)
            .arg(&py_root)
            .env("WRKSLOTS_PY_ROOT", repo.join("py"))
            .output()
            .expect("python oracle runs");
        assert!(output.status.success(), "{:?}", output.stderr);
        let text = String::from_utf8(output.stdout).expect("utf8");
        let expected = text.replace(&py_root.to_string_lossy().into_owned(), "ROOT");
        let view = spec_view(&rs_root, false);
        let settings = SandboxSettings::default();
        let home = rs_root.join("home");
        let mut out = String::new();
        let mut warnings = Vec::new();
        for (label, mutate) in [("first", false), ("second", false), ("third", true)] {
            if mutate {
                std::fs::remove_dir(home.join("docs")).expect("remove docs");
                std::fs::write(home.join("newfile.txt"), "n").expect("new file");
            }
            warnings.extend(prepare_state(&view, &settings, &home, 4242).expect("prepare"));
            out.push_str(&format!("== {label}\n"));
            out.push_str(&dump_state(&rs_root.join("state/slot-a")).join("\n"));
            out.push('\n');
        }
        out.push_str("---STDERR---\n");
        for warning in &warnings {
            out.push_str(&format!("{warning}\n"));
        }
        let ours = out.replace(&rs_root.to_string_lossy().into_owned(), "ROOT");
        assert_eq!(ours, expected);
        std::fs::remove_dir_all(&py_root).expect("cleanup");
        std::fs::remove_dir_all(&rs_root).expect("cleanup");
    }

    const CHILD_ENV_DRIVER: &str = r####"import json, os, sys
from pathlib import Path
sys.path.insert(0, os.environ["WRKSLOTS_PY_ROOT"])
from wrkslots import sandbox

case, base = sys.argv[1], Path(sys.argv[2])
coordinator = case.startswith("coordinator")
extra = {}
if case in ("kache-store", "kache-storeless", "kache-deliberate", "coordinator-cache-root"):
    extra = {"build_cache_root": base / "targets" / "slot-a", "kache": case != "kache-deliberate"}
    if case in ("kache-store", "coordinator-cache-root"):
        extra["kache_store"] = base / "kache-store"
view = sandbox.SlotView(slot="box-a" if coordinator else "slot-a", slot_type="box" if coordinator else "agent", slot_path=base / "slot-a", state_directory=base / "state" / "slot-a", git_directories=(), control_directory=base / "control", representation="worktrees", project_root=base / "project", coordinator=coordinator, writable=(), propagate=(), **extra)
isolation = "cgroup" if case == "slot-cgroup" else "userns"
env = {"EXTRA": "~/x"}
if case == "kache-deliberate":
    env |= {"KACHE_CACHE_DIR": "/deliberate", "RUSTC_WRAPPER": "my-wrapper", "WRKSLOTS_BUCK_OUT_ROOT": "/deliberate-buck-out", "WRKSLOTS_BUILD_CACHE_ROOT": "/deliberate-cache", "CARGO_TARGET_DIR": "/deliberate-cargo"}
settings = sandbox.settings_from_obj({"isolation": isolation, "env": env})
environ = {"HOME": str(base / "home"), "PATH": "/usr/bin", "INVOCATION_ID": "x", "TMPDIR": "/host-tmp", "WRKSLOTS_BOX": "old", "WRKSLOTS_SLOT": "old", "RUSTC_WRAPPER": "/stale/kache", "KACHE_CACHE_DIR": "/stale/store", "KACHE_CONFIG": "/stale/store/kache.toml", "KACHE_RUSTC_PATH_NORMALIZE": "1", "KACHE_SOME_FUTURE_KNOB": "1", "WRKSLOTS_BUCK_OUT_ROOT": "/stale/buck-out", "WRKSLOTS_BUILD_CACHE_ROOT": "/stale/cache", "CARGO_TARGET_DIR": "/stale/cache/cargo", "KEEP": "yes"}
result = sandbox.child_environment(view, settings, environ)
sys.stdout.write(json.dumps(list(result.items())) + "\n")
"####;

    /// Oracle differential (#1363): Python
    /// `child_environment` vs the Rust port, ordered pairs.
    #[test]
    fn child_environment_matches_python_oracle() {
        let repo = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(|p| p.parent())
            .expect("repo root")
            .to_path_buf();
        let root = std::env::temp_dir().join(format!("wrkslotsd-child-env-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("dir");
        let driver_path = root.join("child_env_driver.py");
        std::fs::write(&driver_path, CHILD_ENV_DRIVER).expect("driver");
        for (case, isolation, coordinator) in [
            ("slot-userns", "userns", false),
            ("slot-cgroup", "cgroup", false),
            ("coordinator", "userns", true),
            // #2946: every case starts from a dirty parent wrapping
            // builds at a stale store -- active replaces it exactly,
            // inactive pops it, settings.env may re-add one on purpose.
            ("kache-store", "userns", false),
            ("kache-storeless", "userns", false),
            ("kache-deliberate", "userns", false),
            // #2973: a coordinator carrying a cache root (and an
            // active store) still gets no slot roots of its own.
            ("coordinator-cache-root", "userns", true),
        ] {
            let output = std::process::Command::new("python3")
                .arg(&driver_path)
                .arg(case)
                .arg(&root)
                .env("WRKSLOTS_PY_ROOT", repo.join("py"))
                .output()
                .expect("python oracle runs");
            assert!(output.status.success(), "case {case}: {:?}", output.stderr);
            let view = SlotView {
                slot: if coordinator { "box-a" } else { "slot-a" }.to_string(),
                slot_type: if coordinator { "box" } else { "agent" }.to_string(),
                slot_path: root.join("slot-a"),
                state_directory: root.join("state/slot-a"),
                git_directories: Vec::new(),
                control_directory: root.join("control"),
                representation: "worktrees".to_string(),
                project_root: Some(root.join("project")),
                coordinator,
                writable: Vec::new(),
                propagate: Vec::new(),
                build_cache_root: matches!(
                    case,
                    "kache-store"
                        | "kache-storeless"
                        | "kache-deliberate"
                        | "coordinator-cache-root"
                )
                .then(|| root.join("targets/slot-a")),
                kache: matches!(
                    case,
                    "kache-store" | "kache-storeless" | "coordinator-cache-root"
                ),
                kache_wrapper: "kache".to_string(),
                kache_store: matches!(case, "kache-store" | "coordinator-cache-root")
                    .then(|| root.join("kache-store")),
                eden_checkout: None,
                eden_backing: None,
                eden_backing_writable: false,
                eden_cache: None,
                eden_problem: None,
                eden_hidden: Vec::new(),
                checkout_alias: None,
            };
            let settings = settings_from_obj(&json!({
                "isolation": isolation,
                "env": if case == "kache-deliberate" {
                    json!({"EXTRA": "~/x", "KACHE_CACHE_DIR": "/deliberate",
                           "RUSTC_WRAPPER": "my-wrapper",
                           "WRKSLOTS_BUCK_OUT_ROOT": "/deliberate-buck-out",
                           "WRKSLOTS_BUILD_CACHE_ROOT": "/deliberate-cache",
                           "CARGO_TARGET_DIR": "/deliberate-cargo"})
                } else {
                    json!({"EXTRA": "~/x"})
                }
            }))
            .expect("settings");
            let environ: Vec<(String, String)> = [
                ("HOME", root.join("home").to_string_lossy().into_owned()),
                ("PATH", "/usr/bin".to_string()),
                ("INVOCATION_ID", "x".to_string()),
                ("TMPDIR", "/host-tmp".to_string()),
                ("WRKSLOTS_BOX", "old".to_string()),
                ("WRKSLOTS_SLOT", "old".to_string()),
                ("RUSTC_WRAPPER", "/stale/kache".to_string()),
                ("KACHE_CACHE_DIR", "/stale/store".to_string()),
                ("KACHE_CONFIG", "/stale/store/kache.toml".to_string()),
                ("KACHE_RUSTC_PATH_NORMALIZE", "1".to_string()),
                ("KACHE_SOME_FUTURE_KNOB", "1".to_string()),
                ("WRKSLOTS_BUCK_OUT_ROOT", "/stale/buck-out".to_string()),
                ("WRKSLOTS_BUILD_CACHE_ROOT", "/stale/cache".to_string()),
                ("CARGO_TARGET_DIR", "/stale/cache/cargo".to_string()),
                ("KEEP", "yes".to_string()),
            ]
            .iter()
            .map(|(key, value)| (key.to_string(), value.clone()))
            .collect();
            let ours = child_environment(
                &view,
                &settings,
                &environ,
                &root.join("home").to_string_lossy(),
            );
            // Pinned absolutely as well as against the oracle: no
            // stale wrapper survives any case.
            let wrapper: Vec<(&str, &str)> = ours
                .iter()
                .filter(|(key, _)| key == "RUSTC_WRAPPER" || key.starts_with("KACHE_"))
                .map(|(key, value)| (key.as_str(), value.as_str()))
                .collect();
            let store = root.join("kache-store");
            let store_text = store.to_string_lossy().into_owned();
            let config_text = store.join("kache.toml").to_string_lossy().into_owned();
            let run_text = store.join("run").to_string_lossy().into_owned();
            let expected: Vec<(&str, &str)> = match case {
                "kache-store" => vec![
                    ("RUSTC_WRAPPER", "kache"),
                    ("KACHE_RUSTC_PATH_NORMALIZE", "0"),
                    ("KACHE_CC_PATH_NORMALIZE", "0"),
                    ("KACHE_BUILD_SCRIPT_CACHE", "0"),
                    ("KACHE_CACHE_DIR", &store_text),
                    ("KACHE_CONFIG", &config_text),
                    ("KACHE_RUNTIME_DIR", &run_text),
                ],
                "kache-deliberate" => vec![
                    ("KACHE_CACHE_DIR", "/deliberate"),
                    ("RUSTC_WRAPPER", "my-wrapper"),
                ],
                _ => Vec::new(),
            };
            assert_eq!(wrapper, expected, "case {case}");
            // #2973 buck-out-cache-root, pinned the same way: this
            // slot's <root>/buck-out when a cache root is present
            // (settings.env may override it deliberately), absent
            // with no root and in coordinator boxes -- never the
            // stale inherited value every case starts from.
            let buck_out = root
                .join("targets/slot-a/buck-out")
                .to_string_lossy()
                .into_owned();
            let expected_buck_out: Option<&str> = match case {
                "kache-store" | "kache-storeless" => Some(&buck_out),
                "kache-deliberate" => Some("/deliberate-buck-out"),
                _ => None,
            };
            assert_eq!(
                ours.iter()
                    .find(|(key, _)| key == "WRKSLOTS_BUCK_OUT_ROOT")
                    .map(|(_, value)| value.as_str()),
                expected_buck_out,
                "case {case}"
            );
            // #3328, the other two roots the same way: this slot's
            // when it has one, absent with no root and in coordinator
            // boxes, and settings.env may still name either on
            // purpose. A slot with none of its own must never build
            // into the stale root every case starts from.
            let cache_root = root.join("targets/slot-a");
            let cache_text = cache_root.to_string_lossy().into_owned();
            let cargo_text = cache_root.join("cargo").to_string_lossy().into_owned();
            let expected_roots: Vec<(&str, &str)> = match case {
                "kache-store" | "kache-storeless" => vec![
                    ("CARGO_TARGET_DIR", &cargo_text),
                    ("WRKSLOTS_BUILD_CACHE_ROOT", &cache_text),
                ],
                "kache-deliberate" => vec![
                    ("CARGO_TARGET_DIR", "/deliberate-cargo"),
                    ("WRKSLOTS_BUILD_CACHE_ROOT", "/deliberate-cache"),
                ],
                _ => Vec::new(),
            };
            let roots: Vec<(&str, &str)> = ours
                .iter()
                .filter(|(key, _)| key == "CARGO_TARGET_DIR" || key == "WRKSLOTS_BUILD_CACHE_ROOT")
                .map(|(key, value)| (key.as_str(), value.as_str()))
                .collect();
            assert_eq!(roots, expected_roots, "case {case}");
            let ours_text = format!(
                "[{}]",
                ours.iter()
                    .map(|(key, value)| {
                        format!("[{}, {}]", py_json_string(key), py_json_string(value))
                    })
                    .collect::<Vec<_>>()
                    .join(", ")
            );
            assert_eq!(
                ours_text,
                String::from_utf8(output.stdout).expect("utf8").trim_end(),
                "case {case}"
            );
        }
        std::fs::remove_dir_all(&root).expect("cleanup");
    }

    const SPEC_DRIVER: &str = r####"import json, os, sys
from pathlib import Path
sys.path.insert(0, os.environ["WRKSLOTS_PY_ROOT"])
from wrkslots import sandbox

case, base = sys.argv[1], Path(sys.argv[2])
os.environ.pop("GATE_ADMISSION_DIR", None)
os.environ["USER"] = "fixture-user"
root = base
home = root / "home"
if case in ("runtime", "bad-runtime"):
    runtime = root / "runtime"
    runtime.mkdir(parents=True, exist_ok=True)
    if case == "bad-runtime":
        (runtime / "wrkslots").mkdir(mode=0o755, exist_ok=True)
    os.environ["XDG_RUNTIME_DIR"] = str(runtime)
else:
    os.environ.pop("XDG_RUNTIME_DIR", None)
coordinator = case == "coordinator"
eden = case.startswith("eden")
view = sandbox.SlotView(
    slot="box-a" if coordinator else "slot-a",
    slot_type="box" if coordinator else "agent",
    slot_path=root / "project" if coordinator else root / "slot-a",
    state_directory=root / "state" / "slot-a",
    git_directories=() if coordinator else (root / "gitcommon",),
    control_directory=root / "control",
    representation="worktrees",
    project_root=root / "project",
    coordinator=coordinator,
    writable=(root / "project",) if coordinator else (),
    propagate=(root / "control",) if coordinator else (),
    eden_checkout=root / "mounts/lane-a" if eden else None,
    eden_backing=(root / "image/.eden-backing/repo" if case.startswith(("eden-in-image", "eden-problem", "eden-closed")) else root / "host-backing/eden-backing") if eden else None,
    eden_backing_writable=case == "eden-in-image",
    eden_cache=root / "image/.hgcache" if case.startswith(("eden-in-image", "eden-problem", "eden-closed")) else None,
    eden_problem="Eden cache is linked; seed or repair the in-image backing first" if case.startswith(("eden-problem", "eden-closed")) else None,
    eden_hidden=(root / "other/.eden-state",) if eden else (),
    checkout_alias=None if case == "eden-problem-closed" else (root / "host-backing/eden-backing/alias" if case == "eden-masked" else root / "checkout") if eden else None,
)
raw = {"home": "hidden"} if case == "agent-hidden" else {"home_hidden": [".ssh", "private-thing"]} if eden else {}
settings = sandbox.settings_from_obj(raw)
policy = "isolated" if case == "agent-isolated" else "inherit"
if case == "bad-policy":
    policy = "bogus"
try:
    spec = sandbox.build_spec(view, settings, home, view.slot_path, slot_writable=(case not in ("agent-closed", "eden-problem-closed", "eden-closed-alias")), git_config_policy=policy)
except sandbox.SandboxError as exc:
    sys.stdout.write(f"ERR\n{exc}\n")
    sys.exit(0)
sys.stdout.write("OK\n" + json.dumps(spec, sort_keys=True) + "\n")
"####;

    fn spec_fixture(tag: &str) -> PathBuf {
        let root =
            std::env::temp_dir().join(format!("wrkslotsd-spec-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let home = root.join("home");
        for dir in [
            home.join(".claude"),
            home.join(".cargo/registry"),
            home.join(".config/muse"),
            home.join(".gemini/antigravity-cli"),
            home.join(".cache"),
            home.join("bin"),
            home.join("docs"),
            root.join("slot-a"),
            root.join("state/slot-a"),
            root.join("gitcommon"),
            root.join("control"),
            root.join("project/ai_docs"),
        ] {
            std::fs::create_dir_all(&dir).expect("fixture dir");
        }
        std::fs::write(home.join("plain.txt"), "x").expect("file");
        std::fs::write(home.join(".claude.json"), "{}").expect("private file");
        #[cfg(unix)]
        std::os::unix::fs::symlink(home.join("plain.txt"), home.join("alink")).expect("link");
        root
    }

    fn spec_view(root: &Path, coordinator: bool) -> SlotView {
        SlotView {
            slot: if coordinator { "box-a" } else { "slot-a" }.to_string(),
            slot_type: if coordinator { "box" } else { "agent" }.to_string(),
            slot_path: if coordinator {
                root.join("project")
            } else {
                root.join("slot-a")
            },
            state_directory: root.join("state/slot-a"),
            git_directories: if coordinator {
                Vec::new()
            } else {
                vec![root.join("gitcommon")]
            },
            control_directory: root.join("control"),
            representation: "worktrees".to_string(),
            project_root: Some(root.join("project")),
            coordinator,
            writable: if coordinator {
                vec![root.join("project")]
            } else {
                Vec::new()
            },
            propagate: if coordinator {
                vec![root.join("control")]
            } else {
                Vec::new()
            },
            build_cache_root: None,
            kache: false,
            kache_wrapper: "kache".to_string(),
            kache_store: None,
            eden_checkout: None,
            eden_backing: None,
            eden_backing_writable: false,
            eden_cache: None,
            eden_problem: None,
            eden_hidden: Vec::new(),
            checkout_alias: None,
        }
    }

    /// Oracle differential (#1317): Python `build_spec` vs the
    /// Rust port on the same fixture `$HOME`, compared as
    /// sorted-key JSON.
    #[test]
    fn build_spec_matches_python_oracle() {
        let repo = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(|p| p.parent())
            .expect("repo root")
            .to_path_buf();
        let root = spec_fixture("oracle");
        for dir in [
            root.join("mounts/lane-a"),
            root.join("host-backing/eden-backing/alias"),
            root.join("other/.eden-state"),
            root.join("checkout"),
            root.join("home/private-thing"),
            root.join("image/.eden-backing/repo"),
        ] {
            std::fs::create_dir_all(&dir).expect("eden fixture dir");
        }
        let driver_path = root.join("spec_driver.py");
        std::fs::write(&driver_path, SPEC_DRIVER).expect("driver");
        let uid = {
            use std::os::unix::fs::MetadataExt;
            std::fs::metadata(&root).expect("meta").uid()
        };
        for (case, coordinator, hidden, closed, policy) in [
            ("agent-ro", false, false, false, "inherit"),
            ("agent-hidden", false, true, false, "inherit"),
            ("agent-closed", false, false, true, "inherit"),
            ("agent-isolated", false, false, false, "isolated"),
            ("coordinator", true, false, false, "inherit"),
            ("bad-policy", false, false, false, "bogus"),
            ("runtime", false, false, false, "inherit"),
            ("bad-runtime", false, false, false, "inherit"),
            // #3195: an Eden mount outside the slot with an alias, and
            // an alias under the masked backing store, which the view
            // would cover after binding it. The refusal text has to
            // agree exactly, not merely both refuse.
            ("eden-alias", false, false, false, "inherit"),
            ("eden-masked", false, false, false, "inherit"),
            // #1567: a configured store binds with its cache, named
            // even when a print hasn't created the cache; a problem
            // refuses a writable spec, a closed set masks it, and a
            // closed alias reports the closed set, not the store.
            ("eden-in-image", false, false, false, "inherit"),
            ("eden-problem", false, false, false, "inherit"),
            ("eden-problem-closed", false, false, true, "inherit"),
            ("eden-closed-alias", false, false, true, "inherit"),
        ] {
            if case == "bad-runtime" {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::remove_dir_all(root.join("runtime"));
                let dir = root.join("runtime/wrkslots");
                std::fs::create_dir_all(&dir).expect("spec dir");
                std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755))
                    .expect("mode");
            }
            let output = std::process::Command::new("python3")
                .arg(&driver_path)
                .arg(case)
                .arg(&root)
                .env("WRKSLOTS_PY_ROOT", repo.join("py"))
                .output()
                .expect("python oracle runs");
            assert!(output.status.success(), "case {case}: {:?}", output.stderr);
            let text = String::from_utf8(output.stdout).expect("utf8");
            let (head, rest) = text.split_once('\n').expect("marker");
            let mut view = spec_view(&root, coordinator);
            if case.starts_with("eden") {
                view.eden_checkout = Some(root.join("mounts/lane-a"));
                let in_image = case.starts_with("eden-in-image")
                    || case.starts_with("eden-problem")
                    || case.starts_with("eden-closed");
                view.eden_backing = Some(if in_image {
                    root.join("image/.eden-backing/repo")
                } else {
                    root.join("host-backing/eden-backing")
                });
                view.eden_backing_writable = case == "eden-in-image";
                view.eden_cache = in_image.then(|| root.join("image/.hgcache"));
                view.eden_problem = (case.starts_with("eden-problem")
                    || case.starts_with("eden-closed"))
                .then(|| {
                    "Eden cache is linked; seed or repair the in-image backing first".to_string()
                });
                view.eden_hidden = vec![root.join("other/.eden-state")];
                view.checkout_alias = if case == "eden-problem-closed" {
                    None
                } else if case == "eden-masked" {
                    Some(root.join("host-backing/eden-backing/alias"))
                } else {
                    Some(root.join("checkout"))
                };
            }
            let settings = if hidden {
                settings_from_obj(&json!({"home": "hidden"})).expect("settings")
            } else if case.starts_with("eden") {
                settings_from_obj(&json!({"home_hidden": [".ssh", "private-thing"]}))
                    .expect("settings")
            } else {
                SandboxSettings::default()
            };
            let facts = SpecFacts {
                user: "fixture-user".to_string(),
                uid,
                mountinfo: None,
                gate_dir: None,
                xdg_runtime_dir: if case.starts_with("runtime") || case == "bad-runtime" {
                    Some(root.join("runtime"))
                } else {
                    None
                },
            };
            let ours = build_spec(
                &view,
                &settings,
                &root.join("home"),
                &view.slot_path.clone(),
                !closed,
                policy,
                &facts,
            );
            if head == "ERR" {
                let message = ours.expect_err("refusal");
                assert_eq!(message, rest.trim_end(), "case {case}");
            } else {
                let spec = ours.expect("spec");
                assert_eq!(
                    py_json_compact_sorted(&spec),
                    rest.trim_end(),
                    "case {case}"
                );
            }
        }
        // HOME=/ refuses identically without an oracle round trip.
        let view = spec_view(&root, false);
        let facts = SpecFacts {
            user: "fixture-user".to_string(),
            uid,
            ..Default::default()
        };
        let message = build_spec(
            &view,
            &SandboxSettings::default(),
            Path::new("/"),
            &view.slot_path.clone(),
            true,
            "inherit",
            &facts,
        )
        .expect_err("root home refusal");
        assert_eq!(message, "refusing to box a command with HOME=/");
        std::fs::remove_dir_all(&root).expect("cleanup");
    }

    #[test]
    fn aliases_and_expand_path_match_python() {
        let home = Path::new("/data/home/user");
        let mountinfo = "\
1 2 0:1 / /data rw - ext4 /dev/sda rw\n\
2 3 0:1 /home/user /data/home/user rw - ext4 /dev/sda rw\n\
3 4 0:1 / /elsewhere rw - ext4 /dev/sda rw\n";
        // /elsewhere exposes the same device root `/`, so the
        // home directory appears below it.
        let aliases = path_aliases(home, Some(mountinfo));
        assert_eq!(aliases[0], home);
        assert_eq!(
            expand_path("~/x/$USER/${HOME}/$HOMELY", "/home/u", "bob"),
            "/home/u/x/bob//home/u/$HOMELY"
        );
        assert_eq!(expand_path("~", "/home/u", "bob"), "/home/u");
    }
}
