//! `load_config` validation parity: resolve and validate `.wrkslots.yml`.
//!
//! Reproduces the existing loader's checks and normalized `Config` document
//! for a fixture root: root discovery by explicit `--root`, exact top-level
//! keys, schema, machine, relative-inside paths with symlink refusal, layout
//! and control directory, remote and landed-ref rules, liveness commands,
//! caps, glob/hook tuples, disk thresholds, and the image and sandbox
//! sections with their defaults spelled out. Read-only: unlike the existing
//! loader it never activates (mounts) image-backed slots; on a `worktree`
//! project (the default) the loaders agree exactly.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde_json::{json, Map, Value};

use crate::yamlconfig;

type Result<T> = std::result::Result<T, String>;

const SCHEMA: i64 = 2;
/// The wrkslots version this build is, as `min_wrkslots_version` names it;
/// always the Python edition's `wrkslots.__version__` (#1109).
pub(crate) const WRKSLOTS_VERSION: &str = "0.32.1";
/// First version that understands `validate_root` (#2698).
pub(crate) const VALIDATE_ROOT_MIN_VERSION: &str = "0.11.0";
/// The release whose readers understand `planned.attach_existing` in a
/// create journal, as Python's `_CREATE_ATTACH_MIN_VERSION`. A journal
/// that attaches a pre-existing local branch carries it as
/// `x.min_wrkslots_version`, so an older reader refuses by version
/// instead of calling the branch unrecorded (#1124). Ordinary create
/// journals carry neither the field nor the floor.
pub(crate) const CREATE_ATTACH_MIN_VERSION: &str = "0.24.1";
/// Untracked per-host override beside the tracked configuration
/// (#3081 wrkslots-host-override), as the Python edition names it.
/// Only the host keys below may differ per host.
const LOCAL_CONFIG_NAME: &str = ".wrkslots.local.yml";
const LOCAL_OVERRIDE_KEYS: [&str; 5] = [
    "eden_host_cap",
    "eden_mount_root",
    "machine",
    "sandbox.limits.slot_cpu_quotas",
    "worktrees_image.machines",
];
/// First version that reads the local override (#3081); a tracked
/// file beside one must name it, as Python requires.
const LOCAL_OVERRIDE_MIN_VERSION: &str = "0.13.0";
const REQUIRED: [&str; 6] = [
    "schema",
    "worktrees_dir",
    "default_remote",
    "default_landed_ref",
    "heartbeat_ttl_seconds",
    "liveness_command",
];
const OPTIONAL: [&str; 43] = [
    "machine",
    "liveness_batch_command",
    "max_active_slots",
    "eden_host_cap",
    "eden_mount_root",
    "eden_in_image_mounts",
    "eden_mount_protocol",
    "eden_hand_unit_patterns",
    "eden_probe_slice",
    "build_cache_root",
    "kache",
    "kache_store",
    "kache_daemon_unit",
    "validate_root",
    "layout",
    "cache_globs",
    "repo_cache_globs",
    "post_provision_hooks",
    "pre_remove_hooks",
    "identity",
    "harness_repo",
    "product_repos",
    "share_submodules",
    "salvage_push_remotes",
    "remote_ssh_commands",
    "ttl_rescue_ref_root",
    "reclaimable_ignored_paths",
    "validation_exclusion_roots",
    "provisioned_allowlist",
    "disk_advisory_bytes",
    "disk_provisioning_floor_bytes",
    "disk_emergency_bytes",
    "slot_representation",
    "retire_freeze",
    "proc_scan_bound_seconds",
    "image",
    "sandbox",
    "worktrees_image",
    "reservation_image",
    "min_wrkslots_version",
    "ignorable_keys",
    "reader_floor",
    "writer_ceiling",
];

/// Unknown keys this process has already warned it ignores (#1109).
static WARNED_IGNORED_KEYS: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

pub(crate) fn version_tuple(text: &str, label: &str) -> Result<(u64, u64, u64)> {
    let invalid = || {
        format!(
            "{label} must be a version MAJOR.MINOR.PATCH, such as {WRKSLOTS_VERSION}; found {}",
            crate::storage_state::py_repr(text)
        )
    };
    let parts: Vec<&str> = text.split('.').collect();
    if parts.len() != 3 {
        return Err(invalid());
    }
    let mut numbers = [0u64; 3];
    for (slot, part) in numbers.iter_mut().zip(&parts) {
        let digits = !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit());
        if !digits || (part.len() > 1 && part.starts_with('0')) {
            return Err(invalid());
        }
        *slot = part.parse().map_err(|_| invalid())?;
    }
    Ok((numbers[0], numbers[1], numbers[2]))
}

/// The key names a configuration's `ignorable_keys` lists, validated.
pub(crate) fn ignorable_keys(raw: &Map<String, Value>) -> Result<BTreeSet<String>> {
    let Some(listed) = raw.get("ignorable_keys") else {
        return Ok(BTreeSet::new());
    };
    let not_names = || "configuration.ignorable_keys must be a list of key names".to_string();
    let items = listed.as_array().ok_or_else(not_names)?;
    let mut names = BTreeSet::new();
    for item in items {
        let name = item.as_str().ok_or_else(not_names)?;
        let shaped = !name.is_empty()
            && name.len() <= 64
            && name.as_bytes()[0].is_ascii_lowercase()
            && name
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_');
        if !shaped {
            return Err(format!(
                "configuration.ignorable_keys: invalid key name {}; use lowercase letters, digits and '_', starting with a letter",
                crate::storage_state::py_repr(name)
            ));
        }
        if !names.insert(name.to_string()) {
            return Err("configuration.ignorable_keys must not contain duplicates".to_string());
        }
    }
    Ok(names)
}

/// Apply `min_wrkslots_version` and `ignorable_keys` (#1109); see the
/// Python edition's `_forward_compatible_config`.
fn forward_compatible(raw: &Map<String, Value>, path: &Path) -> Result<Map<String, Value>> {
    if let Some(value) = raw.get("min_wrkslots_version") {
        let required = as_str(value, "configuration.min_wrkslots_version")?;
        if version_tuple(required, "configuration.min_wrkslots_version")?
            > version_tuple(WRKSLOTS_VERSION, "wrkslots version")?
        {
            return Err(format!(
                "configuration {} requires wrkslots {required} or later (min_wrkslots_version); this is wrkslots {WRKSLOTS_VERSION}. Run a newer wrkslots for this project",
                path.display()
            ));
        }
    }
    let ignorable = ignorable_keys(raw)?;
    if ignorable.contains("reservation_image") {
        return Err(
            "configuration.ignorable_keys must not list reservation_image: \
             the key is a storage fence (#2814), and a reader that does not \
             know it must refuse the file naming the key, never ignore it"
                .to_owned(),
        );
    }
    let ignored: Vec<&String> = raw
        .keys()
        .filter(|key| {
            !REQUIRED.contains(&key.as_str())
                && !OPTIONAL.contains(&key.as_str())
                && ignorable.contains(*key)
        })
        .collect();
    if !ignored.is_empty() {
        let mut warned = WARNED_IGNORED_KEYS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for key in &ignored {
            if warned.insert((*key).clone()) {
                eprintln!(
                    "WARNING: wrkslots {WRKSLOTS_VERSION} ignores configuration key {key} in {}: it does not know the key, and ignorable_keys lists it",
                    path.display()
                );
            }
        }
    }
    Ok(raw
        .iter()
        .filter(|(key, _)| !ignored.contains(key))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect())
}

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

pub(crate) fn short_hostname() -> Result<String> {
    let raw = std::fs::read_to_string("/proc/sys/kernel/hostname")
        .map_err(|error| format!("cannot read the machine hostname: {error}"))?;
    let name = raw.trim().split('.').next().unwrap_or_default().to_string();
    validate_name(&name, "machine")?;
    Ok(name)
}

pub(crate) fn validate_name(value: &str, label: &str) -> Result<String> {
    if name_valid(value) {
        Ok(value.to_owned())
    } else {
        Err(format!(
            "invalid {label} {value:?}; use 1-64 letters, digits, '.', '_', or '-'"
        ))
    }
}

pub(crate) fn validate_remote(value: &str) -> Result<String> {
    let shaped = !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_alphanumeric())
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'/' | b'-'));
    if !shaped || value.starts_with('-') || value.ends_with('/') || value.contains("..") {
        return Err(format!("invalid remote name {value:?}"));
    }
    Ok(value.to_owned())
}

fn validate_ref(value: &str, label: &str) -> Result<()> {
    if value.is_empty()
        || value.starts_with('-')
        || value.chars().any(char::is_whitespace)
        || value.contains("..")
        || value.ends_with('/')
        || value.ends_with('.')
    {
        return Err(format!("invalid {label} {value:?}"));
    }
    Ok(())
}

pub(crate) fn validate_full_ref(value: &str, label: &str) -> Result<String> {
    validate_ref(value, label)?;
    let forbidden = [' ', '~', '^', ':', '?', '*', '[', '\\'];
    let parts: Vec<&str> = value.split('/').collect();
    let bad = !value.starts_with("refs/")
        || parts.len() < 3
        || parts
            .iter()
            .any(|part| part.is_empty() || part.starts_with('.') || part.ends_with(".lock"))
        || value.contains("@{")
        || value.chars().any(|c| (c as u32) < 32 || (c as u32) == 127)
        || value.chars().any(|c| forbidden.contains(&c));
    if bad {
        return Err(format!("invalid full {label} {value:?}"));
    }
    Ok(value.to_owned())
}

fn as_str<'a>(value: &'a Value, label: &str) -> Result<&'a str> {
    value
        .as_str()
        .ok_or_else(|| format!("{label} must be a string"))
}

fn as_int(value: &Value, label: &str, minimum: i64) -> Result<i64> {
    match value.as_i64() {
        Some(number) if !matches!(value, Value::Bool(_)) && number >= minimum => Ok(number),
        _ => Err(format!("{label} must be an integer >= {minimum}")),
    }
}

fn exact_keys(raw: &Map<String, Value>, label: &str) -> Result<()> {
    let missing: Vec<&str> = REQUIRED
        .iter()
        .filter(|key| !raw.contains_key(**key))
        .copied()
        .collect();
    let mut unknown: Vec<&str> = raw
        .keys()
        .map(String::as_str)
        .filter(|key| !REQUIRED.contains(key) && !OPTIONAL.contains(key))
        .collect();
    unknown.sort_unstable();
    if missing.is_empty() && unknown.is_empty() {
        return Ok(());
    }
    let mut details = Vec::new();
    if !missing.is_empty() {
        details.push(format!("missing {}", missing.join(", ")));
    }
    if !unknown.is_empty() {
        details.push(format!("unknown {}", unknown.join(", ")));
    }
    Err(format!(
        "{label} has invalid fields: {}",
        details.join("; ")
    ))
}

pub(crate) fn refuse_symlink(path: &Path, label: &str) -> Result<()> {
    if path.is_symlink() {
        return Err(format!("{label} must not be a symlink: {}", path.display()));
    }
    Ok(())
}

/// The home a `passwd` text names for one uid, if any.
fn passwd_home(text: &str, uid: u32) -> Option<PathBuf> {
    text.lines().find_map(|line| {
        let fields: Vec<&str> = line.split(':').collect();
        (fields.get(2).and_then(|value| value.parse::<u32>().ok()) == Some(uid))
            .then(|| {
                fields
                    .get(5)
                    .filter(|home| !home.is_empty())
                    .map(PathBuf::from)
            })
            .flatten()
    })
}

/// Python `_home_directory` from its two sources: an absolute
/// `HOME` stands; unset, empty or relative, the password database
/// decides. Split out so those cases are testable without mutating
/// the environment.
fn home_from(env: Option<std::ffi::OsString>, database: Option<PathBuf>) -> Option<PathBuf> {
    match env {
        Some(home) if Path::new(&home).is_absolute() => Some(PathBuf::from(home)),
        _ => database,
    }
}

/// Python `_home_directory` (#2698): an unset `HOME` must not turn a
/// guarded root into the empty path, which contains nothing and
/// is contained by nothing. The database read goes through
/// `getent` (NSS, as Python's `pwd` does), then `/etc/passwd`.
pub(crate) fn user_home() -> Option<PathBuf> {
    let env = std::env::var_os("HOME");
    if let Some(home) = home_from(env.clone(), None) {
        return Some(home);
    }
    let uid = rustix::process::getuid().as_raw();
    let database = std::process::Command::new("getent")
        .args(["passwd", &uid.to_string()])
        .output()
        .ok()
        .filter(|output| output.status.success())
        .and_then(|output| passwd_home(&String::from_utf8_lossy(&output.stdout), uid))
        .or_else(|| {
            std::fs::read_to_string("/etc/passwd")
                .ok()
                .and_then(|text| passwd_home(&text, uid))
        });
    home_from(env, database)
}

pub(crate) fn ensure_no_symlink_components(root: &Path, path: &Path, label: &str) -> Result<()> {
    let relative = path
        .strip_prefix(root)
        .map_err(|_| format!("{label} escapes the project root: {}", path.display()))?;
    let mut current = root.to_path_buf();
    for part in relative.components() {
        current.push(part);
        if current.is_symlink() {
            return Err(format!("{label} crosses a symlink: {}", current.display()));
        }
    }
    Ok(())
}

/// Lexical normalization matching `os.path.normpath` for relative paths.
pub(crate) fn normpath(raw: &str) -> String {
    let mut out: Vec<&str> = Vec::new();
    for part in raw.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                if out.last().is_some_and(|last| *last != "..") {
                    out.pop();
                } else {
                    out.push("..");
                }
            }
            other => out.push(other),
        }
    }
    if out.is_empty() {
        ".".to_owned()
    } else {
        out.join("/")
    }
}

pub(crate) fn relative_inside(root: &Path, raw: &str, label: &str) -> Result<(String, PathBuf)> {
    let parts: Vec<&str> = raw.split('/').collect();
    if raw.starts_with('/') || raw.is_empty() || parts.contains(&"..") {
        return Err(format!(
            "{label} must be a relative path inside {}: {raw:?}",
            root.display()
        ));
    }
    let lexical = normpath(raw);
    if lexical == "." {
        return Err(format!("{label} must not be the project root"));
    }
    let absolute = root.join(&lexical);
    ensure_no_symlink_components(root, &absolute, label)?;
    Ok((lexical, absolute))
}

pub(crate) fn validate_layout(value: &str) -> Result<String> {
    if matches!(value, "nested" | "flat") {
        Ok(value.to_owned())
    } else {
        Err(format!(
            "invalid layout {value:?}; expected 'nested' or 'flat'"
        ))
    }
}

fn control_directory_for(worktrees: &Path, layout: &str) -> PathBuf {
    if worktrees.file_name().is_some_and(|name| name == "slots") {
        return worktrees
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_default();
    }
    if layout == "nested" {
        worktrees.to_path_buf()
    } else {
        worktrees
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_default()
    }
}

fn validate_cache_glob(value: &str) -> Result<String> {
    if value.is_empty() || value.trim() != value || value.contains('\0') {
        return Err(
            "cache globs must be non-empty relative paths without surrounding space".to_owned(),
        );
    }
    if value.starts_with('/') || value.split('/').any(|part| part == "..") {
        return Err(format!(
            "cache glob must stay inside each checkout: {value:?}"
        ));
    }
    let normalized = normpath(value);
    if normalized.is_empty() || normalized == "." {
        return Err("cache glob must not name the checkout root".to_owned());
    }
    let parts: Vec<&str> = normalized.split('/').collect();
    if parts
        .iter()
        .any(|part| part.contains("**") && *part != "**")
    {
        return Err(
            "cache glob recursive wildcards ('**') must occupy a complete path component"
                .to_owned(),
        );
    }
    if parts.contains(&".git") {
        return Err("cache globs must never name Git administrative data".to_owned());
    }
    if parts[0].chars().any(|c| matches!(c, '*' | '?' | '[')) {
        return Err(
            "cache glob's first path component must be literal so it cannot match source broadly"
                .to_owned(),
        );
    }
    Ok(normalized)
}

fn string_tuple(
    value: &Value,
    label: &str,
    validator: fn(&str) -> Result<String>,
    unique: bool,
) -> Result<Vec<String>> {
    let items = value
        .as_array()
        .ok_or_else(|| format!("{label} must be a JSON array"))?;
    let mut result: Vec<String> = Vec::new();
    for (index, item) in items.iter().enumerate() {
        let raw = item
            .as_str()
            .ok_or_else(|| format!("{label}[{index}] must be a string"))?;
        let validated = validator(raw)?;
        if unique && result.contains(&validated) {
            return Err(format!("{label} contains duplicate entry {validated:?}"));
        }
        result.push(validated);
    }
    Ok(result)
}

/// Reclaimable build-output paths follow the cache-glob rules.
fn validate_reclaimable_ignored_path(value: &str) -> Result<String> {
    validate_cache_glob(value)
        .map_err(|error| format!("configuration.reclaimable_ignored_paths: {error}"))
}

pub(crate) fn validate_hook(value: &str) -> Result<String> {
    if value.trim().is_empty() || value.contains('\0') {
        return Err("post-provision hooks must be non-empty shell commands".to_owned());
    }
    Ok(value.to_owned())
}

type HookEntries = (Vec<String>, Vec<Option<Vec<String>>>);

/// Parse `post_provision_hooks`: each entry a command, or
/// `{command, slot_types}` (#1122), mirroring the Python oracle.
/// Returns the commands and, in parallel, each one's slot types
/// (`None` for a plain command or a mapping without `slot_types`).
fn post_provision_hook_entries(value: &Value, label: &str) -> Result<HookEntries> {
    let items = value
        .as_array()
        .ok_or_else(|| format!("{label} must be a JSON array"))?;
    let mut commands: Vec<String> = Vec::new();
    let mut selections: Vec<Option<Vec<String>>> = Vec::new();
    for (index, item) in items.iter().enumerate() {
        let item_label = format!("{label}[{index}]");
        if let Some(text) = item.as_str() {
            commands.push(validate_hook(text)?);
            selections.push(None);
            continue;
        }
        let Some(entry) = item.as_object() else {
            return Err(format!("{item_label} must be a JSON object"));
        };
        let mut details: Vec<String> = Vec::new();
        if !entry.contains_key("command") {
            details.push("missing command".to_owned());
        }
        let mut unknown: Vec<&str> = entry
            .keys()
            .map(String::as_str)
            .filter(|key| !matches!(*key, "command" | "slot_types"))
            .collect();
        unknown.sort_unstable();
        if !unknown.is_empty() {
            details.push(format!("unknown {}", unknown.join(", ")));
        }
        if !details.is_empty() {
            return Err(format!(
                "{item_label} has invalid fields: {}",
                details.join("; ")
            ));
        }
        commands.push(validate_hook(as_str(
            entry.get("command").unwrap_or(&Value::Null),
            &format!("{item_label}.command"),
        )?)?);
        let Some(raw_types) = entry.get("slot_types") else {
            selections.push(None);
            continue;
        };
        let Some(types) = raw_types.as_array() else {
            return Err(format!("{item_label}.slot_types must be a JSON array"));
        };
        let mut selected: Vec<String> = Vec::new();
        for (type_index, raw_type) in types.iter().enumerate() {
            let slot_type = as_str(raw_type, &format!("{item_label}.slot_types[{type_index}]"))?;
            if !matches!(slot_type, "agent" | "validate") {
                return Err(format!(
                    "{item_label}.slot_types names unknown slot type {}; expected agent or validate",
                    crate::storage_state::py_repr(slot_type)
                ));
            }
            if selected.iter().any(|chosen| chosen == slot_type) {
                return Err(format!(
                    "{item_label}.slot_types repeats {}",
                    crate::storage_state::py_repr(slot_type)
                ));
            }
            selected.push(slot_type.to_owned());
        }
        if selected.is_empty() {
            return Err(format!(
                "{item_label}.slot_types must name at least one slot type"
            ));
        }
        selections.push(Some(selected));
    }
    Ok((commands, selections))
}

/// The configured hooks that run in a new slot of `slot_type`, in order.
pub(crate) fn post_provision_hooks_for(config: &Value, slot_type: &str) -> Vec<String> {
    hooks_for(
        config,
        "post_provision_hooks",
        "post_provision_hook_slot_types",
        slot_type,
    )
}

/// The configured hooks that run before removing a slot of `slot_type`, in order.
pub(crate) fn pre_remove_hooks_for(config: &Value, slot_type: &str) -> Vec<String> {
    hooks_for(
        config,
        "pre_remove_hooks",
        "pre_remove_hook_slot_types",
        slot_type,
    )
}

fn hooks_for(config: &Value, hooks_key: &str, types_key: &str, slot_type: &str) -> Vec<String> {
    let hooks: Vec<String> = config
        .get(hooks_key)
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    let selections: Vec<Value> = config
        .get(types_key)
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if selections.is_empty() {
        return hooks;
    }
    hooks
        .into_iter()
        .zip(selections)
        .filter_map(|(command, types)| match &types {
            Value::Null => Some(command),
            Value::Array(selected)
                if selected
                    .iter()
                    .any(|value| value.as_str() == Some(slot_type)) =>
            {
                Some(command)
            }
            _ => None,
        })
        .collect()
}

const IDENTITY_MAX_CHARS: usize = 256;

fn identity_control(character: char) -> bool {
    (character as u32) < 0x20 || character as u32 == 0x7f
}

/// Validate the `identity` section (#1096): `{name, email}`, refused
/// exactly where the existing loader refuses it. Null when absent.
fn identity_settings(raw: &Map<String, Value>) -> Result<Value> {
    let label = "configuration.identity";
    let Some(value) = raw.get("identity") else {
        return Ok(Value::Null);
    };
    let Some(section) = value.as_object() else {
        return Err(format!("{label} must be a JSON object"));
    };
    let mut missing: Vec<&str> = ["email", "name"]
        .into_iter()
        .filter(|key| !section.contains_key(*key))
        .collect();
    missing.sort_unstable();
    let mut unknown: Vec<&str> = section
        .keys()
        .map(String::as_str)
        .filter(|key| !matches!(*key, "name" | "email"))
        .collect();
    unknown.sort_unstable();
    if !missing.is_empty() || !unknown.is_empty() {
        let mut details = Vec::new();
        if !missing.is_empty() {
            details.push(format!("missing {}", missing.join(", ")));
        }
        if !unknown.is_empty() {
            details.push(format!("unknown {}", unknown.join(", ")));
        }
        return Err(format!(
            "{label} has invalid fields: {}",
            details.join("; ")
        ));
    }
    let name = as_str(&section["name"], &format!("{label}.name"))?;
    let email = as_str(&section["email"], &format!("{label}.email"))?;
    if name.trim().is_empty()
        || name != name.trim()
        || name.chars().count() > IDENTITY_MAX_CHARS
        || name.contains(['<', '>'])
        || name.chars().any(identity_control)
    {
        return Err(format!(
            "{label}.name must be a non-empty name of at most {IDENTITY_MAX_CHARS} characters, without surrounding spaces, angle brackets, or control characters"
        ));
    }
    let shaped = match email.split_once('@') {
        Some((local, domain)) => {
            !local.is_empty()
                && !domain.is_empty()
                && email.chars().filter(|character| *character == '@').count() == 1
                && !email
                    .chars()
                    .any(|character| character.is_whitespace() || matches!(character, '<' | '>'))
        }
        None => false,
    };
    if !shaped || email.chars().count() > IDENTITY_MAX_CHARS || email.chars().any(identity_control)
    {
        return Err(format!(
            "{label}.email must be one address such as agent@example.com: no spaces, angle brackets, or control characters, at most {IDENTITY_MAX_CHARS} characters"
        ));
    }
    Ok(json!({"email": email, "name": name}))
}

fn validate_rescue_ref_root(value: &Value) -> Result<String> {
    let text = as_str(value, "configuration.ttl_rescue_ref_root")?;
    let root = text.trim_end_matches('/');
    if !root.starts_with("refs/") || root == "refs" {
        return Err(format!(
            "invalid ttl rescue ref root {}: it must name a namespace under refs/, such as refs/rescue or refs/heads/rescue",
            crate::storage_state::py_repr(text)
        ));
    }
    Ok(root.to_owned())
}

/// The lowercased host of a network URL, or None for a local path.
/// Mirrors `_remote_url_host` in the Python edition (shared test table).
fn remote_url_host(url: &str) -> Option<String> {
    let text = url.trim();
    if let Some(pos) = text.find("://") {
        let scheme = &text[..pos];
        let valid_scheme = !scheme.is_empty()
            && scheme.chars().enumerate().all(|(i, c)| {
                if i == 0 {
                    c.is_ascii_alphabetic()
                } else {
                    c.is_ascii_alphanumeric() || matches!(c, '+' | '.' | '-')
                }
            });
        if valid_scheme {
            let authority = text[pos + 3..].split('/').next().unwrap_or_default();
            let host = authority
                .rsplit('@')
                .next()
                .unwrap_or_default()
                .split(':')
                .next()
                .unwrap_or_default()
                .to_ascii_lowercase();
            let host = host.trim_end_matches('.');
            return if host.is_empty() {
                None
            } else {
                Some(host.to_owned())
            };
        }
    }
    if let Some(pos) = text.find(':') {
        let before = &text[..pos];
        if !before.contains('/') {
            if let Some((_, host)) = before.rsplit_once('@') {
                let host = host.to_ascii_lowercase();
                let host = host.trim_end_matches('.');
                return if host.is_empty() {
                    None
                } else {
                    Some(host.to_owned())
                };
            }
            let host = before.to_ascii_lowercase();
            let host = host.trim_end_matches('.');
            return if host.is_empty() {
                None
            } else {
                Some(host.to_owned())
            };
        }
    }
    None
}

/// Whether `url` names a public hosting remote (#2728): host github.com
/// or any subdomain of it, in any transport spelling. Mirrors
/// `_is_public_remote_url` in the Python edition (shared test table).
pub(crate) fn is_public_remote_url(url: &str) -> bool {
    remote_url_host(url).is_some_and(|h| h == "github.com" || h.ends_with(".github.com"))
}

/// One canonical spelling of a repository destination (#2728), mirroring
/// `_normalize_repository_url` in the Python edition: transport spellings
/// of one repository normalize together, ssh.github.com is github.com,
/// and a single-label (SSH-config alias) host keeps its literal text.
pub(crate) fn normalize_repository_url(url: &str) -> String {
    let text = url.trim();
    if text
        .get(..7)
        .is_some_and(|p| p.eq_ignore_ascii_case("file://"))
    {
        return format!("file:{}", &text[7..]);
    }
    let scheme_pos = text.find("://").filter(|pos| {
        let scheme = &text[..*pos];
        !scheme.is_empty()
            && !scheme.contains('/')
            && scheme.chars().enumerate().all(|(i, c)| {
                if i == 0 {
                    c.is_ascii_alphabetic()
                } else {
                    c.is_ascii_alphanumeric() || matches!(c, '+' | '.' | '-')
                }
            })
    });
    if let Some(pos) = scheme_pos {
        let rest = &text[pos + 3..];
        let (authority, path) = match rest.split_once('/') {
            Some((a, p)) => (a, p),
            None => (rest, ""),
        };
        let hostport = authority.rsplit('@').next().unwrap_or_default();
        let (host_raw, port) = match hostport.split_once(':') {
            Some((h, p)) => (h, p),
            None => (hostport, ""),
        };
        let mut host = host_raw.to_ascii_lowercase();
        host = host.trim_end_matches('.').to_owned();
        if !host.contains('.') && host != "localhost" {
            return format!("alias:{text}");
        }
        let mut port = port;
        if host == "ssh.github.com" {
            host = "github.com".to_owned();
            port = "";
        }
        if port == "22" || port == "443" {
            port = "";
        }
        let mut path = path.trim_end_matches('/');
        if let Some(stripped) = path.strip_suffix(".git") {
            path = stripped;
        }
        if port.is_empty() {
            format!("repo://{host}/{path}")
        } else {
            format!("repo://{host}:{port}/{path}")
        }
    } else if let Some((before, path)) = text.split_once(':') {
        if before.contains('/') {
            return format!("local:{text}");
        }
        let host_raw = before.rsplit('@').next().unwrap_or_default();
        if !host_raw.contains('.') && !host_raw.eq_ignore_ascii_case("localhost") {
            return format!("alias:{text}");
        }
        let mut host = host_raw.to_ascii_lowercase();
        host = host.trim_end_matches('.').to_owned();
        if host == "ssh.github.com" {
            host = "github.com".to_owned();
        }
        let mut path = path.trim_end_matches('/');
        if let Some(stripped) = path.strip_suffix(".git") {
            path = stripped;
        }
        format!("repo://{host}/{path}")
    } else {
        format!("local:{text}")
    }
}

/// Public forges a listed destination may name (#2728): warning only.
const PUBLIC_FORGE_HOSTS: [&str; 4] = ["github.com", "gitlab.com", "bitbucket.org", "codeberg.org"];

/// Salvage listings this process has already warned about (#2728).
static WARNED_SALVAGE_LISTINGS: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

fn public_forge_host(url: &str) -> Option<String> {
    let host = remote_url_host(url)?;
    if is_public_remote_url(url) {
        return Some(host);
    }
    for forge in PUBLIC_FORGE_HOSTS {
        if host == forge || host.ends_with(&format!(".{forge}")) {
            return Some(host);
        }
    }
    None
}

fn validate_salvage_remote(value: &str) -> Result<String> {
    if value.is_empty() || value.trim() != value || value.contains('\0') {
        return Err("salvage push remotes must be non-empty remote URLs".to_owned());
    }
    // A listing stays loadable; the publish paths decide (#2728). Warn
    // once per process on the shapes an operator most often misreads.
    let mut warned = WARNED_SALVAGE_LISTINGS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if warned.insert(value.to_owned()) {
        if let Some(forge) = public_forge_host(value) {
            eprintln!(
                "WARNING: salvage push remote {value} names a public forge ({forge}); make sure this repository is private; salvage may push to it only as the exact listed destination (#2728)"
            );
        } else if normalize_repository_url(value).starts_with("alias:") {
            eprintln!(
                "WARNING: salvage push remote {value:?} is not a local path or file URL; salvage may push to it only as the exact listed destination (#2728)"
            );
        }
    }
    Ok(value.to_owned())
}

fn image_settings(raw: &Map<String, Value>) -> Result<Value> {
    let (mut ceiling, mut state_ceiling, mut backend) =
        (512_i64 * 1024_i64.pow(3), 128_i64 * 1024_i64.pow(3), "auto");
    if let Some(section) = raw.get("image") {
        let section = section
            .as_object()
            .ok_or_else(|| "configuration.image must be a JSON object".to_owned())?;
        let unknown: Vec<&str> = section
            .keys()
            .map(String::as_str)
            .filter(|key| !matches!(*key, "ceiling_bytes" | "state_ceiling_bytes" | "backend"))
            .collect();
        if !unknown.is_empty() {
            return Err(format!(
                "configuration.image has invalid fields: unknown {}",
                unknown.join(", ")
            ));
        }
        if let Some(value) = section.get("ceiling_bytes") {
            ceiling = as_int(value, "configuration.image.ceiling_bytes", 1024_i64.pow(3))?;
        }
        if let Some(value) = section.get("state_ceiling_bytes") {
            state_ceiling = as_int(
                value,
                "configuration.image.state_ceiling_bytes",
                1024_i64.pow(3),
            )?;
        }
        if let Some(value) = section.get("backend") {
            backend = as_str(value, "configuration.image.backend")?;
            if !matches!(backend, "auto" | "kernel" | "fuse") {
                return Err(
                    "configuration.image.backend must be one of auto, kernel, fuse".to_owned(),
                );
            }
        }
    }
    Ok(json!({
        "backend": backend,
        "ceiling_bytes": ceiling,
        "state_ceiling_bytes": state_ceiling,
    }))
}

fn worktrees_image_settings(raw: &Map<String, Value>) -> Result<Value> {
    let Some(section) = raw.get("worktrees_image") else {
        return Ok(Value::Null);
    };
    let section = section
        .as_object()
        .ok_or_else(|| "configuration.worktrees_image must be a JSON object".to_owned())?;
    let unknown: Vec<&str> = section
        .keys()
        .map(String::as_str)
        .filter(|key| {
            !matches!(
                *key,
                "path"
                    | "size_bytes"
                    | "fs"
                    | "mount"
                    | "slot_quota_bytes"
                    | "machines"
                    | "mount_at"
                    | "quota_mode"
                    | "eden_backing_repo",
            )
        })
        .collect();
    if !unknown.is_empty() {
        return Err(format!(
            "configuration.worktrees_image has invalid fields: unknown {}",
            unknown.join(", ")
        ));
    }
    let path = section
        .get("path")
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
        .ok_or_else(|| {
            "configuration.worktrees_image.path must be a non-empty string".to_owned()
        })?;
    if path.starts_with('/') || path.split('/').any(|part| part == "..") {
        return Err(
            "configuration.worktrees_image.path must be a project-relative path without '..'"
                .to_owned(),
        );
    }
    let size = section
        .get("size_bytes")
        .ok_or_else(|| "configuration.worktrees_image.size_bytes is required".to_owned())?;
    let size = as_int(
        size,
        "configuration.worktrees_image.size_bytes",
        1024_i64.pow(3),
    )?;
    let filesystem = match section.get("fs") {
        None => "btrfs",
        Some(value) => value.as_str().ok_or_else(|| {
            format!(
                "configuration.worktrees_image.fs must be one of btrfs, not {}",
                crate::worktrees_image::py_repr(value)
            )
        })?,
    };
    if filesystem != "btrfs" {
        return Err(format!(
            "configuration.worktrees_image.fs must be one of btrfs, not {}",
            crate::storage_state::py_repr(filesystem)
        ));
    }
    let mount = match section.get("mount") {
        None => "kernel",
        Some(value) => value.as_str().ok_or_else(|| {
            format!(
                "configuration.worktrees_image.mount must be one of kernel, auto, not {}",
                crate::worktrees_image::py_repr(value)
            )
        })?,
    };
    if mount == "fuse" {
        return Err(
            "configuration.worktrees_image.mount 'fuse' is unavailable: btrfs has no \
             unprivileged FUSE driver (no fuse2fs equivalent); use 'kernel' with \
             passwordless sudo, or do not enable worktrees_image on this host"
                .to_owned(),
        );
    }
    if !matches!(mount, "kernel" | "auto") {
        return Err(format!(
            "configuration.worktrees_image.mount must be one of kernel, auto, not {}",
            crate::storage_state::py_repr(mount)
        ));
    }
    let quota = match section.get("slot_quota_bytes") {
        None => Value::Null,
        Some(value) => json!(as_int(
            value,
            "configuration.worktrees_image.slot_quota_bytes",
            1
        )?),
    };
    let mount_at = section
        .get("mount_at")
        .and_then(Value::as_str)
        .unwrap_or("binds");
    if !matches!(mount_at, "binds" | "worktrees_dir") {
        return Err(format!(
            "configuration.worktrees_image.mount_at must be one of binds, worktrees_dir, not {mount_at:?}"
        ));
    }
    let quota_mode = section
        .get("quota_mode")
        .and_then(Value::as_str)
        .unwrap_or("simple");
    if !matches!(quota_mode, "simple" | "full") {
        return Err(format!(
            "configuration.worktrees_image.quota_mode must be one of simple, full, not {quota_mode:?}"
        ));
    }
    // Validated on every host, named or not, with the Python
    // edition's exact refusal.
    let machines = match section.get("machines") {
        None | Some(Value::Null) => Value::Null,
        Some(value) => {
            let invalid = || {
                "configuration.worktrees_image.machines must be a non-empty list of unique non-empty machine names"
                    .to_owned()
            };
            let Some(names) = value.as_array() else {
                return Err(invalid());
            };
            let mut parsed: Vec<String> = Vec::new();
            for name in names {
                let Some(name) = name.as_str() else {
                    return Err(invalid());
                };
                if name.trim().is_empty() || parsed.iter().any(|seen| seen == name) {
                    return Err(invalid());
                }
                parsed.push(name.to_string());
            }
            if parsed.is_empty() {
                return Err(invalid());
            }
            json!(parsed)
        }
    };
    let eden_backing_repo = match section.get("eden_backing_repo") {
        None | Some(Value::Null) => Value::Null,
        Some(value) => {
            let pairs = crate::worktrees_image::parse_eden_backing(value)?;
            json!(pairs
                .iter()
                .map(|(name, suffix)| json!([name, suffix]))
                .collect::<Vec<_>>())
        }
    };
    Ok(json!({
        "eden_backing_repo": eden_backing_repo,
        "fs": filesystem,
        "machines": machines,
        "mount": mount,
        "mount_at": mount_at,
        "path": path,
        "quota_mode": quota_mode,
        "size_bytes": size,
        "slot_quota_bytes": quota,
    }))
}

/// Resolve `path` as Python `Path.resolve` does for a
/// not-yet-created image file: component by component, following
/// dangling symlinks too (canonicalizing the existing prefix kept a
/// dangling link's own spelling, so a link into the slots directory
/// was accepted here and refused in Python, #2814 review). A `..`
/// after a link leaves the link's target. Cycle state is CPython
/// `realpath`'s, not a path-lifetime set: `seen` maps a link to
/// `None` only while its own chase is unresolved and to its fully
/// resolved target afterwards, so a later revisit of a completed
/// link reuses that target while revisiting an unresolved one is a
/// loop, which non-strict resolution leaves spelled as the link and
/// resolves the remaining components past.
pub(crate) fn resolve_existing_prefix(path: &Path) -> PathBuf {
    use std::collections::{BTreeMap, VecDeque};
    use std::ffi::OsString;
    use std::path::Component;
    enum Pending {
        Part(OsString),
        /// Queued behind a link target's parts: reaching it means
        /// the link is fully resolved to the current path.
        ResolvedLink(PathBuf),
    }
    let parts = |path: &Path| -> Vec<OsString> {
        path.components()
            .filter_map(|part| match part {
                Component::RootDir => Some(OsString::from("/")),
                Component::ParentDir => Some(OsString::from("..")),
                Component::Normal(name) => Some(name.to_os_string()),
                Component::CurDir | Component::Prefix(_) => None,
            })
            .collect()
    };
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("/"))
            .join(path)
    };
    let mut pending: VecDeque<Pending> = parts(&absolute).into_iter().map(Pending::Part).collect();
    let mut seen: BTreeMap<PathBuf, Option<PathBuf>> = BTreeMap::new();
    let mut resolved = PathBuf::new();
    while let Some(item) = pending.pop_front() {
        let part = match item {
            Pending::ResolvedLink(link) => {
                seen.insert(link, Some(resolved.clone()));
                continue;
            }
            Pending::Part(part) => part,
        };
        if part.as_os_str() == "/" {
            resolved = PathBuf::from("/");
            continue;
        }
        if part.as_os_str() == ".." {
            resolved.pop();
            continue;
        }
        let candidate = resolved.join(&part);
        if !std::fs::symlink_metadata(&candidate)
            .is_ok_and(|metadata| metadata.file_type().is_symlink())
        {
            resolved = candidate;
            continue;
        }
        if let Some(target) = seen.get(&candidate) {
            // A completed link reuses its resolved target; an
            // unresolved one is a loop, left as spelled.
            resolved = target.clone().unwrap_or(candidate);
            continue;
        }
        let Ok(target) = std::fs::read_link(&candidate) else {
            resolved = candidate;
            continue;
        };
        seen.insert(candidate.clone(), None);
        pending.push_front(Pending::ResolvedLink(candidate));
        // A relative target reads from the link's parent, which
        // `resolved` still is; an absolute one's leading `/`
        // resets it.
        for part in parts(&target).into_iter().rev() {
            pending.push_front(Pending::Part(part));
        }
    }
    resolved
}

fn reservation_image_settings(
    raw: &Map<String, Value>,
    root: &Path,
    worktrees: &Path,
) -> Result<Value> {
    // Mirrors Python `reservation_settings_from_obj` plus the
    // slots-directory check in `_parse_reservation_image`, in that
    // order and those words (#2814 S1): required lane/reserve bytes,
    // no fs/mount/quota-mode choice, never ignorable. Rust writers
    // refuse a configured or recorded reservation project at load
    // (`reservation_writer_refusal`); Python is the only writer.
    let Some(section) = raw.get("reservation_image") else {
        return Ok(Value::Null);
    };
    if section.is_null() {
        // Python reads null as absent (raw.get returns None).
        return Ok(Value::Null);
    }
    let section = section
        .as_object()
        .ok_or_else(|| "configuration.reservation_image must be a JSON object".to_owned())?;
    let mut unknown: Vec<&str> = section
        .keys()
        .map(String::as_str)
        .filter(|key| {
            !matches!(
                *key,
                "path"
                    | "size_bytes"
                    | "default_lane_bytes"
                    | "metadata_reserve_bytes"
                    | "machines"
            )
        })
        .collect();
    unknown.sort_unstable();
    if !unknown.is_empty() {
        return Err(format!(
            "configuration.reservation_image has unknown keys: {}",
            unknown.join(", ")
        ));
    }
    let path = section
        .get("path")
        .and_then(Value::as_str)
        .filter(|text| !text.trim().is_empty())
        .ok_or_else(|| {
            "configuration.reservation_image.path must be a non-empty string".to_owned()
        })?;
    if path.starts_with('/') || path.split('/').any(|part| part == "..") {
        return Err(
            "configuration.reservation_image.path must be a project-relative path without '..'"
                .to_owned(),
        );
    }
    // Python normalises through Path.as_posix (drops "." components).
    let path: String = path
        .split('/')
        .filter(|part| !part.is_empty() && *part != ".")
        .collect::<Vec<_>>()
        .join("/");
    if path.is_empty() {
        return Err(
            "configuration.reservation_image.path must be a project-relative path without '..'"
                .to_owned(),
        );
    }
    let positive = |key: &str| -> Result<i64> {
        section
            .get(key)
            .and_then(Value::as_i64)
            .filter(|number| *number >= 1)
            .ok_or_else(|| {
                format!("configuration.reservation_image.{key} must be a positive integer")
            })
    };
    let size = section
        .get("size_bytes")
        .and_then(Value::as_i64)
        .filter(|number| *number >= 1024_i64.pow(3))
        .ok_or_else(|| {
            format!(
                "configuration.reservation_image.size_bytes must be an integer of at least {}",
                1024_i64.pow(3)
            )
        })?;
    let lane = positive("default_lane_bytes")?;
    let reserve = positive("metadata_reserve_bytes")?;
    if lane.checked_add(reserve).is_none_or(|sum| sum > size) {
        return Err(format!(
            "configuration.reservation_image.default_lane_bytes plus metadata_reserve_bytes ({}) exceeds size_bytes ({size})",
            i128::from(lane) + i128::from(reserve)
        ));
    }
    let machines = match section.get("machines") {
        None | Some(Value::Null) => Value::Null,
        Some(value) => {
            let invalid = || {
                "configuration.reservation_image.machines must be a non-empty list of unique non-empty machine names"
                    .to_owned()
            };
            let Some(names) = value.as_array() else {
                return Err(invalid());
            };
            let mut parsed: Vec<String> = Vec::new();
            for name in names {
                let Some(name) = name.as_str() else {
                    return Err(invalid());
                };
                if name.trim().is_empty() || parsed.iter().any(|seen| seen == name) {
                    return Err(invalid());
                }
                parsed.push(name.to_string());
            }
            if parsed.is_empty() {
                return Err(invalid());
            }
            json!(parsed)
        }
    };
    if resolve_existing_prefix(&root.join(&path)).starts_with(resolve_existing_prefix(worktrees)) {
        return Err(
            "configuration.reservation_image.path must live outside the slots directory it mounts"
                .to_owned(),
        );
    }
    Ok(json!({
        "default_lane_bytes": lane,
        "machines": machines,
        "metadata_reserve_bytes": reserve,
        "path": path,
        "size_bytes": size,
    }))
}

thread_local! {
    /// The mutating verb this thread is dispatching, armed by
    /// `cli::dispatch` (and the relay host before its own config
    /// load). `load_config_with_sha` is the one config choke point
    /// every project verb reaches, so the reservation writer gate
    /// lives there instead of in each writer.
    static RESERVATION_WRITER_VERB: std::cell::Cell<Option<&'static str>> =
        const { std::cell::Cell::new(None) };
}

pub(crate) fn arm_reservation_writer_gate(verb: Option<&'static str>) {
    RESERVATION_WRITER_VERB.with(|cell| cell.set(verb));
}

/// Why the reservation bind records under `control` refuse a Rust
/// writer, or None when no slot is recorded. A malformed record
/// file counts: unreadable reservation state is never read as none.
fn reservation_records_detail(control: &Path) -> Option<String> {
    let path = control.join("reservations").join("bind-records.json");
    // Absence is only a missing path: a symlink (broken or not), a
    // directory, or any non-regular record counts, exactly as the
    // Python loader refuses it.
    match std::fs::symlink_metadata(&path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
        Err(error) => return Some(format!("{} cannot be read ({error})", path.display())),
        Ok(metadata) if !metadata.is_file() => {
            return Some(format!(
                "malformed reservation bind record: {} is not a regular file",
                path.display()
            ));
        }
        Ok(_) => {}
    }
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
        Err(error) => return Some(format!("{} cannot be read ({error})", path.display())),
    };
    let parsed: std::result::Result<Value, _> = serde_json::from_str(&text);
    // Exactly {"binds": ...}, as the Python loader demands: an
    // extra top-level key is malformed even beside empty binds.
    let binds = parsed
        .as_ref()
        .ok()
        .and_then(Value::as_object)
        .filter(|object| object.len() == 1)
        .and_then(|object| object.get("binds"))
        .and_then(Value::as_object);
    match binds {
        Some(binds) if binds.is_empty() => None,
        Some(binds)
            if binds.values().all(|item| {
                item.is_string() || item.get("subvolume").is_some_and(Value::is_string)
            }) =>
        {
            let mut slots: Vec<&str> = binds.keys().map(String::as_str).collect();
            slots.sort_unstable();
            Some(format!(
                "{} records reservation slot(s) {}",
                path.display(),
                slots.join(", ")
            ))
        }
        _ => Some(format!(
            "malformed reservation bind record: {}",
            path.display()
        )),
    }
}

/// Why reservation sidecars under `control` refuse a Rust writer
/// (#2814 S2). Python is the only sidecar writer and reader of
/// record, so any sidecar -- or a sidecars path that is not a
/// readable directory -- counts, with or without the key; only a
/// missing or empty directory (a writer's torn `.tmp-` temp aside)
/// is absence.
fn reservation_sidecars_detail(control: &Path) -> Option<String> {
    let path = control.join("reservations").join("sidecars");
    match std::fs::symlink_metadata(&path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
        Err(error) => return Some(format!("{} cannot be read ({error})", path.display())),
        Ok(metadata) if !metadata.is_dir() => {
            return Some(format!(
                "reservation-sidecar-malformed: {} is not a directory",
                path.display()
            ));
        }
        Ok(_) => {}
    }
    let entries = match std::fs::read_dir(&path) {
        Ok(entries) => entries,
        Err(error) => return Some(format!("{} cannot be read ({error})", path.display())),
    };
    let mut names: Vec<String> = Vec::new();
    for entry in entries {
        match entry {
            Ok(entry) => {
                let name = entry.file_name().to_string_lossy().into_owned();
                if !name.starts_with(".tmp-") {
                    names.push(name);
                }
            }
            Err(error) => {
                return Some(format!("{} cannot be read ({error})", path.display()));
            }
        }
    }
    if names.is_empty() {
        None
    } else {
        names.sort_unstable();
        Some(format!(
            "{} holds reservation sidecar(s) {}",
            path.display(),
            names.join(", ")
        ))
    }
}

/// Where Python's `pool_file_path` looks for the host disk-pool
/// file (#3485): `$DISK_POOLS_CONFIG` where it's set and nonempty,
/// with a leading `~/` expanded as Python expands it, and otherwise
/// the fixed path under the user's home. Split from the environment
/// so the cases are testable without mutating it.
fn disk_pool_path(
    configured: Option<std::ffi::OsString>,
    home: Option<PathBuf>,
) -> Option<PathBuf> {
    if let Some(value) = configured.filter(|value| !value.is_empty()) {
        if let Some(rest) = value.to_str().and_then(|text| text.strip_prefix("~/")) {
            return home.map(|home| home.join(rest));
        }
        return Some(PathBuf::from(value));
    }
    home.map(|home| {
        home.join(".local")
            .join("etc")
            .join("host-limits")
            .join("disk-pools.toml")
    })
}

/// Why a standing disk-pool file refuses a Rust writer (#3485), or
/// None where the path is provably absent. Rust doesn't parse the
/// file, and pool rows live wherever each pool's `control_dir` says
/// rather than under the project's control, so this can't tell
/// whether a pool covers the project at hand. That's why the gate
/// is deliberately blunt: any standing file, malformed or not,
/// refuses every project on the host, and a home that can't be
/// resolved isn't read as absence either. Python alone admits
/// against the ledger, so a writer that can't see the sum must not
/// create, remove, or recycle around it. Readers keep working, and
/// they still say nothing about pools.
fn disk_pool_file_detail_at(path: Option<&Path>) -> Option<String> {
    let Some(path) = path else {
        return Some(
            "the home directory cannot be resolved, so the disk-pool file's absence \
             cannot be proven"
                .to_owned(),
        );
    };
    match std::fs::symlink_metadata(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => Some(format!("{} cannot be read ({error})", path.display())),
        Ok(_) => Some(format!(
            "the disk-pool file {} stands on this host, which this edition does not parse",
            path.display()
        )),
    }
}

fn disk_pool_file_detail() -> Option<String> {
    let path = disk_pool_path(std::env::var_os("DISK_POOLS_CONFIG"), user_home());
    disk_pool_file_detail_at(path.as_deref())
}

/// The S1 Rust writer gate (#2814), widened for disk pools (#3485):
/// a mutating, run, shell, image, or removal verb refuses where a
/// disk-pool file stands on this host at all, and it likewise
/// refuses a project whose reservation image applies here or which
/// carries reservation bind records with or without the key. The
/// pool refusal is host-wide and doesn't parse the file, for the
/// reason `disk_pool_file_detail_at` gives. Readers keep working.
/// The refusal is project-wide, not slot-scoped, until Rust writes
/// reservations: a writer that cannot see the second image or the
/// pool ledger must not heal binds, reap strays, or remove rows
/// around either.
fn reservation_writer_refusal(configured: bool, control: &Path) -> Option<String> {
    let verb = RESERVATION_WRITER_VERB.with(|cell| cell.get())?;
    if let Some(detail) = disk_pool_file_detail() {
        return Some(format!(
            "disk-pool-rust-refused: {verb} stays with the Python edition while {detail}; \
             state: nothing was written. remedy: run the Python wrkslots on this host"
        ));
    }
    let detail = if configured {
        "reservation_image is configured on this host".to_owned()
    } else {
        reservation_records_detail(control).or_else(|| reservation_sidecars_detail(control))?
    };
    Some(format!(
        "reservation-image-rust-refused: {verb} stays with the Python edition while {detail}; \
         state: nothing was written. remedy: run the Python wrkslots for this project"
    ))
}

const SANDBOX_KEYS: [&str; 14] = [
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
const LIMIT_KEYS: [&str; 8] = [
    "memory_max",
    "memory_high",
    "cpu_quota",
    "tasks_max",
    "io_weight",
    "all_slots_memory_max",
    "all_slots_cpu_quota",
    "slot_cpu_quotas",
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

fn relative_path(value: &str, label: &str) -> Result<String> {
    if value.is_empty()
        || value.starts_with('/')
        || value.split('/').any(|part| part == "..")
        || normpath(value) == "."
    {
        return Err(format!(
            "{label} entries must be relative paths without '..': {value:?}"
        ));
    }
    Ok(normpath(value))
}

fn str_list(value: &Value, label: &str) -> Result<Vec<String>> {
    let items = value
        .as_array()
        .ok_or_else(|| format!("{label} must be a list of strings"))?;
    items
        .iter()
        .map(|item| {
            item.as_str()
                .map(str::to_owned)
                .ok_or_else(|| format!("{label} must be a list of strings"))
        })
        .collect()
}

fn relative_list(raw: &Map<String, Value>, key: &str, default: &[&str]) -> Result<Vec<String>> {
    let label = format!("configuration.sandbox.{key}");
    let values = match raw.get(key) {
        None => default.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>(),
        Some(value) => str_list(value, &label)?,
    };
    let mut result: Vec<String> = Vec::new();
    for item in values {
        let validated = relative_path(&item, &label)?;
        if !result.contains(&validated) {
            result.push(validated);
        }
    }
    Ok(result)
}

fn limit_shape(value: &str) -> bool {
    // ^(infinity|\d+(\.\d+)?[KMGT]?|\d+(\.\d+)?%)$
    if value == "infinity" {
        return true;
    }
    let (number, suffix) = if let Some(stripped) = value.strip_suffix('%') {
        (stripped, "%")
    } else if let Some(last) = value.chars().last() {
        if matches!(last, 'K' | 'M' | 'G' | 'T') {
            (&value[..value.len() - 1], "unit")
        } else {
            (value, "")
        }
    } else {
        return false;
    };
    let _ = suffix;
    let mut parts = number.splitn(2, '.');
    let whole = parts.next().unwrap_or_default();
    if whole.is_empty() || !whole.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    match parts.next() {
        None => true,
        Some(fraction) => !fraction.is_empty() && fraction.bytes().all(|b| b.is_ascii_digit()),
    }
}

fn optional_limit(value: &Value, label: &str) -> Result<Value> {
    if value.is_null() {
        return Ok(Value::Null);
    }
    let text = value
        .as_str()
        .filter(|text| limit_shape(text))
        .ok_or_else(|| format!("{label} must look like 32G, 800%, or infinity, not {value}"))?;
    Ok(Value::String(text.to_owned()))
}

fn optional_positive_int(value: &Value, label: &str) -> Result<Value> {
    if value.is_null() {
        return Ok(Value::Null);
    }
    match value.as_i64() {
        Some(number) if number >= 1 => Ok(json!(number)),
        _ => Err(format!("{label} must be a positive integer or null")),
    }
}

fn slot_cpu_quotas(value: &Value) -> Result<Value> {
    const LABEL: &str = "configuration.sandbox.limits.slot_cpu_quotas";
    if value.is_null() {
        return Ok(json!([]));
    }
    let Some(items) = value.as_array() else {
        return Err(format!(
            "{LABEL} must be a list of {{slot_prefix, cpu_quota}} objects"
        ));
    };
    let mut out = Vec::new();
    for item in items {
        let Some(entry) = item.as_object() else {
            return Err(format!(
                "{LABEL} entries must be {{slot_prefix, cpu_quota}} objects"
            ));
        };
        let mut keys: Vec<&str> = entry.keys().map(String::as_str).collect();
        keys.sort();
        if keys != ["cpu_quota", "slot_prefix"] {
            return Err(format!(
                "{LABEL} entries must be {{slot_prefix, cpu_quota}} objects"
            ));
        }
        let prefix = entry.get("slot_prefix").unwrap_or(&Value::Null);
        let Some(prefix) = prefix.as_str().filter(|text| !text.is_empty()) else {
            return Err(format!("{LABEL} slot_prefix must be a non-empty string"));
        };
        let quota = entry.get("cpu_quota").unwrap_or(&Value::Null);
        if quota.is_null() {
            return Err(format!("{LABEL} cpu_quota must not be null"));
        }
        let quota = optional_limit(
            quota,
            "configuration.sandbox.limits.slot_cpu_quotas.cpu_quota",
        )?;
        out.push(json!({"slot_prefix": prefix, "cpu_quota": quota}));
    }
    Ok(Value::Array(out))
}

fn host_memory_bytes() -> u128 {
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
    // Mirror Python `_tmp_size_within_cap` (#1792).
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

fn sandbox_settings(raw: &Map<String, Value>) -> Result<Value> {
    let section = match raw.get("sandbox") {
        None => Map::new(),
        Some(value) => value
            .as_object()
            .ok_or_else(|| "configuration.sandbox must be a JSON object".to_owned())?
            .clone(),
    };
    let mut unknown: Vec<String> = section
        .keys()
        .filter(|key| !SANDBOX_KEYS.contains(&key.as_str()))
        .map(|key| {
            RENAMED_KEYS
                .iter()
                .find(|(old, _)| *old == key.as_str())
                .map_or_else(|| key.clone(), |(old, new)| format!("{old} (now {new})"))
        })
        .collect();
    unknown.sort();
    if !unknown.is_empty() {
        return Err(format!(
            "configuration.sandbox has unknown keys: {}",
            unknown.join(", ")
        ));
    }
    let text = |key: &str, default: &str| -> String {
        section
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or(default)
            .to_owned()
    };
    let isolation = text("isolation", "userns");
    if !matches!(isolation.as_str(), "userns" | "cgroup" | "root") {
        let hint = if isolation == "namespace" {
            " (namespace was renamed userns)"
        } else {
            ""
        };
        return Err(format!(
            "configuration.sandbox.isolation must be one of userns, cgroup, root{hint}"
        ));
    }
    let home = text("home", "ro");
    if !matches!(home.as_str(), "ro" | "hidden") {
        let hint = if matches!(home.as_str(), "select" | "none") {
            " (use hidden with home_expose)"
        } else {
            ""
        };
        return Err(format!(
            "configuration.sandbox.home must be one of ro, hidden{hint}"
        ));
    }
    let protect = match section.get("protect_system") {
        None => true,
        Some(Value::Bool(flag)) => *flag,
        Some(_) => {
            return Err("configuration.sandbox.protect_system must be true or false".to_owned())
        }
    };
    let tmp_size = text("tmp_size", "16G");
    let tmp_ok = tmp_size_within_cap(&tmp_size, host_memory_bytes());
    if !tmp_ok {
        return Err(format!(
            "configuration.sandbox.tmp_size must look like 16G or 50%, not {tmp_size:?}"
        ));
    }
    let scope = text("coordinator_writable", "worktrees");
    if !matches!(scope.as_str(), "worktrees" | "project") {
        return Err(
            "configuration.sandbox.coordinator_writable must be one of worktrees, project"
                .to_owned(),
        );
    }
    let env = match section.get("env") {
        None => json!({}),
        Some(value) => {
            let object = value.as_object().ok_or_else(|| {
                "configuration.sandbox.env must be an object of NAME: value strings".to_owned()
            })?;
            for (key, item) in object {
                let name_ok = !key.is_empty()
                    && key
                        .bytes()
                        .next()
                        .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
                    && key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
                if !name_ok {
                    return Err(format!(
                        "configuration.sandbox.env has an invalid variable name: {key:?}"
                    ));
                }
                let item = item.as_str().ok_or_else(|| {
                    format!("configuration.sandbox.env.{key} must be a one-line string")
                })?;
                if item.contains('\n') || item.contains('\0') {
                    return Err(format!(
                        "configuration.sandbox.env.{key} must be a one-line string"
                    ));
                }
            }
            value.clone()
        }
    };
    let limits = match section.get("limits") {
        None => json!({
            "all_slots_cpu_quota": null, "all_slots_memory_max": null,
            "cpu_quota": null, "io_weight": null, "memory_high": null,
            "memory_max": null, "tasks_max": 8192, "slot_cpu_quotas": []
        }),
        Some(value) => {
            let object = value
                .as_object()
                .ok_or_else(|| "configuration.sandbox.limits must be an object".to_owned())?;
            let unknown: Vec<&str> = object
                .keys()
                .map(String::as_str)
                .filter(|key| !LIMIT_KEYS.contains(key))
                .collect();
            if !unknown.is_empty() {
                return Err(format!(
                    "configuration.sandbox.limits has unknown keys: {}",
                    unknown.join(", ")
                ));
            }
            let get = |key: &str| object.get(key).cloned().unwrap_or(Value::Null);
            json!({
                "all_slots_cpu_quota": optional_limit(&get("all_slots_cpu_quota"), "configuration.sandbox.limits.all_slots_cpu_quota")?,
                "all_slots_memory_max": optional_limit(&get("all_slots_memory_max"), "configuration.sandbox.limits.all_slots_memory_max")?,
                "cpu_quota": optional_limit(&get("cpu_quota"), "configuration.sandbox.limits.cpu_quota")?,
                "io_weight": optional_positive_int(&get("io_weight"), "configuration.sandbox.limits.io_weight")?,
                "memory_high": optional_limit(&get("memory_high"), "configuration.sandbox.limits.memory_high")?,
                "memory_max": optional_limit(&get("memory_max"), "configuration.sandbox.limits.memory_max")?,
                "slot_cpu_quotas": slot_cpu_quotas(&get("slot_cpu_quotas"))?,
                "tasks_max": match object.get("tasks_max") {
                    None => json!(8192),
                    Some(value) => optional_positive_int(value, "configuration.sandbox.limits.tasks_max")?,
                },
            })
        }
    };
    let private_files = relative_list(&section, "home_private_files", &[".claude.json"])?;
    for value in &private_files {
        if value.contains('/') {
            return Err(format!(
                "configuration.sandbox.home_private_files entries must be top-level $HOME names: {value:?}"
            ));
        }
    }
    let read_write = match section.get("read_write") {
        None => Vec::new(),
        Some(value) => {
            let label = "configuration.sandbox.read_write";
            let mut result: Vec<String> = Vec::new();
            for item in str_list(value, label)? {
                if !(item.starts_with('/') || item == "~" || item.starts_with("~/")) {
                    return Err(format!(
                        "{label} entries must be absolute or ~/-relative paths: {item:?}"
                    ));
                }
                if !result.contains(&item) {
                    result.push(item);
                }
            }
            result
        }
    };
    Ok(json!({
        "coordinator_writable": scope,
        "env": env,
        "home": home,
        "home_expose": relative_list(&section, "home_expose", &["bin", ".local/bin"])?,
        "home_hidden": relative_list(&section, "home_hidden", &[".ssh", ".gnupg", ".aws", ".azure", ".kube", ".docker/config.json", ".netrc", ".git-credentials", ".pgpass", ".arcrc", ".config/gh/hosts.yml", ".config/gcloud"])?,
        "home_private": relative_list(&section, "home_private", &[".cache", ".buck"])?,
        "home_private_files": private_files,
        "home_shared": relative_list(&section, "home_shared", &[".claude", ".codex", ".muse", ".gemini/antigravity-cli", ".config/muse", ".config/opencode", ".local/share/opencode", ".local/state/herdr", ".local/share/muse", ".cargo/registry", ".cargo/git"])?,
        "isolation": isolation,
        "limits": limits,
        "outputs": relative_list(&section, "outputs", &["ai_docs", "experiments"])?,
        "protect_system": protect,
        "read_write": read_write,
        "tmp_size": tmp_size,
    }))
}

fn cache_glob_groups(value: &Value, label: &str) -> Result<Vec<(String, Vec<String>)>> {
    let raw = value
        .as_object()
        .ok_or_else(|| format!("{label} must be a JSON object"))?;
    let mut names: Vec<&String> = raw.keys().collect();
    names.sort();
    let mut result = Vec::new();
    for name in names {
        validate_name(name, &format!("{label} repository name"))?;
        let globs = string_tuple(
            &raw[name],
            &format!("{label}.{name}"),
            validate_cache_glob,
            true,
        )?;
        if globs.is_empty() {
            return Err(format!(
                "{label}.{name} must contain at least one cache glob"
            ));
        }
        result.push((name.clone(), globs));
    }
    Ok(result)
}

fn authoritative_candidate(root: &Path, config_path: &Path) -> bool {
    if config_path.is_symlink() {
        return true;
    }
    let Ok(text) = std::fs::read_to_string(config_path) else {
        return true;
    };
    let Ok((document, _format)) = yamlconfig::load_document(&text) else {
        return true;
    };
    let Some(raw) = document.as_object() else {
        return true;
    };
    let Some(worktrees_value) = raw.get("worktrees_dir").and_then(Value::as_str) else {
        return true;
    };
    let layout = raw
        .get("layout")
        .and_then(Value::as_str)
        .unwrap_or("nested");
    if !matches!(layout, "nested" | "flat") {
        return true;
    }
    if worktrees_value.starts_with('/')
        || worktrees_value.is_empty()
        || worktrees_value.split('/').any(|part| part == "..")
    {
        return true;
    }
    let worktrees = root.join(normpath(worktrees_value));
    let control = if layout == "nested" {
        worktrees.clone()
    } else {
        worktrees
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_default()
    };
    if control.join("wrkslots").is_symlink() {
        return true;
    }
    let Ok(entries) = std::fs::read_dir(&control) else {
        return false;
    };
    entries.flatten().any(|entry| {
        let name = entry.file_name().to_string_lossy().into_owned();
        (name.starts_with("ACTIVE.") && (name.ends_with(".json") || name.ends_with(".journal")))
            || (name.starts_with("ARCHIVED.") && name.ends_with(".json"))
            || (name.starts_with("CREATE.") && name.ends_with(".journal"))
            || (name.starts_with("FINISH.") && name.ends_with(".journal"))
            || (name.starts_with("VALIDATE-BATCH-SEAL.") && name.ends_with(".journal"))
            || name.starts_with("EVENTS.")
    })
}

fn discover_root(explicit: Option<&Path>) -> Result<PathBuf> {
    if let Some(explicit) = explicit {
        let candidate = if explicit.is_absolute() {
            explicit.to_path_buf()
        } else {
            std::env::current_dir()
                .map_err(|error| format!("cannot resolve the working directory: {error}"))?
                .join(explicit)
        };
        if candidate.is_symlink() || !candidate.is_dir() {
            return Err(format!(
                "project root must be an existing real directory: {}",
                candidate.display()
            ));
        }
        return candidate
            .canonicalize()
            .map_err(|error| format!("cannot resolve project root: {error}"));
    }
    let current = std::env::current_dir()
        .and_then(|path| path.canonicalize())
        .map_err(|error| format!("cannot resolve the working directory: {error}"))?;
    let mut fallback: Option<PathBuf> = None;
    let mut candidate: Option<PathBuf> = Some(current.clone());
    while let Some(root) = candidate {
        let config_path = root.join(".wrkslots.yml");
        if config_path.exists() || config_path.is_symlink() {
            fallback = Some(root.clone());
            if authoritative_candidate(&root, &config_path) {
                return Ok(root);
            }
        }
        candidate = root.parent().map(Path::to_path_buf);
    }
    if let Some(root) = fallback {
        return Ok(root);
    }
    Err("no .wrkslots.yml found; run 'wrkslots init' from the project root".to_owned())
}

fn runnable_command(root: &Path, raw: &Value, label: &str, field: &str) -> Result<PathBuf> {
    let text = as_str(raw, &format!("configuration.{field}"))?;
    let (_relative, absolute) = relative_inside(root, text, label)?;
    let runnable = absolute.is_file()
        && !absolute.is_symlink()
        && (absolute.extension().is_some_and(|ext| ext == "py") || is_executable(&absolute));
    if !runnable {
        return Err(format!(
            "configured {label} is missing, not runnable, or unsafe: {}",
            absolute.display()
        ));
    }
    Ok(absolute)
}

fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).is_ok_and(|meta| meta.permissions().mode() & 0o111 != 0)
}

/// Validate the project at `root` (or discovered from the cwd) and return
/// the normalized configuration document.
/// One top-level section of the effective configuration document
/// (the tracked file with any host override merged, #3081),
/// unvalidated and unnormalized, for dispatch glue that feeds a
/// handler its raw input (for example the `sandbox` section).
pub(crate) fn raw_section(root: Option<&Path>, key: &str) -> Result<Option<Value>> {
    let root = discover_root(root)?;
    let path = root.join(".wrkslots.yml");
    let text = std::fs::read_to_string(&path)
        .map_err(|error| format!("cannot read configuration {}: {error}", path.display()))?;
    let (document, _format) = yamlconfig::load_document(&text)
        .map_err(|error| format!("configuration is malformed: {}: {error}", path.display()))?;
    let raw = document
        .as_object()
        .ok_or_else(|| format!("configuration must be a mapping: {}", path.display()))?;
    let (raw, _local, _data) = apply_local_override(&root, &path, raw.clone())?;
    Ok(raw.get(key).cloned())
}

pub(crate) fn parse_harness_declaration(
    raw: &Map<String, Value>,
    layout: &str,
) -> Result<(Value, Vec<String>)> {
    let has_harness = raw.contains_key("harness_repo");
    let has_products = raw.contains_key("product_repos");
    if !has_harness && !has_products {
        return Ok((Value::Null, Vec::new()));
    }
    if has_harness != has_products {
        let (present, missing) = if has_harness {
            ("harness_repo", "product_repos")
        } else {
            ("product_repos", "harness_repo")
        };
        return Err(format!(
            "configuration.{present} requires configuration.{missing}: harness mode declares one harness repo and its product repos together"
        ));
    }
    let harness = validate_name(
        as_str(&raw["harness_repo"], "configuration.harness_repo")?,
        "configuration.harness_repo",
    )?;
    let products = string_tuple(
        &raw["product_repos"],
        "configuration.product_repos",
        |v| validate_name(v, "configuration.product_repos entry"),
        true,
    )?;
    if products.is_empty() {
        return Err("configuration.product_repos must name at least one product repo".to_owned());
    }
    if products.iter().any(|p| p == &harness) {
        return Err(format!(
            "configuration.product_repos names harness repo {harness:?} as both harness and product; a repo cannot be both"
        ));
    }
    if layout == "flat" {
        return Err("configuration.harness_repo/product_repos require nested layout: flat layout holds exactly one repo per slot, so harness mode does not apply; single-repo projects should use the one-level-in layout instead".to_owned());
    }
    Ok((json!(harness), products))
}

/// One configured exclusion root: a canonical absolute path.
pub(crate) fn validate_validation_exclusion_root(value: &str) -> Result<String> {
    let candidate = PathBuf::from(value);
    let parts: Vec<&str> = value.split('/').collect();
    if !candidate.is_absolute()
        || value != normpath_absolute(value)
        || parts.contains(&"..")
        || candidate.file_name().is_none()
    {
        return Err(format!(
            "configuration.validation_exclusion_roots entries must be canonical absolute paths: {value:?}"
        ));
    }
    Ok(value.to_owned())
}

/// The configured validation root (#2698): canonical absolute, outside the project.
#[allow(dead_code)]
pub(crate) fn validate_validate_root(value: &Value, root: &Path) -> Result<String> {
    validate_validate_root_guarded(value, root, &[], None)
}

pub(crate) fn validate_validate_root_guarded(
    value: &Value,
    root: &Path,
    guarded: &[PathBuf],
    eden_root: Option<&Path>,
) -> Result<String> {
    let raw = as_str(value, "configuration.validate_root")?;
    let candidate = PathBuf::from(raw);
    let parts: Vec<&str> = raw.split('/').collect();
    if !candidate.is_absolute()
        || raw != normpath_absolute(raw)
        || parts.contains(&"..")
        || candidate.file_name().is_none()
    {
        return Err(format!(
            "configuration.validate_root must be a canonical absolute path: {}",
            crate::storage_state::py_repr(raw)
        ));
    }
    // No symlink in any existing prefix may redirect the root.
    let mut prefix = PathBuf::from("/");
    for part in candidate.components().skip(1) {
        prefix.push(part.as_os_str());
        if let Ok(metadata) = std::fs::symlink_metadata(&prefix) {
            if metadata.file_type().is_symlink() {
                return Err(format!(
                    "configuration.validate_root must not resolve through a symlink: {}",
                    crate::storage_state::py_repr(raw)
                ));
            }
        }
    }
    if candidate == root || candidate.starts_with(root) {
        return Err(format!(
            "configuration.validate_root must live outside the project checkout ({}), so validation storage stays on its own filesystem: {}",
            root.display(), crate::storage_state::py_repr(raw)
        ));
    }
    for other in std::iter::once(root).chain(guarded.iter().map(PathBuf::as_path)) {
        if candidate.as_path() == other || other.starts_with(&candidate) {
            return Err(format!(
                "configuration.validate_root must not contain {}: {}",
                other.display(),
                crate::storage_state::py_repr(raw)
            ));
        }
    }
    if let Some(eden) = eden_root {
        if candidate.as_path() == eden
            || candidate.starts_with(eden)
            || eden.starts_with(&candidate)
        {
            return Err(format!(
                "configuration.validate_root must not overlap the Eden mount root {}: {}",
                eden.display(),
                crate::storage_state::py_repr(raw)
            ));
        }
    }
    Ok(raw.to_owned())
}

/// The configured Eden mount root (#1730): canonical absolute, outside
/// the project unless in-image mounts place it in the image (#2975).
pub(crate) fn validate_eden_mount_root(
    value: &Value,
    root: &Path,
    in_image_root: Option<&Path>,
) -> Result<String> {
    let raw = as_str(value, "configuration.eden_mount_root")?;
    let candidate = PathBuf::from(raw);
    let parts: Vec<&str> = raw.split('/').collect();
    if !candidate.is_absolute()
        || raw != normpath_absolute(raw)
        || parts.contains(&"..")
        || candidate.file_name().is_none()
    {
        return Err(format!(
            "configuration.eden_mount_root must be a canonical absolute path: {raw:?}"
        ));
    }
    if candidate == root || candidate.starts_with(root) {
        if let Some(image_root) = in_image_root {
            if candidate.starts_with(image_root) {
                return Ok(raw.to_owned());
            }
        }
        return Err(format!(
            "configuration.eden_mount_root must live outside the project checkout ({}), so an Eden mount discovers as itself: {raw:?}",
            root.display()
        ));
    }
    Ok(raw.to_owned())
}

/// Hand-made per-slot daemon unit patterns (#2758): each names one
/// unit per slot with exactly one `{slot}` placeholder. At most
/// four: each costs one bounded manager query per dead daemon, and
/// the per-slot budget restore allows covers at most four.
pub(crate) fn validate_eden_hand_unit_patterns(value: &Value) -> Result<Vec<String>> {
    let items = value
        .as_array()
        .ok_or("configuration.eden_hand_unit_patterns must be a list")?;
    if items.len() > 4 {
        return Err(format!(
            "configuration.eden_hand_unit_patterns allows at most 4 patterns, got {}",
            items.len()
        ));
    }
    let mut out = Vec::new();
    for item in items {
        let raw = as_str(item, "configuration.eden_hand_unit_patterns entry")?;
        let probe = raw.replace("{slot}", "slot");
        let safe = probe.ends_with(".service")
            && probe
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '@' | '-'));
        if raw.matches("{slot}").count() != 1 || !safe {
            return Err(format!(
                "configuration.eden_hand_unit_patterns entries must be unit names with exactly one {{slot}} placeholder: {raw:?}"
            ));
        }
        out.push(raw.to_owned());
    }
    Ok(out)
}

/// One #2946 cache path key: `~` and `$USER`/`$HOME` expanded, a
/// relative path relative to the project root, and `"none"` as the
/// explicit off value, mirroring Python `_parse_cache_path`.
fn validate_cache_path(value: &Value, key: &str, root: &Path) -> Result<String> {
    let raw = as_str(value, &format!("configuration.{key}"))?;
    if raw == "none" {
        return Ok(raw.to_owned());
    }
    let home = std::env::var("HOME").unwrap_or_default();
    let user = std::env::var("USER").unwrap_or_default();
    let expanded = crate::sandbox_state::expand_path(raw, &home, &user);
    let path = Path::new(&expanded);
    let resolved = if path.is_absolute() {
        path.to_path_buf()
    } else {
        root.join(path)
    };
    Ok(resolved.to_string_lossy().into_owned())
}

/// Deliberately no slot-root ancestor guard (#2698 decision, both
/// editions): only `<base>/<project>/<slot>` is ever used or bound,
/// unlike the whole kache store. Mirrors Python `_parse_build_cache_root`.
pub(crate) fn validate_build_cache_root(value: &Value, root: &Path) -> Result<String> {
    validate_cache_path(value, "build_cache_root", root)
}

/// The shared kache store (#2946), parsed as `build_cache_root` is;
/// `"none"` is no store. An active store is bound writable into every
/// slot box, so refuse a store that would hand the box more than a
/// cache: empty, `/`, the home directory, the project root, or any
/// ancestor of the project, control, slot (worktrees) or configured
/// validation (#2698) roots --
/// compared lexically after normalisation, so `stores/../..` and `~`
/// are caught too. A store *inside* one of those roots stays allowed:
/// it exposes only itself. Mirrors Python `_parse_kache_store`.
pub(crate) fn validate_kache_store(
    value: &Value,
    root: &Path,
    control: &Path,
    worktrees: &Path,
    validate_root: Option<&Path>,
) -> Result<String> {
    if value.as_str() == Some("") {
        return Err("configuration.kache_store must not be empty".to_owned());
    }
    let store = validate_cache_path(value, "kache_store", root)?;
    if store == "none" {
        return Ok(store);
    }
    let candidate = normpath_absolute(&store);
    let home = user_home()
        .map(|home| home.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut targets = vec![
        root.to_string_lossy().into_owned(),
        control.to_string_lossy().into_owned(),
        worktrees.to_string_lossy().into_owned(),
    ];
    if !home.is_empty() {
        targets.push(home);
    }
    if let Some(validate_root) = validate_root {
        targets.push(validate_root.to_string_lossy().into_owned());
    }
    for target in &targets {
        let guarded = normpath_absolute(target);
        if candidate == "/" || guarded == candidate || guarded.starts_with(&format!("{candidate}/"))
        {
            return Err(format!(
                "configuration.kache_store must not be /, the home directory, the project root, or an ancestor of the project, control or slot roots: {store}"
            ));
        }
    }
    Ok(store)
}

/// The systemd user unit serving the shared kache store (#2946): a
/// plain `.service` unit name, mirroring Python
/// `_parse_kache_daemon_unit` (absent keeps the default there; the
/// Rust payload carries the key only when configured).
pub(crate) fn validate_kache_daemon_unit(value: &Value) -> Result<String> {
    let raw = as_str(value, "configuration.kache_daemon_unit")?;
    let safe = raw
        .strip_suffix(".service")
        .is_some_and(|prefix| !prefix.is_empty())
        && raw
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '@' | '-'));
    if !safe {
        return Err(format!(
            "configuration.kache_daemon_unit must be a .service unit name: {raw}"
        ));
    }
    Ok(raw.to_owned())
}

pub(crate) fn validate_kache(value: &Value) -> Result<String> {
    let raw = as_str(value, "configuration.kache")?;
    if raw != "off" && raw != "opt-in" {
        return Err("configuration.kache must be 'off' or 'opt-in'".to_owned());
    }
    Ok(raw.to_owned())
}

/// The configured Eden probe slice (#2758): a plain slice unit name.
pub(crate) fn validate_eden_probe_slice(value: &Value) -> Result<String> {
    let raw = as_str(value, "configuration.eden_probe_slice")?;
    let safe = raw.ends_with(".slice")
        && raw
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '@' | '-'));
    if !safe {
        return Err(format!(
            "configuration.eden_probe_slice must be a slice unit name: {raw:?}"
        ));
    }
    Ok(raw.to_owned())
}

fn normpath_absolute(raw: &str) -> String {
    let mut out: Vec<&str> = Vec::new();
    for part in raw.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    format!("/{}", out.join("/"))
}

/// Deep-merge one host override, refusing every key off the
/// allowlist by dotted name, mirroring Python
/// `_merge_local_override`: mappings on the way to an allowlisted
/// key merge, the allowlisted value itself replaces, lists
/// included, and the merged document takes the ordinary
/// validation whole.
fn merge_local_override(
    base: &Map<String, Value>,
    over: &Map<String, Value>,
    path: &Path,
    prefix: &str,
    keys: &mut Vec<String>,
) -> Result<Map<String, Value>> {
    let children: BTreeSet<&str> = LOCAL_OVERRIDE_KEYS
        .iter()
        .filter_map(|leaf| leaf.strip_prefix(prefix))
        .map(|rest| rest.split('.').next().unwrap_or(rest))
        .collect();
    let mut unknown: Vec<&str> = over
        .keys()
        .map(String::as_str)
        .filter(|name| !children.contains(name))
        .collect();
    unknown.sort_unstable();
    if !unknown.is_empty() {
        return Err(format!(
            "local configuration override {} may not set {}: only {} may differ per host, and every other key belongs in .wrkslots.yml",
            path.display(),
            unknown
                .iter()
                .map(|name| format!("{prefix}{name}"))
                .collect::<Vec<_>>()
                .join(", "),
            LOCAL_OVERRIDE_KEYS.join(", ")
        ));
    }
    let mut merged = base.clone();
    for (name, value) in over {
        let dotted = format!("{prefix}{name}");
        if LOCAL_OVERRIDE_KEYS.contains(&dotted.as_str()) {
            merged.insert(name.clone(), value.clone());
            keys.push(dotted);
            continue;
        }
        let Some(section) = value.as_object() else {
            return Err(format!(
                "local configuration override {}: {dotted} must be a mapping",
                path.display()
            ));
        };
        let current = match merged.get(name) {
            None => Map::new(),
            Some(value) => value
                .as_object()
                .ok_or_else(|| {
                    format!(
                        "configuration.{dotted} must be a mapping to apply local configuration override {}",
                        path.display()
                    )
                })?
                .clone(),
        };
        merged.insert(
            name.clone(),
            Value::Object(merge_local_override(
                &current,
                section,
                path,
                &format!("{dotted}."),
                keys,
            )?),
        );
    }
    Ok(merged)
}

/// Read the override without ever waiting on a special file,
/// mirroring Python `_read_local_override`: `O_NONBLOCK` keeps a
/// FIFO swapped in after the path check from hanging the load,
/// `O_NOFOLLOW` keeps a swapped-in symlink unread, and the open
/// inode itself must be the regular file.
fn read_local_override(local: &Path) -> Result<Vec<u8>> {
    use std::io::Read as _;
    use std::os::unix::fs::OpenOptionsExt as _;
    let cannot = |error: std::io::Error| {
        format!(
            "cannot read local configuration override {}: {error}",
            local.display()
        )
    };
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(local)
        .map_err(cannot)?;
    if !file.metadata().map_err(cannot)?.is_file() {
        return Err(format!(
            "local configuration override is not a regular file: {}",
            local.display()
        ));
    }
    let mut data = Vec::new();
    file.read_to_end(&mut data).map_err(cannot)?;
    Ok(data)
}

/// Whether a `.git` at or above `root` might name a repository,
/// mirroring Python `_has_ancestor_git_marker`: an empty or
/// unreadable marker blocks discovery of the repository above it,
/// so its presence makes Git's no-repository answer indeterminate.
fn has_ancestor_git_marker(root: &Path) -> bool {
    root.ancestors().any(
        |directory| match directory.join(".git").symlink_metadata() {
            Ok(_) => true,
            Err(error) => !matches!(error.raw_os_error(), Some(libc::ENOENT | libc::ENOTDIR)),
        },
    )
}

/// Refuse an override the Git index at `root` tracks or stages,
/// mirroring Python `_refuse_tracked_local_override` -- the same
/// scrubbed environment and index-only query, so a committed,
/// staged, intent-to-add or unmerged file refuses alike and
/// `git rm --cached` releases it at once. No repository is nothing
/// tracking it; any other Git answer refuses rather than trusting
/// the file. Only a present override pays for the one Git process.
fn refuse_tracked_local_override(root: &Path, local: &Path) -> Result<()> {
    let mut command = std::process::Command::new("git");
    command
        .args(["--no-replace-objects", "-c", "core.useReplaceRefs=false"])
        .arg("-C")
        .arg(root)
        .args([
            "-c",
            "core.fsmonitor=false",
            "--literal-pathspecs",
            "ls-files",
            "--cached",
            "-z",
            "--",
            LOCAL_CONFIG_NAME,
        ])
        .env_clear();
    for (key, value) in std::env::vars() {
        if !key.starts_with("GIT_") {
            command.env(key, value);
        }
    }
    command
        .env("LC_ALL", "C")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env("GIT_OPTIONAL_LOCKS", "0");
    if root.join(".git").exists() {
        command.env("GIT_WORK_TREE", root);
    }
    // This index read runs Git directly, so it takes the boundary by
    // hand (#3137): a slot-scoped status loads its configuration
    // inside it, and the read shouldn't be the one Git beside it.
    crate::finish_write::judge_git_network(&mut command, &["ls-files"])?;
    let output = command
        .output()
        .map_err(|error| format!("cannot execute Git: {error}"))?;
    if output.status.success() {
        if output.stdout.is_empty() {
            return Ok(());
        }
        return Err(format!(
            "local configuration override {} is tracked or staged in Git: a host override must be untracked, or it would take effect on every host; remove it from the index (git rm --cached {LOCAL_CONFIG_NAME}) and add it to .gitignore",
            local.display()
        ));
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let detail = if stderr.trim().is_empty() {
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    } else {
        stderr.trim().to_owned()
    };
    if output.status.code() == Some(128)
        && detail.starts_with("fatal: not a git repository")
        && !has_ancestor_git_marker(root)
    {
        return Ok(());
    }
    Err(format!(
        "cannot determine whether local configuration override {} is tracked or staged in Git; refusing rather than trusting it{}",
        local.display(),
        if detail.is_empty() {
            String::new()
        } else {
            format!(": {detail}")
        }
    ))
}

type LocalOverride = (Map<String, Value>, Option<Value>, Option<Vec<u8>>);

/// Merge `.wrkslots.local.yml` over the tracked document (#3081),
/// mirroring Python `_apply_local_override`. Absent returns the
/// tracked document untouched; present, it must be an untracked
/// regular file (never a symlink or a FIFO), and the tracked file
/// must name the floor that reads the override, so an older reader
/// refuses by version instead of ignoring it. No owner or mode is
/// checked: the file is trusted exactly as the broader tracked
/// file beside it, whose directory a writer already controls.
/// Returns the merged document, the status and doctor field naming
/// the file and its keys, and the bytes parsed. Writers never call
/// this: they rewrite the tracked document they read raw.
fn apply_local_override(
    root: &Path,
    path: &Path,
    raw: Map<String, Value>,
) -> Result<LocalOverride> {
    let local = root.join(LOCAL_CONFIG_NAME);
    if !local.exists() && !local.is_symlink() {
        return Ok((raw, None, None));
    }
    refuse_symlink(&local, "local configuration override")?;
    let metadata = std::fs::symlink_metadata(&local).map_err(|error| {
        format!(
            "cannot inspect local configuration override {}: {error}",
            local.display()
        )
    })?;
    if !metadata.is_file() {
        return Err(format!(
            "local configuration override is not a regular file: {}",
            local.display()
        ));
    }
    refuse_tracked_local_override(root, &local)?;
    let floored = match raw.get("min_wrkslots_version") {
        Some(value) => {
            version_tuple(
                as_str(value, "configuration.min_wrkslots_version")?,
                "configuration.min_wrkslots_version",
            )? >= version_tuple(LOCAL_OVERRIDE_MIN_VERSION, "local override version")?
        }
        None => false,
    };
    if !floored {
        return Err(format!(
            "local configuration override {} requires min_wrkslots_version {LOCAL_OVERRIDE_MIN_VERSION} or later in {}, so every older reader sharing the registry refuses by version before it can ignore the override; set min_wrkslots_version and upgrade every reader before using it",
            local.display(),
            path.display()
        ));
    }
    let data = read_local_override(&local)?;
    let text = String::from_utf8(data.clone()).map_err(|error| {
        format!(
            "cannot read local configuration override {}: {error}",
            local.display()
        )
    })?;
    // The Python byte reader's universal-newline translation; the
    // hash still covers the raw bytes.
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    let (document, _format) = yamlconfig::load_document(&text).map_err(|error| {
        format!(
            "local configuration override is malformed: {}: {error}",
            local.display()
        )
    })?;
    let over = document.as_object().ok_or_else(|| {
        format!(
            "local configuration override must be a mapping: {}",
            local.display()
        )
    })?;
    let mut keys = Vec::new();
    let merged = merge_local_override(&raw, over, &local, "", &mut keys)?;
    keys.sort();
    let field = json!({"path": local.to_string_lossy(), "keys": keys});
    Ok((merged, Some(field), Some(data)))
}

/// Hash the configuration a load parsed, override included,
/// mirroring Python `_effective_config_sha256`: absent is the
/// tracked bytes' hash exactly, present each file is
/// length-framed.
fn effective_config_sha256(data: &[u8], local_data: Option<&[u8]>) -> String {
    use sha2::{Digest, Sha256};
    let Some(local) = local_data else {
        return format!("{:x}", Sha256::digest(data));
    };
    let mut digest = Sha256::new();
    for part in [data, local] {
        digest.update((part.len() as u64).to_be_bytes());
        digest.update(part);
    }
    format!("{:x}", digest.finalize())
}

/// The status and doctor human line naming the override, only when
/// the validated configuration carries one.
pub(crate) fn local_override_line(config: &Value) -> Option<String> {
    let local = config.get("local_override")?;
    let path = local.get("path")?.as_str()?;
    let keys: Vec<&str> = local
        .get("keys")?
        .as_array()?
        .iter()
        .filter_map(Value::as_str)
        .collect();
    Some(format!(
        "local-override: {path} keys={}",
        if keys.is_empty() {
            "-".to_owned()
        } else {
            keys.join(",")
        }
    ))
}

pub(crate) fn load_config(root: Option<&Path>, machine_override: Option<&str>) -> Result<Value> {
    Ok(load_config_with_sha(root, machine_override)?.0)
}

/// As `load_config`, plus the SHA-256 of the same bytes it parsed
/// (#2833): the mutation-lock gate compares the bytes the check
/// actually read, never a second read.
pub(crate) fn load_config_with_sha(
    root: Option<&Path>,
    machine_override: Option<&str>,
) -> Result<(Value, String)> {
    let root = discover_root(root)?;
    let path = root.join(".wrkslots.yml");
    refuse_symlink(&path, "configuration")?;
    let text = std::fs::read_to_string(&path).map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            format!("missing configuration: {}", path.display())
        } else {
            format!("cannot read configuration {}: {error}", path.display())
        }
    })?;
    let (document, _format) = yamlconfig::load_document(&text)
        .map_err(|error| format!("configuration is malformed: {}: {error}", path.display()))?;
    let raw = document
        .as_object()
        .ok_or_else(|| format!("configuration must be a mapping: {}", path.display()))?;
    let raw = forward_compatible(raw, &path)?;
    let (raw, local_override, local_data) = apply_local_override(&root, &path, raw)?;
    let config_sha256 = effective_config_sha256(text.as_bytes(), local_data.as_deref());
    let local_machine = local_override
        .as_ref()
        .and_then(|local| local.get("keys"))
        .and_then(Value::as_array)
        .is_some_and(|keys| keys.iter().any(|key| key.as_str() == Some("machine")));
    let raw = &raw;
    exact_keys(raw, "configuration").map_err(|error| {
        format!(
            "{error} in {}. Migrate it with `wrkslots init --repair` (it refuses to change any field that already has a conflicting value).",
            path.display()
        )
    })?;
    let schema = as_int(&raw["schema"], "configuration.schema", 0)?;
    if schema != SCHEMA {
        return Err(format!(
            "unsupported configuration schema in {}: found {}, this build speaks {SCHEMA}. Migrate it with `wrkslots init --repair` (it refuses to change any field that already has a conflicting value).",
            path.display(),
            raw["schema"]
        ));
    }
    let env_machine = std::env::var("WRKSLOTS_MACHINE")
        .ok()
        .filter(|machine| !machine.is_empty());
    let (machine, machine_source) =
        if let Some(machine) = machine_override.filter(|machine| !machine.is_empty()) {
            (machine.to_owned(), "--machine")
        } else if let Some(machine) = env_machine {
            (machine, "WRKSLOTS_MACHINE")
        } else {
            match raw.get("machine") {
                None | Some(Value::Null) => (short_hostname()?, "host name (machine absent)"),
                Some(value) => {
                    let configured = as_str(value, "configuration.machine")?;
                    if configured == "auto" {
                        (short_hostname()?, "host name (machine: auto)")
                    } else if local_machine {
                        (configured.to_owned(), ".wrkslots.local.yml machine")
                    } else {
                        (configured.to_owned(), "configuration.machine")
                    }
                }
            }
        };
    validate_name(&machine, "machine")?;
    let (_rel, worktrees) = relative_inside(
        &root,
        as_str(&raw["worktrees_dir"], "configuration.worktrees_dir")?,
        "worktrees_dir",
    )?;
    if !worktrees.is_dir() || worktrees.is_symlink() {
        return Err(format!(
            "configured worktrees directory is missing or unsafe: {}",
            worktrees.display()
        ));
    }
    let layout = validate_layout(
        raw.get("layout")
            .map(|value| as_str(value, "configuration.layout"))
            .transpose()?
            .unwrap_or("nested"),
    )?;
    let control = control_directory_for(&worktrees, &layout);
    if !control.is_dir() || control.is_symlink() {
        return Err(format!(
            "configured control directory is missing or unsafe: {}",
            control.display()
        ));
    }
    let remote = validate_remote(as_str(
        &raw["default_remote"],
        "configuration.default_remote",
    )?)?;
    let landed_ref = validate_full_ref(
        as_str(
            &raw["default_landed_ref"],
            "configuration.default_landed_ref",
        )?,
        "default landed ref",
    )?;
    let liveness = runnable_command(
        &root,
        &raw["liveness_command"],
        "liveness command",
        "liveness_command",
    )?;
    let liveness_batch = match raw.get("liveness_batch_command") {
        None => Value::Null,
        Some(value) => {
            let absolute = runnable_command(
                &root,
                value,
                "batch liveness command",
                "liveness_batch_command",
            )?;
            json!(absolute.to_string_lossy())
        }
    };
    let cap = match raw.get("max_active_slots") {
        None | Some(Value::Null) => Value::Null,
        Some(value) => json!(as_int(value, "configuration.max_active_slots", 0)?),
    };
    let eden_cap = match raw.get("eden_host_cap") {
        None | Some(Value::Null) => None,
        Some(value) => Some(json!(as_int(value, "configuration.eden_host_cap", 1)?)),
    };
    let eden_in_image_mounts = match raw.get("eden_in_image_mounts") {
        None | Some(Value::Null) => None,
        Some(Value::Bool(value)) => Some(json!(value)),
        Some(_) => return Err("configuration.eden_in_image_mounts must be a boolean".to_owned()),
    };
    if eden_in_image_mounts == Some(json!(true))
        && !matches!(raw.get("worktrees_image"), Some(Value::Object(_)))
    {
        return Err(
            "configuration.eden_in_image_mounts requires worktrees_image: in-image Eden mounts have no image to live in"
                .to_owned(),
        );
    }
    let in_image_root = if eden_in_image_mounts == Some(json!(true)) {
        Some(crate::worktrees_image::image_mount_dir(&control))
    } else {
        None
    };
    let eden_mount_protocol = match raw.get("eden_mount_protocol") {
        None | Some(Value::Null) => None,
        Some(value) => {
            let protocol = as_str(value, "configuration.eden_mount_protocol")?;
            if protocol != "fuse" && protocol != "nfs" {
                return Err(format!(
                    "configuration.eden_mount_protocol must be 'fuse' or 'nfs': {protocol:?}"
                ));
            }
            Some(json!(protocol))
        }
    };
    let eden_hand_unit_patterns = match raw.get("eden_hand_unit_patterns") {
        None | Some(Value::Null) => None,
        Some(value) => Some(json!(validate_eden_hand_unit_patterns(value)?)),
    };
    let eden_probe_slice = match raw.get("eden_probe_slice") {
        None | Some(Value::Null) => None,
        Some(value) => Some(json!(validate_eden_probe_slice(value)?)),
    };
    let build_cache_root = match raw.get("build_cache_root") {
        None | Some(Value::Null) => None,
        Some(value) => Some(json!(validate_build_cache_root(value, &root)?)),
    };
    let kache = match raw.get("kache") {
        None | Some(Value::Null) => None,
        Some(value) => Some(json!(validate_kache(value)?)),
    };
    let kache_daemon_unit = match raw.get("kache_daemon_unit") {
        None | Some(Value::Null) => None,
        Some(value) => Some(json!(validate_kache_daemon_unit(value)?)),
    };
    let cache_globs = match raw.get("cache_globs") {
        None => Vec::new(),
        Some(value) => string_tuple(
            value,
            "configuration.cache_globs",
            validate_cache_glob,
            true,
        )?,
    };
    let repo_cache_globs = match raw.get("repo_cache_globs") {
        None => Vec::new(),
        Some(value) => cache_glob_groups(value, "configuration.repo_cache_globs")?,
    };
    let (hooks, hook_slot_types) = match raw.get("post_provision_hooks") {
        None => (Vec::new(), Vec::new()),
        Some(value) => post_provision_hook_entries(value, "configuration.post_provision_hooks")?,
    };
    let (pre_remove_hooks, pre_remove_hook_slot_types) = match raw.get("pre_remove_hooks") {
        None => (Vec::new(), Vec::new()),
        Some(value) => post_provision_hook_entries(value, "configuration.pre_remove_hooks")?,
    };
    let identity = identity_settings(raw)?;
    let (harness_repo, product_repos) = parse_harness_declaration(raw, &layout)?;
    // Rust doesn't share submodule stores, but it has to read the key:
    // recycle's refusal for a sharing project was unreachable while
    // the validator called the key unknown, unless the project also
    // listed it as ignorable.
    let share_submodules = match raw.get("share_submodules") {
        None => false,
        Some(Value::Bool(value)) => *value,
        Some(_) => {
            return Err("configuration.share_submodules must be true or false".to_owned());
        }
    };
    let ttl_rescue_ref_root = match raw.get("ttl_rescue_ref_root") {
        None => "refs/rescue".to_owned(),
        Some(value) => validate_rescue_ref_root(value)?,
    };
    let salvage = match raw.get("salvage_push_remotes") {
        None => Vec::new(),
        Some(value) => string_tuple(
            value,
            "configuration.salvage_push_remotes",
            validate_salvage_remote,
            true,
        )?,
    };
    let remote_ssh_commands = parse_remote_ssh_commands(raw)?;
    let provisioned_allowlist = match raw.get("provisioned_allowlist") {
        None => Vec::new(),
        Some(value) => string_tuple(
            value,
            "configuration.provisioned_allowlist",
            validate_cache_glob,
            true,
        )
        .map_err(|error| format!("configuration.provisioned_allowlist: {error}"))?,
    };
    let validation_exclusion_roots = match raw.get("validation_exclusion_roots") {
        None => Vec::new(),
        Some(value) => string_tuple(
            value,
            "configuration.validation_exclusion_roots",
            validate_validation_exclusion_root,
            true,
        )?,
    };
    let reclaimable = match raw.get("reclaimable_ignored_paths") {
        None => Vec::new(),
        Some(value) => string_tuple(
            value,
            "configuration.reclaimable_ignored_paths",
            validate_reclaimable_ignored_path,
            true,
        )?,
    };
    let disk_keys = [
        "disk_advisory_bytes",
        "disk_provisioning_floor_bytes",
        "disk_emergency_bytes",
    ];
    let present = disk_keys
        .iter()
        .filter(|key| raw.contains_key(**key))
        .count();
    let (advisory, provisioning, emergency) = if present == 0 {
        (Value::Null, Value::Null, Value::Null)
    } else if present != 3 {
        return Err(
            "configuration disk thresholds must supply advisory, provisioning floor, and emergency bytes together"
                .to_owned(),
        );
    } else {
        let advisory = as_int(&raw[disk_keys[0]], "configuration.disk_advisory_bytes", 1)?;
        let provisioning = as_int(
            &raw[disk_keys[1]],
            "configuration.disk_provisioning_floor_bytes",
            1,
        )?;
        let emergency = as_int(&raw[disk_keys[2]], "configuration.disk_emergency_bytes", 1)?;
        if !(emergency < provisioning && provisioning < advisory) {
            return Err(
                "configuration disk thresholds must satisfy emergency < provisioning floor < advisory"
                    .to_owned(),
            );
        }
        (json!(advisory), json!(provisioning), json!(emergency))
    };
    let representation = match raw.get("slot_representation") {
        None => "worktree".to_owned(),
        Some(value) => {
            let text = value.as_str().unwrap_or_default();
            if !matches!(text, "worktree" | "image") {
                return Err(format!(
                    "configuration.slot_representation must be one of worktree, image, not {value}"
                ));
            }
            text.to_owned()
        }
    };
    // The one host-scope decision: an unlisted host sees the
    // section as absent, plus why it was skipped.
    let wt_validated = worktrees_image_settings(raw)?;
    let (wt_value, wt_skipped) = if wt_validated.is_null() {
        (Value::Null, Value::Null)
    } else {
        let machines: Vec<String> = wt_validated
            .get("machines")
            .and_then(Value::as_array)
            .map(|names| {
                names
                    .iter()
                    .filter_map(|name| name.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        if machines.is_empty() || machines.iter().any(|name| name == &machine) {
            (wt_validated, Value::Null)
        } else {
            (
                Value::Null,
                json!(format!(
                    "configuration.worktrees_image applies on machines [{}] only; this host is {machine}",
                    machines.join(", ")
                )),
            )
        }
    };
    if raw.get("validate_root").is_some() && wt_value.is_object() {
        return Err(
            "configuration.validate_root cannot combine with configuration.worktrees_image; no composition is defined: remove one of them"
                .to_owned(),
        );
    }
    let eden_mount_root = match raw.get("eden_mount_root") {
        None | Some(Value::Null) => None,
        Some(value) => Some(json!(validate_eden_mount_root(
            value,
            &root,
            in_image_root.as_deref(),
        )?)),
    };
    // Resolve Eden only for validate_root's overlap check (#2698/#2975),
    // in the same order as Python: the worktrees-image combination
    // refuses first, then the Eden root (configured, or its
    // in-image/default derivation), then
    // validate_root (eden_mount_root validated just above, in-image
    // aware). Without validate_root an in-image Eden root loads
    // exactly as main. kache_store follows, so its ancestor guard can
    // name the configured validation root.
    let validate_root = match raw.get("validate_root") {
        None => None,
        Some(value) => {
            let home = user_home().ok_or("Could not determine home directory.")?;
            let eden_resolved =
                if let Some(configured) = eden_mount_root.as_ref().and_then(Value::as_str) {
                    configured.to_owned()
                } else if let Some(in_image) = &in_image_root {
                    in_image.join("eden-mounts").to_string_lossy().into_owned()
                } else {
                    use sha2::{Digest, Sha256};
                    let digest = format!("{:x}", Sha256::digest(root.to_string_lossy().as_bytes()));
                    home.join("local")
                        .join("wrkslots-eden-mounts")
                        .join(format!("{machine}-{}", &digest[..12]))
                        .to_string_lossy()
                        .into_owned()
                };
            Some(json!(validate_validate_root_guarded(
                value,
                &root,
                &[worktrees.clone(), control.clone(), home],
                Some(Path::new(&eden_resolved)),
            )?))
        }
    };
    if validate_root.is_some() {
        let required = match raw.get("min_wrkslots_version") {
            Some(value) => Some(as_str(value, "configuration.min_wrkslots_version")?),
            None => None,
        };
        let required_tuple = match required {
            Some(text) => Some(version_tuple(text, "configuration.min_wrkslots_version")?),
            None => None,
        };
        let ok = required_tuple.is_some_and(|tuple| {
            tuple
                >= version_tuple(VALIDATE_ROOT_MIN_VERSION, "validate_root version")
                    .unwrap_or((0, 0, 0))
        });
        if !ok {
            return Err(format!(
                "configuration.validate_root requires min_wrkslots_version {VALIDATE_ROOT_MIN_VERSION} or later, so every older reader sharing the registry refuses by version before it loads a scratch row; set min_wrkslots_version and upgrade every reader before setting validate_root"
            ));
        }
    }
    let res_validated = reservation_image_settings(raw, &root, &worktrees)?;
    let (res_value, res_skipped) = if res_validated.is_null() {
        (Value::Null, Value::Null)
    } else {
        let machines: Vec<String> = res_validated
            .get("machines")
            .and_then(Value::as_array)
            .map(|names| {
                names
                    .iter()
                    .filter_map(|name| name.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        if machines.is_empty() || machines.iter().any(|name| name == &machine) {
            (res_validated, Value::Null)
        } else {
            (
                Value::Null,
                json!(format!(
                    "configuration.reservation_image applies on machines [{}] only; this host is {machine}",
                    machines.join(", ")
                )),
            )
        }
    };
    let kache_store = match raw.get("kache_store") {
        None | Some(Value::Null) => None,
        Some(value) => Some(json!(validate_kache_store(
            value,
            &root,
            &control,
            &worktrees,
            validate_root
                .as_ref()
                .and_then(Value::as_str)
                .map(Path::new)
        )?)),
    };
    // #1279: when the worktrees image applies but is not mounted,
    // warn once per project root per process, on stderr only, as
    // the Python loader does after its mount attempt. The Rust
    // loader never mounts, so the reason is the classified state.
    if wt_value.is_object() {
        let direct = wt_value.get("mount_at").and_then(Value::as_str) == Some("worktrees_dir");
        let mount_dir = if direct {
            worktrees.clone()
        } else {
            worktrees
                .parent()
                .map(|parent| parent.join(crate::worktrees_image::IMAGE_MOUNT_NAME))
                .unwrap_or_default()
        };
        let entries = std::fs::read_to_string("/proc/self/mountinfo")
            .map(|text| crate::image_mounts::parse_mountinfo(&text))
            .unwrap_or_default();
        let exists = mount_dir.is_dir();
        let empty = if exists {
            std::fs::read_dir(&mount_dir)
                .map(|mut it| it.next().is_none())
                .unwrap_or(false)
        } else {
            true
        };
        let state = crate::worktrees_image::classify_mount(&mount_dir, &entries, exists, empty);
        if state != crate::worktrees_image::MOUNTED {
            use std::sync::OnceLock;
            static WARNED: OnceLock<Mutex<std::collections::BTreeSet<PathBuf>>> = OnceLock::new();
            let warned = WARNED.get_or_init(|| Mutex::new(std::collections::BTreeSet::new()));
            let first = warned
                .lock()
                .map(|mut set| set.insert(root.clone()))
                .unwrap_or(false);
            if first {
                eprintln!("wrkslots: WARNING: worktrees image not mounted: {state}");
            }
        }
    }
    let mut payload = json!({
        "cache_globs": cache_globs,
        "config_path": path.to_string_lossy(),
        "control": control.to_string_lossy(),
        "default_landed_ref": landed_ref,
        "default_remote": remote,
        "disk_advisory_bytes": advisory,
        "disk_emergency_bytes": emergency,
        "disk_provisioning_floor_bytes": provisioning,
        "heartbeat_ttl_seconds": as_int(&raw["heartbeat_ttl_seconds"], "configuration.heartbeat_ttl_seconds", 1)?,
        "identity": identity,
        "harness_repo": harness_repo,
        "product_repos": product_repos,
        "image": image_settings(raw)?,
        "layout": layout,
        "liveness_batch_command": liveness_batch,
        "liveness_command": liveness.to_string_lossy(),
        "machine": machine,
        "machine_source": machine_source,
        "max_active_slots": cap,
        "post_provision_hooks": hooks,
        "post_provision_hook_slot_types": hook_slot_types,
        "pre_remove_hooks": pre_remove_hooks,
        "pre_remove_hook_slot_types": pre_remove_hook_slot_types,
        "reclaimable_ignored_paths": reclaimable,
        "validation_exclusion_roots": validation_exclusion_roots,
        "provisioned_allowlist": provisioned_allowlist,
        "repo_cache_globs": repo_cache_globs.iter().map(|(name, globs)| json!([name, globs])).collect::<Vec<_>>(),
        "retire_freeze": raw.get("retire_freeze").cloned().unwrap_or(Value::Null),
        "root": root.to_string_lossy(),
        "salvage_push_remotes": salvage,
        "share_submodules": share_submodules,
        "remote_ssh_commands": remote_ssh_commands,
        "ttl_rescue_ref_root": ttl_rescue_ref_root,
        "sandbox": sandbox_settings(raw)?,
        "slot_representation": representation,
        "worktrees": worktrees.to_string_lossy(),
        "worktrees_image": wt_value,
        "worktrees_image_skipped": wt_skipped,
        "reservation_image": res_value,
        "reservation_image_skipped": res_skipped,
    });
    if let Some(value) = local_override {
        payload
            .as_object_mut()
            .expect("config payload object")
            .insert("local_override".to_owned(), value);
    }
    if let Some(value) = eden_cap {
        payload
            .as_object_mut()
            .expect("config payload object")
            .insert("eden_host_cap".to_owned(), value);
    }
    if let Some(value) = eden_mount_root {
        payload
            .as_object_mut()
            .expect("config payload object")
            .insert("eden_mount_root".to_owned(), value);
    }
    if let Some(value) = eden_in_image_mounts {
        payload
            .as_object_mut()
            .expect("config payload object")
            .insert("eden_in_image_mounts".to_owned(), value);
    }
    if let Some(value) = eden_mount_protocol {
        payload
            .as_object_mut()
            .expect("config payload object")
            .insert("eden_mount_protocol".to_owned(), value);
    }
    if let Some(value) = eden_hand_unit_patterns {
        payload
            .as_object_mut()
            .expect("config payload object")
            .insert("eden_hand_unit_patterns".to_owned(), value);
    }
    if let Some(value) = eden_probe_slice {
        payload
            .as_object_mut()
            .expect("config payload object")
            .insert("eden_probe_slice".to_owned(), value);
    }
    if let Some(value) = build_cache_root {
        payload
            .as_object_mut()
            .expect("config payload object")
            .insert("build_cache_root".to_owned(), value);
    }
    if let Some(value) = kache {
        payload
            .as_object_mut()
            .expect("config payload object")
            .insert("kache".to_owned(), value);
    }
    if let Some(value) = kache_store {
        payload
            .as_object_mut()
            .expect("config payload object")
            .insert("kache_store".to_owned(), value);
    }
    if let Some(value) = kache_daemon_unit {
        payload
            .as_object_mut()
            .expect("config payload object")
            .insert("kache_daemon_unit".to_owned(), value);
    }
    if let Some(value) = validate_root {
        payload
            .as_object_mut()
            .expect("config payload object")
            .insert("validate_root".to_owned(), value);
    }
    if let Some(refusal) = reservation_writer_refusal(
        payload
            .get("reservation_image")
            .is_some_and(Value::is_object),
        &control,
    ) {
        return Err(refusal);
    }
    Ok((payload, config_sha256))
}

/// One declared SSH path field (#1940): absolute, no shell metacharacters.
fn ssh_path(value: &Value, label: &str) -> Result<String> {
    let text = as_str(value, label)?;
    const FORBIDDEN: &[char] = &[
        ' ', '\t', '\r', '\n', '\0', '"', '\'', '`', '$', '\\', ';', '|', '&', '<', '>', '(', ')',
        '{', '}', '[', ']', '!', '#', '~', '*', '?',
    ];
    if !text.starts_with('/') || text.chars().any(|c| FORBIDDEN.contains(&c)) {
        return Err(format!(
            "{label} must be one absolute path with no spaces or shell metacharacters"
        ));
    }
    Ok(text.to_string())
}

fn parse_remote_ssh_commands(raw: &Map<String, Value>) -> Result<Vec<Value>> {
    let Some(value) = raw.get("remote_ssh_commands") else {
        return Ok(Vec::new());
    };
    let map = value
        .as_object()
        .ok_or("configuration.remote_ssh_commands must be a mapping")?;
    let mut remotes: Vec<&String> = map.keys().collect();
    remotes.sort();
    let mut result = Vec::new();
    for remote in remotes {
        validate_remote(remote)?;
        let label = format!("configuration.remote_ssh_commands.{remote}");
        let entry = map[remote]
            .as_object()
            .ok_or_else(|| format!("{label} must be a mapping"))?;
        for key in entry.keys() {
            if !matches!(
                key.as_str(),
                "identity_file" | "identity_agent" | "proxy_command"
            ) {
                return Err(format!("{label} has unknown field {key}"));
            }
        }
        let identity_file = match entry.get("identity_file") {
            None | Some(Value::Null) => None,
            Some(value) => Some(ssh_path(value, &format!("{label}.identity_file"))?),
        };
        let identity_agent = match entry.get("identity_agent") {
            None | Some(Value::Null) => None,
            Some(value) => {
                let agent = as_str(value, &format!("{label}.identity_agent"))?;
                if agent == "none" {
                    Some("none".to_string())
                } else {
                    Some(ssh_path(value, &format!("{label}.identity_agent"))?)
                }
            }
        };
        let proxy_command = match entry.get("proxy_command") {
            None | Some(Value::Null) => None,
            Some(value) => {
                let proxy = as_str(value, &format!("{label}.proxy_command"))?;
                // Python's str.strip also strips \x1c-\x1f; match it.
                let blank = proxy
                    .chars()
                    .all(|c| c.is_whitespace() || matches!(c, '\u{1c}'..='\u{1f}'));
                if blank || proxy.chars().any(|c| matches!(c, '\r' | '\n' | '\0')) {
                    return Err(format!(
                        "{label}.proxy_command must be one non-empty command with no newline"
                    ));
                }
                Some(proxy.to_string())
            }
        };
        if identity_file.is_none() && identity_agent.is_none() && proxy_command.is_none() {
            return Err(format!("{label} must set at least one SSH field"));
        }
        result.push(json!({
            "remote": remote,
            "identity_file": identity_file,
            "identity_agent": identity_agent,
            "proxy_command": proxy_command,
        }));
    }
    Ok(result)
}

/// shlex-style quoting for one GIT_SSH_COMMAND token (#1940).
pub(crate) fn ssh_quote(token: &str) -> String {
    if !token.is_empty()
        && token.chars().all(|c| {
            c.is_ascii_alphanumeric()
                || matches!(c, '_' | '@' | '%' | '+' | '=' | ':' | ',' | '.' | '/' | '-')
        })
    {
        return token.to_string();
    }
    format!("'{}'", token.replace('\'', "'\\''"))
}

/// The GIT_SSH_COMMAND for one remote from normalized entries (#1940).
pub(crate) fn remote_ssh_command_for(entries: &[Value], remote: &str) -> Option<String> {
    for entry in entries {
        if entry.get("remote").and_then(Value::as_str) != Some(remote) {
            continue;
        }
        let mut tokens = vec!["ssh".to_string()];
        if let Some(file) = entry.get("identity_file").and_then(Value::as_str) {
            tokens.push("-i".to_string());
            tokens.push(file.to_string());
        }
        if let Some(agent) = entry.get("identity_agent").and_then(Value::as_str) {
            tokens.push("-o".to_string());
            tokens.push(format!("IdentityAgent={agent}"));
        }
        if let Some(proxy) = entry.get("proxy_command").and_then(Value::as_str) {
            tokens.push("-o".to_string());
            tokens.push(format!("ProxyCommand={proxy}"));
        }
        return Some(
            tokens
                .iter()
                .map(|token| ssh_quote(token))
                .collect::<Vec<_>>()
                .join(" "),
        );
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validated_home_shared_default_matches_the_sandbox_default() {
        // The validated-configuration copy and the box's own default must
        // not drift (show-config reads only the latter).
        let settings = sandbox_settings(&Map::new()).expect("defaults");
        assert_eq!(
            settings["home_shared"],
            json!(crate::sandbox_state::SandboxSettings::default().home_shared)
        );
        let shared = settings["home_shared"].as_array().expect("list");
        assert!(shared.iter().any(|v| v == ".gemini/antigravity-cli"));
        assert!(!shared.iter().any(|v| v == ".gemini"));
    }

    #[test]
    fn validate_root_must_be_absolute_and_outside_the_project() {
        let root = PathBuf::from("/tmp/wrkslots-test/project");
        assert_eq!(
            validate_validate_root(&json!("/tmp/wrkslots-test/scratch"), &root)
                .expect("outside validation root"),
            "/tmp/wrkslots-test/scratch"
        );
        assert!(validate_validate_root(&json!("scratch"), &root).is_err());
        assert!(
            validate_validate_root(&json!("/tmp/wrkslots-test/project/scratch"), &root).is_err()
        );
    }

    #[test]
    fn eden_mount_root_must_be_absolute_and_outside_the_project() {
        let root = PathBuf::from("/tmp/wrkslots-test/project");
        assert_eq!(
            validate_eden_mount_root(&json!("/tmp/wrkslots-test/eden-mounts"), &root, None)
                .expect("outside mount root"),
            "/tmp/wrkslots-test/eden-mounts"
        );
        assert!(validate_eden_mount_root(&json!("eden-mounts"), &root, None).is_err());
        assert!(
            validate_eden_mount_root(&json!("/tmp/wrkslots-test/project/mounts"), &root, None)
                .is_err()
        );
    }

    #[test]
    fn remote_ssh_command_quotes_every_token() {
        // #1940: each field reaches GIT_SSH_COMMAND as one quoted token.
        let entries = vec![json!({
            "remote": "origin",
            "identity_file": "/keys/ghe-key",
            "identity_agent": "none",
            "proxy_command": "ssh -W %h:%p jump.example.invalid",
        })];
        assert_eq!(
            remote_ssh_command_for(&entries, "origin").expect("command"),
            "ssh -i /keys/ghe-key -o IdentityAgent=none -o 'ProxyCommand=ssh -W %h:%p jump.example.invalid'"
        );
        assert_eq!(remote_ssh_command_for(&entries, "other"), None);
        assert_eq!(ssh_quote("a'b"), "'a'\\''b'");
        // Injection-shaped paths refuse at parse time.
        let mut raw = Map::new();
        raw.insert(
            "remote_ssh_commands".to_string(),
            json!({"origin": {"identity_file": "/keys/ghe;rm -rf /"}}),
        );
        assert!(parse_remote_ssh_commands(&raw).is_err());
        let mut raw = Map::new();
        raw.insert(
            "remote_ssh_commands".to_string(),
            json!({"origin": {"proxy_command": "ssh jump\nrm -rf /"}}),
        );
        assert!(parse_remote_ssh_commands(&raw).is_err());
        // Python str.strip parity: \x1c-\x1f alone is blank.
        let mut raw = Map::new();
        raw.insert(
            "remote_ssh_commands".to_string(),
            json!({"origin": {"proxy_command": "\u{1c}\u{1f}"}}),
        );
        assert!(parse_remote_ssh_commands(&raw).is_err());
    }

    #[test]
    fn public_remote_urls_are_classified_for_salvage() {
        for url in [
            "https://github.com/owner/repo",
            "https://github.com/owner/repo.git/",
            "http://github.com/owner/repo",
            "git@github.com:owner/repo.git",
            "ssh://git@github.com/owner/repo",
            "ssh://git@github.com:22/owner/repo.git",
            "HTTPS://GitHub.COM/owner/repo",
            "git+ssh://git@github.com/owner/repo",
            "ssh+git://git@github.com/owner/repo",
            "ssh://git@ssh.github.com:443/owner/repo",
            "https://www.github.com/owner/repo",
            "https://a@b@github.com/owner/repo",
        ] {
            assert!(is_public_remote_url(url), "{url}");
            assert!(validate_salvage_remote(url).is_ok(), "{url}");
        }
        for url in [
            "https://example.invalid/owner/repo",
            "https://github.com.example.invalid/owner/repo",
            "/private/mirror/repo.git",
            "file:///private/mirror/repo.git",
            "git@example.invalid:owner/repo",
        ] {
            assert!(!is_public_remote_url(url), "{url}");
            assert!(validate_salvage_remote(url).is_ok(), "{url}");
        }
        // One repository, every transport spelling, one normalized form.
        for url in [
            "https://github.com/Owner/Repo",
            "https://github.com/Owner/Repo.git/",
            "git@github.com:Owner/Repo.git",
            "ssh://git@ssh.github.com:443/Owner/Repo",
            "git+ssh://git@github.com/Owner/Repo",
            "https://a@b@github.com/Owner/Repo",
        ] {
            assert_eq!(
                normalize_repository_url(url),
                "repo://github.com/Owner/Repo",
                "{url}"
            );
        }
        assert_eq!(
            normalize_repository_url("gh:owner/repo"),
            "alias:gh:owner/repo"
        );
        assert_eq!(
            normalize_repository_url("/private/mirror/repo.git"),
            "local:/private/mirror/repo.git"
        );
        // Shared with the Python spelling table.
        for (url, normalized, is_public) in [
            (
                "https://github.com./owner/repo",
                "repo://github.com/owner/repo",
                true,
            ),
            ("/path/x://y", "local:/path/x://y", false),
            ("a/b@c:d", "local:a/b@c:d", false),
            ("a@b@github.com:o/r", "repo://github.com/o/r", true),
        ] {
            assert_eq!(normalize_repository_url(url), normalized, "{url}");
            assert_eq!(is_public_remote_url(url), is_public, "{url}");
        }
    }

    #[test]
    fn forge_listings_are_named_for_a_warning() {
        assert_eq!(
            public_forge_host("https://gitlab.com/owner/repo"),
            Some("gitlab.com".to_owned())
        );
        assert_eq!(
            public_forge_host("https://ci.codeberg.org/owner/repo"),
            Some("ci.codeberg.org".to_owned())
        );
        assert_eq!(
            public_forge_host("https://example.invalid/owner/repo"),
            None
        );
        // Validating twice stays loadable (the warning itself dedupes).
        assert!(validate_salvage_remote("https://bitbucket.org/owner/repo").is_ok());
        assert!(validate_salvage_remote("https://bitbucket.org/owner/repo").is_ok());
    }

    #[test]
    fn eden_hand_patterns_and_probe_slice_validate() {
        assert_eq!(
            validate_eden_hand_unit_patterns(&json!(["hand-eden-{slot}.service"]))
                .expect("one pattern"),
            ["hand-eden-{slot}.service"]
        );
        assert!(validate_eden_hand_unit_patterns(&json!(["a-{slot}-{slot}.service"])).is_err());
        assert!(validate_eden_hand_unit_patterns(&json!(["bad name-{slot}.service"])).is_err());
        assert!(validate_eden_hand_unit_patterns(&json!([
            "a-{slot}.service",
            "b-{slot}.service",
            "c-{slot}.service",
            "d-{slot}.service",
            "e-{slot}.service"
        ]))
        .is_err());
        assert_eq!(
            validate_eden_hand_unit_patterns(&json!([
                "a-{slot}.service",
                "b-{slot}.service",
                "c-{slot}.service",
                "d-{slot}.service"
            ]))
            .expect("exactly four patterns")
            .len(),
            4
        );
        assert_eq!(
            validate_eden_probe_slice(&json!("app.slice")).expect("slice"),
            "app.slice"
        );
        assert!(validate_eden_probe_slice(&json!("not-a-slice")).is_err());
    }

    #[test]
    fn cache_globs_stay_literal_first() {
        assert_eq!(validate_cache_glob("target/**").expect("glob"), "target/**");
        assert!(validate_cache_glob("*/x").is_err());
        assert!(validate_cache_glob(".git/x").is_err());
    }

    #[test]
    fn hook_entries_and_selection_mirror_python() {
        let value = json!([
            "everywhere",
            {"command": "agent-only", "slot_types": ["agent"]},
            {"command": "both", "slot_types": ["validate", "agent"]},
            {"command": "plain-mapping"},
        ]);
        let (commands, selections) =
            post_provision_hook_entries(&value, "configuration.post_provision_hooks")
                .expect("entries");
        assert_eq!(
            commands,
            ["everywhere", "agent-only", "both", "plain-mapping"]
        );
        assert_eq!(
            selections,
            [
                None,
                Some(vec!["agent".to_owned()]),
                Some(vec!["validate".to_owned(), "agent".to_owned()]),
                None,
            ]
        );
        let config = json!({
            "post_provision_hooks": commands,
            "post_provision_hook_slot_types": selections,
        });
        assert_eq!(
            post_provision_hooks_for(&config, "validate"),
            ["everywhere", "both", "plain-mapping"]
        );
        let invalid = json!([{"command": "true", "slot_types": ["agnet"]}]);
        let error = post_provision_hook_entries(&invalid, "configuration.post_provision_hooks")
            .expect_err("unknown type");
        assert!(error.contains("unknown slot type 'agnet'"), "{error}");
    }
    #[test]
    fn home_falls_back_to_the_password_database_when_unset() {
        let passwd = "root:x:0:0::/root:/bin/sh\nperson:x:1000:1000::/home/person:/bin/bash\n";
        assert_eq!(
            passwd_home(passwd, 1000),
            Some(PathBuf::from("/home/person"))
        );
        assert_eq!(passwd_home(passwd, 4242), None);
        assert_eq!(
            home_from(None, passwd_home(passwd, 1000)),
            Some(PathBuf::from("/home/person"))
        );
        assert_eq!(
            home_from(Some("/elsewhere".into()), passwd_home(passwd, 1000)),
            Some(PathBuf::from("/elsewhere"))
        );
        assert_eq!(
            home_from(Some("".into()), passwd_home(passwd, 1000)),
            Some(PathBuf::from("/home/person"))
        );
        assert_eq!(
            home_from(Some("relative".into()), passwd_home(passwd, 1000)),
            Some(PathBuf::from("/home/person"))
        );
        // The guard the empty path used to bypass: a root containing
        // the real home refuses.
        let root = PathBuf::from("/tmp/wrkslots-test/project");
        assert!(validate_validate_root_guarded(
            &json!("/home"),
            &root,
            &[PathBuf::from("/home/person")],
            None,
        )
        .is_err());
    }

    #[test]
    fn reservation_resolve_follows_dangling_symlinks_like_python() {
        // #2814 review: Python Path.resolve follows a dangling link
        // into the slots directory and refuses; canonicalize of the
        // existing prefix alone kept the link's own spelling.
        let dir = std::env::temp_dir().join(format!(
            "wrkslots-reservation-resolve-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("slots")).unwrap();
        let base = dir.canonicalize().unwrap();
        let link =
            |target: &str, name: &str| std::os::unix::fs::symlink(target, dir.join(name)).unwrap();
        link("slots/img", "res.img"); // dangling final link
        link("slots/gone", "mid"); // dangling intermediate
        link("res.img", "chain.img"); // through another dangling link
        link("slots/sub", "deep");
        link("loop-b", "loop-a");
        link("loop-a", "loop-b");
        link("slots", "a");
        link("../a", "slots/b"); // returns through the completed `a`
        link("loop-sub-b/sub", "loop-sub-a");
        link("loop-sub-a", "loop-sub-b");
        assert_eq!(
            resolve_existing_prefix(&dir.join("res.img")),
            base.join("slots/img")
        );
        assert_eq!(
            resolve_existing_prefix(&dir.join("mid/x.img")),
            base.join("slots/gone/x.img")
        );
        assert_eq!(
            resolve_existing_prefix(&dir.join("chain.img")),
            base.join("slots/img")
        );
        // A `..` after a link leaves the link's target, as in Python.
        assert_eq!(
            resolve_existing_prefix(&dir.join("deep/../x.img")),
            base.join("slots/x.img")
        );
        assert_eq!(
            resolve_existing_prefix(&dir.join("missing/../x.img")),
            base.join("x.img")
        );
        // Revisiting a link completed earlier in the same path is
        // not a loop (#2814 review): `a/b/img` has no `..` of its
        // own, yet `b` returns through `a`, and Python resolves
        // it inside the slots directory. A path-lifetime `seen`
        // set kept `a`'s spelling and accepted it.
        assert_eq!(
            resolve_existing_prefix(&dir.join("a/b/img")),
            base.join("slots/img")
        );
        assert_eq!(
            resolve_existing_prefix(&dir.join("a/b/b/img")),
            base.join("slots/img")
        );
        // Loop expectations checked against Python `Path.resolve`:
        // only a link still unresolved in its own chase is a loop,
        // left spelled as the link with the rest resolved past it,
        // and that outcome is what a later revisit reuses.
        assert_eq!(
            resolve_existing_prefix(&dir.join("loop-a")),
            base.join("loop-a")
        );
        assert_eq!(
            resolve_existing_prefix(&dir.join("loop-a/x.img")),
            base.join("loop-a/x.img")
        );
        assert_eq!(
            resolve_existing_prefix(&dir.join("loop-sub-a")),
            base.join("loop-sub-a/sub")
        );
        assert_eq!(
            resolve_existing_prefix(&dir.join("loop-sub-a/../../loop-sub-a/x.img")),
            base.join("loop-sub-a/sub/x.img")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reservation_records_extra_top_level_key_is_malformed() {
        // #2814 review: {"binds":{},"extra":1} refused in Python
        // but read as no records here, so a Rust writer proceeded.
        let dir = std::env::temp_dir().join(format!(
            "wrkslots-reservation-records-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("reservations/bind-records.json");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "{\"binds\": {}}").unwrap();
        assert_eq!(reservation_records_detail(&dir), None);
        for text in [
            "{\"binds\": {}, \"extra\": 1}",
            "{\"binds\": {\"lane-a\": {\"subvolume\": \"lane-a\"}}, \"extra\": 1}",
            "{\"extra\": 1}",
        ] {
            std::fs::write(&path, text).unwrap();
            let detail = reservation_records_detail(&dir).expect(text);
            assert!(detail.contains("malformed"), "{text}: {detail}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_standing_disk_pool_file_refuses_writers_unparsed() {
        // #3485: pool rows live wherever control_dir says, so the
        // project-control checks above can't see them. Presence
        // alone gates the writer, malformed included, and only a
        // provably absent path is absence.
        let home = PathBuf::from("/srv/home");
        assert_eq!(
            disk_pool_path(None, Some(home.clone())),
            Some(home.join(".local/etc/host-limits/disk-pools.toml"))
        );
        assert_eq!(
            disk_pool_path(Some(std::ffi::OsString::new()), Some(home.clone())),
            Some(home.join(".local/etc/host-limits/disk-pools.toml"))
        );
        assert_eq!(
            disk_pool_path(Some(std::ffi::OsString::from("~/pools.toml")), Some(home)),
            Some(PathBuf::from("/srv/home/pools.toml"))
        );
        assert_eq!(
            disk_pool_path(Some(std::ffi::OsString::from("/srv/pools.toml")), None),
            Some(PathBuf::from("/srv/pools.toml"))
        );
        assert_eq!(disk_pool_path(None, None), None);
        assert!(disk_pool_file_detail_at(None).is_some());

        let dir = std::env::temp_dir().join(format!("wrkslots-disk-pools-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("disk-pools.toml");
        assert_eq!(disk_pool_file_detail_at(Some(&path)), None);
        std::fs::write(&path, "this is not a pool file").unwrap();
        let detail = disk_pool_file_detail_at(Some(&path)).expect("standing file");
        assert!(detail.contains("does not parse"), "{detail}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
