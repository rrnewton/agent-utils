//! The one client contract every scheduler backend answers (#3008
//! job-farm-prototype; design in
//! `ai_docs/plans/2026-12-13-farmd-scheduler-trait-quarantine.md`).
//!
//! [`Scheduler`] is exactly the farmd client CLI — `submit`, `status`,
//! `queue`, `cancel`, `hold`, `release`, `reorder`, `wait`, `collect` — and nothing else. The
//! hand-rolled pull-worker farm is allowed to exist only behind it, as the
//! dumb reference backend ([`ReferenceScheduler`], a client of the
//! loopback queue server, Unix sockets where those exist), and an
//! HTCondor backend must answer the same
//! client verbs with the same records, states, and named refusals. A caller
//! (the CLI included) may not learn which backend it has from the verbs,
//! flags, or JSON it gets back; a capability only one backend has is
//! either expressed in these records or it does not ship.
//!
//! Provisioning is deliberately outside the trait: `serve`/`worker`/
//! `token`/`identity`/`doctor`/`ping`/`governor`/`unit-templates` start,
//! provision, or diagnose the reference backend (`ping` answers any role
//! and reads no job; the governor is worker-local admission, advertised
//! in the worker record, not a client verb), and `health` is diagnosis
//! beside them — uptime, storage, and freshness
//! legitimately differ by backend — where HTCondor has its own
//! daemons, IDTOKENS, and enrollment. Pretending
//! those are one interface would hide the real operational difference.
//! Worker-internal verbs (`claim`, `renew`, `report`, log and blob
//! transfer) are likewise not here: under HTCondor they are the
//! schedd/startd protocol and a file-transfer plugin, not farmd verbs.
//!
//! Responses are the JSON the CLI prints, kept as [`serde_json::Value`]
//! because the records inside (`Job`, `WorkerRecord`, explanations) are
//! already typed and validated where they are acted on, and a second typed
//! envelope per verb would be a second place for the backends to drift.
//! [`Scheduler::collect`] is the exception that acts: it writes a
//! directory, so a backend must verify every hash it writes against the
//! record (the reference does; a CAS backend streams and verifies rather
//! than buffering a large output whole — the trait takes the directory
//! precisely so it can).

use crate::cas_resolver::{estimate_transfer_weight, PeerLease, ResolutionTier};
use crate::dag::ArtifactBlobHandle;
use crate::*;
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::time::{Duration, Instant};

/// The client verbs, in CLI order. The trait below has these methods and
/// no others; a test pins the list against the CLI usage so a
/// client verb cannot appear on one side only.
pub const CLIENT_VERBS: [&str; 9] = [
    "submit", "status", "queue", "cancel", "hold", "release", "reorder", "wait", "collect",
];

/// A mutation of a queued or manually held job.
#[derive(Clone, Copy, Debug)]
pub enum QueueControl {
    /// Keep an idle job out of admission.
    Hold,
    /// Make a manually held job eligible again.
    Release,
    /// Set the job's signed queue priority.
    Reorder(i32),
}

impl QueueControl {
    pub(crate) fn verb(self) -> &'static str {
        match self {
            Self::Hold => "hold",
            Self::Release => "release",
            Self::Reorder(_) => "reorder",
        }
    }
}

/// Thresholds for queue-starvation grading (`#423 farmd-queue-starvation-health`).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct QueueHealthPolicy {
    /// Runway hours below which the queue grades `WARN` (default 4.0).
    pub warn_hours: f64,
    /// Runway hours below which the queue grades `ALERT` (default 1.0).
    pub alert_hours: f64,
    /// Fallback per-job estimated duration in seconds when estimating slot-hours (default 600).
    pub default_job_secs: u64,
    /// Worker freshness bound in milliseconds (default 60_000).
    pub stale_worker_ms: u64,
}

impl Default for QueueHealthPolicy {
    fn default() -> Self {
        Self {
            warn_hours: 4.0,
            alert_hours: 1.0,
            default_job_secs: 600,
            stale_worker_ms: 60_000,
        }
    }
}

/// Queue-starvation snapshot returned by `farmd status --queue-health`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct QueueHealth {
    /// Schema identifier (`farmd/queue-health/v1`).
    pub schema: String,
    /// Generation timestamp in epoch milliseconds.
    pub generated_ms: u64,
    /// `OK | WARN | ALERT`.
    pub grade: String,
    /// Machine-readable reason codes explaining the grade.
    pub reasons: Vec<String>,
    /// Queued jobs immediately eligible to run.
    pub queued_runnable: u64,
    /// Dependency-graph jobs waiting on unfinished parents (excluded from runway).
    pub queued_waiting: u64,
    /// Dependency-graph jobs blocked by a failed parent (excluded from runway).
    pub queued_blocked: u64,
    /// Currently running jobs.
    pub running_jobs: u64,
    /// Estimated slot-hours of runnable queued work.
    pub queued_slot_hours: f64,
    /// Estimated hours of queued runway across online claimable slots.
    pub runway_hours: f64,
    /// Fresh (non-stale) workers.
    pub online_workers: u64,
    /// Fresh workers able to claim work (`can_claim && !vetoed`).
    pub claimable_workers: u64,
    /// Total slots across online claimable workers.
    pub online_slots: u64,
    /// Busy slots across online workers.
    pub busy_slots: u64,
    /// Idle slots on online claimable workers.
    pub idle_slots: u64,
    /// Total CPU cores across online workers.
    pub online_capacity_cpus: f64,
    /// Free CPU cores across online claimable workers.
    pub free_capacity_cpus: f64,
    /// Configured `WARN` runway threshold (hours).
    pub warn_hours: f64,
    /// Configured `ALERT` runway threshold (hours).
    pub alert_hours: f64,
    /// Recommended additional slot-hours to submit to reach `warn_hours` of runway.
    pub recommended_submit_slot_hours: f64,
    /// Plain-language action for the coordinator or operator.
    pub action: String,
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

/// Evaluate queue-starvation health from any `Scheduler::queue()` JSON snapshot.
///
/// Works uniformly across HTCondor and reference backends, counting `waiting`
/// and `blocked` dependency-graph jobs separately from runnable `queued` work
/// so a queue holding only blocked work still raises `ALERT`.
pub fn evaluate_queue_health(
    queue: &Value,
    policy: &QueueHealthPolicy,
    now_ms: u64,
) -> QueueHealth {
    let mut online_workers = 0u64;
    let mut claimable_workers = 0u64;
    let mut online_slots = 0u64;
    let mut busy_slots = 0u64;
    let mut idle_slots = 0u64;
    let mut online_cpu_milli = 0u64;
    let mut free_cpu_milli = 0u64;

    if let Some(workers) = queue["workers"].as_array() {
        for w in workers {
            let last_seen = w["last_seen_ms"].as_u64().unwrap_or(0);
            let fresh = last_seen > 0 && now_ms.saturating_sub(last_seen) <= policy.stale_worker_ms;
            if !fresh {
                continue;
            }
            online_workers += 1;
            let ad = &w["ad"];
            let slots = ad["slots"].as_u64().unwrap_or(0);
            let running = ad["running"].as_u64().unwrap_or(0).min(slots);
            let vetoed = ad["vetoed"].as_bool().unwrap_or(false);
            let can_claim = ad["can_claim"].as_bool().unwrap_or(false);
            let total_milli = ad["cpu_millicores"]
                .as_u64()
                .filter(|n| *n > 0)
                .unwrap_or_else(|| ad["cpus"].as_u64().unwrap_or(0).saturating_mul(1000));
            let free_milli = ad["free_cpu_millicores"]
                .as_u64()
                .filter(|n| *n > 0 || ad["cpu_millicores"].as_u64().is_some_and(|t| t > 0))
                .unwrap_or_else(|| ad["free_cpus"].as_u64().unwrap_or(0).saturating_mul(1000));
            online_cpu_milli = online_cpu_milli.saturating_add(total_milli);
            busy_slots = busy_slots.saturating_add(running);
            if !vetoed && (can_claim || running > 0) {
                online_slots = online_slots.saturating_add(slots);
            }
            if can_claim && !vetoed {
                claimable_workers += 1;
                free_cpu_milli = free_cpu_milli.saturating_add(free_milli);
                if free_milli > 0 {
                    idle_slots = idle_slots.saturating_add(slots.saturating_sub(running));
                }
            }
        }
    }

    let mut queued_runnable = 0u64;
    let mut queued_waiting = 0u64;
    let mut queued_blocked = 0u64;
    let mut running_jobs = 0u64;
    let mut queued_slot_secs = 0.0f64;

    if let Some(jobs) = queue["jobs"].as_array() {
        for entry in jobs {
            let job = if entry.get("job").is_some() {
                &entry["job"]
            } else {
                entry
            };
            match job["state"].as_str().unwrap_or("") {
                "queued" => {
                    queued_runnable += 1;
                    let timeout_secs = job["spec"]["timeout_secs"].as_u64().unwrap_or(0);
                    let est_secs = job["spec"]["estimated_secs"]
                        .as_u64()
                        .filter(|s| *s > 0)
                        .unwrap_or(
                            if timeout_secs > 0 && timeout_secs < policy.default_job_secs {
                                timeout_secs
                            } else {
                                policy.default_job_secs
                            },
                        );
                    queued_slot_secs += est_secs as f64;
                }
                "waiting" => queued_waiting += 1,
                "blocked" => queued_blocked += 1,
                "running" => running_jobs += 1,
                _ => {}
            }
        }
    }

    let queued_slot_hours = queued_slot_secs / 3600.0;
    let effective_slots = online_slots.max(1) as f64;
    let runway_hours = queued_slot_hours / effective_slots;

    let mut reasons = Vec::new();
    if online_workers == 0 {
        reasons.push("no-online-workers".into());
    }
    if idle_slots > 0 && queued_runnable == 0 {
        reasons.push("online-worker-idle".into());
    }
    if queued_waiting > 0 && queued_runnable == 0 {
        reasons.push("only-waiting-jobs".into());
    }
    if queued_blocked > 0 && queued_runnable == 0 {
        reasons.push("only-blocked-jobs".into());
    }

    let grade = if runway_hours < policy.alert_hours || (idle_slots > 0 && queued_runnable == 0) {
        if runway_hours < policy.alert_hours {
            reasons.push("queued-below-alert-threshold".into());
        }
        "ALERT"
    } else if runway_hours < policy.warn_hours {
        reasons.push("queued-below-warn-threshold".into());
        "WARN"
    } else {
        "OK"
    };

    let target_slot_hours = policy.warn_hours * effective_slots;
    let recommended = (target_slot_hours - queued_slot_hours).max(0.0);
    let action = match grade {
        "ALERT" => format!(
            "ALERT: {idle_slots} idle slot(s), {:.2} runnable slot-hours queued ({:.2} h runway); submit at least {:.2} slot-hours of work.",
            round2(queued_slot_hours),
            round2(runway_hours),
            round2(recommended),
        ),
        "WARN" => format!(
            "WARN: {:.2} runnable slot-hours queued ({:.2} h runway < {:.2} h target); submit {:.2} slot-hours of work.",
            round2(queued_slot_hours),
            round2(runway_hours),
            round2(policy.warn_hours),
            round2(recommended),
        ),
        _ => format!(
            "OK: {:.2} runnable slot-hours queued (~{:.2} h runway across {online_slots} online slot(s)).",
            round2(queued_slot_hours),
            round2(runway_hours),
        ),
    };

    QueueHealth {
        schema: "farmd/queue-health/v1".into(),
        generated_ms: now_ms,
        grade: grade.into(),
        reasons,
        queued_runnable,
        queued_waiting,
        queued_blocked,
        running_jobs,
        queued_slot_hours: round2(queued_slot_hours),
        runway_hours: round2(runway_hours),
        online_workers,
        claimable_workers,
        online_slots,
        busy_slots,
        idle_slots,
        online_capacity_cpus: round2(online_cpu_milli as f64 / 1000.0),
        free_capacity_cpus: round2(free_cpu_milli as f64 / 1000.0),
        warn_hours: policy.warn_hours,
        alert_hours: policy.alert_hours,
        recommended_submit_slot_hours: round2(recommended),
        action,
    }
}

/// Worker locality and slot availability snapshot used for content-addressed
/// DAG artifact scheduling (`FARMD_DAG_ARTIFACT_ROUTING_SPEC_20261226.md` §4).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkerLocality {
    /// Worker identity.
    pub worker_id: String,
    /// Optional locality zone (`eu-hel1`, `home-lan-<hash8>`, `us-ash`, etc.).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub net_zone: Option<String>,
    /// Verified SHA-256 digests already warm in this worker's local CAS (Tier 0).
    #[serde(default)]
    pub local_digests: BTreeSet<String>,
    /// Locally cached OCI image SHA-256 digests (`64` lowercase hex each) warm
    /// in this worker's Podman image store for soft cache-hit preference.
    #[serde(default)]
    pub cached_oci_digests: BTreeSet<String>,
    /// Currently busy slots on this worker (secondary tie-breaker after transfer weight).
    pub busy_slots: u64,
    /// Currently claimable free slots on this worker.
    pub free_slots: u64,
}

impl WorkerLocality {
    /// Build a [`WorkerLocality`] view from a live [`WorkerRecord`] and its warm local digests.
    pub fn from_worker_record(rec: &WorkerRecord, local_digests: BTreeSet<String>) -> Self {
        let free_slots = if rec.ad.can_claim && !rec.ad.vetoed {
            rec.ad.slots.saturating_sub(rec.ad.running)
        } else {
            0
        };
        Self {
            worker_id: rec.id.clone(),
            net_zone: rec.ad.net_zone.clone(),
            local_digests,
            cached_oci_digests: rec.ad.cached_oci_digests.iter().cloned().collect(),
            busy_slots: rec.ad.running,
            free_slots,
        }
    }
}

/// Content-addressed artifact requirement for locality-aware scheduling.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtifactRequirement {
    /// Required 64-lowercase-hex SHA-256 digest.
    pub sha256: String,
    /// Exact artifact byte size used to estimate transfer weight.
    pub bytes: u64,
    /// Network zones currently holding a live, unexpired Tier 1 peer lease for `sha256`.
    #[serde(default)]
    pub peer_zones: BTreeSet<String>,
}

impl ArtifactRequirement {
    /// Construct an [`ArtifactRequirement`] from a verified [`ArtifactBlobHandle`]
    /// and the current set of [`PeerLease`] records at `now_unix_secs`.
    pub fn from_peers(
        handle: &ArtifactBlobHandle,
        peers: &[PeerLease],
        now_unix_secs: u64,
    ) -> Self {
        let peer_zones = peers
            .iter()
            .filter(|p| p.expires_unix_secs >= now_unix_secs && !p.net_zone.is_empty())
            .map(|p| p.net_zone.clone())
            .collect();
        Self {
            sha256: handle.sha256.clone(),
            bytes: handle.bytes,
            peer_zones,
        }
    }
}

/// Deterministic locality score for placing a DAG node on a candidate worker.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkerLocalityScore {
    /// Candidate worker identity.
    pub worker_id: String,
    /// Total estimated transfer weight across all required artifacts (lower is better).
    pub estimated_transfer_weight: u64,
    /// Count of artifacts satisfied by Tier 0 (`LocalCas`).
    pub local_hits: usize,
    /// Count of artifacts satisfied by Tier 1 (`SameZonePeer`).
    pub same_zone_hits: usize,
    /// Count of artifacts requiring Tier 2 (`PresignedRemote`).
    pub remote_fetches: usize,
    /// Best resolved tier per required artifact SHA-256.
    pub best_tiers: Vec<(String, ResolutionTier)>,
}

/// Deterministic locality score for a pull worker selecting among ready DAG jobs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobLocalityScore {
    /// Candidate job/node identifier.
    pub job_id: String,
    /// Total estimated transfer weight for this worker to fetch the job's artifacts.
    pub estimated_transfer_weight: u64,
    /// Count of Tier 0 (`LocalCas`) hits.
    pub local_hits: usize,
    /// Count of Tier 1 (`SameZonePeer`) hits.
    pub same_zone_hits: usize,
    /// Count of Tier 2 (`PresignedRemote`) fetches.
    pub remote_fetches: usize,
}

/// Estimate the total content-addressed artifact transfer weight for running
/// a node with `requirements` on `worker`.
pub fn score_worker_locality(
    worker: &WorkerLocality,
    requirements: &[ArtifactRequirement],
) -> WorkerLocalityScore {
    score_worker_job_locality(worker, requirements, None)
}

/// Estimate combined CAS artifact + OCI image-cache locality weight for running
/// a job with `requirements` and optional digest-pinned `oci_image` on `worker`.
pub fn score_worker_job_locality(
    worker: &WorkerLocality,
    requirements: &[ArtifactRequirement],
    oci_image: Option<&str>,
) -> WorkerLocalityScore {
    let mut weight: u64 = 0;
    let mut local_hits = 0usize;
    let mut same_zone_hits = 0usize;
    let mut remote_fetches = 0usize;
    let mut best_tiers = Vec::with_capacity(requirements.len());

    for req in requirements {
        let tier = if worker.local_digests.contains(&req.sha256) {
            local_hits += 1;
            ResolutionTier::LocalCas
        } else if worker
            .net_zone
            .as_deref()
            .is_some_and(|z| req.peer_zones.contains(z))
        {
            same_zone_hits += 1;
            ResolutionTier::SameZonePeer
        } else {
            remote_fetches += 1;
            ResolutionTier::PresignedRemote
        };
        weight = weight.saturating_add(estimate_transfer_weight(req.bytes, tier));
        best_tiers.push((req.sha256.clone(), tier));
    }

    if let Some(digest) = oci_image.and_then(crate::oci_image_digest) {
        if worker.cached_oci_digests.contains(digest) {
            local_hits += 1;
        } else {
            remote_fetches += 1;
            weight = weight.saturating_add(crate::OCI_COLD_IMAGE_WEIGHT);
        }
    }

    WorkerLocalityScore {
        worker_id: worker.worker_id.clone(),
        estimated_transfer_weight: weight,
        local_hits,
        same_zone_hits,
        remote_fetches,
        best_tiers,
    }
}

/// Rank candidate workers by lowest combined CAS + OCI cache weight, breaking ties
/// by fewest busy slots and then deterministically by `worker_id`.
pub fn rank_workers_for_job_locality(
    workers: &[WorkerLocality],
    requirements: &[ArtifactRequirement],
    oci_image: Option<&str>,
) -> Vec<WorkerLocalityScore> {
    let mut scored: Vec<(WorkerLocalityScore, u64)> = workers
        .iter()
        .map(|w| {
            (
                score_worker_job_locality(w, requirements, oci_image),
                w.busy_slots,
            )
        })
        .collect();
    scored.sort_by(|(sa, busy_a), (sb, busy_b)| {
        sa.estimated_transfer_weight
            .cmp(&sb.estimated_transfer_weight)
            .then_with(|| busy_a.cmp(busy_b))
            .then_with(|| sa.worker_id.cmp(&sb.worker_id))
    });
    scored.into_iter().map(|(s, _)| s).collect()
}

/// Rank candidate workers by lowest artifact transfer weight, breaking ties by
/// fewest busy slots and then deterministically by `worker_id`.
pub fn rank_workers_by_locality(
    workers: &[WorkerLocality],
    requirements: &[ArtifactRequirement],
) -> Vec<WorkerLocalityScore> {
    rank_workers_for_job_locality(workers, requirements, None)
}

/// Select the best claimable (`free_slots > 0`) worker for a DAG node's artifacts.
pub fn select_best_worker_for_artifacts(
    workers: &[WorkerLocality],
    requirements: &[ArtifactRequirement],
) -> Option<WorkerLocalityScore> {
    let claimable: Vec<WorkerLocality> = workers
        .iter()
        .filter(|w| w.free_slots > 0)
        .cloned()
        .collect();
    rank_workers_by_locality(&claimable, requirements)
        .into_iter()
        .next()
}

/// Pull-worker locality ranking: rank ready DAG jobs for `worker` so heavy
/// artifacts stick to local/same-zone workers before spilling cross-zone.
pub fn rank_jobs_for_worker_locality(
    worker: &WorkerLocality,
    jobs: &[(String, Vec<ArtifactRequirement>)],
) -> Vec<JobLocalityScore> {
    let adapted: Vec<(String, Vec<ArtifactRequirement>, Option<String>)> = jobs
        .iter()
        .map(|(id, reqs)| (id.clone(), reqs.clone(), None))
        .collect();
    rank_jobs_for_worker_with_oci(worker, &adapted)
}

/// Pull-worker locality ranking combining CAS artifact transfer weight with
/// locally cached OCI base-image hits (`cached_oci_digests`).
pub fn rank_jobs_for_worker_with_oci(
    worker: &WorkerLocality,
    jobs: &[(String, Vec<ArtifactRequirement>, Option<String>)],
) -> Vec<JobLocalityScore> {
    let mut scored: Vec<JobLocalityScore> = jobs
        .iter()
        .map(|(job_id, reqs, oci_img)| {
            let s = score_worker_job_locality(worker, reqs, oci_img.as_deref());
            JobLocalityScore {
                job_id: job_id.clone(),
                estimated_transfer_weight: s.estimated_transfer_weight,
                local_hits: s.local_hits,
                same_zone_hits: s.same_zone_hits,
                remote_fetches: s.remote_fetches,
            }
        })
        .collect();
    scored.sort_by(|a, b| {
        a.estimated_transfer_weight
            .cmp(&b.estimated_transfer_weight)
            .then_with(|| a.job_id.cmp(&b.job_id))
    });
    scored
}

/// One scheduler backend, as the farmd client CLI sees it.
///
/// Job ids, states (`queued|running|succeeded|failed|could_not_run|
/// cancelled|aborted`), explanations, and refusal names are farmd's, not
/// the backend's: an HTCondor backend translates cluster/proc ids,
/// `JobStatus`, hold reasons, and schedd errors into them, and keeps the
/// backend id in its own durable mapping, never in a caller-visible
/// record. Idempotent submit (same submitter and key, same body returns
/// the same job; a changed body refuses by name) is part of the contract,
/// not a reference accident — HTCondor does not provide it, so that
/// backend owns the key-to-job record.
pub trait Scheduler {
    /// `farmd submit`: a whole run plus its optional input blob (empty for
    /// `none`). CAS-sized inputs travel as content refs in the record when
    /// that slice lands, not as a bigger blob here.
    fn submit(&self, spec: &SubmitBody, input_blob: &[u8]) -> Result<Value, String>;
    /// `farmd status`: the job record plus why it waits, runs, or ended.
    fn status(&self, job_id: &str) -> Result<Value, String>;
    /// `farmd queue`: every visible job and worker, explanations included.
    /// Pagination (the reference wire's cursors, a collector query) is
    /// backend-internal; the caller gets the whole queue or an error.
    fn queue(&self) -> Result<Value, String>;
    /// `farmd queue --active`: the queue without the jobs that have ended.
    fn active_queue(&self) -> Result<Value, String> {
        let mut queue = self.queue()?;
        if let Some(jobs) = queue["jobs"].as_array_mut() {
            jobs.retain(|row| {
                let state = row["job"]["state"].as_str();
                state.is_some_and(|s| matches!(s, "waiting" | "queued" | "running"))
            });
        }
        Ok(queue)
    }
    /// `farmd cancel`: queued ends cancelled, running is tombstoned and
    /// stops; already terminal refuses by name.
    fn cancel(&self, job_id: &str) -> Result<Value, String>;
    /// Hold, release, or reprioritize a queued job without a new submission.
    fn control_queue(&self, job_id: &str, control: QueueControl) -> Result<Value, String>;
    /// `farmd wait`: poll [`Self::status`] until terminal or
    /// `timeout_ms`, returning the terminal status whatever the state —
    /// the CLI owns the exit code. Provided, not per-backend, so polling,
    /// timeout naming, and terminality cannot differ by backend.
    fn wait(&self, job_id: &str, timeout_ms: u64) -> Result<Value, String> {
        let deadline = Instant::now() + Duration::from_millis(timeout_ms);
        loop {
            let body = self.status(job_id)?;
            let state = body["job"]["state"].as_str().unwrap_or("").to_string();
            if !matches!(state.as_str(), "queued" | "running" | "waiting") {
                return Ok(body);
            }
            if Instant::now() >= deadline {
                return Err(format!("wait-timeout: {job_id} still {state}"));
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    /// `farmd collect`: write `job.json`, `job.log`, and each artifact at
    /// its declared path under `out`, verifying every artifact hash
    /// against the record, and return the summary the CLI prints.
    fn collect(&self, job_id: &str, out: &Path) -> Result<Value, String>;
    /// `farmd submit --graph FILE`: submit a validated multi-stage dependency
    /// graph in one request, lowered to HTCondor DAGMan (`#424`).
    fn submit_graph(&self, _manifest: &crate::dag::GraphManifest) -> Result<Value, String> {
        Err(
            "backend-unsupported-graph: inter-job dependencies require the HTCondor backend (#424)"
                .into(),
        )
    }
    /// `farmd status --graph ID`: inspect every node's live reconciled state
    /// (`queued | waiting | blocked | running | succeeded | failed`) in a graph.
    fn graph_status(&self, _graph_id: &str) -> Result<Value, String> {
        Err(
            "backend-unsupported-graph: inter-job dependencies require the HTCondor backend (#424)"
                .into(),
        )
    }
}

/// The dumb reference backend: a client of the hand-rolled loopback queue
/// server in `crate::server`, where that module is built. Dumb on purpose — one locked file-per-record
/// queue, pull workers, fenced leases, no wide area, no matchmaking beyond
/// fit and fairness. Its job is to be the executable specification the
/// HTCondor backend is diffed against and the fallback that runs with no
/// external system, not to grow the WAN features HTCondor already has
/// (CCB, encrypted daemon protocol, partitionable slots); see the design
/// note for the line and the spike evidence behind it.
pub struct ReferenceScheduler {
    addr: String,
    token: String,
    server_key: String,
}

impl ReferenceScheduler {
    /// A client of the queue server at `addr`, pinning `server_key` and
    /// authenticating with `token` (read from a private file by the CLI;
    /// tokens never ride argv).
    pub fn new(addr: String, token: String, server_key: String) -> Self {
        Self {
            addr,
            token,
            server_key,
        }
    }
    fn read_queue(&self, active: bool) -> Result<Value, String> {
        // The wire paginates by byte-bounded cursors; the CLI shows
        // the whole queue, skipping nothing a prune moved.
        let (mut jobs, mut workers) = (vec![], vec![]);
        let (mut after, mut after_worker) = (0u64, String::new());
        let mut others = serde_json::Value::Null;
        // Until one page exhausts both collections. A collection
        // exhausted earlier keeps its cursor advanced past its last
        // row (below), so later pages neither repeat it nor refuse a
        // row that registered in the meantime.
        loop {
            let mut ask = json!({"limit": 100, "after_sequence": after,
                                 "after_worker": after_worker});
            if active {
                // Named only when asked for: an older server refuses it.
                ask["active"] = json!(true);
            }
            let (page, _) = self.call("queue", ask, &[])?;
            if page["worker_id"].is_string() {
                // Paired clients receive the bounded dashboard view.
                return Ok(page);
            }
            if others.is_null() {
                others = page["others"].clone();
            }
            let (page_jobs, page_workers) = (
                page["jobs"].as_array().cloned().unwrap_or_default(),
                page["workers"].as_array().cloned().unwrap_or_default(),
            );
            if page_jobs.is_empty()
                && page_workers.is_empty()
                && (page["next_after_sequence"].is_number()
                    || page["next_after_worker"].is_string())
            {
                return Err("queue page made no progress".into());
            }
            // Rows and cursors must strictly advance: a relayed
            // endpoint repeating a page is refused, not looped on.
            // The one unchanged cursor a genuine server sends is the
            // worker cursor when job rows took the whole byte budget
            // (no worker rows, but job rows arrived).
            let sequences: Vec<u64> = page_jobs
                .iter()
                .filter_map(|j| j["job"]["sequence"].as_u64())
                .collect();
            let ids: Vec<&str> = page_workers
                .iter()
                .filter_map(|w| w["id"].as_str())
                .collect();
            if sequences.len() != page_jobs.len()
                || ids.len() != page_workers.len()
                || sequences.iter().any(|n| *n <= after)
                || sequences.windows(2).any(|w| w[1] <= w[0])
                || ids.iter().any(|id| *id <= after_worker.as_str())
                || ids.windows(2).any(|w| w[1] <= w[0])
            {
                return Err("queue page made no progress: repeated rows".into());
            }
            let (no_workers, had_jobs) = (page_workers.is_empty(), !page_jobs.is_empty());
            let (last_seq, last_id) = (
                sequences.last().copied(),
                ids.last().map(|id| id.to_string()),
            );
            jobs.extend(page_jobs);
            workers.extend(page_workers);
            // No next cursor still advances past the last row seen:
            // leaving it behind makes the server repeat an exhausted
            // collection on every page the other one still needs.
            let jobs_next = page["next_after_sequence"].as_u64();
            match jobs_next {
                Some(n) if n > after && last_seq.is_none_or(|l| n >= l) => after = n,
                Some(_) => return Err("queue page made no progress: job cursor".into()),
                None => {
                    if let Some(l) = last_seq {
                        after = l;
                    }
                }
            }
            let workers_next = page["next_after_worker"].as_str();
            match workers_next {
                Some(w)
                    if w > after_worker.as_str() && last_id.as_deref().is_none_or(|l| w >= l) =>
                {
                    after_worker = w.to_string()
                }
                Some(w) if w == after_worker && no_workers && had_jobs => {}
                Some(_) => return Err("queue page made no progress: worker cursor".into()),
                None => {
                    if let Some(l) = last_id {
                        after_worker = l;
                    }
                }
            }
            if jobs_next.is_none() && workers_next.is_none() {
                break;
            }
        }
        let mut out = json!({"jobs": jobs, "workers": workers});
        if others.as_array().is_some_and(|o| !o.is_empty()) {
            out["others"] = others;
        }
        Ok(out)
    }
    fn call(&self, verb: &str, body: Value, blob: &[u8]) -> Result<(Value, Vec<u8>), String> {
        request(
            &self.addr,
            &self.server_key,
            Some(&self.token),
            verb,
            body,
            blob,
        )
    }
}

impl Scheduler for ReferenceScheduler {
    fn submit(&self, spec: &SubmitBody, input_blob: &[u8]) -> Result<Value, String> {
        // Have/want on this backend's wire only (HTCondor reads the
        // blob locally): a bundle the server already stores for this
        // submitter is not sent again. The server re-proves the hash;
        // a missing or corrupt stored blob falls back to full bytes.
        // Only git-bundle: any other kind sends its bytes whole, so the
        // server refuses them (e.g. none takes no blob) instead of an
        // empty have/want resubmit silently dropping them.
        if spec.input.kind == "git-bundle" && !input_blob.is_empty() {
            let sha = sha256_hex(input_blob);
            if self.call("have-blob", json!({"sha256": sha}), &[])?.0["have"] == true {
                let mut stored = spec.clone();
                stored.input.blob_sha256 = Some(sha);
                match self.call("submit", serde_json::to_value(&stored).unwrap(), &[]) {
                    Ok(done) => return Ok(done.0),
                    Err(e) if e.contains("blob-missing") || e.contains("blob-hash-mismatch") => {}
                    Err(e) => return Err(e),
                }
            }
        }
        Ok(self
            .call("submit", serde_json::to_value(spec).unwrap(), input_blob)?
            .0)
    }
    fn status(&self, job_id: &str) -> Result<Value, String> {
        Ok(self.call("status", json!({"job_id": job_id}), &[])?.0)
    }
    fn cancel(&self, job_id: &str) -> Result<Value, String> {
        Ok(self.call("cancel", json!({"job_id": job_id}), &[])?.0)
    }
    fn control_queue(&self, job_id: &str, control: QueueControl) -> Result<Value, String> {
        let mut body = json!({"job_id": job_id});
        if let QueueControl::Reorder(priority) = control {
            body["priority"] = json!(priority);
        }
        Ok(self.call(control.verb(), body, &[])?.0)
    }
    fn queue(&self) -> Result<Value, String> {
        self.read_queue(false)
    }
    fn active_queue(&self) -> Result<Value, String> {
        self.read_queue(true)
    }
    fn collect(&self, job_id: &str, out: &Path) -> Result<Value, String> {
        let body = self.status(job_id)?;
        let job: Job = serde_json::from_value(body["job"].clone()).map_err(|e| e.to_string())?;
        validate_job(&job)?; // record paths are about to drive writes
        if job.id != job_id {
            return Err(format!(
                "record-id-mismatch: asked {job_id}, got {}",
                job.id
            ));
        }
        #[cfg(windows)]
        if let Some(why) = windows_collect_refusal(
            &job.artifacts
                .iter()
                .map(|a| a.path.as_str())
                .collect::<Vec<_>>(),
        ) {
            return Err(why);
        }
        std::fs::create_dir_all(out).map_err(|e| e.to_string())?;
        std::fs::write(
            out.join("job.json"),
            serde_json::to_string_pretty(&job).unwrap(),
        )
        .map_err(|e| e.to_string())?;
        let (_, log) = self.call("get-log", json!({"job_id": job_id, "offset": 0}), &[])?;
        std::fs::write(out.join("job.log"), &log).map_err(|e| e.to_string())?;
        for a in &job.artifacts {
            let (_, bytes) = self.call(
                "get-blob",
                json!({"job_id": job_id, "sha256": a.sha256}),
                &[],
            )?;
            if sha256_hex(&bytes) != a.sha256 {
                return Err(format!(
                    "artifact-hash-mismatch: {} record {}, fetched {}",
                    a.path,
                    a.sha256,
                    sha256_hex(&bytes)
                ));
            }
            atomic_write(&out.join(&a.path), &bytes)?;
        }
        Ok(
            json!({"job": job_id, "state": job.state, "out": out.display().to_string(),
                  "log_bytes": log.len(), "artifacts": job.artifacts, "missing_outputs": job.missing_outputs}),
        )
    }
    fn submit_graph(&self, manifest: &crate::dag::GraphManifest) -> Result<Value, String> {
        Ok(self
            .call(
                "submit-graph",
                serde_json::to_value(manifest).map_err(|e| e.to_string())?,
                &[],
            )?
            .0)
    }
    fn graph_status(&self, graph_id: &str) -> Result<Value, String> {
        Ok(self
            .call("graph-status", json!({"graph_id": graph_id}), &[])?
            .0)
    }
}

/// Why a declared output can't be written on Windows, when it
/// can't. `safe_output` was written against Unix paths, where a
/// colon is an ordinary character, so it happily passes
/// `C:/elsewhere` — and joining that onto the output directory
/// there doesn't nest it, it replaces the directory altogether. A
/// trailing dot or space is stripped by Windows, which turns
/// `job.json.` into the record collect just wrote, a device name
/// like `NUL` would swallow an artifact while the summary still
/// called the collect a success, and `< > " | ? *` can't appear in
/// a name at all, so meeting one partway through a collect would
/// leave the earlier artifacts standing beside a refusal. A
/// component shaped like an 8.3 short name joins them for a
/// different reason: the filesystem may already be using it as the
/// alias of a longer name, so it isn't reliably a file of its own.
/// The wire keeps its Unix vocabulary; this client refuses the
/// names it can't honour, before it writes anything.
#[cfg(any(windows, test))]
fn windows_output_refusal(path: &str) -> Option<String> {
    for part in path.split('/') {
        let stem = part.split('.').next().unwrap_or("").to_ascii_uppercase();
        let device = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
            || (stem.len() == 4
                && matches!(&stem.as_bytes()[..3], b"COM" | b"LPT")
                && matches!(stem.as_bytes()[3], b'1'..=b'9'));
        if part.contains([':', '<', '>', '"', '|', '?', '*'])
            || part.ends_with(['.', ' '])
            || device
        {
            return Some(format!(
                "output-path-unsupported: {path:?} isn't a name Windows can \
                 hold inside the output directory; collect this job on Linux, \
                 or declare the output under another name"
            ));
        }
        if eight_dot_three_short_name(part) {
            return Some(format!(
                "output-path-unsupported: {path:?} has a component shaped \
                 like an 8.3 short name, which Windows may already be using \
                 as the alias of a longer name (JOB~1.JSO for job.json, \
                 say), so writing it could land on that file instead; \
                 collect this job on Linux, or declare the output under \
                 another name"
            ));
        }
    }
    None
}

/// Whether one path component is shaped like a generated 8.3 short
/// name: a stem of at most eight characters ending in a tilde and a
/// number, beside an extension of at most three or none at all.
///
/// The client refuses the shape rather than predicting which aliases
/// a directory holds. Whether short names exist at all, and which
/// longer name won `~1`, depends on the volume's settings and on what
/// the directory contained when each file arrived. Collect writes
/// `job.json` first, and where short names are on that file commonly
/// answers to `JOB~1.JSO` as well, so an artifact declared under the
/// alias passed the case check — it's a different string — and landed
/// on top of the record. An artifact pair has the same hole in either
/// order, and a short-shaped directory component can alias a longer
/// directory. A directory that already holds unrelated files makes
/// prediction worse, since those aliases aren't in the record at all.
///
/// Only the shape refuses, which keeps an ordinary tilde ordinary.
/// `notes~draft.txt` doesn't end in a number, `verylongname~1.txt` has
/// too long a stem to be an alias, and `backup~1.json` has too long an
/// extension, so all three collect fine. The rule errs on the refusing
/// side where it's unsure — a generated alias never carries a space,
/// say, but a short-shaped name with one still refuses — because the
/// cost is one odd declared name, where the other mistake quietly
/// overwrites a file. Installer directories aren't judged this way,
/// since a person may supply `PROGRA~1` meaning exactly that alias.
#[cfg(any(windows, test))]
fn eight_dot_three_short_name(part: &str) -> bool {
    let (stem, extension) = match part.split_once('.') {
        Some((stem, extension)) => (stem, Some(extension)),
        None => (part, None),
    };
    if extension.is_some_and(|e| e.is_empty() || e.chars().count() > 3 || e.contains('.')) {
        return false;
    }
    stem.chars().count() <= 8
        && stem.rsplit_once('~').is_some_and(|(_, number)| {
            !number.is_empty() && number.chars().all(|c| c.is_ascii_digit())
        })
}

/// Why a whole collect can't be written on Windows, when it can't.
/// The per-name check above isn't enough on its own, because Windows
/// folds case: `safe_output` rejects the exact strings `job.json`
/// and `job.log`, so an artifact declared as `JOB.JSON` passed every
/// check and landed on top of the record collect had just written,
/// with the summary still calling it a success. The same hole let
/// `Out/a.txt` beside `out/a.txt`, or two artifacts differing only in
/// case, quietly become one file. This is the one place where a
/// server-supplied path drives a client write, so the whole set is
/// judged together — the two names collect writes itself included,
/// ancestors included — and a collision refuses before the output
/// directory is even created. Nothing on the wire changes; this
/// stays a client refusal, as the per-name one already was.
#[cfg(any(windows, test))]
fn windows_collect_refusal(paths: &[&str]) -> Option<String> {
    for path in paths {
        if let Some(why) = windows_output_refusal(path) {
            return Some(why);
        }
    }
    // Collect's own two names first, so a collision with one of them
    // is the one the refusal names.
    let names: Vec<&str> = ["job.json", "job.log"]
        .into_iter()
        .chain(paths.iter().copied())
        .collect();
    let keys: Vec<Vec<String>> = names
        .iter()
        .map(|p| p.split('/').map(windows_case_key).collect())
        .collect();
    for (i, a) in keys.iter().enumerate() {
        for (j, b) in keys.iter().enumerate().skip(i + 1) {
            if path_keys_collide(a, b) {
                return Some(format!(
                    "output-path-unsupported: {:?} and {:?} are one path on \
                     Windows, which folds case, so collecting both would \
                     quietly keep only one of them; collect this job on \
                     Linux, or declare the outputs under names that differ \
                     by more than case",
                    names[i], names[j]
                ));
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::{windows_collect_refusal, windows_output_refusal};

    #[test]
    fn a_windows_collect_cant_be_sent_outside_its_directory() {
        for path in [
            "C:/elsewhere/token",
            "C:token",
            "out/note.txt:stream",
            "job.json.",
            "job.log ",
            "NUL",
            "out/con.txt",
            "COM1",
            "lpt9.log",
            "out/a<b",
            "out/a>b",
            "out/a\"b",
            "out/a|b",
            "out/a?b",
            "out/a*b",
        ] {
            let err = windows_output_refusal(path).expect(path);
            assert!(err.starts_with("output-path-unsupported:"), "{err}");
        }
        for path in [
            "out/result.json",
            "build/COM10",
            "notes/nulled.txt",
            "a.b/c",
        ] {
            assert_eq!(windows_output_refusal(path), None, "{path}");
        }
    }

    #[test]
    fn a_windows_collect_wont_let_case_aliases_overwrite_each_other() {
        // The record and the log collect writes itself, in every
        // spelling Windows treats as the same name, and a path that
        // needs one of them to be a directory.
        for paths in [
            vec!["JOB.JSON"],
            vec!["Job.Log"],
            vec!["job.JSON/x"],
            vec!["out/ok.txt", "JOB.log"],
        ] {
            let err = windows_collect_refusal(&paths)
                .unwrap_or_else(|| panic!("{paths:?} should refuse"));
            assert!(err.starts_with("output-path-unsupported:"), "{err}");
            assert!(
                err.contains("job."),
                "the refusal names collect's own file: {err}"
            );
        }
        // Artifacts against each other: one file in two spellings, a
        // directory in two spellings, a file where another needs a
        // directory, and case beyond ASCII.
        for paths in [
            vec!["Out/a.txt", "out/a.txt"],
            vec!["out/Result.json", "out/result.JSON"],
            vec!["out", "Out/a.txt"],
            vec!["Out/a.txt", "out"],
            vec!["ä.txt", "Ä.txt"],
            vec!["ſ.txt", "S.txt"],
            vec!["a/b/c", "A/B"],
        ] {
            let err = windows_collect_refusal(&paths)
                .unwrap_or_else(|| panic!("{paths:?} should refuse"));
            assert!(err.starts_with("output-path-unsupported:"), "{err}");
            assert!(err.contains(paths[0]) && err.contains(paths[1]), "{err}");
        }
        // Names that differ by more than case collect fine, a shared
        // directory spelled two ways included: Windows merges the
        // directory, which keeps both files, so refusing it would
        // turn away a collect that would have worked.
        for paths in [
            vec![],
            vec!["out/result.json", "out/build.log"],
            vec!["Out/a.txt", "out/b.txt"],
            vec!["job.json.bak", "jobs/job.log", "JOB/x"],
            vec!["a", "ab/c"],
        ] {
            assert_eq!(windows_collect_refusal(&paths), None, "{paths:?}");
        }
        // A name Windows can't hold still refuses through the set
        // check, so collect has one gate rather than two to keep.
        assert!(windows_collect_refusal(&["out/ok", "NUL"])
            .unwrap()
            .contains("NUL"));
    }

    #[test]
    fn a_windows_collect_wont_write_through_an_8_dot_3_alias() {
        // The record's own alias first, in both spellings Windows
        // treats as one name, then the shapes a generated alias
        // takes elsewhere: nested, extensionless, a number long
        // enough to shorten the prefix, an earlier tilde the prefix
        // kept, and a directory component rather than the file.
        for path in [
            "JOB~1.JSO",
            "job~1.jso",
            "out/JOB~1.JSO",
            "JOB~1",
            "ABCDE~10.TXT",
            "A~LONG~1.TXT",
            "LONGDI~1/a.txt",
        ] {
            let err =
                windows_output_refusal(path).unwrap_or_else(|| panic!("{path} should refuse"));
            assert!(err.starts_with("output-path-unsupported:"), "{err}");
            assert!(err.contains("8.3 short name"), "{err}");
        }
        // JOB~1.JSO on its own is the sharp case, since the record
        // it can alias isn't an artifact and doesn't differ from it
        // by case. Artifact pairs refuse in either order too, as
        // does a short-shaped directory beside the longer directory
        // it can alias, so nothing here depends on which file
        // arrives first.
        for paths in [
            vec!["JOB~1.JSO"],
            vec!["longfilename.txt", "LONGFI~1.TXT"],
            vec!["LONGFI~1.TXT", "longfilename.txt"],
            vec!["longdirname/a.txt", "LONGDI~1/b.txt"],
        ] {
            let err = windows_collect_refusal(&paths)
                .unwrap_or_else(|| panic!("{paths:?} should refuse"));
            assert!(err.starts_with("output-path-unsupported:"), "{err}");
            assert!(err.contains("8.3 short name"), "{err}");
        }
        // An ordinary tilde stays ordinary. None of these can be a
        // generated alias: the tilde doesn't end the stem in a
        // number, or the stem, extension, or dotted tail is longer
        // than a short name allows.
        for path in [
            "notes~draft.txt",
            "a~b.txt",
            "~backup.txt",
            "file~.txt",
            "file~1a.txt",
            "verylongname~1.txt",
            "backup~1.json",
            "a~1.tar.gz",
            "out/notes~1.json",
        ] {
            assert_eq!(windows_output_refusal(path), None, "{path}");
            assert_eq!(windows_collect_refusal(&[path]), None, "{path}");
        }
    }

    #[test]
    fn queue_health_grades_ok_warn_alert_and_excludes_blocked_work() {
        use super::{evaluate_queue_health, QueueHealthPolicy};
        use serde_json::json;
        let now = 1_797_800_000_000u64;
        let policy = QueueHealthPolicy {
            warn_hours: 4.0,
            alert_hours: 1.0,
            default_job_secs: 3600, // 1 slot-hour per job for exact arithmetic
            stale_worker_ms: 60_000,
        };
        let busy_worker = json!({
            "id": "w1",
            "last_seen_ms": now - 5_000,
            "ad": {
                "slots": 2, "running": 2, "vetoed": false, "can_claim": true,
                "cpus": 2, "free_cpus": 0, "cpu_millicores": 2000, "free_cpu_millicores": 0
            }
        });
        let idle_worker = json!({
            "id": "w2",
            "last_seen_ms": now - 3_000,
            "ad": {
                "slots": 4, "running": 0, "vetoed": false, "can_claim": true,
                "cpus": 4, "free_cpus": 4, "cpu_millicores": 4000, "free_cpu_millicores": 4000
            }
        });
        let mk_job = |state: &str| {
            json!({
                "job": {"state": state, "spec": {"timeout_secs": 3600}}
            })
        };

        // 1. Drained queue with idle online worker -> ALERT
        let empty = json!({"jobs": [], "workers": [idle_worker]});
        let qh = evaluate_queue_health(&empty, &policy, now);
        assert_eq!(qh.grade, "ALERT");
        assert_eq!(qh.idle_slots, 4);
        assert_eq!(qh.queued_slot_hours, 0.0);
        assert_eq!(qh.recommended_submit_slot_hours, 16.0);
        assert!(qh.reasons.iter().any(|r| r == "online-worker-idle"));

        // 2. Only waiting & blocked DAG jobs -> still ALERT (not counted as runnable)
        let only_blocked = json!({
            "jobs": [mk_job("waiting"), mk_job("waiting"), mk_job("blocked")],
            "workers": [idle_worker]
        });
        let qh = evaluate_queue_health(&only_blocked, &policy, now);
        assert_eq!(qh.grade, "ALERT");
        assert_eq!(qh.queued_runnable, 0);
        assert_eq!(qh.queued_waiting, 2);
        assert_eq!(qh.queued_blocked, 1);
        assert_eq!(qh.queued_slot_hours, 0.0);

        // 3. 2 busy slots + 4 queued slot-hours = 2.0 h runway -> WARN (< 4h, >= 1h)
        let warn_q = json!({
            "jobs": [mk_job("running"), mk_job("running"), mk_job("queued"), mk_job("queued"), mk_job("queued"), mk_job("queued")],
            "workers": [busy_worker]
        });
        let qh = evaluate_queue_health(&warn_q, &policy, now);
        assert_eq!(qh.grade, "WARN");
        assert_eq!(qh.runway_hours, 2.0);
        assert_eq!(qh.recommended_submit_slot_hours, 4.0);

        // 4. 2 busy slots + 10 queued slot-hours = 5.0 h runway -> OK (>= 4h)
        let mut ok_jobs = vec![mk_job("running"), mk_job("running")];
        for _ in 0..10 {
            ok_jobs.push(mk_job("queued"));
        }
        let ok_q = json!({"jobs": ok_jobs, "workers": [busy_worker]});
        let qh = evaluate_queue_health(&ok_q, &policy, now);
        assert_eq!(qh.grade, "OK");
        assert_eq!(qh.runway_hours, 5.0);
        assert_eq!(qh.recommended_submit_slot_hours, 0.0);
    }

    #[test]
    fn locality_scheduler_prefers_local_cas_then_same_zone_then_remote_and_pull_ranks_jobs() {
        use super::{
            rank_jobs_for_worker_locality, select_best_worker_for_artifacts, ArtifactRequirement,
            WorkerLocality,
        };
        use crate::cas_resolver::{sha256_hex_bytes, PeerLease, ResolutionTier};
        use crate::dag::ArtifactBlobHandle;
        use std::collections::BTreeSet;

        let bins_sha = sha256_hex_bytes(b"bins-web-260mb");
        let nextest_sha = sha256_hex_bytes(b"nextest-1540mb");
        let bins_handle = ArtifactBlobHandle::new(&bins_sha, 260_000_000).unwrap();
        let nextest_handle = ArtifactBlobHandle::new(&nextest_sha, 1_540_000_000).unwrap();

        let now = 1_800_000_000u64;
        let eu_peer = PeerLease {
            worker_id: "farm-b-eu".into(),
            net_zone: "eu-hel1".into(),
            peer_base_url: "http://10.0.0.10:18998".into(),
            bearer_token: "tok".into(),
            expires_unix_secs: now + 600,
        };
        let req_nextest =
            ArtifactRequirement::from_peers(&nextest_handle, std::slice::from_ref(&eu_peer), now);
        let req_bins = ArtifactRequirement::from_peers(&bins_handle, &[eu_peer], now);

        let us_idle = WorkerLocality {
            worker_id: "wgpc-us".into(),
            net_zone: Some("us-ash".into()),
            local_digests: BTreeSet::new(),
            cached_oci_digests: BTreeSet::new(),
            busy_slots: 0,
            free_slots: 4,
        };
        let eu_busy = WorkerLocality {
            worker_id: "farm-s-eu".into(),
            net_zone: Some("eu-hel1".into()),
            local_digests: BTreeSet::new(),
            cached_oci_digests: BTreeSet::new(),
            busy_slots: 2,
            free_slots: 1,
        };
        let mut warm_set = BTreeSet::new();
        warm_set.insert(nextest_sha.clone());
        let eu_warm = WorkerLocality {
            worker_id: "farm-warm-eu".into(),
            net_zone: Some("eu-hel1".into()),
            local_digests: warm_set,
            cached_oci_digests: BTreeSet::new(),
            busy_slots: 3,
            free_slots: 1,
        };
        let eu_full = WorkerLocality {
            worker_id: "farm-full-eu".into(),
            net_zone: Some("eu-hel1".into()),
            local_digests: [nextest_sha.clone()].into_iter().collect(),
            cached_oci_digests: BTreeSet::new(),
            busy_slots: 4,
            free_slots: 0,
        };

        // 1. Warm LocalCas wins (weight 0), ignoring full workers with 0 free_slots.
        let best = select_best_worker_for_artifacts(
            &[
                us_idle.clone(),
                eu_busy.clone(),
                eu_warm.clone(),
                eu_full.clone(),
            ],
            std::slice::from_ref(&req_nextest),
        )
        .unwrap();
        assert_eq!(best.worker_id, "farm-warm-eu");
        assert_eq!(best.estimated_transfer_weight, 0);
        assert_eq!(best.local_hits, 1);
        assert_eq!(best.best_tiers[0].1, ResolutionTier::LocalCas);

        // 2. Without warm worker, same-zone EU worker beats idle cross-zone US worker.
        let best_no_warm = select_best_worker_for_artifacts(
            &[us_idle.clone(), eu_busy.clone()],
            std::slice::from_ref(&req_nextest),
        )
        .unwrap();
        assert_eq!(best_no_warm.worker_id, "farm-s-eu");
        assert_eq!(best_no_warm.same_zone_hits, 1);
        assert_eq!(best_no_warm.estimated_transfer_weight, 1_540_000_000 / 20);

        // 3. Pull-worker ranking on US desktop prefers light bins-web (260 MB) over heavy nextest (1.54 GB).
        let pull_order = rank_jobs_for_worker_locality(
            &us_idle,
            &[
                ("job-nextest".into(), vec![req_nextest]),
                ("job-bins".into(), vec![req_bins]),
            ],
        );
        assert_eq!(pull_order[0].job_id, "job-bins");
        assert_eq!(pull_order[1].job_id, "job-nextest");
        assert!(pull_order[0].estimated_transfer_weight < pull_order[1].estimated_transfer_weight);

        // 4. OCI image cache locality prefers workers/jobs with warm cached_oci_digests.
        let img_sha = "d".repeat(64);
        let other_sha = "e".repeat(64);
        let warm_img = format!("ghcr.io/example-org/minimal-runtime@sha256:{img_sha}");
        let cold_img = format!("ghcr.io/example-org/ci-toolchain@sha256:{other_sha}");
        let mut us_oci_warm = us_idle.clone();
        us_oci_warm.worker_id = "wgpc-oci-warm".into();
        us_oci_warm.cached_oci_digests.insert(img_sha);

        let ranked_workers = super::rank_workers_for_job_locality(
            &[us_idle.clone(), us_oci_warm.clone()],
            &[],
            Some(&warm_img),
        );
        assert_eq!(ranked_workers[0].worker_id, "wgpc-oci-warm");
        assert_eq!(ranked_workers[0].estimated_transfer_weight, 0);
        assert_eq!(
            ranked_workers[1].estimated_transfer_weight,
            crate::OCI_COLD_IMAGE_WEIGHT
        );

        let ranked_jobs = super::rank_jobs_for_worker_with_oci(
            &us_oci_warm,
            &[
                ("job-cold".into(), vec![], Some(cold_img)),
                ("job-warm".into(), vec![], Some(warm_img)),
            ],
        );
        assert_eq!(ranked_jobs[0].job_id, "job-warm");
        assert_eq!(ranked_jobs[0].estimated_transfer_weight, 0);
        assert_eq!(ranked_jobs[1].job_id, "job-cold");
    }
}
