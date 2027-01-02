//! Terminal accounting kept outside the strict, legacy job wire record.

use crate::{atomic_write, Attempt, Job, Resources};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub(crate) const OWNER_PAUSE_REQUEUED: &str = "owner-pause-requeued:";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum ExitCause {
    Success,
    CgroupOom,
    GpuOom,
    Timeout,
    Preempted,
    OwnerPauseRequeued,
    Cancelled,
    Error,
    Unknown,
}

impl ExitCause {
    fn memory_loss(self) -> bool {
        matches!(self, Self::CgroupOom | Self::GpuOom)
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Measurements {
    pub(crate) peak_cpu_millicores: Option<u64>,
    pub(crate) requested_vram_bytes: Option<u64>,
    pub(crate) peak_vram_bytes: Option<u64>,
    pub(crate) vram_source: Option<VramSource>,
    pub(crate) memory_failure: Option<ExitCause>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) interrupted_peaks: Option<crate::Peaks>,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum VramSource {
    FrameworkAllocator,
    ProcessSample,
}

impl Measurements {
    pub(crate) fn valid(&self) -> bool {
        self.peak_cpu_millicores.is_none_or(|v| v <= 1 << 30)
            && self.requested_vram_bytes.is_none_or(|v| v <= 1 << 55)
            && self.peak_vram_bytes.is_none_or(|v| v <= 1 << 55)
            && self.peak_vram_bytes.is_some() == self.vram_source.is_some()
            && self.memory_failure.is_none_or(ExitCause::memory_loss)
            && self
                .interrupted_peaks
                .as_ref()
                .is_none_or(crate::Peaks::valid)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct AttemptReceipt {
    generation: u64,
    worker: String,
    outcome: String,
    cause: ExitCause,
    finished_ms: Option<u64>,
    wall_ms: Option<u64>,
    run_ms: Option<u64>,
    peak_memory_bytes: Option<u64>,
    cpu_usec: Option<u64>,
    measurements: Measurements,
}

impl AttemptReceipt {
    fn from_attempt(a: &Attempt, finished_ms: Option<u64>, measurements: Measurements) -> Self {
        let cause = classify(
            a.outcome.as_deref(),
            a.reason.as_deref(),
            measurements.memory_failure,
        );
        Self {
            generation: a.generation,
            worker: a.worker.clone(),
            outcome: a.outcome.clone().unwrap_or_default(),
            cause,
            finished_ms,
            wall_ms: finished_ms.map(|end| end.saturating_sub(a.started_ms)),
            run_ms: a.timings.as_ref().and_then(|t| t.run_ms),
            peak_memory_bytes: a
                .peaks
                .as_ref()
                .or(measurements.interrupted_peaks.as_ref())
                .and_then(|p| p.memory_bytes),
            cpu_usec: a
                .peaks
                .as_ref()
                .or(measurements.interrupted_peaks.as_ref())
                .and_then(|p| p.cpu_usec),
            measurements,
        }
    }
}

fn classify(outcome: Option<&str>, reason: Option<&str>, memory: Option<ExitCause>) -> ExitCause {
    let reason = reason.unwrap_or_default();
    match outcome {
        Some("succeeded") => ExitCause::Success,
        Some("evicted") if reason.starts_with(OWNER_PAUSE_REQUEUED) => {
            ExitCause::OwnerPauseRequeued
        }
        Some("evicted") => ExitCause::Preempted,
        Some("cancelled" | "aborted") => ExitCause::Cancelled,
        Some("lease_expired") if reason.starts_with("attempt wall time past timeout+grace") => {
            ExitCause::Timeout
        }
        Some("failed" | "could_not_run") => {
            if let Some(cause) = memory {
                cause
            } else if reason.starts_with("timeout:")
                || (reason.starts_with("limits=wall-timeout-only (")
                    && reason.contains("): timeout:"))
            {
                ExitCause::Timeout
            } else if reason.starts_with("out of memory, ") {
                ExitCause::CgroupOom
            } else if reason.contains("cgroup")
                && reason
                    .split("; ")
                    .filter_map(|part| part.strip_prefix("oom_kill "))
                    .any(|count| count.parse::<u64>().is_ok_and(|n| n > 0))
            {
                ExitCause::CgroupOom
            } else {
                ExitCause::Error
            }
        }
        _ => ExitCause::Unknown,
    }
}

#[derive(Default, Serialize, Deserialize)]
struct Stored {
    terminal_ms: Option<u64>,
    attempts: BTreeMap<u64, AttemptReceipt>,
}

fn path(state: &Path, job: &Job) -> PathBuf {
    state.join("accounting").join(format!("{}.json", job.id))
}

fn load(state: &Path, job: &Job) -> Result<Stored, String> {
    match std::fs::read(path(state, job)) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map_err(|e| format!("corrupt-accounting: {}: {e}", job.id)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Stored::default()),
        Err(e) => Err(format!("read-accounting: {}: {e}", job.id)),
    }
}

pub(crate) fn record(
    state: &Path,
    job: &Job,
    attempt_finished: bool,
    measured: Option<Measurements>,
) -> Result<(), String> {
    let last = job.attempts.last().filter(|a| {
        attempt_finished
            && a.outcome
                .as_deref()
                .is_some_and(|s| s != "refused" && s != "given_back")
    });
    if !job.terminal() && last.is_none() {
        return Ok(());
    }
    let mut stored = load(state, job)?;
    if job.terminal() {
        stored.terminal_ms = Some(job.updated_ms);
    }
    if let Some(a) = last {
        stored.attempts.retain(|generation, entry| {
            job.attempts.iter().any(|a| &a.generation == generation)
                || (entry.cause == ExitCause::OwnerPauseRequeued && *generation < a.generation)
        });
        stored.attempts.insert(
            a.generation,
            AttemptReceipt::from_attempt(a, Some(job.updated_ms), measured.unwrap_or_default()),
        );
    }
    let bytes = serde_json::to_vec(&stored).map_err(|e| e.to_string())?;
    atomic_write(&path(state, job), &bytes)
}

pub(crate) fn remove(state: &Path, job: &Job) {
    let _ = std::fs::remove_file(path(state, job));
    let _ = std::fs::remove_file(pause_clock_path(state, &job.id));
}

#[derive(Default, Deserialize, Serialize)]
struct PauseClock {
    generation: u64,
    accumulated_ms: u64,
    since_ms: Option<u64>,
}

fn pause_clock_path(state: &Path, id: &str) -> PathBuf {
    state.join("pause-clocks").join(format!("{id}.json"))
}

fn pause_clock(state: &Path, id: &str, generation: u64) -> Result<PauseClock, String> {
    let path = pause_clock_path(state, id);
    let clock: PauseClock = match std::fs::read(&path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map_err(|err| format!("corrupt pause clock for {id}: {err}"))?,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => PauseClock::default(),
        Err(err) => return Err(format!("read pause clock for {id}: {err}")),
    };
    if clock.generation == generation {
        Ok(clock)
    } else {
        Ok(PauseClock {
            generation,
            ..PauseClock::default()
        })
    }
}

pub(crate) fn observe_pause(
    state: &Path,
    id: &str,
    generation: u64,
    now: u64,
    paused: bool,
) -> Result<(), String> {
    let mut clock = pause_clock(state, id, generation)?;
    match (clock.since_ms, paused) {
        (None, true) => clock.since_ms = Some(now),
        (Some(since), false) => {
            clock.since_ms = None;
            clock.accumulated_ms = clock
                .accumulated_ms
                .saturating_add(now.saturating_sub(since));
        }
        _ => return Ok(()),
    }
    atomic_write(
        &pause_clock_path(state, id),
        &serde_json::to_vec(&clock).map_err(|err| err.to_string())?,
    )
}

pub(crate) fn excluded_pause_ms(state: &Path, id: &str, generation: u64, now: u64) -> u64 {
    const MAX_EXTENSION_MS: u64 = 4 * 60 * 60 * 1000;
    pause_clock(state, id, generation).map_or(0, |clock| {
        clock
            .accumulated_ms
            .saturating_add(clock.since_ms.map_or(0, |since| now.saturating_sub(since)))
            .min(MAX_EXTENSION_MS)
    })
}

#[derive(Serialize)]
struct JobReceipt<'a> {
    id: &'a str,
    profile: &'a str,
    class: &'a str,
    category: Option<&'a str>,
    cause: ExitCause,
    terminal_ms: Option<u64>,
    requested: &'a Resources,
    requested_wall_ms: u64,
    attempts: Vec<AttemptReceipt>,
}

fn receipt<'a>(state: &Path, job: &'a Job) -> Result<JobReceipt<'a>, String> {
    let mut stored = load(state, job)?;
    let last = job.attempts.last();
    // A sidecar is written before the job record. Hide a measurement if
    // the canonical record has yet to commit the attempt's terminal state.
    stored.attempts.retain(|&generation, entry| {
        job.attempts
            .iter()
            .find(|a| generation == a.generation)
            .map_or_else(
                || {
                    entry.cause == ExitCause::OwnerPauseRequeued
                        && last.is_some_and(|a| generation < a.generation)
                },
                |a| a.outcome.as_deref() == Some(entry.outcome.as_str()),
            )
    });
    for a in &job.attempts {
        if a.outcome
            .as_deref()
            .is_some_and(|s| s != "refused" && s != "given_back")
        {
            stored.attempts.entry(a.generation).or_insert_with(|| {
                let end = (job.terminal() && Some(a.generation) == last.map(|x| x.generation))
                    .then_some(job.updated_ms);
                AttemptReceipt::from_attempt(a, end, Measurements::default())
            });
        }
    }
    let cause = if job.terminal() {
        if matches!(job.state.as_str(), "cancelled" | "aborted") {
            ExitCause::Cancelled
        } else {
            last.and_then(|a| stored.attempts.get(&a.generation))
                .map_or_else(
                    || classify(Some(&job.state), job.result_reason.as_deref(), None),
                    |a| a.cause,
                )
        }
    } else {
        ExitCause::Unknown
    };
    Ok(JobReceipt {
        id: &job.id,
        profile: &job.spec.profile,
        class: &job.spec.class,
        category: job.spec.category.as_deref(),
        cause,
        terminal_ms: job
            .terminal()
            .then_some(stored.terminal_ms.unwrap_or(job.updated_ms)),
        requested: &job.spec.resources,
        requested_wall_ms: job.spec.timeout_secs.saturating_mul(1000),
        attempts: stored.attempts.into_values().collect(),
    })
}

/// What one finished job cost, over all its attempts.
#[derive(Default)]
pub(crate) struct Usage {
    pub(crate) finished_ms: Option<u64>,
    /// `None` when no attempt has a recorded end.
    pub(crate) run_ms: Option<u64>,
    /// `None` unless every attempt was measured.
    pub(crate) cpu_usec: Option<u64>,
}

pub(crate) fn usage(state: &Path, job: &Job) -> Result<Usage, String> {
    let r = receipt(state, job)?;
    let timed: Vec<u64> = r.attempts.iter().filter_map(|a| a.wall_ms).collect();
    Ok(Usage {
        finished_ms: r.terminal_ms,
        run_ms: (!timed.is_empty()).then(|| timed.iter().sum()),
        cpu_usec: if r.attempts.is_empty() {
            None
        } else {
            r.attempts.iter().map(|a| a.cpu_usec).sum()
        },
    })
}

#[derive(Default)]
struct Loss {
    jobs: u64,
    jobs_memory_loss: u64,
    jobs_known_cause: u64,
    attempts: u64,
    attempts_with_cpu: u64,
    attempts_without_timestamp: u64,
    memory_attempts: u64,
    memory_attempts_with_cpu: u64,
    cpu_usec: u64,
    memory_cpu_usec: u64,
    owner_pause_attempts: u64,
    owner_pause_cpu_usec: u64,
}

fn percent(part: u64, total: u64) -> Option<f64> {
    if total == 0 {
        return None;
    }
    Some(part as f64 * 100.0 / total as f64)
}

pub(crate) fn query(
    state: &Path,
    jobs: &[crate::Record],
    now: u64,
    hours: u64,
    job_id: Option<&str>,
) -> Result<serde_json::Value, String> {
    if let Some(id) = job_id {
        let job = jobs.iter().find(|j| j.id == id).ok_or("no-such-job")?;
        return Ok(
            serde_json::json!({"schema": "farmd/job-accounting/v1", "job": receipt(state, job)?}),
        );
    }
    let since = now.saturating_sub(hours * 3_600_000);
    let within = |t: u64| (since..=now).contains(&t);
    let mut groups = BTreeMap::<(&str, &str), Loss>::new();
    for job in jobs.iter().filter(|j| j.updated_ms >= since) {
        let r = receipt(state, job)?;
        let terminal = r.terminal_ms.is_some_and(within);
        if !terminal && !r.attempts.iter().any(|a| a.finished_ms.is_some_and(within)) {
            continue;
        }
        let g = groups.entry((r.profile, r.class)).or_default();
        if terminal {
            g.jobs += 1;
            g.jobs_memory_loss += u64::from(r.cause.memory_loss());
            g.jobs_known_cause += u64::from(r.cause != ExitCause::Unknown);
        }
        for attempt in r.attempts {
            if attempt.finished_ms.is_none() {
                g.attempts_without_timestamp += 1;
            }
            if !attempt.finished_ms.is_some_and(within) {
                continue;
            }
            g.attempts += 1;
            let memory = attempt.cause.memory_loss();
            let owner_pause = attempt.cause == ExitCause::OwnerPauseRequeued;
            g.owner_pause_attempts += u64::from(owner_pause);
            g.memory_attempts += u64::from(memory);
            if let Some(cpu) = attempt.cpu_usec {
                g.attempts_with_cpu += 1;
                g.cpu_usec = g.cpu_usec.saturating_add(cpu);
                if memory {
                    g.memory_attempts_with_cpu += 1;
                    g.memory_cpu_usec = g.memory_cpu_usec.saturating_add(cpu);
                }
                if owner_pause {
                    g.owner_pause_cpu_usec = g.owner_pause_cpu_usec.saturating_add(cpu);
                }
            }
        }
    }
    let rows: Vec<_> = groups
        .into_iter()
        .map(|((profile, class), g)| {
            serde_json::json!({
                "profile": profile,
                "class": class,
                "terminal_jobs": g.jobs,
                "terminal_jobs_with_known_cause": g.jobs_known_cause,
                "memory_limit_jobs": g.jobs_memory_loss,
                "memory_limit_jobs_percent": percent(g.jobs_memory_loss, g.jobs),
                "finished_attempts": g.attempts,
                "attempts_without_timestamp": g.attempts_without_timestamp,
                "attempts_with_cpu": g.attempts_with_cpu,
                "memory_limit_attempts": g.memory_attempts,
                "memory_limit_attempts_with_cpu": g.memory_attempts_with_cpu,
                "measured_core_seconds": g.cpu_usec as f64 / 1_000_000.0,
                "memory_limit_core_seconds": g.memory_cpu_usec as f64 / 1_000_000.0,
                "memory_limit_measured_compute_percent": percent(g.memory_cpu_usec, g.cpu_usec),
                "owner_pause_requeued_attempts": g.owner_pause_attempts,
                "owner_pause_requeued_core_seconds": g.owner_pause_cpu_usec as f64 / 1_000_000.0,
            })
        })
        .collect();
    Ok(
        serde_json::json!({"schema": "farmd/memory-loss/v1", "hours": hours,
                         "from_ms": since, "to_ms": now, "groups": rows}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routine_usage_matches_the_strict_0631_wire_shape() {
        #[derive(Deserialize, Serialize)]
        #[serde(deny_unknown_fields)]
        struct Legacy {
            peak_cpu_millicores: Option<u64>,
            requested_vram_bytes: Option<u64>,
            peak_vram_bytes: Option<u64>,
            vram_source: Option<VramSource>,
            memory_failure: Option<ExitCause>,
        }
        let report = serde_json::to_value(Measurements {
            peak_cpu_millicores: Some(725),
            ..Measurements::default()
        })
        .unwrap();
        let legacy = serde_json::from_value::<Legacy>(report.clone()).unwrap();
        assert_eq!(serde_json::to_value(legacy).unwrap(), report);
    }

    #[test]
    fn pause_clock_accumulates_only_during_the_matching_generation() {
        let state = std::env::temp_dir().join(format!(
            "farmd-pause-clock-{}-{}",
            std::process::id(),
            crate::now_ms()
        ));
        let id = "job-pause";
        observe_pause(&state, id, 1, 100, true).unwrap();
        observe_pause(&state, id, 1, 150, true).unwrap();
        assert_eq!(excluded_pause_ms(&state, id, 1, 200), 100);
        assert_eq!(excluded_pause_ms(&state, id, 2, 200), 0);
        observe_pause(&state, id, 1, 220, false).unwrap();
        assert_eq!(excluded_pause_ms(&state, id, 1, 350), 120);
        observe_pause(&state, id, 1, 400, true).unwrap();
        assert_eq!(excluded_pause_ms(&state, id, 1, 450), 170);
        let much_later = 48 * 60 * 60 * 1000;
        assert_eq!(
            excluded_pause_ms(&state, id, 1, much_later),
            4 * 60 * 60 * 1000
        );
        observe_pause(&state, id, 1, much_later, false).unwrap();
        assert_eq!(
            excluded_pause_ms(&state, id, 1, much_later + 1),
            4 * 60 * 60 * 1000
        );
        std::fs::remove_dir_all(state).unwrap();
    }

    #[test]
    fn classifies_fenced_attempts_without_equating_a_lease_loss_to_an_oom() {
        for (outcome, reason, memory, expected) in [
            (
                "failed",
                "cgroup payload empty; oom_kill 1",
                None,
                ExitCause::CgroupOom,
            ),
            (
                "failed",
                "out of memory, booked 8 GiB: exit Some(1)",
                None,
                ExitCause::CgroupOom,
            ),
            (
                "failed",
                "cgroup payload empty; oom_kill 0",
                None,
                ExitCause::Error,
            ),
            (
                "failed",
                "limits=wall-timeout-only (description): timeout: 60s exceeded",
                None,
                ExitCause::Timeout,
            ),
            (
                "lease_expired",
                "attempt wall time past timeout+grace at 100",
                None,
                ExitCause::Timeout,
            ),
            (
                "lease_expired",
                "lease expired at 100",
                None,
                ExitCause::Unknown,
            ),
            (
                "evicted",
                "released for foreground work",
                None,
                ExitCause::Preempted,
            ),
            (
                "aborted",
                "cancelled",
                Some(ExitCause::GpuOom),
                ExitCause::Cancelled,
            ),
            (
                "succeeded",
                "exit Some(0)",
                Some(ExitCause::GpuOom),
                ExitCause::Success,
            ),
        ] {
            assert_eq!(classify(Some(outcome), Some(reason), memory), expected);
        }
    }
}
