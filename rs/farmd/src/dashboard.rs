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
    Fixture(Box<Dashboard>),
}

impl Provider {
    pub(crate) fn fetch(&self) -> Result<Dashboard, String> {
        match self {
            Provider::Live(f) => f(),
            Provider::Fixture(d) => Ok((**d).clone()),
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
    } else if millicores % 100 == 0 {
        format!("{}.{} CPU", millicores / 1000, millicores % 1000 / 100)
    } else {
        format!("{millicores} millicores")
    }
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
fn bar(used: u64, total: u64) -> String {
    if total == 0 {
        return String::new();
    }
    let percent = (u128::from(used) * 100 / u128::from(total)).min(100) as u64;
    let hot = if percent >= 90 { " class=\"hot\"" } else { "" };
    format!("<progress{hot} max=\"100\" value=\"{percent}\">{percent}%</progress>")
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

fn text(v: &Option<String>) -> String {
    opt(v.as_deref(), esc)
}

fn jobs_panel(d: &Dashboard) -> String {
    let h = &d.health;
    let Some(j) = &h.jobs else {
        // A replay's local panels are the saved snapshot's, and
        // saying they're current would contradict the fixture
        // banner at the top of the same page.
        let local = if d.source == "fixture" {
            "This machine's own panels below are the saved snapshot's, not current."
        } else {
            "This machine's own panels below were read for this snapshot."
        };
        return format!(
            "<section><h2>Running and queued</h2><p class=\"muted\">The backend \
             didn't answer, so there are no counts to show. {local}</p></section>"
        );
    };
    let classes: String = [
        ("ci", &j.by_class.ci),
        ("benchmark", &j.by_class.benchmark),
        ("batch", &j.by_class.batch),
        ("backfill", &j.by_class.backfill),
        ("soak", &j.by_class.soak),
    ]
    .into_iter()
    .map(|(name, c)| {
        format!(
            "<tr><td>{name}</td><td class=\"n\">{}</td><td class=\"n\">{}</td></tr>",
            c.running, c.queued
        )
    })
    .collect();
    format!(
        "<section><h2>Running and queued</h2><div class=\"row\">\
         <div><div class=\"big\">{}</div><div class=\"muted\">running</div></div>\
         <div><div class=\"big\">{}</div><div class=\"muted\">queued</div></div>\
         <div><div class=\"big\">{}</div><div class=\"muted\">records</div></div></div>\
         <table><tr><th>class</th><th class=\"n\">running</th><th class=\"n\">queued</th></tr>\
         {classes}</table>{}<p class=\"muted\">Counts only, by design: health carries no \
         job id or label, and <code>farmd queue</code> is the job view.</p></section>",
        j.by_state.running,
        j.by_state.queued,
        j.total,
        rows(&[
            ("oldest queued", opt(j.oldest_queued_age_ms, duration)),
            (
                "protected queued",
                opt(j.protected_queued, |n| n.to_string()),
            ),
            (
                "unreconciled expired",
                opt(j.unreconciled_expired, |n| n.to_string()),
            ),
            ("unconfirmed", opt(j.unconfirmed, |n| n.to_string())),
            (
                "finished",
                format!(
                    "{} ok · {} failed · {} couldn't run",
                    j.by_state.succeeded, j.by_state.failed, j.by_state.could_not_run
                ),
            ),
            (
                "cancelled / aborted",
                format!("{} / {}", j.by_state.cancelled, j.by_state.aborted),
            ),
        ])
    )
}

fn health_panel(h: &Health) -> String {
    let b = &h.backend;
    format!(
        "<section><h2>Health probe</h2>{}<p class=\"muted\">One read-only \
         <code>farmd/health/v1</code> snapshot: no sweep, retention, reconcile, \
         presence probe, or doctor ran for this page, and it doesn't prove a job \
         can run.</p></section>",
        rows(&[
            ("status", esc(&h.status)),
            ("backend", esc(&b.kind)),
            (
                "reachable",
                String::from(if b.reachable { "yes" } else { "no" }),
            ),
            ("version", text(&b.version)),
            ("wire", text(&b.wire)),
            ("uptime", opt(b.uptime_ms, duration)),
            ("scope", text(&b.scope)),
            ("snapshot", text(&b.snapshot)),
            ("jobs freshness", text(&b.jobs_freshness)),
            ("this client", esc(&h.client.version)),
            (
                "client commit",
                opt(h.client.commit.as_deref(), |c| esc(
                    truncate_str(c, 12).as_str()
                )),
            ),
            ("worker process", esc(&h.local.worker_process)),
            (
                "images",
                format!(
                    "{} pinned · presence {} · GC {}",
                    opt(h.local.images.pinned_profiles, |n| n.to_string()),
                    esc(&h.local.images.presence),
                    esc(&h.local.images.gc)
                ),
            ),
        ])
    )
}

// What a panel says when there's no local worker behind it. On
// Linux that's a missing option and the page names it; on Windows
// there's no worker to configure, so the same advice would send
// the reader after a program this build refuses to be. A saved
// snapshot can still carry a Linux worker's panels to either
// platform, which is why the Windows wording talks about the
// snapshot rather than only about this machine.
#[cfg(not(windows))]
const NO_LOCAL_CAPS: &str = "<p class=\"muted\">No worker config was named, so this page doesn't \
     know what this machine gives. Start the dashboard with \
     <code>--config worker.json</code> for its caps and storage.</p>";
#[cfg(windows)]
const NO_LOCAL_CAPS: &str = "<p class=\"muted\">This snapshot carries no worker config, and \
     there's no Windows worker to read one from. The caps and storage a Linux \
     worker would show here aren't this machine's to give, so the workers \
     panel below is where the farm's capacity lives.</p>";
#[cfg(not(windows))]
const NO_LOCAL_TIERS: &str = "<div class=\"gap muted\">No worker config was named, so this \
     machine's tiers and filesystems aren't shown.</div>";
#[cfg(windows)]
const NO_LOCAL_TIERS: &str = "<div class=\"gap muted\">No local worker tiers ride in this \
     snapshot. A Windows client runs no worker, so it has no attempts, \
     bundles, or image store of its own to show.</div>";
#[cfg(not(windows))]
const STORAGE_NOTE: &str = "<p class=\"muted\">One <code>statvfs</code> per tier, as \
     <code>doctor</code> reads them and with doctor's findings beside the sum: \
     nothing walks a tier to price present bytes, paths and profile names stay \
     in <code>doctor</code>, and the image store is unbounded because farmd \
     never pulls or prunes.</p></section>";
#[cfg(windows)]
const STORAGE_NOTE: &str = "<p class=\"muted\">Local tiers in a saved snapshot were read on \
     the Linux worker that produced it, one <code>statvfs</code> per tier, with \
     paths and profile names left in that machine's <code>doctor</code>. A live \
     Windows client probes no local tiers, and the image store stays unbounded \
     because farmd never pulls or prunes.</p></section>";
#[cfg(not(windows))]
const VM_NOTE: &str = "A profile may receive <code>/dev/kvm</code>, and after \
     that the guest is the profile program's business, so farmd records no \
     install, image, or boot. The KVM profile count above is the real \
     configured fact.";
#[cfg(windows)]
const VM_NOTE: &str = "A Linux worker profile may receive <code>/dev/kvm</code>, and \
     after that the guest is the profile program's business, so farmd records \
     no install, image, or boot. This client runs no worker, so a local KVM \
     count here can only have come with a saved snapshot.";

fn caps_panel(d: &Dashboard) -> String {
    let h = &d.health;
    let mut out = String::from("<section><h2>This machine: caps</h2>");
    match &d.local_capacity {
        None => out.push_str(NO_LOCAL_CAPS),
        Some(c) => {
            out.push_str(&rows(&[
                ("slots", c.slots.to_string()),
                ("CPU configured", cores(c.cpu_millicores)),
                ("memory configured", bytes(c.memory_bytes)),
                ("disk declared", bytes(c.disk_bytes)),
                (
                    "bundle cache",
                    if c.bundle_cache_bytes == 0 {
                        "off".into()
                    } else {
                        bytes(c.bundle_cache_bytes)
                    },
                ),
                (
                    "profiles",
                    format!(
                        "{} ({})",
                        opt(h.local.profiles, |n| n.to_string()),
                        esc(&h.local.executor_kinds.join(", "))
                    ),
                ),
                (
                    "vetoed",
                    opt(h.local.vetoed, |v| {
                        String::from(if v { "yes" } else { "no" })
                    }),
                ),
            ]));
            match &h.local.governor {
                None => out.push_str(
                    "<p class=\"muted\">Ungoverned: admission reads the config, the \
                     veto file, and current accounting, and no cgroup cap holds a \
                     job inside its declaration.</p>",
                ),
                Some(g) => {
                    out.push_str(&format!(
                        "<div class=\"gap\">Governor <strong>{}</strong>, {} \
                         (presence {}, reason <code>{}</code>)</div>",
                        esc(&g.profile),
                        text(&g.state),
                        text(&g.presence),
                        text(&g.reason)
                    ));
                    if let (Some(cpu), Some(env)) = (g.cpu_percent, g.envelope_cpu_millicores) {
                        out.push_str(&format!(
                            "<div>CPU cap now: {cpu}% of base, {}</div>{}",
                            cores(env),
                            bar(cpu, 100)
                        ));
                    }
                    out.push_str(&rows(&[
                        (
                            "CPU floor / ceiling",
                            format!(
                                "{}% / {}%",
                                g.limits.cpu_floor_percent, g.limits.cpu_ceiling_percent
                            ),
                        ),
                        (
                            "memory floor / ceiling",
                            format!(
                                "{}% / {}%",
                                g.limits.memory_floor_percent, g.limits.memory_ceiling_percent
                            ),
                        ),
                        ("memory envelope", opt(g.envelope_memory_bytes, bytes)),
                        (
                            "external CPU",
                            opt(g.external_cpu_percent, |n| format!("{n}%")),
                        ),
                        (
                            "frozen / shedding",
                            format!(
                                "{} / {}",
                                opt(g.frozen, |v| v.to_string()),
                                opt(g.memory_shedding, |v| v.to_string())
                            ),
                        ),
                        ("disk quota", text(&g.disk_quota)),
                        ("pids per job", g.limits.pids_per_job.to_string()),
                        (
                            "published",
                            format!(
                                "{} · {}",
                                esc(&g.status),
                                opt(g.age_ms, |n| format!("{} old", duration(n)))
                            ),
                        ),
                    ]));
                }
            }
        }
    }
    out.push_str(&format!(
        "<div class=\"gap\"><strong>GPU caps: unavailable</strong> \
         (<code>{}</code>). Farmd models no GPU yet — no device allowlist entry, \
         no cap, no probe — so there's no figure here to show.</div></section>",
        text(&d.gpu.reason)
    ));
    out
}

fn workers_panel(h: &Health) -> String {
    let Some(w) = &h.workers else {
        return "<section><h2>Workers</h2><p class=\"muted\">No worker records, \
                because the backend didn't answer.</p></section>"
            .into();
    };
    let c = &w.capacity_fresh;
    let mut out = format!(
        "<section><h2>Workers</h2><div class=\"row\">\
         <div><div class=\"big\">{}/{}</div><div class=\"muted\">fresh</div></div>\
         <div><div class=\"big\">{}</div><div class=\"muted\">can claim</div></div>\
         <div><div class=\"big\">{}</div><div class=\"muted\">running reported</div></div>\
         </div><div>Fresh CPU free: {} of {}</div>{}{}",
        w.fresh,
        w.total,
        w.can_claim,
        w.running_reported,
        cores(c.free_cpu_millicores),
        cores(c.cpu_millicores),
        bar(
            c.cpu_millicores.saturating_sub(c.free_cpu_millicores),
            c.cpu_millicores
        ),
        rows(&[
            ("stale", w.stale.to_string()),
            ("vetoed / frozen", format!("{} / {}", w.vetoed, w.frozen)),
            ("governed", w.governed.to_string()),
            ("slots (fresh)", c.slots.to_string()),
            (
                "memory free (fresh)",
                format!(
                    "{} of {}",
                    bytes(c.free_memory_bytes),
                    bytes(c.memory_bytes)
                ),
            ),
            (
                "disk free (fresh)",
                format!("{} of {}", bytes(c.free_disk_bytes), bytes(c.disk_bytes)),
            ),
        ])
    );
    // One entry per worker, not a five-column table: a card this
    // narrow can't hold seen, running, free CPU and a governor
    // side by side, and the first screenshots showed those columns
    // colliding and clipping.
    for i in &w.items {
        let governor = i.governor.as_ref().map_or_else(
            || "no governor".into(),
            |g| {
                format!(
                    "governor {} {}%{}",
                    esc(&g.state),
                    g.cpu_percent,
                    if g.frozen { " frozen" } else { "" }
                )
            },
        );
        out.push_str(&format!(
            "<div class=\"entry\"><code>{}</code>{}{} <span class=\"muted\">seen {} · {}/{} \
             running · {} free</span><div class=\"muted\">{}</div></div>",
            esc(&i.id),
            if i.stale { " stale" } else { "" },
            if i.vetoed { " vetoed" } else { "" },
            duration(i.age_ms),
            i.running,
            i.slots,
            cores(i.free_cpu_millicores),
            governor
        ));
    }
    if w.items_omitted > 0 {
        out.push_str(&format!(
            "<p class=\"muted\">{} more worker records past the snapshot's cap.</p>",
            w.items_omitted
        ));
    }
    out.push_str(
        "<p class=\"muted\">Capacity counts fresh workers only: a stale \
         advertisement is a record, not capacity. Running reported is the \
         workers' own sum, which may disagree with the job counts.</p></section>",
    );
    out
}

fn storage_panel(d: &Dashboard) -> String {
    let mut out = String::from("<section><h2>Storage</h2>");
    match &d.health.storage {
        None => out.push_str(
            "<p class=\"muted\">The backend didn't answer, so its buckets aren't \
             known.</p>",
        ),
        Some(s) if s.status != "ok" => out.push_str(&format!(
            "<p>Backend buckets <strong>{}</strong> (<code>{}</code>, {}). \
             A submitter doesn't see the store, and a scan past its cap is named \
             rather than truncated into a count.</p>",
            esc(&s.status),
            text(&s.reason),
            esc(&s.kind)
        )),
        Some(s) => {
            out.push_str(&format!("<div>Backend <code>{}</code></div>", esc(&s.kind)));
            if let (Some(bulk), Some(cap)) = (s.bulk_bytes, s.cap_bytes) {
                out.push_str(&format!(
                    "<div>{} of {}</div>{}",
                    bytes(bulk),
                    bytes(cap),
                    bar(bulk, cap)
                ));
            }
            out.push_str(&rows(&[
                (
                    "objects",
                    format!(
                        "{} · {}",
                        opt(s.object_count, |n| n.to_string()),
                        opt(s.object_bytes, bytes)
                    ),
                ),
                ("logs", opt(s.log_bytes, bytes)),
                ("bulk", opt(s.bulk_bytes, bytes)),
                ("cap", opt(s.cap_bytes, bytes)),
                ("GC", esc(&s.gc_mode)),
                ("GC last run", opt(s.gc_last_run_ms, utc)),
            ]));
        }
    }
    if d.local_storage.tiers.is_empty() {
        out.push_str(NO_LOCAL_TIERS);
    } else {
        out.push_str(&format!(
            "<div class=\"gap\">This machine's tiers <span class=\"muted\">({})</span></div>",
            esc(&d.local_storage.status)
        ));
        if d.local_storage.status == "timeout" {
            out.push_str(
                "<p>The storage probes didn't answer inside their deadline, so no \
                 filesystem reading is shown. The configured bounds and the arithmetic \
                 below are still the config's.</p>",
            );
        }
        // Stacked, for the workers' reason: a bound like
        // `unbounded-farmd-never-pulls-or-prunes` has no column
        // width that fits a card, and it was clipped off the edge.
        for t in &d.local_storage.tiers {
            out.push_str(&format!(
                "<div class=\"entry\"><strong>{}</strong>{} <span class=\"muted\">{}{}</span>",
                esc(&t.tier),
                if t.profiles > 0 {
                    format!(" <span class=\"muted\">×{}</span>", t.profiles)
                } else {
                    String::new()
                },
                esc(&t.status),
                if t.filesystem_source == "nearest-existing-ancestor" {
                    " (ancestor's filesystem)"
                } else {
                    ""
                },
            ));
            if let (Some(used), Some(cap)) = (t.used_bytes, t.capacity_bytes) {
                out.push_str(&bar(used, cap));
            }
            out.push_str(&format!(
                "<div class=\"muted\">{} available of {} · bound {}</div></div>",
                opt(t.available_bytes, bytes),
                opt(t.capacity_bytes, bytes),
                t.bound_bytes.map_or_else(|| text(&t.bound_reason), bytes)
            ));
        }
        out.push_str("<div class=\"gap\">");
        out.push_str(&rows(&[(
            "bounded worst case",
            d.local_storage.worst_case_bytes.map_or_else(
                || {
                    format!(
                        "<span class=\"muted\">{}</span>",
                        text(&d.local_storage.worst_case_reason)
                    )
                },
                bytes,
            ),
        )]));
        // The caveats that made the number trustworthy in doctor,
        // beside the number rather than in another tool. The typed
        // snapshot carries the same list as closed codes.
        if d.local_storage.worst_case_bytes.is_some() {
            out.push_str(
                "<p class=\"muted\">Outside that sum: running checkout, setup and \
                 log, the image store, and an attempt whose custody was never proven \
                 removed.</p>",
            );
        } else {
            out.push_str(
                "<p class=\"muted\">Ungoverned, declarations are accounting and \
                 retention is 20 directories of any size; checkout, setup, log, and \
                 the image store are outside every declaration.</p>",
            );
        }
        for f in &d.local_storage.findings {
            let label = match f.filesystem.as_str() {
                "bundles" => "the bundles filesystem",
                "attempts-and-bundles" => "the attempts and bundles filesystem",
                "attempts" => "the attempts filesystem",
                // A finding from a fixture may name something this
                // build doesn't know; escaped, it still reads.
                other => other,
            };
            let said = match f.available_bytes {
                Some(n) => format!(
                    "{} has {} available under the {} bounded worst case",
                    esc(label),
                    bytes(n),
                    bytes(f.need_bytes)
                ),
                None => format!(
                    "{} available bytes couldn't be read against the {} bounded worst case",
                    esc(label),
                    bytes(f.need_bytes)
                ),
            };
            out.push_str(&format!(
                "<p><strong>Finding:</strong> {said} (<code>{}</code>). A finding, not a \
                 failure: the filesystem may be shared, the cache empty, or the budget \
                 deliberately larger than today's free space.</p>",
                esc(&f.code)
            ));
        }
        out.push_str("</div>");
    }
    out.push_str(STORAGE_NOTE);
    out
}

fn donated_panel(d: &Dashboard) -> String {
    let n = &d.donated;
    let retain = d
        .health
        .limits
        .as_ref()
        .and_then(|l| l.retain_terminal_jobs);
    format!(
        "<section><h2>Jobs and compute donated</h2><div class=\"row\">\
         <div><div class=\"big\">{}</div><div class=\"muted\">terminal records</div></div>\
         <div><div class=\"big\">{}</div><div class=\"muted\">succeeded</div></div>\
         <div><div class=\"big\">{}</div><div class=\"muted\">failed</div></div></div>{}\
         <p class=\"muted\">Scope <code>{}</code>{}: these counts sit inside a \
         retention window, so they aren't a lifetime total and this page won't \
         call them one.</p>\
         <div class=\"gap\"><strong>CPU time: unavailable</strong> (<code>{}</code>). \
         The governor samples cgroup usage to price external CPU and persists none \
         of it, and a job record's timestamps aren't CPU time.</div></section>",
        opt(n.terminal_jobs, |v| v.to_string()),
        opt(n.succeeded, |v| v.to_string()),
        opt(n.failed, |v| v.to_string()),
        d.health.limits.as_ref().map_or_else(String::new, |l| {
            rows(&[
                ("lease", opt(l.lease_ms, duration)),
                ("worker stale after", opt(l.worker_stale_ms, duration)),
                ("protected after", opt(l.protected_after_ms, duration)),
                ("max queued", opt(l.max_queued_jobs, |v| v.to_string())),
                ("log cap", opt(l.log_cap_bytes, bytes)),
                ("artifact cap", opt(l.artifact_cap_bytes, bytes)),
            ])
        }),
        esc(&n.scope),
        retain.map_or_else(String::new, |r| format!(", {r} terminal jobs retained")),
        text(&n.cpu_time_reason)
    )
}

fn vm_panel(d: &Dashboard) -> String {
    format!(
        "<section><h2>Virtual machines</h2>{}\
         <div class=\"gap\"><strong>VM installs: unavailable</strong> \
         (<code>{}</code>). {VM_NOTE}</div></section>",
        rows(&[
            (
                "local KVM profiles",
                opt(d.virtual_machines.kvm_profiles, |n| n.to_string()),
            ),
            (
                "installed",
                opt(d.virtual_machines.installed, |n| n.to_string())
            ),
            (
                "running",
                opt(d.virtual_machines.running, |n| n.to_string())
            ),
        ]),
        text(&d.virtual_machines.reason)
    )
}

/// The whole page body for one snapshot. Colour carries the tray
/// state and nothing more, and the state is also in words beside
/// it, because red alone isn't a diagnosis.
pub(crate) fn render(d: &Dashboard) -> String {
    let h = &d.health;
    let tray = crate::tray::state(h);
    let mut out = String::new();
    if d.source == "fixture" {
        out.push_str(
            "<div class=\"banner\"><strong>Fixture, not a live farm.</strong> \
             This is a saved snapshot replayed for emulation, tests, or a \
             screenshot.</div>",
        );
    }
    if !d.local_storage.relative_paths.is_empty() {
        // Doctor names this case because the worker resolves a
        // relative path against its own working directory. Dropping
        // the warning here let a dashboard launched elsewhere show
        // tiers as missing against some other ancestor, or present
        // because an unrelated directory happened to exist there.
        out.push_str(&format!(
            "<div class=\"banner\"><strong>Relative paths in the worker \
             config:</strong> {}. This dashboard read them against its own working \
             directory, and the worker resolves them against its own, so the local \
             panels may describe a different directory than the worker uses.</div>",
            esc(&d.local_storage.relative_paths.join(", "))
        ));
    }
    out.push_str(&format!(
        "<header data-generated-ms=\"{}\" data-source=\"{}\"><span class=\"dot {}\" aria-hidden=\"true\"></span>\
         <h1>farmd</h1><span class=\"summary\">{}</span></header>\
         <p class=\"muted\">{} · snapshot {} · the server polls at most once \
         every five seconds, however many tabs are open.</p>",
        h.generated_ms,
        esc(&d.source),
        esc(&tray.color),
        esc(tray
            .tooltip
            .strip_prefix("farmd: ")
            .unwrap_or(&tray.tooltip)),
        esc(&h.status),
        utc(h.generated_ms)
    ));
    if !h.problems.is_empty() {
        out.push_str("<ul class=\"problems\">");
        for p in &h.problems {
            out.push_str(&format!(
                "<li class=\"{}\"><code>{}</code> {}</li>",
                esc(&p.severity),
                esc(&p.code),
                esc(&p.detail)
            ));
        }
        out.push_str("</ul>");
    }
    out.push_str("<div class=\"grid\">");
    out.push_str(&jobs_panel(d));
    out.push_str(&health_panel(h));
    out.push_str(&caps_panel(d));
    out.push_str(&workers_panel(h));
    out.push_str(&storage_panel(d));
    out.push_str(&donated_panel(d));
    out.push_str(&vm_panel(d));
    out.push_str("</div>");
    out.push_str(
        "<footer class=\"muted\">Read-only. This page can't veto, cancel, drain, \
         or submit anything, and the snapshot behind it carries no token, path, \
         address, job id, submitter, profile name, or raw error.</footer>",
    );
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
}

pub(crate) fn error(status: u16, code: &str) -> Response {
    Response {
        status,
        content_type: "application/json",
        body: format!("{{\"error\":{code:?}}}\n").into_bytes(),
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
                        }
                    } else {
                        Response {
                            status: 200,
                            content_type: "text/html; charset=utf-8",
                            body: html.into_bytes(),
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
    let extra = match r.status {
        401 => "WWW-Authenticate: Bearer\r\n",
        405 => "Allow: GET\r\n",
        _ => "",
    };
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

pub(crate) fn serve(provider: Provider, listen: &str, handoff: bool) -> Result<(), String> {
    let addr = loopback(listen)?;
    let source = provider.source();
    let token = mint_token()?;
    let code = Arc::new(std::sync::Mutex::new(Some((
        mint_token()?,
        std::time::Instant::now() + Duration::from_secs(60),
    ))));
    serve_loopback(addr, "dashboard", move |bound| {
        println!(
            "{}",
            serde_json::json!({
                "dashboard": if handoff {
                    format!("http://{bound}/#code={}", code.lock().unwrap().as_ref().unwrap().0)
                } else {
                    format!("http://{bound}/#token={token}")
                },
                "source": source,
            })
        );
        let _ = std::io::stdout().flush();
        let cache = Arc::new(Cache::new(provider));
        let host = bound.to_string();
        Arc::new(move |req: &Request| {
            if req.path == "/api/handoff" && req.method == "POST" {
                if let Err(r) = guard(req, &host, &["POST"]) {
                    return r;
                }
                let given = header(req, "authorization")
                    .ok()
                    .flatten()
                    .and_then(|v| v.strip_prefix("Bearer "))
                    .map(str::to_string);
                let mut held = code.lock().unwrap();
                let ok = held.as_ref().is_some_and(|(c, until)| {
                    std::time::Instant::now() < *until
                        && given.as_deref().is_some_and(|g| token_matches(g, c))
                });
                if !ok {
                    return error(401, "unauthorized");
                }
                *held = None;
                return Response {
                    status: 200,
                    content_type: "application/json",
                    body: serde_json::json!({"token": token}).to_string().into_bytes(),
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
pub(crate) fn serve_loopback(
    addr: SocketAddr,
    what: &str,
    make: impl FnOnce(SocketAddr) -> Handler,
) -> Result<(), String> {
    serve_loopback_with_body(addr, what, 0, make)
}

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
    fn fixtures_parse_and_a_replay_cannot_look_live() {
        for name in ["busy", "degraded", "down"] {
            let d = fixture_doc(name);
            assert_eq!(d.source, "fixture");
            let page = render(&d);
            assert!(page.contains("Fixture, not a live farm"), "{name}");
            for panel in [
                "Running and queued",
                "Health probe",
                "This machine: caps",
                "Workers",
                "Storage",
                "Jobs and compute donated",
                "Virtual machines",
            ] {
                assert!(page.contains(panel), "{name} lacks {panel}");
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
    fn the_unproven_panels_name_themselves_rather_than_showing_zeroes() {
        let d = fixture_doc("busy");
        assert_eq!(d.gpu.reason.as_deref(), Some("no-gpu-model"));
        assert_eq!(d.virtual_machines.reason.as_deref(), Some("no-vm-records"));
        assert_eq!(d.virtual_machines.kvm_profiles, Some(1));
        assert_eq!(d.donated.scope, "retained-terminal-only");
        assert_eq!(d.donated.cpu_time_ms, None);
        let page = render(&d);
        for said in [
            "GPU caps: unavailable",
            "VM installs: unavailable",
            "CPU time: unavailable",
            "retained-terminal-only",
            "1000 terminal jobs retained",
        ] {
            assert!(page.contains(said), "{said}");
        }
        // Built from a live snapshot the same gaps hold, and a down
        // backend nulls the donated counts instead of zeroing them.
        let mut h = fixture_doc("down").health;
        h.jobs = None;
        let built = build(h, None, storage_not_configured());
        assert_eq!(built.donated.scope, "unavailable");
        assert_eq!(built.donated.terminal_jobs, None);
        assert_eq!(built.local_storage.status, "not-configured");
        assert_eq!(built.virtual_machines.kvm_profiles, None);
    }

    #[test]
    fn the_no_worker_panels_advise_only_where_a_worker_exists() {
        let page = render(&build(
            fixture_doc("busy").health,
            None,
            storage_not_configured(),
        ));
        #[cfg(not(windows))]
        assert!(page.contains("--config worker.json"), "{page}");
        #[cfg(windows)]
        {
            // There's no worker to configure here, so the page
            // mustn't send the reader after one, and the KVM count
            // it hasn't got isn't called a configured fact.
            assert!(!page.contains("--config worker.json"), "{page}");
            assert!(page.contains("there's no Windows worker"), "{page}");
            assert!(!page.contains("real configured fact"), "{page}");
            assert!(!page.contains("paths and profile names stay"), "{page}");
        }
    }

    #[test]
    fn down_is_red_and_a_fixture_doesnt_call_itself_current() {
        let page = render(&fixture_doc("down"));
        assert!(page.contains("dot red"), "{page}");
        assert!(page.contains("backend-unreachable"));
        assert!(page.contains("This machine: caps"));
        assert!(page.contains("CPU cap now"));
        assert!(page.contains("attempts"));
        assert!(render(&fixture_doc("degraded")).contains("dot amber"));
        assert!(render(&fixture_doc("busy")).contains("dot green"));
    }

    #[test]
    fn a_canary_worker_id_stays_text() {
        let mut d = fixture_doc("busy");
        d.health.workers.as_mut().unwrap().items[0].id = "<script>alert(1)</script>".into();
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
        assert_eq!(cores(250), "250 millicores");
        assert_eq!(duration(800), "800 ms");
        assert_eq!(duration(14 * 60000), "14 min");
        assert_eq!(duration(3 * 86400000 + 5 * 3600000), "3 d 5 h");
        assert_eq!(bar(1, 0), "");
        assert!(bar(95, 100).contains("class=\"hot\""));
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
        assert!(
            page.contains("retention is 20 directories of any size"),
            "{page}"
        );
        assert!(page.contains("data-source=\"live\""));
        assert!(page.contains(&format!("data-generated-ms=\"{}\"", d.health.generated_ms)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(not(windows))]
    #[test]
    fn the_sum_never_appears_without_its_finding_or_caveats() {
        let (dir, cfg) = scratch_config("finding", true);
        let mut snap = crate::doctor_storage::storage_timeout(&cfg);
        // Price the finding by hand here; doctor_storage's own tests
        // prove the derivation, and this checks the page carries it.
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
        for said in [
            "running checkout, setup and log",
            "attempt whose custody was never proven removed",
            "storage-available-under-worst-case",
            "the attempts filesystem has 999 B available under the 1000 B bounded worst case",
            "A finding, not a failure",
        ] {
            assert!(page.contains(said), "{said} missing: {page}");
        }

        // Every probed tier unreadable mustn't read ok, and relative
        // paths warn at the top rather than quietly describing the
        // dashboard's own directory.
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
        assert!(
            page.contains("Relative paths in the worker config"),
            "{page}"
        );
        assert!(page.contains("may describe a different directory"));
        // Live and down: the local panels were read for this snapshot.
        assert!(page.contains("were read for this snapshot"));
        assert!(!render(&fixture_doc("down")).contains("still current"));
        assert!(render(&fixture_doc("down")).contains("saved snapshot's, not current"));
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
}
