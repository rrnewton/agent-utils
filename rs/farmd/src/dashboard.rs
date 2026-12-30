//! `farmd dashboard`: a loopback page in the binary (#3105
//! farmd-tray-dashboard). The typed model wraps one
//! `farmd/health/v1` snapshot whole and adds only what health
//! lacks, Rust renders the HTML from that model, and a hand-rolled
//! HTTP server on `std::net::TcpListener` serves it with no new
//! dependency. See `ai_docs/plans/2026-12-15-farmd-tray-dashboard.md`.
//!
//! Loopback isn't a boundary: another local user can reach the
//! port, and so can a website in the donor's browser. The snapshot
//! therefore wants a per-process bearer token that travels in the
//! URL fragment (which browsers don't send), the Host header must
//! match the bound address exactly, and authentication happens
//! before the snapshot is touched, so an unauthenticated caller
//! can't make farmd poll its backend.

#[cfg(not(windows))]
use crate::doctor_storage::{storage_snapshot, storage_timeout};
use crate::health::Health;
use crate::policy::Share;
#[cfg(not(windows))]
use crate::shared::StorageSnapshot;
use crate::shared::WorkerConfig;
use crate::shared::{StorageFinding, StorageTier};
use crate::*;
use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
#[cfg(not(windows))]
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};

pub(crate) const DASHBOARD_SCHEMA: &str = "farmd/dashboard/v1";
/// Health's poll contract, owned by the server rather than the
/// page: tabs multiply, and a reload isn't a poll schedule.
pub(crate) const POLL_FLOOR: Duration = Duration::from_secs(5);
pub(crate) const POLL_CEILING: Duration = Duration::from_secs(60);
/// The only fetch failure the cache or a web surface ever holds: a
/// raw error routinely names a config path.
pub(crate) const SNAPSHOT_FAILED: &str = "dashboard-snapshot-failed";
/// One deadline for the whole request head, and a fresh one for the
/// response once it's been computed.
const HEAD_DEADLINE: Duration = Duration::from_secs(5);
const RESPONSE_DEADLINE: Duration = Duration::from_secs(5);
const HEAD_CAP: usize = 16 * 1024;
const CONNECTION_CAP: usize = 16;
/// How long one snapshot waits for doctor's storage probes. This
/// is separate from `--timeout-ms`, which bounds the backend: a
/// backend that spends its whole bound timing out mustn't also
/// spend the time this machine's own panels need, since those
/// panels are most of the point while it's down.
#[cfg(not(windows))]
const STORAGE_DEADLINE: Duration = Duration::from_secs(2);
/// How much unread input a close will drain, and for how long, so
/// a refusal isn't lost to the reset a close with unread bytes sends.
const DRAIN_CAP: usize = 64 * 1024;
const DRAIN_DEADLINE: Duration = Duration::from_millis(500);
const CSP: &str = "default-src 'none'; script-src 'self'; style-src 'self'; \
                   connect-src 'self'; img-src 'self'; base-uri 'none'; \
                   form-action 'none'; frame-ancestors 'none'";

#[derive(Clone, Default, Serialize, Deserialize)]
pub(crate) struct JobRow {
    pub(crate) id: String,
    pub(crate) label: String,
    pub(crate) profile: String,
    pub(crate) class: String,
    pub(crate) state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) worker: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) running_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) progress: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) why: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) cpu_millicores: Option<u64>,
    /// Memory the job reserved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) memory_bytes: Option<u64>,
    /// Whether the job asked for a GPU. `None` from an older server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) gpu: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) started_ms: Option<u64>,
    /// A reporting category, which older servers may send as a free-form label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) category: Option<String>,
}

/// `farmd/dashboard/v1`: health whole, plus the panels health
/// doesn't carry. Every key is always serialized and unknown
/// knowledge is `null` with a named reason, as health has it. V1
/// may gain fields; removing, renaming, retyping, or changing a
/// unit is v2.
#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Dashboard {
    pub(crate) schema: String,
    /// `live|fixture`. A replay is forced to `fixture` at load, so
    /// a saved snapshot can't pass itself off as current.
    pub(crate) source: String,
    pub(crate) health: Health,
    /// What this machine is configured to give, when a worker config
    /// was named. Health carries the governor's caps but not the
    /// totals an ungoverned worker admits against.
    pub(crate) local_capacity: Option<LocalCapacity>,
    pub(crate) local_storage: LocalStorage,
    pub(crate) gpu: Gpu,
    pub(crate) donated: Donated,
    pub(crate) virtual_machines: VirtualMachines,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) server_target: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) install_scope: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) worker_os_user: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) viewer_os_user: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) last_server_poll_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) control: Option<crate::tray::ControlState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) mode_policy: Option<crate::policy::ModePolicy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) user_presence: Option<crate::tray::UserPresence>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) job_rows: Vec<JobRow>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) jobs_worker: Option<String>,
    /// Waiting jobs this computer could run, listed in `job_rows` or not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) jobs_queued: Option<u64>,
    /// The all-users service's last update check.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) update_status: Option<crate::machine_update::UpdateStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) last_update: Option<crate::self_update::UpdateRecord>,
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct LocalCapacity {
    pub(crate) slots: u64,
    pub(crate) cpu_millicores: u64,
    pub(crate) memory_bytes: u64,
    pub(crate) disk_bytes: u64,
    pub(crate) bundle_cache_bytes: u64,
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct LocalStorage {
    /// `ok|degraded|unreadable|timeout|not-configured`. Missing
    /// tiers read from an ancestor are ordinary; an unreadable tier,
    /// a worst-case finding, or a relative path degrades it, and a
    /// snapshot where no probed tier answered mustn't read `ok`.
    pub(crate) status: String,
    pub(crate) tiers: Vec<StorageTier>,
    /// The governed bounded worst case; `null` ungoverned, where
    /// declarations are accounting and a number would lie.
    pub(crate) worst_case_bytes: Option<u64>,
    pub(crate) worst_case_reason: Option<String>,
    /// Doctor's findings against that sum, from the one derivation
    /// both surfaces share. The sum never appears without them.
    #[serde(default)]
    pub(crate) findings: Vec<StorageFinding>,
    /// Closed codes for what sits outside the sum: running checkout,
    /// setup and log, the image store, and an attempt whose custody
    /// was never proven removed.
    #[serde(default)]
    pub(crate) worst_case_outside: Vec<String>,
    /// Path kinds the config states relatively
    /// (`state-dir|veto-file|image-store`). These reads resolved
    /// them against the dashboard's working directory; the worker
    /// uses its own, so the page says they may not be the same place.
    #[serde(default)]
    pub(crate) relative_paths: Vec<String>,
}

/// GPU caps, honestly absent: nothing in the crate models a GPU —
/// no allowlist entry, no cap, no probe — so a zero here would read
/// as a measurement nobody took.
#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Gpu {
    pub(crate) status: String,
    pub(crate) reason: Option<String>,
    pub(crate) device_count: Option<u64>,
    pub(crate) memory_bytes: Option<u64>,
    pub(crate) cap_percent: Option<u64>,
}

/// What the farm has done, within what the records actually prove.
/// Terminal counts sit inside a retention window, and no CPU-time
/// ledger exists: the governor samples cgroup `usage_usec` to price
/// external CPU and persists none of it.
#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Donated {
    /// `retained-terminal-only|unavailable`.
    pub(crate) scope: String,
    pub(crate) terminal_jobs: Option<u64>,
    pub(crate) succeeded: Option<u64>,
    pub(crate) failed: Option<u64>,
    pub(crate) cpu_time_ms: Option<u64>,
    pub(crate) cpu_time_reason: Option<String>,
}

/// VM statistics, honestly absent. A profile may receive
/// `/dev/kvm`, and after that the guest is the profile program's
/// business, so farmd records no install, image, or boot. The KVM
/// profile count is a real configured fact.
#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct VirtualMachines {
    pub(crate) status: String,
    pub(crate) reason: Option<String>,
    pub(crate) kvm_profiles: Option<u64>,
    pub(crate) installed: Option<u64>,
    pub(crate) running: Option<u64>,
}

/// No worker config was named, so no tier was read.
pub(crate) fn storage_not_configured() -> LocalStorage {
    LocalStorage {
        status: "not-configured".into(),
        tiers: Vec::new(),
        worst_case_bytes: None,
        worst_case_reason: Some("no-worker-config".into()),
        findings: Vec::new(),
        worst_case_outside: Vec::new(),
        relative_paths: Vec::new(),
    }
}

#[cfg(not(windows))]
fn storage_status(snap: &StorageSnapshot, timed_out: bool) -> &'static str {
    if timed_out {
        return "timeout";
    }
    // Only tiers with a configured path were probed; a runtime's
    // own store is named without a filesystem, by design.
    let probed: Vec<&StorageTier> = snap
        .tiers
        .iter()
        .filter(|t| !matches!(t.status.as_str(), "runtime-resolved" | "not-configured"))
        .collect();
    if !probed.is_empty() && probed.iter().all(|t| t.available_bytes.is_none()) {
        return "unreadable";
    }
    let troubled = probed.iter().any(|t| {
        t.available_bytes.is_none()
            || matches!(
                t.status.as_str(),
                "unreadable" | "present-not-a-directory" | "missing-dangling-symlink"
            )
    });
    if troubled || !snap.findings.is_empty() || !snap.relative_paths.is_empty() {
        "degraded"
    } else {
        "ok"
    }
}

#[cfg(not(windows))]
fn local_storage(snap: StorageSnapshot, timed_out: bool) -> LocalStorage {
    let status = storage_status(&snap, timed_out).to_string();
    LocalStorage {
        status,
        tiers: snap.tiers,
        worst_case_reason: snap
            .worst_case_bytes
            .is_none()
            .then(|| "ungoverned-declarations-are-accounting".to_string()),
        worst_case_bytes: snap.worst_case_bytes,
        findings: snap.findings,
        worst_case_outside: snap.worst_case_outside,
        relative_paths: snap.relative_paths,
    }
}

/// Doctor's storage probes under a deadline the caller can walk
/// away from. A metadata read or `statvfs` on a hung mount can't
/// be cancelled in process, and the probes used to run after the
/// health deadline, under the cache lock, so one hung store wedged
/// both data endpoints until the connection cap filled.
///
/// One probe thread at a time, whatever the polls do: while a probe
/// is still out, later snapshots wait out their own deadline on
/// that same probe and then name the tiers `timeout`, rather than
/// piling a stuck thread onto the mount every five seconds. A
/// probe that finally answers after its deadline is discarded,
/// because its tiers were read across however long the mount hung
/// and there's no moment the result was true; the snapshot that
/// finds it starts a fresh one instead.
#[cfg(not(windows))]
pub(crate) struct StorageProber {
    cfg: WorkerConfig,
    deadline: Duration,
    probe: Arc<dyn Fn(&WorkerConfig) -> StorageSnapshot + Send + Sync>,
    pending: Mutex<Option<Receiver<StorageSnapshot>>>,
}

#[cfg(not(windows))]
impl StorageProber {
    pub(crate) fn new(cfg: WorkerConfig) -> StorageProber {
        StorageProber {
            cfg,
            deadline: STORAGE_DEADLINE,
            probe: Arc::new(storage_snapshot),
            pending: Mutex::new(None),
        }
    }

    pub(crate) fn snapshot(&self) -> LocalStorage {
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        let end = Instant::now() + self.deadline;
        // Whether the probe being waited on started in this call.
        // One inherited from an earlier poll missed its deadline
        // already, so its answer is never this snapshot's.
        let mut fresh = false;
        loop {
            if pending.is_none() {
                let (tx, rx) = std::sync::mpsc::channel();
                let (cfg, probe) = (self.cfg.clone(), self.probe.clone());
                let spawned = std::thread::Builder::new()
                    .name("farmd-storage-probe".into())
                    .spawn(move || {
                        let _ = tx.send(probe(&cfg));
                    });
                if spawned.is_err() {
                    return local_storage(storage_timeout(&self.cfg), true);
                }
                *pending = Some(rx);
                fresh = true;
            }
            let Some(left) = end
                .checked_duration_since(Instant::now())
                .filter(|d| !d.is_zero())
            else {
                return local_storage(storage_timeout(&self.cfg), true);
            };
            match pending.as_ref().unwrap().recv_timeout(left) {
                Ok(snap) => {
                    *pending = None;
                    if fresh {
                        return local_storage(snap, false);
                    }
                    // Stale: loop once more for a fresh probe while
                    // this snapshot still has time to wait for one.
                }
                Err(RecvTimeoutError::Timeout) => {
                    return local_storage(storage_timeout(&self.cfg), true);
                }
                Err(RecvTimeoutError::Disconnected) => {
                    // The probe thread died without answering. Keep
                    // no corpse for the next poll to wait on, and
                    // name this snapshot's tiers unreadable by the
                    // deadline path rather than inventing a reading.
                    *pending = None;
                    return local_storage(storage_timeout(&self.cfg), true);
                }
            }
        }
    }
}

/// Build the model from one health snapshot, the local facts only
/// a named worker config can give, and storage the caller already
/// read under its deadline. Storage arrives as a value so this
/// function can't quietly probe a filesystem itself, and so the
/// tray, which shows none of it, needn't build a dashboard at all.
pub(crate) fn build(
    health: Health,
    cfg: Option<&WorkerConfig>,
    local_storage: LocalStorage,
) -> Dashboard {
    let donated = match &health.jobs {
        Some(j) => Donated {
            scope: "retained-terminal-only".into(),
            terminal_jobs: Some(
                j.by_state
                    .succeeded
                    .saturating_add(j.by_state.failed)
                    .saturating_add(j.by_state.could_not_run)
                    .saturating_add(j.by_state.cancelled)
                    .saturating_add(j.by_state.aborted),
            ),
            succeeded: Some(j.by_state.succeeded),
            failed: Some(j.by_state.failed),
            cpu_time_ms: None,
            cpu_time_reason: Some("no-cpu-time-ledger".into()),
        },
        None => Donated {
            scope: "unavailable".into(),
            terminal_jobs: None,
            succeeded: None,
            failed: None,
            cpu_time_ms: None,
            cpu_time_reason: Some("backend-unavailable".into()),
        },
    };
    // Device grants live in the executor a Windows config type
    // doesn't hold, and the client refuses a worker config before
    // parsing one anyway. Unknown, then, rather than a zero that
    // would read as a count.
    #[cfg(not(windows))]
    let kvm_profiles = cfg.map(|c| {
        c.profiles
            .values()
            .filter(|p| p.executor.devices.iter().any(|d| d.path == "/dev/kvm"))
            .count() as u64
    });
    #[cfg(windows)]
    let kvm_profiles: Option<u64> = None;
    Dashboard {
        schema: DASHBOARD_SCHEMA.into(),
        source: "live".into(),
        health,
        local_capacity: cfg.map(|c| LocalCapacity {
            slots: c.slots,
            cpu_millicores: c.millicores(),
            memory_bytes: c.memory_bytes,
            disk_bytes: c.disk_bytes,
            bundle_cache_bytes: c.bundle_cache_bytes,
        }),
        local_storage,
        gpu: Gpu {
            status: "unavailable".into(),
            reason: Some("no-gpu-model".into()),
            device_count: None,
            memory_bytes: None,
            cap_percent: None,
        },
        donated,
        virtual_machines: VirtualMachines {
            status: "unavailable".into(),
            reason: Some("no-vm-records".into()),
            kvm_profiles,
            installed: None,
            running: None,
        },
        server_target: None,
        install_scope: None,
        worker_os_user: None,
        viewer_os_user: None,
        last_server_poll_ms: None,
        control: None,
        mode_policy: None,
        user_presence: None,
        job_rows: Vec::new(),
        jobs_worker: None,
        jobs_queued: None,
        update_status: None,
        last_update: None,
    }
}

/// A saved snapshot, replayed. The schema must match and the source
/// becomes `fixture` whatever the file claims, because the banner
/// is the only thing standing between a screenshot and a lie.
pub(crate) fn fixture(bytes: &[u8]) -> Result<Dashboard, String> {
    // Strings first, generically: the typed fields are codes, ids,
    // and short summaries, and walking the JSON once bounds every
    // one of them without a list that goes stale as v1 gains fields.
    let value: serde_json::Value = serde_json::from_slice(bytes)
        .map_err(|e| format!("bad-fixture: not a {DASHBOARD_SCHEMA} snapshot: {e}"))?;
    fn bounded_strings(v: &serde_json::Value) -> bool {
        match v {
            serde_json::Value::String(t) => t.len() <= 1024,
            serde_json::Value::Array(items) => items.iter().all(bounded_strings),
            serde_json::Value::Object(map) => map
                .iter()
                .all(|(k, v)| k.len() <= 128 && bounded_strings(v)),
            _ => true,
        }
    }
    if !bounded_strings(&value) {
        return Err("bad-fixture: a string past 1 KiB, which no snapshot field is".into());
    }
    let mut d: Dashboard = serde_json::from_value(value)
        .map_err(|e| format!("bad-fixture: not a {DASHBOARD_SCHEMA} snapshot: {e}"))?;
    if d.schema != DASHBOARD_SCHEMA || d.health.schema != crate::health::HEALTH_SCHEMA {
        return Err(format!(
            "bad-fixture: schema {:?} / health {:?}, want {DASHBOARD_SCHEMA} / {}",
            d.schema,
            d.health.schema,
            crate::health::HEALTH_SCHEMA
        ));
    }
    // The 4 MiB file cap alone would admit tens of thousands of
    // worker items, and rendering them is work no real snapshot can
    // ask for: health caps items at 64 and a config names at most
    // 64 profiles, so 67 tiers is the whole surface. The smaller
    // caps leave room for v1 to gain codes without admitting a list
    // no producer writes.
    for (what, n, cap) in [
        ("problems", d.health.problems.len(), 64),
        (
            "worker items",
            d.health.workers.as_ref().map_or(0, |w| w.items.len()),
            64,
        ),
        ("executor kinds", d.health.local.executor_kinds.len(), 16),
        ("tray actions", d.health.tray.actions.len(), 16),
        ("storage tiers", d.local_storage.tiers.len(), 67),
        ("storage findings", d.local_storage.findings.len(), 8),
        (
            "worst-case caveats",
            d.local_storage.worst_case_outside.len(),
            16,
        ),
        ("relative paths", d.local_storage.relative_paths.len(), 8),
    ] {
        if n > cap {
            return Err(format!(
                "bad-fixture: {n} {what}, past the {cap} a snapshot can carry"
            ));
        }
    }
    d.source = "fixture".into();
    Ok(d)
}

/// Where snapshots come from: a live fetch the CLI built from the
/// same backend selection `health` uses, or one replayed fixture.
pub(crate) enum Provider {
    Live(Box<dyn Fn() -> Result<Dashboard, String> + Send + Sync>),
    Fixture(Box<dyn Fn() -> Result<Dashboard, String> + Send + Sync>),
}

impl Provider {
    pub(crate) fn fetch(&self) -> Result<Dashboard, String> {
        match self {
            Provider::Live(f) | Provider::Fixture(f) => f(),
        }
    }
    fn source(&self) -> &'static str {
        match self {
            Provider::Live(_) => "live",
            Provider::Fixture(_) => "fixture",
        }
    }
}

/// How long a snapshot stands before the server will fetch another.
/// A busy or timed-out backend earns a longer floor each time it
/// answers that way, up to a minute, because the dashboard is the
/// thing that mustn't make a sick backend sicker.
fn backend_busy(d: &Dashboard) -> bool {
    health_busy(&d.health)
}

pub(crate) fn health_busy(h: &crate::health::Health) -> bool {
    h.problems.iter().any(|p| {
        matches!(
            p.code.as_str(),
            "backend-busy" | "backend-timeout" | "scheduler-timeout"
        )
    })
}

/// `sick_before` counts the consecutive busy answers and failed
/// fetches already seen. The count is shared, so the two can't take
/// turns resetting each other's backoff, and only a healthy answer
/// clears it. A busy backend has said outright that it's sick, so
/// a busy answer starts one doubling further along than a failure.
fn poll_floor(d: &Dashboard, sick_before: u32) -> Duration {
    if !backend_busy(d) {
        return POLL_FLOOR;
    }
    scaled_floor(sick_before.saturating_add(1))
}

/// A failed fetch stands for the ordinary five-second floor first,
/// then doubles on each repeat to the same minute's ceiling. It has
/// to be cached at all for the poll contract to mean anything:
/// dropping it would let every tab refetch at once, which is the
/// hammering the floor exists to prevent.
pub(crate) fn failure_floor(sick_before: u32) -> Duration {
    scaled_floor(sick_before)
}

pub(crate) fn scaled_floor(exponent: u32) -> Duration {
    POLL_FLOOR
        .saturating_mul(2u32.saturating_pow(exponent.min(4)))
        .min(POLL_CEILING)
}

struct Cached {
    /// The rendered snapshot, or the closed failure code. The raw
    /// fetch error never gets this far.
    outcome: Result<(String, String), &'static str>,
    fetched: Instant,
    floor: Duration,
}

/// One snapshot for however many tabs: the lock is held across the
/// fetch, so concurrent readers single-flight behind it rather
/// than polling the backend in parallel. That serialises the data
/// endpoints for the length of one fetch — the backend inside
/// `--timeout-ms`, then the storage probes inside their own
/// deadline — which is the contract working as intended. A
/// failure is cached on the same terms as a snapshot, since a sick
/// farm is exactly when tabs are most likely to be reloading.
pub(crate) struct Cache {
    provider: Provider,
    /// The cached outcome and the consecutive sick-fetches count.
    state: Mutex<(Option<Cached>, u32)>,
    /// Read only after the lock is held, never on arrival. Tests
    /// substitute a clock they can move while a request queues.
    now: Box<dyn Fn() -> Instant + Send + Sync>,
}

impl Cache {
    pub(crate) fn new(provider: Provider) -> Cache {
        Cache::with_clock(provider, Box::new(Instant::now))
    }
    fn with_clock(provider: Provider, now: Box<dyn Fn() -> Instant + Send + Sync>) -> Cache {
        Cache {
            provider,
            state: Mutex::new((None, 0)),
            now,
        }
    }
    fn invalidate(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.0 = None;
    }

    fn snapshot(&self) -> Result<(String, String), &'static str> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        // The instant comes after the lock, because the floor
        // spaces fetch starts. Booking it to a request's arrival
        // broke that outright on a slow fetch: a tab that arrived
        // five seconds into a ten-second fetch refetched at ten,
        // the cache called that fetch five seconds old, and the
        // next tab fetched again at once. Three fetches, two of
        // them a fraction apart, against a floor stated as absolute.
        let now = (self.now)();
        if let Some(c) = state
            .0
            .as_ref()
            .filter(|c| now.saturating_duration_since(c.fetched) < c.floor)
        {
            return c.outcome.clone();
        }
        // `now` is when the fetch starts, so the floor spaces fetch
        // starts rather than charging a slow fetch against itself.
        let (outcome, floor, sick) = match self.provider.fetch() {
            Ok(d) => (
                Ok((serde_json::to_string_pretty(&d).unwrap(), render(&d))),
                poll_floor(&d, state.1),
                backend_busy(&d),
            ),
            Err(_) => (Err(SNAPSHOT_FAILED), failure_floor(state.1), true),
        };
        state.1 = if sick { state.1.saturating_add(1) } else { 0 };
        let cached = Cached {
            outcome,
            fetched: now,
            floor,
        };
        let out = cached.outcome.clone();
        state.0 = Some(cached);
        out
    }
}

/// The one escape every interpolated string goes through. Health
/// closes its free text to codes, but a worker id is a credential
/// name somebody chose, and a fixture file is somebody else's
/// JSON, so nothing here trusts a string for being typed.
fn esc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c if c.is_control() => out.push('?'),
            c => out.push(c),
        }
    }
    out
}

/// Bytes the way the guide writes them, with the exact count kept
/// in the JSON. One decimal past a KiB, because a dashboard figure
/// is for glancing at and `doctor` has the arithmetic.
fn bytes(n: u64) -> String {
    const UNITS: [&str; 6] = ["B", "KiB", "MiB", "GiB", "TiB", "PiB"];
    let mut unit = 0;
    let mut whole = n;
    while whole >= 1024 && unit + 1 < UNITS.len() {
        whole /= 1024;
        unit += 1;
    }
    if unit == 0 {
        return format!("{n} B");
    }
    let scale = 1024u64.pow(unit as u32);
    format!("{}.{} {}", n / scale, (n % scale) * 10 / scale, UNITS[unit])
}

fn cores(millicores: u64) -> String {
    if millicores % 1000 == 0 {
        format!("{} CPU", millicores / 1000)
    } else {
        format!("{:.1} CPU", millicores as f64 / 1000.0)
    }
}

fn cores_decimal(millicores: u64) -> String {
    format!("{:.1} CPUs", millicores as f64 / 1000.0)
}

/// Extract `(portal_origin, host_label)` from a configured HTTPS server URL
/// (e.g. `https://farm.example.com/farm-api/v1` -> `("https://farm.example.com", "farm.example.com")`).
fn portal_origin(server_target: Option<&str>) -> Option<(String, String)> {
    let raw = server_target?.trim();
    let rest = raw.strip_prefix("https://")?;
    let authority = rest.split('/').next().filter(|a| !a.is_empty())?;
    if authority.contains('@')
        || authority
            .chars()
            .any(|c| c.is_whitespace() || c.is_control())
    {
        return None;
    }
    Some((format!("https://{authority}"), authority.to_string()))
}

/// A duration at the precision it's worth reading at.
fn duration(ms: u64) -> String {
    match ms {
        0..=999 => format!("{ms} ms"),
        1_000..=59_999 => format!("{} s", ms / 1000),
        60_000..=3_599_999 => format!("{} min", ms / 60_000),
        3_600_000..=86_399_999 => format!("{} h {} min", ms / 3_600_000, ms % 3_600_000 / 60_000),
        _ => format!("{} d {} h", ms / 86_400_000, ms % 86_400_000 / 3_600_000),
    }
}

/// Epoch milliseconds as UTC, without a date crate for one line.
/// The civil-from-days arithmetic is the standard one, and a test
/// pins it against known instants either side of a leap day.
fn utc(ms: u64) -> String {
    let days = (ms / 86_400_000) as i64 + 719_468;
    let era = days.div_euclid(146_097);
    let day_of_era = days.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_prime = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_prime + 2) / 5 + 1;
    let month = if month_prime < 10 {
        month_prime + 3
    } else {
        month_prime - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    let secs = ms % 86_400_000 / 1000;
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02} UTC",
        secs / 3600,
        secs % 3600 / 60,
        secs % 60
    )
}

/// A bar where a denominator really exists, and nothing where one
/// doesn't. A bar against an invented total is worse than a number.
/// Utilization color tone for farm CPU capacity:
/// - `>= 90%` -> `util-good` (green — healthy saturation of offered CPUs)
/// - `50%..=89%` -> `util-warn` (amber — moderate utilization)
/// - `< 50%` -> `util-low` (red — under-utilized farm alert)
/// - `0` offered -> `util-none` (neutral grey — never red when nothing is offered)
fn utilization_tone(used: u64, total: u64) -> (&'static str, Option<u64>) {
    if total == 0 {
        return ("util-none", None);
    }
    let percent = (u128::from(used) * 100 / u128::from(total)).min(100) as u64;
    let tone = if percent >= 90 {
        "util-good"
    } else if percent >= 50 {
        "util-warn"
    } else {
        "util-low"
    };
    (tone, Some(percent))
}

fn bar(used: u64, total: u64) -> String {
    labeled_bar(used, total, None)
}

fn labeled_bar(used: u64, total: u64, label: Option<(&str, &str)>) -> String {
    let (tone, Some(percent)) = utilization_tone(used, total) else {
        return String::new();
    };
    let label = label.map_or_else(String::new, |(name, value)| {
        format!(
            " aria-label=\"{}\" aria-valuetext=\"{}\"",
            esc(name),
            esc(value)
        )
    });
    format!(
        "<progress class=\"{tone}\"{label} max=\"100\" value=\"{percent}\">{percent}%</progress>"
    )
}

fn rows(pairs: &[(&str, String)]) -> String {
    let mut out = String::from("<dl>");
    for (k, v) in pairs {
        out.push_str(&format!("<dt>{}</dt><dd>{}</dd>", esc(k), v));
    }
    out.push_str("</dl>");
    out
}

/// An optional value, where absence says so instead of reading as
/// a zero. The reason rides in the model and the panels name it.
fn opt<T>(v: Option<T>, f: impl Fn(T) -> String) -> String {
    v.map_or_else(|| "<span class=\"muted\">unknown</span>".into(), f)
}

/// Inline tractor SVG tinted to the current state colour (no external asset,
/// CSP-safe inline SVG).
fn tractor_svg(color: &str) -> String {
    let fill = match color {
        "green" => "#2ea043",
        "amber" => "#e39b14",
        "grey" => "#8b949e",
        _ => "#f85149",
    };
    format!(
        "<svg class=\"tractor-icon\" viewBox=\"0 0 24 24\" width=\"28\" height=\"28\" \
         aria-hidden=\"true\"><rect x=\"4\" y=\"4\" width=\"8\" height=\"7\" rx=\"1\" \
         fill=\"none\" stroke=\"{fill}\" stroke-width=\"2\"/><rect x=\"16\" y=\"5\" \
         width=\"2\" height=\"5\" fill=\"#8b949e\"/><path d=\"M3 10h16l2 4v3H3z\" \
         fill=\"{fill}\"/><circle cx=\"7\" cy=\"18\" r=\"4\" fill=\"#161b22\" \
         stroke=\"#e6edf3\" stroke-width=\"1.5\"/><circle cx=\"7\" cy=\"18\" r=\"1.4\" \
         fill=\"#e6edf3\"/><circle cx=\"18\" cy=\"19\" r=\"3\" fill=\"#161b22\" \
         stroke=\"#e6edf3\" stroke-width=\"1.5\"/><circle cx=\"18\" cy=\"19\" r=\"1\" \
         fill=\"#e6edf3\"/></svg>"
    )
}

/// Format this running binary's real version + optional commit hash.
/// Never shows stale fixture versions or all-zero placeholder commits.
fn version_banner(h: &Health) -> String {
    let ver = env!("CARGO_PKG_VERSION");
    let commit = option_env!("FARMD_SOURCE_COMMIT")
        .or(h.client.commit.as_deref())
        .map(str::trim)
        .filter(|c| !c.is_empty() && !c.bytes().all(|b| b == b'0'))
        .map(|c| c.chars().take(9).collect::<String>());
    match commit {
        Some(c) => format!("farmd {ver} ({c})"),
        None => format!("farmd {ver}"),
    }
}

fn human_tier_name(tier: &str) -> &str {
    match tier {
        "state-dir" => "State directory",
        "bundles" => "Bundle cache",
        "attempts" => "Job attempts",
        "veto-file" => "Veto file",
        "image-store" => "Image store",
        other => other,
    }
}

/// Convert raw internal problem codes and byte counts into short, human-readable
/// sentences with one concrete suggested action. Raw IDs belong in Technical details.
fn human_problem(code: &str, detail: &str) -> (String, String) {
    match code {
        "protected-jobs-waiting" => (
            "High-priority jobs are waiting for a worker slot.".into(),
            "Pause lower-priority work or add worker capacity if this persists.".into(),
        ),
        "storage-near-cap" => {
            let nums: Vec<u64> = detail
                .split_whitespace()
                .filter_map(|w| w.parse::<u64>().ok())
                .collect();
            let usage = if nums.len() >= 2 {
                format!(" ({} of {})", bytes(nums[0]), bytes(nums[1]))
            } else {
                String::new()
            };
            (
                format!("Farm storage is nearly full{usage}."),
                "Wait for completed job outputs to ship or run storage cleanup.".into(),
            )
        }
        "local-governor-stale" => (
            "Local resource governor has not reported recently.".into(),
            "Check that the local worker service is running.".into(),
        ),
        "backend-unreachable" => (
            "Cannot connect to the farm server.".into(),
            "Check your internet connection (or SSH tunnel, if used) and verify the farm server is running, then click Retry now.".into(),
        ),
        "backend-timeout" => (
            "The farm server took too long to respond.".into(),
            "Check your SSH tunnel and network connection, then click Retry.".into(),
        ),
        "backend-auth" => (
            "Authentication failed with the farm server.".into(),
            "Check that your token file exists, is readable only by your user account, and contains a valid token from your farm portal (Step 2) matching this server's public key.".into(),
        ),
        "backend-busy" => (
            "The farm server is temporarily busy.".into(),
            "The dashboard will retry automatically.".into(),
        ),
        "no-fresh-workers" => (
            "No workers are currently online.".into(),
            "Start a Linux worker or check worker tunnel connections.".into(),
        ),
        "workers-stale" => (
            "One or more workers have stopped reporting.".into(),
            "Check those worker machines or upgrade them if the server was recently updated.".into(),
        ),
        _ => (
            if detail.is_empty() {
                "Farm status warning.".into()
            } else {
                detail.to_string()
            },
            "Open Technical details below for the diagnostic code.".into(),
        ),
    }
}

fn control_buttons(
    ctrl: &crate::tray::ControlState,
    policy: &crate::policy::ModePolicy,
    full_now: bool,
    now: u64,
) -> String {
    let eff = ctrl.effective(now);
    let active = |cond: bool| if cond { " active" } else { "" };
    let mut out =
        String::from("<div class=\"ctrl-group\" role=\"group\" aria-label=\"Farm mode controls\">");
    if eff.mode != "paused" {
        let checked = if full_now { "✓ " } else { "" };
        out.push_str(&format!(
            "<button type=\"button\" class=\"ctrl-btn{}\" aria-pressed=\"{full_now}\" data-mode=\"full\" data-mode-now=\"1\">{checked}{}</button>",
            active(full_now),
            esc(&crate::tray::full_now_control_label(policy))
        ));
    }
    if eff.mode == "paused" {
        out.push_str(
            "<button type=\"button\" class=\"ctrl-btn resume-btn\" data-mode=\"full\" title=\"Resume running farm jobs now\">Resume</button>",
        );
    } else {
        out.push_str(
            "<button type=\"button\" class=\"ctrl-btn\" data-mode=\"paused\" data-pause=\"60\" title=\"Pause farm jobs on this machine for 1 hour\">Pause 1h</button>",
        );
        out.push_str(
            "<button type=\"button\" class=\"ctrl-btn\" data-mode=\"paused\" data-pause=\"240\" title=\"Pause farm jobs on this machine for 4 hours\">Pause 4h</button>",
        );
        out.push_str(
            "<button type=\"button\" class=\"ctrl-btn\" data-mode=\"paused\" title=\"Pause farm jobs until you resume manually\">Pause</button>",
        );
    }
    out.push_str("<span role=\"status\" id=\"control-status\" hidden></span></div>");
    out
}

fn local_worker(d: &Dashboard) -> Option<&crate::health::WorkerItem> {
    let id = d.jobs_worker.as_deref()?;
    d.health
        .workers
        .as_ref()?
        .items
        .iter()
        .find(|w| !w.stale && w.id == id)
}

fn current_jobs(d: &Dashboard, worker: &str) -> String {
    use crate::shared::{effective_category, job_name};
    let entries: String = d
        .job_rows
        .iter()
        .filter(|j| j.state == "running" && j.worker.as_deref() == Some(worker))
        .map(|j| {
            let category = effective_category(j.category.as_deref(), &j.profile, &j.class);
            let name = job_name(&j.label, &j.id, j.category.as_deref());
            let cpu = j
                .cpu_millicores
                .map_or_else(|| "Unknown".into(), cores_decimal);
            let ram = j.memory_bytes.map_or_else(|| "Unknown".into(), bytes);
            let gpu = match j.gpu {
                Some(true) => "Requested",
                Some(false) => "None",
                None => "Unknown",
            };
            format!(
                "<li><strong>{}</strong><span class=\"tag\">{category}</span>\
            <span class=\"muted\">CPU {} · RAM {} · GPU {gpu}</span></li>",
                esc(&name),
                esc(&cpu),
                esc(&ram)
            )
        })
        .collect();
    if entries.is_empty() {
        String::new()
    } else {
        format!("<section class=\"current-jobs\"><h3>Running jobs</h3><ul>{entries}</ul></section>")
    }
}

fn hero_card(d: &Dashboard, ctrl: &crate::tray::ControlState, now: u64) -> String {
    let h = &d.health;
    let eff = ctrl.effective(now);
    let default_policy = crate::policy::ModePolicy::default();
    let policy = d.mode_policy.as_ref().unwrap_or(&default_policy);
    let worker = local_worker(d);
    let worker_id = d.jobs_worker.as_deref();
    let running = worker_id.map_or_else(
        || h.jobs.as_ref().map_or(0, |j| j.by_state.running),
        |id| {
            let listed = d
                .job_rows
                .iter()
                .filter(|j| j.state == "running" && j.worker.as_deref() == Some(id))
                .count() as u64;
            listed.max(worker.map_or(0, |w| w.running))
        },
    );
    let queued = d.jobs_queued.unwrap_or_else(|| {
        if worker_id.is_some() {
            0
        } else {
            h.jobs.as_ref().map_or(0, |j| j.by_state.queued)
        }
    });
    let presence = d.user_presence.clone().or_else(|| {
        (d.source == "live")
            .then(|| crate::tray::probe_user_presence_with_policy(&eff, policy, now))
    });
    let full_now = presence.as_ref().is_some_and(|p| p.full_now);
    let share = crate::tray::current_share(&eff, policy, presence.as_ref());
    let effective_pill = if eff.mode == "paused" {
        format!("Farm now: {}", eff.mode_label(now))
    } else if full_now {
        format!("Farm now: {}", crate::tray::full_now_mode_label(policy))
    } else {
        format!("Farm now: {}", share.label())
    };
    let pill_class = match eff.mode.as_str() {
        "paused" => "pill grey",
        _ if full_now => "pill green",
        _ if share != Share::Full => "pill amber",
        _ if running > 0 => "pill green",
        _ => "pill grey",
    };
    let headline = if eff.mode == "paused" {
        format!("{} — not taking new jobs", eff.mode_label(now))
    } else if running == 1 {
        "Running 1 job".into()
    } else if running > 1 {
        format!("Running {running} jobs")
    } else if queued > 0 {
        format!("No jobs running · {queued} queued")
    } else {
        "No farm jobs running".into()
    };

    let metrics = if let Some(worker) = worker {
        worker_boxes(d, worker, running)
    } else if let Some(cap) = &d.local_capacity {
        let cpu = h.local.governor.as_ref().map_or_else(
            || format!("{} configured", cores(cap.cpu_millicores)),
            |g| {
                format!(
                    "{}% of {} configured",
                    if eff.mode == "paused" {
                        0
                    } else {
                        g.cpu_percent.unwrap_or(100)
                    },
                    cores(cap.cpu_millicores)
                )
            },
        );
        format!(
            "<div class=\"metric-box\"><div class=\"metric-head\"><span>CPU</span><strong>{cpu}</strong></div>\
             <div class=\"metric-sub\">{} slots configured</div></div>\
             <div class=\"metric-box\"><div class=\"metric-head\"><span>RAM</span><strong>{} configured</strong></div></div>",
            cap.slots, bytes(cap.memory_bytes)
        )
    } else {
        String::new()
    };
    let running_list = worker_id.map_or_else(String::new, |id| current_jobs(d, id));

    let presence_line = presence
        .as_ref()
        .filter(|p| p.state != "unavailable")
        .map_or_else(String::new, |p| {
            format!("<div class=\"presence-readout\">{}</div>", esc(&p.label))
        });
    format!(
        "<section class=\"hero\">\
         <div class=\"hero-top\">\
           <div><span class=\"{pill_class}\">{}</span><h2 class=\"hero-title\">{}</h2>{}</div>\
           {}\
         </div>\
         <div class=\"metrics-row\">{metrics}</div>\
         {running_list}\
         </section>",
        esc(&effective_pill),
        esc(&headline),
        presence_line,
        control_buttons(&eff, policy, full_now, now),
    )
}

/// What this computer's worker offers the farm now, and how much of that its
/// running jobs reserved. CPUs held back for the person at the desk are never
/// shown as in use by the farm.
fn worker_boxes(d: &Dashboard, w: &crate::health::WorkerItem, running: u64) -> String {
    let local: Vec<&JobRow> = d
        .job_rows
        .iter()
        .filter(|j| j.state == "running" && j.worker.as_deref() == Some(w.id.as_str()))
        .collect();
    let reserved = |field: fn(&JobRow) -> Option<u64>| {
        (!local.is_empty())
            .then(|| local.iter().map(|j| field(j)).sum::<Option<u64>>())
            .flatten()
    };
    let pct = w.budget_percent.unwrap_or(100).min(100);
    let offer = |exact: Option<u64>, total: u64, free: u64| {
        if w.vetoed {
            0
        } else {
            exact.unwrap_or(total.saturating_mul(pct) / 100).max(free)
        }
    };
    let used = |rows: Option<u64>, offered: u64, free: u64| {
        rows.unwrap_or(if w.running == 0 {
            0
        } else {
            offered.saturating_sub(free)
        })
    };
    let caps = w.mode_offer.as_ref();
    let cpu_offered = offer(
        caps.map(|c| c.cpu_millicores),
        w.cpu_millicores,
        w.free_cpu_millicores,
    );
    let mem_offered = offer(
        caps.map(|c| c.memory_bytes),
        w.memory_bytes,
        w.free_memory_bytes,
    );
    let cpu = used(
        reserved(|j| j.cpu_millicores),
        cpu_offered,
        w.free_cpu_millicores,
    );
    let mem = used(
        reserved(|j| j.memory_bytes),
        mem_offered,
        w.free_memory_bytes,
    );
    let cuda_bit = match w.cuda_probe_status.as_deref() {
        Some("passed") => " · CUDA probe passed",
        Some("failed") => " · CUDA probe FAILED (GPU gated off)",
        Some("pending") => " · CUDA probe pending",
        _ => "",
    };
    let gpu = match (caps, w.free_gpu_memory_bytes, w.gpu_memory_bytes) {
        (Some(cap), _, _) if cap.gpu_memory_bytes.is_some() => Some((
            format!("{} VRAM limit", bytes(cap.gpu_memory_bytes.unwrap_or(0))),
            if cap.gpu_compute_percent == 0 {
                format!("GPU compute paused{cuda_bit}")
            } else {
                format!("{}% GPU compute duty{cuda_bit}", cap.gpu_compute_percent)
            },
        )),
        (_, Some(free), Some(total)) if total > 0 => Some((
            format!("{} of {} VRAM available", bytes(free), bytes(total)),
            cuda_bit.trim_start_matches(" · ").to_string(),
        )),
        _ if !cuda_bit.is_empty() => Some((
            "VRAM unknown".into(),
            cuda_bit.trim_start_matches(" · ").into(),
        )),
        _ => None,
    };
    let cap_label = if caps.is_some() {
        "mode cap".into()
    } else {
        format!("{pct}% cap")
    };
    let above_offer = if cpu > cpu_offered {
        format!(" · {running} jobs running above the current offer")
    } else {
        String::new()
    };
    let metric = |title: &str,
                  used: u64,
                  offered: u64,
                  figure: fn(u64) -> String,
                  color_cpu: bool,
                  sub: &str| {
        let (raw_tone, pct_opt) = utilization_tone(used, offered);
        let badge_tone = if color_cpu { raw_tone } else { "util-none" };
        let pct_badge = match pct_opt {
            Some(p) => format!("<span class=\"util-badge {badge_tone}\">{p}% utilized</span>"),
            None => "<span class=\"util-badge util-none\">0 offered</span>".into(),
        };
        format!(
            "<div class=\"metric-box\"><div class=\"metric-head\"><span>{}</span>\
             <span><strong>{} allocated · {} offered</strong>{pct_badge}</span></div>{}\
             <div class=\"metric-sub\">{sub}</div></div>",
            esc(title),
            figure(used),
            figure(offered),
            labeled_bar(
                used,
                offered,
                Some((
                    title,
                    &format!("{} allocated of {} offered", figure(used), figure(offered))
                )),
            ),
        )
    };
    let mut metrics = metric(
        "CPU",
        cpu,
        cpu_offered,
        cores_decimal,
        true,
        &format!(
            "Offering {} of {} ({cap_label}){above_offer}",
            cores_decimal(cpu_offered),
            cores(w.cpu_millicores)
        ),
    ) + &metric(
        "RAM",
        mem,
        mem_offered,
        bytes,
        false,
        &format!(
            "Reserved by running jobs · {} configured",
            bytes(w.memory_bytes)
        ),
    );
    if let Some((value, note)) = gpu {
        metrics.push_str(&format!(
            "<div class=\"metric-box\"><div class=\"metric-head\"><span>GPU</span><strong>{value}</strong></div>\
             <div class=\"metric-sub\">{note}</div></div>"
        ));
    }
    metrics
}

/// One filter above the jobs table, listing the values its rows have.
fn job_filter(name: &str, label: &str, values: impl Iterator<Item = String>) -> String {
    let options: String = values
        .collect::<std::collections::BTreeSet<_>>()
        .iter()
        .map(|v| format!("<option value=\"{0}\">{0}</option>", esc(v)))
        .collect();
    format!(
        "<label>{label} <select data-job-filter=\"{name}\">\
         <option value=\"\">All</option>{options}</select></label>"
    )
}

/// The jobs table. The page's script sorts and filters its rows from their
/// `data-` attributes, so the choices survive the refresh that replaces them.
fn jobs_table(rows: &[&JobRow], with_log: bool) -> String {
    let category = |r: &JobRow| {
        crate::shared::effective_category(r.category.as_deref(), &r.profile, &r.class).to_string()
    };
    let bg_count = rows
        .iter()
        .filter(|r| {
            crate::shared::priority_bucket(&r.class, &r.profile) == "low-priority-background"
        })
        .count();
    let fg_count = rows.len().saturating_sub(bg_count);
    let mut out = format!(
        "<div class=\"priority-summary\">Priority classes: \
         <strong>{fg_count} foreground/normal</strong> · \
         <strong>{bg_count} low-priority background</strong> (backfill/soak)</div>\
         <div class=\"job-filters\">"
    );
    out += &job_filter("state", "State", rows.iter().map(|r| r.state.clone()));
    out += &job_filter("category", "Category", rows.iter().map(|r| category(r)));
    out += &job_filter("class", "Class", rows.iter().map(|r| r.class.clone()));
    out += &job_filter("profile", "Profile", rows.iter().map(|r| r.profile.clone()));
    out += "<label><input type=\"checkbox\" data-job-filter=\"gpu\"> GPU jobs only</label>\
            <span class=\"muted\" id=\"jobs-shown\" role=\"status\"></span></div>\
            <div class=\"table-wrap\"><table class=\"jobs-table\"><thead><tr><th>Job</th>";
    for (key, title, class) in [
        ("state", "State", ""),
        ("category", "Category", ""),
        ("", "Class", ""),
        ("", "Profile", ""),
        ("cpu", "CPU", " class=\"n\""),
        ("ram", "RAM", " class=\"n\""),
        ("gpu", "GPU", " class=\"n\""),
        ("start", "Started", " class=\"n\""),
        ("", "Progress", ""),
    ] {
        if key.is_empty() {
            out += &format!("<th{class}>{title}</th>");
        } else {
            out += &format!(
                "<th{class}><button type=\"button\" class=\"sort-btn\" data-sort=\"{key}\">{title}</button></th>"
            );
        }
    }
    out += "<th></th></tr></thead><tbody>";
    let number = |v: Option<u64>| v.map_or_else(String::new, |n| n.to_string());
    for r in rows {
        let name = crate::shared::job_name(&r.label, &r.id, r.category.as_deref());
        let started = r
            .running_ms
            .map_or_else(|| "—".to_string(), |ms| format!("{} ago", duration(ms)));
        let progress =
            r.progress
                .as_deref()
                .or(r.why.as_deref())
                .unwrap_or(match r.state.as_str() {
                    "running" => "running",
                    _ => "waiting for a worker",
                });
        let log = if with_log && r.state == "running" {
            format!(
                "<button type=\"button\" class=\"link-btn\" data-log-job=\"{}\">Log</button>",
                esc(&r.id)
            )
        } else {
            String::new()
        };
        out += &format!(
            "<tr data-job data-state=\"{state}\" data-category=\"{category}\" \
             data-class=\"{class}\" data-profile=\"{profile}\" data-gpu=\"{gpu_flag}\" \
             data-cpu=\"{cpu_n}\" data-ram=\"{ram_n}\" data-start=\"{start_n}\">\
             <td class=\"job-name\" title=\"{id}\">{name}</td>\
             <td><span class=\"tag{tag}\">{state}</span></td><td>{category}</td><td>{class}</td>\
             <td><code>{profile}</code></td><td class=\"n\">{cpu}</td><td class=\"n\">{ram}</td>\
             <td class=\"n\">{gpu}</td><td class=\"n\">{started}</td><td>{progress}</td>\
             <td class=\"n\">{log}</td></tr>",
            state = esc(&r.state),
            category = esc(&category(r)),
            class = esc(&r.class),
            profile = esc(&r.profile),
            gpu_flag = r.gpu.map_or("", |g| if g { "1" } else { "0" }),
            cpu_n = number(r.cpu_millicores),
            ram_n = number(r.memory_bytes),
            start_n = number(r.started_ms),
            id = esc(&r.id),
            name = esc(&name),
            tag = if r.state == "running" { " ok" } else { "" },
            cpu = r.cpu_millicores.map_or_else(|| "—".into(), cores),
            ram = r
                .memory_bytes
                .filter(|b| *b > 0)
                .map_or_else(|| "—".into(), bytes),
            gpu = match r.gpu {
                Some(true) => "yes",
                Some(false) => "no",
                None => "—",
            },
            progress = esc(progress),
        );
    }
    out + "</tbody></table></div>"
}

fn jobs_card(d: &Dashboard) -> String {
    let mut out = String::from("<section class=\"jobs-card\"><h2>Jobs</h2>");
    let rows: Vec<&JobRow> = d
        .job_rows
        .iter()
        .filter(|r| {
            matches!(
                r.state.as_str(),
                "running" | "queued" | "waiting" | "blocked"
            )
        })
        .collect();
    if !rows.is_empty() {
        out.push_str(&jobs_table(&rows, d.jobs_worker.is_none()));
        let listed = rows.iter().filter(|r| r.state == "queued").count() as u64;
        if let Some(more) = d.jobs_queued.and_then(|n| n.checked_sub(listed)) {
            if more > 0 {
                out.push_str(&format!(
                    "<p class=\"muted\">…and {more} more queued that this computer could run.</p>"
                ));
            }
        }
    } else if let Some(j) = &d.health.jobs {
        if j.by_state.running == 0 && j.by_state.queued == 0 {
            out.push_str(&format!(
                "<p class=\"muted\">No jobs running or queued. Recent history: {} succeeded, {} failed.</p>",
                j.by_state.succeeded, j.by_state.failed
            ));
        } else {
            out.push_str(&format!(
                "<div class=\"kpi-strip\">\
                 <div><span class=\"big\">{}</span> <span class=\"muted\">running</span></div>\
                 <div><span class=\"big\">{}</span> <span class=\"muted\">queued</span></div>\
                 <div><span class=\"big\">{}</span> <span class=\"muted\">succeeded</span></div></div>",
                j.by_state.running, j.by_state.queued, j.by_state.succeeded
            ));
        }
    } else {
        out.push_str("<p class=\"muted\">No job data available.</p>");
    }
    out.push_str("</section>");
    out
}

fn storage_card(d: &Dashboard) -> String {
    let mut out = String::from("<section><h2>Storage</h2>");
    let mut has_any = false;
    if let Some(s) = &d.health.storage {
        if s.status == "ok" {
            has_any = true;
            if let (Some(bulk), Some(cap)) = (s.bulk_bytes, s.cap_bytes) {
                out.push_str(&format!(
                    "<div class=\"metric-head\"><span>Farm store</span><strong>{} / {}</strong></div>{}",
                    bytes(bulk),
                    bytes(cap),
                    bar(bulk, cap)
                ));
            }
            if let Some(logs) = s.log_bytes {
                out.push_str(&format!(
                    "<div class=\"muted mt-sm\">Job logs: {} · {} objects</div>",
                    bytes(logs),
                    s.object_count.map_or_else(|| "—".into(), |n| n.to_string())
                ));
            }
        }
    }
    if !d.local_storage.tiers.is_empty() {
        has_any = true;
        out.push_str(&format!(
            "<details class=\"sub-details\"><summary>Local storage tiers ({}) — {}</summary>",
            d.local_storage.tiers.len(),
            esc(&d.local_storage.status)
        ));
        for t in &d.local_storage.tiers {
            out.push_str(&format!(
                "<div class=\"entry\"><strong>{}</strong> <span class=\"muted\">{}</span>",
                esc(human_tier_name(&t.tier)),
                esc(&t.status)
            ));
            if let (Some(used), Some(cap)) = (t.used_bytes, t.capacity_bytes) {
                out.push_str(&bar(used, cap));
                out.push_str(&format!(
                    "<div class=\"muted\">{} free of {}</div>",
                    opt(t.available_bytes, bytes),
                    bytes(cap)
                ));
            }
            out.push_str("</div>");
        }
        out.push_str("</details>");
    }
    if !has_any {
        return String::new();
    }
    out.push_str("</section>");
    out
}

fn technical_details(d: &Dashboard) -> String {
    let h = &d.health;
    let b = &h.backend;
    let mut out = String::from(
        "<details class=\"debug-details\"><summary>Technical details</summary><div class=\"debug-body\">",
    );
    let mut pairs: Vec<(&str, String)> = vec![
        ("Client version", esc(&h.client.version)),
        (
            "Server version",
            b.version.as_deref().map_or_else(|| "—".into(), esc),
        ),
        ("Backend", esc(&b.kind)),
        (
            "Wire protocol",
            b.wire.as_deref().map_or_else(|| "—".into(), esc),
        ),
        ("Status", esc(&h.status)),
    ];
    if let Some(up) = b.uptime_ms {
        pairs.push(("Server uptime", duration(up)));
    }
    if let Some(scope) = &b.scope {
        pairs.push(("Auth scope", esc(scope)));
    }
    if let Some(n) = d.donated.terminal_jobs {
        pairs.push((
            "Retained jobs",
            format!(
                "{n} ({} ok, {} failed)",
                d.donated.succeeded.unwrap_or(0),
                d.donated.failed.unwrap_or(0)
            ),
        ));
    }
    if let Some(l) = &h.limits {
        if let Some(r) = l.retain_terminal_jobs {
            pairs.push(("Retention window", format!("{r} terminal jobs")));
        }
        if let Some(cap) = l.log_cap_bytes {
            pairs.push(("Max log size", bytes(cap)));
        }
        if let Some(cap) = l.artifact_cap_bytes {
            pairs.push(("Max artifact size", bytes(cap)));
        }
    }
    if let Some(wc) = d.local_storage.worst_case_bytes {
        pairs.push(("Bounded storage worst case", bytes(wc)));
    }
    out.push_str(&rows(&pairs));
    if !d.local_storage.findings.is_empty() {
        out.push_str("<div class=\"debug-codes\"><strong>Storage findings:</strong> ");
        for (idx, f) in d.local_storage.findings.iter().enumerate() {
            if idx > 0 {
                out.push_str(" · ");
            }
            out.push_str(&format!(
                "{} (<code>{}</code>)",
                esc(&f.filesystem),
                esc(&f.code)
            ));
        }
        out.push_str("</div>");
    }
    if !h.problems.is_empty() {
        out.push_str("<div class=\"debug-codes\"><strong>Diagnostic codes:</strong> ");
        for (idx, p) in h.problems.iter().enumerate() {
            if idx > 0 {
                out.push_str(" · ");
            }
            out.push_str(&format!("<code>{}</code>", esc(&p.code)));
        }
        out.push_str("</div>");
    }
    let mut unmeasured = Vec::new();
    if d.gpu.status == "unavailable" {
        unmeasured.push("GPU usage");
    }
    if d.donated.cpu_time_ms.is_none() {
        unmeasured.push("cumulative CPU time");
    }
    if d.virtual_machines.status == "unavailable" {
        unmeasured.push("VM installs");
    }
    if !unmeasured.is_empty() {
        out.push_str(&format!(
            "<p class=\"muted mt-sm\">Not yet measured: {}.</p>",
            unmeasured.join(", ")
        ));
    }
    out.push_str("</div></details>");
    out
}

/// The whole dashboard body for one snapshot.
fn connection_card(d: &Dashboard) -> String {
    let h = &d.health;
    let connected = h.backend.reachable && !health_busy(h);
    let last_poll = d
        .last_server_poll_ms
        .or(connected.then_some(h.generated_ms));
    let age = last_poll.map(|ms| h.generated_ms.saturating_sub(ms));
    let (state, label) = if connected {
        ("connected", "Connected · Healthy")
    } else if age.is_some_and(|age| age < 30_000) || (last_poll.is_none() && health_busy(h)) {
        ("reconnecting", "Reconnecting")
    } else {
        ("disconnected", "Disconnected")
    };
    let host = portal_origin(d.server_target.as_deref())
        .map(|(_, host)| host)
        .or_else(|| d.server_target.clone())
        .unwrap_or_else(|| "Farm server".into());
    let poll = match last_poll.zip(age) {
        Some((ms, age)) => format!(
            "<span data-server-poll-ms=\"{ms}\">{} ago</span>",
            duration(age)
        ),
        None => "none observed".into(),
    };
    let ownership = if d.install_scope.as_deref() == Some("machine") {
        let owner = d.worker_os_user.as_deref();
        let worker = match owner {
            Some(user) if user.eq_ignore_ascii_case("SYSTEM") => {
                "Running as Windows service (<strong>SYSTEM</strong>)".into()
            }
            Some(user) => format!("Machine worker running as <strong>{}</strong>", esc(user)),
            None => "Machine worker account unavailable".into(),
        };
        let viewer = d
            .viewer_os_user
            .as_deref()
            .filter(|viewer| !owner.is_some_and(|user| user.eq_ignore_ascii_case(viewer)))
            .map(|viewer| format!(" · You are signed in as <strong>{}</strong>", esc(viewer)))
            .unwrap_or_default();
        format!("<p>{worker} · Shared across all users{viewer}</p>")
    } else {
        String::new()
    };
    format!(
        "<section class=\"connection-card\" aria-label=\"Server Connection\">\
         <h2>Server Connection</h2><p><strong data-connection-state=\"{state}\">{label}</strong>\
         <span> · {}</span> · Last successful poll: {poll}</p>{ownership}</section>",
        esc(&host)
    )
}

pub(crate) fn render(d: &Dashboard) -> String {
    let h = &d.health;
    let ctrl = d
        .control
        .clone()
        .unwrap_or_else(crate::tray::ControlState::default_full);
    let ctrl_now = if d.source == "fixture" {
        now_ms()
    } else {
        h.generated_ms
    };
    let tray = crate::tray::state_with_control(h, &ctrl, None, ctrl_now);
    let mut out = String::new();

    if d.source == "fixture" {
        out.push_str(
            "<div class=\"banner fixture-banner\"><strong>Sample snapshot</strong> — \
             replayed from a saved fixture file, not a live farm.</div>",
        );
    }

    let ver_title = version_banner(h);
    let server_note = h
        .backend
        .version
        .as_deref()
        .map(|v| format!(" · server {v}"))
        .unwrap_or_default();
    let update_note = d.last_update.as_ref().map_or_else(String::new, |u| {
        format!(
            " · Updated {} → {} at <time class=\"local-time\" data-ms=\"{}\">{}</time>",
            esc(&u.from_version),
            esc(&u.to_version),
            u.updated_ms,
            utc(u.updated_ms),
        )
    });
    let portal =
        portal_origin(d.server_target.as_deref()).map_or_else(String::new, |(url, host)| {
            format!(
                "<a class=\"portal-link\" href=\"{}\" target=\"_blank\" rel=\"noopener\" \
             title=\"The whole farm, on {}\">Farm portal ↗</a>",
                esc(&url),
                esc(&host)
            )
        });
    let machine = d
        .jobs_worker
        .as_deref()
        .filter(|id| !id.is_empty())
        .map_or_else(String::new, |id| {
            format!("<p class=\"machine-name\">Machine: {}</p>", esc(id))
        });
    out.push_str(&format!(
        "<header class=\"page-header\" data-generated-ms=\"{}\" data-source=\"{}\">\
         <div class=\"brand\">{}<div><h1>{}</h1>{machine}\
         <div class=\"sub-meta\">Auto-refreshes every 5 s · Updated <time class=\"local-time\" data-ms=\"{}\">{}</time>{}{}</div></div></div>\
         <div class=\"header-right\">{portal}\
           <button type=\"button\" class=\"ctrl-btn\" data-open-settings=\"1\" title=\"Choose what the farm may use while you are away or present\">⚙ Settings</button>\
           <span class=\"dot {}\" aria-hidden=\"true\"></span>\
         </div>\
         </header>",
        h.generated_ms,
        esc(&d.source),
        tractor_svg(&tray.color),
        esc(&ver_title),
        h.generated_ms,
        utc(h.generated_ms),
        esc(&server_note),
        update_note,
        esc(&tray.color),
    ));
    out.push_str(&connection_card(d));

    if !h.backend.reachable {
        let host = d.server_target.as_deref().unwrap_or("127.0.0.1:7411");
        let (reason, action) = h
            .problems
            .first()
            .map(|p| human_problem(&p.code, &p.detail))
            .unwrap_or_else(|| {
                (
                    "Connection failed.".into(),
                    "Start your SSH tunnel to the farm server or check that farmd is running, then click Retry.".into(),
                )
            });
        out.push_str(&format!(
            "<section class=\"hero hero-error\">\
             <h2>Can't reach the farm at <code>{}</code></h2>\
             <p class=\"error-lead\">{} {}</p>\
             <div class=\"hero-actions\">\
               <button type=\"button\" class=\"ctrl-btn active\" data-retry=\"1\">Retry now</button>\
             </div>\
             </section>",
            esc(host),
            esc(&reason),
            esc(&action),
        ));
        if let Some(cap) = &d.local_capacity {
            out.push_str(&format!(
                "<section><h2>Configured capacity</h2>\
                 <div class=\"metrics-row\"><div class=\"metric-box\">\
                 <div class=\"metric-head\"><span>Configured capacity</span>\
                 <strong>{} · {}</strong></div>\
                 <div class=\"metric-sub\">{} slots · mode: {}</div>\
                 </div></div></section>",
                cores(cap.cpu_millicores),
                bytes(cap.memory_bytes),
                cap.slots,
                esc(&ctrl.mode_label(ctrl_now)),
            ));
        }
        out.push_str(&technical_details(d));
        return out;
    }

    if let Some(u) = d.update_status.as_ref().filter(|u| u.needs_attention()) {
        out.push_str(&format!(
            "<div class=\"banner\"><strong>Automatic updates need attention ({})</strong> — {}</div>",
            esc(&u.outcome),
            esc(&u.detail)
        ));
    }

    out.push_str(&hero_card(d, &ctrl, ctrl_now));

    if !h.problems.is_empty() {
        out.push_str("<ul class=\"problems\">");
        for p in &h.problems {
            let (msg, action) = human_problem(&p.code, &p.detail);
            out.push_str(&format!(
                "<li class=\"{}\"><strong>{}</strong> {}</li>",
                esc(&p.severity),
                esc(&msg),
                esc(&action),
            ));
        }
        out.push_str("</ul>");
    }

    out.push_str(&jobs_card(d));

    out.push_str(&storage_card(d));

    out.push_str(&technical_details(d));
    out
}

pub(crate) struct Request {
    pub(crate) method: String,
    pub(crate) path: String,
    headers: Vec<(String, String)>,
    pub(crate) body: Vec<u8>,
}

/// One request head, strictly. Anything this server doesn't need —
/// a body, chunked framing, an absolute URL, a folded header — is
/// a refusal rather than a guess, because the callers are a browser
/// and a test, and both speak plainly.
fn parse_head(head: &str) -> Result<Request, u16> {
    let mut lines = head.split("\r\n");
    let line = lines.next().ok_or(400u16)?;
    let parts: Vec<&str> = line.split(' ').collect();
    if parts.len() != 3 || !matches!(parts[2], "HTTP/1.1" | "HTTP/1.0") {
        return Err(400);
    }
    let (method, path) = (parts[0], parts[1]);
    if method.is_empty()
        || method.len() > 16
        || !method.bytes().all(|b| b.is_ascii_uppercase())
        || !path.starts_with('/')
        || path.len() > 512
        || path.bytes().any(|b| b <= b' ' || b == 0x7f)
    {
        return Err(400);
    }
    let mut headers = Vec::new();
    for line in lines {
        if line.is_empty() {
            continue;
        }
        let (name, value) = line.split_once(':').ok_or(400u16)?;
        if name.is_empty()
            || name.len() > 64
            || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            || value.len() > 1024
        {
            return Err(400);
        }
        headers.push((name.to_ascii_lowercase(), value.trim().to_string()));
        if headers.len() > 64 {
            return Err(431);
        }
    }
    Ok(Request {
        method: method.into(),
        path: path.into(),
        headers,
        body: Vec::new(),
    })
}

/// A header's one value. Duplicates refuse rather than picking the
/// first, since Host and Authorization are exactly the headers a
/// smuggling attempt would double. Only the five headers this
/// server reads get that check — Host, Origin, Transfer-Encoding,
/// Content-Length, and Authorization on the data endpoints — since
/// a header nobody reads can't smuggle anything here.
pub(crate) fn header<'a>(req: &'a Request, name: &str) -> Result<Option<&'a str>, u16> {
    let mut found = req.headers.iter().filter(|(n, _)| n == name);
    let first = found.next().map(|(_, v)| v.as_str());
    if found.next().is_some() {
        return Err(400);
    }
    Ok(first)
}

/// Constant-time in the token's bytes, with the length difference
/// folded in rather than returned early.
pub(crate) fn token_matches(given: &str, want: &str) -> bool {
    let (g, w) = (given.as_bytes(), want.as_bytes());
    let mut diff = (g.len() ^ w.len()) as u32;
    for (i, byte) in w.iter().enumerate() {
        diff |= u32::from(g.get(i).copied().unwrap_or(0) ^ byte);
    }
    diff == 0
}

pub(crate) struct Response {
    pub(crate) status: u16,
    pub(crate) content_type: &'static str,
    pub(crate) body: Vec<u8>,
    pub(crate) set_cookie: Option<String>,
}

fn cookie_token(req: &Request) -> Option<&str> {
    let raw = header(req, "cookie").ok().flatten()?;
    for part in raw.split(';') {
        if let Some((k, v)) = part.trim().split_once('=') {
            if k.trim() == "farmd_session" && !v.trim().is_empty() {
                return Some(v.trim());
            }
        }
    }
    None
}

fn session_cookie_header(token: &str) -> String {
    format!("farmd_session={token}; HttpOnly; SameSite=Strict; Path=/")
}

pub(crate) fn error(status: u16, code: &str) -> Response {
    Response {
        status,
        content_type: "application/json",
        body: format!("{{\"error\":{code:?}}}\n").into_bytes(),
        set_cookie: None,
    }
}

pub(crate) fn guard(req: &Request, host: &str, methods: &[&str]) -> Result<(), Response> {
    guard_body(req, host, methods, 0)
}

pub(crate) fn guard_body(
    req: &Request,
    host: &str,
    methods: &[&str],
    max_body: usize,
) -> Result<(), Response> {
    if !methods.contains(&req.method.as_str()) {
        return Err(error(405, "method-not-allowed"));
    }
    // Exact bound address: a rebound name resolving to loopback
    // arrives with its own Host, and that's the tell.
    if header(req, "host").map_err(|s| error(s, "bad-request"))? != Some(host) {
        return Err(error(421, "misdirected-request"));
    }
    if header(req, "origin")
        .map_err(|s| error(s, "bad-request"))?
        .is_some_and(|origin| origin != format!("http://{host}"))
    {
        return Err(error(403, "foreign-origin"));
    }
    if header(req, "transfer-encoding")
        .map_err(|s| error(s, "bad-request"))?
        .is_some()
    {
        return Err(error(400, "unexpected-body"));
    }
    if max_body == 0 {
        if header(req, "content-length")
            .map_err(|s| error(s, "bad-request"))?
            .is_some_and(|v| v != "0")
        {
            return Err(error(400, "unexpected-body"));
        }
    } else if let Some(raw) = header(req, "content-length").map_err(|s| error(s, "bad-request"))? {
        let len: usize = raw.parse().map_err(|_| error(400, "bad-request"))?;
        if len > max_body || req.body.len() > max_body {
            return Err(error(413, "body-too-large"));
        }
    }
    Ok(())
}

/// The whole routing and guard decision, apart from the socket, so
/// tests can drive every refusal without a port. The order is the
/// security: method, Host, Origin, and the token all come before
/// the snapshot, so nobody unauthenticated can make farmd poll its
/// backend — on the reference server that poll takes a transaction
/// lock.
fn respond(cache: &Cache, token: &str, host: &str, req: &Request) -> Response {
    let guarded = || guard(req, host, &["GET"]);
    if let Err(r) = guarded() {
        return r;
    }
    let static_page = |content_type, body: &str| Response {
        status: 200,
        content_type,
        body: body.as_bytes().to_vec(),
        set_cookie: None,
    };
    match req.path.as_str() {
        // The shell carries no data and couldn't carry a token
        // either: the fragment never reaches this server.
        "/" => static_page("text/html; charset=utf-8", include_str!("dashboard.html")),
        "/app.js" => static_page(
            "text/javascript; charset=utf-8",
            include_str!("dashboard.js"),
        ),
        "/app.css" => static_page("text/css; charset=utf-8", include_str!("dashboard.css")),
        "/api/dashboard.json" | "/api/dashboard.html" => {
            // A doubled Authorization refuses as a bad request, as
            // a doubled Host does, rather than reading as none.
            let given = match header(req, "authorization") {
                Ok(v) => v.and_then(|v| v.strip_prefix("Bearer ")),
                Err(status) => return error(status, "bad-request"),
            };
            if !given.is_some_and(|g| token_matches(g, token)) {
                return error(401, "unauthorized");
            }
            match cache.snapshot() {
                Ok((json, html)) => {
                    if req.path.ends_with(".json") {
                        Response {
                            status: 200,
                            content_type: "application/json",
                            body: json.into_bytes(),
                            set_cookie: None,
                        }
                    } else {
                        Response {
                            status: 200,
                            content_type: "text/html; charset=utf-8",
                            body: html.into_bytes(),
                            set_cookie: None,
                        }
                    }
                }
                // The cache only ever holds the closed code, so a
                // raw fetch error can't reach this web surface.
                Err(code) => error(500, code),
            }
        }
        // Browsers ask, and a 404 in the console would make a
        // screenshot run report an error nobody caused. The tray
        // draws the real icon; this page doesn't pretend to.
        "/favicon.ico" => Response {
            status: 204,
            content_type: "image/x-icon",
            body: Vec::new(),
            set_cookie: None,
        },
        _ => error(404, "not-found"),
    }
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        204 => "No Content",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        409 => "Conflict",
        404 => "Not Found",
        405 => "Method Not Allowed",
        421 => "Misdirected Request",
        431 => "Request Header Fields Too Large",
        503 => "Service Unavailable",
        _ => "Internal Server Error",
    }
}

fn write_response(stream: &mut impl Write, r: &Response) {
    let mut extra = String::new();
    match r.status {
        401 => extra.push_str("WWW-Authenticate: Bearer\r\n"),
        405 => extra.push_str("Allow: GET\r\n"),
        _ => {}
    }
    if let Some(ref cookie) = r.set_cookie {
        extra.push_str(&format!("Set-Cookie: {cookie}\r\n"));
    }
    let head = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\n\
         Connection: close\r\nCache-Control: no-store\r\n\
         Content-Security-Policy: {CSP}\r\nX-Content-Type-Options: nosniff\r\n\
         Referrer-Policy: no-referrer\r\nCross-Origin-Resource-Policy: same-origin\r\n\
         {extra}\r\n",
        r.status,
        reason(r.status),
        r.content_type,
        r.body.len()
    );
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(&r.body);
    let _ = stream.flush();
}

/// One connection: a capped head under one overall deadline, one
/// request, and a close. No keep-alive, because a dashboard tab
/// makes a handful of requests and then one every five seconds,
/// and a held connection is a slot another local user can sit on.
pub(crate) type Handler = Arc<dyn Fn(&Request) -> Response + Send + Sync>;

pub(crate) fn handle_bridge_stream(stream: TcpStream, handler: &Handler, max_body: usize) {
    handle_within_body(stream, handler, HEAD_DEADLINE, max_body);
}

#[cfg(test)]
fn handle_within(stream: TcpStream, handler: &Handler, head_within: Duration) {
    handle_within_body(stream, handler, head_within, 0);
}

fn handle_within_body(
    stream: TcpStream,
    handler: &Handler,
    head_within: Duration,
    max_body: usize,
) {
    // DeadlineStream gives each read only the time remaining, so a
    // byte trickled inside every per-read window still spends the
    // same one deadline for the whole head.
    let mut stream = DeadlineStream {
        stream: WireStream::Tcp(stream),
        deadline: Instant::now() + head_within,
    };
    let mut head = Vec::new();
    let mut chunk = [0u8; 4096];
    let end = loop {
        // The cap comes first, and each read asks for at most a
        // byte past it. Searching for the terminator first let a
        // final 4 KiB chunk carry a roughly 20 KiB head through a
        // 16 KiB cap, which made the cap a suggestion.
        if head.len() > HEAD_CAP {
            break None;
        }
        if let Some(i) = head.windows(4).position(|w| w == b"\r\n\r\n") {
            break Some(i);
        }
        if head.len() == HEAD_CAP {
            break None;
        }
        let want = (HEAD_CAP + 1 - head.len()).min(chunk.len());
        match stream.read(&mut chunk[..want]) {
            Ok(0) | Err(_) => return,
            Ok(n) => head.extend_from_slice(&chunk[..n]),
        }
    };
    let response = match end {
        None => error(431, "head-too-large"),
        Some(end) if max_body == 0 && head.len() > end + 4 => error(400, "unexpected-body"),
        Some(end) => match std::str::from_utf8(&head[..end]) {
            Err(_) => error(400, "bad-request"),
            Ok(head_str) => match parse_head(head_str) {
                Err(status) => error(status, "bad-request"),
                Ok(mut req) => {
                    if max_body > 0 {
                        match read_request_body(&mut stream, &req, &head[end + 4..], max_body) {
                            Ok(Some(body)) => {
                                req.body = body;
                                handler(&req)
                            }
                            Ok(None) => return,
                            Err(resp) => resp,
                        }
                    } else {
                        handler(&req)
                    }
                }
            },
        },
    };
    // The response gets a fresh deadline once it exists: a slow
    // snapshot fetch shouldn't spend the time the page needs to
    // arrive, and a slow reader shouldn't hold the connection past
    // it either.
    stream.deadline = Instant::now() + RESPONSE_DEADLINE;
    write_response(&mut stream, &response);
    close_gracefully(&mut stream);
}

fn read_request_body(
    stream: &mut DeadlineStream,
    req: &Request,
    extra: &[u8],
    max_body: usize,
) -> Result<Option<Vec<u8>>, Response> {
    if header(req, "transfer-encoding")
        .map_err(|s| error(s, "bad-request"))?
        .is_some()
    {
        return Err(error(400, "unexpected-body"));
    }
    let content_len: usize =
        match header(req, "content-length").map_err(|s| error(s, "bad-request"))? {
            None => 0,
            Some(raw) => raw.parse().map_err(|_| error(400, "bad-request"))?,
        };
    if content_len > max_body {
        return Err(error(413, "body-too-large"));
    }
    if extra.len() > content_len {
        return Err(error(400, "unexpected-body"));
    }
    let mut body = Vec::with_capacity(content_len);
    body.extend_from_slice(extra);
    let mut chunk = [0u8; 4096];
    while body.len() < content_len {
        let want = (content_len - body.len()).min(chunk.len());
        match stream.read(&mut chunk[..want]) {
            Ok(0) | Err(_) => return Ok(None),
            Ok(n) => body.extend_from_slice(&chunk[..n]),
        }
    }
    Ok(Some(body))
}

/// Close without losing the response. An over-cap head or a body
/// leaves bytes this server never read, and closing a socket with
/// unread input resets the connection, which can discard the
/// refusal just written. Half-close first so the reader sees the
/// end, then drain a bounded amount under a short deadline; a
/// client still flooding past either bound gets the reset it earned.
fn close_gracefully(stream: &mut DeadlineStream) {
    let _ = stream.stream.shutdown(std::net::Shutdown::Write);
    stream.deadline = Instant::now() + DRAIN_DEADLINE;
    let mut left = DRAIN_CAP;
    let mut chunk = [0u8; 4096];
    while left > 0 {
        match stream.read(&mut chunk[..left.min(4096)]) {
            Ok(0) | Err(_) => break,
            Ok(n) => left -= n,
        }
    }
}

/// 256 bits, per process, never written to disk. A restart mints a
/// new one: an old tab on a fixed port gets a 401 and says so, while
/// on the default port 0 the new process listens elsewhere and the
/// old tab's disconnected banner is what tells the truth.
pub(crate) fn mint_token() -> Result<String, String> {
    let mut bytes = [0u8; 32];
    random_bytes(&mut bytes).map_err(|e| format!("dashboard-token: {e}"))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// One connection slot, freed when it drops.
struct ConnectionSlot(Arc<AtomicUsize>);

impl Drop for ConnectionSlot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// The one in-flight readable refusal.
struct ShedPermit(Arc<AtomicBool>);

impl Drop for ShedPermit {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

/// How long a failing accept loop waits: briefly at first, since a
/// reset connection is ordinary, and up to a second while the error
/// persists.
fn accept_backoff(errors: u32) -> Duration {
    Duration::from_millis(25u64.saturating_mul(2u64.saturating_pow(errors.min(5))))
        .min(Duration::from_secs(1))
}

/// Serve forever on numeric loopback. The one printed line carries
/// the URL with its token in the fragment, so it's a credential:
/// an interactive terminal is the place for it, and a unit that
/// logs stdout isn't. The tray keeps the token in process instead.
pub(crate) fn loopback(listen: &str) -> Result<SocketAddr, String> {
    let addr: SocketAddr = listen.parse().map_err(|_| {
        format!(
            "bad-listen: {listen:?} (numeric loopback only, such as 127.0.0.1:0; \
             a name could resolve somewhere else)"
        )
    })?;
    if !addr.ip().is_loopback() {
        return Err(format!(
            "non-loopback-listen: {listen} refused; farmd pages are loopback \
             only and have no TLS"
        ));
    }
    Ok(addr)
}

pub(crate) type LogFetcher = Arc<dyn Fn(&str) -> Result<String, String> + Send + Sync>;

pub(crate) struct DashboardControls {
    pub(crate) control: Arc<Mutex<crate::tray::ControlState>>,
    pub(crate) control_path: Option<PathBuf>,
    pub(crate) machine_endpoint: Option<PathBuf>,
    #[cfg(not(windows))]
    pub(crate) veto_file: Option<PathBuf>,
    pub(crate) log_fetcher: Option<LogFetcher>,
}

fn wsl_memory_gib(meminfo: &str) -> Option<u32> {
    let kib: u64 = meminfo.lines().find_map(|line| {
        line.strip_prefix("MemTotal:")?
            .split_whitespace()
            .next()?
            .parse()
            .ok()
    })?;
    u32::try_from(kib.saturating_add(1 << 19) >> 20).ok()
}

fn live_wsl_totals() -> (Option<u32>, Option<u32>) {
    #[cfg(target_os = "linux")]
    {
        let cpus = std::thread::available_parallelism()
            .ok()
            .map(|n| n.get() as u32);
        let mem = std::fs::read_to_string("/proc/meminfo")
            .ok()
            .and_then(|s| wsl_memory_gib(&s));
        (cpus, mem)
    }
    #[cfg(windows)]
    {
        let Ok(output) = crate::win32::running_wsl_totals() else {
            return (None, None);
        };
        let mut lines = output.lines();
        let cpus = lines.next().and_then(|line| line.trim().parse().ok());
        (cpus, wsl_memory_gib(&output))
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    {
        (None, None)
    }
}

pub(crate) fn serve_with_controls(
    provider: Provider,
    listen: &str,
    handoff: bool,
    controls: DashboardControls,
) -> Result<(), String> {
    let addr = loopback(listen)?;
    let source = provider.source();
    let token = mint_token()?;
    let codes = Arc::new(std::sync::Mutex::new(vec![(
        mint_token()?,
        std::time::Instant::now() + Duration::from_secs(15),
    )]));
    let max_body = 4 * 1024;
    serve_loopback_with_body(addr, "dashboard", max_body, move |bound| {
        println!(
            "{}",
            serde_json::json!({
                "dashboard": if handoff {
                    format!("http://{bound}/#code={}", codes.lock().unwrap()[0].0)
                } else {
                    format!("http://{bound}/#token={token}")
                },
                "source": source,
            })
        );
        let _ = std::io::stdout().flush();
        if handoff {
            let codes_stdin = codes.clone();
            let source_stdin = source.to_string();
            std::thread::spawn(move || {
                use std::io::{BufRead, BufReader};
                let stdin = BufReader::new(std::io::stdin());
                for line in stdin.lines() {
                    let Ok(line) = line else {
                        break;
                    };
                    if line.trim() != "mint" {
                        continue;
                    }
                    let Ok(fresh) = mint_token() else {
                        continue;
                    };
                    let now = std::time::Instant::now();
                    {
                        let mut held = codes_stdin.lock().unwrap();
                        held.retain(|(_, until)| now < *until);
                        if held.len() >= 16 {
                            held.remove(0);
                        }
                        held.push((fresh.clone(), now + Duration::from_secs(15)));
                    }
                    println!(
                        "{}",
                        serde_json::json!({
                            "dashboard": format!("http://{bound}/#code={fresh}"),
                            "source": source_stdin,
                        })
                    );
                    let _ = std::io::stdout().flush();
                }
            });
        }
        let cache = Arc::new(Cache::new(provider));
        let host = bound.to_string();
        let controls = Arc::new(controls);
        let mem_policy = Arc::new(Mutex::new(
            controls
                .control_path
                .as_deref()
                .map(crate::policy::ModePolicy::load_beside_control)
                .unwrap_or_default(),
        ));
        Arc::new(move |req: &Request| {
            if req.path == "/api/handoff" && req.method == "POST" {
                if let Err(r) = guard(req, &host, &["POST"]) {
                    return r;
                }
                let given = match header(req, "authorization") {
                    Ok(v) => v
                        .and_then(|v| v.strip_prefix("Bearer "))
                        .map(str::to_string),
                    Err(status) => return error(status, "bad-request"),
                };
                let mut held = codes.lock().unwrap();
                let now = std::time::Instant::now();
                held.retain(|(_, until)| now < *until);
                let matched = given
                    .as_deref()
                    .and_then(|g| held.iter().position(|(c, _)| token_matches(g, c)));
                let Some(pos) = matched else {
                    return error(401, "unauthorized");
                };
                held.remove(pos);
                return Response {
                    status: 200,
                    content_type: "application/json",
                    body: serde_json::json!({"token": token}).to_string().into_bytes(),
                    set_cookie: Some(session_cookie_header(&token)),
                };
            }
            if req.path == "/api/session" && req.method == "POST" {
                if let Err(r) = guard(req, &host, &["POST"]) {
                    return r;
                }
                let given = header(req, "authorization")
                    .ok()
                    .flatten()
                    .and_then(|v| v.strip_prefix("Bearer "));
                if !given.is_some_and(|g| token_matches(g, &token)) {
                    return error(401, "unauthorized");
                }
                return Response {
                    status: 200,
                    content_type: "application/json",
                    body: br#"{"ok":true}"#.to_vec(),
                    set_cookie: Some(session_cookie_header(&token)),
                };
            }
            if req.path == "/api/session" && req.method == "GET" {
                if let Err(r) = guard(req, &host, &["GET"]) {
                    return r;
                }
                if let Ok(Some(site)) = header(req, "sec-fetch-site") {
                    if !matches!(site, "same-origin" | "none") {
                        return error(403, "foreign-origin");
                    }
                }
                if !cookie_token(req).is_some_and(|c| token_matches(c, &token)) {
                    return error(401, "unauthorized");
                }
                return Response {
                    status: 200,
                    content_type: "application/json",
                    body: serde_json::json!({"token": token}).to_string().into_bytes(),
                    set_cookie: None,
                };
            }
            if matches!(req.path.as_str(), "/api/settings" | "/api/wsl-priority")
                && req.method == "GET"
            {
                if let Err(r) = guard(req, &host, &["GET"]) {
                    return r;
                }
                let given = header(req, "authorization")
                    .ok()
                    .flatten()
                    .and_then(|v| v.strip_prefix("Bearer "));
                if !given.is_some_and(|g| token_matches(g, &token)) {
                    return error(401, "unauthorized");
                }
                let wsl_priority = controls.machine_endpoint.as_deref().and_then(|ep| {
                    crate::machine_service::client_fetch_wsl_priority(ep)
                        .ok()
                        .flatten()
                });
                if req.path == "/api/wsl-priority" {
                    return Response {
                        status: 200,
                        content_type: "application/json",
                        body: serde_json::to_vec(&wsl_priority).unwrap(),
                        set_cookie: None,
                    };
                }
                // Shown as they act now, so an install still capped by
                // `farmd mode light` reads Light here.
                let (control, pol) = if let Some(ep) = &controls.machine_endpoint {
                    match crate::machine_service::client_fetch_state(ep) {
                        Ok((control, policy, _)) => (control, policy),
                        Err(_) => return error(502, "machine-service-unavailable"),
                    }
                } else if let Some(path) = &controls.control_path {
                    (
                        crate::tray::ControlState::load(path, now_ms()),
                        crate::policy::ModePolicy::load_beside_control(path),
                    )
                } else {
                    (
                        controls.control.lock().unwrap().clone(),
                        mem_policy.lock().unwrap().clone(),
                    )
                };
                let pol = pol.under_control(&control.mode);
                let wsl = crate::policy::read_wslconfig_summary();
                let farm_slice = crate::policy::read_farm_slice_status();
                let (live_cpus, live_mem_gb) = live_wsl_totals();
                let host_cpus = live_cpus.or(wsl.processors).unwrap_or(16);
                let host_mem = live_mem_gb.or(wsl.memory_gb).unwrap_or(72);
                let reserve_basis = match (live_cpus, live_mem_gb) {
                    (Some(_), Some(_)) => "live WSL",
                    (None, None) if wsl.processors.is_some() && wsl.memory_gb.is_some() => {
                        ".wslconfig"
                    }
                    _ => "available WSL totals and defaults",
                };
                let (full_rc, full_rm) =
                    crate::policy::dev_agent_reserve(host_cpus, host_mem, &pol.full);
                let (light_rc, light_rm) =
                    crate::policy::dev_agent_reserve(host_cpus, host_mem, &pol.light);
                return Response {
                    status: 200,
                    content_type: "application/json",
                    body: serde_json::json!({
                        "policy": pol,
                        "wsl": wsl,
                        "live_wsl": { "cpus": live_cpus, "memory_gb": live_mem_gb },
                        "farm_slice": farm_slice,
                        "wsl_vm_priority": wsl_priority,
                        "dev_agent_reserve": {
                            "basis": reserve_basis,
                            "host_cpus": host_cpus,
                            "host_memory_gb": host_mem,
                            "full": { "cpus": full_rc, "memory_gb": full_rm },
                            "light": { "cpus": light_rc, "memory_gb": light_rm },
                        },
                    })
                    .to_string()
                    .into_bytes(),
                    set_cookie: None,
                };
            }
            if req.path == "/api/settings" && req.method == "POST" {
                if let Err(r) = guard_body(req, &host, &["POST"], max_body) {
                    return r;
                }
                let given = header(req, "authorization")
                    .ok()
                    .flatten()
                    .and_then(|v| v.strip_prefix("Bearer "));
                if !given.is_some_and(|g| token_matches(g, &token)) {
                    return error(401, "unauthorized");
                }
                #[derive(Deserialize)]
                struct WslUpdate {
                    processors: Option<u32>,
                    memory_gb: Option<u32>,
                }
                #[derive(Deserialize)]
                struct SettingsPost {
                    policy: Option<serde_json::Value>,
                    wsl: Option<WslUpdate>,
                }
                let parsed: SettingsPost = match serde_json::from_slice(&req.body) {
                    Ok(v) => v,
                    Err(_) => return error(400, "bad-request"),
                };
                let mut out_wsl = None;
                let mut out_policy = None;
                if let Some(wsl_req) = parsed.wsl {
                    match crate::policy::write_wslconfig_settings(
                        wsl_req.processors,
                        wsl_req.memory_gb,
                    ) {
                        Ok(summary) => out_wsl = Some(summary),
                        Err(e) => {
                            return Response {
                                status: 400,
                                content_type: "application/json",
                                body: serde_json::json!({"error": e}).to_string().into_bytes(),
                                set_cookie: None,
                            };
                        }
                    }
                }
                if let Some(patch) = parsed.policy {
                    let refused = |e: String| Response {
                        status: 400,
                        content_type: "application/json",
                        body: serde_json::json!({"error": e}).to_string().into_bytes(),
                        set_cookie: None,
                    };
                    let saved = if let Some(ep) = &controls.machine_endpoint {
                        crate::machine_service::client_save_policy(ep, &patch)
                    } else if let Some(path) = &controls.control_path {
                        crate::tray::save_settings(path, &patch, now_ms()).inspect(
                            |(control, _)| {
                                let snap =
                                    crate::tray::publish_presence_beside(path, control, now_ms());
                                #[cfg(target_os = "linux")]
                                if let Some(mode) = snap.and_then(|s| s.effective_mode) {
                                    // The worker applies the same caps on its next
                                    // pass, so a refusal here isn't the last word.
                                    let policy =
                                        crate::policy::ModePolicy::load_beside_control(path);
                                    let _ = crate::policy::apply_farm_slice_limits(&mode, &policy);
                                }
                                #[cfg(not(target_os = "linux"))]
                                let _ = snap;
                            },
                        )
                    } else {
                        let mut control = controls.control.lock().unwrap().clone();
                        let held = mem_policy.lock().unwrap().clone();
                        held.patched(&patch, &mut control).map(|p| (control, p))
                    };
                    let (control, pol) = match saved {
                        Ok(saved) => saved,
                        Err(e) => return refused(e),
                    };
                    *controls.control.lock().unwrap() = control;
                    *mem_policy.lock().unwrap() = pol.clone();
                    out_policy = Some(pol);
                    cache.invalidate();
                }
                return Response {
                    status: 200,
                    content_type: "application/json",
                    body: serde_json::json!({
                        "ok": true,
                        "policy": out_policy,
                        "wsl": out_wsl,
                    })
                    .to_string()
                    .into_bytes(),
                    set_cookie: None,
                };
            }
            if req.path == "/api/control" && req.method == "POST" {
                if let Err(r) = guard_body(req, &host, &["POST"], max_body) {
                    return r;
                }
                let given = header(req, "authorization")
                    .ok()
                    .flatten()
                    .and_then(|v| v.strip_prefix("Bearer "));
                if !given.is_some_and(|g| token_matches(g, &token)) {
                    return error(401, "unauthorized");
                }
                #[derive(Deserialize)]
                struct ControlReq {
                    mode: String,
                    #[serde(default)]
                    pause_minutes: Option<u64>,
                    #[serde(default)]
                    full_now: bool,
                }
                let parsed: ControlReq = match serde_json::from_slice(&req.body) {
                    Ok(v) => v,
                    Err(_) => return error(400, "bad-request"),
                };
                let now = now_ms();
                let next = if parsed.full_now {
                    if parsed.mode != "full" || parsed.pause_minutes.is_some() {
                        return error(400, "bad-full-now");
                    }
                    if let Some(ref ep) = controls.machine_endpoint {
                        match crate::machine_service::client_send_control(ep, "mode-full-now") {
                            Ok(v) => v,
                            Err(_) => return error(409, "full-now-requires-presence"),
                        }
                    } else {
                        let mut v = controls
                            .control_path
                            .as_deref()
                            .map(|path| crate::tray::ControlState::load(path, now))
                            .unwrap_or_else(|| controls.control.lock().unwrap().clone());
                        let policy = controls
                            .control_path
                            .as_deref()
                            .map(crate::policy::ModePolicy::load_beside_control)
                            .unwrap_or_else(|| mem_policy.lock().unwrap().clone());
                        if !v.request_full_now(crate::tray::host().presence_signals(), &policy, now)
                        {
                            return error(409, "full-now-requires-presence");
                        }
                        if let Some(path) = &controls.control_path {
                            if v.save(path).is_err() {
                                return error(500, "control-save-failed");
                            }
                            let _ = crate::tray::publish_presence_beside(path, &v, now);
                        }
                        v
                    }
                } else if let Some(ref ep) = controls.machine_endpoint {
                    match crate::machine_service::client_send_control_mode(
                        ep,
                        &parsed.mode,
                        parsed.pause_minutes,
                    ) {
                        Ok(v) => v,
                        Err(_) => return error(502, "machine-service-unavailable"),
                    }
                } else {
                    match crate::tray::ControlState::from_mode(
                        &parsed.mode,
                        parsed.pause_minutes,
                        now,
                    ) {
                        Ok(mut v) => {
                            if matches!(parsed.mode.as_str(), "full" | "light") {
                                v.full_now_since_ms = controls
                                    .control_path
                                    .as_deref()
                                    .map(|path| crate::tray::ControlState::load(path, now))
                                    .unwrap_or_else(|| controls.control.lock().unwrap().clone())
                                    .full_now_since_ms;
                            }
                            if let Some(path) = &controls.control_path {
                                let _ = v.save(path);
                                let _ = crate::tray::publish_presence_beside(path, &v, now);
                            }
                            v
                        }
                        Err(_) => return error(400, "bad-control-mode"),
                    }
                };
                #[cfg(not(windows))]
                if let Some(veto) = &controls.veto_file {
                    crate::tray::sync_veto_file(veto, &next, now);
                }
                *controls.control.lock().unwrap() = next.clone();
                cache.invalidate();
                return Response {
                    status: 200,
                    content_type: "application/json",
                    body: serde_json::json!({"control": next})
                        .to_string()
                        .into_bytes(),
                    set_cookie: None,
                };
            }
            if req.method == "GET" && req.path.starts_with("/api/job-log?") {
                if let Err(r) = guard(req, &host, &["GET"]) {
                    return r;
                }
                let given = header(req, "authorization")
                    .ok()
                    .flatten()
                    .and_then(|v| v.strip_prefix("Bearer "));
                if !given.is_some_and(|g| token_matches(g, &token)) {
                    return error(401, "unauthorized");
                }
                let query = req.path.strip_prefix("/api/job-log?").unwrap_or("");
                let job_id = query.strip_prefix("job=").unwrap_or("");
                if job_id.is_empty()
                    || job_id.len() > 64
                    || !job_id
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
                {
                    return error(400, "bad-job-id");
                }
                let log_text = match &controls.log_fetcher {
                    Some(fetch) => match fetch(job_id) {
                        Ok(text) => text,
                        Err(e) => format!("Could not load log for {job_id}: {e}"),
                    },
                    None => format!("No live log available for {job_id} in sample snapshot mode."),
                };
                return Response {
                    status: 200,
                    content_type: "application/json",
                    body: serde_json::json!({"job": job_id, "log": log_text})
                        .to_string()
                        .into_bytes(),
                    set_cookie: None,
                };
            }
            respond(&cache, &token, &host, req)
        })
    })
}

/// The loopback server both pages share: bound heads, one request
/// per connection, a connection cap, and the guard in [`guard`].
/// `make` receives the bound address, since the Host check needs it
/// exact, and returns the routing.
pub(crate) fn serve_loopback_with_body(
    addr: SocketAddr,
    what: &str,
    max_body: usize,
    make: impl FnOnce(SocketAddr) -> Handler,
) -> Result<(), String> {
    let listener = TcpListener::bind(addr).map_err(|e| format!("bind {addr}: {e}"))?;
    let bound = listener
        .local_addr()
        .map_err(|e| format!("{what} local address: {e}"))?;
    let handler = make(bound);
    let live = Arc::new(AtomicUsize::new(0));
    // One shed at a time. Writing the 503 and draining for up to
    // half a second used to happen inside the accept loop, so each
    // excess connection stalled accepting; spawning a drainer per
    // excess connection would instead let a flood make threads
    // without bound. One permit keeps the refusal readable for the
    // first caller past the cap and drops the rest at once.
    let shedding = Arc::new(AtomicBool::new(false));
    let mut accept_errors = 0u32;
    loop {
        let stream = match listener.accept() {
            Ok((stream, _)) => {
                accept_errors = 0;
                stream
            }
            Err(_) => {
                // A persistent accept error (a full descriptor table
                // is the realistic one) mustn't spin a core.
                std::thread::sleep(accept_backoff(accept_errors));
                accept_errors = accept_errors.saturating_add(1);
                continue;
            }
        };
        if live.fetch_add(1, Ordering::SeqCst) >= CONNECTION_CAP {
            live.fetch_sub(1, Ordering::SeqCst);
            if shedding
                .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                .is_ok()
            {
                let flag = shedding.clone();
                let spawned = std::thread::Builder::new().spawn(move || {
                    let _permit = ShedPermit(flag);
                    let mut stream = DeadlineStream {
                        stream: WireStream::Tcp(stream),
                        deadline: Instant::now() + RESPONSE_DEADLINE,
                    };
                    write_response(&mut stream, &error(503, "too-many-connections"));
                    close_gracefully(&mut stream);
                });
                if spawned.is_err() {
                    shedding.store(false, Ordering::SeqCst);
                }
            }
            // Past the one readable refusal, a caller gets a closed
            // socket. Another local user can still deny this page by
            // holding every slot with trickled heads — the slots
            // recycle on the head deadline, and no loopback server
            // can tell the donor from a neighbour before a head
            // arrives — but they get no data, and they can't stall
            // accepting or grow threads.
            continue;
        }
        let (handler, live) = (handler.clone(), live.clone());
        let slot = ConnectionSlot(live.clone());
        // The slot frees on the way out however the handler ends,
        // and a spawn that fails drops the closure with it.
        // Decrementing after `handle` meant a panicking handler
        // kept its slot for good, and enough panics would pin the
        // server at 503.
        let _ = std::thread::Builder::new().spawn(move || {
            let _slot = slot;
            handle_within_body(stream, &handler, HEAD_DEADLINE, max_body);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicU32};

    fn fixture_doc(name: &str) -> Dashboard {
        let bytes: &[u8] = match name {
            "busy" => include_bytes!("../tests/fixtures/dashboard-busy.json"),
            "degraded" => include_bytes!("../tests/fixtures/dashboard-degraded.json"),
            _ => include_bytes!("../tests/fixtures/dashboard-down.json"),
        };
        fixture(bytes).unwrap()
    }

    #[test]
    fn full_now_control_shows_live_caps_timeout_and_checked_state() {
        let control = crate::tray::ControlState::from_mode("light", None, 1).unwrap();
        let mut policy = crate::policy::ModePolicy {
            away_after_mins: 7,
            ..Default::default()
        };
        policy.full.cpus = 10;
        let html = control_buttons(&control, &policy, true, 1);
        assert!(html.contains("aria-pressed=\"true\" data-mode=\"full\" data-mode-now"));
        assert!(html.contains(&esc(
            "✓ Full now: 10 CPUs / 48 GB (until you're away 7 min)"
        )));
        // The away and present choices are settings, not buttons beside Pause.
        assert!(!html.contains("data-mode=\"light\"") && !html.contains("away:"));
    }

    #[test]
    fn server_connection_and_machine_accounts_render_independently_of_jobs() {
        let mut d = fixture_doc("busy");
        d.server_target = Some("https://farm.example.com/farm-api/v1".into());
        d.install_scope = Some("machine".into());
        d.worker_os_user = Some("Ryan & co".into());
        d.viewer_os_user = Some("Julian <viewer>".into());
        let now = d.health.generated_ms;
        d.last_server_poll_ms = Some(now - 3_000);
        let html = render(&d);
        assert!(html.contains("Connected · Healthy</strong><span> · farm.example.com"));
        assert!(html.contains(">3 s ago</span>"));
        assert!(html.contains("Machine worker running as <strong>Ryan &amp; co</strong>"));
        assert!(html.contains("You are signed in as <strong>Julian &lt;viewer&gt;</strong>"));

        d.health.backend.reachable = false;
        d.worker_os_user = Some("SYSTEM".into());
        assert!(render(&d).contains("Reconnecting</strong>"));
        d.health.generated_ms += 30_000;
        let html = render(&d);
        assert!(html.contains("Disconnected</strong>"));
        assert!(html.contains("Running as Windows service (<strong>SYSTEM</strong>)"));
        assert!(html.contains(">33 s ago</span>"));

        d.last_server_poll_ms = None;
        d.viewer_os_user = Some("system".into());
        let html = render(&d);
        assert!(html.contains("none observed"));
        assert!(!html.contains("You are signed in as"));
    }

    #[test]
    fn fixtures_parse_and_a_replay_cannot_look_live() {
        for name in ["busy", "degraded", "down"] {
            let d = fixture_doc(name);
            assert_eq!(d.source, "fixture");
            let page = render(&d);
            assert!(page.contains("Sample snapshot"), "{name}");
            assert!(page.contains("Technical details"), "{name}");
            assert!(!page.contains("000000000"), "{name} showed zero commit");
            if name == "down" {
                assert!(page.contains("Can't reach the farm at"), "{name}");
            } else {
                for panel in ["Jobs", "Storage"] {
                    assert!(page.contains(panel), "{name} lacks {panel}");
                }
                assert!(!page.contains("<h2>Workers"), "{name} lists the farm");
            }
        }
        // A file claiming to be live comes back a fixture anyway.
        let live = include_str!("../tests/fixtures/dashboard-busy.json")
            .replace("\"fixture\"", "\"live\"");
        assert_eq!(fixture(live.as_bytes()).unwrap().source, "fixture");
        assert!(fixture(b"{}").err().unwrap().starts_with("bad-fixture:"));
        assert!(fixture(b"nope").err().unwrap().starts_with("bad-fixture:"));
    }

    #[test]
    fn light_mode_does_not_clamp_running_allocations_to_the_smaller_offer() {
        let mut d = fixture_doc("busy");
        let w = d.health.workers.as_mut().unwrap();
        w.items.truncate(1);
        let worker = w.items.first_mut().unwrap();
        worker.stale = false;
        worker.vetoed = false;
        worker.running = 4;
        worker.cpu_millicores = 16000;
        worker.free_cpu_millicores = 0;
        worker.budget_percent = Some(50);
        w.allocated_fresh_cpu_millicores = Some(16000);
        d.jobs_worker = Some(worker.id.clone());
        d.job_rows = (0..4)
            .map(|i| JobRow {
                id: format!("job-{i}"),
                label: "stage 2".into(),
                profile: "compute".into(),
                class: "batch".into(),
                state: "running".into(),
                worker: d.jobs_worker.clone(),
                cpu_millicores: Some(4000),
                ..JobRow::default()
            })
            .collect();
        let page = render(&d);
        assert!(
            page.contains("16.0 CPUs allocated · 8.0 CPUs offered"),
            "{page}"
        );
        assert!(
            page.contains("aria-valuetext=\"16.0 CPUs allocated of 8.0 CPUs offered\""),
            "{page}"
        );
        assert!(
            page.contains("4 jobs running above the current offer"),
            "{page}"
        );
    }

    #[test]
    fn job_rows_carry_what_the_page_sorts_and_filters_by() {
        let mut d = fixture_doc("busy");
        d.jobs_worker = Some("wg".into());
        d.jobs_queued = Some(7);
        let train = JobRow {
            id: "job-1".into(),
            label: "epoch".into(),
            profile: "gpu-train".into(),
            class: "batch".into(),
            state: "running".into(),
            worker: Some("wg".into()),
            running_ms: Some(61_000),
            started_ms: Some(1000),
            cpu_millicores: Some(4000),
            memory_bytes: Some(2 << 30),
            gpu: Some(true),
            category: Some("training".into()),
            ..JobRow::default()
        };
        // A job from a server that sends none of the new fields.
        let old = JobRow {
            id: "job-2".into(),
            state: "queued".into(),
            class: "ci".into(),
            profile: "check".into(),
            ..JobRow::default()
        };
        d.job_rows = vec![train, old];
        let page = render(&d);
        for said in [
            "data-category=\"training\" data-class=\"batch\" data-profile=\"gpu-train\" data-gpu=\"1\" \
             data-cpu=\"4000\" data-ram=\"2147483648\" data-start=\"1000\"",
            "<option value=\"training\">training</option>",
            "<option value=\"ci\">ci</option>",
            "<select data-job-filter=\"state\"><option value=\"\">All</option><option value=\"queued\">",
            "data-sort=\"ram\"",
            "data-sort=\"start\"",
            "…and 6 more queued",
        ] {
            assert!(page.contains(said), "{said} missing: {page}");
        }
        assert_eq!(page.matches("Machine: wg").count(), 1);
        assert!(page.contains("<h3>Running jobs</h3>"), "{page}");
        assert!(
            page.contains("CPU 4.0 CPUs · RAM 2.0 GiB · GPU Requested"),
            "{page}"
        );
        assert!(!page.contains("Icon colors"));
        d.job_rows[0].category = Some("\"><script>".into());
        assert!(!render(&d).contains("<script>"));
    }

    #[test]
    fn a_failed_service_update_is_shown_and_a_good_one_is_not() {
        let mut d = fixture_doc("busy");
        let status = |outcome: &str| crate::machine_update::UpdateStatus {
            schema: "farmd/update-status/v1".into(),
            outcome: outcome.into(),
            detail: "no <release> key".into(),
            checked_ms: 1,
        };
        d.update_status = Some(status("off"));
        assert!(render(&d).contains("no &lt;release&gt; key"));
        d.update_status = Some(status("current"));
        assert!(!render(&d).contains("Automatic updates need attention"));
    }

    #[test]
    fn wsl_live_totals_parse_vm_memtotal() {
        assert_eq!(
            wsl_memory_gib(
                "16
MemTotal: 73400320 kB
MemAvailable: 1248 kB"
            ),
            Some(70)
        );
        assert_eq!(wsl_memory_gib("MemAvailable: 73400320 kB"), None);
    }

    #[test]
    fn the_hero_uses_the_worker_roster_when_client_cannot_see_submissions() {
        let mut d = fixture_doc("busy");
        d.health.jobs.as_mut().unwrap().by_state.running = 0;
        d.jobs_worker = Some("wg".into());
        d.job_rows = vec![JobRow {
            id: "job-local".into(),
            label: "batch 1".into(),
            profile: "compute".into(),
            class: "batch".into(),
            state: "running".into(),
            worker: Some("wg".into()),
            running_ms: Some(500),
            progress: Some("shard 4".into()),
            cpu_millicores: Some(2500),
            ..JobRow::default()
        }];
        let page = render(&d);
        assert!(page.contains("Running 1 job"));
        assert!(page.contains("batch 1") && page.contains("shard 4"));
        assert!(page.contains("2.5 CPU"));
        assert!(!page.contains("data-log-job=\"job-local\""));
    }

    #[test]
    fn the_unproven_panels_name_themselves_rather_than_showing_zeroes() {
        let d = fixture_doc("busy");
        assert_eq!(d.gpu.reason.as_deref(), Some("no-gpu-model"));
        assert_eq!(d.virtual_machines.reason.as_deref(), Some("no-vm-records"));
        assert_eq!(d.virtual_machines.kvm_profiles, Some(1));
        assert_eq!(d.donated.scope, "retained-terminal-only");
        assert_eq!(d.donated.cpu_time_ms, None);
        let page = render(&d);
        assert!(page.contains("Not yet measured: GPU usage, cumulative CPU time, VM installs."));
        assert!(page.contains("1000 terminal jobs"));
        let mut h = fixture_doc("down").health;
        h.jobs = None;
        let built = build(h, None, storage_not_configured());
        assert_eq!(built.donated.scope, "unavailable");
        assert_eq!(built.donated.terminal_jobs, None);
        assert_eq!(built.local_storage.status, "not-configured");
        assert_eq!(built.virtual_machines.kvm_profiles, None);
    }

    #[test]
    fn a_dashboard_without_worker_details_has_no_orphaned_legend() {
        let page = render(&build(
            fixture_doc("busy").health,
            None,
            storage_not_configured(),
        ));
        assert!(page.contains("Auto-refreshes every 5 s"), "{page}");
        assert!(!page.contains("Icon colors:"), "{page}");
    }

    #[test]
    fn presence_throttled_idle_worker_reports_zero_job_cpus_allocated_and_portal_link() {
        let mut doc = fixture_doc("busy");
        doc.server_target = Some("https://farm.example.com/farm-api/v1".into());
        if let Some(ref mut j) = doc.health.jobs {
            j.by_state.running = 0;
            j.by_state.queued = 0;
        }
        doc.health.workers = Some(crate::health::Workers {
            total: 4,
            fresh: 2,
            stale: 2,
            can_claim: 2,
            vetoed: 0,
            governed: 0,
            frozen: 0,
            running_reported: 0,
            allocated_fresh_cpu_millicores: None,
            allocated_fresh_memory_bytes: None,
            capacity_fresh: crate::health::Capacity {
                slots: 17,
                cpu_millicores: 17_000,
                free_cpu_millicores: 9_000,
                memory_bytes: 49 * (1u64 << 30),
                free_memory_bytes: 25 * (1u64 << 30),
                disk_bytes: 20 * (1u64 << 30),
                free_disk_bytes: 20 * (1u64 << 30),
            },
            items: vec![
                crate::health::WorkerItem {
                    id: "desk1".into(),
                    stale: false,
                    vetoed: false,
                    can_claim: true,
                    running: 0,
                    slots: 16,
                    cpu_millicores: 16_000,
                    free_cpu_millicores: 8_000,
                    memory_bytes: 48 * (1u64 << 30),
                    free_memory_bytes: 24 * (1u64 << 30),
                    disk_bytes: 10 * (1u64 << 30),
                    free_disk_bytes: 10 * (1u64 << 30),
                    age_ms: 3_000,
                    governor: None,
                    gpu_memory_bytes: Some(16 * (1u64 << 30)),
                    free_gpu_memory_bytes: Some(8 * (1u64 << 30)),
                    budget_percent: Some(50),
                    budget_reason: Some("desktop-active".into()),
                    mode_offer: None,
                    cuda_probe_status: None,
                },
                crate::health::WorkerItem {
                    id: "srv1".into(),
                    stale: false,
                    vetoed: false,
                    can_claim: true,
                    running: 0,
                    slots: 1,
                    cpu_millicores: 1_000,
                    free_cpu_millicores: 1_000,
                    memory_bytes: 1u64 << 30,
                    free_memory_bytes: 1u64 << 30,
                    disk_bytes: 10 * (1u64 << 30),
                    free_disk_bytes: 10 * (1u64 << 30),
                    age_ms: 4_000,
                    governor: None,
                    gpu_memory_bytes: None,
                    free_gpu_memory_bytes: None,
                    budget_percent: None,
                    budget_reason: None,
                    mode_offer: None,
                    cuda_probe_status: None,
                },
            ],
            items_omitted: 0,
        });
        let mut unbound = doc.clone();
        let totals = &mut unbound.health.jobs.as_mut().unwrap().by_state;
        totals.running = 2;
        totals.queued = 5;
        for id in ["desk1", "srv1"] {
            unbound.job_rows.push(JobRow {
                id: format!("job-{id}"),
                label: format!("Job on {id}"),
                state: "running".into(),
                worker: Some(id.into()),
                ..JobRow::default()
            });
        }
        let unbound_page = render(&unbound);
        assert!(unbound_page.contains("Running 2 jobs"));
        assert!(unbound_page.contains("Job on desk1"));
        assert!(unbound_page.contains("Job on srv1"));
        assert!(!unbound_page.contains("Machine:"));
        assert!(!unbound_page.contains("current-jobs"));
        unbound.job_rows.clear();
        let summary = render(&unbound);
        assert!(summary.contains("<span class=\"big\">5</span> <span class=\"muted\">queued"));
        doc.jobs_worker = Some("desk1".into());
        let page = render(&doc);
        assert!(
            page.contains("0.0 CPUs allocated · 8.0 CPUs offered"),
            "{page}"
        );
        assert!(!page.contains("srv1"), "another worker is shown: {page}");
        assert!(page.contains("href=\"https://farm.example.com\""), "{page}");
        assert!(page.contains("No farm jobs running"), "{page}");
        assert!(!page.contains("Idle · Full"), "{page}");

        // Failed CUDA probe status renders clearly on the worker card.
        let mut bad_doc = doc.clone();
        bad_doc.health.workers.as_mut().unwrap().items[0].cuda_probe_status = Some("failed".into());
        let bad_page = render(&bad_doc);
        assert!(
            bad_page.contains("CUDA probe FAILED (GPU gated off)"),
            "{bad_page}"
        );
    }

    #[test]
    fn down_is_red_and_a_fixture_doesnt_call_itself_current() {
        let page = render(&fixture_doc("down"));
        assert!(page.contains("dot red"), "{page}");
        assert!(page.contains("Can't reach the farm at"), "{page}");
        assert!(page.contains("backend-unreachable"), "{page}");
        let busy = render(&fixture_doc("busy"));
        let busy_header = busy.split_once("</header>").unwrap().0;
        // Live presence can put a busy machine in either Full or Light mode.
        assert!(
            busy_header.contains("class=\"dot green\"")
                || busy_header.contains("class=\"dot amber\""),
            "{busy_header}"
        );
        assert!(busy.contains("<span>CPU</span>"), "{busy}");
        assert!(busy.contains("Local storage tiers"), "{busy}");
        let deg = render(&fixture_doc("degraded"));
        assert!(deg.contains("dot amber"), "{deg}");
        assert!(deg.contains("59.0 GiB of 64.0 GiB"), "{deg}");
    }

    #[test]
    fn a_canary_worker_id_stays_text() {
        let mut d = fixture_doc("busy");
        d.health.workers.as_mut().unwrap().items[0].id = "<script>alert(1)</script>".into();
        d.jobs_worker = Some("<script>alert(1)</script>".into());
        d.health.problems.push(crate::health::Problem {
            code: "\"><img src=x onerror=alert(1)>".into(),
            severity: "degraded".into(),
            detail: "a & b 'quoted'".into(),
        });
        let page = render(&d);
        assert!(!page.contains("<script>alert"), "{page}");
        assert!(!page.contains("<img src=x"), "{page}");
        assert!(page.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));
        assert!(page.contains("a &amp; b &#39;quoted&#39;"));
    }

    #[test]
    fn figures_read_the_way_the_guide_writes_them() {
        assert_eq!(bytes(0), "0 B");
        assert_eq!(bytes(1023), "1023 B");
        assert_eq!(bytes(1536), "1.5 KiB");
        assert_eq!(bytes(64 * 1024 * 1024 * 1024), "64.0 GiB");
        assert_eq!(bytes(u64::MAX), "16383.9 PiB");
        assert_eq!(cores(16000), "16 CPU");
        assert_eq!(cores(14400), "14.4 CPU");
        assert_eq!(cores(250), "0.2 CPU");
        assert_eq!(duration(800), "800 ms");
        assert_eq!(duration(14 * 60000), "14 min");
        assert_eq!(duration(3 * 86400000 + 5 * 3600000), "3 d 5 h");
        assert_eq!(bar(1, 0), "");
        assert_eq!(utilization_tone(0, 0), ("util-none", None));
        assert!(bar(95, 100).contains("class=\"util-good\""));
        assert!(bar(70, 100).contains("class=\"util-warn\""));
        assert!(bar(25, 100).contains("class=\"util-low\""));
        assert!(bar(u64::MAX, u64::MAX).contains("value=\"100\""));
        for (ms, want) in [
            (0, "1970-01-01 00:00:00 UTC"),
            (1709251199000, "2024-02-29 23:59:59 UTC"),
            (1709251200000, "2024-03-01 00:00:00 UTC"),
            (951825600000, "2000-02-29 12:00:00 UTC"),
            (1797364281000, "2026-12-15 19:51:21 UTC"),
        ] {
            assert_eq!(utc(ms), want, "{ms}");
        }
    }

    /// A clock a test can move, including while a request queues
    /// behind the cache lock. The cache reads it only once the lock
    /// is held, which is the whole point of the seam's shape: an
    /// injected instant passed in on arrival couldn't tell a queued
    /// request from a prompt one.
    #[derive(Clone)]
    struct TestClock(Arc<Mutex<Instant>>);

    impl TestClock {
        fn new(t: Instant) -> TestClock {
            TestClock(Arc::new(Mutex::new(t)))
        }
        fn set(&self, t: Instant) {
            *self.0.lock().unwrap() = t;
        }
        fn cache(&self, provider: Provider) -> Cache {
            let clock = self.clone();
            Cache::with_clock(provider, Box::new(move || *clock.0.lock().unwrap()))
        }
    }

    fn snapshot_at(
        cache: &Cache,
        clock: &TestClock,
        t: Instant,
    ) -> Result<(String, String), &'static str> {
        clock.set(t);
        cache.snapshot()
    }

    /// A cache whose provider counts its fetches, so a test can say
    /// how often the backend was really polled.
    fn counting(doc: Dashboard) -> (Cache, Arc<AtomicU32>) {
        counting_on(doc, &TestClock::new(Instant::now()))
    }

    fn counting_on(doc: Dashboard, clock: &TestClock) -> (Cache, Arc<AtomicU32>) {
        let n = Arc::new(AtomicU32::new(0));
        let seen = n.clone();
        let cache = clock.cache(Provider::Live(Box::new(move || {
            seen.fetch_add(1, Ordering::SeqCst);
            Ok(doc.clone())
        })));
        (cache, n)
    }

    #[test]
    fn many_tabs_poll_the_backend_once_and_a_busy_one_less() {
        let t0 = Instant::now();
        let clock = TestClock::new(t0);
        let (cache, n) = counting_on(fixture_doc("busy"), &clock);
        for _ in 0..20 {
            snapshot_at(&cache, &clock, t0).unwrap();
        }
        snapshot_at(&cache, &clock, t0 + Duration::from_millis(4999)).unwrap();
        assert_eq!(n.load(Ordering::SeqCst), 1);
        snapshot_at(&cache, &clock, t0 + Duration::from_secs(5)).unwrap();
        assert_eq!(n.load(Ordering::SeqCst), 2);

        // Busy doubles the floor each time it answers that way, and
        // the ceiling holds however long it stays sick.
        let mut sick = fixture_doc("down");
        sick.health.problems[0].code = "backend-busy".into();
        assert_eq!(poll_floor(&sick, 0), Duration::from_secs(10));
        assert_eq!(poll_floor(&sick, 1), Duration::from_secs(20));
        assert_eq!(poll_floor(&sick, 99), Duration::from_secs(60));
        assert_eq!(poll_floor(&fixture_doc("busy"), 99), POLL_FLOOR);
        let (cache, n) = counting_on(sick, &clock);
        snapshot_at(&cache, &clock, t0).unwrap();
        snapshot_at(&cache, &clock, t0 + Duration::from_secs(9)).unwrap();
        assert_eq!(n.load(Ordering::SeqCst), 1, "the first busy floor is 10 s");
        snapshot_at(&cache, &clock, t0 + Duration::from_secs(10)).unwrap();
        snapshot_at(&cache, &clock, t0 + Duration::from_secs(29)).unwrap();
        assert_eq!(n.load(Ordering::SeqCst), 2, "the second is 20 s");
    }

    #[test]
    fn a_failed_fetch_is_cached_closed_and_backs_off_on_repeat() {
        for (sick_before, want) in [(0, 5), (1, 10), (2, 20), (3, 40), (4, 60), (99, 60)] {
            assert_eq!(
                failure_floor(sick_before),
                Duration::from_secs(want),
                "{sick_before} already sick"
            );
        }
        // Every fetch fails with a path in it except the fourth,
        // which answers healthily.
        let t0 = Instant::now();
        let clock = TestClock::new(t0);
        let doc = fixture_doc("busy");
        let n = Arc::new(AtomicU32::new(0));
        let seen = n.clone();
        let cache = clock.cache(Provider::Live(Box::new(move || {
            if seen.fetch_add(1, Ordering::SeqCst) + 1 == 4 {
                Ok(doc.clone())
            } else {
                Err("/private/worker.json: canary".to_string())
            }
        })));
        let at = |ms| t0 + Duration::from_millis(ms);
        // The closed code is all that stands, and it stands for the
        // whole five-second floor however many tabs ask.
        for _ in 0..20 {
            assert_eq!(
                snapshot_at(&cache, &clock, t0).unwrap_err(),
                "dashboard-snapshot-failed"
            );
        }
        assert_eq!(
            snapshot_at(&cache, &clock, at(4999)).unwrap_err(),
            "dashboard-snapshot-failed"
        );
        assert_eq!(n.load(Ordering::SeqCst), 1, "a failure wasn't cached");
        // Each repeat doubles the time before the next fetch.
        snapshot_at(&cache, &clock, at(5000)).unwrap_err();
        snapshot_at(&cache, &clock, at(14999)).unwrap_err();
        assert_eq!(n.load(Ordering::SeqCst), 2, "the repeat floor is 10 s");
        snapshot_at(&cache, &clock, at(15000)).unwrap_err();
        snapshot_at(&cache, &clock, at(34999)).unwrap_err();
        assert_eq!(n.load(Ordering::SeqCst), 3, "the next floor is 20 s");
        // Recovery is cached as a snapshot again, and it clears the
        // backoff: the failure after it gets five seconds, not forty.
        snapshot_at(&cache, &clock, at(35000)).unwrap();
        snapshot_at(&cache, &clock, at(39999)).unwrap();
        assert_eq!(n.load(Ordering::SeqCst), 4);
        snapshot_at(&cache, &clock, at(40000)).unwrap_err();
        snapshot_at(&cache, &clock, at(44999)).unwrap_err();
        assert_eq!(n.load(Ordering::SeqCst), 5);
        snapshot_at(&cache, &clock, at(45000)).unwrap_err();
        assert_eq!(
            n.load(Ordering::SeqCst),
            6,
            "a healthy answer didn't clear the backoff"
        );

        // Busy and failed share the count, so a failure after a busy
        // answer doesn't drop back to the five-second floor.
        let mut sick = fixture_doc("down");
        sick.health.problems[0].code = "backend-busy".into();
        let n = Arc::new(AtomicU32::new(0));
        let seen = n.clone();
        let cache = clock.cache(Provider::Live(Box::new(move || {
            if seen.fetch_add(1, Ordering::SeqCst) == 0 {
                Ok(sick.clone())
            } else {
                Err("/private/worker.json: canary".to_string())
            }
        })));
        snapshot_at(&cache, &clock, t0).unwrap();
        snapshot_at(&cache, &clock, at(9999)).unwrap();
        snapshot_at(&cache, &clock, at(10000)).unwrap_err();
        snapshot_at(&cache, &clock, at(19999)).unwrap_err();
        assert_eq!(n.load(Ordering::SeqCst), 2, "busy then failed reset");
        snapshot_at(&cache, &clock, at(20000)).unwrap_err();
        assert_eq!(n.load(Ordering::SeqCst), 3);
    }

    fn request(head: &str) -> Request {
        parse_head(head).unwrap()
    }

    #[test]
    fn nobody_unauthenticated_can_make_farmd_poll() {
        let (cache, n) = counting(fixture_doc("busy"));
        let host = "127.0.0.1:9999";
        for (head, want) in [
            (
                "GET /api/dashboard.json HTTP/1.1\r\nHost: 127.0.0.1:9999",
                401,
            ),
            (
                "GET /api/dashboard.json HTTP/1.1\r\nHost: 127.0.0.1:9999\r\n\
                 Authorization: Bearer wrong",
                401,
            ),
            // DNS rebinding: the name resolved to loopback, and its
            // Host gives it away even with a token.
            (
                "GET /api/dashboard.json HTTP/1.1\r\nHost: evil.example\r\n\
                 Authorization: Bearer secret",
                421,
            ),
            (
                "GET /api/dashboard.json HTTP/1.1\r\nHost: 127.0.0.1:9999\r\n\
                 Origin: https://evil.example\r\nAuthorization: Bearer secret",
                403,
            ),
            (
                "POST /api/dashboard.json HTTP/1.1\r\nHost: 127.0.0.1:9999",
                405,
            ),
            (
                "OPTIONS /api/dashboard.json HTTP/1.1\r\nHost: 127.0.0.1:9999",
                405,
            ),
            (
                "GET /api/dashboard.json HTTP/1.1\r\nHost: 127.0.0.1:9999\r\n\
                 Host: evil.example",
                400,
            ),
            (
                "GET /api/dashboard.json HTTP/1.1\r\nHost: 127.0.0.1:9999\r\n\
                 Content-Length: 3",
                400,
            ),
            // A doubled Authorization is a bad request, not an
            // absent one: reading it as none would answer 401 to
            // exactly the smuggling shape the Host check refuses.
            (
                "GET /api/dashboard.json HTTP/1.1\r\nHost: 127.0.0.1:9999\r\n\
                 Authorization: Bearer secret\r\nAuthorization: Bearer secret",
                400,
            ),
            (
                "GET /api/dashboard.json HTTP/1.1\r\nHost: 127.0.0.1:9999\r\n\
                 Origin: http://127.0.0.1:9999\r\nOrigin: http://127.0.0.1:9999",
                400,
            ),
            ("GET /etc/passwd HTTP/1.1\r\nHost: 127.0.0.1:9999", 404),
            ("GET /api/dashboard.json HTTP/1.1", 421),
        ] {
            assert_eq!(
                respond(&cache, "secret", host, &request(head)).status,
                want,
                "{head}"
            );
        }
        assert_eq!(
            n.load(Ordering::SeqCst),
            0,
            "a refused caller polled the backend"
        );
        let ok = request(
            "GET /api/dashboard.json HTTP/1.1\r\nHost: 127.0.0.1:9999\r\n\
             Origin: http://127.0.0.1:9999\r\nAuthorization: Bearer secret",
        );
        let r = respond(&cache, "secret", host, &ok);
        assert_eq!(r.status, 200);
        assert!(String::from_utf8(r.body)
            .unwrap()
            .contains("farmd/dashboard/v1"));
        assert_eq!(n.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn the_shell_carries_no_data_and_the_head_parser_guesses_nothing() {
        let (cache, n) = counting(fixture_doc("busy"));
        for path in ["/", "/app.js", "/app.css"] {
            let r = respond(
                &cache,
                "secret",
                "127.0.0.1:9999",
                &request(&format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1:9999")),
            );
            assert_eq!(r.status, 200, "{path}");
            let body = String::from_utf8(r.body).unwrap();
            for canary in ["desk1", "retained", "14400"] {
                assert!(!body.contains(canary), "{path} carries {canary}");
            }
        }
        // A header nobody reads can't smuggle anything, so doubling
        // one isn't a refusal. Only the five read headers are checked.
        assert_eq!(
            respond(
                &cache,
                "secret",
                "127.0.0.1:9999",
                &request(
                    "GET / HTTP/1.1\r\nHost: 127.0.0.1:9999\r\n\
                     Accept: text/html\r\nAccept: */*",
                ),
            )
            .status,
            200
        );
        assert_eq!(n.load(Ordering::SeqCst), 0);
        for head in [
            "GET http://evil.example/ HTTP/1.1\r\nHost: x",
            "get / HTTP/1.1\r\nHost: x",
            "GET / HTTP/2\r\nHost: x",
            "GET / HTTP/1.1\r\nfolded header",
            "GET /a b HTTP/1.1\r\nHost: x",
            "",
        ] {
            assert!(parse_head(head).is_err(), "{head:?}");
        }
        assert!(token_matches("abc", "abc"));
        assert!(!token_matches("abd", "abc"));
        assert!(!token_matches("abcd", "abc"));
        // A length that differs by 256 mustn't fold away.
        assert!(!token_matches(&"a".repeat(64 + 256), &"a".repeat(64)));
    }

    #[test]
    fn a_trickled_head_spends_one_deadline_not_one_per_read() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        client.set_nodelay(true).unwrap();
        client.write_all(b"GET /").unwrap();
        let (server, _) = listener.accept().unwrap();
        let (cache, n) = counting(fixture_doc("busy"));
        let cache = Arc::new(cache);
        let (tx, rx) = std::sync::mpsc::channel();
        let handler = std::thread::spawn(move || {
            let h: Handler = Arc::new(move |req| respond(&cache, "secret", "127.0.0.1:9999", req));
            handle_within(server, &h, Duration::from_millis(300));
            let _ = tx.send(());
        });
        // A byte every 25 ms, never finishing the head: each one
        // lands well inside a 300 ms per-read timeout, so only a
        // deadline for the whole head can end this connection.
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let trickler = std::thread::spawn(move || {
            while !flag.load(Ordering::SeqCst) {
                if client.write_all(b"x").is_err() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(25));
            }
        });
        // Generous against a loaded machine, and still far short of
        // the forever a per-read timeout would wait here.
        let finished = rx.recv_timeout(Duration::from_secs(3));
        stop.store(true, Ordering::SeqCst);
        trickler.join().unwrap();
        handler.join().unwrap();
        assert!(
            finished.is_ok(),
            "a trickled head held the connection past its whole-head deadline"
        );
        assert_eq!(n.load(Ordering::SeqCst), 0, "an unfinished head polled");
    }
    /// One config through the real loader in a scratch directory.
    /// The loader and the prober are the worker's, so the tests
    /// that need a real config don't run on a client-only build;
    /// the fixtures above still render every panel there.
    #[cfg(not(windows))]
    fn scratch_config(name: &str, governed: bool) -> (PathBuf, WorkerConfig) {
        static N: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "farmd-dashboard-{}-{name}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("state/attempts")).unwrap();
        let image = format!("x/y@sha256:{}", "a".repeat(64));
        // A KVM grant loads only ungoverned, so the governed shape
        // keeps the same profiles without the device.
        let devices = if governed {
            serde_json::json!([])
        } else {
            serde_json::json!([{"path": "/dev/kvm", "access": "rw"}])
        };
        let mut cfg = serde_json::json!({
        "state_dir": dir.join("state"), "slots": 3, "cpus": 16,
        "cpu_millicores": 14400, "memory_bytes": 123456789u64,
        "disk_bytes": 1000, "bundle_cache_bytes": 400,
        "allowed_submitters": ["alice"],
        "profiles": {
            "h": {"argv": ["/bin/true"], "classes": ["ci"]},
            "k": {"argv": ["/bin/true"], "classes": ["ci"], "executor": {
                "kind": "podman", "image": image, "devices": devices}},
            "p": {"argv": ["/bin/true"], "classes": ["batch"], "executor": {
                "kind": "podman", "image": image}},
        }});
        if governed {
            cfg["governor"] = serde_json::json!({
                "profile": "desktop", "disk_quota": "ext4-image"});
        }
        let file = dir.join("worker.json");
        std::fs::write(&file, cfg.to_string()).unwrap();
        let cfg = crate::worker::load_config(&file).unwrap();
        (dir, cfg)
    }

    #[cfg(not(windows))]
    #[test]
    fn a_healthy_build_is_asserted_against_built_output() {
        // The fixture assertions above check numbers somebody typed.
        // This one runs the real build over a real loaded config, so
        // the terminal sum, the KVM device filter, and the configured
        // capacity can't all be wrong while the suite stays green.
        let (dir, cfg) = scratch_config("built", false);
        let mut h = fixture_doc("busy").health;
        let j = h.jobs.as_mut().unwrap();
        // Distinct values in every state, running and queued
        // included: a sum that picks up a live state, or drops a
        // terminal one, lands on a different number.
        j.by_state.queued = 100;
        j.by_state.running = 200;
        j.by_state.succeeded = 1;
        j.by_state.failed = 2;
        j.by_state.could_not_run = 4;
        j.by_state.cancelled = 8;
        j.by_state.aborted = 16;
        let d = build(h, Some(&cfg), StorageProber::new(cfg.clone()).snapshot());
        assert_eq!(d.donated.terminal_jobs, Some(31));
        assert_eq!(d.donated.succeeded, Some(1));
        assert_eq!(d.donated.failed, Some(2));
        assert_eq!(d.donated.scope, "retained-terminal-only");
        let c = d.local_capacity.as_ref().unwrap();
        assert_eq!(c.slots, 3);
        assert_eq!(c.cpu_millicores, 14400, "millicores win over cpus");
        assert_eq!(c.memory_bytes, 123456789);
        assert_eq!(c.disk_bytes, 1000);
        assert_eq!(c.bundle_cache_bytes, 400);
        // One profile of three holds the grant; the other podman
        // profile and the host profile don't count.
        assert_eq!(d.virtual_machines.kvm_profiles, Some(1));
        assert_eq!(d.local_storage.status, "ok");
        assert_eq!(d.local_storage.worst_case_bytes, None, "ungoverned");
        assert!(d.local_storage.tiers.len() >= 3);
        let page = render(&d);
        assert!(page.contains("Local storage tiers"), "{page}");
        assert!(page.contains("data-source=\"live\""));
        assert!(page.contains(&format!("data-generated-ms=\"{}\"", d.health.generated_ms)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(not(windows))]
    #[test]
    fn the_sum_never_appears_without_its_finding_or_caveats() {
        let (dir, cfg) = scratch_config("finding", true);
        let mut snap = crate::doctor_storage::storage_timeout(&cfg);
        snap.findings = vec![StorageFinding {
            code: "storage-available-under-worst-case".into(),
            filesystem: "attempts".into(),
            available_bytes: Some(999),
            need_bytes: 1000,
        }];
        for t in &mut snap.tiers {
            t.status = "present".into();
            t.available_bytes = Some(999);
            t.capacity_bytes = Some(10_000);
        }
        let storage = local_storage(snap, false);
        assert_eq!(storage.status, "degraded", "a finding isn't ok");
        let d = build(fixture_doc("busy").health, Some(&cfg), storage);
        let page = render(&d);
        assert!(page.contains("Bounded storage worst case"), "{page}");
        assert!(
            page.contains("storage-available-under-worst-case"),
            "{page}"
        );

        let mut snap = crate::doctor_storage::storage_timeout(&cfg);
        for t in &mut snap.tiers {
            if t.tier != "image-store" {
                t.status = "unreadable".into();
            }
        }
        snap.relative_paths = vec!["state-dir".into()];
        let storage = local_storage(snap, false);
        assert_eq!(storage.status, "unreadable");
        let page = render(&build(fixture_doc("down").health, Some(&cfg), storage));
        assert!(page.contains("Can't reach the farm at"), "{page}");
        assert!(!render(&fixture_doc("down")).contains("still current"));
        assert!(render(&fixture_doc("down")).contains("Sample snapshot"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(not(windows))]
    #[test]
    fn a_hung_storage_probe_times_out_once_and_is_never_reused_stale() {
        let (dir, cfg) = scratch_config("hung", true);
        let calls = Arc::new(AtomicU32::new(0));
        let seen = calls.clone();
        let (release, released) = std::sync::mpsc::channel::<()>();
        let released = Mutex::new(released);
        let prober = StorageProber {
            cfg: cfg.clone(),
            deadline: Duration::from_millis(200),
            probe: Arc::new(move |cfg: &WorkerConfig| {
                let n = seen.fetch_add(1, Ordering::SeqCst);
                if n == 0 {
                    // The hung mount: this returns only when the test
                    // lets it, well past its deadline.
                    let _ = released.lock().unwrap().recv();
                }
                let mut snap = crate::doctor_storage::storage_timeout(cfg);
                snap.findings.clear();
                for t in &mut snap.tiers {
                    t.status = "present".into();
                    t.available_bytes = Some(if n == 0 { 111 } else { 222 });
                    t.capacity_bytes = Some(10_000);
                }
                snap
            }),
            pending: Mutex::new(None),
        };
        let started = Instant::now();
        let first = prober.snapshot();
        assert_eq!(first.status, "timeout");
        assert!(first
            .tiers
            .iter()
            .filter(|t| t.tier != "image-store")
            .all(|t| t.status == "timeout" && t.available_bytes.is_none()));
        assert_eq!(first.worst_case_bytes, Some(1400), "the arithmetic stands");
        assert!(first
            .findings
            .iter()
            .all(|f| f.code == "storage-available-unknown"));
        // The next poll waits on that same probe. Starting another
        // would pile a stuck thread onto the mount every poll.
        assert_eq!(prober.snapshot().status, "timeout");
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "two deadlines, not a wedge: {:?}",
            started.elapsed()
        );
        // Once the mount answers, its late result is discarded: the
        // tiers were read across the hang, so no moment made 111
        // true. The snapshot that finds it reads fresh instead.
        release.send(()).unwrap();
        let after = prober.snapshot();
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert_eq!(after.status, "ok");
        assert!(
            after
                .tiers
                .iter()
                .filter(|t| t.tier != "image-store")
                .all(|t| t.available_bytes == Some(222)),
            "a stale probe was served"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_request_queued_behind_a_slow_fetch_doesnt_break_the_floor() {
        // The review's exact shape, on a clock the test moves: a
        // ten-second fetch, a tab that arrives at five and queues on
        // the lock, and a third tab right after. Booking the queued
        // fetch to its arrival recorded it as five seconds old the
        // moment it finished, so the third tab fetched at once.
        let t0 = Instant::now();
        let clock = TestClock::new(t0);
        let doc = fixture_doc("busy");
        let n = Arc::new(AtomicU32::new(0));
        let seen = n.clone();
        let (entered_tx, entered_rx) = std::sync::mpsc::channel::<()>();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let release_rx = Mutex::new(release_rx);
        let cache = Arc::new(clock.cache(Provider::Live(Box::new(move || {
            if seen.fetch_add(1, Ordering::SeqCst) == 0 {
                let _ = entered_tx.send(());
                let _ = release_rx.lock().unwrap().recv();
            }
            Ok(doc.clone())
        }))));
        let first = {
            let cache = cache.clone();
            std::thread::spawn(move || cache.snapshot())
        };
        entered_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        // Five seconds into the fetch, a second tab arrives and
        // queues. The sleep only gives it time to reach the lock;
        // the clock, not the sleep, is what the floor reads.
        clock.set(t0 + Duration::from_secs(5));
        let queued = {
            let cache = cache.clone();
            std::thread::spawn(move || cache.snapshot())
        };
        std::thread::sleep(Duration::from_millis(200));
        clock.set(t0 + Duration::from_secs(10));
        release_tx.send(()).unwrap();
        first.join().unwrap().unwrap();
        queued.join().unwrap().unwrap();
        // The queued tab refetched at ten, which the floor allows,
        // and that fetch is ten seconds in rather than five. A third
        // tab at ten, and one at fourteen, get the cache.
        assert_eq!(n.load(Ordering::SeqCst), 2);
        snapshot_at(&cache, &clock, t0 + Duration::from_secs(10)).unwrap();
        snapshot_at(&cache, &clock, t0 + Duration::from_millis(14_999)).unwrap();
        assert_eq!(n.load(Ordering::SeqCst), 2, "the floor didn't hold");
        snapshot_at(&cache, &clock, t0 + Duration::from_secs(15)).unwrap();
        assert_eq!(n.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn a_fixture_cant_carry_more_than_a_snapshot_can() {
        let busy: serde_json::Value =
            serde_json::from_str(include_str!("../tests/fixtures/dashboard-degraded.json"))
                .unwrap();
        assert!(fixture(busy.to_string().as_bytes()).is_ok());
        // Each collection one past its producer's cap, inside the
        // 4 MiB file limit that used to be the only bound.
        let grow = |mut v: serde_json::Value, path: &[&str], n: usize| {
            let mut at = &mut v;
            for k in path {
                at = &mut at[*k];
            }
            let items = at.as_array().unwrap().clone();
            *at =
                serde_json::Value::Array((0..n).map(|i| items[i % items.len()].clone()).collect());
            v
        };
        for (path, n, what) in [
            (vec!["health", "problems"], 65, "problems"),
            (vec!["health", "workers", "items"], 65, "worker items"),
            (vec!["local_storage", "tiers"], 68, "storage tiers"),
            (vec!["local_storage", "findings"], 9, "storage findings"),
            (vec!["health", "tray", "actions"], 17, "tray actions"),
        ] {
            let v = grow(busy.clone(), &path, n);
            let err = fixture(v.to_string().as_bytes()).err().unwrap();
            assert!(err.contains(what), "{what}: {err}");
        }
        let mut v = busy.clone();
        v["health"]["tray"]["summary"] = serde_json::json!("x".repeat(1025));
        assert!(fixture(v.to_string().as_bytes())
            .err()
            .unwrap()
            .contains("past 1 KiB"));
    }

    #[test]
    fn a_head_past_the_cap_is_shed_however_its_chunks_land() {
        // 17 KiB with the terminator in the final chunk: searching
        // for the terminator before checking the cap let this
        // through a 16 KiB cap, to be refused later (or not) by
        // whichever field limit it happened to hit.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut head = String::from("GET / HTTP/1.1\r\nHost: 127.0.0.1:9999\r\n");
        while head.len() < 17 * 1024 {
            head.push_str(&format!("X-Pad-{}: {}\r\n", head.len(), "a".repeat(500)));
        }
        head.push_str("\r\n");
        client.write_all(head.as_bytes()).unwrap();
        let (server, _) = listener.accept().unwrap();
        let (cache, n) = counting(fixture_doc("busy"));
        let cache = Arc::new(cache);
        let h: Handler = Arc::new(move |req| respond(&cache, "secret", "127.0.0.1:9999", req));
        handle_within(server, &h, HEAD_DEADLINE);
        let mut answer = String::new();
        client.read_to_string(&mut answer).unwrap();
        assert!(answer.starts_with("HTTP/1.1 431"), "{answer}");
        assert_eq!(n.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn a_panicking_handler_frees_its_slot_and_accept_errors_back_off() {
        let live = Arc::new(AtomicUsize::new(1));
        let slot = ConnectionSlot(live.clone());
        let handler = std::thread::spawn(move || {
            let _slot = slot;
            panic!("a handler bug");
        });
        assert!(handler.join().is_err());
        assert_eq!(live.load(Ordering::SeqCst), 0, "the slot stayed taken");
        assert_eq!(accept_backoff(0), Duration::from_millis(25));
        assert_eq!(accept_backoff(2), Duration::from_millis(100));
        assert_eq!(accept_backoff(99), Duration::from_millis(800));
        assert!(accept_backoff(99) <= Duration::from_secs(1));
    }

    #[test]
    fn bounded_body_accepts_json_and_rejects_oversize() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let h: Handler = Arc::new(move |req| {
            if let Err(r) = guard_body(req, &addr.to_string(), &["POST"], 64) {
                return r;
            }
            Response {
                status: 200,
                content_type: "application/json",
                body: req.body.clone(),
                set_cookie: None,
            }
        });
        let payload = br#"{"ok":true}"#;
        let mut client = TcpStream::connect(addr).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let req = format!(
            "POST /api/plan HTTP/1.1\r\nHost: {addr}\r\nContent-Length: {}\r\n\r\n",
            payload.len()
        );
        client.write_all(req.as_bytes()).unwrap();
        client.write_all(payload).unwrap();
        let (server, _) = listener.accept().unwrap();
        handle_within_body(server, &h, HEAD_DEADLINE, 64);
        let mut answer = String::new();
        client.read_to_string(&mut answer).unwrap();
        assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
        assert!(answer.ends_with(r#"{"ok":true}"#), "{answer}");

        let mut big = TcpStream::connect(addr).unwrap();
        big.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let big_body = "x".repeat(100);
        let big_req = format!(
            "POST /api/plan HTTP/1.1\r\nHost: {addr}\r\nContent-Length: {}\r\n\r\n{big_body}",
            big_body.len()
        );
        big.write_all(big_req.as_bytes()).unwrap();
        let (server, _) = listener.accept().unwrap();
        handle_within_body(server, &h, HEAD_DEADLINE, 64);
        let mut big_answer = String::new();
        big.read_to_string(&mut big_answer).unwrap();
        assert!(big_answer.starts_with("HTTP/1.1 413"), "{big_answer}");
    }

    #[test]
    fn version_banner_and_human_problems_never_leak_zeros_or_raw_bytes() {
        let mut d = fixture_doc("busy");
        d.health.client.version = "0.14.0".into();
        d.health.client.commit = Some("0000000000000000000000000000000000000000".into());
        let banner = version_banner(&d.health);
        assert!(banner.starts_with(&format!("farmd {}", env!("CARGO_PKG_VERSION"))));
        assert!(!banner.contains("000000000"), "{banner}");
        assert!(!banner.contains("0.14.0"), "{banner}");

        let (msg, action) = human_problem(
            "storage-near-cap",
            "storage 63350767616 of 68719476736 bytes",
        );
        assert!(
            msg.contains("59.0 GiB") && msg.contains("64.0 GiB"),
            "{msg}"
        );
        assert!(!msg.contains("63350767616"), "{msg}");
        assert!(!action.is_empty());

        let (msg2, _) = human_problem("protected-jobs-waiting", "protected-jobs-waiting");
        assert!(!msg2.contains("protected-jobs-waiting"), "{msg2}");
    }
}
