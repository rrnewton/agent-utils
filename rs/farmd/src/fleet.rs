//! The whole farm as its operator sees it: every worker, how busy the farm
//! was over the last week, and what its jobs cost. Admin only on the wire;
//! `farmd fleet --state` reads the same records beside the server.
//!
//! Bounded files under `fleet/` in the server state back it: `load.jsonl`
//! holds one load sample per interval, and `jobs.jsonl` keeps a one-line
//! summary of each finished job that retention removed. The minutes/ directory
//! holds one bounded series of whole-host measurements per worker.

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
#[cfg(test)]
use crate::shared::UNCATEGORIZED;
/// How jobs submitted without a category are shown.
use crate::shared::{effective_category, priority_bucket};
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
    /// Held back by request, or waiting for another job; not in `jobs_queued`.
    #[serde(default)]
    pub(crate) jobs_held: u64,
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

/// One active job currently running on a worker.
#[derive(Clone, Debug, Serialize)]
struct ActiveJobRow {
    id: String,
    label: String,
    category: String,
    profile: String,
    class: String,
    cpu_millicores: u64,
    memory_bytes: u64,
    gpu: bool,
    started_ms: u64,
}

/// Safe summary of a worker's generic signed-OCI runner (`podman-oci`).
/// Carries no host filesystem paths or private submitter lists.
#[derive(Clone, Debug, Serialize)]
struct OciRunnerSummary {
    runtime: String,
    classes: Vec<String>,
    placements: Vec<String>,
    networks: Vec<String>,
    limits: String,
    allow_gpu: bool,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    cache_pools: BTreeMap<String, String>,
}

/// Safe summary of a governed worker's live governor state.
#[derive(Clone, Debug, Serialize)]
struct GovernorSummary {
    profile: String,
    state: String,
    presence: String,
    cpu_percent: u64,
    memory_percent: u64,
    external_cpu_percent: u64,
    frozen: bool,
    memory_shedding: bool,
    reason: String,
}

/// One worker, with the profiles, labels, hardware, and live load its owner
/// configured or reported.
#[derive(Clone, Debug, Serialize)]
struct WorkerRow {
    id: String,
    online: bool,
    working: bool,
    paused: bool,
    can_claim: bool,
    last_seen_ms: u64,
    slots: u64,
    jobs_running: u64,
    cpu_millicores: u64,
    cpu_allocated_millicores: u64,
    free_cpu_millicores: u64,
    memory_bytes: u64,
    memory_allocated_bytes: u64,
    free_memory_bytes: u64,
    disk_bytes: u64,
    free_disk_bytes: u64,
    gpu_memory_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    free_gpu_memory_bytes: Option<u64>,
    gpu_tflops: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    gpu_model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    net_zone: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    data_tier: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pause_note: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    budget_percent: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    budget_reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cuda_probe_status: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    oci_runner: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    oci_capabilities: Option<OciRunnerSummary>,
    #[serde(skip_serializing_if = "Option::is_none")]
    governor: Option<GovernorSummary>,
    /// Short stable identifier derived from `utilization.machine`, shared by
    /// multiple worker daemons running on the same physical host.
    #[serde(skip_serializing_if = "Option::is_none")]
    machine_id: Option<String>,
    /// Other worker IDs sharing the same physical machine, naturally sorted.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    peers_on_machine: Vec<String>,
    /// Latest whole-machine measurement and host pressure snapshot.
    #[serde(skip_serializing_if = "Option::is_none")]
    utilization: Option<crate::MachineUse>,
    /// Jobs currently running on this worker.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    active_jobs: Vec<ActiveJobRow>,
    /// What the worker says about itself; absent before farmd 0.66.0.
    #[serde(skip_serializing_if = "Option::is_none")]
    self_report: Option<crate::self_report::SelfReport>,
    /// What is missing on that machine, each with the step that fixes it.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    next_steps: Vec<&'static str>,
    /// The image it is fetching, or why it couldn't.
    #[serde(skip_serializing_if = "Option::is_none")]
    image: Option<crate::ImageStatus>,
    profiles: Vec<String>,
    labels: Vec<String>,
}

/// Whether a job asks for a GPU, by its profile name or its requirements.
pub(crate) fn wants_gpu(job: &Job) -> bool {
    crate::worker::is_gpu_job_request(None, &job.spec.profile, &job.spec.requirements)
}

fn survey(
    jobs: &[crate::Record],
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
        active: Vec<ActiveJobRow>,
    }
    let mut held = HashMap::<&str, Held>::new();
    for job in jobs.iter().filter(|j| j.state == "running") {
        if let Some(a) = job.attempts.last() {
            let h = held.entry(a.worker.as_str()).or_default();
            let job_gpu = wants_gpu(job);
            let job_cpu = job.spec.resources.millicores();
            let job_mem = job.spec.resources.memory_bytes;
            h.jobs += 1;
            h.cpu = h.cpu.saturating_add(job_cpu);
            h.memory = h.memory.saturating_add(job_mem);
            h.gpu |= job_gpu;
            h.active.push(ActiveJobRow {
                id: job.id.clone(),
                label: job.spec.label.clone(),
                category: effective_category(
                    job.spec.category.as_deref(),
                    &job.spec.profile,
                    &job.spec.class,
                )
                .to_string(),
                profile: job.spec.profile.clone(),
                class: job.spec.class.clone(),
                cpu_millicores: job_cpu,
                memory_bytes: job_mem,
                gpu: job_gpu,
                started_ms: a.started_ms,
            });
        }
    }
    for h in held.values_mut() {
        h.active.sort_by(|a, b| {
            b.started_ms
                .cmp(&a.started_ms)
                .then_with(|| a.id.cmp(&b.id))
        });
    }
    let mut machine_members = HashMap::<&str, Vec<String>>::new();
    for w in workers {
        if let Some(u) = w.ad.utilization.as_ref() {
            machine_members
                .entry(u.machine.as_str())
                .or_default()
                .push(w.id.clone());
        }
    }
    for members in machine_members.values_mut() {
        members.sort_by(|a, b| natural_cmp(a, b));
    }
    let none = Held::default();
    let mut load = Load {
        t_ms: now,
        jobs_queued: jobs.iter().filter(|j| j.state == "queued").count() as u64,
        jobs_held: jobs.iter().filter(|j| j.state == "waiting").count() as u64,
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
        let machine_id =
            w.ad.utilization
                .as_ref()
                .map(|u| u.machine[..u.machine.len().min(12)].to_string());
        let peers_on_machine =
            w.ad.utilization
                .as_ref()
                .and_then(|u| machine_members.get(u.machine.as_str()))
                .map(|members| {
                    members
                        .iter()
                        .filter(|id| id.as_str() != w.id.as_str())
                        .cloned()
                        .collect()
                })
                .unwrap_or_default();
        let oci_capabilities = w.ad.oci_runner.as_ref().map(|oci| OciRunnerSummary {
            runtime: oci.runtime.clone(),
            classes: oci.classes.clone(),
            placements: oci.placements.clone(),
            networks: oci.networks.clone(),
            limits: oci.limits.clone(),
            allow_gpu: oci.allow_gpu,
            cache_pools: oci.cache_pools.clone(),
        });
        let governor = w.ad.governor.as_ref().map(|g| GovernorSummary {
            profile: g.profile.clone(),
            state: g.state.clone(),
            presence: g.presence.clone(),
            cpu_percent: g.cpu_percent,
            memory_percent: g.memory_percent,
            external_cpu_percent: g.external_cpu_percent,
            frozen: g.frozen,
            memory_shedding: g.memory_shedding,
            reason: g.reason.clone(),
        });
        let row = WorkerRow {
            id: w.id.clone(),
            online,
            working: online && h.jobs > 0,
            paused: w.ad.vetoed,
            can_claim: w.ad.can_claim,
            last_seen_ms: w.last_seen_ms,
            slots: w.ad.slots,
            jobs_running: h.jobs,
            cpu_millicores: w.ad.millicores(),
            cpu_allocated_millicores: h.cpu,
            free_cpu_millicores: w.ad.free_millicores(),
            memory_bytes: w.ad.memory_bytes,
            memory_allocated_bytes: h.memory,
            free_memory_bytes: w.ad.free_memory_bytes,
            disk_bytes: w.ad.disk_bytes,
            free_disk_bytes: w.ad.free_disk_bytes,
            gpu_memory_bytes: w.ad.gpu_memory_bytes.filter(|b| *b > 0),
            free_gpu_memory_bytes: w
                .ad
                .gpu_memory_bytes
                .filter(|b| *b > 0)
                .and(w.ad.free_gpu_memory_bytes),
            gpu_tflops: w.ad.gpu_tflops,
            gpu_model: w.ad.gpu_model.clone(),
            net_zone: w.ad.net_zone.clone(),
            data_tier: w.ad.data_tier.clone(),
            pause_note: w.ad.pause_note.clone(),
            budget_percent: w.ad.budget_percent,
            budget_reason: w.ad.budget_reason.clone(),
            cuda_probe_status: w.ad.cuda_probe_status.clone(),
            oci_runner: w.ad.oci_runner.is_some(),
            oci_capabilities,
            governor,
            machine_id,
            peers_on_machine,
            utilization: w.ad.utilization.clone(),
            active_jobs: if online { h.active.clone() } else { Vec::new() },
            next_steps: w
                .ad
                .self_report
                .as_ref()
                .map_or_else(Vec::new, |r| r.next_steps()),
            self_report: w.ad.self_report.clone(),
            image: w.ad.image.clone(),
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
            let gpu_healthy = row.cuda_probe_status.as_deref() != Some("failed");
            load.gpu_workers += u64::from(
                gpu_healthy && (row.gpu_memory_bytes.is_some() || row.gpu_tflops.is_some()),
            );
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
    jobs: &[crate::Record],
    workers: &[WorkerRecord],
    now: u64,
    online: impl Fn(&WorkerRecord) -> bool,
) -> Value {
    let (load, rows) = survey(jobs, workers, now, online);
    json!({"schema": FLEET_SCHEMA, "now_ms": now, "load": load, "workers": rows})
}

/// Minute samples use the server's clock. Keep only aggregate measurements
/// and whether this worker had matching backfill waiting at the time.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Minute {
    t_ms: u64,
    foreground: u8,
    background: u8,
    memory: Option<u8>,
    disk: Option<u8>,
    gpu: Option<u8>,
    backfill: bool,
}

fn minute_path(state: &Path, id: &str) -> PathBuf {
    state.join("fleet/minutes").join(format!("{id}.jsonl"))
}

pub(crate) fn record_minute(
    state: &Path,
    worker: &WorkerRecord,
    now: u64,
    backfill: bool,
) -> Result<(), String> {
    let Some(u) = worker.ad.utilization.as_ref() else {
        return Ok(());
    };
    let path = minute_path(state, &worker.id);
    let mut rows = read_lines::<Minute>(&path)?;
    if rows.last().is_some_and(|r| now / 60_000 <= r.t_ms / 60_000) {
        return Ok(());
    }
    let row = Minute {
        t_ms: now,
        foreground: u.foreground,
        background: u.background,
        memory: u.memory,
        disk: u.disk,
        gpu: u.gpu,
        backfill,
    };
    if rows.len() < 1500 {
        return append_lines(&path, &[row]);
    }
    rows.retain(|r| r.t_ms >= now.saturating_sub(24 * HOUR_MS));
    rows.push(row);
    atomic_write(&path, &to_lines(&rows))
}

#[derive(Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Thresholds {
    silent_minutes: u64,
    idle_percent: u8,
    idle_minutes: u64,
    foreground_percent: u8,
    foreground_minutes: u64,
}

impl Default for Thresholds {
    fn default() -> Self {
        Self {
            silent_minutes: 10,
            idle_percent: 15,
            idle_minutes: 15,
            foreground_percent: 10,
            foreground_minutes: 30,
        }
    }
}

impl Thresholds {
    fn load(state: &Path) -> Result<Self, String> {
        let limits: Self = match std::fs::read(state.join("fleet/thresholds.json")) {
            Ok(data) => {
                serde_json::from_slice(&data).map_err(|e| format!("fleet thresholds: {e}"))?
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Self::default(),
            Err(e) => return Err(format!("read fleet thresholds: {e}")),
        };
        if limits.idle_percent > 100
            || limits.foreground_percent > 100
            || [
                limits.silent_minutes,
                limits.idle_minutes,
                limits.foreground_minutes,
            ]
            .iter()
            .any(|n| !(1..=1440).contains(n))
        {
            return Err("fleet thresholds require 0–100 percent and 1–1440 minutes".into());
        }
        Ok(limits)
    }

    fn alarms(&self, samples: &[Minute], now: u64, seen: u64) -> Value {
        let silent = now.saturating_sub(seen) >= self.silent_minutes * 60_000;
        // Allow polling jitter across a minute boundary. Never interpolate
        // over a dropped sample, or count a stale observation as current.
        let sustained = |minutes: u64, bad: &dyn Fn(&Minute) -> bool| {
            let mut next = now;
            let mut count = 0;
            for r in samples.iter().rev() {
                if next.saturating_sub(r.t_ms) > 90_000 || !bad(r) {
                    break;
                }
                next = r.t_ms;
                count += 1;
                if count >= minutes {
                    return true;
                }
            }
            false
        };
        json!({
            "silent": silent,
            "backfill_idle": !silent && sustained(self.idle_minutes, &|s| s.backfill &&
                100u8.saturating_sub(s.foreground).saturating_sub(s.background) > self.idle_percent),
            // Only the operator knows whether this machine has active agents.
            "low_foreground": !silent && sustained(self.foreground_minutes, &|s| s.foreground < self.foreground_percent)
        })
    }
}

/// Mean percentages over the recorded samples; `null` where nothing was read.
/// Takes the reply's own rows, so the table view can work the same figures out
/// from a server that doesn't send them.
pub(crate) fn day_average(samples: &Value) -> Value {
    let samples = samples.as_array().map_or(&[][..], Vec::as_slice);
    let mean = |key: &str| {
        let values: Vec<u64> = samples.iter().filter_map(|s| s[key].as_u64()).collect();
        let sum: u64 = values.iter().sum();
        (!values.is_empty()).then(|| (sum as f64 * 10.0 / values.len() as f64).round() / 10.0)
    };
    json!({
        "samples": samples.len(),
        "foreground": mean("foreground"),
        "background": mean("background"),
        "memory": mean("memory"),
        "disk": mean("disk"),
        "gpu": mean("gpu"),
    })
}

pub(crate) fn machines(state: &Path, workers: &[WorkerRecord], now: u64) -> Result<Value, String> {
    let limits = Thresholds::load(state)?;
    let mut hosts: BTreeMap<String, Vec<&WorkerRecord>> = BTreeMap::new();
    for w in workers {
        let id =
            w.ad.utilization
                .as_ref()
                .map(|u| u.machine.clone())
                .unwrap_or_else(|| format!("legacy:{}", w.id));
        hosts.entry(id).or_default().push(w);
    }
    let mut output = Vec::new();
    for group in hosts.values() {
        let mut samples = BTreeMap::<u64, Minute>::new();
        let mut last_seen = 0;
        let mut names = Vec::new();
        for w in group {
            last_seen = last_seen.max(w.last_seen_ms);
            names.push(&w.id);
            for r in read_lines::<Minute>(&minute_path(state, &w.id))? {
                if r.t_ms > now || now - r.t_ms >= 24 * HOUR_MS {
                    continue;
                }
                // Multiple workers can see the same machine. Use the latest
                // observation, never sum host utilization twice.
                let key = r.t_ms / 60_000;
                if let Some(old) = samples.get_mut(&key) {
                    let demand = old.backfill || r.backfill;
                    if r.t_ms > old.t_ms {
                        *old = r;
                    }
                    old.backfill = demand;
                } else {
                    samples.insert(key, r);
                }
            }
        }
        let samples: Vec<_> = samples.into_values().collect();
        let alarms = limits.alarms(&samples, now, last_seen);
        let samples = json!(samples);
        let average = day_average(&samples);
        output.push(
            json!({"workers":names,"last_seen_ms":last_seen,"samples":samples, "alarms":alarms,
                   "average_24h":average}),
        );
    }
    Ok(
        json!({"schema":"farmd/machines/v1","now_ms":now,"sample_secs":60,"thresholds":limits,"machines":output}),
    )
}

/// One machine of the summary. Workers that report the same machine share a
/// line, so its CPUs are not counted twice.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct MachineLine {
    pub(crate) workers: Vec<String>,
    /// `has room`, `full`, `blocked` or `silent`.
    #[serde(default)]
    pub(crate) verdict: String,
    #[serde(default)]
    pub(crate) why: String,
    pub(crate) last_seen_ms: u64,
    pub(crate) jobs_running: u64,
    pub(crate) offered_millicores: u64,
    pub(crate) granted_millicores: u64,
    pub(crate) free_millicores: u64,
    /// Queued jobs that this machine could run when it is free.
    pub(crate) jobs_waiting: u64,
    pub(crate) profiles: Vec<String>,
    pub(crate) paused: bool,
    pub(crate) pause_notes: Vec<String>,
    /// The desktop owner's limits, when they are what holds work back.
    pub(crate) budget_reasons: Vec<String>,
    /// Whole-machine measurement, unless it is missing or old.
    pub(crate) measured: Option<crate::MachineUse>,
}

/// No sign of life for this long: nothing else about the machine is known.
const SILENT_MS: u64 = 120_000;
/// A measurement older than this is not the present any more.
const OLD_MS: u64 = 120_000;
/// Less idle CPU than this is a full machine, whatever it still offers.
const FULL_IDLE_PERCENT: u8 = 15;

/// What to think of one machine, and why. Pure: the caller gathers.
fn verdict(m: &MachineLine, now: u64) -> (&'static str, String) {
    let silent = now.saturating_sub(m.last_seen_ms);
    if silent > SILENT_MS {
        return (
            "silent",
            format!("no sign of life for {} min", silent / 60_000),
        );
    }
    let cpus = |milli: u64| (milli + 500) / 1000;
    let busy = m
        .measured
        .as_ref()
        .map(|u| u.foreground.saturating_add(u.background).min(100));
    let idle = busy.map(|b| 100 - b);
    if m.paused {
        let mut why = vec![if m.pause_notes.is_empty() {
            "paused by a pause file or by its owner".to_string()
        } else {
            format!("paused: {}", m.pause_notes.join("; "))
        }];
        if !m.budget_reasons.is_empty() {
            // Shown beside a pause file, this is easily taken for the cause.
            why.push(format!("desktop mode: {}", m.budget_reasons.join(", ")));
        }
        why.extend(idle.map(|i| format!("{i}% of the CPU is idle")));
        return ("blocked", why.join("; "));
    }
    if !m.profiles.is_empty() && m.profiles.iter().all(|p| p.contains("probe")) {
        return (
            "blocked",
            format!(
                "its settings accept only test jobs ({})",
                m.profiles.join(", ")
            ),
        );
    }
    let mut also = Vec::new();
    if let Some(host) = m.measured.as_ref().and_then(|u| u.host.as_ref()) {
        if cpus(m.offered_millicores) > u64::from(host.threads) {
            also.push(format!(
                "offers {} CPUs but has {} threads",
                cpus(m.offered_millicores),
                host.threads
            ));
        }
        let p = &host.pressure;
        for (name, value) in [("memory", p.memory), ("disk", p.io)] {
            if let Some(v) = value.filter(|v| *v >= 20) {
                also.push(format!("work waits for {name} {v}% of the time"));
            }
        }
    }
    if let Some(farm) = m.measured.as_ref().and_then(|u| u.farm.as_ref()) {
        if m.granted_millicores >= 2000 && farm.cpu_millicores * 10 < m.granted_millicores * 7 {
            also.push(format!(
                "the farm uses only {} of its {} granted CPUs",
                cpus(farm.cpu_millicores),
                cpus(m.granted_millicores)
            ));
        }
    }
    let with = |first: String| {
        let mut all = vec![first];
        all.extend(also);
        all.join("; ")
    };
    match (busy, idle) {
        (Some(b), Some(i)) if i <= FULL_IDLE_PERCENT => {
            return ("full", with(format!("CPU {b}% busy")));
        }
        _ => {}
    }
    let idle = idle.map_or(String::new(), |i| format!(", {i}% of the CPU is idle"));
    if m.free_millicores < 1000 {
        // Idle CPU here is what the offer or the size of the jobs leaves.
        return (
            "full",
            with(format!("no offered CPU or job place is free{idle}")),
        );
    }
    let wait = if m.jobs_waiting == 0 {
        "no waiting job is of a kind it takes".to_string()
    } else {
        format!("{} waiting jobs could run here", m.jobs_waiting)
    };
    (
        "has room",
        with(format!(
            "{} of {} offered CPUs free{idle}; {wait}",
            cpus(m.free_millicores),
            cpus(m.offered_millicores)
        )),
    )
}

/// One line per machine with a verdict: the page to look at every hour.
pub(crate) fn summary(
    jobs: &[crate::Record],
    workers: &[WorkerRecord],
    now: u64,
    fits: impl Fn(&WorkerRecord, &Job) -> bool,
) -> Value {
    let mut hosts: BTreeMap<String, Vec<&WorkerRecord>> = BTreeMap::new();
    for w in workers {
        let id = match &w.ad.utilization {
            Some(u) => u.machine.clone(),
            None => format!("unknown:{}", w.id),
        };
        hosts.entry(id).or_default().push(w);
    }
    let mut lines: Vec<MachineLine> = hosts
        .into_values()
        .map(|all| line(&all, jobs, now, &fits))
        .collect();
    // What needs attention first, then by name.
    let rank = |v: &str| match v {
        "blocked" => 0,
        "silent" => 1,
        "has room" => 2,
        _ => 3,
    };
    lines.sort_by(|a, b| (rank(&a.verdict), &a.workers).cmp(&(rank(&b.verdict), &b.workers)));
    let queued = jobs.iter().filter(|j| j.state == "queued").count();
    let held = jobs.iter().filter(|j| j.state == "waiting").count();
    json!({"schema": "farmd/fleet-summary/v1", "now_ms": now, "jobs_queued": queued, "jobs_held": held,
           "machines": lines})
}

fn line(
    all: &[&WorkerRecord],
    jobs: &[crate::Record],
    now: u64,
    fits: &impl Fn(&WorkerRecord, &Job) -> bool,
) -> MachineLine {
    let age = |w: &WorkerRecord| now.saturating_sub(w.last_seen_ms);
    // A worker that is gone offers nothing beside one that is there.
    let mut here: Vec<&WorkerRecord> = all
        .iter()
        .copied()
        .filter(|w| age(w) <= SILENT_MS)
        .collect();
    if here.is_empty() {
        here = all.to_vec();
    }
    let open: Vec<&WorkerRecord> = here.iter().copied().filter(|w| !w.ad.vetoed).collect();
    let set = |texts: Vec<String>| -> Vec<String> {
        texts
            .into_iter()
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect()
    };
    let mut m = MachineLine {
        workers: set(here.iter().map(|w| w.id.clone()).collect()),
        verdict: String::new(),
        why: String::new(),
        last_seen_ms: here.iter().map(|w| w.last_seen_ms).max().unwrap_or(0),
        jobs_running: 0,
        offered_millicores: here.iter().map(|w| w.ad.millicores()).sum(),
        granted_millicores: 0,
        free_millicores: open
            .iter()
            .filter(|w| w.ad.can_claim)
            .map(|w| w.ad.free_millicores())
            .sum(),
        jobs_waiting: jobs
            .iter()
            .filter(|j| j.state == "queued" && here.iter().any(|w| fits(w, j)))
            .count() as u64,
        profiles: set(open
            .iter()
            .flat_map(|w| {
                let image = w.ad.oci_runner.is_some().then(|| "any image".to_string());
                w.ad.profiles.iter().map(|p| p.name.clone()).chain(image)
            })
            .collect()),
        paused: open.is_empty(),
        pause_notes: set(here
            .iter()
            .filter_map(|w| w.ad.pause_note.clone())
            .collect()),
        budget_reasons: set(here
            .iter()
            .filter_map(|w| w.ad.budget_reason.clone())
            .filter(|r| r != "desktop-idle")
            .collect()),
        measured: here
            .iter()
            .filter_map(|w| w.ad.utilization.as_ref())
            .max_by_key(|u| u.at_ms)
            // The worker's clock may be off, so its own age is added to
            // the time since we heard from it, never compared alone.
            .filter(|u| now.abs_diff(u.at_ms) <= OLD_MS)
            .cloned(),
    };
    for j in jobs.iter().filter(|j| j.state == "running") {
        if j.attempts
            .last()
            .is_some_and(|a| here.iter().any(|w| w.id == a.worker))
        {
            m.jobs_running += 1;
            m.granted_millicores += j.spec.resources.millicores();
        }
    }
    let (v, why) = verdict(&m, now);
    (m.verdict, m.why) = (v.to_string(), why);
    m
}

/// The summary as a table for a terminal.
pub(crate) fn summary_text(v: &Value) -> Result<String, String> {
    let lines: Vec<MachineLine> =
        serde_json::from_value(v["machines"].clone()).map_err(|e| format!("bad-summary: {e}"))?;
    let gb = |b: u64| format!("{} GB", b >> 30);
    let dash = || "-".to_string();
    let pct = |p: Option<u8>| p.map_or_else(dash, |p| format!("{p}%"));
    let cpus = |m: u64| ((m + 500) / 1000).to_string();
    let mut rows = vec![[
        "machine",
        "verdict",
        "CPU",
        "offered",
        "granted",
        "used",
        "jobs",
        "queue",
        "wait cpu/mem/disk",
        "throttled",
        "processes",
        "free mem",
        "free disk",
        "gpu",
    ]
    .map(String::from)
    .to_vec()];
    for m in &lines {
        let u = m.measured.as_ref();
        let host = u.and_then(|u| u.host.as_ref());
        let farm = u.and_then(|u| u.farm.as_ref());
        rows.push(vec![
            m.workers.join("+"),
            m.verdict.clone(),
            pct(u.map(|u| u.foreground.saturating_add(u.background).min(100))),
            cpus(m.offered_millicores),
            cpus(m.granted_millicores),
            farm.map_or_else(dash, |f| cpus(f.cpu_millicores)),
            m.jobs_running.to_string(),
            host.map_or_else(dash, |h| format!("{}/{}", h.run_queue, h.threads)),
            host.map_or_else(dash, |h| {
                let p = &h.pressure;
                [p.cpu, p.memory, p.io].map(pct).join(" ")
            }),
            farm.map_or_else(dash, |f| {
                format!(
                    "{:.1} s/s",
                    f.throttled_ms as f64 / f.sample_ms.max(1) as f64
                )
            }),
            farm.map_or_else(dash, |f| f.processes.to_string()),
            host.map_or_else(dash, |h| gb(h.memory_free_bytes)),
            host.map_or_else(dash, |h| gb(h.disk_free_bytes)),
            pct(u.and_then(|u| u.gpu)),
        ]);
    }
    let width = |c: usize| rows.iter().map(|r| r[c].chars().count()).max().unwrap_or(0);
    let widths: Vec<usize> = (0..rows[0].len()).map(width).collect();
    let mut out = String::new();
    for r in &rows {
        let cells: Vec<String> = r
            .iter()
            .zip(&widths)
            .map(|(c, w)| format!("{c:<w$}"))
            .collect();
        out.push_str(cells.join("  ").trim_end());
        out.push('\n');
    }
    out.push('\n');
    for m in &lines {
        out.push_str(&format!(
            "{}: {}: {}",
            m.workers.join("+"),
            m.verdict,
            m.why
        ));
        if m.measured.is_none() {
            out.push_str("; no recent measurements (worker older than 0.67.0, or just started)");
        }
        out.push('\n');
    }
    out.push_str(&format!("{} jobs wait in the farm.\n", v["jobs_queued"]));
    if let Some(held) = v["jobs_held"].as_u64().filter(|n| *n > 0) {
        out.push_str(&format!(
            "{held} more jobs are held back by request or wait for another job.\n"
        ));
    }
    let names = |key: &str| -> Vec<&str> {
        v[key]
            .as_array()
            .map_or_else(Vec::new, |a| a.iter().filter_map(Value::as_str).collect())
    };
    let again = names("registers_again");
    let mut new = names("waiting_for_approval");
    new.retain(|id| !again.contains(id));
    if !new.is_empty() {
        out.push_str(&format!(
            "NEW COMPUTERS wait for approval and get nothing until then: {}. Approve one on the farm server: farmd adv token approve --state DIR --id ID\n",
            new.join(", ")
        ));
    }
    if !again.is_empty() {
        out.push_str(&format!(
            "REGISTERS AGAIN and waits for approval: {}. The computer registered before works on; approving replaces its key. Refuse on the farm server: farmd adv token revoke --state DIR --id ID --waiting\n",
            again.join(", ")
        ));
    }
    Ok(out)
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
    jobs: &[crate::Record],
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
    jobs: &[crate::Record],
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

    fn job(
        id: &str,
        state: &str,
        profile: &str,
        category: Option<&str>,
        ended_ago_ms: u64,
    ) -> crate::Record {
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
    fn alarms_require_fresh_continuous_demand_and_strict_percentages() {
        let t = Thresholds::default();
        let mut rows: Vec<_> = (0..30)
            .rev()
            .map(|i| Minute {
                t_ms: NOW - i * 60_000,
                foreground: 9,
                background: 75,
                memory: None,
                disk: None,
                gpu: None,
                backfill: true,
            })
            .collect();
        let alarms = |s: &[Minute]| t.alarms(s, NOW, NOW);
        assert_eq!(
            alarms(&rows),
            json!({"silent":false,"backfill_idle":true,"low_foreground":true})
        );
        assert_eq!(alarms(&rows[1..])["low_foreground"], false);
        assert_eq!(alarms(&rows[15..])["backfill_idle"], true);
        assert_eq!(alarms(&rows[16..])["backfill_idle"], false);
        assert_eq!(alarms(&rows[..28])["backfill_idle"], false);
        rows[20].backfill = false;
        assert_eq!(alarms(&rows)["backfill_idle"], false);
        rows[20].backfill = true;
        rows[20].foreground = 10;
        assert_eq!(
            alarms(&rows),
            json!({"silent":false,"backfill_idle":false,"low_foreground":false})
        );
        rows.remove(20);
        assert_eq!(alarms(&rows)["backfill_idle"], false);
        assert_eq!(t.alarms(&[], NOW, NOW - 599_999)["silent"], false);
        assert_eq!(t.alarms(&[], NOW, NOW - 600_000)["silent"], true);
        let state = state_dir("alarm-limits");
        std::fs::create_dir_all(state.join("fleet")).unwrap();
        let path = state.join("fleet/thresholds.json");
        std::fs::write(&path, r#"{"idle_minutes":2,"foreground_percent":8}"#).unwrap();
        let custom = Thresholds::load(&state).unwrap();
        assert_eq!(custom.alarms(&rows, NOW, NOW)["backfill_idle"], true);
        std::fs::write(&path, r#"{"idle_minutes":0}"#).unwrap();
        assert!(Thresholds::load(&state).is_err());
        std::fs::remove_dir_all(state).unwrap();
    }

    #[test]
    fn summary_gives_each_machine_one_line_and_the_real_cause() {
        let use_ = |machine: &str, busy: u8, farm_milli: u64| -> crate::MachineUse {
            serde_json::from_value(json!({
                "machine": machine.repeat(64), "at_ms": NOW - 5_000, "foreground": busy,
                "background": 0, "memory": 50, "disk": 40, "gpu": null,
                "host": {"threads": 64, "run_queue": 90, "processes": 5000,
                         "memory_free_bytes": 9u64 << 30, "disk_free_bytes": 100u64 << 30,
                         "pressure": {"cpu": 60, "memory": 0, "io": 30}},
                "farm": {"sample_ms": 15_000, "cpu_millicores": farm_milli,
                         "throttled_ms": 30_000, "processes": 700,
                         "pressure": {"cpu": 80, "memory": 0, "io": 0}},
            }))
            .unwrap()
        };
        let named = |w: &mut WorkerRecord, p: &str| {
            w.ad.profiles =
                serde_json::from_value(json!([{"name": p, "classes": ["ci"]}])).unwrap();
        };
        let mut a = worker("big-a", None, NOW - 1000);
        a.ad.cpus = 104;
        a.ad.free_cpus = 100;
        a.ad.utilization = Some(use_("a", 99, 300));
        named(&mut a, "play");
        let mut b = worker("big-b", None, NOW - 2000);
        b.ad.utilization = Some(use_("a", 10, 0));
        b.ad.utilization.as_mut().unwrap().at_ms -= 15_000;
        let mut paused = worker("desk", None, NOW);
        paused.ad.vetoed = true;
        paused.ad.can_claim = false;
        paused.ad.pause_note = Some("training until 5 PM".into());
        paused.ad.budget_reason = Some("desktop-active".into());
        let mut probe = worker("guest", None, NOW);
        named(&mut probe, "gpu-probe");
        let mut old = worker("old", None, NOW);
        named(&mut old, "play");
        let gone = worker("gone", None, NOW - 600_000);
        // `job` grants two CPUs on its worker; four such make eight.
        let mut jobs: Vec<crate::Record> = (0..4)
            .map(|i| job(&format!("job-00000{i}"), "running", "play", None, 0))
            .collect();
        for j in &mut jobs {
            j.attempts[0].worker = "big-a".into();
        }
        jobs.push(job("job-000009", "queued", "play", None, 0));
        let v = summary(&jobs, &[a, b, paused, probe, old, gone], NOW, |w, _| {
            w.id == "old"
        });
        let find = |id: &str| -> MachineLine {
            v["machines"]
                .as_array()
                .unwrap()
                .iter()
                .map(|m| serde_json::from_value::<MachineLine>(m.clone()).unwrap())
                .find(|m| m.workers.iter().any(|w| w == id))
                .unwrap()
        };
        assert_eq!(v["machines"].as_array().unwrap().len(), 5);
        let big = find("big-a");
        assert_eq!(big.workers, ["big-a", "big-b"]);
        // The newer of the two measurements, once.
        assert_eq!(
            (big.verdict.as_str(), big.why.as_str()),
            (
                "full",
                "CPU 99% busy; offers 112 CPUs but has 64 threads; work waits for disk 30% of \
                 the time; the farm uses only 0 of its 8 granted CPUs"
            )
        );
        let desk = find("desk");
        assert_eq!(desk.verdict, "blocked");
        assert_eq!(
            desk.why,
            "paused: training until 5 PM; desktop mode: desktop-active"
        );
        assert_eq!(find("guest").verdict, "blocked");
        assert_eq!(find("gone").why, "no sign of life for 10 min");
        let old = find("old");
        assert_eq!(
            (old.verdict.as_str(), old.why.as_str()),
            (
                "has room",
                "8 of 8 offered CPUs free; 1 waiting jobs could run here"
            )
        );
        let text = summary_text(&v).unwrap();
        assert!(text.contains("60% 0% 30%"), "{text}");
        assert!(text.contains("2.0 s/s"), "{text}");
        assert!(text.contains("old: has room: "), "{text}");
        assert_eq!(text.matches("no recent measurements").count(), 4, "{text}");
    }

    #[test]
    fn machine_history_deduplicates_workers_and_drops_old_samples() {
        let state = state_dir("minutes");
        let mut a = worker("one", None, NOW);
        a.ad.utilization = Some(crate::MachineUse {
            machine: "a".repeat(64),
            at_ms: NOW,
            foreground: 21,
            background: 52,
            memory: Some(42),
            disk: Some(80),
            gpu: None,
            host: None,
            farm: None,
        });
        let mut b = a.clone();
        b.id = "two".into();
        record_minute(&state, &a, NOW - 25 * HOUR_MS, false).unwrap();
        record_minute(&state, &a, NOW, true).unwrap();
        record_minute(&state, &b, NOW + 1, false).unwrap();
        let view = machines(&state, &[a, b], NOW + 2).unwrap();
        let hosts = view["machines"].as_array().unwrap();
        assert_eq!(hosts.len(), 1);
        assert_eq!(hosts[0]["workers"], json!(["one", "two"]));
        let readings = hosts[0]["samples"].as_array().unwrap();
        assert_eq!(readings.len(), 1);
        assert_eq!(readings[0]["foreground"], 21);
        assert_eq!(readings[0]["background"], 52);
        assert_eq!(readings[0]["backfill"], true);
        assert!(readings[0]["gpu"].is_null());
        std::fs::remove_dir_all(state).unwrap();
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
        archive(&state, &[&*jobs[0], &*jobs[1]]).unwrap();
        archive(&state, &[&*jobs[1]]).unwrap();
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
        // Legacy "selfplay" category collapses into canonical "self-play".
        assert_eq!(
            effective_category(Some("selfplay"), "probe", "backfill"),
            "self-play"
        );
        assert_eq!(
            effective_category(Some("SelfPlay"), "probe", "backfill"),
            "self-play"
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

        // Failed CUDA probe excludes worker from healthy gpu_workers while exposing cuda_probe_status.
        let mut gpu_bad = worker("gpu-box", Some(40), NOW);
        gpu_bad.ad.gpu_memory_bytes = Some(16u64 << 30);
        gpu_bad.ad.cuda_probe_status = Some("failed".into());
        let now_bad = now_view(&[], &[gpu_bad], NOW, |_| true);
        assert_eq!(now_bad["load"]["gpu_workers"], 0);
        assert_eq!(now_bad["workers"][0]["cuda_probe_status"], "failed");
        std::fs::remove_dir_all(state).unwrap();
    }

    #[test]
    fn now_view_exposes_hardware_utilization_peers_oci_and_active_jobs() {
        let mut a = worker("fedora-fg", Some(82), NOW);
        a.ad.gpu_model = Some("NVIDIA GeForce RTX 5090".into());
        a.ad.free_gpu_memory_bytes = Some(16u64 << 30);
        a.ad.disk_bytes = 500u64 << 30;
        a.ad.free_disk_bytes = 320u64 << 30;
        a.ad.pause_note = None;
        a.ad.data_tier = Some("internal".into());
        a.ad.oci_runner = Some(crate::OciRunnerAd {
            runtime: "podman-oci".into(),
            classes: vec!["ci".into(), "batch".into()],
            placements: vec!["foreground".into(), "background".into()],
            networks: vec!["none".into(), "egress".into()],
            limits: "cgroup".into(),
            allowed_image_prefixes: vec!["ghcr.io/example/".into()],
            allowed_digests: vec![],
            allow_gpu: true,
            cache_pools: BTreeMap::from([("cargo-registry".into(), "ro".into())]),
            cache_write_submitters: BTreeMap::new(),
            cache_max_writers: BTreeMap::new(),
            egress_submitters: vec!["ci-bot".into()],
            runtime_digests: BTreeMap::new(),
        });
        let shared_machine = "f".repeat(64);
        a.ad.utilization = Some(crate::MachineUse {
            machine: shared_machine.clone(),
            at_ms: NOW - 3_000,
            foreground: 34,
            background: 41,
            memory: Some(62),
            disk: Some(48),
            gpu: Some(71),
            host: Some(crate::HostLoad {
                threads: 32,
                run_queue: 6,
                processes: 940,
                memory_free_bytes: 24u64 << 30,
                disk_free_bytes: 800u64 << 30,
                pressure: crate::Pressure {
                    cpu: Some(4),
                    memory: Some(1),
                    io: Some(12),
                },
                memory_total_bytes: Some(64u64 << 30),
                disk_total_bytes: Some(1500u64 << 30),
                cpu_model: Some("AMD Ryzen 9 7950X 16-Core Processor".into()),
            }),
            farm: Some(crate::FarmLoad {
                sample_ms: 15_000,
                cpu_millicores: 12_400,
                throttled_ms: 750,
                processes: 48,
                pressure: crate::Pressure {
                    cpu: Some(8),
                    memory: Some(0),
                    io: Some(3),
                },
            }),
        });
        let mut b = worker("fedora-bg", None, NOW - 1_000);
        b.ad.vetoed = true;
        b.ad.can_claim = false;
        b.ad.pause_note = Some("manual pause for demo".into());
        b.ad.utilization = a.ad.utilization.clone();

        let mut running_job = job("job-run-1", "running", "podman-oci", Some("training"), 0);
        running_job.attempts[0].worker = "fedora-fg".into();
        let v = now_view(&[running_job], &[a, b], NOW, |_| true);
        let rows = v["workers"].as_array().unwrap();
        let fg = rows.iter().find(|r| r["id"] == "fedora-fg").unwrap();
        let bg = rows.iter().find(|r| r["id"] == "fedora-bg").unwrap();

        assert_eq!(fg["machine_id"], "ffffffffffff");
        assert_eq!(fg["peers_on_machine"], json!(["fedora-bg"]));
        assert_eq!(bg["peers_on_machine"], json!(["fedora-fg"]));
        assert_eq!(fg["gpu_model"], "NVIDIA GeForce RTX 5090");
        assert_eq!(
            fg["utilization"]["host"]["cpu_model"],
            "AMD Ryzen 9 7950X 16-Core Processor"
        );
        assert_eq!(
            fg["utilization"]["host"]["memory_total_bytes"],
            json!(64u64 << 30)
        );
        assert_eq!(
            fg["oci_capabilities"]["networks"],
            json!(["none", "egress"])
        );
        assert_eq!(
            fg["oci_capabilities"]["cache_pools"]["cargo-registry"],
            "ro"
        );
        assert!(fg["oci_capabilities"].get("egress_submitters").is_none());
        assert_eq!(fg["active_jobs"].as_array().unwrap().len(), 1);
        assert_eq!(fg["active_jobs"][0]["id"], "job-run-1");
        assert_eq!(bg["pause_note"], "manual pause for demo");
    }
}
