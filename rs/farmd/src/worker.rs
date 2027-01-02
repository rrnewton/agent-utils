//! Pull worker: dials out only, claims only when local admission allows
//! (config, veto file, current accounting, and, for governed
//! profiles, foreground presence; no farm lease overrides it), and runs
//! worker-configured profile argv with no shell in the job's
//! own proven process group. Host profiles are trusted code only, an
//! accident boundary; container profiles run one ephemeral digest-pinned
//! container per attempt (see `executor`).

use crate::image_fetch::ImageFetcher;
use crate::self_report::{SelfReport, UpdateCheck};
use crate::*;
use serde_json::json;
use std::collections::BTreeMap;
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub use crate::shared::{Profile, WorkerConfig};

/// Longest text a pause file sends to the farm.
pub(crate) const PAUSE_NOTE_CHARS: usize = 120;

/// Cached host device probes by path (#3066 farmd-device-profiles).
type DeviceProbes = BTreeMap<String, Result<executor::DeviceSeen, String>>;
/// Cached identity host probes by mapping size (#3112
/// farmd-executor-idmap): the subordinate ranges and the temp
/// directory ancestry. The size is the whole question that varies,
/// so profiles that share one share a probe.
type IdentityProbes = BTreeMap<u32, Result<executor::IdentitySeen, String>>;
/// Cached image probes by profile name. Only the verdict matters
/// here — a job still meets the full fresh preflight, which derives
/// the inspection again — so a warm entry carries no digest or path,
/// and a cold one carries the probe's own error for admission to
/// repeat verbatim. Host and `oci-runner` profiles have no entry.
type ImageProbes = BTreeMap<String, ImageVerdict>;

/// One image verdict and the moment the probe that judged it
/// started, or the moment a job's preflight corrected it. The start
/// is the date that matters, as it is for a pool verdict: a slow
/// answer wears the age of the question rather than the freshness
/// of its arrival, and dating a whole round one way or the other
/// would lend one store's clock to its neighbours.
#[derive(Clone)]
struct ImageVerdict {
    observed: Instant,
    result: Result<(), String>,
}

/// How often the background thread starts an image probe round,
/// measured from the last round's start.
const IMAGE_PROBE_CADENCE: Duration = Duration::from_secs(60);
/// How old an image verdict may be before nobody trusts it. This
/// reads the pool's number rather than spelling a second one, so
/// the two paths can't drift into disagreeing about what three
/// minutes of silence means. Three cadences is the right slack
/// here for the same reason: a parallel round costs about one
/// probe's bound, so the next probe of an ordinary verdict starts
/// a minute after the last one did, and a verdict nobody has
/// renewed in three minutes is a probe thread
/// that's wedged or gone rather than a busy host.
const IMAGE_VERDICT_MAX_AGE: Duration = Duration::from_secs(crate::pool::READINESS_STALE_SECS);
/// How many distinct image probes one round runs at once. A worker
/// config refuses past sixty-four profiles, so this bound is every
/// group a lawful config can name, exactly as in the pool sweep: no
/// group queues behind another store's wedge, and a round costs
/// about one probe's bound (fifteen seconds for `info` plus fifteen
/// for `image inspect`) however many stores are slow. Sequential
/// rounds were the alternative, and sixty-four wedged stores made
/// one half an hour long, so its first verdicts would expire before
/// its last ones landed. A smaller bound would push the last wave
/// toward that same problem for no gain worth having.
const IMAGE_PROBE_PARALLELISM: usize = 64;

/// The image probes beside the moment a job's preflight last
/// corrected one. A background probe that started before that
/// correction judged an older store than the job did, however late
/// it finishes, so it may not overwrite the correction; the next
/// round starts after it and speaks normally.
#[derive(Default)]
struct ImageCache {
    results: ImageProbes,
    corrected: BTreeMap<String, Instant>,
}
impl ImageCache {
    fn record(&mut self, profiles: &[String], started: Instant, result: &Result<(), String>) {
        for name in profiles {
            if self.corrected.get(name).is_some_and(|at| started <= *at) {
                continue;
            }
            self.results.insert(
                name.clone(),
                ImageVerdict {
                    observed: started,
                    result: result.clone(),
                },
            );
        }
    }
    /// A correction is dated by the preflight that proved it, and it
    /// expires on that date like any other verdict. Nothing unsafe
    /// follows: a correction nobody renewed reads stale, which is
    /// still cold, until a probe that started after it speaks again.
    fn correct(&mut self, profile: &str, at: Instant, error: String) {
        self.corrected.insert(profile.to_string(), at);
        self.results.insert(
            profile.to_string(),
            ImageVerdict {
                observed: at,
                result: Err(error),
            },
        );
    }
}

/// What one poll learned about this host, taken before admission
/// touches the accounting lock. A device open and an NSS lookup are
/// both unbounded in a way a veto check isn't, and neither belongs
/// in front of every other refusal, so admission only reads this.
#[derive(Clone, Default)]
struct HostProbes {
    devices: DeviceProbes,
    identities: IdentityProbes,
    /// The background image probes as they stood at the snapshot,
    /// which is what the advertisement publishes. Cloned, never
    /// re-probed here: a runtime CLI can wedge for a call's whole
    /// bound per store, and neither the poll loop nor the accounting
    /// lock may wait on that. Admission doesn't trust this copy,
    /// because a claim can take seconds and a correction may land
    /// inside it; the poll loop refreshes the field from the cache
    /// at grant time (`refresh_images`).
    images: ImageProbes,
    /// `CONTAINER_HOST` as the snapshot found it, carried along so
    /// the probes and the shape checks can't disagree about it.
    container_host: bool,
    /// Latest CUDA smoke-test capability probe status (`passed | failed | pending`),
    /// present only when `cfg.cuda_probe` is configured and enabled.
    cuda_status: Option<&'static str>,
    /// GPU model observed from the default `nvidia-smi` CUDA smoke-test probe, if any.
    cuda_gpu_model: Option<String>,
    /// Locally warm OCI image SHA-256 digests (`64` lowercase hex, sorted, capped at 256)
    /// queried from Podman when `cfg.oci_runner` is configured.
    cached_oci_digests: Vec<String>,
    /// What this worker tells the farm about its own readiness.
    self_report: Option<SelfReport>,
}

/// Parse `podman images --no-trunc --format {{.Digest}}` output into unique,
/// sorted 64-lowercase-hex SHA-256 digests (capped at 256).
pub(crate) fn parse_podman_image_digests(stdout: &str) -> Vec<String> {
    let mut set = std::collections::BTreeSet::new();
    for line in stdout.lines() {
        let trimmed = line.trim();
        let hex = trimmed.strip_prefix("sha256:").unwrap_or(trimmed);
        if sha256_id(hex) {
            set.insert(hex.to_string());
        }
    }
    set.into_iter().take(256).collect()
}

/// Query locally cached OCI image digests from the worker's Podman store with a
/// strict 10-second wall timeout. Fails open to empty vec on error so a transient
/// Podman hiccup never blocks job claiming.
fn probe_cached_oci_digests(oci: &shared::OciRunnerConfig) -> Vec<String> {
    let args = ["images", "--no-trunc", "--format", "{{.Digest}}"];
    podman_answer(oci, &args, Duration::from_secs(10))
        .map(|out| parse_podman_image_digests(&out))
        .unwrap_or_default()
}

/// Run one Podman command on the runner's store, within `bound`, and return
/// what it printed. The commands used here print a few kilobytes at most.
fn podman_answer(
    oci: &shared::OciRunnerConfig,
    args: &[&str],
    bound: Duration,
) -> Result<String, String> {
    use std::process::Stdio;
    let mut cmd = std::process::Command::new(oci.binary.as_deref().unwrap_or("podman"));
    if let Some(root) = &oci.storage_root {
        cmd.arg("--root")
            .arg(root.join("root"))
            .arg("--runroot")
            .arg(root.join("run"));
    }
    let mut child = cmd
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("podman: {e}"))?;
    let deadline = Instant::now() + bound;
    while matches!(child.try_wait(), Ok(None)) {
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("podman {}: no answer in {bound:?}", args[0]));
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    let out = child
        .wait_with_output()
        .map_err(|e| format!("podman: {e}"))?;
    if !out.status.success() {
        let why = clean_text(String::from_utf8_lossy(&out.stderr).trim());
        return Err(format!("podman {}: {}", args[0], truncate_str(&why, 300)));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// The Podman store the farm's images go into.
struct PodmanImages {
    oci: shared::OciRunnerConfig,
    root: PathBuf,
    fetcher: Arc<ImageFetcher>,
}

impl PodmanImages {
    fn open(oci: &shared::OciRunnerConfig, fetcher: Arc<ImageFetcher>) -> Result<Self, String> {
        let args = ["info", "--format", "{{.Store.GraphRoot}}"];
        let root = podman_answer(oci, &args, Duration::from_secs(30))?;
        Ok(PodmanImages {
            oci: oci.clone(),
            root: PathBuf::from(root.trim()),
            fetcher,
        })
    }
}

impl image_gc::ImageRuntime for PodmanImages {
    fn root(&self) -> &Path {
        &self.root
    }
    fn images(&mut self) -> Result<Vec<image_gc::CachedImage>, String> {
        let present = image_fetch::ImageStore::present(self)?;
        Ok(self.fetcher.inventory(&present))
    }
    fn remove(&mut self, digest: &str) -> Result<(), String> {
        let image = format!("{}@sha256:{digest}", image_store::FARM_IMAGE);
        let id = ["image", "inspect", "--format", "{{.Id}}", &image];
        let id = podman_answer(&self.oci, &id, Duration::from_secs(30))?;
        // By its id, so its tag goes too. Never forced: Podman then refuses an
        // image that any container still uses.
        podman_answer(&self.oci, &["rmi", id.trim()], Duration::from_secs(300)).map(|_| ())
    }
}

impl image_fetch::ImageStore for PodmanImages {
    fn present(&mut self) -> Result<std::collections::BTreeSet<String>, String> {
        let args = ["images", "--no-trunc", "--format", "{{.Digest}}"];
        podman_answer(&self.oci, &args, Duration::from_secs(30)).map(|out| {
            out.lines()
                .filter_map(|l| l.trim().strip_prefix("sha256:"))
                .map(str::to_string)
                .collect()
        })
    }
    fn load(&mut self, archive: &Path) -> Result<(), String> {
        let archive = archive.to_str().ok_or("image folder: not a plain path")?;
        let args = ["load", "-q", "-i", archive];
        podman_answer(&self.oci, &args, Duration::from_secs(1800)).map(|_| ())
    }
    fn free_bytes(&mut self) -> Result<u64, String> {
        Ok(image_gc::statvfs(&self.root)?.available_bytes())
    }
}

/// Fetch offered images in the background, for the life of the worker.
fn start_image_fetcher(ctx: &Ctx) {
    let Some(oci) = ctx.cfg.oci_runner.clone() else {
        return;
    };
    let ctx = ctx.clone();
    let spawned = std::thread::Builder::new()
        .name("image-fetch".into())
        .spawn(move || {
            let store = loop {
                match PodmanImages::open(&oci, ctx.fetcher.clone()) {
                    Ok(s) => break s,
                    Err(e) => eprintln!("farmd worker: farm images: {e}"),
                }
                std::thread::sleep(Duration::from_secs(60));
            };
            ctx.fetcher.run(
                store,
                |digest, offset, len| ctx.image_piece(digest, offset, len),
                || lock_recover(&ctx.cached_oci_digests).0 = None,
            )
        });
    if let Err(e) = spawned {
        eprintln!("farmd worker: image download thread didn't spawn: {e}");
    }
}

/// How long an updated worker may go without one answer from the farm.
const UPDATE_TRIAL_WAIT: Duration = Duration::from_secs(600);

/// Judge this start against an update that isn't proven yet. It runs before
/// the settings are read, because a program that refuses them is the failure
/// to survive. After too many failed starts it puts the previous program back
/// and hands this process over to it.
pub(crate) fn begin_update_trial(exe: &Path) {
    use crate::update_trial::{start_as, TrialStart, MAX_TRIAL_STARTS};
    match start_as(exe, env!("CARGO_PKG_VERSION"), Some(std::process::id())) {
        Ok(TrialStart::Settled) => {}
        Ok(TrialStart::Trial { start }) => {
            eprintln!("farmd worker: start {start} of {MAX_TRIAL_STARTS} after an update");
        }
        Ok(TrialStart::RolledBack { restored, refused }) => {
            eprintln!("farmd worker: farmd {refused} did not work here, so {restored} is back");
            if let Err(e) = crate::self_update::reexec_self(exe) {
                eprintln!("farmd worker: {e}; exiting for supervisor restart");
            }
            std::process::exit(75);
        }
        Err(e) => eprintln!("farmd worker: {e}"),
    }
}

/// The farm answered the updated worker, so the update stays.
fn confirm_update(trial: &mut Option<(PathBuf, Instant)>) {
    if let Some((exe, _)) = trial.take() {
        crate::update_trial::confirm(&exe);
        eprintln!("farmd worker: update confirmed");
    }
}

/// Whether this machine takes the farm's general container jobs without its
/// owner having set up a runner. Its limits decide what fits, never a list of
/// job kinds: `profiles` only adds to these jobs.
fn takes_farm_default(cfg: &WorkerConfig) -> bool {
    cfg.oci_runner.is_none() && cfg.farm_containers.unwrap_or(true)
}

/// Whether the farm's own runner may use the graphics card: the owner set aside
/// some of its memory, and a container can reach it.
fn offers_graphics(cfg: &WorkerConfig) -> bool {
    cfg.gpu_memory_bytes.is_some_and(|n| n > 0) && executor::graphics_args(Path::new("/")).is_ok()
}

/// What the owner reads once the farm's own runner is on.
fn takes_any_job(cfg: &WorkerConfig) -> String {
    let pause = cfg.veto_file.as_ref().map_or_else(
        || "stop the farm service".to_string(),
        |p| format!("create the file {}", p.display()),
    );
    let graphics = match cfg.gpu_memory_bytes {
        Some(n) if offers_graphics(cfg) => format!(", {:.1} GB of graphics memory", n as f64 / 1e9),
        _ => String::new(),
    };
    format!(
        "this computer runs any farm job, in a sealed container and within the limits you set \
         ({} CPUs, {:.1} GB of memory{graphics}); to pause it, {pause}",
        cfg.cpus,
        cfg.memory_bytes as f64 / 1e9
    )
}

/// Give a worker whose owner wrote no runner the farm's own, once Podman is there.
fn default_runner(ctx: &mut Ctx) {
    if takes_farm_default(&ctx.cfg) && self_report(ctx).podman {
        let graphics = offers_graphics(&ctx.cfg);
        ctx.cfg.oci_runner = Some(shared::OciRunnerConfig::farm_default(graphics));
        eprintln!("farmd worker: {}", takes_any_job(&ctx.cfg));
        start_image_fetcher(ctx);
    }
}

/// Convert worker `OciRunnerConfig` to its advertised wire form (`OciRunnerAd`).
pub(crate) fn oci_runner_ad(oci: &shared::OciRunnerConfig) -> OciRunnerAd {
    let mut cache_pools: BTreeMap<String, String> = BTreeMap::new();
    let mut cache_write_submitters: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut cache_max_writers: BTreeMap<String, u64> = BTreeMap::new();
    for (name, pool) in &oci.cache_pools {
        cache_pools.insert(name.clone(), pool.max_mode.clone());
        if !pool.write_submitters.is_empty() {
            cache_write_submitters.insert(name.clone(), pool.write_submitters.clone());
        }
        if let Some(n) = pool.max_writers {
            cache_max_writers.insert(name.clone(), n);
        }
    }
    let mut runtime_digests = oci.runtime_digests.clone();
    if !runtime_digests.contains_key("wrapper") {
        if let Some(bin) = oci.binary.as_deref() {
            let path = Path::new(bin);
            if path.is_absolute() {
                if let Ok(bytes) = std::fs::read(path) {
                    runtime_digests.insert("wrapper".into(), sha256_hex(&bytes));
                }
            }
        }
    }
    OciRunnerAd {
        runtime: shared::GENERIC_OCI_PROFILE.into(),
        classes: oci.classes.clone(),
        placements: oci.placements.clone(),
        networks: oci.networks.clone(),
        limits: oci.limits.clone(),
        allowed_image_prefixes: oci.allowed_image_prefixes.clone(),
        allowed_digests: oci.allowed_digests.clone(),
        allow_gpu: oci.allow_gpu,
        cache_pools,
        cache_write_submitters,
        cache_max_writers,
        egress_submitters: oci.egress_submitters.clone(),
        runtime_digests,
    }
}

/// Live worker-local state for the bounded CUDA smoke-test probe.
#[derive(Clone, Debug)]
struct CudaProbeState {
    status: &'static str,
    last_checked: Option<Instant>,
    gpu_model: Option<String>,
}

impl Default for CudaProbeState {
    fn default() -> Self {
        Self {
            status: "pending",
            last_checked: None,
            gpu_model: None,
        }
    }
}

/// Extract a clean GPU model name from the first line of
/// `nvidia-smi --query-gpu=name,memory.total --format=csv,noheader`.
pub(crate) fn parse_nvidia_smi_gpu_model(line: &str) -> Option<String> {
    let raw = line.split(',').next()?.trim();
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let cleaned = clean_text(&collapsed);
    if cleaned.is_empty() {
        return None;
    }
    Some(truncate_str(&cleaned, 128))
}

/// Passively read GPU model name(s) from `/proc/driver/nvidia/gpus/*/information`
/// without spawning `nvidia-smi` or touching CUDA contexts.
pub(crate) fn detect_nvidia_proc_gpu_model(gpus_dir: &Path) -> Option<String> {
    let mut entries: Vec<PathBuf> = std::fs::read_dir(gpus_dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .collect();
    entries.sort();
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for dir in entries {
        let Ok(text) = std::fs::read_to_string(dir.join("information")) else {
            continue;
        };
        if let Some(model) = text.lines().find_map(|line| {
            let (k, v) = line.split_once(':')?;
            (k.trim() == "Model").then(|| {
                let c = v.split_whitespace().collect::<Vec<_>>().join(" ");
                clean_text(&c)
            })
        }) {
            if !model.is_empty() {
                *counts.entry(model).or_default() += 1;
            }
        }
    }
    if counts.is_empty() {
        return None;
    }
    let summary = counts
        .into_iter()
        .map(|(m, n)| if n > 1 { format!("{n}x {m}") } else { m })
        .collect::<Vec<_>>()
        .join(", ");
    Some(truncate_str(&summary, 128))
}

fn cached_nvidia_proc_gpu_model() -> Option<String> {
    static MODEL: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    MODEL
        .get_or_init(|| detect_nvidia_proc_gpu_model(Path::new("/proc/driver/nvidia/gpus")))
        .clone()
}

/// Execute one bounded CUDA smoke-test probe with strict wall-clock timeout.
/// Uses `cfg.argv` when provided, otherwise `nvidia-smi --query-gpu=name,memory.total --format=csv,noheader`.
pub(crate) fn run_cuda_smoke_probe(probe: &shared::CudaProbeConfig) -> Result<String, String> {
    let default_argv = [
        "nvidia-smi".to_string(),
        "--query-gpu=name,memory.total".to_string(),
        "--format=csv,noheader".to_string(),
    ];
    let argv: &[String] = if probe.argv.is_empty() {
        &default_argv
    } else {
        &probe.argv
    };
    let mut cmd = std::process::Command::new(&argv[0]);
    cmd.args(&argv[1..])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("cuda-probe-spawn: {}: {e}", argv[0]))?;
    let deadline = Instant::now() + Duration::from_secs(probe.timeout_secs.clamp(1, 120));
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!(
                        "cuda-probe-timeout: exceeded {}s",
                        probe.timeout_secs
                    ));
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("cuda-probe-wait: {e}"));
            }
        }
    }
    let out = child
        .wait_with_output()
        .map_err(|e| format!("cuda-probe-output: {e}"))?;
    let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
    if !out.status.success() {
        let code = out
            .status
            .code()
            .map(|c| c.to_string())
            .unwrap_or_else(|| "signal".into());
        let msg = if !stderr.is_empty() { stderr } else { stdout };
        return Err(format!(
            "cuda-probe-exit-{code}: {}",
            truncate_str(&clean_text(&msg), 200)
        ));
    }
    let first = stdout.lines().next().unwrap_or("").trim();
    if first.is_empty() {
        return Err("cuda-probe-empty: smoke command exited 0 with empty stdout".into());
    }
    Ok(truncate_str(&clean_text(first), 200))
}

/// Refresh the CUDA smoke-test probe at startup or when idle between GPU jobs.
/// NEVER runs while any GPU job is active on this worker.
fn maybe_refresh_cuda_probe(ctx: &Ctx, running: &[RunningJob]) {
    let Some(probe) = ctx.cfg.cuda_probe.as_ref().filter(|p| p.enabled) else {
        return;
    };
    if running.iter().any(|j| j.is_gpu) {
        return;
    }
    let due = {
        let st = lock_recover(&ctx.cuda_probe);
        st.last_checked
            .is_none_or(|t| t.elapsed() >= Duration::from_secs(probe.interval_secs))
    };
    if !due {
        return;
    }
    let res = run_cuda_smoke_probe(probe);
    let mut st = lock_recover(&ctx.cuda_probe);
    let prev = st.status;
    st.last_checked = Some(Instant::now());
    match res {
        Ok(detail) => {
            st.status = "passed";
            if probe.argv.is_empty() {
                st.gpu_model = parse_nvidia_smi_gpu_model(&detail);
            }
            if prev != "passed" {
                eprintln!("farmd worker: CUDA smoke-test probe PASSED ({detail})");
            }
        }
        Err(reason) => {
            st.status = "failed";
            if prev != "failed" {
                eprintln!(
                    "farmd worker: CUDA smoke-test probe FAILED — GPU eligibility gated off ({reason})"
                );
            }
        }
    }
}

/// Synthesize a hardened rootless-Podman `Profile` for a job routed to the
/// generic signed-OCI runner (`profile == "podman-oci"`).
fn synthesize_oci_profile(cfg: &WorkerConfig, job: &Job) -> Result<Option<Profile>, String> {
    if job.spec.profile != shared::GENERIC_OCI_PROFILE {
        return Ok(None);
    }
    let Some(oci) = cfg.oci_runner.as_ref() else {
        return Err("podman-oci runner not configured on this worker".into());
    };
    let placement = if job.spec.background() {
        "background"
    } else {
        "foreground"
    };
    if !oci.classes.contains(&job.spec.class) || !oci.placements.iter().any(|p| p == placement) {
        return Err(format!(
            "podman-oci runner does not allow class {} placement {placement}",
            job.spec.class
        ));
    }
    let ad = oci_runner_ad(oci);
    if !ad.admits_network(&job.spec.network, &job.submitter) {
        return Err(format!(
            "network-{}-not-allowed: podman-oci does not admit network {:?} for submitter {:?}",
            job.spec.network, job.spec.network, job.submitter
        ));
    }
    let Some(img) = job.spec.oci_image.as_deref() else {
        return Err("podman-oci job missing digest-pinned oci_image".into());
    };
    if !ad.admits_image(img) {
        return Err(format!(
            "oci-image-not-allowed: {img:?} is not admitted by this worker's signed/allowlisted OCI policy"
        ));
    }
    for req in &job.spec.caches {
        if !ad.admits_cache(req, &job.submitter) {
            return Err(format!(
                "cache-not-allowed: pool {:?} mode {:?} is not admitted for submitter {:?}",
                req.name, req.mode, job.submitter
            ));
        }
    }
    let wants_gpu = is_gpu_spec(&job.spec.profile, &job.spec.requirements);
    if wants_gpu && (!oci.allow_gpu || cfg.gpu_memory_bytes.unwrap_or(0) == 0) {
        return Err("podman-oci runner on this worker does not permit GPU jobs".into());
    }
    let mut executor = executor::Executor {
        kind: "podman".into(),
        image: Some(img.to_string()),
        binary: oci.binary.clone(),
        pids: oci.pids,
        storage_root: oci.storage_root.clone(),
        empty_mounts: oci.empty_mounts.clone(),
        writable_rootfs: false,
        limits: oci.limits.clone(),
        ..executor::Executor::default()
    };
    if wants_gpu {
        executor.devices = oci.gpu_devices.clone();
        // An owner's own Podman wrapper brings its own way to the card.
        executor.graphics = oci.binary.is_none() && oci.gpu_devices.is_empty();
    }
    Ok(Some(Profile {
        argv: vec![],
        classes: oci.classes.clone(),
        placements: oci.placements.clone(),
        executor,
        network: job.spec.network.clone(),
        cpuset: false,
        holds: None,
    }))
}

/// Prepare declared host cache pool mounts for a `podman-oci` job, acquiring
/// exclusive per-slot `flock` locks for `slot-rw` pools and creating empty
/// per-attempt directories for `:fresh` requests. Returned lock files MUST stay
/// alive until the container finishes.
#[allow(clippy::type_complexity)]
fn prepare_oci_cache_mounts(
    cfg: &WorkerConfig,
    job: &Job,
    attempt: &Path,
) -> Result<(Vec<(PathBuf, String, bool)>, Vec<std::fs::File>), String> {
    if job.spec.profile != shared::GENERIC_OCI_PROFILE || job.spec.caches.is_empty() {
        return Ok((vec![], vec![]));
    }
    let Some(oci) = cfg.oci_runner.as_ref() else {
        return Err("cache-mount-no-runner: podman-oci runner not configured".into());
    };
    let ad = oci_runner_ad(oci);
    let mut mounts: Vec<(PathBuf, String, bool)> = Vec::with_capacity(job.spec.caches.len());
    let mut locks: Vec<std::fs::File> = Vec::new();
    for req in &job.spec.caches {
        if !ad.admits_cache(req, &job.submitter) {
            return Err(format!(
                "cache-not-allowed: pool {:?} mode {:?} refused for submitter {:?}",
                req.name, req.mode, job.submitter
            ));
        }
        let Some(pool) = oci.cache_pools.get(&req.name) else {
            return Err(format!("cache-pool-missing: {:?}", req.name));
        };
        if req.mode == "fresh" {
            let fresh_dir = attempt.join("fresh-cache").join(&req.name);
            std::fs::create_dir_all(&fresh_dir)
                .map_err(|e| format!("fresh-cache-dir {}: {e}", fresh_dir.display()))?;
            mounts.push((fresh_dir, pool.target.clone(), true));
            continue;
        }
        if pool.max_mode == "slot-rw" && req.mode == "rw" {
            std::fs::create_dir_all(&pool.path)
                .map_err(|e| format!("cache-slot-root {}: {e}", pool.path.display()))?;
            let meta = std::fs::symlink_metadata(&pool.path)
                .map_err(|e| format!("cache-slot-root {}: {e}", pool.path.display()))?;
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return Err(format!(
                    "bad-cache-mount: slot pool root {} must be a real directory",
                    pool.path.display()
                ));
            }
            let max_slots = cfg.slots.max(1);
            let mut acquired: Option<(PathBuf, std::fs::File)> = None;
            for idx in 1..=max_slots {
                let lock_path = pool.path.join(format!("slot-{idx}.lock"));
                let file = std::fs::OpenOptions::new()
                    .create(true)
                    .truncate(false)
                    .read(true)
                    .write(true)
                    .open(&lock_path)
                    .map_err(|e| format!("cache-slot-lock {}: {e}", lock_path.display()))?;
                use std::os::unix::io::AsRawFd;
                let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
                if rc == 0 {
                    let slot_dir = pool.path.join(format!("slot-{idx}"));
                    std::fs::create_dir_all(&slot_dir)
                        .map_err(|e| format!("cache-slot-dir {}: {e}", slot_dir.display()))?;
                    let slot_meta = std::fs::symlink_metadata(&slot_dir)
                        .map_err(|e| format!("cache-slot-dir {}: {e}", slot_dir.display()))?;
                    if slot_meta.file_type().is_symlink() || !slot_meta.is_dir() {
                        return Err(format!(
                            "bad-cache-mount: slot directory {} must be a real directory",
                            slot_dir.display()
                        ));
                    }
                    acquired = Some((slot_dir, file));
                    break;
                }
            }
            let Some((slot_dir, lock_file)) = acquired else {
                return Err(format!(
                    "cache-slot-busy: all {max_slots} slots of pool {:?} are locked",
                    req.name
                ));
            };
            locks.push(lock_file);
            mounts.push((slot_dir, pool.target.clone(), true));
            continue;
        }
        let meta = std::fs::symlink_metadata(&pool.path).map_err(|e| {
            format!(
                "bad-cache-mount: cache pool {:?} path {} missing: {e}",
                req.name,
                pool.path.display()
            )
        })?;
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Err(format!(
                "bad-cache-mount: cache pool {:?} path {} must be a real directory",
                req.name,
                pool.path.display()
            ));
        }
        mounts.push((pool.path.clone(), pool.target.clone(), req.mode == "rw"));
    }
    Ok((mounts, locks))
}

/// Distinct allowlisted grants across every profile, by path.
fn configured_devices(cfg: &WorkerConfig) -> Vec<executor::DeviceGrant> {
    let mut out: Vec<executor::DeviceGrant> = vec![];
    for p in cfg.profiles.values() {
        for g in &p.executor.devices {
            if executor::device_label(&g.path).is_some() && !out.iter().any(|d| d.path == g.path) {
                out.push(g.clone());
            }
        }
    }
    if let Some(oci) = cfg.oci_runner.as_ref() {
        for g in &oci.gpu_devices {
            if executor::device_label(&g.path).is_some() && !out.iter().any(|d| d.path == g.path) {
                out.push(g.clone());
            }
        }
    }
    out
}
/// Labels a probe earned: configured on some profile and opened on
/// this host. Never typed, never carried from a stale config.
fn generated_labels(
    cfg: &WorkerConfig,
    probes: &DeviceProbes,
    cuda_status: Option<&str>,
) -> Vec<String> {
    let mut out: Vec<String> = configured_devices(cfg)
        .iter()
        .filter(|g| matches!(probes.get(&g.path), Some(Ok(_))))
        .filter_map(|g| executor::device_label(&g.path).map(String::from))
        .collect();
    if cfg.oci_runner.is_some()
        && !cfg.labels.iter().any(|l| l == shared::GENERIC_OCI_PROFILE)
        && !out.iter().any(|l| l == shared::GENERIC_OCI_PROFILE)
    {
        out.push(shared::GENERIC_OCI_PROFILE.into());
    }
    if cfg.cuda_probe.as_ref().is_some_and(|p| p.enabled) && cuda_status == Some("passed") {
        for label in ["cuda", "cuda-verified"] {
            if !cfg.labels.iter().any(|l| l == label) && !out.iter().any(|l| l == label) {
                out.push(label.into());
            }
        }
    }
    out
}
/// Tells the server which attempts the last run of this worker left behind and
/// whose containers are proven gone. Otherwise it counts them as running until
/// their leases end, and gives this computer no work meanwhile. One try each:
/// without an answer, the lease ends the attempt as before.
fn report_ended(ctx: &Ctx, ended: &[String]) {
    for name in ended {
        let Some((job, generation)) = name
            .rsplit_once("-g")
            .and_then(|(job, g)| Some((job, g.parse::<u64>().ok()?)))
        else {
            continue;
        };
        let body = json!({"job_id": job, "generation": generation, "outcome": "could_not_run",
            "reason": "the worker restarted while the job ran; its container is removed"});
        match ctx.call_deadline("report", body, &[], Duration::from_secs(10)) {
            Ok(_) => eprintln!("farmd worker: {name} reported as lost in the restart"),
            Err(e) => {
                eprintln!("farmd worker: {name} ended before the restart or not reported: {e}")
            }
        }
    }
}

/// Why this profile refuses a job over devices, if so: a required
/// device the profile never granted, or a granted device whose
/// cached host probe failed (the job that forgot the label included).
fn device_refusal(
    name: &str,
    profile: &Profile,
    requirements: &[String],
    probes: &DeviceProbes,
) -> Option<String> {
    for label in executor::device_labels() {
        if requirements.iter().any(|r| r == label)
            && !profile
                .executor
                .devices
                .iter()
                .any(|g| executor::device_label(&g.path) == Some(label))
        {
            return Some(format!(
                "device-not-granted: profile {name} grants no {label}; a job names a profile, never a device"
            ));
        }
    }
    for g in &profile.executor.devices {
        match probes.get(&g.path) {
            Some(Ok(_)) => {}
            Some(Err(e)) => return Some(e.clone()),
            None => {
                return Some(format!(
                    "device-unprobed: {} has no cached host probe; refusing rather than guessing",
                    g.path
                ))
            }
        }
    }
    None
}
/// Why this profile refuses a job over its subordinate identity, if
/// so: the shape first, so a service keeps its own name, then the
/// cached host probe. A missing probe refuses rather than guessing,
/// exactly as a missing device probe does.
fn identity_refusal(profile: &Profile, governed: bool, probes: &HostProbes) -> Option<String> {
    executor::identity_shape_error(
        &profile.executor.identity_grant(),
        &profile.executor.kind,
        &profile.network,
        governed,
        probes.container_host,
    )
    .or_else(|| {
        profile.executor.identity.as_ref().and_then(|i| match probes.identities.get(&i.size) {
            Some(Ok(_)) => None,
            Some(Err(e)) => Some(e.clone()),
            None => Some(format!(
                "identity-unprobed: mapping size {} has no cached host probe; refusing rather than guessing",
                i.size
            )),
        })
    })
}

/// Why this profile refuses a job over its pinned image at `now`,
/// if so: the cached probe's error verbatim while that verdict is
/// still inside its window, `readiness-stale` past it, or no probe
/// yet. Every reader comes through here — the advertisement,
/// admission, the execute thread's first look, and the preflight gate —
/// because expiry that's judged in one place and forgotten in
/// another isn't expiry at all. Judging the date before the result
/// is what a pool verdict gets too, and for the same reason: an old
/// warm answer is the dangerous one, and an old cold error repeated
/// verbatim would send the operator after a store that may have
/// healed an hour ago, where stale names the actual fact, which is
/// that nobody has asked lately. It's also the backstop for the
/// probe thread itself, since a thread that wedged or panicked
/// can't renew anything, and the verdicts it left close on their
/// own dates instead of advertising forever.
///
/// A missing probe refuses rather than guessing, exactly as a
/// missing device probe does; host work has no image, and
/// `oci-runner` refuses every job in preflight by its own name, so
/// neither is judged here. There's no future allowance to spell:
/// these dates are `Instant`s this process took itself, so no other
/// clock can put one ahead of the reader.
fn image_refusal(
    name: &str,
    profile: &Profile,
    probes: &ImageProbes,
    now: Instant,
) -> Option<String> {
    if name == shared::GENERIC_OCI_PROFILE || !profile.executor.probes_image() {
        return None;
    }
    let Some(verdict) = probes.get(name) else {
        return Some(format!(
            "image-unprobed: profile {name} has no cached image probe; refusing rather than guessing"
        ));
    };
    // Strictly past the window, so a verdict exactly as old as the
    // pool's bound is fresh here exactly as it is there.
    if now.saturating_duration_since(verdict.observed) > IMAGE_VERDICT_MAX_AGE {
        return Some(format!(
            "readiness-stale: profile {name} has no image verdict inside {}s; refusing rather than trusting the last one anybody left",
            crate::pool::READINESS_STALE_SECS
        ));
    }
    match &verdict.result {
        Ok(()) => None,
        Err(e) => Some(e.clone()),
    }
}

/// Record an error in the probe's own vocabulary against every
/// profile that shares the job profile's probe key. Preflight judged
/// exactly the runtime, store, and digest they share, a runtime that
/// stopped answering included, so leaving a sibling warm would only
/// spend one could-not-run per sibling learning the same fact again.
fn correct_image_profiles(
    cfg: &WorkerConfig,
    cache: &mut ImageCache,
    profile: &Profile,
    error: &str,
) {
    let Some(key) = profile.executor.image_probe_key() else {
        return;
    };
    // One moment for every sibling, as one probe gives them one date.
    let at = Instant::now();
    for (name, p) in &cfg.profiles {
        if p.executor.image_probe_key().as_deref() == Some(key.as_str()) {
            cache.correct(name, at, error.to_string());
        }
    }
}

/// The cache as it stands now, in place of the snapshot's copy.
/// The advertisement has to publish a snapshot — it's built before
/// the claim — but admission runs after the grant, and the claim
/// between them can take seconds. A background round or a peer
/// job's preflight correction that landed in that window is a fact
/// this worker already holds, so judging the grant against the
/// older copy would admit work over a correction it knows. A map
/// clone is all freshness costs here; no runtime call is involved.
fn refresh_images(probes: &mut HostProbes, cache: &Mutex<ImageCache>) {
    probes.images = lock_recover(cache).results.clone();
}

/// Why the live cache refuses this profile's image right now, if it
/// does. The execute thread asks at its start and again under the
/// image gate, because admission's answer is already history by
/// then: a bundle fetch alone can run for minutes, and a peer's
/// correction may land anywhere inside it. Minutes of setup are
/// also long enough for the verdict itself to expire where the probe
/// thread has stopped renewing it, which the same question catches.
fn fresh_image_refusal(cache: &Mutex<ImageCache>, name: &str, profile: &Profile) -> Option<String> {
    let cache = lock_recover(cache);
    image_refusal(name, profile, &cache.results, Instant::now())
}

/// One lock per probe key, created on first use and kept for the
/// life of the process. The keys are the configured stores and
/// digests, so the map can't grow past the config, and profiles
/// that share a probe share its gate for the same reason.
type ImageGates = Mutex<BTreeMap<String, Arc<Mutex<()>>>>;

/// What planning through the image gate came to. `Refused` is the
/// cache speaking before preflight ran, which requeues the job
/// without consuming an attempt, and `Failed` is one of planning's
/// own errors, which keeps the could-not-run it always had.
enum GatedPlan<T> {
    Planned(T),
    Refused(String),
    Failed(String),
}

/// Plan one job in its three phases, with the image's gate held
/// over the bounded middle alone, and only after the live cache
/// has been asked again inside that gate.
///
/// A fresh recheck alone wouldn't bound what a flipped image
/// costs, because jobs claimed while it was warm set up in
/// parallel: bundle fetches stagger them, but nothing stops two
/// from reading a warm cache together and both learning the truth
/// in preflight, a could-not-run each. Serialising this stretch
/// per probe key is what makes the first preflight the only one
/// that can pay. The job that preflights first corrects the cache
/// before it releases the gate, so every job behind it — on this
/// profile or a sibling sharing the store and digest — rechecks
/// after that correction and refuses attempt-free, however many
/// the poll loop claimed while the image still read warm. A
/// background round that turns the cache cold during setup lands
/// in the same place: the recheck sees it and nobody pays at all.
///
/// The gate covers the recheck, `executor::plan_preflight`, and
/// the correction, and nothing else. That phase is at most three
/// runtime CLI calls at fifteen seconds each, so the gate is held
/// for three bounds however the store behaves. The checks in
/// front of it touch nothing external, and everything after it
/// runs with the gate already released, because that stretch has
/// no deadline anybody can impose: an NSS lookup in the identity
/// probe, device opens, path resolution, and the custody write
/// can each hold an attempt for as long as a directory service or
/// a filesystem likes. Holding the whole plan once let one such
/// lookup stall every slot on the image indefinitely, while the
/// siblings behind it had a warm cache and nothing wrong with
/// them. Now a wedged attempt costs its own slot, and jobs on one
/// image only ever wait out each other's preflights. Setup and
/// the report were always outside, since holding a store's gate
/// through a bundle fetch would serialise the work that's
/// actually long, and a slow server shouldn't hold jobs behind a
/// correction they could already read. Different images keep
/// planning in parallel, and host or `oci-runner` work has no key
/// and takes no lock at all.
///
/// One priority moves deliberately, and it's the check's. A shape
/// or declaration refusal now speaks before the cache recheck, so
/// a job that's doubly broken — an unproven shape on an image
/// that flipped during setup — gets the could-not-run naming its
/// own fault where it once got an attempt-free refusal. Waiting
/// for the image wouldn't have fixed that fault, either; the job
/// would've requeued until the digest came back and then failed
/// by the same name. Everything else keeps its place, because the
/// phases run in the order the whole plan ran them.
///
/// Only preflight corrects the cache, and only in the probe's own
/// vocabulary. A rootful socket or a missing controller isn't a
/// fact about the digest, as before, and neither is anything the
/// finish meets, even where a per-attempt hooks pin borrows the
/// probe's `runtime-endpoint-pin` name: that pin is this attempt's
/// hooks directory, not the store the siblings share, so recording
/// it would refuse them all over one job's paths.
#[allow(clippy::too_many_arguments)]
fn plan_through_image_gate<C, P, T>(
    cfg: &WorkerConfig,
    cache: &Mutex<ImageCache>,
    gates: &ImageGates,
    name: &str,
    profile: &Profile,
    check: impl FnOnce() -> Result<C, String>,
    preflight: impl FnOnce(C) -> Result<P, String>,
    finish: impl FnOnce(P) -> Result<T, String>,
) -> GatedPlan<T> {
    let checked = match check() {
        Ok(c) => c,
        Err(e) => return GatedPlan::Failed(e),
    };
    let Some(key) = profile.executor.image_probe_key() else {
        return match preflight(checked).and_then(finish) {
            Ok(p) => GatedPlan::Planned(p),
            Err(e) => GatedPlan::Failed(e),
        };
    };
    let preflighted = {
        // The map lock goes before the gate itself is taken, so a
        // job waiting on one store can't stop another store's job
        // from finding its own gate. The gate is then the only lock
        // held across the cache, and nothing takes them the other
        // way round.
        let gate = lock_recover(gates)
            .entry(key)
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone();
        let _gate = lock_recover(&gate);
        if let Some(e) = fresh_image_refusal(cache, name, profile) {
            return GatedPlan::Refused(e);
        }
        match preflight(checked) {
            Ok(p) => p,
            Err(e) => {
                if executor::image_probe_error(&e) {
                    // The full fresh preflight just judged the
                    // store the background probe called warm — the
                    // image left, was replaced badly, or the
                    // runtime itself stopped answering since that
                    // round. Recording it here, still inside the
                    // gate, is what the jobs behind this one
                    // recheck against; a probe already in flight
                    // can't overwrite it either.
                    correct_image_profiles(cfg, &mut lock_recover(cache), profile, &e);
                }
                return GatedPlan::Failed(e);
            }
        }
        // The gate goes with this block, before the finish below
        // can wedge on anything.
    };
    match finish(preflighted) {
        Ok(p) => GatedPlan::Planned(p),
        Err(e) => GatedPlan::Failed(e),
    }
}

/// A configured tier resolved as far as the filesystem allows at load:
/// the longest existing ancestor canonicalised (so a symlinked state
/// or store is judged where it lands, not as spelled) and the missing
/// rest appended lexically. Only `NotFound` is a plain missing rest
/// component: one that exists but did not canonicalise — a dangling
/// symlink above all — or cannot even be inspected (a no-execute
/// directory, a file where a directory should be) refuses by name
/// rather than being read as a plain missing directory it is not.
/// This is identity at load, not a proof about later symlink swaps.
fn resolved_tier(path: &Path) -> Result<PathBuf, String> {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|e| format!("storage-tier-unresolvable: {path:?} is relative and the current directory cannot be read: {e}"))?
            .join(path)
    };
    for ancestor in absolute.ancestors() {
        let Ok(mut out) = std::fs::canonicalize(ancestor) else {
            continue;
        };
        let rest = absolute.strip_prefix(ancestor).unwrap_or(Path::new(""));
        let mut probe = ancestor.to_path_buf();
        for c in rest.components() {
            probe.push(c.as_os_str());
            match std::fs::symlink_metadata(&probe) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                outcome => {
                    let why = match outcome {
                        Ok(_) => "exists but cannot be canonicalised (a dangling symlink or an unreadable directory)".to_string(),
                        Err(e) => format!("cannot be inspected: {e}"),
                    };
                    return Err(format!(
                        "storage-tier-unresolvable: {path:?} passes through {probe:?}, which {why}; refusing rather than guessing where the tier lands"
                    ));
                }
            }
            match c {
                std::path::Component::Normal(n) => out.push(n),
                std::path::Component::ParentDir => {
                    out.pop();
                }
                _ => {}
            }
        }
        return Ok(out);
    }
    Err(format!(
        "storage-tier-unresolvable: {path:?} has no existing ancestor"
    ))
}

/// One tree, one owner (#3065 passive-worker-tiers, slices 2 and 3).
/// A configured image store may not overlap the trees farmd reaps or
/// reserves, in either direction: retention treats a child of
/// `attempts/` with no custody record as a finished attempt, removed past the newest
/// 20 (governed, past the retained budget sooner), so a store under
/// `attempts/` is an image store retention may delete, a
/// store over `state_dir` puts attempts inside the runtime's tree,
/// and `bundles/` stays the bundle cache's even with the cache off.
/// Those two trees may not overlap each other either, however a
/// pre-existing symlink spells them: `attempts/` landing on
/// `state_dir` itself puts `bundles/` among the children retention
/// may remove, and either tree inside the other gives one tier two
/// owners. A symlink to a separate scratch tree stays ordinary.
/// Two distinct stores may not nest either; profiles resolving to
/// exactly one store share it, and a sibling under `state_dir`
/// (`state_dir/podman`) is an ordinary layout this does not touch.
/// No `storage_root` still means no check against a runtime's own
/// resolved store, which is doctor's to name, not a path this config
/// chose. Refusing at load is what keeps doctor, health, and the
/// worker saying one thing, before any prune or eviction can act on
/// the overlap.
fn storage_tier_error(cfg: &WorkerConfig) -> Result<(), String> {
    let mut roots = Vec::new();
    for (name, p) in &cfg.profiles {
        if let Some(root) = &p.executor.storage_root {
            roots.push((name, root, resolved_tier(root)?));
        }
    }
    let attempts_path = cfg.state_dir.join("attempts");
    let bundles_path = cfg.state_dir.join("bundles");
    // Only a proven overlap is new at load. With no configured store
    // to judge against them, an unresolvable tree (a symlink loop,
    // say) keeps its existing names — doctor's unreadable finding,
    // the worker's startup and bundle-directory proofs — rather than
    // becoming a load failure that hides the rest of the report.
    // A configured store keeps slice 2's fail-closed reading.
    let (attempts, bundles) = match (resolved_tier(&attempts_path), resolved_tier(&bundles_path)) {
        (Ok(attempts), Ok(bundles)) => (attempts, bundles),
        (Err(e), _) | (_, Err(e)) if !roots.is_empty() => return Err(e),
        _ => return Ok(()),
    };
    if attempts.starts_with(&bundles) || bundles.starts_with(&attempts) {
        return Err(format!(
            "storage-tier-overlap: attempts {attempts_path:?} resolves to {attempts:?}, overlapping bundles {bundles_path:?} at {bundles:?} (retention removes children of attempts/ as finished attempts, and bundles/ is the bundle cache's tree even with the cache off); give each tier a tree of its own"
        ));
    }
    let reserved = [
        (
            "attempts",
            attempts,
            "retention removes children of attempts/ as finished attempts",
        ),
        (
            "bundles",
            bundles,
            "bundles/ is the bundle cache's tree even with the cache off",
        ),
    ];
    for (name, root, resolved) in &roots {
        for (tier, tree, why) in &reserved {
            if resolved.starts_with(tree) || tree.starts_with(resolved) {
                return Err(format!(
                    "storage-tier-overlap: profile {name} storage_root {root:?} resolves to {resolved:?}, overlapping the {tier} tree {tree:?} ({why}); give the image store a tree of its own, a sibling of attempts/ and bundles/ or elsewhere"
                ));
            }
        }
    }
    for (i, (name, root, resolved)) in roots.iter().enumerate() {
        for (other, other_root, other_resolved) in &roots[i + 1..] {
            if resolved != other_resolved
                && (resolved.starts_with(other_resolved) || other_resolved.starts_with(resolved))
            {
                return Err(format!(
                    "storage-tier-overlap: profile {name} storage_root {root:?} ({resolved:?}) and profile {other} storage_root {other_root:?} ({other_resolved:?}) are distinct image stores, one inside the other; share exactly one store or give each a tree of its own"
                ));
            }
        }
    }
    Ok(())
}

/// Load and validate strict JSON worker configuration.
pub fn load_config(path: &Path) -> Result<WorkerConfig, String> {
    Ok(load_config_hashed(path)?.0)
}

/// [`load_config`] beside the SHA-256 of the exact bytes it judged.
/// One read feeds both, because hashing a second read could bind a
/// caller -- the launcher's manifest fact, the capacity cron -- to
/// bytes nobody parsed, with an edit landing between the two.
pub(crate) fn load_config_hashed(path: &Path) -> Result<(WorkerConfig, String), String> {
    let bytes =
        std::fs::read(path).map_err(|e| format!("worker config {}: {e}", path.display()))?;
    let digest = sha256_hex(&bytes);
    Ok((load_config_bytes(&bytes, path)?, digest))
}

fn load_config_bytes(bytes: &[u8], path: &Path) -> Result<WorkerConfig, String> {
    let text =
        std::str::from_utf8(bytes).map_err(|e| format!("worker config {}: {e}", path.display()))?;
    let cfg: WorkerConfig =
        serde_json::from_str(text).map_err(|e| format!("worker config {}: {e}", path.display()))?;
    for (who, limit) in &cfg.submitter_limits {
        if !safe_id(who) || !limit.valid() || cfg.submitter_limits.len() > 64 {
            return Err(format!("bad-submitter-limits: {who}: {limit:?}"));
        }
        if !cfg.allowed_submitters.contains(who) {
            // A limit alone lets nobody in, and a reader could think so.
            return Err(format!(
                "bad-submitter-limits: {who} is not in allowed_submitters"
            ));
        }
    }
    if !(1..=256).contains(&cfg.slots)
        || !cfg.images.valid()
        || cfg.profiles.len() > 64
        || cfg.cpus > 100_000
        || cfg.memory_bytes > 1 << 55
        || cfg.disk_bytes > 1 << 55
        || cfg.bundle_cache_bytes > 1 << 55
        || cfg.bundle_cache_bytes > cfg.disk_bytes
        || !(10..=60_000).contains(&cfg.poll_ms)
        || !(10..=60_000).contains(&cfg.renew_ms)
        || !(1..=3_600).contains(&cfg.setup_timeout_secs)
        || cfg.labels.len() > 64
        || cfg.allowed_submitters.iter().any(|s| !safe_id(s))
    {
        return Err(format!(
            "bad-config: worker slots {} poll_ms {} renew_ms {} setup_timeout_secs {} profiles {} bundle_cache_bytes {} disk_bytes {} (cache quota is at most disk_bytes)",
            cfg.slots,
            cfg.poll_ms,
            cfg.renew_ms,
            cfg.setup_timeout_secs,
            cfg.profiles.len(),
            cfg.bundle_cache_bytes,
            cfg.disk_bytes
        ));
    }
    if cfg.release_keys.len() > 16 || cfg.release_keys.iter().any(|k| !sha256_id(k)) {
        return Err("bad-config: release_keys entries must be 64 lowercase hex characters".into());
    }
    if cfg.net_zone.as_deref().is_some_and(|z| !safe_id(z)) {
        return Err("bad-config: net_zone must be a safe identifier".into());
    }
    if cfg
        .gpu_model
        .as_deref()
        .is_some_and(|m| m.trim().is_empty() || !bounded(m.trim(), 128))
    {
        return Err("bad-config: gpu_model must be non-empty and at most 128 bytes".into());
    }
    if let Some(u) = cfg.cas_peer_url.as_deref() {
        crate::cas_resolver::validate_peer_base_url(u).map_err(|e| format!("bad-config: {e}"))?;
    }
    if let Some(probe) = cfg.cuda_probe.as_ref() {
        if !(1..=120).contains(&probe.timeout_secs)
            || !(10..=86_400).contains(&probe.interval_secs)
            || probe.argv.len() > 32
            || probe.argv.iter().any(|a| a.is_empty() || a.len() > 4096)
        {
            return Err(
                "bad-config: cuda_probe timeout_secs must be 1..=120, interval_secs 10..=86400, argv <= 32"
                    .into(),
            );
        }
    }
    if let Some(oci) = cfg.oci_runner.as_ref() {
        let ad = oci_runner_ad(oci);
        if !ad.valid() || !(16..=65_536).contains(&oci.pids) {
            return Err(
                "bad-config: oci_runner requires valid classes, placements, networks (none|egress), pids 16..=65536, and non-empty allowed_image_prefixes or allowed_digests"
                    .into(),
            );
        }
        if oci
            .binary
            .as_deref()
            .is_some_and(|b| b.is_empty() || b.starts_with('-'))
        {
            return Err("bad-config: oci_runner has invalid binary".into());
        }
        if oci.storage_root.as_ref().is_some_and(|p| !p.is_absolute()) {
            return Err("bad-config: oci_runner storage_root must be absolute".into());
        }
        if oci.limits == shared::LIMITS_WALL_TIMEOUT_ONLY && cfg.slots != 1 {
            return Err(format!(
                "limits-wall-timeout-slots: oci_runner names wall-timeout-only on a {}-slot worker (want slots 1)",
                cfg.slots
            ));
        }
        if let Some(e) = executor::empty_mount_shape_error(&oci.empty_mounts, "podman") {
            return Err(format!("bad-config: {e} (oci_runner)"));
        }
        let mut seen_targets: Vec<&str> = Vec::with_capacity(oci.cache_pools.len());
        for (pool_name, pool) in &oci.cache_pools {
            if !shared::valid_cache_pool_name(pool_name) {
                return Err(format!(
                    "bad-config: oci_runner cache_pool name {pool_name:?} is invalid"
                ));
            }
            if !pool.path.is_absolute() {
                return Err(format!(
                    "bad-config: oci_runner cache_pool {pool_name:?} path must be absolute"
                ));
            }
            if !shared::valid_cache_target(&pool.target) {
                return Err(format!(
                    "bad-config: oci_runner cache_pool {pool_name:?} target {:?} must be canonical under /cache/",
                    pool.target
                ));
            }
            if seen_targets
                .iter()
                .any(|seen| shared::cache_targets_overlap(seen, &pool.target))
            {
                return Err(format!(
                    "bad-config: oci_runner cache_pool {pool_name:?} overlaps target {:?}",
                    pool.target
                ));
            }
            seen_targets.push(&pool.target);
        }
        if !oci.gpu_devices.is_empty() {
            if !oci.allow_gpu {
                return Err("bad-config: oci_runner gpu_devices requires allow_gpu=true".into());
            }
            if cfg.allowed_submitters.is_empty() {
                return Err(
                    "bad-config: oci_runner gpu_devices requires non-empty allowed_submitters"
                        .into(),
                );
            }
            for net in &oci.networks {
                if let Some(e) = executor::device_shape_error(
                    &oci.gpu_devices,
                    "podman",
                    net,
                    cfg.governor.is_some(),
                    false,
                ) {
                    return Err(format!("{e} (oci_runner)"));
                }
            }
        }
    }
    // A device label is generated by a probe that opened the device,
    // never typed beside it.
    if let Some(l) = cfg
        .labels
        .iter()
        .find(|l| executor::device_labels().contains(&l.as_str()))
    {
        return Err(format!(
            "device-label-typed: {l:?} in labels; it is generated only when a configured profile grants the device and the host probe opens it"
        ));
    }
    // Reserve label room with every configured device probe-positive,
    // lest a 64-label config fail every claim once the probe passes.
    let reserved: Vec<String> = configured_devices(&cfg)
        .iter()
        .filter_map(|g| executor::device_label(&g.path).map(String::from))
        .collect();
    if cfg.labels.len() + reserved.len() > 64 {
        return Err(format!(
            "device-label-room: {} typed labels plus {} generated device labels over the 64-label advertisement cap",
            cfg.labels.len(),
            reserved.len()
        ));
    }
    for (name, p) in &cfg.profiles {
        if p.argv.is_empty()
            || p.argv.len() > 64
            || p.argv.iter().any(|a| a.len() > 4096)
            || p.classes.is_empty()
            || p.classes.iter().any(|c| !CLASSES.contains(&c.as_str()))
        {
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
        p.executor.validate(name, &p.argv)?;
        if !NETWORKS.contains(&p.network.as_str())
            || (p.network == "egress" && p.executor.kind != "podman")
        {
            return Err(format!(
                "network-{}-unenforceable: profile {name} executor {} (egress is experimental pinned podman/pasta only)",
                p.network, p.executor.kind
            ));
        }
        // Devices: only the probed shape loads. CONTAINER_HOST is an
        // environment, not a config, so the probe snapshot withholds
        // the label under it and plan and doctor refuse it where seen.
        if let Some(e) = executor::device_shape_error(
            &p.executor.devices,
            &p.executor.kind,
            &p.network,
            cfg.governor.is_some(),
            false,
        ) {
            return Err(format!("{e} (profile {name})"));
        }
        if let Some(e) = executor::identity_shape_error(
            &p.executor.identity_grant(),
            &p.executor.kind,
            &p.network,
            cfg.governor.is_some(),
            false,
        ) {
            return Err(format!("{e} (profile {name})"));
        }
        if let Some(e) = executor::seccomp_shape_error(
            &p.executor.seccomp,
            &p.executor.devices,
            &p.executor.kind,
            &p.network,
            cfg.governor.is_some(),
            false,
        ) {
            return Err(format!("{e} (profile {name})"));
        }
        if let Some(e) = executor::unmask_shape_error(
            p.executor.unmask_proc,
            &p.executor.devices,
            &p.executor.kind,
            &p.network,
            cfg.governor.is_some(),
            false,
        ) {
            return Err(format!("{e} (profile {name})"));
        }
        if let Some(e) = executor::systempaths_shape_error(
            p.executor.systempaths_unconfined,
            p.executor.identity.is_some(),
            &p.executor.devices,
            &p.executor.kind,
            &p.network,
            cfg.governor.is_some(),
            false,
        ) {
            return Err(format!("{e} (profile {name})"));
        }
        if let Some(e) = executor::delegated_cgroup_shape_error(
            p.executor.delegated_cgroup,
            p.executor.identity.is_some(),
            &p.executor.devices,
            &p.executor.kind,
            &p.network,
            cfg.governor.is_some(),
            false,
            &p.executor.seccomp,
            p.executor.systempaths_unconfined,
        ) {
            return Err(format!("{e} (profile {name})"));
        }
        if let Some(e) = p
            .executor
            .limits_refusal(&p.network, cfg.governor.is_some(), false)
        {
            return Err(format!("{e} (profile {name})"));
        }
        // An opt-in nothing can honour refuses the config, never a
        // silently unpinned job: an ungoverned host profile has no
        // cgroup to pin, an oci-runner's limits are unenforced, and a
        // wall-timeout-only container creates no cgroup at all.
        if p.holds.as_ref().is_some_and(|h| !safe_id(h)) {
            return Err(format!("profile {name}: holds is not a plain name"));
        }
        if p.cpuset
            && (p.executor.kind == "oci-runner"
                || p.executor.wall_timeout_only()
                || (p.executor.kind == "host" && cfg.governor.is_none()))
        {
            return Err(format!(
                "cpuset-unenforceable: profile {name} executor {} {} (cpuset needs a cgroup-limited container or a governed host profile)",
                p.executor.kind,
                if p.executor.wall_timeout_only() {
                    "wall-timeout-only"
                } else if cfg.governor.is_some() {
                    "governed"
                } else {
                    "ungoverned"
                }
            ));
        }
        // One slot, because admission accounting is the only thing
        // still pretending a declaration is a bound: two uncapped
        // jobs each entitled to the box would meet in the host OOM
        // killer, and neither reason could say which declaration
        // broke. A box that wants more width wants its controllers
        // delegated, or a second worker the operator sizes knowing
        // they share a host nothing divides.
        if p.executor.wall_timeout_only() && cfg.slots != 1 {
            return Err(format!(
                "limits-wall-timeout-slots: profile {name} names wall-timeout-only on a {}-slot worker (want slots 1; declared CPU and memory decide admission only, so concurrent attempts would share a host nothing divides)",
                cfg.slots
            ));
        }
    }
    // A device is kernel attack surface handed to job code, so the
    // named-trusted-submitters rule is enforced, not advised: an
    // empty list is any authenticated submitter. After the profile
    // loop, so a grant that refuses for its own shape keeps that name.
    if cfg.allowed_submitters.is_empty() {
        if let Some(name) = cfg
            .profiles
            .iter()
            .find(|(_, p)| !p.executor.devices.is_empty())
            .map(|(name, _)| name)
        {
            return Err(format!(
                "device-trusted-submitters-required: profile {name} grants a device but allowed_submitters is empty (any authenticated submitter); name the trusted submitters"
            ));
        }
        if let Some(name) = cfg
            .profiles
            .iter()
            .find(|(_, p)| p.executor.identity.is_some())
            .map(|(name, _)| name)
        {
            return Err(format!(
                "identity-trusted-submitters-required: profile {name} names a subordinate identity but allowed_submitters is empty (any authenticated submitter); name the trusted submitters"
            ));
        }
        // Delegation before seccomp, which it always names beside
        // system paths, or its own name could never be the answer.
        if let Some(name) = cfg
            .profiles
            .iter()
            .find(|(_, p)| p.executor.delegated_cgroup)
            .map(|(name, _)| name)
        {
            return Err(format!("delegated-cgroup-trusted-submitters-required: profile {name} names a delegated cgroup but allowed_submitters is empty (any authenticated submitter); name the trusted submitters"));
        }
        if let Some(name) = cfg
            .profiles
            .iter()
            .find(|(_, p)| p.executor.seccomp == "unconfined")
            .map(|(name, _)| name)
        {
            return Err(format!("seccomp-trusted-submitters-required: profile {name} names unconfined seccomp but allowed_submitters is empty (any authenticated submitter); name the trusted submitters"));
        }
        if let Some(name) = cfg
            .profiles
            .iter()
            .find(|(_, p)| p.executor.unmask_proc)
            .map(|(name, _)| name)
        {
            return Err(format!("unmask-trusted-submitters-required: profile {name} names unmasked /proc but allowed_submitters is empty (any authenticated submitter); name the trusted submitters"));
        }
        if let Some(name) = cfg
            .profiles
            .iter()
            .find(|(_, p)| p.executor.systempaths_unconfined)
            .map(|(name, _)| name)
        {
            return Err(format!("systempaths-trusted-submitters-required: profile {name} names unconfined system paths but allowed_submitters is empty (any authenticated submitter); name the trusted submitters"));
        }
        if let Some(name) = cfg
            .profiles
            .iter()
            .find(|(_, p)| p.executor.wall_timeout_only())
            .map(|(name, _)| name)
        {
            return Err(format!("limits-trusted-submitters-required: profile {name} names wall-timeout-only, so job code runs with no CPU, memory, or pids bound, but allowed_submitters is empty (any authenticated submitter); name the trusted submitters"));
        }
    }
    let resolved = cfg.governor.as_ref().map(|g| g.resolve()).transpose()?;
    if let Some(resolved) = &resolved {
        // The refusal narrows, never vanishes: Podman split with
        // network none is the nesting proven by inspection; Docker,
        // oci-runner, egress, and host-network containers refuse by
        // name. (HTCondor refuses a governed config whole, in its
        // wrapper.) CONTAINER_HOST is an environment, not a config,
        // so plan and doctor refuse it where it can be seen.
        for (name, p) in &cfg.profiles {
            if p.executor.kind == "host" {
                continue;
            }
            if let Some(e) = executor::governed_container_error(&p.executor.kind, &p.network, false)
            {
                return Err(format!("{e} (profile {name})"));
            }
            // The root pids.max holds runtime and storage threads
            // beside the payload's own limit.
            if p.executor.pids
                > resolved
                    .pids_per_job
                    .saturating_sub(executor::CONTAINER_RUNTIME_PIDS)
            {
                return Err(format!(
                    "governor-container-pids-over-root: profile {name} pids {} over pids_per_job {} minus {} runtime pids",
                    p.executor.pids,
                    resolved.pids_per_job,
                    executor::CONTAINER_RUNTIME_PIDS
                ));
            }
        }
        if cfg.millicores() == 0 || cfg.memory_bytes == 0 {
            return Err("governor-config: governed worker needs cpu and memory_bytes".into());
        }
        // Governed jobs must declare disk, so a governed worker with
        // no hard disk mechanism could run nothing: refuse the config
        // rather than every job.
        if resolved.disk_quota == "none" || cfg.disk_bytes == 0 {
            return Err("disk-quota-unenforceable: a governed worker needs disk_bytes and governor disk_quota \"ext4-image\"".into());
        }
    }
    // Background work is one thing however it's spelled: the soak
    // class, or any class placed in the background. The cap is
    // judged resolved, so a percent and a preset's empty block count
    // and an explicit byte cap is bounded under either spelling.
    let wants_background = |p: &Profile| {
        p.classes.iter().any(|c| c == "soak") || p.placements.iter().any(|x| x == "background")
    };
    if cfg.profiles.values().any(wants_background)
        && resolved
            .as_ref()
            .and_then(|r| r.background_cap(cfg.memory_bytes))
            .is_none()
    {
        return Err(
            "soak-off: a profile names soak or background placement but no background memory cap resolves (set governor.background or soak_memory_cap_bytes)".into(),
        );
    }
    if cfg
        .profiles
        .values()
        .any(|p| p.cpuset && wants_background(p))
    {
        return Err(
            "soak-cpuset-refused: background CPU isn't reserved, so it can't pin CPUs".into(),
        );
    }
    if resolved
        .as_ref()
        .and_then(|r| r.soak_memory_cap_bytes)
        .is_some_and(|n| n > cfg.memory_bytes)
    {
        return Err("soak-cap-over-envelope: the background byte cap exceeds memory_bytes".into());
    }
    // The advertisement this config will send must satisfy the server.
    // It runs after the profile loop, whose refusals name the rule a
    // shape broke, because the advertisement check covers several of
    // the same shapes generically and a bad-advertisement speaking
    // first would leave the operator guessing. A named limits refusal
    // keeps its name; only the generic shape needs config context.
    let mut ad = advertise(&cfg, &[], None, &reserved, &BTreeMap::new());
    if takes_farm_default(&cfg) {
        // What [`default_runner`] adds; a config without a single job setting is the normal one.
        let graphics = offers_graphics(&cfg);
        ad.oci_runner = Some(oci_runner_ad(&shared::OciRunnerConfig::farm_default(
            graphics,
        )));
    }
    validate_ad(&ad).map_err(|e| {
        if e.starts_with("limits-") {
            e
        } else {
            format!("bad-config: {e}")
        }
    })?;
    // Last, so a profile that refuses for its own shape keeps that name.
    storage_tier_error(&cfg)?;
    Ok(cfg)
}

#[derive(Clone)]
struct Ctx {
    addr: String,
    server_key: String,
    token: String,
    cfg: WorkerConfig,
    governor: Option<Arc<governor::Runtime>>,
    #[cfg(target_os = "linux")]
    gpu_duty_disabled: Arc<AtomicBool>,
    bundles: Arc<BundleCache>,
    /// Host device probes and when they were taken: `advertise` runs
    /// every poll, and a 2 Hz device open in a claim loop is still a
    /// behaviour nobody chose. Refreshed at most every 60 s, and
    /// invalidated by a per-attempt preflight failure.
    devices: Arc<Mutex<(Option<Instant>, DeviceProbes)>>,
    /// The identity host probes on the same terms, in their own cache
    /// so a stale one doesn't also re-open every device.
    identities: Arc<Mutex<(Option<Instant>, IdentityProbes)>>,
    /// Image probes from the background thread, corrected in place
    /// when a job's own preflight proves one stale.
    images: Arc<Mutex<ImageCache>>,
    /// The per-image preflight gates that keep a flipped store to
    /// one job's could-not-run (see `plan_through_image_gate`).
    image_gates: Arc<ImageGates>,
    /// Manifest claims produced once at startup, off the claim loop.
    manifests: Arc<Mutex<BTreeMap<String, ManifestAd>>>,
    /// Bounded CUDA smoke-test capability probe state (idle-only refreshes).
    cuda_probe: Arc<Mutex<CudaProbeState>>,
    /// Cached locally warm OCI image SHA-256 digests (`podman images --no-trunc`),
    /// refreshed at startup and every 60s when `cfg.oci_runner` is configured.
    cached_oci_digests: Arc<Mutex<(Option<Instant>, Vec<String>)>>,
    /// The report about this machine, looked at again every few minutes, and
    /// the last update check it carries.
    self_report: Arc<Mutex<SelfReportCache>>,
    /// Images the farm sends, downloaded off the claim loop.
    fetcher: Arc<ImageFetcher>,
}

/// How long the look at Podman and the settings behind a [`SelfReport`] stands.
const SELF_REPORT_FRESH: Duration = Duration::from_secs(300);

#[derive(Default)]
struct SelfReportCache {
    observed: Option<(Instant, SelfReport)>,
    update: UpdateCheck,
}

/// The current report. A missing piece is written to the log once, with the
/// step that fixes it, and again only when what is missing changes.
fn self_report(ctx: &Ctx) -> SelfReport {
    let mut cache = lock_recover(&ctx.self_report);
    let stale = cache
        .observed
        .as_ref()
        .is_none_or(|(at, _)| at.elapsed() >= SELF_REPORT_FRESH);
    if stale {
        let report = SelfReport::observe(&ctx.cfg, cache.update.clone());
        let before = cache.observed.as_ref().map(|(_, r)| r.next_steps());
        let steps = report.next_steps();
        if before.as_ref() != Some(&steps) {
            for step in &steps {
                eprintln!("farmd worker: {step}");
            }
        }
        cache.observed = Some((Instant::now(), report));
    }
    let mut report = cache.observed.as_ref().map(|(_, r)| r.clone()).unwrap();
    if ctx.cfg.auto_update {
        report.update = cache.update.clone();
    }
    report
}

fn record_update_check(ctx: &Ctx, outcome: &str) {
    lock_recover(&ctx.self_report).update = UpdateCheck::now(outcome);
}

#[cfg(target_os = "linux")]
fn scoped_gpu_duty_requested() -> bool {
    std::env::var_os("FARMD_SCOPED_GPU_DUTY").is_some_and(|value| value == "1")
}

#[cfg(target_os = "linux")]
fn scoped_gpu_duty_disabled(cfg: &WorkerConfig) -> bool {
    cfg.state_dir.join("gpu-duty.disabled").exists()
}

#[cfg(target_os = "linux")]
fn disable_scoped_gpu_duty(ctx: &Ctx, why: &str) {
    if ctx.gpu_duty_disabled.swap(true, Ordering::AcqRel) {
        return;
    }
    if let Err(err) = std::fs::write(
        ctx.cfg.state_dir.join("gpu-duty.disabled"),
        format!("{why}\n"),
    ) {
        eprintln!("farmd worker: could not persist GPU duty disable: {err}");
    }
    eprintln!("farmd worker: scoped GPU duty disabled: {why}");
}

fn actual_gpu_compute(_cfg: &WorkerConfig, configured: u8) -> u8 {
    #[cfg(target_os = "linux")]
    if (1..100).contains(&configured)
        && scoped_gpu_duty_requested()
        && scoped_gpu_duty_disabled(_cfg)
    {
        // Fail closed when fractional GPU cgroup duty cycling cannot be proven
        // (e.g., WSL2 kernels where `cgroup.freeze` is unproven): pause GPU
        // compute in Light mode instead of escalating to unthrottled 100% GPU.
        return 0;
    }
    configured
}

/// Probe every configured device, unless a Podman service would run
/// the job: then no host open earns a label the service could not
/// honour, and each grant carries the shape check's own refusal.
fn probe_configured_devices(cfg: &WorkerConfig, container_host: bool) -> DeviceProbes {
    configured_devices(cfg)
        .iter()
        .map(|g| {
            (
                g.path.clone(),
                if container_host {
                    Err(executor::DEVICE_RUNTIME_SERVICE_UNPROVEN.to_string())
                } else {
                    executor::probe_device(g)
                },
            )
        })
        .collect()
}

/// Probe the host once per configured mapping size: the subordinate
/// ranges and the temp directory ancestry beside them. No identity
/// configured means no file read and no NSS lookup at all, which is
/// also what keeps a private `TMPDIR` from touching a plain profile.
fn probe_configured_identities(cfg: &WorkerConfig) -> IdentityProbes {
    let mut out = IdentityProbes::new();
    for p in cfg.profiles.values() {
        if let Some(i) = &p.executor.identity {
            out.entry(i.size)
                .or_insert_with(|| executor::probe_identity(i));
        }
    }
    out
}

/// The configured image probes, one per distinct runtime, store, and
/// digest: profiles that differ only in argv, limits, or grants
/// share a probe, because none of that changes whether the digest
/// is in the store. First-seen order, so the round is deterministic.
fn image_probe_groups(cfg: &WorkerConfig) -> Vec<(Vec<String>, executor::Executor)> {
    let mut groups: Vec<(String, Vec<String>, executor::Executor)> = vec![];
    for (name, p) in &cfg.profiles {
        let Some(key) = p.executor.image_probe_key() else {
            continue;
        };
        match groups.iter_mut().find(|(k, _, _)| *k == key) {
            Some((_, names, _)) => names.push(name.clone()),
            None => groups.push((key, vec![name.clone()], p.executor.clone())),
        }
    }
    groups
        .into_iter()
        .map(|(_, names, ex)| (names, ex))
        .collect()
}

/// One image probe round: the distinct groups in parallel, up to
/// [`IMAGE_PROBE_PARALLELISM`], with each group recorded as it lands
/// and dated by its own probe start. One wedged store therefore
/// costs its own profiles the probe bound and nothing else, while
/// its neighbours land beside it, and slow stores alone can't
/// stretch a round until its early verdicts expire. The cost is
/// that many concurrent read-only runtime calls, which is the trade
/// the pool sweep already makes.
///
/// Failures stay inside the round they'd otherwise end. A probe
/// that panics records its own group cold by that name and its
/// worker picks up the next group, so one bad store can't take the
/// background thread and every other profile's renewals with it. A
/// worker that won't spawn is said out loud and the workers that did
/// pick up its groups off the shared counter, more slowly; where
/// none spawn, the round probes nothing, the next round tries
/// again, and expiry is what closes the profiles meanwhile. That
/// last part is why no supervision belongs here: a dead probe
/// thread is already safe, just cold.
fn probe_image_round<G: Sync>(
    groups: &[(Vec<String>, G)],
    probe: impl Fn(&G) -> Result<(), String> + Sync,
    record: impl Fn(&[String], Instant, &Result<(), String>) + Sync,
) {
    if groups.is_empty() {
        return;
    }
    let next = std::sync::atomic::AtomicUsize::new(0);
    std::thread::scope(|scope| {
        let wanted = IMAGE_PROBE_PARALLELISM.min(groups.len());
        let mut handles = Vec::new();
        let mut spawn_error = None;
        for _ in 0..wanted {
            let worker = || loop {
                let at = next.fetch_add(1, Ordering::SeqCst);
                let Some((names, group)) = groups.get(at) else {
                    return;
                };
                // Dated before the probe runs, so a slow answer
                // wears the age of the question. The correction guard
                // reads this same moment, which is what stops a probe
                // that was out while a job's preflight corrected the
                // cache from writing its older answer back, however
                // the round's threads happen to interleave.
                let started = Instant::now();
                let result =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| probe(group)))
                        .unwrap_or_else(|_| {
                            Err(
                                "image-probe-panicked: the background image probe panicked; \
                                 refusing rather than trusting what it left"
                                    .into(),
                            )
                        });
                record(names, started, &result);
            };
            match std::thread::Builder::new()
                .name("image-probe-group".into())
                .spawn_scoped(scope, worker)
            {
                Ok(handle) => handles.push(handle),
                Err(e) => spawn_error = Some(e),
            }
        }
        if let Some(e) = spawn_error {
            eprintln!(
                "farmd worker: {} of {wanted} image probe workers didn't spawn: {e}; {}",
                wanted - handles.len(),
                if handles.is_empty() {
                    "this round probed nothing, so verdicts expire on their own dates"
                } else {
                    "the rest pick up their groups"
                }
            );
        }
        // The probes catch their own panics, so a join failing here
        // is bookkeeping rather than a store; either way it ends this
        // worker alone and the next round starts clean.
        for handle in handles {
            let _ = handle.join();
        }
    });
}

/// Probe every pinned image on a background thread: once at once,
/// then on a minute's cadence from each round's start. The thread is
/// the point. A device open and an NSS lookup ride the poll loop's
/// caches because they are local reads, but a runtime CLI can wedge
/// for a call's whole bound twice over per store, and a claim poll
/// that waited on that would stop renewing this worker's presence
/// for work it could run. Each group lands in the cache as its own
/// probe finishes, so one wedged store doesn't hold another store's
/// verdict back, and until a profile's first result it advertises
/// cold and claims nothing. The config is fixed for the life of the
/// process — nothing reloads it — so the groups are settled here. A
/// thread that won't spawn leaves container profiles cold rather
/// than guessed warm, and says so; where one spawns and later dies,
/// the verdicts it left expire instead of advertising forever.
fn start_image_probes(cfg: &WorkerConfig, cache: Arc<Mutex<ImageCache>>) {
    let groups = image_probe_groups(cfg);
    if groups.is_empty() {
        return;
    }
    let spawned = std::thread::Builder::new()
        .name("image-probe".into())
        .spawn(move || loop {
            let round = Instant::now();
            probe_image_round(
                &groups,
                |ex| ex.probe_image().map(|_| ()),
                |names, started, result| lock_recover(&cache).record(names, started, result),
            );
            // A round can still outlast the minute where workers
            // wouldn't spawn and the rest walked the groups in turn;
            // the next one then starts at once, since its verdicts
            // are already that old.
            std::thread::sleep(IMAGE_PROBE_CADENCE.saturating_sub(round.elapsed()));
        });
    if let Err(e) = spawned {
        eprintln!(
            "farmd worker: image probe thread didn't spawn: {e}; container profiles stay cold"
        );
    }
}

/// The cached probes, refreshed when stale. Nothing configured probes
/// nothing at all. `CONTAINER_HOST` is read on every snapshot, ahead
/// of the caches: it is known before a claim, so a service-configured
/// worker advertises no device label and admission refuses a device
/// or identity job without consuming an attempt, rather than `plan`
/// burning one could-not-run per routed job. Under a service the
/// host isn't probed either, since the service would resolve the ranges
/// itself and the shape check refuses the job by that name first.
/// Plain profiles are untouched either way.
///
/// The poll loop takes this before it claims, which is the point:
/// admission decides under the accounting lock and only reads the
/// maps, so a slow directory service can't hold that lock. It still
/// refreshes on a vetoed or full worker's poll, at most once a
/// minute, which is what the device cache already did.
fn host_snapshot(ctx: &Ctx) -> HostProbes {
    let container_host = executor::container_host_set();
    let (cuda_status, cuda_gpu_model) = if ctx.cfg.cuda_probe.as_ref().is_some_and(|p| p.enabled) {
        let st = lock_recover(&ctx.cuda_probe);
        (Some(st.status), st.gpu_model.clone())
    } else {
        (None, None)
    };
    // The image probes ride along under a service too: the probe
    // goes through the same CLI and endpoint a job would, so its
    // verdict is about the store that would actually run the job,
    // while the device and identity shape checks keep refusing the
    // profiles a service can't honour.
    let images = lock_recover(&ctx.images).results.clone();
    let cached_oci_digests = if let Some(oci) = ctx.cfg.oci_runner.as_ref() {
        let mut cache = lock_recover(&ctx.cached_oci_digests);
        if cache
            .0
            .is_none_or(|at| at.elapsed() >= Duration::from_secs(60))
        {
            cache.1 = probe_cached_oci_digests(oci);
            cache.0 = Some(Instant::now());
        }
        cache.1.clone()
    } else {
        vec![]
    };
    let self_report = Some(self_report(ctx));
    if container_host {
        return HostProbes {
            devices: probe_configured_devices(&ctx.cfg, true),
            identities: IdentityProbes::new(),
            images,
            container_host,
            cuda_status,
            cuda_gpu_model,
            cached_oci_digests,
            self_report,
        };
    }
    let devices = {
        let mut cache = lock_recover(&ctx.devices);
        if cache
            .0
            .is_none_or(|at| at.elapsed() >= Duration::from_secs(60))
        {
            cache.1 = probe_configured_devices(&ctx.cfg, false);
            cache.0 = Some(Instant::now());
        }
        cache.1.clone()
    };
    let identities = {
        let mut cache = lock_recover(&ctx.identities);
        if cache
            .0
            .is_none_or(|at| at.elapsed() >= Duration::from_secs(60))
        {
            cache.1 = probe_configured_identities(&ctx.cfg);
            cache.0 = Some(Instant::now());
        }
        cache.1.clone()
    };
    HostProbes {
        devices,
        identities,
        images,
        container_host,
        cuda_status,
        cuda_gpu_model,
        cached_oci_digests,
        self_report,
    }
}

// Each HTTP request needs its own signed challenge. Older servers allow
// 60 per address per minute. Keep polls and transfers to 12 + 20 so the
// default single slot can renew, stream logs and finish while downloading.
// Local policy and pause checks still run at the configured poll interval.
fn web_intervals(addr: &str) -> (Duration, Duration) {
    if https_wire::is_http_server(addr) {
        (Duration::from_secs(5), Duration::from_secs(3))
    } else {
        (Duration::ZERO, Duration::ZERO)
    }
}

impl Ctx {
    /// One piece of an image, over whichever connection this worker has.
    fn image_piece(&self, digest: &str, offset: u64, len: u64) -> Result<Vec<u8>, String> {
        let bound = Duration::from_secs(300);
        if https_wire::is_http_server(&self.addr) {
            return https_wire::get_authenticated(
                &self.addr,
                &self.server_key,
                &self.token,
                &format!("/images/{offset}/{len}/{digest}"),
                bound,
                len as usize,
            );
        }
        let body = json!({"digest": digest, "offset": offset, "len": len});
        self.call_deadline("get-image", body, &[], bound)
            .map(|(_, piece)| piece)
    }
    fn call(
        &self,
        verb: &str,
        body: serde_json::Value,
        blob: &[u8],
    ) -> Result<(serde_json::Value, Vec<u8>), String> {
        request(
            &self.addr,
            &self.server_key,
            Some(&self.token),
            verb,
            body,
            blob,
        )
    }
    fn call_deadline(
        &self,
        verb: &str,
        body: serde_json::Value,
        blob: &[u8],
        overall: Duration,
    ) -> Result<(serde_json::Value, Vec<u8>), String> {
        request_with_deadline(
            &self.addr,
            &self.server_key,
            Some(&self.token),
            verb,
            body,
            blob,
            overall,
        )
    }
}

/// Whether the farm gave no answer, as opposed to saying no. A restarted or
/// overloaded server looks like this for a moment.
fn unanswered(e: &str) -> bool {
    [
        "connect ",
        "write ",
        "read ",
        "empty connection",
        "busy",
        "transaction-lock-timeout",
        "https-error",
        "https-unavailable",
        "overall deadline",
        "timed out reading",
        "https-protocol: truncated",
    ]
    .iter()
    .any(|start| e.starts_with(start))
}

/// Ask again while the farm doesn't answer, for at most `limit`, so that a
/// finished job's results survive a server restart. A refusal returns at once.
fn until_answered<T>(
    limit: Duration,
    what: &str,
    mut ask: impl FnMut() -> Result<T, String>,
) -> Result<T, String> {
    let until = Instant::now() + limit;
    let mut wait = Duration::from_millis(250);
    loop {
        match ask() {
            Err(e) if unanswered(&e) && Instant::now() + wait < until => {
                eprintln!("farmd worker: {what}: {e}; asking again");
                std::thread::sleep(wait);
                wait = (wait * 2).min(Duration::from_secs(10));
            }
            answer => return answer,
        }
    }
}

/// One admitted attempt's accounting: its declaration and, only
/// where the profile opted in, the CPU set allocated with it.
/// Removed only with the accounting, so unproven custody keeps its
/// CPUs as it keeps its slot.
#[derive(Clone)]
pub(crate) struct RunningJob {
    key: (String, u64),
    class: String,
    submitter: String,
    res: Resources,
    cpus: Option<Vec<u32>>,
    is_gpu: bool,
}
type Running = Vec<RunningJob>;

/// Server-granted bounds for one claimed attempt.
#[derive(Clone, Copy)]
struct Grant {
    generation: u64,
    lease_ms: u64,
    log_cap: u64,
    artifact_cap: u64,
}

/// Apparent bytes under a finished attempt (a sparse disk image at
/// its declared size), no symlinks followed; an unwalkable or
/// enormous tree counts as unbounded, so retention prunes it.
fn attempt_bytes(dir: &Path) -> u64 {
    let (mut total, mut seen, mut stack) = (0u64, 0u64, vec![dir.to_path_buf()]);
    while let Some(p) = stack.pop() {
        seen += 1;
        if seen > 200_000 {
            return u64::MAX;
        }
        match std::fs::symlink_metadata(&p) {
            Ok(m) if m.is_dir() => match std::fs::read_dir(&p) {
                Ok(es) => stack.extend(es.flatten().map(|e| e.path())),
                Err(_) => return u64::MAX,
            },
            Ok(m) => total = total.saturating_add(m.len()),
            Err(_) => return u64::MAX,
        }
    }
    total
}

/// Worker retention: the newest 20 finished attempt directories, plus
/// every running one; bundles and checkouts do not accumulate forever.
/// A governed worker also keeps finished attempts inside the configured
/// disk left over by running declarations and the whole bundle-cache
/// quota (reserved, not the bytes present at prune time, so later cache
/// growth cannot spend retention's headroom twice), so twenty retained
/// images cannot far exceed the disk admission accounts for. Admission
/// itself is unchanged: running declarations may still fill
/// `disk_bytes` beside the cache, and checkouts and running setup stay
/// outside job disk declarations, as before.
fn prune_attempts(cfg: &WorkerConfig, running: &[RunningJob]) {
    let dir = cfg.state_dir.join("attempts");
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return;
    };
    let live: Vec<String> = running
        .iter()
        .map(|j| format!("{}-g{}", j.key.0, j.key.1))
        .collect();
    let mut done: Vec<(std::time::SystemTime, PathBuf)> = entries
        .flatten()
        .filter(|e| !live.contains(&e.file_name().to_string_lossy().into_owned()))
        // A custody record not proven removed is never pruned away.
        .filter(|e| {
            !e.path().join("container.json").exists()
                && std::fs::symlink_metadata(e.path().join(host_custody::RECORD)).is_err()
        })
        .map(|e| {
            (
                e.metadata()
                    .and_then(|m| m.modified())
                    .unwrap_or(std::time::UNIX_EPOCH),
                e.path(),
            )
        })
        .collect();
    done.sort_by_key(|(t, _)| std::cmp::Reverse(*t));
    let mut budget = if cfg.governor.is_some() {
        cfg.disk_bytes
            .saturating_sub(
                running
                    .iter()
                    .fold(0u64, |n, j| n.saturating_add(j.res.disk_bytes)),
            )
            .saturating_sub(cfg.bundle_cache_bytes)
    } else {
        u64::MAX
    };
    for (i, (_, path)) in done.into_iter().enumerate() {
        let bytes = if cfg.governor.is_some() {
            attempt_bytes(&path)
        } else {
            0
        };
        if i < 20 && bytes <= budget {
            budget -= bytes;
        } else {
            let _ = std::fs::remove_dir_all(path);
        }
    }
}

/// A lease-sized overall deadline for renewals and reports.
fn lease_deadline(lease_ms: u64) -> Duration {
    Duration::from_millis((lease_ms * 2 / 3).clamp(250, 10_000))
}

enum Admission {
    /// The profile and the opt-in CPU set allocated with the accounting.
    Admitted(Box<Profile>, Option<Vec<u32>>),
    /// This job id is already running here: drop the copy silently. A
    /// report against it could finish the legitimate attempt server-side.
    Duplicate,
    Refused(String),
}

/// Every local admission rule decided atomically under the accounting
/// lock, inserting the accounting only on admission: duplicate job id
/// (any generation), veto, slots, profile/class, submitter, labels,
/// CPU/memory/disk against all running work, exclusivity, and the
/// CPU set a profile that opted in is pinned to. A refused
/// or duplicate copy therefore has no accounting to erase, no attempt
/// directory, and no lease thread.
/// The owner's bound for this submitter, checked on the machine itself: a
/// server that ignores it still can't start the job here.
/// The background lane of an ungoverned worker: its memory cap and how
/// many jobs it runs, apart from the foreground `slots` and CPU. Offered
/// when the generic OCI runner takes background placement. `None` when the
/// owner turned it off.
fn ungoverned_background(cfg: &WorkerConfig) -> Option<(u64, u64)> {
    let takes_background = cfg
        .oci_runner
        .as_ref()
        .is_some_and(|o| o.placements.iter().any(|p| p == "background"));
    if !takes_background || cfg.background_jobs == 0 {
        return None;
    }
    let cap = cfg
        .background_memory_bytes
        .unwrap_or(cfg.memory_bytes / 2)
        .min(cfg.memory_bytes);
    (cap > 0).then_some((cap, cfg.background_jobs))
}

/// A server older than 0.72.0 refuses every claim that offers a background
/// lane without a governor. Turn the lane off for this run, so that the
/// worker goes on taking foreground work; a restart offers it again.
fn give_up_refused_lane(
    cfg: &mut WorkerConfig,
    governed: bool,
    offered: bool,
    error: &str,
) -> bool {
    let refused = !governed && offered && error.contains("bad-advertisement");
    if refused {
        cfg.background_jobs = 0;
    }
    refused
}

/// A background container gets every CPU this worker offers, whatever it
/// declared: it runs at nice 19 in an idle cgroup, so foreground work
/// takes the cores back whenever it wants them. `None` for other jobs.
fn background_width(cfg: &WorkerConfig, job: &Job, governed: bool) -> Option<Job> {
    if governed || !job.spec.background() {
        return None;
    }
    let offered = resolve_presence_budget(cfg, now_ms())
        .map(|b| b.cpu_and_memory_caps(cfg.millicores(), cfg.memory_bytes).0)
        .unwrap_or_else(|| cfg.millicores());
    let host = std::thread::available_parallelism().map_or(1, |n| n.get() as u64);
    let milli = offered.min(host * 1000);
    if milli <= job.spec.resources.millicores() {
        return None;
    }
    let mut wide = job.clone();
    wide.spec.resources.cpu_millicores = Some(milli);
    wide.spec.resources.cpus = milli.div_ceil(1000);
    Some(wide)
}

fn over_submitter_limit(cfg: &WorkerConfig, running: &Running, job: &Job) -> Option<String> {
    let limit = cfg.submitter_limits.get(&job.submitter)?;
    let why = limit.refusal(&job.spec).or_else(|| {
        let n = running
            .iter()
            .filter(|r| r.submitter == job.submitter)
            .count() as u64;
        (n >= limit.jobs).then(|| format!("{n} of {} jobs already running", limit.jobs))
    })?;
    Some(format!("submitter-limit: {}: {why}", job.submitter))
}

fn admit(
    cfg: &WorkerConfig,
    gov: Option<&Arc<governor::Runtime>>,
    running: &mut Running,
    job: &Job,
    generation: u64,
    probes: &HostProbes,
) -> Admission {
    if running.iter().any(|j| j.key.0 == job.id) {
        return Admission::Duplicate;
    }
    let r = &job.spec.resources;
    let mut oci_refusal: Option<String> = None;
    let synthesized_oci: Option<Profile> = if job.spec.profile == shared::GENERIC_OCI_PROFILE {
        match synthesize_oci_profile(cfg, job) {
            Ok(p) => p,
            Err(e) => {
                oci_refusal = Some(e);
                None
            }
        }
    } else {
        None
    };
    let profile: Option<&Profile> = if job.spec.profile == shared::GENERIC_OCI_PROFILE {
        synthesized_oci.as_ref()
    } else {
        cfg.profiles.get(&job.spec.profile).filter(|p| {
            p.classes.contains(&job.spec.class)
                && p.placements.iter().any(|x| {
                    x == if job.spec.background() {
                        "background"
                    } else {
                        "foreground"
                    }
                })
        })
    };
    let presence_budget = resolve_presence_budget(cfg, now_ms());
    let bounds = gov
        .map(|g| g.bounds(cfg.slots, cfg.disk_bytes))
        .unwrap_or_else(|| {
            let (cap_cpu, cap_mem) = match &presence_budget {
                Some(b) => b.cpu_and_memory_caps(cfg.millicores(), cfg.memory_bytes),
                None => (cfg.millicores(), cfg.memory_bytes),
            };
            governor::AdmissionBounds {
                band_cpu: cap_cpu,
                band_memory: cap_mem,
                static_cpu: cfg.millicores(),
                static_memory: cfg.memory_bytes,
                disk: cfg.disk_bytes,
                slots: cfg.slots,
                soak_cap: ungoverned_background(cfg).map(|(cap, _)| cap.min(cap_mem)),
                reserve_bytes: 0,
                foreground_cpu_milli: 1000,
                foreground_memory_milli: 1000,
                background_memory_milli: 1000,
                background_concurrency: ungoverned_background(cfg).map_or(0, |(_, jobs)| jobs),
            }
        });
    let mut used = governor::DeclaredWork::default();
    for j in running.iter() {
        used.add_bounded(
            &bounds,
            &j.class,
            j.res.millicores(),
            j.res.memory_bytes,
            j.res.disk_bytes,
        );
    }
    let fit = governor::admission_refusal(
        &bounds,
        &used,
        job.spec.admission_key(),
        r.millicores(),
        r.memory_bytes,
        r.disk_bytes,
    );
    // Raw, not accounted: a factor discounts the band arithmetic,
    // not the bytes a resident job may still grow into.
    let raw_used = running
        .iter()
        .fold(0u64, |n, j| n.saturating_add(j.res.memory_bytes));
    let host_free = gov
        .map(|g| g.host_free_memory(raw_used))
        .unwrap_or(u64::MAX);
    // The generated label is worker-global, so it is necessary but
    // not sufficient: this profile's own grants, against the cached
    // probe, decide. Refusal requeues and burns no attempt.
    let generated = generated_labels(cfg, &probes.devices, probes.cuda_status);
    let device = profile.and_then(|p| {
        device_refusal(
            &job.spec.profile,
            p,
            &job.spec.requirements,
            &probes.devices,
        )
    });
    // The mapping gets the device treatment, cached snapshot
    // included: a box that can't cover it, or a service that would
    // resolve the ranges itself, refuses here and burns no attempt,
    // and no NSS lookup happens under this lock or in front of the
    // veto below.
    let identity = profile.and_then(|p| identity_refusal(p, gov.is_some(), probes));
    // A service is known before a claim, so a plain unconfined,
    // unmasked or systempaths profile refuses here too rather than plan burning an
    // attempt. Seccomp speaks first, as it does everywhere else.
    let seccomp = profile.and_then(|p| {
        executor::seccomp_shape_error(
            &p.executor.seccomp,
            &p.executor.devices,
            &p.executor.kind,
            &p.network,
            gov.is_some(),
            probes.container_host,
        )
        .or_else(|| {
            executor::unmask_shape_error(
                p.executor.unmask_proc,
                &p.executor.devices,
                &p.executor.kind,
                &p.network,
                gov.is_some(),
                probes.container_host,
            )
        })
        .or_else(|| {
            executor::systempaths_shape_error(
                p.executor.systempaths_unconfined,
                p.executor.identity.is_some(),
                &p.executor.devices,
                &p.executor.kind,
                &p.network,
                gov.is_some(),
                probes.container_host,
            )
        })
        .or_else(|| {
            executor::delegated_cgroup_shape_error(
                p.executor.delegated_cgroup,
                p.executor.identity.is_some(),
                &p.executor.devices,
                &p.executor.kind,
                &p.network,
                gov.is_some(),
                probes.container_host,
                &p.executor.seccomp,
                p.executor.systempaths_unconfined,
            )
        })
        .or_else(|| {
            p.executor
                .limits_refusal(&p.network, gov.is_some(), probes.container_host)
        })
    });
    // A payload the heap-and-init reserve would swallow is known
    // before the claim too, from the profile and the declaration
    // alone, and it isn't the same answer on every worker: a governed
    // payload loses the runtime reserve first, so a declaration this
    // worker can't build in may still fit an ungoverned one. Refusing
    // here requeues it for that worker instead of burning a
    // could-not-run in plan. A declaration under the runtime reserve
    // itself keeps plan's own name for that, below.
    let build = profile.and_then(|p| {
        if !p.executor.build_mount
            || executor::build_mount_shape_error(true, &p.executor.kind).is_some()
        {
            return None;
        }
        let payload = match gov {
            Some(_)
                if r.memory_bytes
                    < executor::CONTAINER_RUNTIME_RESERVE_BYTES
                        + executor::CONTAINER_MIN_PAYLOAD_BYTES =>
            {
                return None;
            }
            Some(_) => r.memory_bytes - executor::CONTAINER_RUNTIME_RESERVE_BYTES,
            None => r.memory_bytes,
        };
        executor::build_mount_tmpfs(payload).err()
    });
    // The second gate behind the advertisement. This worker's own
    // server won't grant a cold profile, but a relayed or buggy one
    // might, and the image may have flipped while the claim was in
    // flight: the poll loop refreshed this field from the live
    // cache at grant time, so what's read here is newer than the
    // snapshot that advertised, and refusing still costs a map
    // lookup and never a runtime call under the accounting lock. It
    // speaks after the shape refusals, which name rules no image
    // pull would fix, and the refusal report requeues the job
    // without consuming an attempt.
    let image =
        profile.and_then(|p| image_refusal(&job.spec.profile, p, &probes.images, Instant::now()));
    let refusal = if !tier_admits(&job.spec.classification, cfg.data_tier.as_deref()) {
        // Classification first, before veto or capacity: fixing the
        // box must not read as fixing where the content may go.
        Some(format!(
            "data-tier-refused: {} content may not run on a {} worker",
            job.spec.classification,
            cfg.data_tier.as_deref().unwrap_or("tierless")
        ))
    } else if cfg.veto_file.as_ref().is_some_and(|p| p.exists())
        || presence_budget.as_ref().is_some_and(|b| b.vetoed)
    {
        Some("vetoed here: the local veto stands".to_string())
    } else if is_gpu_job_request(profile, &job.spec.profile, &job.spec.requirements)
        && cfg.cuda_probe.as_ref().is_some_and(|p| p.enabled)
        && probes.cuda_status != Some("passed")
    {
        Some(format!(
            "cuda-probe-unhealthy: GPU eligibility gated off (status={})",
            probes.cuda_status.unwrap_or("pending")
        ))
    } else if is_gpu_job_request(profile, &job.spec.profile, &job.spec.requirements)
        && presence_budget
            .as_ref()
            .and_then(|b| b.limits.as_ref())
            .is_some_and(|l| {
                actual_gpu_compute(cfg, l.gpu_compute_percent) == 0 || l.gpu_memory_gb == 0
            })
    {
        Some("gpu-paused-in-current-mode: GPU jobs wait while desktop is active/Light".to_string())
    } else if oci_refusal.is_some() {
        oci_refusal
    } else if job.spec.background() && r.exclusive {
        Some("exclusive-background-refused: background never takes a worker alone".into())
    } else if !job.spec.background() && used.primary_slots >= cfg.slots {
        Some(format!(
            "no free slot here: {} of {} {} running",
            if job.spec.background() {
                used.soak_slots
            } else {
                used.primary_slots
            },
            cfg.slots,
            job.spec.class
        ))
    } else if profile.is_none() {
        Some(format!(
            "profile {} not configured for class {}",
            job.spec.profile, job.spec.class
        ))
    } else if !(cfg.allowed_submitters.is_empty()
        || cfg.allowed_submitters.contains(&job.submitter))
    {
        Some(format!("submitter {} not allowed here", job.submitter))
    } else if let Some(e) = over_submitter_limit(cfg, running, job) {
        Some(e)
    } else if device.is_some() {
        device
    } else if identity.is_some() {
        identity
    } else if seccomp.is_some() {
        seccomp
    } else if build.is_some() {
        build
    } else if image.is_some() {
        image
    } else if !job
        .spec
        .requirements
        .iter()
        .all(|l| cfg.labels.contains(l) || generated.contains(l))
    {
        Some(format!(
            "labels {:?} not carried here",
            job.spec.requirements
        ))
    } else if profile.is_some_and(|p| p.network != job.spec.network) {
        Some(format!(
            "network-{}-not-configured: profile {} provides {}",
            job.spec.network,
            job.spec.profile,
            profile.map(|p| p.network.as_str()).unwrap_or("-")
        ))
    } else if gov.is_some() && (r.memory_bytes == 0 || r.disk_bytes == 0) {
        // Zero disk is not "no disk": the work directory exists either
        // way, and undeclared it would be uncapped.
        Some(
            "governor-limits-undeclared: governed jobs must declare memory_bytes and disk_bytes"
                .into(),
        )
    } else if gov.is_some_and(|g| g.r.disk_quota == "none") {
        Some(
            "disk-quota-unenforceable: job declares disk but this worker has no hard disk quota"
                .into(),
        )
    } else if gov.is_some() && r.disk_bytes < DISK_QUOTA_MIN_BYTES {
        Some(format!(
            "disk-quota-unenforceable: {} bytes under the {DISK_QUOTA_MIN_BYTES}-byte ext4-image minimum",
            r.disk_bytes
        ))
    } else if r.millicores() > gpu_cpu_offer(cfg, running) {
        Some("resources over this worker's free capacity (desktop GPU CPU reserve)".into())
    } else if fit.is_some() || r.memory_bytes > host_free {
        Some(format!(
            "resources over this worker's free capacity ({})",
            fit.unwrap_or("host-memory")
        ))
    } else if (r.exclusive && !running.is_empty()) || running.iter().any(|j| j.res.exclusive) {
        Some("exclusive attempt would not be alone".into())
    } else {
        None
    };
    match refusal {
        Some(e) => Admission::Refused(e),
        None => {
            let profile = profile.unwrap().clone();
            // Default is no set at all: the quota plus the
            // thread-cap environment at spawn, the scheduler free
            // to use whichever CPUs are idle. A profile that opted
            // in takes its set here, against the sets pinned jobs
            // hold and under the same lock, so two admissions cannot
            // both be handed the last unheld CPUs. Config already
            // refused an opt-in nothing enforces; rechecked here so
            // no construction path pins by accident or drops a
            // requested set silently.
            if profile.cpuset && gov.is_none() && profile.executor.kind == "host" {
                return Admission::Refused("cpuset-unenforceable: ungoverned host profile".into());
            }
            if profile.cpuset && profile.executor.wall_timeout_only() {
                return Admission::Refused(
                    "cpuset-unenforceable: a wall-timeout-only profile has no cgroup to pin".into(),
                );
            }
            let cpus = if profile.cpuset {
                let pool = match cpuset::allowed() {
                    Ok(p) => p,
                    Err(e) => return Admission::Refused(e),
                };
                let held: Vec<(u64, &[u32])> = running
                    .iter()
                    .filter(|j| j.class != "soak")
                    .filter_map(|j| j.cpus.as_ref().map(|c| (j.res.millicores(), &c[..])))
                    .collect();
                Some(cpuset::allocate(&pool, &held, r.millicores()))
            } else {
                None
            };
            // The declaration is the aggregate memory floor from this
            // moment — setup and a shed included — or no admission.
            if let Some(g) = gov {
                if let Err(e) = g.declare(
                    (job.id.clone(), generation),
                    job.spec.admission_key(),
                    r.memory_bytes,
                    r.millicores(),
                    r.disk_bytes,
                    cfg.slots,
                    cfg.disk_bytes,
                ) {
                    return Admission::Refused(e);
                }
            }
            let job_is_gpu =
                is_gpu_job_request(Some(&profile), &job.spec.profile, &job.spec.requirements);
            running.push(RunningJob {
                key: (job.id.clone(), generation),
                class: job.spec.admission_key().into(),
                submitter: job.submitter.clone(),
                res: r.clone(),
                cpus: cpus.clone(),
                is_gpu: job_is_gpu,
            });
            if gov.is_some() {
                // Before this attempt's image exists, not only after an
                // attempt finishes: retained plus running stays inside
                // the configured disk at every admission.
                prune_attempts(cfg, running);
            }
            Admission::Admitted(Box::new(profile), cpus)
        }
    }
}

/// One synchronous, lease-bounded refusal report: nothing ran, so
/// the server requeues it without consuming an attempt. Admission
/// uses it, and so does the execute thread's first image recheck,
/// which runs before that thread has started anything of its own.
/// No lease thread, no log push, no directory. If it is lost the server
/// lease simply expires; the poll loop then sleeps, so a relay granting
/// jobs to a vetoed or full worker gets at most one refusal per poll.
fn report_refusal(ctx: &Ctx, job: &Job, grant: Grant, reason: &str) {
    if let Err(e) = ctx.call_deadline(
        "report",
        json!({"job_id": job.id, "generation": grant.generation, "outcome": "refused",
               "reason": truncate_str(&clean_text(reason), 4000), "exit_code": None::<i64>,
               "missing_outputs": Vec::<String>::new()}),
        &[],
        lease_deadline(grant.lease_ms),
    ) {
        eprintln!("farmd worker: refusal report {}: {e}", job.id);
    }
}

/// Poll, claim, and run forever. A server that is down starts nothing new;
/// the next poll rejoins.
pub fn run(
    addr: String,
    server_key: String,
    token: String,
    cfg: WorkerConfig,
) -> Result<(), String> {
    run_with_token_file(addr, server_key, token, None, cfg)
}

/// Pull-worker loop with an optional `token_file` path used to verify the
/// new binary's `ping` health check during automatic self-upgrade.
pub fn run_with_token_file(
    addr: String,
    server_key: String,
    token: String,
    token_file: Option<PathBuf>,
    mut cfg: WorkerConfig,
) -> Result<(), String> {
    if let Ok(exe) = std::env::current_exe() {
        crate::self_update::cleanup_prev_binary(&exe);
    }
    secure_state_root(&cfg.state_dir)?;
    std::fs::create_dir_all(cfg.state_dir.join("attempts")).map_err(|e| e.to_string())?;
    // A relative state_dir (the quickstart shape) resolves once, here:
    // attempt paths are mount sources and a cidfile for a runtime
    // spawned inside the work directory.
    cfg.state_dir = std::fs::canonicalize(&cfg.state_dir).map_err(|e| format!("state_dir: {e}"))?;
    #[cfg(target_os = "linux")]
    let _scope_lock = crate::policy::lock_attempt_scopes(&cfg.state_dir)
        .map_err(|e| format!("worker scope custody unavailable: {e}"))?;
    #[cfg(target_os = "linux")]
    crate::policy::ScopedGpuDuty::reap_recorded(&cfg.state_dir)
        .map_err(|e| format!("cannot recover owned attempt scopes: {e}"))?;
    let governor = match &cfg.governor {
        Some(g) => Some(governor::start(g.resolve()?, &cfg)?),
        None => None,
    };
    let bundles = Arc::new(BundleCache::new(
        cfg.state_dir.join("bundles"),
        cfg.bundle_cache_bytes,
    ));
    if cfg.bundle_cache_bytes > 0 {
        // Off creates no directory at all; on, crash temps go and a
        // quota lowered since the last run evicts down before claims.
        bundles.startup()?;
    }
    let (claim_interval, piece_interval) = web_intervals(&addr);
    let mut fetcher = ImageFetcher::new(&cfg.state_dir, cfg.images.clone());
    fetcher.min_piece_interval = piece_interval;
    let fetcher = Arc::new(fetcher);
    let mut ctx = Ctx {
        addr,
        server_key,
        token,
        #[cfg(target_os = "linux")]
        gpu_duty_disabled: Arc::new(AtomicBool::new(scoped_gpu_duty_disabled(&cfg))),
        cfg,
        governor,
        bundles,
        devices: Arc::new(Mutex::new((None, BTreeMap::new()))),
        identities: Arc::new(Mutex::new((None, BTreeMap::new()))),
        images: Arc::new(Mutex::new(ImageCache::default())),
        image_gates: Arc::new(Mutex::new(BTreeMap::new())),
        manifests: Arc::new(Mutex::new(BTreeMap::new())),
        cuda_probe: Arc::new(Mutex::new(CudaProbeState::default())),
        cached_oci_digests: Arc::new(Mutex::new((None, vec![]))),
        self_report: Arc::default(),
        fetcher,
    };
    let ended = executor::reap_recorded(&ctx.cfg.state_dir)?;
    host_custody::reap_recorded(&ctx.cfg.state_dir)?;
    report_ended(&ctx, &ended);
    prune_attempts(&ctx.cfg, &[]);
    // Run the initial bounded CUDA smoke-test probe at startup while 0 jobs run.
    maybe_refresh_cuda_probe(&ctx, &[]);
    let _peer_cas = match ctx.cfg.cas_peer_bind.as_deref() {
        Some(bind_addr) => {
            let store = cas_store(&ctx.cfg)?;
            let secret =
                crate::cas_resolver::derive_peer_hmac_secret(&sha256_hex(ctx.token.as_bytes()));
            let srv = crate::cas_resolver::PeerCasServer::bind(bind_addr, store, secret)?;
            if ctx.cfg.cas_peer_url.is_none() {
                ctx.cfg.cas_peer_url = Some(srv.base_url().to_string());
            }
            eprintln!(
                "farmd worker: Tier 1 PeerCasServer listening on {} (advertised as {})",
                srv.base_url(),
                ctx.cfg.cas_peer_url.as_deref().unwrap_or(srv.base_url())
            );
            Some(srv)
        }
        None => None,
    };
    // After custody is reaped, beside the manifest thread: the first
    // round runs at once, and container profiles advertise cold
    // until their store answers.
    start_image_probes(&ctx.cfg, ctx.images.clone());
    start_image_fetcher(&ctx);
    {
        let (cfg2, out) = (ctx.cfg.clone(), ctx.manifests.clone());
        if let Err(e) = std::thread::Builder::new().spawn(move || {
            for n in cfg2.profiles.keys() {
                match manifest::manifest_claim(&cfg2, n) {
                    Ok(c) => {
                        out.lock().unwrap().insert(n.clone(), c);
                    }
                    Err(e) => {
                        eprintln!("farmd worker: profile {n} advertises no manifest claim: {e}")
                    }
                }
            }
        }) {
            eprintln!("farmd worker: manifest thread didn't spawn: {e}");
        }
    }
    let running: Arc<Mutex<Running>> = Arc::new(Mutex::new(vec![]));
    let mut claim_errors: u32 = 0;
    let mut trial = std::env::current_exe()
        .ok()
        .filter(|exe| crate::update_trial::is_pending(exe))
        .map(|exe| (exe, Instant::now()));
    let mut next_claim = Instant::now();
    let mut saved_report = None;
    let soak = ctx.governor.as_ref().map(|g| g.soak_cgroup.clone());
    let mut sampler =
        crate::utilization::Sampler::new(&ctx.server_key, soak.as_deref(), &ctx.cfg.state_dir);
    let update_interval = Duration::from_secs(
        std::env::var("FARMD_UPDATE_CHECK_SECS")
            .ok()
            .and_then(|s| s.parse::<u64>().ok())
            .filter(|&s| s > 0)
            .unwrap_or(crate::self_update::UPDATE_CHECK_INTERVAL_SECS),
    );
    let mut last_update_check: Option<Instant> = None;
    let mut draining_for: Option<String> = None;
    let mut no_release_key_logged = false;
    let mut last_applied_policy: Option<(
        String,
        Option<crate::policy::ModePolicy>,
        Option<tray::PauseKind>,
    )> = None;
    #[cfg(target_os = "linux")]
    let mut last_foreground: Option<bool> = None;
    #[cfg(target_os = "linux")]
    let mut last_cap_failure: Option<(String, Instant)> = None;
    loop {
        if let Some(budget) = resolve_presence_budget(&ctx.cfg, now_ms()) {
            let key = (
                budget.effective_mode.to_string(),
                budget.policy.clone(),
                budget.pause,
            );
            let changed = last_applied_policy.as_ref() != Some(&key);
            if changed {
                let prev = last_applied_policy
                    .as_ref()
                    .map(|(mode, _, _)| mode.as_str())
                    .unwrap_or("startup");
                eprintln!("farmd worker: mode transition {prev} -> {} (reason={}, pause={:?}, budget={}%)",
                    budget.effective_mode, budget.reason, budget.pause, budget.percent);
            }
            #[cfg(target_os = "linux")]
            if changed
                || last_cap_failure
                    .as_ref()
                    .is_some_and(|(_, at)| at.elapsed() >= Duration::from_secs(5))
            {
                if let Some(policy) = &budget.policy {
                    match crate::policy::apply_farm_slice_limits(budget.effective_mode, policy) {
                        Ok(msg) => {
                            eprintln!("farmd worker: {msg}");
                            last_cap_failure = None;
                        }
                        Err(e) => {
                            if changed
                                || last_cap_failure.as_ref().is_none_or(|(last, _)| last != &e)
                            {
                                eprintln!("farmd worker: farm.slice limits not applied ({e})");
                            }
                            last_cap_failure = Some((e, Instant::now()));
                        }
                    }
                } else {
                    last_cap_failure = None;
                }
            }
            last_applied_policy = Some(key);
            #[cfg(target_os = "linux")]
            {
                let foreground = running.lock().unwrap().iter().any(|j| j.class != "soak");
                if last_foreground != Some(foreground) {
                    last_foreground = Some(foreground);
                    match crate::policy::apply_farm_slice_weight(foreground) {
                        Ok(msg) => eprintln!("farmd worker: {msg}"),
                        Err(e) => eprintln!("farmd worker: CPU weight not applied ({e})"),
                    }
                }
            }
        }
        if ctx.cfg.auto_update && last_update_check.is_none_or(|t| t.elapsed() >= update_interval) {
            if ctx.cfg.release_keys.is_empty() {
                if !no_release_key_logged {
                    eprintln!(
                        "farmd worker: auto-update skipped (no offline release_keys pinned in worker config)"
                    );
                    no_release_key_logged = true;
                }
                last_update_check = Some(Instant::now());
                record_update_check(&ctx, "off");
            } else {
                let active_count = running.lock().unwrap().len();
                if active_count > 0 {
                    // A busy worker is never idle by itself: with a newer
                    // release on offer it takes nothing new until it has it.
                    if draining_for.is_none() {
                        let offered =
                            std::env::current_exe()
                                .map_err(|e| e.to_string())
                                .and_then(|exe| {
                                    crate::self_update::newer_release(
                                        &ctx.addr,
                                        &ctx.server_key,
                                        &ctx.token,
                                        &exe,
                                        env!("CARGO_PKG_VERSION"),
                                        Duration::from_secs(15),
                                    )
                                });
                        match offered {
                            Ok(Some(release)) => {
                                eprintln!(
                                    "farmd worker: update to {} waits for {active_count} running job(s); no new ones until then",
                                    release.version
                                );
                                record_update_check(&ctx, "waiting-for-job");
                                draining_for = Some(release.version);
                            }
                            Ok(None) => {
                                last_update_check = Some(Instant::now());
                                record_update_check(&ctx, "current");
                            }
                            Err(e) => {
                                last_update_check = Some(Instant::now());
                                record_update_check(&ctx, "failed");
                                eprintln!("farmd worker: auto-update check failed: {e}");
                            }
                        }
                    }
                } else {
                    draining_for = None;
                    last_update_check = Some(Instant::now());
                    if let (Ok(exe), Some(ref tf)) = (std::env::current_exe(), &token_file) {
                        match crate::self_update::check_and_apply_with(
                            &ctx.addr,
                            &ctx.server_key,
                            &ctx.cfg.release_keys,
                            &ctx.token,
                            tf,
                            &exe,
                            &ctx.cfg.state_dir,
                            env!("CARGO_PKG_VERSION"),
                            Duration::from_secs(15),
                            crate::self_update::SwapMode::Trial,
                        ) {
                            Ok(Some(rec)) => {
                                eprintln!(
                                    "farmd worker: updated {} -> {}; restarting",
                                    rec.from_version, rec.to_version
                                );
                                if let Err(e) = crate::self_update::reexec_self(&exe) {
                                    eprintln!("farmd worker: reexec failed ({e}); exiting for supervisor restart");
                                    std::process::exit(75);
                                }
                            }
                            Ok(None) => record_update_check(&ctx, "current"),
                            Err(e) => {
                                record_update_check(&ctx, "failed");
                                eprintln!("farmd worker: auto-update skipped/failed: {e}");
                            }
                        }
                    }
                }
            }
        }
        {
            let snap = running.lock().unwrap().clone();
            maybe_refresh_cuda_probe(&ctx, &snap);
        }
        default_runner(&mut ctx);
        let mut probes = host_snapshot(&ctx);
        let mut ad = advertise_probed(
            &ctx.cfg,
            &running.lock().unwrap(),
            ctx.governor.as_ref(),
            &generated_labels(&ctx.cfg, &probes.devices, probes.cuda_status),
            &ctx.manifests.lock().unwrap(),
            &probes.images,
            probes.cuda_status,
        );
        if Instant::now() < next_claim {
            ctx.fetcher.set_paused(ad.vetoed);
            std::thread::sleep(Duration::from_millis(ctx.cfg.poll_ms));
            continue;
        }
        next_claim = Instant::now() + claim_interval;
        ctx.fetcher.round(ad.vetoed);
        ad.cached_oci_digests = probes.cached_oci_digests.clone();
        ctx.fetcher.hide_withheld(&mut ad.cached_oci_digests);
        if ad.gpu_model.is_none()
            && (ctx.cfg.gpu_memory_bytes.is_some()
                || ctx.cfg.gpu_tflops.is_some()
                || probes.cuda_status == Some("passed"))
        {
            ad.gpu_model = probes
                .cuda_gpu_model
                .clone()
                .or_else(cached_nvidia_proc_gpu_model);
        }
        ad.self_report = probes.self_report.clone();
        if let Some(version) = &draining_for {
            let why = format!("updates to farmd {version} when its running jobs have ended");
            (ad.vetoed, ad.can_claim, ad.pause_note) = (true, false, Some(why));
        }
        if let Some(why) = ad.self_report.as_ref().and_then(SelfReport::at_risk) {
            // As if paused: what runs goes on, nothing new is taken.
            (ad.vetoed, ad.can_claim, ad.pause_note) = (true, false, Some(why.into()));
        }
        if let Some(report) = &ad.self_report {
            if saved_report.as_ref() != Some(report) {
                match report.save(&ctx.cfg.state_dir) {
                    Ok(()) => saved_report = Some(report.clone()),
                    Err(e) => eprintln!("farmd worker: could not save the local report: {e}"),
                }
            }
        }
        ad.image = ctx.fetcher.status();
        ad.utilization = sampler.sample(&ctx.cfg.state_dir, soak.as_deref(), || {
            running
                .lock()
                .unwrap()
                .iter()
                .map(|j| {
                    let background = matches!(j.class.as_str(), "soak" | "backfill");
                    (j.key.0.clone(), j.key.1, background)
                })
                .collect()
        });
        match ctx.call_deadline("claim", json!({"ad": ad}), &[], Duration::from_secs(10)) {
            Ok((body, _)) if !body["job"].is_null() => {
                claim_errors = 0; // a claimed job proved the path too
                confirm_update(&mut trial);
                let claimed = (|| -> Result<(Job, Grant), String> {
                    let job: Job =
                        serde_json::from_value(body["job"].clone()).map_err(|e| e.to_string())?;
                    // A server record drives paths and a spawn: revalidate it.
                    validate_job(&job)?;
                    let g = Grant {
                        generation: body["generation"].as_u64().unwrap_or(0),
                        lease_ms: body["lease_ms"].as_u64().unwrap_or(0),
                        log_cap: body["log_cap_bytes"].as_u64().unwrap_or(0),
                        artifact_cap: body["artifact_cap_bytes"].as_u64().unwrap_or(0),
                    };
                    if job.state != "running"
                        || job.attempts.last().map(|a| a.generation) != Some(g.generation)
                        || !(50..=3_600_000).contains(&g.lease_ms)
                        || !(1..=64 << 20).contains(&g.log_cap)
                        || !(1..=BLOB_CAP).contains(&g.artifact_cap)
                    {
                        return Err(format!("corrupt-record: claim grant for {}", job.id));
                    }
                    Ok((job, g))
                })();
                match claimed {
                    Ok((job, grant)) => {
                        // Admission is decided here, atomically with the
                        // accounting (see `admit`). Only an admitted job
                        // gets a thread, a lease, and a directory, and only
                        // that thread removes the accounting it inserted.
                        // Duplicates are dropped and refusals reported
                        // synchronously, then the loop sleeps its poll:
                        // refusal threads and claim rate stay bounded.
                        // The images are read fresh first: the snapshot
                        // advertised before a claim that may have taken
                        // seconds, and a correction inside that window
                        // is exactly the fact admission exists to use.
                        refresh_images(&mut probes, &ctx.images);
                        match admit(
                            &ctx.cfg,
                            ctx.governor.as_ref(),
                            &mut running.lock().unwrap(),
                            &job,
                            grant.generation,
                            &probes,
                        ) {
                            Admission::Duplicate => eprintln!(
                                "farmd worker: dropping duplicate claim for running {}",
                                job.id
                            ),
                            Admission::Refused(e) => report_refusal(&ctx, &job, grant, &e),
                            Admission::Admitted(profile, cpus) => {
                                let (c, r) = (ctx.clone(), running.clone());
                                let key = (job.id.clone(), grant.generation);
                                let (job2, key2) = (job.clone(), key.clone());
                                // Set before a container or a recorded
                                // host group can spawn, cleared only on
                                // proven removal (or a proven non-spawn):
                                // unproven custody keeps its slot and
                                // resources until a successor reaps it,
                                // panic included.
                                let unproven = Arc::new(AtomicBool::new(false));
                                let held = unproven.clone();
                                let image = (job.spec.profile == shared::GENERIC_OCI_PROFILE)
                                    .then(|| ctx.fetcher.hold(job.spec.oci_image.as_deref()?))
                                    .flatten();
                                match std::thread::Builder::new().spawn(move || {
                                    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                                        || execute(&c, &job2, grant, &profile, &cpus, &held),
                                    ));
                                    let snapshot = {
                                        let mut r = r.lock().unwrap();
                                        if unproven.load(Ordering::SeqCst) {
                                            eprintln!(
                                                "farmd worker: custody unproven for {:?}; holding its slot until restart reaps it",
                                                key2
                                            );
                                        } else {
                                            r.retain(|j| j.key != key2);
                                            if let Some(g) = &c.governor {
                                                g.release_declared(&key2);
                                            }
                                        }
                                        r.clone()
                                    };
                                    drop(image);
                                    prune_attempts(&c.cfg, &snapshot);
                                }) {
                                    Ok(_) => continue, // fill other free slots
                                    Err(e) => {
                                        running.lock().unwrap().retain(|j| j.key != key);
                                        if let Some(g) = &ctx.governor {
                                            g.release_declared(&key);
                                        }
                                        report_refusal(
                                            &ctx,
                                            &job,
                                            grant,
                                            &format!("cannot spawn attempt thread: {e}"),
                                        );
                                    }
                                }
                            }
                        }
                    }
                    Err(e) => eprintln!("farmd worker: refusing claim: {e}"),
                }
            }
            Ok((body, _)) => {
                claim_errors = 0;
                confirm_update(&mut trial);
                ctx.fetcher
                    .offered(serde_json::from_value(body["image"].clone()).ok());
            }
            Err(e)
                if give_up_refused_lane(
                    &mut ctx.cfg,
                    ctx.governor.is_some(),
                    ad.soak.is_some(),
                    &e,
                ) =>
            {
                eprintln!("farmd worker: the farm server is too old for a background lane; running without one until restarted: {e}");
            }
            Err(e) => {
                // A down tunnel backs off (to 30 s) and logs once per
                // streak, instead of journal spam every poll.
                if claim_errors == 0 {
                    eprintln!("farmd worker: claim: {e}");
                }
                claim_errors = claim_errors.saturating_add(1).min(16);
                if trial
                    .as_ref()
                    .is_some_and(|(_, since)| since.elapsed() > UPDATE_TRIAL_WAIT)
                {
                    eprintln!("farmd worker: the farm never answered after the update; exiting so that this start counts as failed");
                    std::process::exit(75);
                }
            }
        }
        // A claimed job also proved the path; only errors grow the sleep.
        let backoff = ctx
            .cfg
            .poll_ms
            .saturating_mul(1u64 << claim_errors.min(6))
            .min(30_000);
        std::thread::sleep(Duration::from_millis(if claim_errors == 0 {
            ctx.cfg.poll_ms
        } else {
            backoff
        }));
    }
}

/// An advertisement with no image probes behind it, for judging a
/// config's shape before a worker exists: container profiles read
/// cold there, which is what an unprobed profile is. The poll loop
/// always goes through `advertise_probed` with its snapshot.
pub(crate) fn advertise(
    cfg: &WorkerConfig,
    running: &[RunningJob],
    gov: Option<&Arc<governor::Runtime>>,
    generated: &[String],
    manifests: &BTreeMap<String, ManifestAd>,
) -> Advertisement {
    let cuda_status = cfg
        .cuda_probe
        .as_ref()
        .filter(|p| p.enabled)
        .map(|_| "pending");
    advertise_probed(
        cfg,
        running,
        gov,
        generated,
        manifests,
        &ImageProbes::new(),
        cuda_status,
    )
}

const PRESENCE_MAX_AGE_MS: u64 = 90_000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ResolvedBudget {
    pub(crate) percent: u64,
    pub(crate) vetoed: bool,
    pub(crate) reason: &'static str,
    pub(crate) effective_mode: &'static str,
    pub(crate) policy: Option<crate::policy::ModePolicy>,
    pub(crate) limits: Option<crate::policy::ModeLimits>,
    pause: Option<tray::PauseKind>,
    pause_requeues: Option<tray::PauseRequeues>,
}

impl ResolvedBudget {
    pub(crate) fn pause_now(&self) -> bool {
        self.pause == Some(tray::PauseKind::Now)
    }

    /// Low-memory background jobs keep to their own memory cap at the lowest
    /// priority, outside the foreground limits, unless the owner bound them.
    pub(crate) fn background_exempt(&self) -> bool {
        !self.pause_now()
            && !self
                .policy
                .as_ref()
                .is_some_and(|p| p.bound_background_by_foreground)
    }

    /// Whether the mode's limits skip this job. A GPU job never skips them:
    /// low CPU priority doesn't keep a GPU free for the owner.
    pub(crate) fn exempts(&self, background: bool, gpu: bool) -> bool {
        background && !gpu && self.background_exempt()
    }

    /// Whether a running job must be frozen now, by an explicit pause or
    /// because the owner wants no foreground work while present.
    pub(crate) fn holds(&self, background: bool, gpu: bool) -> bool {
        self.pause_now() || (self.effective_mode == "none" && !self.exempts(background, gpu))
    }

    pub(crate) fn cpu_and_memory_caps(&self, cfg_milli: u64, cfg_mem: u64) -> (u64, u64) {
        if let Some(ref l) = self.limits {
            (
                u64::from(l.cpus).saturating_mul(1000).min(cfg_milli),
                u64::from(l.memory_gb)
                    .saturating_mul(1u64 << 30)
                    .min(cfg_mem),
            )
        } else {
            (
                cfg_milli.saturating_mul(self.percent) / 100,
                cfg_mem.saturating_mul(self.percent) / 100,
            )
        }
    }

    pub(crate) fn free_gpu_bytes(&self, total_gpu: u64) -> u64 {
        if self.vetoed {
            return 0;
        }
        if let Some(ref l) = self.limits {
            if l.gpu_compute_percent == 0 {
                return 0;
            }
            u64::from(l.gpu_memory_gb)
                .saturating_mul(1u64 << 30)
                .min(total_gpu)
        } else {
            total_gpu.saturating_mul(self.percent) / 100
        }
    }
}

/// The nice value a job starts at. Foreground work gives way a little to
/// the owner's own processes, background work to everything else.
#[cfg(not(windows))]
fn job_nice(background: bool) -> libc::c_int {
    if background {
        19
    } else {
        5
    }
}

pub(crate) fn is_gpu_job_request(
    profile: Option<&Profile>,
    profile_name: &str,
    requirements: &[String],
) -> bool {
    if profile_name.to_ascii_lowercase().contains("gpu")
        || profile_name.to_ascii_lowercase().contains("cuda")
    {
        return true;
    }
    if requirements.iter().any(|r| {
        let lower = r.to_ascii_lowercase();
        lower.contains("gpu") || lower.contains("cuda") || lower.contains("nvidia")
    }) {
        return true;
    }
    if let Some(p) = profile {
        if p.executor.devices.iter().any(|d| {
            d.path.contains("nvidia") || d.path.contains("dxg") || d.path.contains("/dev/dri")
        }) {
            return true;
        }
    }
    false
}

pub(crate) fn resolve_presence_budget(cfg: &WorkerConfig, now_ms: u64) -> Option<ResolvedBudget> {
    if cfg.presence_files.is_empty() {
        return None;
    }
    let active_pct = cfg.active_budget_percent.unwrap_or(50).min(100);
    let idle_pct = cfg.idle_budget_percent.unwrap_or(100).clamp(1, 100);
    let mut freshest: Option<tray::PresenceSnapshot> = None;
    for path in &cfg.presence_files {
        let Ok(meta) = std::fs::metadata(path) else {
            continue;
        };
        if meta.len() > 16_384 {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(path) else {
            continue;
        };
        let Ok(snap) = serde_json::from_str::<tray::PresenceSnapshot>(&text) else {
            continue;
        };
        if snap.schema != "farmd/presence/v1" {
            continue;
        }
        if freshest
            .as_ref()
            .is_none_or(|cur| snap.observed_ms >= cur.observed_ms)
        {
            freshest = Some(snap);
        }
    }
    let Some(snap) = freshest else {
        return Some(ResolvedBudget {
            percent: active_pct,
            vetoed: false,
            reason: "presence-missing",
            effective_mode: "light",
            policy: None,
            limits: None,
            pause: None,
            pause_requeues: None,
        });
    };
    let policy = snap.policy.clone();
    let with_mode =
        |percent: u64, vetoed: bool, reason: &'static str, effective_mode: &'static str| {
            let limits = policy
                .as_ref()
                .map(|p| p.limits_for(effective_mode).clone());
            ResolvedBudget {
                percent,
                vetoed,
                reason,
                effective_mode,
                policy: policy.clone(),
                limits,
                pause: None,
                pause_requeues: None,
            }
        };
    use crate::policy::Share;
    let share = |control: &str| {
        policy
            .as_ref()
            .unwrap_or(&crate::policy::ModePolicy::default())
            .share_for(control, &snap.state)
    };
    // A stale file is mostly a signed-out desktop, where nobody is present.
    if now_ms.abs_diff(snap.observed_ms) > PRESENCE_MAX_AGE_MS {
        return Some(with_mode(active_pct, false, "presence-stale", "light"));
    }
    let pause_active =
        snap.mode == "paused" && snap.pause_until_ms.is_none_or(|until| until > now_ms);
    let full_now_active = snap.full_now_since_ms.is_some()
        && snap
            .full_now_present_until_ms
            .is_some_and(|until| until > now_ms)
        && snap.state == "present";
    if pause_active {
        let pause = snap.pause_kind.unwrap_or_default();
        // Older reference servers accept the paused admission reason.
        // The local presence snapshot carries which action was chosen.
        let mut budget = if pause == tray::PauseKind::Drain {
            let control = if snap.drain_from_light {
                "light"
            } else {
                "full"
            };
            // A drain is there to finish the running jobs, so it never holds
            // them at `none`.
            if full_now_active || share(control) == Share::Full {
                with_mode(idle_pct, true, "paused", "full")
            } else {
                with_mode(active_pct, true, "paused", "light")
            }
        } else {
            with_mode(0, true, "paused", "paused")
        };
        budget.pause = Some(pause);
        budget.pause_requeues = snap.pause_requeues.filter(tray::PauseRequeues::valid);
        return Some(budget);
    }
    if full_now_active && snap.effective_mode.as_deref() == Some("full") {
        return Some(with_mode(idle_pct, false, "full-now-override", "full"));
    }
    let share = share(&snap.mode);
    // Servers accept a fixed list of reasons, so a held foreground is
    // reported as the desktop activity that caused it.
    let reason = match snap.state.as_str() {
        _ if snap.mode == "light" && share == Share::Light => "light-mode",
        "idle" if share == Share::Light => "light-mode",
        "idle" => "desktop-idle",
        "present" => "desktop-active",
        _ => "presence-missing",
    };
    let percent = match share {
        Share::Full => idle_pct,
        Share::Light => active_pct,
        Share::None => 0,
    };
    let mut budget = with_mode(percent, false, reason, share.mode());
    // With background jobs bound to the foreground limits, `none` leaves
    // nothing that this worker may take.
    budget.vetoed = share == Share::None && !budget.background_exempt();
    Some(budget)
}

/// Check the same lock on both advertisement and admission. Never wait
/// behind a trainer, create its file, or change a running allocation.
fn gpu_cpu_offer(cfg: &WorkerConfig, running: &[RunningJob]) -> u64 {
    use std::os::fd::AsRawFd;
    let Some(path) = &cfg.gpu_slot_lock else {
        return u64::MAX;
    };
    // A missing or unreadable configured lock is not evidence of an idle GPU.
    if std::fs::File::open(path).is_ok_and(|file| {
        // SAFETY: the file owns this descriptor until the end of the check.
        unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_SH | libc::LOCK_NB) == 0 }
    }) {
        return u64::MAX;
    }
    let reserve = cfg.gpu_reserved_cpus.unwrap_or(8).saturating_mul(1000);
    running
        .iter()
        .fold(cfg.millicores().saturating_sub(reserve), |free, j| {
            free.saturating_sub(j.res.millicores())
        })
}

/// The words after `farm:` in the first line of a pause file. Any other text
/// stays on the machine: its owner may have written it for nobody else.
fn pause_note(file: Option<&Path>) -> Option<String> {
    let mut start = String::new();
    std::fs::File::open(file?)
        .ok()?
        .take(512)
        .read_to_string(&mut start)
        .ok()?;
    let note: String = start
        .lines()
        .next()?
        .strip_prefix("farm:")?
        .chars()
        .filter(|c| !c.is_control())
        .take(PAUSE_NOTE_CHARS)
        .collect();
    Some(note.trim().to_string()).filter(|n| !n.is_empty())
}

fn advertise_probed(
    cfg: &WorkerConfig,
    running: &[RunningJob],
    gov: Option<&Arc<governor::Runtime>>,
    generated: &[String],
    manifests: &BTreeMap<String, ManifestAd>,
    images: &ImageProbes,
    cuda_status: Option<&str>,
) -> Advertisement {
    let presence_budget = resolve_presence_budget(cfg, now_ms());
    let vetoed = cfg.veto_file.as_ref().is_some_and(|p| p.exists())
        || presence_budget.as_ref().is_some_and(|b| b.vetoed);
    // Raw declarations. The accounted sum inside the governed arm
    // discounts by the factors, and it used to shadow this one.
    let mut raw = governor::DeclaredWork::default();
    for j in running {
        raw.add(
            &j.class,
            j.res.millicores(),
            j.res.memory_bytes,
            j.res.disk_bytes,
        );
    }
    let (total_milli, total_memory, free_milli, free_memory, governor, soak) = match gov {
        Some(g) => {
            let (cm, cme) = g.ceiling();
            let ad = g.snapshot();
            let b = g.bounds(cfg.slots, cfg.disk_bytes);
            let mut used = governor::DeclaredWork::default();
            for j in running {
                used.add_bounded(
                    &b,
                    &j.class,
                    j.res.millicores(),
                    j.res.memory_bytes,
                    j.res.disk_bytes,
                );
            }
            let host = g.host_free_memory(raw.memory());
            let soak = b.soak_cap.map(|cap| SoakAd {
                memory_cap_bytes: cap,
                static_cpu_millicores: b.static_cpu,
                static_memory_bytes: b.static_memory,
                running: used.soak_slots,
                free_memory_bytes: cap
                    .saturating_sub(used.soak_memory)
                    .min(b.static_memory.saturating_sub(used.memory()))
                    .min(host),
                concurrency: b.background_concurrency,
                foreground_cpu_milli: b.foreground_cpu_milli,
                foreground_memory_milli: b.foreground_memory_milli,
                background_memory_milli: b.background_memory_milli,
            });
            (
                cm,
                cme,
                b.band_cpu.saturating_sub(used.primary_cpu),
                b.band_memory
                    .saturating_sub(used.primary_memory)
                    .min(b.static_memory.saturating_sub(used.memory()))
                    .min(host),
                Some(ad),
                soak,
            )
        }
        None => {
            let (cap_milli, cap_mem) = match &presence_budget {
                Some(b) => b.cpu_and_memory_caps(cfg.millicores(), cfg.memory_bytes),
                None => (cfg.millicores(), cfg.memory_bytes),
            };
            let held = presence_budget
                .as_ref()
                .is_some_and(|b| b.holds(true, false));
            let soak = ungoverned_background(cfg)
                .filter(|_| !held)
                .map(|(cap, jobs)| {
                    let cap = cap.min(cap_mem);
                    SoakAd {
                        memory_cap_bytes: cap,
                        static_cpu_millicores: cfg.millicores(),
                        static_memory_bytes: cfg.memory_bytes,
                        running: raw.soak_slots,
                        free_memory_bytes: cap
                            .saturating_sub(raw.soak_memory)
                            .min(cap_mem.saturating_sub(raw.memory())),
                        concurrency: jobs,
                        foreground_cpu_milli: 1000,
                        foreground_memory_milli: 1000,
                        background_memory_milli: 1000,
                    }
                });
            (
                cfg.millicores(),
                cfg.memory_bytes,
                cap_milli.saturating_sub(raw.primary_cpu),
                cap_mem.saturating_sub(raw.memory()),
                None,
                soak,
            )
        }
    };
    let mode_offer = presence_budget.as_ref().and_then(|budget| {
        let limits = budget.limits.as_ref()?;
        let (cpu_millicores, memory_bytes) = budget.cpu_and_memory_caps(total_milli, total_memory);
        Some(ModeOffer {
            cpu_millicores,
            memory_bytes,
            gpu_memory_bytes: cfg
                .gpu_memory_bytes
                .map(|configured| configured.min(u64::from(limits.gpu_memory_gb) << 30)),
            gpu_compute_percent: actual_gpu_compute(cfg, limits.gpu_compute_percent),
        })
    });
    let (free_milli, free_memory) = if let Some(offer) = &mode_offer {
        (
            free_milli.min(offer.cpu_millicores.saturating_sub(raw.primary_cpu)),
            free_memory.min(
                offer.memory_bytes.saturating_sub(
                    if presence_budget
                        .as_ref()
                        .is_some_and(ResolvedBudget::background_exempt)
                    {
                        raw.primary_memory
                    } else {
                        raw.memory()
                    },
                ),
            ),
        )
    } else {
        (free_milli, free_memory)
    };
    let free_milli = free_milli.min(gpu_cpu_offer(cfg, running));
    let cuda_probe_gated_off =
        cfg.cuda_probe.as_ref().is_some_and(|p| p.enabled) && cuda_status != Some("passed");
    let (gpu_memory_bytes, free_gpu_memory_bytes) = match cfg.gpu_memory_bytes {
        Some(total_gpu) => {
            let free = if vetoed
                || cuda_probe_gated_off
                || mode_offer
                    .as_ref()
                    .is_some_and(|offer| offer.gpu_compute_percent == 0)
            {
                0
            } else if let Some(ref b) = presence_budget {
                b.free_gpu_bytes(total_gpu)
            } else {
                total_gpu
            };
            (Some(total_gpu), Some(free))
        }
        None => (None, None),
    };
    let budget_percent = presence_budget.as_ref().map(|b| b.percent);
    // Servers before 0.65.0 refuse a claim that names the override, so it's
    // advertised as the desktop activity it overrides.
    let budget_reason = presence_budget.as_ref().map(|b| {
        match b.reason {
            "full-now-override" => "desktop-active",
            reason => reason,
        }
        .to_string()
    });
    let frozen = governor
        .as_ref()
        .is_some_and(|g| g.envelope_cpu_millicores == 0)
        || presence_budget
            .as_ref()
            .is_some_and(|b| b.holds(false, false));
    // One moment for the whole advertisement, taken where the
    // verdicts are read rather than where the snapshot cloned them.
    let now = Instant::now();
    Advertisement {
        labels: cfg.labels.iter().chain(generated).cloned().collect(),
        profiles: cfg
            .profiles
            .iter()
            .map(|(n, p)| ProfileAd {
                name: n.clone(),
                classes: p.classes.clone(),
                placements: p.placements.clone(),
                network: p.network.clone(),
                limits: p.executor.limits.clone(),
                tokens: if p.placements.iter().any(|x| x == "background") {
                    p.classes
                        .iter()
                        .flat_map(|c| p.placements.iter().map(move |pl| format!("{c}:{pl}")))
                        .collect()
                } else {
                    vec![]
                },
                // Every profile stays advertised, cold included, so
                // submit queues work this worker is configured for
                // instead of calling it unfittable; claiming is what
                // skips a cold one. `can_claim` doesn't move either,
                // or a cold-only worker would stop polling and never
                // report the probe that warmed it. Readiness asks the
                // same judge admission does, expiry included, rather
                // than matching on an `Ok` of any age.
                image_ready: image_refusal(n, p, images, now).is_none(),
                holds: p.holds.clone(),
                manifest: manifests.get(n).cloned(),
            })
            .collect(),
        allowed_submitters: cfg.allowed_submitters.clone(),
        submitter_limits: cfg.submitter_limits.clone(),
        slots: cfg.slots,
        cpus: total_milli.div_ceil(1000),
        memory_bytes: total_memory,
        disk_bytes: cfg.disk_bytes,
        free_cpus: free_milli / 1000,
        free_memory_bytes: free_memory.min(total_memory),
        free_disk_bytes: cfg.disk_bytes.saturating_sub(raw.disk),
        running: raw.primary_slots,
        vetoed,
        pause_note: pause_note(cfg.veto_file.as_deref()),
        can_claim: !vetoed
            && !running.iter().any(|j| j.res.exclusive)
            && ((!frozen && raw.primary_slots < cfg.slots)
                || soak.as_ref().is_some_and(|s| s.running < s.concurrency)),
        cpu_millicores: total_milli,
        free_cpu_millicores: free_milli.min(total_milli),
        governor,
        data_tier: cfg.data_tier.clone(),
        soak,
        gpu_memory_bytes,
        free_gpu_memory_bytes,
        budget_percent,
        budget_reason,
        mode_offer,
        gpu_tflops: cfg.gpu_tflops,
        gpu_model: cfg
            .gpu_model
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| truncate_str(&clean_text(s), 128)),
        net_zone: cfg.net_zone.clone(),
        cas_peer_url: if cfg.cas_peer_bind.is_some() {
            cfg.cas_peer_url.clone()
        } else {
            None
        },
        cuda_probe_status: if cfg.cuda_probe.as_ref().is_some_and(|p| p.enabled) {
            Some(cuda_status.unwrap_or("pending").to_string())
        } else {
            None
        },
        oci_runner: cfg.oci_runner.as_ref().map(oci_runner_ad),
        cached_oci_digests: vec![],
        self_report: None,
        utilization: None,
        image: None,
    }
}

/// Open this worker's local content-addressed artifact store (`<state_dir>/cas`).
pub fn cas_store(cfg: &WorkerConfig) -> Result<crate::cas_resolver::LocalCasStore, String> {
    crate::cas_resolver::LocalCasStore::new(cfg.state_dir.join("cas"))
}

/// Live pre-exec CAS input staging inside `execute()`:
/// executes the full 3-tier locality ladder fail-closed on SHA-256:
///   Tier 0 `LocalCas` -> Tier 1 `SameZonePeer` (HMAC HTTP) -> Tier 2 `PresignedRemote`
///   -> Server CAS (`"get-blob"`) fallback,
/// committing verified bytes atomically under `<state_dir>/cas/blobs/sha256/<ab>/<64hex>`
/// and returning `(podman_ro_mounts, attempt_cas_manifest_path)`.
#[allow(clippy::type_complexity)]
fn stage_job_cas_inputs(
    ctx: &Ctx,
    job: &Job,
    generation: u64,
    attempt: &Path,
) -> Result<(Vec<(PathBuf, String)>, Option<PathBuf>), String> {
    use crate::cas_resolver::{resolve_artifact, PeerLease, PresignedFallback, ResolutionTier};
    if job.resolved_artifact_inputs.is_empty() {
        return Ok((Vec::new(), None));
    }
    let store = cas_store(&ctx.cfg)?;
    let consumer_zone = ctx.cfg.net_zone.as_deref().unwrap_or("");
    let now_secs = now_ms() / 1000;
    let mut mounts: Vec<(PathBuf, String)> = Vec::with_capacity(job.resolved_artifact_inputs.len());
    let mut manifest_rows: Vec<serde_json::Value> =
        Vec::with_capacity(job.resolved_artifact_inputs.len());

    for art in &job.resolved_artifact_inputs {
        let mut peers: Vec<PeerLease> = Vec::new();
        if let (Some(wid), Some(pzone), Some(purl), Some(ptok)) = (
            art.peer_worker_id.as_deref(),
            art.peer_net_zone.as_deref(),
            art.peer_url.as_deref(),
            art.peer_token.as_deref(),
        ) {
            if !consumer_zone.is_empty() && pzone == consumer_zone {
                peers.push(PeerLease {
                    worker_id: wid.to_string(),
                    net_zone: pzone.to_string(),
                    peer_base_url: purl.to_string(),
                    bearer_token: ptok.to_string(),
                    expires_unix_secs: art
                        .peer_token_expires_unix_secs
                        .unwrap_or_else(|| now_secs.saturating_add(300)),
                });
            }
        }
        let presigned = art.presigned_url.as_ref().map(|u| PresignedFallback {
            url: u.clone(),
            expires_unix_secs: now_secs.saturating_add(3600),
        });

        let (cas_path, bytes, tier, resolved_peer) = match resolve_artifact(
            &store,
            &art.sha256,
            consumer_zone,
            &peers,
            presigned.as_ref(),
            now_secs,
        ) {
            Ok(res) => {
                let tier_name = match res.tier {
                    ResolutionTier::LocalCas => "local_cas",
                    ResolutionTier::SameZonePeer => "same_zone_peer",
                    ResolutionTier::PresignedRemote => "presigned_remote",
                };
                (res.path, res.bytes, tier_name, res.peer_worker_id)
            }
            Err(resolve_err) => {
                let (_, blob_bytes) = ctx
                    .call_deadline(
                        "get-blob",
                        json!({
                            "job_id": job.id,
                            "generation": generation,
                            "sha256": art.sha256
                        }),
                        &[],
                        Duration::from_secs(ctx.cfg.setup_timeout_secs),
                    )
                    .map_err(|e| format!("{resolve_err}; server_cas fallback failed: {e}"))?;
                let p = store.put_verified_bytes(&art.sha256, &blob_bytes)?;
                (p, blob_bytes.len() as u64, "server_cas", None)
            }
        };
        mounts.push((cas_path.clone(), art.mount_as.clone()));
        manifest_rows.push(json!({
            "mount_as": art.mount_as,
            "cas_path": cas_path.display().to_string(),
            "sha256": art.sha256,
            "blob_key": art.blob_key,
            "bytes": bytes,
            "tier": tier,
            "peer_worker_id": resolved_peer.as_ref().or(art.peer_worker_id.as_ref()),
            "peer_net_zone": art.peer_net_zone,
        }));
    }
    let manifest_path = attempt.join("cas_inputs.json");
    atomic_write(
        &manifest_path,
        serde_json::to_string_pretty(&manifest_rows)
            .unwrap()
            .as_bytes(),
    )?;
    Ok((mounts, Some(manifest_path)))
}

/// Worker post-exec lifecycle hook: publish every `cas_publish = true` DAG
/// output from `work_dir` into this worker's local CAS (`<state_dir>/cas`).
pub fn post_exec_publish_artifacts(
    cfg: &WorkerConfig,
    work_dir: &Path,
    outputs: &[crate::dag::ArtifactOutput],
) -> Result<Vec<crate::cas_resolver::PublishedArtifact>, String> {
    let store = cas_store(cfg)?;
    crate::cas_resolver::publish_node_artifacts(work_dir, outputs, &store)
}

/// Worker pre-exec lifecycle hook: resolve and SHA-256-verify every DAG
/// `ArtifactInput` across Tier 0 (`LocalCas`) -> Tier 1 (`SameZonePeer`) ->
/// Tier 2 (`PresignedRemote`) and return read-only bind-mount descriptors.
pub fn pre_exec_stage_artifacts(
    cfg: &WorkerConfig,
    inputs: &[crate::dag::ArtifactInput],
    resolved_handles: &BTreeMap<(String, String), crate::dag::ArtifactBlobHandle>,
    peers_by_digest: &BTreeMap<String, Vec<crate::cas_resolver::PeerLease>>,
    presigned_by_digest: &BTreeMap<String, crate::cas_resolver::PresignedFallback>,
    now_unix_secs: u64,
) -> Result<Vec<crate::cas_resolver::StagedArtifactMount>, String> {
    let store = cas_store(cfg)?;
    let zone = cfg.net_zone.as_deref().unwrap_or("");
    crate::cas_resolver::stage_node_artifacts(
        inputs,
        resolved_handles,
        &store,
        zone,
        peers_by_digest,
        presigned_by_digest,
        now_unix_secs,
    )
}

/// Git with no operator environment or config (a submitted `.gitattributes`
/// cannot name a locally configured filter, inherited `GIT_*` cannot
/// redirect it), bounded by the setup deadline. Auto-maintenance is off:
/// a background gc outliving a fetch would write a retained checkout's
/// `.git` while a job has it mounted, outside every bound here.
pub(crate) fn git(args: &[&str], deadline: Instant) -> Result<String, String> {
    if Instant::now() >= deadline {
        return Err("setup-timeout: past setup bound".into());
    }
    let mut cmd = Command::new("git");
    cmd.args([
        "-c",
        "core.hooksPath=/dev/null",
        "-c",
        "core.attributesFile=/dev/null",
        "-c",
        "core.fsmonitor=false",
        "-c",
        "gc.auto=0",
        "-c",
        "maintenance.auto=false",
    ])
    .args(args)
    .env_clear()
    .env(
        "PATH",
        std::env::var_os("PATH").unwrap_or_else(|| "/usr/bin:/bin".into()),
    )
    .env("HOME", "/nonexistent-farmd")
    .env("GIT_CONFIG_NOSYSTEM", "1")
    .env("GIT_CONFIG_GLOBAL", "/dev/null")
    .env("GIT_CONFIG_SYSTEM", "/dev/null")
    .env("GIT_TERMINAL_PROMPT", "0")
    .stdin(Stdio::null())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped())
    .process_group(0);
    unsafe {
        cmd.pre_exec(|| {
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
            Ok(())
        });
    }
    if let Some(t) = std::env::var_os("TMPDIR") {
        cmd.env("TMPDIR", t);
    }
    let mut child = cmd.spawn().map_err(|e| format!("git {args:?}: {e}"))?;
    let pipes = [
        child
            .stdout
            .take()
            .map(|p| Box::new(p) as Box<dyn Read + Send>),
        child
            .stderr
            .take()
            .map(|p| Box::new(p) as Box<dyn Read + Send>),
    ];
    // Fallible: a spawn the OS refuses is a setup error the caller
    // reports, never a panic unwinding the attempt.
    let mut readers = Vec::new();
    for p in pipes {
        let spawned = p.and_then(|mut p| {
            std::thread::Builder::new()
                .spawn(move || {
                    let mut b = Vec::new();
                    let mut buf = [0u8; 8192];
                    while let Ok(n) = p.read(&mut buf) {
                        if n == 0 {
                            break;
                        }
                        if b.len() < 1 << 20 {
                            b.extend_from_slice(&buf[..n.min((1 << 20) - b.len())]);
                        }
                    }
                    b
                })
                .ok()
        });
        match spawned {
            Some(r) => readers.push(r),
            None => {
                let pid = child.id() as i32;
                if pid > 1 {
                    unsafe { libc::kill(-pid, libc::SIGKILL) };
                }
                let _ = child.wait();
                return Err(format!("git {args:?}: cannot spawn pipe reader"));
            }
        }
    }
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None)
                if Instant::now() >= deadline
                    || crate::WRAPPER_SIGNALLED.load(std::sync::atomic::Ordering::SeqCst) =>
            {
                let pid = child.id() as i32;
                if pid > 1 {
                    unsafe { libc::kill(-pid, libc::SIGKILL) };
                }
                let _ = child.wait();
                return Err(
                    if crate::WRAPPER_SIGNALLED.load(std::sync::atomic::Ordering::SeqCst) {
                        "cancelled during setup; nothing spawned".into()
                    } else {
                        format!("setup-timeout: git {args:?} past setup bound")
                    },
                );
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(10)),
            Err(e) => return Err(format!("git {args:?}: {e}")),
        }
    };
    let mut out = readers.into_iter().map(|r| r.join().unwrap_or_default());
    let (stdout, stderr) = (
        out.next().unwrap_or_default(),
        out.next().unwrap_or_default(),
    );
    if status.success() {
        Ok(String::from_utf8_lossy(&stdout).trim().to_string())
    } else {
        Err(truncate_str(
            &format!("git {args:?}: {}", String::from_utf8_lossy(&stderr).trim()),
            2048,
        ))
    }
}

/// Setup phase timings for one attempt, always measured (cache on or
/// off) and carried as one bounded suffix in the terminal reason.
/// #3114 made that wire decision: timings broke the wire to v4,
/// because a partitioner now consumes them.
/// `fetch_ms` is the fenced `get-blob` plus any single-flight wait for
/// a concurrent attempt fetching the same bundle; `hash_ms` every
/// SHA-256 pass setup made (a corrupt cache entry's included).
#[derive(Clone)]
struct SetupTimings {
    cache: &'static str, // none | off | hit | miss | bypass
    bundle_bytes: u64,
    fetch_ms: u64,
    hash_ms: u64,
    clone_ms: u64,
    checkout_ms: u64,
    verify_ms: u64,
    run_ms: Option<u64>,
    collect_ms: Option<u64>,
    artifact_bytes: Option<u64>,
}

impl SetupTimings {
    fn new(cache: &'static str) -> SetupTimings {
        SetupTimings {
            cache,
            bundle_bytes: 0,
            fetch_ms: 0,
            hash_ms: 0,
            clone_ms: 0,
            checkout_ms: 0,
            verify_ms: 0,
            run_ms: None,
            collect_ms: None,
            artifact_bytes: None,
        }
    }
    fn typed(&self) -> AttemptTimings {
        AttemptTimings {
            cache: self.cache.into(),
            bundle_bytes: self.bundle_bytes,
            fetch_ms: self.fetch_ms,
            hash_ms: self.hash_ms,
            clone_ms: self.clone_ms,
            checkout_ms: self.checkout_ms,
            verify_ms: self.verify_ms,
            run_ms: self.run_ms,
            collect_ms: self.collect_ms,
            artifact_bytes: self.artifact_bytes,
        }
    }
    fn suffix(&self) -> String {
        format!(
            "setup cache={} bytes={} fetch={}ms hash={}ms clone={}ms checkout={}ms verify={}ms",
            self.cache,
            self.bundle_bytes,
            self.fetch_ms,
            self.hash_ms,
            self.clone_ms,
            self.checkout_ms,
            self.verify_ms
        )
    }
}

/// The git phases of `materialise`, filled as far as it got.
#[derive(Default)]
pub(crate) struct GitTimings {
    pub(crate) clone_ms: u64,
    pub(crate) checkout_ms: u64,
    pub(crate) verify_ms: u64,
}

fn elapsed_ms(at: Instant) -> u64 {
    u64::try_from(at.elapsed().as_millis()).unwrap_or(u64::MAX)
}

/// A terminal reason with its setup suffix, the base truncated first so
/// the report's 4000-byte bound can never cut the timings off.
fn reason_with_setup(reason: &str, setup: &Option<SetupTimings>) -> String {
    match setup {
        Some(t) => format!("{}; {}", truncate_str(reason, 3800), t.suffix()),
        None => reason.to_string(),
    }
}

/// Directory entries one cache scan will look at. Our own publishes
/// keep the cache inside it (evicting for a slot as well as bytes); a
/// directory already past it is foreign damage the cache bypasses
/// rather than walking without bound.
const BUNDLE_CACHE_ENTRIES: usize = 4096;

/// The opt-in pull-worker bundle cache: `state_dir/bundles/<sha256>`,
/// its own subdirectory under the 0700 state root, keyed by content
/// hash alone (no submitter, job, or commit in key or metadata), inert
/// bytes nothing executes or reads as config. Trusted pull worker only:
/// container jobs mount exactly `/work` and `/checkout:ro` and cannot
/// reach it, host profiles are trusted same-uid code that can already
/// read the whole state dir (rehash-on-hit catches corruption and
/// accidents, not an active same-uid payload — verify-then-clone by
/// path is TOCTOU against one), and HTCondor execute nodes and any
/// untrusted-donor tier get no cache. Cached shas are never advertised
/// to the server or scheduler: that would be an existence oracle the
/// server's own-input have/want rule refuses to be. Single-flight and
/// pins are in-process only — two workers sharing one `state_dir`
/// already race retention and custody reap, and atomic rename makes a
/// cross-process duplicate fetch benign.
struct BundleCache {
    dir: PathBuf,
    quota: u64,
    /// Serialises scan/evict/publish and hit pinning, so concurrent
    /// publishers cannot each pass the quota or evict an entry another
    /// attempt is verifying. Fetches and rehashes run outside it.
    gate: Mutex<()>,
    /// One lock per sha being obtained now; entries go with their last
    /// user, so the map is bounded by concurrent attempts.
    flights: Mutex<BTreeMap<String, Arc<Mutex<()>>>>,
    /// Entries an attempt is verifying or cloning from; eviction skips
    /// them and a publish that cannot free enough bypasses instead.
    pins: Mutex<BTreeMap<String, u64>>,
}

/// A pinned cache entry; dropping it (after `materialise`, or in an
/// unwind) makes the entry evictable again.
struct BundlePin {
    cache: Arc<BundleCache>,
    sha: String,
}

impl Drop for BundlePin {
    fn drop(&mut self) {
        let mut pins = lock_recover(&self.cache.pins);
        if let Some(n) = pins.get_mut(&self.sha) {
            *n = n.saturating_sub(1);
            if *n == 0 {
                pins.remove(&self.sha);
            }
        }
    }
}

/// A panic in one attempt (caught at the thread) must not poison the
/// cache for every later one.
fn lock_recover<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Lock against the caller's setup deadline, never unbounded: a
/// follower whose leader outlives its own bound times out by name.
fn lock_deadline<'a, T>(
    m: &'a Mutex<T>,
    deadline: Instant,
    what: &str,
) -> Result<std::sync::MutexGuard<'a, T>, String> {
    loop {
        match m.try_lock() {
            Ok(g) => return Ok(g),
            Err(std::sync::TryLockError::Poisoned(e)) => return Ok(e.into_inner()),
            Err(std::sync::TryLockError::WouldBlock) => {
                let left = deadline
                    .checked_duration_since(Instant::now())
                    .filter(|d| !d.is_zero())
                    .ok_or_else(|| format!("setup-timeout: waiting for {what}"))?;
                std::thread::sleep(left.min(Duration::from_millis(10)));
            }
        }
    }
}

struct CacheEntry {
    sha: String,
    bytes: u64,
    modified: std::time::SystemTime,
}

impl BundleCache {
    fn new(dir: PathBuf, quota: u64) -> BundleCache {
        BundleCache {
            dir,
            quota,
            gate: Mutex::new(()),
            flights: Mutex::new(BTreeMap::new()),
            pins: Mutex::new(BTreeMap::new()),
        }
    }

    /// The cache directory itself, proved each use: a symlink or a
    /// wider mode where `bundles/` should be is never scanned,
    /// evicted from, or published into.
    fn ensure_dir(&self) -> Result<(), String> {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        match std::fs::symlink_metadata(&self.dir) {
            Ok(m) if m.is_dir() && m.permissions().mode() & 0o077 == 0 => Ok(()),
            Ok(_) => Err(format!(
                "bundle-cache-directory: {} is not a private directory",
                self.dir.display()
            )),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                match std::fs::DirBuilder::new().mode(0o700).create(&self.dir) {
                    Ok(()) => Ok(()),
                    // A racing worker made it; judge what stands there.
                    Err(_) => self.ensure_dir_once(),
                }
            }
            Err(e) => Err(format!("bundle cache {}: {e}", self.dir.display())),
        }
    }
    fn ensure_dir_once(&self) -> Result<(), String> {
        use std::os::unix::fs::PermissionsExt;
        match std::fs::symlink_metadata(&self.dir) {
            Ok(m) if m.is_dir() && m.permissions().mode() & 0o077 == 0 => Ok(()),
            _ => Err(format!(
                "bundle-cache-directory: {} is not a private directory",
                self.dir.display()
            )),
        }
    }

    /// Worker start, cache on only: sweep `.tmp-*` crash residue (a
    /// bounded look), then evict down to a quota lowered since the
    /// last run. Damage past the entry bound is named and left for the
    /// operator to purge; attempts bypass it.
    fn startup(&self) -> Result<(), String> {
        self.ensure_dir()?;
        if let Ok(entries) = std::fs::read_dir(&self.dir) {
            for e in entries.flatten().take(BUNDLE_CACHE_ENTRIES * 2) {
                if e.file_name().to_string_lossy().starts_with(".tmp-") {
                    let _ = std::fs::remove_file(e.path());
                }
            }
        }
        let _g = lock_recover(&self.gate);
        if !self.make_room(None, 0) {
            eprintln!(
                "farmd worker: bundle cache {} is past its quota or entry bound and could not evict down; attempts may bypass it",
                self.dir.display()
            );
        }
        Ok(())
    }

    /// The counted entries (a `sha256_id` regular file, no link
    /// followed) and the whole directory's entry count, or `None`
    /// past the bound or unreadable. Plain byte arithmetic is right
    /// here: farmd's own exact regular files, no shared layers.
    fn scan(&self) -> Option<(Vec<CacheEntry>, usize)> {
        let mut counted = Vec::new();
        let mut total = 0usize;
        for e in std::fs::read_dir(&self.dir).ok()? {
            total += 1;
            if total > BUNDLE_CACHE_ENTRIES {
                return None;
            }
            let Ok(e) = e else { continue };
            let name = e.file_name().to_string_lossy().into_owned();
            if !sha256_id(&name) {
                continue; // foreign bytes: not counted, never evicted
            }
            if let Ok(m) = std::fs::symlink_metadata(e.path()) {
                if m.is_file() {
                    counted.push(CacheEntry {
                        sha: name,
                        bytes: m.len(),
                        modified: m.modified().unwrap_or(std::time::UNIX_EPOCH),
                    });
                }
            }
        }
        Some((counted, total))
    }

    /// Under the gate: evict unpinned entries oldest first — (mtime,
    /// sha), mtime resolution being what it is — until `new_bytes`
    /// for `target` fits the quota and the entry bound, temp
    /// included. False when pins, damage, or a refusal leave no room.
    /// No hysteresis, no timer: evict-on-publish (and at start) only.
    fn make_room(&self, target: Option<&str>, new_bytes: u64) -> bool {
        let Some((entries, mut count)) = self.scan() else {
            return false;
        };
        let pins = lock_recover(&self.pins);
        let mut total: u64 = entries
            .iter()
            .filter(|e| Some(e.sha.as_str()) != target)
            .fold(0u64, |n, e| n.saturating_add(e.bytes));
        // A publish transiently holds its temp beside the entries
        // counted here (its target was cleared first).
        let adds = usize::from(target.is_some());
        let mut order: Vec<&CacheEntry> = entries
            .iter()
            .filter(|e| Some(e.sha.as_str()) != target && !pins.contains_key(&e.sha))
            .collect();
        order.sort_by(|a, b| (a.modified, &a.sha).cmp(&(b.modified, &b.sha)));
        for e in order {
            if total.saturating_add(new_bytes) <= self.quota && count + adds <= BUNDLE_CACHE_ENTRIES
            {
                break;
            }
            if std::fs::remove_file(self.dir.join(&e.sha)).is_ok() {
                total = total.saturating_sub(e.bytes);
                count -= 1;
            }
        }
        total.saturating_add(new_bytes) <= self.quota && count + adds <= BUNDLE_CACHE_ENTRIES
    }

    fn pin(self: &Arc<Self>, sha: &str) -> BundlePin {
        *lock_recover(&self.pins).entry(sha.to_string()).or_insert(0) += 1;
        BundlePin {
            cache: self.clone(),
            sha: sha.to_string(),
        }
    }

    /// A proved hit, pinned, or `None` for anything else. A symlink,
    /// directory, oversize, unreadable, or hash-mismatched entry is
    /// unlinked where it can be and treated as a miss — a rotten cache
    /// never fails a job the server can still serve; the fetched bytes
    /// keep the hard `bundle-hash-mismatch`. Every hit is
    /// stream-rehashed whole (64 KiB chunks, deadline-checked, no
    /// `Vec`), pinned before the rehash so eviction cannot take it
    /// mid-proof, and touched as the LRU clock.
    fn hit(
        self: &Arc<Self>,
        sha: &str,
        deadline: Instant,
        t: &mut SetupTimings,
    ) -> Result<Option<(PathBuf, BundlePin)>, String> {
        use sha2::{Digest, Sha256};
        use std::os::unix::fs::OpenOptionsExt;
        if self.ensure_dir().is_err() {
            return Ok(None);
        }
        let path = self.dir.join(sha);
        let pin = {
            let _g = lock_deadline(&self.gate, deadline, "the bundle cache")?;
            match std::fs::symlink_metadata(&path) {
                Ok(m) if m.is_file() && m.len() <= BLOB_CAP => self.pin(sha),
                Ok(_) => {
                    let _ = std::fs::remove_file(&path).or_else(|_| std::fs::remove_dir(&path));
                    return Ok(None);
                }
                Err(_) => return Ok(None),
            }
        };
        let at = Instant::now();
        let proved = (|| -> Result<Option<u64>, String> {
            let Ok(mut f) = std::fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW)
                .open(&path)
            else {
                return Ok(None);
            };
            if !f.metadata().is_ok_and(|m| m.is_file()) {
                return Ok(None);
            }
            let (mut hasher, mut bytes) = (Sha256::new(), 0u64);
            let mut buf = vec![0u8; 64 * 1024];
            loop {
                if Instant::now() >= deadline {
                    return Err("setup-timeout: rehashing the cached bundle".into());
                }
                match f.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        bytes = bytes.saturating_add(n as u64);
                        if bytes > BLOB_CAP {
                            return Ok(None);
                        }
                        hasher.update(&buf[..n]);
                    }
                    Err(_) => return Ok(None),
                }
            }
            let got: String = hasher
                .finalize()
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect();
            if got != sha {
                return Ok(None);
            }
            let _ = f.set_modified(std::time::SystemTime::now());
            Ok(Some(bytes))
        })();
        t.hash_ms = t.hash_ms.saturating_add(elapsed_ms(at));
        match proved? {
            Some(bytes) => {
                t.bundle_bytes = bytes;
                Ok(Some((path, pin)))
            }
            None => {
                let _ = std::fs::remove_file(&path);
                drop(pin);
                Ok(None)
            }
        }
    }
}

/// Fetch and prove the record's bytes, timed either way. The fetched
/// hash is a hard mismatch, exactly as before the cache existed.
fn fetch_verified(
    sha: &str,
    t: &mut SetupTimings,
    fetch: impl FnOnce() -> Result<Vec<u8>, String>,
) -> Result<Vec<u8>, String> {
    let at = Instant::now();
    let bundle = fetch();
    t.fetch_ms = t.fetch_ms.saturating_add(elapsed_ms(at));
    let bundle = bundle?;
    t.bundle_bytes = bundle.len() as u64;
    let at = Instant::now();
    let got = sha256_hex(&bundle);
    t.hash_ms = t.hash_ms.saturating_add(elapsed_ms(at));
    if got != sha {
        return Err(format!("bundle-hash-mismatch: record {sha}, fetched {got}"));
    }
    Ok(bundle)
}

fn attempt_bundle(attempt: &Path, bytes: &[u8]) -> Result<PathBuf, String> {
    let path = attempt.join("input.bundle");
    std::fs::write(&path, bytes).map_err(|e| e.to_string())?;
    Ok(path)
}

/// The bundle on disk for one attempt, and its cache pin where one
/// stands. Off is today's path byte for byte: fenced fetch, hash
/// check, attempt `input.bundle`, no directory created. On, one
/// leader per sha fetches while followers wait against their own
/// deadline and then re-check; a leader's failure is not inherited,
/// so a follower fetches under its own fenced generation. A hit
/// skips `get-blob`'s fenced-generation check and grants no new
/// authority: `execute` re-renews immediately before spawn, so a
/// stale or cancelled attempt may clone but runs nothing, exactly as
/// a slow fetch behaves. Oversize-over-quota, pins or damage leaving
/// no room, and a refused publish all bypass to the attempt file.
fn obtain_bundle(
    cache: &Arc<BundleCache>,
    sha: &str,
    attempt: &Path,
    deadline: Instant,
    t: &mut SetupTimings,
    fetch: impl FnOnce() -> Result<Vec<u8>, String>,
) -> Result<(PathBuf, Option<BundlePin>), String> {
    if cache.quota == 0 {
        t.cache = "off";
        let bytes = fetch_verified(sha, t, fetch)?;
        return Ok((attempt_bundle(attempt, &bytes)?, None));
    }
    // The record was validated at claim; recheck where it becomes a path.
    if !sha256_id(sha) {
        return Err(format!("corrupt-record: bundle sha256 {sha:?}"));
    }
    t.cache = "miss";
    let flight = lock_recover(&cache.flights)
        .entry(sha.to_string())
        .or_insert_with(|| Arc::new(Mutex::new(())))
        .clone();
    let at = Instant::now();
    let held = lock_deadline(&flight, deadline, "a concurrent bundle fetch");
    t.fetch_ms = t.fetch_ms.saturating_add(elapsed_ms(at));
    let result = held.and_then(|_flight| {
        if let Some((path, pin)) = cache.hit(sha, deadline, t)? {
            t.cache = "hit";
            return Ok((path, Some(pin)));
        }
        let bytes = fetch_verified(sha, t, fetch)?;
        if bytes.len() as u64 > cache.quota || Instant::now() >= deadline {
            // Past the bound the attempt file still lets `materialise`
            // name the timeout; nothing is published late.
            t.cache = "bypass";
            return Ok((attempt_bundle(attempt, &bytes)?, None));
        }
        let published = (|| -> Option<BundlePin> {
            cache.ensure_dir().ok()?;
            let _g = lock_deadline(&cache.gate, deadline, "the bundle cache").ok()?;
            let path = cache.dir.join(sha);
            // Whatever stood there was no proved hit (or a racing
            // worker's copy of these same bytes): clear it first, so
            // the temp beside it cannot spend the quota twice. A
            // directory that will not go bypasses.
            match std::fs::symlink_metadata(&path) {
                Ok(m) if m.is_dir() => {
                    std::fs::remove_dir(&path).ok()?;
                }
                Ok(_) => {
                    std::fs::remove_file(&path).ok()?;
                }
                Err(_) => {}
            }
            if !cache.make_room(Some(sha), bytes.len() as u64) {
                return None;
            }
            atomic_write(&path, &bytes).ok()?;
            Some(cache.pin(sha)) // pinned under the gate, before it opens
        })();
        match published {
            Some(pin) => Ok((cache.dir.join(sha), Some(pin))),
            None => {
                t.cache = "bypass";
                Ok((attempt_bundle(attempt, &bytes)?, None))
            }
        }
    });
    // The flight goes with its last user: a waiter already holds a
    // clone, and a later attempt makes a fresh lock over a settled
    // cache.
    let mut flights = lock_recover(&cache.flights);
    if Arc::strong_count(&flight) <= 2 {
        flights.remove(sha);
    }
    result
}

#[allow(clippy::result_large_err)]
fn prepare(
    ctx: &Ctx,
    job: &Job,
    generation: u64,
    attempt: &Path,
    checkout: &Path,
    deadline: Instant,
) -> Result<SetupTimings, (String, SetupTimings)> {
    let mut t = SetupTimings::new("none");
    if job.spec.input.kind == "none" {
        return match std::fs::create_dir_all(checkout) {
            Ok(()) => Ok(t),
            Err(e) => Err((e.to_string(), t)),
        };
    }
    let sha = job.spec.input.blob_sha256.clone().unwrap_or_default();
    if Instant::now() >= deadline {
        t.cache = if ctx.cfg.bundle_cache_bytes == 0 {
            "off"
        } else {
            "miss"
        };
        return Err(("setup-timeout: before input fetch".into(), t));
    }
    let obtained = obtain_bundle(&ctx.bundles, &sha, attempt, deadline, &mut t, || {
        let left = || deadline.saturating_duration_since(Instant::now());
        until_answered(left(), "input", || {
            ctx.call_deadline(
                "get-blob",
                json!({"job_id": job.id, "sha256": sha, "generation": generation}),
                &[],
                Some(left())
                    .filter(|d| !d.is_zero())
                    .ok_or("setup-timeout: before input fetch")?,
            )
        })
        .map(|(_, bundle)| bundle)
    });
    let (bundle_path, pin) = match obtained {
        Ok(v) => v,
        Err(e) => return Err((e, t)),
    };
    // The pin stands through the clone and goes with this scope,
    // success or failure; no attempt copy stands when cached.
    let made = materialise(job, &bundle_path, checkout, deadline);
    drop(pin);
    match made {
        Ok(g) => {
            (t.clone_ms, t.checkout_ms, t.verify_ms) = (g.clone_ms, g.checkout_ms, g.verify_ms);
            Ok(t)
        }
        Err((e, g)) => {
            (t.clone_ms, t.checkout_ms, t.verify_ms) = (g.clone_ms, g.checkout_ms, g.verify_ms);
            Err((e, t))
        }
    }
}

/// Clone and verify an exact bundle already on disk: HEAD, tree, and
/// cleanliness, shared by the pull worker and the HTCondor wrapper so
/// a transferred bundle is judged exactly as a fetched one. The three
/// git phases are timed as far as they got, failure included, and
/// both callers record them. Same hardened `git()` and the same
/// verification on every attempt, cache hit or miss.
pub(crate) fn materialise(
    job: &Job,
    bundle_path: &Path,
    checkout: &Path,
    deadline: Instant,
) -> Result<GitTimings, (String, GitTimings)> {
    let mut t = GitTimings::default();
    let (b, c) = (
        bundle_path.to_string_lossy().into_owned(),
        checkout.to_string_lossy().into_owned(),
    );
    let at = Instant::now();
    let cloned = git(
        &[
            "-c",
            "protocol.file.allow=always",
            "clone",
            "--no-checkout",
            &b,
            &c,
        ],
        deadline,
    );
    t.clone_ms = elapsed_ms(at);
    if let Err(e) = cloned {
        return Err((e, t));
    }
    let commit = job.spec.input.commit.clone().unwrap_or_default();
    let at = Instant::now();
    let checked = git(&["-C", &c, "checkout", "--detach", &commit], deadline);
    t.checkout_ms = elapsed_ms(at);
    if let Err(e) = checked {
        return Err((e, t));
    }
    let at = Instant::now();
    let verified = (|| -> Result<(), String> {
        let head = git(&["-C", &c, "rev-parse", "HEAD"], deadline)?;
        let tree = git(&["-C", &c, "rev-parse", "HEAD^{tree}"], deadline)?;
        let dirty = git(&["-C", &c, "status", "--porcelain"], deadline)?;
        if head != commit || Some(&tree) != job.spec.input.tree.as_ref() || !dirty.is_empty() {
            return Err(format!(
                "checkout-verification: HEAD {head} want {commit}, tree {tree} want {:?}, dirty {dirty:?}",
                job.spec.input.tree
            ));
        }
        Ok(())
    })();
    t.verify_ms = elapsed_ms(at);
    match verified {
        Ok(()) => Ok(t),
        Err(e) => Err((e, t)),
    }
}

struct LogSync {
    path: PathBuf,
    local: u64,
    server: u64,
    truncated: bool,
}

impl LogSync {
    /// Send the unsynced suffix in bounded chunks, never rereading the log.
    fn push(
        &mut self,
        ctx: &Ctx,
        job: &Job,
        generation: u64,
        budget: Duration,
    ) -> Result<(), String> {
        let until = Instant::now() + budget;
        let Ok(mut f) = std::fs::File::open(&self.path) else {
            return Ok(());
        };
        let len = f.metadata().map(|m| m.len()).unwrap_or(0);
        while !self.truncated && self.local < len {
            let n = (len - self.local).min(256 * 1024);
            let mut chunk = vec![0u8; n as usize];
            f.seek(SeekFrom::Start(self.local))
                .and_then(|_| f.read_exact(&mut chunk))
                .map_err(|e| e.to_string())?;
            let (body, _) = ctx.call_deadline(
                "append-log",
                json!({"job_id": job.id, "generation": generation, "offset": self.server}),
                &chunk,
                until
                    .checked_duration_since(Instant::now())
                    .filter(|d| !d.is_zero())
                    .ok_or("append-log past its budget")?,
            )?;
            self.local += n;
            self.server = body["log_bytes"].as_u64().unwrap_or(self.server);
            self.truncated = body["truncated"].as_bool().unwrap_or(false);
        }
        Ok(())
    }
}

/// Lease renewal for the whole attempt — setup, run, and collection — at
/// an interval the granted lease can actually survive. The gate serialises
/// renewals against the final report, so no renewal lands after it.
struct Lease {
    job_id: String,
    generation: u64,
    stop: AtomicBool,
    cancelled: AtomicBool,
    reclaimed: AtomicBool,
    pause_requeue_supported: AtomicBool,
    stale: AtomicBool,
    phase: Mutex<String>,
    gate: Mutex<()>,
    confirmed_until: Mutex<Instant>,
    interval: Duration,
    lease_ms: u64,
}

/// The attempt's sole hold on its lease: dropping it — normally, by an
/// early return, or while a panic unwinds `execute` — stops renewal, so
/// the slot `catch_unwind` frees is never paired with a lease renewed
/// forever by a thread nothing can reach. The renewal thread's own
/// `Arc<Lease>` is why this cannot be `Drop for Lease`.
struct LeaseGuard(Arc<Lease>);

impl std::ops::Deref for LeaseGuard {
    type Target = Lease;
    fn deref(&self) -> &Lease {
        &self.0
    }
}

impl Drop for LeaseGuard {
    fn drop(&mut self) {
        self.0.stop_renewal();
    }
}

impl LeaseGuard {
    fn new(job_id: String, grant: Grant, renew_ms: u64) -> LeaseGuard {
        LeaseGuard(Arc::new(Lease {
            job_id,
            generation: grant.generation,
            stop: AtomicBool::new(false),
            cancelled: AtomicBool::new(false),
            reclaimed: AtomicBool::new(false),
            pause_requeue_supported: AtomicBool::new(false),
            stale: AtomicBool::new(false),
            phase: Mutex::new("setup".into()),
            gate: Mutex::new(()),
            confirmed_until: Mutex::new(Instant::now() + Duration::from_millis(grant.lease_ms)),
            interval: Duration::from_millis(renew_ms.min((grant.lease_ms / 3).max(10)).max(10)),
            lease_ms: grant.lease_ms,
        }))
    }

    fn start_renewal(&self, ctx: Ctx) -> Result<(), String> {
        self.spawn_renewal(move |lease| match lease.renew_locked(&ctx) {
            Ok(_) => true,
            Err(err) => {
                if !lease.stale.load(Ordering::SeqCst) {
                    eprintln!("farmd worker: renew {}: {err}", lease.job_id);
                }
                false
            }
        })
    }

    /// Start immediately to account for time between claim and dispatch.
    /// A short retry after a failed request leaves time in the same lease.
    /// Holding the gate across a request prevents renewal after guard drop.
    fn spawn_renewal(&self, renew: impl Fn(&Lease) -> bool + Send + 'static) -> Result<(), String> {
        let lease = self.0.clone();
        std::thread::Builder::new()
            .spawn(move || {
                let mut due = Instant::now();
                let retry = (lease.interval / 4)
                    .clamp(Duration::from_millis(25), Duration::from_millis(500));
                while !lease.stop.load(Ordering::SeqCst) && !lease.stale.load(Ordering::SeqCst) {
                    let now = Instant::now();
                    if now < due {
                        std::thread::sleep((due - now).min(Duration::from_millis(10)));
                        continue;
                    }
                    let _g = lease.gate.lock().unwrap_or_else(|e| e.into_inner());
                    if lease.stop.load(Ordering::SeqCst) || lease.stale.load(Ordering::SeqCst) {
                        break;
                    }
                    due = if renew(&lease) {
                        now + lease.interval
                    } else {
                        Instant::now() + retry
                    };
                }
            })
            .map(|_| ())
            .map_err(|e| format!("cannot spawn lease renewal thread: {e}"))
    }
}

impl Lease {
    /// Stop renewal under the gate: an in-flight renewal finishes first,
    /// and none starts after.
    fn stop_renewal(&self) {
        let _g = self.gate.lock().unwrap_or_else(|e| e.into_inner());
        self.stop.store(true, Ordering::SeqCst);
    }

    /// A lease-sized overall deadline for renewals and reports.
    fn deadline(&self) -> Duration {
        lease_deadline(self.lease_ms)
    }

    /// One renewal, updating cancellation/fencing. Returns cancellation.
    fn renew(&self, ctx: &Ctx) -> Result<bool, String> {
        let _g = self.gate.lock().unwrap_or_else(|e| e.into_inner());
        if self.stop.load(Ordering::SeqCst) {
            return Ok(self.cancelled.load(Ordering::SeqCst));
        }
        self.renew_locked(ctx)
    }

    /// `renew` with the gate already held and stop already checked (the
    /// renewal loop's form).
    fn renew_locked(&self, ctx: &Ctx) -> Result<bool, String> {
        let started = Instant::now();
        let mut until = self.confirmed_until.lock().unwrap();
        let Some(remaining) = until
            .checked_duration_since(started)
            .filter(|d| !d.is_zero())
        else {
            self.stale.store(true, Ordering::SeqCst);
            return Err("lease-window-expired: no confirmed renewal before the deadline".into());
        };
        match ctx.call_deadline(
            "renew",
            json!({"job_id": self.job_id, "generation": self.generation,
                   "progress": self.phase.lock().unwrap().clone()}),
            &[],
            remaining.min(Duration::from_millis(
                (self.lease_ms / 3).clamp(100, 10_000),
            )),
        ) {
            Ok((body, _)) => {
                *until = started + Duration::from_millis(self.lease_ms);
                let c = body["cancel_requested"].as_bool() == Some(true);
                self.cancelled.store(c, Ordering::SeqCst);
                self.pause_requeue_supported.store(
                    body["owner_pause_requeue"].as_bool() == Some(true),
                    Ordering::SeqCst,
                );
                self.reclaimed.store(
                    body["soak_reclaim_requested"].as_bool() == Some(true),
                    Ordering::SeqCst,
                );
                Ok(c)
            }
            Err(e) => {
                if e.starts_with("stale-generation") || Instant::now() >= *until {
                    self.stale.store(true, Ordering::SeqCst);
                }
                Err(e)
            }
        }
    }
}

struct ReportMetrics {
    peaks: Option<crate::Peaks>,
    timings: Option<AttemptTimings>,
    usage: Option<crate::accounting::Measurements>,
}

impl From<(Option<crate::Peaks>, Option<AttemptTimings>)> for ReportMetrics {
    fn from((peaks, timings): (Option<crate::Peaks>, Option<AttemptTimings>)) -> Self {
        Self {
            peaks,
            timings,
            usage: None,
        }
    }
}

fn report(
    ctx: &Ctx,
    lease: &Lease,
    outcome: &str,
    reason: &str,
    exit: Option<i64>,
    missing: Vec<String>,
    measured: impl Into<ReportMetrics>,
) {
    let ReportMetrics {
        peaks,
        timings,
        usage,
    } = measured.into();
    // Transient failures retry with the lease renewed between attempts,
    // so one dropped response does not become a duplicate execution.
    // The gate still serialises each attempt against renewal.
    let mut body = json!({"job_id": lease.job_id, "generation": lease.generation,
                         "outcome": outcome,
                         "reason": truncate_str(&clean_text(reason), 4000),
                         "exit_code": exit, "missing_outputs": missing});
    if let Some(peaks) = peaks {
        body["peaks"] = json!(peaks);
    }
    if let Some(timings) = timings {
        body["timings"] = json!(timings);
    }
    let mut verb = "report";
    if let Some(usage) = usage {
        body["measurements"] = json!(usage);
        verb = "report-usage";
    }
    let until = Instant::now() + Duration::from_millis(lease.lease_ms);
    for attempt in 0u32.. {
        let result = {
            let _g = lease.gate.lock().unwrap_or_else(|e| e.into_inner());
            let result = ctx.call_deadline(verb, body.clone(), &[], lease.deadline());
            if matches!(&result, Err(e) if e == "unknown-verb: report-usage") {
                // A verified legacy server rejected the new verb before
                // touching its record. Repeat using its original shape.
                verb = "report";
                body.as_object_mut().unwrap().remove("measurements");
                ctx.call_deadline(verb, body.clone(), &[], lease.deadline())
            } else {
                result
            }
        };
        match result {
            Ok(_) => break,
            Err(e) if e.starts_with("stale-generation") || e.starts_with("bad-") => {
                eprintln!("farmd worker: report {}: {e}", lease.job_id);
                break;
            }
            Err(e) => {
                eprintln!(
                    "farmd worker: report {} attempt {attempt}: {e}",
                    lease.job_id
                );
                // A refusal gets three more tries, silence until the lease ends.
                if attempt >= 3 && !(unanswered(&e) && Instant::now() < until) {
                    break;
                }
                let _ = lease.renew(ctx);
                std::thread::sleep(Duration::from_millis(100 << attempt.min(6)));
            }
        }
    }
    lease.stop_renewal();
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PayloadGpuUsage {
    requested_vram_bytes: Option<u64>,
    peak_vram_bytes: Option<u64>,
    source: Option<crate::accounting::VramSource>,
    #[serde(default)]
    gpu_oom: bool,
}

fn read_payload_gpu_usage(work: &Path) -> Option<PayloadGpuUsage> {
    use std::os::unix::fs::OpenOptionsExt;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(work.join("farmd-gpu-usage.json"))
        .ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(4097).read_to_end(&mut bytes).ok()?;
    if bytes.len() > 4096 {
        return None;
    }
    let usage: PayloadGpuUsage = serde_json::from_slice(&bytes).ok()?;
    (usage.peak_vram_bytes.is_none_or(|n| n <= 1 << 55)
        && usage.requested_vram_bytes.is_none_or(|n| n <= 1 << 55)
        && usage.peak_vram_bytes.is_some() == usage.source.is_some())
    .then_some(usage)
}

fn collect_gpu_usage(work: &Path, timeout: Duration) -> Option<PayloadGpuUsage> {
    let (tx, rx) = std::sync::mpsc::channel();
    let work = work.to_path_buf();
    // Opening even a nonblocking file can hang inside a FUSE mount.
    // Keep optional GPU telemetry separate from the artifacts already read.
    std::thread::Builder::new()
        .spawn(move || {
            let _ = tx.send(read_payload_gpu_usage(&work));
        })
        .ok()?;
    rx.recv_timeout(timeout).ok().flatten()
}

fn gpu_oom_in_log(path: &Path) -> Option<bool> {
    let mut file = std::fs::File::open(path).ok()?;
    let size = file.metadata().ok()?.len();
    file.seek(SeekFrom::Start(size.saturating_sub(64 * 1024)))
        .ok()?;
    let mut tail = Vec::new();
    file.take(64 * 1024).read_to_end(&mut tail).ok()?;
    Some(String::from_utf8_lossy(&tail).lines().any(|line| {
        let line = line.trim_start();
        [
            "torch.OutOfMemoryError: CUDA out of memory",
            "torch.cuda.OutOfMemoryError: CUDA out of memory",
            "CUDA error: out of memory",
            "CUDA_ERROR_OUT_OF_MEMORY",
        ]
        .iter()
        .any(|marker| line.starts_with(marker))
    }))
}

/// Notices a job that holds its reservation and does nothing, such as one
/// asleep on a lock.
#[cfg(any(test, target_os = "linux"))]
#[derive(Default)]
struct IdleWatch {
    mark: Option<(Instant, u64)>,
}

#[cfg(any(test, target_os = "linux"))]
impl IdleWatch {
    /// Less processor time than this since the mark is not work: a sleeping
    /// program's timers use some too.
    const WORK_USEC: u64 = 2_000_000;
    const AFTER: Duration = Duration::from_secs(600);

    /// For how long the job has done nothing, once that is ten minutes.
    fn observe(&mut self, now: Instant, cpu_usec: u64) -> Option<Duration> {
        let (since, then) = *self.mark.get_or_insert((now, cpu_usec));
        if cpu_usec < then || cpu_usec - then >= Self::WORK_USEC {
            self.mark = Some((now, cpu_usec));
            return None;
        }
        let idle = now.duration_since(since);
        (idle >= Self::AFTER).then_some(idle)
    }
}

/// The progress note of a job that runs, or only seems to.
#[cfg(any(test, target_os = "linux"))]
fn running_note(idle: Option<Duration>) -> String {
    idle.map_or_else(
        || "running".into(),
        |d| format!("{}{} min", crate::shared::IDLE_NOTE, d.as_secs() / 60),
    )
}

#[derive(Default)]
struct CpuPeak {
    last: Option<(Instant, u64)>,
    millicores: Option<u64>,
}

impl CpuPeak {
    fn observe(&mut self, root: &Path) {
        let now = Instant::now();
        if self
            .last
            .is_some_and(|(then, _)| now.duration_since(then) < Duration::from_millis(500))
        {
            return;
        }
        let Some(cpu) = crate::governor::read_peaks(root).and_then(|p| p.cpu_usec) else {
            return;
        };
        if let Some((then, delta)) = self
            .last
            .and_then(|(then, previous)| cpu.checked_sub(previous).map(|delta| (then, delta)))
        {
            let rate = (u128::from(delta) * 1000 / now.duration_since(then).as_micros())
                .min(1 << 30) as u64;
            self.millicores = Some(self.millicores.unwrap_or(0).max(rate));
        }
        self.last = Some((now, cpu));
    }
}

/// The child's stdout/stderr pipe, drained into the local log up to the
/// server cap plus one byte (so truncation is provable), the rest discarded
/// as it arrives: the log fills neither disk nor a blocked pipe.
pub(crate) fn capped_log(
    path: &Path,
    cap: u64,
) -> Result<(std::fs::File, Arc<AtomicBool>, std::thread::JoinHandle<()>), String> {
    use std::os::unix::io::FromRawFd;
    let mut fds = [0i32; 2];
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return Err("pipe for job log".into());
    }
    unsafe { libc::fcntl(fds[0], libc::F_SETFL, libc::O_NONBLOCK) };
    let (read, write) = unsafe {
        (
            std::fs::File::from_raw_fd(fds[0]),
            std::fs::File::from_raw_fd(fds[1]),
        )
    };
    let stop = Arc::new(AtomicBool::new(false));
    let (s, path) = (stop.clone(), path.to_path_buf());
    let drain = std::thread::Builder::new()
        .spawn(move || {
            let Ok(out) = std::fs::File::create(&path) else {
                return;
            };
            drain_capped_log(read, out, cap, &s);
        })
        .map_err(|e| format!("cannot spawn log drain thread: {e}"))?;
    Ok((write, stop, drain))
}

fn drain_capped_log(mut read: impl Read, mut out: impl Write, cap: u64, stop: &AtomicBool) {
    let mut left = cap + 1;
    let mut buf = [0u8; 8192];
    let mut stop_since: Option<Instant> = None;
    loop {
        // Observe shutdown before reading. An empty read that started
        // before shutdown may predate the payload's final write.
        let stopped = stop.load(Ordering::SeqCst);
        if stopped {
            let since = *stop_since.get_or_insert_with(Instant::now);
            if since.elapsed() > Duration::from_millis(500) {
                break;
            }
        }
        match read.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                let keep = (n as u64).min(left) as usize;
                let _ = out.write_all(&buf[..keep]);
                left -= keep as u64;
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                if stopped {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(_) => break,
        }
    }
    let _ = out.flush();
}

/// Stop a job's group, proven its own at spawn: grace, then kill. Never
/// any other group. `setsid` descendants are outside it by design.
pub(crate) fn stop_group(child: &mut Child, pid: i32) -> (bool, String) {
    unsafe { libc::kill(-pid, libc::SIGTERM) };
    let deadline = Instant::now() + Duration::from_millis(500);
    while Instant::now() < deadline && unsafe { libc::kill(-pid, 0) } == 0 {
        let _ = child.try_wait();
        std::thread::sleep(Duration::from_millis(10));
    }
    unsafe { libc::kill(-pid, libc::SIGKILL) };
    let _ = child.wait();
    let esrch = || {
        (unsafe { libc::kill(-pid, 0) } == -1)
            && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
    };
    let deadline = Instant::now() + Duration::from_millis(500);
    while Instant::now() < deadline && !esrch() {
        std::thread::sleep(Duration::from_millis(10));
    }
    let gone = esrch();
    (
        gone,
        format!("signalled own process group {pid} SIGTERM then SIGKILL; group gone: {gone}"),
    )
}

/// Both custodies, in order: the container record is removed only
/// once the cgroup payload is proven empty (a record discarded over
/// a populated cgroup would leave a successor nothing to reap by),
/// and custody is proven only where both sides are.
pub(crate) fn container_after_cgroup(
    gone: bool,
    text: String,
    finish: impl FnOnce() -> executor::Custody,
) -> executor::Custody {
    if !gone {
        return executor::Custody {
            proven: false,
            text: format!(
                "{text}; container-custody-unproven: cgroup payload not proven empty, container records retained"
            ),
        };
    }
    let c = finish();
    executor::Custody {
        proven: c.proven,
        text: format!("{text}; {}", c.text),
    }
}

/// Stop an attempt by its custody: cgroup then any recorded
/// container, a recorded container, or the proven group.
pub(crate) fn stop_attempt(
    c: &Option<executor::Container>,
    cg: &Option<governor::JobCgroup>,
    child: &mut Child,
    pid: i32,
) -> executor::Custody {
    if let Some(cg) = cg {
        // The proven process group first, then the cgroup. The child
        // starts in the supervisor and the trampoline moves it into
        // the leaf (entering in pre_exec would freeze a desktop spawn
        // before exec and hang the spawner), so an early cancel can
        // find an empty leaf. Group-first closes every order: a child
        // still in its group takes the SIGKILL wherever it then moves,
        // and one that already left the group is the exec'd payload,
        // in the leaf for `cgroup.kill`. The wait is bounded, so an
        // unkillable task is unproven custody, not a held thread.
        if pid > 1 {
            unsafe { libc::kill(-pid, libc::SIGKILL) };
        }
        let (gone, text) = cg.kill();
        let deadline = Instant::now() + Duration::from_secs(5);
        let exited = loop {
            match child.try_wait() {
                Ok(Some(_)) => break true,
                _ if Instant::now() >= deadline => break false,
                _ => std::thread::sleep(Duration::from_millis(10)),
            }
        };
        let text = format!("group {pid} SIGKILL then {text}; leader exited: {exited}");
        // Governed container cancel is this SIGKILL, no graceful
        // `podman stop` (as host), then the recorded removal: the
        // freeze/kill/thaw above emptied runtime and payload, and
        // removal keys on the cidfile ID or the recorded name where
        // a frozen trampoline never created anything.
        return match c {
            Some(c) => container_after_cgroup(gone && exited, text, || c.finish()),
            None => executor::Custody {
                proven: gone && exited,
                text,
            },
        };
    }
    match c {
        Some(c) => c.stop(child, pid),
        None => {
            let (proven, text) = stop_group(child, pid);
            executor::Custody { proven, text }
        }
    }
}

pub(crate) struct Collected {
    pub(crate) got: Vec<(String, Vec<u8>)>,
    pub(crate) missing: Vec<String>,
    pub(crate) notes: Vec<String>,
}
/// Read declared outputs out of the work directory, under one bound
/// for the whole walk: a hung FUSE daemon can block canonicalize,
/// metadata, or read forever, so the walk runs on its own thread and
/// a timeout leaves that thread to the disk guard's lazy detach
/// rather than holding the attempt (and its slot) with it. Uploads
/// stay on the caller, each under its wire deadline.
pub(crate) fn collect_outputs(
    work: &Path,
    outputs: &[String],
    cap: u64,
    bound: Duration,
) -> Result<Collected, String> {
    let (tx, rx) = std::sync::mpsc::channel();
    let (work, outputs) = (work.to_path_buf(), outputs.to_vec());
    std::thread::spawn(move || {
        let (mut got, mut missing, mut notes) = (Vec::new(), Vec::new(), Vec::new());
        let mut left = cap;
        let work_real = std::fs::canonicalize(&work).unwrap_or_else(|_| work.clone());
        for out in &outputs {
            let path = work.join(out);
            // No-follow and contained: a symlinked output (or parent) cannot
            // exfiltrate a token file or read /dev/zero.
            if !std::fs::canonicalize(&path).is_ok_and(|p| p.starts_with(&work_real)) {
                missing.push(out.clone());
                continue;
            }
            // Metadata before reading: an artifact over what remains of the
            // cap never enters RAM, and the read itself is capped too.
            match std::fs::symlink_metadata(&path) {
                Ok(m) if m.is_file() && m.len() <= left => {
                    let mut bytes = Vec::new();
                    let read = std::fs::File::open(&path)
                        .and_then(|f| f.take(left + 1).read_to_end(&mut bytes));
                    if read.is_err() || bytes.len() as u64 > left {
                        missing.push(out.clone());
                        notes.push(format!("artifact-cap: {out} grew past {left} bytes left"));
                        continue;
                    }
                    left -= bytes.len() as u64;
                    got.push((out.clone(), bytes));
                }
                Ok(m) if m.is_file() => {
                    missing.push(out.clone());
                    notes.push(format!(
                        "artifact-cap: {out} is {} bytes, {left} left",
                        m.len()
                    ));
                }
                _ => missing.push(out.clone()),
            }
        }
        let _ = tx.send(Collected {
            got,
            missing,
            notes,
        });
    });
    // Polled against the signal flag, as setup git already is: a
    // TERM a millisecond after the caller's check shouldn't spend
    // the whole bound in one receive nobody can wake.
    let deadline = Instant::now() + bound;
    loop {
        match rx.recv_timeout(Duration::from_millis(50)) {
            Ok(c) => return Ok(c),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout)
                if crate::WRAPPER_SIGNALLED.load(std::sync::atomic::Ordering::SeqCst) =>
            {
                return Err("cancelled during collection".into())
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) if Instant::now() < deadline => {}
            Err(_) => {
                return Err(format!(
                    "artifact-collection-timeout: outputs unread within {}s (hung storage?)",
                    bound.as_secs()
                ))
            }
        }
    }
}

#[cfg(target_os = "linux")]
fn requires_delegated_pause_cgroup(
    has_presence_files: bool,
    has_job_cg: bool,
    has_pause_scope: bool,
    has_gpu_duty: bool,
    has_container: bool,
) -> bool {
    has_presence_files && !has_job_cg && !has_pause_scope && !has_gpu_duty && !has_container
}

#[cfg(target_os = "linux")]
fn container_needs_owner_pause_requeue(
    has_container: bool,
    has_job_cg: bool,
    has_pause_scope: bool,
    has_gpu_duty: bool,
    pause_now: bool,
) -> bool {
    has_container && !has_job_cg && !has_pause_scope && !has_gpu_duty && pause_now
}

/// Resolve the current `farmd` executable path for `__exec` trampolines,
/// recovering cleanly on Linux when an in-place atomic binary upgrade leaves
/// `/proc/self/exe` suffixed with `" (deleted)"`.
fn resolve_live_exe(exe: PathBuf) -> PathBuf {
    #[cfg(target_os = "linux")]
    if let Some(s) = exe.to_str().and_then(|s| s.strip_suffix(" (deleted)")) {
        let live = PathBuf::from(s);
        if live.is_file() {
            return live;
        }
    }
    exe
}

fn current_exe_path() -> std::io::Result<PathBuf> {
    std::env::current_exe().map(resolve_live_exe)
}

#[cfg(target_os = "linux")]
fn set_owner_pause(
    scope: &mut Option<crate::policy::ScopedGpuDuty>,
    governed: Option<&governor::JobCgroup>,
    freeze: bool,
) -> std::io::Result<()> {
    if let Some(scope) = scope {
        scope.set_frozen(freeze)?;
        if freeze {
            if let Err(err) = scope.prove_frozen() {
                let _ = scope.set_frozen(false);
                return Err(err);
            }
        }
        return Ok(());
    }
    if let Some(cgroup) = governed {
        return cgroup
            .set_owner_pause(freeze)
            .map_err(std::io::Error::other);
    }
    if freeze {
        return Err(std::io::Error::other("job has no owned cgroup"));
    }
    Ok(())
}

fn format_terminal_reason(
    outcome: &str,
    reason: String,
    named: impl FnOnce(&str) -> String,
) -> String {
    if outcome == "evicted" {
        if let Some(detail) = reason.strip_prefix(crate::accounting::OWNER_PAUSE_REQUEUED) {
            return format!(
                "{} {}",
                crate::accounting::OWNER_PAUSE_REQUEUED,
                named(detail.trim_start())
            );
        }
    }
    named(&reason)
}

fn execute(
    ctx: &Ctx,
    job: &Job,
    grant: Grant,
    profile: &Profile,
    cpus: &Option<Vec<u32>>,
    unproven: &AtomicBool,
) {
    let generation = grant.generation;
    // Every terminal reason this attempt can report names a
    // wall-timeout-only policy in front of it, setup failures and a
    // cancellation before spawn included: the profile was chosen
    // before any of them, and a reason that dropped the policy would
    // read exactly like a cgroup-limited attempt's.
    let named = |r: &str| profile.executor.named_reason(job.spec.timeout_secs, r);
    // The cache again, before a lease thread, a directory, or a
    // bundle: admission may already be seconds old, and this thread
    // can sit unscheduled while a peer's preflight corrects the
    // image or a background round turns it cold. Refusing here is
    // admission's own refusal, in the probe's words and without
    // the policy naming a terminal reason carries, since nothing
    // ran and the job goes back to the queue. `unproven` is still
    // false, so the wrapper that spawned this thread removes the
    // accounting and releases the governor declaration as it does
    // for any finished attempt.
    if let Some(e) = fresh_image_refusal(&ctx.images, &job.spec.profile, profile) {
        return report_refusal(ctx, job, grant, &e);
    }
    let lease = LeaseGuard::new(job.id.clone(), grant, ctx.cfg.renew_ms);
    if let Err(e) = lease.start_renewal(ctx.clone()) {
        return report(
            ctx,
            &lease,
            "could_not_run",
            &named(&e),
            None,
            vec![],
            (None, None),
        );
    }
    let attempt = ctx
        .cfg
        .state_dir
        .join("attempts")
        .join(format!("{}-g{generation}", job.id));
    let (work, checkout) = (attempt.join("work"), attempt.join("checkout"));
    let _ = std::fs::remove_dir_all(&attempt);
    let log_path = attempt.join("job.log");
    let mut log = LogSync {
        path: log_path.clone(),
        local: 0,
        server: 0,
        truncated: false,
    };
    if std::fs::create_dir_all(&work).is_err() {
        return report(
            ctx,
            &lease,
            "could_not_run",
            &named("cannot create attempt directory"),
            None,
            vec![],
            (None, None),
        );
    }
    // Filled by `prepare`, success or failure; every terminal reason
    // after it carries the bounded setup suffix.
    let setup: std::cell::RefCell<Option<SetupTimings>> = std::cell::RefCell::new(None);
    let fail_setup = |log: &mut LogSync, e: String| {
        let e = named(&reason_with_setup(&e, &setup.borrow()));
        let _ = std::fs::write(
            &log.path,
            format!("[farmd could-not-run] {}\n", truncate_str(&e, 4000)),
        );
        let _ = log.push(ctx, job, generation, Duration::from_secs(30));
        report(
            ctx,
            &lease,
            "could_not_run",
            &e,
            None,
            vec![],
            (None, setup.borrow().as_ref().map(|t| t.typed())),
        );
    };
    // The job cgroup first, then the hard disk size over work before
    // anything writes there: the storage daemon is the job's, and
    // declaration order makes the disk guard unmount before the
    // cgroup guard kills what remains, on every exit path, after
    // artifacts are collected.
    let job_cg = match &ctx.governor {
        Some(g) => match g.create_job(
            &job.id,
            generation,
            &job.spec.resources,
            cpus.as_deref(),
            job.spec.background(),
            &job.spec.class,
        ) {
            Ok(c) => Some(c),
            Err(e) => return fail_setup(&mut log, e),
        },
        None => None,
    };
    let _disk = match (&job_cg, job.spec.resources.disk_bytes) {
        (Some(cg), bytes) => {
            match governor::DiskImage::mount(
                &attempt,
                &work,
                bytes,
                &cg.storage,
                profile.executor.kind != "host",
                ctx.governor
                    .as_ref()
                    .and_then(|g| g.r.fuse2fs_path.as_deref()),
            ) {
                Ok(d) => Some(d),
                Err(e) => return fail_setup(&mut log, e),
            }
        }
        _ => None,
    };
    // Admission (profile, submitter, labels, resources, exclusivity)
    // was decided atomically with the accounting before this thread.
    let deadline = Instant::now() + Duration::from_secs(ctx.cfg.setup_timeout_secs);
    match prepare(ctx, job, generation, &attempt, &checkout, deadline) {
        Ok(t) => *setup.borrow_mut() = Some(t),
        Err((e, t)) => {
            *setup.borrow_mut() = Some(t);
            if lease.stale.load(Ordering::SeqCst) {
                lease.stop_renewal();
                return;
            }
            return fail_setup(&mut log, e);
        }
    }
    let (cas_mounts, cas_manifest_path) = match stage_job_cas_inputs(ctx, job, generation, &attempt)
    {
        Ok(v) => v,
        Err(e) => {
            if lease.stale.load(Ordering::SeqCst) {
                lease.stop_renewal();
                return;
            }
            return fail_setup(&mut log, e);
        }
    };
    let (oci_cache_mounts, _oci_cache_locks) =
        match prepare_oci_cache_mounts(&ctx.cfg, job, &attempt) {
            Ok(v) => v,
            Err(e) => {
                if lease.stale.load(Ordering::SeqCst) {
                    lease.stop_renewal();
                    return;
                }
                return fail_setup(&mut log, e);
            }
        };
    // Fencing and cancellation rechecked immediately before spawn, however
    // long setup took: a stale or cancelled attempt runs nothing.
    // The lease is renewed beside every wait, so its length bounds them.
    let patience = Duration::from_millis(grant.lease_ms);
    match until_answered(patience, "last check before the start", || lease.renew(ctx)) {
        Ok(false) if lease.reclaimed.load(Ordering::SeqCst) => {
            return report(
                ctx,
                &lease,
                "evicted",
                &named(&reason_with_setup(
                    "background-reclaim: higher work needs this box; nothing spawned",
                    &setup.borrow(),
                )),
                None,
                job.spec.outputs.clone(),
                (None, setup.borrow().as_ref().map(|t| t.typed())),
            );
        }
        Ok(false) => {}
        Ok(true) => {
            return report(
                ctx,
                &lease,
                "aborted",
                &named(&reason_with_setup(
                    "cancelled before spawn",
                    &setup.borrow(),
                )),
                None,
                vec![],
                (None, setup.borrow().as_ref().map(|t| t.typed())),
            );
        }
        Err(e) if lease.stale.load(Ordering::SeqCst) => {
            eprintln!("farmd worker: {} {e}", job.id);
            lease.stop_renewal();
            return;
        }
        Err(e) => return fail_setup(&mut log, format!("pre-spawn lease check: {e}")),
    }
    let (log_file, log_stop, drain) = match capped_log(&log_path, grant.log_cap) {
        Ok(v) => v,
        Err(e) => return fail_setup(&mut log, e),
    };
    // Fallible like the spawns above: an exhausted fd table is a
    // reported setup error, not a panic.
    let log_stdout = match log_file.try_clone() {
        Ok(f) => f,
        Err(e) => {
            log_stop.store(true, Ordering::SeqCst);
            let _ = drain.join();
            return fail_setup(&mut log, format!("clone job log pipe: {e}"));
        }
    };
    // Preflight and plan: a broken runtime, absent pinned image, or
    // unenforced limits are could-not-run by name, never a host fallback.
    if profile.executor.kind != "host" {
        unproven.store(true, Ordering::SeqCst);
    }
    let governed = match (&job_cg, profile.executor.kind.as_str()) {
        (Some(cg), kind) if kind != "host" => match current_exe_path() {
            Ok(exe) => Some(executor::GovernedJob {
                leaf: cg.leaf.clone(),
                generation,
                exe,
            }),
            Err(e) => {
                unproven.store(false, Ordering::SeqCst);
                log_stop.store(true, Ordering::SeqCst);
                let _ = drain.join();
                return fail_setup(&mut log, format!("current_exe: {e}"));
            }
        },
        _ => None,
    };
    // Plan through the image's gate, which holds the bounded
    // preflight alone, with the live cache asked again inside it:
    // setup took however long it took, and a job that preflighted
    // ahead of this one may have corrected the image while a bundle
    // was fetching. That job paid the could-not-run, and this one
    // doesn't pay it again (see `plan_through_image_gate`). The
    // shapes in front and the device and identity probes behind
    // run with no gate held, so this attempt's NSS lookup can't
    // stall the slots behind it. The phase turns running as
    // preflight starts for the same reason it did before: a job
    // waiting on another job's preflight is still setting up, and
    // a refusal never ran at all.
    let wide = background_width(&ctx.cfg, job, ctx.governor.is_some());
    let plan = match plan_through_image_gate(
        &ctx.cfg,
        &ctx.images,
        &ctx.image_gates,
        &job.spec.profile,
        profile,
        || {
            executor::plan_check_with_mounts(
                &profile.executor,
                &profile.argv,
                wide.as_ref().unwrap_or(job),
                &executor::AttemptDirs {
                    attempt: &attempt,
                    work: &work,
                    checkout: &checkout,
                },
                &profile.network,
                cpus.as_deref(),
                governed.as_ref(),
                &cas_mounts,
                &oci_cache_mounts,
            )
        },
        |checked| {
            *lease.phase.lock().unwrap() = "running".into();
            executor::plan_preflight(checked)
        },
        executor::plan_with,
    ) {
        GatedPlan::Planned(p) => p,
        GatedPlan::Refused(e) => {
            // Nothing spawned and plan recorded no custody, so this
            // unwinds exactly like a plan failure and then reports
            // the cheaper outcome. The guards do the rest on the way
            // out: the disk image unmounts before the job cgroup
            // goes, `report` stops the renewal thread, and the
            // wrapper removes the accounting and releases the
            // governor declaration once `unproven` is false. No log
            // is pushed and no timings ride along, because the
            // server keeps neither for a refusal; the attempt
            // directory stays for retention to prune, as a
            // could-not-run's does. A cancellation that arrived
            // while this job waited needs no arm of its own, since
            // the server's tombstone turns the refusal into aborted.
            unproven.store(false, Ordering::SeqCst);
            log_stop.store(true, Ordering::SeqCst);
            let _ = drain.join();
            return report(ctx, &lease, "refused", &e, None, vec![], (None, None));
        }
        GatedPlan::Failed(e) => {
            if e.starts_with("device-") {
                // The cached probe just proved stale; the next poll
                // re-probes instead of advertising it for a minute.
                lock_recover(&ctx.devices).0 = None;
            }
            if e.starts_with("identity-") {
                // Ranges removed after admission, or a temp directory
                // ancestor closed since, on the same terms: the next
                // poll re-probes instead of admitting another job into
                // the same could-not-run.
                lock_recover(&ctx.identities).0 = None;
            }
            // An image error was already recorded against this
            // profile and its probe siblings inside the gate, before
            // any job behind this one could recheck. Planning spawns
            // nothing and records custody where it always did, past
            // every probe, so nothing here holds the slot.
            unproven.store(false, Ordering::SeqCst);
            log_stop.store(true, Ordering::SeqCst);
            let _ = drain.join();
            return fail_setup(&mut log, e);
        }
    };
    if lease.cancelled.load(Ordering::SeqCst)
        || lease.reclaimed.load(Ordering::SeqCst)
        || lease.stale.load(Ordering::SeqCst)
    {
        // Cancelled, reclaimed, or fenced while planning: spawn nothing,
        // so the pre-spawn record is proven moot.
        if let Some(c) = &plan.container {
            c.discard_records();
        }
        unproven.store(false, Ordering::SeqCst);
        log_stop.store(true, Ordering::SeqCst);
        let _ = drain.join();
        if lease.stale.load(Ordering::SeqCst) {
            lease.stop_renewal();
            return;
        }
        let reclaimed =
            lease.reclaimed.load(Ordering::SeqCst) && !lease.cancelled.load(Ordering::SeqCst);
        return report(
            ctx,
            &lease,
            if reclaimed { "evicted" } else { "aborted" },
            &named(&reason_with_setup(
                if reclaimed {
                    "background-reclaim: higher work needs this box; nothing spawned"
                } else {
                    "cancelled before spawn"
                },
                &setup.borrow(),
            )),
            None,
            if reclaimed {
                job.spec.outputs.clone()
            } else {
                vec![]
            },
            (None, setup.borrow().as_ref().map(|t| t.typed())),
        );
    }
    let container = plan.container;
    let job_is_gpu = is_gpu_job_request(Some(profile), &job.spec.profile, &job.spec.requirements);
    #[cfg(target_os = "linux")]
    let strict_duty = scoped_gpu_duty_requested();
    #[cfg(target_os = "linux")]
    let mut gpu_duty = if strict_duty
        && job_is_gpu
        && !ctx.gpu_duty_disabled.load(Ordering::Acquire)
    {
        let scope = if plan.host_argv.is_some() {
            crate::policy::ScopedGpuDuty::create(
                &format!("{}-g{generation}", job.id),
                job_cg.as_ref().map(|cg| cg.leaf.as_path()),
                &ctx.cfg.state_dir,
            )
        } else {
            Err(std::io::Error::other(
                "GPU duty requires a delegated host attempt",
            ))
        };
        match scope {
            Ok(scope) => Some(scope),
            Err(err) => {
                disable_scoped_gpu_duty(ctx, &format!("cannot create an owned GPU cgroup: {err}"));
                None
            }
        }
    } else {
        None
    };
    #[cfg(target_os = "linux")]
    let mut pause_scope = if job_cg.is_none()
        && gpu_duty.is_none()
        && plan.host_argv.is_some()
        && !ctx.cfg.presence_files.is_empty()
    {
        match crate::policy::ScopedGpuDuty::create_pause_scope(
            &format!("{}-g{generation}", job.id),
            &ctx.cfg.state_dir,
        ) {
            Ok(scope) => Some(scope),
            Err(e) => {
                eprintln!(
                    "farmd worker: job {}: owner pause scope unavailable: {e}",
                    job.id
                );
                None
            }
        }
    } else {
        None
    };
    #[cfg(target_os = "linux")]
    if requires_delegated_pause_cgroup(
        !ctx.cfg.presence_files.is_empty(),
        job_cg.is_some(),
        pause_scope.is_some(),
        gpu_duty.is_some(),
        container.is_some(),
    ) {
        if let Some(container) = &container {
            container.discard_records();
        }
        unproven.store(false, Ordering::SeqCst);
        drop((log_file, log_stdout));
        log_stop.store(true, Ordering::SeqCst);
        let _ = drain.join();
        report(
            ctx,
            &lease,
            "refused",
            "owner pause requires a delegated attempt cgroup",
            None,
            vec![],
            (None, None),
        );
        return;
    }
    // A governed job's cgroup (plus a governed container's record),
    // an ungoverned container's record, or — only here — a recorded
    // host group a successor can reap when this worker dies with the
    // pgid in its memory.
    let mut host_record: Option<PathBuf> = None;
    // Host payloads trampoline through __exec: job cgroup when governed,
    // and the profile network mode either way.
    let mut cmd = match plan.host_argv {
        Some(argv) => {
            let exe = match current_exe_path() {
                Ok(e) => e,
                Err(e) => {
                    log_stop.store(true, Ordering::SeqCst);
                    let _ = drain.join();
                    return fail_setup(&mut log, format!("current_exe: {e}"));
                }
            };
            let mut c = Command::new(exe);
            c.args(["__exec", "--network", &profile.network]);
            if let Some(cg) = &job_cg {
                // Keep duty below the governor's payload leaf. The desktop
                // can thaw the parent without undoing the job's duty pause.
                #[cfg(target_os = "linux")]
                let leaf = gpu_duty.as_ref().map_or(cg.leaf.as_path(), |d| d.cgroup());
                #[cfg(not(target_os = "linux"))]
                let leaf = &cg.leaf;
                c.arg("--cgroup")
                    .arg(leaf)
                    .arg("--job-cgroup")
                    .arg(&cg.root);
            } else {
                // The trampoline writes it itself, before exec: no
                // unrecorded payload can exist (see `host_custody`).
                let path = attempt.join(host_custody::RECORD);
                c.arg("--custody").arg(&path);
                host_record = Some(path);
            }
            c.arg("--").args(&argv);
            // A governed payload gets the thread caps its quota
            // implies (a container's are in its plan); an
            // ungoverned host profile enforces no quota either, so
            // its environment stays the worker's own.
            if job_cg.is_some() {
                c.envs(cpuset::thread_env(job.spec.resources.millicores()));
            }
            if let Some(ref manifest_p) = cas_manifest_path {
                c.env("FARMD_CAS_INPUTS_JSON", manifest_p);
            }
            c
        }
        None => plan.program,
    };
    cmd.current_dir(&work)
        .stdin(Stdio::null())
        .stdout(log_stdout)
        .stderr(log_file)
        .process_group(0);
    #[cfg(target_os = "linux")]
    if let Some(duty) = gpu_duty.as_ref().filter(|_| job_cg.is_none()) {
        if let Err(err) = duty.attach_before_exec(&mut cmd) {
            disable_scoped_gpu_duty(
                ctx,
                &format!("cannot attach a child to its GPU cgroup: {err}"),
            );
            log_stop.store(true, Ordering::SeqCst);
            drop(cmd);
            let _ = drain.join();
            return fail_setup(&mut log, format!("cannot attach owned GPU cgroup: {err}"));
        }
    }
    #[cfg(target_os = "linux")]
    if let Some(scope) = &pause_scope {
        if let Err(err) = scope.attach_before_exec(&mut cmd) {
            log_stop.store(true, Ordering::SeqCst);
            drop(cmd);
            let _ = drain.join();
            return fail_setup(&mut log, format!("cannot attach owned pause scope: {err}"));
        }
    }
    if ctx.cfg.gpu_memory_bytes.is_some() || job_is_gpu {
        let initial_limits = resolve_presence_budget(&ctx.cfg, now_ms())
            .and_then(|b| b.limits)
            .unwrap_or_else(crate::policy::ModeLimits::default_full);
        cmd.envs(crate::policy::gpu_env_vars(
            &initial_limits,
            ctx.cfg.gpu_memory_bytes,
        ));
    }
    unsafe {
        // The leader dies with the worker, and only the leader: the
        // signal is cleared by fork. A governed tree is its cgroup's,
        // an ungoverned host tree the recorded group's, reaped by a
        // successor rather than at this worker's death.
        let nice = job_nice(job.spec.background() || job.spec.class == "backfill");
        cmd.pre_exec(move || {
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
            // Refused only when the worker is already nicer than this,
            // which leaves the job no less polite.
            libc::setpriority(libc::PRIO_PROCESS, 0, nice);
            Ok(())
        });
    }
    if host_record.is_some() {
        unproven.store(true, Ordering::SeqCst);
    }
    // A host record goes only on proven-gone, on every terminal
    // path; a failed deletion is unproven custody like any other.
    let settle = |proven: bool| {
        let (proven, note) = host_custody::clear_proven(host_record.as_deref(), proven);
        unproven.store(!proven, Ordering::SeqCst);
        (proven, note)
    };
    if resolve_presence_budget(&ctx.cfg, now_ms())
        .is_some_and(|budget| budget.holds(job.spec.background(), job_is_gpu))
    {
        if let Some(container) = &container {
            container.discard_records();
        }
        unproven.store(false, Ordering::SeqCst);
        drop(cmd);
        log_stop.store(true, Ordering::SeqCst);
        let _ = drain.join();
        report(
            ctx,
            &lease,
            "refused",
            "owner paused before payload spawn",
            None,
            vec![],
            (None, None),
        );
        return;
    }
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            // Nothing started: no container, and no payload the
            // trampoline could have recorded.
            if let Some(c) = &container {
                c.discard_records();
            }
            unproven.store(false, Ordering::SeqCst);
            log_stop.store(true, Ordering::SeqCst);
            let _ = drain.join();
            #[cfg(target_os = "linux")]
            if gpu_duty.is_some() {
                disable_scoped_gpu_duty(ctx, &format!("GPU attempt {} could not start", job.id));
            }
            return fail_setup(&mut log, format!("spawn profile {}: {e}", job.spec.profile));
        }
    };
    #[cfg(target_os = "linux")]
    let settle_owned = |proven: bool, scope: Option<&crate::policy::ScopedGpuDuty>| {
        let scope_empty = scope.is_none_or(|scope| scope.stop_remaining().unwrap_or(false));
        settle(proven && scope_empty)
    };
    let pid = child.id() as i32;
    if pid <= 1 || unsafe { libc::getpgid(pid) } != pid {
        let _ = child.kill();
        let _ = child.wait();
        // A killed runtime CLI may already have made the container;
        // governed, the cgroup empties first, then the record.
        let custody = match (&container, &job_cg) {
            (Some(c), Some(cg)) => {
                let (gone, text) = cg.kill();
                Some(container_after_cgroup(gone, text, || c.finish()))
            }
            (Some(c), None) => Some(c.finish()),
            (None, Some(cg)) => {
                let (proven, text) = cg.kill();
                Some(executor::Custody { proven, text })
            }
            (None, None) => None,
        };
        if let Some(c) = &custody {
            #[cfg(target_os = "linux")]
            settle_owned(c.proven, gpu_duty.as_ref().or(pause_scope.as_ref()));
            #[cfg(not(target_os = "linux"))]
            unproven.store(!c.proven, Ordering::SeqCst);
        } else if host_record.is_some() {
            // The trampoline refuses a group that is not its own, so
            // no payload ran; still, only a proven-gone group frees
            // the slot and the record.
            let gone = host_custody::group_gone(pid).unwrap_or(false);
            #[cfg(target_os = "linux")]
            settle_owned(gone, gpu_duty.as_ref().or(pause_scope.as_ref()));
            #[cfg(not(target_os = "linux"))]
            settle(gone);
        }
        log_stop.store(true, Ordering::SeqCst);
        let _ = drain.join();
        return fail_setup(
            &mut log,
            format!(
                "child is not its own process group{}",
                custody.map(|c| format!("; {}", c.text)).unwrap_or_default()
            ),
        );
    }
    let (mut start, mut next_log, mut last_tick) = (
        Instant::now(),
        Instant::now() + lease.interval,
        Instant::now(),
    );
    let usage_root = job_cg.as_ref().map(|cg| cg.root.clone());
    #[cfg(target_os = "linux")]
    let usage_root = usage_root.or_else(|| {
        gpu_duty
            .as_ref()
            .or(pause_scope.as_ref())
            .map(|scope| scope.cgroup().to_path_buf())
    });
    let mut cpu_peak = CpuPeak::default();
    #[cfg(target_os = "linux")]
    let (mut idle_watch, mut idle_root, mut last_idle_check) =
        (IdleWatch::default(), usage_root.clone(), Instant::now());
    #[cfg(target_os = "linux")]
    let mut freeze_handle = if !strict_duty
        && pause_scope.is_none()
        && gpu_duty.is_none()
        && container.is_none()
        && !ctx.cfg.presence_files.is_empty()
    {
        Some(crate::policy::JobFreezeHandle::attach(
            &job.id,
            pid,
            job_cg.as_ref().map(|c| c.leaf.as_path()),
        ))
    } else {
        None
    };
    #[cfg(target_os = "linux")]
    let mut manual_pause = false;
    #[cfg(target_os = "linux")]
    let mut last_pause_check = Instant::now() - Duration::from_secs(1);
    #[cfg(target_os = "linux")]
    let mut last_policy_check = Instant::now() - Duration::from_secs(1);
    #[cfg(target_os = "linux")]
    let mut over_limit_since: Option<Instant> = None;
    let (mut outcome, mut reason, exit) = loop {
        if let Some(root) = usage_root.as_deref() {
            cpu_peak.observe(root);
        }
        #[cfg(target_os = "linux")]
        if last_idle_check.elapsed() >= Duration::from_secs(30) {
            last_idle_check = Instant::now();
            if idle_root.is_none() {
                idle_root = container.as_ref().and_then(|c| c.cgroup());
            }
            let cpu = idle_root
                .as_deref()
                .and_then(crate::governor::read_peaks)
                .and_then(|p| p.cpu_usec);
            let mut phase = lease.phase.lock().unwrap();
            if *phase == "owner-paused" {
                idle_watch = IdleWatch::default();
            } else if let Some(cpu) = cpu {
                *phase = running_note(idle_watch.observe(Instant::now(), cpu));
            }
        }
        if let Ok(Some(status)) = child.try_wait() {
            #[cfg(target_os = "linux")]
            if manual_pause {
                let _ = set_owner_pause(&mut pause_scope, job_cg.as_ref(), false);
            }
            #[cfg(target_os = "linux")]
            if let Some(duty) = &mut gpu_duty {
                let _ = duty.set_frozen(false);
            }
            #[cfg(target_os = "linux")]
            if let Some(ref mut fh) = freeze_handle {
                fh.cleanup_owned(job_cg.as_ref().map(|c| c.leaf.as_path()));
            }
            let code = status.code().map(|c| c as i64);
            // Background members do not outlive the attempt or its
            // slot, and success needs proven custody: a container the
            // runtime cannot account for fails the attempt and keeps
            // the slot (see the thread's `unproven`).
            // A build tool can hide a killed compiler, so the result names it.
            let starved = !status.success()
                && (job_cg.as_ref().is_some_and(|cg| cg.oom_kills() > 0)
                    || container.as_ref().is_some_and(|c| c.killed_for_memory()));
            let custody = match (&container, &job_cg) {
                // Both custodies: a populated payload the CLI left
                // behind is killed, the root's oom_kill reaches the
                // reason (a payload OOM exits the CLI 137), then the
                // recorded container goes. Finish alone would drop
                // the OOM attribution and the leftover proof.
                (Some(c), Some(cg)) => {
                    let (gone, text) = if cg.populated() {
                        cg.kill()
                    } else {
                        (
                            true,
                            format!(
                                "cgroup payload under {} empty; oom_kill {}",
                                cg.root.display(),
                                cg.oom_kills()
                            ),
                        )
                    };
                    Some(container_after_cgroup(gone, text, || c.finish()))
                }
                (Some(c), None) => Some(c.finish()),
                (None, Some(cg)) if cg.populated() || cg.oom_kills() > 0 => {
                    let (proven, text) = cg.kill();
                    Some(executor::Custody { proven, text })
                }
                (None, Some(_)) => None,
                (None, None) => match host_custody::group_gone(pid) {
                    Ok(true) => None,
                    Ok(false) => {
                        let (proven, text) = stop_group(&mut child, pid);
                        Some(executor::Custody {
                            proven,
                            text: format!("stopped remaining group: {text}"),
                        })
                    }
                    Err(text) => Some(executor::Custody {
                        proven: false,
                        text,
                    }),
                },
            };
            let proof = custody.as_ref().is_none_or(|c| c.proven);
            #[cfg(target_os = "linux")]
            let (proven, note) = settle_owned(proof, gpu_duty.as_ref().or(pause_scope.as_ref()));
            #[cfg(not(target_os = "linux"))]
            let (proven, note) = settle(proof);
            let leftover = custody.map(|c| format!("; {}", c.text)).unwrap_or_default()
                + &note.map(|n| format!("; {n}")).unwrap_or_default();
            break if status.success() && proven {
                ("succeeded", format!("exit {code:?}{leftover}"), code)
            } else {
                let why = if starved {
                    let gib = job.spec.resources.memory_bytes as f64 / f64::from(1 << 30);
                    let gib = (gib * 100.0).round() / 100.0;
                    format!("out of memory, booked {gib} GiB: ")
                } else {
                    String::new()
                };
                (
                    "failed",
                    format!("{why}exit {code:?} ({status}){leftover}"),
                    code,
                )
            };
        }
        if lease.stale.load(Ordering::SeqCst) {
            #[cfg(target_os = "linux")]
            let _ = set_owner_pause(&mut pause_scope, job_cg.as_ref(), false);
            #[cfg(target_os = "linux")]
            if let Some(duty) = &mut gpu_duty {
                // Losing lease custody does not imply a cgroup fault.
                // Thaw before stopping the fenced attempt. Keep the
                // controller available for the next authenticated job
                // unless thaw or cleanup cannot be proved.
                if let Err(err) = duty.set_frozen(false) {
                    disable_scoped_gpu_duty(
                        ctx,
                        &format!("cannot thaw fenced GPU attempt {}: {err}", job.id),
                    );
                }
            }
            #[cfg(target_os = "linux")]
            if let Some(ref mut fh) = freeze_handle {
                fh.cleanup_owned(job_cg.as_ref().map(|c| c.leaf.as_path()));
            }
            // Fenced out: another attempt owns the job. Stop ours, say
            // nothing; an unproven stop still keeps the slot.
            let proof = stop_attempt(&container, &job_cg, &mut child, pid);
            #[cfg(target_os = "linux")]
            let settled = settle_owned(proof.proven, gpu_duty.as_ref().or(pause_scope.as_ref()));
            #[cfg(not(target_os = "linux"))]
            let settled = settle(proof.proven);
            #[cfg(target_os = "linux")]
            if gpu_duty.is_some() && !settled.0 {
                disable_scoped_gpu_duty(ctx, &format!("cannot stop fenced GPU attempt {}", job.id));
            }
            if let (_, Some(note)) = settled {
                eprintln!("farmd worker: {} {note}", job.id);
            }
            log_stop.store(true, Ordering::SeqCst);
            let _ = drain.join();
            lease.stop_renewal();
            return;
        }
        if lease.cancelled.load(Ordering::SeqCst) {
            #[cfg(target_os = "linux")]
            let _ = set_owner_pause(&mut pause_scope, job_cg.as_ref(), false);
            #[cfg(target_os = "linux")]
            if let Some(duty) = &mut gpu_duty {
                let _ = duty.set_frozen(false);
            }
            #[cfg(target_os = "linux")]
            if let Some(ref mut fh) = freeze_handle {
                fh.cleanup_owned(job_cg.as_ref().map(|c| c.leaf.as_path()));
            }
            let mut proof = stop_attempt(&container, &job_cg, &mut child, pid);
            #[cfg(target_os = "linux")]
            let settled = settle_owned(proof.proven, gpu_duty.as_ref().or(pause_scope.as_ref()));
            #[cfg(not(target_os = "linux"))]
            let settled = settle(proof.proven);
            if let (_, Some(note)) = settled {
                proof.text = format!("{}; {note}", proof.text);
            }
            break ("aborted", format!("cancelled; {}", proof.text), None);
        }
        if lease.reclaimed.load(Ordering::SeqCst) {
            #[cfg(target_os = "linux")]
            let _ = set_owner_pause(&mut pause_scope, job_cg.as_ref(), false);
            #[cfg(target_os = "linux")]
            if let Some(duty) = &mut gpu_duty {
                let _ = duty.set_frozen(false);
            }
            #[cfg(target_os = "linux")]
            if let Some(ref mut fh) = freeze_handle {
                fh.cleanup_owned(job_cg.as_ref().map(|c| c.leaf.as_path()));
            }
            let mut proof = stop_attempt(&container, &job_cg, &mut child, pid);
            #[cfg(target_os = "linux")]
            let settled = settle_owned(proof.proven, gpu_duty.as_ref().or(pause_scope.as_ref()));
            #[cfg(not(target_os = "linux"))]
            let settled = settle(proof.proven);
            if let (_, Some(note)) = settled {
                proof.text = format!("{}; {note}", proof.text);
            }
            // Unproven custody keeps accounting in the thread guard;
            // the server won't grant exclusive work to this worker
            // while its advertisement still carries the soak slot.
            break (
                "evicted",
                format!(
                    "background-reclaim: higher work needs this box; {}",
                    proof.text
                ),
                None,
            );
        }
        // Local runtime excludes frozen time. The reference server
        // separately bounds the owner-pause allowance and the lease.
        #[cfg(target_os = "linux")]
        if last_pause_check.elapsed() >= Duration::from_millis(100) {
            last_pause_check = Instant::now();
            let budget = resolve_presence_budget(&ctx.cfg, now_ms());
            let pause_now = budget
                .as_ref()
                .is_some_and(|budget| budget.holds(job.spec.background(), job_is_gpu));
            let requeue = budget.as_ref().is_some_and(ResolvedBudget::pause_now)
                && lease.pause_requeue_supported.load(Ordering::SeqCst)
                && budget.as_ref().is_some_and(|budget| {
                    budget
                        .pause_requeues
                        .as_ref()
                        .is_some_and(|allowed| allowed.permits(&job.id))
                        && budget.policy.as_ref().is_some_and(|policy| {
                            policy.pause_behavior(&job.spec.class, &job.spec.profile)
                                == crate::policy::PauseBehavior::Requeue
                        })
                });
            let container_pause_requeue = container_needs_owner_pause_requeue(
                container.is_some(),
                job_cg.is_some(),
                pause_scope.is_some(),
                gpu_duty.is_some(),
                pause_now,
            );
            if requeue || container_pause_requeue {
                if let Some(duty) = &mut gpu_duty {
                    let _ = duty.set_frozen(false);
                }
                let _ = set_owner_pause(&mut pause_scope, job_cg.as_ref(), false);
                let proof = stop_attempt(&container, &job_cg, &mut child, pid);
                let (proven, note) =
                    settle_owned(proof.proven, gpu_duty.as_ref().or(pause_scope.as_ref()));
                let detail = note.unwrap_or(proof.text);
                break if proven {
                    ("evicted", format!("owner-pause-requeued: {detail}"), None)
                } else {
                    (
                        "failed",
                        format!("owner-pause custody unproven: {detail}"),
                        None,
                    )
                };
            }
            if (job_cg.is_some() || (gpu_duty.is_none() && container.is_none()))
                && pause_now != manual_pause
            {
                match set_owner_pause(&mut pause_scope, job_cg.as_ref(), pause_now) {
                    Ok(()) => {
                        manual_pause = pause_now;
                        *lease.phase.lock().unwrap() =
                            if pause_now { "owner-paused" } else { "running" }.into();
                    }
                    Err(e) => eprintln!("farmd worker: owner pause for {}: {e}", job.id),
                }
            }
        }
        #[cfg(target_os = "linux")]
        if let Some(duty) = &mut gpu_duty {
            if last_policy_check.elapsed() >= Duration::from_millis(100) {
                last_policy_check = Instant::now();
                let now = now_ms();
                let budget = resolve_presence_budget(&ctx.cfg, now);
                let owner_paused = budget
                    .as_ref()
                    .is_some_and(|budget| budget.holds(job.spec.background(), job_is_gpu));
                let freeze = budget.is_some_and(|budget| {
                    if owner_paused {
                        return true;
                    }
                    !ctx.gpu_duty_disabled.load(Ordering::Acquire)
                        && budget.policy.is_some_and(|policy| {
                            let mode = budget.effective_mode;
                            let percent = policy.limits_for(mode).gpu_compute_percent;
                            (1..100).contains(&percent)
                                && crate::policy::evaluate_job_control(
                                    mode, &policy, true, 0, 0, 0, now,
                                )
                                .freeze
                        })
                });
                let changed = duty.set_frozen(freeze).and_then(|()| {
                    if owner_paused && job_cg.is_none() {
                        duty.prove_frozen()
                    } else {
                        Ok(())
                    }
                });
                if let Err(err) = changed {
                    disable_scoped_gpu_duty(
                        ctx,
                        &format!("GPU cgroup freeze or thaw failed: {err}"),
                    );
                    let _ = duty.set_frozen(false);
                    *lease.phase.lock().unwrap() = "running".into();
                } else if job_cg.is_none() || manual_pause {
                    *lease.phase.lock().unwrap() = if owner_paused {
                        "owner-paused"
                    } else {
                        "running"
                    }
                    .into();
                }
            }
        }
        #[cfg(target_os = "linux")]
        if let Some(ref mut fh) = freeze_handle {
            if last_policy_check.elapsed() >= Duration::from_millis(200) {
                last_policy_check = Instant::now();
                let now = now_ms();
                if let Some(budget) = resolve_presence_budget(&ctx.cfg, now) {
                    if budget.pause.is_some() {
                        if budget.pause == Some(tray::PauseKind::Drain) {
                            fh.set_frozen(false);
                        }
                        over_limit_since = None;
                    } else if budget.exempts(job.spec.background(), job_is_gpu) {
                        fh.set_frozen(false);
                        over_limit_since = None;
                    } else if let Some(ref pol) = budget.policy {
                        let decision = crate::policy::evaluate_job_control(
                            budget.effective_mode,
                            pol,
                            job_is_gpu,
                            job.spec.resources.millicores(),
                            job.spec.resources.memory_bytes,
                            0,
                            now,
                        );
                        fh.set_frozen(decision.freeze);
                        if decision.over_limit {
                            let since = *over_limit_since.get_or_insert_with(Instant::now);
                            if since.elapsed() >= Duration::from_secs(pol.downshift_grace_secs) {
                                fh.cleanup_owned(job_cg.as_ref().map(|c| c.leaf.as_path()));
                                let mut proof = stop_attempt(&container, &job_cg, &mut child, pid);
                                #[cfg(target_os = "linux")]
                                let settled = settle_owned(
                                    proof.proven,
                                    gpu_duty.as_ref().or(pause_scope.as_ref()),
                                );
                                #[cfg(not(target_os = "linux"))]
                                let settled = settle(proof.proven);
                                if let (_, Some(note)) = settled {
                                    proof.text = format!("{}; {note}", proof.text);
                                }
                                break (
                                    "evicted",
                                    format!(
                                        "mode-downshift-grace-expired ({}): {}",
                                        decision.reason, proof.text
                                    ),
                                    None,
                                );
                            }
                        } else {
                            over_limit_since = None;
                        }
                    }
                }
            }
        }
        #[cfg(target_os = "linux")]
        let paused = manual_pause
            || gpu_duty
                .as_ref()
                .is_some_and(crate::policy::ScopedGpuDuty::is_frozen)
            || freeze_handle
                .as_ref()
                .is_some_and(crate::policy::JobFreezeHandle::is_frozen);
        #[cfg(not(target_os = "linux"))]
        let paused = false;
        if paused
            || (!job.spec.background()
                && ctx.governor.as_ref().is_some_and(|g| g.snapshot().frozen))
        {
            start += last_tick.elapsed();
        }
        last_tick = Instant::now();
        if start.elapsed() >= Duration::from_secs(job.spec.timeout_secs) {
            #[cfg(target_os = "linux")]
            if manual_pause {
                let _ = set_owner_pause(&mut pause_scope, job_cg.as_ref(), false);
            }
            #[cfg(target_os = "linux")]
            if let Some(duty) = &mut gpu_duty {
                if duty.applied() {
                    disable_scoped_gpu_duty(ctx, &format!("GPU attempt {} timed out", job.id));
                    let _ = duty.set_frozen(false);
                }
            }
            #[cfg(target_os = "linux")]
            if let Some(ref mut fh) = freeze_handle {
                fh.cleanup_owned(job_cg.as_ref().map(|c| c.leaf.as_path()));
            }
            let mut proof = stop_attempt(&container, &job_cg, &mut child, pid);
            #[cfg(target_os = "linux")]
            let settled = settle_owned(proof.proven, gpu_duty.as_ref().or(pause_scope.as_ref()));
            #[cfg(not(target_os = "linux"))]
            let settled = settle(proof.proven);
            if let (_, Some(note)) = settled {
                proof.text = format!("{}; {note}", proof.text);
            }
            break (
                "failed",
                format!(
                    "timeout: {}s exceeded; {}",
                    job.spec.timeout_secs, proof.text
                ),
                None,
            );
        }
        if Instant::now() >= next_log {
            next_log = Instant::now() + lease.interval;
            // Bounded, so a slow path cannot delay timeout/cancel.
            let _ = log.push(ctx, job, generation, Duration::from_secs(2));
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    #[cfg(target_os = "linux")]
    if manual_pause {
        let _ = set_owner_pause(&mut pause_scope, job_cg.as_ref(), false);
    }
    let peaks = usage_root.as_deref().and_then(crate::governor::read_peaks);
    let cgroup_oom = usage_root
        .as_deref()
        .is_some_and(|root| crate::governor::read_oom_kills(root) > 0);
    let payload_failed = outcome == "failed" && !reason.starts_with("timeout:");
    #[cfg(target_os = "linux")]
    let duty_was_applied = gpu_duty.as_ref().is_some_and(|duty| duty.applied());
    #[cfg(target_os = "linux")]
    drop(gpu_duty);
    #[cfg(target_os = "linux")]
    if duty_was_applied && outcome == "failed" {
        disable_scoped_gpu_duty(ctx, &format!("GPU attempt {} failed", job.id));
    }
    // No cgroup cleanup here: the storage daemon serves collection,
    // and the guards drop in order at the end of the attempt.
    if let Some(t) = setup.borrow_mut().as_mut() {
        t.run_ms = Some(elapsed_ms(start));
    }
    let collect_start = Instant::now();
    let mut artifact_bytes: Option<u64> = None;
    *lease.phase.lock().unwrap() = "collecting".into();
    log_stop.store(true, Ordering::SeqCst);
    let _ = drain.join();
    if lease.stale.load(Ordering::SeqCst) {
        lease.stop_renewal();
        return;
    }
    if let Err(e) = until_answered(patience, "final log", || {
        log.push(ctx, job, generation, Duration::from_secs(60))
    }) {
        // No success on an incomplete log.
        reason = format!("{reason}; final log push failed: {e}");
        if outcome == "succeeded" {
            outcome = "failed";
        }
    }
    let mut missing = vec![];
    let mut gpu = None;
    if outcome == "evicted" {
        missing = job.spec.outputs.clone();
    }
    match if outcome == "evicted" {
        Ok(Collected {
            got: vec![],
            missing: vec![],
            notes: vec![],
        })
    } else {
        collect_outputs(
            &work,
            &job.spec.outputs,
            grant.artifact_cap,
            Duration::from_secs(ctx.cfg.setup_timeout_secs),
        )
    } {
        Ok(Collected {
            got,
            missing: mut missed,
            notes,
        }) => {
            if job_is_gpu && outcome != "evicted" {
                gpu = collect_gpu_usage(&work, Duration::from_secs(1));
            }
            artifact_bytes = Some(0);
            missing.append(&mut missed);
            for note in notes {
                reason = format!("{reason}; {note}");
            }
            let dag_cas_store = if job.graph_id.is_some() {
                cas_store(&ctx.cfg).ok()
            } else {
                None
            };
            // One end for all outputs together, or a silent farm would hold the place once for each.
            let upload_end = Instant::now() + patience;
            for (out, bytes) in got {
                artifact_bytes = Some(artifact_bytes.unwrap_or(0) + bytes.len() as u64);
                let left = upload_end.saturating_duration_since(Instant::now());
                if let Err(e) = until_answered(left, "upload", || {
                    ctx.call(
                        "upload",
                        json!({"job_id": job.id, "generation": generation, "path": out}),
                        &bytes,
                    )
                }) {
                    missing.push(out.clone());
                    reason = format!("{reason}; upload {out} refused: {e}");
                } else if let Some(ref store) = dag_cas_store {
                    // Warm local CAS immediately so downstream shards on this worker
                    // hit Tier 0 LocalCas (0.0s, zero network).
                    let _ = store.put_bytes(&bytes);
                }
            }
        }
        Err(e) => {
            // Outputs unknown is not success: every declared one is
            // missing, by name, inside the bound.
            missing = job.spec.outputs.clone();
            reason = format!("{reason}; {e}");
            if outcome == "succeeded" {
                outcome = "failed";
            }
        }
    }
    if let Some(t) = setup.borrow_mut().as_mut() {
        t.collect_ms = Some(elapsed_ms(collect_start));
        t.artifact_bytes = artifact_bytes;
    }
    #[cfg(target_os = "linux")]
    if duty_was_applied && outcome == "failed" {
        disable_scoped_gpu_duty(ctx, &format!("GPU attempt {} failed", job.id));
    }
    let reason =
        format_terminal_reason(outcome, reason_with_setup(&reason, &setup.borrow()), named);
    let memory_failure = if payload_failed && cgroup_oom {
        Some(crate::accounting::ExitCause::CgroupOom)
    } else if payload_failed
        && job_is_gpu
        && (gpu.as_ref().is_some_and(|usage| usage.gpu_oom)
            || gpu_oom_in_log(&log.path) == Some(true))
    {
        Some(crate::accounting::ExitCause::GpuOom)
    } else {
        None
    };
    let usage = crate::accounting::Measurements {
        peak_cpu_millicores: cpu_peak.millicores,
        requested_vram_bytes: gpu.as_ref().and_then(|usage| usage.requested_vram_bytes),
        peak_vram_bytes: gpu.as_ref().and_then(|usage| usage.peak_vram_bytes),
        vram_source: gpu.and_then(|usage| usage.source),
        memory_failure,
        interrupted_peaks: None,
    };
    report(
        ctx,
        &lease,
        outcome,
        &reason,
        exit,
        missing,
        ReportMetrics {
            peaks,
            timings: setup.borrow().as_ref().map(|t| t.typed()),
            usage: Some(usage),
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn a_job_that_uses_no_processor_time_is_called_idle_after_ten_minutes() {
        let (start, mut watch) = (Instant::now(), IdleWatch::default());
        let at = |secs: u64| start + Duration::from_secs(secs);
        assert_eq!(watch.observe(at(0), 5_000_000), None);
        assert_eq!(watch.observe(at(599), 5_100_000), None, "not yet");
        let idle = watch.observe(at(720), 5_200_000);
        assert_eq!(running_note(idle), "idle for 12 min");
        assert_eq!(watch.observe(at(750), 9_000_000), None, "it works again");
        assert_eq!(watch.observe(at(1300), 9_000_000), None, "counted anew");
        assert!(watch.observe(at(1350), 9_000_000).is_some());
        // Slow but steady work never counts as idle.
        let mut slow = IdleWatch::default();
        for n in 0..100 {
            assert_eq!(slow.observe(at(n * 300), n * 2_000_000), None);
        }
        assert_eq!(running_note(None), "running");
    }

    #[test]
    fn a_silent_farm_is_asked_again_and_a_refusal_is_not() {
        let long = Duration::from_secs(20);
        let mut asked = 0;
        let answer = until_answered(long, "test", || {
            asked += 1;
            match asked {
                1 => Err("read header: Connection reset by peer (os error 104)".into()),
                2 => Err("connect /run/farmd.sock: Connection refused (os error 111)".into()),
                _ => Ok("there"),
            }
        });
        assert_eq!((answer, asked), (Ok("there"), 3));

        for refusal in [
            "artifact-cap: too much",
            "stale-generation: 2",
            "bad-x: y",
            "server-auth: pinned server_key mismatch",
            "unauthorized: /wire answered HTTP 403",
        ] {
            let mut asked = 0;
            let answer: Result<(), _> = until_answered(long, "test", || {
                asked += 1;
                Err(refusal.to_string())
            });
            assert_eq!((answer, asked), (Err(refusal.to_string()), 1));
        }

        let start = Instant::now();
        let answer: Result<(), _> = until_answered(Duration::from_millis(600), "test", || {
            Err("transaction-lock-timeout: not free within 4999ms".into())
        });
        assert!(answer.unwrap_err().starts_with("transaction-lock-timeout"));
        assert!(start.elapsed() < Duration::from_secs(5));
    }

    /// The farm's web address during a restart: the proxy answers 502 while the
    /// server is away, and the server may leave between the two steps of a request.
    #[test]
    fn a_worker_on_the_web_address_asks_again_during_a_restart() {
        use base64::Engine;
        use ed25519_dalek::{Signer, SigningKey};
        let key = SigningKey::from_bytes(&[7; 32]);
        let id = crate::https_wire::hex_lower(key.verifying_key().as_bytes());
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/farm-api/v1", listener.local_addr().unwrap());
        let served = std::thread::spawn(move || {
            let mut seen = vec![];
            // What each connection gets: away, away, challenge, away, slow, challenge, answer.
            for step in ["502", "503", "ok", "504", "late", "ok", "ok"] {
                let (mut s, _) = listener.accept().unwrap();
                let mut raw = vec![];
                let mut buf = [0u8; 4096];
                let (head, body) = loop {
                    let n = s.read(&mut buf).unwrap();
                    raw.extend_from_slice(&buf[..n]);
                    let text = String::from_utf8_lossy(&raw).to_string();
                    let Some((head, body)) = text.split_once("\r\n\r\n") else {
                        continue;
                    };
                    let want: usize = head
                        .lines()
                        .find_map(|l| {
                            l.to_ascii_lowercase()
                                .strip_prefix("content-length:")
                                .map(|v| v.trim().parse().unwrap())
                        })
                        .unwrap_or(0);
                    if n == 0 || body.len() >= want {
                        break (head.to_string(), body.to_string());
                    }
                };
                let wire = head.lines().next().unwrap().contains("/wire");
                seen.push((step, wire));
                let (status, answer) = match step {
                    "late" => {
                        std::thread::sleep(Duration::from_millis(1500));
                        continue;
                    }
                    "ok" if wire => (
                        200,
                        json!({"ok": true, "body": {"there": 1}, "blob_b64": base64::engine::general_purpose::STANDARD.encode("bytes")}).to_string(),
                    ),
                    "ok" => {
                        let asked: serde_json::Value = serde_json::from_str(&body).unwrap();
                        let msg =
                            format!("farmd/https-challenge/v1\n{}", asked["challenge"].as_str().unwrap());
                        let sig = crate::https_wire::hex_lower(&key.sign(msg.as_bytes()).to_bytes());
                        (200, json!({"server_key": id, "domain_signature": sig}).to_string())
                    }
                    away => (away.parse().unwrap(), "<html>Bad Gateway</html>".into()),
                };
                let _ = write!(
                    s,
                    "HTTP/1.1 {status} X\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{answer}",
                    answer.len()
                );
            }
            seen
        });
        let id = crate::https_wire::hex_lower(
            SigningKey::from_bytes(&[7; 32]).verifying_key().as_bytes(),
        );
        let ask = |server_key: &str| {
            crate::https_wire::https_request(
                &url,
                server_key,
                Some("t"),
                "upload",
                json!({}),
                b"out",
                Duration::from_secs(1),
            )
        };
        let (body, blob) = until_answered(Duration::from_secs(60), "test", || ask(&id)).unwrap();
        assert_eq!((body, blob), (json!({"there": 1}), b"bytes".to_vec()));
        let seen = served.join().unwrap();
        assert_eq!(seen[3], ("504", true), "{seen:?}");
        assert_eq!(seen[6], ("ok", true), "{seen:?}");
    }

    #[test]
    fn web_polls_and_downloads_leave_room_for_lease_and_log_updates() {
        for addr in [
            "https://farm.example/api",
            "http://127.0.0.1:7922/farm-api/v1",
        ] {
            let (claim, piece) = web_intervals(addr);
            let minute = 60_000;
            let background = minute / claim.as_millis() + minute / piece.as_millis();
            let renew_and_log = 2 * minute / 5_000;
            assert!(background + renew_and_log < 60);
        }
        for addr in ["unix:/tmp/farm.sock", "127.0.0.1:7411"] {
            assert_eq!(web_intervals(addr), (Duration::ZERO, Duration::ZERO));
        }
    }

    #[test]
    fn a_desktop_training_lock_reserves_cpu_without_stopping_jobs() {
        use std::os::fd::AsRawFd;
        let state = std::env::temp_dir().join(format!("farmd-gpu-cpus-{}", std::process::id()));
        std::fs::create_dir_all(&state).unwrap();
        let path = state.join("gpu.lock");
        let mut cfg = load_config_bytes(
            json!({"state_dir":state,"slots":2,"cpus":16,"memory_bytes":4_294_967_296u64,
                   "disk_bytes":10_737_418_240u64,"gpu_slot_lock":path})
            .to_string()
            .as_bytes(),
            Path::new("worker.json"),
        )
        .unwrap();
        assert_eq!(gpu_cpu_offer(&cfg, &[]), 8000);
        let lock = std::fs::File::create(&path).unwrap();
        assert_eq!(gpu_cpu_offer(&cfg, &[]), u64::MAX);
        // SAFETY: lock stays open through the assertions.
        assert_eq!(
            unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
            0
        );
        assert_eq!(gpu_cpu_offer(&cfg, &[]), 8000);
        cfg.gpu_reserved_cpus = Some(16);
        assert_eq!(gpu_cpu_offer(&cfg, &[]), 0);
        drop(lock);
        assert_eq!(gpu_cpu_offer(&cfg, &[]), u64::MAX);
        std::fs::remove_dir_all(state).unwrap();
    }

    #[test]
    fn limits_alone_are_a_complete_worker_config() {
        // What the installer writes on a new computer: no profile, no runner, only limits.
        let state = std::env::temp_dir().join(format!("farmd-plain-{}", std::process::id()));
        let cfg = load_config_bytes(
            json!({"state_dir": state, "slots": 1, "cpus": 2, "memory_bytes": 4_294_967_296u64,
                   "disk_bytes": 10_737_418_240u64})
            .to_string()
            .as_bytes(),
            Path::new("worker.json"),
        )
        .unwrap();
        assert!(cfg.profiles.is_empty() && cfg.oci_runner.is_none());
        assert!(takes_farm_default(&cfg));
        std::fs::remove_dir_all(state).ok();
    }

    #[test]
    fn a_list_of_profiles_adds_to_the_farms_jobs_and_never_shuts_them_out() {
        let state = std::env::temp_dir().join(format!("farmd-own-{}", std::process::id()));
        let load = |extra: serde_json::Value| {
            let mut c = json!({"state_dir": state, "slots": 1, "cpus": 2,
                "memory_bytes": 4_294_967_296u64, "disk_bytes": 10_737_418_240u64,
                "profiles": {"probe": {"argv": ["/bin/true"], "classes": ["backfill"]}}});
            c.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            load_config_bytes(c.to_string().as_bytes(), Path::new("worker.json"))
        };
        let takes = |extra| takes_farm_default(&load(extra).unwrap());
        assert!(takes(json!({})), "limits decide, not a list");
        let cfg = load(json!({"veto_file": "/home/me/pause"})).unwrap();
        let said = takes_any_job(&cfg);
        assert!(
            said.contains("2 CPUs, 4.3 GB") && said.contains("/home/me/pause"),
            "{said}"
        );
        assert_eq!(cfg.cpus, 2, "the limits stay the owner's");
        assert!(takes(json!({"farm_containers": true})));
        assert!(!takes(json!({"farm_containers": false})));
        // Neither a list nor the farm's jobs: nothing this machine could do.
        assert!(load(json!({"farm_containers": false, "profiles": {}})).is_err());
        // A runner the owner wrote is used either way, never the default one.
        let own = json!({"classes": ["ci"], "allowed_image_prefixes": ["localhost/mine-"]});
        let cfg = load(json!({"farm_containers": false, "oci_runner": own})).unwrap();
        assert!(!takes_farm_default(&cfg) && cfg.oci_runner.is_some());
        std::fs::remove_dir_all(state).ok();
    }

    #[test]
    fn owner_requeue_tag_precedes_wall_timeout_only_annotation() {
        let executor = executor::Executor {
            limits: "wall-timeout-only".into(),
            ..executor::Executor::default()
        };
        let reason = format_terminal_reason(
            "evicted",
            "owner-pause-requeued: payload stopped".into(),
            |detail| executor.named_reason(60, detail),
        );
        assert!(reason.starts_with(crate::accounting::OWNER_PAUSE_REQUEUED));
        assert!(reason.contains("limits=wall-timeout-only"));
        assert!(reason.ends_with("payload stopped"));
    }

    #[test]
    fn log_drain_rechecks_a_read_that_began_before_shutdown() {
        struct LastWrite<'a> {
            stop: &'a AtomicBool,
            reads: usize,
        }
        impl Read for LastWrite<'_> {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                self.reads += 1;
                match self.reads {
                    1 => {
                        self.stop.store(true, Ordering::SeqCst);
                        Err(std::io::ErrorKind::WouldBlock.into())
                    }
                    2 => b"guest-log\n".as_slice().read(buf),
                    _ => Ok(0),
                }
            }
        }
        let stop = AtomicBool::new(false);
        let mut output = Vec::new();
        drain_capped_log(
            LastWrite {
                stop: &stop,
                reads: 0,
            },
            &mut output,
            1024,
            &stop,
        );
        assert_eq!(output, b"guest-log\n");
    }

    /// A verdict dated where the test says, so expiry is judged by
    /// handing the reader a moment rather than by sleeping toward
    /// one on a hot host.
    fn image_verdict(observed: Instant, result: Result<(), String>) -> ImageVerdict {
        ImageVerdict { observed, result }
    }
    fn warm_verdict() -> ImageVerdict {
        image_verdict(Instant::now(), Ok(()))
    }
    /// Past the window by a second, for the readers that take their
    /// own moment; the boundary itself is judged with a handed-in
    /// `now`, where no elapsed test time can blur it.
    fn expired_verdict(result: Result<(), String>) -> ImageVerdict {
        image_verdict(
            Instant::now() - IMAGE_VERDICT_MAX_AGE - Duration::from_secs(1),
            result,
        )
    }

    #[test]
    fn first_lease_renewal_is_immediate_and_transient_errors_retry_early() {
        let lease = LeaseGuard::new(
            "job-renew".into(),
            Grant {
                generation: 1,
                lease_ms: 60_000,
                log_cap: 1,
                artifact_cap: 1,
            },
            15_000,
        );
        let (events, observed) = std::sync::mpsc::channel();
        let calls = AtomicUsize::new(0);
        lease
            .spawn_renewal(move |_| {
                let call = calls.fetch_add(1, Ordering::SeqCst);
                events.send(call).unwrap();
                call > 0
            })
            .unwrap();
        assert_eq!(observed.recv_timeout(Duration::from_secs(5)).unwrap(), 0);
        assert_eq!(observed.recv_timeout(Duration::from_secs(5)).unwrap(), 1);
    }

    #[test]
    fn panicking_attempt_stops_lease_renewal() {
        // The real renewal loop, counted instead of dialled: it must be
        // running before the panic and must never run again after the
        // guard drops in the unwind — the freed slot's lease expires
        // server-side instead of being renewed forever.
        let lease = LeaseGuard::new(
            "job-panic".into(),
            Grant {
                generation: 1,
                lease_ms: 90,
                log_cap: 1,
                artifact_cap: 1,
            },
            10,
        );
        let renewals = Arc::new(AtomicUsize::new(0));
        let counted = renewals.clone();
        lease
            .spawn_renewal(move |_| {
                counted.fetch_add(1, Ordering::SeqCst);
                true
            })
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while renewals.load(Ordering::SeqCst) < 3 {
            assert!(Instant::now() < deadline, "renewal loop never ran");
            std::thread::sleep(Duration::from_millis(5));
        }
        let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            let _lease = lease;
            panic!("attempt panics");
        }));
        assert!(unwound.is_err());
        let at_unwind = renewals.load(Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(300)); // ~30 intervals
        assert_eq!(
            renewals.load(Ordering::SeqCst),
            at_unwind,
            "lease renewed after its attempt panicked"
        );
    }

    #[test]
    fn retention_never_prunes_a_custody_record() {
        let state = std::env::temp_dir().join(format!("farmd-prune-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&state);
        let attempts = state.join("attempts");
        // The records are the oldest attempts there are, behind more
        // finished ones than retention keeps: unguarded, they go first.
        for (name, record, at) in [
            ("host-g1", host_custody::RECORD, 1_700_000_000u64),
            ("box-g1", "container.json", 1_700_000_001),
        ] {
            let dir = attempts.join(name);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join(record), "{}").unwrap();
            touch(&dir, at);
        }
        for i in 0..21u64 {
            let dir = attempts.join(format!("done{i}-g1"));
            std::fs::create_dir_all(&dir).unwrap();
            touch(&dir, 1_700_000_100 + i);
        }
        fn touch(dir: &Path, at: u64) {
            assert!(Command::new("touch")
                .args(["-d", &format!("@{at}")])
                .arg(dir)
                .status()
                .unwrap()
                .success());
        }
        let cfg: WorkerConfig = serde_json::from_value(json!({"state_dir": state, "slots": 1,
            "cpus": 1, "memory_bytes": 1, "disk_bytes": 1, "profiles": {}}))
        .unwrap();
        prune_attempts(&cfg, &[]);
        assert!(attempts.join("host-g1").join(host_custody::RECORD).exists());
        assert!(attempts.join("box-g1/container.json").exists());
        assert!(
            !attempts.join("done0-g1").exists(),
            "retention still prunes"
        );
        assert!(attempts.join("done20-g1").exists());
        let _ = std::fs::remove_dir_all(&cfg.state_dir);
    }

    #[test]
    fn both_custodies_must_prove() {
        // Cgroup unproven: the container record is not even touched.
        let c = container_after_cgroup(false, "cgroup populated".into(), || {
            panic!("container removed over a populated cgroup")
        });
        assert!(
            !c.proven && c.text.contains("records retained"),
            "{}",
            c.text
        );
        // Cgroup empty, container unproven: still unproven.
        let c = container_after_cgroup(true, "cgroup empty; oom_kill 1".into(), || {
            executor::Custody {
                proven: false,
                text: "container-custody-unproven: daemon down".into(),
            }
        });
        assert!(!c.proven && c.text.contains("oom_kill 1"), "{}", c.text);
        let c = container_after_cgroup(true, "cgroup empty".into(), || executor::Custody {
            proven: true,
            text: "removed recorded container x; gone: true".into(),
        });
        assert!(c.proven, "{}", c.text);
    }

    fn cache_state(name: &str) -> PathBuf {
        let state =
            std::env::temp_dir().join(format!("farmd-bundle-cache-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&state);
        std::fs::create_dir_all(&state).unwrap();
        state
    }

    fn obtain(
        cache: &Arc<BundleCache>,
        state: &Path,
        who: &str,
        bytes: &[u8],
        fetches: &Arc<AtomicUsize>,
    ) -> (Result<(PathBuf, Option<BundlePin>), String>, SetupTimings) {
        let attempt = state.join(who);
        std::fs::create_dir_all(&attempt).unwrap();
        let mut t = SetupTimings::new("none");
        let (n, bytes) = (fetches.clone(), bytes.to_vec());
        let got = obtain_bundle(
            cache,
            &sha256_hex(&bytes),
            &attempt,
            Instant::now() + Duration::from_secs(30),
            &mut t,
            move || {
                n.fetch_add(1, Ordering::SeqCst);
                Ok(bytes)
            },
        );
        (got, t)
    }

    #[test]
    fn bundle_cache_off_miss_hit_corrupt_and_symlink() {
        let state = cache_state("basic");
        let fetches = Arc::new(AtomicUsize::new(0));
        let bytes = b"bundle-a";
        // Off: today's attempt file, no bundles/ at all.
        let off = Arc::new(BundleCache::new(state.join("bundles"), 0));
        let (got, t) = obtain(&off, &state, "off", bytes, &fetches);
        let (path, pin) = got.unwrap();
        assert_eq!(path, state.join("off/input.bundle"));
        assert!(pin.is_none() && !state.join("bundles").exists());
        assert_eq!((t.cache, t.bundle_bytes), ("off", 8));

        let cache = Arc::new(BundleCache::new(state.join("bundles"), 1024));
        let (got, t) = obtain(&cache, &state, "a1", bytes, &fetches);
        let (path, pin) = got.unwrap();
        assert_eq!(path, state.join("bundles").join(sha256_hex(bytes)));
        assert!(!state.join("a1/input.bundle").exists(), "no attempt copy");
        assert_eq!(t.cache, "miss");
        drop(pin);
        // Hit: the fetch closure is never called.
        let (got, t) = obtain(&cache, &state, "a2", bytes, &fetches);
        drop(got.unwrap().1);
        assert_eq!(
            (t.cache, t.bundle_bytes, fetches.load(Ordering::SeqCst)),
            ("hit", 8, 2)
        );
        assert!(
            t.suffix().starts_with("setup cache=hit bytes=8 fetch="),
            "{}",
            t.suffix()
        );
        for field in ["hash=", "clone=", "checkout=", "verify="] {
            assert!(t.suffix().contains(field), "{}", t.suffix());
        }
        // A long reason is truncated before the suffix, never over it.
        let reason = reason_with_setup(&"x".repeat(5000), &Some(t.clone()));
        assert!(reason.len() <= 4000 && reason.ends_with(&t.suffix()));

        // Corrupt entry: refetch and succeed, never could-not-run.
        std::fs::write(&path, b"rotten!!").unwrap();
        let (got, t) = obtain(&cache, &state, "a3", bytes, &fetches);
        drop(got.unwrap().1);
        assert_eq!((t.cache, fetches.load(Ordering::SeqCst)), ("miss", 3));
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        // Symlink at the cache path: a miss, its target untouched.
        let outside = state.join("outside");
        std::fs::write(&outside, b"sentinel").unwrap();
        std::fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink(&outside, &path).unwrap();
        let (got, t) = obtain(&cache, &state, "a4", bytes, &fetches);
        drop(got.unwrap().1);
        assert_eq!(t.cache, "miss");
        assert_eq!(std::fs::read(&outside).unwrap(), b"sentinel");
        assert!(std::fs::symlink_metadata(&path).unwrap().is_file());
        // Fetched bytes keep the hard mismatch, timings populated.
        let mut t = SetupTimings::new("none");
        let err = obtain_bundle(
            &cache,
            &sha256_hex(b"wanted"),
            &state.join("a5"),
            Instant::now() + Duration::from_secs(30),
            &mut t,
            || Ok(b"other".to_vec()),
        )
        .err()
        .unwrap();
        assert!(err.starts_with("bundle-hash-mismatch"), "{err}");
        assert_eq!((t.cache, t.bundle_bytes), ("miss", 5));
        let _ = std::fs::remove_dir_all(&state);
    }

    #[test]
    fn bundle_cache_eviction_pins_bypass_and_startup() {
        let state = cache_state("evict");
        let fetches = Arc::new(AtomicUsize::new(0));
        let cache = Arc::new(BundleCache::new(state.join("bundles"), 10));
        let aged = |bytes: &[u8], at: u64| {
            std::fs::File::open(state.join("bundles").join(sha256_hex(bytes)))
                .unwrap()
                .set_modified(std::time::UNIX_EPOCH + Duration::from_secs(at))
                .unwrap();
        };
        let stands = |bytes: &[u8]| state.join("bundles").join(sha256_hex(bytes)).exists();
        for (who, b) in [("a", &b"aaaa"[..]), ("b", b"bbbb")] {
            drop(obtain(&cache, &state, who, b, &fetches).0.unwrap().1);
        }
        aged(b"aaaa", 1_700_000_000);
        aged(b"bbbb", 1_700_000_100);
        // Oldest unpinned goes; the quota is never exceeded.
        drop(obtain(&cache, &state, "c", b"cccc", &fetches).0.unwrap().1);
        assert!(!stands(b"aaaa") && stands(b"bbbb") && stands(b"cccc"));
        // A pinned entry is skipped even when oldest.
        aged(b"bbbb", 1_700_000_000);
        let pin_b = obtain(&cache, &state, "b2", b"bbbb", &fetches).0.unwrap().1;
        aged(b"bbbb", 1_700_000_000); // the hit touched it; oldest again, pinned
        aged(b"cccc", 1_700_000_100);
        let pin_d = obtain(&cache, &state, "d", b"dddd", &fetches).0.unwrap().1;
        assert!(stands(b"bbbb") && !stands(b"cccc") && stands(b"dddd"));
        // Everything pinned: publish bypasses to the attempt file.
        let (got, t) = obtain(&cache, &state, "e", b"eeee", &fetches);
        assert_eq!(got.unwrap().0, state.join("e/input.bundle"));
        assert_eq!(t.cache, "bypass");
        assert!(!stands(b"eeee"));
        // Over the whole quota: bypass, nothing evicted for it.
        let (got, t) = obtain(&cache, &state, "f", b"0123456789x", &fetches);
        assert!(got.unwrap().0.ends_with("f/input.bundle"));
        assert_eq!(t.cache, "bypass");
        assert!(stands(b"bbbb") && stands(b"dddd"));
        drop((pin_b, pin_d));
        // Start: crash temps swept, a lowered quota evicted down.
        std::fs::write(state.join("bundles/.tmp-crash"), b"x").unwrap();
        aged(b"bbbb", 1_700_000_000);
        aged(b"dddd", 1_700_000_100);
        BundleCache::new(state.join("bundles"), 4)
            .startup()
            .unwrap();
        assert!(!state.join("bundles/.tmp-crash").exists());
        assert!(!stands(b"bbbb") && stands(b"dddd"));
        let _ = std::fs::remove_dir_all(&state);
    }

    #[test]
    fn bundle_cache_single_flight_and_leader_failure() {
        let state = cache_state("flight");
        let cache = Arc::new(BundleCache::new(state.join("bundles"), 1024));
        let fetches = Arc::new(AtomicUsize::new(0));
        let barrier = Arc::new(std::sync::Barrier::new(8));
        let threads: Vec<_> = (0..8)
            .map(|i| {
                let (cache, state, fetches, barrier) = (
                    cache.clone(),
                    state.clone(),
                    fetches.clone(),
                    barrier.clone(),
                );
                std::thread::spawn(move || {
                    let attempt = state.join(format!("t{i}"));
                    std::fs::create_dir_all(&attempt).unwrap();
                    let mut t = SetupTimings::new("none");
                    barrier.wait();
                    let got = obtain_bundle(
                        &cache,
                        &sha256_hex(b"shared"),
                        &attempt,
                        Instant::now() + Duration::from_secs(30),
                        &mut t,
                        move || {
                            fetches.fetch_add(1, Ordering::SeqCst);
                            std::thread::sleep(Duration::from_millis(100));
                            Ok(b"shared".to_vec())
                        },
                    )
                    .unwrap();
                    assert_eq!(std::fs::read(&got.0).unwrap(), b"shared");
                    t.cache
                })
            })
            .collect();
        let labels: Vec<_> = threads.into_iter().map(|t| t.join().unwrap()).collect();
        assert_eq!(fetches.load(Ordering::SeqCst), 1, "{labels:?}");
        assert_eq!(
            labels.iter().filter(|l| **l == "miss").count(),
            1,
            "{labels:?}"
        );
        assert_eq!(
            labels.iter().filter(|l| **l == "hit").count(),
            7,
            "{labels:?}"
        );

        // The leader's failure is not inherited: a follower fetches.
        let calls = Arc::new(AtomicUsize::new(0));
        let barrier = Arc::new(std::sync::Barrier::new(2));
        let threads: Vec<_> = (0..2)
            .map(|i| {
                let (cache, state, calls, barrier) =
                    (cache.clone(), state.clone(), calls.clone(), barrier.clone());
                std::thread::spawn(move || {
                    let attempt = state.join(format!("u{i}"));
                    std::fs::create_dir_all(&attempt).unwrap();
                    let mut t = SetupTimings::new("none");
                    barrier.wait();
                    obtain_bundle(
                        &cache,
                        &sha256_hex(b"retry"),
                        &attempt,
                        Instant::now() + Duration::from_secs(30),
                        &mut t,
                        move || {
                            if calls.fetch_add(1, Ordering::SeqCst) == 0 {
                                std::thread::sleep(Duration::from_millis(100));
                                Err("server down".to_string())
                            } else {
                                Ok(b"retry".to_vec())
                            }
                        },
                    )
                    .map(|_| t.cache)
                })
            })
            .collect();
        let got: Vec<_> = threads.into_iter().map(|t| t.join().unwrap()).collect();
        assert_eq!(got.iter().filter(|g| g.is_err()).count(), 1, "{got:?}");
        assert!(got.contains(&Ok("miss")), "{got:?}");
        // No flight or pin outlives its attempts.
        assert!(lock_recover(&cache.flights).is_empty());
        assert!(lock_recover(&cache.pins).is_empty());
        let _ = std::fs::remove_dir_all(&state);
    }

    #[test]
    fn bundle_cache_config_and_retention_reserve() {
        let state = cache_state("config");
        let write = |quota: u64, disk: u64| {
            let f = state.join("worker.json");
            std::fs::write(
                &f,
                json!({"state_dir": state.join("w"), "slots": 1, "cpus": 1,
                    "memory_bytes": 1000, "disk_bytes": disk, "bundle_cache_bytes": quota,
                    "profiles": {"check": {"argv": ["/bin/true"], "classes": ["ci"]}}})
                .to_string(),
            )
            .unwrap();
            f
        };
        assert_eq!(load_config(&write(0, 0)).unwrap().bundle_cache_bytes, 0);
        assert_eq!(
            load_config(&write(100, 100)).unwrap().bundle_cache_bytes,
            100
        );
        let err = load_config(&write(101, 100)).unwrap_err();
        assert!(err.contains("bundle_cache_bytes 101"), "{err}");
        // Governed retention reserves the whole quota, not the bytes
        // present at prune time: 50 retained bytes do not fit 100 - 60.
        let cfg: WorkerConfig = serde_json::from_value(json!({"state_dir": state, "slots": 1,
            "cpus": 1, "memory_bytes": 1, "disk_bytes": 100, "bundle_cache_bytes": 60,
            "profiles": {}, "governor": {"profile": "devserver"}}))
        .unwrap();
        let done = state.join("attempts/done-g1");
        std::fs::create_dir_all(&done).unwrap();
        std::fs::write(done.join("log"), vec![0u8; 50]).unwrap();
        prune_attempts(&cfg, &[]);
        assert!(!done.exists(), "cache quota not reserved from retention");
        let _ = std::fs::remove_dir_all(&state);
    }

    #[test]
    fn background_has_its_own_lane_beside_foreground_work() {
        let image = format!("localhost/farm-image@sha256:{}", "a".repeat(64));
        let gib = 1u64 << 30;
        let cfg: WorkerConfig = serde_json::from_value(json!({
            "state_dir": "/tmp/farmd-background-lane-test", "slots": 1, "cpus": 2,
            "memory_bytes": 8 * gib, "disk_bytes": gib, "profiles": {},
            "allowed_submitters": ["me"],
            "oci_runner": {"classes": ["ci", "backfill"],
                "placements": ["foreground", "background"],
                "allowed_image_prefixes": ["localhost/farm-image@"]}}))
        .unwrap();
        let job = |id: &str, class: &str, placement: &str, memory: u64| -> Job {
            serde_json::from_value(json!({
                "schema": "farmd/job/v1", "id": id, "sequence": 1, "submitter": "me",
                "body_sha256": "0".repeat(64), "state": "running", "submitted_ms": 0,
                "updated_ms": 0, "attempts": [], "cancel_requested": false, "log_bytes": 0,
                "log_truncated": false, "artifacts": [], "missing_outputs": [],
                "stale_rejections": [], "result_reason": null, "exit_code": null, "progress": null,
                "spec": {"idempotency_key": id, "label": id, "class": class,
                    "placement": placement, "profile": "podman-oci", "oci_image": image,
                    "input": {"kind": "none"},
                    "resources": {"cpus": 1, "cpu_millicores": 1000, "memory_bytes": memory,
                        "disk_bytes": 0, "exclusive": false},
                    "requirements": [], "timeout_secs": 60, "max_attempts": 1, "outputs": []}}))
            .unwrap()
        };
        let probes = HostProbes {
            images: [("podman-oci".into(), warm_verdict())].into(),
            ..Default::default()
        };
        let soak = |running: &[RunningJob]| {
            advertise(&cfg, running, None, &[], &BTreeMap::new())
                .soak
                .expect("background offered")
        };
        assert_eq!((soak(&[]).running, soak(&[]).concurrency), (0, 1));
        assert_eq!(soak(&[]).memory_cap_bytes, 4 * gib, "half by default");

        let mut running = vec![];
        let shard = job("shard", "backfill", "background", gib);
        assert!(matches!(
            admit(&cfg, None, &mut running, &shard, 1, &probes),
            Admission::Admitted(_, _)
        ));
        let ad = advertise(&cfg, &running, None, &[], &BTreeMap::new());
        assert_eq!(ad.running, 0, "the shard holds no foreground slot");
        assert_eq!(ad.free_cpu_millicores, 2000, "nor any foreground CPU");
        assert_eq!(ad.soak.unwrap().running, 1);
        // Foreground runs beside it; a second shard waits for the first.
        assert!(matches!(
            admit(
                &cfg,
                None,
                &mut running,
                &job("fg", "ci", "foreground", gib),
                1,
                &probes
            ),
            Admission::Admitted(_, _)
        ));
        let next = job("next", "backfill", "background", gib);
        match admit(&cfg, None, &mut running, &next, 1, &probes) {
            Admission::Refused(e) => assert!(e.contains("background-concurrency"), "{e}"),
            _ => panic!("two shards at once"),
        }

        // A shard gets every offered CPU; foreground keeps its declaration.
        let wide = background_width(&cfg, &shard, false).unwrap();
        let host = std::thread::available_parallelism().unwrap().get() as u64;
        assert_eq!(wide.spec.resources.millicores(), 1000 * host.min(2));
        assert!(background_width(&cfg, &job("f", "ci", "foreground", gib), false).is_none());

        // An old server's refusal turns the lane off; other errors do not.
        let mut old = cfg.clone();
        assert!(!give_up_refused_lane(
            &mut old,
            false,
            true,
            "claim: timed out"
        ));
        assert!(!give_up_refused_lane(
            &mut old,
            true,
            true,
            "bad-advertisement: x"
        ));
        assert!(!give_up_refused_lane(
            &mut old,
            false,
            false,
            "bad-advertisement: x"
        ));
        assert_eq!(old.background_jobs, 1);
        assert!(give_up_refused_lane(
            &mut old,
            false,
            true,
            "bad-advertisement: x"
        ));
        assert!(advertise(&old, &[], None, &[], &BTreeMap::new())
            .soak
            .is_none());

        let mut off = cfg.clone();
        off.background_jobs = 0;
        assert!(advertise(&off, &[], None, &[], &BTreeMap::new())
            .soak
            .is_none());
    }

    #[test]
    fn device_label_from_probe_and_admission_refusals() {
        let image = format!("localhost/x@sha256:{}", "a".repeat(64));
        let cfg: WorkerConfig = serde_json::from_value(json!({
            "state_dir": "/tmp/farmd-device-test", "slots": 2, "cpus": 4,
            "memory_bytes": 1_000_000_000u64, "disk_bytes": 1_000_000_000u64,
            "labels": ["fast"], "allowed_submitters": ["me"],
            "profiles": {
                "kvm": {"argv": ["/guest"], "classes": ["ci"],
                    "executor": {"kind": "podman", "image": image,
                        "devices": [{"path": "/dev/kvm", "access": "rw"}]}},
                "plain": {"argv": ["/guest"], "classes": ["ci"],
                    "executor": {"kind": "podman", "image": image}}}}))
        .unwrap();
        let job = |profile: &str, req: Vec<String>| -> Job {
            serde_json::from_value(json!({
                "schema": "farmd/job/v1", "id": "j1", "sequence": 1, "submitter": "me",
                "body_sha256": "0".repeat(64), "state": "running", "submitted_ms": 0,
                "updated_ms": 0, "attempts": [], "cancel_requested": false, "log_bytes": 0,
                "log_truncated": false, "artifacts": [], "missing_outputs": [],
                "stale_rejections": [], "result_reason": null, "exit_code": null, "progress": null,
                "spec": {"idempotency_key": "k", "label": "k", "class": "ci", "profile": profile,
                    "input": {"kind": "none"},
                    "resources": {"cpus": 1, "cpu_millicores": 1000, "memory_bytes": 67_108_864u64,
                        "disk_bytes": 0, "exclusive": false},
                    "requirements": req, "timeout_secs": 60, "max_attempts": 1, "outputs": []}}))
            .unwrap()
        };
        let seen = executor::DeviceSeen {
            path: "/dev/kvm".into(),
            label: "dev-kvm".into(),
            major: 10,
            minor: 232,
            mode: 0o666,
            api_version: Some(12),
        };
        let ok: DeviceProbes = [("/dev/kvm".into(), Ok(seen))].into();
        let bad: DeviceProbes = [(
            "/dev/kvm".into(),
            Err("device-denied: /dev/kvm open refused (errno 13)".into()),
        )]
        .into();
        // A Podman service earns no label at all, whatever the host
        // device would have said: the snapshot never opens it.
        let service = probe_configured_devices(&cfg, true);
        // The label appears iff the probe passed.
        assert_eq!(
            advertise(
                &cfg,
                &[],
                None,
                &generated_labels(&cfg, &ok, None),
                &BTreeMap::new()
            )
            .labels,
            ["fast", "dev-kvm"]
        );
        assert_eq!(
            advertise(
                &cfg,
                &[],
                None,
                &generated_labels(&cfg, &bad, None),
                &BTreeMap::new()
            )
            .labels,
            ["fast"]
        );
        assert_eq!(
            advertise(
                &cfg,
                &[],
                None,
                &generated_labels(&cfg, &service, None),
                &BTreeMap::new()
            )
            .labels,
            ["fast"],
            "CONTAINER_HOST advertised a device label"
        );
        let host = |devices: &DeviceProbes| HostProbes {
            devices: devices.clone(),
            // Warm, so the device verdicts below are what speaks.
            images: [
                ("kvm".into(), warm_verdict()),
                ("plain".into(), warm_verdict()),
            ]
            .into(),
            ..Default::default()
        };
        let (ok_host, bad_host, service_host) = (host(&ok), host(&bad), host(&service));
        // Probe-positive, the generated requirement admits.
        let mut running = vec![];
        assert!(matches!(
            admit(
                &cfg,
                None,
                &mut running,
                &job("kvm", vec!["dev-kvm".into()]),
                1,
                &ok_host
            ),
            Admission::Admitted(_, _)
        ));
        // A failed probe refuses by its own name, label or no label,
        // and inserts no accounting; a required device on a profile
        // that never granted it is a third named outcome.
        for (profile, req, probes, why) in [
            (
                "kvm",
                vec!["dev-kvm".to_string()],
                &bad_host,
                "device-denied",
            ),
            ("kvm", vec![], &bad_host, "device-denied"),
            (
                "plain",
                vec!["dev-kvm".to_string()],
                &ok_host,
                "device-not-granted",
            ),
            ("kvm", vec![], &HostProbes::default(), "device-unprobed"),
            // Known before the claim, so admission refuses it (the
            // refusal report requeues, no attempt consumed) instead
            // of plan burning a could-not-run per routed job.
            (
                "kvm",
                vec!["dev-kvm".to_string()],
                &service_host,
                "device-runtime-service-unproven",
            ),
            (
                "kvm",
                vec![],
                &service_host,
                "device-runtime-service-unproven",
            ),
        ] {
            let mut running = vec![];
            match admit(&cfg, None, &mut running, &job(profile, req), 1, probes) {
                Admission::Refused(e) => assert!(e.starts_with(why), "{profile}: {e}"),
                _ => panic!("{profile} admitted over {why}"),
            }
            assert!(running.is_empty(), "{profile}: accounting inserted");
        }
        // The service refusal is the device profile's alone: a plain
        // profile still admits under CONTAINER_HOST.
        let mut running = vec![];
        assert!(matches!(
            admit(
                &cfg,
                None,
                &mut running,
                &job("plain", vec![]),
                1,
                &service_host
            ),
            Admission::Admitted(_, _)
        ));
    }

    #[test]
    fn identity_admission_refuses_from_the_snapshot_without_accounting() {
        // A box whose subordinate ranges can't cover the mapping
        // refuses at admission, where the refusal report requeues
        // the job and consumes no attempt. Only an admitted job gets
        // accounting, a thread, or a directory, so empty accounting
        // is the whole claim admission can make here. The probe
        // arrives in the snapshot: this test needs no host files,
        // which is also how admission keeps NSS out of its lock.
        let state = cache_state("identity-admission");
        let image = format!("localhost/x@sha256:{}", "a".repeat(64));
        let mut cfg: WorkerConfig = serde_json::from_value(json!({
            "state_dir": state.join("w"), "slots": 2, "cpus": 4,
            "memory_bytes": 1_000_000_000u64, "disk_bytes": 1_000_000_000u64,
            "allowed_submitters": ["me"],
            "profiles": {"build": {"argv": ["/guest"], "classes": ["ci"],
                "executor": {"kind": "podman", "image": image,
                    "identity": {"uid": 0, "gid": 0},
                    "capabilities": ["CHOWN", "SETGID", "SETUID"],
                    "build_mount": true, "writable_rootfs": true}}}}))
        .unwrap();
        let job: Job = serde_json::from_value(json!({
            "schema": "farmd/job/v1", "id": "j1", "sequence": 1, "submitter": "me",
            "body_sha256": "0".repeat(64), "state": "running", "submitted_ms": 0,
            "updated_ms": 0, "attempts": [], "cancel_requested": false, "log_bytes": 0,
            "log_truncated": false, "artifacts": [], "missing_outputs": [],
            "stale_rejections": [], "result_reason": null, "exit_code": null, "progress": null,
            "spec": {"idempotency_key": "k", "label": "k", "class": "ci", "profile": "build",
                "input": {"kind": "none"},
                "resources": {"cpus": 1, "cpu_millicores": 1000, "memory_bytes": 67_108_864u64,
                    "disk_bytes": 33_554_432u64, "exclusive": false},
                "requirements": [], "timeout_secs": 60, "max_attempts": 1, "outputs": []}}))
        .unwrap();
        let gov = governor::test_runtime(&state);
        let probed = |result: Result<executor::IdentitySeen, String>| HostProbes {
            identities: [(65_536, result)].into(),
            ..Default::default()
        };
        let short = probed(Err(
            "identity-subordinate-range: size 65536 needs that many subordinate IDs, the worker has 0 uids and 0 gids".into(),
        ));
        let overlap = probed(Err(
            "identity-subordinate-overlap: subuid range 100000:32768 overlaps an earlier range"
                .into(),
        ));
        // The disposable proof's shape: ranges that cover the size
        // beside a TMPDIR crun can't walk to. That refuses here too,
        // rather than burning an attempt per routed job on a crun
        // exit that reads as the job's own failure.
        let tmpdir = probed(Err(
            "identity-tmpdir-ancestry: \"/home/worker/.private\" is mode 0700, without other-execute"
                .into(),
        ));
        let service = HostProbes {
            container_host: true,
            ..Default::default()
        };
        for (probes, why) in [
            (&short, "identity-subordinate-range"),
            (&overlap, "identity-subordinate-overlap"),
            (&tmpdir, "identity-tmpdir-ancestry"),
            (&HostProbes::default(), "identity-unprobed"),
            // The shape speaks first under a service, whose snapshot
            // deliberately probed nothing.
            (&service, "identity-runtime-service-unproven"),
        ] {
            let mut running = vec![];
            match admit(&cfg, Some(&gov), &mut running, &job, 1, probes) {
                Admission::Refused(e) => assert!(e.starts_with(why), "{why}: {e}"),
                _ => panic!("admitted over {why}"),
            }
            assert!(running.is_empty(), "{why}: accounting inserted");
            assert!(
                !state.join("w/attempts").exists(),
                "{why}: an attempt directory appeared"
            );
        }
        // A veto still outranks the mapping, and a good probe leaves
        // the identity check with nothing to say. Enforcement behind
        // an admitted governed job is the governor suite's proof,
        // not a test runtime with no cgroup.
        std::fs::write(state.join("veto"), "").unwrap();
        cfg.veto_file = Some(state.join("veto"));
        let mut running = vec![];
        match admit(&cfg, Some(&gov), &mut running, &job, 1, &short) {
            Admission::Refused(e) => assert!(e.starts_with("vetoed here"), "{e}"),
            _ => panic!("a vetoed worker admitted"),
        }
        let good = probed(Ok(executor::IdentitySeen {
            uids: 65_536,
            gids: 65_536,
            tmpdir: PathBuf::from("/tmp"),
        }));
        assert!(identity_refusal(&cfg.profiles["build"], true, &good).is_none());
        let _ = std::fs::remove_dir_all(&state);
    }

    #[test]
    fn seccomp_admission_refuses_a_service_without_accounting() {
        let state = cache_state("seccomp-admission");
        let image = format!("localhost/x@sha256:{}", "a".repeat(64));
        let cfg: WorkerConfig = serde_json::from_value(json!({
            "state_dir": state.join("w"), "slots": 2, "cpus": 4,
            "memory_bytes": 1_000_000_000u64, "disk_bytes": 1_000_000_000u64,
            "allowed_submitters": ["me"],
            "profiles": {
                "trace": {"argv": ["/guest"], "classes": ["ci"],
                    "executor": {"kind": "podman", "image": image, "seccomp": "unconfined"}},
                "nest": {"argv": ["/guest"], "classes": ["ci"],
                    "executor": {"kind": "podman", "image": image, "unmask_proc": true}},
                "sys": {"argv": ["/guest"], "classes": ["ci"],
                    "executor": {"kind": "podman", "image": image, "systempaths_unconfined": true}},
                "nested": {"argv": ["/guest"], "classes": ["ci"],
                    "executor": {"kind": "podman", "image": image, "delegated_cgroup": true,
                        "seccomp": "unconfined", "systempaths_unconfined": true}},
                "plain": {"argv": ["/guest"], "classes": ["ci"],
                    "executor": {"kind": "podman", "image": image}}}}))
        .unwrap();
        let job = |profile: &str| -> Job {
            serde_json::from_value(json!({
            "schema": "farmd/job/v1", "id": "j1", "sequence": 1, "submitter": "me",
            "body_sha256": "0".repeat(64), "state": "running", "submitted_ms": 0,
            "updated_ms": 0, "attempts": [], "cancel_requested": false, "log_bytes": 0,
            "log_truncated": false, "artifacts": [], "missing_outputs": [],
            "stale_rejections": [], "result_reason": null, "exit_code": null, "progress": null,
            "spec": {"idempotency_key": "k", "label": "k", "class": "ci", "profile": profile,
                "input": {"kind": "none"},
                "resources": {"cpus": 1, "cpu_millicores": 1000, "memory_bytes": 67_108_864u64,
                    "disk_bytes": 33_554_432u64, "exclusive": false},
                "requirements": [], "timeout_secs": 60, "max_attempts": 1, "outputs": []}}))
            .unwrap()
        };
        let service = HostProbes {
            container_host: true,
            // Only the plain profile is warm: the shape refusals
            // below must speak before an unprobed image would.
            images: [("plain".into(), warm_verdict())].into(),
            ..Default::default()
        };
        let mut running = vec![];
        match admit(&cfg, None, &mut running, &job("trace"), 1, &service) {
            Admission::Refused(e) => {
                assert!(e.starts_with("seccomp-runtime-service-unproven"), "{e}")
            }
            _ => panic!("admitted unconfined under a service"),
        }
        match admit(&cfg, None, &mut running, &job("nest"), 1, &service) {
            Admission::Refused(e) => {
                assert!(e.starts_with("unmask-runtime-service-unproven"), "{e}")
            }
            _ => panic!("admitted unmasked /proc under a service"),
        }
        match admit(&cfg, None, &mut running, &job("sys"), 1, &service) {
            Admission::Refused(e) => {
                assert!(e.starts_with("systempaths-runtime-service-unproven"), "{e}")
            }
            _ => panic!("admitted systempaths under a service"),
        }
        // Delegation reaches admission too: this config has no
        // governor, so the delegated profile refuses by its own name
        // before accounting rather than burning an attempt in plan.
        match admit(
            &cfg,
            None,
            &mut running,
            &job("nested"),
            1,
            &HostProbes::default(),
        ) {
            Admission::Refused(e) => {
                assert!(e.starts_with("delegated-cgroup-ungoverned-unproven"), "{e}")
            }
            _ => panic!("admitted a delegated cgroup without a governor"),
        }
        assert!(running.is_empty());
        assert!(matches!(
            admit(&cfg, None, &mut running, &job("plain"), 1, &service),
            Admission::Admitted(_, _)
        ));
        let _ = std::fs::remove_dir_all(&state);
    }

    #[test]
    fn image_admission_refuses_without_accounting() {
        // The second gate behind the advertisement: this worker's own
        // server won't grant a cold profile, but admission judges
        // the cache again anyway, so a relayed grant can't burn an
        // attempt on an image the store doesn't hold. Only a warm
        // probe admits, the probe's error repeats verbatim, and the
        // profiles with no image question are never judged here.
        let state = cache_state("image-admission");
        let image = format!("localhost/x@sha256:{}", "a".repeat(64));
        let mut cfg: WorkerConfig = serde_json::from_value(json!({
            "state_dir": state.join("w"), "slots": 2, "cpus": 4,
            "memory_bytes": 1_000_000_000u64, "disk_bytes": 1_000_000_000u64,
            "profiles": {
                "boxed": {"argv": ["/guest"], "classes": ["ci"],
                    "executor": {"kind": "podman", "image": image}},
                "twin": {"argv": ["/other"], "classes": ["ci"],
                    "executor": {"kind": "podman", "image": image, "pids": 32}},
                "other": {"argv": ["/guest"], "classes": ["ci"],
                    "executor": {"kind": "docker", "image": image}},
                "plain": {"argv": ["/bin/true"], "classes": ["ci"]},
                "oci": {"argv": ["/guest"], "classes": ["ci"],
                    "executor": {"kind": "oci-runner", "image": image,
                        "binary": "/nonexistent/oci-runner"}}}}))
        .unwrap();
        let job = |profile: &str| -> Job {
            serde_json::from_value(json!({
            "schema": "farmd/job/v1", "id": "j1", "sequence": 1, "submitter": "me",
            "body_sha256": "0".repeat(64), "state": "running", "submitted_ms": 0,
            "updated_ms": 0, "attempts": [], "cancel_requested": false, "log_bytes": 0,
            "log_truncated": false, "artifacts": [], "missing_outputs": [],
            "stale_rejections": [], "result_reason": null, "exit_code": null, "progress": null,
            "spec": {"idempotency_key": "k", "label": "k", "class": "ci", "profile": profile,
                "input": {"kind": "none"},
                "resources": {"cpus": 1, "cpu_millicores": 1000, "memory_bytes": 67_108_864u64,
                    "disk_bytes": 0, "exclusive": false},
                "requirements": [], "timeout_secs": 60, "max_attempts": 1, "outputs": []}}))
            .unwrap()
        };
        let probed = |result: Result<(), String>| HostProbes {
            images: [("boxed".into(), image_verdict(Instant::now(), result))].into(),
            ..Default::default()
        };
        let absent = format!(
            "image-absent: {image} is not in the podman store and farmd never pulls: no such image"
        );
        // Cold, absent-runtime, and unprobed each refuse with no
        // accounting and no attempt directory; a cached error isn't
        // reworded on its way through admission.
        for (probes, why) in [
            (probed(Err(absent.clone())), absent.as_str()),
            (
                probed(Err(
                    "runtime-absent: podman binary \"/nonexistent/podman\": no such file".into(),
                )),
                "runtime-absent: podman binary \"/nonexistent/podman\": no such file",
            ),
            (
                HostProbes::default(),
                "image-unprobed: profile boxed has no cached image probe; refusing rather than guessing",
            ),
        ] {
            let mut running = vec![];
            match admit(&cfg, None, &mut running, &job("boxed"), 1, &probes) {
                Admission::Refused(e) => assert_eq!(e, why),
                _ => panic!("admitted over {why}"),
            }
            assert!(running.is_empty(), "{why}: accounting inserted");
            assert!(
                !state.join("w/attempts").exists(),
                "{why}: an attempt directory appeared"
            );
        }
        // Warm admits. A host profile and the oci-runner carry no
        // probe at all and still admit, because the runner refuses
        // in preflight by its own name rather than as a cold image.
        for (profile, probes) in [
            ("boxed", probed(Ok(()))),
            ("plain", HostProbes::default()),
            ("oci", HostProbes::default()),
        ] {
            let mut running = vec![];
            assert!(
                matches!(
                    admit(&cfg, None, &mut running, &job(profile), 1, &probes),
                    Admission::Admitted(_, _)
                ),
                "{profile} didn't admit"
            );
        }
        // Expiry, on the boundary and in both directions. A verdict
        // exactly as old as the pool's window is still fresh, warm
        // or cold, and a millisecond past it both read stale: the
        // warm one because advertising it forever is the bug, and
        // the cold one because its old error isn't a fact about the
        // store any more. The reader gets the moment, so nothing
        // here sleeps or races the host.
        let observed = Instant::now();
        let stale = format!(
            "readiness-stale: profile boxed has no image verdict inside {}s; refusing rather than trusting the last one anybody left",
            crate::pool::READINESS_STALE_SECS
        );
        assert_eq!(
            IMAGE_VERDICT_MAX_AGE,
            IMAGE_PROBE_CADENCE * 3,
            "the pool's window no longer leaves three cadences of slack"
        );
        for (result, at_window) in [(Ok(()), None), (Err(absent.clone()), Some(absent.clone()))] {
            let images: ImageProbes = [("boxed".into(), image_verdict(observed, result))].into();
            let judge = |now| image_refusal("boxed", &cfg.profiles["boxed"], &images, now);
            assert_eq!(
                judge(observed + IMAGE_VERDICT_MAX_AGE),
                at_window,
                "a verdict exactly at the window expired early"
            );
            assert_eq!(
                judge(observed + IMAGE_VERDICT_MAX_AGE + Duration::from_millis(1)),
                Some(stale.clone())
            );
        }
        // Admission judges that same date itself, so a grant that
        // arrives over a verdict nobody renewed burns no attempt
        // whether the verdict said warm or cold.
        for result in [Ok(()), Err(absent.clone())] {
            let probes = HostProbes {
                images: [("boxed".into(), expired_verdict(result))].into(),
                ..Default::default()
            };
            let mut running = vec![];
            match admit(&cfg, None, &mut running, &job("boxed"), 1, &probes) {
                Admission::Refused(e) => assert_eq!(e, stale),
                _ => panic!("admission trusted an expired verdict"),
            }
            assert!(running.is_empty(), "an expired verdict inserted accounting");
        }
        // A veto still outranks a cold image: fixing the store must
        // not read as fixing why this box takes nothing.
        std::fs::write(state.join("veto"), "").unwrap();
        cfg.veto_file = Some(state.join("veto"));
        let mut running = vec![];
        match admit(
            &cfg,
            None,
            &mut running,
            &job("boxed"),
            1,
            &probed(Err(absent.clone())),
        ) {
            Admission::Refused(e) => assert!(e.starts_with("vetoed here"), "{e}"),
            _ => panic!("a vetoed worker admitted"),
        }
        cfg.veto_file = None;

        // The advertisement keeps every profile and keeps claiming:
        // cold is a per-profile fact the server schedules around,
        // not a worker that goes quiet. The twin's warm verdict is
        // expired, which is the one the advertisement used to
        // publish indefinitely after its probe thread stopped.
        let images: ImageProbes = [
            ("boxed".into(), warm_verdict()),
            ("other".into(), image_verdict(Instant::now(), Err(absent))),
            ("twin".into(), expired_verdict(Ok(()))),
        ]
        .into();
        let ad = advertise_probed(&cfg, &[], None, &[], &BTreeMap::new(), &images, None);
        assert!(ad.can_claim, "a partly cold worker stopped polling");
        assert_eq!(
            ad.profiles
                .iter()
                .map(|p| (p.name.as_str(), p.image_ready))
                .collect::<Vec<_>>(),
            [
                ("boxed", true),
                ("oci", true),
                ("other", false),
                ("plain", true),
                ("twin", false),
            ],
            "expired warm and fresh cold both read cold, host and oci-runner don't"
        );
        validate_ad(&ad).unwrap();

        // One probe per store and digest, however the profiles around
        // them differ, and no group for a profile without an image.
        assert_eq!(
            image_probe_groups(&cfg)
                .iter()
                .map(|(names, _)| names.clone())
                .collect::<Vec<_>>(),
            [
                vec!["boxed".to_string(), "twin".into()],
                vec!["other".into()]
            ]
        );
        // A preflight correction outlives a probe that started before
        // it, for that profile alone; a round that starts after the
        // correction speaks normally again.
        let mut cache = ImageCache::default();
        let before = Instant::now();
        let corrected_at = before + Duration::from_millis(1);
        cache.record(&["boxed".into()], before, &Ok(()));
        cache.correct(
            "boxed",
            corrected_at,
            "image-absent: gone since the probe".into(),
        );
        cache.record(&["boxed".into(), "twin".into()], before, &Ok(()));
        assert_eq!(
            cache.results.get("boxed").map(|v| &v.result),
            Some(&Err("image-absent: gone since the probe".to_string())),
            "an in-flight probe overwrote the correction"
        );
        assert_eq!(
            cache.results["boxed"].observed, corrected_at,
            "the in-flight probe re-dated the correction it couldn't overwrite"
        );
        assert_eq!(cache.results.get("twin").map(|v| &v.result), Some(&Ok(())));
        assert_eq!(cache.results["twin"].observed, before);
        cache.record(
            &["boxed".into()],
            corrected_at + Duration::from_millis(1),
            &Ok(()),
        );
        assert_eq!(cache.results.get("boxed").map(|v| &v.result), Some(&Ok(())));
        // The correction itself reaches every profile sharing the
        // probe, and no other store.
        correct_image_profiles(
            &cfg,
            &mut cache,
            &cfg.profiles["boxed"],
            "image-absent: gone",
        );
        assert_eq!(
            cache.results.get("twin").map(|v| &v.result),
            Some(&Err("image-absent: gone".to_string()))
        );
        assert!(!cache.results.contains_key("other"));
        // A correction expires like anything else, and both siblings
        // wear its one date. Past the window the profile reads stale
        // rather than repeating the correction forever, which is
        // still cold where the probe thread never came back.
        let corrected_at = cache.results["twin"].observed;
        assert_eq!(cache.results["boxed"].observed, corrected_at);
        let judge = |now| image_refusal("boxed", &cfg.profiles["boxed"], &cache.results, now);
        assert_eq!(
            judge(corrected_at + IMAGE_VERDICT_MAX_AGE),
            Some("image-absent: gone".into())
        );
        assert_eq!(
            judge(corrected_at + IMAGE_VERDICT_MAX_AGE + Duration::from_millis(1)),
            Some(stale)
        );
        // Admission reads that correction even when the snapshot
        // that advertised still says warm, because the poll loop
        // refreshes the images at grant time. The correction can
        // land while a claim is in flight — a peer's preflight, or
        // a background round — and judging the grant against the
        // older copy admitted work over a fact the worker held.
        let mut snapshot = probed(Ok(()));
        let mut running = vec![];
        assert!(matches!(
            admit(&cfg, None, &mut running, &job("boxed"), 1, &snapshot),
            Admission::Admitted(_, _)
        ));
        refresh_images(&mut snapshot, &Mutex::new(cache));
        let mut running = vec![];
        match admit(&cfg, None, &mut running, &job("boxed"), 1, &snapshot) {
            Admission::Refused(e) => assert_eq!(e, "image-absent: gone"),
            _ => panic!("admission trusted the advertisement's snapshot"),
        }
        assert!(running.is_empty(), "a refused grant inserted accounting");
        let _ = std::fs::remove_dir_all(&state);
    }

    /// Two profiles sharing one probe key, a second store, an
    /// unprobed image, and host work: every shape the gate tells
    /// apart.
    fn image_gate_cfg() -> Arc<WorkerConfig> {
        let image = format!("localhost/x@sha256:{}", "a".repeat(64));
        Arc::new(
            serde_json::from_value::<WorkerConfig>(json!({
                "state_dir": "/tmp/farmd-image-gate-test", "slots": 4, "cpus": 4,
                "memory_bytes": 1_000_000_000u64, "disk_bytes": 1_000_000_000u64,
                "profiles": {
                    "boxed": {"argv": ["/guest"], "classes": ["ci"],
                        "executor": {"kind": "podman", "image": image}},
                    "twin": {"argv": ["/other"], "classes": ["ci"],
                        "executor": {"kind": "podman", "image": image, "pids": 32}},
                    "other": {"argv": ["/guest"], "classes": ["ci"],
                        "executor": {"kind": "docker", "image": image}},
                    "unseen": {"argv": ["/guest"], "classes": ["ci"],
                        "executor": {"kind": "podman",
                            "image": format!("localhost/y@sha256:{}", "b".repeat(64))}},
                    "plain": {"argv": ["/bin/true"], "classes": ["ci"]}}}))
            .unwrap(),
        )
    }

    /// One job through the gate with its phases injected, labelled.
    /// The phases carry no plan here, since what the gate promises
    /// is when each one runs and what its error does, not what a
    /// real preflight finds; the executor's own test drives the
    /// real phases and their custody.
    fn gated(
        cfg: &WorkerConfig,
        cache: &Mutex<ImageCache>,
        gates: &ImageGates,
        name: &str,
        check: impl FnOnce() -> Result<(), String>,
        preflight: impl FnOnce() -> Result<(), String>,
        finish: impl FnOnce() -> Result<(), String>,
    ) -> String {
        match plan_through_image_gate(
            cfg,
            cache,
            gates,
            name,
            &cfg.profiles[name],
            check,
            |()| preflight(),
            |()| finish(),
        ) {
            GatedPlan::Planned(()) => "planned".into(),
            GatedPlan::Refused(e) => format!("refused:{e}"),
            GatedPlan::Failed(e) => format!("failed:{e}"),
        }
    }

    /// A job whose check and finish both pass, for the cases where
    /// preflight and the cache are the whole question.
    fn gated_preflight(
        cfg: &WorkerConfig,
        cache: &Mutex<ImageCache>,
        gates: &ImageGates,
        name: &str,
        preflight: impl FnOnce() -> Result<(), String>,
    ) -> String {
        gated(cfg, cache, gates, name, || Ok(()), preflight, || Ok(()))
    }

    #[test]
    fn a_flipped_image_costs_one_preflight_and_refuses_the_jobs_behind_it() {
        // Jobs claimed while an image read warm set up in parallel,
        // so a fresh recheck before preflight wouldn't bound
        // anything on its own: two jobs can read a warm cache
        // together and both learn the truth in preflight. The gate
        // makes the recheck, preflight, and its correction one
        // stretch per probe key, which this drives with channels
        // rather than sleeps — the first preflight is held open
        // while a sibling job arrives, and another store's job has
        // to finish in that window.
        let cfg = image_gate_cfg();
        let mut settled = ImageCache::default();
        settled.record(
            &["boxed".into(), "twin".into(), "other".into()],
            Instant::now(),
            &Ok(()),
        );
        let cache = Arc::new(Mutex::new(settled));
        let gates: Arc<ImageGates> = Arc::new(Mutex::new(BTreeMap::new()));
        let absent = "image-absent: the digest left since the probe".to_string();
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let first = {
            let (cfg, cache, gates, absent) =
                (cfg.clone(), cache.clone(), gates.clone(), absent.clone());
            std::thread::spawn(move || {
                gated(
                    &cfg,
                    &cache,
                    &gates,
                    "boxed",
                    || Ok(()),
                    || {
                        let _ = entered_tx.send(());
                        let _ = release_rx.recv();
                        Err(absent)
                    },
                    || panic!("a failed preflight still finished the plan"),
                )
            })
        };
        entered_rx
            .recv_timeout(Duration::from_secs(30))
            .expect("the first preflight never started");
        // The sibling arrives while that preflight is still open.
        // Its check runs straight away, since no gate is held over
        // it, but its own preflight must never run, whenever it
        // reaches the gate.
        let sibling_preflighted = Arc::new(AtomicBool::new(false));
        let (checked_tx, checked_rx) = std::sync::mpsc::channel();
        let sibling = {
            let (cfg, cache, gates, preflighted) = (
                cfg.clone(),
                cache.clone(),
                gates.clone(),
                sibling_preflighted.clone(),
            );
            std::thread::spawn(move || {
                gated(
                    &cfg,
                    &cache,
                    &gates,
                    "twin",
                    || {
                        let _ = checked_tx.send(());
                        Ok(())
                    },
                    || {
                        preflighted.store(true, Ordering::SeqCst);
                        Ok(())
                    },
                    || Ok(()),
                )
            })
        };
        checked_rx
            .recv_timeout(Duration::from_secs(30))
            .expect("the sibling's check waited on the first job's gate");
        // A different store doesn't wait on this one's gate.
        let (other_tx, other_rx) = std::sync::mpsc::channel();
        {
            let (cfg, cache, gates) = (cfg.clone(), cache.clone(), gates.clone());
            std::thread::spawn(move || {
                let _ = other_tx.send(gated_preflight(&cfg, &cache, &gates, "other", || Ok(())));
            });
        }
        assert_eq!(
            other_rx
                .recv_timeout(Duration::from_secs(30))
                .expect("another store waited on this image's gate"),
            "planned"
        );
        release_tx.send(()).unwrap();
        assert_eq!(first.join().unwrap(), format!("failed:{absent}"));
        assert_eq!(
            sibling.join().unwrap(),
            format!("refused:{absent}"),
            "the sibling paid for a correction the worker already held"
        );
        assert!(
            !sibling_preflighted.load(Ordering::SeqCst),
            "a refused job still ran preflight"
        );
        // And it stays refused for the next job on either profile,
        // until a background round that started after the correction
        // says otherwise.
        for name in ["boxed", "twin"] {
            assert_eq!(
                gated_preflight(&cfg, &cache, &gates, name, || {
                    panic!("{name} preflighted over a cold cache")
                }),
                format!("refused:{absent}")
            );
        }
        // Policy isn't a fact about a digest, so a rootful runtime
        // fails the job that met it and leaves the cache warm for
        // the next one.
        assert_eq!(
            gated_preflight(&cfg, &cache, &gates, "other", || {
                Err("runtime-rootful: docker is not rootless".into())
            }),
            "failed:runtime-rootful: docker is not rootless"
        );
        assert_eq!(
            gated_preflight(&cfg, &cache, &gates, "other", || Ok(())),
            "planned"
        );
        // No probe yet refuses rather than guessing, and host work
        // has no image question to take a gate for.
        assert_eq!(
            gated_preflight(&cfg, &cache, &gates, "unseen", || {
                panic!("an unprobed image preflighted")
            }),
            "refused:image-unprobed: profile unseen has no cached image probe; \
             refusing rather than guessing"
        );
        // An expired warm verdict is the execute thread's problem
        // twice over, because setup can run for minutes after
        // admission believed it. The look at the thread's start and
        // the recheck inside the gate ask the same question, and
        // both refuse it without running preflight, so the job
        // requeues with its attempt whole rather than paying a
        // could-not-run for a probe thread that stopped.
        lock_recover(&cache).record(
            &["unseen".into()],
            Instant::now() - IMAGE_VERDICT_MAX_AGE - Duration::from_secs(1),
            &Ok(()),
        );
        let stale = fresh_image_refusal(&cache, "unseen", &cfg.profiles["unseen"])
            .expect("the execute thread trusted an expired warm verdict");
        assert!(
            stale.starts_with("readiness-stale: profile unseen"),
            "{stale}"
        );
        assert_eq!(
            gated_preflight(&cfg, &cache, &gates, "unseen", || {
                panic!("an expired image preflighted")
            }),
            format!("refused:{stale}")
        );
        assert_eq!(
            gated_preflight(&cfg, &cache, &gates, "plain", || Ok(())),
            "planned"
        );
    }

    #[test]
    fn a_wedged_finish_holds_only_its_own_job() {
        // The finish has no deadline anybody can impose, since an
        // NSS lookup, a device open, and a custody write into a
        // hung filesystem all answer when they answer. Holding the
        // whole plan under the gate meant one such attempt stalled
        // every slot on its image behind a warm cache, indefinitely.
        // This chains on events rather than timing anything: the
        // wedged phase announces itself and then waits, the sibling
        // has to plan whole in that window, and only then does the
        // test release the first job. A gate that still covered the
        // phase couldn't get the sibling through at all.
        let cfg = image_gate_cfg();
        let mut settled = ImageCache::default();
        settled.record(&["boxed".into(), "twin".into()], Instant::now(), &Ok(()));
        let cache = Arc::new(Mutex::new(settled));
        let gates: Arc<ImageGates> = Arc::new(Mutex::new(BTreeMap::new()));
        // The sibling, whole, on the profile that shares the wedged
        // job's probe key. It runs on its own thread so a gate that
        // wrongly holds it fails this test at the timeout instead
        // of hanging the suite.
        let sibling_plans = |window: &str| {
            let (tx, rx) = std::sync::mpsc::channel();
            let (cfg, cache, gates) = (cfg.clone(), cache.clone(), gates.clone());
            std::thread::spawn(move || {
                let _ = tx.send(gated(
                    &cfg,
                    &cache,
                    &gates,
                    "twin",
                    || Ok(()),
                    || Ok(()),
                    || Ok(()),
                ));
            });
            assert_eq!(
                rx.recv_timeout(Duration::from_secs(30))
                    .unwrap_or_else(|_| panic!("the sibling waited out {window}")),
                "planned",
                "{window}"
            );
        };
        // A finish wedged in the identity probe, which is where the
        // unbounded lookup lives. Its error still belongs to it
        // when it finally answers, and it isn't a store verdict, so
        // the next job on the image plans too.
        let identity = "identity-tmpdir-ancestry: a mode-700 ancestor".to_string();
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let wedged = {
            let (cfg, cache, gates, identity) =
                (cfg.clone(), cache.clone(), gates.clone(), identity.clone());
            std::thread::spawn(move || {
                gated(
                    &cfg,
                    &cache,
                    &gates,
                    "boxed",
                    || Ok(()),
                    || Ok(()),
                    || {
                        let _ = entered_tx.send(());
                        let _ = release_rx.recv();
                        Err(identity)
                    },
                )
            })
        };
        entered_rx
            .recv_timeout(Duration::from_secs(30))
            .expect("the first finish never started");
        sibling_plans("a wedged identity probe");
        release_tx.send(()).unwrap();
        assert_eq!(wedged.join().unwrap(), format!("failed:{identity}"));
        assert_eq!(
            gated_preflight(&cfg, &cache, &gates, "boxed", || Ok(())),
            "planned",
            "an identity failure corrected the image cache"
        );
        // The same shape in front of the gate. The real check
        // touches nothing external and can't wedge, but it runs
        // before the gate is taken all the same, and this is what
        // proves the order rather than the comment.
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let wedged = {
            let (cfg, cache, gates) = (cfg.clone(), cache.clone(), gates.clone());
            std::thread::spawn(move || {
                gated(
                    &cfg,
                    &cache,
                    &gates,
                    "boxed",
                    || {
                        let _ = entered_tx.send(());
                        let _ = release_rx.recv();
                        Ok(())
                    },
                    || Ok(()),
                    || Ok(()),
                )
            })
        };
        entered_rx
            .recv_timeout(Duration::from_secs(30))
            .expect("the first check never started");
        sibling_plans("a wedged check");
        release_tx.send(()).unwrap();
        assert_eq!(wedged.join().unwrap(), "planned");
    }

    #[test]
    fn the_phases_keep_their_order_and_only_preflight_corrects() {
        // Which name a doubly-broken job gets, phase by phase. The
        // check speaks first now, deliberately: it runs in front of
        // the gate, so an unproven shape on an image that flipped
        // during setup names the job's own fault where it once got
        // an attempt-free refusal, and waiting for the digest
        // wouldn't have fixed the shape anyway. Past that, every
        // priority is where the whole plan left it, and the phases
        // a failure skips really don't run — preflight never sees a
        // cold cache, and custody never follows a failed preflight.
        let cfg = image_gate_cfg();
        let absent = "image-absent: the digest left since the probe".to_string();
        let mut settled = ImageCache::default();
        settled.record(
            &["boxed".into(), "twin".into()],
            Instant::now(),
            &Err(absent.clone()),
        );
        settled.record(&["other".into(), "unseen".into()], Instant::now(), &Ok(()));
        let cache = Arc::new(Mutex::new(settled));
        let gates: Arc<ImageGates> = Arc::new(Mutex::new(BTreeMap::new()));
        let shape =
            "seccomp-network-unproven: network \"egress\" (only network none may drop the filter)";
        assert_eq!(
            gated(
                &cfg,
                &cache,
                &gates,
                "boxed",
                || Err(shape.into()),
                || panic!("a failed check still preflighted"),
                || panic!("a failed check still finished"),
            ),
            format!("failed:{shape}"),
            "the cold cache outranked the job's own shape"
        );
        assert_eq!(
            gated(
                &cfg,
                &cache,
                &gates,
                "boxed",
                || Ok(()),
                || panic!("a cold cache still preflighted"),
                || panic!("a refusal still finished"),
            ),
            format!("refused:{absent}")
        );
        // Preflight's image error beats anything the finish would
        // have found, and it's the one error that corrects: the
        // next job on that store refuses without preflighting.
        assert_eq!(
            gated(
                &cfg,
                &cache,
                &gates,
                "other",
                || Ok(()),
                || Err(absent.clone()),
                || panic!("a failed preflight still finished"),
            ),
            format!("failed:{absent}")
        );
        assert_eq!(
            gated_preflight(&cfg, &cache, &gates, "other", || {
                panic!("the correction didn't reach the next job")
            }),
            format!("refused:{absent}")
        );
        // Nothing the finish meets corrects the cache. A missing
        // device and a closed temp directory aren't store facts,
        // and neither is a per-attempt hooks pin, even though that
        // one borrows the probe's own vocabulary: recording it
        // would refuse every sibling over this attempt's paths.
        for why in [
            "device-absent: /dev/kvm (errno 2)",
            "identity-subordinate-range: size 65536 needs that many subordinate IDs",
            "runtime-endpoint-pin: hooks path isn't TOML-safe",
            "container-path-unmountable: attempt path contains ':' or ','",
        ] {
            assert_eq!(
                gated(
                    &cfg,
                    &cache,
                    &gates,
                    "unseen",
                    || Ok(()),
                    || Ok(()),
                    || Err(why.into())
                ),
                format!("failed:{why}")
            );
            assert_eq!(
                gated_preflight(&cfg, &cache, &gates, "unseen", || Ok(())),
                "planned",
                "{why} corrected the image cache"
            );
        }
        // Host work takes no gate and still runs its phases in
        // order, so a refusal the cache can't make doesn't turn
        // into a phase nobody checked.
        assert_eq!(
            gated(
                &cfg,
                &cache,
                &gates,
                "plain",
                || Err(shape.into()),
                || panic!("a failed host check still preflighted"),
                || panic!("a failed host check still finished"),
            ),
            format!("failed:{shape}")
        );
    }

    #[test]
    fn a_wedged_image_group_holds_only_its_own_profiles() {
        // Event-chained rather than timed, as the pool sweep's test
        // is, so a hot host can't reorder it: the slow group
        // announces itself and then waits, the fast group answers
        // only once that announcement arrives, and the test releases
        // the slow one only after the fast verdict is in the cache.
        // A sequential round can't get there at all, since the slow
        // group comes first, and a round that published at its end
        // couldn't show the fast verdict beside the slow profile's
        // older one. A third group panics, because one bad probe
        // shouldn't cost its neighbours their renewals either.
        assert_eq!(IMAGE_PROBE_PARALLELISM, 64, "the configured profile cap");
        let earlier = Instant::now() - Duration::from_secs(60);
        let mut settled = ImageCache::default();
        settled.record(&["slow".into(), "twin".into()], earlier, &Ok(()));
        settled.record(
            &["fast".into()],
            earlier,
            &Err("image-absent: an earlier round".into()),
        );
        let cache = Arc::new(Mutex::new(settled));
        let (started_tx, started_rx) = std::sync::mpsc::channel::<()>();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let (recorded_tx, recorded_rx) = std::sync::mpsc::channel::<Vec<String>>();
        let round = {
            let cache = cache.clone();
            std::thread::spawn(move || {
                // Channel ends behind locks, since a round's workers
                // share both callbacks.
                let started_tx = Mutex::new(started_tx);
                let started_rx = Mutex::new(started_rx);
                let release_rx = Mutex::new(release_rx);
                let recorded_tx = Mutex::new(recorded_tx);
                let groups = vec![
                    (vec!["slow".to_string(), "twin".into()], "slow"),
                    (vec!["fast".into()], "fast"),
                    (vec!["panics".into()], "panics"),
                ];
                probe_image_round(
                    &groups,
                    |group| match *group {
                        "slow" => {
                            let _ = started_tx.lock().unwrap().send(());
                            release_rx
                                .lock()
                                .unwrap()
                                .recv_timeout(Duration::from_secs(30))
                                .expect("the slow group was never released");
                            Ok(())
                        }
                        "fast" => {
                            started_rx
                                .lock()
                                .unwrap()
                                .recv_timeout(Duration::from_secs(30))
                                .expect("the slow group never started beside the fast one");
                            Ok(())
                        }
                        _ => panic!("the probe itself panics"),
                    },
                    |names, started, result| {
                        lock_recover(&cache).record(names, started, result);
                        let _ = recorded_tx.lock().unwrap().send(names.to_vec());
                    },
                );
            })
        };
        // The panicking group may land either side of the fast one;
        // what can't land yet is the slow group, which nobody has
        // released.
        loop {
            let names = recorded_rx
                .recv_timeout(Duration::from_secs(30))
                .expect("the fast group never landed beside the wedged one");
            if names == ["fast".to_string()] {
                break;
            }
            assert_ne!(
                names.first().map(String::as_str),
                Some("slow"),
                "the held group landed before anybody released it"
            );
        }
        {
            let mut cache = lock_recover(&cache);
            assert_eq!(cache.results["fast"].result, Ok(()));
            assert!(cache.results["fast"].observed > earlier);
            assert_eq!(
                cache.results["slow"].observed, earlier,
                "the wedged profile lost its older verdict while its neighbour landed"
            );
            // A job's preflight corrects the slow profile while its
            // probe is still out. The probe judged an older store,
            // so its warm answer may not write back over this when
            // it finally arrives.
            cache.correct(
                "slow",
                Instant::now(),
                "image-absent: corrected while its probe was out".into(),
            );
        }
        release_tx.send(()).unwrap();
        round.join().unwrap();
        let cache = lock_recover(&cache);
        assert_eq!(
            cache.results["slow"].result,
            Err("image-absent: corrected while its probe was out".into()),
            "an in-flight parallel probe overwrote the correction"
        );
        assert_eq!(cache.results["twin"].result, Ok(()));
        assert!(cache.results["twin"].observed > earlier);
        assert!(
            cache.results["twin"].observed <= cache.results["slow"].observed,
            "the slow verdict wears its arrival rather than its probe start"
        );
        assert!(
            matches!(&cache.results["panics"].result,
                Err(e) if e.starts_with("image-probe-panicked:")),
            "{:?}",
            cache.results["panics"].result
        );
    }

    #[test]
    fn build_mount_admission_refuses_a_swallowed_payload_without_accounting() {
        // #3112 farmd-executor-idmap: /build keeps a heap-and-init
        // reserve back from the payload, and whether a declaration
        // leaves a usable tree past it depends on the worker. A
        // governed payload loses the runtime reserve first, so the
        // same 256 MiB job this worker refuses by name, for the
        // server to requeue, admits ungoverned where the whole
        // declaration is payload. Plan rechecks as could-not-run;
        // nothing here burns an attempt to learn it.
        let state = cache_state("build-reserve-admission");
        let image = format!("localhost/x@sha256:{}", "a".repeat(64));
        let cfg: WorkerConfig = serde_json::from_value(json!({
            "state_dir": state.join("w"), "slots": 2, "cpus": 4,
            "memory_bytes": 1_000_000_000u64, "disk_bytes": 1_000_000_000u64,
            "profiles": {
                "build": {"argv": ["/guest"], "classes": ["ci"],
                    "executor": {"kind": "podman", "image": image,
                        "build_mount": true}},
                "plain": {"argv": ["/guest"], "classes": ["ci"],
                    "executor": {"kind": "podman", "image": image}}}}))
        .unwrap();
        let job = |id: &str, profile: &str, memory: u64| -> Job {
            serde_json::from_value(json!({
                "schema": "farmd/job/v1", "id": id, "sequence": 1, "submitter": "me",
                "body_sha256": "0".repeat(64), "state": "running", "submitted_ms": 0,
                "updated_ms": 0, "attempts": [], "cancel_requested": false, "log_bytes": 0,
                "log_truncated": false, "artifacts": [], "missing_outputs": [],
                "stale_rejections": [], "result_reason": null, "exit_code": null, "progress": null,
                "spec": {"idempotency_key": id, "label": id, "class": "ci", "profile": profile,
                    "input": {"kind": "none"},
                    "resources": {"cpus": 1, "cpu_millicores": 1000, "memory_bytes": memory,
                        "disk_bytes": 33_554_432u64, "exclusive": false},
                    "requirements": [], "timeout_secs": 60, "max_attempts": 1, "outputs": []}}))
            .unwrap()
        };
        let gov = governor::test_runtime(&state);
        let host = HostProbes {
            images: [
                ("build".into(), warm_verdict()),
                ("plain".into(), warm_verdict()),
            ]
            .into(),
            ..Default::default()
        };
        // Governed, 256 MiB declared is a 128 MiB payload: the
        // reserve floor alone would take it whole.
        let mut running = vec![];
        match admit(
            &cfg,
            Some(&gov),
            &mut running,
            &job("j1", "build", 256 << 20),
            1,
            &host,
        ) {
            Admission::Refused(e) => {
                assert!(e.starts_with("build-mount-memory-under-reserve:"), "{e}")
            }
            _ => panic!("a governed worker admitted a swallowed payload"),
        }
        assert!(running.is_empty(), "accounting inserted for a refusal");
        assert!(
            !state.join("w/attempts").exists(),
            "an attempt directory appeared"
        );
        // The same declaration ungoverned, and a plain profile at a
        // size no build mount would accept: the reserve is the
        // mount's alone.
        for (id, profile, memory) in [
            ("j1", "build", 256 << 20),
            ("j2", "build", 160 << 20),
            ("j3", "plain", 64 << 20),
        ] {
            let mut running = vec![];
            assert!(
                matches!(
                    admit(
                        &cfg,
                        None,
                        &mut running,
                        &job(id, profile, memory),
                        1,
                        &host
                    ),
                    Admission::Admitted(_, _)
                ),
                "{profile} at {memory} didn't admit ungoverned"
            );
        }
        // One byte under the smallest ungoverned payload refuses.
        let mut running = vec![];
        match admit(
            &cfg,
            None,
            &mut running,
            &job("j4", "build", (160 << 20) - 1),
            1,
            &host,
        ) {
            Admission::Refused(e) => {
                assert!(e.starts_with("build-mount-memory-under-reserve:"), "{e}")
            }
            _ => panic!("admitted a byte under the minimum payload"),
        }
        assert!(running.is_empty());
        let _ = std::fs::remove_dir_all(&state);
    }

    #[test]
    fn an_image_store_may_not_overlap_a_reaped_or_reserved_tree() {
        let dir = cache_state("tier-overlap");
        let state = dir.join("state");
        std::fs::create_dir_all(state.join("attempts")).unwrap();
        let image = format!("x/y@sha256:{}", "a".repeat(64));
        let boxed = |root: &Path| {
            json!({"argv": ["/bin/true"], "classes": ["ci"],
                "executor": {"kind": "podman", "image": image.clone(), "storage_root": root}})
        };
        let load = |profiles: serde_json::Value| {
            let f = dir.join("worker.json");
            std::fs::write(
                &f,
                json!({"state_dir": state, "slots": 1, "cpus": 1,
                    "memory_bytes": 1000, "disk_bytes": 1000, "profiles": profiles})
                .to_string(),
            )
            .unwrap();
            load_config(&f)
        };
        // A symlink onto attempts/ is judged where it lands, and a
        // dangling one refuses rather than reading as a missing tree.
        let alias = dir.join("alias");
        std::os::unix::fs::symlink(state.join("attempts"), &alias).unwrap();
        let dangling = dir.join("dangling");
        std::os::unix::fs::symlink(state.join("attempts/podman"), &dangling).unwrap();
        for (root, why) in [
            (state.join("attempts/podman"), "attempts tree"),
            (state.join("attempts"), "attempts tree"),
            // The cache is off in this config; the tree is still its.
            (state.join("bundles/podman"), "bundles tree"),
            (state.clone(), "attempts tree"),
            (dir.clone(), "attempts tree"),
            (state.join("missing/../attempts/podman"), "attempts tree"),
            (alias.join("podman"), "attempts tree"),
        ] {
            let err = load(json!({"a": boxed(&root)})).unwrap_err();
            assert!(
                err.starts_with("storage-tier-overlap: profile a ") && err.contains(why),
                "{root:?}: {err}"
            );
        }
        let err = load(json!({"a": boxed(&dangling)})).unwrap_err();
        assert!(err.starts_with("storage-tier-unresolvable:"), "{err}");
        // Only NotFound is plain missing. A file where a directory
        // should be (ENOTDIR) and a symlink hidden under a no-execute
        // directory (EACCES, pointing at attempts/) refuse by name
        // rather than resolving as innocent lexical siblings.
        let plain = dir.join("plain");
        std::fs::write(&plain, "").unwrap();
        let err = load(json!({"a": boxed(&plain.join("podman"))})).unwrap_err();
        assert!(err.starts_with("storage-tier-unresolvable:"), "{err}");
        // SAFETY: geteuid has no preconditions and cannot fail.
        if unsafe { libc::geteuid() } != 0 {
            use std::os::unix::fs::PermissionsExt;
            let locked = dir.join("locked");
            std::fs::create_dir_all(&locked).unwrap();
            std::os::unix::fs::symlink(state.join("attempts"), locked.join("hidden")).unwrap();
            std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
            let outcome = load(json!({"a": boxed(&locked.join("hidden/podman"))}));
            std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
            let err = outcome.unwrap_err();
            assert!(err.starts_with("storage-tier-unresolvable:"), "{err}");
        }
        // Distinct stores, one inside the other.
        let err = load(json!({"a": boxed(&dir.join("store")),
            "b": boxed(&dir.join("store/inner"))}))
        .unwrap_err();
        assert!(
            err.starts_with("storage-tier-overlap:") && err.contains("one inside the other"),
            "{err}"
        );
        // What stays ordinary: a sibling under state_dir shared under
        // two spellings of exactly one store, and a name that merely
        // has attempts as a prefix.
        let store = state.join("podman");
        std::fs::create_dir_all(&store).unwrap();
        let shared = dir.join("shared");
        std::os::unix::fs::symlink(&store, &shared).unwrap();
        load(json!({"a": boxed(&store), "b": boxed(&shared),
            "c": boxed(&state.join("attempts2"))}))
        .unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn attempts_and_bundles_may_not_be_one_tree() {
        let dir = cache_state("tier-alias");
        // Host-only and cache off: no configured store, and bundles/
        // is still the bundle cache's tree.
        let load = |state: &Path| {
            let f = dir.join("worker.json");
            std::fs::write(
                &f,
                json!({"state_dir": state, "slots": 1, "cpus": 1,
                    "memory_bytes": 1000, "disk_bytes": 1000,
                    "profiles": {"h": {"argv": ["/bin/true"], "classes": ["ci"]}}})
                .to_string(),
            )
            .unwrap();
            load_config(&f)
        };
        let state = |name: &str| {
            let s = dir.join(name);
            std::fs::create_dir_all(&s).unwrap();
            s
        };
        let mut bad = Vec::new();
        // One tree under both names.
        let s = state("equal");
        std::fs::create_dir_all(s.join("bundles")).unwrap();
        std::os::unix::fs::symlink(s.join("bundles"), s.join("attempts")).unwrap();
        bad.push(s);
        // Attempts inside bundles, and bundles inside attempts.
        let s = state("attempts-in-bundles");
        std::fs::create_dir_all(s.join("bundles/inner")).unwrap();
        std::os::unix::fs::symlink(s.join("bundles/inner"), s.join("attempts")).unwrap();
        bad.push(s);
        let s = state("bundles-in-attempts");
        std::fs::create_dir_all(s.join("attempts/inner")).unwrap();
        std::os::unix::fs::symlink(s.join("attempts/inner"), s.join("bundles")).unwrap();
        bad.push(s);
        // Attempts over state_dir itself, bundles not yet created:
        // retention's children would include the bundle tree.
        let s = state("attempts-over-state");
        std::os::unix::fs::symlink(&s, s.join("attempts")).unwrap();
        bad.push(s);
        for s in &bad {
            let err = load(s).unwrap_err();
            assert!(
                err.starts_with("storage-tier-overlap: attempts ")
                    && err.contains("overlapping bundles "),
                "{s:?}: {err}"
            );
        }
        // What stays ordinary: a state_dir that does not exist yet,
        // and attempts symlinked to a separate scratch tree.
        load(&dir.join("missing")).unwrap();
        let s = state("scratch");
        let elsewhere = dir.join("elsewhere");
        std::fs::create_dir_all(&elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, s.join("attempts")).unwrap();
        load(&s).unwrap();
        // An unresolvable tree with no store to judge proves no
        // overlap, so it keeps doctor's unreadable finding and the
        // worker's startup proofs instead of failing the load.
        let s = state("loop");
        std::fs::create_dir_all(s.join("attempts")).unwrap();
        std::os::unix::fs::symlink(s.join("bundles"), s.join("bundles")).unwrap();
        load(&s).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn identity_config_needs_a_governor_and_named_submitters() {
        let state = cache_state("identity-config");
        let image = format!("localhost/x@sha256:{}", "a".repeat(64));
        let write = |governor: bool, allowed: Vec<&str>| {
            let f = state.join("worker.json");
            let mut cfg = json!({"state_dir": state.join("w"), "slots": 1, "cpus": 4,
                "memory_bytes": 1_000_000_000u64, "disk_bytes": 1_000_000_000u64,
                "allowed_submitters": allowed,
                "profiles": {"build": {"argv": ["/guest"], "classes": ["ci"],
                    "executor": {"kind": "podman", "image": image, "pids": 128,
                        "identity": {"uid": 0, "gid": 0},
                        "capabilities": ["CHOWN", "SETGID", "SETUID"],
                        "build_mount": true, "writable_rootfs": true}}}});
            if governor {
                cfg["governor"] = json!({"profile": "devserver",
                    "disk_quota": "ext4-image"});
            }
            std::fs::write(&f, cfg.to_string()).unwrap();
            f
        };
        let cfg = load_config(&write(true, vec!["me"])).unwrap();
        let ex = &cfg.profiles["build"].executor;
        assert_eq!(ex.identity.as_ref().unwrap().size, 65_536, "size defaults");
        assert!(ex.build_mount && ex.writable_rootfs);
        let e = load_config(&write(true, vec![])).unwrap_err();
        assert!(e.starts_with("identity-trusted-submitters-required"), "{e}");
        let e = load_config(&write(false, vec!["me"])).unwrap_err();
        assert!(e.starts_with("identity-ungoverned-unproven"), "{e}");
        let _ = std::fs::remove_dir_all(&state);
    }
    #[test]
    fn a_limited_submitter_gets_what_the_owner_allows_and_no_more() {
        let state = cache_state("submitter-limits");
        let base = json!({"state_dir": state.join("w"), "slots": 5, "cpus": 64,
            "memory_bytes": 200_000_000_000u64, "disk_bytes": 200_000_000_000u64,
            "allowed_submitters": ["me", "guest"],
            "submitter_limits": {"guest": {"classes": ["ci"], "profiles": ["check"],
                "cpu_millicores": 32_000, "memory_bytes": 40_000_000_000u64,
                "timeout_secs": 3600, "jobs": 1}},
            "profiles": {
                "check": {"argv": ["/guest"], "classes": ["ci", "batch"]},
                "train": {"argv": ["/guest"], "classes": ["ci", "batch"]}}});
        let load = |v: &serde_json::Value| {
            let f = state.join("worker.json");
            std::fs::write(&f, v.to_string()).unwrap();
            load_config(&f)
        };
        let cfg = load(&base).unwrap();
        let job = |id: &str, who: &str, change: serde_json::Value| -> Job {
            let mut spec = json!({"idempotency_key": id, "label": id, "class": "ci",
                "profile": "check", "input": {"kind": "none"},
                "resources": {"cpus": 32, "memory_bytes": 40_000_000_000u64,
                    "disk_bytes": 0, "exclusive": false},
                "requirements": [], "timeout_secs": 3600, "max_attempts": 1, "outputs": []});
            for (k, v) in change.as_object().unwrap() {
                match k.as_str() {
                    "class" | "profile" | "timeout_secs" => spec[k] = v.clone(),
                    _ => spec["resources"][k] = v.clone(),
                }
            }
            serde_json::from_value(json!({
                "schema": "farmd/job/v1", "id": id, "sequence": 1, "submitter": who,
                "body_sha256": "0".repeat(64), "state": "running", "submitted_ms": 0,
                "updated_ms": 0, "attempts": [], "cancel_requested": false, "log_bytes": 0,
                "log_truncated": false, "artifacts": [], "missing_outputs": [],
                "stale_rejections": [], "result_reason": null, "exit_code": null,
                "progress": null, "spec": spec}))
            .unwrap()
        };
        let ad = advertise(&cfg, &[], None, &[], &BTreeMap::new());
        crate::validate_ad(&ad).unwrap();
        // The machine and the server give the same answer to each.
        let ask = |running: &mut Running, j: &Job| match admit(
            &cfg,
            None,
            running,
            j,
            1,
            &HostProbes::default(),
        ) {
            Admission::Refused(e) => Some(e),
            Admission::Admitted(..) => None,
            Admission::Duplicate => panic!("duplicate"),
        };
        for (change, word) in [
            (json!({"class": "batch"}), "class batch"),
            (json!({"profile": "train"}), "profile train"),
            (json!({"cpus": 33}), "33000 millicores over 32000"),
            (json!({"memory_bytes": 40_000_000_001u64}), "memory_bytes"),
            (json!({"memory_bytes": 0}), "memory_bytes 0"),
            (json!({"timeout_secs": 3601}), "timeout"),
            (json!({"exclusive": true}), "exclusive"),
        ] {
            let j = job("g", "guest", change.clone());
            let e = ask(&mut vec![], &j).unwrap();
            assert!(
                e.starts_with("submitter-limit: guest: ") && e.contains(word),
                "{e}"
            );
            assert!(
                !crate::server::static_fit(&ad, &j.spec, "guest"),
                "{change}"
            );
            if change != json!({"memory_bytes": 0}) {
                // The same job of someone without a limit runs.
                assert_eq!(ask(&mut vec![], &job("m", "me", change)), None);
            }
        }
        let mut running = vec![];
        let first = job("g1", "guest", json!({}));
        assert!(crate::server::static_fit(&ad, &first.spec, "guest"));
        assert_eq!(ask(&mut running, &first), None);
        let e = ask(&mut running, &job("g2", "guest", json!({"cpus": 1}))).unwrap();
        assert!(e.contains("1 of 1 jobs already running"), "{e}");
        assert_eq!(
            ask(&mut running, &job("m1", "me", json!({"cpus": 1}))),
            None
        );

        // A limit for somebody who isn't let in, a missing field and a
        // misspelled one all refuse the config.
        let mut v = base.clone();
        v["allowed_submitters"] = json!(["me"]);
        assert!(load(&v).unwrap_err().contains("not in allowed_submitters"));
        for (name, value) in [
            ("jobs", serde_json::Value::Null),
            ("job", json!(1)),
            ("classes", json!([])),
        ] {
            let mut v = base.clone();
            let limit = v["submitter_limits"]["guest"].as_object_mut().unwrap();
            if value.is_null() {
                limit.remove(name);
            } else {
                limit.insert(name.into(), value);
            }
            assert!(load(&v).is_err(), "{name}");
        }
        std::fs::write(
            state.join("pause"),
            "farm: training until 5 PM\nmy own words",
        )
        .unwrap();
        assert_eq!(
            pause_note(Some(&state.join("pause"))).as_deref(),
            Some("training until 5 PM")
        );
        std::fs::write(state.join("pause"), "do not wake the baby").unwrap();
        assert_eq!(pause_note(Some(&state.join("pause"))), None);
        let _ = std::fs::remove_dir_all(&state);
    }

    #[test]
    fn reference_admission_matches_launcher_arithmetic() {
        let state = cache_state("soak-equivalence");
        let cfg: WorkerConfig =
            serde_json::from_value(json!({"state_dir":state.join("w"),"slots":1,"cpus":4,
            "memory_bytes":1_000_000_000u64,"disk_bytes":1_000_000_000u64,
            "profiles":{"p":{"argv":["/guest"],"classes":["ci","soak"],"placements":["foreground","background"]}}}))
            .unwrap();
        let job = |id: &str, class: &str, cpu: u64, mem: u64| -> Job {
            serde_json::from_value(json!({
            "schema":"farmd/job/v1","id":id,"sequence":1,"submitter":"me","body_sha256":"0".repeat(64),
            "state":"running","submitted_ms":0,"updated_ms":0,"attempts":[],"cancel_requested":false,
            "log_bytes":0,"log_truncated":false,"artifacts":[],"missing_outputs":[],"stale_rejections":[],
            "result_reason":null,"exit_code":null,"progress":null,
            "spec":{"idempotency_key":id,"label":id,"class":class,"profile":"p","input":{"kind":"none"},
            "resources":{"cpus":1,"cpu_millicores":cpu,"memory_bytes":mem,"disk_bytes":33_554_432u64,"exclusive":false},
            "requirements":[],"timeout_secs":60,"max_attempts":1,"outputs":[]}})).unwrap()
        };
        let gov = governor::test_runtime(&state);
        let b = gov.bounds(1, 1_000_000_000);
        let mut used = governor::DeclaredWork::default();
        let mut running = vec![];
        // One slot each: soak's full CPU quota doesn't reserve the band.
        for (id, class, cpu, mem) in [
            ("s1", "soak", 4000, 300_000_000),
            ("c1", "ci", 4000, 300_000_000),
        ] {
            assert_eq!(
                governor::admission_refusal(&b, &used, class, cpu, mem, 33_554_432),
                None
            );
            assert!(
                matches!(
                    admit(
                        &cfg,
                        Some(&gov),
                        &mut running,
                        &job(id, class, cpu, mem),
                        1,
                        &HostProbes::default()
                    ),
                    Admission::Admitted(_, _)
                ),
                "{class}"
            );
            used.add(class, cpu, mem, 33_554_432);
        }
        assert_eq!(
            governor::admission_refusal(&b, &used, "soak", 1, 1, 33_554_432),
            None
        );
        assert!(matches!(
            admit(
                &cfg,
                Some(&gov),
                &mut running,
                &job("s2", "soak", 1, 1),
                1,
                &HostProbes::default()
            ),
            Admission::Admitted(_, _)
        ));
        let ad = advertise(&cfg, &running, Some(&gov), &[], &BTreeMap::new());
        assert_eq!((ad.running, ad.soak.as_ref().unwrap().running), (1, 2));
        let _ = std::fs::remove_dir_all(&state);
    }
    #[test]
    fn background_config_is_judged_resolved_however_spelled() {
        let state = cache_state("background-config");
        let load = |governor: serde_json::Value, profile: serde_json::Value| {
            let f = state.join("worker.json");
            std::fs::write(
                &f,
                json!({"state_dir": state.join("w"), "slots": 2, "cpus": 4,
                    "memory_bytes": 1_000_000_000u64, "disk_bytes": 1_000_000_000u64,
                    "governor": governor, "profiles": {"p": profile}})
                .to_string(),
            )
            .unwrap();
            load_config(&f)
        };
        let soak = json!({"argv": ["/guest"], "classes": ["soak"],
            "placements": ["background"]});
        let preset = |background: serde_json::Value| {
            json!({"preset": "server", "disk_quota": "ext4-image",
                "background": background})
        };
        // A percent alone and a preset's empty block each resolve a cap.
        load(preset(json!({"memory_cap_percent": 20})), soak.clone()).unwrap();
        load(preset(json!({})), soak.clone()).unwrap();
        // Background work is on by default: a legacy profile's empty
        // block, and no block at all, resolve a cap as well.
        load(
            json!({"profile": "desktop", "disk_quota": "ext4-image", "background": {}}),
            soak.clone(),
        )
        .unwrap();
        let both = json!({"argv": ["/guest"], "classes": ["ci"],
            "placements": ["foreground", "background"]});
        load(
            json!({"preset": "server", "disk_quota": "ext4-image"}),
            both.clone(),
        )
        .unwrap();
        // Without a governor nothing could enforce the cap, so soak
        // and ci in the background both refuse.
        for profile in [soak.clone(), both] {
            let e = load(serde_json::Value::Null, profile).unwrap_err();
            assert!(e.starts_with("soak-off"), "{e}");
        }
        // A byte cap over the envelope refuses under either spelling.
        for governor in [
            preset(json!({"memory_cap_bytes": 2_000_000_000u64})),
            json!({"preset": "server", "disk_quota": "ext4-image",
                "soak_memory_cap_bytes": 2_000_000_000u64}),
        ] {
            let e = load(governor, soak.clone()).unwrap_err();
            assert!(e.starts_with("soak-cap-over-envelope"), "{e}");
        }
        // Background CPU isn't reserved, whatever the class: a cpuset
        // ci profile in both placements refuses, and its
        // foreground-only twin still loads.
        let e = load(
            preset(json!({})),
            json!({"argv": ["/guest"], "classes": ["ci"], "cpuset": true,
                "placements": ["foreground", "background"]}),
        )
        .unwrap_err();
        assert!(e.starts_with("soak-cpuset-refused"), "{e}");
        load(
            preset(json!({})),
            json!({"argv": ["/guest"], "classes": ["ci"], "cpuset": true}),
        )
        .unwrap();
        let _ = std::fs::remove_dir_all(&state);
    }
    #[test]
    fn host_memory_counts_raw_bytes_not_accounted_ones() {
        let state = cache_state("host-raw");
        let cfg: WorkerConfig = serde_json::from_value(json!({
            "state_dir": state.join("w"), "slots": 2, "cpus": 4,
            "memory_bytes": 1_000_000_000u64, "disk_bytes": 1_000_000_000u64,
            "profiles": {"p": {"argv": ["/guest"], "classes": ["ci"]}}}))
        .unwrap();
        // A factor of two, with the host reading injected: 850M
        // available, 1G total (100M reserve), nothing resident yet.
        let gov = governor::test_runtime_with(
            &state,
            r#"{"preset":"server","disk_quota":"ext4-image","oversubscription":{"foreground_memory_milli":2000}}"#,
            Some((850_000_000, 1_000_000_000, 0)),
        );
        let res = |memory_bytes| Resources {
            cpus: 1,
            cpu_millicores: Some(1000),
            memory_bytes,
            disk_bytes: 33_554_432,
            exclusive: false,
        };
        // 600M raw accounts as 300M, so the accounted sum would
        // promise 450M of host memory where 150M is the truth.
        let mut running = vec![RunningJob {
            key: ("r1".into(), 1),
            class: "ci".into(),
            submitter: "me".into(),
            res: res(600_000_000),
            cpus: None,
            is_gpu: false,
        }];
        assert_eq!(
            advertise(&cfg, &running, Some(&gov), &[], &BTreeMap::new()).free_memory_bytes,
            150_000_000
        );
        let job: Job = serde_json::from_value(json!({
            "schema":"farmd/job/v1","id":"j1","sequence":1,"submitter":"me","body_sha256":"0".repeat(64),
            "state":"running","submitted_ms":0,"updated_ms":0,"attempts":[],"cancel_requested":false,
            "log_bytes":0,"log_truncated":false,"artifacts":[],"missing_outputs":[],"stale_rejections":[],
            "result_reason":null,"exit_code":null,"progress":null,
            "spec":{"idempotency_key":"j1","label":"j1","class":"ci","profile":"p","input":{"kind":"none"},
            "resources":{"cpus":1,"cpu_millicores":1000,"memory_bytes":200_000_000u64,"disk_bytes":33_554_432u64,"exclusive":false},
            "requirements":[],"timeout_secs":60,"max_attempts":1,"outputs":[]}})).unwrap();
        match admit(
            &cfg,
            Some(&gov),
            &mut running,
            &job,
            1,
            &HostProbes::default(),
        ) {
            Admission::Refused(e) => assert!(e.contains("host-memory"), "{e}"),
            _ => panic!("the accounted sum admitted what the host can't hold"),
        }
        assert_eq!(running.len(), 1);
        let claims = BTreeMap::from([(
            "p".to_string(),
            ManifestAd {
                mode: "hermetic".into(),
                leased: false,
                fingerprint: "a".repeat(64),
                image_digest: "b".repeat(64),
            },
        )]);
        assert!(advertise(&cfg, &[], None, &[], &claims)
            .profiles
            .iter()
            .any(|x| x.manifest.is_some()));
        let _ = std::fs::remove_dir_all(&state);
    }

    #[test]
    fn presence_budget_scales_cpu_and_gpu_by_idle_active_and_pause() {
        let dir =
            std::env::temp_dir().join(format!("farmd-presence-budget-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let p1 = dir.join("p1.json");
        let p2 = dir.join("p2.json");
        let cfg_file = dir.join("worker.json");
        let gpu_16g: u64 = 16 * 1024 * 1024 * 1024;
        std::fs::write(
            &cfg_file,
            json!({
                "state_dir": dir.join("state"),
                "slots": 16,
                "cpus": 16,
                "memory_bytes": 64u64 * 1024 * 1024 * 1024,
                "disk_bytes": 100u64 * 1024 * 1024 * 1024,
                "gpu_memory_bytes": gpu_16g,
                "presence_files": [&p1, &p2],
                "profiles": {"p": {"argv": ["/bin/true"], "classes": ["ci"]}}
            })
            .to_string(),
        )
        .unwrap();
        let cfg = load_config(&cfg_file).unwrap();
        let now = now_ms();

        // Missing files -> conservative 50%
        let ad = advertise(&cfg, &[], None, &[], &BTreeMap::new());
        assert_eq!(ad.free_cpu_millicores, 8_000);
        assert_eq!(ad.free_gpu_memory_bytes, Some(gpu_16g / 2));
        assert_eq!(ad.budget_percent, Some(50));
        assert_eq!(ad.budget_reason.as_deref(), Some("presence-missing"));
        assert!(ad.can_claim);

        // Idle + Full with default ModePolicy -> every CPU and 14 GiB GPU
        let idle = tray::presence_snapshot_for(
            Some(10 * 60 * 1000),
            &tray::ControlState::default_full(),
            now,
        );
        std::fs::write(&p1, serde_json::to_vec(&idle).unwrap()).unwrap();
        let ad = advertise(&cfg, &[], None, &[], &BTreeMap::new());
        let full_cpus = u64::from(crate::policy::ModePolicy::default().full.cpus);
        assert_eq!(ad.free_cpu_millicores, full_cpus.min(cfg.cpus) * 1000);
        assert_eq!(ad.free_gpu_memory_bytes, Some(14u64 << 30));
        assert_eq!(ad.budget_percent, Some(100));
        assert_eq!(ad.budget_reason.as_deref(), Some("desktop-idle"));
        assert!(ad.can_claim && !ad.vetoed);

        // Legacy presence.json without embedded policy falls back to percentage scaling (16 CPUs / 16 GiB GPU)
        let mut legacy_idle = idle.clone();
        legacy_idle.policy = None;
        legacy_idle.observed_ms = now + 50;
        std::fs::write(&p1, serde_json::to_vec(&legacy_idle).unwrap()).unwrap();
        let ad = advertise(&cfg, &[], None, &[], &BTreeMap::new());
        assert_eq!(ad.free_cpu_millicores, 16_000);
        assert_eq!(ad.free_gpu_memory_bytes, Some(gpu_16g));

        // Fresher file p2 reports active with default ModePolicy -> Light: 6 CPUs and 0 GPU (frozen)
        let active = tray::presence_snapshot_for(
            Some(2_000),
            &tray::ControlState::default_full(),
            now + 100,
        );
        std::fs::write(&p2, serde_json::to_vec(&active).unwrap()).unwrap();
        let ad = advertise(&cfg, &[], None, &[], &BTreeMap::new());
        assert_eq!(ad.free_cpu_millicores, 6_000);
        let offer = ad.mode_offer.as_ref().expect("explicit Light offer");
        assert_eq!(offer.cpu_millicores, 6000);
        assert_eq!(offer.memory_bytes, 24u64 << 30);
        assert_eq!(offer.gpu_memory_bytes, Some(4u64 << 30));
        assert_eq!(offer.gpu_compute_percent, 0);
        assert_eq!(ad.free_gpu_memory_bytes, Some(0));
        assert_eq!(ad.budget_percent, Some(50));
        assert_eq!(ad.budget_reason.as_deref(), Some("desktop-active"));
        assert!(ad.can_claim && !ad.vetoed);

        let mut override_ctrl = tray::ControlState::from_mode("light", None, now).unwrap();
        let policy = crate::policy::ModePolicy::default();
        assert!(override_ctrl.request_full_now(
            tray::MachinePresenceSignals {
                idle_ms: Some(0),
                ..Default::default()
            },
            &policy,
            now + 150,
        ));
        let mut override_snapshot = tray::presence_snapshot_for(Some(0), &override_ctrl, now + 150);
        // The desktop may publish just before the away threshold. The worker
        // must honor the deadline even before another presence write arrives.
        override_snapshot.full_now_present_until_ms = Some(now + 155);
        std::fs::write(&p2, serde_json::to_vec(&override_snapshot).unwrap()).unwrap();
        let full = resolve_presence_budget(&cfg, now + 154).unwrap();
        assert_eq!(full.effective_mode, "full");
        assert_eq!(full.reason, "full-now-override");
        assert_eq!(
            full.limits.unwrap().cpus,
            crate::policy::ModePolicy::default().full.cpus
        );
        let light = resolve_presence_budget(&cfg, now + 155).unwrap();
        assert_eq!(light.effective_mode, "light");
        assert_eq!(light.limits.unwrap().cpus, 6);

        // Paused -> 0% CPU, 0 GPU, vetoed=true, can_claim=false
        let mut paused_ctrl = tray::ControlState::default_full();
        paused_ctrl.apply_action("pause-1h", now + 200);
        let paused = tray::presence_snapshot_for(Some(0), &paused_ctrl, now + 200);
        std::fs::write(&p2, serde_json::to_vec(&paused).unwrap()).unwrap();
        let ad = advertise(&cfg, &[], None, &[], &BTreeMap::new());
        assert_eq!(ad.free_cpu_millicores, 0);
        assert_eq!(ad.free_gpu_memory_bytes, Some(0));
        assert_eq!(ad.budget_percent, Some(0));
        assert_eq!(ad.budget_reason.as_deref(), Some("paused"));
        let stale = resolve_presence_budget(&cfg, now + 100_000).unwrap();
        assert_eq!(stale.reason, "presence-stale");
        assert!(!stale.vetoed && !stale.pause_now());
        let mut drain = tray::ControlState::from_mode("light", None, now).unwrap();
        drain.apply_action("drain-forever", now);
        let snapshot = tray::presence_snapshot_for(Some(10 * 60 * 1000), &drain, now + 300);
        std::fs::write(&p2, serde_json::to_vec(&snapshot).unwrap()).unwrap();
        let budget = resolve_presence_budget(&cfg, now + 400).unwrap();
        assert!(budget.vetoed && !budget.pause_now());
        assert_eq!(budget.effective_mode, "light");
        assert_eq!(
            budget.cpu_and_memory_caps(16_000, 64 << 30),
            (6_000, 24 << 30)
        );
        assert!(ad.vetoed && !ad.can_claim);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn disabled_scoped_gpu_duty_fails_closed_to_zero_in_light_mode() {
        let dir = std::env::temp_dir().join(format!("farmd-gpu-failclosed-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let state_dir = dir.join("state");
        std::fs::create_dir_all(&state_dir).unwrap();
        std::fs::write(
            state_dir.join("gpu-duty.disabled"),
            "kernel freeze unproven\n",
        )
        .unwrap();

        let p = dir.join("presence.json");
        let cfg_file = dir.join("worker.json");
        let now = now_ms();
        let mut policy = crate::policy::ModePolicy::default();
        policy.light.gpu_compute_percent = 50;
        policy.light.gpu_memory_gb = 8;
        let ctrl = tray::ControlState::from_mode("light", None, now).unwrap();
        let snap = tray::presence_snapshot_for_signals(
            tray::MachinePresenceSignals {
                idle_ms: Some(0),
                ..Default::default()
            },
            &ctrl,
            &policy,
            now,
        );
        std::fs::write(&p, serde_json::to_vec(&snap).unwrap()).unwrap();
        std::fs::write(
            &cfg_file,
            json!({
                "state_dir": state_dir,
                "slots": 2,
                "cpus": 8,
                "memory_bytes": 16u64 << 30,
                "disk_bytes": 10u64 << 30,
                "gpu_memory_bytes": 16u64 << 30,
                "presence_files": [&p],
                "profiles": {"nn-train-cuda": {"argv": ["/bin/true"], "classes": ["batch"]}}
            })
            .to_string(),
        )
        .unwrap();
        let cfg = load_config(&cfg_file).unwrap();

        // SAFETY: isolated unit test checks the env-gated WSL2 fallback path.
        unsafe { std::env::set_var("FARMD_SCOPED_GPU_DUTY", "1") };
        assert_eq!(actual_gpu_compute(&cfg, 50), 0);
        assert_eq!(actual_gpu_compute(&cfg, 100), 100);
        assert_eq!(actual_gpu_compute(&cfg, 0), 0);
        let ad = advertise(&cfg, &[], None, &[], &BTreeMap::new());
        assert_eq!(
            ad.mode_offer.as_ref().map(|m| m.gpu_compute_percent),
            Some(0)
        );
        assert_eq!(ad.free_gpu_memory_bytes, Some(0));
        unsafe { std::env::remove_var("FARMD_SCOPED_GPU_DUTY") };

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn dag_artifact_lifecycle_publish_locality_schedule_peer_fetch_and_fallback() {
        use crate::cas_resolver::{
            mint_peer_token, PeerCasServer, PeerLease, PresignedFallback, ResolutionTier,
        };
        use crate::dag::{
            plan_artifact_edges, validate_graph, ArtifactInput, ArtifactOutput, GraphManifest,
            GraphNode, GRAPH_SCHEMA,
        };
        use crate::scheduler::{
            select_best_worker_for_artifacts, ArtifactRequirement, WorkerLocality,
        };
        use std::collections::BTreeSet;
        use std::io::{Read, Write};
        use std::net::TcpListener;

        let dir = std::env::temp_dir().join(format!(
            "farmd-dag-cas-e2e-{}-{}",
            std::process::id(),
            now_ms()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let builder_state = dir.join("builder-state");
        let eu_shard_state = dir.join("eu-shard-state");
        let us_shard_state = dir.join("us-shard-state");
        let builder_work = dir.join("builder-work");
        std::fs::create_dir_all(&builder_work).unwrap();

        let mk_worker_cfg = |state: &Path, zone: &str| -> WorkerConfig {
            let p = dir.join(format!(
                "cfg-{zone}-{}.json",
                state.file_name().unwrap().to_string_lossy()
            ));
            std::fs::write(
                &p,
                json!({
                    "state_dir": state,
                    "slots": 2,
                    "cpus": 4,
                    "memory_bytes": 4u64 << 30,
                    "disk_bytes": 10u64 << 30,
                    "net_zone": zone,
                    "profiles": {"ci": {"argv": ["/bin/true"], "classes": ["ci"]}}
                })
                .to_string(),
            )
            .unwrap();
            load_config(&p).unwrap()
        };

        let builder_cfg = mk_worker_cfg(&builder_state, "eu-hel1");
        let eu_shard_cfg = mk_worker_cfg(&eu_shard_state, "eu-hel1");
        let us_shard_cfg = mk_worker_cfg(&us_shard_state, "us-ash");

        // Verify worker advertisement carries net_zone cleanly.
        let eu_ad = advertise(&eu_shard_cfg, &[], None, &[], &BTreeMap::new());
        let us_ad = advertise(&us_shard_cfg, &[], None, &[], &BTreeMap::new());
        assert_eq!(eu_ad.net_zone.as_deref(), Some("eu-hel1"));
        assert_eq!(us_ad.net_zone.as_deref(), Some("us-ash"));
        validate_ad(&eu_ad).unwrap();
        validate_ad(&us_ad).unwrap();

        let mk_spec = |key: &str, profile: &str| SubmitBody {
            idempotency_key: key.into(),
            label: key.into(),
            class: "ci".into(),
            profile: profile.into(),
            input: Input {
                kind: "none".into(),
                blob_sha256: None,
                commit: None,
                tree: None,
            },
            resources: Resources {
                cpus: 2,
                cpu_millicores: None,
                memory_bytes: 512 << 20,
                disk_bytes: 1 << 30,
                exclusive: false,
            },
            requirements: vec![],
            timeout_secs: 300,
            max_attempts: 1,
            outputs: vec![],
            network: "none".into(),
            classification: "undecided".into(),
            approval_ref: None,
            validate: None,
            placement: "foreground".into(),
            category: None,
            oci_image: None,
            caches: vec![],
        };

        // 1. Define & validate a 2-stage DAG (`n0` builder -> `n1` shard) with CAS artifact edge.
        let manifest = GraphManifest {
            schema: GRAPH_SCHEMA.into(),
            idempotency_key: "ci-sharded-e2e".into(),
            nodes: vec![
                GraphNode {
                    node: "n0".into(),
                    after: vec![],
                    input_refs: vec![],
                    artifact_outputs: vec![ArtifactOutput {
                        name: "bins-web.tar.zst".into(),
                        cas_publish: true,
                        ttl_secs: 86_400,
                        media_type: Some("application/zstd".into()),
                    }],
                    artifact_inputs: vec![],
                    retries: 0,
                    spec: mk_spec("n0-build", "ci"),
                },
                GraphNode {
                    node: "n1".into(),
                    after: vec![],
                    input_refs: vec![],
                    artifact_outputs: vec![],
                    artifact_inputs: vec![ArtifactInput {
                        from_node: Some("n0".into()),
                        output: Some("bins-web.tar.zst".into()),
                        sha256: None,
                        mount_as: "/inputs/bins-web.tar.zst".into(),
                        required: true,
                        presigned_url: None,
                    }],
                    retries: 0,
                    spec: mk_spec("n1-shard", "ci"),
                },
            ],
        };
        let topo = validate_graph(&manifest).unwrap();
        assert_eq!(topo, vec!["n0", "n1"]);
        let edges = plan_artifact_edges(&manifest).unwrap();
        assert_eq!(edges.len(), 1);
        assert_eq!(edges[0].consumer_node, "n1");
        assert_eq!(edges[0].producer_node.as_deref(), Some("n0"));

        // 2. Builder runs and publishes `bins-web.tar.zst` into its local CAS under opaque key.
        let payload = b"compact-release-bins-and-wasm-pkg-zstd-bytes-v2";
        std::fs::write(builder_work.join("bins-web.tar.zst"), payload).unwrap();
        let published = post_exec_publish_artifacts(
            &builder_cfg,
            &builder_work,
            &manifest.nodes[0].artifact_outputs,
        )
        .unwrap();
        assert_eq!(published.len(), 1);
        let pub_art = &published[0];
        assert_eq!(pub_art.output_name, "bins-web.tar.zst");
        assert!(pub_art.blob_key.starts_with("blobs/sha256/"));
        assert!(!pub_art.cas_path.to_string_lossy().contains("bins-web"));

        // 3. Builder exposes its local CAS over Tier 1 HMAC-authenticated peer HTTP.
        let secret = b"e2e-peer-hmac-secret-key".to_vec();
        let builder_store = cas_store(&builder_cfg).unwrap();
        let peer_server =
            PeerCasServer::bind("127.0.0.1:0", builder_store, secret.clone()).unwrap();
        let now_secs = now_ms() / 1000;
        let tok = mint_peer_token(&secret, &pub_art.handle.sha256, now_secs + 600).unwrap();
        let peer_lease = PeerLease {
            worker_id: "worker-eu-builder".into(),
            net_zone: "eu-hel1".into(),
            peer_base_url: peer_server.base_url().to_string(),
            bearer_token: tok,
            expires_unix_secs: now_secs + 600,
        };

        // 4. Scheduler locality selector prefers same-zone EU shard worker over idle US worker.
        let req = ArtifactRequirement::from_peers(
            &pub_art.handle,
            std::slice::from_ref(&peer_lease),
            now_secs,
        );
        let eu_rec = WorkerRecord {
            id: "worker-eu-shard".into(),
            last_seen_ms: now_ms(),
            ad: eu_ad,
        };
        let us_rec = WorkerRecord {
            id: "worker-us-comcast".into(),
            last_seen_ms: now_ms(),
            ad: us_ad,
        };
        let mut eu_loc = WorkerLocality::from_worker_record(&eu_rec, BTreeSet::new());
        eu_loc.busy_slots = 1; // busier than US worker, yet same-zone locality must still win!
        let us_loc = WorkerLocality::from_worker_record(&us_rec, BTreeSet::new());
        let picked = select_best_worker_for_artifacts(&[us_loc, eu_loc], &[req]).unwrap();
        assert_eq!(picked.worker_id, "worker-eu-shard");
        assert_eq!(picked.same_zone_hits, 1);

        // 5. Downstream EU shard pre-exec stages input via Tier 1 SameZonePeer and verifies SHA-256.
        let mut resolved_handles = BTreeMap::new();
        resolved_handles.insert(
            ("n0".to_string(), "bins-web.tar.zst".to_string()),
            pub_art.handle.clone(),
        );
        let mut peers_by_digest = BTreeMap::new();
        peers_by_digest.insert(pub_art.handle.sha256.clone(), vec![peer_lease]);
        let empty_presigned = BTreeMap::new();

        let staged_t1 = pre_exec_stage_artifacts(
            &eu_shard_cfg,
            &manifest.nodes[1].artifact_inputs,
            &resolved_handles,
            &peers_by_digest,
            &empty_presigned,
            now_secs,
        )
        .unwrap();
        assert_eq!(staged_t1.len(), 1);
        assert_eq!(staged_t1[0].tier, ResolutionTier::SameZonePeer);
        assert_eq!(
            staged_t1[0].peer_worker_id.as_deref(),
            Some("worker-eu-builder")
        );
        assert!(staged_t1[0].read_only);
        assert_eq!(staged_t1[0].mount_as, "/inputs/bins-web.tar.zst");
        assert!(staged_t1[0]
            .podman_volume_arg()
            .ends_with(":/inputs/bins-web.tar.zst:ro"));
        assert_eq!(std::fs::read(&staged_t1[0].cas_path).unwrap(), payload);

        // 6. Drop peer server; second run on EU shard hits Tier 0 LocalCas with zero network.
        drop(peer_server);
        let staged_t0 = pre_exec_stage_artifacts(
            &eu_shard_cfg,
            &manifest.nodes[1].artifact_inputs,
            &resolved_handles,
            &BTreeMap::new(),
            &empty_presigned,
            now_secs,
        )
        .unwrap();
        assert_eq!(staged_t0[0].tier, ResolutionTier::LocalCas);
        assert_eq!(std::fs::read(&staged_t0[0].cas_path).unwrap(), payload);

        // 7. Cross-zone US worker skips eu-hel1 peer and falls back cleanly to Tier 2 PresignedRemote.
        let r2_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let r2_addr = r2_listener.local_addr().unwrap();
        let r2_bytes = payload.to_vec();
        let r2_thread = std::thread::spawn(move || {
            if let Ok((mut s, _)) = r2_listener.accept() {
                let mut buf = [0u8; 1024];
                let _ = s.read(&mut buf);
                let hdr = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    r2_bytes.len()
                );
                let _ = s.write_all(hdr.as_bytes());
                let _ = s.write_all(&r2_bytes);
                let _ = s.flush();
            }
        });
        let mut presigned_by_digest = BTreeMap::new();
        presigned_by_digest.insert(
            pub_art.handle.sha256.clone(),
            PresignedFallback {
                url: format!("http://{r2_addr}/{}", pub_art.blob_key),
                expires_unix_secs: now_secs + 600,
            },
        );
        let staged_t2 = pre_exec_stage_artifacts(
            &us_shard_cfg,
            &manifest.nodes[1].artifact_inputs,
            &resolved_handles,
            &peers_by_digest,
            &presigned_by_digest,
            now_secs,
        )
        .unwrap();
        assert_eq!(staged_t2[0].tier, ResolutionTier::PresignedRemote);
        assert_eq!(std::fs::read(&staged_t2[0].cas_path).unwrap(), payload);
        let _ = r2_thread.join();

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn live_worker_stages_and_caches_dag_cas_inputs_across_tier0_and_server() {
        use crate::dag::{ArtifactInput, ArtifactOutput, GraphManifest, GraphNode, GRAPH_SCHEMA};
        use crate::scheduler::{ReferenceScheduler, Scheduler};

        let dir = std::env::temp_dir().join(format!(
            "farmd-worker-live-cas-{}-{}",
            std::process::id(),
            now_ms()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let srv_state = dir.join("srv-state");
        let w1_state = dir.join("w1-state");
        let w2_state = dir.join("w2-state");
        std::fs::create_dir_all(&w1_state).unwrap();
        std::fs::create_dir_all(&w2_state).unwrap();
        server::dirs(&srv_state).unwrap();
        let server_key = server::identity(&srv_state).unwrap();
        let sub_tok = server::mint(&srv_state, "alice", "submitter").unwrap();
        let w1_tok = server::mint(&srv_state, "w-builder", "worker").unwrap();
        let w2_tok = server::mint(&srv_state, "w-shard", "worker").unwrap();

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        drop(listener);
        let srv_cfg = crate::ServerConfig::new(srv_state);
        let addr_bg = addr.clone();
        std::thread::spawn(move || {
            let _ = server::serve(srv_cfg, &addr_bg);
        });
        for _ in 0..50 {
            if std::net::TcpStream::connect(&addr).is_ok() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }

        let sched = ReferenceScheduler::new(addr.clone(), sub_tok, server_key.clone());
        let mk_spec = |key: &str, outputs: Vec<&str>| SubmitBody {
            idempotency_key: key.into(),
            label: key.into(),
            class: "ci".into(),
            profile: "ci".into(),
            input: Input {
                kind: "none".into(),
                blob_sha256: None,
                commit: None,
                tree: None,
            },
            resources: Resources {
                cpus: 1,
                cpu_millicores: None,
                memory_bytes: 128 << 20,
                disk_bytes: 0,
                exclusive: false,
            },
            requirements: vec![],
            timeout_secs: 60,
            max_attempts: 1,
            outputs: outputs.into_iter().map(String::from).collect(),
            network: "none".into(),
            classification: "undecided".into(),
            approval_ref: None,
            validate: None,
            placement: "foreground".into(),
            category: None,
            oci_image: None,
            caches: vec![],
        };
        let manifest = GraphManifest {
            schema: GRAPH_SCHEMA.into(),
            idempotency_key: "live-worker-cas-e2e".into(),
            nodes: vec![
                GraphNode {
                    node: "n0".into(),
                    after: vec![],
                    input_refs: vec![],
                    artifact_outputs: vec![ArtifactOutput {
                        name: "payload.bin".into(),
                        cas_publish: true,
                        ttl_secs: 86_400,
                        media_type: None,
                    }],
                    artifact_inputs: vec![],
                    retries: 0,
                    spec: mk_spec("lw-n0", vec!["payload.bin"]),
                },
                GraphNode {
                    node: "n1".into(),
                    after: vec![],
                    input_refs: vec![],
                    artifact_outputs: vec![],
                    artifact_inputs: vec![ArtifactInput {
                        from_node: Some("n0".into()),
                        output: Some("payload.bin".into()),
                        sha256: None,
                        mount_as: "/inputs/payload.bin".into(),
                        required: true,
                        presigned_url: None,
                    }],
                    retries: 0,
                    spec: mk_spec("lw-n1", vec![]),
                },
            ],
        };
        sched.submit_graph(&manifest).unwrap();

        let ad = json!({
            "labels": [],
            "profiles": [{"name": "ci", "classes": ["ci"]}],
            "allowed_submitters": [],
            "slots": 1,
            "cpus": 2,
            "memory_bytes": 2u64 << 30,
            "disk_bytes": 10u64 << 30,
            "free_cpus": 2,
            "free_memory_bytes": 2u64 << 30,
            "free_disk_bytes": 10u64 << 30,
            "running": 0,
            "vetoed": false,
            "can_claim": true,
            "net_zone": "eu-hel1"
        });
        let (c0, _) = request(
            &addr,
            &server_key,
            Some(&w1_tok),
            "claim",
            json!({"ad": ad}),
            &[],
        )
        .unwrap();
        let payload = b"verified-cas-live-worker-handoff-bytes";
        request(
            &addr,
            &server_key,
            Some(&w1_tok),
            "upload",
            json!({"job_id": c0["job"]["id"], "generation": c0["generation"], "path": "payload.bin"}),
            payload,
        )
        .unwrap();
        request(
            &addr,
            &server_key,
            Some(&w1_tok),
            "report",
            json!({"job_id": c0["job"]["id"], "generation": c0["generation"], "outcome": "succeeded", "reason": "ok", "exit_code": 0, "missing_outputs": []}),
            &[],
        )
        .unwrap();

        // Worker 2 (cold CAS) claims child n1 and runs live `stage_job_cas_inputs` -> fetches from server into CAS!
        let (c1, _) = request(
            &addr,
            &server_key,
            Some(&w2_tok),
            "claim",
            json!({"ad": ad}),
            &[],
        )
        .unwrap();
        let child_job: Job = serde_json::from_value(c1["job"].clone()).unwrap();
        let gen1 = c1["generation"].as_u64().unwrap();
        let w2_cfg_path = dir.join("w2.json");
        std::fs::write(
            &w2_cfg_path,
            json!({
                "state_dir": w2_state,
                "slots": 1,
                "cpus": 2,
                "memory_bytes": 2u64 << 30,
                "disk_bytes": 10u64 << 30,
                "net_zone": "eu-hel1",
                "profiles": {"ci": {"argv": ["/bin/true"], "classes": ["ci"]}}
            })
            .to_string(),
        )
        .unwrap();
        let w2_cfg = load_config(&w2_cfg_path).unwrap();
        let ctx = Ctx {
            addr: addr.clone(),
            server_key: server_key.clone(),
            token: w2_tok,
            #[cfg(target_os = "linux")]
            gpu_duty_disabled: Arc::new(AtomicBool::new(false)),
            cfg: w2_cfg,
            governor: None,
            bundles: Arc::new(BundleCache::new(w2_state.join("bundles"), 0)),
            devices: Arc::new(Mutex::new((None, BTreeMap::new()))),
            identities: Arc::new(Mutex::new((None, BTreeMap::new()))),
            images: Arc::new(Mutex::new(ImageCache::default())),
            image_gates: Arc::new(Mutex::new(BTreeMap::new())),
            manifests: Arc::new(Mutex::new(BTreeMap::new())),
            cuda_probe: Arc::new(Mutex::new(CudaProbeState::default())),
            cached_oci_digests: Arc::new(Mutex::new((None, vec![]))),
            self_report: Arc::default(),
            fetcher: Arc::new(ImageFetcher::new(&dir, shared::ImageLimits::default())),
        };
        let attempt1 = dir.join("attempt1");
        std::fs::create_dir_all(&attempt1).unwrap();
        let (mounts1, mpath1) = stage_job_cas_inputs(&ctx, &child_job, gen1, &attempt1).unwrap();
        assert_eq!(mounts1.len(), 1);
        assert_eq!(mounts1[0].1, "/inputs/payload.bin");
        assert!(mounts1[0].0.to_string_lossy().contains("blobs/sha256/"));
        assert_eq!(std::fs::read(&mounts1[0].0).unwrap(), payload);
        let rows1: serde_json::Value =
            serde_json::from_slice(&std::fs::read(mpath1.unwrap()).unwrap()).unwrap();
        assert_eq!(rows1[0]["tier"], "server_cas");

        // Second call on same worker hits Tier 0 `local_cas` directly!
        let attempt2 = dir.join("attempt2");
        std::fs::create_dir_all(&attempt2).unwrap();
        let (mounts2, mpath2) = stage_job_cas_inputs(&ctx, &child_job, gen1, &attempt2).unwrap();
        assert_eq!(mounts2[0].0, mounts1[0].0);
        let rows2: serde_json::Value =
            serde_json::from_slice(&std::fs::read(mpath2.unwrap()).unwrap()).unwrap();
        assert_eq!(rows2[0]["tier"], "local_cas");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn live_three_tier_peer_cas_same_zone_cross_zone_and_tampered_fallback() {
        use crate::cas_resolver::{derive_peer_hmac_secret, LocalCasStore, PeerCasServer};
        use crate::dag::{ArtifactInput, ArtifactOutput, GraphManifest, GraphNode, GRAPH_SCHEMA};
        use crate::scheduler::{ReferenceScheduler, Scheduler};
        use crate::server::{dirs, identity, mint, serve};
        use std::io::{Read, Write};

        let dir = std::env::temp_dir().join(format!(
            "farmd-tier1-peer-e2e-{}-{}",
            std::process::id(),
            now_ms()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let srv_state = dir.join("server");
        let w_a_state = dir.join("worker-a");
        let w_b_state = dir.join("worker-b");
        let w_c_state = dir.join("worker-c");
        let w_d_state = dir.join("worker-d");
        dirs(&srv_state).unwrap();
        let server_key = identity(&srv_state).unwrap();
        let sub_tok = mint(&srv_state, "alice", "submitter").unwrap();
        let wa_tok = mint(&srv_state, "worker-a", "worker").unwrap();
        let wb_tok = mint(&srv_state, "worker-b", "worker").unwrap();
        let wc_tok = mint(&srv_state, "worker-c", "worker").unwrap();
        let wd_tok = mint(&srv_state, "worker-d", "worker").unwrap();

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        drop(listener);
        let srv_cfg = ServerConfig::new(srv_state.clone());
        let addr_bg = addr.clone();
        std::thread::spawn(move || {
            let _ = serve(srv_cfg, &addr_bg);
        });
        for _ in 0..50 {
            if std::net::TcpStream::connect(&addr).is_ok() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }

        // Start Worker A's real Tier 1 PeerCasServer using the exact server-derived HMAC secret.
        let wa_store = LocalCasStore::new(w_a_state.join("cas")).unwrap();
        let payload = b"tier1-same-zone-peer-cas-verified-payload-v1";
        let payload_handle = wa_store.put_bytes(payload).unwrap();
        let wa_secret = derive_peer_hmac_secret(&sha256_hex(wa_tok.as_bytes()));
        let peer_srv = PeerCasServer::bind("127.0.0.1:0", wa_store, wa_secret).unwrap();
        let wa_peer_url = peer_srv.base_url().to_string();

        // Start a loopback Tier 2 presigned-URL HTTP stub serving authentic payload.
        let tier2_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let tier2_addr = tier2_listener.local_addr().unwrap();
        let tier2_url = format!("http://{tier2_addr}/r2/blobs/{}", payload_handle.sha256);
        let tier2_hits = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let tier2_hits_bg = tier2_hits.clone();
        let tier2_payload = payload.to_vec();
        std::thread::spawn(move || {
            for _ in 0..4 {
                if let Ok((mut s, _)) = tier2_listener.accept() {
                    let mut buf = [0u8; 2048];
                    let _ = s.read(&mut buf);
                    tier2_hits_bg.fetch_add(1, Ordering::Relaxed);
                    let hdr = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        tier2_payload.len()
                    );
                    let _ = s.write_all(hdr.as_bytes());
                    let _ = s.write_all(&tier2_payload);
                    let _ = s.flush();
                }
            }
        });

        let sched = ReferenceScheduler::new(addr.clone(), sub_tok, server_key.clone());
        let mk_spec = |key: &str, outputs: Vec<&str>, reqs: Vec<&str>| SubmitBody {
            idempotency_key: key.into(),
            label: key.into(),
            class: "ci".into(),
            profile: "ci".into(),
            input: Input {
                kind: "none".into(),
                blob_sha256: None,
                commit: None,
                tree: None,
            },
            resources: Resources {
                cpus: 1,
                cpu_millicores: None,
                memory_bytes: 128 << 20,
                disk_bytes: 0,
                exclusive: false,
            },
            requirements: reqs.into_iter().map(String::from).collect(),
            timeout_secs: 60,
            max_attempts: 1,
            outputs: outputs.into_iter().map(String::from).collect(),
            network: "none".into(),
            classification: "undecided".into(),
            approval_ref: None,
            validate: None,
            placement: "foreground".into(),
            category: None,
            oci_image: None,
            caches: vec![],
        };

        // Submit 3-node fan-out DAG: n0 (producer on worker-a) -> n1 (same-zone eu-hel1) & n2 (cross-zone us-ash).
        let manifest = GraphManifest {
            schema: GRAPH_SCHEMA.into(),
            idempotency_key: "tier1-fanout-graph".into(),
            nodes: vec![
                GraphNode {
                    node: "n0".into(),
                    after: vec![],
                    input_refs: vec![],
                    artifact_outputs: vec![ArtifactOutput {
                        name: "bundle.bin".into(),
                        cas_publish: true,
                        ttl_secs: 3600,
                        media_type: None,
                    }],
                    artifact_inputs: vec![],
                    retries: 0,
                    spec: mk_spec("t1-n0", vec!["bundle.bin"], vec!["role-a"]),
                },
                GraphNode {
                    node: "n1".into(),
                    after: vec![],
                    input_refs: vec![],
                    artifact_outputs: vec![],
                    artifact_inputs: vec![ArtifactInput {
                        from_node: Some("n0".into()),
                        output: Some("bundle.bin".into()),
                        sha256: None,
                        mount_as: "/inputs/bundle.bin".into(),
                        required: true,
                        presigned_url: Some(tier2_url.clone()),
                    }],
                    retries: 0,
                    spec: mk_spec("t1-n1", vec![], vec!["role-b"]),
                },
                GraphNode {
                    node: "n2".into(),
                    after: vec![],
                    input_refs: vec![],
                    artifact_outputs: vec![],
                    artifact_inputs: vec![ArtifactInput {
                        from_node: Some("n0".into()),
                        output: Some("bundle.bin".into()),
                        sha256: None,
                        mount_as: "/inputs/bundle.bin".into(),
                        required: true,
                        presigned_url: Some(tier2_url.clone()),
                    }],
                    retries: 0,
                    spec: mk_spec("t1-n2", vec![], vec!["role-c"]),
                },
            ],
        };
        sched.submit_graph(&manifest).unwrap();

        let mk_ad = |label: &str, zone: &str, peer_url: Option<&str>| {
            let mut obj = json!({
                "labels": [label],
                "profiles": [{"name": "ci", "classes": ["ci"]}],
                "allowed_submitters": [],
                "slots": 1,
                "cpus": 2,
                "memory_bytes": 2u64 << 30,
                "disk_bytes": 10u64 << 30,
                "free_cpus": 2,
                "free_memory_bytes": 2u64 << 30,
                "free_disk_bytes": 10u64 << 30,
                "running": 0,
                "vetoed": false,
                "can_claim": true,
                "net_zone": zone
            });
            if let Some(u) = peer_url {
                obj["cas_peer_url"] = json!(u);
            }
            obj
        };

        // 1. Worker A (eu-hel1, advertising cas_peer_url) claims & completes n0.
        let (c0, _) = request(
            &addr,
            &server_key,
            Some(&wa_tok),
            "claim",
            json!({"ad": mk_ad("role-a", "eu-hel1", Some(&wa_peer_url))}),
            &[],
        )
        .unwrap();
        request(
            &addr,
            &server_key,
            Some(&wa_tok),
            "upload",
            json!({"job_id": c0["job"]["id"], "generation": c0["generation"], "path": "bundle.bin"}),
            payload,
        )
        .unwrap();
        request(
            &addr,
            &server_key,
            Some(&wa_tok),
            "report",
            json!({"job_id": c0["job"]["id"], "generation": c0["generation"], "outcome": "succeeded", "reason": "ok", "exit_code": 0, "missing_outputs": []}),
            &[],
        )
        .unwrap();

        // Remove server's copy of the blob so ANY accidental fallback to server get-blob would FAIL!
        let srv_blob_path = srv_state.join("blobs").join(&payload_handle.sha256);
        assert!(srv_blob_path.is_file());
        std::fs::remove_file(&srv_blob_path).unwrap();

        let mk_ctx = |state_dir: &Path, zone: &str, tok: String| {
            let cfg_path = state_dir.with_extension("json");
            std::fs::write(
                &cfg_path,
                json!({
                    "state_dir": state_dir,
                    "slots": 1,
                    "cpus": 2,
                    "memory_bytes": 2u64 << 30,
                    "disk_bytes": 10u64 << 30,
                    "net_zone": zone,
                    "profiles": {"ci": {"argv": ["/bin/true"], "classes": ["ci"]}}
                })
                .to_string(),
            )
            .unwrap();
            let cfg = load_config(&cfg_path).unwrap();
            Ctx {
                addr: addr.clone(),
                server_key: server_key.clone(),
                token: tok,
                #[cfg(target_os = "linux")]
                gpu_duty_disabled: Arc::new(AtomicBool::new(false)),
                cfg,
                governor: None,
                bundles: Arc::new(BundleCache::new(state_dir.join("bundles"), 0)),
                devices: Arc::new(Mutex::new((None, BTreeMap::new()))),
                identities: Arc::new(Mutex::new((None, BTreeMap::new()))),
                images: Arc::new(Mutex::new(ImageCache::default())),
                image_gates: Arc::new(Mutex::new(BTreeMap::new())),
                manifests: Arc::new(Mutex::new(BTreeMap::new())),
                cuda_probe: Arc::new(Mutex::new(CudaProbeState::default())),
                cached_oci_digests: Arc::new(Mutex::new((None, vec![]))),
                self_report: Arc::default(),
                fetcher: Arc::new(ImageFetcher::new(state_dir, shared::ImageLimits::default())),
            }
        };

        // 2. (a) Same-zone Worker B (eu-hel1, cold CAS) claims n1 -> gets peer_url + HMAC peer_token!
        let (c1, _) = request(
            &addr,
            &server_key,
            Some(&wb_tok),
            "claim",
            json!({"ad": mk_ad("role-b", "eu-hel1", None)}),
            &[],
        )
        .unwrap();
        let n1_job: Job = serde_json::from_value(c1["job"].clone()).unwrap();
        assert_eq!(
            n1_job.resolved_artifact_inputs[0].peer_url.as_deref(),
            Some(wa_peer_url.as_str())
        );
        assert!(n1_job.resolved_artifact_inputs[0].peer_token.is_some());
        // Ephemeral peer_token must NEVER be persisted to server job JSON on disk.
        let disk_n1 =
            std::fs::read_to_string(srv_state.join("jobs").join(format!("{}.json", n1_job.id)))
                .unwrap();
        assert!(!disk_n1.contains("peer_token"));

        let ctx_b = mk_ctx(&w_b_state, "eu-hel1", wb_tok);
        let att_b = dir.join("att-b");
        std::fs::create_dir_all(&att_b).unwrap();
        let (mounts_b, mpath_b) =
            stage_job_cas_inputs(&ctx_b, &n1_job, c1["generation"].as_u64().unwrap(), &att_b)
                .unwrap();
        assert_eq!(std::fs::read(&mounts_b[0].0).unwrap(), payload);
        let rows_b: serde_json::Value =
            serde_json::from_slice(&std::fs::read(mpath_b.unwrap()).unwrap()).unwrap();
        assert_eq!(rows_b[0]["tier"], "same_zone_peer");
        assert_eq!(peer_srv.served_hits(), 1);
        assert_eq!(tier2_hits.load(Ordering::Relaxed), 0);

        // 3. (b) Cross-zone Worker C (us-ash, cold CAS) claims n2 -> NO peer_url / peer_token minted!
        let (c2, _) = request(
            &addr,
            &server_key,
            Some(&wc_tok),
            "claim",
            json!({"ad": mk_ad("role-c", "us-ash", None)}),
            &[],
        )
        .unwrap();
        let n2_job: Job = serde_json::from_value(c2["job"].clone()).unwrap();
        assert!(n2_job.resolved_artifact_inputs[0].peer_url.is_none());
        assert!(n2_job.resolved_artifact_inputs[0].peer_token.is_none());
        assert_eq!(
            n2_job.resolved_artifact_inputs[0].presigned_url.as_deref(),
            Some(tier2_url.as_str())
        );
        let ctx_c = mk_ctx(&w_c_state, "us-ash", wc_tok);
        let att_c = dir.join("att-c");
        std::fs::create_dir_all(&att_c).unwrap();
        let (mounts_c, mpath_c) =
            stage_job_cas_inputs(&ctx_c, &n2_job, c2["generation"].as_u64().unwrap(), &att_c)
                .unwrap();
        assert_eq!(std::fs::read(&mounts_c[0].0).unwrap(), payload);
        let rows_c: serde_json::Value =
            serde_json::from_slice(&std::fs::read(mpath_c.unwrap()).unwrap()).unwrap();
        assert_eq!(rows_c[0]["tier"], "presigned_remote");
        // PeerCasServer was NOT hit by cross-zone worker C.
        assert_eq!(peer_srv.served_hits(), 1);
        assert_eq!(tier2_hits.load(Ordering::Relaxed), 1);

        // 4. (c) Tampered peer returns corrupt bytes -> SHA-256 fails closed -> clean fallthrough to Tier 2!
        let rogue_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let rogue_addr = rogue_listener.local_addr().unwrap();
        std::thread::spawn(move || {
            if let Ok((mut s, _)) = rogue_listener.accept() {
                let mut buf = [0u8; 2048];
                let _ = s.read(&mut buf);
                let bad = b"CORRUPTED-TAMPERED-PAYLOAD";
                let hdr = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    bad.len()
                );
                let _ = s.write_all(hdr.as_bytes());
                let _ = s.write_all(bad);
                let _ = s.flush();
            }
        });
        let mut tampered_job = n1_job.clone();
        tampered_job.resolved_artifact_inputs[0].peer_url = Some(format!("http://{rogue_addr}"));
        let ctx_d = mk_ctx(&w_d_state, "eu-hel1", wd_tok);
        let att_d = dir.join("att-d");
        std::fs::create_dir_all(&att_d).unwrap();
        let (mounts_d, mpath_d) = stage_job_cas_inputs(
            &ctx_d,
            &tampered_job,
            c1["generation"].as_u64().unwrap(),
            &att_d,
        )
        .unwrap();
        assert_eq!(std::fs::read(&mounts_d[0].0).unwrap(), payload);
        let rows_d: serde_json::Value =
            serde_json::from_slice(&std::fs::read(mpath_d.unwrap()).unwrap()).unwrap();
        assert_eq!(rows_d[0]["tier"], "presigned_remote");
        assert_eq!(tier2_hits.load(Ordering::Relaxed), 2);

        drop(peer_srv);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn podman_with_presence_files_bypasses_delegated_cgroup_refusal_and_requeues_on_pause() {
        // Ungoverned rootless Podman worker with presence_files (e.g. WSL2 podman-wgpc)
        // must NOT be refused for lacking a host pause_scope cgroup.
        assert!(!requires_delegated_pause_cgroup(
            true,  // presence_files configured
            false, // no governor job_cg
            false, // no host pause_scope
            false, // no gpu_duty
            true,  // rootless Podman container custody active
        ));
        // Host profile without any delegated cgroup must STILL refuse fail-closed.
        assert!(requires_delegated_pause_cgroup(
            true, false, false, false, false
        ));
        // Host profile with pause_scope or governor cgroup is accepted.
        assert!(!requires_delegated_pause_cgroup(
            true, false, true, false, false
        ));
        assert!(!requires_delegated_pause_cgroup(
            true, true, false, false, false
        ));

        // On owner pause (pause_now=true), ungoverned container cleanly triggers
        // stop_attempt(&container, ...) + owner-pause-requeued eviction.
        assert!(container_needs_owner_pause_requeue(
            true, false, false, false, true
        ));
        assert!(!container_needs_owner_pause_requeue(
            true, false, false, false, false
        ));
        // Governed container uses its cgroup freeze path unless policy requests requeue.
        assert!(!container_needs_owner_pause_requeue(
            true, true, false, false, true
        ));

        // Verify resolve_live_exe recovers from Linux atomic-replace "(deleted)" suffix.
        let dir = std::env::temp_dir().join(format!("farmd-exe-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let bin = dir.join("farmd");
        std::fs::write(&bin, b"elf").unwrap();
        let deleted = PathBuf::from(format!("{} (deleted)", bin.display()));
        assert_eq!(resolve_live_exe(deleted), bin);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cuda_smoke_probe_gates_gpu_eligibility_and_skips_active_gpu_jobs() {
        let dir = std::env::temp_dir().join(format!(
            "farmd-cuda-probe-test-{}-{}",
            std::process::id(),
            now_ms()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        // 1. Direct bounded probe checks: pass, fail, empty stdout, and timeout kill.
        let ok_probe = shared::CudaProbeConfig {
            enabled: true,
            argv: vec![
                "/bin/sh".into(),
                "-c".into(),
                "echo RTX-5080,16384MiB".into(),
            ],
            timeout_secs: 5,
            interval_secs: 60,
        };
        assert_eq!(
            run_cuda_smoke_probe(&ok_probe).unwrap(),
            "RTX-5080,16384MiB"
        );

        let fail_probe = shared::CudaProbeConfig {
            enabled: true,
            argv: vec![
                "/bin/sh".into(),
                "-c".into(),
                "echo no-gpu >&2; exit 2".into(),
            ],
            timeout_secs: 5,
            interval_secs: 60,
        };
        assert!(run_cuda_smoke_probe(&fail_probe)
            .unwrap_err()
            .contains("cuda-probe-exit-2"));

        let empty_probe = shared::CudaProbeConfig {
            enabled: true,
            argv: vec!["/bin/true".into()],
            timeout_secs: 5,
            interval_secs: 60,
        };
        assert!(run_cuda_smoke_probe(&empty_probe)
            .unwrap_err()
            .contains("cuda-probe-empty"));

        let hang_probe = shared::CudaProbeConfig {
            enabled: true,
            argv: vec!["/bin/sh".into(), "-c".into(), "sleep 10".into()],
            timeout_secs: 1,
            interval_secs: 60,
        };
        assert!(run_cuda_smoke_probe(&hang_probe)
            .unwrap_err()
            .contains("cuda-probe-timeout"));

        // 2. Worker config with cuda_probe enabled: fail-closed when pending/failed, open when passed.
        let marker = dir.join("probe-ran.marker");
        let cfg_path = dir.join("worker.json");
        std::fs::write(
            &cfg_path,
            json!({
                "state_dir": dir.join("state"),
                "slots": 2,
                "cpus": 8,
                "memory_bytes": 16u64 << 30,
                "disk_bytes": 20u64 << 30,
                "gpu_memory_bytes": 16u64 << 30,
                "cuda_probe": {
                    "enabled": true,
                    "argv": ["/bin/sh", "-c", format!("echo ok > {}; echo RTX-5080", marker.display())],
                    "timeout_secs": 5,
                    "interval_secs": 10
                },
                "profiles": {
                    "nn-train-cuda": {"argv": ["/bin/true"], "classes": ["batch"]},
                    "cpu-work": {"argv": ["/bin/true"], "classes": ["backfill"]}
                }
            })
            .to_string(),
        )
        .unwrap();
        let cfg = load_config(&cfg_path).unwrap();

        let ad_failed = advertise_probed(
            &cfg,
            &[],
            None,
            &generated_labels(&cfg, &DeviceProbes::new(), Some("failed")),
            &BTreeMap::new(),
            &ImageProbes::new(),
            Some("failed"),
        );
        validate_ad(&ad_failed).unwrap();
        assert_eq!(ad_failed.cuda_probe_status.as_deref(), Some("failed"));
        assert_eq!(ad_failed.free_gpu_memory_bytes, Some(0));
        assert!(!ad_failed.labels.iter().any(|l| l == "cuda"));
        assert!(!ad_failed.labels.iter().any(|l| l == "cuda-verified"));

        let ad_passed = advertise_probed(
            &cfg,
            &[],
            None,
            &generated_labels(&cfg, &DeviceProbes::new(), Some("passed")),
            &BTreeMap::new(),
            &ImageProbes::new(),
            Some("passed"),
        );
        validate_ad(&ad_passed).unwrap();
        assert_eq!(ad_passed.cuda_probe_status.as_deref(), Some("passed"));
        assert_eq!(ad_passed.free_gpu_memory_bytes, Some(16u64 << 30));
        assert!(ad_passed.labels.iter().any(|l| l == "cuda"));
        assert!(ad_passed.labels.iter().any(|l| l == "cuda-verified"));

        // Admission gates GPU job when probe failed, permits CPU job, permits GPU job when passed.
        let mk_job = |id: &str, profile: &str, class: &str| -> Job {
            serde_json::from_value(json!({
                "schema":"farmd/job/v1","id":id,"sequence":1,"submitter":"me","body_sha256":"0".repeat(64),
                "state":"running","submitted_ms":0,"updated_ms":0,"attempts":[],"cancel_requested":false,
                "log_bytes":0,"log_truncated":false,"artifacts":[],"missing_outputs":[],"stale_rejections":[],
                "result_reason":null,"exit_code":null,"progress":null,
                "spec":{
                    "idempotency_key":id,"label":id,"class":class,"profile":profile,
                    "input":{"kind":"none"},
                    "resources":{"cpus":2,"memory_bytes":1u64 << 30,"disk_bytes":0,"exclusive":false},
                    "requirements":[],"timeout_secs":60,"max_attempts":1,"outputs":[]
                }
            }))
            .unwrap()
        };
        let gpu_job = mk_job("job-gpu", "nn-train-cuda", "batch");
        let cpu_job = mk_job("job-cpu", "cpu-work", "backfill");

        let mut running: Running = vec![];
        let failed_probes = HostProbes {
            cuda_status: Some("failed"),
            ..HostProbes::default()
        };
        match admit(&cfg, None, &mut running, &gpu_job, 1, &failed_probes) {
            Admission::Refused(r) => assert!(r.contains("cuda-probe-unhealthy"), "{r}"),
            _ => panic!("GPU job must be refused when CUDA probe failed"),
        }
        assert!(matches!(
            admit(&cfg, None, &mut running, &cpu_job, 1, &failed_probes),
            Admission::Admitted(_, _)
        ));
        running.clear();
        let passed_probes = HostProbes {
            cuda_status: Some("passed"),
            ..HostProbes::default()
        };
        assert!(matches!(
            admit(&cfg, None, &mut running, &gpu_job, 1, &passed_probes),
            Admission::Admitted(_, _)
        ));
        assert!(running[0].is_gpu);

        // 3. Idle-only refresh invariant: NEVER probes while a GPU job is running!
        let ctx = Ctx {
            addr: "127.0.0.1:1".into(),
            server_key: "0".repeat(64),
            token: "tok".into(),
            #[cfg(target_os = "linux")]
            gpu_duty_disabled: Arc::new(AtomicBool::new(false)),
            cfg,
            governor: None,
            bundles: Arc::new(BundleCache::new(dir.join("bundles"), 0)),
            devices: Arc::new(Mutex::new((None, BTreeMap::new()))),
            identities: Arc::new(Mutex::new((None, BTreeMap::new()))),
            images: Arc::new(Mutex::new(ImageCache::default())),
            image_gates: Arc::new(Mutex::new(BTreeMap::new())),
            manifests: Arc::new(Mutex::new(BTreeMap::new())),
            cuda_probe: Arc::new(Mutex::new(CudaProbeState::default())),
            cached_oci_digests: Arc::new(Mutex::new((None, vec![]))),
            self_report: Arc::default(),
            fetcher: Arc::new(ImageFetcher::new(&dir, shared::ImageLimits::default())),
        };
        maybe_refresh_cuda_probe(&ctx, &running);
        assert!(
            !marker.exists(),
            "CUDA probe MUST NOT run while a GPU job is active"
        );
        assert_eq!(lock_recover(&ctx.cuda_probe).status, "pending");

        // Once GPU job finishes (idle), probe runs and flips status -> passed!
        maybe_refresh_cuda_probe(&ctx, &[]);
        assert!(marker.exists(), "CUDA probe should run once idle");
        assert_eq!(lock_recover(&ctx.cuda_probe).status, "passed");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn generic_signed_oci_runner_routes_by_resources_without_profiles() {
        let dir = std::env::temp_dir().join(format!(
            "farmd-oci-runner-test-{}-{}",
            std::process::id(),
            now_ms()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let digest_a = "a".repeat(64);
        let digest_b = "b".repeat(64);
        let selfplay_img = format!("localhost/workload-selfplay@sha256:{digest_a}");
        let ci_img = format!("ghcr.io/example-org/validate@sha256:{digest_b}");
        let untrusted_img = format!("docker.io/evil/miner@sha256:{}", "c".repeat(64));

        // Small 2-CPU / 2-GiB box with ZERO legacy profiles — only `oci_runner`.
        let small_path = dir.join("small.json");
        std::fs::write(
            &small_path,
            json!({
                "state_dir": dir.join("small-state"),
                "slots": 1,
                "cpus": 2,
                "memory_bytes": 2u64 << 30,
                "disk_bytes": 10u64 << 30,
                "oci_runner": {
                    "classes": ["backfill", "ci"],
                    "networks": ["none"],
                    "allowed_image_prefixes": ["localhost/workload-", "ghcr.io/example-org/"],
                    "allow_gpu": false
                }
            })
            .to_string(),
        )
        .unwrap();
        let small_cfg = load_config(&small_path).unwrap();
        assert!(small_cfg.profiles.is_empty());
        let small_ad = advertise_probed(
            &small_cfg,
            &[],
            None,
            &generated_labels(&small_cfg, &DeviceProbes::new(), None),
            &BTreeMap::new(),
            &ImageProbes::new(),
            None,
        );
        validate_ad(&small_ad).unwrap();
        assert!(small_ad.labels.iter().any(|l| l == "podman-oci"));

        // Big 16-CPU / 32-GiB / 16-GiB-GPU box with `oci_runner` (`allow_gpu: true`) + CUDA probe.
        let big_path = dir.join("big.json");
        std::fs::write(
            &big_path,
            json!({
                "state_dir": dir.join("big-state"),
                "slots": 4,
                "cpus": 16,
                "memory_bytes": 32u64 << 30,
                "disk_bytes": 100u64 << 30,
                "gpu_memory_bytes": 16u64 << 30,
                "cuda_probe": {"enabled": true},
                "oci_runner": {
                    "classes": ["backfill", "ci", "batch"],
                    "networks": ["none"],
                    "allowed_image_prefixes": ["localhost/workload-", "ghcr.io/example-org/"],
                    "allowed_digests": [digest_b.clone()],
                    "allow_gpu": true
                }
            })
            .to_string(),
        )
        .unwrap();
        let big_cfg = load_config(&big_path).unwrap();
        let big_ad_unverified = advertise_probed(
            &big_cfg,
            &[],
            None,
            &generated_labels(&big_cfg, &DeviceProbes::new(), Some("failed")),
            &BTreeMap::new(),
            &ImageProbes::new(),
            Some("failed"),
        );
        let big_ad_verified = advertise_probed(
            &big_cfg,
            &[],
            None,
            &generated_labels(&big_cfg, &DeviceProbes::new(), Some("passed")),
            &BTreeMap::new(),
            &ImageProbes::new(),
            Some("passed"),
        );

        let mk_spec = |key: &str,
                       class: &str,
                       cpus: u64,
                       mem_gib: u64,
                       img: Option<&str>,
                       reqs: Vec<&str>| SubmitBody {
            idempotency_key: key.into(),
            label: key.into(),
            class: class.into(),
            profile: shared::GENERIC_OCI_PROFILE.into(),
            input: Input {
                kind: "none".into(),
                blob_sha256: None,
                commit: None,
                tree: None,
            },
            resources: Resources {
                cpus,
                cpu_millicores: None,
                memory_bytes: mem_gib << 30,
                disk_bytes: 0,
                exclusive: false,
            },
            requirements: reqs.into_iter().map(String::from).collect(),
            timeout_secs: 600,
            max_attempts: 1,
            outputs: vec![],
            network: "none".into(),
            classification: "undecided".into(),
            approval_ref: None,
            validate: None,
            placement: "foreground".into(),
            category: Some("self-play".into()),
            oci_image: img.map(String::from),
            caches: vec![],
        };

        // Spec validation rejects missing or mutable-tag oci_image.
        assert!(validate_spec(&mk_spec("bad1", "backfill", 2, 1, None, vec![]), false).is_err());
        assert!(validate_spec(
            &mk_spec(
                "bad2",
                "backfill",
                2,
                1,
                Some("localhost/workload-selfplay:latest"),
                vec![]
            ),
            false
        )
        .is_err());

        let sp_spec = mk_spec("sp", "backfill", 2, 1, Some(&selfplay_img), vec![]);
        let ci_spec = mk_spec("ci", "ci", 8, 16, Some(&ci_img), vec![]);
        let evil_spec = mk_spec("evil", "backfill", 1, 1, Some(&untrusted_img), vec![]);
        let gpu_spec = mk_spec("gpu", "batch", 4, 8, Some(&ci_img), vec!["cuda"]);
        validate_spec(&sp_spec, false).unwrap();
        validate_spec(&ci_spec, false).unwrap();
        validate_spec(&gpu_spec, false).unwrap();

        // Small box takes self-play by emergent CPU/RAM, rejects 8-CPU CI, rejects untrusted image, rejects GPU.
        assert!(crate::server::static_fit(&small_ad, &sp_spec, "me"));
        assert!(!crate::server::static_fit(&small_ad, &ci_spec, "me"));
        assert!(!crate::server::static_fit(&small_ad, &evil_spec, "me"));
        assert!(!crate::server::static_fit(&small_ad, &gpu_spec, "me"));

        // Big box takes all three statically, and admits GPU job ONLY once CUDA probe passes.
        assert!(crate::server::static_fit(&big_ad_verified, &sp_spec, "me"));
        assert!(crate::server::static_fit(&big_ad_verified, &ci_spec, "me"));
        assert!(crate::server::static_fit(&big_ad_verified, &gpu_spec, "me"));

        let gpu_job: Job = serde_json::from_value(json!({
            "schema":"farmd/job/v1","id":"job-oci-gpu","sequence":1,"submitter":"me","body_sha256":"0".repeat(64),
            "state":"queued","submitted_ms":0,"updated_ms":0,"attempts":[],"cancel_requested":false,
            "log_bytes":0,"log_truncated":false,"artifacts":[],"missing_outputs":[],"stale_rejections":[],
            "result_reason":null,"exit_code":null,"progress":null,
            "spec": gpu_spec
        }))
        .unwrap();
        let sp_job: Job = serde_json::from_value(json!({
            "schema":"farmd/job/v1","id":"job-oci-sp","sequence":2,"submitter":"me","body_sha256":"0".repeat(64),
            "state":"queued","submitted_ms":0,"updated_ms":0,"attempts":[],"cancel_requested":false,
            "log_bytes":0,"log_truncated":false,"artifacts":[],"missing_outputs":[],"stale_rejections":[],
            "result_reason":null,"exit_code":null,"progress":null,
            "spec": sp_spec
        }))
        .unwrap();

        // Server current_fit & worker admit both refuse GPU job until CUDA probe passes.
        assert!(!crate::server::static_fit(&small_ad, &gpu_spec, "me"));
        assert_eq!(big_ad_unverified.free_gpu_memory_bytes, Some(0));
        let mut running: Running = vec![];
        match admit(
            &big_cfg,
            None,
            &mut running,
            &gpu_job,
            1,
            &HostProbes {
                cuda_status: Some("failed"),
                ..HostProbes::default()
            },
        ) {
            Admission::Refused(r) => assert!(r.contains("cuda-probe-unhealthy"), "{r}"),
            _ => panic!("expected CUDA refusal on unverified GPU worker"),
        }
        // Once CUDA probe passed, synthesized hardened podman profile is admitted with empty argv (image ENTRYPOINT) & read-only rootfs.
        match admit(
            &big_cfg,
            None,
            &mut running,
            &gpu_job,
            1,
            &HostProbes {
                cuda_status: Some("passed"),
                ..HostProbes::default()
            },
        ) {
            Admission::Admitted(prof, _) => {
                assert_eq!(prof.executor.kind, "podman");
                assert_eq!(prof.executor.image.as_deref(), Some(ci_img.as_str()));
                assert!(!prof.executor.writable_rootfs);
                assert!(prof.argv.is_empty());
                assert_eq!(prof.network, "none");
            }
            other => panic!(
                "expected admission, got {:?}",
                matches!(other, Admission::Duplicate)
            ),
        }
        // Small box admits self-play OCI job directly without any named profile!
        let mut small_running: Running = vec![];
        assert!(matches!(
            admit(
                &small_cfg,
                None,
                &mut small_running,
                &sp_job,
                1,
                &HostProbes::default()
            ),
            Admission::Admitted(_, _)
        ));

        // Verify Podman digest parser deduplicates, sorts, strips sha256:, skips <none>, and caps at 256.
        let d1 = "1".repeat(64);
        let d2 = "2".repeat(64);
        let raw = format!("<none>\nsha256:{d2}\nnot-a-digest\nsha256:{d1}\n{d2}\n");
        assert_eq!(parse_podman_image_digests(&raw), vec![d1, d2]);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn oci_runner_cache_pools_slot_locking_egress_and_runtime_digests() {
        let dir = std::env::temp_dir().join(format!(
            "farmd-oci-cache-pools-{}-{}",
            std::process::id(),
            now_ms()
        ));
        let target_root = dir.join("slots_target");
        let reg_dir = dir.join("cargo_reg");
        let wrapper_path = dir.join("fake-podman");
        std::fs::create_dir_all(&target_root).unwrap();
        std::fs::create_dir_all(&reg_dir).unwrap();
        std::fs::write(&wrapper_path, b"#!/bin/sh\nexec /usr/bin/podman \"$@\"\n").unwrap();

        let cfg_raw = json!({
            "state_dir": dir.join("state"),
            "slots": 2,
            "cpus": 8,
            "memory_bytes": 16u64 << 30,
            "disk_bytes": 40u64 << 30,
            "allowed_submitters": ["owner", "peer"],
            "profiles": {},
            "oci_runner": {
                "classes": ["ci"],
                "placements": ["foreground"],
                "networks": ["none", "egress"],
                "egress_submitters": ["owner"],
                "allowed_image_prefixes": ["localhost/farmd-worker-ci@"],
                "binary": wrapper_path,
                "pids": 512,
                "empty_mounts": ["/scratch"],
                "cache_pools": {
                    "target": {
                        "path": target_root,
                        "target": "/cache/target",
                        "max_mode": "slot-rw"
                    },
                    "cargo-registry": {
                        "path": reg_dir,
                        "target": "/cache/cargo-registry",
                        "max_mode": "ro",
                        "write_submitters": ["owner"]
                    }
                }
            }
        });
        let cfg_path = dir.join("worker.json");
        std::fs::write(&cfg_path, cfg_raw.to_string()).unwrap();
        let cfg = load_config(&cfg_path).unwrap();

        // Duplicate or nested target across two pools refused.
        let mut dup_raw = cfg_raw.clone();
        dup_raw["oci_runner"]["cache_pools"]["dup"] = json!({
            "path": dir.join("dup"),
            "target": "/cache/target",
            "max_mode": "ro"
        });
        let dup_path = dir.join("dup.json");
        std::fs::write(&dup_path, dup_raw.to_string()).unwrap();
        assert!(load_config(&dup_path).is_err());

        let mut nested_raw = cfg_raw;
        nested_raw["oci_runner"]["cache_pools"]["nested"] = json!({
            "path": dir.join("nested"),
            "target": "/cache/target/sub",
            "max_mode": "ro"
        });
        let nested_path = dir.join("nested.json");
        std::fs::write(&nested_path, nested_raw.to_string()).unwrap();
        assert!(load_config(&nested_path).is_err());

        // Wire advertisement carries auto-computed wrapper SHA-256 and pool names/modes only (no host paths!).
        let ad = oci_runner_ad(cfg.oci_runner.as_ref().unwrap());
        assert!(ad.valid());
        assert_eq!(
            ad.cache_pools.get("target").map(String::as_str),
            Some("slot-rw")
        );
        assert_eq!(
            ad.cache_pools.get("cargo-registry").map(String::as_str),
            Some("ro")
        );
        assert_eq!(
            ad.runtime_digests.get("wrapper").map(String::as_str),
            Some(sha256_hex(b"#!/bin/sh\nexec /usr/bin/podman \"$@\"\n").as_str())
        );
        let ad_wire = serde_json::to_string(&ad).unwrap();
        assert!(
            !ad_wire.contains(&target_root.display().to_string()),
            "{ad_wire}"
        );

        let full_ad = advertise_probed(
            &cfg,
            &[],
            None,
            &generated_labels(&cfg, &DeviceProbes::new(), None),
            &BTreeMap::new(),
            &ImageProbes::new(),
            None,
        );
        let img = format!("localhost/farmd-worker-ci@sha256:{}", "c".repeat(64));
        let mk_job = |id: &str, submitter: &str, network: &str, caches: Vec<(&str, &str)>| -> Job {
            let spec = SubmitBody {
                idempotency_key: id.into(),
                label: id.into(),
                class: "ci".into(),
                profile: shared::GENERIC_OCI_PROFILE.into(),
                input: Input {
                    kind: "none".into(),
                    blob_sha256: None,
                    commit: None,
                    tree: None,
                },
                resources: Resources {
                    cpus: 4,
                    cpu_millicores: None,
                    memory_bytes: 4u64 << 30,
                    disk_bytes: 0,
                    exclusive: false,
                },
                requirements: vec![],
                timeout_secs: 600,
                max_attempts: 1,
                outputs: vec![],
                network: network.into(),
                classification: "undecided".into(),
                approval_ref: None,
                validate: None,
                placement: "foreground".into(),
                category: None,
                oci_image: Some(img.clone()),
                caches: caches
                    .into_iter()
                    .map(|(n, m)| CacheRequest {
                        name: n.into(),
                        mode: m.into(),
                    })
                    .collect(),
            };
            validate_spec(&spec, false).unwrap();
            serde_json::from_value(json!({
                "schema":"farmd/job/v1","id":id,"sequence":1,"submitter":submitter,"body_sha256":"0".repeat(64),
                "state":"queued","submitted_ms":0,"updated_ms":0,"attempts":[],"cancel_requested":false,
                "log_bytes":0,"log_truncated":false,"artifacts":[],"missing_outputs":[],"stale_rejections":[],
                "result_reason":null,"exit_code":null,"progress":null,
                "spec": spec
            })).unwrap()
        };

        // Normal CI job (offline, target:rw, cargo-registry:ro) fits both owner and peer.
        let ci_job = mk_job(
            "job-ci",
            "peer",
            "none",
            vec![("target", "rw"), ("cargo-registry", "ro")],
        );
        assert!(crate::server::static_fit(&full_ad, &ci_job.spec, "peer"));
        let prof = synthesize_oci_profile(&cfg, &ci_job).unwrap().unwrap();
        assert_eq!(prof.executor.empty_mounts, vec!["/scratch"]);

        // Deps job (egress, cargo-registry:rw) fits owner, refused for peer!
        let deps_ok = mk_job(
            "job-deps-ok",
            "owner",
            "egress",
            vec![("cargo-registry", "rw")],
        );
        let deps_denied = mk_job(
            "job-deps-no",
            "peer",
            "egress",
            vec![("cargo-registry", "rw")],
        );
        assert!(crate::server::static_fit(&full_ad, &deps_ok.spec, "owner"));
        assert!(!crate::server::static_fit(
            &full_ad,
            &deps_denied.spec,
            "peer"
        ));
        assert!(synthesize_oci_profile(&cfg, &deps_ok).is_ok());
        assert!(synthesize_oci_profile(&cfg, &deps_denied).is_err());

        // Per-slot flock isolation: 2 concurrent slot-rw requests acquire slot-1 and slot-2; 3rd fails busy.
        let a1 = dir.join("att1");
        let a2 = dir.join("att2");
        let a3 = dir.join("att3");
        std::fs::create_dir_all(&a1).unwrap();
        std::fs::create_dir_all(&a2).unwrap();
        std::fs::create_dir_all(&a3).unwrap();
        let (m1, locks1) = prepare_oci_cache_mounts(&cfg, &ci_job, &a1).unwrap();
        let (m2, locks2) = prepare_oci_cache_mounts(&cfg, &ci_job, &a2).unwrap();
        assert_eq!(m1[0].0, target_root.join("slot-1"));
        assert_eq!(m2[0].0, target_root.join("slot-2"));
        assert!(m1[0].2 && !m1[1].2);
        let busy = prepare_oci_cache_mounts(&cfg, &ci_job, &a3).unwrap_err();
        assert!(busy.contains("cache-slot-busy"), "{busy}");
        drop(locks1);
        drop(locks2);

        // :fresh mounts an isolated empty per-attempt directory (works on both slot-rw and ro pools).
        let fresh_job = mk_job(
            "job-fresh",
            "owner",
            "none",
            vec![("target", "fresh"), ("cargo-registry", "fresh")],
        );
        let (mf, _lf) = prepare_oci_cache_mounts(&cfg, &fresh_job, &a3).unwrap();
        assert_eq!(mf[0].0, a3.join("fresh-cache/target"));
        assert_eq!(mf[0].1, "/cache/target");
        assert!(mf[0].2);
        assert!(mf[0].0.is_dir());
        assert_eq!(mf[1].0, a3.join("fresh-cache/cargo-registry"));
        assert_eq!(mf[1].1, "/cache/cargo-registry");
        assert!(mf[1].2);
        assert!(mf[1].0.is_dir());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn gpu_model_parses_nvidia_smi_and_proc_information() {
        assert_eq!(
            parse_nvidia_smi_gpu_model("NVIDIA GeForce RTX 5090, 32607 MiB").as_deref(),
            Some("NVIDIA GeForce RTX 5090")
        );
        assert_eq!(parse_nvidia_smi_gpu_model(" , 12000 MiB"), None);

        let dir = std::env::temp_dir().join(format!("farmd-gpu-proc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("0000:01:00.0")).unwrap();
        std::fs::create_dir_all(dir.join("0000:02:00.0")).unwrap();
        std::fs::write(
            dir.join("0000:01:00.0/information"),
            "Model: \t\t NVIDIA GeForce RTX 4090\nIRQ: \t\t 145\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("0000:02:00.0/information"),
            "Model: \t\t NVIDIA GeForce RTX 4090\nIRQ: \t\t 146\n",
        )
        .unwrap();
        assert_eq!(
            detect_nvidia_proc_gpu_model(&dir).as_deref(),
            Some("2x NVIDIA GeForce RTX 4090")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
