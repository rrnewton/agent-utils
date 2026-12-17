//! `services transients` (#2441): a read-only record of every live transient unit (scopes and
//! services made through the systemd API) and a later check that each one is still known to
//! systemd by name while its cgroup still runs.
//!
//! A user-manager daemon-reload has been seen to make systemd report a live transient scope as
//! dead, which blinds anything that finds a unit by name (a meter that stops or reads a unit by
//! its name). An operator who must reload (the one-time move of a unit file to link form) saves
//! the list before the reload and checks it after. The check compares the two views such a meter
//! depends on: systemd's state for the unit name, and the kernel's cgroup with its accounting
//! files. A unit whose cgroup still has processes but whose name systemd no longer reports as
//! active, or whose cgroup changed or stopped accounting, is LOST: exactly the failure above.
//! Evidence that cannot be read is LOST too, never ended (#3023): exit 0 says no live unit was
//! lost, and a cgroup that is still there but unreadable, gone under a name systemd still calls
//! alive, never recorded, or without accounting that read both times has not shown that. A
//! cgroup that is gone while systemd lists the unit absent, inactive, failed or `active/exited`
//! with nothing running stays ended, because that is what a finished transient normally looks
//! like (#3161 transients-exited-lost).

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::io::{Read as _, Write as _};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use serde_json::{json, Value};

use super::host::Host;

/// The record's schema.
pub const SCHEMA: &str = "agentctl-services-transients/v1";

/// The most a record may hold. A typical pretty-printed row is about 380 bytes, so this is
/// roughly 88,000 transient units: far past a host's list, far short of an unbounded read.
const MAX_RECORD_BYTES: u64 = 32 * 1024 * 1024;

/// The `systemctl show` properties the record needs.
pub const PROPERTIES: &str = "Id,Transient,LoadState,ActiveState,SubState,ControlGroup,MainPID";

/// What systemd says about one unit, as `systemctl show` key/value pairs.
pub type ShowFields = BTreeMap<String, String>;

/// One transient unit: systemd's view and the kernel's.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Transient {
    /// The unit name.
    pub unit: String,
    /// systemd's `ActiveState`.
    pub active_state: String,
    /// systemd's `SubState`.
    pub sub_state: String,
    /// The unit's cgroup, relative to the cgroup root.
    pub control_group: String,
    /// `MainPID` (0: none, as for a scope).
    pub main_pid: u32,
    /// `cgroup.events` says `populated 1`; `None` when the cgroup cannot be read.
    pub populated: Option<bool>,
    /// Processes in `cgroup.procs` (this level only).
    pub processes: Option<usize>,
    /// `cpu.stat` `usage_usec`: the CPU accounting a meter reads.
    pub cpu_usage_usec: Option<u64>,
    /// `memory.current`.
    pub memory_current: Option<u64>,
}

impl Transient {
    fn to_json(&self) -> Value {
        json!({
            "unit": self.unit,
            "active_state": self.active_state,
            "sub_state": self.sub_state,
            "control_group": self.control_group,
            "main_pid": self.main_pid,
            "populated": self.populated,
            "processes": self.processes,
            "cpu_usage_usec": self.cpu_usage_usec,
            "memory_current": self.memory_current,
        })
    }

    fn from_json(value: &Value) -> Result<Self, String> {
        // A field that is present and not null must have the type the tool writes, refused
        // with the unit and field named. Missing and null accounting stays `None`: a live
        // unit with no recorded accounting is then lost by the verdict, which says more
        // than a parse error would. `main_pid` is part of systemd's view rather than the
        // accounting, and the tool always writes it, so it is required below: a defaulted
        // 0 must never be the evidence that an exited unit has nothing running (#3161
        // transients-exited-lost). Unknown fields keep today's reading.
        let unit = value["unit"]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| "a saved unit has no unit".to_owned())?;
        if unit.is_empty() {
            return Err("a saved unit has an empty unit name".to_owned());
        }
        let text = |name: &str| {
            value[name]
                .as_str()
                .map(str::to_owned)
                .ok_or_else(|| format!("{unit}: a saved unit has no {name}"))
        };
        let active_state = text("active_state")?;
        let sub_state = text("sub_state")?;
        let control_group = text("control_group")?;
        if !control_group_is_valid(&control_group) {
            return Err(format!(
                "{unit}: control_group is not a cgroup path systemd could write"
            ));
        }
        let present = |name: &str| value.get(name).filter(|field| !field.is_null());
        let count = |name: &str| -> Result<Option<u64>, String> {
            match present(name) {
                None => Ok(None),
                Some(field) => field
                    .as_u64()
                    .map(Some)
                    .ok_or_else(|| format!("{unit}: {name} is not an unsigned count")),
            }
        };
        let populated = match present("populated") {
            None => None,
            Some(field) => Some(
                field
                    .as_bool()
                    .ok_or_else(|| format!("{unit}: populated is not a boolean"))?,
            ),
        };
        let main_pid = match count("main_pid")? {
            None => return Err(format!("{unit}: a saved unit has no main_pid")),
            Some(pid) => u32::try_from(pid)
                .map_err(|_| format!("{unit}: main_pid {pid} does not fit in a process id"))?,
        };
        let processes =
            match count("processes")? {
                None => None,
                Some(processes) => Some(usize::try_from(processes).map_err(|_| {
                    format!("{unit}: processes {processes} does not fit in a count")
                })?),
            };
        let cpu_usage_usec = count("cpu_usage_usec")?;
        let memory_current = count("memory_current")?;
        Ok(Self {
            unit,
            active_state,
            sub_state,
            control_group,
            main_pid,
            populated,
            processes,
            cpu_usage_usec,
            memory_current,
        })
    }
}

/// Read every loaded transient scope and service: systemd's view, then its cgroup files under
/// `cgroup_root`.
pub fn collect(host: &dyn Host, cgroup_root: &Path) -> Result<Vec<Transient>, String> {
    let mut transients = Vec::new();
    for fields in host.transient_units()? {
        if fields.get("Transient").map(String::as_str) != Some("yes") {
            continue;
        }
        // The fields the verdict trusts must be there. An absent `ControlGroup` would
        // otherwise read as the cleared cgroup of finished work, and an absent or
        // unparseable `MainPID` as no main process, which is exactly the evidence an
        // exited unit needs to count as ended (#3161 transients-exited-lost). A scope has
        // no main process, so systemd may not name one for it.
        let unit = fields.get("Id").cloned().unwrap_or_default();
        if unit.is_empty() {
            return Err("a transient unit: systemctl show gave no Id".to_owned());
        }
        let required = |name: &str| {
            fields
                .get(name)
                .cloned()
                .ok_or_else(|| format!("{unit}: systemctl show gave no {name}"))
        };
        let control_group = required("ControlGroup")?;
        let main_pid = match fields.get("MainPID") {
            Some(value) => value
                .parse::<u32>()
                .map_err(|_| format!("{unit}: MainPID {value:?} is not a process id"))?,
            None if unit.ends_with(".scope") => 0,
            None => return Err(format!("{unit}: systemctl show gave no MainPID")),
        };
        let active_state = required("ActiveState")?;
        let sub_state = required("SubState")?;
        let mut transient = Transient {
            unit,
            active_state,
            sub_state,
            main_pid,
            control_group: control_group.clone(),
            populated: None,
            processes: None,
            cpu_usage_usec: None,
            memory_current: None,
        };
        read_cgroup(host, cgroup_root, &mut transient);
        transients.push(transient);
    }
    transients.sort_by(|left, right| left.unit.cmp(&right.unit));
    Ok(transients)
}

/// Whether a control group is a path systemd could write: empty, or a leading `/`, at least
/// one component, and every component non-empty and neither `.` nor `..`, with no NUL.
/// Backslashes stay, because systemd escapes unit names with them. Anything else escapes or
/// ignores the root the operator named, and `/` alone is the root itself, whose files are the
/// whole machine's.
fn control_group_is_valid(control_group: &str) -> bool {
    if control_group.is_empty() {
        return true;
    }
    if control_group.contains('\0') {
        return false;
    }
    let Some(relative) = control_group.strip_prefix('/') else {
        return false;
    };
    relative
        .split('/')
        .all(|component| !component.is_empty() && component != "." && component != "..")
}

/// The cgroup directory of a `ControlGroup` value. An invalid one reads no cgroup here, as an
/// empty one does; in a record it is a load error instead.
fn cgroup_dir(cgroup_root: &Path, control_group: &str) -> Option<PathBuf> {
    (!control_group.is_empty() && control_group_is_valid(control_group))
        .then(|| cgroup_root.join(&control_group[1..]))
}

/// Whether the recorded cgroup directory is there, separately from its contents: a directory
/// that is gone is what a finished transient leaves, and one that is still there but unreadable
/// is evidence the check could not read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CgroupPresence {
    /// No valid recorded path.
    NoPath,
    /// `metadata` on the directory says not found.
    Gone,
    /// It is a directory.
    Present,
    /// Anything else: another error, or not a directory.
    Unreadable,
}

fn cgroup_presence(cgroup_root: &Path, control_group: &str) -> CgroupPresence {
    let Some(directory) = cgroup_dir(cgroup_root, control_group) else {
        return CgroupPresence::NoPath;
    };
    match fs::metadata(&directory) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => CgroupPresence::Gone,
        Ok(metadata) if metadata.is_dir() => CgroupPresence::Present,
        _ => CgroupPresence::Unreadable,
    }
}

/// The `populated` line of `cgroup.events`, exactly `0` or `1`. No line, or another value, is
/// unreadable evidence, never positive evidence of no processes.
fn parse_populated(text: &str) -> Option<bool> {
    let value = text
        .lines()
        .find_map(|line| line.strip_prefix("populated "))?;
    match value.trim() {
        "0" => Some(false),
        "1" => Some(true),
        _ => None,
    }
}

fn read_cgroup(host: &dyn Host, cgroup_root: &Path, transient: &mut Transient) {
    let Some(directory) = cgroup_dir(cgroup_root, &transient.control_group) else {
        return;
    };
    // A file is read through the host only when it is a regular file, so a FIFO, device or
    // directory where an accounting file belongs is unreadable evidence, never a hang. The
    // real cgroup files are regular. A swap for a FIFO between this look and the host's open
    // can still block, because the host read has no `O_NONBLOCK`.
    let read = |name: &str| {
        let path = directory.join(name);
        if !fs::metadata(&path).is_ok_and(|metadata| metadata.is_file()) {
            return None;
        }
        host.read_file(&path)
            .and_then(|bytes| String::from_utf8(bytes).ok())
    };
    transient.populated = read("cgroup.events").and_then(|text| parse_populated(&text));
    transient.processes = read("cgroup.procs").map(|text| text.lines().count());
    transient.cpu_usage_usec = read("cpu.stat").and_then(|text| {
        text.lines()
            .find_map(|line| line.strip_prefix("usage_usec "))
            .and_then(|value| value.trim().parse().ok())
    });
    transient.memory_current = read("memory.current").and_then(|text| text.trim().parse().ok());
}

/// The record `--save` writes.
#[must_use]
pub fn record(transients: &[Transient], taken_at: f64) -> Value {
    json!({
        "schema": SCHEMA,
        "taken_at": taken_at,
        "units": transients.iter().map(Transient::to_json).collect::<Vec<_>>(),
    })
}

/// Write the record to `path`, which must not exist yet.
pub fn save(path: &Path, document: &Value) -> Result<(), String> {
    let mut bytes = serde_json::to_vec_pretty(document).map_err(|error| error.to_string())?;
    bytes.push(b'\n');
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .map_err(|error| format!("{}: {error}", path.display()))?;
    file.write_all(&bytes)
        .and_then(|()| file.sync_all())
        .map_err(|error| format!("{}: {error}", path.display()))
}

/// Read a record `--save` wrote: one bounded regular file, opened without blocking and
/// checked through that descriptor, so a FIFO record is refused rather than waited on and a
/// huge one is refused by name before it is read. A symlink to a regular record stays allowed,
/// because this is an operator's file, not private state. Schema, the units list and unknown
/// fields keep today's reading, so a newer record still loads.
pub fn load(path: &Path) -> Result<Vec<Transient>, String> {
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
        .map_err(|error| format!("{}: {error}", path.display()))?;
    let metadata = file
        .metadata()
        .map_err(|error| format!("{}: {error}", path.display()))?;
    if !metadata.is_file() {
        return Err(format!("{}: not a regular file", path.display()));
    }
    let over = |bytes: u64| {
        format!(
            "{}: {bytes} bytes, over the {MAX_RECORD_BYTES}-byte record limit",
            path.display()
        )
    };
    if metadata.len() > MAX_RECORD_BYTES {
        return Err(over(metadata.len()));
    }
    let mut bytes = Vec::new();
    std::io::Read::by_ref(&mut file)
        .take(MAX_RECORD_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("{}: {error}", path.display()))?;
    let read = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
    if read > MAX_RECORD_BYTES {
        return Err(over(read));
    }
    let document: Value = serde_json::from_slice(&bytes)
        .map_err(|error| format!("{}: not JSON: {error}", path.display()))?;
    if document["schema"] != SCHEMA {
        return Err(format!(
            "{}: schema {} is not {SCHEMA}",
            path.display(),
            document["schema"]
        ));
    }
    let units: Vec<Transient> = document["units"]
        .as_array()
        .ok_or_else(|| format!("{}: no units list", path.display()))?
        .iter()
        .map(Transient::from_json)
        .collect::<Result<_, _>>()?;
    let mut seen = BTreeSet::new();
    for unit in &units {
        if !seen.insert(unit.unit.as_str()) {
            return Err(format!(
                "{}: unit {} is recorded twice",
                path.display(),
                unit.unit
            ));
        }
    }
    Ok(units)
}

/// systemd states that still count as alive for a unit found by name.
fn alive_state(state: &str) -> bool {
    matches!(state, "active" | "reloading" | "activating" | "refreshing")
}

/// Finished work systemd keeps by name: a remain-after-exit service reads `active/exited`
/// once its main process is gone, so the active state alone cannot say whether anything
/// runs (#3161 transients-exited-lost). Nothing running needs positive evidence beside the
/// substate: no main pid, and either no cgroup named or a cgroup that read as empty. An
/// exited unit whose named cgroup did not read, whose cgroup is populated, or that still
/// names a main pid stays protected, because unreadable evidence is lost, never ended.
fn finished_exited(transient: &Transient) -> bool {
    transient.active_state == "active"
        && transient.sub_state == "exited"
        && transient.main_pid == 0
        && transient.populated != Some(true)
        && (transient.control_group.is_empty() || transient.populated == Some(false))
}

/// Whether systemd's view of one unit still counts as alive: an alive state that is not
/// finished remain-after-exit work.
fn alive(transient: &Transient) -> bool {
    alive_state(&transient.active_state) && !finished_exited(transient)
}

/// The verdict on one saved unit, in this order: a unit that was not live in the record is not
/// lost by the reload; a cgroup that read as empty ended; evidence that did not read is lost
/// unless the directory is gone and systemd no longer calls the unit alive, which is finished
/// work; a populated cgroup still needs systemd, the same cgroup, and accounting that read
/// both times.
fn verdict(
    before: &Transient,
    now: Option<&Transient>,
    kernel: &Transient,
    presence: CgroupPresence,
) -> (&'static str, String) {
    // `kernel` is the saved unit's cgroup read now, whether or not systemd still names it.
    // Live in the record means systemd reported the unit alive then or the cgroup was
    // populated then, so a failed unit with processes lingering is still protected and an
    // activating one with no processes yet is too. Remain-after-exit work that had already
    // finished was not live, whether systemd had cleared its cgroup or left an empty one.
    if !alive(before) && before.populated != Some(true) {
        return (
            "ended",
            "it was not live when the record was taken".to_owned(),
        );
    }
    match kernel.populated {
        Some(false) => {
            return (
                "ended",
                "its cgroup has no processes now (its work ended, or it was stopped)".to_owned(),
            );
        }
        None => {
            return match presence {
                CgroupPresence::Present => (
                    "lost",
                    "its cgroup is still there, but cgroup.events cannot be read".to_owned(),
                ),
                CgroupPresence::Unreadable => ("lost", "its cgroup cannot be examined".to_owned()),
                CgroupPresence::NoPath => (
                    "lost",
                    "the record names no cgroup for a unit that was live".to_owned(),
                ),
                CgroupPresence::Gone => match now {
                    Some(now) if alive(now) => (
                        "lost",
                        format!(
                            "systemd reports it {}/{}, but its recorded cgroup is gone",
                            now.active_state, now.sub_state
                        ),
                    ),
                    _ => (
                        "ended",
                        "its recorded cgroup is gone and systemd no longer reports it alive \
                         (its work ended, or it was stopped)"
                            .to_owned(),
                    ),
                },
            };
        }
        Some(true) => {}
    }
    let Some(now) = now else {
        return (
            "lost",
            "its cgroup still has processes, but systemd no longer lists the unit by name"
                .to_owned(),
        );
    };
    if !alive(now) {
        return (
            "lost",
            format!(
                "its cgroup still has processes, but systemd reports it {}/{}",
                now.active_state, now.sub_state
            ),
        );
    }
    if now.control_group != before.control_group {
        return (
            "lost",
            format!(
                "systemd now names cgroup {} instead of {}",
                now.control_group, before.control_group
            ),
        );
    }
    let (old, new) = match (before.cpu_usage_usec, kernel.cpu_usage_usec) {
        (None, _) => {
            return (
                "lost",
                "its cpu.stat did not read when the record was taken, so its accounting \
                 cannot be compared"
                    .to_owned(),
            );
        }
        (Some(_), None) => {
            return ("lost", "its cpu.stat can no longer be read".to_owned());
        }
        (Some(old), Some(new)) if new < old => {
            return (
                "lost",
                format!("its cpu.stat usage_usec went back from {old} to {new} (a new cgroup?)"),
            );
        }
        (Some(old), Some(new)) => (old, new),
    };
    (
        "kept",
        format!(
            "{}/{}, cgroup populated, cpu usage {old} -> {new} usec",
            now.active_state, now.sub_state
        ),
    )
}

/// The outcome of `--check`.
pub struct CheckReport {
    /// The JSON report (schema `agentctl-services-transients-check/v1`).
    pub document: Value,
    /// The text report.
    pub text: String,
    /// 0: every saved unit was kept or ended; 1: a unit was lost.
    pub exit_code: i32,
}

/// Compare the saved record with what systemd and the kernel say now.
pub fn check(
    host: &dyn Host,
    cgroup_root: &Path,
    saved: &[Transient],
) -> Result<CheckReport, String> {
    let current = collect(host, cgroup_root)?;
    let by_name: BTreeMap<&str, &Transient> = current
        .iter()
        .map(|transient| (transient.unit.as_str(), transient))
        .collect();
    let mut rows = Vec::new();
    let mut text = String::new();
    let mut lost = 0;
    for before in saved {
        let now = by_name.get(before.unit.as_str()).copied();
        // The kernel's view of the cgroup the unit had, read now.
        let mut kernel = before.clone();
        kernel.populated = None;
        kernel.processes = None;
        kernel.cpu_usage_usec = None;
        kernel.memory_current = None;
        read_cgroup(host, cgroup_root, &mut kernel);
        // Presence after the files, so a unit that finishes during the read is gone rather
        // than present but unreadable.
        let presence = cgroup_presence(cgroup_root, &before.control_group);
        let (verdict, detail) = verdict(before, now, &kernel, presence);
        if verdict == "lost" {
            lost += 1;
        }
        text.push_str(&format!(
            "{}: {} ({}): {detail}\n",
            before.unit,
            verdict.to_uppercase(),
            before.control_group
        ));
        rows.push(json!({
            "unit": before.unit,
            "verdict": verdict,
            "detail": detail,
            "before": before.to_json(),
            "now": now.map(Transient::to_json),
            "cgroup_now": {
                "populated": kernel.populated,
                "processes": kernel.processes,
                "cpu_usage_usec": kernel.cpu_usage_usec,
                "memory_current": kernel.memory_current,
            },
        }));
    }
    let new_units: Vec<&str> = current
        .iter()
        .filter(|transient| !saved.iter().any(|before| before.unit == transient.unit))
        .map(|transient| transient.unit.as_str())
        .collect();
    if !new_units.is_empty() {
        text.push_str(&format!(
            "{} transient unit(s) started since the record: {}\n",
            new_units.len(),
            new_units.join(", ")
        ));
    }
    text.push_str(&if lost == 0 {
        format!(
            "ok: none of the {} recorded transient unit(s) was lost\n",
            saved.len()
        )
    } else {
        format!(
            "LOST: {lost} of {} recorded transient unit(s)\n",
            saved.len()
        )
    });
    let exit_code = i32::from(lost > 0);
    Ok(CheckReport {
        document: json!({
            "schema": "agentctl-services-transients-check/v1",
            "units": rows,
            "new_units": new_units,
            "lost": lost,
            "exit_code": exit_code,
        }),
        text,
        exit_code,
    })
}

/// The text listing for a plain run or `--save`.
#[must_use]
pub fn listing(transients: &[Transient]) -> String {
    let mut text = String::new();
    for transient in transients {
        text.push_str(&format!(
            "{} {}/{} cgroup {} populated {} processes {} cpu_usage_usec {}\n",
            transient.unit,
            transient.active_state,
            transient.sub_state,
            transient.control_group,
            transient
                .populated
                .map_or_else(|| "?".to_owned(), |value| value.to_string()),
            transient
                .processes
                .map_or_else(|| "?".to_owned(), |value| value.to_string()),
            transient
                .cpu_usage_usec
                .map_or_else(|| "?".to_owned(), |value| value.to_string()),
        ));
    }
    text.push_str(&format!("{} transient unit(s)\n", transients.len()));
    text
}

/// Seconds since the epoch for the record.
#[must_use]
pub fn now_seconds(host: &dyn Host) -> f64 {
    host.now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs_f64())
        .unwrap_or(0.0)
}

#[cfg(test)]
mod tests {
    use super::super::host::UnitState;
    use super::*;
    use std::os::unix::fs::symlink;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, SystemTime};

    const SCOPE: &str = "/user.slice/app.slice/run.scope";

    /// The unit fields it is given, real file reads, and nothing else.
    struct FakeHost(Vec<ShowFields>);

    impl Host for FakeHost {
        fn service_units(&self) -> Result<Vec<String>, String> {
            Ok(Vec::new())
        }
        fn show(&self, _units: &[String]) -> Result<Vec<UnitState>, String> {
            Ok(Vec::new())
        }
        fn cat(&self, unit: &str) -> Result<String, String> {
            Err(format!("no unit {unit}"))
        }
        fn stop(&self, _unit: &str) -> Result<(), String> {
            Ok(())
        }
        fn reset_failed(&self, _unit: &str) {}
        fn restart(&self, _unit: &str) -> Result<(), String> {
            Ok(())
        }
        fn start(&self, _unit: &str) -> Result<(), String> {
            Ok(())
        }
        fn daemon_reload(&self) -> Result<(), String> {
            Ok(())
        }
        fn transient_units(&self) -> Result<Vec<ShowFields>, String> {
            Ok(self.0.clone())
        }
        fn systemd_run(&self, _args: &[String]) -> Result<(), String> {
            Ok(())
        }
        fn binary_commit(&self, _binary: &Path) -> Option<String> {
            None
        }
        fn file_sha256(&self, _path: &Path) -> Option<String> {
            None
        }
        fn read_file(&self, path: &Path) -> Option<Vec<u8>> {
            fs::read(path).ok()
        }
        fn process_exe(&self, _pid: u32) -> Option<PathBuf> {
            None
        }
        fn process_children(&self, _pid: u32) -> Option<Vec<u32>> {
            Some(Vec::new())
        }
        fn process_environ(&self, _pid: u32) -> Option<Vec<(String, String)>> {
            None
        }
        fn run(
            &self,
            _program: &Path,
            _args: &[String],
            _environment: &[(String, String)],
        ) -> Result<(i32, String), String> {
            Err("this host runs nothing".to_owned())
        }
        fn headless_status(&self, _socket: &Path) -> Result<Value, String> {
            Err("no headless wrapper".to_owned())
        }
        fn now(&self) -> SystemTime {
            SystemTime::now()
        }
        fn sleep(&self, _duration: Duration) {}
    }

    struct Scratch(PathBuf);

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn scratch_dir(label: &str) -> Scratch {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "agentctl-transients-{label}-{}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&path).unwrap();
        Scratch(path)
    }

    fn make_fifo(path: &Path) {
        let name = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: `name` is a valid NUL-terminated path; mkfifo only creates the node.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0, "mkfifo");
    }

    /// One scope systemd calls `active`, populated, with accounting that read.
    fn unit(active: &str) -> Transient {
        Transient {
            unit: "run.scope".to_owned(),
            active_state: active.to_owned(),
            sub_state: match active {
                "active" => "running",
                "activating" => "start",
                "deactivating" => "stop",
                _ => "dead",
            }
            .to_owned(),
            control_group: SCOPE.to_owned(),
            main_pid: 0,
            populated: Some(true),
            processes: Some(2),
            cpu_usage_usec: Some(1_000),
            memory_current: Some(1_048_576),
        }
    }

    fn kernel(populated: Option<bool>, cpu_usage_usec: Option<u64>) -> Transient {
        let mut kernel = unit("active");
        kernel.populated = populated;
        kernel.cpu_usage_usec = cpu_usage_usec;
        kernel
    }

    fn fields(active: &str) -> ShowFields {
        let shown = unit(active);
        [
            ("Id", shown.unit.as_str()),
            ("Transient", "yes"),
            ("LoadState", "loaded"),
            ("ActiveState", shown.active_state.as_str()),
            ("SubState", shown.sub_state.as_str()),
            ("ControlGroup", SCOPE),
            ("MainPID", "0"),
        ]
        .into_iter()
        .map(|(key, value)| (key.to_owned(), value.to_owned()))
        .collect()
    }

    fn write_cgroup(root: &Path) -> PathBuf {
        let directory = root.join(&SCOPE[1..]);
        fs::create_dir_all(&directory).unwrap();
        fs::write(directory.join("cgroup.events"), "populated 1\nfrozen 0\n").unwrap();
        fs::write(directory.join("cgroup.procs"), "4242\n4243\n").unwrap();
        fs::write(directory.join("cpu.stat"), "usage_usec 5000\nuser_usec 1\n").unwrap();
        fs::write(directory.join("memory.current"), "1048576\n").unwrap();
        directory
    }

    #[test]
    fn a_live_unit_whose_cgroup_cannot_be_read_is_lost() {
        let before = unit("active");
        let unreadable = kernel(None, None);
        // There, but `cgroup.events` did not read, whatever systemd says now.
        for now in [None, Some(unit("active")), Some(unit("inactive"))] {
            let (judged, detail) =
                verdict(&before, now.as_ref(), &unreadable, CgroupPresence::Present);
            assert_eq!(judged, "lost", "{detail}");
            assert_eq!(
                detail, "its cgroup is still there, but cgroup.events cannot be read",
                "{detail}"
            );
        }
        let (judged, detail) = verdict(&before, None, &unreadable, CgroupPresence::Unreadable);
        assert_eq!(judged, "lost", "{detail}");
        assert!(detail.contains("cannot be examined"), "{detail}");
        // Gone under the root the check was given, while systemd still reports the unit
        // alive in that cgroup: the two views disagree, and the absent one does not win.
        let (judged, detail) = verdict(
            &before,
            Some(&unit("active")),
            &unreadable,
            CgroupPresence::Gone,
        );
        assert_eq!(judged, "lost", "{detail}");
        assert_eq!(
            detail, "systemd reports it active/running, but its recorded cgroup is gone",
            "{detail}"
        );
        let (judged, detail) = verdict(
            &before,
            Some(&unit("activating")),
            &unreadable,
            CgroupPresence::Gone,
        );
        assert_eq!(judged, "lost", "{detail}");
        assert!(detail.contains("activating/start"), "{detail}");
        // No recorded cgroup for a unit that was live reads no kernel view at all.
        let mut no_path = unit("active");
        no_path.control_group = String::new();
        let (judged, detail) = verdict(
            &no_path,
            Some(&unit("active")),
            &unreadable,
            CgroupPresence::NoPath,
        );
        assert_eq!(judged, "lost", "{detail}");
        assert!(detail.contains("names no cgroup"), "{detail}");
    }

    #[test]
    fn a_gone_or_empty_cgroup_of_a_dead_unit_is_ended() {
        let before = unit("active");
        // The normal finished transient: systemd removed the cgroup, and the name is
        // absent, inactive, failed or on its way down.
        for now in [
            None,
            Some(unit("inactive")),
            Some(unit("failed")),
            Some(unit("deactivating")),
        ] {
            let (judged, detail) = verdict(
                &before,
                now.as_ref(),
                &kernel(None, None),
                CgroupPresence::Gone,
            );
            assert_eq!(judged, "ended", "{detail}");
            assert!(detail.contains("recorded cgroup is gone"), "{detail}");
        }
        // Empty in a directory that still exists is ended, in today's sentence.
        let (judged, detail) = verdict(
            &before,
            Some(&unit("active")),
            &kernel(Some(false), Some(1_200)),
            CgroupPresence::Present,
        );
        assert_eq!(judged, "ended", "{detail}");
        assert!(detail.contains("has no processes now"), "{detail}");
    }

    #[test]
    fn a_unit_that_was_not_live_is_not_lost() {
        // A stale failed scope with a directory left behind does not fail the window, and
        // neither does a dead name since reused by a populated cgroup.
        for populated_then in [Some(false), None] {
            let mut before = unit("failed");
            before.populated = populated_then;
            for (now, kernel, presence) in [
                (None, kernel(None, None), CgroupPresence::Present),
                (
                    Some(unit("inactive")),
                    kernel(Some(true), Some(5_000)),
                    CgroupPresence::Present,
                ),
                (
                    Some(unit("active")),
                    kernel(Some(true), Some(5_000)),
                    CgroupPresence::Present,
                ),
            ] {
                let (judged, detail) = verdict(&before, now.as_ref(), &kernel, presence);
                assert_eq!(judged, "ended", "{detail}");
                assert!(detail.contains("not live"), "{detail}");
            }
        }
        // Failed with processes lingering was live, and still populated it stays lost.
        let before = unit("failed");
        let (judged, detail) = verdict(
            &before,
            Some(&unit("failed")),
            &kernel(Some(true), Some(5_000)),
            CgroupPresence::Present,
        );
        assert_eq!(judged, "lost", "{detail}");
        assert!(detail.contains("still has processes"), "{detail}");
        // Activating with no processes yet was live too.
        let mut before = unit("activating");
        before.populated = Some(false);
        let (judged, detail) = verdict(&before, None, &kernel(None, None), CgroupPresence::Present);
        assert_eq!(judged, "lost", "{detail}");
    }

    /// Remain-after-exit work as a reload window records it (#3161 transients-exited-lost):
    /// `active/exited`, no main pid, and systemd has cleared the cgroup. A caller that
    /// wants the kept empty directory puts the path and its empty reading back.
    fn exited() -> Transient {
        let mut exited = unit("active");
        exited.sub_state = "exited".to_owned();
        exited.control_group = String::new();
        exited.populated = None;
        exited.processes = None;
        exited.cpu_usage_usec = None;
        exited.memory_current = None;
        exited
    }

    #[test]
    fn exited_work_with_nothing_running_is_ended_not_lost() {
        // The 2026-12-17 reload window: 84 of 272 read LOST, and every one was this row,
        // unchanged before and after. Two more of the same 86 kept an empty cgroup and
        // read ended, so whether systemd cleared the directory decided the verdict.
        for now in [Some(exited()), None, Some(unit("inactive"))] {
            let (judged, detail) = verdict(
                &exited(),
                now.as_ref(),
                &kernel(None, None),
                CgroupPresence::NoPath,
            );
            assert_eq!(judged, "ended", "{detail}");
            assert!(detail.contains("not live"), "{detail}");
        }
        let mut kept_directory = exited();
        kept_directory.control_group = SCOPE.to_owned();
        kept_directory.populated = Some(false);
        kept_directory.processes = Some(0);
        kept_directory.cpu_usage_usec = Some(1_000);
        let (judged, detail) = verdict(
            &kept_directory,
            Some(&kept_directory.clone()),
            &kernel(Some(false), Some(1_000)),
            CgroupPresence::Present,
        );
        assert_eq!(judged, "ended", "{detail}");
        assert!(detail.contains("not live"), "{detail}");
        // The same unit finishing during the window: live in the record, then
        // `active/exited` with its cgroup gone is the normal end of remain-after-exit
        // work, not a disagreement. systemd still naming the gone cgroup is one.
        let (judged, detail) = verdict(
            &unit("active"),
            Some(&exited()),
            &kernel(None, None),
            CgroupPresence::Gone,
        );
        assert_eq!(judged, "ended", "{detail}");
        assert!(detail.contains("recorded cgroup is gone"), "{detail}");
        let mut naming_gone = exited();
        naming_gone.control_group = SCOPE.to_owned();
        let (judged, detail) = verdict(
            &unit("active"),
            Some(&naming_gone),
            &kernel(None, None),
            CgroupPresence::Gone,
        );
        assert_eq!(judged, "lost", "{detail}");
        assert!(detail.contains("active/exited"), "{detail}");
        // Processes still in the recorded cgroup stay the failure the check exists for,
        // whatever substate systemd now prints.
        let (judged, detail) = verdict(
            &unit("active"),
            Some(&exited()),
            &kernel(Some(true), Some(5_000)),
            CgroupPresence::Present,
        );
        assert_eq!(judged, "lost", "{detail}");
        assert!(detail.contains("still has processes"), "{detail}");
        assert!(detail.contains("active/exited"), "{detail}");
    }

    #[test]
    fn an_exited_substate_alone_does_not_drop_protection() {
        // An exited unit whose cgroup is populated had processes lingering, so it was
        // live: unlisted now it is lost, and still named in the same cgroup with
        // accounting that read both times it is kept.
        let mut lingering = unit("active");
        lingering.sub_state = "exited".to_owned();
        let (judged, detail) = verdict(
            &lingering,
            None,
            &kernel(Some(true), Some(5_000)),
            CgroupPresence::Present,
        );
        assert_eq!(judged, "lost", "{detail}");
        assert!(detail.contains("no longer lists"), "{detail}");
        let (judged, detail) = verdict(
            &lingering,
            Some(&lingering.clone()),
            &kernel(Some(true), Some(5_000)),
            CgroupPresence::Present,
        );
        assert_eq!(judged, "kept", "{detail}");
        assert!(detail.starts_with("active/exited"), "{detail}");
        // Nothing running needs evidence. A named cgroup that did not read, and a main
        // pid systemd still names, both keep the unit protected.
        let mut unreadable = exited();
        unreadable.control_group = SCOPE.to_owned();
        let (judged, detail) = verdict(
            &unreadable,
            Some(&unreadable.clone()),
            &kernel(None, None),
            CgroupPresence::Present,
        );
        assert_eq!(judged, "lost", "{detail}");
        assert!(detail.contains("cannot be read"), "{detail}");
        let mut main_pid = exited();
        main_pid.main_pid = 4_242;
        let (judged, detail) = verdict(
            &main_pid,
            Some(&main_pid.clone()),
            &kernel(None, None),
            CgroupPresence::NoPath,
        );
        assert_eq!(judged, "lost", "{detail}");
        assert!(detail.contains("names no cgroup"), "{detail}");
        // The rows beside exited keep their protection exactly: activating with no
        // processes yet, and running with no cgroup recorded, are both lost.
        let mut starting = unit("activating");
        starting.control_group = String::new();
        starting.populated = None;
        starting.processes = None;
        let (judged, detail) = verdict(
            &starting,
            Some(&starting.clone()),
            &kernel(None, None),
            CgroupPresence::NoPath,
        );
        assert_eq!(judged, "lost", "{detail}");
        assert!(detail.contains("names no cgroup"), "{detail}");
        let mut running = unit("active");
        running.control_group = String::new();
        running.populated = None;
        running.processes = None;
        let (judged, detail) = verdict(
            &running,
            Some(&running.clone()),
            &kernel(None, None),
            CgroupPresence::NoPath,
        );
        assert_eq!(judged, "lost", "{detail}");
        assert!(detail.contains("names no cgroup"), "{detail}");
    }

    #[test]
    fn kept_requires_systemd_the_same_cgroup_and_accounting_both_times() {
        let before = unit("active");
        let populated = kernel(Some(true), Some(5_000));
        // Today's losses stay lost.
        let (judged, detail) = verdict(&before, None, &populated, CgroupPresence::Present);
        assert_eq!(judged, "lost", "{detail}");
        assert!(detail.contains("no longer lists"), "{detail}");
        let (judged, detail) = verdict(
            &before,
            Some(&unit("inactive")),
            &populated,
            CgroupPresence::Present,
        );
        assert_eq!(judged, "lost", "{detail}");
        assert!(detail.contains("inactive/dead"), "{detail}");
        let mut moved = unit("active");
        moved.control_group = "/user.slice/app.slice/other.scope".to_owned();
        let (judged, detail) = verdict(&before, Some(&moved), &populated, CgroupPresence::Present);
        assert_eq!(judged, "lost", "{detail}");
        assert!(detail.contains("now names cgroup"), "{detail}");
        // Accounting that did not read at save time cannot be compared, whether or not
        // one reads now; the meter the check protects was never shown to survive.
        let mut unaccounted = unit("active");
        unaccounted.cpu_usage_usec = None;
        for cpu_now in [Some(5_000), None] {
            let (judged, detail) = verdict(
                &unaccounted,
                Some(&unit("active")),
                &kernel(Some(true), cpu_now),
                CgroupPresence::Present,
            );
            assert_eq!(judged, "lost", "{detail}");
            assert!(
                detail.contains("did not read when the record was taken"),
                "{detail}"
            );
        }
        let (judged, detail) = verdict(
            &before,
            Some(&unit("active")),
            &kernel(Some(true), None),
            CgroupPresence::Present,
        );
        assert_eq!(judged, "lost", "{detail}");
        assert!(detail.contains("can no longer be read"), "{detail}");
        let (judged, detail) = verdict(
            &before,
            Some(&unit("active")),
            &kernel(Some(true), Some(999)),
            CgroupPresence::Present,
        );
        assert_eq!(judged, "lost", "{detail}");
        assert!(detail.contains("went back from 1000 to 999"), "{detail}");
        // The kept control prints two real counts, an unchanged count included.
        for cpu_now in [1_000, 5_000] {
            let (judged, detail) = verdict(
                &before,
                Some(&unit("active")),
                &kernel(Some(true), Some(cpu_now)),
                CgroupPresence::Present,
            );
            assert_eq!(judged, "kept", "{detail}");
            assert_eq!(
                detail,
                format!("active/running, cgroup populated, cpu usage 1000 -> {cpu_now} usec")
            );
        }
    }

    #[test]
    fn presence_paths_and_populated_are_exact() {
        let scratch = scratch_dir("presence");
        let root = &scratch.0;
        assert_eq!(cgroup_presence(root, SCOPE), CgroupPresence::Gone);
        assert_eq!(cgroup_presence(root, ""), CgroupPresence::NoPath);
        assert_eq!(cgroup_presence(root, "/../x"), CgroupPresence::NoPath);
        let directory = root.join(&SCOPE[1..]);
        fs::create_dir_all(directory.parent().unwrap()).unwrap();
        fs::write(&directory, "not a directory").unwrap();
        assert_eq!(cgroup_presence(root, SCOPE), CgroupPresence::Unreadable);
        fs::remove_file(&directory).unwrap();
        fs::create_dir(&directory).unwrap();
        assert_eq!(cgroup_presence(root, SCOPE), CgroupPresence::Present);
        // A path systemd could not write reads no cgroup; an escape it could, does.
        for invalid in [
            "",
            "/",
            "/../x",
            "/a/../../b",
            "/a//b",
            "/a/./b",
            "/a/",
            "a/b",
            "/a\0b",
        ] {
            assert_eq!(cgroup_dir(root, invalid), None, "{invalid:?}");
        }
        assert!(control_group_is_valid(""));
        assert!(!control_group_is_valid("/"));
        let escaped = r"/user.slice/app-test\x2d1.scope";
        assert_eq!(
            cgroup_dir(root, escaped),
            Some(root.join(r"user.slice/app-test\x2d1.scope"))
        );
        assert_eq!(parse_populated("populated 0\nfrozen 0\n"), Some(false));
        assert_eq!(parse_populated("populated 1\nfrozen 0\n"), Some(true));
        for malformed in [
            "populated 2\n",
            "populated banana\n",
            "populated 1 extra\n",
            "frozen 0\n",
            "",
        ] {
            assert_eq!(parse_populated(malformed), None, "{malformed:?}");
        }
    }

    #[test]
    fn check_loses_unreadable_evidence_and_ends_a_gone_scope() {
        let scratch = scratch_dir("check");
        let root = scratch.0.join("cgroup");
        let directory = write_cgroup(&root);
        let saved = vec![unit("active")];
        // The kept control first, whole.
        let report = check(&FakeHost(vec![fields("active")]), &root, &saved).unwrap();
        assert_eq!(report.exit_code, 0, "{}", report.text);
        assert_eq!(report.document["units"][0]["verdict"], "kept");
        // The directory remains, `cgroup.events` is removed, systemd still says active:
        // LOST with the reason in text and JSON, never ended.
        fs::remove_file(directory.join("cgroup.events")).unwrap();
        let report = check(&FakeHost(vec![fields("active")]), &root, &saved).unwrap();
        assert_eq!(report.exit_code, 1, "{}", report.text);
        assert_eq!(report.document["units"][0]["verdict"], "lost");
        assert_eq!(report.document["lost"], 1);
        let reason = "its cgroup is still there, but cgroup.events cannot be read";
        assert!(report.text.contains(reason), "{}", report.text);
        assert_eq!(report.document["units"][0]["detail"], reason);
        // A FIFO where `cgroup.events` belongs is lost without hanging, and a FIFO
        // `cpu.stat` behind a populated cgroup is accounting that can no longer be read.
        make_fifo(&directory.join("cgroup.events"));
        let started = std::time::Instant::now();
        let report = check(&FakeHost(vec![fields("active")]), &root, &saved).unwrap();
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "{:?}",
            started.elapsed()
        );
        assert_eq!(report.exit_code, 1, "{}", report.text);
        assert!(report.text.contains(reason), "{}", report.text);
        fs::remove_file(directory.join("cgroup.events")).unwrap();
        fs::write(directory.join("cgroup.events"), "populated 1\n").unwrap();
        fs::remove_file(directory.join("cpu.stat")).unwrap();
        make_fifo(&directory.join("cpu.stat"));
        let started = std::time::Instant::now();
        let report = check(&FakeHost(vec![fields("active")]), &root, &saved).unwrap();
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "{:?}",
            started.elapsed()
        );
        assert_eq!(report.exit_code, 1, "{}", report.text);
        assert!(
            report.text.contains("its cpu.stat can no longer be read"),
            "{}",
            report.text
        );
        // The same scope with the directory removed: gone while systemd still lists it
        // active is lost, and gone with systemd listing nothing is finished work.
        fs::remove_dir_all(&directory).unwrap();
        let report = check(&FakeHost(vec![fields("active")]), &root, &saved).unwrap();
        assert_eq!(report.exit_code, 1, "{}", report.text);
        assert!(
            report.text.contains("its recorded cgroup is gone"),
            "{}",
            report.text
        );
        let report = check(&FakeHost(Vec::new()), &root, &saved).unwrap();
        assert_eq!(report.exit_code, 0, "{}", report.text);
        assert_eq!(report.document["units"][0]["verdict"], "ended");
    }

    #[test]
    fn a_record_is_one_bounded_regular_file() {
        let scratch = scratch_dir("record");
        let saved = vec![unit("active")];
        let path = scratch.0.join("before.json");
        save(&path, &record(&saved, 1.0)).unwrap();
        // A record `save` wrote reads back equal, through a symlink too.
        assert_eq!(load(&path).unwrap(), saved);
        let linked = scratch.0.join("linked.json");
        symlink(&path, &linked).unwrap();
        assert_eq!(load(&linked).unwrap(), saved);
        // A FIFO is refused by name without blocking, and so is a directory.
        let fifo = scratch.0.join("fifo.json");
        make_fifo(&fifo);
        let started = std::time::Instant::now();
        let error = load(&fifo).unwrap_err();
        assert!(started.elapsed() < Duration::from_secs(5), "{error}");
        assert!(error.contains(&fifo.display().to_string()), "{error}");
        assert!(error.contains("not a regular file"), "{error}");
        let error = load(&scratch.0).unwrap_err();
        assert!(error.contains("not a regular file"), "{error}");
        // One byte over the cap, sparse, is refused by name before it is read.
        let huge = scratch.0.join("huge.json");
        fs::File::create(&huge)
            .unwrap()
            .set_len(MAX_RECORD_BYTES + 1)
            .unwrap();
        let error = load(&huge).unwrap_err();
        assert!(error.contains(&huge.display().to_string()), "{error}");
        assert!(
            error.contains(&format!("{} bytes", MAX_RECORD_BYTES + 1)),
            "{error}"
        );
        assert!(
            error.contains(&format!("{MAX_RECORD_BYTES}-byte")),
            "{error}"
        );
    }

    #[test]
    fn a_record_field_of_the_wrong_type_is_refused_by_name() {
        let scratch = scratch_dir("typed");
        let saved = vec![unit("active")];
        let write = |label: &str, document: &Value| {
            let path = scratch.0.join(format!("{label}.json"));
            fs::write(&path, serde_json::to_vec(document).unwrap()).unwrap();
            path
        };
        let cases: Vec<(&str, Value, &str)> = vec![
            ("populated", json!("yes"), "run.scope: populated"),
            ("processes", json!(-1), "run.scope: processes"),
            ("cpu_usage_usec", json!(-1), "run.scope: cpu_usage_usec"),
            ("cpu_usage_usec", json!(1.5), "run.scope: cpu_usage_usec"),
            ("memory_current", json!("x"), "run.scope: memory_current"),
            (
                "main_pid",
                json!(4_294_967_297_u64),
                "run.scope: main_pid 4294967297",
            ),
            ("main_pid", json!(-1), "run.scope: main_pid"),
            ("control_group", json!("/../x"), "run.scope: control_group"),
            ("control_group", json!("a/b"), "run.scope: control_group"),
            (
                "active_state",
                json!(3),
                "run.scope: a saved unit has no active_state",
            ),
            ("unit", json!(""), "empty unit name"),
        ];
        for (index, (field, value, named)) in cases.into_iter().enumerate() {
            let mut document = record(&saved, 1.0);
            document["units"][0][field] = value;
            let error = load(&write(&format!("case-{index}"), &document)).unwrap_err();
            assert!(error.contains(named), "{field}: {error}");
        }
        // A duplicated unit is not counted twice.
        let mut document = record(&saved, 1.0);
        let row = document["units"][0].clone();
        document["units"].as_array_mut().unwrap().push(row);
        let error = load(&write("duplicate", &document)).unwrap_err();
        assert!(error.contains("run.scope is recorded twice"), "{error}");
        // Null and missing accounting, and unknown fields, still load: the verdict judges
        // a live unit with no recorded accounting, and a newer record is not refused.
        for label in ["null", "missing"] {
            let mut document = record(&saved, 1.0);
            document["future"] = json!(true);
            document["units"][0]["future"] = json!("later");
            for field in ["populated", "processes", "cpu_usage_usec", "memory_current"] {
                if label == "null" {
                    document["units"][0][field] = Value::Null;
                } else {
                    document["units"][0].as_object_mut().unwrap().remove(field);
                }
            }
            let loaded = load(&write(label, &document)).unwrap();
            assert_eq!(loaded[0].main_pid, 0, "{label}");
            assert_eq!(loaded[0].populated, None, "{label}");
            assert_eq!(loaded[0].processes, None, "{label}");
            assert_eq!(loaded[0].cpu_usage_usec, None, "{label}");
            assert_eq!(loaded[0].memory_current, None, "{label}");
        }
        // `main_pid` does not load that way: an exited unit counts as finished partly
        // because it is 0, so a missing or null one is not evidence and not a record
        // the tool wrote.
        for label in ["null-pid", "missing-pid"] {
            let mut document = record(&saved, 1.0);
            if label == "null-pid" {
                document["units"][0]["main_pid"] = Value::Null;
            } else {
                document["units"][0]
                    .as_object_mut()
                    .unwrap()
                    .remove("main_pid");
            }
            let error = load(&write(label, &document)).unwrap_err();
            assert!(error.contains("no main_pid"), "{label}: {error}");
        }
    }

    #[test]
    fn collect_reads_no_cgroup_a_path_cannot_name() {
        let scratch = scratch_dir("collect");
        let root = scratch.0.join("cgroup");
        // What an escaping path would have read, outside the root.
        let outside = scratch.0.join("secret");
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("cgroup.events"), "populated 1\n").unwrap();
        fs::write(outside.join("cpu.stat"), "usage_usec 5000\n").unwrap();
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("cgroup.events"), "populated 1\n").unwrap();
        fs::write(root.join("cpu.stat"), "usage_usec 5000\n").unwrap();
        for control_group in ["/../secret", "/", "", "secret"] {
            let mut shown = fields("active");
            shown.insert("ControlGroup".to_owned(), control_group.to_owned());
            let collected = collect(&FakeHost(vec![shown]), &root).unwrap();
            assert_eq!(collected[0].populated, None, "{control_group:?}");
            assert_eq!(collected[0].cpu_usage_usec, None, "{control_group:?}");
        }
    }

    #[test]
    fn collect_needs_the_systemd_fields_the_verdict_trusts() {
        let scratch = scratch_dir("fields");
        let root = scratch.0.join("cgroup");
        // Finished remain-after-exit work through the whole check, as the reload window
        // recorded it: the record and the current view both come from `collect`, and
        // the unit ends rather than failing the window.
        let service = || {
            let mut shown = fields("active");
            shown.insert("Id".to_owned(), "done.service".to_owned());
            shown.insert("SubState".to_owned(), "exited".to_owned());
            shown.insert("ControlGroup".to_owned(), String::new());
            shown
        };
        let saved = collect(&FakeHost(vec![service()]), &root).unwrap();
        let report = check(&FakeHost(vec![service()]), &root, &saved).unwrap();
        assert_eq!(report.exit_code, 0, "{}", report.text);
        assert_eq!(report.document["units"][0]["verdict"], "ended");
        // A scope has no main process for systemd to name, so it alone may lack one.
        let mut scope = fields("active");
        scope.remove("MainPID");
        let collected = collect(&FakeHost(vec![scope]), &root).unwrap();
        assert_eq!(collected[0].main_pid, 0);
        // Anything else missing is not the cleared cgroup or the absent main process
        // an exited unit needs, so the command says so instead of ending the unit.
        for name in ["Id", "ActiveState", "SubState", "ControlGroup", "MainPID"] {
            let mut shown = service();
            shown.remove(name);
            let error = collect(&FakeHost(vec![shown]), &root).unwrap_err();
            assert!(error.contains(name), "{name}: {error}");
        }
        let mut shown = service();
        shown.insert("MainPID".to_owned(), "4242x".to_owned());
        let error = collect(&FakeHost(vec![shown]), &root).unwrap_err();
        assert!(error.contains("not a process id"), "{error}");
    }
}
