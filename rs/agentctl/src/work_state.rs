//! What a "working" agent's processes are doing (#570 agent-progress-monitoring).
//!
//! Herdr's `working` says only that the harness is inside a turn. A turn can be the model
//! streaming, a tool that is burning CPU, a tool that has waited forty minutes on a lock another
//! process holds, or a turn that has stalled with nothing running at all. This module looks
//! under the agent's pinned harness process in `/proc`: it finds the tool commands the harness
//! started (the shells it runs commands in) and the gate steps a step runner among them is
//! running (its live child processes, named from the evidence journal it keeps open when that
//! journal names one of them unambiguously), and measures each one's CPU time and I/O. Between
//! two watcher passes a tool that used no CPU and moved no bytes is not progressing, and the
//! kernel says why: the wait channel and open files of its processes name a file lock and its
//! holder (`/proc/locks`), terminal input, a socket, a pipe, a stopped process, or a child that
//! is itself idle. Live processes are the authority throughout (#3048
//! work-state-state-failures): a journal PID is only a naming hint for a runner's own child, and
//! background work that left the tree is looked for in every non-root cgroup the tree itself
//! names, never in the root cgroup alone.
//!
//! Everything is read through [`ProcView`], so tests describe fake process trees instead of
//! starting real ones. Only command lines, wait channels, file-descriptor targets and counters
//! are read, never a process's environment.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Characters kept of a command line quoted in a notice.
const COMMAND_CHARS: usize = 80;
/// Bytes read from the end of a gate's evidence journal.
const JOURNAL_TAIL_BYTES: u64 = 8 << 20;
/// Recorded runs of a step needed before its p95 is trusted.
pub const MIN_HISTORY_SAMPLES: usize = 5;

/// One process as `/proc/PID/stat` describes it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProcInfo {
    /// Process ID.
    pub pid: u32,
    /// Parent process ID.
    pub ppid: u32,
    /// Scheduler state letter (`R`, `S`, `D`, `Z`, ...).
    pub state: char,
    /// User plus system CPU time, in clock ticks, waited children
    /// included: a child that starts and finishes between passes is
    /// in no tree sum of its own, and a live child is outside its
    /// parent's waited-child ticks, so nothing counts twice (#3048).
    pub cpu_ticks: u64,
    /// Start time after boot, in clock ticks: with the PID, a process generation.
    pub start_ticks: u64,
    /// Session ID: the session the process belongs to, which a process
    /// re-parented out of its harness's tree keeps (#2225).
    pub session: u32,
}

/// One open file descriptor.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FdTarget {
    /// Descriptor number.
    pub fd: u32,
    /// Link target, such as `/dev/pts/3`, `socket:[123]`, `pipe:[456]`, or a path.
    pub target: String,
    /// The file's identity as `/proc/locks` spells it (`MAJ:MIN:INODE`, hexadecimal device).
    pub lock_id: Option<String>,
}

/// Where process facts come from; the production view reads `/proc`.
pub trait ProcView {
    /// Every visible process.
    fn processes(&self) -> Vec<ProcInfo>;
    /// Bytes read plus bytes written (`rchar + wchar`), when readable.
    fn io_bytes(&self, pid: u32) -> Option<u64>;
    /// The kernel function the process sleeps in, when readable and not `0`.
    fn wchan(&self, pid: u32) -> Option<String>;
    /// The command line, arguments joined by spaces.
    fn cmdline(&self, pid: u32) -> Option<String>;
    /// Open file descriptors.
    fn fds(&self, pid: u32) -> Vec<FdTarget>;
    /// The text of `/proc/locks`.
    fn locks(&self) -> String;
    /// At most the last `limit` bytes of a file.
    fn read_tail(&self, path: &Path, limit: u64) -> Option<String>;
    /// Unix seconds of a process start time given in clock ticks after boot.
    fn started_at(&self, _start_ticks: u64) -> Option<f64> {
        None
    }
    /// The process's environment as `KEY=VALUE` entries, when readable.
    fn environ(&self, _pid: u32) -> Option<Vec<String>> {
        None
    }
    /// The process's cgroup path (`/proc/PID/cgroup`), when readable:
    /// the scope a process re-parented out of its harness's tree usually
    /// keeps (#2225). `None` proves nothing either way.
    fn cgroup(&self, _pid: u32) -> Option<String> {
        None
    }
    /// The process's kernel name (`/proc/PID/comm`), when readable:
    /// how a lock holder is named, never by its command line (#2290).
    fn comm(&self, _pid: u32) -> Option<String> {
        None
    }
    /// The process's argument vector with its true boundaries, when
    /// readable. Read to derive an agentctl holder's subcommand and
    /// target agent (#2290), and to tell a tool shell and a step
    /// runner by their own arguments (#3048); never split out of
    /// [`Self::cmdline`], whose spaces invent boundaries an argument
    /// may itself contain. The joined line is the fallback only when
    /// no argument vector can be read.
    fn argv(&self, _pid: u32) -> Option<Vec<String>> {
        None
    }
}

/// The production [`ProcView`].
pub struct LinuxProc;

/// [`LinuxProc`] for one pass over many agents (#571 watch-agents-scale): the process table
/// and `/proc/locks` are read once, when first asked for, and every agent's sample shares them;
/// per-process facts are still read when asked for. A cgroup is cached per process too (#3048):
/// the background-scope check asks about nearly every host process, and without the cache it
/// re-read `/proc/PID/cgroup` for every one of them, for every agent, every pass.
#[derive(Default)]
pub struct PassProc {
    processes: std::sync::OnceLock<Vec<ProcInfo>>,
    locks: std::sync::OnceLock<String>,
    cgroups: std::sync::Mutex<BTreeMap<u32, Option<String>>>,
}

impl ProcView for PassProc {
    fn processes(&self) -> Vec<ProcInfo> {
        self.processes.get_or_init(|| LinuxProc.processes()).clone()
    }
    fn io_bytes(&self, pid: u32) -> Option<u64> {
        LinuxProc.io_bytes(pid)
    }
    fn wchan(&self, pid: u32) -> Option<String> {
        LinuxProc.wchan(pid)
    }
    fn cmdline(&self, pid: u32) -> Option<String> {
        LinuxProc.cmdline(pid)
    }
    fn fds(&self, pid: u32) -> Vec<FdTarget> {
        LinuxProc.fds(pid)
    }
    fn locks(&self) -> String {
        self.locks.get_or_init(|| LinuxProc.locks()).clone()
    }
    fn read_tail(&self, path: &Path, limit: u64) -> Option<String> {
        LinuxProc.read_tail(path, limit)
    }
    fn started_at(&self, start_ticks: u64) -> Option<f64> {
        LinuxProc.started_at(start_ticks)
    }
    fn environ(&self, pid: u32) -> Option<Vec<String>> {
        LinuxProc.environ(pid)
    }
    fn cgroup(&self, pid: u32) -> Option<String> {
        if let Some(cached) = self
            .cgroups
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&pid)
        {
            return cached.clone();
        }
        // Read outside the lock, so one slow `/proc` read holds up no
        // other agent's sample; of two agents racing one process, the
        // first answer cached is the pass's answer.
        let read = LinuxProc.cgroup(pid);
        self.cgroups
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .entry(pid)
            .or_insert(read)
            .clone()
    }
    fn comm(&self, pid: u32) -> Option<String> {
        LinuxProc.comm(pid)
    }
    fn argv(&self, pid: u32) -> Option<Vec<String>> {
        LinuxProc.argv(pid)
    }
}

fn parse_stat(pid: u32, text: &str) -> Option<ProcInfo> {
    let close = text.rfind(')')?;
    let fields: Vec<&str> = text[close + 1..].split_whitespace().collect();
    let number = |index: usize| fields.get(index)?.parse::<u64>().ok();
    // Waited-child ticks are signed in `/proc/PID/stat` and can read
    // negative on a kernel that adjusted them; a negative one is no
    // ticks, never a process that vanishes from the table (#3048).
    let waited = |index: usize| {
        fields
            .get(index)?
            .parse::<i64>()
            .ok()
            .map(|ticks| u64::try_from(ticks.max(0)).unwrap_or(0))
    };
    Some(ProcInfo {
        pid,
        state: fields.first()?.chars().next()?,
        ppid: u32::try_from(number(1)?).ok()?,
        cpu_ticks: number(11)?
            .saturating_add(number(12)?)
            .saturating_add(waited(13)?)
            .saturating_add(waited(14)?),
        start_ticks: number(19)?,
        session: u32::try_from(number(3)?).ok()?,
    })
}

/// Open `path` without ever blocking on a pipe and require a regular
/// file through the descriptor itself (#3048): a FIFO where a journal
/// or a history should be is refused at once, and a path swapped
/// between a check and an open is judged by what was opened. A link
/// to a regular file stays an operator's own arrangement.
fn open_regular(path: &Path) -> io::Result<fs::File> {
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "not a regular file",
        ));
    }
    Ok(file)
}

/// A device and inode as `/proc/locks` writes them.
fn lock_id(dev: u64, ino: u64) -> String {
    format!("{:02x}:{:02x}:{ino}", libc::major(dev), libc::minor(dev))
}

impl ProcView for LinuxProc {
    fn cgroup(&self, pid: u32) -> Option<String> {
        let text = fs::read_to_string(format!("/proc/{pid}/cgroup")).ok()?;
        // The unified hierarchy line is `0::/path`; on a v1 host the
        // first named hierarchy's path serves the same purpose.
        text.lines()
            .find_map(|line| line.strip_prefix("0::"))
            .or_else(|| {
                text.lines()
                    .filter_map(|line| line.splitn(3, ':').nth(2))
                    .next()
            })
            .map(str::to_owned)
    }

    fn environ(&self, pid: u32) -> Option<Vec<String>> {
        let bytes = fs::read(format!("/proc/{pid}/environ")).ok()?;
        Some(
            bytes
                .split(|byte| *byte == 0)
                .filter(|entry| !entry.is_empty())
                .map(|entry| String::from_utf8_lossy(entry).into_owned())
                .collect(),
        )
    }

    fn processes(&self) -> Vec<ProcInfo> {
        let Ok(entries) = fs::read_dir("/proc") else {
            return Vec::new();
        };
        entries
            .flatten()
            .filter_map(|entry| {
                let pid: u32 = entry.file_name().to_str()?.parse().ok()?;
                let text = fs::read_to_string(entry.path().join("stat")).ok()?;
                parse_stat(pid, &text)
            })
            .collect()
    }

    fn io_bytes(&self, pid: u32) -> Option<u64> {
        let text = fs::read_to_string(format!("/proc/{pid}/io")).ok()?;
        let field = |name: &str| {
            text.lines()
                .find_map(|line| line.strip_prefix(name)?.trim().parse::<u64>().ok())
        };
        Some(field("rchar:")?.saturating_add(field("wchar:")?))
    }

    fn wchan(&self, pid: u32) -> Option<String> {
        let text = fs::read_to_string(format!("/proc/{pid}/wchan")).ok()?;
        let text = text.trim();
        (!text.is_empty() && text != "0").then(|| text.to_owned())
    }

    fn cmdline(&self, pid: u32) -> Option<String> {
        let bytes = fs::read(format!("/proc/{pid}/cmdline")).ok()?;
        let text = String::from_utf8_lossy(&bytes);
        let joined = text.trim_end_matches('\0').replace('\0', " ");
        (!joined.is_empty()).then_some(joined)
    }

    fn comm(&self, pid: u32) -> Option<String> {
        crate::lock_wait::comm_of(u64::from(pid))
    }

    fn argv(&self, pid: u32) -> Option<Vec<String>> {
        crate::lock_wait::arguments_of(u64::from(pid))
    }

    fn fds(&self, pid: u32) -> Vec<FdTarget> {
        let directory = PathBuf::from(format!("/proc/{pid}/fd"));
        let Ok(entries) = fs::read_dir(&directory) else {
            return Vec::new();
        };
        entries
            .flatten()
            .filter_map(|entry| {
                let fd: u32 = entry.file_name().to_str()?.parse().ok()?;
                let target = fs::read_link(entry.path()).ok()?;
                let lock = fs::metadata(entry.path())
                    .ok()
                    .filter(std::fs::Metadata::is_file)
                    .map(|meta| lock_id(meta.dev(), meta.ino()));
                Some(FdTarget {
                    fd,
                    target: target.to_string_lossy().into_owned(),
                    lock_id: lock,
                })
            })
            .collect()
    }

    fn locks(&self) -> String {
        fs::read_to_string("/proc/locks").unwrap_or_default()
    }

    fn started_at(&self, start_ticks: u64) -> Option<f64> {
        let stat = fs::read_to_string("/proc/stat").ok()?;
        let boot: f64 = stat
            .lines()
            .find_map(|line| line.strip_prefix("btime "))?
            .trim()
            .parse()
            .ok()?;
        // SAFETY: sysconf has no preconditions.
        let ticks = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
        (ticks > 0).then_some(boot + start_ticks as f64 / ticks as f64)
    }

    fn read_tail(&self, path: &Path, limit: u64) -> Option<String> {
        let mut file = open_regular(path).ok()?;
        let length = file.metadata().ok()?.len();
        if length > limit {
            file.seek(SeekFrom::Start(length - limit)).ok()?;
        }
        let mut bytes = Vec::new();
        file.take(limit).read_to_end(&mut bytes).ok()?;
        Some(String::from_utf8_lossy(&bytes).into_owned())
    }
}

/// One thing the agent is running: a tool command it started, or a gate step under it.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct WorkItem {
    /// Stable identity across passes: `tool:PID:START` or
    /// `step:PID:START` (#3048). A step's key is its live child, so
    /// it is unique however many steps share a name, and it stands
    /// whether or not a journal names that child this pass.
    pub key: String,
    /// The gate step's name, for a step.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step: Option<String>,
    /// The item's root process, when it is alive.
    pub root: Option<u32>,
    /// The root's command line, bounded.
    pub command: String,
    /// Live processes in the item's tree.
    pub processes: usize,
    /// CPU ticks summed over the tree.
    pub cpu_ticks: u64,
    /// Bytes read and written, summed over the tree.
    pub io_bytes: u64,
    /// Unix seconds the step started (#3048): a named step's journal
    /// time, absent when that time is no finite non-negative one, and
    /// an unnamed step's live child start.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<f64>,
    /// What the tree waits on, when it sleeps: one clause naming the process and the cause.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waits_on: Option<String>,
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// What one pass saw under the harness.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct WorkSample {
    /// Tool commands and gate steps, in a stable order.
    pub items: Vec<WorkItem>,
    /// Live processes that belong to a scope the lane's own tree names
    /// but sit OUTSIDE its process tree (#2225, #3048): every non-root
    /// cgroup of a process still in the tree, exact or a descendant of
    /// it, plus the harness's session. A harness in a per-slot scope
    /// whose real child and tool shell run in a separate sandbox scope
    /// names that scope through the child still in the tree, and a gate
    /// sub-cgroup is a descendant of the harness's. The root cgroup is
    /// never membership: every lane and every kernel thread shares it.
    /// A background child that was re-parented (double fork, setsid)
    /// away from the harness is then live scoped evidence, and the
    /// counted work is not called phantom.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scoped_live: Vec<u32>,
    /// The harness's cgroup could not be read as a cgroup path (#2225):
    /// a shell the tree cannot find is then unverified, never phantom.
    #[serde(default, skip_serializing_if = "is_false")]
    pub cgroup_unreadable: bool,
    /// The scope cannot be proven empty (#3048): the harness or a
    /// process still in its tree is in the root cgroup, or its cgroup
    /// could not be read, so work re-parented out of that process
    /// would sit in no scope this sample can name. Checked after any
    /// live scoped evidence, and no restart is ever suggested from it.
    #[serde(default, skip_serializing_if = "is_false")]
    pub scope_unverified: bool,
}

impl WorkSample {
    /// The tool commands (not gate steps).
    pub fn tools(&self) -> impl Iterator<Item = &WorkItem> {
        self.items.iter().filter(|item| item.step.is_none())
    }

    /// The running gate steps.
    pub fn steps(&self) -> impl Iterator<Item = &WorkItem> {
        self.items.iter().filter(|item| item.step.is_some())
    }
}

fn bounded(text: &str) -> String {
    let text: String = text.chars().take(COMMAND_CHARS).collect();
    text.trim().to_owned()
}

/// The program name an argument names, without its directory.
fn program_name(program: &str) -> &str {
    program.rsplit('/').next().unwrap_or(program)
}

/// A process's arguments: its true argument vector when one can be
/// read, else the joined command line split on whitespace (#3048).
/// A readable vector decides alone, however the joined line reads:
/// its spaces invent boundaries, so a script argument can draw a
/// `-c` no shell was given and a path holding a space can hide one.
fn arguments(view: &dyn ProcView, pid: u32) -> Option<Vec<String>> {
    if let Some(argv) = view.argv(pid).filter(|argv| !argv.is_empty()) {
        return Some(argv);
    }
    view.cmdline(pid)
        .map(|command| command.split_whitespace().map(str::to_owned).collect())
        .filter(|words: &Vec<String>| !words.is_empty())
}

/// Whether arguments are a shell running a command string: how Codex, Claude Code and Muse
/// run a tool command (`bash -lc '...'`, `/bin/bash -c ...`, `sh -c ...`).
///
/// Options are read as a shell reads them (#3048), not searched for a
/// `c` among the first words. Reading stops at the first non-option,
/// which is the command string only when a `c` option came before it
/// and a script otherwise, so `bash script.sh -c later` is no tool.
/// An `-o` or `-O` in a cluster takes a following argument as its
/// value, however that argument is spelled, and the long options
/// that name a file or an emulation do the same, so `bash -O extglob
/// -o pipefail -c gate` is a tool and `bash --rcfile -c gate` is not.
/// A `c` with no command after the options runs nothing.
fn tool_shell(args: &[String]) -> bool {
    let Some(program) = args.first() else {
        return false;
    };
    if !matches!(program_name(program), "sh" | "bash" | "zsh" | "dash") {
        return false;
    }
    let mut command = false;
    let mut index = 1;
    while let Some(token) = args.get(index) {
        if token == "--" || token == "-" {
            // What follows is the command string a `c` asked for, or
            // a script or standard input without one.
            return command && index + 1 < args.len();
        }
        if token.starts_with("--") {
            index += 1;
            if matches!(token.as_str(), "--rcfile" | "--init-file" | "--emulate") {
                index += 1;
            }
            continue;
        }
        let mut characters = token.chars();
        let sign = characters.next();
        let cluster: Vec<char> = characters.collect();
        if !matches!(sign, Some('-' | '+'))
            || cluster.is_empty()
            || !cluster.iter().all(char::is_ascii_alphabetic)
        {
            // The first non-option: a command string, or a script.
            return command;
        }
        command |= cluster.contains(&'c');
        let values = cluster
            .iter()
            .filter(|option| matches!(option, 'o' | 'O'))
            .count();
        index += 1 + values;
    }
    false
}

struct Table {
    by_pid: BTreeMap<u32, ProcInfo>,
    children: BTreeMap<u32, Vec<u32>>,
}

impl Table {
    fn new(processes: Vec<ProcInfo>) -> Self {
        let mut children: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
        for process in &processes {
            children.entry(process.ppid).or_default().push(process.pid);
        }
        for children in children.values_mut() {
            children.sort_unstable();
            children.dedup();
        }
        Self {
            by_pid: processes.into_iter().map(|row| (row.pid, row)).collect(),
            children,
        }
    }

    fn subtree(&self, root: u32) -> Vec<u32> {
        let mut out = Vec::new();
        let mut stack = vec![root];
        while let Some(pid) = stack.pop() {
            if !self.by_pid.contains_key(&pid) || out.contains(&pid) {
                continue;
            }
            out.push(pid);
            if let Some(children) = self.children.get(&pid) {
                stack.extend(children.iter().rev());
            }
        }
        out
    }
}

/// One `/proc/locks` row: its index, whether it waits (`->`), the owner PID, and the file.
fn lock_rows(text: &str) -> Vec<(String, bool, u32, String)> {
    text.lines()
        .filter_map(|line| {
            let (index, rest) = line.split_once(':')?;
            let mut words: Vec<&str> = rest.split_whitespace().collect();
            let waiting = words.first() == Some(&"->");
            if waiting {
                words.remove(0);
            }
            // CLASS MODE ACCESS PID MAJ:MIN:INODE START END
            let pid = words.get(3)?.parse().ok()?;
            Some((
                index.trim().to_owned(),
                waiting,
                pid,
                (*words.get(4)?).to_owned(),
            ))
        })
        .collect()
}

/// Why the processes in `pids` sleep, as one clause, or `None` when one of them runs.
fn waits_on(view: &dyn ProcView, table: &Table, pids: &[u32], locks: &str) -> Option<String> {
    if pids.is_empty() {
        return Some("has no live process".to_owned());
    }
    if pids
        .iter()
        .any(|pid| table.by_pid.get(pid).is_some_and(|row| row.state == 'R'))
    {
        return None;
    }
    let named = |pid: u32| {
        format!(
            "`{}` (PID {pid})",
            view.cmdline(pid)
                .map_or_else(|| "?".to_owned(), |text| bounded(&text))
        )
    };
    // The waiting process is the sampled tool or step itself, so it
    // keeps its bounded label. A lock holder can be any process on
    // the host, so it is always named by pid, comm and, for an
    // agentctl process, its derived action (#2290) — no tree
    // membership is proved, and its command line never appears.
    let holder_named = |pid: u32| {
        crate::lock_wait::who(&crate::lock_wait::report_for(
            u64::from(pid),
            view.comm(pid),
            view.argv(pid).as_deref(),
        ))
    };
    let rows = lock_rows(locks);
    // Lower rank wins: the most specific cause anywhere in the tree explains it.
    let mut best: Option<(u8, String)> = None;
    let mut offer = |rank: u8, text: String| {
        if best.as_ref().is_none_or(|(old, _)| rank < *old) {
            best = Some((rank, text));
        }
    };
    for &pid in pids {
        let state = table.by_pid.get(&pid).map_or('?', |row| row.state);
        if let Some((index, _, _, file)) = rows
            .iter()
            .find(|(_, waiting, owner, _)| *waiting && *owner == pid)
        {
            let holder = rows
                .iter()
                .find(|(other, waiting, _, other_file)| {
                    other == index && !waiting && other_file == file
                })
                .map(|(_, _, holder, _)| *holder);
            let path = view
                .fds(pid)
                .into_iter()
                .find(|fd| fd.lock_id.as_deref() == Some(file.as_str()))
                .map_or_else(|| file.clone(), |fd| fd.target);
            offer(
                0,
                match holder {
                    Some(holder) => format!(
                        "{} waits on a file lock on {path} held by {}",
                        named(pid),
                        holder_named(holder)
                    ),
                    None => format!("{} waits on a file lock on {path}", named(pid)),
                },
            );
            continue;
        }
        let wchan = view.wchan(pid).unwrap_or_default();
        let fds = || view.fds(pid);
        if state == 'Z' {
            offer(8, format!("{} exited and was not reaped", named(pid)));
        } else if state == 'T' || state == 't' {
            // A stopped process sleeps in no kernel function and
            // moves again only when continued; `t` is a tracing stop.
            offer(
                2,
                format!(
                    "{} is stopped{}",
                    named(pid),
                    if state == 't' { " for tracing" } else { "" }
                ),
            );
        } else if wchan.contains("lock_inode_wait") || wchan.contains("flock") {
            offer(1, format!("{} waits on a file lock", named(pid)));
        } else if wchan.contains("tty_read") || wchan.contains("n_tty") {
            let tty = fds()
                .into_iter()
                .find(|fd| fd.fd == 0)
                .map_or_else(|| "its terminal".to_owned(), |fd| fd.target);
            offer(2, format!("{} waits for input on {tty}", named(pid)));
        } else if wchan.contains("unix_") {
            // A unix stream is a local peer, never the network (#3048).
            offer(3, format!("{} waits on a unix socket", named(pid)));
        } else if [
            "inet_csk_accept",
            "tcp_recvmsg",
            "udp_recvmsg",
            "wait_for_connect",
        ]
        .iter()
        .any(|name| wchan.contains(name))
        {
            offer(3, format!("{} waits on a network socket", named(pid)));
        } else if ["sk_wait_data", "sk_stream_wait", "skb_wait"]
            .iter()
            .any(|name| wchan.contains(name))
        {
            // The generic socket waits name no family.
            offer(3, format!("{} waits on a socket", named(pid)));
        } else if ["ep_poll", "do_sys_poll", "do_select", "poll_schedule"]
            .iter()
            .any(|name| wchan.contains(name))
        {
            let sockets = fds()
                .iter()
                .filter(|fd| fd.target.starts_with("socket:"))
                .count();
            if sockets > 0 {
                offer(
                    3,
                    format!("{} waits on a socket ({sockets} open)", named(pid)),
                );
            } else {
                offer(6, format!("{} is polling for an event", named(pid)));
            }
        } else if wchan.contains("pipe_read")
            || wchan.contains("pipe_write")
            || wchan.contains("pipe_wait")
        {
            offer(4, format!("{} waits on a pipe", named(pid)));
        } else if state == 'D' {
            offer(
                5,
                format!(
                    "{} is in uninterruptible I/O ({})",
                    named(pid),
                    if wchan.is_empty() { "?" } else { &wchan }
                ),
            );
        } else if wchan.contains("futex") {
            offer(7, format!("{} waits on a futex inside itself", named(pid)));
        } else if wchan.contains("nanosleep") || wchan.contains("clock_nanosleep") {
            offer(7, format!("{} is sleeping", named(pid)));
        } else if wchan.contains("do_wait") || wchan.contains("wait4") {
            // A parent waiting on its child explains nothing; the child does.
            offer(9, format!("{} waits for a child process", named(pid)));
        } else {
            offer(
                8,
                format!(
                    "{} sleeps in {}",
                    named(pid),
                    if wchan.is_empty() {
                        "the kernel"
                    } else {
                        &wchan
                    }
                ),
            );
        }
    }
    best.map(|(_, text)| text)
}

/// One canonical journal start: a naming hint for one live child.
#[derive(Clone, Debug, PartialEq)]
struct JournalStart {
    step: String,
    started_at: Option<f64>,
}

/// A journal PID as the runner writes it (#3048): a positive `u32`,
/// a plain decimal string without a sign or a leading zero, or a JSON
/// integer. A float, `-1`, `300.9`, `0300` and `4294967296` name no
/// process, where a trip through `f64` once rooted a neighbour, step
/// zero, or the largest PID there is.
fn journal_pid(value: &serde_json::Value) -> Option<u32> {
    if let Some(text) = value.as_str() {
        if text.is_empty()
            || text.starts_with('0')
            || !text.bytes().all(|byte| byte.is_ascii_digit())
        {
            return None;
        }
        return text.parse::<u32>().ok().filter(|pid| *pid > 0);
    }
    u32::try_from(value.as_u64()?).ok().filter(|pid| *pid > 0)
}

/// A finite non-negative time, or none (#3048): `inf`, `NaN` and a
/// negative journal stamp date nothing, and an uncountable process
/// start does not either.
fn valid_time(time: Option<f64>) -> Option<f64> {
    time.filter(|time| time.is_finite() && *time >= 0.0)
        .map(|time| if time == 0.0 { 0.0 } else { time })
}

/// A journal step name that can stand in a notice: present, and no
/// control character in it.
fn journal_step(value: &serde_json::Value) -> Option<&str> {
    value
        .as_str()
        .filter(|step| !step.trim().is_empty() && !step.chars().any(char::is_control))
}

/// The canonical starts one journal still names, by PID (#3048). A
/// `step_end` carries no PID, so it takes back every earlier start
/// of its name: one end after a name started twice proves neither
/// child, and both stay live and unnamed rather than vanishing. A
/// start after the end is a new run. Test boundaries, malformed
/// records and a tail that lost every start name nothing here, and
/// the live children are the steps either way.
fn journal_starts(journal: &str) -> Vec<(u32, JournalStart)> {
    let mut starts: Vec<(u32, JournalStart)> = Vec::new();
    for line in journal.lines() {
        let Ok(record) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        let Some(step) = journal_step(&record["step"]) else {
            continue;
        };
        match record["event"].as_str() {
            Some("step_start") => {
                let Some(pid) = journal_pid(&record["pid"]) else {
                    continue;
                };
                starts.push((
                    pid,
                    JournalStart {
                        step: step.to_owned(),
                        started_at: valid_time(
                            record["ts"]
                                .as_str()
                                .and_then(|text| text.parse::<f64>().ok())
                                .or_else(|| record["ts"].as_f64()),
                        ),
                    },
                ));
            }
            Some("step_end") => starts.retain(|(_, start)| start.step != step),
            _ => {}
        }
    }
    starts
}

/// The unambiguous naming hints a runner's own journals give (#3048):
/// only a journal that runner keeps open is read, so a `tail -f` of
/// somebody else's journal names nothing, and a PID two starts name
/// or date differently is ambiguous and keeps the unnamed fallback.
/// An identical start repeated is one hint.
fn runner_hints(view: &dyn ProcView, runner: u32) -> BTreeMap<u32, JournalStart> {
    let journals: BTreeSet<String> = view
        .fds(runner)
        .into_iter()
        .map(|fd| fd.target)
        .filter(|target| target.ends_with("/journal.jsonl"))
        .collect();
    let mut candidates: BTreeMap<u32, Vec<JournalStart>> = BTreeMap::new();
    for journal in journals {
        let Some(text) = view.read_tail(Path::new(&journal), JOURNAL_TAIL_BYTES) else {
            continue;
        };
        for (pid, start) in journal_starts(&text) {
            let named = candidates.entry(pid).or_default();
            if !named.contains(&start) {
                named.push(start);
            }
        }
    }
    candidates
        .into_iter()
        .filter_map(|(pid, mut named)| (named.len() == 1).then(|| (pid, named.remove(0))))
        .collect()
}

/// Whether a process is the suite's step runner, by its own arguments
/// (#3048), whose steps are its children. An interpreter edition is
/// named by its script or module: a script merely given the runner's
/// name as an argument, and an interpreter `-c`, do not name it.
fn step_runner(view: &dyn ProcView, pid: u32) -> bool {
    let Some(args) = arguments(view, pid) else {
        return false;
    };
    let Some(program) = args.first() else {
        return false;
    };
    let name = program_name(program);
    if name == "dagrun" {
        return true;
    }
    let python = name.strip_prefix("python").is_some_and(|rest| {
        rest.is_empty()
            || (rest
                .chars()
                .next()
                .is_some_and(|first| first.is_ascii_digit())
                && rest.chars().all(|c| c.is_ascii_alphanumeric() || c == '.'))
    });
    if !python {
        return false;
    }
    let mut index = 1;
    while let Some(token) = args.get(index) {
        if token == "--" {
            index += 1;
            break;
        }
        if token.starts_with("--") {
            index += 1 + usize::from(token == "--check-hash-based-pycs");
            continue;
        }
        let Some(cluster) = token.strip_prefix('-').filter(|rest| !rest.is_empty()) else {
            break;
        };
        let mut consumed = 1;
        for (at, option) in cluster.char_indices() {
            let rest = &cluster[at + option.len_utf8()..];
            match option {
                'm' => {
                    let module = if rest.is_empty() {
                        args.get(index + 1).map(String::as_str)
                    } else {
                        Some(rest)
                    };
                    return matches!(module, Some("dagrun" | "dagrun.__main__"));
                }
                'c' => return false,
                'W' | 'X' | 'Q' => {
                    consumed += usize::from(rest.is_empty());
                    break;
                }
                _ => {}
            }
        }
        index += consumed;
    }
    args.get(index).is_some_and(|script| {
        program_name(script) == "dagrun"
            || (program_name(script) == "__main__.py"
                && script
                    .rsplit('/')
                    .nth(1)
                    .is_some_and(|parent| parent == "dagrun"))
    })
}

/// What one process's cgroup proves about its scope (#3048).
enum Scope {
    /// A non-root cgroup path, as the kernel spells it.
    Named(String),
    /// The root cgroup, which names no lane at all.
    Root,
    /// No cgroup, or text that is no cgroup path.
    Unreadable,
}

fn scope_of(cgroup: Option<&str>) -> Scope {
    let Some(cgroup) = cgroup.filter(|cgroup| cgroup.starts_with('/')) else {
        return Scope::Unreadable;
    };
    let cgroup = cgroup.trim_end_matches('/');
    if cgroup.is_empty() {
        return Scope::Root;
    }
    if cgroup
        .split('/')
        .skip(1)
        .any(|part| part.is_empty() || part == "." || part == "..")
    {
        return Scope::Unreadable;
    }
    Scope::Named(cgroup.to_owned())
}

/// Sample what runs under the harness process `harness` (whose start time must be
/// `harness_start` when given, so a reused PID is not read): every tool command and every
/// running gate step. `None` when the harness is not alive.
#[must_use]
pub fn sample(view: &dyn ProcView, harness: u32, harness_start: Option<u64>) -> Option<WorkSample> {
    let table = Table::new(view.processes());
    let root = table.by_pid.get(&harness)?;
    if harness_start.is_some_and(|start| start != root.start_ticks) {
        return None;
    }
    // Tool roots: the first shells running a command string on each
    // path down from the harness. A torn `/proc` read can draw a
    // cycle, so the walk keeps a visited set as the subtree does
    // (#3048), and the harness itself is never a tool.
    let mut roots = Vec::new();
    let mut visited: BTreeSet<u32> = BTreeSet::from([harness]);
    let mut stack: Vec<u32> = table.children.get(&harness).cloned().unwrap_or_default();
    while let Some(pid) = stack.pop() {
        if !visited.insert(pid) || !table.by_pid.contains_key(&pid) {
            continue;
        }
        if arguments(view, pid).is_some_and(|args| tool_shell(&args)) {
            roots.push(pid);
        } else if let Some(children) = table.children.get(&pid) {
            stack.extend(children);
        }
    }
    roots.sort_unstable();
    let locks = view.locks();
    let measure = |pids: &[u32]| {
        let cpu = pids
            .iter()
            .filter_map(|pid| table.by_pid.get(pid))
            .map(|row| row.cpu_ticks)
            .fold(0_u64, u64::saturating_add);
        let io = pids
            .iter()
            .filter_map(|pid| view.io_bytes(*pid))
            .fold(0_u64, u64::saturating_add);
        (cpu, io)
    };
    let mut items = Vec::new();
    let mut runners = BTreeSet::new();
    for root in roots {
        let pids = table.subtree(root);
        let (cpu_ticks, io_bytes) = measure(&pids);
        for &pid in &pids {
            if table.by_pid.get(&pid).is_some_and(|row| row.state != 'Z') && step_runner(view, pid)
            {
                runners.insert(pid);
            }
        }
        items.push(WorkItem {
            key: format!("tool:{root}:{}", table.by_pid[&root].start_ticks),
            step: None,
            root: Some(root),
            command: view
                .cmdline(root)
                .map_or_else(String::new, |command| bounded(&command)),
            processes: pids.len(),
            cpu_ticks,
            io_bytes,
            started_at: None,
            waits_on: waits_on(view, &table, &pids, &locks),
        });
    }
    // Live processes are authority and a journal is a naming hint
    // (#3048). Only a dagrun in a tool tree supplies steps, and its
    // non-zombie direct children are the steps whether or not a
    // journal is open: a journal tail holding only test boundaries, a
    // same-name end, a dead, foreign, harness or malformed PID and a
    // `tail -f` holder can then neither invent a step out of another
    // lane's counters and command line nor lose a live one. A child
    // an unambiguous start for its PID names takes that name and
    // date, else the unnamed fallback a runner with no journal
    // always had. One child is one step, however a torn table lists
    // it, so item keys are unique and a duplicate can never hold the
    // stall clock reset.
    let mut steps = Vec::new();
    let mut seen_steps = BTreeSet::new();
    for runner in runners {
        let hints = runner_hints(view, runner);
        for &child in table.children.get(&runner).into_iter().flatten() {
            let Some(row) = table.by_pid.get(&child) else {
                continue;
            };
            if row.state == 'Z' || !seen_steps.insert(child) {
                continue;
            }
            let pids = table.subtree(child);
            let (cpu_ticks, io_bytes) = measure(&pids);
            let start = row.start_ticks;
            let command = view
                .cmdline(child)
                .map_or_else(String::new, |command| bounded(&command));
            let (step, started_at) = match hints.get(&child) {
                Some(hint) => (hint.step.clone(), hint.started_at),
                None => (
                    format!("`{command}` (PID {child})"),
                    valid_time(view.started_at(start)),
                ),
            };
            steps.push(WorkItem {
                key: format!("step:{child}:{start}"),
                step: Some(step),
                root: Some(child),
                command,
                processes: pids.len(),
                cpu_ticks,
                io_bytes,
                started_at,
                waits_on: waits_on(view, &table, &pids, &locks),
            });
        }
    }
    steps.sort_by(|left, right| left.step.cmp(&right.step).then(left.key.cmp(&right.key)));
    items.extend(steps);
    // Background work that left the tree (#2225, #3048): a child the
    // harness's shell double-forked or setsid'd away is re-parented
    // out of the subtree above, but it keeps a cgroup a process still
    // in the tree names — the harness's own, a sandbox scope its real
    // child runs in, or a gate sub-cgroup under either — or usually
    // the harness's session. The root cgroup is never membership, and
    // a tree process in it, or with no readable cgroup, leaves the
    // scope unverified rather than empty.
    let in_tree: BTreeSet<u32> = table.subtree(harness).into_iter().collect();
    let mut scopes = BTreeSet::new();
    let mut cgroup_unreadable = false;
    let mut scope_unverified = false;
    for &pid in &in_tree {
        match scope_of(view.cgroup(pid).as_deref()) {
            Scope::Named(cgroup) => {
                scopes.insert(cgroup);
            }
            Scope::Root => scope_unverified = true,
            Scope::Unreadable => {
                scope_unverified = true;
                cgroup_unreadable |= pid == harness;
            }
        }
    }
    let mut scoped_live: Vec<u32> = table
        .by_pid
        .values()
        .filter(|row| !in_tree.contains(&row.pid) && row.state != 'Z')
        .filter(|row| {
            (root.session != 0 && row.session == root.session)
                || (!scopes.is_empty()
                    && matches!(scope_of(view.cgroup(row.pid).as_deref()), Scope::Named(ref cgroup)
                    if scopes.iter().any(|scope| {
                        cgroup == scope
                            || cgroup
                                .strip_prefix(scope.as_str())
                                .is_some_and(|rest| rest.starts_with('/'))
                    })))
        })
        .map(|row| row.pid)
        .collect();
    scoped_live.sort_unstable();
    Some(WorkSample {
        items,
        scoped_live,
        cgroup_unreadable,
        scope_unverified,
    })
}

/// The p95 duration of each gate step in a recorded timing history (#27
/// cross-runner-test-timing): the step runner's per-step profile CSV, `step` and `elapsed_s`
/// columns.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct StepHistory {
    durations: BTreeMap<String, Vec<f64>>,
}

/// Split one CSV row, honouring double quotes.
fn csv_fields(line: &str) -> Vec<String> {
    let mut fields = Vec::new();
    let mut field = String::new();
    let mut quoted = false;
    let mut characters = line.chars().peekable();
    while let Some(character) = characters.next() {
        match character {
            '"' if quoted && characters.peek() == Some(&'"') => {
                field.push('"');
                characters.next();
            }
            '"' => quoted = !quoted,
            ',' if !quoted => fields.push(std::mem::take(&mut field)),
            _ => field.push(character),
        }
    }
    fields.push(field);
    fields
}

/// Whether one profile row is a timing measurement rather than a
/// record of a failed step (#3048), the step runner's own rule: an
/// explicitly falsy `ok`, a nonzero parseable `returncode`, an
/// affirmative `timed_out` or `cpu_timed_out`, or positive
/// `oom_kills` rejects it. Silence is accepted, because a store may
/// carry no verdict columns at all. A timed-out duration is the
/// moment the guard fired and a fast failure is how long dying
/// takes; neither is how long the work takes, so one made
/// over-expected first false and then suppressed for an hour.
/// Agentctl has no step-runner dependency, so this is a small local
/// copy of that rule, not a new dependency.
fn row_is_measurement(cell: &dyn Fn(&str) -> Option<String>) -> bool {
    if let Some(ok) = cell("ok") {
        let ok = ok.trim().to_ascii_lowercase();
        if !ok.is_empty() && !matches!(ok.as_str(), "true" | "1" | "yes") {
            return false;
        }
    }
    if cell("returncode")
        .and_then(|value| value.trim().parse::<i64>().ok())
        .is_some_and(|code| code != 0)
    {
        return false;
    }
    let truthy = |value: Option<String>| {
        matches!(
            value
                .map(|value| value.trim().to_ascii_lowercase())
                .as_deref(),
            Some("true" | "1" | "yes")
        )
    };
    if truthy(cell("timed_out")) || truthy(cell("cpu_timed_out")) {
        return false;
    }
    !cell("oom_kills")
        .and_then(|value| value.trim().parse::<i64>().ok())
        .is_some_and(|kills| kills > 0)
}

impl StepHistory {
    /// Add every measurement row of one profile CSV; a file without
    /// `step` and `elapsed_s` adds nothing, and a byte order mark
    /// before the header is the writer's, not a column name (#3048).
    pub fn add_csv(&mut self, text: &str) {
        let _ = self.add_lines(text.lines().map(|line| Ok(line.to_owned())));
    }

    /// [`Self::add_csv`] over lines as they are read, so a recorded
    /// history is streamed rather than held whole (#3048). No size
    /// cap is invented: an operator's history may be large.
    fn add_lines(&mut self, mut lines: impl Iterator<Item = io::Result<String>>) -> io::Result<()> {
        let Some(header) = lines.next() else {
            return Ok(());
        };
        let header = header?;
        let header = csv_fields(header.strip_prefix('\u{feff}').unwrap_or(&header));
        let columns: BTreeMap<&str, usize> = [
            "step",
            "elapsed_s",
            "ok",
            "returncode",
            "timed_out",
            "cpu_timed_out",
            "oom_kills",
        ]
        .into_iter()
        .filter_map(|name| {
            header
                .iter()
                .position(|field| field == name)
                .map(|at| (name, at))
        })
        .collect();
        let (Some(&step), Some(&elapsed)) = (columns.get("step"), columns.get("elapsed_s")) else {
            // Still read the file out, so damage in it is reported
            // rather than a header alone deciding it was fine.
            for line in lines {
                line?;
            }
            return Ok(());
        };
        for line in lines {
            let fields = csv_fields(&line?);
            let (Some(name), Some(seconds)) = (fields.get(step), fields.get(elapsed)) else {
                continue;
            };
            let cell = |name: &str| columns.get(name).and_then(|at| fields.get(*at)).cloned();
            if !row_is_measurement(&cell) {
                continue;
            }
            if let Ok(seconds) = seconds.parse::<f64>() {
                if seconds.is_finite() && seconds >= 0.0 && !name.is_empty() {
                    self.durations
                        .entry(name.clone())
                        .or_default()
                        .push(seconds);
                }
            }
        }
        Ok(())
    }

    /// Load each file in `paths`; one that cannot be read is skipped
    /// and reported on stderr. Each is opened without blocking and
    /// required regular through its descriptor, then streamed (#3048),
    /// so a pipe where a history should be hangs no watcher start. A
    /// file that fails part way adds nothing, as a whole-file read
    /// that failed did, and a proved neighbour still loads.
    #[must_use]
    pub fn load(paths: &[PathBuf]) -> Self {
        let mut history = Self::default();
        for path in paths {
            let mut one = Self::default();
            let read =
                open_regular(path).and_then(|file| one.add_lines(BufReader::new(file).lines()));
            match read {
                Ok(()) => {
                    for (step, durations) in one.durations {
                        history.durations.entry(step).or_default().extend(durations);
                    }
                }
                Err(error) => eprintln!(
                    "agentctl watch-agents: step history {}: {error}",
                    path.display()
                ),
            }
        }
        history
    }

    /// The nearest-rank p95 of `step` and how many runs it rests on, once there are
    /// [`MIN_HISTORY_SAMPLES`] of them.
    #[must_use]
    pub fn p95(&self, step: &str) -> Option<(f64, usize)> {
        let mut samples = self.durations.get(step)?.clone();
        if samples.len() < MIN_HISTORY_SAMPLES {
            return None;
        }
        samples.sort_by(f64::total_cmp);
        let rank = (samples.len() * 95).div_ceil(100).max(1);
        Some((samples[rank - 1], samples.len()))
    }
}

#[cfg(test)]
pub(crate) mod fake {
    //! A fake `/proc` for tests: processes, wait channels, descriptors, locks and files.
    use super::*;

    #[derive(Clone, Debug, Default)]
    pub struct FakeProc {
        pub processes: Vec<ProcInfo>,
        pub io: BTreeMap<u32, u64>,
        pub wchan: BTreeMap<u32, String>,
        pub cmdline: BTreeMap<u32, String>,
        /// Kernel name per process (#2290); `spawn` derives it from
        /// the command's first word, as the kernel names a process.
        pub comm: BTreeMap<u32, String>,
        /// True argument boundaries, only where a test sets them
        /// (#2290); never split out of the joined command string.
        pub argv: BTreeMap<u32, Vec<String>>,
        pub fds: BTreeMap<u32, Vec<FdTarget>>,
        pub locks: String,
        pub files: BTreeMap<String, String>,
        /// Cgroup path per process (#2225); unlisted processes share the
        /// default scope, and `unreadable` ones answer `None`.
        pub cgroups: BTreeMap<u32, String>,
        /// Processes whose cgroup cannot be read (#2225).
        pub cgroup_unreadable: BTreeSet<u32>,
    }

    impl FakeProc {
        /// Add a process sleeping (`S`) or in state `state`. The session
        /// is inherited from the parent when it was spawned first, as
        /// the kernel keeps it; a parentless process leads its own.
        pub fn spawn(&mut self, pid: u32, ppid: u32, state: char, command: &str) -> &mut Self {
            let session = self
                .processes
                .iter()
                .find(|row| row.pid == ppid)
                .map_or(pid, |parent| parent.session);
            self.processes.push(ProcInfo {
                pid,
                ppid,
                state,
                cpu_ticks: 0,
                start_ticks: u64::from(pid) * 10,
                session,
            });
            self.cmdline.insert(pid, command.to_owned());
            if let Some(name) = command
                .split_whitespace()
                .next()
                .and_then(|first| Path::new(first).file_name())
                .and_then(|name| name.to_str())
            {
                // The kernel's visible comm limit, 15 characters.
                self.comm.insert(pid, name.chars().take(15).collect());
            }
            self
        }

        /// Give a spawned process true argument boundaries (#2290),
        /// which a joined command string cannot carry.
        pub fn with_argv(&mut self, pid: u32, argv: &[&str]) -> &mut Self {
            self.argv
                .insert(pid, argv.iter().map(|item| (*item).to_owned()).collect());
            self
        }

        /// Make a spawned process's comm unreadable, as a vanished
        /// holder's is (#2290).
        pub fn comm_unreadable(&mut self, pid: u32) -> &mut Self {
            self.comm.remove(&pid);
            self
        }

        /// Put a spawned process in its own session, as `setsid` does (#2225).
        pub fn setsid(&mut self, pid: u32) -> &mut Self {
            if let Some(row) = self.processes.iter_mut().find(|row| row.pid == pid) {
                row.session = pid;
            }
            self
        }

        /// Move a spawned process into cgroup `path` (#2225).
        pub fn in_cgroup(&mut self, pid: u32, path: &str) -> &mut Self {
            self.cgroups.insert(pid, path.to_owned());
            self
        }

        /// Make a spawned process's cgroup unreadable (#2225).
        pub fn cgroup_unreadable(&mut self, pid: u32) -> &mut Self {
            self.cgroup_unreadable.insert(pid);
            self
        }

        pub fn burn(&mut self, pid: u32, ticks: u64) -> &mut Self {
            if let Some(row) = self.processes.iter_mut().find(|row| row.pid == pid) {
                row.cpu_ticks += ticks;
            }
            self
        }

        pub fn sleep_in(&mut self, pid: u32, wchan: &str) -> &mut Self {
            self.wchan.insert(pid, wchan.to_owned());
            self
        }

        pub fn open(&mut self, pid: u32, fd: u32, target: &str, lock: Option<&str>) -> &mut Self {
            self.fds.entry(pid).or_default().push(FdTarget {
                fd,
                target: target.to_owned(),
                lock_id: lock.map(str::to_owned),
            });
            self
        }
    }

    impl ProcView for FakeProc {
        fn processes(&self) -> Vec<ProcInfo> {
            self.processes.clone()
        }
        fn io_bytes(&self, pid: u32) -> Option<u64> {
            Some(self.io.get(&pid).copied().unwrap_or(0))
        }
        fn wchan(&self, pid: u32) -> Option<String> {
            self.wchan.get(&pid).cloned()
        }
        fn cmdline(&self, pid: u32) -> Option<String> {
            self.cmdline.get(&pid).cloned()
        }
        fn comm(&self, pid: u32) -> Option<String> {
            self.comm.get(&pid).cloned()
        }
        fn argv(&self, pid: u32) -> Option<Vec<String>> {
            self.argv.get(&pid).cloned()
        }
        fn fds(&self, pid: u32) -> Vec<FdTarget> {
            self.fds.get(&pid).cloned().unwrap_or_default()
        }
        fn locks(&self) -> String {
            self.locks.clone()
        }
        fn read_tail(&self, path: &Path, _limit: u64) -> Option<String> {
            self.files.get(path.to_str()?).cloned()
        }
        fn cgroup(&self, pid: u32) -> Option<String> {
            if self.cgroup_unreadable.contains(&pid) {
                return None;
            }
            Some(
                self.cgroups
                    .get(&pid)
                    .cloned()
                    .unwrap_or_else(|| "/scope".to_owned()),
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fake::FakeProc;
    use super::*;

    /// A harness (PID 100) with an MCP server child (not a tool) and one tool shell (200).
    fn harness() -> FakeProc {
        let mut proc = FakeProc::default();
        proc.spawn(100, 1, 'S', "claude --model opus")
            .spawn(150, 100, 'S', "node /opt/mcp/server.js")
            .spawn(200, 100, 'S', "/bin/bash -c cargo build --release");
        proc
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("work-state-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn make_fifo(path: &Path) {
        let name = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: `name` is a valid NUL-terminated path; mkfifo only
        // creates the node.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0, "mkfifo");
    }

    /// On a thread, so a pipe or cycle regression fails a test
    /// instead of hanging the suite.
    fn without_hanging<T: Send + 'static>(
        what: &str,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> T {
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = sender.send(work());
        });
        receiver
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap_or_else(|_| panic!("{what} must not hang"))
    }

    #[test]
    fn a_reparented_background_child_in_the_harness_scope_is_scoped_live() {
        // #2225: the background shell double-forked and exited; its long
        // child was re-parented to init, out of the harness tree, but it
        // stayed in the harness's cgroup. The tree finds no tool, yet the
        // child is live background work the phantom check must find.
        let mut proc = FakeProc::default();
        proc.spawn(100, 1, 'S', "claude");
        proc.spawn(300, 1, 'S', "node await-remote-build");
        let seen = sample(&proc, 100, None).unwrap();
        assert!(seen.tools().next().is_none(), "{seen:?}");
        assert_eq!(seen.scoped_live, [300]);
        assert!(!seen.cgroup_unreadable);
        // A setsid child leads its own session; the cgroup still holds it.
        proc.setsid(300);
        let seen = sample(&proc, 100, None).unwrap();
        assert_eq!(seen.scoped_live, [300]);
        // A re-parented child in the harness's session counts too, even
        // in another cgroup.
        let mut by_session = FakeProc::default();
        by_session.spawn(100, 1, 'S', "claude");
        by_session
            .spawn(300, 1, 'S', "node await-remote-build")
            .in_cgroup(300, "/elsewhere");
        // Spawned parentless, 300 leads its own session; move it into the
        // harness's session (100), as a double fork without setsid keeps it.
        if let Some(row) = by_session.processes.iter_mut().find(|row| row.pid == 300) {
            row.session = 100;
        }
        let seen = sample(&by_session, 100, None).unwrap();
        assert_eq!(seen.scoped_live, [300]);
        // Truly nothing in tree, cgroup, or session: no scoped evidence,
        // and the scope read fine (the phantom case itself).
        let mut gone = FakeProc::default();
        gone.spawn(100, 1, 'S', "claude");
        let seen = sample(&gone, 100, None).unwrap();
        assert!(seen.scoped_live.is_empty());
        assert!(!seen.cgroup_unreadable);
        // An unreadable harness cgroup is marked, never read as empty.
        gone.cgroup_unreadable(100);
        let seen = sample(&gone, 100, None).unwrap();
        assert!(seen.scoped_live.is_empty());
        assert!(seen.cgroup_unreadable);
    }

    #[test]
    fn stat_lines_parse_even_with_parentheses_in_the_name() {
        let line = "4242 (tool (x)) S 1 4242 4242 0 -1 4194304 150 0 0 0 7 3 0 0 20 0 1 0 555 0";
        let info = parse_stat(4242, line).unwrap();
        assert_eq!(
            (info.state, info.ppid, info.cpu_ticks, info.start_ticks),
            ('S', 1, 10, 555)
        );
    }

    #[test]
    fn tool_shells_are_found_and_other_children_are_not() {
        let mut proc = harness();
        proc.spawn(201, 200, 'R', "cargo build --release")
            .burn(201, 500);
        let seen = sample(&proc, 100, Some(1000)).unwrap();
        assert_eq!(seen.items.len(), 1);
        let tool = &seen.items[0];
        assert_eq!(tool.key, "tool:200:2000");
        assert_eq!(tool.command, "/bin/bash -c cargo build --release");
        assert_eq!((tool.processes, tool.cpu_ticks), (2, 500));
        assert_eq!(tool.waits_on, None, "a running process is not waiting");
        assert!(
            sample(&proc, 100, Some(1)).is_none(),
            "a reused harness PID is not read"
        );
        assert!(sample(&proc, 999, None).is_none());
    }

    /// The harness tool asleep on a file lock held by PID 900, whose
    /// joined command string is `holder`.
    fn lock_waiter(holder: &str) -> FakeProc {
        let mut proc = harness();
        proc.spawn(201, 200, 'S', "cargo build --release")
            .sleep_in(200, "do_wait")
            .sleep_in(201, "locks_lock_inode_wait")
            .open(201, 3, "/work/target/release/.cargo-lock", Some("00:2e:77"))
            .spawn(900, 1, 'S', holder);
        proc.locks = "7: FLOCK  ADVISORY  WRITE 900 00:2e:77 0 EOF\n7: -> FLOCK  ADVISORY  WRITE 201 00:2e:77 0 EOF\n".to_owned();
        proc
    }

    #[test]
    fn a_tool_blocked_on_a_file_lock_names_the_holder() {
        // #2290: the holder can be any host process, so only its pid
        // and comm appear; the sampled tool keeps its bounded label.
        let mut proc = lock_waiter("cargo test SENTINEL-private-argument");
        proc.with_argv(
            900,
            &[
                "cargo",
                "test",
                "a path with spaces",
                "SENTINEL-private-argument",
            ],
        );
        let tool = &sample(&proc, 100, None).unwrap().items[0];
        assert_eq!(
            tool.waits_on.as_deref(),
            Some("`cargo build --release` (PID 201) waits on a file lock on /work/target/release/.cargo-lock held by PID 900 (cargo)")
        );
        assert!(!tool.waits_on.as_deref().unwrap().contains("SENTINEL"));
    }

    #[test]
    fn an_agentctl_lock_holder_is_named_by_its_action_and_a_vanished_one_by_pid() {
        // #2290: true argv boundaries carry the space inside the
        // registry path, which splitting the joined command line on
        // whitespace would misread as the subcommand.
        let argv = [
            "/opt/bin/agentctl",
            "--registry",
            "/some where",
            "send",
            "liaison",
            "--file",
            "SENTINEL-private-argument",
        ];
        let mut proc = lock_waiter(
            "/opt/bin/agentctl --registry /some where send liaison --file SENTINEL-private-argument",
        );
        proc.with_argv(900, &argv);
        let waits = sample(&proc, 100, None).unwrap().items[0]
            .waits_on
            .clone()
            .unwrap();
        assert_eq!(
            waits,
            "`cargo build --release` (PID 201) waits on a file lock on /work/target/release/.cargo-lock held by PID 900 (agentctl send liaison)"
        );
        assert!(!waits.contains("SENTINEL"), "{waits}");

        // A holder whose comm cannot be read is its pid alone, even
        // when its argv would name an action (#2217's rendering).
        proc.comm_unreadable(900);
        let waits = sample(&proc, 100, None).unwrap().items[0]
            .waits_on
            .clone()
            .unwrap();
        assert!(waits.ends_with("held by PID 900"), "{waits}");
        assert!(!waits.contains("SENTINEL"), "{waits}");
    }

    #[test]
    fn terminal_network_pipe_and_idle_children_are_told_apart() {
        // (wait channel, an open descriptor, what the notice says)
        type Case<'a> = (&'a str, Option<(u32, &'a str)>, &'a str);
        let cases: [Case; 9] = [
            (
                "n_tty_read",
                Some((0, "/dev/pts/7")),
                "waits for input on /dev/pts/7",
            ),
            ("sk_wait_data", None, "waits on a socket"),
            ("tcp_recvmsg", None, "waits on a network socket"),
            ("inet_csk_accept", None, "waits on a network socket"),
            // A unix stream is a local peer, never the network, and
            // an open socket descriptor names no family (#3048).
            ("unix_stream_read_generic", None, "waits on a unix socket"),
            (
                "ep_poll",
                Some((5, "socket:[991]")),
                "waits on a socket (1 open)",
            ),
            ("ep_poll", None, "is polling for an event"),
            ("pipe_read", None, "waits on a pipe"),
            ("hrtimer_nanosleep", None, "is sleeping"),
        ];
        for (wchan, fd, expected) in cases {
            let mut proc = harness();
            proc.spawn(201, 200, 'S', "leaf")
                .sleep_in(200, "do_wait")
                .sleep_in(201, wchan);
            if let Some((number, target)) = fd {
                proc.open(201, number, target, None);
            }
            let tool = &sample(&proc, 100, None).unwrap().items[0];
            assert_eq!(
                tool.waits_on.as_deref(),
                Some(format!("`leaf` (PID 201) {expected}").as_str()),
                "{wchan}"
            );
        }
        let mut proc = harness();
        proc.spawn(201, 200, 'D', "dd").sleep_in(201, "io_schedule");
        assert!(sample(&proc, 100, None).unwrap().items[0]
            .waits_on
            .as_deref()
            .unwrap()
            .ends_with("is in uninterruptible I/O (io_schedule)"));
        let mut proc = harness();
        proc.sleep_in(200, "do_wait");
        assert_eq!(
            sample(&proc, 100, None).unwrap().items[0]
                .waits_on
                .as_deref(),
            Some("`/bin/bash -c cargo build --release` (PID 200) waits for a child process")
        );
    }

    #[test]
    fn a_stopped_leaf_is_named_stopped() {
        for (state, expected) in [('T', "is stopped"), ('t', "is stopped for tracing")] {
            let mut proc = harness();
            proc.spawn(201, 200, state, "leaf").sleep_in(200, "do_wait");
            assert_eq!(
                sample(&proc, 100, None).unwrap().items[0]
                    .waits_on
                    .as_deref(),
                Some(format!("`leaf` (PID 201) {expected}").as_str()),
                "{state}"
            );
        }
    }

    #[test]
    fn gate_steps_are_live_children_named_by_the_journal() {
        let mut proc = harness();
        proc.spawn(201, 200, 'S', "dagrun run --dag validation.dag.yaml")
            .open(201, 9, "/tmp/run/journal.jsonl", None)
            .spawn(300, 201, 'S', "cargo test -p agentctl")
            .sleep_in(300, "locks_lock_inode_wait")
            .spawn(301, 201, 'R', "pytest")
            .burn(301, 40);
        proc.files.insert(
            "/tmp/run/journal.jsonl".to_owned(),
            [
                r#"{"ts":"1000.5","event":"step_start","step":"rust-agentctl","pid":"300","timeout_s":"3600","cmd":"cargo test -p agentctl"}"#,
                r#"{"ts":"1001.0","event":"step_start","step":"py-unit","pid":"301","timeout_s":"900","cmd":"pytest"}"#,
                r#"{"ts":"1002.0","event":"step_start","step":"lint","pid":"302","cmd":"ruff"}"#,
                r#"{"ts":"1010.0","event":"step_end","step":"lint","ok":true}"#,
                "not json",
            ]
            .join("\n"),
        );
        let seen = sample(&proc, 100, None).unwrap();
        let steps: Vec<&WorkItem> = seen.steps().collect();
        assert_eq!(steps.len(), 2, "the finished step is not running");
        assert_eq!(steps[0].step.as_deref(), Some("py-unit"));
        assert_eq!(steps[0].cpu_ticks, 40);
        assert_eq!(steps[1].step.as_deref(), Some("rust-agentctl"));
        assert_eq!(steps[1].started_at, Some(1000.5));
        assert_eq!(
            steps[1].waits_on.as_deref(),
            Some("`cargo test -p agentctl` (PID 300) waits on a file lock")
        );
        assert_eq!(seen.tools().count(), 1);
    }

    #[test]
    fn a_step_runner_without_a_journal_still_shows_its_steps() {
        let mut proc = harness();
        proc.spawn(
            201,
            200,
            'S',
            "/opt/bin/dagrun run --dag validation.dag.yaml",
        )
        .spawn(300, 201, 'S', "cargo test --release")
        .sleep_in(300, "locks_lock_inode_wait")
        .spawn(301, 201, 'R', "node --test");
        let seen = sample(&proc, 100, None).unwrap();
        let steps: Vec<&WorkItem> = seen.steps().collect();
        assert_eq!(steps.len(), 2);
        assert_eq!(
            steps[0].step.as_deref(),
            Some("`cargo test --release` (PID 300)")
        );
        assert_eq!(steps[0].key, "step:300:3000");
        assert_eq!(
            steps[0].waits_on.as_deref(),
            Some("`cargo test --release` (PID 300) waits on a file lock")
        );
        assert_eq!(steps[1].waits_on, None);
    }

    #[test]
    fn a_step_history_gives_a_p95_once_it_has_enough_runs() {
        let mut history = StepHistory::default();
        let mut csv = "timestamp,machine_id,step,elapsed_s,cmd\n".to_owned();
        for seconds in [100, 110, 120, 130, 140, 150, 160, 170, 180, 1900] {
            csv.push_str(&format!(
                "1,m,rust-agentctl,{seconds},\"cargo test, quoted\"\n"
            ));
        }
        csv.push_str("1,m,rare,10,x\n1,m,rare,bogus,x\n");
        history.add_csv(&csv);
        assert_eq!(history.p95("rust-agentctl"), Some((1900.0, 10)));
        assert_eq!(history.p95("rare"), None, "one usable run is not a history");
        assert_eq!(history.p95("unknown"), None);
        history.add_csv("no,useful,columns\n1,2,3\n");
        assert_eq!(csv_fields(r#"a,"b,c","d""e""#), vec!["a", "b,c", "d\"e"]);
    }
    #[test]
    fn a_scope_is_every_non_root_cgroup_the_tree_names() {
        // #3048: the ordinary shape on a sandboxed host. The harness
        // is in a per-slot scope, its real child in a separate
        // sandbox scope, and re-parented work kept either, or a gate
        // sub-cgroup under one of them.
        let mut proc = FakeProc::default();
        proc.spawn(100, 1, 'S', "claude")
            .in_cgroup(100, "/lane.scope")
            .spawn(150, 100, 'S', "harness-real")
            .in_cgroup(150, "/sandbox.scope")
            .spawn(300, 1, 'S', "reparented")
            .in_cgroup(300, "/sandbox.scope")
            .spawn(301, 1, 'S', "gate")
            .in_cgroup(301, "/lane.scope/gate.scope")
            .spawn(302, 1, 'S', "exact")
            .in_cgroup(302, "/lane.scope")
            .spawn(303, 1, 'S', "neighbour")
            .in_cgroup(303, "/lane.scope-other")
            .spawn(304, 1, 'S', "sandbox gate")
            .in_cgroup(304, "/sandbox.scope/sub.scope")
            .spawn(305, 1, 'Z', "zombie")
            .in_cgroup(305, "/sandbox.scope")
            .spawn(306, 1, 'S', "by session")
            .in_cgroup(306, "/elsewhere")
            .spawn(307, 1, 'S', "root work")
            .in_cgroup(307, "/")
            .spawn(308, 1, 'S', "other lane")
            .in_cgroup(308, "/lane-other")
            .spawn(309, 1, 'S', "other sandbox")
            .in_cgroup(309, "/sandbox.scope-other");
        if let Some(row) = proc.processes.iter_mut().find(|row| row.pid == 306) {
            row.session = 100;
        }
        let seen = sample(&proc, 100, None).unwrap();
        assert_eq!(seen.scoped_live, [300, 301, 302, 304, 306], "{seen:?}");
        assert!(!seen.scope_unverified && !seen.cgroup_unreadable);

        // The root cgroup is never membership, however much sits in
        // it, and a harness there is unverified rather than empty.
        // Live evidence a child names still stands first.
        let mut root = FakeProc::default();
        root.spawn(100, 1, 'S', "claude")
            .in_cgroup(100, "/")
            .spawn(900, 1, 'S', "unrelated")
            .in_cgroup(900, "/");
        let seen = sample(&root, 100, None).unwrap();
        assert!(seen.scoped_live.is_empty(), "{seen:?}");
        assert!(seen.scope_unverified && !seen.cgroup_unreadable);
        root.spawn(150, 100, 'S', "harness-real")
            .in_cgroup(150, "/sandbox.scope")
            .spawn(300, 1, 'S', "reparented")
            .in_cgroup(300, "/sandbox.scope");
        let seen = sample(&root, 100, None).unwrap();
        assert_eq!(seen.scoped_live, [300]);
        assert!(seen.scope_unverified, "live evidence, unverified rest");

        // An unreadable harness cgroup says so, and a child in the
        // root cgroup or with no readable one leaves the scope
        // unverified too: work out of that child sits in no scope
        // the sample can name.
        let mut unreadable = FakeProc::default();
        unreadable.spawn(100, 1, 'S', "claude");
        unreadable.cgroup_unreadable(100);
        unreadable
            .spawn(150, 100, 'S', "harness-real")
            .in_cgroup(150, "/sandbox.scope")
            .spawn(300, 1, 'S', "reparented")
            .in_cgroup(300, "/sandbox.scope");
        let seen = sample(&unreadable, 100, None).unwrap();
        assert_eq!(seen.scoped_live, [300]);
        assert!(seen.scope_unverified && seen.cgroup_unreadable);
        for child in [Some("/"), None] {
            let mut proc = FakeProc::default();
            proc.spawn(100, 1, 'S', "claude")
                .in_cgroup(100, "/lane.scope")
                .spawn(150, 100, 'S', "child");
            match child {
                Some(path) => {
                    proc.in_cgroup(150, path);
                }
                None => {
                    proc.cgroup_unreadable(150);
                }
            }
            let seen = sample(&proc, 100, None).unwrap();
            assert!(
                seen.scope_unverified && !seen.cgroup_unreadable,
                "{child:?}"
            );
        }
        // Text that is no cgroup path proves no scope either.
        let mut damaged = FakeProc::default();
        damaged
            .spawn(100, 1, 'S', "claude")
            .in_cgroup(100, "/lane/../other")
            .spawn(900, 1, 'S', "unrelated")
            .in_cgroup(900, "/lane/../other");
        let seen = sample(&damaged, 100, None).unwrap();
        assert!(seen.scoped_live.is_empty());
        assert!(seen.scope_unverified && seen.cgroup_unreadable);

        // A shared service cgroup still cannot prove which lane owns
        // a process; it is scoped evidence, capped in the notice,
        // and #2225 stays open for a private-scope proof.
        let mut shared = FakeProc::default();
        shared
            .spawn(100, 1, 'S', "claude")
            .in_cgroup(100, "/user.slice/herdr.service")
            .spawn(900, 1, 'S', "another lane")
            .in_cgroup(900, "/user.slice/herdr.service");
        assert_eq!(sample(&shared, 100, None).unwrap().scoped_live, [900]);

        // One pass reads a cgroup once, not once an agent.
        let pass = PassProc::default();
        pass.cgroups
            .lock()
            .unwrap()
            .insert(4_000_000_000, Some("/cached.scope".to_owned()));
        assert_eq!(pass.cgroup(4_000_000_000).as_deref(), Some("/cached.scope"));
        assert_eq!(pass.cgroup(3_999_999_999), None);
        assert!(pass.cgroups.lock().unwrap().contains_key(&3_999_999_999));
    }

    #[test]
    fn a_tool_shell_is_read_by_its_arguments_and_a_cycle_ends() {
        let tools = |argv: &[&str]| {
            let mut proc = FakeProc::default();
            proc.spawn(100, 1, 'S', "claude")
                .spawn(200, 100, 'S', "bash -c the joined line lies");
            proc.with_argv(200, argv);
            sample(&proc, 100, None).unwrap().tools().count()
        };
        for argv in [
            vec!["bash", "-lc", "gate"],
            vec!["/bin/bash", "-c", "gate"],
            vec!["sh", "-c", "gate"],
            vec!["zsh", "-c", "gate"],
            vec!["dash", "-c", "gate"],
            vec!["bash", "-O", "extglob", "-o", "pipefail", "-c", "gate"],
            vec!["/my tools/bash", "-c", "gate"],
            vec!["bash", "--login", "-c", "gate"],
            vec!["bash", "--rcfile", "/dev/null", "-c", "gate"],
            vec!["bash", "-cl", "gate"],
            vec!["bash", "-lo", "pipefail", "-c", "gate"],
            vec!["bash", "+o", "pipefail", "-c", "gate"],
            vec!["bash", "-c", "--", "gate"],
        ] {
            assert_eq!(tools(&argv), 1, "{argv:?}");
        }
        for argv in [
            vec!["bash", "script.sh", "-c", "later"],
            vec!["bash", "-o", "-c", "gate"],
            vec!["bash", "--rcfile", "-c", "gate"],
            vec!["bash", "--init-file", "-c", "gate"],
            vec!["zsh", "--emulate", "-c", "sh"],
            vec!["bash", "--", "-c"],
            vec!["bash", "-c"],
            vec!["bash", "-l", "script.sh"],
            vec!["cargo", "-c", "gate"],
            vec!["bashful", "-c", "gate"],
            vec!["bash", "-"],
            vec!["bash"],
        ] {
            assert_eq!(tools(&argv), 0, "{argv:?}");
        }
        // The joined line is the fallback only, read the same way.
        for (command, expected) in [
            ("bash -O extglob -o pipefail -c gate", 1),
            ("bash script.sh -c later", 0),
            ("/bin/bash -lc cargo build", 1),
        ] {
            let mut proc = FakeProc::default();
            proc.spawn(100, 1, 'S', "claude")
                .spawn(200, 100, 'S', command);
            assert_eq!(
                sample(&proc, 100, None).unwrap().tools().count(),
                expected,
                "{command}"
            );
        }
        // A torn process table can draw a cycle through the harness.
        let mut cycle = FakeProc::default();
        cycle
            .spawn(100, 102, 'S', "claude")
            .spawn(101, 100, 'S', "node")
            .spawn(102, 101, 'S', "node");
        let seen = without_hanging("a process cycle", move || sample(&cycle, 100, None));
        assert!(seen.unwrap().items.is_empty());
    }

    #[test]
    fn counters_keep_waited_children_and_saturate() {
        let line = "4242 (tool (x)) S 1 4242 4242 0 -1 4194304 150 0 0 0 7 3 104 2 20 0 1 0 555 0";
        assert_eq!(parse_stat(4242, line).unwrap().cpu_ticks, 116);
        let adjusted = "4242 (tool) S 1 4242 4242 0 -1 4194304 150 0 0 0 7 3 -5 2 20 0 1 0 555 0";
        assert_eq!(parse_stat(4242, adjusted).unwrap().cpu_ticks, 12);
        let mut proc = harness();
        proc.spawn(201, 200, 'S', "leaf")
            .burn(200, u64::MAX)
            .burn(201, 1);
        proc.io.insert(200, u64::MAX);
        proc.io.insert(201, 1);
        let tool = &sample(&proc, 100, None).unwrap().items[0];
        assert_eq!((tool.cpu_ticks, tool.io_bytes), (u64::MAX, u64::MAX));
    }

    /// A harness tool running one runner that keeps a journal open.
    fn dagrun() -> FakeProc {
        let mut proc = harness();
        proc.spawn(201, 200, 'S', "dagrun run --dag validation.dag.yaml")
            .open(201, 9, "/tmp/run/journal.jsonl", None);
        proc
    }

    fn step_at(seen: &WorkSample, root: u32) -> &WorkItem {
        seen.steps()
            .find(|step| step.root == Some(root))
            .unwrap_or_else(|| panic!("no step at {root}: {seen:?}"))
    }

    fn assert_unique_keys(seen: &WorkSample) {
        let keys: BTreeSet<&str> = seen.items.iter().map(|item| item.key.as_str()).collect();
        assert_eq!(keys.len(), seen.items.len(), "{seen:?}");
    }

    #[test]
    fn a_journal_names_only_the_runners_own_live_children() {
        let mut proc = dagrun();
        proc.spawn(300, 201, 'S', "cargo test -p agentctl")
            .burn(300, 10)
            .spawn(310, 300, 'S', "rustc")
            .burn(310, 5)
            .spawn(301, 201, 'S', "helper")
            .spawn(302, 201, 'Z', "finished")
            .spawn(202, 200, 'S', "tail -f /other/journal.jsonl")
            .open(202, 9, "/other/journal.jsonl", None)
            .spawn(900, 1, 'S', "other --token SENTINEL")
            .burn(900, 999)
            .sleep_in(900, "locks_lock_inode_wait")
            .in_cgroup(900, "/other.scope");
        proc.io.insert(900, 777);
        proc.files.insert(
            "/tmp/run/journal.jsonl".to_owned(),
            [
                r#"{"ts":"1000.0","event":"step_start","step":"build","pid":"300","cmd":"stale journal text"}"#,
                r#"{"ts":"1000.0","event":"step_start","step":"foreign","pid":"900","cmd":"gate"}"#,
                r#"{"ts":"1000.0","event":"step_start","step":"harness","pid":"100","cmd":"gate"}"#,
                r#"{"ts":"1000.0","event":"step_start","step":"tool","pid":"200","cmd":"gate"}"#,
                r#"{"ts":"1000.0","event":"step_start","step":"grandchild","pid":"310","cmd":"gate"}"#,
                r#"{"ts":"1000.0","event":"step_start","step":"dead","pid":"999","cmd":"gate"}"#,
                r#"{"ts":"1000.0","event":"step_start","step":"zombie","pid":"302","cmd":"gate"}"#,
            ]
            .join("\n"),
        );
        proc.files.insert(
            "/other/journal.jsonl".to_owned(),
            r#"{"ts":"1000.0","event":"step_start","step":"stolen","pid":"301","cmd":"gate"}"#
                .to_owned(),
        );
        let seen = sample(&proc, 100, None).unwrap();
        assert_unique_keys(&seen);
        let roots: BTreeSet<u32> = seen.steps().filter_map(|step| step.root).collect();
        assert_eq!(roots, BTreeSet::from([300, 301]), "{seen:?}");
        let build = step_at(&seen, 300);
        assert_eq!(build.step.as_deref(), Some("build"));
        assert_eq!(build.key, "step:300:3000");
        assert_eq!(build.command, "cargo test -p agentctl");
        assert_eq!((build.cpu_ticks, build.started_at), (15, Some(1000.0)));
        assert_eq!(
            step_at(&seen, 301).step.as_deref(),
            Some("`helper` (PID 301)")
        );
        assert!(!format!("{:?}", seen.items).contains("SENTINEL"));

        // A journal holder that is no runner supplies no step at all.
        let mut tail = harness();
        tail.spawn(201, 200, 'S', "tail -f /a/journal.jsonl")
            .open(201, 9, "/a/journal.jsonl", None)
            .spawn(900, 1, 'S', "other --token SENTINEL")
            .in_cgroup(900, "/other.scope");
        tail.files.insert(
            "/a/journal.jsonl".to_owned(),
            r#"{"ts":"1","event":"step_start","step":"foreign","pid":"900","cmd":"x"}"#.to_owned(),
        );
        assert_eq!(sample(&tail, 100, None).unwrap().steps().count(), 0);

        // Two runners whose journals name no PID invent no duplicate.
        let mut pair = harness();
        pair.spawn(201, 200, 'S', "dagrun")
            .open(201, 9, "/a/journal.jsonl", None)
            .spawn(202, 200, 'S', "dagrun")
            .open(202, 9, "/b/journal.jsonl", None);
        for path in ["/a/journal.jsonl", "/b/journal.jsonl"] {
            pair.files.insert(
                path.to_owned(),
                r#"{"ts":"1","event":"step_start","step":"build","cmd":"x"}"#.to_owned(),
            );
        }
        let seen = sample(&pair, 100, None).unwrap();
        assert_eq!(seen.steps().count(), 0);
        assert_unique_keys(&seen);
    }

    #[test]
    fn a_lost_ambiguous_or_malformed_journal_hint_stays_unnamed() {
        let seen_with = |journal: &str| {
            let mut proc = dagrun();
            proc.spawn(300, 201, 'S', "outer")
                .spawn(301, 201, 'S', "nested");
            proc.files
                .insert("/tmp/run/journal.jsonl".to_owned(), journal.to_owned());
            sample(&proc, 100, None).unwrap()
        };
        let start = |step: &str, pid: &str, ts: &str| {
            format!(
                r#"{{"ts":"{ts}","event":"step_start","step":"{step}","pid":"{pid}","cmd":"x"}}"#
            )
        };
        // A name started twice: both children, each its own key.
        let both = format!(
            "{}\n{}",
            start("build", "300", "1"),
            start("build", "301", "2")
        );
        let seen = seen_with(&both);
        assert_unique_keys(&seen);
        assert!(seen
            .steps()
            .all(|step| step.step.as_deref() == Some("build")));
        // One end, which carries no PID, proves neither child; a
        // tail holding only test boundaries and a start with no PID
        // lose no live child either.
        for journal in [
            format!(
                "{both}\n{}",
                r#"{"ts":"3","event":"step_end","step":"build","ok":true}"#
            ),
            r#"{"ts":"9","event":"test_start","step":"build","test":"t"}"#.to_owned(),
            r#"{"ts":"1","event":"step_start","step":"build","cmd":"x"}"#.to_owned(),
            String::new(),
        ] {
            let seen = seen_with(&journal);
            assert_unique_keys(&seen);
            assert_eq!(seen.steps().count(), 2, "{journal}");
            assert_eq!(
                step_at(&seen, 300).step.as_deref(),
                Some("`outer` (PID 300)")
            );
        }
        // An end and then a new start is a new run, named again.
        let rerun = format!(
            "{}\n{}\n{}",
            start("build", "300", "1"),
            r#"{"ts":"3","event":"step_end","step":"build","ok":true}"#,
            start("build", "300", "5")
        );
        assert_eq!(step_at(&seen_with(&rerun), 300).started_at, Some(5.0));
        // Two names or two dates for one child are ambiguous; an
        // identical start repeated is one hint.
        for journal in [
            format!(
                "{}\n{}",
                start("build", "300", "1"),
                start("test", "300", "1")
            ),
            format!(
                "{}\n{}",
                start("build", "300", "1"),
                start("build", "300", "2")
            ),
        ] {
            assert_eq!(
                step_at(&seen_with(&journal), 300).step.as_deref(),
                Some("`outer` (PID 300)"),
                "{journal}"
            );
        }
        let repeated = format!("{0}\n{0}", start("build", "300", "1"));
        assert_eq!(
            step_at(&seen_with(&repeated), 300).step.as_deref(),
            Some("build")
        );
        // A second journal the runner keeps open can make it ambiguous.
        let mut proc = dagrun();
        proc.spawn(300, 201, 'S', "outer")
            .open(201, 10, "/tmp/other/journal.jsonl", None);
        proc.files.insert(
            "/tmp/run/journal.jsonl".to_owned(),
            start("build", "300", "1"),
        );
        proc.files.insert(
            "/tmp/other/journal.jsonl".to_owned(),
            start("build", "300", "2"),
        );
        assert_eq!(
            step_at(&sample(&proc, 100, None).unwrap(), 300)
                .step
                .as_deref(),
            Some("`outer` (PID 300)")
        );
        // No malformed PID roots a neighbour, zero, or the largest
        // PID there is, and no control character names a step.
        let mut journal = String::new();
        for (index, pid) in [
            r#""-1""#,
            r#""300.9""#,
            r#""4294967296""#,
            r#""0300""#,
            r#""+300""#,
            "300.0",
            "0",
            r#""0""#,
            r#"" 300""#,
            "true",
            "-300",
        ]
        .iter()
        .enumerate()
        {
            journal.push_str(&format!(
                "{{\"ts\":\"1\",\"event\":\"step_start\",\"step\":\"bad{index}\",\"pid\":{pid}}}\n"
            ));
        }
        journal.push_str(r#"{"ts":"1","event":"step_start","step":"bad\nname","pid":"300"}"#);
        let seen = seen_with(&journal);
        assert_unique_keys(&seen);
        assert_eq!(
            step_at(&seen, 300).step.as_deref(),
            Some("`outer` (PID 300)")
        );
        // A canonical integer PID names it, and only a finite
        // non-negative time dates it.
        for (ts, expected) in [
            (r#""1000.5""#, Some(1000.5)),
            ("1000.5", Some(1000.5)),
            (r#""0""#, Some(0.0)),
            (r#""inf""#, None),
            (r#""NaN""#, None),
            (r#""-5""#, None),
            (r#""bogus""#, None),
            ("null", None),
        ] {
            let journal = format!(r#"{{"ts":{ts},"event":"step_start","step":"build","pid":300}}"#);
            let seen = seen_with(&journal);
            assert_eq!(step_at(&seen, 300).step.as_deref(), Some("build"), "{ts}");
            assert_eq!(step_at(&seen, 300).started_at, expected, "{ts}");
        }
        let seen = seen_with(r#"{"event":"step_start","step":"build","pid":"300"}"#);
        assert_eq!(step_at(&seen, 300).started_at, None);
    }

    #[test]
    fn a_runner_is_its_arguments_and_a_step_key_stands() {
        // A runner path holding a space, by its true arguments.
        let mut proc = harness();
        proc.spawn(201, 200, 'S', "joined lies")
            .spawn(300, 201, 'S', "cargo test");
        proc.with_argv(201, &["/my tools/dagrun", "run"]);
        assert_eq!(sample(&proc, 100, None).unwrap().steps().count(), 1);
        // A joined line drawing a dagrun its arguments deny, and a
        // zombie runner, supply nothing.
        proc.with_argv(201, &["tail", "-f", "dagrun"]);
        assert_eq!(sample(&proc, 100, None).unwrap().steps().count(), 0);
        // The Python edition under its interpreter, by script or
        // module; a script given the word, and `-c`, are not it.
        for (argv, expected) in [
            (vec!["/usr/bin/python3", "/opt/bin/dagrun", "run"], 1),
            (vec!["python3.12", "-u", "-m", "dagrun", "run"], 1),
            (vec!["python3", "-mdagrun", "run"], 1),
            (vec!["python3", "/opt/py/dagrun/__main__.py", "run"], 1),
            (vec!["python3", "script.py", "dagrun"], 0),
            (vec!["python3", "-c", "dagrun"], 0),
            (vec!["python3", "-m", "other", "dagrun"], 0),
        ] {
            let mut proc = harness();
            proc.spawn(201, 200, 'S', "joined lies")
                .spawn(300, 201, 'S', "cargo test");
            proc.with_argv(201, &argv);
            assert_eq!(
                sample(&proc, 100, None).unwrap().steps().count(),
                expected,
                "{argv:?}"
            );
        }
        let mut zombie = harness();
        zombie
            .spawn(201, 200, 'Z', "dagrun run")
            .spawn(300, 201, 'S', "cargo test");
        assert_eq!(sample(&zombie, 100, None).unwrap().steps().count(), 0);

        // The key is the live child, named this pass or not.
        let mut proc = dagrun();
        proc.spawn(300, 201, 'S', "cargo test");
        let unnamed = sample(&proc, 100, None).unwrap();
        proc.files.insert(
            "/tmp/run/journal.jsonl".to_owned(),
            r#"{"ts":"1","event":"step_start","step":"build","pid":"300"}"#.to_owned(),
        );
        let named = sample(&proc, 100, None).unwrap();
        assert_eq!(step_at(&unnamed, 300).key, step_at(&named, 300).key);

        // A runner under a step supplies its own children too.
        let mut nested = dagrun();
        nested
            .spawn(300, 201, 'S', "bash -c dagrun run")
            .spawn(301, 300, 'S', "dagrun run")
            .spawn(400, 301, 'S', "pytest");
        let seen = sample(&nested, 100, None).unwrap();
        let roots: BTreeSet<u32> = seen.steps().filter_map(|step| step.root).collect();
        assert_eq!(roots, BTreeSet::from([300, 400]));
        assert_unique_keys(&seen);
    }

    #[test]
    fn a_history_counts_measurements_only() {
        let mut history = StepHistory::default();
        let mut csv = "step,elapsed_s,ok,returncode,timed_out,cpu_timed_out,oom_kills\n".to_owned();
        for row in [
            "build,10,True,0,False,False,0",
            "build,10,1,0,,,",
            "build,10,yes,,,,",
            "build,10,,,,,",
            "build,10,true,bogus,no,0,bogus",
            // Failures, fast and slow: none is a measurement.
            "build,1,False,0,False,False,0",
            "build,1,0,,,,",
            "build,1,bogus,,,,",
            "build,3600,True,2,,,",
            "build,3600,,-1,,,",
            "build,3600,False,,True,,",
            "build,3600,True,,,1,",
            "build,3600,True,,,,2",
            "build,3600,True,,yes,,",
        ] {
            csv.push_str(row);
            csv.push('\n');
        }
        history.add_csv(&csv);
        assert_eq!(history.p95("build"), Some((10.0, 5)));
        let mut failed = StepHistory::default();
        failed.add_csv(&format!(
            "step,elapsed_s,ok,timed_out\n{}",
            "build,1,False,False\n".repeat(5)
        ));
        assert_eq!(failed.p95("build"), None);
        let mut bom = StepHistory::default();
        bom.add_csv(&format!(
            "\u{feff}step,elapsed_s\n{}",
            "build,10\n".repeat(5)
        ));
        assert_eq!(bom.p95("build"), Some((10.0, 5)));
    }

    #[test]
    fn a_pipe_is_no_journal_and_no_history() {
        let dir = scratch("pipes");
        let fifo = dir.join("journal.jsonl");
        make_fifo(&fifo);
        let path = fifo.clone();
        assert_eq!(
            without_hanging("a pipe journal", move || LinuxProc.read_tail(&path, 1024)),
            None
        );
        let path = fifo.clone();
        assert_eq!(
            without_hanging("a pipe history", move || {
                StepHistory::load(&[path]).p95("build")
            }),
            None
        );
        assert_eq!(LinuxProc.read_tail(&dir, 1024), None);
        assert_eq!(
            StepHistory::load(std::slice::from_ref(&dir)).p95("build"),
            None
        );

        // A regular tail, and an operator's link to one.
        let journal = dir.join("real-journal.jsonl");
        fs::write(&journal, "0123456789").unwrap();
        assert_eq!(LinuxProc.read_tail(&journal, 4).as_deref(), Some("6789"));
        let link = dir.join("linked-journal.jsonl");
        std::os::unix::fs::symlink(&journal, &link).unwrap();
        assert_eq!(LinuxProc.read_tail(&link, 4).as_deref(), Some("6789"));

        // A history that fails part way adds nothing beside a proved
        // neighbour, and a large one is streamed, never capped.
        let damaged = dir.join("damaged.csv");
        let mut bytes = format!("step,elapsed_s\n{}", "build,1\n".repeat(5)).into_bytes();
        bytes.extend_from_slice(b"build,\xff\n");
        fs::write(&damaged, bytes).unwrap();
        let good = dir.join("good.csv");
        fs::write(&good, format!("step,elapsed_s\n{}", "build,10\n".repeat(5))).unwrap();
        assert_eq!(
            StepHistory::load(&[damaged, good]).p95("build"),
            Some((10.0, 5))
        );
        let large = dir.join("large.csv");
        fs::write(
            &large,
            format!("step,elapsed_s\n{}", "build,10\n".repeat(20_000)),
        )
        .unwrap();
        assert_eq!(
            StepHistory::load(std::slice::from_ref(&large)).p95("build"),
            Some((10.0, 20_000))
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
