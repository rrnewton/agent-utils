//! Per-record status diagnosis parity.
//!
//! Reproduces the existing per-record status object: the normalized
//! record plus owner-process state, heartbeat age/expiry, and hold
//! outcome. Machines whose state is derived from the append-only
//! event log read their active document and holds from the chain
//! fold, like the Python status. The owner diagnosis reads this
//! host's `/proc`, boot id, and machine id exactly as the existing
//! reader does. Registry storage inconsistencies and event-derived
//! owner releases stay with the existing `status` command, so
//! `storage_inconsistencies` is reported empty. There's no Eden census
//! here either, so this reader shows no `eden` cap section where Python
//! shows one (#3382 eden-dead-rows). Read-only.

use std::path::Path;

use serde_json::{json, Map, Value};

use crate::active_state::{load_cfg, parse_state_ordered};
use crate::global_state::discover_machines;
use crate::record_holds::load_record_holds;

type Result<T> = std::result::Result<T, String>;

#[derive(Clone)]
pub(crate) struct Identity {
    pub(crate) pid: i64,
    pub(crate) start_ticks: i64,
    pub(crate) boot_id: String,
    pub(crate) host_id: String,
    pub(crate) cgroup_path: String,
    /// Dual identity (#1300 Phase 2a): this process as its own PID
    /// namespace numbers it, and that namespace's inode. Evidence only;
    /// generation comparisons ignore both fields.
    pub(crate) namespace_pid: Option<i64>,
    pub(crate) pidns_inode: Option<String>,
}

impl PartialEq for Identity {
    /// Generation equality only: the dual namespace fields are
    /// evidence, so a pre-namespace record equals a current reading
    /// of the same generation (#1300 Phase 2a).
    fn eq(&self, other: &Self) -> bool {
        self.pid == other.pid
            && self.start_ticks == other.start_ticks
            && self.boot_id == other.boot_id
            && self.host_id == other.host_id
            && self.cgroup_path == other.cgroup_path
    }
}

pub(crate) fn identity_to_value(identity: &Identity) -> Value {
    let mut value = json!({
        "pid": identity.pid,
        "start_ticks": identity.start_ticks,
        "boot_id": identity.boot_id,
        "host_id": identity.host_id,
        "cgroup_path": identity.cgroup_path,
    });
    // Absent dual fields are omitted, never null, so older readers that
    // know only the five keys keep reading records this code writes.
    if let Some(namespace_pid) = identity.namespace_pid {
        value["namespace_pid"] = json!(namespace_pid);
    }
    if let Some(pidns_inode) = &identity.pidns_inode {
        value["pidns_inode"] = json!(pidns_inode);
    }
    value
}

/// Does `value` name this identity's generation? The dual namespace
/// fields in `value` are evidence and never part of the answer, so a
/// five-key record matches a current dual-field reading (#1300).
pub(crate) fn identity_matches_value(identity: &Identity, value: &Value) -> bool {
    value.get("pid").and_then(Value::as_i64) == Some(identity.pid)
        && value.get("start_ticks").and_then(Value::as_i64) == Some(identity.start_ticks)
        && value.get("boot_id").and_then(Value::as_str) == Some(identity.boot_id.as_str())
        && value.get("host_id").and_then(Value::as_str) == Some(identity.host_id.as_str())
        && value.get("cgroup_path").and_then(Value::as_str) == Some(identity.cgroup_path.as_str())
}

pub(crate) fn optional_namespace_pid(value: &Value) -> Option<i64> {
    value.get("namespace_pid").and_then(Value::as_i64)
}

pub(crate) fn optional_pidns_inode(value: &Value) -> Option<String> {
    value
        .get("pidns_inode")
        .and_then(Value::as_str)
        .map(str::to_string)
}

pub(crate) fn host_id() -> std::result::Result<String, String> {
    let candidates = ["/etc/machine-id", "/var/lib/dbus/machine-id"];
    let mut failures: Vec<String> = Vec::new();
    for path in candidates {
        match std::fs::read_to_string(path) {
            Ok(text) => {
                let value = text.trim().to_string();
                if !value.is_empty() {
                    return Ok(value);
                }
                failures.push(format!("{path}: empty"));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => failures.push(format!("{path}: {error}")),
        }
    }
    let detail = if failures.is_empty() {
        String::new()
    } else {
        format!(" ({})", failures.join("; "))
    };
    Err(format!(
        "cannot establish the stable machine identity{detail}"
    ))
}

/// Machine-id alias evidence (#1933): previous identities of this host,
/// recorded by a coordinator after a reprovision. Host-local state only;
/// a missing, unreadable, symlinked, or malformed file proves nothing.
const HOST_ALIAS_SCHEMA: i64 = 1;
const HOST_ALIAS_MAX_CHAIN: usize = 8;

pub(crate) struct HostAliasEntry {
    pub(crate) previous_host_id: String,
    pub(crate) current_host_id: String,
    pub(crate) hostname: String,
    pub(crate) previous_boot_ids: Vec<String>,
}

/// Clock-skew margin for heartbeat-versus-boot comparisons (#2100),
/// mirroring `_HOST_ALIAS_SKEW_MARGIN_SECONDS`.
pub(crate) const HOST_ALIAS_SKEW_MARGIN_SECONDS: i64 = 5;

pub(crate) fn boot_started_at() -> Option<i64> {
    static CACHE: std::sync::OnceLock<Option<i64>> = std::sync::OnceLock::new();
    *CACHE.get_or_init(|| {
        let text = std::fs::read_to_string("/proc/stat").ok()?;
        for line in text.lines() {
            if let Some(rest) = line.strip_prefix("btime ") {
                return rest.trim().parse::<i64>().ok();
            }
        }
        None
    })
}

fn heartbeat_predates_boot(record: &Value) -> bool {
    let Some(boot_start) = boot_started_at() else {
        return false;
    };
    let Some(stamp) = record.get("heartbeat_at").and_then(Value::as_str) else {
        return false;
    };
    let Ok(instant) = crate::schema::parse_timestamp_instant(stamp, "heartbeat_at") else {
        return false;
    };
    // Sub-second compare (#2100 cold review): `timestamp()` floors,
    // which disagreed with Python inside the last second of margin.
    instant.timestamp_micros() <= (boot_start - HOST_ALIAS_SKEW_MARGIN_SECONDS) * 1_000_000
}

/// Whether ``recorded`` on ``record`` counts as this host (#2100),
/// mirroring `_recorded_host_is_local`.
pub(crate) fn recorded_host_is_local(record: &Value, recorded: &str) -> bool {
    let Ok(current) = host_id() else {
        return false;
    };
    if recorded == current {
        return true;
    }
    let Ok(current_boot) = boot_id() else {
        return false;
    };
    let Ok(hostname) = crate::config_validate::short_hostname() else {
        return false;
    };
    // A missing boot id is unknown evidence, not "another boot".
    let Some(lease_boot) = record
        .get("coordinator_lease")
        .and_then(|lease| lease.get("boot_id"))
        .and_then(Value::as_str)
    else {
        return false;
    };
    if lease_boot == current_boot {
        return false;
    }
    if let Some(owner) = record.get("owner").filter(|owner| !owner.is_null()) {
        let Some(owner_boot) = owner.get("boot_id").and_then(Value::as_str) else {
            return false;
        };
        if owner_boot == current_boot {
            return false;
        }
    }
    if !heartbeat_predates_boot(record) {
        return false;
    }
    host_alias_counts(
        recorded,
        &current,
        &hostname,
        &current_boot,
        &load_host_aliases(),
    )
}

fn host_alias_id_valid(value: &str) -> bool {
    !value.is_empty()
        && !value
            .chars()
            .any(|c| c.is_whitespace() || (c as u32) < 0x20 || c as u32 == 0x7f)
}

fn expand_user_path(raw: &str) -> std::path::PathBuf {
    if let Some(rest) = raw.strip_prefix("~/") {
        if let Some(home) = std::env::var_os("HOME") {
            return std::path::PathBuf::from(home).join(rest);
        }
    }
    std::path::PathBuf::from(raw)
}

fn host_alias_path() -> Option<std::path::PathBuf> {
    // The judge does not let a caller's environment move the alias file:
    // the override is honoured only under the test marker.
    if std::env::var("WRKSLOTS_HOST_ALIAS_TEST").is_ok_and(|value| value == "1") {
        if let Ok(override_path) = std::env::var("WRKSLOTS_HOST_ALIAS_PATH") {
            if !override_path.is_empty() {
                return Some(expand_user_path(&override_path));
            }
        }
    }
    if let Ok(state_home) = std::env::var("XDG_STATE_HOME") {
        if !state_home.is_empty() {
            return Some(
                expand_user_path(&state_home)
                    .join("wrkslots")
                    .join("host-aliases.json"),
            );
        }
    }
    let home = std::env::var_os("HOME")?;
    Some(
        std::path::PathBuf::from(home)
            .join(".local")
            .join("state")
            .join("wrkslots")
            .join("host-aliases.json"),
    )
}

fn valid_host_alias_entry(raw: &Value) -> Option<HostAliasEntry> {
    let entry = raw.as_object()?;
    if entry.len() != 7
        || ![
            "previous_host_id",
            "current_host_id",
            "hostname",
            "recorded_at",
            "recorded_by",
            "previous_boot_ids",
            "current_boot_id",
        ]
        .iter()
        .all(|key| entry.contains_key(*key))
    {
        return None;
    }
    let previous = entry.get("previous_host_id")?.as_str()?;
    let current = entry.get("current_host_id")?.as_str()?;
    let current_boot = entry.get("current_boot_id")?.as_str()?;
    if !host_alias_id_valid(previous)
        || !host_alias_id_valid(current)
        || !host_alias_id_valid(current_boot)
    {
        return None;
    }
    let hostname = entry.get("hostname")?.as_str()?;
    let recorded_at = entry.get("recorded_at")?.as_str()?;
    if hostname.is_empty() || recorded_at.is_empty() {
        return None;
    }
    let recorded_by = entry.get("recorded_by")?.as_object()?;
    if recorded_by.len() != 4
        || !["pid", "start_ticks", "boot_id", "host_id"]
            .iter()
            .all(|key| recorded_by.contains_key(*key))
        || recorded_by.get("pid")?.as_i64().is_none()
        || recorded_by.get("start_ticks")?.as_i64().is_none()
        || !host_alias_id_valid(recorded_by.get("boot_id")?.as_str()?)
        || !host_alias_id_valid(recorded_by.get("host_id")?.as_str()?)
    {
        return None;
    }
    let mut previous_boot_ids = Vec::new();
    for boot in entry.get("previous_boot_ids")?.as_array()? {
        let boot = boot.as_str()?;
        if !host_alias_id_valid(boot) {
            return None;
        }
        previous_boot_ids.push(boot.to_string());
    }
    Some(HostAliasEntry {
        previous_host_id: previous.to_string(),
        current_host_id: current.to_string(),
        hostname: hostname.to_string(),
        previous_boot_ids,
    })
}

fn host_alias_location_trusted(path: &Path) -> bool {
    use std::os::unix::fs::MetadataExt as _;

    for ancestor in path.ancestors().skip(1) {
        match std::fs::symlink_metadata(ancestor) {
            Ok(metadata) if !metadata.file_type().is_symlink() => {}
            _ => return false,
        }
    }
    let uid = rustix::process::geteuid().as_raw();
    let Some(parent) = path.parent() else {
        return false;
    };
    for candidate in [path, parent] {
        let Ok(metadata) = std::fs::symlink_metadata(candidate) else {
            return false;
        };
        if metadata.file_type().is_symlink()
            || metadata.uid() != uid
            || metadata.mode() & 0o022 != 0
        {
            return false;
        }
    }
    std::fs::symlink_metadata(path)
        .map(|metadata| metadata.is_file())
        .unwrap_or(false)
}

pub(crate) fn load_host_aliases() -> Vec<HostAliasEntry> {
    let Some(path) = host_alias_path() else {
        return Vec::new();
    };
    if !host_alias_location_trusted(&path) {
        return Vec::new();
    }
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let Ok(raw) = serde_json::from_str::<Value>(&text) else {
        return Vec::new();
    };
    let Some(document) = raw.as_object() else {
        return Vec::new();
    };
    if document.len() != 2
        || document.get("schema").and_then(Value::as_i64) != Some(HOST_ALIAS_SCHEMA)
    {
        return Vec::new();
    }
    let Some(aliases) = document.get("aliases").and_then(Value::as_array) else {
        return Vec::new();
    };
    aliases.iter().filter_map(valid_host_alias_entry).collect()
}

pub(crate) fn host_alias_counts(
    recorded_host_id: &str,
    current_host_id: &str,
    hostname: &str,
    current_boot_id: &str,
    aliases: &[HostAliasEntry],
) -> bool {
    if recorded_host_id == current_host_id {
        return true;
    }
    let mut links: std::collections::HashMap<&str, Vec<&str>> = std::collections::HashMap::new();
    for entry in aliases {
        if entry.hostname != hostname
            || entry
                .previous_boot_ids
                .iter()
                .any(|boot| boot == current_boot_id)
        {
            continue;
        }
        links
            .entry(entry.previous_host_id.as_str())
            .or_default()
            .push(entry.current_host_id.as_str());
    }
    let mut seen = std::collections::HashSet::from([recorded_host_id]);
    let mut frontier = vec![recorded_host_id];
    for _ in 0..HOST_ALIAS_MAX_CHAIN {
        let mut following = Vec::new();
        for node in frontier {
            if let Some(targets) = links.get(node) {
                for target in targets {
                    if *target == current_host_id {
                        return true;
                    }
                    if seen.insert(target) {
                        following.push(*target);
                    }
                }
            }
        }
        if following.is_empty() {
            return false;
        }
        frontier = following;
    }
    false
}

pub(crate) fn boot_id() -> std::result::Result<String, String> {
    match std::fs::read_to_string("/proc/sys/kernel/random/boot_id") {
        Ok(text) => {
            let value = text.trim().to_string();
            if value.is_empty() {
                Err("machine boot id is empty".to_string())
            } else {
                Ok(value)
            }
        }
        Err(error) => Err(format!("cannot read the machine boot id: {error}")),
    }
}

fn parse_proc_stat(raw: &[u8], pid: i64) -> Option<i64> {
    parse_proc_stat_state(raw, pid).map(|(start_ticks, _state)| start_ticks)
}

fn parse_proc_stat_state(raw: &[u8], pid: i64) -> Option<(i64, char)> {
    let text = String::from_utf8_lossy(raw);
    let opening = text.find(" (")?;
    let closing = text.rfind(") ")?;
    if opening == 0 || closing < opening + 2 {
        return None;
    }
    let process: i64 = text[..opening].parse().ok()?;
    if process != pid || process <= 0 {
        return None;
    }
    let fields: Vec<&str> = text[closing + 2..].split_whitespace().collect();
    if fields.len() <= 19 || fields[0].len() != 1 {
        return None;
    }
    if !"RSDZTWtXxKPI".contains(fields[0]) {
        return None;
    }
    let parent: i64 = fields[1].parse().ok()?;
    let flags: i64 = fields[6].parse().ok()?;
    let start_ticks: i64 = fields[19].parse().ok()?;
    if parent < 0 || flags < 0 || start_ticks <= 0 {
        return None;
    }
    Some((start_ticks, fields[0].chars().next()?))
}

pub(crate) fn process_start_ticks(pid: i64) -> std::result::Result<Option<i64>, String> {
    let path = format!("/proc/{pid}/stat");
    match std::fs::read(&path) {
        Ok(raw) => parse_proc_stat(&raw, pid)
            .map(Some)
            .ok_or_else(|| format!("process generation is invalid for PID {pid}")),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!(
            "process generation is indeterminate because {path} is unreadable: {error}"
        )),
    }
}

/// One pane shell a recycle caller recorded, in agentctl's
/// `ProcessIdentity` terms. This deliberately isn't [`Identity`]:
/// that type binds a host and a cgroup (a shell can move), and it
/// carries no executable, so it can't tell a bare shell from a
/// harness that reused its pid.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AllowedShell {
    pub(crate) pid: i64,
    pub(crate) start_ticks: i64,
    pub(crate) boot_id: String,
    pub(crate) executable_device: i64,
    pub(crate) executable_inode: i64,
}

/// A canonical lowercase UUID, as `/proc/sys/kernel/random/boot_id`
/// spells it.
pub(crate) fn canonical_uuid(value: &str) -> bool {
    let groups = [8usize, 4, 4, 4, 12];
    let parts: Vec<&str> = value.split('-').collect();
    parts.len() == groups.len()
        && parts.iter().zip(groups).all(|(part, length)| {
            part.len() == length
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        })
}

impl AllowedShell {
    /// Whether the five values name one process generation at all.
    pub(crate) fn names_one_generation(&self) -> bool {
        (1..=2_147_483_647).contains(&self.pid)
            && self.start_ticks > 0
            && self.executable_device > 0
            && self.executable_inode > 0
            && canonical_uuid(&self.boot_id)
    }

    pub(crate) fn to_value(&self) -> Value {
        json!({
            "pid": self.pid,
            "start_ticks": self.start_ticks,
            "boot_id": self.boot_id,
            "executable_device": self.executable_device,
            "executable_inode": self.executable_inode,
        })
    }
}

/// Whether `shell` is exactly the live shell generation the caller
/// recorded (#3137 recycle).
///
/// The proof is the whole generation, never the pid: this boot, the
/// recorded start ticks in a non-terminal state, a shell executable
/// name, and that image's device and inode. `stat` on
/// `/proc/<pid>/exe` follows the magic link to the running image, so
/// a package upgrade that replaced the path doesn't change the
/// answer, and the closing `stat` re-read brackets the executable
/// reads with the same generation. Anything unreadable is unproved,
/// which callers take as "not the recorded shell".
pub(crate) fn allowed_shell_is_live(shell: &AllowedShell) -> bool {
    allowed_shell_is_live_at(Path::new("/proc"), shell)
}

/// [`allowed_shell_is_live`] over `proc_root`; the boot id still
/// comes from this host, as the census's own ancestry does.
pub(crate) fn allowed_shell_is_live_at(proc_root: &Path, shell: &AllowedShell) -> bool {
    use std::os::unix::ffi::OsStrExt as _;
    use std::os::unix::fs::MetadataExt as _;
    if boot_id().ok().as_deref() != Some(shell.boot_id.as_str()) {
        return false;
    }
    let base = proc_root.join(shell.pid.to_string());
    let same_generation = |base: &Path| {
        std::fs::read(base.join("stat"))
            .ok()
            .and_then(|raw| parse_proc_stat_state(&raw, shell.pid))
            .is_some_and(|(start_ticks, state)| {
                start_ticks == shell.start_ticks && !matches!(state, 'Z' | 'X' | 'x')
            })
    };
    if !same_generation(&base) {
        return false;
    }
    let Ok(executable) = std::fs::read_link(base.join("exe")) else {
        return false;
    };
    let executable = executable.as_os_str().as_bytes();
    let executable = executable.strip_suffix(b" (deleted)").unwrap_or(executable);
    let name = executable
        .rsplit(|byte| *byte == b'/')
        .next()
        .unwrap_or_default();
    if !matches!(name, b"bash" | b"zsh" | b"sh" | b"dash" | b"fish" | b"ksh") {
        return false;
    }
    let Ok(image) = std::fs::metadata(base.join("exe")) else {
        return false;
    };
    if i64::try_from(image.dev()).ok() != Some(shell.executable_device)
        || i64::try_from(image.ino()).ok() != Some(shell.executable_inode)
    {
        return false;
    }
    same_generation(&base)
}

pub(crate) fn read_process_identity(pid: i64) -> std::result::Result<Identity, String> {
    if pid <= 0 {
        return Err("owner PID must be positive".to_string());
    }
    let dir = format!("/proc/{pid}");
    let raw = match std::fs::read(format!("{dir}/stat")) {
        Ok(raw) => raw,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(format!("owner PID {pid} is not live"));
        }
        Err(error) => {
            return Err(format!(
                "process generation is indeterminate because {dir}/stat is unreadable: {error}"
            ));
        }
    };
    let start_ticks = parse_proc_stat(&raw, pid)
        .ok_or_else(|| format!("process generation is invalid for PID {pid}"))?;
    let cgroup_text = std::fs::read_to_string(format!("{dir}/cgroup"))
        .map_err(|error| format!("cannot read process cgroup for PID {pid}: {error}"))?;
    let paths: Vec<&str> = cgroup_text
        .lines()
        .filter_map(|line| line.split_once("::").map(|(_, rest)| rest))
        .collect();
    if paths.len() != 1 || !paths[0].starts_with('/') {
        return Err(format!("cannot establish one unified cgroup for PID {pid}"));
    }
    let cgroup_path = {
        let trimmed = paths[0].trim_end_matches('/');
        if trimmed.is_empty() {
            "/".to_string()
        } else {
            trimmed.to_string()
        }
    };
    let machine_level: Option<(&str, &str)> = match (pid, cgroup_path.as_str()) {
        (1, "/init.scope") => Some(("the machine's init process", "/init.scope")),
        (2, "/") => Some(("the kernel thread daemon", "/")),
        _ => None,
    };
    if let Some((name, _)) = machine_level {
        return Err(format!(
            "PID {pid} is {name}, which can never own, coordinate or act on a slot; recording it would store an identity that stays live until the machine reboots, so the slot could never be reclaimed and no later check could tell it from a real owner. remedy: pass the PID of the real process -- if the caller is PID 1 inside its own PID namespace this refusal does not apply to it, because such a process is not this machine's init"
        ));
    }
    // The dual namespace fields are deliberately not captured here yet:
    // a stored record carrying them would be refused by an older reader
    // that knows only the five keys. The Phase 2b join records them.
    Ok(Identity {
        pid,
        start_ticks,
        boot_id: boot_id()?,
        host_id: host_id()?,
        cgroup_path,
        namespace_pid: None,
        pidns_inode: None,
    })
}

fn pidfd_source(pid: i64) -> &'static str {
    let Some(raw_pid) = u32::try_from(pid)
        .ok()
        .and_then(|value| i32::try_from(value).ok())
    else {
        return "legacy-scan";
    };
    let Some(process_pid) = rustix::process::Pid::from_raw(raw_pid) else {
        return "legacy-scan";
    };
    match rustix::process::pidfd_open(process_pid, rustix::process::PidfdFlags::empty()) {
        Ok(_pidfd) => "pidfd",
        Err(error) if error == rustix::io::Errno::SRCH => "pidfd",
        Err(_) => "legacy-scan",
    }
}

pub(crate) fn process_state_with_evidence(
    identity: Option<&Identity>,
) -> (String, String, &'static str) {
    let source = match identity {
        None => "none",
        Some(identity) => pidfd_source(identity.pid),
    };
    let (state, detail) = process_state(identity);
    (state, detail, source)
}

pub(crate) fn process_state(identity: Option<&Identity>) -> (String, String) {
    let Some(identity) = identity else {
        return (
            "indeterminate".to_string(),
            "no owner process generation is recorded".to_string(),
        );
    };
    let host = match host_id() {
        Ok(host) => host,
        Err(message) => return ("indeterminate".to_string(), message),
    };
    let mut boot: Option<String> = None;
    let mut host_via_alias = false;
    if host != identity.host_id {
        // A recorded previous identity of this host counts as this host
        // (#1933); the unchanged boot check then proves an old-boot
        // owner dead. Every other foreign identity stays indeterminate.
        boot = boot_id().ok();
        let aliased = boot.as_deref().is_some_and(|current_boot| {
            crate::config_validate::short_hostname().is_ok_and(|hostname| {
                host_alias_counts(
                    &identity.host_id,
                    &host,
                    &hostname,
                    current_boot,
                    &load_host_aliases(),
                )
            })
        });
        if !aliased {
            return (
                "indeterminate".to_string(),
                "the recorded owner belongs to a different machine identity".to_string(),
            );
        }
        host_via_alias = true;
    }
    let boot = match boot {
        Some(boot) => boot,
        None => match boot_id() {
            Ok(boot) => boot,
            Err(message) => return ("indeterminate".to_string(), message),
        },
    };
    if boot != identity.boot_id {
        return (
            "dead".to_string(),
            "the recorded machine boot ended".to_string(),
        );
    }
    if host_via_alias {
        // A previous identity proves death only through a boot change;
        // in the current boot a live reading carries the current
        // machine identity, so the generation compare cannot help.
        return (
            "indeterminate".to_string(),
            "the recorded owner belongs to a previous machine identity in the current boot"
                .to_string(),
        );
    }
    match read_process_identity(identity.pid) {
        Ok(current) => {
            // The dual namespace fields are evidence, not generation:
            // a pre-namespace record must compare equal to a current
            // reading of the same generation (#1300 Phase 2a). The
            // cgroup path is not generation either (#1869): a process
            // that moved cgroup is the same live generation.
            let same_generation = current.pid == identity.pid
                && current.start_ticks == identity.start_ticks
                && current.boot_id == identity.boot_id
                && current.host_id == identity.host_id;
            if same_generation {
                // A zombie has exited (#1736 review): dead even
                // though the unreaped /proc entry still matches.
                let zombie = std::fs::read_to_string(format!("/proc/{}/stat", identity.pid))
                    .ok()
                    .and_then(|text| {
                        text.rsplit_once(')')
                            .map(|(_, rest)| rest.trim_start().starts_with(['Z', 'X']))
                    })
                    .unwrap_or(false);
                if zombie {
                    (
                        "dead".to_string(),
                        format!("PID {} exited and awaits reaping", identity.pid),
                    )
                } else {
                    (
                        "live".to_string(),
                        format!("PID {} generation is live", identity.pid),
                    )
                }
            } else {
                (
                    "dead".to_string(),
                    format!(
                        "PID {} was reused; the recorded generation exited",
                        identity.pid
                    ),
                )
            }
        }
        Err(message) => {
            if message.contains("is not live") {
                ("dead".to_string(), message)
            } else {
                ("indeterminate".to_string(), message)
            }
        }
    }
}

/// Characters of a live owner's command line shown by status and doctor
/// (#2466), as the Python edition's `_OWNER_ARGV_DISPLAY_LIMIT`.
const OWNER_ARGV_DISPLAY_LIMIT: usize = 300;

/// What every output says about a row with no bound owner (#2645), as the
/// Python edition's `UNBOUND_OWNER_TEXT`: the owner PROCESS is unknown, and
/// liveness_state, never the null owner, reports "alive", "dead" or
/// "unverifiable".
pub(crate) const UNBOUND_OWNER_TEXT: &str = "unbound: the owner process is unknown (never bound); a null owner is not evidence of death; liveness_state reports \"alive\", \"dead\" or \"unverifiable\"";

/// Whether a stored or status row is an agent slot whose owner is unbound
/// (#2645): its `owner` key is present and null. Validate rows never are:
/// their run, not an owner process, is their liveness authority.
pub(crate) fn owner_unbound(record: &Value) -> bool {
    record.as_object().is_some_and(owner_unbound_object)
}

fn owner_unbound_object(object: &Map<String, Value>) -> bool {
    object.get("owner").is_some_and(Value::is_null)
        && object
            .get("slot_type")
            .and_then(Value::as_str)
            .unwrap_or("agent")
            == "agent"
}

/// Python `_with_owner_binding`: an unbound agent row gains
/// `owner_binding`/`owner_binding_detail`; every other row is unchanged,
/// so the keys' absence means "not reported unbound". Output only.
fn insert_owner_binding(object: &mut Map<String, Value>) {
    if owner_unbound_object(object) {
        object.insert("owner_binding".to_string(), json!("unbound"));
        object.insert(
            "owner_binding_detail".to_string(),
            json!(UNBOUND_OWNER_TEXT),
        );
    }
}

/// A JSON value as Python's f-string shows it: strings bare, null as None.
pub(crate) fn display_value(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => "None".to_string(),
        Some(Value::String(text)) => text.clone(),
        Some(other) => other.to_string(),
    }
}

/// Clock ticks per second from this process's auxiliary vector (AT_CLKTCK).
fn clock_ticks_per_second() -> Option<i64> {
    let auxv = std::fs::read("/proc/self/auxv").ok()?;
    for pair in auxv.chunks_exact(16) {
        let kind = u64::from_ne_bytes(pair[..8].try_into().ok()?);
        let value = u64::from_ne_bytes(pair[8..].try_into().ok()?);
        if kind == 17 {
            return i64::try_from(value).ok().filter(|hertz| *hertz > 0);
        }
        if kind == 0 {
            break;
        }
    }
    None
}

/// What the live recorded owner process is, by name only (#2466), as the
/// Python edition's `_live_owner_process`: PID, start instant (boot start
/// plus whole seconds of the recorded start ticks), command name, command
/// line (truncated) and cgroup; null where /proc cannot say.
pub(crate) fn live_owner_process(identity: &Identity) -> Value {
    let pid_dir = std::path::PathBuf::from(format!("/proc/{}", identity.pid));
    let read = |name: &str| {
        std::fs::read(pid_dir.join(name))
            .ok()
            .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
    };
    let comm = read("comm").map(|text| text.trim().to_string());
    let argv = read("cmdline").map(|text| {
        text.split('\0')
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(OWNER_ARGV_DISPLAY_LIMIT)
            .collect::<String>()
    });
    let cgroup = read("cgroup").and_then(|text| {
        text.lines()
            .find_map(|line| line.strip_prefix("0::").map(str::to_string))
    });
    let started_at = boot_started_at()
        .zip(clock_ticks_per_second())
        .and_then(|(boot, hertz)| {
            chrono::DateTime::from_timestamp(boot + identity.start_ticks / hertz, 0)
        })
        .map(|instant| instant.format("%Y-%m-%dT%H:%M:%SZ").to_string());
    json!({
        "pid": identity.pid,
        "started_at": started_at,
        "comm": comm,
        "argv": argv,
        "cgroup": cgroup,
    })
}

pub(crate) fn identity_from_value(value: &Value) -> Option<Identity> {
    let raw = value.as_object()?;
    Some(Identity {
        pid: raw.get("pid")?.as_i64()?,
        start_ticks: raw.get("start_ticks")?.as_i64()?,
        boot_id: raw.get("boot_id")?.as_str()?.to_string(),
        host_id: raw.get("host_id")?.as_str()?.to_string(),
        cgroup_path: raw.get("cgroup_path")?.as_str()?.to_string(),
        namespace_pid: optional_namespace_pid(value),
        pidns_inode: optional_pidns_inode(value),
    })
}

/// Build one status object per active record in machine then shard
/// order. A hold load error refuses unless `tolerate_hold_error`, in
/// which case it is reported in the record like the existing doctor.
pub(crate) fn status_records(
    root: Option<&Path>,
    tolerate_hold_error: bool,
) -> Result<(Vec<String>, Vec<Value>)> {
    let (machines, records, _live) = status_records_with_live_owned(root, tolerate_hold_error)?;
    Ok((machines, records))
}

/// Machines, status records and the live-owned `(machine, slot)` set.
pub(crate) type StatusRecordsWithLiveOwned = (
    Vec<String>,
    Vec<Value>,
    std::collections::HashSet<(String, String)>,
);

/// [`status_records`] plus the slots D2 names exactly (#2790, Python
/// `_live_owned_slots`): agent slots whose recorded owner is live and
/// whose liveness command itself answered the bound rc 1 -- never a
/// validation run, re-anchor evidence or a batch authority, and
/// heartbeat expiry changes nothing. Internal only: no record field.
pub(crate) fn status_records_with_live_owned(
    root: Option<&Path>,
    tolerate_hold_error: bool,
) -> Result<StatusRecordsWithLiveOwned> {
    let (cfg, _selected) = load_cfg(root, None)?;
    let config = crate::config_validate::load_config(root, None)?;
    let machines = discover_machines(&cfg.control)?;
    let (_hold_machines, hold_entries) = load_record_holds(root)?;
    let mut records: Vec<Value> = Vec::new();
    let mut live_owned: std::collections::HashSet<(String, String)> =
        std::collections::HashSet::new();
    for machine in &machines {
        // Event-log-derived machines read their active document from
        // the chain fold, like the Python status; snapshot machines
        // read the shard.
        let events_dir = cfg.control.join(format!("EVENTS.{machine}"));
        let (active, order) = if matches!(
            crate::global_state::event_log_status(&events_dir),
            crate::global_state::EventLogStatus::Derived
        ) {
            let document = crate::hold_write::active_document(root, &cfg, machine)?;
            let order = document
                .get("slots")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default()
                .iter()
                .map(|slot| crate::active_state::RecordOrder {
                    slot: slot
                        .get("slot")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                    agent: slot
                        .get("agent")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                    slot_type: slot
                        .get("slot_type")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                    imported: true,
                })
                .collect();
            (document, order)
        } else {
            parse_state_ordered(root, Some(machine))?
        };
        let slots = active
            .get("slots")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let by_slot: std::collections::HashMap<&str, &Map<String, Value>> = slots
            .iter()
            .filter_map(|slot| {
                let obj = slot.as_object()?;
                Some((obj.get("slot")?.as_str()?, obj))
            })
            .collect();
        for record_order in &order {
            let stored = by_slot.get(record_order.slot.as_str()).ok_or_else(|| {
                format!(
                    "active record {} is missing its stored form",
                    record_order.slot
                )
            })?;
            let mut value = Value::Object((*stored).clone());
            let owner = value.get("owner").cloned().unwrap_or(Value::Null);
            let identity = if owner.is_null() {
                None
            } else {
                Some(identity_from_value(&owner).ok_or_else(|| {
                    format!(
                        "active record {} has an invalid owner identity",
                        record_order.slot
                    )
                })?)
            };
            let (state, detail, evidence) = process_state_with_evidence(identity.as_ref());
            // #879: one liveness source — the same authority answer
            // audit reports, beside the owner process evidence.
            let slot_type = value
                .get("slot_type")
                .and_then(Value::as_str)
                .unwrap_or("agent");
            let liveness = if slot_type == "validate" {
                let paths = crate::audit_state::validation_row_paths(&cfg, &value);
                crate::audit_state::validation_liveness(&cfg, &config, &value, &paths)?
            } else {
                crate::remove_write::liveness_answer(&cfg, &config, &value)?
            };
            if slot_type != "validate" && state == "live" && liveness.bound_rc1 {
                live_owned.insert((machine.clone(), record_order.slot.clone()));
            }
            let heartbeat_at = value
                .get("heartbeat_at")
                .and_then(Value::as_str)
                .ok_or_else(|| format!("active record {} has no heartbeat", record_order.slot))?;
            let stamp = crate::schema::parse_timestamp_instant(
                heartbeat_at,
                &format!("slot {} heartbeat", record_order.slot),
            )
            .map_err(|error| error.to_string())?;
            let now_millis = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|elapsed| elapsed.as_millis() as i64)
                .unwrap_or(0);
            let age = ((now_millis - stamp.timestamp_millis()) as f64 / 1000.0).max(0.0);
            let age_seconds = age as i64;
            let ttl = value
                .get("heartbeat_ttl_seconds")
                .and_then(Value::as_i64)
                .unwrap_or(0);
            let hold_entry = hold_entries
                .iter()
                .find(|entry| entry.machine == *machine && entry.slot == record_order.slot);
            if !tolerate_hold_error {
                if let Some(entry) = hold_entry {
                    if let Some(message) = &entry.error {
                        return Err(message.clone());
                    }
                }
            }
            let (held, hold_reason, hold_error) = match hold_entry {
                Some(entry) => {
                    let reason = entry
                        .hold
                        .get("reason")
                        .and_then(Value::as_str)
                        .map(str::to_string);
                    (!entry.hold.is_null(), reason, entry.error.clone())
                }
                None => (false, None, None),
            };
            let object = value
                .as_object_mut()
                .ok_or_else(|| "active record is not an object".to_string())?;
            object.insert("owner_state".to_string(), json!(state));
            object.insert("owner_detail".to_string(), json!(detail));
            object.insert("owner_evidence".to_string(), json!(evidence));
            object.insert("liveness_state".to_string(), json!(liveness.state));
            object.insert("liveness_detail".to_string(), json!(liveness.detail));
            object.insert("heartbeat_age_seconds".to_string(), json!(age_seconds));
            object.insert("heartbeat_expired".to_string(), json!(age > ttl as f64));
            if state == "live" && age > ttl as f64 {
                // Name the process that keeps the owner live (#2466).
                if let Some(identity) = identity.as_ref() {
                    object.insert("owner_process".to_string(), live_owner_process(identity));
                }
            }
            object.insert("held".to_string(), json!(held));
            object.insert("hold_reason".to_string(), json!(hold_reason));
            object.insert("hold_error".to_string(), json!(hold_error));
            object.insert(
                "storage_inconsistencies".to_string(),
                Value::Array(Vec::new()),
            );
            let harness_checkout = cfg.harness_repo.as_ref().is_some_and(|harness| {
                object
                    .get("checkouts")
                    .and_then(Value::as_array)
                    .is_some_and(|checkouts| {
                        checkouts.iter().any(|checkout| {
                            checkout.get("name").and_then(Value::as_str) == Some(harness.as_str())
                        })
                    })
            });
            object.insert("harness_checkout".to_string(), json!(harness_checkout));
            let build_cache_root = object
                .get("slot")
                .and_then(Value::as_str)
                .and_then(|slot| cfg.slot_build_cache_root(slot));
            object.insert(
                "build_cache_root".to_string(),
                json!(build_cache_root.map(|root| root.to_string_lossy().into_owned())),
            );
            let buck_out_root = object
                .get("slot")
                .and_then(Value::as_str)
                .and_then(|slot| cfg.slot_buck_out_root(slot));
            object.insert(
                "buck_out_root".to_string(),
                json!(buck_out_root.map(|root| root.to_string_lossy().into_owned())),
            );
            if !object.contains_key("harness_checkout_reason") {
                object.insert("harness_checkout_reason".to_string(), Value::Null);
            }
            records.push(value);
        }
    }
    Ok((machines, records, live_owned))
}

/// Diagnose every active record across all machines, printing one
/// status object per record in machine then shard order.
pub(crate) fn parse_status(root: Option<&Path>) -> Result<Value> {
    let (machines, records) = status_records(root, false)?;
    Ok(json!({
        "machines": machines,
        "records": records,
    }))
}

/// The registry storage census findings (filesystem then Git, merged
/// and sorted the way the Python status merges them), shared by the
/// Python-shaped `status` and `doctor` envelopes.
pub(crate) fn storage_inconsistencies(
    root: Option<&Path>,
    _records_all: &[Value],
) -> Result<Vec<crate::git_storage_state::CensusFinding>> {
    let mut inconsistencies: Vec<crate::git_storage_state::CensusFinding> = Vec::new();
    if let Some(findings) = crate::storage_state::parse_storage(root)?
        .get("findings")
        .and_then(Value::as_array)
    {
        inconsistencies.extend(
            findings
                .iter()
                .cloned()
                .map(crate::git_storage_state::CensusFinding::plain),
        );
    }
    // The Python status tolerates an unavailable source repository as
    // a per-checkout finding instead of refusing the whole command;
    // the tolerant Git census emits those findings and continues.
    inconsistencies.extend(crate::git_storage_state::parse_storage_git_findings(
        root, true,
    )?);
    inconsistencies.sort_by_key(|finding| crate::storage_state::storage_sort_key(&finding.value));
    Ok(inconsistencies)
}

/// The kind a live-owned slot's nested registration takes when its
/// directory is absent from this view (#2790, Python
/// `NESTED_REGISTRATION_ABSENT`).
pub(crate) const NESTED_REGISTRATION_ABSENT: &str = "nested-registration-absent";
/// Remedy of [`NESTED_REGISTRATION_ABSENT`] (Python
/// `NESTED_REGISTRATION_ABSENT_REMEDY`).
pub(crate) const NESTED_REGISTRATION_ABSENT_REMEDY: &str =
    "not proven gone outside this view: do not remove; see #2803";

/// `present`, `absent` or `other` for a registered path (#2790, Python
/// `_registration_path_state`): `lstat` decides, so a symlink, file or
/// error is neither a present worktree nor proven absent.
pub(crate) fn registration_path_state(path: Option<&Path>) -> &'static str {
    match path {
        None => "other",
        Some(path) => match path.symlink_metadata() {
            Ok(metadata) if metadata.is_dir() => "present",
            Ok(_) => "other",
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => "absent",
            Err(_) => "other",
        },
    }
}

/// One nested worktree link's bytes, or `None` (#2790, Python
/// `_read_nested_link`): `O_NONBLOCK` so a FIFO returns instead of
/// hanging a status, `O_NOFOLLOW` so a symlink link is never
/// followed, a regular file required of the open descriptor, and at
/// most `limit + 1` bytes read, so an oversized file is headless
/// rather than loaded or silently truncated.
fn read_nested_link(path: &Path, limit: usize) -> Option<Vec<u8>> {
    use std::io::Read as _;
    use std::os::unix::fs::OpenOptionsExt as _;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut raw = Vec::new();
    file.take((limit + 1) as u64).read_to_end(&mut raw).ok()?;
    (raw.len() <= limit).then_some(raw)
}

/// (branch, detached HEAD) of a nested worktree read from its links as
/// files (Python `_nested_worktree_head`): any unreadable,
/// non-regular, symlinked or oversized link is headless, never a hang.
fn nested_worktree_head(path: &Path) -> (Option<String>, Option<String>) {
    const LIMIT: usize = 64 * 1024;
    let Some(raw) = read_nested_link(&path.join(".git"), LIMIT) else {
        return (None, None);
    };
    if !raw.starts_with(b"gitdir: ") {
        return (None, None);
    }
    // The administrative path is bytes (#2790): a lossy decode loses
    // the HEAD of a non-UTF8 nested worktree. Python strips the raw
    // line's ASCII whitespace, as here.
    let named = &raw[b"gitdir: ".len()..];
    let start = named
        .iter()
        .position(|byte| !byte.is_ascii_whitespace())
        .unwrap_or(named.len());
    let end = named
        .iter()
        .rposition(|byte| !byte.is_ascii_whitespace())
        .map_or(start, |index| index + 1);
    let mut admin = {
        use std::os::unix::ffi::OsStrExt as _;
        std::path::PathBuf::from(std::ffi::OsStr::from_bytes(&named[start..end]))
    };
    if !admin.is_absolute() {
        admin = path.join(admin);
    }
    let Some(head_raw) = read_nested_link(&admin.join("HEAD"), 4096) else {
        return (None, None);
    };
    let head = String::from_utf8_lossy(&head_raw).trim().to_string();
    if let Some(reference) = head.strip_prefix("ref: ") {
        let branch = reference.strip_prefix("refs/heads/").unwrap_or(reference);
        return (Some(branch.to_string()), None);
    }
    if head.len() == 40
        && head
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return (None, Some(head));
    }
    (None, None)
}

/// Show a live-owned slot's nested worktrees as rows, not
/// inconsistencies (#2790, Python `_present_nested_registrations`).
/// Output only: the census and every command acting on
/// `git-registration-without-row` are unchanged.
pub(crate) fn present_nested_registrations(
    items: Vec<crate::git_storage_state::CensusFinding>,
    live: &std::collections::HashSet<(String, String)>,
) -> (Vec<Value>, Vec<Value>) {
    let mut kept: Vec<Value> = Vec::new();
    let mut present: Vec<(String, String, std::path::PathBuf)> = Vec::new();
    for finding in items {
        let mut item = finding.value;
        let machine = item
            .get("machine")
            .and_then(Value::as_str)
            .map(str::to_string);
        let slot = item.get("slot").and_then(Value::as_str).map(str::to_string);
        let registered = match (&machine, &slot) {
            (Some(machine), Some(slot))
                if item.get("kind").and_then(Value::as_str)
                    == Some("git-registration-without-row")
                    && live.contains(&(machine.clone(), slot.clone())) =>
            {
                finding.registered_path
            }
            _ => None,
        };
        match registered {
            None => kept.push(item),
            Some(path) if registration_path_state(Some(&path)) == "other" => kept.push(item),
            Some(path) if registration_path_state(Some(&path)) == "present" => {
                present.push((machine.unwrap_or_default(), slot.unwrap_or_default(), path));
            }
            Some(_) => {
                if let Some(object) = item.as_object_mut() {
                    object.insert("kind".to_string(), json!(NESTED_REGISTRATION_ABSENT));
                    object.insert(
                        "remedy".to_string(),
                        json!(NESTED_REGISTRATION_ABSENT_REMEDY),
                    );
                }
                kept.push(item);
            }
        }
    }
    let mut rows: Vec<Value> = Vec::new();
    for (machine, slot, path) in &present {
        let ancestors = present
            .iter()
            .filter(|(other_machine, other_slot, other)| {
                other_machine == machine
                    && other_slot == slot
                    && other != path
                    && path.starts_with(other)
            })
            .count();
        let (branch, head) = nested_worktree_head(path);
        rows.push(json!({
            "machine": machine,
            "slot": slot,
            "path": crate::transfer_write::python_path_text(path),
            "branch": branch,
            "head": head,
            "depth": 1 + ancestors,
        }));
    }
    (kept, rows)
}

/// One nested row as status and doctor print it (Python
/// `_format_nested_row`).
pub(crate) fn format_nested_row(row: &Value) -> String {
    let text = |key: &str| {
        row.get(key)
            .and_then(Value::as_str)
            .filter(|v| !v.is_empty())
    };
    let place = if let Some(branch) = text("branch") {
        format!("branch={branch}")
    } else if let Some(head) = text("head") {
        format!("head={head}")
    } else {
        "head=?".to_string()
    };
    format!(
        "path={} {place} depth={}",
        text("path").unwrap_or_default(),
        row.get("depth").and_then(Value::as_i64).unwrap_or(1)
    )
}

/// The Python `status` command's output, envelope and human form.
///
/// Records come from [`status_records`]; the envelope, journals list
/// and human rendering mirror `_cmd_status`. Storage inconsistencies
/// are the filesystem and Git censuses (`parse_storage`,
/// `parse_storage_git`) merged and sorted the way the Python status
/// sorts them, instead of the empty list `parse_status` reports.
pub(crate) fn status_cli(
    root: Option<&Path>,
    machine_override: Option<&str>,
    all_machines: bool,
    slot_filter: Option<&str>,
    human: bool,
) -> Result<(String, i32)> {
    // A slot-scoped read is what a caller judges a recycle from, so
    // it keeps recycle's boundary (#3137): the whole command, the
    // configuration load and the storage census included, runs
    // wrkslots' Git with lazy fetching off and network commands
    // refused. A full status keeps the Git it always ran. The guard
    // covers this thread, and the read below runs its Git here.
    let _local = (slot_filter.is_some() && !all_machines)
        .then(|| crate::finish_write::no_git_network("status --slot"));
    // Published only from a read the registry did not change under
    // (#1200 rust-status-consistency).
    let (cfg, _selected) = load_cfg(root, machine_override)?;
    crate::global_state::consistent_read(&cfg.control, || {
        status_cli_once(root, machine_override, all_machines, slot_filter, human)
    })
}

fn status_cli_once(
    root: Option<&Path>,
    machine_override: Option<&str>,
    all_machines: bool,
    slot_filter: Option<&str>,
    human: bool,
) -> Result<(String, i32)> {
    let (cfg, selected) = load_cfg(root, machine_override)?;
    let config = crate::config_validate::load_config(root, machine_override)?;
    // Refuse a partial atomic update, like the Python status.
    {
        let mut leftovers: Vec<std::path::PathBuf> = Vec::new();
        let patterns = [
            "ACTIVE.",
            "ARCHIVED.",
            "CREATE.",
            "FINISH.",
            "HANDOFF.",
            "VALIDATE-BATCH-SEAL.",
        ];
        if let Ok(entries) = std::fs::read_dir(&cfg.control) {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if name.contains(".tmp.") && patterns.iter().any(|prefix| name.starts_with(prefix))
                {
                    leftovers.push(entry.path());
                }
                if name.starts_with("EVENTS.") && entry.path().is_dir() {
                    if let Ok(inner) = std::fs::read_dir(entry.path()) {
                        for item in inner.flatten() {
                            let inner_name = item.file_name().to_string_lossy().into_owned();
                            if inner_name.ends_with(".json.tmp")
                                || inner_name.contains(".json.tmp.")
                            {
                                leftovers.push(item.path());
                            }
                        }
                    }
                }
            }
        }
        leftovers.sort();
        if let Some(first) = leftovers.first() {
            return Err(format!(
                "partial atomic update found: {}; preserve it and use 'wrkslots recover'",
                first.display()
            ));
        }
    }
    let (all_machine_names, records_all, live) = status_records_with_live_owned(root, false)?;
    let machines: Vec<String> = if all_machines {
        all_machine_names.clone()
    } else {
        all_machine_names
            .iter()
            .filter(|machine| *machine == &selected)
            .cloned()
            .collect()
    };
    // Journals: outstanding recovery journals plus seal journals, as
    // file names, in the Python command's order.
    let journals_value = crate::journals_state::parse_journals(root)?;
    let mut journals: Vec<String> = journals_value
        .get("journals")
        .and_then(Value::as_array)
        .map(|names| {
            names
                .iter()
                .filter_map(|name| name.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    // Seal journals follow the ordinary journals, as in Python.
    {
        let mut seals: Vec<String> = Vec::new();
        if let Ok(entries) = std::fs::read_dir(&cfg.control) {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if name.starts_with("VALIDATE-BATCH-SEAL.") && name.ends_with(".journal") {
                    seals.push(name);
                }
            }
        }
        seals.sort();
        journals.extend(seals);
    }
    // Storage census: filesystem then Git findings, sorted by the
    // storage sort key, exactly as the Python status merges them.
    // #2790: a live-owned slot's nested worktrees are rows, not
    // inconsistencies (output only; the census is unchanged).
    let (inconsistencies, nested_rows) =
        present_nested_registrations(storage_inconsistencies(root, &records_all)?, &live);
    let mut records: Vec<Value> = Vec::new();
    for mut record in records_all {
        if !machines
            .iter()
            .any(|machine| Some(machine.as_str()) == record.get("machine").and_then(Value::as_str))
        {
            continue;
        }
        if let Some(wanted) = slot_filter {
            if record.get("slot").and_then(Value::as_str) != Some(wanted) {
                continue;
            }
        }
        let machine = record
            .get("machine")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let slot = record
            .get("slot")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let mine: Vec<Value> = inconsistencies
            .iter()
            .filter(|item| {
                item.get("machine").and_then(Value::as_str) == Some(machine.as_str())
                    && item.get("slot").and_then(Value::as_str) == Some(slot.as_str())
            })
            .cloned()
            .collect();
        let nested: Vec<Value> = nested_rows
            .iter()
            .filter(|row| {
                row.get("machine").and_then(Value::as_str) == Some(machine.as_str())
                    && row.get("slot").and_then(Value::as_str) == Some(slot.as_str())
            })
            .map(|row| {
                json!({
                    "path": row.get("path").cloned().unwrap_or(Value::Null),
                    "branch": row.get("branch").cloned().unwrap_or(Value::Null),
                    "head": row.get("head").cloned().unwrap_or(Value::Null),
                    "depth": row.get("depth").cloned().unwrap_or(Value::Null),
                })
            })
            .collect();
        if let Some(object) = record.as_object_mut() {
            object.insert("storage_inconsistencies".to_string(), Value::Array(mine));
            object.insert("nested_worktrees".to_string(), Value::Array(nested));
            // #2645, output only, as Python adds it beside the shared row.
            insert_owner_binding(object);
        }
        records.push(record);
    }
    let journal_reports = crate::journals_state::journal_reports(&cfg, &journals);
    // A warning field, not an exit: the readable roster still returns
    // 0, as for every other typed inconsistency (#1700).
    let exit_code = 0;
    if !human {
        let mut envelope = json!({
            "schema": 2,
            "project_root": cfg.root.to_string_lossy(),
            "worktrees_dir": cfg.worktrees.to_string_lossy(),
            "control_dir": cfg.control.to_string_lossy(),
            "layout": cfg.layout,
            "machines": machines,
            "active": records,
            "journals": journals,
            "interrupted_journals": journal_reports,
            "registry_storage_state": if inconsistencies.is_empty() { "consistent" } else { "inconsistent" },
            "registry_storage_inconsistencies": inconsistencies,
            "harness_checkouts": records.iter().filter(|r| r.get("harness_checkout").and_then(Value::as_bool) == Some(true)).filter_map(|r| r.get("slot").cloned()).collect::<Vec<_>>(),
        });
        if let (Some(local), Some(object)) =
            (config.get("local_override"), envelope.as_object_mut())
        {
            object.insert("local_override".to_string(), local.clone());
        }
        return Ok((
            format!(
                "{}\n",
                serde_json::to_string_pretty(&envelope)
                    .map_err(|error| format!("cannot encode status: {error}"))?
            ),
            exit_code,
        ));
    }
    let mut event_count = 0usize;
    for machine in &machines {
        let dir = cfg.control.join(format!("EVENTS.{machine}"));
        if dir.is_dir() {
            if let Ok(events) = crate::global_state::load_event_chain(&dir, machine) {
                event_count += events.len();
            }
        }
    }
    let mut out = format!(
        "project={} worktrees={} control={} layout={} active={} journals={} events={} registry_storage={} inconsistencies={}\n",
        cfg.root.display(),
        cfg.worktrees.display(),
        cfg.control.display(),
        cfg.layout,
        records.len(),
        journals.len(),
        event_count,
        if inconsistencies.is_empty() { "CONSISTENT" } else { "INCONSISTENT" },
        inconsistencies.len(),
    );
    if let Some(line) = crate::config_validate::local_override_line(&config) {
        out.push_str(&format!("{line}\n"));
    }
    for journal in &journals {
        out.push_str(&format!("RECOVERY REQUIRED: {journal}\n"));
    }
    for report in &journal_reports {
        out.push_str(&format!(
            "{}\n",
            crate::journals_state::format_journal_report(report)
        ));
    }
    for record in &records {
        let text = |key: &str| {
            record
                .get(key)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned()
        };
        let number = |key: &str| record.get(key).and_then(Value::as_i64).unwrap_or(0);
        let flag = |key: &str| record.get(key).and_then(Value::as_bool).unwrap_or(false);
        let row_inconsistencies = record
            .get("storage_inconsistencies")
            .and_then(Value::as_array)
            .map_or(0, Vec::len);
        out.push_str(&format!(
            "{}/{}: type={} agent={} task={} generation={} owner={} heartbeat_age={}s expired={} held={} inconsistencies={}\n",
            text("machine"),
            text("slot"),
            text("slot_type"),
            text("agent"),
            text("task"),
            number("generation"),
            text("owner_state"),
            number("heartbeat_age_seconds"),
            if flag("heartbeat_expired") { "yes" } else { "no" },
            if flag("held") { "yes" } else { "no" },
            row_inconsistencies,
        ));
        if record.get("owner_binding").and_then(Value::as_str) == Some("unbound") {
            out.push_str(&format!("  owner: {}\n", text("owner_binding_detail")));
        }
        if let Some(release) = record.get("owner_release").filter(|value| !value.is_null()) {
            out.push_str(&format!(
                "  {} (event {})\n",
                release
                    .get("summary")
                    .and_then(Value::as_str)
                    .unwrap_or_default(),
                release
                    .get("event_sequence")
                    .and_then(Value::as_i64)
                    .unwrap_or(0),
            ));
        }
        if let Some(process) = record.get("owner_process").filter(|value| !value.is_null()) {
            out.push_str(&format!(
                "  owner process: pid={} comm={} started={} cgroup={} argv={}\n",
                display_value(process.get("pid")),
                display_value(process.get("comm")),
                display_value(process.get("started_at")),
                display_value(process.get("cgroup")),
                display_value(process.get("argv")),
            ));
        }
        for row in record
            .get("nested_worktrees")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or(&[])
        {
            out.push_str(&format!("  NESTED {}\n", format_nested_row(row)));
        }
    }
    {
        let harness_rows: Vec<&Value> = records
            .iter()
            .filter(|r| r.get("harness_checkout").and_then(Value::as_bool) == Some(true))
            .collect();
        if !harness_rows.is_empty() {
            out.push_str(&format!(
                "harness-checkouts: {} slot(s) include harness repo {:?}\n",
                harness_rows.len(),
                cfg.harness_repo.clone().unwrap_or_default()
            ));
            for value in harness_rows {
                out.push_str(&format!(
                    "  HARNESS-CHECKOUT {}/{}: reason={:?} retire: publish work, wrkslots finish, normal remove, then recreate product-only\n",
                    value.get("machine").and_then(Value::as_str).unwrap_or_default(),
                    value.get("slot").and_then(Value::as_str).unwrap_or_default(),
                    value.get("harness_checkout_reason").and_then(Value::as_str),
                ));
            }
        }
    }
    for item in &inconsistencies {
        let text = |key: &str| item.get(key).and_then(Value::as_str);
        let identity = [
            text("machine"),
            text("slot_type"),
            text("slot"),
            text("checkout"),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join("/");
        out.push_str(&format!(
            "INCONSISTENT kind={} target={}: {}\n  REMEDY: {}\n",
            text("kind").unwrap_or_default(),
            if identity.is_empty() {
                "-".to_owned()
            } else {
                identity
            },
            text("detail").unwrap_or_default(),
            text("remedy").unwrap_or_default(),
        ));
    }
    Ok((out, exit_code))
}
