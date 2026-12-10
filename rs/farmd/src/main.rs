//! farmd: per-box farm governor. Local use first, CI second, backfill last.
//!
//! Events in (host helper over loopback TCP, CI worker processes, manual
//! override), cgroup limits out (farm.slice cpu.max, cgroup.kill of the backfill
//! slices). Every change of decision is logged as one JSON line with its cause.
//!
//! Subcommands:
//!   farmd daemon [--config PATH]   run the governor (normally a systemd unit)
//!   farmd status                   print the daemon's current state
//!   farmd gaming on|off            manual "I'm gaming" override from inside the box
//!   farmd report [LOG...]          per-box timeline summary, throttle accounting, anomalies

mod policy;

use policy::{decide, Config as PolicyConfig, Decision, Level, Signals};
use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const DEFAULT_LISTEN: &str = "127.0.0.1:47811";

#[derive(Clone, Debug)]
struct Cfg {
    listen: String,
    poll_ms: u64,
    helper_expected: bool,
    /// CI runner containers' slice, relative to the farm slice.
    ci_slice: String,
    /// Processes an idle runner container holds.
    ci_idle_procs: usize,
    /// Hold backfill off this long after the last reason to block it ends.
    restore_after_s: f64,
    selfplay_units: Vec<String>,
    train_units: Vec<String>,
    /// HTCondor jobs' cgroup, relative to the farm slice (htc-job-wrapper.sh puts every job there).
    htc_jobs: String,
    /// Backstop: kill HTCondor jobs still running this long after backfill stopped being
    /// allowed. The grace lets HTCondor evict first, so the job goes back to the queue idle.
    htc_grace_s: f64,
    log: PathBuf,
    state: PathBuf,
    cgroup_base: PathBuf,
    policy: PolicyConfig,
    /// Log-only mode (`log_only = true`, old name `dry_run`): decide and log
    /// every signal, change nothing. For detection data on boxes we do not own.
    dry_run: bool,
    /// `kill_mode = live` lets farmd kill cgroups and stop units; anything else (default
    /// `dryrun`) only logs what it would kill. Owner rule, December 7, 2026.
    kills_live: bool,
    /// Generic "box is busy" hook: a command run every busy_interval_ms; exit 0
    /// with a reason on stdout = busy (clears self-play like CI). Projects put
    /// their own check here (e.g. a validate queue); farmd knows no project.
    busy_cmd: String,
    busy_interval_ms: u64,
}

fn home() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/root".into()))
}

fn state_dir() -> PathBuf {
    std::env::var("XDG_STATE_HOME").map(PathBuf::from).unwrap_or_else(|_| home().join(".local/state")).join("farm")
}

fn default_config_path() -> PathBuf {
    std::env::var("XDG_CONFIG_HOME").map(PathBuf::from).unwrap_or_else(|_| home().join(".config")).join("farm/farm.conf")
}

/// The cgroup subtree this governor may write: the systemd user manager's tree
/// when it runs as a user service, the root otherwise.
fn detect_cgroup_base() -> PathBuf {
    let own = fs::read_to_string("/proc/self/cgroup").unwrap_or_default();
    let path = own.lines().find_map(|l| l.strip_prefix("0::")).unwrap_or("/");
    let mut base = PathBuf::from("/sys/fs/cgroup");
    for comp in path.trim_start_matches('/').split('/') {
        base.push(comp);
        if comp.starts_with("user@") && comp.ends_with(".service") {
            return base;
        }
    }
    PathBuf::from("/sys/fs/cgroup")
}

fn is_wsl() -> bool {
    fs::read_to_string("/proc/sys/kernel/osrelease").map(|s| s.to_lowercase().contains("microsoft")).unwrap_or(false)
}

fn load_cfg(path: &Path) -> Cfg {
    let mut kv: HashMap<String, String> = HashMap::new();
    if let Ok(text) = fs::read_to_string(path) {
        for line in text.lines() {
            let line = line.split('#').next().unwrap_or("").trim();
            if let Some((k, v)) = line.split_once('=') {
                kv.insert(k.trim().to_string(), v.trim().to_string());
            }
        }
    }
    let get = |k: &str, d: &str| kv.get(k).cloned().unwrap_or_else(|| d.to_string());
    let num = |k: &str, d: f64| get(k, &d.to_string()).parse::<f64>().unwrap_or(d);
    let list = |k: &str, d: &str| -> Vec<String> {
        get(k, d).split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect()
    };
    let base = match get("cgroup_base", "auto").as_str() {
        "auto" => detect_cgroup_base(),
        p => PathBuf::from(p),
    };
    let helper_default = if is_wsl() { "true" } else { "false" };
    Cfg {
        listen: get("listen", DEFAULT_LISTEN),
        poll_ms: num("poll_ms", 200.0) as u64,
        helper_expected: get("helper_expected", helper_default) == "true",
        ci_slice: get("ci_slice", "farm-ci.slice"),
        ci_idle_procs: num("ci_idle_procs", 3.0) as usize,
        restore_after_s: num("restore_after_s", 30.0),
        selfplay_units: list("selfplay_units", "farm-worker.service"),
        train_units: list("train_units", ""),
        htc_jobs: get("htc_jobs", "farm-htc.slice/farm-htc.service/jobs"),
        htc_grace_s: num("htc_grace_s", 3.0),
        log: PathBuf::from(get("log", &state_dir().join("decisions.jsonl").to_string_lossy())),
        state: PathBuf::from(get("state", &state_dir().join("state.json").to_string_lossy())),
        cgroup_base: base,
        policy: PolicyConfig {
            idle_threshold_s: num("idle_threshold_s", 300.0),
            helper_stale_s: num("helper_stale_s", 10.0),
            desktop_cpu_pct: num("desktop_cpu_pct", 50.0) as u32,
            gaming_cpu_pct: num("gaming_cpu_pct", 10.0) as u32,
            gpu_demand_pct: num("gpu_demand_pct", 25.0),
            gpu_demand_mb: num("gpu_demand_mb", 3072.0),
            cpu_demand_pct: num("cpu_demand_pct", 25.0),
            free_ram_min_mb: num("free_ram_min_mb", 4096.0),
        },
        dry_run: get("log_only", &get("dry_run", "false")) == "true",
        kills_live: get("kill_mode", "dryrun") == "live",
        busy_cmd: get("busy_cmd", ""),
        busy_interval_ms: num("busy_interval_ms", 1000.0) as u64,
    }
}

fn now_s() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

fn json_str(s: &str) -> String {
    let mut o = String::from("\"");
    for ch in s.chars() {
        match ch {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            c if (c as u32) < 0x20 => o.push_str(&format!("\\u{:04x}", c as u32)),
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

/// What the host helper last told us.
#[derive(Clone, Debug, Default)]
struct HelperState {
    at: Option<Instant>,
    input_idle_s: f64,
    game: Option<String>,
    button: bool,
    host: String,
    /// Forensics from the host: foreground process, top CPU and GPU processes.
    fg: String,
    topcpu: String,
    topgpu: String,
    /// Demand by host programs outside the VM (helper keys gpu=, gpumb=, cpu=, freemb=).
    gpu_other_pct: Option<f64>,
    gpu_other_mb: Option<f64>,
    cpu_other_pct: Option<f64>,
    free_ram_mb: Option<f64>,
}

#[derive(Default)]
struct Shared {
    helper: HelperState,
    manual_gaming: bool,
    status_line: String,
    /// One-line state for the host helper's tray ("ack level=... cause=...").
    ack_line: String,
    /// Start of the current occupied stretch (user-active or gaming), if any.
    stretch_start: Option<f64>,
    labels: PathBuf,
    /// Reason from busy_cmd, if the box is busy.
    busy: Option<String>,
}

/// Parse `state idle_ms=1234 game=foo.exe button=0 host=NAME` from the helper.
fn parse_helper(line: &str, h: &mut HelperState) {
    for tok in line.split_whitespace().skip(1) {
        if let Some((k, v)) = tok.split_once('=') {
            match k {
                "idle_ms" => h.input_idle_s = v.parse::<f64>().unwrap_or(0.0) / 1000.0,
                "game" => h.game = if v.is_empty() || v == "-" { None } else { Some(v.to_string()) },
                "button" => h.button = v == "1",
                "host" => h.host = v.to_string(),
                "fg" => h.fg = v.to_string(),
                "topcpu" => h.topcpu = v.to_string(),
                "topgpu" => h.topgpu = v.to_string(),
                "gpu" => h.gpu_other_pct = v.parse().ok(),
                "gpumb" => h.gpu_other_mb = v.parse().ok(),
                "cpu" => h.cpu_other_pct = v.parse().ok(),
                "freemb" => h.free_ram_mb = v.parse().ok(),
                _ => {}
            }
        }
    }
    h.at = Some(Instant::now());
}

/// Run the busy hook on its own thread so a slow command never delays a kill.
fn busy_loop(cmd: String, every: Duration, shared: Arc<Mutex<Shared>>, wake: mpsc::Sender<()>) {
    loop {
        let out = Command::new("sh").arg("-c").arg(&cmd).output();
        let busy = match out {
            Ok(o) if o.status.success() => {
                let r = String::from_utf8_lossy(&o.stdout).lines().next().unwrap_or("busy").trim().to_string();
                Some(if r.is_empty() { "busy".into() } else { r })
            }
            _ => None,
        };
        let changed = {
            let mut sh = shared.lock().unwrap();
            let c = sh.busy != busy;
            sh.busy = busy;
            c
        };
        if changed {
            let _ = wake.send(());
        }
        std::thread::sleep(every);
    }
}

fn serve(listen: String, shared: Arc<Mutex<Shared>>, wake: mpsc::Sender<()>) {
    let listener = match TcpListener::bind(&listen) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("farmd: ERROR cannot listen on {listen}: {e}");
            std::process::exit(2);
        }
    };
    for stream in listener.incoming().flatten() {
        let shared = shared.clone();
        let wake = wake.clone();
        std::thread::spawn(move || handle_conn(stream, shared, wake));
    }
}

fn handle_conn(stream: TcpStream, shared: Arc<Mutex<Shared>>, wake: mpsc::Sender<()>) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(120)));
    let mut out = match stream.try_clone() {
        Ok(s) => s,
        Err(_) => return,
    };
    for line in BufReader::new(stream).lines() {
        let Ok(line) = line else { break };
        let reply = {
            let mut sh = shared.lock().unwrap();
            match line.split_whitespace().next().unwrap_or("") {
                "state" => {
                    parse_helper(&line, &mut sh.helper);
                    Some(sh.ack_line.clone())
                }
                // label real|false-positive [STRETCH_TS] [note...]: a reviewer's (or the
                // tray's "Not me") verdict on an occupied stretch; default = current one.
                "label" => {
                    let mut it = line.split_whitespace().skip(1);
                    let verdict = it.next().unwrap_or("");
                    let rest: Vec<&str> = it.collect();
                    let (stretch, note) = match rest.first().and_then(|t| t.parse::<f64>().ok()) {
                        Some(t) => (Some(t), rest[1..].join(" ")),
                        None => (sh.stretch_start, rest.join(" ")),
                    };
                    if !matches!(verdict, "real" | "false-positive") {
                        Some("error verdict must be real or false-positive".to_string())
                    } else if let Some(t) = stretch {
                        let rec = format!("{{\"ts\":{:.3},\"stretch\":{:.3},\"verdict\":{},\"note\":{}}}",
                            now_s(), t, json_str(verdict), json_str(&note));
                        let ok = fs::OpenOptions::new().create(true).append(true).open(&sh.labels)
                            .and_then(|mut f| writeln!(f, "{rec}")).is_ok();
                        Some(if ok { format!("ok labelled stretch {t:.3} {verdict}") } else { "error writing labels".into() })
                    } else {
                        Some("error no occupied stretch now; give its start ts".to_string())
                    }
                }
                "gaming" => {
                    sh.manual_gaming = line.split_whitespace().nth(1) == Some("on");
                    Some(format!("ok manual_gaming={}", sh.manual_gaming))
                }
                "status" => Some(sh.status_line.clone()),
                _ => Some("error unknown command".to_string()),
            }
        };
        let _ = wake.send(());
        if let Some(r) = reply {
            let _ = writeln!(out, "{r}");
        }
    }
}

/// Is any CI job running? Each runner container lives in its own scope under
/// the CI slice. An idle GitHub runner holds exactly `idle_procs` processes
/// (run.sh, run-helper.sh, Runner.Listener); a job adds Runner.Worker and its
/// children. We read only the kernel's per-cgroup process lists (a few small
/// files per runner), never a /proc crawl (owner, December 7, 2026: crawling
/// /proc is slow on big machines and cannot give an atomic summary).
fn ci_active(ci_slice: &Path, idle_procs: usize) -> Option<String> {
    fn procs(dir: &Path) -> usize {
        let own = fs::read_to_string(dir.join("cgroup.procs")).map(|t| t.lines().count()).unwrap_or(0);
        let kids: usize = fs::read_dir(dir).map(|rd| rd.flatten()
            .filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false))
            .map(|e| procs(&e.path())).sum()).unwrap_or(0);
        own + kids
    }
    let rd = fs::read_dir(ci_slice).ok()?;
    for e in rd.flatten() {
        if !e.file_type().map(|t| t.is_dir()).unwrap_or(false) {
            continue;
        }
        let n = procs(&e.path());
        if n > idle_procs {
            let name = e.file_name().to_string_lossy().chars().take(19).collect::<String>();
            return Some(format!("{name} procs={n}"));
        }
    }
    None
}

fn write_if_changed(path: &Path, val: &str, dry: bool) -> Result<bool, String> {
    let cur = fs::read_to_string(path).unwrap_or_default();
    if cur.trim() == val {
        return Ok(false);
    }
    if dry {
        return Ok(true);
    }
    fs::write(path, val).map(|_| true).map_err(|e| format!("{}: {e}", path.display()))
}

fn cgroup_populated(dir: &Path) -> bool {
    fs::read_to_string(dir.join("cgroup.events")).map(|s| s.contains("populated 1")).unwrap_or(false)
}

/// Kill the processes in `dir` and stop `units`, or, unless `live`, only record that we would.
/// The dry-run record is written once per blocking episode (the caller clears `warned`).
fn kill_or_would(name: &'static str, dir: &Path, units: &[String], live: bool,
                 warned: &mut std::collections::HashSet<&'static str>,
                 actions: &mut Vec<String>, errors: &mut Vec<String>) {
    if !cgroup_populated(dir) {
        return;
    }
    if live {
        match kill_cgroup(dir, false) {
            Ok(true) => {
                actions.push(format!("kill {name}"));
                systemctl_user("stop", units, false);
            }
            Ok(false) => {}
            Err(e) => errors.push(e),
        }
    } else if warned.insert(name) {
        actions.push(format!("WOULD kill {name} (kill_mode=dryrun)"));
        if !units.is_empty() {
            actions.push(format!("WOULD stop {}", units.join(" ")));
        }
        eprintln!("farmd: WARNING: would kill {name} ({}) and stop {units:?}; kill_mode=dryrun, nothing signalled", dir.display());
    }
}

fn kill_cgroup(dir: &Path, dry: bool) -> Result<bool, String> {
    if !cgroup_populated(dir) {
        return Ok(false);
    }
    if dry {
        return Ok(true);
    }
    fs::write(dir.join("cgroup.kill"), "1").map(|_| true).map_err(|e| format!("{}: {e}", dir.display()))
}

fn systemctl_user(verb: &str, units: &[String], dry: bool) {
    if units.is_empty() || dry {
        return;
    }
    let mut cmd = Command::new("systemctl");
    if std::env::var("FARM_SYSTEM").is_err() {
        cmd.arg("--user");
    }
    // --no-block: never let a slow unit hold up the governor loop.
    let _ = cmd.arg("--no-block").arg(verb).args(units).status();
}

fn cmd_out(prog: &str, args: &[&str]) -> String {
    Command::new(prog).args(args).output().map(|o| String::from_utf8_lossy(&o.stdout).to_string()).unwrap_or_default()
}

/// Forensic snapshot: what the box was doing when the detector decided. There
/// is no ground truth for false positives; these are what a reviewer (agent
/// first, human when unclear) reads to label a stretch real use or not.
fn snapshot_line(head: String, h: &HelperState) -> String {
    let top = |key: &str| -> String {
        cmd_out("ps", &["-eo", "pcpu,rss,comm", &format!("--sort=-{key}"), "--no-headers"])
            .lines().take(5).map(|l| l.split_whitespace().collect::<Vec<_>>().join(" ")).collect::<Vec<_>>().join("; ")
    };
    let smi = ["nvidia-smi", "/usr/lib/wsl/lib/nvidia-smi"].iter().map(|p| cmd_out(p, &["--query-gpu=memory.used,utilization.gpu", "--format=csv,noheader"]))
        .find(|o| !o.trim().is_empty()).unwrap_or_default();
    let gpu_procs = cmd_out("nvidia-smi", &["--query-compute-apps=pid,process_name,used_memory", "--format=csv,noheader"]);
    format!("{head},\"guest_top_cpu\":{},\"guest_top_mem\":{},\"gpu\":{},\"gpu_procs\":{},\"host_fg\":{},\"host_top_cpu\":{},\"host_top_gpu\":{},\"host_input_idle_s\":{:.1}}}",
        json_str(&top("pcpu")), json_str(&top("rss")), json_str(smi.trim()), json_str(gpu_procs.trim().replace('\n', "; ").as_str()),
        json_str(&h.fg), json_str(&h.topcpu), json_str(&h.topgpu), h.input_idle_s)
}

struct Accounting {
    since: Instant,
    last: Instant,
    secs: HashMap<&'static str, f64>,
    no_input_throttle_s: f64,
}

fn daemon(cfg: Cfg) {
    let shared = Arc::new(Mutex::new(Shared { labels: cfg.log.with_file_name("labels.jsonl"), ..Default::default() }));
    let snapshots = cfg.log.with_file_name("snapshots.jsonl");
    let mut last_snapshot = Instant::now();
    let (tx, rx) = mpsc::channel();
    {
        let (l, s, t) = (cfg.listen.clone(), shared.clone(), tx.clone());
        std::thread::spawn(move || serve(l, s, t));
    }
    if !cfg.busy_cmd.is_empty() {
        let (c, e, s, t) = (cfg.busy_cmd.clone(), Duration::from_millis(cfg.busy_interval_ms), shared.clone(), tx.clone());
        std::thread::spawn(move || busy_loop(c, e, s, t));
    }
    if let Some(p) = cfg.log.parent() {
        let _ = fs::create_dir_all(p);
    }
    let mut log = fs::OpenOptions::new().create(true).append(true).open(&cfg.log).expect("open decision log");
    let farm = cfg.cgroup_base.join("farm.slice");
    let selfplay = farm.join("farm-selfplay.slice");
    let train = farm.join("farm-train.slice");
    let htc_jobs = farm.join(&cfg.htc_jobs);
    let mut backfill_blocked_since: Option<Instant> = None;
    let kills_live = cfg.kills_live && !cfg.dry_run;
    let mut warned: std::collections::HashSet<&'static str> = std::collections::HashSet::new();
    let ci_dir = farm.join(&cfg.ci_slice);
    let ncpu = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1) as u64;
    eprintln!("farmd: base={} ncpu={ncpu} helper_expected={} dry_run={} kill_mode={}", cfg.cgroup_base.display(), cfg.helper_expected, cfg.dry_run, if cfg.kills_live && !cfg.dry_run { "live" } else { "dryrun" });

    let mut prev: Option<(Decision, Option<String>)> = None;
    let mut prev_busy: Option<String> = None;
    let opt = |v: Option<f64>| v.map(|x| format!("{x:.0}")).unwrap_or_else(|| "null".into());
    let mut last_blocked_selfplay: Option<Instant> = None;
    let mut last_blocked_train: Option<Instant> = None;
    let mut last_start_selfplay: Option<Instant> = None;
    let mut last_start_train: Option<Instant> = None;
    let mut acct = Accounting { since: Instant::now(), last: Instant::now(), secs: HashMap::new(), no_input_throttle_s: 0.0 };
    let mut last_state_write = Instant::now() - Duration::from_secs(60);
    let mut last_logged = Instant::now();
    let box_name = fs::read_to_string("/proc/sys/kernel/hostname").map(|s| s.trim().to_string()).unwrap_or_default();

    loop {
        let _ = rx.recv_timeout(Duration::from_millis(cfg.poll_ms));
        while rx.try_recv().is_ok() {}
        let tick = Instant::now();
        let ci = ci_active(&ci_dir, cfg.ci_idle_procs);
        let (sig, host) = {
            let sh = shared.lock().unwrap();
            (
                Signals {
                    helper_age_s: sh.helper.at.map(|t| t.elapsed().as_secs_f64()),
                    input_idle_s: sh.helper.input_idle_s,
                    game: sh.helper.game.clone(),
                    button: sh.helper.button,
                    manual_gaming: sh.manual_gaming,
                    ci_active: ci.is_some(),
                    helper_expected: cfg.helper_expected,
                    queue_busy: sh.busy.clone(),
                    host_gpu_other_pct: sh.helper.gpu_other_pct,
                    host_gpu_other_mb: sh.helper.gpu_other_mb,
                    host_cpu_other_pct: sh.helper.cpu_other_pct,
                    host_free_ram_mb: sh.helper.free_ram_mb,
                },
                sh.helper.host.clone(),
            )
        };
        let d = decide(&sig, &cfg.policy);

        // Apply. Kills first: they are the latency-critical path.
        let mut actions: Vec<String> = Vec::new();
        let mut errors: Vec<String> = Vec::new();
        // Kills are DRY-RUN unless kill_mode = live (owner, December 7, 2026): a would-be kill is
        // logged once per blocking episode as "WOULD kill ..." and nothing is signalled.
        // CPU throttling (cpu.max below) stays live: it is the gentle lever.
        if d.selfplay_allowed {
            warned.remove("selfplay");
        } else {
            last_blocked_selfplay = Some(tick);
            kill_or_would("selfplay", &selfplay, &cfg.selfplay_units, kills_live, &mut warned, &mut actions, &mut errors);
        }
        // HTCondor backstop: HTCondor reacts first (the startd reads our decision);
        // only if a job is still there after the grace would we kill it.
        if d.selfplay_allowed {
            backfill_blocked_since = None;
            warned.remove("htc");
        } else {
            let since = *backfill_blocked_since.get_or_insert(tick);
            if since.elapsed().as_secs_f64() >= cfg.htc_grace_s {
                kill_or_would("htc", &htc_jobs, &[], kills_live, &mut warned, &mut actions, &mut errors);
            }
        }
        if d.train_allowed {
            warned.remove("train");
        } else {
            last_blocked_train = Some(tick);
            kill_or_would("train", &train, &cfg.train_units, kills_live, &mut warned, &mut actions, &mut errors);
        }
        let quota = match d.farm_cpu_pct {
            None => "max 100000".to_string(),
            Some(p) => format!("{} 100000", (ncpu * 100_000 * p as u64 / 100).max(1000)),
        };
        if farm.is_dir() {
            match write_if_changed(&farm.join("cpu.max"), &quota, cfg.dry_run) {
                Ok(true) => actions.push(format!("farm cpu.max={quota}")),
                Ok(false) => {}
                Err(e) => errors.push(e),
            }
        }
        let held = |t: Option<Instant>| t.map(|t| t.elapsed().as_secs_f64() < cfg.restore_after_s).unwrap_or(false);
        let apply_us = tick.elapsed().as_micros();

        // Starts are not latency-critical: hold off restore_after_s after the
        // last block (hysteresis) and retry a failed start at most that often.
        let quiet = |t: Option<Instant>| t.map(|t| t.elapsed().as_secs_f64() >= cfg.restore_after_s).unwrap_or(true);
        if d.selfplay_allowed && !held(last_blocked_selfplay) && quiet(last_start_selfplay)
            && !cfg.selfplay_units.is_empty() && !cgroup_populated(&selfplay) {
            systemctl_user("start", &cfg.selfplay_units, cfg.dry_run);
            actions.push("start selfplay".into());
            last_start_selfplay = Some(tick);
        }
        if d.train_allowed && !held(last_blocked_train) && quiet(last_start_train)
            && !cfg.train_units.is_empty() && !cgroup_populated(&train) {
            systemctl_user("start", &cfg.train_units, cfg.dry_run);
            actions.push("start train".into());
            last_start_train = Some(tick);
        }

        // Accounting.
        let dt = acct.last.elapsed().as_secs_f64();
        acct.last = Instant::now();
        let class = if d.level != Level::Idle { d.level.name() } else if sig.ci_active { "ci" } else { "idle" };
        *acct.secs.entry(class).or_insert(0.0) += dt;
        if d.no_input_throttle {
            acct.no_input_throttle_s += dt;
        }

        // Log a change of level, CI, audit flag or kind of cause; a ticking
        // seconds count inside the cause is not a change.
        let kind = |c: &str| c.chars().filter(|ch| !ch.is_ascii_digit()).collect::<String>();
        let busy_changed = prev_busy != sig.queue_busy;
        prev_busy = sig.queue_busy.clone();
        let changed = busy_changed || match &prev {
            None => true,
            Some((p, pci)) => p.level != d.level || *pci != ci
                || p.no_input_throttle != d.no_input_throttle || kind(&p.cause) != kind(&d.cause),
        };
        // A heartbeat line every 10 minutes lets the report tell "state held"
        // from "governor was down" (a gap with no heartbeat).
        let heartbeat = last_logged.elapsed() >= Duration::from_secs(600);
        if changed || heartbeat || !actions.is_empty() || !errors.is_empty() {
            last_logged = Instant::now();
            let state = if d.level == Level::Gaming { "gaming" } else if d.level == Level::Desktop { "user-active" }
                else if ci.is_some() { "ci-busy" } else { "idle" };
            let line = format!(
                "{{\"ts\":{:.3},\"box\":{},\"state\":{},\"heartbeat\":{},\"level\":{},\"cause\":{},\"ci\":{},\"selfplay_allowed\":{},\"train_allowed\":{},\"farm_cpu_pct\":{},\"no_input_throttle\":{},\"input_idle_s\":{:.1},\"helper_age_s\":{},\"busy\":{},\"host_gpu_pct\":{},\"host_gpu_mb\":{},\"host_cpu_pct\":{},\"host_free_mb\":{},\"log_only\":{},\"kill_mode\":{},\"host\":{},\"actions\":[{}],\"errors\":[{}],\"apply_us\":{}}}",
                now_s(),
                json_str(&box_name),
                json_str(state),
                heartbeat && !changed,
                json_str(d.level.name()),
                json_str(&d.cause),
                ci.as_deref().map(json_str).unwrap_or_else(|| "null".into()),
                d.selfplay_allowed,
                d.train_allowed,
                d.farm_cpu_pct.map(|p| p.to_string()).unwrap_or_else(|| "null".into()),
                d.no_input_throttle,
                sig.input_idle_s,
                sig.helper_age_s.map(|a| format!("{a:.1}")).unwrap_or_else(|| "null".into()),
                sig.queue_busy.as_deref().map(json_str).unwrap_or_else(|| "null".into()),
                opt(sig.host_gpu_other_pct), opt(sig.host_gpu_other_mb), opt(sig.host_cpu_other_pct), opt(sig.host_free_ram_mb),
                cfg.dry_run,
                if kills_live { "\"live\"" } else { "\"dryrun\"" },
                json_str(&host),
                actions.iter().map(|a| json_str(a)).collect::<Vec<_>>().join(","),
                errors.iter().map(|a| json_str(a)).collect::<Vec<_>>().join(","),
                apply_us,
            );
            let _ = writeln!(log, "{line}");
            eprintln!("{line}");
        }
        // Forensic snapshot at each state change and every 30 minutes while occupied.
        let occupied = d.level != Level::Idle;
        let state_changed = prev.as_ref().map(|(p, pci)| p.level != d.level || *pci != ci).unwrap_or(true);
        if state_changed || (occupied && last_snapshot.elapsed() >= Duration::from_secs(1800)) {
            last_snapshot = Instant::now();
            let h = shared.lock().unwrap().helper.clone();
            let head = format!("{{\"ts\":{:.3},\"box\":{},\"level\":{},\"cause\":{},\"ci\":{},\"reason\":{}",
                now_s(), json_str(&box_name), json_str(d.level.name()), json_str(&d.cause),
                ci.as_deref().map(json_str).unwrap_or_else(|| "null".into()),
                json_str(if state_changed { "state-change" } else { "periodic-occupied" }));
            let path = snapshots.clone();
            std::thread::spawn(move || {
                let line = snapshot_line(head, &h);
                if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(&path) {
                    let _ = writeln!(f, "{line}");
                }
            });
        }
        {
            let mut sh = shared.lock().unwrap();
            if !occupied {
                sh.stretch_start = None;
            } else if sh.stretch_start.is_none() {
                sh.stretch_start = Some(now_s());
            }
            sh.ack_line = format!("ack level={} cause={}", d.level.name(), d.cause.replace(' ', "_"));
        }
        prev = Some((d.clone(), ci.clone()));

        let status = format!(
            "level={} cause={:?} ci={} busy={} log_only={} selfplay_allowed={} train_allowed={} farm_cpu_pct={} helper_age_s={} uptime_s={:.0} secs={:?} no_input_throttle_s={:.0}",
            d.level.name(), d.cause, ci.as_deref().unwrap_or("-"), sig.queue_busy.as_deref().unwrap_or("-"), cfg.dry_run, d.selfplay_allowed, d.train_allowed,
            d.farm_cpu_pct.map(|p| p.to_string()).unwrap_or_else(|| "none".into()),
            sig.helper_age_s.map(|a| format!("{a:.1}")).unwrap_or_else(|| "never".into()),
            acct.since.elapsed().as_secs_f64(), acct.secs, acct.no_input_throttle_s,
        );
        shared.lock().unwrap().status_line = status.clone();
        if last_state_write.elapsed() > Duration::from_secs(10) {
            let _ = fs::write(&cfg.state, format!("{status}\n"));
            last_state_write = Instant::now();
        }
    }
}

fn client(listen: &str, msg: &str) -> i32 {
    match TcpStream::connect(listen) {
        Ok(mut s) => {
            let _ = writeln!(s, "{msg}");
            let mut line = String::new();
            let _ = BufReader::new(s).read_line(&mut line);
            print!("{line}");
            0
        }
        Err(e) => {
            eprintln!("farmd not reachable at {listen}: {e}");
            1
        }
    }
}

/// One row of the decision log, as the report needs it.
struct Row {
    ts: f64,
    state: String,
    nobody: bool,
    cause: String,
}

fn json_field(l: &str, k: &str) -> Option<String> {
    let pat = format!("\"{k}\":");
    let i = l.find(&pat)? + pat.len();
    let rest = &l[i..];
    if let Some(r) = rest.strip_prefix('"') {
        let mut out = String::new();
        let mut esc = false;
        for ch in r.chars() {
            match (esc, ch) {
                (true, c) => { out.push(c); esc = false; }
                (false, '\\') => esc = true,
                (false, '"') => return Some(out),
                (false, c) => out.push(c),
            }
        }
        None
    } else {
        Some(rest[..rest.find([',', '}'])?].to_string())
    }
}

fn fmt_et(ts: f64) -> String {
    // Times to the owner are US Eastern; let `date` do the zone conversion.
    Command::new("date").env("TZ", "America/New_York").arg("-d").arg(format!("@{}", ts as i64)).arg("+%b %-d %-I:%M%P ET")
        .output().ok().map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_else(|| format!("{ts:.0}"))
}

/// Per-box timeline summary from one or more decision logs: time per state,
/// time throttled with no person observed, and anomalies worth a look.
/// Exit code 3 when any anomaly is flagged, so a cron job can alert on it.
fn report(logs: Vec<PathBuf>) -> i32 {
    let env_f = |k: &str, d: f64| std::env::var(k).ok().and_then(|v| v.parse().ok()).unwrap_or(d);
    let occupied_alert_s = env_f("FARM_OCCUPIED_ALERT_H", 12.0) * 3600.0;
    let flap_alert = env_f("FARM_FLAP_ALERT_PER_H", 20.0) as usize;
    let gap_s = 900.0; // no line for 15 min (heartbeats are 10 min) = governor down
    let mut boxes: std::collections::BTreeMap<String, Vec<Row>> = Default::default();
    for log in &logs {
        let Ok(text) = fs::read_to_string(log) else {
            eprintln!("cannot read {}", log.display());
            continue;
        };
        for l in text.lines() {
            let (Some(ts), Some(level)) = (json_field(l, "ts").and_then(|t| t.parse().ok()), json_field(l, "level")) else { continue };
            let ci = json_field(l, "ci").map(|c| c != "null").unwrap_or(false);
            let state = json_field(l, "state").unwrap_or_else(|| match level.as_str() {
                "gaming" => "gaming".into(),
                "desktop" => "user-active".into(),
                _ if ci => "ci-busy".into(),
                _ => "idle".into(),
            });
            let b = json_field(l, "box").filter(|b| !b.is_empty()).unwrap_or_else(|| log.display().to_string());
            boxes.entry(b).or_default().push(Row {
                ts,
                state,
                nobody: json_field(l, "no_input_throttle").as_deref() == Some("true"),
                cause: json_field(l, "cause").unwrap_or_default(),
            });
        }
    }
    // Reviewer verdicts: (stretch start, verdict), from labels.jsonl beside each log.
    let mut labels: Vec<(f64, String)> = Vec::new();
    for log in &logs {
        for l in fs::read_to_string(log.with_file_name("labels.jsonl")).unwrap_or_default().lines() {
            if let (Some(t), Some(v)) = (json_field(l, "stretch").and_then(|t| t.parse().ok()), json_field(l, "verdict")) {
                labels.push((t, v));
            }
        }
    }
    let now = now_s();
    let mut anomalies = 0;
    for (name, mut rows) in boxes {
        rows.sort_by(|a, b| a.ts.total_cmp(&b.ts));
        let mut per: std::collections::BTreeMap<String, f64> = Default::default();
        let mut nobody = 0.0;
        let mut nobody_cause: std::collections::BTreeMap<String, f64> = Default::default();
        // Occupied stretches: (start, end, cause at start).
        let mut stretches: Vec<(f64, f64, String)> = Vec::new();
        let mut transitions: Vec<f64> = Vec::new();
        for (i, r) in rows.iter().enumerate() {
            let next = rows.get(i + 1).map(|n| n.ts).unwrap_or(now);
            let span = (next - r.ts).max(0.0);
            let known = span.min(gap_s);
            *per.entry(r.state.clone()).or_default() += known;
            if span > gap_s {
                *per.entry("unknown (governor down)".into()).or_default() += span - gap_s;
            }
            if r.nobody {
                nobody += known;
                let kind: String = r.cause.chars().filter(|c| !c.is_ascii_digit()).collect();
                *nobody_cause.entry(kind).or_default() += known;
            }
            if i > 0 && rows[i - 1].state != r.state {
                transitions.push(r.ts);
            }
            let occupied = r.state == "user-active" || r.state == "gaming";
            let was = i > 0 && matches!(rows[i - 1].state.as_str(), "user-active" | "gaming");
            if occupied && !was {
                stretches.push((r.ts, r.ts + known, r.cause.clone()));
            } else if occupied {
                if let Some(s) = stretches.last_mut() {
                    s.1 = r.ts + known;
                }
            }
        }
        let total: f64 = per.values().sum::<f64>().max(1e-9);
        println!("== {name}: {:.1} h from {} to {}", total / 3600.0, fmt_et(rows[0].ts), fmt_et(now));
        for (k, v) in &per {
            println!("   {k:24} {:6.1}%  ({:.1} h)", 100.0 * v / total, v / 3600.0);
        }
        println!("   throttled with no keyboard/mouse input seen: {:.1}% ({:.1} h). A clue for review, NOT a false-positive rate.",
            100.0 * nobody / total, nobody / 3600.0);
        for (c, v) in &nobody_cause {
            println!("      cause {c:?}: {:.1} h", v / 3600.0);
        }
        // False positives only from stretches a reviewer labelled.
        let label_of = |t: f64| labels.iter().rev().find(|(lt, _)| (lt - t).abs() < 5.0).map(|(_, v)| v.as_str());
        let (mut lab_n, mut fp_n, mut lab_s, mut fp_s) = (0, 0, 0.0, 0.0);
        for (a, b, _) in &stretches {
            if let Some(v) = label_of(*a) {
                lab_n += 1;
                lab_s += b - a;
                if v == "false-positive" {
                    fp_n += 1;
                    fp_s += b - a;
                }
            }
        }
        if lab_n == 0 {
            println!("   false positives: unknown (0 of {} occupied stretches labelled)", stretches.len());
        } else {
            println!("   false positives, from labelled stretches only: {fp_n} of {lab_n} labelled ({:.0}% of labelled time); {} of {} stretches unlabelled",
                100.0 * fp_s / lab_s.max(1e-9), stretches.len() - lab_n, stretches.len());
        }
        for (a, b, c) in &stretches {
            if b - a > occupied_alert_s {
                anomalies += 1;
                println!("   ANOMALY: occupied {:.1} h from {} (cause at start: {c:?}){}", (b - a) / 3600.0, fmt_et(*a),
                    label_of(*a).map(|v| format!(", labelled {v}")).unwrap_or_else(|| format!(
                        "; REVIEW the snapshots with ts {a:.0}..{b:.0} in snapshots.jsonl, then: farm label real|false-positive {a:.3} NOTE")));
            }
        }
        let mut worst = (0, 0.0);
        let mut j = 0;
        for i in 0..transitions.len() {
            while transitions[i] - transitions[j] > 3600.0 {
                j += 1;
            }
            if i - j + 1 > worst.0 {
                worst = (i - j + 1, transitions[j]);
            }
        }
        if worst.0 > flap_alert {
            anomalies += 1;
            println!("   ANOMALY: flapping, {} state changes within the hour from {} (alert above {flap_alert}); review snapshots.jsonl there",
                worst.0, fmt_et(worst.1));
        }
    }
    if anomalies > 0 { 3 } else { 0 }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mut config = default_config_path();
    let mut rest: Vec<String> = Vec::new();
    let mut i = 1;
    while i < args.len() {
        if args[i] == "--config" && i + 1 < args.len() {
            config = PathBuf::from(&args[i + 1]);
            i += 2;
        } else {
            rest.push(args[i].clone());
            i += 1;
        }
    }
    let cfg = load_cfg(&config);
    let code = match rest.first().map(String::as_str) {
        Some("daemon") => {
            daemon(cfg);
            0
        }
        Some("status") => client(&cfg.listen, "status"),
        Some("gaming") if matches!(rest.get(1).map(String::as_str), Some("on") | Some("off")) => {
            client(&cfg.listen, &format!("gaming {}", rest[1]))
        }
        Some("label") if matches!(rest.get(1).map(String::as_str), Some("real") | Some("false-positive")) => {
            client(&cfg.listen, &format!("label {}", rest[1..].join(" ")))
        }
        Some("report") => {
            let logs: Vec<PathBuf> = rest[1..].iter().map(PathBuf::from).collect();
            report(if logs.is_empty() { vec![cfg.log.clone()] } else { logs })
        }
        Some("config") => {
            println!("{cfg:#?}");
            0
        }
        _ => {
            eprintln!("usage: farm [--config PATH] daemon|status|gaming on|off|label real|false-positive [STRETCH_TS] [NOTE]|report [LOG...]|config");
            2
        }
    };
    std::process::exit(code);
}

#[cfg(test)]
mod kill_tests {
    use super::*;

    #[test]
    fn dryrun_kill_writes_nothing_and_logs_once() {
        let d = std::env::temp_dir().join(format!("farm-dryrun-{}", std::process::id()));
        fs::create_dir_all(&d).unwrap();
        fs::write(d.join("cgroup.events"), "populated 1\nfrozen 0\n").unwrap();
        let units = ["farm-worker.service".to_string()];
        let (mut w, mut a, mut e) = (std::collections::HashSet::new(), Vec::new(), Vec::new());
        kill_or_would("selfplay", &d, &units, false, &mut w, &mut a, &mut e);
        kill_or_would("selfplay", &d, &units, false, &mut w, &mut a, &mut e);
        assert!(!d.join("cgroup.kill").exists(), "dry-run must not write cgroup.kill");
        assert_eq!(a, vec!["WOULD kill selfplay (kill_mode=dryrun)".to_string(), "WOULD stop farm-worker.service".to_string()]);
        assert!(e.is_empty());
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn live_kill_writes_cgroup_kill() {
        let d = std::env::temp_dir().join(format!("farm-live-{}", std::process::id()));
        fs::create_dir_all(&d).unwrap();
        fs::write(d.join("cgroup.events"), "populated 1\n").unwrap();
        let (mut w, mut a, mut e) = (std::collections::HashSet::new(), Vec::new(), Vec::new());
        kill_or_would("htc", &d, &[], true, &mut w, &mut a, &mut e);
        assert_eq!(fs::read_to_string(d.join("cgroup.kill")).unwrap(), "1");
        assert_eq!(a, vec!["kill htc".to_string()]);
        let _ = fs::remove_dir_all(&d);
    }
}
