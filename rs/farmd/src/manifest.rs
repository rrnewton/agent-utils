//! Canonical, hash-addressed job manifests: the cache and verification
//! identity of a run, hermetic or otherwise (#3008 job-farm-prototype;
//! design in `ai_docs/plans/2026-12-13-farmd-hash-addressed-manifest.md`).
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
//! Run modes ([`RunMode`]) say what shared state a profile may touch —
//! none, a kache store or a persistent target or both, or a Buck RE
//! gateway. Ordinary CI credit and reproducibility are separate
//! questions about the result: a warm run counts in full beside a
//! [`CacheReceipt`], and only a hermetic one can be action-cached or
//! replica-verified.
//!
//! Nothing here is wired into scheduling yet. This module is the pure
//! contract — encoding, validation, cache-hit and quorum decisions — so
//! the wiring slices argue about leases and records, not identity.

use crate::*;
use std::collections::BTreeSet;

/// Profile manifest schema, and its hash domain. v7 adds the limits
/// policy (#3172 farmd-controllers-missing) over v6, which adds a
/// delegated cgroup over v5, which adds unconfined system paths
/// over v4, which adds unmasking
/// /proc (#3113) over v3, which adds the
/// subordinate identity, the writable root and `/build`, the empty
/// tmpfs mounts, and whether the profile is governed, over v2's
/// devices, capabilities, and seccomp: same-domain encodings of two
/// shapes is a collision argument nobody should have to make. The
/// empty mounts folded in before v3 landed and before anything was
/// wired to a cache, so the version didn't move again for them.
pub const PROFILE_SCHEMA: &str = "farmd/profile-manifest/v7";
/// The one containment recipe this farmd runs. 10 is 9 with a limits
/// policy a profile can name (schema v7 carries it): a job can
/// observe the absence of a cap by outrunning it, and an uncapped
/// result must never inherit a cgroup-limited one's fingerprint, or
/// the other way round. 9 is 8 with a
/// delegated payload cgroup a governed profile can name (schema
/// v6 carries the bool). 8 is 7 with system paths a profile can
/// unconfine. 7 is 6 with unmasked
/// `/proc` a profile can name (#3113; schema v4 carries the bool).
/// 6 is 5 with a syscall
/// policy a profile can name (#3113 farmd-seccomp-field: runtime-default
/// or unconfined, default argv unmoved). 5 is 4 with the
/// `/build` tmpfs capped below the payload memory by a heap-and-init
/// reserve, below. 4 was 3 with `/build`
/// on kernel tmpfs instead of a bind of the FUSE `/work/build`, and
/// 3 was the subordinate
/// mapping, named capabilities, that `/build` bind, and the empty
/// tmpfs mounts (#3112 farmd-executor-idmap), plus the isolation
/// flags and the widened pin that name every Podman job's
/// namespaces, limits, mounts, and environment rather than leaving
/// them to settled containers.conf (seccomp stays the operator's
/// settled default),
/// over 2's device flag and containers.conf pin. Default Podman
/// argv moved with those flags, which is exactly the change 3 was
/// for; validation requires the version exactly, so every fingerprint
/// changed, default profiles included, and no conditional
/// encoding spares the default. The empty mounts themselves didn't
/// move default argv — an empty list emits no flag — but they encode
/// unconditionally beside the rest. `/build` then moved from that
/// FUSE bind to kernel tmpfs on the disposable proof's evidence,
/// after sandbox 3 had landed in farmd 0.16.0, so the version moved
/// even though the bool kept its place in schema v3: the bool alone
/// can't tell a bind that records permissions without enforcing
/// them from a tmpfs where the kernel does, and the recipe is
/// exactly what this version names. Its cap then moved below the
/// payload memory by a heap-and-init reserve, when the governed
/// rerun showed a whole-payload cap can't reach ENOSPC, and that
/// came after sandbox 4 had landed in farmd 0.17.0. The formula
/// changes the statfs a job can read, so it is exactly this
/// version's business: the bool and the keyed declaration alone
/// would otherwise give two different filesystems one fingerprint.
/// The next change to that formula, whenever it comes, bumps this
/// constant on the same terms. A default profile's argv didn't move
/// for 4 or 5, but validation requires the version exactly, so its
/// fingerprint did both times. Nothing is wired to a cache yet, so
/// no live result was invalidated by any of these bumps.
pub const SANDBOX_VERSION: u64 = 10;
/// Job manifest schema, and its hash domain.
pub const JOB_MANIFEST_SCHEMA: &str = "farmd/job-manifest/v2";
/// Result manifest schema, and its hash domain.
pub const RESULT_SCHEMA: &str = "farmd/result-manifest/v1";

/// Network modes a manifest may name: the landed executor's
/// [`NETWORKS`] plus `re-gateway`, so the first three cannot drift
/// from what a container can actually be given. Only hermetic `none`
/// is ever farm-cacheable: with a network the real inputs include
/// whatever answered, undeclared. `re-gateway` is deliberately not
/// in `NETWORKS` and not general egress — it is the one
/// worker-administered Buck remote-execution gateway of a `buck-re`
/// profile, no other mode may name it, and no executor honours it
/// yet, so no worker configuration can claim that mode today.
pub const MANIFEST_NETWORKS: [&str; 4] = [NETWORKS[0], NETWORKS[1], NETWORKS[2], "re-gateway"];

/// Run modes a profile may name (see [`RunMode`]). The cached mode was
/// `cached-dev` while nothing was wired and its results were capped at
/// developer credit; it now earns ordinary CI credit with a
/// [`CacheReceipt`], so the name no longer carries the old cap. No
/// stored record names the old spelling — this contract has no wiring
/// yet — and an old spelling refuses as an unknown mode rather than
/// hashing beside the new one.
pub const RUN_MODES: [&str; 3] = ["hermetic", "cached", "buck-re"];
/// Non-hermetic cache receipt schema (see [`CacheReceipt`]). It rides
/// in the attempt and ledger row, never in [`ResultManifest`], whose
/// hash replicas vote on and which keeps naming output content only.
pub const CACHE_RECEIPT_SCHEMA: &str = "farmd/cache-receipt/v1";
/// Environment keys a cache receipt may record: the ones that change
/// what cargo, rustc, kache, or a C compiler computes, named exactly.
/// A prefix rule would admit `CARGO_REGISTRY_TOKEN` and its kin into a
/// ledger row, and a receipt exists for forensics, not for carrying a
/// credential further than the job did.
pub const CACHE_RECEIPT_ENV_KEYS: [&str; 18] = [
    "CARGO_BUILD_TARGET",
    "CARGO_ENCODED_RUSTFLAGS",
    "CARGO_INCREMENTAL",
    "CARGO_TARGET_DIR",
    "CC",
    "CFLAGS",
    "CXX",
    "CXXFLAGS",
    "KACHE_BUILD_SCRIPT_CACHE",
    "KACHE_CACHE_DIR",
    "KACHE_CC_PATH_NORMALIZE",
    "KACHE_CONFIG",
    "KACHE_RUNTIME_DIR",
    "KACHE_RUSTC_PATH_NORMALIZE",
    "LDFLAGS",
    "RUSTC_WRAPPER",
    "RUSTFLAGS",
    "SOURCE_DATE_EPOCH",
];
/// Cargo spellings that select the compiler, a wrapper, or the
/// target directory outside the modelled keys, refused in every
/// profile. Cargo honours all of these beside `RUSTC_WRAPPER` and
/// `CARGO_TARGET_DIR`, so a profile that set one could wrap every
/// workspace crate, swap the compiler for a cache, or move the
/// target while its mode and its receipt said otherwise — and the
/// receipt couldn't even record the key. A target-only receipt
/// saying kache didn't run has to be true. The compiler is therefore
/// the pinned image's own, and the one declared `RUSTC_WRAPPER` in
/// a cached profile is the only wrapper any profile may name;
/// several toolchains in one image would need a modelled field,
/// not one of these. Wiring drops every inherited spelling here
/// beside `RUSTC_WRAPPER` and `KACHE_*` before setting exactly the
/// attempt's environment.
pub const UNMODELLED_CARGO_ENV_KEYS: [&str; 8] = [
    "CARGO_BUILD_RUSTC",
    "CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER",
    "CARGO_BUILD_RUSTC_WRAPPER",
    "CARGO_BUILD_RUSTDOC",
    "CARGO_BUILD_TARGET_DIR",
    "RUSTC",
    "RUSTC_WORKSPACE_WRAPPER",
    "RUSTDOC",
];
/// Why a cached attempt didn't use kache, closed so a receipt can't
/// hide broken custody behind free text. Contradictory custody isn't
/// here on purpose: an active unit whose store is missing or whose
/// identity doesn't match refuses the attempt by name, and only an
/// absent, inactive, or differently-placed store falls back plain.
/// "Not configured" isn't here either, because a profile either
/// configures a store or it's `profile-target-only`, and a reason
/// no worker could legitimately emit would only let a receipt the
/// coordinator can't check against a profile earn credit anyway.
pub const KACHE_UNUSED_REASONS: [&str; 4] = [
    "daemon-inactive",
    "different-filesystem",
    "image-lacks-kache",
    "profile-target-only",
];
/// Why a cached attempt built in its own work instead of a persistent
/// target, closed on the same terms. `wrapped-target-store-down` is
/// the case cargo can't see for itself: the profile fingerprint
/// the pair is keyed to carries the kache wrapper, the store isn't
/// answering, and the honest run is a fresh
/// plain target rather than a wrapper toggle over the old one.
pub const TARGET_UNUSED_REASONS: [&str; 4] = [
    "lease-unavailable",
    "profile-kache-only",
    "target-unavailable",
    "wrapped-target-store-down",
];

/// The three kache switches a `cached` profile must pin to `0`, the
/// settled shared-store rule (#2946 slot-build-cache-roots): no rustc or
/// C path normalisation, and no build-script cache. Normalisation would
/// let the store answer for a path the job did not run at, and a cached
/// build script is undeclared code execution from a mutable store.
pub const KACHE_OFF_VARS: [&str; 3] = [
    "KACHE_RUSTC_PATH_NORMALIZE",
    "KACHE_CC_PATH_NORMALIZE",
    "KACHE_BUILD_SCRIPT_CACHE",
];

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

/// Whether any path is a proper ancestor of another: a file and its own
/// child cannot both exist, however distinct the strings are.
pub(crate) fn prefix_conflict<'a>(v: impl IntoIterator<Item = &'a str>) -> bool {
    let v: Vec<&str> = v.into_iter().collect();
    v.iter()
        .any(|a| v.iter().any(|b| a != b && b.starts_with(&format!("{a}/"))))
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

/// The shared kache compiler store a `cached` profile allows. Logical
/// identity only: the host path is worker configuration and never travels
/// or hashes (it differs per box and leaks layout), while `id` is the
/// administrator's name for one store per filesystem. The store is the
/// long-lived coordinator's custody, never farmd's: its custody setup
/// creates the store, and farmd never starts, creates, prunes, or
/// repairs it. Permission here isn't use. Wiring uses kache only when
/// the doctor's identity proof shows the unit serving this store on
/// the same filesystem as the target, records a named reason when an
/// absent or inactive store means running plain, and refuses
/// contradictory custody by name. Building plain over a target root
/// built wrapped is exactly the silent stale answer cargo can't
/// detect, so a wrapped target whose store is down means a fresh
/// plain target, never a mode flip over the old one.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KacheStore {
    /// Administrator-asserted store identity, one store per filesystem.
    pub id: String,
    /// In-container mount under `/cache/` (writable).
    pub mount: String,
    /// systemd user unit serving the store (`*.service`), whose custody
    /// setup owns it; farmd only asks whether it is active.
    pub daemon_unit: String,
}

/// The persistent cargo target a `cached` profile allows, on the
/// host's central caching filesystem. The directory has one owner at
/// a time: a slot or agent hands it to farmd under an exclusive lease
/// for the job (the checkout quiesced beside it, or a reflinked
/// snapshot the job owns outright), and farmd may also keep roots of
/// its own. Wiring derives which directory from worker configuration,
/// the profile fingerprint, and the submitter *credential* — never a
/// payload — so there's never a second live writer, and the job still
/// verifies the exact commit, tree, and cleanliness it was handed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TargetCache {
    /// In-container mount under `/cache/` (writable), disjoint from kache.
    pub mount: String,
    /// Ceiling, bytes, enforced by the worker between attempts.
    pub max_bytes: u64,
}

/// The one network a `buck-re` job gets: a worker-administered gateway
/// to named Buck remote-execution destinations. The container gets no
/// default route, no DNS, and no credential — only the gateway (a socket
/// or a veth to a farmd proxy); the gateway resolves, dials exactly
/// these destinations, and authenticates them against the pinned CA.
/// Anything a submitter could widen would be general egress with a
/// nicer name, so destinations live only here, on the worker.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BuckReGateway {
    /// Administrator-asserted gateway identity.
    pub id: String,
    /// Exact `host:port` (or `[v6]:port`) RE destinations — action, CAS,
    /// and materialisation where they differ. No scheme, path, userinfo,
    /// or wildcard: a pattern is an egress policy, a list is a gateway.
    pub destinations: Vec<String>,
    /// SHA-256 of the CA the gateway verifies destinations against.
    pub ca_sha256: String,
}

/// How a profile runs, and what its result may ever be credited as.
///
/// - `hermetic`: pinned image, no shared mutable state. Network stays a
///   separate axis (`none|egress|host`), and only `none` earns farm
///   cache or reproducible credit.
/// - `cached`: a shared kache store, a persistent cargo target, or
///   both, network `none`. Either hole in the sandbox is useful
///   alone, and the profile only gives permission; the worker decides
///   the attempt's actual mode when it claims the job. Cache
///   *contents* are mutable inputs a hash of the store's name can't
///   pin, so the run is intentionally non-hermetic and says so in a
///   [`CacheReceipt`]. With that receipt it earns the same ordinary
///   CI and ledger credit as a hermetic run, because correct cargo
///   and kache produce the plain run's outputs and cooperation is
///   assumed among the machines that share the store. What it still
///   doesn't earn is a reproducibility claim: no farm action-cache
///   entry another job could be served, and no verification quorum,
///   however many replicas agree through one store.
/// - `buck-re`: no local caches, network `re-gateway` only. Buck's RE
///   keeps its own content-addressed cache; farmd does not cache the
///   answer again, and credits it as remote execution, not as a farm
///   reproduction, until RE action and platform digests are recorded.
///
/// Detailed payloads stay on the worker, inside the profile fingerprint;
/// a job manifest repeats only the kind, as it repeats the network.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunMode {
    /// One of [`RUN_MODES`].
    pub kind: String,
    /// Shared kache store the profile allows; `cached` only, and at
    /// least one of this and `target` is required there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kache: Option<KacheStore>,
    /// Persistent target the profile allows; `cached` only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<TargetCache>,
    /// RE gateway; `buck-re` only, and required there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gateway: Option<BuckReGateway>,
}

impl RunMode {
    /// The payload-free mode.
    pub fn hermetic() -> Self {
        Self {
            kind: "hermetic".into(),
            kache: None,
            target: None,
            gateway: None,
        }
    }
}

/// What kind of evidence a job's result is. Deliberately not a
/// boolean, and deliberately not the CI question either:
/// [`JobManifest::earns_full_ci_credit`] says whether ordinary CI may
/// count the run, while this says what the run can prove. Collapsing
/// the two either overclaimed a reproduction for every warm build or
/// discarded a perfectly good green, which is the cap this enum used
/// to carry.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ResultCredit {
    /// Hermetic, network `none`: farm-cacheable, replica-verifiable.
    Reproducible,
    /// `cached`: non-hermetic by design, with full ordinary CI credit
    /// beside a [`CacheReceipt`] and no reproducibility claim.
    NonHermeticCached,
    /// `buck-re`: RE computed or cache-answered it; farmd did neither.
    RemoteExecution,
    /// Hermetic image, undeclared network inputs.
    UndeclaredNetwork,
}

/// Whether `s` names a systemd `*.service` custody unit.
fn service_unit_ok(s: &str) -> bool {
    s.len() <= 128
        && s.strip_suffix(".service").is_some_and(|u| {
            !u.is_empty()
                && !u.starts_with('.')
                && u.chars()
                    .all(|c| c.is_ascii_alphanumeric() || "._@-".contains(c))
        })
}

fn check_mode_network(kind: &str, network: &str) -> Result<(), String> {
    if !RUN_MODES.contains(&kind) {
        return Err(format!("mode-unknown: {kind:?}, want one of {RUN_MODES:?}"));
    }
    let ok = match kind {
        "cached" => network == "none",
        "buck-re" => network == "re-gateway",
        _ => network != "re-gateway",
    };
    if ok {
        Ok(())
    } else {
        Err(format!(
            "mode-network: {kind} may not run on network {network:?} \
             (cached is none, buck-re is re-gateway only, re-gateway is buck-re only)"
        ))
    }
}

fn exact_destination(s: &str) -> bool {
    // host:port or [v6]:port, nothing else — no scheme, path, userinfo,
    // wildcard, or trailing anything a proxy might interpret twice.
    let (_host, port) = match s.strip_prefix('[') {
        Some(rest) => match rest.split_once("]:") {
            Some((h, p)) if h.parse::<std::net::Ipv6Addr>().is_ok() => (h, p),
            _ => return false,
        },
        None => match s.rsplit_once(':') {
            Some((h, p))
                if !h.is_empty()
                    && h.len() <= 253
                    && h.split('.').all(|l| {
                        !l.is_empty()
                            && l.len() <= 63
                            && !l.starts_with('-')
                            && !l.ends_with('-')
                            && l.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
                    }) =>
            {
                (h, p)
            }
            _ => return false,
        },
    };
    !port.starts_with('0') && port.parse::<u16>().is_ok_and(|p| p > 0)
}

/// The wrapper is code every later job runs, so it lives in the
/// digest-pinned image: an absolute path (never a PATH lookup a
/// profile can point into an input) under an image root. An
/// allowlist rather than a list of mutable trees, because the trees
/// to exclude kept growing — the writable caches, the input mounts,
/// work, tmp, and then a host home or `/root`, which also put a host
/// path in every receipt that copied the wrapper. Profile and
/// receipt validation share this one rule.
fn kache_wrapper_ok(w: &str) -> bool {
    safe_mount(w) && w.ends_with("/kache") && image_path(w)
}

/// Whether an absolute path sits where image code lives.
fn image_path(p: &str) -> bool {
    matches!(
        p.strip_prefix('/').and_then(|p| p.split('/').next()),
        Some("usr" | "opt" | "bin" | "sbin")
    )
}

/// Whether a C compiler value names a compiler cache, alone or in
/// front of the compiler it wraps. Kache through `RUSTC_WRAPPER` is
/// the one declared cache, so `CC=sccache` would be a second store
/// no mode, ceiling, or receipt hole accounts for. This knows the
/// usual names rather than proving a program doesn't cache, which
/// nothing here could do for an image binary; it catches the
/// configuration an operator would actually write.
fn compiler_cache(value: &str) -> bool {
    value.split_whitespace().any(|w| {
        matches!(
            w.rsplit('/').next(),
            Some("kache" | "sccache" | "ccache" | "buildcache" | "cachepot")
        )
    })
}

impl RunMode {
    /// Payload, mount, environment, and gateway rules, each refusal
    /// named. The profile environment is checked, not trusted to agree:
    /// a `cached` profile whose env omits an off switch or points
    /// kache elsewhere is a different cache than its fingerprint says.
    /// Wiring must likewise drop every inherited `RUSTC_WRAPPER`,
    /// `KACHE_*`, [`UNMODELLED_CARGO_ENV_KEYS`] spelling, and
    /// `CC`/`CXX` before
    /// setting exactly the attempt's env, so inheritance can't widen
    /// it and a plain fallback can't keep a wrapper by accident.
    /// Checking the profile alone wouldn't be worth much otherwise,
    /// since the worker's own shell is exactly where a stray
    /// `RUSTC_WORKSPACE_WRAPPER` would come from.
    fn validate(&self, network: &str, env: &[EnvVar]) -> Result<(), String> {
        check_mode_network(&self.kind, network)?;
        // Every mode, before the mode's own checks: in a hermetic or
        // target-only profile these smuggle a cache in unsaid, and in
        // a kache profile they'd sit beside the declared wrapper and
        // compete with it for crates the receipt attributes to the
        // store it named.
        if let Some(e) = env
            .iter()
            .find(|e| UNMODELLED_CARGO_ENV_KEYS.contains(&e.key.as_str()))
        {
            return Err(format!(
                "mode-unmodelled-cargo-env: {} profile sets {}; cargo's other compiler, \
                 wrapper, and target spellings aren't modelled, so the mode and the receipt \
                 couldn't say what actually ran",
                self.kind, e.key
            ));
        }
        if let Some(e) = env
            .iter()
            .find(|e| matches!(e.key.as_str(), "CC" | "CXX") && compiler_cache(&e.value))
        {
            return Err(format!(
                "mode-ambient-cache: {} profile sets {} to a compiler cache; the declared \
                 kache wrapper is the only compiler cache a mode can account for",
                self.kind, e.key
            ));
        }
        let get = |k: &str| env.iter().find(|e| e.key == k).map(|e| e.value.as_str());
        let cache_mount = |m: &str| safe_mount(m) && m.starts_with("/cache/");
        match self.kind.as_str() {
            "cached" => {
                // Either half alone is a valid permission, and each
                // half keeps every check it had beside the other. A
                // target-only profile that skipped the ceiling or a
                // kache-only one that left CARGO_TARGET_DIR under
                // /cache would be an undeclared persistent root with
                // a nicer name.
                if self.gateway.is_some() || (self.kache.is_none() && self.target.is_none()) {
                    return Err(
                        "mode-payload: cached allows kache, a persistent target, or both, no gateway"
                            .into(),
                    );
                }
                let (k, t) = (self.kache.as_ref(), self.target.as_ref());
                if let Some(k) = k {
                    if !safe_id(&k.id) || !service_unit_ok(&k.daemon_unit) {
                        return Err(format!(
                            "mode-kache-daemon: store {:?} unit {:?} (a *.service custody unit, never farmd-started)",
                            k.id, k.daemon_unit
                        ));
                    }
                }
                if k.is_some_and(|k| !cache_mount(&k.mount))
                    || t.is_some_and(|t| !cache_mount(&t.mount))
                    || matches!((k, t), (Some(k), Some(t))
                        if k.mount == t.mount
                            || t.mount.starts_with(&format!("{}/", k.mount))
                            || k.mount.starts_with(&format!("{}/", t.mount)))
                {
                    return Err(format!(
                        "mode-cache-mount: kache {:?} target {:?} (disjoint, under /cache/)",
                        k.map(|k| &k.mount),
                        t.map(|t| &t.mount)
                    ));
                }
                if let Some(t) = t {
                    if t.max_bytes == 0 || t.max_bytes > 1 << 55 {
                        return Err(format!(
                            "mode-target: max_bytes {} (a persistent root with no ceiling is a disk leak)",
                            t.max_bytes
                        ));
                    }
                    if get("CARGO_TARGET_DIR") != Some(t.mount.as_str()) {
                        return Err(format!(
                            "mode-target-env: CARGO_TARGET_DIR {:?}, want the declared target {:?}",
                            get("CARGO_TARGET_DIR"),
                            t.mount
                        ));
                    }
                } else if get("CARGO_TARGET_DIR")
                    .is_some_and(|d| !safe_mount(d) || !d.starts_with("/work/"))
                {
                    // No persistent target was allowed, so cargo's
                    // target is the attempt's own work or the job's
                    // default there. Under /cache it would persist
                    // beside the store without a ceiling or a lease.
                    return Err(format!(
                        "mode-target-env: CARGO_TARGET_DIR {:?} with no persistent target (absent, or under /work/)",
                        get("CARGO_TARGET_DIR")
                    ));
                }
                let Some(k) = k else {
                    return check_no_ambient_cache("cached target-only", env);
                };
                let want = [
                    ("KACHE_CACHE_DIR", k.mount.clone()),
                    ("KACHE_CONFIG", format!("{}/kache.toml", k.mount)),
                    ("KACHE_RUNTIME_DIR", format!("{}/run", k.mount)),
                ];
                let off_bad = KACHE_OFF_VARS.iter().find(|v| get(v) != Some("0"));
                let stray = env.iter().find(|e| {
                    e.key.starts_with("KACHE_")
                        && !KACHE_OFF_VARS.contains(&e.key.as_str())
                        && !want.iter().any(|(w, _)| *w == e.key)
                });
                if let Some(v) = off_bad {
                    return Err(format!(
                        "mode-kache-env: {v} is {:?}, must be \"0\" (all of {KACHE_OFF_VARS:?})",
                        get(v)
                    ));
                }
                if let Some(e) = stray {
                    return Err(format!(
                        "mode-kache-env: {} is not in the settled set; an unmodelled kache switch is an undeclared input",
                        e.key
                    ));
                }
                if !get("RUSTC_WRAPPER").is_some_and(kache_wrapper_ok)
                    || want.iter().any(|(k, v)| get(k) != Some(v))
                {
                    return Err(format!(
                        "mode-kache-env: RUSTC_WRAPPER {:?}, want an absolute image path ending /kache under /usr, /opt, /bin, or /sbin, with {want:?} (never kache's default store)",
                        get("RUSTC_WRAPPER")
                    ));
                }
                Ok(())
            }
            "buck-re" => {
                let (None, None, Some(g)) = (&self.kache, &self.target, &self.gateway) else {
                    return Err(
                        "mode-payload: buck-re requires a gateway, no kache or target".into(),
                    );
                };
                if !safe_id(&g.id)
                    || g.destinations.is_empty()
                    || g.destinations.len() > 8
                    || !distinct(&g.destinations)
                    || g.destinations.iter().any(|d| !exact_destination(d))
                    || !sha256_id(&g.ca_sha256)
                {
                    return Err(format!(
                        "mode-re-gateway: {:?} destinations {:?} (1..=8 exact host:port, no wildcard or scheme, CA pinned)",
                        g.id, g.destinations
                    ));
                }
                check_no_ambient_cache(&self.kind, env)
            }
            _ => {
                if self.kache.is_some() || self.target.is_some() || self.gateway.is_some() {
                    return Err("mode-payload: hermetic takes no kache, target, or gateway".into());
                }
                check_no_ambient_cache(&self.kind, env)
            }
        }
    }

    fn encode(&self, e: &mut Enc) {
        e.str(&self.kind);
        match &self.kache {
            None => {
                e.bool(false);
            }
            Some(k) => {
                e.bool(true).str(&k.id).str(&k.mount).str(&k.daemon_unit);
            }
        }
        match &self.target {
            None => {
                e.bool(false);
            }
            Some(t) => {
                e.bool(true).str(&t.mount).u64(t.max_bytes);
            }
        }
        match &self.gateway {
            None => {
                e.bool(false);
            }
            Some(g) => {
                let mut d: Vec<&String> = g.destinations.iter().collect();
                d.sort();
                e.bool(true).str(&g.id).count(d.len());
                for x in d {
                    e.str(x);
                }
                e.hash(&g.ca_sha256);
            }
        }
    }
}

fn check_no_ambient_cache(kind: &str, env: &[EnvVar]) -> Result<(), String> {
    match env
        .iter()
        .find(|e| e.key == "RUSTC_WRAPPER" || e.key.starts_with("KACHE_"))
    {
        Some(e) => Err(format!(
            "mode-ambient-cache: {kind} profile sets {}; a compiler cache is cached, said out loud",
            e.key
        )),
        None => Ok(()),
    }
}

/// The syscall policy a profile runs under. A struct now so a future
/// pinned profile is `{kind: "profile", sha256: <content hash>}` with
/// no encoding change; that knob, when a workload names one, must hash
/// profile *content* and hand the runtime those bytes, never a path
/// re-read at spawn. Today `runtime-default` and the trusted
/// network-none Podman `unconfined` shape validate, both with no
/// hash (#3113 farmd-seccomp-field); the default is the settled
/// runtime's own, ambient per box and said as such, not a pinned
/// builtin.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SeccompPolicy {
    /// `runtime-default` or `unconfined` today.
    pub kind: String,
    /// Content SHA-256 of a pinned profile; `None` today.
    pub sha256: Option<String>,
}
impl SeccompPolicy {
    /// The default policy, where settled containers.conf owns the filter.
    pub fn runtime_default() -> Self {
        Self {
            kind: "runtime-default".into(),
            sha256: None,
        }
    }
}

/// Serde gives a missing `Option` a `None` for free, which would let
/// an old record hash under the new scheme; this field has to be
/// present, null included.
fn required_identity<'de, D>(d: D) -> Result<Option<executor::Identity>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Option::deserialize(d)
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
    /// hostname/uid, mtime handling): [`SANDBOX_VERSION`] exactly,
    /// never caller-chosen. Bump that constant whenever the recipe
    /// changes anything a job can observe; that is what keeps a
    /// runtime-flag fix from silently inheriting results produced
    /// without it.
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
    /// One of [`MANIFEST_NETWORKS`], as the mode allows.
    pub network: String,
    /// Container pids limit: a job can observe it by hitting it.
    pub pids: u64,
    /// Explicit allowlisted device grants, the executor's shared
    /// type and validation, required in the record (empty encodes
    /// as a zero count, never omitted). Device `rdev` and mode stay
    /// out: the allowlist fixes the one and the other is host
    /// accident. Fingerprinting the grant separates device from
    /// non-device, not kernel from kernel: host kernel, KVM, and CPU
    /// features are undeclared inputs a hermetic device job would
    /// carry into a farm cache, so cache wiring must settle device
    /// cacheability (a repeated `devices` term on [`JobManifest`],
    /// uncacheable, is the recommendation) before it caches one.
    pub devices: Vec<executor::DeviceGrant>,
    /// Named capabilities beside `--cap-drop=ALL`, from the
    /// executor's closed allowlist and empty by default. Uppercase,
    /// no `CAP_` prefix, sorted by the encoder, distinct.
    pub capabilities: Vec<String>,
    /// The subordinate mapping and starting user, the executor's
    /// shared type, required in the record (`None` encodes as a
    /// false, never omitted). The host's subordinate ranges, the FUSE
    /// stack's chown and ACL answers, and whether overlay ID-maps or
    /// copies stay undeclared, so cache wiring must settle that
    /// before it credits a result across boxes, as with devices.
    #[serde(deserialize_with = "required_identity")]
    pub identity: Option<executor::Identity>,
    /// A fresh kernel tmpfs writable at `/build`. Its size stays out
    /// on the empty mounts' terms: farmd derives it from the payload
    /// memory (the payload minus a heap-and-init reserve), the job
    /// manifest already keys the memory declaration the payload
    /// comes from, and
    /// `governed` below says whether the runtime reserve came off
    /// that declaration first. Only the formula itself is
    /// [`SANDBOX_VERSION`]'s to carry.
    pub build_mount: bool,
    /// Empty writable tmpfs mounts from the executor's closed
    /// allowlist, required in the record (empty encodes as a zero
    /// count, never omitted). A job with `/test` observes a different
    /// filesystem from one without it, so it can't inherit that job's
    /// result. The mount's size stays out: farmd derives it from
    /// payload memory, and the job manifest already keys the memory
    /// declaration the payload comes from.
    pub empty_mounts: Vec<String>,
    /// `--read-only=false`: subordinate root setup may write the
    /// image tree, outside the governed disk declaration.
    pub writable_rootfs: bool,
    /// Inside a job cgroup over the ext4-image `/work`. Keyed because
    /// the filesystem a job observes differs, and because an identity
    /// only runs governed.
    pub governed: bool,
    /// Syscall policy; `runtime-default` or `unconfined`.
    pub seccomp: SeccompPolicy,
    /// `/proc/*` unmasked, required in the record.
    pub unmask_proc: bool,
    /// System paths unconfined, required in the record.
    pub systempaths_unconfined: bool,
    /// Delegated payload cgroup, required.
    pub delegated_cgroup: bool,
    /// Limits policy, required: `cgroup` or `wall-timeout-only`.
    /// Keyed unconditionally, because a job observes a missing cap as
    /// plainly as a present one -- it can allocate past the
    /// declaration, fork past the pids figure above, and read the
    /// host's width -- so the two policies can't share a fingerprint
    /// however identical everything else looks. `pids` stays keyed
    /// beside it, since the profile still carries the figure and
    /// dropping it under one policy would be a second scheme.
    pub limits: String,
    /// Hermetic, cached, or buck-re, with the worker-only payload.
    pub mode: RunMode,
}

impl ProfileManifest {
    /// Semantic validation; every hash entry point runs it first, so an
    /// invalid manifest has no fingerprint to be trusted by accident.
    pub fn validate(&self) -> Result<(), String> {
        self.validate_host(false)
    }
    fn validate_host(&self, container_host: bool) -> Result<(), String> {
        let key_ok = |k: &str| {
            !k.is_empty()
                && k.len() <= 128
                && !k.starts_with(|c: char| c.is_ascii_digit())
                && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        };
        if self.schema != PROFILE_SCHEMA
            || self.sandbox_version != SANDBOX_VERSION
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
        if container_host && self.network == "egress" {
            return Err("network-egress-unenforceable: CONTAINER_HOST names a podman service the pasta_options pin cannot reach".into());
        }
        if self.network == "egress" && self.executor != "podman" {
            return Err(format!(
                "network-egress-unenforceable: {} container (egress is pinned podman/pasta only)",
                self.executor
            ));
        }
        // The manifest must not hash a shape the executor refuses:
        // the shared allowlist and shape check, verbatim.
        if let Some(e) = executor::device_shape_error(
            &self.devices,
            &self.executor,
            &self.network,
            self.governed,
            container_host,
        ) {
            return Err(e);
        }
        if let Some(e) = executor::identity_shape_error(
            &executor::IdentityGrant {
                identity: self.identity.as_ref(),
                capabilities: &self.capabilities,
                writable_rootfs: self.writable_rootfs,
                devices: &self.devices,
            },
            &self.executor,
            &self.network,
            self.governed,
            container_host,
        ) {
            return Err(e);
        }
        if let Some(e) = executor::build_mount_shape_error(self.build_mount, &self.executor) {
            return Err(e);
        }
        if let Some(e) = executor::empty_mount_shape_error(&self.empty_mounts, &self.executor) {
            return Err(e);
        }
        // Governed on its own, too: the checks above only refuse a
        // device, an identity, or a mount riding along, so a governed Docker
        // profile, or governed Podman at egress, host, or re-gateway,
        // would otherwise hash a shape `plan` refuses before any
        // runtime call. Host profiles have no manifest at all, which
        // is why there's no governed-host case to spare here.
        if self.governed {
            if let Some(e) =
                executor::governed_container_error(&self.executor, &self.network, container_host)
            {
                return Err(e);
            }
        }
        if self.seccomp.sha256.is_some() {
            return Err(format!("seccomp-unproven: kind {:?} sha256 {:?} (a pinned custom profile must hash content and hand the runtime those bytes; not yet)", self.seccomp.kind, self.seccomp.sha256));
        }
        if let Some(e) = executor::seccomp_shape_error(
            &self.seccomp.kind,
            &self.devices,
            &self.executor,
            &self.network,
            self.governed,
            container_host,
        ) {
            return Err(e);
        }
        if let Some(e) = executor::unmask_shape_error(
            self.unmask_proc,
            &self.devices,
            &self.executor,
            &self.network,
            self.governed,
            container_host,
        ) {
            return Err(e);
        }
        if let Some(e) = executor::systempaths_shape_error(
            self.systempaths_unconfined,
            self.identity.is_some(),
            &self.devices,
            &self.executor,
            &self.network,
            self.governed,
            container_host,
        ) {
            return Err(e);
        }
        if let Some(e) = executor::delegated_cgroup_shape_error(
            self.delegated_cgroup,
            self.identity.is_some(),
            &self.devices,
            &self.executor,
            &self.network,
            self.governed,
            container_host,
            &self.seccomp.kind,
            self.systempaths_unconfined,
        ) {
            return Err(e);
        }
        if let Some(e) = executor::limits_shape_error(
            &self.limits,
            &self.devices,
            self.seccomp.kind == "unconfined"
                || self.unmask_proc
                || self.systempaths_unconfined
                || self.identity.is_some()
                || self.delegated_cgroup,
            &self.executor,
            &self.network,
            self.governed,
            container_host,
        ) {
            return Err(e);
        }
        // Thread caps are the landed executor's, derived per job
        // from keyed millicores (`cpuset::thread_env`, set over the
        // image); a profile pinning one would fingerprint an
        // environment the job does not run with.
        if let Some(e) = self
            .env
            .iter()
            .find(|e| cpuset::thread_env(1000).iter().any(|(k, _)| *k == e.key))
        {
            return Err(format!(
                "profile-thread-cap-env: {} is set per job from cpu_millicores, never by a profile",
                e.key
            ));
        }
        self.mode.validate(&self.network, &self.env)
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
        // Unconditional, empty included: count(0), count(0),
        // "runtime-default", false. A fingerprint that sometimes
        // omits its device fields is a second scheme to get wrong.
        let mut devices: Vec<&executor::DeviceGrant> = self.devices.iter().collect();
        devices.sort_by(|a, b| a.path.cmp(&b.path));
        e.count(devices.len());
        for d in devices {
            e.str(&d.path).str(&d.access);
        }
        let mut capabilities: Vec<&String> = self.capabilities.iter().collect();
        capabilities.sort();
        e.count(capabilities.len());
        for c in capabilities {
            e.str(c);
        }
        match &self.identity {
            None => {
                e.bool(false);
            }
            Some(i) => {
                e.bool(true)
                    .u64(u64::from(i.size))
                    .u64(u64::from(i.uid))
                    .u64(u64::from(i.gid));
            }
        }
        e.bool(self.build_mount);
        // Unconditional and sorted, empty included, like the devices
        // above: config order isn't identity, and an omitted empty
        // list would be a second scheme to get wrong.
        let mut empty_mounts: Vec<&String> = self.empty_mounts.iter().collect();
        empty_mounts.sort();
        e.count(empty_mounts.len());
        for m in empty_mounts {
            e.str(m);
        }
        e.bool(self.writable_rootfs).bool(self.governed);
        e.str(&self.seccomp.kind);
        match &self.seccomp.sha256 {
            None => {
                e.bool(false);
            }
            Some(h) => {
                e.bool(true).hash(h);
            }
        }
        e.bool(self.unmask_proc)
            .bool(self.systempaths_unconfined)
            .bool(self.delegated_cgroup)
            .str(&self.limits);
        self.mode.encode(&mut e);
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
    /// In-container mount: `/checkout` or under `/inputs/`, nothing else.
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
    /// Run-mode kind, repeated from the profile for the same reason:
    /// the coordinator refuses cache and credit without seeing store or
    /// gateway payloads. The worker checks kind and network agree with
    /// its profile before running; a disagreement is a bug, not a mode.
    pub mode: String,
    /// Executor kind repeated; machine isn't cacheable/reproducible.
    pub executor: String,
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
        check_mode_network(&self.mode, &self.network)?;
        if !matches!(self.executor.as_str(), "podman" | "docker" | "machine") {
            return Err(bad("job executor"));
        }
        if self.executor == "machine" && (self.mode != "hermetic" || self.network != "none") {
            return Err("machine-mode-unproven: cached and re-gateway refuse".into());
        }
        let r = &self.resources;
        let input_ok = |i: &InputRef| {
            safe_mount(&i.mount)
                // An allowlist, not a denylist: submitter content may
                // land only where the sandbox expects inputs, never over
                // a system tree, the mode's /cache, or the output root.
                && (i.mount == "/checkout" || i.mount.starts_with("/inputs/"))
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
        let disjoint = !prefix_conflict(mounts.iter().copied());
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
            || prefix_conflict(self.outputs.iter().map(|o| o.path.as_str()))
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

    /// Whether a result for this manifest may ever enter the farm
    /// action cache or be served to another job. Hermetic network-off
    /// only, and that isn't a credit cap: the action key can't pin
    /// mutable cache contents, so serving one job's warm result to
    /// another would launder them, while buck-re already has RE's
    /// cache. Everything else about a hit (verification, expiry, who
    /// asks) is [`cache_hit`]'s.
    pub fn cacheable(&self) -> bool {
        self.executor != "machine" && self.mode == "hermetic" && self.network == "none"
    }

    /// What kind of evidence this job's result is, validating first so
    /// an unmodelled combination has no credit to be trusted by
    /// accident. Cache and replica wiring ask here, never the class.
    pub fn credit(&self) -> Result<ResultCredit, String> {
        self.validate()?;
        Ok(match self.mode.as_str() {
            "cached" => ResultCredit::NonHermeticCached,
            "buck-re" => ResultCredit::RemoteExecution,
            _ if self.executor == "machine" => ResultCredit::UndeclaredNetwork,
            _ if self.network == "none" => ResultCredit::Reproducible,
            _ => ResultCredit::UndeclaredNetwork,
        })
    }

    /// Whether ordinary CI and the ledger may count this run in full.
    ///
    /// A warm kache or cargo run counts exactly as a hermetic one
    /// does. Hermetic runs stay available for the claims that need
    /// them — an action-cache entry, a verification quorum, a release
    /// or reproducible-artifact receipt, or a consumer that explicitly
    /// demands a clean run — and ordinary validation isn't required
    /// to pay for one. The receipt is what keeps the trade honest, so
    /// it isn't optional decoration: a cached run without a valid
    /// [`CacheReceipt`] refuses by name here rather than counting
    /// quietly, and a run that poked no holes refuses a receipt that
    /// says it did.
    ///
    /// `false` means an undeclared network, and nothing else.
    /// Remote execution refuses by name instead, because it's
    /// neither reproducible nor worthless: farmd can't see RE action
    /// or platform digests yet, and recording those is what could
    /// promote it in a new decision. A `false` here would have read
    /// as "doesn't count" to every boolean caller, whatever this
    /// paragraph said, so wiring has to confront the open question
    /// rather than inherit an answer nobody gave.
    pub fn earns_full_ci_credit(&self, receipt: Option<&CacheReceipt>) -> Result<bool, String> {
        let credit = self.credit()?;
        if credit != ResultCredit::NonHermeticCached {
            if receipt.is_some() {
                return Err(format!(
                    "cache-receipt-unexpected: mode {:?} network {:?} poked no cache holes",
                    self.mode, self.network
                ));
            }
            if credit == ResultCredit::RemoteExecution {
                return Err(
                    "full-ci-credit-buck-re: RE computed or cache-answered this and farmd \
                     can't see its action or platform digests yet, so ordinary CI credit \
                     for buck-re is undecided rather than refused"
                        .into(),
                );
            }
            return Ok(credit == ResultCredit::Reproducible);
        }
        let receipt = receipt.ok_or_else(|| {
            "cache-receipt-missing: a cached run counts in full only beside the \
             non-hermetic assumptions it ran under"
                .to_string()
        })?;
        receipt.validate(self)?;
        Ok(true)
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
            .str(&self.mode)
            .str(&self.executor)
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

/// Where a persistent target came from, and who owned it while the
/// job ran. Logical identities only: a host path would leak one box's
/// layout into every ledger that copies the row, and it isn't stable
/// enough to mean anything a month later anyway.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TargetProvenance {
    /// Logical directory identity on the caching filesystem.
    pub id: String,
    /// `slot`, `agent`, `farmd`, or `coordinator`: whose directory
    /// this was before the job.
    pub origin: String,
    /// Owner before the handoff.
    pub owner_before: String,
    /// Owner for the duration of the job, ordinarily the worker.
    pub job_owner: String,
    /// The exclusive lease the job held. A target with no lease isn't
    /// a handoff, it's a shared writable tree.
    pub lease_id: String,
    /// `quiesced` (the origin stopped writing), `reflink-snapshot`
    /// (the job owned its own copy outright), or `farmd-root`.
    pub handoff: String,
    /// `kache` or `plain`: whether the profile fingerprint the pair
    /// is keyed to carries the wrapper. There is no marker file,
    /// whatever this field's name suggests — a wrapper toggle changes
    /// the fingerprint, so it's a different pair rather than a label
    /// to disagree with. Cargo doesn't rebuild on a toggle, which is
    /// why a receipt whose mode disagrees with what ran still refuses.
    pub marker_mode: String,
    /// Logical repository the pair belongs to. A pair never crosses
    /// repositories, so the row names the one it was keyed to rather
    /// than leaving a reader to infer it from the profile.
    pub repository: String,
    /// How the checkout beside the target was materialised:
    /// `cold-clone`, `reused-in-place`, `reflink-snapshot`, or
    /// `quiesced`. This is the half that makes the target worth
    /// anything — the #410 farm-ci-local-cross-host measurement put a
    /// retained target under fresh clones at 97% of plain, because
    /// every source mtime was newer than the target, while the same
    /// target beside a checkout whose mtimes survived ran the real
    /// commits in about half the wall time. A receipt therefore
    /// refuses a retained target under a cold clone outright: the
    /// two are wired together or not at all. Every farmd shape here
    /// also carries the same `.git`: a detached HEAD and exactly the
    /// job's bundle's branch and tag refs, proved at the lease, so
    /// the materialisation word doesn't change what a job may rely
    /// on. The object store can still hold unreachable objects from
    /// earlier bundles of the same submitter and repository.
    /// `quiesced` has no producer yet and owes the same proof before
    /// it gets one.
    pub checkout: String,
    /// `empty` or `retained`: what the target held when the lease
    /// began, measured at the lease rather than remembered from
    /// release. A target whose entry fingerprint isn't the one
    /// release recorded quarantines instead of reaching a receipt,
    /// so an emptied target can't earn a warm row. A cold pair, and a
    /// pair whose target was discarded over its ceiling between
    /// attempts, start empty.
    pub target_state: String,
    /// The commit the checkout was proved at, which must be the
    /// job's own `/checkout` commit. Without it a receipt could
    /// ride a ledger row for a commit the pair never held.
    pub commit: String,
    /// The commit the checkout held before this lease moved it,
    /// absent exactly for a cold clone. Equal to `commit` for a
    /// rerun, which is how a reader tells a rerun's seconds from a
    /// delta's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_commit: Option<String>,
}

/// Which kache store answered, and on what evidence the worker
/// believed it. The identity basis is the doctor's own vocabulary
/// (`py/wrkslots/kachedoctor.py`), not a boolean a profile could
/// assert about itself.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KacheProvenance {
    /// Logical store identity, as the profile named it.
    pub store_id: String,
    /// The custody unit serving that store.
    pub daemon_unit: String,
    /// `fd`, `fd+env`, or `env`: how the doctor proved the unit
    /// serves this store. Anything weaker isn't proof, and wiring
    /// runs plain or refuses instead of recording it here.
    pub identity_basis: String,
    /// `mount-source` or `filesystem-id`: how the store and the
    /// target were shown to share a filesystem, which is what makes
    /// reflinks possible. A btrfs subvolume's `st_dev` can't answer
    /// that question, so it isn't a basis.
    pub same_filesystem_basis: String,
}

/// The non-hermetic assumptions one cached attempt ran under.
///
/// This is the price of full CI credit, and it's paid in the attempt
/// and ledger row itself. A ledger annotation can't move derived
/// state, and [`ResultManifest`] shouldn't carry it either, since
/// replicas vote on that hash and it keeps naming output content
/// only. Someone reading a green row later can see exactly which
/// holes were poked, whose target it was and under which lease, which
/// kache store answered and how that was proved, and which toolchain
/// and flags produced the result — or why kache wasn't used at all.
///
/// What it doesn't do is pin cache contents. Nothing here hashes a
/// store, because a store that changed between two jobs is the whole
/// point of having one. Equality with a plain run is measured by
/// shadow comparisons, not asserted by this record.
///
/// Values are judged as well as keys, since a ledger row gets copied
/// and an allowlist of names would happily carry a registry token
/// under `RUSTFLAGS`. Versions, the target triple, switches, the
/// epoch, and the C compilers have shapes that can't hold a path or
/// an assignment at all. Flags and flag-like environment stay free
/// text, because that's what makes them worth recording, so they
/// refuse secret-shaped names, URLs, home expansions, and absolute
/// paths outside the roots a job container actually has. That isn't
/// a proof that free text contains no credential — a bare word can
/// be anything, and no denylist changes that. The boundary is that
/// wiring builds a receipt only from the profile the worker
/// configured and the environment it set itself, never from anything
/// a job supplied, and this check catches the accidental leak on the
/// way out rather than an operator determined to encode one.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CacheReceipt {
    /// [`CACHE_RECEIPT_SCHEMA`].
    pub schema: String,
    /// The attempt's actual mode: `cached` where it poked at least
    /// one hole, `plain-fallback` where it poked neither. The profile
    /// gives permission; this says what the worker actually did, and a
    /// wrapped target whose store is down is the ordinary way to end
    /// up plain under a cached profile.
    pub mode: String,
    /// The persistent target, where one was mounted. Absent means
    /// cargo built in the attempt's own work.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<TargetProvenance>,
    /// One of [`TARGET_UNUSED_REASONS`], exactly where no persistent
    /// target was mounted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_unused_reason: Option<String>,
    /// The kache store, where one answered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kache: Option<KacheProvenance>,
    /// One of [`KACHE_UNUSED_REASONS`], exactly where kache didn't
    /// run. A fallback nobody recorded is how a broken store stays
    /// hidden behind slow builds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kache_unused_reason: Option<String>,
    /// Cargo version the job ran: `cargo 1.97.1`, with cargo's own
    /// parenthetical commit and date where it reports one. Wiring
    /// normalises anything else down to that shape rather than
    /// copying a tool's banner into the row.
    pub cargo_version: String,
    /// Rustc version the job ran, on the same terms.
    pub rustc_version: String,
    /// Kache version, exactly where kache ran.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kache_version: Option<String>,
    /// Build flags that change what was computed, in order. Bounded,
    /// and a secret-shaped name or a path outside the container
    /// refuses: this row gets copied.
    pub flags: Vec<String>,
    /// Environment that changes what was computed, from
    /// [`CACHE_RECEIPT_ENV_KEYS`] only, with `CARGO_TARGET_DIR`
    /// always present so the row names where cargo actually built.
    pub env: Vec<EnvVar>,
}

fn receipt_line(s: &str, max: usize) -> bool {
    !s.is_empty() && s.len() <= max && !s.chars().any(char::is_control)
}

/// `tool 1.97.1`, optionally with the tool's own `(commit date)` or
/// `(commit)`. The shape does the work here: there's nowhere in it
/// to put a host path or an assignment, so no denylist has to guess.
fn receipt_version_ok(s: &str, tool: &str) -> bool {
    let Some(rest) = s
        .strip_prefix(tool)
        .and_then(|r| r.strip_prefix(' '))
        .filter(|r| receipt_line(r, 96))
    else {
        return false;
    };
    let (version, tail) = match rest.split_once(' ') {
        Some((v, t)) => (v, Some(t)),
        None => (rest, None),
    };
    let mut parts = version.split('.');
    let numbered =
        |p: Option<&str>| p.is_some_and(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()));
    if !numbered(parts.next())
        || !numbered(parts.next())
        || !version
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || ".+-".contains(c))
    {
        return false;
    }
    let Some(tail) = tail else { return true };
    let Some(inner) = tail.strip_prefix('(').and_then(|t| t.strip_suffix(')')) else {
        return false;
    };
    let (commit, date) = match inner.split_once(' ') {
        Some((c, d)) => (c, Some(d)),
        None => (inner, None),
    };
    (7..=40).contains(&commit.len())
        && commit.chars().all(|c| c.is_ascii_hexdigit())
        && date.is_none_or(|d| {
            d.len() == 10
                && d.chars().enumerate().all(|(i, c)| {
                    if i == 4 || i == 7 {
                        c == '-'
                    } else {
                        c.is_ascii_digit()
                    }
                })
        })
}

/// Free text a receipt may carry: build flags and the flag-like
/// environment. Secret-shaped names refuse wherever they appear,
/// because `--cfg token=…` in `RUSTFLAGS` is the registry token
/// under an allowed key. A URL refuses whole, since a cached job has
/// no network and userinfo is the classic way a credential travels.
/// Absolute paths must sit under a root the job container actually
/// has, which refuses `/home/…`, `/data/users/…`, and `/Users/…`
/// without anyone having to enumerate the hosts. A relative path
/// stays allowed, because `-Isrc/include` is ordinary and resolves
/// inside the container anyway.
fn receipt_free_text_ok(s: &str) -> bool {
    let lower = s.to_ascii_lowercase();
    if lower.trim() == "bearer"
        || [
            "token",
            "secret",
            "password",
            "passwd",
            "credential",
            "api-key",
            "api_key",
            "apikey",
            "private-key",
            "private_key",
            "access-key",
            "access_key",
            "--auth",
            "auth=",
            "auth:",
            "authorization=",
            "authorization:",
            "bearer ",
            "-----begin",
            "://",
            "$home",
            "${home}",
            "%home%",
            "~/",
            ":\\",
        ]
        .iter()
        .any(|w| lower.contains(w))
    {
        return false;
    }
    // Assignments, lists, and quoting all hide a path behind a
    // delimiter, so `--sysroot=/home`, `-Wl,-rpath,/home`, and
    // `--remap-path-prefix=/a=/b` have to come apart before the paths
    // in them can be judged at all.
    s.split(|c: char| c.is_whitespace() || c == '\u{1f}' || "=:,;\"'()[]{}<>".contains(c))
        .all(receipt_chunk_ok)
}

fn receipt_chunk_ok(chunk: &str) -> bool {
    if chunk == "~" {
        return false;
    }
    let Some(at) = chunk.find('/') else {
        return true;
    };
    // A path glued to a known path flag is still absolute, and so is
    // an argument file. Any other prefix makes the slash someone
    // else's business: `-Isrc/include` and `dep/feature` aren't host
    // paths, and judging their second segment as a root would refuse
    // ordinary builds.
    let glued = matches!(
        &chunk[..at],
        "-L" | "-I"
            | "-F"
            | "-B"
            | "-o"
            | "-isystem"
            | "-idirafter"
            | "-imacros"
            | "-include"
            | "-isysroot"
            | "-iprefix"
            | "-iwithprefix"
            | "-iquote"
            | "--sysroot"
            | "@"
    );
    if at > 0 && !glued {
        return true;
    }
    let path = &chunk[at..];
    if path == "/" {
        return true;
    }
    !path.split('/').any(|p| p == "..")
        && matches!(
            path[1..].split('/').next(),
            Some(
                "bin"
                    | "build"
                    | "cache"
                    | "checkout"
                    | "dev"
                    | "etc"
                    | "inputs"
                    | "lib"
                    | "lib64"
                    | "opt"
                    | "sbin"
                    | "test"
                    | "tmp"
                    | "usr"
                    | "work"
            )
        )
}

/// A C compiler the receipt may name: a bare image tool or an absolute
/// image path, never arguments. `CC="sccache clang"` is a compiler
/// cache the mode didn't declare, and `CC=/home/…/cc` is a host path
/// besides.
fn receipt_program_ok(s: &str) -> bool {
    if compiler_cache(s) {
        return false;
    }
    if s.starts_with('/') {
        safe_mount(s) && image_path(s)
    } else {
        !s.is_empty()
            && s.len() <= 128
            && !s.starts_with('.')
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || "._+-".contains(c))
    }
}

/// Whether an allowlisted key's value has the shape that key means.
/// The mounts and switches aren't here, because the receipt check
/// already pins each of those exactly — `CARGO_TARGET_DIR` under
/// `/cache` or `/work`, the kache paths derived from the store, the
/// off switches at `0`, the wrapper in the image — and a second,
/// looser opinion beside those would only be somewhere for the two
/// to disagree.
fn receipt_env_value_ok(key: &str, value: &str) -> bool {
    match key {
        // A triple, never a target-specification path.
        "CARGO_BUILD_TARGET" => safe_id(value),
        "CARGO_INCREMENTAL" => matches!(value, "0" | "1" | "true" | "false"),
        "SOURCE_DATE_EPOCH" => {
            !value.is_empty() && value.len() <= 12 && value.chars().all(|c| c.is_ascii_digit())
        }
        "CC" | "CXX" => receipt_program_ok(value),
        "CFLAGS" | "CXXFLAGS" | "LDFLAGS" | "RUSTFLAGS" | "CARGO_ENCODED_RUSTFLAGS" => {
            receipt_free_text_ok(value)
        }
        _ => true,
    }
}

impl CacheReceipt {
    /// Which holes this attempt poked, `target` before `kache`.
    pub fn holes(&self) -> Vec<&'static str> {
        let mut holes = Vec::new();
        if self.target.is_some() {
            holes.push("target");
        }
        if self.kache.is_some() {
            holes.push("kache");
        }
        holes
    }

    fn env_value(&self, key: &str) -> Option<&str> {
        self.env
            .iter()
            .find(|e| e.key == key)
            .map(|e| e.value.as_str())
    }

    /// Whether this receipt can stand beside `job` in a ledger row.
    ///
    /// The coordinator never sees the profile manifest, so this check
    /// works from the job and the receipt alone: an actual mode that
    /// agrees with the holes, closed vocabularies, versions for
    /// exactly the tools that ran, an allowlisted environment, and a
    /// target mode that agrees with the wrapper. [`Self::check_profile`]
    /// is the worker's own half, where the profile is.
    pub fn validate(&self, job: &JobManifest) -> Result<(), String> {
        job.validate()?;
        if job.mode != "cached" {
            return Err(format!(
                "cache-receipt-mode: job {:?} receipt mode {:?} holes {:?}",
                job.mode,
                self.mode,
                self.holes()
            ));
        }
        self.validate_receipt()?;
        // The pair held this job's commit, proved against the job
        // rather than echoed from the receipt. A target without a
        // git checkout beside it isn't a pair at all.
        if let Some(t) = &self.target {
            let proved = job.inputs.iter().any(|i| {
                i.mount == "/checkout"
                    && i.kind == "git-bundle"
                    && i.commit.as_deref() == Some(t.commit.as_str())
            });
            if !proved {
                return Err(format!(
                    "cache-receipt-checkout: pair {} was proved at {} and the job's /checkout doesn't name that commit",
                    t.id, t.commit
                ));
            }
        }
        Ok(())
    }

    /// Everything the receipt owes on its own, without a job or a
    /// profile to stand beside. Both halves run it, because a worker
    /// check that only compared holes against permission let a junk
    /// schema, contradictory reasons, and no cargo version leave the
    /// box looking checked.
    fn validate_receipt(&self) -> Result<(), String> {
        let actual = if self.holes().is_empty() {
            "plain-fallback"
        } else {
            "cached"
        };
        if self.schema != CACHE_RECEIPT_SCHEMA || self.mode != actual {
            return Err(format!(
                "cache-receipt-mode: receipt schema {:?} mode {:?} holes {:?} (want {actual:?})",
                self.schema,
                self.mode,
                self.holes()
            ));
        }
        if self.target.is_some() == self.target_unused_reason.is_some()
            || self
                .target_unused_reason
                .as_deref()
                .is_some_and(|r| !TARGET_UNUSED_REASONS.contains(&r))
            || (self.target_unused_reason.as_deref() == Some("wrapped-target-store-down")
                && self.kache.is_some())
        {
            return Err(format!(
                "cache-receipt-target: persistent target {} unused {:?} \
                 (one closed reason where cargo built in the attempt's work)",
                self.target.is_some(),
                self.target_unused_reason
            ));
        }
        if !receipt_version_ok(&self.cargo_version, "cargo")
            || !receipt_version_ok(&self.rustc_version, "rustc")
            || self.kache.is_some() != self.kache_version.is_some()
            || self
                .kache_version
                .as_deref()
                .is_some_and(|v| !receipt_version_ok(v, "kache"))
            || self.kache.is_some() == self.kache_unused_reason.is_some()
            || self
                .kache_unused_reason
                .as_deref()
                .is_some_and(|r| !KACHE_UNUSED_REASONS.contains(&r))
        {
            return Err(format!(
                "cache-receipt-toolchain: cargo {:?} rustc {:?} kache {:?} unused {:?} \
                 (versions for exactly the tools that ran, one closed reason where kache didn't)",
                self.cargo_version,
                self.rustc_version,
                self.kache_version,
                self.kache_unused_reason
            ));
        }
        if self.flags.len() > 64
            || self
                .flags
                .iter()
                .any(|f| !receipt_line(f, 512) || !receipt_free_text_ok(f))
            || self.env.len() > CACHE_RECEIPT_ENV_KEYS.len()
            || !distinct(&self.env.iter().map(|e| &e.key).collect::<Vec<_>>())
            || self.env.iter().any(|e| {
                !CACHE_RECEIPT_ENV_KEYS.contains(&e.key.as_str())
                    || e.value.len() > 4096
                    || !receipt_env_value_ok(&e.key, &e.value)
                    || e.value.chars().any(|c| {
                        // CARGO_ENCODED_RUSTFLAGS joins its flags with
                        // 0x1f, and that's the one control character
                        // a real value here can hold.
                        c.is_control() && !(e.key == "CARGO_ENCODED_RUSTFLAGS" && c == '\u{1f}')
                    })
            })
        {
            return Err(
                "cache-receipt-env: flags and environment stay bounded, single-line, and \
                 allowlisted, with values in the shape their key means and no secret-shaped \
                 name, URL, or path outside the container"
                    .into(),
            );
        }
        let target_dir = self.env_value("CARGO_TARGET_DIR").unwrap_or("");
        let target_ok = safe_mount(target_dir)
            && if self.target.is_some() {
                target_dir.starts_with("/cache/")
            } else {
                target_dir.starts_with("/work/")
            };
        if !target_ok {
            return Err(format!(
                "cache-receipt-target-dir: CARGO_TARGET_DIR {target_dir:?} with {} persistent target",
                if self.target.is_some() { "a" } else { "no" }
            ));
        }
        if let Some(t) = &self.target {
            if !safe_id(&t.id)
                || !safe_id(&t.owner_before)
                || !safe_id(&t.job_owner)
                || !safe_id(&t.lease_id)
                || !["slot", "agent", "farmd", "coordinator"].contains(&t.origin.as_str())
                || !["quiesced", "reflink-snapshot", "farmd-root"].contains(&t.handoff.as_str())
                || (t.handoff == "farmd-root" && t.origin != "farmd")
                || !["kache", "plain"].contains(&t.marker_mode.as_str())
                || !safe_id(&t.repository)
                || !full_oid(&t.commit)
                || !["empty", "retained"].contains(&t.target_state.as_str())
                // Checkout shape, handoff, previous commit, and
                // target state have to tell one story. The load-
                // bearing clause is the cold one: a retained target
                // under a fresh clone is the shape the measurement
                // rejected, so no wiring gets to record it as a
                // cached run and call the result warm.
                || !matches!(
                    (t.checkout.as_str(), t.handoff.as_str(), &t.previous_commit),
                    ("cold-clone", "farmd-root", None)
                        | ("reused-in-place", "farmd-root", Some(_))
                        | ("reflink-snapshot", "reflink-snapshot", Some(_))
                        | ("quiesced", "quiesced", Some(_))
                )
                || (t.checkout == "cold-clone" && t.target_state != "empty")
                || t.previous_commit.as_deref().is_some_and(|c| !full_oid(c))
            {
                return Err(format!(
                    "cache-receipt-target: id {:?} origin {:?} owners {:?}->{:?} lease {:?} handoff {:?} marker {:?} repository {:?} checkout {:?} target {:?} commit {:?} previous {:?}",
                    t.id,
                    t.origin,
                    t.owner_before,
                    t.job_owner,
                    t.lease_id,
                    t.handoff,
                    t.marker_mode,
                    t.repository,
                    t.checkout,
                    t.target_state,
                    t.commit,
                    t.previous_commit
                ));
            }
            // Cargo can't see a wrapper toggle over a populated
            // target, so either disagreement is a stale answer, not
            // a receipt worth crediting.
            if (t.marker_mode == "kache") != self.kache.is_some() {
                return Err(format!(
                    "cache-receipt-marker: target mode {:?} but kache {} run",
                    t.marker_mode,
                    if self.kache.is_some() {
                        "did"
                    } else {
                        "didn't"
                    }
                ));
            }
        }
        match &self.kache {
            None => {
                if self
                    .env
                    .iter()
                    .any(|e| e.key == "RUSTC_WRAPPER" || e.key.starts_with("KACHE_"))
                {
                    return Err(
                        "cache-receipt-env: kache didn't run, so no wrapper or KACHE_* \
                         variable survived the plain fallback"
                            .into(),
                    );
                }
            }
            Some(k) => {
                let store = self.env_value("KACHE_CACHE_DIR").unwrap_or("");
                if !safe_id(&k.store_id)
                    || !service_unit_ok(&k.daemon_unit)
                    || !["fd", "fd+env", "env"].contains(&k.identity_basis.as_str())
                    || !["mount-source", "filesystem-id"]
                        .contains(&k.same_filesystem_basis.as_str())
                {
                    return Err(format!(
                        "cache-receipt-kache: store {:?} unit {:?} identity {:?} same-filesystem {:?}",
                        k.store_id, k.daemon_unit, k.identity_basis, k.same_filesystem_basis
                    ));
                }
                if !self
                    .env_value("RUSTC_WRAPPER")
                    .is_some_and(kache_wrapper_ok)
                    || !safe_mount(store)
                    || !store.starts_with("/cache/")
                    || self.env_value("KACHE_CONFIG")
                        != Some(format!("{store}/kache.toml").as_str())
                    || self.env_value("KACHE_RUNTIME_DIR") != Some(format!("{store}/run").as_str())
                    || KACHE_OFF_VARS
                        .iter()
                        .any(|v| self.env_value(v) != Some("0"))
                    || (self.target.is_some()
                        && (store == target_dir
                            || target_dir.starts_with(&format!("{store}/"))
                            || store.starts_with(&format!("{target_dir}/"))))
                {
                    return Err(format!(
                        "cache-receipt-env: wrapper {:?} store {store:?} target {target_dir:?} \
                         (image wrapper, disjoint /cache mounts, {KACHE_OFF_VARS:?} all \"0\")",
                        self.env_value("RUSTC_WRAPPER")
                    ));
                }
            }
        }
        Ok(())
    }

    /// The worker's half of the check, before the receipt leaves the
    /// box: the receipt is internally consistent, the attempt used
    /// only what `profile` allowed, and the store it names is the
    /// store the profile named. Actual use may be narrower than
    /// permission, never wider. Callers don't owe a second
    /// [`Self::validate`] call to make this one mean anything.
    pub fn check_profile(&self, profile: &ProfileManifest) -> Result<(), String> {
        profile.validate()?;
        self.validate_receipt()?;
        let mode = &profile.mode;
        if mode.kind != "cached"
            || (self.target.is_some() && mode.target.is_none())
            || (self.kache.is_some() && mode.kache.is_none())
            || matches!((&self.target, &mode.target), (Some(_), Some(t))
                if self.env_value("CARGO_TARGET_DIR") != Some(t.mount.as_str()))
            || matches!((&self.kache, &mode.kache), (Some(r), Some(k))
                if r.store_id != k.id
                    || r.daemon_unit != k.daemon_unit
                    || self.env_value("KACHE_CACHE_DIR") != Some(k.mount.as_str()))
            || (mode.kache.is_none()
                && self.kache_unused_reason.as_deref() != Some("profile-target-only"))
            || (mode.kache.is_some()
                && self.kache_unused_reason.as_deref() == Some("profile-target-only"))
            || (mode.target.is_none()
                && self.target_unused_reason.as_deref() != Some("profile-kache-only"))
            || (mode.target.is_some()
                && self.target_unused_reason.as_deref() == Some("profile-kache-only"))
        {
            return Err(format!(
                "cache-receipt-profile: profile allows target {} kache {}, receipt used {:?} (target {:?}, kache {:?})",
                mode.target.is_some(),
                mode.kache.is_some(),
                self.holes(),
                self.target_unused_reason,
                self.kache_unused_reason
            ));
        }
        Ok(())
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

/// Decide quorum for a reproducible job; any other credit refuses by
/// name before a vote is counted, so agreement can never launder a
/// shared cache store or an RE answer into farm verification. That's
/// a statement about what agreement proves, not about CI credit: a
/// warm run counts in full, and replicas sharing a store still share
/// its failures. Workers are
/// trusted, so this is a determinism check,
/// not a Byzantine vote: any completed dissent blocks caching however
/// large the majority, because a majority of a nondeterministic job is
/// still a coin that came up heads twice. Untrusted capacity needs
/// signed results and a real majority rule, and must not reuse this.
pub fn assess_quorum(
    job: &JobManifest,
    policy: &VerificationPolicy,
    seen: &[Observation],
) -> Result<Quorum, String> {
    if job.credit()? != ResultCredit::Reproducible {
        return Err(format!(
            "quorum-not-reproducible: mode {:?} network {:?} earns no verification replicas",
            job.mode, job.network
        ));
    }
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
        return Err(match job.mode.as_str() {
            "cached" => {
                "cache-cached: the action key can't pin mutable cache contents, so a warm result is never served to another job"
                    .into()
            }
            "buck-re" => "cache-buck-re: RE keeps its own cache; farmd never re-caches it".into(),
            _ => format!(
                "cache-network-not-none: network {:?} inputs are undeclared, never cached",
                job.network
            ),
        });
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

/// The one fingerprint producer. No configuration expresses cached
/// or machine modes yet, so it produces hermetic manifests only and
/// the reference worker advertises its claim; no lease wiring exists. A loaded
/// configuration (`worker::load_config`) is its precondition: slots,
/// trusted submitters and the governor's pids root are load's checks,
/// and a hand-built config gets no promise here. The observed Digest
/// is the runtime's word; nothing proves it resolved an index.
/// Produce from a configuration and profile name. Static refusals
/// precede any runtime call; one preflight then supplies the only
/// image inspection, and custody stays judged in the executor.
pub fn produce_profile_manifest(
    cfg: &crate::shared::WorkerConfig,
    name: &str,
) -> Result<ProfileManifest, String> {
    let profile = cfg.profiles.get(name).ok_or("manifest-profile-unknown")?;
    static_refusal(
        profile,
        cfg.governor.is_some(),
        executor::container_host_set(),
    )?;
    let snapshot = profile.executor.preflight(false, cfg.governor.is_some())?;
    if snapshot.image.arch != snapshot.info.arch {
        return Err("manifest-image-arch-mismatch".into());
    }
    let manifest = produce_inspected(profile, &snapshot.image, cfg.governor.is_some())?;
    manifest.validate_host(executor::container_host_set())?;
    Ok(manifest)
}
/// One profile's advertisement claim, or why it has none.
pub fn manifest_claim(
    cfg: &crate::shared::WorkerConfig,
    name: &str,
) -> Result<crate::ManifestAd, String> {
    let m = produce_profile_manifest(cfg, name)?;
    Ok(crate::ManifestAd {
        mode: m.mode.kind.clone(),
        leased: false,
        fingerprint: m.fingerprint()?,
        image_digest: m.image_digest,
    })
}
/// Machine fingerprint over its separate record.
pub fn machine_fingerprint(m: &executor::MachineShape, argv: &[String]) -> String {
    let mut e = Enc::domain("farmd/machine-manifest/v1");
    e.u64(executor::MACHINE_DELEGATION_VERSION)
        .u64(executor::MACHINE_BUS_MASKING_VERSION)
        .str(&m.platform)
        .hash(&m.guest_sha256)
        .hash(&m.kernel_sha256)
        .u64(m.cpus)
        .u64(m.memory_bytes)
        .u64(m.disk_bytes)
        .count(argv.len());
    for a in argv {
        e.str(
            &a.replace("{checkout}", "/checkout")
                .replace("{work}", "/work"),
        );
    }
    sha256_hex(&e.0)
}
/// Canonical drill invocation.
pub struct MachineInvocation {
    /// Steps.
    pub steps: u64,
    /// CPUs.
    pub cpus: u64,
    /// Extra flags, empty.
    pub extra_flags: Vec<String>,
}
/// Validate shape then invocation.
pub fn machine_invocation(m: &executor::MachineShape) -> Result<MachineInvocation, String> {
    let e = executor::Executor {
        kind: "machine".into(),
        machine: Some(m.clone()),
        ..Default::default()
    };
    e.validate("machine", &["/bin/true".into()])?;
    Ok(MachineInvocation {
        steps: 24.min(m.cpus),
        cpus: 32.min(m.cpus),
        extra_flags: vec![],
    })
}
/// Job declaration fits shape.
pub fn machine_job_fits(m: &executor::MachineShape, r: &ManifestResources) -> Result<(), String> {
    let i = machine_invocation(m)?;
    if r.cpu_millicores > i.cpus * 1000
        || r.memory_bytes > m.memory_bytes
        || r.disk_bytes > m.disk_bytes
    {
        return Err("machine-job-over-shape".into());
    }
    Ok(())
}
/// Wrapper agreement, wired to nothing live yet: re-derive the
/// fingerprint from a loaded config and compare an expectation.
pub fn fingerprint_agrees(
    cfg: &crate::shared::WorkerConfig,
    name: &str,
    expected: &str,
) -> Result<(), String> {
    let got = produce_profile_manifest(cfg, name)?.fingerprint()?;
    if got == expected {
        Ok(())
    } else {
        Err(format!(
            "manifest-fingerprint-mismatch: profile {name} re-derived {got}, expected {expected}"
        ))
    }
}
fn static_refusal(
    profile: &crate::shared::Profile,
    governed: bool,
    container_host: bool,
) -> Result<(), String> {
    if profile.placements != ["foreground"] || profile.classes.iter().any(|x| x == "soak") {
        return Err("manifest-background-unmodelled".into());
    }
    if profile.cpuset {
        return Err("manifest-cpuset-unmodelled".into());
    }
    if profile.executor.kind == "docker" {
        return Err(
            "manifest-docker-unproven: no recorded Docker inspect record proves its Digest arm"
                .into(),
        );
    }
    if profile.executor.kind != "podman" {
        return Err(format!("manifest-no-producer: {}", profile.executor.kind));
    }
    if profile.argv.iter().any(|a| a.contains("{job_id}")) {
        return Err("manifest-job-id-argv".into());
    }
    if !profile
        .executor
        .image
        .as_deref()
        .is_some_and(executor::digest_pinned)
    {
        return Err("manifest-image-not-digest-pinned".into());
    }
    // Every shape validate() owns, before anything spawns. The probe
    // manifest's platform and digest are placeholders for shape
    // checking only and never leave this function.
    build_manifest(profile, "linux/amd64", &"0".repeat(64), governed).validate_host(container_host)
}
fn produce_inspected(
    profile: &crate::shared::Profile,
    inspection: &executor::ImageInspection,
    governed: bool,
) -> Result<ProfileManifest, String> {
    let digest = inspection
        .digest
        .as_deref()
        .ok_or("manifest-image-digest-absent")?;
    let manifest = build_manifest(profile, &inspection.platform, digest, governed);
    manifest.validate()?;
    Ok(manifest)
}
fn build_manifest(
    profile: &crate::shared::Profile,
    platform: &str,
    image_digest: &str,
    governed: bool,
) -> ProfileManifest {
    let e = &profile.executor;
    ProfileManifest {
        schema: PROFILE_SCHEMA.into(),
        sandbox_version: SANDBOX_VERSION,
        executor: e.kind.clone(),
        platform: platform.into(),
        image_digest: image_digest.into(),
        argv: profile
            .argv
            .iter()
            .map(|a| {
                a.replace("{checkout}", "/checkout")
                    .replace("{work}", "/work")
            })
            .collect(),
        env: vec![],
        network: profile.network.clone(),
        pids: e.pids,
        devices: e.devices.clone(),
        capabilities: e.capabilities.clone(),
        identity: e.identity.clone(),
        build_mount: e.build_mount,
        empty_mounts: e.empty_mounts.clone(),
        writable_rootfs: e.writable_rootfs,
        governed,
        seccomp: SeccompPolicy {
            kind: e.seccomp.clone(),
            sha256: None,
        },
        unmask_proc: e.unmask_proc,
        systempaths_unconfined: e.systempaths_unconfined,
        delegated_cgroup: e.delegated_cgroup,
        limits: e.limits.clone(),
        mode: RunMode::hermetic(),
    }
}

#[cfg(test)]
mod producer_tests {
    use super::*;
    #[test]
    fn public_producer_observed_digest_and_refusals() {
        let dir = (0..100)
            .find_map(|_| {
                let d = std::env::temp_dir().join(format!(
                    "farmd-producer-{}-{}",
                    std::process::id(),
                    std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap()
                        .as_nanos()
                ));
                std::fs::create_dir(&d).ok().map(|()| d)
            })
            .expect("unique temp dir");
        let bin = dir.join("podman");
        let info = r#"{"version":{"Version":"1"},"host":{"security":{"rootless":true},"arch":"amd64","cgroupVersion":"v2","cgroupControllers":["cpu","memory","pids"]},"store":{"graphRoot":"/x","graphDriverName":"overlay"}}"#;
        std::fs::write(&bin, format!("#!/bin/sh\necho \"$@\" >> \"$0.log\"\ncase \"$1\" in info) echo '{info}';; run) echo '--cgroups split';; image) cat \"$0.inspect\";; *) exit 9;; esac\n")).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let record = format!(
            r#"{{"Os":"linux","Architecture":"x86_64","Size":123,"Digest":"sha256:{}","RepoDigests":["img@sha256:{}"]}}"#,
            "b".repeat(64),
            "a".repeat(64)
        );
        std::fs::write(dir.join("podman.inspect"), format!("[{record}]")).unwrap();
        let profile: crate::shared::Profile = serde_json::from_value(serde_json::json!({
            "argv": ["/bin/true", "{checkout}", "{work}"], "classes": ["ci"],
            "executor": {"kind": "podman", "image": format!("img@sha256:{}", "a".repeat(64)),
                "binary": bin.to_string_lossy(), "pids": 64, "build_mount": true,
                "empty_mounts": ["/test"], "seccomp": "unconfined", "unmask_proc": true,
                "systempaths_unconfined": true, "delegated_cgroup": true}
        }))
        .unwrap();
        let cfg_json = serde_json::json!({
            "state_dir": dir.to_string_lossy(), "slots": 1, "cpus": 4,
            "memory_bytes": 17179869184u64, "disk_bytes": 107374182400u64,
            "allowed_submitters": ["me"],
            "profiles": {"ci": {"argv": ["/bin/true", "{checkout}", "{work}"], "classes": ["ci"],
                "executor": {"kind": "podman", "image": format!("img@sha256:{}", "a".repeat(64)),
                    "binary": bin.to_string_lossy(), "pids": 64, "build_mount": true,
                    "empty_mounts": ["/test"], "seccomp": "unconfined", "unmask_proc": true,
                    "systempaths_unconfined": true, "delegated_cgroup": true}}},
            "governor": {"profile": "devserver", "disk_quota": "ext4-image"}});
        std::fs::write(dir.join("config.json"), cfg_json.to_string()).unwrap();
        let mut cfg = crate::worker::load_config(&dir.join("config.json")).unwrap();
        let m = produce_profile_manifest(&cfg, "ci").unwrap();
        assert_eq!(m.image_digest, "b".repeat(64));
        assert!(m.governed && m.delegated_cgroup);
        assert_eq!(m.argv, ["/bin/true", "/checkout", "/work"]);
        assert_eq!(
            m.fingerprint().unwrap(),
            "75b3f945247e797de058e2cbe403b6b515910118dea00813d33edd98efe362c5"
        );
        assert!(
            m.validate_host(true).is_err(),
            "CONTAINER_HOST shape slipped"
        );
        let log = std::fs::read_to_string(dir.join("podman.log")).unwrap();
        assert_eq!(
            log,
            format!(
                "info --format json\nrun --help\nimage inspect img@sha256:{}\n",
                "a".repeat(64)
            )
        );
        assert_eq!(log.matches("image inspect").count(), 1, "{log}");
        assert!(produce_profile_manifest(&cfg, "nope")
            .unwrap_err()
            .contains("unknown"));
        // Inspection refusals through the public call.
        for (body, want) in [
            (
                format!(
                    "[{}]",
                    record.replace(&format!(r#""Digest":"sha256:{}","#, "b".repeat(64)), "")
                ),
                "image-digest-absent",
            ),
            (
                format!("[{}]", record.replace(&"b".repeat(64), "xyz")),
                "image-digest-absent",
            ),
            ("[]".into(), "image-inspect-records"),
            (format!("[{record},{record}]"), "image-inspect-records"),
            ("{}".into(), "image-inspect-records"),
        ] {
            std::fs::write(dir.join("podman.inspect"), body).unwrap();
            let e = produce_profile_manifest(&cfg, "ci").unwrap_err();
            assert!(e.contains(want), "{e} want {want}");
        }
        // Static refusals spawn nothing.
        let before = std::fs::read_to_string(dir.join("podman.log")).unwrap();
        type Case = (fn(&mut crate::shared::Profile), &'static str);
        let cases: Vec<Case> = vec![
            (|p| p.placements = vec![], "background"),
            (
                |p| p.placements = vec!["foreground".into(), "background".into()],
                "background",
            ),
            (|p| p.classes = vec!["soak".into()], "background"),
            (|p| p.cpuset = true, "cpuset"),
            (|p| p.executor.kind = "host".into(), "no-producer"),
            (|p| p.executor.kind = "oci-runner".into(), "no-producer"),
            (|p| p.executor.kind = "docker".into(), "docker-unproven"),
            (|p| p.argv[0] = "true".into(), "bad"),
            (|p| p.executor.pids = 0, "bad"),
            (|p| p.network = "bogus".into(), "bad"),
            (|p| p.argv.push("{job_id}".into()), "job-id"),
            (
                |p| p.executor.image = Some("img:latest".into()),
                "not-digest-pinned",
            ),
        ];
        for (mutate, want) in cases {
            let mut x = profile.clone();
            mutate(&mut x);
            cfg.profiles.insert("ci".into(), x);
            let e = produce_profile_manifest(&cfg, "ci").unwrap_err();
            assert!(e.contains(want), "{e} want {want}");
        }
        assert_eq!(
            std::fs::read_to_string(dir.join("podman.log")).unwrap(),
            before
        );
        // Egress under a container host, statically.
        let mut eg = profile.clone();
        eg.network = "egress".into();
        eg.executor.seccomp = "runtime-default".into();
        eg.executor.unmask_proc = false;
        eg.executor.systempaths_unconfined = false;
        eg.executor.delegated_cgroup = false;
        assert!(static_refusal(&eg, false, true)
            .unwrap_err()
            .contains("egress-unenforceable"));
        assert!(static_refusal(&eg, false, false).is_ok());
        // Mutually exclusive shapes, each its own loaded config.
        std::fs::write(dir.join("podman.inspect"), format!("[{record}]")).unwrap();
        let variant = |name: &str, extra: serde_json::Value, governed: bool| {
            let mut ex = serde_json::json!({"kind": "podman",
                "image": format!("img@sha256:{}", "a".repeat(64)), "binary": bin.to_string_lossy()});
            ex.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            let mut c = serde_json::json!({"state_dir": dir.to_string_lossy(), "slots": 1, "cpus": 4,
                "memory_bytes": 17179869184u64, "disk_bytes": 107374182400u64, "allowed_submitters": ["me"],
                "profiles": {"ci": {"argv": ["/bin/true"], "classes": ["ci"], "executor": ex}}});
            if governed {
                c["governor"] =
                    serde_json::json!({"profile": "devserver", "disk_quota": "ext4-image"});
            }
            let f = dir.join(name);
            std::fs::write(&f, c.to_string()).unwrap();
            produce_profile_manifest(&crate::worker::load_config(&f).unwrap(), "ci").unwrap()
        };
        let m = variant(
            "dev.json",
            serde_json::json!({"devices": [{"path": "/dev/kvm", "access": "rw"}]}),
            false,
        );
        assert_eq!(
            (m.devices[0].path.as_str(), m.devices[0].access.as_str()),
            ("/dev/kvm", "rw")
        );
        let m = variant(
            "id.json",
            serde_json::json!({"identity": {"size": 65536, "uid": 0, "gid": 0},
            "capabilities": ["CHOWN"], "writable_rootfs": true}),
            true,
        );
        let id = m.identity.unwrap();
        assert_eq!((id.size, id.uid, id.gid), (65536, 0, 0));
        assert!(m.writable_rootfs);
        assert_eq!(m.capabilities, ["CHOWN"]);
        // Docker preflight: custody alone, digest absent, never invented.
        let dbin = dir.join("docker");
        std::fs::write(&dbin, "#!/bin/sh\ncase \"$1\" in info) echo '{\"ServerVersion\":\"1\",\"SecurityOptions\":[\"name=rootless\"],\"DockerRootDir\":\"/x\",\"Driver\":\"overlay\",\"Architecture\":\"x86_64\",\"CgroupVersion\":\"2\"}';; image) cat \"$0.inspect\";; *) exit 9;; esac\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&dbin, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let mut dp = profile.clone();
        dp.executor.kind = "docker".into();
        dp.executor.binary = Some(dbin.to_string_lossy().into_owned());
        for body in [
            record.replace(&format!(r#""Digest":"sha256:{}","#, "b".repeat(64)), ""),
            record.replace(&"b".repeat(64), "xyz"),
        ] {
            std::fs::write(dir.join("docker.inspect"), format!("[{body}]")).unwrap();
            assert_eq!(
                dp.executor.preflight(false, false).unwrap().image.digest,
                None
            );
        }
        cfg.profiles.insert("ci".into(), profile.clone());
        assert!(fingerprint_agrees(
            &cfg,
            "ci",
            &produce_profile_manifest(&cfg, "ci")
                .unwrap()
                .fingerprint()
                .unwrap()
        )
        .is_ok());
        assert!(fingerprint_agrees(&cfg, "ci", &"0".repeat(64))
            .unwrap_err()
            .contains("mismatch"));
        let claim = manifest_claim(&cfg, "ci").unwrap();
        assert_eq!((claim.mode.as_str(), claim.leased), ("hermetic", false));
        let mut h = profile.clone();
        h.executor.kind = "host".into();
        h.executor.image = None;
        cfg.profiles.insert("h".into(), h);
        assert!(manifest_claim(&cfg, "h")
            .unwrap_err()
            .contains("no-producer"));
        let mut r = profile.clone();
        r.executor.image = Some("img:latest".into());
        cfg.profiles.insert("r".into(), r);
        assert!(manifest_claim(&cfg, "r").is_err());
        let claims = std::collections::BTreeMap::from([("ci".to_string(), claim.clone())]);
        let ad = crate::worker::advertise(&cfg, &[], None, &[], &claims);
        let ci = ad.profiles.iter().find(|x| x.name == "ci").unwrap();
        assert_eq!(
            ci.manifest.as_ref().unwrap().fingerprint,
            "75b3f945247e797de058e2cbe403b6b515910118dea00813d33edd98efe362c5"
        );
        assert_eq!(ci.manifest.as_ref().unwrap().image_digest, "b".repeat(64));
        assert_eq!(
            ad.profiles
                .iter()
                .map(|x| x.name.as_str())
                .collect::<Vec<_>>(),
            ["ci", "h", "r"]
        );
        assert!(ad
            .profiles
            .iter()
            .filter(|x| x.name != "ci")
            .all(|x| x.manifest.is_none()));
        let shape = executor::MachineShape {
            guest_sha256: "a".repeat(64),
            kernel_sha256: "b".repeat(64),
            platform: "linux/amd64".into(),
            cpus: 8,
            memory_bytes: 1 << 30,
            disk_bytes: 1 << 31,
        };
        let fp = machine_fingerprint(&shape, &["/bin/true".into()]);
        let mut changed = shape.clone();
        changed.kernel_sha256 = "c".repeat(64);
        assert_ne!(fp, machine_fingerprint(&changed, &["/bin/true".into()]));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
