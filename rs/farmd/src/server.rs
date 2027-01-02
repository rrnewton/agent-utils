//! Queue server: connections are read concurrently (authenticated and
//! capped from the header, under an overall deadline), then each verb is
//! one locked transaction over the job records in memory, which every write also
//! puts on disk. Transport (the TCP loop in
//! [`serve`]) stays separate from [`handle`], so the same verbs can later be
//! served over stdio behind an SSH forced command.

use crate::scheduler::QueueControl;
use crate::*;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{BufReader, Read, Seek, SeekFrom, Write};
use std::net::{SocketAddr, TcpListener};
use std::os::unix::io::AsRawFd;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

pub(crate) fn dirs(state: &Path) -> Result<(), String> {
    secure_state_root(state)?;
    for d in [
        "jobs",
        "blobs",
        "logs",
        "workers",
        "tokens",
        WAITING,
        "pairings",
        "staging",
        "priorities",
        "accounting",
        "collected",
    ] {
        std::fs::create_dir_all(state.join(d)).map_err(|e| format!("mkdir {d}: {e}"))?;
    }
    Ok(())
}

fn load_dir<T: serde::de::DeserializeOwned>(dir: &Path) -> Result<Vec<(String, T)>, String> {
    record_paths(dir)?
        .into_iter()
        .map(|p| Ok((stem(&p), load_record(&p)?)))
        .collect()
}

fn stem(p: &Path) -> String {
    p.file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}

fn load_record<T: serde::de::DeserializeOwned>(p: &Path) -> Result<T, String> {
    let text =
        std::fs::read_to_string(p).map_err(|e| format!("corrupt-record: {}: {e}", p.display()))?;
    serde_json::from_str(&text).map_err(|e| format!("corrupt-record: {}: {e}", p.display()))
}

fn record_paths(dir: &Path) -> Result<Vec<PathBuf>, String> {
    let mut paths: Vec<PathBuf> = std::fs::read_dir(dir)
        .map_err(|e| format!("read {}: {e}", dir.display()))?
        .map(|e| e.map(|e| e.path()))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("read {}: {e}", dir.display()))?
        .into_iter()
        .filter(|p| p.extension().is_some_and(|x| x == "json"))
        .collect();
    paths.sort();
    Ok(paths)
}

/// What tells one version of a record file from the next: every write is a
/// new file, renamed into place.
type Stamp = (u64, u64, i64, i64, i64, i64);

fn stamp(p: &Path) -> Result<Stamp, String> {
    use std::os::unix::fs::MetadataExt;
    let m = std::fs::metadata(p).map_err(|e| format!("corrupt-record: {}: {e}", p.display()))?;
    Ok((
        m.ino(),
        m.len(),
        m.mtime(),
        m.mtime_nsec(),
        m.ctime(),
        m.ctime_nsec(),
    ))
}

/// The job records of one state directory, as the last request left them.
struct KeptJobs {
    /// The directory's stamp: a renamed or removed file changes it.
    dir: Stamp,
    /// When every file's own stamp was last compared.
    compared: Instant,
    files: HashMap<PathBuf, (Stamp, Record)>,
    /// All of them, checked, by sequence.
    list: Vec<Record>,
}

/// Only this server writes job records (it holds the one-server lock), so it
/// keeps them in memory and changes its copy with each write. Reading or even
/// looking at a thousand files for every request kept it busy.
static JOBS: Mutex<Option<HashMap<PathBuf, KeptJobs>>> = Mutex::new(None);

/// A record changed by hand is noticed within this time.
const COMPARE_EVERY: Duration = Duration::from_secs(10);

/// Every job by sequence, from memory unless something else touched the files.
fn jobs(state: &Path) -> Result<Vec<Record>, String> {
    let mut all = JOBS.lock().unwrap_or_else(|e| e.into_inner());
    let all = all.get_or_insert_with(HashMap::new);
    let dir = stamp(&state.join("jobs"))?;
    if let Some(k) = all.get(state) {
        if k.dir == dir && k.compared.elapsed() < COMPARE_EVERY {
            return Ok(k.list.clone());
        }
    }
    let files = all.remove(state).map(|k| k.files).unwrap_or_default();
    let kept = compare_jobs(state, dir, files)?;
    let list = kept.list.clone();
    all.insert(state.to_path_buf(), kept);
    Ok(list)
}

/// Every job record on disk, reading only the files that changed. A file
/// younger than a second is read again next time: a later write could carry
/// the same stamp, because the file system's clock is coarse.
fn compare_jobs(
    state: &Path,
    dir: Stamp,
    mut old: HashMap<PathBuf, (Stamp, Record)>,
) -> Result<KeptJobs, String> {
    let (mut files, mut rows) = (HashMap::new(), Vec::new());
    for p in record_paths(&state.join("jobs"))? {
        let now = stamp(&p)?;
        let job = match old.remove(&p) {
            Some((then, job)) if then == now => job,
            _ => {
                let job = Record::from(load_record::<Job>(&p)?);
                validate_job(&job)?;
                job
            }
        };
        rows.push((stem(&p), job.clone()));
        if now_ms() as i64 - (now.4 * 1000 + now.5 / 1_000_000) > 1000 {
            files.insert(p, (now, job));
        }
    }
    let mut list = checked(rows, |j: &Record| &j.id, |_| Ok(()))?;
    list.sort_by_key(|j| j.sequence);
    let mut keys = HashSet::new();
    if list.windows(2).any(|w| w[0].sequence == w[1].sequence)
        || list
            .iter()
            .any(|j| !keys.insert((j.submitter.as_str(), j.spec.idempotency_key.as_str())))
    {
        return Err("corrupt-record: duplicate job sequence or idempotency key".into());
    }
    Ok(KeptJobs {
        dir,
        compared: Instant::now(),
        files,
        list,
    })
}

/// Change one job's file with `write`, and the kept list with it. Whatever
/// does not fit the list as it stands makes the next request compare all files.
fn change_job(
    state: &Path,
    sequence: u64,
    now: Option<Record>,
    write: impl FnOnce(&Path) -> Result<(), String>,
    file: &Path,
) -> Result<(), String> {
    let mut all = JOBS.lock().unwrap_or_else(|e| e.into_inner());
    let dir = state.join("jobs");
    let kept = all
        .as_mut()
        .and_then(|a| a.remove(state))
        .filter(|k| stamp(&dir).is_ok_and(|s| s == k.dir));
    write(file)?;
    let Some(mut k) = kept else { return Ok(()) };
    k.files.remove(file);
    match (k.list.binary_search_by_key(&sequence, |j| j.sequence), now) {
        (Ok(i), Some(j)) if k.list[i].id == j.id => k.list[i] = j,
        (Ok(i), None) => drop(k.list.remove(i)),
        (Err(i), Some(j)) if i == k.list.len() => k.list.push(j),
        _ => return Ok(()),
    }
    k.dir = stamp(&dir)?;
    if let Some(a) = all.as_mut() {
        a.insert(state.to_path_buf(), k);
    }
    Ok(())
}

fn checked<T>(
    rows: Vec<(String, T)>,
    id: impl Fn(&T) -> &str,
    validate: impl Fn(&T) -> Result<(), String>,
) -> Result<Vec<T>, String> {
    let mut out = Vec::new();
    // Hash sets throughout: these checks run under the transaction
    // lock on every verb, health included, so a quadratic scan at
    // configured maxima would hold the lock against renew/report.
    let mut seen = HashSet::new();
    for (stem, rec) in rows {
        validate(&rec)?;
        if stem != id(&rec) || !seen.insert(id(&rec).to_string()) {
            return Err(format!(
                "corrupt-record: duplicate or misfiled id {:?} in {stem}.json",
                id(&rec)
            ));
        }
        out.push(rec);
    }
    Ok(out)
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct WorkerViewGrant {
    worker: String,
    client_sha256: String,
    worker_sha256: String,
}

/// Bind a dashboard client to a named worker without granting fleet queue access.
pub fn bind_worker_view(state: &Path, client: &str, worker: &str) -> Result<(), String> {
    if !safe_id(client) || !safe_id(worker) {
        return Err("bad-worker-view: use safe client and worker ids".into());
    }
    let _lock = txn_lock(state)?;
    let tokens = token_records(state)?;
    let client = tokens
        .iter()
        .find(|t| t.id == client && t.role == "client")
        .ok_or("bad-worker-view: registered client credential required")?;
    let worker = tokens
        .iter()
        .find(|t| t.id == worker && t.role == "worker")
        .ok_or("bad-worker-view: registered worker credential required")?;
    let grant = WorkerViewGrant {
        worker: worker.id.clone(),
        client_sha256: client.sha256.clone(),
        worker_sha256: worker.sha256.clone(),
    };
    let dir = state.join("worker-views");
    std::fs::create_dir_all(&dir).map_err(|e| format!("worker-view directory: {e}"))?;
    atomic_write(&dir.join(&client.id), &serde_json::to_vec(&grant).unwrap())
}

fn worker_view(state: &Path, who: &TokenRecord) -> Result<Option<String>, String> {
    if who.role == "admin" {
        return Ok(None);
    }
    if who.role == "client" {
        match std::fs::read(state.join("worker-views").join(&who.id)) {
            Ok(bytes) => {
                let grant: WorkerViewGrant = serde_json::from_slice(&bytes)
                    .map_err(|_| "bad-worker-view: unreadable grant")?;
                if !safe_id(&grant.worker) {
                    return Err("bad-worker-view: invalid worker id".into());
                }
                // Do not transfer a grant when a pairing rotates either credential.
                if grant.client_sha256 == who.sha256 {
                    let path = state.join("tokens").join(format!("{}.json", grant.worker));
                    if let Ok(bytes) = std::fs::read(path) {
                        let worker: TokenRecord = serde_json::from_slice(&bytes)
                            .map_err(|_| "bad-worker-view: unreadable worker record")?;
                        if worker.id == grant.worker
                            && worker.role == "worker"
                            && worker.sha256 == grant.worker_sha256
                        {
                            return Ok(Some(grant.worker));
                        }
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("read-worker-view: {e}")),
        }
    }
    Ok(Some(who.id.clone()))
}

/// The one worker a client or worker credential may see, `None` for the
/// roles that see the whole farm.
fn own_worker(state: &Path, who: &TokenRecord) -> Result<Option<String>, String> {
    if matches!(who.role.as_str(), "client" | "worker") {
        worker_view(state, who)
    } else {
        Ok(None)
    }
}

/// One job as `worker-jobs` reports it.
fn worker_job_row(j: &Job, now: u64) -> Value {
    let last = j.attempts.last().filter(|_| j.state == "running");
    json!({
        "id": j.id,
        "label": j.spec.label,
        "profile": j.spec.profile,
        "class": j.spec.class,
        "category": j.spec.category,
        "state": j.state,
        "worker": last.map(|a| &a.worker),
        "started_ms": last.map(|a| a.started_ms),
        "running_ms": last.map(|a| now.saturating_sub(a.started_ms)),
        "progress": j.progress,
        "cpu_millicores": j.spec.resources.millicores(),
        "memory_bytes": j.spec.resources.memory_bytes,
        "gpu": crate::fleet::wants_gpu(j),
    })
}

/// Queued jobs listed in one `worker-jobs` reply; `queued` counts them all.
const QUEUED_ROWS: usize = 50;

fn worker_records(state: &Path) -> Result<Vec<WorkerRecord>, String> {
    let mut v = checked(
        load_dir(&state.join("workers"))?,
        |w: &WorkerRecord| &w.id,
        validate_worker,
    )?;
    // Sort by worker ID rather than filename: `a-b.json` sorts before `a.json`
    // because ASCII '-' (45) < '.' (46), whereas paginated queue cursors
    // require strictly ascending worker IDs (`"a" < "a-b"`).
    v.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(v)
}

fn token_records(state: &Path) -> Result<Vec<TokenRecord>, String> {
    let v = checked(
        load_dir(&state.join("tokens"))?,
        |t: &TokenRecord| &t.id,
        validate_token,
    )?;
    let mut hashes = HashSet::new();
    if v.iter().any(|t| !hashes.insert(t.sha256.as_str())) {
        return Err("corrupt-record: duplicate token hash".into());
    }
    Ok(v)
}

/// The transaction lock, held by `handle` itself (and mint/identity), so
/// claim/sequence/fencing are safe under any transport, not just this TCP
/// loop. A file lock: stdio-per-connection would take the same one.
pub(crate) fn txn_lock(state: &Path) -> Result<std::fs::File, String> {
    txn_lock_wait(state, Duration::from_secs(30))
}

fn txn_lock_wait(state: &Path, wait: Duration) -> Result<std::fs::File, String> {
    dirs(state)?;
    let f = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(state.join("transaction.lock"))
        .map_err(|e| e.to_string())?;
    // A bounded wait, never an indefinite queue behind another holder.
    let deadline = Instant::now() + wait;
    loop {
        if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            return Ok(f);
        }
        if Instant::now() >= deadline {
            return Err(format!(
                "transaction-lock-timeout: not free within {}ms",
                wait.as_millis()
            ));
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// The server's Ed25519 identity, created mode 600 in the state on first
/// use. Clients pin the public half and verify a fresh nonce signature
/// before sending a token.
fn signing_key(state: &Path) -> Result<ed25519_dalek::SigningKey, String> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let _lock = txn_lock(state)?;
    let path = state.join("identity.key");
    if !path.exists() {
        let mut seed = [0u8; 32];
        std::fs::File::open("/dev/urandom")
            .and_then(|mut f| std::io::Read::read_exact(&mut f, &mut seed))
            .map_err(|e| format!("urandom: {e}"))?;
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
            .map_err(|e| format!("identity: {e}"))?;
        f.write_all(format!("{}\n", hex(&seed)).as_bytes())
            .and_then(|()| f.sync_all())
            .map_err(|e| format!("identity: {e}"))?;
    }
    let mode = std::fs::metadata(&path)
        .map_err(|e| e.to_string())?
        .permissions()
        .mode()
        & 0o777;
    if mode & 0o077 != 0 {
        return Err(format!(
            "identity-permissions: {} is {mode:03o}, must be 600",
            path.display()
        ));
    }
    let text = std::fs::read_to_string(&path).map_err(|e| e.to_string())?;
    let seed = unhex::<32>(text.trim()).ok_or("corrupt-record: identity.key")?;
    Ok(ed25519_dalek::SigningKey::from_bytes(&seed))
}

fn effective_releases_dir(cfg: &ServerConfig) -> Option<PathBuf> {
    if let Some(ref d) = cfg.releases_dir {
        if d.is_dir() {
            return Some(d.clone());
        }
        return None;
    }
    let default_dir = cfg.state.join("releases");
    default_dir.is_dir().then_some(default_dir)
}

#[derive(Deserialize)]
struct ReleaseOverride {
    file: String,
    version: String,
    #[serde(default)]
    signature: Option<String>,
    #[serde(default)]
    sha256: Option<String>,
    #[serde(default)]
    expires_ms: Option<u64>,
}

struct ReleaseCandidate {
    platform: String,
    path: PathBuf,
    version: String,
    sig_override: Option<String>,
    hash_override: Option<String>,
    expires_ms: Option<u64>,
}

/// Compute SHA-256 of a file by streaming 64 KiB chunks (never reads a 64 MiB
/// binary wholly into RAM — HIGH-3).
fn sha256_file(path: &Path) -> Result<(String, u64), String> {
    use sha2::{Digest, Sha256};
    let mut f = std::fs::File::open(path).map_err(|e| format!("open {}: {e}", path.display()))?;
    let mut h = Sha256::new();
    let mut buf = [0u8; 65_536];
    let mut total = 0u64;
    loop {
        let n = f
            .read(&mut buf)
            .map_err(|e| format!("read {}: {e}", path.display()))?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
        total = total.saturating_add(n as u64);
    }
    Ok((hex(&h.finalize()), total))
}

#[derive(Clone, PartialEq, Eq)]
struct ReleaseDirStamp {
    dir: PathBuf,
    files: Vec<(String, u64, u128)>,
}

struct CachedReleases {
    stamp: ReleaseDirStamp,
    manifest: self_update::ReleaseManifest,
    paths: BTreeMap<String, PathBuf>,
}

static RELEASE_CACHE: std::sync::OnceLock<Mutex<Option<CachedReleases>>> =
    std::sync::OnceLock::new();

fn dir_stamp(dir: &Path) -> ReleaseDirStamp {
    let mut files = Vec::new();
    if let Ok(entries) = std::fs::read_dir(dir) {
        for e in entries.flatten() {
            let Ok(meta) = e.metadata() else { continue };
            if !meta.is_file() {
                continue;
            }
            let mtime = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_nanos());
            files.push((
                e.file_name().to_string_lossy().into_owned(),
                meta.len(),
                mtime,
            ));
        }
    }
    files.sort();
    ReleaseDirStamp {
        dir: dir.to_path_buf(),
        files,
    }
}

/// Computers whose updates the operator holds back: `<state>/update-holds.json`
/// is a JSON list of token ids. A held id is offered no release, which every
/// client already treats as "nothing new". A file that exists but can't be read
/// as such a list holds everybody back: a typing error must never publish.
fn updates_held(state: &Path, id: &str) -> bool {
    let path = state.join("update-holds.json");
    let held = match std::fs::read(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return false,
        Err(e) => Err(e.to_string()),
        Ok(raw) => serde_json::from_slice::<Vec<String>>(&raw).map_err(|e| e.to_string()),
    };
    match held {
        Ok(ids) => ids.iter().any(|h| h == id),
        Err(e) => {
            eprintln!(
                "farmd serve: {}: {e}; no updates offered to anyone",
                path.display()
            );
            true
        }
    }
}

/// The releases offered to the token `id`.
fn releases_for(
    cfg: &ServerConfig,
    id: &str,
) -> (self_update::ReleaseManifest, BTreeMap<String, PathBuf>) {
    let (mut manifest, mut paths) = scan_releases(cfg);
    if updates_held(&cfg.state, id) {
        manifest.releases.clear();
        paths.clear();
    }
    (manifest, paths)
}

/// Scan pre-signed releases declared in `<releases_dir>/releases.json`
/// (cached by directory stat fingerprint and streaming SHA-256 in 64 KiB
/// chunks so request handlers never re-read 64 MiB binaries into RAM or hold
/// `txn_lock` — HIGH-3).
///
/// The live farm server NEVER holds the release-signing private key and NEVER
/// auto-signs binaries with its transport `identity.key` (HIGH-2): any entry
/// without an explicit 128-hex offline signature in `releases.json` is refused.
fn scan_releases(cfg: &ServerConfig) -> (self_update::ReleaseManifest, BTreeMap<String, PathBuf>) {
    let Some(dir) = effective_releases_dir(cfg) else {
        return (
            self_update::ReleaseManifest {
                schema: self_update::RELEASE_SCHEMA.into(),
                server_version: env!("CARGO_PKG_VERSION").into(),
                releases: Vec::new(),
            },
            BTreeMap::new(),
        );
    };
    let stamp = dir_stamp(&dir);
    let cache = RELEASE_CACHE.get_or_init(|| Mutex::new(None));
    if let Ok(g) = cache.lock() {
        if let Some(ref cached) = *g {
            if cached.stamp == stamp {
                return (cached.manifest.clone(), cached.paths.clone());
            }
        }
    }
    let mut entries = Vec::new();
    let mut paths = BTreeMap::new();
    let mut candidates: Vec<ReleaseCandidate> = Vec::new();
    let manifest_path = dir.join("releases.json");
    if let Ok(text) = std::fs::read_to_string(&manifest_path) {
        if let Ok(map) = serde_json::from_str::<BTreeMap<String, ReleaseOverride>>(&text) {
            for (platform, ov) in map {
                let fname = Path::new(&ov.file)
                    .file_name()
                    .map(PathBuf::from)
                    .unwrap_or_default();
                if fname.as_os_str().is_empty() {
                    continue;
                }
                // Refuse any entry that is not pre-signed offline (HIGH-2).
                let Some(sig) = ov.signature.filter(|s| unhex::<64>(s.trim()).is_some()) else {
                    continue;
                };
                candidates.push(ReleaseCandidate {
                    platform,
                    path: dir.join(fname),
                    version: ov.version,
                    sig_override: Some(sig),
                    hash_override: ov.sha256,
                    expires_ms: ov.expires_ms,
                });
            }
        }
    }
    for c in candidates {
        let Some(signature) = c.sig_override else {
            continue;
        };
        let Ok(meta) = std::fs::metadata(&c.path) else {
            continue;
        };
        if !meta.is_file() || meta.len() == 0 || meta.len() > self_update::RELEASE_MAX_BYTES {
            continue;
        }
        let Ok((computed_sha, size)) = sha256_file(&c.path) else {
            continue;
        };
        let sha256 = c.hash_override.unwrap_or(computed_sha);
        entries.push(self_update::ReleaseEntry {
            platform: c.platform.clone(),
            version: c.version,
            sha256,
            size,
            signature,
            expires_ms: c.expires_ms,
        });
        paths.insert(c.platform, c.path);
    }
    let manifest = self_update::ReleaseManifest {
        schema: self_update::RELEASE_SCHEMA.into(),
        server_version: env!("CARGO_PKG_VERSION").into(),
        releases: entries,
    };
    if let Ok(mut g) = cache.lock() {
        *g = Some(CachedReleases {
            stamp,
            manifest: manifest.clone(),
            paths: paths.clone(),
        });
    }
    (manifest, paths)
}

/// Public identity key (64 hex) clients pin with `--server-key`.
pub fn identity(state: &Path) -> Result<String, String> {
    Ok(hex(signing_key(state)?.verifying_key().as_bytes()))
}

// Keep queue priority outside the strict Job wire record understood by old workers.
fn priority_path(state: &Path, job: &Job) -> PathBuf {
    state.join("priorities").join(format!("{}.json", job.id))
}

fn job_priority(state: &Path, job: &Job) -> Result<i32, String> {
    match std::fs::read(priority_path(state, job)) {
        Ok(bytes) => {
            serde_json::from_slice(&bytes).map_err(|e| format!("corrupt-priority: {}: {e}", job.id))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(0),
        Err(e) => Err(format!("read-priority: {}: {e}", job.id)),
    }
}

/// Compute effective CAS + OCI image-cache locality weight for a calling worker
/// claiming `j`. Purely a soft ranking tie-breaker (lower is better): warm local
/// CAS artifacts and locally cached `oci_image` digests score `0`, while cold
/// images incur [`OCI_COLD_IMAGE_WEIGHT`] without ever blocking cold workers.
fn claim_locality_weight(
    j: &Job,
    worker_id: &str,
    worker_zone: Option<&str>,
    cached_oci_digests: &[String],
) -> u64 {
    use crate::cas_resolver::{estimate_transfer_weight, ResolutionTier};
    let cas_weight = j.resolved_artifact_inputs.iter().fold(0u64, |acc, art| {
        let tier = if art.peer_worker_id.as_deref() == Some(worker_id) {
            ResolutionTier::LocalCas
        } else if worker_zone.is_some() && worker_zone == art.peer_net_zone.as_deref() {
            ResolutionTier::SameZonePeer
        } else {
            ResolutionTier::PresignedRemote
        };
        acc.saturating_add(estimate_transfer_weight(art.bytes.unwrap_or(1), tier))
    });
    let oci_weight = match j.spec.oci_image.as_deref().and_then(oci_image_digest) {
        Some(digest) if cached_oci_digests.iter().any(|d| d == digest) => 0,
        Some(_) => OCI_COLD_IMAGE_WEIGHT,
        None => 0,
    };
    cas_weight.saturating_add(oci_weight)
}

/// Attach ephemeral Tier 1 same-zone peer CAS URLs and single-digest RFC 2104
/// HMAC-SHA256 bearer tokens onto a claimed job's `resolved_artifact_inputs`.
///
/// Strict locality guard: credentials are minted ONLY when the claiming worker's
/// `net_zone` is non-empty and matches the producer worker's `net_zone` (never
/// cross-zone, never persisted to disk).
fn attach_claim_cas_peers(
    state: &Path,
    cfg: &ServerConfig,
    granted_job: &mut Job,
    claimer_id: &str,
    claimer_zone: Option<&str>,
    workers: &[WorkerRecord],
    now: u64,
) {
    let Some(zone) = claimer_zone else {
        return;
    };
    if granted_job.resolved_artifact_inputs.is_empty() {
        return;
    }
    let has_same_zone_peer = granted_job.resolved_artifact_inputs.iter().any(|art| {
        art.peer_net_zone.as_deref() == Some(zone)
            && art.peer_worker_id.as_deref() != Some(claimer_id)
    });
    if !has_same_zone_peer {
        return;
    }
    let Ok(tokens) = token_records(state) else {
        return;
    };
    let worker_map: BTreeMap<&str, &WorkerRecord> =
        workers.iter().map(|w| (w.id.as_str(), w)).collect();
    let token_map: BTreeMap<&str, &TokenRecord> = tokens
        .iter()
        .filter(|t| t.role == "worker")
        .map(|t| (t.id.as_str(), t))
        .collect();
    let ttl_secs = (cfg.lease_ms / 1000).clamp(60, 900);
    let expires = (now / 1000).saturating_add(ttl_secs);

    for art in &mut granted_job.resolved_artifact_inputs {
        art.peer_url = None;
        art.peer_token = None;
        art.peer_token_expires_unix_secs = None;
        if art.peer_net_zone.as_deref() != Some(zone) {
            continue;
        }
        let Some(peer_wid) = art.peer_worker_id.as_deref() else {
            continue;
        };
        if peer_wid == claimer_id {
            continue;
        }
        let Some(&pw) = worker_map.get(peer_wid) else {
            continue;
        };
        if pw.ad.net_zone.as_deref() != Some(zone) {
            continue;
        }
        let Some(peer_url) = pw.ad.cas_peer_url.as_deref() else {
            continue;
        };
        let Some(&ptok) = token_map.get(peer_wid) else {
            continue;
        };
        let secret = crate::cas_resolver::derive_peer_hmac_secret(&ptok.sha256);
        if let Ok(tok) = crate::cas_resolver::mint_peer_token(&secret, &art.sha256, expires) {
            art.peer_url = Some(peer_url.to_string());
            art.peer_token = Some(tok);
            art.peer_token_expires_unix_secs = Some(expires);
        }
    }
}

fn save_job(state: &Path, j: &Job) -> Result<(), String> {
    // Closed under our own writes: nothing reaches disk that the loader
    // would refuse, whatever a verb forgot to check.
    validate_job(j)?;
    write_job(state, j)
}

/// Durable reference-server dependency graph record (`<state>/graphs/<id>.json`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReferenceGraphRecord {
    schema: String,
    id: String,
    sequence: u64,
    submitter: String,
    idempotency_key: String,
    body_sha256: String,
    submitted_ms: u64,
    nodes: Vec<crate::dag::GraphNodeLink>,
}

fn load_reference_graphs(state: &Path) -> Result<Vec<ReferenceGraphRecord>, String> {
    let dir = state.join("graphs");
    if !dir.is_dir() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    let entries = std::fs::read_dir(&dir).map_err(|e| format!("read graphs dir: {e}"))?;
    for entry in entries {
        let entry = entry.map_err(|e| format!("graphs dir entry: {e}"))?;
        let path = entry.path();
        if path.extension().and_then(|s| s.to_str()) != Some("json") {
            continue;
        }
        let bytes =
            std::fs::read(&path).map_err(|e| format!("read graph {}: {e}", path.display()))?;
        let rec: ReferenceGraphRecord = serde_json::from_slice(&bytes)
            .map_err(|e| format!("corrupt-graph {}: {e}", path.display()))?;
        out.push(rec);
    }
    out.sort_by_key(|g| g.sequence);
    Ok(out)
}

fn save_reference_graph(state: &Path, g: &ReferenceGraphRecord) -> Result<(), String> {
    atomic_write(
        &state.join("graphs").join(format!("{}.json", g.id)),
        serde_json::to_string_pretty(g).unwrap().as_bytes(),
    )
}

/// Reconcile all reference-server DAGs against current job states:
/// - When every parent of a `waiting` child has reached `succeeded`, resolve its
///   `artifact_inputs` from parents' uploaded artifacts (attaching `sha256`,
///   zero-leak `blob_key`, `bytes`, `peer_worker_id`, and `peer_net_zone`) and
///   unblock it to `queued` (or fail-closed to `blocked` if a required parent
///   artifact is missing or disagrees with a pinned digest).
/// - When any parent reaches a failed/cancelled/aborted/blocked terminal state,
///   fail-fast transition all downstream `waiting` nodes to `blocked`.
fn reconcile_reference_graphs(
    state: &Path,
    all: &mut [Record],
    workers: &[WorkerRecord],
    now: u64,
) -> Result<(), String> {
    let graphs = load_reference_graphs(state)?;
    if graphs.is_empty() {
        return Ok(());
    }
    let job_states: BTreeMap<String, String> = all
        .iter()
        .map(|j| (j.id.clone(), j.state.clone()))
        .collect();
    let job_idx: BTreeMap<String, usize> = all
        .iter()
        .enumerate()
        .map(|(i, j)| (j.id.clone(), i))
        .collect();
    let worker_zones: BTreeMap<&str, &str> = workers
        .iter()
        .filter_map(|w| Some((w.id.as_str(), w.ad.net_zone.as_deref()?)))
        .collect();

    for g in &graphs {
        let resolved = crate::dag::resolve_dag_node_states(&g.nodes, &job_states);
        let node_to_job_id: BTreeMap<&str, &str> = g
            .nodes
            .iter()
            .map(|n| (n.node.as_str(), n.job_id.as_str()))
            .collect();

        for link in &g.nodes {
            let Some(&idx) = job_idx.get(&link.job_id) else {
                continue;
            };
            if all[idx].state != "waiting" {
                continue;
            }
            let Some(next) = resolved.get(&link.node) else {
                continue;
            };
            if next.state == "blocked" {
                let j = &mut all[idx];
                j.state = "blocked".into();
                j.result_reason = Some(next.reason.clone());
                j.updated_ms = now;
                save_job(state, j)?;
                continue;
            }
            if next.state != "queued" {
                continue;
            }

            // All parents reached `succeeded`: resolve parent CAS artifact handles before unblocking.
            let mut handed_off: Vec<ResolvedArtifactInput> = Vec::new();
            let mut block_reason: Option<String> = None;
            for art in &link.artifact_inputs {
                match (&art.from_node, &art.output) {
                    (Some(from_node), Some(output)) => {
                        let parent_job = node_to_job_id
                            .get(from_node.as_str())
                            .and_then(|jid| job_idx.get(*jid))
                            .map(|&pi| &all[pi]);
                        let Some(pj) = parent_job else {
                            if art.required {
                                block_reason = Some(format!(
                                    "missing-parent-job: node {:?} parent {:?} missing",
                                    link.node, from_node
                                ));
                                break;
                            }
                            continue;
                        };
                        let uploaded = pj.artifacts.iter().find(|a| a.path == *output);
                        let (sha256, bytes) = match (uploaded, &art.sha256) {
                            (Some(u), Some(pinned)) => {
                                if u.sha256 != *pinned {
                                    block_reason = Some(format!(
                                        "artifact-digest-mismatch: parent {:?} output {:?} sha256 {} != pinned {}",
                                        from_node, output, u.sha256, pinned
                                    ));
                                    break;
                                }
                                (u.sha256.clone(), Some(u.bytes))
                            }
                            (Some(u), None) => (u.sha256.clone(), Some(u.bytes)),
                            (None, Some(pinned)) => (pinned.clone(), None),
                            (None, None) => {
                                if art.required {
                                    block_reason = Some(format!(
                                        "missing-parent-artifact: parent {:?} ({}) did not publish required output {:?}",
                                        from_node, pj.id, output
                                    ));
                                    break;
                                }
                                continue;
                            }
                        };
                        let blob_key = match crate::dag::opaque_blob_key(&sha256) {
                            Ok(k) => k,
                            Err(e) => {
                                block_reason = Some(e);
                                break;
                            }
                        };
                        let peer_worker_id = pj.attempts.last().map(|a| a.worker.clone());
                        let peer_net_zone = peer_worker_id
                            .as_deref()
                            .and_then(|wid| worker_zones.get(wid).copied())
                            .map(String::from);
                        handed_off.push(ResolvedArtifactInput {
                            from_node: Some(from_node.clone()),
                            from_job_id: Some(pj.id.clone()),
                            output: Some(output.clone()),
                            mount_as: art.mount_as.clone(),
                            sha256,
                            blob_key,
                            bytes,
                            peer_worker_id,
                            peer_net_zone,
                            peer_url: None,
                            peer_token: None,
                            peer_token_expires_unix_secs: None,
                            presigned_url: art.presigned_url.clone(),
                        });
                    }
                    (None, None) => {
                        if let Some(pinned) = &art.sha256 {
                            let blob_key = match crate::dag::opaque_blob_key(pinned) {
                                Ok(k) => k,
                                Err(e) => {
                                    block_reason = Some(e);
                                    break;
                                }
                            };
                            handed_off.push(ResolvedArtifactInput {
                                from_node: None,
                                from_job_id: None,
                                output: None,
                                mount_as: art.mount_as.clone(),
                                sha256: pinned.clone(),
                                blob_key,
                                bytes: None,
                                peer_worker_id: None,
                                peer_net_zone: None,
                                peer_url: None,
                                peer_token: None,
                                peer_token_expires_unix_secs: None,
                                presigned_url: art.presigned_url.clone(),
                            });
                        }
                    }
                    _ => {}
                }
            }

            let j = &mut all[idx];
            if let Some(reason) = block_reason {
                j.state = "blocked".into();
                j.result_reason = Some(reason);
            } else {
                j.state = "queued".into();
                j.resolved_artifact_inputs = handed_off;
            }
            j.updated_ms = now;
            save_job(state, j)?;
        }
    }
    Ok(())
}

fn write_job(state: &Path, j: &Job) -> Result<(), String> {
    let text = serde_json::to_string_pretty(j).unwrap();
    // Kept as a reader of the file would see it.
    let kept = serde_json::from_str::<Job>(&text)
        .ok()
        .filter(|j| validate_job(j).is_ok());
    change_job(
        state,
        // No job has sequence 0: a record that does not read back is not kept.
        kept.as_ref().map_or(0, |j| j.sequence),
        kept.map(Record::from),
        |file| atomic_write(file, text.as_bytes()),
        &state.join("jobs").join(format!("{}.json", j.id)),
    )
}

fn finish_job_update(
    state: &Path,
    j: &Job,
    attempt_finished: bool,
    usage: Option<crate::accounting::Measurements>,
) -> Result<(), String> {
    validate_job(j)?;
    if let Err(e) = crate::accounting::record(state, j, attempt_finished, usage) {
        // A receipt write must not force a job to lose its lease or
        // run twice. The canonical outcome can still be reported.
        eprintln!("farmd serve: accounting for {}: {e}", j.id);
    }
    write_job(state, j)
}

#[derive(Serialize, Deserialize)]
struct PairingRecord {
    id: String,
    role: String,
    expires_ms: u64,
    /// The computer starts out waiting for the operator's approval.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    waiting: bool,
}

/// [`mint_pairing_token`] for a computer the operator already trusts.
pub fn mint_pairing(
    state: &Path,
    id: &str,
    role: &str,
    ttl_secs: u64,
) -> Result<(String, u64), String> {
    mint_pairing_token(state, id, role, ttl_secs, false)
}

/// Mint a single-use, time-bounded pairing token stored under `pairings/`.
/// The installer redeems it once over `/farm-api/v1/redeem` for a long-lived
/// client credential, which opens nothing before [`token_approve`] if `waiting`.
pub fn mint_pairing_token(
    state: &Path,
    id: &str,
    role: &str,
    ttl_secs: u64,
    waiting: bool,
) -> Result<(String, u64), String> {
    if !safe_id(id) {
        return Err(format!("bad-id: {id:?}"));
    }
    if !matches!(role, "submitter" | "worker" | "client" | "admin") {
        return Err(format!("bad-role: {role} (submitter|worker|client|admin)"));
    }
    let ttl_ms = ttl_secs.clamp(60, 86_400).saturating_mul(1000);
    let _lock = txn_lock(state)?;
    dirs(state)?;
    let existing_tok = state.join("tokens").join(format!("{id}.json"));
    if existing_tok.exists() {
        let existing_text =
            std::fs::read_to_string(&existing_tok).map_err(|e| format!("token read: {e}"))?;
        let existing: TokenRecord =
            serde_json::from_str(&existing_text).map_err(|e| format!("token parse: {e}"))?;
        if existing.role != role {
            return Err(format!(
                "wrong-role: {id} is reserved for role {}, not {role}",
                existing.role
            ));
        }
    }
    let now = now_ms();
    if let Ok(entries) = std::fs::read_dir(state.join("pairings")) {
        for e in entries.flatten() {
            if let Ok(text) = std::fs::read_to_string(e.path()) {
                if let Ok(rec) = serde_json::from_str::<PairingRecord>(&text) {
                    if now >= rec.expires_ms {
                        let _ = std::fs::remove_file(e.path());
                    }
                }
            }
        }
    }
    let mut raw = [0u8; 32];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| std::io::Read::read_exact(&mut f, &mut raw))
        .map_err(|e| format!("urandom: {e}"))?;
    let pairing_token = format!("farmd_pair_{}", hex(&raw));
    let expires_ms = now.saturating_add(ttl_ms);
    let rec = PairingRecord {
        id: id.into(),
        role: role.into(),
        expires_ms,
        waiting,
    };
    let hash = sha256_hex(pairing_token.as_bytes());
    let path = state.join("pairings").join(format!("{hash}.json"));
    atomic_write(
        &path,
        serde_json::to_string_pretty(&rec).unwrap().as_bytes(),
    )?;
    Ok((pairing_token, expires_ms))
}

/// Atomically consume a single-use pairing token and mint (or rotate, for the
/// same role) a long-lived credential token.
pub fn redeem_pairing(
    state: &Path,
    pairing_token: &str,
) -> Result<(String, String, String), String> {
    let trimmed = pairing_token.trim();
    if trimmed.is_empty() || trimmed.len() > 256 {
        return Err("pairing-invalid: empty or malformed pairing token".into());
    }
    let _lock = txn_lock(state)?;
    let hash = sha256_hex(trimmed.as_bytes());
    let pairings_dir = state.join("pairings");
    let path = pairings_dir.join(format!("{hash}.json"));
    let text = std::fs::read_to_string(&path).map_err(|_| {
        "pairing-invalid: connection code is unknown, already used, or expired".to_string()
    })?;
    // Fail closed on unlink failure and fsync pairings/ BEFORE minting so a
    // crash or permission fault can never allow single-use replay (HIGH-4).
    std::fs::remove_file(&path).map_err(|e| format!("pairing-consume-failed: {e}"))?;
    std::fs::File::open(&pairings_dir)
        .and_then(|f| f.sync_all())
        .map_err(|e| format!("pairing-consume-sync: {e}"))?;
    let rec: PairingRecord = serde_json::from_str(&text).map_err(|_| {
        "pairing-invalid: connection code is unknown, already used, or expired".to_string()
    })?;
    if now_ms() >= rec.expires_ms {
        return Err("pairing-invalid: connection code is unknown, already used, or expired".into());
    }
    let tok_path = state.join("tokens").join(format!("{}.json", rec.id));
    if tok_path.exists() {
        let existing_text =
            std::fs::read_to_string(&tok_path).map_err(|e| format!("token read: {e}"))?;
        let existing: TokenRecord =
            serde_json::from_str(&existing_text).map_err(|e| format!("token parse: {e}"))?;
        if existing.role != rec.role {
            return Err(format!(
                "wrong-role: {} is reserved for role {}, not {}",
                rec.id, existing.role, rec.role
            ));
        }
    }
    let mut raw = [0u8; 32];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| std::io::Read::read_exact(&mut f, &mut raw))
        .map_err(|e| format!("urandom: {e}"))?;
    let token: String = raw.iter().map(|b| format!("{b:02x}")).collect();
    let trec = TokenRecord {
        id: rec.id.clone(),
        role: rec.role.clone(),
        sha256: sha256_hex(token.as_bytes()),
    };
    let path = if rec.waiting {
        state.join(WAITING).join(format!("{}.json", rec.id))
    } else {
        tok_path
    };
    dirs(state)?;
    atomic_write(
        &path,
        serde_json::to_string_pretty(&trec).unwrap().as_bytes(),
    )?;
    if rec.waiting {
        announce_registration(&rec.id, &rec.role);
    }
    Ok((token, rec.id, rec.role))
}

/// Mint a 256-bit token, store only its hash, and return it once.
pub fn mint(state: &Path, id: &str, role: &str) -> Result<String, String> {
    mint_token(state, id, role, false)
}

/// As [`mint`]; a `waiting` token opens nothing before [`token_approve`].
pub fn mint_token(state: &Path, id: &str, role: &str, waiting: bool) -> Result<String, String> {
    if !safe_id(id) {
        return Err(format!("bad-id: {id:?}"));
    }
    if !matches!(role, "submitter" | "worker" | "client" | "admin") {
        return Err(format!("bad-role: {role} (submitter|worker|client|admin)"));
    }
    let _lock = txn_lock(state)?;
    let path = state.join("tokens").join(format!("{id}.json"));
    if path.exists() {
        return Err(format!("token-exists: {id}"));
    }
    let mut raw = [0u8; 32];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| std::io::Read::read_exact(&mut f, &mut raw))
        .map_err(|e| format!("urandom: {e}"))?;
    let token: String = raw.iter().map(|b| format!("{b:02x}")).collect();
    let rec = TokenRecord {
        id: id.into(),
        role: role.into(),
        sha256: sha256_hex(token.as_bytes()),
    };
    let path = if waiting {
        state.join(WAITING).join(format!("{id}.json"))
    } else {
        path
    };
    atomic_write(
        &path,
        serde_json::to_string_pretty(&rec).unwrap().as_bytes(),
    )?;
    if waiting {
        announce_registration(id, role);
    }
    Ok(token)
}

/// Token identities and roles, never hashes or tokens.
pub fn token_list(state: &Path) -> Result<Vec<(String, String)>, String> {
    let _lock = txn_lock(state)?;
    Ok(token_records(state)?
        .into_iter()
        .map(|t| (t.id, t.role))
        .collect())
}

/// Atomically append a revoked node identity (`<id>@<domain>` and
/// `<id>-bg@<domain>`) to a durable HTCondor revocation drop-in file covering
/// `DENY_ADVERTISE_STARTD`, `DENY_ADVERTISE_MASTER`, `DENY_CLIENT`, and
/// `DENY_READ` (#425 Section 5.3 dual revocation), and optionally invoke
/// `condor_reconfig` so active HTCondor sessions terminate immediately.
pub fn revoke_htcondor_node(
    revoke_file: &Path,
    domain: &str,
    id: &str,
    condor_reconfig: Option<&Path>,
) -> Result<(), String> {
    if !safe_id(id) {
        return Err(format!("bad-id: {id:?}"));
    }
    let dom = domain.trim();
    if dom.is_empty()
        || dom.len() > 253
        || !dom
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
    {
        return Err(format!("bad-htcondor-domain: {domain:?}"));
    }
    let mut denied: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    if let Ok(existing) = std::fs::read_to_string(revoke_file) {
        for line in existing.lines() {
            if let Some((_, rhs)) = line.split_once('=') {
                for tok in rhs.split([',', ' ', '\t']) {
                    let t = tok.trim();
                    if !t.is_empty() && t.contains('@') {
                        denied.insert(t.to_string());
                    }
                }
            }
        }
    }
    denied.insert(format!("{id}@{dom}"));
    denied.insert(format!("{id}-bg@{dom}"));
    let list = denied.into_iter().collect::<Vec<_>>().join(", ");
    let body = format!(
        "# Managed by farmd dual revocation (#425 Section 5.3) -- do not hand-edit\n\
         DENY_ADVERTISE_STARTD = $(DENY_ADVERTISE_STARTD), {list}\n\
         DENY_ADVERTISE_MASTER = $(DENY_ADVERTISE_MASTER), {list}\n\
         DENY_CLIENT = $(DENY_CLIENT), {list}\n\
         DENY_READ = $(DENY_READ), {list}\n"
    );
    if let Some(parent) = revoke_file.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("htcondor-revoke-dir {}: {e}", parent.display()))?;
        }
    }
    atomic_write(revoke_file, body.as_bytes())?;
    if let Some(reconfig) = condor_reconfig {
        let out = std::process::Command::new(reconfig)
            .stdin(std::process::Stdio::null())
            .output()
            .map_err(|e| format!("condor-reconfig {}: {e}", reconfig.display()))?;
        if !out.status.success() {
            return Err(format!(
                "condor-reconfig failed ({}): {}",
                out.status,
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
    }
    Ok(())
}

/// Revoke one token under the transaction lock. Records reload per
/// request, so new requests fail at once; a running attempt is not
/// stopped by revocation (its report will refuse) — drain first.
pub fn token_revoke(state: &Path, id: &str) -> Result<(), String> {
    if !safe_id(id) {
        return Err(format!("bad-id: {id:?}"));
    }
    let _lock = txn_lock(state)?;
    let path = state.join("tokens").join(format!("{id}.json"));
    let views = state.join("worker-views");
    if views.is_dir() {
        for entry in
            std::fs::read_dir(&views).map_err(|e| format!("worker-view revoke scan: {e}"))?
        {
            let entry = entry.map_err(|e| format!("worker-view revoke entry: {e}"))?;
            if entry.file_name() == id
                || std::fs::read(entry.path())
                    .ok()
                    .and_then(|bytes| serde_json::from_slice::<WorkerViewGrant>(&bytes).ok())
                    .is_some_and(|grant| grant.worker == id)
            {
                std::fs::remove_file(entry.path())
                    .map_err(|e| format!("worker-view-revoke: {e}"))?;
            }
        }
    }
    let waiting = state.join(WAITING).join(format!("{id}.json"));
    let waited = waiting.exists();
    if waited {
        std::fs::remove_file(&waiting).map_err(|e| format!("token-revoke: {id}: {e}"))?;
        std::fs::File::open(state.join(WAITING))
            .and_then(|f| f.sync_all())
            .map_err(|e| format!("token-revoke-sync: {e}"))?;
    }
    if path.exists() || !waited {
        std::fs::remove_file(&path).map_err(|e| format!("token-unknown: {id}: {e}"))?;
    }
    // A revoke a crash resurrects is no revoke.
    std::fs::File::open(state.join("tokens"))
        .and_then(|f| f.sync_all())
        .map_err(|e| format!("token-revoke-sync: {e}"))?;
    // Also purge any pending unredeemed pairing codes for this id and fsync
    // pairings/ so a revoked id cannot re-mint via an older pairing code (HIGH-4).
    let pairings_dir = state.join("pairings");
    if pairings_dir.is_dir() {
        let mut removed_any = false;
        let entries =
            std::fs::read_dir(&pairings_dir).map_err(|e| format!("pairing-revoke-scan: {e}"))?;
        for entry in entries.flatten() {
            let p = entry.path();
            if p.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            if let Ok(text) = std::fs::read_to_string(&p) {
                if let Ok(rec) = serde_json::from_str::<PairingRecord>(&text) {
                    if rec.id == id {
                        std::fs::remove_file(&p)
                            .map_err(|e| format!("pairing-revoke-remove: {e}"))?;
                        removed_any = true;
                    }
                }
            }
        }
        if removed_any {
            std::fs::File::open(&pairings_dir)
                .and_then(|f| f.sync_all())
                .map_err(|e| format!("pairing-revoke-sync: {e}"))?;
        }
    }
    Ok(())
}

fn ct_eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    let mut diff = a.len() ^ b.len();
    for i in 0..a.len().max(b.len()) {
        diff |= (a.get(i).copied().unwrap_or(0) ^ b.get(i).copied().unwrap_or(0)) as usize;
    }
    diff == 0
}

/// Tokens of computers that registered themselves and that the operator has
/// not approved yet. They are kept apart from `tokens`, so that every request,
/// also to an older server, refuses them unless it asks for them by name.
const WAITING: &str = "waiting";

fn waiting_records(state: &Path) -> Result<Vec<TokenRecord>, String> {
    let dir = state.join(WAITING);
    if !dir.is_dir() {
        return Ok(vec![]);
    }
    checked(load_dir(&dir)?, |t: &TokenRecord| &t.id, validate_token)
}

/// Ids that wait for [`token_approve`], sorted.
pub(crate) fn waiting_ids(state: &Path) -> Result<Vec<String>, String> {
    let mut ids: Vec<String> = waiting_records(state)?.into_iter().map(|t| t.id).collect();
    ids.sort();
    Ok(ids)
}

/// Those of [`waiting_ids`] that already work in the farm and register again.
fn again_ids(state: &Path) -> Result<Vec<String>, String> {
    let mut ids = waiting_ids(state)?;
    ids.retain(|id| state.join("tokens").join(format!("{id}.json")).exists());
    Ok(ids)
}

/// Turn away a computer that waits. A token of that id that works stays.
pub fn token_refuse(state: &Path, id: &str) -> Result<(), String> {
    if !safe_id(id) {
        return Err(format!("bad-id: {id:?}"));
    }
    let _lock = txn_lock(state)?;
    std::fs::remove_file(state.join(WAITING).join(format!("{id}.json")))
        .map_err(|e| format!("not-waiting: {id}: {e}"))?;
    std::fs::File::open(state.join(WAITING))
        .and_then(|f| f.sync_all())
        .map_err(|e| format!("token-refuse-sync: {e}"))
}

/// Let a registered computer in. Its token replaces an older one of that id.
pub fn token_approve(state: &Path, id: &str) -> Result<(), String> {
    if !safe_id(id) {
        return Err(format!("bad-id: {id:?}"));
    }
    let _lock = txn_lock(state)?;
    if !waiting_records(state)?.iter().any(|t| t.id == id) {
        return Err(format!("not-waiting: {id}"));
    }
    let file = format!("{id}.json");
    std::fs::rename(
        state.join(WAITING).join(&file),
        state.join("tokens").join(&file),
    )
    .map_err(|e| format!("token-approve: {e}"))?;
    for dir in ["tokens", WAITING] {
        std::fs::File::open(state.join(dir))
            .and_then(|f| f.sync_all())
            .map_err(|e| format!("token-approve-sync: {e}"))?;
    }
    Ok(())
}

fn announce_registration(id: &str, role: &str) {
    eprintln!("farmd serve: NEW COMPUTER REGISTERED, waiting for approval: {id} ({role})");
}

/// Labels that only the operator gives: `<state>/reserved-labels.json` maps a
/// label to the ids that carry it. Jobs find their machine by label, so a
/// computer must not name itself, say, a build machine. A list that can't be
/// read lets nobody carry any label.
fn granted_labels(state: &Path, id: &str, labels: &mut Vec<String>) {
    let path = state.join("reserved-labels.json");
    let reserved = match std::fs::read(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
        Err(e) => Err(e.to_string()),
        Ok(raw) => {
            serde_json::from_slice::<BTreeMap<String, Vec<String>>>(&raw).map_err(|e| e.to_string())
        }
    };
    match reserved {
        Ok(r) => labels.retain(|l| r.get(l).is_none_or(|ids| ids.iter().any(|i| i == id))),
        Err(e) => {
            eprintln!("farmd serve: {}: {e}; no labels accepted", path.display());
            labels.clear();
        }
    }
}

/// Labels the operator adds: `<state>/assigned-labels.json` maps a label to the
/// ids that carry it, whatever a computer says of itself. Returns those that
/// this computer doesn't know of: it refuses a job with a label it does not
/// carry, so [`without_labels`] takes them out of the job it is handed.
fn assigned_labels(state: &Path, id: &str, labels: &mut Vec<String>) -> Vec<String> {
    let path = state.join("assigned-labels.json");
    let assigned = match std::fs::read(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(e) => Err(e.to_string()),
        Ok(raw) => {
            serde_json::from_slice::<BTreeMap<String, Vec<String>>>(&raw).map_err(|e| e.to_string())
        }
    };
    let mut added = Vec::new();
    match assigned {
        Ok(map) => {
            labels.retain(|l| !map.contains_key(l) || map[l].iter().any(|i| i == id));
            for (label, ids) in map {
                if ids.iter().any(|i| i == id) && !labels.contains(&label) {
                    labels.push(label.clone());
                    added.push(label);
                }
            }
        }
        Err(e) => {
            eprintln!("farmd serve: {}: {e}; no labels accepted", path.display());
            labels.clear();
        }
    }
    added
}

/// Takes `labels` out of the requirements of a job about to be handed out.
fn without_labels(job: &mut Value, labels: &[String]) {
    if let Some(needed) = job["spec"]["requirements"].as_array_mut() {
        needed.retain(|l| !labels.iter().any(|k| l == k));
    }
}

/// The holder of a token that may use the farm.
/// Identity and role come from the credential, never from a payload field.
fn authenticate(state: &Path, token: &Option<String>) -> Result<TokenRecord, String> {
    match identify(state, token)? {
        (who, false) => Ok(who),
        (who, true) => Err(format!(
            "waiting-for-approval: {} is registered, but the farm's operator has not approved it yet",
            who.id
        )),
    }
}

/// As [`authenticate`], but `ping` also answers a computer that waits, so that
/// its installer can tell a working connection from a broken one.
fn authenticate_for(
    state: &Path,
    token: &Option<String>,
    verb: &str,
) -> Result<TokenRecord, String> {
    if verb == "ping" {
        return identify(state, token).map(|(who, _)| who);
    }
    authenticate(state, token)
}

/// Whose token this is, and whether it still waits for approval.
fn identify(state: &Path, token: &Option<String>) -> Result<(TokenRecord, bool), String> {
    let token = token
        .as_deref()
        .filter(|t| !t.is_empty())
        .ok_or("missing-token: no token in header")?;
    let hash = sha256_hex(token.as_bytes());
    let mut found = None;
    // Those that wait first: an approval between the two reads moves a token on.
    for (records, waits) in [
        (waiting_records(state)?, true),
        (token_records(state)?, false),
    ] {
        for rec in records {
            if ct_eq(&rec.sha256, &hash) {
                found = Some((rec, waits));
            }
        }
    }
    found.ok_or_else(|| "bad-token: token not recognised".to_string())
}

fn role(who: &TokenRecord, verb: &str, allowed: &[&str]) -> Result<(), String> {
    if allowed.contains(&who.role.as_str()) {
        Ok(())
    } else {
        Err(format!(
            "wrong-role: {} is {}, {verb} needs {}",
            who.id,
            who.role,
            allowed.join("|")
        ))
    }
}

fn parse<T: serde::de::DeserializeOwned>(body: Value, verb: &str) -> Result<T, String> {
    serde_json::from_value(body).map_err(|e| format!("malformed-{verb}: {e}"))
}

/// Where an expired running job lands, with its wall bound: one
/// definition for the sweep (which writes it) and health (which
/// counts it at that effective state and writes nothing).
fn expired_state(cfg: &ServerConfig, j: &Job, now: u64) -> Option<(&'static str, u64)> {
    let a = j.attempts.last().filter(|_| j.state == "running")?;
    let wall = a
        .started_ms
        .saturating_add(j.spec.timeout_secs.saturating_mul(1000))
        .saturating_add(cfg.attempt_grace_ms)
        .saturating_add(crate::accounting::excluded_pause_ms(
            &cfg.state,
            &j.id,
            a.generation,
            now,
        ));
    (a.lease_expires_ms <= now || wall <= now).then_some((
        if j.cancel_requested {
            "aborted"
        } else if j.consumed_attempts() < j.spec.max_attempts {
            "queued"
        } else {
            "could_not_run"
        },
        wall,
    ))
}

/// Lease expiry is not proof of death; fencing, not the sweep, keeps a stale
/// attempt from overwriting the current one.
fn sweep(cfg: &ServerConfig, all: &mut [Record], now: u64) -> Result<(), String> {
    let state = &cfg.state;
    for j in all.iter_mut() {
        if let Some((landed, wall)) = expired_state(cfg, j, now) {
            let a = j.attempts.last_mut().unwrap();
            a.outcome = Some("lease_expired".into());
            a.reason = Some(if a.lease_expires_ms <= now {
                format!("lease expired at {} (now {now})", a.lease_expires_ms)
            } else {
                format!("attempt wall time past timeout+grace at {wall} (now {now})")
            });
            j.state = landed.into();
            if j.terminal() {
                j.result_reason = Some(format!(
                    "{} after {} attempt(s): lease expired",
                    j.state,
                    j.attempts.len()
                ));
            }
            j.updated_ms = now;
            finish_job_update(state, j, true, None)?;
        }
    }
    Ok(())
}

fn bulk_bytes(state: &Path) -> u64 {
    ["blobs", "logs"]
        .iter()
        .flat_map(|d| {
            std::fs::read_dir(state.join(d))
                .into_iter()
                .flatten()
                .flatten()
        })
        .filter_map(|e| e.metadata().ok())
        .map(|m| m.len())
        .fold(0u64, u64::saturating_add)
}

/// Under the transaction lock only: unreferenced blobs and logs, log
/// bytes past the record (a crash between log fsync and record save, or
/// retention deleting record and log in separate steps, leaves no
/// permanent quota), crash-left temps (lock holders are their only
/// writers), and staging old enough to be no live connection's.
/// `arriving` is the blob of a submission not in `all` yet.
fn gc_state(state: &Path, all: &[Record], arriving: Option<&str>) {
    let keep: std::collections::BTreeSet<&str> = all
        .iter()
        .flat_map(|j| {
            // An ended job never runs again: its record and results stay, its
            // input is the bulk of the store and goes.
            j.spec
                .input
                .blob_sha256
                .as_deref()
                .filter(|_| !j.terminal())
                .into_iter()
                .chain(j.artifacts.iter().map(|a| a.sha256.as_str()))
        })
        .chain(arriving)
        .collect();
    let job_ids: std::collections::BTreeSet<&str> = all.iter().map(|j| j.id.as_str()).collect();
    for d in [
        "jobs",
        "blobs",
        "logs",
        "workers",
        "tokens",
        "accounting",
        "pause-clocks",
        "collected",
        "staging",
    ] {
        let Ok(entries) = std::fs::read_dir(state.join(d)) else {
            continue;
        };
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            let stale_stage = d == "staging"
                && e.metadata()
                    .and_then(|m| m.modified())
                    .is_ok_and(|t| t.elapsed().is_ok_and(|a| a > Duration::from_secs(3600)));
            if d == "logs" && !name.starts_with(".tmp-") {
                match all.iter().find(|j| name == format!("{}.log", j.id)) {
                    None => {
                        let _ = std::fs::remove_file(e.path());
                    }
                    Some(j) if e.metadata().is_ok_and(|m| m.len() > j.log_bytes) => {
                        // The record is the truth; bytes past it were
                        // never acknowledged.
                        if let Ok(f) = std::fs::OpenOptions::new().write(true).open(e.path()) {
                            let _ = f.set_len(j.log_bytes);
                        }
                    }
                    Some(_) => {}
                }
            } else if name.starts_with(".tmp-") && d != "staging"
                || stale_stage
                || (d == "blobs" && sha256_id(&name) && !keep.contains(name.as_str()))
                || (matches!(d, "accounting" | "pause-clocks" | "collected")
                    && name
                        .strip_suffix(".json")
                        .is_some_and(|id| safe_id(id) && !job_ids.contains(id)))
            {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
    // Sweep expired pending pairing records so they don't accumulate (HIGH-4).
    let pairings_dir = state.join("pairings");
    if let Ok(entries) = std::fs::read_dir(&pairings_dir) {
        let now = now_ms();
        for e in entries.flatten() {
            let p = e.path();
            if p.extension().and_then(|ext| ext.to_str()) != Some("json") {
                continue;
            }
            if let Ok(text) = std::fs::read_to_string(&p) {
                if let Ok(rec) = serde_json::from_str::<PairingRecord>(&text) {
                    if now >= rec.expires_ms {
                        let _ = std::fs::remove_file(&p);
                    }
                }
            }
        }
    }
}

/// Uncollected jobs may outnumber the retention bound, but only this far.
const HELD_FACTOR: u64 = 3;

fn collected_path(state: &Path, id: &str) -> PathBuf {
    state.join("collected").join(format!("{id}.json"))
}

/// Remember that the submitter read the last thing an ended job returned.
/// Losing this mark only keeps the job longer, so a failure is reported,
/// never fatal. An administrator looking does not count.
fn mark_collected(state: &Path, who: &TokenRecord, j: &Job, now: u64) {
    let path = collected_path(state, &j.id);
    if !j.terminal() || who.role != "submitter" || who.id != j.submitter || path.exists() {
        return;
    }
    if let Err(e) = atomic_write(&path, now.to_string().as_bytes()) {
        eprintln!("farmd serve: {}: collection not recorded: {e}", j.id);
    }
}

/// How long a background result stays once its submitter has read it. Nobody
/// asks for it twice, and self-play alone makes gigabytes a day.
const READ_BACKGROUND_MS: u64 = 60 * 60 * 1000;

/// The ended jobs the retention bound deletes now, first-ended first. Their
/// place in the queue says nothing: a job that waited a day has an old number
/// and a fresh result. A job with something to collect stays until its
/// submitter has read it or `hold_uncollected_ms` has passed, and every job
/// for `keep_ended_ms`, or an hour if it is background work already read.
fn leaving(cfg: &ServerConfig, all: &[Record], now: u64) -> std::collections::BTreeSet<String> {
    let mut ended: Vec<&Job> = all.iter().map(|j| &**j).filter(|j| j.terminal()).collect();
    let bound = cfg.retain_terminal_jobs;
    let Some(excess) = (ended.len() as u64).checked_sub(bound).filter(|n| *n > 0) else {
        return Default::default();
    };
    let forced = (ended.len() as u64).saturating_sub(bound.saturating_mul(HELD_FACTOR));
    let collected: std::collections::BTreeSet<String> =
        std::fs::read_dir(cfg.state.join("collected"))
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| stem(&e.path()))
            .collect();
    ended.sort_by_key(|j| (j.updated_ms, j.sequence));
    let free = |j: &Job| {
        let since = now.saturating_sub(j.updated_ms);
        let read = collected.contains(&j.id);
        let keep = if read && (j.spec.background() || j.spec.class == "backfill") {
            cfg.keep_ended_ms.min(READ_BACKGROUND_MS)
        } else {
            cfg.keep_ended_ms
        };
        since >= keep
            && (j.attempts.is_empty() // never ran: nothing to collect
                || read
                || since >= cfg.hold_uncollected_ms)
    };
    let (may_go, held): (Vec<&Job>, Vec<&Job>) = ended.into_iter().partition(|j| free(j));
    let mut out: std::collections::BTreeSet<String> = may_go
        .iter()
        .take(usize::try_from(excess).unwrap_or(usize::MAX))
        .map(|j| j.id.clone())
        .collect();
    let forced = usize::try_from(forced).unwrap_or(usize::MAX);
    for j in held.iter().take(forced.saturating_sub(out.len())) {
        eprintln!(
            "farmd serve: {} deleted before collection: over {HELD_FACTOR} times the retention bound",
            j.id
        );
        out.insert(j.id.clone());
    }
    out
}

/// Retention inside the transaction: the jobs `leaving` names lose record,
/// log, and (via GC) unreferenced blobs. Idempotency for a pruned job goes
/// with it.
fn retain(cfg: &ServerConfig, all: &mut Vec<Record>, now: u64) -> Result<(), String> {
    let gone = leaving(cfg, all, now);
    if gone.is_empty() {
        return Ok(());
    }
    let jobs: Vec<&Job> = all
        .iter()
        .map(|j| &**j)
        .filter(|j| gone.contains(&j.id))
        .collect();
    if let Err(e) = crate::fleet::archive(&cfg.state, &jobs) {
        // Statistics lose these jobs; the farm keeps its storage bound.
        eprintln!("farmd serve: job history: {e}");
    }
    let mut kept = Vec::new();
    for j in all.drain(..) {
        if gone.contains(&j.id) {
            let _ = change_job(
                &cfg.state,
                j.sequence,
                None,
                |file| std::fs::remove_file(file).map_err(|e| e.to_string()),
                &cfg.state.join("jobs").join(format!("{}.json", j.id)),
            );
            let _ = std::fs::remove_file(cfg.state.join("logs").join(format!("{}.log", j.id)));
            let _ = std::fs::remove_file(priority_path(&cfg.state, &j));
            let _ = std::fs::remove_file(collected_path(&cfg.state, &j.id));
            crate::accounting::remove(&cfg.state, &j);
        } else {
            kept.push(j);
        }
    }
    *all = kept;
    gc_state(&cfg.state, all, None);
    Ok(())
}

fn quota(
    cfg: &ServerConfig,
    state: &Path,
    all: &[Record],
    adding: u64,
    sha: Option<&str>,
) -> Result<(), String> {
    // GC before the decision: a claim-cleared orphan or crash temp must
    // not refuse every later upload with no path to collection.
    gc_state(state, all, sha);
    if sha.is_some_and(|h| state.join("blobs").join(h).exists()) {
        return Ok(());
    }
    let bulk = bulk_bytes(state);
    if bulk.saturating_add(adding) > cfg.max_state_bytes {
        return Err(format!(
            "quota: state bulk {bulk} + {adding} over {} bytes",
            cfg.max_state_bytes
        ));
    }
    Ok(())
}

pub(crate) fn static_fit(ad: &Advertisement, spec: &SubmitBody, submitter: &str) -> bool {
    let r = &spec.resources;
    let placement = if spec.background() {
        "background"
    } else {
        "foreground"
    };
    let wants_gpu = is_gpu_spec(&spec.profile, &spec.requirements);
    let runner_matches = if spec.profile == shared::GENERIC_OCI_PROFILE {
        ad.oci_runner.as_ref().is_some_and(|oci| {
            oci.classes.contains(&spec.class)
                && oci.placements.iter().any(|x| x == placement)
                && oci.admits_network(&spec.network, submitter)
                && spec
                    .oci_image
                    .as_deref()
                    .is_some_and(|img| oci.admits_image(img))
                && spec.caches.iter().all(|c| oci.admits_cache(c, submitter))
                && (!wants_gpu || (oci.allow_gpu && ad.gpu_memory_bytes.is_some_and(|g| g > 0)))
        })
    } else {
        ad.profiles.iter().any(|p| {
            p.name == spec.profile
                && p.classes.contains(&spec.class)
                && p.placements.iter().any(|x| x == placement)
                && p.network == spec.network
                && (p.tokens.is_empty()
                    || p.tokens.contains(&format!("{}:{placement}", spec.class)))
        })
    };
    tier_admits(&spec.classification, ad.data_tier.as_deref())
        && (ad.allowed_submitters.is_empty()
            || ad.allowed_submitters.iter().any(|s| s == submitter))
        && ad
            .submitter_limits
            .get(submitter)
            .is_none_or(|l| l.refusal(spec).is_none())
        && runner_matches
        && spec.requirements.iter().all(|l| ad.labels.contains(l))
        && if spec.background() {
            !r.exclusive && ad.soak.as_ref().is_some_and(|s|
                r.millicores() <= s.static_cpu_millicores && governor::accounted(r.memory_bytes,s.background_memory_milli,&spec.class) <= s.memory_cap_bytes)
        } else {
            // Accounted the way admission and START account it, with
            // benchmarks whole; an ungoverned box carries no factors
            // and stays raw.
            let (cpu_milli, mem_milli) = ad.governor.as_ref().map_or((1000, 1000), |g| {
                (g.foreground_cpu_milli, g.foreground_memory_milli)
            });
            governor::accounted(r.millicores(), cpu_milli, &spec.class) <= ad.millicores()
                && governor::accounted(r.memory_bytes, mem_milli, &spec.class)
                    <= ad.memory_bytes
        }
        && r.disk_bytes <= ad.disk_bytes
        // Governed jobs declare memory and disk, with a hard quota:
        // zero disk would be an uncapped work directory, and under
        // the image minimum every attempt would refuse the same way,
        // so it does not fit at submit either.
        && ad.governor.as_ref().is_none_or(|g| {
            r.memory_bytes > 0
                && g.disk_quota != "none"
                && r.disk_bytes >= DISK_QUOTA_MIN_BYTES
        })
}

/// Whether the job's submitter already runs as much on this worker as its
/// owner allows. Such a job waits for its own predecessor, so it must not
/// reserve the worker either.
fn submitter_full(w: &str, ad: &Advertisement, j: &Job, all: &[Record]) -> bool {
    ad.submitter_limits.get(&j.submitter).is_some_and(|l| {
        let running = all
            .iter()
            .filter(|o| {
                o.state == "running"
                    && o.submitter == j.submitter
                    && o.attempts.last().is_some_and(|a| a.worker == w)
            })
            .count() as u64;
        running >= l.jobs
    })
}

/// Whether the jobs of this worker already use a folder the job needs for
/// itself: a cache it writes, or the lasting checkout of its profile. One more
/// would only sleep on a lock with its CPUs reserved.
fn folder_in_use(w: &str, ad: &Advertisement, j: &Job, all: &[Record]) -> bool {
    let held = |o: &Job| {
        let p = ad.profiles.iter().find(|p| p.name == o.spec.profile)?;
        p.holds.as_deref()
    };
    if held(j).is_some_and(|folder| {
        all.iter().any(|o| {
            o.state == "running"
                && o.attempts.last().is_some_and(|a| a.worker == w)
                && held(o) == Some(folder)
        })
    }) {
        return true;
    }
    let Some(oci) = ad.oci_runner.as_ref() else {
        return false;
    };
    let writes = |o: &Job, pool: &str| {
        o.spec.profile == shared::GENERIC_OCI_PROFILE
            && o.spec
                .caches
                .iter()
                .any(|c| c.name == pool && c.mode == "rw")
    };
    oci.cache_max_writers.iter().any(|(pool, most)| {
        writes(j, pool)
            && all
                .iter()
                .filter(|o| {
                    o.state == "running"
                        && o.attempts.last().is_some_and(|a| a.worker == w)
                        && writes(o, pool)
                })
                .count() as u64
                >= *most
    })
}

/// Limits that end when a job of the same kind ends, not when room appears.
/// A job waiting for one must not reserve the worker.
fn own_kind_full(w: &str, ad: &Advertisement, j: &Job, all: &[Record]) -> bool {
    submitter_full(w, ad, j, all) || folder_in_use(w, ad, j, all)
}

/// Whether this worker's latest probe found the job profile's pinned
/// image. `static_fit` deliberately doesn't ask — a configured
/// worker whose store is cold still fits the work, so submit queues
/// it instead of calling it unfittable — while every test that would
/// grant, reserve, or drain for a job asks here. Old records and
/// host profiles are ready.
fn profile_image_ready(ad: &Advertisement, spec: &SubmitBody) -> bool {
    if spec.profile == shared::GENERIC_OCI_PROFILE {
        return ad.oci_runner.is_some()
            && spec
                .oci_image
                .as_deref()
                .and_then(oci_image_digest)
                .is_some_and(|d| ad.cached_oci_digests.iter().any(|c| c == d));
    }
    ad.profiles
        .iter()
        .find(|p| p.name == spec.profile)
        .is_some_and(|p| p.image_ready)
}

/// Whether the farm lets this worker have the job's image.
fn image_allowed(state: &Path, worker: &str, j: &Job) -> bool {
    j.spec.profile != shared::GENERIC_OCI_PROFILE
        || j.spec
            .oci_image
            .as_deref()
            .is_some_and(|i| image_store::may_run(state, worker, i))
}

/// The image of the first waiting job this worker could run if it had it.
fn image_offer(
    cfg: &ServerConfig,
    all: &[Record],
    ad: &Advertisement,
    worker: &str,
    now: u64,
) -> Result<Option<ImageOffer>, String> {
    let mut waiting = vec![];
    for j in all {
        if j.state == "queued"
            && j.spec.profile == shared::GENERIC_OCI_PROFILE
            && static_fit(ad, &j.spec, &j.submitter)
            && !profile_image_ready(ad, &j.spec)
        {
            waiting.push((
                j.spec.background(),
                rank(cfg, j, job_priority(&cfg.state, j)?, now),
                j.sequence,
                j.spec.oci_image.as_deref().unwrap_or_default(),
            ));
        }
    }
    waiting.sort_unstable();
    Ok(waiting
        .iter()
        .find_map(|(.., image)| image_store::offer(&cfg.state, worker, image)))
}

/// Fits the envelope in force now (not merely the ceiling): the test a
/// protected job must pass before it may drain a worker.
fn envelope_fit(ad: &Advertisement, j: &Job) -> bool {
    let r = &j.spec.resources;
    static_fit(ad, &j.spec, &j.submitter)
        // A cold protected job reserves nothing: draining a worker
        // for an image it doesn't hold would idle it until somebody
        // loads the store, while work it can run waits behind.
        && profile_image_ready(ad, &j.spec)
        && ad.governor.as_ref().is_none_or(|g| {
            r.millicores() <= g.envelope_cpu_millicores && r.memory_bytes <= g.envelope_memory_bytes
        })
}

fn current_fit(ad: &Advertisement, j: &Job) -> bool {
    let r = &j.spec.resources;
    if !ad.can_claim
        || !static_fit(ad, &j.spec, &j.submitter)
        || !profile_image_ready(ad, &j.spec)
        || r.disk_bytes > ad.free_disk_bytes
    {
        return false;
    }
    if is_gpu_spec(&j.spec.profile, &j.spec.requirements) {
        if ad
            .cuda_probe_status
            .as_deref()
            .is_some_and(|s| s != "passed")
        {
            return false;
        }
        if ad.free_gpu_memory_bytes == Some(0) {
            return false;
        }
    }
    if j.spec.background() {
        return ad.soak.as_ref().is_some_and(|s| {
            s.running < s.concurrency
                && governor::accounted(r.memory_bytes, s.background_memory_milli, &j.spec.class)
                    <= s.free_memory_bytes
        });
    }
    ad.running < ad.slots
        && r.millicores() <= ad.free_millicores()
        && r.memory_bytes <= ad.free_memory_bytes
        && (!r.exclusive || (ad.running == 0 && ad.soak.as_ref().is_none_or(|s| s.running == 0)))
}

/// What keeps `j` from a worker that [`static_fit`] refuses, or that
/// [`current_fit`] refuses for now, in a few words for the queue's readers.
fn refusal_words(ad: &Advertisement, j: &Job) -> String {
    const GIB: f64 = (1u64 << 30) as f64;
    let r = &j.spec.resources;
    let gib = |bytes: u64| format!("{:.1}", bytes as f64 / GIB);
    let missing: Vec<&str> = j
        .spec
        .requirements
        .iter()
        .filter(|l| !ad.labels.contains(l))
        .map(String::as_str)
        .collect();
    if !static_fit(ad, &j.spec, &j.submitter) {
        return if !ad.allowed_submitters.is_empty() && !ad.allowed_submitters.contains(&j.submitter)
        {
            format!("takes no jobs of {}", j.submitter)
        } else if !missing.is_empty() {
            format!("lacks label {}", missing.join(", "))
        } else if r.millicores() > ad.millicores() {
            format!("has {} CPUs, needs {}", ad.cpus, r.cpus)
        } else if r.memory_bytes > ad.memory_bytes {
            format!(
                "has {} GiB memory, needs {}",
                gib(ad.memory_bytes),
                gib(r.memory_bytes)
            )
        } else if r.disk_bytes > ad.disk_bytes {
            format!(
                "has {} GiB disk, needs {}",
                gib(ad.disk_bytes),
                gib(r.disk_bytes)
            )
        } else {
            format!(
                "does not offer profile {} for this job's class, network, image or caches",
                j.spec.profile
            )
        };
    }
    if ad.vetoed {
        "vetoed".into()
    } else if !profile_image_ready(ad, &j.spec) {
        "image not ready".into()
    } else if !j.spec.background() && ad.running >= ad.slots {
        format!("all {} job slots taken", ad.slots)
    } else if r.disk_bytes > ad.free_disk_bytes {
        format!(
            "{} GiB disk free, needs {}",
            gib(ad.free_disk_bytes),
            gib(r.disk_bytes)
        )
    } else if j.spec.background() {
        "background share full".into()
    } else if r.memory_bytes > ad.free_memory_bytes {
        format!(
            "{} GiB memory free, needs {}",
            gib(ad.free_memory_bytes),
            gib(r.memory_bytes)
        )
    } else if r.millicores() > ad.free_millicores() {
        format!(
            "{} CPUs free, needs {}",
            ad.free_millicores() / 1000,
            r.cpus
        )
    } else if r.exclusive {
        "needs the machine alone".into()
    } else {
        "takes no new job now".into()
    }
}

/// Whether this running soak attempt should yield. Exclusive work
/// reclaims every soak attempt; ordinary work reclaims only a
/// deterministic prefix, largest first, until the earliest queued
/// job it blocks fits. Custody stays the worker's: its accounting
/// doesn't leave the advertisement until removal is proven, so the
/// server can't grant exclusive work on hope.
fn soak_reclaim_requested(
    all: &[Record],
    workers: &[WorkerRecord],
    worker: &str,
    job: &Job,
) -> bool {
    if !job.spec.background() {
        return false;
    }
    let Some(ad) = workers.iter().find(|w| w.id == worker).map(|w| &w.ad) else {
        return false;
    };
    let (Some(g), Some(s)) = (&ad.governor, &ad.soak) else {
        return false;
    };
    if ad.vetoed {
        return false;
    }
    let mine: Vec<&Record> = all
        .iter()
        .filter(|j| j.state == "running" && j.attempts.last().is_some_and(|a| a.worker == worker))
        .collect();
    let b = governor::AdmissionBounds {
        band_cpu: g.envelope_cpu_millicores.min(s.static_cpu_millicores),
        band_memory: g.envelope_memory_bytes.min(s.static_memory_bytes),
        static_cpu: s.static_cpu_millicores,
        static_memory: s.static_memory_bytes,
        disk: ad.disk_bytes,
        slots: ad.slots,
        soak_cap: Some(s.memory_cap_bytes),
        reserve_bytes: 0,
        foreground_cpu_milli: s.foreground_cpu_milli,
        foreground_memory_milli: s.foreground_memory_milli,
        background_memory_milli: s.background_memory_milli,
        background_concurrency: s.concurrency,
    };
    let mut used = governor::DeclaredWork::default();
    for j in &mine {
        used.add_bounded(
            &b,
            j.spec.admission_key(),
            j.spec.resources.millicores(),
            j.spec.resources.memory_bytes,
            j.spec.resources.disk_bytes,
        );
    }
    let mut queued: Vec<&Record> = all
        .iter()
        .filter(|j| {
            j.state == "queued"
                && !j.spec.background()
                && static_fit(ad, &j.spec, &j.submitter)
                // Cold foreground work reclaims no soak either: it
                // couldn't claim the room a reclaim would make.
                && profile_image_ready(ad, &j.spec)
                && governor::soak_blocks(
                    &b,
                    &used,
                    j.spec.admission_key(),
                    j.spec.resources.millicores(),
                    j.spec.resources.memory_bytes,
                    j.spec.resources.disk_bytes,
                    j.spec.resources.exclusive,
                )
        })
        .collect();
    queued.retain(|q| {
        !workers.iter().any(|w| {
            w.id != worker && w.last_seen_ms + 300000 >= crate::now_ms() && current_fit(&w.ad, q)
        })
    });
    queued.sort_by_key(|j| j.sequence);
    let Some(q) = queued.first() else {
        return false;
    };
    if q.spec.resources.exclusive {
        return true;
    }
    let mut soak: Vec<&Record> = mine.into_iter().filter(|j| j.spec.background()).collect();
    soak.sort_by(|a, b| {
        (a.spec.class != "backfill")
            .cmp(&(b.spec.class != "backfill"))
            .then((b.spec.resources.memory_bytes).cmp(&a.spec.resources.memory_bytes))
            .then(a.id.cmp(&b.id))
    });
    for j in soak {
        if governor::admission_refusal(
            &b,
            &used,
            &q.spec.class,
            q.spec.resources.millicores(),
            q.spec.resources.memory_bytes,
            q.spec.resources.disk_bytes,
        )
        .is_none()
        {
            return false;
        }
        if j.id == job.id {
            return true;
        }
        used.soak_memory = used.soak_memory.saturating_sub(governor::accounted(
            j.spec.resources.memory_bytes,
            b.background_memory_milli,
            &j.spec.class,
        ));
        used.soak_disk = used.soak_disk.saturating_sub(j.spec.resources.disk_bytes);
        used.disk = used.disk.saturating_sub(j.spec.resources.disk_bytes);
        used.soak_slots = used.soak_slots.saturating_sub(1);
    }
    false
}

fn fresh(cfg: &ServerConfig, w: &WorkerRecord, now: u64) -> bool {
    w.last_seen_ms <= now && now - w.last_seen_ms <= cfg.worker_stale_ms
}

fn protected(cfg: &ServerConfig, j: &Job, now: u64) -> bool {
    !j.spec.background() && now.saturating_sub(j.submitted_ms) >= cfg.protected_after_ms
}

/// From this priority on a job has a worker reserved from the start, not only
/// once it is protected: small work in steady supply kept a large landing test
/// waiting for half an hour each time.
const RESERVING_PRIORITY: i64 = 200;
/// From here on a job is a gate: freed room goes to it before any job of lower
/// priority, however old or short that one is.
const GATE_PRIORITY: i64 = 900;
/// What each protection bound of waiting adds to a job's priority.
const AGE_STEP: i64 = 50;

/// The place in the line: priority, raised by waiting, so that an old job is
/// never passed for ever and never passes one that is much more urgent.
/// Background work does not age, nor does a job of negative priority: its
/// submitter said that it only fills idle machines.
fn rank(cfg: &ServerConfig, j: &Job, priority: i32, now: u64) -> std::cmp::Reverse<i64> {
    let bounds = if j.spec.background() || priority < 0 {
        0
    } else {
        now.saturating_sub(j.submitted_ms) / cfg.protected_after_ms.max(1)
    };
    let gate = i64::from(i64::from(priority) >= GATE_PRIORITY) << 32;
    std::cmp::Reverse(gate + i64::from(priority) + AGE_STEP * bounds.min(1 << 20) as i64)
}

/// How long a job may keep a worker draining before it pauses as long.
const HOLD_MS: u64 = 30 * 60 * 1000;
/// Setup and clean-up outside a job's own time limit.
const SETUP_MARGIN_MS: u64 = 5 * 60 * 1000;

/// Whether this is a time in which the job may hold room free: half an hour
/// of every hour, from its submission if urgent, else from its protection.
/// A gate holds it until it starts.
fn holds_now(protected_after_ms: u64, submitted_ms: u64, priority: i32, now: u64) -> bool {
    let from = if i64::from(priority) >= RESERVING_PRIORITY {
        0
    } else {
        protected_after_ms
    };
    now.checked_sub(submitted_ms.saturating_add(from))
        .is_some_and(|t| (t / HOLD_MS) % 2 == 0 || i64::from(priority) >= GATE_PRIORITY)
}

/// When the running jobs will surely have left room for `j`, by their time
/// limits. None if that is never so.
fn surely_free_ms(w: &str, ad: &Advertisement, j: &Job, all: &[Record]) -> Option<u64> {
    let r = &j.spec.resources;
    let mut running: Vec<(u64, &Job)> = all
        .iter()
        .filter(|o| o.state == "running")
        .filter_map(|o| {
            let a = o.attempts.last().filter(|a| a.worker == w)?;
            let limit = o.spec.timeout_secs.saturating_mul(1000);
            Some((a.started_ms.saturating_add(limit), &**o))
        })
        .collect();
    running.sort_by_key(|(end, _)| *end);
    if r.exclusive {
        return running.last().map(|(end, _)| *end);
    }
    let (mut cpu, mut memory, mut disk, mut slots) = (
        ad.free_millicores(),
        ad.free_memory_bytes,
        ad.free_disk_bytes,
        ad.slots.saturating_sub(ad.running),
    );
    for (end, o) in running {
        let o = &o.spec.resources;
        cpu = cpu.saturating_add(o.millicores());
        memory = memory.saturating_add(o.memory_bytes);
        disk = disk.saturating_add(o.disk_bytes);
        slots += 1;
        if cpu >= r.millicores() && memory >= r.memory_bytes && disk >= r.disk_bytes && slots > 0 {
            return Some(end);
        }
    }
    None
}

/// Whether `c` may start on a worker that drains for `holder`: it is more
/// urgent, stands before it in the line, or ends before the room is free. The
/// last is not enough to pass a gate: time limits are far longer than most jobs
/// take, so the gate lost room that came free early.
fn passes_holder(
    cfg: &ServerConfig,
    (c, c_priority): (&Job, i32),
    (holder, h_priority): (&Job, i32),
    free_ms: Option<u64>,
    now: u64,
) -> bool {
    let end = now
        .saturating_add(c.spec.timeout_secs.saturating_mul(1000))
        .saturating_add(SETUP_MARGIN_MS);
    (i64::from(h_priority) < GATE_PRIORITY && free_ms.is_some_and(|free| end <= free))
        || (!c.spec.background()
            && (c_priority > h_priority
                || (rank(cfg, c, c_priority, now), c.sequence)
                    < (rank(cfg, holder, h_priority, now), holder.sequence)))
}

/// Whether a worker may drain for this job.
fn reserves(cfg: &ServerConfig, j: &Job, priority: i32, now: u64) -> bool {
    !j.spec.background()
        && priority >= 0
        && (protected(cfg, j, now) || i64::from(priority) >= RESERVING_PRIORITY)
}

/// The worker that a protected job drains: the one nearest to having room.
///
/// One worker is enough for one job. Draining every worker it could ever run on
/// stood whole machines idle behind a single large job. While the chosen worker
/// takes nothing new, its shortfall only falls, so the choice can only move to
/// a worker that is nearer still. None when some worker already has the room:
/// that one's next claim takes the job.
fn reserved_worker<'a>(
    cfg: &ServerConfig,
    j: &Job,
    all: &[Record],
    workers: impl Iterator<Item = (&'a str, &'a Advertisement)>,
) -> Option<&'a str> {
    let mut best: Option<((u64, &str), &str)> = None;
    for (id, ad) in workers {
        if ad.vetoed
            || !envelope_fit(ad, j)
            || !image_allowed(&cfg.state, id, j)
            || own_kind_full(id, ad, j, all)
        {
            continue;
        }
        if current_fit(ad, j) {
            return None;
        }
        // Nothing runs there and it still lacks room: its owner holds that
        // room back, and no amount of draining gives it to this job.
        if ad.running == 0 && ad.soak.as_ref().is_none_or(|s| s.running == 0) {
            continue;
        }
        let key = (shortfall_milli(ad, j), id);
        if best.is_none_or(|(k, _)| key < k) {
            best = Some((key, id));
        }
    }
    best.map(|(_, id)| id)
}

/// The largest missing share of CPU, memory, disk or slots, in thousandths of
/// what the job needs.
fn shortfall_milli(ad: &Advertisement, j: &Job) -> u64 {
    let r = &j.spec.resources;
    let missing = |need: u64, free: u64| {
        (u128::from(need.saturating_sub(free)) * 1000).div_ceil(u128::from(need.max(1))) as u64
    };
    if r.exclusive && ad.running > 0 {
        return 1000 + ad.running;
    }
    if is_gpu_spec(&j.spec.profile, &j.spec.requirements) && ad.free_gpu_memory_bytes == Some(0) {
        return 1000;
    }
    missing(r.millicores(), ad.free_millicores())
        .max(missing(r.memory_bytes, ad.free_memory_bytes))
        .max(missing(r.disk_bytes, ad.free_disk_bytes))
        .max(if ad.running >= ad.slots { 1 } else { 0 })
}

/// Whose turn it is, given the first job of each submitter in its own order:
/// foreground before background, then the higher priority, then the submitter
/// whose last job of that class started longest ago. Waiting raises a job's
/// priority step by step up to the highest on offer, so it can't starve, but
/// it doesn't pass another submitter's turn. Interim: the HTCondor backend has fair shares of its own.
fn next_turn(
    cfg: &ServerConfig,
    all: &[Record],
    heads: Vec<(usize, std::cmp::Reverse<i32>)>,
    now: u64,
) -> Option<usize> {
    let top = heads
        .iter()
        .filter(|(i, _)| !all[*i].spec.background())
        .map(|(_, priority)| std::cmp::Reverse(i64::from(priority.0)))
        .min();
    let last_start = |of: &Job| {
        all.iter()
            .filter(|j| j.submitter == of.submitter && j.spec.class == of.spec.class)
            .flat_map(|j| j.attempts.iter().map(|a| a.started_ms))
            .max()
    };
    heads
        .into_iter()
        .min_by_key(|&(i, priority)| {
            let j = &all[i];
            let aged = protected(cfg, j, now);
            (
                j.spec.background(),
                i64::from(priority.0) < GATE_PRIORITY,
                top.map_or(rank(cfg, j, priority.0, now), |t| {
                    rank(cfg, j, priority.0, now).max(t)
                }),
                last_start(j),
                !aged,
                j.submitted_ms,
                j.sequence,
            )
        })
        .map(|(i, _)| i)
}

fn explain(
    cfg: &ServerConfig,
    j: &Job,
    all: &[Record],
    workers: &[WorkerRecord],
    now: u64,
) -> String {
    if j.state == "running" {
        return match j.attempts.last() {
            Some(a) => format!(
                "{}running on {} generation {}, lease to {}",
                match &j.progress {
                    Some(note) if note.starts_with(shared::IDLE_NOTE) => format!("{note}: "),
                    _ => String::new(),
                },
                a.worker,
                a.generation,
                a.lease_expires_ms
            ),
            None => "running with no attempt (corrupt)".into(),
        };
    }
    if j.terminal() {
        return format!("{}: {}", j.state, j.result_reason.as_deref().unwrap_or(""));
    }
    if j.state == "waiting" {
        if !j.depends_on.is_empty() {
            return format!("waiting on parent job(s): {}", j.depends_on.join(", "));
        }
        return "held by request; release to resume scheduling".into();
    }
    let workers: Vec<&WorkerRecord> = workers.iter().filter(|w| fresh(cfg, w, now)).collect();
    if workers.is_empty() {
        return "no worker registered".into();
    }
    let fitting: Vec<&WorkerRecord> = workers
        .iter()
        .copied()
        .filter(|w| static_fit(&w.ad, &j.spec, &j.submitter))
        .collect();
    if fitting.is_empty() {
        // The owners' lists come first: no label or size would help this job.
        if workers.iter().all(|w| {
            !w.ad.allowed_submitters.is_empty() && !w.ad.allowed_submitters.contains(&j.submitter)
        }) {
            return format!(
                "waits: no machine takes this team's jobs ({} is on no machine's allowed_submitters)",
                j.submitter
            );
        }
        return format!(
            "no eligible worker: profile {} class {} needs {} cpus ({} millicores) network {} {} memory_bytes {} disk_bytes labels {:?}",
            j.spec.profile, j.spec.class, j.spec.resources.cpus, j.spec.resources.millicores(), j.spec.network, j.spec.resources.memory_bytes, j.spec.resources.disk_bytes, j.spec.requirements
        );
    }
    if fitting.iter().all(|w| !image_allowed(&cfg.state, &w.id, j)) {
        return format!(
            "no matching worker has a trusted owner (farmd adv image trusted): {:?}",
            fitting.iter().map(|w| &w.id).collect::<Vec<_>>()
        );
    }
    // Before vetoed or full, since those read as transient capacity
    // and this one needs somebody to load a store. One warm fitting
    // worker is enough to fall through to the capacity answers.
    if fitting.iter().all(|w| !profile_image_ready(&w.ad, &j.spec)) {
        return format!(
            "image not ready for profile {} on all fitting workers: {:?}{}",
            j.spec.profile,
            fitting.iter().map(|w| &w.id).collect::<Vec<_>>(),
            fitting
                .iter()
                .filter_map(|w| {
                    let image = w.ad.image.as_ref()?;
                    let why = image.reason.as_deref().unwrap_or(&image.state);
                    Some(format!("; {}: {why}", w.id))
                })
                .collect::<String>()
        );
    }
    if fitting.iter().all(|w| w.ad.vetoed) {
        return format!(
            "all fitting workers vetoed: {:?}",
            fitting.iter().map(|w| &w.id).collect::<Vec<_>>()
        );
    }
    if fitting.iter().all(|w| submitter_full(&w.id, &w.ad, j, all)) {
        return format!(
            "submitter-limit: {} already runs as many jobs as {:?} allow it",
            j.submitter,
            fitting.iter().map(|w| &w.id).collect::<Vec<_>>()
        );
    }
    // Ahead only where it matters: a worker that j could use now either holds
    // the protected job's reservation or would take that job first.
    let place = |o: &Job| {
        // An unreadable priority is reported where the job is claimed.
        let priority = job_priority(&cfg.state, o).unwrap_or(0);
        (priority, (rank(cfg, o, priority, now), o.sequence))
    };
    let (my_priority, mine) = place(j);
    let first: std::cell::OnceCell<Vec<(&Record, i32, bool)>> = std::cell::OnceCell::new();
    let before = || {
        first.get_or_init(|| {
            let mut first: Vec<_> = all
                .iter()
                .filter(|o| o.state == "queued" && o.id != j.id && !o.spec.background())
                .map(|o| (o, place(o)))
                .filter(|(o, (priority, _))| reserves(cfg, o, *priority, now))
                .collect();
            first.sort_by_key(|(_, (_, place))| *place);
            first
                .into_iter()
                .map(|(o, (priority, theirs))| (o, priority, j.spec.background() || theirs < mine))
                .collect()
        })
    };
    let ahead = |w: &WorkerRecord| {
        let found = before().iter().find(|(o, priority, earlier)| {
            envelope_fit(&w.ad, o)
                && image_allowed(&cfg.state, &w.id, o)
                && !own_kind_full(&w.id, &w.ad, o, all)
                && if current_fit(&w.ad, o) {
                    *earlier
                } else {
                    holds_now(cfg.protected_after_ms, o.submitted_ms, *priority, now)
                        && reserved_worker(
                            cfg,
                            o,
                            all,
                            workers.iter().map(|w| (w.id.as_str(), &w.ad)),
                        ) == Some(w.id.as_str())
                        && !passes_holder(
                            cfg,
                            (j, my_priority),
                            (o, *priority),
                            surely_free_ms(&w.id, &w.ad, o, all),
                            now,
                        )
                }
        });
        found.map(|(o, ..)| format!("{} on {}", o.id, w.id))
    };
    let open: Vec<&&WorkerRecord> = fitting.iter().filter(|w| current_fit(&w.ad, j)).collect();
    if !open.is_empty() && open.iter().all(|w| folder_in_use(&w.id, &w.ad, j, all)) {
        return format!(
            "cache in use: as many jobs hold its cache or checkout as {:?} allow",
            open.iter().map(|w| &w.id).collect::<Vec<_>>()
        );
    }
    let holders: Vec<String> = open.iter().map_while(|w| ahead(w)).collect();
    if !open.is_empty() && holders.len() == open.len() {
        return format!("protected job ahead: {}", holders.join(", "));
    }
    if fitting.iter().all(|w| !current_fit(&w.ad, j)) {
        let gov: Vec<String> = fitting
            .iter()
            .filter_map(|w| {
                w.ad.governor.as_ref().map(|g| {
                    if j.spec.background() {
                        // A frozen band doesn't close background work,
                        // so naming it here would send the operator
                        // after the wrong bound.
                        format!("{} background cap or concurrency full ({})", w.id, g.state)
                    } else if g.frozen {
                        format!("{} governor frozen ({})", w.id, g.state)
                    } else {
                        format!(
                            "{} governor {} {}/{}% envelope {} millicores",
                            w.id,
                            g.state,
                            g.cpu_percent,
                            g.memory_percent,
                            g.envelope_cpu_millicores
                        )
                    }
                })
            })
            .collect();
        return if gov.is_empty() {
            let (mut full, mut unfit) = (vec![], vec![]);
            for w in &workers {
                let words = format!("{} {}", w.id, refusal_words(&w.ad, j));
                if static_fit(&w.ad, &j.spec, &j.submitter) {
                    full.push(words);
                } else {
                    unfit.push(words);
                }
            }
            let mut text = format!("all fitting workers full or vetoed: {}", full.join("; "));
            if !unfit.is_empty() {
                text += &format!(". Not fitting: {}", unfit.join("; "));
            }
            text
        } else {
            gov.join("; ")
        };
    }
    "eligible: waiting for a worker claim poll".into()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct QueueBody {
    #[serde(default)]
    offset: u64,
    #[serde(default = "queue_limit")]
    limit: u64,
    /// Cursor: jobs with a greater sequence (the CLI's paging; `offset`
    /// remains for a single raw page).
    #[serde(default)]
    after_sequence: Option<u64>,
    /// Cursor: workers with a greater id (empty means from the start).
    #[serde(default)]
    after_worker: Option<String>,
    /// Only jobs that haven't ended. Ended ones are most of a busy farm's
    /// queue, and reading them took a remote client a dozen round trips.
    #[serde(default)]
    active: bool,
}
/// Other teams' open jobs named on a queue page.
const MAX_OTHER_JOBS: usize = 200;
fn queue_limit() -> u64 {
    50
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct IdBody {
    job_id: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReorderBody {
    job_id: String,
    priority: i32,
}

fn parse_queue_control(verb: &str, body: Value) -> Result<(String, QueueControl), String> {
    if verb == "reorder" {
        let b: ReorderBody = parse(body, verb)?;
        return Ok((b.job_id, QueueControl::Reorder(b.priority)));
    }
    let b: IdBody = parse(body, verb)?;
    let action = if verb == "hold" {
        QueueControl::Hold
    } else {
        QueueControl::Release
    };
    Ok((b.job_id, action))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ClaimBody {
    ad: Advertisement,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RenewBody {
    job_id: String,
    generation: u64,
    #[serde(default)]
    progress: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AppendLogBody {
    job_id: String,
    generation: u64,
    offset: u64,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UploadBody {
    job_id: String,
    generation: u64,
    path: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReportBody {
    job_id: String,
    generation: u64,
    outcome: String,
    reason: String,
    #[serde(default)]
    exit_code: Option<i64>,
    #[serde(default)]
    missing_outputs: Vec<String>,
    #[serde(default)]
    peaks: Option<crate::Peaks>,
    timings: Option<crate::AttemptTimings>,
    #[serde(default)]
    measurements: Option<crate::accounting::Measurements>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MemoryLossBody {
    hours: u64,
    job_id: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GetImageBody {
    digest: String,
    offset: u64,
    len: u64,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GetBlobBody {
    job_id: String,
    sha256: String,
    #[serde(default)]
    generation: Option<u64>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GetLogBody {
    job_id: String,
    #[serde(default)]
    offset: u64,
}

fn find(all: &[Record], id: &str) -> Result<usize, String> {
    all.iter()
        .position(|j| j.id == id)
        .ok_or_else(|| format!("no-such-job: {id}"))
}

fn own(who: &TokenRecord, j: &Job) -> Result<(), String> {
    if who.role == "admin" || (who.role == "submitter" && who.id == j.submitter) {
        Ok(())
    } else {
        Err(format!(
            "not-your-job: {} belongs to another submitter",
            j.id
        ))
    }
}

/// Check the fenced current attempt; a stale caller is refused and recorded.
fn fenced(
    state: &Path,
    j: &mut Job,
    who: &TokenRecord,
    generation: u64,
    verb: &str,
) -> Result<(), String> {
    let current = j.state == "running"
        && j.attempts.last().is_some_and(|a| {
            a.worker == who.id && a.generation == generation && a.outcome.is_none()
        });
    if current {
        return Ok(());
    }
    let msg = format!(
        "stale-generation: {verb} for {} from {} generation {generation}; state {}, current generation {:?}",
        j.id,
        who.id,
        j.state,
        j.attempts.last().map(|a| a.generation)
    );
    if j.stale_rejections.len() < 100 {
        j.stale_rejections.push(msg.clone());
    }
    save_job(state, j)?;
    Err(msg)
}

/// A stored input is the caller's to reuse only if one of their own
/// jobs (any job, for an admin) already names it: have/want is not
/// an existence oracle for another submitter's bundles.
fn own_input(all: &[Record], who: &TokenRecord, sha: &str) -> bool {
    all.iter().any(|j| {
        (who.role == "admin" || j.submitter == who.id)
            && j.spec.input.blob_sha256.as_deref() == Some(sha)
    })
}

fn validate_submit(
    state: &Path,
    all: &[Record],
    who: &TokenRecord,
    spec: &mut SubmitBody,
    blob: &Incoming,
) -> Result<(), String> {
    if blob.len() != 0 || spec.input.kind != "git-bundle" {
        return validate_submit_blob(spec, blob.len(), &blob.sha256());
    }
    // Have/want: no bytes rode the wire, so the stored blob must be
    // the caller's own, bounded, and re-hashed here; the one shared
    // validation then sees exactly what a full upload would send.
    use std::io::Read as _;
    let sha = spec
        .input
        .blob_sha256
        .clone()
        .filter(|x| sha256_id(x))
        .ok_or("bad-input: git-bundle needs bytes or a stored blob_sha256")?;
    if !own_input(all, who, &sha) {
        return Err(format!("blob-missing: {sha}"));
    }
    let mut bytes = Vec::new();
    std::fs::File::open(state.join("blobs").join(&sha))
        .and_then(|f| f.take(BLOB_CAP + 1).read_to_end(&mut bytes))
        .map_err(|_| format!("blob-missing: {sha}"))?;
    if bytes.len() as u64 > BLOB_CAP || sha256_hex(&bytes) != sha {
        return Err(format!("blob-hash-mismatch: stored {sha}"));
    }
    validate_submit_blob(spec, bytes.len() as u64, &sha)
}

/// [`validate_submit`] for a backend that already holds the blob bytes
/// (HTCondor): one validation, so refusal names cannot drift by backend.
pub(crate) fn validate_submit_blob(
    spec: &mut SubmitBody,
    blob_len: u64,
    blob_sha256: &str,
) -> Result<(), String> {
    if !safe_id(&spec.idempotency_key) || !safe_id(&spec.profile) {
        return Err("bad-id: idempotency_key and profile must be safe ids".into());
    }
    if !CLASSES.contains(&spec.class.as_str()) {
        return Err(format!("bad-class: {} (one of {CLASSES:?})", spec.class));
    }
    if spec.class == "soak" {
        spec.class = "batch".into();
        spec.placement = "background".into();
    }
    if !matches!(spec.placement.as_str(), "foreground" | "background") {
        return Err(format!("bad-placement: {}", spec.placement));
    }
    if spec.background() && spec.class == "benchmark" {
        return Err(
            "benchmark-background-refused: a measurement at idle weight isn't a measurement".into(),
        );
    }
    if spec.background() && spec.resources.exclusive {
        return Err("exclusive-background-refused: background shares a box at idle weight".into());
    }
    if spec.timeout_secs == 0 || spec.max_attempts == 0 || spec.max_attempts > 20 {
        return Err(format!(
            "bad-limits: timeout_secs {} max_attempts {}",
            spec.timeout_secs, spec.max_attempts
        ));
    }
    if let Some(p) = spec.outputs.iter().find(|p| !safe_output(p)) {
        return Err(format!(
            "bad-output-path: {p:?} must be relative with no .."
        ));
    }
    match spec.input.kind.as_str() {
        "none" => {
            if blob_len != 0 || spec.input.commit.is_some() || spec.input.tree.is_some() {
                return Err("bad-input: none takes no blob, commit, or tree".into());
            }
            spec.input.blob_sha256 = None;
        }
        "git-bundle" => {
            let (c, t) = (
                spec.input.commit.as_deref().unwrap_or(""),
                spec.input.tree.as_deref().unwrap_or(""),
            );
            if blob_len == 0 || !full_oid(c) || !full_oid(t) {
                return Err(format!("bad-input: git-bundle needs bundle bytes and full commit/tree ids, got commit {c:?} tree {t:?} {} bytes", blob_len));
            }
            spec.input.blob_sha256 = Some(blob_sha256.to_string());
        }
        k => return Err(format!("bad-input: kind {k} (none|git-bundle)")),
    }
    validate_spec(spec, true).map_err(|e| e.replacen("corrupt-record", "bad-spec", 1))
}

/// Incoming blob bytes. A submit/upload blob is written and fsynced to
/// `staging/` before the transaction lock; the transaction only renames
/// it into `blobs/`, so bulk disk work never serialises renewals. The
/// staging file is removed on drop unless published.
enum Incoming {
    Bytes(Vec<u8>),
    Staged {
        path: PathBuf,
        sha: String,
        len: u64,
    },
}
impl Incoming {
    fn len(&self) -> u64 {
        match self {
            Incoming::Bytes(b) => b.len() as u64,
            Incoming::Staged { len, .. } => *len,
        }
    }
    fn sha256(&self) -> String {
        match self {
            Incoming::Bytes(b) => sha256_hex(b),
            Incoming::Staged { sha, .. } => sha.clone(),
        }
    }
    fn bytes(&self) -> &[u8] {
        match self {
            Incoming::Bytes(b) => b,
            Incoming::Staged { .. } => &[],
        }
    }
    /// Publish into the content-addressed blob store (a rename when
    /// staged). Always replaces: the submitted bytes were hash-checked
    /// on the wire, so a resubmission heals a tampered stored blob.
    fn publish(&self, state: &Path, sha: &str) -> Result<(), String> {
        let dest = state.join("blobs").join(sha);
        match self {
            Incoming::Bytes(b) => atomic_write(&dest, b),
            Incoming::Staged { path, .. } => {
                std::fs::rename(path, &dest).map_err(|e| format!("publish blob: {e}"))?;
                if let Ok(d) = std::fs::File::open(state.join("blobs")) {
                    let _ = d.sync_all();
                }
                Ok(())
            }
        }
    }
}
impl Drop for Incoming {
    fn drop(&mut self) {
        if let Incoming::Staged { path, .. } = self {
            let _ = std::fs::remove_file(path);
        }
    }
}

fn stage_blob(state: &Path, bytes: Vec<u8>, sha: String) -> Result<Incoming, String> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    dirs(state)?;
    let path = state.join("staging").join(format!(
        "stage-{}-{}-{}",
        std::process::id(),
        now_ms(),
        N.fetch_add(1, Ordering::SeqCst)
    ));
    let len = bytes.len() as u64;
    atomic_write(&path, &bytes)?;
    Ok(Incoming::Staged { path, sha, len })
}

/// A response blob. Downloads are authorised inside the transaction and
/// read after it, both through files opened under the lock: a reclaim
/// or GC unlinking the path cannot lose an authorised download, and a
/// log is exactly the record's bytes, so no new attempt is substituted.
enum Outgoing {
    Bytes(Vec<u8>),
    Blob(std::fs::File, String),
    Log(std::fs::File, u64),
}
fn no_blob() -> Outgoing {
    Outgoing::Bytes(vec![])
}
impl Outgoing {
    fn materialize(self) -> Result<Vec<u8>, String> {
        use std::io::Read as _;
        match self {
            Outgoing::Bytes(b) => Ok(b),
            Outgoing::Blob(f, sha) => {
                let mut b = Vec::new();
                f.take(BLOB_CAP + 1)
                    .read_to_end(&mut b)
                    .map_err(|e| format!("blob-missing: {sha}: {e}"))?;
                if b.len() as u64 > BLOB_CAP {
                    return Err(format!("blob-too-large: {sha} over cap {BLOB_CAP}"));
                }
                Ok(b)
            }
            Outgoing::Log(f, len) => {
                let mut b = Vec::new();
                f.take(len)
                    .read_to_end(&mut b)
                    .map_err(|e| format!("read log: {e}"))?;
                Ok(b)
            }
        }
    }
}

/// The reference health sections, from the records this transaction
/// already loaded. Jobs scoped exactly as `queue`; storage and
/// limits admin-only. Writes no record, log, blob, or temp: the
/// caller skipped sweep and retention for this verb alone, and an
/// expired lease is counted where the sweep would land it.
fn health_sections(
    cfg: &ServerConfig,
    who: &TokenRecord,
    all: &[Record],
    workers: &[WorkerRecord],
    now: u64,
) -> Result<health::BackendSections, String> {
    let admin = who.role == "admin";
    // A worker, or the dashboard bound to it, sees its own machine and jobs.
    let only = own_worker(&cfg.state, who)?;
    let ran_on = |j: &Job, worker: &str| j.attempts.iter().any(|a| a.worker == worker);
    let visible: Vec<&Record> = all
        .iter()
        .filter(|j| {
            admin
                || (who.role == "submitter" && j.submitter == who.id)
                || only.as_deref().is_some_and(|w| ran_on(j, w))
        })
        .collect();
    let workers: Vec<WorkerRecord> = workers
        .iter()
        .filter(|w| only.as_ref().is_none_or(|id| *id == w.id))
        .cloned()
        .collect();
    let rows: Vec<(&Job, &str)> = visible
        .iter()
        .map(|j| {
            (
                &***j,
                expired_state(cfg, j, now).map_or(j.state.as_str(), |(s, _)| s),
            )
        })
        .collect();
    let mut fleet = health::workers_rollup(&workers, now, |w| fresh(cfg, w, now));
    let online: HashSet<&str> = workers
        .iter()
        .filter(|w| fresh(cfg, w, now))
        .map(|w| w.id.as_str())
        .collect();
    let (cpu, ram) = all
        .iter()
        .filter(|j| j.state == "running" && expired_state(cfg, j, now).is_none())
        .filter(|j| {
            j.attempts
                .last()
                .is_some_and(|a| online.contains(a.worker.as_str()))
        })
        .fold((0u64, 0u64), |(cpu, ram), job| {
            (
                cpu.saturating_add(job.spec.resources.millicores()),
                ram.saturating_add(job.spec.resources.memory_bytes),
            )
        });
    fleet.allocated_fresh_cpu_millicores = Some(cpu);
    fleet.allocated_fresh_memory_bytes = Some(ram);
    Ok(health::BackendSections {
        backend: health::Backend {
            kind: "reference".into(),
            reachable: true,
            version: Some(env!("CARGO_PKG_VERSION").into()),
            wire: Some(WIRE.into()),
            started_ms: Some(cfg.started_ms),
            uptime_ms: Some(u64::try_from(cfg.started.elapsed().as_millis()).unwrap_or(u64::MAX)),
            scope: Some(who.role.clone()),
            snapshot: Some("transaction-lock".into()),
            jobs_freshness: Some("effective".into()),
        },
        jobs: health::jobs_rollup(
            &rows,
            now,
            Some(
                rows.iter()
                    .filter(|(j, s)| *s == "queued" && protected(cfg, j, now))
                    .count() as u64,
            ),
            Some(
                visible
                    .iter()
                    .filter(|j| expired_state(cfg, j, now).is_some())
                    .count() as u64,
            ),
            None,
        ),
        workers: fleet,
        storage: if admin {
            health::storage_scan(
                "reference-blobs",
                &cfg.state.join("blobs"),
                &cfg.state.join("logs"),
                Some(cfg.max_state_bytes),
                "opportunistic-in-transactions",
                // No server-side deadline: the client's timeout is
                // disclosed as not cancelling this lock-held scan.
                None,
            )?
        } else {
            health::storage_admin_only()
        },
        limits: admin.then_some(health::Limits {
            lease_ms: Some(cfg.lease_ms),
            worker_stale_ms: Some(cfg.worker_stale_ms),
            protected_after_ms: Some(cfg.protected_after_ms),
            max_queued_jobs: Some(cfg.max_queued_jobs),
            max_active_per_submitter: Some(cfg.max_active_per_submitter),
            retain_terminal_jobs: Some(cfg.retain_terminal_jobs),
            log_cap_bytes: Some(cfg.log_cap),
            artifact_cap_bytes: Some(cfg.artifact_cap),
            upload_quota_files: None,
        }),
    })
}

/// One locked transaction (caller re-authenticated inside): sweep
/// expired leases, then run the verb. `health` alone skips sweep and
/// Delegate authenticated wire verbs to an HTCondor coordinator backend
/// (`farmd serve --backend-config FILE`, `#425` Step 3) so WAN trays,
/// dashboards, and submitters talk to an HTCondor pool over the exact same
/// pinned-key `/farm-api/v1/*` HTTPS API.
fn handle_htcondor_gateway(
    hc_cfg: &crate::htcondor::CondorConfig,
    state: &Path,
    req: Request,
    timeout: Duration,
) -> Result<(Value, Outgoing), String> {
    use crate::scheduler::Scheduler as _;
    let who = authenticate_for(state, &req.token, &req.verb)?;
    let sched = crate::htcondor::HtCondorScheduler::new(hc_cfg.clone());
    let scoped_queue = req.verb == "queue" && who.role == "client";
    match req.verb.as_str() {
        "ping" => Ok((
            json!({
                "id": who.id,
                "role": who.role,
                "version": env!("CARGO_PKG_VERSION"),
                "wire": WIRE,
                "backend": "htcondor",
            }),
            no_blob(),
        )),
        "health" => {
            role(&who, "health", &["client", "worker", "submitter", "admin"])?;
            if req.body.as_object().is_none_or(|o| !o.is_empty()) {
                return Err("malformed-health: want {}".into());
            }
            let deadline = Instant::now() + timeout;
            let only = own_worker(state, &who)?;
            let sections = sched.health_snapshot(deadline, now_ms(), only.as_deref())?;
            Ok((serde_json::to_value(sections).unwrap(), no_blob()))
        }
        "queue" if !scoped_queue => {
            role(&who, "queue", &["submitter", "admin"])?;
            Ok((sched.queue()?, no_blob()))
        }
        "status" => {
            role(&who, "status", &["client", "submitter", "worker", "admin"])?;
            let id = req.body["job_id"].as_str().ok_or("bad-job-id")?;
            Ok((sched.status(id)?, no_blob()))
        }
        "hold" | "release" | "reorder" => {
            role(&who, &req.verb, &["submitter", "admin"])?;
            let (id, control) = parse_queue_control(&req.verb, req.body)?;
            let controller = crate::htcondor::queue_controller(hc_cfg, &who, &id)?;
            Ok((controller.control_queue(&id, control)?, no_blob()))
        }
        "cancel" => {
            role(&who, "cancel", &["submitter", "admin"])?;
            let id = req.body["job_id"].as_str().ok_or("bad-job-id")?;
            Ok((sched.cancel(id)?, no_blob()))
        }
        "queue-health" => {
            role(
                &who,
                "queue-health",
                &["client", "submitter", "worker", "admin"],
            )?;
            let mut policy = crate::scheduler::QueueHealthPolicy::default();
            if let Some(w) = req.body["warn_hours"].as_f64().filter(|v| v.is_finite() && *v >= 0.0) {
                policy.warn_hours = w;
            }
            if let Some(a) = req.body["alert_hours"].as_f64().filter(|v| v.is_finite() && *v >= 0.0) {
                policy.alert_hours = a;
            }
            if let Some(s) = req.body["default_job_secs"].as_u64().filter(|v| *v > 0) {
                policy.default_job_secs = s;
            }
            let q = sched.queue()?;
            let qh = crate::scheduler::evaluate_queue_health(&q, &policy, now_ms());
            Ok((serde_json::to_value(&qh).unwrap(), no_blob()))
        }
        "graph-status" => {
            role(
                &who,
                "graph-status",
                &["client", "submitter", "worker", "admin"],
            )?;
            let gid = req.body["graph_id"].as_str().ok_or("bad-graph-id")?;
            Ok((sched.graph_status(gid)?, no_blob()))
        }
        "submit-graph" => {
            role(&who, "submit-graph", &["submitter", "admin"])?;
            let manifest: crate::dag::GraphManifest = serde_json::from_value(req.body)
                .map_err(|e| format!("bad-graph-manifest: {e}"))?;
            Ok((sched.submit_graph(&manifest)?, no_blob()))
        }
        "worker-jobs" | "queue" => {
            role(&who, "worker-jobs", &["client", "worker", "admin"])?;
            let target = worker_view(state, &who)?;
            let q = sched.queue()?;
            let mut rows = Vec::new();
            if let Some(items) = q["jobs"].as_array() {
                for item in items {
                    let j: Job = serde_json::from_value(item["job"].clone())
                        .map_err(|e| format!("bad-queue-reply: {e}"))?;
                    let here = j.attempts.last().is_some_and(|a| {
                        target.as_ref().is_none_or(|w| *w == a.worker)
                    });
                    if j.state == "running" && here {
                        rows.push(worker_job_row(&j, now_ms()));
                    }
                }
            }
            Ok((json!({"jobs": rows, "worker_id": target}), no_blob()))
        }
        other => Err(format!(
            "unsupported-in-htcondor-gateway: verb {other:?} is handled directly by HTCondor daemons"
        )),
    }
}

const LOG_TRUNCATION_PREFIX: &str = "\n[farmd: log truncated at ";
const LOG_TRUNCATION_SUFFIX: &str = " bytes]\n";

/// A worker can lose the reply after the append commits. When it retries,
/// the local log may already have grown. Verify the committed overlap
/// before accepting an acknowledgement or appending the unsent suffix.
fn replayed_log_suffix<'a>(
    path: &Path,
    job: &Job,
    offset: u64,
    chunk: &'a [u8],
) -> Result<&'a [u8], String> {
    let wrong_offset = || {
        format!(
            "wrong-offset: {} log is {} bytes, chunk claims offset {}",
            job.id, job.log_bytes, offset
        )
    };
    if offset == job.log_bytes {
        return Ok(chunk);
    }
    if offset > job.log_bytes {
        return Err(wrong_offset());
    }
    let mut file = std::fs::File::open(path).map_err(|e| format!("read committed log: {e}"))?;
    let mut payload_end = job.log_bytes;
    if job.log_truncated {
        // The marker is server-generated and has no corresponding worker
        // bytes. Read the recorded tail so a restart with a different cap
        // still recognizes the marker written with the previous cap.
        let prefix = LOG_TRUNCATION_PREFIX.as_bytes();
        let suffix = LOG_TRUNCATION_SUFFIX.as_bytes();
        let max_marker_len = prefix.len() + 20 + suffix.len();
        let tail_len = job.log_bytes.min(max_marker_len as u64) as usize;
        let tail_start = job.log_bytes - tail_len as u64;
        let mut tail = vec![0; tail_len];
        file.seek(SeekFrom::Start(tail_start))
            .and_then(|_| file.read_exact(&mut tail))
            .map_err(|e| format!("read committed log marker: {e}"))?;
        let marker = tail
            .windows(prefix.len())
            .rposition(|bytes| bytes == prefix)
            .filter(|&start| {
                tail[start + prefix.len()..]
                    .strip_suffix(suffix)
                    .is_some_and(|cap| !cap.is_empty() && cap.iter().all(u8::is_ascii_digit))
            })
            .ok_or("corrupt-log: missing truncation marker")?;
        payload_end = tail_start + marker as u64;
    }
    let overlap = payload_end
        .checked_sub(offset)
        .filter(|&len| len <= chunk.len() as u64)
        .ok_or_else(wrong_offset)? as usize;
    let mut committed = vec![0; overlap];
    file.seek(SeekFrom::Start(offset))
        .and_then(|_| file.read_exact(&mut committed))
        .map_err(|e| format!("read committed log: {e}"))?;
    if committed != chunk[..overlap] {
        return Err(wrong_offset());
    }
    Ok(&chunk[overlap..])
}

/// Read-only verbs skip retention, so a tray poll mutates no domain state.
fn handle(
    cfg: &ServerConfig,
    req: Request,
    blob: Incoming,
    lock_wait: Duration,
) -> Result<(Value, Outgoing), String> {
    // Serve release manifests & binary streams outside txn_lock so downloads
    // never block worker claims or lease renewals (HIGH-3).
    if req.verb == "get-image" {
        let who = authenticate(&cfg.state, &req.token)?;
        role(&who, "get-image", &["worker"])?;
        let b: GetImageBody = parse(req.body, "get-image")?;
        let (f, len) = image_store::open_piece(&cfg.state, &who.id, &b.digest, b.offset, b.len)?;
        return Ok((json!({}), Outgoing::Log(f, len)));
    }
    if matches!(req.verb.as_str(), "releases" | "get-release") {
        let who = authenticate(&cfg.state, &req.token)?;
        role(
            &who,
            req.verb.as_str(),
            &["client", "submitter", "worker", "admin"],
        )?;
        let (manifest, paths) = releases_for(cfg, &who.id);
        if req.verb == "releases" {
            return Ok((serde_json::to_value(&manifest).unwrap(), no_blob()));
        }
        let platform = req.body["platform"]
            .as_str()
            .filter(|p| !p.is_empty() && p.len() <= 64)
            .ok_or("bad-platform")?;
        let entry = manifest
            .releases
            .iter()
            .find(|r| r.platform == platform)
            .ok_or_else(|| format!("no-release-for-platform: {platform}"))?;
        let path = paths
            .get(platform)
            .ok_or_else(|| format!("no-release-for-platform: {platform}"))?;
        let (actual_hash, _) = sha256_file(path)?;
        let f = std::fs::File::open(path).map_err(|e| format!("release open: {e}"))?;
        return Ok((
            serde_json::to_value(entry).unwrap(),
            Outgoing::Blob(f, actual_hash),
        ));
    }
    if let Some(ref hc_cfg) = cfg.htcondor_backend {
        return handle_htcondor_gateway(hc_cfg, &cfg.state, req, lock_wait);
    }
    let _lock = txn_lock_wait(&cfg.state, lock_wait).map_err(busy)?;
    let _held = LockHeld(req.verb.clone(), Instant::now());
    // Re-authenticated under the lock: a token revoked while its blob
    // was arriving or staging does not transact.
    let who = authenticate_for(&cfg.state, &req.token, &req.verb)?;
    let now = now_ms();
    let mut all = jobs(&cfg.state)?;
    let scoped_queue = req.verb == "queue" && who.role == "client";
    if !matches!(req.verb.as_str(), "health" | "worker-jobs") && !scoped_queue {
        sweep(cfg, &mut all, now)?;
        retain(cfg, &mut all, now)?;
    }
    let workers = worker_records(&cfg.state)?;
    let state = &cfg.state;
    if !matches!(req.verb.as_str(), "health" | "worker-jobs") && !scoped_queue {
        reconcile_reference_graphs(state, &mut all, &workers, now)?;
    }
    match req.verb.as_str() {
        // Any role: a worker token can prove connectivity without
        // claiming work or reading the queue.
        "ping" => Ok((
            json!({"id": who.id, "role": who.role, "version": env!("CARGO_PKG_VERSION"), "wire": WIRE}),
            no_blob(),
        )),
        // Diagnostics beside ping, not a Scheduler verb (see health).
        "health" => {
            role(&who, "health", &["client", "worker", "submitter", "admin"])?;
            if req.body.as_object().is_none_or(|o| !o.is_empty()) {
                return Err("malformed-health: want {}".into());
            }
            Ok((
                serde_json::to_value(health_sections(cfg, &who, &all, &workers, now)?).unwrap(),
                no_blob(),
            ))
        }
        "worker-jobs" | "queue" if req.verb == "worker-jobs" || scoped_queue => {
            role(&who, "worker-jobs", &["client", "worker", "admin"])?;
            let target = worker_view(state, &who)?;
            let mut rows: Vec<Value> = all
                .iter()
                .filter(|j| {
                    j.state == "running"
                        && expired_state(cfg, j, now).is_none()
                        && j.attempts
                            .last()
                            .is_some_and(|a| target.as_ref().is_none_or(|w| *w == a.worker))
                })
                .map(|j| worker_job_row(j, now))
                .take(if target.is_some() { 256 } else { 50 })
                .collect();
            // Waiting jobs this machine is set up to run, so its owner sees
            // what comes next without seeing the rest of the queue.
            let ad = target
                .as_ref()
                .and_then(|id| workers.iter().find(|w| w.id == *id))
                .map(|w| &w.ad);
            let waiting: Vec<&Record> = ad.map_or_else(Vec::new, |ad| {
                all.iter()
                    .filter(|j| j.state == "queued" && static_fit(ad, &j.spec, &j.submitter))
                    .collect()
            });
            rows.extend(
                waiting
                    .iter()
                    .take(QUEUED_ROWS)
                    .map(|j| worker_job_row(j, now)),
            );
            Ok((
                json!({"jobs": rows, "worker_id": target,
                       "queued": ad.is_some().then_some(waiting.len())}),
                no_blob(),
            ))
        }
        "releases" => {
            role(
                &who,
                "releases",
                &["client", "submitter", "worker", "admin"],
            )?;
            let (manifest, _) = releases_for(cfg, &who.id);
            Ok((serde_json::to_value(&manifest).unwrap(), no_blob()))
        }
        "get-release" => {
            role(
                &who,
                "get-release",
                &["client", "submitter", "worker", "admin"],
            )?;
            let platform = req.body["platform"]
                .as_str()
                .filter(|p| !p.is_empty() && p.len() <= 64)
                .ok_or("bad-platform")?;
            let (manifest, paths) = releases_for(cfg, &who.id);
            let entry = manifest
                .releases
                .iter()
                .find(|r| r.platform == platform)
                .ok_or_else(|| format!("no-release-for-platform: {platform}"))?;
            let path = paths
                .get(platform)
                .ok_or_else(|| format!("no-release-for-platform: {platform}"))?;
            let (actual_hash, _) = sha256_file(path)?;
            let f = std::fs::File::open(path).map_err(|e| format!("release open: {e}"))?;
            Ok((
                serde_json::to_value(entry).unwrap(),
                Outgoing::Blob(f, actual_hash),
            ))
        }
        // Reference-wire have/want, inside `Scheduler::submit`, not a
        // client verb: does this caller already have this input stored?
        "have-blob" => {
            role(&who, "have-blob", &["submitter", "admin"])?;
            let sha = req.body["sha256"]
                .as_str()
                .filter(|x| sha256_id(x))
                .ok_or("bad-blob-sha256")?;
            Ok((
                json!({"sha256": sha, "have": own_input(&all, &who, sha) && state.join("blobs").join(sha).exists()}),
                no_blob(),
            ))
        }
        "submit" => {
            role(&who, "submit", &["submitter", "admin"])?;
            let mut spec: SubmitBody = parse(req.body, "submit")?;
            validate_submit(state, &all, &who, &mut spec, &blob)?;
            let body_sha256 = sha256_hex(serde_json::to_string(&spec).unwrap().as_bytes());
            if let Some(j) = all
                .iter()
                .find(|j| j.submitter == who.id && j.spec.idempotency_key == spec.idempotency_key)
            {
                if j.body_sha256 == body_sha256 {
                    return Ok((json!({"job": j, "duplicate": true}), no_blob()));
                }
                return Err(format!(
                    "idempotency-conflict: key {} already names {} with a different body",
                    spec.idempotency_key, j.id
                ));
            }
            let queued = all
                .iter()
                .filter(|j| matches!(j.state.as_str(), "queued" | "waiting"))
                .count() as u64;
            let active = all
                .iter()
                .filter(|j| j.submitter == who.id && !j.terminal())
                .count() as u64;
            if queued >= cfg.max_queued_jobs || active >= cfg.max_active_per_submitter {
                return Err(format!(
                    "quota: {queued}/{} queued, {active}/{} active for {}",
                    cfg.max_queued_jobs, cfg.max_active_per_submitter, who.id
                ));
            }
            quota(
                cfg,
                state,
                &all,
                blob.len(),
                spec.input.blob_sha256.as_deref(),
            )?;
            let workers: Vec<&WorkerRecord> =
                workers.iter().filter(|w| fresh(cfg, w, now)).collect();
            if !workers.is_empty() && !workers.iter().any(|w| static_fit(&w.ad, &spec, &who.id)) {
                let r = &spec.resources;
                let caps: Vec<String> = workers
                    .iter()
                    .take(10)
                    .map(|w| {
                        let limit =
                            w.ad.submitter_limits
                                .get(&who.id)
                                .and_then(|l| l.refusal(&spec))
                                .map(|e| format!(" submitter-limit: {e}"))
                                .unwrap_or_default();
                        format!(
                            "{}:{}cpus/{}mem/{}disk{limit}",
                            w.id, w.ad.cpus, w.ad.memory_bytes, w.ad.disk_bytes
                        )
                    })
                    .collect();
                return Err(format!(
                    "no-worker-can-fit: profile {} class {} needs {} cpus ({} millicores) network {} {} memory_bytes {} disk_bytes labels {:?}; registered {caps:?}",
                    spec.profile, spec.class, r.cpus, r.millicores(), spec.network, r.memory_bytes, r.disk_bytes, spec.requirements
                ));
            }
            let sequence = all
                .iter()
                .map(|j| j.sequence)
                .max()
                .unwrap_or(0)
                .checked_add(1)
                .filter(|n| *n < u64::MAX - 1)
                .ok_or("corrupt-record: sequence overflow")?;
            // Empty is have/want: the verified stored blob stays.
            if blob.len() != 0 {
                if let Some(sha) = &spec.input.blob_sha256 {
                    blob.publish(state, sha)?;
                }
            }
            let job = Job {
                schema: JOB_SCHEMA.into(),
                id: format!("job-{sequence:06}"),
                sequence,
                submitter: who.id.clone(),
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
            };
            save_job(state, &job)?;
            let mut answer =
                json!({"job": job, "duplicate": false, "workers_registered": workers.len()});
            let largest = workers
                .iter()
                .filter(|w| fresh(cfg, w, now) && static_fit(&w.ad, &job.spec, &who.id))
                .map(|w| (w.ad.memory_bytes, &w.id))
                .max();
            if let Some((memory, id)) = largest {
                if job.spec.resources.memory_bytes > memory / 2 {
                    answer["warning"] = json!(format!(
                        "asks for {} GB of memory, more than half of {id} ({} GB), the largest machine that can run it: it may wait long, and a machine may have to drain for it",
                        job.spec.resources.memory_bytes >> 30,
                        memory >> 30
                    ));
                }
            }
            Ok((answer, no_blob()))
        }
        "submit-graph" => {
            role(&who, "submit-graph", &["submitter", "admin"])?;
            let manifest: crate::dag::GraphManifest =
                serde_json::from_value(req.body).map_err(|e| format!("bad-graph-manifest: {e}"))?;
            let topo = crate::dag::validate_graph(&manifest)?;
            let graph_body_sha = sha256_hex(serde_json::to_string(&manifest).unwrap().as_bytes());

            let existing_graphs = load_reference_graphs(state)?;
            if let Some(prev) = existing_graphs
                .iter()
                .find(|g| g.submitter == who.id && g.idempotency_key == manifest.idempotency_key)
            {
                if prev.body_sha256 == graph_body_sha {
                    return Ok((
                        json!({"schema": "farmd/graph-submit/v1", "graph": prev, "duplicate": true}),
                        no_blob(),
                    ));
                }
                return Err(format!(
                    "idempotency-conflict: graph key {} already names {} with a different body",
                    manifest.idempotency_key, prev.id
                ));
            }

            let queued_now = all
                .iter()
                .filter(|j| matches!(j.state.as_str(), "queued" | "waiting"))
                .count() as u64;
            let active_now = all
                .iter()
                .filter(|j| j.submitter == who.id && !j.terminal())
                .count() as u64;
            let n_nodes = manifest.nodes.len() as u64;
            if queued_now.saturating_add(n_nodes) > cfg.max_queued_jobs
                || active_now.saturating_add(n_nodes) > cfg.max_active_per_submitter
            {
                return Err(format!(
                    "quota: {}+{} queued (max {}), {}+{} active (max {}) for {}",
                    queued_now,
                    n_nodes,
                    cfg.max_queued_jobs,
                    active_now,
                    n_nodes,
                    cfg.max_active_per_submitter,
                    who.id
                ));
            }

            let fresh_workers: Vec<&WorkerRecord> =
                workers.iter().filter(|w| fresh(cfg, w, now)).collect();
            let by_name: BTreeMap<&str, &crate::dag::GraphNode> = manifest
                .nodes
                .iter()
                .map(|n| (n.node.as_str(), n))
                .collect();

            // Atomic upfront validation of EVERY node before mutating disk state.
            let mut seen_keys = std::collections::BTreeSet::new();
            let mut validated_specs: BTreeMap<String, (SubmitBody, String)> = BTreeMap::new();
            for name in &topo {
                let node = by_name[name.as_str()];
                let mut spec = node.spec.clone();
                // Ensure CAS-published outputs are also present in spec.outputs so workers can upload them.
                for ao in &node.artifact_outputs {
                    if !spec.outputs.contains(&ao.name) {
                        spec.outputs.push(ao.name.clone());
                    }
                }
                validate_submit(state, &all, &who, &mut spec, &blob)?;
                if !seen_keys.insert(spec.idempotency_key.clone()) {
                    return Err(format!(
                        "duplicate-node-idempotency-key: {:?} repeated in graph",
                        spec.idempotency_key
                    ));
                }
                if let Some(j) = all.iter().find(|j| {
                    j.submitter == who.id && j.spec.idempotency_key == spec.idempotency_key
                }) {
                    return Err(format!(
                        "idempotency-conflict: node {:?} key {} already names {}",
                        name, spec.idempotency_key, j.id
                    ));
                }
                if !fresh_workers.is_empty()
                    && !fresh_workers
                        .iter()
                        .any(|w| static_fit(&w.ad, &spec, &who.id))
                {
                    return Err(format!(
                        "no-worker-can-fit: graph node {:?} profile {} class {} labels {:?}",
                        name, spec.profile, spec.class, spec.requirements
                    ));
                }
                let body_sha = sha256_hex(serde_json::to_string(&spec).unwrap().as_bytes());
                validated_specs.insert(name.clone(), (spec, body_sha));
            }

            let graph_seq = existing_graphs
                .iter()
                .map(|g| g.sequence)
                .max()
                .unwrap_or(0)
                .checked_add(1)
                .ok_or("corrupt-record: graph sequence overflow")?;
            let graph_id = format!("graph-{graph_seq:06}");

            let start_job_seq = all
                .iter()
                .map(|j| j.sequence)
                .max()
                .unwrap_or(0)
                .checked_add(1)
                .ok_or("corrupt-record: sequence overflow")?;
            let mut node_to_job_id: BTreeMap<String, String> = BTreeMap::new();
            let mut node_to_seq: BTreeMap<String, u64> = BTreeMap::new();
            for (next_job_seq, name) in (start_job_seq..).zip(topo.iter()) {
                if next_job_seq >= u64::MAX - 1 {
                    return Err("corrupt-record: sequence overflow".into());
                }
                node_to_job_id.insert(name.clone(), format!("job-{next_job_seq:06}"));
                node_to_seq.insert(name.clone(), next_job_seq);
            }

            let mut links = Vec::with_capacity(topo.len());
            let mut created_jobs = Vec::with_capacity(topo.len());
            for name in &topo {
                let node = by_name[name.as_str()];
                let parents = crate::dag::effective_parents(node);
                let depends_on: Vec<String> =
                    parents.iter().map(|p| node_to_job_id[p].clone()).collect();
                let initial_state = if parents.is_empty() {
                    "queued"
                } else {
                    "waiting"
                };
                // Pre-populate pre-pinned external CAS inputs on root nodes immediately.
                let mut resolved_inputs = Vec::new();
                if parents.is_empty() {
                    for art in &node.artifact_inputs {
                        if let Some(pinned) = &art.sha256 {
                            resolved_inputs.push(ResolvedArtifactInput {
                                from_node: None,
                                from_job_id: None,
                                output: None,
                                mount_as: art.mount_as.clone(),
                                sha256: pinned.clone(),
                                blob_key: crate::dag::opaque_blob_key(pinned)?,
                                bytes: None,
                                peer_worker_id: None,
                                peer_net_zone: None,
                                peer_url: None,
                                peer_token: None,
                                peer_token_expires_unix_secs: None,
                                presigned_url: art.presigned_url.clone(),
                            });
                        }
                    }
                }
                let (spec, body_sha256) = validated_specs.remove(name).unwrap();
                let job_id = node_to_job_id[name].clone();
                let job = Job {
                    schema: JOB_SCHEMA.into(),
                    id: job_id.clone(),
                    sequence: node_to_seq[name],
                    submitter: who.id.clone(),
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
                    depends_on,
                    resolved_artifact_inputs: resolved_inputs,
                };
                save_job(state, &job)?;
                created_jobs.push(job);
                links.push(crate::dag::GraphNodeLink {
                    node: name.clone(),
                    job_id,
                    parents,
                    input_refs: node.input_refs.clone(),
                    artifact_inputs: node.artifact_inputs.clone(),
                });
            }

            let graph_rec = ReferenceGraphRecord {
                schema: "farmd/graph-record/v1".into(),
                id: graph_id,
                sequence: graph_seq,
                submitter: who.id.clone(),
                idempotency_key: manifest.idempotency_key.clone(),
                body_sha256: graph_body_sha,
                submitted_ms: now,
                nodes: links,
            };
            save_reference_graph(state, &graph_rec)?;
            Ok((
                json!({
                    "schema": "farmd/graph-submit/v1",
                    "graph": graph_rec,
                    "duplicate": false,
                    "jobs": created_jobs,
                }),
                no_blob(),
            ))
        }
        "claim" => {
            role(&who, "claim", &["worker"])?;
            let ClaimBody { mut ad } = parse(req.body, "claim")?;
            validate_ad(&ad)?;
            granted_labels(&cfg.state, &who.id, &mut ad.labels);
            let assigned = assigned_labels(&cfg.state, &who.id, &mut ad.labels);
            // The server's own running attempts bound the advertisement:
            // a restarted or lying worker cannot reclaim capacity it still
            // holds, claim beside its exclusive job, or inflate free space.
            let mine: Vec<&Record> = all
                .iter()
                .filter(|j| {
                    j.state == "running" && j.attempts.last().is_some_and(|a| a.worker == who.id)
                })
                .collect();
            let mut why = if ad.vetoed {
                "vetoed".to_string()
            } else {
                "no free slot".into()
            };
            let mut used = governor::DeclaredWork::default();
            for j in &mine {
                used.add(
                    j.spec.admission_key(),
                    j.spec.resources.millicores(),
                    j.spec.resources.memory_bytes,
                    j.spec.resources.disk_bytes,
                );
            }
            if used.primary_slots > ad.running
                || used.soak_slots > ad.soak.as_ref().map_or(0, |s| s.running)
            {
                why = format!(
                    "server has {} running attempt(s) for this worker",
                    mine.len()
                );
                ad.can_claim = false;
            }
            if mine.iter().any(|j| j.spec.resources.exclusive) {
                why = "exclusive job running".into();
                ad.can_claim = false;
            }
            ad.running = ad.running.max(used.primary_slots).min(ad.slots);
            ad.free_cpus = ad
                .free_cpus
                .min(ad.cpus.saturating_sub(used.primary_cpu.div_ceil(1000)));
            if ad.cpu_millicores != 0 {
                ad.free_cpu_millicores = ad
                    .free_cpu_millicores
                    .min(ad.cpu_millicores.saturating_sub(used.primary_cpu));
            }
            ad.free_memory_bytes = ad
                .free_memory_bytes
                .min(ad.memory_bytes.saturating_sub(used.primary_memory));
            if let Some(s) = &mut ad.soak {
                s.running = s.running.max(used.soak_slots).min(s.concurrency);
                let static_free = s.static_memory_bytes.saturating_sub(used.memory());
                ad.free_memory_bytes = ad.free_memory_bytes.min(static_free);
                s.free_memory_bytes = s
                    .free_memory_bytes
                    .min(s.memory_cap_bytes.saturating_sub(used.soak_memory))
                    .min(static_free);
            }
            ad.free_disk_bytes = ad
                .free_disk_bytes
                .min(ad.disk_bytes.saturating_sub(used.disk));
            if ad.running >= ad.slots && ad.soak.as_ref().is_none_or(|s| s.running >= s.concurrency)
            {
                ad.can_claim = false;
            }
            let rec = WorkerRecord {
                id: who.id.clone(),
                last_seen_ms: now,
                ad: ad.clone(),
            };
            let unchanged = workers.iter().any(|w| {
                w.id == who.id
                    && w.ad == rec.ad
                    && now.saturating_sub(w.last_seen_ms) < cfg.worker_stale_ms / 2
            });
            if ad.utilization.is_some()
                && !workers
                    .iter()
                    .any(|w| w.id == who.id && w.ad.utilization == ad.utilization)
            {
                let waiting = !ad.vetoed
                    && all.iter().any(|j| {
                        j.state == "queued"
                            && (j.spec.background()
                                || j.spec.profile.starts_with("selfplay-")
                                || crate::shared::priority_bucket(&j.spec.class, &j.spec.profile)
                                    == "low-priority-background")
                            && static_fit(&ad, &j.spec, &j.submitter)
                            && image_allowed(state, &who.id, j)
                    });
                if let Err(e) = crate::fleet::record_minute(state, &rec, now, waiting) {
                    eprintln!("farmd: could not record machine counters: {e}");
                }
            }
            if !unchanged {
                atomic_write(
                    &state.join("workers").join(format!("{}.json", who.id)),
                    serde_json::to_string_pretty(&rec).unwrap().as_bytes(),
                )?;
            }
            if !ad.can_claim {
                return Ok((json!({"job": null, "why": why}), no_blob()));
            }
            let mut eligible = Vec::new();
            for (i, j) in all.iter().enumerate() {
                if j.state == "queued"
                    && current_fit(&ad, j)
                    && image_allowed(state, &who.id, j)
                    && !own_kind_full(&who.id, &ad, j, &all)
                {
                    eligible.push((i, std::cmp::Reverse(job_priority(state, j)?)));
                }
            }
            // Aged protection before class credits. A protected or urgent job
            // that no worker has room for reserves one of them, which drains
            // instead of taking small work forever. Every other worker goes
            // on, and so does this one for a job that may pass.
            let mut reserving = Vec::new();
            for j in all.iter().filter(|j| {
                j.state == "queued"
                    && envelope_fit(&ad, j)
                    && !current_fit(&ad, j)
                    && reserved_worker(
                        cfg,
                        j,
                        &all,
                        workers
                            .iter()
                            .filter(|w| w.id != who.id && fresh(cfg, w, now))
                            .map(|w| (w.id.as_str(), &w.ad))
                            .chain([(who.id.as_str(), &ad)]),
                    ) == Some(who.id.as_str())
            }) {
                let priority = job_priority(state, j)?;
                if reserves(cfg, j, priority, now)
                    && holds_now(cfg.protected_after_ms, j.submitted_ms, priority, now)
                {
                    reserving.push((rank(cfg, j, priority, now), j.sequence, priority, j));
                }
            }
            if let Some(&(.., priority, j)) = reserving.iter().min_by_key(|r| (r.0, r.1)) {
                let free = surely_free_ms(&who.id, &ad, j, &all);
                eligible.retain(|&(i, std::cmp::Reverse(p))| {
                    passes_holder(cfg, (&all[i], p), (j, priority), free, now)
                });
                if eligible.is_empty() {
                    return Ok((
                        json!({"job": null, "why": format!("protected job {} reserved: draining", j.id)}),
                        no_blob(),
                    ));
                }
            }
            let own_order = |&(i, priority): &(usize, std::cmp::Reverse<i32>)| {
                let j = &all[i];
                (
                    j.spec.background(),
                    rank(cfg, j, priority.0, now),
                    !protected(cfg, j, now),
                    claim_locality_weight(
                        j,
                        &who.id,
                        ad.net_zone.as_deref(),
                        &ad.cached_oci_digests,
                    ),
                    if protected(cfg, j, now) {
                        j.submitted_ms as i128
                    } else {
                        j.submitted_ms as i128
                            - cfg.credits_ms.get(&j.spec.class).copied().unwrap_or(0) as i128
                    },
                    j.sequence,
                )
            };
            let mut heads: BTreeMap<&str, (usize, std::cmp::Reverse<i32>)> = BTreeMap::new();
            for e in &eligible {
                let head = heads.entry(&all[e.0].submitter).or_insert(*e);
                if own_order(e) < own_order(head) {
                    *head = *e;
                }
            }
            let Some(i) = next_turn(cfg, &all, heads.into_values().collect(), now) else {
                let mut answer = json!({"job": null, "why": "nothing eligible"});
                if let Some(offer) = image_offer(cfg, &all, &ad, &who.id, now)? {
                    answer["image"] = serde_json::to_value(offer).unwrap();
                }
                return Ok((answer, no_blob()));
            };
            let j = &mut all[i];
            let generation = j
                .attempts
                .iter()
                .map(|a| a.generation)
                .max()
                .unwrap_or(0)
                .checked_add(1)
                .ok_or("corrupt-record: generation overflow")?;
            j.attempts.push(Attempt {
                worker: who.id.clone(),
                generation,
                lease_expires_ms: now.saturating_add(cfg.lease_ms),
                started_ms: now,
                outcome: None,
                reason: None,
                peaks: None,
                timings: None,
            });
            j.state = "running".into();
            j.updated_ms = now;
            j.log_bytes = 0;
            j.log_truncated = false;
            j.artifacts.clear();
            j.missing_outputs.clear();
            j.progress = None;
            // Refuse an unusable planted boundary (generation or attempt
            // count) before blanking the log it would lose.
            validate_job(j)?;
            atomic_write(&state.join("logs").join(format!("{}.log", j.id)), b"")?;
            save_job(state, j)?;
            let mut granted_job = j.clone();
            attach_claim_cas_peers(
                state,
                cfg,
                &mut granted_job,
                &who.id,
                ad.net_zone.as_deref(),
                &workers,
                now,
            );
            // A worker has no use for the category, and one older than 0.65.0
            // refuses a job that carries it.
            let mut granted = json!(granted_job);
            if let Some(spec) = granted["spec"].as_object_mut() {
                spec.remove("category");
            }
            without_labels(&mut granted, &assigned);
            let out = json!({"job": granted, "generation": generation, "lease_ms": cfg.lease_ms, "log_cap_bytes": cfg.log_cap, "artifact_cap_bytes": cfg.artifact_cap});
            gc_state(state, &all, None); // cleared artifacts leave no quota wedge
            Ok((out, no_blob()))
        }
        _ => handle_rest(cfg, &who, &mut all, &workers, now, req, blob),
    }
}

fn handle_rest(
    cfg: &ServerConfig,
    who: &TokenRecord,
    all: &mut [Record],
    workers: &[WorkerRecord],
    now: u64,
    req: Request,
    blob: Incoming,
) -> Result<(Value, Outgoing), String> {
    let state = &cfg.state;
    match req.verb.as_str() {
        "renew" => {
            role(who, "renew", &["worker"])?;
            let b: RenewBody = parse(req.body, "renew")?;
            if b.progress.as_deref().is_some_and(|p| !bounded(p, 512)) {
                return Err("bad-progress: over 512 bytes or control characters".into());
            }
            let i = find(all, &b.job_id)?;
            let reclaim = soak_reclaim_requested(all, workers, &who.id, &all[i]);
            let j = &mut all[i];
            fenced(state, j, who, b.generation, "renew")?;
            crate::accounting::observe_pause(
                state,
                &b.job_id,
                b.generation,
                now,
                b.progress.as_deref() == Some("owner-paused"),
            )?;
            j.attempts.last_mut().unwrap().lease_expires_ms = now.saturating_add(cfg.lease_ms);
            j.progress = b.progress;
            j.updated_ms = now;
            save_job(state, j)?;
            Ok((
                json!({"cancel_requested": j.cancel_requested, "soak_reclaim_requested": reclaim,
                       "owner_pause_requeue": true, "lease_expires_ms": now.saturating_add(cfg.lease_ms)}),
                no_blob(),
            ))
        }
        "append-log" => {
            role(who, "append-log", &["worker"])?;
            let b: AppendLogBody = parse(req.body, "append-log")?;
            let i = find(all, &b.job_id)?;
            fenced(state, &mut all[i], who, b.generation, "append-log")?;
            let path = state.join("logs").join(format!("{}.log", all[i].id));
            let bytes = replayed_log_suffix(&path, &all[i], b.offset, blob.bytes())?;
            if !all[i].log_truncated && (!bytes.is_empty() || b.offset == all[i].log_bytes) {
                let room = cfg.log_cap.saturating_sub(all[i].log_bytes) as usize;
                let mut add = bytes[..bytes.len().min(room)].to_vec();
                let truncated = bytes.len() > room;
                if truncated {
                    add.extend_from_slice(
                        format!(
                            "{LOG_TRUNCATION_PREFIX}{}{LOG_TRUNCATION_SUFFIX}",
                            cfg.log_cap
                        )
                        .as_bytes(),
                    );
                }
                // Logs are state bulk too, marker included.
                quota(cfg, state, all, add.len() as u64, None)?;
                let j = &mut all[i];
                j.log_truncated = truncated;
                // Append, reconciling the file to the record first: a crash
                // between log and record cannot duplicate a chunk on retry.
                let mut f = std::fs::OpenOptions::new()
                    .create(true)
                    .truncate(false)
                    .write(true)
                    .open(path)
                    .map_err(|e| e.to_string())?;
                f.set_len(j.log_bytes)
                    .and_then(|()| f.seek(SeekFrom::End(0)))
                    .and_then(|_| f.write_all(&add))
                    .and_then(|()| f.sync_all())
                    .map_err(|e| e.to_string())?;
                j.log_bytes += add.len() as u64;
                j.updated_ms = now;
                save_job(state, j)?;
            }
            Ok((
                json!({"log_bytes": all[i].log_bytes, "truncated": all[i].log_truncated}),
                no_blob(),
            ))
        }
        "upload" => {
            role(who, "upload", &["worker"])?;
            let b: UploadBody = parse(req.body, "upload")?;
            let i = find(all, &b.job_id)?;
            fenced(state, &mut all[i], who, b.generation, "upload")?;
            if !all[i].spec.outputs.contains(&b.path) {
                return Err(format!(
                    "undeclared-output: {:?} not in {:?}",
                    b.path, all[i].spec.outputs
                ));
            }
            let others: u64 = all[i]
                .artifacts
                .iter()
                .filter(|a| a.path != b.path)
                .map(|a| a.bytes)
                .sum();
            if others.saturating_add(blob.len()) > cfg.artifact_cap {
                return Err(format!(
                    "artifact-cap: {} + {} bytes over cap {}",
                    others,
                    blob.len(),
                    cfg.artifact_cap
                ));
            }
            let sha = blob.sha256();
            quota(cfg, state, all, blob.len(), Some(&sha))?;
            blob.publish(state, &sha)?;
            let j = &mut all[i];
            j.artifacts.retain(|a| a.path != b.path);
            j.artifacts.push(Artifact {
                path: b.path,
                sha256: sha,
                bytes: blob.len(),
            });
            j.updated_ms = now;
            save_job(state, j)?;
            let out = json!({"job": j});
            gc_state(state, all, None); // a replaced output leaves no orphan
            Ok((out, no_blob()))
        }
        "report" | "report-usage" => {
            role(who, "report", &["worker"])?;
            let b: ReportBody = parse(req.body, "report")?;
            let owner_pause = req.verb == "report-usage"
                && b.outcome == "evicted"
                && b.reason
                    .starts_with(crate::accounting::OWNER_PAUSE_REQUEUED);
            if !matches!(
                b.outcome.as_str(),
                "succeeded" | "failed" | "could_not_run" | "aborted" | "refused" | "evicted"
            ) {
                return Err(format!("bad-outcome: {}", b.outcome));
            }
            if !bounded(&b.reason, 4096) {
                return Err("bad-reason: over 4096 bytes or control characters".into());
            }
            if b.exit_code.is_some_and(|c| !(-256..=256).contains(&c)) {
                return Err(format!(
                    "bad-exit-code: {:?} outside -256..=256",
                    b.exit_code
                ));
            }
            let i = find(all, &b.job_id)?;
            if b.peaks.as_ref().is_some_and(|p| !p.valid()) {
                return Err("bad-peaks: empty, or a counter over its bound".into());
            }
            if b.measurements.as_ref().is_some_and(|m| !m.valid()) {
                return Err("bad-measurements: bounded peak and source required".into());
            }
            if b.timings
                .as_ref()
                .is_some_and(|t| b.outcome != "refused" && !t.valid_for(Some(&b.outcome)))
            {
                return Err("bad-timings: unknown cache, a phase over its bound, or phases the outcome cannot carry".into());
            }
            if b.missing_outputs
                .iter()
                .any(|o| !all[i].spec.outputs.contains(o))
            {
                return Err("bad-report: missing_outputs not declared".into());
            }
            if !unique(&b.missing_outputs) {
                return Err("bad-report: duplicate missing_outputs".into());
            }
            let j = &mut all[i];
            fenced(state, j, who, b.generation, "report")?;
            if b.outcome == "evicted" && !j.spec.background() && !owner_pause {
                return Err("bad-outcome: evicted for non-soak work".into());
            }
            // Peaks belong to a payload that spawned, judged on the
            // outcome the worker reported: clearing only `refused`
            // left a could-not-run to fail the save as a corrupt
            // record (which the worker retries, losing the attempt),
            // and judging after the tombstone below would let a
            // cancelled refusal keep numbers for work that never ran,
            // while a cancelled success must keep its real ones.
            let peaks = if matches!(b.outcome.as_str(), "succeeded" | "failed" | "aborted") {
                b.peaks.clone()
            } else {
                None
            };
            let timings = if b.outcome == "refused" {
                None
            } else {
                b.timings.clone()
            };
            let (b_outcome, b_reason) = if j.cancel_requested && b.outcome != "aborted" {
                (
                    "aborted".to_string(),
                    format!("cancelled; worker reported {}: {}", b.outcome, b.reason),
                )
            } else {
                (b.outcome.clone(), b.reason.clone())
            };
            let b = ReportBody {
                outcome: b_outcome,
                reason: truncate_str(&b_reason, 4000),
                ..b
            };
            let a = j.attempts.last_mut().unwrap();
            a.outcome = Some(b.outcome.clone());
            a.reason = Some(b.reason.clone());
            a.peaks = peaks;
            a.timings = timings;
            if b.outcome == "evicted" {
                j.evictions = j.evictions.saturating_add(1);
                let generation = j.attempts.last().unwrap().generation;
                j.attempts.retain(|a| {
                    a.generation == generation || a.outcome.as_deref() != Some("evicted")
                });
            }
            if b.outcome == "refused" {
                // The worker ran nothing — admission refused it, or
                // the image cache turned cold between the claim and
                // plan — so it consumes no attempt; keep only this
                // newest refusal (its
                // generation still fences), never an unbounded history
                // of races. A cancellation tombstone already turned a
                // refusal into aborted above.
                let generation = j.attempts.last().unwrap().generation;
                j.attempts.retain(|a| {
                    a.generation == generation || a.outcome.as_deref() != Some("refused")
                });
            }
            // Setup/verification could-not-run retries; a failure (timeout
            // included) does not. A tombstone turns requeue into aborted.
            j.state = match b.outcome.as_str() {
                "refused" | "evicted" => "queued".into(),
                "could_not_run" if j.cancel_requested => "aborted".into(),
                "could_not_run" if j.consumed_attempts() < j.spec.max_attempts => "queued".into(),
                o => o.into(),
            };
            j.result_reason = j.terminal().then(|| b.reason.clone());
            j.exit_code = if b.outcome == "refused" {
                None
            } else {
                b.exit_code
            };
            j.missing_outputs = if b.outcome == "refused" {
                Vec::new()
            } else {
                b.missing_outputs
            };
            j.updated_ms = now;
            let usage = if b.outcome == "evicted" {
                let mut usage = b.measurements.unwrap_or_default();
                usage.interrupted_peaks = b.peaks;
                Some(usage)
            } else {
                b.measurements
            };
            finish_job_update(state, j, true, usage)?;
            let reported = j.clone();
            if reported.terminal() {
                reconcile_reference_graphs(state, all, workers, now)?;
            }
            Ok((json!({"job": reported}), no_blob()))
        }
        _ => handle_read(cfg, who, all, workers, now, req),
    }
}

/// What part of the fleet view to answer with.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct FleetBody {
    /// `now`, `summary`, `machines`, `load`, or `jobs`.
    pub(crate) view: String,
    pub(crate) hours: u64,
    pub(crate) category: Option<String>,
}

fn fleet_view(
    cfg: &ServerConfig,
    all: &[Record],
    workers: &[WorkerRecord],
    now: u64,
    body: &FleetBody,
) -> Result<Value, String> {
    if !matches!(body.hours, 24 | 168) {
        return Err("bad-window: fleet takes 24h or 7d".into());
    }
    if body
        .category
        .as_deref()
        .is_some_and(|c| !crate::valid_category(c))
    {
        return Err("bad-category: 1 to 64 of a-z A-Z 0-9 . _ -".into());
    }
    match body.view.as_str() {
        "now" => {
            let mut v = crate::fleet::now_view(all, workers, now, |w| fresh(cfg, w, now));
            v["waiting_for_approval"] = json!(waiting_ids(&cfg.state)?);
            v["registers_again"] = json!(again_ids(&cfg.state)?);
            Ok(v)
        }
        "machines" => crate::fleet::machines(&cfg.state, workers, now),
        "summary" => {
            let mut v = crate::fleet::summary(all, workers, now, |w, j| {
                static_fit(&w.ad, &j.spec, &j.submitter)
            });
            v["waiting_for_approval"] = json!(waiting_ids(&cfg.state)?);
            v["registers_again"] = json!(again_ids(&cfg.state)?);
            Ok(v)
        }
        "load" => crate::fleet::load_view(&cfg.state, now, body.hours),
        "jobs" => {
            crate::fleet::jobs_view(&cfg.state, all, now, body.hours, body.category.as_deref())
        }
        other => Err(format!(
            "bad-view: {other:?} (now, summary, machines, load, or jobs)"
        )),
    }
}

/// The fleet view read straight from a server's state directory, for the
/// portal beside it. Needs that directory's owner, and changes no record.
pub(crate) fn local_fleet(state: &Path, body: &FleetBody) -> Result<Value, String> {
    if !state.join("jobs").is_dir() {
        return Err(format!("no-server-state: {}", state.display()));
    }
    let cfg = ServerConfig::new(state.to_path_buf());
    let _lock = txn_lock_wait(state, Duration::from_secs(5))?;
    let (all, workers) = (jobs(state)?, worker_records(state)?);
    fleet_view(&cfg, &all, &workers, now_ms(), body)
}

/// Record how busy the farm is, for as long as the server runs.
fn record_load_forever(cfg: &ServerConfig) {
    let every = std::env::var("FARMD_LOAD_SAMPLE_SECS")
        .ok()
        .and_then(|v| v.parse().ok())
        .filter(|s| (1..=3600).contains(s))
        .unwrap_or(crate::fleet::SAMPLE_SECS);
    loop {
        let taken = txn_lock_wait(&cfg.state, Duration::from_secs(5)).and_then(|_lock| {
            let now = now_ms();
            let workers = worker_records(&cfg.state)?;
            crate::fleet::sample(&cfg.state, &jobs(&cfg.state)?, &workers, now, |w| {
                fresh(cfg, w, now)
            })
        });
        if let Err(e) = taken {
            eprintln!("farmd serve: load history: {e}");
        }
        std::thread::sleep(Duration::from_secs(every));
    }
}

fn handle_read(
    cfg: &ServerConfig,
    who: &TokenRecord,
    all: &mut [Record],
    workers: &[WorkerRecord],
    now: u64,
    req: Request,
) -> Result<(Value, Outgoing), String> {
    let state = &cfg.state;
    match req.verb.as_str() {
        "fleet" => {
            role(who, "fleet", &["admin"])?;
            let body: FleetBody = parse(req.body, "fleet")?;
            Ok((fleet_view(cfg, all, workers, now, &body)?, no_blob()))
        }
        "memory-loss" => {
            role(who, "memory-loss", &["admin"])?;
            let body: MemoryLossBody = parse(req.body, "memory-loss")?;
            if !matches!(body.hours, 24 | 168) {
                return Err("bad-window: memory-loss requires 24h or 7d".into());
            }
            Ok((
                crate::accounting::query(state, all, now, body.hours, body.job_id.as_deref())?,
                no_blob(),
            ))
        }
        "hold" | "release" | "reorder" => {
            let verb = req.verb.as_str();
            role(who, verb, &["submitter", "admin"])?;
            let (id, control) = parse_queue_control(verb, req.body)?;
            let j = &mut all[find(all, &id)?];
            own(who, j)?;
            if !matches!(j.state.as_str(), "queued" | "waiting") {
                return Err(format!("job-not-queued: {} is {}", j.id, j.state));
            }
            let priority = match control {
                QueueControl::Reorder(priority) => {
                    atomic_write(&priority_path(state, j), priority.to_string().as_bytes())?;
                    priority
                }
                QueueControl::Hold | QueueControl::Release => {
                    if matches!(control, QueueControl::Release)
                        && j.state == "waiting"
                        && !j.depends_on.is_empty()
                    {
                        return Err(format!(
                            "waiting-on-parents: {} waits on {:?}",
                            j.id, j.depends_on
                        ));
                    }
                    let priority = job_priority(state, j)?;
                    let next = if matches!(control, QueueControl::Hold) {
                        "waiting"
                    } else {
                        "queued"
                    };
                    if j.state != next {
                        j.state = next.into();
                        j.updated_ms = now;
                        save_job(state, j)?;
                    }
                    priority
                }
            };
            Ok((json!({"job": j, "priority": priority}), no_blob()))
        }
        "cancel" => {
            role(who, "cancel", &["submitter", "admin"])?;
            let b: IdBody = parse(req.body, "cancel")?;
            let i = find(all, &b.job_id)?;
            own(who, &all[i])?;
            let j = &mut all[i];
            if j.terminal() {
                return Err(format!("already-terminal: {} is {}", j.id, j.state));
            }
            j.cancel_requested = true;
            if matches!(j.state.as_str(), "queued" | "waiting") {
                j.state = "cancelled".into();
                j.result_reason = Some(format!("cancelled by {} before claim", who.id));
            }
            j.updated_ms = now;
            finish_job_update(state, j, false, None)?;
            let cancelled_job = j.clone();
            if cancelled_job.terminal() {
                reconcile_reference_graphs(state, all, workers, now)?;
            }
            Ok((json!({"job": cancelled_job}), no_blob()))
        }
        "graph-status" => {
            role(
                who,
                "graph-status",
                &["client", "submitter", "worker", "admin"],
            )?;
            let gid = req.body["graph_id"]
                .as_str()
                .filter(|s| safe_id(s))
                .ok_or("bad-graph-id")?;
            let graphs = load_reference_graphs(state)?;
            let g = graphs
                .into_iter()
                .find(|g| g.id == gid && (who.role == "admin" || g.submitter == who.id))
                .ok_or_else(|| format!("unknown-graph: {gid}"))?;
            let job_by_id: BTreeMap<&str, &Record> =
                all.iter().map(|j| (j.id.as_str(), j)).collect();
            let job_states: BTreeMap<String, String> = all
                .iter()
                .map(|j| (j.id.clone(), j.state.clone()))
                .collect();
            let resolved = crate::dag::resolve_dag_node_states(&g.nodes, &job_states);
            let nodes: Vec<Value> = g
                .nodes
                .iter()
                .map(|link| {
                    let st = resolved.get(&link.node);
                    let job_opt = job_by_id.get(link.job_id.as_str()).copied();
                    let effective_state = job_opt
                        .map(|j| j.state.as_str())
                        .or_else(|| st.map(|s| s.state.as_str()))
                        .unwrap_or("waiting");
                    let effective_reason = job_opt
                        .and_then(|j| j.result_reason.as_deref())
                        .or_else(|| st.map(|s| s.reason.as_str()))
                        .unwrap_or(effective_state);
                    json!({
                        "node": link.node,
                        "job_id": link.job_id,
                        "parents": link.parents,
                        "state": effective_state,
                        "reason": effective_reason,
                        "resolved_artifact_inputs": job_opt.map(|j| &j.resolved_artifact_inputs),
                    })
                })
                .collect();
            Ok((
                json!({
                    "schema": "farmd/graph-status/v1",
                    "id": g.id,
                    "idempotency_key": g.idempotency_key,
                    "nodes": nodes,
                }),
                no_blob(),
            ))
        }
        "status" => {
            let b: IdBody = parse(req.body, "status")?;
            let j = &all[find(all, &b.job_id)?];
            own(who, j)?;
            Ok((
                json!({"job": j, "explain": explain(cfg, j, all, workers, now), "priority": job_priority(state, j)?}),
                no_blob(),
            ))
        }
        "queue" => {
            role(who, "queue", &["submitter", "admin"])?;
            let b: QueueBody = parse(req.body, "queue")?;
            if !(1..=100).contains(&b.limit)
                || b.offset > 1_000_000
                || b.after_worker
                    .as_deref()
                    .is_some_and(|w| !w.is_empty() && !safe_id(w))
            {
                return Err(format!("bad-queue-limit: {} (1..=100)", b.limit));
            }
            let visible: Vec<&Record> = all
                .iter()
                .filter(|j| who.role == "admin" || j.submitter == who.id)
                .filter(|j| !b.active || !j.terminal())
                .collect();
            // Byte-bounded as well as count-bounded, and cursors rather
            // than offsets for the CLI: a maximal record cannot push a
            // page past the client cap, and a record pruned between
            // pages skips and duplicates nothing. At least one row of a
            // non-empty collection always fits, so paging progresses.
            let (off, lim) = (b.offset as usize, b.limit as usize);
            let job_rest: Vec<&Record> = match b.after_sequence {
                Some(a) => visible.iter().copied().filter(|j| j.sequence > a).collect(),
                None => visible.iter().copied().skip(off).collect(),
            };
            let worker_rest: Vec<&WorkerRecord> = match &b.after_worker {
                Some(a) => workers.iter().filter(|w| &w.id > a).collect(),
                None => workers.iter().skip(off).collect(),
            };
            let mut used = 0u64;
            let mut rows: Vec<Value> = Vec::new();
            let mut last_sequence = None;
            for j in job_rest.iter().take(lim) {
                let row = json!({"job": j, "explain": explain(cfg, j, all, workers, now), "priority": job_priority(state, j)?});
                let n = serde_json::to_vec(&row).unwrap().len() as u64 + 1;
                if !rows.is_empty() && used + n > QUEUE_PAGE_BYTES {
                    break;
                }
                used += n;
                last_sequence = Some(j.sequence);
                rows.push(row);
            }
            let mut worker_page: Vec<&WorkerRecord> = Vec::new();
            for w in worker_rest.iter().take(lim) {
                let n = serde_json::to_vec(w).unwrap().len() as u64 + 1;
                if (!worker_page.is_empty() || !rows.is_empty()) && used + n > QUEUE_PAGE_BYTES {
                    break;
                }
                used += n;
                worker_page.push(w);
            }
            // What a submitter waits behind. No label, profile or reason:
            // those are the other team's own words.
            let others: Vec<Value> = all
                .iter()
                .filter(|j| who.role != "admin" && j.submitter != who.id)
                .filter(|j| matches!(j.state.as_str(), "queued" | "running"))
                .take(MAX_OTHER_JOBS)
                .map(|j| {
                    json!({"id": j.id, "state": j.state, "class": j.spec.class,
                           "cpu_millicores": j.spec.resources.millicores(),
                           "memory_bytes": j.spec.resources.memory_bytes,
                           "submitter": j.submitter, "submitted_ms": j.submitted_ms})
                })
                .collect();
            let next_after_sequence =
                (job_rest.len() > rows.len()).then(|| last_sequence.unwrap_or(0));
            let next_after_worker = (worker_rest.len() > worker_page.len()).then(|| {
                worker_page
                    .last()
                    .map(|w| w.id.clone())
                    .unwrap_or_else(|| b.after_worker.clone().unwrap_or_default())
            });
            let taken = rows.len().max(worker_page.len());
            let next = (next_after_sequence.is_some() || next_after_worker.is_some())
                .then_some((off + taken.max(1)) as u64);
            Ok((
                json!({"jobs": rows, "others": others,
                       "workers": worker_page, "jobs_total": visible.len(),
                       "workers_total": workers.len(), "offset": b.offset,
                       "next_offset": next, "next_after_sequence": next_after_sequence,
                       "next_after_worker": next_after_worker}),
                no_blob(),
            ))
        }
        "get-log" => {
            let b: GetLogBody = parse(req.body, "get-log")?;
            let j = &all[find(all, &b.job_id)?];
            let assigned_to_worker =
                who.role == "worker" && j.attempts.last().is_some_and(|a| a.worker == who.id);
            if !assigned_to_worker {
                own(who, j)?;
            }
            if b.offset > j.log_bytes {
                return Err(format!(
                    "wrong-offset: log is {} bytes, asked from {}",
                    j.log_bytes, b.offset
                ));
            }
            if j.artifacts.is_empty() {
                mark_collected(state, who, j, now);
            }
            // Opened under the lock, read after it (see Outgoing::Log).
            let out = match std::fs::File::open(state.join("logs").join(format!("{}.log", j.id))) {
                Ok(mut f) => {
                    use std::io::{Seek, SeekFrom};
                    let _ = f.seek(SeekFrom::Start(b.offset));
                    Outgoing::Log(f, j.log_bytes - b.offset)
                }
                Err(_) => no_blob(),
            };
            Ok((
                json!({"log_bytes": j.log_bytes, "truncated": j.log_truncated}),
                out,
            ))
        }
        "get-blob" => {
            let b: GetBlobBody = parse(req.body, "get-blob")?;
            if !sha256_id(&b.sha256) {
                return Err(format!("bad-sha256: {:?}", b.sha256));
            }
            let i = find(all, &b.job_id)?;
            if who.role == "worker" {
                // A worker may fetch only its current fenced attempt's input.
                let j = &mut all[i];
                fenced(
                    state,
                    j,
                    who,
                    b.generation
                        .ok_or("get-blob needs generation for a worker")?,
                    "get-blob",
                )?;
                if j.spec.input.blob_sha256.as_deref() != Some(&b.sha256)
                    && !j
                        .resolved_artifact_inputs
                        .iter()
                        .any(|a| a.sha256 == b.sha256)
                {
                    return Err("blob-not-yours: not this attempt's input".into());
                }
            } else {
                let j = &all[i];
                own(who, j)?;
                if j.spec.input.blob_sha256.as_deref() != Some(&b.sha256)
                    && !j.artifacts.iter().any(|a| a.sha256 == b.sha256)
                {
                    return Err("blob-not-yours: job does not reference it".into());
                }
                // `collect` reads them in order.
                if j.artifacts.last().is_some_and(|a| a.sha256 == b.sha256) {
                    mark_collected(state, who, j, now);
                }
            }
            // Served as stored, opened under the lock and read after it:
            // the worker verifies against the record hash, so a tampered
            // blob is caught where it would be executed.
            let f = std::fs::File::open(state.join("blobs").join(&b.sha256))
                .map_err(|e| format!("blob-missing: {}: {e}", b.sha256))?;
            Ok((json!({"sha256": b.sha256}), Outgoing::Blob(f, b.sha256)))
        }
        v => Err(format!("unknown-verb: {v}")),
    }
}

/// Allowed roles and blob cap per verb, decided from the header alone.
fn verb_caps(cfg: &ServerConfig, verb: &str) -> Option<(&'static [&'static str], u64)> {
    Some(match verb {
        "submit" => (&["submitter", "admin"], BLOB_CAP),
        "append-log" => (&["worker"], LOG_CHUNK_CAP),
        "upload" => (&["worker"], cfg.artifact_cap),
        "claim" | "renew" | "report" | "report-usage" | "get-image" => (&["worker"], 0),
        "memory-loss" | "fleet" => (&["admin"], 0),
        "cancel" | "hold" | "release" | "reorder" | "have-blob" | "submit-graph" => {
            (&["submitter", "admin"], 0)
        }
        "queue" => (&["client", "submitter", "admin"], 0),
        "health" | "queue-health" | "graph-status" => {
            (&["client", "worker", "submitter", "admin"], 0)
        }
        "worker-jobs" => (&["client", "worker", "admin"], 0),
        "status" | "get-log" | "get-blob" | "ping" | "releases" | "get-release" => {
            (&["client", "submitter", "worker", "admin"], 0)
        }
        _ => return None,
    })
}

/// Holders and waiters, counted together under one lock so the total
/// threads a class can park is bounded, not just its holders.
#[derive(Default)]
struct Counts {
    held: usize,
    waiting: usize,
}
type Sem = Arc<(Mutex<Counts>, Condvar)>;
/// A pool slot, returned on drop — a panicking connection leaks none.
struct Permit(Option<Sem>);
impl Drop for Permit {
    fn drop(&mut self) {
        if let Some(sem) = &self.0 {
            sem.0.lock().unwrap_or_else(|e| e.into_inner()).held -= 1;
            sem.1.notify_one();
        }
    }
}
/// The largest blob in one answer on the web address.
const WEB_BLOB_MAX: u64 = 64 << 20;

fn try_acquire(sem: &Sem, max: usize) -> Option<Permit> {
    let mut n = sem.0.lock().unwrap_or_else(|e| e.into_inner());
    if n.held >= max {
        drop(n);
        count_refusal("no place for another connection of its kind");
        return None;
    }
    n.held += 1;
    Some(Permit(Some(sem.clone())))
}

/// Requests the server was too busy to answer, for its log. Clients see such
/// a refusal only as a failed request.
#[derive(Default)]
struct Refusals {
    unwritten: u64,
    written: Option<Instant>,
}
impl Refusals {
    /// The line to write, at most one a minute however many requests are refused.
    fn count(&mut self, why: &str, now: Instant) -> Option<String> {
        self.unwritten += 1;
        if self
            .written
            .is_some_and(|w| now.duration_since(w) < Duration::from_secs(60))
        {
            return None;
        }
        self.written = Some(now);
        let n = std::mem::take(&mut self.unwritten);
        Some(format!(
            "farmd serve: too busy for {n} request(s) since the last such line; the latest: {why}"
        ))
    }
}
fn count_refusal(why: &str) {
    static REFUSALS: Mutex<Refusals> = Mutex::new(Refusals {
        unwritten: 0,
        written: None,
    });
    let line = REFUSALS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .count(why, Instant::now());
    if let Some(line) = line {
        eprintln!("{line}");
    }
}
/// Writes to the log which request kept all others waiting for over a second.
struct LockHeld(String, Instant);
impl Drop for LockHeld {
    fn drop(&mut self) {
        let held = self.1.elapsed();
        if held > Duration::from_secs(1) {
            eprintln!(
                "farmd serve: one {} request kept the farm waiting for {} ms",
                self.0,
                held.as_millis()
            );
        }
    }
}
fn busy(why: String) -> String {
    count_refusal(&why);
    why
}
/// At most `max` holders and `total` holders plus waiters; past the
/// total the connection is shed with `busy` at once, never parked.
fn acquire_until(sem: &Sem, max: usize, total: usize, deadline: Instant) -> Result<Permit, String> {
    let mut n = sem.0.lock().unwrap_or_else(|e| e.into_inner());
    if n.held < max && n.waiting == 0 {
        n.held += 1;
        return Ok(Permit(Some(sem.clone())));
    }
    if n.held + n.waiting >= total {
        return Err(busy(format!(
            "busy: connection pool full ({total} holders and waiters)"
        )));
    }
    n.waiting += 1;
    loop {
        if n.held < max {
            n.waiting -= 1;
            n.held += 1;
            // Another slot may also be free for the next waiter.
            sem.1.notify_one();
            return Ok(Permit(Some(sem.clone())));
        }
        let Some(left) = deadline
            .checked_duration_since(Instant::now())
            .filter(|d| !d.is_zero())
        else {
            n.waiting -= 1;
            return Err(busy(
                "busy: connection pool not free within its deadline".into(),
            ));
        };
        n = sem
            .1
            .wait_timeout(n, left)
            .unwrap_or_else(|e| e.into_inner())
            .0;
    }
}

/// Connection pools. Pre-auth connections (128, short deadline, shed
/// past that rather than queued in the backlog) never consume the
/// authenticated pools, each bounded in holders plus waiters (excess
/// shed with `busy`): 32+32 lease verbs (renew/report, worker tokens
/// only), 32+32 other small verbs, 2+6 bulk — downloads included.
/// A persistent local flooder can still fill the pre-auth pool; bounded
/// concurrency names that denial, it does not abolish it.
struct Pools {
    bulk: Sem,
    small: Sem,
    lease: Sem,
}

fn connection(
    cfg: &ServerConfig,
    key: &ed25519_dalek::SigningKey,
    pools: &Pools,
    stream: WireStream,
    preauth: Permit,
) {
    // Proof and header get a lease-sized slice, not the transfer bound.
    let preauth_ms = cfg
        .connection_deadline_ms
        .min((cfg.lease_ms / 3).clamp(1000, 5000));
    let mut r = BufReader::new(DeadlineStream {
        stream,
        deadline: Instant::now() + Duration::from_millis(preauth_ms),
    });
    let mut preauth = Some(preauth);
    let mut permit: Option<Permit> = None;
    let mut response_ms = cfg.connection_deadline_ms;
    let started = Instant::now();
    let result = (|| -> Result<(Value, Vec<u8>), String> {
        // Prove the pinned identity before the client sends anything else.
        let c: Challenge = serde_json::from_str(read_header_line(&mut r)?.trim())
            .map_err(|e| format!("malformed-challenge: {e}"))?;
        let nonce = unhex::<32>(&c.challenge)
            .filter(|_| c.schema == WIRE)
            .ok_or("malformed-challenge: schema or nonce")?;
        use ed25519_dalek::Signer as _;
        let proof = serde_json::to_string(&ServerAuth {
            schema: WIRE.into(),
            signature: hex(&key.sign(&auth_message(&nonce)).to_bytes()),
        })
        .unwrap();
        r.get_mut()
            .write_all(format!("{proof}\n").as_bytes())
            .map_err(|e| format!("write server proof: {e}"))?;
        let h: RequestHeader = serde_json::from_str(read_header_line(&mut r)?.trim())
            .map_err(|e| format!("malformed-header: {e}"))?;
        if h.schema != WIRE {
            return Err(format!("bad-schema: {:?}, want {WIRE}", h.schema));
        }
        if h.token.as_deref().is_some_and(|t| t.len() > 512) {
            return Err("bad-token: token too long".into());
        }
        let (roles, blob_cap) =
            verb_caps(cfg, &h.verb).ok_or_else(|| format!("unknown-verb: {}", h.verb))?;
        // Authenticate, authorise, and cap before body or blob bytes.
        let who = authenticate_for(&cfg.state, &h.token, &h.verb)?;
        role(&who, &h.verb, roles)?;
        if h.body_len > REQUEST_BODY_CAP {
            return Err(format!(
                "body-too-large: {} over cap {REQUEST_BODY_CAP}",
                h.body_len
            ));
        }
        if h.blob_len > blob_cap {
            let name = if h.verb == "upload" {
                "artifact-cap"
            } else {
                "blob-too-large"
            };
            return Err(format!(
                "{name}: {} bytes over cap {blob_cap} for {}",
                h.blob_len, h.verb
            ));
        }
        // Authenticated: leave the pre-auth pool for a class pool, with
        // a bounded wait. Bulk is by bytes moved either way — a download
        // holds as much RAM as an upload — so get-blob/get-log take one
        // of the two bulk permits, held through the response write;
        // small verbs have their own reserved pool.
        drop(preauth.take());
        let bulk =
            h.blob_len > 1 << 20 || matches!(h.verb.as_str(), "get-blob" | "get-log" | "get-image");
        // Claim/renew/report get one lease-sized slice covering pool
        // wait, body, and transaction-lock wait together — well inside
        // the worker's own claim and lease deadlines (disk inside the
        // transaction itself stays unbounded), and holders
        // withholding tiny bodies free the lease pool in that slice,
        // not the bulk transfer bound. Other verbs keep per-phase
        // connection deadlines.
        let lease_verb = matches!(
            h.verb.as_str(),
            "claim" | "renew" | "report" | "report-usage"
        );
        let verb_deadline = lease_verb.then(|| {
            response_ms = preauth_ms;
            // Anchored at the connection too, so a dripped proof cannot
            // stack two full slices past the worker's 10s claim bound.
            (Instant::now() + Duration::from_millis(preauth_ms))
                .min(started + Duration::from_secs(8))
        });
        // A tray poll must never park behind bulk work: health pool
        // and transaction-lock waits shed within 500 ms, its body
        // likewise (the scan under the lock stays uncancellable).
        let phase_ms = if h.verb == "health" {
            response_ms = cfg.connection_deadline_ms.min(500);
            response_ms
        } else {
            cfg.connection_deadline_ms
        };
        let wait =
            verb_deadline.unwrap_or_else(|| Instant::now() + Duration::from_millis(phase_ms));
        permit = Some(if bulk {
            acquire_until(&pools.bulk, 2, 8, wait)?
        } else if matches!(h.verb.as_str(), "renew" | "report" | "report-usage") {
            acquire_until(&pools.lease, 32, 64, wait)?
        } else {
            acquire_until(&pools.small, 32, 64, wait)?
        });
        r.get_mut().deadline =
            verb_deadline.unwrap_or_else(|| Instant::now() + Duration::from_millis(phase_ms));
        let body: Value = serde_json::from_slice(&read_exact_chunked(&mut r, h.body_len)?)
            .map_err(|e| format!("malformed-body: {e}"))?;
        let bytes = read_blob_cap(&mut r, h.blob_len, &h.blob_sha256, blob_cap)?;
        // Stage a submit/upload blob to disk here, outside the lock.
        let blob = if matches!(h.verb.as_str(), "submit" | "upload") && !bytes.is_empty() {
            stage_blob(&cfg.state, bytes, h.blob_sha256.clone().unwrap_or_default())?
        } else {
            Incoming::Bytes(bytes)
        };
        let req = Request {
            schema: h.schema,
            verb: h.verb,
            token: h.token,
            body,
            blob_len: h.blob_len,
            blob_sha256: h.blob_sha256,
        };
        let lock_wait = match verb_deadline {
            Some(d) => d
                .checked_duration_since(Instant::now())
                .filter(|d| !d.is_zero())
                .ok_or_else(|| {
                    busy("busy: lease-verb deadline spent before the transaction".into())
                })?,
            None => Duration::from_millis(phase_ms),
        };
        let (body, out) = handle(cfg, req, blob, lock_wait)?;
        Ok((body, out.materialize()?))
    })();
    let (ok, error, body, blob) = match result {
        Ok((b, blob)) => (true, None, b, blob),
        Err(e) => (false, Some(truncate_str(&e, 4096)), json!({}), vec![]),
    };
    let body = serde_json::to_vec(&body).unwrap_or_default();
    let resp = ResponseHeader {
        schema: WIRE.into(),
        ok,
        error,
        body_len: body.len() as u64,
        blob_len: blob.len() as u64,
        blob_sha256: (!blob.is_empty()).then(|| sha256_hex(&blob)),
    };
    let mut conn = r.into_inner();
    conn.deadline = Instant::now() + Duration::from_millis(response_ms);
    let _ = conn.write_all(serde_json::to_string(&resp).unwrap().as_bytes());
    let _ = conn.write_all(b"\n");
    let _ = conn.write_all(&body);
    let _ = conn.write_all(&blob);
    drop(blob);
    drop(permit);
    // Half-close and drain an early refusal's unread bytes, so the
    // response is not lost to a reset — under one short overall
    // deadline, so a drip per inactivity window holds nothing.
    let _ = conn.stream.shutdown(std::net::Shutdown::Write);
    conn.deadline = Instant::now() + Duration::from_millis(cfg.connection_deadline_ms.min(250));
    let mut sink = [0u8; 8192];
    let mut drained = 0;
    while drained < 1 << 20 {
        match std::io::Read::read(&mut conn, &mut sink) {
            Ok(0) | Err(_) => break,
            Ok(n) => drained += n,
        }
    }
}

/// Claim a Unix socket path like `EADDRINUSE`: the state lock covers
/// one state directory, not this path, so hold a lock beside the
/// socket for the server's life, and probe any socket already there —
/// only a refused connect proves it stale enough to unlink. A live or
/// wedged server (connect succeeds, or its backlog never drains)
/// refuses instead of being silently stolen.
fn claim_unix_path(path: &Path) -> Result<std::fs::File, String> {
    use std::os::unix::fs::OpenOptionsExt;
    check_unix_socket(path, false)?;
    let mut lock_name = path.as_os_str().to_os_string();
    lock_name.push(".lock");
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&lock_name)
        .map_err(|e| format!("unix-socket-lock: {}: {e}", path.display()))?;
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Err(format!(
            "unix-socket-in-use: another farmd holds {}",
            path.display()
        ));
    }
    check_unix_socket(path, false)?;
    if path.exists() {
        match unix_connect(path, Duration::from_millis(500)) {
            Ok(_) => {
                return Err(format!(
                    "unix-socket-in-use: a live server answers {}",
                    path.display()
                ))
            }
            Err(e) if e.raw_os_error() == Some(libc::ECONNREFUSED) => {
                std::fs::remove_file(path)
                    .map_err(|e| format!("stale socket {}: {e}", path.display()))?;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                return Err(format!(
                    "unix-socket-in-use: {} not proven stale ({e})",
                    path.display()
                ))
            }
        }
    }
    Ok(lock)
}

/// Claim a Unix socket path for `--http-listen unix:<path>` (MED-5):
/// verifies the parent directory is owned by this user, is not a symlink,
/// and has no world permissions (`mode & 0o007 == 0`; allows `0700` or
/// `0750` for reverse-proxy group access), refuses regular files, symlinks,
/// and live sockets, and holds an exclusive `O_NOFOLLOW` lock file.
fn claim_http_unix_path(path: &Path) -> Result<std::fs::File, String> {
    use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt};
    let parent = path
        .parent()
        .ok_or("bad-http-listen: unix socket has no parent")?;
    let uid = unsafe { libc::geteuid() };
    let pm = std::fs::symlink_metadata(parent)
        .map_err(|e| format!("http-unix-socket-parent: {}: {e}", parent.display()))?;
    if !pm.is_dir()
        || pm.file_type().is_symlink()
        || pm.uid() != uid
        || pm.permissions().mode() & 0o007 != 0
    {
        return Err(format!(
            "http-unix-socket-parent: {} must be an own non-symlink directory with no world permissions (uid {} mode {:03o})",
            parent.display(),
            pm.uid(),
            pm.permissions().mode() & 0o777
        ));
    }
    let check_target = || -> Result<(), String> {
        match std::fs::symlink_metadata(path) {
            Ok(m) if m.file_type().is_socket() && !m.file_type().is_symlink() && m.uid() == uid => {
                Ok(())
            }
            Ok(_) => Err(format!(
                "http-unix-socket-path: {} exists and is not an own socket",
                path.display()
            )),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(format!("http-unix-socket-path: {}: {e}", path.display())),
        }
    };
    check_target()?;
    let mut lock_name = path.as_os_str().to_os_string();
    lock_name.push(".lock");
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&lock_name)
        .map_err(|e| format!("http-unix-socket-lock: {}: {e}", path.display()))?;
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Err(format!(
            "http-unix-socket-in-use: another farmd holds {}",
            path.display()
        ));
    }
    check_target()?;
    if std::fs::symlink_metadata(path).is_ok() {
        match unix_connect(path, Duration::from_millis(500)) {
            Ok(_) => {
                return Err(format!(
                    "http-unix-socket-in-use: a live server answers {}",
                    path.display()
                ))
            }
            Err(e) if e.raw_os_error() == Some(libc::ECONNREFUSED) => {
                std::fs::remove_file(path)
                    .map_err(|e| format!("stale http socket {}: {e}", path.display()))?;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                return Err(format!(
                    "http-unix-socket-in-use: {} not proven stale ({e})",
                    path.display()
                ))
            }
        }
    }
    Ok(lock)
}

/// Refuse a corrupt live record by name, hold the one-server lock, then serve
/// a loopback listener forever. Prints one JSON line naming the address.
pub fn serve(mut cfg: ServerConfig, listen: &str) -> Result<(), String> {
    cfg.validate()?;
    let unix = listen.strip_prefix("unix:").map(PathBuf::from);
    let addr: Option<SocketAddr> = match &unix {
        Some(path) if path.is_absolute() => None,
        Some(path) => {
            return Err(format!(
                "bad-listen: unix:{} must be absolute",
                path.display()
            ))
        }
        None => {
            let a: SocketAddr = listen
                .parse()
                .map_err(|e| format!("bad-listen: {listen}: {e}"))?;
            if !a.ip().is_loopback() {
                return Err(format!(
                    "non-loopback-listen: {listen} refused; loopback or unix: only, no TLS"
                ));
            }
            Some(a)
        }
    };
    dirs(&cfg.state)?;
    let _ = jobs(&cfg.state)?;
    let _ = worker_records(&cfg.state)?;
    let _ = token_records(&cfg.state)?;
    let key = Arc::new(signing_key(&cfg.state)?);
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(cfg.state.join("lock"))
        .map_err(|e| e.to_string())?;
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Err(format!(
            "state-locked: another farmd serves {}",
            cfg.state.display()
        ));
    }
    // Unix: own 0700 parent, the path itself locked and probed (see
    // `claim_unix_path`), a regular file refused. SSH stream-local
    // forwarding then exposes no loopback port another local user
    // could squat or relay.
    enum Listener {
        Tcp(TcpListener),
        Unix(std::os::unix::net::UnixListener),
    }
    let (listener, shown, _socket_lock) = match (&unix, addr) {
        (Some(path), _) => {
            let socket_lock = claim_unix_path(path)?;
            let l = std::os::unix::net::UnixListener::bind(path)
                .map_err(|e| format!("bind unix:{}: {e}", path.display()))?;
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
            (
                Listener::Unix(l),
                format!("unix:{}", path.display()),
                Some(socket_lock),
            )
        }
        (None, Some(a)) => {
            let l = TcpListener::bind(a).map_err(|e| format!("bind {a}: {e}"))?;
            let shown = l.local_addr().unwrap().to_string();
            (Listener::Tcp(l), shown, None)
        }
        _ => unreachable!(),
    };
    enum HttpListener {
        Tcp(TcpListener),
        Unix(std::os::unix::net::UnixListener),
    }
    let (http_listener, _http_socket_lock) = match &cfg.http_listen {
        Some(h) => {
            if let Some(upath) = h.strip_prefix("unix:") {
                let path = PathBuf::from(upath);
                if !path.is_absolute() {
                    return Err(format!("bad-http-listen: unix:{upath} must be absolute"));
                }
                let http_lock = claim_http_unix_path(&path)?;
                let l = std::os::unix::net::UnixListener::bind(&path)
                    .map_err(|e| format!("bind http unix:{}: {e}", path.display()))?;
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o660))
                    .map_err(|e| format!("chmod http unix:{}: {e}", path.display()))?;
                (
                    Some((HttpListener::Unix(l), format!("unix:{}", path.display()))),
                    Some(http_lock),
                )
            } else {
                let a: SocketAddr = h
                    .parse()
                    .map_err(|e| format!("bad-http-listen: {h}: {e}"))?;
                if !a.ip().is_loopback() {
                    return Err(format!(
                        "non-loopback-http-listen: {h} refused; bind loopback or unix: behind a TLS proxy"
                    ));
                }
                let l = TcpListener::bind(a).map_err(|e| format!("bind http {a}: {e}"))?;
                let shown_http = l.local_addr().unwrap().to_string();
                (Some((HttpListener::Tcp(l), shown_http)), None)
            }
        }
        None => (None, None),
    };
    cfg.started = Instant::now();
    cfg.started_ms = now_ms();
    let mut startup = json!({
        "listening": shown,
        "state": cfg.state.display().to_string(),
        "server_key": hex(key.verifying_key().as_bytes()),
    });
    if let Some((_, ref hs)) = http_listener {
        startup["http_listening"] = Value::String(hs.clone());
    }
    println!("{startup}");
    std::io::stdout().flush().ok();
    // Crash-left staging is no live connection's once the server lock
    // is ours.
    if let Ok(entries) = std::fs::read_dir(cfg.state.join("staging")) {
        for e in entries.flatten() {
            let _ = std::fs::remove_file(e.path());
        }
    }
    // Bounded pools outside the transaction lock (see Pools): excess
    // pre-auth connections are shed at once, not queued in the backlog
    // where they would hold legitimate clients behind them.
    let cfg = Arc::new(cfg);
    // An HTCondor gateway keeps no job or worker records here to sample.
    if cfg.htcondor_backend.is_none() {
        let cfg = cfg.clone();
        std::thread::Builder::new()
            .name("load-history".into())
            .spawn(move || record_load_forever(&cfg))
            .map_err(|e| format!("start load history: {e}"))?;
    }
    let sem = || Arc::new((Mutex::new(Counts::default()), Condvar::new()));
    let preauth: Sem = sem();
    let http_preauth: Sem = sem();
    let pools = Arc::new(Pools {
        bulk: sem(),
        small: sem(),
        lease: sem(),
    });
    if let Some((http_l, _)) = http_listener {
        // Isolate HTTP connection slots from raw wire `preauth` so internet
        // traffic can never starve internal/SSH-tunnelled workers (HIGH-1).
        let (hcfg, hkey, hpreauth, hpools) =
            (cfg.clone(), key.clone(), http_preauth, pools.clone());
        std::thread::spawn(move || match http_l {
            HttpListener::Tcp(l) => serve_http_api_tcp(l, hcfg, hkey, hpreauth, hpools),
            HttpListener::Unix(l) => serve_http_api_unix(l, hcfg, hkey, hpreauth, hpools),
        });
    }
    loop {
        let stream = match &listener {
            Listener::Tcp(l) => l.accept().map(|(s, _)| WireStream::Tcp(s)),
            Listener::Unix(l) => l.accept().map(|(s, _)| WireStream::Unix(s)),
        };
        let Ok(stream) = stream else { continue };
        let Some(permit) = try_acquire(&preauth, 128) else {
            continue; // shed: dropping the socket is the refusal
        };
        let (cfg, key, pools) = (cfg.clone(), key.clone(), pools.clone());
        // Fallible: thread exhaustion sheds one socket (its permit drops
        // with it), never the accept loop.
        if let Err(e) = std::thread::Builder::new()
            .spawn(move || connection(&cfg, &key, &pools, stream, permit))
        {
            eprintln!("farmd serve: shedding connection, cannot spawn thread: {e}");
        }
    }
}

const MAX_RATE_BUCKETS: usize = 4096;

/// Bounded per-client-IP sliding-window rate limiter (HIGH-1): prevents one
/// unauthenticated IP from locking out legitimate clients globally.
struct RateWindow<T = ()> {
    buckets: Mutex<BTreeMap<String, VecDeque<Hit<T>>>>,
    max_per_min: usize,
}

struct Hit<T> {
    at: Instant,
    tag: T,
}

impl<T> RateWindow<T> {
    fn new(max_per_min: usize) -> Self {
        Self {
            buckets: Mutex::new(BTreeMap::new()),
            max_per_min,
        }
    }
    fn reserve(&self, ip: &str, tag: T) -> Option<Instant> {
        let mut g = self.buckets.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        let cutoff = now.checked_sub(Duration::from_secs(60)).unwrap_or(now);
        if g.len() >= MAX_RATE_BUCKETS && !g.contains_key(ip) {
            g.retain(|_, hits| {
                hits.retain(|hit| hit.at >= cutoff);
                !hits.is_empty()
            });
            if g.len() >= MAX_RATE_BUCKETS {
                if let Some(first_key) = g.keys().next().cloned() {
                    g.remove(&first_key);
                }
            }
        }
        let hits = g.entry(ip.to_string()).or_default();
        while hits.front().is_some_and(|hit| hit.at < cutoff) {
            hits.pop_front();
        }
        if hits.len() >= self.max_per_min {
            return None;
        }
        hits.push_back(Hit { at: now, tag });
        Some(now)
    }
}

impl RateWindow {
    fn allow(&self, key: &str) -> bool {
        self.reserve(key, ()).is_some()
    }
}

// One worker can have 256 slots. At the default cadence each can send
// 12 renewals and 12 log batches per minute. Allow 12 polls, 20 image
// pieces and eight setup/completion requests per new claim as well.
const WORKER_CHALLENGES_PER_MINUTE: usize = 256 * (12 + 12) + 12 + 20 + 8 * 12;

struct HttpLimits {
    challenge: RateWindow<Option<[u8; 32]>>,
    workers: RateWindow,
    submitters: RateWindow,
    redeem: RateWindow,
    auth_fail: RateWindow,
    large: Sem,
}

/// A waiting `farmd submit` client asks about twice a second at most, and a
/// team has several of them.
const SUBMITTER_CHALLENGES_PER_MINUTE: usize = 600;

fn new_http_limits() -> Arc<HttpLimits> {
    Arc::new(HttpLimits {
        challenge: RateWindow::new(60),
        workers: RateWindow::new(WORKER_CHALLENGES_PER_MINUTE),
        submitters: RateWindow::new(SUBMITTER_CHALLENGES_PER_MINUTE),
        large: Sem::default(),
        redeem: RateWindow::new(15),
        auth_fail: RateWindow::new(30),
    })
}

impl HttpLimits {
    // Reserve before reading the body. Only valid challenges can be
    // matched later. An old client never sends the optional echo.
    fn issued(&self, ip: &str, at: Instant, nonce: [u8; 32]) {
        let mut buckets = self
            .challenge
            .buckets
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(hit) = buckets.get_mut(ip).and_then(|hits| {
            hits.iter_mut()
                .find(|hit| hit.at == at && hit.tag.is_none())
        }) {
            hit.tag = Some(nonce);
        }
    }

    // A nonce grants no access. Only after bearer authentication may
    // we move ONE matching request from the shared address budget to
    // the identity's own budget. Guesses, replays and other IPs earn nothing.
    fn account(&self, own: &RateWindow, ip: &str, id: &str, nonce: [u8; 32]) {
        let mut buckets = self
            .challenge
            .buckets
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let Some(hits) = buckets.get_mut(ip) else {
            return;
        };
        if let Some(index) = hits.iter().position(|hit| hit.tag == Some(nonce)) {
            if own.allow(id) {
                hits.remove(index);
            }
        }
    }
}

struct HttpContext {
    cfg: Arc<ServerConfig>,
    key: ed25519_dalek::SigningKey,
    limits: Arc<HttpLimits>,
    pools: Arc<Pools>,
}

const MAX_WIRE_BODY: usize = 4 << 20;
/// A submitter's first bundle carries a whole history, not a difference.
const MAX_SUBMIT_BODY: usize = 32 << 20;
/// Worker uploads use the smaller of the server artifact cap and this limit.
const MAX_HTTPS_ARTIFACT: u64 = 64 << 20;
const MAX_HTTPS_UPLOAD_WORKERS_FILE: u64 = 64 << 10;

fn https_upload_worker(state: &Path, who: &TokenRecord) -> bool {
    // Approval is a separate operator decision and follows the credential,
    // so reissuing a worker token does not inherit its former upload access.
    let Ok(file) = std::fs::File::open(state.join("https-upload-workers.json")) else {
        return false;
    };
    let mut raw = Vec::new();
    if file
        .take(MAX_HTTPS_UPLOAD_WORKERS_FILE + 1)
        .read_to_end(&mut raw)
        .is_err()
        || raw.len() as u64 > MAX_HTTPS_UPLOAD_WORKERS_FILE
    {
        return false;
    }
    let Ok(workers) = serde_json::from_slice::<HashMap<String, String>>(&raw) else {
        return false;
    };
    workers
        .get(&who.id)
        .is_some_and(|hash| ct_eq(hash, &who.sha256))
}

/// Bodies over the ordinary size held in memory at the same time.
const MAX_LARGE_BODIES: usize = 2;

fn serve_http_api_tcp(
    listener: TcpListener,
    cfg: Arc<ServerConfig>,
    key: Arc<ed25519_dalek::SigningKey>,
    preauth: Sem,
    pools: Arc<Pools>,
) {
    let ctx = Arc::new(HttpContext {
        cfg,
        key: (*key).clone(),
        limits: new_http_limits(),
        pools,
    });
    loop {
        let Ok((stream, peer)) = listener.accept() else {
            continue;
        };
        let Some(permit) = try_acquire(&preauth, 128) else {
            continue;
        };
        let peer_ip = peer.ip().to_string();
        let ctx = ctx.clone();
        let _ = std::thread::Builder::new().spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(10);
            let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
            let _ = stream.set_write_timeout(Some(Duration::from_secs(15)));
            handle_http_conn(&ctx, &peer_ip, deadline, stream, permit);
        });
    }
}

fn serve_http_api_unix(
    listener: std::os::unix::net::UnixListener,
    cfg: Arc<ServerConfig>,
    key: Arc<ed25519_dalek::SigningKey>,
    preauth: Sem,
    pools: Arc<Pools>,
) {
    let ctx = Arc::new(HttpContext {
        cfg,
        key: (*key).clone(),
        limits: new_http_limits(),
        pools,
    });
    loop {
        let Ok((stream, _)) = listener.accept() else {
            continue;
        };
        let Some(permit) = try_acquire(&preauth, 128) else {
            continue;
        };
        let ctx = ctx.clone();
        let _ = std::thread::Builder::new().spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(10);
            let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
            let _ = stream.set_write_timeout(Some(Duration::from_secs(15)));
            handle_http_conn(&ctx, "unix", deadline, stream, permit);
        });
    }
}

fn write_http_json<S: Write>(stream: &mut S, status: u16, body: &Value) {
    let bytes = serde_json::to_vec(body).unwrap();
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        408 => "Request Timeout",
        413 => "Payload Too Large",
        429 => "Too Many Requests",
        503 => "Service Unavailable",
        _ => "Error",
    };
    let head = format!(
        "HTTP/1.1 {status} {reason}\r\n\
         Content-Type: application/json; charset=utf-8\r\n\
         Cache-Control: no-store\r\n\
         Content-Length: {}\r\n\
         Connection: close\r\n\r\n",
        bytes.len()
    );
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(&bytes);
    let _ = stream.flush();
}

fn handle_http_conn<S: Read + Write>(
    ctx: &HttpContext,
    peer_ip: &str,
    read_deadline: Instant,
    mut stream: S,
    _permit: Permit,
) {
    let cfg = ctx.cfg.as_ref();
    let key = &ctx.key;
    let limits = ctx.limits.as_ref();
    let pools = ctx.pools.as_ref();
    use base64::Engine as _;
    use ed25519_dalek::Signer as _;
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let mut head_end = None;
    while head_end.is_none() {
        if Instant::now() >= read_deadline {
            write_http_json(
                &mut stream,
                408,
                &json!({"ok": false, "error": "request-timeout"}),
            );
            return;
        }
        let Ok(n) = stream.read(&mut chunk) else {
            return;
        };
        if n == 0 {
            return;
        }
        buf.extend_from_slice(&chunk[..n]);
        if buf.len() > 16 * 1024 {
            write_http_json(
                &mut stream,
                413,
                &json!({"ok": false, "error": "header-too-large"}),
            );
            return;
        }
        head_end = buf.windows(4).position(|w| w == b"\r\n\r\n");
    }
    let split = head_end.unwrap();
    let Ok(head_str) = std::str::from_utf8(&buf[..split]) else {
        write_http_json(
            &mut stream,
            400,
            &json!({"ok": false, "error": "bad-request"}),
        );
        return;
    };
    let mut lines = head_str.split("\r\n");
    let first = lines.next().unwrap_or("");
    let mut parts = first.split_whitespace();
    let method = parts.next().unwrap_or("");
    let path = parts.next().unwrap_or("").split('?').next().unwrap_or("");
    let mut content_len = 0usize;
    let mut seen_content_len = false;
    let mut seen_auth = false;
    let mut challenge_echo = None;
    let mut bearer_token = String::new();
    let mut forwarded_ip: Option<String> = None;
    let mut cf_ip: Option<String> = None;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            let kl = k.trim();
            let vl = v.trim();
            if kl.eq_ignore_ascii_case("transfer-encoding") {
                write_http_json(
                    &mut stream,
                    400,
                    &json!({"ok": false, "error": "bad-request: transfer-encoding unsupported"}),
                );
                return;
            } else if kl.eq_ignore_ascii_case("content-length") {
                if seen_content_len {
                    write_http_json(
                        &mut stream,
                        400,
                        &json!({"ok": false, "error": "bad-request: duplicate content-length"}),
                    );
                    return;
                }
                seen_content_len = true;
                match vl.parse::<usize>() {
                    Ok(n) => content_len = n,
                    Err(_) => {
                        write_http_json(
                            &mut stream,
                            400,
                            &json!({"ok": false, "error": "bad-request: malformed content-length"}),
                        );
                        return;
                    }
                }
            } else if kl.eq_ignore_ascii_case("authorization") {
                if seen_auth {
                    write_http_json(
                        &mut stream,
                        400,
                        &json!({"ok": false, "error": "bad-request: duplicate authorization"}),
                    );
                    return;
                }
                seen_auth = true;
                if let Some(tok) = vl.strip_prefix("Bearer ") {
                    bearer_token = tok.trim().to_string();
                }
            } else if kl.eq_ignore_ascii_case("x-farm-challenge") {
                challenge_echo = unhex::<32>(vl);
            } else if kl.eq_ignore_ascii_case("cf-connecting-ip")
                && !vl.is_empty()
                && vl.len() <= 64
            {
                cf_ip = Some(vl.to_string());
            } else if kl.eq_ignore_ascii_case("x-forwarded-for") && forwarded_ip.is_none() {
                if let Some(first_hop) = vl
                    .split(',')
                    .next()
                    .map(str::trim)
                    .filter(|s| !s.is_empty() && s.len() <= 64)
                {
                    forwarded_ip = Some(first_hop.to_string());
                }
            }
        }
    }
    let client_ip = cf_ip
        .or(forwarded_ip)
        .unwrap_or_else(|| peer_ip.to_string());
    let route = path.strip_prefix("/farm-api/v1").unwrap_or(path);

    // Pre-body gates (HIGH-1): authenticate header token, apply per-IP rate
    // limits, and enforce per-route body size caps BEFORE reading or parsing
    // any request body bytes.
    let mut reservation = None;
    let mut large_worker_upload = false;
    let (preauth_who, max_body_len) = match (method, route) {
        ("POST", "/challenge") => {
            reservation = limits.challenge.reserve(&client_ip, None);
            if reservation.is_none() {
                write_http_json(
                    &mut stream,
                    429,
                    &json!({"ok": false, "error": "rate-limited"}),
                );
                return;
            }
            (None, 16 * 1024usize)
        }
        ("POST", "/redeem") => {
            if !limits.redeem.allow(&client_ip) {
                write_http_json(
                    &mut stream,
                    429,
                    &json!({"ok": false, "error": "rate-limited"}),
                );
                return;
            }
            (None, 16 * 1024usize)
        }
        ("POST", "/wire") => {
            let tok = (!bearer_token.is_empty()).then(|| bearer_token.clone());
            // Here only for the size of the body; `handle` decides by verb.
            let (who, waits) = match identify(&cfg.state, &tok) {
                Ok(found) => found,
                Err(e) => {
                    let status = if limits.auth_fail.allow(&client_ip) {
                        401
                    } else {
                        429
                    };
                    write_http_json(&mut stream, status, &json!({"ok": false, "error": e}));
                    return;
                }
            };
            let max = if waits {
                16 * 1024
            } else if who.role == "submitter" {
                MAX_SUBMIT_BODY
            } else if content_len > MAX_WIRE_BODY
                && who.role == "worker"
                && https_upload_worker(&cfg.state, &who)
            {
                large_worker_upload = true;
                let artifact = cfg.artifact_cap.min(MAX_HTTPS_ARTIFACT) as usize;
                artifact.div_ceil(3) * 4 + REQUEST_BODY_CAP as usize
            } else {
                MAX_WIRE_BODY
            };
            (Some(who), max)
        }
        ("GET", "/releases") => {
            let tok = (!bearer_token.is_empty()).then(|| bearer_token.clone());
            let who = match authenticate(&cfg.state, &tok) {
                Ok(w) => w,
                Err(_) => {
                    let status = if limits.auth_fail.allow(&client_ip) {
                        401
                    } else {
                        429
                    };
                    write_http_json(
                        &mut stream,
                        status,
                        &json!({"ok": false, "error": "unauthorized"}),
                    );
                    return;
                }
            };
            (Some(who), 0usize)
        }
        ("GET", p) if p.starts_with("/releases/") || p.starts_with("/images/") => {
            let tok = (!bearer_token.is_empty()).then(|| bearer_token.clone());
            let who = match authenticate(&cfg.state, &tok) {
                Ok(w) => w,
                Err(_) => {
                    let status = if limits.auth_fail.allow(&client_ip) {
                        401
                    } else {
                        429
                    };
                    write_http_json(
                        &mut stream,
                        status,
                        &json!({"ok": false, "error": "unauthorized"}),
                    );
                    return;
                }
            };
            (Some(who), 0usize)
        }
        _ => {
            write_http_json(
                &mut stream,
                404,
                &json!({"ok": false, "error": "not-found"}),
            );
            return;
        }
    };
    if content_len > max_body_len {
        write_http_json(
            &mut stream,
            413,
            &json!({"ok": false, "error": "body-too-large"}),
        );
        return;
    }
    // Held until the request ends, so that a few big uploads can't fill
    // a small server's memory.
    let _large = if content_len > MAX_WIRE_BODY {
        let Some(permit) = try_acquire(&limits.large, MAX_LARGE_BODIES) else {
            write_http_json(
                &mut stream,
                503,
                &json!({"ok": false, "error": "busy: other large uploads are running; try again"}),
            );
            return;
        };
        Some(permit)
    } else {
        None
    };
    let read_deadline = if large_worker_upload {
        read_deadline + Duration::from_secs(50)
    } else {
        read_deadline
    };
    let mut body = buf[split + 4..].to_vec();
    while body.len() < content_len {
        if Instant::now() >= read_deadline {
            write_http_json(
                &mut stream,
                408,
                &json!({"ok": false, "error": "request-timeout"}),
            );
            return;
        }
        let need = (content_len - body.len()).min(chunk.len());
        let Ok(n) = stream.read(&mut chunk[..need]) else {
            return;
        };
        if n == 0 {
            return;
        }
        body.extend_from_slice(&chunk[..n]);
    }
    body.truncate(content_len);

    if let (Some(who), Some(nonce)) = (&preauth_who, challenge_echo) {
        match who.role.as_str() {
            "worker" => limits.account(&limits.workers, &client_ip, &who.id, nonce),
            "submitter" => limits.account(&limits.submitters, &client_ip, &who.id, nonce),
            _ => {}
        }
    }

    match (method, route) {
        ("POST", "/challenge") => {
            let Ok(v) = serde_json::from_slice::<Value>(&body) else {
                write_http_json(&mut stream, 400, &json!({"ok": false, "error": "bad-json"}));
                return;
            };
            let Some(ch) = v["challenge"].as_str().filter(|c| sha256_id(c)) else {
                write_http_json(
                    &mut stream,
                    400,
                    &json!({"ok": false, "error": "bad-challenge"}),
                );
                return;
            };
            if let (Some(at), Some(nonce)) = (reservation, unhex::<32>(ch)) {
                limits.issued(&client_ip, at, nonce);
            }
            let domain_msg = format!("farmd/https-challenge/v1\n{ch}");
            let domain_sig = key.sign(domain_msg.as_bytes());
            let sig = key.sign(ch.as_bytes());
            write_http_json(
                &mut stream,
                200,
                &json!({
                    "schema": WIRE,
                    "challenge_domain": "farmd/https-challenge/v1",
                    "server_key": hex(key.verifying_key().as_bytes()),
                    "domain_signature": hex(&domain_sig.to_bytes()),
                    "signature": hex(&sig.to_bytes()),
                }),
            );
        }
        ("POST", "/redeem") => {
            let Ok(v) = serde_json::from_slice::<Value>(&body) else {
                write_http_json(&mut stream, 400, &json!({"ok": false, "error": "bad-json"}));
                return;
            };
            let pairing_tok = v["pairing_token"].as_str().unwrap_or("");
            match redeem_pairing(&cfg.state, pairing_tok) {
                Ok((tok, id, role)) => write_http_json(
                    &mut stream,
                    200,
                    &json!({"ok": true, "token": tok, "id": id, "role": role}),
                ),
                Err(e) => write_http_json(&mut stream, 401, &json!({"ok": false, "error": e})),
            }
        }
        ("POST", "/wire") => {
            let who = preauth_who.expect("preauth_who set for /wire");
            let Ok(v) = serde_json::from_slice::<Value>(&body) else {
                write_http_json(&mut stream, 400, &json!({"ok": false, "error": "bad-json"}));
                return;
            };
            let verb = v["verb"].as_str().unwrap_or("").to_string();
            if large_worker_upload && verb != "upload" {
                write_http_json(
                    &mut stream,
                    413,
                    &json!({"ok": false, "error": "body-too-large"}),
                );
                return;
            }
            let token_str = Some(bearer_token.clone());
            let Some((allowed_roles, blob_cap)) = verb_caps(cfg, &verb) else {
                write_http_json(
                    &mut stream,
                    400,
                    &json!({"ok": false, "error": format!("unknown-verb: {verb}")}),
                );
                return;
            };
            if let Err(e) = role(&who, &verb, allowed_roles) {
                write_http_json(&mut stream, 403, &json!({"ok": false, "error": e}));
                return;
            }
            let req_body = v.get("body").cloned().unwrap_or_else(|| json!({}));
            let blob_cap = if large_worker_upload {
                blob_cap.min(MAX_HTTPS_ARTIFACT)
            } else {
                blob_cap
            };
            let blob_bytes = match v.get("blob_b64").and_then(|b| b.as_str()) {
                Some(s) if !s.is_empty() => {
                    if blob_cap == 0
                        || (s.len() as u64) > blob_cap.saturating_mul(2).saturating_add(64)
                    {
                        write_http_json(
                            &mut stream,
                            413,
                            &json!({"ok": false, "error": "blob-too-large"}),
                        );
                        return;
                    }
                    match base64::engine::general_purpose::STANDARD.decode(s) {
                        Ok(b) if (b.len() as u64) <= blob_cap => b,
                        Ok(_) => {
                            write_http_json(
                                &mut stream,
                                413,
                                &json!({"ok": false, "error": "blob-too-large"}),
                            );
                            return;
                        }
                        Err(_) => {
                            write_http_json(
                                &mut stream,
                                400,
                                &json!({"ok": false, "error": "bad-blob-b64"}),
                            );
                            return;
                        }
                    }
                }
                _ => Vec::new(),
            };
            let blob_len = blob_bytes.len() as u64;
            let blob_sha256 = sha256_hex(&blob_bytes);
            let req = Request {
                schema: WIRE.into(),
                verb,
                token: token_str,
                body: req_body,
                blob_len,
                blob_sha256: Some(blob_sha256),
            };
            let lock_wait = if req.verb == "health" {
                Duration::from_secs(3)
            } else {
                Duration::from_secs(10)
            };
            match handle(cfg, req, Incoming::Bytes(blob_bytes), lock_wait) {
                Ok((resp_body, outgoing)) => {
                    let mut out_blob = Vec::new();
                    let cap = 8 * 1024 * 1024usize;
                    // A large answer is in memory twice, so few at once.
                    let mut _bulk_permit = None;
                    let len = match &outgoing {
                        Outgoing::Blob(f, _) => f.metadata().map_or(0, |m| m.len()),
                        _ => 0,
                    };
                    match outgoing {
                        Outgoing::Bytes(b) => out_blob = b,
                        Outgoing::Blob(mut f, _) if len > cap as u64 => {
                            if len > WEB_BLOB_MAX {
                                let error = format!(
                                    "blob-too-large: {len} bytes; the web address carries {WEB_BLOB_MAX}"
                                );
                                write_http_json(
                                    &mut stream,
                                    200,
                                    &json!({"ok": false, "error": error}),
                                );
                                return;
                            }
                            _bulk_permit = try_acquire(&pools.bulk, 4);
                            if _bulk_permit.is_none() {
                                write_http_json(
                                    &mut stream,
                                    503,
                                    &json!({"ok": false, "error": "busy: download pool full"}),
                                );
                                return;
                            }
                            let _ = std::io::Read::take(&mut f, len).read_to_end(&mut out_blob);
                        }
                        Outgoing::Blob(mut f, _) | Outgoing::Log(mut f, _) => {
                            let _ =
                                std::io::Read::take(&mut f, cap as u64).read_to_end(&mut out_blob);
                        }
                    }
                    let mut payload = json!({"ok": true, "body": resp_body});
                    if !out_blob.is_empty() {
                        payload["blob_b64"] = Value::String(
                            base64::engine::general_purpose::STANDARD.encode(&out_blob),
                        );
                    }
                    write_http_json(&mut stream, 200, &payload);
                }
                Err(e) => {
                    write_http_json(&mut stream, 200, &json!({"ok": false, "error": e}));
                }
            }
        }
        ("GET", "/releases") => {
            let who = preauth_who.as_ref().expect("preauth_who set for releases");
            let (manifest, _) = releases_for(cfg, &who.id);
            write_http_json(&mut stream, 200, &serde_json::to_value(&manifest).unwrap());
        }
        ("GET", p) if p.starts_with("/images/") => {
            let Some(_bulk_permit) = try_acquire(&pools.bulk, 4) else {
                write_http_json(
                    &mut stream,
                    503,
                    &json!({"ok": false, "error": "busy: image download pool full"}),
                );
                return;
            };
            // `/images/OFFSET/LENGTH/DIGEST`
            let parts: Vec<&str> = p.trim_start_matches("/images/").split('/').collect();
            let request = (|| {
                let who = preauth_who.as_ref().filter(|w| w.role == "worker")?;
                let [offset, len, digest] = parts[..] else {
                    return None;
                };
                Some((&who.id, digest, offset.parse().ok()?, len.parse().ok()?))
            })();
            let piece = request
                .ok_or_else(|| "bad-image-request".to_string())
                .and_then(|(worker, digest, offset, len)| {
                    image_store::open_piece(&cfg.state, worker, digest, offset, len)
                });
            match piece {
                Ok((file, len)) => {
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\n\
                         Content-Length: {len}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n"
                    );
                    if stream.write_all(head.as_bytes()).is_ok()
                        && std::io::copy(&mut std::io::Read::take(file, len), &mut stream).is_ok()
                    {
                        let _ = stream.flush();
                    }
                }
                Err(e) => write_http_json(&mut stream, 404, &json!({"ok": false, "error": e})),
            }
        }
        ("GET", p) if p.starts_with("/releases/") => {
            // Gate binary downloads behind the bulk semaphore and stream in
            // 64 KiB chunks instead of loading 64 MiB binaries into RAM (HIGH-3).
            let Some(_bulk_permit) = try_acquire(&pools.bulk, 4) else {
                write_http_json(
                    &mut stream,
                    503,
                    &json!({"ok": false, "error": "busy: release download pool full"}),
                );
                return;
            };
            let platform = p.trim_start_matches("/releases/");
            let who = preauth_who.as_ref().expect("preauth_who set for releases");
            let (manifest, paths) = releases_for(cfg, &who.id);
            let Some(entry) = manifest.releases.iter().find(|r| r.platform == platform) else {
                write_http_json(
                    &mut stream,
                    404,
                    &json!({"ok": false, "error": "no-release-for-platform"}),
                );
                return;
            };
            let Some(path) = paths.get(platform) else {
                write_http_json(
                    &mut stream,
                    404,
                    &json!({"ok": false, "error": "no-release-for-platform"}),
                );
                return;
            };
            let Ok(mut file) = std::fs::File::open(path) else {
                write_http_json(
                    &mut stream,
                    500,
                    &json!({"ok": false, "error": "release-read-failed"}),
                );
                return;
            };
            let Ok(meta) = file.metadata() else {
                write_http_json(
                    &mut stream,
                    500,
                    &json!({"ok": false, "error": "release-read-failed"}),
                );
                return;
            };
            let hdr = format!(
                "HTTP/1.1 200 OK\r\n\
                 Content-Type: application/octet-stream\r\n\
                 Content-Length: {}\r\n\
                 X-Content-Sha256: {}\r\n\
                 Cache-Control: no-store\r\n\
                 Connection: close\r\n\r\n",
                meta.len(),
                entry.sha256,
            );
            if stream.write_all(hdr.as_bytes()).is_err() {
                return;
            }
            let mut copy_buf = [0u8; 65_536];
            loop {
                let Ok(n) = file.read(&mut copy_buf) else {
                    return;
                };
                if n == 0 {
                    break;
                }
                if stream.write_all(&copy_buf[..n]).is_err() {
                    return;
                }
            }
            let _ = stream.flush();
        }
        _ => write_http_json(
            &mut stream,
            404,
            &json!({"ok": false, "error": "not-found"}),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_computer_that_registered_itself_gets_nothing_before_approval() {
        let state = std::env::temp_dir().join(format!("farmd-waiting-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&state);
        let ours = Some(mint(&state, "ours", "worker").unwrap());
        let direct = Some(mint_token(&state, "new-pc", "worker", true).unwrap());
        let (code, _) = mint_pairing_token(&state, "laptop", "client", 300, true).unwrap();
        let (paired, id, role) = redeem_pairing(&state, &code).unwrap();
        assert_eq!((id.as_str(), role.as_str()), ("laptop", "client"));
        let paired = Some(paired);

        assert_eq!(authenticate(&state, &ours).unwrap().id, "ours");
        assert_eq!(waiting_ids(&state).unwrap(), ["laptop", "new-pc"]);
        for tok in [&direct, &paired] {
            for verb in [
                "claim",
                "queue",
                "get-blob",
                "get-image",
                "releases",
                "submit",
                "status",
            ] {
                let err = authenticate_for(&state, tok, verb).unwrap_err();
                assert!(err.starts_with("waiting-for-approval:"), "{verb}: {err}");
            }
            authenticate_for(&state, tok, "ping").unwrap();
        }
        // Not a token of the farm in the eyes of anything that lists or trusts them.
        assert_eq!(token_list(&state).unwrap().len(), 1);

        token_approve(&state, "new-pc").unwrap();
        assert_eq!(authenticate(&state, &direct).unwrap().role, "worker");
        assert!(token_approve(&state, "new-pc").is_err());
        assert!(token_approve(&state, "../tokens/ours").is_err());

        // A known id that registers again keeps working until the new token is approved.
        let (code, _) = mint_pairing_token(&state, "ours", "worker", 300, true).unwrap();
        let again = Some(redeem_pairing(&state, &code).unwrap().0);
        authenticate(&state, &ours).unwrap();
        authenticate(&state, &again).unwrap_err();
        assert_eq!(again_ids(&state).unwrap(), ["ours"]);
        // Refusing it leaves the working computer alone.
        token_refuse(&state, "ours").unwrap();
        assert!(authenticate_for(&state, &again, "ping").is_err());
        authenticate(&state, &ours).unwrap();
        assert!(token_refuse(&state, "ours").is_err());
        assert!(token_refuse(&state, "../tokens/ours").is_err());
        let (code, _) = mint_pairing_token(&state, "ours", "worker", 300, true).unwrap();
        let again = Some(redeem_pairing(&state, &code).unwrap().0);
        token_approve(&state, "ours").unwrap();
        authenticate(&state, &again).unwrap();
        authenticate(&state, &ours).unwrap_err();

        token_revoke(&state, "laptop").unwrap();
        assert!(authenticate_for(&state, &paired, "ping").is_err());
        assert!(token_revoke(&state, "laptop").is_err());
        std::fs::remove_dir_all(&state).unwrap();
    }

    #[test]
    fn a_reserved_label_is_the_operators_to_give() {
        let state = std::env::temp_dir().join(format!("farmd-labels-{}", std::process::id()));
        std::fs::create_dir_all(&state).unwrap();
        let of = |id: &str| {
            let mut l = vec!["build".to_string(), "linux".to_string()];
            granted_labels(&state, id, &mut l);
            l.join(" ")
        };
        assert_eq!(of("anyone"), "build linux");
        let file = state.join("reserved-labels.json");
        std::fs::write(&file, r#"{"build": ["ours"]}"#).unwrap();
        assert_eq!(
            (of("ours"), of("anyone")),
            ("build linux".into(), "linux".into())
        );
        std::fs::write(&file, r#"{"build": "ours"}"#).unwrap();
        assert_eq!(of("ours"), "");
        std::fs::remove_dir_all(&state).unwrap();
    }

    #[test]
    fn an_assigned_label_goes_to_the_listed_computers_only() {
        let state = std::env::temp_dir().join(format!("farmd-assigned-{}", std::process::id()));
        std::fs::create_dir_all(&state).unwrap();
        let of = |id: &str, own: &[&str]| {
            let mut l: Vec<String> = own.iter().map(|s| s.to_string()).collect();
            let added = assigned_labels(&state, id, &mut l);
            (l.join(" "), added.join(" "))
        };
        let pair = |a: &str, b: &str| (a.to_string(), b.to_string());
        assert_eq!(of("pc", &["linux"]), pair("linux", ""));
        let file = state.join("assigned-labels.json");
        std::fs::write(&file, r#"{"lint": ["pc", "box"]}"#).unwrap();
        assert_eq!(of("pc", &["linux"]), pair("linux lint", "lint"));
        assert_eq!(of("box", &["lint"]), pair("lint", ""));
        assert_eq!(of("other", &["linux", "lint"]), pair("linux", ""));
        std::fs::write(&file, r#"{"lint": "pc"}"#).unwrap();
        assert_eq!(of("pc", &["linux"]), pair("", ""));
        std::fs::remove_dir_all(&state).unwrap();
    }

    #[test]
    fn refusals_are_counted_in_one_line_a_minute() {
        let mut r = Refusals::default();
        let t = Instant::now();
        let line = |r: &mut Refusals, s| r.count("busy: test", t + Duration::from_secs(s));
        assert!(line(&mut r, 0).unwrap().contains(" 1 request(s)"));
        assert_eq!((line(&mut r, 1), line(&mut r, 59)), (None, None));
        assert!(line(&mut r, 60).unwrap().contains(" 3 request(s)"));
        assert_eq!(line(&mut r, 61), None);
    }

    #[test]
    fn jobs_come_from_memory_until_a_file_changes() {
        let state = std::env::temp_dir().join(format!("farmd-jobs-read-{}", std::process::id()));
        let dir = state.join("jobs");
        std::fs::create_dir_all(&dir).unwrap();
        let mut job: Job = serde_json::from_value(json!({
            "schema": "farmd/job/v1", "id": "job-1", "sequence": 1, "submitter": "me",
            "body_sha256": "0".repeat(64), "state": "queued", "submitted_ms": 0,
            "updated_ms": 0, "attempts": [], "cancel_requested": false,
            "log_bytes": 0, "log_truncated": false, "artifacts": [],
            "missing_outputs": [], "stale_rejections": [], "result_reason": null,
            "exit_code": null, "progress": null,
            "spec": {"idempotency_key": "k", "label": "l", "class": "ci", "profile": "p",
                "input": {"kind": "none"}, "resources": {"cpus": 1, "memory_bytes": 1000,
                "disk_bytes": 0, "exclusive": false}, "requirements": [],
                "timeout_secs": 60, "max_attempts": 1, "outputs": []}}))
        .unwrap();
        let path = dir.join("job-1.json");
        let seen = || -> Vec<String> {
            let v = jobs(&state).unwrap();
            v.iter().map(|j| format!("{} {}", j.id, j.state)).collect()
        };
        let compared = || {
            let all = JOBS.lock().unwrap();
            all.as_ref().unwrap().get(&state).map(|k| k.compared)
        };

        write_job(&state, &job).unwrap();
        assert_eq!(seen(), ["job-1 queued"]);
        let first = compared();

        // Our own writes change the kept list; no file is looked at again.
        job.state = "waiting".into();
        write_job(&state, &job).unwrap();
        assert_eq!(seen(), ["job-1 waiting"]);
        let mut second = job.clone();
        (second.id, second.sequence) = ("job-2".into(), 2);
        second.spec.idempotency_key = "k2".into();
        write_job(&state, &second).unwrap();
        assert_eq!(seen(), ["job-1 waiting", "job-2 waiting"]);
        assert_eq!(compared(), first);

        // Another program's write of the same length is seen as well.
        job.state = "blocked".into();
        atomic_write(
            &path,
            serde_json::to_string_pretty(&job).unwrap().as_bytes(),
        )
        .unwrap();
        std::thread::sleep(Duration::from_millis(20));
        atomic_write(
            &path,
            serde_json::to_string_pretty(&job).unwrap().as_bytes(),
        )
        .unwrap();
        assert_eq!(seen(), ["job-1 blocked", "job-2 waiting"]);
        assert_ne!(compared(), first);

        // A holder of the list changes its own copy only.
        let mut mine = jobs(&state).unwrap();
        mine[0].state = "failed".into();
        assert_eq!(seen(), ["job-1 blocked", "job-2 waiting"]);

        // The file system's clock is coarse: a change in the same tick is seen
        // only when all files are compared again.
        std::thread::sleep(Duration::from_millis(20));
        std::fs::remove_file(&path).unwrap();
        assert_eq!(seen(), ["job-2 waiting"]);
        // A record that cannot be right is refused, kept list or not.
        second.sequence = 0;
        write_job(&state, &second).unwrap();
        assert!(jobs(&state).is_err());
        std::fs::remove_dir_all(&state).unwrap();
    }

    #[test]
    fn a_job_holds_room_for_half_of_the_time() {
        let minute = 60_000;
        let holds =
            |priority, at: u64| holds_now(30 * minute, 100 * minute, priority, (100 + at) * minute);
        let at = [0, 29, 30, 59, 60, 89, 90];
        assert_eq!(
            at.map(|m| holds(200, m)),
            [true, true, false, false, true, true, false]
        );
        assert_eq!(
            at.map(|m| holds(199, m)),
            [false, false, true, true, false, false, true]
        );
        assert_eq!(at.map(|m| holds(900, m)), [true; 7], "a gate never pauses");
    }

    /// Self-play results filled the server's disk once ended jobs stayed a day.
    #[test]
    fn a_background_result_goes_an_hour_after_it_was_read() {
        let state = std::env::temp_dir().join(format!("farmd-read-{}", std::process::id()));
        std::fs::create_dir_all(state.join("collected")).unwrap();
        let mut cfg = ServerConfig::new(state.clone());
        cfg.retain_terminal_jobs = 2;
        let all = ["ci", "backfill", "backfill", "ci"].map(|class| -> Record {
            serde_json::from_value(json!({
                "schema": "farmd/job/v1", "id": "x", "sequence": 1, "submitter": "me",
                "body_sha256": "0".repeat(64), "state": "succeeded", "submitted_ms": 0,
                "updated_ms": 0, "attempts": [{"worker": "box", "generation": 1,
                    "lease_expires_ms": 9, "started_ms": 1, "outcome": null, "reason": null}],
                "cancel_requested": false, "log_bytes": 0, "log_truncated": false,
                "artifacts": [], "missing_outputs": [], "stale_rejections": [],
                "result_reason": null, "exit_code": null, "progress": null,
                "spec": {"idempotency_key": "x", "label": "x", "class": class, "profile": "p",
                    "input": {"kind": "none"}, "resources": {"cpus": 1, "memory_bytes": 1000,
                    "disk_bytes": 0, "exclusive": false}, "requirements": [],
                    "timeout_secs": 60, "max_attempts": 1, "outputs": []}}))
            .unwrap()
        });
        let mut all = all;
        for (j, id) in all
            .iter_mut()
            .zip(["ci-read", "play-read", "play-unread", "newest"])
        {
            j.id = id.into();
        }
        all[3].updated_ms = 1;
        for id in ["ci-read", "play-read"] {
            std::fs::write(state.join(format!("collected/{id}.json")), "1").unwrap();
        }
        let gone = |at: u64| leaving(&cfg, &all, at).into_iter().collect::<Vec<_>>();
        assert!(gone(READ_BACKGROUND_MS - 1).is_empty());
        assert_eq!(gone(READ_BACKGROUND_MS), ["play-read"]);
        assert_eq!(gone(86_400_000), ["ci-read", "play-read"]);
        // Nor does a day of waiting lift self-play over a build.
        let day = 86_400_000;
        assert!(rank(&cfg, &all[0], 100, 0) < rank(&cfg, &all[1], -100, day));
        assert!(rank(&cfg, &all[0], 100, 0) > rank(&cfg, &all[1], 0, day));
        assert!(reserves(&cfg, &all[1], 0, day) && !reserves(&cfg, &all[1], -1, day));
        std::fs::remove_dir_all(&state).unwrap();
    }

    #[test]
    fn a_submitter_at_its_job_limit_waits_without_reserving_the_worker() {
        let ad: Advertisement = serde_json::from_value(json!({
            "labels": [], "profiles": [{"name": "p", "classes": ["ci"]}],
            "allowed_submitters": ["me", "guest"], "slots": 4, "cpus": 8,
            "submitter_limits": {"guest": {"classes": ["ci"], "cpu_millicores": 4000,
                "memory_bytes": 1000, "timeout_secs": 60, "jobs": 1}},
            "memory_bytes": 10_000, "disk_bytes": 0, "free_cpus": 8,
            "free_memory_bytes": 10_000, "free_disk_bytes": 0, "running": 0,
            "vetoed": false, "can_claim": true,
        }))
        .unwrap();
        crate::validate_ad(&ad).unwrap();
        let job = |id: &str, who: &str, state: &str| -> Record {
            let attempts = if state == "running" {
                json!([{"worker": "box", "generation": 1, "lease_expires_ms": 9,
                        "started_ms": 1, "outcome": null, "reason": null}])
            } else {
                json!([])
            };
            serde_json::from_value(json!({
                "schema": "farmd/job/v1", "id": id, "sequence": 1, "submitter": who,
                "body_sha256": "0".repeat(64), "state": state, "submitted_ms": 0,
                "updated_ms": 0, "attempts": attempts, "cancel_requested": false,
                "log_bytes": 0, "log_truncated": false, "artifacts": [],
                "missing_outputs": [], "stale_rejections": [], "result_reason": null,
                "exit_code": null, "progress": null,
                "spec": {"idempotency_key": id, "label": id, "class": "ci", "profile": "p",
                    "input": {"kind": "none"}, "resources": {"cpus": 1, "memory_bytes": 1000,
                    "disk_bytes": 0, "exclusive": false}, "requirements": [],
                    "timeout_secs": 60, "max_attempts": 1, "outputs": []}}))
            .unwrap()
        };
        let all = [
            job("a", "guest", "running"),
            job("b", "guest", "queued"),
            job("c", "me", "queued"),
        ];
        assert!(static_fit(&ad, &all[1].spec, "guest"));
        assert!(submitter_full("box", &ad, &all[1], &all));
        assert!(!submitter_full("other", &ad, &all[1], &all));
        assert!(!submitter_full("box", &ad, &all[2], &all));
        assert!(!submitter_full("box", &ad, &all[1], &all[1..]));
        // Old enough to be protected: it still names its own limit, and the
        // other team's job isn't told to wait behind it.
        let cfg = ServerConfig::new(std::env::temp_dir().join("farmd-no-such-state"));
        let now = cfg.protected_after_ms + 1;
        let w = [WorkerRecord {
            id: "box".into(),
            last_seen_ms: now,
            ad,
        }];
        let why = explain(&cfg, &all[1], &all, &w, now);
        assert!(
            why.starts_with("submitter-limit: guest already runs"),
            "{why}"
        );
        let mut young = all[2].clone();
        young.submitted_ms = now;
        let why = explain(&cfg, &young, &all, &w, now);
        assert!(why.starts_with("eligible"), "{why}");
    }

    #[test]
    fn worker_accounting_is_bounded_and_cannot_clear_other_challenges() {
        let mut limits = new_http_limits();
        Arc::get_mut(&mut limits).unwrap().workers = RateWindow::new(1);
        for n in 0..60 {
            let at = limits.challenge.reserve("shared", None).unwrap();
            limits.issued("shared", at, [n; 32]);
        }
        limits.account(&limits.workers, "elsewhere", "one", [0; 32]);
        limits.account(&limits.workers, "shared", "one", [99; 32]);
        assert!(limits.challenge.reserve("shared", None).is_none());
        limits.account(&limits.workers, "shared", "one", [0; 32]);
        assert!(limits.challenge.reserve("shared", None).is_some());
        limits.account(&limits.workers, "shared", "one", [1; 32]);
        limits.account(&limits.workers, "shared", "two", [0; 32]);
        assert!(limits.challenge.reserve("shared", None).is_none());
        limits.account(&limits.workers, "shared", "two", [1; 32]);
        assert!(limits.challenge.reserve("shared", None).is_some());
        assert!(limits.challenge.reserve("shared", None).is_none());
        // A submitter's requests come out of its own budget, not a worker's.
        limits.account(&limits.submitters, "shared", "one", [2; 32]);
        assert!(limits.challenge.reserve("shared", None).is_some());
    }

    #[test]
    fn protected_reservation_needs_current_envelope() {
        let ad: Advertisement = serde_json::from_value(json!({
            "labels": [], "profiles": [{"name": "p", "classes": ["ci"], "network": "none"}],
            "allowed_submitters": [], "slots": 2, "cpus": 4, "memory_bytes": 1000,
            "disk_bytes": 1u64<<30, "free_cpus": 2, "free_memory_bytes": 500, "free_disk_bytes": 1u64<<30,
            "running": 0, "vetoed": false, "can_claim": true,
            "cpu_millicores": 4000, "free_cpu_millicores": 2000,
            "governor": {"profile": "devserver", "state": "foreground", "presence": "present",
                "source": "file", "cpu_percent": 50, "memory_percent": 50,
                "envelope_cpu_millicores": 2000, "envelope_memory_bytes": 500,
                "frozen": false, "memory_shedding": false, "external_cpu_percent": 0,
                "disk_quota": "ext4-image", "reason": "present"}}))
        .unwrap();
        let job = |milli: u64| -> Job {
            serde_json::from_value(json!({
                "schema": JOB_SCHEMA, "id": "job-1", "sequence": 1, "submitter": "me",
                "body_sha256": "a".repeat(64),
                "spec": {"idempotency_key": "k", "label": "k", "class": "ci", "profile": "p",
                    "input": {"kind": "none"},
                    "resources": {"cpus": 1, "cpu_millicores": milli, "memory_bytes": 100,
                        "disk_bytes": 32u64<<20, "exclusive": false},
                    "timeout_secs": 60, "max_attempts": 1},
                "state": "queued", "submitted_ms": 0, "updated_ms": 0, "attempts": [],
                "cancel_requested": false, "log_bytes": 0, "log_truncated": false,
                "artifacts": [], "missing_outputs": [], "stale_rejections": [],
                "result_reason": null, "exit_code": null, "progress": null}))
            .unwrap()
        };
        // Fits the ceiling but not the foreground envelope: no drain.
        assert!(static_fit(&ad, &job(3000).spec, "me"));
        assert!(!envelope_fit(&ad, &job(3000)));
        assert!(envelope_fit(&ad, &job(1500)));
        // Zero disk, no hard quota, and undeclared memory do not fit.
        let mut j = job(500);
        j.spec.resources.disk_bytes = 0;
        assert!(!static_fit(&ad, &j.spec, "me"), "zero disk is uncapped");
        let mut none = ad.clone();
        none.governor.as_mut().unwrap().disk_quota = "none".into();
        assert!(!static_fit(&none, &job(500).spec, "me"));
        let mut j = job(500);
        j.spec.resources.memory_bytes = 0;
        assert!(!static_fit(&ad, &j.spec, "me"));
        // Under the ext4-image minimum refuses at fit, not every attempt.
        let mut j = job(500);
        j.spec.resources.disk_bytes = DISK_QUOTA_MIN_BYTES - 1;
        assert!(!static_fit(&ad, &j.spec, "me"));
        j.spec.resources.disk_bytes = DISK_QUOTA_MIN_BYTES;
        assert!(static_fit(&ad, &j.spec, "me"));
        // A cold image still fits statically, so submit queues the
        // job rather than calling it unfittable, but it neither
        // claims now nor drains a worker as protected work.
        assert!(current_fit(&ad, &job(1500)));
        let mut cold = ad.clone();
        cold.profiles[0].image_ready = false;
        assert!(static_fit(&cold, &job(1500).spec, "me"));
        assert!(!current_fit(&cold, &job(1500)), "a cold profile claimed");
        assert!(
            !envelope_fit(&cold, &job(1500)),
            "a cold protected job drained the worker"
        );
        validate_ad(&cold).unwrap();
    }

    #[test]
    fn unix_path_live_stale_and_connect_deadline() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("farmd-sock-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let path = dir.join("s.sock");
        // A live listener with no lock (an older server) is not stolen.
        let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
        assert!(
            claim_unix_path(&path)
                .unwrap_err()
                .starts_with("unix-socket-in-use"),
            "live socket clobbered"
        );
        // A full backlog: connect gives up inside its deadline. Shrink
        // the queue first: the default is the host's somaxconn (4096
        // here), so filling it as bound needs that many descriptors
        // and any fixed bound below it trips before the queue fills.
        assert_eq!(unsafe { libc::listen(listener.as_raw_fd(), 1) }, 0);
        let mut held = Vec::new();
        while let Ok(s) = unix_connect(&path, Duration::from_millis(50)) {
            held.push(s);
            assert!(held.len() < 16, "backlog never filled");
        }
        let began = Instant::now();
        let e = unix_connect(&path, Duration::from_millis(200)).unwrap_err();
        assert_eq!(e.kind(), std::io::ErrorKind::TimedOut, "{e}");
        assert!(began.elapsed() < Duration::from_secs(2));
        drop(held);
        drop(listener);
        // Stale (refused) is unlinked under the path lock; a second
        // claim while the lock is held refuses.
        let lock = claim_unix_path(&path).unwrap();
        assert!(!path.exists());
        assert!(claim_unix_path(&path)
            .unwrap_err()
            .starts_with("unix-socket-in-use"));
        drop(lock);
        let _ = std::fs::remove_dir_all(&dir);
    }
    #[test]
    fn soak_never_drains_and_yields_to_exclusive() {
        let ad:Advertisement=serde_json::from_value(json!({"labels":[],"profiles":[{"name":"p","classes":["ci","soak"],"placements":["foreground","background"],"network":"none","tokens":["ci:foreground","soak:background"]}],
            "allowed_submitters":[],"slots":2,"cpus":4,"memory_bytes":900,"disk_bytes":100000000,
            "free_cpus":2,"free_memory_bytes":500,"free_disk_bytes":100000000,"running":0,"vetoed":false,"can_claim":true,
            "cpu_millicores":3600,"free_cpu_millicores":2000,
            "governor":{"profile":"desktop","state":"foreground","presence":"present","source":"file","cpu_percent":50,"memory_percent":50,
            "envelope_cpu_millicores":2000,"envelope_memory_bytes":500,"frozen":false,"memory_shedding":false,
            "external_cpu_percent":0,"disk_quota":"ext4-image","reason":"present"},
            "soak":{"memory_cap_bytes":400,"static_cpu_millicores":4000,"static_memory_bytes":1000,"running":1,"free_memory_bytes":0}})).unwrap();
        let job = |id: &str,
                   seq: u64,
                   class: &str,
                   state: &str,
                   mem: u64,
                   exclusive: bool|
         -> Record {
            serde_json::from_value(json!({
            "schema":JOB_SCHEMA,"id":id,"sequence":seq,"submitter":"me","body_sha256":"a".repeat(64),
            "spec":{"idempotency_key":id,"label":id,"class":class,"profile":"p","input":{"kind":"none"},
            "resources":{"cpus":1,"cpu_millicores":1000,"memory_bytes":mem,"disk_bytes":32u64<<20,"exclusive":exclusive},
            "timeout_secs":60,"max_attempts":1},"state":state,"submitted_ms":0,"updated_ms":0,
            "attempts":if state=="running" {json!([{"worker":"w1","generation":1,"lease_expires_ms":999999,"started_ms":0,"outcome":null,"reason":null}])} else {json!([])},
            "cancel_requested":false,"log_bytes":0,"log_truncated":false,"artifacts":[],"missing_outputs":[],
            "stale_rejections":[],"result_reason":null,"exit_code":null,"progress":null})).unwrap()
        };
        let cfg = ServerConfig::new(PathBuf::from("/tmp/unused"));
        let aged = job("job-soak", 1, "soak", "queued", 400, false);
        assert!(!protected(&cfg, &aged, cfg.protected_after_ms * 2));
        assert!(static_fit(&ad, &aged.spec, "me"));
        assert!(
            !static_fit(
                &ad,
                &job("job-big", 2, "soak", "queued", 401, false).spec,
                "me"
            ),
            "cap, not ceiling"
        );
        let running = job("job-run", 3, "soak", "running", 400, false);
        let workers = vec![WorkerRecord {
            id: "w1".into(),
            last_seen_ms: 0,
            ad: ad.clone(),
        }];
        let exclusive = job("job-ex", 4, "ci", "queued", 100, true);
        assert!(soak_reclaim_requested(
            &[running.clone(), exclusive.clone()],
            &workers,
            "w1",
            &running
        ));
        assert!(!current_fit(&ad, &exclusive), "exclusive waits for custody");
        // The same exclusive job on a cold profile reclaims nothing:
        // it couldn't claim the room the reclaim would make.
        let mut cold = workers.clone();
        cold[0].ad.profiles[0].image_ready = false;
        assert!(!soak_reclaim_requested(
            &[running.clone(), exclusive.clone()],
            &cold,
            "w1",
            &running
        ));
        let too_big = job("job-ci", 5, "ci", "queued", 501, false);
        assert!(!soak_reclaim_requested(
            &[running.clone(), too_big],
            &workers,
            "w1",
            &running
        ));
        // Attempt-free reclaim record validates and keeps its count.
        let mut done = running;
        done.state = "queued".into();
        done.evictions = 3;
        done.attempts[0].outcome = Some("evicted".into());
        done.attempts[0].reason = Some("soak-reclaimed".into());
        assert_eq!(done.consumed_attempts(), 0);
        validate_job(&done).unwrap();
    }

    #[test]
    fn explain_names_a_cold_image_before_capacity() {
        let cfg = ServerConfig::new(PathBuf::from("/tmp/unused"));
        let now = cfg.protected_after_ms;
        let ad: Advertisement = serde_json::from_value(json!({
            "labels": [], "profiles": [
                {"name": "boxed", "classes": ["ci"], "network": "none", "image_ready": false},
                {"name": "plain", "classes": ["ci"], "network": "none"}],
            "allowed_submitters": [], "slots": 1, "cpus": 4, "memory_bytes": 1000000,
            "disk_bytes": 1u64<<30, "free_cpus": 4, "free_memory_bytes": 1000000,
            "free_disk_bytes": 1u64<<30, "running": 0, "vetoed": false, "can_claim": true}))
        .unwrap();
        let job = |id: &str, seq: u64, profile: &str, submitted: u64| -> Record {
            serde_json::from_value(json!({
                "schema": JOB_SCHEMA, "id": id, "sequence": seq, "submitter": "me",
                "body_sha256": "a".repeat(64),
                "spec": {"idempotency_key": id, "label": id, "class": "ci", "profile": profile,
                    "input": {"kind": "none"},
                    "resources": {"cpus": 1, "cpu_millicores": 1000, "memory_bytes": 100,
                        "disk_bytes": 0, "exclusive": false},
                    "timeout_secs": 60, "max_attempts": 1},
                "state": "queued", "submitted_ms": submitted, "updated_ms": submitted,
                "attempts": [], "cancel_requested": false, "log_bytes": 0,
                "log_truncated": false, "artifacts": [], "missing_outputs": [],
                "stale_rejections": [], "result_reason": null, "exit_code": null,
                "progress": null}))
            .unwrap()
        };
        let cold = job("job-cold", 1, "boxed", 0);
        let warm = job("job-warm", 2, "plain", now);
        let mut asleep = job("job-asleep", 3, "plain", now);
        asleep.state = "running".into();
        asleep.attempts = serde_json::from_value(json!([{"worker": "w1", "generation": 1,
            "lease_expires_ms": now, "started_ms": now, "outcome": null, "reason": null}]))
        .unwrap();
        for (note, start) in [
            ("running", "running on w1"),
            ("idle for 12 min", "idle for 12 min: running on w1"),
        ] {
            asleep.progress = Some(note.into());
            let said = explain(&cfg, &asleep, std::slice::from_ref(&asleep), &[], now);
            assert!(said.starts_with(start), "{said}");
        }
        // Every owner's list leaves this team out: that comes before any other reason.
        let mut closed = ad.clone();
        closed.allowed_submitters = vec!["others".into()];
        let one = vec![WorkerRecord {
            id: "w1".into(),
            last_seen_ms: now,
            ad: closed,
        }];
        let said = explain(&cfg, &warm, std::slice::from_ref(&warm), &one, now);
        assert!(
            said.starts_with("waits: no machine takes this team's jobs (me "),
            "{said}"
        );
        let workers = |ad: Advertisement| {
            vec![WorkerRecord {
                id: "w1".into(),
                last_seen_ms: now,
                ad,
            }]
        };
        // Cold alone in front of a vetoed, then a full, worker: the
        // image is what's named, since capacity answers would send
        // the operator to wait for a store nobody is loading.
        for mutate in [
            |a: &mut Advertisement| {
                a.vetoed = true;
                a.can_claim = false;
            },
            |a: &mut Advertisement| {
                a.running = 1;
                a.can_claim = false;
            },
        ] {
            let mut a = ad.clone();
            mutate(&mut a);
            assert_eq!(
                explain(&cfg, &cold, std::slice::from_ref(&cold), &workers(a), now),
                "image not ready for profile boxed on all fitting workers: [\"w1\"]"
            );
        }
        // The cold job is protected by age, but it reserves nothing,
        // so warm work behind it is eligible rather than blocked.
        assert!(protected(&cfg, &cold, now));
        assert_eq!(
            explain(
                &cfg,
                &warm,
                &[cold.clone(), warm.clone()],
                &workers(ad.clone()),
                now
            ),
            "eligible: waiting for a worker claim poll"
        );
        // One warm fitting worker falls through to capacity: cold on
        // w1 beside a full warm w2 isn't "image not ready" anywhere.
        let mut full = ad.clone();
        full.profiles[0].image_ready = true;
        full.running = 1;
        full.can_claim = false;
        let both = vec![
            WorkerRecord {
                id: "w1".into(),
                last_seen_ms: now,
                ad,
            },
            WorkerRecord {
                id: "w2".into(),
                last_seen_ms: now,
                ad: full,
            },
        ];
        assert_eq!(
            explain(&cfg, &cold, std::slice::from_ref(&cold), &both, now),
            "all fitting workers full or vetoed: w1 image not ready; w2 all 1 job slots taken"
        );
        // Each machine says what it lacks, the one that never fits included.
        let (mut big, mut roomy) = (warm.clone(), both[1].clone());
        big.spec.resources.memory_bytes = 3 << 30;
        roomy.ad.running = 0;
        roomy.ad.can_claim = true;
        roomy.ad.slots = 2;
        (roomy.ad.memory_bytes, roomy.ad.free_memory_bytes) = (4 << 30, 1 << 30);
        let mut other = roomy.clone();
        (other.id, other.ad.memory_bytes) = ("w3".into(), 2 << 30);
        let mut odd = roomy.clone();
        odd.id = "w4".into();
        big.spec.requirements = vec!["fast".into()];
        roomy.ad.labels.push("fast".into());
        other.ad.labels.push("fast".into());
        assert_eq!(
            explain(
                &cfg,
                &big,
                std::slice::from_ref(&big),
                &[roomy, other, odd],
                now
            ),
            "all fitting workers full or vetoed: w2 1.0 GiB memory free, needs 3.0. \
             Not fitting: w3 has 2.0 GiB memory, needs 3.0; w4 lacks label fast"
        );
    }

    #[test]
    fn ct_eq_does_not_truncate_length_diff_mod_256() {
        let b = "a".repeat(257);
        assert!(!ct_eq("a", &b));
        assert!(ct_eq("abcdef", "abcdef"));
        assert!(!ct_eq("abcdef", "abcdeg"));
    }

    #[test]
    fn pairing_checks_role_at_mint_and_returns_uniform_invalid_on_redeem() {
        let dir = std::env::temp_dir().join(format!("farmd-low3-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dirs(&dir).unwrap();
        let _ = mint(&dir, "node-a", "worker").unwrap();
        let err = mint_pairing(&dir, "node-a", "client", 300).unwrap_err();
        assert!(err.starts_with("wrong-role:"), "{err}");

        let (tok, _) = mint_pairing(&dir, "node-b", "client", 300).unwrap();
        // Force expiry on disk to prove expired vs unknown produce the same uniform error.
        let hash = sha256_hex(tok.as_bytes());
        let p = dir.join("pairings").join(format!("{hash}.json"));
        let mut rec: PairingRecord =
            serde_json::from_str(&std::fs::read_to_string(&p).unwrap()).unwrap();
        rec.expires_ms = 1;
        std::fs::write(&p, serde_json::to_vec(&rec).unwrap()).unwrap();
        let err_expired = redeem_pairing(&dir, &tok).unwrap_err();
        let err_unknown = redeem_pairing(&dir, "farmd_pair_does_not_exist").unwrap_err();
        assert_eq!(err_expired, err_unknown);
        assert!(err_expired.starts_with("pairing-invalid:"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn claim_http_unix_path_refuses_regular_file_and_world_writable_parent() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("farmd-med5-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        let sock = dir.join("http.sock");
        let err_world = claim_http_unix_path(&sock).unwrap_err();
        assert!(
            err_world.starts_with("http-unix-socket-parent:"),
            "{err_world}"
        );

        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o750)).unwrap();
        std::fs::write(&sock, b"regular file").unwrap();
        let err_file = claim_http_unix_path(&sock).unwrap_err();
        assert!(err_file.starts_with("http-unix-socket-path:"), "{err_file}");

        std::fs::remove_file(&sock).unwrap();
        let _lock = claim_http_unix_path(&sock).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn read_token_file_refuses_symlinks_and_whitespace() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("farmd-med46-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let real = dir.join("real.token");
        std::fs::write(&real, "abc def\n").unwrap();
        std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o600)).unwrap();
        let err_ws = read_token_file(&real).unwrap_err();
        assert!(err_ws.starts_with("bad-token-value:"), "{err_ws}");

        std::fs::write(&real, "validtoken123\n").unwrap();
        let link = dir.join("link.token");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert!(read_token_file(&link).is_err());
        assert_eq!(read_token_file(&real).unwrap(), "validtoken123");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn htcondor_dual_revocation_writes_deny_dropin_atomically_and_deduplicates() {
        let dir = std::env::temp_dir().join(format!("farmd-dualrev-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let dropin = dir.join("99-revoked.conf");
        revoke_htcondor_node(&dropin, "pool.example.com", "ep1", None).unwrap();
        revoke_htcondor_node(&dropin, "pool.example.com", "ep2", None).unwrap();
        // Repeated revocation of ep1 stays deduplicated.
        revoke_htcondor_node(&dropin, "pool.example.com", "ep1", None).unwrap();
        let text = std::fs::read_to_string(&dropin).unwrap();
        for key in [
            "DENY_ADVERTISE_STARTD",
            "DENY_ADVERTISE_MASTER",
            "DENY_CLIENT",
            "DENY_READ",
        ] {
            let line = text.lines().find(|l| l.starts_with(key)).unwrap();
            assert!(line.contains("ep1@pool.example.com"), "{line}");
            assert!(line.contains("ep1-bg@pool.example.com"), "{line}");
            assert!(line.contains("ep2@pool.example.com"), "{line}");
            assert_eq!(line.matches("ep1@pool.example.com").count(), 1, "{line}");
        }
        assert!(revoke_htcondor_node(&dropin, "bad domain!", "ep1", None).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn worker_records_sort_by_worker_id_not_json_filename() {
        let dir = std::env::temp_dir().join(format!("farmd-worker-sort-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let workers_dir = dir.join("workers");
        std::fs::create_dir_all(&workers_dir).unwrap();
        let make_rec = |id: &str| {
            serde_json::json!({
                "id": id,
                "last_seen_ms": 1_700_000_000_000u64,
                "ad": {
                    "labels": [],
                    "profiles": [{"name": "p", "classes": ["ci"]}],
                    "allowed_submitters": [],
                    "slots": 1,
                    "cpus": 1,
                    "memory_bytes": 1u64 << 30,
                    "disk_bytes": 1u64 << 30,
                    "free_cpus": 1,
                    "free_memory_bytes": 1u64 << 30,
                    "free_disk_bytes": 1u64 << 30,
                    "running": 0,
                    "vetoed": false,
                    "can_claim": true
                }
            })
        };
        // `wgpc-podman.json` sorts before `wgpc.json` by filename ('-' < '.'),
        // but `"wgpc"` must sort before `"wgpc-podman"` by worker ID so
        // `scheduler.rs` queue pagination never fails with repeated-rows.
        for id in ["wgpc-podman", "wgpc", "alpha-2", "alpha"] {
            let rec = make_rec(id);
            std::fs::write(
                workers_dir.join(format!("{id}.json")),
                serde_json::to_vec_pretty(&rec).unwrap(),
            )
            .unwrap();
        }
        let loaded = worker_records(&dir).unwrap();
        let ids: Vec<&str> = loaded.iter().map(|w| w.id.as_str()).collect();
        assert_eq!(ids, vec!["alpha", "alpha-2", "wgpc", "wgpc-podman"]);
        assert!(ids.windows(2).all(|w| w[1] > w[0]));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn verb_caps_includes_htcondor_gateway_verbs() {
        let cfg = ServerConfig::new(PathBuf::from("/tmp"));
        assert!(verb_caps(&cfg, "queue-health").is_some());
        assert!(verb_caps(&cfg, "graph-status").is_some());
        assert!(verb_caps(&cfg, "submit-graph").is_some());
    }

    #[test]
    fn reference_dag_happy_path_blocks_child_until_parent_succeeds_and_hands_off_cas_artifact() {
        use crate::dag::{ArtifactInput, ArtifactOutput, GraphManifest, GraphNode, GRAPH_SCHEMA};
        use crate::scheduler::{ReferenceScheduler, Scheduler};

        let dir = std::env::temp_dir().join(format!(
            "farmd-ref-dag-ok-{}-{}",
            std::process::id(),
            now_ms()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let state = dir.join("state");
        dirs(&state).unwrap();
        let server_key = identity(&state).unwrap();
        let sub_tok = mint(&state, "alice", "submitter").unwrap();
        let wrk_tok = mint(&state, "worker-eu-1", "worker").unwrap();

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        drop(listener);

        let srv_cfg = ServerConfig::new(state.clone());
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

        let sched = ReferenceScheduler::new(addr.clone(), sub_tok.clone(), server_key.clone());
        let mk_spec = |key: &str, profile: &str, outputs: Vec<&str>| SubmitBody {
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
            idempotency_key: "ref-dag-e2e-happy".into(),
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
                    spec: mk_spec("n0-build", "ci-build", vec!["bins-web.tar.zst"]),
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
                    spec: mk_spec("n1-shard", "ci-shard", vec![]),
                },
            ],
        };

        // 1. Atomic submit-graph + idempotent duplicate resubmit.
        let sub = sched.submit_graph(&manifest).unwrap();
        assert_eq!(sub["duplicate"], false);
        let graph_id = sub["graph"]["id"].as_str().unwrap().to_string();
        let dup = sched.submit_graph(&manifest).unwrap();
        assert_eq!(dup["duplicate"], true);
        assert_eq!(dup["graph"]["id"], graph_id);

        let gs0 = sched.graph_status(&graph_id).unwrap();
        assert_eq!(gs0["nodes"][0]["state"], "queued");
        assert_eq!(gs0["nodes"][1]["state"], "waiting");
        let n0_id = gs0["nodes"][0]["job_id"].as_str().unwrap().to_string();
        let n1_id = gs0["nodes"][1]["job_id"].as_str().unwrap().to_string();

        // 2. Worker in `eu-hel1` claims `n0`; second claim while `n0` is running gets null (`n1` stays waiting!).
        let ad = json!({
            "labels": [],
            "profiles": [
                {"name": "ci-build", "classes": ["ci"]},
                {"name": "ci-shard", "classes": ["ci"]}
            ],
            "allowed_submitters": [],
            "slots": 2,
            "cpus": 4,
            "memory_bytes": 4u64 << 30,
            "disk_bytes": 10u64 << 30,
            "free_cpus": 4,
            "free_memory_bytes": 4u64 << 30,
            "free_disk_bytes": 10u64 << 30,
            "running": 0,
            "vetoed": false,
            "can_claim": true,
            "net_zone": "eu-hel1"
        });
        let (c1, _) = request(
            &addr,
            &server_key,
            Some(&wrk_tok),
            "claim",
            json!({"ad": ad}),
            &[],
        )
        .unwrap();
        assert_eq!(c1["job"]["id"], n0_id);
        let gen0 = c1["generation"].as_u64().unwrap();

        let (c_none, _) = request(
            &addr,
            &server_key,
            Some(&wrk_tok),
            "claim",
            json!({"ad": ad}),
            &[],
        )
        .unwrap();
        assert!(
            c_none["job"].is_null(),
            "child n1 must stay unclaimable while n0 runs: {c_none}"
        );

        // 3. Worker uploads `bins-web.tar.zst` and reports `n0` succeeded.
        let payload = b"reference-server-dag-bins-web-payload-bytes";
        let expected_sha = sha256_hex(payload);
        request(
            &addr,
            &server_key,
            Some(&wrk_tok),
            "upload",
            json!({"job_id": n0_id, "generation": gen0, "path": "bins-web.tar.zst"}),
            payload,
        )
        .unwrap();
        request(
            &addr,
            &server_key,
            Some(&wrk_tok),
            "report",
            json!({
                "job_id": n0_id,
                "generation": gen0,
                "outcome": "succeeded",
                "reason": "ok",
                "exit_code": 0,
                "missing_outputs": []
            }),
            &[],
        )
        .unwrap();

        // 4. Child `n1` is automatically unblocked to `queued` with parent's CAS handle + peer zone!
        let gs1 = sched.graph_status(&graph_id).unwrap();
        assert_eq!(gs1["nodes"][0]["state"], "succeeded");
        assert_eq!(gs1["nodes"][1]["state"], "queued");
        let handed = gs1["nodes"][1]["resolved_artifact_inputs"]
            .as_array()
            .unwrap();
        assert_eq!(handed.len(), 1);
        assert_eq!(handed[0]["sha256"], expected_sha);
        assert_eq!(
            handed[0]["blob_key"],
            format!("blobs/sha256/{}/{}", &expected_sha[..2], expected_sha)
        );
        assert_eq!(handed[0]["bytes"], payload.len() as u64);
        assert_eq!(handed[0]["peer_worker_id"], "worker-eu-1");
        assert_eq!(handed[0]["peer_net_zone"], "eu-hel1");

        // 5. Worker claims `n1`, sees resolved CAS artifact handle on claimed job, and completes it.
        let (c2, _) = request(
            &addr,
            &server_key,
            Some(&wrk_tok),
            "claim",
            json!({"ad": ad}),
            &[],
        )
        .unwrap();
        assert_eq!(c2["job"]["id"], n1_id);
        assert_eq!(
            c2["job"]["resolved_artifact_inputs"][0]["sha256"],
            expected_sha
        );
        assert_eq!(
            c2["job"]["resolved_artifact_inputs"][0]["mount_as"],
            "/inputs/bins-web.tar.zst"
        );
        let gen1 = c2["generation"].as_u64().unwrap();
        request(
            &addr,
            &server_key,
            Some(&wrk_tok),
            "report",
            json!({
                "job_id": n1_id,
                "generation": gen1,
                "outcome": "succeeded",
                "reason": "ok",
                "exit_code": 0,
                "missing_outputs": []
            }),
            &[],
        )
        .unwrap();

        let gs2 = sched.graph_status(&graph_id).unwrap();
        assert_eq!(gs2["nodes"][0]["state"], "succeeded");
        assert_eq!(gs2["nodes"][1]["state"], "succeeded");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reference_dag_parent_failure_and_missing_artifact_block_downstream_fail_closed() {
        use crate::dag::{ArtifactInput, ArtifactOutput, GraphManifest, GraphNode, GRAPH_SCHEMA};
        use crate::scheduler::{ReferenceScheduler, Scheduler};

        let dir = std::env::temp_dir().join(format!(
            "farmd-ref-dag-fail-{}-{}",
            std::process::id(),
            now_ms()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let state = dir.join("state");
        dirs(&state).unwrap();
        let server_key = identity(&state).unwrap();
        let sub_tok = mint(&state, "alice", "submitter").unwrap();
        let wrk_tok = mint(&state, "worker-1", "worker").unwrap();

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        drop(listener);

        let srv_cfg = ServerConfig::new(state.clone());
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

        let sched = ReferenceScheduler::new(addr.clone(), sub_tok.clone(), server_key.clone());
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
            "can_claim": true
        });

        // Case A: 3-node chain n0 -> n1 -> n2; n0 fails -> BOTH n1 and n2 transition to `blocked`.
        let g_fail = GraphManifest {
            schema: GRAPH_SCHEMA.into(),
            idempotency_key: "ref-dag-fail-chain".into(),
            nodes: vec![
                GraphNode {
                    node: "n0".into(),
                    after: vec![],
                    input_refs: vec![],
                    artifact_outputs: vec![],
                    artifact_inputs: vec![],
                    retries: 0,
                    spec: mk_spec("f-n0", vec![]),
                },
                GraphNode {
                    node: "n1".into(),
                    after: vec!["n0".into()],
                    input_refs: vec![],
                    artifact_outputs: vec![],
                    artifact_inputs: vec![],
                    retries: 0,
                    spec: mk_spec("f-n1", vec![]),
                },
                GraphNode {
                    node: "n2".into(),
                    after: vec!["n1".into()],
                    input_refs: vec![],
                    artifact_outputs: vec![],
                    artifact_inputs: vec![],
                    retries: 0,
                    spec: mk_spec("f-n2", vec![]),
                },
            ],
        };
        let r1 = sched.submit_graph(&g_fail).unwrap();
        let gid1 = r1["graph"]["id"].as_str().unwrap().to_string();
        let (c1, _) = request(
            &addr,
            &server_key,
            Some(&wrk_tok),
            "claim",
            json!({"ad": ad}),
            &[],
        )
        .unwrap();
        let j0 = c1["job"]["id"].as_str().unwrap().to_string();
        request(
            &addr,
            &server_key,
            Some(&wrk_tok),
            "report",
            json!({
                "job_id": j0,
                "generation": c1["generation"],
                "outcome": "failed",
                "reason": "unit test failed",
                "exit_code": 1,
                "missing_outputs": []
            }),
            &[],
        )
        .unwrap();
        let gs1 = sched.graph_status(&gid1).unwrap();
        assert_eq!(gs1["nodes"][0]["state"], "failed");
        assert_eq!(gs1["nodes"][1]["state"], "blocked");
        assert_eq!(gs1["nodes"][2]["state"], "blocked");
        let (c_empty, _) = request(
            &addr,
            &server_key,
            Some(&wrk_tok),
            "claim",
            json!({"ad": ad}),
            &[],
        )
        .unwrap();
        assert!(c_empty["job"].is_null());

        // Case B: Parent succeeds WITHOUT uploading required artifact -> child fails closed to `blocked`.
        let g_missing = GraphManifest {
            schema: GRAPH_SCHEMA.into(),
            idempotency_key: "ref-dag-missing-art".into(),
            nodes: vec![
                GraphNode {
                    node: "n0".into(),
                    after: vec![],
                    input_refs: vec![],
                    artifact_outputs: vec![ArtifactOutput {
                        name: "bins-web.tar.zst".into(),
                        cas_publish: true,
                        ttl_secs: 86_400,
                        media_type: None,
                    }],
                    artifact_inputs: vec![],
                    retries: 0,
                    spec: mk_spec("m-n0", vec!["bins-web.tar.zst"]),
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
                    spec: mk_spec("m-n1", vec![]),
                },
            ],
        };
        let r2 = sched.submit_graph(&g_missing).unwrap();
        let gid2 = r2["graph"]["id"].as_str().unwrap().to_string();
        let (c2, _) = request(
            &addr,
            &server_key,
            Some(&wrk_tok),
            "claim",
            json!({"ad": ad}),
            &[],
        )
        .unwrap();
        request(
            &addr,
            &server_key,
            Some(&wrk_tok),
            "report",
            json!({
                "job_id": c2["job"]["id"],
                "generation": c2["generation"],
                "outcome": "succeeded",
                "reason": "ok",
                "exit_code": 0,
                "missing_outputs": ["bins-web.tar.zst"]
            }),
            &[],
        )
        .unwrap();
        let gs2 = sched.graph_status(&gid2).unwrap();
        assert_eq!(gs2["nodes"][0]["state"], "succeeded");
        assert_eq!(gs2["nodes"][1]["state"], "blocked");
        assert!(gs2["nodes"][1]["reason"]
            .as_str()
            .unwrap()
            .contains("missing-parent-artifact"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn claim_prefers_locality_and_worker_get_blob_serves_resolved_cas_inputs() {
        use crate::dag::{ArtifactInput, ArtifactOutput, GraphManifest, GraphNode, GRAPH_SCHEMA};
        use crate::scheduler::{ReferenceScheduler, Scheduler};

        let dir = std::env::temp_dir().join(format!(
            "farmd-claim-locality-{}-{}",
            std::process::id(),
            now_ms()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let state = dir.join("state");
        dirs(&state).unwrap();
        let server_key = identity(&state).unwrap();
        let sub_tok = mint(&state, "alice", "submitter").unwrap();
        let eu_tok = mint(&state, "worker-eu", "worker").unwrap();
        let us_tok = mint(&state, "worker-us", "worker").unwrap();

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        drop(listener);
        let srv_cfg = ServerConfig::new(state.clone());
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
        let mk_ad = |zone: &str| {
            json!({
                "labels": [],
                "profiles": [{"name": "ci", "classes": ["ci"]}],
                "allowed_submitters": [],
                "slots": 2,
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
            })
        };

        // Two DAGs: DAG A runs parent on worker-us (submitted FIRST), DAG B runs parent on worker-eu.
        let mk_dag = |key: &str, p_key: &str, c_key: &str| GraphManifest {
            schema: GRAPH_SCHEMA.into(),
            idempotency_key: key.into(),
            nodes: vec![
                GraphNode {
                    node: "p".into(),
                    after: vec![],
                    input_refs: vec![],
                    artifact_outputs: vec![ArtifactOutput {
                        name: "art.bin".into(),
                        cas_publish: true,
                        ttl_secs: 86_400,
                        media_type: None,
                    }],
                    artifact_inputs: vec![],
                    retries: 0,
                    spec: mk_spec(p_key, vec!["art.bin"]),
                },
                GraphNode {
                    node: "c".into(),
                    after: vec![],
                    input_refs: vec![],
                    artifact_outputs: vec![],
                    artifact_inputs: vec![ArtifactInput {
                        from_node: Some("p".into()),
                        output: Some("art.bin".into()),
                        sha256: None,
                        mount_as: "/inputs/art.bin".into(),
                        required: true,
                        presigned_url: None,
                    }],
                    retries: 0,
                    spec: mk_spec(c_key, vec![]),
                },
            ],
        };
        let r_a = sched.submit_graph(&mk_dag("dag-a", "a-p", "a-c")).unwrap();
        let r_b = sched.submit_graph(&mk_dag("dag-b", "b-p", "b-c")).unwrap();
        let a_child_id = r_a["graph"]["nodes"][1]["job_id"]
            .as_str()
            .unwrap()
            .to_string();
        let b_child_id = r_b["graph"]["nodes"][1]["job_id"]
            .as_str()
            .unwrap()
            .to_string();

        // worker-us claims & completes DAG A's parent with a 10 KiB blob.
        let (cu, _) = request(
            &addr,
            &server_key,
            Some(&us_tok),
            "claim",
            json!({"ad": mk_ad("us-ash")}),
            &[],
        )
        .unwrap();
        let blob_a = vec![b'A'; 10_000];
        let sha_a = sha256_hex(&blob_a);
        request(
            &addr,
            &server_key,
            Some(&us_tok),
            "upload",
            json!({"job_id": cu["job"]["id"], "generation": cu["generation"], "path": "art.bin"}),
            &blob_a,
        )
        .unwrap();
        request(&addr, &server_key, Some(&us_tok), "report", json!({"job_id": cu["job"]["id"], "generation": cu["generation"], "outcome": "succeeded", "reason": "ok", "exit_code": 0, "missing_outputs": []}), &[]).unwrap();

        // worker-eu claims & completes DAG B's parent with a 10 KiB blob.
        let (ce, _) = request(
            &addr,
            &server_key,
            Some(&eu_tok),
            "claim",
            json!({"ad": mk_ad("eu-hel1")}),
            &[],
        )
        .unwrap();
        let blob_b = vec![b'B'; 10_000];
        let sha_b = sha256_hex(&blob_b);
        request(
            &addr,
            &server_key,
            Some(&eu_tok),
            "upload",
            json!({"job_id": ce["job"]["id"], "generation": ce["generation"], "path": "art.bin"}),
            &blob_b,
        )
        .unwrap();
        request(&addr, &server_key, Some(&eu_tok), "report", json!({"job_id": ce["job"]["id"], "generation": ce["generation"], "outcome": "succeeded", "reason": "ok", "exit_code": 0, "missing_outputs": []}), &[]).unwrap();

        // Both a_child (older sequence, us-ash) and b_child (newer sequence, eu-hel1) are now queued.
        // When worker-eu calls claim, locality MUST pick b_child BEFORE older a_child!
        let (c_eu_child, _) = request(
            &addr,
            &server_key,
            Some(&eu_tok),
            "claim",
            json!({"ad": mk_ad("eu-hel1")}),
            &[],
        )
        .unwrap();
        assert_eq!(c_eu_child["job"]["id"], b_child_id);
        let gen_b = c_eu_child["generation"].as_u64().unwrap();

        // Authenticated worker `get-blob` serves `sha_b` (resolved_artifact_inputs) and refuses `sha_a`!
        let (_, got_bytes) = request(
            &addr,
            &server_key,
            Some(&eu_tok),
            "get-blob",
            json!({"job_id": b_child_id, "generation": gen_b, "sha256": sha_b}),
            &[],
        )
        .unwrap();
        assert_eq!(got_bytes, blob_b);

        let err = request(
            &addr,
            &server_key,
            Some(&eu_tok),
            "get-blob",
            json!({"job_id": b_child_id, "generation": gen_b, "sha256": sha_a}),
            &[],
        )
        .unwrap_err();
        assert!(err.contains("blob-not-yours"), "{err}");

        // And worker-us claims a_child cleanly.
        let (c_us_child, _) = request(
            &addr,
            &server_key,
            Some(&us_tok),
            "claim",
            json!({"ad": mk_ad("us-ash")}),
            &[],
        )
        .unwrap();
        assert_eq!(c_us_child["job"]["id"], a_child_id);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_container_job_goes_only_to_a_worker_that_holds_its_image() {
        let dir = std::env::temp_dir().join(format!(
            "farmd-oci-cache-locality-{}-{}",
            std::process::id(),
            now_ms()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        dirs(&dir).unwrap();
        let server_key = identity(&dir).unwrap();
        let sub_tok = mint(&dir, "alice", "submitter").unwrap();
        let warm_tok = mint(&dir, "worker-warm", "worker").unwrap();
        let cold_tok = mint(&dir, "worker-cold", "worker").unwrap();

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        drop(listener);
        let cfg = ServerConfig::new(dir.clone());
        let addr_bg = addr.clone();
        std::thread::spawn(move || {
            let _ = serve(cfg, &addr_bg);
        });
        for _ in 0..50 {
            if std::net::TcpStream::connect(&addr).is_ok() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }

        let digest_cold = "a".repeat(64);
        let digest_warm = "b".repeat(64);
        let img_cold = format!("ghcr.io/example-org/ci-toolchain@sha256:{digest_cold}");
        let img_warm = format!("ghcr.io/example-org/minimal-runtime@sha256:{digest_warm}");

        // Open-universe prefix trust: no closed allowed_digests needed!
        let mk_oci_ad = |cached: Vec<String>| {
            json!({
                "labels": ["podman-oci"],
                "profiles": [],
                "allowed_submitters": [],
                "slots": 1,
                "cpus": 4,
                "memory_bytes": 4u64 << 30,
                "disk_bytes": 20u64 << 30,
                "free_cpus": 4,
                "free_memory_bytes": 4u64 << 30,
                "free_disk_bytes": 20u64 << 30,
                "running": 0,
                "vetoed": false,
                "can_claim": true,
                "oci_runner": {
                    "runtime": "podman-oci",
                    "classes": ["ci", "backfill"],
                    "networks": ["none"],
                    "allowed_image_prefixes": ["ghcr.io/example-org/"]
                },
                "cached_oci_digests": cached
            })
        };

        // Register warm worker (has digest_warm cached) and cold worker (empty cache).
        let _ = request(
            &addr,
            &server_key,
            Some(&warm_tok),
            "claim",
            json!({"ad": mk_oci_ad(vec![digest_warm.clone()])}),
            &[],
        )
        .unwrap();
        let _ = request(
            &addr,
            &server_key,
            Some(&cold_tok),
            "claim",
            json!({"ad": mk_oci_ad(vec![])}),
            &[],
        )
        .unwrap();

        // Submit job_cold FIRST (older sequence), then job_warm SECOND!
        let submit_oci = |key: &str, img: &str| {
            let (resp, _) = request(
                &addr,
                &server_key,
                Some(&sub_tok),
                "submit",
                json!({
                    "idempotency_key": key,
                    "label": key,
                    "class": "ci",
                    "profile": "podman-oci",
                    "oci_image": img,
                    "input": {"kind": "none"},
                    "resources": {"cpus": 1, "memory_bytes": 256u64 << 20, "disk_bytes": 0, "exclusive": false},
                    "requirements": [],
                    "timeout_secs": 300,
                    "max_attempts": 1,
                    "outputs": [],
                    "network": "none"
                }),
                &[],
            )
            .unwrap();
            resp["job"]["id"].as_str().unwrap().to_string()
        };
        // A cached digest cannot override the server's trust decision,
        // even when it is advertised under another accepted name.
        let archive = image_store::tests::archive(&dir, "localhost/farm-image:x", &digest_cold);
        image_store::add(&dir, &archive, 9).unwrap();
        let job_cold_id = submit_oci("oci-cold-first", &img_cold);
        let job_warm_id = submit_oci("oci-warm-second", &img_warm);

        // Warm worker claims job_warm FIRST despite job_cold having an earlier sequence!
        let (c_warm, _) = request(
            &addr,
            &server_key,
            Some(&warm_tok),
            "claim",
            json!({"ad": mk_oci_ad(vec![digest_warm.clone()])}),
            &[],
        )
        .unwrap();
        assert_eq!(c_warm["job"]["id"], job_warm_id);

        // Without the image the cold worker gets no job it would only fail.
        // Nothing is offered either: this image isn't on the farm's shelf.
        let cold_claim = |cached: Vec<String>| {
            request(
                &addr,
                &server_key,
                Some(&cold_tok),
                "claim",
                json!({"ad": mk_oci_ad(cached)}),
                &[],
            )
            .unwrap()
            .0
        };
        let nothing = cold_claim(vec![]);
        assert!(nothing["job"].is_null(), "{nothing}");
        assert!(nothing.get("image").is_none(), "{nothing}");
        let denied = cold_claim(vec![digest_cold.clone()]);
        assert!(denied["job"].is_null(), "{denied}");
        assert!(denied.get("image").is_none(), "{denied}");
        image_store::set_trusted(&dir, "invited", &["worker-cold".to_owned()].into()).unwrap();
        assert_eq!(cold_claim(vec![digest_cold])["job"]["id"], job_cold_id);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
