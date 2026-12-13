//! Canonical, hash-addressed job manifests: the cache and verification
//! identity of a hermetic run (#3008 job-farm-prototype; design in
//! `ai_docs/plans/2026-12-13-farmd-hash-addressed-manifest.md`).
//!
//! Three records, three hashes. A worker's [`ProfileManifest`] (argv,
//! image digest, environment, executor, platform, sandbox recipe) never
//! leaves the worker; only its fingerprint is advertised, preserving the
//! rule that an advertisement never carries argv. The coordinator's
//! [`JobManifest`] binds that fingerprint to input content hashes,
//! resources, network mode, and declared outputs; its hash is the action
//! key. [`ResultManifest`] is what replicas must agree on: exit code and
//! output *content*, never the log (timings and pids) and never storage
//! shape (chunking is not content).
//!
//! Hashes are over a length-prefixed binary encoding, never over JSON:
//! JSON field order, escaping, and number spelling are serializer choices,
//! and a cache key must not change when a serializer does. Records may be
//! *stored* as JSON; they are validated, then re-encoded to be hashed.
//!
//! Nothing here is wired into scheduling yet. This module is the pure
//! contract — encoding, validation, cache-hit and quorum decisions — so
//! the wiring slices argue about leases and records, not identity.

use crate::*;
use std::collections::BTreeSet;

/// Profile manifest schema, and its hash domain.
pub const PROFILE_SCHEMA: &str = "farmd/profile-manifest/v1";
/// Job manifest schema, and its hash domain.
pub const JOB_MANIFEST_SCHEMA: &str = "farmd/job-manifest/v1";
/// Result manifest schema, and its hash domain.
pub const RESULT_SCHEMA: &str = "farmd/result-manifest/v1";

/// Network modes a manifest may name: the landed executor's
/// [`NETWORKS`], not a second list to drift from it. Only `none` is
/// ever cacheable: with a network the real inputs include whatever
/// answered, undeclared.
pub const MANIFEST_NETWORKS: [&str; 3] = NETWORKS;

// ---------------------------------------------------------------------------
// Canonical encoding: domain + NUL, then fields in the order each
// `canonical` method writes them. Integers big-endian fixed width, a
// boolean one byte, a string or byte string a u64 length then the bytes
// (UTF-8 as given, no normalisation), a SHA-256 its 32 raw bytes, a list
// a u64 count then its items, an option 0 or 1 then the value. Sets are
// sorted before encoding; argv order is meaning and is kept. No floats
// anywhere: CPU is millicores.
// ---------------------------------------------------------------------------

#[derive(Default)]
struct Enc(Vec<u8>);

impl Enc {
    fn domain(d: &str) -> Self {
        let mut e = Enc(d.as_bytes().to_vec());
        e.0.push(0);
        e
    }
    fn u64(&mut self, n: u64) -> &mut Self {
        self.0.extend_from_slice(&n.to_be_bytes());
        self
    }
    fn i64(&mut self, n: i64) -> &mut Self {
        self.0.extend_from_slice(&n.to_be_bytes());
        self
    }
    fn bool(&mut self, b: bool) -> &mut Self {
        self.0.push(u8::from(b));
        self
    }
    fn bytes(&mut self, b: &[u8]) -> &mut Self {
        self.u64(b.len() as u64);
        self.0.extend_from_slice(b);
        self
    }
    fn str(&mut self, s: &str) -> &mut Self {
        self.bytes(s.as_bytes())
    }
    /// A validated SHA-256 hex digest as its 32 raw bytes.
    fn hash(&mut self, s: &str) -> &mut Self {
        self.0
            .extend_from_slice(&unhex::<32>(s).expect("validated sha256"));
        self
    }
    fn count(&mut self, n: usize) -> &mut Self {
        self.u64(n as u64)
    }
}

fn unhex_any(s: &str) -> Vec<u8> {
    (0..s.len() / 2)
        .map(|i| u8::from_str_radix(&s[2 * i..2 * i + 2], 16).expect("validated hex"))
        .collect()
}

fn bad(what: impl std::fmt::Display) -> String {
    format!("bad-manifest: {what}")
}

fn distinct<T: Ord>(v: &[T]) -> bool {
    v.iter().collect::<BTreeSet<_>>().len() == v.len()
}

/// One explicit environment variable. Never a secret: it is hashed into a
/// fingerprint other machines see, and a hash of a low-entropy secret is
/// an oracle for it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EnvVar {
    /// `[A-Za-z_][A-Za-z0-9_]*`.
    pub key: String,
    /// Value, bounded, no NUL.
    pub value: String,
}

/// Everything about a worker profile that can change what a job computes.
/// Built and kept on the worker; [`Self::fingerprint`] is what travels.
///
/// Host profiles have no manifest: no image, ambient environment, ambient
/// toolchain and paths, so there is nothing honest to hash. They simply
/// never cache and never claim a verification replica.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProfileManifest {
    /// [`PROFILE_SCHEMA`].
    pub schema: String,
    /// Version of farmd's containment recipe (flags, mounts, fixed
    /// hostname/uid, mtime handling). Bump it whenever the recipe changes
    /// anything a job can observe; that is what keeps a runtime-flag fix
    /// from silently inheriting results produced without it.
    pub sandbox_version: u64,
    /// `podman` or `docker`: user mapping and injected files differ.
    pub executor: String,
    /// Resolved platform, e.g. `linux/amd64`. A multi-arch image index
    /// digest alone does not say which image ran.
    pub platform: String,
    /// Image digest, 64 lowercase hex, no name and no tag: the name is
    /// where the bytes were fetched from, the digest is the bytes.
    /// For an index this must be the resolved per-platform manifest.
    pub image_digest: String,
    /// Argv with container placeholders already expanded (`/checkout`,
    /// `/work`). `{job_id}` refuses: a per-job value in argv is a
    /// declaration that the result is per-job too.
    pub argv: Vec<String>,
    /// The explicit environment farmd sets, on top of the image's own
    /// (which the digest already covers).
    pub env: Vec<EnvVar>,
    /// `none`, `egress`, or `host`.
    pub network: String,
    /// Container pids limit: a job can observe it by hitting it.
    pub pids: u64,
}

impl ProfileManifest {
    /// Semantic validation; every hash entry point runs it first, so an
    /// invalid manifest has no fingerprint to be trusted by accident.
    pub fn validate(&self) -> Result<(), String> {
        let key_ok = |k: &str| {
            !k.is_empty()
                && k.len() <= 128
                && !k.starts_with(|c: char| c.is_ascii_digit())
                && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        };
        if self.schema != PROFILE_SCHEMA
            || self.sandbox_version == 0
            || !matches!(self.executor.as_str(), "podman" | "docker")
            || self.platform.is_empty()
            || self.platform.len() > 64
            || !self
                .platform
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "/._-".contains(c))
            || !sha256_id(&self.image_digest)
            || self.argv.is_empty()
            || self.argv.len() > 128
            || !self.argv[0].starts_with('/')
            || self.argv.iter().any(|a| {
                a.len() > 4096
                    || a.contains('\0')
                    || ["{job_id}", "{checkout}", "{work}"]
                        .iter()
                        .any(|p| a.contains(p))
            })
            || self.env.len() > 128
            || self
                .env
                .iter()
                .any(|e| !key_ok(&e.key) || e.value.len() > 4096 || e.value.contains('\0'))
            || !distinct(&self.env.iter().map(|e| &e.key).collect::<Vec<_>>())
            || !MANIFEST_NETWORKS.contains(&self.network.as_str())
            || !(1..=65_536).contains(&self.pids)
        {
            return Err(bad(format!(
                "profile executor {:?} platform {:?} network {:?} argv {} env {} pids {} (host profiles, unexpanded or job_id argv, and unpinned images have no manifest)",
                self.executor,
                self.platform,
                self.network,
                self.argv.len(),
                self.env.len(),
                self.pids
            )));
        }
        // The landed executor's line, not a manifest-only promise:
        // egress is experimental pinned podman/pasta, and docker has
        // no equivalent unprivileged shape farmd has proven.
        if self.network == "egress" && self.executor != "podman" {
            return Err(format!(
                "network-egress-unenforceable: {} container (egress is pinned podman/pasta only)",
                self.executor
            ));
        }
        Ok(())
    }

    /// SHA-256 of the canonical encoding: the only part of a profile an
    /// advertisement or a job manifest ever carries.
    pub fn fingerprint(&self) -> Result<String, String> {
        self.validate()?;
        let mut env: Vec<&EnvVar> = self.env.iter().collect();
        env.sort_by(|a, b| a.key.cmp(&b.key));
        let mut e = Enc::domain(PROFILE_SCHEMA);
        e.u64(self.sandbox_version)
            .str(&self.executor)
            .str(&self.platform)
            .hash(&self.image_digest)
            .count(self.argv.len());
        for a in &self.argv {
            e.str(a);
        }
        e.count(env.len());
        for v in env {
            e.str(&v.key).str(&v.value);
        }
        e.str(&self.network).u64(self.pids);
        Ok(sha256_hex(&e.0))
    }
}

/// One declared input, addressed by content. A git bundle is keyed by the
/// bundle bytes as well as commit and tree, deliberately: the checkout
/// keeps `.git`, so history depth and extra refs are observable, and two
/// bundles of one tree are not one input until materialisation strips
/// them to a canonical checkout. Content inputs key the content hash,
/// never a chunk-manifest hash — chunk size is storage, not identity.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InputRef {
    /// Absolute in-container mount, e.g. `/checkout`, `/inputs/data`.
    pub mount: String,
    /// `git-bundle` or `content` (a CAS or inline blob, by content).
    pub kind: String,
    /// Content SHA-256 (the bundle bytes, for `git-bundle`).
    pub sha256: String,
    /// Content size, bytes.
    pub bytes: u64,
    /// Full commit id, `git-bundle` only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    /// Full tree id, `git-bundle` only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tree: Option<String>,
}

/// One declared output. Retention is not here: how long bytes are kept
/// cannot change what they are, and keying it would split the cache.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OutputDecl {
    /// Declared relative path.
    pub path: String,
    /// A successful run must produce it.
    pub required: bool,
    /// Large (chunked CAS) rather than inline; the ceiling and the
    /// refusal a job can hit differ, so the declaration is keyed even
    /// though a result's storage shape is not.
    pub large: bool,
    /// Per-file ceiling, bytes, when one is declared.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_bytes: Option<u64>,
}

/// Resources a job can observe: CPU shape (`nproc`, cgroup), memory and
/// disk ceilings. Exclusivity, class, and attempt counts are scheduling,
/// not inputs, and stay out of the manifest.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ManifestResources {
    /// CPU, millicores (2500 = two and a half cores). Never a float.
    pub cpu_millicores: u64,
    /// Memory, bytes.
    pub memory_bytes: u64,
    /// Disk, bytes.
    pub disk_bytes: u64,
}

/// The computation, coordinator-side. No submitter, label, idempotency
/// key, class, or timestamp: those name a *request*, and two requests
/// for one computation must meet in the cache. Who may be served a hit
/// is the cache index's business, not the hash's.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JobManifest {
    /// [`JOB_MANIFEST_SCHEMA`].
    pub schema: String,
    /// [`ProfileManifest::fingerprint`] of the pinned profile.
    pub profile_fingerprint: String,
    /// Network mode, repeated from the profile so the coordinator can
    /// refuse a cache hit without seeing the profile. The worker checks
    /// the two agree before running; a disagreement is a bug, not a mode.
    pub network: String,
    /// Requirement labels. Keyed conservatively: a label may select
    /// hardware (a CPU feature) the platform string does not name.
    pub requirements: Vec<String>,
    /// Declared inputs, disjoint mounts.
    pub inputs: Vec<InputRef>,
    /// Declared resources.
    pub resources: ManifestResources,
    /// Wall timeout, seconds: a job killed at 60 s and one allowed an
    /// hour are different computations, however unfair that feels.
    pub timeout_secs: u64,
    /// Declared outputs.
    pub outputs: Vec<OutputDecl>,
}

fn safe_mount(s: &str) -> bool {
    s.starts_with('/')
        && s.len() > 1
        && s.len() <= 512
        && !s.chars().any(|c| c.is_control() || c == '\\')
        && s[1..]
            .split('/')
            .all(|p| !p.is_empty() && p.len() <= 255 && p != "." && p != "..")
}

impl JobManifest {
    /// Semantic validation, including disjoint mounts and exact
    /// per-kind input fields.
    pub fn validate(&self) -> Result<(), String> {
        let r = &self.resources;
        let input_ok = |i: &InputRef| {
            safe_mount(&i.mount)
                && sha256_id(&i.sha256)
                && i.bytes <= 1 << 55
                && match i.kind.as_str() {
                    "git-bundle" => {
                        i.commit.as_deref().is_some_and(full_oid)
                            && i.tree.as_deref().is_some_and(full_oid)
                    }
                    "content" => i.commit.is_none() && i.tree.is_none(),
                    _ => false,
                }
        };
        let mounts: Vec<&str> = self.inputs.iter().map(|i| i.mount.as_str()).collect();
        let disjoint = mounts.iter().all(|a| {
            mounts
                .iter()
                .all(|b| a == b || !b.starts_with(&format!("{a}/")))
        });
        if self.schema != JOB_MANIFEST_SCHEMA
            || !sha256_id(&self.profile_fingerprint)
            || !MANIFEST_NETWORKS.contains(&self.network.as_str())
            || self.requirements.len() > 32
            || self
                .requirements
                .iter()
                .any(|l| l.is_empty() || !bounded(l, 128))
            || !distinct(&self.requirements)
            || self.inputs.len() > 32
            || self.inputs.iter().any(|i| !input_ok(i))
            || !distinct(&mounts)
            || !disjoint
            || r.cpu_millicores == 0
            || r.cpu_millicores > 100_000_000
            || r.memory_bytes < 8 * 1024 * 1024
            || r.memory_bytes > 1 << 55
            || r.disk_bytes > 1 << 55
            || !(1..=7 * 86_400).contains(&self.timeout_secs)
            || self.outputs.len() > 80
            || self.outputs.iter().any(|o| {
                !safe_output(&o.path) || o.max_bytes.is_some_and(|m| m == 0 || m > 1 << 55)
            })
            || !distinct(&self.outputs.iter().map(|o| &o.path).collect::<Vec<_>>())
        {
            return Err(bad(format!(
                "job network {:?} inputs {} outputs {} millicores {} timeout {}",
                self.network,
                self.inputs.len(),
                self.outputs.len(),
                r.cpu_millicores,
                self.timeout_secs
            )));
        }
        Ok(())
    }

    /// Whether a result for this manifest may ever be cached or served.
    /// Network-off only; everything else about a hit (verification,
    /// expiry, who asks) is [`cache_hit`]'s.
    pub fn cacheable(&self) -> bool {
        self.network == "none"
    }

    /// The action key: SHA-256 of the canonical encoding.
    pub fn hash(&self) -> Result<String, String> {
        self.validate()?;
        let mut req: Vec<&String> = self.requirements.iter().collect();
        req.sort();
        let mut inputs: Vec<&InputRef> = self.inputs.iter().collect();
        inputs.sort_by(|a, b| a.mount.cmp(&b.mount));
        let mut outputs: Vec<&OutputDecl> = self.outputs.iter().collect();
        outputs.sort_by(|a, b| a.path.cmp(&b.path));
        let mut e = Enc::domain(JOB_MANIFEST_SCHEMA);
        e.hash(&self.profile_fingerprint)
            .str(&self.network)
            .count(req.len());
        for l in req {
            e.str(l);
        }
        e.count(inputs.len());
        for i in inputs {
            e.str(&i.mount).str(&i.kind).hash(&i.sha256).u64(i.bytes);
            for oid in [&i.commit, &i.tree] {
                match oid {
                    None => {
                        e.bool(false);
                    }
                    Some(o) => {
                        e.bool(true).bytes(&unhex_any(o));
                    }
                }
            }
        }
        e.u64(self.resources.cpu_millicores)
            .u64(self.resources.memory_bytes)
            .u64(self.resources.disk_bytes)
            .u64(self.timeout_secs)
            .count(outputs.len());
        for o in outputs {
            e.str(&o.path).bool(o.required).bool(o.large);
            match o.max_bytes {
                None => {
                    e.bool(false);
                }
                Some(m) => {
                    e.bool(true).u64(m);
                }
            }
        }
        Ok(sha256_hex(&e.0))
    }
}

/// Where one output's bytes live. Outside the result hash on purpose:
/// replicas that produced one content under two chunk sizes, or one
/// inline and one in the CAS, agree — storage is not content.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StorageRef {
    /// `inline` (coordinator blob) or `cas` (chunked store).
    pub kind: String,
    /// Chunk-manifest SHA-256 (`farmd/artifact-manifest/v1`), `cas` only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manifest_sha256: Option<String>,
}

/// One produced declared output.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OutputResult {
    /// Declared relative path.
    pub path: String,
    /// Content SHA-256.
    pub sha256: String,
    /// Size, bytes.
    pub bytes: u64,
    /// Any execute bit set. The inline artifact record drops mode today;
    /// a cache that returns a non-executable binary is a wrong result,
    /// so the one mode bit consumers act on is part of identity.
    pub executable: bool,
    /// Storage location, not hashed.
    pub storage: StorageRef,
}

/// What replicas vote on. Exited runs only: a timeout, an OOM kill, a
/// cancellation, or a setup failure is a non-vote, never a result — those
/// say what the box was doing, not what the computation is. The log is
/// evidence kept beside the entry, not in the hash: honest replicas'
/// logs differ in timings and pids even when their outputs are identical.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResultManifest {
    /// [`RESULT_SCHEMA`].
    pub schema: String,
    /// Profile exit code, 0..=255.
    pub exit_code: i64,
    /// Produced outputs.
    pub outputs: Vec<OutputResult>,
    /// Declared outputs not produced.
    pub missing: Vec<String>,
}

impl ResultManifest {
    /// Validation against the job it claims to answer: produced and
    /// missing partition the declarations exactly, ceilings hold, a
    /// successful run produced everything required, and storage kind
    /// matches the declaration.
    pub fn validate(&self, job: &JobManifest) -> Result<(), String> {
        job.validate()?;
        let declared: BTreeSet<&str> = job.outputs.iter().map(|o| o.path.as_str()).collect();
        let seen: BTreeSet<&str> = self
            .outputs
            .iter()
            .map(|o| o.path.as_str())
            .chain(self.missing.iter().map(String::as_str))
            .collect();
        let output_ok = |o: &OutputResult| {
            let Some(d) = job.outputs.iter().find(|d| d.path == o.path) else {
                return false;
            };
            sha256_id(&o.sha256)
                && o.bytes <= 1 << 55
                && d.max_bytes.is_none_or(|m| o.bytes <= m)
                && (d.large || o.bytes <= BLOB_CAP)
                && match (d.large, o.storage.kind.as_str()) {
                    (true, "cas") => o.storage.manifest_sha256.as_deref().is_some_and(sha256_id),
                    (false, "inline") => o.storage.manifest_sha256.is_none(),
                    _ => false,
                }
        };
        if self.schema != RESULT_SCHEMA
            || !(0..=255).contains(&self.exit_code)
            || seen != declared
            || seen.len() != self.outputs.len() + self.missing.len()
            || self.outputs.iter().any(|o| !output_ok(o))
            || (self.exit_code == 0
                && job
                    .outputs
                    .iter()
                    .any(|d| d.required && self.missing.contains(&d.path)))
        {
            return Err(bad(format!(
                "result exit {} outputs {} missing {} against {} declared",
                self.exit_code,
                self.outputs.len(),
                self.missing.len(),
                declared.len()
            )));
        }
        Ok(())
    }

    /// The vote: SHA-256 of exit code and output content only.
    pub fn hash(&self, job: &JobManifest) -> Result<String, String> {
        self.validate(job)?;
        let mut outputs: Vec<&OutputResult> = self.outputs.iter().collect();
        outputs.sort_by(|a, b| a.path.cmp(&b.path));
        let mut missing: Vec<&String> = self.missing.iter().collect();
        missing.sort();
        let mut e = Enc::domain(RESULT_SCHEMA);
        e.i64(self.exit_code).count(outputs.len());
        for o in outputs {
            e.str(&o.path)
                .hash(&o.sha256)
                .u64(o.bytes)
                .bool(o.executable);
        }
        e.count(missing.len());
        for m in missing {
            e.str(m);
        }
        Ok(sha256_hex(&e.0))
    }
}

/// How much agreement a request wants. Policy is never in the action key:
/// one computation, several standards of proof, and an entry records the
/// proof it actually has so a stricter request can top it up instead of
/// starting over.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VerificationPolicy {
    /// Replica budget: distinct workers that may be spent.
    pub replicas: u64,
    /// Agreeing completed replicas required. Non-votes (timeout, setup
    /// failure, lost lease) spend budget without voting, which is why
    /// quorum may be below replicas; a completed *dissent* is never
    /// outvoted (see [`assess_quorum`]).
    pub quorum: u64,
    /// Count at most one vote per administrator-asserted host. An
    /// assertion, not a proof: nothing here shows two workers are two
    /// machines, and the design says so.
    pub distinct_hosts: bool,
    /// Serve a verified non-zero exit from cache. Requires quorum >= 2:
    /// one flaky run must not poison a commit.
    pub serve_failures: bool,
}

impl VerificationPolicy {
    /// `1 <= quorum <= replicas <= 16`, failures only on agreement.
    pub fn validate(&self) -> Result<(), String> {
        if self.quorum == 0
            || self.quorum > self.replicas
            || self.replicas > 16
            || (self.serve_failures && self.quorum < 2)
        {
            return Err(bad(format!(
                "policy replicas {} quorum {} serve_failures {}",
                self.replicas, self.quorum, self.serve_failures
            )));
        }
        Ok(())
    }
    /// Agreeing votes in `evidence`, honouring `distinct_hosts`.
    fn count(&self, evidence: &[Evidence]) -> u64 {
        let ids: BTreeSet<&str> = evidence
            .iter()
            .map(|e| {
                if self.distinct_hosts {
                    e.host.as_str()
                } else {
                    e.worker.as_str()
                }
            })
            .collect();
        ids.len() as u64
    }
}

/// Who produced one agreeing replica.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Evidence {
    /// Worker identity, from its credential.
    pub worker: String,
    /// Administrator-asserted host identity.
    pub host: String,
}

/// One replica's report: a result hash, or a non-vote.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Observation {
    /// Who ran it.
    pub by: Evidence,
    /// [`ResultManifest::hash`], or `None` for a non-vote (timeout,
    /// signal, setup or store failure, cancellation, lost lease).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result_sha256: Option<String>,
}

/// The quorum decision over the replicas so far.
#[derive(Debug, Clone, PartialEq)]
pub enum Quorum {
    /// Quorum agrees and nothing dissents; this may be cached.
    Verified {
        /// The agreed result hash.
        result_sha256: String,
        /// Agreeing replicas, worker order.
        evidence: Vec<Evidence>,
    },
    /// No dissent, budget remains; `agreeing` counted votes so far.
    Pending {
        /// Counted agreeing votes.
        agreeing: u64,
    },
    /// Completed replicas disagree. The computation is nondeterministic
    /// or a worker or store is corrupt; either way it is not cached and
    /// the job's own result comes from one named replica, loudly.
    Conflict {
        /// The distinct result hashes seen, sorted.
        digests: Vec<String>,
    },
    /// Budget spent without quorum and without dissent.
    Exhausted {
        /// Counted agreeing votes.
        agreeing: u64,
    },
}

/// Decide quorum. Workers are trusted, so this is a determinism check,
/// not a Byzantine vote: any completed dissent blocks caching however
/// large the majority, because a majority of a nondeterministic job is
/// still a coin that came up heads twice. Untrusted capacity needs
/// signed results and a real majority rule, and must not reuse this.
pub fn assess_quorum(policy: &VerificationPolicy, seen: &[Observation]) -> Result<Quorum, String> {
    policy.validate()?;
    if seen.len() as u64 > policy.replicas
        || !distinct(&seen.iter().map(|o| &o.by.worker).collect::<Vec<_>>())
        || seen.iter().any(|o| {
            !safe_id(&o.by.worker)
                || !safe_id(&o.by.host)
                || o.result_sha256.as_deref().is_some_and(|h| !sha256_id(h))
        })
    {
        return Err(bad(format!(
            "{} observations for {} replicas, one per worker",
            seen.len(),
            policy.replicas
        )));
    }
    let digests: BTreeSet<&str> = seen
        .iter()
        .filter_map(|o| o.result_sha256.as_deref())
        .collect();
    if digests.len() > 1 {
        return Ok(Quorum::Conflict {
            digests: digests.iter().map(|d| d.to_string()).collect(),
        });
    }
    let mut evidence: Vec<Evidence> = seen
        .iter()
        .filter(|o| o.result_sha256.is_some())
        .map(|o| o.by.clone())
        .collect();
    evidence.sort_by(|a, b| a.worker.cmp(&b.worker));
    let agreeing = policy.count(&evidence);
    Ok(match digests.iter().next() {
        Some(d) if agreeing >= policy.quorum => Quorum::Verified {
            result_sha256: d.to_string(),
            evidence,
        },
        _ if seen.len() as u64 >= policy.replicas => Quorum::Exhausted { agreeing },
        _ => Quorum::Pending { agreeing },
    })
}

/// One cache entry, indexed by (submitter, action key). Per-submitter by
/// default: a cross-submitter hit would serve outputs to someone who
/// merely knows input hashes, and hash knowledge is not possession.
/// Physical CAS dedup underneath is fine; the index is the boundary.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CacheEntry {
    /// [`JobManifest::hash`].
    pub action_sha256: String,
    /// The only submitter this entry serves.
    pub submitter: String,
    /// The verified result.
    pub result: ResultManifest,
    /// [`ResultManifest::hash`], recomputed on every hit.
    pub result_sha256: String,
    /// Agreeing replicas; a stricter policy compares against this, so
    /// verification is topped up, never assumed.
    pub evidence: Vec<Evidence>,
    /// One agreeing replica's log blob, labelled as such when served.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log_sha256: Option<String>,
    /// Expiry, server-clock milliseconds. Expiry follows the outputs'
    /// CAS retention: an entry whose chunks were swept is dead weight
    /// the hit path must refuse, not serve and fail at collect.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_ms: Option<u64>,
}

/// May `entry` answer `job` for `submitter` under `policy`, now? Every
/// refusal is named, because "cache miss" with no reason is how a cache
/// quietly stops working for a year. The caller must still confirm the
/// entry's inline blobs and CAS manifests are present before serving —
/// presence is store state, and this function is pure.
pub fn cache_hit(
    job: &JobManifest,
    submitter: &str,
    policy: &VerificationPolicy,
    entry: &CacheEntry,
    now_ms: u64,
) -> Result<(), String> {
    policy.validate()?;
    let action = job.hash()?;
    if !job.cacheable() {
        return Err(format!(
            "cache-network-not-none: network {:?} inputs are undeclared, never cached",
            job.network
        ));
    }
    if entry.action_sha256 != action {
        return Err(format!(
            "cache-action-mismatch: entry {} job {action}",
            entry.action_sha256
        ));
    }
    if entry.submitter != submitter {
        return Err("cache-submitter: entry serves another submitter".into());
    }
    if entry.expires_ms.is_some_and(|e| now_ms >= e) {
        return Err(format!(
            "cache-expired: expires_ms {:?} now {now_ms}",
            entry.expires_ms
        ));
    }
    if entry.log_sha256.as_deref().is_some_and(|h| !sha256_id(h)) {
        return Err(bad("cache entry log hash"));
    }
    if entry.result.hash(job)? != entry.result_sha256 {
        return Err("cache-result-mismatch: stored result does not hash to its record".into());
    }
    if entry.result.exit_code != 0 && !policy.serve_failures {
        return Err(format!(
            "cache-failure-not-served: exit {}, policy does not serve failures",
            entry.result.exit_code
        ));
    }
    let agreeing = policy.count(&entry.evidence);
    if agreeing < policy.quorum
        || !distinct(&entry.evidence.iter().map(|e| &e.worker).collect::<Vec<_>>())
        || entry
            .evidence
            .iter()
            .any(|e| !safe_id(&e.worker) || !safe_id(&e.host))
    {
        return Err(format!(
            "cache-unverified: {agreeing} counted replica(s), quorum {} distinct_hosts {}",
            policy.quorum, policy.distinct_hosts
        ));
    }
    Ok(())
}
