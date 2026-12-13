//! Who may write the content-addressed store, and how everyone else's
//! bytes get there (#3008 job-farm-prototype; design in
//! `ai_docs/plans/2026-12-13-farmd-scheduler-trait-quarantine.md`).
//!
//! Direct CAS writes are for trusted workers only. Content addressing
//! stops a writer storing wrong bytes under a hash *if every write is
//! hash-checked*, but a direct writer still gets a dedup existence oracle
//! (HEAD a chunk, learn whether someone has it), can fill the store with
//! valid garbage no job declared, and must hold a store credential worth
//! stealing from a box we do not trust. So an untrusted worker has exactly
//! two routes, both landing in quarantine rather than the CAS:
//!
//! - one presigned upload: a short-lived, coordinator-minted grant for a
//!   single PUT of one declared output to a coordinator-chosen quarantine
//!   key (never the content hash, never the path), bound to the job, the
//!   fenced attempt generation, and the exact bytes and SHA-256 the worker
//!   declared up front; or
//! - a stream through the coordinator, which hashes and caps as it reads.
//!
//! Either way the coordinator verifies what actually arrived and promotes
//! it into the CAS itself. Untrusted capacity therefore gets no dedup (it
//! uploads whole outputs) and no store credential; that bandwidth is the
//! price of the boundary, stated rather than optimised away.
//!
//! This module is the pure contract — authorisation and the one-upload
//! state machine. Minting a presigned URL, the store, and chunking on
//! promotion are the CAS slice. Two things that slice must not assume: a
//! presigned URL is not inherently single-use (most stores accept it again
//! until expiry), so "one upload" is this state machine plus a unique key
//! and, where the store has it, a create-only condition — never a property
//! claimed for the URL; and verification here proves the bytes received
//! are the bytes claimed, not that an untrusted worker computed them
//! honestly. Result trust is quorum's problem, separately.
//!
//! Plans are not serialisable on purpose: a deserialised plan would bypass
//! [`plan_upload`], which is the only constructor. A persisted grant stores
//! its intent, route, issue time, and state, and is rebuilt through
//! [`plan_upload`] against that issue time.

use crate::manifest::OutputDecl;
use crate::*;

/// Longest presigned quarantine grant, milliseconds. The coordinator mints
/// shorter when the declared size allows; an output too slow for this
/// streams through the coordinator instead of holding a long-lived URL.
pub const MAX_PRESIGNED_TTL_MS: u64 = 3_600_000;

/// A worker's trust, from its credential and the coordinator's enrollment
/// record — never from anything the worker sends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trust {
    /// Owned capacity: may be granted scoped direct CAS writes.
    Trusted,
    /// Donated or unowned capacity: quarantine or coordinator stream only.
    Untrusted,
}

/// What one attempt says it will upload: one declared output, named by
/// content before any grant is minted, so the grant can bind the exact
/// size and hash instead of a ceiling the worker then explores.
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

/// The route a caller asks for. Asking is not getting: [`plan_upload`]
/// decides, and only it constructs the authorised plan.
#[derive(Debug, Clone, PartialEq)]
pub enum RouteChoice {
    /// Scoped grants to write CAS chunks directly. Trusted only, and still
    /// per job, generation, and declared output — never a standing bucket
    /// credential.
    DirectCas,
    /// One presigned PUT into quarantine.
    PresignedQuarantine {
        /// Coordinator-minted upload id, at least 128 bits of lowercase
        /// hex. Random, not derived from the content: a content-derived
        /// key is a dedup oracle and a squatting target.
        upload_id: String,
        /// Grant expiry, coordinator-clock milliseconds.
        expires_ms: u64,
    },
    /// Bytes streamed through the coordinator into its staging.
    CoordinatorStream,
}

#[derive(Debug, Clone, PartialEq)]
enum Route {
    DirectCas,
    Presigned { key: String, expires_ms: u64 },
    Stream,
}

/// An authorised upload. Fields are private and [`plan_upload`] is the
/// only constructor, so an untrusted direct-CAS plan cannot be built,
/// only refused.
#[derive(Debug, Clone, PartialEq)]
pub struct UploadPlan {
    trust: Trust,
    intent: UploadIntent,
    issued_ms: u64,
    route: Route,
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
    /// `direct-cas`, `presigned-quarantine`, or `coordinator-stream`.
    pub fn route_name(&self) -> &'static str {
        match self.route {
            Route::DirectCas => "direct-cas",
            Route::Presigned { .. } => "presigned-quarantine",
            Route::Stream => "coordinator-stream",
        }
    }
    /// The quarantine object key a presigned grant may PUT, and nothing
    /// else: no read, list, delete, or second key rides the grant.
    pub fn quarantine_key(&self) -> Option<&str> {
        match &self.route {
            Route::Presigned { key, .. } => Some(key),
            _ => None,
        }
    }
    /// Presigned grant expiry, milliseconds.
    pub fn expires_ms(&self) -> Option<u64> {
        match self.route {
            Route::Presigned { expires_ms, .. } => Some(expires_ms),
            _ => None,
        }
    }
}

/// Authorise one upload of a declared output, or refuse it by name.
///
/// `decl` is the job manifest's declaration for `intent.path`; a path the
/// job never declared, a size over its ceiling, and a stale shape all
/// refuse here rather than at promotion. Direct CAS and presigned routes
/// are for large (CAS) outputs; an inline output streams through the
/// coordinator whoever produced it.
pub fn plan_upload(
    trust: Trust,
    decl: &OutputDecl,
    intent: UploadIntent,
    choice: RouteChoice,
    now_ms: u64,
) -> Result<UploadPlan, String> {
    if !safe_id(&intent.job_id)
        || !safe_id(&intent.worker)
        || intent.generation == 0
        || !safe_output(&intent.path)
        || !sha256_id(&intent.sha256)
        || intent.bytes > 1 << 55
    {
        return Err(format!(
            "bad-upload-intent: job {:?} generation {} worker {:?} path {:?} bytes {}",
            intent.job_id, intent.generation, intent.worker, intent.path, intent.bytes
        ));
    }
    if decl.path != intent.path {
        return Err(format!(
            "upload-not-declared: {:?} against declaration {:?}",
            intent.path, decl.path
        ));
    }
    if decl.max_bytes.is_some_and(|m| intent.bytes > m) {
        return Err(format!(
            "upload-over-ceiling: {} is {} bytes, ceiling {:?}",
            intent.path, intent.bytes, decl.max_bytes
        ));
    }
    let route = match choice {
        RouteChoice::DirectCas => {
            if trust == Trust::Untrusted {
                return Err(format!(
                    "untrusted-direct-cas: {} may presign one quarantine upload or stream through the coordinator, never write the CAS",
                    intent.worker
                ));
            }
            if !decl.large {
                return Err(format!(
                    "upload-not-large: {} is inline and streams through the coordinator",
                    intent.path
                ));
            }
            Route::DirectCas
        }
        RouteChoice::PresignedQuarantine {
            upload_id,
            expires_ms,
        } => {
            if !decl.large {
                return Err(format!(
                    "upload-not-large: {} is inline and streams through the coordinator",
                    intent.path
                ));
            }
            if upload_id.len() < 32
                || upload_id.len() > 128
                || !upload_id
                    .chars()
                    .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
            {
                return Err(
                    "bad-upload-id: coordinator-minted, at least 128 bits of lowercase hex".into(),
                );
            }
            if expires_ms <= now_ms || expires_ms - now_ms > MAX_PRESIGNED_TTL_MS {
                return Err(format!(
                    "bad-presigned-expiry: issued {now_ms}, expires {expires_ms}, ceiling {MAX_PRESIGNED_TTL_MS} ms"
                ));
            }
            Route::Presigned {
                key: format!(
                    "quarantine/{}/{}/{upload_id}",
                    intent.job_id, intent.generation
                ),
                expires_ms,
            }
        }
        RouteChoice::CoordinatorStream => Route::Stream,
    };
    Ok(UploadPlan {
        trust,
        intent,
        issued_ms: now_ms,
        route,
    })
}

/// One quarantined upload's state: issued, then exactly one arrival is
/// verified or rejected, then a verified upload is promoted once. A second
/// arrival — a replayed URL, a re-stream, a worker changing its mind —
/// refuses whatever its bytes are; a new grant is a coordinator decision,
/// under the attempt's fencing, not a worker retry.
#[derive(Debug, Clone, PartialEq)]
pub struct QuarantineUpload {
    plan: UploadPlan,
    state: &'static str,
}

/// The coordinator's instruction to chunk or copy verified quarantine
/// bytes into the CAS. Only [`QuarantineUpload::promote`] constructs one,
/// so unverified bytes have no promotion to be acted on by accident.
#[derive(Debug, Clone, PartialEq)]
pub struct Promotion {
    intent: UploadIntent,
    quarantine_key: Option<String>,
}

impl Promotion {
    /// The verified output: job, generation, path, content hash and size.
    pub fn intent(&self) -> &UploadIntent {
        &self.intent
    }
    /// Source quarantine key, for a presigned upload; a streamed upload is
    /// already in coordinator staging.
    pub fn quarantine_key(&self) -> Option<&str> {
        self.quarantine_key.as_deref()
    }
}

impl QuarantineUpload {
    /// Start tracking a presigned or streamed plan. A direct-CAS plan has
    /// no quarantine and refuses.
    pub fn new(plan: UploadPlan) -> Result<Self, String> {
        if plan.route == Route::DirectCas {
            return Err("not-quarantined: a direct-CAS upload has no quarantine state".into());
        }
        Ok(Self {
            plan,
            state: "issued",
        })
    }
    /// `issued`, `verified`, `rejected`, or `promoted`.
    pub fn state(&self) -> &'static str {
        self.state
    }
    /// The authorised plan.
    pub fn plan(&self) -> &UploadPlan {
        &self.plan
    }
    /// Record the one arrival. `current_generation` is the job's fenced
    /// generation now; `arrived_sha256` and `arrived_bytes` are what the
    /// coordinator itself hashed and counted (from the store object or the
    /// stream), never the worker's report of them. Any mismatch rejects
    /// terminally: the grant named exact content, so different bytes are
    /// a different upload, not a fix-up.
    pub fn receive(
        &mut self,
        current_generation: u64,
        arrived_sha256: &str,
        arrived_bytes: u64,
    ) -> Result<(), String> {
        if self.state != "issued" {
            return Err(format!(
                "one-upload: {} generation {} {} is already {}, a second arrival is refused",
                self.plan.intent.job_id,
                self.plan.intent.generation,
                self.plan.intent.path,
                self.state
            ));
        }
        let bad = if current_generation != self.plan.intent.generation {
            Some(format!(
                "stale-generation: upload for generation {}, current {current_generation}",
                self.plan.intent.generation
            ))
        } else if arrived_bytes != self.plan.intent.bytes {
            Some(format!(
                "quarantine-size-mismatch: declared {} bytes, arrived {arrived_bytes}",
                self.plan.intent.bytes
            ))
        } else if arrived_sha256 != self.plan.intent.sha256 {
            Some(format!(
                "quarantine-hash-mismatch: declared {}, arrived {arrived_sha256}",
                self.plan.intent.sha256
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
    /// Promote verified bytes, once. The CAS slice chunks or copies them,
    /// records the artifact manifest against the job, and deletes the
    /// quarantine object; a crash between those is its idempotency to
    /// design, with the content hash as the key that makes a repeat safe.
    pub fn promote(&mut self) -> Result<Promotion, String> {
        if self.state != "verified" {
            return Err(format!(
                "not-verified: {} {} is {}, only a verified upload promotes",
                self.plan.intent.job_id, self.plan.intent.path, self.state
            ));
        }
        self.state = "promoted";
        Ok(Promotion {
            intent: self.plan.intent.clone(),
            quarantine_key: self.plan.quarantine_key().map(str::to_string),
        })
    }
}
