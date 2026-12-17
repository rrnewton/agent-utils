//! `ACTIVE.<machine>.json` validation parity: read one active-slot shard.
//!
//! Reproduces the existing shard loader's reference mode (no repository
//! existence checks) for a fixture root: strict JSON reading with symlink
//! refusal, exact keys, record identity/handoff/checkout/task-scope/import
//! sub-formats, cross-record uniqueness, and stored-path authority against
//! the validated configuration. Read-only; it never inspects live
//! processes, Git registrations, or checkout existence, so `status`-style
//! liveness and repository diagnoses remain with the existing CLI.

use std::path::{Path, PathBuf};

use serde_json::{json, Map, Value};

use crate::config_validate::{
    ensure_no_symlink_components, normpath, refuse_symlink, validate_full_ref, validate_layout,
    validate_name, validate_remote,
};
use crate::schema::{
    ACTIVE_RECORD_OPTIONAL, ACTIVE_RECORD_REQUIRED, CHECKOUT_OPTIONAL, CHECKOUT_REQUIRED,
    HANDOFF_OPTIONAL, HANDOFF_REQUIRED, IDENTITY_OPTIONAL, IDENTITY_REQUIRED,
    IMPORT_SOURCE_REQUIRED, TASK_SCOPE_REQUIRED,
};

type Result<T> = std::result::Result<T, String>;

const SCHEMA: i64 = 2;
const HISTORICAL_STATUSES: [&str; 4] = [
    "active",
    "lease-quarantined",
    "owner-lease-revoked",
    "release-requested",
];
const TASK_NOT_RECORDED: &str = "no task recorded in worktree-state.json";
const PURPOSE_NOT_RECORDED: &str = "no purpose recorded in worktree-state.json";

#[derive(Clone)]
pub(crate) struct Cfg {
    pub(crate) root: PathBuf,
    pub(crate) worktrees: PathBuf,
    pub(crate) control: PathBuf,
    pub(crate) layout: String,
    pub(crate) default_remote: String,
    pub(crate) default_landed_ref: String,
    /// The selected local machine; event appends may only target it (#876).
    pub(crate) machine: String,
    pub(crate) harness_repo: Option<String>,
    /// Per-slot build cache root base (#2946); None derives at use.
    pub(crate) build_cache_root: Option<PathBuf>,
    /// Configured Eden mount root (#1730); None derives the default.
    pub(crate) eden_mount_root: Option<PathBuf>,
    /// Mount Eden checkouts inside the worktrees image (#2975).
    pub(crate) eden_in_image_mounts: bool,
    /// Configured validation root (#2698); None means the legacy
    /// `<managed worktrees root>/validate`.
    pub(crate) validate_root: Option<PathBuf>,
    /// In-image Eden backing root `<mount>/.eden-backing` (#2102), when
    /// the worktrees-image configuration names backing repositories.
    pub(crate) eden_backing_root: Option<PathBuf>,
    /// The configured in-image Eden backing locations (#2102):
    /// `eden_backing_root` joined with each configured suffix.
    pub(crate) eden_backing_paths: Vec<PathBuf>,
    /// Extra validation exclusion guard parents, after the built-in root.
    pub(crate) validation_exclusion_roots: Vec<PathBuf>,
    /// Declared per-remote SSH settings (#1940), from the config payload.
    pub(crate) remote_ssh_commands: Vec<Value>,
    /// SHA-256 of the configuration bytes this `Cfg` was loaded from,
    /// host override included (#2000, #3081): the Rust mirror of
    /// the Python registry identity's `config_sha256`, so a mutation-lock re-check can gate on the
    /// whole configuration, not only the fields this struct carries.
    /// Empty for fixture configurations built by hand in tests.
    pub(crate) config_sha256: String,
    /// Validated `worktrees_image` object applying on this host (#2705).
    pub(crate) worktrees_image: Option<Value>,
    /// Live image state, or `disabled`, mirroring Python `Config`.
    pub(crate) worktrees_image_state: String,
}

impl Cfg {
    /// One slot's buck-out root on scratch (#2973): beside cargo.
    pub(crate) fn slot_buck_out_root(&self, slot: &str) -> Option<PathBuf> {
        self.slot_build_cache_root(slot)
            .map(|root| root.join("buck-out"))
    }

    /// This project's directory name under a build cache base (#2946),
    /// mirroring Python `_build_cache_project_slug`.
    fn build_cache_project_slug(&self) -> String {
        use sha2::{Digest, Sha256};
        let digest = format!(
            "{:x}",
            Sha256::digest(self.root.to_string_lossy().as_bytes())
        );
        let name = self
            .root
            .file_name()
            .map(|value| value.to_string_lossy().into_owned())
            .unwrap_or_default();
        format!("{name}-{}", &digest[..8])
    }

    /// One slot's build cache root, derived from the slot name
    /// (#2946): `<base>/<project-slug>/<slot>/`, mirroring Python
    /// `_slot_build_cache_root`. None when the feature is off.
    pub(crate) fn slot_build_cache_root(&self, slot: &str) -> Option<PathBuf> {
        Some(
            self.build_cache_base()?
                .join(self.build_cache_project_slug())
                .join(slot),
        )
    }

    /// Base for per-slot build cache roots, mirroring Python
    /// `_build_cache_base`. None when the feature is off.
    pub(crate) fn build_cache_base(&self) -> Option<PathBuf> {
        // "none" is the explicit rollback switch (#2946).
        if self.build_cache_root.as_deref() == Some(Path::new("none")) {
            return None;
        }
        let base = match &self.build_cache_root {
            Some(root) => root.clone(),
            None => match std::env::var_os("WRKSLOTS_BUILD_CACHE_ROOT") {
                Some(value) if value == "none" => return None,
                Some(value) if !value.is_empty() => {
                    let path = PathBuf::from(value);
                    // A box exports the per-slot root itself, while a
                    // host caller sets the documented base; this
                    // project's slug as the parent tells them apart,
                    // as Python `_build_cache_base` explains. The
                    // configured key is always a base.
                    let slug = self.build_cache_project_slug();
                    if path
                        .parent()
                        .and_then(Path::file_name)
                        .is_some_and(|name| name == std::ffi::OsStr::new(&slug))
                    {
                        path.parent()
                            .and_then(Path::parent)
                            .map(Path::to_path_buf)
                            .unwrap_or(path)
                    } else {
                        path
                    }
                }
                _ => {
                    let home = std::env::var_os("HOME")?;
                    let scratch = PathBuf::from(home).join("agent_scratch");
                    if !scratch.is_dir() {
                        return None;
                    }
                    scratch.join("targets")
                }
            },
        };
        Some(base)
    }

    /// The GIT_SSH_COMMAND for `remote`, or None when none is declared.
    pub(crate) fn ssh_command(&self, remote: &str) -> Option<String> {
        crate::config_validate::remote_ssh_command_for(&self.remote_ssh_commands, remote)
    }

    /// Doctor rows for declared SSH settings: paths, never contents.
    pub(crate) fn ssh_doctor_rows(&self) -> Vec<Value> {
        self.remote_ssh_commands
            .iter()
            .map(|entry| {
                json!({
                    "remote": entry.get("remote").cloned().unwrap_or(Value::Null),
                    "identity_file": entry.get("identity_file").cloned().unwrap_or(Value::Null),
                    "identity_agent": entry.get("identity_agent").cloned().unwrap_or(Value::Null),
                    "proxy_command": if entry.get("proxy_command").is_some_and(|v| !v.is_null()) {
                        json!("set")
                    } else {
                        Value::Null
                    },
                })
            })
            .collect()
    }
}

struct BuildCacheAdmission {
    new_step_floor_bytes: i64,
    pause_floor_bytes: i64,
    hard_stop_floor_bytes: i64,
    agent_reservation_bytes: i64,
    validate_reservation_bytes: i64,
}

/// The admission section of a configuration payload, checked again
/// here rather than trusted. Callers are supposed to pass the payload
/// `load_config_with_sha` validated, but a missing or malformed floor
/// must refuse, never default to zero and admit everything.
fn build_cache_admission(config: &Value) -> Result<Option<BuildCacheAdmission>> {
    let Some(value) = config.get("build_cache_admission") else {
        return Ok(None);
    };
    let invalid = || {
        "configuration.build_cache_admission in the loaded configuration is not the \
         validated marginal-only section (semantics plus five positive byte values, \
         hard-stop < pause < new-step); refusing rather than treating a missing or \
         malformed floor as zero"
            .to_owned()
    };
    let Some(section) = value.as_object() else {
        return Err(invalid());
    };
    const KEYS: [&str; 6] = [
        "semantics",
        "new_step_floor_bytes",
        "pause_floor_bytes",
        "hard_stop_floor_bytes",
        "agent_reservation_bytes",
        "validate_reservation_bytes",
    ];
    if section.len() != KEYS.len()
        || !KEYS.iter().all(|key| section.contains_key(*key))
        || section.get("semantics").and_then(Value::as_str) != Some("marginal-only")
    {
        return Err(invalid());
    }
    let number = |key: &str| -> Result<i64> {
        section
            .get(key)
            .and_then(Value::as_i64)
            .filter(|value| *value >= 1)
            .ok_or_else(invalid)
    };
    let admission = BuildCacheAdmission {
        new_step_floor_bytes: number("new_step_floor_bytes")?,
        pause_floor_bytes: number("pause_floor_bytes")?,
        hard_stop_floor_bytes: number("hard_stop_floor_bytes")?,
        agent_reservation_bytes: number("agent_reservation_bytes")?,
        validate_reservation_bytes: number("validate_reservation_bytes")?,
    };
    if !(admission.hard_stop_floor_bytes < admission.pause_floor_bytes
        && admission.pause_floor_bytes < admission.new_step_floor_bytes)
    {
        return Err(invalid());
    }
    Ok(Some(admission))
}

/// Which configured line free space sits under. The lines are strict
/// below-threshold states, so free space exactly on a line reports the
/// state above it; admission still needs the whole reservation on top.
fn build_cache_disk_state(admission: &BuildCacheAdmission, free: i64) -> &'static str {
    if free < admission.hard_stop_floor_bytes {
        "hard-stop"
    } else if free < admission.pause_floor_bytes {
        "pause"
    } else if free < admission.new_step_floor_bytes {
        "no-new-step"
    } else {
        "healthy"
    }
}

/// Does one whole reservation fit above the new-step floor? Equality
/// fits, because the floor is what must remain afterwards.
fn build_cache_reservation_fits(floor: i64, reservation: i64, free: i64) -> bool {
    // Both values can approach i64::MAX, so the sum stays exact.
    free as i128 >= floor as i128 + reservation as i128
}

/// The linked-cache filesystem against its configured lines,
/// mirroring Python `_build_cache_disk_status`. `healthy` only means
/// free space hasn't crossed the new-step floor. Pause and hard-stop
/// are configured lines reported here and nothing more in this slice:
/// no monitor enforces them, and a crossing never pauses, stops, or
/// signals a build on its own.
pub(crate) fn build_cache_disk_status(cfg: &Cfg, config: &Value) -> Result<Value> {
    let Some(admission) = build_cache_admission(config)? else {
        return Ok(json!({
            "free_bytes": Value::Null,
            "state": "unconfigured",
            "path": Value::Null,
            "new_step_floor_bytes": Value::Null,
            "pause_floor_bytes": Value::Null,
            "hard_stop_floor_bytes": Value::Null,
            "agent_reservation_bytes": Value::Null,
            "validate_reservation_bytes": Value::Null,
        }));
    };
    let base = cfg.build_cache_base();
    let (free, state) = match &base {
        None => (None, "unavailable"),
        Some(base) => {
            let anchor = base
                .ancestors()
                .find(|ancestor| ancestor.exists())
                .unwrap_or(base);
            let stat = rustix::fs::statvfs(anchor).map_err(|error| {
                format!("cannot measure free space on {}: {error}", anchor.display())
            })?;
            let free = (stat.f_bavail * stat.f_frsize) as i64;
            let state = build_cache_disk_state(&admission, free);
            (Some(free), state)
        }
    };
    Ok(json!({
        "free_bytes": free,
        "state": state,
        "path": base.map(|path| path.to_string_lossy().into_owned()),
        "new_step_floor_bytes": admission.new_step_floor_bytes,
        "pause_floor_bytes": admission.pause_floor_bytes,
        "hard_stop_floor_bytes": admission.hard_stop_floor_bytes,
        "agent_reservation_bytes": admission.agent_reservation_bytes,
        "validate_reservation_bytes": admission.validate_reservation_bytes,
    }))
}

/// Refuse a new slot whose linked cache doesn't fit above the floor,
/// mirroring Python `_assert_build_cache_admission`, including why
/// this judges the marginal slot rather than an aggregate ledger. It
/// reserves nothing across concurrent admissions, so a filesystem
/// quota remains the only hard aggregate bound.
/// Missing-root admission at `run` stays Python-only, since `run`
/// itself is; this edition's shell-command only prints that line.
pub(crate) fn assert_build_cache_admission(
    cfg: &Cfg,
    config: &Value,
    slot_type: &str,
) -> Result<()> {
    let Some(admission) = build_cache_admission(config)? else {
        return Ok(());
    };
    let status = build_cache_disk_status(cfg, config)?;
    let Some(base) = status.get("path").and_then(Value::as_str) else {
        return Err(
            "build cache admission is configured, but no linked build cache root can be derived (WRKSLOTS_BUILD_CACHE_ROOT=none, or no configured root and no ~/agent_scratch); refusing rather than admitting a slot without the check"
                .to_owned(),
        );
    };
    let free = status
        .get("free_bytes")
        .and_then(Value::as_i64)
        .ok_or_else(|| {
            "build cache admission couldn't measure the cache filesystem; refusing \
             rather than treating its free space as zero or ample"
                .to_owned()
        })?;
    let reservation = match slot_type {
        "validate" => admission.validate_reservation_bytes,
        "agent" => admission.agent_reservation_bytes,
        _ => return Err("slot type must be one of agent, validate".to_owned()),
    };
    let floor = admission.new_step_floor_bytes;
    if build_cache_reservation_fits(floor, reservation, free) {
        return Ok(());
    }
    // Both values can approach i64::MAX, so the sum stays exact.
    let needed = floor as i128 + reservation as i128;
    let state = status
        .get("state")
        .and_then(Value::as_str)
        .ok_or_else(|| "build cache admission produced no disk state".to_owned())?;
    Err(format!(
        "build cache admission refuses a new {slot_type} slot: the linked build cache reservation of {reservation} bytes at {base} doesn't fit above the new-step floor of {floor} bytes with {free} bytes free (state {state}; it needs at least {needed} bytes free). Active slots, builds and caches are untouched; free cache space or wait, then retry. --override-disk-floor does not bypass build cache admission"
    ))
}

#[derive(Clone)]
pub(crate) struct Identity {
    pub(crate) pid: i64,
    pub(crate) start_ticks: i64,
    pub(crate) boot_id: String,
    host_id: String,
    pub(crate) cgroup_path: String,
    pub(crate) namespace_pid: Option<i64>,
    pub(crate) pidns_inode: Option<String>,
}

pub(crate) struct CheckoutRec {
    pub(crate) name: String,
    pub(crate) path: String,
    pub(crate) repository: String,
    pub(crate) remote: String,
    pub(crate) landed_ref: String,
    pub(crate) vcs: String,
    /// Keys a newer writer added, preserved via the record's raw copy (#1788).
    pub(crate) unknown_fields: Vec<String>,
}

pub(crate) struct ImportRec {
    pub(crate) row: Map<String, Value>,
}

pub(crate) struct ScopeRec {
    pub(crate) cgroup_path: String,
    pub(crate) boot_id: String,
    pub(crate) leader_pid: i64,
    pub(crate) leader_start_ticks: i64,
}

pub(crate) struct RecordRec {
    pub(crate) slot: String,
    pub(crate) agent: String,
    pub(crate) task: String,
    pub(crate) purpose: String,
    pub(crate) slot_type: String,
    pub(crate) machine: String,
    pub(crate) generation: i64,
    pub(crate) created_at: String,
    layout: Option<String>,
    owner: Option<Identity>,
    pub(crate) checkouts: Vec<CheckoutRec>,
    import_source: Option<ImportRec>,
    pub(crate) normalized: Value,
    /// Unknown keys at record, handoff and checkout level (#1788).
    pub(crate) unknown_fields: Vec<String>,
}

pub(crate) fn as_mapping<'a>(value: &'a Value, label: &str) -> Result<&'a Map<String, Value>> {
    value
        .as_object()
        .ok_or_else(|| format!("{label} must be a JSON object"))
}

pub(crate) fn as_list<'a>(value: &'a Value, label: &str) -> Result<&'a Vec<Value>> {
    value
        .as_array()
        .ok_or_else(|| format!("{label} must be a JSON array"))
}

pub(crate) fn as_str<'a>(value: &'a Value, label: &str) -> Result<&'a str> {
    value
        .as_str()
        .ok_or_else(|| format!("{label} must be a string"))
}

pub(crate) fn as_int(value: &Value, label: &str, minimum: i64) -> Result<i64> {
    let number = match value {
        Value::Number(number) => number
            .as_i64()
            .or_else(|| number.as_u64().and_then(|n| i64::try_from(n).ok())),
        _ => None,
    };
    match number {
        Some(number) if number >= minimum => Ok(number),
        _ => Err(format!("{label} must be an integer >= {minimum}")),
    }
}

/// A genuinely unsigned field (dev/ino/mount/fs id), unlike [`as_int`].
pub(crate) fn as_u64_int(value: &Value, label: &str, minimum: u64) -> Result<u64> {
    value
        .as_u64()
        .filter(|n| *n >= minimum)
        .ok_or_else(|| format!("{label} must be an integer >= {minimum}"))
}

pub(crate) fn exact_keys(
    raw: &Map<String, Value>,
    required: &[&str],
    optional: &[&str],
    label: &str,
) -> Result<()> {
    let missing: Vec<&str> = required
        .iter()
        .filter(|key| !raw.contains_key(**key))
        .copied()
        .collect();
    let mut unknown: Vec<&str> = raw
        .keys()
        .map(String::as_str)
        .filter(|key| !required.contains(key) && !optional.contains(key))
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

/// Like `exact_keys`, but unknown keys are collected, not refused (#1788).
/// Missing required keys still refuse as corruption. The caller keeps the
/// raw record, so collected keys survive any rewrite verbatim.
pub(crate) fn tolerant_keys(
    raw: &Map<String, Value>,
    required: &[&str],
    optional: &[&str],
    label: &str,
) -> Result<Vec<String>> {
    let missing: Vec<&str> = required
        .iter()
        .filter(|key| !raw.contains_key(**key))
        .copied()
        .collect();
    if !missing.is_empty() {
        return Err(format!(
            "{label} has invalid fields: missing {}",
            missing.join(", ")
        ));
    }
    let mut unknown: Vec<String> = raw
        .keys()
        .filter(|key| !required.contains(&key.as_str()) && !optional.contains(&key.as_str()))
        .cloned()
        .collect();
    unknown.sort();
    Ok(unknown)
}

/// The typed newer-writer refusal for acting on one slot (#1788).
pub(crate) fn assert_record_actable(record: &RecordRec, action: &str) -> Result<()> {
    if record.unknown_fields.is_empty() {
        return Ok(());
    }
    Err(format!(
        "NEWER WRITER: slot {} carries field(s) {} written by a newer wrkslots; \
         this build cannot enforce them, so {action} of slot {} refuses. Upgrade \
         wrkslots to act on this slot; read-only commands over other slots are unaffected",
        record.slot,
        record.unknown_fields.join(", "),
        record.slot
    ))
}

pub(crate) fn parse_timestamp(value: &str, label: &str) -> Result<()> {
    if crate::schema::parse_timestamp(value, label).is_ok() {
        return Ok(());
    }
    if is_naive_iso(value) {
        Err(format!("timestamp in {label} must include a time zone"))
    } else {
        Err(format!("invalid timestamp in {label}: {value:?}"))
    }
}

fn is_naive_iso(value: &str) -> bool {
    chrono::NaiveDate::parse_from_str(value, "%Y-%m-%d").is_ok()
        || [
            "%Y-%m-%dT%H:%M:%S%.f",
            "%Y-%m-%d %H:%M:%S%.f",
            "%Y-%m-%dT%H:%M",
            "%Y-%m-%d %H:%M",
        ]
        .iter()
        .any(|format| chrono::NaiveDateTime::parse_from_str(value, format).is_ok())
}

pub(crate) fn is_sha(value: &str) -> bool {
    value.len() == 40
        && value
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

pub(crate) fn is_digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

pub(crate) fn validate_ref(value: &str, label: &str) -> Result<()> {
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

pub(crate) fn identity_to_obj(identity: &Option<Identity>) -> Value {
    match identity {
        None => Value::Null,
        Some(identity) => {
            let mut value = serde_json::json!({
                "pid": identity.pid,
                "start_ticks": identity.start_ticks,
                "boot_id": identity.boot_id,
                "host_id": identity.host_id,
                "cgroup_path": identity.cgroup_path,
            });
            if let Some(namespace_pid) = identity.namespace_pid {
                value["namespace_pid"] = serde_json::json!(namespace_pid);
            }
            if let Some(pidns_inode) = &identity.pidns_inode {
                value["pidns_inode"] = serde_json::json!(pidns_inode);
            }
            value
        }
    }
}

pub(crate) fn identity_from_obj(value: &Value, label: &str) -> Result<Option<Identity>> {
    if value.is_null() {
        return Ok(None);
    }
    let raw = as_mapping(value, label)?;
    exact_keys(raw, IDENTITY_REQUIRED, IDENTITY_OPTIONAL, label)?;
    let identity = Identity {
        pid: as_int(&raw["pid"], &format!("{label}.pid"), 1)?,
        start_ticks: as_int(&raw["start_ticks"], &format!("{label}.start_ticks"), 1)?,
        boot_id: as_str(&raw["boot_id"], &format!("{label}.boot_id"))?.to_owned(),
        host_id: as_str(&raw["host_id"], &format!("{label}.host_id"))?.to_owned(),
        cgroup_path: as_str(&raw["cgroup_path"], &format!("{label}.cgroup_path"))?.to_owned(),
        namespace_pid: match raw.get("namespace_pid") {
            None => None,
            Some(value) => Some(as_int(value, &format!("{label}.namespace_pid"), 1)?),
        },
        pidns_inode: match raw.get("pidns_inode") {
            None => None,
            Some(value) => Some(as_str(value, &format!("{label}.pidns_inode"))?.to_owned()),
        },
    };
    if identity.boot_id.is_empty()
        || identity.host_id.is_empty()
        || !identity.cgroup_path.starts_with('/')
    {
        return Err(format!(
            "{label} has an invalid boot, machine, or cgroup identity"
        ));
    }
    Ok(Some(identity))
}

pub(crate) fn validate_ignored_summary(summary_value: &Value, label: &str) -> Result<()> {
    let summary_label = format!("{label}.ignored_summary");
    let summary = as_mapping(summary_value, &summary_label)?;
    exact_keys(
        summary,
        &[
            "count",
            "total_bytes",
            "dispositions",
            "manifest_sha256",
            "manifest",
        ],
        &[],
        &summary_label,
    )?;
    let count = as_int(&summary["count"], &format!("{summary_label}.count"), 0)?;
    as_int(
        &summary["total_bytes"],
        &format!("{summary_label}.total_bytes"),
        0,
    )?;
    let manifest_digest = as_str(
        &summary["manifest_sha256"],
        &format!("{summary_label}.manifest_sha256"),
    )?;
    if !is_digest(manifest_digest) {
        return Err(format!(
            "{summary_label}.manifest_sha256 holds an invalid sha256"
        ));
    }
    let dispositions = as_mapping(
        &summary["dispositions"],
        &format!("{summary_label}.dispositions"),
    )?;
    let mut total = 0i64;
    for (name, value) in dispositions {
        if name != "archived" && name != "discarded" {
            return Err(format!(
                "{summary_label}.dispositions holds an unknown disposition: {name:?}"
            ));
        }
        total += as_int(value, &format!("{summary_label}.dispositions.{name}"), 0)?;
    }
    if total != count {
        return Err(format!(
            "{summary_label}.dispositions do not add up to its count"
        ));
    }
    let manifest = as_mapping(&summary["manifest"], &format!("{summary_label}.manifest"))?;
    exact_keys(
        manifest,
        &["archive_root", "path", "bytes", "sha256"],
        &[],
        &format!("{summary_label}.manifest"),
    )?;
    as_str(
        &manifest["archive_root"],
        &format!("{summary_label}.manifest.archive_root"),
    )?;
    as_str(&manifest["path"], &format!("{summary_label}.manifest.path"))?;
    as_int(
        &manifest["bytes"],
        &format!("{summary_label}.manifest.bytes"),
        0,
    )?;
    let file_digest = as_str(
        &manifest["sha256"],
        &format!("{summary_label}.manifest.sha256"),
    )?;
    if !is_digest(file_digest) {
        return Err(format!(
            "{summary_label}.manifest.sha256 holds an invalid sha256"
        ));
    }
    Ok(())
}

fn handoff_from_obj(value: &Value, label: &str) -> Result<Vec<String>> {
    if value.is_null() {
        return Ok(Vec::new());
    }
    let raw = as_mapping(value, label)?;
    let mut unknown = tolerant_keys(raw, HANDOFF_REQUIRED, HANDOFF_OPTIONAL, label)?;
    if let Some(discarded) = raw.get("discarded_unaccounted") {
        for (index, item) in as_list(discarded, &format!("{label}.discarded_unaccounted"))?
            .iter()
            .enumerate()
        {
            let sha = as_str(item, &format!("{label}.discarded_unaccounted[{index}]"))?;
            if !is_sha(sha) {
                return Err(format!(
                    "{label}.discarded_unaccounted holds an invalid commit: {sha:?}"
                ));
            }
        }
    }
    let mut ignored_dispositions: Vec<&str> = Vec::new();
    if let Some(files) = raw.get("ignored_files") {
        for (index, item) in as_list(files, &format!("{label}.ignored_files"))?
            .iter()
            .enumerate()
        {
            let entry_label = format!("{label}.ignored_files[{index}]");
            let entry = as_mapping(item, &entry_label)?;
            exact_keys(
                entry,
                &["checkout", "path", "bytes", "sha256", "disposition"],
                &[],
                &entry_label,
            )?;
            as_str(&entry["checkout"], &format!("{entry_label}.checkout"))?;
            as_str(&entry["path"], &format!("{entry_label}.path"))?;
            as_int(&entry["bytes"], &format!("{entry_label}.bytes"), 0)?;
            let digest = as_str(&entry["sha256"], &format!("{entry_label}.sha256"))?;
            if !is_digest(digest) {
                return Err(format!("{entry_label} holds an invalid sha256: {digest:?}"));
            }
            let disposition = as_str(&entry["disposition"], &format!("{entry_label}.disposition"))?;
            if disposition != "archived" && disposition != "discarded" {
                return Err(format!(
                    "{entry_label} holds an unknown disposition: {disposition:?}"
                ));
            }
            ignored_dispositions.push(disposition);
        }
    }
    if !ignored_dispositions.is_empty()
        && ignored_dispositions
            .iter()
            .any(|item| *item != ignored_dispositions[0])
    {
        return Err(format!(
            "{label}.ignored_files mixes archived and discarded dispositions"
        ));
    }
    let mut archive_count = 0usize;
    if let Some(archives) = raw.get("ignored_archives") {
        for (index, item) in as_list(archives, &format!("{label}.ignored_archives"))?
            .iter()
            .enumerate()
        {
            let entry_label = format!("{label}.ignored_archives[{index}]");
            let entry = as_mapping(item, &entry_label)?;
            exact_keys(
                entry,
                &["checkout", "archive_root", "path", "bytes", "sha256"],
                &[],
                &entry_label,
            )?;
            as_str(&entry["checkout"], &format!("{entry_label}.checkout"))?;
            as_str(
                &entry["archive_root"],
                &format!("{entry_label}.archive_root"),
            )?;
            as_str(&entry["path"], &format!("{entry_label}.path"))?;
            as_int(&entry["bytes"], &format!("{entry_label}.bytes"), 0)?;
            let digest = as_str(&entry["sha256"], &format!("{entry_label}.sha256"))?;
            if !is_digest(digest) {
                return Err(format!("{entry_label} holds an invalid sha256: {digest:?}"));
            }
            archive_count += 1;
        }
    }
    let archived = ignored_dispositions.first() == Some(&"archived");
    if archived != (archive_count > 0) {
        return Err(format!(
            "{label} ignored archives do not match its ignored files"
        ));
    }
    // A summary this build cannot parse (a newer writer's shape,
    // #1788 permanent history) is kept as an unknown field: load
    // tolerates it and acting on the slot refuses.
    if let Some(summary_value) = raw.get("ignored_summary") {
        if validate_ignored_summary(summary_value, label).is_err() {
            unknown.push("ignored_summary".to_string());
        }
    }
    let recorded_at = as_str(&raw["recorded_at"], &format!("{label}.recorded_at"))?;
    parse_timestamp(recorded_at, &format!("{label}.recorded_at"))?;
    let validation = as_list(&raw["validation"], &format!("{label}.validation"))?;
    for (index, item) in validation.iter().enumerate() {
        as_str(item, &format!("{label}.validation[{index}]"))?;
    }
    for (index, item) in as_list(&raw["limitations"], &format!("{label}.limitations"))?
        .iter()
        .enumerate()
    {
        as_str(item, &format!("{label}.limitations[{index}]"))?;
    }
    let continuation = as_str(&raw["continuation"], &format!("{label}.continuation"))?;
    if validation.is_empty() || continuation.is_empty() {
        return Err(format!(
            "{label} requires validation evidence and an exact continuation"
        ));
    }
    Ok(unknown)
}

pub(crate) fn checkout_from_obj(value: &Value, label: &str) -> Result<CheckoutRec> {
    let raw = as_mapping(value, label)?;
    let unknown_fields = tolerant_keys(raw, CHECKOUT_REQUIRED, CHECKOUT_OPTIONAL, label)?;
    let name = as_str(&raw["name"], &format!("{label}.name"))?.to_owned();
    let path = as_str(&raw["path"], &format!("{label}.path"))?.to_owned();
    let repository = as_str(&raw["repository"], &format!("{label}.repository"))?.to_owned();
    let branch = as_str(&raw["branch"], &format!("{label}.branch"))?.to_owned();
    let start_point = as_str(&raw["start_point"], &format!("{label}.start_point"))?.to_owned();
    let remote = as_str(&raw["remote"], &format!("{label}.remote"))?.to_owned();
    let digest = as_str(
        &raw["remote_url_sha256"],
        &format!("{label}.remote_url_sha256"),
    )?
    .to_owned();
    let landed_ref = as_str(&raw["landed_ref"], &format!("{label}.landed_ref"))?.to_owned();
    let head = as_str(&raw["head"], &format!("{label}.head"))?.to_owned();
    let mut containing = Vec::new();
    for (index, item) in as_list(
        &raw["containing_remote_refs"],
        &format!("{label}.containing_remote_refs"),
    )?
    .iter()
    .enumerate()
    {
        containing
            .push(as_str(item, &format!("{label}.containing_remote_refs[{index}]"))?.to_owned());
    }
    let vcs = as_str(&raw["vcs"], &format!("{label}.vcs"))?.to_owned();
    validate_name(&name, "checkout name")?;
    if vcs != "git" && vcs != "eden" {
        return Err(format!("unsupported VCS in {label}: {vcs:?}"));
    }
    if !is_sha(&start_point) {
        return Err(format!(
            "{label}.start_point must be a full lowercase commit"
        ));
    }
    if !is_sha(&head) {
        return Err(format!("{label}.head must be a full lowercase commit"));
    }
    if vcs == "eden" {
        if branch != "eden" || remote != "eden" {
            return Err(format!("{label} Eden markers must be 'eden'"));
        }
        if landed_ref != "refs/remotes/eden/main" {
            return Err(format!("{label} Eden landed ref must be the fixed marker"));
        }
        if !containing.is_empty() {
            return Err(format!("{label} Eden rows name no containing refs"));
        }
        return Ok(CheckoutRec {
            name,
            path,
            repository,
            remote,
            landed_ref,
            vcs,
            unknown_fields,
        });
    }
    validate_remote(&remote)?;
    if !is_digest(&digest) {
        return Err(format!(
            "{label}.remote_url_sha256 must be a lowercase SHA-256"
        ));
    }
    validate_ref(&branch, "branch")?;
    validate_full_ref(&landed_ref, "landed ref")?;
    let prefix = format!("refs/remotes/{remote}/");
    if containing.iter().any(|item| !item.starts_with(&prefix)) {
        return Err(format!(
            "{label}.containing_remote_refs names an unauthorized ref"
        ));
    }
    Ok(CheckoutRec {
        name,
        path,
        repository,
        remote,
        landed_ref,
        vcs,
        unknown_fields,
    })
}

pub(crate) fn scope_from_obj(value: &Value, label: &str) -> Result<ScopeRec> {
    let raw = as_mapping(value, label)?;
    exact_keys(raw, TASK_SCOPE_REQUIRED, &[], label)?;
    let unit = as_str(&raw["unit"], &format!("{label}.unit"))?.to_owned();
    let invocation_id =
        as_str(&raw["invocation_id"], &format!("{label}.invocation_id"))?.to_owned();
    let cgroup_path = as_str(&raw["cgroup_path"], &format!("{label}.cgroup_path"))?.to_owned();
    let boot_id = as_str(&raw["boot_id"], &format!("{label}.boot_id"))?.to_owned();
    let leader_pid = as_int(&raw["leader_pid"], &format!("{label}.leader_pid"), 1)?;
    let leader_start_ticks = as_int(
        &raw["leader_start_ticks"],
        &format!("{label}.leader_start_ticks"),
        1,
    )?;
    let verification = as_str(&raw["verification"], &format!("{label}.verification"))?.to_owned();
    if !unit.ends_with(".scope")
        || unit.contains('/')
        || unit.chars().any(|c| {
            c.is_whitespace() || c.is_control() || crate::evidence::is_unicode_format_control(c)
        })
    {
        return Err(format!("{label}.unit is not a task-scoped systemd unit"));
    }
    if !(invocation_id.len() == 32
        && invocation_id
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()))
    {
        return Err(format!(
            "{label}.invocation_id is not a canonical systemd invocation ID"
        ));
    }
    let uuid = {
        let parts: Vec<&str> = boot_id.split('-').collect();
        parts.len() == 5
            && [8, 4, 4, 4, 12].iter().zip(&parts).all(|(len, part)| {
                part.len() == *len
                    && part
                        .bytes()
                        .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
            })
    };
    if !cgroup_path.starts_with('/')
        || !cgroup_path.ends_with(&format!("/{unit}"))
        || cgroup_path.contains("/../")
        || !uuid
    {
        return Err(format!("{label} has an invalid cgroup path or boot ID"));
    }
    if verification != "systemd-runtime-invocation-symlink-v1" {
        return Err(format!("{label}.verification is unsupported"));
    }
    Ok(ScopeRec {
        cgroup_path,
        boot_id,
        leader_pid,
        leader_start_ticks,
    })
}

pub(crate) fn import_from_obj(value: Option<&Value>, label: &str) -> Result<Option<ImportRec>> {
    let Some(value) = value else {
        return Ok(None);
    };
    if value.is_null() {
        return Ok(None);
    }
    let raw = as_mapping(value, label)?;
    exact_keys(raw, IMPORT_SOURCE_REQUIRED, &[], label)?;
    let format = as_str(&raw["format"], &format!("{label}.format"))?;
    if format != "worktree-state-v3" {
        return Err(format!("{label}.format is unsupported: {format:?}"));
    }
    let path = as_str(&raw["path"], &format!("{label}.path"))?;
    let parts: Vec<&str> = path.split('/').filter(|part| !part.is_empty()).collect();
    if path.starts_with('/') || parts.is_empty() || parts.contains(&"..") {
        return Err(format!("{label}.path must be project-relative"));
    }
    let file_digest = as_str(&raw["file_sha256"], &format!("{label}.file_sha256"))?;
    let row_digest = as_str(&raw["row_sha256"], &format!("{label}.row_sha256"))?;
    if !is_digest(file_digest) || !is_digest(row_digest) {
        return Err(format!("{label} digests must be lowercase SHA-256 values"));
    }
    let status = as_str(&raw["status"], &format!("{label}.status"))?;
    if !HISTORICAL_STATUSES.contains(&status) {
        return Err(format!("{label}.status is not an active historical state"));
    }
    let row = as_mapping(&raw["row"], &format!("{label}.row"))?.clone();
    let digest =
        crate::canonical_sha256(&Value::Object(row.clone())).map_err(|error| error.to_string())?;
    if digest != row_digest {
        return Err(format!("{label}.row digest does not match its content"));
    }
    if row.get("status").and_then(Value::as_str) != Some(status) {
        return Err(format!("{label}.status does not match its source row"));
    }
    Ok(Some(ImportRec { row }))
}

pub(crate) fn historical_task_and_purpose(
    row: &Map<String, Value>,
    label: &str,
    agent: &str,
) -> Result<(String, String)> {
    let sidecar = as_mapping(
        row.get("owner_sidecar").unwrap_or(&Value::Null),
        &format!("{label}.owner_sidecar"),
    )?;
    let mut writable: Vec<&Map<String, Value>> = Vec::new();
    for (index, item) in as_list(
        row.get("agents").unwrap_or(&Value::Null),
        &format!("{label}.agents"),
    )?
    .iter()
    .enumerate()
    {
        let entry = as_mapping(item, &format!("{label}.agents[{index}]"))?;
        if entry.get("name").and_then(Value::as_str) == Some(agent)
            && entry.get("read_only") == Some(&Value::Bool(false))
        {
            writable.push(entry);
        }
    }
    if writable.is_empty() {
        return Err(format!(
            "{label} does not list owner {agent} as a writable agent"
        ));
    }
    let row_task = match row.get("task") {
        None | Some(Value::Null) => String::new(),
        Some(value) => as_str(value, &format!("{label}.task"))?.to_owned(),
    };
    let owner_task = match sidecar.get("task") {
        None | Some(Value::Null) => String::new(),
        Some(value) => as_str(value, &format!("{label}.owner_sidecar.task"))?.to_owned(),
    };
    let mut writable_tasks: Vec<String> = Vec::new();
    for (index, entry) in writable.iter().enumerate() {
        if let Some(value) = entry.get("task") {
            if !value.is_null() {
                let task = as_str(value, &format!("{label}.writable_agent[{index}].task"))?;
                if !task.is_empty() && !writable_tasks.contains(&task.to_owned()) {
                    writable_tasks.push(task.to_owned());
                }
            }
        }
    }
    if writable_tasks.len() > 1 {
        return Err(format!(
            "{label} records conflicting writable-agent task values"
        ));
    }
    let task = if !row_task.is_empty() {
        row_task
    } else if !owner_task.is_empty() {
        owner_task
    } else {
        writable_tasks
            .first()
            .cloned()
            .unwrap_or_else(|| TASK_NOT_RECORDED.to_owned())
    };
    let purpose = match row.get("purpose") {
        None | Some(Value::Null) => PURPOSE_NOT_RECORDED.to_owned(),
        Some(value) => {
            let purpose = as_str(value, &format!("{label}.purpose"))?;
            if purpose.is_empty() {
                PURPOSE_NOT_RECORDED.to_owned()
            } else {
                purpose.to_owned()
            }
        }
    };
    Ok((task, purpose))
}

fn assert_import_matches(record: &RecordRec, source: &ImportRec, label: &str) -> Result<()> {
    if record.slot_type != "agent"
        || record.layout.as_deref() != Some("nested")
        || record.owner.is_none()
    {
        return Err(format!(
            "{label} historical import must be a nested agent slot with an exact owner"
        ));
    }
    let owner = record.owner.as_ref().expect("checked above");
    let (expected_task, expected_purpose) = historical_task_and_purpose(
        &source.row,
        &format!("{label}.import_source.row"),
        &record.agent,
    )?;
    if expected_task != record.task || expected_purpose != record.purpose {
        return Err(format!(
            "{label} differs from its historical task or purpose"
        ));
    }
    if source.row.get("allocated").and_then(Value::as_str) != Some(record.created_at.as_str()) {
        return Err(format!(
            "{label} differs from its historical allocation time"
        ));
    }
    let sidecar = as_mapping(
        source.row.get("owner_sidecar").unwrap_or(&Value::Null),
        &format!("{label}.import_source.row.owner_sidecar"),
    )?;
    let matches = sidecar.get("supervisor_pid") == Some(&json!(owner.pid))
        && sidecar.get("start_ticks") == Some(&json!(owner.start_ticks))
        && sidecar.get("boot_id").and_then(Value::as_str) == Some(owner.boot_id.as_str())
        && sidecar.get("cgroup_path").and_then(Value::as_str) == Some(owner.cgroup_path.as_str());
    if !matches {
        return Err(format!(
            "{label} owner differs from its historical owner_sidecar"
        ));
    }
    if sidecar.get("slot").and_then(Value::as_str) != Some(record.slot.as_str())
        || sidecar.get("agent").and_then(Value::as_str) != Some(record.agent.as_str())
    {
        return Err(format!(
            "{label} identity differs from its historical owner_sidecar"
        ));
    }
    for checkout in &record.checkouts {
        if source
            .row
            .get(&format!("{}_path", checkout.name))
            .and_then(Value::as_str)
            != Some(checkout.path.as_str())
        {
            return Err(format!(
                "{label} checkout {} differs from its historical path",
                checkout.name
            ));
        }
    }
    Ok(())
}

/// Decode a recorded `validate_root` for an active or archived row
/// (#2698): absent/null is None; a present root belongs only on a
/// validate row and must be spelled as one canonical absolute path.
/// Existence, symlink resolution, placement, and agreement with the
/// current configuration are deliberately not required here, so an
/// archive still decodes after its root changed or vanished.
pub(crate) fn decode_recorded_validate_root(
    value: Option<&Value>,
    label: &str,
    slot_type: &str,
) -> Result<Option<PathBuf>> {
    let Some(value) = value else { return Ok(None) };
    if matches!(value, Value::Null) {
        return Ok(None);
    }
    let text = value
        .as_str()
        .ok_or_else(|| format!("{label}.validate_root must be a string"))?;
    if slot_type != "validate" {
        return Err(format!(
            "{label}.validate_root belongs only on a validate row"
        ));
    }
    let candidate = PathBuf::from(text);
    if !candidate.is_absolute()
        || text != normpath_absolute(text)
        || text.split('/').any(|part| part == "..")
        || candidate.file_name().is_none()
    {
        return Err(format!(
            "{label}.validate_root must be a canonical absolute path: {}",
            crate::storage_state::py_repr(text)
        ));
    }
    Ok(Some(candidate))
}

pub(crate) fn record_from_obj(value: &Value, label: &str) -> Result<RecordRec> {
    let raw = as_mapping(value, label)?;
    let mut unknown_fields =
        tolerant_keys(raw, ACTIVE_RECORD_REQUIRED, ACTIVE_RECORD_OPTIONAL, label)?;
    decode_recorded_validate_root(
        raw.get("validate_root"),
        label,
        raw.get("slot_type")
            .and_then(Value::as_str)
            .unwrap_or("agent"),
    )?;
    if let Some(value) = raw.get("harness_checkout_reason") {
        if !matches!(value, Value::Null) {
            let reason = as_str(value, &format!("{label}.harness_checkout_reason"))?;
            if reason.is_empty() {
                return Err(format!(
                    "{label}.harness_checkout_reason must be non-empty when present"
                ));
            }
        }
    }
    let mut checkouts = Vec::new();
    for (index, item) in as_list(&raw["checkouts"], &format!("{label}.checkouts"))?
        .iter()
        .enumerate()
    {
        checkouts.push(checkout_from_obj(
            item,
            &format!("{label}.checkouts[{index}]"),
        )?);
    }
    let lease = identity_from_obj(
        &raw["coordinator_lease"],
        &format!("{label}.coordinator_lease"),
    )?;
    if lease.is_none() {
        return Err(format!("{label} has no coordinator lease"));
    }
    let slot = as_str(&raw["slot"], &format!("{label}.slot"))?.to_owned();
    let agent = as_str(&raw["agent"], &format!("{label}.agent"))?.to_owned();
    let task = as_str(&raw["task"], &format!("{label}.task"))?.to_owned();
    let purpose = as_str(&raw["purpose"], &format!("{label}.purpose"))?.to_owned();
    let slot_type = match raw.get("slot_type") {
        None => "agent".to_owned(),
        Some(value) => as_str(value, &format!("{label}.slot_type"))?.to_owned(),
    };
    let machine = as_str(&raw["machine"], &format!("{label}.machine"))?.to_owned();
    let generation = as_int(&raw["generation"], &format!("{label}.generation"), 1)?;
    let created_at = as_str(&raw["created_at"], &format!("{label}.created_at"))?.to_owned();
    let heartbeat_at = as_str(&raw["heartbeat_at"], &format!("{label}.heartbeat_at"))?.to_owned();
    as_int(
        &raw["heartbeat_ttl_seconds"],
        &format!("{label}.heartbeat_ttl_seconds"),
        1,
    )?;
    let owner = identity_from_obj(&raw["owner"], &format!("{label}.owner"))?;
    let note = match &raw["coordinator_recovery_note"] {
        Value::Null => None,
        value => Some(as_str(value, &format!("{label}.coordinator_recovery_note"))?.to_owned()),
    };
    unknown_fields.extend(handoff_from_obj(
        &raw["handoff"],
        &format!("{label}.handoff"),
    )?);
    for checkout in &checkouts {
        unknown_fields.extend(checkout.unknown_fields.iter().cloned());
    }
    unknown_fields.sort();
    unknown_fields.dedup();
    let layout = match raw.get("layout") {
        None => None,
        Some(value) => Some(validate_layout(as_str(value, &format!("{label}.layout"))?)?),
    };
    let import_source =
        import_from_obj(raw.get("import_source"), &format!("{label}.import_source"))?;
    let task_scope = match raw.get("task_scope") {
        None => None,
        Some(value) => Some(scope_from_obj(value, &format!("{label}.task_scope"))?),
    };
    validate_name(&slot, "slot")?;
    validate_name(&agent, "agent")?;
    validate_name(&machine, "machine")?;
    if task.is_empty() || purpose.is_empty() {
        return Err(format!("{label} has an empty task or purpose"));
    }
    if !matches!(slot_type.as_str(), "agent" | "validate") {
        return Err(format!("{label}.slot_type must be one of agent, validate"));
    }
    parse_timestamp(&created_at, &format!("{label}.created_at"))?;
    parse_timestamp(&heartbeat_at, &format!("{label}.heartbeat_at"))?;
    if checkouts.is_empty() && import_source.is_none() {
        return Err(format!("{label} has no checkouts"));
    }
    if checkouts.is_empty() && layout.as_deref() != Some("nested") {
        return Err(format!(
            "{label} has no checkouts but is not a historical nested slot"
        ));
    }
    if note.is_some() && owner.is_some() {
        return Err(format!(
            "{label} has coordinator recovery evidence for a bound owner"
        ));
    }
    if let Some(scope) = &task_scope {
        let scope_label = format!("{label}.task_scope");
        let owner = owner
            .as_ref()
            .ok_or_else(|| format!("{scope_label} has no bound owner process"))?;
        if scope.leader_pid != owner.pid
            || scope.leader_start_ticks != owner.start_ticks
            || scope.boot_id != owner.boot_id
            || scope.cgroup_path != owner.cgroup_path
        {
            return Err(format!(
                "{scope_label} does not match its bound owner process"
            ));
        }
    }
    let mut names: Vec<&str> = checkouts.iter().map(|item| item.name.as_str()).collect();
    let total = names.len();
    names.sort_unstable();
    names.dedup();
    if names.len() != total {
        return Err(format!("{label} has duplicate checkout names"));
    }
    let mut normalized = raw.clone();
    normalized
        .entry("slot_type".to_owned())
        .or_insert_with(|| Value::String("agent".to_owned()));
    if import_source.is_none() {
        normalized.remove("import_source");
    }
    if normalized.get("validate_root").is_some_and(Value::is_null) {
        normalized.remove("validate_root");
    }
    let record = RecordRec {
        slot,
        agent,
        task,
        purpose,
        slot_type,
        machine,
        generation,
        created_at,
        layout,
        owner,
        checkouts,
        import_source,
        normalized: Value::Object(normalized),
        unknown_fields,
    };
    if let Some(source) = &record.import_source {
        assert_import_matches(&record, source, label)?;
    }
    Ok(record)
}

fn managed_worktrees_root(cfg: &Cfg) -> PathBuf {
    if cfg
        .worktrees
        .file_name()
        .is_some_and(|name| name == "slots")
    {
        return cfg
            .worktrees
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_default();
    }
    cfg.worktrees.clone()
}

pub(crate) fn slot_directory(cfg: &Cfg, slot: &str, slot_type: &str) -> Result<PathBuf> {
    validate_name(slot, "slot")?;
    if !matches!(slot_type, "agent" | "validate") {
        return Err("slot type must be one of agent, validate".to_owned());
    }
    let base = if slot_type == "validate" {
        crate::storage_state::validate_slots_directory_pub(cfg)
    } else {
        cfg.worktrees.clone()
    };
    Ok(base.join(slot))
}

/// The slot directory one record names (#2698), mirroring Python
/// `_record_slot_directory`: recorded root, else legacy for validate.
pub(crate) fn record_slot_directory(
    cfg: &Cfg,
    slot: &str,
    slot_type: &str,
    recorded_root: Option<&Path>,
) -> Result<PathBuf> {
    if slot_type == "validate" {
        validate_name(slot, "slot")?;
        let base = match recorded_root {
            // A raw journal row may not have passed the record
            // decoder, so a recorded root is canonical here too:
            // a traversal spelling must never aim a caller (or a
            // disjointness proof) at another slot (#2698).
            Some(root) => decode_recorded_validate_root(
                Some(&Value::String(root.to_string_lossy().into_owned())),
                "record",
                slot_type,
            )?
            .unwrap_or_else(|| root.to_path_buf()),
            None => crate::storage_state::legacy_validate_slots_directory(cfg),
        };
        return Ok(base.join(slot));
    }
    slot_directory(cfg, slot, slot_type)
}

/// `record_slot_directory` for a record still in JSON form (#2698).
pub(crate) fn record_value_slot_directory(
    cfg: &Cfg,
    slot: &str,
    slot_type: &str,
    record: &Value,
) -> Result<PathBuf> {
    // A validate row's field decodes strictly (a non-string is not
    // a legacy row); other rows ignore it, as Python's
    // `_record_validate_root` does.
    let recorded = if slot_type == "validate" {
        decode_recorded_validate_root(record.get("validate_root"), "record", slot_type)?
    } else {
        None
    };
    record_slot_directory(cfg, slot, slot_type, recorded.as_deref())
}

/// Every directory a per-slot image record may name (#2698),
/// mirroring the layout Python registers with `slotimage`: both
/// validation bases, legacy then configured, else the one slot
/// directory. An image record carries no row, so no single root
/// can be picked for it.
pub(crate) fn image_slot_candidates(
    cfg: &Cfg,
    slot_type: &str,
    slot: &str,
) -> Result<Vec<PathBuf>> {
    if slot_type == "validate" {
        validate_name(slot, "slot")?;
        return Ok(validate_bases(cfg)
            .into_iter()
            .map(|base| base.join(slot))
            .collect());
    }
    Ok(vec![slot_directory(cfg, slot, slot_type)?])
}

/// Validation bases a journal may name, legacy then configured
/// (#2698), mirroring Python `_validate_bases`.
pub(crate) fn validate_bases(cfg: &Cfg) -> Vec<PathBuf> {
    let mut bases = vec![crate::storage_state::legacy_validate_slots_directory(cfg)];
    if let Some(root) = &cfg.validate_root {
        if !bases.contains(root) {
            bases.push(root.clone());
        }
    }
    bases
}

/// Derive a create journal's slot from its planned destinations
/// alone (#2698), mirroring Python `_create_journal_slot`. Purely
/// lexical: a validate journal resolves only when every destination
/// is exactly the stored spelling under one known base (configured
/// or legacy), so a changed/unset scratch root, mixed bases, or an
/// empty plan yields None rather than authorizing an arbitrary root.
/// The second element stamps the configured root only for scratch.
pub(crate) fn create_journal_slot(
    cfg: &Cfg,
    slot: &str,
    slot_type: &str,
    planned: &[Value],
    layout: Option<&str>,
) -> Option<(PathBuf, Option<String>)> {
    if slot_type != "validate" {
        return slot_directory(cfg, slot, slot_type)
            .ok()
            .map(|path| (path, None));
    }
    if planned.is_empty() || validate_name(slot, "slot").is_err() {
        return None;
    }
    let layout = layout.unwrap_or(&cfg.layout);
    let mut matches = validate_bases(cfg).into_iter().filter(|base| {
        planned.iter().all(|item| {
            let (Some(name), Some(destination)) = (
                item.get("name").and_then(Value::as_str),
                item.get("destination").and_then(Value::as_str),
            ) else {
                return false;
            };
            let slot_path = base.join(slot);
            let expected = if layout == "flat" {
                slot_path
            } else {
                slot_path.join(name)
            };
            stored_spelling(cfg, &expected).is_ok_and(|spelling| spelling == destination)
        })
    });
    let base = matches.next()?;
    if matches.next().is_some() {
        return None;
    }
    let recorded = (cfg.validate_root.as_deref() == Some(base.as_path()))
        .then(|| base.to_string_lossy().into_owned());
    Some((base.join(slot), recorded))
}

/// `create_journal_slot`, refusing by name (#2698), mirroring Python
/// `_require_create_journal_slot`. The refusal names the offending
/// planned item and keeps the old `does not match slot` substring
/// classification branches on.
pub(crate) fn require_create_journal_slot(
    cfg: &Cfg,
    slot: &str,
    slot_type: &str,
    planned: &[Value],
    layout: Option<&str>,
) -> Result<(PathBuf, Option<String>)> {
    slot_directory(cfg, slot, slot_type)?;
    if let Some(derived) = create_journal_slot(cfg, slot, slot_type, planned, layout) {
        return Ok(derived);
    }
    if planned.is_empty() {
        return Err("create journal contains no planned checkouts".to_string());
    }
    // Name the first destination no base spells, else the first that
    // pins a different base from the plan's opening destination.
    let singles: Vec<Option<(PathBuf, Option<String>)>> = planned
        .iter()
        .map(|item| create_journal_slot(cfg, slot, slot_type, std::slice::from_ref(item), layout))
        .collect();
    let first = planned
        .iter()
        .zip(&singles)
        .find(|(_, single)| single.is_none())
        .or_else(|| {
            planned
                .iter()
                .zip(&singles)
                .find(|(_, single)| *single != &singles[0])
        })
        .map(|(item, _)| item)
        .or_else(|| planned.first());
    let name = first
        .and_then(|item| item.get("name"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    let destination = first
        .and_then(|item| item.get("destination"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    let legacy = crate::storage_state::legacy_validate_slots_directory(cfg);
    let current = match &cfg.validate_root {
        Some(root) => root.to_string_lossy().into_owned(),
        None => "unset".to_string(),
    };
    Err(format!(
        "create journal destination for {name} does not match slot {slot} under legacy {} or configured validate_root {current}: {}; restore the validate_root the journal was created under, or repair the journal",
        legacy.display(),
        crate::storage_state::py_repr(destination)
    ))
}

pub(crate) fn landed_ref_for_remote(cfg: &Cfg, remote: &str) -> Result<String> {
    let prefix = format!("refs/remotes/{}/", cfg.default_remote);
    let Some(rest) = cfg.default_landed_ref.strip_prefix(&prefix) else {
        return Err(format!("configured landed ref must be under {prefix}"));
    };
    Ok(format!("refs/remotes/{remote}/{rest}"))
}

/// Where Eden checkouts mount on this host (#1730), mirroring the
/// Python edition: the configured root, or a per-host default under
/// the user's local directory keyed by machine and project.
pub(crate) fn eden_mount_root(cfg: &Cfg) -> PathBuf {
    if let Some(root) = &cfg.eden_mount_root {
        return root.clone();
    }
    if cfg.eden_in_image_mounts {
        return crate::worktrees_image::image_mount_dir(&cfg.control).join("eden-mounts");
    }
    use sha2::{Digest, Sha256};
    let digest = format!(
        "{:x}",
        Sha256::digest(cfg.root.to_string_lossy().as_bytes())
    );
    let home = crate::config_validate::user_home().unwrap_or_default();
    home.join("local")
        .join("wrkslots-eden-mounts")
        .join(format!("{}-{}", cfg.machine, &digest[..12]))
}

pub(crate) fn eden_mount_path(cfg: &Cfg, slot: &str, slot_type: &str) -> PathBuf {
    eden_mount_root(cfg).join(slot_type).join(slot)
}

/// The spelling a stored path carries (#2698): project-relative
/// inside the project, absolute under an outside root.
pub(crate) fn stored_spelling(cfg: &Cfg, absolute: &Path) -> Result<String> {
    match absolute.strip_prefix(&cfg.root) {
        Ok(relative) => Ok(relative
            .components()
            .map(|part| part.as_os_str().to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join("/")),
        Err(_) => match &cfg.validate_root {
            Some(root) if absolute.starts_with(root) => Ok(absolute.to_string_lossy().into_owned()),
            _ => Err(format!(
                "managed path is outside the project and the validation root: {}",
                absolute.display()
            )),
        },
    }
}

/// `stored_spelling` for one row (#2698): its recorded root spells
/// absolute too, so an archive (or a row judged before the
/// root-change refusal) still reads after the key moved or went.
pub(crate) fn record_stored_spelling(
    cfg: &Cfg,
    absolute: &Path,
    recorded_root: Option<&Path>,
) -> Result<String> {
    if !absolute.starts_with(&cfg.root)
        && recorded_root.is_some_and(|root| absolute.starts_with(root))
    {
        return Ok(absolute.to_string_lossy().into_owned());
    }
    stored_spelling(cfg, absolute)
}

pub(crate) fn absolute_stored_root(cfg: &Cfg, candidate: &Path) -> Option<PathBuf> {
    let mount_root = eden_mount_root(cfg);
    if candidate.starts_with(&mount_root) {
        return Some(mount_root);
    }
    if let Some(root) = &cfg.validate_root {
        if candidate.starts_with(root) {
            return Some(root.clone());
        }
    }
    None
}

pub(crate) fn stored_path_reference(cfg: &Cfg, raw: &str, label: &str) -> Result<PathBuf> {
    if raw.starts_with('/') {
        // An Eden mount (#1730) or a validation checkout under a
        // configured root (#2698): the only stored checkout paths
        // allowed to be absolute, each under its own root.
        let candidate = PathBuf::from(raw);
        if raw != normpath_absolute(raw) || raw.split('/').any(|part| part == "..") {
            return Err(format!(
                "{label} must be a canonical absolute path: {raw:?}"
            ));
        }
        if absolute_stored_root(cfg, &candidate).is_none() {
            let mount_root = eden_mount_root(cfg);
            return match &cfg.validate_root {
                Some(validate_root) => Err(format!(
                    "{label} is outside the Eden mount root {} and the validation root {}: {raw:?}",
                    mount_root.display(),
                    validate_root.display()
                )),
                None => Err(format!(
                    "{label} is outside the Eden mount root {}: {raw:?}",
                    mount_root.display()
                )),
            };
        }
        return Ok(candidate);
    }
    let parts: Vec<&str> = raw.split('/').collect();
    if raw.starts_with('/') || raw.is_empty() || parts.contains(&"..") {
        return Err(format!(
            "{label} must be a relative path inside {}: {raw:?}",
            cfg.root.display()
        ));
    }
    let lexical = normpath(raw);
    if lexical == "." {
        return Err(format!("{label} must not be the project root"));
    }
    Ok(cfg.root.join(&lexical))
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

fn path_is_within(candidate: &Path, parent: &Path) -> bool {
    candidate == parent || candidate.starts_with(parent)
}

/// Whether a path lies in the project or the configured validation
/// root (#2698), mirroring Python `_within_managed_trees`.
pub(crate) fn within_managed_trees(cfg: &Cfg, candidate: &Path) -> bool {
    path_is_within(candidate, &cfg.root)
        || cfg
            .validate_root
            .as_ref()
            .is_some_and(|root| path_is_within(candidate, root))
}

/// Whether a path lies in managed slot storage (#2698): the
/// managed worktrees root or the configured validation root.
pub(crate) fn within_managed_worktrees(cfg: &Cfg, candidate: &Path) -> bool {
    path_is_within(candidate, &managed_worktrees_root(cfg))
        || cfg
            .validate_root
            .as_ref()
            .is_some_and(|root| path_is_within(candidate, root))
}

/// The backing root holding `candidate`, when it is a configured
/// in-image Eden backing location (#2102), mirroring Python
/// `_configured_eden_backing_root`. A lexical match wins; a
/// canonicalized match covers a stored spelling recorded through
/// symlinked prefixes, as Python's resolved comparison does.
pub(crate) fn configured_eden_backing_root(cfg: &Cfg, candidate: &Path) -> Option<PathBuf> {
    let root = cfg.eden_backing_root.as_ref()?;
    if cfg.eden_backing_paths.iter().any(|path| path == candidate) {
        return Some(root.clone());
    }
    let canonical = candidate.canonicalize().ok()?;
    if cfg.eden_backing_paths.iter().any(|path| {
        path.canonicalize()
            .map(|seen| seen == canonical)
            .unwrap_or(false)
    }) {
        return root.canonicalize().ok().or_else(|| Some(root.clone()));
    }
    None
}

/// The normalized stored spelling, unresolved path, and allowed root
/// for a stored repository reference, as the existing reference
/// validation computes them.
pub(crate) fn stored_repository_parts(cfg: &Cfg, raw: &str) -> Result<(String, PathBuf, PathBuf)> {
    let root_parent = cfg.root.parent().map(Path::to_path_buf).unwrap_or_default();
    let mut is_eden_backing = false;
    let (stored, unresolved, allowed_root) = if raw.starts_with('/') {
        if raw != normpath_absolute(raw) {
            return Err(format!(
                "stored absolute repository path is not canonical: {raw:?}"
            ));
        }
        let candidate = PathBuf::from(raw);
        if let Some(backing_root) = configured_eden_backing_root(cfg, &candidate) {
            // An in-image Eden backing (#2102): the configuration names
            // this exact location, so it stands alongside the direct
            // siblings an absolute path may name. The stored spelling
            // stays absolute, as Eden rows record it.
            is_eden_backing = true;
            (raw.to_string(), candidate, backing_root)
        } else if candidate == cfg.root
            || candidate == root_parent
            || candidate.file_name().is_none()
            || candidate.parent() != Some(root_parent.as_path())
        {
            return Err(format!(
                "stored absolute repository path must name one direct sibling of the project root, not the project root or another external path: {raw:?}"
            ));
        } else {
            let stored = format!(
                "../{}",
                candidate
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default()
            );
            (stored, candidate, root_parent.clone())
        }
    } else {
        let parts: Vec<&str> = raw
            .split('/')
            .filter(|part| !part.is_empty() && *part != ".")
            .collect();
        let sibling = parts.len() >= 2
            && parts[0] == ".."
            && parts[1..].iter().all(|part| !matches!(*part, "." | ".."));
        if parts.contains(&"..") && !sibling {
            return Err(format!(
                "stored repository path must stay inside {} or one direct sibling, with path components '../NAME' or '../NAME/PATH': {raw:?}",
                cfg.root.display()
            ));
        }
        if sibling {
            let unresolved = root_parent.join(parts[1..].join("/"));
            if unresolved == cfg.root || root_parent.join(parts[1]) == cfg.root {
                return Err(format!(
                    "stored repository path {raw:?} aliases the project root; use a path inside it instead"
                ));
            }
            let stored = {
                let joined = parts.join("/");
                if raw == joined {
                    raw.to_string()
                } else {
                    joined
                }
            };
            (stored, unresolved, root_parent.clone())
        } else {
            let lexical = normpath(raw);
            let unresolved = if lexical == "." {
                cfg.root.clone()
            } else {
                cfg.root.join(&lexical)
            };
            (lexical.to_string(), unresolved, cfg.root.clone())
        }
    };
    ensure_no_symlink_components(&allowed_root, &unresolved, "repository")?;
    if !is_eden_backing && within_managed_worktrees(cfg, &unresolved) {
        return Err(format!(
            "source repository must be outside the managed worktrees directory: {}",
            unresolved.display()
        ));
    }
    Ok((stored, unresolved, allowed_root))
}

fn stored_repository_reference(cfg: &Cfg, raw: &str) -> Result<()> {
    stored_repository_parts(cfg, raw).map(|_| ())
}

/// The validation root one row references (#2698), mirroring
/// Python `_record_validate_root`.
pub(crate) fn record_validate_root(_cfg: &Cfg, record: &RecordRec) -> Option<PathBuf> {
    if record.slot_type != "validate" {
        return None;
    }
    match record.normalized.get("validate_root") {
        Some(Value::Null) | None => None,
        Some(value) => value.as_str().map(PathBuf::from),
    }
}

fn assert_record_paths(cfg: &Cfg, record: &RecordRec) -> Result<()> {
    // Resolve under the row's own root, whatever the configuration
    // now says (#2698); the unset/change refusal lives in the
    // Python edition's global-state validation.
    let owned;
    let cfg = if record.slot_type == "validate" {
        // The row's own root resolves it (#2698): the recorded root,
        // or the legacy root for a row written without the field.
        let effective = record_validate_root(cfg, record);
        if effective != cfg.validate_root {
            owned = {
                let mut cloned = cfg.clone();
                cloned.validate_root = effective;
                cloned
            };
            &owned
        } else {
            cfg
        }
    } else {
        cfg
    };
    let expected_slot = slot_directory(cfg, &record.slot, &record.slot_type)?;
    let layout = record.layout.as_deref().unwrap_or(&cfg.layout);
    if layout == "flat" && record.checkouts.len() != 1 {
        return Err(format!(
            "slot {} has multiple checkouts under flat layout",
            record.slot
        ));
    }
    for checkout in &record.checkouts {
        if checkout.landed_ref != landed_ref_for_remote(cfg, &checkout.remote)? {
            return Err(format!(
                "slot {} checkout {} differs from configured authority",
                record.slot, checkout.name
            ));
        }
        // Eden mounts live outside the project since #1730, at
        // <eden_mount_root>/<slot-type>/<slot>; in-slot rows created
        // before it (<slot>/checkout, or the legacy <slot>/<name>
        // form) stay readable below.
        if checkout.vcs == "eden" {
            let mount = eden_mount_path(cfg, &record.slot, &record.slot_type);
            if checkout.path == mount.to_string_lossy() {
                let actual = stored_path_reference(cfg, &checkout.path, "checkout path")?;
                if actual != mount {
                    return Err(format!(
                        "slot {} checkout path identity changed",
                        record.slot
                    ));
                }
                // Eden backing repos live outside the project by design
                // (#1204), so the loader never judges one by the Git
                // sibling rule, exactly as Python's `_assert_record_paths`
                // doesn't. A launch judges the requested slot's backing
                // on its own terms; loading a registry must not
                // refuse every slot because one of them is Eden (#3195).
                continue;
            }
        }
        let expected_absolute = if checkout.vcs == "eden" {
            expected_slot.join("checkout")
        } else if layout == "flat" {
            expected_slot.clone()
        } else {
            expected_slot.join(&checkout.name)
        };
        let legacy_absolute = if checkout.vcs == "eden" {
            Some(if layout == "flat" {
                expected_slot.clone()
            } else {
                expected_slot.join(&checkout.name)
            })
        } else {
            None
        };
        let legacy_relative = legacy_absolute
            .as_ref()
            .map(|path| stored_spelling(cfg, path))
            .transpose()?;
        let expected_absolute = if Some(checkout.path.as_str()) == legacy_relative.as_deref() {
            legacy_absolute.unwrap_or(expected_absolute)
        } else {
            expected_absolute
        };
        let expected_relative = stored_spelling(cfg, &expected_absolute)?;
        if checkout.path != expected_relative {
            return Err(format!(
                "slot {} checkout {} path does not match its slot: {:?} != {:?}",
                record.slot, checkout.name, checkout.path, expected_relative
            ));
        }
        let actual = stored_path_reference(cfg, &checkout.path, "checkout path")?;
        if actual != expected_absolute {
            return Err(format!(
                "slot {} checkout path identity changed",
                record.slot
            ));
        }
        // An in-slot Eden row gets the same dispatch as an outside
        // mount above: its backing is never a Git sibling (#3195).
        if checkout.vcs != "eden" {
            stored_repository_reference(cfg, &checkout.repository)?;
        }
    }
    Ok(())
}

/// Every field `assert_record_paths` reads, so an unchanged key needs no
/// second check (the replay's `_record_path_check_key`).
fn record_path_check_key(record: &Value) -> Value {
    let checkouts: Vec<Value> = record
        .get("checkouts")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .map(|item| {
                    json!([
                        item.get("name"),
                        item.get("path"),
                        item.get("repository"),
                        item.get("remote"),
                        item.get("landed_ref"),
                        item.get("vcs"),
                    ])
                })
                .collect()
        })
        .unwrap_or_default();
    json!([
        record.get("slot"),
        record.get("slot_type"),
        record.get("layout"),
        record.get("validate_root"),
        checkouts
    ])
}

/// Refuse an active-state event whose record the loader would reject
/// (#1373), before its file exists.
///
/// The record is parsed as the loader parses it and must name the event's
/// slot and machine. A new record, or one whose path-bearing fields changed
/// since `events` last recorded the slot, also gets the loader's path
/// checks; an unchanged record was accepted when it was first recorded.
pub(crate) fn assert_appendable_active_payload(
    cfg: &Cfg,
    machine: &str,
    payload: &Value,
    events: &[Value],
) -> Result<()> {
    let Some(record) = payload.get("record").filter(|value| !value.is_null()) else {
        return Ok(());
    };
    let slot = payload
        .get("slot")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let parsed = record_from_obj(record, "append-only active-record event.record")?;
    if parsed.slot != slot || parsed.machine != machine {
        return Err(format!(
            "append-only active-record event record identity does not match slot {slot} on machine {machine}"
        ));
    }
    let mut current: Option<&Value> = None;
    for event in events {
        match event.get("kind").and_then(Value::as_str) {
            Some("state-imported") => {
                current = event
                    .pointer("/payload/active/slots")
                    .and_then(Value::as_array)
                    .and_then(|slots| {
                        slots
                            .iter()
                            .find(|item| item.get("slot").and_then(Value::as_str) == Some(slot))
                    });
            }
            Some("active-state-recorded")
                if event.pointer("/payload/slot").and_then(Value::as_str) == Some(slot) =>
            {
                current = event
                    .pointer("/payload/record")
                    .filter(|value| !value.is_null());
            }
            _ => {}
        }
    }
    if current
        .is_some_and(|previous| record_path_check_key(previous) == record_path_check_key(record))
    {
        return Ok(());
    }
    assert_record_paths(cfg, &parsed)
}

/// One active record's identity for cross-machine checks, in shard order.
pub(crate) struct RecordOrder {
    pub(crate) slot: String,
    pub(crate) agent: String,
    pub(crate) slot_type: String,
    pub(crate) imported: bool,
}

pub(crate) fn normalize_active_value(
    cfg: &Cfg,
    value: &Value,
    selected: &str,
    label: &str,
) -> Result<Value> {
    Ok(active_from_obj(cfg, value, selected, label)?.0)
}

/// One row's #2698 root-change refusal, shared by the normalising
/// loader and raw-document readers (slot-blockers).
fn refuse_validate_root_change(cfg: &Cfg, slot: &str, recorded: &Path) -> Result<()> {
    if cfg.validate_root.as_deref() != Some(recorded) {
        let current = match &cfg.validate_root {
            Some(root) => root.display().to_string(),
            None => "unset".to_string(),
        };
        return Err(format!(
            "configuration.validate_root is {current} but slot '{slot}' references validation root {}; restore validate_root to {} before continuing (unsetting or changing it while a row references it is refused)",
            recorded.display(),
            recorded.display()
        ));
    }
    Ok(())
}

/// The #2698 root-change refusal over every referenced root, in
/// Python's order-free identity: roots sorted, each root's
/// sorted-first slot, whatever shard, file or fold order the rows
/// arrived in.
fn refuse_validate_root_changes(
    cfg: &Cfg,
    referenced: impl IntoIterator<Item = (PathBuf, String)>,
) -> Result<()> {
    let mut first: std::collections::BTreeMap<PathBuf, String> = std::collections::BTreeMap::new();
    for (root, slot) in referenced {
        first
            .entry(root)
            .and_modify(|kept| {
                if slot < *kept {
                    *kept = slot.clone();
                }
            })
            .or_insert(slot);
    }
    for (root, slot) in &first {
        refuse_validate_root_change(cfg, slot, root)?;
    }
    Ok(())
}

/// Python `_assert_validate_root_config_matches_rows` for one active
/// document (#2698). Decoding never guards: imported history and a
/// shard whose peers have not loaded yet must read, so the refusal
/// belongs to the caller that holds the final row set.
pub(crate) fn assert_validate_root_config_matches_rows(cfg: &Cfg, active: &Value) -> Result<()> {
    assert_validate_root_config_matches_documents(cfg, std::slice::from_ref(active))
}

/// The same refusal over every machine's final document at once, so
/// an early shard can neither preempt a later shard's error or
/// duplicate (the caller loads and judges those first) nor rename
/// the globally sorted-first root.
pub(crate) fn assert_validate_root_config_matches_documents(
    cfg: &Cfg,
    actives: &[Value],
) -> Result<()> {
    refuse_validate_root_changes(
        cfg,
        actives
            .iter()
            .filter_map(|active| active.get("slots").and_then(Value::as_array))
            .flatten()
            .filter(|record| record.get("slot_type").and_then(Value::as_str) == Some("validate"))
            .filter_map(|record| {
                record
                    .get("validate_root")
                    .and_then(Value::as_str)
                    .map(|root| {
                        (
                            PathBuf::from(root),
                            record
                                .get("slot")
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                                .to_string(),
                        )
                    })
            }),
    )
}

fn active_from_obj(
    cfg: &Cfg,
    value: &Value,
    selected: &str,
    label: &str,
) -> Result<(Value, Vec<RecordOrder>)> {
    let raw = as_mapping(value, label)?;
    exact_keys(
        raw,
        &["schema", "machine", "revision", "slots"],
        &[],
        "active state",
    )?;
    if as_int(&raw["schema"], "active state.schema", 0)? != SCHEMA {
        return Err(format!("unsupported active state schema in {label}"));
    }
    let actual_machine = as_str(&raw["machine"], "active state.machine")?;
    if actual_machine != selected {
        return Err(format!(
            "active state machine mismatch: filename says {selected}, content says {actual_machine}"
        ));
    }
    let mut records = Vec::new();
    for (index, item) in as_list(&raw["slots"], "active state.slots")?
        .iter()
        .enumerate()
    {
        records.push(record_from_obj(
            item,
            &format!("active state.slots[{index}]"),
        )?);
    }
    let mut slot_names: Vec<&str> = records.iter().map(|item| item.slot.as_str()).collect();
    let slot_total = slot_names.len();
    slot_names.sort_unstable();
    slot_names.dedup();
    if slot_names.len() != slot_total {
        return Err(format!("duplicate slot in {label}"));
    }
    let mut agents: Vec<&str> = records
        .iter()
        .filter(|item| item.slot_type == "agent" && item.import_source.is_none())
        .map(|item| item.agent.as_str())
        .collect();
    let agent_total = agents.len();
    agents.sort_unstable();
    agents.dedup();
    if agents.len() != agent_total {
        return Err(format!(
            "one agent owns more than one active slot in {label}"
        ));
    }
    for record in &records {
        if record.machine != selected {
            return Err(format!(
                "slot {} says machine {}, expected shard {selected}",
                record.slot, record.machine
            ));
        }
        assert_record_paths(cfg, record)?;
    }
    let revision = as_int(&raw["revision"], "active state.revision", 0)?;
    // No #2698 root-change refusal here, as in Python's
    // `_active_from_obj`: this decodes imported history a later event
    // may remove, and one shard before its peers and archives have
    // loaded. Callers guard the final row set they hold.
    let order: Vec<RecordOrder> = records
        .iter()
        .map(|item| RecordOrder {
            slot: item.slot.clone(),
            agent: item.agent.clone(),
            slot_type: item.slot_type.clone(),
            imported: item.import_source.is_some(),
        })
        .collect();
    let mut slots: Vec<Value> = records.into_iter().map(|item| item.normalized).collect();
    slots.sort_by(|left, right| {
        left.get("slot")
            .and_then(Value::as_str)
            .cmp(&right.get("slot").and_then(Value::as_str))
    });
    Ok((
        json!({
            "schema": SCHEMA,
            "machine": actual_machine,
            "revision": revision,
            "slots": slots,
        }),
        order,
    ))
}

/// The configured in-image Eden backing root and locations (#2102),
/// from the validated `worktrees_image` payload: the mount point the
/// layout names, its `.eden-backing` root, and one location per
/// configured `eden_backing_repo` suffix. Mirrors Python
/// `WorktreesImageSettings.mount_point` plus `eden_backing_path`'s
/// lexical form; no section, or no configured repos, names nothing.
fn eden_backing_config(
    config: &Value,
    control: &Path,
    worktrees: &Path,
) -> (Option<PathBuf>, Vec<PathBuf>) {
    let Some(section) = config
        .get("worktrees_image")
        .filter(|value| value.is_object())
    else {
        return (None, Vec::new());
    };
    let Some(repos) = section
        .get("eden_backing_repo")
        .and_then(Value::as_array)
        .filter(|repos| !repos.is_empty())
    else {
        return (None, Vec::new());
    };
    let mount_point = if section.get("mount_at").and_then(Value::as_str) == Some("worktrees_dir") {
        worktrees.to_path_buf()
    } else {
        crate::worktrees_image::image_mount_dir(control)
    };
    let root = mount_point.join(crate::worktrees_image::EDEN_BACKING_SUBDIR);
    let paths = repos
        .iter()
        .filter_map(|pair| pair.as_array())
        .filter_map(|pair| pair.get(1).and_then(Value::as_str))
        .map(|suffix| root.join(suffix))
        .collect();
    (Some(root), paths)
}

pub(crate) fn load_cfg(
    root: Option<&Path>,
    machine_override: Option<&str>,
) -> Result<(Cfg, String)> {
    let (cfg, selected, _config) = load_cfg_with_config(root, machine_override)?;
    Ok((cfg, selected))
}

/// As `load_cfg`, plus the validated payload from the same read. A
/// caller that needs both must use this: loading the file twice lets
/// admission numbers come from a different version than the SHA the
/// mutation locks gate on.
pub(crate) fn load_cfg_with_config(
    root: Option<&Path>,
    machine_override: Option<&str>,
) -> Result<(Cfg, String, Value)> {
    let (config, config_sha256) =
        crate::config_validate::load_config_with_sha(root, machine_override)?;
    let text = |key: &str| -> Result<String> {
        config
            .get(key)
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| format!("validated configuration is missing {key}"))
    };
    let selected = text("machine")?;
    let control_path = PathBuf::from(text("control")?);
    let worktrees_path = PathBuf::from(text("worktrees")?);
    let (eden_backing_root, eden_backing_paths) =
        eden_backing_config(&config, &control_path, &worktrees_path);
    let worktrees_image = config
        .get("worktrees_image")
        .filter(|value| value.is_object())
        .cloned();
    // Python `worktreesimage.current_state`: the direct mount is the
    // slots directory, otherwise the image beside its parent. This
    // loader never mounts, so an unmounted image simply digests as such.
    let worktrees_image_state = match &worktrees_image {
        None => "disabled".to_owned(),
        Some(image) => {
            let mount_dir =
                if image.get("mount_at").and_then(Value::as_str) == Some("worktrees_dir") {
                    worktrees_path.clone()
                } else {
                    worktrees_path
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
                    .map(|mut items| items.next().is_none())
                    .unwrap_or(false)
            } else {
                true
            };
            crate::worktrees_image::classify_mount(&mount_dir, &entries, exists, empty).to_owned()
        }
    };
    let cfg = Cfg {
        config_sha256,
        root: PathBuf::from(text("root")?),
        worktrees: worktrees_path,
        control: control_path,
        layout: text("layout")?,
        default_remote: text("default_remote")?,
        default_landed_ref: text("default_landed_ref")?,
        machine: selected.clone(),
        harness_repo: config
            .get("harness_repo")
            .and_then(Value::as_str)
            .map(str::to_owned),
        build_cache_root: config
            .get("build_cache_root")
            .and_then(Value::as_str)
            .map(PathBuf::from),
        eden_mount_root: config
            .get("eden_mount_root")
            .and_then(Value::as_str)
            .map(PathBuf::from),
        eden_in_image_mounts: config
            .get("eden_in_image_mounts")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        validate_root: config
            .get("validate_root")
            .and_then(Value::as_str)
            .map(PathBuf::from),
        eden_backing_root,
        eden_backing_paths,
        worktrees_image,
        worktrees_image_state,
        validation_exclusion_roots: config
            .get("validation_exclusion_roots")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(PathBuf::from)
                    .collect()
            })
            .unwrap_or_default(),
        remote_ssh_commands: config
            .get("remote_ssh_commands")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default(),
    };
    Ok((cfg, selected, config))
}

/// Read and validate `ACTIVE.<machine>.json` under a project's control
/// directory, printing the normalized state document.
pub(crate) fn parse_state(root: Option<&Path>, machine_override: Option<&str>) -> Result<Value> {
    Ok(parse_state_ordered(root, machine_override)?.0)
}

/// Like `parse_state`, but also return each record's identity in the
/// order the records appear in the shard. One shard is the whole row
/// set here, so the #2698 root-change refusal applies to it.
pub(crate) fn parse_state_ordered(
    root: Option<&Path>,
    machine_override: Option<&str>,
) -> Result<(Value, Vec<RecordOrder>)> {
    let (cfg, active, order) = parse_state_ordered_inner(root, machine_override)?;
    assert_validate_root_config_matches_rows(&cfg, &active)?;
    Ok((active, order))
}

/// `parse_state_ordered` without the root-change refusal, for a
/// caller loading every shard (and, on the global paths, every
/// archive) before it guards the final set once (#2698).
pub(crate) fn parse_state_ordered_unguarded(
    root: Option<&Path>,
    machine_override: Option<&str>,
) -> Result<(Value, Vec<RecordOrder>)> {
    let (_cfg, active, order) = parse_state_ordered_inner(root, machine_override)?;
    Ok((active, order))
}

fn parse_state_ordered_inner(
    root: Option<&Path>,
    machine_override: Option<&str>,
) -> Result<(Cfg, Value, Vec<RecordOrder>)> {
    let (cfg, selected) = load_cfg(root, machine_override)?;
    validate_name(&selected, "machine")?;
    let path = cfg.control.join(format!("ACTIVE.{selected}.json"));
    refuse_symlink(&path, "active state")?;
    let text = std::fs::read_to_string(&path).map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            format!("missing active state: {}", path.display())
        } else {
            format!("cannot read active state {}: {error}", path.display())
        }
    })?;
    let value: Value = serde_json::from_str(&text)
        .map_err(|error| format!("active state is malformed JSON: {error}"))?;
    let (active, order) = active_from_obj(&cfg, &value, &selected, &path.to_string_lossy())?;
    Ok((cfg, active, order))
}

/// A nested-layout fixture configuration for unit tests.
#[cfg(test)]
pub(crate) fn test_cfg(root: PathBuf) -> Cfg {
    Cfg {
        worktrees: root.join("worktrees"),
        control: root.join("worktrees"),
        layout: "nested".to_owned(),
        default_remote: "origin".to_owned(),
        default_landed_ref: "refs/remotes/origin/main".to_owned(),
        machine: "node-a".to_owned(),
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
        root,
    }
}

#[cfg(test)]
mod build_cache_admission_tests {
    use super::*;

    #[test]
    fn an_unvalidated_section_refuses_instead_of_failing_open() {
        let valid = json!({"build_cache_admission": {
            "semantics": "marginal-only",
            "new_step_floor_bytes": 197,
            "pause_floor_bytes": 195,
            "hard_stop_floor_bytes": 190,
            "agent_reservation_bytes": 128,
            "validate_reservation_bytes": 64,
        }});
        let admission = build_cache_admission(&valid)
            .expect("valid")
            .expect("configured");
        assert_eq!(admission.new_step_floor_bytes, 197);
        assert_eq!(admission.validate_reservation_bytes, 64);
        assert!(build_cache_admission(&json!({})).expect("absent").is_none());
        // Every shape a caller could hand over without validation:
        // none of them may read as a zero floor.
        for broken in [
            json!({"build_cache_admission": {}}),
            json!({"build_cache_admission": "soon"}),
            json!({"build_cache_admission": {
                "new_step_floor_bytes": 197, "pause_floor_bytes": 195,
                "hard_stop_floor_bytes": 190, "agent_reservation_bytes": 128,
                "validate_reservation_bytes": 64,
            }}),
            json!({"build_cache_admission": {
                "semantics": "aggregate-ledger",
                "new_step_floor_bytes": 197, "pause_floor_bytes": 195,
                "hard_stop_floor_bytes": 190, "agent_reservation_bytes": 128,
                "validate_reservation_bytes": 64,
            }}),
            json!({"build_cache_admission": {
                "semantics": "marginal-only",
                "new_step_floor_bytes": 0, "pause_floor_bytes": 195,
                "hard_stop_floor_bytes": 190, "agent_reservation_bytes": 128,
                "validate_reservation_bytes": 64,
            }}),
            json!({"build_cache_admission": {
                "semantics": "marginal-only",
                "new_step_floor_bytes": "197", "pause_floor_bytes": 195,
                "hard_stop_floor_bytes": 190, "agent_reservation_bytes": 128,
                "validate_reservation_bytes": 64,
            }}),
            json!({"build_cache_admission": {
                "semantics": "marginal-only",
                "new_step_floor_bytes": 197, "pause_floor_bytes": 197,
                "hard_stop_floor_bytes": 190, "agent_reservation_bytes": 128,
                "validate_reservation_bytes": 64,
            }}),
            json!({"build_cache_admission": {
                "semantics": "marginal-only", "surprise": 1,
                "new_step_floor_bytes": 197, "pause_floor_bytes": 195,
                "hard_stop_floor_bytes": 190, "agent_reservation_bytes": 128,
                "validate_reservation_bytes": 64,
            }}),
        ] {
            let error = build_cache_admission(&broken)
                .err()
                .expect("a malformed section must refuse");
            assert!(error.contains("refusing rather than"), "{error}");
        }
    }

    #[test]
    fn the_configured_real_scale_lines_judge_both_reservations() {
        // Configured values, not code defaults: 197e9 new-step, 195e9
        // pause, 190e9 hard stop, a 64 GiB validate cache and a
        // 128 GiB lane cache. Pause and hard-stop come out as reported
        // states here and nowhere else, since no monitor enforces them.
        const NEW_STEP: i64 = 197_000_000_000;
        const PAUSE: i64 = 195_000_000_000;
        const HARD_STOP: i64 = 190_000_000_000;
        const LANE: i64 = 128 * 1024 * 1024 * 1024;
        const VALIDATE: i64 = 64 * 1024 * 1024 * 1024;
        assert_eq!((VALIDATE, LANE), (68_719_476_736, 137_438_953_472));
        let configured = json!({"build_cache_admission": {
            "semantics": "marginal-only",
            "new_step_floor_bytes": NEW_STEP,
            "pause_floor_bytes": PAUSE,
            "hard_stop_floor_bytes": HARD_STOP,
            "agent_reservation_bytes": LANE,
            "validate_reservation_bytes": VALIDATE,
        }});
        let admission = build_cache_admission(&configured)
            .expect("valid")
            .expect("configured");
        for (free, state) in [
            (HARD_STOP - 1, "hard-stop"),
            (HARD_STOP, "pause"),
            (PAUSE - 1, "pause"),
            (PAUSE, "no-new-step"),
            (NEW_STEP - 1, "no-new-step"),
            (NEW_STEP, "healthy"),
        ] {
            assert_eq!(build_cache_disk_state(&admission, free), state, "{free}");
        }
        for reservation in [VALIDATE, LANE] {
            let needed = NEW_STEP + reservation;
            // Exactly on the floor, 10.4e9 above it, and one byte
            // short all refuse; equality with the whole sum fits.
            for free in [NEW_STEP, 207_400_000_000, needed - 1] {
                assert!(
                    !build_cache_reservation_fits(NEW_STEP, reservation, free),
                    "{reservation} at {free}"
                );
            }
            assert!(build_cache_reservation_fits(NEW_STEP, reservation, needed));
        }
        assert_eq!(NEW_STEP + VALIDATE, 265_719_476_736);
        assert_eq!(NEW_STEP + LANE, 334_438_953_472);
    }
}

#[cfg(test)]
mod eden_mount_tests {
    use super::*;

    fn cfg(root: PathBuf, mount_root: Option<PathBuf>) -> Cfg {
        Cfg {
            worktrees: root.join("worktrees"),
            control: root.join("worktrees"),
            layout: "nested".to_owned(),
            default_remote: "origin".to_owned(),
            default_landed_ref: "refs/remotes/origin/main".to_owned(),
            machine: "node-a".to_owned(),
            harness_repo: None,
            build_cache_root: None,
            eden_mount_root: mount_root,
            eden_in_image_mounts: false,
            validate_root: None,
            eden_backing_root: None,
            eden_backing_paths: Vec::new(),
            validation_exclusion_roots: Vec::new(),
            remote_ssh_commands: Vec::new(),
            config_sha256: String::new(),
            worktrees_image: None,
            worktrees_image_state: "disabled".to_owned(),
            root,
        }
    }

    fn eden_record(path: String) -> RecordRec {
        RecordRec {
            slot: "eden-a".to_owned(),
            agent: "agent-eden".to_owned(),
            task: "task-1".to_owned(),
            purpose: "testing".to_owned(),
            slot_type: "agent".to_owned(),
            machine: "node-a".to_owned(),
            generation: 1,
            created_at: "2026-11-16T00:00:00Z".to_owned(),
            layout: None,
            owner: None,
            checkouts: vec![CheckoutRec {
                name: "main".to_owned(),
                path,
                // A host backing, not a project sibling: a sibling
                // spelling passes the Git rule and hid #3195 here.
                repository: "/host/eden-backing/repo".to_owned(),
                remote: "eden".to_owned(),
                landed_ref: "refs/remotes/eden/main".to_owned(),
                vcs: "eden".to_owned(),
                unknown_fields: Vec::new(),
            }],
            import_source: None,
            normalized: Value::Null,
            unknown_fields: Vec::new(),
        }
    }

    #[test]
    fn outside_eden_mount_record_is_accepted() {
        let root = PathBuf::from("/tmp/wrkslots-test/project");
        let mount_root = PathBuf::from("/tmp/wrkslots-test/eden-mounts");
        let config = cfg(root, Some(mount_root.clone()));
        let mount = mount_root.join("agent").join("eden-a");
        assert_eq!(eden_mount_path(&config, "eden-a", "agent"), mount);
        assert_record_paths(&config, &eden_record(mount.to_string_lossy().into_owned()))
            .expect("outside mount record");
        // The in-slot row a pre-#1730 create left keeps the same host
        // backing, and the loader must accept it the same way.
        assert_record_paths(
            &config,
            &eden_record("worktrees/eden-a/checkout".to_owned()),
        )
        .expect("in-slot eden record");
    }

    #[test]
    fn validate_root_record_uses_absolute_scratch_spelling() {
        let root = PathBuf::from("/tmp/wrkslots-test/project");
        let scratch = PathBuf::from("/tmp/wrkslots-test/scratch");
        let mut config = cfg(root.clone(), None);
        config.validate_root = Some(scratch.clone());
        assert_eq!(
            slot_directory(&config, "v1", "validate").expect("validate slot"),
            scratch.join("v1")
        );
        assert_eq!(
            slot_directory(&config, "a1", "agent").expect("agent slot"),
            root.join("worktrees").join("a1")
        );
        let raw = scratch.join("v1").join("checkout");
        assert_eq!(
            stored_path_reference(&config, &raw.to_string_lossy(), "checkout path")
                .expect("scratch checkout"),
            raw
        );
        assert!(stored_path_reference(&config, "/elsewhere/checkout", "checkout path").is_err());
    }

    #[test]
    fn validate_root_unset_or_changed_refuses_by_name() {
        let root = PathBuf::from("/tmp/wrkslots-test/project");
        let scratch = PathBuf::from("/tmp/wrkslots-test/scratch");
        let checkout_path = scratch.join("slot-a").join("checkout");
        let mut record = json!({
            "slot": "slot-a",
            "agent": "agent-a",
            "task": "task",
            "purpose": "testing",
            "slot_type": "validate",
            "machine": "node-a",
            "generation": 1,
            "created_at": "2026-11-07T00:00:00Z",
            "heartbeat_at": "2026-11-07T00:00:00Z",
            "heartbeat_ttl_seconds": 60,
            "owner": null,
            "coordinator_lease": {
                "pid": 1, "start_ticks": 1, "boot_id": "boot",
                "host_id": "host", "cgroup_path": "/"
            },
            "coordinator_recovery_note": null,
            "handoff": null,
            "validate_root": scratch.to_string_lossy(),
            "checkouts": [{
                "name": "checkout",
                "path": checkout_path.to_string_lossy(),
                "repository": "../upstream",
                "branch": "main",
                "start_point": "a".repeat(40),
                "remote": "origin",
                "remote_url_sha256": "b".repeat(64),
                "landed_ref": "refs/remotes/origin/main",
                "head": "a".repeat(40),
                "containing_remote_refs": ["refs/remotes/origin/main"],
                "vcs": "git"
            }]
        });
        record["checkouts"][0]["start_point"] = json!("a".repeat(40));
        record["checkouts"][0]["head"] = json!("a".repeat(40));
        record["checkouts"][0]["remote_url_sha256"] = json!("b".repeat(64));
        let state = json!({
            "schema": 2, "machine": "node-a", "revision": 1, "slots": [record]
        });
        let mut matching = cfg(root.clone(), None);
        matching.validate_root = Some(scratch.clone());
        assert!(
            active_from_obj(&matching, &state, "node-a", "active").is_ok(),
            "matching root loads"
        );
        // Decoding itself never guards (history, unloaded peers);
        // the final-row-set refusal does, unset and changed alike.
        let unset = cfg(root.clone(), None);
        let (decoded, _) =
            active_from_obj(&unset, &state, "node-a", "active").expect("history decodes");
        let err =
            assert_validate_root_config_matches_rows(&unset, &decoded).expect_err("unset refuses");
        assert!(err.contains("references validation root"), "{err}");
        let mut changed = cfg(root, None);
        changed.validate_root = Some(PathBuf::from("/tmp/wrkslots-test/other"));
        let err = assert_validate_root_config_matches_rows(&changed, &decoded)
            .expect_err("changed refuses");
        assert!(err.contains("references validation root"), "{err}");
    }

    #[test]
    fn eden_path_outside_the_mount_root_is_refused() {
        let root = PathBuf::from("/tmp/wrkslots-test/project");
        let config = cfg(root, Some(PathBuf::from("/tmp/wrkslots-test/eden-mounts")));
        assert!(
            assert_record_paths(&config, &eden_record("/elsewhere/checkout".to_owned())).is_err()
        );
        assert!(stored_path_reference(&config, "/elsewhere/checkout", "checkout path").is_err());
    }

    /// #2102: the configured in-image backing stands alongside direct
    /// siblings for a stored repository; every other external path is
    /// still refused, in both stored-path spellings.
    #[test]
    fn configured_eden_backing_is_accepted_and_external_refused() {
        let root = PathBuf::from("/tmp/wrkslots-test/project");
        // Binds layout: control == worktrees here, so the mount is
        // <control>/.slots-image and the backing root lives under it.
        let backing_root = root
            .join("worktrees")
            .join(".slots-image")
            .join(".eden-backing");
        let backing = backing_root.join("source-repo");
        let mut config = cfg(root.clone(), None);
        config.eden_backing_root = Some(backing_root.clone());
        config.eden_backing_paths = vec![backing.clone()];

        let raw = backing.to_string_lossy().into_owned();
        let (stored, unresolved, allowed_root) =
            stored_repository_parts(&config, &raw).expect("configured backing");
        assert_eq!(stored, raw);
        assert_eq!(unresolved, backing);
        assert_eq!(allowed_root, backing_root);
        std::fs::create_dir_all(&backing).expect("seed backing directory");
        let (stored, resolved) =
            crate::finish_write::stored_repository_path(&config, &raw).expect("resolved backing");
        assert_eq!(stored, raw);
        assert_eq!(resolved, backing.canonicalize().expect("canonical backing"));
        let _ = std::fs::remove_dir_all(root.join("worktrees").join(".slots-image"));

        let unconfigured_raw = backing_root
            .join("unconfigured")
            .to_string_lossy()
            .into_owned();
        for refused in ["/elsewhere/repo", unconfigured_raw.as_str()] {
            let error = stored_repository_parts(&config, refused)
                .expect_err("non-configured external path");
            assert!(
                error.contains("must name one direct sibling"),
                "unexpected refusal: {error}"
            );
            assert!(crate::finish_write::stored_repository_path(&config, refused).is_err());
        }

        // Without a configured backing, the same absolute path refuses.
        let unconfigured = cfg(root, None);
        let error = stored_repository_parts(&unconfigured, &raw)
            .expect_err("backing path without configuration");
        assert!(error.contains("must name one direct sibling"));
    }

    #[test]
    fn create_journal_slot_derives_only_one_known_base() {
        let root = PathBuf::from("/tmp/wrkslots-test/project");
        let scratch = PathBuf::from("/tmp/wrkslots-test/scratch");
        let mut config = cfg(root.clone(), None);
        config.validate_root = Some(scratch.clone());
        let planned = |destination: &str| vec![json!({"name": "repo", "destination": destination})];
        assert_eq!(
            create_journal_slot(
                &config,
                "leg01",
                "validate",
                &planned("worktrees/validate/leg01/repo"),
                None
            ),
            Some((root.join("worktrees/validate/leg01"), None))
        );
        assert_eq!(
            create_journal_slot(
                &config,
                "val01",
                "validate",
                &planned("/tmp/wrkslots-test/scratch/val01/repo"),
                None
            ),
            Some((
                scratch.join("val01"),
                Some(scratch.to_string_lossy().into_owned())
            ))
        );
        // Flat destinations name the slot itself.
        assert_eq!(
            create_journal_slot(
                &config,
                "leg01",
                "validate",
                &planned("worktrees/validate/leg01"),
                Some("flat")
            ),
            Some((root.join("worktrees/validate/leg01"), None))
        );
        let mixed = vec![
            json!({"name": "repo", "destination": "worktrees/validate/leg01/repo"}),
            json!({"name": "other", "destination": "/tmp/wrkslots-test/scratch/leg01/other"}),
        ];
        assert_eq!(
            create_journal_slot(&config, "leg01", "validate", &mixed, None),
            None
        );
        assert_eq!(
            create_journal_slot(&config, "leg01", "validate", &[], None),
            None
        );
        assert_eq!(
            create_journal_slot(&config, "a1", "agent", &[], None),
            Some((root.join("worktrees/a1"), None))
        );
        // Changed/unset scratch refuses by name, first planned item.
        let unset = cfg(root, None);
        assert_eq!(
            require_create_journal_slot(&unset, "val01", "validate", &planned("/tmp/wrkslots-test/scratch/val01/repo"), None)
                .expect_err("unset scratch journal"),
            "create journal destination for repo does not match slot val01 under legacy /tmp/wrkslots-test/project/worktrees/validate or configured validate_root unset: '/tmp/wrkslots-test/scratch/val01/repo'; restore the validate_root the journal was created under, or repair the journal"
        );
    }

    #[test]
    fn census_roots_order_and_recorded_root_decoding() {
        let root = PathBuf::from("/tmp/wrkslots-test/project");
        let mut config = cfg(root.clone(), None);
        config.validate_root = Some(PathBuf::from("/tmp/wrkslots-test/scratch"));
        assert_eq!(
            crate::storage_state::slot_census_roots(&config),
            vec![
                ("agent".to_string(), root.join("worktrees")),
                ("validate".to_string(), root.join("worktrees/validate")),
                (
                    "validate".to_string(),
                    PathBuf::from("/tmp/wrkslots-test/scratch")
                ),
            ]
        );
        assert!(crate::storage_state::is_validate_storage_entry(
            &config,
            &root.join("worktrees/validate")
        ));
        for bad in ["relative", "", "/", "/a/b/", "/a//b", "/a/./b", "/a/../b"] {
            let error = decode_recorded_validate_root(Some(&json!(bad)), "row", "validate")
                .expect_err("noncanonical");
            assert!(
                error.starts_with("row.validate_root must be a canonical absolute path: '"),
                "{error}"
            );
        }
        assert_eq!(
            decode_recorded_validate_root(Some(&Value::Null), "row", "agent").expect("null"),
            None
        );
        assert_eq!(
            decode_recorded_validate_root(None, "row", "validate").expect("absent"),
            None
        );
        assert!(
            decode_recorded_validate_root(Some(&json!(5)), "row", "validate")
                .expect_err("type")
                .contains("must be a string")
        );
        assert!(
            decode_recorded_validate_root(Some(&json!("/a/b")), "row", "agent")
                .expect_err("agent")
                .contains("belongs only on a validate row")
        );
        assert_eq!(
            decode_recorded_validate_root(Some(&json!("/gone/scratch")), "row", "validate")
                .expect("gone root"),
            Some(PathBuf::from("/gone/scratch"))
        );
    }
    #[test]
    fn root_change_names_the_sorted_first_root() {
        let config = cfg(PathBuf::from("/tmp/wrkslots-test/project"), None);
        // Across documents too: the early shard's z root and the
        // a root's later slot in file order rename nothing.
        let early = json!({"slots": [
            {"slot": "z1", "slot_type": "validate", "validate_root": "/z-scratch"},
            {"slot": "a2", "slot_type": "validate", "validate_root": "/a-scratch"},
        ]});
        let late = json!({"slots": [
            {"slot": "a1", "slot_type": "validate", "validate_root": "/a-scratch"},
            {"slot": "legacy", "slot_type": "validate"},
        ]});
        let error = assert_validate_root_config_matches_documents(&config, &[early, late])
            .expect_err("unset");
        assert!(
            error.contains("slot 'a1' references validation root /a-scratch"),
            "{error}"
        );
        // A raw row's traversal root or name never resolves.
        for record in [
            json!({"slot": "v1", "slot_type": "validate", "validate_root": "/s/x/../y"}),
            json!({"slot": "../v1", "slot_type": "validate", "validate_root": "/s"}),
            json!({"slot": "v1", "slot_type": "validate", "validate_root": 5}),
        ] {
            let slot = record["slot"].as_str().unwrap().to_string();
            assert!(record_value_slot_directory(&config, &slot, "validate", &record).is_err());
        }
    }
}
