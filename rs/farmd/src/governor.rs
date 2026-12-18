//! Foreground-aware governor inside `farmd worker`: a delegated
//! cgroup v2 scope, a presence probe, a pure ramp/shed state
//! machine, and hard aggregate plus per-job CPU,
//! memory, and pids caps. CPU sheds in the same tick the user returns;
//! memory cannot do the same without killing resident jobs, so admission
//! stops, and both `memory.max` and `memory.high` stay at least at the
//! admitted declared sum — a job growing inside its declaration is never
//! the aggregate's OOM victim or reclaim stall (`memory_shedding` says so until the
//! declarations fall).
//! Same-UID hostile code can modify delegated cgroups: hard kernel
//! enforcement for cooperative work, not a security boundary.

use crate::*;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::io::Read;
use std::os::unix::fs::MetadataExt;
use std::os::unix::io::AsRawFd;
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Presence probe configuration.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProbeConfig {
    /// `login` (default), `file`, or `command`.
    #[serde(default = "login_kind")]
    pub kind: String,
    /// JSON observation file, for `file`.
    #[serde(default)]
    pub path: Option<PathBuf>,
    /// Argv (no shell) printing one JSON observation, for `command`.
    #[serde(default)]
    pub argv: Vec<String>,
    /// Command timeout, milliseconds (default 2000).
    #[serde(default)]
    pub timeout_ms: Option<u64>,
}
fn login_kind() -> String {
    "login".into()
}
impl Default for ProbeConfig {
    fn default() -> Self {
        Self {
            kind: login_kind(),
            path: None,
            argv: vec![],
            timeout_ms: None,
        }
    }
}

/// Optional `governor` worker-config block; absence keeps old behaviour.
/// Every level is a percent of the worker base (configured CPU/memory,
/// clamped by online CPUs, `MemTotal`, and ancestor cgroup caps).
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GovernorConfig {
    /// `devserver` or `desktop`.
    pub profile: String,
    /// Presence probe.
    #[serde(default)]
    pub probe: ProbeConfig,
    /// CPU floor percent (devserver 50, desktop 0).
    #[serde(default)]
    pub cpu_floor_percent: Option<u64>,
    /// CPU ceiling percent (90).
    #[serde(default)]
    pub cpu_ceiling_percent: Option<u64>,
    /// Memory floor percent (defaults to the CPU floor).
    #[serde(default)]
    pub memory_floor_percent: Option<u64>,
    /// Memory ceiling percent (defaults to the CPU ceiling).
    #[serde(default)]
    pub memory_ceiling_percent: Option<u64>,
    /// Proven idle before the first step, seconds (300).
    #[serde(default)]
    pub idle_after_secs: Option<u64>,
    /// Percentage points per ramp step (devserver 10, desktop 15).
    #[serde(default)]
    pub ramp_step_percent: Option<u64>,
    /// Seconds between ramp steps (devserver 120, desktop 180).
    #[serde(default)]
    pub ramp_interval_secs: Option<u64>,
    /// Probe poll, milliseconds (1000).
    #[serde(default)]
    pub poll_ms: Option<u64>,
    /// External CPU percent above which ramping holds (30 / 15).
    #[serde(default)]
    pub external_cpu_block_percent: Option<u64>,
    /// Host memory reserve, percent of `MemTotal` (10).
    #[serde(default)]
    pub host_memory_reserve_percent: Option<u64>,
    /// Aggregate `cpu.weight` (10, the kernel minimum class).
    #[serde(default)]
    pub cpu_weight: Option<u64>,
    /// Per-job `pids.max` (8192).
    #[serde(default)]
    pub pids_per_job: Option<u64>,
    /// UIDs whose sessions count; empty means all.
    #[serde(default)]
    pub presence_uids: Vec<u64>,
    /// Whether no session may count as idle (devserver yes, desktop no).
    #[serde(default)]
    pub allow_no_session_idle: Option<bool>,
    /// File-probe staleness bound, seconds (10).
    #[serde(default)]
    pub probe_max_age_secs: Option<u64>,
    /// One-governed-worker-per-UID lock (default under `XDG_RUNTIME_DIR`).
    #[serde(default)]
    pub host_lock_file: Option<PathBuf>,
    /// `none` (default: disk-declaring jobs refuse) or `ext4-image`.
    #[serde(default)]
    pub disk_quota: Option<String>,
    /// Absolute path of the `fuse2fs` binary that mounts ext4
    /// images, for a pinned build beside a system one that must not
    /// be used. Unset keeps `PATH` discovery; set, it must be a
    /// regular executable file and there is no `PATH` fallback.
    /// `mkfs.ext4` and fusermount stay the system's either way.
    #[serde(default)]
    pub fuse2fs_path: Option<PathBuf>,
}

/// A governor config with profile defaults applied and bounds checked.
#[derive(Debug, Clone)]
pub struct Resolved {
    /// `devserver` or `desktop`.
    pub profile: String,
    /// Presence probe.
    pub probe: ProbeConfig,
    /// CPU floor percent.
    pub cpu_floor: u64,
    /// CPU ceiling percent.
    pub cpu_ceiling: u64,
    /// Memory floor percent.
    pub memory_floor: u64,
    /// Memory ceiling percent.
    pub memory_ceiling: u64,
    /// Idle threshold, seconds.
    pub idle_after_secs: u64,
    /// Ramp step, points.
    pub ramp_step: u64,
    /// Ramp interval, seconds.
    pub ramp_interval_secs: u64,
    /// Poll, milliseconds.
    pub poll_ms: u64,
    /// External-CPU ramp block, percent.
    pub external_block: u64,
    /// Host memory reserve, percent of `MemTotal`.
    pub reserve_percent: u64,
    /// Aggregate CPU weight.
    pub cpu_weight: u64,
    /// Pids per job.
    pub pids_per_job: u64,
    /// Presence UIDs.
    pub presence_uids: Vec<u64>,
    /// Absent may count as idle.
    pub allow_absent: bool,
    /// File probe max age, seconds.
    pub probe_max_age_secs: u64,
    /// Host lock file, when configured.
    pub host_lock_file: Option<PathBuf>,
    /// Disk quota mechanism.
    pub disk_quota: String,
    /// Pinned `fuse2fs` binary, when configured (see
    /// [`GovernorConfig::fuse2fs_path`]).
    pub fuse2fs_path: Option<PathBuf>,
}

impl GovernorConfig {
    /// Apply profile defaults; refuse out-of-bounds values by name.
    pub fn resolve(&self) -> Result<Resolved, String> {
        let desk = match self.profile.as_str() {
            "devserver" => false,
            "desktop" => true,
            p => return Err(format!("governor-profile: {p:?} (devserver|desktop)")),
        };
        let r = Resolved {
            profile: self.profile.clone(),
            probe: self.probe.clone(),
            cpu_floor: self.cpu_floor_percent.unwrap_or(if desk { 0 } else { 50 }),
            cpu_ceiling: self.cpu_ceiling_percent.unwrap_or(90),
            memory_floor: self
                .memory_floor_percent
                .unwrap_or(self.cpu_floor_percent.unwrap_or(if desk { 0 } else { 50 })),
            memory_ceiling: self
                .memory_ceiling_percent
                .unwrap_or(self.cpu_ceiling_percent.unwrap_or(90)),
            idle_after_secs: self.idle_after_secs.unwrap_or(300),
            ramp_step: self.ramp_step_percent.unwrap_or(if desk { 15 } else { 10 }),
            ramp_interval_secs: self
                .ramp_interval_secs
                .unwrap_or(if desk { 180 } else { 120 }),
            poll_ms: self.poll_ms.unwrap_or(1000),
            external_block: self
                .external_cpu_block_percent
                .unwrap_or(if desk { 15 } else { 30 }),
            reserve_percent: self.host_memory_reserve_percent.unwrap_or(10),
            cpu_weight: self.cpu_weight.unwrap_or(10),
            pids_per_job: self.pids_per_job.unwrap_or(8192),
            presence_uids: self.presence_uids.clone(),
            allow_absent: self.allow_no_session_idle.unwrap_or(!desk),
            probe_max_age_secs: self.probe_max_age_secs.unwrap_or(10),
            host_lock_file: self.host_lock_file.clone(),
            disk_quota: self.disk_quota.clone().unwrap_or_else(|| "none".into()),
            fuse2fs_path: self.fuse2fs_path.clone(),
        };
        let probe_ok = match r.probe.kind.as_str() {
            "login" => true,
            "file" => r.probe.path.is_some(),
            "command" => !r.probe.argv.is_empty() && r.probe.argv.len() <= 32,
            _ => false,
        };
        if r.cpu_floor > r.cpu_ceiling
            || r.memory_floor > r.memory_ceiling
            || r.cpu_ceiling > 100
            || r.memory_ceiling > 100
            || r.cpu_ceiling == 0
            || r.memory_ceiling == 0
            || !(1..=100).contains(&r.ramp_step)
            || !(50..=10_000).contains(&r.poll_ms)
            || !(1..=3600).contains(&r.ramp_interval_secs)
            || r.reserve_percent > 50
            || r.external_block > 100
            || !(1..=10_000).contains(&r.cpu_weight)
            || !(16..=1_000_000).contains(&r.pids_per_job)
            || !matches!(r.disk_quota.as_str(), "none" | "ext4-image")
            || !probe_ok
        {
            return Err(format!(
                "governor-config: profile {} cpu {}..{} memory {}..{} step {} interval {} poll_ms {} reserve {} disk_quota {} probe {}",
                r.profile, r.cpu_floor, r.cpu_ceiling, r.memory_floor, r.memory_ceiling,
                r.ramp_step, r.ramp_interval_secs, r.poll_ms, r.reserve_percent, r.disk_quota,
                r.probe.kind
            ));
        }
        // A pinned binary that is not there is a config fault named
        // at load, not a mount that quietly finds the system stack
        // the pin exists to avoid. The mount checks again, because
        // the file can go between load and attempt.
        if let Some(p) = &r.fuse2fs_path {
            check_fuse2fs_path(p).map_err(|e| format!("governor-config: {e}"))?;
        }
        Ok(r)
    }
}

/// One presence observation. `unknown` never means idle.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Observation {
    /// `present|idle|absent|unknown`.
    pub state: String,
    /// Proven idle seconds, when idle.
    #[serde(default)]
    pub idle_secs: Option<u64>,
    /// Probe source name.
    #[serde(default)]
    pub source: String,
    /// Bounded reason (counts, never usernames or hosts).
    #[serde(default)]
    pub reason: String,
    /// Absent because every graphical session is locked (a desktop may
    /// ramp on this even though a missing session proves nothing).
    #[serde(default)]
    pub locked: bool,
}
impl Observation {
    fn new(state: &str, idle: Option<u64>, source: &str, reason: String) -> Self {
        Self {
            state: state.into(),
            idle_secs: idle,
            source: source.into(),
            reason: truncate_str(&clean_text(&reason), 300),
            locked: false,
        }
    }
    fn unknown(source: &str, reason: String) -> Self {
        Self::new("unknown", None, source, reason)
    }
}

/// Move the forked child into `cgroup` before exec, with only libc
/// calls and a stack buffer between fork and exec.
fn enter_cgroup(cmd: &mut Command, cgroup: &Path) -> Result<(), String> {
    let path = std::ffi::CString::new(cgroup.join("cgroup.procs").display().to_string())
        .map_err(|e| e.to_string())?;
    unsafe {
        cmd.pre_exec(move || {
            let fd = libc::open(path.as_ptr(), libc::O_WRONLY | libc::O_CLOEXEC);
            if fd < 0 {
                return Err(std::io::Error::last_os_error());
            }
            let (mut pid, mut buf, mut n) = (libc::getpid(), [0u8; 16], 0usize);
            while pid > 0 {
                buf[n] = b'0' + (pid % 10) as u8;
                pid /= 10;
                n += 1;
            }
            buf[..n].reverse();
            let ok = libc::write(fd, buf.as_ptr().cast(), n) == n as isize;
            let e = std::io::Error::last_os_error();
            libc::close(fd);
            if ok {
                Ok(())
            } else {
                Err(e)
            }
        });
    }
    Ok(())
}

/// Run argv without a shell, capped output, hard timeout. Pipes are
/// nonblocking and pumped here (the executor's shape), never read to
/// EOF in a thread: a `setsid` descendant holding stdout can delay
/// neither the child's exit nor the timeout.
fn run_capped(argv: &[String], timeout: Duration) -> Result<String, String> {
    run_capped_in(argv, timeout, None)
}
fn run_capped_in(
    argv: &[String],
    timeout: Duration,
    cgroup: Option<&Path>,
) -> Result<String, String> {
    run_capped_streams(argv, timeout, cgroup).map(|(out, _)| out)
}
/// `run_capped_in`, keeping stderr on success too: `fuse2fs -V`
/// prints its own version there and libfuse's on stdout, so a
/// stdout-only doctor line would name every version but the tool's.
fn run_capped_streams(
    argv: &[String],
    timeout: Duration,
    cgroup: Option<&Path>,
) -> Result<(String, String), String> {
    let mut cmd = Command::new(&argv[0]);
    cmd.args(&argv[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    if let Some(cg) = cgroup {
        enter_cgroup(&mut cmd, cg)?;
    }
    let mut child = cmd.spawn().map_err(|e| format!("{}: {e}", argv[0]))?;
    let (mut out, mut err) = (child.stdout.take().unwrap(), child.stderr.take().unwrap());
    for fd in [out.as_raw_fd(), err.as_raw_fd()] {
        unsafe {
            let f = libc::fcntl(fd, libc::F_GETFL);
            libc::fcntl(fd, libc::F_SETFL, f | libc::O_NONBLOCK);
        }
    }
    fn pump(r: &mut dyn Read, kept: &mut Vec<u8>) {
        let mut buf = [0u8; 8192];
        for _ in 0..64 {
            match r.read(&mut buf) {
                Ok(0) => return,
                Ok(n) => {
                    let room = (256 * 1024usize).saturating_sub(kept.len());
                    kept.extend_from_slice(&buf[..n.min(room)]);
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => return,
            }
        }
    }
    let (mut ob, mut eb) = (Vec::new(), Vec::new());
    let deadline = Instant::now() + timeout;
    let status = loop {
        pump(&mut out, &mut ob);
        pump(&mut err, &mut eb);
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) if Instant::now() >= deadline => {
                let pid = child.id() as i32;
                if pid > 1 {
                    unsafe { libc::kill(-pid, libc::SIGKILL) };
                }
                // Bounded reap: a task in uninterruptible sleep must
                // not stretch the call past its timeout either.
                let reap = Instant::now() + Duration::from_secs(1);
                while Instant::now() < reap && !matches!(child.try_wait(), Ok(Some(_))) {
                    std::thread::sleep(Duration::from_millis(5));
                }
                return Err(format!("{}: timeout {}ms", argv[0], timeout.as_millis()));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(5)),
            Err(e) => return Err(format!("{}: {e}", argv[0])),
        }
    };
    // Only bytes already in the pipes, not a wait for EOF.
    pump(&mut out, &mut ob);
    pump(&mut err, &mut eb);
    if status.success() {
        Ok((
            String::from_utf8_lossy(&ob).into_owned(),
            String::from_utf8_lossy(&eb).into_owned(),
        ))
    } else {
        Err(format!(
            "{}: {status}: {}",
            argv[0],
            truncate_str(&clean_text(&String::from_utf8_lossy(&eb)), 400)
        ))
    }
}

fn monotonic_us() -> u64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    ts.tv_sec as u64 * 1_000_000 + ts.tv_nsec as u64 / 1000
}

/// Pure loginctl verdict. No-TTY user sessions are ignored (they report
/// not-idle forever and would pin a devserver at its floor); a graphical
/// present wins; TTY idle is the device atime age the caller supplies.
fn sessions_verdict(
    text: &str,
    now_us: u64,
    uids: &[u64],
    idle_inhibitor: bool,
    tty_idle: &dyn Fn(&str) -> Option<u64>,
) -> Observation {
    if idle_inhibitor {
        return Observation::new("present", None, "login", "blocking idle inhibitor".into());
    }
    let (mut relevant, mut ignored_notty, mut idle_min, mut present) =
        (0u64, 0u64, None::<u64>, false);
    for block in text.split("\n\n") {
        let f: BTreeMap<&str, &str> = block.lines().filter_map(|l| l.split_once('=')).collect();
        if f.get("Class") != Some(&"user") || f.get("State") != Some(&"active") {
            continue;
        }
        let uid: u64 = f
            .get("User")
            .and_then(|s| s.parse().ok())
            .unwrap_or(u64::MAX);
        if !uids.is_empty() && !uids.contains(&uid) {
            continue;
        }
        let ty = f.get("Type").copied().unwrap_or("");
        if matches!(ty, "x11" | "wayland" | "mir") {
            relevant += 1;
            if f.get("LockedHint") == Some(&"yes") {
                idle_min = Some(idle_min.map_or(u64::MAX / 2, |m| m.min(u64::MAX / 2)));
            } else if f.get("IdleHint") == Some(&"yes") {
                let since: u64 = f
                    .get("IdleSinceHintMonotonic")
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(0);
                let secs = if since == 0 {
                    0
                } else {
                    now_us.saturating_sub(since) / 1_000_000
                };
                idle_min = Some(idle_min.map_or(secs, |m| m.min(secs)));
            } else {
                present = true;
            }
        } else if let Some(tty) = f.get("TTY").filter(|t| !t.is_empty()) {
            let valid = (tty
                .strip_prefix("pts/")
                .is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit())))
                || (tty
                    .strip_prefix("tty")
                    .is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit())));
            if !valid {
                present = true;
                relevant += 1;
                continue;
            }
            relevant += 1;
            match tty_idle(tty) {
                Some(secs) => idle_min = Some(idle_min.map_or(secs, |m| m.min(secs))),
                None => present = true, // unprovable TTY fails closed
            }
        } else {
            ignored_notty += 1;
        }
    }
    let counts = format!("relevant {relevant} ignored_notty {ignored_notty}");
    if present {
        Observation::new("present", None, "login", counts)
    } else if let Some(secs) = idle_min.filter(|s| *s < u64::MAX / 2) {
        Observation::new("idle", Some(secs), "login", counts)
    } else if relevant > 0 {
        let mut o = Observation::new("absent", None, "login", format!("all locked; {counts}"));
        o.locked = true;
        o
    } else {
        Observation::new("absent", None, "login", counts)
    }
}

/// Blocking idle inhibitor in a `busctl ListInhibitors` reply; a
/// reply of any other shape is an error, not an absence.
fn parse_inhibitor(text: &str) -> Result<bool, String> {
    let v: serde_json::Value =
        serde_json::from_str(text).map_err(|e| format!("malformed reply: {e}"))?;
    let rows = v["data"][0]
        .as_array()
        .ok_or("malformed reply: no inhibitor rows")?;
    Ok(rows.iter().any(|row| {
        row[0]
            .as_str()
            .is_some_and(|w| w.split(':').any(|x| x == "idle"))
            && row[3].as_str() == Some("block")
    }))
}

fn login_probe(r: &Resolved) -> Observation {
    let run = |a: &[&str]| {
        run_capped(
            &a.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
            Duration::from_secs(2),
        )
    };
    let list = match run(&["loginctl", "list-sessions", "--no-legend"]) {
        Ok(v) => v,
        Err(e) => return Observation::unknown("login", e),
    };
    // A blocking idle inhibitor is presence, and an unanswerable
    // query is unknown — never "no inhibitor" (that fails open).
    let inhibitor = match run(&[
        "busctl",
        "--system",
        "--json=short",
        "call",
        "org.freedesktop.login1",
        "/org/freedesktop/login1",
        "org.freedesktop.login1.Manager",
        "ListInhibitors",
    ])
    .and_then(|v| parse_inhibitor(&v))
    {
        Ok(v) => v,
        Err(e) => return Observation::unknown("login", format!("inhibitors: {e}")),
    };
    let ids: Vec<String> = list
        .lines()
        .filter_map(|l| l.split_whitespace().next())
        .filter(|i| safe_id(i))
        .map(str::to_string)
        .collect();
    if ids.len() > 256 {
        return Observation::unknown(
            "login",
            format!("{} sessions over the 256 probe bound", ids.len()),
        );
    }
    if ids.is_empty() {
        return if inhibitor {
            Observation::new("present", None, "login", "blocking idle inhibitor".into())
        } else {
            Observation::new("absent", None, "login", "no sessions".into())
        };
    }
    let mut argv: Vec<String> = ["loginctl", "show-session"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    argv.extend(ids);
    for p in [
        "Id",
        "User",
        "Type",
        "Class",
        "State",
        "TTY",
        "Active",
        "IdleHint",
        "IdleSinceHintMonotonic",
        "LockedHint",
        "Service",
        "Remote",
    ] {
        argv.push("-p".into());
        argv.push(p.into());
    }
    let text = match run_capped(&argv, Duration::from_secs(2)) {
        Ok(v) => v,
        Err(e) => return Observation::unknown("login", e),
    };
    sessions_verdict(&text, monotonic_us(), &r.presence_uids, inhibitor, &|tty| {
        std::fs::metadata(format!("/dev/{tty}"))
            .and_then(|m| m.accessed())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .map(|d| d.as_secs())
    })
}

fn json_observation(text: &str, source: &str) -> Observation {
    match serde_json::from_str::<Observation>(text.trim()) {
        Ok(mut o) if matches!(o.state.as_str(), "present" | "idle" | "absent") => {
            if o.source.is_empty() {
                o.source = source.into();
            }
            o.source = truncate_str(&clean_text(&o.source), 64);
            o.reason = truncate_str(&clean_text(&o.reason), 300);
            if o.state == "idle" && o.idle_secs.is_none() {
                Observation::unknown(source, "idle without idle_secs".into())
            } else {
                o
            }
        }
        Ok(o) => Observation::unknown(source, format!("bad state {:?}", o.state)),
        Err(e) => Observation::unknown(source, format!("malformed observation: {e}")),
    }
}

/// Take one presence observation; every error is `unknown`.
pub fn probe(r: &Resolved) -> Observation {
    match r.probe.kind.as_str() {
        "file" => {
            let path = r.probe.path.as_ref().unwrap();
            let age = std::fs::metadata(path)
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.elapsed().ok());
            match age {
                Some(a) if a.as_secs() > r.probe_max_age_secs => Observation::unknown(
                    "file",
                    format!("stale {}s over {}s", a.as_secs(), r.probe_max_age_secs),
                ),
                Some(_) => match std::fs::read_to_string(path) {
                    Ok(t) if t.len() <= 4096 => json_observation(&t, "file"),
                    Ok(_) => Observation::unknown("file", "observation too large".into()),
                    Err(e) => Observation::unknown("file", e.to_string()),
                },
                None => Observation::unknown("file", format!("{} unreadable", path.display())),
            }
        }
        "command" => {
            let t = Duration::from_millis(r.probe.timeout_ms.unwrap_or(2000).clamp(50, 10_000));
            match run_capped(&r.probe.argv, t) {
                Ok(v) => json_observation(&v, "command"),
                Err(e) => Observation::unknown("command", e),
            }
        }
        _ => login_probe(r),
    }
}

/// Pure ramp/shed machine. Time is caller-supplied monotonic ms.
#[derive(Debug, Clone)]
struct Machine {
    cpu: u64,
    memory: u64,
    last_step_ms: Option<u64>,
    unknown: u64,
    absent_since_ms: Option<u64>,
}
impl Machine {
    fn new(r: &Resolved) -> Self {
        Self {
            cpu: r.cpu_floor,
            memory: r.memory_floor,
            last_step_ms: None,
            unknown: 0,
            absent_since_ms: None,
        }
    }
    fn floor(&mut self, r: &Resolved) {
        self.cpu = r.cpu_floor;
        self.memory = r.memory_floor;
        self.last_step_ms = None;
    }
    /// Returns (state, reason). Present and a third unknown shed in this
    /// tick, with no return debounce; external load only blocks stepping.
    fn tick(
        &mut self,
        r: &Resolved,
        now_ms: u64,
        o: &Observation,
        external: u64,
    ) -> (String, String) {
        let idle_secs = match o.state.as_str() {
            "present" => {
                self.unknown = 0;
                self.absent_since_ms = None;
                self.floor(r);
                return (
                    if r.cpu_floor == 0 {
                        "frozen".into()
                    } else {
                        "foreground".into()
                    },
                    format!("present: {}", o.reason),
                );
            }
            "unknown" => {
                self.unknown += 1;
                if self.unknown >= 3 {
                    self.floor(r);
                    return (
                        "unknown-floor".into(),
                        format!("probe unknown x{}: {}", self.unknown, o.reason),
                    );
                }
                return (
                    "unknown-hold".into(),
                    format!("probe unknown x{}: {}", self.unknown, o.reason),
                );
            }
            "absent" => {
                self.unknown = 0;
                if !r.allow_absent && !o.locked {
                    self.floor(r);
                    return (
                        "foreground".into(),
                        "no session and absent-idle refused".into(),
                    );
                }
                let since = *self.absent_since_ms.get_or_insert(now_ms);
                now_ms.saturating_sub(since) / 1000
            }
            _ => {
                self.unknown = 0;
                self.absent_since_ms = None;
                o.idle_secs.unwrap_or(0)
            }
        };
        if idle_secs < r.idle_after_secs {
            self.floor(r);
            return (
                "idle-wait".into(),
                format!("idle {idle_secs}s of {}s", r.idle_after_secs),
            );
        }
        if self.cpu >= r.cpu_ceiling && self.memory >= r.memory_ceiling {
            return ("ceiling".into(), format!("idle {idle_secs}s"));
        }
        let due = self
            .last_step_ms
            .is_none_or(|t| now_ms.saturating_sub(t) >= r.ramp_interval_secs * 1000);
        if !due {
            return (
                "ramping".into(),
                format!("idle {idle_secs}s, next step pending"),
            );
        }
        if external > r.external_block {
            return (
                "ramping".into(),
                format!(
                    "ramp_blocked=external_cpu {external}% over {}%",
                    r.external_block
                ),
            );
        }
        self.cpu = (self.cpu + r.ramp_step).min(r.cpu_ceiling);
        self.memory = (self.memory + r.ramp_step).min(r.memory_ceiling);
        self.last_step_ms = Some(now_ms);
        (
            if self.cpu >= r.cpu_ceiling && self.memory >= r.memory_ceiling {
                "ceiling".into()
            } else {
                "ramping".into()
            },
            format!(
                "idle {idle_secs}s, stepped to {}%/{}%",
                self.cpu, self.memory
            ),
        )
    }
}

/// `cpu.max` for millicores. The kernel minimum quota is 1000 us, so
/// 1-9 millicores take a 1 s period rather than silently becoming 10;
/// the rest take 100 ms. Zero is frozen payloads plus 10 millicores,
/// so a job's storage daemon can still serve artifact collection.
/// Per-CPU bandwidth slices can overrun a cap somewhat with many
/// burners; the measured test records by how much.
fn cpu_max(milli: u64) -> String {
    match milli {
        0 => "1000 100000".into(),
        1..=9 => format!("{} 1000000", milli * 1000),
        _ => format!("{} 100000", milli * 100),
    }
}
/// Write only on change: rewriting `cpu.max` every poll tick resets the
/// CFS period and grants fresh quota (measured: a 2-core cap ran at
/// 3.0 cores, throttled_usec 0).
fn cg_write_changed(p: &Path, v: &str) -> Result<(), String> {
    if cg_read(p) == v {
        Ok(())
    } else {
        cg_write(p, v)
    }
}
fn cg_read(p: &Path) -> String {
    std::fs::read_to_string(p)
        .unwrap_or_default()
        .trim()
        .to_string()
}
fn cg_write(p: &Path, v: &str) -> Result<(), String> {
    std::fs::write(p, v).map_err(|e| format!("governor-cgroup: write {} {v:?}: {e}", p.display()))
}
fn cg_write_readback(p: &Path, v: &str) -> Result<(), String> {
    cg_write(p, v)?;
    let got = cg_read(p);
    if got == v {
        Ok(())
    } else {
        Err(format!(
            "governor-cgroup: {} readback {got:?}, wrote {v:?}",
            p.display()
        ))
    }
}
fn populated(p: &Path) -> bool {
    cg_read(&p.join("cgroup.events"))
        .lines()
        .any(|l| l == "populated 1")
}
fn child_cgroups(p: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(p)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|c| c.is_dir())
        .collect();
    v.sort();
    v
}
/// The payload of a job root: every child except `storage`. The root
/// is exported as a delegated cgroup, so a nested tool migrates its
/// coordinator and steps into a sibling of the `supervisor` leaf;
/// aiming freeze, kill, or populated at the leaf alone would prove
/// custody of an empty directory while that work kept running.
fn payload_cgroups(root: &Path) -> Vec<PathBuf> {
    child_cgroups(root)
        .into_iter()
        .filter(|c| c.file_name().is_none_or(|n| n != "storage"))
        .collect()
}
fn payload_populated(root: &Path) -> bool {
    payload_cgroups(root).iter().any(|c| populated(c))
}
/// Freeze the whole payload and prove it: the leaf first, then every
/// enumerated child, re-enumerating until the set is stable and each
/// populated child reports `frozen 1`. A child created between two
/// enumerations is frozen by the next pass; once every populated
/// child is frozen, nothing in the payload can create another.
fn freeze_payload(root: &Path, bound: Duration) -> Result<(), String> {
    let leaf = root.join("supervisor");
    if leaf.exists() {
        cg_write(&leaf.join("cgroup.freeze"), "1")?;
    }
    let deadline = Instant::now() + bound;
    loop {
        let children = payload_cgroups(root);
        for c in &children {
            if c.exists() {
                if let Err(e) = cg_write(&c.join("cgroup.freeze"), "1") {
                    if c.exists() {
                        return Err(e);
                    }
                }
            }
        }
        let proven = children.iter().all(|c| {
            !populated(c)
                || cg_read(&c.join("cgroup.events"))
                    .lines()
                    .any(|l| l == "frozen 1")
        });
        if proven && payload_cgroups(root) == children {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(format!(
                "governor-cgroup: frozen 1 unproven for payload under {} ({:?})",
                root.display(),
                children
                    .iter()
                    .map(|p| p.display().to_string())
                    .collect::<Vec<_>>()
            ));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}
fn thaw_tree(p: &Path) -> Result<(), String> {
    if p.exists() {
        cg_write(&p.join("cgroup.freeze"), "0")?;
    }
    for c in child_cgroups(p) {
        thaw_tree(&c)?;
    }
    Ok(())
}
/// Kill split-container payloads before their runtime, and give the
/// runtime a bounded chance to leave on its own. Killing conmon and
/// the container init in one `cgroup.kill` leaves nobody whose job
/// it is to reap the init or record its exit: under a supervisor
/// that is a child subreaper and rightly reaps only adoptees it can
/// identify (a validation runner, whose step cgroup the farmd scope
/// is a sibling of), the init stays a zombie, Podman reads its pid
/// as still running, and `rm -f` spends its stop grace on SIGTERM
/// and SIGKILL to a dead process, then refuses — custody unproven
/// over a cgroup already proven empty, deterministic (reproduced
/// solo under a holding subreaper: guest and conmon zombies, the
/// same refusal and busy overlay/shm mounts). Payload first is the
/// same SIGKILL, by cgroup, with no graceful `podman stop` asked
/// for and no cooperation needed for the kill itself: conmon then
/// reaps the init, records the exit, and runs its cleanup while the
/// storage daemon still serves the bind. Only the wait is bounded
/// (all roots killed first, so a successor's jobs drain in
/// parallel); a wedged or already-dead runtime falls through to
/// the whole-payload kill that follows, and inspect still decides
/// custody, fail-closed. Host jobs have no such child and pay
/// nothing.
fn kill_container_payloads_first(roots: &[PathBuf]) {
    let mut leaves = vec![];
    for root in roots {
        let leaf = root.join("supervisor");
        let containers = |leaf: &Path| {
            child_cgroups(leaf)
                .into_iter()
                .filter(|c| {
                    c.file_name()
                        .is_some_and(|n| n.to_string_lossy().starts_with("libpod-payload-"))
                        && populated(c)
                })
                .collect::<Vec<_>>()
        };
        if containers(&leaf).is_empty() {
            continue;
        }
        // Freeze stable first, as the whole-payload kill does, then
        // re-enumerate: a container created between the two looks
        // is killed here, not left running beside a dead runtime.
        // Best effort: an unprovable freeze (D-state) still gets
        // the kill, and the loop after this re-enumerates.
        let _ = freeze_payload(root, Duration::from_secs(1));
        for c in containers(&leaf) {
            let _ = cg_write(&c.join("cgroup.kill"), "1");
        }
        for c in payload_cgroups(root) {
            let _ = thaw_tree(&c);
        }
        leaves.push(leaf);
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    while leaves.iter().any(|l| populated(l)) && Instant::now() < deadline {
        // A governor tick that had already cloned the registered
        // roots when this job was unregistered can refreeze the
        // leaf once; the payload is already SIGKILLed, so thawing
        // again frees only the runtime's exit work. On a frozen
        // desktop the aggregate is 10 millicores and conmon's
        // cleanup may not finish inside the bound — the reap and
        // the recorded exit, which come first, are what removal
        // needs, and the whole-payload kill follows either way.
        for l in &leaves {
            let _ = thaw_tree(l);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}
/// Remove a cgroup and every descendant, deepest first: an empty
/// nested run must not leak its job root.
fn remove_cgroup_tree(p: &Path) -> bool {
    for c in child_cgroups(p) {
        remove_cgroup_tree(&c);
    }
    std::fs::remove_dir(p).is_ok() || !p.exists()
}
fn own_cgroup() -> Result<PathBuf, String> {
    let text = std::fs::read_to_string("/proc/self/cgroup").map_err(|e| e.to_string())?;
    let rel = text
        .lines()
        .find_map(|l| l.strip_prefix("0::"))
        .ok_or("governor-scope-unavailable: not cgroup v2")?;
    Ok(PathBuf::from("/sys/fs/cgroup").join(rel.trim_start_matches('/')))
}
fn meminfo(key: &str) -> u64 {
    std::fs::read_to_string("/proc/meminfo")
        .unwrap_or_default()
        .lines()
        .find_map(|l| l.strip_prefix(key))
        .and_then(|v| v.split_whitespace().next()?.parse::<u64>().ok())
        .unwrap_or(0)
        * 1024
}
/// Worker base: configured, clamped by the host and every ancestor cap,
/// so a small config never becomes 90% of a huge box and an enclosing
/// slot cap is never escaped in the arithmetic either.
pub fn base(cfg_milli: u64, cfg_memory: u64, from: &Path) -> (u64, u64, Vec<String>) {
    let online = std::thread::available_parallelism()
        .map(|n| n.get() as u64)
        .unwrap_or(1);
    let (mut milli, mut memory) = (cfg_milli.min(online * 1000), cfg_memory);
    let total = meminfo("MemTotal:");
    if total > 0 {
        memory = memory.min(total);
    }
    let mut notes = vec![format!("online {online} cpus, MemTotal {total}")];
    let root = Path::new("/sys/fs/cgroup");
    let mut p = Some(from);
    while let Some(dir) = p {
        if !dir.starts_with(root) {
            break;
        }
        let cpu = cg_read(&dir.join("cpu.max"));
        if let Some((q, per)) = cpu.split_once(' ') {
            if let (Ok(q), Ok(per)) = (q.parse::<u64>(), per.trim().parse::<u64>()) {
                if per > 0 && q * 1000 / per < milli {
                    milli = q * 1000 / per;
                    notes.push(format!("ancestor cpu.max clamps to {milli} millicores"));
                }
            }
        }
        if let Ok(m) = cg_read(&dir.join("memory.max")).parse::<u64>() {
            if m < memory {
                memory = m;
                notes.push(format!("ancestor memory.max clamps to {m}"));
            }
        }
        if let Some(w) =
            cpuset::parse(&cg_read(&dir.join("cpuset.cpus.effective"))).map(|c| c.len() as u64)
        {
            if w * 1000 < milli {
                milli = w * 1000;
                notes.push(format!("ancestor cpuset clamps to {w} cpus"));
            }
        }
        if dir == root {
            break;
        }
        p = dir.parent();
    }
    (milli, memory, notes)
}

/// Controllers a governed scope must carry. `cpuset` only where a
/// profile opted in (see `cpuset`): then a delegation without it
/// refuses by name like any other missing controller, never a
/// silently unpinned job — and where nobody asked, the default
/// quota needs no cpuset controller at all.
fn controllers(cpuset: bool) -> &'static [&'static str] {
    if cpuset {
        &["cpuset", "cpu", "memory", "pids"]
    } else {
        &["cpu", "memory", "pids"]
    }
}
fn enable_controllers(dir: &Path, cpuset: bool) -> Result<(), String> {
    for c in controllers(cpuset) {
        cg_write(&dir.join("cgroup.subtree_control"), &format!("+{c}"))?;
    }
    let got = cg_read(&dir.join("cgroup.subtree_control"));
    if controllers(cpuset)
        .iter()
        .all(|c| got.split_whitespace().any(|x| x == *c))
    {
        Ok(())
    } else {
        Err(format!(
            "governor-scope-unavailable: controllers {got:?} in {}",
            dir.display()
        ))
    }
}

/// Aggregate `memory.max`: the target, but never below the admitted
/// declared sum. Resident memory is the wrong floor — a job admitted
/// at 90% and resident at 85% (or still in setup, or frozen) may grow
/// inside its declaration after a shed, and per-job caps already bound
/// the sum of that growth. `memory.high` takes the same floor: with swap
/// off, anonymous growth over `memory.high` stalls in reclaim for
/// minutes (measured), which would break the declaration without an OOM.
/// Shedding is therefore admission-only until declarations fall. Rounded up to a
/// page so readback never trims a declaration.
fn memory_cap(target: u64, declared: u64) -> u64 {
    target.max(declared).div_ceil(4096) * 4096
}

/// The live governor: scope, caps, registry, published snapshot.
pub struct Runtime {
    /// Resolved config.
    pub r: Resolved,
    /// Base CPU millicores.
    pub base_milli: u64,
    /// Base memory bytes.
    pub base_memory: u64,
    scope: PathBuf,
    jobs: PathBuf,
    state_dir: PathBuf,
    snapshot: Mutex<GovernorAd>,
    /// Job roots with their payload leaves (custody is per root).
    registered: Mutex<Vec<(PathBuf, PathBuf)>>,
    /// Admitted (memory, millicores) declarations by (job, generation), from
    /// admission — before setup, cgroup, or spawn — until the attempt's
    /// accounting is released. Held across every aggregate
    /// `memory.max` write, so a shed and an admission cannot interleave
    /// into a cap below a declaration.
    declared: Mutex<BTreeMap<(String, u64), (u64, u64)>>,
    /// Some profile opted into a cpuset, so the scope carries the
    /// controller; jobs that did not still write no set.
    cpuset: bool,
    _lock: std::fs::File,
}

impl Runtime {
    fn ad(
        &self,
        (cpu, memory): (u64, u64),
        state: &str,
        o: &Observation,
        external: u64,
        shedding: bool,
        reason: String,
    ) -> GovernorAd {
        GovernorAd {
            profile: self.r.profile.clone(),
            state: state.into(),
            presence: o.state.clone(),
            source: truncate_str(&o.source, 64),
            cpu_percent: cpu,
            memory_percent: memory,
            envelope_cpu_millicores: self.base_milli * cpu / 100,
            envelope_memory_bytes: self.base_memory * memory / 100,
            frozen: cpu == 0,
            memory_shedding: shedding,
            external_cpu_percent: external.min(100),
            disk_quota: self.r.disk_quota.clone(),
            reason: truncate_str(&clean_text(&reason), 500),
        }
    }
    /// Current advertised level.
    pub fn snapshot(&self) -> GovernorAd {
        self.snapshot.lock().unwrap().clone()
    }
    /// Ceiling totals to advertise statically.
    pub fn ceiling(&self) -> (u64, u64) {
        (
            self.base_milli * self.r.cpu_ceiling / 100,
            self.base_memory * self.r.memory_ceiling / 100,
        )
    }
    fn publish(&self, ad: GovernorAd) {
        *self.snapshot.lock().unwrap() = ad.clone();
        let mut v = serde_json::to_value(&ad).unwrap();
        v["published_ms"] = serde_json::json!(now_ms());
        v["cgroup"] = serde_json::json!(self.scope.display().to_string());
        v["jobs_cgroup"] = serde_json::json!(self.jobs.display().to_string());
        v["base_cpu_millicores"] = serde_json::json!(self.base_milli);
        v["base_memory_bytes"] = serde_json::json!(self.base_memory);
        let _ = atomic_write(
            &self.state_dir.join("governor.json"),
            serde_json::to_string_pretty(&v).unwrap().as_bytes(),
        );
    }
    /// Free memory for admission: envelope, and what the host actually
    /// has above its reserve once declared-but-unresident work grows.
    pub fn free_memory(&self, declared_used: u64) -> u64 {
        let ad = self.snapshot();
        let current: u64 = cg_read(&self.jobs.join("memory.current"))
            .parse()
            .unwrap_or(0);
        let reserve = meminfo("MemTotal:") * self.r.reserve_percent / 100;
        let host = meminfo("MemAvailable:")
            .saturating_sub(reserve)
            .saturating_sub(declared_used.saturating_sub(current));
        ad.envelope_memory_bytes
            .saturating_sub(declared_used)
            .min(host)
    }
    /// Record an admitted declaration and raise aggregate `memory.max`
    /// to cover the declared sum before the attempt can spawn, under
    /// the same lock `apply_caps` writes under: whichever of a shed and
    /// this admission runs second sees the other.
    pub fn declare(&self, key: (String, u64), bytes: u64, millicores: u64) -> Result<(), String> {
        let mut declared = self.declared.lock().unwrap();
        // Recheck CPU and memory against the published envelope (and
        // host-available memory) under this lock, which `apply_caps`
        // holds across every cap write: a claim admitted against the
        // old snapshot either landed here first (and the shed sees it)
        // or is refused now, never admitted over the floor in either
        // resource.
        let (memory, cpu) = declared.values().fold((0u64, 0u64), |(m, c), (b, n)| {
            (m.saturating_add(*b), c.saturating_add(*n))
        });
        let envelope = self.snapshot();
        if cpu.saturating_add(millicores) > envelope.envelope_cpu_millicores {
            return Err(format!(
                "governor-shed: declared cpu {} + {millicores} millicores over the published envelope {}",
                cpu, envelope.envelope_cpu_millicores
            ));
        }
        if bytes > self.free_memory(memory) {
            return Err(format!(
                "governor-shed: declared memory {memory} + {bytes} over the published envelope or host-available memory"
            ));
        }
        let sum = memory.saturating_add(bytes);
        for name in ["memory.max", "memory.high"] {
            let now: u64 = cg_read(&self.jobs.join(name)).parse().unwrap_or(0);
            if memory_cap(0, sum) > now {
                cg_write_changed(
                    &self.jobs.join(name),
                    &memory_cap(0, sum).max(4096).to_string(),
                )?;
            }
        }
        declared.insert(key, (bytes, millicores));
        Ok(())
    }
    /// Drop a declaration whose accounting was released; the next tick
    /// lowers the aggregate cap.
    pub fn release_declared(&self, key: &(String, u64)) {
        // A payload still registered is unproven (a panic path can
        // leave one): its declaration stays, or the next tick could
        // cap the aggregate below a live job.
        let root = format!("job-{}-g{}", key.0, key.1);
        if self
            .registered
            .lock()
            .unwrap()
            .iter()
            .any(|(p, _)| p.file_name().is_some_and(|n| n == root.as_str()))
        {
            return;
        }
        self.declared.lock().unwrap().remove(key);
    }
    fn apply_caps(&self, cpu: u64, memory: u64) -> Result<bool, String> {
        // The declared lock across CPU and memory alike: an admission
        // rechecking under it cannot interleave with either cap.
        let declared = self.declared.lock().unwrap();
        let milli = self.base_milli * cpu / 100;
        cg_write_changed(&self.jobs.join("cpu.max"), &cpu_max(milli))?;
        if cg_read(&self.jobs.join("cpu.max")) != cpu_max(milli) {
            return Err("governor-cgroup: cpu.max readback".into());
        }
        cg_write_changed(
            &self.jobs.join("cpu.weight"),
            &self.r.cpu_weight.to_string(),
        )?;
        cg_write_changed(&self.jobs.join("memory.swap.max"), "0")?;
        let target = self.base_memory * memory / 100;
        // Both memory limits at the declared
        // floor (see `memory_cap`); one page at a zero target with
        // nothing declared, so readback is stable.
        let declared: u64 = declared
            .values()
            .fold(0u64, |n, (b, _)| n.saturating_add(*b));
        for name in ["memory.max", "memory.high"] {
            cg_write_changed(
                &self.jobs.join(name),
                &memory_cap(target, declared).max(4096).to_string(),
            )?;
        }
        let current: u64 = cg_read(&self.jobs.join("memory.current"))
            .parse()
            .unwrap_or(0);
        // Shedding until the declarations (and what is resident) fall
        // to the target, not merely until resident happens to dip.
        Ok(declared > target || current > target)
    }
    /// Freeze or thaw every job's whole payload (all root children
    /// except `storage`, nested delegated runs included) — never a
    /// job root, whose storage daemon must keep serving — collecting
    /// every error, and proving `frozen 1` before claiming it.
    fn freeze(&self, frozen: bool) -> Result<(), String> {
        let roots: Vec<PathBuf> = self
            .registered
            .lock()
            .unwrap()
            .iter()
            .map(|(root, _)| root.clone())
            .collect();
        let mut errors = Vec::new();
        for root in &roots {
            if !root.exists() {
                continue;
            }
            if frozen {
                if let Err(e) = freeze_payload(root, Duration::from_secs(2)) {
                    errors.push(e);
                }
            } else {
                for c in payload_cgroups(root) {
                    // Direct children only: freezing one froze its
                    // descendants hierarchically, and a nested tool's
                    // own frozen steps are its business.
                    if c.exists() {
                        if let Err(e) = cg_write(&c.join("cgroup.freeze"), "0") {
                            errors.push(e);
                        }
                    }
                }
            }
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors.join("; "))
        }
    }
}

/// One job's cgroup root, payload leaf, and storage leaf. The disk
/// daemon lives in `storage` — inside the per-job and aggregate caps,
/// never frozen or payload-killed, so artifacts stay readable and a
/// dead worker's successor kills it with `jobs/` instead of finding a
/// populated supervisor forever.
pub struct JobCgroup {
    /// Job root (declared caps).
    pub root: PathBuf,
    /// Payload leaf the trampoline enters (custody aims at the root's children).
    pub leaf: PathBuf,
    /// Storage leaf (the FUSE daemon; mkfs is supervisor setup).
    pub storage: PathBuf,
    runtime: Arc<Runtime>,
}
/// Read what counters a cgroup root offers.
pub fn read_peaks(root: &Path) -> Option<crate::Peaks> {
    let n = |f: &str| cg_read(&root.join(f)).trim().parse().ok();
    let p = crate::Peaks {
        memory_bytes: n("memory.peak"),
        pids: n("pids.peak"),
        cpu_usec: cg_read(&root.join("cpu.stat"))
            .lines()
            .find_map(|l| l.strip_prefix("usage_usec "))
            .and_then(|v| v.trim().parse().ok()),
    };
    (p.memory_bytes.is_some() || p.pids.is_some() || p.cpu_usec.is_some()).then_some(p)
}
impl JobCgroup {
    /// Root peaks; None where no counter can be read, never a guessed zero.
    pub fn peaks(&self) -> Option<crate::Peaks> {
        read_peaks(&self.root)
    }
    /// `memory.events oom_kill` so far.
    pub fn oom_kills(&self) -> u64 {
        cg_read(&self.root.join("memory.events"))
            .lines()
            .find_map(|l| l.strip_prefix("oom_kill "))
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(0)
    }
    /// Kill the whole payload and prove empty: freeze it stable
    /// first (so nothing migrates or spawns between enumeration and
    /// the kill), `cgroup.kill` every child except `storage`, then
    /// thaw so the SIGKILLs land; repeat until no child is populated
    /// or the bound passes. Includes `setsid` descendants and nested
    /// delegated runs, unlike a process group; the storage daemon
    /// survives for artifact collection.
    pub fn kill(&self) -> (bool, String) {
        // Unregistered for the kill: the governor tick refreezes
        // every registered payload on a frozen desktop, which
        // would freeze conmon between the payload's death and its
        // reap (measured: the frozen cancel kept the zombie). The
        // job root's caps and the aggregate still bind; a payload
        // not proven gone is registered again below, so the
        // governor keeps freezing it while its slot is held.
        self.runtime
            .registered
            .lock()
            .unwrap()
            .retain(|(p, _)| p != &self.root);
        kill_container_payloads_first(std::slice::from_ref(&self.root));
        let deadline = Instant::now() + Duration::from_secs(5);
        while payload_populated(&self.root) && Instant::now() < deadline {
            // Best effort: an unprovable freeze (D-state) still gets
            // the kill below, and the loop re-enumerates.
            let bound = deadline
                .saturating_duration_since(Instant::now())
                .min(Duration::from_secs(1));
            let _ = freeze_payload(&self.root, bound);
            let children = payload_cgroups(&self.root);
            for c in &children {
                let _ = cg_write(&c.join("cgroup.kill"), "1");
            }
            for c in &children {
                let _ = thaw_tree(c);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let gone = !payload_populated(&self.root);
        if !gone {
            let mut registered = self.runtime.registered.lock().unwrap();
            if !registered.iter().any(|(p, _)| p == &self.root) {
                registered.push((self.root.clone(), self.leaf.clone()));
            }
        }
        (
            gone,
            format!(
                "cgroup.kill payload under {}; populated=0: {gone}; oom_kill {}",
                self.root.display(),
                self.oom_kills()
            ),
        )
    }
    /// Whether anything still lives in the payload (nested runs
    /// included, the storage daemon excluded).
    pub fn populated(&self) -> bool {
        payload_populated(&self.root)
    }
    /// Unregister, kill whatever the attempt left (a storage daemon
    /// whose unmount failed included), remove the whole tree — only
    /// once the payload is proven empty. An unproven payload (D-state
    /// on stuck storage) stays registered, so the governor keeps
    /// freezing it while its slot is held, never thawed and forgotten.
    fn cleanup(&self) {
        if self.populated() {
            self.kill(); // a panic path may leave a live payload
        }
        if self.populated() {
            eprintln!(
                "farmd governor: payload under {} still populated; keeping it registered until restart",
                self.root.display()
            );
            return;
        }
        self.runtime
            .registered
            .lock()
            .unwrap()
            .retain(|(p, _)| p != &self.root);
        let _ = thaw_tree(&self.root);
        let _ = cg_write(&self.root.join("cgroup.kill"), "1");
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if remove_cgroup_tree(&self.root) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}
impl Drop for JobCgroup {
    /// Declare the disk guard after this one in the attempt, so the
    /// unmount runs before this kill on every exit path.
    fn drop(&mut self) {
        self.cleanup();
    }
}

impl Runtime {
    /// Create and cap a job cgroup before spawn, from its declaration
    /// and the CPU set admission allocated where the profile opted
    /// in (`None`, the default, writes no set: quota only here, the
    /// thread caps at spawn).
    pub fn create_job(
        self: &Arc<Self>,
        job_id: &str,
        generation: u64,
        res: &Resources,
        cpus: Option<&[u32]>,
    ) -> Result<JobCgroup, String> {
        if cpus.is_some_and(<[u32]>::is_empty) {
            return Err("cpuset-unavailable: governed job allocated no CPUs".into());
        }
        if cpus.is_some() && !self.cpuset {
            return Err("cpuset-unavailable: scope started without the cpuset controller".into());
        }
        let root = self.jobs.join(format!("job-{job_id}-g{generation}"));
        let leaf = root.join("supervisor");
        let storage = root.join("storage");
        std::fs::create_dir(&root)
            .map_err(|e| format!("governor-cgroup: {}: {e}", root.display()))?;
        let setup = (|| -> Result<(), String> {
            // 700, read back like every other value here: a delegated
            // payload is 777 inside, and ancestry is the whole
            // boundary, so a failure that left the umask default in
            // place must refuse the job rather than carry on. Inside
            // the setup closure, so the refusal removes the root it
            // couldn't make safe instead of leaking it.
            {
                use std::os::unix::fs::PermissionsExt as _;
                std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700))
                    .map_err(|e| format!("job-cgroup-mode: {e}"))?;
                if std::fs::metadata(&root)
                    .map_err(|e| e.to_string())?
                    .permissions()
                    .mode()
                    & 0o777
                    != 0o700
                {
                    return Err("job-cgroup-mode: root mode wrong".into());
                }
            }
            enable_controllers(&root, self.cpuset)?;
            std::fs::create_dir(&leaf).map_err(|e| e.to_string())?;
            std::fs::create_dir(&storage).map_err(|e| e.to_string())?;
            cg_write_readback(&root.join("cpu.max"), &cpu_max(res.millicores()))?;
            // The opt-in visible width beside the quota, on the
            // root so the payload, nested delegated runs, and the
            // storage daemon share it as they share every other
            // declared cap. Effective readback, parsed rather than
            // string-compared (the kernel renders ranges): a set an
            // ancestor has since narrowed away must refuse, not run
            // trimmed. No set writes nothing, even where a pinned
            // neighbour made the controller available.
            if let Some(cpus) = cpus {
                cg_write(&root.join("cpuset.cpus"), &cpuset::render(cpus))?;
                let effective = cpuset::parse(&cg_read(&root.join("cpuset.cpus.effective")));
                if effective.as_deref() != Some(cpus) {
                    return Err(format!(
                        "governor-cgroup: cpuset.cpus.effective {:?}, allocated {}",
                        cg_read(&root.join("cpuset.cpus.effective")),
                        cpuset::render(cpus)
                    ));
                }
            }
            cg_write(
                &root.join("memory.max"),
                &res.memory_bytes.max(4096).to_string(),
            )?;
            cg_write_readback(&root.join("memory.swap.max"), "0")?;
            // Payload only: a group OOM at the root would take the
            // storage daemon and the artifacts with it.
            cg_write(&leaf.join("memory.oom.group"), "1")?;
            cg_write_readback(&root.join("pids.max"), &self.r.pids_per_job.to_string())?;
            Ok(())
        })();
        if let Err(e) = setup {
            let _ = std::fs::remove_dir(&leaf);
            let _ = std::fs::remove_dir(&storage);
            let _ = std::fs::remove_dir(&root);
            return Err(e);
        }
        self.registered
            .lock()
            .unwrap()
            .push((root.clone(), leaf.clone()));
        if self.snapshot().frozen {
            if let Err(e) = cg_write(&leaf.join("cgroup.freeze"), "1") {
                self.registered.lock().unwrap().retain(|(p, _)| p != &root);
                let _ = std::fs::remove_dir(&leaf);
                let _ = std::fs::remove_dir(&storage);
                let _ = std::fs::remove_dir(&root);
                return Err(e);
            }
        }
        Ok(JobCgroup {
            root,
            leaf,
            storage,
            runtime: self.clone(),
        })
    }
}

/// External CPU sampler: host busy minus farm usage, percent of online.
/// Load is not presence; this only blocks stepping up.
#[derive(Default)]
struct External {
    at: Option<Instant>,
    busy_us: u64,
    farm_us: u64,
    percent: u64,
}
/// Whole-host busy ticks and online CPUs from `/proc/stat` itself.
/// `available_parallelism` is clamped by cgroup quota and affinity, so
/// dividing host busy time by it reads a 4-core slot cap on a 128-core
/// box as 32x the external load and the ramp never steps. Guest and
/// guest-nice are already inside user and nice, never added again.
fn proc_stat(stat: &str) -> Option<(u64, u64)> {
    let fields: Vec<u64> = stat
        .lines()
        .find(|l| l.starts_with("cpu "))?
        .split_whitespace()
        .skip(1)
        .map(|v| v.parse().ok())
        .collect::<Option<Vec<_>>>()?;
    if fields.len() < 8 {
        return None;
    }
    // user nice system idle iowait irq softirq steal [guest guest_nice]
    let busy = fields[..8]
        .iter()
        .sum::<u64>()
        .saturating_sub(fields[3] + fields[4]);
    let online = stat
        .lines()
        .filter(|l| {
            l.split_whitespace().next().is_some_and(|n| {
                n.strip_prefix("cpu")
                    .is_some_and(|d| !d.is_empty() && d.chars().all(|c| c.is_ascii_digit()))
            })
        })
        .count() as u64;
    (online > 0).then_some((busy, online))
}
impl External {
    fn sample(&mut self, jobs: &Path) -> u64 {
        let stat = std::fs::read_to_string("/proc/stat").unwrap_or_default();
        let Some((busy, online)) = proc_stat(&stat) else {
            return self.percent;
        };
        let tck = unsafe { libc::sysconf(libc::_SC_CLK_TCK) }.max(1) as u64;
        let busy_us = busy * 1_000_000 / tck;
        let farm_us: u64 = cg_read(&jobs.join("cpu.stat"))
            .lines()
            .find_map(|l| l.strip_prefix("usage_usec "))
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(0);
        let now = Instant::now();
        if let Some(at) = self.at {
            let elapsed = now.duration_since(at).as_micros() as u64;
            if elapsed < 500_000 {
                return self.percent;
            }
            self.percent = external_percent(
                busy_us.saturating_sub(self.busy_us),
                farm_us.saturating_sub(self.farm_us),
                elapsed,
                online,
            );
        }
        self.at = Some(now);
        self.busy_us = busy_us;
        self.farm_us = farm_us;
        self.percent
    }
}

/// Non-farm busy time as a percent of the whole host.
fn external_percent(busy_us: u64, farm_us: u64, elapsed_us: u64, online: u64) -> u64 {
    (busy_us.saturating_sub(farm_us) * 100 / (elapsed_us * online).max(1)).min(100)
}

/// A governor with a published envelope and no cgroup behind it, for
/// admission tests elsewhere in the crate. The jobs directory is an
/// ordinary directory, so nothing here proves enforcement; it only
/// lets a test reach the governed refusals, which an ungoverned
/// worker can't express at all.
#[cfg(test)]
pub(crate) fn test_runtime(state_dir: &Path) -> Arc<Runtime> {
    let r = serde_json::from_str::<GovernorConfig>(
        r#"{"profile":"devserver","disk_quota":"ext4-image"}"#,
    )
    .unwrap()
    .resolve()
    .unwrap();
    std::fs::create_dir_all(state_dir.join("jobs-cgroup")).unwrap();
    Arc::new(Runtime {
        snapshot: Mutex::new(GovernorAd {
            profile: r.profile.clone(),
            state: "idle".into(),
            presence: "idle".into(),
            source: "test".into(),
            cpu_percent: 100,
            memory_percent: 100,
            envelope_cpu_millicores: 4_000,
            envelope_memory_bytes: 1_000_000_000,
            frozen: false,
            memory_shedding: false,
            external_cpu_percent: 0,
            disk_quota: r.disk_quota.clone(),
            reason: "test".into(),
        }),
        r,
        base_milli: 4_000,
        base_memory: 1_000_000_000,
        scope: state_dir.to_path_buf(),
        jobs: state_dir.join("jobs-cgroup"),
        state_dir: state_dir.to_path_buf(),
        registered: Mutex::new(vec![]),
        declared: Mutex::new(BTreeMap::new()),
        cpuset: false,
        _lock: std::fs::File::create(state_dir.join("governor-test.lock")).unwrap(),
    })
}

/// Start the governor in its promised scope, at the floor, then poll.
/// No scope, controllers, or lock is a named refusal, never unboxed.
pub fn start(
    r: Resolved,
    state_dir: &Path,
    cfg_milli: u64,
    cfg_memory: u64,
    cpuset: bool,
) -> Result<Arc<Runtime>, String> {
    let promised = std::env::var("FARMD_GOVERNOR_SCOPE")
        .map_err(|_| "governor-scope-unavailable: worker not in a delegated scope (start it via farmd worker)".to_string())?;
    // The name farmd itself mints, validated like recovery: a stray
    // environment variable naming the current scope must not drain it.
    let minted = promised
        .strip_prefix("farmd-worker-")
        .and_then(|s| s.strip_suffix(".scope"))
        .is_some_and(|h| h.len() == 16 && h.chars().all(|c| c.is_ascii_hexdigit()));
    let scope = own_cgroup()?;
    if !minted
        || scope
            .file_name()
            .is_none_or(|n| n.to_string_lossy() != promised)
    {
        return Err(format!(
            "governor-scope-unavailable: in {}, promised {promised}",
            scope.display()
        ));
    }
    let carried = cg_read(&scope.join("cgroup.controllers"));
    if !controllers(cpuset)
        .iter()
        .all(|c| carried.split_whitespace().any(|x| x == *c))
    {
        return Err(format!(
            "governor-scope-unavailable: controllers {carried:?}, want {:?}",
            controllers(cpuset)
        ));
    }
    if cfg_milli == 0 || cfg_memory == 0 {
        return Err("governor-config: governed worker needs cpu and memory_bytes".into());
    }
    // One per UID: XDG runtime, else the per-UID run directory; the
    // state directory only when neither exists (then it is one per
    // state, and the docs say so).
    let lock_path = r.host_lock_file.clone().unwrap_or_else(|| {
        let run = PathBuf::from(format!("/run/user/{}", unsafe { libc::getuid() }));
        std::env::var_os("XDG_RUNTIME_DIR")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .unwrap_or(if run.is_dir() {
                run
            } else {
                state_dir.to_path_buf()
            })
            .join("farmd-governor.lock")
    });
    if let Some(p) = lock_path.parent() {
        let _ = std::fs::create_dir_all(p);
    }
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)
        .map_err(|e| format!("governor-lock: {}: {e}", lock_path.display()))?;
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Err(format!(
            "governor-worker-running: another governed worker holds {}",
            lock_path.display()
        ));
    }
    let (supervisor, jobs) = (scope.join("supervisor"), scope.join("jobs"));
    for d in [&supervisor, &jobs] {
        std::fs::create_dir(d).map_err(|e| format!("governor-cgroup: {}: {e}", d.display()))?;
    }
    // Drain every root process so controllers can be enabled; the
    // supervisor stays outside jobs/ and keeps renewing leases at 0%.
    for pid in cg_read(&scope.join("cgroup.procs")).lines() {
        let _ = cg_write(&supervisor.join("cgroup.procs"), pid);
    }
    enable_controllers(&scope, cpuset)?;
    enable_controllers(&jobs, cpuset)?;
    let (base_milli, base_memory, _) =
        base(cfg_milli, cfg_memory, scope.parent().unwrap_or(&scope));
    if base_milli * r.cpu_ceiling / 100 < 10
        || base_memory * r.memory_ceiling / 100 < 8 * 1024 * 1024
    {
        return Err(format!(
            "governor-config: ceiling too small (base {base_milli} millicores {base_memory} bytes)"
        ));
    }
    let boot = std::fs::read_to_string("/proc/sys/kernel/random/boot_id").unwrap_or_default();
    atomic_write(
        &state_dir.join("governor-scope.json"),
        serde_json::json!({
        "unit": promised, "cgroup": scope.display().to_string(), "boot_id": boot.trim(),
        "pid": std::process::id()})
        .to_string()
        .as_bytes(),
    )?;
    let rt = Arc::new(Runtime {
        snapshot: Mutex::new(GovernorAd {
            profile: r.profile.clone(),
            state: "foreground".into(),
            presence: "present".into(),
            source: "startup".into(),
            cpu_percent: r.cpu_floor,
            memory_percent: r.memory_floor,
            envelope_cpu_millicores: 0,
            envelope_memory_bytes: 0,
            frozen: r.cpu_floor == 0,
            memory_shedding: false,
            external_cpu_percent: 0,
            disk_quota: r.disk_quota.clone(),
            reason: "startup at floor".into(),
        }),
        r,
        base_milli,
        base_memory,
        scope,
        jobs,
        state_dir: state_dir.to_path_buf(),
        registered: Mutex::new(vec![]),
        declared: Mutex::new(BTreeMap::new()),
        cpuset,
        _lock: lock,
    });
    rt.apply_caps(rt.r.cpu_floor, rt.r.memory_floor)?;
    let startup = Observation::new("present", None, "startup", "startup at floor".into());
    rt.publish(rt.ad(
        (rt.r.cpu_floor, rt.r.memory_floor),
        "foreground",
        &startup,
        0,
        false,
        "startup at floor".into(),
    ));
    let poll = Duration::from_millis(rt.r.poll_ms);
    let weak = rt.clone();
    std::thread::Builder::new()
        .name("farmd-governor".into())
        .spawn(move || {
            let rt = weak;
            let mut machine = Machine::new(&rt.r);
            let mut external = External::default();
            let began = Instant::now();
            loop {
                std::thread::sleep(poll);
                let o = probe(&rt.r);
                let ext = external.sample(&rt.jobs);
                let (state, reason) =
                    machine.tick(&rt.r, began.elapsed().as_millis() as u64, &o, ext);
                let before = rt.snapshot();
                let shed =
                    machine.cpu < before.cpu_percent || machine.memory < before.memory_percent;
                if shed {
                    // Admission snapshot first, then freeze, then caps.
                    let mut ad = rt.ad(
                        (machine.cpu, machine.memory),
                        &state,
                        &o,
                        ext,
                        before.memory_shedding,
                        reason.clone(),
                    );
                    ad.frozen = before.frozen; // not yet proven this tick
                    rt.publish(ad);
                }
                // Shed: freeze before caps. Ramp: caps up before thaw.
                // A freeze error is a cap failure, never swallowed into
                // a published 0% nobody proved.
                let (caps, frozen) = if shed {
                    let frozen = rt.freeze(machine.cpu == 0);
                    (rt.apply_caps(machine.cpu, machine.memory), frozen)
                } else {
                    let caps = rt.apply_caps(machine.cpu, machine.memory);
                    (caps, rt.freeze(machine.cpu == 0))
                };
                let applied = match (caps, frozen) {
                    (Ok(s), Ok(())) => Ok(s),
                    (Err(a), Err(b)) => Err(format!("{a}; {b}")),
                    (Err(e), _) | (_, Err(e)) => Err(e),
                };
                match applied {
                    Ok(shedding) => {
                        rt.publish(rt.ad(
                            (machine.cpu, machine.memory),
                            &state,
                            &o,
                            ext,
                            shedding,
                            reason,
                        ));
                    }
                    Err(e) => {
                        eprintln!("farmd governor: {e}; admission zero until caps apply");
                        let mut ad = rt.ad(
                            (machine.cpu, machine.memory),
                            "cap-failed",
                            &o,
                            ext,
                            true,
                            e,
                        );
                        ad.envelope_cpu_millicores = 0;
                        ad.envelope_memory_bytes = 0;
                        ad.frozen = false; // unproven is not frozen
                        rt.publish(ad);
                    }
                }
            }
        })
        .map_err(|e| format!("governor: cannot spawn poll thread: {e}"))?;
    Ok(rt)
}

/// Lazy-detach one mount, bounded. True when fusermount accepted.
fn lazy_detach(fusermount: &str, work: &Path) -> bool {
    run_capped(
        &[
            fusermount.to_string(),
            "-uz".into(),
            work.display().to_string(),
        ],
        Duration::from_secs(5),
    )
    .is_ok()
}
/// Mountpoints visible to this process, mountinfo escapes undone.
fn mounted_paths() -> Vec<String> {
    std::fs::read_to_string("/proc/self/mountinfo")
        .unwrap_or_default()
        .lines()
        .filter_map(|l| l.split_whitespace().nth(4))
        .map(|m| {
            m.replace("\\040", " ")
                .replace("\\011", "\t")
                .replace("\\012", "\n")
                .replace("\\134", "\\")
        })
        .collect()
}
/// The predecessor is proven not running, so any attempt mount is a
/// dead daemon's stale FUSE entry: lazy-detach it (bounded), or
/// retention can never remove that attempt.
fn detach_stale_mounts(state_dir: &Path) {
    // Mountinfo names the canonical path the worker mounted, however
    // the config spelled the state directory.
    let state_dir = std::fs::canonicalize(state_dir).unwrap_or_else(|_| state_dir.to_path_buf());
    // Fusermount alone: recovery must still detach a stale mount
    // on a box whose mkfs or fuse2fs has since gone, pinned or not.
    if let (Some(fusermount), Ok(entries)) = (
        find_tool(&["fusermount3", "fusermount"]),
        std::fs::read_dir(state_dir.join("attempts")),
    ) {
        // Only real mountpoints: a retained plain work directory is
        // not a stale mount and must not read as one.
        let mounted = mounted_paths();
        for e in entries.flatten().take(256) {
            let work = e.path().join("work");
            if mounted.iter().any(|m| Path::new(m) == work) && !lazy_detach(&fusermount, &work) {
                eprintln!(
                    "farmd governor: stale mount {} would not lazy-detach",
                    work.display()
                );
            }
        }
    }
}

/// A predecessor whose supervisor is empty died: kill its jobs before a
/// successor claims. A populated supervisor refuses a second worker.
pub fn recover_recorded(state_dir: &Path) -> Result<(), String> {
    let Ok(text) = std::fs::read_to_string(state_dir.join("governor-scope.json")) else {
        return Ok(());
    };
    let v: serde_json::Value = serde_json::from_str(&text)
        .map_err(|e| format!("corrupt-record: governor-scope.json: {e}"))?;
    let boot = std::fs::read_to_string("/proc/sys/kernel/random/boot_id").unwrap_or_default();
    if v["boot_id"].as_str() != Some(boot.trim()) {
        return Ok(());
    }
    let scope = PathBuf::from(v["cgroup"].as_str().unwrap_or(""));
    if !scope.starts_with("/sys/fs/cgroup")
        || scope.file_name().is_none_or(|n| {
            let n = n.to_string_lossy();
            !n.starts_with("farmd-worker-") || !n.ends_with(".scope")
        })
    {
        return Err(format!(
            "corrupt-record: governor scope {}",
            scope.display()
        ));
    }
    if !scope.exists() {
        // `--collect` reaping a dead worker is the likely crash path,
        // and its FUSE mounts outlive the scope: detach them here too.
        detach_stale_mounts(state_dir);
        return Ok(());
    }
    if populated(&scope.join("supervisor")) {
        return Err(format!(
            "governor-worker-running: supervisor populated in {}",
            scope.display()
        ));
    }
    let jobs = scope.join("jobs");
    if populated(&jobs) {
        // Container payloads first, while their conmon can still
        // reap and record them (the successor's recorded removal
        // meets the same zombie otherwise); then frozen payloads
        // (nested runs included) must thaw to die, and the storage
        // daemons beside them die with the same `jobs/` kill, so a
        // predecessor killed mid-attempt refuses no successor.
        kill_container_payloads_first(&child_cgroups(&jobs));
        for e in child_cgroups(&jobs) {
            let _ = thaw_tree(&e);
        }
        let _ = cg_write(&jobs.join("cgroup.kill"), "1");
        let deadline = Instant::now() + Duration::from_secs(10);
        while populated(&jobs) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        if populated(&jobs) {
            return Err(format!(
                "governor-recovery-unproven: {} still populated",
                jobs.display()
            ));
        }
    }
    // Empty sub-cgroups go too, nested runs included, or systemd
    // keeps the collected scope (and its unit name) around for the
    // successor to collide with.
    remove_cgroup_tree(&scope.join("jobs"));
    remove_cgroup_tree(&scope.join("supervisor"));
    if let Some(unit) = scope.file_name().map(|n| n.to_string_lossy().into_owned()) {
        let _ = run_capped(
            &["systemctl".into(), "--user".into(), "stop".into(), unit],
            Duration::from_secs(5),
        );
    }
    detach_stale_mounts(state_dir);
    Ok(())
}

/// Re-exec the original argv in a delegated, slice-inherited scope, or
/// refuse by name. `--slice-inherit` keeps an enclosing slot cap in force.
pub fn ensure_scope(state_dir: &Path, args: &[String]) -> Result<(), String> {
    if std::env::var_os("FARMD_GOVERNOR_SCOPE").is_some() {
        return Ok(());
    }
    recover_recorded(state_dir)?;
    let help = run_capped(
        &["systemd-run".into(), "--help".into()],
        Duration::from_secs(2),
    )
    .map_err(|e| format!("governor-scope-unavailable: {e}"))?;
    if !help.contains("--slice-inherit") {
        return Err("governor-scope-unavailable: systemd-run lacks --slice-inherit".into());
    }
    let absolute = if state_dir.is_absolute() {
        state_dir.to_path_buf()
    } else {
        std::env::current_dir().unwrap_or_default().join(state_dir)
    };
    let unit = format!(
        "farmd-worker-{}",
        &sha256_hex(absolute.display().to_string().as_bytes())[..16]
    );
    let mut cmd = Command::new("systemd-run");
    cmd.args(["--user", "--scope", "--collect", "--quiet"])
        .arg(format!("--unit={unit}"))
        .args(["--slice-inherit", "--slice=farmd", "-p", "Delegate=yes"])
        .arg(format!("--setenv=FARMD_GOVERNOR_SCOPE={unit}.scope"));
    if help.contains("--expand-environment") {
        cmd.arg("--expand-environment=no");
    }
    cmd.arg("--")
        .arg(std::env::current_exe().map_err(|e| e.to_string())?)
        .args(args);
    let e = cmd.exec();
    Err(format!("governor-scope-unavailable: exec systemd-run: {e}"))
}

/// Doctor lines without creating a scope. A configured ext4 image
/// is really mounted once, at the minimum size under `state_dir`
/// (where attempts live) and removed again: binaries resolving
/// once read as healthy on a stack that ignored `O_TRUNC`, so
/// doctor now claims only what the mount-time probe proved. The
/// doctor layer owns the state root before probing: an absent one
/// is created mode 700 exactly as the worker would, and an existing
/// wider one is named `state-permissions` with a nonzero verdict,
/// neither chmodded nor probed under. That check stays out of
/// `probe_ext4_image`, whose test capability gates pass a shared
/// scratch directory that is no state root.
pub fn doctor_lines(
    r: &Resolved,
    cfg_milli: u64,
    cfg_memory: u64,
    cpuset: bool,
    state_dir: &Path,
) -> (Vec<String>, bool) {
    let own = own_cgroup().unwrap_or_else(|_| PathBuf::from("/sys/fs/cgroup"));
    let (milli, memory, notes) = base(cfg_milli, cfg_memory, &own);
    let help = run_capped(
        &["systemd-run".into(), "--help".into()],
        Duration::from_secs(2),
    )
    .unwrap_or_default();
    let scope_ok = help.contains("--slice-inherit");
    let carried = cg_read(&own.join("cgroup.controllers"));
    let quota = if r.disk_quota == "none" {
        Ok("no hard disk quota".to_string())
    } else {
        secure_state_root(state_dir)
            .and_then(|()| probe_ext4_image(state_dir, r.fuse2fs_path.as_deref()))
            .map(|()| "minimum image mounted, O_TRUNC probe passed".to_string())
    };
    let quota_ok = quota.is_ok();
    let quota = quota.unwrap_or_else(|e| e);
    let o = probe(r);
    let mut lines = vec![
        format!("governor {}: cpu {}..{}% memory {}..{}% idle_after {}s step {} every {}s poll {}ms external_block {}% reserve {}%",
            r.profile, r.cpu_floor, r.cpu_ceiling, r.memory_floor, r.memory_ceiling,
            r.idle_after_secs, r.ramp_step, r.ramp_interval_secs, r.poll_ms, r.external_block, r.reserve_percent),
        format!("  base {milli} millicores {memory} bytes (configured {cfg_milli}/{cfg_memory}); {}", notes.join("; ")),
        format!("  scope: systemd-run slice-inherit={scope_ok} controllers={carried:?} cpuset={}", if cpuset { "opted in" } else { "off (quota+thread-cap env; nproc may report the host)" }),
        format!("  probe {}: {} idle_secs={:?} {}", r.probe.kind, o.state, o.idle_secs, o.reason),
        format!("  disk_quota {} ({quota}); host profiles, or podman --cgroups=split network none (docker/oci-runner and egress/host containers refuse), setup/checkout outside caps", r.disk_quota),
    ];
    if r.disk_quota != "none" {
        lines.push(fuse2fs_doctor_line(r.fuse2fs_path.as_deref()));
    }
    // The same remedy the container finding names (#3172): a governor
    // has no uncapped policy to offer, since its scope is the product,
    // so delegation isn't the preferred repair here but the only one.
    let missing: Vec<&str> = controllers(cpuset)
        .iter()
        .copied()
        .filter(|c| !carried.split_whitespace().any(|x| x == *c))
        .collect();
    if !missing.is_empty() {
        lines.push(format!(
            "  governor-scope-unavailable: cgroup controllers {carried:?} lack {missing:?}: jobs refuse; {}",
            executor::delegation_remedy(&missing)
        ));
    }
    (lines, scope_ok && quota_ok && missing.is_empty())
}

/// The first of `names` that exists, as the path that will run: an
/// absolute name itself, a bare one where `path` finds it (an empty
/// entry is the current directory, as exec would have it). Bare
/// names used to ride through to spawn, which left doctor unable to
/// say which binary a mount would get.
fn find_tool_on(names: &[&str], path: &std::ffi::OsStr) -> Option<String> {
    names.iter().find_map(|n| {
        let p = Path::new(n);
        if p.is_absolute() {
            return p.exists().then(|| n.to_string());
        }
        std::env::split_paths(path)
            .map(|d| d.join(n))
            .find(|c| c.exists())
            .map(|c| c.display().to_string())
    })
}
fn find_tool(names: &[&str]) -> Option<String> {
    find_tool_on(names, &std::env::var_os("PATH").unwrap_or_default())
}

/// A configured `fuse2fs_path`, checked the same way at config load
/// and at every mount: absolute, a regular file, executable. The
/// pin exists because `PATH` order once found a stack that ignored
/// `O_TRUNC`, so a pin that cannot run refuses by name and never
/// falls back to that order.
fn check_fuse2fs_path(p: &Path) -> Result<(), String> {
    if !p.is_absolute() {
        return Err(format!(
            "fuse2fs_path {} is not absolute; name the pinned binary by its full path, or unset it for PATH discovery",
            p.display()
        ));
    }
    let m = std::fs::metadata(p).map_err(|e| {
        format!(
            "fuse2fs_path {}: {e}; no PATH fallback when it is set",
            p.display()
        )
    })?;
    if !m.is_file() {
        return Err(format!(
            "fuse2fs_path {} is not a regular file; no PATH fallback when it is set",
            p.display()
        ));
    }
    if m.mode() & 0o111 == 0 {
        return Err(format!(
            "fuse2fs_path {} is not executable; no PATH fallback when it is set",
            p.display()
        ));
    }
    Ok(())
}

/// Which `fuse2fs` a mount runs: the configured pin, rechecked, or
/// `PATH` discovery when none is configured.
fn fuse2fs_tool_on(configured: Option<&Path>, path: &std::ffi::OsStr) -> Result<String, String> {
    match configured {
        Some(p) => {
            check_fuse2fs_path(p).map_err(|e| format!("disk-quota-unenforceable: {e}"))?;
            Ok(p.display().to_string())
        }
        None => find_tool_on(&["fuse2fs"], path)
            .ok_or_else(|| "disk-quota-unenforceable: no fuse2fs".to_string()),
    }
}
fn fuse2fs_tool(configured: Option<&Path>) -> Result<String, String> {
    fuse2fs_tool_on(configured, &std::env::var_os("PATH").unwrap_or_default())
}

/// Doctor's fuse2fs line: the resolved path a mount would run and
/// its bounded `-V`, both streams. The version is a name for the
/// record, never a gate — no version is trusted or refused here,
/// because the mount probe is the sole authority on whether this
/// stack honours `O_TRUNC`, and a `-V` that fails or hangs changes
/// no verdict.
fn fuse2fs_doctor_line(configured: Option<&Path>) -> String {
    let path = match fuse2fs_tool(configured) {
        Ok(p) => p,
        Err(e) => return format!("  fuse2fs: {e}"),
    };
    let source = if configured.is_some() {
        "configured fuse2fs_path, no PATH fallback"
    } else {
        "PATH discovery"
    };
    let version =
        match run_capped_streams(&[path.clone(), "-V".into()], Duration::from_secs(5), None) {
            Ok((out, err)) => {
                // Stderr first: the tool's own line is there, libfuse's
                // on stdout.
                let text = [err, out].join("\n");
                let lines: Vec<&str> = text
                    .lines()
                    .map(str::trim)
                    .filter(|l| !l.is_empty())
                    .collect();
                if lines.is_empty() {
                    "-V printed nothing".to_string()
                } else {
                    format!("-V {}", truncate_str(&clean_text(&lines.join("; ")), 300))
                }
            }
            Err(e) => format!("-V unavailable ({})", truncate_str(&clean_text(&e), 300)),
        };
    format!(
        "  fuse2fs {path} ({source}; {version}; the version is not a gate, the mount probe is the sole authority)"
    )
}

fn disk_tools(fuse2fs_path: Option<&Path>) -> Result<(String, String, String), String> {
    Ok((
        find_tool(&["/usr/sbin/mkfs.ext4", "mkfs.ext4"])
            .ok_or("disk-quota-unenforceable: no mkfs.ext4")?,
        fuse2fs_tool(fuse2fs_path)?,
        find_tool(&["fusermount3", "fusermount"])
            .ok_or("disk-quota-unenforceable: no fusermount")?,
    ))
}

/// Sizes the truncation probe writes: large enough that a stale
/// tail is unmistakable, small inside the minimum image.
const TRUNC_PROBE_LARGE: usize = 100_000;
const TRUNC_PROBE_SMALL: usize = 1_000;

fn unique_suffix() -> String {
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!(
        "{}-{nanos}-{}",
        std::process::id(),
        N.fetch_add(1, std::sync::atomic::Ordering::SeqCst)
    )
}

/// `statfs` `f_type` for a FUSE mount (`FUSE_SUPER_MAGIC`).
const FUSE_SUPER_MAGIC: u64 = 0x6573_5546;

/// The verdict half of the mount-identity proof, split out so it
/// can be tested without a mount tool that lies. A zero exit is
/// not a mount: measured, this FUSE stack answered an unknown
/// option with `fuse: unknown option(s)`, exit 0, and nothing
/// mounted, so a probe then passed on the plain directory under
/// the mountpoint. The sized check caught that only because the
/// state filesystem was far larger than the image — it is an
/// upper bound, so the same failure on a small state filesystem
/// would pass size and truncation unquota'd. Identity is proved
/// two ways, because either alone can be satisfied by the wrong
/// filesystem (a different device that is not FUSE, or a state
/// directory that already lived on some FUSE mount): the
/// mountpoint's device changed across the mount, and what is
/// there now is FUSE.
fn verify_mount_identity(before: u64, after: u64, f_type: u64) -> Result<(), String> {
    if after == before {
        return Err(format!(
            "disk-quota-unenforceable: not a fuse mount, device unchanged (st_dev {before} before and after the mount); the mount tool may have exited 0 without mounting, and the plain directory under the mountpoint carries no quota"
        ));
    }
    if f_type != FUSE_SUPER_MAGIC {
        return Err(format!(
            "disk-quota-unenforceable: not a fuse mount (statfs f_type 0x{f_type:x}, want FUSE 0x{FUSE_SUPER_MAGIC:x}); what changed the mountpoint's device is not the image daemon, so its quota and truncation are not this mount's to claim"
        ));
    }
    Ok(())
}

/// The verdict half of the truncation probe, split out so a
/// stale-tail readback can be tested without a filesystem that
/// lies: size and content must be exactly the smaller write.
fn verify_truncated(got: &[u8], want: &[u8]) -> Result<(), String> {
    if got == want {
        return Ok(());
    }
    Err(format!(
        "disk-quota-unenforceable: fuse filesystem ignores O_TRUNC \
         (wrote {TRUNC_PROBE_LARGE} bytes, reopened O_TRUNC and wrote {} \
         bytes, read back {} bytes{}); a work directory on it would keep \
         stale tails, so no governed job runs there",
        want.len(),
        got.len(),
        if got.len() == want.len() {
            " with different content"
        } else {
            ""
        }
    ))
}

/// Prove `dir` honours `O_TRUNC`: a large pattern, then a smaller
/// different one through `O_TRUNC`, each fsynced, read back exact.
/// Measured on one host (fuse2fs 1.47.1, libfuse 3.10.2) the stack
/// silently kept the tail — 100000 bytes stayed 100000 after an
/// `O_TRUNC` write of 1000, while `ftruncate` and rename behaved —
/// so builds that rewrite a file in place shipped stale bytes.
/// The probe name is a unique dotfile created `O_EXCL`: the image
/// is fresh and no job has run, but a fixed name would still be a
/// job-visible file to collide with if removal ever failed. The
/// file is removed on every path that returns; a pass whose
/// removal fails refuses, a failure removes best-effort.
fn probe_truncate(dir: &Path) -> Result<(), String> {
    let path = dir.join(format!(".farmd-trunc-probe-{}", unique_suffix()));
    let run = || -> Result<(), String> {
        let err = |what: &str, e: std::io::Error| {
            format!("disk-quota-unenforceable: O_TRUNC probe {what}: {e}")
        };
        let large: Vec<u8> = (0..TRUNC_PROBE_LARGE).map(|i| (i % 251) as u8).collect();
        let small: Vec<u8> = (0..TRUNC_PROBE_SMALL)
            .map(|i| 255 - (i % 251) as u8)
            .collect();
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .map_err(|e| err("create", e))?;
        f.write_all(&large).map_err(|e| err("large write", e))?;
        f.sync_all().map_err(|e| err("large fsync", e))?;
        drop(f);
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .truncate(true)
            .open(&path)
            .map_err(|e| err("O_TRUNC reopen", e))?;
        f.write_all(&small).map_err(|e| err("small write", e))?;
        f.sync_all().map_err(|e| err("small fsync", e))?;
        drop(f);
        let got = std::fs::read(&path).map_err(|e| err("readback", e))?;
        verify_truncated(&got, &small)
    };
    let verdict = run();
    match (verdict, std::fs::remove_file(&path)) {
        (Ok(()), Err(e)) => Err(format!(
            "disk-quota-unenforceable: O_TRUNC probe passed but its file would not remove: {e}"
        )),
        (verdict, _) => verdict,
    }
}

/// Mount one minimum-size ext4 image under `scratch`, truncation
/// probe included, unmount it, and remove the scratch directory —
/// what `doctor` claims and what test capability gates ask, so a
/// host whose FUSE stack lies is named before a job meets it. No
/// job cgroup: this is supervisor work, bounded by the same tool
/// and probe timeouts as an attempt mount. A mount that would not
/// detach is left in place and named, never walked.
/// `fuse2fs_path` is the config's pin, so doctor probes the binary
/// attempts would run, not whichever one `PATH` order finds.
pub fn probe_ext4_image(scratch: &Path, fuse2fs_path: Option<&Path>) -> Result<(), String> {
    let dir = scratch.join(format!(".farmd-disk-probe-{}", unique_suffix()));
    let work = dir.join("work");
    std::fs::create_dir_all(&work).map_err(|e| {
        format!(
            "disk-quota-unenforceable: probe directory {}: {e}",
            dir.display()
        )
    })?;
    // Canonical before the mount: mountinfo names that path, and
    // asking a hung FUSE mount to canonicalize itself could block.
    let canon = std::fs::canonicalize(&work).unwrap_or_else(|_| work.clone());
    let verdict =
        match DiskImage::mount_in(&dir, &work, DISK_QUOTA_MIN_BYTES, None, false, fuse2fs_path) {
            Ok(image) => {
                drop(image);
                Ok(())
            }
            Err(e) => Err(e),
        };
    if mounted_paths().iter().any(|m| Path::new(m) == canon) {
        return Err(format!(
            "disk-quota-unenforceable: probe mount {} would not detach; left for the operator",
            work.display()
        ));
    }
    let _ = std::fs::remove_dir_all(&dir);
    verdict
}

/// A hard size for the attempt work directory: a real ext4 image of the
/// declared bytes, mounted unprivileged over FUSE, so the kernel
/// filesystem returns ENOSPC. Not polling, not tmpfs (which would spend
/// memory). Costs, named: FUSE speed and POSIX quirks (one measured
/// stack ignored `O_TRUNC`, so every mount proves truncation before
/// a job sees it and refuses by name where it cannot), ext4 overhead
/// inside the declared bytes, checkout/log outside, and a same-UID
/// cooperative boundary. Btrfs qgroups and XFS project quotas need an
/// administrator to enable and to set limits, and are not claimed here.
pub struct DiskImage {
    mount: PathBuf,
    fusermount: String,
}
impl DiskImage {
    /// Create and mount an image of `bytes` over `work`, the daemon
    /// inside the job's storage leaf. Every tool is timed: a hung
    /// mkfs, mount, or unmount holds neither attempt thread nor slot.
    pub fn mount(
        attempt: &Path,
        work: &Path,
        bytes: u64,
        storage: &Path,
        container: bool,
        fuse2fs_path: Option<&Path>,
    ) -> Result<DiskImage, String> {
        Self::mount_in(attempt, work, bytes, Some(storage), container, fuse2fs_path)
    }
    /// The mount itself; `storage` is absent only for the doctor and
    /// capability probe, which serves no job I/O.
    fn mount_in(
        attempt: &Path,
        work: &Path,
        bytes: u64,
        storage: Option<&Path>,
        container: bool,
        fuse2fs_path: Option<&Path>,
    ) -> Result<DiskImage, String> {
        if bytes < DISK_QUOTA_MIN_BYTES {
            return Err(format!(
                "disk-quota-unenforceable: {bytes} bytes under the {DISK_QUOTA_MIN_BYTES}-byte ext4-image minimum"
            ));
        }
        let (mkfs, fuse2fs, fusermount) = disk_tools(fuse2fs_path)?;
        let image = attempt.join("work.ext4");
        let f = std::fs::File::create(&image).map_err(|e| e.to_string())?;
        f.set_len(bytes)
            .map_err(|e| format!("disk-quota image: {e}"))?;
        drop(f);
        let run = |argv: Vec<String>, secs: u64, cg: Option<&Path>| {
            run_capped_in(&argv, Duration::from_secs(secs), cg)
                .map(|_| ())
                .map_err(|e| format!("disk-quota-unenforceable: {e}"))
        };
        // mkfs is supervisor setup; the daemon that serves job I/O is
        // the job's, in its storage leaf from before exec (it
        // daemonizes, and the cgroup survives that).
        run(
            vec![
                mkfs,
                "-q".into(),
                "-F".into(),
                "-m".into(),
                "0".into(),
                image.display().to_string(),
            ],
            120,
            None,
        )?;
        // The mountpoint's device before anything is mounted over
        // it, for the identity proof below; a mountpoint that
        // cannot even be stat'ed refuses rather than mounting
        // unprovably.
        let device_before = std::fs::metadata(work).map(|m| m.dev()).map_err(|e| {
            format!(
                "disk-quota-unenforceable: mountpoint {}: {e}",
                work.display()
            )
        })?;
        if let Err(e) = run(
            vec![
                fuse2fs,
                "-o".into(),
                // A container bind needs allow_other, measured: crun
                // stats the bind source as its user-namespace root
                // (a subuid, not the mount owner), and FUSE without
                // it answers EACCES before the payload starts. The
                // mode-700 state root still bars every other local
                // user from the path; crun holds the fd Podman
                // opened as the owner. A box whose /etc/fuse.conf
                // lacks user_allow_other refuses here by name, with
                // fusermount's own words. Host jobs keep the tighter
                // owner-only mount.
                if container {
                    "rw,fakeroot,allow_other".into()
                } else {
                    "rw,fakeroot".into()
                },
                image.display().to_string(),
                work.display().to_string(),
            ],
            30,
            storage,
        ) {
            // A timed-out or failed mount may still have left a daemon
            // and a mount behind, and no guard exists yet to drop.
            lazy_detach(&fusermount, work);
            return Err(e);
        }
        // Prove the mount is the image daemon's FUSE filesystem at
        // the sized capacity, not the directory under it, under one
        // bound: a hung FUSE daemon must not hold the attempt thread
        // in stat, statfs, or statvfs forever (the probe thread is
        // left to the lazy detach). Identity first: an exit-0 mount
        // that mounted nothing is named as that, not as a size
        // mismatch it might not even have.
        let (tx, rx) = std::sync::mpsc::channel();
        let probe = work.to_path_buf();
        std::thread::spawn(move || {
            let c = std::ffi::CString::new(probe.display().to_string()).unwrap();
            let mut fs: libc::statfs = unsafe { std::mem::zeroed() };
            let identity = (unsafe { libc::statfs(c.as_ptr(), &mut fs) } == 0)
                .then(|| {
                    std::fs::metadata(&probe)
                        .ok()
                        .map(|m| (m.dev(), fs.f_type as u64))
                })
                .flatten();
            let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
            let sized = (unsafe { libc::statvfs(c.as_ptr(), &mut st) } == 0)
                .then_some(st.f_blocks * st.f_frsize);
            let _ = tx.send(identity.map(|(dev, f_type)| (dev, f_type, sized)));
        });
        let identity = rx.recv_timeout(Duration::from_secs(5)).ok().flatten();
        let Some((device_after, f_type, sized)) = identity else {
            lazy_detach(&fusermount, work);
            return Err(
                "disk-quota-unenforceable: mount identity probe failed or timed out".into(),
            );
        };
        if let Err(e) = verify_mount_identity(device_before, device_after, f_type) {
            lazy_detach(&fusermount, work);
            return Err(e);
        }
        if !matches!(sized, Some(n) if n <= bytes + 1024 * 1024) {
            lazy_detach(&fusermount, work);
            return Err(
                "disk-quota-unenforceable: mounted size does not match the image (or statvfs failed)"
                    .into(),
            );
        }
        // Sized is not correct: a measured fuse2fs stack ignored
        // O_TRUNC and kept stale tails, so truncation is proved on
        // this mount, before any job writes, under the same kind of
        // bound as statvfs (the probe thread is left to the lazy
        // detach). The caller reports a mount error could_not_run,
        // never a job failure.
        let (tx, rx) = std::sync::mpsc::channel();
        let probe = work.to_path_buf();
        std::thread::spawn(move || {
            let _ = tx.send(probe_truncate(&probe));
        });
        if let Err(e) = rx
            .recv_timeout(Duration::from_secs(10))
            .unwrap_or_else(|_| Err("disk-quota-unenforceable: O_TRUNC probe timed out".into()))
        {
            lazy_detach(&fusermount, work);
            return Err(e);
        }
        Ok(DiskImage {
            mount: work.to_path_buf(),
            fusermount,
        })
    }
}
impl Drop for DiskImage {
    fn drop(&mut self) {
        let unmount = |flag: &str| {
            run_capped(
                &[
                    self.fusermount.clone(),
                    flag.into(),
                    self.mount.display().to_string(),
                ],
                Duration::from_secs(10),
            )
            .is_ok()
        };
        if !unmount("-u") {
            if unmount("-uz") {
                eprintln!(
                    "farmd worker: disk-quota unmount of {} needed lazy detach",
                    self.mount.display()
                );
            } else {
                // Nothing here can return an error; name it, and the
                // successor's stale-mount recovery detaches it once
                // this worker is proven not running.
                eprintln!(
                    "farmd worker: disk-quota unmount of {} failed, lazy detach included; stale mount left for recovery",
                    self.mount.display()
                );
            }
        }
    }
}

/// Seccomp: Unix sockets only (IP, packet, vsock, netlink, and every
/// other domain refuse by default), no io_uring (whose socket op would
/// bypass the argument filter), and no x32 syscall bit. Unix sockets
/// staying — the systemd user bus included — makes this the host
/// profile's accident boundary; container `none` is a namespace.
fn block_ip_sockets() -> Result<(), String> {
    const BPF_LD_W_ABS: u16 = 0x20;
    const BPF_JMP_JEQ_K: u16 = 0x15;
    const BPF_RET_K: u16 = 0x06;
    let (arch, socket, uring): (u32, u32, u32) = if cfg!(target_arch = "x86_64") {
        (
            0xc000_003e,
            libc::SYS_socket as u32,
            libc::SYS_io_uring_setup as u32,
        )
    } else if cfg!(target_arch = "aarch64") {
        (
            0xc000_00b7,
            libc::SYS_socket as u32,
            libc::SYS_io_uring_setup as u32,
        )
    } else {
        return Err("network-none-unenforceable: no seccomp arch here".into());
    };
    let f = |code: u16, jt: u8, jf: u8, k: u32| libc::sock_filter { code, jt, jf, k };
    let (allow, errno) = (0x7fff_0000u32, 0x0005_0000 | libc::EPERM as u32);
    let mut prog = [
        f(BPF_LD_W_ABS, 0, 0, 4), // arch
        f(BPF_JMP_JEQ_K, 1, 0, arch),
        f(BPF_RET_K, 0, 0, errno),
        f(BPF_LD_W_ABS, 0, 0, 0),   // nr
        f(0x54, 0, 0, 0x4000_0000), // BPF_ALU|AND|K: the x32 bit
        f(BPF_JMP_JEQ_K, 1, 0, 0),
        f(BPF_RET_K, 0, 0, errno),
        f(BPF_LD_W_ABS, 0, 0, 0), // nr again
        f(BPF_JMP_JEQ_K, 0, 1, uring),
        f(BPF_RET_K, 0, 0, errno),
        f(BPF_JMP_JEQ_K, 1, 0, socket),
        f(BPF_RET_K, 0, 0, allow),
        f(BPF_LD_W_ABS, 0, 0, 16), // args[0] domain
        f(BPF_JMP_JEQ_K, 0, 1, libc::AF_UNIX as u32),
        f(BPF_RET_K, 0, 0, allow),
        f(BPF_RET_K, 0, 0, errno),
    ];
    let fprog = libc::sock_fprog {
        len: prog.len() as u16,
        filter: prog.as_mut_ptr(),
    };
    unsafe {
        if libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0
            || libc::syscall(libc::SYS_seccomp, 1u64, 0u64, &fprog as *const _) != 0
        {
            return Err(format!(
                "network-none-unenforceable: seccomp: {}",
                std::io::Error::last_os_error()
            ));
        }
    }
    Ok(())
}

/// Hidden payload trampoline: enter the job leaf, apply the network mode,
/// record an ungoverned host group for its successor, and only then
/// exec argv without a shell. Cooperative nested tools inherit the job
/// cgroup through the delegated-cgroup environment.
///
/// `--runtime` is the governed container shape: enter the leaf and
/// exec the Podman CLI with no seccomp (Podman needs netlink to build
/// the network namespace; the container's `none` is that namespace,
/// not the CLI's socket filter) and no delegated-cgroup environment
/// (an ordinary container's in-box cgroup is read-only, so exporting
/// one would promise delegation EROFS refuses — inherited values go
/// too). A delegated profile gets no environment either: its hook
/// widens the payload cgroup and fresh-mounts cgroup2 over
/// `/sys/fs/cgroup`, which is where the job finds it.
pub fn exec_helper(args: &[String]) -> Result<(), String> {
    let (mut network, mut leaf, mut root, mut custody, mut runtime, mut i) =
        ("none".to_string(), None, None, None, false, 0usize);
    while i < args.len() && args[i] != "--" {
        if args[i] == "--runtime" {
            runtime = true;
            i += 1;
            continue;
        }
        let v = args.get(i + 1).ok_or("__exec: missing value")?.clone();
        match args[i].as_str() {
            "--network" => network = v,
            "--cgroup" => leaf = Some(v),
            "--job-cgroup" => root = Some(v),
            "--custody" => custody = Some(v),
            other => return Err(format!("__exec: unknown {other}")),
        }
        i += 2;
    }
    if custody.is_some() && (leaf.is_some() || root.is_some()) {
        // No host record beside a cgroup (a governed container's
        // second custody is its container record, never this one);
        // this also refuses --runtime with --custody, as --runtime
        // needs the leaf.
        return Err("__exec: --custody with a job cgroup".into());
    }
    let argv = args
        .get(i + 1..)
        .filter(|a| !a.is_empty())
        .ok_or("__exec: no argv")?;
    if runtime && (leaf.is_none() || root.is_some()) {
        return Err("__exec: --runtime needs --cgroup and no --job-cgroup".into());
    }
    if let Some(leaf) = &leaf {
        let _ = std::fs::write("/proc/self/oom_score_adj", "500");
        cg_write(
            &Path::new(leaf).join("cgroup.procs"),
            &std::process::id().to_string(),
        )?;
    }
    // Runtime: no filter, no delegation promise; the namespace is
    // Podman's.
    if !runtime && network == "none" {
        block_ip_sockets()?;
    } else if !runtime && network != "host" {
        return Err(format!("network-{network}-unenforceable: host payload"));
    }
    let mut cmd = Command::new(&argv[0]);
    cmd.args(&argv[1..]);
    if runtime {
        cmd.env_remove("FARMD_DELEGATED_CGROUP")
            .env_remove("DAGRUN_DELEGATED_CGROUP");
    }
    if let Some(root) = root {
        cmd.env("FARMD_DELEGATED_CGROUP", &root)
            .env("DAGRUN_DELEGATED_CGROUP", &root);
    }
    if let Some(path) = custody {
        // Last, so a refusal above leaves no record, and still before
        // the payload exists. The token is generated here, in no
        // argv, over any value the worker inherited.
        let token = host_custody::record_before_exec(Path::new(&path))?;
        cmd.env(host_custody::TOKEN_ENV, token);
    } else {
        // No record, no token: a worker that is itself a job must
        // not hand its own attempt's identifier to a governed one.
        cmd.env_remove(host_custody::TOKEN_ENV);
    }
    Err(format!("spawn {}: {}", argv[0], cmd.exec()))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn resolved(json: &str) -> Resolved {
        serde_json::from_str::<GovernorConfig>(json)
            .unwrap()
            .resolve()
            .unwrap()
    }
    fn obs(state: &str, idle: Option<u64>) -> Observation {
        Observation::new(state, idle, "test", String::new())
    }
    #[test]
    fn profiles_and_machine() {
        let d = resolved(r#"{"profile":"devserver"}"#);
        assert_eq!(
            (d.cpu_floor, d.cpu_ceiling, d.idle_after_secs, d.ramp_step),
            (50, 90, 300, 10)
        );
        let desk = resolved(r#"{"profile":"desktop"}"#);
        assert_eq!(
            (desk.cpu_floor, desk.cpu_ceiling, desk.allow_absent),
            (0, 90, false)
        );
        let mut m = Machine::new(&d);
        assert_eq!(m.tick(&d, 0, &obs("idle", Some(299)), 0).0, "idle-wait");
        assert_eq!(m.cpu, 50);
        m.tick(&d, 1000, &obs("idle", Some(300)), 0);
        assert_eq!(m.cpu, 60, "first step at threshold");
        m.tick(&d, 2000, &obs("idle", Some(400)), 0);
        assert_eq!(m.cpu, 60, "interval holds");
        let (_, why) = m.tick(&d, 200_000, &obs("idle", Some(500)), 99);
        assert_eq!(m.cpu, 60);
        assert!(why.contains("ramp_blocked=external_cpu"), "{why}");
        m.tick(&d, 201_000, &obs("idle", Some(500)), 0);
        assert_eq!(m.cpu, 70);
        m.tick(&d, 202_000, &obs("present", None), 0);
        assert_eq!(m.cpu, 50, "return sheds same tick");
        // Unknown: hold twice, floor on third.
        m.tick(&d, 203_000, &obs("idle", Some(999)), 0);
        assert_eq!(m.cpu, 60);
        for _ in 0..2 {
            m.tick(&d, 204_000, &obs("unknown", None), 0);
        }
        assert_eq!(m.cpu, 60);
        m.tick(&d, 205_000, &obs("unknown", None), 0);
        assert_eq!(m.cpu, 50);
        // Desktop absent refused, locked ramps after measured duration.
        let mut m = Machine::new(&desk);
        m.tick(&desk, 0, &obs("absent", None), 0);
        assert_eq!(m.cpu, 0);
        let mut locked = obs("absent", None);
        locked.locked = true;
        m.tick(&desk, 1000, &locked, 0);
        m.tick(&desk, 301_000, &locked, 0);
        assert_eq!(m.cpu, 15);
        assert!(serde_json::from_str::<GovernorConfig>(r#"{"profile":"x"}"#)
            .unwrap()
            .resolve()
            .is_err());
        assert!(serde_json::from_str::<GovernorConfig>(
            r#"{"profile":"desktop","cpu_floor_percent":95}"#
        )
        .unwrap()
        .resolve()
        .is_err());
    }
    #[test]
    fn login_fixtures() {
        let notty = "Id=2\nUser=1000\nTTY=\nType=tty\nClass=user\nState=active\nIdleHint=no\nIdleSinceHintMonotonic=0\nLockedHint=no\n\nId=4\nUser=1000\nTTY=\nType=tty\nClass=manager\nState=active\n";
        let o = sessions_verdict(notty, 10_000_000, &[], false, &|_| Some(0));
        assert_eq!(o.state, "absent");
        assert!(o.reason.contains("ignored_notty 1"), "{}", o.reason);
        let tty = "Id=3\nUser=1000\nTTY=pts/1\nType=tty\nClass=user\nState=active\nIdleHint=yes\n";
        assert_eq!(
            sessions_verdict(tty, 0, &[], false, &|_| Some(42)).idle_secs,
            Some(42)
        );
        assert_eq!(
            sessions_verdict(tty, 0, &[], true, &|_| Some(42)).state,
            "present",
            "inhibitor"
        );
        let gui = "Id=3\nUser=1000\nTTY=tty2\nType=wayland\nClass=user\nState=active\nIdleHint=yes\nIdleSinceHintMonotonic=1000000\nLockedHint=no\n";
        assert_eq!(
            sessions_verdict(gui, 61_000_000, &[], false, &|_| None).idle_secs,
            Some(60)
        );
        let locked = gui.replace("LockedHint=no", "LockedHint=yes");
        let o = sessions_verdict(&locked, 61_000_000, &[], false, &|_| None);
        assert!(o.state == "absent" && o.locked);
        let closing = tty.replace("State=active", "State=closing");
        assert_eq!(
            sessions_verdict(&closing, 0, &[], false, &|_| Some(1)).state,
            "absent"
        );
    }
    #[test]
    fn probe_file_and_math() {
        let dir = std::env::temp_dir().join(format!("farmd-gov-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("p.json");
        std::fs::write(&f, r#"{"state":"idle","idle_secs":7}"#).unwrap();
        let r = resolved(&format!(
            r#"{{"profile":"devserver","probe":{{"kind":"file","path":{:?}}}}}"#,
            f.display().to_string()
        ));
        assert_eq!(probe(&r).idle_secs, Some(7));
        std::fs::write(&f, "nope").unwrap();
        assert_eq!(probe(&r).state, "unknown");
        let r = resolved(
            r#"{"profile":"devserver","probe":{"kind":"command","argv":["/bin/sleep","5"],"timeout_ms":50}}"#,
        );
        assert_eq!(probe(&r).state, "unknown", "command timeout");
        // Declared, not resident, is the floor: a shed to 50 with 90
        // admitted keeps 90 (page-rounded up, never trimmed).
        assert_eq!(memory_cap(50 << 20, 90 << 20), 90 << 20);
        assert_eq!(memory_cap(50 << 20, 40 << 20), 50 << 20);
        assert_eq!(memory_cap(0, 100_000), 102_400);
        assert_eq!(cpu_max(5), "5000 1000000");
        assert_eq!(cpu_max(1500), "150000 100000");
        // Host busy over online CPUs, guest not double-counted: 1.28
        // external cores on 128 CPUs is 1%, whatever the slot cap.
        let stat = format!(
            "cpu 100 0 100 800 0 0 0 0 50 10\n{}",
            (0..128)
                .map(|i| format!("cpu{i} 1 0 1 8 0 0 0 0 0 0\n"))
                .collect::<String>()
        );
        assert_eq!(proc_stat(&stat), Some((200, 128)));
        assert_eq!(external_percent(1_280_000, 0, 1_000_000, 128), 1);
        assert_eq!(external_percent(10_000_000, 10_000_000, 1_000_000, 128), 0);
        // Inhibitor shape errors are errors; a setsid descendant
        // holding stdout cannot stretch a capped call.
        assert!(parse_inhibitor("nope").is_err() && parse_inhibitor("{}").is_err());
        assert_eq!(
            parse_inhibitor(r#"{"data":[[["idle","x","y","block"]]]}"#),
            Ok(true)
        );
        let began = Instant::now();
        let out = run_capped(
            &[
                "/bin/sh".into(),
                "-c".into(),
                "setsid sleep 5 & echo ok".into(),
            ],
            Duration::from_secs(2),
        )
        .unwrap();
        assert!(
            out.contains("ok") && began.elapsed() < Duration::from_secs(2),
            "{out}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn trunc_probe_passes_a_correct_directory_and_refuses_a_stale_tail() {
        let dir = std::env::temp_dir().join(format!("farmd-trunc-{}", unique_suffix()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("kept"), b"job output").unwrap();
        probe_truncate(&dir).unwrap();
        // Cleaned up after itself, and nothing else touched.
        let names: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, ["kept"]);
        // A directory that is not there refuses by name, not a pass.
        let e = probe_truncate(&dir.join("absent")).unwrap_err();
        assert!(
            e.starts_with("disk-quota-unenforceable: O_TRUNC probe"),
            "{e}"
        );
        let _ = std::fs::remove_dir_all(&dir);
        // The measured lie, as a readback: the smaller write in front
        // of the large pattern's tail. No fake FUSE needed — the
        // verdict is the code under test.
        let small: Vec<u8> = (0..TRUNC_PROBE_SMALL)
            .map(|i| 255 - (i % 251) as u8)
            .collect();
        let mut stale = small.clone();
        stale.extend((TRUNC_PROBE_SMALL..TRUNC_PROBE_LARGE).map(|i| (i % 251) as u8));
        let e = verify_truncated(&stale, &small).unwrap_err();
        assert!(
            e.contains("ignores O_TRUNC")
                && e.contains("wrote 100000 bytes")
                && e.contains("wrote 1000 bytes")
                && e.contains("read back 100000 bytes"),
            "{e}"
        );
        // Right size, wrong bytes, and a short readback refuse too;
        // only the exact smaller write passes.
        assert!(verify_truncated(&vec![0u8; TRUNC_PROBE_SMALL], &small)
            .unwrap_err()
            .contains("different content"));
        assert!(verify_truncated(&small[..999], &small).is_err());
        assert!(verify_truncated(&small, &small).is_ok());
    }

    #[test]
    fn mount_identity_refuses_an_exit_zero_non_mount() {
        // The measured false positive: unknown option, exit 0,
        // nothing mounted, so the device never changed — refused
        // whatever the state filesystem is, FUSE included.
        for f_type in [0x9123_683e, FUSE_SUPER_MAGIC] {
            let e = verify_mount_identity(42, 42, f_type).unwrap_err();
            assert!(
                e.starts_with("disk-quota-unenforceable: not a fuse mount, device unchanged")
                    && e.contains("st_dev 42"),
                "{e}"
            );
        }
        // A changed device that is not FUSE is somebody else's
        // filesystem, not the image daemon's.
        let e = verify_mount_identity(42, 43, 0x9123_683e).unwrap_err();
        assert!(
            e.starts_with("disk-quota-unenforceable: not a fuse mount")
                && e.contains("0x9123683e")
                && e.contains("0x65735546"),
            "{e}"
        );
        // Only a changed device that is FUSE passes.
        assert!(verify_mount_identity(42, 43, FUSE_SUPER_MAGIC).is_ok());
    }

    #[test]
    fn fuse2fs_path_pins_or_refuses_never_falls_back() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("farmd-fuse2fs-{}", unique_suffix()));
        let bin = dir.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let script = |name: &str, body: &str| {
            let p = dir.join(name);
            std::fs::write(&p, body).unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
            p
        };
        // The real -V shape: the tool's line on stderr, libfuse's on
        // stdout.
        let pinned = script(
            "pinned-fuse2fs",
            "#!/bin/sh\necho 'fuse2fs 9.9.9 (test)' >&2\necho 'FUSE library version 3.0'\n",
        );
        // What PATH discovery would find, present throughout, so a
        // fallback has somewhere wrong to land.
        std::fs::write(bin.join("fuse2fs"), b"system stack").unwrap();
        let cfg = |v: serde_json::Value| {
            serde_json::from_value::<GovernorConfig>(v)
                .unwrap()
                .resolve()
        };
        let r = cfg(serde_json::json!({"profile": "devserver",
            "disk_quota": "ext4-image", "fuse2fs_path": pinned}))
        .unwrap();
        assert_eq!(r.fuse2fs_path.as_deref(), Some(pinned.as_path()));
        assert_eq!(
            cfg(serde_json::json!({"profile": "devserver"}))
                .unwrap()
                .fuse2fs_path,
            None
        );
        // Strict JSON: a misspelled pin is refused, not ignored into
        // PATH discovery.
        assert!(serde_json::from_value::<GovernorConfig>(
            serde_json::json!({"profile": "devserver", "fuse2fs_bin": pinned})
        )
        .is_err());
        let plain = dir.join("plain");
        std::fs::write(&plain, b"not a program").unwrap();
        for (v, why) in [
            (serde_json::json!("fuse2fs"), "is not absolute"),
            (serde_json::json!(dir.join("absent")), "no PATH fallback"),
            (serde_json::json!(plain), "is not executable"),
            (serde_json::json!(bin), "is not a regular file"),
        ] {
            let e = cfg(serde_json::json!({"profile": "devserver",
                "disk_quota": "ext4-image", "fuse2fs_path": v}))
            .unwrap_err();
            assert!(
                e.starts_with("governor-config: fuse2fs_path") && e.contains(why),
                "{why}: {e}"
            );
        }
        // Unset is PATH discovery, as the resolved path; set wins
        // over a PATH that holds another; set-but-gone refuses at
        // mount time too, with that same PATH on offer.
        assert_eq!(
            fuse2fs_tool_on(None, bin.as_os_str()).unwrap(),
            bin.join("fuse2fs").display().to_string()
        );
        assert_eq!(
            fuse2fs_tool_on(Some(&pinned), bin.as_os_str()).unwrap(),
            pinned.display().to_string()
        );
        let e = fuse2fs_tool_on(Some(&dir.join("absent")), bin.as_os_str()).unwrap_err();
        assert!(
            e.starts_with("disk-quota-unenforceable: fuse2fs_path")
                && e.contains("no PATH fallback"),
            "{e}"
        );
        assert!(fuse2fs_tool_on(None, dir.join("empty").as_os_str())
            .unwrap_err()
            .contains("no fuse2fs"));
        // Doctor names the resolved pin and both -V streams, and a
        // -V that fails is reported, never a verdict.
        let line = fuse2fs_doctor_line(Some(&pinned));
        assert!(
            line.contains(&pinned.display().to_string())
                && line.contains("configured fuse2fs_path, no PATH fallback")
                && line.contains("fuse2fs 9.9.9 (test); FUSE library version 3.0")
                && line.contains("the version is not a gate"),
            "{line}"
        );
        let broken = script("broken-fuse2fs", "#!/bin/sh\nexit 3\n");
        let line = fuse2fs_doctor_line(Some(&broken));
        assert!(
            line.contains("-V unavailable") && line.contains("the version is not a gate"),
            "{line}"
        );
        let line = fuse2fs_doctor_line(Some(&dir.join("absent")));
        assert!(
            line.contains("disk-quota-unenforceable: fuse2fs_path"),
            "{line}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn doctor_creates_absent_state_700_and_names_a_wider_one() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("farmd-doctor-state-{}", unique_suffix()));
        std::fs::create_dir_all(&dir).unwrap();
        // A pin that is not there refuses the mount probe by name, so
        // no correct FUSE stack (and no mount) is needed: the state
        // root must be right whether the probe passes or refuses.
        let mut r = resolved(
            r#"{"profile":"devserver","disk_quota":"ext4-image",
                "probe":{"kind":"file","path":"/nonexistent-farmd-doctor-probe"}}"#,
        );
        r.fuse2fs_path = Some(dir.join("absent-fuse2fs"));
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        // Absent: created 700, not umask-default, and the worker's
        // own first check accepts it afterwards.
        let state = dir.join("absent-state");
        let (lines, healthy) = doctor_lines(&r, 4000, 1 << 30, false, &state);
        assert!(!healthy, "the absent pin must refuse: {lines:?}");
        assert_eq!(mode(&state), 0o700, "{lines:?}");
        assert!(secure_state_root(&state).is_ok());
        // Existing wider: named, nonzero, neither chmodded nor
        // probed under (no probe directory was created in it).
        let wide = dir.join("wide-state");
        std::fs::create_dir(&wide).unwrap();
        std::fs::set_permissions(&wide, std::fs::Permissions::from_mode(0o755)).unwrap();
        let (lines, healthy) = doctor_lines(&r, 4000, 1 << 30, false, &wide);
        assert!(!healthy, "{lines:?}");
        assert!(
            lines.iter().any(|l| l.contains("state-permissions")),
            "{lines:?}"
        );
        assert_eq!(mode(&wide), 0o755, "doctor must not chmod it");
        assert_eq!(std::fs::read_dir(&wide).unwrap().count(), 0);
        // Existing 700: probed as before (the pin refuses, not the
        // state), mode untouched.
        let (lines, _) = doctor_lines(&r, 4000, 1 << 30, false, &state);
        assert!(
            !lines.iter().any(|l| l.contains("state-permissions")),
            "{lines:?}"
        );
        assert_eq!(mode(&state), 0o700);
        // disk_quota none never probes and creates nothing, as before.
        let mut none = r.clone();
        none.disk_quota = "none".into();
        let untouched = dir.join("none-state");
        let _ = doctor_lines(&none, 4000, 1 << 30, false, &untouched);
        assert!(!untouched.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
