//! Who may write the content-addressed store, and how everyone else's
//! bytes get there (#3008 job-farm-prototype; design in
//! `ai_docs/plans/2026-12-13-farmd-scheduler-trait-quarantine.md`).
//!
//! Direct CAS writes are for trusted workers only. Content addressing
//! stops a writer storing wrong bytes under a hash *if every write is
//! hash-checked*, but a direct writer still gets a dedup existence oracle
//! (HEAD a chunk, learn whether someone has it), can fill the store with
//! valid garbage no job declared, and must hold a store credential worth
//! stealing from a box we do not trust.
//!
//! So every output of an untrusted attempt arrive as **one upload
//! under one capability**: the worker first declares the complete set of
//! files it produced, large and inline alike (path, SHA-256, size, execute bit) and the
//! exact bundle carrying them, and the coordinator issues at most one
//! capability per (job, generation), bounded by a single-upload quota on
//! files and bytes and by an expiry. The bundle goes to one
//! coordinator-chosen quarantine key by one presigned PUT, or streams
//! through the coordinator; either way the coordinator verifies what
//! actually arrived and promotes it itself, large files into the CAS
//! and inline ones into its blobs. There is no
//! per-file grant to mint repeatedly, no second capability for a file
//! the first declaration omitted, and no remint after a failure — the
//! remedy is a new attempt generation. Untrusted capacity therefore gets
//! no dedup (it uploads whole outputs) and no store credential; that
//! bandwidth, and an attempt lost to a failed upload, are the price of
//! the boundary, stated rather than optimised away. Inline outputs ride
//! the same bundle (each still capped at `BLOB_CAP`): a per-file inline
//! stream beside it would be a replayable route around the quota. Logs
//! are not outputs and keep their own fenced, capped route.
//!
//! This module is the pure contract — authorisation, the spent-attempt
//! ledger, and the one-upload state machine. Minting a presigned URL, the
//! bundle format, the store, persistence, and chunking on promotion are
//! the CAS slice, and it must not weaken the contract at the seams:
//!
//! - a presigned URL is not inherently single-use or size-bounded (most
//!   stores accept it again until expiry, at any length the signature
//!   does not cover), so presigning is allowed only where the store
//!   enforces the signed exact content length, a create-only condition,
//!   a single PUT with no multipart initiation, and can attest
//!   when it completed; a store that cannot
//!   enforce those gets the coordinator stream, which caps as it reads.
//!   Post-hoc rejection is not a quota: the bytes have already landed.
//! - the ledger entry is persisted, under the coordinator's lock, before
//!   the capability or plan is revealed, and kept as a tombstone until
//!   the job's retention ends; a crash or a concurrent request must not
//!   mint a second capability or re-plan an output. The seam is here:
//!   [`UploadLedger::snapshot`]/[`UploadLedger::restore`] for the
//!   tombstones and [`QuarantineUpload::record`]/
//!   [`UploadLedger::restore_upload`] for an in-flight upload,
//!   revalidated against the manifest declarations on restore and
//!   refused unless its tombstone is in the ledger. Records are the
//!   coordinator's own, never worker-supplied, which is why plans and
//!   capabilities themselves are not serialisable. Trusted plans are
//!   deliberately not restored: their tombstone survives, so a crash
//!   loses the attempt's remaining grant for that path rather than
//!   reopening it, and a new generation is the remedy.
//! - unpacking caps extracted bytes per file and in total as it reads,
//!   reports every entry, and refuses non-regular entries (symlinks,
//!   devices, directories as content) and traversal, so the files the
//!   coordinator compares here are all the files there were; promotion
//!   re-hashes the bundle as it copies, so bytes swapped after
//!   verification cannot ride the promotion.
//!
//! Verification proves the bytes received are the bytes claimed, not that
//! an untrusted worker computed them honestly. Result trust is quorum's
//! problem, separately.

use crate::manifest::{prefix_conflict, OutputDecl};
use crate::*;
use std::collections::BTreeSet;

/// Longest presigned quarantine grant, milliseconds. The coordinator mints
/// shorter when the declared size allows; a bundle too slow for this
/// streams through the coordinator instead of holding a long-lived URL.
pub const MAX_PRESIGNED_TTL_MS: u64 = 3_600_000;

/// Longest life of any other upload grant — a trusted direct or streamed
/// plan, or a coordinator-stream capability — milliseconds. A slow
/// bundle may need longer than a presigned URL should live, but no grant
/// outlives a day: an attempt still uploading then is a new attempt,
/// not a standing credential.
pub const MAX_UPLOAD_TTL_MS: u64 = 86_400_000;

/// A worker's trust, from its credential and the coordinator's enrollment
/// record — never from anything the worker sends.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Trust {
    /// Owned capacity: may be granted scoped direct CAS writes.
    Trusted,
    /// Donated or unowned capacity: one quarantined upload only.
    Untrusted,
}

/// The attempt a grant may be minted for, as the coordinator knows it.
///
/// The caller constructs this **only** from the authenticated credential
/// and the job's current, live lease record — job, fencing generation,
/// the worker holding that lease, and that worker's enrolled trust —
/// never from fields in a worker's request. Every intent is then checked
/// against it, so a worker naming another job, a stale generation, or
/// another worker is refused instead of believed. Liveness at mint time
/// is the caller's check (the lease renews on a far shorter clock than
/// an upload); the grant's own expiry and the generation check where the
/// bytes land bound what a lease lost mid-upload can still do.
#[derive(Debug, Clone, PartialEq)]
pub struct FencedAttempt {
    trust: Trust,
    job_id: String,
    generation: u64,
    worker: String,
}

impl FencedAttempt {
    /// Name the live attempt, refusing identities no record could hold.
    pub fn new(trust: Trust, job_id: &str, generation: u64, worker: &str) -> Result<Self, String> {
        if bad_identity(job_id, generation, worker) {
            return Err(format!(
                "bad-fenced-attempt: job {job_id:?} generation {generation} worker {worker:?}"
            ));
        }
        Ok(Self {
            trust,
            job_id: job_id.to_string(),
            generation,
            worker: worker.to_string(),
        })
    }
    /// The lease holder's enrolled trust.
    pub fn trust(&self) -> Trust {
        self.trust
    }
    /// The fenced generation.
    pub fn generation(&self) -> u64 {
        self.generation
    }
    fn check(&self, job_id: &str, generation: u64, worker: &str) -> Result<(), String> {
        if (job_id, generation, worker) == (&self.job_id, self.generation, &self.worker) {
            Ok(())
        } else {
            Err(format!(
                "upload-not-fenced: intent names {job_id} generation {generation} worker {worker}, the live lease is {} generation {} worker {}",
                self.job_id, self.generation, self.worker
            ))
        }
    }
}

/// What one attempt says it will upload as a single file: one declared
/// output, named by content before any grant is minted, so the grant can
/// bind the exact size and hash instead of a ceiling the worker explores.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UploadIntent {
    /// Job id.
    pub job_id: String,
    /// Fencing generation of the attempt that produced it.
    pub generation: u64,
    /// Worker identity, from its credential.
    pub worker: String,
    /// Declared relative output path.
    pub path: String,
    /// Whole-content SHA-256.
    pub sha256: String,
    /// Whole-content size, bytes.
    pub bytes: u64,
}

/// The per-file route a caller asks for. Asking is not getting:
/// [`plan_upload`] decides, and an untrusted output has no per-file
/// route at all — quarantined outputs go through
/// [`UploadLedger::issue`], all of them or none.
#[derive(Debug, Clone, PartialEq)]
pub enum RouteChoice {
    /// Scoped grants to write CAS chunks directly. Trusted only, and still
    /// per job, generation, and declared output — never a standing bucket
    /// credential.
    DirectCas,
    /// One trusted inline output streamed through the coordinator.
    CoordinatorStream,
}

/// An authorised per-file upload. Fields are private and [`plan_upload`]
/// is the only constructor, so an untrusted direct-CAS plan cannot be
/// built, only refused.
#[derive(Debug, PartialEq)]
pub struct UploadPlan {
    trust: Trust,
    intent: UploadIntent,
    issued_ms: u64,
    expires_ms: u64,
    direct_cas: bool,
}

impl UploadPlan {
    /// The trust this was authorised under.
    pub fn trust(&self) -> Trust {
        self.trust
    }
    /// The declared output and content it binds.
    pub fn intent(&self) -> &UploadIntent {
        &self.intent
    }
    /// When the coordinator authorised it, milliseconds.
    pub fn issued_ms(&self) -> u64 {
        self.issued_ms
    }
    /// Deadline for the bytes to land, milliseconds; where they land
    /// checks it, so an expired plan stores nothing.
    pub fn expires_ms(&self) -> u64 {
        self.expires_ms
    }
    /// `direct-cas` or `coordinator-stream`.
    pub fn route_name(&self) -> &'static str {
        if self.direct_cas {
            "direct-cas"
        } else {
            "coordinator-stream"
        }
    }
}

fn bad_identity(job: &str, generation: u64, worker: &str) -> bool {
    !safe_id(job) || !safe_id(worker) || generation == 0
}

fn check_expiry(what: &str, issued_ms: u64, expires_ms: u64, cap: u64) -> Result<(), String> {
    if expires_ms > issued_ms && expires_ms - issued_ms <= cap {
        Ok(())
    } else {
        Err(format!(
            "bad-{what}-expiry: issued {issued_ms}, expires {expires_ms}, ceiling {cap} ms"
        ))
    }
}

/// Authorise one per-file upload, or refuse it by name: trusted direct
/// CAS for a large output, a coordinator stream for an inline one.
///
/// Trusted is not unbounded. The intent must name the fenced attempt
/// exactly, the ledger spends (job, generation, path) on the first
/// plan — so a compromised trusted worker cannot re-plan one output
/// under unlimited distinct hashes, fill the store, or probe dedup a
/// hash at a time — an attempt that had a quarantined capability gets
/// no per-file plan (and the reverse), and the plan expires within
/// [`MAX_UPLOAD_TTL_MS`], checked again where the bytes land. One plan
/// per declared output bounds a generation to its declarations; a
/// refused declaration spends nothing, and the remedy for a spent path
/// is a new attempt.
///
/// `decl` is the job manifest's declaration for `intent.path`; a path the
/// job never declared and a size over its ceiling refuse here. A large
/// output must declare `max_bytes` to go direct — there is no default
/// ceiling to inherit — and an inline output is capped at `BLOB_CAP`
/// whether or not a ceiling was declared, so the stream route is not an
/// unquota'd side door. An untrusted output, or a large one, asked to
/// stream refuses towards the one-upload capability instead of becoming
/// a second route. Persist the ledger snapshot before revealing the plan.
pub fn plan_upload(
    ledger: &mut UploadLedger,
    attempt: &FencedAttempt,
    decl: &OutputDecl,
    intent: UploadIntent,
    choice: RouteChoice,
    now_ms: u64,
    expires_ms: u64,
) -> Result<UploadPlan, String> {
    let trust = attempt.trust;
    if bad_identity(&intent.job_id, intent.generation, &intent.worker)
        || !safe_output(&intent.path)
        || !sha256_id(&intent.sha256)
        || intent.bytes > 1 << 55
    {
        return Err(format!(
            "bad-upload-intent: job {:?} generation {} worker {:?} path {:?} bytes {}",
            intent.job_id, intent.generation, intent.worker, intent.path, intent.bytes
        ));
    }
    attempt.check(&intent.job_id, intent.generation, &intent.worker)?;
    check_expiry("upload", now_ms, expires_ms, MAX_UPLOAD_TTL_MS)?;
    if decl.path != intent.path {
        return Err(format!(
            "upload-not-declared: {:?} against declaration {:?}",
            intent.path, decl.path
        ));
    }
    let ceiling = match (decl.large, decl.max_bytes) {
        (true, None) => {
            return Err(format!(
                "upload-no-ceiling: {} is large with no declared max_bytes; a direct write inherits no default ceiling",
                intent.path
            ))
        }
        (true, Some(m)) => m,
        (false, m) => m.unwrap_or(BLOB_CAP).min(BLOB_CAP),
    };
    if intent.bytes > ceiling {
        return Err(format!(
            "upload-over-ceiling: {} is {} bytes, ceiling {ceiling}",
            intent.path, intent.bytes
        ));
    }
    let direct_cas = match choice {
        RouteChoice::DirectCas => {
            if trust == Trust::Untrusted {
                return Err(format!(
                    "untrusted-direct-cas: {} gets one quarantined upload per attempt, never a CAS write",
                    intent.worker
                ));
            }
            if !decl.large {
                return Err(format!(
                    "upload-not-large: {} is inline and streams through the coordinator",
                    intent.path
                ));
            }
            true
        }
        RouteChoice::CoordinatorStream => {
            if decl.large || trust == Trust::Untrusted {
                return Err(format!(
                    "upload-needs-capability: {} rides the attempt's one quarantined upload, not a per-file stream",
                    intent.path
                ));
            }
            false
        }
    };
    let key = (
        intent.job_id.clone(),
        intent.generation,
        intent.path.clone(),
    );
    if ledger.spent(&intent.job_id, intent.generation) || ledger.planned.contains(&key) {
        return Err(format!(
            "one-upload: {} generation {} path {} already had its plan or its one capability; a re-plan under another hash is refused, a new attempt is the remedy",
            intent.job_id, intent.generation, intent.path
        ));
    }
    ledger.planned.insert(key);
    Ok(UploadPlan {
        trust,
        intent,
        issued_ms: now_ms,
        expires_ms,
        direct_cas,
    })
}

/// The single-upload quota: coordinator policy for one attempt's one
/// quarantined upload, explicit because there is no safe default to
/// inherit. `max_bytes` bounds the bundle as received and the extracted
/// files in total — each, so framing cannot smuggle bytes past a
/// files-only cap and compression cannot expand past a bundle-only one;
/// policy that wants a given output set admitted sizes it with the
/// bundle's framing included. Per-file declaration ceilings still apply
/// underneath it.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UploadQuota {
    /// Most bytes in the bundle, and most extracted bytes in total.
    pub max_bytes: u64,
    /// Most files in the bundle, at most the 80 outputs a manifest declares.
    pub max_files: u32,
}

/// One file in the one upload, declared before the capability exists.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UploadFile {
    /// Declared relative output path.
    pub path: String,
    /// Whole-content SHA-256.
    pub sha256: String,
    /// Whole-content size, bytes.
    pub bytes: u64,
    /// Any execute bit set, as the result manifest records it; bound here
    /// so promotion cannot be handed a mode the declaration never named.
    pub executable: bool,
}

/// The complete produced-output set of one attempt and the exact bundle
/// carrying it, declared up front. Complete is the contract: an
/// output left out is missing, not uploadable later under this
/// generation, and whether a required output may be missing is the
/// result manifest's judgement, not the capability's.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OneUploadIntent {
    /// Job id.
    pub job_id: String,
    /// Fencing generation of the attempt that produced it.
    pub generation: u64,
    /// Worker identity, from its credential.
    pub worker: String,
    /// Every produced file, sorted by path, each path once.
    pub files: Vec<UploadFile>,
    /// Bundle SHA-256, as it will be received.
    pub bundle_sha256: String,
    /// Bundle size, bytes: the exact length a presigned PUT signs and a
    /// coordinator stream caps at.
    pub bundle_bytes: u64,
}

/// How the one upload travels. Both forms expire: a capability with no
/// deadline is a standing grant, however narrow.
#[derive(Debug, Clone, PartialEq)]
pub enum CapabilityRoute {
    /// One presigned PUT into quarantine: no read, list, delete, second
    /// key, or multipart initiation rides it.
    PresignedQuarantine {
        /// Coordinator-minted upload id, at least 128 bits of lowercase
        /// hex. Random, not derived from the content: a content-derived
        /// key is a dedup oracle and a squatting target.
        upload_id: String,
        /// Deadline for the completed arrival, coordinator-clock
        /// milliseconds, at most [`MAX_PRESIGNED_TTL_MS`] out.
        expires_ms: u64,
    },
    /// The bundle streamed through the coordinator into its staging,
    /// capped and hashed as it reads. Authenticated and session-bound,
    /// so it may outlive the presigned cap, never [`MAX_UPLOAD_TTL_MS`].
    CoordinatorStream {
        /// Deadline for the completed arrival, milliseconds, at most
        /// [`MAX_UPLOAD_TTL_MS`] out.
        expires_ms: u64,
    },
}

/// The one capability an attempt gets. Only [`UploadLedger::issue`]
/// constructs one, so issuing it and spending the attempt are one act.
#[derive(Debug, PartialEq)]
pub struct OneUploadCapability {
    trust: Trust,
    intent: OneUploadIntent,
    /// The declarations it was issued under, carried so promotion is
    /// judged against them, not a declaration supplied later.
    decls: Vec<OutputDecl>,
    quota: UploadQuota,
    issued_ms: u64,
    expires_ms: u64,
    quarantine_key: Option<String>,
}

impl OneUploadCapability {
    /// The trust this was issued under.
    pub fn trust(&self) -> Trust {
        self.trust
    }
    /// The files and bundle it binds, exactly.
    pub fn intent(&self) -> &OneUploadIntent {
        &self.intent
    }
    /// The single-upload quota it was issued under.
    pub fn quota(&self) -> UploadQuota {
        self.quota
    }
    /// When the coordinator issued it, milliseconds.
    pub fn issued_ms(&self) -> u64 {
        self.issued_ms
    }
    /// Deadline for the completed arrival, milliseconds; an arrival at
    /// or after it is refused.
    pub fn expires_ms(&self) -> u64 {
        self.expires_ms
    }
    /// `presigned-quarantine` or `coordinator-stream`.
    pub fn route_name(&self) -> &'static str {
        if self.quarantine_key.is_some() {
            "presigned-quarantine"
        } else {
            "coordinator-stream"
        }
    }
    /// The one quarantine object key a presigned capability may PUT.
    pub fn quarantine_key(&self) -> Option<&str> {
        self.quarantine_key.as_deref()
    }
}

/// Which attempts have had their one capability, and which outputs a
/// trusted attempt has already planned. Capabilities are keyed by (job,
/// generation) alone — not worker, route, or upload id — so no new id,
/// route switch, or re-enrolled identity reopens an attempt; plans add
/// the path, one per declared output, and the two kinds exclude each
/// other for a generation. A refused declaration spends nothing (no
/// grant existed to replay); an issued one spends its key whatever
/// happens next, including expiry and rejection.
#[derive(Debug, Default)]
pub struct UploadLedger {
    spent: BTreeSet<(String, u64)>,
    planned: BTreeSet<(String, u64, String)>,
}

/// The ledger's tombstones as the coordinator persists them. Its own
/// record, never a worker's; [`UploadLedger::restore`] revalidates it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UploadLedgerSnapshot {
    spent: Vec<(String, u64)>,
    planned: Vec<(String, u64, String)>,
}

/// One in-flight quarantined upload as the coordinator persists it:
/// intent, quota, route, times, and state, without the declarations —
/// [`UploadLedger::restore_upload`] takes those from the manifest again,
/// so a record cannot widen its own declarations.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QuarantineUploadRecord {
    trust: Trust,
    intent: OneUploadIntent,
    quota: UploadQuota,
    issued_ms: u64,
    expires_ms: u64,
    quarantine_key: Option<String>,
    state: String,
}

impl UploadLedger {
    /// An empty ledger; the wiring slice restores the persisted one.
    pub fn new() -> Self {
        Self::default()
    }
    /// Whether an attempt has already had its capability.
    pub fn spent(&self, job_id: &str, generation: u64) -> bool {
        self.spent.contains(&(job_id.to_string(), generation))
    }
    /// The tombstones to persist, under the coordinator's lock, before
    /// any grant they cover is revealed.
    pub fn snapshot(&self) -> UploadLedgerSnapshot {
        UploadLedgerSnapshot {
            spent: self.spent.iter().cloned().collect(),
            planned: self.planned.iter().cloned().collect(),
        }
    }
    /// Restore persisted tombstones, refusing a record no ledger could
    /// have written: bad identities or paths, repeats, or a generation
    /// holding both a capability and a plan.
    pub fn restore(s: UploadLedgerSnapshot) -> Result<Self, String> {
        let ledger = Self {
            spent: s.spent.iter().cloned().collect(),
            planned: s.planned.iter().cloned().collect(),
        };
        if ledger.spent.len() != s.spent.len()
            || ledger.planned.len() != s.planned.len()
            || s.spent.iter().any(|(j, g)| !safe_id(j) || *g == 0)
            || s.planned
                .iter()
                .any(|(j, g, p)| !safe_id(j) || *g == 0 || !safe_output(p) || ledger.spent(j, *g))
        {
            return Err(format!(
                "bad-upload-ledger: {} spent attempt(s), {} planned output(s)",
                s.spent.len(),
                s.planned.len()
            ));
        }
        Ok(ledger)
    }
    /// Restore one in-flight upload from the coordinator's record,
    /// revalidated whole against the manifest's `decls` — the same
    /// checks as issuing, run on a scratch ledger — and only where this
    /// ledger already holds the attempt's tombstone, so a record alone
    /// resurrects nothing and an intent outside the manifest refuses.
    pub fn restore_upload(
        &self,
        record: QuarantineUploadRecord,
        decls: &[OutputDecl],
    ) -> Result<QuarantineUpload, String> {
        let i = &record.intent;
        if !self.spent(&i.job_id, i.generation) {
            return Err(format!(
                "bad-upload-record: {} generation {} has no tombstone in the ledger",
                i.job_id, i.generation
            ));
        }
        let route = match &record.quarantine_key {
            Some(key) => CapabilityRoute::PresignedQuarantine {
                upload_id: key
                    .strip_prefix(&format!("quarantine/{}/{}/", i.job_id, i.generation))
                    .unwrap_or_default()
                    .to_string(),
                expires_ms: record.expires_ms,
            },
            None => CapabilityRoute::CoordinatorStream {
                expires_ms: record.expires_ms,
            },
        };
        // The record's own identity, not a live lease: issuing checks it
        // against the intent, and the tombstone above is the authority.
        let attempt = FencedAttempt {
            trust: record.trust,
            job_id: i.job_id.clone(),
            generation: i.generation,
            worker: i.worker.clone(),
        };
        let mut up = Self::new().issue(
            &attempt,
            decls,
            record.intent,
            record.quota,
            route,
            record.issued_ms,
        )?;
        up.state = match record.state.as_str() {
            "issued" => "issued",
            "verified" => "verified",
            "rejected" => "rejected",
            "promoted" => "promoted",
            s => return Err(format!("bad-upload-record: state {s:?}")),
        };
        Ok(up)
    }

    /// Issue an attempt's one quarantined-upload capability, or refuse it
    /// by name. `decls` is the job manifest's whole output list, so
    /// undeclared and duplicate paths refuse here rather than at
    /// promotion, and the quota is checked against the declaration before
    /// any URL exists: files, bundle bytes, and extracted bytes. The
    /// intent must name the fenced attempt exactly, and a generation
    /// that already planned a per-file upload gets no capability.
    /// Persist the ledger snapshot and the upload record before revealing
    /// the capability.
    pub fn issue(
        &mut self,
        attempt: &FencedAttempt,
        decls: &[OutputDecl],
        intent: OneUploadIntent,
        quota: UploadQuota,
        route: CapabilityRoute,
        now_ms: u64,
    ) -> Result<QuarantineUpload, String> {
        let sorted = intent.files.windows(2).all(|w| w[0].path < w[1].path);
        if bad_identity(&intent.job_id, intent.generation, &intent.worker)
            || intent.files.is_empty()
            || !sorted
            || !sha256_id(&intent.bundle_sha256)
            || intent.bundle_bytes == 0
            || intent.bundle_bytes > 1 << 55
            || intent
                .files
                .iter()
                .any(|f| !safe_output(&f.path) || !sha256_id(&f.sha256) || f.bytes > 1 << 55)
        {
            return Err(format!(
                "bad-upload-intent: job {:?} generation {} worker {:?} files {} bundle {} bytes",
                intent.job_id,
                intent.generation,
                intent.worker,
                intent.files.len(),
                intent.bundle_bytes
            ));
        }
        attempt.check(&intent.job_id, intent.generation, &intent.worker)?;
        if self.spent(&intent.job_id, intent.generation)
            || self
                .planned
                .iter()
                .any(|(j, g, _)| (j, *g) == (&intent.job_id, intent.generation))
        {
            return Err(format!(
                "one-upload: {} generation {} already had its one capability or a per-file plan; a replay, remint, or route switch is refused, a new attempt is the remedy",
                intent.job_id, intent.generation
            ));
        }
        if quota.max_bytes == 0 || quota.max_bytes > 1 << 55 || !(1..=80).contains(&quota.max_files)
        {
            return Err(format!(
                "bad-upload-quota: {} bytes, {} files",
                quota.max_bytes, quota.max_files
            ));
        }
        let mut declared: BTreeMap<&str, &OutputDecl> = BTreeMap::new();
        for d in decls {
            if declared.insert(&d.path, d).is_some() {
                return Err(format!(
                    "bad-upload-declarations: {:?} declared twice",
                    d.path
                ));
            }
        }
        if prefix_conflict(decls.iter().map(|d| d.path.as_str())) {
            return Err(
                "bad-upload-declarations: a file and its own child are both declared".into(),
            );
        }
        for f in &intent.files {
            let Some(d) = declared.get(f.path.as_str()) else {
                return Err(format!("upload-not-declared: {:?}", f.path));
            };
            let ceiling = d.max_bytes.unwrap_or(u64::MAX);
            let ceiling = if d.large {
                ceiling
            } else {
                ceiling.min(BLOB_CAP)
            };
            if f.bytes > ceiling {
                return Err(format!(
                    "upload-over-ceiling: {} is {} bytes, ceiling {ceiling}",
                    f.path, f.bytes
                ));
            }
        }
        let extracted: u128 = intent.files.iter().map(|f| f.bytes as u128).sum();
        if intent.files.len() > quota.max_files as usize
            || intent.bundle_bytes > quota.max_bytes
            || extracted > quota.max_bytes as u128
        {
            return Err(format!(
                "upload-over-quota: {} files, bundle {} bytes, extracted {extracted} bytes, quota {} files and {} bytes",
                intent.files.len(),
                intent.bundle_bytes,
                quota.max_files,
                quota.max_bytes
            ));
        }
        let (expires_ms, quarantine_key) = match route {
            CapabilityRoute::PresignedQuarantine {
                upload_id,
                expires_ms,
            } => {
                if !(32..=128).contains(&upload_id.len())
                    || !upload_id
                        .chars()
                        .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
                {
                    return Err(
                        "bad-upload-id: coordinator-minted, at least 128 bits of lowercase hex"
                            .into(),
                    );
                }
                check_expiry("presigned", now_ms, expires_ms, MAX_PRESIGNED_TTL_MS)?;
                let key = format!(
                    "quarantine/{}/{}/{upload_id}",
                    intent.job_id, intent.generation
                );
                (expires_ms, Some(key))
            }
            CapabilityRoute::CoordinatorStream { expires_ms } => {
                check_expiry("stream", now_ms, expires_ms, MAX_UPLOAD_TTL_MS)?;
                (expires_ms, None)
            }
        };
        self.spent
            .insert((intent.job_id.clone(), intent.generation));
        Ok(QuarantineUpload {
            capability: OneUploadCapability {
                trust: attempt.trust,
                intent,
                decls: decls.to_vec(),
                quota,
                issued_ms: now_ms,
                expires_ms,
                quarantine_key,
            },
            state: "issued",
        })
    }
}

/// What the coordinator itself observed arriving — hashed, counted, and
/// unpacked by it, never the worker's report of any of it.
#[derive(Debug, Clone, PartialEq)]
pub struct QuarantineArrival {
    /// The job's fenced generation now.
    pub current_generation: u64,
    /// When the arrival completed, coordinator clock: the store-recorded
    /// completion of the PUT, or the end of the stream. Not verification
    /// time, so an on-time bundle verified late still counts, and a late
    /// one cannot be laundered by verifying it promptly.
    pub arrived_ms: u64,
    /// Bundle SHA-256 as received.
    pub bundle_sha256: String,
    /// Bundle size as received, bytes.
    pub bundle_bytes: u64,
    /// Every entry unpacked, sorted by path with duplicates kept, so an
    /// extra, repeated, or altered file is a mismatch rather than a
    /// detail the comparison normalises away.
    pub files: Vec<UploadFile>,
}

/// One quarantined upload's state: issued, then exactly one arrival is
/// verified or terminally rejected, then a verified upload is promoted
/// once. A second arrival — a replayed URL, a re-stream, a worker
/// changing its mind — refuses whatever its bytes are. Not `Clone`: a
/// forked state machine is two arrivals with extra steps.
#[derive(Debug, PartialEq)]
pub struct QuarantineUpload {
    capability: OneUploadCapability,
    state: &'static str,
}

/// The coordinator's instruction to chunk or copy verified quarantine
/// bytes into the CAS. Only [`QuarantineUpload::promote`] constructs one,
/// so unverified bytes have no promotion to be acted on by accident.
#[derive(Debug, PartialEq)]
pub struct Promotion {
    intent: OneUploadIntent,
    decls: Vec<OutputDecl>,
    quarantine_key: Option<String>,
}

impl Promotion {
    /// The verified upload: job, generation, every file, and the bundle
    /// hash promotion re-checks as it copies.
    pub fn intent(&self) -> &OneUploadIntent {
        &self.intent
    }
    /// The declarations the capability was issued under.
    pub fn declarations(&self) -> &[OutputDecl] {
        &self.decls
    }
    /// Source quarantine key, for a presigned upload; a streamed bundle is
    /// already in coordinator staging.
    pub fn quarantine_key(&self) -> Option<&str> {
        self.quarantine_key.as_deref()
    }
}

impl QuarantineUpload {
    /// `issued`, `verified`, `rejected`, or `promoted`.
    pub fn state(&self) -> &'static str {
        self.state
    }
    /// The capability this upload rides, for minting or streaming it.
    pub fn capability(&self) -> &OneUploadCapability {
        &self.capability
    }
    /// The record to persist beside the ledger snapshot, and again on
    /// every state change, so a restart restores this upload or none.
    pub fn record(&self) -> QuarantineUploadRecord {
        let c = &self.capability;
        QuarantineUploadRecord {
            trust: c.trust,
            intent: c.intent.clone(),
            quota: c.quota,
            issued_ms: c.issued_ms,
            expires_ms: c.expires_ms,
            quarantine_key: c.quarantine_key.clone(),
            state: self.state.to_string(),
        }
    }
    /// Record the one arrival. Expiry, fencing, the bundle, and the
    /// unpacked files must all match the capability exactly; any mismatch
    /// rejects terminally, because the capability named exact content, so
    /// different bytes are a different upload, not a fix-up. The quota
    /// needs no second check here: it bound the declaration, and an
    /// arrival that is not the declaration is rejected whole.
    pub fn receive(&mut self, a: QuarantineArrival) -> Result<(), String> {
        let c = &self.capability;
        if self.state != "issued" {
            return Err(format!(
                "one-upload: {} generation {} is already {}, a second arrival is refused",
                c.intent.job_id, c.intent.generation, self.state
            ));
        }
        let bad = if a.current_generation != c.intent.generation {
            Some(format!(
                "stale-generation: upload for generation {}, current {}",
                c.intent.generation, a.current_generation
            ))
        } else if a.arrived_ms < c.issued_ms || a.arrived_ms >= c.expires_ms {
            Some(format!(
                "upload-not-live: issued {}, expires {}, arrived {}",
                c.issued_ms, c.expires_ms, a.arrived_ms
            ))
        } else if a.bundle_bytes != c.intent.bundle_bytes
            || a.bundle_sha256 != c.intent.bundle_sha256
        {
            Some(format!(
                "quarantine-bundle-mismatch: declared {} bytes {}, arrived {} bytes {}",
                c.intent.bundle_bytes, c.intent.bundle_sha256, a.bundle_bytes, a.bundle_sha256
            ))
        } else if a.files != c.intent.files {
            Some(format!(
                "quarantine-files-mismatch: declared {} files, unpacked {}",
                c.intent.files.len(),
                a.files.len()
            ))
        } else {
            None
        };
        match bad {
            Some(e) => {
                self.state = "rejected";
                Err(e)
            }
            None => {
                self.state = "verified";
                Ok(())
            }
        }
    }
    /// Promote verified bytes, once. The CAS slice re-hashes the bundle as
    /// it chunks large files into the CAS and copies inline ones to its
    /// blobs (against the manifest's declarations), records the artifacts
    /// against the job, and deletes the quarantine object; a crash between
    /// those is its idempotency to design, with the content hashes as the
    /// keys that make a repeat safe. The ledger tombstone stays either way.
    pub fn promote(&mut self) -> Result<Promotion, String> {
        if self.state != "verified" {
            return Err(format!(
                "not-verified: {} generation {} is {}, only a verified upload promotes",
                self.capability.intent.job_id, self.capability.intent.generation, self.state
            ));
        }
        self.state = "promoted";
        Ok(Promotion {
            intent: self.capability.intent.clone(),
            decls: self.capability.decls.clone(),
            quarantine_key: self.capability.quarantine_key.clone(),
        })
    }
}
