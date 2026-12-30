//! Types the client surfaces and the worker both need (#3117
//! farmd-client-core). They live here so dashboard and health don't
//! import the worker or doctor for a struct, which is the first step
//! toward a client crate without creating one yet.

use crate::*;
use serde::Deserialize;
use std::collections::BTreeMap;

/// Hardware fields available from the operating system and graphics driver.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, Deserialize)]
pub struct Hardware {
    /// Processor model reported by the operating system.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_model: Option<String>,
    /// Physical CPU cores, when topology is available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub physical_cores: Option<u64>,
    /// Logical CPUs visible to the reported operating system.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub logical_threads: Option<u64>,
    /// Total RAM seen by that operating system, in bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_ram_bytes: Option<u64>,
    /// Model of the graphics adapter whose memory is reported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpu_model: Option<String>,
    /// Dedicated memory of that adapter, in bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpu_vram_bytes: Option<u64>,
    /// Operating system and, when applicable, its WSL context.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub os_label: Option<String>,
    /// Highest x86-64 feature level available to the worker.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub x86_64_level: Option<String>,
}

fn fg() -> Vec<String> {
    vec!["foreground".into()]
}
fn poll_default() -> u64 {
    500
}
fn renew_default() -> u64 {
    5_000
}
fn setup_default() -> u64 {
    600
}
fn network_default() -> String {
    "none".into()
}

/// Declared limits a cgroup enforces, and the default everywhere.
/// The words live here rather than beside the executor because the
/// wire and the client judge them too, and a Windows client has no
/// executor at all; `executor` re-exports them.
pub const LIMITS_CGROUP: &str = "cgroup";
/// No cgroup limits at all, named by the operator (#3172
/// farmd-controllers-missing). For a host whose administrator hasn't
/// delegated the controllers to the user session, where an ordinary
/// container profile rightly refuses every job: the worker still
/// enforces the job's wall timeout, the declarations still decide
/// admission, thread caps, and tmpfs sizes, and nothing bounds CPU,
/// memory, or processes inside the attempt.
pub const LIMITS_WALL_TIMEOUT_ONLY: &str = "wall-timeout-only";

/// One worker-configured profile.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Profile {
    /// Argv template; placeholders `{checkout}`, `{work}`, `{job_id}` only.
    pub argv: Vec<String>,
    /// Classes allowed.
    pub classes: Vec<String>,
    #[serde(default = "fg")]
    /// placements.
    pub placements: Vec<String>,
    /// Host (default) or a digest-pinned per-job container. The
    /// field isn't there on Windows: the client refuses a worker
    /// config before parsing one, so no Windows code ever holds a
    /// profile whose executor it would have to invent.
    #[cfg(not(windows))]
    #[serde(default)]
    pub executor: executor::Executor,
    /// Administrator-configured network: `none` (default), `egress`
    /// (experimental pinned podman/pasta, unproven live), or `host`.
    /// Only this file can
    /// grant `host`; a job merely declares what it needs.
    #[serde(default = "network_default")]
    pub network: String,
    /// Pin each job to `ceil(millicores / 1000)` distinct CPUs
    /// (default false: quota plus thread-cap environment, and
    /// `nproc` may still report the host — see `cpuset`). Only an
    /// enforced profile can honour it: a container, or a governed
    /// host profile.
    #[serde(default)]
    pub cpuset: bool,
}

/// Strict worker configuration; unknown fields refuse.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerConfig {
    /// Worker state directory (attempts live under `attempts/`).
    pub state_dir: PathBuf,
    /// Concurrent slots.
    pub slots: u64,
    /// Total CPUs (legacy whole cores).
    #[serde(default)]
    pub cpus: u64,
    /// Total CPU in millicores; wins over `cpus`.
    #[serde(default)]
    pub cpu_millicores: Option<u64>,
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
    /// Optional desktop training lock. When held, reserve CPU for the trainer.
    #[serde(default)]
    pub gpu_slot_lock: Option<PathBuf>,
    /// Threads to keep available while the desktop GPU is occupied (default 8).
    #[serde(default)]
    pub gpu_reserved_cpus: Option<u64>,
    /// Submitters allowed; empty means any authenticated submitter,
    /// which a device-granting profile refuses at load.
    #[serde(default)]
    pub allowed_submitters: Vec<String>,
    /// Tighter bounds for some of them, by submitter id.
    #[serde(default)]
    pub submitter_limits: BTreeMap<String, SubmitterLimit>,
    /// Claim poll interval, milliseconds (default 500).
    #[serde(default = "poll_default")]
    pub poll_ms: u64,
    /// Lease renewal interval, milliseconds (default 5000).
    #[serde(default = "renew_default")]
    pub renew_ms: u64,
    /// Bound on input fetch and checkout, seconds (default 600).
    #[serde(default = "setup_default")]
    pub setup_timeout_secs: u64,
    /// Opt-in pull-worker bundle-cache quota, bytes (default 0 = off,
    /// at most `disk_bytes`). Plaintext bundles then persist under
    /// `state_dir/bundles/` until evicted or purged; see the guide.
    #[serde(default)]
    pub bundle_cache_bytes: u64,
    /// Profiles by name (may be empty when `oci_runner` is configured).
    #[serde(default)]
    pub profiles: BTreeMap<String, Profile>,
    /// Foreground governor; absence preserves ungoverned behaviour.
    /// Absent as a field on Windows for the executor's reason: the
    /// client refuses a worker config before parsing one.
    #[cfg(not(windows))]
    #[serde(default)]
    pub governor: Option<governor::GovernorConfig>,
    /// What this box may receive, one of [`DATA_TIERS`]. Absent keeps
    /// the legacy reference shape (undecided work only); an HTCondor
    /// execute box must declare one, and `attrs`, the wrapper, and the
    /// pool templates all refuse without it.
    #[serde(default)]
    pub data_tier: Option<String>,
    /// Automatically self-upgrade when the farm server publishes a newer
    /// signed Linux binary and this worker is idle (default `true`; requires
    /// non-empty `release_keys`).
    #[serde(default = "auto_update_default")]
    pub auto_update: bool,
    /// Pinned offline Ed25519 release-signing public keys (64 lowercase hex
    /// each), separate from the transport `--server-key` (HIGH-2).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub release_keys: Vec<String>,
    /// Optional ordered list of `presence.json` files published by a desktop
    /// tray (`farmd/presence/v1`); the worker picks the freshest readable one
    /// and scales its advertised CPU/memory/GPU budget dynamically (100% idle,
    /// 50% active or Light, 0% Paused).
    #[serde(default)]
    pub presence_files: Vec<PathBuf>,
    /// Optional declared GPU VRAM in bytes (e.g. 16 GiB) advertised alongside
    /// CPU and memory and scaled by the live presence/control budget.
    #[serde(default)]
    pub gpu_memory_bytes: Option<u64>,
    /// Published single-precision compute rate of this worker's GPUs together,
    /// in TFLOPS, for the farm portal's totals. Nothing is scheduled by it and
    /// farmd never guesses it. A server older than 0.65.0 refuses a worker
    /// that sets it, so update the server first.
    #[serde(default)]
    pub gpu_tflops: Option<u32>,
    /// Budget percentage while the desktop user is active or in Light mode
    /// (default 50, range 0..=100).
    #[serde(default)]
    pub active_budget_percent: Option<u64>,
    /// Budget percentage while the desktop is idle in Full mode
    /// (default 100, range 1..=100).
    #[serde(default)]
    pub idle_budget_percent: Option<u64>,
    /// Optional network locality zone for content-addressed DAG artifact
    /// routing (e.g. `eu-hel1`, `home-lan-<hash8>`, `us-ash`).
    #[serde(default)]
    pub net_zone: Option<String>,
    /// Optional local bind address (e.g. `127.0.0.1:18998` or `10.0.0.5:18998`)
    /// to expose this worker's local CAS over HMAC-authenticated Tier 1 peer HTTP.
    #[serde(default)]
    pub cas_peer_bind: Option<String>,
    /// Optional routable base URL (e.g. `http://10.0.0.5:18998`) advertised to
    /// same-zone peers when `cas_peer_bind` is set; defaults to the bound
    /// socket's `http://<local_addr>` when omitted.
    #[serde(default)]
    pub cas_peer_url: Option<String>,
    /// Optional bounded, non-disruptive CUDA smoke-test capability probe.
    /// When configured and enabled, this worker only advertises free GPU/CUDA
    /// eligibility when the probe passes, and periodic re-probes never run
    /// while a GPU job is active.
    #[serde(default)]
    pub cuda_probe: Option<CudaProbeConfig>,
    /// Take the farm's general container jobs when Podman is there and no
    /// `oci_runner` is set. Absent means yes, also beside listed profiles: the
    /// owner's limits decide what fits. `false` is the owner's explicit no.
    #[serde(default)]
    pub farm_containers: Option<bool>,
    /// Optional single generic signed-OCI rootless-Podman runner capability
    /// (`podman-oci`). Eliminates per-workload profile proliferation while
    /// keeping digest-pinned image allowlisting and `--network none --read-only`
    /// volunteer container isolation.
    /// Absent, a worker with Podman uses [`OciRunnerConfig::farm_default`].
    #[serde(default)]
    pub oci_runner: Option<OciRunnerConfig>,
    /// Room and speed for the images the farm sends.
    #[serde(default)]
    pub images: ImageLimits,
}

/// Largest piece of an image sent at once.
pub const IMAGE_CHUNK_MAX: u64 = 16 << 20;

/// What the owner lets farm images use on this machine.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct ImageLimits {
    /// Most disk all downloaded images may take together (default 20 GiB).
    pub cache_bytes: u64,
    /// Free disk a download never touches (default 20 GiB).
    pub min_free_bytes: u64,
    /// Download speed on average, bytes a second (default 5 MB).
    pub max_bytes_per_sec: u64,
    /// First wait after a failed piece; it doubles each time.
    #[serde(skip)]
    pub retry_base: std::time::Duration,
}

impl Default for ImageLimits {
    fn default() -> Self {
        ImageLimits {
            cache_bytes: 20 << 30,
            min_free_bytes: 20 << 30,
            max_bytes_per_sec: 5_000_000,
            retry_base: std::time::Duration::from_secs(2),
        }
    }
}

impl ImageLimits {
    #[cfg(not(windows))]
    pub(crate) fn valid(&self) -> bool {
        self.cache_bytes <= 1 << 55
            && self.min_free_bytes <= 1 << 55
            && (10_000..=10_000_000_000).contains(&self.max_bytes_per_sec)
    }
}

/// Canonical profile name for jobs routed to the generic signed-OCI runner.
pub const GENERIC_OCI_PROFILE: &str = "podman-oci";

fn cuda_probe_enabled_default() -> bool {
    true
}
fn cuda_probe_timeout_default() -> u64 {
    15
}
fn cuda_probe_interval_default() -> u64 {
    300
}

/// Bounded worker CUDA smoke-test probe configuration.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CudaProbeConfig {
    /// Gate GPU/CUDA eligibility on this probe (default true when block is set).
    #[serde(default = "cuda_probe_enabled_default")]
    pub enabled: bool,
    /// Optional custom smoke-test argv; when empty, uses built-in bounded
    /// `nvidia-smi --query-gpu=name,memory.total --format=csv,noheader`.
    #[serde(default)]
    pub argv: Vec<String>,
    /// Maximum wall seconds for one probe invocation (default 15, range 1..=120).
    #[serde(default = "cuda_probe_timeout_default")]
    pub timeout_secs: u64,
    /// Seconds between idle periodic re-probes (default 300, range 10..=86400).
    #[serde(default = "cuda_probe_interval_default")]
    pub interval_secs: u64,
}

fn oci_networks_default() -> Vec<String> {
    vec!["none".into()]
}
fn oci_pids_default() -> u64 {
    256
}
fn oci_limits_default() -> String {
    LIMITS_CGROUP.into()
}

fn cache_pool_max_mode_default() -> String {
    "ro".into()
}

/// Canonical cache pool name: 1 to 64 of `[a-z0-9._-]`.
pub fn valid_cache_pool_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b))
        && !name.starts_with('.')
        && !name.starts_with('-')
}

/// Canonical container mount target for a declared cache pool: strictly under
/// `/cache/<rel>`, no `..`, no empty segments, no `:`, `,`, or control bytes.
pub fn valid_cache_target(target: &str) -> bool {
    let Some(rest) = target.strip_prefix("/cache/") else {
        return false;
    };
    !rest.is_empty()
        && target.len() <= 128
        && !target.ends_with('/')
        && !target.contains([':', ','])
        && !target.bytes().any(|b| b < 0x20 || b == 0x7f)
        && rest
            .split('/')
            .all(|seg| !seg.is_empty() && seg != "." && seg != "..")
}

/// Whether two canonical cache mount targets are identical or nested inside one another.
pub fn cache_targets_overlap(a: &str, b: &str) -> bool {
    a == b
        || a.strip_prefix(b).is_some_and(|rest| rest.starts_with('/'))
        || b.strip_prefix(a).is_some_and(|rest| rest.starts_with('/'))
}

/// One worker-configured persistent cache pool mountable by `podman-oci` jobs.
/// Host paths stay private to the worker; only pool names and max modes cross the wire.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CachePoolConfig {
    /// Absolute host directory backing this cache pool (never advertised on the wire).
    pub path: PathBuf,
    /// Canonical container mount path strictly under `/cache/...`.
    pub target: String,
    /// Maximum access mode granted to general submitters: `ro` (default), `rw`, or `slot-rw`.
    #[serde(default = "cache_pool_max_mode_default")]
    pub max_mode: String,
    /// Optional submitter IDs allowed `:rw` access even when `max_mode == "ro"` (e.g. deps refresh).
    #[serde(default)]
    pub write_submitters: Vec<String>,
}

/// Single generic rootless-Podman signed-OCI runner capability (`podman-oci`).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OciRunnerConfig {
    /// Allowed job classes (e.g. `["ci", "batch", "backfill"]`).
    pub classes: Vec<String>,
    /// Allowed placements (default `["foreground"]`).
    #[serde(default = "fg")]
    pub placements: Vec<String>,
    /// Allowed network modes (default `["none"]`; `"egress"` optional).
    #[serde(default = "oci_networks_default")]
    pub networks: Vec<String>,
    /// Optional submitter IDs permitted `network == "egress"` on this runner (empty = all allowed submitters).
    #[serde(default)]
    pub egress_submitters: Vec<String>,
    /// Allowed digest-pinned image prefixes (e.g. `["localhost/workload-", "ghcr.io/example-org/"]`).
    #[serde(default)]
    pub allowed_image_prefixes: Vec<String>,
    /// Allowed exact 64-hex SHA-256 image digests (e.g. signed OCI manifest digests).
    #[serde(default)]
    pub allowed_digests: Vec<String>,
    /// Optional explicit Podman binary path (default `"podman"`).
    #[serde(default)]
    pub binary: Option<String>,
    /// Podman `--pids-limit` (default 256, range 16..=65536).
    #[serde(default = "oci_pids_default")]
    pub pids: u64,
    /// Optional isolated Podman storage directory.
    #[serde(default)]
    pub storage_root: Option<PathBuf>,
    /// Limits policy: `cgroup` (default) or `wall-timeout-only`.
    #[serde(default = "oci_limits_default")]
    pub limits: String,
    /// Permit GPU/CUDA OCI jobs when GPU memory is configured and CUDA probe passes.
    #[serde(default)]
    pub allow_gpu: bool,
    /// Optional allowlisted GPU device grants attached only to GPU-requesting OCI jobs.
    #[cfg(not(windows))]
    #[serde(default)]
    pub gpu_devices: Vec<executor::DeviceGrant>,
    /// Named persistent host cache pools exposed to `podman-oci` jobs via `--cache NAME[:mode]`.
    #[serde(default)]
    pub cache_pools: BTreeMap<String, CachePoolConfig>,
    /// Optional allowlisted empty executable tmpfs mounts (e.g. `["/scratch"]`).
    #[serde(default)]
    pub empty_mounts: Vec<String>,
    /// Optional flat runtime SHA-256 digests (`wrapper`, `policy`, `combined`, `script:<name>`).
    #[serde(default)]
    pub runtime_digests: BTreeMap<String, String>,
}

impl OciRunnerConfig {
    /// The runner every worker has unless its owner wrote another one: images
    /// the farm sent and no others, any kind of job, no network. The graphics
    /// card only when the owner set aside memory of it (`allow_gpu`).
    pub fn farm_default(allow_gpu: bool) -> Self {
        OciRunnerConfig {
            classes: crate::CLASSES.iter().map(|c| c.to_string()).collect(),
            placements: vec!["foreground".into(), "background".into()],
            networks: oci_networks_default(),
            egress_submitters: vec![],
            allowed_image_prefixes: vec!["localhost/farm-image@".into()],
            allowed_digests: vec![],
            binary: None,
            pids: oci_pids_default(),
            storage_root: None,
            limits: oci_limits_default(),
            allow_gpu,
            #[cfg(not(windows))]
            gpu_devices: vec![],
            cache_pools: BTreeMap::new(),
            empty_mounts: vec![],
            runtime_digests: BTreeMap::new(),
        }
    }
}

/// Cross-platform check that `image` is strictly `name@sha256:<64 lowercase hex>`
/// with no mutable tag on the last component (a registry port is allowed).
pub fn digest_pinned_image(image: &str) -> bool {
    let Some((name, digest)) = image.split_once('@') else {
        return false;
    };
    let last = name.rsplit('/').next().unwrap_or("");
    !name.is_empty()
        && image.len() <= 512
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._:/-".contains(c))
        && !name.starts_with('-')
        && !last.is_empty()
        && !last.contains(':')
        && digest.len() == 71
        && digest.starts_with("sha256:")
        && digest[7..]
            .chars()
            .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c))
}

/// Closed set of CUDA smoke-test probe status codes carried on the wire.
pub(crate) fn valid_cuda_probe_status(status: &str) -> bool {
    matches!(status, "passed" | "failed" | "pending")
}

fn auto_update_default() -> bool {
    true
}

/// What one submitter may ask of a worker. Every field but `profiles` is
/// required, so a forgotten one refuses the config instead of meaning
/// "no limit".
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SubmitterLimit {
    /// Job classes, for example only `ci`.
    pub classes: Vec<String>,
    /// Profiles; empty means every profile that takes those classes.
    #[serde(default)]
    pub profiles: Vec<String>,
    /// Largest declared CPU, in thousandths.
    pub cpu_millicores: u64,
    /// Largest declared memory.
    pub memory_bytes: u64,
    /// Longest time limit a job may ask for.
    pub timeout_secs: u64,
    /// Jobs running here at the same time.
    pub jobs: u64,
}

impl SubmitterLimit {
    pub(crate) fn valid(&self) -> bool {
        let names = |v: &[String]| v.len() <= 64 && v.iter().all(|n| crate::safe_id(n));
        !self.classes.is_empty()
            && names(&self.classes)
            && names(&self.profiles)
            && (1..=100_000_000).contains(&self.cpu_millicores)
            && (1..=1 << 55).contains(&self.memory_bytes)
            && (1..=7 * 86_400).contains(&self.timeout_secs)
            && (1..=256).contains(&self.jobs)
    }

    /// Why a job can never run under this limit. The worker and the server
    /// both ask here, so they can't disagree.
    #[cfg(not(windows))]
    pub(crate) fn refusal(&self, spec: &crate::SubmitBody) -> Option<String> {
        let r = &spec.resources;
        if !self.classes.contains(&spec.class) {
            Some(format!(
                "class {} (allowed: {:?})",
                spec.class, self.classes
            ))
        } else if !self.profiles.is_empty() && !self.profiles.contains(&spec.profile) {
            Some(format!(
                "profile {} (allowed: {:?})",
                spec.profile, self.profiles
            ))
        } else if r.exclusive {
            Some("an exclusive job takes the whole worker".into())
        } else if r.millicores() > self.cpu_millicores {
            Some(format!(
                "{} millicores over {}",
                r.millicores(),
                self.cpu_millicores
            ))
        } else if r.memory_bytes == 0 || r.memory_bytes > self.memory_bytes {
            // Zero is undeclared, which an ungoverned worker leaves uncapped.
            Some(format!(
                "memory_bytes {} not in 1..={}",
                r.memory_bytes, self.memory_bytes
            ))
        } else if spec.timeout_secs > self.timeout_secs {
            Some(format!(
                "timeout {} s over {} s",
                spec.timeout_secs, self.timeout_secs
            ))
        } else {
            None
        }
    }
}

impl WorkerConfig {
    /// Configured CPU in millicores.
    pub fn millicores(&self) -> u64 {
        self.cpu_millicores
            .unwrap_or_else(|| self.cpus.saturating_mul(1000))
    }
    /// Whether any profile opted into a cpuset — what a governed
    /// scope must carry the `cpuset` controller for. No profile
    /// asking means no delegation is refused for lacking it.
    pub fn cpuset_wanted(&self) -> bool {
        self.profiles.values().any(|p| p.cpuset)
    }
}

fn canonical_category(name: &str) -> Option<&'static str> {
    crate::JOB_CATEGORIES
        .into_iter()
        .find(|category| *category == name)
}

/// Map older free-form categories and untagged jobs into the same six
/// reporting buckets used by new submissions. An explicit valid category wins.
pub(crate) fn effective_category(
    category: Option<&str>,
    profile: &str,
    class: &str,
) -> &'static str {
    fn infer(name: &str) -> Option<&'static str> {
        let name = name.to_ascii_lowercase();
        let tokens: Vec<_> = name.split(|c: char| !c.is_ascii_alphanumeric()).collect();
        let has = |words: &[&str]| tokens.iter().any(|token| words.contains(token));
        if name.contains("self-play") || has(&["selfplay"]) {
            Some("selfplay")
        } else if has(&[
            "benchmark",
            "benchmarks",
            "bench",
            "soak",
            "ladder",
            "probe",
            "tourney",
            "tournament",
        ]) {
            Some("benchmark")
        } else if has(&["puzzle", "puzzles"]) {
            Some("ci")
        } else if has(&["build", "compile", "package"]) {
            Some("build")
        } else if has(&[
            "ci",
            "check",
            "checks",
            "test",
            "tests",
            "validate",
            "validation",
        ]) {
            Some("ci")
        } else if has(&["train", "training", "lineage", "nn"]) {
            Some("training")
        } else {
            canonical_category(&name)
        }
    }

    category
        .and_then(|name| canonical_category(name).or_else(|| infer(name)))
        .or_else(|| infer(profile))
        .or_else(|| infer(class))
        .unwrap_or("other")
}

/// Preserve a former free-form category as part of the displayed job name.
/// Durable specs and their idempotency hashes keep the original bytes.
pub(crate) fn job_name<'a>(
    label: &'a str,
    id: &'a str,
    category: Option<&'a str>,
) -> std::borrow::Cow<'a, str> {
    match category.filter(|c| !c.is_empty() && canonical_category(c).is_none()) {
        Some(old) if label.is_empty() || label == old => old.into(),
        Some(old) => format!("{label} · {old}").into(),
        None if label.is_empty() => id.into(),
        None => label.into(),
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

/// One worst-case finding as a closed code and numbers, shared by
/// doctor's lines and the dashboard (#3105 farmd-tray-dashboard):
/// the dashboard must not show the bounded sum without the finding
/// doctor would raise beside it, and two derivations would drift.
#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct StorageFinding {
    /// `storage-available-under-worst-case|storage-available-unknown`.
    pub(crate) code: String,
    /// `attempts|bundles|attempts-and-bundles`: the filesystem the
    /// need was priced against. A sum is priced only where one
    /// device was proven.
    pub(crate) filesystem: String,
    /// `null` where the available bytes couldn't be read.
    pub(crate) available_bytes: Option<u64>,
    pub(crate) need_bytes: u64,
}

/// One storage tier as the dashboard may see it (#3105
/// farmd-tray-dashboard): closed codes and numbers only, because
/// the lines above carry paths and profile names and a web surface
/// may not. `st_dev` is opaque when a disk fills; `doctor`, in a
/// terminal the operator already owns, is where the path lives.
#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct StorageTier {
    /// `state-dir|bundles|attempts|image-store`.
    pub(crate) tier: String,
    /// The probe's closed status, or `runtime-resolved` /
    /// `not-configured` for a store farmd does not name.
    pub(crate) status: String,
    /// `path|nearest-existing-ancestor|none`: where the filesystem
    /// reading came from, said rather than implied.
    pub(crate) filesystem_source: String,
    pub(crate) st_dev: Option<u64>,
    pub(crate) capacity_bytes: Option<u64>,
    pub(crate) used_bytes: Option<u64>,
    pub(crate) available_bytes: Option<u64>,
    /// What bounds this tier where anything does: the bundle
    /// cache's quota, or governed attempts' declared `disk_bytes`.
    /// `null` is unbounded by farmd or off, and `bound_reason`
    /// says which.
    pub(crate) bound_bytes: Option<u64>,
    pub(crate) bound_reason: Option<String>,
    /// Profiles sharing this tier; names stay in `doctor`.
    pub(crate) profiles: u64,
}

/// The tiers, the bounded worst case, and every caveat doctor
/// would state beside it. The findings ride along because a donor
/// reading "bounded worst case" beside plenty of available bytes
/// shouldn't get more reassurance than doctor gives. Doctor makes
/// these, so the type goes with doctor; the tiers and findings
/// above stay, because a saved dashboard snapshot carries them to
/// a Windows client too.
#[cfg(not(windows))]
pub(crate) struct StorageSnapshot {
    pub(crate) tiers: Vec<StorageTier>,
    pub(crate) worst_case_bytes: Option<u64>,
    pub(crate) findings: Vec<StorageFinding>,
    /// Closed codes for what the sum (or, ungoverned, every
    /// declaration) leaves outside it.
    pub(crate) worst_case_outside: Vec<String>,
    /// `state-dir|veto-file|image-store`, for the paths this config
    /// states relatively. The worker resolves them against its own
    /// working directory, which needn't be the reader's, so a reader
    /// that doesn't say so may quietly describe another directory.
    pub(crate) relative_paths: Vec<String>,
}
