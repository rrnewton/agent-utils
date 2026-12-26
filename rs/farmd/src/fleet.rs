//! The whole farm as its operator sees it: every worker, how busy the farm
//! was over the last week, and what its jobs cost. Admin only on the wire;
//! `farmd fleet --state` reads the same records beside the server.
//!
//! Two bounded files under `fleet/` in the server state back it: `load.jsonl`
//! holds one load sample per interval, and `jobs.jsonl` keeps a one-line
//! summary of each finished job that retention removed.

use crate::{atomic_write, Job, WorkerRecord};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};

pub(crate) const FLEET_SCHEMA: &str = "farmd/fleet/v1";
/// Time between load samples.
pub(crate) const SAMPLE_SECS: u64 = 300;
/// Eight days of samples at that interval, so a week is always whole.
const MAX_SAMPLES: usize = 8 * 24 * 12;
/// The job history file is cut to its newest half past this size.
const MAX_HISTORY_BYTES: u64 = 16 << 20;
const RECENT_JOBS: usize = 50;
/// How jobs submitted without a category are shown.
pub(crate) const UNCATEGORIZED: &str = "uncategorized";
const HOUR_MS: u64 = 3_600_000;

/// How busy the farm is at one instant. Only online workers count.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct Load {
    pub(crate) t_ms: u64,
    pub(crate) workers_online: u64,
    pub(crate) workers_working: u64,
    pub(crate) workers_idle: u64,
    pub(crate) cpu_millicores: u64,
    pub(crate) cpu_allocated_millicores: u64,
    pub(crate) memory_bytes: u64,
    pub(crate) memory_allocated_bytes: u64,
    pub(crate) gpu_workers: u64,
    /// GPU workers whose owner declared a compute rate. The two sums below
    /// cover only these.
    pub(crate) gpu_workers_with_tflops: u64,
    pub(crate) gpu_tflops: u64,
    /// Rate of the declared GPUs that have a GPU job running.
    pub(crate) gpu_tflops_allocated: u64,
    pub(crate) jobs_queued: u64,
    pub(crate) jobs_running: u64,
    #[serde(default)]
    pub(crate) jobs_running_background: u64,
    #[serde(default)]
    pub(crate) jobs_running_foreground: u64,
    #[serde(default)]
    pub(crate) jobs_queued_background: u64,
    #[serde(default)]
    pub(crate) jobs_queued_foreground: u64,
    #[serde(default)]
    pub(crate) cpu_allocated_background_millicores: u64,
    #[serde(default)]
    pub(crate) cpu_allocated_foreground_millicores: u64,
}

/// Infer a stable workload category when a job was submitted without an explicit `--category`.
///
/// Maps known farm profiles (`selfplay-*`, `nn-train-*`/`lineage-*`, `validate-*`, `soak-*`/`*bench*`/`*ladder*`/`*probe*`)
/// into canonical buckets so real production jobs do not pile up under `"uncategorized"`.
pub(crate) fn effective_category<'a>(
    category: Option<&'a str>,
    profile: &str,
    _class: &str,
) -> &'a str {
    if let Some(c) = category.map(str::trim).filter(|c| !c.is_empty()) {
        return c;
    }
    let p = profile.to_ascii_lowercase();
    if p.starts_with("selfplay") || p.contains("-selfplay") {
        "self-play"
    } else if p.contains("train") || p.contains("lineage") || p.starts_with("nn-") {
        "training"
    } else if p.starts_with("validate") || p.contains("ci-") {
        "ci-validation"
    } else if p.contains("soak")
        || p.contains("bench")
        || p.contains("ladder")
        || p.contains("probe")
    {
        "benchmarks-soak"
    } else {
        UNCATEGORIZED
    }
}

/// Separate low-priority background work (`backfill`, `soak`) from foreground/normal work.
pub(crate) fn priority_bucket(class: &str, profile: &str) -> &'static str {
    if class.eq_ignore_ascii_case("backfill") || profile.to_ascii_lowercase().contains("soak") {
        "low-priority-background"
    } else {
        "foreground-normal"
    }
}

/// One worker, with the profiles and labels its owner configured.
#[derive(Clone, Debug, Serialize)]
struct WorkerRow {
    id: String,
    online: bool,
    working: bool,
    paused: bool,
    last_seen_ms: u64,
    jobs_running: u64,
    cpu_millicores: u64,
    cpu_allocated_millicores: u64,
    memory_bytes: u64,
    memory_allocated_bytes: u64,
    gpu_memory_bytes: Option<u64>,
    gpu_tflops: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    net_zone: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    budget_reason: Option<String>,
    profiles: Vec<String>,
    labels: Vec<String>,
}

/// Whether a job asks for a GPU, by its profile name or its requirements.
pub(crate) fn wants_gpu(job: &Job) -> bool {
    crate::worker::is_gpu_job_request(None, &job.spec.profile, &job.spec.requirements)
}

fn survey(
    jobs: &[Job],
    workers: &[WorkerRecord],
    now: u64,
    online: impl Fn(&WorkerRecord) -> bool,
) -> (Load, Vec<WorkerRow>) {
    #[derive(Default)]
    struct Held {
        jobs: u64,
        cpu: u64,
        memory: u64,
        gpu: bool,
    }
    let mut held = HashMap::<&str, Held>::new();
    for job in jobs.iter().filter(|j| j.state == "running") {
        if let Some(a) = job.attempts.last() {
            let h = held.entry(a.worker.as_str()).or_default();
            h.jobs += 1;
            h.cpu = h.cpu.saturating_add(job.spec.resources.millicores());
            h.memory = h.memory.saturating_add(job.spec.resources.memory_bytes);
            h.gpu |= wants_gpu(job);
        }
    }
    let none = Held::default();
    let mut load = Load {
        t_ms: now,
        jobs_queued: jobs.iter().filter(|j| j.state == "queued").count() as u64,
        jobs_running: jobs.iter().filter(|j| j.state == "running").count() as u64,
        ..Load::default()
    };
    for job in jobs {
        let is_bg =
            priority_bucket(&job.spec.class, &job.spec.profile) == "low-priority-background";
        match job.state.as_str() {
            "running" => {
                let cpu = job.spec.resources.millicores();
                if is_bg {
                    load.jobs_running_background += 1;
                    load.cpu_allocated_background_millicores =
                        load.cpu_allocated_background_millicores.saturating_add(cpu);
                } else {
                    load.jobs_running_foreground += 1;
                    load.cpu_allocated_foreground_millicores =
                        load.cpu_allocated_foreground_millicores.saturating_add(cpu);
                }
            }
            "queued" => {
                if is_bg {
                    load.jobs_queued_background += 1;
                } else {
                    load.jobs_queued_foreground += 1;
                }
            }
            _ => {}
        }
    }
    let mut rows = Vec::with_capacity(workers.len());
    for w in workers {
        let online = online(w);
        let h = held.get(w.id.as_str()).unwrap_or(&none);
        let mut profiles: Vec<String> = w.ad.profiles.iter().map(|p| p.name.clone()).collect();
        profiles.sort_unstable();
        profiles.dedup();
        let row = WorkerRow {
            id: w.id.clone(),
            online,
            working: online && h.jobs > 0,
            paused: w.ad.vetoed,
            last_seen_ms: w.last_seen_ms,
            jobs_running: h.jobs,
            cpu_millicores: w.ad.millicores(),
            cpu_allocated_millicores: h.cpu,
            memory_bytes: w.ad.memory_bytes,
            memory_allocated_bytes: h.memory,
            gpu_memory_bytes: w.ad.gpu_memory_bytes.filter(|b| *b > 0),
            gpu_tflops: w.ad.gpu_tflops,
            net_zone: w.ad.net_zone.clone(),
            budget_reason: w.ad.budget_reason.clone(),
            profiles,
            labels: w.ad.labels.clone(),
        };
        if online {
            load.workers_online += 1;
            load.workers_working += u64::from(row.working);
            load.workers_idle += u64::from(!row.working);
            load.cpu_millicores = load.cpu_millicores.saturating_add(row.cpu_millicores);
            load.cpu_allocated_millicores = load.cpu_allocated_millicores.saturating_add(h.cpu);
            load.memory_bytes = load.memory_bytes.saturating_add(row.memory_bytes);
            load.memory_allocated_bytes = load.memory_allocated_bytes.saturating_add(h.memory);
            load.gpu_workers +=
                u64::from(row.gpu_memory_bytes.is_some() || row.gpu_tflops.is_some());
            if let Some(tflops) = row.gpu_tflops {
                load.gpu_workers_with_tflops += 1;
                load.gpu_tflops += u64::from(tflops);
                load.gpu_tflops_allocated += if h.gpu { u64::from(tflops) } else { 0 };
            }
        }
        rows.push(row);
    }
    rows.sort_by(|a, b| {
        b.online
            .cmp(&a.online)
            .then_with(|| natural_cmp(&a.id, &b.id))
    });
    (load, rows)
}

/// Names in the order a person reads them: each run of digits compares as a
/// number, so `desk-2` comes before `desk-10`. Plain order breaks ties.
fn natural_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    /// The leading run of digits, or of other characters, and what follows it.
    fn run(s: &str) -> (&str, &str, bool) {
        let digits = s.starts_with(|c: char| c.is_ascii_digit());
        let end = s
            .find(|c: char| c.is_ascii_digit() != digits)
            .unwrap_or(s.len());
        (&s[..end], &s[end..], digits)
    }
    let (mut left, mut right) = (a, b);
    while !left.is_empty() && !right.is_empty() {
        let ((x, left_rest, x_digits), (y, right_rest, y_digits)) = (run(left), run(right));
        let order = if x_digits && y_digits {
            let (x, y) = (x.trim_start_matches('0'), y.trim_start_matches('0'));
            x.len().cmp(&y.len()).then_with(|| x.cmp(y))
        } else {
            x.cmp(y)
        };
        if order.is_ne() {
            return order;
        }
        (left, right) = (left_rest, right_rest);
    }
    left.len().cmp(&right.len()).then_with(|| a.cmp(b))
}

/// The farm this instant: totals and every worker, online ones first.
pub(crate) fn now_view(
    jobs: &[Job],
    workers: &[WorkerRecord],
    now: u64,
    online: impl Fn(&WorkerRecord) -> bool,
) -> Value {
    let (load, rows) = survey(jobs, workers, now, online);
    json!({"schema": FLEET_SCHEMA, "now_ms": now, "load": load, "workers": rows})
}

fn load_path(state: &Path) -> PathBuf {
    state.join("fleet").join("load.jsonl")
}

fn history_path(state: &Path) -> PathBuf {
    state.join("fleet").join("jobs.jsonl")
}

/// Rows of a line-per-record file. A line torn by a crash is skipped: these
/// files are history, never a record anything is decided from.
fn read_lines<T: serde::de::DeserializeOwned>(path: &Path) -> Result<Vec<T>, String> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(text
            .lines()
            .filter_map(|l| serde_json::from_str(l).ok())
            .collect()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(format!("read {}: {e}", path.display())),
    }
}

fn to_lines<T: Serialize>(rows: &[T]) -> Vec<u8> {
    let mut out = Vec::new();
    for row in rows {
        out.extend(serde_json::to_vec(row).unwrap());
        out.push(b'\n');
    }
    out
}

fn append_lines<T: Serialize>(path: &Path, rows: &[T]) -> Result<(), String> {
    use std::os::unix::fs::OpenOptionsExt;
    let named = |e: std::io::Error| format!("append {}: {e}", path.display());
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(named)?;
    }
    // The leading newline ends a line an earlier crash may have torn.
    let mut bytes = b"\n".to_vec();
    bytes.extend(to_lines(rows));
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(path)
        .and_then(|mut f| f.write_all(&bytes))
        .map_err(named)
}

/// Add one load sample, keeping the newest [`MAX_SAMPLES`].
pub(crate) fn record_load(state: &Path, load: &Load) -> Result<(), String> {
    let path = load_path(state);
    let mut rows: Vec<Load> = read_lines(&path)?;
    if rows.len() < MAX_SAMPLES + MAX_SAMPLES / 4 {
        return append_lines(&path, std::slice::from_ref(load));
    }
    rows.push(load.clone());
    let rows = &rows[rows.len() - MAX_SAMPLES..];
    atomic_write(&path, &to_lines(rows))
}

/// Take one load sample from the records as they stand.
pub(crate) fn sample(
    state: &Path,
    jobs: &[Job],
    workers: &[WorkerRecord],
    now: u64,
    online: impl Fn(&WorkerRecord) -> bool,
) -> Result<(), String> {
    record_load(state, &survey(jobs, workers, now, online).0)
}

pub(crate) fn load_view(state: &Path, now: u64, hours: u64) -> Result<Value, String> {
    let since = now.saturating_sub(hours * HOUR_MS);
    let mut rows: Vec<Load> = read_lines(&load_path(state))?;
    rows.retain(|r| (since..=now).contains(&r.t_ms));
    rows.sort_by_key(|r| r.t_ms);
    Ok(json!({
        "schema": FLEET_SCHEMA, "now_ms": now, "window_hours": hours,
        "sample_secs": SAMPLE_SECS, "samples": rows,
    }))
}

/// One finished job, reduced to what the statistics need.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct JobSummary {
    id: String,
    label: String,
    submitter: String,
    #[serde(default)]
    category: Option<String>,
    profile: String,
    class: String,
    state: String,
    submitted_ms: u64,
    finished_ms: u64,
    /// Time every attempt held a worker, or `None` when none was timed.
    #[serde(default)]
    run_ms: Option<u64>,
    cpu_millicores: u64,
    memory_bytes: u64,
    gpu: bool,
    /// CPU time the job really used, when every attempt was measured.
    #[serde(default)]
    cpu_used_usec: Option<u64>,
    #[serde(default)]
    worker: Option<String>,
}

impl JobSummary {
    fn new(state: &Path, job: &Job) -> Self {
        let usage = crate::accounting::usage(state, job).unwrap_or_default();
        Self {
            id: job.id.clone(),
            label: job.spec.label.clone(),
            submitter: job.submitter.clone(),
            category: job.spec.category.clone(),
            profile: job.spec.profile.clone(),
            class: job.spec.class.clone(),
            state: job.state.clone(),
            submitted_ms: job.submitted_ms,
            finished_ms: usage.finished_ms.unwrap_or(job.updated_ms),
            run_ms: usage.run_ms,
            cpu_millicores: job.spec.resources.millicores(),
            memory_bytes: job.spec.resources.memory_bytes,
            gpu: wants_gpu(job),
            cpu_used_usec: usage.cpu_usec,
            worker: job.attempts.last().map(|a| a.worker.clone()),
        }
    }

    fn category(&self) -> &str {
        effective_category(self.category.as_deref(), &self.profile, &self.class)
    }

    fn priority_bucket(&self) -> &'static str {
        priority_bucket(&self.class, &self.profile)
    }

    /// Core-hours reserved: the cores asked for, for as long as it ran.
    fn cpu_hours(&self) -> f64 {
        self.run_ms.unwrap_or(0) as f64 * self.cpu_millicores as f64 / 1000.0 / HOUR_MS as f64
    }

    fn gpu_hours(&self) -> f64 {
        if self.gpu {
            self.run_ms.unwrap_or(0) as f64 / HOUR_MS as f64
        } else {
            0.0
        }
    }
}

/// Keep the summaries of jobs retention is about to remove. Called before
/// their records go, so a crash can repeat a line but never lose one.
pub(crate) fn archive(state: &Path, jobs: &[&Job]) -> Result<(), String> {
    if jobs.is_empty() {
        return Ok(());
    }
    let path = history_path(state);
    let rows: Vec<JobSummary> = jobs.iter().map(|j| JobSummary::new(state, j)).collect();
    append_lines(&path, &rows)?;
    if std::fs::metadata(&path).is_ok_and(|m| m.len() > MAX_HISTORY_BYTES) {
        let rows: Vec<JobSummary> = read_lines(&path)?;
        atomic_write(&path, &to_lines(&rows[rows.len() / 2..]))?;
    }
    Ok(())
}

#[derive(Default)]
struct Tally {
    by_state: BTreeMap<String, u64>,
    total: u64,
    cpu_hours: f64,
    gpu_hours: f64,
    cpu_hours_used: f64,
    jobs_measured: u64,
    run_ms: Vec<u64>,
}

impl Tally {
    fn add(&mut self, job: &JobSummary) {
        self.total += 1;
        *self.by_state.entry(job.state.clone()).or_default() += 1;
        self.cpu_hours += job.cpu_hours();
        self.gpu_hours += job.gpu_hours();
        if let Some(used) = job.cpu_used_usec {
            self.jobs_measured += 1;
            self.cpu_hours_used += used as f64 / 1000.0 / HOUR_MS as f64;
        }
        self.run_ms.extend(job.run_ms);
    }

    fn finish(mut self) -> Value {
        self.run_ms.sort_unstable();
        let timed = self.run_ms.len();
        // Nearest rank, so every figure is a time some job really took.
        let rank = |percent: usize| {
            (timed > 0).then(|| self.run_ms[(timed * percent).div_ceil(100).max(1) - 1])
        };
        let sum: u64 = self.run_ms.iter().sum();
        let count = |state: &str| self.by_state.get(state).copied().unwrap_or(0);
        json!({
            "total": self.total,
            "succeeded": count("succeeded"),
            "failed": count("failed"),
            "cancelled": count("cancelled"),
            "could_not_run": count("could_not_run"),
            "aborted": count("aborted"),
            "cpu_hours": self.cpu_hours,
            "gpu_hours": self.gpu_hours,
            "cpu_hours_used": (self.jobs_measured > 0).then_some(self.cpu_hours_used),
            "jobs_with_measured_cpu": self.jobs_measured,
            "jobs_timed": timed,
            "run_ms": {
                "mean": (timed > 0).then(|| sum / timed as u64),
                "median": rank(50), "p95": rank(95), "max": self.run_ms.last(),
            },
        })
    }
}

/// Finished-job statistics over the last `hours`: overall, by category, over
/// time, and the newest jobs. `category` narrows all but the category list.
pub(crate) fn jobs_view(
    state: &Path,
    jobs: &[Job],
    now: u64,
    hours: u64,
    category: Option<&str>,
) -> Result<Value, String> {
    let since = now.saturating_sub(hours * HOUR_MS);
    let mut finished: Vec<JobSummary> = jobs
        .iter()
        .filter(|j| j.terminal() && j.updated_ms >= since)
        .map(|j| JobSummary::new(state, j))
        .collect();
    let mut seen: HashSet<String> = jobs.iter().map(|j| j.id.clone()).collect();
    for old in read_lines::<JobSummary>(&history_path(state))? {
        if seen.insert(old.id.clone()) {
            finished.push(old);
        }
    }
    finished.retain(|j| (since..=now).contains(&j.finished_ms));
    finished.sort_by(|a, b| (b.finished_ms, &b.id).cmp(&(a.finished_ms, &a.id)));

    #[derive(Default)]
    struct Category {
        tally: Tally,
        queued: u64,
        running: u64,
    }
    let mut categories = BTreeMap::<String, Category>::new();
    let mut priority_classes = BTreeMap::<String, Category>::new();
    for job in &finished {
        let c = categories.entry(job.category().to_string()).or_default();
        c.tally.add(job);
        let p = priority_classes
            .entry(job.priority_bucket().to_string())
            .or_default();
        p.tally.add(job);
    }
    for job in jobs.iter().filter(|j| !j.terminal()) {
        let name = effective_category(
            job.spec.category.as_deref(),
            &job.spec.profile,
            &job.spec.class,
        );
        let c = categories.entry(name.to_string()).or_default();
        c.queued += u64::from(job.state == "queued");
        c.running += u64::from(job.state == "running");
        let pname = priority_bucket(&job.spec.class, &job.spec.profile);
        let p = priority_classes.entry(pname.to_string()).or_default();
        p.queued += u64::from(job.state == "queued");
        p.running += u64::from(job.state == "running");
    }

    let selected = |j: &&JobSummary| category.is_none_or(|c| c == j.category());
    let mut overall = Tally::default();
    // Hours for a day's view, quarter days for a longer one.
    let step = if hours <= 24 { HOUR_MS } else { 6 * HOUR_MS };
    let buckets = usize::try_from((hours * HOUR_MS).div_ceil(step)).unwrap_or(0);
    let mut timeline = vec![(0u64, 0u64, 0f64, 0f64); buckets];
    for job in finished.iter().filter(selected) {
        overall.add(job);
        let at = usize::try_from((job.finished_ms - since) / step).unwrap_or(0);
        if let Some(slot) = timeline.get_mut(at.min(buckets.saturating_sub(1))) {
            slot.0 += 1;
            slot.1 += u64::from(job.state == "succeeded");
            slot.2 += job.cpu_hours();
            slot.3 += job.gpu_hours();
        }
    }
    let recent: Vec<Value> = finished
        .iter()
        .filter(selected)
        .take(RECENT_JOBS)
        .map(|j| {
            let mut v = serde_json::to_value(j).unwrap();
            v["category"] = json!(j.category());
            v["priority_bucket"] = json!(j.priority_bucket());
            v
        })
        .collect();
    Ok(json!({
        "schema": FLEET_SCHEMA,
        "now_ms": now,
        "window_hours": hours,
        "category": category,
        "overall": overall.finish(),
        "categories": categories.into_iter().map(|(name, c)| {
            let mut row = c.tally.finish();
            row["category"] = json!(name);
            row["queued"] = json!(c.queued);
            row["running"] = json!(c.running);
            row
        }).collect::<Vec<_>>(),
        "priority_classes": priority_classes.into_iter().map(|(name, c)| {
            let mut row = c.tally.finish();
            row["priority_class"] = json!(name);
            row["queued"] = json!(c.queued);
            row["running"] = json!(c.running);
            row
        }).collect::<Vec<_>>(),
        "timeline": timeline.iter().enumerate().map(|(i, t)| json!({
            "t_ms": since + i as u64 * step, "finished": t.0, "succeeded": t.1,
            "cpu_hours": t.2, "gpu_hours": t.3,
        })).collect::<Vec<_>>(),
        "timeline_step_ms": step,
        "recent": recent,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_797_000_000_000;

    #[test]
    fn worker_names_sort_by_the_numbers_in_them() {
        let want = [
            "1box",
            "desk",
            "desk-1",
            "desk-01",
            "desk-2",
            "desk-2a",
            "desk-10",
            "desk-10-3",
            "desk-10-20",
            "gpu",
            "gpu-99999999999999999999999",
            "gpu-100000000000000000000000",
        ];
        let mut got = want;
        got.reverse();
        got.sort_by(|a, b| natural_cmp(a, b));
        // "desk-1" and "desk-01" are the same number: plain order decides.
        let mut expected = want;
        expected.swap(2, 3);
        assert_eq!(got, expected);
        assert!(natural_cmp("desk-2", "desk-2").is_eq());
    }

    fn state_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "farmd-fleet-{name}-{}-{}",
            std::process::id(),
            crate::now_ms()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn job(id: &str, state: &str, profile: &str, category: Option<&str>, ended_ago_ms: u64) -> Job {
        let end = NOW - ended_ago_ms;
        let attempts = if state == "queued" {
            json!([])
        } else {
            json!([{"worker": "box", "generation": 1, "lease_expires_ms": end,
                    "started_ms": end - HOUR_MS,
                    "outcome": (state != "running").then_some(state), "reason": null}])
        };
        let mut spec = json!({
            "idempotency_key": id, "label": id, "class": "ci", "profile": profile,
            "input": {"kind": "none", "blob_sha256": null, "commit": null, "tree": null},
            "resources": {"cpus": 2, "memory_bytes": 1 << 30, "disk_bytes": 0, "exclusive": false},
            "timeout_secs": 60, "max_attempts": 1,
        });
        if let Some(c) = category {
            spec["category"] = json!(c);
        }
        serde_json::from_value(json!({
            "schema": "farmd/job/v1", "id": id, "sequence": 1, "submitter": "alice",
            "body_sha256": "0".repeat(64), "spec": spec, "state": state,
            "submitted_ms": end - 2 * HOUR_MS, "updated_ms": end, "attempts": attempts,
            "cancel_requested": false, "log_bytes": 0, "log_truncated": false,
            "artifacts": [], "missing_outputs": [], "stale_rejections": [],
            "result_reason": null, "exit_code": null, "progress": null,
        }))
        .unwrap()
    }

    fn worker(id: &str, gpu: Option<u32>, seen: u64) -> WorkerRecord {
        let mut ad = json!({
            "labels": ["linux"], "profiles": [], "allowed_submitters": [], "slots": 4,
            "cpus": 8, "memory_bytes": 16u64 << 30, "disk_bytes": 0, "free_cpus": 8,
            "free_memory_bytes": 16u64 << 30, "free_disk_bytes": 0, "running": 0,
            "vetoed": false, "can_claim": true,
        });
        if let Some(t) = gpu {
            ad["gpu_tflops"] = json!(t);
            ad["gpu_memory_bytes"] = json!(8u64 << 30);
        }
        serde_json::from_value(json!({"id": id, "last_seen_ms": seen, "ad": ad})).unwrap()
    }

    #[test]
    fn totals_count_online_workers_and_only_declared_gpu_rates() {
        let mut undeclared = worker("undeclared", None, NOW);
        undeclared.ad.gpu_memory_bytes = Some(8 << 30);
        let workers = [
            worker("box", Some(40), NOW),
            worker("spare", Some(20), NOW),
            undeclared,
            worker("gone", Some(99), 0),
        ];
        let jobs = [
            job("g", "running", "gpu-train", None, 0),
            job("q", "queued", "check", None, 0),
        ];
        let v = now_view(&jobs, &workers, NOW, |w| w.last_seen_ms == NOW);
        let load = &v["load"];
        assert_eq!(load["workers_online"], 3);
        assert_eq!(
            (&load["workers_working"], &load["workers_idle"]),
            (&json!(1), &json!(2))
        );
        assert_eq!(load["cpu_millicores"], 24_000);
        assert_eq!(load["cpu_allocated_millicores"], 2000);
        assert_eq!(
            (&load["gpu_workers"], &load["gpu_workers_with_tflops"]),
            (&json!(3), &json!(2))
        );
        assert_eq!(
            (&load["gpu_tflops"], &load["gpu_tflops_allocated"]),
            (&json!(60), &json!(40))
        );
        assert_eq!(
            (&load["jobs_queued"], &load["jobs_running"]),
            (&json!(1), &json!(1))
        );
        let ids: Vec<_> = v["workers"]
            .as_array()
            .unwrap()
            .iter()
            .map(|w| &w["id"])
            .collect();
        assert_eq!(ids, ["box", "spare", "undeclared", "gone"]);
        assert_eq!(v["workers"][2]["gpu_tflops"], Value::Null);
        assert_eq!(v["workers"][3]["working"], false);
    }

    #[test]
    fn load_history_is_bounded_and_survives_a_torn_line() {
        let state = state_dir("ring");
        let at = |i: usize| Load {
            t_ms: NOW - (4000 - i as u64) * SAMPLE_SECS * 1000,
            jobs_running: i as u64,
            ..Load::default()
        };
        for i in 0..20 {
            record_load(&state, &at(i)).unwrap();
        }
        std::fs::OpenOptions::new()
            .append(true)
            .open(load_path(&state))
            .unwrap()
            .write_all(b"{\"t_ms\": 12")
            .unwrap();
        record_load(&state, &at(20)).unwrap();
        let rows: Vec<Load> = read_lines(&load_path(&state)).unwrap();
        assert_eq!(rows.len(), 21);

        let full: Vec<Load> = (0..MAX_SAMPLES + MAX_SAMPLES / 4).map(at).collect();
        std::fs::write(load_path(&state), to_lines(&full)).unwrap();
        record_load(&state, &at(3999)).unwrap();
        let rows: Vec<Load> = read_lines(&load_path(&state)).unwrap();
        assert_eq!(rows.len(), MAX_SAMPLES);
        assert_eq!(rows.last().unwrap().jobs_running, 3999);

        let day = load_view(&state, NOW, 24).unwrap();
        assert_eq!(day["samples"].as_array().unwrap().len(), 1);
        std::fs::remove_dir_all(state).unwrap();
    }

    #[test]
    fn job_statistics_group_by_category_and_outlive_retention() {
        let state = state_dir("jobs");
        let jobs = [
            job("a", "succeeded", "gpu-train", Some("training"), HOUR_MS),
            job("b", "failed", "check", Some("ci"), 2 * HOUR_MS),
            job("c", "succeeded", "check", None, 3 * HOUR_MS),
            job("old", "succeeded", "check", Some("ci"), 30 * HOUR_MS),
            job("r", "running", "check", Some("ci"), 0),
        ];
        let before = jobs_view(&state, &jobs, NOW, 24, None).unwrap();
        let all = &before["overall"];
        assert_eq!(
            (&all["total"], &all["succeeded"], &all["failed"]),
            (&json!(3), &json!(2), &json!(1))
        );
        // Three one-hour jobs of two cores, one of them on a GPU.
        assert_eq!(
            (&all["cpu_hours"], &all["gpu_hours"]),
            (&json!(6.0), &json!(1.0))
        );
        assert_eq!(all["run_ms"]["median"], HOUR_MS);
        assert_eq!(all["cpu_hours_used"], Value::Null);
        let names: Vec<_> = before["categories"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| {
                (
                    c["category"].as_str().unwrap(),
                    c["total"].as_u64().unwrap(),
                    c["running"].as_u64().unwrap(),
                )
            })
            .collect();
        assert_eq!(
            names,
            [("ci", 1, 1), ("training", 1, 0), (UNCATEGORIZED, 1, 0)]
        );
        let finished: u64 = before["timeline"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["finished"].as_u64().unwrap())
            .sum();
        assert_eq!(finished, 3);

        let ci = jobs_view(&state, &jobs, NOW, 168, Some("ci")).unwrap();
        assert_eq!(ci["overall"]["total"], 2);
        assert_eq!(ci["recent"][0]["id"], "b");
        assert_eq!(ci["recent"].as_array().unwrap().len(), 2);
        assert_eq!(ci["categories"].as_array().unwrap().len(), 3);
        let bare = jobs_view(&state, &jobs, NOW, 24, Some(UNCATEGORIZED)).unwrap();
        assert_eq!(bare["recent"][0]["id"], "c");

        // Archive twice, as a crash between the two steps would.
        archive(&state, &[&jobs[0], &jobs[1]]).unwrap();
        archive(&state, &[&jobs[1]]).unwrap();
        let after = jobs_view(&state, &jobs[2..], NOW, 24, None).unwrap();
        assert_eq!(after["overall"], before["overall"]);
        assert_eq!(after["recent"], before["recent"]);
        std::fs::remove_dir_all(state).unwrap();
    }

    #[test]
    fn infers_workload_categories_and_separates_background_priority() {
        assert_eq!(
            effective_category(None, "selfplay-podman-v1", "backfill"),
            "self-play"
        );
        assert_eq!(
            effective_category(None, "nn-train-cuda", "batch"),
            "training"
        );
        assert_eq!(
            effective_category(None, "validate-shard-v1", "ci"),
            "ci-validation"
        );
        assert_eq!(
            effective_category(None, "primary-us-bg-bench", "backfill"),
            "benchmarks-soak"
        );
        assert_eq!(
            effective_category(None, "soak-v09", "backfill"),
            "benchmarks-soak"
        );
        assert_eq!(
            effective_category(Some("custom"), "selfplay-podman-v1", "backfill"),
            "custom"
        );

        assert_eq!(
            priority_bucket("backfill", "selfplay-podman-v1"),
            "low-priority-background"
        );
        assert_eq!(
            priority_bucket("batch", "soak-v09"),
            "low-priority-background"
        );
        assert_eq!(
            priority_bucket("batch", "nn-train-cuda"),
            "foreground-normal"
        );
        assert_eq!(
            priority_bucket("ci", "validate-normal-v1"),
            "foreground-normal"
        );

        let state = state_dir("priority");
        let mut bg = job("bg1", "running", "selfplay-podman-v1", None, 0);
        bg.spec.class = "backfill".into();
        let fg = job("fg1", "running", "nn-train-cuda", None, 0);
        let workers = [worker("box", Some(40), NOW)];
        let now_v = now_view(&[bg.clone(), fg.clone()], &workers, NOW, |_| true);
        assert_eq!(now_v["load"]["jobs_running_background"], 1);
        assert_eq!(now_v["load"]["jobs_running_foreground"], 1);
        assert_eq!(now_v["load"]["cpu_allocated_background_millicores"], 2000);
        assert_eq!(now_v["load"]["cpu_allocated_foreground_millicores"], 2000);

        let jobs_v = jobs_view(&state, &[bg, fg], NOW, 24, None).unwrap();
        let cats: Vec<&str> = jobs_v["categories"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["category"].as_str().unwrap())
            .collect();
        assert_eq!(cats, ["self-play", "training"]);
        let pcs: Vec<&str> = jobs_v["priority_classes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["priority_class"].as_str().unwrap())
            .collect();
        assert_eq!(pcs, ["foreground-normal", "low-priority-background"]);
        std::fs::remove_dir_all(state).unwrap();
    }
}
