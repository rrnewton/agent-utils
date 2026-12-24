//! Host-limits file: parsing, precedence, and hard admission
//! bounds (#1754, S5 step 3e).
//!
//! One module owns the host-limits file, mirroring the Python
//! edition's `host_limits.py` parser and fallback rules: the
//! file names host-wide ceilings and floors; a missing file is
//! limp mode (conservative built-ins, a warning on every run,
//! an error only in `run doctor`), never a refusal. Malformed
//! values fall back per key; the slot-filesystem floor falls
//! back to the stricter of its two bounds. Unparseable TOML, an
//! unusable file, or a bad version discards the whole file.
//!
//! What this slice charges in admission is deliberately only
//! the hard bounds: the concurrency ceiling, the
//! cleanup-pending bound, and the disk floor. The sampled
//! CPU/memory headroom decision and the `run_scope.*` box
//! ceilings are parsed, recorded, and reported by `run
//! doctor`, but NOT enforced: charging un-enforced quotas
//! would be dishonest, and sampled admission would refuse
//! ordinary work on exactly the hot hosts this tool must
//! tolerate. They land with a real run scope (its own slice).
//! Sweep deletions defer through the generic defer surface
//! mirrored here (measurement holds + quiet command,
//! fail-closed), as in the Python edition.

use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// One gibibyte in bytes.
pub const GIB: u64 = 1024 * 1024 * 1024;
/// Default free-space floor for slot filesystems (50 GiB).
pub const DEFAULT_FLOOR_BYTES: u64 = 50 * GIB;
/// Environment variable naming the host-limits config file.
pub const ENV_HOST_LIMITS_CONFIG: &str = "AGENT_UTILS_HOST_LIMITS_CONFIG";

const BUILTIN_MAX_CONCURRENT: u64 = 1;
const BUILTIN_CLEANUP_PENDING_MAX: u64 = 1;
const BUILTIN_CPU_QUOTA_CPUS: u64 = 16;
const BUILTIN_PIDS_MAX: u64 = 16384;

const KNOWN_KEYS: [&str; 8] = [
    "version",
    "admission.max_concurrent_validation_runs",
    "admission.cleanup_pending_max",
    "admission.slot_fs_min_free_bytes",
    "run_scope.cpu_quota_cpus",
    "run_scope.memory_max_bytes",
    "run_scope.pids_max",
    "paths.state_root",
];

/// Which reader is loading: each validates only its own keys,
/// so a malformed key outside a reader's set cannot change
/// that reader's effective values.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Reader {
    /// The gate runner admitting a validation run.
    Run,
    /// The cleanup sweep reaping finished runs.
    Sweep,
    /// The doctor reporting effective limits.
    Doctor,
}

impl Reader {
    fn wants(self, key: &str) -> bool {
        match self {
            Reader::Sweep => matches!(
                key,
                "version" | "admission.cleanup_pending_max" | "paths.state_root"
            ),
            Reader::Run | Reader::Doctor => KNOWN_KEYS.contains(&key),
        }
    }
}

/// Effective host limits after precedence and fallback rules.
#[derive(Clone, Debug)]
pub struct HostLimits {
    /// The config file the values were read from.
    pub path: PathBuf,
    /// Whether that file exists.
    pub file_present: bool,
    /// The config schema version.
    pub version: u64,
    /// Host cap on concurrent validation runs.
    pub max_concurrent_validation_runs: u64,
    /// Host cap on pending cleanup debt.
    pub cleanup_pending_max: u64,
    /// Minimum free bytes required on a slot filesystem.
    pub slot_fs_min_free_bytes: u64,
    /// CPU quota for one run scope, in whole CPUs.
    pub cpu_quota_cpus: u64,
    /// Memory cap for one run scope, in bytes.
    pub memory_max_bytes: u64,
    /// PID cap for one run scope.
    pub pids_max: u64,
    /// Directory holding run state.
    pub state_root: PathBuf,
    /// Which source supplied each effective value.
    pub sources: BTreeMap<String, String>,
    /// Non-fatal problems found while loading.
    pub warnings: Vec<String>,
    /// Fatal problems found while loading.
    pub errors: Vec<String>,
    /// Config keys this reader does not know.
    pub unknown_keys: Vec<String>,
}

impl HostLimits {
    /// Effective values with sources, for doctor and sidecars
    /// (the Python `as_dict` shape).
    pub fn as_json(&self) -> Value {
        serde_json::json!({
            "path": self.path.display().to_string(),
            "file_present": self.file_present,
            "version": self.version,
            "admission.max_concurrent_validation_runs": self.max_concurrent_validation_runs,
            "admission.cleanup_pending_max": self.cleanup_pending_max,
            "admission.slot_fs_min_free_bytes": self.slot_fs_min_free_bytes,
            "run_scope.cpu_quota_cpus": self.cpu_quota_cpus,
            "run_scope.memory_max_bytes": self.memory_max_bytes,
            "run_scope.pids_max": self.pids_max,
            "paths.state_root": self.state_root.display().to_string(),
            "sources": self.sources,
            "warnings": self.warnings,
            "errors": self.errors,
            "unknown_keys": self.unknown_keys,
        })
    }
}

fn home_dir() -> PathBuf {
    match std::env::var_os("HOME") {
        Some(home) if !home.is_empty() => PathBuf::from(home),
        _ => PathBuf::from("~"),
    }
}

/// Expand a leading `~` or `~/` against $HOME (the forms the
/// host file uses; `~user` is left as-is and then fails the
/// absoluteness check, falling back like any malformed path).
fn expand_user(raw: &str) -> PathBuf {
    if raw == "~" {
        home_dir()
    } else if let Some(rest) = raw.strip_prefix("~/") {
        home_dir().join(rest)
    } else {
        PathBuf::from(raw)
    }
}

fn default_state_root() -> PathBuf {
    home_dir().join(".local/state/agent-utils/local-ci-hub")
}

/// The consulted host-limits path; the env hook selects a
/// path only.
pub fn host_limits_path() -> PathBuf {
    match std::env::var_os(ENV_HOST_LIMITS_CONFIG) {
        Some(raw) if !raw.is_empty() => expand_user(&raw.to_string_lossy()),
        _ => home_dir().join(".local/etc/agent-utils/host-limits.toml"),
    }
}

/// MemTotal in bytes from /proc/meminfo text (0 when absent).
pub fn mem_total_bytes_from(meminfo: &str) -> u64 {
    for line in meminfo.lines() {
        if let Some(rest) = line.strip_prefix("MemTotal:") {
            if let Some(kb) = rest.split_whitespace().next() {
                return kb.parse::<u64>().map(|v| v * 1024).unwrap_or(0);
            }
        }
    }
    0
}

/// MemAvailable in bytes, falling back to MemFree (0 absent).
pub fn mem_available_bytes_from(meminfo: &str) -> u64 {
    let mut available = None;
    let mut free = None;
    for line in meminfo.lines() {
        let mut parts = line.split_whitespace();
        match (parts.next(), parts.next()) {
            (Some("MemAvailable:"), Some(kb)) => {
                available = kb.parse::<u64>().ok().map(|v| v * 1024)
            }
            (Some("MemFree:"), Some(kb)) => free = kb.parse::<u64>().ok().map(|v| v * 1024),
            _ => {}
        }
    }
    available.or(free).unwrap_or(0)
}

fn read_meminfo() -> String {
    std::fs::read_to_string("/proc/meminfo").unwrap_or_default()
}

/// Total physical memory in bytes, from /proc/meminfo.
pub fn mem_total_bytes() -> u64 {
    mem_total_bytes_from(&read_meminfo())
}

/// Available physical memory in bytes, from /proc/meminfo.
pub fn mem_available_bytes() -> u64 {
    mem_available_bytes_from(&read_meminfo())
}

/// 1-minute load average parsed from /proc/loadavg text, or None
/// when absent or malformed.
pub fn loadavg_1m_from(text: &str) -> Option<f64> {
    let token = text.split_whitespace().next()?;
    let value = token.parse::<f64>().ok()?;
    if value.is_finite() && value >= 0.0 {
        Some(value)
    } else {
        None
    }
}

/// 1-minute load average from /proc/loadavg, or None when
/// unreadable or malformed.
pub fn loadavg_1m() -> Option<f64> {
    let text = std::fs::read_to_string("/proc/loadavg").ok()?;
    loadavg_1m_from(&text)
}

/// (free bytes for unprivileged users, total bytes) of the
/// filesystem holding `path`, or None when unmeasurable.
pub fn fs_free_total(path: &Path) -> Option<(u64, u64)> {
    let cpath = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).ok()?;
    // SAFETY: statvfs into a zeroed struct on a NUL-terminated path.
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::statvfs(cpath.as_ptr(), &mut stat) };
    if rc != 0 {
        return None;
    }
    Some((
        (stat.f_bavail as u64).saturating_mul(stat.f_frsize as u64),
        (stat.f_blocks as u64).saturating_mul(stat.f_frsize as u64),
    ))
}

/// Total bytes of the slot filesystem, or None.
pub fn slot_total_bytes(slot_root: &Path) -> Option<u64> {
    fs_free_total(slot_root).map(|(_, total)| total)
}

/// Free bytes on the state filesystem, with its components
/// (the Python `measure_free_bytes` plain form).
pub fn measure_free_bytes(slot_root: &Path) -> (u64, Value) {
    let mut components = serde_json::json!({"measured_path": slot_root.display().to_string()});
    match fs_free_total(slot_root) {
        Some((free, total)) => {
            components["slot_fs_free_bytes"] = serde_json::json!(free);
            components["slot_fs_total_bytes"] = serde_json::json!(total);
            (free, components)
        }
        None => (0, components),
    }
}

fn builtins(mem_total: u64) -> HostLimits {
    let mut sources = BTreeMap::new();
    for key in KNOWN_KEYS {
        sources.insert(key.to_owned(), "built-in".to_owned());
    }
    HostLimits {
        path: PathBuf::new(),
        file_present: false,
        version: 1,
        max_concurrent_validation_runs: BUILTIN_MAX_CONCURRENT,
        cleanup_pending_max: BUILTIN_CLEANUP_PENDING_MAX,
        slot_fs_min_free_bytes: DEFAULT_FLOOR_BYTES,
        cpu_quota_cpus: BUILTIN_CPU_QUOTA_CPUS,
        memory_max_bytes: if mem_total > 0 { mem_total / 8 } else { 0 },
        pids_max: BUILTIN_PIDS_MAX,
        state_root: default_state_root(),
        sources,
        warnings: Vec::new(),
        errors: Vec::new(),
        unknown_keys: Vec::new(),
    }
}

/// Flatten a parsed TOML document the Python way: `version`
/// plus dotted `admission.*` / `run_scope.*` / `paths.*` keys,
/// with unknown tables flattened dotted too (and a non-table
/// known table flattened to its bare name, an unknown key).
fn flatten(data: &toml::Value) -> BTreeMap<String, toml::Value> {
    let mut flat = BTreeMap::new();
    let Some(table) = data.as_table() else {
        return flat;
    };
    if let Some(version) = table.get("version") {
        flat.insert("version".to_owned(), version.clone());
    }
    for name in ["admission", "run_scope", "paths"] {
        match table.get(name) {
            Some(toml::Value::Table(sub)) => {
                for (key, value) in sub {
                    flat.insert(format!("{name}.{key}"), value.clone());
                }
            }
            Some(value) => {
                flat.insert(name.to_owned(), value.clone());
            }
            None => {}
        }
    }
    for (key, value) in table {
        if matches!(
            key.as_str(),
            "version" | "admission" | "run_scope" | "paths"
        ) {
            continue;
        }
        match value {
            toml::Value::Table(sub) => {
                for (sub_key, sub_value) in sub {
                    flat.insert(format!("{key}.{sub_key}"), sub_value.clone());
                }
            }
            _ => {
                flat.insert(key.clone(), value.clone());
            }
        }
    }
    flat
}

/// Malformed-floor fallback: the stricter (larger) bound.
fn stricter_floor(slot_total_bytes: Option<u64>) -> u64 {
    match slot_total_bytes {
        Some(total) if total > 0 => DEFAULT_FLOOR_BYTES.max(total / 10),
        _ => DEFAULT_FLOOR_BYTES,
    }
}

/// Problems with a state root that exists; empty means
/// acceptable. A root that does not exist yet reports none
/// (the engine creates it owned by the running user).
pub fn check_state_root(path: &Path) -> Vec<String> {
    use std::os::unix::fs::MetadataExt;
    let info = match std::fs::symlink_metadata(path) {
        Ok(info) => info,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(e) => {
            return vec![format!(
                "state root {} cannot be inspected: {e}",
                path.display()
            )]
        }
    };
    let mut problems = Vec::new();
    if info.file_type().is_symlink() {
        problems.push(format!("state root {} is a symlink", path.display()));
    }
    // SAFETY: getuid is a plain query.
    if info.uid() != unsafe { libc::getuid() } {
        problems.push(format!(
            "state root {} is not owned by the running user",
            path.display()
        ));
    }
    if info.mode() & 0o777 != 0o700 {
        problems.push(format!("state root {} mode is not 0700", path.display()));
    }
    problems
}

/// Load effective limits for one reader, consulting `path`
/// (the env-selected path when None). `slot_total` feeds the
/// stricter floor fallback only.
pub fn load_effective_at(
    path: &Path,
    reader: Reader,
    mem_total: u64,
    slot_total: Option<u64>,
) -> HostLimits {
    use std::os::unix::fs::MetadataExt;
    let mut eff = builtins(mem_total);
    eff.path = path.to_path_buf();
    if !path.exists() {
        eff.warnings.push(format!(
            "missing host-limits file {}; running on built-in limp limits",
            path.display()
        ));
        eff.errors
            .push(format!("missing host-limits file: {}", path.display()));
        return eff;
    }
    eff.file_present = true;
    let info = match std::fs::symlink_metadata(path) {
        Ok(info) => info,
        Err(e) => {
            eff.warnings.push(format!(
                "host-limits file {} unusable ({e}); built-ins apply",
                path.display()
            ));
            eff.errors
                .push(format!("host-limits file {} unusable: {e}", path.display()));
            return eff;
        }
    };
    if info.file_type().is_symlink() || !info.is_file() || (info.mode() & 0o022) != 0 {
        eff.warnings.push(format!(
            "host-limits file {} is symlinked, not regular, or writable \
             beyond its owner; built-ins apply",
            path.display()
        ));
        eff.errors.push(format!(
            "host-limits file {} fails file checks",
            path.display()
        ));
        return eff;
    }
    let data = match std::fs::read_to_string(path)
        .map_err(|e| e.to_string())
        .and_then(|text| text.parse::<toml::Value>().map_err(|e| e.to_string()))
    {
        Ok(data) => data,
        Err(e) => {
            eff.warnings.push(format!(
                "host-limits file {} unparseable ({e}); built-ins apply",
                path.display()
            ));
            eff.errors.push(format!(
                "host-limits file {} unparseable: {e}",
                path.display()
            ));
            return eff;
        }
    };
    if data.as_table().is_none() {
        eff.warnings.push(format!(
            "host-limits file {} is not a table; built-ins apply",
            path.display()
        ));
        eff.errors.push(format!(
            "host-limits file {} is not a table",
            path.display()
        ));
        return eff;
    }
    let flat = flatten(&data);
    eff.unknown_keys = flat
        .keys()
        .filter(|k| !KNOWN_KEYS.contains(&k.as_str()))
        .cloned()
        .collect();
    for key in &eff.unknown_keys {
        eff.warnings.push(format!(
            "unknown host-limits key {key} in {}",
            path.display()
        ));
    }
    let version_ok = matches!(flat.get("version").and_then(|v| v.as_integer()), Some(1));
    if !version_ok {
        let shown = flat
            .get("version")
            .map(|v| v.to_string())
            .unwrap_or_else(|| "None".to_owned());
        eff.warnings.push(format!(
            "host-limits file {} has absent or unsupported version \
             {shown}; built-ins apply",
            path.display()
        ));
        eff.errors.push(format!(
            "host-limits file {}: bad version {shown}",
            path.display()
        ));
        return eff;
    }
    let builtin = builtins(mem_total);
    let take_int = |eff: &mut HostLimits, key: &str, minimum: i64| {
        if !reader.wants(key) {
            return;
        }
        let Some(value) = flat.get(key) else {
            return;
        };
        let parsed = value.as_integer().filter(|v| *v >= minimum);
        match parsed {
            Some(v) => {
                let v = v as u64;
                match key {
                    "admission.max_concurrent_validation_runs" => {
                        eff.max_concurrent_validation_runs = v
                    }
                    "admission.cleanup_pending_max" => eff.cleanup_pending_max = v,
                    "run_scope.cpu_quota_cpus" => eff.cpu_quota_cpus = v,
                    "run_scope.memory_max_bytes" => eff.memory_max_bytes = v,
                    "run_scope.pids_max" => eff.pids_max = v,
                    _ => {}
                }
                eff.sources.insert(key.to_owned(), "file".to_owned());
            }
            None => {
                let default = match key {
                    "admission.max_concurrent_validation_runs" => {
                        builtin.max_concurrent_validation_runs
                    }
                    "admission.cleanup_pending_max" => builtin.cleanup_pending_max,
                    "run_scope.cpu_quota_cpus" => builtin.cpu_quota_cpus,
                    "run_scope.memory_max_bytes" => builtin.memory_max_bytes,
                    _ => builtin.pids_max,
                };
                eff.warnings.push(format!(
                    "host-limits key {key} malformed ({value}) in {}; \
                     built-in {default} applies",
                    path.display()
                ));
                eff.errors.push(format!(
                    "host-limits {}: key {key} malformed: {value}",
                    path.display()
                ));
                eff.sources
                    .insert(key.to_owned(), "built-in (malformed fallback)".to_owned());
            }
        }
    };
    take_int(&mut eff, "admission.max_concurrent_validation_runs", 1);
    take_int(&mut eff, "admission.cleanup_pending_max", 1);
    take_int(&mut eff, "run_scope.cpu_quota_cpus", 1);
    take_int(&mut eff, "run_scope.memory_max_bytes", 1);
    take_int(&mut eff, "run_scope.pids_max", 1);
    if reader.wants("admission.slot_fs_min_free_bytes") {
        if let Some(value) = flat.get("admission.slot_fs_min_free_bytes") {
            match value.as_integer().filter(|v| *v >= 0) {
                Some(v) => {
                    eff.slot_fs_min_free_bytes = v as u64;
                    eff.sources.insert(
                        "admission.slot_fs_min_free_bytes".to_owned(),
                        "file".to_owned(),
                    );
                }
                None => {
                    let fallback = stricter_floor(slot_total);
                    eff.warnings.push(format!(
                        "host-limits key admission.slot_fs_min_free_bytes malformed \
                         ({value}) in {}; stricter fallback {fallback} applies",
                        path.display()
                    ));
                    eff.errors.push(format!(
                        "host-limits {}: key admission.slot_fs_min_free_bytes \
                         malformed: {value}",
                        path.display()
                    ));
                    eff.slot_fs_min_free_bytes = fallback;
                    eff.sources.insert(
                        "admission.slot_fs_min_free_bytes".to_owned(),
                        "built-in (stricter fallback)".to_owned(),
                    );
                }
            }
        }
    }
    if reader.wants("paths.state_root") {
        if let Some(value) = flat.get("paths.state_root") {
            let expanded = value.as_str().map(expand_user);
            match expanded {
                Some(root) if root.is_absolute() => {
                    let problems = check_state_root(&root);
                    if problems.is_empty() {
                        eff.state_root = root;
                        eff.sources
                            .insert("paths.state_root".to_owned(), "file".to_owned());
                    } else {
                        eff.warnings.push(format!(
                            "host-limits paths.state_root {} unusable \
                             ({}); built-in applies",
                            root.display(),
                            problems.join("; ")
                        ));
                        for problem in &problems {
                            eff.errors
                                .push(format!("host-limits {}: {problem}", path.display()));
                        }
                        eff.sources.insert(
                            "paths.state_root".to_owned(),
                            "built-in (malformed fallback)".to_owned(),
                        );
                    }
                }
                _ => {
                    eff.warnings.push(format!(
                        "host-limits key paths.state_root malformed ({value}) in {}; \
                         built-in applies",
                        path.display()
                    ));
                    eff.errors.push(format!(
                        "host-limits {}: key paths.state_root malformed: {value}",
                        path.display()
                    ));
                    eff.sources.insert(
                        "paths.state_root".to_owned(),
                        "built-in (malformed fallback)".to_owned(),
                    );
                }
            }
        }
    }
    eff
}

/// Load effective limits from the consulted path.
pub fn load_effective(reader: Reader, slot_total: Option<u64>) -> HostLimits {
    load_effective_at(&host_limits_path(), reader, mem_total_bytes(), slot_total)
}

/// The state root a loaded project config without an explicit
/// [land] state_dir resolves to: the host file's
/// paths.state_root (or its built-in), for the doctor
/// divergence report and config resolution.
pub fn resolved_state_root() -> PathBuf {
    load_effective(Reader::Run, None).state_root
}

/// Clamp a project request under a host ceiling (the Python
/// `clamp_request`): returns (effective, "host" | "instance").
pub fn clamp_request(requested: Option<u64>, ceiling: u64) -> (u64, &'static str) {
    match requested {
        Some(v) if v <= ceiling => (v, "instance"),
        _ => (ceiling, "host"),
    }
}

/// Hard admission bounds after host/project precedence.
#[derive(Clone, Copy, Debug)]
pub struct AdmissionBounds {
    /// Effective concurrent-run slots after precedence.
    pub slots: u32,
    /// Which source bound the slot count.
    pub slots_bound_by: &'static str,
    /// Refuse when pending cleanup debt reaches this count.
    /// The host K is a refuse-at threshold (Python decide:
    /// P >= K refuses); the Rust project key is an
    /// allowed-count (refuse at project+1). The combined
    /// threshold is the stricter of the two, preserving both.
    pub cleanup_threshold: u64,
    /// Effective slot-filesystem free-space floor in bytes.
    pub disk_floor_bytes: u64,
}

/// Combine project and host admission bounds, stricter wins.
pub fn admission_bounds(
    project_slots: u32,
    project_cleanup: Option<u32>,
    project_floor: u64,
    host: &HostLimits,
) -> AdmissionBounds {
    let (slots, bound_by) = clamp_request(
        Some(u64::from(project_slots)),
        host.max_concurrent_validation_runs,
    );
    let project_threshold = project_cleanup
        .map(|m| u64::from(m).saturating_add(1))
        .unwrap_or(host.cleanup_pending_max);
    AdmissionBounds {
        slots: slots.min(u64::from(u32::MAX)) as u32,
        slots_bound_by: bound_by,
        cleanup_threshold: host.cleanup_pending_max.min(project_threshold),
        disk_floor_bytes: host.slot_fs_min_free_bytes.max(project_floor),
    }
}

/// The hard-bound refusal for one admission attempt, in the
/// Rust reason spellings step 2 landed (the host binding is
/// recorded in the sidecar beside them).
pub fn bounds_refusal(
    bounds: &AdmissionBounds,
    live: u32,
    pending: u32,
    free: u64,
) -> Option<&'static str> {
    if live >= bounds.slots {
        Some("admission-slots-full")
    } else if u64::from(pending) >= bounds.cleanup_threshold {
        Some("admission-cleanup-debt")
    } else if free < bounds.disk_floor_bytes {
        Some("admission-disk-floor")
    } else {
        None
    }
}

/// Optional project-configured host headroom refusal (available RAM
/// floor and 1-minute loadavg ceiling). Disabled when `mem_floor` is
/// 0 and `max_loadavg_1m` is `None`. When enabled, missing or
/// unmeasurable readings fail closed.
pub fn host_headroom_refusal(
    mem_available_floor_bytes: u64,
    max_loadavg_1m: Option<f64>,
    mem_available: Option<u64>,
    loadavg_1m: Option<f64>,
) -> Option<&'static str> {
    if mem_available_floor_bytes > 0 {
        match mem_available {
            Some(avail) if avail > 0 && avail >= mem_available_floor_bytes => {}
            _ => return Some("admission-mem-floor"),
        }
    }
    if let Some(max_load) = max_loadavg_1m {
        if max_load.is_finite() && max_load > 0.0 {
            match loadavg_1m {
                Some(load) if load.is_finite() && load <= max_load => {}
                _ => return Some("admission-loadavg-ceiling"),
            }
        }
    }
    None
}

impl HostLimits {
    /// The sidecar record for one admission: consulted path,
    /// per-key sources and warnings, the effective hard
    /// bounds and their binding, the read-only gate count,
    /// and the parsed-but-not-enforced run_scope ceilings.
    pub fn sidecar_json(&self, bounds: &AdmissionBounds, gate: &GateCount) -> Value {
        serde_json::json!({
            "path": self.path.display().to_string(),
            "file_present": self.file_present,
            "version": self.version,
            "sources": self.sources,
            "warnings": self.warnings,
            "unknown_keys": self.unknown_keys,
            "effective": {
                "admission.max_concurrent_validation_runs": self.max_concurrent_validation_runs,
                "admission.cleanup_pending_max": self.cleanup_pending_max,
                "admission.slot_fs_min_free_bytes": self.slot_fs_min_free_bytes,
                "paths.state_root": self.state_root.display().to_string(),
            },
            "bounds": {
                "slots": bounds.slots,
                "slots_bound_by": bounds.slots_bound_by,
                "cleanup_threshold": bounds.cleanup_threshold,
                "disk_floor_bytes": bounds.disk_floor_bytes,
            },
            "run_scope": {
                "cpu_quota_cpus": self.cpu_quota_cpus,
                "memory_max_bytes": self.memory_max_bytes,
                "pids_max": self.pids_max,
                "enforced": false,
            },
            "gate": {
                "g": gate.g_json(),
                "g_cap": gate.cap,
                "note": gate.note,
            },
        })
    }
}

/// Live gate runs and cap, read-only (the Python
/// `count_gate_runs`): informational only, it never blocks,
/// charges, or refuses admission.
#[derive(Clone, Debug)]
pub struct GateCount {
    /// Live gate runs, when countable.
    pub runs: Option<u64>,
    /// Configured gate cap, when readable.
    pub cap: Option<u64>,
    /// Why a count is unknown, when it is.
    pub note: String,
}

impl GateCount {
    fn g_json(&self) -> Value {
        match self.runs {
            Some(n) => serde_json::json!(n),
            None => serde_json::json!("unknown"),
        }
    }
}

fn gate_slots_path() -> PathBuf {
    match std::env::var_os("GATE_SLOTS_CONFIG") {
        Some(raw) if !raw.is_empty() => expand_user(&raw.to_string_lossy()),
        _ => home_dir().join(".local/etc/agent-utils/gate-slots.toml"),
    }
}

/// Count live gate runs at explicit paths (read-only).
pub fn count_gate_runs_at(slots_path: &Path, admission_dir: Option<&Path>) -> GateCount {
    let cap = std::fs::read_to_string(slots_path)
        .ok()
        .and_then(|text| text.parse::<toml::Value>().ok())
        .and_then(|v| v.get("slots").and_then(|s| s.as_integer()))
        .filter(|v| *v >= 1)
        .map(|v| v as u64);
    let Some(dir) = admission_dir else {
        return GateCount {
            runs: None,
            cap,
            note: "GATE_ADMISSION_DIR unset; informational only".to_owned(),
        };
    };
    let runs_dir = dir.join("runs");
    match std::fs::read_dir(&runs_dir) {
        Ok(entries) => {
            let count = entries
                .flatten()
                .filter(|e| {
                    e.file_name()
                        .to_str()
                        .map(|name| name.ends_with(".json"))
                        .unwrap_or(false)
                })
                .count() as u64;
            GateCount {
                runs: Some(count),
                cap,
                note: format!("counted read-only under {}", runs_dir.display()),
            }
        }
        Err(_) => GateCount {
            runs: None,
            cap,
            note: "gate admission directory unreadable".to_owned(),
        },
    }
}

/// Count live gate runs at the configured paths (read-only).
pub fn count_gate_runs() -> GateCount {
    let dir = std::env::var_os("GATE_ADMISSION_DIR")
        .filter(|v| !v.is_empty())
        .map(|v| expand_user(&v.to_string_lossy()));
    count_gate_runs_at(&gate_slots_path(), dir.as_deref())
}

// ------------------------------------------------------- holds / quiet
// Sweep deletions defer through the generic defer surface
// only (the Python mirror): the gate-defer host file and
// whatever holds directories and quiet command it names.

/// Days from civil date (Howard Hinnant's algorithm).
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = if m > 2 { m - 3 } else { m + 9 };
    let doy = (153 * mp as i64 + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// Parse an RFC3339 timestamp to epoch seconds (the forms
/// hold declarations and window markers use).
pub fn parse_rfc3339_epoch(text: &str) -> Option<f64> {
    let text = text.trim();
    let (date, time) = text.split_once(['T', ' '])?;
    let mut date_parts = date.split('-');
    let year: i64 = date_parts.next()?.parse().ok()?;
    let month: u32 = date_parts.next()?.parse().ok()?;
    let day: u32 = date_parts.next()?.parse().ok()?;
    if date_parts.next().is_some() || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let (hms, offset_seconds) = if let Some(stripped) = time.strip_suffix(['Z', 'z']) {
        (stripped, 0i64)
    } else if let Some(idx) = time.rfind(['+', '-']) {
        if idx == 0 {
            return None;
        }
        let sign = if time.as_bytes()[idx] == b'-' { -1 } else { 1 };
        let off = &time[idx + 1..];
        let mut parts = off.split(':');
        let oh: i64 = parts.next()?.parse().ok()?;
        let om: i64 = parts.next().map_or(Some(0), |p| p.parse().ok())?;
        if parts.next().is_some() || oh > 23 || om > 59 {
            return None;
        }
        (&time[..idx], sign * (oh * 3600 + om * 60))
    } else {
        (time, 0)
    };
    let mut hms_parts = hms.split(':');
    let hour: i64 = hms_parts.next()?.parse().ok()?;
    let minute: i64 = hms_parts.next()?.parse().ok()?;
    let sec_text = hms_parts.next()?;
    if hms_parts.next().is_some() || hour > 23 || minute > 59 {
        return None;
    }
    let (sec_whole, frac) = match sec_text.split_once('.') {
        Some((whole, frac)) => (
            whole.parse::<i64>().ok()?,
            format!("0.{frac}").parse::<f64>().ok()?,
        ),
        None => (sec_text.parse::<i64>().ok()?, 0.0),
    };
    if sec_whole > 60 {
        return None;
    }
    let days = days_from_civil(year, month, day);
    let epoch = ((days * 24 + hour) * 60 + minute) * 60 + sec_whole - offset_seconds;
    Some(epoch as f64 + frac)
}

/// Format epoch seconds as an RFC3339 UTC timestamp.
pub fn format_rfc3339_utc(epoch: f64) -> String {
    let total = epoch.floor() as i64;
    let days = total.div_euclid(86400);
    let secs = total.rem_euclid(86400);
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        secs / 3600,
        (secs % 3600) / 60,
        secs % 60
    )
}

#[derive(Clone, Debug)]
/// Deferral settings for the cleanup sweep.
pub struct DeferSettings {
    /// Directory of per-run deferral holds.
    pub holds_dir: String,
    /// Directory of shared deferral holds.
    pub shared_holds_dir: String,
    /// Root the holds directories resolve under.
    pub holds_root: String,
    /// Command proving the host is quiet enough to sweep.
    pub quiet_command: String,
    /// Why a present defer file couldn't be used.
    pub unreadable: String,
}

/// Holds directories and quiet command from the defer file
/// (the gate-slots file is the fallback when the defer file
/// is absent, matching the gate's own rule; environment
/// hooks win per key, including empty = disabled).
pub fn defer_settings_from(
    defer_path: &Path,
    slots_path: &Path,
    env: &dyn Fn(&str) -> Option<String>,
) -> DeferSettings {
    let mut settings = DeferSettings {
        holds_dir: String::new(),
        shared_holds_dir: "~/.local/state/measurement-holds".to_owned(),
        holds_root: String::new(),
        quiet_command: String::new(),
        unreadable: String::new(),
    };
    let parsed = match std::fs::read_to_string(defer_path) {
        Ok(text) => match text.parse::<toml::Value>() {
            Ok(v) => v,
            Err(e) => {
                settings.unreadable = format!("defer file present but unreadable: {e}");
                toml::Value::Table(Default::default())
            }
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            match std::fs::read_to_string(slots_path) {
                Ok(text) => match text.parse::<toml::Value>() {
                    Ok(v) => v,
                    Err(e) => {
                        settings.unreadable =
                            format!("gate-slots file present but unreadable: {e}");
                        toml::Value::Table(Default::default())
                    }
                },
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    toml::Value::Table(Default::default())
                }
                Err(e) => {
                    settings.unreadable = format!("gate-slots file present but unreadable: {e}");
                    toml::Value::Table(Default::default())
                }
            }
        }
        Err(e) => {
            settings.unreadable = format!("defer file present but unreadable: {e}");
            toml::Value::Table(Default::default())
        }
    };
    for (key, slot) in [
        ("defer_holds_dir", &mut settings.holds_dir),
        ("defer_shared_holds_dir", &mut settings.shared_holds_dir),
        ("defer_holds_root", &mut settings.holds_root),
        ("defer_quiet_command", &mut settings.quiet_command),
    ] {
        if let Some(value) = parsed.get(key).and_then(|v| v.as_str()) {
            *slot = value.trim().to_owned();
        }
    }
    for (env_key, slot) in [
        ("GATE_DEFER_HOLDS_DIR", &mut settings.holds_dir),
        (
            "GATE_DEFER_SHARED_HOLDS_DIR",
            &mut settings.shared_holds_dir,
        ),
        ("GATE_DEFER_HOLDS_ROOT", &mut settings.holds_root),
        ("GATE_DEFER_QUIET_COMMAND", &mut settings.quiet_command),
    ] {
        if let Some(value) = env(env_key) {
            *slot = value.trim().to_owned();
        }
    }
    settings
}

fn defer_config_path() -> PathBuf {
    match std::env::var_os("GATE_DEFER_CONFIG") {
        Some(raw) if !raw.is_empty() => expand_user(&raw.to_string_lossy()),
        _ => home_dir().join(".local/etc/agent-utils/gate-defer.toml"),
    }
}

/// Load deferral settings from the configured paths.
pub fn defer_settings() -> DeferSettings {
    defer_settings_from(&defer_config_path(), &gate_slots_path(), &|key| {
        std::env::var(key).ok()
    })
}

/// Blocker label when one hold declaration is in force.
/// Fail closed: a malformed declaration, or a missing marker
/// with a future end, defers. An expired hold never defers.
fn hold_active(declaration: &Path, now: f64, shared: bool, root: &Path) -> Option<String> {
    let stem = declaration
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let declaration_label =
        |why: String| format!("hold declaration {}: {why}", declaration.display());
    let raw: Value = match std::fs::read_to_string(declaration)
        .map_err(|e| e.to_string())
        .and_then(|text| serde_json::from_str(&text).map_err(|e| e.to_string()))
    {
        Ok(value @ Value::Object(_)) => value,
        Ok(_) => return Some(declaration_label("declaration is not an object".to_owned())),
        Err(e) => return Some(declaration_label(e)),
    };
    if shared {
        let schema_ok = raw
            .get("schema_version")
            .and_then(|v| v.as_f64())
            .map(|v| v == 1.0)
            .unwrap_or(false);
        if !schema_ok {
            return Some(declaration_label("schema_version must be 1".to_owned()));
        }
    }
    let marker_raw = raw
        .get("marker_file")
        .or_else(|| raw.get("status_file"))
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty());
    let Some(marker_raw) = marker_raw else {
        return Some(declaration_label("marker_file must name a file".to_owned()));
    };
    let cap = match raw.get("max_hold_seconds") {
        Some(v) if v.is_number() => v.as_f64().filter(|c| *c > 0.0),
        _ => None,
    };
    let Some(cap) = cap else {
        return Some(declaration_label(
            "max_hold_seconds must be positive".to_owned(),
        ));
    };
    let started_raw = raw.get("started_at");
    let mut started: Option<f64> = None;
    if let Some(value) = started_raw {
        match value.as_str().and_then(parse_rfc3339_epoch) {
            Some(epoch) => started = Some(epoch),
            None => return Some(declaration_label("started_at is not RFC3339".to_owned())),
        }
    } else if shared {
        return Some(declaration_label("started_at required".to_owned()));
    }
    let marker = {
        let expanded = expand_user(marker_raw);
        if expanded.is_absolute() {
            expanded
        } else {
            root.join(expanded)
        }
    };
    let lines = match std::fs::read_to_string(&marker) {
        Ok(text) => text.lines().map(str::to_owned).collect::<Vec<_>>(),
        Err(_) => {
            let expiry = started.map(|s| s + cap);
            if matches!(expiry, Some(e) if now >= e) {
                return None;
            }
            return Some(format!(
                "hold {stem}: marker {} unreadable",
                marker.display()
            ));
        }
    };
    let mut window_start: Option<f64> = None;
    let mut in_window = false;
    let mut ended = false;
    for line in &lines {
        let text = line.trim();
        if let Some(rest) = text.strip_prefix("WINDOW-START") {
            match parse_rfc3339_epoch(rest.trim()) {
                Some(epoch) => {
                    window_start = Some(epoch);
                    in_window = true;
                    ended = false;
                }
                None => return Some(format!("hold {stem}: bad WINDOW-START line")),
            }
        } else if text.starts_with("WINDOW-END") {
            in_window = false;
            ended = window_start.is_some() || started.is_some();
        }
    }
    if window_start.is_some() {
        started = window_start;
    }
    if ended && !in_window {
        return None;
    }
    let started = started?;
    let expiry = started + cap;
    if now >= expiry || started > now {
        return None;
    }
    if !shared && window_start.is_some() && !in_window {
        return None;
    }
    if !shared && started_raw.is_none() && window_start.is_none() {
        return None;
    }
    Some(format!("hold {stem} until {}", format_rfc3339_utc(expiry)))
}

/// Active measurement-hold blockers on the defer surface.
pub fn hold_blockers_with(settings: &DeferSettings, now: f64) -> Vec<String> {
    let mut blockers = Vec::new();
    for (raw, shared) in [
        (&settings.holds_dir, false),
        (&settings.shared_holds_dir, true),
    ] {
        if raw.is_empty() {
            continue;
        }
        let root = expand_user(raw);
        if !root.is_dir() {
            continue;
        }
        let base = if settings.holds_root.is_empty() {
            root.clone()
        } else {
            expand_user(&settings.holds_root)
        };
        let Ok(entries) = std::fs::read_dir(&root) else {
            continue;
        };
        let mut declarations: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("json"))
            .collect();
        declarations.sort();
        for declaration in declarations {
            if let Some(label) = hold_active(&declaration, now, shared, &base) {
                blockers.push(label);
            }
        }
    }
    blockers
}

/// Quiet-command blocker, or None when the host is quiet.
/// Exit 0 means quiet; any other exit, a signal death, a
/// timeout, or a command that cannot run defers (fail closed).
pub fn quiet_blocker_with(command: &str, runner: Option<&dyn Fn(&str) -> i32>) -> Option<String> {
    use std::os::unix::process::ExitStatusExt;
    if command.is_empty() {
        return None;
    }
    if let Some(runner) = runner {
        let code = runner(command);
        return if code == 0 {
            None
        } else {
            Some(format!("quiet command exited {code}"))
        };
    }
    let mut child = match std::process::Command::new("/bin/sh")
        .arg("-c")
        .arg(command)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
    {
        Ok(child) => child,
        Err(e) => return Some(format!("quiet command could not run: {e}")),
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let code = status
                    .code()
                    .map(i64::from)
                    .unwrap_or_else(|| -i64::from(status.signal().unwrap_or(0)));
                return if code == 0 {
                    None
                } else {
                    Some(format!("quiet command exited {code}"))
                };
            }
            Ok(None) => {
                if std::time::Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Some("quiet command could not run: timed out after 30s".to_owned());
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            Err(e) => return Some(format!("quiet command could not run: {e}")),
        }
    }
}

/// Whether sweep deletions must defer, and the sources
/// saying so.
pub fn sweep_deferral_with(
    settings: &DeferSettings,
    now: f64,
    quiet_runner: Option<&dyn Fn(&str) -> i32>,
) -> (bool, Vec<String>) {
    let mut sources = if settings.unreadable.is_empty() {
        Vec::new()
    } else {
        vec![settings.unreadable.clone()]
    };
    sources.extend(hold_blockers_with(settings, now));
    if let Some(quiet) = quiet_blocker_with(&settings.quiet_command, quiet_runner) {
        sources.push(quiet);
    }
    (!sources.is_empty(), sources)
}

/// Whether the sweep defers now, with its reasons.
pub fn sweep_deferral(now: f64) -> (bool, Vec<String>) {
    sweep_deferral_with(&defer_settings(), now, None)
}

#[cfg(test)]
mod tests {
    use super::*;

    const MEM: u64 = 8 * GIB;

    fn temp_base(tag: &str) -> PathBuf {
        let base = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../target/test-tmp")
            .join(format!("host-limits-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).expect("base dir");
        base
    }

    fn valid_body(state_root: &Path) -> String {
        format!(
            "version = 1\n\
             [admission]\n\
             max_concurrent_validation_runs = 4\n\
             cleanup_pending_max = 6\n\
             slot_fs_min_free_bytes = 1000\n\
             [run_scope]\n\
             cpu_quota_cpus = 8\n\
             memory_max_bytes = 1000000\n\
             pids_max = 2048\n\
             [paths]\n\
             state_root = \"{}\"\n",
            state_root.display()
        )
    }

    fn host_file(base: &Path, body: &str) -> PathBuf {
        let path = base.join("host-limits.toml");
        std::fs::write(&path, body).expect("host file");
        path
    }

    #[test]
    fn missing_file_is_limp_never_refusal() {
        let base = temp_base("missing");
        let eff = load_effective_at(&base.join("absent.toml"), Reader::Run, MEM, None);
        assert!(!eff.file_present);
        assert_eq!(eff.max_concurrent_validation_runs, 1);
        assert_eq!(eff.cleanup_pending_max, 1);
        assert_eq!(eff.cpu_quota_cpus, 16);
        assert_eq!(eff.pids_max, 16384);
        assert_eq!(eff.memory_max_bytes, MEM / 8);
        assert_eq!(eff.slot_fs_min_free_bytes, 50 * GIB);
        assert!(!eff.warnings.is_empty() && !eff.errors.is_empty());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn valid_file_values_and_sources() {
        let base = temp_base("valid");
        let root = base.join("state");
        let eff = load_effective_at(
            &host_file(&base, &valid_body(&root)),
            Reader::Run,
            MEM,
            None,
        );
        assert_eq!(eff.max_concurrent_validation_runs, 4);
        assert_eq!(eff.cleanup_pending_max, 6);
        assert_eq!(eff.memory_max_bytes, 1000000);
        assert_eq!(eff.state_root, root);
        assert_eq!(eff.sources["run_scope.pids_max"], "file");
        assert!(eff.errors.is_empty(), "{:?}", eff.errors);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn malformed_keys_fall_back_alone() {
        let base = temp_base("malformed");
        let body = valid_body(&base.join("state"))
            .replace(
                "max_concurrent_validation_runs = 4",
                "max_concurrent_validation_runs = true",
            )
            .replace("memory_max_bytes = 1000000", "memory_max_bytes = 0")
            .replace(
                &format!("state_root = \"{}\"", base.join("state").display()),
                "state_root = \"relative/path\"",
            );
        let eff = load_effective_at(&host_file(&base, &body), Reader::Run, MEM, None);
        assert_eq!(eff.max_concurrent_validation_runs, 1);
        assert_eq!(eff.memory_max_bytes, MEM / 8);
        assert_eq!(eff.state_root, default_state_root());
        assert_eq!(eff.cleanup_pending_max, 6);
        assert_eq!(eff.pids_max, 2048);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn stricter_floor_fallback_both_sides() {
        let base = temp_base("floor");
        let body = valid_body(&base.join("state")).replace(
            "slot_fs_min_free_bytes = 1000",
            "slot_fs_min_free_bytes = \"lots\"",
        );
        let path = host_file(&base, &body);
        let small = load_effective_at(&path, Reader::Run, MEM, Some(100 * GIB));
        assert_eq!(small.slot_fs_min_free_bytes, 50 * GIB);
        let large = load_effective_at(&path, Reader::Run, MEM, Some(1024 * GIB));
        assert_eq!(large.slot_fs_min_free_bytes, (1024 * GIB) / 10);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn bad_version_discards_file_and_unknown_keys_warn() {
        let base = temp_base("version");
        let body = valid_body(&base.join("state")).replace("version = 1", "version = 2");
        let eff = load_effective_at(&host_file(&base, &body), Reader::Run, MEM, None);
        assert_eq!(eff.max_concurrent_validation_runs, 1);
        assert!(!eff.errors.is_empty());
        let body2 = format!("{}\n[mystery]\nkey = 1\n", valid_body(&base.join("state")));
        let eff2 = load_effective_at(&host_file(&base, &body2), Reader::Doctor, MEM, None);
        assert_eq!(eff2.unknown_keys, vec!["mystery.key".to_owned()]);
        assert!(!eff2.warnings.is_empty());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn reader_validates_only_its_own_tables() {
        let base = temp_base("reader");
        let eff = load_effective_at(
            &host_file(&base, &valid_body(&base.join("state"))),
            Reader::Sweep,
            MEM,
            None,
        );
        assert_eq!(eff.cleanup_pending_max, 6);
        assert_eq!(eff.memory_max_bytes, MEM / 8);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn symlink_state_root_falls_back() {
        let base = temp_base("symlink-root");
        let real = base.join("real");
        std::fs::create_dir_all(&real).expect("real root");
        std::fs::set_permissions(&real, std::os::unix::fs::PermissionsExt::from_mode(0o700))
            .expect("chmod");
        let link = base.join("link");
        std::os::unix::fs::symlink(&real, &link).expect("symlink");
        let eff = load_effective_at(
            &host_file(&base, &valid_body(&link)),
            Reader::Run,
            MEM,
            None,
        );
        assert_eq!(eff.state_root, default_state_root());
        assert!(!eff.errors.is_empty());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn admission_bounds_boundaries() {
        let base = temp_base("bounds");
        let host = load_effective_at(
            &host_file(&base, &valid_body(&base.join("state"))),
            Reader::Run,
            MEM,
            None,
        );
        // Host ceiling 4 slots, K 6, floor 1000.
        let bounds = admission_bounds(8, None, 0, &host);
        assert_eq!(bounds.slots, 4);
        assert_eq!(bounds.slots_bound_by, "host");
        assert_eq!(bounds_refusal(&bounds, 3, 5, 2000), None);
        assert_eq!(
            bounds_refusal(&bounds, 0, 6, 2000),
            Some("admission-cleanup-debt")
        );
        assert_eq!(
            bounds_refusal(&bounds, 0, 0, 999),
            Some("admission-disk-floor")
        );
        assert_eq!(
            bounds_refusal(&bounds, 4, 0, 2000),
            Some("admission-slots-full")
        );
        // Project cleanup 0 keeps Rust's landed meaning: any
        // debt refuses, no debt admits (threshold 1).
        let zero = admission_bounds(2, Some(0), 0, &host);
        assert_eq!(bounds_refusal(&zero, 0, 0, 2000), None);
        assert_eq!(
            bounds_refusal(&zero, 0, 1, 2000),
            Some("admission-cleanup-debt")
        );
        // Project floor raises the host floor, never lowers it.
        let raised = admission_bounds(2, None, 5000, &host);
        assert_eq!(raised.disk_floor_bytes, 5000);
        assert_eq!(clamp_request(None, 4), (4, "host"));
        assert_eq!(clamp_request(Some(4), 4), (4, "instance"));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn loadavg_1m_parses_proc_format_and_rejects_malformed() {
        assert_eq!(loadavg_1m_from("1.25 0.90 0.75 2/512 12345\n"), Some(1.25));
        assert_eq!(loadavg_1m_from("0.00 0.00 0.00 1/100 1"), Some(0.0));
        assert_eq!(loadavg_1m_from(""), None);
        assert_eq!(loadavg_1m_from("not-a-number 0.1 0.1"), None);
        assert_eq!(loadavg_1m_from("-1.0 0.1 0.1"), None);
        assert_eq!(loadavg_1m_from("NaN 0.1 0.1"), None);
        assert_eq!(loadavg_1m_from("inf 0.1 0.1"), None);
    }

    #[test]
    fn host_headroom_refusal_enforces_ram_and_loadavg_fail_closed() {
        // Disabled: never refuses, even with None measurements.
        assert_eq!(host_headroom_refusal(0, None, None, None), None);
        // RAM floor: passes at/above floor, refuses below or missing/zero.
        let floor = 4 * 1024 * 1024 * 1024;
        assert_eq!(host_headroom_refusal(floor, None, Some(floor), None), None);
        assert_eq!(
            host_headroom_refusal(floor, None, Some(floor - 1), None),
            Some("admission-mem-floor")
        );
        assert_eq!(
            host_headroom_refusal(floor, None, Some(0), None),
            Some("admission-mem-floor")
        );
        assert_eq!(
            host_headroom_refusal(floor, None, None, None),
            Some("admission-mem-floor")
        );
        // Loadavg ceiling: passes at/below ceiling, refuses above or missing.
        assert_eq!(host_headroom_refusal(0, Some(8.0), None, Some(8.0)), None);
        assert_eq!(
            host_headroom_refusal(0, Some(8.0), None, Some(8.01)),
            Some("admission-loadavg-ceiling")
        );
        assert_eq!(
            host_headroom_refusal(0, Some(8.0), None, None),
            Some("admission-loadavg-ceiling")
        );
        // Both enabled: RAM checked first, then loadavg.
        assert_eq!(
            host_headroom_refusal(floor, Some(8.0), Some(floor), Some(4.0)),
            None
        );
        assert_eq!(
            host_headroom_refusal(floor, Some(8.0), Some(floor - 1), Some(9.0)),
            Some("admission-mem-floor")
        );
    }

    #[test]
    fn gate_unknown_when_unset() {
        let base = temp_base("gate");
        let gate = count_gate_runs_at(&base.join("none.toml"), None);
        assert_eq!(gate.runs, None);
        assert_eq!(gate.cap, None);
        let runs = base.join("gate/runs");
        std::fs::create_dir_all(&runs).expect("runs dir");
        std::fs::write(runs.join("a.json"), "{}").expect("a");
        std::fs::write(runs.join("b.json"), "{}").expect("b");
        let counted = count_gate_runs_at(&base.join("none.toml"), Some(&base.join("gate")));
        assert_eq!(counted.runs, Some(2));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn sweep_defers_under_hold_and_quiet_then_clears() {
        let base = temp_base("defer");
        let holds = base.join("holds");
        std::fs::create_dir_all(&holds).expect("holds dir");
        let marker = base.join("marker.txt");
        let now = 1_800_000_000.0f64;
        std::fs::write(
            &marker,
            format!("WINDOW-START {}\n", format_rfc3339_utc(now)),
        )
        .expect("marker");
        std::fs::write(
            holds.join("measure.json"),
            serde_json::json!({
                "marker_file": marker.display().to_string(),
                "max_hold_seconds": 3600,
            })
            .to_string(),
        )
        .expect("declaration");
        let settings = DeferSettings {
            holds_dir: holds.display().to_string(),
            shared_holds_dir: String::new(),
            holds_root: String::new(),
            quiet_command: String::new(),
            unreadable: String::new(),
        };
        let (deferred, sources) = sweep_deferral_with(&settings, now, None);
        assert!(deferred && !sources.is_empty(), "{sources:?}");
        // Quiet command failing closed also defers.
        let quiet_settings = DeferSettings {
            holds_dir: String::new(),
            shared_holds_dir: String::new(),
            holds_root: String::new(),
            quiet_command: "false".to_owned(),
            unreadable: String::new(),
        };
        let (deferred2, _) = sweep_deferral_with(&quiet_settings, now, Some(&|_| 3));
        assert!(deferred2);
        // Window end clears the hold.
        std::fs::write(
            &marker,
            format!(
                "WINDOW-START {}\nWINDOW-END {}\n",
                format_rfc3339_utc(now),
                format_rfc3339_utc(now + 60.0)
            ),
        )
        .expect("marker end");
        let (deferred3, _) = sweep_deferral_with(&settings, now + 120.0, None);
        assert!(!deferred3);
        // Expiry clears it too.
        std::fs::write(
            &marker,
            format!("WINDOW-START {}\n", format_rfc3339_utc(now)),
        )
        .expect("marker again");
        let (deferred4, _) = sweep_deferral_with(&settings, now + 3601.0, None);
        assert!(!deferred4);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn rfc3339_round_trip_and_offsets() {
        assert_eq!(parse_rfc3339_epoch("1970-01-01T00:00:00Z"), Some(0.0));
        assert_eq!(format_rfc3339_utc(0.0), "1970-01-01T00:00:00Z");
        let epoch = parse_rfc3339_epoch("2026-12-01T13:00:46Z").expect("parses");
        assert_eq!(format_rfc3339_utc(epoch), "2026-12-01T13:00:46Z");
        assert_eq!(
            parse_rfc3339_epoch("2026-12-01T08:00:46-05:00"),
            Some(epoch)
        );
        assert_eq!(parse_rfc3339_epoch("not a time"), None);
    }

    #[test]
    fn malformed_defer_file_defers() {
        let base = temp_base("malformed-defer");
        let defer = base.join("defer.toml");
        std::fs::write(&defer, "defer_quiet_command = [").unwrap();
        let s = defer_settings_from(&defer, &base.join("slots.toml"), &|_| None);
        assert!(sweep_deferral_with(&s, 0.0, None).0);
    }

    #[test]
    fn malformed_slots_file_defers() {
        let base = temp_base("malformed-slots");
        std::fs::write(base.join("slots.toml"), "defer_quiet_command = [").unwrap();
        let s = defer_settings_from(&base.join("defer.toml"), &base.join("slots.toml"), &|_| {
            None
        });
        assert!(sweep_deferral_with(&s, 0.0, None).0);
    }

    #[test]
    fn slots_directory_defers() {
        let base = temp_base("slots-directory");
        std::fs::create_dir_all(base.join("slots.toml")).unwrap();
        let s = defer_settings_from(&base.join("defer.toml"), &base.join("slots.toml"), &|_| {
            None
        });
        assert!(s
            .unreadable
            .starts_with("gate-slots file present but unreadable"));
        assert!(sweep_deferral_with(&s, 0.0, None).0);
    }
}
