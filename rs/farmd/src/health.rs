//! `farmd health`: one bounded, read-only diagnostics snapshot for a
//! tray or status poll (#3008 job-farm-prototype). Diagnosis, not a
//! seventh [`crate::scheduler::Scheduler`] verb: backends legitimately
//! differ here (uptime, storage, governor), and neither backend may
//! answer by aggregating the mutating, unbounded job verbs — the
//! reference sweeps and retains before every ordinary verb and
//! HTCondor reconciles per record, so each backend aggregates counts
//! at the source instead.
//!
//! The typed structs below are the contract (`farmd/health/v1`):
//! every key is always serialized, unknown knowledge is `null` with a
//! named reason where the schema has one, and nothing here is a job,
//! config, token, address, or path. V1 may gain fields and problem
//! codes; removing, renaming, retyping, or changing a unit is v2.

use crate::shared::WorkerConfig;
use crate::*;
#[cfg(not(windows))]
use std::collections::BTreeSet;

pub(crate) const HEALTH_SCHEMA: &str = "farmd/health/v1";
/// HTCondor tray freshness bound over `LastHeardFrom`, milliseconds.
/// An operator-view bound only, explicitly not matchmaking's input.
#[cfg(not(windows))]
pub(crate) const HTCONDOR_WORKER_STALE_MS: u64 = 300_000;
const WORKER_ITEMS_CAP: usize = 64;
const STORAGE_SCAN_CAP: u64 = 50_000;

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Health {
    pub(crate) schema: String,
    pub(crate) generated_ms: u64,
    pub(crate) status: String,
    pub(crate) problems: Vec<Problem>,
    pub(crate) client: Client,
    pub(crate) backend: Backend,
    pub(crate) jobs: Option<Jobs>,
    pub(crate) workers: Option<Workers>,
    pub(crate) storage: Option<Storage>,
    pub(crate) limits: Option<Limits>,
    pub(crate) local: Local,
    pub(crate) tray: Tray,
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Problem {
    pub(crate) code: String,
    pub(crate) severity: String,
    /// At most 160 chars, farmd-authored, counts only: a raw error
    /// (which routinely embeds paths or tool stderr) goes nowhere.
    pub(crate) detail: String,
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Client {
    pub(crate) version: String,
    pub(crate) commit: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Backend {
    pub(crate) kind: String,
    pub(crate) reachable: bool,
    pub(crate) version: Option<String>,
    pub(crate) wire: Option<String>,
    pub(crate) started_ms: Option<u64>,
    pub(crate) uptime_ms: Option<u64>,
    pub(crate) scope: Option<String>,
    pub(crate) snapshot: Option<String>,
    pub(crate) jobs_freshness: Option<String>,
}

/// The backend's half of a snapshot: the reference wire reply, and
/// what the HTCondor coordinator reads in-process. Counts only.
#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct BackendSections {
    pub(crate) backend: Backend,
    pub(crate) jobs: Jobs,
    pub(crate) workers: Workers,
    pub(crate) storage: Storage,
    pub(crate) limits: Option<Limits>,
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub(crate) struct ByState {
    pub(crate) queued: u64,
    pub(crate) running: u64,
    pub(crate) succeeded: u64,
    pub(crate) failed: u64,
    pub(crate) could_not_run: u64,
    pub(crate) cancelled: u64,
    pub(crate) aborted: u64,
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub(crate) struct ClassCounts {
    pub(crate) queued: u64,
    pub(crate) running: u64,
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub(crate) struct ByClass {
    pub(crate) ci: ClassCounts,
    pub(crate) benchmark: ClassCounts,
    pub(crate) batch: ClassCounts,
    pub(crate) backfill: ClassCounts,
    #[serde(default)]
    pub(crate) soak: ClassCounts,
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Jobs {
    pub(crate) total: u64,
    pub(crate) by_state: ByState,
    pub(crate) by_class: ByClass,
    pub(crate) oldest_queued_age_ms: Option<u64>,
    pub(crate) protected_queued: Option<u64>,
    pub(crate) unreconciled_expired: Option<u64>,
    pub(crate) unconfirmed: Option<u64>,
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub(crate) struct Capacity {
    pub(crate) slots: u64,
    pub(crate) cpu_millicores: u64,
    pub(crate) free_cpu_millicores: u64,
    pub(crate) memory_bytes: u64,
    pub(crate) free_memory_bytes: u64,
    pub(crate) disk_bytes: u64,
    pub(crate) free_disk_bytes: u64,
}

/// A worker governor as advertised, minus its probe `source`, with
/// `state`/`presence` whitelisted and `reason` a closed code: the
/// advertised reason routinely embeds a probe path, argv, tool
/// stderr, or cgroup path, none of which a tray surface may carry.
#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct GovernorLevel {
    pub(crate) profile: String,
    pub(crate) state: String,
    pub(crate) presence: String,
    pub(crate) cpu_percent: u64,
    pub(crate) memory_percent: u64,
    pub(crate) envelope_cpu_millicores: u64,
    pub(crate) envelope_memory_bytes: u64,
    pub(crate) frozen: bool,
    pub(crate) memory_shedding: bool,
    pub(crate) external_cpu_percent: u64,
    pub(crate) disk_quota: String,
    pub(crate) reason: String,
    /// `governor|fallback` for a band read from a capacity ad,
    /// otherwise null.
    #[serde(default)]
    pub(crate) band_source: Option<String>,
    /// Epoch seconds that band was resolved, otherwise null.
    #[serde(default)]
    pub(crate) band_observed_secs: Option<u64>,
}

/// One worker, derived from its record only: deliberately no
/// profiles, labels, or allowed submitters.
#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct WorkerItem {
    pub(crate) id: String,
    pub(crate) age_ms: u64,
    pub(crate) stale: bool,
    pub(crate) can_claim: bool,
    pub(crate) vetoed: bool,
    pub(crate) slots: u64,
    pub(crate) running: u64,
    pub(crate) cpu_millicores: u64,
    pub(crate) free_cpu_millicores: u64,
    pub(crate) memory_bytes: u64,
    pub(crate) free_memory_bytes: u64,
    pub(crate) disk_bytes: u64,
    pub(crate) free_disk_bytes: u64,
    pub(crate) governor: Option<GovernorLevel>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) gpu_memory_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) free_gpu_memory_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) budget_percent: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) budget_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) mode_offer: Option<crate::ModeOffer>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) cuda_probe_status: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Workers {
    pub(crate) total: u64,
    pub(crate) fresh: u64,
    pub(crate) stale: u64,
    /// `can_claim`..`running_reported` count fresh workers only: a
    /// stale advertisement is a record, not current capacity, and
    /// must not mask `queued-no-claimable-worker`.
    pub(crate) can_claim: u64,
    pub(crate) vetoed: u64,
    pub(crate) governed: u64,
    pub(crate) frozen: u64,
    /// The fresh advertisements' own sum, which may disagree with
    /// `jobs.by_state.running`; `_reported` is the honesty.
    pub(crate) running_reported: u64,
    pub(crate) capacity_fresh: Capacity,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) allocated_fresh_cpu_millicores: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) allocated_fresh_memory_bytes: Option<u64>,
    pub(crate) items: Vec<WorkerItem>,
    pub(crate) items_omitted: u64,
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Storage {
    pub(crate) status: String,
    pub(crate) kind: String,
    pub(crate) object_count: Option<u64>,
    pub(crate) object_bytes: Option<u64>,
    pub(crate) log_bytes: Option<u64>,
    pub(crate) bulk_bytes: Option<u64>,
    pub(crate) cap_bytes: Option<u64>,
    pub(crate) gc_mode: String,
    /// No GC timestamps exist in either backend; never invented.
    pub(crate) gc_last_run_ms: Option<u64>,
    pub(crate) reason: Option<String>,
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub(crate) struct Limits {
    pub(crate) lease_ms: Option<u64>,
    pub(crate) worker_stale_ms: Option<u64>,
    pub(crate) protected_after_ms: Option<u64>,
    pub(crate) max_queued_jobs: Option<u64>,
    pub(crate) max_active_per_submitter: Option<u64>,
    pub(crate) retain_terminal_jobs: Option<u64>,
    pub(crate) log_cap_bytes: Option<u64>,
    pub(crate) artifact_cap_bytes: Option<u64>,
    pub(crate) upload_quota_files: Option<u64>,
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Images {
    pub(crate) pinned_profiles: Option<u64>,
    /// `not-probed`: presence is `doctor`'s per-profile job, and a
    /// runtime-wide listing is what the image seam forbids.
    pub(crate) presence: String,
    /// `unwired`: no runtime adapter calls image GC yet.
    pub(crate) gc: String,
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct GovernorLimits {
    pub(crate) cpu_floor_percent: u64,
    pub(crate) cpu_ceiling_percent: u64,
    pub(crate) memory_floor_percent: u64,
    pub(crate) memory_ceiling_percent: u64,
    pub(crate) idle_after_secs: u64,
    pub(crate) poll_ms: u64,
    pub(crate) pids_per_job: u64,
}

/// The configured local governor: config limits always, published
/// fields only when `governor.json` was readable (else `null`, with
/// `status` naming why). Cgroup paths never leave that file.
#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct LocalGovernor {
    pub(crate) configured: bool,
    pub(crate) status: String,
    pub(crate) age_ms: Option<u64>,
    pub(crate) stale: Option<bool>,
    pub(crate) profile: String,
    pub(crate) state: Option<String>,
    pub(crate) presence: Option<String>,
    pub(crate) cpu_percent: Option<u64>,
    pub(crate) memory_percent: Option<u64>,
    pub(crate) envelope_cpu_millicores: Option<u64>,
    pub(crate) envelope_memory_bytes: Option<u64>,
    pub(crate) frozen: Option<bool>,
    pub(crate) memory_shedding: Option<bool>,
    pub(crate) external_cpu_percent: Option<u64>,
    pub(crate) disk_quota: Option<String>,
    pub(crate) reason: Option<String>,
    pub(crate) limits: GovernorLimits,
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Local {
    pub(crate) status: String,
    pub(crate) vetoed: Option<bool>,
    /// `unknown`: nothing publishes worker-process liveness; a fresh
    /// governor file proves a recent governor publish only.
    pub(crate) worker_process: String,
    pub(crate) profiles: Option<u64>,
    pub(crate) executor_kinds: Vec<String>,
    pub(crate) images: Images,
    pub(crate) governor: Option<LocalGovernor>,
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Tray {
    pub(crate) icon: String,
    pub(crate) summary: String,
    /// Read-only ids only, no argv or paths: the tray maps them to
    /// its own configured commands.
    pub(crate) actions: Vec<String>,
}

// The rollups and scans below belong to the backends that hold
// the records, the reference server and HTCondor. A Windows client
// only ever receives their answers, so it builds the snapshot and
// the closing rules and leaves the counting where the records are.

/// Job counts at each job's effective state (the caller decides what
/// effective means; the reference counts an expired lease where the
/// sweep would put it, without writing it).
#[cfg(not(windows))]
pub(crate) fn jobs_rollup(
    rows: &[(&Job, &str)],
    now: u64,
    protected_queued: Option<u64>,
    unreconciled_expired: Option<u64>,
    unconfirmed: Option<u64>,
) -> Jobs {
    let mut j = Jobs {
        total: rows.len() as u64,
        by_state: ByState::default(),
        by_class: ByClass::default(),
        oldest_queued_age_ms: None,
        protected_queued,
        unreconciled_expired,
        unconfirmed,
    };
    for (job, state) in rows {
        match *state {
            "queued" => j.by_state.queued += 1,
            "running" => j.by_state.running += 1,
            "succeeded" => j.by_state.succeeded += 1,
            "failed" => j.by_state.failed += 1,
            "could_not_run" => j.by_state.could_not_run += 1,
            "cancelled" => j.by_state.cancelled += 1,
            _ => j.by_state.aborted += 1,
        }
        let class = match job.spec.class.as_str() {
            "ci" => &mut j.by_class.ci,
            "benchmark" => &mut j.by_class.benchmark,
            "batch" => &mut j.by_class.batch,
            "soak" => &mut j.by_class.soak,
            _ => &mut j.by_class.backfill,
        };
        match *state {
            "queued" => {
                class.queued += 1;
                let age = now.saturating_sub(job.submitted_ms);
                j.oldest_queued_age_ms = Some(j.oldest_queued_age_ms.unwrap_or(0).max(age));
            }
            "running" => class.running += 1,
            _ => {}
        }
    }
    j
}

/// The governor state machine's states; anything else a worker
/// token (or a buggy server) wrote is not submitter-visible text.
fn governor_state(s: &str) -> Option<&'static str> {
    [
        "frozen",
        "foreground",
        "unknown-hold",
        "unknown-floor",
        "idle-wait",
        // A capacity ad carries the band alone (`active` included),
        // never the probe detail behind it.
        "active",
        "ramping",
        "ceiling",
        "cap-failed",
    ]
    .into_iter()
    .find(|k| *k == s)
}
fn governor_presence(s: &str) -> Option<&'static str> {
    ["present", "idle", "absent", "unknown"]
        .into_iter()
        .find(|k| *k == s)
}

/// One closed code for a governor reason, from farmd's own prefix
/// only; the raw text is dropped. Genuine reasons carry exactly the
/// forbidden material (a probe file's path, a command probe's argv
/// and stderr, a JSON probe's free text, a cap failure's cgroup
/// path), so truncation is not a fix. A code already closed by the
/// server passes through, so the client may re-close a wire reply.
fn governor_reason_code(state: &str, reason: &str) -> &'static str {
    const CODES: [&str; 12] = [
        "capacity-ad",
        "startup-at-floor",
        "present",
        "probe-unknown",
        "absent-idle-refused",
        "idle-wait",
        "idle",
        "ramp-pending",
        "ramp-blocked-external-cpu",
        "ramp-stepped",
        "cap-failed",
        "unknown",
    ];
    if state == "cap-failed" {
        // The reason there is the raw cap/freeze error itself.
        "cap-failed"
    } else if let Some(code) = CODES.into_iter().find(|k| *k == reason) {
        code
    } else if reason == "capacity ad" {
        "capacity-ad"
    } else if reason == "startup at floor" {
        "startup-at-floor"
    } else if reason.starts_with("present: ") {
        "present"
    } else if reason.starts_with("probe unknown x") {
        "probe-unknown"
    } else if reason == "no session and absent-idle refused" {
        "absent-idle-refused"
    } else if reason.starts_with("ramp_blocked=external_cpu ") {
        "ramp-blocked-external-cpu"
    } else if reason.starts_with("idle ") && reason.ends_with(", next step pending") {
        "ramp-pending"
    } else if reason.starts_with("idle ") && reason.contains("s, stepped to ") {
        "ramp-stepped"
    } else if reason.starts_with("idle ") && reason.contains("s of ") {
        "idle-wait"
    } else if reason.starts_with("idle ") {
        "idle"
    } else {
        "unknown"
    }
}

/// Close every free-text field of one level in place, whether it was
/// just built from an advertisement or arrived over the wire from a
/// pinned-but-buggy server.
fn close_level(g: &mut GovernorLevel) {
    g.reason = governor_reason_code(&g.state, &g.reason).into();
    g.state = governor_state(&g.state).unwrap_or("unknown").into();
    g.presence = governor_presence(&g.presence).unwrap_or("unknown").into();
    if !matches!(
        g.profile.as_str(),
        "devserver" | "desktop" | "dedicated" | "server"
    ) {
        g.profile = "unknown".into();
    }
    if !matches!(g.disk_quota.as_str(), "none" | "ext4-image") {
        g.disk_quota = "unknown".into();
    }
    if g.band_source
        .as_deref()
        .is_some_and(|s| !matches!(s, "governor" | "fallback"))
        || g.band_source.is_some() != g.band_observed_secs.is_some()
    {
        g.band_source = None;
        g.band_observed_secs = None;
    }
}

#[cfg(not(windows))]
fn level(g: &GovernorAd) -> GovernorLevel {
    let mut out = GovernorLevel {
        profile: g.profile.clone(),
        state: g.state.clone(),
        presence: g.presence.clone(),
        cpu_percent: g.cpu_percent,
        memory_percent: g.memory_percent,
        envelope_cpu_millicores: g.envelope_cpu_millicores,
        envelope_memory_bytes: g.envelope_memory_bytes,
        frozen: g.frozen,
        memory_shedding: g.memory_shedding,
        external_cpu_percent: g.external_cpu_percent,
        disk_quota: g.disk_quota.clone(),
        reason: g.reason.clone(),
        band_source: g.band_source.clone(),
        band_observed_secs: g.band_observed_secs,
    };
    close_level(&mut out);
    out
}

/// Worker counts and capped items, shared by both backends so they
/// cannot drift. Items are fresh first, then id.
#[cfg(not(windows))]
pub(crate) fn workers_rollup(
    records: &[WorkerRecord],
    now: u64,
    fresh: impl Fn(&WorkerRecord) -> bool,
) -> Workers {
    let mut w = Workers {
        total: records.len() as u64,
        fresh: 0,
        stale: 0,
        can_claim: 0,
        vetoed: 0,
        governed: 0,
        frozen: 0,
        running_reported: 0,
        capacity_fresh: Capacity::default(),
        allocated_fresh_cpu_millicores: None,
        allocated_fresh_memory_bytes: None,
        items: Vec::new(),
        items_omitted: 0,
    };
    let mut rows: Vec<(&WorkerRecord, bool)> = records.iter().map(|r| (r, fresh(r))).collect();
    rows.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.id.cmp(&b.0.id)));
    for (r, is_fresh) in &rows {
        let ad = &r.ad;
        if *is_fresh {
            w.fresh += 1;
            w.can_claim += u64::from(ad.can_claim);
            w.vetoed += u64::from(ad.vetoed);
            w.governed += u64::from(ad.governor.is_some());
            w.frozen += u64::from(ad.governor.as_ref().is_some_and(|g| g.frozen));
            w.running_reported = w.running_reported.saturating_add(ad.running);
            let c = &mut w.capacity_fresh;
            c.slots = c.slots.saturating_add(ad.slots);
            c.cpu_millicores = c.cpu_millicores.saturating_add(ad.millicores());
            c.free_cpu_millicores = c.free_cpu_millicores.saturating_add(ad.free_millicores());
            c.memory_bytes = c.memory_bytes.saturating_add(ad.memory_bytes);
            c.free_memory_bytes = c.free_memory_bytes.saturating_add(ad.free_memory_bytes);
            c.disk_bytes = c.disk_bytes.saturating_add(ad.disk_bytes);
            c.free_disk_bytes = c.free_disk_bytes.saturating_add(ad.free_disk_bytes);
        } else {
            w.stale += 1;
        }
    }
    w.items_omitted = (rows.len().saturating_sub(WORKER_ITEMS_CAP)) as u64;
    w.items = rows
        .iter()
        .take(WORKER_ITEMS_CAP)
        .map(|(r, is_fresh)| WorkerItem {
            id: r.id.clone(),
            age_ms: now.saturating_sub(r.last_seen_ms),
            stale: !is_fresh,
            can_claim: r.ad.can_claim,
            vetoed: r.ad.vetoed,
            slots: r.ad.slots,
            running: r.ad.running,
            cpu_millicores: r.ad.millicores(),
            free_cpu_millicores: r.ad.free_millicores(),
            memory_bytes: r.ad.memory_bytes,
            free_memory_bytes: r.ad.free_memory_bytes,
            disk_bytes: r.ad.disk_bytes,
            free_disk_bytes: r.ad.free_disk_bytes,
            governor: r.ad.governor.as_ref().map(level),
            gpu_memory_bytes: r.ad.gpu_memory_bytes,
            free_gpu_memory_bytes: r.ad.free_gpu_memory_bytes,
            budget_percent: r.ad.budget_percent,
            budget_reason: r.ad.budget_reason.clone(),
            mode_offer: r.ad.mode_offer.clone(),
            cuda_probe_status: r.ad.cuda_probe_status.clone(),
        })
        .collect();
    w
}

// Tests on either platform need an unavailable section to feed
// the client's snapshot, so this one outlives the scans.
#[cfg(any(not(windows), test))]
fn storage_unavailable(kind: &str, cap: Option<u64>, gc: &str, reason: &str) -> Storage {
    Storage {
        status: "unavailable".into(),
        kind: kind.into(),
        object_count: None,
        object_bytes: None,
        log_bytes: None,
        bulk_bytes: None,
        cap_bytes: cap,
        gc_mode: gc.into(),
        gc_last_run_ms: None,
        reason: Some(reason.into()),
    }
}

/// Storage a submitter may not see; expected, so `finish` names no
/// problem for it.
#[cfg(not(windows))]
pub(crate) fn storage_admin_only() -> Storage {
    storage_unavailable(
        "reference-blobs",
        None,
        "opportunistic-in-transactions",
        "admin-only",
    )
}

/// The HTCondor health deadline, checked inside every loop it
/// bounds (records, storage, ads), not merely between them: a check
/// after an uncapped scan only renames the overrun. `None` is an
/// ordinary, non-health caller. One capped read or directory step
/// can still block in the kernel; no loop here can.
#[cfg(not(windows))]
pub(crate) fn check_deadline(deadline: Option<Instant>, what: &str) -> Result<(), String> {
    match deadline {
        Some(d) if Instant::now() >= d => {
            Err(format!("scheduler-timeout: health deadline spent {what}"))
        }
        _ => Ok(()),
    }
}

/// Flat directory scan, entry-capped per section: past the cap the
/// section is unavailable by name, never a truncated count presented
/// as whole. Regular files only (orphans and crash temps included —
/// they hold quota until a transaction collects them).
#[cfg(not(windows))]
pub(crate) fn storage_scan(
    kind: &str,
    objects: &Path,
    logs: &Path,
    cap_bytes: Option<u64>,
    gc_mode: &str,
    deadline: Option<Instant>,
) -> Result<Storage, String> {
    storage_scan_capped(
        kind,
        objects,
        logs,
        cap_bytes,
        gc_mode,
        STORAGE_SCAN_CAP,
        deadline,
    )
}

#[cfg(not(windows))]
fn storage_scan_capped(
    kind: &str,
    objects: &Path,
    logs: &Path,
    cap_bytes: Option<u64>,
    gc_mode: &str,
    cap: u64,
    deadline: Option<Instant>,
) -> Result<Storage, String> {
    let mut sections = Vec::new();
    for dir in [objects, logs] {
        check_deadline(deadline, "scanning storage")?;
        let (mut entries, mut files, mut bytes) = (0u64, 0u64, 0u64);
        for e in std::fs::read_dir(dir).map_err(|e| format!("storage-scan: {e}"))? {
            check_deadline(deadline, "scanning storage")?;
            let e = e.map_err(|e| format!("storage-scan: {e}"))?;
            entries += 1;
            if entries > cap {
                return Ok(storage_unavailable(
                    kind,
                    cap_bytes,
                    gc_mode,
                    "storage-scan-cap",
                ));
            }
            // A file unlinked between listing and stat (HTCondor
            // takes no lock) is simply not in this snapshot.
            if let Ok(m) = e.metadata() {
                if m.is_file() {
                    files += 1;
                    bytes = bytes.saturating_add(m.len());
                }
            }
        }
        sections.push((files, bytes));
    }
    let ((object_count, object_bytes), (_, log_bytes)) = (sections[0], sections[1]);
    Ok(Storage {
        status: "ok".into(),
        kind: kind.into(),
        object_count: Some(object_count),
        object_bytes: Some(object_bytes),
        log_bytes: Some(log_bytes),
        bulk_bytes: Some(object_bytes.saturating_add(log_bytes)),
        cap_bytes,
        gc_mode: gc_mode.into(),
        gc_last_run_ms: None,
        reason: None,
    })
}

/// Governor publish staleness, one rule for `governor status` and
/// health: three missed polls plus a second of slack.
#[cfg(not(windows))]
pub(crate) fn governor_stale(age_ms: u64, poll_ms: u64) -> bool {
    age_ms > poll_ms.saturating_mul(3).saturating_add(1000)
}

/// `governor.json` as published. Unknown fields (cgroup paths, bases)
/// are dropped here, never carried through.
#[derive(Deserialize)]
#[cfg(not(windows))]
struct Published {
    profile: String,
    state: String,
    presence: String,
    source: String,
    cpu_percent: u64,
    memory_percent: u64,
    envelope_cpu_millicores: u64,
    envelope_memory_bytes: u64,
    frozen: bool,
    memory_shedding: bool,
    external_cpu_percent: u64,
    disk_quota: String,
    reason: String,
    published_ms: u64,
}

#[cfg(not(windows))]
fn local_governor(cfg: &WorkerConfig, now: u64) -> Result<Option<LocalGovernor>, String> {
    let Some(g) = &cfg.governor else {
        return Ok(None);
    };
    let r = g.resolve()?;
    let mut out = LocalGovernor {
        configured: true,
        status: "missing".into(),
        age_ms: None,
        stale: None,
        profile: r.profile.clone(),
        state: None,
        presence: None,
        cpu_percent: None,
        memory_percent: None,
        envelope_cpu_millicores: None,
        envelope_memory_bytes: None,
        frozen: None,
        memory_shedding: None,
        external_cpu_percent: None,
        disk_quota: None,
        reason: None,
        limits: GovernorLimits {
            cpu_floor_percent: r.cpu_floor,
            cpu_ceiling_percent: r.cpu_ceiling,
            memory_floor_percent: r.memory_floor,
            memory_ceiling_percent: r.memory_ceiling,
            idle_after_secs: r.idle_after_secs,
            poll_ms: r.poll_ms,
            pids_per_job: r.pids_per_job,
        },
    };
    // Only the already-published file: never a presence probe and
    // never doctor, either of which may shell out on a poll.
    let mut bytes = Vec::new();
    match std::fs::File::open(cfg.state_dir.join("governor.json")) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Some(out)),
        Err(_) => {
            out.status = "corrupt".into();
            return Ok(Some(out));
        }
        Ok(f) => {
            if f.take(64 * 1024 + 1).read_to_end(&mut bytes).is_err() || bytes.len() > 64 * 1024 {
                out.status = "corrupt".into();
                return Ok(Some(out));
            }
        }
    }
    let published: Option<Published> =
        serde_json::from_slice(&bytes).ok().filter(|p: &Published| {
            p.profile == r.profile
                && p.published_ms > 0
                && p.cpu_percent <= 100
                && p.memory_percent <= 100
                && p.external_cpu_percent <= 100
                && matches!(p.disk_quota.as_str(), "none" | "ext4-image")
                && bounded(&p.state, 64)
                && bounded(&p.presence, 64)
                && bounded(&p.source, 64)
                && bounded(&p.reason, 512)
        });
    let Some(p) = published else {
        out.status = "corrupt".into();
        return Ok(Some(out));
    };
    let age = now.saturating_sub(p.published_ms);
    let stale = governor_stale(age, r.poll_ms);
    out.status = if stale { "stale" } else { "ok" }.into();
    out.age_ms = Some(age);
    out.stale = Some(stale);
    // Whitelisted or null, and a closed reason code below: the
    // published file's free text names probe paths and stderr.
    out.state = governor_state(&p.state).map(str::to_string);
    out.presence = governor_presence(&p.presence).map(str::to_string);
    out.cpu_percent = Some(p.cpu_percent);
    out.memory_percent = Some(p.memory_percent);
    out.envelope_cpu_millicores = Some(p.envelope_cpu_millicores);
    out.envelope_memory_bytes = Some(p.envelope_memory_bytes);
    out.frozen = Some(p.frozen);
    out.memory_shedding = Some(p.memory_shedding);
    out.external_cpu_percent = Some(p.external_cpu_percent);
    out.disk_quota = Some(p.disk_quota);
    out.reason = Some(governor_reason_code(&p.state, &p.reason).into());
    Ok(Some(out))
}

/// The local half: two small file reads, no subprocess. Without a
/// config, exactly `not-configured` and no problem, which is the
/// only shape a Windows client ever sends here.
pub(crate) fn local_snapshot(cfg: Option<&WorkerConfig>, now: u64) -> Result<Local, String> {
    let images = |pinned| Images {
        pinned_profiles: pinned,
        presence: "not-probed".into(),
        gc: "unwired".into(),
    };
    let Some(cfg) = cfg else {
        return Ok(Local {
            status: "not-configured".into(),
            vetoed: None,
            worker_process: "unknown".into(),
            profiles: None,
            executor_kinds: Vec::new(),
            images: images(None),
            governor: None,
        });
    };
    // A Windows client refuses a worker config before parsing
    // one, so it arrives here with nothing and takes the branch
    // above. The signature stays shared all the same, and a config
    // that somehow reached this side would report no governor, no
    // executor kinds, and an unknown pinned count rather than
    // facts its type doesn't hold.
    #[cfg(not(windows))]
    let governor = local_governor(cfg, now)?;
    #[cfg(windows)]
    let governor: Option<LocalGovernor> = {
        let _ = now;
        None
    };
    let degraded = governor
        .as_ref()
        .is_some_and(|g| g.status != "ok" || g.memory_shedding == Some(true));
    #[cfg(not(windows))]
    let executor_kinds: Vec<String> = cfg
        .profiles
        .values()
        .map(|p| p.executor.kind.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    #[cfg(windows)]
    let executor_kinds: Vec<String> = Vec::new();
    #[cfg(not(windows))]
    let pinned = Some(
        cfg.profiles
            .values()
            .filter(|p| p.executor.image.is_some())
            .count() as u64,
    );
    #[cfg(windows)]
    let pinned: Option<u64> = None;
    Ok(Local {
        status: if degraded { "degraded" } else { "ok" }.into(),
        vetoed: Some(cfg.veto_file.as_ref().is_some_and(|p| p.exists())),
        worker_process: "unknown".into(),
        profiles: Some(cfg.profiles.len() as u64),
        executor_kinds,
        images: images(pinned),
        governor,
    })
}

/// One named code for a failed backend fetch, from the error's
/// farmd-authored prefix only; the raw text is dropped.
pub(crate) fn error_code(e: &str) -> &'static str {
    let has = |ps: &[&str]| ps.iter().any(|p| e.starts_with(p));
    if e.starts_with("unknown-verb: health") {
        "backend-health-unsupported"
    } else if has(&["scheduler-timeout"]) {
        "scheduler-timeout"
    } else if has(&["scheduler-protocol"]) {
        "scheduler-protocol"
    } else if has(&["scheduler-unreachable", "scheduler-unavailable"]) {
        "scheduler-unreachable"
    } else if has(&["state-absent"]) {
        "state-absent"
    } else if has(&["records-scan-cap"]) {
        "records-scan-cap"
    } else if has(&["busy:", "transaction-lock-timeout"]) {
        "backend-busy"
    } else if has(&["corrupt-record"]) {
        "backend-corrupt"
    } else if has(&[
        "bad-token",
        "missing-token",
        "wrong-role",
        "server-auth",
        "token-file",
        "token file",
    ]) {
        "backend-auth"
    } else if e.contains("overall deadline")
        || e.contains("connect deadline")
        || e.contains("timed out")
        || e.contains("Timed out")
    {
        "backend-timeout"
    } else if has(&[
        "connect",
        "empty connection",
        "unix-socket",
        "https-unavailable",
    ]) {
        "backend-unreachable"
    } else {
        "backend-error"
    }
}

/// Assemble one snapshot and its exit code (0 ok, 2 degraded, 3
/// unavailable). A failed fetch keeps every key, nulls the backend
/// sections, and still carries `local`, so a donor tray shows its
/// governor while the server is down.
pub(crate) fn snapshot(
    now: u64,
    kind: &str,
    sections: Result<BackendSections, String>,
    local: Local,
) -> (Health, i32) {
    let (backend, jobs, workers, storage, limits, problems) = match sections {
        Ok(mut s) => {
            // Re-close the wire: a pinned-but-buggy server's governor
            // free text must not reach the tray either. Counts are
            // still its word within the response cap, and `finish`
            // adds them saturating rather than trusting them.
            for item in &mut s.workers.items {
                if let Some(g) = &mut item.governor {
                    close_level(g);
                }
                if item
                    .budget_reason
                    .as_deref()
                    .is_some_and(|r| !crate::tray::valid_budget_reason(r))
                {
                    item.budget_reason = None;
                }
                if item.budget_percent.is_some_and(|p| p > 100) {
                    item.budget_percent = None;
                }
                if item
                    .cuda_probe_status
                    .as_deref()
                    .is_some_and(|s| !crate::shared::valid_cuda_probe_status(s))
                {
                    item.cuda_probe_status = None;
                }
            }
            (
                s.backend,
                Some(s.jobs),
                Some(s.workers),
                Some(s.storage),
                s.limits,
                Vec::new(),
            )
        }
        Err(e) => {
            let code = error_code(&e);
            (
                Backend {
                    kind: kind.into(),
                    reachable: false,
                    version: None,
                    wire: None,
                    started_ms: None,
                    uptime_ms: None,
                    scope: None,
                    snapshot: None,
                    jobs_freshness: None,
                },
                None,
                None,
                None,
                None,
                vec![Problem {
                    code: code.into(),
                    severity: "unavailable".into(),
                    detail: format!("backend snapshot unavailable: {code}"),
                }],
            )
        }
    };
    let mut h = Health {
        schema: HEALTH_SCHEMA.into(),
        generated_ms: now,
        status: String::new(),
        problems,
        client: Client {
            version: env!("CARGO_PKG_VERSION").into(),
            commit: option_env!("FARMD_SOURCE_COMMIT")
                .filter(|c| !c.is_empty())
                .map(str::to_string),
        },
        backend,
        jobs,
        workers,
        storage,
        limits,
        local,
        tray: Tray {
            icon: String::new(),
            summary: String::new(),
            actions: Vec::new(),
        },
    };
    let code = finish(&mut h);
    (h, code)
}

/// Problems, status, tray, and exit code in one place, so two trays
/// cannot disagree. Intentional or permanent states are not problems
/// (they would pin the tray amber forever): stale records beside a
/// fresh worker, vetoed or frozen workers, retained failed history,
/// admin-only storage, unwired image GC, terminal-only HTCondor
/// records.
fn finish(h: &mut Health) -> i32 {
    let mut add = |code: &str, severity: &str, detail: String| {
        h.problems.push(Problem {
            code: code.into(),
            severity: severity.into(),
            detail: truncate_str(&detail, 160),
        });
    };
    if let (Some(j), Some(w)) = (&h.jobs, &h.workers) {
        let (queued, running) = (j.by_state.queued, j.by_state.running);
        // A computer that only uses the farm has no worker to be missing.
        let no_worker_here =
            w.total == 0 && matches!(h.backend.scope.as_deref(), Some("client" | "worker"));
        if no_worker_here {
        } else if w.fresh == 0 {
            add(
                "no-fresh-workers",
                "degraded",
                format!("0 of {} workers fresh", w.total),
            );
        } else if queued > 0 && w.can_claim == 0 {
            add(
                "queued-no-claimable-worker",
                "degraded",
                format!("{queued} queued, 0 of {} fresh workers can claim", w.fresh),
            );
        }
        if j.protected_queued.is_some_and(|n| n > 0) {
            add(
                "protected-jobs-waiting",
                "degraded",
                format!("{} protected jobs queued", j.protected_queued.unwrap()),
            );
        }
        if let Some(s) = &h.storage {
            if let (Some(bulk), Some(cap)) = (s.bulk_bytes, s.cap_bytes) {
                if cap > 0 && u128::from(bulk) * 100 >= u128::from(cap) * 90 {
                    add(
                        "storage-near-cap",
                        "degraded",
                        format!("storage {bulk} of {cap} bytes"),
                    );
                }
            }
            if s.reason.as_deref() == Some("storage-scan-cap") {
                add(
                    "storage-scan-cap",
                    "degraded",
                    format!("storage scan past {STORAGE_SCAN_CAP} entries in a section"),
                );
            }
        }
        if h.backend.kind == "htcondor" && queued.saturating_add(running) > 0 {
            add(
                "jobs-not-reconciled",
                "degraded",
                format!(
                    "{} non-terminal jobs as last reconciled",
                    queued.saturating_add(running)
                ),
            );
        }
        if j.unconfirmed.is_some_and(|n| n > 0) {
            add(
                "unconfirmed-submissions",
                "degraded",
                format!("{} submissions unconfirmed", j.unconfirmed.unwrap()),
            );
        }
    }
    if let Some(g) = &h.local.governor {
        match g.status.as_str() {
            "stale" | "missing" | "corrupt" => add(
                &format!("local-governor-{}", g.status),
                "degraded",
                format!("configured local governor is {}", g.status),
            ),
            _ => {}
        }
        if g.memory_shedding == Some(true) {
            add(
                "local-memory-shedding",
                "degraded",
                "local governor is shedding memory".into(),
            );
        }
    }
    if h.workers.as_ref().is_some_and(|w| w.items_omitted > 0) {
        let n = h.workers.as_ref().unwrap().items_omitted;
        add(
            "workers-truncated",
            "info",
            format!("{n} worker items omitted past {WORKER_ITEMS_CAP}"),
        );
    }
    let severity = |s: &str| h.problems.iter().find(|p| p.severity == s);
    h.status = if severity("unavailable").is_some() {
        "unavailable"
    } else if severity("degraded").is_some() {
        "degraded"
    } else {
        "ok"
    }
    .into();
    let mut actions = vec!["refresh".to_string(), "view-queue".to_string()];
    if h.local.status != "not-configured" {
        actions.push("run-doctor".into());
    }
    h.tray = if h.status == "unavailable" {
        Tray {
            icon: "down".into(),
            summary: format!("farmd: {}", severity("unavailable").unwrap().code),
            actions,
        }
    } else {
        let (j, w) = (h.jobs.as_ref().unwrap(), h.workers.as_ref().unwrap());
        let queued = j.by_state.queued;
        // Submitter-scoped job rows can be empty while fresh workers report
        // running work. The summary can include that count without widening
        // the returned job rows or per-state counters.
        let running = j.by_state.running.max(w.running_reported);
        let busy = queued.saturating_add(running) > 0;
        let activity = match (queued, running) {
            (0, 0) => "idle".into(),
            (0, 1) => "running 1 job".into(),
            (0, n) => format!("running {n} jobs"),
            (n, 0) => format!("{n} queued"),
            (n, 1) => format!("running 1 job, {n} queued"),
            (n, m) => format!("running {m} jobs, {n} queued"),
        };
        let mut summary = format!(
            "farmd: {activity}, {} of {} workers online",
            w.fresh, w.total
        );
        if let Some(p) = severity("degraded") {
            summary.push_str(&format!("; {}", p.code));
        }
        Tray {
            icon: if h.status == "degraded" {
                "degraded"
            } else if busy {
                "busy"
            } else {
                "idle"
            }
            .into(),
            summary,
            actions,
        }
    };
    match h.status.as_str() {
        "unavailable" => 3,
        "degraded" => 2,
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(not(windows))]
    fn worker(id: &str, last_seen_ms: u64, can_claim: bool) -> WorkerRecord {
        WorkerRecord {
            id: id.into(),
            last_seen_ms,
            ad: Advertisement {
                labels: vec![],
                profiles: vec![ProfileAd {
                    name: "p".into(),
                    classes: vec!["ci".into()],
                    placements: vec!["foreground".into()],
                    network: "none".into(),
                    limits: crate::shared::LIMITS_CGROUP.into(),
                    tokens: vec![],
                    image_ready: true,
                    holds: None,
                    manifest: None,
                }],
                allowed_submitters: vec![],
                submitter_limits: Default::default(),
                pause_note: None,
                slots: 1,
                cpus: 2,
                memory_bytes: 10,
                disk_bytes: 20,
                free_cpus: 2,
                free_memory_bytes: 10,
                free_disk_bytes: 20,
                running: 0,
                vetoed: false,
                can_claim,
                cpu_millicores: 0,
                free_cpu_millicores: 0,
                governor: None,
                data_tier: None,
                soak: None,
                gpu_memory_bytes: None,
                free_gpu_memory_bytes: None,
                budget_percent: None,
                budget_reason: None,
                mode_offer: None,
                gpu_tflops: None,
                gpu_model: None,
                net_zone: None,
                cas_peer_url: None,
                cuda_probe_status: None,
                oci_runner: None,
                cached_oci_digests: vec![],
                self_report: None,
                utilization: None,
                image: None,
            },
        }
    }

    #[test]
    fn error_codes_drop_the_raw_text() {
        for (raw, code) in [
            ("unknown-verb: health", "backend-health-unsupported"),
            ("busy: connection pool full", "backend-busy"),
            ("transaction-lock-timeout: x", "backend-busy"),
            (
                "https-unavailable: /wire answered HTTP 502, the farm server is away",
                "backend-unreachable",
            ),
            ("wrong-role: w is worker", "backend-auth"),
            ("token-file-mode: /secret 644", "backend-auth"),
            (
                "token-file-permissions: C:\\secret grants S-1-1-0",
                "backend-auth",
            ),
            (
                "token-file-unreadable: C:\\secret: Windows error 5",
                "backend-auth",
            ),
            ("token file /secret: nope", "backend-auth"),
            ("server-auth: bad proof", "backend-auth"),
            ("corrupt-record: /state/x", "backend-corrupt"),
            ("connect 127.0.0.1:1: refused", "backend-unreachable"),
            // A Windows client pointed at a socket goes red, which
            // is why that refusal keeps this prefix.
            (
                "unix-socket-unsupported: unix:/run/farmd.sock",
                "backend-unreachable",
            ),
            ("read header: overall deadline", "backend-timeout"),
            ("connect x: Connection timed out", "backend-timeout"),
            ("scheduler-timeout: condor_status", "scheduler-timeout"),
            ("scheduler-unavailable: condor_q", "scheduler-unreachable"),
            ("scheduler-protocol: JSON", "scheduler-protocol"),
            ("state-absent: x", "state-absent"),
            ("records-scan-cap: 200001", "records-scan-cap"),
            ("malformed response: /path", "backend-error"),
        ] {
            assert_eq!(error_code(raw), code, "{raw}");
        }
    }

    #[cfg(not(windows))]
    #[test]
    fn workers_cap_and_fresh_only_counts() {
        let mut records: Vec<_> = (0..65)
            .map(|i| worker(&format!("w{i:02}"), 1000, true))
            .collect();
        // A stale claimable ad is a record, not capacity.
        records[0].last_seen_ms = 0;
        let w = workers_rollup(&records, 1000, |r| r.last_seen_ms == 1000);
        assert_eq!((w.total, w.fresh, w.stale, w.can_claim), (65, 64, 1, 64));
        assert_eq!((w.items.len(), w.items_omitted), (64, 1));
        assert!(w.items.iter().all(|i| !i.stale), "fresh first");
        assert_eq!(w.capacity_fresh.cpu_millicores, 64 * 2000);
    }

    #[cfg(not(windows))]
    #[test]
    fn storage_scan_cap_is_named_not_truncated() {
        let dir = std::env::temp_dir().join(format!("farmd-health-scan-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for d in ["objects", "logs"] {
            std::fs::create_dir_all(dir.join(d)).unwrap();
        }
        for i in 0..3 {
            std::fs::write(dir.join("objects").join(format!("o{i}")), b"xx").unwrap();
        }
        let ok = storage_scan_capped(
            "k",
            &dir.join("objects"),
            &dir.join("logs"),
            Some(100),
            "none",
            3,
            None,
        )
        .unwrap();
        assert_eq!((ok.object_count, ok.bulk_bytes), (Some(3), Some(6)));
        let capped = storage_scan_capped(
            "k",
            &dir.join("objects"),
            &dir.join("logs"),
            Some(100),
            "none",
            2,
            None,
        )
        .unwrap();
        assert_eq!(capped.status, "unavailable");
        assert_eq!(capped.reason.as_deref(), Some("storage-scan-cap"));
        assert_eq!((capped.object_count, capped.bulk_bytes), (None, None));
        // A spent deadline aborts the scan itself, by timeout code.
        let spent = storage_scan_capped(
            "k",
            &dir.join("objects"),
            &dir.join("logs"),
            Some(100),
            "none",
            3,
            Some(Instant::now()),
        )
        .err()
        .unwrap();
        assert_eq!(error_code(&spent), "scheduler-timeout", "{spent}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn governor_reasons_close_to_codes() {
        for (state, raw, code) in [
            ("foreground", "startup at floor", "startup-at-floor"),
            ("foreground", "present: /CANARY argv stderr", "present"),
            (
                "unknown-floor",
                "probe unknown x3: /CANARY/probe unreadable",
                "probe-unknown",
            ),
            (
                "foreground",
                "no session and absent-idle refused",
                "absent-idle-refused",
            ),
            ("idle-wait", "idle 12s of 300s", "idle-wait"),
            ("ceiling", "idle 900s", "idle"),
            ("ramping", "idle 900s, next step pending", "ramp-pending"),
            (
                "ramping",
                "ramp_blocked=external_cpu 40% over 15%",
                "ramp-blocked-external-cpu",
            ),
            ("ramping", "idle 900s, stepped to 45%/45%", "ramp-stepped"),
            // The cap reason is the raw cgroup error; state decides.
            (
                "cap-failed",
                "governor-cgroup: write /CANARY/cpu.max: nope",
                "cap-failed",
            ),
            ("ramping", "/CANARY free text", "unknown"),
            // Already closed by the server: re-closing is idempotent.
            ("unknown-floor", "probe-unknown", "probe-unknown"),
            ("active", "capacity ad", "capacity-ad"),
            ("active", "capacity-ad", "capacity-ad"),
        ] {
            assert_eq!(governor_reason_code(state, raw), code, "{raw}");
        }
        assert_eq!(governor_state("active"), Some("active"));
        assert_eq!(governor_state("CANARYstate"), None);
        assert_eq!(governor_presence("CANARYpresence"), None);
    }

    #[test]
    fn buggy_server_counts_saturate_and_governor_recloses() {
        let sections = BackendSections {
            backend: Backend {
                kind: "htcondor".into(),
                reachable: true,
                version: None,
                wire: None,
                started_ms: None,
                uptime_ms: None,
                scope: None,
                snapshot: None,
                jobs_freshness: None,
            },
            jobs: Jobs {
                total: u64::MAX,
                by_state: ByState {
                    queued: u64::MAX,
                    running: 5,
                    ..Default::default()
                },
                by_class: ByClass::default(),
                oldest_queued_age_ms: None,
                protected_queued: None,
                unreconciled_expired: None,
                unconfirmed: None,
            },
            workers: Workers {
                total: 1,
                fresh: 1,
                stale: 0,
                can_claim: 1,
                vetoed: 0,
                governed: 1,
                frozen: 0,
                running_reported: 0,
                capacity_fresh: Capacity::default(),
                allocated_fresh_cpu_millicores: None,
                allocated_fresh_memory_bytes: None,
                items: vec![WorkerItem {
                    id: "w1".into(),
                    age_ms: 0,
                    stale: false,
                    can_claim: true,
                    vetoed: false,
                    slots: 1,
                    running: 0,
                    cpu_millicores: 0,
                    free_cpu_millicores: 0,
                    memory_bytes: 0,
                    free_memory_bytes: 0,
                    disk_bytes: 0,
                    free_disk_bytes: 0,
                    governor: Some(GovernorLevel {
                        profile: "CANARYprofile".into(),
                        state: "CANARYstate".into(),
                        presence: "CANARYpresence".into(),
                        cpu_percent: 0,
                        memory_percent: 0,
                        envelope_cpu_millicores: 0,
                        envelope_memory_bytes: 0,
                        frozen: false,
                        memory_shedding: false,
                        external_cpu_percent: 0,
                        disk_quota: "CANARYquota".into(),
                        reason: "probe unknown x3: /CANARY/probe unreadable".into(),
                        band_source: Some("CANARYsource".into()),
                        band_observed_secs: Some(7),
                    }),
                    gpu_memory_bytes: None,
                    free_gpu_memory_bytes: None,
                    budget_percent: None,
                    budget_reason: None,
                    mode_offer: None,
                    cuda_probe_status: None,
                }],
                items_omitted: 0,
            },
            storage: storage_unavailable("htcondor-cas", None, "none", "storage-scan-cap"),
            limits: None,
        };
        let (h, code) = snapshot(
            0,
            "htcondor",
            Ok(sections),
            local_snapshot(None, 0).unwrap(),
        );
        assert_eq!(code, 2);
        let detail = &h
            .problems
            .iter()
            .find(|p| p.code == "jobs-not-reconciled")
            .unwrap()
            .detail;
        assert!(detail.starts_with(&u64::MAX.to_string()), "{detail}");
        let workers = h.workers.unwrap();
        let g = workers.items[0].governor.as_ref().unwrap();
        assert_eq!(
            (
                g.profile.as_str(),
                g.state.as_str(),
                g.presence.as_str(),
                g.disk_quota.as_str(),
                g.reason.as_str()
            ),
            ("unknown", "unknown", "unknown", "unknown", "probe-unknown")
        );
    }
}
