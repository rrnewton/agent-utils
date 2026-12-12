//! Pull worker: dials out only, claims only when the local veto file is
//! absent (slice 1's stand-in for local admission; no farm lease overrides
//! it), and runs worker-configured profile argv with no shell in the job's
//! own proven process group. Host processes, trusted code only: this is an
//! accident boundary, not a security boundary or container isolation.

use crate::*;
use serde::Deserialize;
use serde_json::json;
use std::collections::BTreeMap;
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

fn poll_default() -> u64 {
    500
}
fn renew_default() -> u64 {
    5_000
}

/// One worker-configured profile.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Profile {
    /// Argv template; placeholders `{checkout}`, `{work}`, `{job_id}` only.
    pub argv: Vec<String>,
    /// Classes allowed.
    pub classes: Vec<String>,
}

/// Strict worker configuration; unknown fields refuse.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerConfig {
    /// Worker state directory (attempts live under `attempts/`).
    pub state_dir: PathBuf,
    /// Concurrent slots.
    pub slots: u64,
    /// Total CPUs.
    pub cpus: u64,
    /// Total memory, bytes.
    pub memory_bytes: u64,
    /// Total disk, bytes.
    pub disk_bytes: u64,
    /// Labels carried.
    #[serde(default)]
    pub labels: Vec<String>,
    /// Veto file: while it exists, claim nothing.
    #[serde(default)]
    pub veto_file: Option<PathBuf>,
    /// Submitters allowed; empty means any authenticated submitter.
    #[serde(default)]
    pub allowed_submitters: Vec<String>,
    /// Claim poll interval, milliseconds (default 500).
    #[serde(default = "poll_default")]
    pub poll_ms: u64,
    /// Lease renewal interval, milliseconds (default 5000).
    #[serde(default = "renew_default")]
    pub renew_ms: u64,
    /// Profiles by name.
    pub profiles: BTreeMap<String, Profile>,
}

/// Load and validate strict JSON worker configuration.
pub fn load_config(path: &Path) -> Result<WorkerConfig, String> {
    let cfg: WorkerConfig = serde_json::from_str(
        &std::fs::read_to_string(path)
            .map_err(|e| format!("worker config {}: {e}", path.display()))?,
    )
    .map_err(|e| format!("worker config {}: {e}", path.display()))?;
    if cfg.slots == 0 || cfg.profiles.is_empty() {
        return Err("worker config: slots and profiles must be non-empty".into());
    }
    for (name, p) in &cfg.profiles {
        if p.argv.is_empty() || p.classes.iter().any(|c| !CLASSES.contains(&c.as_str())) {
            return Err(format!(
                "worker config: profile {name} has empty argv or a bad class"
            ));
        }
        for a in &p.argv {
            let mut rest = a.as_str();
            while let Some(i) = rest.find('{') {
                let end = rest[i..]
                    .find('}')
                    .map(|e| i + e)
                    .ok_or(format!("profile {name}: unclosed placeholder"))?;
                if !matches!(&rest[i..=end], "{checkout}" | "{work}" | "{job_id}") {
                    return Err(format!(
                        "profile {name}: placeholder {} not allowed",
                        &rest[i..=end]
                    ));
                }
                rest = &rest[end + 1..];
            }
        }
    }
    Ok(cfg)
}

#[derive(Clone)]
struct Ctx {
    addr: String,
    token: String,
    cfg: WorkerConfig,
}

impl Ctx {
    fn call(
        &self,
        verb: &str,
        body: serde_json::Value,
        blob: &[u8],
    ) -> Result<(serde_json::Value, Vec<u8>), String> {
        request(&self.addr, Some(&self.token), verb, body, blob)
    }
}

/// Poll, claim, and run forever. A server that is down starts nothing new;
/// the next poll rejoins.
pub fn run(addr: String, token: String, cfg: WorkerConfig) -> Result<(), String> {
    std::fs::create_dir_all(cfg.state_dir.join("attempts")).map_err(|e| e.to_string())?;
    let ctx = Ctx { addr, token, cfg };
    let running: Arc<Mutex<Vec<(String, Resources)>>> = Arc::new(Mutex::new(vec![]));
    loop {
        let ad = advertise(&ctx.cfg, &running.lock().unwrap());
        match ctx.call("claim", json!({"ad": ad}), &[]) {
            Ok((body, _)) if !body["job"].is_null() => {
                let job: Job =
                    serde_json::from_value(body["job"].clone()).map_err(|e| e.to_string())?;
                let generation = body["generation"].as_u64().unwrap_or(0);
                running
                    .lock()
                    .unwrap()
                    .push((job.id.clone(), job.spec.resources.clone()));
                let (c, r) = (ctx.clone(), running.clone());
                std::thread::spawn(move || {
                    let id = job.id.clone();
                    execute(&c, &job, generation);
                    r.lock().unwrap().retain(|(x, _)| x != &id);
                });
                continue; // fill other free slots before sleeping
            }
            Ok(_) => {}
            Err(e) => eprintln!("farmd worker: claim: {e}"),
        }
        std::thread::sleep(Duration::from_millis(ctx.cfg.poll_ms));
    }
}

fn advertise(cfg: &WorkerConfig, running: &[(String, Resources)]) -> Advertisement {
    let vetoed = cfg.veto_file.as_ref().is_some_and(|p| p.exists());
    let used = |f: fn(&Resources) -> u64| running.iter().map(|(_, r)| f(r)).sum::<u64>();
    Advertisement {
        labels: cfg.labels.clone(),
        profiles: cfg
            .profiles
            .iter()
            .map(|(n, p)| ProfileAd {
                name: n.clone(),
                classes: p.classes.clone(),
            })
            .collect(),
        allowed_submitters: cfg.allowed_submitters.clone(),
        slots: cfg.slots,
        cpus: cfg.cpus,
        memory_bytes: cfg.memory_bytes,
        disk_bytes: cfg.disk_bytes,
        free_cpus: cfg.cpus.saturating_sub(used(|r| r.cpus)),
        free_memory_bytes: cfg.memory_bytes.saturating_sub(used(|r| r.memory_bytes)),
        free_disk_bytes: cfg.disk_bytes.saturating_sub(used(|r| r.disk_bytes)),
        running: running.len() as u64,
        vetoed,
        can_claim: !vetoed
            && (running.len() as u64) < cfg.slots
            && !running.iter().any(|(_, r)| r.exclusive),
    }
}

fn git(args: &[&str]) -> Result<String, String> {
    let out = Command::new("git")
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .map_err(|e| format!("git {args:?}: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    } else {
        Err(format!(
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ))
    }
}

fn prepare(
    ctx: &Ctx,
    job: &Job,
    generation: u64,
    attempt: &Path,
    checkout: &Path,
) -> Result<(), String> {
    if job.spec.input.kind == "none" {
        return std::fs::create_dir_all(checkout).map_err(|e| e.to_string());
    }
    let sha = job.spec.input.blob_sha256.clone().unwrap_or_default();
    let (_, bundle) = ctx.call(
        "get-blob",
        json!({"job_id": job.id, "sha256": sha, "generation": generation}),
        &[],
    )?;
    if sha256_hex(&bundle) != sha {
        return Err(format!(
            "bundle-hash-mismatch: record {sha}, fetched {}",
            sha256_hex(&bundle)
        ));
    }
    let bundle_path = attempt.join("input.bundle");
    std::fs::write(&bundle_path, &bundle).map_err(|e| e.to_string())?;
    let (b, c) = (
        bundle_path.to_string_lossy().into_owned(),
        checkout.to_string_lossy().into_owned(),
    );
    git(&[
        "-c",
        "protocol.file.allow=always",
        "clone",
        "--no-checkout",
        &b,
        &c,
    ])?;
    let commit = job.spec.input.commit.clone().unwrap_or_default();
    git(&["-C", &c, "checkout", "--detach", &commit])?;
    let head = git(&["-C", &c, "rev-parse", "HEAD"])?;
    let tree = git(&["-C", &c, "rev-parse", "HEAD^{tree}"])?;
    let dirty = git(&["-C", &c, "status", "--porcelain"])?;
    if head != commit || Some(&tree) != job.spec.input.tree.as_ref() || !dirty.is_empty() {
        return Err(format!(
            "checkout-verification: HEAD {head} want {commit}, tree {tree} want {:?}, dirty {dirty:?}",
            job.spec.input.tree
        ));
    }
    Ok(())
}

struct LogSync {
    path: PathBuf,
    local: usize,
    server: u64,
    truncated: bool,
}

impl LogSync {
    fn push(&mut self, ctx: &Ctx, job: &Job, generation: u64) -> Result<(), String> {
        let bytes = std::fs::read(&self.path).unwrap_or_default();
        if self.truncated || bytes.len() <= self.local {
            return Ok(());
        }
        let (body, _) = ctx.call(
            "append-log",
            json!({"job_id": job.id, "generation": generation, "offset": self.server}),
            &bytes[self.local..],
        )?;
        self.local = bytes.len();
        self.server = body["log_bytes"].as_u64().unwrap_or(self.server);
        self.truncated = body["truncated"].as_bool().unwrap_or(false);
        Ok(())
    }
}

fn report(
    ctx: &Ctx,
    job: &Job,
    generation: u64,
    outcome: &str,
    reason: &str,
    exit: Option<i64>,
    missing: Vec<String>,
) {
    if let Err(e) = ctx.call(
        "report",
        json!({"job_id": job.id, "generation": generation, "outcome": outcome, "reason": reason, "exit_code": exit, "missing_outputs": missing}),
        &[],
    ) {
        eprintln!("farmd worker: report {}: {e}", job.id);
    }
}

/// Stop a job's own proven group: grace, then kill. Never any other group.
fn stop_group(child: &mut Child) -> String {
    let pid = child.id() as i32;
    assert!(
        pid > 1 && unsafe { libc::getpgid(pid) } == pid,
        "child is not its own process group"
    );
    unsafe { libc::kill(-pid, libc::SIGTERM) };
    let deadline = Instant::now() + Duration::from_millis(500);
    while Instant::now() < deadline {
        if matches!(child.try_wait(), Ok(Some(_))) {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    unsafe { libc::kill(-pid, libc::SIGKILL) };
    let _ = child.wait();
    let gone = unsafe { libc::kill(-pid, 0) } == -1;
    format!("signalled own process group {pid} SIGTERM then SIGKILL; group gone: {gone}")
}

fn execute(ctx: &Ctx, job: &Job, generation: u64) {
    let attempt = ctx
        .cfg
        .state_dir
        .join("attempts")
        .join(format!("{}-g{generation}", job.id));
    let (work, checkout) = (attempt.join("work"), attempt.join("checkout"));
    let _ = std::fs::remove_dir_all(&attempt);
    if std::fs::create_dir_all(&work).is_err() {
        return report(
            ctx,
            job,
            generation,
            "could_not_run",
            "cannot create attempt directory",
            None,
            vec![],
        );
    }
    let log_path = attempt.join("job.log");
    let mut log = LogSync {
        path: log_path.clone(),
        local: 0,
        server: 0,
        truncated: false,
    };
    let fail_setup = |ctx: &Ctx, log: &mut LogSync, e: String| {
        let _ = std::fs::write(&log.path, format!("[farmd could-not-run] {e}\n"));
        let _ = log.push(ctx, job, generation);
        report(ctx, job, generation, "could_not_run", &e, None, vec![]);
    };
    let Some(profile) = ctx
        .cfg
        .profiles
        .get(&job.spec.profile)
        .filter(|p| p.classes.contains(&job.spec.class))
    else {
        return fail_setup(
            ctx,
            &mut log,
            format!(
                "profile {} not configured for class {}",
                job.spec.profile, job.spec.class
            ),
        );
    };
    if let Err(e) = prepare(ctx, job, generation, &attempt, &checkout) {
        return fail_setup(ctx, &mut log, e);
    }
    let argv: Vec<String> = profile
        .argv
        .iter()
        .map(|a| {
            a.replace("{checkout}", &checkout.to_string_lossy())
                .replace("{work}", &work.to_string_lossy())
                .replace("{job_id}", &job.id)
        })
        .collect();
    let log_file = match std::fs::File::create(&log_path) {
        Ok(f) => f,
        Err(e) => return fail_setup(ctx, &mut log, e.to_string()),
    };
    let mut child = match Command::new(&argv[0])
        .args(&argv[1..])
        .current_dir(&work)
        .stdin(Stdio::null())
        .stdout(log_file.try_clone().unwrap())
        .stderr(log_file)
        .process_group(0)
        .spawn()
    {
        Ok(c) => c,
        Err(e) => {
            return fail_setup(
                ctx,
                &mut log,
                format!("spawn profile {}: {e}", job.spec.profile),
            )
        }
    };
    let (start, mut next_renew) = (
        Instant::now(),
        Instant::now() + Duration::from_millis(ctx.cfg.renew_ms),
    );
    let (outcome, mut reason, exit) = loop {
        if let Ok(Some(status)) = child.try_wait() {
            let code = status.code().map(|c| c as i64);
            break if status.success() {
                ("succeeded", format!("exit {code:?}"), code)
            } else {
                ("failed", format!("exit {code:?} ({status})"), code)
            };
        }
        if start.elapsed() >= Duration::from_secs(job.spec.timeout_secs) {
            let proof = stop_group(&mut child);
            break (
                "failed",
                format!("timeout: {}s exceeded; {proof}", job.spec.timeout_secs),
                None,
            );
        }
        if Instant::now() >= next_renew {
            next_renew = Instant::now() + Duration::from_millis(ctx.cfg.renew_ms);
            let _ = log.push(ctx, job, generation);
            match ctx.call("renew", json!({"job_id": job.id, "generation": generation, "progress": format!("running {}ms", start.elapsed().as_millis())}), &[]) {
                Ok((body, _)) if body["cancel_requested"].as_bool() == Some(true) => {
                    let proof = stop_group(&mut child);
                    break ("aborted", format!("cancelled; {proof}"), None);
                }
                Ok(_) => {}
                Err(e) if e.starts_with("stale-generation") => {
                    // Fenced out: another attempt owns the job. Stop ours, say nothing.
                    eprintln!("farmd worker: {} {e}", job.id);
                    let _ = stop_group(&mut child);
                    return;
                }
                Err(e) => eprintln!("farmd worker: renew {}: {e}", job.id),
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let _ = log.push(ctx, job, generation);
    let mut missing = vec![];
    for out in &job.spec.outputs {
        match std::fs::read(work.join(out)) {
            Ok(bytes) => {
                if let Err(e) = ctx.call(
                    "upload",
                    json!({"job_id": job.id, "generation": generation, "path": out}),
                    &bytes,
                ) {
                    missing.push(out.clone());
                    reason = format!("{reason}; upload {out} refused: {e}");
                }
            }
            Err(_) => missing.push(out.clone()),
        }
    }
    report(ctx, job, generation, outcome, &reason, exit, missing);
}
