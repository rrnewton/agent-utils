//! Foreground-aware governor inside `farmd worker` (#3008
//! job-farm-prototype): a delegated cgroup v2 scope, a presence probe, a
//! pure ramp/shed state machine, and hard aggregate plus per-job CPU,
//! memory, and pids caps. CPU sheds in the same tick the user returns;
//! memory cannot do the same without killing resident jobs, so admission
//! stops, `memory.high` drops, and `memory.max` ratchets down as the
//! resident set falls (`memory_shedding` says so until it arrives).
//! Same-UID hostile code can modify delegated cgroups: hard kernel
//! enforcement for cooperative work, not a security boundary.

use crate::*;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::io::Read;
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

/// Run argv without a shell, capped stdout, hard timeout.
fn run_capped(argv: &[String], timeout: Duration) -> Result<String, String> {
    let mut child = Command::new(&argv[0])
        .args(&argv[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .map_err(|e| format!("{}: {e}", argv[0]))?;
    let mut out = child.stdout.take().unwrap();
    let reader = std::thread::spawn(move || {
        let mut b = Vec::new();
        let _ = out.by_ref().take(256 * 1024).read_to_end(&mut b);
        b
    });
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) if Instant::now() >= deadline => {
                let pid = child.id() as i32;
                if pid > 1 {
                    unsafe { libc::kill(-pid, libc::SIGKILL) };
                }
                let _ = child.wait();
                let _ = reader.join();
                return Err(format!("{}: timeout {}ms", argv[0], timeout.as_millis()));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(5)),
            Err(e) => return Err(format!("{}: {e}", argv[0])),
        }
    };
    let bytes = reader.join().unwrap_or_default();
    if status.success() {
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    } else {
        Err(format!("{}: {status}", argv[0]))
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
    let ids: Vec<String> = list
        .lines()
        .filter_map(|l| l.split_whitespace().next())
        .filter(|i| safe_id(i))
        .take(256)
        .map(str::to_string)
        .collect();
    if ids.is_empty() {
        return Observation::new("absent", None, "login", "no sessions".into());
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
    let inhibitor = run(&[
        "busctl",
        "--system",
        "--json=short",
        "call",
        "org.freedesktop.login1",
        "/org/freedesktop/login1",
        "org.freedesktop.login1.Manager",
        "ListInhibitors",
    ])
    .ok()
    .and_then(|v| serde_json::from_str::<serde_json::Value>(&v).ok())
    .is_some_and(|v| {
        v["data"][0].as_array().is_some_and(|rows| {
            rows.iter().any(|row| {
                row[0]
                    .as_str()
                    .is_some_and(|w| w.split(':').any(|x| x == "idle"))
                    && row[3].as_str() == Some("block")
            })
        })
    });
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

/// `cpu.max` for millicores, 100 ms period. Zero is frozen jobs plus
/// the kernel minimum. Per-CPU bandwidth slices can overrun a cap
/// somewhat with many burners; the measured test records by how much.
fn cpu_max(milli: u64) -> String {
    format!("{} 100000", (milli * 100).max(1000))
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
fn cpuset_width(s: &str) -> Option<u64> {
    if s.is_empty() {
        return None;
    }
    let mut n = 0u64;
    for part in s.split(',') {
        match part.split_once('-') {
            Some((a, b)) => n += b.parse::<u64>().ok()?.saturating_sub(a.parse().ok()?) + 1,
            None => {
                part.parse::<u64>().ok()?;
                n += 1;
            }
        }
    }
    Some(n)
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
        if let Some(w) = cpuset_width(&cg_read(&dir.join("cpuset.cpus.effective"))) {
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

fn enable_controllers(dir: &Path) -> Result<(), String> {
    for c in ["cpu", "memory", "pids"] {
        cg_write(&dir.join("cgroup.subtree_control"), &format!("+{c}"))?;
    }
    let got = cg_read(&dir.join("cgroup.subtree_control"));
    if ["cpu", "memory", "pids"]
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

/// Ratcheted aggregate `memory.max`: never below resident (that OOMs),
/// never above the previous cap while shedding.
fn memory_ratchet(target: u64, current: u64, previous: Option<u64>) -> u64 {
    match previous {
        Some(p) if target < p => target.max(current).min(p.max(current)),
        _ => target.max(current),
    }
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
    registered: Mutex<Vec<PathBuf>>,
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
    fn apply_caps(&self, cpu: u64, memory: u64, ratchet: &mut Option<u64>) -> Result<bool, String> {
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
        let target = (self.base_memory * memory / 100) & !4095; // page-rounded, so readback matches
        cg_write_changed(&self.jobs.join("memory.high"), &target.max(1).to_string())?;
        let current: u64 = cg_read(&self.jobs.join("memory.current"))
            .parse()
            .unwrap_or(0);
        let max = memory_ratchet(target, current, *ratchet) & !4095;
        // memory.max 0 is legal but a floor of one page avoids EINVAL
        // variants; admission envelope stays exactly the target.
        cg_write_changed(&self.jobs.join("memory.max"), &max.max(4096).to_string())?;
        *ratchet = Some(max);
        Ok(current > target)
    }
    fn freeze(&self, frozen: bool) -> Result<(), String> {
        for root in self.registered.lock().unwrap().iter() {
            if root.exists() {
                cg_write(&root.join("cgroup.freeze"), if frozen { "1" } else { "0" })?;
            }
        }
        Ok(())
    }
}

/// One job's cgroup root and payload leaf.
pub struct JobCgroup {
    /// Job root (caps, freeze, kill).
    pub root: PathBuf,
    /// Payload leaf.
    pub leaf: PathBuf,
    runtime: Arc<Runtime>,
}
impl JobCgroup {
    /// `memory.events oom_kill` so far.
    pub fn oom_kills(&self) -> u64 {
        cg_read(&self.root.join("memory.events"))
            .lines()
            .find_map(|l| l.strip_prefix("oom_kill "))
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(0)
    }
    /// Unfreeze only this job, `cgroup.kill`, prove empty. Includes
    /// `setsid` descendants, unlike a process group.
    pub fn kill(&self) -> (bool, String) {
        let _ = cg_write(&self.root.join("cgroup.freeze"), "0");
        let _ = cg_write(&self.root.join("cgroup.kill"), "1");
        let deadline = Instant::now() + Duration::from_secs(5);
        while populated(&self.root) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        let gone = !populated(&self.root);
        (
            gone,
            format!(
                "cgroup.kill {}; populated=0: {gone}; oom_kill {}",
                self.root.display(),
                self.oom_kills()
            ),
        )
    }
    /// Whether anything still lives in the job cgroup.
    pub fn populated(&self) -> bool {
        populated(&self.root)
    }
    /// Unregister and remove leaf then root (best effort once empty).
    pub fn cleanup(&self) {
        self.runtime
            .registered
            .lock()
            .unwrap()
            .retain(|p| p != &self.root);
        let _ = cg_write(&self.root.join("cgroup.freeze"), "0");
        let _ = std::fs::remove_dir(&self.leaf);
        let _ = std::fs::remove_dir(&self.root);
    }
}

impl Runtime {
    /// Create and cap a job cgroup before spawn, from its declaration.
    pub fn create_job(
        self: &Arc<Self>,
        job_id: &str,
        generation: u64,
        res: &Resources,
    ) -> Result<JobCgroup, String> {
        let root = self.jobs.join(format!("job-{job_id}-g{generation}"));
        let leaf = root.join("supervisor");
        std::fs::create_dir(&root)
            .map_err(|e| format!("governor-cgroup: {}: {e}", root.display()))?;
        let setup = (|| -> Result<(), String> {
            enable_controllers(&root)?;
            std::fs::create_dir(&leaf).map_err(|e| e.to_string())?;
            cg_write_readback(&root.join("cpu.max"), &cpu_max(res.millicores()))?;
            cg_write(
                &root.join("memory.max"),
                &res.memory_bytes.max(4096).to_string(),
            )?;
            cg_write_readback(&root.join("memory.swap.max"), "0")?;
            cg_write(&root.join("memory.oom.group"), "1")?;
            cg_write_readback(&root.join("pids.max"), &self.r.pids_per_job.to_string())?;
            Ok(())
        })();
        if let Err(e) = setup {
            let _ = std::fs::remove_dir(&leaf);
            let _ = std::fs::remove_dir(&root);
            return Err(e);
        }
        self.registered.lock().unwrap().push(root.clone());
        if self.snapshot().frozen {
            let _ = cg_write(&root.join("cgroup.freeze"), "1");
        }
        Ok(JobCgroup {
            root,
            leaf,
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
impl External {
    fn sample(&mut self, jobs: &Path) -> u64 {
        let stat = std::fs::read_to_string("/proc/stat").unwrap_or_default();
        let fields: Vec<u64> = stat
            .lines()
            .next()
            .unwrap_or("")
            .split_whitespace()
            .skip(1)
            .filter_map(|v| v.parse().ok())
            .collect();
        if fields.len() < 5 {
            return self.percent;
        }
        // user nice system idle iowait irq softirq steal, in CLK_TCK.
        let tck = unsafe { libc::sysconf(libc::_SC_CLK_TCK) }.max(1) as u64;
        let busy: u64 = fields
            .iter()
            .sum::<u64>()
            .saturating_sub(fields[3] + fields[4]);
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
            let online = std::thread::available_parallelism()
                .map(|n| n.get() as u64)
                .unwrap_or(1);
            let external = busy_us
                .saturating_sub(self.busy_us)
                .saturating_sub(farm_us.saturating_sub(self.farm_us));
            self.percent = (external * 100 / (elapsed * online).max(1)).min(100);
        }
        self.at = Some(now);
        self.busy_us = busy_us;
        self.farm_us = farm_us;
        self.percent
    }
}

/// Start the governor in its promised scope, at the floor, then poll.
/// No scope, controllers, or lock is a named refusal, never unboxed.
pub fn start(
    r: Resolved,
    state_dir: &Path,
    cfg_milli: u64,
    cfg_memory: u64,
) -> Result<Arc<Runtime>, String> {
    let promised = std::env::var("FARMD_GOVERNOR_SCOPE")
        .map_err(|_| "governor-scope-unavailable: worker not in a delegated scope (start it via farmd worker)".to_string())?;
    let scope = own_cgroup()?;
    if scope
        .file_name()
        .is_none_or(|n| n.to_string_lossy() != promised)
    {
        return Err(format!(
            "governor-scope-unavailable: in {}, promised {promised}",
            scope.display()
        ));
    }
    let controllers = cg_read(&scope.join("cgroup.controllers"));
    if !["cpu", "memory", "pids"]
        .iter()
        .all(|c| controllers.split_whitespace().any(|x| x == *c))
    {
        return Err(format!(
            "governor-scope-unavailable: controllers {controllers:?}"
        ));
    }
    if cfg_milli == 0 || cfg_memory == 0 {
        return Err("governor-config: governed worker needs cpu and memory_bytes".into());
    }
    let lock_path = r.host_lock_file.clone().unwrap_or_else(|| {
        PathBuf::from(
            std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| state_dir.display().to_string()),
        )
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
    enable_controllers(&scope)?;
    enable_controllers(&jobs)?;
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
        _lock: lock,
    });
    let mut ratchet = None;
    rt.apply_caps(rt.r.cpu_floor, rt.r.memory_floor, &mut ratchet)?;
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
                    rt.publish(rt.ad(
                        (machine.cpu, machine.memory),
                        &state,
                        &o,
                        ext,
                        before.memory_shedding,
                        reason.clone(),
                    ));
                    let _ = rt.freeze(machine.cpu == 0);
                }
                match rt.apply_caps(machine.cpu, machine.memory, &mut ratchet) {
                    Ok(shedding) => {
                        if !shed {
                            let _ = rt.freeze(machine.cpu == 0);
                        }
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
                        rt.publish(ad);
                    }
                }
            }
        })
        .map_err(|e| format!("governor: cannot spawn poll thread: {e}"))?;
    Ok(rt)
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
        // Frozen jobs must thaw to die.
        if let Ok(entries) = std::fs::read_dir(&jobs) {
            for e in entries.flatten() {
                let _ = cg_write(&e.path().join("cgroup.freeze"), "0");
            }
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

/// Doctor lines without creating a scope.
pub fn doctor_lines(r: &Resolved, cfg_milli: u64, cfg_memory: u64) -> (Vec<String>, bool) {
    let own = own_cgroup().unwrap_or_else(|_| PathBuf::from("/sys/fs/cgroup"));
    let (milli, memory, notes) = base(cfg_milli, cfg_memory, &own);
    let help = run_capped(
        &["systemd-run".into(), "--help".into()],
        Duration::from_secs(2),
    )
    .unwrap_or_default();
    let scope_ok = help.contains("--slice-inherit");
    let controllers = cg_read(&own.join("cgroup.controllers"));
    let quota_ok = r.disk_quota == "none" || disk_tools().is_ok();
    let o = probe(r);
    (vec![
        format!("governor {}: cpu {}..{}% memory {}..{}% idle_after {}s step {} every {}s poll {}ms external_block {}% reserve {}%",
            r.profile, r.cpu_floor, r.cpu_ceiling, r.memory_floor, r.memory_ceiling,
            r.idle_after_secs, r.ramp_step, r.ramp_interval_secs, r.poll_ms, r.external_block, r.reserve_percent),
        format!("  base {milli} millicores {memory} bytes (configured {cfg_milli}/{cfg_memory}); {}", notes.join("; ")),
        format!("  scope: systemd-run slice-inherit={scope_ok} controllers={controllers:?}"),
        format!("  probe {}: {} idle_secs={:?} {}", r.probe.kind, o.state, o.idle_secs, o.reason),
        format!("  disk_quota {} (tools ok={quota_ok}); host profiles only, setup/checkout outside caps", r.disk_quota),
    ], scope_ok && quota_ok
        && ["cpu", "memory", "pids"].iter().all(|c| controllers.split_whitespace().any(|x| x == *c)))
}

fn disk_tools() -> Result<(String, String, String), String> {
    let find = |names: &[&str]| {
        names
            .iter()
            .find(|n| {
                Path::new(n).is_absolute() && Path::new(n).exists()
                    || std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
                        .any(|d| d.join(n).exists())
            })
            .map(|s| s.to_string())
    };
    Ok((
        find(&["/usr/sbin/mkfs.ext4", "mkfs.ext4"])
            .ok_or("disk-quota-unenforceable: no mkfs.ext4")?,
        find(&["fuse2fs"]).ok_or("disk-quota-unenforceable: no fuse2fs")?,
        find(&["fusermount3", "fusermount"]).ok_or("disk-quota-unenforceable: no fusermount")?,
    ))
}

/// A hard size for the attempt work directory: a real ext4 image of the
/// declared bytes, mounted unprivileged over FUSE, so the kernel
/// filesystem returns ENOSPC. Not polling, not tmpfs (which would spend
/// memory). Costs, named: FUSE speed and POSIX quirks, ext4 overhead
/// inside the declared bytes, checkout/log outside, and a same-UID
/// cooperative boundary. Btrfs qgroups and XFS project quotas need an
/// administrator to enable and are not claimed here.
pub struct DiskImage {
    mount: PathBuf,
    fusermount: String,
}
impl DiskImage {
    /// Create and mount an image of `bytes` over `work`.
    pub fn mount(attempt: &Path, work: &Path, bytes: u64) -> Result<DiskImage, String> {
        if bytes < 16 * 1024 * 1024 {
            return Err(format!(
                "disk-quota-unenforceable: {bytes} bytes under the 16 MiB ext4-image minimum"
            ));
        }
        let (mkfs, fuse2fs, fusermount) = disk_tools()?;
        let image = attempt.join("work.ext4");
        let f = std::fs::File::create(&image).map_err(|e| e.to_string())?;
        f.set_len(bytes)
            .map_err(|e| format!("disk-quota image: {e}"))?;
        drop(f);
        let run = |argv: Vec<String>| -> Result<(), String> {
            let out = Command::new(&argv[0])
                .args(&argv[1..])
                .stdin(Stdio::null())
                .output()
                .map_err(|e| format!("disk-quota-unenforceable: {}: {e}", argv[0]))?;
            if out.status.success() {
                Ok(())
            } else {
                Err(format!(
                    "disk-quota-unenforceable: {} {}: {}",
                    argv[0],
                    out.status,
                    truncate_str(&String::from_utf8_lossy(&out.stderr), 400)
                ))
            }
        };
        run(vec![
            mkfs,
            "-q".into(),
            "-F".into(),
            "-m".into(),
            "0".into(),
            image.display().to_string(),
        ])?;
        run(vec![
            fuse2fs,
            "-o".into(),
            "rw,fakeroot".into(),
            image.display().to_string(),
            work.display().to_string(),
        ])?;
        // Prove the mount is the sized filesystem, not the directory.
        let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
        let c = std::ffi::CString::new(work.display().to_string()).unwrap();
        if unsafe { libc::statvfs(c.as_ptr(), &mut st) } != 0
            || st.f_blocks * st.f_frsize > bytes + 1024 * 1024
        {
            let d = DiskImage {
                mount: work.to_path_buf(),
                fusermount,
            };
            drop(d);
            return Err("disk-quota-unenforceable: mounted size does not match the image".into());
        }
        Ok(DiskImage {
            mount: work.to_path_buf(),
            fusermount,
        })
    }
}
impl Drop for DiskImage {
    fn drop(&mut self) {
        let ok = Command::new(&self.fusermount)
            .args(["-u"])
            .arg(&self.mount)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        if !ok {
            let _ = Command::new(&self.fusermount)
                .args(["-uz"])
                .arg(&self.mount)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
            eprintln!(
                "farmd worker: disk-quota unmount of {} needed lazy detach",
                self.mount.display()
            );
        }
    }
}

/// Seccomp: no IP/packet sockets and no io_uring (whose socket op would
/// bypass the argument filter). Unix sockets stay, so this is the host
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
        f(BPF_LD_W_ABS, 0, 0, 0), // nr
        f(BPF_JMP_JEQ_K, 0, 1, uring),
        f(BPF_RET_K, 0, 0, errno),
        f(BPF_JMP_JEQ_K, 1, 0, socket),
        f(BPF_RET_K, 0, 0, allow),
        f(BPF_LD_W_ABS, 0, 0, 16), // args[0] domain
        f(BPF_JMP_JEQ_K, 0, 1, libc::AF_INET as u32),
        f(BPF_RET_K, 0, 0, errno),
        f(BPF_JMP_JEQ_K, 0, 1, libc::AF_INET6 as u32),
        f(BPF_RET_K, 0, 0, errno),
        f(BPF_JMP_JEQ_K, 0, 1, libc::AF_PACKET as u32),
        f(BPF_RET_K, 0, 0, errno),
        f(BPF_RET_K, 0, 0, allow),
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
/// exec argv without a shell. Cooperative nested tools inherit the job
/// cgroup through the delegated-cgroup environment.
pub fn exec_helper(args: &[String]) -> Result<(), String> {
    let (mut network, mut leaf, mut root, mut i) = ("none".to_string(), None, None, 0usize);
    while i < args.len() && args[i] != "--" {
        let v = args.get(i + 1).ok_or("__exec: missing value")?.clone();
        match args[i].as_str() {
            "--network" => network = v,
            "--cgroup" => leaf = Some(v),
            "--job-cgroup" => root = Some(v),
            other => return Err(format!("__exec: unknown {other}")),
        }
        i += 2;
    }
    let argv = args
        .get(i + 1..)
        .filter(|a| !a.is_empty())
        .ok_or("__exec: no argv")?;
    if let Some(leaf) = &leaf {
        let _ = std::fs::write("/proc/self/oom_score_adj", "500");
        cg_write(
            &Path::new(leaf).join("cgroup.procs"),
            &std::process::id().to_string(),
        )?;
    }
    if network == "none" {
        block_ip_sockets()?;
    } else if network != "host" {
        return Err(format!("network-{network}-unenforceable: host payload"));
    }
    let mut cmd = Command::new(&argv[0]);
    cmd.args(&argv[1..]);
    if let Some(root) = root {
        cmd.env("FARMD_DELEGATED_CGROUP", &root)
            .env("DAGRUN_DELEGATED_CGROUP", &root);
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
        assert_eq!(memory_ratchet(50, 85, Some(90)), 85);
        assert_eq!(memory_ratchet(50, 40, Some(85)), 50);
        assert_eq!(memory_ratchet(90, 40, Some(50)), 90);
        assert_eq!(cpuset_width("0-3,8,10-11"), Some(7));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
