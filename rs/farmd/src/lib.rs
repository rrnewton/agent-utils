//! A loopback-only pull-worker job farm prototype (#3008 job-farm-prototype).
//!
//! One server holds durable file-per-record state; workers dial out, claim
//! only when their local veto allows, run worker-configured profiles (a job
//! record never carries a command), renew a fenced lease, and return logs
//! and declared artifacts. Slice 1 claims no wide-area safety: the listener
//! refuses non-loopback addresses and there is no TLS. See
//! `ai_docs/plans/2026-12-12-job-farm-prototype.md`.
//!
//! Deliberate simplifications, all inside the plan's seams: the server
//! handles one connection at a time (that is the locked transaction, and a
//! slow loopback client can delay others until its read timeout), every
//! transaction reloads the records from disk, the log on the server is the
//! current/last attempt's (a fresh claim resets log and artifacts; attempt
//! history keeps the reasons), and a `get-log` verb joins the plan's verb
//! list because collecting a durable log needs it. The governor from the
//! handoff branch is not imported: the plan specifies a veto file in slice 1
//! and the scrubbed, staleness-bounded governor as a later admissibility
//! input, so no governor policy is copied here.

/// Command-line interface.
pub mod cli;
/// Queue server and its locked transactions.
pub mod server;
/// Pull worker.
pub mod worker;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Wire schema name.
pub const WIRE: &str = "farmd/wire/v1";
/// Job record schema name.
pub const JOB_SCHEMA: &str = "farmd/job/v1";
/// Largest JSON header line, bytes.
pub const HEADER_CAP: u64 = 64 * 1024;
/// Largest blob on the wire, bytes (bundles; logs/artifacts have own caps).
pub const BLOB_CAP: u64 = 512 * 1024 * 1024;
/// Job classes.
pub const CLASSES: [&str; 4] = ["ci", "benchmark", "batch", "backfill"];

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

/// Whether `s` is a declared output path: relative, no `..`, no empty part.
pub fn safe_output(s: &str) -> bool {
    !s.is_empty()
        && !s.starts_with('/')
        && s.split('/').all(|p| !p.is_empty() && p != "." && p != "..")
}

/// Publish `bytes` at `path` by write-temp, fsync, rename.
pub fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let dir = path.parent().ok_or("no parent directory")?;
    std::fs::create_dir_all(dir).map_err(|e| format!("mkdir {}: {e}", dir.display()))?;
    let tmp = dir.join(format!(".tmp-{}-{}", std::process::id(), now_ms()));
    {
        let mut f =
            std::fs::File::create(&tmp).map_err(|e| format!("create {}: {e}", tmp.display()))?;
        f.write_all(bytes)
            .and_then(|()| f.sync_all())
            .map_err(|e| format!("write {}: {e}", tmp.display()))?;
    }
    std::fs::rename(&tmp, path).map_err(|e| format!("rename to {}: {e}", path.display()))
}

/// Declared job resources.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Resources {
    /// CPUs.
    pub cpus: u64,
    /// Memory, bytes.
    pub memory_bytes: u64,
    /// Disk, bytes.
    pub disk_bytes: u64,
    /// Needs an otherwise empty worker.
    pub exclusive: bool,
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
    pub bytes: u64,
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
}

impl Job {
    /// Whether no further work will happen.
    pub fn terminal(&self) -> bool {
        !matches!(self.state.as_str(), "queued" | "running")
    }
}

/// A profile as advertised by a worker (never its argv).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProfileAd {
    /// Profile name.
    pub name: String,
    /// Classes it may run.
    pub classes: Vec<String>,
}

/// What a worker advertises on every claim poll, vetoed and full included,
/// so `queue --explain` reads the same records the claim pass reads.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Advertisement {
    /// Labels carried.
    pub labels: Vec<String>,
    /// Profiles configured.
    pub profiles: Vec<ProfileAd>,
    /// Submitters allowed; empty means any authenticated submitter.
    pub allowed_submitters: Vec<String>,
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
    /// A slot is free, no exclusive job runs, and no veto stands.
    pub can_claim: bool,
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
}

impl ServerConfig {
    /// Defaults: 15 s lease, 30 min protection, 8 MiB log, 64 MiB artifacts.
    pub fn new(state: PathBuf) -> Self {
        let credits_ms = [
            ("ci", 7_200_000),
            ("benchmark", 3_600_000),
            ("batch", 600_000),
            ("backfill", 0),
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
        }
    }
}

/// One wire request header; raw blob bytes follow the JSON line.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    /// [`WIRE`].
    pub schema: String,
    /// Verb name.
    pub verb: String,
    /// Bearer token (loopback only; never logged or stored).
    pub token: Option<String>,
    /// Verb body, strict per verb.
    pub body: serde_json::Value,
    /// Blob length following the header.
    pub blob_len: u64,
    /// Blob SHA-256, when a blob follows.
    pub blob_sha256: Option<String>,
}

/// One wire response header; raw blob bytes follow the JSON line.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Response {
    /// [`WIRE`].
    pub schema: String,
    /// Success.
    pub ok: bool,
    /// Named refusal, when not ok.
    pub error: Option<String>,
    /// Result body.
    pub body: serde_json::Value,
    /// Blob length following the header.
    pub blob_len: u64,
    /// Blob SHA-256, when a blob follows.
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

/// Read and hash-check a blob. A mismatch is a refusal before any state moves.
pub fn read_blob(r: &mut impl Read, len: u64, sha: &Option<String>) -> Result<Vec<u8>, String> {
    if len > BLOB_CAP {
        return Err(format!("blob-too-large: {len} bytes over cap {BLOB_CAP}"));
    }
    let mut blob = vec![0u8; len as usize];
    r.read_exact(&mut blob)
        .map_err(|e| format!("read blob of {len} bytes: {e}"))?;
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

/// One request per connection. Returns the body and blob, or the named refusal.
pub fn request(
    addr: &str,
    token: Option<&str>,
    verb: &str,
    body: serde_json::Value,
    blob: &[u8],
) -> Result<(serde_json::Value, Vec<u8>), String> {
    let mut stream = TcpStream::connect(addr).map_err(|e| format!("connect {addr}: {e}"))?;
    stream.set_read_timeout(Some(Duration::from_secs(60))).ok();
    let req = Request {
        schema: WIRE.into(),
        verb: verb.into(),
        token: token.map(str::to_string),
        body,
        blob_len: blob.len() as u64,
        blob_sha256: (!blob.is_empty()).then(|| sha256_hex(blob)),
    };
    let line = serde_json::to_string(&req).map_err(|e| e.to_string())?;
    stream
        .write_all(line.as_bytes())
        .and_then(|()| stream.write_all(b"\n"))
        .and_then(|()| stream.write_all(blob))
        .map_err(|e| format!("write request: {e}"))?;
    let mut r = BufReader::new(stream);
    let resp: Response = serde_json::from_str(read_header_line(&mut r)?.trim())
        .map_err(|e| format!("malformed response: {e}"))?;
    let bytes = read_blob(&mut r, resp.blob_len, &resp.blob_sha256)?;
    if resp.ok {
        Ok((resp.body, bytes))
    } else {
        Err(resp
            .error
            .unwrap_or_else(|| "refused without a name".into()))
    }
}

/// Read a token from a mode-600 file; a wider mode refuses by name.
pub fn read_token_file(path: &Path) -> Result<String, String> {
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(path)
        .map_err(|e| format!("token file {}: {e}", path.display()))?
        .permissions()
        .mode()
        & 0o777;
    if mode & 0o077 != 0 {
        return Err(format!(
            "token-file-mode: {} is {mode:03o}, must be 600",
            path.display()
        ));
    }
    let t = std::fs::read_to_string(path)
        .map_err(|e| e.to_string())?
        .trim()
        .to_string();
    if t.is_empty() {
        return Err("token file is empty".into());
    }
    Ok(t)
}
