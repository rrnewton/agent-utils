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
/// Wrapper exit for a written `could_not_run` result (EX_TEMPFAIL):
/// the result file stays authoritative, this is only the
/// schedd-visible retry bit (#3068 htcondor-setup-retry). A job
/// that ran -- succeeded, failed, timed out, aborted -- exits 0,
/// so HTCondor's `max_retries` never retries it.
const COULD_NOT_RUN_EXIT: i32 = 75;
const TRANSFER_SCHEMA: &str = "farmd/htcondor-transfer/v1";
/// Health record bounds: past the count the snapshot is unavailable
/// as `records-scan-cap`, never a truncated count; a farmd-written
/// record (bounded spec and attempts, 100 stale rejections)
/// is far under the byte cap, so past it is corrupt by name.
const HEALTH_RECORD_CAP: usize = 200_000;
const HEALTH_RECORD_BYTES: u64 = 1 << 20;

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

/// The coordinator's private record: the farmd job, plus the backend
/// mapping no caller-visible record may carry.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    job: Job,
    cluster: Option<u64>,
    proc_id: u64,
    submit_error: Option<String>,
    upload: Option<QuarantineUploadRecord>,
    /// A cancel the job shape can't always carry: queued jobs don't
    /// validate with cancel_requested, so the tombstone lives here.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    cancel_tombstone: bool,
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
}

/// The transferred job envelope: the record and coordinator caps.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Transfer {
    schema: String,
    job: Job,
    log_cap_bytes: u64,
    upload_quota_bytes: u64,
    upload_quota_files: u32,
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
            validate_job(&rec.job)?;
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
        validate_job(&rec.job)?;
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
    }
    fn tool_within(
        &self,
        name: &str,
        args: &[String],
        cwd: Option<&Path>,
        bound: Duration,
    ) -> Result<(bool, String, String), String> {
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
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("scheduler-unavailable: {name} ({}): {e}", bin.display()))?;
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
                    return Err(format!(
                        "scheduler-timeout: {name} past {}ms",
                        bound.as_millis()
                    ));
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(5)),
                Err(e) => return Err(format!("scheduler-unavailable: {name}: {e}")),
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
        let (ok, stdout, stderr) = self.tool_within(name, args, None, bound)?;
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

/// Why one node's ads don't make it ready, in the operator's words.
fn not_ready_reasons(ads: &[&Value], tier: Option<&str>, staleness: Option<u64>) -> Vec<String> {
    let mut out = Vec::new();
    // Classic CCB is the pool shape the templates generate, so a
    // ready ad carries a CCB contact on a private network, not just
    // an address. Any ad of the node may carry it: dynamic slots and
    // the partitionable slot share the startd's command socket.
    if !ads.iter().any(|a| {
        a["MyAddress"]
            .as_str()
            .is_some_and(|m| m.contains("CCBID=") && m.contains("PrivNet="))
    }) {
        out.push("no-ccb-address".into());
    }
    if !ads
        .iter()
        .any(|a| a["PartitionableSlot"].as_bool() == Some(true))
    {
        out.push("no-partitionable-slot".into());
    }
    if tier.is_none() {
        out.push("no-data-tier".into());
    }
    // A dead capacity cron and a stale ad both read as a negotiator
    // that won't match. Five minutes clears the cron period, the
    // update interval, negotiation, and ordinary clock skew.
    let now = crate::now_ms() / 1000;
    let fresh = |key: &str, bound: u64| {
        ads.iter().any(|a| {
            a[key]
                .as_u64()
                .is_some_and(|t| t + bound >= now && t <= now + 30)
        })
    };
    if let Some(bound) = staleness {
        if !fresh("FarmCapacityObserved", bound) {
            out.push("stale-capacity".into());
        }
        if ads
            .iter()
            .filter(|a| a["PartitionableSlot"].as_bool() == Some(true))
            .all(|a| a["FarmVetoed"].as_bool() == Some(true))
            && ads
                .iter()
                .any(|a| a["PartitionableSlot"].as_bool() == Some(true))
        {
            out.push("vetoed".into());
        }
    }
    if !fresh("LastHeardFrom", 300) {
        out.push("stale-ad".into());
    }
    out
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
    /// real root still wins. Partitionable slots then collapse to one
    /// record per node: totals from the largest ad, free from the
    /// largest unclaimed one, running from claimed dynamic slots —
    /// an operator view, not matchmaking's input.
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
            &[
                "-json".into(),
                "-attributes".into(),
                "Name,FarmNode,FarmProfiles,FarmLabels,FarmDataTier,MyAddress,PartitionableSlot,SlotTypeId,FarmCapacityObserved,FarmVetoed,Cpus,TotalCpus,Memory,TotalMemory,Disk,TotalDisk,State,LastHeardFrom".into(),
            ],
            bound,
            deadline,
        )?;
        let inventory: HashSet<&str> = self.cfg.inventory.iter().map(|s| s.as_str()).collect();
        let mut by_node: HashMap<String, Vec<&Value>> = HashMap::new();
        for ad in &ads {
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
            // Exactly one ad root, before biggest-ad-wins. An
            // unparseable `Name` counts against the node rather
            // than being ignored: dropping the malformed ad alone
            // would show the honest box beside a claimant the
            // operator never hears about.
            let mut root: Option<&str> = None;
            let mut ambiguous = false;
            for ad in mine {
                health::check_deadline(deadline, "parsing ads")?;
                match ad["Name"]
                    .as_str()
                    .and_then(|n| n.rsplit_once('@'))
                    .filter(|(slot, root)| !slot.is_empty() && !root.is_empty())
                    .map(|(_, root)| root)
                {
                    Some(r) if root.is_none_or(|seen| seen == r) => root = Some(r),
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
            if ambiguous {
                ambiguous_nodes.push(node);
                continue;
            }
            let tier = tier.flatten();
            let reasons = not_ready_reasons(mine, tier, self.cfg.capacity_staleness_secs);
            if !reasons.is_empty() {
                not_ready.push((node.clone(), reasons));
            }
            // Totals and free come from the primary slot type. The
            // backfill partitionable slot shadows the same resources,
            // so letting its leftover win would promise the host
            // twice; claimed dynamic slots of either type are running
            // work and count. Ads with no type are the older single
            // slot shape and stay primary.
            let primary: Vec<&&Value> = mine
                .iter()
                .filter(|a| a["SlotTypeId"].as_u64().is_none_or(|t| t == 1))
                .collect();
            let primary = if primary.is_empty() {
                mine.iter().collect::<Vec<_>>()
            } else {
                primary
            };
            let (mut biggest, mut free, mut running) = (*primary[0], None, 0u64);
            for ad in mine {
                if ad["State"].as_str() == Some("Claimed") {
                    running += 1;
                }
            }
            for ad in primary {
                health::check_deadline(deadline, "parsing ads")?;
                if ad_u64(ad, &["TotalCpus", "Cpus"]) >= ad_u64(biggest, &["TotalCpus", "Cpus"]) {
                    biggest = ad;
                }
                if ad["State"].as_str() != Some("Claimed")
                    && free.is_none_or(|f| ad_u64(ad, &["Cpus"]) >= ad_u64(f, &["Cpus"]))
                {
                    free = Some(*ad);
                }
            }
            let cpus = ad_u64(biggest, &["TotalCpus", "Cpus"]).clamp(1, 100_000);
            let mut profiles: Vec<ProfileAd> = Vec::new();
            for tok in biggest["FarmProfiles"]
                .as_str()
                .unwrap_or("")
                .split(',')
                .filter(|t| !t.is_empty())
            {
                health::check_deadline(deadline, "parsing ads")?;
                if profiles.len() > 64 {
                    break; // past a record's cap; validation drops it
                }
                let parts: Vec<&str> = tok.split(':').collect();
                if parts.len() != 3
                    || !safe_id(parts[0])
                    || !CLASSES.contains(&parts[1])
                    || !NETWORKS.contains(&parts[2])
                {
                    continue;
                }
                match profiles
                    .iter_mut()
                    .find(|p| p.name == parts[0] && p.network == parts[2])
                {
                    Some(p) => {
                        if !p.classes.iter().any(|c| c == parts[1]) {
                            p.classes.push(parts[1].to_string());
                        }
                    }
                    None => profiles.push(ProfileAd {
                        name: parts[0].into(),
                        classes: vec![parts[1].into()],
                        network: parts[2].into(),
                        // Startd tokens carry no limits policy, and
                        // this backend refuses wall-timeout-only at
                        // both its surfaces, so cgroup is what it runs.
                        limits: executor::LIMITS_CGROUP.into(),
                    }),
                }
            }
            let mut labels = Vec::new();
            for l in biggest["FarmLabels"].as_str().unwrap_or("").split(',') {
                health::check_deadline(deadline, "parsing ads")?;
                if labels.len() > 64 {
                    break; // past a record's cap; validation drops it
                }
                if safe_id(l) {
                    labels.push(l.to_string());
                }
            }
            let mem = |a: &Value| ad_u64(a, &["TotalMemory", "Memory"]).saturating_mul(1024 * 1024);
            let disk = |a: &Value| ad_u64(a, &["TotalDisk", "Disk"]).saturating_mul(1024);
            let rec = WorkerRecord {
                id: node.clone(),
                last_seen_ms: ad_u64(biggest, &["LastHeardFrom"])
                    .saturating_mul(1000)
                    .max(1),
                ad: Advertisement {
                    labels,
                    profiles,
                    allowed_submitters: vec![],
                    slots: cpus.min(256),
                    cpus,
                    memory_bytes: mem(biggest).min(1 << 55),
                    disk_bytes: disk(biggest).min(1 << 55),
                    free_cpus: free.map_or(0, |a| ad_u64(a, &["Cpus"])).min(cpus),
                    free_memory_bytes: free
                        .map_or(0, |a| ad_u64(a, &["Memory"]).saturating_mul(1024 * 1024))
                        .min(mem(biggest)),
                    free_disk_bytes: free
                        .map_or(0, |a| ad_u64(a, &["Disk"]).saturating_mul(1024))
                        .min(disk(biggest).max(1)),
                    running: running.min(cpus.min(256)),
                    vetoed: false,
                    // Ready and free, never free alone: the node
                    // whose shared port hadn't bound had eight free
                    // CPUs in its ad and no way for the negotiator
                    // to reach it.
                    can_claim: not_ready.iter().all(|(n, _)| n != &node)
                        && free.is_some_and(|a| ad_u64(a, &["Cpus"]) > 0),
                    cpu_millicores: 0,
                    free_cpu_millicores: 0,
                    governor: None,
                    data_tier: tier.map(String::from),
                    // Capability attributes are the HTCondor slice;
                    // until they land a Condor ad claims no trusted
                    // capability it can't prove.
                    trusted: None,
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
        let workers = self.workers_within(Some(deadline))?.workers;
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
                        .filter(|r| !r.job.terminal() && r.cluster.is_none())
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

    fn submit_text(&self, job: &Job, input_bytes: u64) -> String {
        let (s, r) = (&job.spec, &job.spec.resources);
        let mut reqs = vec![format!(
            "member(\"{}\", split(FarmProfiles, \",\"))",
            profile_token(s.profile_label(), &s.class, &s.network)
        )];
        for l in &s.requirements {
            reqs.push(format!("member(\"{l}\", split(FarmLabels, \",\"))"));
        }
        // Unconditional: the inventory is non-empty at load.
        let set: Vec<String> = self
            .cfg
            .inventory
            .iter()
            .map(|n| format!("\"{n}\""))
            .collect();
        reqs.push(format!("member(FarmNode, {{{}}})", set.join(", ")));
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
        let disk_kb = if r.disk_bytes > 0 {
            r.disk_bytes.div_ceil(1024)
        } else {
            (self.cfg.upload_quota_bytes + self.cfg.log_cap_bytes + input_bytes + (64 << 20))
                .div_ceil(1024)
        };
        let priority = match s.class.as_str() {
            "ci" => 20,
            "benchmark" => 10,
            "batch" => 0,
            _ => -10,
        };
        format!(
            "universe = vanilla\n\
             executable = farmd-placeholder\n\
             should_transfer_files = YES\n\
             when_to_transfer_output = ON_EXIT_OR_EVICT\n\
             transfer_input_files = farmd-job.json{}\n\
             transfer_output_files = farmd-result.json,farmd-upload.bin,farmd-job.log\n\
             +FailureFiles = \"farmd-result.json,farmd-job.log\"\n\
             output = condor.out\nerror = condor.err\nlog = condor.log\n\
             request_cpus = {}\nrequest_memory = {}\nrequest_disk = {disk_kb}\n\
             priority = {priority}\n\
             requirements = {}\n\
             leave_in_queue = true\n\
             max_retries = {}\n\
             success_exit_code = 0\n\
             periodic_remove = (NumJobStarts > {})\n\
             job_machine_attrs = FarmNode\n\
             job_machine_attrs_history_length = 5\n\
             +FarmdJobId = \"{}\"\n\
             +FarmClass = \"{}\"\n\
             +FarmClassification = \"{}\"\n{}\
             queue 1\n",
            if input_bytes > 0 {
                ",farmd-input.bundle"
            } else {
                ""
            },
            // Partitionable slots are whole CPUs; the container still
            // gets the exact fractional quota from the record.
            r.millicores().div_ceil(1000).max(1),
            r.memory_bytes.div_ceil(1024 * 1024).max(64),
            reqs.join(" && "),
            // The supported spelling, not a hand-written
            // on_exit_remove: the manual (26.1.0 automatic job
            // management; JDL max_retries) defines max_retries as
            // restarts after a non-success exit, but never states
            // whether NumJobStarts -- locally an ended-only count
            // -- has incremented when OnExitRemove evaluates, so
            // a >= bound would be a guessed off-by-one and an
            // ExitCode clause meets its undefined signal case.
            // Restarts are attempts minus the first start (spec
            // validation keeps max_attempts >= 1); periodic_remove
            // and the wrapper stay backstops, not the policy.
            s.max_attempts.saturating_sub(1),
            s.max_attempts,
            job.id,
            s.class,
            s.classification,
            // Custody gets 180s in the launcher and the client
            // waits 240, so a 60s vacate would hard-kill slow
            // removals back into missing-result holds. 300s aligns
            // the clocks; the cost is primary latency when custody
            // is genuinely slow, over an envelope held either way.
            if s.class == "backfill" {
                "job_max_vacate_time = 300\nmax_job_retirement_time = 0\n"
            } else {
                ""
            },
        )
    }
}

fn profile_token(profile: &str, class: &str, network: &str) -> String {
    format!("{profile}:{class}:{network}")
}

/// The class and classification a slot type admits, shared by `attrs`
/// and the generated pool so a hand-wired box is bilateral too. The
/// pool adds its fresh-capacity terms on top; these alone are the
/// boundary, and a preference in `Rank` would not be.
pub(crate) fn start_clauses(class_backfill: bool, tier: &str) -> String {
    let class = if class_backfill {
        "TARGET.FarmClass =?= \"backfill\""
    } else {
        "member(TARGET.FarmClass, {\"ci\", \"benchmark\", \"batch\"})"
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

/// [`startd_attrs`] from a config already loaded, so the pool
/// templates judge a box by exactly the refusals its ads would meet.
pub(crate) fn startd_attrs_from(cfg: &worker::WorkerConfig, node: &str) -> Result<String, String> {
    let tier = cfg.data_tier.as_deref().ok_or(
        "data-tier-undeclared: an HTCondor execute box must declare data_tier \
         (internal|approved-only); a tierless box would advertise, match \
         nothing classified, and say so nowhere",
    )?;
    // The untrusted tier refuses devices whole, by name, on the
    // print-only surface too: silent omission would hide a device
    // profile from the operator. A mixed box keeps a separate config.
    if let Some((name, _)) = cfg
        .profiles
        .iter()
        .find(|(_, p)| !p.executor.devices.is_empty())
    {
        return Err(format!(
            "device-scheduler-unproven: profile {name} grants a device; cooperation is assumed, but no device grant is proven there"
        ));
    }
    if let Some((name, _)) = cfg
        .profiles
        .iter()
        .find(|(_, p)| p.executor.identity.is_some() || p.executor.build_mount)
    {
        return Err(format!(
            "identity-scheduler-unproven: profile {name} names a subordinate identity or a writable /build; cooperation is assumed, but neither is proven in its wrapper"
        ));
    }
    if let Some((name, _)) = cfg
        .profiles
        .iter()
        .find(|(_, p)| !p.executor.empty_mounts.is_empty())
    {
        return Err(format!(
            "empty-mount-scheduler-unproven: profile {name} names an empty mount; cooperation is assumed, but an empty tmpfs isn't proven in its wrapper"
        ));
    }
    // Delegation first, because a valid delegated profile always
    // names the seccomp and systempaths grants below too; checking
    // either of those first would make this name unreachable for the
    // shape the operator actually configured.
    if let Some((name, _)) = cfg
        .profiles
        .iter()
        .find(|(_, p)| p.executor.delegated_cgroup)
    {
        return Err(format!("delegated-cgroup-scheduler-unproven: profile {name} names a delegated payload cgroup; cooperation is assumed, but this backend hasn't got the governed job root delegation needs, and nested cgroups aren't proven there"));
    }
    if let Some((name, _)) = cfg
        .profiles
        .iter()
        .find(|(_, p)| p.executor.seccomp == "unconfined")
    {
        return Err(format!("seccomp-scheduler-unproven: profile {name} names unconfined seccomp; cooperation is assumed, but dropping a syscall filter isn't proven there"));
    }
    if let Some((name, _)) = cfg.profiles.iter().find(|(_, p)| p.executor.unmask_proc) {
        return Err(format!("unmask-scheduler-unproven: profile {name} names unmasked /proc; cooperation is assumed, but unmasking /proc isn't proven there"));
    }
    if let Some((name, _)) = cfg
        .profiles
        .iter()
        .find(|(_, p)| p.executor.systempaths_unconfined)
    {
        return Err(format!("systempaths-scheduler-unproven: profile {name} names unconfined system paths; cooperation is assumed, but that isn't proven there"));
    }
    if let Some((name, _)) = cfg
        .profiles
        .iter()
        .find(|(_, p)| p.executor.wall_timeout_only())
    {
        return Err(format!("limits-scheduler-unproven: profile {name} names wall-timeout-only; the scheduler's own cgroup is the bound this backend leans on, startd tokens carry no limits policy, and an uncapped wrapper isn't proven there"));
    }
    // After the profile refusals, as in the wrapper: an identity
    // requires a governor, so the governor speaking first would
    // report the wrong name for the shape actually configured.
    if cfg.governor.is_some() {
        return Err("governor-scheduler-unproven: the landed governor admits for the reference worker; a governed box runs no HTCondor job, so it advertises none either".into());
    }
    if let Some((name, _)) = cfg.profiles.iter().find(|(_, p)| p.cpuset) {
        return Err(format!(
            "cpuset-scheduler-unproven: profile {name} pins CPUs and no allocated set reaches the wrapper; advertising it would match jobs only to burn their attempts"
        ));
    }
    if cfg.labels.iter().any(|l| !safe_id(l)) {
        return Err(format!(
            "backend-unsupported-label: {:?} (startd attributes carry safe ids only)",
            cfg.labels
        ));
    }
    let mut tokens = Vec::new();
    for (name, p) in &cfg.profiles {
        for class in &p.classes {
            tokens.push(profile_token(name, class, &p.network));
        }
    }
    Ok(format!(
        "FarmNode = \"{node}\"\nFarmDataTier = \"{tier}\"\nFarmProfiles = \"{}\"\nFarmLabels = \"{}\"\nSTARTD_ATTRS = FarmNode FarmDataTier FarmProfiles FarmLabels\nSLOT_TYPE_1_START = {}\nSLOT_TYPE_2_START = {}\n",
        tokens.join(","),
        cfg.labels.join(","),
        start_clauses(false, tier),
        start_clauses(true, tier)
    ))
}

fn read_cap(path: &Path, cap: u64) -> Option<Vec<u8>> {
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
    let generation = generation.clamp(1, job.spec.max_attempts.max(1));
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
fn rollback_past_ended(job: &mut Job, starts: u64) {
    if starts == 0 {
        return;
    }
    let ended = starts.min(job.spec.max_attempts.max(1));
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
        let mine = pick(self.by_id.get(&rec.job.id));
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
            [ad] if ad["FarmdJobId"].as_str() == Some(rec.job.id.as_str()) => Ok(ScheddJob::Ad {
                ad: (*ad).clone(),
                adopt: None,
            }),
            [ad] => Err(format!(
                "scheduler-protocol: schedd ad for {} names {:?}",
                rec.job.id, ad["FarmdJobId"]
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
            "ClusterId,ProcId,JobStatus,NumJobStarts,HoldReason,ExitCode,RemoteHost,LastRemoteHost,MachineAttrFarmNode0,FarmdJobId".into(),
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
    fn finish(&self, rec: &mut Record, ad: &Value, worker: &str) {
        let now = now_ms();
        let starts = ad_u64(ad, &["NumJobStarts"]).max(1);
        rollback_past_ended(&mut rec.job, starts);
        ensure_attempt(&mut rec.job, starts, worker, now);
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
            return;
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
        let timings = if starts <= rec.job.spec.max_attempts && r.generation == generation {
            r.timings.clone()
        } else {
            None
        };
        if starts > rec.job.spec.max_attempts {
            // periodic_remove only evaluates periodically, so the
            // wrapper is the bound (it runs nothing past the max);
            // no upload from an extra start is honoured either.
            reason = format!(
                "attempts-exhausted: {starts} starts, max_attempts {}",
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
        rec.job.state = outcome.clone();
        rec.job.exit_code = exit_code;
        rec.job.missing_outputs = missing;
        rec.job.result_reason = Some(truncate_str(&reason, 4000));
        close_attempt(&mut rec.job, &outcome, &reason);
        // After the close, and judged on the final outcome: an upload
        // refusal turns success into failure without un-running the
        // payload, while an open attempt may carry no timings at all.
        Self::keep_timings(&mut rec.job, timings, &outcome);
        rec.job.updated_ms = now;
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
                return Ok(Reconciled {
                    explain: format!(
                        "queued: submission not confirmed ({})",
                        unconfirmed_reason(rec)
                    ),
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
                ensure_attempt(&mut rec.job, 1, "unknown-worker", now);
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
                self.finish(rec, &ad, &worker);
                format!(
                    "{}: {}",
                    rec.job.state,
                    rec.job.result_reason.as_deref().unwrap_or("")
                )
            }
            // Removed.
            3 => {
                if starts > 0 {
                    rollback_past_ended(&mut rec.job, starts);
                    ensure_attempt(&mut rec.job, starts, &worker, now);
                    if !rec.job.cancel_requested && starts > rec.job.spec.max_attempts {
                        // periodic_remove won its race (#3068
                        // htcondor-setup-retry): the extra start ran
                        // nothing, so this is exhaustion, not a
                        // cancel. At or below the max a removal is
                        // indistinguishable from an operator condor_rm
                        // and stays aborted below; never retry one.
                        let reason = format!(
                            "attempts-exhausted: {starts} starts, max_attempts {}",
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
            5 => {
                let why = truncate_str(&clean_text(ad["HoldReason"].as_str().unwrap_or("")), 500);
                if starts > 0 {
                    rollback_past_ended(&mut rec.job, starts);
                    if rec.job.attempts.last().is_some_and(|a| a.outcome.is_some())
                        && (starts as usize).min(rec.job.spec.max_attempts as usize)
                            <= rec
                                .job
                                .attempts
                                .last()
                                .map(|a| a.generation as usize)
                                .unwrap_or(0)
                    {
                        rec.job.state = "queued".into();
                        format!("queued; held after generation {starts} ended: {why}")
                    } else {
                        ensure_attempt(&mut rec.job, starts, &worker, now);
                        rec.job.state = "running".into();
                        format!("running on {worker} generation {starts}; held: {why}")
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
                let generation = if status == 6 {
                    starts.max(1)
                } else {
                    starts.saturating_add(1)
                };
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
                rollback_past_ended(&mut rec.job, starts);
                // A start nobody polled live still ended: record it
                // before judging it, unless it is already closed.
                if starts > 0
                    && rec
                        .job
                        .attempts
                        .last()
                        .is_none_or(|a| a.generation < starts.min(rec.job.spec.max_attempts.max(1)))
                {
                    ensure_attempt(&mut rec.job, starts, &worker, now);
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
        let spool = self.spool(&rec.job.id);
        std::fs::create_dir_all(&spool).map_err(|e| e.to_string())?;
        atomic_write(
            &spool.join("farmd-job.json"),
            serde_json::to_string_pretty(&Transfer {
                schema: TRANSFER_SCHEMA.into(),
                job: rec.job.clone(),
                log_cap_bytes: self.cfg.log_cap_bytes,
                upload_quota_bytes: self.cfg.upload_quota_bytes,
                upload_quota_files: self.cfg.upload_quota_files,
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
            self.submit_text(&rec.job, input_blob.len() as u64)
                .as_bytes(),
        )?;
        Ok(spool)
    }
}

/// Why an unconfirmed record got that way, as recorded at the time.
fn unconfirmed_reason(rec: &Record) -> &str {
    rec.submit_error
        .as_deref()
        .unwrap_or("no schedd job recorded")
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
        if let Some(l) = spec.requirements.iter().find(|l| !safe_id(l)) {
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
        let _lock = self.lock()?;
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
                if r.cluster.is_none() {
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
                spec.profile_label(), spec.class, r.cpus, r.millicores(), spec.network,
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
            job: Job {
                schema: JOB_SCHEMA.into(),
                id: format!("job-{sequence:06}"),
                sequence,
                submitter: self.cfg.submitter.clone(),
                body_sha256,
                spec,
                authorization: None,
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
            },
            cluster: None,
            proc_id: 0,
            submit_error: None,
            upload: None,
            cancel_tombstone: false,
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
        let mut args = self.schedd_args();
        args.extend(["-terse".into(), "job.sub".into()]);
        let submitted = self.tool("condor_submit", &args, Some(&spool));
        let parsed = submitted.as_ref().ok().and_then(|(ok, out, _)| {
            if !ok {
                return None;
            }
            out.split(|c: char| !c.is_ascii_digit() && c != '.')
                .find_map(|t| {
                    let (c, p) = t.split_once('.')?;
                    Some((c.parse::<u64>().ok()?, p.parse::<u64>().ok()?))
                })
        });
        match parsed {
            Some((cluster, proc_id)) => {
                rec.cluster = Some(cluster);
                rec.proc_id = proc_id;
                self.save(&rec)?;
                Ok(json!({"job": rec.job, "duplicate": false, "workers_registered": workers.len()}))
            }
            None => {
                let why = match &submitted {
                    Ok((_, out, err)) => {
                        truncate_str(&clean_text(format!("{out} {err}").trim()), 500)
                    }
                    Err(e) => e.clone(),
                };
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
        let _lock = self.lock()?;
        let mut rec = self.find(self.records()?, job_id)?;
        let explain = self.reconcile(&mut rec, &fetched)?.explain;
        Ok(json!({"job": rec.job, "explain": explain}))
    }
    fn queue(&self) -> Result<Value, String> {
        let view = self.workers()?;
        let snapshot = self.records()?;
        let needed: Vec<&Record> = snapshot
            .iter()
            .filter(|r| r.job.submitter == self.cfg.submitter && !r.job.terminal())
            .collect();
        let fetched = self.fetch_ads(&needed)?;
        let _lock = self.lock()?;
        let mut records: Vec<Record> = self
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
        let mut jobs = Vec::new();
        for rec in records.iter_mut() {
            let mut explain = self.reconcile(rec, &fetched)?.explain;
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
            jobs.push(json!({"job": rec.job, "explain": explain}));
        }
        // Always present, empty list included: absent and none are
        // different answers. Names only, never roots or capacities.
        Ok(json!({"jobs": jobs, "workers": view.workers,
                  "ambiguous_nodes": view.ambiguous_nodes,
                  "not_ready_nodes": view.not_ready.iter().map(|(n, _)| n).collect::<Vec<_>>()}))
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
        if rec.cluster.is_none() {
            // Nothing carries the FarmdJobId now, which doesn't prove
            // condor_submit never landed one. Calling it cancelled
            // would terminally hide a job that may still appear.
            return Err(format!(
                "scheduler-submit-unconfirmed: {} has no recorded schedd job to cancel and none carries FarmdJobId {} ({}); check the schedd before treating it as gone",
                rec.job.id,
                rec.job.id,
                unconfirmed_reason(&rec)
            ));
        }
        let idle = (rec.job.state == "queued").then(|| rec.job.attempts.clone());
        rec.cancel_tombstone = true;
        self.save(&rec)?;
        // The one tool call still under the lock, deliberately: it's a
        // mutation of the job this record just reconciled, and it's
        // bounded by one command timeout rather than one per job.
        // condor_submit stays there for the same reason.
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
fn job_generation(scratch: &Path) -> u64 {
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

/// A launcher refusal, answered exactly as a wrapper admission
/// refusal is: a written `could_not_run` result, its log, and an
/// empty upload, so the schedd retries instead of holding the job
/// for a missing declared output. A scratch whose envelope won't
/// parse gets the three files and no invented record.
pub(crate) fn refuse_scratch(scratch: &Path, node: &str, reason: &str) -> i32 {
    if !scratch.is_dir() {
        return COULD_NOT_RUN_EXIT;
    }
    let reason = truncate_str(&clean_text(reason), 4000);
    let _ = atomic_write(
        &scratch.join("farmd-job.log"),
        format!("[farmd could-not-run] {reason}\n").as_bytes(),
    );
    let _ = atomic_write(&scratch.join("farmd-upload.bin"), b"");
    let transfer = read_cap(&scratch.join("farmd-job.json"), 1 << 20)
        .filter(|b| b.len() <= 1 << 20)
        .and_then(|b| serde_json::from_slice::<Transfer>(&b).ok())
        .filter(|t| t.schema == TRANSFER_SCHEMA && validate_job(&t.job).is_ok());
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
            };
            let _ = atomic_write(
                &scratch.join("farmd-result.json"),
                serde_json::to_string_pretty(&result).unwrap().as_bytes(),
            );
            COULD_NOT_RUN_EXIT
        }
        None => {
            let _ = atomic_write(&scratch.join("farmd-result.json"), b"");
            1
        }
    }
}

/// The execute-side wrapper (`USER_JOB_WRAPPER`). HTCondor hands it
/// the transferred executable and arguments; both are ignored — the
/// job envelope names a profile, and the profile's argv, image, and
/// network come only from this box's worker config. Always leaves a
/// result, a log, and an upload file (possibly empty) for transfer.
/// The outcome is farmd's record; the exit code is only the retry
/// bit (#3068 htcondor-setup-retry): 75 for a
/// written `could_not_run`, 0 for a job that ran or aborted, and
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
    let envelope = read_cap(&scratch.join("farmd-job.json"), 1 << 20)
        .filter(|b| b.len() <= 1 << 20)
        .ok_or("farmd-job.json: missing or over 1 MiB")?;
    let transfer: Transfer =
        serde_json::from_slice(&envelope).map_err(|e| format!("farmd-job.json: {e}"))?;
    if transfer.schema != TRANSFER_SCHEMA {
        return Err(format!("bad-transfer: schema {:?}", transfer.schema));
    }
    validate_job(&transfer.job)?;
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
    Ok(if result.outcome == "could_not_run" {
        COULD_NOT_RUN_EXIT
    } else {
        0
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
    // The envelope is not farmd-authenticated (pool WRITE policy is,
    // see HTCONDOR.md), so its caps and shape are re-bounded here:
    // an unbounded quota must not size this box's RAM, and only a
    // fresh queued record is a job at all.
    if job.state != "queued"
        || !job.attempts.is_empty()
        || job.cancel_requested
        || !(1..=BLOB_CAP).contains(&transfer.upload_quota_bytes)
        || !(1..=64).contains(&transfer.upload_quota_files)
    {
        return Err(format!(
            "bad-transfer: state {} attempts {} upload quota {} bytes {} files",
            job.state,
            job.attempts.len(),
            transfer.upload_quota_bytes,
            transfer.upload_quota_files
        ));
    }
    if result.generation == 0 {
        return Err(
            "job-starts-unknown: .job.ad has no single NumJobStarts count of prior starts; nothing runs".into(),
        );
    }
    if result.generation > job.spec.max_attempts {
        return Err(format!(
            "attempts-exhausted: start {}, max_attempts {}; nothing runs",
            result.generation, job.spec.max_attempts
        ));
    }
    let cfg = worker::load_config(worker_config)?;
    // Arbitrary work first, and its signature before the tier or the
    // veto below: a hand-edited envelope with a changed command
    // reports authorization-signature-invalid on any box, which is
    // the case that proves WRITE alone isn't authority. A job that
    // passes still runs nothing here until feature-versioned
    // transfer, capability matching, and the launcher's own
    // judgement land in the HTCondor slice.
    if job.spec.arbitrary.is_some() {
        grants::vet_execute(&cfg, job, now_ms())?;
        return Err(grants::TRUSTED_UNPROVEN.into());
    }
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
    if cfg.veto_file.as_ref().is_some_and(|v| v.exists()) {
        return Err("vetoed: the local veto file exists".into());
    }
    // Ads are claims and config changes after matching: every term is
    // rechecked here, against this box's own config.
    let profile = job
        .spec
        .profile
        .as_deref()
        .and_then(|name| cfg.profiles.get(name))
        .ok_or_else(|| {
            format!(
                "profile-absent: {} is not configured here",
                job.spec.profile_label()
            )
        })?;
    if !profile.executor.devices.is_empty() {
        return Err(format!(
            "device-scheduler-unproven: profile {} grants a device; cooperation is assumed, but no device grant is proven there",
            job.spec.profile_label()
        ));
    }
    if profile.executor.identity.is_some() || profile.executor.build_mount {
        return Err(format!(
            "identity-scheduler-unproven: profile {} names a subordinate identity or a writable /build; cooperation is assumed, but neither is proven in its wrapper",
            job.spec.profile_label()
        ));
    }
    if !profile.executor.empty_mounts.is_empty() {
        return Err(format!(
            "empty-mount-scheduler-unproven: profile {} names an empty mount; cooperation is assumed, but an empty tmpfs isn't proven in this wrapper",
            job.spec.profile_label()
        ));
    }
    // Before seccomp, as in the attributes: delegation requires it.
    if profile.executor.delegated_cgroup {
        return Err(format!("delegated-cgroup-scheduler-unproven: profile {} names a delegated payload cgroup; cooperation is assumed, but this backend hasn't got the governed job root delegation needs, and nested cgroups aren't proven in this wrapper", job.spec.profile_label()));
    }
    if profile.executor.seccomp == "unconfined" {
        return Err(format!("seccomp-scheduler-unproven: profile {} names unconfined seccomp; cooperation is assumed, but dropping a syscall filter isn't proven in this wrapper", job.spec.profile_label()));
    }
    if profile.executor.unmask_proc {
        return Err(format!("unmask-scheduler-unproven: profile {} names unmasked /proc; cooperation is assumed, but unmasking /proc isn't proven in this wrapper", job.spec.profile_label()));
    }
    if profile.executor.systempaths_unconfined {
        return Err(format!("systempaths-scheduler-unproven: profile {} names unconfined system paths; cooperation is assumed, but that is not proven in this wrapper", job.spec.profile_label()));
    }
    if profile.executor.wall_timeout_only() {
        return Err(format!("limits-scheduler-unproven: profile {} names wall-timeout-only; the scheduler's own cgroup is the bound this backend leans on, and an uncapped container isn't proven in this wrapper", job.spec.profile_label()));
    }
    // After the profile's own refusals, deliberately: an identity
    // requires a governor, so checking the governor first would make
    // the identity refusal above unreachable and report the wrong
    // name for the shape the operator actually configured.
    if cfg.governor.is_some() {
        return Err("governor-scheduler-unproven: the landed governor admits for the reference worker; startd START-policy integration is a named gap, so a governed box runs no HTCondor job".into());
    }
    let r = &job.spec.resources;
    if (!cfg.allowed_submitters.is_empty() && !cfg.allowed_submitters.contains(&job.submitter))
        || !profile.classes.contains(&job.spec.class)
        || profile.network != job.spec.network
        || !job.spec.requirements.iter().all(|l| cfg.labels.contains(l))
        || r.millicores() > cfg.millicores()
        || r.memory_bytes > cfg.memory_bytes
        || r.disk_bytes > cfg.disk_bytes
    {
        return Err(format!(
            "admission-refused: profile {} class {} network {} needs {} millicores {} memory_bytes {} disk_bytes labels {:?}; this box configures classes {:?} network {} {} millicores",
            job.spec.profile_label(), job.spec.class, job.spec.network, r.millicores(),
            r.memory_bytes, r.disk_bytes, job.spec.requirements, profile.classes,
            profile.network, cfg.millicores()
        ));
    }
    if profile.cpuset {
        return Err("cpuset-scheduler-unproven: no allocated CPU set reaches the wrapper in this cut; quota and thread caps only".into());
    }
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
    let log_path = scratch.join("farmd-job.log");
    let (log_file, log_stop, drain) = worker::capped_log(&log_path, cap)?;
    let log_stdout = log_file.try_clone().map_err(|e| e.to_string())?;
    let plan = executor::plan(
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
        // A governed config refused above, whole.
        None,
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
        cmd.pre_exec(|| {
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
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
        format!("spawn profile {}: {e}", job.spec.profile_label())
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
    if outcome == "aborted" {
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
            if result.outcome == "succeeded" {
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
}
