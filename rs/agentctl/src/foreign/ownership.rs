//! Generation-safe ownership identity types.
//!
//! A process number names a process only until that process is reaped,
//! so every recorded identity is the triple `(boot_id, pid, start ticks)`.
//!
//! This module covers record types and read/validate: [`ProcessIdentity`],
//! [`HarnessRecord`], [`parse_harness_record`], and [`HarnessRecord::document`],
//! plus the kernel evidence those records are checked against:
//! [`current_boot_id`], [`read_stat`], and [`scan_processes`], pidfd
//! pinning ([`pin`], [`PinnedProcess`], [`stop_process`]), and harness-tree
//! cleanup ([`kill_harness_tree`], cgroup v2 helpers, [`tree_alive`]).
//! Spawning an owned harness lives elsewhere.

use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::io::{Read as _, Write as _};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _, PermissionsExt as _};
use std::os::unix::process::CommandExt as _;
use std::path::{Component, Path, PathBuf};
use std::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use super::procstat::{parse_process_stat, ProcessStat};

/// Env var carrying a turn's harness generation into the harness process.
pub const GENERATION_ENV: &str = "AGENTCTL_HARNESS_GENERATION";
/// Schema tag written into `active-harness.json`.
pub const HARNESS_SCHEMA: &str = "agentctl-headless-harness/v1";
/// Schema tag written into `runner-identity.json`.
pub const RUNNER_SCHEMA: &str = "agentctl-headless-runner/v1";
/// Directory-name prefix for per-turn cgroup v2 containment.
pub const CGROUP_PREFIX: &str = "agentctl-harness-";
/// Env var selecting per-turn cgroup containment (`off`, `auto`, `require`).
pub const CGROUP_MODE_ENV: &str = "AGENTCTL_HEADLESS_CGROUP";

const MAX_ENVIRON_BYTES: u64 = 16 * 1024 * 1024;

const MAX_PROCESS_ID: i64 = (1 << 31) - 1;

/// Structured operation error with a machine-stable code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForeignOwnershipError {
    /// Machine-stable error code (e.g. `harness_identity_unknown`).
    pub code: &'static str,
    /// Human-readable detail.
    pub message: String,
}

impl ForeignOwnershipError {
    fn harness_identity_unknown(detail: &str) -> Self {
        Self {
            code: "harness_identity_unknown",
            message: format!("malformed active harness identity: {detail}"),
        }
    }

    fn runner_identity_unknown(message: String) -> Self {
        Self {
            code: "runner_identity_unknown",
            message,
        }
    }

    fn new(code: &'static str, message: String) -> Self {
        Self { code, message }
    }
}

impl fmt::Display for ForeignOwnershipError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for ForeignOwnershipError {}

/// How one turn's harness tree is contained.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Containment {
    /// Tracked by process/session proofs only.
    Process,
    /// Tracked by a per-turn cgroup v2 directory.
    Cgroup,
    /// Written before boot identities and generations existed.
    Legacy,
}

impl Containment {
    fn as_str(self) -> &'static str {
        match self {
            Containment::Process => "process",
            Containment::Cgroup => "cgroup",
            Containment::Legacy => "legacy",
        }
    }
}

/// A process number bound to its kernel start ticks and, when known, its boot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessIdentity {
    /// OS process id.
    pub pid: i64,
    /// `/proc/<pid>/stat` starttime as recorded, when known.
    pub started_at: Option<String>,
    /// Boot UUID the process was recorded under, when known.
    pub boot_id: Option<String>,
}

impl ProcessIdentity {
    /// Build an identity from its recorded parts.
    pub fn new(pid: i64, started_at: Option<String>, boot_id: Option<String>) -> Self {
        Self {
            pid,
            started_at,
            boot_id,
        }
    }
}

/// The durable ownership of one turn's harness tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HarnessRecord {
    /// Identity of the runner process owning the turn.
    pub runner: ProcessIdentity,
    /// Identity of the harness leader process.
    pub leader: ProcessIdentity,
    /// Leader's process-group/session id, when recorded.
    pub process_group: Option<i64>,
    /// 32-hex turn generation, when recorded.
    pub generation: Option<String>,
    /// How the tree is contained.
    pub containment: Containment,
    /// Per-turn cgroup directory, for [`Containment::Cgroup`] only.
    pub cgroup: Option<PathBuf>,
}

impl HarnessRecord {
    /// True for a record written before boot identities and generations existed.
    pub fn legacy(&self) -> bool {
        self.containment == Containment::Legacy
    }

    /// Serialize, keeping the keys older readers understand.
    ///
    /// Serialize this record to its document form.
    pub fn document(&self, recorded_at: &str) -> serde_json::Value {
        let mut value = serde_json::json!({
            "schema": HARNESS_SCHEMA,
            "runner_pid": self.runner.pid,
            "runner_started_at": self.runner.started_at,
            "runner_boot_id": self.runner.boot_id,
            "pid": self.leader.pid,
            "started_at": self.leader.started_at,
            "boot_id": self.leader.boot_id,
            "process_group": self.process_group,
            "generation": self.generation,
            "containment": self.containment.as_str(),
            "recorded_at": recorded_at,
        });
        if let Some(cgroup) = &self.cgroup {
            value["cgroup"] = serde_json::Value::String(cgroup.to_string_lossy().into_owned());
        }
        value
    }
}

/// True for a canonical lower-case boot UUID.
pub fn valid_boot_id(value: &str) -> bool {
    // `[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}`
    let parts: Vec<&str> = value.split('-').collect();
    if parts.len() != 5 {
        return false;
    }
    let lens = [8usize, 4, 4, 4, 12];
    parts.iter().zip(lens.iter()).all(|(part, &len)| {
        part.len() == len
            && part
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    })
}

/// True for a 32-char lowercase hex generation token.
pub fn valid_generation(value: &str) -> bool {
    value.len() == 32
        && value
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

/// True for canonical start-ticks text: `0` or a 1–20 digit number without leading zeros.
pub fn valid_ticks(value: &str) -> bool {
    // `(?:0|[1-9][0-9]{0,19})`
    if value.is_empty() || value.len() > 20 {
        return false;
    }
    if !value.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    value.len() == 1 || !value.starts_with('0')
}

/// The procfs root the kernel-evidence readers use by default.
const PROC: &str = "/proc";
/// A boot identity file longer than this is malformed evidence.
const MAX_BOOT_ID_BYTES: usize = 128;

/// Return the canonical Linux boot UUID, refusing unreadable evidence.
pub fn current_boot_id() -> Result<String, ForeignOwnershipError> {
    current_boot_id_at(Path::new(PROC))
}

/// [`current_boot_id`] against an explicit procfs root (for tests).
pub fn current_boot_id_at(proc_root: &Path) -> Result<String, ForeignOwnershipError> {
    let path = proc_root.join("sys/kernel/random/boot_id");
    // Read at most one byte past the limit: anything longer is malformed.
    let mut raw = Vec::new();
    let read = std::fs::File::open(&path).and_then(|file| {
        file.take((MAX_BOOT_ID_BYTES + 1) as u64)
            .read_to_end(&mut raw)
    });
    if let Err(error) = read {
        return Err(ForeignOwnershipError::runner_identity_unknown(format!(
            "cannot read the Linux boot identity: {error}"
        )));
    }
    let value = String::from_utf8_lossy(&raw).trim().to_owned();
    if raw.is_empty() || raw.len() > MAX_BOOT_ID_BYTES || !valid_boot_id(&value) {
        return Err(ForeignOwnershipError::runner_identity_unknown(
            "the Linux boot identity is malformed".to_owned(),
        ));
    }
    Ok(value)
}

/// Return one process's identity fields, or `None` only for positive
/// disappearance. Unreadable or malformed procfs evidence is not a death
/// certificate and must not authorize later process signalling.
pub fn read_stat(pid: i64) -> Result<Option<ProcessStat>, ForeignOwnershipError> {
    read_stat_at(Path::new(PROC), pid)
}

/// [`read_stat`] against an explicit procfs root (for tests).
pub fn read_stat_at(
    proc_root: &Path,
    pid: i64,
) -> Result<Option<ProcessStat>, ForeignOwnershipError> {
    let path = proc_root.join(pid.to_string()).join("stat");
    read_stat_with(pid, &mut || std::fs::read(&path))
}

/// Read one process's identity fields through `read`, or `None` when the
/// process is gone: its record cannot be opened (ENOENT/ESRCH), reads back
/// empty, or vanishes on the re-read a torn record gets. A record that stays
/// readable and malformed belongs to a live process and refuses (#1495).
fn read_stat_with(
    pid: i64,
    read: &mut dyn FnMut() -> std::io::Result<Vec<u8>>,
) -> Result<Option<ProcessStat>, ForeignOwnershipError> {
    let mut attempt = 0;
    loop {
        attempt += 1;
        let raw = match read() {
            Ok(raw) => raw,
            Err(error)
                if error.kind() == std::io::ErrorKind::NotFound
                    || error.raw_os_error() == Some(libc::ESRCH) =>
            {
                return Ok(None);
            }
            Err(error) => {
                return Err(ForeignOwnershipError::runner_identity_unknown(format!(
                    "cannot read runner process {pid} identity: {error}"
                )));
            }
        };
        if raw.is_empty() {
            return Ok(None);
        }
        match parse_process_stat(&raw) {
            Some(parsed) if parsed.pid == pid => return Ok(Some(parsed)),
            _ if attempt < 10 => {
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            _ => {
                // One last read separates a record that vanished mid-exit
                // from a stable malformed record of a live process.
                return match read() {
                    Ok(raw) if !raw.is_empty() => match parse_process_stat(&raw) {
                        Some(parsed) if parsed.pid == pid => Ok(Some(parsed)),
                        _ => Err(ForeignOwnershipError::runner_identity_unknown(format!(
                            "cannot parse runner process {pid} identity"
                        ))),
                    },
                    Ok(_) => Ok(None),
                    Err(error)
                        if error.kind() == std::io::ErrorKind::NotFound
                            || error.raw_os_error() == Some(libc::ESRCH) =>
                    {
                        Ok(None)
                    }
                    Err(error) => Err(ForeignOwnershipError::runner_identity_unknown(format!(
                        "cannot read runner process {pid} identity: {error}"
                    ))),
                };
            }
        }
    }
}

fn quiet_stat_at(proc_root: &Path, pid: i64) -> Option<ProcessStat> {
    read_stat_at(proc_root, pid).ok().flatten()
}

/// The thread-group id procfs reports for `pid`; `None` when unreadable.
///
/// A non-leader thread's `/proc/<pid>` entry names the thread itself, so
/// its status `Tgid` differs from `pid`; a leader's equals it.
fn read_tgid_at(proc_root: &Path, pid: i64) -> Option<i64> {
    let text = std::fs::read_to_string(proc_root.join(pid.to_string()).join("status")).ok()?;
    for line in text.lines() {
        if let Some(value) = line.strip_prefix("Tgid:") {
            return value.trim().parse().ok();
        }
    }
    None
}

/// List every process procfs shows; vanished or unreadable ones are skipped.
pub fn scan_processes() -> Result<Vec<ProcessStat>, ForeignOwnershipError> {
    scan_processes_at(Path::new(PROC))
}

/// [`scan_processes`] against an explicit procfs root (for tests).
pub fn scan_processes_at(proc_root: &Path) -> Result<Vec<ProcessStat>, ForeignOwnershipError> {
    let entries = std::fs::read_dir(proc_root).map_err(|error| {
        ForeignOwnershipError::runner_identity_unknown(format!(
            "cannot list {}: {error}",
            proc_root.display()
        ))
    })?;
    let mut found = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if name.is_empty() || !name.bytes().all(|byte| byte.is_ascii_digit()) {
            continue;
        }
        let Ok(pid) = name.parse::<i64>() else {
            continue;
        };
        if let Some(parsed) = quiet_stat_at(proc_root, pid) {
            found.push(parsed);
        }
    }
    Ok(found)
}

fn same_user_at(proc_root: &Path, pid: i64) -> bool {
    std::fs::metadata(proc_root.join(pid.to_string()))
        .map(|metadata| metadata.uid() == unsafe { libc::getuid() })
        .unwrap_or(false)
}

/// True when the process's initial environment carries this turn's generation.
pub fn carries_generation(pid: i64, generation: &str) -> bool {
    carries_generation_at(Path::new(PROC), pid, generation)
}

/// [`carries_generation`] against an explicit procfs root (for tests).
pub fn carries_generation_at(proc_root: &Path, pid: i64, generation: &str) -> bool {
    let needle = format!("{GENERATION_ENV}={generation}").into_bytes();
    let Ok(stream) = std::fs::File::open(proc_root.join(pid.to_string()).join("environ")) else {
        return false;
    };
    let mut data = Vec::new();
    if stream
        .take(MAX_ENVIRON_BYTES)
        .read_to_end(&mut data)
        .is_err()
    {
        return false;
    }
    data.split(|byte| *byte == 0).any(|entry| entry == needle)
}

/// Process states that are positive death certificates (`_DEAD_STATES`).
const DEAD_STATES: [&str; 3] = ["Z", "X", "x"];

/// True when this host provides `pidfd_open` and `pidfd_send_signal`.
#[cfg(target_os = "linux")]
pub fn pidfds_supported() -> bool {
    open_pidfd(std::process::id() as i64)
        .map(|descriptor| descriptor.is_some())
        .unwrap_or(false)
}

/// True when this host provides `pidfd_open` and `pidfd_send_signal`.
#[cfg(not(target_os = "linux"))]
pub fn pidfds_supported() -> bool {
    false
}

/// Open a pidfd; `None` when the number names no process. A non-leader
/// thread's number is refused (`EINVAL` on older kernels, `ENOENT` on
/// Linux 7.1) and stays an error here; callers decide what that proves.
#[cfg(target_os = "linux")]
fn open_pidfd(pid: i64) -> std::io::Result<Option<OwnedFd>> {
    for _attempt in 0..4 {
        // SAFETY: pidfd_open takes scalar arguments and returns a fresh descriptor.
        let descriptor = unsafe { libc::syscall(libc::SYS_pidfd_open, pid as libc::pid_t, 0_u32) };
        if descriptor >= 0 {
            let descriptor = i32::try_from(descriptor).map_err(|_| {
                std::io::Error::other("pidfd_open returned an out-of-range descriptor")
            })?;
            // SAFETY: the successful syscall returned a fresh descriptor owned here.
            return Ok(Some(unsafe { OwnedFd::from_raw_fd(descriptor) }));
        }
        let error = std::io::Error::last_os_error();
        if error.raw_os_error() == Some(libc::ESRCH) {
            return Ok(None);
        }
        if error.kind() != std::io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::Interrupted,
        "pidfd_open was interrupted repeatedly",
    ))
}

#[cfg(not(target_os = "linux"))]
fn open_pidfd(_pid: i64) -> std::io::Result<Option<OwnedFd>> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "pidfds are Linux-only",
    ))
}

/// Poll one descriptor for readability; `None` waits without bound.
fn fd_readable(descriptor: &OwnedFd, timeout: Option<Duration>) -> bool {
    let deadline = timeout.map(|timeout| Instant::now() + timeout);
    loop {
        let millis = match deadline {
            None => -1,
            Some(deadline) => {
                let remaining = deadline.saturating_duration_since(Instant::now());
                // Round up so a sub-millisecond remainder still waits out
                // the deadline instead of polling with a zero timeout.
                let ceil_millis = remaining.as_nanos().div_ceil(1_000_000);
                i32::try_from(ceil_millis).unwrap_or(i32::MAX)
            }
        };
        let mut poll = libc::pollfd {
            fd: descriptor.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one initialized pollfd, retained for the call.
        let result = unsafe { libc::poll(&raw mut poll, 1, millis) };
        if result > 0 {
            return poll.revents != 0;
        }
        if result == 0 {
            if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                return false;
            }
            continue;
        }
        if std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
            return false;
        }
        if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            return false;
        }
    }
}

/// One exact process generation held by a pidfd.
#[derive(Debug)]
pub struct PinnedProcess {
    pid: i64,
    starttime: u64,
    descriptor: OwnedFd,
}

impl PinnedProcess {
    /// The pinned process number.
    pub fn pid(&self) -> i64 {
        self.pid
    }

    /// The kernel start ticks proved when the process was pinned.
    pub fn starttime(&self) -> u64 {
        self.starttime
    }

    /// The open pidfd.
    pub fn descriptor(&self) -> &OwnedFd {
        &self.descriptor
    }

    /// Duplicate this pin (a second pidfd for the same exact process), for a
    /// watchdog thread that must signal while another thread waits.
    pub fn try_clone(&self) -> std::io::Result<Self> {
        Ok(Self {
            pid: self.pid,
            starttime: self.starttime,
            descriptor: self.descriptor.try_clone()?,
        })
    }

    /// True once the process has exited (it may still await its parent's reap).
    pub fn exited(&self) -> bool {
        fd_readable(&self.descriptor, Some(Duration::ZERO))
    }

    /// Wait up to `timeout` (`None`: without bound) for exit; true when it exited.
    pub fn wait(&self, timeout: Option<Duration>) -> bool {
        fd_readable(&self.descriptor, timeout)
    }

    /// Signal exactly this process; false when it has exited or refuses the
    /// signal. A refusal must not abort a cleanup halfway; the member is
    /// then reported as remaining.
    #[cfg(target_os = "linux")]
    pub fn send(&self, signum: i32) -> bool {
        // SAFETY: the pidfd addresses a stable process identity; null siginfo
        // is the documented ordinary signal form.
        let result = unsafe {
            libc::syscall(
                libc::SYS_pidfd_send_signal,
                self.descriptor.as_raw_fd(),
                signum,
                std::ptr::null::<libc::siginfo_t>(),
                0_u32,
            )
        };
        result >= 0
    }

    /// Signal exactly this process; pidfds are Linux-only.
    #[cfg(not(target_os = "linux"))]
    pub fn send(&self, _signum: i32) -> bool {
        false
    }

    /// Release the pidfd.
    pub fn close(self) {}
}

/// An unreaped direct child of this process, for hosts without pidfds.
///
/// Only this process can reap its child, so while `reaped` reports false the
/// number still names the same process and a numeric signal is exact.
pub struct ChildHandle {
    pid: i64,
    starttime: u64,
    reaped: std::sync::Arc<dyn Fn() -> bool + Send + Sync>,
}

impl Clone for ChildHandle {
    fn clone(&self) -> Self {
        Self {
            pid: self.pid,
            starttime: self.starttime,
            reaped: std::sync::Arc::clone(&self.reaped),
        }
    }
}

impl fmt::Debug for ChildHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ChildHandle")
            .field("pid", &self.pid)
            .field("starttime", &self.starttime)
            .finish_non_exhaustive()
    }
}

impl ChildHandle {
    /// Hold one unreaped child; `reaped` reports when its owner reaped it.
    pub fn new(
        pid: i64,
        starttime: u64,
        reaped: impl Fn() -> bool + Send + Sync + 'static,
    ) -> Self {
        Self {
            pid,
            starttime,
            reaped: std::sync::Arc::new(reaped),
        }
    }

    /// The held child's process number.
    pub fn pid(&self) -> i64 {
        self.pid
    }

    /// The kernel start ticks proved when the child was held.
    pub fn starttime(&self) -> u64 {
        self.starttime
    }

    /// True once the child has exited; never reaps it.
    pub fn exited(&self) -> bool {
        if (self.reaped)() {
            return true;
        }
        // SAFETY: waitid writes only into the zeroed siginfo owned by this frame.
        let mut information: libc::siginfo_t = unsafe { std::mem::zeroed() };
        let status = unsafe {
            libc::waitid(
                libc::P_PID,
                libc::id_t::try_from(self.pid).unwrap_or(0),
                &mut information,
                libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
            )
        };
        if status != 0 {
            // ECHILD: not our child (or already reaped elsewhere) means gone
            // for the parent-pinned contract, as Python's ChildProcessError.
            return std::io::Error::last_os_error().raw_os_error() == Some(libc::ECHILD);
        }
        // SAFETY: si_pid is valid for the SIGCHLD information waitid reports.
        (unsafe { information.si_pid() }) != 0
    }

    /// Poll for exit up to `timeout` (`None`: without bound) without reaping.
    pub fn wait(&self, timeout: Option<Duration>) -> bool {
        let deadline = timeout.map(|timeout| Instant::now() + timeout);
        while !self.exited() {
            if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                return false;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        true
    }

    /// Signal the child while it is provably unreaped.
    pub fn send(&self, signum: i32) -> bool {
        if self.exited() {
            return false;
        }
        // Parent-pinned: an unreaped child keeps its number.
        // SAFETY: kill takes only the checked child pid and signal number.
        (unsafe { libc::kill(self.pid as libc::pid_t, signum) }) >= 0
    }

    /// Nothing to release; present for symmetry with [`PinnedProcess`].
    pub fn close(self) {}
}

/// A held process generation: pidfd-pinned, or a runner's own unreaped child.
#[derive(Debug)]
pub enum ProcessHandle {
    /// Held by a pidfd.
    Pinned(PinnedProcess),
    /// Held as this process's unreaped child.
    Child(ChildHandle),
}

impl ProcessHandle {
    /// The held process number.
    pub fn pid(&self) -> i64 {
        match self {
            Self::Pinned(process) => process.pid(),
            Self::Child(child) => child.pid(),
        }
    }

    /// The kernel start ticks proved when the process was held.
    pub fn starttime(&self) -> u64 {
        match self {
            Self::Pinned(process) => process.starttime(),
            Self::Child(child) => child.starttime(),
        }
    }

    /// True once the held process has exited.
    pub fn exited(&self) -> bool {
        match self {
            Self::Pinned(process) => process.exited(),
            Self::Child(child) => child.exited(),
        }
    }

    /// Wait up to `timeout` (`None`: without bound) for exit.
    pub fn wait(&self, timeout: Option<Duration>) -> bool {
        match self {
            Self::Pinned(process) => process.wait(timeout),
            Self::Child(child) => child.wait(timeout),
        }
    }

    /// Signal exactly the held process; false on exit or refusal.
    pub fn send(&self, signum: i32) -> bool {
        match self {
            Self::Pinned(process) => process.send(signum),
            Self::Child(child) => child.send(signum),
        }
    }

    /// Release the handle.
    pub fn close(self) {
        match self {
            Self::Pinned(process) => process.close(),
            Self::Child(child) => child.close(),
        }
    }

    /// Duplicate this handle for a watchdog thread. The duplicate names the
    /// same exact process generation as the original.
    pub fn try_clone(&self) -> std::io::Result<Self> {
        match self {
            Self::Pinned(process) => Ok(Self::Pinned(process.try_clone()?)),
            Self::Child(child) => Ok(Self::Child(child.clone())),
        }
    }
}

/// Whether [`pin`] proved the recorded process alive, gone, or neither.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PinVerdict {
    /// The pidfd holds the recorded process (`ALIVE`).
    Alive,
    /// Positive death certificate (`GONE`).
    Gone,
    /// Neither proved; never authorizes a signal (`UNPROVEN`).
    Unproven,
}

/// Outcome of pinning one recorded identity.
#[derive(Debug)]
pub struct Pin {
    /// The pin verdict.
    pub verdict: PinVerdict,
    /// Why this verdict, for operator-facing errors.
    pub reason: String,
    /// The held process, for [`PinVerdict::Alive`] only.
    pub process: Option<PinnedProcess>,
}

fn gone(reason: String) -> Pin {
    Pin {
        verdict: PinVerdict::Gone,
        reason,
        process: None,
    }
}

fn unproven(reason: String) -> Pin {
    Pin {
        verdict: PinVerdict::Unproven,
        reason,
        process: None,
    }
}

/// Proof callback for a record without a boot identity (`legacy_proof`).
pub type LegacyProof<'a> = &'a dyn Fn(i64, &ProcessStat) -> bool;

/// Pin a recorded process, or prove it gone, or say why neither is possible.
///
/// [`PinVerdict::Gone`] is a positive death certificate: a different boot, no
/// such process, a newer process under the number, or an exited one.
/// [`PinVerdict::Unproven`] never authorizes a signal. A record without a boot
/// identity is pinned only when `legacy_proof` accepts the process.
pub fn pin(
    identity: &ProcessIdentity,
    legacy_proof: Option<LegacyProof<'_>>,
) -> Result<Pin, ForeignOwnershipError> {
    pin_at(Path::new(PROC), identity, legacy_proof)
}

/// [`pin`] against an explicit procfs root (for tests). The pidfd itself
/// always names the real process.
pub fn pin_at(
    proc_root: &Path,
    identity: &ProcessIdentity,
    legacy_proof: Option<LegacyProof<'_>>,
) -> Result<Pin, ForeignOwnershipError> {
    pin_impl(proc_root, identity, legacy_proof, &open_pidfd)
}

/// [`pin_at`] with an explicit pidfd opener (for tests, so the kernel's
/// refusal errno can be forced without depending on the host kernel).
fn pin_impl(
    proc_root: &Path,
    identity: &ProcessIdentity,
    legacy_proof: Option<LegacyProof<'_>>,
    open: &dyn Fn(i64) -> std::io::Result<Option<OwnedFd>>,
) -> Result<Pin, ForeignOwnershipError> {
    let pid = identity.pid;
    if !(2..=MAX_PROCESS_ID).contains(&pid) {
        return Ok(unproven(format!(
            "recorded pid {pid} is not a valid process number"
        )));
    }
    let boot = current_boot_id_at(proc_root)?;
    if let Some(recorded_boot) = &identity.boot_id {
        if !valid_boot_id(recorded_boot) {
            return Ok(unproven(format!(
                "pid {pid} has a malformed recorded boot identity"
            )));
        }
        if *recorded_boot != boot {
            if current_boot_id_at(proc_root)? == boot {
                return Ok(gone(format!(
                    "pid {pid} was recorded during an earlier boot"
                )));
            }
            return Ok(unproven(
                "the boot identity changed while it was read".to_owned(),
            ));
        }
    }
    if let Some(started_at) = &identity.started_at {
        if !valid_ticks(started_at) {
            return Ok(unproven(format!(
                "pid {pid} has an unreadable recorded start time '{started_at}'"
            )));
        }
    }
    if !pidfds_supported() {
        let current = read_stat_at(proc_root, pid)?;
        let mismatch = match (&current, &identity.started_at) {
            (None, _) => true,
            (Some(current), Some(started_at)) => current.starttime.to_string() != *started_at,
            (Some(_), None) => false,
        };
        if mismatch {
            return Ok(gone(format!(
                "pid {pid} no longer names the recorded process"
            )));
        }
        return Ok(unproven(
            "this host does not provide pidfds, so the process cannot be pinned".to_owned(),
        ));
    }
    let descriptor = match open(pid) {
        Ok(descriptor) => descriptor,
        Err(error)
            if error.raw_os_error() == Some(libc::EINVAL)
                || error.raw_os_error() == Some(libc::ENOENT) =>
        {
            // The number names no thread-group leader: a non-leader thread
            // bears it now, or nothing does. Neither errno alone is a death
            // certificate (EINVAL on older kernels, #1938; ENOENT on Linux
            // 7.1, #2027); procfs must positively show the recorded
            // generation is gone, and a live exact match stays unproven.
            let refused_enoent = error.raw_os_error() == Some(libc::ENOENT);
            let current = read_stat_at(proc_root, pid)?;
            let Some(current) = current else {
                if current_boot_id_at(proc_root)? == boot {
                    return Ok(gone(format!("pid {pid} has exited")));
                }
                return Ok(unproven(
                    "the boot identity changed while it was read".to_owned(),
                ));
            };
            if refused_enoent {
                // A task still in procfs is never proven dead by ENOENT alone.
                return Ok(unproven(format!(
                    "pid {pid} cannot be pinned: pidfd_open refused the number"
                )));
            }
            if read_tgid_at(proc_root, pid).is_some_and(|tgid| tgid != pid) {
                // A live non-leader thread bears the number now.
                return Ok(unproven(format!(
                    "pid {pid} cannot be pinned: pidfd_open refused the number"
                )));
            }
            let gone_proven = match &identity.started_at {
                Some(started_at) => {
                    current.starttime.to_string() != *started_at
                        || DEAD_STATES.contains(&current.state.as_str())
                }
                None => DEAD_STATES.contains(&current.state.as_str()),
            };
            if gone_proven {
                if current_boot_id_at(proc_root)? == boot {
                    return Ok(gone(format!("pid {pid} has exited")));
                }
                return Ok(unproven(
                    "the boot identity changed while it was read".to_owned(),
                ));
            }
            return Ok(unproven(format!(
                "pid {pid} cannot be pinned: pidfd_open refused the number"
            )));
        }
        Err(error) => {
            return Err(ForeignOwnershipError::runner_identity_unknown(format!(
                "cannot open a pidfd for pid {pid}: {error}"
            )));
        }
    };
    let Some(descriptor) = descriptor else {
        if current_boot_id_at(proc_root)? == boot {
            return Ok(gone(format!("pid {pid} has exited")));
        }
        return Ok(unproven(
            "the boot identity changed while it was read".to_owned(),
        ));
    };
    let current = read_stat_at(proc_root, pid)?;
    let Some(current) = current else {
        if fd_readable(&descriptor, Some(Duration::ZERO)) {
            return Ok(gone(format!("pid {pid} has exited")));
        }
        return Ok(unproven(format!(
            "pid {pid} vanished from procfs while its pidfd was open"
        )));
    };
    let Some(started_at) = &identity.started_at else {
        return Ok(unproven(format!(
            "pid {pid} has no recorded start time, so its generation is unknown"
        )));
    };
    if current.starttime.to_string() != *started_at {
        return Ok(gone(format!("pid {pid} now names a newer process")));
    }
    if DEAD_STATES.contains(&current.state.as_str()) {
        return Ok(gone(format!("pid {pid} has exited")));
    }
    if identity.boot_id.is_none() && !legacy_proof.is_some_and(|proof| proof(pid, &current)) {
        return Ok(unproven(format!(
            "pid {pid} has a legacy record without a boot identity and is not proven"
        )));
    }
    if fd_readable(&descriptor, Some(Duration::ZERO)) {
        return Ok(gone(format!("pid {pid} has exited")));
    }
    Ok(Pin {
        verdict: PinVerdict::Alive,
        reason: format!("pid {pid} is the recorded process"),
        process: Some(PinnedProcess {
            pid,
            starttime: current.starttime,
            descriptor,
        }),
    })
}

/// How long a cleanup waits for SIGKILLed processes to disappear. A process
/// in uninterruptible sleep outlives this bound and is reported, not
/// forgotten. (`$SUBAGENTS_HARNESS_KILL_WAIT`, default 10 seconds, as in
/// the `KILL_WAIT_S` default; read per call rather than at import.)
pub(crate) fn default_kill_wait() -> Duration {
    std::env::var("SUBAGENTS_HARNESS_KILL_WAIT")
        .ok()
        .and_then(|value| value.parse::<f64>().ok())
        .and_then(|seconds| Duration::try_from_secs_f64(seconds.max(0.0)).ok())
        .unwrap_or(Duration::from_secs(10))
}

/// Compact `g`-style shape for a seconds bound.
fn format_seconds(bound: Duration) -> String {
    let seconds = bound.as_secs_f64();
    if seconds.fract() == 0.0 {
        format!("{}", seconds as i64)
    } else {
        let text = format!("{seconds:.6}");
        text.trim_end_matches('0').trim_end_matches('.').to_owned()
    }
}

/// SIGTERM, then after `grace` SIGKILL, one pinned process.
///
/// Returns false when the process was already gone. An unprovable identity
/// errors with `runner_identity_unproven` (or `pidfd_unsupported`) without a
/// signal, and a process that outlives SIGKILL by `kill_wait` (default:
/// [`default_kill_wait`]) errors with `runner_stop_incomplete`.
pub fn stop_process(
    identity: &ProcessIdentity,
    grace: Duration,
    legacy_proof: Option<LegacyProof<'_>>,
    kill_wait: Option<Duration>,
    label: &str,
) -> Result<bool, ForeignOwnershipError> {
    stop_process_at(
        Path::new(PROC),
        identity,
        grace,
        legacy_proof,
        kill_wait,
        label,
    )
}

/// [`stop_process`] against an explicit procfs root (for tests).
pub fn stop_process_at(
    proc_root: &Path,
    identity: &ProcessIdentity,
    grace: Duration,
    legacy_proof: Option<LegacyProof<'_>>,
    kill_wait: Option<Duration>,
    label: &str,
) -> Result<bool, ForeignOwnershipError> {
    stop_impl(
        proc_root,
        identity,
        grace,
        legacy_proof,
        kill_wait,
        label,
        &open_pidfd,
    )
}

/// [`stop_process_at`] with an explicit pidfd opener (for tests).
fn stop_impl(
    proc_root: &Path,
    identity: &ProcessIdentity,
    grace: Duration,
    legacy_proof: Option<LegacyProof<'_>>,
    kill_wait: Option<Duration>,
    label: &str,
    open: &dyn Fn(i64) -> std::io::Result<Option<OwnedFd>>,
) -> Result<bool, ForeignOwnershipError> {
    let result = pin_impl(proc_root, identity, legacy_proof, open)?;
    if result.verdict == PinVerdict::Gone {
        return Ok(false);
    }
    let Some(process) = result.process else {
        let code = if pidfds_supported() {
            "runner_identity_unproven"
        } else {
            "pidfd_unsupported"
        };
        return Err(ForeignOwnershipError::new(
            code,
            format!("refusing to signal {label}: {}", result.reason),
        ));
    };
    process.send(libc::SIGTERM);
    if process.wait(Some(grace)) {
        return Ok(true);
    }
    process.send(libc::SIGKILL);
    let bound = kill_wait.unwrap_or_else(default_kill_wait);
    if process.wait(Some(bound)) {
        return Ok(true);
    }
    let state = quiet_stat_at(proc_root, process.pid());
    Err(ForeignOwnershipError::new(
        "runner_stop_incomplete",
        format!(
            "{label} pid {} is still present {}s after SIGKILL{}",
            process.pid(),
            format_seconds(bound),
            state.map_or(String::new(), |state| format!(" (state {})", state.state))
        ),
    ))
}

fn process_number(value: Option<&serde_json::Value>) -> Option<i64> {
    // A boolean is not accepted as a process number; range `1..=2^31-1`.
    let n = value?.as_i64()?;
    if (1..=MAX_PROCESS_ID).contains(&n) {
        Some(n)
    } else {
        None
    }
}

/// Parse `active-harness.json`; malformed ownership errors with
/// `harness_identity_unknown`.
///
/// Parse and validate a harness record document.
pub fn parse_harness_record(
    value: &serde_json::Value,
) -> Result<HarnessRecord, ForeignOwnershipError> {
    let bad = ForeignOwnershipError::harness_identity_unknown;
    let obj = value.as_object().ok_or_else(|| bad("not an object"))?;

    let pid = process_number(obj.get("pid"));
    let started_at = obj.get("started_at").and_then(serde_json::Value::as_str);
    let (pid, started_at) = match (pid, started_at) {
        (Some(pid), Some(started_at)) if pid > 1 => (pid, started_at.to_owned()),
        _ => return Err(bad("no valid harness pid and start time")),
    };

    let runner_pid = process_number(obj.get("runner_pid"));
    let runner_started_raw = obj.get("runner_started_at");
    let runner_started_ok = match runner_started_raw {
        None | Some(serde_json::Value::Null) => true,
        Some(v) => v.as_str().is_some(),
    };
    let runner_pid = match runner_pid {
        Some(p) if runner_started_ok => p,
        _ => return Err(bad("no valid runner pid")),
    };
    let runner_started_at: Option<String> = match runner_started_raw {
        None | Some(serde_json::Value::Null) => None,
        Some(v) => v.as_str().map(str::to_owned),
    };

    if !obj.contains_key("schema") {
        return Ok(HarnessRecord {
            runner: ProcessIdentity::new(runner_pid, runner_started_at, None),
            leader: ProcessIdentity::new(pid, Some(started_at), None),
            process_group: Some(pid),
            generation: None,
            containment: Containment::Legacy,
            cgroup: None,
        });
    }

    if obj.get("schema").and_then(serde_json::Value::as_str) != Some(HARNESS_SCHEMA) {
        let schema = obj
            .get("schema")
            .map(std::string::ToString::to_string)
            .unwrap_or_default();
        return Err(bad(&format!("unsupported schema {schema:?}")));
    }

    let boot_id = obj.get("boot_id").and_then(serde_json::Value::as_str);
    let runner_boot_id = obj
        .get("runner_boot_id")
        .and_then(serde_json::Value::as_str);
    let runner_boot_ok = match obj.get("runner_boot_id") {
        None | Some(serde_json::Value::Null) => true,
        Some(_) => runner_boot_id.is_some_and(valid_boot_id),
    };
    if !boot_id.is_some_and(valid_boot_id) || !runner_boot_ok {
        return Err(bad("no valid boot identity"));
    }
    let boot_id = boot_id.expect("validated above").to_owned();

    let generation = obj.get("generation").and_then(serde_json::Value::as_str);
    if !generation.is_some_and(valid_generation) {
        return Err(bad("no valid generation"));
    }
    let generation = generation.expect("validated above").to_owned();

    let group = process_number(obj.get("process_group"));
    let containment = match obj.get("containment").and_then(serde_json::Value::as_str) {
        Some("process") => Containment::Process,
        Some("cgroup") => Containment::Cgroup,
        _ => return Err(bad("no valid process group or containment")),
    };
    let group = match group {
        Some(g) => g,
        None => return Err(bad("no valid process group or containment")),
    };

    let raw_cgroup = obj.get("cgroup");
    let cgroup: Option<PathBuf> = match containment {
        Containment::Cgroup => {
            let raw = raw_cgroup
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| bad("cgroup containment without a cgroup path"))?;
            let path = PathBuf::from(raw);
            let has_parent = path.components().any(|c| matches!(c, Component::ParentDir));
            let expected_name = format!("{CGROUP_PREFIX}{generation}");
            let name_ok = path
                .file_name()
                .is_some_and(|n| n.to_string_lossy() == expected_name);
            if !path.is_absolute() || has_parent || !name_ok {
                return Err(bad("cgroup path does not name this generation's directory"));
            }
            Some(path)
        }
        _ => {
            if raw_cgroup.is_some_and(|v| !v.is_null()) {
                return Err(bad("process containment with a cgroup path"));
            }
            None
        }
    };

    Ok(HarnessRecord {
        runner: ProcessIdentity::new(
            runner_pid,
            runner_started_at,
            runner_boot_id.map(str::to_owned),
        ),
        leader: ProcessIdentity::new(pid, Some(started_at), Some(boot_id)),
        process_group: Some(group),
        generation: Some(generation),
        containment,
        cgroup,
    })
}

/// The configured per-turn cgroup mode: `off` (default), `auto`, or `require`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CgroupMode {
    /// No per-turn cgroup containment.
    Off,
    /// Use a cgroup when one can be created, else process containment.
    Auto,
    /// Refuse to spawn without per-turn cgroup containment.
    Require,
}

impl CgroupMode {
    /// The env spelling of this mode.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Auto => "auto",
            Self::Require => "require",
        }
    }
}

/// Read [`CgroupMode`] from `$AGENTCTL_HEADLESS_CGROUP`.
pub fn cgroup_mode() -> Result<CgroupMode, ForeignOwnershipError> {
    cgroup_mode_from(std::env::var(CGROUP_MODE_ENV).ok().as_deref())
}

fn cgroup_mode_from(value: Option<&str>) -> Result<CgroupMode, ForeignOwnershipError> {
    match value.unwrap_or("off") {
        "off" => Ok(CgroupMode::Off),
        "auto" => Ok(CgroupMode::Auto),
        "require" => Ok(CgroupMode::Require),
        other => Err(ForeignOwnershipError::new(
            "invalid_cgroup_mode",
            format!("{CGROUP_MODE_ENV} must be off, auto or require, not '{other}'"),
        )),
    }
}

fn cgroup2_mount_at(proc_root: &Path) -> Option<PathBuf> {
    let text = std::fs::read_to_string(proc_root.join("self/mountinfo")).ok()?;
    for line in text.lines() {
        let Some((left, right)) = line.split_once(" - ") else {
            continue;
        };
        let fields: Vec<&str> = left.split_whitespace().collect();
        if fields.len() >= 5 && right.split_whitespace().next() == Some("cgroup2") {
            return Some(PathBuf::from(fields[4]));
        }
    }
    None
}

fn cgroup_of_at(proc_root: &Path, pid: &str) -> Option<String> {
    let text = std::fs::read_to_string(proc_root.join(pid).join("cgroup")).ok()?;
    text.lines()
        .find_map(|line| line.strip_prefix("0::").map(str::to_owned))
}

/// This process's cgroup v2 directory, when the unified hierarchy is mounted.
pub fn own_cgroup_directory() -> Option<PathBuf> {
    own_cgroup_directory_at(Path::new(PROC))
}

/// [`own_cgroup_directory`] against an explicit procfs root (for tests).
pub fn own_cgroup_directory_at(proc_root: &Path) -> Option<PathBuf> {
    let mount = cgroup2_mount_at(proc_root)?;
    let relative = cgroup_of_at(proc_root, "self")?;
    let relative = relative.strip_prefix('/')?;
    Some(mount.join(relative))
}

fn cgroup_relative_at(proc_root: &Path, path: &Path) -> Option<String> {
    let mount = cgroup2_mount_at(proc_root)?;
    path.strip_prefix(&mount)
        .ok()
        .map(|relative| format!("/{}", relative.display()))
}

fn cgroup_events(path: &Path) -> std::io::Result<Vec<(String, String)>> {
    let text = std::fs::read_to_string(path.join("cgroup.events"))?;
    Ok(text
        .lines()
        .map(|line| {
            let (key, value) = line.split_once(' ').unwrap_or((line, ""));
            (key.to_owned(), value.trim().to_owned())
        })
        .collect())
}

/// The one `populated` value, or `None` when it is not exactly one.
///
/// A duplicate key is malformed in either order: picking the first or the
/// last would let `populated 1` beside `populated 0` prove empty.
fn cgroup_populated(path: &Path) -> std::io::Result<Option<bool>> {
    let mut values = cgroup_events(path)?
        .into_iter()
        .filter_map(|(key, value)| (key == "populated").then_some(value));
    let (Some(value), None) = (values.next(), values.next()) else {
        return Ok(None);
    };
    Ok(match value.as_str() {
        "1" => Some(true),
        "0" => Some(false),
        _ => None,
    })
}

/// `Some(true)` or `Some(false)` only on proof; `None` when emptiness is
/// not proven.
///
/// `populated 0` and a directory that is gone prove empty. A read error,
/// a live directory without `cgroup.events`, and a missing, duplicated,
/// or malformed `populated` prove neither state (#1952).
fn cgroup_populated_verdict(path: &Path) -> Option<bool> {
    match cgroup_populated(path) {
        Ok(verdict) => verdict,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound && !path.is_dir() => Some(false),
        Err(_) => None,
    }
}

/// Members that can be named; an unreadable list names nobody.
///
/// Only the `cgroup.events` verdict decides emptiness, so an unreadable
/// `cgroup.procs` neither aborts cleanup nor proves the cgroup empty.
/// A token that is not a process number names nobody either.
fn cgroup_members(path: &Path) -> Vec<i64> {
    let Ok(text) = std::fs::read_to_string(path.join("cgroup.procs")) else {
        return Vec::new();
    };
    text.split_whitespace()
        .filter(|item| item.bytes().all(|byte| byte.is_ascii_digit()))
        .filter_map(|item| item.parse::<i64>().ok())
        .filter(|pid| (1..=MAX_PROCESS_ID).contains(pid))
        .collect()
}

fn remove_cgroup(path: &Path) {
    for _attempt in 0..50 {
        match std::fs::remove_dir(path) {
            Ok(()) => return,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
            Err(error) if error.raw_os_error() == Some(libc::EBUSY) => {
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(_) => return,
        }
    }
}

fn cgroup_error(context: &str, path: &Path, error: &std::io::Error) -> ForeignOwnershipError {
    ForeignOwnershipError::new(
        "harness_cgroup_unavailable",
        format!("cannot {context} {}: {error}", path.display()),
    )
}

/// Kill every process in one owned cgroup and wait for it to empty.
/// Returns how many members it named and who remains.
fn kill_cgroup_at(
    proc_root: &Path,
    path: &Path,
    deadline: Instant,
) -> Result<(usize, Vec<String>), ForeignOwnershipError> {
    let members = cgroup_members(path);
    let verdict = cgroup_populated_verdict(path);
    if verdict == Some(true) || (verdict.is_none() && !members.is_empty()) {
        let kill_file = path.join("cgroup.kill");
        if kill_file.exists() {
            if let Err(error) = std::fs::write(&kill_file, "1\n") {
                // Removed under us, or emptied anyway: that proof is
                // clean. Any other write failure still aborts.
                if cgroup_populated_verdict(path) != Some(false) {
                    return Err(cgroup_error("write", &kill_file, &error));
                }
            }
        } else {
            // Kernels before 5.14 lack cgroup.kill. Membership in this
            // generation's directory is the ownership proof; pin each member
            // and re-check that proof after the pidfd is open.
            let expected = cgroup_relative_at(proc_root, path);
            for pid in &members {
                let Some(stat) = quiet_stat_at(proc_root, *pid) else {
                    continue;
                };
                if !pidfds_supported() {
                    continue;
                }
                let Ok(Some(descriptor)) = open_pidfd(*pid) else {
                    continue;
                };
                let process = PinnedProcess {
                    pid: *pid,
                    starttime: stat.starttime,
                    descriptor,
                };
                let after = quiet_stat_at(proc_root, *pid);
                if after.is_some_and(|after| after.starttime == stat.starttime)
                    && expected.is_some()
                    && cgroup_of_at(proc_root, &pid.to_string()) == expected
                    && !process.exited()
                {
                    process.send(libc::SIGKILL);
                }
            }
        }
        while Instant::now() < deadline {
            // Only proof of empty ends the wait. Unproven evidence may
            // be transient, so it is waited out to the deadline instead
            // of reporting incomplete early.
            if cgroup_populated_verdict(path) == Some(false) {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    let mut remaining = Vec::new();
    if cgroup_populated_verdict(path) == Some(false) {
        remove_cgroup(path);
    } else {
        for pid in cgroup_members(path) {
            let stat = quiet_stat_at(proc_root, pid);
            remaining.push(format!(
                "pid {pid}{} in {}",
                stat.map_or(String::new(), |stat| format!(" (state {})", stat.state)),
                path.display()
            ));
        }
        if remaining.is_empty() {
            remaining.push(format!("cgroup {} (not proven empty)", path.display()));
        }
    }
    Ok((members.len(), remaining))
}

/// What one harness-tree cleanup signalled, left behind, and could not prove.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CleanupReport {
    /// How the tree was contained.
    pub containment: Containment,
    /// How many processes were signalled (SIGKILL counted once per member).
    pub killed: usize,
    /// Proven members still present after the bounded wait.
    pub remaining: Vec<String>,
    /// Candidates never signalled because ownership was unproven.
    pub unproven: Vec<String>,
    /// Whether the census reached a fixed point before its deadline.
    pub converged: bool,
}

impl CleanupReport {
    fn new(containment: Containment) -> Self {
        Self {
            containment,
            killed: 0,
            remaining: Vec::new(),
            unproven: Vec::new(),
            converged: true,
        }
    }

    /// True when every proven member of the tree is gone.
    pub fn complete(&self) -> bool {
        self.remaining.is_empty()
    }

    /// One human-readable line for errors and transcripts.
    pub fn describe(&self) -> String {
        let mut parts = vec![format!("{} process(es) signalled", self.killed)];
        if !self.remaining.is_empty() {
            parts.push(format!(
                "still present after SIGKILL: {}",
                self.remaining.join(", ")
            ));
        }
        if !self.converged {
            parts.push("the census did not converge before the deadline".to_owned());
        }
        if !self.unproven.is_empty() {
            parts.push(format!(
                "not signalled because ownership is unproven: {}",
                self.unproven.join(", ")
            ));
        }
        parts.join("; ")
    }
}

static SUBREAPER: AtomicBool = AtomicBool::new(false);

/// Whether this process has adopted its descendants' orphans
/// ([`set_child_subreaper`]).
pub fn is_child_subreaper() -> bool {
    SUBREAPER.load(Ordering::SeqCst)
}

/// Make this process adopt its descendants' orphans; false when unsupported.
///
/// Only a runner calls this. Its children are then exactly the current
/// harness leader and orphans adopted from that tree, which is what lets
/// "child of the runner" prove membership. A process that is not a
/// subreaper (a test, a CLI) never treats its own children as tree members.
#[cfg(target_os = "linux")]
pub fn set_child_subreaper() -> bool {
    // SAFETY: prctl takes only scalar arguments.
    let result = unsafe { libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0) };
    SUBREAPER.store(result == 0, Ordering::SeqCst);
    result == 0
}

/// Make this process adopt its descendants' orphans; Linux-only.
#[cfg(not(target_os = "linux"))]
pub fn set_child_subreaper() -> bool {
    SUBREAPER.store(false, Ordering::SeqCst);
    false
}

fn children_of_self_at(proc_root: &Path) -> Vec<i64> {
    let me = i64::from(std::process::id());
    let tasks = proc_root.join("self/task");
    let listed = std::fs::read_dir(&tasks).and_then(|entries| {
        let mut children = Vec::new();
        for entry in entries.flatten() {
            let text = std::fs::read_to_string(entry.path().join("children"))?;
            children.extend(
                text.split_whitespace()
                    .filter(|item| item.bytes().all(|byte| byte.is_ascii_digit()))
                    .filter_map(|item| item.parse::<i64>().ok()),
            );
        }
        Ok(children)
    });
    let mut children = match listed {
        Ok(children) => children,
        Err(_) => scan_processes_at(proc_root)
            .map(|stats| {
                stats
                    .into_iter()
                    .filter(|stat| stat.ppid == me)
                    .map(|stat| stat.pid)
                    .collect()
            })
            .unwrap_or_default(),
    };
    children.sort_unstable();
    children.dedup();
    children
}

/// Reap exited orphans this child subreaper adopted; never touches `exclude`.
/// A process that is not a subreaper adopts nothing and reaps nothing.
pub fn reap_adopted_children(exclude: &[i64]) -> usize {
    reap_adopted_children_at(Path::new(PROC), exclude)
}

fn reap_adopted_children_at(proc_root: &Path, exclude: &[i64]) -> usize {
    if !is_child_subreaper() {
        return 0;
    }
    let mut reaped = 0;
    for pid in children_of_self_at(proc_root) {
        if exclude.contains(&pid) {
            continue;
        }
        let Some(stat) = quiet_stat_at(proc_root, pid) else {
            continue;
        };
        if !DEAD_STATES.contains(&stat.state.as_str()) {
            continue;
        }
        // SAFETY: waitid writes only into the zeroed siginfo owned here.
        let mut information: libc::siginfo_t = unsafe { std::mem::zeroed() };
        let status = unsafe {
            libc::waitid(
                libc::P_PID,
                libc::id_t::try_from(pid).unwrap_or(0),
                &mut information,
                libc::WEXITED | libc::WNOHANG,
            )
        };
        if status == 0 && unsafe { information.si_pid() } != 0 {
            reaped += 1;
        }
    }
    reaped
}

fn describe_handle_at(proc_root: &Path, pid: i64) -> String {
    let stat = quiet_stat_at(proc_root, pid);
    format!(
        "pid {pid}{}",
        stat.map_or(String::new(), |stat| format!(" (state {})", stat.state))
    )
}

fn children_supported_at(proc_root: &Path) -> bool {
    let tasks = proc_root.join("self/task");
    let Ok(entries) = std::fs::read_dir(&tasks) else {
        return false;
    };
    entries
        .flatten()
        .any(|entry| entry.path().join("children").exists())
}

fn children_of_at(proc_root: &Path, pid: i64) -> Option<Vec<i64>> {
    let tasks = proc_root.join(pid.to_string()).join("task");
    let mut children = Vec::new();
    let listed = std::fs::read_dir(&tasks).and_then(|entries| {
        for entry in entries.flatten() {
            let text = std::fs::read_to_string(entry.path().join("children"))?;
            children.extend(
                text.split_whitespace()
                    .filter(|item| item.bytes().all(|byte| byte.is_ascii_digit()))
                    .filter_map(|item| item.parse::<i64>().ok()),
            );
        }
        Ok(())
    });
    match listed {
        Ok(()) => Some(children),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            if !proc_root.join("self/task").is_dir() || children_supported_at(proc_root) {
                Some(Vec::new())
            } else {
                None
            }
        }
        Err(_) => None,
    }
}

fn minimum_start(record: &HarnessRecord) -> u128 {
    match record.leader.started_at.as_deref() {
        Some(started_at) if valid_ticks(started_at) => started_at.parse::<u128>().unwrap_or(0),
        _ => 0,
    }
}

fn tree_has_candidates_at(
    proc_root: &Path,
    record: &HarnessRecord,
) -> Result<bool, ForeignOwnershipError> {
    let leader = quiet_stat_at(proc_root, record.leader.pid);
    if leader.is_some_and(|leader| {
        record.leader.started_at.as_deref() == Some(leader.starttime.to_string().as_str())
            && !DEAD_STATES.contains(&leader.state.as_str())
    }) {
        return Ok(true);
    }
    let Some(generation) = record.generation.as_deref() else {
        return Ok(false);
    };
    let minimum = minimum_start(record);
    let me = i64::from(std::process::id());
    for stat in scan_processes_at(proc_root)? {
        if stat.pid != me
            && u128::from(stat.starttime) >= minimum
            && !DEAD_STATES.contains(&stat.state.as_str())
            && same_user_at(proc_root, stat.pid)
            && carries_generation_at(proc_root, stat.pid, generation)
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Read-only proof for one recorded process: `None` when provably gone.
/// Returns a description when it may still run, and errors when the
/// evidence cannot be read or trusted.
pub fn recorded_process_alive(
    label: &str,
    identity: &ProcessIdentity,
) -> Result<Option<String>, ForeignOwnershipError> {
    recorded_process_alive_at(Path::new(PROC), label, identity)
}

/// [`recorded_process_alive`] against an explicit procfs root.
pub fn recorded_process_alive_at(
    proc_root: &Path,
    label: &str,
    identity: &ProcessIdentity,
) -> Result<Option<String>, ForeignOwnershipError> {
    let unknown = |message: String| ForeignOwnershipError::new("runner_identity_unknown", message);
    if let Some(boot_id) = &identity.boot_id {
        if !valid_boot_id(boot_id) {
            return Err(unknown(format!("{label} has a malformed boot identity")));
        }
        if *boot_id != current_boot_id_at(proc_root)? {
            return Ok(None);
        }
    }
    let Some(current) = read_stat_at(proc_root, identity.pid)? else {
        return Ok(None);
    };
    if DEAD_STATES.contains(&current.state.as_str()) {
        return Ok(None);
    }
    let Some(started_at) = &identity.started_at else {
        return Err(unknown(format!(
            "{label} (pid {}) exists and has no recorded start time, so it may still be that process",
            identity.pid
        )));
    };
    if !valid_ticks(started_at) {
        return Err(unknown(format!(
            "{label} has an unreadable start time '{started_at}'"
        )));
    }
    if *started_at != current.starttime.to_string() {
        return Ok(None);
    }
    Ok(Some(format!(
        "{label} (pid {}, start tick {}, state {}) is still running",
        identity.pid, current.starttime, current.state
    )))
}

/// Read-only: describe a live member of a recorded harness tree, or `None`.
/// Only the per-turn cgroup and the generation prove membership without a
/// live leader.
pub fn tree_alive(record: &HarnessRecord) -> Result<Option<String>, ForeignOwnershipError> {
    tree_alive_at(Path::new(PROC), record)
}

/// [`tree_alive`] against an explicit procfs root.
pub fn tree_alive_at(
    proc_root: &Path,
    record: &HarnessRecord,
) -> Result<Option<String>, ForeignOwnershipError> {
    if record.legacy() || record.leader.boot_id.as_deref() != Some(&current_boot_id_at(proc_root)?)
    {
        return Ok(None);
    }
    if let Some(cgroup) = &record.cgroup {
        if cgroup.is_dir() {
            let populated = cgroup_populated(cgroup).map_err(|error| {
                ForeignOwnershipError::new(
                    "harness_identity_unknown",
                    format!("cannot read {}/cgroup.events: {error}", cgroup.display()),
                )
            })?;
            match populated {
                Some(true) => {
                    return Ok(Some(format!(
                        "its harness cgroup {} still has processes",
                        cgroup.display()
                    )));
                }
                Some(false) => {}
                None => {
                    return Err(ForeignOwnershipError::new(
                        "harness_identity_unknown",
                        format!("{}/cgroup.events is malformed", cgroup.display()),
                    ));
                }
            }
        }
    }
    let Some(generation) = record.generation.as_deref() else {
        return Ok(None);
    };
    let minimum = minimum_start(record);
    for stat in scan_processes_at(proc_root)? {
        if !DEAD_STATES.contains(&stat.state.as_str())
            && u128::from(stat.starttime) >= minimum
            && carries_generation_at(proc_root, stat.pid, generation)
        {
            return Ok(Some(format!(
                "pid {} of its harness tree (generation {generation}) is still running",
                stat.pid
            )));
        }
    }
    Ok(None)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Proof {
    Session,
    Child,
    Generation,
}

impl Proof {
    fn as_str(self) -> &'static str {
        match self {
            Proof::Session => "session",
            Proof::Child => "child",
            Proof::Generation => "generation",
        }
    }
}

/// One census candidate: pinned, positively gone, or unproven with its entry.
#[derive(Debug)]
enum MemberPin {
    Pinned(PinnedProcess),
    Gone,
    Unproven(String),
}

fn unproven_entry(stat: &ProcessStat, reason: Proof, detail: &str) -> String {
    format!("pid {} ({} proof; {detail})", stat.pid, reason.as_str())
}

/// Pin one proof-carrying candidate through [`pin_impl`], then re-check its
/// proof. Positive death evidence is [`MemberPin::Gone`] and is never
/// listed. Every other refusal is unproven with its reason, including a
/// raised pin or procfs error: one malformed member must not abort a census
/// that has stopped others. Leader and runner pin errors still propagate.
/// The handle drops (closing its pidfd) on every non-pinned path.
fn pin_member_impl(
    proc_root: &Path,
    stat: &ProcessStat,
    reason: Proof,
    record: &HarnessRecord,
    open: &dyn Fn(i64) -> std::io::Result<Option<OwnedFd>>,
) -> MemberPin {
    let listed = |detail: &str| MemberPin::Unproven(unproven_entry(stat, reason, detail));
    // The caller has already proved the leader's boot is current, and only
    // proof-carrying candidates reach here.
    let identity = ProcessIdentity::new(
        stat.pid,
        Some(stat.starttime.to_string()),
        record.leader.boot_id.clone(),
    );
    let result = match pin_impl(proc_root, &identity, None, open) {
        Ok(result) => result,
        Err(error) => return listed(&error.message),
    };
    if result.verdict == PinVerdict::Gone {
        return MemberPin::Gone;
    }
    let Some(process) = result.process else {
        return listed(&result.reason);
    };
    let after = match read_stat_at(proc_root, stat.pid) {
        Ok(after) => after,
        Err(error) => {
            return if process.exited() {
                MemberPin::Gone
            } else {
                listed(&error.message)
            };
        }
    };
    let Some(after) = after else {
        return if process.exited() {
            MemberPin::Gone
        } else {
            listed("vanished from procfs while its pidfd was open")
        };
    };
    if after.starttime != stat.starttime
        || DEAD_STATES.contains(&after.state.as_str())
        || process.exited()
    {
        return MemberPin::Gone;
    }
    let failed = match reason {
        Proof::Session => (Some(after.session) != record.process_group)
            .then_some("its session changed after it was pinned"),
        Proof::Child => {
            (after.ppid != stat.ppid).then_some("its parent changed after it was pinned")
        }
        // Scrubbed or unreadable environ; do not claim which.
        Proof::Generation => (!record
            .generation
            .as_deref()
            .is_some_and(|generation| carries_generation_at(proc_root, stat.pid, generation)))
        .then_some("its generation was no longer shown after it was pinned"),
    };
    match failed {
        Some(detail) => listed(detail),
        None => MemberPin::Pinned(process),
    }
}

type Members = Vec<((i64, u64), PinnedProcess)>;

enum LeaderHandle<'a> {
    Borrowed(&'a ProcessHandle),
    Owned(PinnedProcess),
}

impl LeaderHandle<'_> {
    fn pid(&self) -> i64 {
        match self {
            Self::Borrowed(handle) => handle.pid(),
            Self::Owned(process) => process.pid(),
        }
    }

    fn starttime(&self) -> u64 {
        match self {
            Self::Borrowed(handle) => handle.starttime(),
            Self::Owned(process) => process.starttime(),
        }
    }

    fn exited(&self) -> bool {
        match self {
            Self::Borrowed(handle) => handle.exited(),
            Self::Owned(process) => process.exited(),
        }
    }

    fn wait(&self, timeout: Option<Duration>) -> bool {
        match self {
            Self::Borrowed(handle) => handle.wait(timeout),
            Self::Owned(process) => process.wait(timeout),
        }
    }

    fn send(&self, signum: i32) -> bool {
        match self {
            Self::Borrowed(handle) => handle.send(signum),
            Self::Owned(process) => process.send(signum),
        }
    }
}

struct Census<'a> {
    proc_root: &'a Path,
    record: &'a HarnessRecord,
    leader: Option<&'a LeaderHandle<'a>>,
    leader_unreaped: bool,
    runner_pid: i64,
    runner_is_self: bool,
    runner_handle: Option<&'a PinnedProcess>,
    minimum: u128,
    me: i64,
    open: &'a dyn Fn(i64) -> std::io::Result<Option<OwnedFd>>,
}

impl Census<'_> {
    fn leader_present(&self) -> bool {
        self.leader
            .is_some_and(|leader| self.leader_unreaped || !leader.exited())
    }

    fn runner_present(&self) -> bool {
        if self.runner_is_self {
            is_child_subreaper()
        } else {
            self.runner_handle.is_some_and(|runner| !runner.exited())
        }
    }

    fn parent_present(&self, members: &Members, ppid: i64) -> bool {
        if ppid == self.runner_pid {
            return self.runner_present();
        }
        if self.leader.is_some_and(|leader| ppid == leader.pid()) {
            return self.leader_present();
        }
        members
            .iter()
            .find(|(key, _)| key.0 == ppid)
            .is_some_and(|(_, handle)| !handle.exited())
    }

    #[allow(clippy::too_many_arguments)]
    fn consider(
        &self,
        stat: &ProcessStat,
        members: &mut Members,
        pending_unproven: &mut BTreeMap<(i64, u64), String>,
        found: &mut usize,
        stop: bool,
    ) -> bool {
        if members
            .iter()
            .any(|(key, _)| key == &(stat.pid, stat.starttime))
        {
            return true;
        }
        if stat.pid == self.me || DEAD_STATES.contains(&stat.state.as_str()) {
            return false;
        }
        if self
            .leader
            .is_some_and(|leader| stat.pid == leader.pid() && stat.starttime == leader.starttime())
        {
            return false;
        }
        if stat.pid == self.runner_pid
            && (self.runner_is_self
                || self.record.runner.started_at.as_deref()
                    == Some(stat.starttime.to_string().as_str()))
        {
            return false;
        }
        let reason = if self.leader_present() && Some(stat.session) == self.record.process_group {
            Some(Proof::Session)
        } else if self.parent_present(members, stat.ppid) {
            Some(Proof::Child)
        } else if self.record.generation.as_deref().is_some_and(|generation| {
            u128::from(stat.starttime) >= self.minimum
                && same_user_at(self.proc_root, stat.pid)
                && carries_generation_at(self.proc_root, stat.pid, generation)
        }) {
            Some(Proof::Generation)
        } else {
            None
        };
        let Some(reason) = reason else {
            if Some(stat.session) == self.record.process_group && !self.leader_present() {
                pending_unproven
                    .entry((stat.pid, stat.starttime))
                    .or_insert_with(|| {
                        format!(
                            "pid {} (the exited leader's session, without this turn's generation)",
                            stat.pid
                        )
                    });
            }
            return false;
        };
        let handle = match pin_member_impl(self.proc_root, stat, reason, self.record, self.open) {
            MemberPin::Pinned(handle) => handle,
            MemberPin::Gone => return false,
            MemberPin::Unproven(entry) => {
                pending_unproven
                    .entry((stat.pid, stat.starttime))
                    .or_insert(entry);
                return false;
            }
        };
        // The session and parent proofs hold only while their anchor still
        // holds its number; check after the member's own re-check.
        if (reason == Proof::Session && !self.leader_present())
            || (reason == Proof::Child && !self.parent_present(members, stat.ppid))
        {
            if !handle.exited() {
                let detail = if reason == Proof::Session {
                    "the leader no longer holds its session"
                } else {
                    "its parent no longer holds its number"
                };
                pending_unproven
                    .entry((stat.pid, stat.starttime))
                    .or_insert_with(|| unproven_entry(stat, reason, detail));
            }
            return false;
        }
        members.push(((stat.pid, stat.starttime), handle));
        pending_unproven.remove(&(stat.pid, stat.starttime));
        if stop {
            members
                .last()
                .expect("member just pushed")
                .1
                .send(libc::SIGSTOP);
        }
        *found += 1;
        true
    }

    fn round(
        &self,
        members: &mut Members,
        pending_unproven: &mut BTreeMap<(i64, u64), String>,
        stop: bool,
        scan: bool,
    ) -> Result<usize, ForeignOwnershipError> {
        let mut found = 0;
        let mut seen = HashSet::new();
        let mut anchors: Vec<i64> = members.iter().map(|(key, _)| key.0).collect();
        if self.runner_present() {
            anchors.push(self.runner_pid);
        }
        if self.leader_present() {
            if let Some(leader) = self.leader {
                anchors.push(leader.pid());
            }
        }
        let mut walked = HashSet::new();
        let mut complete_walk = true;
        while let Some(parent) = anchors.pop() {
            if !walked.insert(parent) {
                continue;
            }
            let Some(children) = children_of_at(self.proc_root, parent) else {
                complete_walk = false;
                continue;
            };
            for child in children {
                if !seen.insert(child) {
                    continue;
                }
                if let Some(stat) = quiet_stat_at(self.proc_root, child) {
                    if self.consider(&stat, members, pending_unproven, &mut found, stop) {
                        anchors.push(child);
                    }
                }
            }
        }
        if scan || !complete_walk {
            for stat in scan_processes_at(self.proc_root)? {
                if seen.insert(stat.pid) {
                    self.consider(&stat, members, pending_unproven, &mut found, stop);
                }
            }
        }
        Ok(found)
    }
}

fn peel_children_at(
    proc_root: &Path,
    leader: &ChildHandle,
    report: &mut CleanupReport,
    deadline: Instant,
) -> Result<(), ForeignOwnershipError> {
    report.converged = false;
    let live_children = |proc_root: &Path| -> Vec<i64> {
        let candidates = if is_child_subreaper() {
            children_of_self_at(proc_root)
        } else {
            vec![leader.pid()]
        };
        candidates
            .into_iter()
            .filter(|pid| {
                quiet_stat_at(proc_root, *pid)
                    .is_some_and(|stat| !DEAD_STATES.contains(&stat.state.as_str()))
            })
            .collect()
    };
    while Instant::now() < deadline {
        let live = live_children(proc_root);
        if live.is_empty() {
            report.converged = true;
            break;
        }
        for pid in live {
            if pid == leader.pid() {
                if leader.send(libc::SIGKILL) {
                    report.killed += 1;
                }
            } else {
                // Parent-pinned: an unreaped adopted child keeps its number.
                // SAFETY: kill takes only this adopted child's pid.
                if unsafe { libc::kill(pid as libc::pid_t, libc::SIGKILL) } >= 0 {
                    report.killed += 1;
                } else {
                    let error = std::io::Error::last_os_error();
                    if error.raw_os_error() != Some(libc::ESRCH) {
                        return Err(ForeignOwnershipError::new(
                            "runner_identity_unknown",
                            format!("cannot signal adopted child pid {pid}: {error}"),
                        ));
                    }
                }
            }
        }
        std::thread::sleep(Duration::from_millis(20));
        reap_adopted_children_at(proc_root, &[leader.pid()]);
    }
    for pid in live_children(proc_root) {
        report.remaining.push(describe_handle_at(proc_root, pid));
    }
    Ok(())
}

/// Kill every proven member of one turn's harness tree, bounded in time.
///
/// Inside the runner, pass the runner's own `leader` handle, set
/// `runner_is_self`, and set `leader_unreaped` while the runner has not
/// reaped the leader (its zombie still holds the session number). Other
/// callers pass neither; the leader and runner are pinned from the record.
pub fn kill_harness_tree(
    record: &HarnessRecord,
    leader: Option<&ProcessHandle>,
    leader_unreaped: bool,
    runner_is_self: bool,
    wait: Option<Duration>,
) -> Result<CleanupReport, ForeignOwnershipError> {
    kill_harness_tree_at(
        Path::new(PROC),
        record,
        leader,
        leader_unreaped,
        runner_is_self,
        wait,
    )
}

/// [`kill_harness_tree`] against an explicit procfs root. Pidfds and signals
/// always name real processes.
#[allow(clippy::too_many_arguments)]
pub fn kill_harness_tree_at(
    proc_root: &Path,
    record: &HarnessRecord,
    leader: Option<&ProcessHandle>,
    leader_unreaped: bool,
    runner_is_self: bool,
    wait: Option<Duration>,
) -> Result<CleanupReport, ForeignOwnershipError> {
    kill_harness_tree_impl(
        proc_root,
        record,
        leader,
        leader_unreaped,
        runner_is_self,
        wait,
        &open_pidfd,
    )
}

/// [`kill_harness_tree_at`] with an explicit pidfd opener for the leader,
/// runner, and census pins (for tests). Cgroup kill keeps the real opener.
#[allow(clippy::too_many_arguments)]
fn kill_harness_tree_impl(
    proc_root: &Path,
    record: &HarnessRecord,
    leader: Option<&ProcessHandle>,
    leader_unreaped: bool,
    runner_is_self: bool,
    wait: Option<Duration>,
    open: &dyn Fn(i64) -> std::io::Result<Option<OwnedFd>>,
) -> Result<CleanupReport, ForeignOwnershipError> {
    if record.legacy() {
        return Err(ForeignOwnershipError::new(
            "harness_identity_legacy",
            "a legacy harness record carries no generation to prove its tree".to_owned(),
        ));
    }
    let bound = wait.unwrap_or_else(default_kill_wait);
    let started = Instant::now();
    let deadline = started
        .checked_add(bound)
        .unwrap_or_else(|| started + Duration::from_secs(60 * 60 * 24 * 365));
    let mut report = CleanupReport::new(record.containment);
    let boot = current_boot_id_at(proc_root)?;
    if record.leader.boot_id.as_deref() != Some(boot.as_str()) {
        return Ok(report);
    }
    if let Some(cgroup) = &record.cgroup {
        if cgroup_relative_at(proc_root, cgroup).is_none() {
            return Err(ForeignOwnershipError::new(
                "harness_identity_unknown",
                format!(
                    "recorded harness cgroup {} is not inside the cgroup v2 hierarchy",
                    cgroup.display()
                ),
            ));
        }
        let (killed, remaining) = kill_cgroup_at(proc_root, cgroup, deadline)?;
        report.killed += killed;
        report.remaining.extend(remaining);
    }
    if !pidfds_supported() {
        if runner_is_self {
            if let Some(ProcessHandle::Child(child)) = leader {
                peel_children_at(proc_root, child, &mut report, deadline)?;
                return Ok(report);
            }
        }
        if tree_has_candidates_at(proc_root, record)? {
            return Err(ForeignOwnershipError::new(
                "pidfd_unsupported",
                format!(
                    "harness pid {} may still have live members, and this host does not provide pidfds to signal them safely",
                    record.leader.pid
                ),
            ));
        }
        return Ok(report);
    }

    // Unproven candidates, keyed by (pid, starttime) across every round.
    // The first entry per key wins; pinning a member removes its exact key,
    // so a transient refusal a later round pins is never reported.
    let mut pending_unproven: BTreeMap<(i64, u64), String> = BTreeMap::new();
    let mut recorded_leader_key: Option<(i64, u64)> = None;
    let leader_handle: Option<LeaderHandle<'_>> = match leader {
        Some(handle) => Some(LeaderHandle::Borrowed(handle)),
        None => {
            let pinned = pin_impl(proc_root, &record.leader, None, open)?;
            if pinned.verdict == PinVerdict::Unproven {
                let key = (
                    record.leader.pid,
                    u64::try_from(minimum_start(record)).unwrap_or(0),
                );
                recorded_leader_key = Some(key);
                pending_unproven.insert(
                    key,
                    format!(
                        "pid {} (recorded leader; {})",
                        record.leader.pid, pinned.reason
                    ),
                );
            }
            match pinned.process {
                Some(process) => {
                    let current = quiet_stat_at(proc_root, process.pid());
                    if current.is_some_and(|current| Some(current.session) != record.process_group)
                    {
                        return Err(ForeignOwnershipError::new(
                            "harness_identity_changed",
                            format!(
                                "harness pid {} no longer leads its recorded session {}",
                                record.leader.pid,
                                record
                                    .process_group
                                    .map_or_else(|| "None".to_owned(), |group| group.to_string())
                            ),
                        ));
                    }
                    Some(LeaderHandle::Owned(process))
                }
                None => None,
            }
        }
    };
    let runner_handle: Option<PinnedProcess> = if runner_is_self {
        None
    } else {
        pin_impl(proc_root, &record.runner, None, open)?.process
    };
    let runner_pid = if runner_is_self {
        i64::from(std::process::id())
    } else {
        record.runner.pid
    };
    let census = Census {
        proc_root,
        record,
        leader: leader_handle.as_ref(),
        leader_unreaped,
        runner_pid,
        runner_is_self,
        runner_handle: runner_handle.as_ref(),
        minimum: minimum_start(record),
        me: i64::from(std::process::id()),
        open,
    };
    let census_no_leader = Census {
        proc_root,
        record,
        leader: None,
        leader_unreaped: false,
        runner_pid,
        runner_is_self,
        runner_handle: runner_handle.as_ref(),
        minimum: minimum_start(record),
        me: i64::from(std::process::id()),
        open,
    };

    let mut members: Members = Vec::new();
    let mut signalled: HashSet<(i64, u64)> = HashSet::new();
    let mut pending_error: Option<ForeignOwnershipError> = None;

    if let Some(leader) = &leader_handle {
        if !leader.exited() {
            leader.send(libc::SIGSTOP);
        }
    }
    let census_deadline = started
        .checked_add(bound / 2)
        .unwrap_or_else(|| started + Duration::from_secs(60 * 60 * 24 * 365));
    report.converged = false;
    let scan = !runner_is_self || !is_child_subreaper();

    'outer: loop {
        let mut first = true;
        'census: loop {
            match census.round(&mut members, &mut pending_unproven, true, scan && first) {
                Ok(0) => {
                    report.converged = true;
                    break 'census;
                }
                Ok(_) => {}
                Err(error) => {
                    pending_error = Some(error);
                    break 'outer;
                }
            }
            first = false;
            if Instant::now() >= census_deadline {
                report.converged = false;
                break 'census;
            }
        }
        for (key, handle) in &members {
            if signalled.insert(*key) && handle.send(libc::SIGKILL) {
                report.killed += 1;
            }
        }
        if let Some(leader) = &leader_handle {
            let key = (leader.pid(), leader.starttime());
            if signalled.insert(key) && !leader.exited() && leader.send(libc::SIGKILL) {
                report.killed += 1;
            }
        }
        for (_, handle) in &members {
            handle.wait(Some(deadline.saturating_duration_since(Instant::now())));
        }
        if let Some(leader) = &leader_handle {
            leader.wait(Some(deadline.saturating_duration_since(Instant::now())));
        }
        let before = members.len();
        if let Err(error) = census_no_leader.round(&mut members, &mut pending_unproven, true, scan)
        {
            pending_error = Some(error);
            break 'outer;
        }
        if members.len() == before || Instant::now() >= deadline {
            break 'outer;
        }
    }

    if let Some(error) = pending_error {
        // An unexpected failure must not leave proven members stopped.
        for (key, handle) in &members {
            if !signalled.contains(key) {
                handle.send(libc::SIGKILL);
            }
        }
        if let Some(leader) = &leader_handle {
            let key = (leader.pid(), leader.starttime());
            if !signalled.contains(&key) && !leader.exited() {
                leader.send(libc::SIGKILL);
            }
        }
        return Err(error);
    }

    if let Some(key) =
        recorded_leader_key.filter(|key| members.iter().any(|(member, _)| member.0 == key.0))
    {
        // The census pinned the process under the leader's number.
        pending_unproven.remove(&key);
    }
    report.unproven.extend(pending_unproven.into_values());
    for (_, handle) in &members {
        if !handle.exited() {
            report
                .remaining
                .push(describe_handle_at(proc_root, handle.pid()));
        }
    }
    if let Some(leader) = &leader_handle {
        if !leader.exited() {
            report
                .remaining
                .push(describe_handle_at(proc_root, leader.pid()));
        }
    }
    if runner_is_self {
        let exclude: Vec<i64> = leader_handle
            .as_ref()
            .map(|leader| vec![leader.pid()])
            .unwrap_or_default();
        reap_adopted_children_at(proc_root, &exclude);
    }
    Ok(report)
}

/// How long spawn waits for the launch gate to publish readiness.
const GATE_READY_TIMEOUT: Duration = Duration::from_secs(10);

/// A failed owned-harness spawn: a structured operation error, or the
/// `OSError`/`FileNotFoundError` the spawn contract propagates unchanged.
#[derive(Debug)]
pub enum SpawnHarnessError {
    /// Structured operation error (`harness_spawn_failed`, cgroup codes, …).
    Operation(ForeignOwnershipError),
    /// Filesystem/process error propagated as-is.
    Io(std::io::Error),
}

impl SpawnHarnessError {
    fn operation(code: &'static str, message: impl Into<String>) -> Self {
        Self::Operation(ForeignOwnershipError::new(code, message.into()))
    }

    /// The structured error code, when this is an operation error.
    pub fn code(&self) -> Option<&'static str> {
        match self {
            Self::Operation(error) => Some(error.code),
            Self::Io(_) => None,
        }
    }
}

impl fmt::Display for SpawnHarnessError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Operation(error) => error.fmt(f),
            Self::Io(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for SpawnHarnessError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Operation(error) => Some(error),
            Self::Io(error) => Some(error),
        }
    }
}

impl From<ForeignOwnershipError> for SpawnHarnessError {
    fn from(error: ForeignOwnershipError) -> Self {
        Self::Operation(error)
    }
}

impl From<std::io::Error> for SpawnHarnessError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

/// A failed wait on an owned harness process.
#[derive(Debug)]
pub enum OwnedWaitError {
    /// The leader did not exit within the timeout (the timeout outcome).
    Timeout(Duration),
    /// Structured cleanup/ownership error from the sweep.
    Operation(ForeignOwnershipError),
    /// Process wait I/O error.
    Io(std::io::Error),
}

impl fmt::Display for OwnedWaitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Timeout(timeout) => write!(f, "timed out after {}s", format_seconds(*timeout)),
            Self::Operation(error) => error.fmt(f),
            Self::Io(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for OwnedWaitError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Timeout(_) => None,
            Self::Operation(error) => Some(error),
            Self::Io(error) => Some(error),
        }
    }
}

impl From<ForeignOwnershipError> for OwnedWaitError {
    fn from(error: ForeignOwnershipError) -> Self {
        Self::Operation(error)
    }
}

impl From<std::io::Error> for OwnedWaitError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

/// A harness leader whose tree is swept before the leader is reaped.
///
/// [`OwnedHarnessProcess::wait`] and [`OwnedHarnessProcess::poll`] first
/// observe the leader's exit without reaping it, kill whatever else of its
/// tree remains while the zombie leader still holds its session number, and
/// only then reap. All signals use the leader's pidfd (or, without pidfds,
/// the parent-pinned child handle).
pub struct OwnedHarnessProcess {
    child: Child,
    proc_root: PathBuf,
    ownership: Option<HarnessRecord>,
    leader_handle: Option<ProcessHandle>,
    cleanup: Option<CleanupReport>,
    returncode: Option<ExitStatus>,
    swept: bool,
}

impl fmt::Debug for OwnedHarnessProcess {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OwnedHarnessProcess")
            .field("pid", &self.child.id())
            .field("returncode", &self.returncode)
            .field("bound", &self.ownership.is_some())
            .finish_non_exhaustive()
    }
}

impl OwnedHarnessProcess {
    fn unbound(child: Child, proc_root: PathBuf) -> Self {
        Self {
            child,
            proc_root,
            ownership: None,
            leader_handle: None,
            cleanup: None,
            returncode: None,
            swept: false,
        }
    }

    fn bind(&mut self, ownership: HarnessRecord, handle: ProcessHandle) {
        self.ownership = Some(ownership);
        self.leader_handle = Some(handle);
        self.swept = false;
    }

    /// The leader's process number.
    pub fn pid(&self) -> i64 {
        i64::from(self.child.id())
    }

    /// The durable ownership record, once bound.
    pub fn ownership(&self) -> Option<&HarnessRecord> {
        self.ownership.as_ref()
    }

    /// Duplicate the leader handle for a watchdog thread. Reap serialization
    /// in Rust follows from `&mut self` wait paths; the watchdog signals
    /// only through this duplicate exact handle.
    pub fn leader_handle_try_clone(&self) -> Option<std::io::Result<ProcessHandle>> {
        self.leader_handle.as_ref().map(ProcessHandle::try_clone)
    }

    /// The accumulated cleanup report, when a sweep or tree kill ran.
    pub fn cleanup(&self) -> Option<&CleanupReport> {
        self.cleanup.as_ref()
    }

    /// The reaped exit status, once reaped.
    pub fn returncode(&self) -> Option<ExitStatus> {
        self.returncode
    }

    /// The leader's stdin pipe, when spawned with one.
    pub fn stdin(&mut self) -> Option<&mut ChildStdin> {
        self.child.stdin.as_mut()
    }

    /// Take the leader's stdin pipe.
    pub fn take_stdin(&mut self) -> Option<ChildStdin> {
        self.child.stdin.take()
    }

    /// The leader's stdout pipe.
    pub fn stdout(&mut self) -> Option<&mut ChildStdout> {
        self.child.stdout.as_mut()
    }

    /// Take the leader's stdout pipe.
    pub fn take_stdout(&mut self) -> Option<ChildStdout> {
        self.child.stdout.take()
    }

    /// The leader's stderr pipe.
    pub fn stderr(&mut self) -> Option<&mut ChildStderr> {
        self.child.stderr.as_mut()
    }

    /// Take the leader's stderr pipe.
    pub fn take_stderr(&mut self) -> Option<ChildStderr> {
        self.child.stderr.take()
    }

    fn record_report(&mut self, report: CleanupReport) {
        match &mut self.cleanup {
            None => self.cleanup = Some(report),
            Some(existing) => {
                existing.killed += report.killed;
                existing.remaining = report.remaining;
                let mut unproven: Vec<String> = existing
                    .unproven
                    .iter()
                    .chain(report.unproven.iter())
                    .cloned()
                    .collect::<HashSet<_>>()
                    .into_iter()
                    .collect();
                unproven.sort_unstable();
                existing.unproven = unproven;
                existing.converged = existing.converged && report.converged;
            }
        }
    }

    /// True once the leader has exited, whether or not it is reaped.
    pub fn leader_exited(&self) -> bool {
        self.returncode.is_some()
            || self
                .leader_handle
                .as_ref()
                .is_some_and(|handle| handle.exited())
    }
}

impl OwnedHarnessProcess {
    /// Stop the world, then kill the whole tree (stop, timeout, protocol error).
    /// An unbound process (only possible before spawn binds it) is refused
    /// rather than signalled by number.
    pub fn kill_tree(&mut self) -> Result<CleanupReport, ForeignOwnershipError> {
        let (Some(ownership), Some(leader)) = (&self.ownership, &self.leader_handle) else {
            return Ok(CleanupReport {
                containment: Containment::Process,
                killed: 0,
                remaining: vec![format!(
                    "pid {} (unbound harness process was not signalled)",
                    self.pid()
                )],
                unproven: Vec::new(),
                converged: true,
            });
        };
        let report = kill_harness_tree_at(
            &self.proc_root,
            ownership,
            Some(leader),
            self.returncode.is_none(),
            true,
            None,
        )?;
        self.record_report(report.clone());
        Ok(report)
    }

    fn sweep_after_exit_locked(&mut self) -> Result<Option<CleanupReport>, ForeignOwnershipError> {
        let (Some(ownership), Some(leader)) = (&self.ownership, &self.leader_handle) else {
            return Ok(None);
        };
        if self.swept || self.returncode.is_some() || !leader.exited() {
            return Ok(None);
        }
        let report =
            kill_harness_tree_at(&self.proc_root, ownership, Some(leader), true, true, None)?;
        self.swept = report.complete();
        self.record_report(report.clone());
        Ok(Some(report))
    }

    /// Kill what the exited leader left behind, before it is reaped.
    pub fn sweep_after_exit(&mut self) -> Result<Option<CleanupReport>, ForeignOwnershipError> {
        self.sweep_after_exit_locked()
    }

    fn reap_try(&mut self) -> Result<Option<ExitStatus>, OwnedWaitError> {
        if let Some(status) = self.returncode {
            return Ok(Some(status));
        }
        let status = self.child.try_wait()?;
        if status.is_some() {
            self.returncode = status;
        }
        Ok(status)
    }

    /// The leader's exit status, sweeping its tree before it is reaped.
    pub fn poll(&mut self) -> Result<Option<ExitStatus>, OwnedWaitError> {
        if self.ownership.is_none() || self.leader_handle.is_none() {
            return self.reap_try();
        }
        if self.returncode.is_some() {
            return Ok(self.returncode);
        }
        if !self.leader_handle.as_ref().expect("bound leader").exited() {
            return Ok(None);
        }
        self.sweep_after_exit_locked()?;
        let status = self.child.try_wait()?;
        if status.is_some() {
            self.returncode = status;
        }
        Ok(status)
    }

    /// Wait for the leader, sweeping its tree before it is reaped.
    pub fn wait(&mut self, timeout: Option<Duration>) -> Result<ExitStatus, OwnedWaitError> {
        if self.ownership.is_none() || self.leader_handle.is_none() {
            return self.wait_unbound(timeout);
        }
        if let Some(status) = self.returncode {
            return Ok(status);
        }
        if !self
            .leader_handle
            .as_ref()
            .expect("bound leader")
            .wait(timeout)
        {
            return Err(OwnedWaitError::Timeout(timeout.unwrap_or(Duration::ZERO)));
        }
        if self.returncode.is_none() {
            self.sweep_after_exit_locked()?;
        }
        let status = self.child.wait()?;
        self.returncode = Some(status);
        Ok(status)
    }

    fn wait_unbound(&mut self, timeout: Option<Duration>) -> Result<ExitStatus, OwnedWaitError> {
        if let Some(status) = self.returncode {
            return Ok(status);
        }
        match timeout {
            None => {
                let status = self.child.wait()?;
                self.returncode = Some(status);
                Ok(status)
            }
            Some(timeout) => {
                let deadline = Instant::now() + timeout;
                loop {
                    if let Some(status) = self.reap_try()? {
                        return Ok(status);
                    }
                    if Instant::now() >= deadline {
                        return Err(OwnedWaitError::Timeout(timeout));
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
        }
    }

    /// Read stdout/stderr to EOF while waiting (the communicate pattern
    /// without input, or with `input` written to stdin first). Reader
    /// threads keep the pipes draining while the sweep-before-reap wait
    /// runs, so leftovers holding the pipes are killed by that sweep.
    pub fn wait_with_output(
        &mut self,
        input: Option<&[u8]>,
    ) -> Result<(ExitStatus, String, String), OwnedWaitError> {
        if let Some(input) = input {
            if let Some(stdin) = self.child.stdin.as_mut() {
                match stdin.write_all(input) {
                    Ok(()) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::BrokenPipe => {}
                    Err(error) => return Err(error.into()),
                }
            }
        }
        drop(self.child.stdin.take());
        let stdout_thread = self.child.stdout.take().map(|mut stdout| {
            std::thread::spawn(move || {
                let mut text = String::new();
                stdout.read_to_string(&mut text).map(|_| text)
            })
        });
        let stderr_thread = self.child.stderr.take().map(|mut stderr| {
            std::thread::spawn(move || {
                let mut text = String::new();
                stderr.read_to_string(&mut text).map(|_| text)
            })
        });
        let status = self.wait(None);
        let stdout = match stdout_thread {
            Some(thread) => thread
                .join()
                .map_err(|_| std::io::Error::other("stdout reader thread panicked"))??,
            None => String::new(),
        };
        let stderr = match stderr_thread {
            Some(thread) => thread
                .join()
                .map_err(|_| std::io::Error::other("stderr reader thread panicked"))??,
            None => String::new(),
        };
        Ok((status?, stdout, stderr))
    }

    /// Signal the leader through its verified handle; unbound refuses.
    pub fn send_signal(&self, signum: i32) -> Result<(), ForeignOwnershipError> {
        let Some(handle) = &self.leader_handle else {
            return Err(ForeignOwnershipError::new(
                "harness_not_bound",
                "an unbound harness process has no verified handle to signal through".to_owned(),
            ));
        };
        if self.returncode.is_none() {
            handle.send(signum);
        }
        Ok(())
    }

    /// Ask the leader to exit (SIGTERM through its verified handle).
    pub fn terminate(&self) -> Result<(), ForeignOwnershipError> {
        self.send_signal(libc::SIGTERM)
    }

    /// Kill the leader (SIGKILL through its verified handle).
    pub fn kill(&self) -> Result<(), ForeignOwnershipError> {
        self.send_signal(libc::SIGKILL)
    }

    /// After the turn: true when the tree is gone and its record may be removed.
    pub fn finish(&mut self) -> bool {
        let Some(ownership) = &self.ownership else {
            return true;
        };
        let complete = self.cleanup.as_ref().is_none_or(|report| report.complete());
        if self.returncode.is_none() {
            return false;
        }
        if let Some(cgroup) = &ownership.cgroup {
            if cgroup_populated_verdict(cgroup) != Some(false) {
                return false;
            }
            remove_cgroup(cgroup);
        }
        if let Some(handle) = self.leader_handle.take() {
            handle.close();
        }
        complete
    }
}

fn resolve_executable(
    argv: &[String],
    path_env: Option<&str>,
    cwd: &Path,
) -> Result<(), SpawnHarnessError> {
    let executable = argv.first().ok_or_else(|| {
        SpawnHarnessError::operation("harness_spawn_failed", "the harness argv is empty")
    })?;
    let is_executable_file = |candidate: &Path| {
        std::fs::metadata(candidate)
            .map(|metadata| !metadata.is_dir() && metadata.permissions().mode() & 0o111 != 0)
            .unwrap_or(false)
    };
    if executable.contains(std::path::MAIN_SEPARATOR) {
        let candidate = if Path::new(executable).is_absolute() {
            PathBuf::from(executable)
        } else {
            cwd.join(executable)
        };
        if is_executable_file(&candidate) {
            return Ok(());
        }
    } else {
        let default_path = "/bin:/usr/bin";
        for directory in path_env.unwrap_or(default_path).split(':') {
            let candidate = if directory.is_empty() {
                PathBuf::from(executable)
            } else {
                Path::new(directory).join(executable)
            };
            if is_executable_file(&candidate) {
                return Ok(());
            }
        }
    }
    Err(std::io::Error::from_raw_os_error(libc::ENOENT).into())
}

fn wait_gate_ready(
    readiness: OwnedFd,
    handle: &ProcessHandle,
) -> Result<(), ForeignOwnershipError> {
    let spawn_failed =
        |message: &str| ForeignOwnershipError::new("harness_spawn_failed", message.to_owned());
    let deadline = Instant::now() + GATE_READY_TIMEOUT;
    loop {
        if fd_readable(&readiness, Some(Duration::from_millis(50))) {
            break;
        }
        if handle.exited() {
            return Err(spawn_failed(
                "the harness launch gate exited before it was ready",
            ));
        }
        if Instant::now() >= deadline {
            return Err(spawn_failed("the harness launch gate did not become ready"));
        }
    }
    let mut file = std::fs::File::from(readiness);
    let mut bytes = [0_u8; 2];
    let read = file.read(&mut bytes).unwrap_or(0);
    if bytes[..read] != *b"1" {
        return Err(spawn_failed(
            "the harness launch gate published invalid readiness",
        ));
    }
    Ok(())
}

fn create_cgroup_at(proc_root: &Path, generation: &str) -> std::io::Result<PathBuf> {
    let parent = own_cgroup_directory_at(proc_root).ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "the cgroup v2 hierarchy is not mounted",
        )
    })?;
    let path = parent.join(format!("{CGROUP_PREFIX}{generation}"));
    std::fs::DirBuilder::new().mode(0o755).create(&path)?;
    Ok(path)
}

fn enter_cgroup_at(proc_root: &Path, path: &Path, pid: i64) -> std::io::Result<()> {
    std::fs::write(path.join("cgroup.procs"), format!("{pid}\n"))?;
    let expected = cgroup_relative_at(proc_root, path);
    if expected.is_none() || cgroup_of_at(proc_root, &pid.to_string()) != expected {
        return Err(std::io::Error::other(format!(
            "pid {pid} did not enter {}",
            path.display()
        )));
    }
    Ok(())
}

fn pipe_pair() -> std::io::Result<(OwnedFd, OwnedFd)> {
    let mut descriptors = [0_i32; 2];
    // SAFETY: pipe2 writes two fresh descriptors into the array.
    if unsafe { libc::pipe2(descriptors.as_mut_ptr(), libc::O_CLOEXEC) } < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: pipe2 returned two fresh descriptors owned here.
    Ok(unsafe {
        (
            OwnedFd::from_raw_fd(descriptors[0]),
            OwnedFd::from_raw_fd(descriptors[1]),
        )
    })
}

fn random_generation() -> std::io::Result<String> {
    let mut bytes = [0_u8; 16];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

fn cleanup_failed_spawn(
    child: &mut Child,
    handle: Option<ProcessHandle>,
    activation_write: Option<OwnedFd>,
    cgroup: Option<PathBuf>,
) {
    // Closing activation makes an inert gate exit 125; kill it anyway,
    // through the exact handle while it is unreaped. No handle yet means
    // the gate is still inert and closing activation is what ends it.
    drop(activation_write);
    if let Some(handle) = &handle {
        handle.send(libc::SIGKILL);
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match child.try_wait() {
            Ok(Some(_)) | Err(_) => break,
            Ok(None) if Instant::now() >= deadline => break,
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
        }
    }
    drop(child.stdin.take());
    drop(child.stdout.take());
    drop(child.stderr.take());
    if let Some(handle) = handle {
        handle.close();
    }
    if let Some(cgroup) = &cgroup {
        remove_cgroup(cgroup);
    }
}

/// Options for [`spawn_owned_harness_at`].
#[derive(Debug, Clone)]
pub struct SpawnOwnedHarnessOptions {
    /// Launch-gate argv prefix; spawn appends
    /// `parent_pid activation_fd readiness_fd --` then the harness argv.
    /// The default is this executable's `--chat-launch-gate` entry.
    pub gate_prefix: Vec<String>,
}

impl Default for SpawnOwnedHarnessOptions {
    fn default() -> Self {
        let executable = std::env::current_exe()
            .map(|path| path.to_string_lossy().into_owned())
            .unwrap_or_else(|_| "agentctl".to_owned());
        Self {
            gate_prefix: vec![executable, "--chat-launch-gate".to_owned()],
        }
    }
}

/// Start one turn's harness behind the launch gate and return it owned.
///
/// The gate is inert until the runner has a pidfd on it (its own unreaped
/// child, so the pidfd is exact), has moved it into this turn's cgroup when
/// one is used, and has made `record` durable. Only then may it exec the
/// harness, so no harness process exists without a durable ownership
/// record, and a runner that dies first takes the gate with it
/// (parent-death signal).
pub fn spawn_owned_harness(
    argv: &[String],
    cwd: &Path,
    stdin: bool,
    runner: &ProcessIdentity,
    record: impl FnMut(&HarnessRecord) -> Result<(), SpawnHarnessError>,
    on_cgroup_fallback: Option<&mut dyn FnMut(&str)>,
) -> Result<OwnedHarnessProcess, SpawnHarnessError> {
    spawn_owned_harness_at(
        Path::new(PROC),
        &SpawnOwnedHarnessOptions::default(),
        argv,
        cwd,
        stdin,
        runner,
        record,
        on_cgroup_fallback,
    )
}

/// [`spawn_owned_harness`] against explicit procfs and gate options.
#[allow(clippy::too_many_arguments)]
pub fn spawn_owned_harness_at(
    proc_root: &Path,
    options: &SpawnOwnedHarnessOptions,
    argv: &[String],
    cwd: &Path,
    stdin: bool,
    runner: &ProcessIdentity,
    mut record: impl FnMut(&HarnessRecord) -> Result<(), SpawnHarnessError>,
    on_cgroup_fallback: Option<&mut dyn FnMut(&str)>,
) -> Result<OwnedHarnessProcess, SpawnHarnessError> {
    let mode = cgroup_mode()?;
    let generation = random_generation()?;
    resolve_executable(argv, std::env::var("PATH").ok().as_deref(), cwd)?;
    if options.gate_prefix.is_empty() {
        return Err(SpawnHarnessError::operation(
            "harness_spawn_failed",
            "the launch gate argv is empty",
        ));
    }
    let (activation_read, activation_write) = pipe_pair()?;
    let (readiness_read, readiness_write) = pipe_pair()?;
    let activation_read_fd = activation_read.as_raw_fd();
    let readiness_write_fd = readiness_write.as_raw_fd();
    let parent_pid = std::process::id();
    let mut builder = Command::new(&options.gate_prefix[0]);
    builder
        .args(&options.gate_prefix[1..])
        .args([
            parent_pid.to_string(),
            activation_read_fd.to_string(),
            readiness_write_fd.to_string(),
            "--".to_owned(),
        ])
        .args(argv)
        .current_dir(cwd)
        .stdin(if stdin { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env(GENERATION_ENV, &generation);
    // SAFETY (pre_exec): clear close-on-exec only on the two gate
    // descriptors named in the arguments, then become a session leader.
    // Everything else closes at exec.
    unsafe {
        builder.pre_exec(move || {
            for descriptor in [activation_read_fd, readiness_write_fd] {
                if libc::fcntl(descriptor, libc::F_SETFD, 0) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
            }
            if libc::setsid() < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = builder.spawn()?;
    drop(activation_read);
    drop(readiness_write);
    let mut activation_write = Some(activation_write);
    let mut handle: Option<ProcessHandle> = None;
    let mut cgroup: Option<PathBuf> = None;

    macro_rules! attempt {
        ($expr:expr) => {
            match $expr {
                Ok(value) => value,
                Err(error) => {
                    cleanup_failed_spawn(&mut child, handle, activation_write, cgroup);
                    return Err(error.into());
                }
            }
        };
    }

    let spawned_pid = i64::from(child.id());
    let stat = attempt!(read_stat_at(proc_root, spawned_pid).map_err(SpawnHarnessError::from));
    let Some(stat) = stat.filter(|stat| {
        stat.ppid == i64::from(parent_pid)
            && stat.session == spawned_pid
            && !DEAD_STATES.contains(&stat.state.as_str())
    }) else {
        cleanup_failed_spawn(&mut child, handle, activation_write, cgroup);
        return Err(SpawnHarnessError::operation(
            "harness_spawn_failed",
            "the harness launch gate has no stable identity",
        ));
    };
    if pidfds_supported() {
        let descriptor = match open_pidfd(spawned_pid) {
            Ok(Some(descriptor)) => descriptor,
            Ok(None) => {
                cleanup_failed_spawn(&mut child, handle, activation_write, cgroup);
                return Err(SpawnHarnessError::operation(
                    "harness_spawn_failed",
                    "the harness launch gate exited before it was pinned",
                ));
            }
            Err(error) => {
                cleanup_failed_spawn(&mut child, handle, activation_write, cgroup);
                return Err(error.into());
            }
        };
        handle = Some(ProcessHandle::Pinned(PinnedProcess {
            pid: spawned_pid,
            starttime: stat.starttime,
            descriptor,
        }));
    } else {
        handle = Some(ProcessHandle::Child(ChildHandle::new(
            spawned_pid,
            stat.starttime,
            // The child is reaped only by this spawn's error cleanup or the
            // returned process's wait paths, both after binding; until then
            // it is unreaped by construction. After binding, returncode
            // tracking in OwnedHarnessProcess is the reaped proof its wait
            // paths consult first.
            || false,
        )));
    }
    let leader = handle.as_ref().expect("handle just bound");
    attempt!(wait_gate_ready(readiness_read, leader).map_err(SpawnHarnessError::from));
    let after = attempt!(read_stat_at(proc_root, spawned_pid).map_err(SpawnHarnessError::from));
    if !after.is_some_and(|after| after.starttime == stat.starttime) || leader.exited() {
        cleanup_failed_spawn(&mut child, handle, activation_write, cgroup);
        return Err(SpawnHarnessError::operation(
            "harness_spawn_failed",
            "the harness launch gate changed before activation",
        ));
    }
    let mut containment = Containment::Process;
    if mode != CgroupMode::Off {
        let entered = create_cgroup_at(proc_root, &generation).and_then(|path| {
            cgroup = Some(path.clone());
            enter_cgroup_at(proc_root, &path, spawned_pid)
        });
        match entered {
            Ok(()) => containment = Containment::Cgroup,
            Err(error) => {
                if let Some(path) = &cgroup {
                    remove_cgroup(path);
                    cgroup = None;
                }
                if mode == CgroupMode::Require {
                    cleanup_failed_spawn(&mut child, handle, activation_write, cgroup);
                    return Err(SpawnHarnessError::operation(
                        "harness_cgroup_unavailable",
                        format!("{CGROUP_MODE_ENV}=require but no per-turn cgroup: {error}"),
                    ));
                }
                if let Some(callback) = on_cgroup_fallback {
                    callback(&format!(
                        "per-turn cgroup unavailable ({error}); using process containment"
                    ));
                }
            }
        }
    }
    let boot = attempt!(current_boot_id_at(proc_root).map_err(SpawnHarnessError::from));
    let ownership = HarnessRecord {
        runner: runner.clone(),
        leader: ProcessIdentity::new(spawned_pid, Some(stat.starttime.to_string()), Some(boot)),
        process_group: Some(spawned_pid),
        generation: Some(generation),
        containment,
        cgroup: cgroup.clone(),
    };
    attempt!(record(&ownership));
    let mut process = OwnedHarnessProcess::unbound(child, proc_root.to_path_buf());
    process.bind(ownership, handle.expect("handle just bound"));
    // Activate: one byte, retrying only on interruption.
    let mut activation = std::fs::File::from(activation_write.take().expect("activation held"));
    let written = loop {
        match activation.write(b"1") {
            Ok(written) => break Ok(written),
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => break Err(error),
        }
    };
    match written {
        Ok(1) => Ok(process),
        Ok(_) => {
            let OwnedHarnessProcess {
                child: mut inner,
                leader_handle,
                ownership,
                ..
            } = process;
            let cgroup_path = ownership.and_then(|record| record.cgroup);
            cleanup_failed_spawn(&mut inner, leader_handle, None, cgroup_path);
            Err(SpawnHarnessError::operation(
                "harness_spawn_failed",
                "the harness launch gate was not activated",
            ))
        }
        Err(error) => {
            let OwnedHarnessProcess {
                child: mut inner,
                leader_handle,
                ownership,
                ..
            } = process;
            let cgroup_path = ownership.and_then(|record| record.cgroup);
            cleanup_failed_spawn(&mut inner, leader_handle, None, cgroup_path);
            Err(error.into())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const BOOT: &str = "123e4567-e89b-42d3-a456-426614174000";
    const BOOT2: &str = "223e4567-e89b-42d3-a456-426614174000";
    const GEN: &str = "0123456789abcdef0123456789abcdef";

    fn v1(extra: serde_json::Value) -> serde_json::Value {
        let mut base = json!({
            "schema": HARNESS_SCHEMA,
            "runner_pid": 100,
            "runner_started_at": "111",
            "runner_boot_id": BOOT2,
            "pid": 200,
            "started_at": "222",
            "boot_id": BOOT,
            "process_group": 200,
            "generation": GEN,
            "containment": "process",
            "recorded_at": "2026-11-07T00:00:00Z",
        });
        if let (Some(b), Some(e)) = (base.as_object_mut(), extra.as_object()) {
            for (k, v) in e {
                b.insert(k.clone(), v.clone());
            }
        }
        base
    }

    #[test]
    fn valid_boot_id_accepts_canonical_uuid() {
        assert!(valid_boot_id(BOOT));
        assert!(!valid_boot_id("123E4567-e89b-42d3-a456-426614174000"));
        assert!(!valid_boot_id("123e4567e89b42d3a456426614174000"));
        assert!(!valid_boot_id("123e4567-e89b-42d3-a456-42661417400"));
        assert!(!valid_boot_id(""));
    }

    #[test]
    fn valid_generation_and_ticks() {
        assert!(valid_generation(GEN));
        assert!(!valid_generation("0123456789ABCDEF0123456789abcdef"));
        assert!(!valid_generation("abc"));
        assert!(valid_ticks("0"));
        assert!(valid_ticks("12345678901234567890"));
        assert!(!valid_ticks("01"));
        assert!(!valid_ticks(""));
        assert!(!valid_ticks("123456789012345678901"));
        assert!(!valid_ticks("-1"));
    }

    #[test]
    fn parses_legacy_record_without_schema() {
        let rec =
            parse_harness_record(&json!({"pid": 200, "started_at": "222", "runner_pid": 100}))
                .unwrap();
        assert!(rec.legacy());
        assert_eq!(rec.leader.pid, 200);
        assert_eq!(rec.runner.pid, 100);
        assert_eq!(rec.process_group, Some(200));
        assert_eq!(rec.generation, None);
    }

    #[test]
    fn parses_v1_process_record() {
        let rec = parse_harness_record(&v1(json!({}))).unwrap();
        assert!(!rec.legacy());
        assert_eq!(rec.containment, Containment::Process);
        assert_eq!(rec.leader.boot_id.as_deref(), Some(BOOT));
        assert_eq!(rec.runner.boot_id.as_deref(), Some(BOOT2));
        assert_eq!(rec.generation.as_deref(), Some(GEN));
    }

    #[test]
    fn parses_v1_cgroup_record() {
        let path = format!("/sys/fs/cgroup/agentctl-harness-{GEN}");
        let rec =
            parse_harness_record(&v1(json!({"containment": "cgroup", "cgroup": path}))).unwrap();
        assert_eq!(rec.containment, Containment::Cgroup);
        assert_eq!(
            rec.cgroup,
            Some(PathBuf::from(format!(
                "/sys/fs/cgroup/agentctl-harness-{GEN}"
            )))
        );
    }

    #[test]
    fn document_round_trips_through_parse() {
        let rec = parse_harness_record(&v1(json!({}))).unwrap();
        let doc = rec.document("2026-11-07T00:00:00Z");
        assert_eq!(doc["schema"], json!(HARNESS_SCHEMA));
        assert_eq!(doc["containment"], json!("process"));
        let again = parse_harness_record(&doc).unwrap();
        assert_eq!(again, rec);
    }

    #[test]
    fn rejects_non_object() {
        let err = parse_harness_record(&json!([1, 2, 3])).unwrap_err();
        assert_eq!(err.code, "harness_identity_unknown");
        assert!(err.message.contains("not an object"));
    }

    #[test]
    fn rejects_bad_pid_and_started_at() {
        for v in [
            json!({"pid": 1, "started_at": "222", "runner_pid": 100}),
            json!({"pid": 200, "runner_pid": 100}),
            json!({"pid": "200", "started_at": "222", "runner_pid": 100}),
            json!({"pid": true, "started_at": "222", "runner_pid": 100}),
            json!({"pid": 200, "started_at": "222"}),
        ] {
            assert!(parse_harness_record(&v).is_err(), "expected rejection: {v}");
        }
    }

    #[test]
    fn rejects_unsupported_schema() {
        let err = parse_harness_record(&v1(json!({"schema": "other/v9"}))).unwrap_err();
        assert!(err.message.contains("unsupported schema"));
    }

    #[test]
    fn rejects_bad_boot_generation_group_containment() {
        for extra in [
            json!({"boot_id": "not-a-uuid"}),
            json!({"runner_boot_id": "not-a-uuid"}),
            json!({"generation": "xyz"}),
            json!({"process_group": 0}),
            json!({"containment": "weird"}),
        ] {
            assert!(parse_harness_record(&v1(extra)).is_err());
        }
    }

    #[test]
    fn rejects_cgroup_path_mismatch() {
        for extra in [
            json!({"containment": "cgroup"}),
            json!({"containment": "cgroup", "cgroup": "relative/agentctl-harness-0123456789abcdef0123456789abcdef"}),
            json!({"containment": "cgroup", "cgroup": "/sys/fs/cgroup/agentctl-harness-deadbeef"}),
            json!({"containment": "cgroup", "cgroup": format!("/sys/fs/cgroup/../agentctl-harness-{GEN}")}),
        ] {
            assert!(
                parse_harness_record(&v1(extra.clone())).is_err(),
                "expected rejection: {extra:?}"
            );
        }
    }

    #[test]
    fn rejects_process_containment_with_cgroup() {
        assert!(parse_harness_record(&v1(json!({"cgroup": "/sys/fs/cgroup/x"}))).is_err());
    }

    fn fake_proc(test: &str) -> PathBuf {
        let root =
            std::env::temp_dir().join(format!("agentctl-b3-2-{}-{test}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("sys/kernel/random")).unwrap();
        root
    }

    fn stat_record(pid: i64, starttime: u64) -> String {
        let mut tail: Vec<String> = vec![
            "S".to_owned(),
            "10".to_owned(),
            "20".to_owned(),
            "20".to_owned(),
        ];
        tail.extend(std::iter::repeat_n("0".to_owned(), 15));
        tail.push(starttime.to_string());
        tail.extend(std::iter::repeat_n("0".to_owned(), 30));
        format!("{pid} (fake proc) {}\n", tail.join(" "))
    }

    fn write_stat(root: &Path, dir_pid: i64, record: &str) {
        let dir = root.join(dir_pid.to_string());
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("stat"), record).unwrap();
    }

    fn write_status(root: &Path, dir_pid: i64, tgid: i64) {
        let dir = root.join(dir_pid.to_string());
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("status"),
            format!("Pid:\t{dir_pid}\nTgid:\t{tgid}\n"),
        )
        .unwrap();
    }

    #[test]
    fn current_boot_id_reads_only_canonical_evidence() {
        let root = fake_proc("boot");
        let boot_file = root.join("sys/kernel/random/boot_id");
        std::fs::write(&boot_file, format!("{BOOT}\n")).unwrap();
        assert_eq!(current_boot_id_at(&root).unwrap(), BOOT);

        std::fs::write(&boot_file, "not-a-uuid\n").unwrap();
        let err = current_boot_id_at(&root).unwrap_err();
        assert_eq!(err.code, "runner_identity_unknown");
        assert!(err.message.contains("malformed"), "{}", err.message);

        // Over the byte limit is malformed even when the text would parse.
        std::fs::write(&boot_file, format!("{BOOT}{}\n", " ".repeat(200))).unwrap();
        assert!(current_boot_id_at(&root).is_err());

        std::fs::remove_file(&boot_file).unwrap();
        let err = current_boot_id_at(&root).unwrap_err();
        assert!(err.message.contains("cannot read"), "{}", err.message);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn read_stat_distinguishes_gone_from_malformed() {
        let root = fake_proc("stat");
        write_stat(&root, 4242, &stat_record(4242, 987654));
        let stat = read_stat_at(&root, 4242).unwrap().unwrap();
        assert_eq!(stat.pid, 4242);
        assert_eq!(stat.starttime, 987654);

        // Positive disappearance is the only `None`.
        assert_eq!(read_stat_at(&root, 7777).unwrap(), None);

        write_stat(&root, 5555, "garbage");
        let err = read_stat_at(&root, 5555).unwrap_err();
        assert_eq!(err.code, "runner_identity_unknown");
        assert!(err.message.contains("cannot parse"), "{}", err.message);

        // A record naming a different pid is malformed evidence, not `None`.
        write_stat(&root, 6666, &stat_record(9999, 1));
        assert!(read_stat_at(&root, 6666).is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn read_stat_treats_an_exited_process_record_as_gone() {
        let root = fake_proc("stat-gone");
        // An empty record is what a teardown read leaves behind; the process
        // is gone, not malformed (#1495).
        write_stat(&root, 4243, "");
        assert_eq!(read_stat_at(&root, 4243).unwrap(), None);

        // A truncated record that vanishes on re-read is a process caught
        // mid-exit, not a malformed live process.
        let mut reads: std::collections::VecDeque<std::io::Result<Vec<u8>>> =
            std::collections::VecDeque::from([
                Ok(b"4244 (fake) S 10".to_vec()),
                Err(std::io::Error::from_raw_os_error(libc::ENOENT)),
            ]);
        let gone =
            read_stat_with(4244, &mut || reads.pop_front().expect("scripted stat read")).unwrap();
        assert_eq!(gone, None);

        // A truncated record that a re-read completes is the live record.
        let mut reads: std::collections::VecDeque<std::io::Result<Vec<u8>>> =
            std::collections::VecDeque::from([
                Ok(b"4245 (fake) S 10".to_vec()),
                Ok(stat_record(4245, 777).into_bytes()),
            ]);
        let stat = read_stat_with(4245, &mut || reads.pop_front().expect("scripted stat read"))
            .unwrap()
            .unwrap();
        assert_eq!(stat.starttime, 777);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn scan_processes_skips_the_unreadable() {
        let root = fake_proc("scan");
        write_stat(&root, 4242, &stat_record(4242, 987654));
        write_stat(&root, 99, "garbage");
        std::fs::create_dir_all(root.join("55")).unwrap();
        std::fs::create_dir_all(root.join("self")).unwrap();
        let found = scan_processes_at(&root).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].pid, 4242);

        let err = scan_processes_at(&root.join("missing")).unwrap_err();
        assert!(err.message.contains("cannot list"), "{}", err.message);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn live_procfs_evidence_names_this_process() {
        let boot = current_boot_id().unwrap();
        assert!(valid_boot_id(&boot));
        let own = i64::from(std::process::id());
        let stat = read_stat(own).unwrap().unwrap();
        assert_eq!(stat.pid, own);
        assert!(scan_processes().unwrap().iter().any(|s| s.pid == own));
    }

    #[cfg(target_os = "linux")]
    fn spawn_sleep() -> std::process::Child {
        std::process::Command::new("sleep")
            .arg("10")
            .spawn()
            .expect("spawn sleep child")
    }

    #[cfg(target_os = "linux")]
    fn identity_of(pid: i64) -> ProcessIdentity {
        let stat = read_stat(pid).unwrap().unwrap();
        ProcessIdentity::new(
            pid,
            Some(stat.starttime.to_string()),
            Some(current_boot_id().unwrap()),
        )
    }

    #[cfg(target_os = "linux")]
    fn reap(child: &mut std::process::Child) {
        let _ = child.kill();
        let _ = child.wait();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn pin_requires_the_recorded_boot_and_start_tick() {
        if !pidfds_supported() {
            return;
        }
        let mut child = spawn_sleep();
        let pid = i64::from(child.id());
        let exact = identity_of(pid);

        let pinned = pin(&exact, None).unwrap();
        assert_eq!(pinned.verdict, PinVerdict::Alive);
        let process = pinned.process.unwrap();
        assert_eq!(process.pid(), pid);
        assert!(!process.exited());
        process.close();

        let stale = ProcessIdentity::new(
            pid,
            Some((exact.started_at.as_deref().unwrap().parse::<u64>().unwrap() + 1).to_string()),
            exact.boot_id.clone(),
        );
        assert_eq!(pin(&stale, None).unwrap().verdict, PinVerdict::Gone);

        let other_boot = ProcessIdentity::new(
            pid,
            exact.started_at.clone(),
            Some("00000000-0000-4000-8000-000000000000".to_owned()),
        );
        let result = pin(&other_boot, None).unwrap();
        assert_eq!(result.verdict, PinVerdict::Gone);
        assert!(result.reason.contains("earlier boot"), "{}", result.reason);

        let legacy = ProcessIdentity::new(pid, exact.started_at.clone(), None);
        assert_eq!(pin(&legacy, None).unwrap().verdict, PinVerdict::Unproven);
        let proof = |candidate: i64, _stat: &ProcessStat| candidate == pid;
        let proven = pin(&legacy, Some(&proof)).unwrap();
        assert_eq!(proven.verdict, PinVerdict::Alive);
        proven.process.unwrap().close();

        let without_start = ProcessIdentity::new(pid, None, exact.boot_id.clone());
        assert_eq!(
            pin(&without_start, None).unwrap().verdict,
            PinVerdict::Unproven
        );
        assert!(
            child.try_wait().unwrap().is_none(),
            "child must be untouched"
        );
        reap(&mut child);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn pin_a_thread_id_is_never_the_recorded_leader() {
        // A live non-leader thread id is refused by pidfd_open (EINVAL on
        // older kernels, #1938; ENOENT on Linux 7.1, #2027); pinning it must
        // prove nothing on either kernel and leave the leader untouched.
        if !pidfds_supported() {
            return;
        }
        let mut child = std::process::Command::new("python3")
            .args([
                "-c",
                "import threading, time\nthreading.Thread(target=lambda: (print(threading.get_native_id(), flush=True), time.sleep(30)), daemon=True).start()\ntime.sleep(30)\n",
            ])
            .stdout(std::process::Stdio::piped())
            .spawn()
            .expect("spawn threaded child");
        let mut line = String::new();
        {
            use std::io::BufRead;
            let stdout = child.stdout.take().expect("child stdout");
            std::io::BufReader::new(stdout)
                .read_line(&mut line)
                .expect("read thread id");
        }
        let tid: i64 = line.trim().parse().expect("thread id");
        let pid = i64::from(child.id());
        assert_ne!(tid, pid);
        let leader = identity_of(pid);
        let result = pin(
            &ProcessIdentity::new(tid, leader.started_at.clone(), leader.boot_id.clone()),
            None,
        )
        .unwrap();
        assert_eq!(result.verdict, PinVerdict::Unproven);
        assert!(result.process.is_none());
        assert!(
            child.try_wait().unwrap().is_none(),
            "child must be untouched"
        );
        reap(&mut child);
    }

    #[cfg(target_os = "linux")]
    fn threaded_child() -> (std::process::Child, i64, ProcessIdentity) {
        let mut child = std::process::Command::new("python3")
            .args([
                "-c",
                "import threading, time\nthreading.Thread(target=lambda: (print(threading.get_native_id(), flush=True), time.sleep(30)), daemon=True).start()\ntime.sleep(30)\n",
            ])
            .stdout(std::process::Stdio::piped())
            .spawn()
            .expect("spawn threaded child");
        let mut line = String::new();
        {
            use std::io::BufRead;
            let stdout = child.stdout.take().expect("child stdout");
            std::io::BufReader::new(stdout)
                .read_line(&mut line)
                .expect("read thread id");
        }
        let tid: i64 = line.trim().parse().expect("thread id");
        let leader = identity_of(i64::from(child.id()));
        (child, tid, leader)
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn pin_einval_with_malformed_or_unreadable_stat_raises_unknown() {
        // EINVAL must not swallow a procfs read error as death (#1938 review).
        if !pidfds_supported() {
            return;
        }
        let (mut child, tid, leader) = threaded_child();
        let identity = ProcessIdentity::new(tid, leader.started_at.clone(), leader.boot_id.clone());
        for (name, contents) in [
            ("malformed", Some("not a stat record")),
            ("unreadable", None),
        ] {
            let root = fake_proc(name);
            std::fs::write(
                root.join("sys/kernel/random/boot_id"),
                format!("{}\n", current_boot_id().unwrap()),
            )
            .unwrap();
            write_stat(&root, tid, contents.unwrap_or(""));
            if contents.is_none() {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(
                    root.join(tid.to_string()).join("stat"),
                    std::fs::Permissions::from_mode(0o000),
                )
                .unwrap();
            }
            let err = pin_at(&root, &identity, None).unwrap_err();
            assert_eq!(err.code, "runner_identity_unknown", "{name}: {err}");
            let _ = std::fs::remove_dir_all(&root);
        }
        assert!(
            child.try_wait().unwrap().is_none(),
            "child must be untouched"
        );
        reap(&mut child);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn stop_process_refuses_a_live_exact_match_under_einval() {
        // The thread id shares its leader's start ticks, so procfs shows a
        // live exact match pidfd_open refuses: unproven, never signalled.
        if !pidfds_supported() {
            return;
        }
        let (mut child, tid, leader) = threaded_child();
        let identity = ProcessIdentity::new(tid, leader.started_at.clone(), leader.boot_id.clone());
        // Fake procfs shows the live exact record for the refused number.
        let root = fake_proc("stop-einval");
        std::fs::write(
            root.join("sys/kernel/random/boot_id"),
            format!("{}\n", current_boot_id().unwrap()),
        )
        .unwrap();
        write_stat(
            &root,
            tid,
            &stat_record(tid, leader.started_at.as_deref().unwrap().parse().unwrap()),
        );
        let err =
            stop_process_at(&root, &identity, Duration::ZERO, None, None, "runner").unwrap_err();
        assert_eq!(err.code, "runner_identity_unproven");
        let _ = std::fs::remove_dir_all(&root);
        assert!(
            child.try_wait().unwrap().is_none(),
            "child must be untouched"
        );
        reap(&mut child);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn pin_refused_pidfd_verdicts_do_not_depend_on_the_kernel_errno() {
        // The refusal errno is forced through the opener seam, so these
        // verdicts hold on a kernel answering EINVAL and on one answering
        // ENOENT alike (#2027): death needs procfs to show no such task.
        if !pidfds_supported() {
            return;
        }
        let boot = current_boot_id().unwrap();
        let enoent = |_: i64| Err(std::io::Error::from_raw_os_error(libc::ENOENT));
        let einval = |_: i64| Err(std::io::Error::from_raw_os_error(libc::EINVAL));
        let fake_with = |test: &str, record: Option<(i64, u64)>, tgid: Option<i64>| {
            let root = fake_proc(test);
            std::fs::write(root.join("sys/kernel/random/boot_id"), format!("{boot}\n")).unwrap();
            if let Some((pid, ticks)) = record {
                write_stat(&root, pid, &stat_record(pid, ticks));
            }
            if let Some(tgid) = tgid {
                write_status(&root, 4242, tgid);
            }
            root
        };
        let identity = ProcessIdentity::new(4242, Some("777".to_owned()), Some(boot.clone()));
        for (name, open) in [
            (
                "enoent",
                &enoent as &dyn Fn(i64) -> std::io::Result<Option<OwnedFd>>,
            ),
            (
                "einval",
                &einval as &dyn Fn(i64) -> std::io::Result<Option<OwnedFd>>,
            ),
        ] {
            // Still in procfs: unproven, never gone.
            let root = fake_with(&format!("refused-{name}-present"), Some((4242, 777)), None);
            let result = pin_impl(&root, &identity, None, open).unwrap();
            assert_eq!(result.verdict, PinVerdict::Unproven, "{name}");
            assert!(result.process.is_none(), "{name}");
            let _ = std::fs::remove_dir_all(&root);
            // Absent from procfs: the recorded generation is gone.
            let root = fake_with(&format!("refused-{name}-absent"), None, None);
            let result = pin_impl(&root, &identity, None, open).unwrap();
            assert_eq!(result.verdict, PinVerdict::Gone, "{name}");
            let _ = std::fs::remove_dir_all(&root);
            // Malformed procfs evidence raises, never certifies.
            let root = fake_with(&format!("refused-{name}-malformed"), None, None);
            write_stat(&root, 4242, "not a stat record");
            let err = pin_impl(&root, &identity, None, open).unwrap_err();
            assert_eq!(err.code, "runner_identity_unknown", "{name}: {err}");
            let _ = std::fs::remove_dir_all(&root);
        }
        // EINVAL with a thread in procfs (Tgid != Pid) stays unproven even
        // when the thread's ticks differ from the recorded leader's.
        let root = fake_with("refused-einval-thread", Some((4242, 999)), Some(1111));
        let result = pin_impl(&root, &identity, None, &einval).unwrap();
        assert_eq!(result.verdict, PinVerdict::Unproven);
        let _ = std::fs::remove_dir_all(&root);
        // EINVAL with a newer leader under the number keeps certifying gone.
        let root = fake_with("refused-einval-newer", Some((4242, 999)), Some(4242));
        let result = pin_impl(&root, &identity, None, &einval).unwrap();
        assert_eq!(result.verdict, PinVerdict::Gone);
        let _ = std::fs::remove_dir_all(&root);
        // EINVAL with a malformed status (no readable Tgid) falls back to
        // the ticks compare: a newer leader under the number is gone.
        let root = fake_with("refused-einval-bad-status", Some((4242, 999)), None);
        std::fs::write(root.join("4242").join("status"), "not a status record\n").unwrap();
        let result = pin_impl(&root, &identity, None, &einval).unwrap();
        assert_eq!(result.verdict, PinVerdict::Gone);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn stop_process_refuses_a_live_exact_match_under_enoent() {
        // Forced ENOENT with a live exact match in procfs: unproven, and no
        // signal is ever attempted through this seam (#2027).
        if !pidfds_supported() {
            return;
        }
        let root = fake_proc("stop-enoent");
        std::fs::write(
            root.join("sys/kernel/random/boot_id"),
            format!("{}\n", current_boot_id().unwrap()),
        )
        .unwrap();
        write_stat(&root, 4242, &stat_record(4242, 777));
        let identity = ProcessIdentity::new(
            4242,
            Some("777".to_owned()),
            Some(current_boot_id().unwrap()),
        );
        let enoent = |_: i64| Err(std::io::Error::from_raw_os_error(libc::ENOENT));
        let err = stop_impl(
            &root,
            &identity,
            Duration::ZERO,
            None,
            None,
            "runner",
            &enoent,
        )
        .unwrap_err();
        assert_eq!(err.code, "runner_identity_unproven");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_reaped_session_leader_whose_session_lives_on_pins_gone() {
        // Real kernel: a reaped session leader EINVALs pidfd_open while its
        // session survives; pin certifies gone from procfs (#1938 review).
        if !pidfds_supported() {
            return;
        }
        let mut leader = std::process::Command::new("setsid")
            .args([
                "python3",
                "-c",
                "import subprocess, sys, time\nchild = subprocess.Popen([sys.executable, '-c', 'import time; time.sleep(30)'])\nprint(child.pid, flush=True)\ntime.sleep(30)\n",
            ])
            .stdout(std::process::Stdio::piped())
            .spawn()
            .expect("spawn session leader");
        let mut line = String::new();
        {
            use std::io::BufRead;
            let stdout = leader.stdout.take().expect("leader stdout");
            std::io::BufReader::new(stdout)
                .read_line(&mut line)
                .expect("read session child");
        }
        let session_child: i64 = line.trim().parse().expect("session child pid");
        let identity = identity_of(i64::from(leader.id()));
        leader.kill().unwrap();
        leader.wait().unwrap();
        let result = pin(&identity, None).unwrap();
        assert_eq!(result.verdict, PinVerdict::Gone);
        assert!(result.process.is_none());
        // SAFETY: the session child is this test's own descendant.
        assert_eq!(unsafe { libc::kill(session_child as libc::pid_t, 0) }, 0);
        // SAFETY: same descendant, now cleaned up.
        unsafe { libc::kill(session_child as libc::pid_t, libc::SIGKILL) };
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_skipped_cgroup_member_is_reported_remaining_and_never_signalled() {
        // A cgroup member pidfd_open refuses (a thread id) stays remaining.
        if !pidfds_supported() {
            return;
        }
        let (mut child, tid, _leader) = threaded_child();
        let root = std::env::temp_dir().join(format!(
            "agentctl-cgroup-skip-{}-{}",
            std::process::id(),
            tid
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("cgroup.events"), "populated 1\n").unwrap();
        std::fs::write(root.join("cgroup.procs"), format!("{tid}\n")).unwrap();
        let (killed, remaining) = kill_cgroup_at(
            Path::new(PROC),
            &root,
            Instant::now() + Duration::from_millis(200),
        )
        .unwrap();
        assert_eq!(killed, 1);
        assert!(
            remaining
                .iter()
                .any(|item| item.contains(&format!("pid {tid}"))),
            "{remaining:?}"
        );
        assert!(
            child.try_wait().unwrap().is_none(),
            "child must be untouched"
        );
        let _ = std::fs::remove_dir_all(&root);
        reap(&mut child);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn pin_rejects_invalid_recorded_values() {
        for identity in [
            ProcessIdentity::new(1, Some("1".to_owned()), Some(BOOT.to_owned())),
            ProcessIdentity::new(4242, Some("1".to_owned()), Some("nope".to_owned())),
            // The boot check runs before the ticks check (as in Python), so
            // the unreadable-ticks case needs this host's real boot identity.
            ProcessIdentity::new(
                4242,
                Some("01".to_owned()),
                Some(current_boot_id().unwrap()),
            ),
        ] {
            assert_eq!(
                pin(&identity, None).unwrap().verdict,
                PinVerdict::Unproven,
                "identity: {identity:?}"
            );
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn stop_process_never_signals_a_reused_pid_or_an_earlier_boot() {
        if !pidfds_supported() {
            return;
        }
        let mut child = spawn_sleep();
        let pid = i64::from(child.id());
        let exact = identity_of(pid);
        for recorded in [
            ProcessIdentity::new(
                pid,
                Some(
                    (exact.started_at.as_deref().unwrap().parse::<u64>().unwrap() - 1).to_string(),
                ),
                exact.boot_id.clone(),
            ),
            ProcessIdentity::new(
                pid,
                exact.started_at.clone(),
                Some("00000000-0000-4000-8000-000000000000".to_owned()),
            ),
        ] {
            assert!(!stop_process(&recorded, Duration::ZERO, None, None, "runner").unwrap());
        }
        std::thread::sleep(Duration::from_millis(50));
        assert!(
            child.try_wait().unwrap().is_none(),
            "child must be untouched"
        );
        reap(&mut child);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn stop_process_terminates_then_kills_through_the_pidfd() {
        use std::io::BufRead as _;
        use std::os::unix::process::ExitStatusExt as _;
        if !pidfds_supported() {
            return;
        }
        // A cooperative child dies on SIGTERM.
        let mut coop = spawn_sleep();
        let coop_identity = identity_of(i64::from(coop.id()));
        assert!(
            stop_process(&coop_identity, Duration::from_secs(2), None, None, "runner").unwrap()
        );
        assert_eq!(coop.wait().unwrap().signal(), Some(libc::SIGTERM));

        // A stubborn child ignores SIGTERM and dies on SIGKILL after grace.
        let mut stubborn = std::process::Command::new("bash")
            .args([
                "-c",
                "trap '' TERM; echo ready; while true; do sleep 1; done",
            ])
            .stdout(std::process::Stdio::piped())
            .spawn()
            .expect("spawn stubborn child");
        let mut line = String::new();
        std::io::BufReader::new(stubborn.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        assert_eq!(line.trim(), "ready");
        let stubborn_identity = identity_of(i64::from(stubborn.id()));
        let started = Instant::now();
        assert!(stop_process(
            &stubborn_identity,
            Duration::from_millis(300),
            None,
            Some(Duration::from_secs(5)),
            "runner"
        )
        .unwrap());
        assert_eq!(stubborn.wait().unwrap().signal(), Some(libc::SIGKILL));
        assert!(started.elapsed() >= Duration::from_millis(300));
    }

    #[cfg(target_os = "linux")]
    fn spawn_session_sleep() -> std::process::Child {
        std::process::Command::new("setsid")
            .args(["sleep", "10"])
            .spawn()
            .expect("spawn session leader")
    }

    #[cfg(target_os = "linux")]
    fn harness_record(leader: ProcessIdentity, session: i64, generation: &str) -> HarnessRecord {
        HarnessRecord {
            runner: ProcessIdentity::new(1, Some("1".to_owned()), Some(current_boot_id().unwrap())),
            leader,
            process_group: Some(session),
            generation: Some(generation.to_owned()),
            containment: Containment::Process,
            cgroup: None,
        }
    }

    #[cfg(target_os = "linux")]
    fn process_gone(pid: i64) -> bool {
        read_stat(pid).map_or(true, |stat| {
            stat.is_none_or(|stat| DEAD_STATES.contains(&stat.state.as_str()))
        })
    }

    #[cfg(target_os = "linux")]
    fn wait_gone(pid: i64) -> bool {
        // A hang backstop, never a verdict on speed (#2593): it returns as soon as the
        // process is gone.
        let deadline = Instant::now() + Duration::from_secs(120);
        while Instant::now() < deadline {
            if process_gone(pid) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        process_gone(pid)
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn child_handle_signals_only_its_unreaped_child() {
        use std::os::unix::process::ExitStatusExt as _;
        let mut child = spawn_sleep();
        let pid = i64::from(child.id());
        let exact = identity_of(pid);
        let handle = ChildHandle::new(
            pid,
            exact.started_at.as_deref().unwrap().parse().unwrap(),
            || false,
        );
        assert!(!handle.exited());
        assert!(handle.send(libc::SIGTERM));
        assert!(handle.wait(Some(Duration::from_secs(2))));
        handle.close();
        assert_eq!(child.wait().unwrap().signal(), Some(libc::SIGTERM));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn cgroup_discovery_and_fake_kill_file() {
        let root = fake_proc("cgroup");
        let mount = root.join("cg");
        std::fs::create_dir_all(mount.join("user.slice/session.scope")).unwrap();
        std::fs::create_dir_all(root.join("self")).unwrap();
        std::fs::write(
            root.join("self/mountinfo"),
            format!(
                "36 35 0:32 / {} rw,relatime - cgroup2 cgroup rw\n",
                mount.display()
            ),
        )
        .unwrap();
        std::fs::write(root.join("self/cgroup"), "0::/user.slice/session.scope\n").unwrap();
        assert_eq!(
            own_cgroup_directory_at(&root),
            Some(mount.join("user.slice/session.scope"))
        );
        assert_eq!(
            cgroup_relative_at(&root, &mount.join("user.slice/session.scope")).as_deref(),
            Some("/user.slice/session.scope")
        );
        assert_eq!(cgroup_relative_at(&root, &root.join("outside")), None);
        assert_eq!(cgroup_mode_from(None).unwrap(), CgroupMode::Off);
        assert_eq!(
            cgroup_mode_from(Some("require")).unwrap(),
            CgroupMode::Require
        );
        assert_eq!(
            cgroup_mode_from(Some("sometimes")).unwrap_err().code,
            "invalid_cgroup_mode"
        );

        // A populated fake cgroup receives the kill write; its (fake)
        // membership is reported remaining because populated stays 1.
        let owned = mount.join(format!("{CGROUP_PREFIX}{GEN}"));
        std::fs::create_dir_all(&owned).unwrap();
        let me = std::process::id();
        std::fs::write(owned.join("cgroup.events"), "populated 1\n").unwrap();
        std::fs::write(owned.join("cgroup.procs"), format!("{me}\n")).unwrap();
        std::fs::write(owned.join("cgroup.kill"), "").unwrap();
        let (named, remaining) =
            kill_cgroup_at(&root, &owned, Instant::now() + Duration::from_millis(50)).unwrap();
        assert_eq!(named, 1);
        assert_eq!(
            std::fs::read_to_string(owned.join("cgroup.kill")).unwrap(),
            "1\n"
        );
        assert_eq!(remaining.len(), 1);
        assert!(remaining[0].contains(&format!("pid {me}")), "{remaining:?}");

        // An empty fake cgroup names nobody and reports nobody.
        std::fs::write(owned.join("cgroup.events"), "populated 0\n").unwrap();
        let (_named, remaining) =
            kill_cgroup_at(&root, &owned, Instant::now() + Duration::from_millis(50)).unwrap();
        assert!(remaining.is_empty());
        assert_eq!(
            kill_cgroup_at(&root, &root.join("missing"), Instant::now()).unwrap(),
            (0, Vec::new())
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn cgroup_events_without_empty_proof_reports_remaining() {
        // Unreadable or malformed cgroup.events never reads as empty (#1952).
        // A directory in place of the file forces a non-ENOENT read error
        // without depending on permissions. Non-empty fake directories
        // would survive rmdir in any case, so their decisive evidence is
        // the remaining report; the bare live directory below is decisive
        // on removal itself.
        let root = fake_proc("cgroup-events-remaining");
        let me = std::process::id();
        let make = |name: &str| {
            let directory = root.join(name);
            std::fs::create_dir_all(&directory).unwrap();
            directory
        };
        let kill = |directory: &Path| {
            kill_cgroup_at(&root, directory, Instant::now() + Duration::from_millis(50)).unwrap()
        };
        let synthetic =
            |directory: &Path| vec![format!("cgroup {} (not proven empty)", directory.display())];

        let named = make("unreadable-named");
        std::fs::create_dir_all(named.join("cgroup.events")).unwrap();
        std::fs::write(named.join("cgroup.procs"), format!("{me}\n")).unwrap();
        std::fs::write(named.join("cgroup.kill"), "").unwrap();
        let (killed, remaining) = kill(&named);
        assert_eq!(killed, 1);
        assert_eq!(
            std::fs::read_to_string(named.join("cgroup.kill")).unwrap(),
            "1\n"
        );
        assert_eq!(remaining, vec![format!("pid {me} in {}", named.display())]);
        let mut report = CleanupReport::new(Containment::Cgroup);
        report.remaining = remaining;
        assert!(!report.complete());
        assert!(named.is_dir());

        for name in ["unreadable-empty", "unreadable-procs"] {
            let directory = make(name);
            std::fs::create_dir_all(directory.join("cgroup.events")).unwrap();
            if name == "unreadable-procs" {
                std::fs::create_dir_all(directory.join("cgroup.procs")).unwrap();
            } else {
                std::fs::write(directory.join("cgroup.procs"), "").unwrap();
            }
            assert_eq!(kill(&directory), (0, synthetic(&directory)));
            assert!(directory.is_dir());
        }

        let missing_key = make("missing-populated");
        std::fs::write(missing_key.join("cgroup.events"), "frozen 0\n").unwrap();
        std::fs::write(missing_key.join("cgroup.procs"), format!("{me}\n")).unwrap();
        std::fs::write(missing_key.join("cgroup.kill"), "").unwrap();
        let (killed, remaining) = kill(&missing_key);
        assert_eq!(killed, 1);
        assert_eq!(
            std::fs::read_to_string(missing_key.join("cgroup.kill")).unwrap(),
            "1\n"
        );
        assert_eq!(
            remaining,
            vec![format!("pid {me} in {}", missing_key.display())]
        );

        for (name, events) in [
            ("malformed", Some("populated 2\n")),
            ("populated-empty-procs", Some("populated 1\n")),
            ("live-without-events", None),
        ] {
            let directory = make(name);
            if let Some(events) = events {
                std::fs::write(directory.join("cgroup.events"), events).unwrap();
            }
            std::fs::write(directory.join("cgroup.procs"), "").unwrap();
            assert_eq!(kill(&directory), (0, synthetic(&directory)));
        }

        // Exactly one populated key: neither order may pick a winner.
        for (name, events) in [
            ("duplicate-1-0", "populated 1\npopulated 0\n"),
            ("duplicate-0-1", "populated 0\npopulated 1\n"),
            ("duplicate-0-0", "populated 0\npopulated 0\n"),
        ] {
            let directory = make(name);
            std::fs::write(directory.join("cgroup.events"), events).unwrap();
            std::fs::write(directory.join("cgroup.procs"), "").unwrap();
            assert_eq!(cgroup_populated_verdict(&directory), None);
            assert_eq!(kill(&directory), (0, synthetic(&directory)));
        }

        let invalid = make("invalid-utf8");
        std::fs::write(invalid.join("cgroup.events"), b"populated 0\n\xff\n").unwrap();
        std::fs::write(invalid.join("cgroup.procs"), "").unwrap();
        assert_eq!(cgroup_populated_verdict(&invalid), None);
        assert_eq!(kill(&invalid), (0, synthetic(&invalid)));

        // Malformed member tokens name nobody and never abort cleanup;
        // the valid member is still named.
        let malformed_procs = make("malformed-procs");
        std::fs::write(malformed_procs.join("cgroup.events"), "frozen 0\n").unwrap();
        std::fs::write(
            malformed_procs.join("cgroup.procs"),
            format!(
                "² {me} 0 2147483648 {} {}\n",
                "9".repeat(5000),
                "0".repeat(5000)
            ),
        )
        .unwrap();
        std::fs::write(malformed_procs.join("cgroup.kill"), "").unwrap();
        assert_eq!(
            kill(&malformed_procs),
            (
                1,
                vec![format!("pid {me} in {}", malformed_procs.display())]
            )
        );

        // A bare directory is decisive on removal: rmdir would remove it.
        let bare = make("bare-live");
        assert_eq!(kill(&bare), (0, synthetic(&bare)));
        assert!(bare.is_dir());

        // A transient read error is waited out, not reported incomplete
        // early.
        let transient = make("transient-events");
        std::fs::create_dir_all(transient.join("cgroup.events")).unwrap();
        std::fs::write(transient.join("cgroup.procs"), format!("{me}\n")).unwrap();
        std::fs::write(transient.join("cgroup.kill"), "").unwrap();
        let recovering = transient.clone();
        let timer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            std::fs::remove_dir(recovering.join("cgroup.events")).unwrap();
            std::fs::write(recovering.join("cgroup.events"), "populated 0\n").unwrap();
        });
        assert_eq!(
            kill_cgroup_at(&root, &transient, Instant::now() + Duration::from_secs(5)).unwrap(),
            (1, Vec::new())
        );
        timer.join().unwrap();

        let empty = make("populated-zero");
        std::fs::write(empty.join("cgroup.events"), "populated 0\n").unwrap();
        std::fs::write(empty.join("cgroup.procs"), format!("{me}\n")).unwrap();
        assert_eq!(kill(&empty), (1, Vec::new()));
        assert_eq!(kill(&root.join("missing")), (0, Vec::new()));
        let not_directory = root.join("not-a-directory");
        std::fs::write(&not_directory, "").unwrap();
        assert_eq!(kill(&not_directory), (0, synthetic(&not_directory)));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn finish_refuses_a_cgroup_not_proven_empty() {
        // finish keeps the leader handle until cgroup.events proves
        // empty (#1952).
        fn finished(root: &Path, directory: &Path) -> OwnedHarnessProcess {
            let mut child = std::process::Command::new("sleep")
                .arg("0")
                .spawn()
                .expect("spawn finished child");
            let pid = i64::from(child.id());
            let status = child.wait().unwrap();
            let mut record = harness_record(
                ProcessIdentity::new(pid, Some("1".to_owned()), Some(BOOT.to_owned())),
                pid,
                GEN,
            );
            record.containment = Containment::Cgroup;
            record.cgroup = Some(directory.to_path_buf());
            let mut proc = OwnedHarnessProcess::unbound(child, root.to_path_buf());
            proc.returncode = Some(status);
            proc.bind(
                record,
                ProcessHandle::Child(ChildHandle::new(pid, 1, || true)),
            );
            proc
        }

        let root = fake_proc("cgroup-finish");
        let directory = root.join("cgroup");
        std::fs::create_dir_all(directory.join("cgroup.events")).unwrap();
        let mut proc = finished(&root, &directory);
        assert!(!proc.finish());
        assert!(proc.leader_handle.is_some() && directory.is_dir());
        // A live directory without cgroup.events is not the gone case.
        std::fs::remove_dir(directory.join("cgroup.events")).unwrap();
        assert!(!proc.finish());
        assert!(proc.leader_handle.is_some() && directory.is_dir());
        std::fs::write(directory.join("cgroup.events"), "populated 0\n").unwrap();
        assert!(proc.finish());
        assert!(proc.leader_handle.is_none());

        let mut proc = finished(&root, &root.join("missing"));
        assert!(proc.finish());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn tree_alive_refuses_duplicate_or_unreadable_populated() {
        // tree_alive shares the cleanup parser: no duplicate winner, no
        // raw decode error (#1952).
        let root = fake_proc("cgroup-tree-alive");
        std::fs::write(root.join("sys/kernel/random/boot_id"), format!("{BOOT}\n")).unwrap();
        let directory = root.join("cgroup");
        std::fs::create_dir_all(&directory).unwrap();
        let mut record = harness_record(
            ProcessIdentity::new(1, Some("1".to_owned()), Some(BOOT.to_owned())),
            1,
            GEN,
        );
        record.generation = None;
        record.containment = Containment::Cgroup;
        record.cgroup = Some(directory.clone());
        for events in [
            b"populated 1\npopulated 0\n".as_slice(),
            b"populated 0\npopulated 1\n".as_slice(),
            b"populated 0\n\xff\n".as_slice(),
        ] {
            std::fs::write(directory.join("cgroup.events"), events).unwrap();
            assert_eq!(
                tree_alive_at(&root, &record).unwrap_err().code,
                "harness_identity_unknown"
            );
        }
        std::fs::write(directory.join("cgroup.events"), "populated 0\n").unwrap();
        assert_eq!(tree_alive_at(&root, &record).unwrap(), None);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn kill_tree_refuses_legacy_and_ignores_an_earlier_boot() {
        let mut child = spawn_sleep();
        let pid = i64::from(child.id());
        let exact = identity_of(pid);
        let session = read_stat(pid).unwrap().unwrap().session;

        let legacy = HarnessRecord {
            containment: Containment::Legacy,
            ..harness_record(exact.clone(), session, GEN)
        };
        let err = kill_harness_tree(&legacy, None, false, false, Some(Duration::from_secs(1)))
            .unwrap_err();
        assert_eq!(err.code, "harness_identity_legacy");

        let earlier = harness_record(
            ProcessIdentity::new(
                pid,
                exact.started_at.clone(),
                Some("00000000-0000-4000-8000-000000000000".to_owned()),
            ),
            session,
            GEN,
        );
        let report =
            kill_harness_tree(&earlier, None, false, false, Some(Duration::from_secs(1))).unwrap();
        assert!(
            report.complete() && report.killed == 0,
            "{}",
            report.describe()
        );
        assert!(
            child.try_wait().unwrap().is_none(),
            "child must be untouched"
        );
        reap(&mut child);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_recycled_session_number_is_never_signalled() {
        if !pidfds_supported() {
            return;
        }
        let mut child = spawn_session_sleep();
        let pid = i64::from(child.id());
        let exact = identity_of(pid);
        let stale = ProcessIdentity::new(
            pid,
            Some((exact.started_at.as_deref().unwrap().parse::<u64>().unwrap() - 1).to_string()),
            exact.boot_id.clone(),
        );
        let record = harness_record(stale, pid, GEN);
        let report =
            kill_harness_tree(&record, None, false, false, Some(Duration::from_secs(1))).unwrap();
        assert!(
            report.complete() && report.killed == 0,
            "{}",
            report.describe()
        );
        assert!(
            report
                .unproven
                .iter()
                .any(|entry| entry.contains(&format!("pid {pid}"))),
            "{:?}",
            report.unproven
        );
        std::thread::sleep(Duration::from_millis(50));
        assert!(
            child.try_wait().unwrap().is_none(),
            "child must be untouched"
        );
        reap(&mut child);
    }

    #[cfg(target_os = "linux")]
    fn spawn_long_session_sleep(generation: Option<&str>) -> std::process::Child {
        let mut command = std::process::Command::new("setsid");
        command.args(["sleep", "300"]).env_remove(GENERATION_ENV);
        if let Some(generation) = generation {
            command.env(GENERATION_ENV, generation);
        }
        let child = command.spawn().expect("spawn session sleep");
        let pid = i64::from(child.id());
        // Wait until setsid has taken its session; a hang backstop (#2593).
        let deadline = Instant::now() + Duration::from_secs(120);
        while Instant::now() < deadline {
            if read_stat(pid)
                .ok()
                .flatten()
                .is_some_and(|stat| stat.session == pid)
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(read_stat(pid).unwrap().unwrap().session, pid);
        child
    }

    #[cfg(target_os = "linux")]
    fn reaped_leader_and_generation_candidate() -> (std::process::Child, HarnessRecord) {
        // A reaped leader and one live sleep carrying only this turn's generation.
        let mut leader = spawn_long_session_sleep(None);
        let leader_pid = i64::from(leader.id());
        let identity = identity_of(leader_pid);
        let generation = random_generation().unwrap();
        let candidate = spawn_long_session_sleep(Some(&generation));
        leader.kill().unwrap();
        leader.wait().unwrap();
        let record = harness_record(identity, leader_pid, &generation);
        (candidate, record)
    }

    #[cfg(target_os = "linux")]
    fn assert_untouched(child: &mut std::process::Child) {
        assert!(
            child.try_wait().unwrap().is_none(),
            "child must be untouched"
        );
        let stat = read_stat(i64::from(child.id())).unwrap().unwrap();
        assert!(
            !["T", "t", "Z", "X", "x"].contains(&stat.state.as_str()),
            "{stat:?}"
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn an_unprovable_generation_member_is_listed_once_and_never_signalled() {
        // #1953: a pidfd refusal names the candidate; repeat rounds do not
        // duplicate it, and the cleanup still reads complete.
        if !pidfds_supported() {
            return;
        }
        let (mut candidate, record) = reaped_leader_and_generation_candidate();
        let candidate_pid = i64::from(candidate.id());
        let refuse = move |pid: i64| {
            if pid == candidate_pid {
                Err(std::io::Error::from_raw_os_error(libc::EINVAL))
            } else {
                open_pidfd(pid)
            }
        };
        let report = kill_harness_tree_impl(
            Path::new(PROC),
            &record,
            None,
            false,
            false,
            Some(Duration::from_secs(120)),
            &refuse,
        )
        .unwrap();
        assert!(
            report.complete() && report.killed == 0,
            "{}",
            report.describe()
        );
        assert_eq!(
            report.unproven,
            vec![format!(
                "pid {candidate_pid} (generation proof; pid {candidate_pid} cannot be pinned: \
                 pidfd_open refused the number)"
            )]
        );
        assert_untouched(&mut candidate);
        reap(&mut candidate);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_transient_pidfd_refusal_pinned_by_a_later_round_is_not_listed() {
        // #1953: a refusal the no-leader round then pins and kills is not
        // unproven; this is also the fully proven cleanup with no unproven.
        use std::os::unix::process::ExitStatusExt as _;
        use std::sync::atomic::{AtomicUsize, Ordering};
        if !pidfds_supported() {
            return;
        }
        let (mut candidate, record) = reaped_leader_and_generation_candidate();
        let candidate_pid = i64::from(candidate.id());
        let attempts = AtomicUsize::new(0);
        let refuse_first = |pid: i64| {
            if pid == candidate_pid && attempts.fetch_add(1, Ordering::SeqCst) == 0 {
                return Err(std::io::Error::from_raw_os_error(libc::EINVAL));
            }
            open_pidfd(pid)
        };
        let report = kill_harness_tree_impl(
            Path::new(PROC),
            &record,
            None,
            false,
            false,
            Some(Duration::from_secs(120)),
            &refuse_first,
        )
        .unwrap();
        assert!(attempts.load(Ordering::SeqCst) >= 2);
        assert!(
            report.complete() && report.killed == 1,
            "{}",
            report.describe()
        );
        assert!(report.unproven.is_empty(), "{:?}", report.unproven);
        assert_eq!(candidate.wait().unwrap().signal(), Some(libc::SIGKILL));
        reap(&mut candidate);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_candidate_proven_gone_at_the_pin_is_not_listed() {
        // #1953: no such process at the pidfd is positive death, not unproven.
        if !pidfds_supported() {
            return;
        }
        let (mut candidate, record) = reaped_leader_and_generation_candidate();
        let candidate_pid = i64::from(candidate.id());
        let gone = move |pid: i64| {
            if pid == candidate_pid {
                Ok(None)
            } else {
                open_pidfd(pid)
            }
        };
        let report = kill_harness_tree_impl(
            Path::new(PROC),
            &record,
            None,
            false,
            false,
            Some(Duration::from_secs(120)),
            &gone,
        )
        .unwrap();
        assert!(
            report.complete() && report.killed == 0 && report.unproven.is_empty(),
            "{}",
            report.describe()
        );
        assert_untouched(&mut candidate);
        reap(&mut candidate);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn an_unprovable_recorded_leader_is_listed_once() {
        // #1953: one recorded-leader entry, not that plus a session remnant.
        if !pidfds_supported() {
            return;
        }
        let mut leader = spawn_long_session_sleep(None);
        let leader_pid = i64::from(leader.id());
        let record = HarnessRecord {
            generation: None,
            ..harness_record(identity_of(leader_pid), leader_pid, GEN)
        };
        let refuse = move |pid: i64| {
            if pid == leader_pid {
                Err(std::io::Error::from_raw_os_error(libc::EINVAL))
            } else {
                open_pidfd(pid)
            }
        };
        let report = kill_harness_tree_impl(
            Path::new(PROC),
            &record,
            None,
            false,
            false,
            Some(Duration::from_secs(120)),
            &refuse,
        )
        .unwrap();
        assert!(
            report.complete() && report.killed == 0,
            "{}",
            report.describe()
        );
        assert_eq!(
            report.unproven,
            vec![format!(
                "pid {leader_pid} (recorded leader; pid {leader_pid} cannot be pinned: \
                 pidfd_open refused the number)"
            )]
        );
        assert_untouched(&mut leader);
        reap(&mut leader);
    }

    #[cfg(target_os = "linux")]
    fn unproven_member_entry(result: MemberPin) -> String {
        match result {
            MemberPin::Unproven(entry) => entry,
            other => panic!("expected an unproven member, got {other:?}"),
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn pin_member_lists_changed_vanished_and_malformed_evidence() {
        // #1953: a real child through a fake procfs; every refusal is an
        // entry, never a raised census.
        if !pidfds_supported() {
            return;
        }
        let mut child = spawn_long_session_sleep(None);
        let pid = i64::from(child.id());
        let stat = read_stat(pid).unwrap().unwrap();
        let record = HarnessRecord {
            generation: None,
            ..harness_record(identity_of(pid), 4242, GEN)
        };
        let root = fake_proc("pin-member-unproven");
        std::fs::write(
            root.join("sys/kernel/random/boot_id"),
            format!("{}\n", current_boot_id().unwrap()),
        )
        .unwrap();
        // Same starttime in another session (the fake record's session is 20).
        write_stat(&root, pid, &stat_record(pid, stat.starttime));
        assert_eq!(
            unproven_member_entry(pin_member_impl(
                &root,
                &stat,
                Proof::Session,
                &record,
                &open_pidfd,
            )),
            format!("pid {pid} (session proof; its session changed after it was pinned)")
        );
        // Absent from procfs while its real pidfd is live.
        std::fs::remove_file(root.join(pid.to_string()).join("stat")).unwrap();
        assert_eq!(
            unproven_member_entry(pin_member_impl(
                &root,
                &stat,
                Proof::Session,
                &record,
                &open_pidfd,
            )),
            format!(
                "pid {pid} (session proof; pid {pid} vanished from procfs while its pidfd was open)"
            )
        );
        write_stat(&root, pid, "not a stat record");
        assert_eq!(
            unproven_member_entry(pin_member_impl(
                &root,
                &stat,
                Proof::Session,
                &record,
                &open_pidfd,
            )),
            format!("pid {pid} (session proof; cannot parse runner process {pid} identity)")
        );
        assert_untouched(&mut child);
        reap(&mut child);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn external_cleanup_reaches_session_and_generation_members() {
        use std::os::unix::process::ExitStatusExt as _;
        if !pidfds_supported() {
            return;
        }
        const TREE_GEN: &str = "fedcba9876543210fedcba9876543210";
        let root = std::env::temp_dir().join(format!("agentctl-b3-5-{}-tree", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let out = root.join("pids");
        let mut leader = std::process::Command::new("setsid")
            .args([
                "bash",
                "-c",
                "sleep 10 & c1=$!; setsid sleep 10 & c2=$!; printf '%s %s %s\n' \"$$\" \"$c1\" \"$c2\" > \"$1\"; wait",
                "bash",
                out.to_string_lossy().as_ref(),
            ])
            .env(GENERATION_ENV, TREE_GEN)
            .spawn()
            .expect("spawn tree leader");
        let mut pids = Vec::new();
        // Wait for the tree to publish its PIDs; the bound only reports a hang (#2593).
        let deadline = Instant::now() + Duration::from_secs(120);
        while Instant::now() < deadline {
            if let Ok(text) = std::fs::read_to_string(&out) {
                pids = text
                    .split_whitespace()
                    .filter_map(|item| item.parse::<i64>().ok())
                    .collect();
                if pids.len() == 3 {
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(pids.len(), 3, "tree did not publish its pids");
        assert_eq!(pids[0], i64::from(leader.id()));
        let leader_identity = identity_of(pids[0]);
        let session = read_stat(pids[0]).unwrap().unwrap().session;
        let record = harness_record(leader_identity, session, TREE_GEN);
        // #2593 foreign-cleanup-census-deadline-flake: the census gets half the bound, and
        // with 5 s its first full /proc scan sometimes outlasted 2.5 s in a parallel library
        // run, so `converged` reported host speed. The bound is a hang backstop here; the
        // verdict is that the census stops finding members and every member is gone.
        let report =
            kill_harness_tree(&record, None, false, false, Some(Duration::from_secs(600))).unwrap();
        assert!(
            report.complete() && report.converged,
            "{}",
            report.describe()
        );
        assert!(report.killed >= 3, "{}", report.describe());
        for pid in &pids {
            assert!(
                wait_gone(*pid),
                "pid {pid} still present: {}",
                report.describe()
            );
        }
        assert_eq!(leader.wait().unwrap().signal(), Some(libc::SIGKILL));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn recorded_and_tree_alive_use_only_exact_proofs() {
        const ALIVE_GEN: &str = "abcdef0123456789abcdef0123456789";
        let mut child = std::process::Command::new("sleep")
            .arg("10")
            .env(GENERATION_ENV, ALIVE_GEN)
            .spawn()
            .expect("spawn generation child");
        let pid = i64::from(child.id());
        let exact = identity_of(pid);
        let description = recorded_process_alive("runner", &exact).unwrap().unwrap();
        assert!(description.contains(&format!("pid {pid}")), "{description}");
        let stale = ProcessIdentity::new(
            pid,
            Some((exact.started_at.as_deref().unwrap().parse::<u64>().unwrap() + 1).to_string()),
            exact.boot_id.clone(),
        );
        assert_eq!(recorded_process_alive("runner", &stale).unwrap(), None);
        let no_start = ProcessIdentity::new(pid, None, exact.boot_id.clone());
        assert_eq!(
            recorded_process_alive("runner", &no_start)
                .unwrap_err()
                .code,
            "runner_identity_unknown"
        );

        let session = read_stat(pid).unwrap().unwrap().session;
        let record = harness_record(exact, session, ALIVE_GEN);
        let description = tree_alive(&record).unwrap().unwrap();
        assert!(description.contains(&format!("pid {pid}")), "{description}");
        reap(&mut child);
        assert_eq!(tree_alive(&record).unwrap(), None);
    }

    #[cfg(target_os = "linux")]
    fn gate_double(test: &str) -> (PathBuf, SpawnOwnedHarnessOptions) {
        // The production gate is this binary's `--chat-launch-gate` entry,
        // which a unit-test binary cannot be. This double implements the
        // same parent-death/readiness/activation protocol as a tiny Rust
        // program (an interpreter launcher that forks would break the
        // exact-parent proof the gate exists to provide).
        let root =
            std::env::temp_dir().join(format!("agentctl-b3-6-{}-{test}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let source = root.join("gate.rs");
        std::fs::write(
            &source,
            "use std::fs::File;\n\
             use std::io::{Read, Write};\n\
             use std::os::fd::FromRawFd;\n\
             use std::os::unix::process::CommandExt;\n\
             extern \"C\" { fn prctl(option: i32, a2: usize, a3: usize, a4: usize, a5: usize) -> i32; fn getppid() -> i32; }\n\
             fn fail(message: String) -> ! { let dir = std::env::current_exe().ok().and_then(|p| p.parent().map(|p| p.join(\"gate-error.log\"))); if let Some(path) = dir { let _ = std::fs::write(path, message); } std::process::exit(125); }\n\
             fn main() {\n\
                 let args: Vec<String> = std::env::args().collect();\n\
                 if args.len() < 6 || args[4] != \"--\" { fail(format!(\"bad argv: {args:?}\")); }\n\
                 let parent: i32 = args[1].parse().unwrap_or_else(|_| fail(\"bad parent\".into()));\n\
                 let act: i32 = args[2].parse().unwrap_or_else(|_| fail(\"bad activation fd\".into()));\n\
                 let ready: i32 = args[3].parse().unwrap_or_else(|_| fail(\"bad readiness fd\".into()));\n\
                 if unsafe { getppid() } != parent { fail(format!(\"ppid {} != parent {parent}\", unsafe { getppid() })); }\n\
                 if unsafe { prctl(1, 9, 0, 0, 0) } != 0 { fail(\"prctl failed\".into()); }\n\
                 if unsafe { getppid() } != parent { fail(\"ppid changed\".into()); }\n\
                 let mut ready_file = unsafe { File::from_raw_fd(ready) };\n\
                 if ready_file.write_all(b\"1\").is_err() { fail(\"readiness write failed\".into()); }\n\
                 drop(ready_file);\n\
                 let mut act_file = unsafe { File::from_raw_fd(act) };\n\
                 let mut activation = [0_u8; 2];\n\
                 let read = act_file.read(&mut activation).unwrap_or(0);\n\
                 drop(act_file);\n\
                 if &activation[..read] != b\"1\" || unsafe { getppid() } != parent { fail(format!(\"bad activation {activation:?}\")); }\n\
                 let error = std::process::Command::new(&args[5]).args(&args[6..]).exec();\n\
                 fail(format!(\"exec failed: {error}\"));\n\
             }\n",
        )
        .unwrap();
        let binary = root.join("gate");
        let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".to_owned());
        let compiled = std::process::Command::new(&rustc)
            .args(["--edition", "2021", "-O"])
            .arg(&source)
            .arg("-o")
            .arg(&binary)
            .output()
            .expect("compile gate double");
        assert!(
            compiled.status.success(),
            "gate double compile failed: {}",
            String::from_utf8_lossy(&compiled.stderr)
        );
        let options = SpawnOwnedHarnessOptions {
            gate_prefix: vec![binary.to_string_lossy().into_owned()],
        };
        (root, options)
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn spawn_owned_harness_records_then_runs_and_sweeps_leftovers() {
        use std::os::unix::process::ExitStatusExt as _;
        if !pidfds_supported() {
            return;
        }
        let (root, options) = gate_double("sweep");
        let leftover_file = root.join("leftover-pid");
        let survived_file = root.join("leftover-survived");
        let argv: Vec<String> = [
            "bash",
            "-c",
            "(sleep 10; touch \"$2\") & echo $! > \"$1\"; echo hello; exit 7",
            "bash",
            leftover_file.to_string_lossy().as_ref(),
            survived_file.to_string_lossy().as_ref(),
        ]
        .iter()
        .map(|item| item.to_string())
        .collect();
        let runner = identity_of(i64::from(std::process::id()));
        let recorded = std::cell::RefCell::new(Vec::new());
        let mut proc = spawn_owned_harness_at(
            Path::new("/proc"),
            &options,
            &argv,
            &root,
            false,
            &runner,
            |record| {
                recorded.borrow_mut().push(record.clone());
                Ok(())
            },
            None,
        )
        .unwrap();
        assert_eq!(recorded.borrow().len(), 1);
        let ownership = proc.ownership().unwrap().clone();
        assert_eq!(recorded.borrow()[0], ownership);
        assert!(valid_generation(ownership.generation.as_deref().unwrap()));
        assert_eq!(ownership.leader.pid, proc.pid());
        let (status, stdout, _stderr) = proc.wait_with_output(None).unwrap();
        assert_eq!(status.code(), Some(7));
        assert_eq!(status.signal(), None);
        assert_eq!(stdout, "hello\n");
        // The leftover was swept, not waited out: it is gone and it
        // never reached the end of its own sleep (no survived file).
        // How long getting there took is scheduling, which a loaded
        // host decides, so no elapsed time is the verdict.
        assert!(
            !survived_file.exists(),
            "leftover lived out its sleep instead of being swept"
        );
        let leftover: i64 = std::fs::read_to_string(&leftover_file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        // Gone is the condition; the guard only reports a hang.
        let gone_deadline = Instant::now() + Duration::from_secs(120);
        while !wait_gone(leftover) && Instant::now() < gone_deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(wait_gone(leftover), "leftover pid {leftover} was not swept");
        assert!(proc.finish());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn spawn_owned_harness_never_runs_when_recording_fails() {
        let (root, options) = gate_double("record-fails");
        let marker = root.join("ran");
        let argv: Vec<String> = [
            "bash",
            "-c",
            "echo ran > \"$1\"",
            "bash",
            marker.to_string_lossy().as_ref(),
        ]
        .iter()
        .map(|item| item.to_string())
        .collect();
        let runner = identity_of(i64::from(std::process::id()));
        let err = spawn_owned_harness_at(
            Path::new("/proc"),
            &options,
            &argv,
            &root,
            false,
            &runner,
            |_record| {
                Err(SpawnHarnessError::Operation(ForeignOwnershipError {
                    code: "harness_identity_unknown",
                    message: "disk full".to_owned(),
                }))
            },
            None,
        )
        .unwrap_err();
        assert_eq!(err.code(), Some("harness_identity_unknown"));
        std::thread::sleep(Duration::from_millis(100));
        assert!(!marker.exists(), "harness ran without a durable record");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn spawn_owned_harness_echoes_stdin_and_refuses_missing_executables() {
        let (root, options) = gate_double("echo");
        let runner = identity_of(i64::from(std::process::id()));
        let argv = vec!["cat".to_owned()];
        let mut proc = spawn_owned_harness_at(
            Path::new("/proc"),
            &options,
            &argv,
            &root,
            true,
            &runner,
            |_record| Ok(()),
            None,
        )
        .unwrap();
        let cloned = proc.leader_handle_try_clone().unwrap().unwrap();
        assert_eq!(cloned.pid(), proc.pid());
        drop(cloned);
        let (status, stdout, _stderr) = proc.wait_with_output(Some(b"hello\n")).unwrap();
        assert!(status.success());
        assert_eq!(stdout, "hello\n");
        assert!(proc.finish());

        let missing = vec!["definitely-not-an-installed-harness".to_owned()];
        let err = spawn_owned_harness_at(
            Path::new("/proc"),
            &options,
            &missing,
            &root,
            false,
            &runner,
            |_record| Ok(()),
            None,
        )
        .unwrap_err();
        match err {
            SpawnHarnessError::Io(error) => {
                assert_eq!(error.kind(), std::io::ErrorKind::NotFound)
            }
            other => panic!("expected NotFound io error, got {other:?}"),
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn stop_process_refuses_an_unproven_identity_without_a_signal() {
        if !pidfds_supported() {
            return;
        }
        let mut child = spawn_sleep();
        let pid = i64::from(child.id());
        let exact = identity_of(pid);
        let legacy = ProcessIdentity::new(pid, exact.started_at.clone(), None);
        let err = stop_process(&legacy, Duration::ZERO, None, None, "runner").unwrap_err();
        assert_eq!(err.code, "runner_identity_unproven");
        assert!(
            err.message.contains("refusing to signal"),
            "{}",
            err.message
        );
        assert!(
            child.try_wait().unwrap().is_none(),
            "child must be untouched"
        );
        reap(&mut child);
    }
}
