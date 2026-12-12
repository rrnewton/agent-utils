//! Generation-bound, best-effort process-group CPU observations.
//!
//! Each member contributes its original own plus waited-child ticks. All samples precede
//! all lifecycle validations: a child credited to a sampled parent must subsequently be
//! excluded. A terminal pidfd alone is insufficient because an unreaped zombie still owns
//! its CPU. Only a fresh Z state from the *same paired stat FD* preserves that saved row.
//!
//! A snapshot keeps each counted member's PID and own/waited-child split beside its
//! group's total, so a cached snapshot that crosses a budget can explain itself
//! (#1597 proccpu-breach-breakdown). Only a crossing reading surfaces that breakdown.
//!
//! This is not cgroup accounting: escaped groups and activity between samples can be
//! missed. Ambiguous, missing or resource-limited evidence is unavailable, never zero.
//! One shared observation retains at most 1024 members across 256 registered groups,
//! with a one-second budget of the scanning thread's CPU time (and a ten-second wall
//! backstop) and 64 descriptors reserved below the soft limit.
//!
//! Linux cannot list the members of a process group, so each snapshot walks every PID in
//! procfs. It does not re-read every PID's stat: a [`SessionCache`] remembers the session
//! of each PID an earlier snapshot read, and a PID is skipped when neither that session
//! nor the PID itself (its session after a setsid) is the session of a registered group,
//! because it can never join one of those groups. The cache
//! trusts an entry only while the kernel cannot have handed that PID to a new task.
//! Descriptor pressure can lower this ceiling. A shared refusal affects all readers
//! of that snapshot; it does not permit a partial population to be reported.

use std::collections::{HashMap, HashSet};
use std::ffi::CString;
use std::fmt;
use std::fs::{self, File};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::{FileExt, OpenOptionsExt};
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant};

/// Stable source identifier for kernel cgroup CPU accounting.
pub const CPU_SOURCE_CGROUP: &str = "cgroup";
/// Stable source identifier for best-effort process-group accounting.
pub const CPU_SOURCE_PROCFS: &str = "procfs-subtree";
const MAX_RECORD: usize = 16384;
const MAX_MEMBERS: usize = 1024;
const MAX_GROUPS: usize = 256;
const MAX_ENTRIES: usize = 65536;
const FD_RESERVE: u64 = 64;
const MAX_INTERRUPTS: usize = 16;
/// The scan's budget of the scanning thread's CPU time.
const SCAN_TIME: Duration = Duration::from_secs(1);
/// The scan's wall-clock backstop, for a scan that blocks without using CPU.
const SCAN_WALL_TIME: Duration = Duration::from_secs(10);
const SNAPSHOT_TTL: Duration = Duration::from_millis(500);

/// No complete authenticated observation is available; this is distinct from zero CPU.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unavailable(String);
impl fmt::Display for Unavailable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}
impl std::error::Error for Unavailable {}
impl From<io::Error> for Unavailable {
    fn from(value: io::Error) -> Self {
        Self(value.to_string())
    }
}
fn unavailable(reason: &str) -> Unavailable {
    Unavailable(reason.into())
}
/// The CPU time the calling thread has used, or `Duration::MAX` if the clock cannot be
/// read, so every [`check`] then refuses.
fn thread_cpu() -> Duration {
    let mut now = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `now` is a valid, writable timespec for the duration of the call.
    if unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut now) } != 0 {
        return Duration::MAX;
    }
    match (u64::try_from(now.tv_sec), u32::try_from(now.tv_nsec)) {
        (Ok(seconds), Ok(nanos)) if nanos < 1_000_000_000 => Duration::new(seconds, nanos),
        _ => Duration::MAX,
    }
}
/// The end of a scan's budgets: [`SCAN_TIME`] on the scanning thread's CPU clock, and
/// the [`SCAN_WALL_TIME`] backstop on the wall clock.
///
/// A snapshot runs on the one thread that holds the registry lock, so that thread's CPU
/// clock counts exactly the scan's work. Wall time also counts how long a loaded host
/// keeps the thread waiting to run: under load a scan that needed about 200-350 ms of
/// CPU took up to a second of wall time, and a one-second wall bound refused it.
///
/// The CPU budget never fires while the thread is blocked without running, so the much
/// larger wall backstop bounds blocking that accumulates across steps, such as slow
/// procfs reads that each eventually return. Both are checked only between system
/// calls: no check on this thread can interrupt a single call that never returns.
#[derive(Clone, Copy, Debug)]
struct Deadline {
    cpu: Duration,
    wall: Instant,
}
impl Deadline {
    /// The budgets of one scan, starting now.
    fn scan() -> Self {
        Self::within(SCAN_TIME, SCAN_WALL_TIME)
    }
    fn within(cpu: Duration, wall: Duration) -> Self {
        Self {
            cpu: thread_cpu().saturating_add(cpu),
            wall: Instant::now() + wall,
        }
    }
}
fn check(deadline: Deadline) -> Result<(), Unavailable> {
    if thread_cpu() >= deadline.cpu {
        Err(unavailable("scan deadline"))
    } else if Instant::now() >= deadline.wall {
        Err(unavailable("scan wall deadline"))
    } else {
        Ok(())
    }
}
fn checked_clk_tck(value: libc::c_long) -> Result<libc::c_long, Unavailable> {
    if value > 0 {
        Ok(value)
    } else {
        Err(unavailable(&format!(
            "SC_CLK_TCK unavailable: nonpositive value {value}"
        )))
    }
}
fn clk_tck() -> Result<libc::c_long, Unavailable> {
    // SAFETY: sysconf is a query with no pointer arguments.
    let value = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    checked_clk_tck(value)
}
fn gone(error: &io::Error) -> bool {
    matches!(error.raw_os_error(), Some(libc::ENOENT | libc::ESRCH))
}
/// `stat`'s reason for the record the kernel prints for a task reaped while its stat is read:
/// the task has gone, as when its stat no longer opens or reads ([`gone`]).
const RELEASED: &str = "task released while its stat was read";
fn released(error: &Unavailable) -> bool {
    error.0 == RELEASED
}
/// A scanned task's stat, or `None` when the task has gone: its stat no longer opens or reads,
/// or the kernel printed it while the task was being reaped ([`RELEASED`]). Anything else
/// that does not parse stays a failure.
fn scanned_stat(read: io::Result<String>) -> Result<Option<Stat>, Unavailable> {
    match read {
        Ok(text) => match stat(&text) {
            Ok(found) => Ok(Some(found)),
            Err(error) if released(&error) => Ok(None),
            Err(error) => Err(error),
        },
        Err(error) if gone(&error) => Ok(None),
        Err(error) => Err(error.into()),
    }
}
fn allow_fds(required: u64) -> Result<(), Unavailable> {
    let mut limit = std::mem::MaybeUninit::<libc::rlimit>::uninit();
    // SAFETY: limit is writable storage of the type getrlimit requires.
    if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, limit.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error().into());
    }
    // SAFETY: a successful getrlimit initialized the structure.
    let soft = unsafe { limit.assume_init() }.rlim_cur;
    if soft == libc::RLIM_INFINITY {
        return Ok(());
    }
    let mut used = 0_u64;
    for entry in fs::read_dir("/proc/self/fd")? {
        entry?;
        used += 1;
        if used > MAX_ENTRIES as u64 {
            return Err(unavailable("descriptor census bound"));
        }
    }
    if used.saturating_add(required).saturating_add(FD_RESERVE) > soft {
        return Err(unavailable("descriptor reserve"));
    }
    Ok(())
}
fn read_record(file: &File, deadline: Deadline) -> Result<String, Unavailable> {
    read_record_io(file, deadline).map_err(Unavailable::from)
}
fn read_record_io(file: &File, deadline: Deadline) -> io::Result<String> {
    read_bounded(file, deadline, MAX_RECORD)
}
fn read_bounded(file: &File, deadline: Deadline, max: usize) -> io::Result<String> {
    let mut data = Vec::with_capacity(1024);
    let mut interrupts = 0;
    let mut block = [0_u8; 1024];
    loop {
        check(deadline).map_err(io::Error::other)?;
        match file.read_at(&mut block, data.len() as u64) {
            Ok(0) => break,
            Ok(n) => {
                data.extend_from_slice(&block[..n]);
                if data.len() > max {
                    return Err(io::Error::other("oversized proc record"));
                }
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {
                interrupts += 1;
                if interrupts > MAX_INTERRUPTS {
                    return Err(error);
                }
            }
            Err(error) => return Err(error),
        }
    }
    Ok(String::from_utf8_lossy(&data).into_owned())
}
#[derive(Clone, Debug)]
struct Stat {
    pid: u32,
    group: u32,
    session: u32,
    state: char,
    /// `utime + stime`: the task's own live-stat ticks.
    own_ticks: u64,
    /// `cutime + cstime`: waited-child rollup ticks.
    waited_ticks: u64,
}
impl Stat {
    /// Own plus waited-child ticks. [`stat`] refuses a record whose total overflows.
    fn ticks(&self) -> u64 {
        self.own_ticks.saturating_add(self.waited_ticks)
    }
}
fn stat(text: &str) -> Result<Stat, Unavailable> {
    let bad = || unavailable("malformed stat");
    let opening = text.find(" (").ok_or_else(bad)?;
    let close = text
        .rfind(')')
        .filter(|close| *close > opening)
        .ok_or_else(bad)?;
    let pid = text[..opening].parse::<u32>().map_err(|_| bad())?;
    let fields: Vec<_> = text[close + 1..].split_whitespace().collect();
    if pid == 0 || fields.len() < 15 || fields[0].len() != 1 {
        return Err(bad());
    }
    // A task reaped while this record was printed (`#1595`): `do_task_stat` (fs/proc/array.c)
    // still found it, but could not lock its signal handlers, which `__exit_signal`
    // (kernel/exit.c) clears after unhashing it, so ppid, pgrp and session kept their
    // defaults, 0, -1 and -1. No living task has a negative group or session.
    if fields[1] == "0" && fields[2] == "-1" && fields[3] == "-1" {
        return Err(unavailable(RELEASED));
    }
    let group = fields[2].parse::<u32>().map_err(|_| bad())?;
    let session = fields[3].parse::<u32>().map_err(|_| bad())?;
    let pair = |first: usize| -> Result<u64, Unavailable> {
        fields[first]
            .parse::<u64>()
            .map_err(|_| bad())?
            .checked_add(fields[first + 1].parse::<u64>().map_err(|_| bad())?)
            .ok_or_else(|| unavailable("CPU overflow"))
    };
    let own_ticks = pair(11)?;
    let waited_ticks = pair(13)?;
    let _ = own_ticks
        .checked_add(waited_ticks)
        .ok_or_else(|| unavailable("CPU overflow"))?;
    Ok(Stat {
        pid,
        group,
        session,
        state: fields[0].chars().next().ok_or_else(bad)?,
        own_ticks,
        waited_ticks,
    })
}
fn fd_pid(text: &str) -> Result<i64, Unavailable> {
    let values: Vec<_> = text
        .lines()
        .filter_map(|line| line.strip_prefix("Pid:"))
        .collect();
    if values.len() != 1 {
        return Err(unavailable("missing or duplicate pidfd Pid"));
    }
    let value = values[0]
        .trim()
        .parse::<i64>()
        .map_err(|_| unavailable("malformed pidfd Pid"))?;
    if value < -1 || value == 0 {
        return Err(unavailable("invalid pidfd Pid"));
    }
    Ok(value)
}

/// PIDs below this are never handed out again after the allocator wraps (Linux
/// `RESERVED_PIDS`), so a lap of the PID space is at most `pid_max - RESERVED_PIDS` steps.
const RESERVED_PIDS: u64 = 300;
/// /proc/stat holds one line per CPU; this bounds it on hosts with thousands of CPUs.
const MAX_STAT_RECORD: usize = 1 << 20;

/// Where the kernel's PID allocator stands: the last PID it handed out and the number of
/// live tasks (both from /proc/loadavg), and the tasks created since boot (/proc/stat
/// `processes`). Threads take their IDs from the same space, and all three count them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Allocator {
    last_pid: u32,
    tasks: u64,
    forks: u64,
}
fn parse_loadavg(text: &str) -> Option<(u32, u64)> {
    let fields: Vec<_> = text.split_whitespace().collect();
    let (_, tasks) = fields.get(3)?.split_once('/')?;
    Some((fields.get(4)?.parse().ok()?, tasks.parse().ok()?))
}
fn parse_forks(text: &str) -> Option<u64> {
    let mut values = text
        .lines()
        .filter_map(|line| line.strip_prefix("processes "));
    let value = values.next()?.trim().parse().ok()?;
    values.next().is_none().then_some(value)
}

/// Whether the allocator may have handed out PID `pid` again on its way from `from` to
/// `to`. It walks the PID space in a circle, one step per new task or per PID still in
/// use, so every PID it handed out lies on the arc after `from.last_pid` up to
/// `to.last_pid`, unless it may have gone the whole way round: then any PID may have been.
fn reallocated(from: Allocator, to: Allocator, pid_max: u32, pid: u32) -> bool {
    let Some(created) = to.forks.checked_sub(from.forks) else {
        return true;
    };
    let lap = u64::from(pid_max).saturating_sub(RESERVED_PIDS);
    if created.saturating_add(from.tasks.max(to.tasks)) >= lap {
        return true;
    }
    let (start, end) = (from.last_pid, to.last_pid);
    if created == 0 {
        return false;
    }
    // /proc/loadavg's last_pid is per PID namespace while /proc/stat's fork
    // counter is host-wide, so inside a PID namespace host forks alone leave
    // start == end with created > 0: no PID was allocated in this namespace,
    // so none can have been reallocated.
    if start == end {
        return false;
    }
    if start < end {
        start < pid && pid <= end
    } else {
        pid > start || pid <= end
    }
}

/// The session of each PID an earlier snapshot read. A process joins a group only through
/// setpgid, only within its own session, and changes its session only through setsid,
/// which makes its session its own PID. So a cached PID's session is now either the
/// cached one or the PID itself, and the PID is skipped only when neither is the session
/// of a registered group: then it can never be a member of one. That covers a child read
/// between fork and setsid that then leads a registered group. The cache holds sessions,
/// not verdicts, so a group registered later re-evaluates every cached PID without a read.
///
/// An entry is trusted only while the kernel cannot have reused its PID, judged from
/// [`Allocator`] positions; when that cannot be proven the cache is emptied, and the next
/// snapshot reads every PID, as it did before there was a cache.
#[derive(Default)]
struct SessionCache {
    sessions: HashMap<u32, u32>,
    at: Option<Allocator>,
}
impl SessionCache {
    /// Start a snapshot at allocator position `now`, dropping each entry whose PID the
    /// allocator may have handed out since the previous snapshot started.
    fn begin(&mut self, now: Option<Allocator>, pid_max: Option<u32>) {
        match (self.at, now, pid_max) {
            (Some(previous), Some(now), Some(pid_max)) => self
                .sessions
                .retain(|pid, _| !reallocated(previous, now, pid_max, *pid)),
            _ => self.sessions.clear(),
        }
        self.at = now;
    }
    /// Whether this snapshot may skip reading `pid`.
    fn skip(&self, pid: u32, sessions: &HashSet<u32>) -> bool {
        !sessions.contains(&pid)
            && self
                .sessions
                .get(&pid)
                .is_some_and(|session| !sessions.contains(session))
    }
    fn record(&mut self, pid: u32, session: u32) {
        self.sessions.insert(pid, session);
    }
    /// Forget PIDs that no longer exist.
    fn retain(&mut self, seen: &HashSet<u32>) {
        self.sessions.retain(|pid, _| seen.contains(pid));
    }
}

struct Proc {
    root: File,
}
fn verify_namespace_status(status: &[u8], pid: u32) -> Result<(), Unavailable> {
    let namespace = crate::procstat::status_field(status, b"NSpid")
        .map_err(unavailable)?
        .ok_or_else(|| unavailable("procfs namespace metadata unavailable: NSpid missing"))?;
    let mut ids = namespace
        .split(|byte| matches!(byte, b' ' | b'\t'))
        .filter(|value| !value.is_empty());
    let observed = ids
        .next()
        .and_then(|value| std::str::from_utf8(value).ok())
        .and_then(|value| value.parse::<u32>().ok());
    if observed != Some(pid) || ids.next().is_some() {
        return Err(unavailable("procfs PID namespace mismatch"));
    }
    Ok(())
}
impl Proc {
    fn new(path: &Path) -> Result<Self, Unavailable> {
        allow_fds(2)?;
        let root = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(path)?;
        let mut fs = std::mem::MaybeUninit::<libc::statfs>::uninit();
        // SAFETY: root is a live FD and fs is writable statfs storage.
        if unsafe { libc::fstatfs(root.as_raw_fd(), fs.as_mut_ptr()) } != 0 {
            return Err(io::Error::last_os_error().into());
        }
        // SAFETY: successful fstatfs initialized fs.
        if unsafe { fs.assume_init() }.f_type != libc::PROC_SUPER_MAGIC {
            return Err(unavailable("root is not procfs"));
        }
        let proc = Self { root };
        let deadline = Deadline::scan();
        let status = read_record(&proc.open("self/status", deadline)?, deadline)?;
        verify_namespace_status(status.as_bytes(), std::process::id())?;
        let own = stat(&read_record(&proc.open("self/stat", deadline)?, deadline)?)?;
        if own.pid != std::process::id() {
            return Err(unavailable("procfs PID namespace mismatch"));
        }
        Ok(proc)
    }
    fn open(&self, path: &str, deadline: Deadline) -> io::Result<File> {
        let path = CString::new(path).map_err(io::Error::other)?;
        for _ in 0..=MAX_INTERRUPTS {
            check(deadline).map_err(io::Error::other)?;
            // SAFETY: valid held dir FD and NUL-terminated path. Ownership of a successful
            // new descriptor is transferred exactly once to File below.
            let fd = unsafe {
                libc::openat(
                    self.root.as_raw_fd(),
                    path.as_ptr(),
                    libc::O_RDONLY | libc::O_CLOEXEC | libc::O_NOFOLLOW,
                )
            };
            if fd >= 0 {
                return Ok(unsafe { File::from_raw_fd(fd) });
            }
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::Interrupted {
                return Err(error);
            }
        }
        Err(io::Error::other("open interrupted repeatedly"))
    }
    /// The allocator position, or `None` if procfs does not report it.
    fn allocator(&self, deadline: Deadline) -> Option<Allocator> {
        let loadavg = read_record_io(&self.open("loadavg", deadline).ok()?, deadline).ok()?;
        let (last_pid, tasks) = parse_loadavg(&loadavg)?;
        let stat = read_bounded(
            &self.open("stat", deadline).ok()?,
            deadline,
            MAX_STAT_RECORD,
        )
        .ok()?;
        Some(Allocator {
            last_pid,
            tasks,
            forks: parse_forks(&stat)?,
        })
    }
    fn pid_max(&self, deadline: Deadline) -> Option<u32> {
        read_record_io(&self.open("sys/kernel/pid_max", deadline).ok()?, deadline)
            .ok()?
            .trim()
            .parse()
            .ok()
    }
    fn pid(&self, pidfd: &File, deadline: Deadline) -> Result<i64, Unavailable> {
        let record = self.open(&format!("self/fdinfo/{}", pidfd.as_raw_fd()), deadline)?;
        fd_pid(&read_record(&record, deadline)?)
    }
    fn pair(&self, pid: u32, deadline: Deadline) -> Result<Pair, PairError> {
        check(deadline)?;
        allow_fds(3)?;
        let (pidfd, file, original) = bind_pair(
            pid,
            || open_pidfd(pid, deadline),
            || {
                self.open(&format!("{pid}/stat"), deadline)
                    .map_err(PairError::Io)
            },
            |file| pair_stat(read_record_io(file, deadline)),
            |pidfd| self.pid(pidfd, deadline).map_err(PairError::from),
        )?;
        Ok(Pair {
            pidfd,
            file,
            original,
        })
    }
}
/// The stat a new pair binds, with a task reaped meanwhile ([`RELEASED`]) reported as gone
/// (ESRCH), as a stat that no longer reads is.
fn pair_stat(read: io::Result<String>) -> Result<Stat, PairError> {
    match stat(&read.map_err(PairError::Io)?) {
        Ok(found) => Ok(found),
        Err(error) if released(&error) => {
            Err(PairError::Io(io::Error::from_raw_os_error(libc::ESRCH)))
        }
        Err(error) => Err(error.into()),
    }
}
fn open_pidfd(pid: u32, deadline: Deadline) -> Result<File, PairError> {
    for _ in 0..=MAX_INTERRUPTS {
        check(deadline)?;
        // SAFETY: pidfd_open takes scalar arguments and returns a new owned descriptor.
        let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0_u32) };
        if fd >= 0 {
            // SAFETY: syscall returned a new live FD; this is its sole owning File.
            return Ok(unsafe { File::from_raw_fd(fd as i32) });
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(PairError::Io(error));
        }
    }
    Err(unavailable("pidfd_open interrupted repeatedly").into())
}
fn bind_pair<P, S>(
    pid: u32,
    open_pidfd: impl FnOnce() -> Result<P, PairError>,
    open_stat: impl FnOnce() -> Result<S, PairError>,
    read_stat: impl FnOnce(&S) -> Result<Stat, PairError>,
    fdinfo: impl FnOnce(&P) -> Result<i64, PairError>,
) -> Result<(P, S, Stat), PairError> {
    let pidfd = open_pidfd()?;
    let file = open_stat()?;
    let original = read_stat(&file)?;
    // This fresh fdinfo read follows stat open. If the original generation detached,
    // its pidfd cannot authenticate a replacement PID, even one already in Z state.
    if fdinfo(&pidfd)? != i64::from(pid) || original.pid != pid {
        return Err(unavailable("pidfd/stat generation mismatch").into());
    }
    Ok((pidfd, file, original))
}
enum PairError {
    Io(io::Error),
    Unavailable(Unavailable),
}
impl From<Unavailable> for PairError {
    fn from(value: Unavailable) -> Self {
        Self::Unavailable(value)
    }
}
impl From<PairError> for Unavailable {
    fn from(value: PairError) -> Self {
        match value {
            PairError::Io(e) => e.into(),
            PairError::Unavailable(e) => e,
        }
    }
}
struct Pair {
    pidfd: File,
    file: File,
    original: Stat,
}
trait Observation {
    fn original(&self) -> &Stat;
    fn valid(&self, deadline: Deadline) -> Result<bool, Unavailable>;
}
impl Observation for Pair {
    fn original(&self) -> &Stat {
        &self.original
    }
    fn valid(&self, deadline: Deadline) -> Result<bool, Unavailable> {
        accept(poll_pidfd(&self.pidfd, deadline)?, &self.original, || {
            held_stat(read_record_io(&self.file, deadline))
        })
    }
}
/// A pidfd's poll bits now, without waiting: 0 while its process runs.
fn poll_pidfd(pidfd: &File, deadline: Deadline) -> Result<i16, Unavailable> {
    let mut event = libc::pollfd {
        fd: pidfd.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    let mut result = None;
    for _ in 0..=MAX_INTERRUPTS {
        check(deadline)?;
        // SAFETY: event is one initialized, writable pollfd and timeout is zero.
        let count = unsafe { libc::poll(&mut event, 1, 0) };
        if count >= 0 {
            result = Some(count);
            break;
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error.into());
        }
    }
    let count = result.ok_or_else(|| unavailable("poll interrupted repeatedly"))?;
    Ok(if count == 0 { 0 } else { event.revents })
}
/// Whether a pidfd's poll bits say its process has exited: none while it runs (a flags=0
/// pidfd counts a live worker after its leader has exited), readable once it has.
fn exited(bits: i16) -> Result<bool, Unavailable> {
    if bits == 0 {
        return Ok(false);
    }
    if bits & !(libc::POLLIN | libc::POLLHUP | libc::POLLRDNORM) != 0
        || bits & (libc::POLLIN | libc::POLLHUP) == 0
    {
        return Err(unavailable("unexpected pidfd poll result"));
    }
    Ok(true)
}
/// A held pair's stat read again, or `None` when its task has gone: the held descriptor reads
/// ESRCH, or the kernel printed the record while the task was being reaped ([`RELEASED`]).
fn held_stat(read: io::Result<String>) -> Result<Option<Stat>, Unavailable> {
    match read {
        Ok(text) => match stat(&text) {
            Ok(found) => Ok(Some(found)),
            Err(error) if released(&error) => Ok(None),
            Err(error) => Err(error),
        },
        Err(error) if error.raw_os_error() == Some(libc::ESRCH) => Ok(None),
        Err(error) => Err(error.into()),
    }
}
fn accept(
    bits: i16,
    original: &Stat,
    fresh: impl FnOnce() -> Result<Option<Stat>, Unavailable>,
) -> Result<bool, Unavailable> {
    if !exited(bits)? {
        return Ok(true);
    }
    let Some(current) = fresh()? else {
        return Ok(false);
    };
    if current.pid != original.pid {
        return Err(unavailable("held stat identity changed"));
    }
    match current.state {
        'Z' => Ok(true),
        'X' => Ok(false),
        _ => Err(unavailable("terminal pidfd with ambiguous task state")),
    }
}

trait Source {
    type Row: Observation;
    fn samples(
        &self,
        groups: &HashSet<u32>,
        deadline: Deadline,
    ) -> Result<Vec<Self::Row>, Unavailable>;
}
/// The live procfs source. `sessions` are the sessions of the registered groups, and
/// `cache` persists across snapshots in the [`Registry`].
struct KernelSource<'a> {
    proc: &'a Proc,
    bound: usize,
    sessions: HashSet<u32>,
    cache: std::cell::RefCell<&'a mut SessionCache>,
    /// How many stat files this snapshot read.
    reads: std::cell::Cell<usize>,
    /// The PIDs this snapshot read, so a test can say which PIDs a warm scan read.
    #[cfg(test)]
    read_pids: std::cell::RefCell<Vec<u32>>,
}
impl KernelSource<'_> {
    /// Read `pid`'s stat, cache its session and, if it is in one of `groups`, pair it.
    fn consider(
        &self,
        pid: u32,
        groups: &HashSet<u32>,
        rows: &mut Vec<Pair>,
        deadline: Deadline,
    ) -> Result<(), Unavailable> {
        self.reads.set(self.reads.get() + 1);
        #[cfg(test)]
        self.read_pids.borrow_mut().push(pid);
        let Some(hint) = scanned_stat(
            self.proc
                .open(&format!("{pid}/stat"), deadline)
                .and_then(|file| read_record_io(&file, deadline)),
        )?
        else {
            return Ok(());
        };
        self.cache.borrow_mut().record(pid, hint.session);
        if !groups.contains(&hint.group) {
            return Ok(());
        }
        if rows.len() >= self.bound {
            return Err(unavailable("member bound"));
        }
        let pair = match self.proc.pair(pid, deadline) {
            Ok(pair) => pair,
            Err(PairError::Io(error)) if gone(&error) => return Ok(()),
            Err(error) => return Err(error.into()),
        };
        if groups.contains(&pair.original.group) {
            rows.push(pair);
        }
        Ok(())
    }
}
#[cfg(test)]
thread_local! {
    /// Makes the next live procfs scan on this thread wait off-CPU this long before it
    /// walks procfs, standing in for a scan a loaded host does not schedule.
    static STALL_NEXT_SCAN: std::cell::Cell<Duration> = const { std::cell::Cell::new(Duration::ZERO) };
    /// Moves this thread's compatibility-cache clock forward (#2773), so a test passes time
    /// without sleeping.
    static CLOCK_OFFSET: std::cell::Cell<Duration> = const { std::cell::Cell::new(Duration::ZERO) };
    /// Moves this thread's compatibility-cache clock forward this far during the next live
    /// procfs scan, standing in for a scan that took that long (#2773).
    static ADVANCE_DURING_NEXT_SCAN: std::cell::Cell<Duration> = const { std::cell::Cell::new(Duration::ZERO) };
    /// Freezes this thread's compatibility-cache clock at an instant, so that only
    /// CLOCK_OFFSET moves it and no real time can pass between two calls (#2773).
    static FROZEN_CLOCK: std::cell::Cell<Option<Instant>> = const { std::cell::Cell::new(None) };
}

/// The compatibility cache's clock: `Instant::now()`, which a test on this thread can move
/// forward (#2773).
fn compat_now() -> Instant {
    let now = Instant::now();
    #[cfg(test)]
    let now = {
        let base = FROZEN_CLOCK.with(std::cell::Cell::get).unwrap_or(now);
        let offset = CLOCK_OFFSET.with(std::cell::Cell::get);
        base.checked_add(offset).unwrap_or(base)
    };
    now
}
impl Source for KernelSource<'_> {
    type Row = Pair;
    fn samples(&self, groups: &HashSet<u32>, deadline: Deadline) -> Result<Vec<Pair>, Unavailable> {
        #[cfg(test)]
        std::thread::sleep(STALL_NEXT_SCAN.with(|stall| stall.replace(Duration::ZERO)));
        #[cfg(test)]
        {
            let advance = ADVANCE_DURING_NEXT_SCAN.with(|advance| advance.replace(Duration::ZERO));
            CLOCK_OFFSET.with(|offset| offset.set(offset.get() + advance));
        }
        let pid_max = self.proc.pid_max(deadline);
        let start = self.proc.allocator(deadline);
        self.cache.borrow_mut().begin(start, pid_max);
        let mut rows = Vec::new();
        let mut seen = HashSet::new();
        let mut skipped = Vec::new();
        let entries = fs::read_dir(format!("/proc/self/fd/{}", self.proc.root.as_raw_fd()))?;
        for (index, entry) in entries.enumerate() {
            check(deadline)?;
            if index >= MAX_ENTRIES {
                return Err(unavailable("proc entry bound"));
            }
            let entry = entry?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            if name.is_empty() || !name.bytes().all(|b| b.is_ascii_digit()) {
                continue;
            }
            let pid = name
                .parse::<u32>()
                .map_err(|_| unavailable("invalid proc PID"))?;
            seen.insert(pid);
            if self.cache.borrow().skip(pid, &self.sessions) {
                skipped.push(pid);
                continue;
            }
            self.consider(pid, groups, &mut rows, deadline)?;
        }
        // A skipped PID may have been handed to a new task while this snapshot ran.
        let end = self.proc.allocator(deadline);
        for pid in skipped {
            let fresh = match (start, end, pid_max) {
                (Some(start), Some(end), Some(pid_max)) => reallocated(start, end, pid_max, pid),
                _ => true,
            };
            if fresh {
                check(deadline)?;
                self.consider(pid, groups, &mut rows, deadline)?;
            }
        }
        self.cache.borrow_mut().retain(&seen);
        Ok(rows)
    }
}
/// One counted member of a group: its PID and the split of the ticks it contributed.
#[derive(Debug)]
struct MemberTicks {
    pid: u32,
    own_ticks: u64,
    waited_ticks: u64,
}
/// A group's counted ticks and every member row behind them. The live source bounds
/// the rows of one snapshot across all groups ([`MAX_MEMBERS`]), so retaining the
/// counted subset adds no new bound to enforce.
#[derive(Debug, Default)]
struct GroupTicks {
    total_ticks: u64,
    members: Vec<MemberTicks>,
}
/// The breach record for `group`, members sorted by PID. The own and waited ticks of
/// the named members sum to `total_ticks`, because [`scan`] adds a row to both or neither.
fn breach_breakdown(rate: libc::c_long, group: &GroupTicks) -> String {
    let mut members: Vec<_> = group.members.iter().collect();
    members.sort_by_key(|member| member.pid);
    let rows: Vec<_> = members
        .iter()
        .map(|member| {
            format!(
                "pid={} own_ticks={} waited_ticks={}",
                member.pid, member.own_ticks, member.waited_ticks
            )
        })
        .collect();
    let mut text = format!(
        "procfs breach breakdown: clk_tck={rate} total_ticks={}",
        group.total_ticks
    );
    if !rows.is_empty() {
        text.push(' ');
        text.push_str(&rows.join("; "));
    }
    text
}
fn scan<S: Source>(
    source: &S,
    groups: &HashSet<u32>,
    deadline: Deadline,
) -> Result<HashMap<u32, GroupTicks>, Unavailable> {
    let rows = source.samples(groups, deadline)?;
    // Global phase barrier: never validate a chunk before later original samples.
    let mut totals = HashMap::<u32, GroupTicks>::new();
    for row in rows {
        check(deadline)?;
        if row.valid(deadline)? {
            let original = row.original();
            let value = totals.entry(original.group).or_default();
            value.total_ticks = value
                .total_ticks
                .checked_add(original.ticks())
                .ok_or_else(|| unavailable("aggregate overflow"))?;
            value.members.push(MemberTicks {
                pid: original.pid,
                own_ticks: original.own_ticks,
                waited_ticks: original.waited_ticks,
            });
        }
    }
    Ok(totals)
}

struct Owner {
    key: u64,
    pgid: u32,
    /// The group's session: its leader's, which a group leader cannot leave.
    session: u32,
    proc: Proc,
    pair: Pair,
}
impl Owner {
    fn authenticate(&self, deadline: Deadline) -> Result<(), Unavailable> {
        if self.proc.pid(&self.pair.pidfd, deadline)? != i64::from(self.pgid) {
            return Err(unavailable("owner generation gone"));
        }
        let current = owner_stat(
            || read_record(&self.pair.file, deadline),
            || exited(poll_pidfd(&self.pair.pidfd, deadline)?),
        )?;
        if current.pid != self.pgid || current.group != self.pgid {
            return Err(unavailable("owner identity changed"));
        }
        if !self.pair.valid(deadline)? {
            return Err(unavailable("owner dead"));
        }
        Ok(())
    }
}
/// [`owner_stat`]'s reason when the owner's stat came back released twice while its pidfd
/// said it lived: a transient failure of this measurement, not a dead owner.
const OWNER_RELEASED_ALIVE: &str = "owner stat released while the owner lived";
/// The owner's stat for [`Owner::authenticate`], read with `read`, its pidfd polled with
/// `exited`. A record in the released form ([`RELEASED`]) means a dead owner only once its
/// pidfd says it has exited. A living owner prints that form in one race (`#1595`): when a
/// thread other than the leader execs, `de_thread` (fs/exec.c) gives it the leader's pid
/// (`exchange_tids`) and then releases the old leader, so a read that found the old leader
/// just before cannot lock its signal handlers. The pid names the new leader before the old
/// one is released, so reading again gets a whole record; a second released form from an
/// owner that still lives is [`OWNER_RELEASED_ALIVE`].
fn owner_stat(
    mut read: impl FnMut() -> Result<String, Unavailable>,
    mut exited: impl FnMut() -> Result<bool, Unavailable>,
) -> Result<Stat, Unavailable> {
    for _ in 0..2 {
        match stat(&read()?) {
            Err(error) if released(&error) => {
                if exited()? {
                    return Err(unavailable("owner dead"));
                }
            }
            whole_or_failure => return whole_or_failure,
        }
    }
    Err(unavailable(OWNER_RELEASED_ALIVE))
}
struct Snapshot {
    /// The scanning thread's CPU time for the whole snapshot.
    spent: Duration,
    /// The wall time the whole snapshot took.
    took: Duration,
    captured: Instant,
    /// Stat files the snapshot read, of the PIDs it walked.
    #[cfg(test)]
    reads: usize,
    /// The PIDs the snapshot read, so a test can say which PIDs a warm scan read.
    #[cfg(test)]
    read_pids: Vec<u32>,
    keys: HashSet<u64>,
    /// Shared by `Arc`, so owners of one group retain its member rows once.
    values: Result<HashMap<u64, Arc<GroupTicks>>, Unavailable>,
}
#[derive(Default)]
struct Registry {
    next: u64,
    owners: HashMap<u64, Weak<Owner>>,
    compatibility: HashMap<u32, (Arc<Owner>, Instant)>,
    snapshot: Option<Snapshot>,
    census: SessionCache,
}
static REGISTRY: OnceLock<Mutex<Registry>> = OnceLock::new();
fn registry() -> &'static Mutex<Registry> {
    REGISTRY.get_or_init(|| Mutex::new(Registry::default()))
}
/// The number of process-group registrations that are live in this process: every
/// [`ProcessGroupCpu`] still alive, plus each group [`subtree_cpu_seconds`] still holds.
/// Each one is sampled by every shared snapshot.
pub fn live_registrations() -> Result<usize, Unavailable> {
    let registry = registry()
        .lock()
        .map_err(|_| unavailable("poisoned CPU registry"))?;
    Ok(registry
        .owners
        .values()
        .filter(|owner| owner.strong_count() > 0)
        .count())
}
impl Registry {
    fn create(&mut self, pgid: u32, path: &Path) -> Result<Arc<Owner>, Unavailable> {
        self.create_bounded(pgid, path, MAX_GROUPS)
    }
    fn create_bounded(
        &mut self,
        pgid: u32,
        path: &Path,
        max_groups: usize,
    ) -> Result<Arc<Owner>, Unavailable> {
        if !(2..=i32::MAX as u32).contains(&pgid) {
            return Err(unavailable("invalid process group"));
        }
        // Either public API can reclaim expired compatibility registrations.
        let now = compat_now();
        self.compatibility
            .retain(|_, (_, used)| now.saturating_duration_since(*used) <= SNAPSHOT_TTL);
        self.owners.retain(|_, owner| owner.strong_count() > 0);
        if self.owners.len() >= max_groups {
            return Err(unavailable("owner bound"));
        }
        let proc = Proc::new(path)?;
        let pair = proc
            .pair(pgid, Deadline::scan())
            .map_err(Unavailable::from)?;
        if pair.original.group != pgid {
            return Err(unavailable("owner is not the process-group leader"));
        }
        self.next = self
            .next
            .checked_add(1)
            .ok_or_else(|| unavailable("owner key exhausted"))?;
        let owner = Arc::new(Owner {
            key: self.next,
            pgid,
            session: pair.original.session,
            proc,
            pair,
        });
        self.owners.insert(owner.key, Arc::downgrade(&owner));
        Ok(owner)
    }
    fn seconds(&mut self, owner: &Owner) -> Result<f64, Unavailable> {
        Ok(self.sample(owner, None)?.0)
    }
    fn reading(
        &mut self,
        owner: &Owner,
        budget_seconds: f64,
    ) -> Result<(f64, Option<String>), Unavailable> {
        self.sample(owner, Some(budget_seconds))
    }
    /// One reading, with the member breakdown formatted only when `budget_seconds`
    /// is given and the reading reaches it.
    fn sample(
        &mut self,
        owner: &Owner,
        budget_seconds: Option<f64>,
    ) -> Result<(f64, Option<String>), Unavailable> {
        let deadline = Deadline::scan();
        owner.authenticate(deadline)?;
        let fresh = self.snapshot.as_ref().is_some_and(|snapshot| {
            snapshot.captured.elapsed() <= SNAPSHOT_TTL && snapshot.keys.contains(&owner.key)
        });
        if !fresh {
            let owners: Vec<_> = self.owners.values().filter_map(Weak::upgrade).collect();
            let active: Vec<_> = owners
                .iter()
                .filter(|entry| entry.authenticate(deadline).is_ok())
                .collect();
            let groups = active.iter().map(|entry| entry.pgid).collect();
            let source = KernelSource {
                proc: &owner.proc,
                bound: MAX_MEMBERS,
                sessions: active.iter().map(|entry| entry.session).collect(),
                cache: std::cell::RefCell::new(&mut self.census),
                reads: std::cell::Cell::new(0),
                #[cfg(test)]
                read_pids: std::cell::RefCell::new(Vec::new()),
            };
            let started = thread_cpu();
            let started_wall = Instant::now();
            let values = scan(&source, &groups, deadline).map(|totals| {
                let totals: HashMap<_, _> = totals
                    .into_iter()
                    .map(|(pgid, group)| (pgid, Arc::new(group)))
                    .collect();
                let mut values = HashMap::new();
                for entry in active {
                    // Authenticate again: the root may have detached during the scan.
                    if entry.authenticate(deadline).is_ok() {
                        if let Some(group) = totals.get(&entry.pgid) {
                            values.insert(entry.key, Arc::clone(group));
                        }
                    }
                }
                values
            });
            #[cfg(test)]
            let reads = source.reads.get();
            #[cfg(test)]
            let read_pids = source.read_pids.borrow().clone();
            let spent = thread_cpu().saturating_sub(started);
            let captured = Instant::now();
            self.snapshot = Some(Snapshot {
                spent,
                took: captured.duration_since(started_wall),
                captured,
                #[cfg(test)]
                reads,
                #[cfg(test)]
                read_pids,
                keys: owners.iter().map(|entry| entry.key).collect(),
                values,
            });
        }
        owner.authenticate(deadline)?;
        let snapshot = self
            .snapshot
            .as_ref()
            .ok_or_else(|| unavailable("missing snapshot"))?;
        if snapshot.spent > SCAN_TIME {
            return Err(unavailable("scan deadline"));
        }
        if snapshot.took > SCAN_WALL_TIME {
            return Err(unavailable("scan wall deadline"));
        }
        let group = snapshot
            .values
            .as_ref()
            .map_err(Clone::clone)?
            .get(&owner.key)
            .ok_or_else(|| unavailable("no measured members"))?;
        let rate = clk_tck()?;
        let seconds = group.total_ticks as f64 / rate as f64;
        let breakdown = budget_seconds
            .filter(|budget| seconds >= *budget)
            .map(|_| breach_breakdown(rate, group));
        Ok((seconds, breakdown))
    }
}

/// Owned invocation identity. Create at spawn and retain until its monitor stops.
/// This object never rebinds to a later occupant of the same numeric PID/PGID.
pub struct ProcessGroupCpu {
    owner: Arc<Owner>,
}
impl ProcessGroupCpu {
    /// Authenticate the process-group leader and register for shared sampling.
    pub fn new(pgid: u32) -> Result<Self, Unavailable> {
        let mut registry = registry()
            .lock()
            .map_err(|_| unavailable("poisoned CPU registry"))?;
        Ok(Self {
            owner: registry.create(pgid, Path::new("/proc"))?,
        })
    }
    /// Checked CPU seconds, or typed unavailability rather than a partial/zero sum.
    pub fn seconds(&self) -> Result<f64, Unavailable> {
        registry()
            .lock()
            .map_err(|_| unavailable("poisoned CPU registry"))?
            .seconds(&self.owner)
    }
    /// Checked CPU seconds and, only when they reach `budget_seconds`, the breach
    /// breakdown naming every counted member's PID and own/waited-child ticks, which
    /// sum to the reported total. A non-crossing reading surfaces no breakdown.
    pub fn reading(&self, budget_seconds: f64) -> Result<(f64, Option<String>), Unavailable> {
        registry()
            .lock()
            .map_err(|_| unavailable("poisoned CPU registry"))?
            .reading(&self.owner, budget_seconds)
    }
}

/// Compatibility projection. New monitors should retain [`ProcessGroupCpu`] instead.
pub fn subtree_cpu_seconds(pgid: u32) -> Option<f64> {
    if !(2..=i32::MAX as u32).contains(&pgid) {
        return None;
    }
    let mut registry = registry().lock().ok()?;
    let now = compat_now();
    registry
        .compatibility
        .retain(|_, (_, used)| now.saturating_duration_since(*used) <= SNAPSHOT_TTL);
    let cached = registry
        .compatibility
        .get(&pgid)
        .map(|(owner, _)| Arc::clone(owner));
    let owner = match cached {
        Some(owner) if owner.authenticate(Deadline::scan()).is_ok() => owner,
        _ => {
            registry.compatibility.remove(&pgid);
            registry.create(pgid, Path::new("/proc")).ok()?
        }
    };
    // Stamped when the reading completes, not before its scan (#2773): the entry's age must
    // not include the scan itself, or a scan slower than SNAPSHOT_TTL would expire it before
    // the next call. Recorded whether or not the reading succeeded, as before.
    let reading = registry.seconds(&owner).ok();
    registry
        .compatibility
        .insert(pgid, (Arc::clone(&owner), compat_now()));
    reading
}

/// Uncached observation from an explicit authentic procfs/PID view, not synthetic stat files.
pub fn subtree_cpu_seconds_in(pgid: u32, proc_root: &Path) -> Option<f64> {
    if !(2..=i32::MAX as u32).contains(&pgid) {
        return None;
    }
    let mut local = Registry::default();
    let owner = local.create(pgid, proc_root).ok()?;
    local.seconds(&owner).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::fs;
    use std::path::PathBuf;
    use std::rc::Rc;
    use std::sync::atomic::{AtomicU32, Ordering};

    /// A throwaway procfs root. Deliberately NOT `tempfile`: adding a dev-dependency would
    /// need a registry fetch, and this test only needs a unique directory it removes itself.
    struct TmpRoot(PathBuf);
    impl TmpRoot {
        fn new(label: &str) -> Self {
            static N: AtomicU32 = AtomicU32::new(0);
            let p = std::env::temp_dir().join(format!(
                "proccpu-{}-{}-{}",
                label,
                std::process::id(),
                N.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = fs::remove_dir_all(&p);
            fs::create_dir_all(&p).unwrap();
            TmpRoot(p)
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }
    impl Drop for TmpRoot {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// A synthetic procfs proves the field offsets and the aggregation rule without
    /// depending on live process timing. The layout deliberately includes a comm with a
    /// space and a ')' in it, which is the exact case a naive whitespace split gets wrong.
    fn write_stat(root: &Path, pid: u32, comm: &str, pgrp: u32, cpu: [u64; 4]) {
        let dir = root.join(pid.to_string());
        fs::create_dir_all(&dir).unwrap();
        let mut f = vec![format!("{pid}"), format!("({comm})"), "R".into()];
        f.push("1".into()); // ppid
        f.push(pgrp.to_string()); // pgrp
        for _ in 0..6 {
            f.push("0".into()); // session..cmajflt fillers
        }
        f.push("0".into());
        f.push("0".into());
        f.push(cpu[0].to_string()); // utime
        f.push(cpu[1].to_string()); // stime
        f.push(cpu[2].to_string()); // cutime
        f.push(cpu[3].to_string()); // cstime
        fs::write(dir.join("stat"), f.join(" ")).unwrap();
    }

    #[test]
    fn sums_only_the_named_group_and_includes_reaped_children() {
        let tmp = TmpRoot::new("group");
        let root = tmp.path();
        // Two members of the target group, plus one process in a DIFFERENT group whose CPU
        // must not be attributed to the step.
        write_stat(root, 100, "leader", 100, [10, 5, 20, 5]);
        write_stat(root, 101, "child (x)", 100, [30, 0, 0, 0]);
        write_stat(root, 200, "stranger", 200, [9999, 9999, 9999, 9999]);
        let got = synthetic_seconds(100, root).unwrap();
        // (10+5+20+5) + (30) = 70 ticks
        assert!(
            (got - 70.0 / clk_tck().unwrap() as f64).abs() < 1e-9,
            "expected the two group members' own+reaped CPU and nothing from the stranger, got {got}"
        );
    }

    #[test]
    fn zero_is_a_reading_but_absence_is_unknown() {
        let tmp = TmpRoot::new("absent");
        write_stat(tmp.path(), 100, "leader", 100, [0, 0, 0, 0]);
        assert_eq!(synthetic_seconds(100, tmp.path()), Some(0.0));
        assert_eq!(synthetic_seconds(999, tmp.path()), None);
    }

    #[test]
    fn unreadable_or_malformed_procfs_is_unknown() {
        let tmp = TmpRoot::new("malformed");
        assert_eq!(synthetic_seconds(100, &tmp.path().join("missing")), None);
        let dir = tmp.path().join("100");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("stat"), "malformed").unwrap();
        assert_eq!(synthetic_seconds(100, tmp.path()), None);
    }

    #[test]
    fn refuses_degenerate_pgids() {
        // pgid 0 means "my own group" and 1 is init; either would attribute unrelated CPU
        // to the step and reap it spuriously, so both must be refused, not measured.
        assert_eq!(subtree_cpu_seconds(0), None);
        assert_eq!(subtree_cpu_seconds(1), None);
    }
    struct Row {
        original: Stat,
        bits: i16,
        fresh: Result<Option<Stat>, Unavailable>,
    }
    impl Observation for Row {
        fn original(&self) -> &Stat {
            &self.original
        }
        fn valid(&self, _deadline: Deadline) -> Result<bool, Unavailable> {
            accept(self.bits, &self.original, || self.fresh.clone())
        }
    }
    struct Files<'a>(&'a Path);
    impl Source for Files<'_> {
        type Row = Row;
        fn samples(
            &self,
            groups: &HashSet<u32>,
            _deadline: Deadline,
        ) -> Result<Vec<Row>, Unavailable> {
            let mut rows = Vec::new();
            for entry in fs::read_dir(self.0)? {
                let original = stat(&fs::read_to_string(entry?.path().join("stat"))?)?;
                if groups.contains(&original.group) {
                    rows.push(Row {
                        original,
                        bits: 0,
                        fresh: Ok(None),
                    });
                }
            }
            Ok(rows)
        }
    }
    // Fixture adaptation only: fake lifecycle observations feed the same two-phase
    // aggregation. Live APIs never authenticate an ordinary directory as procfs.
    fn synthetic_seconds(pgid: u32, root: &Path) -> Option<f64> {
        scan(&Files(root), &HashSet::from([pgid]), Deadline::scan())
            .ok()?
            .get(&pgid)
            .and_then(|group| {
                clk_tck()
                    .ok()
                    .map(|rate| group.total_ticks as f64 / rate as f64)
            })
    }

    /// #1597 proccpu-breach-breakdown: a fixture scan planted as the cached snapshot
    /// explains a crossing reading with every counted PID and its own/waited split,
    /// while the same snapshot under a larger budget surfaces no breakdown. The
    /// stranger in another group is in neither the total nor the record.
    #[test]
    fn a_crossing_cached_snapshot_names_every_member_and_a_non_crossing_one_does_not() {
        use std::os::unix::process::CommandExt;
        let tmp = TmpRoot::new("breach-breakdown");
        write_stat(tmp.path(), 101, "child", 100, [30, 0, 7, 3]);
        write_stat(tmp.path(), 100, "leader", 100, [10, 5, 20, 5]);
        write_stat(tmp.path(), 200, "stranger", 200, [9999, 9999, 9999, 9999]);
        let mut group = scan(&Files(tmp.path()), &HashSet::from([100]), Deadline::scan())
            .unwrap()
            .remove(&100)
            .unwrap();
        // (10+5 own, 20+5 waited) + (30 own, 7+3 waited) = 80 ticks.
        assert_eq!(group.total_ticks, 80);
        assert_eq!(
            group
                .members
                .iter()
                .map(|member| member.own_ticks + member.waited_ticks)
                .sum::<u64>(),
            group.total_ticks
        );
        // Planted PID-descending, so the record's PID order is the formatter's doing.
        group
            .members
            .sort_by_key(|member| std::cmp::Reverse(member.pid));
        let rate = clk_tck().unwrap();
        let mut child = std::process::Command::new("/bin/sleep")
            .arg("30")
            .process_group(0)
            .spawn()
            .unwrap();
        let mut registry = Registry::default();
        let readings = registry
            .create(child.id(), Path::new("/proc"))
            .map(|owner| {
                registry.snapshot = Some(Snapshot {
                    spent: Duration::ZERO,
                    took: Duration::ZERO,
                    // Dated in the future, so it stays inside the freshness window
                    // however long a loaded host delays this thread.
                    captured: Instant::now() + Duration::from_secs(3600),
                    reads: 0,
                    read_pids: Vec::new(),
                    keys: HashSet::from([owner.key]),
                    values: Ok(HashMap::from([(owner.key, Arc::new(group))])),
                });
                (
                    registry.reading(&owner, 80.0 / rate as f64),
                    registry.reading(&owner, 81.0 / rate as f64),
                )
            });
        let _ = child.kill();
        let _ = child.wait();
        let (crossing, below) = readings.unwrap();
        assert_eq!(
            crossing.unwrap(),
            (
                80.0 / rate as f64,
                Some(format!(
                    "procfs breach breakdown: clk_tck={rate} total_ticks=80 \
                     pid=100 own_ticks=15 waited_ticks=25; \
                     pid=101 own_ticks=30 waited_ticks=10"
                ))
            )
        );
        assert_eq!(below.unwrap(), (80.0 / rate as f64, None));
    }

    #[test]
    fn shared_canonical_lifecycle_corpus() {
        struct Corpus<'a>(&'a serde_json::Value);
        impl Source for Corpus<'_> {
            type Row = Row;
            fn samples(
                &self,
                groups: &HashSet<u32>,
                _deadline: Deadline,
            ) -> Result<Vec<Row>, Unavailable> {
                self.0["rows"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter(|raw| groups.contains(&(raw["group"].as_u64().unwrap() as u32)))
                    .map(|raw| {
                        let original = Stat {
                            pid: raw["pid"].as_u64().unwrap() as u32,
                            group: raw["group"].as_u64().unwrap() as u32,
                            session: 0,
                            state: 'R',
                            own_ticks: raw["ticks"].as_u64().unwrap(),
                            waited_ticks: 0,
                        };
                        let fresh = if let Some(error) = raw["error"].as_str() {
                            Err(unavailable(error))
                        } else if raw["state"] == "gone" {
                            Ok(None)
                        } else {
                            Ok(Some(Stat {
                                pid: raw["fresh_pid"].as_u64().unwrap_or(u64::from(original.pid))
                                    as u32,
                                group: original.group,
                                session: 0,
                                state: raw["state"].as_str().unwrap().chars().next().unwrap(),
                                own_ticks: raw["fresh_ticks"].as_u64().unwrap_or(0),
                                waited_ticks: 0,
                            }))
                        };
                        Ok(Row {
                            original,
                            bits: raw["poll"].as_i64().unwrap() as i16,
                            fresh,
                        })
                    })
                    .collect()
            }
        }
        let cases: serde_json::Value =
            serde_json::from_str(include_str!("../tests/fixtures/proccpu-generation.json"))
                .unwrap();
        for case in cases.as_array().unwrap() {
            let result = scan(&Corpus(case), &HashSet::from([100]), Deadline::scan());
            if case["error"] == true {
                assert!(result.is_err(), "{}", case["name"]);
            } else {
                assert_eq!(
                    result.unwrap().get(&100).map(|group| group.total_ticks),
                    case["expected"].as_u64(),
                    "{}",
                    case["name"]
                );
            }
            println!("canonical CPU case: {}", case["name"]);
        }
    }

    #[test]
    fn all_samples_precede_every_validation() {
        struct OrderedRow {
            row: Stat,
            events: Rc<RefCell<Vec<&'static str>>>,
        }
        impl Observation for OrderedRow {
            fn original(&self) -> &Stat {
                &self.row
            }
            fn valid(&self, _deadline: Deadline) -> Result<bool, Unavailable> {
                assert_eq!(&self.events.borrow()[..3], &["sample", "sample", "sample"]);
                self.events.borrow_mut().push("validate");
                Ok(true)
            }
        }
        struct OrderedSource(Rc<RefCell<Vec<&'static str>>>);
        impl Source for OrderedSource {
            type Row = OrderedRow;
            fn samples(
                &self,
                _groups: &HashSet<u32>,
                _deadline: Deadline,
            ) -> Result<Vec<OrderedRow>, Unavailable> {
                Ok((0..3)
                    .map(|index| {
                        self.0.borrow_mut().push("sample");
                        OrderedRow {
                            row: Stat {
                                pid: 100 + index,
                                group: 100,
                                session: 0,
                                state: 'R',
                                own_ticks: 1,
                                waited_ticks: 0,
                            },
                            events: Rc::clone(&self.0),
                        }
                    })
                    .collect())
            }
        }
        let events = Rc::new(RefCell::new(Vec::new()));
        assert_eq!(
            scan(
                &OrderedSource(Rc::clone(&events)),
                &HashSet::from([100]),
                Deadline::scan()
            )
            .unwrap()[&100]
                .total_ticks,
            3
        );
        assert_eq!(
            *events.borrow(),
            ["sample", "sample", "sample", "validate", "validate", "validate"]
        );
    }

    /// The record the kernel prints for a task reaped while its stat is read
    /// (`do_task_stat`, fs/proc/array.c): `get_pid_task` still found the task, but
    /// `lock_task_sighand` then failed, `__exit_signal` (kernel/exit.c) having cleared its
    /// signal handlers after unhashing it, so ppid, pgrp and session keep their defaults:
    /// 0, -1 and -1, as do utime and stime (0, 0), which a whole-process record computes only
    /// under that lock. Its flags carry `PF_EXITING` (0x4). Fifteen fields after the name,
    /// then thirty-five more.
    fn released_stat() -> String {
        format!(
            "4242 (sleep) X 0 -1 -1 0 -1 4194564 0 0 0 0 0 0 0 0{}\n",
            " 0".repeat(35)
        )
    }

    /// The same task's record while it lives, leading its own group and session, with 5 + 3
    /// ticks.
    fn whole_stat() -> String {
        format!(
            "4242 (sleep) S 1 4242 4242 0 -1 4194560 0 0 0 0 5 3 0 0{}\n",
            " 0".repeat(35)
        )
    }

    /// `#1595`: a task reaped while a scan reads its stat is a task that has gone, as when
    /// the stat no longer opens or reads (ENOENT, ESRCH), not a malformed record. Read as
    /// malformed, one such task anywhere on a busy host failed the whole snapshot
    /// ("malformed stat"). Only that exact form is: a negative group under a living parent
    /// stays malformed.
    #[test]
    fn a_stat_printed_while_its_task_is_reaped_is_released_not_malformed() {
        assert_eq!(stat(&released_stat()).unwrap_err(), unavailable(RELEASED));
        let living_parent = released_stat().replacen(" X 0 -1 -1 ", " S 1 -1 -1 ", 1);
        assert_eq!(
            stat(&living_parent).unwrap_err(),
            unavailable("malformed stat")
        );
        let parsed = stat(&whole_stat()).unwrap();
        assert_eq!(
            (parsed.pid, parsed.group, parsed.session, parsed.ticks()),
            (4242, 4242, 4242, 8)
        );
    }

    /// [`owner_stat`] over scripted reads and pidfd polls: the pid and ticks it found, or its
    /// reason, then how many reads and polls it made. An unscripted read or poll fails the test.
    fn owner_verdict(reads: &[&str], polls: &[bool]) -> (Result<(u32, u64), String>, usize, usize) {
        let (mut reads_left, mut polls_left) = (reads.iter(), polls.iter());
        let (mut read_count, mut poll_count) = (0, 0);
        let verdict = owner_stat(
            || {
                read_count += 1;
                Ok(reads_left.next().expect("an unscripted read").to_string())
            },
            || {
                poll_count += 1;
                Ok(*polls_left.next().expect("an unscripted poll"))
            },
        );
        (
            verdict
                .map(|found| (found.pid, found.ticks()))
                .map_err(|error| error.0),
            read_count,
            poll_count,
        )
    }

    /// `#1595`, cold review: a released owner stat means "owner dead" only once the owner's
    /// pidfd says it has exited. A living owner prints that form in one race, a non-leader
    /// thread's exec, so its stat is read once more; a second released form from an owner
    /// that still lives is a transient failure, never "owner dead". A whole record, or
    /// garbage, needs no poll.
    #[test]
    fn a_released_owner_stat_is_a_dead_owner_only_once_its_pidfd_has_exited() {
        let (whole, released) = (whole_stat(), released_stat());
        let lived = "owner stat released while the owner lived".to_string();
        let dead = "owner dead".to_string();
        assert_eq!(owner_verdict(&[&whole], &[]), (Ok((4242, 8)), 1, 0));
        assert_eq!(
            owner_verdict(&["4242 (sleep)"], &[]),
            (Err("malformed stat".to_string()), 1, 0)
        );
        assert_eq!(
            owner_verdict(&[&released], &[true]),
            (Err(dead.clone()), 1, 1)
        );
        assert_eq!(
            owner_verdict(&[&released, &whole], &[false]),
            (Ok((4242, 8)), 2, 1)
        );
        assert_eq!(
            owner_verdict(&[&released, &released], &[false, true]),
            (Err(dead), 2, 2)
        );
        assert_eq!(
            owner_verdict(&[&released, &released], &[false, false]),
            (Err(lived), 2, 2)
        );
        assert_eq!(exited(0), Ok(false));
        assert_eq!(exited(libc::POLLIN), Ok(true));
        assert_eq!(exited(libc::POLLIN | libc::POLLRDNORM), Ok(true));
        assert_eq!(exited(libc::POLLHUP), Ok(true));
        assert!(exited(libc::POLLERR).is_err());
        assert!(exited(libc::POLLRDNORM).is_err());
    }

    /// `#1595`: every read of a task's stat treats a released task as gone. The scan skips
    /// it, a new pair is refused as gone (so the scan skips it too), a held member counts as
    /// no longer valid, while garbage still fails each of them.
    #[test]
    fn each_stat_read_treats_a_released_task_as_gone_and_garbage_as_a_failure() {
        let esrch = || io::Error::from_raw_os_error(libc::ESRCH);
        let garbage = || Ok::<_, io::Error>("4242 (sleep)".to_string());
        assert!(scanned_stat(Ok(released_stat())).unwrap().is_none());
        assert!(scanned_stat(Err(esrch())).unwrap().is_none());
        assert!(
            scanned_stat(Err(io::Error::from_raw_os_error(libc::ENOENT)))
                .unwrap()
                .is_none()
        );
        assert!(scanned_stat(garbage()).is_err());
        let normal = whole_stat();
        assert_eq!(
            scanned_stat(Ok(normal.clone())).unwrap().unwrap().group,
            4242
        );
        assert!(matches!(
            pair_stat(Ok(released_stat())),
            Err(PairError::Io(error)) if gone(&error)
        ));
        assert!(matches!(
            pair_stat(garbage()),
            Err(PairError::Unavailable(_))
        ));
        assert_eq!(
            pair_stat(Ok(normal.clone())).ok().map(|found| found.pid),
            Some(4242)
        );
        assert!(held_stat(Ok(released_stat())).unwrap().is_none());
        assert!(held_stat(Err(esrch())).unwrap().is_none());
        assert!(held_stat(garbage()).is_err());
        assert_eq!(held_stat(Ok(normal)).unwrap().unwrap().pid, 4242);
    }

    #[test]
    fn stat_fdinfo_and_synthetic_root_refusals() {
        for text in ["Pid: -1\nPid: 100\n", "Pid: 0", "Pid: nope", ""] {
            assert!(fd_pid(text).is_err());
        }
        assert_eq!(fd_pid("Pid: -1\n").unwrap(), -1);
        assert_eq!(fd_pid("Pid: 100\n").unwrap(), 100);
        for counter in ["-1", "18446744073709551616"] {
            assert!(stat(&format!(
                "100 (x) R 1 100 {}{counter} 0 0 0",
                "0 ".repeat(8)
            ))
            .is_err());
        }
        let tmp = TmpRoot::new("not-procfs");
        write_stat(tmp.path(), 100, "leader", 100, [0, 0, 0, 0]);
        assert_eq!(subtree_cpu_seconds_in(100, tmp.path()), None);
    }

    /// How long a native test waits on its fixture (its next line of output, a state it must
    /// reach) before it calls the run hung: a stop for a hang, never a measure of speed (owner
    /// rule 346, #2765).
    const NATIVE_HANG_TIMEOUT: Duration = Duration::from_secs(120);

    struct Native {
        child: std::process::Child,
        output: std::io::BufReader<std::process::ChildStdout>,
        _root: TmpRoot,
    }
    impl Native {
        fn start(mode: &str) -> Self {
            use std::os::unix::process::CommandExt;
            use std::process::{Command, Stdio};
            let root = TmpRoot::new(mode);
            let source = root.path().join("helper.c");
            let binary = root.path().join("helper");
            fs::write(&source, include_str!("../tests/fixtures/proccpu-helper.c")).unwrap();
            assert!(Command::new("cc")
                .args(["-Wall", "-Wextra", "-Werror", "-pthread"])
                .arg(source)
                .arg("-o")
                .arg(&binary)
                .status()
                .unwrap()
                .success());
            let mut command = Command::new(binary);
            command
                .arg(mode)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped());
            // setsid, not just a new process group: the helper leads its own
            // session, so a registered group's session is distinct from the
            // test process's session however the host groups its processes.
            // SAFETY: the closure runs in the child after fork and only calls
            // setsid before exec.
            unsafe {
                command.pre_exec(|| {
                    if libc::setsid() == -1 {
                        return Err(std::io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
            let mut child = command.spawn().unwrap();
            let output = std::io::BufReader::new(child.stdout.take().unwrap());
            Self {
                child,
                output,
                _root: root,
            }
        }
        fn line(&mut self) -> String {
            use std::io::BufRead;
            let mut event = libc::pollfd {
                fd: self.output.get_ref().as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            // The fixture's next line is the event; the timeout only stops a hung run, so a hot
            // host just waits longer (owner rule 346, #2765).
            let hung = i32::try_from(NATIVE_HANG_TIMEOUT.as_millis()).unwrap();
            // SAFETY: event describes one live owned pipe; finite wait only in the native test.
            assert_eq!(
                unsafe { libc::poll(&mut event, 1, hung) },
                1,
                "native fixture output deadline: no line within {NATIVE_HANG_TIMEOUT:?}"
            );
            let mut line = String::new();
            self.output.read_line(&mut line).unwrap();
            line.trim().into()
        }
        fn send(&mut self, byte: u8) {
            use std::io::Write;
            self.child
                .stdin
                .as_mut()
                .unwrap()
                .write_all(&[byte])
                .unwrap();
            self.child.stdin.as_mut().unwrap().flush().unwrap();
        }
    }
    impl Drop for Native {
        fn drop(&mut self) {
            // Only the fixture process started by this object is signalled/reaped.
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }

    #[test]
    fn native_unreaped_zombie_and_reaping_preserve_cpu() {
        let mut child = Native::start("zombie");
        let zombie = child.line().parse::<u32>().unwrap();
        let reader = ProcessGroupCpu::new(child.child.id()).unwrap();
        let pair = reader
            .owner
            .proc
            .pair(zombie, Deadline::scan())
            .map_err(Unavailable::from)
            .unwrap();
        assert_eq!(pair.original.state, 'Z');
        assert!(pair.original.ticks() > 0);
        assert!(pair.valid(Deadline::scan()).unwrap());
        let before = reader.seconds().unwrap();
        assert!(before >= pair.original.ticks() as f64 / clk_tck().unwrap() as f64);
        child.send(b'r');
        assert_eq!(child.line(), "reaped");
        assert!(!pair.valid(Deadline::scan()).unwrap());
        registry().lock().unwrap().snapshot = None;
        assert!(reader.seconds().unwrap() >= before);
        child.send(b'x');
    }

    #[test]
    fn native_exited_leader_with_live_worker_remains_measurable() {
        let mut child = Native::start("leader");
        assert_eq!(child.line(), "worker");
        let reader = ProcessGroupCpu::new(child.child.id()).unwrap();
        // The leader thread's own exit has no event to wait on (its pidfd polls readable only
        // once the whole group has exited), so poll its state until it shows Z. The timeout
        // only stops a hung run; a hot host just waits longer (owner rule 346, #2765).
        let hung = Instant::now() + NATIVE_HANG_TIMEOUT;
        loop {
            let current =
                stat(&read_record(&reader.owner.pair.file, Deadline::scan()).unwrap()).unwrap();
            if current.state == 'Z' {
                break;
            }
            assert!(
                Instant::now() < hung,
                "the exited leader did not show Z within {NATIVE_HANG_TIMEOUT:?}"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(reader.owner.pair.valid(Deadline::scan()).unwrap());
        let before = reader.seconds().unwrap();
        child.send(b'b');
        assert_eq!(child.line(), "worked");
        registry().lock().unwrap().snapshot = None;
        assert!(reader.seconds().unwrap() > before);
        child.send(b'x');
    }

    #[test]
    fn invocation_keys_and_shared_snapshot_do_not_rebind() {
        let mut child = Native::start("zombie");
        let _ = child.line();
        let mut registry = Registry::default();
        let first = registry
            .create(child.child.id(), Path::new("/proc"))
            .unwrap();
        let second = registry
            .create(child.child.id(), Path::new("/proc"))
            .unwrap();
        assert_ne!(first.key, second.key);
        let reading = registry.seconds(&first).unwrap();
        let captured = registry.snapshot.as_ref().unwrap().captured;
        assert_eq!(registry.seconds(&second).unwrap(), reading);
        assert_eq!(registry.snapshot.as_ref().unwrap().captured, captured);
        child.send(b'r');
        assert_eq!(child.line(), "reaped");
        child.send(b'x');
        assert!(child.child.wait().unwrap().success());
        assert!(
            registry.seconds(&first).is_err(),
            "cached reading requires a still-attached owner generation"
        );
        assert!(registry.seconds(&second).is_err());
    }

    /// A scan that waits to be scheduled has done no work. Under load a scan that needed
    /// a few hundred milliseconds of CPU took up to a second of wall time, and a
    /// one-second wall bound refused it. An off-CPU stall longer than the whole CPU
    /// budget must still yield a reading.
    #[test]
    fn an_off_cpu_stall_does_not_use_up_the_scan_budget() {
        use std::os::unix::process::CommandExt;
        let mut child = std::process::Command::new("/bin/sleep")
            .arg("30")
            .process_group(0)
            .spawn()
            .unwrap();
        let mut registry = Registry::default();
        let owner = registry.create(child.id(), Path::new("/proc"));
        let reading = owner.map(|owner| {
            STALL_NEXT_SCAN.with(|stall| stall.set(SCAN_TIME + Duration::from_millis(200)));
            let started = Instant::now();
            let reading = registry.seconds(&owner);
            (started.elapsed(), reading)
        });
        let _ = child.kill();
        let _ = child.wait();
        let (elapsed, reading) = reading.unwrap();
        assert!(elapsed > SCAN_TIME, "the stall did not happen");
        assert!(reading.unwrap() >= 0.0);
    }

    /// #2773: a compatibility entry is stamped when its reading completes, so a first scan
    /// slower than `SNAPSHOT_TTL` does not expire it before the next call. The scan's length
    /// is the clock seam, not a sleep: the next live scan moves this thread's cache clock past
    /// the TTL, and the call right after it must reuse the same owner.
    #[test]
    fn a_slow_first_scan_does_not_expire_its_own_compatibility_entry() {
        // Alone in its own process, so no other test thread uses the global registry meanwhile.
        if run_isolated_native_case(
            "proccpu::tests::a_slow_first_scan_does_not_expire_its_own_compatibility_entry",
        ) {
            return;
        }
        use std::os::unix::process::CommandExt;
        let mut child = std::process::Command::new("/bin/sleep")
            .arg("30")
            .process_group(0)
            .spawn()
            .unwrap();
        let pid = child.id();
        // The cache's clock moves only when this test moves it: real time cannot expire the
        // entry between the two calls, whatever the host's load.
        FROZEN_CLOCK.with(|clock| clock.set(Some(Instant::now())));
        let slow_scan = SNAPSHOT_TTL + Duration::from_millis(1);
        ADVANCE_DURING_NEXT_SCAN.with(|advance| advance.set(slow_scan));
        let first = subtree_cpu_seconds(pid);
        let key = registry()
            .lock()
            .unwrap()
            .compatibility
            .get(&pid)
            .map(|entry| entry.0.key);
        let second = subtree_cpu_seconds(pid);
        let again = registry()
            .lock()
            .unwrap()
            .compatibility
            .get(&pid)
            .map(|entry| entry.0.key);
        registry().lock().unwrap().compatibility.remove(&pid);
        ADVANCE_DURING_NEXT_SCAN.with(|advance| advance.set(Duration::ZERO));
        CLOCK_OFFSET.with(|offset| offset.set(Duration::ZERO));
        FROZEN_CLOCK.with(|clock| clock.set(None));
        let _ = child.kill();
        let _ = child.wait();
        assert!(
            first.is_some() && second.is_some(),
            "readings {first:?} {second:?}"
        );
        assert!(
            key.is_some(),
            "no compatibility entry after the first reading"
        );
        assert_eq!(
            again, key,
            "the second call made a new owner: the entry expired during its own scan"
        );
    }

    /// The CPU budget still bounds the work: a scan that keeps the thread busy past it
    /// is refused, rather than allowed to run on.
    #[test]
    fn scan_work_past_the_cpu_budget_is_refused() {
        struct Burner;
        impl Source for Burner {
            type Row = Row;
            fn samples(
                &self,
                _groups: &HashSet<u32>,
                deadline: Deadline,
            ) -> Result<Vec<Row>, Unavailable> {
                let started = Instant::now();
                loop {
                    check(deadline)?;
                    // Give up long past the budget, so a missing check cannot hang.
                    if started.elapsed() > Duration::from_secs(30) {
                        return Ok(Vec::new());
                    }
                    std::hint::black_box((0..1_000u64).sum::<u64>());
                }
            }
        }
        // A small CPU budget and a wall backstop far beyond the give-up point, so only
        // the CPU budget can refuse, however loaded the host is.
        let deadline = Deadline::within(Duration::from_millis(50), Duration::from_secs(60));
        let refused = scan(&Burner, &HashSet::new(), deadline);
        assert_eq!(refused.unwrap_err(), unavailable("scan deadline"));
    }

    /// The wall backstop bounds a scan that blocks without using CPU, which the CPU
    /// budget alone would let run on forever.
    #[test]
    fn a_blocked_scan_past_the_wall_backstop_is_refused() {
        struct Blocked;
        impl Source for Blocked {
            type Row = Row;
            fn samples(
                &self,
                _groups: &HashSet<u32>,
                deadline: Deadline,
            ) -> Result<Vec<Row>, Unavailable> {
                let started = Instant::now();
                loop {
                    check(deadline)?;
                    // Give up long past the backstop, so a missing check cannot hang.
                    if started.elapsed() > Duration::from_secs(5) {
                        return Ok(Vec::new());
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
        }
        let deadline = Deadline::within(SCAN_TIME, Duration::from_millis(200));
        let started = Instant::now();
        let refused = scan(&Blocked, &HashSet::new(), deadline);
        assert_eq!(refused.unwrap_err(), unavailable("scan wall deadline"));
        assert!(started.elapsed() >= Duration::from_millis(200));
    }

    /// A finished snapshot is refused when it overran either budget: its CPU time, or
    /// its wall time past the backstop.
    #[test]
    fn a_snapshot_over_either_budget_is_refused() {
        use std::os::unix::process::CommandExt;
        let mut child = std::process::Command::new("/bin/sleep")
            .arg("30")
            .process_group(0)
            .spawn()
            .unwrap();
        let mut registry = Registry::default();
        let readings = registry
            .create(child.id(), Path::new("/proc"))
            .map(|owner| {
                let mut reading = |spent, took| {
                    registry.snapshot = Some(Snapshot {
                        spent,
                        took,
                        // Dated in the future, so it stays inside the freshness window
                        // however long a loaded host delays this thread.
                        captured: Instant::now() + Duration::from_secs(3600),
                        reads: 0,
                        read_pids: Vec::new(),
                        keys: HashSet::from([owner.key]),
                        values: Ok(HashMap::from([(owner.key, Arc::default())])),
                    });
                    registry.seconds(&owner)
                };
                let over = Duration::from_millis(1);
                [
                    reading(SCAN_TIME + over, Duration::ZERO),
                    reading(Duration::ZERO, SCAN_WALL_TIME + over),
                    reading(SCAN_TIME, SCAN_WALL_TIME),
                ]
            });
        let _ = child.kill();
        let _ = child.wait();
        let [cpu, wall, within] = readings.unwrap();
        assert_eq!(cpu.unwrap_err(), unavailable("scan deadline"));
        assert_eq!(wall.unwrap_err(), unavailable("scan wall deadline"));
        assert_eq!(within.unwrap(), 0.0);
    }

    #[test]
    fn scanner_member_bound_and_cached_error_are_unavailable() {
        let mut child = Native::start("zombie");
        let _ = child.line();
        let mut registry = Registry::default();
        let owner = registry
            .create(child.child.id(), Path::new("/proc"))
            .unwrap();
        let mut cache = SessionCache::default();
        let bounded = scan(
            &KernelSource {
                proc: &owner.proc,
                bound: 1,
                sessions: HashSet::from([owner.session]),
                cache: RefCell::new(&mut cache),
                reads: std::cell::Cell::new(0),
                read_pids: RefCell::new(Vec::new()),
            },
            &HashSet::from([owner.pgid]),
            Deadline::scan(),
        );
        assert_eq!(bounded.unwrap_err(), unavailable("member bound"));
        // A stored refusal is reused as a refusal; it cannot become a real zero or a
        // successful scan merely because a second monitor consumes the shared snapshot.
        registry.snapshot = Some(Snapshot {
            spent: Duration::ZERO,
            took: Duration::ZERO,
            // Dated in the future, so both reads below reuse it however long a loaded host
            // delays this thread.
            captured: Instant::now() + Duration::from_secs(3600),
            reads: 0,
            read_pids: Vec::new(),
            keys: HashSet::from([owner.key]),
            values: Err(unavailable("injected scanner EACCES")),
        });
        assert_eq!(
            registry.seconds(&owner).unwrap_err(),
            unavailable("injected scanner EACCES")
        );
        assert_eq!(
            registry.seconds(&owner).unwrap_err(),
            unavailable("injected scanner EACCES")
        );
        for key in 0..MAX_GROUPS as u64 {
            registry.owners.insert(key, Arc::downgrade(&owner));
        }
        assert!(
            matches!(registry.create(child.child.id(), Path::new("/proc")), Err(error) if error == unavailable("owner bound"))
        );
        child.send(b'r');
        assert_eq!(child.line(), "reaped");
        child.send(b'x');
    }

    #[test]
    fn pid_t_range_is_refused_by_owned_and_compatibility_apis() {
        for pid in [0, 1, i32::MAX as u32 + 1, u32::MAX] {
            assert!(
                matches!(ProcessGroupCpu::new(pid), Err(error) if error == unavailable("invalid process group"))
            );
            assert_eq!(subtree_cpu_seconds(pid), None);
            assert_eq!(subtree_cpu_seconds_in(pid, Path::new("/missing")), None);
        }
    }

    #[test]
    fn new_owned_registration_evicts_expired_compatibility_owner() {
        let mut child = Native::start("zombie");
        let _ = child.line();
        let mut registry = Registry::default();
        let old = registry
            .create(child.child.id(), Path::new("/proc"))
            .unwrap();
        let old_key = old.key;
        registry.seconds(&old).unwrap();
        registry
            .compatibility
            .insert(old.pgid, (old, Instant::now() - Duration::from_secs(1)));
        let new = registry
            .create_bounded(child.child.id(), Path::new("/proc"), 1)
            .unwrap();
        assert_ne!(new.key, old_key);
        assert!(registry.compatibility.is_empty());
        assert_eq!(registry.owners.len(), 1);
        assert!(registry.seconds(&new).unwrap() >= 0.0);
        child.send(b'r');
        assert_eq!(child.line(), "reaped");
        child.send(b'x');
    }

    #[test]
    fn pairing_order_rejects_replacement_zombie_and_drops_both_handles() {
        struct Handle {
            name: &'static str,
            events: Rc<RefCell<Vec<&'static str>>>,
        }
        impl Drop for Handle {
            fn drop(&mut self) {
                self.events.borrow_mut().push(self.name);
            }
        }
        let events = Rc::new(RefCell::new(Vec::new()));
        let result = bind_pair(
            100,
            || {
                events.borrow_mut().push("pidfd-open");
                Ok(Handle {
                    name: "drop-pidfd",
                    events: Rc::clone(&events),
                })
            },
            || {
                events.borrow_mut().push("stat-open");
                Ok(Handle {
                    name: "drop-stat",
                    events: Rc::clone(&events),
                })
            },
            |_| {
                events.borrow_mut().push("stat-read");
                Ok(Stat {
                    pid: 100,
                    group: 100,
                    session: 0,
                    state: 'Z',
                    own_ticks: 999,
                    waited_ticks: 0,
                })
            },
            |_| {
                events.borrow_mut().push("fdinfo");
                Ok(-1)
            },
        );
        assert!(
            matches!(result, Err(PairError::Unavailable(error)) if error == unavailable("pidfd/stat generation mismatch"))
        );
        assert_eq!(
            *events.borrow(),
            [
                "pidfd-open",
                "stat-open",
                "stat-read",
                "fdinfo",
                "drop-stat",
                "drop-pidfd"
            ]
        );
    }

    #[test]
    fn native_nonleader_exec_preserves_held_identity() {
        let mut child = Native::start("exec");
        assert_eq!(child.line(), "thread");
        let reader = ProcessGroupCpu::new(child.child.id()).unwrap();
        let key = reader.owner.key;
        let before = reader.seconds().unwrap();
        child.send(b'e');
        assert_eq!(child.line(), "executed");
        let deadline = Deadline::scan();
        assert_eq!(
            reader
                .owner
                .proc
                .pid(&reader.owner.pair.pidfd, deadline)
                .unwrap(),
            i64::from(child.child.id())
        );
        assert_eq!(
            stat(&read_record(&reader.owner.pair.file, deadline).unwrap())
                .unwrap()
                .pid,
            child.child.id()
        );
        assert!(reader.owner.pair.valid(deadline).unwrap());
        child.send(b'b');
        assert_eq!(child.line(), "worked");
        registry().lock().unwrap().snapshot = None;
        let after = reader.seconds().unwrap();
        assert!(after > before);
        assert_eq!(reader.owner.key, key);
        println!(
            "native nonleader exec pid={} owner={key} before_cpu={before} after_cpu={after}",
            child.child.id()
        );
        child.send(b'x');
        assert!(child.child.wait().unwrap().success());
    }

    #[test]
    fn native_ptrace_reparent_keeps_zombie_until_real_parent_reaps() {
        let mut child = Native::start("trace");
        let tracee = child.line().parse::<u32>().unwrap();
        let reader = ProcessGroupCpu::new(child.child.id()).unwrap();
        let pair = reader
            .owner
            .proc
            .pair(tracee, Deadline::scan())
            .map_err(Unavailable::from)
            .unwrap();
        let waited = || {
            let text = read_record(&reader.owner.pair.file, Deadline::scan()).unwrap();
            let fields: Vec<_> = text
                .rsplit_once(')')
                .unwrap()
                .1
                .split_whitespace()
                .collect();
            fields[13].parse::<u64>().unwrap() + fields[14].parse::<u64>().unwrap()
        };
        assert_eq!(pair.original.state, 'Z');
        assert!(pair.original.ticks() > 0);
        assert!(pair.valid(Deadline::scan()).unwrap());
        assert!(fs::read_to_string(format!("/proc/{tracee}/status"))
            .unwrap()
            .contains(&format!("TracerPid:\t{}\n", child.child.id())));
        let before_waited = waited();
        let before = reader.seconds().unwrap();
        child.send(b't');
        assert_eq!(child.line(), "detached");
        assert!(fs::read_to_string(format!("/proc/{tracee}/status"))
            .unwrap()
            .contains("TracerPid:\t0\n"));
        assert_eq!(
            waited(),
            before_waited,
            "ptracer EXIT_TRACE must not credit child CPU"
        );
        assert!(pair.valid(Deadline::scan()).unwrap());
        assert_eq!(
            stat(&read_record(&pair.file, Deadline::scan()).unwrap())
                .unwrap()
                .state,
            'Z'
        );
        child.send(b'r');
        assert_eq!(child.line(), "reaped");
        assert!(!pair.valid(Deadline::scan()).unwrap());
        registry().lock().unwrap().snapshot = None;
        let after = reader.seconds().unwrap();
        assert!(after >= before);
        println!("native ptrace reparent pid={} tracee={tracee} zombie_ticks={} ptracer_waited={before_waited} before_cpu={before} after_cpu={after}", child.child.id(), pair.original.ticks());
        child.send(b'x');
        assert!(child.child.wait().unwrap().success());
    }

    #[test]
    fn positive_clock_rate_and_namespace_metadata_are_required() {
        assert_eq!(checked_clk_tck(100).unwrap(), 100);
        assert_eq!(checked_clk_tck(250).unwrap(), 250);
        for value in [0, -1] {
            assert!(checked_clk_tck(value)
                .unwrap_err()
                .to_string()
                .contains("SC_CLK_TCK unavailable"));
        }
        assert!(verify_namespace_status(b"NSpid:\t100\n", 100).is_ok());
        assert!(verify_namespace_status(b"Name:\ttest\n", 100)
            .unwrap_err()
            .to_string()
            .contains("NSpid missing"));
        for text in [
            b"NSpid: 100 1\n".as_slice(),
            b"NSpid: 101\n".as_slice(),
            b"NSpid: 100\nNSpid: 100\n".as_slice(),
            b"Name:\tx\nNSpid:\t100\nState:\tS\nNSpid:\t100\n".as_slice(),
        ] {
            assert!(verify_namespace_status(text, 100).is_err());
        }
    }

    fn run_isolated_native_case(name: &str) -> bool {
        use std::io::Write;

        const CASE: &str = "AU_PROCCPU_ISOLATED_CASE";
        match std::env::var(CASE) {
            Ok(case) => {
                assert_eq!(case, name, "unexpected isolated test recursion marker");
                return false;
            }
            Err(std::env::VarError::NotPresent) => {}
            Err(error) => panic!("invalid isolated test recursion marker: {error}"),
        }
        eprintln!(
            "native isolated case start: {name} parent={} thread={:?}",
            std::process::id(),
            std::thread::current().id()
        );
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", name, "--nocapture"])
            .env(CASE, name)
            .output()
            .unwrap();
        std::io::stdout().lock().write_all(&output.stdout).unwrap();
        std::io::stderr().lock().write_all(&output.stderr).unwrap();
        eprintln!(
            "native isolated case finish: {name} status={}",
            output.status
        );
        assert!(output.status.success(), "isolated case failed: {name}");
        true
    }

    // Crate-level part of the scheduler's procfs fallback test:
    // construction and sampling failures keep their reason as a typed
    // error here, so the native scheduler can name it instead of
    // reporting a bare absence.
    #[test]
    fn native_constructor_and_sampling_retain_failure_reasons() {
        if run_isolated_native_case(
            "proccpu::tests::native_constructor_and_sampling_retain_failure_reasons",
        ) {
            return;
        }
        use std::os::unix::process::CommandExt;
        // A group leader the reader can register: a child in its own session.
        let mut command = std::process::Command::new("sleep");
        command.arg("5");
        // SAFETY: the closure runs in the child after fork and only calls
        // setsid before exec.
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let mut child = command.spawn().unwrap();
        let reader = ProcessGroupCpu::new(child.id()).unwrap();

        // Starve descriptors only in this isolated test process, after a
        // reader exists: both a fresh construction and a sample of the
        // existing reader must now refuse with the reason retained.
        let mut limit = std::mem::MaybeUninit::<libc::rlimit>::uninit();
        // SAFETY: limit is writable storage of the type getrlimit requires.
        assert_eq!(
            unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, limit.as_mut_ptr()) },
            0
        );
        // SAFETY: a successful getrlimit initialized the structure.
        let mut limit = unsafe { limit.assume_init() };
        limit.rlim_cur = 64;
        // SAFETY: only this isolated test process lowers its own soft limit.
        assert_eq!(unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &limit) }, 0);

        let construction = ProcessGroupCpu::new(child.id())
            .err()
            .expect("construction must refuse under descriptor starvation");
        assert!(
            construction.to_string().contains("descriptor reserve"),
            "{construction}"
        );
        let sampling = reader
            .seconds()
            .expect_err("sampling must refuse under descriptor starvation");
        assert!(
            sampling.to_string().contains("descriptor reserve"),
            "{sampling}"
        );
        let _ = child.kill();
        let _ = child.wait();
    }

    #[test]
    fn native_public_compatibility_and_unusual_comm() {
        if run_isolated_native_case("proccpu::tests::native_public_compatibility_and_unusual_comm")
        {
            return;
        }
        let mut child = Native::start("comm");
        let zombie = child.line().parse::<u32>().unwrap();
        let raw = fs::read(format!("/proc/{zombie}/stat")).unwrap();
        assert!(raw.windows(6).any(|bytes| bytes == b"p\xff)\n(\x80"));
        let pid = child.child.id();
        let first = subtree_cpu_seconds(pid).unwrap();
        assert!(first > 0.0);
        let key = registry().lock().unwrap().compatibility[&pid].0.key;
        assert_eq!(subtree_cpu_seconds(pid), Some(first));
        assert_eq!(registry().lock().unwrap().compatibility[&pid].0.key, key);
        assert!(subtree_cpu_seconds_in(pid, Path::new("/proc")).unwrap() >= first);
        // Past the TTL on the cache's clock, not by sleeping (#2773).
        let past_ttl = SNAPSHOT_TTL + Duration::from_millis(50);
        CLOCK_OFFSET.with(|offset| offset.set(offset.get() + past_ttl));
        assert!(subtree_cpu_seconds(pid).unwrap() >= first);
        assert_ne!(registry().lock().unwrap().compatibility[&pid].0.key, key);
        child.send(b'r');
        assert_eq!(child.line(), "reaped");
        child.send(b'x');
        assert!(child.child.wait().unwrap().success());
        assert_eq!(subtree_cpu_seconds(pid), None);
        assert!(!registry().lock().unwrap().compatibility.contains_key(&pid));
    }

    #[test]
    fn native_shared_sampling_cost_and_availability() {
        if run_isolated_native_case("proccpu::tests::native_shared_sampling_cost_and_availability")
        {
            return;
        }
        fn self_cpu() -> f64 {
            let mut usage = std::mem::MaybeUninit::<libc::rusage>::uninit();
            // SAFETY: usage is writable storage; this only observes the test process.
            assert_eq!(
                unsafe { libc::getrusage(libc::RUSAGE_SELF, usage.as_mut_ptr()) },
                0
            );
            let usage = unsafe { usage.assume_init() };
            usage.ru_utime.tv_sec as f64
                + usage.ru_utime.tv_usec as f64 / 1e6
                + usage.ru_stime.tv_sec as f64
                + usage.ru_stime.tv_usec as f64 / 1e6
        }
        for groups in [1, 4, 16] {
            let before = fs::read_dir("/proc/self/fd").unwrap().count();
            let mut children = Vec::new();
            let mut readers = Vec::new();
            for _ in 0..groups {
                let mut child = Native::start("zombie");
                child.line();
                readers.push(ProcessGroupCpu::new(child.child.id()).unwrap());
                children.push(child);
            }
            registry().lock().unwrap().snapshot = None;
            let first_start = Instant::now();
            let first_cpu = self_cpu();
            for reader in &readers {
                assert!(reader.seconds().unwrap() > 0.0);
            }
            let first_cpu = self_cpu() - first_cpu;
            let first_seconds = first_start.elapsed().as_secs_f64();
            let captured = registry()
                .lock()
                .unwrap()
                .snapshot
                .as_ref()
                .unwrap()
                .captured;
            let cached_start = Instant::now();
            let cached_cpu = self_cpu();
            for _ in 0..10 {
                for reader in &readers {
                    assert!(reader.seconds().unwrap() > 0.0);
                }
            }
            let cached_cpu = self_cpu() - cached_cpu;
            let cached_seconds = cached_start.elapsed().as_secs_f64();
            let one_snapshot = registry()
                .lock()
                .unwrap()
                .snapshot
                .as_ref()
                .unwrap()
                .captured
                == captured;
            let held = fs::read_dir("/proc/self/fd").unwrap().count();
            let mut limit = std::mem::MaybeUninit::<libc::rlimit>::uninit();
            // SAFETY: writable rlimit storage for an observation only; no limits change.
            assert_eq!(
                unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, limit.as_mut_ptr()) },
                0
            );
            let limit = unsafe { limit.assume_init() };
            println!(
                "PROCCPU_COST {}",
                serde_json::json!({"edition":"rust","groups":groups,"matching_processes":groups*2,"first_wall_s":first_seconds,"first_self_cpu_s":first_cpu,"cached_wall_s":cached_seconds,"cached_self_cpu_s":cached_cpu,"cached_calls":groups*10,"one_cached_snapshot":one_snapshot,"fd_before":before,"fd_held":held,"rlimit_nofile":[limit.rlim_cur,limit.rlim_max]})
            );
            drop(readers);
            for child in &mut children {
                child.send(b'r');
                assert_eq!(child.line(), "reaped");
                child.send(b'x');
                assert!(child.child.wait().unwrap().success());
            }
            drop(children);
            assert_eq!(fs::read_dir("/proc/self/fd").unwrap().count(), before);
        }
    }

    /// The shared session-cache corpus, also run by the other-language edition, so both make the
    /// same read decisions on the same snapshots.
    #[test]
    fn shared_session_cache_corpus() {
        fn allocator(raw: &serde_json::Value) -> Option<Allocator> {
            raw.as_object().map(|raw| Allocator {
                last_pid: raw["last_pid"].as_u64().unwrap() as u32,
                tasks: raw["tasks"].as_u64().unwrap(),
                forks: raw["forks"].as_u64().unwrap(),
            })
        }
        let cases: serde_json::Value =
            serde_json::from_str(include_str!("../tests/fixtures/proccpu-session-cache.json"))
                .unwrap();
        for case in cases.as_array().unwrap() {
            let pid_max = case["pid_max"].as_u64().map(|value| value as u32);
            let mut cache = SessionCache::default();
            for (index, step) in case["steps"].as_array().unwrap().iter().enumerate() {
                let start = allocator(&step["allocator"]);
                let end = step.get("end").map_or(start, allocator);
                let sessions: HashSet<u32> = step["group_sessions"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|value| value.as_u64().unwrap() as u32)
                    .collect();
                cache.begin(start, pid_max);
                let mut read = Vec::new();
                let mut skipped = Vec::new();
                let mut seen = HashSet::new();
                let processes: Vec<(u32, u32)> = step["processes"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|raw| {
                        (
                            raw["pid"].as_u64().unwrap() as u32,
                            raw["session"].as_u64().unwrap() as u32,
                        )
                    })
                    .collect();
                for &(pid, session) in &processes {
                    seen.insert(pid);
                    if cache.skip(pid, &sessions) {
                        skipped.push((pid, session));
                    } else {
                        cache.record(pid, session);
                        read.push(pid);
                    }
                }
                for (pid, session) in skipped {
                    let fresh = match (start, end, pid_max) {
                        (Some(start), Some(end), Some(pid_max)) => {
                            reallocated(start, end, pid_max, pid)
                        }
                        _ => true,
                    };
                    if fresh {
                        cache.record(pid, session);
                        read.push(pid);
                    }
                }
                cache.retain(&seen);
                read.sort_unstable();
                let mut expected: Vec<u32> = step["read"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|value| value.as_u64().unwrap() as u32)
                    .collect();
                expected.sort_unstable();
                assert_eq!(read, expected, "{} step {index}", case["name"]);
            }
            println!("session cache case: {}", case["name"]);
        }
    }

    #[test]
    fn allocator_records_parse_and_refuse_ambiguity() {
        assert_eq!(
            parse_loadavg("170.04 167.90 165.36 49/63307 3954637\n"),
            Some((3954637, 63307))
        );
        assert_eq!(parse_loadavg("1.0 1.0 1.0 1/2"), None);
        assert_eq!(
            parse_forks("cpu  1 2 3\nprocesses 1547387564\nprocs_running 4\n"),
            Some(1547387564)
        );
        assert_eq!(parse_forks("cpu 1\n"), None);
        assert_eq!(parse_forks("processes 1\nprocesses 2\n"), None);
    }

    #[test]
    fn reallocated_with_unchanged_last_pid_and_host_forks_is_not_reallocated() {
        // Inside a PID namespace the host-wide fork counter advances while
        // this namespace allocates nothing: start == end with created > 0,
        // below any full lap, so no PID counts as reallocated.
        let from = Allocator {
            last_pid: 5000,
            tasks: 400,
            forks: 90000,
        };
        let to = Allocator {
            last_pid: 5000,
            tasks: 402,
            forks: 90050,
        };
        for pid in [1, 4999, 5000, 5001, 4_194_303] {
            assert!(!reallocated(from, to, 4_194_304, pid), "pid {pid}");
        }
    }

    /// Helpers in their own sessions, killed and reaped on drop however the test ends.
    struct ForeignSessions(Vec<std::process::Child>);
    impl ForeignSessions {
        fn spawn(count: usize) -> Self {
            use std::os::unix::process::CommandExt;
            use std::process::{Command, Stdio};
            let mut children = Vec::new();
            for _ in 0..count {
                let mut command = Command::new("/bin/sleep");
                command
                    .arg("30")
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null());
                // SAFETY: the closure runs in the child after fork and only
                // calls setsid before exec.
                unsafe {
                    command.pre_exec(|| {
                        if libc::setsid() == -1 {
                            return Err(std::io::Error::last_os_error());
                        }
                        Ok(())
                    });
                }
                children.push(command.spawn().unwrap());
            }
            Self(children)
        }
        fn pids(&self) -> Vec<u32> {
            self.0.iter().map(|child| child.id()).collect()
        }
    }
    impl Drop for ForeignSessions {
        fn drop(&mut self) {
            for child in &mut self.0 {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }

    /// On the live host a second snapshot reads none of the PIDs in foreign
    /// sessions, and measures the same members. The foreign sessions are
    /// spawned here, so the result does not depend on how the host groups
    /// its own processes.
    #[test]
    fn native_second_snapshot_skips_other_sessions() {
        let mut child = Native::start("zombie");
        let _ = child.line();
        let helpers = ForeignSessions::spawn(32);
        let helper_pids = helpers.pids();
        let mut registry = Registry::default();
        let owner = registry
            .create(child.child.id(), Path::new("/proc"))
            .unwrap();
        // A helper counts as foreign only in a session of its own, distinct
        // from the registered group's session.
        let foreign: Vec<u32> = helper_pids
            .iter()
            .copied()
            .filter(|pid| {
                fs::read_to_string(format!("/proc/{pid}/stat"))
                    .ok()
                    .and_then(|text| stat(&text).ok())
                    .is_some_and(|row| row.session == *pid && row.session != owner.session)
            })
            .collect();
        let first = registry.seconds(&owner).unwrap();
        let cold = registry.snapshot.as_ref().unwrap().reads;
        registry.snapshot = None;
        let second = registry.seconds(&owner).unwrap();
        let snapshot = registry.snapshot.as_ref().unwrap();
        let warm = snapshot.reads;
        let warm_read_pids: HashSet<u32> = snapshot.read_pids.iter().copied().collect();
        let warm_foreign: Vec<u32> = foreign
            .iter()
            .copied()
            .filter(|pid| warm_read_pids.contains(pid))
            .collect();
        let cause = if foreign.len() != helper_pids.len() {
            "H2-helpers-not-in-foreign-sessions"
        } else if !warm_foreign.is_empty() {
            "H1-cache-dropped-or-pid-reallocated"
        } else {
            "none"
        };
        println!(
            "PROCCPU_SESSION_CACHE {}",
            serde_json::json!({"edition": "rust", "cold_reads": cold, "warm_reads": warm, "cached_sessions": registry.census.sessions.len(), "registered_session": owner.session, "helpers": helper_pids.len(), "foreign_helpers": foreign.len(), "warm_foreign_reads": warm_foreign.len(), "cause": cause})
        );
        assert!(first > 0.0 && second >= first);
        assert_eq!(
            foreign.len(),
            helper_pids.len(),
            "H2: {} of {} setsid helpers were not in a foreign session; \
             the environment did not isolate them, so nothing was skippable",
            helper_pids.len() - foreign.len(),
            helper_pids.len()
        );
        assert!(
            warm_foreign.is_empty(),
            "H1: the second snapshot re-read {} foreign-session helpers {warm_foreign:?} \
             of {cold} cold reads; the session cache was dropped or a PID was \
             judged reallocated",
            warm_foreign.len()
        );
        child.send(b'r');
        assert_eq!(child.line(), "reaped");
        child.send(b'x');
        assert!(child.child.wait().unwrap().success());
    }
}
