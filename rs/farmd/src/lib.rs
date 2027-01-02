//! A trusted-machine pull-worker job farm prototype. The farm
//! itself is Linux; Windows gets the client alone, over numeric
//! loopback TCP, and the modules that run a server or a worker
//! aren't built there at all.
//!
//! The reference server holds durable file-per-record state; workers dial
//! out, claim only when local admission allows (config, veto file, current
//! accounting, and, for governed profiles, foreground presence), run
//! worker-configured profiles (a job record never carries a command),
//! renew a fenced lease, and return logs and declared artifacts. The same
//! client verbs also run on HTCondor (see `htcondor`). No wide-area safety
//! is claimed for the reference transport: there is no TLS and no public
//! listener, numeric loopback or a Unix socket only. One bounded
//! second-machine trial ran 4/4 jobs on 0.2.0 over an existing
//! interactive SSH master, with departures named in
//! `common/docs/farmd/OSS_HANDOFF.md`, plus a passive install reported
//! at 38 jobs with its breakdown unreconciled, so a first SSH run is
//! still a trial. See
//! `ai_docs/plans/2026-12-12-job-farm-prototype.md`.
//!
//! Deliberate simplifications, all inside the plan's seams: connections are
//! read concurrently under an overall deadline but transactions serialise
//! on one lock, every transaction reloads the records from disk, the log on the server is the
//! current/last attempt's (a fresh claim resets log and artifacts; attempt
//! history keeps the reasons), and a `get-log` verb joins the plan's verb
//! list because collecting a durable log needs it. The optional
//! foreground-aware governor (`governor`, where it's built) governs
//! host profiles and Podman `network="none"` profiles (`--cgroups=split`
//! in the job cgroup);
//! a worker without a governor block admits from its config, veto file,
//! and accounting alone.

#[cfg(not(windows))]
mod accounting;
/// Cache custody acceptance: prove the slot and the destination.
#[cfg(not(windows))]
pub(crate) mod cache_custody;
/// Three-tier locality-aware content-addressed artifact resolver.
pub mod cas_resolver;
/// Checkout-plus-target custody: one exclusive lease over the pair.
#[cfg(not(windows))]
pub mod checkout_target_lease;
/// Command-line interface.
pub mod cli;
/// Per-job CPU width: thread caps by default, opt-in CPU sets.
#[cfg(not(windows))]
pub mod cpuset;
pub mod dag;
/// Host and per-job container executors.
#[cfg(not(windows))]
pub mod executor;
/// Foreground-aware cgroup governor for a worker.
#[cfg(not(windows))]
pub(crate) mod fleet;
#[cfg(not(windows))]
pub(crate) mod fleet_text;
#[cfg(not(windows))]
mod utilization;

#[cfg(not(windows))]
pub mod governor;
/// Recorded successor custody for an ungoverned host group.
#[cfg(not(windows))]
pub(crate) mod host_custody;
/// Host object-store trait and process plugin; credentials stay on the host.
#[cfg(not(windows))]
pub mod host_store;
/// HTCondor behind the scheduler trait, and its execute wrapper.
#[cfg(not(windows))]
pub mod htcondor;
/// Direct HTTPS / loopback HTTP client transport and connection codes.
pub(crate) mod https_wire;
/// Downloading the image a waiting job needs, within the owner's limits.
#[cfg(not(windows))]
pub(crate) mod image_fetch;
/// Kubelet-style image GC over a proved, quota-bounded cache filesystem.
#[cfg(not(windows))]
pub mod image_gc;
/// The farm server's container images and who may have each one.
#[cfg(not(windows))]
pub mod image_store;
/// Machine-level multi-user Windows client service and session bridge.
pub(crate) mod machine_service;
/// Canonical hash-addressed job, profile, and result manifests.
#[cfg(not(windows))]
pub mod manifest;
/// Two-layer resource policy, `.wslconfig` host layer, and live cgroup/GPU control.
pub(crate) mod policy;
/// A standing HTCondor pool: templates, capacity ad, host launcher.
/// Set by the HTCondor wrapper's signal handler, checked inside
/// setup's git waits so an eviction during a clone stops promptly.
pub static WRAPPER_SIGNALLED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
#[cfg(not(windows))]
pub mod pool;
/// Untrusted uploads: one quota-bounded capability per attempt, quarantined.
#[cfg(not(windows))]
pub mod quarantine;
/// Account, machine, and worker-key registration; pure contract, unwired.
#[cfg(not(windows))]
pub mod registration;
/// The client scheduler trait and the dumb reference backend behind it.
pub mod scheduler;
/// Types the client surfaces and the worker both need.
pub mod self_report;
/// Queue server and its locked transactions.
#[cfg(not(windows))]
pub mod server;
pub mod shared;
/// Pull worker.
#[cfg(not(windows))]
pub mod worker;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Loopback dashboard page and its typed snapshot (`farmd/dashboard/v1`).
pub(crate) mod dashboard;
/// Read-only storage lines for `doctor --config`.
#[cfg(not(windows))]
pub(crate) mod doctor_storage;
/// Bounded read-only health snapshot (`farmd/health/v1`).
pub(crate) mod health;
/// The typed installer backend a GUI calls (`farmd install`).
pub(crate) mod install;
/// Self-update of the all-users install, run by its service.
pub(crate) mod machine_update;
/// Per-user installs redirected into a packaged Windows app.
pub(crate) mod sandbox_install;
/// Authenticated, signature-verified automatic self-upgrade.
pub mod self_update;
/// The typed tray state an adapter will draw (`farmd/tray/v1`).
pub(crate) mod tray;
#[cfg(not(windows))]
pub(crate) mod tray_dbus;
#[cfg(not(windows))]
pub(crate) mod tray_linux;
#[cfg(any(windows, test))]
pub(crate) mod tray_windows;
/// Trial, confirmation, and rollback of a service's self-update.
pub mod update_trial;
#[cfg(any(windows, test))]
pub(crate) mod win32;

/// Wire schema name. v4 breaks v3 on purpose, as v3 broke v2 over
/// strict-schema `peaks` and v2 broke v1 (millicores, network modes,
/// governor advertisements, and admission-refusal reports): a report
/// and the records it lands in now also carry strict-schema `timings`
/// a v3 peer cannot parse, so a mixed pair must refuse by schema at
/// the handshake rather than run work whose terminal report it cannot
/// read and then regrant it. The new binary reads old records, and
/// default fields skip serializing, so a retained v1 idempotency key
/// still hashes its identical body; rollback past a timings-bearing
/// record needs the pre-upgrade state copy.
pub const WIRE: &str = "farmd/wire/v4";
/// Smallest ext4 image the hard disk quota can mount, bytes. One
/// constant for submit fit, local admission, and the mount itself.
pub const DISK_QUOTA_MIN_BYTES: u64 = 16 * 1024 * 1024;
/// Job record schema name.
pub const JOB_SCHEMA: &str = "farmd/job/v1";
/// Largest JSON header line, bytes.
pub const HEADER_CAP: u64 = 64 * 1024;
/// Largest blob on the wire, bytes (bundles; logs/artifacts have own caps).
pub const BLOB_CAP: u64 = 512 * 1024 * 1024;
/// Largest request JSON body (carried after the header, never inside it).
pub const REQUEST_BODY_CAP: u64 = 256 * 1024;
/// Largest response JSON body any verb may carry (per-verb caps are
/// tighter; one byte-bounded queue page fits easily).
pub const RESPONSE_BODY_CAP: u64 = 16 * 1024 * 1024;
/// Serialized byte budget for one queue page, jobs and workers together.
pub const QUEUE_PAGE_BYTES: u64 = 8 * 1024 * 1024;
/// Largest single log chunk a worker may send.
pub const LOG_CHUNK_CAP: u64 = 1024 * 1024;
/// Job classes.
pub const CLASSES: [&str; 5] = ["ci", "benchmark", "batch", "backfill", "soak"];

/// SHA-256 of `bytes`, lowercase hex.
pub fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Milliseconds since the Unix epoch (server clock, when run by the server).
pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Profiles and labels also lowercase, because ClassAd `member`
/// ignores case while the wrapper's lookup doesn't, so a mixed-case
/// spelling would match only to burn a start.
pub fn lowercase_id(s: &str) -> bool {
    safe_id(s) && !s.chars().any(|c| c.is_ascii_uppercase())
}
/// Whether `s` is safe as one path component and record id.
pub fn safe_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && !s.starts_with('.')
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
}

/// Whether `s` is a full git object id (never a prefix or branch name).
pub fn full_oid(s: &str) -> bool {
    (s.len() == 40 || s.len() == 64)
        && s.chars()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
}

/// Whether `s` is a declared output path: relative, bounded, no `..`, no
/// empty/control part, and not a name `collect` writes itself.
pub fn safe_output(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 512
        && !matches!(s, "job.json" | "job.log")
        && !s.starts_with('/')
        && !s.chars().any(|c| c.is_control() || c == '\\')
        && s.split('/')
            .all(|p| !p.is_empty() && p.len() <= 255 && p != "." && p != "..")
}

/// One path component as Windows compares it. NTFS folds names
/// through an upcase table, so `JOB.JSON` and `job.json` are one
/// file there, and so are `Ä.txt` and `ä.txt`; an ASCII-only fold
/// would miss the second pair, and a lowercase fold would miss
/// names whose only shared form is the uppercase one (`ſ` and `S`,
/// say). Unicode uppercase isn't the NTFS table exactly — it maps
/// `ß` to `SS`, where NTFS keeps it — and that difference is on
/// the refusing side of the checks that use this, which is the side
/// a client write should err on.
pub(crate) fn windows_case_key(component: &str) -> String {
    component.to_uppercase()
}

/// Whether two paths, already split into compared components, can't
/// both stand: they're the same path, or one is a directory the
/// other needs to be a file. The ancestor half matters as much as
/// equality, because `out` beside `Out/a.txt` is the same collision
/// wearing a directory's clothes, and finding it partway through a
/// write is finding it too late.
pub(crate) fn path_keys_collide(a: &[String], b: &[String]) -> bool {
    let shared = a.len().min(b.len());
    !a.is_empty() && !b.is_empty() && a[..shared] == b[..shared]
}

/// Whether `s` is a lowercase SHA-256 hex digest.
pub fn sha256_id(s: &str) -> bool {
    s.len() == 64
        && s.chars()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
}

/// Truncate to at most `max` bytes on a character boundary.
pub fn truncate_str(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let mut end = max.saturating_sub(3);
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}...", &s[..end])
}

/// Create a state root mode 0700, or refuse an existing wider one. Bundles,
/// logs, and artifacts must not be readable by other local users. Only a
/// server or a worker keeps state, so the Windows client hasn't got one.
#[cfg(not(windows))]
pub fn secure_state_root(path: &Path) -> Result<(), String> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    if path.exists() {
        let m = std::fs::metadata(path).map_err(|e| format!("state {}: {e}", path.display()))?;
        if !m.is_dir() {
            return Err(format!("state-not-directory: {}", path.display()));
        }
        let mode = m.permissions().mode() & 0o777;
        if mode & 0o077 != 0 {
            return Err(format!(
                "state-permissions: {} is {mode:03o}, must be 700 (chmod 700 it)",
                path.display()
            ));
        }
        return Ok(());
    }
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
        .map_err(|e| format!("mkdir {}: {e}", path.display()))
}

/// Fill `bytes` from the operating system's generator. The wire's
/// challenge nonce and the dashboard's bearer token both come from
/// here, so neither grows its own idea of where randomness lives,
/// and a failure refuses rather than minting a weaker secret.
pub(crate) fn random_bytes(bytes: &mut [u8]) -> Result<(), String> {
    #[cfg(windows)]
    {
        win32::random_bytes(bytes)
    }
    #[cfg(not(windows))]
    {
        std::fs::File::open("/dev/urandom")
            .and_then(|mut f| f.read_exact(bytes))
            .map_err(|e| format!("urandom: {e}"))
    }
}

/// Publish `bytes` at `path` by exclusive temp write beside the
/// destination, sync, and rename over it. Unix keeps the temp at
/// 0600 in a 0700 directory and syncs the directory afterwards.
/// Windows has no mode to set here and no directory to sync through
/// std, so the file takes the permissions it inherits; the rename
/// still replaces, because std calls `MoveFileExW` with
/// `MOVEFILE_REPLACE_EXISTING`, and keeping the temp beside the
/// destination is what makes it one volume's rename rather than a
/// copy. A destination another program holds open refuses there,
/// which the installer handles in its own sequence.
pub fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), String> {
    #[cfg(not(windows))]
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    let dir = path.parent().ok_or("no parent directory")?;
    #[cfg(not(windows))]
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .map_err(|e| format!("mkdir {}: {e}", dir.display()))?;
    #[cfg(windows)]
    std::fs::create_dir_all(dir).map_err(|e| format!("mkdir {}: {e}", dir.display()))?;
    let tmp = dir.join(format!(
        ".tmp-{}-{}-{}",
        std::process::id(),
        now_ms(),
        N.fetch_add(1, Ordering::SeqCst)
    ));
    let write = (|| {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(not(windows))]
        options.mode(0o600);
        let mut f = options
            .open(&tmp)
            .map_err(|e| format!("create {}: {e}", tmp.display()))?;
        f.write_all(bytes)
            .and_then(|()| f.sync_all())
            .map_err(|e| format!("write {}: {e}", tmp.display()))
    })();
    if let Err(e) = write {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("rename to {}: {e}", path.display()));
    }
    #[cfg(not(windows))]
    if let Ok(d) = std::fs::File::open(dir) {
        let _ = d.sync_all();
    }
    Ok(())
}

/// Declared job resources.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Resources {
    /// Whole CPUs (legacy; `cpu_millicores` wins when present).
    pub cpus: u64,
    /// Fractional CPU in millicores (500 = half a core). Absent on old
    /// records, which mean `cpus * 1000`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_millicores: Option<u64>,
    /// Memory, bytes.
    pub memory_bytes: u64,
    /// Disk, bytes.
    pub disk_bytes: u64,
    /// Needs an otherwise empty worker.
    pub exclusive: bool,
}

impl Resources {
    /// Declared CPU in millicores, the only CPU unit admission uses.
    pub fn millicores(&self) -> u64 {
        self.cpu_millicores
            .unwrap_or_else(|| self.cpus.saturating_mul(1000))
    }
}

/// Network modes a job may declare and a profile may provide.
pub const NETWORKS: [&str; 3] = ["none", "egress", "host"];
fn network_none() -> String {
    "none".into()
}
fn is_network_none(s: &String) -> bool {
    s == "none"
}
fn limits_cgroup() -> String {
    shared::LIMITS_CGROUP.into()
}
fn is_limits_cgroup(s: &String) -> bool {
    s == shared::LIMITS_CGROUP
}
fn is_zero(n: &u64) -> bool {
    *n == 0
}
fn image_ready_default() -> bool {
    true
}
fn is_true(b: &bool) -> bool {
    *b
}

/// What a job's content may reach, decided before anything transfers.
/// The vocabulary matches the transfer-manifest contract in
/// `common/docs/local-ci-hub/store-transfer-routes.md` where that
/// contract exists: `undecided` is a data decision nobody has made,
/// not a tier, and a pool refuses it rather than parking it in a queue.
pub const CLASSIFICATIONS: [&str; 3] = ["undecided", "internal-only", "external-approved"];
/// What a worker may receive. `approved-only` workers get only content
/// with an external approval on record; they're cooperating machines
/// in a place internal data shouldn't go, which is a different
/// statement from untrusted capacity.
pub const DATA_TIERS: [&str; 2] = ["internal", "approved-only"];
fn classification_undecided() -> String {
    "undecided".into()
}
fn is_undecided(s: &String) -> bool {
    s == "undecided"
}

/// Whether `tier` may receive `classification`, the one matrix every
/// surface judges: submit fit, matchmaking expressions, and the
/// execute-box recheck. A worker with no tier is the legacy reference
/// shape and takes only undecided work, so configuring a tier or
/// classifying a job each fail closed against a peer that did neither
/// rather than quietly widening where content may go.
pub fn tier_admits(classification: &str, tier: Option<&str>) -> bool {
    matches!(
        (classification, tier),
        ("undecided", None)
            | ("internal-only", Some("internal"))
            | ("external-approved", Some("internal" | "approved-only"))
    )
}

/// Job input: `none`, or a git bundle blob at an exact commit and tree.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Input {
    /// `none` or `git-bundle`.
    pub kind: String,
    /// Bundle blob SHA-256 (server-assigned from the submitted bytes).
    #[serde(default)]
    pub blob_sha256: Option<String>,
    /// Full commit id.
    #[serde(default)]
    pub commit: Option<String>,
    /// Full tree id.
    #[serde(default)]
    pub tree: Option<String>,
}

/// What a submitter sends. No command, environment, or secret, ever.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SubmitBody {
    /// Idempotency key, unique per submitter.
    pub idempotency_key: String,
    /// Human label.
    pub label: String,
    /// One of [`CLASSES`].
    pub class: String,
    /// Worker-configured profile name.
    pub profile: String,
    /// Input (blob hash filled by the server).
    pub input: Input,
    /// Declared resources.
    pub resources: Resources,
    /// Requirement labels a worker must carry.
    #[serde(default)]
    pub requirements: Vec<String>,
    /// Wall timeout for the profile process, seconds.
    pub timeout_secs: u64,
    /// Maximum attempts.
    pub max_attempts: u64,
    /// Declared output paths, relative to the attempt work directory.
    #[serde(default)]
    pub outputs: Vec<String>,
    /// `none` (default), `egress`, or `host`. A job runs only on a
    /// profile the worker administrator configured with exactly this
    /// mode; `host` is therefore never a submitter's choice alone.
    #[serde(default = "network_none", skip_serializing_if = "is_network_none")]
    pub network: String,
    /// One of [`CLASSIFICATIONS`]. Absent on an old record means
    /// `undecided` and skips serializing, so a retained idempotency key
    /// still hashes its identical body; HTCondor refuses undecided at
    /// submit, and the reference farm runs it only where no worker
    /// declares a tier. Outputs and logs inherit it, since a log of
    /// internal work is internal.
    #[serde(
        default = "classification_undecided",
        skip_serializing_if = "is_undecided"
    )]
    pub classification: String,
    /// Opaque approval reference, required exactly for
    /// `external-approved`: 64 lowercase hex, a hash of the decision
    /// record the control plane holds, never its text or a label a
    /// reader could resolve. A reference isn't an authorization --
    /// farmd can't know the record exists -- so it binds which
    /// decision the submitter claimed, and nothing more.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_ref: Option<String>,
    /// Dark typed validate request (#3146). Every boundary refuses it
    /// until the leased-checkout mode exists; absence skips serializing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub validate: Option<ValidateRequest>,
    /// Foreground band or memory-bound background.
    #[serde(default = "foreground", skip_serializing_if = "is_foreground")]
    pub placement: String,
    /// The submitter's own word for this kind of work, such as `training`.
    /// Farmd only groups and filters by it; it means nothing to scheduling.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    /// Digest-pinned OCI image (`name@sha256:<64hex>`) for jobs submitted
    /// against the generic signed-OCI runner (`profile == "podman-oci"`).
    /// Omitted on legacy named-profile jobs so wire serialization stays unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oci_image: Option<String>,
    /// Declared cache pool mounts requested by `podman-oci` jobs (`--cache NAME[:mode]`).
    /// Omitted when empty so legacy wire serialization stays unchanged.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub caches: Vec<CacheRequest>,
}

fn cache_mode_ro() -> String {
    "ro".into()
}

/// One declared cache mount requested by a `podman-oci` job (`--cache NAME[:ro|:rw|:fresh]`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CacheRequest {
    /// Declared worker cache pool name (e.g. `target`, `cargo-registry`).
    pub name: String,
    /// Requested access mode: `ro` (default), `rw`, or `fresh` (empty per-attempt dir).
    #[serde(default = "cache_mode_ro")]
    pub mode: String,
}

/// Extract the 64-lowercase-hex SHA-256 digest from a strictly digest-pinned
/// OCI image reference (`name@sha256:<64hex>`).
pub fn oci_image_digest(image: &str) -> Option<&str> {
    if !shared::digest_pinned_image(image) {
        return None;
    }
    image.split_once("@sha256:").map(|(_, hex)| hex)
}

/// Soft locality penalty (in equivalent transfer-weight units) when a candidate
/// worker does not already hold a job's digest-pinned `oci_image` in its local
/// Podman image store. The reference server grants a container job only to a
/// worker that holds the image; an HTCondor rank stays a preference.
pub const OCI_COLD_IMAGE_WEIGHT: u64 = 512 << 20;

/// Check whether a job spec requests GPU/CUDA execution (used by Unix server & worker).
#[cfg(not(windows))]
pub(crate) fn is_gpu_spec(profile_name: &str, requirements: &[String]) -> bool {
    let lower_profile = profile_name.to_ascii_lowercase();
    if lower_profile.contains("gpu") || lower_profile.contains("cuda") {
        return true;
    }
    requirements.iter().any(|r| {
        let lower = r.to_ascii_lowercase();
        lower.contains("gpu") || lower.contains("cuda") || lower.contains("nvidia")
    })
}

/// Whether `s` can be a job category: 1 to 64 of `[a-zA-Z0-9._-]`.
pub fn valid_category(s: &str) -> bool {
    (1..=64).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

/// Translator-shaped validate request. Credit isn't representable.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ValidateRequest {
    /// Translator schema.
    pub schema: String,
    /// `shadow-gate` or `shadow-rerun`.
    pub kind: String,
    /// Gate run id.
    pub run_id: String,
    /// Nested identity from the spool.
    pub identity: ValidateIdentity,
    /// Admission facts; free text is class plus hash.
    pub admission: ValidateAdmission,
    /// Pinned date, preflight, and modelled environment.
    pub pinned: ValidatePinned,
    /// Rescued run, reruns only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rescues_run_id: Option<String>,
    /// Structured plan, null for reruns and some refusals.
    #[serde(deserialize_with = "required_option")]
    pub plan: Option<ValidatePlan>,
    /// Rerun steps.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub selected_steps: Vec<String>,
    /// Selection, gates only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selection: Option<String>,
    /// All four gate options; the empty map is the canonical rerun form.
    #[serde(default)]
    pub options: std::collections::BTreeMap<String, bool>,
    /// Preflight failures.
    #[serde(
        default,
        deserialize_with = "present_option",
        skip_serializing_if = "Option::is_none"
    )]
    pub preflight_failed_steps: Option<Vec<String>>,
    /// Pin-set hash.
    #[serde(deserialize_with = "required_option")]
    pub pin_set_sha256: Option<String>,
    /// Expected fingerprint; seeded kind is owed by the lease slice.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_fingerprint: Option<String>,
    /// Keep-going, reruns only at top level.
    #[serde(
        default,
        deserialize_with = "present_option",
        skip_serializing_if = "Option::is_none"
    )]
    pub keep_going: Option<bool>,
    /// Refused preflight.
    #[serde(
        default,
        deserialize_with = "present_option",
        skip_serializing_if = "Option::is_none"
    )]
    pub stop_after_preflight: Option<bool>,
}

/// A present key must carry its inner type; default handles absence.
fn present_option<'de, D, T>(d: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(d).map(Some)
}
/// Serde would otherwise treat a missing Option as None.
fn required_option<'de, D, T>(d: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::deserialize(d)
}
/// Closed producer plan.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ValidatePlan {
    /// Schema.
    pub schema: String,
    /// Mode.
    pub mode: String,
    /// Base.
    pub base: String,
    /// Changed paths.
    #[serde(deserialize_with = "required_option")]
    pub changed_paths: Option<Vec<String>>,
    /// Contract.
    pub all_contract: bool,
    /// Options.
    pub options: ValidatePlanOptions,
    /// Groups.
    pub groups: Vec<ValidateGroup>,
    /// Components.
    pub components: Vec<ValidateComponent>,
    /// Cross.
    pub cross: ValidateCross,
    /// Phases.
    pub phases: ValidatePhases,
    /// Dropped.
    pub dropped_steps: Vec<ValidateDropped>,
    /// Expected cross.
    pub expected_cross_nodes: Vec<String>,
    /// Expected timing.
    pub expected_timing_gates: Vec<String>,
    /// Resources.
    pub resources: Vec<String>,
}
/// Group row.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ValidateGroup {
    /// Name.
    pub name: String,
    /// State.
    pub state: String,
    /// Reason.
    pub reason: String,
    /// Because.
    #[serde(deserialize_with = "required_option")]
    pub because: Option<String>,
}
/// Component row.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ValidateComponent {
    /// Name.
    pub name: String,
    /// Because.
    #[serde(deserialize_with = "required_option")]
    pub because: Option<String>,
}
/// Producer options.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ValidatePlanOptions {
    /// All.
    pub all: bool,
    /// Groups.
    #[serde(deserialize_with = "required_option")]
    pub groups: Option<Vec<String>>,
    /// Keep going.
    pub keep_going: bool,
    /// Cross all.
    pub cross_all: bool,
    /// Differentials.
    pub cross_differentials: bool,
    /// Disabled.
    pub include_disabled: bool,
    /// Main phase.
    pub cross_in_main_phase: bool,
}
/// Dropped step.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ValidateDropped {
    /// Step.
    pub step: String,
    /// Reason.
    pub reason: String,
}
/// Cross facts.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ValidateCross {
    /// Filtered.
    pub filtered: bool,
    /// Note.
    #[serde(deserialize_with = "required_option")]
    pub note: Option<String>,
    /// Components.
    pub components: Vec<String>,
    /// Shared trigger.
    pub shared_trigger: bool,
}
/// Plan phases.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ValidatePhases {
    /// Main.
    pub main: Vec<String>,
    /// Exclusive.
    pub gate_exclusive: Vec<String>,
}
/// Free text as class plus hash.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ValidateFreeText {
    /// Class.
    pub class: String,
    /// Hash.
    pub sha256: String,
}
/// Admission facts.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ValidateAdmission {
    /// Class.
    #[serde(deserialize_with = "required_option")]
    pub class: Option<String>,
    /// Priority.
    pub priority: String,
    /// Reason.
    #[serde(deserialize_with = "required_option")]
    pub priority_reason: Option<ValidateFreeText>,
    /// Wait.
    #[serde(deserialize_with = "required_option")]
    pub wait_timeout: Option<f64>,
    /// Memory class.
    #[serde(deserialize_with = "required_option")]
    pub memory_class: Option<String>,
    /// Memory need.
    #[serde(deserialize_with = "required_option")]
    pub memory_need_gib: Option<f64>,
    /// CPUs.
    #[serde(deserialize_with = "required_option")]
    pub granted_cpus: Option<u64>,
}
/// Pinned facts.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ValidatePinned {
    /// Date.
    pub gate_date: String,
    /// Known red.
    #[serde(deserialize_with = "required_option")]
    pub known_red_list_blob: Option<String>,
    /// Local preflight.
    #[serde(deserialize_with = "required_option")]
    pub local_preflight: Option<String>,
    /// Skip reason.
    #[serde(deserialize_with = "required_option")]
    pub local_preflight_skip: Option<ValidateFreeText>,
    /// Content preflight.
    #[serde(deserialize_with = "required_option")]
    pub content_preflight: Option<String>,
    /// Modelled environment, enumerated keys judged below.
    pub environment: std::collections::BTreeMap<String, String>,
    /// Validate env keys and hash.
    pub validate_env: ValidateEnv,
}
/// Validate env keys plus hash.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ValidateEnv {
    /// Keys.
    pub keys: Vec<String>,
    /// Values hash.
    #[serde(deserialize_with = "required_option")]
    pub values_sha256: Option<String>,
}
/// Full spool identity.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ValidateIdentity {
    /// Head.
    pub head_sha: String,
    /// Tree.
    pub tree_sha: String,
    /// Base reference.
    pub base_ref_sha: String,
    /// Merge base.
    #[serde(deserialize_with = "required_option")]
    pub merge_base_sha: Option<String>,
}
fn foregrounds() -> Vec<String> {
    vec!["foreground".into()]
}
fn only_foreground(v: &Vec<String>) -> bool {
    v == &foregrounds()
}
fn foreground() -> String {
    "foreground".into()
}
fn is_foreground(s: &String) -> bool {
    s == "foreground"
}
impl SubmitBody {
    /// Background placement, including the unlanded soak spelling during migration.
    pub fn background(&self) -> bool {
        self.placement == "background" || self.class == "soak"
    }
    /// Internal admission split; class remains the queue axis.
    pub fn admission_key(&self) -> &str {
        if self.background() {
            "soak"
        } else {
            &self.class
        }
    }
}

/// What a governed attempt that spawned cost, for sizing: memory and
/// pids high-water marks plus cumulative CPU, read from the job cgroup
/// root when custody settles, before the final log push and collection
/// can grow them. The root is shared, so the counters include the
/// storage daemon and runtime beside the payload, and memory includes
/// page cache. Each counter is absent where the kernel doesn't offer
/// it or it won't parse, never guessed; where custody couldn't be
/// proven gone, the record is final even though the cgroup may grow.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Peaks {
    /// `memory.peak` bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_bytes: Option<u64>,
    /// `pids.peak`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pids: Option<u64>,
    /// `cpu.stat` `usage_usec`: cumulative, not a peak.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_usec: Option<u64>,
}

impl Peaks {
    /// The one bound the report verb and record validation share: at
    /// least one counter, each absurd-but-finite (the `1 << 55`
    /// resources get; the root's own `pids.max` cannot pass a million).
    pub(crate) fn valid(&self) -> bool {
        (self.memory_bytes.is_some() || self.pids.is_some() || self.cpu_usec.is_some())
            && self.memory_bytes.is_none_or(|n| n <= 1 << 55)
            && self.cpu_usec.is_none_or(|n| n <= 1 << 55)
            && self.pids.is_none_or(|n| n <= 1_000_000)
    }
}

/// Typed phase timings for one attempt (#3114 distributed-dag-partitioning).
/// Setup phases are always present when setup ran. `run_ms` excludes governor
/// freezes but includes custody proof and log pushes; `collect_ms` includes the
/// final log push, collection, and upload attempts. `artifact_bytes` counts
/// bytes offered for upload, including any the server then refused, and stays
/// absent when collection never ran or itself failed, while
/// `collect_ms` still records a failed collection. Optional fields keep
/// absence distinct from an instant phase.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AttemptTimings {
    /// Bundle cache outcome: none, off, hit, miss, or bypass.
    pub cache: String,
    /// Source bundle size.
    pub bundle_bytes: u64,
    /// Fenced fetch plus any single-flight wait.
    pub fetch_ms: u64,
    /// Every SHA-256 pass setup made.
    pub hash_ms: u64,
    /// Git clone.
    pub clone_ms: u64,
    /// Git checkout.
    pub checkout_ms: u64,
    /// Exact-commit verification.
    pub verify_ms: u64,
    /// Payload run, when one spawned.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_ms: Option<u64>,
    /// Final log push, collection, and uploads, when collection ran.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub collect_ms: Option<u64>,
    /// Artifact bytes offered for upload, when collection ran.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifact_bytes: Option<u64>,
}
impl AttemptTimings {
    pub(crate) fn valid(&self) -> bool {
        matches!(
            self.cache.as_str(),
            "none" | "off" | "hit" | "miss" | "bypass"
        ) && self.bundle_bytes <= BLOB_CAP
            && [
                self.fetch_ms,
                self.hash_ms,
                self.clone_ms,
                self.checkout_ms,
                self.verify_ms,
            ]
            .iter()
            .all(|n| *n <= 1 << 40)
            && [self.run_ms, self.collect_ms]
                .iter()
                .flatten()
                .all(|n| *n <= 1 << 40)
            && self.artifact_bytes.is_none_or(|n| n <= 1 << 55)
            && (self.collect_ms.is_none() || self.run_ms.is_some())
            && (self.artifact_bytes.is_none() || self.collect_ms.is_some())
    }
    pub(crate) fn valid_for(&self, outcome: Option<&str>) -> bool {
        self.valid()
            && match outcome {
                Some("could_not_run" | "given_back") => {
                    self.run_ms.is_none() && self.collect_ms.is_none()
                }
                Some("succeeded" | "failed" | "aborted" | "evicted") => true,
                _ => false,
            }
    }
}
/// One attempt in a job's history.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Attempt {
    /// Worker identity, from its credential.
    pub worker: String,
    /// Fencing generation, unique per job and increasing.
    pub generation: u64,
    /// Lease expiry, server-clock milliseconds.
    pub lease_expires_ms: u64,
    /// Start, server-clock milliseconds.
    pub started_ms: u64,
    /// Terminal outcome of this attempt, once known.
    pub outcome: Option<String>,
    /// Reason naming the numbers, once known.
    pub reason: Option<String>,
    /// Governed peaks, absent unless a governed payload spawned.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peaks: Option<Peaks>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    /// Typed phase timings, once known.
    pub timings: Option<AttemptTimings>,
}

/// One returned declared artifact.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Artifact {
    /// Declared relative path.
    pub path: String,
    /// Content SHA-256.
    pub sha256: String,
    /// Size, bytes.
    /// Exact size in bytes.
    pub bytes: u64,
}

/// Content-addressed artifact handle resolved from an upstream DAG parent and
/// attached to a downstream child job when its dependencies succeed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResolvedArtifactInput {
    /// Upstream producer node name in the graph (`None` for pre-pinned blobs).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_node: Option<String>,
    /// Upstream producer `farmd` job ID (`None` for pre-pinned blobs).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_job_id: Option<String>,
    /// Declared output name on the producer node.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<String>,
    /// Read-only mount path visible to the consumer job (e.g. `/inputs/bins-web.tar.zst`).
    pub mount_as: String,
    /// Verified 64-lowercase-hex SHA-256 content digest.
    pub sha256: String,
    /// Zero-leak opaque CAS blob key (`blobs/sha256/<ab>/<64hex>`).
    pub blob_key: String,
    /// Exact artifact byte length when known from producer upload.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes: Option<u64>,
    /// Worker identity that executed the producer node (for Tier 1 peer lookup).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer_worker_id: Option<String>,
    /// Network locality zone advertised by the producer worker (e.g. `eu-hel1`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer_net_zone: Option<String>,
    /// Ephemeral Tier 1 same-zone peer CAS HTTP base URL attached at claim time
    /// ONLY when `claimer_zone == peer_net_zone` (never persisted on disk).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer_url: Option<String>,
    /// Ephemeral single-digest RFC 2104 HMAC-SHA256 bearer token minted at claim
    /// time ONLY for same-zone consumers (never persisted on disk).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer_token: Option<String>,
    /// Unix expiry timestamp (seconds) for [`Self::peer_token`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer_token_expires_unix_secs: Option<u64>,
    /// Optional Tier 2 presigned HTTPS/R2 fallback GET URL for cross-zone fetch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub presigned_url: Option<String>,
}

/// The durable job record (`farmd/job/v1`), one file per job.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Job {
    /// Schema name.
    pub schema: String,
    /// Server-assigned id.
    pub id: String,
    /// Server-assigned sequence (submission order tie-break).
    pub sequence: u64,
    /// Submitter, from the credential.
    pub submitter: String,
    /// Hash of the submit body plus blob, for idempotency conflicts.
    pub body_sha256: String,
    /// The submitted specification.
    pub spec: SubmitBody,
    /// queued|running|succeeded|failed|could_not_run|cancelled|aborted.
    pub state: String,
    /// Submission time, server-clock milliseconds.
    pub submitted_ms: u64,
    /// Last change, server-clock milliseconds.
    pub updated_ms: u64,
    /// Attempt history.
    pub attempts: Vec<Attempt>,
    /// Cancellation tombstone.
    pub cancel_requested: bool,
    /// Bytes of durable log (current/last attempt).
    pub log_bytes: u64,
    /// Whether the log hit its cap.
    pub log_truncated: bool,
    /// Returned artifacts.
    pub artifacts: Vec<Artifact>,
    /// Declared outputs the last report named missing.
    pub missing_outputs: Vec<String>,
    /// Rejected stale reports/logs/uploads, recorded.
    pub stale_rejections: Vec<String>,
    /// Terminal reason.
    pub result_reason: Option<String>,
    /// Profile exit code, when it exited.
    pub exit_code: Option<i64>,
    /// Last progress note carried by a lease renewal.
    pub progress: Option<String>,
    /// Attempt-free soak reclaims, so livelock stays visible even
    /// though only the newest reclaim attempt is retained.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub evictions: u64,
    /// Attempt-free givebacks, counted job-wide for the same reason
    /// evictions are: only the newest given-back attempt is retained,
    /// and the ceiling that ends a livelock needs the whole number.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub givebacks: u64,
    /// Parent dependency-graph identifier when this job belongs to a `farmd/graph/v1` DAG.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub graph_id: Option<String>,
    /// Node name within `graph_id` when this job belongs to a `farmd/graph/v1` DAG.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub graph_node: Option<String>,
    /// Upstream parent job IDs that must reach `succeeded` before this job becomes `queued`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub depends_on: Vec<String>,
    /// Content-addressed artifact handles handed off from completed upstream DAG parents.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub resolved_artifact_inputs: Vec<ResolvedArtifactInput>,
}

/// A job as the server holds it between requests: shared until something
/// changes it, and only then copied. A thousand finished jobs cost nothing.
#[cfg(not(windows))]
#[derive(Clone, Debug)]
pub(crate) struct Record(std::sync::Arc<Job>);

#[cfg(not(windows))]
impl Serialize for Record {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        self.0.serialize(s)
    }
}

#[cfg(all(test, not(windows)))]
impl<'de> Deserialize<'de> for Record {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Job::deserialize(d).map(Self::from)
    }
}

#[cfg(not(windows))]
impl From<Job> for Record {
    fn from(j: Job) -> Self {
        Self(std::sync::Arc::new(j))
    }
}

#[cfg(not(windows))]
impl std::ops::Deref for Record {
    type Target = Job;
    fn deref(&self) -> &Job {
        &self.0
    }
}

#[cfg(not(windows))]
impl std::ops::DerefMut for Record {
    fn deref_mut(&mut self) -> &mut Job {
        std::sync::Arc::make_mut(&mut self.0)
    }
}

impl Job {
    /// Whether no further work will happen.
    pub fn terminal(&self) -> bool {
        !matches!(self.state.as_str(), "queued" | "running" | "waiting")
    }
    /// Attempts that count against `max_attempts`: every grant except
    /// one that ran nothing through no fault of the job -- a local
    /// admission refusal, a background reclaim, or a typed giveback
    /// (a foreground return, a memory dip, or a stale manifest claim
    /// between advertise and the wrapper check must not terminally
    /// fail a `max_attempts: 1` job). Each keeps at most its newest
    /// attempt, so history stays bounded.
    pub(crate) fn consumed_attempts(&self) -> u64 {
        self.attempts
            .iter()
            .filter(|a| {
                !matches!(
                    a.outcome.as_deref(),
                    Some("refused" | "evicted" | "given_back")
                )
            })
            .count() as u64
    }
}

/// A profile as advertised by a worker (never its argv).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProfileAd {
    /// Profile name.
    pub name: String,
    /// Classes it may run.
    pub classes: Vec<String>,
    #[serde(default = "foregrounds", skip_serializing_if = "only_foreground")]
    /// placements.
    pub placements: Vec<String>,
    /// Administrator-configured network mode (`none` on old records).
    #[serde(default = "network_none", skip_serializing_if = "is_network_none")]
    pub network: String,
    /// Limits policy (`cgroup` on old records, and skipped there so
    /// an ordinary advertisement doesn't move). A wall-timeout-only
    /// profile is visible before a job lands on it rather than only
    /// in the reason afterwards; its worker against an older server
    /// fails the claim parse on this field, before anything is
    /// granted, which is the closed direction (#3172
    /// farmd-controllers-missing).
    #[serde(default = "limits_cgroup", skip_serializing_if = "is_limits_cgroup")]
    pub limits: String,
    /// Exact class:placement tokens.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tokens: Vec<String>,
    /// Whether the worker's latest background probe found this
    /// profile's pinned image in the store it will use. Host
    /// profiles and old records are ready, and ready serializes as
    /// nothing, so an ordinary warm advertisement doesn't move. A
    /// cold profile stays advertised — submit should queue work a
    /// configured worker fits, not call it unfittable — while
    /// claiming skips it. A new worker carrying a cold profile
    /// fails an older server's claim parse before anything is
    /// granted, which is the closed direction; upgrade the server
    /// first.
    #[serde(default = "image_ready_default", skip_serializing_if = "is_true")]
    pub image_ready: bool,
    /// The lasting folder each job of this profile holds for itself, by a name
    /// of the worker's choice. One job at a time holds it, of any profile.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub holds: Option<String>,
    /// Manifest claim, where the worker or its launcher produced
    /// one. Absent serializes as nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manifest: Option<ManifestAd>,
}
/// What a worker claims its profile manifest is, and the same whole
/// claim a pinned HTCondor envelope expects. A claim, not a fact:
/// the launcher and the wrapper re-derive it before pinned work
/// runs, while leased eligibility stays false until that mode
/// exists and no submit path pins one yet.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ManifestAd {
    /// Payload-free run-mode kind; only `hermetic` today.
    pub mode: String,
    /// Whether leased work may run; false until the lease exists.
    pub leased: bool,
    /// Profile fingerprint, 64 lowercase hex.
    pub fingerprint: String,
    /// Observed image digest, 64 lowercase hex.
    pub image_digest: String,
}
impl ManifestAd {
    /// The whole claim or none of it: hermetic, unleased, and both
    /// hashes spelled as hashes. Every reader judges this one way --
    /// the advertisement check, the capacity cron, the ad parser,
    /// a pinned record and envelope --
    /// so a claim one of them kept can't be a shape another drops.
    pub(crate) fn valid(&self) -> bool {
        self.mode == "hermetic"
            && !self.leased
            && sha256_id(&self.fingerprint)
            && sha256_id(&self.image_digest)
    }
}

/// A governed worker's live level, as advertised. Totals in the enclosing
/// advertisement are the ceiling; these are the envelope now in force.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GovernorAd {
    /// `devserver` or `desktop`.
    pub profile: String,
    /// State machine state.
    pub state: String,
    /// `present|idle|absent|unknown`.
    pub presence: String,
    /// Probe source.
    pub source: String,
    /// CPU percent of base now in force.
    pub cpu_percent: u64,
    /// Memory percent of base now targeted.
    pub memory_percent: u64,
    /// Admission CPU envelope, millicores.
    pub envelope_cpu_millicores: u64,
    /// Admission memory envelope, bytes.
    pub envelope_memory_bytes: u64,
    /// Jobs are frozen (desktop foreground).
    pub frozen: bool,
    /// Resident memory still exceeds the target; see the user guide.
    pub memory_shedding: bool,
    /// External (non-farm) CPU, percent of online CPUs.
    pub external_cpu_percent: u64,
    /// `none` or the hard disk-quota mechanism (`ext4-image`).
    pub disk_quota: String,
    /// Why this level, in one bounded line.
    pub reason: String,
    /// `governor|fallback`, when the band came through a capacity
    /// ad. This isn't [`GovernorAd::source`], which names the
    /// presence probe on the reference path, so a stale fact's
    /// zeroed percentages stay labelled as a fallback.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub band_source: Option<String>,
    /// Epoch seconds when the capacity ad resolved the band,
    /// fallback included.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub band_observed_secs: Option<u64>,
    /// Foreground oversubscription, so submit fit accounts the way
    /// admission does instead of comparing raw numbers to a ceiling.
    #[serde(default = "one_milli_default", skip_serializing_if = "is_one_milli")]
    pub foreground_cpu_milli: u64,
    /// Foreground memory oversubscription.
    #[serde(default = "one_milli_default", skip_serializing_if = "is_one_milli")]
    pub foreground_memory_milli: u64,
}
fn one_milli_default() -> u64 {
    1000
}
fn is_one_milli(n: &u64) -> bool {
    *n == 1000
}

/// Separate soak capacity. The enclosing totals remain the primary
/// ceiling, while static memory bounds primary plus soak together.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SoakAd {
    /// Aggregate soak memory cap.
    pub memory_cap_bytes: u64,
    /// Static CPU, for one soak quota.
    pub static_cpu_millicores: u64,
    /// Static aggregate memory.
    pub static_memory_bytes: u64,
    /// Soak attempts running.
    pub running: u64,
    /// Soak memory free under cap, static box, and host reserve.
    pub free_memory_bytes: u64,
    /// Configured background safety cap.
    #[serde(default = "conc")]
    pub concurrency: u64,
    /// Foreground CPU factor.
    #[serde(default = "conc1000")]
    pub foreground_cpu_milli: u64,
    /// Foreground memory factor.
    #[serde(default = "conc1000")]
    pub foreground_memory_milli: u64,
    /// Background memory factor.
    #[serde(default = "conc1000")]
    pub background_memory_milli: u64,
}
fn conc1000() -> u64 {
    1000
}
fn conc() -> u64 {
    128
}

/// Exact resource limits applied by an explicit worker mode policy.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModeOffer {
    /// CPU limit in millicores.
    pub cpu_millicores: u64,
    /// Memory limit in bytes.
    pub memory_bytes: u64,
    /// GPU memory limit in bytes, when the worker offers a GPU.
    pub gpu_memory_bytes: Option<u64>,
    /// GPU compute duty cycle (0 to 100).
    pub gpu_compute_percent: u8,
}

/// Advertised generic signed-OCI runner capability (`podman-oci`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OciRunnerAd {
    /// Canonical runtime name (`"podman-oci"`).
    pub runtime: String,
    /// Classes permitted on this runner.
    pub classes: Vec<String>,
    /// Placements permitted (`foreground`, `background`).
    #[serde(default = "foregrounds", skip_serializing_if = "only_foreground")]
    pub placements: Vec<String>,
    /// Network modes permitted (`none`, optionally `egress`).
    pub networks: Vec<String>,
    /// Limits policy (`cgroup` or `wall-timeout-only`).
    #[serde(default = "limits_cgroup", skip_serializing_if = "is_limits_cgroup")]
    pub limits: String,
    /// Allowed digest-pinned image repository prefixes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_image_prefixes: Vec<String>,
    /// Allowed exact 64-hex SHA-256 image digests.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_digests: Vec<String>,
    /// Whether this runner accepts GPU/CUDA OCI jobs (still gated by CUDA probe).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub allow_gpu: bool,
    /// Named cache pools offered by this runner (`pool_name -> "ro" | "rw" | "slot-rw"`).
    /// Carries no host filesystem paths on the wire.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub cache_pools: BTreeMap<String, String>,
    /// Optional per-pool submitter allowlist for `:rw` access on `:ro`-default pools.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub cache_write_submitters: BTreeMap<String, Vec<String>>,
    /// Optional per-pool number of jobs that may hold `:rw` at once (absent = no limit).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub cache_max_writers: BTreeMap<String, u64>,
    /// Optional submitter allowlist for `network == "egress"` (empty = all allowed submitters).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub egress_submitters: Vec<String>,
    /// Optional flat runtime SHA-256 digests (`wrapper`, `policy`, `combined`, `script:<name>`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub runtime_digests: BTreeMap<String, String>,
}

impl OciRunnerAd {
    /// Whether `image` is strictly digest-pinned AND admitted by this worker's
    /// digest or prefix allowlist.
    pub fn admits_image(&self, image: &str) -> bool {
        if !shared::digest_pinned_image(image) {
            return false;
        }
        let digest_hex = image.split_once("@sha256:").map(|(_, h)| h).unwrap_or("");
        if self.allowed_digests.iter().any(|d| d == digest_hex) {
            return true;
        }
        self.allowed_image_prefixes
            .iter()
            .any(|prefix| !prefix.is_empty() && image.starts_with(prefix))
    }

    /// Whether `network` is admitted for `submitter` on this runner.
    pub fn admits_network(&self, network: &str, submitter: &str) -> bool {
        if !self.networks.iter().any(|n| n == network) {
            return false;
        }
        if network == "egress" && !self.egress_submitters.is_empty() {
            return self.egress_submitters.iter().any(|s| s == submitter);
        }
        true
    }

    /// Whether `req` is admitted by this runner's declared `cache_pools` for `submitter`.
    pub fn admits_cache(&self, req: &CacheRequest, submitter: &str) -> bool {
        let Some(pool_mode) = self.cache_pools.get(&req.name) else {
            return false;
        };
        match req.mode.as_str() {
            "ro" => matches!(pool_mode.as_str(), "ro" | "rw"),
            "fresh" => matches!(pool_mode.as_str(), "ro" | "rw" | "slot-rw"),
            "rw" => {
                if let Some(subs) = self.cache_write_submitters.get(&req.name) {
                    if !subs.is_empty() {
                        return matches!(pool_mode.as_str(), "ro" | "rw" | "slot-rw")
                            && subs.iter().any(|s| s == submitter);
                    }
                }
                matches!(pool_mode.as_str(), "rw" | "slot-rw")
            }
            _ => false,
        }
    }

    pub(crate) fn valid(&self) -> bool {
        self.runtime == shared::GENERIC_OCI_PROFILE
            && !self.classes.is_empty()
            && self.classes.len() <= CLASSES.len()
            && self.classes.iter().all(|c| CLASSES.contains(&c.as_str()))
            && unique(&self.classes)
            && !self.placements.is_empty()
            && self.placements.len() <= 2
            && self
                .placements
                .iter()
                .all(|p| matches!(p.as_str(), "foreground" | "background"))
            && unique(&self.placements)
            && !self.networks.is_empty()
            && self.networks.len() <= 2
            && self
                .networks
                .iter()
                .all(|n| matches!(n.as_str(), "none" | "egress"))
            && unique(&self.networks)
            && matches!(
                self.limits.as_str(),
                shared::LIMITS_CGROUP | shared::LIMITS_WALL_TIMEOUT_ONLY
            )
            && (!self.allowed_image_prefixes.is_empty() || !self.allowed_digests.is_empty())
            && self.allowed_image_prefixes.len() <= 64
            && self
                .allowed_image_prefixes
                .iter()
                .all(|p| !p.is_empty() && bounded(p, 256) && !p.starts_with('-'))
            && unique(&self.allowed_image_prefixes)
            && self.allowed_digests.len() <= 128
            && self.allowed_digests.iter().all(|d| sha256_id(d))
            && unique(&self.allowed_digests)
            && self.cache_pools.len() <= 32
            && self.cache_pools.iter().all(|(name, mode)| {
                shared::valid_cache_pool_name(name)
                    && matches!(mode.as_str(), "ro" | "rw" | "slot-rw")
            })
            && self.cache_write_submitters.len() <= 32
            && self.cache_write_submitters.iter().all(|(name, subs)| {
                self.cache_pools.contains_key(name)
                    && subs.len() <= 32
                    && subs.iter().all(|s| safe_id(s))
                    && unique(subs)
            })
            && self
                .cache_max_writers
                .iter()
                .all(|(name, n)| self.cache_pools.contains_key(name) && *n >= 1)
            && self.egress_submitters.len() <= 32
            && self.egress_submitters.iter().all(|s| safe_id(s))
            && unique(&self.egress_submitters)
            && self.runtime_digests.len() <= 64
            && self.runtime_digests.iter().all(|(k, v)| {
                !k.is_empty()
                    && bounded(k, 128)
                    && !k.bytes().any(|b| b < 0x20 || b == 0x7f)
                    && sha256_id(v)
            })
    }
}

/// One sample of host utilization. Percentages use the whole machine as denominator.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MachineUse {
    pub(crate) machine: String,
    pub(crate) at_ms: u64,
    pub(crate) foreground: u8,
    pub(crate) background: u8,
    pub(crate) memory: Option<u8>,
    pub(crate) disk: Option<u8>,
    pub(crate) gpu: Option<u8>,
    /// Queues and pressure of the whole machine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) host: Option<HostLoad>,
    /// What the farm's own control groups really used.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) farm: Option<FarmLoad>,
}

/// Percent of the last minute in which something had to wait for the
/// resource: the `some avg60` of the kernel's pressure files.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pressure {
    pub(crate) cpu: Option<u8>,
    pub(crate) memory: Option<u8>,
    pub(crate) io: Option<u8>,
}

/// The whole machine at the time of the sample.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostLoad {
    pub(crate) threads: u32,
    /// Threads running or waiting for a CPU.
    pub(crate) run_queue: u32,
    /// Every thread the kernel schedules, as `/proc/loadavg` counts them.
    pub(crate) processes: u32,
    pub(crate) memory_free_bytes: u64,
    pub(crate) disk_free_bytes: u64,
    pub(crate) pressure: Pressure,
    /// Total host RAM in bytes (`MemTotal`), absent on workers older than 0.70.0.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) memory_total_bytes: Option<u64>,
    /// Total host disk capacity in bytes on the worker's state volume, absent before 0.70.0.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) disk_total_bytes: Option<u64>,
    /// Human-readable CPU model string from `/proc/cpuinfo`, absent before 0.70.0.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) cpu_model: Option<String>,
}

/// The farm's control groups, over the time between two samples.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FarmLoad {
    pub(crate) sample_ms: u64,
    pub(crate) cpu_millicores: u64,
    pub(crate) throttled_ms: u64,
    pub(crate) processes: u64,
    /// The highest of the farm's groups, since pressures don't add up.
    pub(crate) pressure: Pressure,
}

impl Pressure {
    fn valid(&self) -> bool {
        [self.cpu, self.memory, self.io]
            .into_iter()
            .flatten()
            .all(|p| p <= 100)
    }
}

impl MachineUse {
    fn valid(&self) -> bool {
        sha256_id(&self.machine)
            && self.at_ms != 0
            && u16::from(self.foreground) + u16::from(self.background) <= 100
            && [self.memory, self.disk, self.gpu]
                .into_iter()
                .flatten()
                .all(|p| p <= 100)
            && self.host.as_ref().is_none_or(|h| {
                h.threads > 0
                    && h.pressure.valid()
                    && h.memory_total_bytes.is_none_or(|m| m <= 1 << 55)
                    && h.disk_total_bytes.is_none_or(|d| d <= 1 << 55)
                    && h.cpu_model
                        .as_deref()
                        .is_none_or(|s| !s.is_empty() && bounded(s, 128))
            })
            && self.farm.as_ref().is_none_or(|f| f.pressure.valid())
    }
}

/// What a worker advertises on every claim poll, vetoed and full included,
/// so `queue --explain` reads the same records the claim pass reads.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Advertisement {
    /// Labels carried.
    pub labels: Vec<String>,
    /// Profiles configured.
    pub profiles: Vec<ProfileAd>,
    /// Submitters allowed; empty means any authenticated submitter.
    pub allowed_submitters: Vec<String>,
    /// Tighter bounds for some submitters, as the worker enforces them.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub submitter_limits: BTreeMap<String, shared::SubmitterLimit>,
    /// Concurrent slots.
    pub slots: u64,
    /// Total CPUs.
    pub cpus: u64,
    /// Total memory, bytes.
    pub memory_bytes: u64,
    /// Total disk, bytes.
    pub disk_bytes: u64,
    /// Free CPUs now.
    pub free_cpus: u64,
    /// Free memory now, bytes.
    pub free_memory_bytes: u64,
    /// Free disk now, bytes.
    pub free_disk_bytes: u64,
    /// Jobs running now.
    pub running: u64,
    /// Local veto present: the box says no, whatever the farm wants.
    pub vetoed: bool,
    /// What the pause file says after `farm:`, when it says that.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pause_note: Option<String>,
    /// A slot is free, no exclusive job runs, and no veto stands.
    pub can_claim: bool,
    /// Total (ceiling when governed) CPU, millicores; 0 on old records.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub cpu_millicores: u64,
    /// Free CPU now, millicores.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub free_cpu_millicores: u64,
    /// Governor level, when this worker is governed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub governor: Option<GovernorAd>,
    /// One of [`DATA_TIERS`], when this worker declares what it may
    /// receive. Absent is the legacy reference shape, which takes only
    /// undecided work (see [`tier_admits`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_tier: Option<String>,
    /// Soak split, absent when off. An older server refuses this
    /// claim before granting anything, which is the closed direction.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub soak: Option<SoakAd>,
    /// Total declared GPU VRAM, bytes (absent when worker has no declared GPU).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpu_memory_bytes: Option<u64>,
    /// Free GPU VRAM available under the current presence/control budget, bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub free_gpu_memory_bytes: Option<u64>,
    /// Live presence/control budget percentage (0..=100) when presence scaling is active.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget_percent: Option<u64>,
    /// Closed reason code for the active budget (`desktop-idle | desktop-active | light-mode | paused | presence-stale | presence-missing`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget_reason: Option<String>,
    /// Exact cap, when a worker applies an explicit mode policy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode_offer: Option<ModeOffer>,
    /// Compute rate the worker's owner declared for its GPUs, in TFLOPS.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpu_tflops: Option<u32>,
    /// Human-readable GPU model name (declared or observed), absent before 0.70.0.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpu_model: Option<String>,
    /// Network locality zone advertised for content-addressed DAG artifact
    /// routing (e.g. `eu-hel1`, `home-lan-<hash8>`, `us-ash`). Absent on
    /// legacy workers so wire serialization stays backward-compatible.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub net_zone: Option<String>,
    /// Optional Tier 1 same-zone peer CAS HTTP base URL (e.g. `http://10.0.0.5:18998`)
    /// advertised when this worker runs an active `PeerCasServer`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cas_peer_url: Option<String>,
    /// Closed CUDA smoke-test capability probe status (`passed | failed | pending`),
    /// present when the worker has `cuda_probe` enabled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cuda_probe_status: Option<String>,
    /// Single generic signed-OCI runner capability (`podman-oci`), absent on
    /// legacy profile-only workers. Production configs gate trust on
    /// `allowed_image_prefixes` (open-universe BYO digest) rather than closing
    /// `allowed_digests`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oci_runner: Option<OciRunnerAd>,
    /// Locally warm OCI image SHA-256 digests (`64` lowercase hex each, sorted,
    /// capped at 256) queried from the worker's Podman store for soft cache-hit
    /// locality ranking. Omitted when empty for wire backward compatibility.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cached_oci_digests: Vec<String>,
    /// Version, update state, and what this machine still lacks. A server
    /// before 0.66.0 refuses a worker that sends it, so update the server first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub self_report: Option<self_report::SelfReport>,
    /// Whole-machine measurements, independent of resource reservations.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub utilization: Option<MachineUse>,
    /// The image this worker is fetching, or why it couldn't.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<ImageStatus>,
}

/// An image the farm offers a worker, in the answer to a claim.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageOffer {
    /// Digest-pinned reference, as the waiting job names it.
    pub image: String,
    /// SHA-256 of the archive.
    pub sha256: String,
    /// Size of the archive.
    pub bytes: u64,
    /// Size once Podman has unpacked it.
    pub unpacked_bytes: u64,
}

impl ImageOffer {
    #[cfg(not(windows))]
    pub(crate) fn valid(&self) -> bool {
        shared::digest_pinned_image(&self.image)
            && sha256_id(&self.sha256)
            && (1..=1 << 45).contains(&self.bytes)
            && (1..=1 << 45).contains(&self.unpacked_bytes)
    }
}

/// Longest reason in an [`ImageStatus`].
pub(crate) const IMAGE_REASON_MAX: usize = 240;

/// How an image download stands on a worker. It names no image.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageStatus {
    /// One of `downloading | paused | loading | failed`.
    pub state: String,
    /// Bytes of the archive that are here.
    pub done_bytes: u64,
    /// Size of the archive.
    pub total_bytes: u64,
    /// Why it failed, in plain words.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl ImageStatus {
    pub(crate) fn valid(&self) -> bool {
        matches!(
            self.state.as_str(),
            "downloading" | "paused" | "loading" | "failed"
        ) && self.done_bytes <= self.total_bytes
            && self.total_bytes <= 1 << 45
            && self
                .reason
                .as_deref()
                .is_none_or(|r| bounded(r, IMAGE_REASON_MAX))
    }
}

impl Advertisement {
    /// Total CPU in millicores, deriving an old record's whole cores.
    pub fn millicores(&self) -> u64 {
        if self.cpu_millicores == 0 {
            self.cpus.saturating_mul(1000)
        } else {
            self.cpu_millicores
        }
    }
    /// Free CPU in millicores, deriving an old record's whole cores.
    pub fn free_millicores(&self) -> u64 {
        if self.cpu_millicores == 0 {
            self.free_cpus.saturating_mul(1000)
        } else {
            self.free_cpu_millicores
        }
    }
}

/// Durable worker record, one file per worker.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerRecord {
    /// Worker identity, from its credential.
    pub id: String,
    /// Last poll, server-clock milliseconds.
    pub last_seen_ms: u64,
    /// Last advertisement.
    pub ad: Advertisement,
}

/// Stored token: only the hash, never the token.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TokenRecord {
    /// Identity.
    pub id: String,
    /// submitter|worker|admin.
    pub role: String,
    /// SHA-256 of the token.
    pub sha256: String,
}

fn bad(what: &str) -> String {
    format!("corrupt-record: {what}")
}
pub(crate) fn bounded(s: &str, max: usize) -> bool {
    s.len() <= max && !s.chars().any(|c| c.is_control() && c != '\n' && c != '\t')
}
/// Replace control characters (git stderr carries escapes and carriage
/// returns) so a genuine reason survives the record validator.
pub(crate) fn clean_text(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_control() && c != '\n' && c != '\t' {
                '?'
            } else {
                c
            }
        })
        .collect()
}
pub(crate) fn unique(v: &[String]) -> bool {
    let mut s: Vec<&String> = v.iter().collect();
    s.sort();
    s.windows(2).all(|w| w[0] != w[1])
}

/// Semantic spec validation shared by submit, state load, worker, and client.
/// `stored` requires a bundle hash; a fresh submit has not been assigned one.
pub fn validate_spec(spec: &SubmitBody, stored: bool) -> Result<(), String> {
    if let Some(v) = &spec.validate {
        let plan = serde_json::to_string(&v.plan).unwrap_or_default();
        let date_ok = v.pinned.gate_date.len() == 10
            && v.pinned.gate_date.is_ascii()
            && v.pinned.gate_date[5..7]
                .parse::<u32>()
                .is_ok_and(|m| (1..=12).contains(&m))
            && v.pinned.gate_date[8..10]
                .parse::<u32>()
                .is_ok_and(|d| (1..=31).contains(&d))
            && v.pinned.gate_date.as_bytes()[4] == b'-'
            && v.pinned.gate_date.as_bytes()[7] == b'-'
            && v.pinned
                .gate_date
                .bytes()
                .enumerate()
                .all(|(i, b)| i == 4 || i == 7 || b.is_ascii_digit());
        if !["shadow-gate", "shadow-rerun"].contains(&v.kind.as_str())
            || !safe_id(&v.run_id)
            || match v.kind.as_str() {
                "shadow-rerun" => {
                    !v.rescues_run_id.as_deref().is_some_and(safe_id)
                        || v.selected_steps.is_empty()
                        || v.plan.is_some()
                }
                _ => {
                    v.rescues_run_id.is_some()
                        || !v.selected_steps.is_empty()
                        || (v.plan.is_none() && !v.stop_after_preflight.unwrap_or(false))
                }
            }
            || ![
                &v.identity.base_ref_sha,
                &v.identity.head_sha,
                &v.identity.tree_sha,
            ]
            .iter()
            .all(|x| full_oid(x))
            || plan.len() > 1024 * 1024
            || v.pin_set_sha256.as_deref().is_some_and(|x| !sha256_id(x))
            || v.schema != "agent-utils-validate-request/v1"
            || v.pinned.environment.keys().any(|k| {
                ![
                    "AGENT_UTILS_INCLUDE_DISABLED",
                    "AGENT_UTILS_CROSS_IN_MAIN_PHASE",
                    "AGENT_UTILS_CROSS_DIFFERENTIALS",
                    "GATE_CPU_QUOTA_CPUS",
                    "VALIDATE_MAX_STEPS",
                    "VALIDATE_MAX_CPUS",
                    "GATE_MEMORY_CLASS",
                    "GATE_MEMORY_NEED_GIB",
                ]
                .contains(&k.as_str())
            })
            || [
                "AGENT_UTILS_INCLUDE_DISABLED",
                "AGENT_UTILS_CROSS_DIFFERENTIALS",
            ]
            .iter()
            .any(|k| v.pinned.environment.get(*k).is_some_and(|x| x == "1"))
            || v.pinned.environment.values().any(|x| x.len() > 32)
            || (v.kind == "shadow-rerun"
                && (!v.options.is_empty()
                    || v.selection.is_some()
                    || v.stop_after_preflight.unwrap_or(false)
                    || !v
                        .preflight_failed_steps
                        .as_ref()
                        .is_none_or(|x| x.is_empty())))
            || v.preflight_failed_steps.as_ref().map_or(0, Vec::len) > 64
            || v.preflight_failed_steps
                .as_ref()
                .is_some_and(|x| !unique(x))
            || v.preflight_failed_steps
                .as_ref()
                .is_some_and(|x| x.iter().any(|x| !safe_id(x)))
            || spec.input.tree.as_deref() != Some(v.identity.tree_sha.as_str())
            || v.expected_fingerprint
                .as_deref()
                .is_some_and(|x| !sha256_id(x))
            || !date_ok
            || v.selected_steps.len() > 4
            || v.selected_steps
                .iter()
                .any(|x| !safe_id(x) || x == "cross.dagrun.live-scope")
            || !unique(&v.selected_steps)
            || (v.kind == "shadow-gate"
                && (v.selection.as_deref() != Some("path")
                    || v.options.keys().map(String::as_str).collect::<Vec<_>>()
                        != [
                            "cross_all",
                            "cross_differentials",
                            "include_disabled",
                            "keep_going",
                        ]
                    || v.options.get("cross_differentials") != Some(&false)
                    || v.options.get("include_disabled") != Some(&false)))
            || v.pinned.environment.iter().any(|(k, x)| match k.as_str() {
                "GATE_MEMORY_CLASS" => !["heavy", "light"].contains(&x.as_str()),
                k if k.starts_with("AGENT_UTILS_") => !["0", "1"].contains(&x.as_str()),
                _ => x
                    .parse::<f64>()
                    .map_or(true, |n| !(0.0 < n && n <= 100000.0)),
            })
            || v.pinned.validate_env.keys.len() > 3
            || v.pinned
                .validate_env
                .values_sha256
                .as_deref()
                .is_some_and(|x| !sha256_id(x))
            || v.pinned.validate_env.keys.is_empty()
                != v.pinned.validate_env.values_sha256.is_none()
            || v.admission
                .priority_reason
                .as_ref()
                .is_some_and(|x| !sha256_id(&x.sha256) || !bounded(&x.class, 64))
            || !bounded(&v.admission.priority, 64)
            || (v.kind == "shadow-gate"
                && !v.stop_after_preflight.unwrap_or(false)
                && !v
                    .preflight_failed_steps
                    .as_ref()
                    .is_none_or(|x| x.is_empty()))
            || v.plan
                .as_ref()
                .is_some_and(|p| p.mode != "path" || p.schema != "agent-utils-validate-plan/v1")
            || v.pinned.validate_env.keys.iter().any(|k| {
                ![
                    "AGENT_UTILS_NPM",
                    "AGENT_UTILS_NODE_DIST_URL",
                    "npm_config_registry",
                ]
                .contains(&k.as_str())
            })
            || !unique(&v.pinned.validate_env.keys)
            || [&v.admission.priority_reason, &v.pinned.local_preflight_skip]
                .iter()
                .any(|x| {
                    x.as_ref().is_some_and(|x| {
                        !sha256_id(&x.sha256)
                            || !["owner", "lane-reason"].contains(&x.class.as_str())
                    })
                })
            || !["normal", "owner"].contains(&v.admission.priority.as_str())
            || v.admission
                .wait_timeout
                .is_some_and(|n| !n.is_finite() || n < 0.0)
            || v.admission
                .memory_need_gib
                .is_some_and(|n| !n.is_finite() || n < 0.0)
            || v.admission.granted_cpus.is_some_and(|n| n > 100000)
            || v.plan.as_ref().is_some_and(|p| {
                !p.phases.gate_exclusive.is_empty()
                    || p.phases
                        .main
                        .iter()
                        .any(|t| !safe_id(t) || t == "cross.dagrun.live-scope")
            })
            || (v.stop_after_preflight.unwrap_or(false)
                && v.preflight_failed_steps
                    .as_ref()
                    .is_none_or(|x| x.is_empty()))
            || v.admission.wait_timeout.is_some_and(|n| n > 100000.0)
            || v.admission.memory_need_gib.is_some_and(|n| n > 100000.0)
            || v.plan.as_ref().is_some_and(|p| {
                p.options.all
                    || p.options.groups.is_some()
                    || p.options.cross_differentials
                    || p.options.include_disabled
                    || !unique(&p.phases.main)
            })
            || v.pinned
                .local_preflight
                .as_deref()
                .is_some_and(|x| !["passed", "not-required", "skipped", "missing"].contains(&x))
            || v.pinned
                .content_preflight
                .as_deref()
                .is_some_and(|x| !bounded(x, 64))
            || v.pinned
                .known_red_list_blob
                .as_deref()
                .is_some_and(|x| !full_oid(x))
            || v.identity
                .merge_base_sha
                .as_deref()
                .is_some_and(|x| !full_oid(x))
            || v.admission
                .class
                .as_deref()
                .is_some_and(|x| !bounded(x, 64))
            || v.admission
                .memory_class
                .as_deref()
                .is_some_and(|x| !["heavy", "light"].contains(&x))
            || v.plan.as_ref().is_some_and(|p| {
                v.options.get("keep_going") != Some(&p.options.keep_going)
                    || v.options.get("cross_all") != Some(&p.options.cross_all)
            })
            || v.plan.as_ref().is_some_and(|p| {
                p.options.cross_in_main_phase
                    != (v
                        .pinned
                        .environment
                        .get("AGENT_UTILS_CROSS_IN_MAIN_PHASE")
                        .map(String::as_str)
                        == Some("1"))
            })
            || match v.kind.as_str() {
                "shadow-rerun" => {
                    v.keep_going.is_none()
                        || v.stop_after_preflight.is_some()
                        || v.preflight_failed_steps.is_some()
                }
                _ => {
                    v.keep_going.is_some()
                        || v.stop_after_preflight.is_none()
                        || v.preflight_failed_steps.is_none()
                }
            }
            || spec.input.kind != "git-bundle"
            || spec.input.commit.as_deref() != Some(v.identity.head_sha.as_str())
        {
            return Err(bad("validate request fields"));
        }
        return Err("validate-not-enabled: leased-checkout mode doesn't exist".into());
    }
    let r = &spec.resources;
    // Placement is shape, not a hint: anything that isn't
    // "background" used to read as foreground, so a garbage transfer
    // got foreground treatment from both the launcher and the wrapper.
    if !matches!(spec.placement.as_str(), "foreground" | "background") {
        return Err(bad("job placement foreground|background"));
    }
    if spec.background() && spec.class == "benchmark" {
        return Err(bad("benchmark work is never background"));
    }
    if spec.background() && r.exclusive {
        return Err(bad("background work never takes a worker alone"));
    }
    if spec.category.as_deref().is_some_and(|c| !valid_category(c)) {
        return Err(bad("job category (1 to 64 of a-z A-Z 0-9 . _ -)"));
    }
    if spec.profile == shared::GENERIC_OCI_PROFILE {
        let Some(img) = spec.oci_image.as_deref() else {
            return Err(bad(
                "podman-oci profile requires a digest-pinned oci_image (name@sha256:<64hex>)",
            ));
        };
        if !shared::digest_pinned_image(img) {
            return Err(bad(
                "oci_image must be digest-pinned (name@sha256:<64 lowercase hex>, no mutable tag)",
            ));
        }
        if spec.caches.len() > 32 {
            return Err(bad("at most 32 cache mounts per job"));
        }
        let mut seen_caches: Vec<&str> = Vec::with_capacity(spec.caches.len());
        for c in &spec.caches {
            if !shared::valid_cache_pool_name(&c.name) {
                return Err(bad(&format!(
                    "invalid cache pool name {:?} (1 to 64 of a-z 0-9 . _ -)",
                    c.name
                )));
            }
            if !matches!(c.mode.as_str(), "ro" | "rw" | "fresh") {
                return Err(bad(&format!(
                    "invalid cache mode {:?} for {:?} (expected ro, rw, or fresh)",
                    c.mode, c.name
                )));
            }
            if seen_caches.contains(&c.name.as_str()) {
                return Err(bad(&format!("duplicate cache pool request {:?}", c.name)));
            }
            seen_caches.push(&c.name);
        }
    } else if spec.oci_image.is_some() {
        return Err(bad("oci_image is only valid with profile \"podman-oci\""));
    } else if !spec.caches.is_empty() {
        return Err(bad("caches are only valid with profile \"podman-oci\""));
    }
    if !safe_id(&spec.idempotency_key)
        || !safe_id(&spec.profile)
        || spec.label.is_empty()
        || !bounded(&spec.label, 256)
        || !CLASSES.contains(&spec.class.as_str())
        || !(1..=7 * 86_400).contains(&spec.timeout_secs)
        || !(1..=20).contains(&spec.max_attempts)
        || r.millicores() == 0
        || r.millicores() > 100_000_000
        || r.cpus > 100_000
        || r.cpu_millicores.is_some_and(|m| m == 0)
        || !NETWORKS.contains(&spec.network.as_str())
        || !CLASSIFICATIONS.contains(&spec.classification.as_str())
        // The approval reference rides exactly the classification it
        // approves: external-approved without one is an unrecorded
        // decision, and one beside internal content is a claim nobody
        // judged. Hex only, so no text needs screening.
        || match spec.classification.as_str() {
            "external-approved" => !spec.approval_ref.as_deref().is_some_and(sha256_id),
            _ => spec.approval_ref.is_some(),
        }
        || r.memory_bytes > 1 << 55
        || r.disk_bytes > 1 << 55
        || spec.requirements.len() > 32
        || spec
            .requirements
            .iter()
            .any(|l| l.is_empty() || !bounded(l, 128))
        || !unique(&spec.requirements)
        || spec.outputs.len() > 64
        || spec.outputs.iter().any(|o| !safe_output(o))
        || !unique(&spec.outputs)
    {
        return Err(bad(
            "job spec ids/class/limits/resources/requirements/outputs",
        ));
    }
    match spec.input.kind.as_str() {
        "none"
            if spec.input.commit.is_none()
                && spec.input.tree.is_none()
                && (!stored || spec.input.blob_sha256.is_none()) =>
        {
            Ok(())
        }
        "git-bundle"
            if spec.input.commit.as_deref().is_some_and(full_oid)
                && spec.input.tree.as_deref().is_some_and(full_oid)
                && (!stored || spec.input.blob_sha256.as_deref().is_some_and(sha256_id)) =>
        {
            Ok(())
        }
        _ => Err(bad("job input kind/object ids/blob hash")),
    }
}

/// Semantic job-record validation at every boundary a record can drive a
/// path, spawn, or unwrap: state load, worker claim, client collect.
pub fn validate_job(j: &Job) -> Result<(), String> {
    validate_spec(&j.spec, true)?;
    let states = [
        "queued",
        "waiting",
        "blocked",
        "running",
        "succeeded",
        "failed",
        "could_not_run",
        "cancelled",
        "aborted",
    ];
    let outcomes = [
        "succeeded",
        "failed",
        "could_not_run",
        "aborted",
        "lease_expired",
        "refused",
        "evicted",
        "given_back",
    ];
    if j.schema != JOB_SCHEMA
        || !safe_id(&j.id)
        || j.sequence == 0
        || j.sequence >= u64::MAX - 1
        || !safe_id(&j.submitter)
        || !sha256_id(&j.body_sha256)
        || !states.contains(&j.state.as_str())
        || j.consumed_attempts() > j.spec.max_attempts
        || j.attempts
            .iter()
            .filter(|a| a.outcome.as_deref() == Some("refused"))
            .count()
            > 1
        || j.attempts
            .iter()
            .filter(|a| a.outcome.as_deref() == Some("evicted"))
            .count()
            > 1
        || j.attempts
            .iter()
            .filter(|a| a.outcome.as_deref() == Some("given_back"))
            .count()
            > 1
        || j.log_bytes > BLOB_CAP
        || j.stale_rejections.len() > 100
        || j.stale_rejections.iter().any(|s| !bounded(s, 1024))
        || j.result_reason
            .as_deref()
            .is_some_and(|s| !bounded(s, 4096))
        || j.progress.as_deref().is_some_and(|s| !bounded(s, 512))
        || j.exit_code.is_some_and(|c| !(-256..=256).contains(&c))
        || j.missing_outputs
            .iter()
            .any(|o| !j.spec.outputs.contains(o))
        || !unique(&j.missing_outputs)
        || j.artifacts.len() > j.spec.outputs.len()
        || j.artifacts.iter().any(|a| {
            !j.spec.outputs.contains(&a.path) || !sha256_id(&a.sha256) || a.bytes > BLOB_CAP
        })
        || !unique(
            &j.artifacts
                .iter()
                .map(|a| a.path.clone())
                .collect::<Vec<_>>(),
        )
        || j.graph_id.as_deref().is_some_and(|g| !safe_id(g))
        || j.graph_node.as_deref().is_some_and(|n| !safe_id(n))
        || j.depends_on.iter().any(|p| !safe_id(p))
        || j.resolved_artifact_inputs.iter().any(|a| {
            !sha256_id(&a.sha256)
                || crate::dag::opaque_blob_key(&a.sha256).ok().as_deref()
                    != Some(a.blob_key.as_str())
                || a.mount_as.is_empty()
                || a.mount_as.len() > 256
                || a.peer_worker_id.as_deref().is_some_and(|w| !safe_id(w))
                || a.peer_net_zone.as_deref().is_some_and(|z| !safe_id(z))
                || a.peer_url
                    .as_deref()
                    .is_some_and(|u| crate::cas_resolver::validate_peer_base_url(u).is_err())
                || a.peer_token.as_deref().is_some_and(|t| !bounded(t, 256))
                || a.presigned_url
                    .as_deref()
                    .is_some_and(|u| crate::cas_resolver::validate_presigned_url(u).is_err())
        })
    {
        return Err(bad(&format!("job {:?} schema/id/state/fields", j.id)));
    }
    let mut prev = 0;
    for (i, a) in j.attempts.iter().enumerate() {
        let last = i + 1 == j.attempts.len();
        if !safe_id(&a.worker)
            || a.generation <= prev
            || a.generation >= u64::MAX - 1
            || a.reason.as_deref().is_some_and(|s| !bounded(s, 4096))
            || a.outcome.as_deref().is_some_and(|o| !outcomes.contains(&o))
            // Only the live attempt of a running job may lack an outcome.
            || (a.outcome.is_none() && !(last && j.state == "running"))
            // Only an attempt that spawned may carry peaks, and only
            // in bounds: a refusal, a could-not-run, a lost lease, and
            // the live attempt record none, whoever wrote the file.
            || a.peaks.as_ref().is_some_and(|p| {
                !matches!(a.outcome.as_deref(), Some("succeeded" | "failed" | "aborted"))
                    || !p.valid()
            })
            || a.timings.as_ref().is_some_and(|t| !t.valid_for(a.outcome.as_deref()))
        {
            return Err(bad(&format!("job {} attempt {}", j.id, a.generation)));
        }
        prev = a.generation;
    }
    // A retried attempt can only have failed to run or lost its lease, and
    // a terminal state must agree with its last attempt.
    let retried = |a: &Attempt| {
        matches!(
            a.outcome.as_deref(),
            Some("could_not_run" | "lease_expired" | "refused" | "evicted" | "given_back")
        )
    };
    let last = j.attempts.last();
    let shape = j.attempts[..j.attempts.len().saturating_sub(1)]
        .iter()
        .all(retried)
        && match j.state.as_str() {
            "running" => last.is_some_and(|a| a.outcome.is_none()),
            "queued" | "waiting" | "blocked" => !j.cancel_requested && last.is_none_or(retried),
            "cancelled" => j.cancel_requested && last.is_none_or(retried),
            "succeeded" | "failed" => last.is_some_and(|a| a.outcome.as_deref() == Some(&j.state)),
            "aborted" => last
                .is_some_and(|a| matches!(a.outcome.as_deref(), Some("aborted" | "lease_expired"))),
            // could_not_run: a refusal alone never ends a job.
            _ => last.is_some_and(|a| {
                matches!(
                    a.outcome.as_deref(),
                    Some("could_not_run" | "lease_expired")
                )
            }),
        };
    if shape {
        Ok(())
    } else {
        Err(bad(&format!(
            "job {} state {} with {} attempt(s), cancel {}",
            j.id,
            j.state,
            j.attempts.len(),
            j.cancel_requested
        )))
    }
}

/// Internal consistency of a worker advertisement (a worker can still lie
/// about what it has, but not contradict itself or claim while vetoed).
pub fn validate_ad(ad: &Advertisement) -> Result<(), String> {
    // The slots refusal keeps its name here as well as in the worker's
    // own profile loop, which runs after this check when a config
    // loads: a generic bad-advertisement would otherwise speak first
    // and leave the operator guessing which rule the profile broke.
    if let Some(p) = ad
        .profiles
        .iter()
        .find(|p| p.limits == shared::LIMITS_WALL_TIMEOUT_ONLY && ad.slots != 1)
    {
        return Err(format!(
            "limits-wall-timeout-slots: profile {} names wall-timeout-only on a {}-slot worker (want slots 1; declared CPU and memory decide admission only, so concurrent attempts would share a host nothing divides)",
            p.name, ad.slots
        ));
    }
    if !(1..=256).contains(&ad.slots)
        || ad.running > ad.slots
        || ad.cpus > 100_000
        || ad.memory_bytes > 1 << 55
        || ad.disk_bytes > 1 << 55
        || ad.gpu_memory_bytes.is_some_and(|g| g > 1 << 50)
        || ad.gpu_tflops.is_some_and(|t| !(1..=100_000).contains(&t))
        || ad
            .gpu_model
            .as_deref()
            .is_some_and(|s| s.is_empty() || !bounded(s, 128))
        || ad
            .free_gpu_memory_bytes
            .is_some_and(|f| f > ad.gpu_memory_bytes.unwrap_or(0))
        || ad.budget_percent.is_some_and(|p| p > 100)
        || ad.mode_offer.as_ref().is_some_and(|cap| {
            cap.cpu_millicores > ad.millicores()
                || cap.memory_bytes > ad.memory_bytes
                || cap.gpu_compute_percent > 100
                || cap.gpu_memory_bytes.is_some_and(|gpu| gpu > ad.gpu_memory_bytes.unwrap_or(0))
        })
        || ad
            .budget_reason
            .as_deref()
            .is_some_and(|r| !crate::tray::valid_budget_reason(r))
        || ad.cpu_millicores > 100_000_000
        || (ad.cpu_millicores != 0 && ad.free_cpu_millicores > ad.cpu_millicores)
        || ad.governor.as_ref().is_some_and(|g| {
            !matches!(
                g.profile.as_str(),
                "devserver" | "desktop" | "dedicated" | "server"
            ) || g.cpu_percent > 100
                || g.memory_percent > 100
                || g.external_cpu_percent > 100
                || g.envelope_cpu_millicores > ad.millicores()
                || g.envelope_memory_bytes > ad.memory_bytes
                || !matches!(g.disk_quota.as_str(), "none" | "ext4-image")
                || !bounded(&g.state, 64)
                || !bounded(&g.presence, 64)
                || !bounded(&g.source, 64)
                || !bounded(&g.reason, 512)
                || g.band_source
                    .as_deref()
                    .is_some_and(|s| !matches!(s, "governor" | "fallback"))
                || g.band_source.is_some() != g.band_observed_secs.is_some()
                || g.band_observed_secs.is_some_and(|t| t == 0)
                || !(1000..=4000).contains(&g.foreground_cpu_milli)
                || !(1000..=4000).contains(&g.foreground_memory_milli)
        })
        || ad
            .data_tier
            .as_deref()
            .is_some_and(|t| !DATA_TIERS.contains(&t))
        || ad.net_zone.as_deref().is_some_and(|z| !safe_id(z))
        || ad
            .cas_peer_url
            .as_deref()
            .is_some_and(|u| crate::cas_resolver::validate_peer_base_url(u).is_err())
        || ad
            .cuda_probe_status
            .as_deref()
            .is_some_and(|s| !shared::valid_cuda_probe_status(s))
        || ad.oci_runner.as_ref().is_some_and(|oci| {
            !oci.valid()
                || (oci.limits == shared::LIMITS_WALL_TIMEOUT_ONLY && ad.slots != 1)
        })
        || ad.utilization.as_ref().is_some_and(|u| !u.valid())
        || ad.pause_note.as_deref().is_some_and(|n| !bounded(n, 4 * 120))
        || ad.self_report.as_ref().is_some_and(|r| !r.valid())
        || ad.image.as_ref().is_some_and(|i| !i.valid())
        || ad.cached_oci_digests.len() > 256
        || ad.cached_oci_digests.iter().any(|d| !sha256_id(d))
        || !unique(&ad.cached_oci_digests)
        || ad.free_cpus > ad.cpus
        || ad.free_memory_bytes > ad.memory_bytes
        || ad.free_disk_bytes > ad.disk_bytes
        || ad.soak.as_ref().is_some_and(|s| {
            s.memory_cap_bytes == 0
                || s.memory_cap_bytes > s.static_memory_bytes
                || s.static_memory_bytes > 1 << 55
                || !(1..=100_000_000).contains(&s.static_cpu_millicores)
                || s.running > s.concurrency
                || !(1..=1024).contains(&s.concurrency)
                || [
                    s.foreground_cpu_milli,
                    s.foreground_memory_milli,
                    s.background_memory_milli,
                ]
                .iter()
                .any(|n| !(1000..=4000).contains(n))
                || s.free_memory_bytes > s.memory_cap_bytes
        })
        || (ad.can_claim
            && (ad.vetoed
                || (ad.running >= ad.slots
                    && ad.soak.as_ref().is_none_or(|s| s.running >= s.concurrency))))
        || ad.labels.len() > 64
        || ad.labels.iter().any(|l| l.is_empty() || !bounded(l, 128))
        || !unique(&ad.labels)
        || ad.allowed_submitters.len() > 256
        || ad.allowed_submitters.iter().any(|s| !safe_id(s))
        || ad.submitter_limits.len() > 64
        || ad
            .submitter_limits
            .iter()
            .any(|(s, l)| !safe_id(s) || !l.valid())
        // A worker that can run nothing yet is let in to say what it lacks.
        || (ad.profiles.is_empty() && ad.oci_runner.is_none() && ad.self_report.is_none())
        || ad.profiles.iter().any(|p| {
            p.placements.is_empty()
                || p.placements.len() > 2
                || (p.placements.len() == 2 && p.placements[0] == p.placements[1])
                || p.placements
                    .iter()
                    .any(|x| !matches!(x.as_str(), "foreground" | "background"))
        })
        // Tokens name exactly a claimed class and a claimed
        // placement, at most five classes in two placements. A
        // profile claiming the background must carry them, since
        // classes and placements alone would admit every pairing;
        // a foreground-only old record carries none and stays valid.
        || ad.profiles.iter().any(|p| {
            p.tokens.len() > 10
                || !unique(&p.tokens)
                || (p.placements.iter().any(|x| x == "background") && p.tokens.is_empty())
                || p.tokens.iter().any(|x| {
                    x.split_once(':').is_none_or(|(c, pl)| {
                        pl.contains(':')
                            || !p.classes.iter().any(|y| y == c)
                            || !p.placements.iter().any(|y| y == pl)
                    })
                })
        })
        || ad.profiles.len() > 64
        || !unique(
            &ad.profiles
                .iter()
                .map(|p| p.name.clone())
                .collect::<Vec<_>>(),
        )
        || ad.profiles.iter().any(|p| {
            !safe_id(&p.name)
                || p.classes.is_empty()
                || !NETWORKS.contains(&p.network.as_str())
                || !matches!(
                    p.limits.as_str(),
                    shared::LIMITS_CGROUP | shared::LIMITS_WALL_TIMEOUT_ONLY
                )
                || (p.limits == shared::LIMITS_WALL_TIMEOUT_ONLY
                    && (p.network != "none" || ad.slots != 1 || ad.governor.is_some()))
                || p.classes.iter().any(|c| !CLASSES.contains(&c.as_str()))
                || !unique(&p.classes)
                || p.manifest
                    .as_ref()
                    .is_some_and(|m| !m.valid() || p.placements != ["foreground"])
        })
    {
        return Err(format!(
            "bad-advertisement: slots {} running {} vetoed {} can_claim {} free {}/{}/{:?} of {}/{}/{}",
            ad.slots, ad.running, ad.vetoed, ad.can_claim, ad.free_cpus,
            ad.free_memory_bytes, ad.free_disk_bytes, ad.cpus, ad.memory_bytes, ad.disk_bytes
        ));
    }
    Ok(())
}

/// Semantic worker-record validation.
pub fn validate_worker(w: &WorkerRecord) -> Result<(), String> {
    if !safe_id(&w.id) {
        return Err(bad("worker id"));
    }
    validate_ad(&w.ad).map_err(|e| bad(&e))
}

/// Semantic token-record validation.
pub fn validate_token(t: &TokenRecord) -> Result<(), String> {
    if safe_id(&t.id)
        && matches!(t.role.as_str(), "submitter" | "worker" | "client" | "admin")
        && sha256_id(&t.sha256)
    {
        Ok(())
    } else {
        Err(bad(&format!("token {:?}", t.id)))
    }
}

/// Server configuration.
#[derive(Debug, Clone)]
pub struct ServerConfig {
    /// State root.
    pub state: PathBuf,
    /// Lease length, milliseconds.
    pub lease_ms: u64,
    /// Age at which a queued job is protected, milliseconds.
    pub protected_after_ms: u64,
    /// Per-job log cap, bytes.
    pub log_cap: u64,
    /// Per-job artifact total cap, bytes.
    pub artifact_cap: u64,
    /// Per-class time credit, milliseconds subtracted from submission time.
    pub credits_ms: BTreeMap<String, i64>,
    /// Overall deadline to read one connection, and again to write it.
    pub connection_deadline_ms: u64,
    /// Age after which a worker record no longer governs policy.
    pub worker_stale_ms: u64,
    /// Queue depth quota.
    pub max_queued_jobs: u64,
    /// Queued+running quota per submitter.
    pub max_active_per_submitter: u64,
    /// Bulk state quota (blobs+logs), bytes.
    pub max_state_bytes: u64,
    /// Terminal jobs retained; older records, logs, and orphan blobs go.
    pub retain_terminal_jobs: u64,
    /// How long an ended job waits for its submitter to collect it before
    /// the bound above may delete it, milliseconds after its end.
    pub hold_uncollected_ms: u64,
    /// How long an ended job stays in any case, also collected, milliseconds:
    /// its state can be asked and it can be collected again.
    pub keep_ended_ms: u64,
    /// Grace past a job's timeout before the server ends the attempt.
    pub attempt_grace_ms: u64,
    /// Process start, monotonic (health uptime); reset by `serve`
    /// after bind, so config assembly is not counted as serving.
    pub started: Instant,
    /// The same start, epoch milliseconds.
    pub started_ms: u64,
    /// Optional loopback HTTP API listener for reverse-proxied HTTPS clients
    /// (`/farm-api/v1/{challenge,redeem,wire,releases}`).
    pub http_listen: Option<String>,
    /// Optional directory containing platform binaries (`farmd`, `farmd.exe`,
    /// or `releases.json`) served via authenticated signed releases.
    pub releases_dir: Option<PathBuf>,
    /// Optional HTCondor backend config enabling coordinator HTTPS gateway
    /// mode (`--backend-config FILE`, `#425` Step 3) so WAN trays and
    /// dashboards talk to an HTCondor pool over `/farm-api/v1/*`.
    #[cfg(not(windows))]
    pub htcondor_backend: Option<crate::htcondor::CondorConfig>,
}

impl ServerConfig {
    /// Defaults: 15 s lease, 30 min protection, 8 MiB log, 64 MiB artifacts.
    pub fn new(state: PathBuf) -> Self {
        let credits_ms = [
            ("ci", 7_200_000),
            ("benchmark", 3_600_000),
            ("batch", 600_000),
            ("backfill", 0),
            ("soak", 0),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect();
        Self {
            state,
            lease_ms: 15_000,
            protected_after_ms: 1_800_000,
            log_cap: 8 << 20,
            artifact_cap: 64 << 20,
            credits_ms,
            connection_deadline_ms: 30_000,
            worker_stale_ms: 60_000,
            max_queued_jobs: 1_000,
            max_active_per_submitter: 500,
            max_state_bytes: 64 << 30,
            retain_terminal_jobs: 1_000,
            hold_uncollected_ms: 86_400_000,
            keep_ended_ms: 86_400_000,
            attempt_grace_ms: 3_600_000,
            started: Instant::now(),
            started_ms: now_ms(),
            http_listen: None,
            releases_dir: None,
            #[cfg(not(windows))]
            htcondor_backend: None,
        }
    }

    /// Refuse zero/huge configuration by name.
    pub fn validate(&self) -> Result<(), String> {
        let ok = (50..=3_600_000).contains(&self.lease_ms)
            && self.protected_after_ms <= 30 * 86_400_000
            && (1..=64 << 20).contains(&self.log_cap)
            && (1..=BLOB_CAP).contains(&self.artifact_cap)
            && (100..=600_000).contains(&self.connection_deadline_ms)
            && (100..=86_400_000).contains(&self.worker_stale_ms)
            && (1..=100_000).contains(&self.max_queued_jobs)
            && (1..=100_000).contains(&self.max_active_per_submitter)
            && (1..=1 << 50).contains(&self.max_state_bytes)
            && (1..=100_000).contains(&self.retain_terminal_jobs)
            && self.hold_uncollected_ms <= 30 * 86_400_000
            && self.keep_ended_ms <= 30 * 86_400_000
            && (100..=7 * 86_400_000).contains(&self.attempt_grace_ms)
            && self
                .credits_ms
                .iter()
                .all(|(k, v)| CLASSES.contains(&k.as_str()) && v.unsigned_abs() <= 30 * 86_400_000);
        if ok {
            Ok(())
        } else {
            Err(format!(
                "bad-config: lease_ms {} protected_after_ms {} log_cap {} artifact_cap {} connection_deadline_ms {} worker_stale_ms {} credits {:?}",
                self.lease_ms, self.protected_after_ms, self.log_cap, self.artifact_cap,
                self.connection_deadline_ms, self.worker_stale_ms, self.credits_ms
            ))
        }
    }
}

/// One wire request. On the wire a small JSON header line (schema, verb,
/// token, body/blob lengths and blob hash) comes first, so the server can
/// authenticate and apply per-verb caps before reading the JSON body or a
/// single blob byte; the body then the raw blob follow.
#[derive(Debug)]
pub struct Request {
    /// [`WIRE`].
    pub schema: String,
    /// Verb name.
    pub verb: String,
    /// Bearer token (loopback only; never logged or stored).
    pub token: Option<String>,
    /// Verb body, strict per verb.
    pub body: serde_json::Value,
    /// Blob length following the body.
    pub blob_len: u64,
    /// Blob SHA-256, when a blob follows.
    pub blob_sha256: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RequestHeader {
    pub schema: String,
    pub verb: String,
    pub token: Option<String>,
    pub body_len: u64,
    pub blob_len: u64,
    pub blob_sha256: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ResponseHeader {
    pub schema: String,
    pub ok: bool,
    pub error: Option<String>,
    pub body_len: u64,
    pub blob_len: u64,
    pub blob_sha256: Option<String>,
}

/// Read one header line (at most [`HEADER_CAP`]) from a buffered stream.
pub fn read_header_line(r: &mut impl BufRead) -> Result<String, String> {
    let mut buf = Vec::new();
    let n = r
        .by_ref()
        .take(HEADER_CAP + 1)
        .read_until(b'\n', &mut buf)
        .map_err(|e| format!("read header: {e}"))?;
    if n == 0 {
        return Err("empty connection: no header".into());
    }
    if buf.len() as u64 > HEADER_CAP || !buf.ends_with(b"\n") {
        return Err(format!(
            "header-too-large: no newline within {HEADER_CAP} bytes"
        ));
    }
    String::from_utf8(buf).map_err(|_| "header is not UTF-8".to_string())
}

/// Read exactly `len` bytes in chunks, so a lying length allocates only
/// what actually arrives.
pub(crate) fn read_exact_chunked(r: &mut impl Read, len: u64) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let mut left = len;
    while left > 0 {
        let mut buf = vec![0u8; left.min(64 * 1024) as usize];
        r.read_exact(&mut buf)
            .map_err(|e| format!("read {len} bytes: {e}"))?;
        left -= buf.len() as u64;
        out.extend_from_slice(&buf);
    }
    Ok(out)
}

/// Read and hash-check a blob under `cap`. A mismatch is a refusal before
/// any state moves.
pub fn read_blob_cap(
    r: &mut impl Read,
    len: u64,
    sha: &Option<String>,
    cap: u64,
) -> Result<Vec<u8>, String> {
    if len > cap {
        return Err(format!("blob-too-large: {len} bytes over cap {cap}"));
    }
    let blob = read_exact_chunked(r, len)?;
    match sha {
        Some(want) if &sha256_hex(&blob) == want => Ok(blob),
        Some(want) => Err(format!(
            "blob-hash-mismatch: header {want}, bytes {}",
            sha256_hex(&blob)
        )),
        None if len == 0 => Ok(blob),
        None => Err("blob without blob_sha256".into()),
    }
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
pub(crate) fn unhex<const N: usize>(s: &str) -> Option<[u8; N]> {
    if s.len() != 2 * N
        || !s
            .chars()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
    {
        return None;
    }
    let mut out = [0u8; N];
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(&s[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(out)
}

/// What the server signs: protocol context plus the client's fresh nonce.
pub(crate) fn auth_message(nonce: &[u8; 32]) -> Vec<u8> {
    let mut m = format!("{WIRE} server-auth\n").into_bytes();
    m.extend_from_slice(nonce);
    m
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Challenge {
    pub schema: String,
    pub challenge: String,
}
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ServerAuth {
    pub schema: String,
    pub signature: String,
}

fn parse_server_auth(line: &str) -> Result<ServerAuth, String> {
    serde_json::from_str(line).map_err(|_| {
        let shape = match serde_json::from_str::<serde_json::Value>(line) {
            Ok(serde_json::Value::Object(fields)) => format!(
                "redacted object: {} fields, schema={}, signature={}, ok={}, error={}",
                fields.len(),
                fields.contains_key("schema"),
                fields.contains_key("signature"),
                fields.contains_key("ok"),
                fields.contains_key("error"),
            ),
            Ok(_) => "redacted non-object JSON".into(),
            Err(_) => "redacted invalid JSON".into(),
        };
        format!("server-auth: malformed proof ({shape})")
    })
}

#[test]
fn malformed_server_auth_summary_keeps_reply_shape_and_hides_values() {
    let error = parse_server_auth(
        r#"{"schema":"private","ok":false,"error":"private","private-field":"private"}"#,
    )
    .err()
    .unwrap();
    assert_eq!(
        error,
        "server-auth: malformed proof (redacted object: 4 fields, schema=true, signature=false, ok=true, error=true)"
    );
    assert!(!error.contains("private"));
}

/// Loopback TCP or a Unix socket (the SSH stream-local forwarding shape).
pub(crate) enum WireStream {
    Tcp(TcpStream),
    #[cfg(not(windows))]
    Unix(std::os::unix::net::UnixStream),
}
impl WireStream {
    fn set_read_timeout(&self, d: Option<Duration>) -> std::io::Result<()> {
        match self {
            Self::Tcp(s) => s.set_read_timeout(d),
            #[cfg(not(windows))]
            Self::Unix(s) => s.set_read_timeout(d),
        }
    }
    fn set_write_timeout(&self, d: Option<Duration>) -> std::io::Result<()> {
        match self {
            Self::Tcp(s) => s.set_write_timeout(d),
            #[cfg(not(windows))]
            Self::Unix(s) => s.set_write_timeout(d),
        }
    }
    pub(crate) fn shutdown(&self, how: std::net::Shutdown) -> std::io::Result<()> {
        match self {
            Self::Tcp(s) => s.shutdown(how),
            #[cfg(not(windows))]
            Self::Unix(s) => s.shutdown(how),
        }
    }
}
impl Read for WireStream {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Self::Tcp(s) => s.read(buf),
            #[cfg(not(windows))]
            Self::Unix(s) => s.read(buf),
        }
    }
}
impl Write for WireStream {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self {
            Self::Tcp(s) => s.write(buf),
            #[cfg(not(windows))]
            Self::Unix(s) => s.write(buf),
        }
    }
    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            Self::Tcp(s) => s.flush(),
            #[cfg(not(windows))]
            Self::Unix(s) => s.flush(),
        }
    }
}

/// Both parent and socket must be ours, parent 0700: another local user
/// can then neither squat the path nor connect to it.
#[cfg(not(windows))]
pub(crate) fn check_unix_socket(path: &Path, must_exist: bool) -> Result<(), String> {
    use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
    let parent = path
        .parent()
        .ok_or("bad-server: unix socket has no parent")?;
    let uid = unsafe { libc::getuid() };
    let m = std::fs::metadata(parent)
        .map_err(|e| format!("unix-socket-parent: {}: {e}", parent.display()))?;
    if !m.is_dir() || m.uid() != uid || m.permissions().mode() & 0o077 != 0 {
        return Err(format!(
            "unix-socket-parent: {} must be own directory mode 700 (uid {} mode {:03o})",
            parent.display(),
            m.uid(),
            m.permissions().mode() & 0o777
        ));
    }
    match std::fs::symlink_metadata(path) {
        Ok(m) if m.file_type().is_socket() && m.uid() == uid => Ok(()),
        Ok(_) => Err(format!(
            "unix-socket-path: {} is not an own socket",
            path.display()
        )),
        Err(_) if !must_exist => Ok(()),
        Err(e) => Err(format!("unix-socket-path: {}: {e}", path.display())),
    }
}

/// Unix connect under a deadline. A blocking connect to a full
/// backlog parks indefinitely — a wedged endpoint could hold a lease
/// renewal forever — so connect nonblocking, retry a full backlog,
/// and poll an in-progress connect, all inside `timeout`.
#[cfg(not(windows))]
pub(crate) fn unix_connect(
    path: &Path,
    timeout: Duration,
) -> std::io::Result<std::os::unix::net::UnixStream> {
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::io::FromRawFd;
    let bytes = path.as_os_str().as_bytes();
    if bytes.is_empty() || bytes.len() >= 108 || bytes.contains(&0) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "unix socket path too long",
        ));
    }
    let deadline = Instant::now() + timeout;
    loop {
        let fd = unsafe {
            libc::socket(
                libc::AF_UNIX,
                libc::SOCK_STREAM | libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC,
                0,
            )
        };
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        let mut addr: libc::sockaddr_un = unsafe { std::mem::zeroed() };
        addr.sun_family = libc::AF_UNIX as libc::sa_family_t;
        for (d, b) in addr.sun_path.iter_mut().zip(bytes) {
            *d = *b as libc::c_char;
        }
        let len = (2 + bytes.len()) as libc::socklen_t;
        let rc = unsafe {
            libc::connect(
                fd,
                (&addr as *const libc::sockaddr_un).cast::<libc::sockaddr>(),
                len,
            )
        };
        let err = std::io::Error::last_os_error();
        let done = if rc == 0 {
            Ok(())
        } else if err.raw_os_error() == Some(libc::EINPROGRESS) {
            let remain = deadline.saturating_duration_since(Instant::now());
            let mut pfd = libc::pollfd {
                fd,
                events: libc::POLLOUT,
                revents: 0,
            };
            let n =
                unsafe { libc::poll(&mut pfd, 1, remain.as_millis().min(i32::MAX as u128) as i32) };
            let (mut so, mut sl) = (0i32, std::mem::size_of::<i32>() as libc::socklen_t);
            unsafe {
                libc::getsockopt(
                    fd,
                    libc::SOL_SOCKET,
                    libc::SO_ERROR,
                    (&mut so as *mut i32).cast::<libc::c_void>(),
                    &mut sl,
                )
            };
            if n > 0 && so == 0 {
                Ok(())
            } else if so != 0 {
                Err(std::io::Error::from_raw_os_error(so))
            } else {
                Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "unix connect deadline",
                ))
            }
        } else {
            Err(err)
        };
        match done {
            Ok(()) => {
                unsafe {
                    let f = libc::fcntl(fd, libc::F_GETFL);
                    libc::fcntl(fd, libc::F_SETFL, f & !libc::O_NONBLOCK);
                }
                return Ok(unsafe { std::os::unix::net::UnixStream::from_raw_fd(fd) });
            }
            Err(e) => {
                unsafe { libc::close(fd) };
                // A full backlog is EAGAIN nonblocking; retry it (and
                // only it) until the deadline, then name the timeout.
                if e.raw_os_error() != Some(libc::EAGAIN) {
                    return Err(e);
                }
                if Instant::now() >= deadline {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::TimedOut,
                        "unix connect deadline (backlog full)",
                    ));
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }
}

/// A socket with an overall deadline: every read/write gets only the
/// time remaining, so dripping a byte per timeout cannot extend it.
pub(crate) struct DeadlineStream {
    pub(crate) stream: WireStream,
    pub(crate) deadline: Instant,
}
impl DeadlineStream {
    fn remaining(&self) -> std::io::Result<Duration> {
        self.deadline
            .checked_duration_since(Instant::now())
            .filter(|d| !d.is_zero())
            .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::TimedOut, "overall deadline"))
    }
    /// The socket timeout set to the remaining time can fire before the
    /// next `remaining` check; on these blocking sockets that EAGAIN is
    /// the deadline, so name it the same either way.
    fn named(e: std::io::Error) -> std::io::Error {
        match e.kind() {
            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut => {
                std::io::Error::new(std::io::ErrorKind::TimedOut, "overall deadline")
            }
            _ => e,
        }
    }
}
impl Read for DeadlineStream {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.stream.set_read_timeout(Some(self.remaining()?)).ok();
        self.stream.read(buf).map_err(Self::named)
    }
}
impl Write for DeadlineStream {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.stream.set_write_timeout(Some(self.remaining()?)).ok();
        self.stream.write(buf).map_err(Self::named)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.stream.flush()
    }
}

/// Response body/blob caps by verb: a claim can never carry a blob, and
/// only a download may carry bulk bytes back.
pub(crate) fn response_caps(verb: &str) -> (u64, u64) {
    match verb {
        "queue" | "memory-loss" | "fleet" => (RESPONSE_BODY_CAP, 0),
        "get-blob" => (HEADER_CAP, BLOB_CAP),
        "get-release" => (HEADER_CAP, self_update::RELEASE_MAX_BYTES),
        "get-image" => (HEADER_CAP, shared::IMAGE_CHUNK_MAX),
        "get-log" => (HEADER_CAP, 65 << 20),
        "status" | "submit" | "claim" | "cancel" | "hold" | "release" | "reorder" | "report"
        | "report-usage" | "upload" => (4 << 20, 0),
        // 64 capped worker items fit easily; the cap is a refusal,
        // not a truncation.
        "worker-jobs" => (1 << 20, 0),
        "health" | "releases" => (256 * 1024, 0),
        _ => (HEADER_CAP, 0),
    }
}

/// A `unix:` server where Unix sockets exist. Both parent and
/// socket have to be ours before anything connects, since the token
/// rides this stream once the proof checks out.
#[cfg(not(windows))]
fn connect_unix(path: &str, remaining: Duration) -> Result<WireStream, String> {
    let path = Path::new(path);
    if !path.is_absolute() {
        return Err(format!("bad-server: unix:{path:?} must be absolute"));
    }
    check_unix_socket(path, true)?;
    Ok(WireStream::Unix(
        unix_connect(path, remaining.min(Duration::from_secs(10)))
            .map_err(|e| format!("connect unix:{}: {e}", path.display()))?,
    ))
}

/// The same address on Windows, refused by name. The name keeps the
/// `unix-socket` prefix on purpose: health maps that prefix to an
/// unreachable backend, so a tray pointed at a Unix socket goes red
/// instead of reporting a generic error nobody can act on.
#[cfg(windows)]
fn connect_unix(path: &str, _remaining: Duration) -> Result<WireStream, String> {
    Err(format!(
        "unix-socket-unsupported: unix:{path} can't be reached from Windows; \
         the client speaks only numeric loopback TCP, usually through an SSH \
         forward to the farm"
    ))
}

/// One request per connection. The server first signs a fresh client nonce
/// with its Ed25519 identity and the client verifies it against the pinned
/// `server_key`: a squatter acting alone receives no token and no
/// command. This is not channel binding — an attacker who can
/// independently reach the genuine server could relay the challenge;
/// the durable fix is SSH stdio or TLS. Numeric loopback, or a Unix
/// socket where those exist: a bearer token never rides plaintext
/// to a remote or DNS-resolved address. Returns the body
/// and blob, or the named refusal.
pub fn request(
    addr: &str,
    server_key: &str,
    token: Option<&str>,
    verb: &str,
    body: serde_json::Value,
    blob: &[u8],
) -> Result<(serde_json::Value, Vec<u8>), String> {
    // Generous verb defaults; the worker passes lease-sized deadlines
    // for renewals and reports through `request_with_deadline`.
    let secs = match verb {
        "get-blob" | "get-log" | "submit" | "upload" => 600,
        "queue" => 120,
        "append-log" => 60,
        _ => 30,
    };
    request_with_deadline(
        addr,
        server_key,
        token,
        verb,
        body,
        blob,
        Duration::from_secs(secs),
    )
}

/// [`request`] under one overall deadline covering connect, proof,
/// write, and response: a dripping endpoint cannot hold a caller (a
/// lease renewal included) past it.
pub fn request_with_deadline(
    addr: &str,
    server_key: &str,
    token: Option<&str>,
    verb: &str,
    body: serde_json::Value,
    blob: &[u8],
    overall: Duration,
) -> Result<(serde_json::Value, Vec<u8>), String> {
    if https_wire::is_http_server(addr) {
        return https_wire::https_request(addr, server_key, token, verb, body, blob, overall);
    }
    let deadline = Instant::now() + overall;
    let pinned = ed25519_dalek::VerifyingKey::from_bytes(
        &unhex::<32>(server_key).ok_or("bad-server-key: want 64 lowercase hex")?,
    )
    .map_err(|e| format!("bad-server-key: {e}"))?;
    let remaining = deadline
        .checked_duration_since(Instant::now())
        .filter(|d| !d.is_zero())
        .ok_or("overall deadline before connect")?;
    let stream = if let Some(path) = addr.strip_prefix("unix:") {
        connect_unix(path, remaining)?
    } else {
        // The refusals name only what this build can actually dial,
        // so a Windows reader isn't sent to a socket it hasn't got.
        let (want, allowed) = if cfg!(windows) {
            ("a numeric socket address", "numeric loopback only")
        } else {
            (
                "a numeric socket address or unix:PATH",
                "loopback or unix: only",
            )
        };
        let a: SocketAddr = addr
            .parse()
            .map_err(|e| format!("bad-server: {addr} is not {want}: {e}"))?;
        if !a.ip().is_loopback() {
            return Err(format!(
                "non-loopback-server: {a} refused; {allowed}, no TLS"
            ));
        }
        WireStream::Tcp(
            TcpStream::connect_timeout(&a, remaining.min(Duration::from_secs(10)))
                .map_err(|e| format!("connect {a}: {e}"))?,
        )
    };
    let mut r = BufReader::new(DeadlineStream { stream, deadline });
    let mut nonce = [0u8; 32];
    random_bytes(&mut nonce)?;
    let hello = serde_json::to_string(&Challenge {
        schema: WIRE.into(),
        challenge: hex(&nonce),
    })
    .unwrap();
    r.get_mut()
        .write_all(format!("{hello}\n").as_bytes())
        .map_err(|e| format!("write challenge: {e}"))?;
    let auth = parse_server_auth(read_header_line(&mut r)?.trim())?;
    let signature = unhex::<64>(&auth.signature)
        .map(|b| ed25519_dalek::Signature::from_bytes(&b))
        .filter(|_| auth.schema == WIRE)
        .ok_or("server-auth: bad proof")?;
    pinned
        .verify_strict(&auth_message(&nonce), &signature)
        .map_err(|_| "server-auth: signature does not match the pinned server key".to_string())?;
    let body = serde_json::to_vec(&body).map_err(|e| e.to_string())?;
    let header = RequestHeader {
        schema: WIRE.into(),
        verb: verb.into(),
        token: token.map(str::to_string),
        body_len: body.len() as u64,
        blob_len: blob.len() as u64,
        blob_sha256: (!blob.is_empty()).then(|| sha256_hex(blob)),
    };
    let line = serde_json::to_string(&header).map_err(|e| e.to_string())?;
    let stream = r.get_mut();
    stream
        .write_all(line.as_bytes())
        .and_then(|()| stream.write_all(b"\n"))
        .and_then(|()| stream.write_all(&body))
        .and_then(|()| stream.write_all(blob))
        .map_err(|e| format!("write request: {e}"))?;
    let resp: ResponseHeader = serde_json::from_str(read_header_line(&mut r)?.trim())
        .map_err(|e| format!("malformed response: {e}"))?;
    let (body_cap, blob_cap) = response_caps(verb);
    if resp.schema != WIRE || resp.body_len > body_cap {
        return Err(format!(
            "malformed response: schema {:?} body_len {} over {verb} cap {body_cap}",
            resp.schema, resp.body_len
        ));
    }
    if resp.blob_len > blob_cap {
        return Err(format!(
            "blob-too-large: {} bytes over cap {blob_cap} for {verb}",
            resp.blob_len
        ));
    }
    let body: serde_json::Value =
        serde_json::from_slice(&read_exact_chunked(&mut r, resp.body_len)?)
            .map_err(|e| format!("malformed response body: {e}"))?;
    let bytes = read_blob_cap(&mut r, resp.blob_len, &resp.blob_sha256, blob_cap)?;
    if resp.ok {
        Ok((body, bytes))
    } else {
        Err(resp
            .error
            .unwrap_or_else(|| "refused without a name".into()))
    }
}

/// Read a token from a private file. Unix wants mode 600 and
/// Windows wants a DACL nobody beyond the owner, SYSTEM, and
/// Administrators can read through; either way, a wider file
/// refuses by name before its contents are touched.
pub fn read_token_file(path: &Path) -> Result<String, String> {
    #[cfg(not(windows))]
    let raw = {
        use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
        let mut f = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(path)
            .map_err(|e| format!("token file {}: {e}", path.display()))?;
        let meta = f
            .metadata()
            .map_err(|e| format!("token file {}: {e}", path.display()))?;
        if !meta.is_file() {
            return Err(format!(
                "token-file-mode: {} is not a regular file",
                path.display()
            ));
        }
        let euid = unsafe { libc::geteuid() };
        if meta.uid() != euid {
            return Err(format!(
                "token-file-owner: {} is owned by uid {}, expected {euid}",
                path.display(),
                meta.uid()
            ));
        }
        let mode = meta.permissions().mode() & 0o777;
        if mode & 0o077 != 0 {
            return Err(format!(
                "token-file-mode: {} is {mode:03o}, must be 600",
                path.display()
            ));
        }
        let mut buf = String::new();
        std::io::Read::read_to_string(&mut f, &mut buf)
            .map_err(|e| format!("token file {}: {e}", path.display()))?;
        buf
    };
    #[cfg(windows)]
    let raw = {
        let _found =
            std::fs::metadata(path).map_err(|e| format!("token file {}: {e}", path.display()))?;
        win32::token_file_private(path)?;
        std::fs::read_to_string(path).map_err(|e| e.to_string())?
    };
    let t = raw.trim().to_string();
    if t.is_empty() {
        return Err("token file is empty".into());
    }
    if t.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(
            "bad-token-value: token must not contain control characters or whitespace".into(),
        );
    }
    Ok(t)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classification_fails_closed_in_both_directions() {
        // The whole matrix, because each cell is a place content
        // either may or may not go. A legacy tierless worker takes
        // only undecided work, so classifying a job or configuring a
        // tier each refuse against a peer that did neither.
        let cells = [
            ("undecided", None, true),
            ("undecided", Some("internal"), false),
            ("undecided", Some("approved-only"), false),
            ("internal-only", None, false),
            ("internal-only", Some("internal"), true),
            ("internal-only", Some("approved-only"), false),
            ("external-approved", None, false),
            ("external-approved", Some("internal"), true),
            ("external-approved", Some("approved-only"), true),
        ];
        for (c, t, want) in cells {
            assert_eq!(tier_admits(c, t), want, "{c} on {t:?}");
        }
        // Absent fields stay absent, so a legacy record hashes as it
        // did, and a classified one carries both fields.
        let v1 = r#"{"idempotency_key":"k","label":"k","class":"ci","profile":"p","input":{"kind":"none","blob_sha256":null,"commit":null,"tree":null},"resources":{"cpus":2,"memory_bytes":100,"disk_bytes":200,"exclusive":false},"requirements":[],"timeout_secs":60,"max_attempts":1,"outputs":[]}"#;
        let mut spec: SubmitBody = serde_json::from_str(v1).unwrap();
        assert_eq!(spec.classification, "undecided");
        assert_eq!(serde_json::to_string(&spec).unwrap(), v1);
        assert!(validate_spec(&spec, true).is_ok());
        spec.classification = "external-approved".into();
        assert!(
            validate_spec(&spec, true).is_err(),
            "approved without a reference"
        );
        spec.approval_ref = Some("ticket-123".into());
        assert!(
            validate_spec(&spec, true).is_err(),
            "a resolvable label, not a hash"
        );
        spec.approval_ref = Some("a".repeat(64));
        assert!(validate_spec(&spec, true).is_ok());
        spec.classification = "internal-only".into();
        assert!(
            validate_spec(&spec, true).is_err(),
            "a reference beside internal work"
        );
    }

    #[test]
    fn v1_body_hashes_unchanged_under_v2() {
        // Exactly what a v1 server reserialized and hashed for this
        // body: no millicores, no network. Defaults skip serializing,
        // so a retained key resubmitted identically is a duplicate,
        // never an idempotency-conflict.
        let v1 = r#"{"idempotency_key":"k","label":"k","class":"ci","profile":"p","input":{"kind":"none","blob_sha256":null,"commit":null,"tree":null},"resources":{"cpus":2,"memory_bytes":100,"disk_bytes":200,"exclusive":false},"requirements":[],"timeout_secs":60,"max_attempts":1,"outputs":[]}"#;
        let spec: SubmitBody = serde_json::from_str(v1).unwrap();
        assert_eq!(spec.network, "none");
        assert_eq!(serde_json::to_string(&spec).unwrap(), v1);
        let mut host = spec;
        host.network = "host".into();
        assert!(serde_json::to_string(&host)
            .unwrap()
            .contains(r#""network":"host""#));
        assert_eq!(WIRE, "farmd/wire/v4");
        let a: Attempt = serde_json::from_str(r#"{"worker":"w","generation":1,"lease_expires_ms":0,"started_ms":0,"outcome":null,"reason":null}"#).unwrap();
        assert!(a.peaks.is_none() && !serde_json::to_string(&a).unwrap().contains("peaks"));
        // A counter the kernel didn't offer stays absent, never null
        // or a guessed zero, and the partial record round-trips.
        let p = Peaks {
            memory_bytes: Some(123),
            pids: None,
            cpu_usec: Some(456),
        };
        let text = serde_json::to_string(&p).unwrap();
        assert_eq!(text, r#"{"memory_bytes":123,"cpu_usec":456}"#);
        assert_eq!(serde_json::from_str::<Peaks>(&text).unwrap(), p);
        assert!(serde_json::from_str::<Peaks>(r#"{"gpu":1}"#).is_err());
        // The shared bound: empty refuses, the edges themselves pass.
        let at = |m, p, c| Peaks {
            memory_bytes: m,
            pids: p,
            cpu_usec: c,
        };
        assert!(!at(None, None, None).valid());
        assert!(at(Some(1 << 55), Some(1_000_000), Some(1 << 55)).valid());
        assert!(!at(Some((1 << 55) + 1), None, None).valid());
        assert!(!at(None, Some(1_000_001), None).valid());
        assert!(!at(None, None, Some(u64::MAX)).valid());
    }
    #[test]
    fn a_wall_timeout_profile_is_visible_and_bounded_in_the_ad() {
        // An old advertisement has no policy and means cgroup, byte
        // for byte; only the uncapped profile carries the field, so an
        // older server refuses that worker's claim before granting it
        // anything rather than scheduling it as though caps stood.
        let old = r#"{"labels":[],"profiles":[{"name":"p","classes":["ci"]}],"allowed_submitters":[],"slots":2,"cpus":2,"memory_bytes":10,"disk_bytes":20,"free_cpus":2,"free_memory_bytes":10,"free_disk_bytes":20,"running":0,"vetoed":false,"can_claim":true}"#;
        let mut ad: Advertisement = serde_json::from_str(old).unwrap();
        assert_eq!(ad.profiles[0].limits, "cgroup");
        assert_eq!(serde_json::to_string(&ad).unwrap(), old);
        validate_ad(&ad).unwrap();
        ad.profiles[0].limits = "wall-timeout-only".into();
        assert!(serde_json::to_string(&ad)
            .unwrap()
            .contains(r#""limits":"wall-timeout-only""#));
        // The server judges the shape too, since a relayed or buggy
        // worker shouldn't advertise an uncapped profile the config
        // rules refuse: two slots, a network, and an unlisted policy
        // each fail, and the one-slot network-none shape passes.
        let e = validate_ad(&ad).unwrap_err();
        assert!(e.starts_with("limits-wall-timeout-slots: profile p"), "{e}");
        ad.slots = 1;
        validate_ad(&ad).unwrap();
        ad.profiles[0].network = "egress".into();
        assert!(validate_ad(&ad).is_err());
        ad.profiles[0].network = "none".into();
        ad.profiles[0].limits = "cpu-only".into();
        assert!(validate_ad(&ad).is_err());
    }

    #[test]
    fn a_cold_image_is_the_only_readiness_on_the_wire() {
        // An old advertisement carries no readiness and means ready,
        // byte for byte; only a cold profile carries the field, so an
        // older server refuses that worker's claim before granting it
        // anything rather than scheduling an image the store doesn't
        // hold. Cold beside `can_claim` is a valid advertisement:
        // the worker is polling, and one profile is what isn't ready.
        let old = r#"{"labels":[],"profiles":[{"name":"p","classes":["ci"]}],"allowed_submitters":[],"slots":2,"cpus":2,"memory_bytes":10,"disk_bytes":20,"free_cpus":2,"free_memory_bytes":10,"free_disk_bytes":20,"running":0,"vetoed":false,"can_claim":true}"#;
        let mut ad: Advertisement = serde_json::from_str(old).unwrap();
        assert!(ad.profiles[0].image_ready);
        assert_eq!(serde_json::to_string(&ad).unwrap(), old);
        validate_ad(&ad).unwrap();
        // Ready spelled out reads the same and doesn't come back.
        let warm: Advertisement = serde_json::from_str(&old.replace(
            r#""classes":["ci"]"#,
            r#""classes":["ci"],"image_ready":true"#,
        ))
        .unwrap();
        assert_eq!(serde_json::to_string(&warm).unwrap(), old);
        ad.profiles[0].image_ready = false;
        let text = serde_json::to_string(&ad).unwrap();
        assert!(text.contains(r#""image_ready":false"#), "{text}");
        assert_eq!(serde_json::from_str::<Advertisement>(&text).unwrap(), ad);
        validate_ad(&ad).unwrap();
    }
    #[test]
    fn manifest_claim_is_all_or_nothing() {
        let old = r#"{"labels":[],"profiles":[{"name":"p","classes":["ci"]}],"allowed_submitters":[],"slots":2,"cpus":2,"memory_bytes":10,"disk_bytes":20,"free_cpus":2,"free_memory_bytes":10,"free_disk_bytes":20,"running":0,"vetoed":false,"can_claim":true}"#;
        let mut ad: Advertisement = serde_json::from_str(old).unwrap();
        assert_eq!(serde_json::to_string(&ad).unwrap(), old);
        ad.profiles[0].manifest = Some(ManifestAd {
            mode: "hermetic".into(),
            leased: false,
            fingerprint: "a".repeat(64),
            image_digest: "b".repeat(64),
        });
        validate_ad(&ad).unwrap();
        for mutate in [
            |a: &mut Advertisement| a.profiles[0].manifest.as_mut().unwrap().leased = true,
            |a: &mut Advertisement| a.profiles[0].manifest.as_mut().unwrap().mode = "cached".into(),
            |a: &mut Advertisement| {
                a.profiles[0].manifest.as_mut().unwrap().fingerprint = "A".repeat(64)
            },
            |a: &mut Advertisement| {
                a.profiles[0].placements = vec!["foreground".into(), "background".into()]
            },
        ] {
            let mut a = ad.clone();
            mutate(&mut a);
            if a.profiles[0].placements.len() == 2 {
                a.profiles[0].tokens = vec!["ci:foreground".into()];
            }
            assert!(validate_ad(&a).is_err());
        }
        assert!(serde_json::from_str::<ManifestAd>(r#"{"mode":"hermetic"}"#).is_err());
        // Cap: 64 claims stay bounded.
        ad.profiles = (0..64)
            .map(|i| {
                let mut p = ad.profiles[0].clone();
                p.name = format!("p{i}");
                p
            })
            .collect();
        ad.labels = (0..64)
            .map(|i| format!("l{i}-{}", "x".repeat(120)))
            .collect();
        ad.allowed_submitters = (0..256).map(|i| format!("s{i}")).collect();
        assert!((serde_json::to_string(&ad).unwrap().len() as u64) < REQUEST_BODY_CAP);
    }
    // The cgroup counters are the governor's, and the governor
    // isn't built for a client that runs no worker.
    #[cfg(not(windows))]
    #[test]
    fn peaks_parser_keeps_what_it_can_read() {
        let d = std::env::temp_dir().join(format!("farmd-peaks-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        assert_eq!(crate::governor::read_peaks(&d), None, "nothing to read");
        // Every filename and the real cpu.stat shape, so a typo in any
        // counter reddens this rather than silently dropping it.
        std::fs::write(d.join("memory.peak"), "123456\n").unwrap();
        std::fs::write(d.join("pids.peak"), "42\n").unwrap();
        std::fs::write(
            d.join("cpu.stat"),
            "usage_usec 789\nuser_usec 700\nsystem_usec 89\n",
        )
        .unwrap();
        assert_eq!(
            crate::governor::read_peaks(&d),
            Some(Peaks {
                memory_bytes: Some(123456),
                pids: Some(42),
                cpu_usec: Some(789),
            })
        );
        // One missing and one malformed counter cost only themselves.
        std::fs::remove_file(d.join("pids.peak")).unwrap();
        std::fs::write(d.join("cpu.stat"), "usage_usec nope\n").unwrap();
        assert_eq!(
            crate::governor::read_peaks(&d),
            Some(Peaks {
                memory_bytes: Some(123456),
                pids: None,
                cpu_usec: None,
            })
        );
        let _ = std::fs::remove_dir_all(&d);
    }
    #[test]
    fn attempt_timings_round_trip_and_old_records_read() {
        let old: Attempt = serde_json::from_str(r#"{"worker":"w","generation":1,"lease_expires_ms":0,"started_ms":0,"outcome":null,"reason":null}"#).unwrap();
        assert!(old.timings.is_none());
        assert!(!serde_json::to_string(&old).unwrap().contains("timings"));
        let mut a = old;
        a.timings = Some(AttemptTimings {
            cache: "miss".into(),
            bundle_bytes: 3,
            fetch_ms: 4,
            hash_ms: 5,
            clone_ms: 6,
            checkout_ms: 7,
            verify_ms: 8,
            run_ms: Some(9),
            collect_ms: Some(10),
            artifact_bytes: Some(11),
        });
        let back: Attempt = serde_json::from_str(&serde_json::to_string(&a).unwrap()).unwrap();
        assert_eq!(back.timings.unwrap().artifact_bytes, Some(11));
    }
    #[test]
    fn validate_request_is_dark_and_absent_by_default() {
        let v1 = r#"{"idempotency_key":"k","label":"k","class":"ci","profile":"p","input":{"kind":"git-bundle","blob_sha256":null,"commit":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","tree":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"},"resources":{"cpus":2,"memory_bytes":100,"disk_bytes":200,"exclusive":false},"requirements":[],"timeout_secs":60,"max_attempts":1,"outputs":[]}"#;
        let mut spec: SubmitBody = serde_json::from_str(v1).unwrap();
        assert_eq!(serde_json::to_string(&spec).unwrap(), v1);
        let generated = r#"{"admission": {"class": "exclusive", "granted_cpus": null, "memory_class": null, "memory_need_gib": null, "priority": "normal", "priority_reason": {"class": "owner", "sha256": "e72e0962986205200e0bf2f74c86084b530afd159fb5b9ef3e265f734218c5b8"}, "wait_timeout": null}, "identity": {"base_ref_sha": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb", "head_sha": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", "merge_base_sha": "dddddddddddddddddddddddddddddddddddddddd", "tree_sha": "cccccccccccccccccccccccccccccccccccccccc"}, "keep_going": true, "kind": "shadow-rerun", "pin_set_sha256": null, "pinned": {"content_preflight": "passed", "environment": {}, "gate_date": "2026-12-16", "known_red_list_blob": "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee", "local_preflight": null, "local_preflight_skip": null, "validate_env": {"keys": [], "values_sha256": null}}, "plan": null, "rescues_run_id": "gate-1", "run_id": "r1", "schema": "agent-utils-validate-request/v1", "selected_steps": ["a.step", "b.step"]}"#;
        spec.input.tree = Some("c".repeat(40));
        spec.validate = Some(serde_json::from_str(generated).unwrap());
        assert!(validate_spec(&spec, false)
            .unwrap_err()
            .starts_with("validate-not-enabled"));
        // Neighbours get the same judgement as the fields beside them.
        let clean = spec.clone();
        let mut hostile: Vec<SubmitBody> = Vec::new();
        for keys in [
            vec!["AGENT_UTILS_NPM".into(), "AGENT_UTILS_NPM".into()],
            vec!["INVENTED".into()],
        ] {
            let mut x = clean.clone();
            let env = &mut x.validate.as_mut().unwrap().pinned.validate_env;
            env.keys = keys;
            env.values_sha256 = Some("e".repeat(64));
            hostile.push(x);
        }
        let mut x = clean.clone();
        x.validate.as_mut().unwrap().pinned.local_preflight_skip = Some(ValidateFreeText {
            class: "raw words".into(),
            sha256: "nope".into(),
        });
        hostile.push(x);
        let mut x = clean.clone();
        x.validate.as_mut().unwrap().admission.wait_timeout = Some(-1.0);
        hostile.push(x);
        let mut x = clean.clone();
        x.validate.as_mut().unwrap().admission.granted_cpus = Some(100001);
        hostile.push(x);
        let mut x = clean.clone();
        x.validate.as_mut().unwrap().admission.priority = "whatever".into();
        hostile.push(x);
        let mut x = clean.clone();
        {
            let v = x.validate.as_mut().unwrap();
            v.kind = "shadow-gate".into();
            v.rescues_run_id = None;
            v.selected_steps.clear();
            v.selection = Some("path".into());
            v.options = [
                ("cross_all", false),
                ("cross_differentials", false),
                ("include_disabled", false),
                ("keep_going", true),
            ]
            .into_iter()
            .map(|(k, b)| (k.into(), b))
            .collect();
            v.plan = Some(ValidatePlan {
                schema: "agent-utils-validate-plan/v1".into(),
                mode: "path".into(),
                base: "github/main".into(),
                changed_paths: None,
                all_contract: false,
                options: ValidatePlanOptions {
                    all: false,
                    groups: None,
                    keep_going: true,
                    cross_all: false,
                    cross_differentials: false,
                    include_disabled: false,
                    cross_in_main_phase: false,
                },
                groups: vec![],
                components: vec![],
                cross: ValidateCross {
                    filtered: false,
                    note: None,
                    components: vec![],
                    shared_trigger: false,
                },
                phases: ValidatePhases {
                    main: vec![],
                    gate_exclusive: vec!["a.step".into()],
                },
                dropped_steps: vec![],
                expected_cross_nodes: vec![],
                expected_timing_gates: vec![],
                resources: vec![],
            });
        }
        hostile.push(x);
        for x in hostile {
            assert!(!validate_spec(&x, false)
                .unwrap_err()
                .starts_with("validate-not-enabled"));
        }
        let gate = r#"{"admission": {"class": "shared", "granted_cpus": null, "memory_class": null, "memory_need_gib": null, "priority": "normal", "priority_reason": null, "wait_timeout": null}, "identity": {"base_ref_sha": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb", "head_sha": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", "merge_base_sha": "dddddddddddddddddddddddddddddddddddddddd", "tree_sha": "cccccccccccccccccccccccccccccccccccccccc"}, "kind": "shadow-gate", "options": {"cross_all": false, "cross_differentials": false, "include_disabled": false, "keep_going": true}, "pin_set_sha256": null, "pinned": {"content_preflight": "passed", "environment": {}, "gate_date": "2026-12-16", "known_red_list_blob": "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee", "local_preflight": null, "local_preflight_skip": null, "validate_env": {"keys": [], "values_sha256": null}}, "plan": {"all_contract": false, "base": "HEAD~1", "changed_paths": ["rs/farmd/src/lib.rs"], "components": [{"because": "rs/farmd/src/lib.rs", "name": "farmd"}], "cross": {"components": ["farmd"], "filtered": false, "note": null, "shared_trigger": false}, "dropped_steps": [], "expected_cross_nodes": [], "expected_timing_gates": ["repository.check.wrkslots-debug-test", "python.repository-infrastructure.dispatch-wiring", "python.repository-infrastructure.package-contract", "python.repository-infrastructure.validation-graph", "rust.farmd.test"], "groups": [{"because": "always", "name": "hygiene", "reason": "always: a consuming project's name can be typed into any file, a documented default can be broken from either the prose or the code side, and renaming any file or rewording any heading can break a website link", "state": "run"}, {"because": null, "name": "docs", "reason": "no all-component sweep; matching component nodes may still run", "state": "narrow"}, {"because": null, "name": "python", "reason": "no all-component sweep; matching component nodes may still run", "state": "narrow"}, {"because": null, "name": "python-component-tests", "reason": "no all-component sweep; matching component nodes may still run", "state": "narrow"}, {"because": null, "name": "pytest-shards", "reason": "no all-component sweep; matching component nodes may still run", "state": "narrow"}, {"because": null, "name": "python-namespace-tests", "reason": "no all-component sweep; matching component nodes may still run", "state": "narrow"}, {"because": "rs/farmd/src/lib.rs", "name": "rust", "reason": "Rust source or its validation configuration changed", "state": "run"}, {"because": null, "name": "rust-workspace-tests", "reason": "no all-component sweep; matching component nodes may still run", "state": "narrow"}, {"because": null, "name": "workspace", "reason": "no all-component sweep; matching component nodes may still run", "state": "narrow"}, {"because": null, "name": "cross", "reason": "no all-component sweep; matching component nodes may still run", "state": "narrow"}, {"because": null, "name": "packages", "reason": "no all-component sweep; matching component nodes may still run", "state": "narrow"}, {"because": null, "name": "python-packages", "reason": "no all-component sweep; matching component nodes may still run", "state": "narrow"}, {"because": null, "name": "rust-packages", "reason": "no all-component sweep; matching component nodes may still run", "state": "narrow"}, {"because": null, "name": "timeline-browser", "reason": "no all-component sweep; matching component nodes may still run", "state": "narrow"}, {"because": null, "name": "vibe-talk", "reason": "no all-component sweep; matching component nodes may still run", "state": "narrow"}, {"because": null, "name": "vibe-talk-page", "reason": "no all-component sweep; matching component nodes may still run", "state": "narrow"}], "mode": "path", "options": {"all": false, "cross_all": false, "cross_differentials": false, "cross_in_main_phase": false, "groups": null, "include_disabled": false, "keep_going": true}, "phases": {"gate_exclusive": [], "main": ["repository.hygiene.component-manifest", "repository.hygiene.pytest-sharder", "repository.hygiene.sweep-test-mounts-self-test", "repository.hygiene.editions-self-test", "repository.hygiene.editions", "repository.hygiene.agent-queue-schemas-self-test", "repository.hygiene.local-ci-hub-schemas", "repository.hygiene.agent-queue-schemas", "repository.hygiene.wrkslots-schemas-self-test", "repository.hygiene.wrkslots-schemas", "repository.hygiene.wrkviz-schemas-self-test", "repository.hygiene.wrkviz-schemas", "repository.hygiene.case-timings", "repository.hygiene.validation-selector", "repository.hygiene.client-names-self-test", "repository.hygiene.client-names", "repository.hygiene.confidential-names-self-test", "repository.hygiene.confidential-names", "repository.hygiene.tool-versions", "repository.hygiene.issue-numbers-self-test", "repository.hygiene.issue-numbers", "repository.hygiene.issue-parse-self-test", "repository.hygiene.issue-parse", "repository.hygiene.signal-targets-self-test", "repository.hygiene.signal-targets", "repository.hygiene.documented-defaults-self-test", "repository.hygiene.documented-defaults", "repository.hygiene.site-self-test", "repository.hygiene.site", "repository.docs.embedded-userguides", "repository.format.rust", "repository.build.rust-launchers", "repository.check.wrkslots-debug-test", "repository.check.rust-clippy", "python.repository-infrastructure.dispatch-wiring", "python.repository-infrastructure.package-contract", "python.repository-infrastructure.validation-graph", "rust.rust-only.check", "rust.farmd.test", "rust.farmd.dashboard-js"]}, "resources": ["cargo-target"], "schema": "agent-utils-validate-plan/v1"}, "preflight_failed_steps": [], "run_id": "r1", "schema": "agent-utils-validate-request/v1", "selection": "path", "stop_after_preflight": false}"#;
        spec.validate = Some(serde_json::from_str(gate).unwrap());
        assert!(validate_spec(&spec, false)
            .unwrap_err()
            .starts_with("validate-not-enabled"));
        // Each mutation fails alone, for its own reason.
        let clean_gate = spec.clone();
        for mutate in [
            (|v: &mut ValidateRequest| v.plan.as_mut().unwrap().mode = "all".into())
                as fn(&mut ValidateRequest),
            |v| v.plan.as_mut().unwrap().schema = "x".into(),
            |v| v.plan.as_mut().unwrap().phases.main = vec!["../x".into()],
            |v| v.plan.as_mut().unwrap().phases.main = vec!["cross.dagrun.live-scope".into()],
            |v| v.plan.as_mut().unwrap().phases.main = vec!["a.step".into(), "a.step".into()],
            |v| v.pinned.gate_date = "9999-99-99".into(),
            |v| v.pinned.gate_date = "2026é-123".into(),
            |v| v.plan.as_mut().unwrap().options.keep_going = false,
            |v| v.keep_going = Some(true),
            |v| v.keep_going = Some(false),
            |v| v.stop_after_preflight = None,
            |v| v.preflight_failed_steps = None,
            |v| v.plan.as_mut().unwrap().options.cross_all = true,
            |v| v.plan.as_mut().unwrap().options.cross_in_main_phase = true,
        ] {
            let mut x = clean_gate.clone();
            mutate(x.validate.as_mut().unwrap());
            assert!(!validate_spec(&x, false)
                .unwrap_err()
                .starts_with("validate-not-enabled"));
        }
        assert!(serde_json::from_str::<ValidateRequest>(
            &gate.replace("\"mode\"", "\"argv\": [], \"mode\"")
        )
        .is_err());
        assert!(serde_json::from_str::<ValidateRequest>(
            &gate.replace("\"shared_trigger\": false", "\"shared_trigger\": null")
        )
        .is_err());
        assert!(serde_json::from_str::<ValidateRequest>(
            &gate.replace("\"resources\": [\"cargo-target\"], ", "")
        )
        .is_err());
        assert!(serde_json::from_str::<ValidateRequest>(&gate.replacen(
            "\"because\": \"always\", ",
            "",
            1
        ))
        .is_err());
        for needle in [
            "\"changed_paths\": [\"rs/farmd/src/lib.rs\"], ",
            "\"groups\": null, ",
            "\"note\": null, ",
            "{\"because\": \"rs/farmd/src/lib.rs\", \"name\": \"farmd\"}",
        ] {
            let removed = if needle.starts_with('{') {
                gate.replacen(needle, "{\"name\": \"farmd\"}", 1)
            } else {
                gate.replacen(needle, "", 1)
            };
            assert_ne!(removed, gate, "{needle}");
            assert!(
                serde_json::from_str::<ValidateRequest>(&removed).is_err(),
                "{needle}"
            );
        }
        let mut main_phase = clean_gate.clone();
        {
            let v = main_phase.validate.as_mut().unwrap();
            v.plan.as_mut().unwrap().options.cross_in_main_phase = true;
            v.pinned
                .environment
                .insert("AGENT_UTILS_CROSS_IN_MAIN_PHASE".into(), "1".into());
        }
        assert!(validate_spec(&main_phase, false)
            .unwrap_err()
            .starts_with("validate-not-enabled"));
        for path in [
            ["plan"].as_slice(),
            &["pin_set_sha256"],
            &["admission", "class"],
            &["admission", "priority_reason"],
            &["admission", "wait_timeout"],
            &["admission", "memory_class"],
            &["admission", "memory_need_gib"],
            &["admission", "granted_cpus"],
            &["pinned", "known_red_list_blob"],
            &["pinned", "local_preflight"],
            &["pinned", "local_preflight_skip"],
            &["pinned", "content_preflight"],
            &["pinned", "validate_env", "values_sha256"],
            &["identity", "merge_base_sha"],
        ] {
            let mut value: serde_json::Value = serde_json::from_str(gate).unwrap();
            let mut cur = &mut value;
            for key in &path[..path.len() - 1] {
                cur = &mut cur[*key];
            }
            cur.as_object_mut().unwrap().remove(path[path.len() - 1]);
            assert!(
                serde_json::from_value::<ValidateRequest>(value).is_err(),
                "{path:?}"
            );
        }
        let mut env_only = clean_gate.clone();
        env_only
            .validate
            .as_mut()
            .unwrap()
            .pinned
            .environment
            .insert("AGENT_UTILS_CROSS_IN_MAIN_PHASE".into(), "1".into());
        assert!(!validate_spec(&env_only, false)
            .unwrap_err()
            .starts_with("validate-not-enabled"));
        for mutate in [
            (|v: &mut ValidateRequest| v.keep_going = None) as fn(&mut ValidateRequest),
            |v| v.stop_after_preflight = Some(false),
            |v| v.preflight_failed_steps = Some(vec![]),
        ] {
            let mut x = clean.clone();
            mutate(x.validate.as_mut().unwrap());
            assert!(!validate_spec(&x, false)
                .unwrap_err()
                .starts_with("validate-not-enabled"));
        }
        assert!(serde_json::from_str::<ValidateRequest>(
            &gate.replace("\"kind\":", "\"keep_going\": null, \"kind\":")
        )
        .is_err());
        for key in ["stop_after_preflight", "preflight_failed_steps"] {
            assert!(serde_json::from_str::<ValidateRequest>(
                &generated.replace("\"kind\":", &format!("\"{key}\": null, \"kind\":"))
            )
            .is_err());
        }
        let mut false_rerun = clean.clone();
        false_rerun.validate.as_mut().unwrap().keep_going = Some(false);
        assert!(validate_spec(&false_rerun, false)
            .unwrap_err()
            .starts_with("validate-not-enabled"));
        spec.validate.as_mut().unwrap().kind = "credited".into();
        assert!(!validate_spec(&spec, false)
            .unwrap_err()
            .starts_with("validate-not-enabled"));
    }
    #[test]
    fn profile_tokens_name_only_claimed_pairings() {
        let old = r#"{"labels":[],"profiles":[{"name":"p","classes":["ci","batch"]}],"allowed_submitters":[],"slots":2,"cpus":2,"memory_bytes":10,"disk_bytes":20,"free_cpus":2,"free_memory_bytes":10,"free_disk_bytes":20,"running":0,"vetoed":false,"can_claim":true}"#;
        let base: Advertisement = serde_json::from_str(old).unwrap();
        // A foreground-only old record has no tokens and stays valid.
        validate_ad(&base).unwrap();
        let mut background = base.clone();
        background.profiles[0].placements = vec!["foreground".into(), "background".into()];
        background.profiles[0].tokens = vec!["ci:foreground".into(), "batch:background".into()];
        validate_ad(&background).unwrap();
        for tokens in [
            vec![],                                               // background without tokens
            vec!["garbage".into()],                               // no pairing at all
            vec!["ci:foreground:extra".into()],                   // not exactly one pairing
            vec!["ci:foreground".into(), "ci:foreground".into()], // duplicate
            vec!["soak:background".into()],                       // class never claimed
            vec!["ci:sideways".into()],                           // placement never claimed
            (0..11).map(|i| format!("ci:foreground{i}")).collect(),
        ] {
            let mut ad = background.clone();
            ad.profiles[0].tokens = tokens;
            assert!(validate_ad(&ad).is_err(), "{:?}", ad.profiles[0].tokens);
        }
        // Soak bounds ride the same validator: concurrency and the
        // static CPU each have a real ceiling, not just a nonzero.
        let mut ad = background;
        ad.governor = Some(GovernorAd {
            profile: "dedicated".into(),
            state: "ceiling".into(),
            presence: "unknown".into(),
            source: "unknown".into(),
            cpu_percent: 100,
            memory_percent: 100,
            envelope_cpu_millicores: 2000,
            envelope_memory_bytes: 10,
            frozen: false,
            memory_shedding: false,
            external_cpu_percent: 0,
            disk_quota: "ext4-image".into(),
            reason: "capacity ad".into(),
            band_source: Some("fallback".into()),
            band_observed_secs: Some(123),
            foreground_cpu_milli: 1000,
            foreground_memory_milli: 1000,
        });
        ad.soak = Some(SoakAd {
            memory_cap_bytes: 5,
            static_cpu_millicores: 2000,
            static_memory_bytes: 10,
            running: 0,
            free_memory_bytes: 5,
            concurrency: 4,
            foreground_cpu_milli: 1000,
            foreground_memory_milli: 1000,
            background_memory_milli: 1000,
        });
        validate_ad(&ad).unwrap();
        let text = serde_json::to_string(&ad).unwrap();
        assert!(text.contains(r#""band_source":"fallback""#), "{text}");
        assert!(text.contains(r#""band_observed_secs":123"#), "{text}");
        for mutate in [
            |a: &mut Advertisement| a.soak.as_mut().unwrap().concurrency = 1025,
            |a: &mut Advertisement| a.soak.as_mut().unwrap().static_cpu_millicores = 100_000_001,
            |a: &mut Advertisement| a.governor.as_mut().unwrap().band_source = Some("probe".into()),
            |a: &mut Advertisement| a.governor.as_mut().unwrap().band_observed_secs = None,
        ] {
            let mut a = ad.clone();
            mutate(&mut a);
            assert!(validate_ad(&a).is_err());
        }
        // A worker without a governor may offer a background lane too.
        let mut plain = ad.clone();
        plain.governor = None;
        validate_ad(&plain).unwrap();
    }

    #[test]
    fn oci_cache_pools_egress_and_runtime_digests_validation() {
        assert!(shared::valid_cache_pool_name("cargo-registry"));
        assert!(shared::valid_cache_pool_name("kache_sched.1"));
        assert!(!shared::valid_cache_pool_name(".hidden"));
        assert!(!shared::valid_cache_pool_name("BAD_UPPER"));
        assert!(shared::valid_cache_target("/cache/target"));
        assert!(shared::valid_cache_target("/cache/kache/scheduler"));
        assert!(!shared::valid_cache_target("/etc/passwd"));
        assert!(!shared::valid_cache_target("/cache/"));
        assert!(!shared::valid_cache_target("/cache/../etc"));
        assert!(!shared::valid_cache_target("/cache/target/"));
        assert!(shared::cache_targets_overlap("/cache/a", "/cache/a"));
        assert!(shared::cache_targets_overlap("/cache/a", "/cache/a/b"));
        assert!(shared::cache_targets_overlap("/cache/a/b", "/cache/a"));
        assert!(!shared::cache_targets_overlap("/cache/a", "/cache/ab"));

        let mut pools = BTreeMap::new();
        pools.insert("target".into(), "slot-rw".into());
        pools.insert("cargo-registry".into(), "ro".into());
        let mut write_subs = BTreeMap::new();
        write_subs.insert("cargo-registry".into(), vec!["owner".into()]);
        let mut digests = BTreeMap::new();
        digests.insert("wrapper".into(), "a".repeat(64));
        let oci = OciRunnerAd {
            runtime: shared::GENERIC_OCI_PROFILE.into(),
            classes: vec!["ci".into()],
            placements: vec!["foreground".into()],
            networks: vec!["none".into(), "egress".into()],
            limits: shared::LIMITS_CGROUP.into(),
            allowed_image_prefixes: vec!["localhost/farmd-worker-ci@".into()],
            allowed_digests: vec![],
            allow_gpu: false,
            cache_pools: pools,
            cache_write_submitters: write_subs,
            cache_max_writers: BTreeMap::new(),
            egress_submitters: vec!["owner".into()],
            runtime_digests: digests,
        };
        assert!(oci.valid());
        assert!(oci.admits_network("none", "anyone"));
        assert!(oci.admits_network("egress", "owner"));
        assert!(!oci.admits_network("egress", "stranger"));

        let ro_reg = CacheRequest {
            name: "cargo-registry".into(),
            mode: "ro".into(),
        };
        let rw_reg = CacheRequest {
            name: "cargo-registry".into(),
            mode: "rw".into(),
        };
        let fresh_reg = CacheRequest {
            name: "cargo-registry".into(),
            mode: "fresh".into(),
        };
        let ro_target = CacheRequest {
            name: "target".into(),
            mode: "ro".into(),
        };
        let rw_target = CacheRequest {
            name: "target".into(),
            mode: "rw".into(),
        };
        let fresh_target = CacheRequest {
            name: "target".into(),
            mode: "fresh".into(),
        };
        let unknown = CacheRequest {
            name: "evil".into(),
            mode: "ro".into(),
        };

        assert!(oci.admits_cache(&ro_reg, "anyone"));
        assert!(oci.admits_cache(&rw_reg, "owner"));
        assert!(!oci.admits_cache(&rw_reg, "stranger"));
        assert!(oci.admits_cache(&fresh_reg, "anyone"));
        assert!(!oci.admits_cache(&ro_target, "owner"));
        assert!(oci.admits_cache(&rw_target, "anyone"));
        assert!(oci.admits_cache(&fresh_target, "anyone"));
        assert!(!oci.admits_cache(&unknown, "owner"));

        // Non-empty write_submitters on rw or slot-rw pools must restrict :rw fail-closed.
        let mut restricted = oci.clone();
        restricted.cache_pools.insert("kache".into(), "rw".into());
        restricted
            .cache_write_submitters
            .insert("target".into(), vec!["owner".into()]);
        restricted
            .cache_write_submitters
            .insert("kache".into(), vec!["owner".into()]);
        assert!(restricted.valid());
        let rw_kache = CacheRequest {
            name: "kache".into(),
            mode: "rw".into(),
        };
        let ro_kache = CacheRequest {
            name: "kache".into(),
            mode: "ro".into(),
        };
        assert!(restricted.admits_cache(&rw_target, "owner"));
        assert!(!restricted.admits_cache(&rw_target, "stranger"));
        assert!(restricted.admits_cache(&fresh_target, "stranger"));
        assert!(restricted.admits_cache(&rw_kache, "owner"));
        assert!(!restricted.admits_cache(&rw_kache, "stranger"));
        assert!(restricted.admits_cache(&ro_kache, "stranger"));

        let mut bad_digest = oci.clone();
        bad_digest
            .runtime_digests
            .insert("wrapper".into(), "not-hex".into());
        assert!(!bad_digest.valid());

        let img = format!("localhost/farmd-worker-ci@sha256:{}", "b".repeat(64));
        let mut spec: SubmitBody = serde_json::from_value(serde_json::json!({
            "idempotency_key": "oci-caches-1",
            "label": "oci-caches-1",
            "class": "ci",
            "profile": "podman-oci",
            "oci_image": img,
            "caches": [
                {"name": "target", "mode": "rw"},
                {"name": "cargo-registry", "mode": "ro"}
            ],
            "input": {"kind": "none"},
            "resources": {"cpus": 4, "memory_bytes": 4294967296u64, "disk_bytes": 0u64, "exclusive": false},
            "timeout_secs": 300,
            "max_attempts": 1
        }))
        .unwrap();
        validate_spec(&spec, false).unwrap();

        // Duplicate cache pool rejected.
        spec.caches.push(CacheRequest {
            name: "target".into(),
            mode: "fresh".into(),
        });
        assert!(validate_spec(&spec, false).is_err());

        // Invalid mode rejected.
        spec.caches = vec![CacheRequest {
            name: "target".into(),
            mode: "bogus".into(),
        }];
        assert!(validate_spec(&spec, false).is_err());

        // Caches on non-podman-oci profile rejected.
        spec.profile = "legacy-ci".into();
        spec.oci_image = None;
        spec.caches = vec![CacheRequest {
            name: "target".into(),
            mode: "ro".into(),
        }];
        assert!(validate_spec(&spec, false).is_err());
    }
}
