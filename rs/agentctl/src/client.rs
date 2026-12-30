//! Direct typed access to Herdr's public CLI for interactive agent control.
//!
//! Herdr owns protocol negotiation and terminal processes. This adapter starts no
//! server and has no shell executor, broker, or allowlist dependency.
use crate::error::{AdapterError, Result};
use agent_queue::identity::{LiveProcess as LiveCustomProcess, ProcessStat as LinuxProcessStat};
pub use agent_queue::identity::{ProcessIdentity as CustomProcessIdentity, ProcessLiveness};
use chat_subscription_plugin::process::ProcessPluginChild;
use serde::Deserialize;
use serde_json::{Map, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::{CStr, OsString};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::os::fd::AsRawFd;
#[cfg(target_os = "linux")]
use std::os::fd::{FromRawFd, OwnedFd};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
#[cfg(target_os = "linux")]
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus};
use std::thread;
use std::time::{Duration, Instant};
const CONTROL_TIMEOUT: Duration = Duration::from_secs(30);
const CONTROL_STDOUT_BYTES: usize = 8 * 1024 * 1024;
const CONTROL_STDERR_BYTES: usize = 64 * 1024;
const CAPTURE_POLL_INTERVAL: Duration = Duration::from_millis(10);
const CAPTURE_READ_BURST: usize = 256 * 1024;
const PROC_STAT_BYTES: usize = 8 * 1024;
const SUPPORTED_PANE_SHELLS: [&str; 6] = ["bash", "zsh", "sh", "dash", "fish", "ksh"];
const MAX_SHELL_TASKS: usize = 4096;
const MAX_CHILDREN_BYTES: usize = 64 * 1024;
const MAX_PROC_ENTRIES: usize = 1024 * 1024;
#[cfg(all(test, target_os = "linux"))]
static POLL_CAPTURE_INTERRUPTS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

/// Exact supported idle-shell process generation and kernel executable path.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PaneShellProof {
    /// Kernel process/image generation.
    pub identity: CustomProcessIdentity,
    /// Kernel-reported executable path observed with that generation.
    pub executable_path: PathBuf,
}

#[derive(Debug)]
struct PinnedHarnessExecutable {
    path: PathBuf,
    _image: File,
    device: u64,
    inode: u64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct PaneProcessState {
    shell_pid: u64,
    foreground_process_group_id: u64,
    processes: Vec<Map<String, Value>>,
}

/// Live same-kind processes the pinned leader left behind (#1603
/// agentctl-orphaned-harness).
///
/// The strict group shape only: the pinned process led its job, so a
/// child its launcher exited under keeps that process group and the
/// pane shell's terminal session while the shell reclaims the
/// foreground. A live leader, a foreground pinned group, another
/// group or session, a zombie, and another program all prove nothing,
/// so a live foreground harness is never reported and a background
/// job the operator started later is never claimed as this record's.
/// The caller proves the pinned generation itself dead first; an
/// unanchored record, or one whose pin never led the group, stays
/// unnamed rather than guessed at from a session id in an argument
/// vector or an open file. Same kind is the adapter's own native
/// executable rule, wrapper excluded.
fn orphaned_harness_pids(
    processes: &[(crate::foreign::procstat::ProcessStat, Option<PathBuf>)],
    shell_session: i64,
    foreground_pgid: u64,
    pinned_pid: u64,
    harness: &str,
) -> Vec<u64> {
    let dead = |state: &str| matches!(state, "Z" | "X" | "x");
    let Ok(pinned) = i64::try_from(pinned_pid) else {
        return Vec::new();
    };
    if foreground_pgid == pinned_pid
        || processes
            .iter()
            .any(|(stat, _)| stat.pid == pinned && !dead(&stat.state))
    {
        return Vec::new();
    }
    let Some(adapter) = crate::harness::adapter(harness) else {
        return Vec::new();
    };
    let mut pids: Vec<u64> = processes
        .iter()
        .filter(|(stat, executable)| {
            stat.pid != pinned
                && stat.pgrp == pinned
                && stat.session == shell_session
                && !dead(&stat.state)
                && executable.as_ref().is_some_and(|path| {
                    let path = path
                        .to_str()
                        .map(|text| text.strip_suffix(" (deleted)").unwrap_or(text));
                    path.is_some_and(|text| adapter.native_group_leader(Path::new(text)))
                })
        })
        .filter_map(|(stat, _)| u64::try_from(stat.pid).ok())
        .collect();
    pids.sort_unstable();
    pids
}

fn proc_stat_in(proc_root: &Path, pid: u64) -> Option<crate::foreign::procstat::ProcessStat> {
    let raw = fs::read(proc_root.join(pid.to_string()).join("stat")).ok()?;
    if raw.len() > PROC_STAT_BYTES {
        return None;
    }
    crate::foreign::procstat::parse_process_stat(&raw)
        .filter(|stat| u64::try_from(stat.pid).ok() == Some(pid))
}

/// [`orphaned_harness_pids`] over one procfs root. Only a process in
/// the pinned group has its executable read, and its stat is read
/// again after, so a pid reused mid-scan cannot inherit another
/// generation's image. Anything unreadable is absent, never a finding.
pub(crate) fn orphaned_harness_processes_in(
    proc_root: &Path,
    shell_pid: u64,
    foreground_pgid: u64,
    pinned_pid: u64,
    harness: &str,
) -> Vec<u64> {
    let Some(shell) = proc_stat_in(proc_root, shell_pid)
        .filter(|stat| !matches!(stat.state.as_str(), "Z" | "X" | "x"))
    else {
        return Vec::new();
    };
    let Ok(entries) = fs::read_dir(proc_root) else {
        return Vec::new();
    };
    let entries: Vec<_> = entries.flatten().collect();
    if entries.len() > MAX_PROC_ENTRIES {
        return Vec::new();
    }
    let mut processes = Vec::new();
    for entry in entries {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<u64>().ok())
        else {
            continue;
        };
        let Some(mut stat) = proc_stat_in(proc_root, pid) else {
            continue;
        };
        let mut executable = None;
        if u64::try_from(stat.pgrp).ok() == Some(pinned_pid) && pid != pinned_pid {
            executable = fs::read_link(entry.path().join("exe")).ok();
            let Some(again) = proc_stat_in(proc_root, pid) else {
                continue;
            };
            if (again.starttime, again.pgrp, again.session)
                != (stat.starttime, stat.pgrp, stat.session)
            {
                continue;
            }
            stat = again;
        }
        processes.push((stat, executable));
    }
    orphaned_harness_pids(
        &processes,
        shell.session,
        foreground_pgid,
        pinned_pid,
        harness,
    )
}

/// Whether the pinned generation is positively dead in this boot: a
/// previous boot's group number names another job now (#1603).
pub(crate) fn pinned_dead_this_boot(pinned: &CustomProcessIdentity) -> bool {
    agent_queue::identity::current_boot_id().is_ok_and(|boot| boot == pinned.boot_id)
        && agent_queue::identity::liveness(pinned) == ProcessLiveness::Dead
}

fn foreground_argv0(process: &Map<String, Value>) -> Result<Option<&str>> {
    let values = match process.get("argv") {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::Array(values)) => values,
        Some(_) => {
            return Err(AdapterError::unavailable(
                "foreground process argv: expected an array",
            ))
        }
    };
    if values.iter().any(|value| !value.is_string()) {
        return Err(AdapterError::unavailable(
            "foreground process argv: expected string arguments",
        ));
    }
    let Some(value) = values.first().and_then(Value::as_str) else {
        return Ok(None);
    };
    if value.is_empty() || value.contains('\0') {
        return Err(AdapterError::unavailable(
            "foreground process argv must have a nonempty argv[0] without NUL",
        ));
    }
    Ok(Some(value))
}

/// The session one harness argument vector resumes, or `None` when it does
/// not name exactly one: Muse `... resume <id>`, Claude `--resume <id>` (or
/// `--resume=<id>`), agy `--conversation <id>`, Codex leading `resume <id>` (#947).
pub(crate) fn argv_session(harness: &str, argv: &[String]) -> Option<String> {
    let usable = |value: &str| !value.is_empty() && !value.starts_with('-');
    let found: Vec<&str> = match harness {
        "muse" => argv
            .windows(2)
            .filter(|pair| pair[0] == "resume" && usable(&pair[1]))
            .map(|pair| pair[1].as_str())
            .collect(),
        "claude" => argv
            .iter()
            .enumerate()
            .filter_map(|(index, value)| {
                if value == "--resume" {
                    argv.get(index + 1)
                        .map(String::as_str)
                        .filter(|v| usable(v))
                } else {
                    value.strip_prefix("--resume=").filter(|v| usable(v))
                }
            })
            .collect(),
        "agy" => argv
            .iter()
            .enumerate()
            .filter_map(|(index, value)| {
                if matches!(value.as_str(), "--conversation" | "--resume" | "-r") {
                    argv.get(index + 1)
                        .map(String::as_str)
                        .filter(|v| usable(v))
                } else {
                    value
                        .strip_prefix("--conversation=")
                        .or_else(|| value.strip_prefix("--resume="))
                        .filter(|v| usable(v))
                }
            })
            .collect(),
        "pi" => argv
            .iter()
            .enumerate()
            .filter_map(|(index, value)| {
                if matches!(value.as_str(), "--session" | "--session-id") {
                    argv.get(index + 1)
                        .map(String::as_str)
                        .filter(|v| usable(v))
                } else {
                    value
                        .strip_prefix("--session=")
                        .or_else(|| value.strip_prefix("--session-id="))
                        .filter(|v| usable(v))
                }
            })
            .collect(),
        "codex" => {
            if argv.len() >= 3 && argv[1] == "resume" && usable(&argv[2]) {
                vec![argv[2].as_str()]
            } else {
                Vec::new()
            }
        }
        _ => Vec::new(),
    };
    if found.len() == 1 {
        Some(found[0].to_owned())
    } else {
        None
    }
}

fn foreground_process_entries(values: &[Value]) -> Result<Vec<Map<String, Value>>> {
    let processes = object_entries(values, "foreground process")?;
    for process in &processes {
        foreground_argv0(process)?;
    }
    Ok(processes)
}

/// Whether the workspace trust dialog of the harness `kind` is on screen. Each harness reads its
/// own dialog, so a Codex trust screen quoted on a Claude Code pane is no dialog there (#3474
/// false-approval-prompt).
pub fn relay_trust_prompt(kind: &str, screen: &str) -> bool {
    crate::harness::adapter(kind).is_some_and(|adapter| adapter.trust_prompt(screen))
}

/// The state of a harness behind a root slot relay, from Herdr's live screen-rule verdict
/// `herdr_state` and the pane's visible rows `screen`, read with their styling.
///
/// Herdr's bundled Codex rules recognise only working and blocked screens. An idle Codex
/// matches no rule, and `agent explain` reports `unknown` with `fallback_reason:
/// codex_state_ambiguous`, which never becomes `idle`. Agentctl settles that ambiguity from the
/// screen, as it does for a native Codex pane (`codex_idle_ready_with_cancellation`): an empty
/// composer with a recognised footer and no running turn, dialog or queued message is idle. Any
/// other verdict is returned unchanged.
pub(crate) fn relay_screen_state(kind: &str, herdr_state: &str, screen: &str) -> String {
    crate::harness::adapter(kind)
        .and_then(|adapter| adapter.settle_herdr_state(herdr_state, screen))
        .unwrap_or(herdr_state)
        .to_owned()
}

/// Classification of one `/proc/PID/stat` record under the #1495 rule,
/// reused for every procfs reader in this module (#1506
/// rust-client-proc-readers-under-load): a record that cannot be opened
/// (ENOENT/ESRCH), reads back empty, or vanishes on the re-read a torn
/// record gets is a process that exited; only a record that stays readable
/// and unparseable is malformed.
#[derive(Clone, Debug, PartialEq, Eq)]
enum ProcStatParent {
    /// The process exited before or during the read.
    Gone,
    /// The record parsed; the value is the parent pid.
    Parent(u64),
    /// The record stayed readable but did not parse.
    Malformed,
}

/// One bounded read of a stat record.
#[derive(Debug)]
enum StatRead {
    /// Unopenable (ENOENT/ESRCH) or empty: the process exited.
    Gone,
    /// The record bytes.
    Bytes(Vec<u8>),
    /// Readable but out of bounds: stable malformed evidence.
    Malformed,
}

fn read_stat_record(path: &Path) -> StatRead {
    match fs::read(path) {
        Ok(value) if value.is_empty() => StatRead::Gone,
        Ok(value) if value.len() > PROC_STAT_BYTES => StatRead::Malformed,
        Ok(value) => StatRead::Bytes(value),
        Err(error)
            if error.kind() == io::ErrorKind::NotFound
                || error.raw_os_error() == Some(libc::ESRCH) =>
        {
            StatRead::Gone
        }
        Err(_) => StatRead::Malformed,
    }
}

/// Classify the stat record read by `read` for `pid`, re-reading once when
/// the first record does not parse: a re-read that is gone is `Gone`, a
/// re-read that parses is its parent, anything else is `Malformed`.
fn proc_stat_parent_with(pid: u64, read: &mut dyn FnMut() -> StatRead) -> ProcStatParent {
    let value = match read() {
        StatRead::Gone => return ProcStatParent::Gone,
        StatRead::Malformed => return ProcStatParent::Malformed,
        StatRead::Bytes(value) => value,
    };
    if let Ok(stat) = parse_process_stat(&value, pid) {
        return ProcStatParent::Parent(stat.parent_pid);
    }
    match read() {
        StatRead::Gone => ProcStatParent::Gone,
        StatRead::Malformed => ProcStatParent::Malformed,
        StatRead::Bytes(value) => match parse_process_stat(&value, pid) {
            Ok(stat) => ProcStatParent::Parent(stat.parent_pid),
            Err(_) => ProcStatParent::Malformed,
        },
    }
}

/// Classify `/proc/<pid>/stat` under `proc_root`.
fn proc_stat_parent(proc_root: &Path, pid: u64) -> ProcStatParent {
    let path = proc_root.join(pid.to_string()).join("stat");
    proc_stat_parent_with(pid, &mut || read_stat_record(&path))
}

/// Parent -> children for every visible process, from world-readable stat files. A root-owned
/// process's own task directory is not readable by the user, so descendants of sudo are found
/// through their parent links instead. A record that vanished mid-scan is
/// skipped: its process is exiting, and callers re-verify aliveness of the
/// pids they act on.
fn process_children_map() -> HashMap<u64, Vec<u64>> {
    process_children_map_in(Path::new("/proc"))
}

fn process_children_map_in(proc_root: &Path) -> HashMap<u64, Vec<u64>> {
    let mut children: HashMap<u64, Vec<u64>> = HashMap::new();
    let Ok(entries) = fs::read_dir(proc_root) else {
        return children;
    };
    for entry in entries.flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<u64>().ok())
        else {
            continue;
        };
        if let ProcStatParent::Parent(parent) = proc_stat_parent(proc_root, pid) {
            children.entry(parent).or_default().push(pid);
        }
    }
    children
}

/// The pane's own shell PID is the sole foreground process, is a shell, and sits in a
/// wrkslots slice.
fn slot_boxed_shell(state: &PaneProcessState) -> bool {
    shell_alone_in_foreground(state)
        && fs::read_to_string(format!("/proc/{}/cgroup", state.shell_pid))
            .is_ok_and(|cgroup| cgroup.contains("wrkslots"))
}

/// The shell PID's mount table covers every prepared masked path
/// (#2163, #3036 masked-paths-fail-closed): the topmost mount at each
/// point is read-only, by the parser in `crate::masked`.
fn masked_mounts_cover(shell_pid: u64, prepared: &[String]) -> bool {
    fs::read_to_string(format!("/proc/{shell_pid}/mountinfo"))
        .is_ok_and(|mounts| crate::masked::mountinfo_covers(&mounts, prepared))
}

/// The pane's own shell is its only foreground process: it is back at its prompt.
fn shell_alone_in_foreground(state: &PaneProcessState) -> bool {
    const SHELLS: [&str; 6] = ["bash", "zsh", "sh", "fish", "dash", "ksh"];
    let only_shell = !state.processes.is_empty()
        && state
            .processes
            .iter()
            .all(|process| process.get("pid").and_then(Value::as_u64) == Some(state.shell_pid));
    let is_shell = state.processes.iter().any(|process| {
        process
            .get("argv")
            .and_then(Value::as_array)
            .and_then(|values| values.first())
            .and_then(Value::as_str)
            .map(|argv0| {
                argv0
                    .rsplit('/')
                    .next()
                    .unwrap_or(argv0)
                    .trim_start_matches('-')
            })
            .is_some_and(|name| SHELLS.contains(&name))
    });
    only_shell && is_shell
}

// Process identity, liveness and `/proc/PID/stat` parsing live in the agent-queue crate, shared
// with programs that never talk to Herdr; these keep this module's error type.

fn identity_error(error: agent_queue::Error) -> AdapterError {
    AdapterError::unavailable(error.to_string())
}

fn parse_process_stat(value: &[u8], expected_pid: u64) -> Result<LinuxProcessStat> {
    agent_queue::identity::parse_process_stat(value, expected_pid).map_err(identity_error)
}

pub(crate) fn live_custom_process(pid: u64) -> Result<LiveCustomProcess> {
    // A process mid-exec (a pane shell entering its slot box, a launcher
    // chain) can yield one incoherent /proc observation, including a
    // truncated stat read; observe stably like the headless callers
    // (#1221, #1403) instead of refusing on that single look. Five
    // seconds covers a throttled exec chain inside a CPU-contained gate.
    agent_queue::identity::observe_stable(pid, Duration::from_secs(5)).map_err(identity_error)
}

/// Read the argument vector of one pinned process generation, or `None`; see
/// [`HerdrClient::process_command_line`].
pub(crate) fn pinned_command_line(expected: &CustomProcessIdentity) -> Option<Vec<String>> {
    const LIMIT: u64 = 256 << 10;
    let same = || {
        live_custom_process(expected.pid)
            .ok()
            .is_some_and(|observed| observed.identity == *expected)
    };
    if !same() {
        return None;
    }
    let mut raw = Vec::new();
    fs::File::open(format!("/proc/{}/cmdline", expected.pid))
        .ok()?
        .take(LIMIT + 1)
        .read_to_end(&mut raw)
        .ok()?;
    if !same() || raw.is_empty() || raw.len() as u64 > LIMIT {
        return None;
    }
    if raw.last() == Some(&0) {
        raw.pop();
    }
    let argv = raw
        .split(|byte| *byte == 0)
        .map(|item| String::from_utf8(item.to_vec()).ok())
        .collect::<Option<Vec<_>>>()?;
    (!argv.is_empty() && argv.iter().all(|item| !item.is_empty())).then_some(argv)
}

/// A pinned command process that has re-executed itself since it was recorded (#933
/// agentctl-agentcloud-viewer-identity): the same boot, PID and start time, so the same kernel
/// process, now running another executable image, as a program that upgrades itself in place
/// does. Its identity no longer matches the record, yet nothing else took the pane.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReexecutedCommand {
    /// The live identity, carrying the new image's device and inode.
    pub identity: CustomProcessIdentity,
    /// The kernel-reported path of the image it runs now.
    pub executable_path: PathBuf,
    /// Its argument vector, read under the live identity.
    pub argv: Vec<String>,
}

/// `recorded`'s process, leading foreground group `foreground_process_group_id`, when it has
/// re-executed: everything but the executable image still matches the record.
pub(crate) fn reexecuted_command(
    recorded: &CustomProcessIdentity,
    foreground_process_group_id: u64,
) -> Option<ReexecutedCommand> {
    if !recorded.valid() {
        return None;
    }
    let observed = live_custom_process(recorded.pid).ok()?;
    let live = &observed.identity;
    if observed.process_group_id != foreground_process_group_id
        || live.boot_id != recorded.boot_id
        || live.starttime_ticks != recorded.starttime_ticks
        || (live.executable_device, live.executable_inode)
            == (recorded.executable_device, recorded.executable_inode)
    {
        return None;
    }
    let argv = pinned_command_line(live)?;
    Some(ReexecutedCommand {
        identity: live.clone(),
        executable_path: observed.executable_path,
        argv,
    })
}

/// SIGWINCH the pinned process's whole process group, returning that
/// group: the way a terminal resize reaches a pane's foreground group,
/// because the pin often names a launcher rather than the TUI under it.
///
/// Muse's launcher doesn't catch SIGWINCH at all, so signalling the
/// pinned pid alone repainted nothing on a live lane and the typing
/// baseline read the surviving settings notice as a possible draft
/// (#3412 agentctl-muse-settings-notice). A disposable Muse TUI settled
/// the shapes: the group signal cleared cells an outside writer had
/// damaged, while the same words pasted as a real draft stayed in the
/// editor, wrapped inside its rules. Nothing is signalled unless one
/// coherent observation still shows the exact pinned generation, so a
/// reused pid can't hand its group to this call, and a pin in the
/// caller's own group refuses rather than repainting the caller and
/// everything beside it.
pub(crate) fn redraw_process_group(identity: &CustomProcessIdentity) -> Result<u64> {
    let observed = agent_queue::identity::observe(identity.pid)
        .ok()
        .filter(|observed| observed.identity == *identity)
        .ok_or_else(|| {
            AdapterError::unavailable(format!(
                "harness pid {} is no longer the pinned process, so nothing was \
                 signalled to redraw it",
                identity.pid
            ))
        })?;
    let group = observed.process_group_id;
    // SAFETY: getpgrp has no preconditions and only reads this process's group.
    let own = u64::try_from(unsafe { libc::getpgrp() }).unwrap_or(0);
    if group <= 1 || group == own {
        return Err(AdapterError::unavailable(format!(
            "harness pid {} runs in process group {group}, which is agentctl's own \
             process group or no group a redraw may signal",
            identity.pid
        )));
    }
    let group_id = i32::try_from(group).map_err(|_| {
        AdapterError::unavailable(format!(
            "harness process group {group} is not a Linux process group"
        ))
    })?;
    // SAFETY: killpg with SIGWINCH has no memory-safety preconditions; the
    // group came from a coherent observation of the exact pinned generation.
    if unsafe { libc::killpg(group_id, libc::SIGWINCH) } != 0 {
        return Err(AdapterError::unavailable(format!(
            "SIGWINCH to harness process group {group} (pinned pid {}) failed: {}",
            identity.pid,
            io::Error::last_os_error()
        )));
    }
    Ok(group)
}

/// SIGTERM the pinned process `identity` and every process under it, deepest first, then wait
/// up to `timeout` for all of them to exit; returns whether they did. A wrapper that only
/// launches the real runtime (as Muse's does) would otherwise die alone and orphan it, so the
/// runtime is asked first, and the pinned process once the runtime has gone or half the time
/// has passed. Nothing is signalled unless `identity` is still the live process pinned.
pub(crate) fn end_process_tree(identity: &CustomProcessIdentity, timeout: Duration) -> bool {
    if !live_custom_process(identity.pid).is_ok_and(|observed| observed.identity == *identity) {
        return false;
    }
    let children = process_children_map();
    let mut tree = vec![identity.pid];
    let mut index = 0;
    while index < tree.len() {
        for pid in children.get(&tree[index]).into_iter().flatten() {
            if !tree.contains(pid) {
                tree.push(*pid);
            }
        }
        index += 1;
    }
    let alive = |pid: u64| {
        // SAFETY: signal 0 only probes that the process exists.
        i32::try_from(pid).is_ok_and(|pid| unsafe { libc::kill(pid, 0) } == 0)
    };
    let terminate = |pid: u64| {
        if let Ok(pid) = i32::try_from(pid) {
            // SAFETY: SIGTERM to a process of the pinned harness's own tree.
            unsafe {
                libc::kill(pid, libc::SIGTERM);
            }
        }
    };
    let descendants = &tree[1..];
    for pid in descendants.iter().rev() {
        terminate(*pid);
    }
    let start = Instant::now();
    let deadline = start + timeout;
    let mut pinned_asked = descendants.is_empty();
    if pinned_asked {
        terminate(identity.pid);
    }
    loop {
        if !pinned_asked
            && (descendants.iter().all(|pid| !alive(*pid)) || start.elapsed() >= timeout / 2)
        {
            // The pinned process is still the one pinned only while its start time matches.
            if live_custom_process(identity.pid)
                .is_ok_and(|observed| observed.identity == *identity)
            {
                terminate(identity.pid);
            }
            pinned_asked = true;
        }
        let pinned_alive =
            live_custom_process(identity.pid).is_ok_and(|observed| observed.identity == *identity);
        if !pinned_alive && descendants.iter().all(|pid| !alive(*pid)) {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        thread::sleep(Duration::from_millis(100));
    }
}

fn supported_shell_name(path: &Path) -> bool {
    let Some(mut name) = path.file_name().and_then(|value| value.to_str()) else {
        return false;
    };
    if let Some(value) = name.strip_suffix(" (deleted)") {
        name = value;
    }
    SUPPORTED_PANE_SHELLS.contains(&name)
}

pub(crate) fn supported_shell_process(pid: u64) -> Result<Option<LiveCustomProcess>> {
    let observed = live_custom_process(pid)?;
    Ok(supported_shell_name(&observed.executable_path).then_some(observed))
}

/// The sorted task ids of `pid` under `proc_root`, or `None` when the
/// process is gone or its task set cannot be proven: an idle-shell proof
/// treats either as "not proven idle", never as an error and never as idle
/// (#1506 rust-client-proc-readers-under-load).
fn process_task_ids_in(proc_root: &Path, pid: u64) -> Option<Vec<String>> {
    let root = proc_root.join(pid.to_string()).join("task");
    let mut tasks = Vec::new();
    for entry in fs::read_dir(&root).ok()? {
        tasks.push(entry.ok()?.file_name().into_string().ok()?);
    }
    tasks.sort();
    if tasks.is_empty()
        || tasks.len() > MAX_SHELL_TASKS
        || tasks.iter().any(|task| {
            task.is_empty()
                || !task.bytes().all(|byte| byte.is_ascii_digit())
                || task.parse::<u64>().ok().is_none_or(|value| value == 0)
        })
    {
        return None;
    }
    Some(tasks)
}

/// Whether `pid` provably has no descendants under `proc_root`.
/// Inconclusive is `false` (fail safe): a record that stays readable but
/// unparseable may be a live descendant mis-read, so it refuses the
/// proof instead of erroring it, while a vanished or empty record is a
/// process that exited (#1506, reusing the #1495 rule).
fn process_has_no_descendants_in(proc_root: &Path, pid: u64) -> bool {
    let Some(before) = process_task_ids_in(proc_root, pid) else {
        return false;
    };
    let task_root = proc_root.join(pid.to_string()).join("task");
    let mut children_supported = true;
    for task in &before {
        let path = task_root.join(task).join("children");
        let mut file = match File::open(&path) {
            Ok(file) => file,
            Err(error)
                if error.kind() == io::ErrorKind::NotFound
                    || error.raw_os_error() == Some(libc::ESRCH) =>
            {
                children_supported = false;
                break;
            }
            Err(_) => return false,
        };
        let mut children = Vec::with_capacity(MAX_CHILDREN_BYTES.saturating_add(1));
        if file
            .by_ref()
            .take((MAX_CHILDREN_BYTES + 1) as u64)
            .read_to_end(&mut children)
            .is_err()
        {
            return false;
        }
        if children.len() > MAX_CHILDREN_BYTES
            || children
                .split(|byte| byte.is_ascii_whitespace())
                .any(|token| !token.is_empty())
        {
            return false;
        }
    }
    if children_supported {
        return process_task_ids_in(proc_root, pid).as_ref() == Some(&before);
    }

    fn proc_parents(proc_root: &Path) -> Option<HashMap<u64, u64>> {
        let entries = fs::read_dir(proc_root).ok()?;
        let mut parents = HashMap::new();
        let mut numeric_entries = 0_usize;
        for entry in entries {
            let entry = entry.ok()?;
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            if name.is_empty() || !name.bytes().all(|byte| byte.is_ascii_digit()) {
                continue;
            }
            numeric_entries += 1;
            if numeric_entries > MAX_PROC_ENTRIES {
                return None;
            }
            let process = name.parse::<u64>().ok()?;
            // A vanished or empty record is a process that exited (#1495
            // classification): it is no live descendant at this scan's
            // end, and the two-complete-scan rule below re-checks. A
            // record that stays readable but unparseable may be a live
            // descendant mis-read, so it makes this scan inconclusive,
            // never "no descendants" (#1506).
            match proc_stat_parent(proc_root, process) {
                ProcStatParent::Parent(parent) => {
                    if process > 0 {
                        parents.insert(process, parent);
                    }
                }
                ProcStatParent::Gone => continue,
                ProcStatParent::Malformed => return None,
            }
        }
        Some(parents)
    }

    fn has_descendant(pid: u64, parents: &HashMap<u64, u64>) -> bool {
        let mut children: HashMap<u64, Vec<u64>> = HashMap::new();
        for (&process, &parent) in parents {
            children.entry(parent).or_default().push(process);
        }
        let mut pending = children.get(&pid).cloned().unwrap_or_default();
        let mut seen = HashSet::new();
        while let Some(process) = pending.pop() {
            if seen.insert(process) {
                pending.extend(children.get(&process).into_iter().flatten().copied());
            }
        }
        !seen.is_empty()
    }

    // Rely only on complete scans (every live record classified): a
    // scan that met a malformed record is discarded, and two consecutive
    // complete scans with no descendant, under a stable task set, prove
    // the shell idle. A descendant found on any complete scan settles it
    // at once; never completing two scans is inconclusive.
    let mut clean_scans = 0_usize;
    let mut attempts = 0_usize;
    while clean_scans < 2 && attempts < 16 {
        attempts += 1;
        match proc_parents(proc_root) {
            Some(parents) if has_descendant(pid, &parents) => return false,
            Some(_) => clean_scans += 1,
            None => clean_scans = 0,
        }
    }
    clean_scans >= 2 && process_task_ids_in(proc_root, pid).as_ref() == Some(&before)
}

pub(crate) fn process_has_no_descendants(pid: u64) -> Result<bool> {
    Ok(process_has_no_descendants_in(Path::new("/proc"), pid))
}

fn safe_executable_metadata(metadata: &fs::Metadata) -> bool {
    metadata.is_file()
        && metadata.permissions().mode() & 0o111 != 0
        && metadata.permissions().mode() & 0o022 == 0
        && metadata.dev() > 0
        && metadata.ino() > 0
}

fn pin_harness_executable(path: PathBuf) -> Result<PinnedHarnessExecutable> {
    let mut image = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&path)
        .map_err(|error| {
            AdapterError::unavailable(format!(
                "cannot pin custom harness executable {}: {error}",
                path.display()
            ))
        })?;
    let metadata = image.metadata().map_err(|error| {
        AdapterError::unavailable(format!(
            "cannot inspect pinned custom harness executable {}: {error}",
            path.display()
        ))
    })?;
    if !safe_executable_metadata(&metadata) {
        return Err(AdapterError::unavailable(format!(
            "refusing unsafe pinned custom harness executable: {}",
            path.display()
        )));
    }
    let mut magic = [0_u8; 4];
    image.read_exact(&mut magic).map_err(|error| {
        AdapterError::unavailable(format!(
            "cannot read pinned custom harness executable {}: {error}",
            path.display()
        ))
    })?;
    if magic != *b"\x7fELF" {
        return Err(AdapterError::unavailable(format!(
            "custom harness executable must be an ELF image, not a script or binfmt payload: {}",
            path.display()
        )));
    }
    let revalidated = image.metadata().map_err(|error| {
        AdapterError::unavailable(format!(
            "cannot revalidate pinned custom harness executable {}: {error}",
            path.display()
        ))
    })?;
    let current = fs::metadata(&path).map_err(|error| {
        AdapterError::unavailable(format!(
            "cannot recheck custom harness executable {}: {error}",
            path.display()
        ))
    })?;
    if !safe_executable_metadata(&revalidated)
        || !safe_executable_metadata(&current)
        || revalidated.dev() != metadata.dev()
        || revalidated.ino() != metadata.ino()
        || current.dev() != metadata.dev()
        || current.ino() != metadata.ino()
    {
        return Err(AdapterError::unavailable(format!(
            "custom harness executable changed while it was pinned: {}",
            path.display()
        )));
    }
    Ok(PinnedHarnessExecutable {
        path,
        _image: image,
        device: metadata.dev(),
        inode: metadata.ino(),
    })
}

/// Whether `value` has the shape of an effort word: 1-32 lowercase ASCII letters, digits, `_` or
/// `-`. Only the shape is checked, never a list of known efforts, so a harness that reports an
/// effort agentctl has not heard of is still read.
pub(crate) fn muse_effort(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 32
        && value.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_' || byte == b'-'
        })
}

/// Return only Muse's bounded downgrade sentence and its explicit effective effort.
pub(crate) fn muse_startup_metadata(screen: &str) -> (Option<String>, Option<String>) {
    for raw_line in screen.lines() {
        let line = raw_line.trim();
        if !line.is_ascii() || line.len() > 256 {
            continue;
        }
        let Some(rest) = line.strip_prefix("reasoning effort ") else {
            continue;
        };
        let Some((unavailable, effective)) = rest.rsplit_once("; using ") else {
            continue;
        };
        let Some((requested, detail)) = unavailable.split_once(" is not available") else {
            continue;
        };
        if !muse_effort(requested) || !muse_effort(effective) {
            continue;
        }
        // Either there is no trailing detail at all, or it is a parenthesised aside. Named rather
        // than written inline: clippy refuses the inline form as a non-minimal boolean, and its
        // own suggested rewrite folds the two acceptable shapes into one negated disjunction that
        // no longer says which shapes are acceptable.
        let detail_is_acceptable =
            detail.is_empty() || (detail.starts_with(" (") && detail.ends_with(')'));
        if !detail_is_acceptable {
            continue;
        }
        return (Some(line.to_owned()), Some(effective.to_owned()));
    }
    (None, None)
}

/// Recognize only Muse's workspace-trust dialog: an explicit trust
/// question with a selectable option block anchored at the screen
/// bottom, drawn before any composer exists. Transcript prose
/// mentioning trust — a review line, a quoted probe error, a quoted
/// question — is not the dialog, however the words appear (#2969
/// muse-trust-prompt-false-positive).
pub(crate) fn muse_trust_prompt(screen: &str) -> bool {
    if muse_verified_process_composer(screen) || muse_screen_has_composer(screen) {
        return false;
    }
    let lines: Vec<&str> = screen.lines().collect();
    let mut last = lines.len();
    while last > 0 && lines[last - 1].trim().is_empty() {
        last -= 1;
    }
    if last == 0 {
        return false;
    }
    for (index, line) in lines.iter().enumerate() {
        // The question may wrap onto the next line.
        let joined = match lines.get(index + 1) {
            Some(next) => format!("{} {}", line.trim(), next.trim()),
            None => line.trim().to_owned(),
        };
        let lowered = joined.to_ascii_lowercase();
        let question = lowered.contains("trust this workspace")
            || lowered.contains("trust this folder")
            || (lowered.contains("do you trust")
                && (lowered.contains("workspace") || lowered.contains("folder")));
        if !question {
            continue;
        }
        // A turn marker on or above the question means a conversation
        // quoted it; the dialog is drawn on a fresh screen with no
        // transcript.
        let own = line.trim_start();
        if own.starts_with('◆') || own.starts_with('◇') || own.starts_with('❯') {
            continue;
        }
        if lines[..index].iter().any(|above| {
            above.contains('◆') || above.contains('◇') || above.trim_start().starts_with('❯')
        }) {
            continue;
        }
        // The option block sits below the question, past any body
        // lines and blank padding: rows with an optional cursor and
        // optional numbering, contiguous once started, anchored at
        // the screen bottom with at most one footer line below. A
        // turn marker between the question and the block means a
        // conversation intervened, so the scan stops there.
        let yes_no = |label: &str| {
            ["yes", "no"].iter().any(|prefix| {
                label.strip_prefix(prefix).is_some_and(|rest| {
                    !rest
                        .chars()
                        .next()
                        .is_some_and(|ch| ch.is_ascii_alphabetic())
                })
            })
        };
        let mut cursor_row: Option<(Option<u32>, String)> = None;
        let mut numbers: Vec<u32> = Vec::new();
        let mut block_last = 0usize;
        for (offset, raw) in lines[index + 1..last].iter().enumerate() {
            let row_index = index + 1 + offset;
            let text = raw.trim();
            if text.is_empty() {
                continue;
            }
            if text.starts_with('◆') || text.starts_with('◇') {
                break;
            }
            let (cursor, rest) = match text.chars().next() {
                Some(glyph @ ('❯' | '›' | '⟩')) => {
                    (true, text[glyph.len_utf8()..].trim_start())
                }
                _ => (false, text),
            };
            let (number, label) = match rest.split_once(['.', ')']) {
                Some((digits, label))
                    if !digits.is_empty()
                        && digits.bytes().all(|byte| byte.is_ascii_digit())
                        && label.starts_with(char::is_whitespace) =>
                {
                    (digits.parse::<u32>().ok(), label.trim())
                }
                _ => (None, rest),
            };
            if cursor || number.is_some() {
                block_last = row_index;
                if let Some(number) = number {
                    numbers.push(number);
                }
                if cursor {
                    cursor_row = Some((number, label.to_ascii_lowercase()));
                }
            } else if yes_no(&label.to_ascii_lowercase()) {
                // An unnumbered plain option row extends the block;
                // without this the row plus a footer reads as two
                // lines below the block and the dialog is missed.
                block_last = row_index;
            } else if cursor_row.is_some() || !numbers.is_empty() {
                break;
            }
        }
        let Some((cursor_number, label)) = cursor_row else {
            continue;
        };
        // Anchored at the bottom: at most one nonblank line below
        // the block, and that line is a footer hint, never a turn
        // marker (a marker below means the dialog was quoted).
        let below: Vec<&str> = lines[block_last + 1..last]
            .iter()
            .copied()
            .filter(|line| !line.trim().is_empty())
            .collect();
        if below.len() > 1 {
            continue;
        }
        if let Some(footer) = below.first() {
            let footer = footer.trim_start();
            if footer.starts_with('◆') || footer.starts_with('◇') || footer.starts_with('❯') {
                continue;
            }
        }
        // A numbered block is a continuing sequence around the
        // cursor: some other row numbered one step away. Requiring
        // every row within one step of the cursor would reject a
        // three-option block whenever the cursor sits at an edge.
        let numbered_block = cursor_number.is_some_and(|number| {
            numbers.len() >= 2 && numbers.iter().any(|other| other.abs_diff(number) == 1)
        });
        if yes_no(&label) || numbered_block {
            return true;
        }
    }
    false
}

/// Whether `screen` shows Muse 1.4.24's plugin-hooks trust dialog ("Review plugin
/// hooks", with "Trust all and continue" and "Continue without trusting"; Esc
/// continues without trusting) (#1893 agentctl-launch-failed-but-live).
///
/// The dialog takes the pane before any composer exists, so a launch that only
/// waits for an idle composer reads it as a launch that never came up. This
/// loose match only names the state; answering takes the strict match in
/// [`muse_hooks_trust_dialog`]. A screen with a composer is a live session,
/// so scrollback prose quoting the dialog's words never names the state
/// (#2969 muse-trust-prompt-false-positive).
pub(crate) fn muse_hooks_trust_prompt(screen: &str) -> bool {
    if muse_verified_process_composer(screen) || muse_screen_has_composer(screen) {
        return false;
    }
    let lowered = screen.to_ascii_lowercase();
    lowered.contains("review plugin hooks") && lowered.contains("continue without trusting")
}

const HOOKS_TRUST_OPTIONS: [&str; 3] = [
    "review hooks",
    "trust all and continue",
    "continue without trusting",
];
const HOOKS_TRUST_MARKERS: [char; 3] = ['❯', '›', '⟩'];
const HOOKS_TRUST_BODY: [&str; 2] = [
    "hooks run commands on your machine when their event matches.",
    "approval follows the declaration, including after script updates.",
];
/// Turn and prompt markers a transcript draws; one above the title
/// means the dialog text is quoted in a conversation, not drawn by Muse.
const HOOKS_TRUST_TURN_MARKERS: [char; 5] = ['❯', '›', '⟩', '◆', '◇'];

/// The count on one ASCII-lowered hook-count line (#1949): ASCII
/// digits only, and a value over `u32` is no count line at all,
/// while zero and leading zeros stay accepted.
fn hooks_trust_count_line(line: &str) -> Option<u32> {
    let line = line.strip_suffix('.').unwrap_or(line);
    let numbers = line.strip_suffix(" new or changed hooks need your trust")?;
    if numbers.is_empty() || !numbers.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    numbers.parse().ok()
}

/// Muse's plugin-hooks trust dialog parsed at the screen's bottom:
/// the shown hook count and the selected option index.
struct HooksTrustBlock {
    count: u32,
    selected: usize,
}

/// Parse the dialog anchored at the screen bottom (#1932): the
/// choose/confirm footer must be the last nonblank line, the three
/// option rows contiguous directly above it with exactly one cursor
/// (`❯` or `›`) on one of them, the "Review plugin hooks" title
/// within the block above, and exactly one hook-count line between
/// the title and the options -- real Muse always draws it, so a
/// shortened form without it is never answered (#1949). A composer
/// frame anywhere vetoes the match, so a working lane whose
/// transcript quotes the dialog (which always has its composer
/// below) never matches.
fn hooks_trust_block(screen: &str) -> Option<HooksTrustBlock> {
    if muse_verified_process_composer(screen) || muse_screen_has_composer(screen) {
        return None;
    }
    let lines: Vec<&str> = screen.lines().collect();
    let mut footer = lines.len();
    while footer > 0 && lines[footer - 1].trim().is_empty() {
        footer -= 1;
    }
    if footer == 0
        || !lines[footer - 1]
            .to_ascii_lowercase()
            .contains("up/down to choose")
    {
        return None;
    }
    let footer = footer - 1;
    let mut options_end = footer.checked_sub(1)?;
    if lines[options_end].trim().is_empty() {
        // One blank line may sit between the options and the footer.
        options_end = options_end.checked_sub(1)?;
    }
    let first_option = options_end.checked_sub(2)?;
    let mut selected = None;
    for (offset, expected) in HOOKS_TRUST_OPTIONS.iter().enumerate() {
        let mut line = lines[first_option + offset].trim_start();
        for marker in HOOKS_TRUST_MARKERS {
            if let Some(rest) = line.strip_prefix(marker) {
                if selected.is_some() {
                    return None;
                }
                selected = Some(offset);
                line = rest.trim_start();
                break;
            }
        }
        let text = line.trim().to_ascii_lowercase();
        let numbered = format!("{}. ", offset + 1);
        let text = text.strip_prefix(&numbered).unwrap_or(&text);
        if text != *expected {
            return None;
        }
    }
    let selected = selected?;
    // Search for the title up to the top of the screen (the gap grows
    // with pane height): only blank lines, the dialog's own body
    // lines, and its one hook-count line may sit between the title
    // and the options. The count is parsed here, in the gap, never
    // searched for on the screen afterwards (#1949).
    let mut title = None;
    let mut count = None;
    for index in (0..first_option).rev() {
        let text = lines[index].trim().to_ascii_lowercase();
        if text == "review plugin hooks" {
            title = Some(index);
            break;
        }
        if let Some(shown) = hooks_trust_count_line(&text) {
            if count.is_some() {
                return None;
            }
            count = Some(shown);
        } else if !text.is_empty() && !HOOKS_TRUST_BODY.contains(&text.as_str()) {
            return None;
        }
    }
    let title = title?;
    let count = count?;
    // A turn marker above the title means the text is a quote inside a
    // conversation (a scrolled working lane), not Muse's own dialog.
    if lines[..title].iter().any(|line| {
        line.trim_start()
            .chars()
            .next()
            .is_some_and(|glyph| HOOKS_TRUST_TURN_MARKERS.contains(&glyph))
    }) {
        return None;
    }
    Some(HooksTrustBlock { count, selected })
}

/// Whether `screen` is exactly Muse's plugin-hooks trust dialog.
///
/// Strict and bottom-anchored (#1932): see [`hooks_trust_block`].
/// Anything else (a permission prompt, a different trust dialog, an
/// approve-command prompt, the dialog quoted in a transcript) is never
/// answered; if option 3's text is missing or reworded this is false
/// and the caller refuses to act.
pub(crate) fn muse_hooks_trust_dialog(screen: &str) -> bool {
    hooks_trust_block(screen).is_some()
}

/// A launch's plugin-hooks trust answer (#1932): the policy decision and
/// the two outcomes the launch layer logs. "decline" selects option 3
/// ("Continue without trusting"), "trust" option 2 ("Trust all and
/// continue"); Esc is never the answer.
pub struct HooksTrustAnswer<'a> {
    /// The policy decision: "decline" or "trust".
    pub decision: &'a str,
    /// Called with the decision and shown hook count after confirming.
    pub answered: &'a mut dyn FnMut(&str, u32),
    /// Called once when a near-miss dialog is seen and not answered.
    pub refused: &'a mut dyn FnMut(),
}

/// Muse's ruled editor, its status order and the proofs that input reached it.
mod muse_editor;
pub(crate) use muse_editor::*;

#[derive(Debug)]
pub(crate) struct BoundedOutput {
    pub status: ExitStatus,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

/// Capture a subprocess while enforcing wall-clock and byte bounds on multiplexed output pipes.
pub(crate) fn bounded_output(command: Command, timeout: Duration) -> io::Result<BoundedOutput> {
    bounded_output_with_cancellation(command, timeout, &|| false)
}

/// The failure of a control command that its caller's cancel check stopped, once its process
/// group was shut down. A cancellation whose cleanup is uncertain carries that uncertainty in
/// its message instead, and so is not this.
#[derive(Debug)]
struct ControlCommandCancelled;

impl std::fmt::Display for ControlCommandCancelled {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("control command was cancelled")
    }
}

impl std::error::Error for ControlCommandCancelled {}

/// Whether a control command failed only because its caller cancelled it: not on an
/// interrupted system call, a timeout, a failure to start, or a cancellation whose process
/// cleanup is uncertain.
fn is_clean_cancellation(error: &io::Error) -> bool {
    error
        .get_ref()
        .is_some_and(|inner| inner.is::<ControlCommandCancelled>())
}

/// The failure of a Herdr call whose control command failed with `error`. Only the cancellation
/// itself fails a call as cancelled, so that a service that is stopping can take it for the stop
/// (#291 stop-lost-wakeup). A call that runs out of time, cannot start, or leaves its process
/// cleanup uncertain while its caller is cancelling still fails as an unavailable Herdr: a herdr
/// child that may still be running is reported, not taken for a clean stop.
fn herdr_invocation_error(error: io::Error) -> AdapterError {
    let message = format!("cannot invoke Herdr: {error}");
    if is_clean_cancellation(&error) {
        AdapterError::cancelled(message)
    } else {
        AdapterError::unavailable(message)
    }
}

fn bounded_output_with_cancellation(
    command: Command,
    timeout: Duration,
    cancelled: &dyn Fn() -> bool,
) -> io::Result<BoundedOutput> {
    bounded_output_with_cancellation_and_shutdown(
        command,
        timeout,
        cancelled,
        &mut ProcessPluginChild::shutdown,
    )
}

fn bounded_output_with_cancellation_and_shutdown(
    command: Command,
    timeout: Duration,
    cancelled: &dyn Fn() -> bool,
    shutdown: &mut dyn FnMut(&mut ProcessPluginChild, Duration) -> io::Result<ExitStatus>,
) -> io::Result<BoundedOutput> {
    let deadline = Instant::now().checked_add(timeout).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "control command timeout is too large",
        )
    })?;
    let mut captured = CapturedProcess::spawn(command)?;
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let mut stdout_eof = false;
    let mut stderr_eof = false;
    loop {
        let was_cancelled = cancelled();
        if was_cancelled || Instant::now() >= deadline {
            // ProcessPluginChild's live atomic supervisor pins the private process-group identity
            // until shutdown has signalled the group. In particular, no reaped command leader can
            // turn this cleanup into a signal to a numerically reused process group. Escaped
            // setsid descendants can retain their copies of these pipes, but dropping our readers
            // below is nonblocking and does not wait for their EOF.
            let primary = if was_cancelled {
                io::Error::new(io::ErrorKind::Interrupted, ControlCommandCancelled)
            } else {
                io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!("control command timed out after {}s", timeout.as_secs()),
                )
            };
            return match shutdown(&mut captured.child, Duration::ZERO) {
                Ok(_) => Err(primary),
                Err(cleanup) => Err(io::Error::new(
                    primary.kind(),
                    format!("{primary}; process cleanup is uncertain: {cleanup}"),
                )),
            };
        }
        if !stdout_eof {
            stdout_eof = drain_available(
                &mut captured.stdout,
                &mut stdout,
                CONTROL_STDOUT_BYTES,
                "stdout",
            )?;
        }
        if !stderr_eof {
            stderr_eof = drain_available(
                &mut captured.stderr,
                &mut stderr,
                CONTROL_STDERR_BYTES,
                "stderr",
            )?;
        }
        // executable_status uses waitid(P_PIDFD, WNOWAIT): observing exit does not release the
        // executable's numeric identity before the pinned private group has been terminated.
        if stdout_eof && stderr_eof && captured.child.executable_status()?.is_some() {
            let status = shutdown(&mut captured.child, Duration::ZERO)?;
            return Ok(BoundedOutput {
                status,
                stdout,
                stderr,
            });
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        poll_capture(
            (!stdout_eof).then_some(&captured.stdout),
            (!stderr_eof).then_some(&captured.stderr),
            remaining.min(CAPTURE_POLL_INTERVAL),
        )?;
    }
}

struct CapturedProcess {
    child: ProcessPluginChild,
    stdout: File,
    stderr: File,
}

impl CapturedProcess {
    #[cfg(target_os = "linux")]
    fn spawn(mut command: Command) -> io::Result<Self> {
        let (stderr, stderr_writer) = pipe_cloexec()?;
        // ProcessPluginChild deliberately sends a protocol plugin's stderr to /dev/null. Herdr is
        // an ordinary control command, so restore this private capture pipe after Command has
        // installed its standard descriptors but before exec. The captured OwnedFd keeps the
        // writer live in the pre-exec child and O_CLOEXEC closes the extra copy on successful exec.
        unsafe {
            command.pre_exec(move || loop {
                if libc::dup2(stderr_writer.as_raw_fd(), libc::STDERR_FILENO) >= 0 {
                    return Ok(());
                }
                let error = io::Error::last_os_error();
                if error.kind() != io::ErrorKind::Interrupted {
                    return Err(error);
                }
            });
        }
        let mut child = ProcessPluginChild::spawn(command)?;
        let (stdout, stdin) = child.take_transport()?;
        drop(stdin);
        set_nonblocking(&stdout)?;
        set_nonblocking(&stderr)?;
        Ok(Self {
            child,
            stdout,
            stderr,
        })
    }

    #[cfg(not(target_os = "linux"))]
    fn spawn(_command: Command) -> io::Result<Self> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "bounded control commands require Linux pidfd supervision",
        ))
    }
}

#[cfg(target_os = "linux")]
fn pipe_cloexec() -> io::Result<(File, OwnedFd)> {
    let mut descriptors = [-1_i32; 2];
    // SAFETY: descriptors points to writable storage for exactly two file descriptors.
    if unsafe { libc::pipe2(descriptors.as_mut_ptr(), libc::O_CLOEXEC) } < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: successful pipe2 returned two fresh descriptors owned by this function.
    Ok(unsafe {
        (
            File::from_raw_fd(descriptors[0]),
            OwnedFd::from_raw_fd(descriptors[1]),
        )
    })
}

fn set_nonblocking(file: &File) -> io::Result<()> {
    // SAFETY: fcntl receives a live descriptor and F_GETFL has no third argument.
    let flags = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETFL) };
    if flags < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: F_SETFL accepts the retrieved flags plus O_NONBLOCK for the same descriptor.
    if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn drain_available(
    reader: &mut File,
    output: &mut Vec<u8>,
    limit: usize,
    stream: &str,
) -> io::Result<bool> {
    let mut drained = 0;
    let mut buffer = [0_u8; 16 * 1024];
    while drained < CAPTURE_READ_BURST {
        let remaining = limit.saturating_sub(output.len());
        let read_bound = remaining.saturating_add(1).min(buffer.len());
        match reader.read(&mut buffer[..read_bound]) {
            Ok(0) => return Ok(true),
            Ok(count) if count > remaining => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("control command {stream} exceeds its {limit}-byte limit"),
                ));
            }
            Ok(count) => {
                output.extend_from_slice(&buffer[..count]);
                drained += count;
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(false),
            Err(error) => return Err(error),
        }
    }
    Ok(false)
}

fn poll_capture(stdout: Option<&File>, stderr: Option<&File>, timeout: Duration) -> io::Result<()> {
    let mut descriptors = [
        libc::pollfd {
            fd: stdout.map_or(-1, AsRawFd::as_raw_fd),
            events: libc::POLLIN,
            revents: 0,
        },
        libc::pollfd {
            fd: stderr.map_or(-1, AsRawFd::as_raw_fd),
            events: libc::POLLIN,
            revents: 0,
        },
    ];
    let milliseconds = timeout
        .as_millis()
        .max(u128::from(!timeout.is_zero()))
        .min(i32::MAX as u128) as i32;
    // SAFETY: descriptors is initialized and remains live for the matching array length.
    let result = unsafe {
        libc::poll(
            descriptors.as_mut_ptr(),
            descriptors.len() as libc::nfds_t,
            milliseconds,
        )
    };
    if result >= 0 {
        return Ok(());
    }
    let error = io::Error::last_os_error();
    // Return EINTR to the absolute-deadline owner loop instead of restarting the full relative
    // timeout here; a signal stream must not extend control-command cancellation indefinitely.
    if error.kind() == io::ErrorKind::Interrupted {
        #[cfg(all(test, target_os = "linux"))]
        POLL_CAPTURE_INTERRUPTS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        return Ok(());
    }
    Err(error)
}

/// One terminal pane and its owning tab and workspace.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Pane {
    /// Herdr pane identifier.
    pub pane_id: String,
    /// Herdr tab identifier.
    pub tab_id: String,
    /// Herdr workspace identifier.
    pub workspace_id: String,
}

/// One recorded Herdr agent entry and its restore counters (#2662).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AgentEntry {
    /// The pane the entry names.
    pub pane_id: String,
    /// Entry revision; zero until the entry is first revised after a restore.
    pub revision: u64,
    /// Entry state-change sequence; zero until the entry first changes state.
    pub state_change_seq: u64,
}

/// Herdr's report on one tab (`tab get`): its workspace, how many panes it holds, and the
/// status of an agent Herdr recognises in it. A field the reply omits is `None`; callers
/// that act on a tab treat a missing field as unknown, never as empty.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TabInfo {
    /// The workspace that holds the tab.
    pub workspace_id: Option<String>,
    /// How many panes the tab holds.
    pub pane_count: Option<u64>,
    /// The status of an agent Herdr recognises in the tab; any non-null value counts.
    pub agent_status: Option<String>,
}

/// Identity and readiness fields for one interactive-agent pane.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AgentPaneInfo {
    /// Herdr pane identifier.
    pub pane_id: String,
    /// Owning workspace identifier.
    pub workspace_id: String,
    /// Pane working directory as reported by Herdr.
    pub cwd: String,
    /// Interactive agent implementation, when Herdr recognizes one.
    pub agent: Option<String>,
    /// Native Herdr agent status, or `"unknown"` when no status was reported.
    pub status: String,
    /// Agent name carried by the stable session identity, when present.
    pub session_agent: Option<String>,
    /// Stable session value, when present.
    pub session_value: Option<String>,
    /// Scrollback geometry, when Herdr reports it.
    pub scroll: Option<PaneScroll>,
    /// Herdr terminal the pane holds, when `pane get` reported it.
    pub terminal_id: Option<String>,
    /// Herdr tab that contains the pane, when `pane get` reported it.
    pub tab_id: Option<String>,
    /// Herdr's own status before agentctl's screen-derived override, when a managed client
    /// overrode it (#734 chat-status-disagreement). `None` when nobody did.
    pub reported_status: Option<String>,
}

/// What `agent get NAME` reports about one named Herdr agent.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AgentIdentity {
    /// Exact Herdr agent name.
    pub name: String,
    /// Pane the named agent occupies.
    pub pane_id: String,
    /// Tab of that pane, when reported.
    pub tab_id: Option<String>,
    /// Terminal of that pane, when reported.
    pub terminal_id: Option<String>,
}

impl AgentPaneInfo {
    /// Whether Herdr reports that the pane keeps no scrollback, so its visible screen is all it
    /// holds. A full-screen program such as Claude Code redraws one screen in place and keeps
    /// none. An unreported geometry is unknown, not none.
    pub fn keeps_no_scrollback(&self) -> bool {
        self.scroll
            .is_some_and(|scroll| scroll.max_offset_from_bottom == 0)
    }
}

/// Scrollback geometry of one pane, in terminal rows.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PaneScroll {
    /// Rows the view is scrolled up from the bottom.
    pub offset_from_bottom: u64,
    /// Most rows the view can scroll up: the scrollback the pane keeps.
    pub max_offset_from_bottom: u64,
    /// Rows on the visible screen.
    pub viewport_rows: u64,
}

/// Captured result of one external command invocation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CommandOutput {
    /// Conventional numeric process status; zero denotes success.
    pub status: i32,
    /// Captured standard output decoded as UTF-8 with replacement.
    pub stdout: String,
    /// Captured standard error decoded as UTF-8 with replacement.
    pub stderr: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AgentStartupTimeout {
    id: String,
    error: AgentStartupTimeoutError,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AgentStartupTimeoutError {
    code: String,
    message: String,
}

fn codex_startup_timeout(output: &CommandOutput) -> bool {
    output.status == 1
        && output.stdout.trim().is_empty()
        && serde_json::from_str::<AgentStartupTimeout>(&output.stderr).is_ok_and(|response| {
            response.id == "cli:agent:start"
                && response.error.code == "timeout"
                && response.error.message == "timed out waiting for agent startup"
        })
}

/// Herdr refused `agent start` because the pane was not an available shell. Herdr decides
/// that before it types anything into the pane.
fn agent_pane_busy(output: &CommandOutput) -> bool {
    output.status != 0 && herdr_error_code(&output.stderr).as_deref() == Some("agent_pane_busy")
}

/// Herdr positively reported the pane as not found.
fn missing_pane(error: &AdapterError) -> bool {
    herdr_error_code(&error.to_string()).as_deref() == Some("pane_not_found")
}

/// How often a refused launch looks at its pane again.
const SHELL_READINESS_POLL: Duration = Duration::from_millis(250);

/// The least a Codex launch is watched for readiness after Herdr's own startup wait timed out
/// (never longer than the startup timeout itself). It is watched until the startup deadline.
const CODEX_STARTUP_GRACE: Duration = Duration::from_secs(15);

/// The longest Herdr's own readiness wait runs for a Codex launch (#921
/// codex-ready-detection). Herdr waits for an idle prompt, which a Codex resuming an active
/// goal never shows (it starts working at once), and which an older detection manifest may
/// never recognise; it then waits out the whole startup timeout before agentctl looks. After
/// this long agentctl's own verified screen check takes over for the rest of the deadline.
const CODEX_HERDR_READY_WAIT: Duration = if cfg!(test) {
    Duration::from_millis(400)
} else {
    Duration::from_secs(15)
};

/// How often that watch looks at the pane again.
const CODEX_STARTUP_POLL: Duration = Duration::from_millis(500);

/// How many of the last non-blank screen rows a startup timeout quotes.
const STARTUP_SCREEN_ROWS: usize = 6;

/// The startup screen rows a timeout quotes: the last [`STARTUP_SCREEN_ROWS`] non-blank rows,
/// trimmed, each cut to 160 characters, joined with ` | `.
fn startup_screen_evidence(screen: &str) -> String {
    let rows = screen
        .lines()
        .map(str::trim)
        .filter(|row| !row.is_empty())
        .collect::<Vec<_>>();
    rows[rows.len().saturating_sub(STARTUP_SCREEN_ROWS)..]
        .iter()
        .map(|row| match row.char_indices().nth(160) {
            Some((end, _)) => format!("{}…", &row[..end]),
            None => (*row).to_owned(),
        })
        .collect::<Vec<_>>()
        .join(" | ")
}

/// One look at a pane that Herdr refused as busy.
enum ShellObservation {
    /// No agent, and the pane's shell alone in the foreground.
    Available,
    /// Not available yet, with what was seen.
    Busy(String),
    /// No longer the pane the launch was offered: closed, or holding another terminal.
    Replaced(String),
}

/// Direct Herdr CLI adapter; executable availability is checked when used.
#[derive(Clone, Debug)]
pub struct HerdrClient {
    executable: PathBuf,
    /// Whether the running server advertises `input-expect`, read once.
    input_expect: std::sync::OnceLock<bool>,
    /// Read-only answers kept for one watch pass; `None` asks Herdr every time.
    snapshot: Option<std::sync::Arc<PassSnapshot>>,
}

/// The read-only Herdr queries a pass snapshot answers once: listings, single-object gets,
/// process information and screen reads. Everything else, every input above all, is always
/// sent to Herdr.
const SNAPSHOT_QUERIES: [[&str; 2]; 10] = [
    ["pane", "list"],
    ["pane", "get"],
    ["pane", "process-info"],
    ["pane", "read"],
    ["agent", "list"],
    ["agent", "get"],
    ["workspace", "list"],
    ["workspace", "get"],
    ["tab", "list"],
    ["tab", "get"],
];

/// Herdr's read-only answers during one pass of `agentctl watch-agents` (#571
/// watch-agents-scale). Checking one agent asks Herdr for the same pane, agent, workspace and
/// process information several times over (its status, then its screen, each verifying the
/// pane), so a registry of sixty agents in a workspace of a hundred panes made hundreds of
/// serial calls a pass. Within a pass each distinct query runs once, concurrent askers wait for
/// the one answer, and a `pane get` or `agent get` is answered from the pass's one `pane list`
/// or `agent list` when that listing names it. Every call is bounded by the snapshot's own
/// timeout and is cancelled at the pass's deadline.
/// One query's answer within a pass, shared by every caller that asks while it is running.
type SnapshotAnswer = std::sync::Arc<std::sync::OnceLock<Result<CommandOutput>>>;

#[derive(Debug)]
struct PassSnapshot {
    call_timeout: Duration,
    deadline: std::sync::Mutex<Option<Instant>>,
    answers: std::sync::Mutex<HashMap<Vec<String>, SnapshotAnswer>>,
}

impl PassSnapshot {
    fn expired(&self) -> bool {
        self.deadline
            .lock()
            .expect("snapshot deadline lock poisoned")
            .is_some_and(|deadline| Instant::now() >= deadline)
    }

    /// Drop every kept answer: an input or other effect through this client (typing into a
    /// pane, pressing a key, reporting a status) can change what any of them would say, so
    /// the next read must ask Herdr again (#1323 muse-drawn-prompt-missed).
    fn invalidate(&self) {
        self.answers
            .lock()
            .expect("snapshot answers lock poisoned")
            .clear();
    }

    fn forget(&self, args: &[String], slot: &SnapshotAnswer) {
        let mut answers = self.answers.lock().expect("snapshot answers lock poisoned");
        if answers
            .get(args)
            .is_some_and(|current| std::sync::Arc::ptr_eq(current, slot))
        {
            answers.remove(args);
        }
    }

    fn slot(&self, args: &[String]) -> SnapshotAnswer {
        self.answers
            .lock()
            .expect("snapshot answers lock poisoned")
            .entry(args.to_vec())
            .or_default()
            .clone()
    }
}

/// The entry for `id` in a memoized `pane list` or `agent list`, rewrapped as the answer of the
/// matching `pane get` or `agent get`: Herdr prints the same object in both.
fn listed_answer(
    listing: &CommandOutput,
    collection: &str,
    key: &str,
    id: &str,
    kind: &str,
) -> Option<CommandOutput> {
    if listing.status != 0 {
        return None;
    }
    let document = serde_json::from_str::<Value>(&listing.stdout).ok()?;
    // Only a unique match is answered: Herdr refuses a name two terminals share, so that case
    // is left to Herdr itself.
    let mut matches = document["result"][collection]
        .as_array()?
        .iter()
        .filter(|entry| entry[key].as_str() == Some(id));
    let entry = matches.next()?;
    if matches.next().is_some() {
        return None;
    }
    let (noun, field) = match kind {
        "pane" => ("pane", "pane_info"),
        _ => ("agent", "agent_info"),
    };
    let answer = serde_json::json!({
        "id": format!("cli:{noun}:get"),
        "result": {noun: entry, "type": field},
    });
    Some(CommandOutput {
        status: 0,
        stdout: answer.to_string(),
        stderr: String::new(),
    })
}

/// One plugin hook pre-trusted through Muse's own approve verb (#1972).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MuseHookPretrust {
    /// The plugin that declares the hook.
    pub plugin_id: String,
    /// Muse's stable capability id for the hook.
    pub stable_id: String,
    /// The definition hash Muse confirmed trust of.
    pub definition_hash: String,
}

/// The outcome of one hook pre-trust pass (#1972): never an error.
#[derive(Debug, Default)]
pub struct MusePretrustReport {
    /// Hooks Muse confirmed trusted at the inspected hash.
    pub approved: Vec<MuseHookPretrust>,
    /// Every step that did not verify, as a warning for the caller.
    pub failures: Vec<String>,
}

/// Hooks one `muse plugins inspect` document says need trust (#1972).
///
/// Only `review_needed` (never trusted) and `modified` (trusted hash no
/// longer matches) hooks count; a hook rejected at its current hash and
/// anything that is not a hook (skills, invocation preapprovals) is left
/// exactly as it is. A candidate counts only when it demonstrably
/// belongs to the plugin that was inspected: its `plugin_id` must name
/// that plugin and its stable id must be that plugin's hook id
/// (`plugin:<plugin>:hook:...`), never a bare plugin id — the blanket
/// approval form, which would also trust skill preapprovals — and
/// never an id that could be read as a command-line flag.
pub(crate) fn muse_pretrust_candidates(
    document: &Value,
    inspected_plugin: &str,
) -> Vec<MuseHookPretrust> {
    let Some(capabilities) = document
        .get("runtime_capabilities")
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };
    let mut candidates = Vec::new();
    for entry in capabilities {
        if !matches!(
            entry.get("status").and_then(Value::as_str),
            Some("review_needed" | "modified")
        ) {
            continue;
        }
        let Some(candidate) = entry.get("candidate") else {
            continue;
        };
        if candidate.get("kind").and_then(Value::as_str) != Some("hook") {
            continue;
        }
        let (Some(plugin_id), Some(stable_id), Some(definition_hash)) = (
            candidate.get("plugin_id").and_then(Value::as_str),
            candidate.get("stable_id").and_then(Value::as_str),
            candidate.get("definition_hash").and_then(Value::as_str),
        ) else {
            continue;
        };
        if plugin_id.is_empty() || stable_id.is_empty() || definition_hash.is_empty() {
            continue;
        }
        if plugin_id != inspected_plugin
            || !stable_id.starts_with(&format!("plugin:{inspected_plugin}:hook:"))
            || stable_id.starts_with('-')
        {
            continue;
        }
        candidates.push(MuseHookPretrust {
            plugin_id: inspected_plugin.to_owned(),
            stable_id: stable_id.to_owned(),
            definition_hash: definition_hash.to_owned(),
        });
    }
    candidates
}

/// The whole pre-trust pass against one muse binary (#1972).
///
/// Split from `HerdrClient::pretrust_muse_hooks` so tests can run the
/// real pass against a fake binary. The pass shares one 20-second
/// deadline and stops after the first timeout, so a hung muse cannot
/// stall a launch or a restore. Calls run in the launch's cwd with
/// the launch's environment and closed stdin; HOME is the account
/// home unless the launch environment names one, matching the
/// other edition's handling.
pub(crate) fn pretrust_muse_hooks_at(
    executable: &Path,
    environment: &[String],
    cwd: &Path,
) -> MusePretrustReport {
    /// One muse call's failure: (message, timed out).
    type CallFailure = (String, bool);
    let deadline = Instant::now() + Duration::from_secs(20);
    let run_muse = |args: &[String]| -> std::result::Result<Value, CallFailure> {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(("pre-trust timed out after 20s; stopping".to_owned(), true));
        }
        let mut command = Command::new(executable);
        command
            .args(args)
            .current_dir(cwd)
            .stdin(std::process::Stdio::null());
        let mut home_overlaid = false;
        for entry in environment {
            if let Some((key, value)) = entry.split_once('=') {
                if !key.is_empty() {
                    home_overlaid |= key == "HOME";
                    command.env(key, value);
                }
            }
        }
        if !home_overlaid {
            if let Ok(home) = account_home() {
                command.env("HOME", home);
            }
        }
        let output =
            bounded_output_with_cancellation(command, remaining, &|| false).map_err(|error| {
                let timed_out = error.kind() == io::ErrorKind::TimedOut;
                (
                    if timed_out {
                        "pre-trust timed out after 20s; stopping".to_owned()
                    } else {
                        format!("cannot invoke muse: {error}")
                    },
                    timed_out,
                )
            })?;
        if output.status.code().unwrap_or(1) != 0 {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
            let stdout = String::from_utf8_lossy(&output.stdout).trim().to_owned();
            let detail = if stderr.is_empty() { stdout } else { stderr };
            return Err((
                if detail.is_empty() {
                    format!("exit {}", output.status.code().unwrap_or(1))
                } else {
                    detail
                },
                false,
            ));
        }
        let document: Value = serde_json::from_slice(&output.stdout)
            .map_err(|_| ("muse returned non-JSON output".to_owned(), false))?;
        if let Some(message) = document
            .get("error")
            .and_then(|error| error.get("message"))
            .and_then(Value::as_str)
        {
            return Err((message.to_owned(), false));
        }
        Ok(document)
    };
    let listed = match run_muse(&strings(&["plugins", "list", "--json"])) {
        Ok(listed) => listed,
        Err((failure, _)) => {
            return MusePretrustReport {
                approved: Vec::new(),
                failures: vec![format!("muse plugins list: {failure}")],
            };
        }
    };
    let mut plugin_ids: Vec<String> = Vec::new();
    if let Some(plugins) = listed.get("plugins").and_then(Value::as_array) {
        for entry in plugins {
            // Fail closed: only a record that says enabled exactly is
            // inspected, and never under a flag-like id.
            if entry
                .get("record")
                .and_then(|record| record.get("enabled"))
                .and_then(Value::as_bool)
                != Some(true)
            {
                continue;
            }
            let plugin_id = entry
                .get("plugin")
                .and_then(|plugin| plugin.get("id"))
                .and_then(Value::as_str)
                .or_else(|| {
                    entry
                        .get("record")
                        .and_then(|record| record.get("id"))
                        .and_then(Value::as_str)
                });
            if let Some(plugin_id) = plugin_id.filter(|id| !id.is_empty() && !id.starts_with('-')) {
                plugin_ids.push(plugin_id.to_owned());
            }
        }
    }
    let mut report = MusePretrustReport::default();
    for plugin_id in plugin_ids {
        let inspected = match run_muse(&strings(&["plugins", "inspect", &plugin_id, "--json"])) {
            Ok(inspected) => inspected,
            Err((failure, timed_out)) => {
                report
                    .failures
                    .push(format!("muse plugins inspect {plugin_id}: {failure}"));
                if timed_out {
                    return report;
                }
                continue;
            }
        };
        for candidate in muse_pretrust_candidates(&inspected, &plugin_id) {
            let answer = match run_muse(&strings(&[
                "plugins",
                "approve",
                &candidate.stable_id,
                "--json",
            ])) {
                Ok(answer) => answer,
                Err((failure, timed_out)) => {
                    report.failures.push(format!(
                        "muse plugins approve {}: {failure}",
                        candidate.stable_id
                    ));
                    if timed_out {
                        return report;
                    }
                    continue;
                }
            };
            let confirmed = answer
                .get("runtime_capabilities")
                .and_then(Value::as_array)
                .and_then(|items| {
                    items.iter().find(|item| {
                        item.get("stable_id").and_then(Value::as_str)
                            == Some(candidate.stable_id.as_str())
                    })
                });
            let verified = answer.get("decision").and_then(Value::as_str) == Some("approve")
                && confirmed.is_some_and(|item| {
                    item.get("enabled").and_then(Value::as_bool) == Some(true)
                        && item.get("trusted_definition_hash").and_then(Value::as_str)
                            == Some(candidate.definition_hash.as_str())
                });
            if verified {
                report.approved.push(candidate);
            } else {
                let now_trusted = confirmed
                    .and_then(|item| item.get("trusted_definition_hash"))
                    .and_then(Value::as_str)
                    .unwrap_or("nothing");
                report.failures.push(format!(
                    "muse plugins approve {}: Muse now trusts {now_trusted}, \
                     not the inspected {}",
                    candidate.stable_id, candidate.definition_hash
                ));
            }
        }
    }
    report
}

impl HerdrClient {
    /// Select a configured Herdr executable. Only the direct adapter is supported.
    pub fn with_executable(adapter: &str, executable: &Path) -> Result<Self> {
        if adapter != "direct" {
            return Err(AdapterError::unavailable(
                "agentctl supports direct Herdr access only",
            ));
        }
        Ok(Self {
            executable: executable.to_owned(),
            input_expect: std::sync::OnceLock::new(),
            snapshot: None,
        })
    }
    /// The Herdr executable this client was configured with, exactly as
    /// given: a printed command pins it so a copy cannot prove death
    /// against a different Herdr (#3000).
    pub fn executable(&self) -> &Path {
        &self.executable
    }
    /// Whether the configured Herdr executable is there at all (#3402).
    /// A start asks before it writes a record, so a host with no Herdr
    /// refuses by name instead of retaining a `launch_failed` record
    /// that list and doctor then trip over. Only presence is proved: a
    /// server that isn't answering still fails the launch itself, and
    /// that record is worth keeping, because a tab may exist.
    pub fn executable_present(&self) -> Result<()> {
        resolve_executable(&self.executable).map(|_| ())
    }
    /// Answer read-only queries once per pass, each call bounded by `call_timeout`; see
    /// [`Self::begin_pass`]. Meant only for an observer such as `agentctl watch-agents`, which
    /// types into no pane through this client.
    #[must_use]
    pub fn snapshotting(mut self, call_timeout: Duration) -> Self {
        self.snapshot = Some(std::sync::Arc::new(PassSnapshot {
            call_timeout,
            deadline: std::sync::Mutex::new(None),
            answers: std::sync::Mutex::new(HashMap::new()),
        }));
        self
    }
    /// Forget the previous pass's answers, and cancel every call still running at `deadline`.
    /// Does nothing on a client that does not snapshot.
    pub fn begin_pass(&self, deadline: Option<Instant>) {
        if let Some(snapshot) = &self.snapshot {
            snapshot
                .answers
                .lock()
                .expect("snapshot answers lock poisoned")
                .clear();
            *snapshot
                .deadline
                .lock()
                .expect("snapshot deadline lock poisoned") = deadline;
        }
    }
    /// The pane's `scroll.offset_from_bottom` is zero in this pass's answers: its visible rows
    /// end at the newest output. `false` when unknown.
    pub fn pane_at_bottom(&self, pane_id: &str) -> bool {
        self.call(&strings(&["pane", "get", pane_id]), "pane get")
            .ok()
            .is_some_and(|result| result["pane"]["scroll"]["offset_from_bottom"] == 0)
    }
    /// Pre-trust Muse plugin hooks through `muse plugins approve` (#1972).
    ///
    /// Muse persists hook trust in its own settings store, keyed by
    /// stable capability id with the trusted definition hash; the
    /// supported writer is the `muse plugins` CLI, so agentctl never
    /// edits Muse's files. Each enabled plugin is inspected, and each
    /// hook Muse reports as `review_needed` or `modified` is approved
    /// by its exact stable id — never a blanket plugin approval, which
    /// would also trust skill invocation preapprovals — and counted
    /// only when Muse's answer confirms the inspected hash. Changed
    /// hooks therefore still prompt (and #1932's dialog answer remains
    /// the fallback). This never fails: every problem is reported and
    /// the caller launches anyway.
    pub fn pretrust_muse_hooks(&self, environment: &[String], cwd: &Path) -> MusePretrustReport {
        let executable = match resolve_harness_executable("muse") {
            Ok(executable) => executable,
            Err(error) => {
                return MusePretrustReport {
                    approved: Vec::new(),
                    failures: vec![error.to_string()],
                };
            }
        };
        pretrust_muse_hooks_at(&executable, environment, cwd)
    }

    fn invoke_with_timeout(&self, args: &[String], timeout: Duration) -> Result<CommandOutput> {
        self.invoke_with_timeout_and_cancellation(args, timeout, &|| false)
    }
    fn invoke_with_timeout_and_cancellation(
        &self,
        args: &[String],
        timeout: Duration,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<CommandOutput> {
        let Some(snapshot) = self.snapshot.as_deref() else {
            return self.invoke_now(args, timeout, cancelled);
        };
        let timeout = timeout.min(snapshot.call_timeout);
        let bounded = || cancelled() || snapshot.expired();
        let query = args.len() >= 2
            && SNAPSHOT_QUERIES
                .iter()
                .any(|[noun, verb]| args[0] == *noun && args[1] == *verb);
        if !query {
            // Not a read the snapshot keeps: an effect. Whatever it does can change a
            // pane's screen or status, so no kept answer may be served after it; a
            // delivery that typed through this client would otherwise poll the
            // screen from before its own paste all pass long and report a drawn
            // prompt as never drawn (#1323 muse-drawn-prompt-missed). The watcher's
            // queue drain has its own client now and resets this one after it
            // (#2834 agentctl-delivery-lag).
            snapshot.invalidate();
            return self.invoke_now(args, timeout, &bounded);
        }
        let slot = snapshot.slot(args);
        let answer = slot
            .get_or_init(|| {
                let listed = match (args[0].as_str(), args[1].as_str(), args.get(2)) {
                    ("pane", "get", Some(pane)) if args.len() == 3 => self
                        .invoke_with_timeout_and_cancellation(
                            &strings(&["pane", "list"]),
                            timeout,
                            cancelled,
                        )
                        .ok()
                        .and_then(|listing| {
                            listed_answer(&listing, "panes", "pane_id", pane, "pane")
                        }),
                    ("agent", "get", Some(name)) if args.len() == 3 => self
                        .invoke_with_timeout_and_cancellation(
                            &strings(&["agent", "list"]),
                            timeout,
                            cancelled,
                        )
                        .ok()
                        .and_then(|listing| {
                            listed_answer(&listing, "agents", "name", name, "agent")
                        }),
                    _ => None,
                };
                match listed {
                    Some(answer) => Ok(answer),
                    None => self.invoke_now(args, timeout, &bounded),
                }
            })
            .clone();
        // Herdr's refusal is an answer and is kept; a call that could not finish (it timed out,
        // was cancelled, or could not start) is not, so the next asker tries again instead of
        // every agent in the pass inheriting one transient failure.
        if answer.is_err() {
            snapshot.forget(args, &slot);
        }
        answer
    }
    fn invoke_now(
        &self,
        args: &[String],
        timeout: Duration,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<CommandOutput> {
        let executable = resolve_executable(&self.executable)?;
        let mut command = Command::new(executable);
        command.args(args);
        let output = bounded_output_with_cancellation(command, timeout, cancelled)
            .map_err(herdr_invocation_error)?;
        Ok(CommandOutput {
            status: output.status.code().unwrap_or(1),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        })
    }
    /// Invoke and validate the corresponding Herdr agent-control operation.
    pub fn workspace_id_for_label(&self, label: &str) -> Result<Option<String>> {
        let workspaces = self.workspace_entries()?;
        unique_label_id(&workspaces, "workspace_id", label, "workspace")
    }
    /// Every workspace Herdr lists, including ones holding no pane.
    pub fn workspace_ids(&self) -> Result<Vec<String>> {
        self.workspace_entries()?
            .iter()
            .map(|entry| required_string(entry, "workspace_id", "workspace list entry"))
            .collect()
    }
    /// Invoke and validate the corresponding Herdr agent-control operation.
    pub fn create_workspace(
        &self,
        label: &str,
        cwd: &str,
        environment: &[String],
    ) -> Result<(String, String, String)> {
        let arguments = workspace_create_arguments(label, cwd, environment);
        let result = self.call(&arguments, &format!("workspace create {label:?}"))?;
        let workspace = required_object(&result, "workspace", "workspace create")?;
        let tab = required_object(&result, "tab", "workspace create")?;
        let pane = required_object(&result, "root_pane", "workspace create")?;
        Ok((
            required_string(workspace, "workspace_id", "workspace create")?,
            required_string(tab, "tab_id", "workspace create")?,
            required_string(pane, "pane_id", "workspace create")?,
        ))
    }
    /// Invoke and validate the corresponding Herdr agent-control operation.
    pub fn create_tab(
        &self,
        workspace_id: &str,
        label: &str,
        cwd: &str,
        environment: &[String],
    ) -> Result<String> {
        let arguments = tab_create_arguments(workspace_id, label, cwd, environment);
        let result = self.call(&arguments, &format!("tab create {label:?}"))?;
        let tab = match result.get("tab") {
            Some(value) => value
                .as_object()
                .ok_or_else(|| AdapterError::unavailable("tab create: 'tab' is not an object"))?,
            None => &result,
        };
        required_string(tab, "tab_id", "tab create")
    }
    /// Invoke and validate the corresponding Herdr agent-control operation.
    pub fn rename_tab(&self, tab_id: &str, label: &str) -> Result<()> {
        self.call(
            &strings(&["tab", "rename", tab_id, label]),
            &format!("tab rename {tab_id}"),
        )?;
        Ok(())
    }
    /// Invoke and validate the corresponding Herdr agent-control operation.
    pub fn close_tab(&self, tab_id: &str) -> Result<()> {
        self.call_ok(
            &strings(&["tab", "close", tab_id]),
            &format!("tab close {tab_id}"),
        )
    }
    /// Invoke and validate the corresponding Herdr agent-control operation.
    pub fn start_agent(
        &self,
        name: &str,
        kind: &str,
        pane_id: &str,
        arguments: &[String],
        timeout: Duration,
    ) -> Result<()> {
        if timeout.is_zero() || timeout > Duration::from_secs(300) {
            return Err(AdapterError::unavailable(
                "agent startup timeout must be between 0 and 300 seconds",
            ));
        }
        // This observation is required only for the additional readiness proof. A native
        // successful launch does not depend on the fallback's inspection being available.
        let initial = if kind == "codex" {
            self.pane_info(pane_id).ok()
        } else {
            None
        };
        let herdr_timeout = if kind == "codex" {
            timeout.min(CODEX_HERDR_READY_WAIT)
        } else {
            timeout
        };
        let mut args = strings(&[
            "agent",
            "start",
            name,
            "--kind",
            kind,
            "--pane",
            pane_id,
            "--timeout",
        ]);
        args.extend([
            herdr_timeout.as_millis().max(1).to_string(),
            "--".to_owned(),
        ]);
        args.extend_from_slice(arguments);
        // A fresh pane's login shell can still hold its terminal for longer than Herdr's own
        // short readiness retry, so `agent start` is refused with `agent_pane_busy`. Herdr
        // refuses before typing anything, so the launch is offered again, in this pane only,
        // once it is an available shell, until the startup deadline.
        let deadline = Instant::now() + timeout;
        let mut pinned_terminal = None;
        let result = loop {
            let result = self.invoke_with_timeout(&args, herdr_timeout + CONTROL_TIMEOUT)?;
            if !agent_pane_busy(&result) {
                break result;
            }
            if let Err(observed) =
                self.await_available_shell(pane_id, &mut pinned_terminal, deadline)
            {
                return Err(AdapterError::unavailable(format!(
                    "agent start {name:?}: {}; pane {pane_id} did not become an available shell within {}s: {observed}",
                    stderr_detail(&result),
                    timeout.as_secs_f64()
                )));
            }
        };
        if result.status != 0 {
            let resumed = (arguments.len() >= 2
                && arguments[0] == "resume"
                && !arguments[1].starts_with('-'))
            .then(|| arguments[1].as_str());
            if codex_startup_timeout(&result)
                && initial.as_ref().is_some_and(|initial| {
                    self.codex_ready_after_startup_timeout(
                        name,
                        initial,
                        resumed,
                        deadline
                            .saturating_duration_since(Instant::now())
                            .max(timeout.min(CODEX_STARTUP_GRACE)),
                    )
                })
            {
                return Ok(());
            }
            if herdr_error_code(&result.stderr).as_deref() == Some("timeout") {
                return Err(AdapterError::unavailable(format!(
                    "agent start {name:?}: {}; {}",
                    stderr_detail(&result),
                    self.startup_observation(name, kind, pane_id)
                )));
            }
            return Err(AdapterError::unavailable(format!(
                "agent start {name:?}: {}{}",
                stderr_detail(&result),
                self.launch_failure_hint(kind, pane_id)
                    .map(|hint| format!("; {hint}"))
                    .unwrap_or_default()
            )));
        }
        Ok(())
    }

    /// The remedy a failed launch's pane screen proves, if any: see
    /// [`crate::harness::HarnessAdapter::launch_failure`]. Best effort: a
    /// screen that cannot be read keeps the generic launch error.
    fn launch_failure_hint(&self, kind: &str, pane_id: &str) -> Option<String> {
        let adapter = crate::harness::adapter(kind)?;
        let screen = self.read(pane_id, "visible", None).ok()?;
        adapter.launch_failure(&screen).map(str::to_owned)
    }

    /// Wait until `pane_id` is an available shell as Herdr's `agent start` defines it: no agent
    /// in the pane and the pane's own shell alone in its foreground process group, seen twice
    /// in a row. The pane must keep the terminal it had at the first look (`pinned_terminal`),
    /// so a replaced terminal or a closed pane ends the wait at once. On failure, returns what
    /// was last observed.
    fn await_available_shell(
        &self,
        pane_id: &str,
        pinned_terminal: &mut Option<Option<String>>,
        deadline: Instant,
    ) -> std::result::Result<(), String> {
        let mut last = "it looked like an available shell, but Herdr kept refusing it".to_owned();
        let mut consecutive = 0;
        loop {
            match self.available_shell_observation(pane_id, pinned_terminal) {
                ShellObservation::Available => {
                    consecutive += 1;
                    if consecutive >= 2 {
                        return Ok(());
                    }
                }
                ShellObservation::Busy(observed) => {
                    consecutive = 0;
                    last = observed;
                }
                ShellObservation::Replaced(observed) => return Err(observed),
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(last);
            }
            thread::sleep(SHELL_READINESS_POLL.min(remaining));
        }
    }

    fn available_shell_observation(
        &self,
        pane_id: &str,
        pinned_terminal: &mut Option<Option<String>>,
    ) -> ShellObservation {
        let info = match self.pane_info(pane_id) {
            Ok(info) => info,
            Err(error) if missing_pane(&error) => {
                return ShellObservation::Replaced(format!("the pane is gone: {error}"))
            }
            Err(error) => return ShellObservation::Busy(error.to_string()),
        };
        let pinned = pinned_terminal.get_or_insert_with(|| info.terminal_id.clone());
        if info.pane_id != pane_id || info.terminal_id != *pinned {
            return ShellObservation::Replaced(format!(
                "the pane now holds terminal {:?}, not the {:?} it was created with",
                info.terminal_id, pinned
            ));
        }
        if let Some(agent) = info.agent {
            return ShellObservation::Busy(format!("Herdr reports agent {agent:?} in the pane"));
        }
        let state = match self.pane_process_state(pane_id, &|| false) {
            Ok(state) => state,
            Err(error) => return ShellObservation::Busy(error.to_string()),
        };
        if state.foreground_process_group_id == state.shell_pid && shell_alone_in_foreground(&state)
        {
            return ShellObservation::Available;
        }
        let processes = state
            .processes
            .iter()
            .map(|process| {
                let pid = process.get("pid").and_then(Value::as_u64).unwrap_or(0);
                let command = foreground_argv0(process)
                    .ok()
                    .flatten()
                    .or_else(|| process.get("name").and_then(Value::as_str))
                    .unwrap_or("?");
                format!("{pid} {command}")
            })
            .collect::<Vec<_>>();
        ShellObservation::Busy(format!(
            "shell {} is not alone in the foreground: group {} holds [{}]",
            state.shell_pid,
            state.foreground_process_group_id,
            processes.join(", ")
        ))
    }

    /// Prove a Codex launch ready after Herdr's exact startup timeout, looking again until
    /// `grace` has passed: Codex can still be drawing its composer (a startup hook, a slow
    /// gateway) when Herdr gives up.
    ///
    /// Herdr waits for an idle prompt. A fresh harness can instead sit at an unknown status with
    /// an idle composer. A harness resuming `resumed` with an active goal starts working at once
    /// and is never idle: it is ready when Herdr reports Codex working, any native session Herdr
    /// reports is the resumed one, and the same pinned harness process stays the pane's only
    /// foreground process across the observation.
    fn codex_ready_after_startup_timeout(
        &self,
        name: &str,
        initial: &AgentPaneInfo,
        resumed: Option<&str>,
        grace: Duration,
    ) -> bool {
        if initial.agent.is_some()
            || initial
                .terminal_id
                .as_deref()
                .is_none_or(|value| value.is_empty() || value.contains('\0'))
        {
            return false;
        }
        let deadline = Instant::now() + grace;
        loop {
            if self
                .codex_ready_once_after_startup_timeout(name, initial, resumed)
                .unwrap_or(false)
            {
                return true;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return false;
            }
            thread::sleep(CODEX_STARTUP_POLL.min(remaining));
        }
    }

    /// One observation for [`Self::codex_ready_after_startup_timeout`].
    ///
    /// Herdr 0.9.3 drops the name of an agent whose startup wait timed out, and never applies
    /// it later, though the harness keeps running in the pane and Herdr still reports it there.
    /// When `name` resolves to no agent at all, the pane is proved ready exactly as for a named
    /// agent, then its agent is given `name` and the name must resolve to the same pane and
    /// terminal before the final re-confirmation.
    fn codex_ready_once_after_startup_timeout(
        &self,
        name: &str,
        initial: &AgentPaneInfo,
        resumed: Option<&str>,
    ) -> Result<bool> {
        let info = self.pane_info(&initial.pane_id)?;
        if info.pane_id != initial.pane_id
            || info.workspace_id != initial.workspace_id
            || info.cwd != initial.cwd
            || info.tab_id != initial.tab_id
            || info.terminal_id != initial.terminal_id
        {
            return Ok(false);
        }
        let same_presentation = |named: &AgentIdentity| {
            named.pane_id == info.pane_id
                && named.tab_id == info.tab_id
                && named.terminal_id == info.terminal_id
        };
        let named = match self.agent_identity(name) {
            Ok(named) if same_presentation(&named) => Some(named),
            Ok(_) => return Ok(false),
            Err(error)
                if herdr_error_code(&error.to_string()).as_deref() == Some("agent_not_found") =>
            {
                None
            }
            Err(error) => return Err(error),
        };
        let Some(identity) = self.harness_identity(&info.pane_id, "codex")? else {
            return Ok(false);
        };
        let working = resumed.is_some()
            && info.agent.as_deref() == Some("codex")
            && info.status == "working"
            && match (info.session_agent.as_deref(), info.session_value.as_deref()) {
                (None, None) => true,
                (Some("codex"), Some(value)) => Some(value) == resumed,
                _ => false,
            };
        if !working && !self.codex_idle_ready_with_cancellation(&info, &|| false)? {
            return Ok(false);
        }
        let named = match named {
            Some(named) => named,
            None => {
                self.rename_agent(&info.pane_id, name)?;
                let named = self.agent_identity(name)?;
                if !same_presentation(&named) {
                    return Ok(false);
                }
                named
            }
        };
        Ok(self.agent_identity(name)? == named
            && self.pane_info(&info.pane_id)? == info
            && self.verify_harness_identity(&info.pane_id, &identity)?)
    }

    /// What a timed-out `agent start` left in its pane, for the error: Herdr's agent kind and
    /// status, its screen-rule verdict, whether `name` was applied, and the last screen rows.
    /// Claude Code's folder-trust dialog is named with its remedy (#3088
    /// claude-folder-trust-answer): Herdr owns this wait, so the timeout
    /// is the first look agentctl gets, and the quoted rows alone left
    /// a routine first launch reading as a stall. Each part is best
    /// effort; one Herdr cannot answer is reported as unavailable.
    fn startup_observation(&self, name: &str, kind: &str, pane_id: &str) -> String {
        let pane = match self.pane_info(pane_id) {
            Ok(info) => format!(
                "Herdr reports agent {} with status {}",
                info.agent.as_deref().unwrap_or("none"),
                info.status
            ),
            Err(error) => format!("pane {pane_id} unavailable ({error})"),
        };
        let verdict = self
            .invoke_with_timeout(&strings(&["agent", "explain", pane_id]), CONTROL_TIMEOUT)
            .ok()
            .filter(|completed| completed.status == 0)
            .map(|completed| explain_rule_summary(&completed.stdout))
            .unwrap_or_else(|| "no screen-rule verdict".to_owned());
        let naming = match self.agent_identity(name) {
            Ok(named) if named.pane_id == pane_id => format!("named {name:?}"),
            Ok(named) => format!("the name {name:?} belongs to pane {}", named.pane_id),
            Err(error)
                if herdr_error_code(&error.to_string()).as_deref() == Some("agent_not_found") =>
            {
                format!("the name {name:?} was not applied")
            }
            Err(_) => format!("the name {name:?} could not be checked"),
        };
        let mut trust = String::new();
        let screen = match self.read(pane_id, "visible", None) {
            Ok(screen) => {
                if kind == "claude" && crate::harness::claude::trust_prompt_with_refusal(&screen) {
                    trust = format!(
                        "Claude Code's folder-trust dialog is showing for the launch directory, \
                         and agentctl does not trust a folder on its own; inspect it with \
                         `agentctl prompts {name}` and, when that recognises it, choose an \
                         option with `agentctl answer {name} --option N`, otherwise answer it \
                         in the pane; no brief was delivered, so recover the record \
                         (`agentctl promote {name}` when its proofs hold) before sending one; "
                    );
                }
                match startup_screen_evidence(&screen) {
                    rows if rows.is_empty() => "blank".to_owned(),
                    rows => rows,
                }
            }
            Err(_) => "unreadable".to_owned(),
        };
        format!("{trust}observed: {pane} ({verdict}); {naming}; screen: {screen}")
    }

    fn pane_process_state(
        &self,
        pane_id: &str,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<PaneProcessState> {
        let result = self.call_with_cancellation(
            &strings(&["pane", "process-info", "--pane", pane_id]),
            &format!("pane process-info {pane_id}"),
            cancelled,
        )?;
        let info = required_object(&result, "process_info", "pane process-info")?;
        if required_string(info, "pane_id", "pane process-info")? != pane_id {
            return Err(AdapterError::unavailable(
                "pane process-info returned a different pane identity",
            ));
        }
        let shell_pid = info
            .get("shell_pid")
            .and_then(Value::as_u64)
            .filter(|value| *value > 0 && *value <= i32::MAX as u64)
            .ok_or_else(|| {
                AdapterError::unavailable(
                    "pane process-info: shell_pid is not a positive Linux process id",
                )
            })?;
        let foreground_process_group_id = info
            .get("foreground_process_group_id")
            .and_then(Value::as_u64)
            .filter(|value| *value > 0 && *value <= i32::MAX as u64)
            .ok_or_else(|| {
                AdapterError::unavailable(
                    "pane process-info: foreground_process_group_id is not a positive Linux process id",
                )
            })?;
        let processes = value_array(info.get("foreground_processes"), "foreground_processes")?;
        Ok(PaneProcessState {
            shell_pid,
            foreground_process_group_id,
            processes: foreground_process_entries(processes)?,
        })
    }

    fn foreground_processes(
        &self,
        pane_id: &str,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<(u64, Vec<Map<String, Value>>)> {
        let result = self.call_with_cancellation(
            &strings(&["pane", "process-info", "--pane", pane_id]),
            &format!("pane process-info {pane_id}"),
            cancelled,
        )?;
        let info = required_object(&result, "process_info", "pane process-info")?;
        if required_string(info, "pane_id", "pane process-info")? != pane_id {
            return Err(AdapterError::unavailable(
                "pane process-info returned a different pane identity",
            ));
        }
        let foreground_process_group_id = info
            .get("foreground_process_group_id")
            .and_then(Value::as_u64)
            .filter(|value| *value > 0 && *value <= i32::MAX as u64)
            .ok_or_else(|| {
                AdapterError::unavailable(
                    "pane process-info: foreground_process_group_id is not a positive Linux process id",
                )
            })?;
        let processes = value_array(info.get("foreground_processes"), "foreground_processes")?;
        Ok((
            foreground_process_group_id,
            foreground_process_entries(processes)?,
        ))
    }

    /// The session the pane's single foreground `harness` process resumes in
    /// its argv, when exactly one such process names exactly one (#947).
    pub fn foreground_session(&self, pane_id: &str, harness: &str) -> Result<Option<String>> {
        self.foreground_session_with_cancellation(pane_id, harness, &|| false)
    }

    pub(crate) fn foreground_session_with_cancellation(
        &self,
        pane_id: &str,
        harness: &str,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Option<String>> {
        let (_, processes) = self.foreground_processes(pane_id, cancelled)?;
        let mut sessions = Vec::new();
        for process in &processes {
            let Some(argv0) = foreground_argv0(process)? else {
                continue;
            };
            let name = Path::new(argv0)
                .file_name()
                .and_then(|value| value.to_str())
                .unwrap_or_default();
            if name.strip_suffix(" (deleted)").unwrap_or(name) != harness {
                continue;
            }
            let Some(argv) = process.get("argv") else {
                continue;
            };
            let argv: Vec<String> = match argv {
                Value::Array(values) => values
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect(),
                _ => continue,
            };
            sessions.extend(argv_session(harness, &argv));
        }
        Ok(if sessions.len() == 1 {
            Some(sessions.remove(0))
        } else {
            None
        })
    }

    /// Argument vectors of every foreground process in the pane, as Herdr reports
    /// them; empty when it reports none. Callers prove what a pane runs (for
    /// example `agentctl tail NAME`) instead of trusting a tab label (#1973).
    pub fn pane_foreground_argv(&self, pane_id: &str) -> Result<Vec<Vec<String>>> {
        let (_, processes) = self.foreground_processes(pane_id, &|| false)?;
        Ok(processes
            .iter()
            .filter_map(|process| match process.get("argv") {
                Some(Value::Array(values)) => Some(
                    values
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect(),
                ),
                _ => None,
            })
            .collect())
    }

    fn custom_harness_observed(
        &self,
        pane_id: &str,
        executable: &PinnedHarnessExecutable,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Option<CustomProcessIdentity>> {
        let (foreground_process_group_id, processes) =
            self.foreground_processes(pane_id, cancelled)?;
        let mut candidate = None;
        for process in processes {
            let pid = process
                .get("pid")
                .and_then(Value::as_u64)
                .filter(|value| *value > 0 && *value <= i32::MAX as u64)
                .ok_or_else(|| {
                    AdapterError::unavailable(
                        "foreground process: \"pid\" is not a positive Linux process id",
                    )
                })?;
            if foreground_argv0(&process)?.is_some_and(|argv0| {
                !fs::canonicalize(argv0).is_ok_and(|path| path == executable.path.as_path())
            }) {
                continue;
            }
            let observed = live_custom_process(pid)?;
            if observed.process_group_id != foreground_process_group_id
                || observed.identity.executable_device != executable.device
                || observed.identity.executable_inode != executable.inode
            {
                continue;
            }
            // Omitted argv carries no executable authority. The already-open launch image
            // and a coherent kernel observation can still establish this exact process.
            if candidate.replace(observed.identity).is_some() {
                return Err(AdapterError::unavailable(
                    "pane process-info returned multiple matching custom harness processes",
                ));
            }
        }
        Ok(candidate)
    }

    fn recorded_custom_harness_observed(
        &self,
        pane_id: &str,
        identity: &CustomProcessIdentity,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<bool> {
        if !identity.valid() {
            return Err(AdapterError::unavailable(
                "recorded custom process identity is invalid",
            ));
        }
        let (foreground_process_group_id, processes) =
            self.foreground_processes(pane_id, cancelled)?;
        let mut matches = 0_u8;
        for process in processes {
            let pid = process
                .get("pid")
                .and_then(Value::as_u64)
                .filter(|value| *value > 0 && *value <= i32::MAX as u64)
                .ok_or_else(|| {
                    AdapterError::unavailable(
                        "foreground process: \"pid\" is not a positive Linux process id",
                    )
                })?;
            if pid == identity.pid {
                matches = matches.saturating_add(1);
            }
        }
        if matches != 1 {
            return Ok(false);
        }
        let observed = live_custom_process(identity.pid)?;
        Ok(observed.process_group_id == foreground_process_group_id
            && observed.identity == *identity)
    }

    /// Require the fixed-location custom harness executable in one exact foreground pane.
    pub fn verify_custom_harness(
        &self,
        pane_id: &str,
        kind: &str,
        identity: Option<&CustomProcessIdentity>,
    ) -> Result<()> {
        self.verify_custom_harness_with_cancellation(pane_id, kind, identity, &|| false)
    }

    /// Prove that no child command owns the terminal and the foreground process
    /// group contains only the pane's Herdr-reported shell process.
    pub fn pane_is_idle_shell(&self, pane_id: &str) -> Result<bool> {
        Ok(self.pane_idle_shell_identity(pane_id)?.is_some())
    }

    fn idle_shell_proof(&self, state: &PaneProcessState) -> Result<Option<PaneShellProof>> {
        if state.foreground_process_group_id != state.shell_pid || state.processes.len() != 1 {
            return Ok(None);
        }
        let process = &state.processes[0];
        let pid = process
            .get("pid")
            .and_then(Value::as_u64)
            .filter(|value| *value > 0 && *value <= i32::MAX as u64)
            .ok_or_else(|| {
                AdapterError::unavailable(
                    "foreground process: \"pid\" is not a positive Linux process id",
                )
            })?;
        let argv0 = process
            .get("argv")
            .and_then(Value::as_array)
            .and_then(|values| values.first())
            .and_then(Value::as_str)
            .unwrap_or_default();
        let argv_executable = fs::canonicalize(argv0).ok();
        let kernel_executable = fs::canonicalize(format!("/proc/{}/exe", state.shell_pid)).ok();
        let Some(observed) = supported_shell_process(state.shell_pid)? else {
            return Ok(None);
        };
        if pid != state.shell_pid
            || argv_executable.is_none()
            || argv_executable != kernel_executable
            || observed.process_group_id != state.shell_pid
            || !process_has_no_descendants(state.shell_pid)?
        {
            return Ok(None);
        }
        let Some(confirmed) = supported_shell_process(state.shell_pid)? else {
            return Ok(None);
        };
        if confirmed.identity != observed.identity
            || confirmed.process_group_id != observed.process_group_id
            || confirmed.executable_path != observed.executable_path
        {
            return Ok(None);
        }
        Ok(Some(PaneShellProof {
            identity: observed.identity,
            executable_path: observed.executable_path,
        }))
    }

    /// Capture one stable supported idle-shell generation with no descendants.
    pub fn pane_idle_shell_identity(&self, pane_id: &str) -> Result<Option<PaneShellProof>> {
        let before = self.pane_process_state(pane_id, &|| false)?;
        let Some(proof) = self.idle_shell_proof(&before)? else {
            return Ok(None);
        };
        let after = self.pane_process_state(pane_id, &|| false)?;
        if after != before || self.idle_shell_proof(&after)?.as_ref() != Some(&proof) {
            return Ok(None);
        }
        Ok(Some(proof))
    }

    /// Capture the exact Linux process generation and executable image for a pane shell.
    pub fn pane_shell_identity(&self, pane_id: &str) -> Result<CustomProcessIdentity> {
        let state = self.pane_process_state(pane_id, &|| false)?;
        let observed = supported_shell_process(state.shell_pid)?
            .filter(|value| value.process_group_id == state.shell_pid)
            .ok_or_else(|| {
                AdapterError::unavailable(format!(
                    "cannot capture a supported identity-bound shell process for pane {pane_id}"
                ))
            })?;
        Ok(observed.identity)
    }

    /// Require the recorded shell generation and Herdr's strict idle-shell presentation.
    pub fn pane_is_same_idle_shell(
        &self,
        pane_id: &str,
        expected: &CustomProcessIdentity,
    ) -> Result<bool> {
        if !expected.valid() {
            return Err(AdapterError::unavailable(
                "recorded pane shell identity is invalid",
            ));
        }
        Ok(self
            .pane_idle_shell_identity(pane_id)?
            .is_some_and(|proof| proof.identity == *expected))
    }

    pub(crate) fn verify_custom_harness_with_cancellation(
        &self,
        pane_id: &str,
        kind: &str,
        identity: Option<&CustomProcessIdentity>,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<()> {
        let observed = if let Some(identity) = identity {
            // Do not consult the installation pathname here. An upgrade may have atomically
            // replaced it while this still-running process retains the recorded image inode.
            self.recorded_custom_harness_observed(pane_id, identity, cancelled)?
        } else if crate::unknown_harness::is_unknown(kind) {
            // An unknown harness has no installation path to resolve:
            // the pane's foreground leader is its identity (#913).
            self.harness_identity_with_cancellation(pane_id, kind, cancelled)?
                .is_some()
        } else {
            // Records without a durable process tuple retain strict current-path
            // check; never interpret a missing identity as a wildcard for a deleted executable.
            let executable = pin_harness_executable(resolve_harness_executable(kind)?)?;
            self.custom_harness_observed(pane_id, &executable, cancelled)?
                .is_some()
        };
        if !observed {
            return Err(AdapterError::unavailable(format!(
                "custom harness {kind:?} is not the foreground process in pane {pane_id}"
            )));
        }
        Ok(())
    }

    /// Answer Muse's plugin-hooks trust dialog in this exact pane (#1932).
    ///
    /// `decision` is the caller's policy: "decline" selects option 3
    /// ("Continue without trusting"), "trust" option 2 ("Trust all and
    /// continue"). The option is selected explicitly (Down, then Enter;
    /// Esc is never the answer). The screen is re-read and the strict
    /// dialog re-verified right before every keypress, so a stale or
    /// changed screen is never answered. Returns the hook count from
    /// the final re-read before Enter, or `None` when nothing was
    /// confirmed; the strict dialog always shows a count (#1949).
    pub fn answer_hooks_trust_dialog(
        &self,
        pane_id: &str,
        decision: &str,
        deadline: Instant,
    ) -> Result<Option<u32>> {
        if decision != "decline" && decision != "trust" {
            return Err(AdapterError::unavailable(format!(
                "unknown hooks-trust decision {decision:?}"
            )));
        }
        let target = if decision == "decline" { 2 } else { 1 };
        let fresh = |client: &Self| -> Result<Option<HooksTrustBlock>> {
            Ok(hooks_trust_block(&client.read(
                pane_id,
                "visible",
                Some(200),
            )?))
        };
        let Some(block) = fresh(self)? else {
            return Ok(None);
        };
        let mut selected = block.selected;
        if selected > target {
            // The cursor sits past the policy's option; never guess a
            // wrap-around, and never confirm the wrong option.
            return Ok(None);
        }
        while selected < target {
            // Re-read and re-verify right before this key: a dialog
            // that changed or went away stops with no further keys.
            let Some(block) = fresh(self)? else {
                return Ok(None);
            };
            if block.selected != selected {
                selected = block.selected;
                if selected > target {
                    return Ok(None);
                }
                continue;
            }
            self.send_keys(pane_id, "Down")?;
            // Wait until the cursor visibly advances one option; a
            // dialog that leaves, jumps, or does not move before the
            // deadline ends the answer with no Enter.
            let mut moved = false;
            while Instant::now() < deadline {
                let Some(block) = fresh(self)? else {
                    return Ok(None);
                };
                if block.selected == selected + 1 {
                    selected = block.selected;
                    moved = true;
                    break;
                }
                if block.selected != selected {
                    return Ok(None);
                }
                thread::sleep(
                    Duration::from_millis(50)
                        .min(deadline.saturating_duration_since(Instant::now())),
                );
            }
            if !moved {
                return Ok(None);
            }
        }
        // Re-read right before confirming: the cursor must sit exactly
        // on the policy's option in the dialog's own rows, and the
        // logged count is this final read's (#1949).
        let Some(block) = fresh(self)? else {
            return Ok(None);
        };
        if block.selected != target {
            return Ok(None);
        }
        self.send_keys(pane_id, "Enter")?;
        Ok(Some(block.count))
    }

    /// One launch look that did not settle (#3087
    /// muse-identity-launch-failed): remember it and pace the next
    /// look, because only the startup bound ends the wait. A pinned
    /// process the kernel proves dead is the exception, since no
    /// later look revives it and that failure stands at once.
    fn launch_unsettled(
        &self,
        observed: &CustomProcessIdentity,
        deadline: Instant,
        last_failure: &mut Option<AdapterError>,
        error: AdapterError,
    ) -> Result<()> {
        if self.process_liveness(observed) == ProcessLiveness::Dead {
            return Err(error);
        }
        *last_failure = Some(error);
        thread::sleep(
            Duration::from_millis(50).min(deadline.saturating_duration_since(Instant::now())),
        );
        Ok(())
    }

    /// Launch an otherwise unsupported TUI through one exact pane.
    ///
    /// This path never supplies input to a workspace-trust prompt. It proves
    /// the foreground executable, publishes a pane-local agent report, and
    /// re-reads that exact pane rather than consulting a name registry.
    #[allow(clippy::too_many_arguments)]
    pub fn start_pane_agent(
        &self,
        _name: &str,
        kind: &str,
        pane_id: &str,
        arguments: &[String],
        timeout: Duration,
        persist_identity: &mut dyn FnMut(CustomProcessIdentity) -> Result<()>,
        hooks_trust: Option<HooksTrustAnswer<'_>>,
    ) -> Result<()> {
        self.start_pane_agent_boxed(
            _name,
            kind,
            pane_id,
            arguments,
            timeout,
            persist_identity,
            false,
            hooks_trust,
        )
    }

    /// [`Self::start_pane_agent`] inside a slot box: the adapter's boxed
    /// executable and arguments replace the launcher's (the box is the sandbox).
    #[allow(clippy::too_many_arguments)]
    pub fn start_pane_agent_in_box(
        &self,
        name: &str,
        kind: &str,
        pane_id: &str,
        arguments: &[String],
        timeout: Duration,
        persist_identity: &mut dyn FnMut(CustomProcessIdentity) -> Result<()>,
        hooks_trust: Option<HooksTrustAnswer<'_>>,
    ) -> Result<()> {
        self.start_pane_agent_boxed(
            name,
            kind,
            pane_id,
            arguments,
            timeout,
            persist_identity,
            true,
            hooks_trust,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn start_pane_agent_boxed(
        &self,
        _name: &str,
        kind: &str,
        pane_id: &str,
        arguments: &[String],
        timeout: Duration,
        persist_identity: &mut dyn FnMut(CustomProcessIdentity) -> Result<()>,
        boxed: bool,
        mut hooks_trust: Option<HooksTrustAnswer<'_>>,
    ) -> Result<()> {
        if timeout.is_zero() || timeout > Duration::from_secs(300) {
            return Err(AdapterError::unavailable(
                "agent startup timeout must be between 0 and 300 seconds",
            ));
        }
        if kind.is_empty()
            || !kind.as_bytes()[0].is_ascii_lowercase()
            || !kind
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        {
            return Err(AdapterError::unavailable(
                "custom harness name must contain lowercase ASCII letters, digits, or hyphens",
            ));
        }
        let resolved = resolve_harness_executable(kind)?;
        let (executable, arguments) = if boxed {
            let adapter = crate::harness::adapter(kind);
            let boxed_path = adapter.and_then(|adapter| adapter.boxed_executable(&resolved));
            let boxed_path = match boxed_path {
                Some(path) if path.is_file() => path,
                Some(path) => {
                    return Err(AdapterError::unavailable(format!(
                        "boxed {kind} launch needs its runtime at {}, beside the launcher {}; \
                         the slot box replaces the harness sandbox, so no launcher fallback is safe",
                        path.display(),
                        resolved.display()
                    )));
                }
                None => resolved.clone(),
            };
            let executable = pin_harness_executable(boxed_path)?;
            let arguments = adapter.map_or_else(
                || arguments.to_vec(),
                |adapter| adapter.boxed_arguments(arguments.to_vec()),
            );
            (executable, arguments)
        } else {
            (pin_harness_executable(resolved)?, arguments.to_vec())
        };
        let arguments = arguments.as_slice();
        let mut command = vec![executable.path.display().to_string()];
        command.extend_from_slice(arguments);
        let line = shell_join(&command)?;
        self.call_ok(
            &[
                "pane".to_owned(),
                "run".to_owned(),
                pane_id.to_owned(),
                line,
            ],
            &format!("pane run {kind:?}"),
        )?;
        let deadline = Instant::now() + timeout;
        let mut observed = None;
        let mut last_failure = None;
        while Instant::now() < deadline {
            // A process mid-exec, a short-lived helper, and a torn
            // terminal-host snapshot all yield one incoherent look
            // (#3087, as enter_slot_sandbox already assumes); only
            // the bound ends the wait, reporting that last look.
            match self.custom_harness_observed(pane_id, &executable, &|| false) {
                Ok(found) => {
                    observed = found;
                    last_failure = None;
                }
                Err(error) => last_failure = Some(error),
            }
            if observed.is_some() {
                break;
            }
            thread::sleep(
                Duration::from_millis(50).min(deadline.saturating_duration_since(Instant::now())),
            );
        }
        let observed = match (observed, last_failure) {
            (Some(observed), _) => observed,
            (None, Some(error)) => return Err(error),
            (None, None) => {
                return Err(AdapterError::unavailable(format!(
                    "custom harness {kind:?} was not the foreground process in pane {pane_id}"
                )))
            }
        };
        // Persist before trust/readiness/report checks. If any later step fails, stop still has
        // enough kernel identity to close only this observed process's pane.
        persist_identity(observed.clone())?;
        let mut ready = false;
        let mut hooks_waiting = false;
        let mut hooks_answered = false;
        let mut hooks_refused_noted = false;
        let mut last_failure = None;
        // The pinned identity as one look: the recorded process in
        // the pane's foreground, or the failure that look produced.
        let identity_look = |client: &Self, phase: &str| -> Result<()> {
            if client.recorded_custom_harness_observed(pane_id, &observed, &|| false)? {
                Ok(())
            } else {
                Err(AdapterError::unavailable(format!(
                    "custom harness {kind:?} identity changed {phase} in pane {pane_id}"
                )))
            }
        };
        while Instant::now() < deadline {
            let screen = match identity_look(self, "before readiness")
                .and_then(|()| self.read(pane_id, "visible", Some(200)))
            {
                Ok(screen) => screen,
                Err(error) => {
                    self.launch_unsettled(&observed, deadline, &mut last_failure, error)?;
                    continue;
                }
            };
            if muse_trust_prompt(&screen)
                && !arguments.iter().any(|value| value == "--trust-workspace")
            {
                return Err(AdapterError::unavailable(format!(
                    "{kind} workspace trust prompt requires human attention; no input was submitted"
                )));
            }
            // The exact hooks-trust dialog in a pane this launch just
            // started is answered per policy (#1932): select the policy's
            // option, confirm, then keep waiting for the composer. A
            // looser match only names the wait, as before (#1893), and a
            // near-miss is reported once and never answered. The answer
            // re-reads the strict dialog before every key, so a failed
            // look inside it may simply be taken again (#3087).
            let mut answered_now = false;
            if kind == "muse" {
                if let Some(hooks) = hooks_trust.as_mut() {
                    if muse_hooks_trust_dialog(&screen) {
                        if !hooks_answered {
                            match self.answer_hooks_trust_dialog(pane_id, hooks.decision, deadline)
                            {
                                Ok(Some(count)) => {
                                    hooks_answered = true;
                                    answered_now = true;
                                    (hooks.answered)(hooks.decision, count);
                                }
                                Ok(None) => {}
                                Err(error) => {
                                    self.launch_unsettled(
                                        &observed,
                                        deadline,
                                        &mut last_failure,
                                        error,
                                    )?;
                                    continue;
                                }
                            }
                        }
                    } else if muse_hooks_trust_prompt(&screen) && !hooks_refused_noted {
                        hooks_refused_noted = true;
                        (hooks.refused)();
                    }
                }
            }
            if answered_now {
                last_failure = None;
                continue;
            }
            hooks_waiting = muse_hooks_trust_prompt(&screen);
            // The process generation is pinned and re-verified around every
            // read, so the headerless verified-process proof applies: a
            // resumed Muse scrolls its version header off screen (#946).
            last_failure = None;
            ready = muse_verified_process_idle_composer(&screen);
            if ready {
                match identity_look(self, "before report") {
                    Ok(()) => break,
                    Err(error) => {
                        ready = false;
                        self.launch_unsettled(&observed, deadline, &mut last_failure, error)?;
                        continue;
                    }
                }
            }
            thread::sleep(
                Duration::from_millis(50).min(deadline.saturating_duration_since(Instant::now())),
            );
        }
        if !ready {
            if let Some(error) = last_failure {
                return Err(error);
            }
            return Err(AdapterError::unavailable(if hooks_waiting {
                format!(
                    "pane {pane_id} is waiting: hooks trust ({kind} plugin-hooks trust prompt \
                     requires human attention; no input was submitted)"
                )
            } else {
                format!(
                    "custom harness {kind:?} did not reach a verified idle composer in pane {pane_id}"
                )
            }));
        }
        loop {
            match self.call_ok(
                &strings(&[
                    "pane",
                    "report-agent",
                    pane_id,
                    "--source",
                    "agentctl",
                    "--agent",
                    kind,
                    "--state",
                    "idle",
                    "--message",
                    "agentctl custom harness",
                ]),
                &format!("report custom agent {pane_id}"),
            ) {
                Ok(()) => break,
                Err(error) if Instant::now() < deadline => {
                    self.launch_unsettled(&observed, deadline, &mut last_failure, error)?;
                }
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }
    /// Run one literal executable through `pane run` and pin its foreground process identity.
    ///
    /// The executable must be a same-user-or-root, non-writable ELF image, exactly as for custom
    /// harnesses. No agent state is reported to Herdr: the command is a viewer, and a synthetic
    /// report would go stale the moment the viewed session changed state.
    pub fn start_pane_command(
        &self,
        pane_id: &str,
        executable: &Path,
        arguments: &[String],
        timeout: Duration,
    ) -> Result<CustomProcessIdentity> {
        if timeout.is_zero() || timeout > Duration::from_secs(300) {
            return Err(AdapterError::unavailable(
                "pane command startup timeout must be between 0 and 300 seconds",
            ));
        }
        let canonical = fs::canonicalize(executable).map_err(|error| {
            AdapterError::unavailable(format!(
                "cannot resolve pane command {}: {error}",
                executable.display()
            ))
        })?;
        let pinned = pin_harness_executable(canonical)?;
        let mut command = vec![pinned.path.display().to_string()];
        command.extend_from_slice(arguments);
        let line = shell_join(&command)?;
        self.call_ok(
            &[
                "pane".to_owned(),
                "run".to_owned(),
                pane_id.to_owned(),
                line,
            ],
            &format!("pane run {}", pinned.path.display()),
        )?;
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(identity) = self.custom_harness_observed(pane_id, &pinned, &|| false)? {
                return Ok(identity);
            }
            if Instant::now() >= deadline {
                return Err(AdapterError::unavailable(format!(
                    "{} was not the foreground process in pane {pane_id} after {}s; read the pane for its error",
                    pinned.path.display(),
                    timeout.as_secs_f64()
                )));
            }
            thread::sleep(
                Duration::from_millis(50).min(deadline.saturating_duration_since(Instant::now())),
            );
        }
    }
    /// Replace a fresh pane's shell with a slot-boxed shell and return its PID.
    ///
    /// `command_line` comes from `wrkslots shell-command` and execs at every step, so the
    /// boxed interactive shell keeps the pane's shell PID. Readiness is proven from kernel
    /// state, not screen text: the pane's own shell PID is the sole foreground process, it
    /// is a shell again, and its cgroup is a wrkslots slice.
    pub fn enter_slot_sandbox(
        &self,
        pane_id: &str,
        command_line: &str,
        timeout: Duration,
    ) -> Result<u64> {
        if timeout.is_zero() || timeout > Duration::from_secs(300) {
            return Err(AdapterError::unavailable(
                "slot sandbox timeout must be between 0 and 300 seconds",
            ));
        }
        self.call_ok(
            &[
                "pane".to_owned(),
                "run".to_owned(),
                pane_id.to_owned(),
                command_line.to_owned(),
            ],
            &format!("pane run wrkslots sandbox {pane_id}"),
        )?;
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            // A process mid-exec can briefly report no argv; retry.
            if let Ok(state) = self.pane_process_state(pane_id, &|| false) {
                if slot_boxed_shell(&state) {
                    thread::sleep(Duration::from_millis(300)); // let the new shell draw its prompt
                    return Ok(state.shell_pid);
                }
            }
            thread::sleep(
                Duration::from_millis(100).min(deadline.saturating_duration_since(Instant::now())),
            );
        }
        Err(AdapterError::unavailable(format!(
            "pane {pane_id} did not return to a wrkslots-boxed shell within {}s; inspect the pane for the wrkslots error",
            timeout.as_secs_f64()
        )))
    }

    /// Type the registry's launch-environment line into a pane's interactive shell and wait
    /// until that shell is alone in the foreground again, so the harness line that follows
    /// starts from a prompt whose environment already holds it.
    pub fn prepare_launch_shell(
        &self,
        pane_id: &str,
        command_line: &str,
        timeout: Duration,
    ) -> Result<()> {
        if timeout.is_zero() || timeout > Duration::from_secs(300) {
            return Err(AdapterError::unavailable(
                "launch environment timeout must be between 0 and 300 seconds",
            ));
        }
        self.call_ok(
            &[
                "pane".to_owned(),
                "run".to_owned(),
                pane_id.to_owned(),
                command_line.to_owned(),
            ],
            &format!("pane run launch environment {pane_id}"),
        )?;
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if let Ok(state) = self.pane_process_state(pane_id, &|| false) {
                if shell_alone_in_foreground(&state) {
                    thread::sleep(Duration::from_millis(300)); // let the shell redraw its prompt
                    return Ok(());
                }
            }
            thread::sleep(
                Duration::from_millis(100).min(deadline.saturating_duration_since(Instant::now())),
            );
        }
        Err(AdapterError::unavailable(format!(
            "pane {pane_id} did not return to its shell prompt within {}s after the launch environment line; inspect the pane",
            timeout.as_secs_f64()
        )))
    }

    /// Replace a fresh pane's shell with a shell inside the mask
    /// namespace (#2163) and prove it from the kernel (#3036
    /// masked-paths-fail-closed): the masks are prepared before anything
    /// is typed, the pane process state and the shell's mount-namespace
    /// identity are read before the line, and afterwards the same shell
    /// PID must be alone in the foreground in a different mount
    /// namespace whose topmost mount at every prepared path is
    /// read-only -- a mount that was already there, under a line that
    /// never ran, proves nothing. Any failure refuses the launch;
    /// nothing runs unmasked.
    pub fn enter_masked_namespace(
        &self,
        pane_id: &str,
        masked_paths: &[String],
        timeout: Duration,
    ) -> Result<()> {
        if timeout.is_zero() || timeout > Duration::from_secs(300) {
            return Err(AdapterError::unavailable(
                "masked namespace timeout must be between 0 and 300 seconds",
            ));
        }
        if masked_paths.is_empty() {
            return Err(AdapterError::unavailable(
                "masked namespace entry needs at least one masked path",
            ));
        }
        let prepared =
            crate::masked::prepare_masked_paths(masked_paths).map_err(AdapterError::unavailable)?;
        let before = self
            .pane_process_state(pane_id, &|| false)
            .map_err(|error| {
                AdapterError::unavailable(format!(
                "cannot read pane {pane_id} process state before masked namespace entry: {error}"
            ))
            })?;
        let before_namespace =
            fs::read_link(format!("/proc/{}/ns/mnt", before.shell_pid)).map_err(|error| {
                AdapterError::unavailable(format!(
                    "cannot read pane {pane_id} shell mount namespace before masked namespace entry: {error}"
                ))
            })?;
        let (uid, gid) = crate::masked::real_ids();
        let line = crate::masked::masked_shell_line(&prepared, uid, gid);
        self.call_ok(
            &[
                "pane".to_owned(),
                "run".to_owned(),
                pane_id.to_owned(),
                line,
            ],
            &format!("pane run masked namespace {pane_id}"),
        )?;
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if let Ok(state) = self.pane_process_state(pane_id, &|| false) {
                if state.shell_pid == before.shell_pid
                    && shell_alone_in_foreground(&state)
                    && fs::read_link(format!("/proc/{}/ns/mnt", state.shell_pid))
                        .is_ok_and(|namespace| namespace != before_namespace)
                    && masked_mounts_cover(state.shell_pid, &prepared)
                {
                    thread::sleep(Duration::from_millis(300));
                    return Ok(());
                }
            }
            thread::sleep(
                Duration::from_millis(100).min(deadline.saturating_duration_since(Instant::now())),
            );
        }
        Err(AdapterError::unavailable(format!(
            "pane {pane_id} did not enter the masked namespace within {}s; refusing to launch unmasked (inspect the pane for the namespace error)",
            timeout.as_secs_f64()
        )))
    }

    /// Identify the program a slot's root relay runs in one pane, if any.
    ///
    /// Under root slot isolation the pane's shell PID execs into sudo, which keeps the
    /// terminal and runs the boxed program on a private pty behind a monitor process. The
    /// program is the first process below the pane's shell PID that belongs to this user and
    /// shares its wrkslots slot scope. The pane lives exactly as long as that chain.
    pub fn relay_process(&self, pane_id: &str) -> Result<Option<CustomProcessIdentity>> {
        let state = self.pane_process_state(pane_id, &|| false)?;
        let argv0 = state
            .processes
            .first()
            .and_then(|process| process.get("argv"))
            .and_then(Value::as_array)
            .and_then(|values| values.first())
            .and_then(Value::as_str)
            .unwrap_or_default();
        if state.processes.len() != 1
            || state.processes[0].get("pid").and_then(Value::as_u64) != Some(state.shell_pid)
            || state.foreground_process_group_id != state.shell_pid
            || argv0.rsplit('/').next() != Some("sudo")
        {
            return Ok(None);
        }
        let cgroup = |pid: u64| fs::read_to_string(format!("/proc/{pid}/cgroup")).ok();
        let Some(scope) = cgroup(state.shell_pid).filter(|scope| scope.contains("wrkslots")) else {
            return Ok(None);
        };
        let uid = fs::metadata("/proc/self")
            .map(|metadata| metadata.uid())
            .map_err(|error| {
                AdapterError::unavailable(format!("cannot read this process's owner: {error}"))
            })?;
        let tree = process_children_map();
        let mut frontier = vec![state.shell_pid];
        let mut seen = HashSet::from([state.shell_pid]);
        for _depth in 0..4 {
            let mut following = Vec::new();
            for parent in frontier {
                let mut children = tree.get(&parent).cloned().unwrap_or_default();
                children.sort_unstable();
                for child in children {
                    if !seen.insert(child) {
                        continue;
                    }
                    let owner =
                        fs::metadata(format!("/proc/{child}")).map(|metadata| metadata.uid());
                    if owner.is_ok_and(|owner| owner == uid)
                        && cgroup(child).as_ref() == Some(&scope)
                    {
                        return Ok(live_custom_process(child)
                            .ok()
                            .map(|process| process.identity));
                    }
                    following.push(child);
                }
            }
            frontier = following;
        }
        Ok(None)
    }

    /// Require the recorded program to still run behind this pane's root relay.
    pub fn verify_relay_harness(
        &self,
        pane_id: &str,
        expected: Option<&CustomProcessIdentity>,
    ) -> Result<()> {
        let observed = self.relay_process(pane_id)?;
        if observed.is_none() || observed.as_ref() != expected {
            return Err(AdapterError::unavailable(format!(
                "the recorded program is not running behind the slot relay in pane {pane_id}"
            )));
        }
        Ok(())
    }

    /// Herdr's live screen-rule verdict for one pane: (agent kind, state).
    ///
    /// Herdr keeps a reported pane state as reported; its bundled screen rules are evaluated
    /// live only by `agent explain`.
    pub fn explain_agent(&self, pane_id: &str) -> Result<(Option<String>, String)> {
        let explained = self.explain_detailed(pane_id)?;
        Ok((explained.agent, explained.state))
    }

    /// Whether Herdr's `agent explain` verdict for this pane is `working`
    /// from the OSC title alone: the matching rule's region is `osc_title`.
    ///
    /// Screen-derived verdicts never count. Herdr's screen rules and every
    /// screen override agentctl layers on top (a Muse composer's verified
    /// status, a misdetected or relayed pane settled from its rows) can say
    /// `working` because of what the grid shows; a blank grid cannot
    /// corroborate them, and the blank-working health check
    /// ([`crate::blank_working`]) is defined on the title signal a hung TUI
    /// still emits. No matching rule, a fallback verdict, or a rule from
    /// any other region is not title-working (fail closed).
    pub fn title_working(&self, pane_id: &str) -> Result<bool> {
        Ok(self.explain_detailed(pane_id)?.title_working)
    }

    fn explain_detailed(&self, pane_id: &str) -> Result<Explained> {
        let completed =
            self.invoke_with_timeout(&strings(&["agent", "explain", pane_id]), CONTROL_TIMEOUT)?;
        if completed.status != 0 {
            return Err(AdapterError::unavailable(format!(
                "agent explain {pane_id}: {}",
                detail(&completed)
            )));
        }
        Ok(parse_explain(&completed.stdout))
    }

    /// Label one exact pane as a harness kind with a lifecycle state, without naming an agent.
    pub fn report_pane_agent(&self, pane_id: &str, kind: &str, state: &str) -> Result<()> {
        self.call_ok(
            &strings(&[
                "pane",
                "report-agent",
                pane_id,
                "--source",
                "agentctl",
                "--agent",
                kind,
                "--state",
                state,
                "--message",
                "agentctl custom harness",
            ]),
            &format!("report custom agent {pane_id}"),
        )
    }

    /// Run a slot-boxed harness behind a root relay in a fresh pane and prove it ready.
    ///
    /// Herdr cannot start an agent there (sudo, not a shell, is the pane's foreground
    /// process), so the boxed harness line is run directly, the relayed program is pinned,
    /// and readiness comes from Herdr's live screen rules, which Herdr applies once the pane
    /// is reported as `kind`, with an idle Codex read from its screen ([`relay_screen_state`]).
    pub fn start_relay_agent(
        &self,
        kind: &str,
        pane_id: &str,
        command_line: &str,
        timeout: Duration,
        persist_identity: &mut dyn FnMut(CustomProcessIdentity) -> Result<()>,
        mut hooks_trust: Option<HooksTrustAnswer<'_>>,
    ) -> Result<CustomProcessIdentity> {
        if timeout.is_zero() || timeout > Duration::from_secs(300) {
            return Err(AdapterError::unavailable(
                "agent startup timeout must be between 0 and 300 seconds",
            ));
        }
        self.call_ok(
            &[
                "pane".to_owned(),
                "run".to_owned(),
                pane_id.to_owned(),
                command_line.to_owned(),
            ],
            &format!("pane run slot relay {kind:?}"),
        )?;
        let deadline = Instant::now() + timeout;
        let mut observed = None;
        while observed.is_none() && Instant::now() < deadline {
            match self.relay_process(pane_id) {
                Ok(found) => observed = found,
                Err(error) if error.to_string().contains("pane_not_found") => {
                    // The pane's shell exec'd into the relay line, so an
                    // instantly failing boxed command takes the pane with
                    // it; name that instead of a bare Herdr refusal (#1583).
                    return Err(AdapterError::unavailable(format!(
                        "the slot relay pane {pane_id} exited during startup; \
                         the boxed command likely failed instantly (check the wrkslots line for {kind:?})"
                    )));
                }
                Err(_) => {}
            }
            if observed.is_none() {
                thread::sleep(
                    Duration::from_millis(100)
                        .min(deadline.saturating_duration_since(Instant::now())),
                );
            }
        }
        let observed = observed.ok_or_else(|| {
            AdapterError::unavailable(format!(
                "no slot relay program appeared in pane {pane_id}; inspect the pane for the wrkslots error"
            ))
        })?;
        persist_identity(observed.clone())?;
        self.report_pane_agent(pane_id, kind, "unknown")?;
        let mut state = "unknown".to_owned();
        let mut hooks_answered = false;
        let mut hooks_refused_noted = false;
        loop {
            if Instant::now() >= deadline {
                return Err(AdapterError::unavailable(format!(
                    "{kind} behind the slot relay did not reach an idle screen in pane {pane_id} within {}s (last state {state})",
                    timeout.as_secs_f64()
                )));
            }
            // The program may exec while it starts; any relay program still running counts.
            if self.relay_process(pane_id)?.is_none() {
                return Err(AdapterError::unavailable(format!(
                    "the slot relay program in pane {pane_id} exited during startup"
                )));
            }
            if relay_trust_prompt(kind, &self.read(pane_id, "visible", Some(200))?) {
                return Err(AdapterError::unavailable(format!(
                    "{kind} workspace trust prompt requires human attention; no input was submitted"
                )));
            }
            let (agent, observed_state) = self.explain_agent(pane_id)?;
            let screen = self.read_screen_with_cancellation(pane_id, &|| false)?;
            state = relay_screen_state(kind, &observed_state, &screen);
            let plain = crate::harness_tui::plain(&screen);
            // The exact hooks-trust dialog in a pane this launch just
            // started is answered per policy (#1932); anything looser
            // only names the wait, as before (#1893).
            if kind == "muse" {
                if let Some(hooks) = hooks_trust.as_mut() {
                    if muse_hooks_trust_dialog(&plain) {
                        if !hooks_answered {
                            if let Some(count) =
                                self.answer_hooks_trust_dialog(pane_id, hooks.decision, deadline)?
                            {
                                hooks_answered = true;
                                (hooks.answered)(hooks.decision, count);
                            }
                        }
                    } else if muse_hooks_trust_prompt(&plain) && !hooks_refused_noted {
                        hooks_refused_noted = true;
                        (hooks.refused)();
                    }
                }
            }
            if muse_hooks_trust_prompt(&plain) {
                state = "waiting: hooks trust".to_owned();
            }
            // Herdr's title rule can read idle before the harness has drawn anything; the
            // verified composer on screen is the ready signal. Muse has no
            // composer view; its verified-process editor proof serves instead
            // (#1583 muse relay readiness), on the plain screen it parses.
            let composer_ready = crate::submission::composer_view(kind, &screen).is_some()
                || (kind == "muse"
                    && muse_verified_process_idle_composer(&self.read(
                        pane_id,
                        "visible",
                        Some(200),
                    )?));
            if agent.as_deref() == Some(kind) && state == "idle" && composer_ready {
                break;
            }
            if agent.as_deref() == Some(kind) && state == "blocked" {
                return Err(AdapterError::unavailable(format!(
                    "{kind} is waiting for human attention (for example a workspace trust prompt); no input was submitted"
                )));
            }
            thread::sleep(
                Duration::from_millis(200).min(deadline.saturating_duration_since(Instant::now())),
            );
        }
        // Pin the generation that reached the idle screen.
        let settled = self.relay_process(pane_id)?.ok_or_else(|| {
            AdapterError::unavailable(format!(
                "the slot relay program in pane {pane_id} exited during startup"
            ))
        })?;
        if settled != observed {
            persist_identity(settled.clone())?;
        }
        self.report_pane_agent(pane_id, kind, "idle")?;
        Ok(settled)
    }

    /// Report whether a pinned command process is still the pane's foreground process.
    pub fn pane_runs_command(
        &self,
        pane_id: &str,
        identity: &CustomProcessIdentity,
    ) -> Result<bool> {
        self.recorded_custom_harness_observed(pane_id, identity, &|| false)
    }
    /// Invoke and validate the corresponding Herdr agent-control operation.
    pub fn agent_pane(&self, name: &str) -> Result<String> {
        self.agent_pane_with_cancellation(name, &|| false)
    }
    pub(crate) fn agent_pane_with_cancellation(
        &self,
        name: &str,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<String> {
        let result = self.call_with_cancellation(
            &strings(&["agent", "get", name]),
            &format!("agent get {name:?}"),
            cancelled,
        )?;
        let info = required_object(&result, "agent", "agent get")?;
        if required_string(info, "name", "agent get")? != name {
            return Err(AdapterError::unavailable(format!(
                "agent get: returned a different agent name for {name:?}"
            )));
        }
        required_string(info, "pane_id", "agent get")
    }
    /// The recorded Herdr agent entry for `name`, with its restore counters
    /// (#2662). Unlike [`Self::agent_pane`], the counters are required: a
    /// Herdr that does not report them proves nothing here.
    pub fn agent_entry(&self, name: &str) -> Result<AgentEntry> {
        let result = self.call_with_cancellation(
            &strings(&["agent", "get", name]),
            &format!("agent get {name:?}"),
            &|| false,
        )?;
        let info = required_object(&result, "agent", "agent get")?;
        if required_string(info, "name", "agent get")? != name {
            return Err(AdapterError::unavailable(format!(
                "agent get: returned a different agent name for {name:?}"
            )));
        }
        Ok(AgentEntry {
            pane_id: required_string(info, "pane_id", "agent get")?,
            revision: required_u64(info, "revision", "agent get")?,
            state_change_seq: required_u64(info, "state_change_seq", "agent get")?,
        })
    }
    /// Whether Herdr's own process lookup positively answers `pane_not_found`
    /// for `pane_id` (#2662). A live process, or any other answer, proves nothing.
    #[must_use]
    pub fn pane_process_missing(&self, pane_id: &str) -> bool {
        self.call_with_cancellation(
            &strings(&["pane", "process-info", "--pane", pane_id]),
            &format!("pane process-info {pane_id}"),
            &|| false,
        )
        .is_err_and(|error| {
            herdr_error_code(&error.to_string()).as_deref() == Some("pane_not_found")
        })
    }
    /// Invoke and validate the corresponding Herdr agent-control operation.
    pub fn report_agent_session(
        &self,
        name: &str,
        pane_id: &str,
        kind: &str,
        session_id: &str,
    ) -> Result<()> {
        if self.agent_pane(name)? != pane_id {
            return Err(AdapterError::unavailable(
                "cannot bind a session to a different named agent pane",
            ));
        }
        self.call_ok(
            &strings(&[
                "pane",
                "report-agent-session",
                pane_id,
                "--source",
                "herdr-agent",
                "--agent",
                kind,
                "--agent-session-id",
                session_id,
            ]),
            "report managed agent session",
        )
    }
    /// Invoke and validate the corresponding Herdr agent-control operation.
    pub fn panes(&self, workspace_id: Option<&str>) -> Result<Vec<Pane>> {
        self.panes_with_cancellation(workspace_id, &|| false)
    }
    /// Move one pane into a freshly labelled tab in an existing workspace.
    ///
    /// Herdr assigns a new public pane ID for a cross-workspace move. Validate
    /// both sides of that transition before returning the identity a caller
    /// will persist.
    pub fn move_pane_to_new_tab(
        &self,
        pane_id: &str,
        workspace_id: &str,
        tab_label: &str,
    ) -> Result<Pane> {
        let result = self.call(
            &strings(&[
                "pane",
                "move",
                pane_id,
                "--new-tab",
                "--workspace",
                workspace_id,
                "--label",
                tab_label,
                "--no-focus",
            ]),
            &format!("pane move {pane_id}"),
        )?;
        let moved = required_object(&result, "move_result", "pane move")?;
        if moved.get("changed").and_then(Value::as_bool) != Some(true) {
            return Err(AdapterError::unavailable(
                "pane move: Herdr reported that no move occurred",
            ));
        }
        if required_string(moved, "previous_pane_id", "pane move")? != pane_id {
            return Err(AdapterError::unavailable(
                "pane move: previous pane identity did not match the request",
            ));
        }
        let pane = required_object(moved, "pane", "pane move")?;
        let parsed = Pane {
            pane_id: required_string(pane, "pane_id", "pane move")?,
            tab_id: required_string(pane, "tab_id", "pane move")?,
            workspace_id: required_string(pane, "workspace_id", "pane move")?,
        };
        if parsed.workspace_id != workspace_id {
            return Err(AdapterError::unavailable(format!(
                "pane move: returned workspace {:?}, expected {workspace_id:?}",
                parsed.workspace_id
            )));
        }
        Ok(parsed)
    }
    pub(crate) fn panes_with_cancellation(
        &self,
        workspace_id: Option<&str>,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Vec<Pane>> {
        let mut args = strings(&["pane", "list"]);
        if let Some(workspace_id) = workspace_id {
            args.extend(strings(&["--workspace", workspace_id]));
        }
        let result = self.call_with_cancellation(&args, "pane list", cancelled)?;
        let values = value_array(result.get("panes"), "pane list.panes")?;
        let entries = object_entries(values, "pane list entry")?;
        let panes = entries
            .iter()
            .map(|pane| {
                Ok(Pane {
                    pane_id: required_string(pane, "pane_id", "pane list entry")?,
                    tab_id: required_string(pane, "tab_id", "pane list entry")?,
                    workspace_id: required_string(pane, "workspace_id", "pane list entry")?,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        if let Some(expected) = workspace_id {
            if let Some(pane) = panes.iter().find(|pane| pane.workspace_id != expected) {
                return Err(AdapterError::unavailable(format!(
                    "pane list: returned pane {:?} from workspace {:?}, expected {expected:?}",
                    pane.pane_id, pane.workspace_id
                )));
            }
        }
        Ok(panes)
    }
    /// Invoke and validate the corresponding Herdr agent-control operation.
    pub fn pane_info(&self, pane_id: &str) -> Result<AgentPaneInfo> {
        self.pane_info_with_cancellation(pane_id, &|| false)
    }
    pub(crate) fn pane_info_with_cancellation(
        &self,
        pane_id: &str,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<AgentPaneInfo> {
        let result = self.call_with_cancellation(
            &strings(&["pane", "get", pane_id]),
            &format!("pane get {pane_id}"),
            cancelled,
        )?;
        parse_pane_info(&result, pane_id)
    }
    /// Invoke and validate the corresponding Herdr agent-control operation.
    pub fn workspace_label(&self, workspace_id: &str) -> Result<String> {
        self.workspace_label_with_cancellation(workspace_id, &|| false)
    }
    pub(crate) fn workspace_label_with_cancellation(
        &self,
        workspace_id: &str,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<String> {
        let result = self.call_with_cancellation(
            &strings(&["workspace", "get", workspace_id]),
            &format!("workspace get {workspace_id}"),
            cancelled,
        )?;
        let workspace = required_object(&result, "workspace", "workspace get")?;
        let returned = required_string(workspace, "workspace_id", "workspace get")?;
        if returned != workspace_id {
            return Err(AdapterError::unavailable(format!(
                "workspace get: returned workspace {returned:?}, expected {workspace_id:?}"
            )));
        }
        required_string(workspace, "label", "workspace get")
    }
    /// Resolve the compatible running server's absolute event-socket path.
    pub fn event_socket(&self) -> Result<PathBuf> {
        self.event_socket_with_cancellation(&|| false)
    }
    pub(crate) fn event_socket_with_cancellation(
        &self,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<PathBuf> {
        let completed = self.invoke_with_timeout_and_cancellation(
            &strings(&["status", "server", "--json"]),
            CONTROL_TIMEOUT,
            cancelled,
        )?;
        if completed.status != 0 {
            return Err(AdapterError::unavailable(format!(
                "cannot discover the running Herdr server: {}",
                stderr_detail(&completed)
            )));
        }
        let document = serde_json::from_str::<Value>(&completed.stdout).map_err(|error| {
            AdapterError::unavailable(format!("invalid Herdr server status: {error}"))
        })?;
        let status = document.as_object().ok_or_else(|| {
            AdapterError::unavailable("invalid Herdr server status: expected an object")
        })?;
        if status.get("running").and_then(Value::as_bool) != Some(true)
            || status.get("compatible").and_then(Value::as_bool) != Some(true)
        {
            return Err(AdapterError::unavailable(
                "output subscriptions require a running, compatible Herdr server",
            ));
        }
        let socket = required_string(status, "socket", "Herdr server status")?;
        let socket = PathBuf::from(socket);
        if !socket.is_absolute() || socket.as_os_str().as_bytes().contains(&0) {
            return Err(AdapterError::unavailable(
                "Herdr event socket must be an absolute NUL-free path",
            ));
        }
        Ok(socket)
    }
    /// Invoke and validate the corresponding Herdr agent-control operation.
    pub fn wait_agent_status(&self, pane_id: &str, status: &str, timeout_ms: u64) -> Result<()> {
        self.wait_agent_status_with_cancellation(pane_id, status, timeout_ms, &|| false)
    }
    pub(crate) fn wait_agent_status_with_cancellation(
        &self,
        pane_id: &str,
        status: &str,
        timeout_ms: u64,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<()> {
        let purpose = format!("wait for pane {pane_id} status {status}");
        let completed = self.invoke_with_timeout_and_cancellation(
            &[
                "agent".to_owned(),
                "wait".to_owned(),
                pane_id.to_owned(),
                "--until".to_owned(),
                status.to_owned(),
                "--timeout".to_owned(),
                timeout_ms.to_string(),
            ],
            CONTROL_TIMEOUT
                .max(Duration::from_millis(timeout_ms).saturating_add(Duration::from_secs(5))),
            cancelled,
        )?;
        if completed.status != 0 {
            return Err(AdapterError::unavailable(format!(
                "{purpose}: {}",
                stderr_detail(&completed)
            )));
        }
        let document = serde_json::from_str::<Value>(&completed.stdout).map_err(|error| {
            AdapterError::unavailable(format!("{purpose}: invalid Herdr event response: {error}"))
        })?;
        let envelope = document.as_object().ok_or_else(|| {
            AdapterError::unavailable(format!("{purpose}: event response is not an object"))
        })?;
        let result = required_object(envelope, "result", &purpose)?;
        let data = required_object(result, "agent", &purpose)?;
        let returned_pane = required_string(data, "pane_id", &purpose)?;
        let returned_status = required_string(data, "agent_status", &purpose)?;
        if returned_pane != pane_id || returned_status != status {
            return Err(AdapterError::unavailable(format!(
                "{purpose}: event reported pane={returned_pane:?} status={returned_status:?}"
            )));
        }
        Ok(())
    }
    /// Invoke and validate the corresponding Herdr agent-control operation.
    pub fn read(&self, pane_id: &str, source: &str, lines: Option<usize>) -> Result<String> {
        self.read_with_cancellation(pane_id, source, lines, &|| false)
    }
    pub(crate) fn read_with_cancellation(
        &self,
        pane_id: &str,
        source: &str,
        lines: Option<usize>,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<String> {
        let mut args = strings(&["pane", "read", pane_id, "--source", source]);
        if let Some(lines) = lines {
            args.extend(["--lines".to_owned(), lines.to_string()]);
        }
        let completed =
            self.invoke_with_timeout_and_cancellation(&args, CONTROL_TIMEOUT, cancelled)?;
        if completed.status != 0 {
            return Err(AdapterError::unavailable(format!(
                "pane read {pane_id}: {}",
                stderr_detail(&completed)
            )));
        }
        Ok(completed.stdout)
    }
    /// Read the visible rows with SGR styling retained for composer inspection.
    pub(crate) fn read_screen_with_cancellation(
        &self,
        pane_id: &str,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<String> {
        let lines = crate::submission::SCREEN_LINES.to_string();
        let args = strings(&[
            "pane", "read", pane_id, "--source", "visible", "--lines", &lines, "--format", "ansi",
        ]);
        let completed =
            self.invoke_with_timeout_and_cancellation(&args, CONTROL_TIMEOUT, cancelled)?;
        if completed.status != 0 {
            return Err(AdapterError::unavailable(format!(
                "pane read {pane_id}: {}",
                stderr_detail(&completed)
            )));
        }
        Ok(completed.stdout)
    }
    /// Probe the facts [`crate::submission::composer_unreadable_reason`] needs,
    /// without typing anything: Herdr's agent status, whether the pane still
    /// holds an interactive terminal, whether its foreground process is still
    /// the harness, and its scroll offset. `expected`, when given, is the
    /// pinned harness identity the foreground pid must still match; without a
    /// pin the live foreground harness stands in for it. Any doubt is `None`,
    /// so the caller keeps its generic refusal.
    pub(crate) fn composer_probe(
        &self,
        pane_id: &str,
        harness: &str,
        expected: Option<&CustomProcessIdentity>,
        cancelled: &dyn Fn() -> bool,
    ) -> Option<crate::submission::ComposerProbe> {
        let info = self.pane_info_with_cancellation(pane_id, cancelled).ok()?;
        let foreground_matches = match expected {
            Some(identity) => self
                .verify_harness_identity_with_cancellation(pane_id, identity, cancelled)
                .ok()
                .is_some_and(|matches| matches),
            None => self
                .harness_identity_with_cancellation(pane_id, harness, cancelled)
                .ok()
                .flatten()
                .is_some(),
        };
        Some(crate::submission::ComposerProbe {
            working: info.status == "working",
            interactive_ready: info
                .terminal_id
                .as_deref()
                .is_some_and(|value| !value.is_empty()),
            foreground_matches,
            scroll_offset_from_bottom: info.scroll.map(|scroll| scroll.offset_from_bottom),
            harness_binary_replaced: self
                .harness_binary_replaced_with_cancellation(pane_id, cancelled),
        })
    }
    /// Whether a foreground process of `pane_id` runs an executable that was
    /// replaced on disk after it started (its `/proc/PID/exe` link reads
    /// `... (deleted)`). Read-only; any doubt is `false`.
    pub fn harness_binary_replaced(&self, pane_id: &str) -> bool {
        self.harness_binary_replaced_with_cancellation(pane_id, &|| false)
    }
    pub(crate) fn harness_binary_replaced_with_cancellation(
        &self,
        pane_id: &str,
        cancelled: &dyn Fn() -> bool,
    ) -> bool {
        let Ok(state) = self.pane_process_state(pane_id, cancelled) else {
            return false;
        };
        state
            .processes
            .iter()
            .filter_map(|process| process.get("pid").and_then(Value::as_u64))
            .filter(|pid| *pid != state.shell_pid)
            .any(|pid| {
                fs::read_link(format!("/proc/{pid}/exe")).is_ok_and(|target| {
                    crate::submission::exe_link_replaced(&target.to_string_lossy())
                })
            })
    }
    /// Invoke and validate the corresponding Herdr agent-control operation.
    pub fn prompt_agent(&self, pane_id: &str, text: &str) -> Result<()> {
        self.prompt_agent_with_cancellation(pane_id, text, &|| false)
    }
    /// Insert literal text into one pane without submitting it.
    pub fn send_text(&self, pane_id: &str, text: &str) -> Result<()> {
        self.send_text_with_cancellation(pane_id, text, &|| false)
    }
    pub(crate) fn send_text_with_cancellation(
        &self,
        pane_id: &str,
        text: &str,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<()> {
        self.send_text_expecting(pane_id, text, None, cancelled)
    }
    /// Insert literal text; with `expect_terminal` the server writes nothing unless the pane
    /// still holds that terminal, and a refusal is an expectation-failed error.
    pub(crate) fn send_text_expecting(
        &self,
        pane_id: &str,
        text: &str,
        expect_terminal: Option<&str>,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<()> {
        self.input_ok(
            strings(&["pane", "send-text", pane_id, text]),
            &format!("pane send-text {pane_id}"),
            expect_terminal,
            cancelled,
        )
    }
    pub(crate) fn prompt_agent_with_cancellation(
        &self,
        pane_id: &str,
        text: &str,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<()> {
        self.agent_prompt(pane_id, text, None, cancelled)
    }
    /// Submit text plus Enter through Herdr's native prompt primitive, optionally refused by
    /// the server unless the pane still holds `expect_terminal`.
    pub(crate) fn agent_prompt(
        &self,
        pane_id: &str,
        text: &str,
        expect_terminal: Option<&str>,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<()> {
        self.input_ok(
            strings(&["agent", "prompt", pane_id, text]),
            &format!("agent prompt {pane_id}"),
            expect_terminal,
            cancelled,
        )
    }
    /// Run one input command, inserting `--expect-terminal ID` after its two subcommand words.
    ///
    /// A nonzero exit whose output carries Herdr's `expectation_failed` code means the server
    /// wrote nothing, which callers must be able to tell apart from an unknown outcome.
    fn input_ok(
        &self,
        mut args: Vec<String>,
        purpose: &str,
        expect_terminal: Option<&str>,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<()> {
        if let Some(terminal) = expect_terminal {
            args.splice(2..2, ["--expect-terminal".to_owned(), terminal.to_owned()]);
        }
        let completed =
            self.invoke_with_timeout_and_cancellation(&args, CONTROL_TIMEOUT, cancelled)?;
        if completed.status == 0 {
            return Ok(());
        }
        let detail = detail(&completed);
        if expect_terminal.is_some() && expectation_failed(&detail) {
            return Err(AdapterError::expectation_failed(format!(
                "{purpose}: {detail}"
            )));
        }
        Err(AdapterError::unavailable(format!("{purpose}: {detail}")))
    }
    /// Does the running server refuse input whose expected terminal does not match?
    ///
    /// Read once from the `capabilities:` line of `herdr status server`. The protocol number
    /// cannot answer this: a server without the capability ignores the field.
    pub fn input_expect_supported(&self) -> Result<bool> {
        if let Some(supported) = self.input_expect.get() {
            return Ok(*supported);
        }
        let completed =
            self.invoke_with_timeout(&strings(&["status", "server"]), CONTROL_TIMEOUT)?;
        let supported = completed.status == 0 && advertises_input_expect(&completed.stdout);
        Ok(*self.input_expect.get_or_init(|| supported))
    }
    /// Resolve an exact live Herdr agent name to its pane, tab and terminal.
    pub fn agent_identity(&self, name: &str) -> Result<AgentIdentity> {
        let result = self.call(
            &strings(&["agent", "get", name]),
            &format!("agent get {name:?}"),
        )?;
        let info = required_object(&result, "agent", "agent get")?;
        if required_string(info, "name", "agent get")? != name {
            return Err(AdapterError::unavailable(format!(
                "agent get: returned a different agent name for {name:?}"
            )));
        }
        Ok(AgentIdentity {
            name: name.to_owned(),
            pane_id: required_string(info, "pane_id", "agent get")?,
            tab_id: optional_string(info, "tab_id", "agent get")?,
            terminal_id: optional_string(info, "terminal_id", "agent get")?,
        })
    }
    /// Give the agent in one exact pane a new Herdr agent name.
    pub fn rename_agent(&self, pane_id: &str, name: &str) -> Result<()> {
        self.call_ok(
            &strings(&["agent", "rename", pane_id, name]),
            &format!("agent rename {pane_id}"),
        )
    }
    /// Every named Herdr agent, mapped to its pane.
    pub fn agent_names(&self) -> Result<BTreeMap<String, String>> {
        let result = self.call(&strings(&["agent", "list"]), "agent list")?;
        let values = value_array(result.get("agents"), "agent list")?;
        let mut names = BTreeMap::new();
        for entry in object_entries(values, "agent list entry")? {
            if let Some(name) = optional_string(&entry, "name", "agent list entry")? {
                names.insert(
                    name,
                    required_string(&entry, "pane_id", "agent list entry")?,
                );
            }
        }
        Ok(names)
    }
    /// Every tab of one workspace, mapped to its label.
    pub fn tab_labels(&self, workspace_id: &str) -> Result<BTreeMap<String, String>> {
        let result = self.call(
            &strings(&["tab", "list", "--workspace", workspace_id]),
            "tab list",
        )?;
        let values = value_array(result.get("tabs"), "tab list")?;
        let mut labels = BTreeMap::new();
        for entry in object_entries(values, "tab list entry")? {
            labels.insert(
                required_string(&entry, "tab_id", "tab list entry")?,
                required_string(&entry, "label", "tab list entry")?,
            );
        }
        Ok(labels)
    }
    /// Herdr's report on one exact tab: workspace, pane count and agent status.
    ///
    /// A non-string, non-null `agent_status` is kept as its JSON text, so a caller that
    /// requires no agent status refuses it.
    pub fn tab_info(&self, tab_id: &str) -> Result<TabInfo> {
        let result = self.call(
            &strings(&["tab", "get", tab_id]),
            &format!("tab get {tab_id}"),
        )?;
        let tab = required_object(&result, "tab", "tab get")?;
        if required_string(tab, "tab_id", "tab get")? != tab_id {
            return Err(AdapterError::unavailable(format!(
                "tab get: returned a different tab for {tab_id:?}"
            )));
        }
        Ok(TabInfo {
            workspace_id: tab
                .get("workspace_id")
                .and_then(Value::as_str)
                .map(str::to_owned),
            pane_count: tab.get("pane_count").and_then(Value::as_u64),
            agent_status: match tab.get("agent_status") {
                None | Some(Value::Null) => None,
                Some(Value::String(status)) => Some(status.clone()),
                Some(other) => Some(other.to_string()),
            },
        })
    }
    /// Whether this client answers read-only queries from a pass snapshot instead of
    /// asking Herdr each time.
    #[must_use]
    pub fn snapshots_reads(&self) -> bool {
        self.snapshot.is_some()
    }
    /// Return the label of one exact tab.
    pub fn tab_label(&self, tab_id: &str) -> Result<String> {
        let result = self.call(
            &strings(&["tab", "get", tab_id]),
            &format!("tab get {tab_id}"),
        )?;
        let tab = required_object(&result, "tab", "tab get")?;
        if required_string(tab, "tab_id", "tab get")? != tab_id {
            return Err(AdapterError::unavailable(format!(
                "tab get: returned a different tab for {tab_id:?}"
            )));
        }
        required_string(tab, "label", "tab get")
    }
    /// Inspect a recorded local process without confusing probe failure with death.
    ///
    /// A changed boot or process generation, or a positive kernel exit indication,
    /// establishes death. A different live executable image remains unknown. This
    /// proof does not authorize input or a signal without separate pane ownership.
    pub fn process_liveness(&self, expected: &CustomProcessIdentity) -> ProcessLiveness {
        agent_queue::identity::liveness(expected)
    }

    /// Same-kind processes a dead pinned leader left in this pane
    /// (#1603 agentctl-orphaned-harness).
    /// Empty unless the pinned generation is positively dead in this
    /// boot and the pane's shell and foreground stand through the
    /// scan. A pane that cannot be read proves nothing: this names a
    /// finding, never a failure.
    pub fn orphaned_harness_processes(
        &self,
        pane_id: &str,
        harness: &str,
        pinned: &CustomProcessIdentity,
    ) -> Vec<u64> {
        if !pinned_dead_this_boot(pinned) {
            return Vec::new();
        }
        let Ok(state) = self.pane_process_state(pane_id, &|| false) else {
            return Vec::new();
        };
        let pids = orphaned_harness_processes_in(
            Path::new("/proc"),
            state.shell_pid,
            state.foreground_process_group_id,
            pinned.pid,
            harness,
        );
        if pids.is_empty() {
            return pids;
        }
        let stands = self
            .pane_process_state(pane_id, &|| false)
            .is_ok_and(|again| {
                (again.shell_pid, again.foreground_process_group_id)
                    == (state.shell_pid, state.foreground_process_group_id)
            });
        if stands && pinned_dead_this_boot(pinned) {
            pids
        } else {
            Vec::new()
        }
    }

    /// Pin the sole foreground process, or a native harness group leader whose
    /// adapter permits foreground helpers. Never select a child or shell wrapper.
    pub fn harness_identity(
        &self,
        pane_id: &str,
        kind: &str,
    ) -> Result<Option<CustomProcessIdentity>> {
        self.harness_identity_with_cancellation(pane_id, kind, &|| false)
    }

    fn harness_identity_with_cancellation(
        &self,
        pane_id: &str,
        kind: &str,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Option<CustomProcessIdentity>> {
        let state = self.pane_process_state(pane_id, cancelled)?;
        if state.foreground_process_group_id == state.shell_pid {
            return Ok(None);
        }
        let leader = state.processes.iter().find(|process| {
            process.get("pid").and_then(Value::as_u64) == Some(state.foreground_process_group_id)
        });
        let Some(pid) = leader.and_then(|process| process.get("pid").and_then(Value::as_u64))
        else {
            return Ok(None);
        };
        let Ok(observed) = live_custom_process(pid) else {
            return Ok(None);
        };
        if state.processes.len() != 1 && !self.native_group_leader(&observed.identity, kind) {
            return Ok(None);
        }
        Ok(
            (observed.process_group_id == state.foreground_process_group_id)
                .then_some(observed.identity),
        )
    }
    fn native_group_leader(&self, expected: &CustomProcessIdentity, kind: &str) -> bool {
        let same = || {
            live_custom_process(expected.pid)
                .ok()
                .is_some_and(|observed| observed.identity == *expected)
        };
        same()
            && fs::read_link(format!("/proc/{}/exe", expected.pid))
                .ok()
                .is_some_and(|path| {
                    crate::harness::adapter(kind)
                        .is_some_and(|adapter| adapter.native_group_leader(&path))
                })
            && same()
    }

    /// Read the argument vector of one pinned process generation, or `None`.
    ///
    /// The identity is proved before and after `/proc/PID/cmdline` is read, so the vector
    /// cannot belong to a reused process ID. Only the command line is read, never the
    /// environment. A vector that is not NUL-separated UTF-8 text, exceeds 256 KiB, or holds an
    /// empty argument is `None`.
    pub fn process_command_line(&self, expected: &CustomProcessIdentity) -> Option<Vec<String>> {
        pinned_command_line(expected)
    }

    /// The pinned command process `identity`, still the pane's foreground process, when it has
    /// re-executed itself since it was recorded (see [`ReexecutedCommand`]).
    pub fn pane_command_reexecuted(
        &self,
        pane_id: &str,
        identity: &CustomProcessIdentity,
    ) -> Result<Option<ReexecutedCommand>> {
        let (foreground_process_group_id, processes) =
            self.foreground_processes(pane_id, &|| false)?;
        let matches = processes
            .iter()
            .filter(|process| process.get("pid").and_then(Value::as_u64) == Some(identity.pid))
            .count();
        if matches != 1 {
            return Ok(None);
        }
        Ok(reexecuted_command(identity, foreground_process_group_id))
    }

    /// Is the same pinned process still the foreground group leader? Helpers are
    /// accepted only for the adapter's native executable, never a wrapper.
    pub fn verify_harness_identity(
        &self,
        pane_id: &str,
        expected: &CustomProcessIdentity,
    ) -> Result<bool> {
        self.verify_harness_identity_with_cancellation(pane_id, expected, &|| false)
    }

    fn verify_harness_identity_with_cancellation(
        &self,
        pane_id: &str,
        expected: &CustomProcessIdentity,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<bool> {
        let state = self.pane_process_state(pane_id, cancelled)?;
        if !expected.valid() || expected.pid != state.foreground_process_group_id {
            return Ok(false);
        }
        if !state
            .processes
            .iter()
            .any(|process| process.get("pid").and_then(Value::as_u64) == Some(expected.pid))
        {
            return Ok(false);
        }
        let Ok(observed) = live_custom_process(expected.pid) else {
            return Ok(false);
        };
        if state.processes.len() != 1
            && !crate::harness::all()
                .iter()
                .any(|adapter| self.native_group_leader(expected, adapter.name()))
        {
            return Ok(false);
        }
        Ok(
            observed.process_group_id == state.foreground_process_group_id
                && observed.identity == *expected,
        )
    }

    pub(crate) fn codex_idle_ready_with_cancellation(
        &self,
        info: &AgentPaneInfo,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<bool> {
        let native_valid = match (&info.session_agent, &info.session_value) {
            (None, None) => true,
            (Some(agent), Some(value)) => {
                agent == "codex" && !value.is_empty() && !value.contains('\0')
            }
            _ => false,
        };
        // A `working` verdict counts only when Herdr's own explanation
        // attributes it to the OSC title alone (#1207 codex-start-ready):
        // a fresh Codex can leave its title saying working after it has
        // already drawn its idle prompt, and the visible prompt then wins.
        // A screen-derived working verdict is never overridden, and an
        // explanation Herdr cannot give proves nothing (fail closed).
        let stale_title_working =
            info.status == "working" && self.title_working(&info.pane_id).unwrap_or(false);
        if info.agent.as_deref() != Some("codex")
            || (info.status != "unknown" && !stale_title_working)
            || !native_valid
            || info
                .terminal_id
                .as_deref()
                .is_none_or(|value| value.is_empty() || value.contains('\0'))
        {
            return Ok(false);
        }
        let Some(identity) =
            self.harness_identity_with_cancellation(&info.pane_id, "codex", cancelled)?
        else {
            return Ok(false);
        };
        let screen = self.read_screen_with_cancellation(&info.pane_id, cancelled)?;
        if !crate::harness::codex::idle_composer(&screen) {
            return Ok(false);
        }
        let confirmed = self.pane_info_with_cancellation(&info.pane_id, cancelled)?;
        Ok(confirmed == *info
            && self.verify_harness_identity_with_cancellation(
                &info.pane_id,
                &identity,
                cancelled,
            )?)
    }
    /// Invoke and validate the corresponding Herdr agent-control operation.
    pub fn send_keys(&self, pane_id: &str, keys: &str) -> Result<()> {
        self.send_keys_with_cancellation(pane_id, keys, &|| false)
    }
    pub(crate) fn send_keys_with_cancellation(
        &self,
        pane_id: &str,
        keys: &str,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<()> {
        self.send_keys_expecting(pane_id, keys, None, cancelled)
    }
    /// Send named keys, optionally refused by the server unless the pane still holds
    /// `expect_terminal`.
    pub(crate) fn send_keys_expecting(
        &self,
        pane_id: &str,
        keys: &str,
        expect_terminal: Option<&str>,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<()> {
        self.input_ok(
            strings(&["pane", "send-keys", pane_id, keys]),
            &format!("pane send-keys {pane_id}"),
            expect_terminal,
            cancelled,
        )
    }
    fn workspace_entries(&self) -> Result<Vec<Map<String, Value>>> {
        let result = self.call(&strings(&["workspace", "list"]), "workspace list")?;
        let values = value_array(result.get("workspaces"), "workspace list.workspaces")?;
        object_entries(values, "workspace list entry")
    }
    fn call(&self, args: &[String], purpose: &str) -> Result<Map<String, Value>> {
        self.call_with_cancellation(args, purpose, &|| false)
    }
    fn call_with_cancellation(
        &self,
        args: &[String],
        purpose: &str,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Map<String, Value>> {
        let completed =
            self.invoke_with_timeout_and_cancellation(args, CONTROL_TIMEOUT, cancelled)?;
        if completed.status != 0 {
            return Err(AdapterError::unavailable(format!(
                "{purpose}: {}",
                detail(&completed)
            )));
        }
        let document = serde_json::from_str::<Value>(&completed.stdout).map_err(|_| {
            let preview: String = completed.stdout.trim().chars().take(200).collect();
            AdapterError::unavailable(format!(
                "{purpose}: herdr returned non-JSON output: {preview:?}"
            ))
        })?;
        let envelope = document.as_object().ok_or_else(|| {
            AdapterError::unavailable(format!("{purpose}: Herdr response is not an object"))
        })?;
        envelope
            .get("result")
            .and_then(Value::as_object)
            .cloned()
            .ok_or_else(|| {
                AdapterError::unavailable(format!("{purpose}: Herdr response has no result object"))
            })
    }
    fn call_ok(&self, args: &[String], purpose: &str) -> Result<()> {
        self.call_ok_with_cancellation(args, purpose, &|| false)
    }
    fn call_ok_with_cancellation(
        &self,
        args: &[String],
        purpose: &str,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<()> {
        let completed =
            self.invoke_with_timeout_and_cancellation(args, CONTROL_TIMEOUT, cancelled)?;
        if completed.status == 0 {
            Ok(())
        } else {
            Err(AdapterError::unavailable(format!(
                "{purpose}: {}",
                detail(&completed)
            )))
        }
    }
    /// Create a tab and capture its initial pane from the same allocation result.
    pub fn create_tab_with_pane(
        &self,
        workspace: &str,
        label: &str,
        cwd: &str,
        environment: &[String],
    ) -> Result<(String, String)> {
        let arguments = tab_create_arguments(workspace, label, cwd, environment);
        let result = self.call(&arguments, "tab create")?;
        let tab = required_object(&result, "tab", "tab create")?;
        let pane = required_object(&result, "root_pane", "tab create")?;
        let tab_id = required_string(tab, "tab_id", "tab create")?;
        if required_string(pane, "tab_id", "created pane")? != tab_id
            || required_string(pane, "workspace_id", "created pane")? != workspace
        {
            return Err(AdapterError::unavailable(
                "created pane does not belong to the allocated tab/workspace",
            ));
        }
        Ok((tab_id, required_string(pane, "pane_id", "tab create")?))
    }
    /// Close exactly the owned pane; concurrent human-created sibling panes survive.
    pub fn close_pane(&self, pane: &str) -> Result<()> {
        self.call_ok(&strings(&["pane", "close", pane]), "pane close")
    }
    /// Focus the named pane in its existing Herdr workspace.
    pub fn focus_pane(&self, pane: &str) -> Result<()> {
        self.call_ok(&strings(&["agent", "focus", pane]), "agent focus")
    }
}

fn workspace_create_arguments(label: &str, cwd: &str, environment: &[String]) -> Vec<String> {
    let mut arguments = strings(&["workspace", "create", "--label", label, "--cwd", cwd]);
    append_environment_and_no_focus(&mut arguments, environment);
    arguments
}

fn tab_create_arguments(
    workspace: &str,
    label: &str,
    cwd: &str,
    environment: &[String],
) -> Vec<String> {
    let mut arguments = strings(&[
        "tab",
        "create",
        "--workspace",
        workspace,
        "--label",
        label,
        "--cwd",
        cwd,
    ]);
    append_environment_and_no_focus(&mut arguments, environment);
    arguments
}

fn append_environment_and_no_focus(arguments: &mut Vec<String>, environment: &[String]) {
    for entry in environment {
        arguments.extend(["--env".to_owned(), entry.clone()]);
    }
    arguments.push("--no-focus".to_owned());
}

/// Herdr's `agent explain` verdict for one pane, as [`parse_explain`] reads it.
struct Explained {
    /// Interactive agent implementation, when Herdr recognizes one.
    agent: Option<String>,
    /// The verdict state, or `"unknown"` when no rule matched.
    state: String,
    /// The state is `working` under a rule whose region is the OSC title.
    title_working: bool,
}

/// Read `agent explain` output: the agent kind, its state, and whether a
/// `working` state came from the OSC title. A default for a known agent
/// with no matching rule is not screen evidence, and no verdict but a
/// matched one survives.
fn parse_explain(stdout: &str) -> Explained {
    let mut agent = None;
    let mut state = None;
    let mut rule = None;
    let mut fallback = false;
    for line in stdout.lines() {
        if let Some((key, value)) = line.split_once(':') {
            match key.trim() {
                "agent" if agent.is_none() => agent = Some(value.trim().to_owned()),
                "state" if state.is_none() => state = Some(value.trim().to_owned()),
                "rule" if rule.is_none() => rule = Some(value.trim().to_owned()),
                "fallback_reason" => fallback = true,
                _ => {}
            }
        }
    }
    // A default for a known agent with no matching rule is not screen evidence.
    let matched = !fallback && rule.as_deref().is_some_and(|rule| rule != "none");
    let state = state
        .filter(|state| {
            matched
                && matches!(
                    state.as_str(),
                    "idle" | "working" | "blocked" | "done" | "unknown"
                )
        })
        .unwrap_or_else(|| "unknown".to_owned());
    let title_working = state == "working"
        && rule
            .as_deref()
            .is_some_and(|rule| rule.contains("region=osc_title"));
    Explained {
        agent: agent.filter(|agent| !agent.is_empty()),
        state,
        title_working,
    }
}

/// `agent explain`'s matched rule and any fallback reason, as `rule R, fallback F`.
fn explain_rule_summary(stdout: &str) -> String {
    let field = |key: &str| {
        stdout.lines().find_map(|line| {
            line.split_once(':')
                .filter(|(name, _)| name.trim() == key)
                .map(|(_, value)| value.trim().to_owned())
        })
    };
    let mut summary = format!(
        "rule {}",
        field("rule").unwrap_or_else(|| "none".to_owned())
    );
    if let Some(reason) = field("fallback_reason") {
        summary.push_str(&format!(", fallback {reason}"));
    }
    summary
}

fn parse_pane_info(result: &Map<String, Value>, pane_id: &str) -> Result<AgentPaneInfo> {
    let pane = required_object(result, "pane", "pane get")?;
    let returned = required_string(pane, "pane_id", "pane get")?;
    if returned != pane_id {
        return Err(AdapterError::unavailable(format!(
            "pane get: returned pane {returned:?}, expected {pane_id:?}"
        )));
    }
    let (session_agent, session_value) = match pane.get("agent_session") {
        None | Some(Value::Null) => (None, None),
        Some(Value::Object(session)) => (
            optional_string(session, "agent", "pane agent_session")?,
            optional_string(session, "value", "pane agent_session")?,
        ),
        Some(_) => {
            return Err(AdapterError::unavailable(
                "pane get: 'agent_session' is not an object",
            ));
        }
    };
    let scroll = match pane.get("scroll") {
        None | Some(Value::Null) => None,
        Some(Value::Object(scroll)) => Some(PaneScroll {
            offset_from_bottom: required_u64(scroll, "offset_from_bottom", "pane scroll")?,
            max_offset_from_bottom: required_u64(scroll, "max_offset_from_bottom", "pane scroll")?,
            viewport_rows: required_u64(scroll, "viewport_rows", "pane scroll")?,
        }),
        Some(_) => {
            return Err(AdapterError::unavailable(
                "pane get: 'scroll' is not an object",
            ));
        }
    };
    Ok(AgentPaneInfo {
        pane_id: returned,
        workspace_id: required_string(pane, "workspace_id", "pane get")?,
        cwd: required_string(pane, "cwd", "pane get")?,
        agent: optional_string(pane, "agent", "pane get")?,
        status: optional_string(pane, "agent_status", "pane get")?
            .unwrap_or_else(|| "unknown".to_owned()),
        session_agent,
        session_value,
        scroll,
        terminal_id: optional_string(pane, "terminal_id", "pane get")?,
        tab_id: optional_string(pane, "tab_id", "pane get")?,
        reported_status: None,
    })
}

fn resolve_executable(configured: &Path) -> Result<PathBuf> {
    let candidates = if configured.components().count() > 1 || configured.is_absolute() {
        vec![configured.to_owned()]
    } else {
        std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
            .map(|directory| directory.join(configured))
            .collect()
    };
    resolve_executable_candidates(configured, &candidates)
}

/// Whether this caller may execute `path`, asked of the kernel rather
/// than read off the mode (#3094 bridge-herdr-path). A mode bit only
/// says somebody may execute it, so a file executable by its group or
/// by other people but not by the service user used to pass here and
/// then fail every spawn with permission denied.
fn caller_may_execute(path: &Path) -> io::Result<bool> {
    let spelled = std::ffi::CString::new(path.as_os_str().as_bytes())
        .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
    // SAFETY: `spelled` is a NUL-terminated copy of the path, alive for
    // the call, and `access` reads it without writing anywhere.
    if unsafe { libc::access(spelled.as_ptr(), libc::X_OK) } == 0 {
        return Ok(true);
    }
    let error = io::Error::last_os_error();
    // The metadata read just before this needed search permission on
    // every ancestor, so permission denied here is the file itself:
    // proved not executable by this caller, not uninspectable.
    if error.kind() == io::ErrorKind::PermissionDenied {
        Ok(false)
    } else {
        Err(error)
    }
}

fn resolve_executable_candidates(configured: &Path, candidates: &[PathBuf]) -> Result<PathBuf> {
    // Only proved absence earns the missing kind (#3094
    // bridge-herdr-path), exactly as the record loader treats an agent
    // directory. `NotFound` is that proof, and so is a candidate that
    // is not a regular file or that this caller may not execute. A
    // sealed ancestor, a link loop or a mount that has not answered yet
    // proves nothing about what sits there, so it stays unavailable and
    // a bridge keeps exit 1 until boot recovery can heal it. A usable
    // candidate later in the list still wins over an uninspectable
    // earlier one, which only decides the failure when none works.
    let mut uninspectable = None;
    for path in candidates {
        let proved = match fs::metadata(path) {
            Ok(metadata) if !metadata.is_file() => continue,
            Ok(_) => caller_may_execute(path),
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => Err(error),
        };
        match proved {
            Ok(true) => {
                return fs::canonicalize(path).map_err(|error| {
                    AdapterError::unavailable(format!("cannot resolve Herdr executable: {error}"))
                });
            }
            Ok(false) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => {
                uninspectable.get_or_insert_with(|| {
                    format!(
                        "cannot inspect Herdr executable {}: {error}",
                        path.display()
                    )
                });
            }
        }
    }
    if let Some(reason) = uninspectable {
        return Err(AdapterError::unavailable(format!(
            "{reason}; whether Herdr is there is not proved, so this may answer on the \
             next try"
        )));
    }
    // Typed at the source: every candidate is proved absent, not a
    // regular file, or not executable by this caller, so a bridge
    // startup can exit 78 instead of matching this text. A
    // canonicalization failure above stays unavailable, and so does a
    // spawn that races a deletion.
    Err(AdapterError::executable_missing(format!(
        "Herdr executable not found: {}; install Herdr or pass --herdr-bin",
        configured.display()
    )))
}

pub(crate) fn account_home() -> Result<PathBuf> {
    // SAFETY: getpwuid_r writes only into the supplied record and byte buffer;
    // the C string is copied before either backing allocation is dropped.
    let uid = unsafe { libc::getuid() };
    let suggested = unsafe { libc::sysconf(libc::_SC_GETPW_R_SIZE_MAX) };
    let mut size = if suggested > 0 {
        usize::try_from(suggested).unwrap_or(16_384)
    } else {
        16_384
    };
    loop {
        let mut record = std::mem::MaybeUninit::<libc::passwd>::uninit();
        let mut result = std::ptr::null_mut();
        let mut buffer = vec![0_u8; size];
        let code = unsafe {
            libc::getpwuid_r(
                uid,
                record.as_mut_ptr(),
                buffer.as_mut_ptr().cast(),
                buffer.len(),
                &mut result,
            )
        };
        if code == libc::ERANGE {
            size = size.saturating_mul(2);
            if size > 16 * 1024 * 1024 {
                return Err(AdapterError::unavailable(
                    "cannot resolve current account home: account record is too large",
                ));
            }
            continue;
        }
        if code != 0 {
            return Err(AdapterError::unavailable(format!(
                "cannot resolve current account home: {}",
                io::Error::from_raw_os_error(code)
            )));
        }
        if result.is_null() {
            return Err(AdapterError::unavailable(
                "cannot resolve current account home: no account record",
            ));
        }
        let record = unsafe { record.assume_init() };
        if record.pw_dir.is_null() {
            return Err(AdapterError::unavailable(
                "the current account has no home directory",
            ));
        }
        let bytes = unsafe { CStr::from_ptr(record.pw_dir) }.to_bytes();
        if bytes.is_empty() {
            return Err(AdapterError::unavailable(
                "the current account has no home directory",
            ));
        }
        return Ok(PathBuf::from(OsString::from_vec(bytes.to_vec())));
    }
}

pub(crate) fn resolve_harness_executable(kind: &str) -> Result<PathBuf> {
    resolve_harness_executable_searching(kind, true)
}

/// [`resolve_harness_executable`] without `PATH` or `$HOME`: the system
/// directories, then the account home's, and nothing else.
///
/// The skill installer takes this route. A harness launch may trust the
/// caller's `PATH`, since that's the binary their shell would run, but
/// installing a skill executes `muse` to write its own configuration,
/// and a `PATH` somebody else planted shouldn't choose that program.
pub(crate) fn resolve_fixed_harness_executable(kind: &str) -> Result<PathBuf> {
    resolve_harness_executable_searching(kind, false)
}

fn resolve_harness_executable_searching(kind: &str, search_path: bool) -> Result<PathBuf> {
    if kind.is_empty()
        || !kind.as_bytes()[0].is_ascii_lowercase()
        || !kind
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
    {
        return Err(AdapterError::unavailable(
            "custom harness name must contain lowercase ASCII letters, digits, or hyphens",
        ));
    }
    // An operator may name any harness's fixed install location with
    // `AGENTCTL_<KIND>_BIN` (kind uppercased, `-` as `_`); the tmux backend
    // launches harnesses itself, so it needs the same override Herdr's
    // custom-pane path has long had for Muse.
    let override_name = format!(
        "AGENTCTL_{}_BIN",
        kind.to_ascii_uppercase().replace('-', "_")
    );
    if let Some(configured) = std::env::var_os(&override_name) {
        let path = PathBuf::from(configured);
        if !path.is_absolute() {
            return Err(AdapterError::unavailable(format!(
                "{override_name} must be an absolute path"
            )));
        }
        let resolved = fs::canonicalize(&path).map_err(|error| {
            AdapterError::unavailable(format!(
                "cannot inspect {kind} executable {}: {error}",
                path.display()
            ))
        })?;
        let metadata = fs::metadata(&resolved).map_err(|error| {
            AdapterError::unavailable(format!(
                "cannot inspect {kind} executable {}: {error}",
                resolved.display()
            ))
        })?;
        if !metadata.is_file()
            || metadata.permissions().mode() & 0o111 == 0
            || metadata.permissions().mode() & 0o022 != 0
        {
            return Err(AdapterError::unavailable(format!(
                "refusing unsafe {kind} executable: {}",
                resolved.display()
            )));
        }
        return Ok(resolved);
    }
    // For a launch, PATH decides next, as it already does for a headless harness and
    // for a bare Herdr name (#3402). A harness somebody installed with
    // npm, volta or a package manager lives wherever their shell finds
    // it, and ignoring that left agentctl launching a different binary
    // from the one the same shell would run -- or, in a clean
    // environment, reaching past an empty HOME to the host's real
    // harness. The fixed locations stay as the fallback, so a timer or
    // a unit whose PATH names nothing still resolves exactly what it
    // resolved before.
    if !search_path {
        let account = account_home()?;
        return resolve_harness_executable_from(
            kind,
            None,
            None,
            Some(account.as_path()),
            &[Path::new("/usr/local/bin"), Path::new("/usr/bin")],
        )
        .ok_or_else(|| {
            AdapterError::unavailable(format!(
                "custom harness executable {kind:?} was not found in fixed install locations"
            ))
        });
    }
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|home| home.is_absolute());
    resolve_harness_executable_from(
        kind,
        std::env::var_os("PATH").as_deref(),
        home.as_deref(),
        account_home().ok().as_deref(),
        &[Path::new("/usr/local/bin"), Path::new("/usr/bin")],
    )
    .ok_or_else(|| {
        AdapterError::unavailable(format!(
            "custom harness executable {kind:?} was not found on PATH or in fixed \
             install locations; install it on PATH or set {override_name}"
        ))
    })
}

/// Whether `path` is a harness agentctl may launch: a regular file,
/// executable, and writable by nobody but its owner. Every route to a
/// harness takes this check, so PATH can't name a weaker binary than
/// the fixed locations could.
fn safe_harness_file(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|metadata| {
        metadata.is_file()
            && metadata.permissions().mode() & 0o111 != 0
            && metadata.permissions().mode() & 0o022 == 0
    })
}

/// [`resolve_harness_executable`] past the explicit override, with the
/// environment handed in so a test can name its own PATH and homes
/// instead of the host's.
///
/// A PATH entry counts only when it's absolute and its directory isn't
/// group- or other-writable. PATH itself is the caller's choice, which
/// is the trust a shell already gives it, but a relative entry would
/// let the working directory choose the harness and a writable
/// directory would let somebody else plant one, and neither is a
/// choice the caller visibly made. An entry that fails either check is
/// skipped rather than refused, because the next entry or the fixed
/// locations may hold the real install. `$HOME`'s own bin directories
/// come before the account home's, so an environment that names its
/// home isn't answered from somewhere else; the account home stays
/// last for a unit that sets no HOME at all.
fn resolve_harness_executable_from(
    kind: &str,
    path: Option<&std::ffi::OsStr>,
    home: Option<&Path>,
    account: Option<&Path>,
    system: &[&Path],
) -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(path) = path {
        for directory in std::env::split_paths(path) {
            if directory.is_absolute()
                && fs::metadata(&directory).is_ok_and(|metadata| {
                    metadata.is_dir() && metadata.permissions().mode() & 0o022 == 0
                })
            {
                candidates.push(directory.join(kind));
            }
        }
    }
    candidates.extend(system.iter().map(|directory| directory.join(kind)));
    for home in [home, account].into_iter().flatten() {
        for relative in [".local/bin", "bin", ".cargo/bin"] {
            let candidate = home.join(relative).join(kind);
            if !candidates.contains(&candidate) {
                candidates.push(candidate);
            }
        }
    }
    candidates
        .iter()
        .find(|path| safe_harness_file(path))
        .and_then(|path| fs::canonicalize(path).ok())
}

pub(crate) fn shell_join(arguments: &[String]) -> Result<String> {
    let mut quoted = Vec::with_capacity(arguments.len());
    for value in arguments {
        if value.contains('\0') {
            return Err(AdapterError::unavailable(
                "harness arguments must contain no NUL",
            ));
        }
        if !value.is_empty()
            && value.bytes().all(|byte| {
                byte.is_ascii_alphanumeric()
                    || matches!(byte, b'_' | b'-' | b'.' | b'/' | b':' | b'=' | b',' | b'+')
            })
        {
            quoted.push(value.clone());
        } else {
            quoted.push(format!("'{}'", value.replace('\'', "'\\''")));
        }
    }
    Ok(quoted.join(" "))
}
fn strings(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_owned()).collect()
}

fn detail(output: &CommandOutput) -> String {
    let detail = if output.stderr.trim().is_empty() {
        output.stdout.trim()
    } else {
        output.stderr.trim()
    };
    if detail.is_empty() {
        format!("exit {}", output.status)
    } else {
        detail.to_owned()
    }
}

/// The `code` of a Herdr error object quoted in `detail`, such as `pane_not_found`.
pub(crate) fn herdr_error_code(detail: &str) -> Option<String> {
    let compact: String = detail
        .chars()
        .filter(|character| !character.is_whitespace())
        .collect();
    let (_, rest) = compact.split_once("\"code\":\"")?;
    rest.split_once('"').map(|(code, _)| code.to_owned())
}

/// The doctor finding for a backend refusal naming a closed workspace, tab, or pane.
///
/// This says only what kind of thing the backend couldn't find, never
/// whose it was. A caller that addressed one exact target itself
/// already knows the subject from the call it made; a caller holding
/// only the error text, the way the watcher holds a status row's
/// probe error, has to ask [`missing_target_is`] instead.
pub(crate) fn missing_target(detail: &str) -> Option<&'static str> {
    if let Some(code) = herdr_error_code(detail) {
        return match code.as_str() {
            "workspace_not_found" => Some("workspace-missing"),
            "tab_not_found" => Some("tab-missing"),
            "pane_not_found" => Some("pane-missing"),
            _ => None,
        };
    }
    // The tmux backend's own not-found spellings, from its pane census and
    // session/window lookups.
    if detail.contains("tmux pane ") && detail.contains("not found") {
        return Some("pane-missing");
    }
    if detail.contains("tmux window ") && detail.contains("not found") {
        return Some("tab-missing");
    }
    if detail.contains("tmux session ") && detail.contains("not found") {
        return Some("workspace-missing");
    }
    None
}

/// The `message` of the Herdr error object quoted in `detail`, where
/// the object parses whole.
fn herdr_error_message(detail: &str) -> Option<String> {
    let document: Value = serde_json::from_str(&detail[detail.find('{')?..]).ok()?;
    document["error"]["message"]
        .as_str()
        .or_else(|| document["message"].as_str())
        .map(str::to_owned)
}

/// Whether `detail` proves this exact pane, tab, or workspace gone,
/// rather than something of that kind.
///
/// Herdr's own message is often no help here, since a real refusal
/// can say only `pane not found`. The label this client puts in front
/// of it names the subject instead, so a parsed not-found code counts
/// beside a status probe's own operation on one of these ids: a pane
/// operation (`pane get`, `pane read`, `pane process-info`,
/// `agent explain`, or the relay's `report custom agent`) may report
/// the pane, its tab, or its workspace missing, a `tab get` the tab or
/// its workspace, and a `workspace get` the workspace alone. The id
/// has to stand whole between the operation and its colon, because
/// `w1:p1` is a prefix of `w1:p10` and a substring check would let a
/// neighbour's close prove this lane gone. Where the label carries no
/// subject, as a listing's doesn't, Herdr's parsed message has to name
/// the missing thing exactly (`pane w1:p1 not found`); the id showing
/// up anywhere else in the text proves nothing, since an error can
/// quote a screen or a command that mentions it. Tmux spells the whole
/// refusal itself, so its pane, window, and session forms match whole
/// or not at all, quoted debug form included.
///
/// Anything looser stays unproved on purpose. A generic `pane-missing`
/// or `no such pane`, a code with neither a labelled operation nor an
/// exact message, and a refusal naming another lane's ids all read as
/// a lane nobody could read.
pub(crate) fn missing_target_is(
    detail: &str,
    pane: Option<&str>,
    tab: Option<&str>,
    workspace: Option<&str>,
) -> bool {
    fn present(id: Option<&str>) -> Option<&str> {
        id.filter(|id| !id.is_empty())
    }
    let Some(missing) = missing_target(detail) else {
        return false;
    };
    let (pane, tab, workspace) = (present(pane), present(tab), present(workspace));
    if herdr_error_code(detail).is_none() {
        return match missing {
            "pane-missing" => pane.is_some_and(|id| detail == format!("tmux pane {id} not found")),
            "tab-missing" => {
                tab.is_some_and(|id| detail == format!("tmux window {id:?} not found"))
            }
            "workspace-missing" => {
                workspace.is_some_and(|id| detail == format!("tmux session {id:?} not found"))
            }
            _ => false,
        };
    }
    let (noun, named) = match missing {
        "pane-missing" => ("pane", pane),
        "tab-missing" => ("tab", tab),
        "workspace-missing" => ("workspace", workspace),
        _ => return false,
    };
    if named.is_some_and(|id| {
        herdr_error_message(detail).as_deref() == Some(format!("{noun} {id} not found").as_str())
    }) {
        return true;
    }
    let subjects: [(&[&str], Option<&str>, &[&str]); 3] = [
        (
            &[
                "pane get",
                "pane read",
                "pane process-info",
                "agent explain",
                "report custom agent",
            ],
            pane,
            &["pane-missing", "tab-missing", "workspace-missing"],
        ),
        (&["tab get"], tab, &["tab-missing", "workspace-missing"]),
        (&["workspace get"], workspace, &["workspace-missing"]),
    ];
    subjects.iter().any(|(operations, id, proves)| {
        proves.contains(&missing)
            && id.is_some_and(|id| {
                operations
                    .iter()
                    .any(|operation| detail.starts_with(&format!("{operation} {id}: ")))
            })
    })
}

/// Whether a refused input command reported Herdr's `expectation_failed` error code.
fn expectation_failed(detail: &str) -> bool {
    detail
        .chars()
        .filter(|character| *character != ' ')
        .collect::<String>()
        .contains("\"code\":\"expectation_failed\"")
}

/// Whether `herdr status server` output lists `input-expect` on its `capabilities:` line.
fn advertises_input_expect(status: &str) -> bool {
    let mut supported = false;
    for line in status.lines() {
        if let Some((key, value)) = line.split_once(':') {
            if key.trim() == "capabilities" {
                supported = value
                    .replace(',', " ")
                    .split_whitespace()
                    .any(|token| token == "input-expect");
            }
        }
    }
    supported
}

fn stderr_detail(output: &CommandOutput) -> String {
    let detail = output.stderr.trim();
    if detail.is_empty() {
        format!("exit {}", output.status)
    } else {
        detail.to_owned()
    }
}

fn value_array<'a>(value: Option<&'a Value>, what: &str) -> Result<&'a [Value]> {
    match value {
        Some(Value::Array(values)) => Ok(values),
        None | Some(_) => Err(AdapterError::unavailable(format!(
            "{what}: expected an array"
        ))),
    }
}

fn object_entries(values: &[Value], what: &str) -> Result<Vec<Map<String, Value>>> {
    values
        .iter()
        .map(|value| {
            value
                .as_object()
                .cloned()
                .ok_or_else(|| AdapterError::unavailable(format!("{what}: expected an object")))
        })
        .collect()
}

fn required_object<'a>(
    object: &'a Map<String, Value>,
    key: &str,
    what: &str,
) -> Result<&'a Map<String, Value>> {
    object
        .get(key)
        .and_then(Value::as_object)
        .ok_or_else(|| AdapterError::unavailable(format!("{what}: {key:?} is not an object")))
}

fn required_string(object: &Map<String, Value>, key: &str, what: &str) -> Result<String> {
    object
        .get(key)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| AdapterError::unavailable(format!("{what}: {key:?} is not a string")))
}

fn required_u64(object: &Map<String, Value>, key: &str, what: &str) -> Result<u64> {
    object.get(key).and_then(Value::as_u64).ok_or_else(|| {
        AdapterError::unavailable(format!("{what}: {key:?} is not a non-negative integer"))
    })
}

fn optional_string(object: &Map<String, Value>, key: &str, what: &str) -> Result<Option<String>> {
    match object.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) => Ok(Some(value.clone())),
        Some(_) => Err(AdapterError::unavailable(format!(
            "{what}: {key:?} is not a string"
        ))),
    }
}

fn unique_label_id(
    entries: &[Map<String, Value>],
    id_key: &str,
    label: &str,
    kind: &str,
) -> Result<Option<String>> {
    let mut matches = Vec::new();
    for entry in entries {
        if optional_string(entry, "label", &format!("{kind} list entry"))?.as_deref() == Some(label)
        {
            matches.push(required_string(
                entry,
                id_key,
                &format!("{kind} list entry"),
            )?);
        }
    }
    if matches.len() > 1 {
        return Err(AdapterError::unavailable(format!(
            "{kind} label {label:?} is ambiguous: {} matching IDs",
            matches.len()
        )));
    }
    Ok(matches.into_iter().next())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(target_os = "linux")]
    mod herdr_compatibility;
    #[cfg(target_os = "linux")]
    use std::io::Write as _;
    #[cfg(target_os = "linux")]
    use std::process::Child;
    #[cfg(target_os = "linux")]
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    #[cfg(target_os = "linux")]
    use std::sync::Arc;
    #[cfg(target_os = "linux")]
    use std::thread;

    #[cfg(target_os = "linux")]
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);
    #[cfg(target_os = "linux")]
    static EXECUTABLE_FIXTURE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    #[cfg(target_os = "linux")]
    static SIGNAL_FIXTURE: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// Take a fixture lock (#499 agentctl-fixture-poison-flake). Both
    /// fixtures are `Mutex<()>` serialisation only and guard no data, each
    /// user works in its own sequence-unique root, and its children and
    /// signal state are restored through guards, so a poisoned lock holds
    /// no half-finished state the next test could misread. Recovering it
    /// keeps one panicking test failing alone.
    #[cfg(target_os = "linux")]
    fn lock_fixture(fixture: &std::sync::Mutex<()>) -> std::sync::MutexGuard<'_, ()> {
        fixture
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_panicking_fixture_user_does_not_fail_the_next_one() {
        let fixture = std::sync::Mutex::new(());
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = lock_fixture(&fixture);
            panic!("fixture user panicked on purpose");
        }));
        assert!(panicked.is_err());
        assert!(
            fixture.is_poisoned(),
            "the planted panic must really have poisoned the lock, or this proves nothing"
        );
        // Poisoning is sticky, so every later user must recover, not
        // only the first one after the panic.
        drop(lock_fixture(&fixture));
        drop(lock_fixture(&fixture));
    }

    /// #3412 agentctl-muse-settings-notice, live: the pin names Muse's
    /// launcher, which doesn't catch SIGWINCH at all, while the TUI that
    /// does runs under it in the pane's foreground group. Signalling the
    /// pinned pid alone therefore repainted nothing, and the typing
    /// baseline called the surviving damage a possible draft. A real
    /// group proves the signal reaches a catcher that isn't the pinned
    /// process; a terminal resize reaches the whole foreground group the
    /// same way.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_redraw_signals_the_harness_group_not_only_its_launcher() {
        let fixture = FakeExecutable::new("{}");
        let hits = fixture.root.join("hits");
        let ready = fixture.root.join("ready");
        let mut leader_command = Command::new("/bin/sleep");
        leader_command.arg("300").process_group(0);
        let leader = ChildGuard(leader_command.spawn().expect("start the launcher"));
        let group = leader.0.id();
        let _group = ProcessGroupGuard(group as libc::pid_t);
        let mut catcher_command = Command::new("/bin/sh");
        catcher_command
            .args([
                "-c",
                "trap 'printf x >> \"$1\"' WINCH; printf ready > \"$2\"; \
                 while :; do sleep 1; done",
                "sh",
            ])
            .arg(&hits)
            .arg(&ready)
            .process_group(group as i32);
        let _catcher = ChildGuard(catcher_command.spawn().expect("start the catcher"));
        let deadline = Instant::now() + Duration::from_secs(30);
        while !ready.exists() {
            assert!(
                Instant::now() < deadline,
                "the catcher never installed its trap"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        let observed = agent_queue::identity::observe(u64::from(group)).unwrap();
        assert_eq!(observed.process_group_id, u64::from(group));
        // A generation that isn't the live pinned process signals nothing,
        // and neither does a pin in this process's own group.
        let mut stale = observed.identity.clone();
        stale.starttime_ticks += 1;
        let error = redraw_process_group(&stale).unwrap_err();
        assert!(
            error.to_string().contains("no longer the pinned process"),
            "{error}"
        );
        let own = ChildGuard(
            Command::new("/bin/sleep")
                .arg("300")
                .spawn()
                .expect("start a process in the caller's group"),
        );
        let own_observed = agent_queue::identity::observe(u64::from(own.0.id())).unwrap();
        // SAFETY: getpgrp has no preconditions.
        assert_eq!(
            own_observed.process_group_id,
            u64::try_from(unsafe { libc::getpgrp() }).unwrap()
        );
        let error = redraw_process_group(&own_observed.identity).unwrap_err();
        assert!(error.to_string().contains("own process group"), "{error}");
        assert_eq!(
            redraw_process_group(&observed.identity).unwrap(),
            u64::from(group)
        );
        let deadline = Instant::now() + Duration::from_secs(30);
        while !hits.exists() {
            assert!(
                Instant::now() < deadline,
                "the group catcher never saw SIGWINCH"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(fs::read_to_string(&hits).unwrap(), "x");
    }

    /// #3402: PATH names the harness, the fixed locations remain the
    /// fallback a unit with a bare PATH depends on, and neither a
    /// relative entry nor a directory somebody else can write to gets
    /// to choose one.
    #[cfg(target_os = "linux")]
    #[test]
    fn harness_resolution_takes_path_then_the_fixed_locations() {
        let root = std::env::temp_dir().join(format!(
            "agentctl-harness-path-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        let install = |directory: &Path, mode: u32| -> PathBuf {
            fs::create_dir_all(directory).unwrap();
            let binary = directory.join("claude");
            fs::write(&binary, "#!/bin/sh\n").unwrap();
            fs::set_permissions(&binary, fs::Permissions::from_mode(mode)).unwrap();
            fs::canonicalize(&binary).unwrap()
        };
        let on_path = install(&root.join("bin"), 0o755);
        let system = install(&root.join("usr/bin"), 0o755);
        let home = install(&root.join("home/.local/bin"), 0o755);
        let account = install(&root.join("account/.local/bin"), 0o755);
        let system_dirs = [root.join("usr/bin")];
        let system_refs: Vec<&Path> = system_dirs.iter().map(PathBuf::as_path).collect();
        let resolve = |path: Option<std::ffi::OsString>| {
            resolve_harness_executable_from(
                "claude",
                path.as_deref(),
                Some(&root.join("home")),
                Some(&root.join("account")),
                &system_refs,
            )
        };
        assert_eq!(
            resolve(Some(std::ffi::OsString::from(root.join("bin")))),
            Some(on_path.clone()),
            "the harness the shell would run is the one agentctl launches"
        );
        assert_eq!(
            resolve(Some("bin:.".into())),
            Some(system.clone()),
            "a relative entry can't let the working directory choose"
        );
        assert_eq!(resolve(None), Some(system), "no PATH keeps today's answer");
        // A directory somebody else can plant a binary in is skipped,
        // and so is a harness somebody else can rewrite.
        fs::set_permissions(root.join("bin"), fs::Permissions::from_mode(0o777)).unwrap();
        assert_eq!(
            resolve(Some(std::ffi::OsString::from(root.join("bin")))),
            Some(fs::canonicalize(root.join("usr/bin/claude")).unwrap())
        );
        fs::set_permissions(root.join("bin"), fs::Permissions::from_mode(0o755)).unwrap();
        fs::set_permissions(root.join("bin/claude"), fs::Permissions::from_mode(0o777)).unwrap();
        assert_eq!(
            resolve(Some(std::ffi::OsString::from(root.join("bin")))),
            Some(fs::canonicalize(root.join("usr/bin/claude")).unwrap())
        );
        // With nothing on PATH or in the system directories, the named
        // home answers before the account home does.
        fs::remove_file(root.join("usr/bin/claude")).unwrap();
        assert_eq!(resolve(None), Some(home));
        fs::remove_file(root.join("home/.local/bin/claude")).unwrap();
        assert_eq!(
            resolve(None),
            Some(account),
            "a unit that sets no HOME still finds its install"
        );
        let _ = on_path;
        let _ = fs::remove_dir_all(&root);
    }

    /// #933 agentctl-agentcloud-viewer-identity: a viewer upgraded in place, its file replaced and
    /// then re-executed by the running process, is the same kernel process on another image. It is
    /// recognised, with the arguments it runs under now; a different generation is not.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_viewer_reexecuted_after_its_executable_was_replaced_is_recognised() {
        let fixture = FakeExecutable::new("{}");
        let viewer = fixture.root.join("agentterm");
        let upgrade = fixture.root.join("agentterm.new");
        let go = fixture.root.join("go");
        install_test_elf("/bin/sh", &viewer);
        // Written and closed now, so no forked test child can hold it open when it is executed.
        install_test_elf("/bin/sh", &upgrade);
        let script = "while [ ! -e \"$1\" ]; do sleep 0.02; done; exec \"$0\" -c 'sleep 30; :' agentterm -s SESSION";
        let mut started = None;
        for _ in 0..100 {
            let mut command = Command::new(&viewer);
            command
                .arg("-c")
                .arg(script)
                .arg(&viewer)
                .arg(&go)
                .process_group(0);
            match command.spawn() {
                Err(error) if error.kind() == std::io::ErrorKind::ExecutableFileBusy => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                result => {
                    started = Some(ChildGuard(result.expect("start the viewer")));
                    break;
                }
            }
        }
        let process = started.expect("the viewer's executable stayed busy for 2s");
        let pid = u64::from(process.0.id());
        let _group = ProcessGroupGuard(process.0.id() as libc::pid_t);
        let recorded = live_custom_process(pid).unwrap().identity;
        assert_eq!(
            reexecuted_command(&recorded, pid),
            None,
            "nothing has changed yet"
        );

        fs::rename(&upgrade, &viewer).unwrap();
        fs::write(&go, "").unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        let change = loop {
            if let Some(change) = reexecuted_command(&recorded, pid) {
                break change;
            }
            assert!(Instant::now() < deadline, "the viewer never re-executed");
            std::thread::sleep(Duration::from_millis(20));
        };
        assert_eq!(change.identity.pid, pid);
        assert_eq!(change.identity.starttime_ticks, recorded.starttime_ticks);
        assert_ne!(change.identity.executable_inode, recorded.executable_inode);
        assert_eq!(change.executable_path, viewer);
        assert_eq!(&change.argv[change.argv.len() - 2..], ["-s", "SESSION"]);

        // Not the foreground group, or another generation of that PID: not the recorded viewer.
        assert_eq!(reexecuted_command(&recorded, pid + 1), None);
        let mut other = recorded.clone();
        other.starttime_ticks += 1;
        assert_eq!(reexecuted_command(&other, pid), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn orphaned_group_is_only_the_dead_leaders_same_kind_children() {
        // #1603, as in the Python edition: the muse launcher (300)
        // exited, the shell (100) reclaimed the foreground, and the
        // runtime and a helper keep the leaderless group. An MCP
        // child, another kind, a zombie, a later background job and
        // another session are not this record's orphan.
        let fixture = FakeExecutable::new("{}");
        let root = fixture.root.join("proc");
        let process = |pid: u64, pgrp: u64, session: u64, state: &str, exe: Option<&str>| {
            let directory = root.join(pid.to_string());
            fs::create_dir_all(&directory).unwrap();
            let mut tail = vec![
                state.to_owned(),
                "1".to_owned(),
                pgrp.to_string(),
                session.to_string(),
            ];
            tail.extend(std::iter::repeat_n("0".to_owned(), 15));
            tail.push(pid.to_string());
            fs::write(
                directory.join("stat"),
                format!("{pid} (prog) {}\n", tail.join(" ")),
            )
            .unwrap();
            if let Some(exe) = exe {
                let _ = std::os::unix::fs::symlink(exe, directory.join("exe"));
            }
        };
        process(100, 100, 100, "S", None);
        for (pid, pgrp, session, state, exe) in [
            (303, 300, 100, "S", "/opt/muse/muse.real"),
            (302, 300, 100, "S", "/opt/muse/muse.real"),
            (304, 300, 100, "S", "/usr/bin/node"),
            (305, 300, 999, "S", "/opt/muse/muse.real"),
            (306, 400, 100, "S", "/opt/muse/muse.real"),
            (307, 300, 100, "Z", "/opt/muse/muse.real"),
            (308, 300, 100, "S", "/usr/bin/codex"),
        ] {
            process(pid, pgrp, session, state, Some(exe));
        }
        let orphans =
            |foreground| orphaned_harness_processes_in(&root, 100, foreground, 300, "muse");
        assert_eq!(orphans(100), [302, 303]);
        assert_eq!(
            orphans(300),
            Vec::<u64>::new(),
            "a live foreground group is never orphaned"
        );
        process(300, 300, 100, "S", Some("/opt/muse/muse"));
        assert_eq!(
            orphans(100),
            Vec::<u64>::new(),
            "nor is a background job whose leader lives"
        );
        process(300, 300, 100, "Z", None);
        assert_eq!(orphans(100), [302, 303]);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn process_liveness_tracks_a_real_child_before_and_after_kill() {
        // The fixture first, the child second: the fixture's
        // process-wide mutex can queue behind every other fixture
        // test, and that wait must not be spent out of the child's
        // life. The identity is pinned only once the exec has landed
        // (the condition below): a forked child not yet scheduled to
        // exec still carries this test binary's image, so an identity
        // captured then is a different process image from the sleeper
        // it becomes, and liveness rightly reads Unknown for it.
        let herdr = FakeExecutable::new("{}");
        let executable = fs::canonicalize("/usr/bin/sleep").unwrap();
        let mut process = spawn_long_lived_test_process(&executable);
        let pid = u64::from(process.0.id());
        wait_until_execd(process.0.id(), &executable);
        let identity = live_custom_process(pid).unwrap().identity;
        assert_eq!(
            herdr.client().process_liveness(&identity),
            ProcessLiveness::Alive
        );
        let pinned = agent_queue::identity::open_pidfd(pid).unwrap();
        process.0.kill().unwrap();
        let mut descriptor = libc::pollfd {
            fd: pinned.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: descriptor is initialized and refers to an owned child's pidfd.
        // The poll is the event wait; its bound only reports a hang.
        assert_eq!(unsafe { libc::poll(&mut descriptor, 1, 120_000) }, 1);
        assert_ne!(descriptor.revents & libc::POLLIN, 0);
        // Observe the unreaped zombie first, then the absent PID after reaping.
        assert_eq!(
            herdr.client().process_liveness(&identity),
            ProcessLiveness::Dead
        );
        process.0.wait().unwrap();
        assert_eq!(
            herdr.client().process_liveness(&identity),
            ProcessLiveness::Dead
        );
        assert!(
            !herdr.root.join("args").exists(),
            "liveness must not invoke Herdr"
        );
    }

    // Muse 1.4.24's plugin-hooks trust dialog, in the strings the installed
    // Muse draws ("Review hooks", "Trust all and continue", "Continue without
    // trusting"; Esc continues without trusting) (#1893).
    const HOOKS_TRUST_DIALOG: &str = "Review plugin hooks\n\
        39 new or changed hooks need your trust\n\
        \n\
        Hooks run commands on your machine when their event matches.\n\
        Approval follows the declaration, including after script updates.\n\
        \n\
        ❯ Review hooks\n\
        \x20 Trust all and continue\n\
        \x20 Continue without trusting\n\
        \n\
        Up/Down to choose, Enter to confirm. Esc continues without trusting.\n";

    #[test]
    fn a_muse_hooks_trust_dialog_is_a_waiting_pane_never_a_composer() {
        assert!(muse_hooks_trust_prompt(HOOKS_TRUST_DIALOG));
        for reported in ["idle", "done", "working"] {
            assert_eq!(
                muse_verified_pane_status(reported, HOOKS_TRUST_DIALOG),
                "waiting: hooks trust",
                "{reported}"
            );
        }
        // No composer frame exists behind the dialog, and the dialog's own
        // words are neither an idle composer nor a draft.
        assert!(!muse_verified_process_idle_composer(HOOKS_TRUST_DIALOG));
        assert!(!muse_verified_process_composer(HOOKS_TRUST_DIALOG));
        assert!(!muse_hooks_trust_prompt("Do you trust this workspace?\n"));
        // Scrollback prose quoting the dialog's words above a live
        // composer is not the dialog (#2969): the pane is idle, not
        // waiting on hooks trust.
        let quoted = format!(
            "◆ Review plugin hooks: Continue without trusting is one option\n{}\n❯\n{}\n  kiki · high · /work · YOLO\n",
            "─".repeat(40),
            "─".repeat(40)
        );
        assert!(!muse_hooks_trust_prompt(&quoted));
        assert_eq!(muse_verified_pane_status("idle", &quoted), "idle");
    }

    #[test]
    fn a_muse_trust_dialog_needs_its_question_and_options() {
        // The dialog as Muse draws it before any composer exists.
        assert!(muse_trust_prompt(
            "Do you trust this workspace?\n❯ Yes\n  No\n"
        ));
        assert!(muse_trust_prompt(
            "Muse Code at Meta\n\nDo you trust the contents of this folder?\n  Yes\n❯ No\n"
        ));
        // Transcript prose mentioning trust is not the dialog (#2969):
        // a review line, the probe's own quoted refusal, and a quoted
        // question above a working composer all stay deliverable.
        assert!(!muse_trust_prompt(
            "◆ Workspace trust/screen reads block as HerdrUnavailable instead of raising\n"
        ));
        assert!(!muse_trust_prompt(
            "hooks_trust coordinator: Muse workspace trust prompt requires human attention; no input was submitted\n"
        ));
        assert!(!muse_trust_prompt(&format!(
            "◆ The dialog asks: Do you trust this workspace?\n❯ Yes\n  No\n{}\n❯\n{}\n  kiki · high · /work · YOLO\n",
            "─".repeat(40),
            "─".repeat(40)
        )));
        // A question with no selectable options is prose, not a dialog.
        assert!(!muse_trust_prompt("Do you trust this workspace?\n"));
        assert!(!muse_trust_prompt("Do you trust me?\n❯ Yes\n  No\n"));
        assert!(muse_trust_prompt("Do you trust the folder?\n❯ Yes\n  No\n"));
        // Muse's form widget numbers its options and pads with blanks
        // and body lines between the question and the block.
        assert!(muse_trust_prompt(
            "Do you trust this workspace?\n⟩ 1. Yes, I trust this workspace\n  2. No, exit\n"
        ));
        assert!(muse_trust_prompt(&format!(
            "Do you trust this workspace?\n/work/p\nMuse will read files here.\n{}⟩ 1. Yes\n  2. No\nUp/Down to choose, Enter to confirm.\n",
            "\n".repeat(11)
        )));
        // A wrapped question still classifies.
        assert!(muse_trust_prompt(
            "Do you trust the contents of this\nfolder?\n❯ Yes\n  No\n"
        ));
        // A question line opening with a turn marker is quoted
        // conversation, as is a yes-prefixed user turn below it.
        assert!(!muse_trust_prompt(
            "◆ Do you trust this workspace?\n❯ yes, go ahead\n"
        ));
        // A quoted dialog high in a scrolled viewport, with more
        // content below its options, is not anchored at the bottom.
        assert!(!muse_trust_prompt(
            "Do you trust this workspace?\n❯ Yes\n  No\n◆ Later output\nmore\nmore\n"
        ));
        // An unnumbered plain option row extends the block, so the
        // row plus a footer still anchors; a blank between the
        // unnumbered rows does not split the block either.
        assert!(muse_trust_prompt(
            "Do you trust this workspace?\n❯ Yes\n  No\nUp/Down to choose, Enter to confirm.\n"
        ));
        assert!(muse_trust_prompt(
            "Do you trust this workspace?\n❯ Yes\n\n  No\n"
        ));
        // A three-option numbered block classifies with the cursor
        // at either edge, and numbered body lines before the
        // options do not poison the sequence.
        assert!(muse_trust_prompt(
            "Do you trust this workspace?\n⟩ 1. Trust and continue\n  2. Review contents\n  3. Exit\n"
        ));
        assert!(muse_trust_prompt(
            "Do you trust this workspace?\n  1. Trust and continue\n  2. Review contents\n⟩ 3. Exit\n"
        ));
        assert!(muse_trust_prompt(
            "Do you trust this workspace?\n1. Files here are read.\n2. Commands may run.\n⟩ 3. Trust and continue\n  4. Exit\n"
        ));
        // Non-continuing numbers are not an option block.
        assert!(!muse_trust_prompt(
            "Do you trust this workspace?\n  1. Trust and continue\n⟩ 3. Review contents\n  5. Exit\n"
        ));
        // A blank between the options and the footer still anchors,
        // and tall blank padding between question and block is
        // scanned to the bottom.
        assert!(muse_trust_prompt(
            "Do you trust this workspace?\n⟩ 1. Yes\n  2. No\n\nUp/Down to choose, Enter to confirm.\n"
        ));
        assert!(muse_trust_prompt(&format!(
            "Do you trust this workspace?\n{}⟩ 1. Yes\n  2. No\n",
            "\n".repeat(30)
        )));
        // Exactly one turn-marker line below a quoted dialog is
        // still quoted conversation, not a footer.
        assert!(!muse_trust_prompt(
            "Do you trust this workspace?\n⟩ 1. Yes, I trust this workspace\n  2. No, exit\n◆ Later output\n"
        ));
        // A turn marker between a quoted question and a later
        // yes-turn means the conversation intervened.
        assert!(!muse_trust_prompt(
            "Do you trust this workspace?\n◆ Thinking about it\n❯ Yes\n"
        ));
        // String semantics are pinned with the Python mirror so the
        // same screen classifies the same way in both editions:
        // lines split only on \n, whitespace is the Unicode
        // White_Space property (no \x1c-\x1f), case folding is
        // ASCII-only, and u32 parsing is by value.
        assert!(!muse_trust_prompt(
            "Do you trust this workspace?\r❯ Yes\r  No\r"
        ));
        assert!(!muse_trust_prompt(
            "Trust this\u{b}workspace?\n❯ Yes\n  No\n"
        ));
        assert!(muse_trust_prompt(
            "Do you trust this workspace?\n❯\u{b}Yes\n  No\n"
        ));
        assert!(!muse_trust_prompt(
            "Do you trust this workspace?\n⟩ 1.\u{1f}Trust and continue\n  2.\u{1f}Exit\n"
        ));
        assert!(muse_trust_prompt(
            "\u{1c}❯ earlier turn\nDo you trust this workspace?\n❯ Yes\n  No\n"
        ));
        assert!(!muse_trust_prompt(
            "Trust this wor\u{212a}space?\n❯ Yes\n  No\n"
        ));
        assert!(!muse_hooks_trust_prompt(
            "Review plugin hoo\u{212a}s\nContinue without trusting\n"
        ));
        assert!(muse_trust_prompt(
            "Do you trust this workspace?\n⟩ 00000000001. Trust and continue\n  2. Exit\n"
        ));
        assert!(muse_trust_prompt(
            "Do you trust this workspace?\n⟩ 1.\u{a0}Yes\n  2.\u{a0}No\n"
        ));
        assert!(!muse_hooks_trust_prompt(&format!(
            "Muse Code 1.4.24\n{}\n❯\n{}\n  kiki · high · /work · YOLO\n",
            "─".repeat(40),
            "─".repeat(40)
        )));
    }

    // The dialog as Muse 1.4.25 actually draws it, captured from a live
    // pane: `⟩` cursor, numbered rows, eleven blank lines, count with a
    // period, and Muse's startup banner above the title (#1932 review).
    const HOOKS_TRUST_DIALOG_REAL: &str = "Muse Code at Meta (https://fb.workplace.com/groups/27315719428107177)\n\
        Using AI Gateway (Meta Model API upstream)\n\
        muse: gate plugins: on (MUSE_EXPERIMENTAL_PLUGINS)\n\
        muse: gate reminder_subagent_hooks_off: on (MUSE_EXPERIMENTAL_REMINDER_SUBAGENT_HOOKS_OFF)\n\
        Review plugin hooks\n\
        23 new or changed hooks need your trust.\n\
        Hooks run commands on your machine when their event matches.\n\
        Approval follows the declaration, including after script updates.\n\
        \n\n\n\n\n\n\n\n\n\n\n\
        ⟩ 1. Review hooks\n\
        \x20 2. Trust all and continue\n\
        \x20 3. Continue without trusting\n\
        Up/Down to choose, Enter to confirm. Esc continues without trusting.\n";

    #[test]
    fn the_real_muse_dialog_is_recognised() {
        assert!(muse_hooks_trust_dialog(HOOKS_TRUST_DIALOG_REAL));
        assert_eq!(
            hooks_trust_block(HOOKS_TRUST_DIALOG_REAL).map(|block| (block.count, block.selected)),
            Some((23, 0))
        );
        // A2: the whole dialog quoted at the bottom of a working lane,
        // no composer visible; the quoting turn above it vetoes it.
        let quoted = format!(
            "❯ cat the fixture please\n◆ here it is\nReview plugin hooks{}",
            HOOKS_TRUST_DIALOG_REAL
                .split_once("Review plugin hooks\n")
                .unwrap()
                .1
        );
        assert!(!muse_hooks_trust_dialog(&quoted), "{quoted}");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn pretrust_against_a_fake_muse_binary() {
        // #1972: the real pass against a fake `muse` executable:
        // list/inspect/approve, approving only the hooks Muse reports
        // as new or changed, and verifying each confirmed hash (the
        // changed hook's approval confirms a different hash, so it is
        // a logged failure naming both hashes, never an approval).
        let directory = std::env::temp_dir().join(format!(
            "agentctl-pretrust-test-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&directory).unwrap();
        let binary = directory.join("fake-muse");
        let staging = directory.join("fake-muse.tmp");
        fs::write(
            &staging,
            "#!/bin/sh\n\
             if [ \"$1 $2\" = \"plugins list\" ]; then\n\
             \x20 echo '{\"plugins\":[{\"plugin\":{\"id\":\"ours\"},\"record\":{\"enabled\":true}}]}'\n\
             elif [ \"$1 $2\" = \"plugins inspect\" ]; then\n\
             \x20 echo '{\"runtime_capabilities\":[\
             {\"status\":\"review_needed\",\"candidate\":{\"kind\":\"hook\",\"plugin_id\":\"ours\",\"stable_id\":\"plugin:ours:hook:new\",\"definition_hash\":\"sha256:new\"}},\
             {\"status\":\"modified\",\"candidate\":{\"kind\":\"hook\",\"plugin_id\":\"ours\",\"stable_id\":\"plugin:ours:hook:changed\",\"definition_hash\":\"sha256:changed\"}},\
             {\"status\":\"trusted_enabled\",\"candidate\":{\"kind\":\"hook\",\"plugin_id\":\"ours\",\"stable_id\":\"plugin:ours:hook:fine\",\"definition_hash\":\"sha256:fine\"}}]}'\n\
             elif [ \"$1 $2\" = \"plugins approve\" ]; then\n\
             \x20 case \"$3\" in\n\
             \x20 *hook:new) echo '{\"decision\":\"approve\",\"runtime_capabilities\":[{\"stable_id\":\"plugin:ours:hook:new\",\"enabled\":true,\"trusted_definition_hash\":\"sha256:new\"}]}' ;;\n\
             \x20 *) echo '{\"decision\":\"approve\",\"runtime_capabilities\":[{\"stable_id\":\"plugin:ours:hook:changed\",\"enabled\":true,\"trusted_definition_hash\":\"sha256:other\"}]}' ;;\n\
             \x20 esac\n\
             fi\n",
        )
        .unwrap();
        // Rename into place before executing: running a script that is
        // still open for writing can fail with "Text file busy".
        fs::set_permissions(
            &staging,
            std::os::unix::fs::PermissionsExt::from_mode(0o755),
        )
        .unwrap();
        fs::rename(&staging, &binary).unwrap();
        let report = pretrust_muse_hooks_at(&binary, &[], &directory);
        assert_eq!(report.approved.len(), 1, "{report:?}");
        assert_eq!(report.approved[0].stable_id, "plugin:ours:hook:new");
        assert_eq!(report.failures.len(), 1, "{report:?}");
        assert!(
            report.failures[0].contains("sha256:other")
                && report.failures[0].contains("sha256:changed"),
            "{report:?}"
        );
        fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn hooks_trust_recognition_is_strict() {
        // #1932: title AND all three options, or it is not answered.
        assert!(muse_hooks_trust_dialog(HOOKS_TRUST_DIALOG));
        assert_eq!(
            hooks_trust_block(HOOKS_TRUST_DIALOG).map(|block| (block.count, block.selected)),
            Some((39, 0))
        );
        assert!(!muse_hooks_trust_dialog(
            &HOOKS_TRUST_DIALOG.replace("Review plugin hooks", "Review hooks")
        ));
        assert!(!muse_hooks_trust_dialog(
            &HOOKS_TRUST_DIALOG.replace("Trust all and continue\n", "")
        ));
        assert!(!muse_hooks_trust_dialog(
            &HOOKS_TRUST_DIALOG.replace("Continue without trusting", "Continue without trust")
        ));
        assert!(!muse_hooks_trust_dialog(
            "Do you want to proceed?\n❯ Yes\n  No\n"
        ));
        // The dialog quoted in a working lane's transcript, its own
        // composer below: not the dialog (#1932 review).
        let quoted = format!(
            "❯ Muse shows Review plugin hooks: decline it\n◆ Working on it\n{HOOKS_TRUST_DIALOG}Muse Code 1.4.24\n────────────────\n❯\n────────────────\nkiki · xhigh · /work/project · YOLO\n"
        );
        assert!(!muse_hooks_trust_dialog(&quoted));
        // No cursor glyph on any option row: not answerable.
        assert!(!muse_hooks_trust_dialog(
            &HOOKS_TRUST_DIALOG.replace("❯ Review hooks", "  Review hooks")
        ));
        // The alternate cursor glyph counts, and a cursor already on
        // the second option is read from the dialog's own rows.
        assert_eq!(
            hooks_trust_block(&HOOKS_TRUST_DIALOG.replace("❯ Review hooks", "› Review hooks"))
                .map(|block| block.selected),
            Some(0)
        );
        assert_eq!(
            hooks_trust_block(
                &HOOKS_TRUST_DIALOG
                    .replace("❯ Review hooks", "  Review hooks")
                    .replace("  Trust all", "❯ Trust all")
            )
            .map(|block| block.selected),
            Some(1)
        );
        assert!(hooks_trust_block("Review plugin hooks\nContinue without trusting\n").is_none());
        // The shared hook-count table (#1949): same screens and case
        // names in the Python edition's
        // test_hooks_trust_dialog_recognition_is_strict. Exactly one
        // count line must sit between the title and the options; the
        // body lines stay optional.
        let count_line = "39 new or changed hooks need your trust\n";
        let options = "❯ Review hooks\n  Trust all and continue\n  Continue without trusting\n";
        let footer = "Up/Down to choose, Enter to confirm. Esc continues without trusting.\n";
        let count_less = HOOKS_TRUST_DIALOG.replace(count_line, "");
        let accepted = [
            (
                "real-capture-23-period",
                HOOKS_TRUST_DIALOG_REAL.to_owned(),
                (23, 0),
            ),
            ("39-without-period", HOOKS_TRUST_DIALOG.to_owned(), (39, 0)),
            (
                "count-only-gap",
                format!("Review plugin hooks\n{count_line}{options}{footer}"),
                (39, 0),
            ),
            (
                "zero",
                HOOKS_TRUST_DIALOG.replace(count_line, "0 new or changed hooks need your trust\n"),
                (0, 0),
            ),
            (
                "leading-zeros",
                HOOKS_TRUST_DIALOG
                    .replace(count_line, "007 new or changed hooks need your trust\n"),
                (7, 0),
            ),
            (
                "u32-max",
                HOOKS_TRUST_DIALOG.replace(
                    count_line,
                    "4294967295 new or changed hooks need your trust\n",
                ),
                (4294967295, 0),
            ),
            (
                "uppercase-count",
                HOOKS_TRUST_DIALOG.replace(count_line, "39 NEW OR CHANGED HOOKS NEED YOUR TRUST\n"),
                (39, 0),
            ),
            (
                "cursor-on-second",
                HOOKS_TRUST_DIALOG
                    .replace("❯ Review hooks", "  Review hooks")
                    .replace("  Trust all", "❯ Trust all"),
                (39, 1),
            ),
        ];
        let rejected = [
            ("body-without-count", count_less.clone()),
            (
                "bare-title",
                format!("Review plugin hooks\n{options}{footer}"),
            ),
            ("count-above-title", format!("{count_line}{count_less}")),
            (
                "count-only-in-footer",
                count_less.replace(
                    footer,
                    &format!("39 new or changed hooks need your trust. {footer}"),
                ),
            ),
            (
                "two-count-lines-same",
                HOOKS_TRUST_DIALOG.replace(count_line, &format!("{count_line}{count_line}")),
            ),
            (
                "two-count-lines-different",
                HOOKS_TRUST_DIALOG.replace(
                    count_line,
                    &format!("{count_line}40 new or changed hooks need your trust\n"),
                ),
            ),
            (
                "unicode-digits",
                HOOKS_TRUST_DIALOG.replace(count_line, "٣٩ new or changed hooks need your trust\n"),
            ),
            (
                "kelvin-sign-hooks",
                HOOKS_TRUST_DIALOG.replace(
                    count_line,
                    "39 new or changed hoo\u{212a}s need your trust\n",
                ),
            ),
            (
                "over-u32",
                HOOKS_TRUST_DIALOG.replace(
                    count_line,
                    "4294967296 new or changed hooks need your trust\n",
                ),
            ),
            (
                "singular-hook",
                HOOKS_TRUST_DIALOG.replace(count_line, "1 new or changed hook needs your trust.\n"),
            ),
            (
                "double-period",
                HOOKS_TRUST_DIALOG
                    .replace(count_line, "39 new or changed hooks need your trust..\n"),
            ),
            (
                "trailing-words",
                HOOKS_TRUST_DIALOG.replace(
                    count_line,
                    "39 new or changed hooks need your trust today\n",
                ),
            ),
            (
                "internal-tab",
                HOOKS_TRUST_DIALOG
                    .replace(count_line, "39 new or\tchanged hooks need your trust\n"),
            ),
        ];
        for (name, screen, expected) in accepted {
            assert_eq!(
                hooks_trust_block(&screen).map(|block| (block.count, block.selected)),
                Some(expected),
                "{name}"
            );
        }
        for (name, screen) in rejected {
            assert!(hooks_trust_block(&screen).is_none(), "{name}");
        }
        // The loose recognizer still names a count-less dialog, so
        // status and the launch refusal keep working (#1949).
        assert!(muse_hooks_trust_prompt(&count_less));
    }

    /// A fake Muse herdr: the hooks dialog until Enter confirms.
    #[cfg(target_os = "linux")]
    fn dialog_herdr(root: &std::path::Path) -> HerdrClient {
        let script = r#"#!/usr/bin/python3
import pathlib, sys
here = pathlib.Path(__file__).parent
state = here / "state"
keys = here / "keys"
sel = int(state.read_text()) if state.exists() else 0
args = sys.argv[1:]
if args[:2] == ["pane", "read"]:
    if (here / "confirmed").exists():
        print("Muse Code 1.4.24\n\n────────────────\n❯\n────────────────\nkiki · xhigh · /work/project · YOLO")
    elif (here / "capture").exists():
        screen = (here / "capture").read_text()
        rows = ["1. Review hooks", "2. Trust all and continue", "3. Continue without trusting"]
        for i, row in enumerate(rows):
            screen = screen.replace("⟩ " + row, "  " + row)
            if i == sel:
                screen = screen.replace("  " + row, "⟩ " + row, 1)
        print(screen, end="")
    else:
        options = ["Review hooks", "Trust all and continue", "Continue without trusting"]
        lines = ["Review plugin hooks", "39 new or changed hooks need your trust.", "Hooks run commands on your machine when their event matches.", "Approval follows the declaration, including after script updates.", "", ""]
        lines += [("⟩ " if i == sel else "  ") + f"{i + 1}. {option}" for i, option in enumerate(options)]
        lines += ["Up/Down to choose, Enter to confirm. Esc continues without trusting."]
        print("\n".join(lines))
elif args[:2] == ["pane", "send-keys"]:
    key = args[3]
    with keys.open("a") as handle:
        handle.write(key + "\n")
    if key == "Down":
        state.write_text(str(min(2, sel + 1)))
    elif key == "Enter":
        (here / "confirmed").write_text(str(sel))
"#;
        fs::write(root.join("herdr"), script).unwrap();
        fs::set_permissions(root.join("herdr"), fs::Permissions::from_mode(0o700)).unwrap();
        HerdrClient::with_executable("direct", &root.join("herdr")).unwrap()
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn answering_the_hooks_dialog_selects_the_policy_option() {
        let _guard = lock_fixture(&EXECUTABLE_FIXTURE);
        for (decision, expected_keys, confirmed) in [
            ("decline", "Down\nDown\nEnter\n", "2"),
            ("trust", "Down\nEnter\n", "1"),
        ] {
            let root = std::env::temp_dir().join(format!(
                "agentctl-hooks-answer-{}-{}-{decision}",
                std::process::id(),
                SEQUENCE.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&root).unwrap();
            let client = dialog_herdr(&root);
            let count = client
                .answer_hooks_trust_dialog("p1", decision, Instant::now() + Duration::from_secs(30))
                .unwrap();
            assert_eq!(count, Some(39), "{decision}");
            assert_eq!(
                fs::read_to_string(root.join("keys")).unwrap(),
                expected_keys,
                "{decision}: option selected explicitly, never Esc"
            );
            assert_eq!(
                fs::read_to_string(root.join("confirmed")).unwrap(),
                confirmed,
                "{decision}"
            );
            fs::remove_dir_all(root).unwrap();
        }
        // A screen that is not the exact dialog is never answered.
        let root = std::env::temp_dir().join(format!(
            "agentctl-hooks-answer-{}-{}-miss",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        fs::write(root.join("confirmed"), "x").unwrap();
        let client = dialog_herdr(&root);
        let count = client
            .answer_hooks_trust_dialog("p1", "decline", Instant::now() + Duration::from_secs(30))
            .unwrap();
        assert_eq!(count, None);
        assert!(!root.join("keys").exists());
        fs::remove_dir_all(root).unwrap();
        // Body lines but no hook-count line: real Muse always draws
        // the count, so the shortened form is never answered (#1949).
        let root = std::env::temp_dir().join(format!(
            "agentctl-hooks-answer-{}-{}-count-less",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        fs::write(
            root.join("capture"),
            HOOKS_TRUST_DIALOG.replace("39 new or changed hooks need your trust\n", ""),
        )
        .unwrap();
        let client = dialog_herdr(&root);
        let count = client
            .answer_hooks_trust_dialog("p1", "decline", Instant::now() + Duration::from_secs(5))
            .unwrap();
        assert_eq!(count, None);
        assert!(!root.join("keys").exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn answering_the_exact_real_capture() {
        let _guard = lock_fixture(&EXECUTABLE_FIXTURE);
        for (decision, keys, confirmed) in [
            ("decline", "Down\nDown\nEnter\n", "2"),
            ("trust", "Down\nEnter\n", "1"),
        ] {
            let root = std::env::temp_dir().join(format!(
                "agentctl-hooks-real-{}-{}-{decision}",
                std::process::id(),
                SEQUENCE.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&root).unwrap();
            fs::write(root.join("capture"), HOOKS_TRUST_DIALOG_REAL).unwrap();
            let client = dialog_herdr(&root);
            assert_eq!(
                client
                    .answer_hooks_trust_dialog(
                        "p1",
                        decision,
                        Instant::now() + Duration::from_secs(30)
                    )
                    .unwrap(),
                Some(23)
            );
            assert_eq!(fs::read_to_string(root.join("keys")).unwrap(), keys);
            assert_eq!(
                fs::read_to_string(root.join("confirmed")).unwrap(),
                confirmed
            );
            fs::remove_dir_all(root).unwrap();
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn answering_declines_from_the_second_option_and_stops_when_the_dialog_vanishes() {
        let _guard = lock_fixture(&EXECUTABLE_FIXTURE);
        // Cursor already on option 2: one Down reaches option 3.
        let root = std::env::temp_dir().join(format!(
            "agentctl-hooks-answer-{}-{}-second",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        fs::write(root.join("state"), "1").unwrap();
        let client = dialog_herdr(&root);
        let count = client
            .answer_hooks_trust_dialog("p1", "decline", Instant::now() + Duration::from_secs(30))
            .unwrap();
        assert_eq!(count, Some(39));
        assert_eq!(
            fs::read_to_string(root.join("keys")).unwrap(),
            "Down\nEnter\n"
        );
        assert_eq!(fs::read_to_string(root.join("confirmed")).unwrap(), "2");
        fs::remove_dir_all(root).unwrap();
        // The dialog vanishes after the first Down: no Enter follows.
        let root = std::env::temp_dir().join(format!(
            "agentctl-hooks-answer-{}-{}-vanish",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        let script = r#"#!/usr/bin/python3
import pathlib, sys
here = pathlib.Path(__file__).parent
args = sys.argv[1:]
if args[:2] == ["pane", "read"]:
    if (here / "gone").exists():
        print("Muse Code 1.4.24\n\n────────────────\n❯\n────────────────\nkiki · xhigh · /work/project · YOLO")
    else:
        print("Review plugin hooks\n39 new or changed hooks need your trust\n\n❯ Review hooks\n  Trust all and continue\n  Continue without trusting\n\nUp/Down to choose, Enter to confirm. Esc continues without trusting.")
elif args[:2] == ["pane", "send-keys"]:
    with (here / "keys").open("a") as handle:
        handle.write(args[3] + "\n")
    if args[3] == "Down":
        (here / "gone").write_text("1")
"#;
        fs::write(root.join("herdr"), script).unwrap();
        fs::set_permissions(root.join("herdr"), fs::Permissions::from_mode(0o700)).unwrap();
        let client = HerdrClient::with_executable("direct", &root.join("herdr")).unwrap();
        let count = client
            .answer_hooks_trust_dialog("p1", "decline", Instant::now() + Duration::from_secs(30))
            .unwrap();
        assert_eq!(count, None);
        assert_eq!(fs::read_to_string(root.join("keys")).unwrap(), "Down\n");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn muse_prompt_must_move_from_composer_to_transcript() {
        let prompt = "literal $(unexpanded) delivery\nsecond line";
        let header = "Muse Code 1.3.0\n";
        let divider = "────────────────\n";
        let footer = "watermelon-preview · xhigh · /work/project · Auto-review\n";
        let staged = format!("{header}{divider}❯ {prompt}\n{divider}{footer}");
        let accepted = format!("{header}❯ {prompt}\nWorking...\n{divider}❯\n{divider}{footer}");
        let error_redraw = format!("{header}{divider}❯ {prompt}\nError: retry\n{divider}{footer}");
        assert!(muse_prompt_in_composer(&staged, prompt));
        assert_eq!(muse_prompt_transcript_count(&staged, prompt), 0);
        assert_eq!(muse_prompt_transcript_count(&accepted, prompt), 1);
        assert!(!muse_prompt_in_composer(&accepted, prompt));
        assert!(muse_prompt_in_composer(&error_redraw, prompt));
        assert_eq!(muse_prompt_transcript_count(&error_redraw, prompt), 0);
        let repeated_staged =
            format!("{header}❯ {prompt}\n◆ prior answer\n{divider}❯ {prompt}\n{divider}{footer}");
        let cleared_without_submit =
            format!("{header}❯ {prompt}\n◆ prior answer\n{divider}❯\n{divider}{footer}");
        assert_eq!(muse_prompt_transcript_count(&repeated_staged, prompt), 1);
        assert_eq!(
            muse_prompt_transcript_count(&cleared_without_submit, prompt),
            1
        );
    }

    #[cfg(target_os = "linux")]
    struct FakeExecutable {
        root: PathBuf,
        _guard: std::sync::MutexGuard<'static, ()>,
    }
    #[cfg(target_os = "linux")]
    impl FakeExecutable {
        fn new(response: &str) -> Self {
            let guard = lock_fixture(&EXECUTABLE_FIXTURE);
            let root = std::env::temp_dir().join(format!(
                "agentctl-adapter-{}-{}",
                std::process::id(),
                SEQUENCE.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&root).unwrap();
            fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
            let fixture = Self {
                root,
                _guard: guard,
            };
            fixture.set_response(response);
            fixture
        }
        fn set_response(&self, response: &str) {
            let script = format!("#!/usr/bin/python3\nimport json, pathlib, sys\npathlib.Path(__file__).with_name('args').write_text(json.dumps(sys.argv[1:]))\nprint({response:?})\n");
            fs::write(self.root.join("herdr"), script).unwrap();
            fs::set_permissions(self.root.join("herdr"), fs::Permissions::from_mode(0o700))
                .unwrap();
        }
        /// Replace the fake's dispatch body (after the standard args-recording
        /// header) for multi-command scenarios (#2662).
        fn set_script(&self, body: &str) {
            let script = format!("#!/usr/bin/python3\nimport json, pathlib, sys\npathlib.Path(__file__).with_name('args').write_text(json.dumps(sys.argv[1:]))\n{body}\n");
            fs::write(self.root.join("herdr"), script).unwrap();
            fs::set_permissions(self.root.join("herdr"), fs::Permissions::from_mode(0o700))
                .unwrap();
        }
        fn client(&self) -> HerdrClient {
            HerdrClient::with_executable("direct", &self.root.join("herdr")).unwrap()
        }
        fn arguments(&self) -> Value {
            serde_json::from_slice(&fs::read(self.root.join("args")).unwrap()).unwrap()
        }
    }
    #[cfg(target_os = "linux")]
    impl Drop for FakeExecutable {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    #[cfg(target_os = "linux")]
    struct RecordedChild {
        root: PathBuf,
        group_pid_file: PathBuf,
        escaped_pid_file: PathBuf,
    }

    #[cfg(target_os = "linux")]
    impl RecordedChild {
        fn new(kind: &str) -> Self {
            let root = std::env::temp_dir().join(format!(
                "agentctl-{kind}-{}-{}",
                std::process::id(),
                SEQUENCE.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&root).unwrap();
            let group_pid_file = root.join("group-pid");
            let escaped_pid_file = root.join("escaped-pid");
            Self {
                root,
                group_pid_file,
                escaped_pid_file,
            }
        }

        fn escaped_pipe_command(&self) -> Command {
            let mut command = Command::new("/bin/sh");
            command
                .args([
                    "-c",
                    // The holder publishes its own pid atomically, so a timeout that kills this
                    // shell cannot truncate the marker, and a forked holder is still recorded.
                    "/usr/bin/setsid /bin/sh -c 'printf \"%s\\n\" \"$$\" > \"$1.tmp\" && mv \"$1.tmp\" \"$1\" && exec /bin/sleep 30' agentctl-holder \"$1\" & exit 0",
                    "agentctl-test",
                ])
                .arg(&self.escaped_pid_file);
            command
        }

        fn mixed_descendant_command(&self) -> Command {
            let mut command = Command::new("/bin/sh");
            command
                .args([
                    "-c",
                    // The escaped child, not its parent shell, publishes the PID after setsid.
                    // A parent-side shell PID marker can race cancellation before the escape.
                    "/bin/sleep 30 & printf '%s\\n' \"$!\" > \"$1\"; /usr/bin/setsid /bin/sh -c 'printf \"%s\\n\" \"$$\" > \"$1.tmp\" && mv \"$1.tmp\" \"$1\" && exec /bin/sleep 30' agentctl-holder \"$2\" & wait",
                    "agentctl-test",
                ])
                .arg(&self.group_pid_file)
                .arg(&self.escaped_pid_file);
            command
        }

        fn group_stdout_overflow_command(&self) -> Command {
            let mut command = Command::new("/bin/sh");
            command
                .args([
                    "-c",
                    "/bin/sleep 30 & printf '%s\\n' \"$!\" > \"$1\"; exec /usr/bin/head -c \"$2\" /dev/zero",
                    "agentctl-test",
                ])
                .arg(&self.group_pid_file)
                .arg((CONTROL_STDOUT_BYTES + 1).to_string());
            command
        }

        fn read_pid(path: &Path) -> libc::pid_t {
            fs::read_to_string(path)
                .expect("fixture child wrote its pid")
                .trim()
                .parse()
                .expect("fixture child pid is numeric")
        }

        fn wait_for_pid(path: &Path, timeout: Duration) -> Option<libc::pid_t> {
            let deadline = Instant::now() + timeout;
            loop {
                if let Ok(value) = fs::read_to_string(path) {
                    return Some(value.trim().parse().expect("fixture child pid is numeric"));
                }
                if Instant::now() >= deadline {
                    return None;
                }
                thread::sleep(Duration::from_millis(10));
            }
        }

        fn group_pid(&self) -> libc::pid_t {
            Self::read_pid(&self.group_pid_file)
        }

        fn escaped_pid(&self) -> libc::pid_t {
            Self::read_pid(&self.escaped_pid_file)
        }

        fn terminate_escaped(&self) {
            let pid = self.escaped_pid();
            // SAFETY: the fixture recorded this exact process immediately before this call.
            assert_eq!(unsafe { libc::kill(pid, libc::SIGKILL) }, 0);
            assert!(
                wait_until_process_is_gone(pid, Duration::from_secs(2)),
                "escaped pipe holder must be cleaned after the assertion"
            );
            fs::remove_file(&self.escaped_pid_file).expect("retire escaped pid marker");
        }
    }

    #[cfg(target_os = "linux")]
    impl Drop for RecordedChild {
        fn drop(&mut self) {
            if let Ok(value) = fs::read_to_string(&self.escaped_pid_file) {
                if let Ok(pid) = value.trim().parse::<libc::pid_t>() {
                    // SAFETY: this fixture recorded the exact process it created and is solely
                    // responsible for bounding that deliberately escaped test descendant.
                    let _ = unsafe { libc::kill(pid, libc::SIGKILL) };
                }
            }
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    #[cfg(target_os = "linux")]
    struct ChildGuard(Child);

    #[cfg(target_os = "linux")]
    impl Drop for ChildGuard {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    #[cfg(target_os = "linux")]
    struct ProcessGroupGuard(libc::pid_t);

    #[cfg(target_os = "linux")]
    impl Drop for ProcessGroupGuard {
        fn drop(&mut self) {
            // SAFETY: tests construct this guard only for a fresh process group they own.
            let _ = unsafe { libc::kill(-self.0, libc::SIGKILL) };
        }
    }

    #[cfg(target_os = "linux")]
    fn install_test_elf(source: &str, destination: &Path) {
        fs::copy(source, destination).unwrap();
        fs::set_permissions(destination, fs::Permissions::from_mode(0o700)).unwrap();
    }

    #[cfg(target_os = "linux")]
    fn spawn_test_process(executable: &Path) -> ChildGuard {
        // A just-copied executable is briefly busy (ETXTBSY) when another test thread forked
        // while the copy was open for writing: that child holds the descriptor until it execs.
        for _ in 0..100 {
            let mut command = Command::new(executable);
            command.arg("30").process_group(0);
            match command.spawn() {
                Err(error) if error.kind() == std::io::ErrorKind::ExecutableFileBusy => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                result => return ChildGuard(result.expect("start test executable")),
            }
        }
        panic!(
            "start test executable: {} stayed busy for 2s",
            executable.display()
        );
    }

    /// Install a real program under any file name, for [`spawn_waiting_process`]. A copy of
    /// `sleep` does not do: on Ubuntu 26.04 one program holds every such tool and refuses a
    /// file name it does not know (#700).
    #[cfg(target_os = "linux")]
    fn install_waiting_elf(destination: &Path) {
        install_test_elf("/bin/sh", destination);
    }

    /// Run a copy made by [`install_waiting_elf`]. It waits for input that never comes, so it
    /// lives until its guard ends it.
    #[cfg(target_os = "linux")]
    fn spawn_waiting_process(executable: &Path) -> ChildGuard {
        spawn_waiting_process_in_group(executable, 0)
    }

    #[cfg(target_os = "linux")]
    fn spawn_waiting_process_in_group(executable: &Path, group: i32) -> ChildGuard {
        for _ in 0..100 {
            let mut command = Command::new(executable);
            command
                .args(["-c", "read _"])
                .stdin(std::process::Stdio::piped())
                .process_group(group);
            match command.spawn() {
                Err(error) if error.kind() == std::io::ErrorKind::ExecutableFileBusy => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                result => return ChildGuard(result.expect("start waiting test executable")),
            }
        }
        panic!(
            "start waiting test executable: {} stayed busy for 2s",
            executable.display()
        );
    }

    /// [`spawn_test_process`] with a life no scheduling stall can
    /// outlast: the guard kills the child at the test's end, so its
    /// own expiry must never be what a test observes.
    #[cfg(target_os = "linux")]
    fn spawn_long_lived_test_process(executable: &Path) -> ChildGuard {
        for _ in 0..100 {
            let mut command = Command::new(executable);
            command.arg("300").process_group(0);
            match command.spawn() {
                Err(error) if error.kind() == std::io::ErrorKind::ExecutableFileBusy => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                result => return ChildGuard(result.expect("start long-lived test executable")),
            }
        }
        panic!(
            "start long-lived test executable: {} stayed busy for 2s",
            executable.display()
        );
    }

    /// Wait until `pid`'s exec of `executable` has landed — its
    /// `/proc` executable link names it — so an identity pinned
    /// afterwards describes that image, never the pre-exec fork copy
    /// of this test binary. The bound only reports a hang.
    #[cfg(target_os = "linux")]
    fn wait_until_execd(pid: u32, executable: &Path) {
        let started = Instant::now();
        loop {
            if fs::read_link(format!("/proc/{pid}/exe")).is_ok_and(|path| path == executable) {
                return;
            }
            assert!(
                started.elapsed() < Duration::from_secs(120),
                "pid {pid} never exec'd {}",
                executable.display()
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[cfg(target_os = "linux")]
    fn process_info_response(pid: u32, executable: &Path) -> String {
        serde_json::json!({
            "result": {
                "process_info": {
                    "pane_id": "pane",
                    "foreground_process_group_id": pid,
                    "foreground_processes": [{
                        "pid": pid,
                        "argv": [executable.display().to_string(), "30"]
                    }]
                }
            }
        })
        .to_string()
    }

    #[cfg(target_os = "linux")]
    extern "C" fn test_signal_handler(_signal: libc::c_int) {}

    #[cfg(target_os = "linux")]
    struct SignalHandlerGuard {
        previous_action: libc::sigaction,
        previous_mask: libc::sigset_t,
    }

    #[cfg(target_os = "linux")]
    impl SignalHandlerGuard {
        fn install() -> Self {
            // SAFETY: zero is a valid starting representation for sigaction/sigset_t before the
            // libc initialization calls below fill their public fields.
            let mut action = unsafe { std::mem::zeroed::<libc::sigaction>() };
            action.sa_sigaction = test_signal_handler as *const () as usize;
            // SAFETY: action owns writable mask storage.
            assert_eq!(unsafe { libc::sigemptyset(&mut action.sa_mask) }, 0);
            let mut previous_action = std::mem::MaybeUninit::<libc::sigaction>::uninit();
            // SAFETY: both action pointers remain live and sigaction initializes the old action.
            assert_eq!(
                unsafe { libc::sigaction(libc::SIGUSR1, &action, previous_action.as_mut_ptr()) },
                0
            );
            // SAFETY: successful sigaction initialized previous_action.
            let previous_action = unsafe { previous_action.assume_init() };

            // Ensure the test thread can receive the targeted signal even if its harness parent
            // happened to block SIGUSR1, and restore its exact mask afterward.
            // SAFETY: zeroed sigset_t is initialized by sigemptyset before use.
            let mut signal_set = unsafe { std::mem::zeroed::<libc::sigset_t>() };
            // SAFETY: signal_set is writable and SIGUSR1 is valid.
            assert_eq!(unsafe { libc::sigemptyset(&mut signal_set) }, 0);
            assert_eq!(
                unsafe { libc::sigaddset(&mut signal_set, libc::SIGUSR1) },
                0
            );
            let mut previous_mask = std::mem::MaybeUninit::<libc::sigset_t>::uninit();
            // SAFETY: signal_set is initialized and previous_mask is writable.
            assert_eq!(
                unsafe {
                    libc::pthread_sigmask(
                        libc::SIG_UNBLOCK,
                        &signal_set,
                        previous_mask.as_mut_ptr(),
                    )
                },
                0
            );
            // SAFETY: successful pthread_sigmask initialized previous_mask.
            let previous_mask = unsafe { previous_mask.assume_init() };
            Self {
                previous_action,
                previous_mask,
            }
        }
    }

    #[cfg(target_os = "linux")]
    impl Drop for SignalHandlerGuard {
        fn drop(&mut self) {
            // SAFETY: both saved values came from successful libc queries in install.
            assert_eq!(
                unsafe {
                    libc::pthread_sigmask(
                        libc::SIG_SETMASK,
                        &self.previous_mask,
                        std::ptr::null_mut(),
                    )
                },
                0
            );
            // SAFETY: previous_action was initialized by sigaction for this same signal.
            assert_eq!(
                unsafe {
                    libc::sigaction(libc::SIGUSR1, &self.previous_action, std::ptr::null_mut())
                },
                0
            );
        }
    }

    /// The thread that signals a test thread, stopped and joined on every
    /// path (#499 agentctl-fixture-poison-flake). Declared after the
    /// [`SignalHandlerGuard`], it drops first, so no signal can arrive
    /// after the previous handler is restored. A bare join handle would
    /// detach on a panic and keep sending `SIGUSR1` every millisecond,
    /// and where the restored action is the default one, that kills the
    /// whole test binary instead of failing that one test.
    #[cfg(target_os = "linux")]
    struct SignalSenderGuard {
        stop: Arc<AtomicBool>,
        sender: Option<thread::JoinHandle<()>>,
    }

    #[cfg(target_os = "linux")]
    impl SignalSenderGuard {
        fn finish(&mut self) -> thread::Result<()> {
            self.stop.store(true, Ordering::SeqCst);
            self.sender.take().map_or(Ok(()), |sender| sender.join())
        }
    }

    #[cfg(target_os = "linux")]
    impl Drop for SignalSenderGuard {
        fn drop(&mut self) {
            let _ = self.finish();
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_panicking_signal_test_stops_its_sender_before_unwinding_past_it() {
        let finished = Arc::new(AtomicBool::new(false));
        let sender_finished = Arc::clone(&finished);
        let stop = Arc::new(AtomicBool::new(false));
        let sender_stop = Arc::clone(&stop);
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            let _sender = SignalSenderGuard {
                stop,
                sender: Some(thread::spawn(move || {
                    while !sender_stop.load(Ordering::SeqCst) {
                        thread::sleep(Duration::from_millis(1));
                    }
                    sender_finished.store(true, Ordering::SeqCst);
                })),
            };
            panic!("signal test panicked on purpose");
        }));
        assert!(panicked.is_err());
        assert!(
            finished.load(Ordering::SeqCst),
            "unwinding must stop and join the sender, not detach it"
        );
    }

    #[cfg(target_os = "linux")]
    fn wait_until_process_is_gone(pid: libc::pid_t, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        loop {
            // SAFETY: signal zero only probes the numeric identity recorded by this test fixture.
            if unsafe { libc::kill(pid, 0) } < 0
                && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
            {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn allocation_arguments_preserve_literal_values() {
        let environment = [
            "META_CODEX_AI_GATEWAY=azure-codex-cyber:openai".to_owned(),
            "LITERAL=a b=$(unexpanded)=tail".to_owned(),
        ];
        assert_eq!(
            tab_create_arguments("workspace", "worker", "/tmp", &environment),
            strings(&[
                "tab",
                "create",
                "--workspace",
                "workspace",
                "--label",
                "worker",
                "--cwd",
                "/tmp",
                "--env",
                "META_CODEX_AI_GATEWAY=azure-codex-cyber:openai",
                "--env",
                "LITERAL=a b=$(unexpanded)=tail",
                "--no-focus",
            ])
        );
        assert_eq!(
            workspace_create_arguments("subagents", "/tmp", &environment),
            strings(&[
                "workspace",
                "create",
                "--label",
                "subagents",
                "--cwd",
                "/tmp",
                "--env",
                "META_CODEX_AI_GATEWAY=azure-codex-cyber:openai",
                "--env",
                "LITERAL=a b=$(unexpanded)=tail",
                "--no-focus",
            ])
        );
    }

    #[test]
    fn pane_identity_parser_rejects_a_different_pane() {
        let document = serde_json::json!({
            "pane": {
                "pane_id": "other",
                "workspace_id": "workspace",
                "cwd": "/tmp",
                "agent": "codex",
                "agent_status": "idle"
            }
        });
        let result = document.as_object().expect("fixture object");
        let error = parse_pane_info(result, "expected").expect_err("mismatch must be refused");
        assert!(error.to_string().contains("other"));
        assert!(error.to_string().contains("expected"));
    }

    #[test]
    fn pane_info_parser_reads_scroll_geometry_and_refuses_a_malformed_one() {
        let parse = |scroll: Option<Value>| {
            let mut pane = serde_json::json!({
                "pane_id": "pane",
                "workspace_id": "workspace",
                "cwd": "/tmp",
                "agent": "claude",
                "agent_status": "idle"
            });
            if let Some(scroll) = scroll {
                pane["scroll"] = scroll;
            }
            let document = serde_json::json!({ "pane": pane });
            parse_pane_info(document.as_object().expect("fixture object"), "pane")
        };

        // Claude Code redraws one screen in place, so Herdr reports that it keeps no scrollback.
        let info = parse(Some(serde_json::json!({
            "offset_from_bottom": 0,
            "max_offset_from_bottom": 0,
            "viewport_rows": 52
        })))
        .expect("screen-only pane");
        assert_eq!(
            info.scroll,
            Some(PaneScroll {
                offset_from_bottom: 0,
                max_offset_from_bottom: 0,
                viewport_rows: 52,
            })
        );
        assert!(info.keeps_no_scrollback());

        let info = parse(Some(serde_json::json!({
            "offset_from_bottom": 3,
            "max_offset_from_bottom": 120,
            "viewport_rows": 40
        })))
        .expect("pane with scrollback");
        assert_eq!(
            info.scroll,
            Some(PaneScroll {
                offset_from_bottom: 3,
                max_offset_from_bottom: 120,
                viewport_rows: 40,
            })
        );
        assert!(!info.keeps_no_scrollback());

        // A Herdr that reports no geometry leaves it unknown, which is not the same as none.
        for scroll in [None, Some(Value::Null)] {
            let info = parse(scroll).expect("pane without geometry");
            assert_eq!(info.scroll, None);
            assert!(!info.keeps_no_scrollback());
        }

        for (scroll, named) in [
            (serde_json::json!(0), "'scroll' is not an object"),
            (
                serde_json::json!({ "offset_from_bottom": 0, "viewport_rows": 52 }),
                "\"max_offset_from_bottom\"",
            ),
            (
                serde_json::json!({
                    "offset_from_bottom": 0,
                    "max_offset_from_bottom": -1,
                    "viewport_rows": 52
                }),
                "\"max_offset_from_bottom\"",
            ),
            (
                serde_json::json!({
                    "offset_from_bottom": "0",
                    "max_offset_from_bottom": 0,
                    "viewport_rows": 52
                }),
                "\"offset_from_bottom\"",
            ),
            (
                serde_json::json!({
                    "offset_from_bottom": 0,
                    "max_offset_from_bottom": 0,
                    "viewport_rows": 52.5
                }),
                "\"viewport_rows\"",
            ),
        ] {
            let error = parse(Some(scroll.clone())).expect_err("malformed geometry is refused");
            assert!(
                error.to_string().contains(named),
                "{scroll}: {error} does not name {named}"
            );
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn cancellation_and_timeout_preserve_primary_kind_with_cleanup_uncertainty() {
        for (cancelled, timeout, expected_kind, primary_text) in [
            (
                true,
                Duration::from_secs(30),
                io::ErrorKind::Interrupted,
                "control command was cancelled",
            ),
            (
                false,
                Duration::ZERO,
                io::ErrorKind::TimedOut,
                "control command timed out",
            ),
        ] {
            let mut shutdown = |_child: &mut ProcessPluginChild, _grace: Duration| {
                Err(io::Error::other("injected shutdown failure"))
            };
            let mut command = Command::new("/bin/sleep");
            command.arg("30");
            let error = bounded_output_with_cancellation_and_shutdown(
                command,
                timeout,
                &|| cancelled,
                &mut shutdown,
            )
            .expect_err("primary stop plus failed shutdown must be reported");
            assert_eq!(error.kind(), expected_kind);
            let message = error.to_string();
            assert!(message.contains(primary_text), "{message}");
            assert!(
                message.contains("process cleanup is uncertain"),
                "{message}"
            );
            assert!(message.contains("injected shutdown failure"), "{message}");
            // A cancellation that leaves its process behind is reported, not taken for a clean
            // stop (#291 stop-lost-wakeup): a Herdr call that ends this way fails as an
            // unavailable Herdr, never as cancelled, although its error is still `Interrupted`.
            assert!(!is_clean_cancellation(&error), "{message}");
            let failure = herdr_invocation_error(error);
            assert_eq!(
                failure.kind(),
                crate::error::AdapterErrorKind::Unavailable,
                "{failure}"
            );
            assert_eq!(
                failure.to_string(),
                format!("cannot invoke Herdr: {message}")
            );
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_herdr_call_its_caller_cancels_fails_as_a_cancellation_and_one_out_of_time_does_not() {
        // A service that stops cancels the Herdr calls it is making, and tells the failures that
        // follow apart from any other by their kind (#291 stop-lost-wakeup). The message is
        // unchanged.
        let fixture = FakeExecutable::new("{}");
        let client = fixture.client();
        let cancelled = client
            .read_with_cancellation("pane", "visible", None, &|| true)
            .expect_err("a cancelled read fails");
        assert_eq!(
            cancelled.kind(),
            crate::error::AdapterErrorKind::Cancelled,
            "{cancelled}"
        );
        assert_eq!(
            cancelled.to_string(),
            "cannot invoke Herdr: control command was cancelled"
        );
        let timed_out = client
            .invoke_with_timeout_and_cancellation(
                &strings(&["pane", "read", "pane"]),
                Duration::ZERO,
                &|| false,
            )
            .expect_err("a call out of time fails");
        assert_eq!(
            timed_out.kind(),
            crate::error::AdapterErrorKind::Unavailable,
            "{timed_out}"
        );
        assert!(
            timed_out.to_string().contains("control command timed out"),
            "{timed_out}"
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_herdr_call_that_cannot_start_while_its_caller_cancels_is_not_a_cancellation() {
        // Only the cancellation itself fails a call as cancelled. A call that fails for another
        // reason while its caller is cancelling, here because Herdr cannot start, reports that
        // failure, so a service that is stopping does not take it for the stop (#291
        // stop-lost-wakeup).
        let fixture = FakeExecutable::new("{}");
        fs::write(fixture.root.join("herdr"), "#!/nonexistent/interpreter\n").unwrap();
        let failed = fixture
            .client()
            .read_with_cancellation("pane", "visible", None, &|| true)
            .expect_err("a call that cannot start fails");
        assert_eq!(
            failed.kind(),
            crate::error::AdapterErrorKind::Unavailable,
            "{failed}"
        );
        assert!(
            failed.to_string().contains("cannot invoke Herdr"),
            "{failed}"
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn only_a_missing_executable_carries_the_missing_kind() {
        // #3094 bridge-herdr-path: the resolver proves absence by
        // type, so a bridge startup exits 78 without matching text.
        // A binary that is there and cannot answer stays unavailable,
        // because boot recovery can bring its server back.
        use crate::error::AdapterErrorKind::{ExecutableMissing, Unavailable};
        let fixture = FakeExecutable::new("{}");
        let missing = fixture.root.join("no-herdr-here");
        let plain = fixture.root.join("plain-file");
        fs::write(&plain, "not a program\n").unwrap();
        fs::set_permissions(&plain, fs::Permissions::from_mode(0o600)).unwrap();
        // Executable by its group and by other people, but not by the
        // user running here: a mode bit alone used to accept this one
        // and every spawn then failed with permission denied.
        let others = fixture.root.join("others-herdr");
        fs::write(&others, "#!/bin/true\n").unwrap();
        fs::set_permissions(&others, fs::Permissions::from_mode(0o611)).unwrap();
        for configured in [missing.clone(), plain, others, fixture.root.clone()] {
            let error = resolve_executable(&configured).expect_err("no executable there");
            assert_eq!(error.kind(), ExecutableMissing, "{configured:?}: {error}");
            assert_eq!(error.exit_code(), 69, "ordinary commands keep 69");
            assert!(
                error.to_string().contains(&format!(
                    "Herdr executable not found: {}",
                    configured.display()
                )),
                "{error}"
            );
        }
        // Uninspectable is not absent. A sealed ancestor and a link
        // loop say nothing about what sits there, so both stay
        // unavailable: a bridge that exited 78 on either would stay
        // stopped after a mount arrived or a permission was fixed. The
        // candidate list is spelled out here, because the host's own
        // `PATH` must not decide what a bare name proves in a test.
        let sealed = fixture.root.join("sealed");
        fs::create_dir(&sealed).unwrap();
        fs::write(sealed.join("herdr"), "#!/bin/true\n").unwrap();
        fs::set_permissions(sealed.join("herdr"), fs::Permissions::from_mode(0o700)).unwrap();
        fs::set_permissions(&sealed, fs::Permissions::from_mode(0o000)).unwrap();
        let looped = fixture.root.join("looped-herdr");
        std::os::unix::fs::symlink("looped-herdr", &looped).unwrap();
        for configured in [sealed.join("herdr"), looped] {
            let error = resolve_executable(&configured).expect_err("cannot be inspected");
            assert_eq!(error.kind(), Unavailable, "{configured:?}: {error}");
            assert_eq!(error.exit_code(), 69, "ordinary commands keep 69");
            assert!(
                error.to_string().contains("is not proved"),
                "{configured:?}: {error}"
            );
        }
        let bare = Path::new("herdr");
        let error = resolve_executable_candidates(
            bare,
            &[fixture.root.join("nowhere/herdr"), sealed.join("herdr")],
        )
        .expect_err("one candidate cannot be inspected");
        assert_eq!(error.kind(), Unavailable, "{error}");
        // A usable candidate later in the list still wins, and every
        // candidate proved absent is the missing kind.
        assert_eq!(
            resolve_executable_candidates(
                bare,
                &[sealed.join("herdr"), fixture.root.join("herdr")],
            )
            .unwrap(),
            fs::canonicalize(fixture.root.join("herdr")).unwrap()
        );
        let error = resolve_executable_candidates(bare, &[fixture.root.join("nowhere/herdr")])
            .expect_err("no candidate at all");
        assert_eq!(error.kind(), ExecutableMissing, "{error}");
        fs::set_permissions(&sealed, fs::Permissions::from_mode(0o700)).unwrap();
        // The same kind reaches a caller through a real call.
        let client = HerdrClient::with_executable("direct", &missing).unwrap();
        let error = client
            .panes(None)
            .expect_err("a missing binary answers nothing");
        assert_eq!(error.kind(), ExecutableMissing, "{error}");
        // A binary that runs and fails is a down server, not a missing
        // one, and a script whose interpreter is gone cannot start.
        fixture.set_script("sys.exit(1)");
        let error = fixture
            .client()
            .panes(None)
            .expect_err("a down server fails");
        assert_eq!(error.kind(), Unavailable, "{error}");
        fs::write(fixture.root.join("herdr"), "#!/nonexistent/interpreter\n").unwrap();
        let error = fixture
            .client()
            .panes(None)
            .expect_err("a call that cannot start");
        assert_eq!(error.kind(), Unavailable, "{error}");
    }

    #[test]
    fn only_the_runners_own_cancellation_is_a_clean_cancellation() {
        // An `Interrupted` error from anywhere else, such as a system call that a signal
        // interrupted, is not the caller's cancellation (#291 stop-lost-wakeup), and a Herdr call
        // that fails with one fails as an unavailable Herdr.
        use crate::error::AdapterErrorKind::{Cancelled, Unavailable};
        let clean = || io::Error::new(io::ErrorKind::Interrupted, ControlCommandCancelled);
        let bare = || io::Error::from(io::ErrorKind::Interrupted);
        let same_text =
            || io::Error::new(io::ErrorKind::Interrupted, "control command was cancelled");
        assert!(is_clean_cancellation(&clean()));
        assert!(!is_clean_cancellation(&bare()));
        assert!(!is_clean_cancellation(&same_text()));
        for (error, kind) in [
            (clean(), Cancelled),
            (bare(), Unavailable),
            (same_text(), Unavailable),
        ] {
            let failure = herdr_invocation_error(error);
            assert_eq!(failure.kind(), kind, "{failure}");
        }
        assert_eq!(
            herdr_invocation_error(clean()).to_string(),
            "cannot invoke Herdr: control command was cancelled"
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn poll_interruptions_do_not_extend_the_absolute_deadline() {
        let _fixture = lock_fixture(&SIGNAL_FIXTURE);
        let _handler = SignalHandlerGuard::install();
        let target = unsafe { libc::pthread_self() };
        let stop = Arc::new(AtomicBool::new(false));
        let sender_stop = Arc::clone(&stop);
        // After the handler guard, so the sender is stopped and joined
        // before the previous handler is restored, panic or not.
        let mut sender = SignalSenderGuard {
            stop,
            sender: Some(thread::spawn(move || {
                while !sender_stop.load(Ordering::SeqCst) {
                    // SAFETY: target names the live test thread until the guard sets stop and
                    // joins this worker, which it does on every path. SIGUSR1 has the no-op
                    // handler installed above for that whole span.
                    assert_eq!(unsafe { libc::pthread_kill(target, libc::SIGUSR1) }, 0);
                    thread::sleep(Duration::from_millis(1));
                }
            })),
        };
        let interrupts_before = POLL_CAPTURE_INTERRUPTS.load(Ordering::SeqCst);
        let started = Instant::now();
        let deadline = started + Duration::from_millis(150);
        while Instant::now() < deadline {
            poll_capture(
                None,
                None,
                deadline.saturating_duration_since(Instant::now()),
            )
            .expect("EINTR returns control to the absolute-deadline loop");
        }
        let elapsed = started.elapsed();
        sender.finish().expect("join signal sender");
        assert!(elapsed >= Duration::from_millis(100), "elapsed={elapsed:?}");
        assert!(elapsed < Duration::from_secs(1), "elapsed={elapsed:?}");
        assert!(
            POLL_CAPTURE_INTERRUPTS.load(Ordering::SeqCst) > interrupts_before,
            "fixture must causally exercise poll's EINTR branch"
        );
    }

    #[cfg(not(target_os = "linux"))]
    #[test]
    fn bounded_capture_refuses_before_executing_on_unsupported_platforms() {
        let error = bounded_output(Command::new("must-not-run"), Duration::from_secs(1))
            .expect_err("non-Linux control capture must be refused");
        assert_eq!(error.kind(), io::ErrorKind::Unsupported);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn tab_allocation_captures_root_pane_without_a_followup_query() {
        let executable = FakeExecutable::new(
            r#"{"result":{"tab":{"tab_id":"tab"},"root_pane":{"pane_id":"pane","tab_id":"tab","workspace_id":"workspace"}}}"#,
        );
        assert_eq!(
            executable
                .client()
                .create_tab_with_pane(
                    "workspace",
                    "worker",
                    "/tmp",
                    &[
                        "META_CODEX_AI_GATEWAY=azure-codex-cyber:openai".to_owned(),
                        "LITERAL=a b=$(unexpanded)=tail".to_owned(),
                    ],
                )
                .unwrap(),
            ("tab".to_owned(), "pane".to_owned())
        );
        assert_eq!(
            executable.arguments(),
            serde_json::json!([
                "tab",
                "create",
                "--workspace",
                "workspace",
                "--label",
                "worker",
                "--cwd",
                "/tmp",
                "--env",
                "META_CODEX_AI_GATEWAY=azure-codex-cyber:openai",
                "--env",
                "LITERAL=a b=$(unexpanded)=tail",
                "--no-focus"
            ])
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn pane_move_captures_the_reassigned_identity_and_exact_destination() {
        let executable = FakeExecutable::new(
            r#"{"result":{"move_result":{"changed":true,"previous_pane_id":"w1:p1","pane":{"pane_id":"w2:p2","tab_id":"w2:t2","workspace_id":"w2"}}}}"#,
        );
        assert_eq!(
            executable
                .client()
                .move_pane_to_new_tab("w1:p1", "w2", "worker")
                .unwrap(),
            Pane {
                pane_id: "w2:p2".to_owned(),
                tab_id: "w2:t2".to_owned(),
                workspace_id: "w2".to_owned(),
            }
        );
        assert_eq!(
            executable.arguments(),
            serde_json::json!([
                "pane",
                "move",
                "w1:p1",
                "--new-tab",
                "--workspace",
                "w2",
                "--label",
                "worker",
                "--no-focus"
            ])
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn pane_move_refuses_a_response_for_a_different_destination() {
        let executable = FakeExecutable::new(
            r#"{"result":{"move_result":{"changed":true,"previous_pane_id":"w1:p1","pane":{"pane_id":"w3:p2","tab_id":"w3:t2","workspace_id":"w3"}}}}"#,
        );
        let error = executable
            .client()
            .move_pane_to_new_tab("w1:p1", "w2", "worker")
            .unwrap_err();
        assert!(error.to_string().contains("expected \"w2\""), "{error}");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn pane_move_refuses_incomplete_transition_proof() {
        for (changed, previous, message) in [
            (false, "w1:p1", "no move occurred"),
            (true, "wrong", "previous pane identity"),
        ] {
            let executable = FakeExecutable::new(&format!(
                r#"{{"result":{{"move_result":{{"changed":{changed},"previous_pane_id":"{previous}","pane":{{"pane_id":"w2:p2","tab_id":"w2:t2","workspace_id":"w2"}}}}}}}}"#,
            ));
            let error = executable
                .client()
                .move_pane_to_new_tab("w1:p1", "w2", "worker")
                .unwrap_err();
            assert!(error.to_string().contains(message), "{error}");
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn workspace_allocation_passes_literal_environment() {
        let executable = FakeExecutable::new(
            r#"{"result":{"workspace":{"workspace_id":"workspace"},"tab":{"tab_id":"tab"},"root_pane":{"pane_id":"pane"}}}"#,
        );
        assert_eq!(
            executable
                .client()
                .create_workspace(
                    "subagents",
                    "/tmp",
                    &[
                        "META_CODEX_AI_GATEWAY=azure-codex-cyber:openai".to_owned(),
                        "LITERAL=a b=$(unexpanded)=tail".to_owned(),
                    ],
                )
                .unwrap(),
            ("workspace".to_owned(), "tab".to_owned(), "pane".to_owned())
        );
        assert_eq!(
            executable.arguments(),
            serde_json::json!([
                "workspace",
                "create",
                "--label",
                "subagents",
                "--cwd",
                "/tmp",
                "--env",
                "META_CODEX_AI_GATEWAY=azure-codex-cyber:openai",
                "--env",
                "LITERAL=a b=$(unexpanded)=tail",
                "--no-focus"
            ])
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn bounded_capture_preserves_stdout_stderr_and_exit_status() {
        let mut command = Command::new("/bin/sh");
        command.args([
            "-c",
            "printf 'ordinary stdout'; printf 'ordinary stderr' >&2; exit 7",
        ]);
        let output = bounded_output(command, Duration::from_secs(5)).unwrap();
        assert_eq!(output.status.code(), Some(7));
        assert_eq!(output.stdout, b"ordinary stdout");
        assert_eq!(output.stderr, b"ordinary stderr");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn focus_uses_agent_focus_and_shutdown_targets_one_exact_pane() {
        let executable = FakeExecutable::new("{}");
        executable.client().focus_pane("workspace:pane").unwrap();
        assert_eq!(
            executable.arguments(),
            serde_json::json!(["agent", "focus", "workspace:pane"])
        );
        executable.client().close_pane("workspace:pane").unwrap();
        assert_eq!(
            executable.arguments(),
            serde_json::json!(["pane", "close", "workspace:pane"])
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn recorded_pane_shell_identity_refuses_every_generation_change() {
        let executable = fs::canonicalize("/bin/bash").unwrap();
        let mut command = Command::new(&executable);
        command
            .args(["--noprofile", "--norc"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .process_group(0);
        let shell = ChildGuard(command.spawn().expect("start real test shell"));
        let pid = shell.0.id();
        let response = |argv0: &Path| {
            serde_json::json!({
                "result": {
                    "process_info": {
                        "pane_id": "pane",
                        "shell_pid": pid,
                        "foreground_process_group_id": pid,
                        "foreground_processes": [{
                            "pid": pid,
                            "argv": [argv0.display().to_string()]
                        }]
                    }
                }
            })
            .to_string()
        };
        let herdr = FakeExecutable::new(&response(&executable));
        let identity = herdr.client().pane_shell_identity("pane").unwrap();
        assert!(herdr
            .client()
            .pane_is_same_idle_shell("pane", &identity)
            .unwrap());

        let mut mismatches = Vec::new();
        let mut value = identity.clone();
        value.boot_id = "ffffffff-ffff-ffff-ffff-ffffffffffff".to_owned();
        mismatches.push(value);
        let mut value = identity.clone();
        value.pid += 1;
        mismatches.push(value);
        let mut value = identity.clone();
        value.starttime_ticks += 1;
        mismatches.push(value);
        let mut value = identity.clone();
        value.executable_device += 1;
        mismatches.push(value);
        let mut value = identity.clone();
        value.executable_inode += 1;
        mismatches.push(value);
        for mismatch in mismatches {
            assert!(!herdr
                .client()
                .pane_is_same_idle_shell("pane", &mismatch)
                .unwrap());
        }

        herdr.set_response(&response(Path::new("/usr/bin/sleep")));
        assert!(!herdr
            .client()
            .pane_is_same_idle_shell("pane", &identity)
            .unwrap());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn real_non_shell_process_cannot_be_adopted_as_a_pane_shell() {
        // Fixture first, child second, identity only once the exec has
        // landed — as in the liveness test above: neither the fixture
        // mutex queue nor a pre-exec fork image may decide this test.
        let herdr = FakeExecutable::new("{}");
        let executable = fs::canonicalize("/usr/bin/sleep").unwrap();
        let process = spawn_long_lived_test_process(&executable);
        let pid = process.0.id();
        wait_until_execd(pid, &executable);
        let response = serde_json::json!({
            "result": {
                "process_info": {
                    "pane_id": "pane",
                    "shell_pid": pid,
                    "foreground_process_group_id": pid,
                    "foreground_processes": [{
                        "pid": pid,
                        "argv": [executable.display().to_string(), "300"]
                    }]
                }
            }
        })
        .to_string();
        herdr.set_response(&response);
        let identity = live_custom_process(u64::from(pid)).unwrap().identity;

        let error = herdr.client().pane_shell_identity("pane").unwrap_err();
        assert!(error.to_string().contains("supported identity-bound shell"));
        assert!(!herdr.client().pane_is_idle_shell("pane").unwrap());
        assert!(!herdr
            .client()
            .pane_is_same_idle_shell("pane", &identity)
            .unwrap());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn real_supported_shell_with_background_descendant_is_not_idle() {
        let executable = fs::canonicalize("/bin/bash").unwrap();
        let mut command = Command::new(&executable);
        command
            .args(["--noprofile", "--norc"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .process_group(0);
        let mut shell = ChildGuard(command.spawn().expect("start real test shell"));
        let pid = shell.0.id();
        let _group = ProcessGroupGuard(pid as libc::pid_t);
        shell
            .0
            .stdin
            .as_mut()
            .unwrap()
            .write_all(b"/usr/bin/sleep 300 & wait\n")
            .unwrap();
        shell.0.stdin.as_mut().unwrap().flush().unwrap();
        // Wait on the condition, not a wall-clock deadline (owner rule
        // 346): poll until the descendant is observed, with a generous
        // bound, and fail with the last observed state as diagnostics.
        let wait_start = Instant::now();
        let mut last_no_descendants = process_has_no_descendants(u64::from(pid)).unwrap();
        while last_no_descendants && wait_start.elapsed() < Duration::from_secs(120) {
            thread::sleep(Duration::from_millis(10));
            last_no_descendants = process_has_no_descendants(u64::from(pid)).unwrap();
        }
        assert!(
            !last_no_descendants,
            "background sleep never observed as a descendant of shell {pid}; \
             shell alive: {:?}, last no-descendants reading: {last_no_descendants}",
            shell.0.try_wait().unwrap()
        );
        assert!(shell.0.try_wait().unwrap().is_none());
        assert!(!process_has_no_descendants(u64::from(pid)).unwrap());
        let response = serde_json::json!({
            "result": {
                "process_info": {
                    "pane_id": "pane",
                    "shell_pid": pid,
                    "foreground_process_group_id": pid,
                    "foreground_processes": [{
                        "pid": pid,
                        "argv": [executable.display().to_string()]
                    }]
                }
            }
        })
        .to_string();
        let herdr = FakeExecutable::new(&response);
        let identity = herdr.client().pane_shell_identity("pane").unwrap();
        assert!(!herdr.client().pane_is_idle_shell("pane").unwrap());
        assert!(!herdr
            .client()
            .pane_is_same_idle_shell("pane", &identity)
            .unwrap());
    }

    /// A valid stat record for `pid` with parent `ppid` in a fixture root.
    #[cfg(target_os = "linux")]
    fn fixture_stat(pid: u64, ppid: u64) -> Vec<u8> {
        format!("{pid} (bash) S {ppid} {pid} {}100 0", "0 ".repeat(16)).into_bytes()
    }

    #[cfg(target_os = "linux")]
    struct ProcFixture {
        root: PathBuf,
    }

    #[cfg(target_os = "linux")]
    impl ProcFixture {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!(
                "agentctl-proc-fixture-{}-{}",
                std::process::id(),
                SEQUENCE.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&root).unwrap();
            Self { root }
        }

        fn write_stat(&self, pid: u64, record: &[u8]) {
            let dir = self.root.join(pid.to_string());
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("stat"), record).unwrap();
        }

        /// A shell `pid` with one task `pid` whose children file holds
        /// `children` (`None` leaves the file absent, as when a task's
        /// children listing vanished mid-scan).
        fn write_shell(&self, pid: u64, children: Option<&str>) {
            let task = self
                .root
                .join(pid.to_string())
                .join("task")
                .join(pid.to_string());
            fs::create_dir_all(&task).unwrap();
            if let Some(children) = children {
                fs::write(task.join("children"), children).unwrap();
            }
        }
    }

    #[cfg(target_os = "linux")]
    impl Drop for ProcFixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn proc_stat_parent_classifies_each_vanishing_shape() {
        // Unopenable and empty records are a process that exited.
        assert_eq!(
            proc_stat_parent_with(4242, &mut || StatRead::Gone),
            ProcStatParent::Gone
        );
        // A torn record that vanishes on re-read is gone, not malformed.
        let mut reads =
            vec![StatRead::Bytes(b"4242 (bash) S 1".to_vec()), StatRead::Gone].into_iter();
        assert_eq!(
            proc_stat_parent_with(4242, &mut || reads.next().unwrap()),
            ProcStatParent::Gone
        );
        // A torn record that reads back whole on re-read is its parent.
        let mut reads = vec![
            StatRead::Bytes(b"4242 (bash) S 1".to_vec()),
            StatRead::Bytes(fixture_stat(4242, 99)),
        ]
        .into_iter();
        assert_eq!(
            proc_stat_parent_with(4242, &mut || reads.next().unwrap()),
            ProcStatParent::Parent(99)
        );
        // A record that stays readable and unparseable still refuses.
        let mut reads = vec![
            StatRead::Bytes(b"not a stat record".to_vec()),
            StatRead::Bytes(b"not a stat record".to_vec()),
        ]
        .into_iter();
        assert_eq!(
            proc_stat_parent_with(4242, &mut || reads.next().unwrap()),
            ProcStatParent::Malformed
        );
        // A whole record parses at once.
        assert_eq!(
            proc_stat_parent_with(4242, &mut || StatRead::Bytes(fixture_stat(4242, 7))),
            ProcStatParent::Parent(7)
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn proc_stat_parent_reads_fixture_roots() {
        let fixture = ProcFixture::new();
        // No stat file at all: gone.
        fs::create_dir_all(fixture.root.join("4242")).unwrap();
        assert_eq!(proc_stat_parent(&fixture.root, 4242), ProcStatParent::Gone);
        // Empty stat file: gone.
        fixture.write_stat(4242, b"");
        assert_eq!(proc_stat_parent(&fixture.root, 4242), ProcStatParent::Gone);
        // Truncated stat file: stays readable and unparseable.
        fixture.write_stat(4242, b"4242 (bash) S 1");
        assert_eq!(
            proc_stat_parent(&fixture.root, 4242),
            ProcStatParent::Malformed
        );
        // Whole stat file: its parent.
        fixture.write_stat(4242, &fixture_stat(4242, 55));
        assert_eq!(
            proc_stat_parent(&fixture.root, 4242),
            ProcStatParent::Parent(55)
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn no_descendants_fixture_children_listing() {
        let fixture = ProcFixture::new();
        // A children listing naming a pid proves a descendant.
        fixture.write_shell(100, Some("101\n"));
        assert!(!process_has_no_descendants_in(&fixture.root, 100));
        // A garbage token in the listing is also a descendant (fail safe).
        fixture.write_shell(100, Some("garbage\n"));
        assert!(!process_has_no_descendants_in(&fixture.root, 100));
        // An empty listing with a stable task set proves no descendants.
        fixture.write_shell(100, Some(""));
        assert!(process_has_no_descendants_in(&fixture.root, 100));
        // A shell whose task set is gone is not proven idle.
        assert!(!process_has_no_descendants_in(&fixture.root, 999));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn no_descendants_fixture_fallback_scan() {
        let fixture = ProcFixture::new();
        // Children listing vanished: the parent-link scan decides.
        fixture.write_shell(100, None);
        fixture.write_stat(100, &fixture_stat(100, 1));
        fixture.write_stat(200, &fixture_stat(200, 300));
        assert!(process_has_no_descendants_in(&fixture.root, 100));
        // A process whose parent is the shell is a descendant.
        fixture.write_stat(101, &fixture_stat(101, 100));
        assert!(!process_has_no_descendants_in(&fixture.root, 100));
        fs::remove_file(fixture.root.join("101").join("stat")).unwrap();
        fs::remove_dir(fixture.root.join("101")).unwrap();
        // An empty record is a process that exited: it does not block
        // the proof, and neither does a vanished one (listed, unreadable).
        fixture.write_stat(201, b"");
        assert!(process_has_no_descendants_in(&fixture.root, 100));
        fixture.write_stat(201, &fixture_stat(201, 300));
        fs::create_dir_all(fixture.root.join("202")).unwrap();
        assert!(process_has_no_descendants_in(&fixture.root, 100));
        fs::remove_dir(fixture.root.join("202")).unwrap();
        // A truncated record that stays readable is inconclusive, not
        // "no descendants", and so is a stably malformed one.
        fixture.write_stat(201, b"201 (sleep) S 1");
        assert!(!process_has_no_descendants_in(&fixture.root, 100));
        fixture.write_stat(201, b"not a stat record");
        assert!(!process_has_no_descendants_in(&fixture.root, 100));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn children_map_fixture_skips_vanished_records() {
        let fixture = ProcFixture::new();
        fixture.write_stat(100, &fixture_stat(100, 1));
        fixture.write_stat(101, &fixture_stat(101, 100));
        fixture.write_stat(102, b"");
        fixture.write_stat(103, b"not a stat record");
        fs::create_dir_all(fixture.root.join("104")).unwrap();
        let map = process_children_map_in(&fixture.root);
        assert_eq!(map.get(&1), Some(&vec![100]));
        assert_eq!(map.get(&100), Some(&vec![101]));
        assert_eq!(map.len(), 2);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn recorded_custom_identity_survives_atomic_pathname_replacement() {
        let herdr = FakeExecutable::new("{}");
        let harness = herdr.root.join("muse");
        install_waiting_elf(&harness);
        let pinned = pin_harness_executable(harness.clone()).unwrap();
        let process = spawn_waiting_process(&harness);
        let pid = process.0.id();
        herdr.set_response(&process_info_response(pid, &harness));
        let identity = herdr
            .client()
            .custom_harness_observed("pane", &pinned, &|| false)
            .unwrap()
            .expect("observe the pinned launch image");

        let replacement = herdr.root.join("muse.replacement");
        install_test_elf("/bin/true", &replacement);
        fs::rename(&replacement, &harness).unwrap();

        herdr
            .client()
            .verify_custom_harness("pane", "muse", Some(&identity))
            .expect("verification uses the recorded image, not the replaced pathname");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn custom_launch_rides_out_transient_identity_looks() {
        // #3087 muse-identity-launch-failed, as the Python edition: a
        // failed process-info look, one whose foreground group
        // disagrees, and one failed screen read inside the startup
        // bound did not settle, so they are not a failed launch. The
        // bound still ends a launch whose identity never settles,
        // naming that look rather than the composer. A kind of this
        // test's own keeps its executable override out of other tests;
        // the custom-pane path and composer proof are Muse's.
        let herdr = FakeExecutable::new("{}");
        let harness = herdr.root.join("harness");
        install_waiting_elf(&harness);
        let process = spawn_waiting_process(&harness);
        let pid = process.0.id();
        wait_until_execd(pid, &harness);
        let good = process_info_response(pid, &harness);
        let torn = serde_json::json!({
            "result": {"process_info": {
                "pane_id": "pane",
                "foreground_process_group_id": u64::from(pid) + 1,
                "foreground_processes": [{
                    "pid": pid, "argv": [harness.display().to_string(), "30"]
                }]
            }}
        })
        .to_string();
        let screen = "Muse Code 1.4.24\n────────────────\n❯\n────────────────\n\
                      short · xhigh · /work/project · YOLO\n";
        let script = |process_looks: &str| {
            [
                "args = sys.argv[1:]".to_owned(),
                "root = pathlib.Path(__file__).parent".to_owned(),
                "def count(name):".to_owned(),
                "    path = root / name".to_owned(),
                "    n = int(path.read_text()) + 1 if path.exists() else 1".to_owned(),
                "    path.write_text(str(n))".to_owned(),
                "    return n".to_owned(),
                "if args[:2] == ['pane', 'process-info'] :".to_owned(),
                "    n = count('process-count')".to_owned(),
                process_looks.to_owned(),
                "elif args[:2] == ['pane', 'read'] :".to_owned(),
                "    n = count('read-count')".to_owned(),
                "    if n == 1 and not (root / 'persistent').exists():".to_owned(),
                "        sys.stderr.write('server_unavailable')".to_owned(),
                "        sys.exit(1)".to_owned(),
                format!("    sys.stdout.write({screen:?})"),
                "else:".to_owned(),
                "    print('{}')".to_owned(),
            ]
            .join("\n")
        };
        herdr.set_script(&script(
            &[
                "    if n == 1:".to_owned(),
                "        sys.stderr.write('server_unavailable')".to_owned(),
                "        sys.exit(1)".to_owned(),
                format!("    print({torn:?} if n == 3 else {good:?})"),
            ]
            .join("\n"),
        ));
        // SAFETY: the fixture guard serialises these tests, and the
        // variable names a kind no other test resolves.
        unsafe { std::env::set_var("AGENTCTL_MUSE3087_BIN", &harness) };
        let mut pinned = Vec::new();
        let launched = herdr.client().start_pane_agent(
            "worker",
            "muse3087",
            "pane",
            &[],
            Duration::from_secs(10),
            &mut |identity| {
                pinned.push(identity);
                Ok(())
            },
            None,
        );
        assert!(launched.is_ok(), "{launched:?}");
        assert_eq!(pinned.len(), 1);
        assert_eq!(pinned[0].pid, u64::from(pid));
        // Identity that never settles fails at the bound as itself.
        for name in ["process-count", "read-count"] {
            let _ = fs::remove_file(herdr.root.join(name));
        }
        fs::write(herdr.root.join("persistent"), "").unwrap();
        herdr.set_script(&script(&format!(
            "    print({good:?} if n == 1 else {torn:?})"
        )));
        let error = herdr
            .client()
            .start_pane_agent(
                "worker",
                "muse3087",
                "pane",
                &[],
                Duration::from_millis(1500),
                &mut |_| Ok(()),
                None,
            )
            .unwrap_err();
        // SAFETY: as above.
        unsafe { std::env::remove_var("AGENTCTL_MUSE3087_BIN") };
        assert!(
            error
                .to_string()
                .contains("identity changed before readiness"),
            "{error}"
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn recorded_custom_identity_refuses_replacement_process_and_field_mismatches() {
        let herdr = FakeExecutable::new("{}");
        let harness = herdr.root.join("muse");
        install_waiting_elf(&harness);
        let pinned = pin_harness_executable(harness.clone()).unwrap();
        let mut original = spawn_waiting_process(&harness);
        let original_pid = original.0.id();
        herdr.set_response(&process_info_response(original_pid, &harness));
        let identity = herdr
            .client()
            .custom_harness_observed("pane", &pinned, &|| false)
            .unwrap()
            .expect("observe original process");

        let mut mismatches = Vec::new();
        let mut value = identity.clone();
        value.boot_id = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee".to_owned();
        mismatches.push(value);
        let mut value = identity.clone();
        value.pid = value.pid.saturating_add(1);
        mismatches.push(value);
        let mut value = identity.clone();
        value.starttime_ticks += 1;
        mismatches.push(value);
        let mut value = identity.clone();
        value.executable_device += 1;
        mismatches.push(value);
        let mut value = identity.clone();
        value.executable_inode += 1;
        mismatches.push(value);
        for mismatch in mismatches {
            assert!(herdr
                .client()
                .verify_custom_harness("pane", "muse", Some(&mismatch))
                .is_err());
        }
        let wrong_group = serde_json::json!({
            "result": {
                "process_info": {
                    "pane_id": "pane",
                    "foreground_process_group_id": u64::from(original_pid) + 1,
                    "foreground_processes": [{
                        "pid": original_pid,
                        "argv": [harness.display().to_string(), "30"]
                    }]
                }
            }
        })
        .to_string();
        herdr.set_response(&wrong_group);
        assert!(herdr
            .client()
            .verify_custom_harness("pane", "muse", Some(&identity))
            .is_err());
        // A second live process of the same image in the same group, so the refusal is the
        // ambiguity itself. A guessed PID (the original's plus one) was refused only while
        // nothing lived there, and under parallel tests another test's process often did.
        let sibling = spawn_waiting_process_in_group(&harness, original_pid as i32);
        let duplicate = serde_json::json!({
            "result": {
                "process_info": {
                    "pane_id": "pane",
                    "foreground_process_group_id": original_pid,
                    "foreground_processes": [
                        {"pid": original_pid, "argv": [harness.display().to_string(), "30"]},
                        {"pid": sibling.0.id(), "argv": [harness.display().to_string(), "30"]}
                    ]
                }
            }
        })
        .to_string();
        herdr.set_response(&duplicate);
        let refused = herdr
            .client()
            .custom_harness_observed("pane", &pinned, &|| false)
            .expect_err("two matching processes are ambiguous");
        assert!(
            refused
                .to_string()
                .contains("multiple matching custom harness processes"),
            "{refused}"
        );
        drop(sibling);

        let duplicate_identity = serde_json::json!({
            "result": {
                "process_info": {
                    "pane_id": "pane",
                    "foreground_process_group_id": original_pid,
                    "foreground_processes": [
                        {"pid": original_pid, "argv": [harness.display().to_string(), "30"]},
                        {"pid": original_pid, "argv": [harness.display().to_string(), "30"]}
                    ]
                }
            }
        })
        .to_string();
        herdr.set_response(&duplicate_identity);
        assert!(herdr
            .client()
            .verify_custom_harness("pane", "muse", Some(&identity))
            .is_err());

        original.0.kill().unwrap();
        original.0.wait().unwrap();
        let replacement = herdr.root.join("muse.replacement");
        install_waiting_elf(&replacement);
        fs::rename(&replacement, &harness).unwrap();
        let replacement = spawn_waiting_process(&harness);
        herdr.set_response(&process_info_response(replacement.0.id(), &harness));
        assert!(herdr
            .client()
            .verify_custom_harness("pane", "muse", Some(&identity))
            .is_err());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn custom_harness_pin_refuses_interpreter_payloads() {
        let herdr = FakeExecutable::new("{}");
        let harness = herdr.root.join("muse-script");
        fs::write(&harness, "#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(&harness, fs::Permissions::from_mode(0o700)).unwrap();
        let error = pin_harness_executable(harness).unwrap_err();
        assert!(error.to_string().contains("ELF image"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn mismatched_pane_identity_is_rejected() {
        let executable = FakeExecutable::new(
            r#"{"result":{"pane":{"pane_id":"other","workspace_id":"workspace","cwd":"/tmp","agent":"codex","agent_status":"idle"}}}"#,
        );
        assert!(executable
            .client()
            .pane_info("expected")
            .unwrap_err()
            .to_string()
            .contains("expected"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn control_timeout_includes_pipes_inherited_after_the_parent_exits() {
        let mut unrelated = ChildGuard(Command::new("/bin/sleep").arg("30").spawn().unwrap());
        // The timeout remains explicit, but its clock starts at spawn, so a loaded host can fire
        // it before the shell forks the escaped holder. Such an attempt never exercised inherited
        // pipes; retry it with a longer budget. The separate EINTR test exercises the short
        // 150ms deadline.
        for timeout in [1, 3, 10].map(Duration::from_secs) {
            let escaped = RecordedChild::new("setsid-holder");
            let started = Instant::now();
            let result = bounded_output(escaped.escaped_pipe_command(), timeout);
            assert_eq!(result.err().unwrap().kind(), io::ErrorKind::TimedOut);
            assert!(started.elapsed() < timeout + Duration::from_secs(4));
            // Once forked, the holder is outside the killed group and publishes itself.
            let Some(pid) =
                RecordedChild::wait_for_pid(&escaped.escaped_pid_file, Duration::from_secs(5))
            else {
                continue;
            };
            // The setsid child escaped the supervised group and really was retaining both capture
            // pipes, so returning promptly did not depend on receiving EOF from reader threads.
            assert_eq!(unsafe { libc::kill(pid, 0) }, 0);
            // The pinned private group must not be confused with any unrelated numeric identity.
            assert!(unrelated.0.try_wait().unwrap().is_none());
            escaped.terminate_escaped();
            return;
        }
        panic!("the escaped pipe holder was never started before any timeout");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn control_cancellation_kills_command_group_and_inherited_pipes_promptly() {
        let escaped = RecordedChild::new("setsid-holder");
        let cancelled = Arc::new(AtomicBool::new(false));
        let trigger = Arc::clone(&cancelled);
        let group_pid_file = escaped.group_pid_file.clone();
        let escaped_pid_file = escaped.escaped_pid_file.clone();
        let worker = thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(1);
            loop {
                let markers_are_complete =
                    [&group_pid_file, &escaped_pid_file].iter().all(|path| {
                        fs::read_to_string(path)
                            .ok()
                            .and_then(|value| value.trim().parse::<libc::pid_t>().ok())
                            .is_some()
                    });
                if markers_are_complete || Instant::now() >= deadline {
                    trigger.store(true, Ordering::SeqCst);
                    return markers_are_complete;
                }
                thread::sleep(Duration::from_millis(5));
            }
        });
        let started = Instant::now();
        let result = bounded_output_with_cancellation(
            escaped.mixed_descendant_command(),
            Duration::from_secs(30),
            &|| cancelled.load(Ordering::SeqCst),
        );
        assert!(
            worker.join().expect("join cancellation trigger"),
            "cancellation fixture must record the escaped pipe holder before cancellation"
        );
        assert_eq!(
            result.expect_err("cancel command").kind(),
            io::ErrorKind::Interrupted
        );
        assert!(started.elapsed() < Duration::from_secs(5));
        assert!(
            wait_until_process_is_gone(escaped.group_pid(), Duration::from_secs(2)),
            "cancellation must kill a live descendant in the supervised group"
        );
        let escaped_pid = escaped.escaped_pid();
        assert_eq!(unsafe { libc::kill(escaped_pid, 0) }, 0);
        assert_eq!(unsafe { libc::getsid(escaped_pid) }, escaped_pid);
        assert_eq!(unsafe { libc::getpgid(escaped_pid) }, escaped_pid);
        escaped.terminate_escaped();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn control_capture_enforces_independent_stream_byte_caps() {
        let group_child = RecordedChild::new("group-holder");
        let stdout_error = bounded_output(
            group_child.group_stdout_overflow_command(),
            Duration::from_secs(5),
        )
        .expect_err("oversized stdout must be refused");
        assert_eq!(stdout_error.kind(), io::ErrorKind::InvalidData);
        assert!(stdout_error.to_string().contains("stdout"));
        assert!(
            wait_until_process_is_gone(group_child.group_pid(), Duration::from_secs(2)),
            "output-cap refusal must terminate a descendant in the supervised group"
        );

        let mut stderr_command = Command::new("/bin/sh");
        stderr_command
            .args([
                "-c",
                "exec /usr/bin/head -c \"$1\" /dev/zero >&2",
                "agentctl-test",
            ])
            .arg((CONTROL_STDERR_BYTES + 1).to_string());
        let stderr_error = bounded_output(stderr_command, Duration::from_secs(5))
            .expect_err("oversized stderr must be refused");
        assert_eq!(stderr_error.kind(), io::ErrorKind::InvalidData);
        assert!(stderr_error.to_string().contains("stderr"));
    }

    #[test]
    fn input_expect_capability_is_read_from_the_capabilities_line() {
        assert!(advertises_input_expect(
            "server: running\ncapabilities: events, input-expect\n"
        ));
        assert!(advertises_input_expect("capabilities:input-expect"));
        assert!(!advertises_input_expect("capabilities: events\n"));
        assert!(!advertises_input_expect("input-expect: yes\n"));
        assert!(!advertises_input_expect(
            "capabilities: input-expectation\n"
        ));
    }

    #[test]
    fn expectation_failed_is_recognised_with_or_without_spaces() {
        assert!(expectation_failed(
            r#"{"error": {"code": "expectation_failed", "message": "terminal changed"}}"#
        ));
        assert!(expectation_failed(
            r#"{"error":{"code":"expectation_failed"}}"#
        ));
        assert!(!expectation_failed(
            r#"{"error":{"code":"pane_not_found"}}"#
        ));
        assert!(!expectation_failed("expectation_failed"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn expected_terminal_precedes_positionals_and_a_refusal_is_typed() {
        let executable = FakeExecutable::new("{}");
        let script = "#!/usr/bin/python3\nimport json, pathlib, sys\npathlib.Path(__file__).with_name('args').write_text(json.dumps(sys.argv[1:]))\nsys.stderr.write('{\"error\": {\"code\": \"expectation_failed\", \"message\": \"terminal changed\"}}\\n')\nsys.exit(1)\n";
        fs::write(executable.root.join("herdr"), script).unwrap();
        fs::set_permissions(
            executable.root.join("herdr"),
            fs::Permissions::from_mode(0o700),
        )
        .unwrap();
        let client = executable.client();
        let error = client
            .send_text_expecting("w1:p1", "hello", Some("term-1"), &|| false)
            .unwrap_err();
        assert_eq!(
            error.kind(),
            crate::error::AdapterErrorKind::ExpectationFailed
        );
        assert_eq!(
            executable.arguments(),
            serde_json::json!([
                "pane",
                "send-text",
                "--expect-terminal",
                "term-1",
                "w1:p1",
                "hello"
            ])
        );
        let error = client
            .agent_prompt("w1:p1", "hi", Some("term-1"), &|| false)
            .unwrap_err();
        assert_eq!(
            error.kind(),
            crate::error::AdapterErrorKind::ExpectationFailed
        );
        assert_eq!(
            executable.arguments(),
            serde_json::json!([
                "agent",
                "prompt",
                "--expect-terminal",
                "term-1",
                "w1:p1",
                "hi"
            ])
        );
        // Without an expectation the same refusal is an ordinary unknown outcome.
        let error = client
            .send_keys_expecting("w1:p1", "Enter", None, &|| false)
            .unwrap_err();
        assert_eq!(error.kind(), crate::error::AdapterErrorKind::Unavailable);
        assert_eq!(
            executable.arguments(),
            serde_json::json!(["pane", "send-keys", "w1:p1", "Enter"])
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn input_expect_support_is_read_once_per_client() {
        let executable = FakeExecutable::new("capabilities: input-expect");
        let client = executable.client();
        assert!(client.input_expect_supported().unwrap());
        assert_eq!(
            executable.arguments(),
            serde_json::json!(["status", "server"])
        );
        executable.set_response("capabilities: events");
        assert!(client.input_expect_supported().unwrap(), "cached");
        assert!(!executable.client().input_expect_supported().unwrap());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn agent_entry_gone_needs_zero_counters_and_a_missing_process() {
        // #2662: the real Herdr answers behind the gone-entry proof.
        use crate::subagents::ManagedApi as _;
        let executable = FakeExecutable::new("");
        let agent_doc = |pane: &str, revision: u64, seq: u64| {
            format!(
                r#"{{"result":{{"agent":{{"name":"worker","pane_id":{pane:?},"revision":{revision},"state_change_seq":{seq}}}}}}}"#
            )
        };
        let missing =
            "{\"error\": {\"code\": \"pane_not_found\", \"message\": \"pane not found\"}}\n";
        let live = r#"{"result":{"process_info":{"pane_id":"w1:p1"}}}"#;
        let script = |agent: &str, process_out: &str, process_err: &str, process_exit: i32| {
            [
                "args = sys.argv[1:]".to_owned(),
                "if args[:2] == ['agent', 'get']:".to_owned(),
                format!("    print({agent:?})"),
                "elif args[:2] == ['pane', 'process-info']:".to_owned(),
                format!("    sys.stdout.write({process_out:?})"),
                format!("    sys.stderr.write({process_err:?})"),
                format!("    sys.exit({process_exit})"),
            ]
            .join("\n")
        };
        executable.set_script(&script(&agent_doc("w1:p1", 0, 0), "", missing, 1));
        let client = executable.client();
        assert_eq!(
            client.agent_entry("worker").unwrap(),
            AgentEntry {
                pane_id: "w1:p1".to_owned(),
                revision: 0,
                state_change_seq: 0,
            }
        );
        assert!(client.pane_process_missing("w1:p1"));
        assert_eq!(
            executable.arguments(),
            serde_json::json!(["pane", "process-info", "--pane", "w1:p1"])
        );
        assert!(client.agent_entry_gone("worker", "w1:p1").unwrap());
        // A live process, a revised entry, a moved entry, another error code:
        // each alone defeats the proof.
        executable.set_script(&script(&agent_doc("w1:p1", 0, 0), live, "", 0));
        assert!(!executable.client().pane_process_missing("w1:p1"));
        assert!(!executable
            .client()
            .agent_entry_gone("worker", "w1:p1")
            .unwrap());
        executable.set_script(&script(&agent_doc("w1:p1", 1, 0), "", missing, 1));
        assert!(!executable
            .client()
            .agent_entry_gone("worker", "w1:p1")
            .unwrap());
        executable.set_script(&script(&agent_doc("w1:p1", 0, 2), "", missing, 1));
        assert!(!executable
            .client()
            .agent_entry_gone("worker", "w1:p1")
            .unwrap());
        executable.set_script(&script(&agent_doc("w1:other", 0, 0), "", missing, 1));
        assert!(!executable
            .client()
            .agent_entry_gone("worker", "w1:p1")
            .unwrap());
        executable.set_script(&script(
            &agent_doc("w1:p1", 0, 0),
            "",
            "{\"error\": {\"code\": \"server_unavailable\", \"message\": \"down\"}}\n",
            1,
        ));
        assert!(!executable.client().pane_process_missing("w1:p1"));
        assert!(!executable
            .client()
            .agent_entry_gone("worker", "w1:p1")
            .unwrap());
        // No counters reported, or a different agent name: unproven, never gone.
        executable.set_script(&script(
            r#"{"result":{"agent":{"name":"worker","pane_id":"w1:p1"}}}"#,
            "",
            missing,
            1,
        ));
        assert!(executable.client().agent_entry("worker").is_err());
        assert!(executable
            .client()
            .agent_entry_gone("worker", "w1:p1")
            .is_err());
        executable.set_script(&script(
            r#"{"result":{"agent":{"name":"other","pane_id":"w1:p1","revision":0,"state_change_seq":0}}}"#,
            "",
            missing,
            1,
        ));
        assert!(executable.client().agent_entry("worker").is_err());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn identity_queries_parse_herdr_responses() {
        let executable = FakeExecutable::new(
            r#"{"result":{"agent":{"name":"worker","pane_id":"w1:p1","tab_id":"w1:t1","terminal_id":"term-9"}}}"#,
        );
        assert_eq!(
            executable.client().agent_identity("worker").unwrap(),
            AgentIdentity {
                name: "worker".to_owned(),
                pane_id: "w1:p1".to_owned(),
                tab_id: Some("w1:t1".to_owned()),
                terminal_id: Some("term-9".to_owned()),
            }
        );
        assert!(executable.client().agent_identity("other").is_err());
        executable.set_response(
            r#"{"result":{"agents":[{"name":"worker","pane_id":"w1:p1"},{"name":null,"pane_id":"w1:p2"}]}}"#,
        );
        let names = executable.client().agent_names().unwrap();
        assert_eq!(names.len(), 1);
        assert_eq!(names["worker"], "w1:p1");
        executable.set_response(r#"{"result":{"tabs":[{"tab_id":"w1:t1","label":"worker"}]}}"#);
        assert_eq!(
            executable.client().tab_labels("w1").unwrap()["w1:t1"],
            "worker"
        );
        assert_eq!(
            executable.arguments(),
            serde_json::json!(["tab", "list", "--workspace", "w1"])
        );
        executable.set_response(r#"{"result":{"tab":{"tab_id":"w1:t1","label":"worker"}}}"#);
        assert_eq!(executable.client().tab_label("w1:t1").unwrap(), "worker");
        assert!(executable.client().tab_label("w1:t2").is_err());
        executable.set_response(
            r#"{"result":{"pane":{"pane_id":"w1:p1","workspace_id":"w1","cwd":"/","terminal_id":"term-9","tab_id":"w1:t1"}}}"#,
        );
        let info = executable.client().pane_info("w1:p1").unwrap();
        assert_eq!(info.terminal_id.as_deref(), Some("term-9"));
        assert_eq!(info.tab_id.as_deref(), Some("w1:t1"));
        executable.set_response(r#"{"result":{}}"#);
        executable
            .client()
            .rename_agent("w1:p1", "reviewer")
            .unwrap();
        assert_eq!(
            executable.arguments(),
            serde_json::json!(["agent", "rename", "w1:p1", "reviewer"])
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn an_idle_relayed_codex_is_read_from_its_screen_when_herdr_cannot_tell() {
        // `herdr agent explain` for an idle Codex behind a root slot relay, as Herdr's bundled
        // manifest 2026.09.23.1 answered it on 2026-10-26: no Codex rule matches an idle screen.
        let executable = FakeExecutable::new(
            "agent: codex\nstate: unknown\nmanifest: bundled 2026.09.23.1\nrule: none\n\
             fallback_reason: codex_state_ambiguous\n",
        );
        let (agent, state) = executable.client().explain_agent("w1:p1").unwrap();
        assert_eq!(
            (agent.as_deref(), state.as_str()),
            (Some("codex"), "unknown")
        );
        let idle = "• Done.\n\n» \u{1b}[2mAsk Codex to do anything\u{1b}[0m\n  ? for shortcuts\n";
        let working = "• Working (3s • esc to interrupt)\n\n\
            » \u{1b}[2mAsk Codex to do anything\u{1b}[0m\n  ? for shortcuts\n";
        let draft = "• Done.\n\n» unsent draft\n  ? for shortcuts\n";
        assert_eq!(relay_screen_state("codex", &state, idle), "idle");
        assert_eq!(relay_screen_state("codex", &state, working), "unknown");
        assert_eq!(relay_screen_state("codex", &state, draft), "unknown");
        // Only an unknown Codex verdict is settled from the screen.
        assert_eq!(relay_screen_state("claude", "unknown", idle), "unknown");
        assert_eq!(relay_screen_state("codex", "working", idle), "working");
        assert_eq!(relay_screen_state("codex", "blocked", idle), "blocked");
        executable.set_response(
            "agent: codex\nstate: working\nmanifest: bundled 2026.09.23.1\n\
             rule: osc_title_working (region=osc_title priority=1050)\n",
        );
        assert_eq!(
            executable.client().explain_agent("w1:p1").unwrap().1,
            "working"
        );
    }

    #[test]
    fn only_osc_title_working_counts_as_title_working() {
        // The OSC title says working: the one verdict a blank grid cannot
        // corroborate, and the one the blank-working check is defined on.
        let title = parse_explain(
            "agent: codex\nstate: working\n\
             rule: osc_title_working (region=osc_title priority=1050)\n",
        );
        assert_eq!(title.state, "working");
        assert!(title.title_working);
        // The same state read off the screen is a different claim entirely.
        let screen = parse_explain(
            "agent: codex\nstate: working\n\
             rule: screen_working (region=screen priority=900)\n",
        );
        assert_eq!(screen.state, "working");
        assert!(!screen.title_working);
        // A title rule that is not reporting work proves nothing either.
        let idle_title = parse_explain(
            "agent: codex\nstate: idle\n\
             rule: osc_title_idle (region=osc_title priority=1040)\n",
        );
        assert!(!idle_title.title_working);
        // No matching rule: the fallback verdict is unknown, never working.
        let fallback = parse_explain(
            "agent: codex\nstate: working\nrule: none\n\
             fallback_reason: codex_state_ambiguous\n",
        );
        assert_eq!(fallback.state, "unknown");
        assert!(!fallback.title_working);
    }
}
