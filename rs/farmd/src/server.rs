//! Queue server: one connection at a time, so each verb is one locked
//! transaction over records reloaded from disk. Transport (the TCP loop in
//! [`serve`]) stays separate from [`handle`], so the same verbs can later be
//! served over stdio behind an SSH forced command.

use crate::*;
use serde::Deserialize;
use serde_json::{json, Value};
use std::io::{BufReader, Write};
use std::net::{SocketAddr, TcpListener};
use std::os::unix::io::AsRawFd;
use std::time::Duration;

fn dirs(state: &Path) -> Result<(), String> {
    for d in ["jobs", "blobs", "logs", "workers", "tokens"] {
        std::fs::create_dir_all(state.join(d)).map_err(|e| format!("mkdir {d}: {e}"))?;
    }
    Ok(())
}

fn load_dir<T: serde::de::DeserializeOwned>(dir: &Path) -> Result<Vec<T>, String> {
    let mut out = Vec::new();
    let mut paths: Vec<PathBuf> = std::fs::read_dir(dir)
        .map_err(|e| format!("read {}: {e}", dir.display()))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "json"))
        .collect();
    paths.sort();
    for p in paths {
        let text = std::fs::read_to_string(&p)
            .map_err(|e| format!("corrupt-record: {}: {e}", p.display()))?;
        out.push(
            serde_json::from_str(&text)
                .map_err(|e| format!("corrupt-record: {}: {e}", p.display()))?,
        );
    }
    Ok(out)
}

fn jobs(state: &Path) -> Result<Vec<Job>, String> {
    let mut v: Vec<Job> = load_dir(&state.join("jobs"))?;
    v.sort_by_key(|j| j.sequence);
    Ok(v)
}

fn save_job(state: &Path, j: &Job) -> Result<(), String> {
    atomic_write(
        &state.join("jobs").join(format!("{}.json", j.id)),
        serde_json::to_string_pretty(j).unwrap().as_bytes(),
    )
}

/// Mint a 256-bit token, store only its hash, and return it once.
pub fn mint(state: &Path, id: &str, role: &str) -> Result<String, String> {
    if !safe_id(id) {
        return Err(format!("bad-id: {id:?}"));
    }
    if !matches!(role, "submitter" | "worker" | "admin") {
        return Err(format!("bad-role: {role} (submitter|worker|admin)"));
    }
    dirs(state)?;
    let path = state.join("tokens").join(format!("{id}.json"));
    if path.exists() {
        return Err(format!("token-exists: {id}"));
    }
    let mut raw = [0u8; 32];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| std::io::Read::read_exact(&mut f, &mut raw))
        .map_err(|e| format!("urandom: {e}"))?;
    let token: String = raw.iter().map(|b| format!("{b:02x}")).collect();
    let rec = TokenRecord {
        id: id.into(),
        role: role.into(),
        sha256: sha256_hex(token.as_bytes()),
    };
    atomic_write(
        &path,
        serde_json::to_string_pretty(&rec).unwrap().as_bytes(),
    )?;
    Ok(token)
}

fn ct_eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    let mut diff = (a.len() ^ b.len()) as u8;
    for i in 0..a.len().max(b.len()) {
        diff |= a.get(i).copied().unwrap_or(0) ^ b.get(i).copied().unwrap_or(0);
    }
    diff == 0
}

/// Identity and role come from the credential, never from a payload field.
fn authenticate(state: &Path, token: &Option<String>) -> Result<TokenRecord, String> {
    let token = token
        .as_deref()
        .filter(|t| !t.is_empty())
        .ok_or("missing-token: no token in header")?;
    let hash = sha256_hex(token.as_bytes());
    let mut found = None;
    for rec in load_dir::<TokenRecord>(&state.join("tokens"))? {
        if ct_eq(&rec.sha256, &hash) {
            found = Some(rec);
        }
    }
    found.ok_or_else(|| "bad-token: token not recognised".to_string())
}

fn role(who: &TokenRecord, verb: &str, allowed: &[&str]) -> Result<(), String> {
    if allowed.contains(&who.role.as_str()) {
        Ok(())
    } else {
        Err(format!(
            "wrong-role: {} is {}, {verb} needs {}",
            who.id,
            who.role,
            allowed.join("|")
        ))
    }
}

fn parse<T: serde::de::DeserializeOwned>(body: Value, verb: &str) -> Result<T, String> {
    serde_json::from_value(body).map_err(|e| format!("malformed-{verb}: {e}"))
}

/// Lease expiry is not proof of death; fencing, not the sweep, keeps a stale
/// attempt from overwriting the current one.
fn sweep(state: &Path, all: &mut [Job], now: u64) -> Result<(), String> {
    for j in all.iter_mut().filter(|j| j.state == "running") {
        if j.attempts.last().is_some_and(|a| a.lease_expires_ms <= now) {
            let a = j.attempts.last_mut().unwrap();
            a.outcome = Some("lease_expired".into());
            a.reason = Some(format!(
                "lease expired at {} (now {now})",
                a.lease_expires_ms
            ));
            j.state = if j.cancel_requested {
                "aborted".into()
            } else if (j.attempts.len() as u64) < j.spec.max_attempts {
                "queued".into()
            } else {
                "could_not_run".into()
            };
            if j.terminal() {
                j.result_reason = Some(format!(
                    "{} after {} attempt(s): lease expired",
                    j.state,
                    j.attempts.len()
                ));
            }
            j.updated_ms = now;
            save_job(state, j)?;
        }
    }
    Ok(())
}

fn static_fit(ad: &Advertisement, spec: &SubmitBody, submitter: &str) -> bool {
    let r = &spec.resources;
    (ad.allowed_submitters.is_empty() || ad.allowed_submitters.iter().any(|s| s == submitter))
        && ad
            .profiles
            .iter()
            .any(|p| p.name == spec.profile && p.classes.contains(&spec.class))
        && spec.requirements.iter().all(|l| ad.labels.contains(l))
        && r.cpus <= ad.cpus
        && r.memory_bytes <= ad.memory_bytes
        && r.disk_bytes <= ad.disk_bytes
}

fn current_fit(ad: &Advertisement, j: &Job) -> bool {
    let r = &j.spec.resources;
    ad.can_claim
        && static_fit(ad, &j.spec, &j.submitter)
        && r.cpus <= ad.free_cpus
        && r.memory_bytes <= ad.free_memory_bytes
        && r.disk_bytes <= ad.free_disk_bytes
        && (!r.exclusive || ad.running == 0)
}

fn protected(cfg: &ServerConfig, j: &Job, now: u64) -> bool {
    now.saturating_sub(j.submitted_ms) >= cfg.protected_after_ms
}

fn explain(cfg: &ServerConfig, j: &Job, all: &[Job], workers: &[WorkerRecord], now: u64) -> String {
    if j.state == "running" {
        let a = j.attempts.last().unwrap();
        return format!(
            "running on {} generation {}, lease to {}",
            a.worker, a.generation, a.lease_expires_ms
        );
    }
    if j.terminal() {
        return format!("{}: {}", j.state, j.result_reason.as_deref().unwrap_or(""));
    }
    if workers.is_empty() {
        return "no worker registered".into();
    }
    let fitting: Vec<&WorkerRecord> = workers
        .iter()
        .filter(|w| static_fit(&w.ad, &j.spec, &j.submitter))
        .collect();
    if fitting.is_empty() {
        return format!(
            "no eligible worker: profile {} class {} needs {} cpus {} memory_bytes {} disk_bytes labels {:?}",
            j.spec.profile, j.spec.class, j.spec.resources.cpus, j.spec.resources.memory_bytes, j.spec.resources.disk_bytes, j.spec.requirements
        );
    }
    if fitting.iter().all(|w| w.ad.vetoed) {
        return format!(
            "all fitting workers vetoed: {:?}",
            fitting.iter().map(|w| &w.id).collect::<Vec<_>>()
        );
    }
    if !protected(cfg, j, now)
        && all.iter().any(|o| {
            o.state == "queued"
                && o.id != j.id
                && protected(cfg, o, now)
                && fitting
                    .iter()
                    .any(|w| static_fit(&w.ad, &o.spec, &o.submitter))
        })
    {
        return "protected job ahead".into();
    }
    if fitting.iter().all(|w| !current_fit(&w.ad, j)) {
        return "all fitting workers full or vetoed".into();
    }
    "eligible: waiting for a worker claim poll".into()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Empty {}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct IdBody {
    job_id: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ClaimBody {
    ad: Advertisement,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RenewBody {
    job_id: String,
    generation: u64,
    #[serde(default)]
    progress: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AppendLogBody {
    job_id: String,
    generation: u64,
    offset: u64,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UploadBody {
    job_id: String,
    generation: u64,
    path: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReportBody {
    job_id: String,
    generation: u64,
    outcome: String,
    reason: String,
    #[serde(default)]
    exit_code: Option<i64>,
    #[serde(default)]
    missing_outputs: Vec<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GetBlobBody {
    job_id: String,
    sha256: String,
    #[serde(default)]
    generation: Option<u64>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GetLogBody {
    job_id: String,
    #[serde(default)]
    offset: u64,
}

fn find(all: &[Job], id: &str) -> Result<usize, String> {
    all.iter()
        .position(|j| j.id == id)
        .ok_or_else(|| format!("no-such-job: {id}"))
}

fn own(who: &TokenRecord, j: &Job) -> Result<(), String> {
    if who.role == "admin" || (who.role == "submitter" && who.id == j.submitter) {
        Ok(())
    } else {
        Err(format!(
            "not-your-job: {} belongs to another submitter",
            j.id
        ))
    }
}

/// Check the fenced current attempt; a stale caller is refused and recorded.
fn fenced(
    state: &Path,
    j: &mut Job,
    who: &TokenRecord,
    generation: u64,
    verb: &str,
) -> Result<(), String> {
    let current = j.state == "running"
        && j.attempts.last().is_some_and(|a| {
            a.worker == who.id && a.generation == generation && a.outcome.is_none()
        });
    if current {
        return Ok(());
    }
    let msg = format!(
        "stale-generation: {verb} for {} from {} generation {generation}; state {}, current generation {:?}",
        j.id,
        who.id,
        j.state,
        j.attempts.last().map(|a| a.generation)
    );
    if j.stale_rejections.len() < 100 {
        j.stale_rejections.push(msg.clone());
    }
    save_job(state, j)?;
    Err(msg)
}

fn validate_submit(spec: &mut SubmitBody, blob: &[u8]) -> Result<(), String> {
    if !safe_id(&spec.idempotency_key) || !safe_id(&spec.profile) {
        return Err("bad-id: idempotency_key and profile must be safe ids".into());
    }
    if !CLASSES.contains(&spec.class.as_str()) {
        return Err(format!("bad-class: {} (one of {CLASSES:?})", spec.class));
    }
    if spec.timeout_secs == 0 || spec.max_attempts == 0 || spec.max_attempts > 20 {
        return Err(format!(
            "bad-limits: timeout_secs {} max_attempts {}",
            spec.timeout_secs, spec.max_attempts
        ));
    }
    if let Some(p) = spec.outputs.iter().find(|p| !safe_output(p)) {
        return Err(format!(
            "bad-output-path: {p:?} must be relative with no .."
        ));
    }
    match spec.input.kind.as_str() {
        "none" => {
            if !blob.is_empty() || spec.input.commit.is_some() || spec.input.tree.is_some() {
                return Err("bad-input: none takes no blob, commit, or tree".into());
            }
            spec.input.blob_sha256 = None;
        }
        "git-bundle" => {
            let (c, t) = (
                spec.input.commit.as_deref().unwrap_or(""),
                spec.input.tree.as_deref().unwrap_or(""),
            );
            if blob.is_empty() || !full_oid(c) || !full_oid(t) {
                return Err(format!("bad-input: git-bundle needs bundle bytes and full commit/tree ids, got commit {c:?} tree {t:?} {} bytes", blob.len()));
            }
            spec.input.blob_sha256 = Some(sha256_hex(blob));
        }
        k => return Err(format!("bad-input: kind {k} (none|git-bundle)")),
    }
    Ok(())
}

/// One locked transaction: authenticate, sweep expired leases, run the verb.
pub fn handle(cfg: &ServerConfig, req: Request, blob: Vec<u8>) -> Result<(Value, Vec<u8>), String> {
    if req.schema != WIRE {
        return Err(format!("bad-schema: {:?}, want {WIRE}", req.schema));
    }
    dirs(&cfg.state)?;
    let who = authenticate(&cfg.state, &req.token)?;
    let now = now_ms();
    let mut all = jobs(&cfg.state)?;
    sweep(&cfg.state, &mut all, now)?;
    let workers: Vec<WorkerRecord> = load_dir(&cfg.state.join("workers"))?;
    let state = &cfg.state;
    match req.verb.as_str() {
        "submit" => {
            role(&who, "submit", &["submitter", "admin"])?;
            let mut spec: SubmitBody = parse(req.body, "submit")?;
            validate_submit(&mut spec, &blob)?;
            let body_sha256 = sha256_hex(serde_json::to_string(&spec).unwrap().as_bytes());
            if let Some(j) = all
                .iter()
                .find(|j| j.submitter == who.id && j.spec.idempotency_key == spec.idempotency_key)
            {
                if j.body_sha256 == body_sha256 {
                    return Ok((json!({"job": j, "duplicate": true}), vec![]));
                }
                return Err(format!(
                    "idempotency-conflict: key {} already names {} with a different body",
                    spec.idempotency_key, j.id
                ));
            }
            if !workers.is_empty() && !workers.iter().any(|w| static_fit(&w.ad, &spec, &who.id)) {
                let r = &spec.resources;
                let caps: Vec<String> = workers
                    .iter()
                    .map(|w| {
                        format!(
                            "{}:{}cpus/{}mem/{}disk",
                            w.id, w.ad.cpus, w.ad.memory_bytes, w.ad.disk_bytes
                        )
                    })
                    .collect();
                return Err(format!(
                    "no-worker-can-fit: profile {} class {} needs {} cpus {} memory_bytes {} disk_bytes labels {:?}; registered {caps:?}",
                    spec.profile, spec.class, r.cpus, r.memory_bytes, r.disk_bytes, spec.requirements
                ));
            }
            if let Some(sha) = &spec.input.blob_sha256 {
                atomic_write(&state.join("blobs").join(sha), &blob)?;
            }
            let sequence = all.iter().map(|j| j.sequence).max().unwrap_or(0) + 1;
            let job = Job {
                schema: JOB_SCHEMA.into(),
                id: format!("job-{sequence:06}"),
                sequence,
                submitter: who.id.clone(),
                body_sha256,
                spec,
                state: "queued".into(),
                submitted_ms: now,
                updated_ms: now,
                attempts: vec![],
                cancel_requested: false,
                log_bytes: 0,
                log_truncated: false,
                artifacts: vec![],
                missing_outputs: vec![],
                stale_rejections: vec![],
                result_reason: None,
                exit_code: None,
                progress: None,
            };
            save_job(state, &job)?;
            Ok((
                json!({"job": job, "duplicate": false, "workers_registered": workers.len()}),
                vec![],
            ))
        }
        "claim" => {
            role(&who, "claim", &["worker"])?;
            let ClaimBody { ad } = parse(req.body, "claim")?;
            let rec = WorkerRecord {
                id: who.id.clone(),
                last_seen_ms: now,
                ad: ad.clone(),
            };
            atomic_write(
                &state.join("workers").join(format!("{}.json", who.id)),
                serde_json::to_string_pretty(&rec).unwrap().as_bytes(),
            )?;
            if !ad.can_claim {
                return Ok((
                    json!({"job": null, "why": if ad.vetoed { "vetoed" } else { "no free slot" }}),
                    vec![],
                ));
            }
            let mut eligible: Vec<usize> = (0..all.len())
                .filter(|&i| all[i].state == "queued" && current_fit(&ad, &all[i]))
                .collect();
            // Aged protection is decided before class credits; a worker that
            // cannot fit the protected job simply does not see it as eligible.
            let aged: Vec<usize> = eligible
                .iter()
                .copied()
                .filter(|&i| protected(cfg, &all[i], now))
                .collect();
            let pick = if !aged.is_empty() {
                aged.into_iter()
                    .min_by_key(|&i| (all[i].submitted_ms, all[i].sequence))
            } else {
                eligible.sort_by_key(|&i| {
                    let j = &all[i];
                    (
                        j.submitted_ms as i128
                            - cfg.credits_ms.get(&j.spec.class).copied().unwrap_or(0) as i128,
                        j.sequence,
                    )
                });
                eligible.first().copied()
            };
            let Some(i) = pick else {
                return Ok((json!({"job": null, "why": "nothing eligible"}), vec![]));
            };
            let j = &mut all[i];
            let generation = j.attempts.iter().map(|a| a.generation).max().unwrap_or(0) + 1;
            j.attempts.push(Attempt {
                worker: who.id.clone(),
                generation,
                lease_expires_ms: now + cfg.lease_ms,
                started_ms: now,
                outcome: None,
                reason: None,
            });
            j.state = "running".into();
            j.updated_ms = now;
            j.log_bytes = 0;
            j.log_truncated = false;
            j.artifacts.clear();
            j.missing_outputs.clear();
            j.progress = None;
            atomic_write(&state.join("logs").join(format!("{}.log", j.id)), b"")?;
            save_job(state, j)?;
            Ok((
                json!({"job": j, "generation": generation, "lease_ms": cfg.lease_ms}),
                vec![],
            ))
        }
        _ => handle_rest(cfg, &who, &mut all, &workers, now, req, blob),
    }
}

fn handle_rest(
    cfg: &ServerConfig,
    who: &TokenRecord,
    all: &mut [Job],
    workers: &[WorkerRecord],
    now: u64,
    req: Request,
    blob: Vec<u8>,
) -> Result<(Value, Vec<u8>), String> {
    let state = &cfg.state;
    match req.verb.as_str() {
        "renew" => {
            role(who, "renew", &["worker"])?;
            let b: RenewBody = parse(req.body, "renew")?;
            let i = find(all, &b.job_id)?;
            let j = &mut all[i];
            fenced(state, j, who, b.generation, "renew")?;
            j.attempts.last_mut().unwrap().lease_expires_ms = now + cfg.lease_ms;
            j.progress = b.progress;
            j.updated_ms = now;
            save_job(state, j)?;
            Ok((
                json!({"cancel_requested": j.cancel_requested, "lease_expires_ms": now + cfg.lease_ms}),
                vec![],
            ))
        }
        "append-log" => {
            role(who, "append-log", &["worker"])?;
            let b: AppendLogBody = parse(req.body, "append-log")?;
            let i = find(all, &b.job_id)?;
            let j = &mut all[i];
            fenced(state, j, who, b.generation, "append-log")?;
            if b.offset != j.log_bytes {
                return Err(format!(
                    "wrong-offset: {} log is {} bytes, chunk claims offset {}",
                    j.id, j.log_bytes, b.offset
                ));
            }
            if !j.log_truncated {
                let path = state.join("logs").join(format!("{}.log", j.id));
                let mut bytes = std::fs::read(&path).unwrap_or_default();
                let room = cfg.log_cap.saturating_sub(bytes.len() as u64) as usize;
                bytes.extend_from_slice(&blob[..blob.len().min(room)]);
                if blob.len() > room {
                    bytes.extend_from_slice(
                        format!("\n[farmd: log truncated at {} bytes]\n", cfg.log_cap).as_bytes(),
                    );
                    j.log_truncated = true;
                }
                j.log_bytes = bytes.len() as u64;
                atomic_write(&path, &bytes)?;
                j.updated_ms = now;
                save_job(state, j)?;
            }
            Ok((
                json!({"log_bytes": j.log_bytes, "truncated": j.log_truncated}),
                vec![],
            ))
        }
        "upload" => {
            role(who, "upload", &["worker"])?;
            let b: UploadBody = parse(req.body, "upload")?;
            let i = find(all, &b.job_id)?;
            let j = &mut all[i];
            fenced(state, j, who, b.generation, "upload")?;
            if !j.spec.outputs.contains(&b.path) {
                return Err(format!(
                    "undeclared-output: {:?} not in {:?}",
                    b.path, j.spec.outputs
                ));
            }
            let others: u64 = j
                .artifacts
                .iter()
                .filter(|a| a.path != b.path)
                .map(|a| a.bytes)
                .sum();
            if others + blob.len() as u64 > cfg.artifact_cap {
                return Err(format!(
                    "artifact-cap: {} + {} bytes over cap {}",
                    others,
                    blob.len(),
                    cfg.artifact_cap
                ));
            }
            let sha = sha256_hex(&blob);
            atomic_write(&state.join("blobs").join(&sha), &blob)?;
            j.artifacts.retain(|a| a.path != b.path);
            j.artifacts.push(Artifact {
                path: b.path,
                sha256: sha,
                bytes: blob.len() as u64,
            });
            j.updated_ms = now;
            save_job(state, j)?;
            Ok((json!({"job": j}), vec![]))
        }
        "report" => {
            role(who, "report", &["worker"])?;
            let b: ReportBody = parse(req.body, "report")?;
            if !matches!(
                b.outcome.as_str(),
                "succeeded" | "failed" | "could_not_run" | "aborted"
            ) {
                return Err(format!("bad-outcome: {}", b.outcome));
            }
            let i = find(all, &b.job_id)?;
            let j = &mut all[i];
            fenced(state, j, who, b.generation, "report")?;
            let a = j.attempts.last_mut().unwrap();
            a.outcome = Some(b.outcome.clone());
            a.reason = Some(b.reason.clone());
            // Setup/verification could-not-run retries; a failure (timeout
            // included) does not. A tombstone turns requeue into aborted.
            j.state = match b.outcome.as_str() {
                "could_not_run" if j.cancel_requested => "aborted".into(),
                "could_not_run" if (j.attempts.len() as u64) < j.spec.max_attempts => {
                    "queued".into()
                }
                o => o.into(),
            };
            j.result_reason = j.terminal().then(|| b.reason.clone());
            j.exit_code = b.exit_code;
            j.missing_outputs = b.missing_outputs;
            j.updated_ms = now;
            save_job(state, j)?;
            Ok((json!({"job": j}), vec![]))
        }
        _ => handle_read(cfg, who, all, workers, now, req),
    }
}

fn handle_read(
    cfg: &ServerConfig,
    who: &TokenRecord,
    all: &mut [Job],
    workers: &[WorkerRecord],
    now: u64,
    req: Request,
) -> Result<(Value, Vec<u8>), String> {
    let state = &cfg.state;
    match req.verb.as_str() {
        "cancel" => {
            role(who, "cancel", &["submitter", "admin"])?;
            let b: IdBody = parse(req.body, "cancel")?;
            let i = find(all, &b.job_id)?;
            own(who, &all[i])?;
            let j = &mut all[i];
            if j.terminal() {
                return Err(format!("already-terminal: {} is {}", j.id, j.state));
            }
            j.cancel_requested = true;
            if j.state == "queued" {
                j.state = "cancelled".into();
                j.result_reason = Some(format!("cancelled by {} before claim", who.id));
            }
            j.updated_ms = now;
            save_job(state, j)?;
            Ok((json!({"job": j}), vec![]))
        }
        "status" => {
            let b: IdBody = parse(req.body, "status")?;
            let j = &all[find(all, &b.job_id)?];
            own(who, j)?;
            Ok((
                json!({"job": j, "explain": explain(cfg, j, all, workers, now)}),
                vec![],
            ))
        }
        "queue" => {
            role(who, "queue", &["submitter", "admin"])?;
            let _: Empty = parse(req.body, "queue")?;
            let rows: Vec<Value> = all
                .iter()
                .filter(|j| who.role == "admin" || j.submitter == who.id)
                .map(|j| json!({"job": j, "explain": explain(cfg, j, all, workers, now)}))
                .collect();
            Ok((json!({"jobs": rows, "workers": workers}), vec![]))
        }
        "get-log" => {
            let b: GetLogBody = parse(req.body, "get-log")?;
            let j = &all[find(all, &b.job_id)?];
            own(who, j)?;
            let bytes =
                std::fs::read(state.join("logs").join(format!("{}.log", j.id))).unwrap_or_default();
            if b.offset as usize > bytes.len() {
                return Err(format!(
                    "wrong-offset: log is {} bytes, asked from {}",
                    bytes.len(),
                    b.offset
                ));
            }
            Ok((
                json!({"log_bytes": bytes.len(), "truncated": j.log_truncated}),
                bytes[b.offset as usize..].to_vec(),
            ))
        }
        "get-blob" => {
            let b: GetBlobBody = parse(req.body, "get-blob")?;
            if b.sha256.len() != 64 || !b.sha256.chars().all(|c| c.is_ascii_hexdigit()) {
                return Err(format!("bad-sha256: {:?}", b.sha256));
            }
            let i = find(all, &b.job_id)?;
            if who.role == "worker" {
                // A worker may fetch only its current fenced attempt's input.
                let j = &mut all[i];
                fenced(
                    state,
                    j,
                    who,
                    b.generation
                        .ok_or("get-blob needs generation for a worker")?,
                    "get-blob",
                )?;
                if j.spec.input.blob_sha256.as_deref() != Some(&b.sha256) {
                    return Err("blob-not-yours: not this attempt's input".into());
                }
            } else {
                let j = &all[i];
                own(who, j)?;
                if j.spec.input.blob_sha256.as_deref() != Some(&b.sha256)
                    && !j.artifacts.iter().any(|a| a.sha256 == b.sha256)
                {
                    return Err("blob-not-yours: job does not reference it".into());
                }
            }
            // Served as stored: the worker verifies against the record hash,
            // so a tampered blob is caught where it would be executed.
            let bytes = std::fs::read(state.join("blobs").join(&b.sha256))
                .map_err(|e| format!("blob-missing: {}: {e}", b.sha256))?;
            Ok((json!({"sha256": b.sha256}), bytes))
        }
        v => Err(format!("unknown-verb: {v}")),
    }
}

/// Refuse a corrupt live record by name, hold the one-server lock, then serve
/// a loopback listener forever. Prints one JSON line naming the address.
pub fn serve(cfg: ServerConfig, listen: &str) -> Result<(), String> {
    let addr: SocketAddr = listen
        .parse()
        .map_err(|e| format!("bad-listen: {listen}: {e}"))?;
    if !addr.ip().is_loopback() {
        return Err(format!(
            "non-loopback-listen: {listen} refused; slice 1 is loopback only, no TLS"
        ));
    }
    dirs(&cfg.state)?;
    let _ = jobs(&cfg.state)?;
    let _: Vec<WorkerRecord> = load_dir(&cfg.state.join("workers"))?;
    let _: Vec<TokenRecord> = load_dir(&cfg.state.join("tokens"))?;
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(cfg.state.join("lock"))
        .map_err(|e| e.to_string())?;
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Err(format!(
            "state-locked: another farmd serves {}",
            cfg.state.display()
        ));
    }
    let listener = TcpListener::bind(addr).map_err(|e| format!("bind {addr}: {e}"))?;
    println!(
        "{}",
        json!({"listening": listener.local_addr().unwrap().to_string(), "state": cfg.state.display().to_string()})
    );
    std::io::stdout().flush().ok();
    for stream in listener.incoming() {
        let Ok(mut stream) = stream else { continue };
        stream.set_read_timeout(Some(Duration::from_secs(30))).ok();
        let result = (|| -> Result<(Value, Vec<u8>), String> {
            let mut r = BufReader::new(stream.try_clone().map_err(|e| e.to_string())?);
            let req: Request = serde_json::from_str(read_header_line(&mut r)?.trim())
                .map_err(|e| format!("malformed-header: {e}"))?;
            let blob = read_blob(&mut r, req.blob_len, &req.blob_sha256)?;
            handle(&cfg, req, blob)
        })();
        let (ok, error, body, blob) = match result {
            Ok((b, blob)) => (true, None, b, blob),
            Err(e) => (false, Some(e), json!({}), vec![]),
        };
        let resp = Response {
            schema: WIRE.into(),
            ok,
            error,
            body,
            blob_len: blob.len() as u64,
            blob_sha256: (!blob.is_empty()).then(|| sha256_hex(&blob)),
        };
        let _ = stream.write_all(serde_json::to_string(&resp).unwrap().as_bytes());
        let _ = stream.write_all(b"\n");
        let _ = stream.write_all(&blob);
    }
    Ok(())
}
