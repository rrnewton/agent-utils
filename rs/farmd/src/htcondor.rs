//! HTCondor behind the one [`crate::scheduler::Scheduler`] trait (#3008
//! job-farm-prototype; operator guide and named gaps in
//! `common/docs/farmd/HTCONDOR.md`).
//!
//! The cut that ships: `condor_submit` / `condor_q` / `condor_rm` /
//! `condor_status` as bounded subprocesses (JSON ClassAds, never a
//! linked library), farmd's own durable coordinator state for what
//! HTCondor does not provide (idempotency, job records, the upload
//! ledger, the CAS), and an execute-side wrapper
//! (`farmd htcondor wrapper`, installed as `USER_JOB_WRAPPER`) that
//! ignores the transferred executable entirely and runs only a profile
//! from the execute box's own worker config, through the same
//! [`crate::executor::plan`] sibling container the reference worker
//! uses. A submitted job therefore still names a profile, never a
//! command, whichever backend answers.
//!
//! Outputs are the untrusted one-upload shape, simplest form: the
//! wrapper packs every declared output it produced into one bundle
//! (one format byte, then contents concatenated in sorted path order; the intent's sizes
//! and hashes define the slicing, so the bundle carries no paths to
//! traverse with) and HTCondor's authenticated file transfer streams
//! that one file, the result record, and the capped log into the
//! coordinator's quarantine spool. No execute box holds a CAS
//! credential or writes the store. At first observation the
//! coordinator spends the attempt in the persisted
//! [`crate::quarantine::UploadLedger`], verifies bundle and files
//! against the declaration and quota, and only then promotes whole
//! objects into `cas/objects/<sha256>`. Stated plainly, because the
//! pure contract allows more: declaration and bytes ride one schedd
//! transfer, so the capability is minted and spent before any CAS
//! write, not before the bytes travel, and the spool is pre-bounded
//! only by `request_disk` and pool transfer policy. Presigned URLs,
//! chunking, dedup for untrusted capacity, and a grant-before-bytes
//! stream are gaps, not claims (see the guide).

use crate::manifest::OutputDecl;
use crate::quarantine::*;
use crate::scheduler::Scheduler;
use crate::*;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::os::unix::io::AsRawFd;
use std::process::{Command, Stdio};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

const RESULT_SCHEMA: &str = "farmd/htcondor-result/v1";
/// Wrapper exit for an ordinary `could_not_run` result
/// (EX_TEMPFAIL): the result file stays authoritative, this is only
/// the schedd-visible retry bit (#3068 htcondor-setup-retry). A job
/// that ran -- succeeded, failed, timed out, aborted -- and a typed
/// giveback both exit 0, so HTCondor's `max_retries` never retries
/// either inside the cluster.
const COULD_NOT_RUN_EXIT: i32 = 75;
const TRANSFER_SCHEMA: &str = "farmd/htcondor-transfer/v1";
/// Health record bounds: past the count the snapshot is unavailable
/// as `records-scan-cap`, never a truncated count; a farmd-written
/// record (bounded spec and attempts, 100 stale rejections)
/// is far under the byte cap, so past it is corrupt by name.
const HEALTH_RECORD_CAP: usize = 200_000;
const HEALTH_RECORD_BYTES: u64 = 1 << 20;
/// Evicted starts one job may ever take, across every epoch. Consumed
/// starts stay bounded by `max_attempts` beside it, so at most
/// `max_attempts + MAX_EVICTIONS` starts can run work. The sixteenth
/// reclaim ends the job by name instead of asking for another epoch.
const MAX_EVICTIONS: u64 = 16;
/// Given-back starts one job may ever take, across every epoch and
/// node. A giveback is attempt-free, so this is the number that
/// keeps a condition nobody fixes from resubmitting forever; the
/// sixteenth ends the job by name instead. It is its own ceiling
/// rather than a share of the evictions, because placement is fixed
/// for a job and the two can't actually climb together. Job-wide is
/// a trade: a fleet-wide stale claim spends givebacks node by node
/// without waiting for any backoff, so sixteen has to cover this
/// pool's nodes meeting one bad publication each.
const MAX_GIVEBACKS: u64 = 16;
/// The first hold on a node that gave a job back, and the cap its
/// doubling reaches. Five minutes is the launcher's publication
/// period, which keeps the job off the stale ad for a whole cycle,
/// though the pass itself (two minutes, plus the cron and collector
/// on top) can still be running when that first hold lapses. The
/// cost is a second giveback under a doubled hold, never an
/// attempt; the cap is the manifest staleness bound, past which the
/// ad that caused the refusal can't still be standing.
const GIVEBACK_BACKOFF_SECS: u64 = 5 * 60;
const GIVEBACK_BACKOFF_CAP_SECS: u64 = 15 * 60;
/// How old a launcher manifest publication may be, and how far
/// ahead of the reader's clock it may sit (#3146). The launcher
/// republishes every five minutes with a two-minute bound on the
/// pass, so fifteen minutes is several missed publications rather
/// than a busy host; thirty seconds is the clock skew the capacity
/// terms already allow. The cron judges the file by these numbers
/// and the ad parser judges the ad again, since a collector can
/// hold an ad long after the cron that emptied it stopped running.
pub(crate) const MANIFEST_MAX_AGE_SECS: u64 = 15 * 60;
pub(crate) const MANIFEST_FUTURE_SECS: u64 = 30;
/// Parser work bounds, not refusal shapes a fixture can isolate:
/// 64 legal tokens never reach either number, so what they bound
/// is the scanning a hostile or broken ad can make this do.
const MANIFEST_TOKENS_WORK_CAP: usize = 32_768;
const MANIFEST_CLAIMS_WORK_CAP: usize = 64;
/// What `condor_status` is asked for. One list, so a field the
/// parser reads can't quietly fall out of the fetch and read as
/// absent on every node.
const STATUS_ATTRS: &str = "Name,FarmNode,FarmPlacement,FarmSoakMemoryCapBytes,FarmGovernorSchema,FarmPreset,FarmBand,FarmBandSource,FarmBandCpuMillicores,FarmBandMemoryBytes,FarmBandMaxCpuMillicores,FarmBandMaxMemoryBytes,FarmBandObservedAt,FarmCpuPercent,FarmMemoryPercent,FarmForegroundCpuMilli,FarmForegroundMemoryMilli,FarmBackgroundMemoryMilli,FarmBaseCpuMillicores,FarmBaseMemoryBytes,FarmBackgroundConcurrency,FarmDeclaredCpuMillicores,FarmDeclaredMemoryBytes,FarmDeclaredBackgroundBytes,FarmDeclaredDiskBytes,FarmEnvelopeDiskBytes,FarmSlots,FarmMemoryShedding,FarmExternalCpuPercent,FarmDiskQuota,FarmProfiles,FarmReadyProfiles,FarmUnreadyProfiles,FarmReadyObserved,FarmOciAllowGpu,FarmOciPrefixes,FarmOciDigests,FarmLabels,FarmDataTier,FarmGoverned,FarmBudgetPercent,FarmBudgetReason,FarmGpuMemoryBytes,FarmFreeGpuMemoryBytes,FarmEnvelopeCpus,FarmEnvelopeMemoryMiB,FarmManifests,FarmManifestsObserved,FarmManifestsConfigDigest,FarmManifestsProfiles,FarmManifestsLabels,FarmManifestsDataTier,FarmManifestsGoverned,MyAddress,PartitionableSlot,SlotTypeId,FarmCapacityObserved,FarmVetoed,Cpus,TotalCpus,Memory,TotalMemory,Disk,TotalDisk,State,LastHeardFrom";

pub(crate) fn manifest_fresh(observed: u64, now: u64) -> bool {
    observed <= now.saturating_add(MANIFEST_FUTURE_SECS)
        && now.saturating_sub(observed) <= MANIFEST_MAX_AGE_SECS
}

fn log_cap_default() -> u64 {
    8 << 20
}
fn command_timeout_default() -> u64 {
    60
}

/// Coordinator configuration, named by one file (`--backend-config`)
/// so scripts cannot disagree about which backend a verb meant.
/// HTCondor's own configuration (pool, IDTOKENS, CCB) stays in
/// `condor_config`; farmd duplicates none of it.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CondorConfig {
    /// Must be `htcondor`.
    pub backend: String,
    /// Coordinator state (mode 700: records, spool, logs, CAS).
    pub state_dir: PathBuf,
    /// The one submitter this coordinator serves. Authentication to
    /// the schedd is the IDTOKEN in `condor_config`'s token directory;
    /// this names the farmd identity records carry.
    pub submitter: String,
    /// HTCondor `CONDOR_CONFIG` for every tool invocation.
    pub condor_config: PathBuf,
    /// Directory holding `condor_submit` etc.; absent means `PATH`.
    #[serde(default)]
    pub condor_bin_dir: Option<PathBuf>,
    /// Schedd name (`-name`), when the config does not pick one.
    #[serde(default)]
    pub schedd: Option<String>,
    /// Execute nodes of record (`FarmNode` values), required
    /// non-empty: jobs require one of them and `queue` shows no
    /// other ad. Collector ads are claims, inventory is ours, and
    /// there is no discovery opt-out. The serde default stays only
    /// so an absent field is refused by that name at load.
    #[serde(default)]
    pub inventory: Vec<String>,
    /// Single-upload quota, bytes. Explicit policy, no default.
    pub upload_quota_bytes: u64,
    /// Single-upload quota, files. Explicit policy, no default.
    pub upload_quota_files: u32,
    /// Per-job log cap, bytes (default 8 MiB, the reference's).
    #[serde(default = "log_cap_default")]
    pub log_cap_bytes: u64,
    /// Bound on one HTCondor tool invocation, seconds (default 60).
    #[serde(default = "command_timeout_default")]
    pub command_timeout_secs: u64,
    /// The negotiator's own capacity bound, carried from the pool
    /// inventory so readiness and `START` judge one number. Absent
    /// means a hand-wired pool, where capacity isn't judged.
    #[serde(default)]
    pub capacity_staleness_secs: Option<u64>,
}

/// Load and validate a backend config file.
pub fn load_config(path: &Path) -> Result<CondorConfig, String> {
    let cfg: CondorConfig = serde_json::from_str(
        &std::fs::read_to_string(path)
            .map_err(|e| format!("backend config {}: {e}", path.display()))?,
    )
    .map_err(|e| format!("backend config {}: {e}", path.display()))?;
    if cfg.inventory.is_empty() {
        return Err(
            "bad-config: inventory is empty; list the execute nodes of record \
             (collector ads are claims, not a roster)"
                .into(),
        );
    }
    if cfg.backend != "htcondor"
        || !safe_id(&cfg.submitter)
        || cfg.upload_quota_bytes == 0
        || cfg.upload_quota_bytes > BLOB_CAP
        || !(1..=64).contains(&cfg.upload_quota_files)
        || !(1..=64 << 20).contains(&cfg.log_cap_bytes)
        || !(1..=600).contains(&cfg.command_timeout_secs)
        // Absolute: condor_submit runs in the spool, other verbs do
        // not, so a relative path would name different files.
        || !cfg.state_dir.is_absolute()
        || !cfg.condor_config.is_absolute()
        || cfg.condor_bin_dir.as_ref().is_some_and(|d| !d.is_absolute())
        || cfg.inventory.iter().any(|n| !safe_id(n))
        || !unique(&cfg.inventory)
        || cfg.schedd.as_deref().is_some_and(|s| {
            s.is_empty() || s.len() > 256 || s.chars().any(|c| c.is_control() || c.is_whitespace())
        })
    {
        return Err(format!(
            "bad-config: backend {:?} submitter {:?} upload quota {} bytes {} files log_cap {} (want htcondor, a safe submitter, quota within BLOB_CAP and 64 files)",
            cfg.backend, cfg.submitter, cfg.upload_quota_bytes, cfg.upload_quota_files,
            cfg.log_cap_bytes
        ));
    }
    Ok(cfg)
}

/// Why a start ran nothing and owes its attempt back. Closed on
/// purpose: a new giveback is a schema change with its own review,
/// the way credit is, rather than a string a wrapper can invent.
/// No submit path pins a claim yet, so the one kind stays dark in a
/// standing pool; the envelope, both re-derivations, and this
/// accounting exist so matching doesn't have to invent any of them
/// under pressure (#3146).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum GivebackKind {
    /// The ad promised a manifest claim the wrapper couldn't
    /// re-derive on the box: the image was deleted, the profile
    /// edited, or the claim gone, all inside the freshness window.
    ManifestClaimMismatch,
}

/// A typed giveback in the wrapper result, never a reason prefix.
/// The reason stays the human sentence, and this is what the
/// coordinator judges, so rewording one can't quietly start
/// spending attempts again. The background reclaim keeps its
/// prefix for now: the launcher writes that record through
/// `refuse_scratch` beside a live custody hold, and moving it is a
/// change to a proved path this slice doesn't need.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Giveback {
    pub(crate) kind: GivebackKind,
    /// The claim the wrapper did re-derive, whole, where it derived
    /// one at all. Absent is its own answer -- no image, no profile,
    /// no claim -- rather than a claim spelled with empty hashes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) observed: Option<ManifestAd>,
}

impl Giveback {
    /// The whole claim or none of it, judged the one way every
    /// manifest reader judges it.
    fn valid(&self) -> bool {
        match self.kind {
            GivebackKind::ManifestClaimMismatch => self.observed.as_ref().is_none_or(|m| m.valid()),
        }
    }
    fn name(&self) -> &'static str {
        match self.kind {
            GivebackKind::ManifestClaimMismatch => "manifest_claim_mismatch",
        }
    }
}

/// One node's giveback hold: the condition that must change, or the
/// backoff that must pass, before this job may match that node
/// again. Other nodes aren't held at all, which is the point of
/// putting the hold in Requirements rather than delaying the
/// resubmission -- a stale ad on one box shouldn't cost a job the
/// rest of the pool.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct GivebackHold {
    /// The refusing node, from the schedd ad where it named one.
    pub(crate) node: String,
    /// The newest giveback this node gave the job.
    pub(crate) giveback: Giveback,
    /// Givebacks from this node, which is what the backoff doubles on.
    pub(crate) count: u64,
    /// When the coordinator recorded the newest refusal, epoch seconds.
    pub(crate) refused_secs: u64,
    /// When the backoff alone releases the node, epoch seconds.
    pub(crate) until_secs: u64,
}

impl GivebackHold {
    pub(crate) fn new(node: &str, giveback: Giveback, count: u64, refused_secs: u64) -> Self {
        let backoff = GIVEBACK_BACKOFF_SECS
            .saturating_mul(1u64 << count.saturating_sub(1).min(2))
            .min(GIVEBACK_BACKOFF_CAP_SECS);
        Self {
            node: node.to_string(),
            giveback,
            count,
            refused_secs,
            until_secs: refused_secs.saturating_add(backoff),
        }
    }
    /// This hold as a Requirements term. A manifest hold releases
    /// early only on a publication the refusal couldn't have seen:
    /// `FarmManifestsObserved` is the fact's own time, so it moves
    /// exactly when the launcher republishes, and the future-skew
    /// margin keeps a fact dated slightly ahead of the coordinator
    /// from releasing the node it just refused. An absent attribute
    /// reads as 0 through the elvis rather than undefined, so an old
    /// cron falls back to the backoff instead of matching nothing.
    /// Whether a republished claim actually fits is the manifest
    /// requirement's question, never this one's.
    fn requirement(&self) -> String {
        match self.giveback.kind {
            GivebackKind::ManifestClaimMismatch => format!(
                "(FarmNode != \"{}\" || (FarmManifestsObserved ?: 0) > {} || time() >= {})",
                self.node,
                self.refused_secs.saturating_add(MANIFEST_FUTURE_SECS),
                self.until_secs
            ),
        }
    }
    fn valid(&self) -> bool {
        safe_id(&self.node)
            && self.giveback.valid()
            && (1..=MAX_GIVEBACKS).contains(&self.count)
            && self.until_secs > self.refused_secs
            && self.until_secs - self.refused_secs <= GIVEBACK_BACKOFF_CAP_SECS
    }
}

/// The coordinator's private record: the farmd job, plus the backend
/// mapping no caller-visible record may carry.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    job: Job,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    priority: Option<i32>,
    cluster: Option<u64>,
    proc_id: u64,
    submit_error: Option<String>,
    upload: Option<QuarantineUploadRecord>,
    /// A cancel the job shape can't always carry: queued jobs don't
    /// validate with cancel_requested, so the tombstone lives here.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    cancel_tombstone: bool,
    #[serde(default)]
    epoch: u64,
    /// The global generation this epoch starts after: the evicted
    /// attempt the reclaim hit, or 0 for the first epoch and for a
    /// legacy record whose eroded history can't be reconstructed.
    /// The wrapper and the launcher keep speaking in cluster-local
    /// starts, and this is what the coordinator translates by.
    #[serde(default, skip_serializing_if = "crate::is_zero")]
    epoch_generation_base: u64,
    /// A durable resubmission intent, recorded by reconcile and
    /// driven by the calling verb after it drops the lock. Absent on
    /// a legacy unconfirmed record, which keeps adoption-only
    /// behavior: its submit may well have happened.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    resubmit: Option<Resubmit>,
    /// Per-node giveback holds, coordinator-private like the epoch:
    /// the job record carries the count and the newest attempt,
    /// while which nodes this job shouldn't rematch hot is
    /// matchmaking state no caller needs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    giveback_holds: Vec<GivebackHold>,
    /// The whole manifest claim this job is pinned to, dark: no
    /// submit path sets it, no requirement renders it, and an
    /// ordinary record serializes nothing here. It lives beside
    /// the holds rather than only in the spool because a giveback
    /// rewrites the spool from this record, and a pin that lived
    /// only there would come back unpinned in the new epoch. It's
    /// also the coordinator's fence on the result -- a typed
    /// giveback for a job this record never pinned is an ordinary
    /// refusal, whatever an envelope was edited to say.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    expected_manifest_claim: Option<ManifestAd>,
}

/// Whether a pin may stand beside this job at all: the whole claim
/// spelled as a claim, and foreground work only, since a background
/// ad lends nothing. The record and the envelope judge it this one
/// way, so a hand-written disposable pin can't pass one and meet a
/// second vocabulary at the other.
fn expected_claim_ok(job: &Job, expected: Option<&ManifestAd>) -> bool {
    expected.is_none_or(|m| m.valid() && !job.spec.background())
}

/// How far a recorded resubmission got, which is the whole retry
/// rule. Farmd retries everything it can prove didn't happen, and
/// only those things: spool, input, and spawn failures (a crash
/// before the marker saved included) leave `NotStarted`, so the next
/// reconciling read tries again. Once the marker says `Started`, a
/// crash, timeout, bad exit, or unparseable answer is adopted by job
/// and epoch and never resubmitted, because absence in `condor_q`
/// doesn't prove the transaction never landed. A `Started` record
/// with no matching ad is named unconfirmed for a person to decide.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
enum Resubmit {
    NotStarted,
    Started,
}

/// Starts this epoch may still take: `max_attempts` minus the
/// attempts it consumed at or below the base. Attempts past the base
/// don't move it, so one number serves the submit file, the transfer,
/// and every generation this epoch translates.
fn epoch_allowance(rec: &Record) -> u64 {
    // Position, not remembered attempts. `finish` records only the
    // final generation, so starts that failed setup while nobody
    // polled aren't in the history; counting them there gave a fresh
    // allowance to a job that had already spent one, and the ceiling
    // depended on polling. Every generation at or below the base ran
    // except the evictions and givebacks themselves. A terminal
    // ceiling start is counted in its total before the base moves,
    // which the saturating subtraction absorbs rather than turning
    // into a fresh allowance nobody will submit.
    rec.job.spec.max_attempts.saturating_sub(
        rec.epoch_generation_base
            .saturating_sub(rec.job.evictions.saturating_add(rec.job.givebacks)),
    )
}

/// An ad-derived local start as a global generation.
fn ad_generation(rec: &Record, local: u64) -> u64 {
    rec.epoch_generation_base + local.clamp(1, epoch_allowance(rec))
}

/// The global generation an ended local count reaches; nothing past
/// it has ended, and a count of 0 hasn't moved past the base at all.
fn ended_generation(rec: &Record, starts: u64) -> u64 {
    rec.epoch_generation_base + starts.min(epoch_allowance(rec))
}

/// The job shape, plus the epoch invariants the translations lean on.
/// The allowance check is what keeps a corrupt base from reaching
/// `clamp(1, 0)`, so it runs at load and at every save alike.
fn validate_record(rec: &Record) -> Result<(), String> {
    validate_job(&rec.job)?;
    let last = rec.job.attempts.last();
    let pending_ok = rec.resubmit.is_none()
        || (rec.job.state == "queued"
            && rec.cluster.is_none()
            && rec.job.evictions < MAX_EVICTIONS
            && rec.job.givebacks < MAX_GIVEBACKS
            && last.is_some_and(|a| {
                a.generation == rec.epoch_generation_base
                    && matches!(a.outcome.as_deref(), Some("evicted" | "given_back"))
            }));
    // The holds are the givebacks, node by node. A total the holds
    // don't account for would buy attempt-free starts in the
    // allowance above with no node held for them, and a repeated
    // node would render two terms where the newer should have
    // replaced the older.
    let mut held = HashSet::new();
    let holds_ok = rec.job.givebacks <= MAX_GIVEBACKS
        && rec
            .giveback_holds
            .iter()
            .fold(0u64, |n, h| n.saturating_add(h.count))
            == rec.job.givebacks
        && rec
            .giveback_holds
            .iter()
            .all(|h| h.valid() && held.insert((h.node.as_str(), h.giveback.name())));
    if rec.epoch >= u64::MAX - 1
        || rec.epoch_generation_base > last.map_or(0, |a| a.generation)
        || epoch_allowance(rec) == 0
        || !pending_ok
        || !holds_ok
        || !expected_claim_ok(&rec.job, rec.expected_manifest_claim.as_ref())
    {
        return Err(format!(
            "corrupt-record: {} epoch {} base {} allowance {} resubmit {:?} state {} cluster {:?} evictions {} givebacks {} holds {} expected_manifest_claim {:?}",
            rec.job.id,
            rec.epoch,
            rec.epoch_generation_base,
            epoch_allowance(rec),
            rec.resubmit,
            rec.job.state,
            rec.cluster,
            rec.job.evictions,
            rec.job.givebacks,
            rec.giveback_holds.len(),
            rec.expected_manifest_claim
        ));
    }
    Ok(())
}

/// What the wrapper reports back. Untrusted: every field is checked
/// against the coordinator's record and the schedd ad before use.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct WrapperResult {
    schema: String,
    job_id: String,
    generation: u64,
    worker: String,
    outcome: String,
    reason: String,
    exit_code: Option<i64>,
    missing_outputs: Vec<String>,
    upload: Option<OneUploadIntent>,
    log_truncated: bool,
    /// Phase timings, when input setup ran. Defaulted so a result an
    /// older wrapper wrote still parses; a newer wrapper's result
    /// needs a coordinator this new, which is why the coordinator
    /// upgrades first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    timings: Option<AttemptTimings>,
    /// A typed giveback, where this start ran nothing for a reason
    /// the job shouldn't pay an attempt for. Defaulted like the
    /// timings, and the same upgrade order applies: a newer
    /// wrapper's giveback needs a coordinator this new.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    giveback: Option<Giveback>,
}

/// The transferred job envelope: the record and coordinator caps.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Transfer {
    pub(crate) schema: String,
    pub(crate) job: Job,
    pub(crate) log_cap_bytes: u64,
    pub(crate) upload_quota_bytes: u64,
    pub(crate) upload_quota_files: u32,
    /// Local starts this epoch may take, when earlier epochs consumed
    /// part of `max_attempts`. Absent means the whole spec, which is
    /// what an initial submit (and an older coordinator) writes; an
    /// older wrapper refuses this field whole, so the coordinator and
    /// the wrapper move together.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) max_starts: Option<u64>,
    /// The whole manifest claim the job is pinned to -- mode,
    /// leased, fingerprint, and image digest together, because a
    /// fingerprint alone can't be inverted into the digest the cron
    /// token contains and the wrapper compares the claim whole.
    /// Dark: the coordinator copies it from its record on every
    /// spool, no submit path sets it there, and no requirement
    /// renders it yet, so an ordinary envelope carries nothing
    /// here and an older wrapper's refusal of the field can only
    /// meet a hand-written disposable pin.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) expected_manifest_claim: Option<ManifestAd>,
}

/// A tool call that produced no answer. Only `condor_submit` looks
/// at `spawned`, because it's the one caller where the difference
/// decides anything: a process that never spawned provably submitted
/// nothing, while a timeout after the spawn may have landed a job.
struct ToolError {
    message: String,
    spawned: bool,
}

/// The HTCondor backend: a coordinator state directory plus the
/// HTCondor command-line tools.
pub struct HtCondorScheduler {
    cfg: CondorConfig,
}

impl HtCondorScheduler {
    /// A backend from a validated config.
    pub fn new(cfg: CondorConfig) -> Self {
        Self { cfg }
    }
    fn dirs(&self) -> Result<(), String> {
        secure_state_root(&self.cfg.state_dir)?;
        // One directory per growing collection, never mixed with the
        // fixed lock and ledger files.
        for d in ["records", "spool", "logs", "cas/objects", "cas/manifests"] {
            std::fs::create_dir_all(self.cfg.state_dir.join(d))
                .map_err(|e| format!("mkdir {d}: {e}"))?;
        }
        Ok(())
    }
    fn lock(&self) -> Result<std::fs::File, String> {
        self.dirs()?;
        let f = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(self.cfg.state_dir.join("transaction.lock"))
            .map_err(|e| e.to_string())?;
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
                return Ok(f);
            }
            if Instant::now() >= deadline {
                return Err("transaction-lock-timeout: not free within 30000ms".into());
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    fn records(&self) -> Result<Vec<Record>, String> {
        self.dirs()?;
        self.records_in()
    }
    /// Records without creating anything: health takes no lock and
    /// makes no directory (records are atomic renames, so each is
    /// whole though the set is not one transaction).
    fn records_in(&self) -> Result<Vec<Record>, String> {
        self.records_within(None, usize::MAX)
    }
    /// The same load, with health's deadline checked inside the
    /// directory, read, and duplicate loops and with capped record
    /// count and size; ordinary verbs pass no deadline and no cap.
    /// Duplicate keys are a hash set, not a quadratic scan.
    fn records_within(&self, deadline: Option<Instant>, cap: usize) -> Result<Vec<Record>, String> {
        let mut out = Vec::new();
        let dir = self.cfg.state_dir.join("records");
        let mut paths: Vec<PathBuf> = Vec::new();
        health::check_deadline(deadline, "reading records")?;
        for e in std::fs::read_dir(&dir).map_err(|e| format!("read records: {e}"))? {
            health::check_deadline(deadline, "reading records")?;
            let p = e.map_err(|e| format!("read records: {e}"))?.path();
            if p.extension().is_some_and(|x| x == "json") {
                paths.push(p);
                if paths.len() > cap {
                    return Err(format!(
                        "records-scan-cap: more than {cap} coordinator records"
                    ));
                }
            }
        }
        paths.sort();
        for p in paths {
            health::check_deadline(deadline, "reading records")?;
            let corrupt = |e: String| format!("corrupt-record: {}: {e}", p.display());
            let text = if deadline.is_some() {
                let mut bytes = Vec::new();
                std::fs::File::open(&p)
                    .and_then(|f| f.take(HEALTH_RECORD_BYTES + 1).read_to_end(&mut bytes))
                    .map_err(|e| corrupt(e.to_string()))?;
                if bytes.len() as u64 > HEALTH_RECORD_BYTES {
                    return Err(corrupt(format!("past {HEALTH_RECORD_BYTES} bytes")));
                }
                String::from_utf8(bytes).map_err(|e| corrupt(e.to_string()))?
            } else {
                std::fs::read_to_string(&p).map_err(|e| corrupt(e.to_string()))?
            };
            let rec: Record = serde_json::from_str(&text).map_err(|e| corrupt(e.to_string()))?;
            validate_record(&rec)?;
            if p.file_stem().is_none_or(|s| s != rec.job.id.as_str()) {
                return Err(format!(
                    "corrupt-record: {} holds {}",
                    p.display(),
                    rec.job.id
                ));
            }
            out.push(rec);
        }
        health::check_deadline(deadline, "checking records")?;
        out.sort_by_key(|r| r.job.sequence);
        let mut duplicate = out
            .windows(2)
            .any(|w| w[0].job.sequence >= w[1].job.sequence);
        let mut keys = HashSet::new();
        for r in &out {
            health::check_deadline(deadline, "checking records")?;
            duplicate |= !keys.insert((
                r.job.submitter.as_str(),
                r.job.spec.idempotency_key.as_str(),
            ));
        }
        if duplicate {
            return Err("corrupt-record: duplicate job sequence or idempotency key".into());
        }
        Ok(out)
    }
    fn save(&self, rec: &Record) -> Result<(), String> {
        validate_record(rec)?;
        atomic_write(
            &self
                .cfg
                .state_dir
                .join("records")
                .join(format!("{}.json", rec.job.id)),
            serde_json::to_string_pretty(rec).unwrap().as_bytes(),
        )
    }
    fn spool(&self, id: &str) -> PathBuf {
        self.cfg.state_dir.join("spool").join(id)
    }
    /// One bounded HTCondor tool call. The environment is scrubbed to
    /// what the tools need plus `CONDOR_CONFIG`, so an ambient
    /// `_CONDOR_*` override cannot retarget a coordinator.
    fn tool(
        &self,
        name: &str,
        args: &[String],
        cwd: Option<&Path>,
    ) -> Result<(bool, String, String), String> {
        self.tool_within(
            name,
            args,
            cwd,
            Duration::from_secs(self.cfg.command_timeout_secs),
        )
        .map_err(|e| e.message)
    }
    fn tool_within(
        &self,
        name: &str,
        args: &[String],
        cwd: Option<&Path>,
        bound: Duration,
    ) -> Result<(bool, String, String), ToolError> {
        use std::os::unix::process::CommandExt;
        let bin = self
            .cfg
            .condor_bin_dir
            .as_ref()
            .map(|d| d.join(name))
            .unwrap_or_else(|| PathBuf::from(name));
        let mut cmd = Command::new(&bin);
        cmd.args(args)
            .env_clear()
            .env("CONDOR_CONFIG", &self.cfg.condor_config)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0);
        for k in ["PATH", "HOME", "USER", "LOGNAME", "LANG", "TMPDIR"] {
            if let Some(v) = std::env::var_os(k) {
                cmd.env(k, v);
            }
        }
        if let Some(d) = cwd {
            cmd.current_dir(d);
        }
        let mut child = cmd.spawn().map_err(|e| ToolError {
            message: format!("scheduler-unavailable: {name} ({}): {e}", bin.display()),
            spawned: false,
        })?;
        // The governor's `run_capped` shape: nonblocking pipes pumped
        // here, never reader threads joined for EOF. A helper that
        // inherits stdout and outlives the leader can delay neither
        // the leader's exit nor the bound.
        let (mut out, mut err) = (child.stdout.take().unwrap(), child.stderr.take().unwrap());
        for fd in [out.as_raw_fd(), err.as_raw_fd()] {
            unsafe {
                let f = libc::fcntl(fd, libc::F_GETFL);
                libc::fcntl(fd, libc::F_SETFL, f | libc::O_NONBLOCK);
            }
        }
        fn pump(r: &mut dyn Read, kept: &mut Vec<u8>) {
            let mut buf = [0u8; 8192];
            for _ in 0..64 {
                match r.read(&mut buf) {
                    Ok(0) => return,
                    Ok(n) => {
                        // Ads are records, not bulk: cap what a tool
                        // may make the coordinator hold, draining and
                        // discarding the rest.
                        let room = (16usize << 20).saturating_sub(kept.len());
                        kept.extend_from_slice(&buf[..n.min(room)]);
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                    Err(_) => return,
                }
            }
        }
        let (mut ob, mut eb) = (Vec::new(), Vec::new());
        let deadline = Instant::now() + bound;
        let status = loop {
            pump(&mut out, &mut ob);
            pump(&mut err, &mut eb);
            match child.try_wait() {
                Ok(Some(s)) => break s,
                Ok(None) if Instant::now() >= deadline => {
                    // The group, not just the leader: a tool's helper
                    // must not outlive the bound that killed it.
                    let pid = child.id() as i32;
                    if pid > 1 {
                        unsafe { libc::kill(-pid, libc::SIGKILL) };
                    }
                    let _ = child.kill();
                    // Bounded reap: a task in uninterruptible sleep
                    // must not stretch the call either.
                    let reap = Instant::now() + Duration::from_secs(1);
                    while Instant::now() < reap && !matches!(child.try_wait(), Ok(Some(_))) {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    return Err(ToolError {
                        message: format!("scheduler-timeout: {name} past {}ms", bound.as_millis()),
                        spawned: true,
                    });
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(5)),
                Err(e) => {
                    return Err(ToolError {
                        message: format!("scheduler-unavailable: {name}: {e}"),
                        spawned: true,
                    })
                }
            }
        };
        // Only bytes already in the pipes, not a wait for EOF.
        pump(&mut out, &mut ob);
        pump(&mut err, &mut eb);
        Ok((
            status.success(),
            String::from_utf8_lossy(&ob).into_owned(),
            String::from_utf8_lossy(&eb).into_owned(),
        ))
    }
    fn schedd_args(&self) -> Vec<String> {
        self.cfg
            .schedd
            .as_ref()
            .map(|s| vec!["-name".to_string(), s.clone()])
            .unwrap_or_default()
    }
    fn tool_json(&self, name: &str, args: &[String]) -> Result<Vec<Value>, String> {
        self.tool_json_within(
            name,
            args,
            Duration::from_secs(self.cfg.command_timeout_secs),
            None,
        )
    }
    fn tool_json_within(
        &self,
        name: &str,
        args: &[String],
        bound: Duration,
        deadline: Option<Instant>,
    ) -> Result<Vec<Value>, String> {
        let (ok, stdout, stderr) = self
            .tool_within(name, args, None, bound)
            .map_err(|e| e.message)?;
        // The one parse is of capped (16 MiB) output and cannot be
        // interrupted, so the deadline is checked on both sides of
        // it rather than sold as bounding it from inside.
        health::check_deadline(deadline, "parsing ads")?;
        if !ok {
            return Err(format!(
                "scheduler-unreachable: {name}: {}",
                truncate_str(clean_text(stderr.trim()).trim(), 500)
            ));
        }
        let ads = if stdout.trim().is_empty() {
            vec![]
        } else {
            serde_json::from_str(&stdout)
                .map_err(|e| format!("scheduler-protocol: {name} JSON: {e}"))?
        };
        health::check_deadline(deadline, "parsing ads")?;
        Ok(ads)
    }
}

fn ad_u64(ad: &Value, keys: &[&str]) -> u64 {
    keys.iter()
        .find_map(|k| {
            ad[k]
                .as_u64()
                .or_else(|| ad[k].as_f64().map(|f| f.max(0.0) as u64))
        })
        .unwrap_or(0)
}

/// The operator view of the startd ads: the records that can be
/// shown, and the listed nodes that cannot, by our name only.
/// Roots and claimed capacities are ad claims and site detail, so
/// neither leaves here.
struct WorkerView {
    workers: Vec<WorkerRecord>,
    /// Listed nodes whose ads do not all parse to one `Name` root,
    /// sorted (nodes iterate sorted). Never an error: the view must
    /// not become a matchmaking veto.
    ambiguous_nodes: Vec<String>,
    /// Listed nodes the negotiator can't use as the pool intends,
    /// with the reasons their ads give. A public ad isn't readiness:
    /// a shared-port daemon that couldn't bind left a node advertised
    /// for almost two minutes with no `MyAddress` at all, and this
    /// view called it claimable throughout.
    not_ready: Vec<(String, Vec<String>)>,
}

/// One integer a capacity ad must carry; absent or fractional is
/// not a zero the reader may invent.
fn ad_num(ad: &Value, key: &str) -> Option<u64> {
    ad[key].as_u64()
}

fn fresh_stamp_within(t: Option<u64>, bound: u64, future: u64, now: u64) -> bool {
    t.is_some_and(|t| t.saturating_add(bound) >= now && t <= now.saturating_add(future))
}

/// The capacity, band, and `LastHeardFrom` stamps, with the thirty
/// seconds of future allowance the capacity cron and `START` also
/// spell. Readiness carries its own pair of numbers in `pool`, and
/// its reader asks for those rather than borrowing this one, so the
/// cron, the job Requirements, and this view can't drift apart just
/// because the two allowances happen to match today.
fn fresh_stamp(t: Option<u64>, bound: u64, now: u64) -> bool {
    fresh_stamp_within(t, bound, 30, now)
}

fn has_ccb(ad: &Value) -> bool {
    ad["MyAddress"]
        .as_str()
        .is_some_and(|m| m.contains("CCBID=") && m.contains("PrivNet="))
}

/// Why one node's partitionable ads don't make it ready, foreground
/// and background apart and in the operator's words. The split is
/// the point: a vetoed background suppresses the soak record while
/// the foreground stays claimable, and a temporarily full worker
/// still fits statically. Dynamic slots judge nothing here, since a
/// claimed one can't lend the partitionable slot its address, its
/// cap, or a fresh stamp.
fn not_ready_reasons(
    fg: Option<&Value>,
    bg: Option<&Value>,
    background_present: bool,
    tier: Option<&str>,
    staleness: Option<u64>,
    now: u64,
) -> (Vec<String>, Vec<String>) {
    let mut foreground = Vec::new();
    match fg {
        None => foreground.push("no-partitionable-slot".into()),
        Some(a) => {
            // Classic CCB is the pool shape the templates generate,
            // so a ready ad carries a CCB contact on a private
            // network, not just an address.
            if !has_ccb(a) {
                foreground.push("no-ccb-address".into());
            }
            if tier.is_none() {
                foreground.push("no-data-tier".into());
            }
            // A dead capacity cron and a stale ad both read as a
            // negotiator that won't match. Five minutes clears the
            // cron period, the update interval, negotiation, and
            // ordinary clock skew.
            if let Some(bound) = staleness {
                if !fresh_stamp(ad_num(a, "FarmCapacityObserved"), bound, now) {
                    foreground.push("stale-capacity".into());
                }
            }
            if a["FarmVetoed"].as_bool() == Some(true) {
                foreground.push("vetoed".into());
            }
            if !fresh_stamp(ad_num(a, "LastHeardFrom"), 300, now) {
                foreground.push("stale-ad".into());
            }
        }
    }
    if fg.is_none() && tier.is_none() {
        foreground.push("no-data-tier".into());
    }
    let mut background = Vec::new();
    if background_present {
        match bg {
            None => background.push("background-no-slot".into()),
            Some(a) => {
                if !has_ccb(a) {
                    background.push("background-no-ccb".into());
                }
                let cap = ad_num(a, "FarmSoakMemoryCapBytes").filter(|n| *n > 0);
                if cap.is_none() {
                    background.push("background-no-cap".into());
                } else if cap
                    .zip(ad_num(a, "FarmBaseMemoryBytes"))
                    .is_some_and(|(cap, base)| cap > base)
                {
                    background.push("background-cap-over-base".into());
                }
                if a["FarmVetoed"].as_bool() == Some(true) {
                    background.push("background-vetoed".into());
                }
                if !fresh_stamp(ad_num(a, "LastHeardFrom"), 300, now) {
                    background.push("stale-background".into());
                }
                if let Some(bound) = staleness {
                    if !fresh_stamp(ad_num(a, "FarmCapacityObserved"), bound, now) {
                        background.push("background-stale-capacity".into());
                    }
                }
                // Factors judge admission, so a missing or torn one
                // suppresses the soak record rather than clamping
                // into a discount nobody chose.
                if [
                    "FarmForegroundCpuMilli",
                    "FarmForegroundMemoryMilli",
                    "FarmBackgroundMemoryMilli",
                ]
                .iter()
                .any(|k| ad_num(a, k).is_none_or(|n| !(1000..=4000).contains(&n)))
                {
                    background.push("background-bad-factors".into());
                }
                if ad_num(a, "FarmBackgroundConcurrency").is_none_or(|n| !(1..=1024).contains(&n)) {
                    background.push("background-bad-concurrency".into());
                }
                if ad_num(a, "FarmDeclaredMemoryBytes").is_none()
                    || ad_num(a, "FarmDeclaredBackgroundBytes").is_none()
                {
                    background.push("background-bad-capacity".into());
                }
            }
        }
    }
    (foreground, background)
}

/// One startd ad's image readiness, split by what it may decide.
/// A hard reason says this placement can run nothing it configures
/// right now, which settles `can_claim` in the foreground. It
/// doesn't suppress the soak record in the background, though,
/// because that record is also what submit fit asks for, and
/// dropping it would refuse background work as unfittable instead
/// of queueing it the way foreground and reference work queue.
/// The job Requirements already do the matching there. Advisory
/// reasons only name the node in `not_ready` and pool-check, as a
/// background hard reason does: a node with one cold digest beside
/// a warm one still runs the warm profile's work, and calling it
/// unclaimable whole would throw away exactly the capacity
/// per-profile readiness exists to keep.
#[derive(Default)]
struct AdReadiness {
    hard: Vec<String>,
    advisory: Vec<String>,
    /// The configured profiles fresh verdicts vouched for, or none
    /// of them where the ad's date couldn't be trusted. `None` is an
    /// ad that publishes no readiness at all, which says nothing
    /// either way and leaves the record's profiles as the tokens
    /// advertised them.
    ready: Option<Vec<String>>,
}

/// Judge one placement's readiness attributes against the profiles
/// its static tokens configure. The reader mirrors the job
/// Requirements rather than inventing a second policy: the ready
/// list and its date decide, with the same window, while the
/// unready list only explains. That's why a missing or torn
/// explanation reads `readiness-unknown` instead of closing a node
/// the negotiator would still match. The cron already judged each
/// profile on its own probe date and dated the list by its oldest
/// ready verdict, so one stale profile arrives here in the unready
/// list beside warm neighbours rather than closing the placement;
/// a date outside the window beside a ready list means no cron
/// has re-dated the ad since, which is the `stale-readiness`
/// below, and Requirements pause on exactly the same ad. Where
/// nothing is ready the cron dates the newest verdict it can, so a
/// wholly cold store keeps its codes instead of collapsing into
/// that name.
///
/// Undefined is the legacy shape, and only a generated pool
/// (`capacity_staleness_secs` present) hears about it, as advice. A
/// hand-wired pool never promised a capacity cron, so silence is
/// the honest reading there; a generated one whose cron predates
/// readiness should say so before somebody wonders why cold
/// digests keep burning attempts. A cron this build wrote always
/// emits all three attributes, empty and zero included, so a
/// missing readiness file arrives here as a zero date rather
/// than as the legacy shape.
fn ad_readiness(
    ad: &Value,
    configured: &[String],
    generated: bool,
    background: bool,
    now: u64,
) -> AdReadiness {
    let prefix = if background { "background-" } else { "" };
    let mut out = AdReadiness::default();
    if configured.is_empty() {
        return out;
    }
    let list = match &ad["FarmReadyProfiles"] {
        Value::Null => {
            if generated {
                out.advisory.push(format!("{prefix}readiness-unpublished"));
            }
            return out;
        }
        Value::String(list) => list,
        // Present but not a list is a claim nobody can judge, not
        // the legacy absence Requirements lets through.
        _ => {
            out.hard.push(format!("{prefix}bad-readiness-ad"));
            out.ready = Some(Vec::new());
            return out;
        }
    };
    if !fresh_stamp_within(
        ad_num(ad, "FarmReadyObserved"),
        crate::pool::READINESS_STALE_SECS,
        crate::pool::READINESS_FUTURE_SECS,
        now,
    ) {
        out.hard.push(format!("{prefix}stale-readiness"));
        out.ready = Some(Vec::new());
        return out;
    }
    // Capped, safe, configured names only. An ad is a claim, so a
    // name the static tokens don't configure vouches for nothing,
    // and a list longer than sixty-four profiles could spell isn't
    // read past its cap at all.
    fn capped(text: &str) -> &str {
        if text.len() > 16384 {
            ""
        } else {
            text
        }
    }
    let mut ready: Vec<String> = Vec::new();
    for name in capped(list).split(',').take(128) {
        if safe_id(name) && configured.iter().any(|c| c == name) && !ready.iter().any(|r| r == name)
        {
            ready.push(name.to_string());
        }
    }
    let mut codes: Vec<(&str, &str)> = Vec::new();
    for entry in capped(ad["FarmUnreadyProfiles"].as_str().unwrap_or(""))
        .split(',')
        .take(128)
    {
        if let Some((name, code)) = entry.split_once(':') {
            if safe_id(name)
                && crate::pool::readiness_code_ok(code)
                && configured.iter().any(|c| c == name)
                && !codes.iter().any(|(n, _)| *n == name)
            {
                codes.push((name, code));
            }
        }
    }
    out.advisory = configured
        .iter()
        .filter(|name| !ready.contains(name))
        .map(|name| {
            let code = codes
                .iter()
                .find(|(n, _)| *n == name)
                .map(|(_, code)| *code)
                .unwrap_or("readiness-unknown");
            format!("{prefix}profile-not-ready:{name}:{code}")
        })
        .collect();
    if ready.is_empty() {
        out.hard.push(format!("{prefix}no-ready-profiles"));
    }
    out.ready = Some(ready);
    out
}

/// The governed numbers one foreground capacity ad carries, judged
/// whole. `None` is a named not-ready node, never a record with the
/// governor quietly dropped, because that record would fit as an
/// ungoverned box.
struct Band {
    governor: GovernorAd,
    max_cpu: u64,
    max_memory: u64,
    base_cpu: u64,
    base_memory: u64,
    disk: u64,
    slots: u64,
    declared_cpu: u64,
    declared_memory: u64,
    declared_background: u64,
    declared_disk: u64,
}

fn governed_band(ad: &Value, staleness: Option<u64>, now: u64) -> Option<Band> {
    let preset = ad["FarmPreset"].as_str()?;
    let band = ad["FarmBand"].as_str()?;
    let source = ad["FarmBandSource"].as_str()?;
    let disk_quota = ad["FarmDiskQuota"].as_str()?;
    let observed = ad_num(ad, "FarmBandObservedAt")?;
    let cpu = ad_num(ad, "FarmBandCpuMillicores")?;
    let memory = ad_num(ad, "FarmBandMemoryBytes")?;
    let max_cpu = ad_num(ad, "FarmBandMaxCpuMillicores")?;
    let max_memory = ad_num(ad, "FarmBandMaxMemoryBytes")?;
    let base_cpu = ad_num(ad, "FarmBaseCpuMillicores")?;
    let base_memory = ad_num(ad, "FarmBaseMemoryBytes")?;
    let disk = ad_num(ad, "FarmEnvelopeDiskBytes")?;
    let slots = ad_num(ad, "FarmSlots")?;
    let declared_cpu = ad_num(ad, "FarmDeclaredCpuMillicores")?;
    let declared_memory = ad_num(ad, "FarmDeclaredMemoryBytes")?;
    let declared_background = ad_num(ad, "FarmDeclaredBackgroundBytes")?;
    let declared_disk = ad_num(ad, "FarmDeclaredDiskBytes")?;
    let cpu_percent = ad_num(ad, "FarmCpuPercent")?;
    let memory_percent = ad_num(ad, "FarmMemoryPercent")?;
    let external = ad_num(ad, "FarmExternalCpuPercent")?;
    let shedding = ad["FarmMemoryShedding"].as_bool()?;
    let fg_cpu_milli = ad_num(ad, "FarmForegroundCpuMilli")?;
    let fg_memory_milli = ad_num(ad, "FarmForegroundMemoryMilli")?;
    if !matches!(preset, "dedicated" | "desktop" | "server" | "devserver")
        || !matches!(band, "active" | "ramping" | "ceiling")
        || !matches!(source, "governor" | "fallback")
        || !matches!(disk_quota, "none" | "ext4-image")
        || !fresh_stamp(Some(observed), staleness.unwrap_or(300), now)
        || cpu_percent > 100
        || memory_percent > 100
        || external > 100
        || !(1..=100_000_000).contains(&base_cpu)
        || base_memory == 0
        || base_memory > 1 << 55
        || max_cpu == 0
        || max_cpu > base_cpu
        || max_memory == 0
        || max_memory > base_memory
        || cpu > max_cpu
        || memory > max_memory
        || disk == 0
        || disk > 1 << 55
        || !(1..=256).contains(&slots)
        || declared_cpu > 100_000_000
        || declared_memory > 1 << 55
        || declared_background > 1 << 55
        || declared_disk > 1 << 55
        || !(1000..=4000).contains(&fg_cpu_milli)
        || !(1000..=4000).contains(&fg_memory_milli)
    {
        return None;
    }
    Some(Band {
        governor: GovernorAd {
            profile: preset.into(),
            // The band alone, rather than probe detail the ad
            // deliberately doesn't carry. Presence stays unknown
            // for the same reason.
            state: band.into(),
            presence: "unknown".into(),
            source: "unknown".into(),
            cpu_percent,
            memory_percent,
            envelope_cpu_millicores: cpu,
            envelope_memory_bytes: memory,
            frozen: cpu == 0,
            memory_shedding: shedding,
            external_cpu_percent: external,
            disk_quota: disk_quota.into(),
            reason: "capacity ad".into(),
            band_source: Some(source.into()),
            band_observed_secs: Some(observed),
            foreground_cpu_milli: fg_cpu_milli,
            foreground_memory_milli: fg_memory_milli,
        },
        max_cpu,
        max_memory,
        base_cpu,
        base_memory,
        disk,
        slots,
        declared_cpu,
        declared_memory,
        declared_background,
        declared_disk,
    })
}

impl HtCondorScheduler {
    /// Worker records from startd ads, cross-checked against the
    /// inventory. Ads are claims by some token holder (a hand-inserted
    /// ad claiming a listed node, with inflated capacity, owned this
    /// view live; collector identity is self-asserted, so no identity
    /// clause earns its keep), so an unlisted node never appears,
    /// numbers are clamped to what a record may hold, and the wrapper
    /// rechecks its own config before running anything. A listed node
    /// is shown only if every ad claiming it parses to one and the
    /// same `Name` root (the suffix after the last `@`, non-empty on
    /// both sides: partitionable `slot1@ep` and dynamic `slot1_1@ep`
    /// share one); more than one root, or any missing or unparseable
    /// `Name`, drops the node and names it ambiguous instead -- a
    /// filter, not authentication, since an inflated ad under the
    /// real root still claims its node. Exactly one foreground
    /// partitionable ad and at most one background one then build
    /// the record, with claimed dynamic slots counted and nothing
    /// else read from them: biggest-ad-wins let collector order pick
    /// a dynamic slot's profiles and a claimed slot's memory.
    /// More than one of either, or two that disagree about the
    /// node, is ambiguous rather than a record that picks. It's an
    /// operator view, not matchmaking's input.
    fn workers(&self) -> Result<WorkerView, String> {
        self.workers_within(None)
    }
    /// With health's deadline: the tool gets only the time remaining,
    /// and the ad loops check it as they go. Ads group by node in one
    /// pass, not a filter of every ad per node.
    fn workers_within(&self, deadline: Option<Instant>) -> Result<WorkerView, String> {
        let bound = match deadline {
            Some(d) => d
                .checked_duration_since(Instant::now())
                .filter(|d| !d.is_zero())
                .ok_or("scheduler-timeout: health deadline spent before condor_status")?,
            None => Duration::from_secs(self.cfg.command_timeout_secs),
        };
        let ads = self.tool_json_within(
            "condor_status",
            &["-json".into(), "-attributes".into(), STATUS_ATTRS.into()],
            bound,
            deadline,
        )?;
        self.workers_from_ads(&ads, deadline, crate::now_ms() / 1000)
    }
    /// The view over ads already fetched, with the reader's clock
    /// named once. Split from the fetch so fixtures can judge what a
    /// foreground, background, and dynamic ad each contribute
    /// without a daemon, and one `now` means two nodes can't be
    /// judged against different clocks inside one view.
    fn workers_from_ads(
        &self,
        ads: &[Value],
        deadline: Option<Instant>,
        now: u64,
    ) -> Result<WorkerView, String> {
        let inventory: HashSet<&str> = self.cfg.inventory.iter().map(|s| s.as_str()).collect();
        let mut by_node: HashMap<String, Vec<&Value>> = HashMap::new();
        for ad in ads {
            health::check_deadline(deadline, "parsing ads")?;
            if let Some(n) = ad["FarmNode"].as_str() {
                if safe_id(n) && inventory.contains(n) {
                    by_node.entry(n.to_string()).or_default().push(ad);
                }
            }
        }
        let mut nodes: Vec<String> = by_node.keys().cloned().collect();
        nodes.sort();
        let mut out = Vec::new();
        let mut ambiguous_nodes = Vec::new();
        let mut not_ready = Vec::new();
        for node in nodes {
            health::check_deadline(deadline, "parsing ads")?;
            let mine = &by_node[&node];
            // Exactly one ad root, before anything is believed. An
            // unparseable `Name` counts against the node rather
            // than being ignored: dropping the malformed ad alone
            // would show the honest box beside a claimant the
            // operator never hears about.
            let mut roots: std::collections::HashSet<&str> = Default::default();
            let mut ambiguous = false;
            for ad in mine {
                health::check_deadline(deadline, "parsing ads")?;
                match ad["Name"]
                    .as_str()
                    .and_then(|n| n.rsplit_once('@'))
                    .filter(|(slot, root)| !slot.is_empty() && !root.is_empty())
                    .map(|(_, root)| root)
                {
                    Some(r) => {
                        roots.insert(r);
                    }
                    _ => ambiguous = true,
                }
            }
            // One tier per node, for the same reason as one root: ads
            // that disagree about what the box may receive can't be
            // collapsed into a record that picks the wider one.
            let mut tier: Option<Option<&str>> = None;
            for ad in mine {
                let t = ad["FarmDataTier"]
                    .as_str()
                    .filter(|t| DATA_TIERS.contains(t));
                // A tier string outside the vocabulary counts against
                // the node rather than reading as no tier.
                if ad["FarmDataTier"].is_string() && t.is_none() {
                    ambiguous = true;
                }
                match tier {
                    None => tier = Some(t),
                    Some(seen) if seen != t => ambiguous = true,
                    _ => {}
                }
            }
            // Foreground plus its -bg startd, and nothing else.
            if roots.len() > 2
                || roots.iter().filter(|r| !r.contains("-bg.")).count() > 1
                || roots.iter().filter(|r| r.contains("-bg.")).count() > 1
                || mine.iter().any(|a| {
                    let placement = a["FarmPlacement"].as_str();
                    let bg = placement == Some("background");
                    let name = a["Name"].as_str().unwrap_or("");
                    (!a["FarmPlacement"].is_null()
                        && !matches!(placement, Some("foreground" | "background")))
                        || (bg != name.contains("-bg.") && a["FarmPlacement"].is_string())
                })
            {
                ambiguous = true;
            }
            if ambiguous {
                ambiguous_nodes.push(node);
                continue;
            }
            let tier = tier.flatten();
            // One primary partitionable ad per placement. The
            // backfill partitionable slot (type 2) shadows the same
            // resources, so it builds nothing here; ads with no type
            // are the older single-slot shape and stay primary.
            // Claimed dynamic slots of either type are running work.
            let partitionable = |background: bool| {
                mine.iter()
                    .copied()
                    .filter(|a| {
                        (a["FarmPlacement"].as_str() == Some("background")) == background
                            && a["PartitionableSlot"].as_bool() == Some(true)
                            && a["SlotTypeId"].as_u64().is_none_or(|t| t == 1)
                    })
                    .collect::<Vec<_>>()
            };
            let foreground_ads = partitionable(false);
            let background_ads = partitionable(true);
            if foreground_ads.len() > 1 || background_ads.len() > 1 {
                ambiguous_nodes.push(node);
                continue;
            }
            let fg = foreground_ads.first().copied();
            let bg = background_ads.first().copied();
            // Static identity must agree, or the node is ambiguous.
            // Dynamic terms deliberately don't: the two capacity
            // crons run on their own clocks, so a band or a declared
            // snapshot caught mid-change is readiness. Stable fact
            // fields sit between those, judged below as a background
            // reason rather than dropped.
            if let (Some(fg), Some(bg)) = (fg, bg) {
                if ["FarmProfiles", "FarmLabels", "FarmGoverned"]
                    .iter()
                    .any(|k| fg[*k] != bg[*k])
                {
                    ambiguous_nodes.push(node);
                    continue;
                }
            }
            // A cap on the foreground ad promises a background
            // startd, so one that never advertised is a named reason
            // rather than a ready node with no background at all.
            let background_present = mine
                .iter()
                .any(|a| a["FarmPlacement"].as_str() == Some("background"))
                || fg.is_some_and(|a| ad_num(a, "FarmSoakMemoryCapBytes").is_some_and(|n| n > 0));
            let (mut fg_reasons, mut bg_reasons) = not_ready_reasons(
                fg,
                bg,
                background_present,
                tier,
                self.cfg.capacity_staleness_secs,
                now,
            );
            // The stable fact fields shouldn't skew between crons.
            // Where they do, the soak record would mix the
            // background's cap and factors with the foreground's
            // base, so that record is what goes, with the foreground
            // claimable and the node named.
            if let (Some(fg), Some(bg)) = (fg, bg) {
                if [
                    "FarmGovernorSchema",
                    "FarmPreset",
                    "FarmBaseCpuMillicores",
                    "FarmBaseMemoryBytes",
                    "FarmBandMaxCpuMillicores",
                    "FarmBandMaxMemoryBytes",
                    "FarmSlots",
                    "FarmEnvelopeDiskBytes",
                    "FarmDiskQuota",
                    "FarmForegroundCpuMilli",
                    "FarmForegroundMemoryMilli",
                    "FarmBackgroundMemoryMilli",
                    "FarmBackgroundConcurrency",
                    "FarmSoakMemoryCapBytes",
                ]
                .iter()
                .any(|k| fg[*k] != bg[*k])
                {
                    bg_reasons.push("background-cron-disagreement".into());
                }
            }
            let Some(fg) = fg else {
                fg_reasons.extend(bg_reasons);
                not_ready.push((node, fg_reasons));
                continue;
            };
            let claimed = |background: bool| {
                mine.iter()
                    .filter(|a| {
                        (a["FarmPlacement"].as_str() == Some("background")) == background
                            && a["State"].as_str() == Some("Claimed")
                    })
                    .count() as u64
            };
            let (mut profiles, profile_ambiguous) =
                parse_profile_tokens(fg["FarmProfiles"].as_str().unwrap_or(""), deadline)?;
            if profile_ambiguous {
                ambiguous_nodes.push(node);
                continue;
            }
            // Image readiness per placement, since the two crons run
            // on their own clocks over the same capacity mount. The
            // foreground's hard reasons settle claiming, while the
            // background's stay out of `bg_reasons` on purpose: any
            // reason in that list suppresses the soak record below,
            // and static fit wants a soak record for background
            // work, so a stale sweep or a wholly cold store would
            // refuse that work at submit instead of queueing it as
            // foreground and reference work do. Nothing is lost by
            // keeping the record, since the job Requirements are
            // what keep a cold digest from matching, and the reasons
            // still name the node below. A fresh subset in either
            // placement only names the cold profiles. Configured
            // profiles stay in the record whatever the sweep said,
            // marked by the foreground's reading, so submit queues
            // work a configured node fits statically instead of
            // calling it unfittable while a digest is still on its
            // way to the store.
            let configured: Vec<String> = profiles.iter().map(|p| p.name.clone()).collect();
            let generated = self.cfg.capacity_staleness_secs.is_some();
            let foreground_ready = ad_readiness(fg, &configured, generated, false, now);
            fg_reasons.extend(foreground_ready.hard);
            let mut advisory = foreground_ready.advisory;
            let mut background_readiness = Vec::new();
            if let Some(bg) = bg {
                let background_ready = ad_readiness(bg, &configured, generated, true, now);
                background_readiness = background_ready.hard;
                advisory.extend(background_ready.advisory);
            }
            if let Some(ready) = foreground_ready.ready {
                for profile in &mut profiles {
                    profile.image_ready = ready.contains(&profile.name);
                }
            }
            // Manifest claims come from this ad alone -- the one
            // foreground partitionable slot. Both startds run the
            // same capacity cron, so a background ad carries the
            // same string, and a dynamic slot may carry terms of
            // its own; neither is read here, because background work
            // takes no leased job and a claimed slot can't lend the
            // partitionable one a claim it didn't make. A bad set
            // empties the claims and leaves the node standing.
            apply_manifest_claims(&mut profiles, fg, now);
            let mut labels = Vec::new();
            for l in fg["FarmLabels"].as_str().unwrap_or("").split(',') {
                health::check_deadline(deadline, "parsing ads")?;
                if labels.len() > 64 {
                    break; // past a record's cap; validation drops it
                }
                if safe_id(l) {
                    labels.push(l.to_string());
                }
            }
            // A governed ad is judged whole. Refusing a bad band by
            // dropping only the governor would leave a box that fits
            // as ungoverned, which is the open direction.
            let band = if fg["FarmGoverned"].as_bool() != Some(true)
                && fg["FarmGovernorSchema"].is_null()
            {
                None
            } else {
                match (ad_num(fg, "FarmGovernorSchema") == Some(1))
                    .then(|| governed_band(fg, self.cfg.capacity_staleness_secs, now))
                    .flatten()
                {
                    Some(band) => Some(band),
                    None => {
                        fg_reasons.push("bad-governor-ad".into());
                        fg_reasons.extend(bg_reasons);
                        fg_reasons.extend(background_readiness);
                        fg_reasons.extend(advisory);
                        not_ready.push((node, fg_reasons));
                        continue;
                    }
                }
            };
            let running_fg = claimed(false);
            let (
                slots,
                cpus,
                memory_bytes,
                disk_bytes,
                free_cpus,
                free_memory_bytes,
                free_disk_bytes,
                cpu_millicores,
                free_cpu_millicores,
                governor,
                soak,
            ) = match &band {
                Some(band) => {
                    // Ceiling totals in bytes and millicores, exactly
                    // as the reference advertisement builds them. The
                    // template's MiB truncation used to put a 100%
                    // band over a non-MiB base above the ad's memory,
                    // and validation dropped the node silently.
                    let declared = band
                        .declared_memory
                        .saturating_add(band.declared_background);
                    let free_milli = band
                        .governor
                        .envelope_cpu_millicores
                        .saturating_sub(band.declared_cpu)
                        .min(band.max_cpu);
                    // Any background reason in `bg_reasons`
                    // suppresses the soak record, and static fit then
                    // refuses background work by name, while a
                    // temporarily full foreground still fits
                    // statically. That's right for a vetoed, stale,
                    // or torn background ad, which can't describe the
                    // capacity at all. Image readiness isn't in the
                    // list, above, because a cold store still leaves
                    // the capacity exactly as advertised and the job
                    // should wait for its digest rather than refuse.
                    let soak = bg.filter(|_| bg_reasons.is_empty()).map(|a| {
                        let cap = ad_num(a, "FarmSoakMemoryCapBytes").unwrap_or(0);
                        let declared_memory = ad_num(a, "FarmDeclaredMemoryBytes").unwrap_or(0);
                        let declared_background =
                            ad_num(a, "FarmDeclaredBackgroundBytes").unwrap_or(0);
                        let concurrency = ad_num(a, "FarmBackgroundConcurrency").unwrap_or(1);
                        SoakAd {
                            memory_cap_bytes: cap,
                            static_cpu_millicores: band.base_cpu,
                            static_memory_bytes: band.base_memory,
                            running: claimed(true).min(concurrency),
                            free_memory_bytes: cap.saturating_sub(declared_background).min(
                                band.base_memory.saturating_sub(
                                    declared_memory.saturating_add(declared_background),
                                ),
                            ),
                            concurrency,
                            foreground_cpu_milli: ad_num(a, "FarmForegroundCpuMilli")
                                .unwrap_or(1000),
                            foreground_memory_milli: ad_num(a, "FarmForegroundMemoryMilli")
                                .unwrap_or(1000),
                            background_memory_milli: ad_num(a, "FarmBackgroundMemoryMilli")
                                .unwrap_or(1000),
                        }
                    });
                    (
                        band.slots,
                        band.max_cpu.div_ceil(1000),
                        band.max_memory,
                        band.disk,
                        free_milli / 1000,
                        band.governor
                            .envelope_memory_bytes
                            .saturating_sub(band.declared_memory)
                            .min(band.base_memory.saturating_sub(declared))
                            .min(band.max_memory),
                        band.disk.saturating_sub(band.declared_disk),
                        band.max_cpu,
                        free_milli,
                        Some(band.governor.clone()),
                        soak,
                    )
                }
                None => {
                    let cpus = ad_u64(fg, &["TotalCpus", "Cpus"]).clamp(1, 100_000);
                    let memory = ad_u64(fg, &["TotalMemory", "Memory"])
                        .saturating_mul(1024 * 1024)
                        .min(1 << 55);
                    let disk = ad_u64(fg, &["TotalDisk", "Disk"])
                        .saturating_mul(1024)
                        .min(1 << 55);
                    (
                        ad_num(fg, "FarmSlots")
                            .filter(|n| (1..=256).contains(n))
                            .unwrap_or_else(|| cpus.min(256)),
                        cpus,
                        memory,
                        disk,
                        ad_u64(fg, &["Cpus"]).min(cpus),
                        ad_u64(fg, &["Memory"])
                            .saturating_mul(1024 * 1024)
                            .min(memory),
                        ad_u64(fg, &["Disk"]).saturating_mul(1024).min(disk),
                        0,
                        0,
                        None,
                        None,
                    )
                }
            };
            let budget_percent = ad_num(fg, "FarmBudgetPercent").filter(|p| *p <= 100);
            let budget_reason = fg["FarmBudgetReason"]
                .as_str()
                .filter(|r| crate::tray::valid_budget_reason(r))
                .map(String::from);
            let gpu_memory_bytes = ad_num(fg, "FarmGpuMemoryBytes").filter(|g| *g <= 1 << 50);
            let free_gpu_memory_bytes = gpu_memory_bytes.map(|total_g| {
                ad_num(fg, "FarmFreeGpuMemoryBytes")
                    .unwrap_or_else(|| {
                        let pct = budget_percent.unwrap_or(100);
                        total_g.saturating_mul(pct) / 100
                    })
                    .min(total_g)
            });
            let (free_cpus, free_memory_bytes, cpu_millicores, free_cpu_millicores) =
                if band.is_none() {
                    if let Some(pct) = budget_percent {
                        let cap_cpus = cpus.saturating_mul(pct) / 100;
                        let cap_mem = memory_bytes.saturating_mul(pct) / 100;
                        let fc = free_cpus.min(cap_cpus);
                        (
                            fc,
                            free_memory_bytes.min(cap_mem),
                            cpus.saturating_mul(1000),
                            fc.saturating_mul(1000),
                        )
                    } else {
                        (
                            free_cpus,
                            free_memory_bytes,
                            cpu_millicores,
                            free_cpu_millicores,
                        )
                    }
                } else {
                    (
                        free_cpus,
                        free_memory_bytes,
                        cpu_millicores,
                        free_cpu_millicores,
                    )
                };
            let running = running_fg.min(slots);
            let free_capacity = if band.is_some() {
                free_cpu_millicores > 0
            } else {
                free_cpus > 0
            };
            // Ready and free, never free alone: the node whose
            // shared port hadn't bound had eight free CPUs in its ad
            // and no way for the negotiator to reach it. Foreground
            // reasons alone decide it, the foreground's hard image
            // readiness included, since the background's own
            // capacity reasons already suppressed its record above
            // where they had to. Background readiness and advisory
            // reasons decide neither, so a fresh subset, a stale
            // background sweep, and a wholly cold background store
            // all keep the soak record standing while pool-check
            // names what the sweep found.
            let can_claim = fg_reasons.is_empty() && running < slots && free_capacity;
            let mut reasons = fg_reasons;
            reasons.extend(bg_reasons);
            reasons.extend(background_readiness);
            reasons.extend(advisory);
            if !reasons.is_empty() {
                not_ready.push((node.clone(), reasons));
            }
            let oci_runner = parse_oci_runner_ad(fg, &profiles);
            let rec = WorkerRecord {
                id: node.clone(),
                last_seen_ms: ad_u64(fg, &["LastHeardFrom"]).saturating_mul(1000).max(1),
                ad: Advertisement {
                    labels,
                    profiles,
                    allowed_submitters: vec![],
                    submitter_limits: Default::default(),
                    pause_note: None,
                    slots,
                    cpus,
                    memory_bytes,
                    disk_bytes,
                    free_cpus,
                    free_memory_bytes,
                    free_disk_bytes,
                    running,
                    vetoed: fg["FarmVetoed"].as_bool() == Some(true),
                    can_claim,
                    cpu_millicores,
                    free_cpu_millicores,
                    governor,
                    data_tier: tier.map(String::from),
                    soak,
                    gpu_memory_bytes,
                    gpu_tflops: None,
                    free_gpu_memory_bytes,
                    budget_percent,
                    budget_reason,
                    mode_offer: None,
                    net_zone: None,
                    cas_peer_url: None,
                    cuda_probe_status: None,
                    oci_runner,
                    cached_oci_digests: vec![],
                    self_report: None,
                    utilization: None,
                    image: None,
                },
            };
            // A claim no farmd record may hold is dropped, not shown.
            if validate_worker(&rec).is_ok() {
                out.push(rec);
            }
        }
        Ok(WorkerView {
            workers: out,
            ambiguous_nodes,
            not_ready,
        })
    }

    /// What the ads actually show, per listed node: ready, not ready
    /// with reasons, ambiguous, or missing. Read-only, one
    /// `condor_status`, and the check a standing pool runs after any
    /// config change -- a static-slot pool or a shared port that
    /// never bound both look like a negotiator that simply won't
    /// match until somebody asks this.
    pub(crate) fn pool_check(&self) -> Result<Value, String> {
        let view = self.workers()?;
        let mut nodes = Vec::new();
        let mut ready = true;
        for name in &self.cfg.inventory {
            let (state, reasons) = if view.ambiguous_nodes.contains(name) {
                ("ambiguous", vec!["ads-do-not-agree".to_string()])
            } else if let Some((_, r)) = view.not_ready.iter().find(|(n, _)| n == name) {
                ("not-ready", r.clone())
            } else if view.workers.iter().any(|w| &w.id == name) {
                ("ready", vec![])
            } else {
                ("missing", vec!["no-startd-ad".to_string()])
            };
            ready &= state == "ready";
            let tier = view
                .workers
                .iter()
                .find(|w| &w.id == name)
                .and_then(|w| w.ad.data_tier.clone());
            nodes.push(json!({"node": name, "state": state, "reasons": reasons,
                              "data_tier": tier}));
        }
        Ok(json!({"ready": ready, "nodes": nodes}))
    }

    /// Health sections, read-only: records as last reconciled (no
    /// lock, no `condor_q`, no reconcile or promotion: the client
    /// verbs batch their query, health still won't mutate or spend
    /// its deadline on one), the CAS scan, then one
    /// `condor_status` given only the time remaining. The deadline
    /// is checked inside the record, storage, and ad loops, and
    /// records are capped in count and size. An absent state
    /// is named, never created. Only counts leave `Record`.
    pub(crate) fn health_snapshot(
        &self,
        deadline: Instant,
        now: u64,
        only: Option<&str>,
    ) -> Result<health::BackendSections, String> {
        let state = &self.cfg.state_dir;
        if !state.join("records").is_dir()
            || !state.join("cas/objects").is_dir()
            || !state.join("logs").is_dir()
        {
            return Err("state-absent: coordinator state is not there".into());
        }
        let records: Vec<Record> = self
            .records_within(Some(deadline), HEALTH_RECORD_CAP)?
            .into_iter()
            .filter(|r| r.job.submitter == self.cfg.submitter)
            .filter(|r| only.is_none_or(|w| r.job.attempts.iter().any(|a| a.worker == w)))
            .collect();
        // Spool excluded: quarantine in flight, not the store.
        let storage = health::storage_scan(
            "htcondor-cas",
            &state.join("cas/objects"),
            &state.join("logs"),
            None,
            "none",
            Some(deadline),
        )?;
        // Workers only: an ambiguous node drops out of the counts
        // without being named here. Naming it is a health-schema
        // change of its own; `queue` already carries the name.
        let mut workers = self.workers_within(Some(deadline))?.workers;
        // One worker's owner sees that worker, not the pool.
        workers.retain(|w| only.is_none_or(|id| w.id == id));
        health::check_deadline(Some(deadline), "rolling up")?;
        let rows: Vec<(&Job, &str)> = records
            .iter()
            .map(|r| (&r.job, r.job.state.as_str()))
            .collect();
        Ok(health::BackendSections {
            backend: health::Backend {
                kind: "htcondor".into(),
                reachable: true,
                // No daemon version or start time is read, and no
                // extra tool call is spent on a poll.
                version: None,
                wire: None,
                started_ms: None,
                uptime_ms: None,
                scope: Some("coordinator".into()),
                snapshot: Some("per-record-atomic".into()),
                jobs_freshness: Some("last-reconciled".into()),
            },
            jobs: health::jobs_rollup(
                &rows,
                now,
                None,
                None,
                Some(
                    records
                        .iter()
                        // A pending intent that hasn't started isn't an
                        // unconfirmed submission; a Started one is.
                        .filter(|r| {
                            !r.job.terminal()
                                && r.cluster.is_none()
                                && r.resubmit != Some(Resubmit::NotStarted)
                        })
                        .count() as u64,
                ),
            ),
            workers: health::workers_rollup(&workers, now, |w| {
                w.last_seen_ms <= now && now - w.last_seen_ms <= health::HTCONDOR_WORKER_STALE_MS
            }),
            storage,
            limits: Some(health::Limits {
                log_cap_bytes: Some(self.cfg.log_cap_bytes),
                artifact_cap_bytes: Some(self.cfg.upload_quota_bytes),
                upload_quota_files: Some(u64::from(self.cfg.upload_quota_files)),
                ..Default::default()
            }),
        })
    }

    pub(crate) fn submit_text(
        &self,
        job: &Job,
        input_bytes: u64,
        epoch: u64,
        allowance: u64,
        priority: Option<i32>,
        holds: &[GivebackHold],
    ) -> String {
        let (s, r) = (&job.spec, &job.spec.resources);
        // A pre-placement node carries only the three-part token, and
        // the reader accepts it as foreground, so a new foreground job
        // accepts either spelling. Background has no legacy spelling.
        let exact = profile_token(
            &s.profile,
            &s.class,
            if s.background() {
                "background"
            } else {
                "foreground"
            },
            &s.network,
        );
        let mut reqs = vec![if s.background() {
            format!("member(\"{exact}\", split(FarmProfiles ?: \"\", \",\"))")
        } else {
            format!(
                "(member(\"{exact}\", split(FarmProfiles ?: \"\", \",\")) || member(\"{}:{}:{}\", split(FarmProfiles ?: \"\", \",\")))",
                s.profile, s.class, s.network
            )
        }];
        // The static token says the node is configured for this
        // work; readiness says the store holds the digest right
        // now, and matching wants both. Undefined alone passes,
        // because a cron too old to publish readiness -- or a
        // hand-wired box with no cron -- shouldn't strand every
        // job on an upgrade; a cron this build wrote always emits
        // the attributes, so its missing, torn, or stale readiness
        // file arrives as no ready profile and fails closed here.
        // The elvis keeps `split` of the absent list from answering
        // `error` beside the clause that already settled it.
        //
        // The limit is stated plainly: `START` doesn't repeat
        // this, since the job ad carries no profile name for it to
        // judge, so an old job already in the queue, a hand-edited
        // ad, or a legacy cron's undefined attributes can still
        // match a cold node. The host launcher is the second gate:
        // it reads its latest per-profile verdict before custody,
        // reclaim, declaration, or a cgroup, and the wrapper's full
        // fresh preflight still has the last word. Neither gate
        // makes the retry attempt-free -- Condor counted the start
        // before either ran -- so what they save is the background
        // work and setup a doomed job would have displaced. Image
        // presence is liveness, not a boundary, and it can't move
        // work onto the wrong box.
        if s.profile != shared::GENERIC_OCI_PROFILE {
            reqs.push(format!(
                "(FarmReadyProfiles is undefined || (member(\"{}\", split(FarmReadyProfiles ?: \"\", \",\")) && (time() - FarmReadyObserved) >= -{} && (time() - FarmReadyObserved) <= {}))",
                s.profile,
                crate::pool::READINESS_FUTURE_SECS,
                crate::pool::READINESS_STALE_SECS
            ));
        }
        for l in &s.requirements {
            reqs.push(format!("member(\"{l}\", split(FarmLabels ?: \"\", \",\"))"));
        }
        // Never trust a node's cache advertisement to authorize private
        // images. Even an external-approved job needs the server's grant.
        let set: Vec<String> = self
            .cfg
            .inventory
            .iter()
            .filter(|node| {
                s.oci_image.as_deref().is_none_or(|image| {
                    crate::image_store::may_run(&self.cfg.state_dir, node, image)
                })
            })
            .map(|n| format!("\"{n}\""))
            .collect();
        if set.is_empty() {
            reqs.push("false".into());
        } else {
            reqs.push(format!("member(FarmNode, {{{}}})", set.join(", ")));
        }
        // The tier in Requirements, never in Rank, because a
        // preference can't enforce a boundary. The startd's START
        // refuses the same classification from its side, so a stale
        // ad or a hand-edited job can't talk its way onto the wrong
        // box; undecided never reaches here (submit refuses it).
        reqs.push(
            match s.classification.as_str() {
                "internal-only" => "FarmDataTier == \"internal\"",
                _ => "member(FarmDataTier, {\"internal\", \"approved-only\"})",
            }
            .into(),
        );
        // A static slot refuses while p-slot leftovers and dynamic
        // reuse both keep working.
        reqs.push("(PartitionableSlot =?= True || DynamicSlot =?= True)".into());
        // Giveback holds ride every submit of this job, expired ones
        // included: `time()` releases them in the negotiator, so
        // pruning by the coordinator's clock here would only make
        // the rendered job depend on when somebody polled. Claim
        // reuse and leftovers are the disposable proof's to record:
        // this puts the hold where a fresh negotiation judges it,
        // and doesn't claim the schedd re-judges it on reuse.
        reqs.extend(holds.iter().map(|h| h.requirement()));
        let disk_kb = if s.background() {
            1024
        } else if r.disk_bytes > 0 {
            r.disk_bytes.div_ceil(1024)
        } else {
            (self.cfg.upload_quota_bytes + self.cfg.log_cap_bytes + input_bytes + (64 << 20))
                .div_ceil(1024)
        };
        let default = match s.class.as_str() {
            "ci" => 20,
            "benchmark" => 10,
            "batch" => 0,
            _ => -10,
        };
        let priority = placement_priority(s.background(), priority.unwrap_or(default));
        // Soft OCI image-cache locality preference: prefer execute nodes whose
        // FarmCachedOciDigests already carries this job's digest-pinned image.
        // Strictly in `rank` (never `requirements`), so cold boxes still match.
        let rank_line = match s.oci_image.as_deref().and_then(oci_image_digest) {
            Some(digest) => format!(
                "rank = ifThenElse(member(\"{digest}\", split(FarmCachedOciDigests ?: \"\", \",\")), 1000, 0)\n"
            ),
            None => String::new(),
        };
        let mut extra_inputs = String::new();
        if input_bytes > 0 {
            extra_inputs.push_str(",farmd-input.bundle");
        }
        for i in 0..job.resolved_artifact_inputs.len() {
            extra_inputs.push_str(&format!(",farmd-art-{i}.bin"));
        }
        format!(
            "universe = vanilla\n\
             executable = farmd-placeholder\n\
             should_transfer_files = YES\n\
             when_to_transfer_output = ON_EXIT_OR_EVICT\n\
             transfer_input_files = farmd-job.json{extra_inputs}\n\
             transfer_output_files = farmd-result.json,farmd-upload.bin,farmd-job.log\n\
             +FailureFiles = \"farmd-result.json,farmd-job.log\"\n\
             output = condor.out\nerror = condor.err\nlog = condor.log\n\
             request_cpus = {}\nrequest_memory = {}\nrequest_disk = {disk_kb}\n\
             priority = {priority}\n\
             requirements = {}\n\
             {rank_line}\
             leave_in_queue = true\n\
             max_retries = {}\n\
             success_exit_code = 0\n\
             periodic_remove = (NumJobStarts > {})\n\
             job_machine_attrs = FarmNode\n\
             job_machine_attrs_history_length = 5\n\
             +FarmdJobId = \"{}\"\n+FarmdEpoch = {}\n\
             +FarmClass = \"{}\"\n+FarmPlacement = \"{}\"\n\
             +FarmCpuMillicores = {}\n+FarmMemoryBytes = {}\n+FarmDiskBytes = {}\n\
             +FarmClassification = \"{}\"\n{}\
             queue 1\n",
            // Partitionable slots are whole CPUs; the container still
            // gets the exact fractional quota from the record.
            if s.background() {
                1
            } else {
                r.millicores().div_ceil(1000).max(1)
            },
            // Background memory is decoupled like its CPUs and disk:
            // the slot figure is bookkeeping, and START judging the
            // exact FarmMemoryBytes against the fact's cap is the only
            // memory bound. Raw carving put a ceiling below the cap
            // itself on any node whose cap passed the slot.
            if s.background() {
                128
            } else {
                r.memory_bytes.div_ceil(1024 * 1024).max(64)
            },
            reqs.join(" && "),
            // The supported spelling, not a hand-written
            // on_exit_remove: the manual (26.1.0 automatic job
            // management; JDL max_retries) defines max_retries as
            // restarts after a non-success exit, but never states
            // whether NumJobStarts -- locally an ended-only count
            // -- has incremented when OnExitRemove evaluates, so
            // a >= bound would be a guessed off-by-one and an
            // ExitCode clause meets its undefined signal case.
            // Restarts are this epoch's allowance minus its first
            // start, never a fresh max_attempts: earlier epochs
            // consumed the rest, and a periodic-remove race can still
            // produce an extra start, but the wrapper runs nothing
            // past the allowance. periodic_remove and the wrapper stay
            // backstops, not the policy.
            allowance.saturating_sub(1),
            allowance,
            job.id,
            epoch,
            s.class,
            if s.background() {
                "background"
            } else {
                &s.placement
            },
            r.millicores(),
            r.memory_bytes,
            priced_disk(
                r.disk_bytes,
                self.cfg.upload_quota_bytes,
                self.cfg.log_cap_bytes
            ),
            s.classification,
            // Custody gets 180s in the launcher and the client
            // waits 240, so a 60s vacate would hard-kill slow
            // removals back into missing-result holds. 300s aligns
            // the clocks; the cost is primary latency when custody
            // is genuinely slow, over an envelope held either way.
            if s.background() || matches!(s.class.as_str(), "backfill" | "soak") {
                "job_max_vacate_time = 300\nmax_job_retirement_time = 0\n"
            } else {
                ""
            },
        )
    }
}

// JobPrio orders a submitter's eligible jobs. The separate startd placement
// and the host launcher's reclaim enforce priority across simultaneous matches
// and different submitters, where a numeric JobPrio alone cannot.
const BACKGROUND_MAX_PRIORITY: i32 = -1000;

fn placement_priority(background: bool, priority: i32) -> i32 {
    if background {
        priority.min(BACKGROUND_MAX_PRIORITY)
    } else {
        priority.max(BACKGROUND_MAX_PRIORITY + 1)
    }
}

/// Disk as admission prices it, in the job ad and the launcher
/// alike. The raw declaration is zero for a zero-disk job, so START
/// judging it would match work onto a custody-bound node.
pub(crate) fn priced_disk(disk: u64, upload: u64, log_cap: u64) -> u64 {
    disk.max(
        upload
            .saturating_add(log_cap.clamp(1, 64 << 20))
            .saturating_add(64 << 20),
    )
}

fn parse_profile_tokens(
    tokens: &str,
    deadline: Option<Instant>,
) -> Result<(Vec<ProfileAd>, bool), String> {
    let mut profiles: Vec<ProfileAd> = Vec::new();
    let mut profile_ambiguous = false;
    for tok in tokens.split(',').filter(|t| !t.is_empty()) {
        health::check_deadline(deadline, "parsing ads")?;
        if profiles.len() > 64 {
            break; // past a record's cap; validation drops it
        }
        let mut parts: Vec<&str> = tok.split(':').collect();
        if parts.len() == 3 {
            parts.insert(2, "foreground");
        }
        if !matches!(parts.len(), 3 | 4)
            || !safe_id(parts[0])
            || !CLASSES.contains(&parts[1])
            || !matches!(parts[2], "foreground" | "background")
            || !NETWORKS.contains(&parts[3])
        {
            continue;
        }
        // Grouped by name alone: two records with one name
        // used to vanish in validation, where a network
        // disagreement is ambiguity the operator should see,
        // the way a tier disagreement already reads.
        match profiles.iter_mut().find(|p| p.name == parts[0]) {
            Some(p) if p.network != parts[3] => profile_ambiguous = true,
            Some(p) => {
                if !p.classes.iter().any(|c| c == parts[1]) {
                    p.classes.push(parts[1].into());
                }
                if !p.placements.iter().any(|c| c == parts[2]) {
                    p.placements.push(parts[2].into());
                }
                let tok = format!("{}:{}", parts[1], parts[2]);
                if !p.tokens.contains(&tok) {
                    p.tokens.push(tok);
                }
            }
            None => profiles.push(ProfileAd {
                name: parts[0].into(),
                classes: vec![parts[1].into()],
                placements: vec![parts[2].into()],
                network: parts[3].into(),
                limits: executor::LIMITS_CGROUP.into(),
                tokens: vec![format!("{}:{}", parts[1], parts[2])],
                image_ready: true,
                manifest: None,
            }),
        }
    }
    Ok((profiles, profile_ambiguous))
}
fn profile_token(profile: &str, class: &str, placement: &str, network: &str) -> String {
    format!("{profile}:{class}:{placement}:{network}")
}

/// One manifest claim as the capacity cron spells it in
/// `FarmManifests`: `profile:hermetic:false:<fingerprint>:<image
/// digest>`, comma-joined with its neighbours and empty where no
/// profile resolves. Profile names are safe ids and the rest is a
/// fixed vocabulary or hex, so neither separator can appear inside
/// a token. The cron writes this and [`apply_manifest_claims`] is
/// its only reader, which is what keeps the encoding in one place.
pub(crate) fn manifest_token(profile: &str, m: &ManifestAd) -> String {
    format!(
        "{profile}:{}:{}:{}:{}",
        m.mode, m.leased, m.fingerprint, m.image_digest
    )
}

/// Fill `ProfileAd.manifest` from one foreground partitionable ad,
/// or fill nothing at all.
///
/// The set is judged whole, the way a governed band is. An absent
/// attribute is an old cron and an empty one is this cron saying no
/// profile resolves; both leave every profile bare. Anything else
/// has to be exactly what a current cron emits beside it -- a fresh
/// observation, a config digest spelled as one, at most one token
/// per advertised profile, and each token a whole hermetic claim
/// for a foreground-only profile that doesn't soak. A duplicate,
/// an unknown name, a partial token, or a leased or cached claim
/// isn't a set with one bad member, it's a set nobody produced, so
/// the honest profiles in it lose their claims too. Ordinary
/// capacity doesn't veto on any of this: the record stands, and
/// leased eligibility -- false everywhere today anyway -- is the
/// only thing that disappears.
///
/// The config digest alone can't bind a hot claim to the cold ad
/// it joins, since this parser has no config bytes to hash. The
/// cron therefore repeats the current static identity beside the
/// claims, and a claim joins only where every term still equals
/// the installed `FarmProfiles`, `FarmLabels`, `FarmDataTier`,
/// and `FarmGoverned`. A same-named profile whose network or
/// classes changed, an added profile, and a governor or label an
/// operator added after installing templates all read as drift:
/// the claims empty and ordinary capacity stands until the
/// templates are reinstalled, rather than a fresh fingerprint
/// describing a profile the static ad no longer does. Spelling
/// matters here, so a hand-wired static ad has to carry exactly
/// what `attrs` renders. The manifest stamp bounds the claim
/// itself even on a hand-wired backend with no
/// `capacity_staleness_secs`, where the record may stay claimable
/// on stale capacity.
fn apply_manifest_claims(profiles: &mut [ProfileAd], ad: &Value, now: u64) {
    let Some(tokens) = ad["FarmManifests"].as_str().filter(|t| !t.is_empty()) else {
        return;
    };
    if tokens.len() > MANIFEST_TOKENS_WORK_CAP
        || !ad_num(ad, "FarmManifestsObserved").is_some_and(|t| manifest_fresh(t, now))
        || !ad["FarmManifestsConfigDigest"]
            .as_str()
            .is_some_and(sha256_id)
        || ad["FarmManifestsProfiles"]
            .as_str()
            .is_none_or(|t| t.is_empty())
        || ad["FarmManifestsProfiles"] != ad["FarmProfiles"]
        || ad["FarmManifestsLabels"] != ad["FarmLabels"]
        || !ad["FarmLabels"].is_string()
        || ad["FarmManifestsDataTier"] != ad["FarmDataTier"]
        || !ad["FarmDataTier"]
            .as_str()
            .is_some_and(|t| DATA_TIERS.contains(&t))
        || ad["FarmManifestsGoverned"] != ad["FarmGoverned"]
        || !ad["FarmGoverned"].is_boolean()
    {
        return;
    }
    let mut claims: Vec<(String, ManifestAd)> = Vec::new();
    for tok in tokens.split(',') {
        let parts: Vec<&str> = tok.split(':').collect();
        let [name, mode, leased, fingerprint, image_digest] = parts[..] else {
            return;
        };
        let claim = ManifestAd {
            mode: mode.into(),
            leased: match leased {
                "true" => true,
                "false" => false,
                _ => return,
            },
            fingerprint: fingerprint.into(),
            image_digest: image_digest.into(),
        };
        if claims.len() >= MANIFEST_CLAIMS_WORK_CAP
            || claims.iter().any(|(n, _)| n == name)
            || !claim.valid()
            || !profiles.iter().any(|p| {
                p.name == name
                    && p.placements == ["foreground"]
                    && !p.classes.iter().any(|c| c == "soak")
            })
        {
            return;
        }
        claims.push((name.into(), claim));
    }
    for (name, claim) in claims {
        if let Some(p) = profiles.iter_mut().find(|p| p.name == name) {
            p.manifest = Some(claim);
        }
    }
}

/// The class and classification a slot type admits, shared by `attrs`
/// and the generated pool so a hand-wired box is bilateral too. The
/// pool adds its fresh-capacity terms on top; these alone are the
/// boundary, and a preference in `Rank` would not be.
pub(crate) fn start_clauses(slot: &str, tier: &str) -> String {
    let class = match slot {
        "backfill" => "(TARGET.FarmPlacement ?: \"foreground\") =?= \"foreground\" && TARGET.FarmClass =?= \"backfill\"",
        "background" => "TARGET.FarmPlacement =?= \"background\" && member(TARGET.FarmClass, {\"ci\", \"batch\", \"backfill\", \"soak\"})",
        _ => "(TARGET.FarmPlacement ?: \"foreground\") =?= \"foreground\" && member(TARGET.FarmClass, {\"ci\", \"benchmark\", \"batch\"})",
    };
    let classification = if tier == "internal" {
        "member(TARGET.FarmClassification, {\"internal-only\", \"external-approved\"})"
    } else {
        "TARGET.FarmClassification =?= \"external-approved\""
    };
    format!("{class} && {classification}")
}

/// Startd attributes and slot START clauses for one execute box,
/// from its own worker config. Print-only; the operator puts them
/// in the startd configuration, and the box is bilateral either way.
pub fn startd_attrs(worker_config: &Path, node: &str) -> Result<String, String> {
    if !safe_id(node) {
        return Err(format!("bad-id: node {node:?} must be a safe id"));
    }
    startd_attrs_from(&worker::load_config(worker_config)?, node)
}

/// Whether this process is the disposable governed proof. The
/// launcher sees this environment; the capacity cron inside the
/// startd container doesn't, which is why the publisher owns the
/// governor refusal and the cron never re-judges it.
pub(crate) fn disposable_governed_proof() -> bool {
    std::env::var("FARMD_GOVERNED_CONDOR_PROOF").as_deref() == Ok("disposable")
}

fn scheduler_tier_refusal(cfg: &worker::WorkerConfig) -> Option<String> {
    (!cfg
        .data_tier
        .as_deref()
        .is_some_and(|t| DATA_TIERS.contains(&t)))
    .then(|| {
        "data-tier-undeclared: an HTCondor execute box must declare data_tier \
         (internal|approved-only); a tierless box would advertise, match \
         nothing classified, and say so nowhere"
            .into()
    })
}

/// One profile's earliest unproven scheduler grant, with the
/// category order `attrs` reports across profiles. Delegation sits
/// before seccomp and system paths, because a valid delegated
/// profile always names those grants too and either speaking first
/// would make its own name unreachable.
fn scheduler_grant_refusal(name: &str, p: &worker::Profile) -> Option<(u8, String)> {
    let e = &p.executor;
    if !e.devices.is_empty() {
        // The untrusted tier refuses devices whole, by name:
        // silent omission would hide a device profile from the
        // operator. A mixed box keeps a separate config.
        Some((0, format!("device-scheduler-unproven: profile {name} grants a device; cooperation is assumed, but no device grant is proven there")))
    } else if e.identity.is_some() || e.build_mount {
        Some((1, format!("identity-scheduler-unproven: profile {name} names a subordinate identity or a writable /build; cooperation is assumed, but neither is proven in its wrapper")))
    } else if !e.empty_mounts.is_empty() {
        Some((2, format!("empty-mount-scheduler-unproven: profile {name} names an empty mount; cooperation is assumed, but an empty tmpfs isn't proven in its wrapper")))
    } else if e.delegated_cgroup {
        Some((3, format!("delegated-cgroup-scheduler-unproven: profile {name} names a delegated payload cgroup; cooperation is assumed, but this backend hasn't got the governed job root delegation needs, and nested cgroups aren't proven there")))
    } else if e.seccomp == "unconfined" {
        Some((4, format!("seccomp-scheduler-unproven: profile {name} names unconfined seccomp; cooperation is assumed, but dropping a syscall filter isn't proven there")))
    } else if e.unmask_proc {
        Some((5, format!("unmask-scheduler-unproven: profile {name} names unmasked /proc; cooperation is assumed, but unmasking /proc isn't proven there")))
    } else if e.systempaths_unconfined {
        Some((6, format!("systempaths-scheduler-unproven: profile {name} names unconfined system paths; cooperation is assumed, but that isn't proven there")))
    } else if e.wall_timeout_only() {
        Some((7, format!("limits-scheduler-unproven: profile {name} names wall-timeout-only; the scheduler's own cgroup is the bound this backend leans on, startd tokens carry no limits policy, and an uncapped wrapper isn't proven there")))
    } else {
        None
    }
}

fn scheduler_governor_refusal(
    cfg: &worker::WorkerConfig,
    governor_allowed: bool,
) -> Option<String> {
    (cfg.governor.is_some() && !governor_allowed).then(|| {
        "governor-scheduler-unproven: the landed governor admits for the reference worker; a governed box runs no HTCondor job, so it advertises none either".into()
    })
}

fn scheduler_cpuset_refusal(name: &str, p: &worker::Profile) -> Option<String> {
    p.cpuset.then(|| format!("cpuset-scheduler-unproven: profile {name} pins CPUs and no allocated set reaches the wrapper; advertising it would match jobs only to burn their attempts"))
}

fn scheduler_label_refusal(cfg: &worker::WorkerConfig) -> Option<String> {
    (cfg.labels.iter().any(|l| !lowercase_id(l)) || cfg.profiles.keys().any(|n| !lowercase_id(n)))
        .then(|| {
            format!(
                "backend-unsupported-label: {:?} (startd attributes carry safe ids only)",
                cfg.labels
            )
        })
}

/// Why HTCondor won't advertise this profile, in `attrs` order for
/// that profile: tier, its own grants, the governor, cpuset, then
/// the static spellings. The manifest publisher asks this on every
/// reload, since startup's `attrs` check says nothing about a
/// config an operator edited a minute later and the reference
/// producer happily fingerprints shapes this wrapper refuses. A
/// governor outside disposable proof reaches every profile, so it
/// empties the claim set while leaving each profile its own
/// earlier grant name where it has one. The cron passes
/// `governor_allowed`, because it can't see the proof environment
/// and re-judging the governor there would break the disposable
/// governed pool the publisher just allowed.
pub(crate) fn scheduler_manifest_refusal(
    cfg: &worker::WorkerConfig,
    name: &str,
    p: &worker::Profile,
    governor_allowed: bool,
) -> Option<String> {
    scheduler_tier_refusal(cfg)
        .or_else(|| scheduler_grant_refusal(name, p).map(|(_, why)| why))
        .or_else(|| scheduler_governor_refusal(cfg, governor_allowed))
        .or_else(|| scheduler_cpuset_refusal(name, p))
        .or_else(|| scheduler_label_refusal(cfg))
}

/// [`startd_attrs`] from a config already loaded, so the pool
/// templates judge a box by exactly the refusals its ads would meet.
pub(crate) fn startd_attrs_from(cfg: &worker::WorkerConfig, node: &str) -> Result<String, String> {
    if let Some(why) = scheduler_tier_refusal(cfg) {
        return Err(why);
    }
    let tier = cfg.data_tier.as_deref().unwrap();
    // Category first across profiles, then profile order, as the
    // separate scans this replaces reported it.
    let grant = cfg
        .profiles
        .iter()
        .enumerate()
        .filter_map(|(i, (name, p))| {
            scheduler_grant_refusal(name, p).map(|(rank, why)| (rank, i, why))
        })
        .min_by_key(|(rank, i, _)| (*rank, *i));
    if let Some((_, _, why)) = grant {
        return Err(why);
    }
    // After the profile refusals, as in the wrapper: an identity
    // requires a governor, so the governor speaking first would
    // report the wrong name for the shape actually configured.
    if let Some(why) = scheduler_governor_refusal(cfg, disposable_governed_proof()) {
        return Err(why);
    }
    if let Some(why) = cfg
        .profiles
        .iter()
        .find_map(|(name, p)| scheduler_cpuset_refusal(name, p))
    {
        return Err(why);
    }
    if let Some(why) = scheduler_label_refusal(cfg) {
        return Err(why);
    }
    // The pool's own START, capacity terms included, or a hand-wired
    // box is bilateral only about class and classification while a
    // vetoed, stale, or full one keeps matching. The operator still
    // owes the capacity cron that publishes those terms, since this
    // verb doesn't know where farmd lives on the box.
    Ok(format!(
        "{}# Publish the capacity terms with a 30s startd cron running:\n#   farmd htcondor capacity-ad --config WORKER.json   (drop the cron job name first)\nSLOT_TYPE_1_START = {}\nSLOT_TYPE_2_START = {}\n# STARTD_CRON_JOBLIST = FARMD_CAPACITY\n# STARTD_CRON_FARMD_CAPACITY_PERIOD = 30\n# STARTD_CRON_FARMD_CAPACITY_MODE = Periodic\n# STARTD_CRON_AUTOPUBLISH = If_Changed\n# STARTD_CRON_FARMD_CAPACITY_RECONFIG = False\n# STARTD_CRON_FARMD_CAPACITY_KILL = True\n",
        node_attrs(cfg, node, tier),
        crate::pool::start_expr("primary", tier, 120, cfg.governor.is_some()),
        crate::pool::start_expr("backfill", tier, 120, cfg.governor.is_some())
    ))
}

/// The static profile tokens exactly as [`node_attrs`] renders
/// them, legacy foreground spellings included. One renderer,
/// because the capacity cron repeats these beside its manifest
/// claims and the parser compares spellings, not meanings.
fn profile_tokens(cfg: &worker::WorkerConfig) -> String {
    let mut tokens: Vec<String> = cfg
        .profiles
        .iter()
        .flat_map(|(name, p)| {
            p.classes.iter().flat_map(move |c| {
                let mut v: Vec<_> = p
                    .placements
                    .iter()
                    .map(|pl| profile_token(name, c, pl, &p.network))
                    .collect();
                if p.placements.iter().any(|x| x == "foreground") {
                    v.push(format!("{name}:{c}:{}", p.network));
                }
                v
            })
        })
        .collect();
    if let Some(oci) = worker::effective_oci_runner(cfg) {
        let name = shared::GENERIC_OCI_PROFILE;
        for c in &oci.classes {
            for net in &oci.networks {
                for pl in &oci.placements {
                    tokens.push(profile_token(name, c, pl, net));
                }
                if oci.placements.iter().any(|x| x == "foreground") {
                    tokens.push(format!("{name}:{c}:{net}"));
                }
            }
        }
    }
    tokens.join(",")
}

/// Reconstruct [`OciRunnerAd`] from startd ClassAd attributes when the node
/// advertises `podman-oci` profile tokens.
fn parse_oci_runner_ad(fg: &Value, profiles: &[ProfileAd]) -> Option<OciRunnerAd> {
    let oci_profiles: Vec<&ProfileAd> = profiles
        .iter()
        .filter(|p| p.name == shared::GENERIC_OCI_PROFILE)
        .collect();
    if oci_profiles.is_empty() {
        return None;
    }
    let mut classes = std::collections::BTreeSet::new();
    let mut placements = std::collections::BTreeSet::new();
    let mut networks = std::collections::BTreeSet::new();
    for p in oci_profiles {
        for c in &p.classes {
            classes.insert(c.clone());
        }
        for pl in &p.placements {
            placements.insert(pl.clone());
        }
        networks.insert(p.network.clone());
    }
    let prefixes: Vec<String> = fg["FarmOciPrefixes"]
        .as_str()
        .unwrap_or("")
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect();
    let digests: Vec<String> = fg["FarmOciDigests"]
        .as_str()
        .unwrap_or("")
        .split(',')
        .map(str::trim)
        .filter(|d| sha256_id(d))
        .map(String::from)
        .collect();
    if prefixes.is_empty() && digests.is_empty() {
        return None;
    }
    Some(OciRunnerAd {
        runtime: shared::GENERIC_OCI_PROFILE.into(),
        classes: classes.into_iter().collect(),
        placements: placements.into_iter().collect(),
        networks: networks.into_iter().collect(),
        limits: "cgroup".into(),
        allowed_image_prefixes: prefixes,
        allowed_digests: digests,
        allow_gpu: fg["FarmOciAllowGpu"].as_bool() == Some(true),
    })
}

/// The installed-ad identity a manifest claim has to join: what
/// `attrs` renders, derived from the config the cron just read.
/// `None` where a term couldn't ride unquoted in a cron ad at all
/// -- an undeclared or unknown tier, a label or profile spelling
/// the scheduler refuses, or a token outside the ClassAd-safe
/// vocabulary a loaded config normally guarantees. Emitting such
/// a term raw would let a config edit write cron attributes, so
/// the claims simply don't travel.
pub(crate) struct ManifestStatic {
    pub(crate) profiles: String,
    pub(crate) labels: String,
    pub(crate) tier: String,
    pub(crate) governed: bool,
}

pub(crate) fn manifest_static(cfg: &worker::WorkerConfig) -> Option<ManifestStatic> {
    if scheduler_tier_refusal(cfg).is_some() || scheduler_label_refusal(cfg).is_some() {
        return None;
    }
    let out = ManifestStatic {
        profiles: profile_tokens(cfg),
        labels: cfg.labels.join(","),
        tier: cfg.data_tier.clone().unwrap(),
        governed: cfg.governor.is_some(),
    };
    let safe = |t: &str| {
        t.chars()
            .all(|c| c.is_ascii_alphanumeric() || ",:._-".contains(c))
    };
    (!out.profiles.is_empty() && safe(&out.profiles) && safe(&out.labels)).then_some(out)
}

/// Static node attributes without START. The pool check owns refusals;
/// rendering stays separate so governed template text can be tested
/// while governed execution remains refused.
pub(crate) fn node_attrs(cfg: &worker::WorkerConfig, node: &str, tier: &str) -> String {
    let oci_extra = if let Some(oci) = worker::effective_oci_runner(cfg) {
        format!(
            "FarmOciAllowGpu = {}\nFarmOciPrefixes = \"{}\"\nFarmOciDigests = \"{}\"\n",
            if oci.allow_gpu { "True" } else { "False" },
            oci.allowed_image_prefixes.join(","),
            oci.allowed_digests.join(","),
        )
    } else {
        String::new()
    };
    // Governed identity is static, never a cron attribute that can
    // vanish: a governed node whose fact doesn't resolve must read
    // not-ready, not as an ordinary ungoverned box.
    format!("FarmNode = \"{node}\"\nFarmDataTier = \"{tier}\"\nFarmProfiles = \"{}\"\nFarmLabels = \"{}\"\nFarmGoverned = {}\n{oci_extra}STARTD_ATTRS = FarmNode FarmDataTier FarmProfiles FarmLabels FarmGoverned FarmPlacement FarmOciAllowGpu FarmOciPrefixes FarmOciDigests FarmCachedOciDigests FarmManifests FarmManifestsObserved FarmManifestsConfigDigest FarmManifestsProfiles FarmManifestsLabels FarmManifestsDataTier FarmManifestsGoverned\n",
        profile_tokens(cfg), cfg.labels.join(","), if cfg.governor.is_some() { "True" } else { "False" })
}

pub(crate) fn read_cap(path: &Path, cap: u64) -> Option<Vec<u8>> {
    let f = std::fs::File::open(path).ok()?;
    let mut b = Vec::new();
    f.take(cap + 1).read_to_end(&mut b).ok()?;
    Some(b)
}

/// The live attempt for `generation`, closing any earlier live one as
/// a lost lease (an eviction, in HTCondor's vocabulary). Always
/// leaves the last attempt open: every caller is a schedd state that
/// needs one, so a record this returned from can never fail
/// validation for having none.
fn ensure_attempt(job: &mut Job, generation: u64, worker: &str, now: u64) {
    // Callers pass a global generation, already translated and
    // clamped against the epoch's allowance. Clamping again here
    // against max_attempts would fold a later epoch's starts back
    // onto the attempts they followed.
    // Attempts never go backwards: a lagging ad (output transfer
    // before the schedd counts the ended start) must not close the
    // live attempt it merely has not caught up with. A *closed* last
    // attempt at or past the requested generation was closed too
    // early -- the exiting-window phantom below, settled idle by the
    // old mapping and now really running -- so reopen it rather than
    // wedge every later save on a running job with no open attempt.
    // The ad's node wins when it names one: a phantom carries the
    // exiting box, the real start may be elsewhere.
    if let Some(a) = job.attempts.last_mut() {
        if a.generation >= generation {
            if a.outcome.is_some() {
                a.outcome = None;
                a.reason = None;
                // The closed phantom may carry the ended start's
                // timings or peaks. A live attempt records neither,
                // and keeping them wedges every later save.
                a.timings = None;
                a.peaks = None;
                a.started_ms = now;
            }
            if worker != "unknown-worker" {
                a.worker = worker.to_string();
            }
            return;
        }
        if a.outcome.is_none() {
            a.outcome = Some("lease_expired".into());
            a.reason = Some("attempt ended without a result; the job was rescheduled".into());
        }
    }
    job.attempts.push(Attempt {
        worker: worker.to_string(),
        generation,
        // HTCondor holds the claim; no farmd lease clock exists to
        // report, and inventing one would be a lie in the record.
        lease_expires_ms: 0,
        started_ms: now,
        outcome: None,
        reason: None,
        peaks: None,
        timings: None,
    });
}

/// An ended count is authoritative: no generation past it has ended,
/// whatever a running poll guessed. A start's exit is visible for
/// ~2 s as running with the count already incremented and ExitCode
/// set (26.1.0, status 2 / starts 1 / ExitCode 75) -- the same ad a
/// live second start presents, stale ExitCode included, so the
/// running mapping cannot tell them apart and may open a phantom
/// generation for the exiting box. The first ended-state poll
/// (idle, held, removed, completed) settles it here: drop attempts
/// past the count, renumbering the earliest phantom onto the ended
/// generation when nothing records it yet, so its box is kept and
/// the next real start opens cleanly. Ordinary polling hits that
/// window routinely; without this it wedged the record permanently.
fn rollback_past_ended(job: &mut Job, ended: u64, base: u64) {
    // A count that hasn't moved past the base says nothing about this
    // epoch, which keeps an idle poll at zero starts closing the open
    // attempt instead of draining it.
    if ended <= base {
        return;
    }
    let Some(at) = job.attempts.iter().position(|a| a.generation > ended) else {
        return;
    };
    let mut phantom = job.attempts.drain(at..).next().unwrap();
    if job.attempts.last().is_none_or(|a| a.generation < ended) {
        phantom.generation = ended;
        job.attempts.push(phantom);
    }
}

/// A removal can land before the schedd counts the start, so a
/// zero count doesn't prove nothing ran. An open attempt makes it
/// aborted; no attempt is a plain cancel.
fn cancelled_before_claim(job: &mut Job) {
    if job.attempts.iter().any(|a| a.outcome.is_none()) {
        job.state = "aborted".into();
        close_attempt(job, "aborted", "removed before a result");
        job.result_reason = Some("cancelled or removed before a result arrived".into());
    } else {
        job.state = "cancelled".into();
        job.result_reason = Some("cancelled before claim".into());
    }
}

fn close_attempt(job: &mut Job, outcome: &str, reason: &str) {
    if let Some(a) = job.attempts.last_mut() {
        if a.outcome.is_none() {
            a.outcome = Some(outcome.to_string());
            a.reason = Some(truncate_str(reason, 4000));
        }
    }
}

/// One batched `condor_q` answer, fetched before the transaction lock
/// and judged under it (#3138 htcondor-submit-adoption). `queried`
/// holds a fingerprint of every record the constraint named, because
/// an absent ad only means "gone" for a job somebody actually asked
/// about, and a present one only describes the record as it stood
/// when the query went out.
#[derive(Default)]
struct ScheddAds {
    queried: HashMap<String, String>,
    ads: Vec<Value>,
    /// Ad indexes by FarmdJobId and by cluster.proc, built once, so
    /// judging a queue isn't a scan of every ad per record.
    by_id: HashMap<String, Vec<usize>>,
    by_cluster: HashMap<(u64, u64), Vec<usize>>,
}

/// What the fetched ads say about one record, once the record under
/// the lock has been compared with the one that was queried.
enum ScheddJob {
    /// The record appeared or changed while the query was in flight,
    /// so this read has no ad it may apply. Never terminalised.
    NotQueried,
    /// No schedd job carries this unconfirmed record's FarmdJobId.
    Unconfirmed,
    /// The recorded schedd job is gone and nothing else claims the id.
    Gone,
    /// The one ad to reconcile, with the mapping to persist first
    /// when the record was unconfirmed and this ad adopted it.
    Ad {
        ad: Value,
        adopt: Option<(u64, u64)>,
    },
}

/// An explanation, and whether an ad was actually reconciled to get
/// it. Reads may return a fresher unreconciled record; cancel won't
/// act on one.
struct Reconciled {
    explain: String,
    reconciled: bool,
}

fn record_fingerprint(rec: &Record) -> String {
    sha256_hex(serde_json::to_string(rec).unwrap().as_bytes())
}

impl ScheddAds {
    fn new(queried: HashMap<String, String>, ads: Vec<Value>) -> Self {
        let (mut by_id, mut by_cluster) = (HashMap::new(), HashMap::new());
        for (i, ad) in ads.iter().enumerate() {
            if let Some(id) = ad["FarmdJobId"].as_str() {
                by_id.entry(id.to_string()).or_insert_with(Vec::new).push(i);
            }
            if let (Some(c), Some(p)) = (ad["ClusterId"].as_u64(), ad["ProcId"].as_u64()) {
                by_cluster.entry((c, p)).or_insert_with(Vec::new).push(i);
            }
        }
        Self {
            queried,
            ads,
            by_id,
            by_cluster,
        }
    }
    fn classify(&self, rec: &Record) -> Result<ScheddJob, String> {
        if self.queried.get(&rec.job.id) != Some(&record_fingerprint(rec)) {
            return Ok(ScheddJob::NotQueried);
        }
        let pick = |at: Option<&Vec<usize>>| -> Vec<&Value> {
            at.map(|v| v.iter().map(|i| &self.ads[*i]).collect())
                .unwrap_or_default()
        };
        let mine: Vec<_> = pick(self.by_id.get(&rec.job.id))
            .into_iter()
            .filter(|a| a["FarmdEpoch"].as_u64().unwrap_or(0) == rec.epoch)
            .collect();
        if mine.len() > 1 {
            // Both jobs write one spool, whichever one the record
            // names, so there's no honest winner to pick here.
            return Err(format!(
                "scheduler-ambiguous-submission: {} schedd jobs carry FarmdJobId {}; farmd won't pick a winner, so remove or reconcile the extras on the schedd and read the job again",
                mine.len(),
                rec.job.id
            ));
        }
        let Some(cluster) = rec.cluster else {
            let Some(ad) = mine.first() else {
                return Ok(ScheddJob::Unconfirmed);
            };
            let (Some(c), Some(p)) = (
                ad["ClusterId"].as_u64().filter(|c| *c > 0),
                ad["ProcId"].as_u64(),
            ) else {
                return Err(format!(
                    "scheduler-protocol: schedd ad for {} has no usable ClusterId/ProcId ({:?}/{:?})",
                    rec.job.id, ad["ClusterId"], ad["ProcId"]
                ));
            };
            return Ok(ScheddJob::Ad {
                ad: (*ad).clone(),
                adopt: Some((c, p)),
            });
        };
        let at = pick(self.by_cluster.get(&(cluster, rec.proc_id)));
        match at.as_slice() {
            // The epoch too, not just the id: a retained cluster from
            // an earlier epoch sitting at the recorded address isn't
            // this record's job, and reconciling it quietly would
            // judge the new epoch by the old one's starts.
            [ad] if ad["FarmdJobId"].as_str() == Some(rec.job.id.as_str())
                && ad["FarmdEpoch"].as_u64().unwrap_or(0) == rec.epoch =>
            {
                Ok(ScheddJob::Ad {
                    ad: (*ad).clone(),
                    adopt: None,
                })
            }
            [ad] => Err(format!(
                "scheduler-protocol: schedd ad for {} names {:?} epoch {:?}, record epoch {}",
                rec.job.id, ad["FarmdJobId"], ad["FarmdEpoch"], rec.epoch
            )),
            [] if mine.is_empty() => Ok(ScheddJob::Gone),
            [] => Err(format!(
                "scheduler-ambiguous-submission: the recorded schedd job for {} is gone, but another job carries FarmdJobId {}; farmd won't terminalise the record or adopt the stranger, so reconcile the schedd and read the job again",
                rec.job.id, rec.job.id
            )),
            _ => Err(format!(
                "scheduler-protocol: {} schedd ads sit at the recorded cluster.proc for {}",
                at.len(),
                rec.job.id
            )),
        }
    }
}

impl HtCondorScheduler {
    /// Every needed ad in one `condor_q`, before the caller takes the
    /// lock. A serial query per job under the lock could spend the
    /// command timeout on each one, so concurrent verbs timed out on
    /// the lock exactly when an operator wanted them. The constraint
    /// names the FarmdJobIds, which is what makes adoption possible,
    /// and ORs in each recorded cluster.proc besides: by id alone an
    /// ad that names somebody else would simply look gone, and the
    /// `scheduler-protocol` refusal would be lost. Job ids are safe
    /// ids, so nothing here can break out of the expression.
    ///
    /// A failed batch fails the whole verb by the tool's own name.
    /// Falling back to serial queries would put the lock hold back,
    /// mask a schedd that won't answer, and could reconcile half a
    /// queue before giving up; this way a failed fetch has mutated
    /// nothing. The price is one ceiling the serial shape hadn't got:
    /// a queue large enough to overflow the tool's argv or its capped
    /// output refuses by name instead of grinding through, and no
    /// pagination is built yet. Nothing needed means no call at all,
    /// so terminal records still read with the schedd down.
    fn fetch_ads(&self, records: &[&Record]) -> Result<ScheddAds, String> {
        if records.is_empty() {
            return Ok(ScheddAds::default());
        }
        let ids: Vec<String> = records
            .iter()
            .map(|r| format!("\"{}\"", r.job.id))
            .collect();
        let mut constraint = format!("member(FarmdJobId, {{{}}})", ids.join(", "));
        for rec in records {
            if let Some(cluster) = rec.cluster {
                constraint.push_str(&format!(
                    " || (ClusterId == {cluster} && ProcId == {})",
                    rec.proc_id
                ));
            }
        }
        let mut args = self.schedd_args();
        args.extend([
            "-constraint".into(),
            constraint,
            "-json".into(),
            "-attributes".into(),
            "ClusterId,ProcId,JobStatus,NumJobStarts,HoldReason,HoldReasonCode,HoldReasonSubCode,JobPrio,ExitCode,RemoteHost,LastRemoteHost,MachineAttrFarmNode0,FarmdJobId,FarmdEpoch".into(),
        ]);
        Ok(ScheddAds::new(
            records
                .iter()
                .map(|r| (r.job.id.clone(), record_fingerprint(r)))
                .collect(),
            self.tool_json("condor_q", &args)?,
        ))
    }
    /// The ads one named job needs, or none when the snapshot says the
    /// schedd can't help: absent, another submitter's, or terminal.
    /// The caller re-finds the record under the lock either way, so a
    /// job that appears in the window lands as unqueried, not gone.
    fn fetch_job(&self, job_id: &str) -> Result<ScheddAds, String> {
        let snapshot = self.records()?;
        let needed: Vec<&Record> = snapshot
            .iter()
            .filter(|r| {
                r.job.id == job_id && r.job.submitter == self.cfg.submitter && !r.job.terminal()
            })
            .collect();
        self.fetch_ads(&needed)
    }

    /// Verify and promote the one upload, or refuse it whole. The
    /// ledger tombstone and upload record persist before any CAS byte.
    fn promote_upload(
        &self,
        rec: &mut Record,
        intent: OneUploadIntent,
        worker: &str,
    ) -> Result<Vec<Artifact>, String> {
        // The fence is the coordinator's own record, never the
        // worker's claim, as quarantine.rs instructs: reconcile
        // established this generation from the schedd's count before
        // finish ran. Building it from intent.generation, and then
        // reporting that same value as current, compared the claim
        // with itself and would have spent generation 99. The check
        // sits up here besides because a restored verified upload
        // never reaches receive(), so its persisted state alone
        // would otherwise promote it.
        let current_generation = rec
            .job
            .attempts
            .last()
            .map(|a| a.generation)
            .ok_or("upload-not-fenced: the record holds no attempt to fence against")?;
        if intent.generation != current_generation {
            return Err(format!(
                "stale-generation: upload for generation {}, current {current_generation}",
                intent.generation
            ));
        }
        let spool_bundle = self.spool(&rec.job.id).join("farmd-upload.bin");
        let len = std::fs::metadata(&spool_bundle)
            .map(|m| m.len())
            .unwrap_or(0);
        if len > self.cfg.upload_quota_bytes {
            return Err(format!(
                "upload-over-quota: bundle {len} bytes, quota {} bytes",
                self.cfg.upload_quota_bytes
            ));
        }
        let bundle = read_cap(&spool_bundle, self.cfg.upload_quota_bytes)
            .ok_or("quarantine-bundle-missing: declared upload never arrived")?;
        let decls: Vec<OutputDecl> = rec
            .job
            .spec
            .outputs
            .iter()
            .map(|p| OutputDecl {
                path: p.clone(),
                required: false,
                large: false,
                max_bytes: Some(self.cfg.upload_quota_bytes),
            })
            .collect();
        let ledger_path = self.cfg.state_dir.join("upload-ledger.json");
        let mut ledger = match std::fs::read_to_string(&ledger_path) {
            Ok(t) => UploadLedger::restore(
                serde_json::from_str(&t).map_err(|e| format!("corrupt-record: ledger: {e}"))?,
            )?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => UploadLedger::new(),
            // Any other read failure must not reset the tombstones:
            // a fresh ledger would honour a replay.
            Err(e) => return Err(format!("corrupt-record: ledger: {e}")),
        };
        let now = now_ms();
        // A crash after the tombstone (or the verified record) but
        // before the terminal save restores that upload, never
        // re-issues it: the ledger would rightly refuse a second
        // capability and the verified bytes would be lost. Restored
        // intent must be the one now presented, exactly.
        let mut upload = match rec.upload.clone() {
            Some(record) => {
                let up = ledger.restore_upload(record, &decls)?;
                if up.capability().intent() != &intent {
                    return Err(
                        "one-upload: persisted upload differs from the presented intent".into(),
                    );
                }
                up
            }
            None => {
                let attempt =
                    FencedAttempt::new(Trust::Untrusted, &rec.job.id, current_generation, worker)?;
                ledger.issue(
                    &attempt,
                    &decls,
                    intent.clone(),
                    UploadQuota {
                        max_bytes: self.cfg.upload_quota_bytes,
                        max_files: self.cfg.upload_quota_files,
                    },
                    // The bytes streamed through the schedd into
                    // quarantine; this deadline bounds verification,
                    // stated in the guide.
                    CapabilityRoute::CoordinatorStream {
                        expires_ms: now + 3_600_000,
                    },
                    now,
                )?
            }
        };
        atomic_write(
            &ledger_path,
            serde_json::to_string_pretty(&ledger.snapshot())
                .unwrap()
                .as_bytes(),
        )?;
        rec.upload = Some(upload.record());
        self.save(rec)?;
        // What the coordinator itself observed: slices defined by the
        // declaration, each rehashed. A bundle of any other size
        // observes no files and rejects whole.
        let mut observed = Vec::new();
        let mut at = 1usize;
        if bundle.first() == Some(&b'F')
            && intent.files.iter().map(|f| f.bytes).sum::<u64>() + 1 == bundle.len() as u64
        {
            for f in &intent.files {
                let slice = &bundle[at..at + f.bytes as usize];
                observed.push(UploadFile {
                    path: f.path.clone(),
                    sha256: sha256_hex(slice),
                    bytes: f.bytes,
                    executable: f.executable,
                });
                at += f.bytes as usize;
            }
        }
        if upload.state() == "issued" {
            let received = upload.receive(QuarantineArrival {
                current_generation,
                // The bundle was already in the spool when the
                // capability was minted, so a restored upload is
                // not made late by the restart that verifies it.
                arrived_ms: upload.capability().issued_ms(),
                bundle_sha256: sha256_hex(&bundle),
                bundle_bytes: bundle.len() as u64,
                files: observed,
            });
            rec.upload = Some(upload.record());
            self.save(rec)?;
            received?;
        } else if matches!(upload.state(), "verified" | "promoted") {
            // Recovery re-verifies the spool bytes whole before any
            // CAS write is repeated (content hashes make it safe).
            if sha256_hex(&bundle) != intent.bundle_sha256
                || bundle.len() as u64 != intent.bundle_bytes
                || observed != intent.files
            {
                return Err("quarantine-bundle-mismatch: bundle changed under promotion".into());
            }
        } else {
            return Err(format!(
                "not-verified: persisted upload is {}, only a verified upload promotes",
                upload.state()
            ));
        }
        if upload.state() == "verified" {
            upload.promote()?;
        }
        let (mut artifacts, mut at) = (Vec::new(), 1usize);
        for f in &intent.files {
            let slice = &bundle[at..at + f.bytes as usize];
            atomic_write(
                &self.cfg.state_dir.join("cas/objects").join(&f.sha256),
                slice,
            )?;
            artifacts.push(Artifact {
                path: f.path.clone(),
                sha256: f.sha256.clone(),
                bytes: f.bytes,
            });
            at += f.bytes as usize;
        }
        atomic_write(
            &self
                .cfg
                .state_dir
                .join("cas/manifests")
                .join(format!("{}-g{}.json", rec.job.id, intent.generation)),
            serde_json::to_string_pretty(&intent).unwrap().as_bytes(),
        )?;
        rec.upload = Some(upload.record());
        Ok(artifacts)
    }

    /// The untrusted spool result, checked against the record.
    fn spool_result(&self, rec: &Record) -> Option<WrapperResult> {
        read_cap(
            &self.spool(&rec.job.id).join("farmd-result.json"),
            256 * 1024,
        )
        .filter(|b| b.len() <= 256 * 1024)
        .and_then(|b| serde_json::from_slice(&b).ok())
        .filter(|r: &WrapperResult| {
            r.schema == RESULT_SCHEMA
                && r.job_id == rec.job.id
                && safe_id(&r.worker)
                && matches!(
                    r.outcome.as_str(),
                    "succeeded" | "failed" | "could_not_run" | "aborted"
                )
                && r.exit_code.is_none_or(|c| (-256..=256).contains(&c))
                && r.missing_outputs
                    .iter()
                    .all(|o| rec.job.spec.outputs.contains(o))
                && unique(&r.missing_outputs)
        })
        .map(|mut r| {
            // The wrapper counts local starts; 0 is unknown and
            // stays 0, and the rest translate unclamped, so an extra
            // start still reads as exhaustion instead of folding onto
            // the last allowed attempt. The upload intent moves with
            // the result, which is what keeps the fence in
            // promote_upload comparing the same generation.
            let global = |local: u64| {
                if local == 0 {
                    0
                } else {
                    rec.epoch_generation_base.saturating_add(local)
                }
            };
            r.generation = global(r.generation);
            if let Some(u) = &mut r.upload {
                u.generation = global(u.generation);
            }
            // A giveback ran nothing, so the shapes that say
            // otherwise aren't givebacks: a job that ran or aborted,
            // an exit code, an upload, or a claim spelled unlike a
            // claim drops the typed field and keeps the ordinary
            // result, which spends its attempt the ordinary way.
            // Dropping the whole result instead would turn a real
            // refusal into a missing one and lose its reason.
            if r.outcome != "could_not_run"
                || r.exit_code.is_some()
                || r.upload.is_some()
                || r.giveback.as_ref().is_some_and(|g| !g.valid())
            {
                r.giveback = None;
            }
            r
        })
    }

    /// Keep the wrapper's timings on the attempt they measured, once
    /// that attempt is closed. An untrusted box can lie inside the
    /// bounds, so the bounds are the whole check and absurd numbers
    /// drop: timings are accounting, and refusing a verified result
    /// over them would lose real work to a bad clock. Phases the
    /// outcome can't carry drop the same way, which is what keeps a
    /// could-not-run from claiming a payload ran.
    fn keep_timings(job: &mut Job, timings: Option<AttemptTimings>, outcome: &str) {
        if let (Some(t), Some(a)) = (timings, job.attempts.last_mut()) {
            if t.valid_for(Some(outcome)) {
                a.timings = Some(t);
            }
        }
    }

    /// Close the open attempt from a transferred `could_not_run`
    /// result for exactly its generation -- outcome, reason, and
    /// setup timings, never its upload (#3068 htcondor-setup-retry).
    /// Declared outputs don't ride a requeued exit, so the submit
    /// file names the result and log as +FailureFiles; a drill saw
    /// each watched generation arrive. No such result (eviction, dead
    /// wrapper, unknown starts generation 0, a result for
    /// another start) leaves the attempt for `lease_expired`.
    /// Only `could_not_run` ingests: a ran job exits 0 and
    /// completes, so any other spool outcome on a non-terminal
    /// poll is not this start's to claim.
    fn ingest_ended(&self, rec: &mut Record) -> bool {
        let Some(a) = rec.job.attempts.last() else {
            return false;
        };
        if a.outcome.is_some() {
            return false;
        }
        let generation = a.generation;
        let Some(r) = self
            .spool_result(rec)
            .filter(|r| r.outcome == "could_not_run" && r.generation == generation)
        else {
            return false;
        };
        close_attempt(
            &mut rec.job,
            "could_not_run",
            &truncate_str(&clean_text(&r.reason), 4000),
        );
        Self::keep_timings(&mut rec.job, r.timings, "could_not_run");
        true
    }

    /// A completed schedd job becomes a farmd terminal record, from
    /// the wrapper result in quarantine plus the ad. No result is
    /// could-not-run by name (wrapper absent or dead), never success.
    /// Returns whether the job needs resubmitting, rather than leaving
    /// reconcile to infer it from `queued` and a nonzero eviction
    /// count; the eviction ceiling lives here too, since this is where
    /// the outcome gets closed.
    fn finish(&self, rec: &mut Record, ad: &Value, worker: &str) -> bool {
        let now = now_ms();
        let starts = ad_u64(ad, &["NumJobStarts"]).max(1);
        let (allowance, base) = (epoch_allowance(rec), rec.epoch_generation_base);
        let (ended, current) = (ended_generation(rec, starts), ad_generation(rec, starts));
        rollback_past_ended(&mut rec.job, ended, base);
        ensure_attempt(&mut rec.job, current, worker, now);
        rec.job.state = "running".into();
        let spool = self.spool(&rec.job.id);
        let log =
            read_cap(&spool.join("farmd-job.log"), self.cfg.log_cap_bytes).unwrap_or_default();
        let log_truncated_file = log.len() as u64 > self.cfg.log_cap_bytes;
        let log = &log[..log.len().min(self.cfg.log_cap_bytes as usize)];
        let _ = atomic_write(
            &self
                .cfg
                .state_dir
                .join("logs")
                .join(format!("{}.log", rec.job.id)),
            log,
        );
        rec.job.log_bytes = log.len() as u64;
        let result = self.spool_result(rec);
        let Some(r) = result else {
            let reason = format!(
                "wrapper-result-missing: no valid farmd result arrived (exit {:?}); is USER_JOB_WRAPPER the farmd wrapper on the execute box?",
                ad["ExitCode"]
            );
            rec.job.log_truncated = log_truncated_file;
            rec.job.state = "could_not_run".into();
            rec.job.result_reason = Some(reason.clone());
            rec.job.missing_outputs = rec.job.spec.outputs.clone();
            close_attempt(&mut rec.job, "could_not_run", &reason);
            rec.job.updated_ms = now;
            return false;
        };
        // Generation is the schedd's count, not the wrapper's claim.
        let generation = rec.job.attempts.last().map(|a| a.generation).unwrap_or(1);
        let worker = if worker == "unknown-worker"
            && r.generation >= generation
            && self.cfg.inventory.contains(&r.worker)
        {
            // No machine attribute in the ad: the wrapper's node is a
            // claim, accepted only inside the inventory.
            if let Some(a) = rec.job.attempts.last_mut() {
                a.worker = r.worker.clone();
            }
            r.worker.clone()
        } else {
            worker.to_string()
        };
        let worker = &worker;
        rec.job.log_truncated = log_truncated_file || r.log_truncated;
        let (mut outcome, mut reason) = (
            r.outcome.clone(),
            truncate_str(&clean_text(&r.reason), 4000),
        );
        let mut missing = r.missing_outputs.clone();
        let mut exit_code = r.exit_code;
        // Only this start's own timings: an extra start ran nothing,
        // and a spool result for another generation measured that
        // attempt, not this one.
        let timings = if starts <= allowance && r.generation == generation {
            r.timings.clone()
        } else {
            None
        };
        if starts > allowance {
            // periodic_remove only evaluates periodically, so the
            // wrapper is the bound (it runs nothing past the epoch's
            // allowance); no upload from an extra start is honoured
            // either.
            reason = format!(
                "attempts-exhausted: {starts} starts in this epoch, allowance {allowance} of max_attempts {}",
                rec.job.spec.max_attempts
            );
            outcome = "could_not_run".into();
            missing = rec.job.spec.outputs.clone();
        } else if r.generation == 0 {
            // Wrapper could not prove its start count and ran nothing.
            outcome = "could_not_run".into();
            missing = rec.job.spec.outputs.clone();
        } else if r.generation < generation {
            // A retry left an earlier result in the spool and this
            // start produced none (#3068 htcondor-setup-retry):
            // missing for this start, never a false failed, and
            // neither its upload, exit code, nor log is current.
            reason = format!(
                "wrapper-result-missing: spool result is for generation {}, current {generation}; no valid farmd result arrived for this start (exit {:?})",
                r.generation, ad["ExitCode"]
            );
            outcome = "could_not_run".into();
            missing = rec.job.spec.outputs.clone();
            exit_code = None;
            rec.job.log_truncated = false;
            rec.job.log_bytes = 0;
            let _ = atomic_write(
                &self
                    .cfg
                    .state_dir
                    .join("logs")
                    .join(format!("{}.log", rec.job.id)),
                b"",
            );
        } else if r.generation != generation {
            reason = format!(
                "{reason}; stale-generation: result for generation {}, current {generation}",
                r.generation
            );
            outcome = "failed".into();
            missing = rec.job.spec.outputs.clone();
        } else if let Some(intent) = r.upload.filter(|_| outcome != "could_not_run") {
            match self.promote_upload(rec, intent, worker) {
                Ok(artifacts) => {
                    missing.retain(|m| !artifacts.iter().any(|a| &a.path == m));
                    rec.job.artifacts = artifacts;
                }
                Err(e) => {
                    reason = format!("{reason}; {e}");
                    if outcome == "succeeded" {
                        outcome = "failed".into();
                    }
                    missing = rec.job.spec.outputs.clone();
                }
            }
        }
        if outcome == "aborted" && !rec.job.cancel_requested {
            // An abort nobody asked for is a failure, not a cancel.
            outcome = "failed".into();
        }
        // A reclaim counts only as this start's own could-not-run,
        // within the allowance: a stale or extra start carrying the
        // same text is missing or exhausted above, never an eviction
        // somebody else's generation earned.
        let reclaim = outcome == "could_not_run"
            && r.generation == generation
            && starts <= allowance
            && reason.starts_with("background-reclaim:")
            && rec.job.spec.background()
            && !rec.job.cancel_requested
            && !reason.contains("custody-unproven");
        // A giveback is judged by its typed field alone, on the same
        // fences: this start's own could-not-run, within the
        // allowance, nobody cancelling it, no custody in doubt.
        // Manifest claims are a foreground promise -- a background
        // ad lends nothing -- so background work can't take one,
        // which is also what keeps this from ever competing with
        // the reclaim above. The node has to be in the inventory,
        // because a hold on `unknown-worker` would hold nothing and
        // the resubmission could rematch the same stale ad hot.
        // Custody the launcher knows about never gets this far in
        // typed form at all, since it rewrites an attempt-free
        // result from the state it owns (`custody_refusal`); the
        // text fence beside it covers custody only the wrapper
        // reported, which is the one direction result text may
        // decide -- it can refuse a giveback, never earn one.
        // Only a completed cluster reaches here, and the wrapper
        // exits 0 for a giveback exactly so it does; one seen on a
        // requeued poll instead closes as an ordinary could-not-run
        // in `ingest_ended`, which spends the attempt rather than
        // resubmitting beside a cluster the schedd still owns.
        // The record's own pin is a fence too, and it's what keeps
        // this dark: submit writes no pin, so a typed field beside
        // an unpinned job -- an edited envelope, a box inventing
        // one -- spends its attempt like any other refusal, as
        // does a mismatch whose observed claim is the pinned one.
        let giveback = if outcome == "could_not_run"
            && r.generation == generation
            && starts <= allowance
            && !rec.job.spec.background()
            && !rec.job.cancel_requested
            && self.cfg.inventory.contains(worker)
            && !reason.contains("custody-unproven")
        {
            r.giveback.clone().filter(|g| {
                rec.expected_manifest_claim
                    .as_ref()
                    .is_some_and(|expected| g.observed.as_ref() != Some(expected))
            })
        } else {
            None
        };
        let mut resubmit = false;
        if reclaim {
            rec.job.evictions = rec.job.evictions.saturating_add(1);
            if rec.job.evictions < MAX_EVICTIONS {
                outcome = "evicted".into();
                resubmit = true;
            } else {
                // The shared validator won't accept an evicted attempt
                // under a terminal state, and the attempt the reclaim
                // hit always had allowance left, so counting it as
                // could-not-run can't pass max_attempts.
                reason = format!(
                    "evictions-exhausted: {} evicted starts, ceiling {MAX_EVICTIONS}; {}",
                    rec.job.evictions,
                    truncate_str(&reason, 3500)
                );
                missing = rec.job.spec.outputs.clone();
                exit_code = None;
            }
        }
        if let Some(g) = giveback {
            rec.job.givebacks = rec.job.givebacks.saturating_add(1);
            // The hold is recorded even on the start that exhausts
            // the ceiling: the holds account for the total node by
            // node, and validation leans on that.
            let count = rec
                .giveback_holds
                .iter()
                .find(|h| h.node == *worker && h.giveback.kind == g.kind)
                .map_or(1, |h| h.count.saturating_add(1));
            let hold = GivebackHold::new(worker, g.clone(), count, now / 1000);
            let until = hold.until_secs;
            match rec
                .giveback_holds
                .iter_mut()
                .find(|h| h.node == *worker && h.giveback.kind == g.kind)
            {
                Some(h) => *h = hold,
                None => rec.giveback_holds.push(hold),
            }
            // The coordinator names what it judged, beside the
            // wrapper's own sentence: the typed kind, the claim the
            // box did derive, and how long the node is held.
            reason = format!(
                "{}; giveback {} observed {} from {worker}, held until {until} or a newer manifest publication",
                truncate_str(&reason, 3400),
                g.name(),
                g.observed
                    .as_ref()
                    .map(|m| m.fingerprint.as_str())
                    .unwrap_or("none")
            );
            if rec.job.givebacks < MAX_GIVEBACKS {
                outcome = "given_back".into();
                resubmit = true;
                // Nothing ran, so nothing is missing yet, as on a
                // reference admission refusal.
                missing = Vec::new();
                exit_code = None;
            } else {
                // As with evictions, the attempt the last giveback
                // hit always had allowance left, so counting it as
                // could-not-run can't pass max_attempts.
                reason = format!(
                    "givebacks-exhausted: {} given-back starts, ceiling {MAX_GIVEBACKS}; {}",
                    rec.job.givebacks,
                    truncate_str(&reason, 3400)
                );
                missing = rec.job.spec.outputs.clone();
                exit_code = None;
            }
        }
        rec.job.state = if matches!(outcome.as_str(), "evicted" | "given_back") {
            "queued".into()
        } else {
            outcome.clone()
        };
        rec.job.exit_code = exit_code;
        rec.job.missing_outputs = missing;
        rec.job.result_reason = Some(truncate_str(&reason, 4000));
        close_attempt(&mut rec.job, &outcome, &reason);
        if matches!(outcome.as_str(), "evicted" | "given_back") {
            // Only the newest reclaim or giveback stays, as the
            // reference server keeps it: the shared validator allows
            // one of each, so a second couldn't even save beside the
            // first. The counts above are what keep livelock visible,
            // and the holds keep the givebacks node by node.
            rec.job.attempts.retain(|a| {
                a.generation == generation || a.outcome.as_deref() != Some(outcome.as_str())
            });
        }
        // After the close, and judged on the final outcome: an upload
        // refusal turns success into failure without un-running the
        // payload, while an open attempt may carry no timings at all.
        Self::keep_timings(&mut rec.job, timings, &outcome);
        rec.job.updated_ms = now;
        resubmit
    }

    /// Join one record with the ad fetched for it and persist the
    /// result, under the lock. Terminal records never re-query:
    /// farmd's record is final, the schedd's `leave_in_queue` copy is
    /// retention for the operator, and a record that turned terminal
    /// while the query was in flight discards its ad the same way.
    fn reconcile(&self, rec: &mut Record, fetched: &ScheddAds) -> Result<Reconciled, String> {
        let ended = |rec: &Record| Reconciled {
            explain: format!(
                "{}: {}",
                rec.job.state,
                rec.job.result_reason.as_deref().unwrap_or("")
            ),
            reconciled: true,
        };
        if rec.job.terminal() {
            return Ok(ended(rec));
        }
        let now = now_ms();
        let ad = match fetched.classify(rec)? {
            ScheddJob::NotQueried => {
                return Ok(Reconciled {
                    explain: format!(
                        "{}: the record changed or appeared during the schedd query; this read didn't reconcile it",
                        rec.job.state
                    ),
                    reconciled: false,
                })
            }
            ScheddJob::Unconfirmed => {
                // A pending intent the caller will drive once the lock
                // drops; anything else stays named unconfirmed.
                return Ok(Reconciled {
                    explain: if rec.resubmit == Some(Resubmit::NotStarted) {
                        format!(
                            "queued; scheduler-resubmit-pending: {}",
                            unconfirmed_reason(rec)
                        )
                    } else {
                        format!(
                            "queued: submission not confirmed ({})",
                            unconfirmed_reason(rec)
                        )
                    },
                    reconciled: true,
                })
            }
            ScheddJob::Ad { ad, adopt } => {
                if let Some((cluster, proc_id)) = adopt {
                    // Persist the mapping before judging the ad, so a
                    // crash here leaves a confirmed job rather than
                    // an unconfirmed one somebody has to rediscover.
                    rec.cluster = Some(cluster);
                    rec.proc_id = proc_id;
                    rec.submit_error = None;
                    rec.resubmit = None;
                    self.save(rec)?;
                }
                ad
            }
            ScheddJob::Gone => {
            // Gone from the schedd: a cancel landing, or somebody
            // else's removal. Either way no result will arrive.
            if rec.job.attempts.iter().any(|a| a.outcome.is_none()) {
                rec.job.cancel_requested |= rec.cancel_tombstone;
                rec.job.state = "aborted".into();
                rec.job.result_reason = Some("cancelled or removed before a result arrived".into());
                close_attempt(&mut rec.job, "aborted", "removed before a result");
            } else if rec.job.cancel_requested || rec.cancel_tombstone {
                rec.job.cancel_requested = true;
                rec.job.state = "cancelled".into();
                rec.job.result_reason = Some("cancelled before claim".into());
            } else {
                let first = rec.epoch_generation_base + 1;
                ensure_attempt(&mut rec.job, first, "unknown-worker", now);
                rec.job.state = "could_not_run".into();
                rec.job.result_reason =
                    Some("scheduler-job-gone: removed outside farmd, no result".into());
                close_attempt(&mut rec.job, "could_not_run", "scheduler-job-gone");
            }
            rec.job.updated_ms = now;
            self.save(rec)?;
            return Ok(ended(rec));
            }
        };
        let worker = ad["MachineAttrFarmNode0"]
            .as_str()
            .filter(|n| safe_id(n) && self.cfg.inventory.iter().any(|i| i == n))
            .unwrap_or("unknown-worker")
            .to_string();
        // NumJobStarts counts only starts already ended, in the
        // schedd ad as in the starter's .job.ad (observed alike on
        // HTCondor 26.1.0 and 25.0.15: 0 throughout the first start,
        // 1 throughout the second, counted at hold, removal, or
        // completion). A live start is therefore starts + 1 and an
        // ended one starts itself -- except that an exit shows as
        // running for ~2 s with the count already incremented, so a
        // running poll may be one generation early and every ended
        // state rolls that phantom back (rollback_past_ended).
        let starts = ad_u64(&ad, &["NumJobStarts"]);
        let status = ad_u64(&ad, &["JobStatus"]);
        if let Some(priority) = ad["JobPrio"].as_i64().and_then(|p| i32::try_from(p).ok()) {
            rec.priority = Some(priority);
        }
        let user_held = queue_held(&ad);
        // A tombstone records a wanted cancel, not a landed removal.
        // Ended and running ads may promote it; a live idle or held
        // job with no open attempt stays queued and retryable.
        if matches!(status, 2 | 3 | 4 | 6 | 7) {
            rec.job.cancel_requested |= rec.cancel_tombstone;
        } else if rec.cancel_tombstone {
            // Idle, held, or unrecognised: still live, whatever a
            // running poll persisted earlier.
            rec.job.cancel_requested = false;
        }
        let mut explain = match status {
            // Completed.
            4 => {
                if self.finish(rec, &ad, &worker) {
                    // The intent, and nothing else. The save below
                    // makes the new epoch durable before any caller can
                    // reach the tool, and a failed save propagates
                    // without submitting anything; the verb that holds
                    // no lock by then is the one that drives it.
                    rec.epoch += 1;
                    rec.epoch_generation_base = rec.job.attempts.last().map_or(0, |a| a.generation);
                    rec.cluster = None;
                    rec.proc_id = 0;
                    rec.submit_error = None;
                    rec.upload = None;
                    rec.resubmit = Some(Resubmit::NotStarted);
                }
                format!(
                    "{}: {}",
                    rec.job.state,
                    rec.job.result_reason.as_deref().unwrap_or("")
                )
            }
            // Removed.
            3 => {
                if starts > 0 {
                    let (allowance, base) = (epoch_allowance(rec), rec.epoch_generation_base);
                    let (ended, current) =
                        (ended_generation(rec, starts), ad_generation(rec, starts));
                    rollback_past_ended(&mut rec.job, ended, base);
                    ensure_attempt(&mut rec.job, current, &worker, now);
                    if !rec.job.cancel_requested && starts > allowance {
                        // periodic_remove won its race (#3068
                        // htcondor-setup-retry): the extra start ran
                        // nothing, so this is exhaustion, not a
                        // cancel. At or below the max a removal is
                        // indistinguishable from an operator condor_rm
                        // and stays aborted below; never retry one.
                        let reason = format!(
                            "attempts-exhausted: {starts} starts in this epoch, allowance {allowance} of max_attempts {}",
                            rec.job.spec.max_attempts
                        );
                        rec.job.state = "could_not_run".into();
                        rec.job.missing_outputs = rec.job.spec.outputs.clone();
                        close_attempt(&mut rec.job, "could_not_run", &reason);
                        rec.job.result_reason = Some(reason);
                    } else {
                        rec.job.state = "aborted".into();
                        close_attempt(&mut rec.job, "aborted", "removed before a result");
                        rec.job.result_reason =
                            Some("cancelled or removed before a result arrived".into());
                    }
                } else {
                    rec.job.cancel_requested = true;
                    cancelled_before_claim(&mut rec.job);
                }
                rec.job.updated_ms = now;
                format!(
                    "{}: {}",
                    rec.job.state,
                    rec.job.result_reason.as_deref().unwrap_or("")
                )
            }
            // Held: queued if it never started, running (and named)
            // if an attempt is in flight. Release is the operator's.
            5 if !user_held => {
                let why = truncate_str(&clean_text(ad["HoldReason"].as_str().unwrap_or("")), 500);
                if starts > 0 {
                    // Explanations name the global generation, since
                    // that's the one in the record.
                    let base = rec.epoch_generation_base;
                    let (ended, current) =
                        (ended_generation(rec, starts), ad_generation(rec, starts));
                    rollback_past_ended(&mut rec.job, ended, base);
                    if rec.job.attempts.last().is_some_and(|a| a.outcome.is_some())
                        && ended <= rec.job.attempts.last().map(|a| a.generation).unwrap_or(0)
                    {
                        rec.job.state = "queued".into();
                        format!("queued; held after generation {current} ended: {why}")
                    } else {
                        ensure_attempt(&mut rec.job, current, &worker, now);
                        rec.job.state = "running".into();
                        format!("running on {worker} generation {current}; held: {why}")
                    }
                } else if rec.job.cancel_requested {
                    cancelled_before_claim(&mut rec.job);
                    format!("{}; held: {why}", rec.job.state)
                } else if rec.job.attempts.iter().any(|a| a.outcome.is_none()) {
                    rec.job.state = "running".into();
                    format!("running on {worker}; held before the schedd counted the start: {why}")
                } else {
                    rec.job.state = "queued".into();
                    format!("queued; held: {why}")
                }
            }
            // Running or suspended, the live start is the one the
            // count has not reached yet. Transferring output, that
            // start has ended but the count may or may not include
            // it, so never guess upwards: the ended count, kept
            // monotonic by ensure_attempt, and completion settles it.
            2 | 6 | 7 => {
                let generation = ad_generation(
                    rec,
                    if status == 6 {
                        starts.max(1)
                    } else {
                        starts.saturating_add(1)
                    },
                );
                // A missed idle poll must not rename a transferred
                // setup fault a lost lease: ingest the ended start
                // before ensure_attempt closes what is left.
                if rec
                    .job
                    .attempts
                    .last()
                    .is_some_and(|a| a.outcome.is_none() && a.generation < generation)
                {
                    self.ingest_ended(rec);
                }
                ensure_attempt(&mut rec.job, generation, &worker, now);
                rec.job.state = "running".into();
                let g = rec.job.attempts.last().map(|a| a.generation).unwrap_or(1);
                format!("running on {worker} generation {g}")
            }
            // Idle (including an eviction back to the queue), and
            // anything unrecognised, which is not progress.
            _ => {
                let base = rec.epoch_generation_base;
                let (ended, current) = (ended_generation(rec, starts), ad_generation(rec, starts));
                rollback_past_ended(&mut rec.job, ended, base);
                // A start nobody polled live still ended: record it
                // before judging it, unless it is already closed.
                if starts > 0 && rec.job.attempts.last().is_none_or(|a| a.generation < ended) {
                    ensure_attempt(&mut rec.job, current, &worker, now);
                }
                if rec.job.attempts.iter().any(|a| a.outcome.is_none()) && !self.ingest_ended(rec) {
                    close_attempt(
                        &mut rec.job,
                        "lease_expired",
                        "attempt ended without a result; the job was rescheduled",
                    );
                }
                if rec.job.cancel_requested {
                    rec.job.state = "cancelled".into();
                    rec.job.result_reason = Some("cancelled before claim".into());
                    "cancelled: cancelled before claim".into()
                } else if user_held {
                    rec.job.state = "waiting".into();
                    "held by request; release to resume scheduling".into()
                } else {
                    rec.job.state = "queued".into();
                    if rec.cancel_tombstone {
                        "queued; cancel pending, removal hasn't landed".into()
                    } else {
                        "queued: waiting for a matching worker".into()
                    }
                }
            }
        };
        if rec.cancel_tombstone && !rec.job.terminal() && !explain.contains("cancel pending") {
            explain += "; cancel pending, removal hasn't landed";
        }
        if matches!(rec.job.state.as_str(), "succeeded" | "failed") {
            rec.job.cancel_requested = false;
            rec.cancel_tombstone = false;
        }
        rec.job.updated_ms = now;
        self.save(rec)?;
        Ok(Reconciled {
            explain,
            reconciled: true,
        })
    }
    fn find(&self, records: Vec<Record>, id: &str) -> Result<Record, String> {
        let rec = records
            .into_iter()
            .find(|r| r.job.id == id)
            .ok_or_else(|| format!("no-such-job: {id}"))?;
        if rec.job.submitter != self.cfg.submitter {
            return Err(format!("not-your-job: {id} belongs to another submitter"));
        }
        Ok(rec)
    }
    /// The spool for a recorded job: envelope, input, the refusing
    /// placeholder, and the submit file. One fallible step, so submit
    /// can record why it failed instead of leaving a blank reason.
    fn write_spool(&self, rec: &Record, input_blob: &[u8]) -> Result<PathBuf, String> {
        validate_job(&rec.job)?;
        // The one path both submits share, so a pre-existing
        // mixed-case record can't match through member on resubmit
        // and burn a start the wrapper refuses.
        if !lowercase_id(&rec.job.spec.profile)
            || rec.job.spec.requirements.iter().any(|l| !lowercase_id(l))
        {
            return Err("backend-unsupported-label: Condor matching ignores case".into());
        }
        let spool = self.spool(&rec.job.id);
        std::fs::create_dir_all(&spool).map_err(|e| e.to_string())?;
        // A fresh transfer view, never a clone of the record: the
        // wrapper refuses any envelope with attempts, so a resubmitted
        // job would run nothing if its history rode along. Identity
        // and spec stay untouched, and an initial submit is already
        // fresh, which leaves one path serving both.
        let allowance = epoch_allowance(rec);
        let mut job = rec.job.clone();
        job.state = "queued".into();
        job.attempts = vec![];
        job.cancel_requested = false;
        job.log_bytes = 0;
        job.log_truncated = false;
        job.artifacts = vec![];
        job.missing_outputs = vec![];
        job.stale_rejections = vec![];
        job.result_reason = None;
        job.exit_code = None;
        job.progress = None;
        job.evictions = 0;
        job.givebacks = 0;
        // The wrapper has no use for it, and one older than 0.65.0 refuses it.
        job.spec.category = None;
        atomic_write(
            &spool.join("farmd-job.json"),
            serde_json::to_string_pretty(&Transfer {
                schema: TRANSFER_SCHEMA.into(),
                job,
                log_cap_bytes: self.cfg.log_cap_bytes,
                upload_quota_bytes: self.cfg.upload_quota_bytes,
                upload_quota_files: self.cfg.upload_quota_files,
                max_starts: (allowance < rec.job.spec.max_attempts).then_some(allowance),
                // From the record on every spool, initial and
                // resubmitted alike: clearing it with the history
                // above would send the epoch a giveback bought back
                // out unpinned.
                expected_manifest_claim: rec.expected_manifest_claim.clone(),
            })
            .unwrap()
            .as_bytes(),
        )?;
        if !input_blob.is_empty() {
            atomic_write(&spool.join("farmd-input.bundle"), input_blob)?;
        }
        // The executable HTCondor transfers is a refusal, not a
        // command: without the farmd wrapper installed, nothing runs.
        atomic_write(
            &spool.join("farmd-placeholder"),
            b"#!/bin/sh\necho 'farmd: USER_JOB_WRAPPER is not the farmd wrapper; refusing' >&2\nexit 97\n",
        )?;
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(
                spool.join("farmd-placeholder"),
                std::fs::Permissions::from_mode(0o755),
            )
            .map_err(|e| e.to_string())?;
        }
        atomic_write(
            &spool.join("job.sub"),
            self.submit_text(
                &rec.job,
                input_blob.len() as u64,
                rec.epoch,
                allowance,
                rec.priority,
                &rec.giveback_holds,
            )
            .as_bytes(),
        )?;
        Ok(spool)
    }

    /// The spool a resubmission may submit from. The input has to
    /// prove itself first: the spool bundle only counts if it hashes
    /// to the spec's blob, the CAS object the initial submit wrote is
    /// the fallback, and a job neither copy verifies fails by name
    /// rather than running on whatever bytes survived.
    ///
    /// This runs under the transaction lock, hashing included. That's
    /// bounded local I/O rather than a command timeout, which is why
    /// it's acceptable here and worth revisiting only if a large
    /// bundle ever shows up in a lock wait.
    fn prepare_resubmit(&self, rec: &Record) -> Result<PathBuf, String> {
        let input = match &rec.job.spec.input.blob_sha256 {
            None => Vec::new(),
            Some(sha) => {
                let verified = |path: &Path| {
                    read_cap(path, BLOB_CAP)
                        .filter(|b| b.len() as u64 <= BLOB_CAP && sha256_hex(b) == *sha)
                };
                verified(&self.spool(&rec.job.id).join("farmd-input.bundle"))
                    .or_else(|| verified(&self.cfg.state_dir.join("cas/objects").join(sha)))
                    .ok_or_else(|| {
                        format!(
                            "resubmit-input-unverified: neither the spool bundle nor CAS object {sha} hashes to the recorded input; nothing was submitted"
                        )
                    })?
            }
        };
        let spool = self
            .write_spool(rec, &input)
            .map_err(|e| format!("spool: {}", truncate_str(&clean_text(e.trim()), 500)))?;
        // Always before the Started marker, and not optional: a stale
        // reclaim result translates into the new epoch's first
        // generation and would be ingested as its own.
        for name in ["farmd-result.json", "farmd-upload.bin", "farmd-job.log"] {
            match std::fs::remove_file(spool.join(name)) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(format!("spool: removing stale {name}: {e}")),
            }
        }
        Ok(spool)
    }

    /// One `condor_submit`, shared by the initial submit and every
    /// resubmission so the parse and the refusal names can't drift.
    /// Cluster 0 isn't a job, and the reason is never empty.
    fn condor_submit(&self, spool: &Path) -> SubmitOutcome {
        let mut args = self.schedd_args();
        args.extend(["-terse".into(), "job.sub".into()]);
        let submitted = self.tool_within(
            "condor_submit",
            &args,
            Some(spool),
            Duration::from_secs(self.cfg.command_timeout_secs),
        );
        match submitted {
            Err(e) if !e.spawned => SubmitOutcome::NotStarted(e.message),
            Err(e) => SubmitOutcome::Unconfirmed(e.message),
            Ok((ok, out, err)) => {
                let parsed = ok.then(|| {
                    out.split(|c: char| !c.is_ascii_digit() && c != '.')
                        .find_map(|t| {
                            let (c, p) = t.split_once('.')?;
                            let (c, p) = (c.parse::<u64>().ok()?, p.parse::<u64>().ok()?);
                            (c > 0).then_some((c, p))
                        })
                });
                match parsed.flatten() {
                    Some((cluster, proc_id)) => SubmitOutcome::Submitted(cluster, proc_id),
                    None => {
                        let why = truncate_str(&clean_text(format!("{out} {err}").trim()), 500);
                        SubmitOutcome::Unconfirmed(if why.trim().is_empty() {
                            format!(
                                "condor_submit {} without naming a job",
                                if ok { "answered" } else { "failed" }
                            )
                        } else {
                            why
                        })
                    }
                }
            }
        }
    }

    /// Drive one recorded resubmission, in three short lock windows
    /// with the tool outside all of them. `Ok(None)` means the record
    /// moved under us -- another verb claimed, adopted, or cancelled
    /// it -- and this caller hasn't touched it since. A job whose
    /// spool won't prepare comes back as its own explanation rather
    /// than an error, so one broken spool can't fail a whole queue.
    fn drive_resubmit(&self, id: &str, epoch: u64, base: u64) -> Result<Option<String>, String> {
        let spool = {
            let _lock = self.lock()?;
            let mut rec = self.find(self.records()?, id)?;
            if rec.epoch != epoch
                || rec.epoch_generation_base != base
                || rec.resubmit != Some(Resubmit::NotStarted)
                || rec.cluster.is_some()
            {
                return Ok(None);
            }
            match self.prepare_resubmit(&rec) {
                Ok(spool) => {
                    rec.resubmit = Some(Resubmit::Started);
                    rec.submit_error = None;
                    rec.job.updated_ms = now_ms();
                    self.save(&rec)?;
                    spool
                }
                Err(why) => {
                    rec.submit_error = Some(why.clone());
                    rec.job.updated_ms = now_ms();
                    self.save(&rec)?;
                    return Ok(Some(format!("queued; scheduler-resubmit-pending: {why}")));
                }
            }
        };
        let outcome = self.condor_submit(&spool);
        let _lock = self.lock()?;
        let mut rec = self.find(self.records()?, id)?;
        if rec.epoch != epoch
            || rec.epoch_generation_base != base
            || rec.resubmit != Some(Resubmit::Started)
            || rec.cluster.is_some()
        {
            // A concurrent read already adopted the cluster, or
            // settled something newer. Either answer beats ours.
            return Ok(None);
        }
        let explain = match outcome {
            SubmitOutcome::Submitted(cluster, proc_id) => {
                rec.cluster = Some(cluster);
                rec.proc_id = proc_id;
                rec.resubmit = None;
                rec.submit_error = None;
                // Named from the attempt the epoch followed, so a
                // giveback doesn't read as a reclaim in the one
                // line an operator actually sees.
                format!(
                    "queued: resubmitted after {} (epoch {epoch}); waiting for a matching worker",
                    if rec
                        .job
                        .attempts
                        .last()
                        .is_some_and(|a| a.outcome.as_deref() == Some("given_back"))
                    {
                        "giveback"
                    } else {
                        "eviction"
                    }
                )
            }
            SubmitOutcome::NotStarted(why) => {
                rec.resubmit = Some(Resubmit::NotStarted);
                rec.submit_error = Some(why.clone());
                format!("queued; scheduler-resubmit-pending: {why}")
            }
            SubmitOutcome::Unconfirmed(why) => {
                // The phase stays Started for good. A later read
                // adopts the job if it landed, and names it
                // unconfirmed if it didn't.
                rec.submit_error = Some(why.clone());
                format!("queued: submission not confirmed ({why})")
            }
        };
        rec.job.updated_ms = now_ms();
        self.save(&rec)?;
        Ok(Some(explain))
    }
}

/// What one `condor_submit` proved.
enum SubmitOutcome {
    Submitted(u64, u64),
    /// The process never spawned, so nothing was submitted.
    NotStarted(String),
    /// It spawned and named no job: a refusal, a timeout, or an
    /// answer farmd couldn't parse, which absence can't tell apart.
    Unconfirmed(String),
}

/// The intent a verb may drive: only one it actually reconciled, so a
/// record that changed during the query waits for the next read rather
/// than submitting against ads nobody fetched for it.
fn pending_resubmit(rec: &Record, done: &Reconciled) -> Option<(String, u64, u64)> {
    (done.reconciled && rec.resubmit == Some(Resubmit::NotStarted) && rec.cluster.is_none())
        .then(|| (rec.job.id.clone(), rec.epoch, rec.epoch_generation_base))
}

/// Why an unconfirmed record got that way, as recorded at the time.
fn unconfirmed_reason(rec: &Record) -> &str {
    rec.submit_error.as_deref().unwrap_or(match rec.resubmit {
        // A crash between the marker and the answer leaves no error
        // text, and the marker itself is the reason nobody retries.
        Some(Resubmit::Started) => {
            "condor_submit started for this epoch and its outcome wasn't recorded; farmd won't resubmit it automatically"
        }
        Some(Resubmit::NotStarted) => "the resubmission hasn't started yet",
        None => "no schedd job recorded",
    })
}

pub(crate) fn queue_controller(
    cfg: &CondorConfig,
    who: &TokenRecord,
    id: &str,
) -> Result<HtCondorScheduler, String> {
    let mut scheduler = HtCondorScheduler::new(cfg.clone());
    scheduler.cfg.submitter = if who.role == "admin" {
        scheduler
            .records()?
            .into_iter()
            .find(|rec| rec.job.id == id)
            .ok_or_else(|| format!("no-such-job: {id}"))?
            .job
            .submitter
    } else {
        who.id.clone()
    };
    Ok(scheduler)
}

const QUEUE_HOLD_REASON: &str = "Held by farmd queue control";
const QUEUE_HOLD_SUBCODE: i32 = 4201;

fn queue_held(ad: &Value) -> bool {
    ad["JobStatus"] == 5
        && ad["HoldReasonCode"] == 1
        && ad["HoldReasonSubCode"] == QUEUE_HOLD_SUBCODE
        && ad["HoldReason"]
            .as_str()
            .is_some_and(|reason| reason.starts_with(QUEUE_HOLD_REASON))
}

impl Scheduler for HtCondorScheduler {
    fn submit(&self, spec: &SubmitBody, input_blob: &[u8]) -> Result<Value, String> {
        let mut spec = spec.clone();
        server::validate_submit_blob(&mut spec, input_blob.len() as u64, &sha256_hex(input_blob))?;
        if spec.classification == "undecided" {
            // Before the record and before the schedd: a queue is not
            // a place to park a data decision, and the schedd belongs
            // to the internal tier because its spool holds whatever
            // the pool transfers.
            return Err("classification-undecided: HTCondor work must declare --classification internal-only or external-approved (with --approval-ref); nothing was recorded or submitted".into());
        }
        if spec.resources.exclusive {
            return Err("backend-unsupported-exclusive: whole-worker jobs have no partitionable-slot expression in this cut".into());
        }
        // ClassAd member ignores case where the wrapper doesn't, so
        // Condor profiles and labels are lowercase. Stored records
        // and the reference worker keep their old shape.
        if !lowercase_id(&spec.profile) {
            return Err(format!(
                "backend-unsupported-label: profile {:?} (Condor matching ignores case)",
                spec.profile
            ));
        }
        if let Some(l) = spec.requirements.iter().find(|l| !lowercase_id(l)) {
            return Err(format!(
                "backend-unsupported-label: {l:?} (startd attributes carry safe ids only)"
            ));
        }
        if input_blob.len() as u64 > BLOB_CAP {
            return Err(format!("blob-too-large: {} bytes", input_blob.len()));
        }
        let body_sha256 = sha256_hex(serde_json::to_string(&spec).unwrap().as_bytes());
        let mine = |r: &Record| {
            r.job.submitter == self.cfg.submitter
                && r.job.spec.idempotency_key == spec.idempotency_key
        };
        // Everything the schedd or the collector has to answer is
        // asked before the lock. A repeat of an unconfirmed record
        // needs its FarmdJobId query, a new job needs the worker view,
        // and a confirmed repeat or a conflict needs neither, so a
        // repeat no longer dies on a collector that won't answer.
        // The lookup that decides anything is the one under the lock
        // below; this snapshot only picks which question to ask.
        let snapshot = self.records()?;
        let (fetched, view) = match snapshot.iter().find(|r| mine(r)) {
            Some(r)
                if r.job.body_sha256 == body_sha256 && r.cluster.is_none() && !r.job.terminal() =>
            {
                (self.fetch_ads(&[r])?, None)
            }
            Some(_) => (ScheddAds::default(), None),
            None => (ScheddAds::default(), Some(self.workers()?)),
        };
        let lock = self.lock()?;
        let mut all = self.records()?;
        if let Some(r) = all.iter_mut().find(|r| mine(r)) {
            if r.job.body_sha256 != body_sha256 {
                return Err(format!(
                    "idempotency-conflict: key {} already names {} with a different body",
                    spec.idempotency_key, r.job.id
                ));
            }
            if r.cluster.is_none() && !r.job.terminal() {
                // The defect this fixes: the lookup never looked at
                // the cluster, so a repeat after a failed submit
                // returned duplicate success for a job that might not
                // exist. Adoption reconciles the job that did land.
                let done = self.reconcile(r, &fetched)?;
                if let Some((id, epoch, base)) = pending_resubmit(r, &done) {
                    // A recorded intent that provably hasn't started is
                    // the one unconfirmed shape a repeat may act on.
                    // The tool runs with no lock held, and the answer
                    // comes from the record as it stands afterwards.
                    drop(lock);
                    let _ = self.drive_resubmit(&id, epoch, base)?;
                    let rec = self.find(self.records()?, &id)?;
                    if rec.cluster.is_some() || rec.job.terminal() {
                        return Ok(json!({"job": rec.job, "duplicate": true}));
                    }
                    return Err(if rec.resubmit == Some(Resubmit::NotStarted) {
                        format!(
                            "scheduler-resubmit-pending: {} is recorded and its resubmission hasn't started ({}); the next reconciling read retries it",
                            rec.job.id,
                            unconfirmed_reason(&rec)
                        )
                    } else {
                        format!(
                            "scheduler-submit-unconfirmed: {} is recorded but no schedd job carries FarmdJobId {} ({}); farmd won't resubmit it, because absence now doesn't prove it never ran -- check the schedd, and submit under a new idempotency key if the work should run again",
                            rec.job.id,
                            rec.job.id,
                            unconfirmed_reason(&rec)
                        )
                    });
                }
                if r.cluster.is_none() && !r.job.terminal() {
                    // Zero matches is not proof the job never ran. It
                    // may have run and been purged, its transaction
                    // may not have landed yet, or the config may now
                    // name another schedd, and an intact spool
                    // distinguishes none of those from a clean
                    // refusal. Resubmitting could therefore rerun
                    // work or race a second live job through one
                    // spool, so the key stays refused by name and a
                    // person decides whether the work runs again.
                    return Err(if done.reconciled {
                        format!(
                            "scheduler-submit-unconfirmed: {} is recorded but no schedd job carries FarmdJobId {} ({}); farmd won't resubmit it, because absence now doesn't prove it never ran -- check the schedd, and submit under a new idempotency key if the work should run again",
                            r.job.id,
                            r.job.id,
                            unconfirmed_reason(r)
                        )
                    } else {
                        format!(
                            "scheduler-submit-unconfirmed: {} is still unconfirmed ({}) and its record changed during the schedd query; repeat the submit to ask again",
                            r.job.id,
                            unconfirmed_reason(r)
                        )
                    });
                }
            }
            return Ok(json!({"job": r.job, "duplicate": true}));
        }
        // The whole view, ambiguity never an error: the fit guard
        // below runs only when no listed node is ambiguous. An
        // ambiguous node's claims cannot establish fit honestly, so
        // judging fit on the survivors alone would let one inserted
        // ad against the only fitting node refuse the submit beside
        // an honest non-fitting one -- live, the negotiator ignored
        // the hand-inserted ad and the real box ran the job, and one
        // inserted ad must not buy a submit denial of service. The
        // price is stated: while any node is ambiguous a job that
        // fits nowhere queues instead of refusing by name, still
        // bounded by the job ad's inventory requirement.
        let Some(WorkerView {
            workers,
            ambiguous_nodes,
            ..
        }) = view
        else {
            // The record the snapshot saw is gone under the lock, so
            // no worker view was fetched and this verb won't invent
            // one or query the collector while holding the lock.
            return Err(format!(
                "scheduler-record-changed: key {} named a job before the lock and names none now; repeat the submit",
                spec.idempotency_key
            ));
        };
        if ambiguous_nodes.is_empty()
            && !workers.is_empty()
            && !workers
                .iter()
                .any(|w| server::static_fit(&w.ad, &spec, &self.cfg.submitter))
        {
            let r = &spec.resources;
            return Err(format!(
                "no-worker-can-fit: profile {} class {} needs {} cpus ({} millicores) network {} {} memory_bytes {} disk_bytes labels {:?}; registered {:?}",
                spec.profile, spec.class, r.cpus, r.millicores(), spec.network,
                r.memory_bytes, r.disk_bytes, spec.requirements,
                workers.iter().map(|w| &w.id).collect::<Vec<_>>()
            ));
        }
        let sequence = all
            .iter()
            .map(|r| r.job.sequence)
            .max()
            .unwrap_or(0)
            .checked_add(1)
            .filter(|n| *n < u64::MAX - 1)
            .ok_or("corrupt-record: sequence overflow")?;
        let now = now_ms();
        if let Some(sha) = &spec.input.blob_sha256 {
            atomic_write(
                &self.cfg.state_dir.join("cas/objects").join(sha),
                input_blob,
            )?;
        }
        // Durable record first, then the schedd: a crash between the
        // two leaves a named unconfirmed submission, never an
        // untracked schedd job a repeat key would duplicate.
        let mut rec = Record {
            priority: None,
            job: Job {
                schema: JOB_SCHEMA.into(),
                id: format!("job-{sequence:06}"),
                sequence,
                submitter: self.cfg.submitter.clone(),
                body_sha256,
                spec,
                state: "queued".into(),
                submitted_ms: now,
                updated_ms: now,
                attempts: vec![],
                cancel_requested: false,
                log_bytes: 0,
                log_truncated: false,
                artifacts: vec![],
                missing_outputs: vec![],
                stale_rejections: vec![],
                result_reason: None,
                exit_code: None,
                progress: None,
                evictions: 0,
                givebacks: 0,
                graph_id: None,
                graph_node: None,
                depends_on: vec![],
                resolved_artifact_inputs: vec![],
            },
            cluster: None,
            proc_id: 0,
            submit_error: None,
            upload: None,
            cancel_tombstone: false,
            epoch: 0,
            epoch_generation_base: 0,
            resubmit: None,
            giveback_holds: Vec::new(),
            // Dark: submit names no claim, and nothing else in the
            // coordinator writes one either.
            expected_manifest_claim: None,
        };
        self.save(&rec)?;
        // A spool failure is an unconfirmed submission with a reason,
        // exactly like a failed condor_submit. Propagating it with `?`
        // left submit_error blank, so every later read could only say
        // that no schedd job was recorded.
        let spool = match self.write_spool(&rec, input_blob) {
            Ok(spool) => spool,
            Err(e) => {
                let why = format!("spool: {}", truncate_str(&clean_text(e.trim()), 500));
                rec.submit_error = Some(why.clone());
                self.save(&rec)?;
                return Err(format!(
                    "scheduler-submit-unconfirmed: {} is recorded but its spool could not be written: {why}",
                    rec.job.id
                ));
            }
        };
        // An initial submit keeps no intent, so a spawn failure is
        // unconfirmed here exactly as a refusal is. Only a recorded
        // resubmission carries the marker that makes retrying safe.
        match self.condor_submit(&spool) {
            SubmitOutcome::Submitted(cluster, proc_id) => {
                rec.cluster = Some(cluster);
                rec.proc_id = proc_id;
                self.save(&rec)?;
                Ok(json!({"job": rec.job, "duplicate": false, "workers_registered": workers.len()}))
            }
            SubmitOutcome::NotStarted(why) | SubmitOutcome::Unconfirmed(why) => {
                rec.submit_error = Some(why.clone());
                self.save(&rec)?;
                Err(format!(
                    "scheduler-submit-unconfirmed: {} is recorded but condor_submit did not name a job: {why}",
                    rec.job.id
                ))
            }
        }
    }
    fn status(&self, job_id: &str) -> Result<Value, String> {
        let fetched = self.fetch_job(job_id)?;
        let (mut rec, mut explain, pending) = {
            let _lock = self.lock()?;
            let mut rec = self.find(self.records()?, job_id)?;
            let done = self.reconcile(&mut rec, &fetched)?;
            let pending = pending_resubmit(&rec, &done);
            (rec, done.explain, pending)
        };
        if let Some((id, epoch, base)) = pending {
            if let Some(driven) = self.drive_resubmit(&id, epoch, base)? {
                explain = driven;
            }
            rec = self.find(self.records()?, job_id)?;
        }
        Ok(json!({"job": rec.job, "explain": explain, "priority": rec.priority}))
    }
    fn queue(&self) -> Result<Value, String> {
        let view = self.workers()?;
        let snapshot = self.records()?;
        let needed: Vec<&Record> = snapshot
            .iter()
            .filter(|r| r.job.submitter == self.cfg.submitter && !r.job.terminal())
            .collect();
        let fetched = self.fetch_ads(&needed)?;
        let lock = self.lock()?;
        let records: Vec<Record> = self
            .records()?
            .into_iter()
            .filter(|r| r.job.submitter == self.cfg.submitter)
            .collect();
        // Judged whole before anything persists, so one ambiguous or
        // protocol-breaking ad can't leave half a queue reconciled
        // behind a refusal.
        for rec in records.iter().filter(|r| !r.job.terminal()) {
            fetched.classify(rec)?;
        }
        // Everything reconciles under the lock first, and only then
        // does any tool run. Queue latency still grows with evictions,
        // but the lock doesn't, and one job's resubmission can't hold
        // the other verbs through a command timeout.
        let mut reconciled = Vec::new();
        for mut rec in records {
            let done = self.reconcile(&mut rec, &fetched)?;
            let pending = pending_resubmit(&rec, &done);
            reconciled.push((rec, done.explain, pending));
        }
        self.apply_graph_states_to_reconciled(&mut reconciled);
        drop(lock);
        let mut jobs = Vec::new();
        for (mut rec, mut explain, pending) in reconciled {
            if let Some((id, epoch, base)) = pending {
                if let Some(driven) = self.drive_resubmit(&id, epoch, base)? {
                    explain = driven;
                }
                rec = self.find(self.records()?, &id)?;
            }
            if rec.job.state == "queued" && !view.not_ready.is_empty() {
                explain += &format!(
                    "; not ready: {}",
                    view.not_ready
                        .iter()
                        .map(|(n, r)| format!("{n} ({})", r.join(", ")))
                        .collect::<Vec<_>>()
                        .join("; ")
                );
            }
            jobs.push(json!({"job": rec.job, "explain": explain, "priority": rec.priority}));
        }
        // Always present, empty list included: absent and none are
        // different answers. Names only, never roots or capacities.
        Ok(json!({"jobs": jobs, "workers": view.workers,
                  "ambiguous_nodes": view.ambiguous_nodes,
                  "not_ready_nodes": view.not_ready.iter().map(|(n, _)| n).collect::<Vec<_>>()}))
    }
    fn control_queue(
        &self,
        job_id: &str,
        control: crate::scheduler::QueueControl,
    ) -> Result<Value, String> {
        use crate::scheduler::QueueControl;
        let fetched = self.fetch_job(job_id)?;
        let lock = self.lock()?;
        let rec = self.find(self.records()?, job_id)?;
        let ScheddJob::Ad { ad, .. } = fetched.classify(&rec)? else {
            return Err(format!(
                "job-not-queued: {job_id} has no current idle or held schedd job"
            ));
        };
        if rec.cancel_tombstone || rec.job.cancel_requested {
            return Err(format!(
                "job-not-queued: {job_id} has a pending cancellation"
            ));
        }
        let idle = ad["JobStatus"] == 1;
        let held = queue_held(&ad);
        if !idle && !held {
            return Err(format!(
                "job-not-queued: {job_id} is neither idle nor manually held"
            ));
        }
        let cluster = ad["ClusterId"]
            .as_u64()
            .ok_or("scheduler-protocol: missing ClusterId")?;
        let proc_id = ad["ProcId"]
            .as_u64()
            .ok_or("scheduler-protocol: missing ProcId")?;
        let mut args = self.schedd_args();
        let target = format!(
            "ClusterId == {cluster} && ProcId == {proc_id} && FarmdJobId == \"{job_id}\" && (FarmdEpoch ?: 0) == {}",
            rec.epoch,
        );
        let tool = match control {
            QueueControl::Hold if idle => {
                args.extend([
                    "-reason".into(),
                    QUEUE_HOLD_REASON.into(),
                    "-subcode".into(),
                    QUEUE_HOLD_SUBCODE.to_string(),
                    "-constraint".into(),
                    format!("{target} && JobStatus == 1"),
                ]);
                Some("condor_hold")
            }
            QueueControl::Release if held => {
                args.extend(["-constraint".into(), format!(
                    "{target} && JobStatus == 5 && HoldReasonCode == 1 && HoldReasonSubCode == {QUEUE_HOLD_SUBCODE} && substr(HoldReason, 0, {}) == \"{QUEUE_HOLD_REASON}\"", QUEUE_HOLD_REASON.len()
                )]);
                Some("condor_release")
            }
            QueueControl::Reorder(priority) => {
                if placement_priority(rec.job.spec.background(), priority) != priority {
                    return Err(format!(
                        "priority-outside-placement: background priority is at most {BACKGROUND_MAX_PRIORITY}, foreground is higher"
                    ));
                }
                // condor_prio uses -n, not the -name used by hold/release.
                if let Some(schedd) = &self.cfg.schedd {
                    args = vec!["-n".into(), schedd.clone()];
                }
                args.extend([
                    "-p".into(),
                    priority.to_string(),
                    format!("{cluster}.{proc_id}"),
                ]);
                Some("condor_prio")
            }
            QueueControl::Hold | QueueControl::Release => None,
        };
        if let Some(tool) = tool {
            let (ok, out, err) = self.tool(tool, &args, None)?;
            if !ok {
                return Err(format!(
                    "queue-control-refused: {tool} {job_id}: {}",
                    truncate_str(&clean_text(format!("{out} {err}").trim()), 500)
                ));
            }
        }
        drop(lock);
        self.status(job_id)
    }
    fn cancel(&self, job_id: &str) -> Result<Value, String> {
        let fetched = self.fetch_job(job_id)?;
        let lock = self.lock()?;
        let mut rec = self.find(self.records()?, job_id)?;
        // Adoption happens in here, so a job whose id was never
        // recorded gets really cancelled instead of refused.
        let done = self.reconcile(&mut rec, &fetched)?;
        if rec.job.terminal() {
            return Err(format!(
                "already-terminal: {} is {}",
                rec.job.id, rec.job.state
            ));
        }
        if !done.reconciled {
            // A read may hand back the fresher record, but condor_rm
            // on an unreconciled one could remove a job that already
            // completed and record a cancel that never happened.
            return Err(format!(
                "scheduler-record-changed: {} changed or appeared during the schedd query, so this cancel reconciled nothing; repeat it",
                rec.job.id
            ));
        }
        if rec.resubmit == Some(Resubmit::NotStarted) {
            // Cancel doesn't drive. This intent provably hasn't
            // started and no cluster will ever come from it, so the
            // job ends here under the lock instead of being
            // resubmitted just to remove it.
            rec.resubmit = None;
            rec.submit_error = None;
            rec.cancel_tombstone = false;
            rec.job.cancel_requested = true;
            rec.job.state = "cancelled".into();
            rec.job.result_reason = Some("cancelled before resubmission".into());
            rec.job.updated_ms = now_ms();
            self.save(&rec)?;
            return Ok(json!({"job": rec.job}));
        }
        if rec.cluster.is_none() {
            // Nothing carries the FarmdJobId now, which doesn't prove
            // condor_submit never landed one, and a Started marker
            // says the tool ran. Calling it cancelled would terminally
            // hide a job that may still appear.
            return Err(format!(
                "scheduler-submit-unconfirmed: {} has no recorded schedd job to cancel and none carries FarmdJobId {} ({}); check the schedd before treating it as gone",
                rec.job.id,
                rec.job.id,
                unconfirmed_reason(&rec)
            ));
        }
        let idle = matches!(rec.job.state.as_str(), "queued" | "waiting")
            .then(|| rec.job.attempts.clone());
        rec.cancel_tombstone = true;
        self.save(&rec)?;
        // The one reconcile-adjacent tool call still under the lock,
        // deliberately: it's a mutation of the job this record just
        // reconciled, and it's bounded by one command timeout rather
        // than one per job. A resubmission never runs here.
        if let Some(cluster) = rec.cluster {
            let mut args = self.schedd_args();
            args.push(format!("{cluster}.{}", rec.proc_id));
            let (ok, out, err) = self.tool("condor_rm", &args, None)?;
            if !ok {
                return Err(format!(
                    "scheduler-unreachable: condor_rm {}: {}",
                    rec.job.id,
                    truncate_str(&clean_text(format!("{out} {err}").trim()), 500)
                ));
            }
        }
        // Reconcile once more: the job may have started or completed
        // while condor_rm acted, and a completed one keeps its result
        // while a queued one still ends cancelled in this call.
        drop(lock);
        let fetched = self.fetch_job(job_id)?;
        let _lock = self.lock()?;
        rec = self.find(self.records()?, job_id)?;
        let done = self.reconcile(&mut rec, &fetched)?;
        if !done.reconciled {
            return Ok(json!({"job": rec.job}));
        }
        if rec.job.terminal() && rec.job.state != "succeeded" && rec.job.state != "failed" {
            rec.job.cancel_requested = true;
        }
        if let Some(attempts) = idle.filter(|old| {
            rec.job.state == "aborted"
                && rec.job.attempts.last().map(|a| a.generation) <= old.last().map(|a| a.generation)
        }) {
            rec.job.attempts = attempts;
            rec.job.state = "cancelled".into();
        }
        rec.job.updated_ms = now_ms();
        self.save(&rec)?;
        Ok(json!({"job": rec.job}))
    }
    fn collect(&self, job_id: &str, out: &Path) -> Result<Value, String> {
        let body = self.status(job_id)?;
        let job: Job = serde_json::from_value(body["job"].clone()).map_err(|e| e.to_string())?;
        validate_job(&job)?;
        std::fs::create_dir_all(out).map_err(|e| e.to_string())?;
        std::fs::write(
            out.join("job.json"),
            serde_json::to_string_pretty(&job).unwrap(),
        )
        .map_err(|e| e.to_string())?;
        let log = std::fs::read(
            self.cfg
                .state_dir
                .join("logs")
                .join(format!("{job_id}.log")),
        )
        .unwrap_or_default();
        std::fs::write(out.join("job.log"), &log).map_err(|e| e.to_string())?;
        for a in &job.artifacts {
            let bytes = std::fs::read(self.cfg.state_dir.join("cas/objects").join(&a.sha256))
                .map_err(|e| format!("cas-object-missing: {} {}: {e}", a.path, a.sha256))?;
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
        let order = crate::dag::validate_graph(manifest)?;
        let by_name: BTreeMap<&str, &crate::dag::GraphNode> = manifest
            .nodes
            .iter()
            .map(|n| (n.node.as_str(), n))
            .collect();
        // Validate every node against HTCondor rules before creating any record.
        let mut normalized_specs: BTreeMap<String, SubmitBody> = BTreeMap::new();
        for name in &order {
            let mut spec = by_name[name.as_str()].spec.clone();
            server::validate_submit_blob(&mut spec, 0, &sha256_hex(&[]))?;
            if spec.classification == "undecided" {
                return Err(format!(
                    "classification-undecided: graph node {name:?} must declare classification internal-only or external-approved"
                ));
            }
            if spec.resources.exclusive {
                return Err(format!(
                    "backend-unsupported-exclusive: graph node {name:?} requests exclusive worker"
                ));
            }
            if !lowercase_id(&spec.profile) {
                return Err(format!(
                    "backend-unsupported-label: graph node {name:?} profile {:?}",
                    spec.profile
                ));
            }
            if let Some(l) = spec.requirements.iter().find(|l| !lowercase_id(l)) {
                return Err(format!(
                    "backend-unsupported-label: graph node {name:?} label {l:?}"
                ));
            }
            normalized_specs.insert(name.clone(), spec);
        }

        let graph_body_sha = sha256_hex(serde_json::to_string(manifest).unwrap().as_bytes());
        let _lock = self.lock()?;
        let existing_graphs = self.graph_records()?;
        if let Some(g) = existing_graphs.iter().find(|g| {
            g.submitter == self.cfg.submitter && g.idempotency_key == manifest.idempotency_key
        }) {
            if g.body_sha256 != graph_body_sha {
                return Err(format!(
                    "idempotency-conflict: graph key {} already names {} with a different body",
                    manifest.idempotency_key, g.id
                ));
            }
            return Ok(json!({
                "schema": "farmd/graph-submit/v1",
                "graph": g,
                "duplicate": true,
            }));
        }

        let all = self.records()?;
        let mut next_seq = all
            .iter()
            .map(|r| r.job.sequence)
            .max()
            .unwrap_or(0)
            .checked_add(1)
            .filter(|n| *n < u64::MAX - 1)
            .ok_or("corrupt-record: sequence overflow")?;
        let graph_seq = existing_graphs
            .iter()
            .map(|g| g.sequence)
            .max()
            .unwrap_or(0)
            .saturating_add(1);
        let graph_id = format!("graph-{graph_seq:06}");
        let now = now_ms();

        let mut links = Vec::with_capacity(order.len());
        let mut submit_files: BTreeMap<String, PathBuf> = BTreeMap::new();
        for name in &order {
            let node = by_name[name.as_str()];
            let spec = normalized_specs.remove(name).unwrap();
            let parents = crate::dag::effective_parents(node);
            let initial_state = if parents.is_empty() {
                "queued"
            } else {
                "waiting"
            };
            let body_sha256 = sha256_hex(serde_json::to_string(&spec).unwrap().as_bytes());
            let job_id = format!("job-{next_seq:06}");
            next_seq = next_seq
                .checked_add(1)
                .ok_or("corrupt-record: sequence overflow")?;
            let rec = Record {
                priority: None,
                job: Job {
                    schema: JOB_SCHEMA.into(),
                    id: job_id.clone(),
                    sequence: next_seq - 1,
                    submitter: self.cfg.submitter.clone(),
                    body_sha256,
                    spec,
                    state: initial_state.into(),
                    submitted_ms: now,
                    updated_ms: now,
                    attempts: vec![],
                    cancel_requested: false,
                    log_bytes: 0,
                    log_truncated: false,
                    artifacts: vec![],
                    missing_outputs: vec![],
                    stale_rejections: vec![],
                    result_reason: None,
                    exit_code: None,
                    progress: None,
                    evictions: 0,
                    givebacks: 0,
                    graph_id: Some(graph_id.clone()),
                    graph_node: Some(name.clone()),
                    depends_on: vec![],
                    resolved_artifact_inputs: vec![],
                },
                cluster: None,
                proc_id: 0,
                submit_error: None,
                upload: None,
                cancel_tombstone: false,
                epoch: 0,
                epoch_generation_base: 0,
                resubmit: None,
                giveback_holds: Vec::new(),
                expected_manifest_claim: None,
            };
            self.save(&rec)?;
            let spool = self.write_spool(&rec, &[])?;
            submit_files.insert(name.clone(), spool.join("job.sub"));
            links.push(crate::dag::GraphNodeLink {
                node: name.clone(),
                job_id,
                parents,
                input_refs: node.input_refs.clone(),
                artifact_inputs: node.artifact_inputs.clone(),
            });
        }

        let dag_dir = self.cfg.state_dir.join("graphs").join(&graph_id);
        std::fs::create_dir_all(&dag_dir).map_err(|e| format!("graph dir: {e}"))?;
        let mut pre_scripts: BTreeMap<String, String> = BTreeMap::new();
        let needs_stage = manifest.nodes.iter().any(|n| !n.artifact_inputs.is_empty());
        if needs_stage {
            let stage_cfg = dag_dir.join("backend.json");
            atomic_write(
                &stage_cfg,
                serde_json::to_string_pretty(&self.cfg).unwrap().as_bytes(),
            )?;
            let farmd_bin = std::env::current_exe()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|_| "farmd".into());
            for node in &manifest.nodes {
                if !node.artifact_inputs.is_empty() {
                    pre_scripts.insert(
                        node.node.clone(),
                        format!(
                            "{farmd_bin} htcondor dag-stage --backend-config {} --graph-id {graph_id} --node {}",
                            stage_cfg.display(),
                            node.node
                        ),
                    );
                }
            }
        }
        let dag_file = dag_dir.join("graph.dag");
        let dag_text = crate::dag::render_dagman_with_pre(manifest, &submit_files, &pre_scripts)?;
        atomic_write(&dag_file, dag_text.as_bytes())?;

        let mut graph_rec = GraphRecord {
            schema: "farmd/graph-record/v1".into(),
            id: graph_id.clone(),
            sequence: graph_seq,
            submitter: self.cfg.submitter.clone(),
            idempotency_key: manifest.idempotency_key.clone(),
            body_sha256: graph_body_sha,
            submitted_ms: now,
            dag_cluster: None,
            dag_file: dag_file.display().to_string(),
            nodes: links,
            submit_error: None,
        };
        self.save_graph(&graph_rec)?;

        match self.condor_submit_dag(&dag_dir, &dag_file) {
            SubmitOutcome::Submitted(cluster, _) => {
                graph_rec.dag_cluster = Some(cluster);
                self.save_graph(&graph_rec)?;
                Ok(json!({
                    "schema": "farmd/graph-submit/v1",
                    "graph": graph_rec,
                    "duplicate": false,
                }))
            }
            SubmitOutcome::NotStarted(why) | SubmitOutcome::Unconfirmed(why) => {
                graph_rec.submit_error = Some(why.clone());
                self.save_graph(&graph_rec)?;
                Err(format!(
                    "scheduler-submit-unconfirmed: {graph_id} is recorded but condor_submit_dag did not name a cluster: {why}"
                ))
            }
        }
    }
    fn graph_status(&self, graph_id: &str) -> Result<Value, String> {
        let graphs = self.graph_records()?;
        let g = graphs
            .into_iter()
            .find(|g| g.id == graph_id && g.submitter == self.cfg.submitter)
            .ok_or_else(|| format!("unknown-graph: {graph_id}"))?;
        let node_job_ids: std::collections::BTreeSet<&str> =
            g.nodes.iter().map(|n| n.job_id.as_str()).collect();
        let snapshot = self.records()?;
        let active: Vec<&Record> = snapshot
            .iter()
            .filter(|r| node_job_ids.contains(r.job.id.as_str()) && !r.job.terminal())
            .collect();
        let fetched = if active.is_empty() {
            ScheddAds::default()
        } else {
            self.fetch_ads(&active)?
        };
        let _lock = self.lock()?;
        let mut records = self.records()?;
        for rec in &mut records {
            if node_job_ids.contains(rec.job.id.as_str()) && !rec.job.terminal() {
                let _ = self.reconcile(rec, &fetched)?;
            }
        }
        drop(_lock);
        let job_states: BTreeMap<String, String> = records
            .into_iter()
            .map(|r| (r.job.id, r.job.state))
            .collect();
        let resolved = crate::dag::resolve_dag_node_states(&g.nodes, &job_states);
        let nodes: Vec<Value> = g
            .nodes
            .iter()
            .map(|link| {
                let st = resolved.get(&link.node);
                json!({
                    "node": link.node,
                    "job_id": link.job_id,
                    "parents": link.parents,
                    "state": st.map_or("waiting", |s| s.state.as_str()),
                    "reason": st.map_or("waiting", |s| s.reason.as_str()),
                })
            })
            .collect();
        Ok(json!({
            "schema": "farmd/graph-status/v1",
            "id": g.id,
            "idempotency_key": g.idempotency_key,
            "dag_cluster": g.dag_cluster,
            "dag_file": g.dag_file,
            "nodes": nodes,
        }))
    }
}

type ReconciledRow = (Record, String, Option<(String, u64, u64)>);

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct GraphRecord {
    schema: String,
    id: String,
    sequence: u64,
    submitter: String,
    idempotency_key: String,
    body_sha256: String,
    submitted_ms: u64,
    dag_cluster: Option<u64>,
    dag_file: String,
    nodes: Vec<crate::dag::GraphNodeLink>,
    #[serde(default)]
    submit_error: Option<String>,
}

impl HtCondorScheduler {
    fn graphs_dir(&self) -> PathBuf {
        self.cfg.state_dir.join("graphs")
    }

    fn save_graph(&self, g: &GraphRecord) -> Result<(), String> {
        let dir = self.graphs_dir();
        std::fs::create_dir_all(&dir).map_err(|e| format!("graphs dir: {e}"))?;
        let path = dir.join(format!("{}.json", g.id));
        atomic_write(&path, serde_json::to_string_pretty(g).unwrap().as_bytes())
    }

    fn graph_records(&self) -> Result<Vec<GraphRecord>, String> {
        let dir = self.graphs_dir();
        let Ok(entries) = std::fs::read_dir(&dir) else {
            return Ok(Vec::new());
        };
        let mut out = Vec::new();
        for entry in entries.flatten() {
            let p = entry.path();
            if !p.is_file() || p.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            let bytes =
                std::fs::read(&p).map_err(|e| format!("graph record {}: {e}", p.display()))?;
            let rec: GraphRecord = serde_json::from_slice(&bytes)
                .map_err(|e| format!("corrupt-record: graph {}: {e}", p.display()))?;
            out.push(rec);
        }
        out.sort_by_key(|g| g.sequence);
        Ok(out)
    }

    fn condor_submit_dag(&self, dag_dir: &Path, dag_file: &Path) -> SubmitOutcome {
        // `condor_submit_dag` does not accept `-name <schedd>` in HTCondor 26:
        // when targeting a remote/containerized schedd (`self.cfg.schedd.is_some()`),
        // generate `<dag>.condor.sub` with `-f -no_submit`, strip submitter-local
        // environment overrides that would break DAGMan inside the schedd container,
        // and submit via `condor_submit -name <schedd>`.
        let submitted = if self.cfg.schedd.is_some() {
            let gen_args = vec![
                "-f".to_string(),
                "-no_submit".to_string(),
                dag_file.to_string_lossy().into_owned(),
            ];
            match self.tool_within(
                "condor_submit_dag",
                &gen_args,
                Some(dag_dir),
                Duration::from_secs(self.cfg.command_timeout_secs),
            ) {
                Err(e) if !e.spawned => return SubmitOutcome::NotStarted(e.message),
                Err(e) => return SubmitOutcome::Unconfirmed(e.message),
                Ok((false, out, err)) => {
                    let why = truncate_str(&clean_text(format!("{out} {err}").trim()), 500);
                    return SubmitOutcome::NotStarted(format!(
                        "condor_submit_dag -no_submit failed: {why}"
                    ));
                }
                Ok((true, _, _)) => {}
            }
            let mut sub_os = dag_file.as_os_str().to_os_string();
            sub_os.push(".condor.sub");
            let sub_path = PathBuf::from(sub_os);
            if let Ok(raw) = std::fs::read_to_string(&sub_path) {
                let cleaned = sanitize_remote_dag_sub(&raw);
                let _ = std::fs::write(&sub_path, cleaned);
            }
            let mut sub_args = self.schedd_args();
            sub_args.push(sub_path.to_string_lossy().into_owned());
            self.tool_within(
                "condor_submit",
                &sub_args,
                Some(dag_dir),
                Duration::from_secs(self.cfg.command_timeout_secs),
            )
        } else {
            let args = vec![dag_file.to_string_lossy().into_owned()];
            self.tool_within(
                "condor_submit_dag",
                &args,
                Some(dag_dir),
                Duration::from_secs(self.cfg.command_timeout_secs),
            )
        };
        match submitted {
            Err(e) if !e.spawned => SubmitOutcome::NotStarted(e.message),
            Err(e) => SubmitOutcome::Unconfirmed(e.message),
            Ok((ok, out, err)) => {
                // Parse either "1 job(s) submitted to cluster 42." or terse "42.0".
                let cluster = ok.then(|| {
                    if let Some(after) = out.split("submitted to cluster ").nth(1) {
                        after
                            .chars()
                            .take_while(|c| c.is_ascii_digit())
                            .collect::<String>()
                            .parse::<u64>()
                            .ok()
                            .filter(|c| *c > 0)
                    } else {
                        out.split(|c: char| !c.is_ascii_digit() && c != '.')
                            .find_map(|t| {
                                let (c, _) = t.split_once('.')?;
                                c.parse::<u64>().ok().filter(|n| *n > 0)
                            })
                    }
                });
                match cluster.flatten() {
                    Some(c) => SubmitOutcome::Submitted(c, 0),
                    None => {
                        let why = truncate_str(&clean_text(format!("{out} {err}").trim()), 500);
                        SubmitOutcome::Unconfirmed(if why.trim().is_empty() {
                            "condor_submit_dag did not report a cluster id".into()
                        } else {
                            why
                        })
                    }
                }
            }
        }
    }

    fn apply_graph_states_to_reconciled(&self, reconciled: &mut [ReconciledRow]) {
        let Ok(graphs) = self.graph_records() else {
            return;
        };
        if graphs.is_empty() {
            return;
        }
        let job_states: BTreeMap<String, String> = reconciled
            .iter()
            .map(|(r, _, _)| (r.job.id.clone(), r.job.state.clone()))
            .collect();
        let mut overrides: BTreeMap<String, (String, String)> = BTreeMap::new();
        for g in &graphs {
            let resolved = crate::dag::resolve_dag_node_states(&g.nodes, &job_states);
            for link in &g.nodes {
                if let Some(st) = resolved.get(&link.node) {
                    if matches!(st.state.as_str(), "waiting" | "blocked") {
                        overrides
                            .insert(link.job_id.clone(), (st.state.clone(), st.reason.clone()));
                    }
                }
            }
        }
        for (rec, explain, _) in reconciled.iter_mut() {
            if let Some((st, reason)) = overrides.get(&rec.job.id) {
                if !matches!(
                    rec.job.state.as_str(),
                    "running" | "succeeded" | "failed" | "could_not_run" | "cancelled" | "aborted"
                ) {
                    rec.job.state = st.clone();
                    if st == "blocked" {
                        rec.job.result_reason = Some(reason.clone());
                    }
                    *explain = reason.clone();
                }
            }
        }
    }
}

fn elapsed_ms(at: Instant) -> u64 {
    u64::try_from(at.elapsed().as_millis()).unwrap_or(u64::MAX)
}

/// The reference worker's bounded setup suffix, from the same typed
/// figures, with the base truncated first so the bound can't cut the
/// timings off. One vocabulary for both backends, since a reader
/// shouldn't have to know which one ran the job.
fn reason_with_timings(reason: &str, timings: &Option<AttemptTimings>) -> String {
    match timings {
        Some(t) => format!(
            "{}; setup cache={} bytes={} fetch={}ms hash={}ms clone={}ms checkout={}ms verify={}ms",
            truncate_str(reason, 3800),
            t.cache,
            t.bundle_bytes,
            t.fetch_ms,
            t.hash_ms,
            t.clone_ms,
            t.checkout_ms,
            t.verify_ms
        ),
        None => reason.to_string(),
    }
}

use crate::WRAPPER_SIGNALLED as SIGNALLED;
extern "C" fn on_signal(_: i32) {
    SIGNALLED.store(true, Ordering::SeqCst);
}

/// This start's generation from the starter's `.job.ad`, or zero
/// when the count can't be proven.
pub(crate) fn job_generation(scratch: &Path) -> u64 {
    read_cap(&scratch.join(".job.ad"), 1 << 20)
        .filter(|b| b.len() <= 1 << 20)
        .map(|b| String::from_utf8_lossy(&b).into_owned())
        .and_then(|t| {
            let mut v = t.lines().filter_map(|l| {
                let (k, val) = l.split_once('=')?;
                (k.trim() == "NumJobStarts").then(|| val.trim().parse::<u64>().ok())
            });
            match (v.next(), v.next()) {
                (Some(Some(prior)), None) => prior.checked_add(1),
                _ => None,
            }
        })
        .unwrap_or(0)
}

/// The transfer, parsed once with the wrapper's shape. The launcher
/// calls this before reclaim, declaration, or a cgroup, and the
/// wrapper calls it again as a second process; neither reads a
/// `Value` with defaults, because a missing quota or a garbage
/// placement isn't a zero or a foreground job.
pub(crate) fn read_transfer(scratch: &Path) -> Result<Transfer, String> {
    let envelope = read_cap(&scratch.join("farmd-job.json"), 1 << 20)
        .filter(|b| b.len() <= 1 << 20)
        .ok_or("farmd-job.json: missing or over 1 MiB")?;
    let transfer: Transfer =
        serde_json::from_slice(&envelope).map_err(|e| format!("farmd-job.json: {e}"))?;
    if transfer.schema != TRANSFER_SCHEMA {
        return Err(format!("bad-transfer: schema {:?}", transfer.schema));
    }
    validate_job(&transfer.job)?;
    Ok(transfer)
}

/// Whether a parseable transfer may start at this generation. Kept
/// apart from the parse, because the wrapper owes a written
/// `could_not_run` for these and an early error for the rest.
pub(crate) fn validate_transfer_start(t: &Transfer, generation: u64) -> Result<(), String> {
    let (transfer, job) = (t, &t.job);
    // The envelope is not farmd-authenticated (pool WRITE policy is,
    // see HTCONDOR.md), so its caps and shape are re-bounded here:
    // an unbounded quota must not size this box's RAM, and only a
    // fresh queued record is a job at all.
    if job.state != "queued"
        || !job.attempts.is_empty()
        || job.cancel_requested
        || !(1..=BLOB_CAP).contains(&transfer.upload_quota_bytes)
        || !(1..=64).contains(&transfer.upload_quota_files)
        || transfer
            .max_starts
            .is_some_and(|n| !(1..=job.spec.max_attempts).contains(&n))
        // A pin spelled unlike a claim, or one on background work,
        // is a broken envelope rather than a mismatch: giving it
        // back would hold nodes for a claim no publisher produced.
        || !expected_claim_ok(job, transfer.expected_manifest_claim.as_ref())
    {
        return Err(format!(
            "bad-transfer: state {} attempts {} upload quota {} bytes {} files max_starts {:?} max_attempts {} expected_manifest_claim {:?} placement {} class {}",
            job.state,
            job.attempts.len(),
            transfer.upload_quota_bytes,
            transfer.upload_quota_files,
            transfer.max_starts,
            job.spec.max_attempts,
            transfer.expected_manifest_claim,
            job.spec.placement,
            job.spec.class
        ));
    }
    if generation == 0 {
        return Err(
            "job-starts-unknown: .job.ad has no single NumJobStarts count of prior starts; nothing runs".into(),
        );
    }
    // The epoch's remaining starts, not a fresh max_attempts: this is
    // the same allowance the submit file's max_retries and
    // periodic_remove carry, judged again here because a
    // periodic-remove race can still hand this box an extra start.
    let max_starts = transfer.max_starts.unwrap_or(job.spec.max_attempts);
    if generation > max_starts {
        return Err(format!(
            "attempts-exhausted: start {}, max_starts {} of max_attempts {}; nothing runs",
            generation, max_starts, job.spec.max_attempts
        ));
    }
    Ok(())
}

/// One pinned claim against what this box derived, as the typed
/// giveback and its human sentence. `None` is agreement whole --
/// mode, leased, fingerprint, and image digest, never the
/// fingerprint alone -- and an absent derivation is its own
/// answer, with the reason there isn't one kept in the sentence
/// rather than a claim spelled with empty hashes. Both tokens go
/// through [`manifest_token`], the cron's one encoder, so the
/// reason names the claim in the spelling the ad carried.
fn claim_mismatch(
    profile: &str,
    expected: &ManifestAd,
    observed: Result<ManifestAd, String>,
) -> Option<(Giveback, String)> {
    let (observed, derived) = match observed {
        Ok(claim) if claim == *expected => return None,
        Ok(claim) => {
            let token = manifest_token(profile, &claim);
            (Some(claim), token)
        }
        Err(why) => (
            None,
            format!("none ({})", truncate_str(&clean_text(&why), 600)),
        ),
    };
    Some((
        Giveback {
            kind: GivebackKind::ManifestClaimMismatch,
            observed,
        },
        format!(
            "manifest-claim-mismatch: expected {}, this box re-derived {derived}; nothing spawned",
            manifest_token(profile, expected)
        ),
    ))
}

/// The claim this box can prove for a pinned job, re-derived from
/// a config the caller already loaded. The publisher's terms, in
/// its order: a profile that's gone, a scheduler refusal the
/// reference producer happily fingerprints (a device, a governor
/// outside disposable proof, a cpuset), then the producer itself
/// through `resolve` -- production is always
/// [`crate::manifest::manifest_claim`], and the launcher passes
/// the resolver its manifest thread already names so a fixture
/// needs no real runtime. An unpinned job resolves nothing at
/// all, which is what keeps ordinary work paying no runtime call
/// for a claim nobody pinned.
pub(crate) fn manifest_mismatch(
    cfg: &worker::WorkerConfig,
    transfer: &Transfer,
    resolve: &dyn Fn(&worker::WorkerConfig, &str) -> Result<ManifestAd, String>,
) -> Option<(Giveback, String)> {
    let expected = transfer.expected_manifest_claim.as_ref()?;
    let name = &transfer.job.spec.profile;
    let observed = match cfg.profiles.get(name) {
        None => Err(format!("profile-absent: {name} is not configured here")),
        Some(profile) => {
            match scheduler_manifest_refusal(cfg, name, profile, disposable_governed_proof()) {
                Some(why) => Err(why),
                None => resolve(cfg, name).and_then(|claim| {
                    claim.valid().then_some(claim).ok_or_else(|| {
                        "manifest-claim-invalid: the producer returned a claim no reader may keep"
                            .to_string()
                    })
                }),
            }
        }
    };
    claim_mismatch(name, expected, observed)
}

/// A pinned job on a box whose config won't load at all. There's
/// no config to re-derive from, which is the claim gone in its
/// plainest form -- an operator edit inside the freshness window
/// shouldn't spend the attempt the stale ad bought. Callers judge
/// the envelope and the start first, so a broken transfer or an
/// extra start still refuses by its own name.
pub(crate) fn manifest_unavailable(transfer: &Transfer, why: &str) -> Option<(Giveback, String)> {
    let expected = transfer.expected_manifest_claim.as_ref()?;
    claim_mismatch(
        &transfer.job.spec.profile,
        expected,
        Err(format!("the worker config won't load: {why}")),
    )
}

impl HtCondorScheduler {
    /// Resolve and stage CAS `artifact_inputs` for one DAGMan child node before
    /// its job submits (`SCRIPT PRE`). Reconciles parent jobs first, verifies
    /// every required artifact's SHA-256 against `cas/objects/<sha256>`, copies
    /// the verified bytes into the child spool (`farmd-art-<i>.bin`), persists
    /// `resolved_artifact_inputs`, and rewrites `farmd-job.json` + `job.sub`.
    /// Fails closed (non-zero exit -> DAGMan blocks the child) if any required
    /// parent output is missing or mismatched.
    pub fn dag_stage(&self, graph_id: &str, node_name: &str) -> Result<Value, String> {
        let graphs = self.graph_records()?;
        let g = graphs
            .into_iter()
            .find(|g| g.id == graph_id && g.submitter == self.cfg.submitter)
            .ok_or_else(|| format!("unknown-graph: {graph_id}"))?;
        let link = g
            .nodes
            .iter()
            .find(|n| n.node == node_name)
            .ok_or_else(|| format!("unknown-graph-node: {graph_id}/{node_name}"))?;
        if link.artifact_inputs.is_empty() {
            return Ok(json!({"graph_id": graph_id, "node": node_name, "staged": 0}));
        }
        let parent_job_ids: BTreeMap<&str, &str> = g
            .nodes
            .iter()
            .map(|n| (n.node.as_str(), n.job_id.as_str()))
            .collect();
        // Reconcile any non-terminal parent jobs so their outputs promote into CAS.
        let snapshot = self.records()?;
        let parent_set: std::collections::BTreeSet<&str> = link
            .parents
            .iter()
            .filter_map(|p| parent_job_ids.get(p.as_str()).copied())
            .collect();
        let active_parents: Vec<&Record> = snapshot
            .iter()
            .filter(|r| parent_set.contains(r.job.id.as_str()) && !r.job.terminal())
            .collect();
        let fetched = if active_parents.is_empty() {
            ScheddAds::default()
        } else {
            self.fetch_ads(&active_parents)?
        };
        let _lock = self.lock()?;
        let mut records = self.records()?;
        for rec in &mut records {
            if parent_set.contains(rec.job.id.as_str()) && !rec.job.terminal() {
                let _ = self.reconcile(rec, &fetched)?;
            }
        }
        let by_id: BTreeMap<String, Job> = records
            .iter()
            .map(|r| (r.job.id.clone(), r.job.clone()))
            .collect();
        let mut resolved = Vec::with_capacity(link.artifact_inputs.len());
        let spool = self.spool(&link.job_id);
        std::fs::create_dir_all(&spool).map_err(|e| format!("dag-stage spool: {e}"))?;
        for art in &link.artifact_inputs {
            let (sha, bytes_len, from_job_id) = match (&art.from_node, &art.output) {
                (Some(pnode), Some(out_name)) => {
                    let pid = parent_job_ids
                        .get(pnode.as_str())
                        .ok_or_else(|| format!("missing-parent-node: {pnode}"))?;
                    let pjob = by_id
                        .get(*pid)
                        .ok_or_else(|| format!("missing-parent-job: {pid}"))?;
                    if pjob.state != "succeeded" {
                        return Err(format!(
                            "parent-not-succeeded: {pnode} ({pid}) is {}",
                            pjob.state
                        ));
                    }
                    let found = pjob.artifacts.iter().find(|a| a.path == *out_name);
                    match found {
                        Some(a) => {
                            if let Some(pinned) = &art.sha256 {
                                if pinned != &a.sha256 {
                                    return Err(format!(
                                        "artifact-digest-mismatch: {pnode}/{out_name} expected {pinned}, got {}",
                                        a.sha256
                                    ));
                                }
                            }
                            (a.sha256.clone(), Some(a.bytes), Some((*pid).to_string()))
                        }
                        None if !art.required => continue,
                        None => {
                            return Err(format!(
                                "missing-parent-artifact: {pnode} ({pid}) did not produce {out_name:?}"
                            ));
                        }
                    }
                }
                _ => {
                    let Some(pinned) = &art.sha256 else {
                        if !art.required {
                            continue;
                        }
                        return Err(format!(
                            "missing-artifact-source: {} has neither from_node/output nor sha256",
                            art.mount_as
                        ));
                    };
                    (pinned.clone(), None, None)
                }
            };
            let blob_key = crate::dag::opaque_blob_key(&sha)?;
            let cas_path = self.cfg.state_dir.join("cas/objects").join(&sha);
            let raw = std::fs::read(&cas_path)
                .map_err(|e| format!("cas-object-missing: {sha} ({}): {e}", art.mount_as))?;
            if sha256_hex(&raw) != sha {
                return Err(format!(
                    "cas-object-corrupt: {sha} hashed to {}",
                    sha256_hex(&raw)
                ));
            }
            let idx = resolved.len();
            atomic_write(&spool.join(format!("farmd-art-{idx}.bin")), &raw)?;
            resolved.push(ResolvedArtifactInput {
                from_node: art.from_node.clone(),
                from_job_id,
                output: art.output.clone(),
                mount_as: art.mount_as.clone(),
                sha256: sha,
                blob_key,
                bytes: bytes_len.or(Some(raw.len() as u64)),
                peer_worker_id: None,
                peer_net_zone: None,
                peer_url: None,
                peer_token: None,
                peer_token_expires_unix_secs: None,
                presigned_url: art.presigned_url.clone(),
            });
        }
        let mut child_rec = self.find(records, &link.job_id)?;
        child_rec.job.resolved_artifact_inputs = resolved;
        self.save(&child_rec)?;
        let _ = self.write_spool(&child_rec, &[])?;
        Ok(json!({
            "graph_id": graph_id,
            "node": node_name,
            "job_id": link.job_id,
            "staged": child_rec.job.resolved_artifact_inputs.len(),
        }))
    }
}

/// This box's own config, judged before anything is displaced. The
/// launcher holds the same fresh config the wrapper will, so a tier,
/// veto, profile, label, or executor refusal shouldn't wait until
/// background work has already been reclaimed for it.
pub(crate) fn wrapper_admission<'a>(
    cfg: &'a worker::WorkerConfig,
    job: &Job,
) -> Result<std::borrow::Cow<'a, worker::Profile>, String> {
    if !tier_admits(&job.spec.classification, cfg.data_tier.as_deref())
        || job.spec.classification == "undecided"
    {
        // A drift backstop, not the gate: Requirements and START
        // judged this before the starter moved a byte, and by here
        // the bytes have travelled. It still runs nothing.
        return Err(format!(
            "data-tier-refused: {} content may not run on a {} worker; the bilateral match should never have sent it here",
            job.spec.classification,
            cfg.data_tier.as_deref().unwrap_or("tierless")
        ));
    }
    if job.spec.resources.exclusive {
        // Submit refuses this too, but a hand-edited transfer meets
        // the same name here rather than running alone.
        return Err("backend-unsupported-exclusive: whole-worker jobs have no partitionable-slot expression in this cut".into());
    }
    if cfg.veto_file.as_ref().is_some_and(|v| v.exists()) {
        return Err("vetoed: the local veto file exists".into());
    }
    // Ads are claims and config changes after matching: every term is
    // rechecked here, against this box's own config.
    let is_generic_oci = job.spec.profile == shared::GENERIC_OCI_PROFILE;
    let profile: std::borrow::Cow<'a, worker::Profile> = if is_generic_oci {
        let p = worker::synthesize_oci_profile(cfg, job)?
            .ok_or_else(|| "podman-oci runner not configured on this worker".to_string())?;
        std::borrow::Cow::Owned(p)
    } else {
        std::borrow::Cow::Borrowed(cfg.profiles.get(&job.spec.profile).ok_or_else(|| {
            format!(
                "profile-absent: {} is not configured here",
                job.spec.profile
            )
        })?)
    };
    if !is_generic_oci && !profile.executor.devices.is_empty() {
        return Err(format!(
            "device-scheduler-unproven: profile {} grants a device; cooperation is assumed, but no device grant is proven there",
            job.spec.profile
        ));
    }
    if profile.executor.identity.is_some() || profile.executor.build_mount {
        return Err(format!(
            "identity-scheduler-unproven: profile {} names a subordinate identity or a writable /build; cooperation is assumed, but neither is proven in its wrapper",
            job.spec.profile
        ));
    }
    if !profile.executor.empty_mounts.is_empty() {
        return Err(format!(
            "empty-mount-scheduler-unproven: profile {} names an empty mount; cooperation is assumed, but an empty tmpfs isn't proven in this wrapper",
            job.spec.profile
        ));
    }
    // Before seccomp, as in the attributes: delegation requires it.
    if profile.executor.delegated_cgroup {
        return Err(format!("delegated-cgroup-scheduler-unproven: profile {} names a delegated payload cgroup; cooperation is assumed, but this backend hasn't got the governed job root delegation needs, and nested cgroups aren't proven in this wrapper", job.spec.profile));
    }
    if profile.executor.seccomp == "unconfined" {
        return Err(format!("seccomp-scheduler-unproven: profile {} names unconfined seccomp; cooperation is assumed, but dropping a syscall filter isn't proven in this wrapper", job.spec.profile));
    }
    if profile.executor.unmask_proc {
        return Err(format!("unmask-scheduler-unproven: profile {} names unmasked /proc; cooperation is assumed, but unmasking /proc isn't proven in this wrapper", job.spec.profile));
    }
    if profile.executor.systempaths_unconfined {
        return Err(format!("systempaths-scheduler-unproven: profile {} names unconfined system paths; cooperation is assumed, but that is not proven in this wrapper", job.spec.profile));
    }
    if profile.executor.wall_timeout_only() {
        return Err(format!("limits-scheduler-unproven: profile {} names wall-timeout-only; the scheduler's own cgroup is the bound this backend leans on, and an uncapped container isn't proven in this wrapper", job.spec.profile));
    }
    // After the profile's own refusals, deliberately: an identity
    // requires a governor, so checking the governor first would make
    // the identity refusal above unreachable and report the wrong
    // name for the shape the operator actually configured.
    if cfg.governor.is_some()
        && std::env::var("FARMD_GOVERNED_CONDOR_PROOF").as_deref() != Ok("disposable")
    {
        return Err("governor-scheduler-unproven: the landed governor admits for the reference worker; startd START-policy integration is a named gap, so a governed box runs no HTCondor job".into());
    }
    if cfg.submitter_limits.contains_key(&job.submitter) {
        return Err(format!("submitter-limits-scheduler-unproven: {} has limits here, and this backend can't count one submitter's running jobs", job.submitter));
    }
    let r = &job.spec.resources;
    if (!cfg.allowed_submitters.is_empty() && !cfg.allowed_submitters.contains(&job.submitter))
        || !profile.classes.contains(&job.spec.class)
        || !profile.placements.iter().any(|x| {
            x == if job.spec.background() {
                "background"
            } else {
                "foreground"
            }
        })
        || profile.network != job.spec.network
        || !job.spec.requirements.iter().all(|l| cfg.labels.contains(l))
        || r.millicores() > cfg.millicores()
        || r.memory_bytes > cfg.memory_bytes
        || r.disk_bytes > cfg.disk_bytes
    {
        return Err(format!(
            "admission-refused: profile {} class {} network {} needs {} millicores {} memory_bytes {} disk_bytes labels {:?}; this box configures classes {:?} network {} {} millicores",
            job.spec.profile, job.spec.class, job.spec.network, r.millicores(),
            r.memory_bytes, r.disk_bytes, job.spec.requirements, profile.classes,
            profile.network, cfg.millicores()
        ));
    }
    if profile.cpuset {
        return Err("cpuset-scheduler-unproven: no allocated CPU set reaches the wrapper in this cut; quota and thread caps only".into());
    }
    Ok(profile)
}

/// A launcher refusal, answered exactly as a wrapper admission
/// refusal is: a written `could_not_run` result, its log, and an
/// empty upload, so the schedd retries instead of holding the job
/// for a missing declared output. A scratch whose envelope won't
/// parse gets the three files and no invented record.
pub(crate) fn refuse_scratch(scratch: &Path, node: &str, reason: &str) -> i32 {
    write_refusal(scratch, node, reason, None)
}

/// The launcher's typed giveback, in the same written shape: the
/// exit is 0 rather than 75, for the wrapper's reason -- ending
/// the cluster is what hands the hold and the new epoch to the
/// coordinator, where 75 would let `max_retries` rematch the stale
/// ad inside the cluster. Custody is the caller's to judge first,
/// from the state it owns, since this writes the attempt-free
/// field exactly as given.
pub(crate) fn giveback_scratch(
    scratch: &Path,
    node: &str,
    reason: &str,
    giveback: Giveback,
) -> i32 {
    write_refusal(scratch, node, reason, Some(giveback))
}

fn write_refusal(scratch: &Path, node: &str, reason: &str, giveback: Option<Giveback>) -> i32 {
    if !scratch.is_dir() {
        return COULD_NOT_RUN_EXIT;
    }
    let reason = truncate_str(&clean_text(reason), 4000);
    let _ = atomic_write(
        &scratch.join("farmd-job.log"),
        format!("[farmd could-not-run] {reason}\n").as_bytes(),
    );
    let _ = atomic_write(&scratch.join("farmd-upload.bin"), b"");
    let transfer = read_transfer(scratch).ok();
    match transfer {
        Some(t) => {
            let result = WrapperResult {
                schema: RESULT_SCHEMA.into(),
                job_id: t.job.id.clone(),
                generation: job_generation(scratch),
                worker: node.into(),
                outcome: "could_not_run".into(),
                reason,
                exit_code: None,
                missing_outputs: t.job.spec.outputs.clone(),
                upload: None,
                log_truncated: false,
                timings: None,
                giveback,
            };
            let _ = atomic_write(
                &scratch.join("farmd-result.json"),
                serde_json::to_string_pretty(&result).unwrap().as_bytes(),
            );
            wrapper_exit(&result)
        }
        None => {
            // Nothing spawned, said explicitly, as an early wrapper
            // error says it: an empty result alone looks exactly like
            // a panic inside custody.
            let _ = atomic_write(&scratch.join("farmd-nothing-spawned"), b"");
            let _ = atomic_write(&scratch.join("farmd-result.json"), b"");
            1
        }
    }
}

/// Custody in doubt takes back the attempt an attempt-free result
/// was about to keep. The launcher calls this from state it owns --
/// a retained container record, spawn risk nobody cleared, a job
/// cgroup that won't empty -- never from result text, which is
/// exactly why the result's own words can't decide it: a giveback
/// written beside a record an earlier crash retained carries no
/// custody text at all. Only the two attempt-free shapes are
/// rewritten, through `refuse_scratch` with the custody sentence
/// first (so a reclaim stops reading as one, too) and the wrapper's
/// reason kept after it. A job that ran keeps its result and its
/// upload, and an ordinary could-not-run keeps its timings, since
/// both already spend the attempt custody is protecting.
/// `None` means nothing here needed rewriting.
pub(crate) fn custody_refusal(scratch: &Path, node: &str, custody: &str) -> Option<i32> {
    let r: WrapperResult = read_cap(&scratch.join("farmd-result.json"), 256 * 1024)
        .filter(|b| b.len() <= 256 * 1024)
        .and_then(|b| serde_json::from_slice(&b).ok())?;
    if r.outcome != "could_not_run"
        || (r.giveback.is_none() && !r.reason.starts_with("background-reclaim:"))
    {
        return None;
    }
    Some(refuse_scratch(
        scratch,
        node,
        &format!("{custody}; {}", r.reason),
    ))
}

/// The execute-side wrapper (`USER_JOB_WRAPPER`). HTCondor hands it
/// the transferred executable and arguments; both are ignored — the
/// job envelope names a profile, and the profile's argv, image, and
/// network come only from this box's worker config. Always leaves a
/// result, a log, and an upload file (possibly empty) for transfer.
/// The outcome is farmd's record; the exit code is only the retry
/// bit (#3068 htcondor-setup-retry): 75 for an
/// ordinary written `could_not_run`, 0 for a typed giveback (the
/// coordinator resubmits it under a hold, so Condor mustn't restart
/// it hot inside the cluster), a job that ran, or an abort, and
/// the caller's 1 for an early error that could write no result --
/// which still leaves the three declared files, because a missing
/// declared output holds the job instead of retrying it (manual,
/// file transfer). A signal (cancel/vacate) stops the recorded
/// container or proven process group before answering.
pub fn wrapper(worker_config: &Path, node: &str) -> Result<i32, String> {
    // Captured before the inner wrapper stands elsewhere, or early
    // errors would leave their declared files in /.
    let scratch = std::env::current_dir().ok();
    wrapper_inner(worker_config, node).inspect_err(|e| {
        if let Some(scratch) = &scratch {
            // Nothing spawned, said explicitly: an empty result alone
            // looks exactly like a panic inside custody, and the
            // launcher must free one and hold the other.
            let _ = atomic_write(&scratch.join("farmd-nothing-spawned"), b"");
            for (f, bytes) in [
                ("farmd-result.json", Vec::new()),
                ("farmd-upload.bin", Vec::new()),
                (
                    "farmd-job.log",
                    format!(
                        "[farmd could-not-run] {}\n",
                        truncate_str(&clean_text(e), 4000)
                    )
                    .into_bytes(),
                ),
            ] {
                if !scratch.join(f).exists() {
                    let _ = atomic_write(&scratch.join(f), &bytes);
                }
            }
        }
    })
}

fn wrapper_inner(worker_config: &Path, node: &str) -> Result<i32, String> {
    // Before setup, not before spawn: a TERM during materialisation
    // should be a recorded refusal, not a default kill beside a git
    // child still writing to a scratch being deleted.
    unsafe {
        libc::signal(libc::SIGTERM, on_signal as *const () as usize);
        libc::signal(libc::SIGINT, on_signal as *const () as usize);
    }
    if !safe_id(node) {
        return Err(format!("bad-id: node {node:?} must be a safe id"));
    }
    let scratch = std::env::current_dir().map_err(|e| e.to_string())?;
    // The starter deletes the scratch on eviction, and a wrapper
    // standing in it can't even spawn Podman to prove custody
    // ("error getting current working directory", live). Every path
    // below is absolute, so stand somewhere that stays.
    let _ = std::env::set_current_dir("/");
    // Fail closed (0 = unknown): the starts count IS the max_attempts
    // bound, so a missing/malformed/ambiguous .job.ad must run
    // nothing, never default to generation 1. The count itself is
    // of starts already ended -- the starter's .job.ad says 0 on the
    // first start, 1 on the second, 2 on the third (captured live
    // on HTCondor 26.1.0 and 25.0.15 alike; no version changed it,
    // the 25.0.15 demo merely defaulted) -- so this start is the
    // proven prior count plus one, and zero is evidence, not a gap.
    let generation = job_generation(&scratch);
    let transfer = read_transfer(&scratch)?;
    let (job, cap) = (&transfer.job, transfer.log_cap_bytes.clamp(1, 64 << 20));
    let mut result = WrapperResult {
        schema: RESULT_SCHEMA.into(),
        job_id: job.id.clone(),
        generation,
        worker: node.to_string(),
        outcome: "could_not_run".into(),
        reason: String::new(),
        exit_code: None,
        missing_outputs: job.spec.outputs.clone(),
        upload: None,
        log_truncated: false,
        timings: None,
        giveback: None,
    };
    let answer = |result: &WrapperResult, scratch: &Path| -> Result<(), String> {
        // atomic_write renames over any symlink a job planted in
        // the scratch, where a plain write would follow it.
        if !scratch.join("farmd-job.log").exists() {
            let _ = atomic_write(&scratch.join("farmd-job.log"), b"");
        }
        if !scratch.join("farmd-upload.bin").exists() {
            let _ = atomic_write(&scratch.join("farmd-upload.bin"), b"");
        }
        atomic_write(
            &scratch.join("farmd-result.json"),
            serde_json::to_string_pretty(result).unwrap().as_bytes(),
        )
    };
    let run = wrapper_run(worker_config, &scratch, &transfer, cap, &mut result);
    if let Err(e) = run {
        // Setup and admission refusals are could-not-run, in the log
        // as well as the record, as on the reference worker. Timings
        // already measured stay in the result either way: setup ran,
        // whatever failed after it.
        result.outcome = "could_not_run".into();
        result.reason = truncate_str(&clean_text(&e), 4000);
        result.reason = reason_with_timings(&result.reason, &result.timings);
        let _ = atomic_write(
            &scratch.join("farmd-job.log"),
            format!("[farmd could-not-run] {}\n", result.reason).as_bytes(),
        );
        let _ = atomic_write(&scratch.join("farmd-upload.bin"), b"");
    } else {
        result.reason = reason_with_timings(&result.reason, &result.timings);
    }
    answer(&result, &scratch)?;
    Ok(wrapper_exit(&result))
}

/// The wrapper's exit code for a written result. An ordinary
/// could-not-run is 75, so the same cluster restarts while attempts
/// remain and spends one each time. A giveback is 0, deliberately:
/// Condor's `max_retries` counts starts inside a cluster, so a
/// giveback that exited 75 would be rematched hot, possibly to the
/// same stale slot, before the coordinator ever saw the typed field
/// that's supposed to make it attempt-free. Ending the cluster is
/// what hands the decision -- the hold, the ceiling, the new epoch
/// -- to the coordinator, exactly as the launcher's 0 does for a
/// background reclaim. The emitter contract is where as much as
/// what: the authoritative check runs on the wrapper's single
/// config load, immediately before the executor plan -- which
/// writes the container record -- and before spawn risk, so a
/// refusal there has created nothing custody could be in doubt
/// about. A config that won't load, or an admission refusal, meets
/// the same check before it can spend the attempt, since a deleted
/// profile and an edited one are the claim gone too; agreement
/// there leaves the ordinary refusal standing. Anything later
/// that wants an attempt back needs its own reviewed kind, and an
/// image deleted between the check and the plan's own preflight is
/// an ordinary setup refusal. The launcher still rewrites a
/// giveback it finds beside custody it owns (`custody_refusal`),
/// since a crash can retain a record this start never wrote.
fn wrapper_exit(result: &WrapperResult) -> i32 {
    if result.outcome == "could_not_run" && result.giveback.is_none() {
        COULD_NOT_RUN_EXIT
    } else {
        0
    }
}

/// Put a mismatch on the result as its typed giveback, unless a
/// signal already owns this start. An eviction or a cancel that
/// landed during setup or during the runtime probe isn't a claim
/// disagreement to account, so the caller keeps its ordinary
/// refusal -- or, before the plan, lets the signal check after it
/// answer as it always has.
fn take_giveback(
    result: &mut WrapperResult,
    mismatch: Option<(Giveback, String)>,
) -> Option<String> {
    if SIGNALLED.load(Ordering::SeqCst) {
        return None;
    }
    mismatch.map(|(giveback, why)| {
        result.giveback = Some(giveback);
        why
    })
}

fn wrapper_run(
    worker_config: &Path,
    scratch: &Path,
    transfer: &Transfer,
    cap: u64,
    result: &mut WrapperResult,
) -> Result<(), String> {
    use std::os::unix::process::CommandExt;
    let job = &transfer.job;
    validate_transfer_start(transfer, result.generation)?;
    // The one config load this start judges anything by. Admission,
    // the manifest check before the plan, and the plan's own profile
    // all read `cfg`, so an edit that lands during setup can neither
    // talk the check into a claim the plan won't run nor refuse a
    // job for a profile that changed after this box judged it.
    let cfg = match worker::load_config(worker_config) {
        Ok(cfg) => cfg,
        Err(e) => {
            return Err(take_giveback(result, manifest_unavailable(transfer, &e)).unwrap_or(e))
        }
    };
    let profile = match wrapper_admission(&cfg, job) {
        Ok(profile) => profile,
        // A deleted or grant-edited profile refuses here, before
        // setup, and it's exactly the stale ad the pin exists for.
        // Only a mismatch takes the attempt back, though: a veto, a
        // tier, or a label beside a claim this box still proves
        // whole keeps its ordinary name and its ordinary price.
        Err(e) => {
            return Err(take_giveback(
                result,
                manifest_mismatch(&cfg, transfer, &crate::manifest::manifest_claim),
            )
            .unwrap_or(e))
        }
    };
    let attempt = scratch.join("farmd-attempt");
    let (work, checkout) = (attempt.join("work"), attempt.join("checkout"));
    std::fs::create_dir_all(&work).map_err(|e| e.to_string())?;
    let deadline = Instant::now() + Duration::from_secs(cfg.setup_timeout_secs);
    // Filled as setup goes and kept on the result, failure included,
    // as the reference worker does. Two phases aren't its phases,
    // though: HTCondor transferred the bundle before this wrapper
    // existed, so fetch is reading that file rather than the network,
    // and the cache word is always off because an execute node has no
    // bundle cache. The transfer itself stays unmeasured.
    result.timings = Some(AttemptTimings {
        cache: if job.spec.input.kind == "none" {
            "none".into()
        } else {
            "off".into()
        },
        bundle_bytes: 0,
        fetch_ms: 0,
        hash_ms: 0,
        clone_ms: 0,
        checkout_ms: 0,
        verify_ms: 0,
        run_ms: None,
        collect_ms: None,
        artifact_bytes: None,
    });
    if job.spec.input.kind == "none" {
        std::fs::create_dir_all(&checkout).map_err(|e| e.to_string())?;
    } else {
        let bundle = scratch.join("farmd-input.bundle");
        let at = Instant::now();
        let read = read_cap(&bundle, BLOB_CAP)
            .filter(|b| b.len() as u64 <= BLOB_CAP)
            .ok_or("input bundle: missing or over BLOB_CAP");
        if let Some(t) = result.timings.as_mut() {
            t.fetch_ms = elapsed_ms(at);
        }
        let bytes = read?;
        let at = Instant::now();
        let got = sha256_hex(&bytes);
        if let Some(t) = result.timings.as_mut() {
            t.bundle_bytes = bytes.len() as u64;
            t.hash_ms = elapsed_ms(at);
        }
        if Some(&got) != job.spec.input.blob_sha256.as_ref() {
            return Err(format!(
                "bundle-hash-mismatch: record {:?}, transferred {got}",
                job.spec.input.blob_sha256
            ));
        }
        let (made, git) = match worker::materialise(job, &bundle, &checkout, deadline) {
            Ok(g) => (Ok(()), g),
            Err((e, g)) => (Err(e), g),
        };
        if let Some(t) = result.timings.as_mut() {
            (t.clone_ms, t.checkout_ms, t.verify_ms) =
                (git.clone_ms, git.checkout_ms, git.verify_ms);
        }
        made?;
    }
    // The authority, just before the executor plan. The launcher
    // already judged this claim before displacing anything, but the
    // config and the image store both had the whole admission wait
    // and setup to change in, so the wrapper re-derives the claim
    // from its own single load here and compares the envelope
    // whole. The plan is the first thing that writes a container
    // record, and spawn risk comes after it, so a mismatch here has
    // created nothing custody could be in doubt about; the setup
    // timings measured above stay on the result either way.
    if let Some(why) = take_giveback(
        result,
        manifest_mismatch(&cfg, transfer, &crate::manifest::manifest_claim),
    ) {
        return Err(why);
    }
    let log_path = scratch.join("farmd-job.log");
    let (log_file, log_stop, drain) = worker::capped_log(&log_path, cap)?;
    let log_stdout = log_file.try_clone().map_err(|e| e.to_string())?;
    // Only a governed box takes a leaf. An ungoverned launcher that
    // inherited one from its environment mustn't run work inside a
    // cgroup nobody created for it.
    let governed = cfg
        .governor
        .as_ref()
        .and_then(|_| std::env::var_os("FARMD_JOB_LEAF"))
        .map(|leaf| executor::GovernedJob {
            leaf: leaf.into(),
            generation: job_generation(scratch),
            exe: std::env::current_exe().unwrap_or_default(),
        });
    // Verify any CAS DAG artifacts transferred into the scratch and prepare RO
    // bind mounts for `executor::plan_check_with_cas_mounts`.
    let mut cas_mounts: Vec<(PathBuf, String)> =
        Vec::with_capacity(job.resolved_artifact_inputs.len());
    if !job.resolved_artifact_inputs.is_empty() {
        let arts_dir = attempt.join("artifacts");
        std::fs::create_dir_all(&arts_dir).map_err(|e| format!("artifacts dir: {e}"))?;
        for (idx, art) in job.resolved_artifact_inputs.iter().enumerate() {
            let src = scratch.join(format!("farmd-art-{idx}.bin"));
            let bytes = std::fs::read(&src)
                .map_err(|e| format!("artifact-missing: {} ({}): {e}", art.mount_as, art.sha256))?;
            let got = sha256_hex(&bytes);
            if got != art.sha256 {
                return Err(format!(
                    "artifact-hash-mismatch: {} expected {}, transferred {got}",
                    art.mount_as, art.sha256
                ));
            }
            let dst = arts_dir.join(format!("art-{idx}.bin"));
            atomic_write(&dst, &bytes)?;
            cas_mounts.push((dst, art.mount_as.clone()));
        }
    }
    let plan = executor::plan_with(
        executor::plan_preflight(
            executor::plan_check_with_cas_mounts(
                &profile.executor,
                &profile.argv,
                job,
                &executor::AttemptDirs {
                    attempt: &attempt,
                    work: &work,
                    checkout: &checkout,
                },
                &profile.network,
                None,
                governed.as_ref(),
                &cas_mounts,
            )
            .inspect_err(|_| {
                log_stop.store(true, Ordering::SeqCst);
            })?,
        )
        .inspect_err(|_| {
            log_stop.store(true, Ordering::SeqCst);
        })?,
    )
    .inspect_err(|_| {
        log_stop.store(true, Ordering::SeqCst);
    })?;
    let container = plan.container;
    let mut cmd = match plan.host_argv {
        Some(argv) => {
            let mut c = Command::new(std::env::current_exe().map_err(|e| e.to_string())?);
            c.args(["__exec", "--network", &profile.network, "--"])
                .args(&argv);
            c
        }
        None => plan.program,
    };
    cmd.current_dir(&work)
        .stdin(Stdio::null())
        .stdout(log_stdout)
        .stderr(log_file)
        .process_group(0);
    unsafe {
        let soak = job.spec.background();
        cmd.pre_exec(move || {
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
            if soak && libc::setpriority(libc::PRIO_PROCESS, 0, 19) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    if SIGNALLED.load(Ordering::SeqCst) {
        // The plan only probes, but it wrote the record already.
        if let Some(c) = &container {
            c.discard_records();
        }
        log_stop.store(true, Ordering::SeqCst);
        return Err("cancelled during setup; nothing spawned".into());
    }
    // Spawn risk in launcher-owned state, before spawn: any poll
    // can miss an attempt that appears and disappears between looks,
    // and the starter owns the scratch the record lives in. The
    // write fails closed, because it's the one piece of evidence
    // the launcher can't reconstruct; nothing has run yet, so a
    // full or read-only directory is an honest could-not-run.
    let risk = std::env::var_os("FARMD_SPAWN_RISK").map(PathBuf::from);
    if let Some(risk) = &risk {
        if let Err(e) = atomic_write(risk, b"") {
            if let Some(c) = &container {
                c.discard_records();
            }
            log_stop.store(true, Ordering::SeqCst);
            return Err(format!("spawn-risk-unrecorded: {e}; nothing spawned"));
        }
    }
    // Proof lives where risk does. Only proven removal (or a spawn
    // that never happened) clears the file, so the launcher never
    // has to text-search a result a submitter can shape.
    let clear_risk = |proven: bool| {
        if proven {
            if let Some(risk) = &risk {
                let _ = std::fs::remove_file(risk);
            }
        }
    };
    let mut child = cmd.spawn().map_err(|e| {
        if let Some(c) = &container {
            c.discard_records();
        }
        clear_risk(true);
        log_stop.store(true, Ordering::SeqCst);
        format!("spawn profile {}: {e}", job.spec.profile)
    })?;
    let pid = child.id() as i32;
    if pid <= 1 || unsafe { libc::getpgid(pid) } != pid {
        let _ = child.kill();
        let _ = child.wait();
        // A killed runtime CLI may already have made the container,
        // exactly as on the reference worker.
        let custody = container.as_ref().map(|c| c.finish());
        clear_risk(custody.as_ref().is_some_and(|c| c.proven));
        log_stop.store(true, Ordering::SeqCst);
        let _ = drain.join();
        return Err(format!(
            "child is not its own process group{}",
            custody.map(|c| format!("; {}", c.text)).unwrap_or_default()
        ));
    }
    let start = Instant::now();
    let (outcome, reason, exit, proven) = loop {
        if let Ok(Some(status)) = child.try_wait() {
            let code = status.code().map(|c| c as i64);
            let custody = match &container {
                Some(c) => Some(c.finish()),
                None if unsafe { libc::kill(-pid, 0) } == 0 => {
                    let (proven, text) = worker::stop_group(&mut child, pid);
                    Some(executor::Custody { proven, text })
                }
                None => None,
            };
            let proven = custody.as_ref().is_none_or(|c| c.proven);
            let note = custody.map(|c| format!("; {}", c.text)).unwrap_or_default();
            break if status.success() && proven {
                ("succeeded", format!("exit {code:?}{note}"), code, proven)
            } else {
                (
                    "failed",
                    format!("exit {code:?} ({status}){note}"),
                    code,
                    proven,
                )
            };
        }
        if SIGNALLED.load(Ordering::SeqCst) {
            let proof = worker::stop_attempt(&container, &None, &mut child, pid);
            break (
                "aborted",
                format!("cancelled; {}", proof.text),
                None,
                proof.proven,
            );
        }
        if start.elapsed() >= Duration::from_secs(job.spec.timeout_secs) {
            let proof = worker::stop_attempt(&container, &None, &mut child, pid);
            break (
                "failed",
                format!(
                    "timeout: {}s exceeded; {}",
                    job.spec.timeout_secs, proof.text
                ),
                None,
                proof.proven,
            );
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    // Before collection, so a failed result or upload write after
    // proven removal frees instead of wedging, and one after
    // unproven custody can't talk the launcher out of its hold.
    clear_risk(proven);
    // The reference boundaries: run includes custody proof, and
    // collection starts before the log drains so draining it counts
    // there rather than nowhere.
    if let Some(t) = result.timings.as_mut() {
        t.run_ms = Some(elapsed_ms(start));
    }
    let collect_start = Instant::now();
    let mut artifact_bytes: Option<u64> = None;
    log_stop.store(true, Ordering::SeqCst);
    let _ = drain.join();
    result.log_truncated = std::fs::metadata(&log_path).is_ok_and(|m| m.len() > cap);
    if result.log_truncated && std::fs::symlink_metadata(&log_path).is_ok_and(|m| m.is_file()) {
        if let Ok(f) = std::fs::OpenOptions::new().write(true).open(&log_path) {
            let _ = f.set_len(cap);
        }
    }
    result.outcome = outcome.into();
    result.reason = truncate_str(&clean_text(&reason), 4000);
    result.exit_code = exit;
    // One bundle or none: declared outputs under the quota, sorted,
    // contents only. Over-quota output is missing by name, never a
    // second route around the quota.
    // A signalled attempt owes custody, not outputs. Collecting
    // here would spend the setup bound inside the eviction grace.
    if outcome == "aborted" || SIGNALLED.load(Ordering::SeqCst) {
        // A signal after success still owes custody, not a collection
        // that spends the setup bound and turns success into a generic
        // could-not-run when the launcher's grace ends.
        if outcome != "aborted" {
            result.outcome = "aborted".into();
            result.reason = truncate_str(
                &format!("{}; signalled before collection", result.reason),
                4000,
            );
        }
        result.missing_outputs = job.spec.outputs.clone();
        if !scratch.join("farmd-upload.bin").exists() {
            atomic_write(&scratch.join("farmd-upload.bin"), b"")?;
        }
        if let Some(t) = result.timings.as_mut() {
            t.collect_ms = Some(elapsed_ms(collect_start));
        }
        return Ok(());
    }
    match worker::collect_outputs(
        &work,
        &job.spec.outputs,
        // The format byte rides inside the quota the coordinator
        // enforces on the whole bundle.
        transfer.upload_quota_bytes.saturating_sub(1),
        Duration::from_secs(cfg.setup_timeout_secs),
    ) {
        Ok(mut c) => {
            // Bytes offered, including any the quota then refuses
            // whole, as the reference counts an upload it refused.
            artifact_bytes = Some(c.got.iter().map(|(_, b)| b.len() as u64).sum());
            result.missing_outputs = c.missing;
            for note in c.notes {
                result.reason = truncate_str(&format!("{}; {note}", result.reason), 4000);
            }
            c.got.sort_by(|a, b| a.0.cmp(&b.0));
            if c.got.len() > transfer.upload_quota_files as usize {
                result.reason = truncate_str(
                    &format!(
                        "{}; upload-over-quota: {} files, quota {}",
                        result.reason,
                        c.got.len(),
                        transfer.upload_quota_files
                    ),
                    4000,
                );
                result.missing_outputs = job.spec.outputs.clone();
            } else if !c.got.is_empty() {
                let mut bundle: Vec<u8> = vec![b'F'];
                bundle.extend(c.got.iter().flat_map(|(_, b)| b.iter().copied()));
                atomic_write(&scratch.join("farmd-upload.bin"), &bundle)?;
                result.upload = Some(OneUploadIntent {
                    job_id: job.id.clone(),
                    generation: result.generation,
                    worker: result.worker.clone(),
                    files: c
                        .got
                        .iter()
                        .map(|(p, b)| UploadFile {
                            path: p.clone(),
                            sha256: sha256_hex(b),
                            bytes: b.len() as u64,
                            // Mode does not survive collection, as on
                            // the reference: artifacts land mode 600.
                            executable: false,
                        })
                        .collect(),
                    bundle_sha256: sha256_hex(&bundle),
                    bundle_bytes: bundle.len() as u64,
                });
            }
        }
        Err(e) => {
            result.missing_outputs = job.spec.outputs.clone();
            result.reason = truncate_str(&format!("{}; {e}", result.reason), 4000);
            if SIGNALLED.load(Ordering::SeqCst) {
                result.outcome = "aborted".into();
            } else if result.outcome == "succeeded" {
                result.outcome = "failed".into();
            }
        }
    }
    if !scratch.join("farmd-upload.bin").exists() {
        atomic_write(&scratch.join("farmd-upload.bin"), b"")?;
    }
    if let Some(t) = result.timings.as_mut() {
        t.collect_ms = Some(elapsed_ms(collect_start));
        // A failed collection still took time, but it offered no
        // bytes anybody counted, so that field stays absent.
        t.artifact_bytes = artifact_bytes;
    }
    Ok(())
}

/// Strip submitter-side environment overrides from a `condor_submit_dag -no_submit`
/// `.condor.sub` file when submitting to a remote/containerized schedd so
/// `condor_dagman` uses the schedd container's own `/etc/condor/condor_config`
/// and local schedd address instead of the submitter's.
fn sanitize_remote_dag_sub(raw: &str) -> String {
    let mut out = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim_start();
        if let Some(rest) = trimmed.strip_prefix("getenv") {
            if let Some((_, val)) = rest.split_once('=') {
                let kept: Vec<&str> = val
                    .split(',')
                    .map(str::trim)
                    .filter(|k| {
                        !k.is_empty()
                            && !k.eq_ignore_ascii_case("CONDOR_CONFIG")
                            && !k.eq_ignore_ascii_case("HOME")
                    })
                    .collect();
                if !kept.is_empty() {
                    out.push(format!("getenv = {}", kept.join(",")));
                }
                continue;
            }
        }
        if let Some(rest) = trimmed.strip_prefix("environment") {
            if let Some((_, val)) = rest.split_once('=') {
                let unquoted = val.trim().trim_matches('"');
                let kept: Vec<&str> = unquoted
                    .split_whitespace()
                    .filter(|tok| {
                        !tok.starts_with("_CONDOR_SCHEDD_ADDRESS_FILE=")
                            && !tok.starts_with("_CONDOR_SCHEDD_DAEMON_AD_FILE=")
                            && !tok.starts_with("CONDOR_CONFIG=")
                    })
                    .collect();
                out.push(format!("environment = \"{}\"", kept.join(" ")));
                continue;
            }
        }
        out.push(line.to_string());
    }
    out.join("\n") + "\n"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn health_records_cap_deadline_and_size() {
        let dir = std::env::temp_dir().join(format!("farmd-ht-records-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("records")).unwrap();
        let backend = HtCondorScheduler::new(
            serde_json::from_value(json!({
                "backend": "htcondor", "state_dir": dir, "submitter": "me",
                "condor_config": "/nonexistent", "inventory": ["ep1"],
                "upload_quota_bytes": 1, "upload_quota_files": 1}))
            .unwrap(),
        );
        for i in 0..3 {
            std::fs::write(dir.join("records").join(format!("j{i}.json")), "{nope").unwrap();
        }
        // Count cap fires in the directory loop, before any parse.
        let e = backend
            .records_within(Some(Instant::now() + Duration::from_secs(60)), 2)
            .err()
            .unwrap();
        assert!(e.starts_with("records-scan-cap"), "{e}");
        // A spent deadline aborts the load itself.
        let e = backend
            .records_within(Some(Instant::now()), HEALTH_RECORD_CAP)
            .err()
            .unwrap();
        assert!(e.starts_with("scheduler-timeout"), "{e}");
        // One oversize record is corrupt by name, unread past the cap.
        for i in 1..3 {
            std::fs::remove_file(dir.join("records").join(format!("j{i}.json"))).unwrap();
        }
        std::fs::write(
            dir.join("records/j0.json"),
            vec![b' '; (HEALTH_RECORD_BYTES + 1) as usize],
        )
        .unwrap();
        let e = backend
            .records_within(Some(Instant::now() + Duration::from_secs(60)), 2)
            .err()
            .unwrap();
        assert!(e.starts_with("corrupt-record") && e.contains("past"), "{e}");
        let _ = std::fs::remove_dir_all(&dir);
    }
    #[test]
    fn reopening_an_attempt_clears_its_measurements() {
        let mut job: Job = serde_json::from_value(json!({
            "schema": "farmd/job/v1", "id": "job-000001", "sequence": 1,
            "submitter": "me", "body_sha256": "c".repeat(64),
            "spec": {"idempotency_key": "k", "label": "k", "class": "ci",
                "profile": "check", "input": {"kind": "none"},
                "resources": {"cpus": 1, "memory_bytes": 1073741824u64,
                    "disk_bytes": 1000, "exclusive": false},
                "requirements": [], "timeout_secs": 60, "max_attempts": 3,
                "outputs": ["out.txt"], "classification": "internal-only"},
            "state": "running", "submitted_ms": 1, "updated_ms": 1,
            "attempts": [{"worker": "ep1", "generation": 1,
                "lease_expires_ms": 0, "started_ms": 1,
                "outcome": "could_not_run", "reason": "x",
                "timings": {"cache": "none", "bundle_bytes": 0, "fetch_ms": 0,
                    "hash_ms": 0, "clone_ms": 0, "checkout_ms": 0,
                    "verify_ms": 0}}],
            "cancel_requested": true, "log_bytes": 0, "log_truncated": false,
            "artifacts": [], "missing_outputs": [], "stale_rejections": [],
            "result_reason": null, "exit_code": null, "progress": null}))
        .unwrap();
        ensure_attempt(&mut job, 1, "ep1", 2);
        assert!(job.attempts[0].outcome.is_none());
        validate_job(&job).unwrap();
        // Removal before the schedd counts the start.
        cancelled_before_claim(&mut job);
        assert_eq!(job.state, "aborted");
        validate_job(&job).unwrap();
    }
    #[test]
    fn stale_partitionable_background_cannot_hide() {
        // Only the partitionable ad is judged, so a claimed dynamic
        // slot's fresh address and cap can't lend it readiness. The
        // foreground beside it keeps its own empty reason set.
        let now = 1_700_000_000;
        let fg = json!({"PartitionableSlot":true,"LastHeardFrom":now,
            "MyAddress":"CCBID=x PrivNet=y","FarmCapacityObserved":now});
        let bg = json!({"FarmPlacement":"background","PartitionableSlot":true,
            "LastHeardFrom":now-1000,"FarmVetoed":true});
        let (foreground, background) =
            not_ready_reasons(Some(&fg), Some(&bg), true, Some("internal"), Some(120), now);
        assert!(foreground.is_empty(), "{foreground:?}");
        assert!(
            background.contains(&"stale-background".to_string())
                && background.contains(&"background-vetoed".to_string())
                && background.contains(&"background-no-cap".to_string())
                && background.contains(&"background-bad-factors".to_string()),
            "{background:?}"
        );
        // A future stamp is no fresher than a stale one, in either
        // placement, and the arithmetic can't overflow into fresh.
        // This is the capacity stamps' thirty seconds; readiness
        // reads its own constants, below.
        assert!(!fresh_stamp(Some(now + 31), 120, now));
        assert!(fresh_stamp(Some(now + 30), 120, now));
        assert!(!fresh_stamp(Some(u64::MAX), 120, now));
        assert!(!fresh_stamp(None, 120, now));
    }
    #[test]
    fn ad_readiness_mirrors_requirements_and_reads_no_claim_past_its_cap() {
        let now = 1_700_000_000;
        let configured = vec!["check".to_string(), "other".to_string()];
        let read = |ad: &Value| ad_readiness(ad, &configured, true, false, now);
        // Unconfigured, unsafe, and repeated names vouch for
        // nothing; the explanation for a cold profile nobody
        // explained is unknown, not a reason to close the node.
        let r = read(&json!({"FarmReadyProfiles": "gone,check,check,a b",
            "FarmUnreadyProfiles": "gone:image-absent,other:/srv/store",
            "FarmReadyObserved": now}));
        assert!(r.hard.is_empty(), "{:?}", r.hard);
        assert_eq!(r.ready, Some(vec!["check".to_string()]));
        assert_eq!(r.advisory, ["profile-not-ready:other:readiness-unknown"]);
        // One stale verdict beside a warm one, which is how the
        // per-profile cron publishes it: the stale profile is
        // advice by name and the warm one still claims, where a
        // sweep-dated ad would have closed the placement whole.
        let r = read(&json!({"FarmReadyProfiles": "check",
            "FarmUnreadyProfiles": "other:readiness-stale",
            "FarmReadyObserved": now}));
        assert!(r.hard.is_empty(), "{:?}", r.hard);
        assert_eq!(r.ready, Some(vec!["check".to_string()]));
        assert_eq!(r.advisory, ["profile-not-ready:other:readiness-stale"]);
        // The window's edges, spelled from the constants the cron
        // and the Requirements read, and a date that isn't one.
        // Literals here would keep passing if this reader borrowed
        // the capacity stamps' allowance again.
        for (at, hard) in [
            (json!(now - crate::pool::READINESS_STALE_SECS), false),
            (json!(now - crate::pool::READINESS_STALE_SECS - 1), true),
            (json!(now + crate::pool::READINESS_FUTURE_SECS), false),
            (json!(now + crate::pool::READINESS_FUTURE_SECS + 1), true),
            (json!(0), true),
            (json!("now"), true),
            (Value::Null, true),
        ] {
            let mut ad = json!({"FarmReadyProfiles": "check,other",
                "FarmUnreadyProfiles": "", "FarmReadyObserved": at});
            if ad["FarmReadyObserved"].is_null() {
                ad.as_object_mut().unwrap().remove("FarmReadyObserved");
            }
            let r = read(&ad);
            assert_eq!(r.hard == ["stale-readiness"], hard, "{ad}: {:?}", r.hard);
            assert_eq!(r.ready.is_some_and(|ready| ready.len() == 2), !hard, "{ad}");
        }
        // Present but not a list is a bad claim, while absence is
        // legacy advice in a generated pool and silence in a
        // hand-wired one.
        let r = read(&json!({"FarmReadyProfiles": 3, "FarmReadyObserved": now}));
        assert_eq!(r.hard, ["bad-readiness-ad"]);
        assert_eq!(r.ready, Some(Vec::new()));
        let r = read(&json!({}));
        assert!(r.hard.is_empty() && r.ready.is_none());
        assert_eq!(r.advisory, ["readiness-unpublished"]);
        let r = ad_readiness(&json!({}), &configured, false, true, now);
        assert!(r.hard.is_empty() && r.advisory.is_empty() && r.ready.is_none());
        // A list longer than sixty-four profiles could spell isn't
        // read at all, so it closes rather than truncating into a
        // ready name somebody planted at its head.
        let r = read(
            &json!({"FarmReadyProfiles": format!("check,{}", "x".repeat(16384)),
            "FarmReadyObserved": now}),
        );
        assert_eq!(r.hard, ["no-ready-profiles"]);
        // Background names wear their placement, as every other
        // background reason does.
        let r = ad_readiness(
            &json!({"FarmReadyProfiles": "", "FarmReadyObserved": now}),
            &configured,
            true,
            true,
            now,
        );
        assert_eq!(r.hard, ["background-no-ready-profiles"]);
        assert_eq!(
            r.advisory,
            [
                "background-profile-not-ready:check:readiness-unknown",
                "background-profile-not-ready:other:readiness-unknown"
            ]
        );
    }
    #[test]
    fn a_governed_band_is_judged_whole() {
        let now = 1_700_000_000;
        let valid = json!({"FarmGovernorSchema":1,"FarmPreset":"dedicated",
            "FarmBand":"ceiling","FarmBandSource":"fallback",
            "FarmBandCpuMillicores":7000,"FarmBandMemoryBytes":8000,
            "FarmBandMaxCpuMillicores":9000,"FarmBandMaxMemoryBytes":10000,
            "FarmBandObservedAt":now,"FarmCpuPercent":0,"FarmMemoryPercent":0,
            "FarmBaseCpuMillicores":10000,"FarmBaseMemoryBytes":11000,
            "FarmDeclaredCpuMillicores":1000,"FarmDeclaredMemoryBytes":2000,
            "FarmDeclaredBackgroundBytes":3000,"FarmDeclaredDiskBytes":4000,
            "FarmEnvelopeDiskBytes":12000,"FarmSlots":3,
            "FarmMemoryShedding":true,"FarmExternalCpuPercent":3,
            "FarmDiskQuota":"ext4-image","FarmForegroundCpuMilli":1250,
            "FarmForegroundMemoryMilli":1500});
        let band = governed_band(&valid, Some(120), now).unwrap();
        // Distinct current, maximum, and observed numbers, and the
        // fallback's zeroed percentages stay labelled fallback.
        assert_eq!(band.governor.envelope_cpu_millicores, 7000);
        assert_eq!((band.max_cpu, band.max_memory), (9000, 10000));
        assert_eq!(band.governor.band_observed_secs, Some(now));
        assert_eq!(band.governor.band_source.as_deref(), Some("fallback"));
        assert_eq!(
            (band.governor.cpu_percent, band.governor.memory_percent),
            (0, 0)
        );
        assert_eq!(
            (
                band.governor.profile.as_str(),
                band.governor.state.as_str(),
                band.governor.presence.as_str()
            ),
            ("dedicated", "ceiling", "unknown")
        );
        assert!(band.governor.memory_shedding);
        assert_eq!(
            (
                band.governor.foreground_cpu_milli,
                band.governor.foreground_memory_milli
            ),
            (1250, 1500)
        );
        for mutate in [
            |a: &mut Value| a["FarmBandSource"] = json!("probe"),
            |a: &mut Value| {
                a.as_object_mut().unwrap().remove("FarmBandObservedAt");
            },
            |a: &mut Value| a["FarmBandObservedAt"] = json!(1_700_000_031u64),
            |a: &mut Value| a["FarmBandObservedAt"] = json!(1_699_999_879u64),
            |a: &mut Value| a["FarmPreset"] = json!("garbage"),
            |a: &mut Value| a["FarmBand"] = json!("foreground"),
            |a: &mut Value| a["FarmBandMaxMemoryBytes"] = json!(11001),
            |a: &mut Value| a["FarmSlots"] = json!(0),
            |a: &mut Value| a["FarmForegroundCpuMilli"] = json!(4001),
            |a: &mut Value| a["FarmForegroundMemoryMilli"] = json!(999),
            |a: &mut Value| {
                a.as_object_mut()
                    .unwrap()
                    .remove("FarmForegroundCpuMilli")
                    .unwrap();
            },
            |a: &mut Value| {
                a.as_object_mut()
                    .unwrap()
                    .remove("FarmDeclaredMemoryBytes")
                    .unwrap();
            },
        ] {
            let mut a = valid.clone();
            mutate(&mut a);
            assert!(governed_band(&a, Some(120), now).is_none(), "{a}");
        }
    }
    #[test]
    fn a_manifest_set_joins_whole_or_not_at_all() {
        // The fetch has to ask for what the parser reads.
        for attr in [
            "FarmManifests",
            "FarmManifestsObserved",
            "FarmManifestsConfigDigest",
            "FarmReadyProfiles",
            "FarmUnreadyProfiles",
            "FarmReadyObserved",
            "FarmBudgetPercent",
            "FarmBudgetReason",
            "FarmGpuMemoryBytes",
            "FarmFreeGpuMemoryBytes",
            "FarmEnvelopeCpus",
            "FarmEnvelopeMemoryMiB",
            "FarmManifestsProfiles",
            "FarmManifestsLabels",
            "FarmManifestsDataTier",
            "FarmManifestsGoverned",
        ] {
            assert!(STATUS_ATTRS.split(',').any(|a| a == attr), "{attr}");
        }
        let (profiles, ambiguous) = parse_profile_tokens(
            "ci:ci:foreground:none,ci:batch:foreground:none,host:ci:none,bad",
            None,
        )
        .unwrap();
        assert!(!ambiguous);
        assert_eq!(profiles.len(), 2);
        assert!(profiles.iter().all(|p| p.manifest.is_none()));
        assert!(!serde_json::to_string(&profiles)
            .unwrap()
            .contains("manifest"));

        let now = 1_700_000_000u64;
        let static_profiles = "check:ci:foreground:none,hosty:ci:foreground:none,\
             mixed:ci:foreground:none,mixed:batch:background:none,\
             soaky:soak:foreground:none";
        let base = || parse_profile_tokens(static_profiles, None).unwrap().0;
        let claim = ManifestAd {
            mode: "hermetic".into(),
            leased: false,
            fingerprint: "a".repeat(64),
            image_digest: "b".repeat(64),
        };
        let token = manifest_token("check", &claim);
        let ad = |manifests: Value, observed: u64, digest: Value| {
            json!({"FarmManifests": manifests, "FarmManifestsObserved": observed,
                   "FarmManifestsConfigDigest": digest,
                   "FarmProfiles": static_profiles,
                   "FarmManifestsProfiles": static_profiles,
                   "FarmLabels": "linux", "FarmManifestsLabels": "linux",
                   "FarmDataTier": "internal",
                   "FarmManifestsDataTier": "internal",
                   "FarmGoverned": false, "FarmManifestsGoverned": false})
        };
        let good = |manifests: &str| ad(json!(manifests), now, json!("c".repeat(64)));
        // Inside the window at both edges, the claim joins its
        // profile and no other.
        for observed in [now, now - 900, now + 30] {
            let mut profiles = base();
            apply_manifest_claims(
                &mut profiles,
                &ad(json!(token), observed, json!("c".repeat(64))),
                now,
            );
            assert_eq!(profiles[0].manifest.as_ref(), Some(&claim), "t={observed}");
            assert!(profiles[1..].iter().all(|p| p.manifest.is_none()));
        }
        // An old cron says nothing and a current one says empty;
        // neither is a claim, and neither disturbs the profiles.
        for bare in [
            json!({}),
            good(""),
            ad(json!(""), 0, json!("")),
            ad(json!(7), now, json!("c".repeat(64))),
        ] {
            let mut profiles = base();
            apply_manifest_claims(&mut profiles, &bare, now);
            assert!(profiles.iter().all(|p| p.manifest.is_none()), "{bare}");
        }
        // Each bad set carries the honest token too, where it can,
        // because the claim being judged is the set: `check` has to
        // lose its claim beside a duplicate or an unknown neighbour,
        // not keep it while the parser picks the members it likes.
        let other = |name: &str| manifest_token(name, &claim);
        // One term changed on an otherwise honest ad, so each
        // case can only fail for the term it names. The parser's
        // token and claim caps get no case here: they're work
        // bounds, and no set of 64 legal tokens can make either
        // one the sole reason a set fails.
        let changed = |f: &dyn Fn(&mut Value)| {
            let mut v = good(&token);
            f(&mut v);
            v
        };
        for (name, bad) in [
            ("stale", ad(json!(token), now - 901, json!("c".repeat(64)))),
            ("future", ad(json!(token), now + 31, json!("c".repeat(64)))),
            (
                "no-time",
                changed(&|v| {
                    v.as_object_mut().unwrap().remove("FarmManifestsObserved");
                }),
            ),
            (
                "fractional-time",
                changed(&|v| v["FarmManifestsObserved"] = json!(1.5)),
            ),
            ("bad-digest", ad(json!(token), now, json!("nope"))),
            (
                "no-digest",
                changed(&|v| {
                    v.as_object_mut()
                        .unwrap()
                        .remove("FarmManifestsConfigDigest");
                }),
            ),
            // Drift between the hot cron and the cold static ad.
            // The token stays honest in every case, so only the
            // binding can empty it: a same-named profile whose
            // network or classes moved, a profile added or
            // removed since templates were installed, and each
            // other static term an operator can edit.
            (
                "same-name-network",
                changed(&|v| {
                    v["FarmManifestsProfiles"] = json!(static_profiles
                        .replace("check:ci:foreground:none", "check:ci:foreground:host"))
                }),
            ),
            (
                "same-name-classes",
                changed(&|v| {
                    v["FarmManifestsProfiles"] =
                        json!(format!("{static_profiles},check:batch:foreground:none"))
                }),
            ),
            (
                "added-profile",
                changed(&|v| {
                    v["FarmManifestsProfiles"] =
                        json!(format!("{static_profiles},newp:ci:foreground:none"))
                }),
            ),
            (
                "removed-profile",
                changed(&|v| v["FarmManifestsProfiles"] = json!("check:ci:foreground:none")),
            ),
            (
                "labels-drift",
                changed(&|v| v["FarmManifestsLabels"] = json!("linux,other")),
            ),
            (
                "tier-drift",
                changed(&|v| v["FarmManifestsDataTier"] = json!("approved-only")),
            ),
            (
                "governor-added",
                changed(&|v| v["FarmManifestsGoverned"] = json!(true)),
            ),
            (
                "no-binding",
                changed(&|v| {
                    v.as_object_mut().unwrap().remove("FarmManifestsProfiles");
                }),
            ),
            (
                "binding-wrong-type",
                changed(&|v| v["FarmManifestsGoverned"] = json!("false")),
            ),
            ("duplicate", good(&format!("{token},{token}"))),
            ("unknown", good(&format!("{token},{}", other("nope")))),
            ("background", good(&format!("{token},{}", other("mixed")))),
            ("soak", good(&format!("{token},{}", other("soaky")))),
            (
                "partial",
                good(&format!("{token},hosty:hermetic:false:{}", "a".repeat(64))),
            ),
            ("extra-part", good(&format!("{token}:x"))),
            ("trailing-comma", good(&format!("{token},"))),
            (
                "leased",
                good(&manifest_token(
                    "check",
                    &ManifestAd {
                        leased: true,
                        ..claim.clone()
                    },
                )),
            ),
            (
                "cached",
                good(&manifest_token(
                    "check",
                    &ManifestAd {
                        mode: "cached".into(),
                        ..claim.clone()
                    },
                )),
            ),
            (
                "uppercase-hex",
                good(&manifest_token(
                    "check",
                    &ManifestAd {
                        fingerprint: "A".repeat(64),
                        ..claim.clone()
                    },
                )),
            ),
            ("leased-word", good(&token.replace(":false:", ":no:"))),
        ] {
            let mut profiles = base();
            apply_manifest_claims(&mut profiles, &bad, now);
            assert!(
                profiles.iter().all(|p| p.manifest.is_none()),
                "{name}: {profiles:?}"
            );
        }
    }
    #[test]
    fn only_the_foreground_partitionable_ad_lends_a_manifest() {
        // Both startds run the same cron, so the background ad
        // carries the same string, and a dynamic slot may carry
        // terms of its own. Neither is believed: the record takes
        // the foreground partitionable ad's claim, and where that
        // ad makes none, the others can't supply one.
        let now = 1_700_000_000u64;
        let scheduler = HtCondorScheduler::new(
            serde_json::from_value(json!({
                "backend": "htcondor", "state_dir": "/nonexistent", "submitter": "me",
                "condor_config": "/nonexistent", "inventory": ["ep1"],
                "upload_quota_bytes": 1, "upload_quota_files": 1,
                "capacity_staleness_secs": 120}))
            .unwrap(),
        );
        let claim = |hex: &str| ManifestAd {
            mode: "hermetic".into(),
            leased: false,
            fingerprint: hex.repeat(64),
            image_digest: "b".repeat(64),
        };
        let common = json!({"FarmNode": "ep1", "FarmDataTier": "internal",
            "FarmProfiles": "check:ci:foreground:none,hosty:ci:foreground:none",
            "FarmLabels": "linux", "FarmGoverned": false,
            "MyAddress": "CCBID=x PrivNet=y", "FarmCapacityObserved": now,
            "FarmVetoed": false, "LastHeardFrom": now,
            "FarmManifestsObserved": now,
            "FarmManifestsConfigDigest": "c".repeat(64),
            "FarmManifestsProfiles": "check:ci:foreground:none,hosty:ci:foreground:none",
            "FarmManifestsLabels": "linux",
            "FarmManifestsDataTier": "internal",
            "FarmManifestsGoverned": false});
        let with = |extra: Value| {
            let mut ad = common.clone();
            ad.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            ad
        };
        let view = |foreground: Value| {
            let mut fg = with(json!({"Name": "slot1@ep1.pool.invalid",
                "PartitionableSlot": true, "SlotTypeId": 1, "State": "Unclaimed",
                "Cpus": 4, "TotalCpus": 4, "Memory": 8192, "TotalMemory": 8192,
                "Disk": 20000000, "TotalDisk": 20000000}));
            fg.as_object_mut()
                .unwrap()
                .extend(foreground.as_object().unwrap().clone());
            // A null in a fixture means the term never arrived.
            fg.as_object_mut().unwrap().retain(|_, v| !v.is_null());
            let ads = vec![
                fg,
                with(json!({"Name": "slot1@ep1-bg.pool.invalid",
                    "FarmPlacement": "background", "PartitionableSlot": true,
                    "SlotTypeId": 1, "State": "Unclaimed",
                    "FarmManifests": format!("{},{}",
                        manifest_token("check", &claim("d")),
                        manifest_token("hosty", &claim("d")))})),
                with(json!({"Name": "slot1_1@ep1.pool.invalid",
                    "PartitionableSlot": false, "State": "Claimed",
                    "FarmManifests": manifest_token("hosty", &claim("e"))})),
            ];
            scheduler.workers_from_ads(&ads, None, now).unwrap()
        };
        let v = view(json!({"FarmManifests": manifest_token("check", &claim("a"))}));
        assert_eq!(v.workers.len(), 1, "{:?}", v.ambiguous_nodes);
        let profiles = &v.workers[0].ad.profiles;
        assert_eq!(profiles[0].manifest.as_ref(), Some(&claim("a")));
        assert!(profiles[1].manifest.is_none(), "{profiles:?}");
        assert_eq!(v.workers[0].ad.running, 1);
        // Empty, absent, stale, and drifted on the foreground all
        // leave the node standing and bare, whatever its
        // neighbours claim. Drift is the operator's edit landing
        // before a template reinstall: ordinary capacity doesn't
        // pay for it, and the fresh fingerprint doesn't join a
        // static profile it no longer describes.
        for foreground in [
            json!({"FarmManifests": "", "FarmManifestsObserved": 0,
                   "FarmManifestsConfigDigest": ""}),
            json!({}),
            json!({"FarmManifests": manifest_token("check", &claim("a")),
                   "FarmManifestsObserved": now - 901}),
            json!({"FarmManifests": manifest_token("check", &claim("a")),
                   "FarmManifestsProfiles":
                       "check:ci:foreground:host,hosty:ci:foreground:none"}),
            json!({"FarmManifests": manifest_token("check", &claim("a")),
                   "FarmManifestsProfiles":
                       "check:ci:foreground:none,hosty:ci:foreground:none,newp:ci:foreground:none"}),
            json!({"FarmManifests": manifest_token("check", &claim("a")),
                   "FarmManifestsGoverned": true}),
        ] {
            let mut foreground = foreground;
            if foreground.as_object().unwrap().is_empty() {
                // An old cron published none of the terms.
                foreground = json!({"FarmManifests": null,
                    "FarmManifestsObserved": null,
                    "FarmManifestsConfigDigest": null,
                    "FarmManifestsProfiles": null,
                    "FarmManifestsLabels": null,
                    "FarmManifestsDataTier": null,
                    "FarmManifestsGoverned": null});
            }
            let v = view(foreground);
            assert_eq!(v.workers.len(), 1, "{:?}", v.not_ready);
            assert!(
                v.workers[0]
                    .ad
                    .profiles
                    .iter()
                    .all(|p| p.manifest.is_none()),
                "{:?}",
                v.workers[0].ad.profiles
            );
        }
    }

    #[test]
    fn htcondor_submit_graph_lowers_to_dagman_and_blocks_children_on_parent_failure() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("farmd-dagman-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let state = dir.join("state");
        let bins = dir.join("bin");
        std::fs::create_dir_all(&state).unwrap();
        std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::create_dir_all(&bins).unwrap();
        let condor_cfg = dir.join("condor_config");
        std::fs::write(&condor_cfg, "# test\n").unwrap();

        let dag_log = dir.join("dag_submit.log");
        let fake_dag = bins.join("condor_submit_dag");
        std::fs::write(
            &fake_dag,
            format!(
                "#!/bin/sh\necho \"$@\" > \"{}\"\necho \"1 job(s) submitted to cluster 77.\"\n",
                dag_log.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&fake_dag, std::fs::Permissions::from_mode(0o755)).unwrap();
        let fake_status = bins.join("condor_status");
        let now_secs = now_ms() / 1000;
        std::fs::write(
            &fake_status,
            format!(
                "#!/bin/sh\ncat <<'EOF'\n[{{\"Name\":\"slot1@ep1\",\"FarmNode\":\"ep1\",\"FarmDataTier\":\"internal\",\"FarmProfiles\":\"p:ci:foreground:none\",\"FarmLabels\":\"\",\"FarmSlots\":4,\"FarmCapacityObserved\":{now_secs},\"FarmVetoed\":false,\"PartitionableSlot\":true,\"SlotTypeId\":1,\"Cpus\":4,\"TotalCpus\":4,\"Memory\":4096,\"TotalMemory\":4096,\"Disk\":1000000,\"TotalDisk\":1000000,\"State\":\"Unclaimed\",\"MyAddress\":\"<127.0.0.1:9618>\",\"LastHeardFrom\":{now_secs}}}]\nEOF\n"
            ),
        )
        .unwrap();
        std::fs::set_permissions(&fake_status, std::fs::Permissions::from_mode(0o755)).unwrap();
        let fake_q = bins.join("condor_q");
        std::fs::write(&fake_q, "#!/bin/sh\necho '[]'\n").unwrap();
        std::fs::set_permissions(&fake_q, std::fs::Permissions::from_mode(0o755)).unwrap();

        let sched = HtCondorScheduler::new(CondorConfig {
            backend: "htcondor".into(),
            state_dir: state.clone(),
            submitter: "me".into(),
            condor_config: condor_cfg,
            condor_bin_dir: Some(bins),
            schedd: None,
            inventory: vec!["ep1".into()],
            upload_quota_bytes: 8 * 1024 * 1024,
            upload_quota_files: 64,
            log_cap_bytes: 1024 * 1024,
            command_timeout_secs: 15,
            capacity_staleness_secs: Some(120),
        });

        let mk_spec = |k: &str, outputs: &[&str]| SubmitBody {
            idempotency_key: k.into(),
            label: k.into(),
            class: "ci".into(),
            placement: "foreground".into(),
            profile: "p".into(),
            input: Input {
                kind: "none".into(),
                blob_sha256: None,
                commit: None,
                tree: None,
            },
            resources: Resources {
                cpus: 1,
                cpu_millicores: Some(1000),
                memory_bytes: 256 * 1024 * 1024,
                disk_bytes: 256 * 1024 * 1024,
                exclusive: false,
            },
            network: "none".into(),
            classification: "internal-only".into(),
            approval_ref: None,
            requirements: vec![],
            timeout_secs: 600,
            max_attempts: 1,
            outputs: outputs.iter().map(|s| s.to_string()).collect(),
            validate: None,
            category: None,
            oci_image: None,
        };

        let manifest = crate::dag::GraphManifest {
            schema: crate::dag::GRAPH_SCHEMA.into(),
            idempotency_key: "dag-e2e-1".into(),
            nodes: vec![
                crate::dag::GraphNode {
                    node: "prod_a".into(),
                    after: vec![],
                    input_refs: vec![],
                    artifact_outputs: vec![],
                    artifact_inputs: vec![],
                    retries: 0,
                    spec: mk_spec("dag-e2e-1-a", &["out/a.bin"]),
                },
                crate::dag::GraphNode {
                    node: "prod_b".into(),
                    after: vec![],
                    input_refs: vec![],
                    artifact_outputs: vec![],
                    artifact_inputs: vec![],
                    retries: 0,
                    spec: mk_spec("dag-e2e-1-b", &["out/b.bin"]),
                },
                crate::dag::GraphNode {
                    node: "train".into(),
                    after: vec!["prod_a".into(), "prod_b".into()],
                    input_refs: vec![crate::dag::InputRef {
                        from_node: "prod_a".into(),
                        output: "out/a.bin".into(),
                    }],
                    artifact_outputs: vec![],
                    artifact_inputs: vec![],
                    retries: 1,
                    spec: mk_spec("dag-e2e-1-train", &["out/model.bin"]),
                },
                crate::dag::GraphNode {
                    node: "eval".into(),
                    after: vec!["train".into()],
                    input_refs: vec![],
                    artifact_outputs: vec![],
                    artifact_inputs: vec![],
                    retries: 0,
                    spec: mk_spec("dag-e2e-1-eval", &[]),
                },
            ],
        };

        let res = sched.submit_graph(&manifest).unwrap();
        assert_eq!(res["duplicate"], false);
        assert_eq!(res["graph"]["dag_cluster"], 77);
        let graph_id = res["graph"]["id"].as_str().unwrap().to_string();
        let dag_path = PathBuf::from(res["graph"]["dag_file"].as_str().unwrap());
        let dag_text = std::fs::read_to_string(&dag_path).unwrap();
        assert!(
            dag_text.contains("PARENT prod_a prod_b CHILD train\n"),
            "{dag_text}"
        );
        assert!(dag_text.contains("PARENT train CHILD eval\n"), "{dag_text}");
        assert!(dag_text.contains("RETRY train 1\n"), "{dag_text}");

        // Initial graph_status: prod_a & prod_b queued, train & eval waiting.
        let gs = sched.graph_status(&graph_id).unwrap();
        let by_node: BTreeMap<String, String> = gs["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|n| {
                (
                    n["node"].as_str().unwrap().to_string(),
                    n["state"].as_str().unwrap().to_string(),
                )
            })
            .collect();
        assert_eq!(by_node["prod_a"], "queued");
        assert_eq!(by_node["prod_b"], "queued");
        assert_eq!(by_node["train"], "waiting");
        assert_eq!(by_node["eval"], "waiting");

        // Mark prod_a failed and prod_b succeeded -> train & eval become blocked,
        // and queue-health grades ALERT (zero runnable queued jobs, 2 blocked).
        let prod_a_id = res["graph"]["nodes"][0]["job_id"].as_str().unwrap();
        let prod_b_id = res["graph"]["nodes"][1]["job_id"].as_str().unwrap();
        for (jid, st) in [(prod_a_id, "failed"), (prod_b_id, "succeeded")] {
            let mut rec = sched.find(sched.records().unwrap(), jid).unwrap();
            rec.job.state = st.into();
            rec.job.attempts.push(Attempt {
                worker: "ep1".into(),
                generation: 1,
                lease_expires_ms: 0,
                started_ms: 1,
                outcome: Some(st.into()),
                reason: Some(st.into()),
                peaks: None,
                timings: None,
            });
            sched.save(&rec).unwrap();
        }
        let gs2 = sched.graph_status(&graph_id).unwrap();
        let by_node2: BTreeMap<String, String> = gs2["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|n| {
                (
                    n["node"].as_str().unwrap().to_string(),
                    n["state"].as_str().unwrap().to_string(),
                )
            })
            .collect();
        assert_eq!(by_node2["train"], "blocked");
        assert_eq!(by_node2["eval"], "blocked");

        let q = sched.queue().unwrap();
        let qh = crate::scheduler::evaluate_queue_health(
            &q,
            &crate::scheduler::QueueHealthPolicy::default(),
            now_ms(),
        );
        assert_eq!(qh.grade, "ALERT");
        assert_eq!(qh.queued_runnable, 0);
        assert_eq!(qh.queued_blocked, 2);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sanitize_remote_dag_sub_strips_submitter_condor_config_and_schedd_files() {
        let raw = "universe = scheduler\n\
                   getenv = CONDOR_CONFIG,HOME,PATH,_CONDOR_DAGMAN_LOG\n\
                   environment = \"_CONDOR_SCHEDD_ADDRESS_FILE=/usr/.schedd_address _CONDOR_SCHEDD_DAEMON_AD_FILE=/usr/.schedd_ad _CONDOR_DAGMAN_LOG=/state/g.out\"\n\
                   queue\n";
        let cleaned = sanitize_remote_dag_sub(raw);
        assert!(
            cleaned.contains("getenv = PATH,_CONDOR_DAGMAN_LOG\n"),
            "{cleaned}"
        );
        assert!(!cleaned.contains("CONDOR_CONFIG"), "{cleaned}");
        assert!(
            !cleaned.contains("_CONDOR_SCHEDD_ADDRESS_FILE"),
            "{cleaned}"
        );
        assert!(
            !cleaned.contains("_CONDOR_SCHEDD_DAEMON_AD_FILE"),
            "{cleaned}"
        );
        assert!(
            cleaned.contains("_CONDOR_DAGMAN_LOG=/state/g.out"),
            "{cleaned}"
        );
    }

    #[test]
    fn a_giveback_backs_off_and_ends_its_cluster() {
        // No clock runs here: the hold arithmetic and the exit bit
        // are the whole contract, and the evaluator cases in pool.rs
        // judge the rendered term an hour out in each direction.
        let g = Giveback {
            kind: GivebackKind::ManifestClaimMismatch,
            observed: None,
        };
        let until = |count| GivebackHold::new("ep1", g.clone(), count, 1_700_000_000).until_secs;
        assert_eq!(until(1), 1_700_000_300, "one publication interval");
        assert_eq!(until(2), 1_700_000_600);
        assert_eq!(until(3), 1_700_000_900, "the staleness cap, not 1200");
        assert_eq!(until(16), 1_700_000_900);
        // The typed field is the spelling on the wire, whole claim
        // included, and an absent one serializes as nothing so an
        // ordinary result doesn't move.
        let observed = Giveback {
            kind: GivebackKind::ManifestClaimMismatch,
            observed: Some(ManifestAd {
                mode: "hermetic".into(),
                leased: false,
                fingerprint: "a".repeat(64),
                image_digest: "b".repeat(64),
            }),
        };
        assert!(observed.valid());
        let wire = serde_json::to_value(&observed).unwrap();
        assert_eq!(wire["kind"], "manifest_claim_mismatch");
        assert_eq!(wire["observed"]["fingerprint"], "a".repeat(64));
        assert!(
            serde_json::from_value::<Giveback>(json!({
            "kind": "some_new_kind"}))
            .is_err(),
            "a new kind is a schema change"
        );
        let mut result = WrapperResult {
            schema: RESULT_SCHEMA.into(),
            job_id: "job-000001".into(),
            generation: 1,
            worker: "ep1".into(),
            outcome: "could_not_run".into(),
            reason: "x".into(),
            exit_code: None,
            missing_outputs: vec![],
            upload: None,
            log_truncated: false,
            timings: None,
            giveback: None,
        };
        assert!(serde_json::to_value(&result)
            .unwrap()
            .get("giveback")
            .is_none());
        assert_eq!(wrapper_exit(&result), COULD_NOT_RUN_EXIT);
        result.giveback = Some(g);
        assert_eq!(wrapper_exit(&result), 0, "Condor mustn't restart it hot");
        result.outcome = "failed".into();
        assert_eq!(wrapper_exit(&result), 0);
    }

    #[test]
    fn oci_image_emits_soft_htcondor_rank_preference_never_requirement() {
        let dir =
            std::env::temp_dir().join(format!("farmd-condor-oci-rank-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        secure_state_root(&dir).unwrap();
        let backend = HtCondorScheduler::new(CondorConfig {
            backend: "htcondor".into(),
            state_dir: dir.clone(),
            submitter: "alice".into(),
            condor_config: dir.join("condor_config"),
            condor_bin_dir: None,
            schedd: None,
            inventory: vec!["ep1".into()],
            upload_quota_bytes: 1 << 20,
            upload_quota_files: 64,
            log_cap_bytes: 1 << 20,
            command_timeout_secs: 15,
            capacity_staleness_secs: Some(120),
        });
        let digest = "f".repeat(64);
        let mut job: Job = serde_json::from_value(json!({
            "schema":"farmd/job/v1","id":"job-000010","sequence":10,"submitter":"alice","body_sha256":"0".repeat(64),
            "state":"queued","submitted_ms":0,"updated_ms":0,"attempts":[],"cancel_requested":false,
            "log_bytes":0,"log_truncated":false,"artifacts":[],"missing_outputs":[],"stale_rejections":[],
            "result_reason":null,"exit_code":null,"progress":null,
            "spec":{
                "idempotency_key":"oci-rank","label":"oci-rank","class":"ci","profile":"podman-oci",
                "oci_image": format!("ghcr.io/example-org/minimal-runtime@sha256:{digest}"),
                "input":{"kind":"none"},
                "resources":{"cpus":1,"memory_bytes":268435456,"disk_bytes":268435456,"exclusive":false},
                "requirements":[],"timeout_secs":300,"max_attempts":1,"outputs":[],
                "classification":"internal-only"
            }
        }))
        .unwrap();
        let sub = backend.submit_text(&job, 0, 1, 1, None, &[]);
        let expected_rank = format!(
            "rank = ifThenElse(member(\"{digest}\", split(FarmCachedOciDigests ?: \"\", \",\")), 1000, 0)\n"
        );
        assert!(sub.contains(&expected_rank), "{sub}");
        let req_line = sub
            .lines()
            .find(|l| l.starts_with("requirements = "))
            .unwrap();
        assert!(
            !req_line.contains("FarmCachedOciDigests"),
            "cache locality must be a soft rank preference, never a hard requirement: {req_line}"
        );
        // A job carrying weights must exclude an unmarked machine even
        // if the submitter approved external work and the cache is warm.
        job.spec.classification = "external-approved".into();
        let file = crate::image_store::tests::archive(&dir, "localhost/farm-image:w", &digest);
        job.spec.oci_image = Some(crate::image_store::add(&dir, &file, 9).unwrap().offer.image);
        crate::server::mint(&dir, "ep1", "worker").unwrap();
        let requirements = || {
            backend
                .submit_text(&job, 0, 1, 1, None, &[])
                .lines()
                .find(|l| l.starts_with("requirements = "))
                .unwrap()
                .to_owned()
        };
        let denied = requirements();
        assert!(denied.contains("&& false"), "{denied}");
        crate::image_store::set_trusted(&dir, "invited", &["ep1".to_owned()].into()).unwrap();
        let granted = requirements();
        assert!(
            granted.contains(r#"member(FarmNode, {"ep1"})"#),
            "{granted}"
        );
        assert!(!granted.contains("&& false"));
        // Legacy job without oci_image emits no rank line at all.
        job.spec.oci_image = None;
        job.spec.profile = "p".into();
        let plain = backend.submit_text(&job, 0, 1, 1, None, &[]);
        assert!(!plain.contains("FarmCachedOciDigests"), "{plain}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn generic_oci_runner_advertises_admits_and_dag_stage_resolves_cas_artifacts() {
        let dir = std::env::temp_dir().join(format!("farmd-condor-oci-dag-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("cas/objects")).unwrap();
        std::fs::create_dir_all(dir.join("records")).unwrap();
        std::fs::create_dir_all(dir.join("graphs")).unwrap();

        // 1. Generic worker config (zero static profiles, farm_containers: true) advertises podman-oci.
        let wpath = dir.join("worker.json");
        std::fs::write(
            &wpath,
            json!({
                "state_dir": dir.join("wstate"),
                "data_tier": "internal",
                "slots": 2,
                "cpus": 4,
                "memory_bytes": 8u64 << 30,
                "disk_bytes": 10u64 << 30,
                "gpu_memory_bytes": 16u64 << 30,
                "farm_containers": true,
                "profiles": {}
            })
            .to_string(),
        )
        .unwrap();
        let wcfg = worker::load_config(&wpath).unwrap();
        let attrs = node_attrs(&wcfg, "ep1", "internal");
        assert!(attrs.contains("podman-oci:ci:foreground:none"), "{attrs}");
        assert!(attrs.contains("FarmOciAllowGpu = True\n"), "{attrs}");
        assert!(
            attrs.contains("FarmOciPrefixes = \"localhost/farm-image\""),
            "{attrs}"
        );

        let img_digest = "a".repeat(64);
        let oci_job: Job = serde_json::from_value(json!({
            "schema":"farmd/job/v1","id":"job-000020","sequence":20,"submitter":"alice","body_sha256":"0".repeat(64),
            "state":"queued","submitted_ms":0,"updated_ms":0,"attempts":[],"cancel_requested":false,
            "log_bytes":0,"log_truncated":false,"artifacts":[],"missing_outputs":[],"stale_rejections":[],
            "result_reason":null,"exit_code":null,"progress":null,
            "spec":{
                "idempotency_key":"oci-1","label":"oci-1","class":"ci","profile":"podman-oci",
                "oci_image": format!("localhost/farm-image@sha256:{img_digest}"),
                "input":{"kind":"none"},
                "resources":{"cpus":1,"memory_bytes":1073741824,"disk_bytes":1073741824},
                "network":"none","classification":"internal-only","timeout_secs":60,"max_attempts":1
            }
        }))
        .unwrap();
        let admitted = wrapper_admission(&wcfg, &oci_job).expect("podman-oci must be admitted");
        assert_eq!(admitted.executor.kind, "podman");
        assert_eq!(
            admitted.executor.image.as_deref(),
            Some(format!("localhost/farm-image@sha256:{img_digest}").as_str())
        );

        // 2. dag_stage resolves parent CAS output, writes farmd-art-0.bin, and updates job.sub.
        let backend = HtCondorScheduler::new(CondorConfig {
            backend: "htcondor".into(),
            state_dir: dir.clone(),
            submitter: "alice".into(),
            condor_config: dir.join("condor_config"),
            condor_bin_dir: None,
            schedd: None,
            inventory: vec!["ep1".into()],
            upload_quota_bytes: 1 << 20,
            upload_quota_files: 64,
            log_cap_bytes: 1 << 20,
            command_timeout_secs: 15,
            capacity_staleness_secs: Some(120),
        });
        let payload = b"compiled-engine-tarball";
        let payload_sha = sha256_hex(payload);
        atomic_write(&dir.join("cas/objects").join(&payload_sha), payload).unwrap();
        let mut parent_job = oci_job.clone();
        parent_job.id = "job-000001".into();
        parent_job.sequence = 1;
        parent_job.state = "succeeded".into();
        parent_job.artifacts = vec![Artifact {
            path: "bins.tar.zst".into(),
            sha256: payload_sha.clone(),
            bytes: payload.len() as u64,
        }];
        let mut child_job = oci_job.clone();
        child_job.id = "job-000002".into();
        child_job.sequence = 2;
        child_job.state = "waiting".into();
        for j in [parent_job, child_job] {
            backend
                .save(&Record {
                    priority: None,
                    job: j,
                    cluster: None,
                    proc_id: 0,
                    submit_error: None,
                    upload: None,
                    cancel_tombstone: false,
                    epoch: 0,
                    epoch_generation_base: 0,
                    resubmit: None,
                    giveback_holds: vec![],
                    expected_manifest_claim: None,
                })
                .unwrap();
        }
        backend
            .save_graph(&GraphRecord {
                schema: "farmd/graph-record/v1".into(),
                id: "graph-000001".into(),
                sequence: 1,
                submitter: "alice".into(),
                idempotency_key: "g1".into(),
                body_sha256: "b".repeat(64),
                submitted_ms: 0,
                dag_cluster: None,
                dag_file: dir
                    .join("graphs/graph-000001/graph.dag")
                    .display()
                    .to_string(),
                submit_error: None,
                nodes: vec![
                    crate::dag::GraphNodeLink {
                        node: "build".into(),
                        job_id: "job-000001".into(),
                        parents: vec![],
                        input_refs: vec![],
                        artifact_inputs: vec![],
                    },
                    crate::dag::GraphNodeLink {
                        node: "eval".into(),
                        job_id: "job-000002".into(),
                        parents: vec!["build".into()],
                        input_refs: vec![],
                        artifact_inputs: vec![crate::dag::ArtifactInput {
                            from_node: Some("build".into()),
                            output: Some("bins.tar.zst".into()),
                            sha256: None,
                            mount_as: "/inputs/bins.tar.zst".into(),
                            required: true,
                            presigned_url: None,
                        }],
                    },
                ],
            })
            .unwrap();
        let staged = backend.dag_stage("graph-000001", "eval").unwrap();
        assert_eq!(staged["staged"], 1);
        let spool = backend.spool("job-000002");
        assert_eq!(
            std::fs::read(spool.join("farmd-art-0.bin")).unwrap(),
            payload
        );
        let sub = std::fs::read_to_string(spool.join("job.sub")).unwrap();
        assert!(
            sub.contains("transfer_input_files = farmd-job.json,farmd-art-0.bin\n"),
            "{sub}"
        );
        assert!(
            !sub.contains("FarmReadyProfiles"),
            "podman-oci jobs must not require static FarmReadyProfiles:\n{sub}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
