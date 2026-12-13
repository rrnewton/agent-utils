//! The host object-store boundary: a generic store trait and an
//! operator-configured process plugin (#3008 job-farm-prototype; design
//! in `ai_docs/plans/2026-12-13-farmd-host-store-plugin.md`).
//!
//! Large outputs should not have to travel through the coordinator, and
//! a job must never hold a store credential. The split is therefore:
//! farmd decides *what* content may be stored (only a trusted
//! direct-store [`UploadPlan`](crate::quarantine::UploadPlan) or a
//! verified quarantine [`Promotion`](crate::quarantine::Promotion)
//! constructs an [`UploadManifest`]), and a plugin running on the host,
//! outside the job's sandbox, decides *how* its store is reached. A
//! site whose store is only reachable with host identity, a private
//! client, or a private network puts that client in its own plugin,
//! maintained where those details belong; this tree carries no site,
//! store, bucket, namespace, endpoint, or credential name, and no job
//! record can name a plugin, an argument, or a key.
//!
//! The plugin sees content, not work: a SHA-256, a size, the farmd-
//! derived content key, and one staging path. No job, worker, submitter,
//! profile, or declared path crosses, so store records and plugin logs
//! cannot become a second job record. The key is content-derived, so a
//! repeat of one verified upload is idempotent and storage shape stays
//! out of result identity, as the manifest note requires.
//!
//! Verification is farmd's on both sides, never the plugin's word. The
//! provided [`HostStore::put`] re-hashes the staging file before any
//! plugin runs and refuses a receipt that echoes different content; the
//! provided [`HostStore::get`] refuses an existing destination, then
//! hashes what arrived and removes it on any mismatch. The plugin
//! contract adds its own check: it must hash the source and publish
//! nothing unless the manifest matches, because farmd's check cannot
//! cover bytes swapped in staging after it ran. Staging is therefore
//! host custody the job can no longer reach, not the attempt directory.
//!
//! What is deliberately absent: presigning (a store need not offer it,
//! and the quarantine contract already says what a presigned route must
//! enforce), listing, a presence probe (an existence oracle, and a race
//! besides), delete and retention (the garbage-collection slice owns
//! them; a plugin credential may well be get/put only), chunking (bulk
//! transfer above this boundary may store chunks as objects once the
//! CAS slice authorises a chunk list; today the authorised unit is one
//! whole declared output), and any wiring into claim, report, or
//! collect. `existed` in a receipt is dedup information: trusted and
//! coordinator eyes only, never returned to an untrusted worker.

use crate::manifest::{cache_hit, CacheEntry, JobManifest, VerificationPolicy};
use crate::quarantine::{Promotion, UploadPlan};
use crate::*;
use serde_json::{json, Value};
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};

/// Plugin handshake schema.
pub const HOST_STORE_PLUGIN_SCHEMA: &str = "farmd/host-store-plugin/v1";
/// One plugin request schema.
pub const HOST_STORE_REQUEST_SCHEMA: &str = "farmd/host-store-request/v1";
/// One authorised upload schema.
pub const HOST_UPLOAD_SCHEMA: &str = "farmd/host-upload/v1";
/// Plugin receipt schema.
pub const HOST_STORE_RECEIPT_SCHEMA: &str = "farmd/host-store-receipt/v1";
/// Largest plugin stdout, bytes. A receipt is small; bulk goes by file.
pub const PLUGIN_STDOUT_CAP: u64 = 64 * 1024;

/// Content identity in a host store: hash, size, and the one key farmd
/// derives from the hash. A plugin may prefix its own namespace inside
/// its store, but it may not choose, rewrite, or report a different
/// key back: the namespace is site configuration, not farmd state.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct StoreObject {
    sha256: String,
    bytes: u64,
    key: String,
}

impl StoreObject {
    /// Name content by hash and size. Crate-private: knowing a hash is
    /// not possession, so callers hold an [`UploadManifest`] or an
    /// [`AuthorisedRead`], never an object minted from a bare hash.
    pub(crate) fn new(sha256: &str, bytes: u64) -> Result<Self, String> {
        if !sha256_id(sha256) || bytes > 1 << 55 {
            return Err(format!("bad-store-object: sha256 {sha256:?} bytes {bytes}"));
        }
        Ok(Self {
            key: format!("objects/sha256/{}/{sha256}", &sha256[..2]),
            sha256: sha256.to_string(),
            bytes,
        })
    }
    /// Content SHA-256.
    pub fn sha256(&self) -> &str {
        &self.sha256
    }
    /// Content size, bytes.
    pub fn bytes(&self) -> u64 {
        self.bytes
    }
    /// Farmd-derived content key, `objects/sha256/<2 hex>/<sha256>`.
    pub fn key(&self) -> &str {
        &self.key
    }
}

/// One authorised whole-output upload. Fields are private and there is
/// no general constructor and no deserialisation: the only ways in are
/// a trusted direct-store plan and a verified quarantine promotion, so
/// this boundary cannot be called into a standing upload oracle for
/// content no job declared. A later slice that authorises input or
/// chunk uploads adds its constructor beside these, with its own proof.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct UploadManifest {
    schema: String,
    sha256: String,
    bytes: u64,
    key: String,
    // Authorisation farmd checks in `put`, never serialised: the plugin
    // sees content, not work, and a generation or deadline is work.
    #[serde(skip)]
    generation: u64,
    #[serde(skip)]
    expires_ms: Option<u64>,
}

impl UploadManifest {
    fn of(object: StoreObject, generation: u64, expires_ms: Option<u64>) -> Self {
        Self {
            schema: HOST_UPLOAD_SCHEMA.to_string(),
            sha256: object.sha256,
            bytes: object.bytes,
            key: object.key,
            generation,
            expires_ms,
        }
    }
    /// A trusted worker's large output, from its direct-store plan. An
    /// inline coordinator-stream plan refuses by name.
    pub fn for_plan(plan: &UploadPlan) -> Result<Self, String> {
        if plan.route_name() != "direct-cas" {
            return Err(format!(
                "host-store-not-direct: {} rides {}, not the host store",
                plan.intent().path,
                plan.route_name()
            ));
        }
        Ok(Self::of(
            StoreObject::new(&plan.intent().sha256, plan.intent().bytes)?,
            plan.intent().generation,
            Some(plan.expires_ms()),
        ))
    }
    /// One large file of a verified quarantine promotion, run by the
    /// coordinator's host plugin — the untrusted worker still gets no
    /// credential, key, or receipt. Judged against the declarations the
    /// capability was issued under, carried by the promotion: a
    /// declaration supplied here could call an inline file large. No
    /// expiry (the arrival met its deadline and the bytes are in
    /// coordinator custody), but the generation is still checked in
    /// `put`.
    pub fn for_promotion(promotion: &Promotion, path: &str) -> Result<Self, String> {
        let decl = promotion
            .declarations()
            .iter()
            .find(|d| d.path == path)
            .ok_or_else(|| {
                format!("host-store-not-promoted: {path} was not in the verified upload")
            })?;
        if !decl.large {
            return Err(format!(
                "host-store-not-large: {path} is inline and stays a coordinator blob"
            ));
        }
        let file = promotion
            .intent()
            .files
            .iter()
            .find(|f| f.path == path)
            .ok_or_else(|| {
                format!("host-store-not-promoted: {path} was not in the verified upload")
            })?;
        Ok(Self::of(
            StoreObject::new(&file.sha256, file.bytes)?,
            promotion.intent().generation,
            None,
        ))
    }
    /// The content this upload authorises, exactly.
    pub fn object(&self) -> StoreObject {
        StoreObject {
            sha256: self.sha256.clone(),
            bytes: self.bytes,
            key: self.key.clone(),
        }
    }
}

/// One authorised read. Hash knowledge is not possession — the
/// per-submitter cache index is the boundary — so [`HostStore::get`]
/// takes this, never a bare object, and there is no general
/// constructor: a cache hit already judged for this submitter, or a
/// verified promotion whose bytes the coordinator observed. A plan is
/// deliberately not one — it names a hash the worker has not yet proved
/// it holds, so reading by it would hand back someone else's object. A
/// wiring slice that records large job artifacts adds its constructor
/// beside these, checking the job record's owner; it does not get a
/// hash-shaped door.
#[derive(Debug, PartialEq)]
pub struct AuthorisedRead {
    object: StoreObject,
}

impl AuthorisedRead {
    /// One large output of a cache entry [`cache_hit`] serves to
    /// `submitter` for `job`, now: the index check runs here, so a fetch
    /// cannot skip it by forgetting to ask.
    pub fn for_cache_hit(
        job: &JobManifest,
        submitter: &str,
        policy: &VerificationPolicy,
        entry: &CacheEntry,
        path: &str,
        now_ms: u64,
    ) -> Result<Self, String> {
        cache_hit(job, submitter, policy, entry, now_ms)?;
        let out = entry
            .result
            .outputs
            .iter()
            .find(|o| o.path == path)
            .ok_or_else(|| format!("host-store-not-in-entry: {path} is not in the cache entry"))?;
        if out.storage.kind != "cas" {
            return Err(format!(
                "host-store-not-large: {path} is inline and stays a coordinator blob"
            ));
        }
        Ok(Self {
            object: StoreObject::new(&out.sha256, out.bytes)?,
        })
    }
    /// One large file of a verified promotion: the coordinator observed
    /// these bytes, so reading them back proves nothing new.
    pub fn for_promotion(promotion: &Promotion, path: &str) -> Result<Self, String> {
        Ok(Self {
            object: UploadManifest::for_promotion(promotion, path)?.object(),
        })
    }
    /// The content this read authorises, exactly.
    pub fn object(&self) -> &StoreObject {
        &self.object
    }
}

/// What a plugin declares at handshake. No plugin or store name: a name
/// would end up in logs and records that must stay site-neutral, and
/// farmd acts on limits and verbs, not brands. `max_object_bytes` is
/// the store's real whole-object ceiling, measured by whoever maintains
/// the plugin; farmd refuses an oversized object before spawning a
/// transfer that can only fail part-way.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostStoreManifest {
    schema: String,
    max_object_bytes: u64,
    put: bool,
    get: bool,
}

impl HostStoreManifest {
    /// Declare limits and verbs, or refuse them by name. Put is the
    /// point of the boundary; a get-less plugin is legitimate where the
    /// coordinator reads by another route, and says so here instead of
    /// failing at collect time.
    pub fn new(max_object_bytes: u64, put: bool, get: bool) -> Result<Self, String> {
        let m = Self {
            schema: HOST_STORE_PLUGIN_SCHEMA.to_string(),
            max_object_bytes,
            put,
            get,
        };
        m.validate()?;
        Ok(m)
    }
    /// Semantic validation of a handshake as received.
    pub fn validate(&self) -> Result<(), String> {
        if self.schema == HOST_STORE_PLUGIN_SCHEMA
            && (1..=1 << 55).contains(&self.max_object_bytes)
            && self.put
        {
            Ok(())
        } else {
            Err(format!(
                "bad-host-store-plugin: schema {:?} max_object_bytes {} put {} get {}",
                self.schema, self.max_object_bytes, self.put, self.get
            ))
        }
    }
    /// Whole-object ceiling, bytes.
    pub fn max_object_bytes(&self) -> u64 {
        self.max_object_bytes
    }
    /// Whether the plugin stores objects (always; validated).
    pub fn put(&self) -> bool {
        self.put
    }
    /// Whether the plugin also fetches them.
    pub fn get(&self) -> bool {
        self.get
    }
}

/// A plugin's answer: the content it acted on, echoed so farmd can
/// refuse a receipt for other bytes, and whether the object was already
/// there. `existed` may be true only when the stored length matches
/// (and the store's own checksum too, where it has one); farmd's
/// hash check on fetch is what catches a corrupt object either way.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StoreReceipt {
    schema: String,
    sha256: String,
    bytes: u64,
    existed: bool,
}

impl StoreReceipt {
    /// Whether the object was already stored. Dedup information:
    /// trusted and coordinator eyes only.
    pub fn existed(&self) -> bool {
        self.existed
    }
    fn check(&self, object: &StoreObject, verb: &str) -> Result<(), String> {
        if self.schema == HOST_STORE_RECEIPT_SCHEMA
            && self.sha256 == object.sha256
            && self.bytes == object.bytes
        {
            Ok(())
        } else {
            Err(format!(
                "host-store-receipt-mismatch: {verb} of {} bytes {} answered schema {:?} {} bytes {}",
                object.sha256, object.bytes, self.schema, self.sha256, self.bytes
            ))
        }
    }
}

/// Hash one regular file as it sits, refusing a symlink or anything
/// else: staging farmd hashes must be the file the plugin opens, not a
/// link a job planted at a credential or another attempt's output. The
/// length is judged from metadata before a byte is read, and again as
/// it reads, so an arbitrarily large or growing file costs a stat, not
/// a hash of however much someone landed.
fn hash_regular(path: &Path, object: &StoreObject, what: &str) -> Result<(String, u64), String> {
    let mismatch = |bytes: u64| {
        format!(
            "host-store-{what}-mismatch: {} is {bytes} bytes, want {} bytes {}",
            path.display(),
            object.bytes,
            object.sha256
        )
    };
    let m = std::fs::symlink_metadata(path)
        .map_err(|e| format!("host-store-staging: {}: {e}", path.display()))?;
    if !m.file_type().is_file() {
        return Err(format!(
            "host-store-staging: {} is not a regular file",
            path.display()
        ));
    }
    if m.len() != object.bytes {
        return Err(mismatch(m.len()));
    }
    let mut f = std::fs::File::open(path)
        .map_err(|e| format!("host-store-staging: {}: {e}", path.display()))?;
    let mut h = Sha256::new();
    let mut bytes = 0u64;
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = f
            .read(&mut buf)
            .map_err(|e| format!("host-store-staging: {}: {e}", path.display()))?;
        if n == 0 {
            break;
        }
        bytes += n as u64;
        if bytes > object.bytes {
            return Err(mismatch(bytes));
        }
        h.update(&buf[..n]);
    }
    Ok((hex(&h.finalize()), bytes))
}

fn check_file(path: &Path, object: &StoreObject, what: &str) -> Result<(), String> {
    let (sha256, bytes) = hash_regular(path, object, what)?;
    if sha256 == object.sha256 && bytes == object.bytes {
        Ok(())
    } else {
        Err(format!(
            "host-store-{what}-mismatch: {} is {bytes} bytes {sha256}, want {} bytes {}",
            path.display(),
            object.bytes,
            object.sha256
        ))
    }
}

fn absolute(path: &Path, what: &str) -> Result<(), String> {
    if path.is_absolute() && path.to_str().is_some() {
        Ok(())
    } else {
        Err(format!(
            "host-store-{what}: {} is not an absolute UTF-8 path",
            path.display()
        ))
    }
}

/// The unchecked transfers, sealed: a private supertrait, so no caller
/// outside this module can name it, implement it, or call a transfer
/// around the checks in [`HostStore::put`]/[`HostStore::get`]. A site
/// store arrives as a process plugin ([`CommandStore`]), never as an
/// in-process implementation with the checks as a comment.
mod transfer {
    use super::*;
    /// The two raw transfers and the handshake, for this module only.
    pub trait Transfer {
        /// Limits and verbs, from the handshake.
        fn handshake(&self) -> &HostStoreManifest;
        /// Store `source` under the manifest's key. The plugin must hash
        /// the source and publish nothing on a mismatch, treat an
        /// already-present object of the declared length as success,
        /// and never widen the key, list, or delete.
        fn put_object(
            &self,
            upload: &UploadManifest,
            source: &Path,
        ) -> Result<StoreReceipt, String>;
        /// Fetch `object` to `destination`, which does not exist yet.
        /// The plugin must abort the transfer the moment more than the
        /// exact declared `bytes` arrive: post-hoc rejection is not a
        /// quota, and a corrupt huge object must not fill staging
        /// before farmd hashes it.
        fn get_object(
            &self,
            object: &StoreObject,
            destination: &Path,
        ) -> Result<StoreReceipt, String>;
    }
}
use transfer::Transfer;

/// One host store, as farmd sees it: the checked [`Self::put`]/
/// [`Self::get`] and the handshake, nothing else. Every check that must
/// not differ by site lives here, and the raw transfers are sealed
/// behind a private supertrait rather than left public by convention.
pub trait HostStore: Transfer {
    /// Limits and verbs, from the handshake.
    fn manifest(&self) -> &HostStoreManifest {
        self.handshake()
    }

    /// Store one authorised upload, live at `now_ms` under the job's
    /// `current_generation`: liveness and ceiling first, staging
    /// re-hashed before the plugin runs, receipt checked.
    fn put(
        &self,
        upload: &UploadManifest,
        source: &Path,
        now_ms: u64,
        current_generation: u64,
    ) -> Result<StoreReceipt, String> {
        // Liveness where the bytes land, not only where the grant was
        // minted: a plan whose lease was lost, cancelled, or simply
        // expired stores nothing, however valid its content.
        if upload.generation != current_generation {
            return Err(format!(
                "stale-generation: upload for generation {}, current {current_generation}",
                upload.generation
            ));
        }
        if upload.expires_ms.is_some_and(|e| now_ms >= e) {
            return Err(format!(
                "host-store-upload-expired: expires {:?}, now {now_ms}",
                upload.expires_ms
            ));
        }
        let object = upload.object();
        absolute(source, "source")?;
        if object.bytes > self.manifest().max_object_bytes {
            return Err(format!(
                "host-store-too-large: {} bytes over the plugin ceiling {}",
                object.bytes,
                self.manifest().max_object_bytes
            ));
        }
        check_file(source, &object, "source")?;
        let receipt = self.put_object(upload, source)?;
        receipt.check(&object, "put")?;
        Ok(receipt)
    }

    /// Fetch into staging: the destination must not exist (a plugin
    /// must not be handed a path to overwrite), and what arrived is
    /// hashed and removed whole on any mismatch, so no caller can
    /// collect unverified bytes by forgetting to check an error path.
    fn get(&self, read: &AuthorisedRead, destination: &Path) -> Result<StoreReceipt, String> {
        let object = &read.object;
        absolute(destination, "destination")?;
        if !self.manifest().get {
            return Err("host-store-no-get: this plugin only stores".into());
        }
        if object.bytes > self.manifest().max_object_bytes {
            return Err(format!(
                "host-store-too-large: {} bytes over the plugin ceiling {}",
                object.bytes,
                self.manifest().max_object_bytes
            ));
        }
        if std::fs::symlink_metadata(destination).is_ok() {
            return Err(format!(
                "host-store-destination-exists: {}",
                destination.display()
            ));
        }
        let done = self.get_object(object, destination).and_then(|r| {
            r.check(object, "get")?;
            check_file(destination, object, "arrival")?;
            Ok(r)
        });
        if done.is_err() {
            // A file, a link, or nothing; a directory a plugin made is
            // left for the operator rather than removed recursively.
            let _ = std::fs::remove_file(destination);
        }
        done
    }
}

/// Drain a pipe whole, keeping only `cap` bytes: a flooding plugin
/// must neither block on a full pipe nor grow farmd's memory.
fn drain(mut r: impl Read + Send + 'static, cap: u64) -> std::sync::mpsc::Receiver<(Vec<u8>, u64)> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut kept = Vec::new();
        let mut total = 0u64;
        let mut buf = vec![0u8; 8192];
        loop {
            match r.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    total += n as u64;
                    let room = (cap as usize).saturating_sub(kept.len());
                    kept.extend_from_slice(&buf[..n.min(room)]);
                }
            }
        }
        let _ = tx.send((kept, total));
    });
    rx
}

fn run_plugin(
    argv: &[String],
    env: &BTreeMap<String, String>,
    timeout_ms: u64,
    verb: &str,
    request: &Value,
) -> Result<Value, String> {
    let mut cmd = Command::new(&argv[0]);
    cmd.args(&argv[1..])
        .arg(verb)
        .env_clear()
        .envs(env)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("host-store-plugin: spawn {}: {e}", argv[0]))?;
    let mut stdin = child.stdin.take().ok_or("host-store-plugin: no stdin")?;
    let body = serde_json::to_vec(request).map_err(|e| e.to_string())?;
    let writer = std::thread::spawn(move || {
        let _ = stdin.write_all(&body);
    });
    let out = drain(
        child.stdout.take().ok_or("host-store-plugin: no stdout")?,
        PLUGIN_STDOUT_CAP,
    );
    let err = drain(
        child.stderr.take().ok_or("host-store-plugin: no stderr")?,
        8192,
    );
    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Ok(None) => {
                // The whole group: a wrapper's store client must not
                // outlive the deadline farmd gave the transfer.
                let pid = i32::try_from(child.id()).unwrap_or(0);
                if pid > 1 {
                    unsafe { libc::kill(-pid, libc::SIGKILL) };
                }
                let _ = child.kill();
                let _ = child.wait();
                drop((writer, out, err)); // detached: a setsid descendant may hold a pipe
                return Err(format!(
                    "host-store-plugin-timeout: {verb} over {timeout_ms} ms, group killed"
                ));
            }
            Err(e) => return Err(format!("host-store-plugin: wait: {e}")),
        }
    };
    drop(writer);
    // The plugin exited; its pipes close now unless a descendant it
    // left behind holds one, which is a refusal, not a wait.
    let grace = Duration::from_millis(500);
    let (stdout, total) = out
        .recv_timeout(grace)
        .map_err(|_| format!("host-store-plugin: {verb} exited but left its stdout open"))?;
    let (stderr, _) = err.recv_timeout(grace).unwrap_or_default();
    if !status.success() {
        let why = clean_text(&String::from_utf8_lossy(&stderr));
        return Err(format!(
            "host-store-plugin: {verb} exited {status}: {}",
            truncate_str(why.trim(), 1024)
        ));
    }
    if total > PLUGIN_STDOUT_CAP {
        return Err(format!(
            "host-store-plugin: {verb} printed {total} bytes, cap {PLUGIN_STDOUT_CAP}"
        ));
    }
    serde_json::from_slice(&stdout)
        .map_err(|e| format!("host-store-plugin: {verb} stdout is not one JSON object: {e}"))
}

/// A host store behind an operator-configured process. No shell, an
/// absolute program, a cleared environment plus exactly what the
/// operator named (a plugin that needs host identity gets it from its
/// own configuration, never from farmd's environment by accident), the
/// verb as the final argument, one JSON request on stdin, one bounded
/// JSON answer on stdout, diagnostics on stderr, and a deadline after
/// which the whole process group is killed.
///
/// Requests (`farmd/host-store-request/v1`): `manifest` carries the
/// schema and verb alone and answers a [`HostStoreManifest`]; `put`
/// adds `manifest` (an [`UploadManifest`]) and an absolute `source`;
/// `get` adds `object` and an absolute `destination` that does not
/// exist. Both transfers answer a [`StoreReceipt`]. A `get` plugin must
/// abort the moment more than the exact declared `bytes` arrive, and a
/// `put` plugin must hash its source and publish nothing on a mismatch:
/// farmd's checks after the fact are not a quota on staging. A missing object,
/// a refused credential, and a store failure are a non-zero exit with
/// the reason on stderr — never a receipt, and never a partial success
/// farmd has to guess at.
#[derive(Debug)]
pub struct CommandStore {
    argv: Vec<String>,
    env: BTreeMap<String, String>,
    timeout_ms: u64,
    manifest: HostStoreManifest,
}

impl CommandStore {
    /// Validate operator configuration and run the handshake, so a
    /// missing, lying, or get-less plugin is known before a job's
    /// output depends on it. `argv` and `env` are worker or coordinator
    /// configuration only; nothing a submitter sends reaches them.
    pub fn connect(
        argv: Vec<String>,
        env: BTreeMap<String, String>,
        timeout_ms: u64,
    ) -> Result<Self, String> {
        let env_ok = env.iter().all(|(k, v)| {
            !k.is_empty()
                && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                && !v.contains('\0')
        });
        if argv.is_empty()
            || !Path::new(&argv[0]).is_absolute()
            || argv.iter().any(|a| a.contains('\0'))
            || !env_ok
            || !(100..=7 * 86_400_000).contains(&timeout_ms)
        {
            return Err(format!(
                "bad-host-store-config: argv {argv:?} env keys {:?} timeout_ms {timeout_ms}",
                env.keys().collect::<Vec<_>>()
            ));
        }
        // A handshake is not a transfer: it never inherits hours.
        let answer = run_plugin(
            &argv,
            &env,
            timeout_ms.min(30_000),
            "manifest",
            &json!({"schema": HOST_STORE_REQUEST_SCHEMA, "verb": "manifest"}),
        )?;
        let manifest: HostStoreManifest = serde_json::from_value(answer)
            .map_err(|e| format!("bad-host-store-plugin: handshake: {e}"))?;
        manifest.validate()?;
        Ok(Self {
            argv,
            env,
            timeout_ms,
            manifest,
        })
    }
    fn transfer(&self, verb: &str, request: Value) -> Result<StoreReceipt, String> {
        let answer = run_plugin(&self.argv, &self.env, self.timeout_ms, verb, &request)?;
        serde_json::from_value(answer)
            .map_err(|e| format!("host-store-plugin: {verb} receipt: {e}"))
    }
}

impl HostStore for CommandStore {}

impl Transfer for CommandStore {
    fn handshake(&self) -> &HostStoreManifest {
        &self.manifest
    }
    fn put_object(&self, upload: &UploadManifest, source: &Path) -> Result<StoreReceipt, String> {
        self.transfer(
            "put",
            json!({"schema": HOST_STORE_REQUEST_SCHEMA, "verb": "put",
                   "manifest": upload, "source": source}),
        )
    }
    fn get_object(&self, object: &StoreObject, destination: &Path) -> Result<StoreReceipt, String> {
        self.transfer(
            "get",
            json!({"schema": HOST_STORE_REQUEST_SCHEMA, "verb": "get",
                   "object": object, "destination": destination}),
        )
    }
}
