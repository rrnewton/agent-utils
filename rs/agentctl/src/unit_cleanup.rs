//! Ending what a stopping service leaves in its systemd unit (#870 agentctl-service-slow-stop,
//! #3035 unit-cleanup-survivors).
//!
//! systemd counts a service as stopped only once every process in its cgroup has exited
//! (`KillMode=control-group`, the default), and sends SIGKILL to whatever is left only after its
//! stop timeout, 90 s by default. A process the service started can outlive it: a provider's
//! helper reparented away from the service, or the FUSE daemon that serves a packaged helper's
//! mount, which runs in its own session and can sleep through SIGTERM once its clients are gone.
//! One such process held every stop of a long-running chat bridge for the whole 90 s.
//!
//! So a service, as it exits, ends the rest of its unit itself, FUSE daemons last and cleanly.
//! Every phase rescans the unit cgroup and its subcgroups, so a helper in a delegated cgroup
//! and a process forked while a grace was running are ended too, and every step is bounded:
//!
//! 1. Every other process except the FUSE daemons gets SIGTERM, and up to the grace to exit.
//!    A daemon is a member that names a FUSE mount on its command line and holds the FUSE
//!    device (or whose descriptors cannot be read); merely naming a mount makes a client.
//! 2. Each attributed mount still in the mount table is unmounted (`fusermount -u`), which
//!    ends a daemon that SIGTERM does not, under one grace shared by every mount.
//! 3. When the next scan holds a live process still owed a SIGTERM, every such process gets
//!    it, as it appears, for up to the grace. A stubborn client alone never waits this out.
//! 4. Whatever is left gets SIGKILL, verified by rescanning for half the grace, and every
//!    attributed mount still listed is given a lazy detach (`fusermount -uz`) under one
//!    shared grace, whoever died how; a mount that budget never reaches, or the tool cannot
//!    take, is named rather than left as a silent dead mount ("Transport endpoint is not
//!    connected"). A final scan names whatever is still present.
//!
//! The phase budgets total four and a half graces at worst, plus the scans and a short fixed
//! drain of a failed tool's error text, and only when everything is stubborn and both unmount
//! phases spend their whole budget. Cleanups are serialised process-wide, because the
//! termination guard and a clean stop that returns while the guard is cleaning up can both
//! arrive here: the second waits for the first, so neither rescan can signal the other's
//! unmount tool, itself a unit member, and the guard never ends the process mid-cleanup.
//! Signals go through a pidfd whose known start time is re-checked, and an unreadable cgroup,
//! process or mount table is a named problem, never an empty unit. Only a process that
//! systemd started itself as a service's main process does this; one that merely inherited
//! systemd's environment never treats its cgroup as its own.

use std::collections::{BTreeSet, HashSet};
use std::io::Read;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

/// How long processes left in a stopping service's unit get at each step before the next.
pub const SURVIVOR_GRACE: Duration = Duration::from_secs(2);

/// How often a phase rescans the cgroup.
const POLL: Duration = Duration::from_millis(50);
/// How often the unmount tool is asked whether it has exited.
const TOOL_POLL: Duration = Duration::from_millis(10);
/// How much of the unmount tool's standard error is kept for the log.
const STDERR_LIMIT: usize = 4096;
/// The least time a failed tool's standard error is given to arrive after its group is killed,
/// so a tool that exited at the budget's edge still keeps its own error text.
const STDERR_DRAIN: Duration = Duration::from_millis(100);
/// How much of a process name reaches the log.
const COMM_LIMIT: usize = 64;

/// The cgroup of the systemd service this process runs as, or `None` outside one: only a
/// process that systemd started itself as a service's main process (systemd sets
/// `INVOCATION_ID`, and is its parent), in a cgroup that is its own `.service` unit. A process
/// started from a shell that merely inherited `INVOCATION_ID`, such as one in a terminal whose
/// server runs as a service, is never treated as one: its cgroup holds other people's processes.
fn service_cgroup() -> Option<PathBuf> {
    std::env::var_os("INVOCATION_ID").filter(|value| !value.is_empty())?;
    // SAFETY: getppid takes no arguments and cannot fail.
    let parent = unsafe { libc::getppid() };
    let parent_comm = std::fs::read_to_string(format!("/proc/{parent}/comm")).ok()?;
    if parent_comm.trim() != "systemd" {
        return None;
    }
    let text = std::fs::read_to_string("/proc/self/cgroup").ok()?;
    let path = text
        .lines()
        .find_map(|line| line.strip_prefix("0::"))?
        .trim();
    path.ends_with(".service")
        .then(|| Path::new("/sys/fs/cgroup").join(path.trim_start_matches('/')))
}

/// `text` with control characters replaced and at most `limit` characters kept, so a process
/// name or a tool's error can neither escape into nor flood the service log.
fn clean(text: &str, limit: usize) -> String {
    text.chars()
        .map(|character| {
            if character.is_control() {
                '?'
            } else {
                character
            }
        })
        .take(limit)
        .collect()
}

/// One process generation: a pid and, when its `stat` could be read, its start time.
type Identity = (libc::pid_t, Option<u64>);

/// One other process in a service's cgroup.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Member {
    pid: libc::pid_t,
    comm: String,
    state: char,
    /// The `stat` start time (field 22), when it could be read.
    start_time: Option<u64>,
    /// The FUSE mounts it serves, when it serves any.
    mounts: Vec<PathBuf>,
}

impl Member {
    fn identity(&self) -> Identity {
        (self.pid, self.start_time)
    }

    /// Still running: a zombie has exited, and a member whose `stat` could not be read is
    /// treated as running until a later scan drops it.
    fn alive(&self) -> bool {
        self.state != 'Z'
    }
}

impl std::fmt::Display for Member {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{} {} {}", self.pid, self.comm, self.state)
    }
}

/// One scan of a unit: its members, and what could not be read, by name.
#[derive(Default)]
struct Snapshot {
    members: Vec<Member>,
    problems: Vec<String>,
}

/// What a cleanup did and could not do. Production logs each part as it happens and drops
/// this; the tests read it back.
#[derive(Debug, Default)]
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "only the tests read the fields")
)]
struct Outcome {
    /// The processes actually sent SIGKILL.
    killed: Vec<Member>,
    /// The live processes the final scan still found.
    still_present: Vec<Member>,
    /// Every problem named along the way, each once.
    problems: Vec<String>,
}

/// The name, state and start time in one `stat` line, or `None` when it does not parse whole.
fn parse_stat(text: &str) -> Option<(String, char, u64)> {
    let open = text.find('(')?;
    let close = text.rfind(')')?;
    if close < open {
        return None;
    }
    // After the name: field 3 is the state, so field 22, the start time, is the twentieth.
    let fields: Vec<&str> = text[close + 1..].split_whitespace().collect();
    let state = fields.first()?;
    let mut characters = state.chars();
    let state = characters.next()?;
    if characters.next().is_some() || !state.is_ascii_alphabetic() {
        return None;
    }
    let start_time = fields.get(19)?.parse().ok()?;
    let comm = clean(&text[open + 1..close], COMM_LIMIT);
    Some((
        if comm.is_empty() {
            "?".to_owned()
        } else {
            comm
        },
        state,
        start_time,
    ))
}

/// Where a cleanup reads processes and mounts, and how it unmounts: the live system, or a test's
/// stand-ins. The unmount is given only the budget its phase has left.
struct System<'a> {
    cgroup: &'a Path,
    proc: &'a Path,
    mountinfo: &'a Path,
    fuse_device: &'a Path,
    unmount: &'a dyn Fn(&Path, bool, Duration) -> Result<(), String>,
}

impl System<'_> {
    fn stat(&self, pid: libc::pid_t) -> Option<(String, char, u64)> {
        let bytes = std::fs::read(self.proc.join(pid.to_string()).join("stat")).ok()?;
        parse_stat(&String::from_utf8_lossy(&bytes))
    }

    /// One scan: the unit cgroup and its subdirectories, sorted and never following a link.
    /// A missing root is an empty unit and a subdirectory without `cgroup.procs` has vanished
    /// or was never a cgroup; any other read error is a named problem.
    fn snapshot(&self) -> Snapshot {
        let mut problems = Vec::new();
        if let Err(error) = std::fs::symlink_metadata(self.cgroup) {
            if error.kind() != std::io::ErrorKind::NotFound {
                problems.push(format!("cannot read {}: {error}", self.cgroup.display()));
            }
            return Snapshot {
                members: Vec::new(),
                problems,
            };
        }
        let mut pids = BTreeSet::new();
        let mut directories = vec![self.cgroup.to_owned()];
        let mut index = 0;
        while index < directories.len() {
            let directory = directories[index].clone();
            index += 1;
            let root = directory.as_path() == self.cgroup;
            let procs = directory.join("cgroup.procs");
            match std::fs::read_to_string(&procs) {
                Ok(text) => {
                    for token in text.split_whitespace() {
                        match token.parse::<libc::pid_t>() {
                            Ok(pid) if pid > 0 => {
                                pids.insert(pid);
                            }
                            _ => problems.push(format!(
                                "malformed pid {:?} in {}",
                                clean(token, 32),
                                procs.display()
                            )),
                        }
                    }
                }
                Err(error) if !root && error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => {
                    problems.push(format!("cannot read {}: {error}", procs.display()));
                }
            }
            match std::fs::read_dir(&directory) {
                Ok(entries) => {
                    let mut subdirectories = Vec::new();
                    for entry in entries {
                        match entry {
                            Ok(entry) => match entry.file_type() {
                                Ok(kind) if kind.is_dir() => subdirectories.push(entry.path()),
                                Ok(_) => {}
                                Err(error) => problems.push(format!(
                                    "cannot read {}: {error}",
                                    entry.path().display()
                                )),
                            },
                            Err(error) => problems
                                .push(format!("cannot list {}: {error}", directory.display())),
                        }
                    }
                    subdirectories.sort();
                    directories.extend(subdirectories);
                }
                Err(error) if !root && error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    problems.push(format!("cannot list {}: {error}", directory.display()));
                }
            }
        }
        pids.remove(&libc::pid_t::try_from(std::process::id()).unwrap_or(0));
        let fuse = self.fuse_mounts(&mut problems);
        let members = pids
            .into_iter()
            .map(|pid| self.member(pid, &fuse))
            .collect();
        let mut seen = HashSet::new();
        problems.retain(|problem| seen.insert(problem.clone()));
        Snapshot { members, problems }
    }

    /// One listed process. A `stat` that cannot be read or parsed leaves it a member, name and
    /// state `?` and no start time, so `hidepid` or another uid never reads as nobody; a later
    /// scan drops it if it had in fact exited.
    fn member(&self, pid: libc::pid_t, fuse: &[PathBuf]) -> Member {
        let (comm, state, start_time) = self
            .stat(pid)
            .map_or(("?".to_owned(), '?', None), |(comm, state, start)| {
                (comm, state, Some(start))
            });
        let arguments =
            std::fs::read(self.proc.join(pid.to_string()).join("cmdline")).unwrap_or_default();
        let mut mounts: BTreeSet<PathBuf> = arguments
            .split(|byte| *byte == 0)
            .filter(|argument| !argument.is_empty())
            .map(|argument| PathBuf::from(std::ffi::OsStr::from_bytes(argument)))
            .filter(|argument| fuse.contains(argument))
            .collect();
        // Naming a mount is what a client does too; its daemon holds the FUSE device. Only a
        // member with an attributed mount has its descriptors scanned.
        if !mounts.is_empty() && !self.holds_fuse(pid) {
            mounts.clear();
        }
        Member {
            pid,
            comm,
            state,
            start_time,
            mounts: mounts.into_iter().collect(),
        }
    }

    /// Whether `pid` holds a descriptor to the FUSE device. A descriptor directory that cannot
    /// be read keeps the attribution, because another uid's daemon is still a daemon; a
    /// readable one with no such descriptor is a client, whatever its arguments name.
    fn holds_fuse(&self, pid: libc::pid_t) -> bool {
        let Ok(entries) = std::fs::read_dir(self.proc.join(pid.to_string()).join("fd")) else {
            return true;
        };
        entries.filter_map(Result::ok).any(|entry| {
            std::fs::read_link(entry.path())
                .is_ok_and(|target| target.as_path() == self.fuse_device)
        })
    }

    /// The distinct mount points of every FUSE file system in the mount table. A table that
    /// cannot be read is a problem, not no mounts.
    fn fuse_mounts(&self, problems: &mut Vec<String>) -> Vec<PathBuf> {
        let text = match std::fs::read_to_string(self.mountinfo) {
            Ok(text) => text,
            Err(error) => {
                problems.push(format!("cannot read {}: {error}", self.mountinfo.display()));
                return Vec::new();
            }
        };
        text.lines()
            .filter_map(|line| {
                let (before, after) = line.split_once(" - ")?;
                let fstype = after.split_whitespace().next()?;
                if fstype != "fuse" && !fstype.starts_with("fuse.") {
                    return None;
                }
                Some(PathBuf::from(unescape(before.split_whitespace().nth(4)?)))
            })
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    }
}

/// A mount point as `/proc/self/mountinfo` writes it, with `\040` and the like decoded.
fn unescape(field: &str) -> std::ffi::OsString {
    let bytes = field.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'\\' {
            if let Some(Ok(value)) = field
                .get(index + 1..index + 4)
                .map(|digits| u8::from_str_radix(digits, 8))
            {
                decoded.push(value);
                index += 4;
                continue;
            }
        }
        decoded.push(bytes[index]);
        index += 1;
    }
    std::ffi::OsString::from_vec(decoded)
}

fn describe(members: &[Member]) -> String {
    if members.is_empty() {
        return "none".to_owned();
    }
    members
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

fn signal_name(signal: libc::c_int) -> String {
    match signal {
        libc::SIGTERM => "SIGTERM".to_owned(),
        libc::SIGKILL => "SIGKILL".to_owned(),
        other => format!("signal {other}"),
    }
}

/// Whether the process now at `member`'s pid is still the generation that was scanned. A known
/// start time must be read back unchanged; an unknown one cannot be checked this way.
fn start_time_matches(system: &System<'_>, member: &Member) -> bool {
    member.start_time.is_none()
        || system.stat(member.pid).map(|(_, _, start)| start) == member.start_time
}

/// The bare-`kill` fallback for a kernel without pidfds: only a known start time that still
/// matches is signalled, and an unknown identity is left to systemd rather than guessed at.
fn bare_signal(system: &System<'_>, member: &Member, signal: libc::c_int) -> Result<bool, String> {
    if member.start_time.is_none() {
        return Err(format!(
            "cannot send {} to {member}: no pidfd and no known start time, so it is left to systemd",
            signal_name(signal)
        ));
    }
    if !start_time_matches(system, member) {
        return Err(format!(
            "cannot send {} to {member}: its start time has changed or cannot be read back",
            signal_name(signal)
        ));
    }
    // SAFETY: kill takes scalar arguments; the start time was just re-checked.
    if unsafe { libc::kill(member.pid, signal) } == 0 {
        return Ok(true);
    }
    let error = std::io::Error::last_os_error();
    if error.raw_os_error() == Some(libc::ESRCH) {
        Ok(false)
    } else {
        Err(format!(
            "cannot send {} to {member}: {error}",
            signal_name(signal)
        ))
    }
}

/// Send `signal` through a pidfd opened now, to exactly the generation that was scanned when
/// its start time is known and re-read unchanged after the open. A member whose `stat` could
/// not be read has no start time to check, so the pidfd alone bounds it and a pid reused
/// between the scan and the open is signalled unchecked. `Ok(true)` is a signal sent,
/// `Ok(false)` a process already gone, and every other error, `EPERM` included, names the
/// process.
fn signal_member(
    system: &System<'_>,
    member: &Member,
    signal: libc::c_int,
) -> Result<bool, String> {
    // SAFETY: pidfd_open takes scalar arguments and returns a fresh descriptor.
    let descriptor = unsafe { libc::syscall(libc::SYS_pidfd_open, member.pid, 0_u32) };
    if descriptor < 0 {
        let error = std::io::Error::last_os_error();
        return match error.raw_os_error() {
            Some(libc::ESRCH) => Ok(false),
            Some(libc::ENOSYS) => bare_signal(system, member, signal),
            _ => Err(format!(
                "cannot send {} to {member}: {error}",
                signal_name(signal)
            )),
        };
    }
    let descriptor = i32::try_from(descriptor).map_err(|_| {
        format!(
            "cannot send {} to {member}: pidfd_open returned an out-of-range descriptor",
            signal_name(signal)
        )
    })?;
    // SAFETY: the successful syscall returned a fresh descriptor owned here.
    let pidfd = unsafe { OwnedFd::from_raw_fd(descriptor) };
    // SAFETY: fcntl on the descriptor just opened; a thread spawning a tool must not inherit it.
    unsafe { libc::fcntl(pidfd.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) };
    if !start_time_matches(system, member) {
        return Err(format!(
            "cannot send {} to {member}: its start time has changed or cannot be read back",
            signal_name(signal)
        ));
    }
    // SAFETY: the pidfd addresses a stable process identity; a null siginfo is the documented
    // ordinary signal form.
    let sent = unsafe {
        libc::syscall(
            libc::SYS_pidfd_send_signal,
            pidfd.as_raw_fd(),
            signal,
            std::ptr::null::<libc::siginfo_t>(),
            0_u32,
        )
    };
    if sent == 0 {
        return Ok(true);
    }
    let error = std::io::Error::last_os_error();
    match error.raw_os_error() {
        Some(libc::ESRCH) => Ok(false),
        Some(libc::ENOSYS) => bare_signal(system, member, signal),
        _ => Err(format!(
            "cannot send {} to {member}: {error}",
            signal_name(signal)
        )),
    }
}

/// Why one unmount tool did not unmount: only a tool that is not there lets the next be tried.
enum ToolFailure {
    NotFound(String),
    Failed(String),
}

fn stop_group(group: i32) {
    if group > 0 {
        // SAFETY: kill has no memory-safety preconditions; the group is the one spawned here.
        unsafe { libc::kill(-group, libc::SIGKILL) };
    }
}

/// Run one unmount tool to `deadline`, in its own process group so a grandchild cannot hold
/// its standard error open past it. The group is killed past the deadline, standard error is
/// drained but only its first [`STDERR_LIMIT`] bytes are kept, stripped of controls, and the
/// exit status is named when it said nothing.
fn run_tool(tool: &Path, mount: &Path, lazy: bool, deadline: Instant) -> Result<(), ToolFailure> {
    let mut child = match Command::new(tool)
        .arg(if lazy { "-uz" } else { "-u" })
        .arg(mount)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn()
    {
        Ok(child) => child,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(ToolFailure::NotFound(format!(
                "{}: {error}",
                tool.display()
            )));
        }
        Err(error) => {
            return Err(ToolFailure::Failed(format!("{}: {error}", tool.display())));
        }
    };
    let group = i32::try_from(child.id()).unwrap_or(0);
    let mut stderr = child.stderr.take().expect("piped standard error");
    let (sender, receiver) = std::sync::mpsc::channel();
    thread::spawn(move || {
        let mut kept = Vec::new();
        let mut truncated = false;
        let mut buffer = [0_u8; 1024];
        loop {
            match stderr.read(&mut buffer) {
                Ok(0) | Err(_) => break,
                Ok(read) => {
                    let take = STDERR_LIMIT.saturating_sub(kept.len()).min(read);
                    kept.extend_from_slice(&buffer[..take]);
                    truncated |= take < read;
                }
            }
        }
        let _ = sender.send((kept, truncated));
    });
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => {
                thread::sleep(TOOL_POLL.min(deadline.saturating_duration_since(Instant::now())));
            }
            Ok(None) => {
                stop_group(group);
                let _ = child.wait();
                return Err(ToolFailure::Failed(format!(
                    "{} ran past its budget and was stopped",
                    tool.display()
                )));
            }
            Err(error) => {
                stop_group(group);
                return Err(ToolFailure::Failed(format!(
                    "cannot wait for {}: {error}",
                    tool.display()
                )));
            }
        }
    };
    // A grandchild the tool left behind is stopped with it, so it cannot hold the pipe.
    stop_group(group);
    if status.success() {
        return Ok(());
    }
    let (bytes, truncated) = receiver
        .recv_timeout(
            deadline
                .saturating_duration_since(Instant::now())
                .max(STDERR_DRAIN),
        )
        .unwrap_or_default();
    let text = clean(String::from_utf8_lossy(&bytes).trim(), STDERR_LIMIT);
    if text.is_empty() {
        Err(ToolFailure::Failed(format!(
            "{} failed ({status})",
            tool.display()
        )))
    } else {
        Err(ToolFailure::Failed(format!(
            "{}: {text}{}",
            tool.display(),
            if truncated { " (stderr truncated)" } else { "" }
        )))
    }
}

/// Unmount `mount` with the first of `tools` that is there, lazily (`-z`) when `lazy`, in at
/// most `budget` in all, plus [`STDERR_DRAIN`] for a failed tool's error text. A failure, a
/// timeout or any spawn error but not-found is the answer, so a real
/// `Device or resource busy` is never overwritten by a missing fallback.
fn fusermount_with(
    tools: &[&Path],
    mount: &Path,
    lazy: bool,
    budget: Duration,
) -> Result<(), String> {
    let deadline = Instant::now() + budget;
    let mut missing = Vec::new();
    for tool in tools {
        match run_tool(tool, mount, lazy, deadline) {
            Ok(()) => return Ok(()),
            Err(ToolFailure::NotFound(error)) => missing.push(error),
            Err(ToolFailure::Failed(error)) => return Err(error),
        }
    }
    Err(if missing.is_empty() {
        "no unmount tool".to_owned()
    } else {
        missing.join("; ")
    })
}

/// Unmount `mount` with `fusermount3`, else `fusermount`; lazily (`-z`) when `lazy`.
fn fusermount(mount: &Path, lazy: bool, budget: Duration) -> Result<(), String> {
    fusermount_with(
        &[Path::new("fusermount3"), Path::new("fusermount")],
        mount,
        lazy,
        budget,
    )
}

/// What one cleanup carries across its phases: the identities already sent each signal, every
/// mount ever attributed, and the problems seen, each logged once and never once per poll.
#[derive(Default)]
struct Progress {
    termed: HashSet<Identity>,
    kill_attempted: HashSet<Identity>,
    killed: Vec<Member>,
    mounts: BTreeSet<PathBuf>,
    problems: Vec<String>,
}

impl Progress {
    fn note(&mut self, service: &str, problem: String) {
        if !self.problems.contains(&problem) {
            eprintln!("agentctl: {service}: {problem}");
            self.problems.push(problem);
        }
    }

    fn snapshot(&mut self, service: &str, system: &System<'_>) -> Snapshot {
        let snapshot = system.snapshot();
        for member in &snapshot.members {
            self.mounts.extend(member.mounts.iter().cloned());
        }
        for problem in &snapshot.problems {
            self.note(service, problem.clone());
        }
        snapshot
    }

    /// Send one signal, naming a failure once; whether it was sent.
    fn signal(
        &mut self,
        service: &str,
        system: &System<'_>,
        member: &Member,
        signal: libc::c_int,
    ) -> bool {
        match signal_member(system, member, signal) {
            Ok(sent) => sent,
            Err(problem) => {
                self.note(service, problem);
                false
            }
        }
    }
}

/// Rescan for up to `grace`, acting on each scan through `step`, which answers whether the
/// phase is done. The scan at the deadline is acted on too, so a process that arrived just
/// before it is still signalled in this phase.
fn poll_phase(
    service: &str,
    system: &System<'_>,
    progress: &mut Progress,
    grace: Duration,
    first: Option<Snapshot>,
    mut step: impl FnMut(&mut Progress, &Snapshot) -> bool,
) {
    let deadline = Instant::now() + grace;
    let mut snapshot = first.unwrap_or_else(|| progress.snapshot(service, system));
    loop {
        if step(progress, &snapshot) || Instant::now() >= deadline {
            break;
        }
        thread::sleep(POLL.min(deadline.saturating_duration_since(Instant::now())));
        snapshot = progress.snapshot(service, system);
    }
}

/// One unmount phase under one `budget` in all, not per mount: the distinct attributed mounts
/// still in the mount table, sorted, each given only what is left, and a mount the budget
/// never reaches named as not attempted.
fn unmount_mounts(
    service: &str,
    system: &System<'_>,
    progress: &mut Progress,
    lazy: bool,
    budget: Duration,
) {
    if progress.mounts.is_empty() {
        return;
    }
    let mut problems = Vec::new();
    let mounted = system.fuse_mounts(&mut problems);
    for problem in problems {
        progress.note(service, problem);
    }
    let targets: Vec<PathBuf> = progress
        .mounts
        .iter()
        .filter(|mount| mounted.contains(mount))
        .cloned()
        .collect();
    let deadline = Instant::now() + budget;
    for mount in targets {
        let verb = if lazy { "detach" } else { "unmount" };
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            progress.note(
                service,
                format!(
                    "{verb} of {} not attempted: the unmount budget was spent",
                    mount.display()
                ),
            );
            continue;
        }
        if let Err(error) = (system.unmount)(&mount, lazy, remaining) {
            progress.note(
                service,
                format!("could not {verb} {}: {error}", mount.display()),
            );
        }
    }
}

/// Log the other processes in this service's unit at `moment`: a stop that systemd ends with
/// SIGKILL waited for one of them, and this names it. What could not be read is logged too, so
/// unreadable never reads as `none`. Outside a systemd service, logs nothing.
pub fn log_unit_processes(service: &str, moment: &str) {
    if let Some(cgroup) = service_cgroup() {
        let snapshot = live(&cgroup).snapshot();
        eprintln!(
            "agentctl: {service}: {moment}; other processes in the unit (pid comm state): {}",
            describe(&snapshot.members)
        );
        for problem in &snapshot.problems {
            eprintln!("agentctl: {service}: {problem}");
        }
    }
}

fn live(cgroup: &Path) -> System<'_> {
    System {
        cgroup,
        proc: Path::new("/proc"),
        mountinfo: Path::new("/proc/self/mountinfo"),
        fuse_device: Path::new("/dev/fuse"),
        unmount: &fusermount,
    }
}

/// The one cleanup this process may run at a time.
static CLEANUP_LOCK: Mutex<()> = Mutex::new(());

/// End every other process still in this service's unit, as the module documentation describes,
/// giving each step `grace`. Outside a systemd service, does nothing.
pub fn end_unit_survivors(service: &str, grace: Duration) {
    if let Some(cgroup) = service_cgroup() {
        end_survivors_serialised(&CLEANUP_LOCK, service, &live(&cgroup), grace);
    }
}

/// [`end_survivors`] holding `lock` for the whole cleanup. The termination guard and the clean
/// stop can both arrive here, the main thread returning while the guard is already cleaning
/// up or reaching its own cleanup just before the guard, and each rescan would otherwise
/// find the other's unmount tool, a unit member naming the mount but holding no FUSE
/// descriptor, and signal it. So the second call waits, never skips: a guard that skipped
/// would end the process in the middle of the clean cleanup, while a guard that waits then
/// rescans what the first call left, and a main thread that waits on the guard is ended with
/// the process when the guard finishes. A poisoned lock is taken anyway, because a cleanup
/// that panicked leaves the unit still to end.
fn end_survivors_serialised(
    lock: &Mutex<()>,
    service: &str,
    system: &System<'_>,
    grace: Duration,
) -> Outcome {
    let _held = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    end_survivors(service, system, grace)
}

/// One cleanup on `system`. Production reaches it only through
/// [`end_survivors_serialised`]; a single-call test may run it directly.
fn end_survivors(service: &str, system: &System<'_>, grace: Duration) -> Outcome {
    let mut progress = Progress::default();
    let initial = progress.snapshot(service, system);
    if initial.members.is_empty() {
        return Outcome {
            problems: progress.problems,
            ..Outcome::default()
        };
    }
    eprintln!(
        "agentctl: {service}: ending the processes left in the unit: {}",
        describe(&initial.members)
    );
    // Clients first, rescanning, so one forked during the grace is ended in this phase too.
    poll_phase(
        service,
        system,
        &mut progress,
        grace,
        Some(initial),
        |progress, snapshot| {
            for member in snapshot
                .members
                .iter()
                .filter(|member| member.alive() && member.mounts.is_empty())
            {
                if progress.termed.insert(member.identity()) {
                    progress.signal(service, system, member, libc::SIGTERM);
                }
            }
            !snapshot
                .members
                .iter()
                .any(|member| member.alive() && member.mounts.is_empty())
        },
    );
    // The clients are gone or their grace expired; either way the clean unmount is bounded,
    // and a mount it cannot take is detached at the end, whoever then dies how.
    unmount_mounts(service, system, &mut progress, false, grace);
    // A second grace only when somebody is still owed a SIGTERM: a daemon, or a process the
    // unmount itself left behind. A stubborn client alone goes straight to SIGKILL.
    let first = progress.snapshot(service, system);
    if first
        .members
        .iter()
        .any(|member| member.alive() && !progress.termed.contains(&member.identity()))
    {
        poll_phase(
            service,
            system,
            &mut progress,
            grace,
            Some(first),
            |progress, snapshot| {
                for member in snapshot.members.iter().filter(|member| member.alive()) {
                    if progress.termed.insert(member.identity()) {
                        progress.signal(service, system, member, libc::SIGTERM);
                    }
                }
                !snapshot.members.iter().any(Member::alive)
            },
        );
    }
    poll_phase(
        service,
        system,
        &mut progress,
        grace / 2,
        None,
        |progress, snapshot| {
            let batch: Vec<Member> = snapshot
                .members
                .iter()
                .filter(|member| {
                    member.alive() && !progress.kill_attempted.contains(&member.identity())
                })
                .cloned()
                .collect();
            if !batch.is_empty() {
                eprintln!("agentctl: {service}: killing: {}", describe(&batch));
                for member in &batch {
                    progress.kill_attempted.insert(member.identity());
                    if progress.signal(service, system, member, libc::SIGKILL) {
                        progress.killed.push(member.clone());
                    }
                }
            }
            !snapshot.members.iter().any(Member::alive)
        },
    );
    // Every attributed mount still listed, not only a killed daemon's: a busy clean unmount
    // whose daemon then died on SIGTERM leaves exactly the dead mount this exists to prevent.
    unmount_mounts(service, system, &mut progress, true, grace);
    let last = progress.snapshot(service, system);
    let still_present: Vec<Member> = last
        .members
        .iter()
        .filter(|member| member.alive())
        .cloned()
        .collect();
    if !still_present.is_empty() {
        eprintln!(
            "agentctl: {service}: still present after the cleanup, left to systemd: {}",
            describe(&still_present)
        );
    }
    Outcome {
        killed: progress.killed,
        still_present,
        problems: progress.problems,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::process::ExitStatusExt;
    use std::process::Child;

    struct Scratch(PathBuf);

    impl Scratch {
        fn new(label: &str) -> Self {
            let root =
                std::env::temp_dir().join(format!("agentctl-unit-{label}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(&root).expect("scratch");
            Self(root)
        }

        fn procs(&self, children: &[&Child]) {
            write_procs(
                &self.0,
                &children.iter().map(|child| child.id()).collect::<Vec<_>>(),
            );
        }

        /// A scratch file standing in for `/dev/fuse`, which a test daemon holds open.
        fn fuse(&self) -> PathBuf {
            let fuse = self.0.join("fuse-device");
            std::fs::write(&fuse, "").expect("fuse device");
            fuse
        }

        fn mountinfo(&self, mounts: &[&Path]) -> PathBuf {
            let mountinfo = self.0.join("mountinfo");
            write_mountinfo(&mountinfo, mounts);
            mountinfo
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// `cgroup.procs` is replaced by rename, so a scan never reads half a pid.
    fn write_procs(directory: &Path, pids: &[u32]) {
        std::fs::create_dir_all(directory).expect("cgroup");
        let mut text = format!("{}\n", std::process::id());
        for pid in pids {
            text.push_str(&format!("{pid}\n"));
        }
        let temporary = directory.join("cgroup.procs.tmp");
        std::fs::write(&temporary, text).expect("procs");
        std::fs::rename(&temporary, directory.join("cgroup.procs")).expect("procs rename");
    }

    fn write_mountinfo(mountinfo: &Path, mounts: &[&Path]) {
        let mut text = String::new();
        for mount in mounts {
            let escaped = mount.display().to_string().replace(' ', "\\040");
            text.push_str(&format!(
                "1196 1169 0:4699 / {escaped} rw,nosuid shared:3036 - fuse.squashfuse_ll squashfuse_ll rw\n"
            ));
        }
        std::fs::write(mountinfo, text).expect("mountinfo");
    }

    fn system<'a>(
        scratch: &'a Scratch,
        mountinfo: &'a Path,
        fuse: &'a Path,
        unmount: &'a dyn Fn(&Path, bool, Duration) -> Result<(), String>,
    ) -> System<'a> {
        System {
            cgroup: &scratch.0,
            proc: Path::new("/proc"),
            mountinfo,
            fuse_device: fuse,
            unmount,
        }
    }

    fn no_unmount(_: &Path, _: bool, _: Duration) -> Result<(), String> {
        Ok(())
    }

    fn pid(child: &Child) -> libc::pid_t {
        libc::pid_t::try_from(child.id()).expect("pid")
    }

    fn gone(pid: u32) -> bool {
        std::fs::read_to_string(format!("/proc/{pid}/stat"))
            .map_or(true, |stat| stat.contains(") Z"))
    }

    fn sh(script: &str, arguments: &[&Path]) -> Child {
        let child = Command::new("sh")
            .arg("-c")
            .arg(script)
            .arg("sh")
            .args(arguments)
            .spawn()
            .expect("sh");
        // Let the shell install its traps before any signal comes.
        thread::sleep(Duration::from_millis(300));
        child
    }

    /// A stand-in FUSE daemon: it names its mount and holds the FUSE device open.
    fn daemon(mount: &Path, fuse: &Path, stubborn: bool) -> Child {
        if stubborn {
            sh(
                "trap '' TERM; exec 3<\"$2\"; while :; do sleep 0.05; done",
                &[mount, fuse],
            )
        } else {
            sh(
                "exec 3<\"$2\"; while :; do sleep 0.05; done",
                &[mount, fuse],
            )
        }
    }

    /// A fake `proc` entry around a real child.
    fn fake_member(proc: &Path, pid: u32, comm: &str, state: char, start: u64, mount: &Path) {
        let directory = proc.join(pid.to_string());
        std::fs::create_dir_all(&directory).expect("proc entry");
        let mut stat = format!("{pid} ({comm}) {state}");
        for _ in 0..18 {
            stat.push_str(" 1");
        }
        stat.push_str(&format!(" {start}\n"));
        std::fs::write(directory.join("stat"), stat).expect("stat");
        let mut cmdline = mount.as_os_str().as_bytes().to_vec();
        cmdline.push(0);
        std::fs::write(directory.join("cmdline"), cmdline).expect("cmdline");
    }

    #[test]
    fn processes_left_in_a_unit_get_sigterm_then_sigkill() {
        let scratch = Scratch::new("plain");
        let polite = Command::new("sleep").arg("60").spawn().expect("sleep");
        let stubborn = sh("trap '' TERM; while :; do sleep 0.05; done", &[]);
        scratch.procs(&[&polite, &stubborn]);
        let mountinfo = scratch.mountinfo(&[]);
        let fuse = scratch.fuse();
        let unmounted = std::cell::RefCell::new(Vec::new());
        let unmount = |mount: &Path, lazy: bool, _: Duration| {
            unmounted.borrow_mut().push((mount.to_owned(), lazy));
            Ok(())
        };
        let system = system(&scratch, &mountinfo, &fuse, &unmount);
        let members = system.snapshot().members;
        assert_eq!(
            members.len(),
            2,
            "this process is never a member: {members:?}"
        );
        let started = Instant::now();
        let outcome = end_survivors("test", &system, Duration::from_millis(500));
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "{:?}",
            started.elapsed()
        );
        assert_eq!(
            outcome
                .killed
                .iter()
                .map(|member| member.pid)
                .collect::<Vec<_>>(),
            [pid(&stubborn)]
        );
        assert!(outcome.still_present.is_empty(), "{outcome:?}");
        let (mut polite, mut stubborn) = (polite, stubborn);
        assert_eq!(polite.wait().expect("wait").signal(), Some(libc::SIGTERM));
        assert_eq!(stubborn.wait().expect("wait").signal(), Some(libc::SIGKILL));
        assert!(
            unmounted.borrow().is_empty(),
            "no FUSE daemon, nothing unmounted"
        );
        assert!(end_survivors("test", &system, Duration::from_millis(500))
            .killed
            .is_empty());
    }

    /// A stand-in FUSE daemon that, like the packaged one, sleeps through SIGTERM and exits once
    /// its mount is gone; and its client, which exits on SIGTERM.
    #[test]
    fn a_fuse_daemon_is_unmounted_after_its_clients_exit_and_leaves_no_mount() {
        let scratch = Scratch::new("fuse");
        let mount = scratch.0.join("mnt");
        std::fs::create_dir_all(&mount).expect("mount point");
        let mountinfo = scratch.mountinfo(&[&mount]);
        let fuse = scratch.fuse();
        let daemon = sh(
            "trap '' TERM; exec 3<\"$2\"; while [ ! -e \"$1/unmounted\" ]; do sleep 0.05; done",
            &[&mount, &fuse],
        );
        let client = Command::new("sleep").arg("60").spawn().expect("client");
        scratch.procs(&[&client, &daemon]);
        let order = std::cell::RefCell::new(Vec::new());
        let client_pid = client.id();
        let table = mountinfo.clone();
        let unmount = |target: &Path, lazy: bool, _: Duration| {
            order
                .borrow_mut()
                .push((target.to_owned(), lazy, gone(client_pid)));
            std::fs::write(target.join("unmounted"), "").map_err(|error| error.to_string())?;
            std::fs::write(&table, "").map_err(|error| error.to_string())
        };
        let system = system(&scratch, &mountinfo, &fuse, &unmount);
        let members = system.snapshot().members;
        let found = members
            .iter()
            .find(|member| member.pid == pid(&daemon))
            .expect("daemon is a member");
        assert_eq!(found.mounts, std::slice::from_ref(&mount));
        let outcome = end_survivors("test", &system, Duration::from_millis(800));
        assert!(
            outcome.killed.is_empty(),
            "unmounting ended the daemon: {outcome:?}"
        );
        assert_eq!(*order.borrow(), [(mount.clone(), false, true)]);
        let (mut client, mut daemon) = (client, daemon);
        assert_eq!(client.wait().expect("wait").signal(), Some(libc::SIGTERM));
        assert!(daemon.wait().expect("wait").success());
        assert!(
            system.fuse_mounts(&mut Vec::new()).is_empty(),
            "no mount is left behind"
        );
    }

    #[test]
    fn a_fuse_daemon_that_survives_its_unmount_is_killed_and_its_mount_detached() {
        let scratch = Scratch::new("fuse-stuck");
        let mount = scratch.0.join("mnt with space");
        std::fs::create_dir_all(&mount).expect("mount point");
        let mountinfo = scratch.mountinfo(&[&mount]);
        let fuse = scratch.fuse();
        let daemon = daemon(&mount, &fuse, true);
        scratch.procs(&[&daemon]);
        let calls = std::cell::RefCell::new(Vec::new());
        let table = mountinfo.clone();
        let unmount = |target: &Path, lazy: bool, _: Duration| {
            calls.borrow_mut().push((target.to_owned(), lazy));
            if lazy {
                std::fs::write(&table, "").map_err(|error| error.to_string())
            } else {
                Err("Device or resource busy".to_owned())
            }
        };
        let system = system(&scratch, &mountinfo, &fuse, &unmount);
        let outcome = end_survivors("test", &system, Duration::from_millis(300));
        assert_eq!(outcome.killed.len(), 1);
        assert_eq!(
            *calls.borrow(),
            [(mount.clone(), false), (mount.clone(), true)]
        );
        let mut daemon = daemon;
        assert_eq!(daemon.wait().expect("wait").signal(), Some(libc::SIGKILL));
        assert!(
            system.fuse_mounts(&mut Vec::new()).is_empty(),
            "the dead mount was detached"
        );
    }

    #[test]
    fn a_member_two_subcgroups_down_is_ended_and_a_link_is_not_followed() {
        let scratch = Scratch::new("subcgroup");
        let child = Command::new("sleep").arg("60").spawn().expect("sleep");
        scratch.procs(&[]);
        write_procs(&scratch.0.join("delegated"), &[]);
        let deep = scratch.0.join("delegated").join("wrapper");
        write_procs(&deep, &[child.id(), child.id()]);
        std::os::unix::fs::symlink(&scratch.0, deep.join("loop")).expect("link");
        let mountinfo = scratch.mountinfo(&[]);
        let fuse = scratch.fuse();
        let system = system(&scratch, &mountinfo, &fuse, &no_unmount);
        let members = system.snapshot().members;
        assert_eq!(members.len(), 1, "listed twice, one member: {members:?}");
        assert_eq!(members[0].pid, pid(&child));
        let outcome = end_survivors("test", &system, Duration::from_millis(500));
        assert!(outcome.killed.is_empty(), "{outcome:?}");
        let mut child = child;
        assert_eq!(child.wait().expect("wait").signal(), Some(libc::SIGTERM));
    }

    #[test]
    fn a_process_forked_during_a_grace_and_one_left_by_the_unmount_are_ended() {
        let scratch = Scratch::new("arrivals");
        let mount = scratch.0.join("mnt");
        std::fs::create_dir_all(&mount).expect("mount point");
        let mountinfo = scratch.mountinfo(&[&mount]);
        let fuse = scratch.fuse();
        let stubborn = sh("trap '' TERM; while :; do sleep 0.05; done", &[]);
        let daemon = daemon(&mount, &fuse, false);
        let during = Command::new("sleep").arg("60").spawn().expect("arrival");
        let by_stub = Command::new("sleep").arg("60").spawn().expect("arrival");
        scratch.procs(&[&stubborn, &daemon]);
        let root = scratch.0.clone();
        let first = vec![stubborn.id(), daemon.id(), during.id()];
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(100));
            write_procs(&root, &first);
        });
        let root = scratch.0.clone();
        let table = mountinfo.clone();
        let everyone = vec![stubborn.id(), daemon.id(), during.id(), by_stub.id()];
        let during_pid = during.id();
        let seen_gone = std::cell::RefCell::new(false);
        let unmount = |_: &Path, lazy: bool, _: Duration| {
            if !lazy {
                // Ended in the first phase, not merely by the end: it is gone already.
                *seen_gone.borrow_mut() = gone(during_pid);
                write_procs(&root, &everyone);
                std::fs::write(&table, "").map_err(|error| error.to_string())?;
            }
            Ok(())
        };
        let system = system(&scratch, &mountinfo, &fuse, &unmount);
        let outcome = end_survivors("test", &system, Duration::from_millis(600));
        assert!(
            *seen_gone.borrow(),
            "the fork during the grace got SIGTERM there"
        );
        assert_eq!(
            outcome
                .killed
                .iter()
                .map(|member| member.pid)
                .collect::<Vec<_>>(),
            [pid(&stubborn)],
            "{outcome:?}"
        );
        let (mut stubborn, mut daemon, mut during, mut by_stub) =
            (stubborn, daemon, during, by_stub);
        assert_eq!(during.wait().expect("wait").signal(), Some(libc::SIGTERM));
        // Added by the unmount itself, so only the second phase can have termed it.
        assert_eq!(by_stub.wait().expect("wait").signal(), Some(libc::SIGTERM));
        assert_eq!(daemon.wait().expect("wait").signal(), Some(libc::SIGTERM));
        assert_eq!(stubborn.wait().expect("wait").signal(), Some(libc::SIGKILL));
    }

    #[test]
    fn a_busy_mount_whose_daemon_dies_on_sigterm_is_still_detached_once() {
        let scratch = Scratch::new("busy-stubborn");
        let mount = scratch.0.join("mnt");
        std::fs::create_dir_all(&mount).expect("mount point");
        let mountinfo = scratch.mountinfo(&[&mount]);
        let fuse = scratch.fuse();
        let client = sh("trap '' TERM; while :; do sleep 0.05; done", &[]);
        let daemon = daemon(&mount, &fuse, false);
        scratch.procs(&[&client, &daemon]);
        let calls = std::cell::RefCell::new(Vec::new());
        let table = mountinfo.clone();
        let unmount = |target: &Path, lazy: bool, _: Duration| {
            calls.borrow_mut().push((target.to_owned(), lazy));
            if lazy {
                std::fs::write(&table, "").map_err(|error| error.to_string())
            } else {
                Err("Device or resource busy".to_owned())
            }
        };
        let system = system(&scratch, &mountinfo, &fuse, &unmount);
        let outcome = end_survivors("test", &system, Duration::from_millis(300));
        // The daemon is not in the killed list, which is where the detach used to look.
        assert_eq!(
            outcome
                .killed
                .iter()
                .map(|member| member.pid)
                .collect::<Vec<_>>(),
            [pid(&client)],
            "{outcome:?}"
        );
        assert_eq!(*calls.borrow(), [(mount.clone(), false), (mount, true)]);
        assert!(
            outcome
                .problems
                .iter()
                .any(|problem| problem.contains("busy")),
            "{outcome:?}"
        );
        let (mut client, mut daemon) = (client, daemon);
        assert_eq!(daemon.wait().expect("wait").signal(), Some(libc::SIGTERM));
        assert_eq!(client.wait().expect("wait").signal(), Some(libc::SIGKILL));
    }

    #[test]
    fn a_busy_mount_is_detached_even_when_nothing_needed_sigkill() {
        let scratch = Scratch::new("busy-empty");
        let mount = scratch.0.join("mnt");
        std::fs::create_dir_all(&mount).expect("mount point");
        let mountinfo = scratch.mountinfo(&[&mount]);
        let fuse = scratch.fuse();
        let daemon = daemon(&mount, &fuse, false);
        scratch.procs(&[&daemon]);
        let calls = std::cell::RefCell::new(Vec::new());
        let table = mountinfo.clone();
        let unmount = |target: &Path, lazy: bool, _: Duration| {
            calls.borrow_mut().push((target.to_owned(), lazy));
            if lazy {
                std::fs::write(&table, "").map_err(|error| error.to_string())
            } else {
                Err("Device or resource busy".to_owned())
            }
        };
        let system = system(&scratch, &mountinfo, &fuse, &unmount);
        let outcome = end_survivors("test", &system, Duration::from_millis(300));
        assert!(outcome.killed.is_empty(), "{outcome:?}");
        assert_eq!(*calls.borrow(), [(mount.clone(), false), (mount, true)]);
        let mut daemon = daemon;
        assert_eq!(daemon.wait().expect("wait").signal(), Some(libc::SIGTERM));
    }

    #[test]
    fn naming_a_mount_makes_a_client_and_one_mount_is_unmounted_once() {
        let scratch = Scratch::new("client");
        let mount = scratch.0.join("mnt");
        std::fs::create_dir_all(&mount).expect("mount point");
        let mountinfo = scratch.mountinfo(&[&mount]);
        let fuse = scratch.fuse();
        let client = sh("while :; do sleep 0.05; done", &[&mount]);
        let first = daemon(&mount, &fuse, false);
        let second = daemon(&mount, &fuse, false);
        scratch.procs(&[&client, &first, &second]);
        let calls = std::cell::RefCell::new(Vec::new());
        let table = mountinfo.clone();
        let client_pid = client.id();
        let unmount = |target: &Path, lazy: bool, _: Duration| {
            calls
                .borrow_mut()
                .push((target.to_owned(), lazy, gone(client_pid)));
            std::fs::write(&table, "").map_err(|error| error.to_string())
        };
        let system = system(&scratch, &mountinfo, &fuse, &unmount);
        let members = system.snapshot().members;
        let mounts_of = |child: &Child| {
            members
                .iter()
                .find(|member| member.pid == pid(child))
                .expect("member")
                .mounts
                .clone()
        };
        assert!(
            mounts_of(&client).is_empty(),
            "no FUSE descriptor, no mount"
        );
        assert_eq!(mounts_of(&first), std::slice::from_ref(&mount));
        assert_eq!(mounts_of(&second), std::slice::from_ref(&mount));
        let outcome = end_survivors("test", &system, Duration::from_millis(500));
        assert!(outcome.killed.is_empty(), "{outcome:?}");
        // Two daemons, one unmount, and the client was termed before it.
        assert_eq!(*calls.borrow(), [(mount, false, true)]);
        for mut child in [client, first, second] {
            assert_eq!(child.wait().expect("wait").signal(), Some(libc::SIGTERM));
        }
    }

    #[test]
    fn an_unreadable_descriptor_directory_keeps_attribution_and_names_are_clean() {
        let scratch = Scratch::new("unreadable-fd");
        let mount = scratch.0.join("mnt");
        let mountinfo = scratch.mountinfo(&[&mount]);
        let fuse = scratch.fuse();
        let mut child = Command::new("sleep").arg("60").spawn().expect("sleep");
        let proc = scratch.0.join("proc");
        fake_member(&proc, child.id(), "dae\u{1b}mon", 'S', 111, &mount);
        // Not a directory, so it cannot be read as one, root or not.
        std::fs::write(proc.join(child.id().to_string()).join("fd"), "").expect("fd");
        std::fs::write(
            scratch.0.join("cgroup.procs"),
            format!(
                "{}\n{} bogus 0 -3 {}\n",
                std::process::id(),
                child.id(),
                child.id()
            ),
        )
        .expect("procs");
        let mut system = system(&scratch, &mountinfo, &fuse, &no_unmount);
        system.proc = &proc;
        let snapshot = system.snapshot();
        assert_eq!(snapshot.members.len(), 1, "{:?}", snapshot.members);
        assert_eq!(snapshot.members[0].mounts, std::slice::from_ref(&mount));
        assert_eq!(snapshot.members[0].comm, "dae?mon");
        assert_eq!(snapshot.members[0].start_time, Some(111));
        assert!(
            snapshot
                .problems
                .iter()
                .any(|problem| problem.contains("bogus")),
            "{:?}",
            snapshot.problems
        );
        // An unreadable mount table is a named problem beside the member, not no mounts.
        std::fs::remove_file(&mountinfo).expect("remove mountinfo");
        std::fs::create_dir_all(&mountinfo).expect("mountinfo directory");
        let snapshot = system.snapshot();
        assert_eq!(snapshot.members.len(), 1);
        assert!(
            snapshot
                .problems
                .iter()
                .any(|problem| problem.contains("mountinfo")),
            "{:?}",
            snapshot.problems
        );
        child.kill().expect("kill");
        child.wait().expect("wait");
    }

    #[test]
    fn a_member_whose_stat_cannot_be_read_is_listed_and_signalled() {
        let scratch = Scratch::new("unreadable-stat");
        let mountinfo = scratch.mountinfo(&[]);
        let fuse = scratch.fuse();
        let child = Command::new("sleep").arg("60").spawn().expect("sleep");
        let proc = scratch.0.join("proc");
        std::fs::create_dir_all(proc.join(child.id().to_string()).join("stat")).expect("stat");
        scratch.procs(&[&child]);
        let mut system = system(&scratch, &mountinfo, &fuse, &no_unmount);
        system.proc = &proc;
        let members = system.snapshot().members;
        assert_eq!(members.len(), 1, "unreadable is not nobody: {members:?}");
        assert_eq!(
            (
                members[0].comm.as_str(),
                members[0].state,
                members[0].start_time
            ),
            ("?", '?', None)
        );
        let _ = end_survivors("test", &system, Duration::from_millis(250));
        let mut child = child;
        assert_eq!(child.wait().expect("wait").signal(), Some(libc::SIGTERM));
    }

    #[test]
    fn an_unreadable_cgroup_procs_is_named_beside_a_healthy_sibling() {
        let scratch = Scratch::new("unreadable-procs");
        let mountinfo = scratch.mountinfo(&[]);
        let fuse = scratch.fuse();
        let child = Command::new("sleep").arg("60").spawn().expect("sleep");
        scratch.procs(&[]);
        write_procs(&scratch.0.join("good"), &[child.id()]);
        std::fs::create_dir_all(scratch.0.join("bad").join("cgroup.procs")).expect("bad");
        let system = system(&scratch, &mountinfo, &fuse, &no_unmount);
        let outcome = end_survivors("test", &system, Duration::from_millis(400));
        assert!(
            outcome
                .problems
                .iter()
                .any(|problem| problem.contains("bad") && problem.contains("cgroup.procs")),
            "{outcome:?}"
        );
        let mut child = child;
        assert_eq!(child.wait().expect("wait").signal(), Some(libc::SIGTERM));
    }

    #[test]
    fn a_changed_start_time_is_refused_at_signal_time() {
        let scratch = Scratch::new("start-time");
        let mountinfo = scratch.mountinfo(&[]);
        let fuse = scratch.fuse();
        let mut child = Command::new("sleep").arg("60").spawn().expect("sleep");
        let proc = scratch.0.join("proc");
        fake_member(&proc, child.id(), "sleep", 'S', 111, Path::new("/nowhere"));
        scratch.procs(&[&child]);
        let mut system = system(&scratch, &mountinfo, &fuse, &no_unmount);
        system.proc = &proc;
        let member = system.snapshot().members[0].clone();
        fake_member(&proc, child.id(), "sleep", 'S', 222, Path::new("/nowhere"));
        let error = signal_member(&system, &member, libc::SIGTERM).expect_err("refused");
        assert!(error.contains("start time"), "{error}");
        assert!(child.try_wait().expect("try wait").is_none(), "left alive");
        child.kill().expect("kill");
        child.wait().expect("wait");
    }

    #[test]
    fn an_unkillable_member_is_still_present_not_only_killed() {
        let scratch = Scratch::new("unkillable");
        let mountinfo = scratch.mountinfo(&[]);
        let fuse = scratch.fuse();
        // An unreaped zombie behind a fake `D` stat, as a D-state member looks to this code.
        let mut child = Command::new("true").spawn().expect("true");
        thread::sleep(Duration::from_millis(300));
        let proc = scratch.0.join("proc");
        fake_member(&proc, child.id(), "stuck", 'D', 111, Path::new("/nowhere"));
        scratch.procs(&[&child]);
        let mut system = system(&scratch, &mountinfo, &fuse, &no_unmount);
        system.proc = &proc;
        let outcome = end_survivors("test", &system, Duration::from_millis(250));
        assert_eq!(
            outcome
                .killed
                .iter()
                .map(|member| member.pid)
                .collect::<Vec<_>>(),
            [pid(&child)],
            "{outcome:?}"
        );
        assert_eq!(
            outcome
                .still_present
                .iter()
                .map(|member| member.pid)
                .collect::<Vec<_>>(),
            [pid(&child)],
            "named as left, not reported killed on hope: {outcome:?}"
        );
        child.wait().expect("wait");
    }

    #[test]
    fn a_stubborn_client_alone_never_waits_a_second_grace() {
        let scratch = Scratch::new("stubborn-alone");
        let mountinfo = scratch.mountinfo(&[]);
        let fuse = scratch.fuse();
        let stubborn = sh("trap '' TERM; while :; do sleep 0.05; done", &[]);
        scratch.procs(&[&stubborn]);
        let system = system(&scratch, &mountinfo, &fuse, &no_unmount);
        let started = Instant::now();
        let outcome = end_survivors("test", &system, Duration::from_millis(1200));
        // One grace and the kill; a second grace would take at least 2.4 s.
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "{:?}",
            started.elapsed()
        );
        assert_eq!(outcome.killed.len(), 1, "{outcome:?}");
        let mut stubborn = stubborn;
        assert_eq!(stubborn.wait().expect("wait").signal(), Some(libc::SIGKILL));
    }

    /// The guard and the clean stop can both arrive in the cleanup. In a unit, an unserialised
    /// second rescan would find the first call's running unmount tool, itself a unit member,
    /// and signal it. Here the second call must not even reach the test's unmount command
    /// while the first is in it, and must then find the mount already gone.
    #[test]
    fn concurrent_cleanups_never_overlap() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

        fn wait_until(condition: impl Fn() -> bool) {
            let deadline = Instant::now() + Duration::from_secs(10);
            while !condition() && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(5));
            }
        }

        let scratch = Scratch::new("concurrent");
        let mount = scratch.0.join("mnt");
        std::fs::create_dir_all(&mount).expect("mount point");
        let mountinfo = scratch.mountinfo(&[&mount]);
        let fuse = scratch.fuse();
        let daemon = daemon(&mount, &fuse, false);
        scratch.procs(&[&daemon]);
        let calls = AtomicUsize::new(0);
        let release = AtomicBool::new(false);
        let second_started = AtomicBool::new(false);
        // Every call stays in the stub until the test releases it, so an overlapping second
        // cleanup is counted while the first tool is still running.
        let unmount = |_: &Path, _: bool, _: Duration| {
            calls.fetch_add(1, Ordering::SeqCst);
            wait_until(|| release.load(Ordering::SeqCst));
            std::fs::write(&mountinfo, "").map_err(|error| error.to_string())
        };
        let lock = Mutex::new(());
        let (first, second, calls_while_held) = thread::scope(|scope| {
            let first = scope.spawn(|| {
                end_survivors_serialised(
                    &lock,
                    "test",
                    &system(&scratch, &mountinfo, &fuse, &unmount),
                    Duration::from_secs(2),
                )
            });
            wait_until(|| calls.load(Ordering::SeqCst) >= 1);
            let second = scope.spawn(|| {
                second_started.store(true, Ordering::SeqCst);
                end_survivors_serialised(
                    &lock,
                    "test",
                    &system(&scratch, &mountinfo, &fuse, &unmount),
                    Duration::from_secs(2),
                )
            });
            wait_until(|| second_started.load(Ordering::SeqCst));
            thread::sleep(Duration::from_millis(500));
            let calls_while_held = calls.load(Ordering::SeqCst);
            release.store(true, Ordering::SeqCst);
            (
                first.join().expect("first cleanup"),
                second.join().expect("second cleanup"),
                calls_while_held,
            )
        });
        assert_eq!(
            calls_while_held, 1,
            "the second cleanup entered while the first unmount tool was running"
        );
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "the waiting cleanup found the mount already gone"
        );
        assert!(
            first.still_present.is_empty() && second.still_present.is_empty(),
            "{first:?} {second:?}"
        );
        let mut daemon = daemon;
        assert_eq!(daemon.wait().expect("wait").signal(), Some(libc::SIGTERM));
    }

    fn script(scratch: &Scratch, name: &str, body: &str) -> PathBuf {
        let path = scratch.0.join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).expect("script");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("mode");
        path
    }

    #[test]
    fn the_unmount_tool_is_bounded_and_keeps_its_own_error() {
        let scratch = Scratch::new("tool");
        let mount = scratch.0.join("mnt");
        let missing = scratch.0.join("no-such-tool");
        let hang = script(&scratch, "hang", "sleep 60");
        let started = Instant::now();
        let error =
            fusermount_with(&[&hang], &mount, false, Duration::from_millis(300)).expect_err("hung");
        assert!(error.contains("ran past"), "{error}");
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "{:?}",
            started.elapsed()
        );

        let busy = script(
            &scratch,
            "busy",
            "printf 'Device or resource busy\\n' >&2; exit 1",
        );
        let error = fusermount_with(&[&busy, &missing], &mount, false, Duration::from_secs(5))
            .expect_err("busy");
        assert!(error.contains("Device or resource busy"), "{error}");
        assert!(
            !error.contains("No such file"),
            "no fallback overwrote it: {error}"
        );

        let ok = script(&scratch, "ok", "exit 0");
        fusermount_with(&[&missing, &ok], &mount, true, Duration::from_secs(5))
            .expect("a missing tool lets the next be tried");

        let silent = script(&scratch, "silent", "exit 3");
        let error =
            fusermount_with(&[&silent], &mount, false, Duration::from_secs(5)).expect_err("silent");
        assert!(error.contains("exit status: 3"), "{error}");

        let spew = script(
            &scratch,
            "spew",
            "i=0; while [ $i -lt 2000 ]; do printf 'xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx' >&2; i=$((i+1)); done; exit 2",
        );
        let error =
            fusermount_with(&[&spew], &mount, false, Duration::from_secs(10)).expect_err("spew");
        assert!(error.contains("stderr truncated"), "{}", &error[..80]);
        assert!(error.len() < STDERR_LIMIT + 400, "{}", error.len());

        // A grandchild holding the pipe is stopped with the tool's group.
        let grandchild = script(
            &scratch,
            "grandchild",
            "sleep 60 >&2 & printf 'gone\\n' >&2; exit 3",
        );
        let started = Instant::now();
        let error = fusermount_with(&[&grandchild], &mount, false, Duration::from_secs(4))
            .expect_err("grandchild");
        assert!(error.contains("gone"), "{error}");
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "{:?}",
            started.elapsed()
        );
    }

    #[test]
    fn a_shared_unmount_budget_names_the_mount_it_never_reaches() {
        let scratch = Scratch::new("budget");
        let first = scratch.0.join("mnt-a");
        let second = scratch.0.join("mnt-b");
        let mountinfo = scratch.mountinfo(&[&first, &second]);
        let fuse = scratch.fuse();
        let calls = std::cell::RefCell::new(Vec::new());
        let unmount = |target: &Path, _: bool, _: Duration| {
            calls.borrow_mut().push(target.to_owned());
            thread::sleep(Duration::from_millis(500));
            Ok(())
        };
        let system = system(&scratch, &mountinfo, &fuse, &unmount);
        let mut progress = Progress::default();
        progress.mounts.insert(second.clone());
        progress.mounts.insert(first.clone());
        unmount_mounts(
            "test",
            &system,
            &mut progress,
            false,
            Duration::from_millis(300),
        );
        assert_eq!(*calls.borrow(), [first]);
        assert!(
            progress
                .problems
                .iter()
                .any(|problem| { problem.contains("not attempted") && problem.contains("mnt-b") }),
            "{:?}",
            progress.problems
        );
    }
}
