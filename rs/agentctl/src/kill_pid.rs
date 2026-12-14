//! Guarded single-PID signalling (#1420 guarded-kill-pid).
//!
//! The 2026-11-11 outage began when an agent sent SIGTERM to a PID it took for a
//! stale script's parent; the PID was the host's `systemd --user` manager and
//! every user unit stopped. This module makes the safe kill mechanical: a PID may
//! be signalled only when its command line and start time still match what the
//! operator recorded (so a reused PID is refused), and never when it is a thread,
//! the user manager (the `user@UID.service` main process, proved by its exact
//! program and first argument or by its `init.scope` cgroup, because a
//! `systemctl --user` query never lists that system unit), the Herdr server, the
//! main PID of a systemd unit the caller's team does not own, or a process the
//! caller's team cannot prove it owns. Ownership is an allowlist: the process's
//! working directory must sit under the caller's team root (the directory holding
//! the registry, which covers its own slots), or it must be the main PID of a unit
//! the team's own registry configuration names. Everything else is refused.
//!
//! State that cannot be proved refuses too (#3051 kill-pid-state-failures): the
//! registry, the host PID namespace, the relevant configuration, one coherent
//! process snapshot, the whole unit list and the kill log are proved before any
//! signal, in that order, and the process is read again after the unit list.
//! The log is opened, proved and locked before the signal. A unit role can still
//! change after the list is read: the pidfd proves the same process, not the same
//! role, so this guard is not atomic.
//!
//! All system access goes through the [`ProcView`], [`UnitView`] and [`Killer`]
//! traits, so tests replace `/proc` and `systemctl` with fixtures and never signal
//! a process they did not spawn. The real killer re-reads the full process identity
//! and signals through a pidfd pinned before the recheck where the kernel has them; a numeric
//! signal remains only where pidfds do not exist at all. The refusal reason strings
//! are the same in both editions, so they refuse identically.

use std::collections::{BTreeSet, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use fs2::FileExt as FlockExt;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

/// Signal names `kill-pid` accepts; anything else is a usage error.
pub const SIGNALS: [(&str, i32); 8] = [
    ("TERM", libc::SIGTERM),
    ("KILL", libc::SIGKILL),
    ("INT", libc::SIGINT),
    ("HUP", libc::SIGHUP),
    ("QUIT", libc::SIGQUIT),
    ("USR1", libc::SIGUSR1),
    ("USR2", libc::SIGUSR2),
    ("CONT", libc::SIGCONT),
];

/// Above the kernel's argument limit, so a long prompt in argv is read whole.
const MAX_CMDLINE_BYTES: usize = 8 << 20;
const MAX_STAT_BYTES: usize = 8192;
const MAX_STATUS_BYTES: usize = 64 << 10;
const MAX_CGROUP_BYTES: usize = 64 << 10;
const MAX_CONFIG_BYTES: u64 = 1 << 20;
/// Generous for a large host; past it the list refuses, never empties.
const MAX_UNITS: usize = 65_536;
/// The stdout and stderr caps `client::bounded_output` enforces on the query.
const MAX_UNIT_STDOUT_BYTES: usize = 8 * 1024 * 1024;
const MAX_UNIT_STDERR_BYTES: usize = 64 * 1024;
const UNIT_QUERY_TIMEOUT: Duration = Duration::from_secs(30);
const LOG_NAME: &str = "kill-pid.jsonl";

/// One process as the guard needs to see it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProcessInfo {
    /// Process identifier.
    pub pid: u64,
    /// Thread-group leader; a target whose leader is another PID is a thread.
    pub tgid: u64,
    /// One-letter kernel state. It moves between running and sleeping, so the
    /// identity recheck leaves it out; a dead state refuses by name.
    pub state: char,
    /// Lossy argument vector, empty arguments dropped as they always were:
    /// this is the documented expectation and the v2 log digest, unchanged.
    pub argv: Vec<String>,
    /// SHA-256 of the raw command-line bytes, for the in-process recheck only.
    /// It keeps argument boundaries, empty arguments and non-UTF-8 bytes apart
    /// where the lossy argv does not, and it is never logged or printed.
    pub raw_cmdline_sha256: String,
    /// Start time in clock ticks (field 22 of `/proc/PID/stat`).
    pub starttime: u64,
    /// Working directory, lossily, when the kernel names one.
    pub cwd: Option<String>,
    /// Its exact bytes: ownership is judged on these, because two
    /// non-UTF-8 siblings can share one lossy spelling.
    pub cwd_bytes: Option<Vec<u8>>,
    /// The working directory could not be read, which is not its absence.
    pub cwd_unreadable: bool,
    /// Contents of `/proc/PID/cgroup`, lossily decoded.
    pub cgroup: String,
    /// SHA-256 of the raw cgroup bytes, for the recheck only.
    pub cgroup_sha256: String,
    /// The cgroup bytes were not UTF-8, so `cgroup` is only a lossy view.
    pub cgroup_lossy: bool,
    /// Kernel command name, lossily.
    pub comm: String,
    /// SHA-256 of its raw bytes, for the recheck only.
    pub comm_sha256: String,
    /// Executable the kernel names, lossily, when it names one.
    pub executable: Option<String>,
    /// SHA-256 of its exact bytes, empty when absent, for the recheck only.
    pub executable_sha256: String,
    /// The executable could not be read, which is not its absence.
    pub executable_unreadable: bool,
}

impl ProcessInfo {
    /// The argument vector joined the way an operator would record it.
    #[must_use]
    pub fn cmdline(&self) -> String {
        self.argv.join(" ")
    }
}

/// Full lowercase hex SHA-256 of the UTF-8 bytes of `argv` joined by
/// one NUL, with no trailing NUL (#2290), identical in both editions.
/// The NUL keeps `["a b", "c"]` apart from `["a", "b c"]`, which a
/// space-joined digest would collide. This digests the already-lossy
/// decoded argv [`ProcessInfo`] holds, not the raw `/proc` bytes, and
/// it proves no identity: matching and the pidfd recheck do that.
fn cmdline_sha256(argv: &[String]) -> String {
    format!("{:x}", Sha256::digest(argv.join("\0").as_bytes()))
}

fn bytes_sha256(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

/// One systemd user unit and its main PID (0 when it has none).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnitInfo {
    /// Unit name, for example `chat-bridge.service`.
    pub name: String,
    /// Main process identifier, or 0.
    pub main_pid: u64,
}

/// The registry facts this guard uses, and no others.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RegistryConfig {
    /// `early_units` and `units` from `restore.json`.
    pub owned_units: BTreeSet<String>,
    /// The configured Herdr unit, from `restore.json` or `watch.json`.
    pub herdr_unit: Option<String>,
}

/// What the caller's team owns: its root directory and its unit names.
#[derive(Clone, Debug)]
pub struct OwnedContext {
    /// Directory holding the registry; the team's slots live under it too.
    pub team_root: PathBuf,
    /// Unit names the team's registry configuration declares as its own.
    pub owned_units: BTreeSet<String>,
    /// The configured Herdr unit, whose main process always refuses.
    pub herdr_unit: Option<String>,
    /// This process's own PID, never a target.
    pub self_pid: u64,
}

/// A kill that was performed and logged.
#[derive(Clone, Debug)]
pub struct KillReport {
    /// Signalled process.
    pub pid: u64,
    /// Signal name that was sent.
    pub signal_name: String,
    /// Kernel command name of the signalled process (#2290).
    pub comm: String,
    /// SHA-256 of the verified argv (#2290): enough to tell two runs
    /// apart, never the command line itself.
    pub cmdline_sha256: String,
    /// Start time that was verified.
    pub starttime: u64,
    /// Working directory that was verified.
    pub cwd: Option<String>,
    /// The team's kill log the record was appended to.
    pub log_path: PathBuf,
}

/// The guard refused to signal the PID; `reason` says why, mechanically.
#[derive(Clone, Debug)]
pub struct KillRefused {
    /// Stable refusal reason, the same in both editions.
    pub reason: &'static str,
    /// Human detail naming the process and why it was refused, never
    /// its command line (#2290).
    pub detail: String,
}

impl std::fmt::Display for KillRefused {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}: {}", self.reason, self.detail)
    }
}

impl std::error::Error for KillRefused {}

fn refused(reason: &'static str, detail: String) -> KillRefused {
    KillRefused { reason, detail }
}

/// A plain canonical decimal: digits, and a leading zero only for zero itself.
fn plain_u64(text: &str) -> Option<u64> {
    if text.is_empty()
        || !text.bytes().all(|byte| byte.is_ascii_digit())
        || (text.len() > 1 && text.starts_with('0'))
    {
        return None;
    }
    text.parse().ok()
}

/// A PID the kernel can name: positive, inside the `pid_t` range, checked
/// before any cast can wrap a large number onto a neighbour.
fn pid_in_range(pid: u64) -> bool {
    (1..=u64::try_from(i32::MAX).unwrap_or(u64::MAX)).contains(&pid)
}

fn thread_refused(pid: u64, tgid: u64) -> KillRefused {
    refused(
        "not-a-process",
        format!(
            "pid {pid} is a thread of pid {tgid}, not a process; a signal to it \
             reaches the whole process"
        ),
    )
}

fn dead_refused(pid: u64, state: char) -> KillRefused {
    refused(
        "dead-process",
        format!("pid {pid} is dead (state {state}); there is nothing to signal"),
    )
}

/// Read access to one process's identity, replaced by test doubles.
pub trait ProcView {
    /// Prove this process runs in the host PID namespace, where the user
    /// manager's main PIDs name local processes. Test doubles run there.
    ///
    /// # Errors
    /// Returns [`KillRefused`] with reason `pid-namespace` in a descendant
    /// namespace, or when the namespace cannot be proved.
    fn host_pid_namespace(&self) -> Result<(), KillRefused> {
        Ok(())
    }
    /// One coherent snapshot, or `None` when no such process is there.
    ///
    /// # Errors
    /// Returns [`KillRefused`] when a present process cannot be proved:
    /// `cmdline-unproved` for its command line, `process-unproved` for the
    /// rest. An unreadable fact is never an empty or absent one. The real
    /// view refuses a thread and a dead process by name before the command
    /// line; a test double may still hand either to [`evaluate`], which
    /// refuses them the same way.
    fn process(&self, pid: u64) -> Result<Option<ProcessInfo>, KillRefused>;
}

/// Read access to the user manager's units, replaced by test doubles.
pub trait UnitView {
    /// Every user service with its main PID.
    ///
    /// # Errors
    /// Returns [`KillRefused`] with reason `units-unproved` when the query
    /// cannot run, times out, exits nonzero, prints past a cap or prints a
    /// malformed list. A failed query is never an empty list.
    fn units(&self) -> Result<Vec<UnitInfo>, KillRefused>;
}

/// The one signal send, replaced by test doubles so no real process is signalled.
pub trait Killer {
    /// Signal `pid`, re-verifying it still is `expected` first.
    ///
    /// # Errors
    /// Returns [`KillRefused`] with reason `changed-before-signal` when the
    /// process changed between the check and the signal, and `signal-failed`
    /// when the pinned signal itself fails.
    fn send(
        &self,
        pid: u64,
        signum: i32,
        view: &dyn ProcView,
        expected: &ProcessInfo,
    ) -> Result<(), KillRefused>;
}

/// The real view, read from a procfs root (`/proc` unless a fixture root is given).
pub struct RealProcView {
    root: PathBuf,
}

impl RealProcView {
    /// Read processes from `root`.
    #[must_use]
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }
}

impl Default for RealProcView {
    fn default() -> Self {
        Self::new(PathBuf::from("/proc"))
    }
}

/// One bounded regular file, read through a nonblocking descriptor so a pipe
/// where a fact belongs refuses by its type instead of hanging the guard.
/// The cap is judged on the bytes read, because procfs reports no length.
fn read_bounded(path: &Path, cap: usize) -> io::Result<Vec<u8>> {
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "not a regular file",
        ));
    }
    let mut bytes = Vec::new();
    Read::by_ref(&mut file)
        .take(u64::try_from(cap).unwrap_or(u64::MAX) + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > cap {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("more than {cap} bytes"),
        ));
    }
    Ok(bytes)
}

/// Every `Key:` line of a status file, as its whitespace tokens. The name a
/// status file starts with is opaque bytes, so lines are judged as bytes and
/// only the ASCII facts this guard reads are decoded.
fn status_values(raw: &[u8], key: &str) -> Vec<Vec<String>> {
    let prefix = format!("{key}:");
    raw.split(|byte| *byte == b'\n')
        .filter_map(|line| line.strip_prefix(prefix.as_bytes()))
        .map(|rest| {
            rest.split(|byte| byte.is_ascii_whitespace())
                .filter(|token| !token.is_empty())
                .map(|token| String::from_utf8_lossy(token).into_owned())
                .collect()
        })
        .collect()
}

/// One status field that must appear once, with one plain PID in range.
fn status_pid(raw: &[u8], key: &str) -> Option<u64> {
    let values = status_values(raw, key);
    let [tokens] = values.as_slice() else {
        return None;
    };
    let [token] = tokens.as_slice() else {
        return None;
    };
    plain_u64(token).filter(|pid| pid_in_range(*pid))
}

fn namespace_refused(cause: &str) -> KillRefused {
    refused(
        "pid-namespace",
        format!(
            "{cause}; the user manager's main PIDs name host processes, so run \
             kill-pid on the host or queue the team driver's kill-pid action \
             with team act"
        ),
    )
}

impl ProcView for RealProcView {
    fn host_pid_namespace(&self) -> Result<(), KillRefused> {
        if !cfg!(target_os = "linux") {
            return Ok(());
        }
        // `NSpid` lists this process at every namespace level, as the team
        // driver already reads it: one entry is the host, more is a descendant.
        let raw = read_bounded(&self.root.join("self/status"), MAX_STATUS_BYTES)
            .map_err(|_| namespace_refused("this process's PID namespace cannot be read"))?;
        let values = status_values(&raw, "NSpid");
        let [tokens] = values.as_slice() else {
            return Err(namespace_refused(
                "this process's PID namespace cannot be proved",
            ));
        };
        if tokens.is_empty()
            || tokens
                .iter()
                .any(|token| plain_u64(token).is_none_or(|pid| !pid_in_range(pid)))
        {
            return Err(namespace_refused(
                "this process's PID namespace cannot be proved",
            ));
        }
        if tokens.len() == 1 {
            Ok(())
        } else {
            Err(namespace_refused(
                "kill-pid runs in a descendant PID namespace",
            ))
        }
    }

    fn process(&self, pid: u64) -> Result<Option<ProcessInfo>, KillRefused> {
        let base = self.root.join(pid.to_string());
        let unproved = |fact: &str, error: &io::Error| {
            refused(
                "process-unproved",
                format!("pid {pid} {fact} cannot be proved: {error}"),
            )
        };
        let stat_raw = match read_bounded(&base.join("stat"), MAX_STAT_BYTES) {
            Ok(raw) => raw,
            Err(error)
                if error.kind() == io::ErrorKind::NotFound
                    || error.raw_os_error() == Some(libc::ESRCH) =>
            {
                return Ok(None);
            }
            Err(error) => return Err(unproved("stat", &error)),
        };
        let parsed = agent_queue::identity::parse_process_stat(&stat_raw, pid).map_err(|_| {
            refused(
                "process-unproved",
                format!("pid {pid} stat cannot be proved: not its stat record"),
            )
        })?;
        // A thread and a dead process refuse by name here, before the
        // command line and every fact after it, so an unreadable or
        // past-cap command line or a damaged cgroup can never rename
        // them. Stat alone proves a dead process, so damaged status
        // does not rename one either; a dead thread is still a thread,
        // as evaluate has it, when its status proves the leader.
        let state = char::from(parsed.state);
        let dead = matches!(state, 'Z' | 'X' | 'x');
        let status_unproved = |refusal: KillRefused| {
            if dead {
                dead_refused(pid, state)
            } else {
                refusal
            }
        };
        let status = read_bounded(&base.join("status"), MAX_STATUS_BYTES)
            .map_err(|error| status_unproved(unproved("status", &error)))?;
        // A thread has its leader's command line and directory, and the unit
        // list names only the leader, so the leader is part of the snapshot.
        let (Some(named), Some(tgid)) = (status_pid(&status, "Pid"), status_pid(&status, "Tgid"))
        else {
            return Err(status_unproved(refused(
                "process-unproved",
                format!("pid {pid} status cannot be proved: no plain Pid and Tgid"),
            )));
        };
        if named != pid {
            return Err(status_unproved(refused(
                "process-unproved",
                format!("pid {pid} status cannot be proved: it names another pid"),
            )));
        }
        if tgid != pid {
            return Err(thread_refused(pid, tgid));
        }
        if dead {
            return Err(dead_refused(pid, state));
        }
        let raw_cmdline =
            read_bounded(&base.join("cmdline"), MAX_CMDLINE_BYTES).map_err(|error| {
                refused(
                    "cmdline-unproved",
                    format!("pid {pid} command line cannot be proved: {error}"),
                )
            })?;
        let argv: Vec<String> = raw_cmdline
            .split(|byte| *byte == 0)
            .filter(|item| !item.is_empty())
            .map(|item| String::from_utf8_lossy(item).into_owned())
            .collect();
        let link = |name: &str| match fs::read_link(base.join(name)) {
            Ok(path) => (
                Some(path.to_string_lossy().into_owned()),
                Some(path.as_os_str().as_bytes().to_vec()),
                false,
            ),
            Err(error) if error.kind() == io::ErrorKind::NotFound => (None, None, false),
            Err(_) => (None, None, true),
        };
        let (cwd, cwd_bytes, cwd_unreadable) = link("cwd");
        let cgroup_raw = read_bounded(&base.join("cgroup"), MAX_CGROUP_BYTES)
            .map_err(|error| unproved("cgroup", &error))?;
        let (executable, executable_bytes, executable_unreadable) = link("exe");
        // Exec keeps start ticks, so the facts above can still join two
        // programs in one read; the second stat at least proves no reuse
        // crossed it, and the pinned recheck compares every fact again.
        let again = read_bounded(&base.join("stat"), MAX_STAT_BYTES)
            .ok()
            .and_then(|raw| agent_queue::identity::parse_process_stat(&raw, pid).ok());
        if again.is_none_or(|now| now.starttime_ticks != parsed.starttime_ticks) {
            return Err(refused(
                "process-unproved",
                format!("pid {pid} changed while it was read"),
            ));
        }
        Ok(Some(ProcessInfo {
            pid,
            tgid,
            state,
            argv,
            raw_cmdline_sha256: bytes_sha256(&raw_cmdline),
            starttime: parsed.starttime_ticks,
            cwd,
            cwd_bytes,
            cwd_unreadable,
            cgroup: String::from_utf8_lossy(&cgroup_raw).into_owned(),
            cgroup_sha256: bytes_sha256(&cgroup_raw),
            cgroup_lossy: std::str::from_utf8(&cgroup_raw).is_err(),
            comm: String::from_utf8_lossy(comm_of(&stat_raw)).into_owned(),
            comm_sha256: bytes_sha256(comm_of(&stat_raw)),
            executable,
            executable_sha256: executable_bytes
                .as_deref()
                .map_or_else(String::new, bytes_sha256),
            executable_unreadable,
        }))
    }
}

fn comm_of(stat_raw: &[u8]) -> &[u8] {
    let opening = stat_raw.windows(2).position(|window| window == b" (");
    let closing = stat_raw.iter().rposition(|byte| *byte == b')');
    match (opening, closing) {
        (Some(open), Some(close)) if close > open + 1 => &stat_raw[open + 2..close],
        _ => b"",
    }
}

fn units_unproved(cause: impl std::fmt::Display) -> KillRefused {
    // The cause, never the raw output: a unit list names other teams' units.
    refused(
        "units-unproved",
        format!("the user manager's unit list cannot be proved: {cause}; not signalling"),
    )
}

/// One `systemctl --user show` list, strictly (#3051). Each block carries
/// one `Id` and one `MainPID`, a plain service name and a PID that is 0 or
/// in range, with no duplicate key, unit or main process and no garbage
/// line. A well formed extra `Key=value` is ignored for a future
/// `systemctl`. Nothing is salvaged from a list that does not parse whole:
/// a lost block is exactly a foreign main process read as owned.
fn parse_units(raw: &[u8]) -> Result<Vec<UnitInfo>, KillRefused> {
    let text = std::str::from_utf8(raw)
        .map_err(|_| units_unproved("systemctl printed output that is not UTF-8"))?;
    if text.is_empty() {
        return Ok(Vec::new());
    }
    // No output is a proved empty list; a blank one is not a list. One
    // trailing blank line stands, a leading or repeated one does not.
    if !text.ends_with('\n')
        || text.starts_with('\n')
        || text.contains("\n\n\n")
        || text
            .chars()
            .any(|glyph| glyph.is_control() && !matches!(glyph, '\n' | '\t'))
    {
        return Err(units_unproved("systemctl printed a malformed list"));
    }
    let text = text.strip_suffix("\n\n").map_or(text, |rest| {
        // Keep the final block's own newline.
        &text[..rest.len() + 1]
    });
    // The proved final newline, folded above to one, is no line of its
    // own. Only a newline ends a line below, in both editions: lines()
    // would also strip a carriage return, and Python's splitlines a
    // Unicode separator.
    let text = &text[..text.len() - 1];
    let malformed = || units_unproved("systemctl printed a malformed list");
    let mut units = Vec::new();
    let mut names = HashSet::new();
    let mut mains = HashSet::new();
    for block in text.split("\n\n") {
        if block.is_empty() {
            return Err(malformed());
        }
        let mut keys = HashSet::new();
        let mut name = None;
        let mut main_pid = None;
        for line in block.split('\n') {
            let Some((key, value)) = line.split_once('=') else {
                return Err(malformed());
            };
            if key.is_empty()
                || !key.bytes().next().is_some_and(|b| b.is_ascii_alphabetic())
                || !key.bytes().all(|b| b.is_ascii_alphanumeric())
                || !keys.insert(key)
            {
                return Err(malformed());
            }
            match key {
                "Id" => name = Some(value),
                "MainPID" => {
                    main_pid = Some(
                        plain_u64(value)
                            .filter(|pid| *pid == 0 || pid_in_range(*pid))
                            .ok_or_else(malformed)?,
                    );
                }
                _ => {}
            }
        }
        let (Some(name), Some(main_pid)) = (name, main_pid) else {
            return Err(malformed());
        };
        if !crate::restore::unit_name(name)
            || !name.ends_with(".service")
            || name.len() <= ".service".len()
            || name.starts_with('.')
            || !names.insert(name.to_owned())
            || (main_pid != 0 && !mains.insert(main_pid))
        {
            return Err(malformed());
        }
        units.push(UnitInfo {
            name: name.to_owned(),
            main_pid,
        });
        if units.len() > MAX_UNITS {
            return Err(units_unproved(format!(
                "systemctl listed more than {MAX_UNITS} services"
            )));
        }
    }
    Ok(units)
}

/// The real view: `systemctl --user show` for every loaded service.
pub struct RealUnitView {
    systemctl: PathBuf,
    timeout: Duration,
}

impl RealUnitView {
    /// Query units through the `systemctl` executable at `systemctl`.
    #[must_use]
    pub fn new(systemctl: PathBuf) -> Self {
        Self::with_timeout(systemctl, UNIT_QUERY_TIMEOUT)
    }

    /// [`RealUnitView::new`] with the one deadline the whole query runs to,
    /// so a test never waits out the production timeout.
    #[must_use]
    pub fn with_timeout(systemctl: PathBuf, timeout: Duration) -> Self {
        Self { systemctl, timeout }
    }
}

impl Default for RealUnitView {
    fn default() -> Self {
        Self::new(PathBuf::from(crate::restore::systemctl_program()))
    }
}

impl UnitView for RealUnitView {
    fn units(&self) -> Result<Vec<UnitInfo>, KillRefused> {
        let mut command = Command::new(&self.systemctl);
        command
            .args([
                "--user",
                "show",
                "--all",
                "--property=Id,MainPID",
                "--type=service",
            ])
            .stdin(Stdio::null());
        // One deadline and both pipes drained in it, in the child's own
        // pinned process group: a hung manager, a descendant holding a
        // pipe and output past the caps above all refuse inside the bound,
        // where a plain capture hung for as long as they liked.
        let output = crate::client::bounded_output(command, self.timeout)
            .map_err(|error| units_unproved(format!("systemctl could not be run: {error}")))?;
        if !output.status.success() {
            return Err(units_unproved(format!(
                "systemctl exited with {}",
                output
                    .status
                    .code()
                    .map_or_else(|| "a signal".to_owned(), |code| code.to_string())
            )));
        }
        if output.stdout.len() > MAX_UNIT_STDOUT_BYTES
            || output.stderr.len() > MAX_UNIT_STDERR_BYTES
        {
            return Err(units_unproved("systemctl printed past its output cap"));
        }
        parse_units(&output.stdout)
    }
}

/// The same process, fact for fact, state aside: leader, start, raw and
/// lossy command line, directory, cgroup, `comm` and executable, with an
/// unreadable fact never equal to an absent one.
fn same_identity(left: &ProcessInfo, right: &ProcessInfo) -> bool {
    left.pid == right.pid
        && left.tgid == right.tgid
        && left.starttime == right.starttime
        && left.argv == right.argv
        && left.raw_cmdline_sha256 == right.raw_cmdline_sha256
        && left.cwd == right.cwd
        && left.cwd_bytes == right.cwd_bytes
        && left.cwd_unreadable == right.cwd_unreadable
        && left.cgroup == right.cgroup
        && left.cgroup_sha256 == right.cgroup_sha256
        && left.cgroup_lossy == right.cgroup_lossy
        && left.comm == right.comm
        && left.comm_sha256 == right.comm_sha256
        && left.executable == right.executable
        && left.executable_sha256 == right.executable_sha256
        && left.executable_unreadable == right.executable_unreadable
}

fn recheck(view: &dyn ProcView, pid: u64, expected: &ProcessInfo) -> Result<(), KillRefused> {
    match view.process(pid) {
        Ok(Some(now)) if same_identity(&now, expected) => Ok(()),
        _ => Err(refused(
            "changed-before-signal",
            format!(
                "pid {pid} changed, or could not be proved again, between the \
                 check and the signal; not signalling"
            ),
        )),
    }
}

fn signal_failed(pid: u64, cause: impl std::fmt::Display) -> KillRefused {
    refused(
        "signal-failed",
        format!("signal to pid {pid} failed: {cause}"),
    )
}

/// Signal through a pidfd pinned before the identity recheck.
pub struct RealKiller;

impl RealKiller {
    fn numeric(
        pid: u64,
        signum: i32,
        view: &dyn ProcView,
        expected: &ProcessInfo,
    ) -> Result<(), KillRefused> {
        // Only where pidfds do not exist at all. The number can still be
        // reused after the recheck, which is why Linux never takes this path
        // for a refused descriptor.
        recheck(view, pid, expected)?;
        let target = libc::pid_t::try_from(pid)
            .map_err(|_| signal_failed(pid, "the pid is outside the pid_t range"))?;
        // SAFETY: kill with a scalar pid in range and a signal; the identity
        // was just re-verified.
        if unsafe { libc::kill(target, signum) } != 0 {
            return Err(signal_failed(pid, io::Error::last_os_error()));
        }
        Ok(())
    }
}

impl Killer for RealKiller {
    fn send(
        &self,
        pid: u64,
        signum: i32,
        view: &dyn ProcView,
        expected: &ProcessInfo,
    ) -> Result<(), KillRefused> {
        if !pid_in_range(pid) {
            return Err(refused(
                "protected-pid",
                format!("pid {pid} is never a kill-pid target"),
            ));
        }
        #[cfg(target_os = "linux")]
        {
            use std::os::fd::{AsRawFd, FromRawFd};
            let target = libc::pid_t::try_from(pid)
                .map_err(|_| signal_failed(pid, "the pid is outside the pid_t range"))?;
            // SAFETY: pidfd_open takes scalar arguments and returns a fresh descriptor.
            let descriptor = unsafe { libc::syscall(libc::SYS_pidfd_open, target, 0_u32) };
            if descriptor < 0 {
                let error = io::Error::last_os_error();
                if error.raw_os_error() == Some(libc::ENOSYS) {
                    return Self::numeric(pid, signum, view, expected);
                }
                // A thread, a gone process, no descriptor room and a kernel
                // refusal all land here. None of them is a reason to signal
                // the bare number, which reaches a thread's whole process.
                return Err(signal_failed(pid, format!("pidfd_open refused: {error}")));
            }
            // SAFETY: the descriptor came from pidfd_open just above and is closed once.
            let file = unsafe {
                std::os::fd::OwnedFd::from_raw_fd(i32::try_from(descriptor).unwrap_or(-1))
            };
            recheck(view, pid, expected)?;
            // SAFETY: pidfd addresses the pinned process identity; null siginfo is the
            // documented way to send a plain signal.
            let rc = unsafe {
                libc::syscall(
                    libc::SYS_pidfd_send_signal,
                    file.as_raw_fd(),
                    signum,
                    std::ptr::null::<libc::siginfo_t>(),
                    0_u32,
                )
            };
            if rc != 0 {
                return Err(signal_failed(
                    pid,
                    format!("pidfd signal refused: {}", io::Error::last_os_error()),
                ));
            }
            Ok(())
        }
        #[cfg(not(target_os = "linux"))]
        {
            Self::numeric(pid, signum, view, expected)
        }
    }
}

fn config_unproved(path: &Path, cause: impl std::fmt::Display) -> KillRefused {
    refused(
        "config-unproved",
        format!(
            "the registry configuration {} cannot be proved: {cause}; not signalling",
            path.display()
        ),
    )
}

/// One configuration file: absence alone is empty. A present file is a
/// regular file under the cap, read whole through a nonblocking descriptor,
/// with duplicate keys refused at every depth and a length that changed
/// while it was read refused rather than returned in part.
fn read_config(path: &Path) -> Result<Option<Value>, KillRefused> {
    let mut file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            // A dangling link is present damage, not absence.
            return match fs::symlink_metadata(path) {
                Err(missing) if missing.kind() == io::ErrorKind::NotFound => Ok(None),
                Ok(_) => Err(config_unproved(path, "a link to a missing file")),
                Err(other) => Err(config_unproved(path, other)),
            };
        }
        Err(error) => return Err(config_unproved(path, error)),
    };
    let metadata = file
        .metadata()
        .map_err(|error| config_unproved(path, error))?;
    if !metadata.is_file() {
        return Err(config_unproved(path, "not a regular file"));
    }
    if metadata.len() > MAX_CONFIG_BYTES {
        return Err(config_unproved(
            path,
            format!("more than {MAX_CONFIG_BYTES} bytes"),
        ));
    }
    let mut bytes = Vec::new();
    Read::by_ref(&mut file)
        .take(MAX_CONFIG_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| config_unproved(path, error))?;
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) != metadata.len() {
        return Err(config_unproved(path, "it changed while it was read"));
    }
    let document: Value = chat_subscription_plugin::decode_strict_json(&bytes)
        .map_err(|error| config_unproved(path, error))?;
    if !document.is_object() {
        return Err(config_unproved(path, "not a JSON object"));
    }
    Ok(Some(document))
}

fn config_schema(document: &Value, path: &Path, schema: &str) -> Result<(), KillRefused> {
    if document.get("schema").and_then(Value::as_str) == Some(schema) {
        Ok(())
    } else {
        Err(config_unproved(path, format!("schema must be {schema}")))
    }
}

fn config_units(document: &Value, path: &Path, key: &str) -> Result<Vec<String>, KillRefused> {
    let Some(value) = document.get(key) else {
        return Ok(Vec::new());
    };
    let Some(items) = value.as_array() else {
        return Err(config_unproved(path, format!("{key} is not a list")));
    };
    let mut units = Vec::new();
    for item in items {
        let Some(name) = item.as_str().filter(|name| crate::restore::unit_name(name)) else {
            return Err(config_unproved(
                path,
                format!("{key} names a unit that is not a plain systemd unit name"),
            ));
        };
        units.push(name.to_owned());
    }
    Ok(units)
}

/// The `herdr_unit` key as written: absent, or present with a unit or null.
/// Presence is kept, because the watch loader refuses the key in both files
/// however it is set.
fn config_herdr_unit(document: &Value, path: &Path) -> Result<Option<Option<String>>, KillRefused> {
    let Some(value) = document.get("herdr_unit") else {
        return Ok(None);
    };
    if value.is_null() {
        return Ok(Some(None));
    }
    let Some(name) = value
        .as_str()
        .filter(|name| crate::restore::unit_name(name))
    else {
        return Err(config_unproved(
            path,
            "herdr_unit is not a plain systemd unit name",
        ));
    };
    Ok(Some(Some(name.to_owned())))
}

/// The registry facts this guard uses (#3051), proved or refused.
///
/// Only those facts: `restore.json` schema, `early_units`, `units` and
/// `herdr_unit`; `watch.json` schema and `herdr_unit`, with that key in both
/// files refused as the watch loader does. A typo elsewhere, a stray
/// `bridges` key, a unit list in `watch.json` and a future key neither grant
/// ownership nor block an emergency kill. Timers, scheduled services and
/// scopes stay foreign: widening ownership to them is a design choice.
///
/// # Errors
/// Returns [`KillRefused`] with reason `config-unproved`, naming the file,
/// when a present file or a relevant fact in it cannot be proved.
pub fn load_registry_config(registry: &Path) -> Result<RegistryConfig, KillRefused> {
    let restore_path = registry.join(crate::restore::CONFIG_FILE);
    let watch_path = registry.join(crate::restore::WATCH_CONFIG_FILE);
    let mut config = RegistryConfig::default();
    let mut restore_herdr = None;
    if let Some(document) = read_config(&restore_path)? {
        config_schema(&document, &restore_path, crate::restore::CONFIG_SCHEMA)?;
        for key in ["early_units", "units"] {
            config
                .owned_units
                .extend(config_units(&document, &restore_path, key)?);
        }
        restore_herdr = config_herdr_unit(&document, &restore_path)?;
    }
    let mut watch_herdr = None;
    if let Some(document) = read_config(&watch_path)? {
        config_schema(&document, &watch_path, crate::restore::WATCH_CONFIG_SCHEMA)?;
        watch_herdr = config_herdr_unit(&document, &watch_path)?;
    }
    if restore_herdr.is_some() && watch_herdr.is_some() {
        return Err(config_unproved(
            &watch_path,
            format!(
                "herdr_unit is set in both {} and {}; keep it in one file",
                watch_path.display(),
                restore_path.display()
            ),
        ));
    }
    config.herdr_unit = restore_herdr.or(watch_herdr).flatten();
    Ok(config)
}

fn program_base(argv: &[String]) -> &str {
    argv.first()
        .map_or("", |program| program.rsplit('/').next().unwrap_or(""))
}

/// The user manager, by exact program and first argument or by the cgroup
/// only it sits in. A search for its words is not the manager, and a renamed
/// manager is still in `user@UID.service/init.scope`, for any uid: a caller
/// that could signal another account's manager must refuse it too. The
/// cgroup alone never proves a unit's main process, and is not used for one.
fn is_user_manager(process: &ProcessInfo) -> bool {
    if program_base(&process.argv) == "systemd"
        && process.argv.get(1).map(String::as_str) == Some("--user")
    {
        return true;
    }
    // Only a newline ends a cgroup line, in both editions.
    process.cgroup.split('\n').any(|line| {
        let path = line.splitn(3, ':').nth(2).unwrap_or(line);
        let parts: Vec<&str> = path.split('/').filter(|part| !part.is_empty()).collect();
        parts.windows(2).any(|pair| {
            pair[1] == "init.scope"
                && pair[0]
                    .strip_prefix("user@")
                    .and_then(|rest| rest.strip_suffix(".service"))
                    .is_some_and(|uid| {
                        !uid.is_empty() && uid.bytes().all(|byte| byte.is_ascii_digit())
                    })
        })
    })
}

fn is_herdr_server(process: &ProcessInfo) -> bool {
    program_base(&process.argv) == "herdr"
        && process.argv.get(1).map(String::as_str) == Some("server")
}

/// The directory a kernel cwd names. The deleted rule #2342 proved for pane
/// identity is adopted here deliberately for ownership: one exact
/// ` (deleted)` suffix is stripped only when `lstat` proves the suffixed
/// path not found, so a real sibling literally named that way is still
/// itself. Every other error is unproved, never the literal path: a
/// parent recreated as a file would otherwise hide a nested marker
/// behind its suffix.
fn effective_cwd(cwd: &[u8]) -> Option<&[u8]> {
    let Some(stripped) = cwd.strip_suffix(b" (deleted)") else {
        return Some(cwd);
    };
    if stripped.is_empty() {
        return Some(cwd);
    }
    match fs::symlink_metadata(Path::new(std::ffi::OsStr::from_bytes(cwd))) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Some(stripped),
        Ok(_) => Some(cwd),
        Err(_) => None,
    }
}

/// Starting component of every team marker in `parts`: a `.agentctl`
/// directory, or `worktrees` then `slots`.
fn marker_starts(parts: &[&[u8]]) -> Vec<usize> {
    let mut starts = Vec::new();
    for (index, part) in parts.iter().enumerate() {
        if *part == b".agentctl"
            || (*part == b"worktrees" && parts.get(index + 1) == Some(&b"slots".as_slice()))
        {
            starts.push(index);
        }
    }
    starts
}

enum Directory {
    Owned,
    OtherTeam,
    Outside,
    Unproved,
}

/// Directory ownership as exact path bytes. A marker under the root is this
/// team's only when it starts at the root; a deeper one is a nested team,
/// however deep inside this team's root it sits. A marker above the root
/// is the ground this team stands on, not another team. An unmarked nested
/// team and a mount namespace's path strings stay residuals: no inode
/// ancestry is built here.
fn directory_of(cwd: &[u8], team_root: &Path) -> Directory {
    let root = team_root.as_os_str().as_bytes();
    let Some(cwd) = effective_cwd(cwd) else {
        return Directory::Unproved;
    };
    let parts: Vec<&[u8]> = cwd
        .split(|byte| *byte == b'/')
        .filter(|part| !part.is_empty())
        .collect();
    let mut nested = root.to_vec();
    nested.push(b'/');
    if cwd == root || cwd.starts_with(&nested) {
        let root_parts = root
            .split(|byte| *byte == b'/')
            .filter(|part| !part.is_empty())
            .count();
        if marker_starts(&parts)
            .iter()
            .any(|start| *start > root_parts)
        {
            Directory::OtherTeam
        } else {
            Directory::Owned
        }
    } else if marker_starts(&parts).is_empty() {
        Directory::Outside
    } else {
        Directory::OtherTeam
    }
}

/// Check one snapshot against every refusal; return it when it may be killed.
///
/// # Errors
/// Returns [`KillRefused`] naming the first refusal that applies.
pub fn evaluate(
    process: Option<ProcessInfo>,
    pid: u64,
    expect_cmdline: &str,
    expect_start: u64,
    units: &[UnitInfo],
    context: &OwnedContext,
) -> Result<ProcessInfo, KillRefused> {
    let Some(process) = process else {
        return Err(refused(
            "no-such-process",
            format!("no readable process with pid {pid}"),
        ));
    };
    if pid <= 1 || !pid_in_range(pid) || pid == context.self_pid {
        return Err(refused(
            "protected-pid",
            format!("pid {pid} is never a kill-pid target"),
        ));
    }
    if process.tgid != pid {
        return Err(thread_refused(pid, process.tgid));
    }
    if matches!(process.state, 'Z' | 'X' | 'x') {
        return Err(dead_refused(pid, process.state));
    }
    if !process.cmdline().contains(expect_cmdline) {
        // #2290: this check runs before start time and ownership, so
        // a wrong or reused pid is exactly the case protected. The
        // detail names pid and comm only; neither the target's
        // command line nor the expectation is echoed.
        return Err(refused(
            "cmdline-mismatch",
            if process.comm.is_empty() {
                format!("pid {pid} does not contain the expected command-line text")
            } else {
                format!(
                    "pid {pid} ({}) does not contain the expected command-line text",
                    process.comm
                )
            },
        ));
    }
    if process.starttime != expect_start {
        return Err(refused(
            "starttime-mismatch",
            format!(
                "pid {pid} started at tick {}, not {expect_start}; the PID was probably reused",
                process.starttime
            ),
        ));
    }
    if is_user_manager(&process) {
        return Err(refused(
            "user-manager",
            format!("pid {pid} is the systemd --user manager; signalling it stops every user unit"),
        ));
    }
    // A hand-started renamed Herdr outside a configured unit stays a named
    // residual; the configured unit catches a renamed server however it is
    // also listed.
    let herdr_main = context.herdr_unit.as_deref().is_some_and(|herdr| {
        units
            .iter()
            .any(|unit| unit.main_pid == pid && unit.name == herdr)
    });
    if is_herdr_server(&process) || herdr_main {
        return Err(refused(
            "herdr-server",
            format!("pid {pid} is the Herdr server; signalling it drops every agent's terminal"),
        ));
    }
    // Only a main process is protected this way: a child in a foreign
    // service cgroup is judged by its directory, as the contract always was.
    for unit in units {
        if unit.main_pid == pid && !context.owned_units.contains(&unit.name) {
            return Err(refused(
                "foreign-unit-main-pid",
                format!(
                    "pid {pid} is the main process of unit {}, which this team does not own",
                    unit.name
                ),
            ));
        }
    }
    if units.iter().any(|unit| unit.main_pid == pid) {
        // A unit this team names is its own wherever it works.
        return Ok(process);
    }
    if process.cwd_unreadable {
        return Err(refused(
            "process-unproved",
            format!("pid {pid} working directory cannot be read, so its team cannot be proved"),
        ));
    }
    if let Some(dir) = &process.cwd {
        let bytes = process.cwd_bytes.as_deref().unwrap_or(dir.as_bytes());
        match directory_of(bytes, &context.team_root) {
            Directory::Owned => return Ok(process),
            Directory::OtherTeam => {
                return Err(refused(
                    "other-team",
                    format!(
                        "pid {pid} works in {dir}, which belongs to another team's registry or slots"
                    ),
                ));
            }
            Directory::Unproved => {
                return Err(refused(
                    "process-unproved",
                    format!(
                        "pid {pid} working directory cannot be proved, so its team cannot be proved"
                    ),
                ));
            }
            Directory::Outside => {}
        }
    }
    Err(refused(
        "not-owned",
        format!(
            "pid {pid} works in {:?}, outside this team's root {}; kill-pid only signals processes the caller's team can prove it owns",
            process.cwd,
            context.team_root.display()
        ),
    ))
}

/// The registry as one canonical existing directory, and its team root.
/// That one path serves root, configuration and log. A team root of `/`
/// would own the host, so it refuses; a home directory root may be what the
/// operator means and stands, and no private registry is required.
fn prove_registry(registry: &Path) -> Result<(PathBuf, PathBuf), KillRefused> {
    let unproved = |cause: String| {
        refused(
            "registry-unproved",
            format!(
                "the registry {} cannot be proved: {cause}; not signalling",
                registry.display()
            ),
        )
    };
    let canonical = registry
        .canonicalize()
        .map_err(|error| unproved(error.to_string()))?;
    if !canonical.is_dir() {
        return Err(unproved("not an existing directory".to_owned()));
    }
    let Some(root) = canonical.parent().map(Path::to_path_buf) else {
        return Err(unproved("it has no team root".to_owned()));
    };
    if root == Path::new("/") {
        return Err(unproved("its team root would be /".to_owned()));
    }
    Ok((canonical, root))
}

/// The kill log, opened before the signal and held under its lock across it.
struct PreparedLog {
    file: File,
    directory: File,
    path: PathBuf,
    torn: bool,
}

/// Open, prove and lock the log (#3051): read-and-append with no follow and
/// no block, a regular file with its one link, created `0600` and an
/// existing file tightened through the descriptor, under an exclusive lock
/// so two kills can never interleave. The registry directory is opened too,
/// so its sync is proved possible before anything is signalled. A torn last
/// line is seen here and ended by the prepared line itself, so a refusal at
/// the final recheck writes nothing.
fn prepare_log(registry: &Path) -> Result<PreparedLog, KillRefused> {
    let path = registry.join(LOG_NAME);
    let unproved = |cause: String| {
        refused(
            "log-unproved",
            format!(
                "the kill log {} cannot be proved before the signal: {cause}; \
                 not signalling",
                path.display()
            ),
        )
    };
    let directory = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_CLOEXEC | libc::O_DIRECTORY)
        .open(registry)
        .map_err(|error| unproved(error.to_string()))?;
    let file = OpenOptions::new()
        .read(true)
        .append(true)
        .create(true)
        .mode(0o600)
        .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&path)
        .map_err(|error| unproved(error.to_string()))?;
    let proved = |file: &File| -> Result<fs::Metadata, KillRefused> {
        let metadata = file
            .metadata()
            .map_err(|error| unproved(error.to_string()))?;
        if !metadata.is_file() || metadata.nlink() != 1 {
            return Err(unproved("not a regular file with its one link".to_owned()));
        }
        Ok(metadata)
    };
    proved(&file)?;
    FlockExt::lock_exclusive(&file).map_err(|error| unproved(error.to_string()))?;
    let metadata = proved(&file)?;
    file.set_permissions(fs::Permissions::from_mode(0o600))
        .map_err(|error| unproved(error.to_string()))?;
    let torn = if metadata.len() == 0 {
        false
    } else {
        let mut last = [0_u8; 1];
        file.read_exact_at(&mut last, metadata.len() - 1)
            .map_err(|error| unproved(error.to_string()))?;
        last[0] != b'\n'
    };
    Ok(PreparedLog {
        file,
        directory,
        path,
        torn,
    })
}

/// One prepared line, written in full however short each write is.
fn write_prepared(writer: &mut dyn Write, bytes: &[u8]) -> io::Result<()> {
    writer.write_all(bytes)
}

fn actor_name(proved: Option<&str>, environment: Option<String>) -> String {
    proved
        .filter(|actor| !actor.is_empty())
        .map(str::to_owned)
        .or_else(|| environment.filter(|actor| !actor.is_empty()))
        .unwrap_or_else(|| "unknown".to_owned())
}

/// Arguments of one guarded kill.
pub struct KillRequest<'a> {
    /// Who asked for the kill, as the log should name them. `None`
    /// keeps the CLI's environment-derived actor.
    pub actor: Option<&'a str>,
    /// The single process to signal.
    pub pid: u64,
    /// Text the command line must contain.
    pub expect_cmdline: &'a str,
    /// Expected start time in clock ticks.
    pub expect_start: u64,
    /// Signal name, one of [`SIGNALS`].
    pub signal_name: &'a str,
    /// The caller's registry; its parent is the team root and it holds the log.
    pub registry: &'a Path,
    /// This process's own PID (never a target); injectable for tests.
    pub self_pid: u64,
    /// Kill time as Unix seconds; injectable for tests.
    pub now: Option<f64>,
}

/// Guard, signal and log one PID, or refuse.
///
/// # Errors
/// Returns [`KillRefused`] when any check refuses, or the send fails. A
/// failure after the signal keeps reason `log-failed`, which the team driver
/// maps to `unknown`, and its detail says the signal was sent; every earlier
/// refusal sent nothing.
pub fn guarded_kill(
    request: &KillRequest<'_>,
    proc: &dyn ProcView,
    unit_view: &dyn UnitView,
    killer: &dyn Killer,
) -> Result<KillReport, KillRefused> {
    guarded_kill_syncing(request, proc, unit_view, killer, &|file, directory| {
        file.sync_all()?;
        directory.sync_all()
    })
}

fn guarded_kill_syncing(
    request: &KillRequest<'_>,
    proc: &dyn ProcView,
    unit_view: &dyn UnitView,
    killer: &dyn Killer,
    sync_log: &dyn Fn(&File, &File) -> io::Result<()>,
) -> Result<KillReport, KillRefused> {
    let Some((_, signum)) = SIGNALS
        .iter()
        .find(|(name, _)| *name == request.signal_name)
    else {
        return Err(refused(
            "bad-signal",
            format!(
                "unknown signal {:?}; use one of TERM, KILL, INT, HUP, QUIT, USR1, USR2, CONT",
                request.signal_name
            ),
        ));
    };
    if request.expect_cmdline.is_empty() {
        return Err(refused(
            "bad-expectation",
            "--expect-cmdline must not be empty".to_owned(),
        ));
    }
    if request.pid <= 1 || !pid_in_range(request.pid) || request.pid == request.self_pid {
        return Err(refused(
            "protected-pid",
            format!("pid {} is never a kill-pid target", request.pid),
        ));
    }
    let (registry, team_root) = prove_registry(request.registry)?;
    proc.host_pid_namespace()?;
    let config = load_registry_config(&registry)?;
    let context = OwnedContext {
        team_root,
        owned_units: config.owned_units,
        herdr_unit: config.herdr_unit,
        self_pid: request.self_pid,
    };
    // The process, then the unit list, then the process again, and the
    // second snapshot judged: the old order let a list read first age for
    // the whole guard. A role can still move after the list, which no order
    // closes.
    if proc.process(request.pid)?.is_none() {
        return Err(refused(
            "no-such-process",
            format!("no readable process with pid {}", request.pid),
        ));
    }
    let units = unit_view.units()?;
    let checked = evaluate(
        proc.process(request.pid)?,
        request.pid,
        request.expect_cmdline,
        request.expect_start,
        &units,
        &context,
    )?;
    let mut log = prepare_log(&registry)?;
    let stamp = request.now.unwrap_or_else(|| {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_secs_f64())
            .unwrap_or(0.0)
    });
    let actor = actor_name(request.actor, std::env::var("AGENTCTL_AGENT").ok());
    let digest = cmdline_sha256(&checked.argv);
    // v2 (#2290): v1 always carried the raw command line. An
    // append-only log may hold v1 lines before v2 lines; old lines
    // are not rewritten or scrubbed, this stops new disclosure. The
    // fields stand (#3051): raw bytes are for the recheck only.
    let record = json!({
        "schema": "agentctl-kill-pid/v2",
        "time": stamp,
        "pid": request.pid,
        "signal": request.signal_name,
        "comm": checked.comm,
        "cmdline_sha256": digest,
        "starttime": checked.starttime,
        "cwd": checked.cwd,
        "actor": actor,
    });
    let prepared = format!("{}{record}\n", if log.torn { "\n" } else { "" });
    killer.send(request.pid, *signum, proc, &checked)?;
    write_prepared(&mut log.file, prepared.as_bytes())
        .and_then(|()| sync_log(&log.file, &log.directory))
        .map_err(|error| {
            refused(
                "log-failed",
                format!(
                    "the signal was sent to pid {}, but the kill log {} could \
                     not be written or synced: {error}",
                    request.pid,
                    log.path.display()
                ),
            )
        })?;
    Ok(KillReport {
        pid: request.pid,
        signal_name: request.signal_name.to_owned(),
        comm: checked.comm,
        cmdline_sha256: digest,
        starttime: checked.starttime,
        cwd: checked.cwd,
        log_path: log.path.clone(),
    })
}

/// The CLI entry: real /proc, real systemctl, real (pidfd) signal.
///
/// # Errors
/// Returns [`KillRefused`] when any check refuses, or the send fails.
pub fn run_kill_pid(
    pid: u64,
    expect_cmdline: &str,
    expect_start: u64,
    signal_name: &str,
    registry: &Path,
) -> Result<KillReport, KillRefused> {
    run_kill_pid_as(
        pid,
        expect_cmdline,
        expect_start,
        signal_name,
        registry,
        None,
    )
}

/// [`run_kill_pid`] with the actor the kill log names: a requester
/// another layer already proved, instead of this process's environment.
///
/// # Errors
/// Returns [`KillRefused`] when any check refuses, or the send fails.
pub fn run_kill_pid_as(
    pid: u64,
    expect_cmdline: &str,
    expect_start: u64,
    signal_name: &str,
    registry: &Path,
    actor: Option<&str>,
) -> Result<KillReport, KillRefused> {
    let request = KillRequest {
        actor,
        pid,
        expect_cmdline,
        expect_start,
        signal_name,
        registry,
        self_pid: u64::from(std::process::id()),
        now: None,
    };
    guarded_kill(
        &request,
        &RealProcView::default(),
        &RealUnitView::default(),
        &RealKiller,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    type Events = Arc<Mutex<Vec<&'static str>>>;

    struct FakeProc {
        snapshots: Vec<Result<Option<ProcessInfo>, KillRefused>>,
        reads: Mutex<usize>,
        descendant: bool,
        events: Option<Events>,
    }

    impl FakeProc {
        fn one(info: ProcessInfo) -> Self {
            Self::sequence(vec![info])
        }
        fn sequence(infos: Vec<ProcessInfo>) -> Self {
            Self {
                snapshots: infos.into_iter().map(|info| Ok(Some(info))).collect(),
                reads: Mutex::new(0),
                descendant: false,
                events: None,
            }
        }
        fn missing() -> Self {
            Self {
                snapshots: vec![Ok(None)],
                reads: Mutex::new(0),
                descendant: false,
                events: None,
            }
        }
    }

    impl ProcView for FakeProc {
        fn host_pid_namespace(&self) -> Result<(), KillRefused> {
            if self.descendant {
                Err(namespace_refused(
                    "kill-pid runs in a descendant PID namespace",
                ))
            } else {
                Ok(())
            }
        }
        fn process(&self, _pid: u64) -> Result<Option<ProcessInfo>, KillRefused> {
            if let Some(events) = &self.events {
                events.lock().unwrap().push("proc");
            }
            let mut reads = self.reads.lock().unwrap();
            let index = (*reads).min(self.snapshots.len() - 1);
            *reads += 1;
            self.snapshots[index].clone()
        }
    }

    struct FakeUnits {
        result: Result<Vec<UnitInfo>, KillRefused>,
        events: Option<Events>,
    }

    impl FakeUnits {
        fn new(units: Vec<UnitInfo>) -> Self {
            Self {
                result: Ok(units),
                events: None,
            }
        }
    }

    impl UnitView for FakeUnits {
        fn units(&self) -> Result<Vec<UnitInfo>, KillRefused> {
            if let Some(events) = &self.events {
                events.lock().unwrap().push("units");
            }
            self.result.clone()
        }
    }

    #[derive(Default)]
    struct FakeKiller {
        sent: Mutex<Vec<(u64, i32)>>,
    }

    impl FakeKiller {
        fn sent(&self) -> Vec<(u64, i32)> {
            self.sent.lock().unwrap().clone()
        }
    }

    impl Killer for FakeKiller {
        fn send(
            &self,
            pid: u64,
            signum: i32,
            view: &dyn ProcView,
            expected: &ProcessInfo,
        ) -> Result<(), KillRefused> {
            // The real pinned recheck, so a changed fact is a real refusal.
            recheck(view, pid, expected)?;
            self.sent.lock().unwrap().push((pid, signum));
            Ok(())
        }
    }

    fn process(pid: u64, argv: &[&str], starttime: u64, cwd: Option<&str>) -> ProcessInfo {
        let raw: Vec<u8> = argv
            .iter()
            .flat_map(|item| item.bytes().chain(std::iter::once(0)))
            .collect();
        let comm = argv
            .first()
            .map(|item| item.rsplit('/').next().unwrap_or(item))
            .unwrap_or("");
        ProcessInfo {
            pid,
            tgid: pid,
            state: 'S',
            argv: argv.iter().map(|item| (*item).to_owned()).collect(),
            raw_cmdline_sha256: bytes_sha256(&raw),
            starttime,
            cwd: cwd.map(str::to_owned),
            cwd_bytes: cwd.map(|dir| dir.as_bytes().to_vec()),
            cwd_unreadable: false,
            cgroup: String::new(),
            cgroup_sha256: bytes_sha256(b""),
            cgroup_lossy: false,
            comm: comm.to_owned(),
            comm_sha256: bytes_sha256(comm.as_bytes()),
            executable: Some("/usr/bin/prog".to_owned()),
            executable_sha256: bytes_sha256(b"/usr/bin/prog"),
            executable_unreadable: false,
        }
    }

    fn unit(name: &str, main_pid: u64) -> UnitInfo {
        UnitInfo {
            name: name.to_owned(),
            main_pid,
        }
    }

    struct Dir(PathBuf);

    impl Dir {
        fn new() -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let path = std::env::temp_dir().join(format!(
                "agentctl-kill-pid-test-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::SeqCst)
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).expect("temp dir");
            Self(fs::canonicalize(path).expect("canonical"))
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn temp_registry() -> (Dir, PathBuf) {
        let dir = Dir::new();
        let registry = dir.path().join("team").join(".agentctl");
        fs::create_dir_all(&registry).expect("registry");
        (dir, registry)
    }

    fn root_of(registry: &Path) -> String {
        registry
            .parent()
            .expect("team root")
            .to_string_lossy()
            .into_owned()
    }

    fn request<'a>(registry: &'a Path, pid: u64, expect: &'a str, start: u64) -> KillRequest<'a> {
        KillRequest {
            actor: None,
            pid,
            expect_cmdline: expect,
            expect_start: start,
            signal_name: "TERM",
            registry,
            self_pid: 999_999,
            now: Some(1_700_000_000.0),
        }
    }

    fn run(
        registry: &Path,
        proc: &FakeProc,
        units: Vec<UnitInfo>,
        killer: &FakeKiller,
        pid: u64,
        expect: &str,
        start: u64,
    ) -> Result<KillReport, KillRefused> {
        guarded_kill(
            &request(registry, pid, expect, start),
            proc,
            &FakeUnits::new(units),
            killer,
        )
    }

    fn write(registry: &Path, name: &str, text: &str) {
        fs::write(registry.join(name), text).expect("fixture");
    }

    fn fifo(path: &Path) {
        let name = std::ffi::CString::new(path.to_string_lossy().into_owned()).unwrap();
        // SAFETY: mkfifo reads the NUL-terminated path it is given.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0, "mkfifo");
    }

    #[test]
    fn owned_child_is_signalled_and_logged() {
        let (_dir, registry) = temp_registry();
        let root = root_of(&registry);
        let proc = FakeProc::one(process(4242, &["sleep", "60"], 111, Some(&root)));
        let killer = FakeKiller::default();
        let report = run(&registry, &proc, Vec::new(), &killer, 4242, "sleep 60", 111)
            .expect("owned child must be signalled");
        assert_eq!(report.pid, 4242);
        assert_eq!(killer.sent(), [(4242, libc::SIGTERM)]);
        let log = fs::read_to_string(registry.join(LOG_NAME)).expect("log");
        assert!(log.contains("\"pid\":4242"), "{log}");
        assert!(log.contains("agentctl-kill-pid/v2"), "{log}");
        assert_eq!(
            fs::metadata(registry.join(LOG_NAME))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        assert_eq!(actor_name(None, Some(String::new())), "unknown");
        assert_eq!(actor_name(Some(""), None), "unknown");
        assert_eq!(actor_name(Some("lead"), Some("env".into())), "lead");
    }

    #[test]
    fn refusals_cover_each_hard_case() {
        let (_dir, registry) = temp_registry();
        let root = root_of(&registry);
        let mut thread = process(4243, &["sleep", "60"], 111, Some(&root));
        thread.tgid = 4242;
        let mut owned_thread = thread.clone();
        owned_thread.pid = 4253;
        owned_thread.tgid = 4252;
        let mut dead = process(4254, &[], 111, None);
        dead.state = 'Z';
        dead.comm = "sleep".into();
        let mut manager_cgroup = process(4255, &["renamed-init"], 111, Some(&root));
        manager_cgroup.cgroup =
            "0::/user.slice/user-1001.slice/user@1001.service/init.scope\n".into();
        manager_cgroup.cgroup_sha256 = bytes_sha256(manager_cgroup.cgroup.as_bytes());
        let cases: Vec<(ProcessInfo, Vec<UnitInfo>, &str, u64, &str)> = vec![
            (
                process(
                    4242,
                    &["/usr/lib/systemd/systemd", "--user"],
                    111,
                    Some(&root),
                ),
                Vec::new(),
                "systemd --user",
                111,
                "user-manager",
            ),
            // A thread of a foreign main process, and of an owned one.
            (
                thread,
                vec![unit("foreign.service", 4242)],
                "sleep 60",
                111,
                "not-a-process",
            ),
            (owned_thread, Vec::new(), "sleep 60", 111, "not-a-process"),
            (dead, Vec::new(), "sleep", 111, "dead-process"),
            (
                manager_cgroup,
                Vec::new(),
                "renamed-init",
                111,
                "user-manager",
            ),
            (
                process(4244, &["herdr", "server"], 111, Some(&root)),
                Vec::new(),
                "herdr server",
                111,
                "herdr-server",
            ),
            (
                process(4245, &["sleep", "60"], 111, Some(&root)),
                vec![unit("other.service", 4245)],
                "sleep 60",
                111,
                "foreign-unit-main-pid",
            ),
            (
                process(
                    4246,
                    &["sleep", "60"],
                    111,
                    Some("/elsewhere/team/.agentctl/agents/x"),
                ),
                Vec::new(),
                "sleep 60",
                111,
                "other-team",
            ),
            (
                process(4247, &["sleep", "60"], 111, Some("/tmp")),
                Vec::new(),
                "sleep 60",
                111,
                "not-owned",
            ),
            (
                process(4248, &["sleep", "60"], 111, Some(&root)),
                Vec::new(),
                "sleep 60",
                999,
                "starttime-mismatch",
            ),
            (
                process(4249, &["sleep", "60"], 111, Some(&root)),
                Vec::new(),
                "other",
                111,
                "cmdline-mismatch",
            ),
        ];
        for (info, units, expect, start, reason) in cases {
            let pid = info.pid;
            let killer = FakeKiller::default();
            let error = run(
                &registry,
                &FakeProc::one(info),
                units,
                &killer,
                pid,
                expect,
                start,
            )
            .expect_err("case must be refused");
            assert_eq!(error.reason, reason, "pid {pid}");
            assert!(killer.sent().is_empty(), "pid {pid} must not be signalled");
        }
        // Words alone are not the manager or the server, and a child in a
        // foreign service cgroup is judged by its directory.
        let mut child = process(4260, &["sleep", "60"], 111, Some(&root));
        child.cgroup = "0::/user.slice/user@1000.service/app.slice/foreign.service\n".into();
        child.cgroup_sha256 = bytes_sha256(child.cgroup.as_bytes());
        // A cgroup line ends at a newline and nowhere else: a Unicode line
        // or paragraph separator or a carriage return is part of the last
        // component, in this edition and the Python one, so none of these
        // is the manager's init.scope.
        let lookalike_cgroups: Vec<ProcessInfo> = [
            "0::/user.slice/user@1000.service/init.scope\u{2028}x\n",
            "0::/user.slice/user@1000.service/init.scope\u{2029}x\n",
            "0::/user.slice/user@1000.service/init.scope\r\n",
        ]
        .iter()
        .enumerate()
        .map(|(index, cgroup)| {
            let mut info = process(
                4261 + u64::try_from(index).unwrap(),
                &["sleep", "60"],
                111,
                Some(&root),
            );
            info.cgroup = (*cgroup).into();
            info.cgroup_sha256 = bytes_sha256(info.cgroup.as_bytes());
            info
        })
        .collect();
        let mut owned = vec![
            (
                process(4256, &["grep", "systemd --user", "x"], 111, Some(&root)),
                "grep",
            ),
            (
                process(4257, &["systemd", "--test", "--user"], 111, Some(&root)),
                "systemd",
            ),
            (
                process(4258, &["herdr", "pane", "run", "server"], 111, Some(&root)),
                "herdr pane",
            ),
            (child, "sleep 60"),
        ];
        owned.extend(lookalike_cgroups.into_iter().map(|info| (info, "sleep 60")));
        for (info, expect) in owned {
            let pid = info.pid;
            let killer = FakeKiller::default();
            run(
                &registry,
                &FakeProc::one(info),
                vec![unit("foreign.service", 4000)],
                &killer,
                pid,
                expect,
                111,
            )
            .unwrap_or_else(|error| panic!("pid {pid} is owned: {error}"));
            assert_eq!(killer.sent().len(), 1);
        }
    }

    #[test]
    fn missing_protected_and_namespace_are_refused() {
        let (_dir, registry) = temp_registry();
        let root = root_of(&registry);
        let killer = FakeKiller::default();
        let error = run(
            &registry,
            &FakeProc::missing(),
            Vec::new(),
            &killer,
            4242,
            "sleep",
            1,
        )
        .expect_err("missing");
        assert_eq!(error.reason, "no-such-process");
        for pid in [0, 1, 999_999, 2_147_483_648, u64::MAX] {
            let info = process(pid, &["sleep", "60"], 111, Some(&root));
            let error = run(
                &registry,
                &FakeProc::one(info),
                Vec::new(),
                &killer,
                pid,
                "sleep",
                111,
            )
            .expect_err("protected");
            assert_eq!(error.reason, "protected-pid", "pid {pid}");
        }
        let mut proc = FakeProc::one(process(4242, &["sleep", "60"], 111, Some(&root)));
        proc.descendant = true;
        let error =
            run(&registry, &proc, Vec::new(), &killer, 4242, "sleep", 111).expect_err("namespace");
        assert_eq!(error.reason, "pid-namespace");
        assert!(error.detail.contains("team act"), "{}", error.detail);
        assert!(killer.sent().is_empty());
        // An unproved unit list sends nothing, however owned the directory.
        let proc = FakeProc::one(process(4242, &["sleep", "60"], 111, Some(&root)));
        let units = FakeUnits {
            result: Err(units_unproved("systemctl exited with 1")),
            events: None,
        };
        let error = guarded_kill(
            &request(&registry, 4242, "sleep", 111),
            &proc,
            &units,
            &killer,
        )
        .expect_err("units");
        assert_eq!(error.reason, "units-unproved");
        assert!(killer.sent().is_empty());
    }

    #[test]
    fn the_process_is_read_around_the_unit_list_and_the_second_snapshot_judged() {
        let (_dir, registry) = temp_registry();
        let root = root_of(&registry);
        let events: Events = Arc::default();
        let mut proc = FakeProc::sequence(vec![
            process(4242, &["sleep", "60"], 111, Some("/elsewhere")),
            process(4242, &["sleep", "60"], 111, Some(&root)),
        ]);
        proc.events = Some(Arc::clone(&events));
        let units = FakeUnits {
            result: Ok(Vec::new()),
            events: Some(Arc::clone(&events)),
        };
        let killer = FakeKiller::default();
        guarded_kill(
            &request(&registry, 4242, "sleep", 111),
            &proc,
            &units,
            &killer,
        )
        .expect("the second snapshot is owned");
        assert_eq!(
            *events.lock().unwrap(),
            ["proc", "units", "proc", "proc"],
            "process, units, process, then the pinned recheck"
        );
        // And a process that left the team while the list was read refuses.
        let proc = FakeProc::sequence(vec![
            process(4242, &["sleep", "60"], 111, Some(&root)),
            process(4242, &["sleep", "60"], 111, Some("/elsewhere")),
        ]);
        let killer = FakeKiller::default();
        let error =
            run(&registry, &proc, Vec::new(), &killer, 4242, "sleep", 111).expect_err("moved");
        assert_eq!(error.reason, "not-owned");
        assert!(killer.sent().is_empty());
    }

    #[test]
    fn every_identity_fact_is_rechecked_before_the_signal() {
        let (_dir, registry) = temp_registry();
        let root = root_of(&registry);
        let before = process(4242, &["a b", "c"], 111, Some(&root));
        let mut changes: Vec<ProcessInfo> = Vec::new();
        let mut changed = before.clone();
        changed.cwd = Some("/elsewhere".into());
        changes.push(changed);
        let mut changed = before.clone();
        changed.cgroup = "0::/foreign.service\n".into();
        changed.cgroup_sha256 = bytes_sha256(changed.cgroup.as_bytes());
        changes.push(changed);
        let mut changed = before.clone();
        changed.executable = Some("/usr/bin/other".into());
        changes.push(changed);
        let mut changed = before.clone();
        changed.comm = "other".into();
        changes.push(changed);
        // The same space-joined words at another boundary, and an empty
        // argument the lossy argv drops.
        let mut boundary = process(4242, &["a", "b c"], 111, Some(&root));
        boundary.comm.clone_from(&before.comm);
        changes.push(boundary);
        let mut changed = before.clone();
        changed.raw_cmdline_sha256 = bytes_sha256(b"a b\0\0c\0");
        changes.push(changed);
        let mut changed = before.clone();
        changed.starttime = 222;
        changes.push(changed);
        let mut changed = before.clone();
        changed.cwd = None;
        changed.cwd_unreadable = true;
        changes.push(changed);
        let mut changed = before.clone();
        changed.executable = None;
        changed.executable_unreadable = true;
        changes.push(changed);
        for after in changes {
            let proc = FakeProc::sequence(vec![before.clone(), before.clone(), after]);
            let killer = FakeKiller::default();
            let error = run(&registry, &proc, Vec::new(), &killer, 4242, "a b c", 111)
                .expect_err("changed");
            assert_eq!(error.reason, "changed-before-signal");
            assert!(killer.sent().is_empty());
        }
        // State alone moves on a live process and is not identity.
        let mut running = before.clone();
        running.state = 'R';
        let proc = FakeProc::sequence(vec![before.clone(), before, running]);
        let killer = FakeKiller::default();
        run(&registry, &proc, Vec::new(), &killer, 4242, "a b c", 111).expect("running");
        assert_eq!(killer.sent().len(), 1);
    }

    #[test]
    fn config_proves_only_the_facts_the_guard_uses() {
        // Early and late units, a typo elsewhere and future keys included.
        let (_dir, registry) = temp_registry();
        write(
            &registry,
            "restore.json",
            r#"{"schema":"agentctl-restore/v1","early_units":["early.service"],"units":["late.service"],"coordinator":7,"future":{"x":1}}"#,
        );
        for name in ["early.service", "late.service"] {
            let proc = FakeProc::one(process(
                4242,
                &["agentctl", "chat"],
                111,
                Some("/elsewhere"),
            ));
            let killer = FakeKiller::default();
            run(
                &registry,
                &proc,
                vec![unit(name, 4242)],
                &killer,
                4242,
                "agentctl",
                111,
            )
            .expect("a configured unit is owned");
        }
        // Stray keys grant nothing: bridges and a watch unit list stay foreign.
        let (_dir, registry) = temp_registry();
        write(
            &registry,
            "restore.json",
            r#"{"schema":"agentctl-restore/v1","bridges":["foreign.service"]}"#,
        );
        write(
            &registry,
            "watch.json",
            r#"{"schema":"agentctl-watch/v1","units":["foreign.service"],"early_units":["foreign.service"]}"#,
        );
        let proc = FakeProc::one(process(4242, &["sleep", "60"], 111, Some("/elsewhere")));
        let killer = FakeKiller::default();
        let error = run(
            &registry,
            &proc,
            vec![unit("foreign.service", 4242)],
            &killer,
            4242,
            "sleep",
            111,
        )
        .expect_err("stray keys");
        assert_eq!(error.reason, "foreign-unit-main-pid");
        assert!(killer.sent().is_empty());
        // The configured Herdr unit, in either file, renamed and also owned.
        for (name, text) in [
            (
                "restore.json",
                r#"{"schema":"agentctl-restore/v1","units":["herdr-server.service"],"herdr_unit":"herdr-server.service"}"#,
            ),
            (
                "watch.json",
                r#"{"schema":"agentctl-watch/v1","herdr_unit":"herdr-server.service"}"#,
            ),
        ] {
            let (_dir, registry) = temp_registry();
            if name == "watch.json" {
                write(
                    &registry,
                    "restore.json",
                    r#"{"schema":"agentctl-restore/v1","units":["herdr-server.service"]}"#,
                );
            }
            write(&registry, name, text);
            let root = root_of(&registry);
            let proc = FakeProc::one(process(
                4242,
                &["/opt/herdr-1.2", "server"],
                111,
                Some(&root),
            ));
            let killer = FakeKiller::default();
            let error = run(
                &registry,
                &proc,
                vec![unit("herdr-server.service", 4242)],
                &killer,
                4242,
                "herdr-1.2",
                111,
            )
            .expect_err("renamed Herdr in its unit");
            assert_eq!(error.reason, "herdr-server", "{name}");
            assert!(killer.sent().is_empty());
        }
    }

    #[test]
    fn damaged_config_refuses_and_names_the_file() {
        let restore = |body: &str| (Some(body.to_owned()), None);
        let cases: Vec<(Option<String>, Option<String>)> = vec![
            restore(r#"{"schema":"wrong","units":["a.service"]}"#),
            restore(r#"{"units":["a.service"]}"#),
            restore(
                r#"{"schema":"agentctl-restore/v1","units":["a.service"],"units":["b.service"]}"#,
            ),
            restore(r#"{"schema":"agentctl-restore/v1","future":{"x":1,"x":2}}"#),
            restore(r#"{"schema":"agentctl-restore/v1","units":[7]}"#),
            restore(r#"{"schema":"agentctl-restore/v1","units":["--now"]}"#),
            restore(r#"{"schema":"agentctl-restore/v1","early_units":"a.service"}"#),
            restore(r#"{"schema":"agentctl-restore/v1","herdr_unit":"--now"}"#),
            restore(r#"{"schema":"agentctl-restore/v1","herdr_unit":7}"#),
            restore("[]"),
            restore("{torn"),
            (None, Some(r#"{"schema":"wrong"}"#.into())),
            (
                None,
                Some(r#"{"schema":"agentctl-watch/v1","herdr_unit":7}"#.into()),
            ),
            (
                Some(r#"{"schema":"agentctl-restore/v1","herdr_unit":null}"#.into()),
                Some(r#"{"schema":"agentctl-watch/v1","herdr_unit":"h.service"}"#.into()),
            ),
        ];
        for (restore_text, watch_text) in cases {
            let (_dir, registry) = temp_registry();
            if let Some(text) = &restore_text {
                write(&registry, "restore.json", text);
            }
            if let Some(text) = &watch_text {
                write(&registry, "watch.json", text);
            }
            let root = root_of(&registry);
            let proc = FakeProc::one(process(4242, &["sleep", "60"], 111, Some(&root)));
            let killer = FakeKiller::default();
            let error = run(&registry, &proc, Vec::new(), &killer, 4242, "sleep", 111)
                .expect_err("damaged config");
            assert_eq!(
                error.reason, "config-unproved",
                "{restore_text:?} {watch_text:?}"
            );
            assert!(
                error.detail.contains("restore.json") || error.detail.contains("watch.json"),
                "{}",
                error.detail
            );
            assert!(killer.sent().is_empty());
        }
        for shape in ["fifo", "directory", "dangling", "oversize"] {
            let (_dir, registry) = temp_registry();
            let path = registry.join("restore.json");
            match shape {
                "fifo" => fifo(&path),
                "directory" => fs::create_dir(&path).unwrap(),
                "dangling" => {
                    std::os::unix::fs::symlink(registry.join("gone"), &path).unwrap();
                }
                _ => fs::write(
                    &path,
                    vec![b' '; usize::try_from(MAX_CONFIG_BYTES).unwrap() + 1],
                )
                .unwrap(),
            }
            let error = load_registry_config(&registry).expect_err(shape);
            assert_eq!(error.reason, "config-unproved", "{shape}");
        }
        // Absent is empty, and a null Herdr unit alone is no unit.
        let (_dir, registry) = temp_registry();
        assert_eq!(
            load_registry_config(&registry).unwrap(),
            RegistryConfig::default()
        );
        write(
            &registry,
            "restore.json",
            r#"{"schema":"agentctl-restore/v1","herdr_unit":null}"#,
        );
        assert_eq!(load_registry_config(&registry).unwrap().herdr_unit, None);
    }

    #[test]
    fn nested_deleted_and_registry_edges() {
        let (dir, registry) = temp_registry();
        let root = root_of(&registry);
        let owned = [
            root.clone(),
            format!("{root}/worktrees/slots/lane"),
            format!("{root}/.agentctl/agents/x"),
            format!("{root} (deleted)"),
            format!("{root}/gone (deleted)"),
            format!("{root}/plain/sub"),
        ];
        for cwd in &owned {
            let proc = FakeProc::one(process(4242, &["sleep", "60"], 111, Some(cwd)));
            let killer = FakeKiller::default();
            run(&registry, &proc, Vec::new(), &killer, 4242, "sleep", 111)
                .unwrap_or_else(|error| panic!("{cwd} is owned: {error}"));
        }
        for cwd in [
            format!("{root}/other/worktrees/slots/lane"),
            format!("{root}/other/.agentctl/agents/x"),
            format!("{root}/worktrees/slots/lane/.agentctl"),
            format!("{root}/other/.agentctl (deleted)"),
        ] {
            let proc = FakeProc::one(process(4242, &["sleep", "60"], 111, Some(&cwd)));
            let killer = FakeKiller::default();
            let error =
                run(&registry, &proc, Vec::new(), &killer, 4242, "sleep", 111).expect_err("nested");
            assert_eq!(error.reason, "other-team", "{cwd}");
            assert!(killer.sent().is_empty());
        }
        // A real sibling literally named with the suffix gains nothing.
        let sibling = dir.path().join("team (deleted)");
        fs::create_dir_all(&sibling).unwrap();
        let cwd = sibling.to_string_lossy().into_owned();
        let proc = FakeProc::one(process(4242, &["sleep", "60"], 111, Some(&cwd)));
        let killer = FakeKiller::default();
        let error = run(&registry, &proc, Vec::new(), &killer, 4242, "sleep", 111)
            .expect_err("literal sibling");
        assert_eq!(error.reason, "not-owned");
        // A parent recreated as a file cannot hide a nested marker behind
        // the suffix: the lstat error is unproved, not the literal path.
        fs::write(Path::new(&root).join("recreated"), "x").unwrap();
        let cwd = format!("{root}/recreated/.agentctl (deleted)");
        let proc = FakeProc::one(process(4242, &["sleep", "60"], 111, Some(&cwd)));
        let error = run(&registry, &proc, Vec::new(), &killer, 4242, "sleep", 111)
            .expect_err("recreated parent");
        assert_eq!(error.reason, "process-unproved");
        // Two non-UTF-8 siblings share a lossy spelling, never ownership.
        let bytes = |tail: &[u8]| {
            let mut raw = dir.path().as_os_str().as_bytes().to_vec();
            raw.extend_from_slice(tail);
            raw
        };
        let raw_root = bytes(b"/t\xff");
        let raw_registry = PathBuf::from(std::ffi::OsStr::from_bytes(&raw_root)).join(".agentctl");
        fs::create_dir_all(&raw_registry).unwrap();
        let sibling = bytes(b"/t\xfe");
        let mut info = process(
            4242,
            &["sleep", "60"],
            111,
            Some(&String::from_utf8_lossy(&sibling)),
        );
        info.cwd_bytes = Some(sibling);
        let error = run(
            &raw_registry,
            &FakeProc::one(info.clone()),
            Vec::new(),
            &killer,
            4242,
            "sleep",
            111,
        )
        .expect_err("non-UTF-8 sibling");
        assert_eq!(error.reason, "not-owned");
        info.cwd_bytes = Some(raw_root);
        run(
            &raw_registry,
            &FakeProc::one(info),
            Vec::new(),
            &FakeKiller::default(),
            4242,
            "sleep",
            111,
        )
        .expect("the exact root");
        // Unreadable is not absent, and a file, missing or root registry refuses.
        let mut info = process(4242, &["sleep", "60"], 111, None);
        info.cwd_unreadable = true;
        let error = run(
            &registry,
            &FakeProc::one(info),
            Vec::new(),
            &killer,
            4242,
            "sleep",
            111,
        )
        .expect_err("cwd unreadable");
        assert_eq!(error.reason, "process-unproved");
        let file = dir.path().join("a-file");
        fs::write(&file, "x").unwrap();
        for bad in [
            file,
            dir.path().join("missing"),
            PathBuf::from("/"),
            PathBuf::from("/usr"),
        ] {
            // /usr's team root would be /.
            let proc = FakeProc::one(process(4242, &["sleep", "60"], 111, Some(&root)));
            let error =
                run(&bad, &proc, Vec::new(), &killer, 4242, "sleep", 111).expect_err("registry");
            assert_eq!(error.reason, "registry-unproved", "{}", bad.display());
        }
        assert!(killer.sent().is_empty());
        // A linked registry is the one canonical path for root, config and log.
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&registry, &link).unwrap();
        let proc = FakeProc::one(process(4242, &["sleep", "60"], 111, Some(&root)));
        let killer = FakeKiller::default();
        let report = run(&link, &proc, Vec::new(), &killer, 4242, "sleep", 111).expect("linked");
        assert_eq!(report.log_path, registry.join(LOG_NAME));
    }

    #[test]
    fn unit_list_parses_whole_or_refuses() {
        assert!(parse_units(b"").unwrap().is_empty());
        let valid = b"Id=a.service\nMainPID=4242\nFuture=x y\n\nMainPID=0\nId=user@1000.service\n";
        assert_eq!(
            parse_units(valid).unwrap(),
            [unit("a.service", 4242), unit("user@1000.service", 0)]
        );
        // Only a newline ends a line, as in Python: Unicode separators
        // inside a value are value bytes, never a second line.
        assert_eq!(
            parse_units("Id=a.service\nMainPID=4242\nFuture=x\u{2028}y\u{2029}z\n".as_bytes())
                .unwrap(),
            [unit("a.service", 4242)]
        );
        // A large host: 4097 services is a list, not damage and not empty.
        let large: String = (0..4097)
            .map(|index| format!("Id=u{index}.service\nMainPID={}\n\n", index + 10))
            .collect();
        assert_eq!(parse_units(large.as_bytes()).unwrap().len(), 4097);
        let past: String = (0..=MAX_UNITS)
            .map(|index| format!("Id=u{index}.service\nMainPID=0\n\n"))
            .collect();
        assert_eq!(
            parse_units(past.as_bytes()).unwrap_err().reason,
            "units-unproved"
        );
        for text in [
            "Id=a.service\nMainPID=4242x\n",
            "Id=a.service\n",
            "MainPID=4242\n",
            "Id=a.service\nId=b.service\nMainPID=1\n",
            "Id=a.service\nMainPID=1\nMainPID=2\n",
            "Id=a.service\nFuture=1\nFuture=2\nMainPID=1\n",
            "Id=a.service\nMainPID=1\n\nId=a.service\nMainPID=2\n",
            "Id=a.service\nMainPID=1\n\nId=b.service\nMainPID=1\n",
            "garbage\n",
            "Id=a.service\ngarbage line\nMainPID=1\n",
            "Id=a.service\nMainPID=-4242\n",
            "Id=a.service\nMainPID=2147483648\n",
            "Id=a.service\nMainPID=99999999999999999999\n",
            "Id=a.service\nMainPID=04242\n",
            "Id=a.timer\nMainPID=1\n",
            "Id=--now.service\nMainPID=1\n",
            "Id=.service\nMainPID=1\n",
            "Id=a.service\nMainPID=1",
            "Id=a.service\r\nMainPID=1\r\n",
            "Id=a.service\u{2028}MainPID=1\n",
            "Id=a.service\u{2029}MainPID=1\n",
            "Id=a.service\nMainPID=1\u{2028}Future=x\n",
            "Id=a.service\nMainPID=1\u{2029}Future=x\n",
            "Id =a.service\nMainPID=1\n",
            "=a.service\nMainPID=1\n",
            "\n",
            "\n\n",
            "\nId=a.service\nMainPID=1\n",
            "Id=a.service\nMainPID=1\n\n\nId=b.service\nMainPID=2\n",
        ] {
            let error = parse_units(text.as_bytes()).unwrap_err();
            assert_eq!(error.reason, "units-unproved", "{text:?}");
            assert!(
                !error.detail.contains("a.service"),
                "no raw output: {}",
                error.detail
            );
        }
        assert_eq!(
            parse_units(&[0xff, b'\n']).unwrap_err().reason,
            "units-unproved"
        );
    }

    fn fake_systemctl(dir: &Path, body: &str) -> PathBuf {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = dir.join(format!("systemctl-{}", NEXT.fetch_add(1, Ordering::SeqCst)));
        fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn unit_query_is_bounded_and_a_failure_is_never_empty() {
        let dir = Dir::new();
        let view = |body: &str| {
            RealUnitView::with_timeout(fake_systemctl(dir.path(), body), Duration::from_millis(200))
        };
        assert_eq!(
            view("printf 'Id=a.service\\nMainPID=4242\\n'")
                .units()
                .unwrap(),
            [unit("a.service", 4242)]
        );
        let missing =
            RealUnitView::with_timeout(dir.path().join("no-systemctl"), Duration::from_millis(200));
        assert_eq!(missing.units().unwrap_err().reason, "units-unproved");
        for body in [
            "printf 'SENTINEL bus down\\n' >&2; exit 1",
            "kill -TERM $$",
            "printf '\\377\\n'",
            "printf 'Id=a.service\\nMainPID=4242x\\n'",
            "head -c 8388609 /dev/zero | tr '\\0' x",
            "head -c 65537 /dev/zero | tr '\\0' x >&2",
        ] {
            let error = view(body).units().unwrap_err();
            assert_eq!(error.reason, "units-unproved", "{body}");
            assert!(!error.detail.contains("SENTINEL"), "{}", error.detail);
        }
        // A hung manager and a descendant holding stdout both end at the
        // one deadline, in the child's own process group.
        for body in ["sleep 5", "sleep 5 & exit 0", "sleep 5 >&2 & exit 0"] {
            let started = std::time::Instant::now();
            let error = view(body).units().unwrap_err();
            assert_eq!(error.reason, "units-unproved", "{body}");
            assert!(
                started.elapsed() < Duration::from_secs(3),
                "{body} {:?}",
                started.elapsed()
            );
        }
    }

    #[test]
    fn log_opens_before_the_signal_and_a_late_failure_says_so() {
        for shape in ["directory", "fifo", "link", "hard-link", "sealed"] {
            let (dir, registry) = temp_registry();
            let root = root_of(&registry);
            let log = registry.join(LOG_NAME);
            let victim = dir.path().join("victim");
            fs::write(&victim, "keep\n").unwrap();
            match shape {
                "directory" => fs::create_dir(&log).unwrap(),
                "fifo" => fifo(&log),
                "link" => std::os::unix::fs::symlink(&victim, &log).unwrap(),
                "hard-link" => fs::hard_link(&victim, &log).unwrap(),
                _ => {
                    fs::write(&log, "").unwrap();
                    fs::set_permissions(&log, fs::Permissions::from_mode(0o400)).unwrap();
                }
            }
            // SAFETY: geteuid takes no arguments and cannot fail.
            if shape == "sealed" && unsafe { libc::geteuid() } == 0 {
                continue;
            }
            let proc = FakeProc::one(process(4242, &["sleep", "60"], 111, Some(&root)));
            let killer = FakeKiller::default();
            let error =
                run(&registry, &proc, Vec::new(), &killer, 4242, "sleep", 111).expect_err(shape);
            assert_eq!(error.reason, "log-unproved", "{shape}");
            assert!(killer.sent().is_empty(), "{shape} sent a signal");
            assert_eq!(fs::read_to_string(&victim).unwrap(), "keep\n", "{shape}");
        }
        // A read-only registry, as a slot box binds it.
        // SAFETY: geteuid takes no arguments and cannot fail.
        if unsafe { libc::geteuid() } != 0 {
            let (_dir, registry) = temp_registry();
            let root = root_of(&registry);
            fs::set_permissions(&registry, fs::Permissions::from_mode(0o555)).unwrap();
            let proc = FakeProc::one(process(4242, &["sleep", "60"], 111, Some(&root)));
            let killer = FakeKiller::default();
            let error = run(&registry, &proc, Vec::new(), &killer, 4242, "sleep", 111)
                .expect_err("read-only");
            fs::set_permissions(&registry, fs::Permissions::from_mode(0o755)).unwrap();
            assert_eq!(error.reason, "log-unproved");
            assert!(killer.sent().is_empty());
        }
        // A torn public log: the torn line ends first, the file tightens.
        let (_dir, registry) = temp_registry();
        let root = root_of(&registry);
        let log = registry.join(LOG_NAME);
        fs::write(&log, "{\"torn\":").unwrap();
        fs::set_permissions(&log, fs::Permissions::from_mode(0o644)).unwrap();
        let before = process(4242, &["sleep", "60"], 111, Some(&root));
        let mut after = before.clone();
        after.cwd = Some("/elsewhere".into());
        let proc = FakeProc::sequence(vec![before.clone(), before.clone(), after]);
        let killer = FakeKiller::default();
        assert_eq!(
            run(&registry, &proc, Vec::new(), &killer, 4242, "sleep", 111)
                .unwrap_err()
                .reason,
            "changed-before-signal"
        );
        assert_eq!(
            fs::read_to_string(&log).unwrap(),
            "{\"torn\":",
            "a refusal writes nothing"
        );
        let killer = FakeKiller::default();
        run(
            &registry,
            &FakeProc::one(before),
            Vec::new(),
            &killer,
            4242,
            "sleep",
            111,
        )
        .expect("torn log");
        let text = fs::read_to_string(&log).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines[0], "{\"torn\":");
        assert_eq!(
            serde_json::from_str::<Value>(lines[1]).unwrap()["pid"],
            4242
        );
        assert_eq!(
            fs::metadata(&log).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    #[test]
    fn log_writes_in_full_late_failure_and_lock() {
        struct Short(Vec<u8>);
        impl Write for Short {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                self.0.extend_from_slice(&bytes[..1.min(bytes.len())]);
                Ok(1.min(bytes.len()))
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let mut short = Short(Vec::new());
        write_prepared(&mut short, b"one whole line\n").unwrap();
        assert_eq!(short.0, b"one whole line\n");

        let (_dir, registry) = temp_registry();
        let root = root_of(&registry);
        let proc = FakeProc::one(process(4242, &["sleep", "60"], 111, Some(&root)));
        let killer = FakeKiller::default();
        let error = guarded_kill_syncing(
            &request(&registry, 4242, "sleep", 111),
            &proc,
            &FakeUnits::new(Vec::new()),
            &killer,
            &|_file, _directory| Err(io::Error::new(io::ErrorKind::StorageFull, "full")),
        )
        .expect_err("sync");
        assert_eq!(error.reason, "log-failed");
        assert!(
            error.detail.contains("the signal was sent"),
            "{}",
            error.detail
        );
        assert_eq!(killer.sent().len(), 1);

        // A second writer waits for the lock and signals nothing meanwhile.
        let (_dir, registry) = temp_registry();
        let root = root_of(&registry);
        let log = registry.join(LOG_NAME);
        fs::write(&log, "").unwrap();
        let holder = OpenOptions::new()
            .read(true)
            .append(true)
            .open(&log)
            .unwrap();
        FlockExt::lock_exclusive(&holder).unwrap();
        let killer = Arc::new(FakeKiller::default());
        let thread_killer = Arc::clone(&killer);
        let thread_registry = registry.clone();
        let handle = std::thread::spawn(move || {
            let proc = FakeProc::one(process(4242, &["sleep", "60"], 111, Some(&root)));
            run(
                &thread_registry,
                &proc,
                Vec::new(),
                &thread_killer,
                4242,
                "sleep",
                111,
            )
        });
        std::thread::sleep(Duration::from_millis(200));
        assert!(
            killer.sent().is_empty(),
            "signalled under another writer's lock"
        );
        assert!(!handle.is_finished());
        FlockExt::unlock(&holder).unwrap();
        drop(holder);
        handle.join().unwrap().expect("after the lock");
        assert_eq!(killer.sent().len(), 1);
        assert_eq!(fs::read_to_string(&log).unwrap().lines().count(), 1);
    }

    fn proc_fixture(root: &Path, pid: u64, tgid: u64, state: char, cmdline: &[u8]) -> PathBuf {
        let base = root.join(pid.to_string());
        fs::create_dir_all(&base).unwrap();
        fs::write(
            base.join("stat"),
            format!("{pid} (sleep) {state} {} 111\n", vec!["1"; 18].join(" ")),
        )
        .unwrap();
        fs::write(
            base.join("status"),
            format!("Name:\tsleep\nTgid:\t{tgid}\nPid:\t{pid}\n"),
        )
        .unwrap();
        fs::write(base.join("cmdline"), cmdline).unwrap();
        fs::write(base.join("cgroup"), "0::/team.scope\n").unwrap();
        std::os::unix::fs::symlink(root, base.join("cwd")).unwrap();
        std::os::unix::fs::symlink("/usr/bin/sleep", base.join("exe")).unwrap();
        base
    }

    #[test]
    fn real_proc_snapshot_proves_its_facts() {
        let dir = Dir::new();
        let view = RealProcView::new(dir.path().to_path_buf());
        assert!(view.process(4242).unwrap().is_none());
        let base = proc_fixture(dir.path(), 4243, 4243, 'S', b"sleep\x00\x0060\x00");
        let first = view.process(4243).unwrap().unwrap();
        assert_eq!(first.tgid, 4243);
        assert_eq!(first.argv, ["sleep", "60"], "the lossy argv stands");
        assert_eq!(first.executable.as_deref(), Some("/usr/bin/sleep"));
        fs::write(base.join("cmdline"), b"sleep\x0060\x00").unwrap();
        let plain = view.process(4243).unwrap().unwrap();
        assert_eq!(plain.argv, first.argv);
        assert_ne!(plain.raw_cmdline_sha256, first.raw_cmdline_sha256);
        // Non-UTF-8 cgroup bytes are a lossy view plus their digest.
        fs::write(base.join("cgroup"), b"0::/\xff.scope\n").unwrap();
        let lossy = view.process(4243).unwrap().unwrap();
        assert!(lossy.cgroup_lossy);
        fs::write(base.join("cgroup"), "0::/team.scope\n").unwrap();
        // A regular file where a link belongs is unreadable, not absent;
        // a missing executable is absent.
        fs::remove_file(base.join("cwd")).unwrap();
        fs::write(base.join("cwd"), "x").unwrap();
        fs::remove_file(base.join("exe")).unwrap();
        let info = view.process(4243).unwrap().unwrap();
        assert!(info.cwd_unreadable && info.cwd.is_none());
        assert!(!info.executable_unreadable && info.executable.is_none());
        // A long command line whole, at the cap, and refused past it.
        let base = proc_fixture(dir.path(), 4245, 4245, 'S', &vec![b'a'; 300_000]);
        assert_eq!(view.process(4245).unwrap().unwrap().argv[0].len(), 300_000);
        fs::write(base.join("cmdline"), vec![b'a'; MAX_CMDLINE_BYTES]).unwrap();
        assert!(view.process(4245).unwrap().is_some());
        fs::write(base.join("cmdline"), vec![b'a'; MAX_CMDLINE_BYTES + 1]).unwrap();
        assert_eq!(view.process(4245).unwrap_err().reason, "cmdline-unproved");
        fs::remove_file(base.join("cmdline")).unwrap();
        fs::create_dir(base.join("cmdline")).unwrap();
        assert_eq!(view.process(4245).unwrap_err().reason, "cmdline-unproved");
        fs::remove_file(base.join("status")).unwrap();
        assert_eq!(view.process(4245).unwrap_err().reason, "process-unproved");
        // A vertical tab is not status whitespace in either edition.
        let base = proc_fixture(dir.path(), 4246, 4246, 'S', b"sleep\x00");
        fs::write(
            base.join("status"),
            b"Name:\tsleep\nTgid:\x0b4246\nPid:\t4246\n",
        )
        .unwrap();
        assert_eq!(view.process(4246).unwrap_err().reason, "process-unproved");
        // A thread and a dead process refuse by name before the command
        // line and every fact after it. The real snapshot is where that
        // order has to hold: a fake snapshot in evaluate cannot prove it.
        // A dead thread is still a thread, as evaluate has it, and a dead
        // process whose status is damaged is still dead, from its stat.
        for (index, (thread, state, damage, reason)) in [
            (true, 'S', "past-cap", "not-a-process"),
            (true, 'S', "unreadable", "not-a-process"),
            (true, 'S', "cgroup", "not-a-process"),
            (true, 'Z', "unreadable", "not-a-process"),
            (false, 'Z', "past-cap", "dead-process"),
            (false, 'Z', "unreadable", "dead-process"),
            (false, 'Z', "cgroup", "dead-process"),
            (false, 'Z', "status", "dead-process"),
            (false, 'X', "unreadable", "dead-process"),
            (false, 'x', "unreadable", "dead-process"),
        ]
        .iter()
        .enumerate()
        {
            let pid = 4300 + u64::try_from(index).unwrap();
            let base = proc_fixture(
                dir.path(),
                pid,
                if *thread { pid - 1 } else { pid },
                *state,
                b"sleep\x00",
            );
            match *damage {
                "past-cap" => {
                    fs::write(base.join("cmdline"), vec![b'a'; MAX_CMDLINE_BYTES + 1]).unwrap();
                }
                "unreadable" => {
                    fs::remove_file(base.join("cmdline")).unwrap();
                    fs::create_dir(base.join("cmdline")).unwrap();
                }
                "cgroup" => {
                    fs::remove_file(base.join("cgroup")).unwrap();
                    fs::create_dir(base.join("cgroup")).unwrap();
                }
                _ => fs::remove_file(base.join("status")).unwrap(),
            }
            assert_eq!(
                view.process(pid).unwrap_err().reason,
                *reason,
                "{thread} {state} {damage}"
            );
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn real_namespace_is_proved_from_nspid() {
        let dir = Dir::new();
        let view = RealProcView::new(dir.path().to_path_buf());
        assert_eq!(
            view.host_pid_namespace().unwrap_err().reason,
            "pid-namespace"
        );
        fs::create_dir_all(dir.path().join("self")).unwrap();
        let status = dir.path().join("self/status");
        for (text, host) in [
            ("Name:\tx\nNSpid:\t4242\n", true),
            ("NSpid:\t4242\t7\n", false),
            ("Pid:\t7\n", false),
            ("NSpid:\t0\n", false),
            ("NSpid:\t7\nNSpid:\t7\n", false),
        ] {
            fs::write(&status, text).unwrap();
            assert_eq!(view.host_pid_namespace().is_ok(), host, "{text:?}");
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_refused_pidfd_never_falls_back_to_the_number() {
        use std::io::BufRead;
        // This test's own threaded child, and no other real process.
        let mut child = Command::new("python3")
            .args([
                "-c",
                "import os,threading,time; t=threading.Thread(target=time.sleep,args=(30,),daemon=True); t.start(); print(os.getpid(),t.native_id,flush=True); time.sleep(30)",
            ])
            .stdout(Stdio::piped())
            .spawn()
            .expect("own child");
        let mut line = String::new();
        std::io::BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        // The printed leader, because a Python launcher may fork first.
        let ids: Vec<u64> = line
            .split_whitespace()
            .map(|item| item.parse().expect("ids"))
            .collect();
        let (leader, tid) = (ids[0], ids[1]);
        let view = RealProcView::default();
        assert_ne!(tid, leader);
        let error = view.process(tid).unwrap_err();
        assert_eq!(error.reason, "not-a-process");
        assert!(
            error.detail.contains(&format!("thread of pid {leader}")),
            "{}",
            error.detail
        );
        // Directly at the killer, past the guard: pidfd_open refuses a
        // thread, and the bare number would reach the whole child.
        let mut thread = view.process(leader).unwrap().expect("leader is readable");
        thread.pid = tid;
        thread.tgid = leader;
        let error = RealKiller
            .send(tid, libc::SIGTERM, &view, &thread)
            .expect_err("pidfd refusal");
        assert_eq!(error.reason, "signal-failed");
        assert!(error.detail.contains("pidfd"), "{}", error.detail);
        assert!(
            view.process(leader).unwrap().is_some(),
            "the child still runs"
        );
        let gone = process(2_147_483_647, &["sleep"], 111, None);
        assert_eq!(
            RealKiller
                .send(gone.pid, libc::SIGTERM, &view, &gone)
                .unwrap_err()
                .reason,
            "signal-failed"
        );
        // SAFETY: this test's own child, printed by itself just above.
        unsafe {
            libc::kill(libc::pid_t::try_from(leader).unwrap(), libc::SIGKILL);
        }
        let _ = child.kill();
        child.wait().unwrap();
    }

    #[test]
    fn refusal_report_and_log_never_carry_the_command_line() {
        // #2290: a wrong pid must not print another process's argv, and
        // the expectation is not echoed either; a performed kill records
        // comm plus a digest of the verified argv, never the argv.
        let (_dir, registry) = temp_registry();
        let root = root_of(&registry);
        let target = process(4242, &["sleep", "SENTINEL-private"], 111, Some(&root));
        let killer = FakeKiller::default();
        let error = run(
            &registry,
            &FakeProc::one(target.clone()),
            Vec::new(),
            &killer,
            4242,
            "SENTINEL-expected",
            111,
        )
        .expect_err("mismatch");
        assert_eq!(error.reason, "cmdline-mismatch");
        assert_eq!(
            error.detail,
            "pid 4242 (sleep) does not contain the expected command-line text"
        );
        assert!(!registry.join(LOG_NAME).exists(), "a refusal logs nothing");
        let mut nameless = target.clone();
        nameless.pid = 4243;
        nameless.tgid = 4243;
        nameless.comm.clear();
        let error = run(
            &registry,
            &FakeProc::one(nameless),
            Vec::new(),
            &killer,
            4243,
            "SENTINEL-x",
            111,
        )
        .expect_err("mismatch");
        assert_eq!(
            error.detail,
            "pid 4243 does not contain the expected command-line text"
        );
        // The v2 digest fixture both editions pin.
        let target = process(
            4242,
            &["sleep", "SENTINEL-private-argument"],
            111,
            Some(&root),
        );
        let report = run(
            &registry,
            &FakeProc::one(target),
            Vec::new(),
            &killer,
            4242,
            "sleep",
            111,
        )
        .expect("owned");
        assert_eq!(
            report.cmdline_sha256,
            "6f4ed57472ade184efc0e49063419281f0abcf1c3bab7f7d8e9749533b7a23ed"
        );
        assert!(!format!("{report:?}").contains("SENTINEL"));
        let log = fs::read_to_string(registry.join(LOG_NAME)).unwrap();
        assert!(!log.contains("SENTINEL"), "{log}");
        let record: Value = serde_json::from_str(log.trim()).unwrap();
        assert_eq!(record["schema"], "agentctl-kill-pid/v2");
        assert_eq!(record["cwd"], root);
        assert!(record.get("cmdline").is_none(), "{record}");
        let argv = |items: &[&str]| items.iter().map(|i| (*i).to_owned()).collect::<Vec<_>>();
        assert_ne!(
            cmdline_sha256(&argv(&["a b", "c"])),
            cmdline_sha256(&argv(&["a", "b c"]))
        );
    }
}
