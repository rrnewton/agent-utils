//! Trusted arbitrary jobs: the schema, grant, and refusal core (#3325
//! farmd-trusted-jobs).
//!
//! A submitter signs each arbitrary job with their own Ed25519 key and
//! carries a short-lived grant certificate the farm authority signed.
//! The coordinator checks the pair early, while the execute box checks
//! it again against its pinned authority key, trust mode,
//! classification, and hard bounds before it pulls an image or spawns
//! anything. That last check is the point: HTCondor's `WRITE` token and
//! the coordinator's state directory shouldn't by themselves be enough
//! to invent a submitter, because the transferred envelope isn't
//! authenticated by farmd at all today.
//!
//! This module is the contract, and no backend runs arbitrary work
//! through it yet. Submit refuses the shape as
//! `trusted-scheduler-unproven` after schema validation, and both
//! execute surfaces verify the authorization before tier or veto and
//! then refuse by the same name, so a hand-edited envelope already
//! meets the real refusals in the real order. The reference-queue
//! wiring, the CLI spellings, capability matching, bounded image pull,
//! and one shared wire version with the politeness lane (#3326
//! farmd-politeness) are the slices behind this one; `WIRE` doesn't
//! move here, because the first v5 binary has to parse both lanes'
//! optional fields.
//!
//! Signatures are over a length-prefixed, domain-separated encoding,
//! never over JSON, for the reason `manifest` gives: field order,
//! escaping, and number spelling are serializer choices, and a
//! signature must not change when a serializer does. Records may be
//! stored as JSON; they're validated, then re-encoded to be judged.

use crate::shared::WorkerConfig;
use crate::*;
use std::io::{Read as _, Write as _};

/// Classes the trusted schema may name: [`CLASSES`] plus `soak`, a
/// fifth class below backfill rather than a trait or a governor state.
/// Runnable classes stay the four until the politeness lane lands
/// soak's slot shape and accounting, so a grant or a capability may
/// name soak here while no static fit admits it yet.
pub const SCHEMA_CLASSES: [&str; 5] = ["ci", "benchmark", "batch", "backfill", "soak"];
/// Submitter grant certificate schema, and its signing domain.
pub const GRANT_SCHEMA: &str = "farmd/submitter-grant/v1";
/// Per-job authorization schema, and its signing domain.
pub const AUTHORIZATION_SCHEMA: &str = "farmd/job-authorization/v1";
/// Default grant lifetime the issue command should offer, milliseconds.
pub const DEFAULT_GRANT_MS: u64 = 30 * 86_400_000;
/// Longest grant this core signs or accepts. An offline execute box
/// can't learn about a revocation until its config changes, so expiry
/// is the bound there and an unbounded certificate isn't a shape.
pub const MAX_GRANT_MS: u64 = 366 * 86_400_000;
/// Longest per-job authorization, milliseconds. A job also never
/// outlives its grant.
pub const MAX_AUTHORIZATION_MS: u64 = 7 * 86_400_000;
/// Clock allowance for an `issued_ms` slightly ahead of this box, the
/// same thirty seconds the capacity staleness check allows. Expiry
/// gets no allowance.
pub const CLOCK_SKEW_MS: u64 = 30_000;
/// Cached image digests one advertisement may carry. Past the cap the
/// capability drops rather than truncating into a claim nobody made.
pub const MAX_AD_IMAGE_DIGESTS: usize = 256;
/// How long a cached-digest list stays eligibility evidence. Its clock
/// is its own: a dead image listing must not stale the capacity or
/// band facts beside it, and the reverse holds too.
pub const IMAGE_CACHE_TTL_MS: u64 = 10 * 60_000;

/// One arbitrary container command, the optional sibling of a profile
/// name in [`SubmitBody`]. The submitter chooses image, command, and
/// environment; everything about namespaces, mounts, limits, and
/// custody stays farmd's, so there's deliberately no mount, device,
/// capability, user, or working-directory field here.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArbitraryJob {
    /// Digest-pinned image, judged by [`executor::digest_pinned`] so
    /// there's one spelling of a pinned image in the tree.
    pub image: String,
    /// Exact argv, or the image's own entrypoint with args.
    pub command: JobCommand,
    /// Environment, never secrets: records, spools, and logs aren't
    /// secret storage. Farmd's thread-cap variables override these at
    /// spawn, and `FARMD_*` is reserved.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
}

/// What runs inside the container. Argv is literal: the wiring slice
/// must not expand the profile placeholders (`{checkout}`, `{work}`,
/// `{job_id}`) in a submitter's command, since quietly rewriting it
/// would be a surprise and the in-container paths are fixed anyway.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JobCommand {
    /// `argv` or `image-entrypoint`.
    pub kind: String,
    /// Exact argv for `argv`, shell included only where the submitter
    /// named one (`["/bin/sh", "-lc", ...]` is the `--cmd` sugar).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub argv: Vec<String>,
    /// Args for the image's own entrypoint.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
}

/// An authority-signed grant certificate. It names ceilings rather
/// than a boolean, because trusted for a diagnostic and trusted for a
/// week of batch work aren't the same permission. Workers pin only
/// the authority's public key, so adding a submitter touches no
/// worker at all.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SubmitterGrant {
    /// [`GRANT_SCHEMA`].
    pub schema: String,
    /// Submitter identity, judged against the token id or the backend
    /// config's submitter, never taken from the job alone.
    pub submitter: String,
    /// The submitter's Ed25519 public key, 64 lowercase hex.
    pub public_key: String,
    /// Whether arbitrary work is granted at all. A certificate without
    /// it may still name ceilings for a later shape; this core refuses
    /// arbitrary work under it by name.
    pub arbitrary: bool,
    /// Classes granted, from [`SCHEMA_CLASSES`]. A class this binary
    /// doesn't know refuses the whole certificate, since its ceilings
    /// can't be judged for work nobody here can describe.
    pub classes: Vec<String>,
    /// Networks granted. Jobs still refuse host and egress in v1,
    /// whatever a certificate says.
    pub networks: Vec<String>,
    /// Classifications granted, never `undecided`.
    pub classifications: Vec<String>,
    /// Image name prefixes granted; `null` means any digest-pinned
    /// image. A prefix matches only at a component boundary.
    #[serde(default)]
    pub image_prefixes: Option<Vec<String>>,
    /// Per-job CPU ceiling, millicores.
    pub max_cpu_millicores: u64,
    /// Per-job memory ceiling, bytes.
    pub max_memory_bytes: u64,
    /// Per-job disk ceiling, bytes.
    pub max_disk_bytes: u64,
    /// Per-job wall timeout ceiling, seconds.
    pub max_timeout_secs: u64,
    /// Issue time, epoch milliseconds.
    pub issued_ms: u64,
    /// Expiry, epoch milliseconds, exclusive.
    pub expires_ms: u64,
    /// Authority signature over every field above, 128 lowercase hex.
    pub signature: String,
}

/// The submitter's signature over one finished spec, riding beside
/// the spec in [`Job`] rather than inside it. A resubmit signs at a
/// new time, so a signature inside the body would change
/// `body_sha256` and turn an honest retry into an
/// `idempotency-conflict`.
///
/// The signature binds the spec (input bundle hash included, filled
/// by the client before signing), the submitter, the grant hash, and
/// the validity window. It doesn't bind the job id, because the
/// client submits before either backend assigns one: a `WRITE` holder
/// could replay a signed envelope at the schedd inside its window and
/// run the same work again. It's the same work the submitter
/// authorized, bounded by expiry and the box's envelope, and v1 names
/// that rather than inventing a global seen-nonce service.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JobAuthorization {
    /// [`AUTHORIZATION_SCHEMA`].
    pub schema: String,
    /// The grant certificate the job runs under.
    pub grant: SubmitterGrant,
    /// Signing time, epoch milliseconds.
    pub issued_ms: u64,
    /// Expiry, epoch milliseconds, exclusive, at most seven days out
    /// and never past the grant.
    pub expires_ms: u64,
    /// Submitter signature, 128 lowercase hex.
    pub signature: String,
}

fn networks_none() -> Vec<String> {
    vec!["none".into()]
}
fn image_pull_never() -> String {
    "never".into()
}
fn max_timeout_default() -> u64 {
    86_400
}

/// A worker's trust mode, the optional `jobs` block in its config.
/// Absent means today's profile-only behaviour exactly: silently
/// turning every deployed profile worker into an arbitrary-command
/// worker on upgrade would be a trust change nobody consented to.
/// New onboarding writes trusted mode, and the operator opts an old
/// box in once, after which no workload needs another edit.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JobsConfig {
    /// `trusted` or `profile-only`. A profile-only box refuses
    /// arbitrary work even when the grant is perfect.
    pub mode: String,
    /// The pinned farm authority public key, required for trusted.
    #[serde(default)]
    pub authority_key: Option<String>,
    /// Classes this box consented to run, from [`SCHEMA_CLASSES`].
    #[serde(default)]
    pub classes: Vec<String>,
    /// Networks consented to; v1 is `none` only.
    #[serde(default = "networks_none")]
    pub networks: Vec<String>,
    /// Image name prefixes consented to; `null` means any
    /// digest-pinned image.
    #[serde(default)]
    pub image_prefixes: Option<Vec<String>>,
    /// `missing` (pull a missing digest into a bounded store) or
    /// `never` (cached digests decide eligibility).
    #[serde(default = "image_pull_never")]
    pub image_pull: String,
    /// Longest wall timeout this box accepts, seconds.
    #[serde(default = "max_timeout_default")]
    pub max_timeout_secs: u64,
    /// The container shape, minus the image the job supplies. The
    /// full executor type rides here on purpose, so a device or an
    /// unconfined flag meets a named refusal at config load instead
    /// of a generic unknown-field parse error.
    #[serde(default)]
    pub executor: executor::Executor,
}

/// What a trusted box advertises: what it can do, rather than what
/// jobs it's named after. The authority appears as a hash, not the
/// key, since a coordinator only needs to know whether a box pins
/// the same authority it verified against.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TrustedAd {
    /// Classes consented to, from [`SCHEMA_CLASSES`].
    pub classes: Vec<String>,
    /// Networks consented to; v1 is `none` only.
    pub networks: Vec<String>,
    /// Executor kind, `podman` in v1.
    pub executor: String,
    /// Host architecture, so a digest for another architecture
    /// doesn't match here by hope.
    pub arch: String,
    /// `missing` or `never`.
    pub image_pull: String,
    /// Cached image digests, 64 lowercase hex each, capped at
    /// [`MAX_AD_IMAGE_DIGESTS`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub image_digests: Vec<String>,
    /// When the digest list was observed, epoch milliseconds. Its
    /// own clock, apart from capacity and band freshness.
    #[serde(default, skip_serializing_if = "is_zero_observed")]
    pub images_observed_ms: u64,
    /// SHA-256 of the pinned authority public key's raw bytes.
    pub authority_sha256: String,
    /// Longest wall timeout accepted, seconds.
    pub max_timeout_secs: u64,
}

fn is_zero_observed(n: &u64) -> bool {
    *n == 0
}

fn bad(what: impl std::fmt::Display) -> String {
    format!("bad-grant: {what}")
}

fn vocabulary(v: &[String], allowed: &[&str], what: &str) -> Result<(), String> {
    if v.is_empty() || !unique(v) || v.iter().any(|s| !allowed.contains(&s.as_str())) {
        return Err(bad(format!(
            "{what} {v:?} (non-empty, distinct, from {allowed:?})"
        )));
    }
    Ok(())
}

/// Whether `prefix` names `image` at a component boundary.
/// `reg/tools` must not quietly grant `reg/tools-evil@sha256:...`,
/// so what follows the prefix is a slash, the digest's `@`, or
/// nothing where the prefix itself ended in a slash.
pub fn image_prefix_matches(prefix: &str, image: &str) -> bool {
    match image.strip_prefix(prefix) {
        Some(rest) => {
            rest.starts_with('/')
                || rest.starts_with('@')
                || (prefix.ends_with('/') && !rest.is_empty())
        }
        None => false,
    }
}

fn image_prefixes_valid(p: &Option<Vec<String>>) -> bool {
    p.as_ref().is_none_or(|v| {
        !v.is_empty()
            && v.len() <= 64
            && unique(v)
            && v.iter().all(|s| {
                !s.is_empty()
                    && s.len() <= 256
                    && !s.contains('@')
                    && !s.starts_with('-')
                    && s.chars()
                        .all(|c| c.is_ascii_alphanumeric() || "._:/-".contains(c))
            })
    })
}

fn image_allowed(p: &Option<Vec<String>>, image: &str) -> bool {
    p.as_ref()
        .is_none_or(|v| v.iter().any(|x| image_prefix_matches(x, image)))
}

/// The environment and command bounds, shared by submit, state load,
/// and the wrapper through [`validate_spec`]. Every refusal keeps the
/// name the design gave it, so a submitter learns which rule the job
/// broke rather than that a record was corrupt.
pub fn validate_arbitrary(spec: &SubmitBody, a: &ArbitraryJob) -> Result<(), String> {
    if !executor::digest_pinned(&a.image) {
        return Err(format!(
            "image-not-digest-pinned: {:?}, want name@sha256:<64 hex>, no tag",
            a.image
        ));
    }
    // Classification covers command, environment, image, input, logs,
    // and outputs together, and arbitrary work must be classified on
    // both backends. The approval-reference rule rides in
    // validate_spec beside the classification itself.
    if spec.classification == "undecided" {
        return Err("classification-undecided: arbitrary work must declare what its command, image, and input may reach".into());
    }
    match spec.network.as_str() {
        "none" => {}
        // A container on the host network can reach loopback services
        // the sandbox exists to keep it away from, so this one is
        // outright rather than unproven.
        "host" => {
            return Err("trusted-host-network-refused: arbitrary work never runs on the host network".into())
        }
        "egress" => {
            return Err("trusted-egress-unproven: the pinned pasta shape is experimental and unproven live; the slice that proves egress lifts this".into())
        }
        _ => {}
    }
    let r = &spec.resources;
    if r.millicores() == 0 || r.memory_bytes == 0 || r.disk_bytes == 0 {
        return Err(format!(
            "trusted-resources-undeclared: arbitrary jobs declare CPU, memory, and disk ({} millicores, {} memory_bytes, {} disk_bytes)",
            r.millicores(), r.memory_bytes, r.disk_bytes
        ));
    }
    let items = match a.command.kind.as_str() {
        "argv" if a.command.args.is_empty() && !a.command.argv.is_empty() => &a.command.argv,
        "image-entrypoint" if a.command.argv.is_empty() => &a.command.args,
        _ => {
            return Err(format!(
                "bad-command: kind {:?} with {} argv and {} args (argv takes a non-empty argv, image-entrypoint takes args only)",
                a.command.kind,
                a.command.argv.len(),
                a.command.args.len()
            ))
        }
    };
    // Tab and newline stay allowed, because a shell command
    // legitimately spans lines; NUL and the rest of the controls
    // have no business in an argv a record will carry.
    if items.len() > 128
        || items.iter().map(|s| s.len()).sum::<usize>() > 32 * 1024
        || items
            .first()
            .is_some_and(|s| a.command.kind == "argv" && s.is_empty())
        || items
            .iter()
            .any(|s| s.chars().any(|c| c.is_control() && c != '\t' && c != '\n'))
    {
        return Err(format!(
            "bad-command: {} items, {} bytes (at most 128 items and 32 KiB, no controls but tab and newline)",
            items.len(),
            items.iter().map(|s| s.len()).sum::<usize>()
        ));
    }
    if a.env.len() > 64 || a.env.values().map(|s| s.len()).sum::<usize>() > 16 * 1024 {
        return Err(format!(
            "env-key-invalid: {} entries, {} value bytes (at most 64 and 16 KiB)",
            a.env.len(),
            a.env.values().map(|s| s.len()).sum::<usize>()
        ));
    }
    for (k, v) in &a.env {
        let mut chars = k.chars();
        let key_ok = chars
            .next()
            .is_some_and(|c| c.is_ascii_uppercase() || c == '_')
            && k.chars()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
            && k.len() <= 128;
        if !key_ok || k.starts_with("FARMD_") || !bounded(v, 16 * 1024) {
            return Err(format!(
                "env-key-invalid: {k:?} (want [A-Z_][A-Z0-9_]*, FARMD_* is reserved)"
            ));
        }
        // Segment-exact, so MONKEY and AUTHOR pass while API_KEY and
        // REGISTRY_TOKEN don't. Farmd can't tell a real token from a
        // test fixture, so it shouldn't try: secrets want a host
        // plugin that fetches them outside the sandbox.
        const CREDENTIAL: [&str; 10] = [
            "TOKEN",
            "TOKENS",
            "SECRET",
            "SECRETS",
            "PASSWORD",
            "PASSWD",
            "CREDENTIAL",
            "CREDENTIALS",
            "KEY",
            "AUTH",
        ];
        if k.split('_').any(|s| CREDENTIAL.contains(&s)) {
            return Err(format!(
                "env-secret-refused: {k} names a credential, and records, spools, and logs aren't secret storage"
            ));
        }
    }
    Ok(())
}

fn window(issued: u64, expires: u64, max: u64, what: &str) -> Result<(), String> {
    if expires <= issued || expires - issued > max {
        return Err(bad(format!(
            "{what} window {issued}..{expires} (non-empty, at most {max} ms)"
        )));
    }
    Ok(())
}

/// Certificate shape, judged before its signature so a malformed
/// grant keeps that name and signature work never runs on unbounded
/// lists.
pub fn validate_grant(g: &SubmitterGrant) -> Result<(), String> {
    if g.schema != GRANT_SCHEMA || !safe_id(&g.submitter) {
        return Err(bad(format!(
            "schema {:?} submitter {:?}",
            g.schema, g.submitter
        )));
    }
    public_key(&g.public_key)
        .map_err(|_| bad("public_key is not an Ed25519 key in 64 lowercase hex"))?;
    if unhex::<64>(&g.signature).is_none() && !g.signature.is_empty() {
        return Err(bad("signature is not 128 lowercase hex"));
    }
    vocabulary(&g.classes, &SCHEMA_CLASSES, "classes")?;
    vocabulary(&g.networks, &NETWORKS, "networks")?;
    vocabulary(
        &g.classifications,
        &["internal-only", "external-approved"],
        "classifications",
    )?;
    if !image_prefixes_valid(&g.image_prefixes)
        || g.max_cpu_millicores == 0
        || g.max_cpu_millicores > 100_000_000
        || g.max_memory_bytes == 0
        || g.max_memory_bytes > 1 << 55
        || g.max_disk_bytes == 0
        || g.max_disk_bytes > 1 << 55
        || !(1..=7 * 86_400).contains(&g.max_timeout_secs)
    {
        return Err(bad(format!(
            "ceilings {} millicores {} memory_bytes {} disk_bytes {} timeout_secs, image_prefixes {:?}",
            g.max_cpu_millicores, g.max_memory_bytes, g.max_disk_bytes, g.max_timeout_secs,
            g.image_prefixes
        )));
    }
    window(g.issued_ms, g.expires_ms, MAX_GRANT_MS, "grant")
}

/// Authorization shape, apart from whether it verifies. Record
/// validation uses this half, since a stored record shouldn't need
/// the box's authority key to be well-formed.
pub fn validate_authorization(a: &JobAuthorization) -> Result<(), String> {
    if a.schema != AUTHORIZATION_SCHEMA || unhex::<64>(&a.signature).is_none() {
        return Err(bad(format!("authorization schema {:?}", a.schema)));
    }
    validate_grant(&a.grant)?;
    if a.grant.signature.is_empty() {
        return Err(bad("grant carries no signature"));
    }
    window(
        a.issued_ms,
        a.expires_ms,
        MAX_AUTHORIZATION_MS,
        "authorization",
    )?;
    if a.expires_ms > a.grant.expires_ms {
        return Err(bad("authorization outlives its grant"));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Keys. The same file shape as the server identity: 64 hex of seed,
// mode 600, created exclusively. `keygen` makes a submitter key and
// the farm authority key alike; the operator keeps the authority
// where they keep other farm secrets, and no worker ever holds it.
// ---------------------------------------------------------------------------

/// Create a private key at `path`, refusing an existing file, and
/// return the public key in 64 lowercase hex.
pub fn keygen(path: &Path) -> Result<String, String> {
    use std::os::unix::fs::OpenOptionsExt as _;
    let mut seed = [0u8; 32];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut seed))
        .map_err(|e| format!("urandom: {e}"))?;
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .map_err(|e| {
            if e.kind() == std::io::ErrorKind::AlreadyExists {
                format!("key-exists: {} (refusing to replace a key)", path.display())
            } else {
                format!("key {}: {e}", path.display())
            }
        })?;
    f.write_all(format!("{}\n", hex(&seed)).as_bytes())
        .and_then(|()| f.sync_all())
        .map_err(|e| format!("key {}: {e}", path.display()))?;
    Ok(hex(ed25519_dalek::SigningKey::from_bytes(&seed)
        .verifying_key()
        .as_bytes()))
}

/// Load a private key file, refusing one other local users can read.
/// The contents never appear in an error or a log line.
pub fn load_signing_key(path: &Path) -> Result<ed25519_dalek::SigningKey, String> {
    use std::os::unix::fs::PermissionsExt as _;
    let mode = std::fs::metadata(path)
        .map_err(|e| format!("key {}: {e}", path.display()))?
        .permissions()
        .mode()
        & 0o777;
    if mode & 0o077 != 0 {
        return Err(format!(
            "key-permissions: {} is {mode:03o}, must be 600",
            path.display()
        ));
    }
    let text = std::fs::read_to_string(path).map_err(|e| format!("key {}: {e}", path.display()))?;
    let seed = unhex::<32>(text.trim())
        .ok_or_else(|| format!("bad-key: {} is not 64 lowercase hex", path.display()))?;
    Ok(ed25519_dalek::SigningKey::from_bytes(&seed))
}

fn public_key(s: &str) -> Result<ed25519_dalek::VerifyingKey, String> {
    ed25519_dalek::VerifyingKey::from_bytes(&unhex::<32>(s).ok_or("want 64 lowercase hex")?)
        .map_err(|e| e.to_string())
}

/// SHA-256 of an authority public key's raw bytes, as advertisements
/// carry it.
pub fn authority_sha256(key: &str) -> Result<String, String> {
    Ok(sha256_hex(public_key(key)?.as_bytes()))
}

// Canonical encoding, following `manifest`: domain plus NUL, integers
// big-endian fixed width, a boolean one byte, a string a u64 length
// then its bytes, a list a u64 count then its items, an option 0 or 1
// then the value. Order is kept exactly as the record carries it,
// because output order is priority and a signature should bind the
// spec the submitter saw, not a tidied cousin of it.
#[derive(Default)]
struct Enc(Vec<u8>);

impl Enc {
    fn domain(d: &str) -> Self {
        let mut e = Enc(d.as_bytes().to_vec());
        e.0.push(0);
        e
    }
    fn u64(&mut self, n: u64) {
        self.0.extend_from_slice(&n.to_be_bytes());
    }
    fn bool(&mut self, b: bool) {
        self.0.push(u8::from(b));
    }
    fn bytes(&mut self, b: &[u8]) {
        self.u64(b.len() as u64);
        self.0.extend_from_slice(b);
    }
    fn str(&mut self, s: &str) {
        self.bytes(s.as_bytes());
    }
    fn list(&mut self, v: &[String]) {
        self.u64(v.len() as u64);
        for s in v {
            self.str(s);
        }
    }
    fn opt_str(&mut self, v: &Option<String>) {
        self.bool(v.is_some());
        if let Some(s) = v {
            self.str(s);
        }
    }
    fn opt_u64(&mut self, v: Option<u64>) {
        self.bool(v.is_some());
        if let Some(n) = v {
            self.u64(n);
        }
    }
    fn opt_list(&mut self, v: &Option<Vec<String>>) {
        self.bool(v.is_some());
        if let Some(l) = v {
            self.list(l);
        }
    }
}

fn grant_bytes(g: &SubmitterGrant) -> Vec<u8> {
    let mut e = Enc::domain(GRANT_SCHEMA);
    e.str(&g.submitter);
    e.str(&g.public_key);
    e.bool(g.arbitrary);
    e.list(&g.classes);
    e.list(&g.networks);
    e.list(&g.classifications);
    e.opt_list(&g.image_prefixes);
    e.u64(g.max_cpu_millicores);
    e.u64(g.max_memory_bytes);
    e.u64(g.max_disk_bytes);
    e.u64(g.max_timeout_secs);
    e.u64(g.issued_ms);
    e.u64(g.expires_ms);
    e.0
}

/// Hash of a signed certificate, signature included, so an
/// authorization binds the exact certificate it was signed under.
pub fn grant_hash(g: &SubmitterGrant) -> String {
    let mut b = grant_bytes(g);
    b.extend_from_slice(g.signature.as_bytes());
    sha256_hex(&b)
}

fn arbitrary_bytes(e: &mut Enc, a: &ArbitraryJob) {
    e.str(&a.image);
    e.str(&a.command.kind);
    e.list(&a.command.argv);
    e.list(&a.command.args);
    e.u64(a.env.len() as u64);
    for (k, v) in &a.env {
        e.str(k);
        e.str(v);
    }
}

/// Every field of the finished spec. A field left out here is a field
/// a `WRITE` holder may edit, so the list is the struct, in order.
fn spec_bytes(e: &mut Enc, s: &SubmitBody) {
    e.str(&s.idempotency_key);
    e.str(&s.label);
    e.str(&s.class);
    e.opt_str(&s.profile);
    e.bool(s.arbitrary.is_some());
    if let Some(a) = &s.arbitrary {
        arbitrary_bytes(e, a);
    }
    e.str(&s.input.kind);
    e.opt_str(&s.input.blob_sha256);
    e.opt_str(&s.input.commit);
    e.opt_str(&s.input.tree);
    e.u64(s.resources.cpus);
    e.opt_u64(s.resources.cpu_millicores);
    e.u64(s.resources.memory_bytes);
    e.u64(s.resources.disk_bytes);
    e.bool(s.resources.exclusive);
    e.list(&s.requirements);
    e.u64(s.timeout_secs);
    e.u64(s.max_attempts);
    e.list(&s.outputs);
    e.str(&s.network);
    e.str(&s.classification);
    e.opt_str(&s.approval_ref);
}

fn authorization_bytes(
    spec: &SubmitBody,
    submitter: &str,
    grant: &SubmitterGrant,
    issued_ms: u64,
    expires_ms: u64,
) -> Vec<u8> {
    let mut e = Enc::domain(AUTHORIZATION_SCHEMA);
    e.str(submitter);
    e.str(&grant_hash(grant));
    e.u64(issued_ms);
    e.u64(expires_ms);
    spec_bytes(&mut e, spec);
    e.0
}

/// Sign a validated certificate with the authority key. The caller
/// fills every field but the signature; a window past
/// [`MAX_GRANT_MS`] refuses here rather than at every execute box.
pub fn issue_grant(
    authority: &ed25519_dalek::SigningKey,
    mut grant: SubmitterGrant,
) -> Result<SubmitterGrant, String> {
    use ed25519_dalek::Signer as _;
    grant.schema = GRANT_SCHEMA.into();
    grant.signature = String::new();
    validate_grant(&grant)?;
    grant.signature = hex(&authority.sign(&grant_bytes(&grant)).to_bytes());
    Ok(grant)
}

/// Sign one finished arbitrary spec under `grant`. The client fills
/// `input.blob_sha256` first, since it has the bundle bytes, and a
/// backend that recomputes a different hash refuses through
/// [`check_input_hash`] instead of quietly signing off on other bytes.
pub fn authorize_job(
    key: &ed25519_dalek::SigningKey,
    grant: SubmitterGrant,
    spec: &SubmitBody,
    submitter: &str,
    issued_ms: u64,
    expires_ms: u64,
) -> Result<JobAuthorization, String> {
    use ed25519_dalek::Signer as _;
    if spec.arbitrary.is_none() {
        return Err("job-shape-missing: only arbitrary work carries an authorization".into());
    }
    validate_spec(spec, true)?;
    if grant.submitter != submitter {
        return Err(format!(
            "grant-submitter-mismatch: grant names {}, job is {submitter}'s",
            grant.submitter
        ));
    }
    if hex(key.verifying_key().as_bytes()) != grant.public_key {
        return Err(
            "grant-submitter-mismatch: the signing key isn't the key the grant names".into(),
        );
    }
    let mut a = JobAuthorization {
        schema: AUTHORIZATION_SCHEMA.into(),
        grant,
        issued_ms,
        expires_ms,
        signature: String::new(),
    };
    window(issued_ms, expires_ms, MAX_AUTHORIZATION_MS, "authorization")?;
    if expires_ms > a.grant.expires_ms {
        return Err(bad("authorization outlives its grant"));
    }
    validate_grant(&a.grant)?;
    if a.grant.signature.is_empty() {
        return Err(bad("grant carries no signature"));
    }
    a.signature = hex(&key
        .sign(&authorization_bytes(
            spec, submitter, &a.grant, issued_ms, expires_ms,
        ))
        .to_bytes());
    Ok(a)
}

/// The signed input hash against the bytes a backend actually holds.
pub fn check_input_hash(spec: &SubmitBody, computed: Option<&str>) -> Result<(), String> {
    if spec.input.blob_sha256.as_deref() == computed {
        Ok(())
    } else {
        Err(format!(
            "input-hash-mismatch: the signature covers {:?}, the bytes here hash to {computed:?}",
            spec.input.blob_sha256
        ))
    }
}

fn check_window(issued: u64, expires: u64, now: u64, what: &str) -> Result<(), String> {
    if now >= expires {
        return Err(format!("{what}-expired: expired at {expires}, now {now}"));
    }
    if issued > now.saturating_add(CLOCK_SKEW_MS) {
        return Err(format!(
            "{what}-not-yet-valid: issued at {issued}, now {now}"
        ));
    }
    Ok(())
}

/// Verify a job authorization against a pinned authority key, and
/// return the grant it runs under. Order is the contract: shape,
/// grant signature and window, submitter, job signature and window,
/// then the grant's ceilings. A tampered command therefore reports
/// `authorization-signature-invalid` whatever else is wrong with the
/// box, which is the finding an operator needs first; tier, veto,
/// and capacity are the caller's, after this returns.
pub fn verify_authorization<'a>(
    spec: &SubmitBody,
    authorization: Option<&'a JobAuthorization>,
    submitter: &str,
    authority_key: &str,
    now: u64,
) -> Result<&'a SubmitterGrant, String> {
    let Some(a) = spec.arbitrary.as_ref() else {
        return Err("job-shape-missing: only arbitrary work carries an authorization".into());
    };
    let auth = authorization
        .ok_or("authorization-absent: arbitrary work carries a submitter-signed authorization")?;
    validate_authorization(auth)?;
    let g = &auth.grant;
    let authority = public_key(authority_key).map_err(|_| {
        "authority-key-absent: the pinned authority key isn't 64 lowercase hex".to_string()
    })?;
    let signature = ed25519_dalek::Signature::from_bytes(
        &unhex::<64>(&g.signature).ok_or("grant-signature-invalid: not 128 lowercase hex")?,
    );
    authority
        .verify_strict(&grant_bytes(g), &signature)
        .map_err(|_| {
            "grant-signature-invalid: the certificate doesn't verify against the pinned authority"
                .to_string()
        })?;
    check_window(g.issued_ms, g.expires_ms, now, "grant")?;
    if g.submitter != submitter {
        return Err(format!(
            "grant-submitter-mismatch: grant names {}, job is {submitter}'s",
            g.submitter
        ));
    }
    let signature = ed25519_dalek::Signature::from_bytes(
        &unhex::<64>(&auth.signature)
            .ok_or("authorization-signature-invalid: not 128 lowercase hex")?,
    );
    public_key(&g.public_key)
        .map_err(|_| bad("public_key"))?
        .verify_strict(
            &authorization_bytes(spec, submitter, g, auth.issued_ms, auth.expires_ms),
            &signature,
        )
        .map_err(|_| {
            "authorization-signature-invalid: the spec doesn't verify against the granted key"
                .to_string()
        })?;
    check_window(auth.issued_ms, auth.expires_ms, now, "authorization")?;
    if !g.arbitrary {
        return Err(format!(
            "grant-refused: arbitrary ({}'s grant doesn't name arbitrary work)",
            g.submitter
        ));
    }
    let r = &spec.resources;
    let refused = if !g.classes.contains(&spec.class) {
        Some(format!("class ({} not in {:?})", spec.class, g.classes))
    } else if !g.networks.contains(&spec.network) {
        Some(format!(
            "network ({} not in {:?})",
            spec.network, g.networks
        ))
    } else if !g.classifications.contains(&spec.classification) {
        Some(format!(
            "classification ({} not in {:?})",
            spec.classification, g.classifications
        ))
    } else if !image_allowed(&g.image_prefixes, &a.image) {
        Some(format!(
            "image ({} outside {:?})",
            a.image, g.image_prefixes
        ))
    } else if r.millicores() > g.max_cpu_millicores
        || r.memory_bytes > g.max_memory_bytes
        || r.disk_bytes > g.max_disk_bytes
    {
        Some(format!(
            "resources ({} millicores {} memory_bytes {} disk_bytes over {} {} {})",
            r.millicores(),
            r.memory_bytes,
            r.disk_bytes,
            g.max_cpu_millicores,
            g.max_memory_bytes,
            g.max_disk_bytes
        ))
    } else if spec.timeout_secs > g.max_timeout_secs {
        Some(format!(
            "timeout ({}s over {}s)",
            spec.timeout_secs, g.max_timeout_secs
        ))
    } else {
        None
    };
    match refused {
        Some(why) => Err(format!("grant-refused: {why}")),
        None => Ok(g),
    }
}

/// A trusted block at config load. Each v1 exclusion refuses here, by
/// name, rather than letting a job discover it: rootless Podman only,
/// network none, cgroup limits required, and no device, identity,
/// capability, writable root, `/build`, empty mount, unconfined
/// anything, or delegated cgroup. Cpuset isn't a field the block
/// carries, so no trusted job can ask for one either.
pub fn validate_jobs(cfg: &WorkerConfig) -> Result<(), String> {
    let Some(j) = &cfg.jobs else { return Ok(()) };
    match j.mode.as_str() {
        "profile-only" => {
            // A dormant authority or class list beside profile-only
            // is a widening waiting for a one-word edit, so the mode
            // takes nothing else.
            if j.authority_key.is_some()
                || !j.classes.is_empty()
                || j.image_prefixes.is_some()
                || j.executor != executor::Executor::default()
            {
                return Err("bad-config: jobs profile-only takes no authority_key, classes, image_prefixes, or executor".into());
            }
            return Ok(());
        }
        "trusted" => {}
        other => {
            return Err(format!(
                "bad-config: jobs mode {other:?} (trusted|profile-only)"
            ))
        }
    }
    let Some(authority) = &j.authority_key else {
        return Err(
            "authority-key-absent: a trusted box pins the farm authority public key".into(),
        );
    };
    public_key(authority).map_err(|_| {
        "authority-key-absent: the pinned authority key isn't 64 lowercase hex".to_string()
    })?;
    // Tierless is the legacy reference shape, and arbitrary code
    // shouldn't inherit it.
    if cfg.data_tier.is_none() {
        return Err("bad-config: a trusted box must declare data_tier".into());
    }
    vocabulary(&j.classes, &SCHEMA_CLASSES, "jobs classes")
        .map_err(|e| e.replacen("bad-grant", "bad-config", 1))?;
    if j.networks != ["none".to_string()] {
        return Err(format!(
            "bad-config: jobs networks {:?} (v1 is [\"none\"] only)",
            j.networks
        ));
    }
    if !image_prefixes_valid(&j.image_prefixes)
        || !(1..=7 * 86_400).contains(&j.max_timeout_secs)
        || !matches!(j.image_pull.as_str(), "missing" | "never")
    {
        return Err(format!(
            "bad-config: jobs image_prefixes {:?} max_timeout_secs {} image_pull {:?}",
            j.image_prefixes, j.max_timeout_secs, j.image_pull
        ));
    }
    let ex = &j.executor;
    if ex.kind != "podman" {
        return Err(format!(
            "trusted-executor-unproven: {} (arbitrary work is rootless podman only; no host, docker, or oci-runner)",
            ex.kind
        ));
    }
    if ex.image.is_some() {
        return Err(
            "bad-config: jobs executor takes no image; the job supplies a digest-pinned one".into(),
        );
    }
    if ex.limits != executor::LIMITS_CGROUP {
        return Err(format!(
            "trusted-limits-refused: {} (arbitrary work requires cgroup CPU, memory, and pids limits)",
            ex.limits
        ));
    }
    let widening = if !ex.devices.is_empty() {
        Some("a device grant")
    } else if ex.identity.is_some() {
        Some("a subordinate identity")
    } else if !ex.capabilities.is_empty() {
        Some("named capabilities")
    } else if ex.writable_rootfs {
        Some("a writable root")
    } else if ex.build_mount {
        Some("a /build mount")
    } else if !ex.empty_mounts.is_empty() {
        Some("an empty mount")
    } else if ex.seccomp != executor::SECCOMP_DEFAULT {
        Some("unconfined seccomp")
    } else if ex.unmask_proc {
        Some("unmasked /proc")
    } else if ex.systempaths_unconfined {
        Some("unconfined system paths")
    } else if ex.delegated_cgroup {
        Some("a delegated cgroup")
    } else {
        None
    };
    if let Some(what) = widening {
        return Err(format!(
            "trusted-widening-refused: jobs executor names {what}; arbitrary work gets the landed recipe through a narrower door than profiles have"
        ));
    }
    if !(1..=65_536).contains(&ex.pids)
        || ex.storage_root.as_ref().is_some_and(|p| !p.is_absolute())
        || ex
            .binary
            .as_ref()
            .is_some_and(|b| b.is_empty() || b.starts_with('-'))
    {
        return Err(format!(
            "bad-config: jobs executor pids {} storage_root {:?} binary {:?}",
            ex.pids, ex.storage_root, ex.binary
        ));
    }
    // Farmd doesn't know an unpacked size before it pulls, so a pull
    // needs a store of its own. Proving that store's quota from the
    // mount and wiring the collector are the pull slice; requiring
    // the root here keeps an unbounded config from ever loading.
    if j.image_pull == "missing" && ex.storage_root.is_none() {
        return Err("image-store-unbounded: image_pull \"missing\" needs an executor storage_root the pull can bound".into());
    }
    Ok(())
}

/// The execute box's whole judgement before capacity: trust mode,
/// authorization and grant, tier, then this box's own consent. The
/// worker's config always wins where the two disagree, because a
/// grant says what the farm allows this person to ask for and the
/// config says what this box consented to run. Veto and admission
/// stay with the caller, after this, and nothing here touches the
/// network or materializes an input.
pub fn vet_execute(cfg: &WorkerConfig, job: &Job, now: u64) -> Result<(), String> {
    let Some(a) = &job.spec.arbitrary else {
        return Ok(());
    };
    let Some(j) = cfg.jobs.as_ref().filter(|j| j.mode == "trusted") else {
        return Err("trusted-mode-refused: this box runs worker-configured profiles only".into());
    };
    let Some(authority) = &j.authority_key else {
        return Err(
            "authority-key-absent: a trusted box pins the farm authority public key".into(),
        );
    };
    verify_authorization(
        &job.spec,
        job.authorization.as_ref(),
        &job.submitter,
        authority,
        now,
    )?;
    if !tier_admits(&job.spec.classification, cfg.data_tier.as_deref()) {
        return Err(format!(
            "data-tier-refused: {} content may not run on a {} worker",
            job.spec.classification,
            cfg.data_tier.as_deref().unwrap_or("tierless")
        ));
    }
    let refused =
        if !cfg.allowed_submitters.is_empty() && !cfg.allowed_submitters.contains(&job.submitter) {
            Some(format!("submitter ({} not allowed here)", job.submitter))
        } else if !j.classes.contains(&job.spec.class) {
            Some(format!("class ({} not in {:?})", job.spec.class, j.classes))
        } else if !j.networks.contains(&job.spec.network) {
            Some(format!(
                "network ({} not in {:?})",
                job.spec.network, j.networks
            ))
        } else if !image_allowed(&j.image_prefixes, &a.image) {
            Some(format!(
                "image ({} outside {:?})",
                a.image, j.image_prefixes
            ))
        } else if job.spec.timeout_secs > j.max_timeout_secs {
            Some(format!(
                "timeout ({}s over this box's {}s)",
                job.spec.timeout_secs, j.max_timeout_secs
            ))
        } else if !job.spec.requirements.iter().all(|l| cfg.labels.contains(l)) {
            Some(format!(
                "labels ({:?} not carried here)",
                job.spec.requirements
            ))
        } else {
            None
        };
    match refused {
        Some(why) => Err(format!("trusted-refused: {why}")),
        None => Ok(()),
    }
}

/// The capability a trusted config advertises, or `None` for a
/// profile-only box and for a digest list past the cap. Dropping the
/// whole capability beats truncating it into a claim nobody made; the
/// box still runs its profiles while its store is over the cap.
pub fn trusted_ad(
    cfg: &WorkerConfig,
    image_digests: &[String],
    images_observed_ms: u64,
) -> Option<TrustedAd> {
    let j = cfg.jobs.as_ref().filter(|j| j.mode == "trusted")?;
    if image_digests.len() > MAX_AD_IMAGE_DIGESTS || image_digests.iter().any(|d| !sha256_id(d)) {
        return None;
    }
    Some(TrustedAd {
        classes: j.classes.clone(),
        networks: j.networks.clone(),
        executor: j.executor.kind.clone(),
        arch: std::env::consts::ARCH.into(),
        image_pull: j.image_pull.clone(),
        image_digests: image_digests.to_vec(),
        images_observed_ms: if image_digests.is_empty() {
            0
        } else {
            images_observed_ms
        },
        authority_sha256: authority_sha256(j.authority_key.as_deref()?).ok()?,
        max_timeout_secs: j.max_timeout_secs,
    })
}

/// Advertisement shape for the trusted block, judged in
/// [`validate_ad`] so a relayed or buggy worker can't advertise a
/// capability the config rules refuse.
pub fn validate_trusted_ad(t: &TrustedAd) -> bool {
    !t.classes.is_empty()
        && unique(&t.classes)
        && t.classes
            .iter()
            .all(|c| SCHEMA_CLASSES.contains(&c.as_str()))
        && t.networks == ["none".to_string()]
        && t.executor == "podman"
        && !t.arch.is_empty()
        && t.arch.len() <= 32
        && matches!(t.image_pull.as_str(), "missing" | "never")
        && t.image_digests.len() <= MAX_AD_IMAGE_DIGESTS
        && t.image_digests.iter().all(|d| sha256_id(d))
        && unique(&t.image_digests)
        && sha256_id(&t.authority_sha256)
        && (1..=7 * 86_400).contains(&t.max_timeout_secs)
}

/// Whether an arbitrary job could ever run on this advertisement.
/// Fit uses the ceiling, never the band in force: a job larger than
/// the active band but inside the idle one queues until the machine
/// goes idle, and a desktop with a zero floor doesn't refuse
/// everything while its owner is present. Governed totals in the
/// advertisement already are the ceiling, which is what makes this
/// the maximum reachable band rather than a second derivation.
/// Admission answers "can it run now" from the current band and
/// in-flight declarations, and its refusals cost no attempt.
///
/// Soak fits nowhere yet. Its cap isn't in the advertisement, and
/// judging it against the maximum band instead would fit a job that
/// can never run; the politeness lane adds the cap and this branch
/// with it. `authority` is the hash the coordinator verified the
/// grant against, so a box pinning another authority doesn't match
/// by class and capacity alone.
pub fn trusted_static_fit(
    ad: &Advertisement,
    spec: &SubmitBody,
    submitter: &str,
    authority: &str,
    now: u64,
) -> bool {
    let (Some(t), Some(a)) = (&ad.trusted, &spec.arbitrary) else {
        return false;
    };
    let r = &spec.resources;
    let digest = a.image.rsplit("sha256:").next().unwrap_or("");
    // A stale digest list closes `never` eligibility without touching
    // capacity freshness: the image may have been collected since.
    // A future stamp past the clock allowance is no evidence either.
    let images_fresh = t.images_observed_ms > 0
        && t.images_observed_ms <= now.saturating_add(CLOCK_SKEW_MS)
        && now.saturating_sub(t.images_observed_ms) <= IMAGE_CACHE_TTL_MS;
    spec.class != "soak"
        && tier_admits(&spec.classification, ad.data_tier.as_deref())
        && (ad.allowed_submitters.is_empty()
            || ad.allowed_submitters.iter().any(|s| s == submitter))
        && t.authority_sha256 == authority
        && t.classes.contains(&spec.class)
        && t.networks.contains(&spec.network)
        && spec.timeout_secs <= t.max_timeout_secs
        && spec.requirements.iter().all(|l| ad.labels.contains(l))
        && (t.image_pull == "missing"
            || (images_fresh && t.image_digests.iter().any(|d| d == digest)))
        && r.millicores() <= ad.millicores()
        && r.memory_bytes <= ad.memory_bytes
        && r.disk_bytes <= ad.disk_bytes
        && ad
            .governor
            .as_ref()
            .is_none_or(|g| g.disk_quota != "none" && r.disk_bytes >= DISK_QUOTA_MIN_BYTES)
}

/// The refusal both backends give arbitrary work until their wiring
/// slice lands, in the `*-scheduler-unproven` family the wrapper
/// already speaks. It comes after schema validation at submit and
/// after authorization at the execute box, so the real names stay
/// reachable and this one only answers a job that passed them.
pub const TRUSTED_UNPROVEN: &str = "trusted-scheduler-unproven: the schema, grants, and refusals are in (#3325 farmd-trusted-jobs), but no backend runs arbitrary work yet; name a worker-configured profile";

#[cfg(test)]
mod tests {
    use super::*;

    /// A named mutation table: each entry breaks one thing, and the
    /// test expects the refusal to keep that entry's name.
    type Mutations<T> = Vec<(&'static str, Box<dyn Fn(&mut T)>)>;

    const NOW: u64 = 1_800_000_000_000;
    const IMAGE: &str = "registry.example/tools@sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    fn authority() -> ed25519_dalek::SigningKey {
        ed25519_dalek::SigningKey::from_bytes(&[7; 32])
    }
    fn alice() -> ed25519_dalek::SigningKey {
        ed25519_dalek::SigningKey::from_bytes(&[9; 32])
    }
    fn pubkey(k: &ed25519_dalek::SigningKey) -> String {
        hex(k.verifying_key().as_bytes())
    }
    fn grant() -> SubmitterGrant {
        issue_grant(
            &authority(),
            SubmitterGrant {
                schema: String::new(),
                submitter: "alice".into(),
                public_key: pubkey(&alice()),
                arbitrary: true,
                classes: vec!["ci".into(), "batch".into(), "soak".into()],
                networks: vec!["none".into()],
                classifications: vec!["internal-only".into()],
                image_prefixes: Some(vec!["registry.example".into()]),
                max_cpu_millicores: 4_000,
                max_memory_bytes: 4 << 30,
                max_disk_bytes: 8 << 30,
                max_timeout_secs: 3_600,
                issued_ms: NOW - 1_000,
                expires_ms: NOW + DEFAULT_GRANT_MS,
                signature: String::new(),
            },
        )
        .unwrap()
    }
    fn spec() -> SubmitBody {
        SubmitBody {
            idempotency_key: "k1".into(),
            label: "uname".into(),
            class: "ci".into(),
            profile: None,
            arbitrary: Some(ArbitraryJob {
                image: IMAGE.into(),
                command: JobCommand {
                    kind: "argv".into(),
                    argv: vec!["/usr/bin/uname".into(), "-a".into()],
                    args: vec![],
                },
                env: [("RUST_LOG".to_string(), "info".to_string())].into(),
            }),
            input: Input {
                kind: "none".into(),
                blob_sha256: None,
                commit: None,
                tree: None,
            },
            resources: Resources {
                cpus: 1,
                cpu_millicores: Some(1_000),
                memory_bytes: 1 << 30,
                disk_bytes: 1 << 30,
                exclusive: false,
            },
            requirements: vec![],
            timeout_secs: 600,
            max_attempts: 2,
            outputs: vec!["out.txt".into()],
            network: "none".into(),
            classification: "internal-only".into(),
            approval_ref: None,
        }
    }
    fn signed(s: &SubmitBody) -> JobAuthorization {
        authorize_job(&alice(), grant(), s, "alice", NOW - 500, NOW + 86_400_000).unwrap()
    }
    fn verify(s: &SubmitBody, a: &JobAuthorization, now: u64) -> Result<(), String> {
        verify_authorization(s, Some(a), "alice", &pubkey(&authority()), now).map(|_| ())
    }
    fn config(jobs: serde_json::Value, tier: Option<&str>) -> WorkerConfig {
        let mut v = serde_json::json!({
            "state_dir": "/state", "slots": 2, "cpus": 8,
            "memory_bytes": 16u64 << 30, "disk_bytes": 64u64 << 30,
            "profiles": {}, "jobs": jobs,
        });
        if let Some(t) = tier {
            v["data_tier"] = t.into();
        }
        serde_json::from_value(v).unwrap()
    }
    fn trusted_jobs() -> serde_json::Value {
        serde_json::json!({
            "mode": "trusted", "authority_key": pubkey(&authority()),
            "classes": ["ci", "batch", "soak"], "networks": ["none"],
            "image_prefixes": null, "image_pull": "never",
            "max_timeout_secs": 86400,
            "executor": {"kind": "podman", "pids": 512},
        })
    }
    fn job(s: SubmitBody, a: Option<JobAuthorization>) -> Job {
        let mut j: Job = serde_json::from_value(serde_json::json!({
            "schema": JOB_SCHEMA, "id": "job-000001", "sequence": 1,
            "submitter": "alice", "body_sha256": "b".repeat(64),
            "spec": serde_json::to_value(&s).unwrap(), "state": "queued",
            "submitted_ms": NOW, "updated_ms": NOW, "attempts": [],
            "cancel_requested": false, "log_bytes": 0,
            "log_truncated": false, "artifacts": [], "missing_outputs": [],
            "stale_rejections": [], "result_reason": null,
            "exit_code": null, "progress": null,
        }))
        .unwrap();
        j.authorization = a;
        j
    }

    #[test]
    fn a_signed_job_verifies_and_every_tampered_field_refuses() {
        let s = spec();
        let a = signed(&s);
        verify(&s, &a, NOW).unwrap();
        // The case that proves WRITE alone isn't authority, once per
        // field group a hand-edited envelope might touch. A narrower
        // encoding would let one of these through silently.
        let mutations: Mutations<SubmitBody> = vec![
            (
                "command",
                Box::new(|s| s.arbitrary.as_mut().unwrap().command.argv[1] = "-r".into()),
            ),
            (
                "image",
                Box::new(|s| s.arbitrary.as_mut().unwrap().image = IMAGE.replace('a', "c")),
            ),
            (
                "env",
                Box::new(|s| {
                    s.arbitrary
                        .as_mut()
                        .unwrap()
                        .env
                        .insert("X".into(), "y".into());
                }),
            ),
            ("class", Box::new(|s| s.class = "batch".into())),
            ("resources", Box::new(|s| s.resources.memory_bytes += 1)),
            ("timeout", Box::new(|s| s.timeout_secs += 1)),
            ("attempts", Box::new(|s| s.max_attempts += 1)),
            (
                "outputs",
                Box::new(|s| s.outputs = vec!["other.txt".into()]),
            ),
            ("label", Box::new(|s| s.label = "other".into())),
            ("exclusive", Box::new(|s| s.resources.exclusive = true)),
            (
                "requirements",
                Box::new(|s| s.requirements = vec!["gpu".into()]),
            ),
        ];
        for (what, f) in mutations {
            let mut t = s.clone();
            f(&mut t);
            let e = verify(&t, &a, NOW).unwrap_err();
            assert!(
                e.starts_with("authorization-signature-invalid"),
                "{what}: {e}"
            );
        }
        // The certificate and the submitter are bound the same way.
        let mut forged = a.clone();
        forged.grant.max_memory_bytes *= 2;
        assert!(verify(&s, &forged, NOW)
            .unwrap_err()
            .starts_with("grant-signature-invalid"));
        assert!(
            verify_authorization(&s, Some(&a), "bob", &pubkey(&authority()), NOW)
                .unwrap_err()
                .starts_with("grant-submitter-mismatch")
        );
        assert!(
            verify_authorization(&s, None, "alice", &pubkey(&authority()), NOW)
                .unwrap_err()
                .starts_with("authorization-absent")
        );
        // Another authority's certificate isn't this farm's.
        let other = ed25519_dalek::SigningKey::from_bytes(&[3; 32]);
        assert!(
            verify_authorization(&s, Some(&a), "alice", &pubkey(&other), NOW)
                .unwrap_err()
                .starts_with("grant-signature-invalid")
        );
    }

    #[test]
    fn ceilings_pass_at_the_edge_and_refuse_by_name_past_it() {
        let mut s = spec();
        s.resources.cpu_millicores = Some(4_000);
        s.resources.memory_bytes = 4 << 30;
        s.resources.disk_bytes = 8 << 30;
        s.timeout_secs = 3_600;
        verify(&s, &signed(&s), NOW).unwrap();
        let cases: Mutations<SubmitBody> = vec![
            ("class", Box::new(|s| s.class = "benchmark".into())),
            (
                "classification",
                Box::new(|s| {
                    s.classification = "external-approved".into();
                    s.approval_ref = Some("d".repeat(64));
                }),
            ),
            (
                "image",
                Box::new(|s| {
                    s.arbitrary.as_mut().unwrap().image =
                    "registry.example-evil/tools@sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into();
                }),
            ),
            (
                "resources",
                Box::new(|s| s.resources.memory_bytes = (4 << 30) + 1),
            ),
            ("timeout", Box::new(|s| s.timeout_secs = 3_601)),
        ];
        for (what, f) in cases {
            let mut t = spec();
            f(&mut t);
            let e = verify(&t, &signed(&t), NOW).unwrap_err();
            assert!(
                e.starts_with(&format!("grant-refused: {what}")),
                "{what}: {e}"
            );
        }
        // A prefix is a component, never a string accident.
        assert!(image_prefix_matches("reg/tools", "reg/tools@sha256:x"));
        assert!(image_prefix_matches("reg", "reg/tools@sha256:x"));
        assert!(!image_prefix_matches(
            "reg/tools",
            "reg/tools-evil@sha256:x"
        ));
        assert!(!image_prefix_matches("reg", "reg-evil/tools@sha256:x"));
    }

    #[test]
    fn windows_are_exclusive_and_a_job_never_outlives_its_grant() {
        let s = spec();
        let a = signed(&s);
        verify(&s, &a, a.expires_ms - 1).unwrap();
        assert!(verify(&s, &a, a.expires_ms)
            .unwrap_err()
            .starts_with("authorization-expired"));
        assert!(verify(&s, &a, a.grant.expires_ms + 1)
            .unwrap_err()
            .starts_with("grant-expired"));
        // An unbounded certificate and a fortnight-long job both
        // refuse at signing, where the operator can still fix them.
        let mut g = grant();
        g.signature = String::new();
        g.expires_ms = g.issued_ms + MAX_GRANT_MS + 1;
        assert!(issue_grant(&authority(), g).is_err());
        assert!(authorize_job(
            &alice(),
            grant(),
            &s,
            "alice",
            NOW,
            NOW + MAX_AUTHORIZATION_MS + 1
        )
        .is_err());
        assert!(authorize_job(
            &alice(),
            grant(),
            &s,
            "alice",
            NOW,
            NOW + DEFAULT_GRANT_MS + 1
        )
        .is_err());
    }

    #[test]
    fn the_schema_bounds_keep_their_names() {
        let cases: Mutations<SubmitBody> = vec![
            (
                "image-not-digest-pinned",
                Box::new(|s| s.arbitrary.as_mut().unwrap().image = "reg/tools:latest".into()),
            ),
            (
                "classification-undecided",
                Box::new(|s| s.classification = "undecided".into()),
            ),
            (
                "trusted-host-network-refused",
                Box::new(|s| s.network = "host".into()),
            ),
            (
                "trusted-egress-unproven",
                Box::new(|s| s.network = "egress".into()),
            ),
            (
                "trusted-resources-undeclared",
                Box::new(|s| s.resources.memory_bytes = 0),
            ),
            (
                "bad-command",
                Box::new(|s| s.arbitrary.as_mut().unwrap().command.argv = vec!["x".into(); 129]),
            ),
            (
                "bad-command",
                Box::new(|s| {
                    s.arbitrary.as_mut().unwrap().command.argv =
                        vec!["/bin/sh".into(), "a\u{7}b".into()]
                }),
            ),
            (
                "env-secret-refused",
                Box::new(|s| {
                    s.arbitrary
                        .as_mut()
                        .unwrap()
                        .env
                        .insert("REGISTRY_TOKEN".into(), "x".into());
                }),
            ),
            (
                "env-secret-refused",
                Box::new(|s| {
                    s.arbitrary
                        .as_mut()
                        .unwrap()
                        .env
                        .insert("API_KEY".into(), "x".into());
                }),
            ),
            (
                "env-key-invalid",
                Box::new(|s| {
                    s.arbitrary
                        .as_mut()
                        .unwrap()
                        .env
                        .insert("FARMD_X".into(), "x".into());
                }),
            ),
            (
                "env-key-invalid",
                Box::new(|s| {
                    s.arbitrary
                        .as_mut()
                        .unwrap()
                        .env
                        .insert("lower".into(), "x".into());
                }),
            ),
        ];
        for (name, f) in cases {
            let mut s = spec();
            f(&mut s);
            let e = validate_spec(&s, true).unwrap_err();
            assert!(e.starts_with(name), "{name}: {e}");
        }
        // The shapes beside those refusals pass: a multi-line shell
        // command, the image's own entrypoint, and keys whose
        // segments merely look credential-adjacent.
        let mut s = spec();
        s.arbitrary.as_mut().unwrap().command = JobCommand {
            kind: "argv".into(),
            argv: vec!["/bin/sh".into(), "-lc".into(), "uname -a\n\tdate".into()],
            args: vec![],
        };
        s.arbitrary
            .as_mut()
            .unwrap()
            .env
            .insert("MONKEY".into(), "1".into());
        s.arbitrary
            .as_mut()
            .unwrap()
            .env
            .insert("AUTHOR".into(), "1".into());
        validate_spec(&s, true).unwrap();
        s.arbitrary.as_mut().unwrap().command = JobCommand {
            kind: "image-entrypoint".into(),
            argv: vec![],
            args: vec!["-a".into()],
        };
        validate_spec(&s, true).unwrap();
        // Exactly one shape, and soak is in the schema vocabulary
        // even though nothing admits it yet.
        let mut both = spec();
        both.profile = Some("p".into());
        assert!(validate_spec(&both, true)
            .unwrap_err()
            .starts_with("job-shape-ambiguous"));
        let mut neither = spec();
        neither.arbitrary = None;
        assert!(validate_spec(&neither, true)
            .unwrap_err()
            .starts_with("job-shape-missing"));
        let mut soak = spec();
        soak.class = "soak".into();
        validate_spec(&soak, true).unwrap();
        verify(&soak, &signed(&soak), NOW).unwrap();
    }

    #[test]
    fn the_execute_box_judges_the_signature_before_the_tier() {
        let s = spec();
        let j = job(s.clone(), Some(signed(&s)));
        vet_execute(&config(trusted_jobs(), Some("internal")), &j, NOW).unwrap();
        // A tampered envelope on a wrong-tier box still reports the
        // signature, because that's the finding an operator needs
        // first. The honest job on that box reports the tier.
        let mut t = j.clone();
        t.spec.arbitrary.as_mut().unwrap().command.argv[1] = "-r".into();
        assert!(
            vet_execute(&config(trusted_jobs(), Some("approved-only")), &t, NOW)
                .unwrap_err()
                .starts_with("authorization-signature-invalid")
        );
        assert!(
            vet_execute(&config(trusted_jobs(), Some("approved-only")), &j, NOW)
                .unwrap_err()
                .starts_with("data-tier-refused")
        );
        // Profile-only refuses a perfect grant, and an absent block
        // means the same thing for an old config.
        assert!(vet_execute(
            &config(
                serde_json::json!({"mode": "profile-only"}),
                Some("internal")
            ),
            &j,
            NOW
        )
        .unwrap_err()
        .starts_with("trusted-mode-refused"));
        let mut old = config(trusted_jobs(), Some("internal"));
        old.jobs = None;
        assert!(vet_execute(&old, &j, NOW)
            .unwrap_err()
            .starts_with("trusted-mode-refused"));
        // The box's consent narrows the grant: alice may ask for ci,
        // and this box only ever agreed to batch.
        let mut jobs = trusted_jobs();
        jobs["classes"] = serde_json::json!(["batch"]);
        assert!(vet_execute(&config(jobs, Some("internal")), &j, NOW)
            .unwrap_err()
            .starts_with("trusted-refused: class"));
    }

    #[test]
    fn a_trusted_block_refuses_its_widenings_at_load() {
        validate_jobs(&config(trusted_jobs(), Some("internal"))).unwrap();
        let cases: Mutations<serde_json::Value> = vec![
            (
                "authority-key-absent",
                Box::new(|j| {
                    j.as_object_mut().unwrap().remove("authority_key");
                }),
            ),
            (
                "trusted-executor-unproven",
                Box::new(|j| j["executor"]["kind"] = "host".into()),
            ),
            (
                "trusted-executor-unproven",
                Box::new(|j| j["executor"]["kind"] = "docker".into()),
            ),
            (
                "trusted-limits-refused",
                Box::new(|j| j["executor"]["limits"] = "wall-timeout-only".into()),
            ),
            (
                "trusted-widening-refused",
                Box::new(|j| j["executor"]["writable_rootfs"] = true.into()),
            ),
            (
                "trusted-widening-refused",
                Box::new(|j| j["executor"]["seccomp"] = "unconfined".into()),
            ),
            (
                "trusted-widening-refused",
                Box::new(|j| j["executor"]["delegated_cgroup"] = true.into()),
            ),
            (
                "image-store-unbounded",
                Box::new(|j| j["image_pull"] = "missing".into()),
            ),
        ];
        for (name, f) in cases {
            let mut jobs = trusted_jobs();
            f(&mut jobs);
            let e = validate_jobs(&config(jobs, Some("internal"))).unwrap_err();
            assert!(e.starts_with(name), "{name}: {e}");
        }
        assert!(validate_jobs(&config(trusted_jobs(), None))
            .unwrap_err()
            .contains("data_tier"));
        // A pull with a store of its own loads; proving the quota is
        // the pull slice's, and the config doesn't claim it here.
        let mut jobs = trusted_jobs();
        jobs["image_pull"] = "missing".into();
        jobs["executor"]["storage_root"] = "/images".into();
        validate_jobs(&config(jobs, Some("internal"))).unwrap();
    }

    #[test]
    fn static_fit_judges_the_ceiling_and_the_image_clock() {
        let cfg = config(trusted_jobs(), Some("internal"));
        let digest = "a".repeat(64);
        let mut ad: Advertisement = serde_json::from_value(serde_json::json!({
            "labels": [], "profiles": [], "allowed_submitters": [],
            "slots": 2, "cpus": 8, "memory_bytes": 16u64 << 30,
            "disk_bytes": 64u64 << 30, "free_cpus": 0,
            "free_memory_bytes": 0, "free_disk_bytes": 0, "running": 2,
            "vetoed": true, "can_claim": false, "data_tier": "internal",
        }))
        .unwrap();
        ad.trusted = trusted_ad(&cfg, std::slice::from_ref(&digest), NOW);
        validate_ad(&ad).unwrap();
        let authority = authority_sha256(&pubkey(&authority())).unwrap();
        // Full, vetoed, and with nothing free, the job still fits the
        // ceiling: fit queues it, admission decides when.
        assert!(trusted_static_fit(&ad, &spec(), "alice", &authority, NOW));
        assert!(!trusted_static_fit(
            &ad,
            &spec(),
            "alice",
            &"e".repeat(64),
            NOW
        ));
        // A stale digest list closes never eligibility on its own
        // clock, and soak waits for its cap rather than borrowing
        // the maximum band.
        assert!(!trusted_static_fit(
            &ad,
            &spec(),
            "alice",
            &authority,
            NOW + IMAGE_CACHE_TTL_MS + 1
        ));
        let mut soak = spec();
        soak.class = "soak".into();
        assert!(!trusted_static_fit(&ad, &soak, "alice", &authority, NOW));
        // Past the cap the capability drops whole.
        assert!(trusted_ad(&cfg, &vec![digest; MAX_AD_IMAGE_DIGESTS + 1], NOW).is_none());
    }

    #[test]
    fn old_records_dont_move_and_new_ones_round_trip() {
        // Stored bytes, not intentions: a profile body and an old
        // advertisement serialize exactly as they did, so a retained
        // idempotency key still hashes its identical body. The lib
        // tests pin the same bytes from their side.
        let v1 = r#"{"idempotency_key":"k","label":"k","class":"ci","profile":"p","input":{"kind":"none","blob_sha256":null,"commit":null,"tree":null},"resources":{"cpus":2,"memory_bytes":100,"disk_bytes":200,"exclusive":false},"requirements":[],"timeout_secs":60,"max_attempts":1,"outputs":[]}"#;
        let old: SubmitBody = serde_json::from_str(v1).unwrap();
        assert_eq!(serde_json::to_string(&old).unwrap(), v1);
        let s = spec();
        let j = job(s.clone(), Some(signed(&s)));
        validate_job(&j).unwrap();
        let text = serde_json::to_string(&j).unwrap();
        assert_eq!(
            serde_json::to_string(&serde_json::from_str::<Job>(&text).unwrap()).unwrap(),
            text
        );
        // The authorization is present exactly for arbitrary work.
        assert!(validate_job(&job(s.clone(), None))
            .unwrap_err()
            .starts_with("authorization-absent"));
        // WIRE doesn't move in this slice: the first v5 binary has to
        // parse the politeness lane's fields beside these.
        assert_eq!(WIRE, "farmd/wire/v4");
    }

    #[test]
    fn keys_are_exclusive_and_private() {
        let dir = std::env::temp_dir().join(format!("farmd-grants-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("alice.key");
        let public = keygen(&path).unwrap();
        assert_eq!(pubkey(&load_signing_key(&path).unwrap()), public);
        assert!(keygen(&path).unwrap_err().starts_with("key-exists"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
            assert!(load_signing_key(&path)
                .unwrap_err()
                .starts_with("key-permissions"));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
