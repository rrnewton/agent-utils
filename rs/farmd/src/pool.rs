//! A standing HTCondor pool, generated from one inventory and never
//! started here.
//!
//! Everything that used to disagree across hand-written scripts comes
//! from the same strict JSON now: the backend inventory, every
//! `ALLOW_*` list, `COLLECTOR_REQUIREMENTS`, and the token script that
//! issues one scoped token per node. A node added to one of those and
//! forgotten in another is exactly how a pool advertises a box it
//! won't accept ads from, or accepts ads for a box it never listed.
//!
//! The shape is the one the pool proofs ran: Condor in digest-pinned
//! Podman containers, classic CCB over a fixed shared port, keyless
//! execute nodes, and a host launcher socket as the only way out of
//! the startd container. What the proofs left in scripts and this
//! module writes down instead is the admission policy. Partitionable
//! slots carry absolute CPU, memory, and disk from the worker config,
//! `START` judges class, classification, and a fresh capacity ad
//! before the starter moves a byte, and the launcher bounds aggregate
//! declared resources on the host where the containers actually run.
//!
//! Printing is the whole verb. Nothing here installs a unit, creates
//! a key or a token, starts a daemon, or changes a backend default;
//! an operator reads the files, places them, and runs `pool-check`
//! against the ads that come back. The foreground governor stays
//! refused by name too, because its ramp admits for the reference
//! worker and no governed wrapper execution has been proven. The
//! capacity ad below moves veto and envelope admission before
//! matching, which is the part of that work a pool can honestly use
//! today, and it doesn't claim the rest.

use crate::htcondor::{node_attrs, startd_attrs_from};
use crate::worker::{self, WorkerConfig};
use crate::*;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Write};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Ports {
    low: u16,
    high: u16,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Host {
    name: String,
    address: String,
    port: u16,
}

fn backfill_default() -> bool {
    true
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Node {
    name: String,
    address: String,
    port: u16,
    /// The box's own worker config, absolute or beside the pool file.
    /// Capacity, tier, profiles, and labels all come from here, so the
    /// slot a pool promises can't drift from the wrapper that checks.
    worker_config: PathBuf,
    /// A second partitionable slot shadowing the same resources for
    /// `backfill` work, preempted on conflict. On unless turned off.
    #[serde(default = "backfill_default")]
    backfill: bool,
}

fn staleness_default() -> u64 {
    120
}
fn quantum_default() -> u64 {
    128
}
fn invalidate_default() -> bool {
    true
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PoolConfig {
    /// UID domain every identity is minted under, `pool.invalid` in
    /// the proofs. No real hostname belongs in a committed template.
    domain: String,
    /// The operating-system user the tools and containers run as; its
    /// token is the pool's only WRITE.
    operator_user: String,
    /// farmd's submitter name in the generated backend config.
    submitter: String,
    /// Digest-pinned, `name@sha256:<64 hex>`. A tag is a pool whose
    /// daemon version changes under a running queue.
    condor_image: String,
    farmd_binary: PathBuf,
    /// The same absolute path on every host. Condor state, the worker
    /// config copy, and the launcher socket live under it per node,
    /// which is what lets one generated config be right everywhere.
    state_root: PathBuf,
    server: Host,
    /// An address workers can dial when the server's own isn't one,
    /// emitted as `TCP_FORWARDING_HOST` on the server. The tunnelled
    /// route behind it hasn't been proven; direct hosts leave it out.
    #[serde(default)]
    forwarding_host: Option<String>,
    nodes: Vec<Node>,
    /// The hosts' ephemeral range, which no fixed port may sit in.
    /// Absent reads this host's range; a fleet that differs declares
    /// the widest one.
    #[serde(default)]
    ephemeral_ports: Option<Ports>,
    token_lifetime_secs: u64,
    upload_quota_bytes: u64,
    upload_quota_files: u64,
    /// How old a capacity ad may be before `START` stops trusting it.
    #[serde(default = "staleness_default")]
    capacity_staleness_secs: u64,
    /// Dynamic-slot memory granularity. HTCondor's own default is
    /// 128 MiB; a huge host may want more, at the price of small jobs.
    #[serde(default = "quantum_default")]
    memory_quantum_mib: u64,
    /// `IGNORE_INVALIDATE`, on unless turned off: invalidation isn't
    /// covered by `COLLECTOR_REQUIREMENTS`, so a node token could
    /// otherwise invalidate ads it may not publish.
    #[serde(default = "invalidate_default")]
    ignore_invalidate: bool,
}

struct Checked {
    cfg: PoolConfig,
    workers: Vec<WorkerConfig>,
    ephemeral: (u16, u16),
}

fn unsafe_unit_path(p: &Path) -> bool {
    // Unquoted in units, configs, scripts, and -v syntax: spaces
    // split words, : and , belong to Podman, % to systemd.
    p.to_string_lossy()
        .chars()
        .any(|c| c.is_whitespace() || c.is_control() || "$`\"'\\;|&<>(){}:%,*?[".contains(c))
}

fn bad_pool(why: impl std::fmt::Display) -> String {
    format!("bad-pool-config: {why}")
}

fn host_ephemeral() -> (u16, u16) {
    // The common Linux range when /proc won't say; refusing ports in
    // it is the safe direction either way.
    std::fs::read_to_string("/proc/sys/net/ipv4/ip_local_port_range")
        .ok()
        .and_then(|t| {
            let mut it = t.split_whitespace().filter_map(|w| w.parse().ok());
            Some((it.next()?, it.next()?))
        })
        .unwrap_or((32768, 60999))
}

fn check(path: &Path) -> Result<Checked, String> {
    let cfg: PoolConfig = serde_json::from_str(
        &std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?,
    )
    .map_err(|e| bad_pool(format!("{}: {e}", path.display())))?;
    let domain_ok = cfg.domain.len() <= 128
        && cfg.domain.contains('.')
        && cfg
            .domain
            .split('.')
            .all(|l| !l.is_empty() && l.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'));
    if !domain_ok || !safe_id(&cfg.operator_user) || !safe_id(&cfg.submitter) {
        return Err(bad_pool(
            "domain must be a dotted name and operator_user/submitter safe ids",
        ));
    }
    let (image, digest) = cfg
        .condor_image
        .split_once("@sha256:")
        .ok_or_else(|| bad_pool("condor_image must be name@sha256:<64 hex>"))?;
    if image.is_empty()
        || image.chars().any(char::is_whitespace)
        || !sha256_id(digest)
        || !cfg.farmd_binary.is_absolute()
        || !cfg.state_root.is_absolute()
        // These paths land unquoted in condor configs, units, and
        // shell scripts, so whitespace in one is a different pool on
        // every surface.
        || [&cfg.farmd_binary, &cfg.state_root]
            .iter()
            .any(|p| unsafe_unit_path(p))
        || cfg.nodes.is_empty()
        || !(60..=30 * 86400).contains(&cfg.token_lifetime_secs)
        || !(1..=BLOB_CAP).contains(&cfg.upload_quota_bytes)
        || !(1..=64).contains(&cfg.upload_quota_files)
        || !(120..=3600).contains(&cfg.capacity_staleness_secs)
        || cfg.memory_quantum_mib == 0
        || cfg.memory_quantum_mib > 16384
    {
        return Err(bad_pool(
            "condor_image must be digest-pinned, paths absolute, nodes non-empty, and quotas, token lifetime, staleness, and quantum in range",
        ));
    }
    let ephemeral = cfg
        .ephemeral_ports
        .as_ref()
        .map(|p| (p.low, p.high))
        .unwrap_or_else(host_ephemeral);
    if ephemeral.0 > ephemeral.1 {
        return Err(bad_pool("ephemeral_ports.low is above high"));
    }
    if cfg.forwarding_host.as_deref().is_some_and(|h| {
        h.parse::<IpAddr>()
            .map(|ip| ip.is_ipv6() != cfg.server.address.contains(':'))
            .unwrap_or(true)
    }) {
        return Err(bad_pool(
            "forwarding_host must be an IP literal in the server's family, on the server's port",
        ));
    }
    let server_ip: IpAddr = cfg
        .server
        .address
        .parse()
        .map_err(|_| bad_pool("server.address must be an IP literal"))?;
    // Reserved: usr holds the operator token, condor is the daemon
    // identity, and the operator is the only WRITE. A node wearing
    // any of those names mints over its token or identity.
    if cfg.operator_user.eq_ignore_ascii_case("condor") {
        return Err(bad_pool(
            "operator_user can't be condor; that identity is the daemons",
        ));
    }
    let mut names: BTreeSet<String> = [
        "usr".into(),
        "bin".into(),
        "mint-tokens".into(),
        "condor".into(),
        cfg.operator_user.to_ascii_lowercase(),
    ]
    .into_iter()
    .collect();
    let mut ports = BTreeSet::new();
    // A background identity exists in the tokens, ALLOW lists, and
    // collector clauses whether or not a cap turns its startd on, so
    // its name is reserved before the server is judged. That catches a
    // server, operator, or sister node wearing it, and a node name
    // that only stops being a safe id once `-bg` lands on it. The port
    // stays conditional below, since reserving it for a node with no
    // background startd would refuse ordinary pools.
    for n in &cfg.nodes {
        let bg = format!("{}-bg", n.name);
        if !safe_id(&bg) || bg.contains('.') || !names.insert(bg.to_ascii_lowercase()) {
            return Err(bad_pool(format!(
                "{bg:?}: background names are safe ids, once each"
            )));
        }
    }
    let judge_port = |name: &str,
                      address: &str,
                      port: u16,
                      reserve: bool,
                      names: &mut BTreeSet<String>,
                      ports: &mut BTreeSet<u16>|
     -> Result<(), String> {
        let ip: IpAddr = address
            .parse()
            .map_err(|_| bad_pool(format!("{name}: address must be an IP literal")))?;
        if ip.is_ipv6() != server_ip.is_ipv6() {
            return Err(bad_pool(format!(
                "{name}: address family differs from the server's; one pool, one family"
            )));
        }
        if reserve
            && (!safe_id(name) || name.contains('.') || !names.insert(name.to_ascii_lowercase()))
        {
            return Err(bad_pool(format!("{name:?}: names are safe ids, once each")));
        }
        // Fixed and below the ephemeral range, by construction. A
        // shared port that draws an ephemeral port collides with
        // whatever the host hands out next, and the failure reads as
        // a node that advertises without an address.
        if port < 1024 || port >= ephemeral.0 || !ports.insert(port) {
            return Err(bad_pool(format!(
                "{name}: port {port} must be at least 1024, below the ephemeral range {}-{}, and used once",
                ephemeral.0, ephemeral.1
            )));
        }
        Ok(())
    };
    judge_port(
        &cfg.server.name,
        &cfg.server.address,
        cfg.server.port,
        true,
        &mut names,
        &mut ports,
    )?;
    let base = path.parent().unwrap_or(Path::new("."));
    let mut workers = Vec::new();
    for node in &cfg.nodes {
        judge_port(
            &node.name,
            &node.address,
            node.port,
            true,
            &mut names,
            &mut ports,
        )?;
        let worker_path = if node.worker_config.is_absolute() {
            node.worker_config.clone()
        } else {
            base.join(&node.worker_config)
        };
        let w = worker::load_config(&worker_path)
            .map_err(|e| bad_pool(format!("{}: {e}", node.name)))?;
        // Before the governed refusal, so the path rule is reachable.
        // Every node, governed or not: the capacity cron runs inside
        // the startd container, where only this node's root is
        // mounted, and a declared snapshot it can't see vetoes the
        // node for good rather than advertising zeros.
        if unsafe_unit_path(&w.state_dir) {
            return Err(bad_pool(format!(
                "{}: state_dir spelling can't ride unquoted in a unit or volume",
                node.name
            )));
        }
        if !w.state_dir.starts_with(cfg.state_root.join(&node.name))
            || w.state_dir
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            return Err(bad_pool(format!(
                "{}: state_dir must live under the mounted node root",
                node.name
            )));
        }
        // Every refusal the ads would meet, met here instead: tier,
        // governor, cpuset, and the profile grants HTCondor hasn't
        // proven. A template for a box that can't advertise is a
        // deployment that fails after the daemons start.
        startd_attrs_from(&w, &node.name).map_err(|e| bad_pool(format!("{}: {e}", node.name)))?;
        let millicores = w.cpu_millicores.unwrap_or(w.cpus * 1000);
        if millicores == 0 || millicores % 1000 != 0 || w.memory_bytes == 0 || w.disk_bytes == 0 {
            return Err(bad_pool(format!(
                "{}: a partitionable slot needs whole CPUs and non-zero memory and disk (disk is absolute, never a percentage of what the daemon sees)",
                node.name
            )));
        }
        // The capacity cron runs inside the startd container, where
        // only this node's state is mounted. A veto it can't see is
        // admission that silently never closes.
        // The cron mounts capacity/ alone, so the veto belongs
        // there beside the fact, snapshot, and readiness, under
        // its own name.
        if let Some(veto) = &w.veto_file {
            let capacity = w.state_dir.join("capacity");
            if veto.parent() != Some(capacity.as_path())
                || matches!(
                    veto.file_name().and_then(|n| n.to_str()),
                    Some(
                        "governor-fact.json"
                            | "declared.json"
                            | "readiness.json"
                            | "manifests.json"
                            | "cached-oci-digests.json"
                    ) | None
                )
            {
                return Err(bad_pool(format!(
                    "{}: veto_file must live in capacity/ under its own name so the capacity cron in the container can see it",
                    node.name
                )));
            }
        }
        let node_root = cfg.state_root.join(&node.name);
        if ["shared", "launcher"].iter().any(|d| {
            let d = node_root.join(d);
            w.state_dir.starts_with(&d) || d.starts_with(&w.state_dir)
        }) {
            return Err(bad_pool(format!(
                "{}: state_dir can't overlap shared/ or launcher/",
                node.name
            )));
        }
        // Jobs run as sibling containers in their own PID namespace,
        // which is what keeps the family session secret -- recoverable
        // from a daemon's /proc/<pid>/environ -- out of a job's reach.
        // A host profile shares that namespace and a Docker profile
        // hasn't been proven here, so neither gets a template.
        if let Some((name, p)) = w.profiles.iter().find(|(_, p)| p.executor.kind != "podman") {
            return Err(bad_pool(format!(
                "{}: profile {name} runs {} work; a standing pool takes Podman sibling containers only, since a host job could read a daemon's environ and the family secret in it",
                node.name, p.executor.kind
            )));
        }
        if w.governor
            .as_ref()
            .and_then(|g| g.resolve().ok())
            .and_then(|r| r.background_cap(w.memory_bytes))
            .is_some()
        {
            let port = node
                .port
                .checked_add(1000)
                .ok_or_else(|| bad_pool("background port overflow"))?;
            // The name was reserved up front; only the port is new.
            judge_port(
                &format!("{}-bg", node.name),
                &node.address,
                port,
                false,
                &mut names,
                &mut ports,
            )?;
        }
        workers.push(w);
    }
    Ok(Checked {
        cfg,
        workers,
        ephemeral,
    })
}

/// How old one profile's image-readiness verdict may be before
/// nobody trusts it: the launcher sleeps thirty seconds between
/// sweeps and the cron republishes every thirty, so three minutes is
/// several missed rounds rather than a busy host. The future
/// allowance matches the capacity snapshot's. One pair of numbers,
/// spelled here and read by the cron below, the launcher's own gate,
/// the job Requirements, and the ad reader, so they can't drift into
/// disagreeing about one verdict.
pub(crate) const READINESS_STALE_SECS: u64 = 180;
pub(crate) const READINESS_FUTURE_SECS: u64 = 30;

/// How many distinct image probes one sweep runs at once. A worker
/// config refuses past sixty-four profiles, so this bound is every
/// group a lawful config can name: no group queues behind another
/// store's wedge, and a sweep costs about one probe's bound (fifteen
/// seconds for `info` plus fifteen for `image inspect`) however many
/// stores are slow. The cost is that many concurrent read-only
/// runtime calls, which is the trade parallel verdicts make; a
/// smaller bound would let enough wedged stores push the last wave,
/// and then the first wave's age at the next sweep, toward the
/// staleness window.
const READINESS_PROBE_PARALLELISM: usize = 64;

/// One readiness code the ad may carry: the closed shape, never the
/// error it came from. A code rides the collector in a comma list
/// beside a profile name, so it holds no comma, colon, quote, path,
/// or prose by construction.
pub(crate) fn readiness_code_ok(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.starts_with(|c: char| c.is_ascii_lowercase())
        && !s.ends_with('-')
        && s.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// The code an error publishes as: its name before the colon, where
/// that name has the closed shape, and one generic name where it
/// doesn't. Preflight names its refusals (`image-absent: ...`), so
/// the ordinary cold store keeps its own name; the full error, local
/// paths and image reference included, stays in the launcher log.
fn readiness_code(why: &str) -> String {
    match why.split_once(':').map(|(code, _)| code) {
        Some(code) if readiness_code_ok(code) => code.to_string(),
        _ => "image-probe-failed".into(),
    }
}

/// One profile's entry in `capacity/readiness.json`. `key` is
/// `Executor::image_probe_key` for the runtime, store, and digest
/// the probe judged -- absent where the profile pins no image a
/// probe could judge -- and `reason` is absent exactly where the
/// image was there. `observed_secs` dates this profile alone, by
/// the start of the probe that judged it (or by the wrapper
/// correction that overruled one): dating the whole file by a
/// sweep's start let enough slow stores publish every verdict stale
/// on arrival, and dating it by the end would have lent the last
/// probe's freshness to the first.
#[derive(Clone, Serialize)]
struct ReadinessEntry {
    key: Option<String>,
    reason: Option<String>,
    observed_secs: u64,
}

/// Schema and cap for `capacity/cached-oci-digests.json`, written by the host
/// launcher beside `readiness.json` and read by `capacity-ad` to publish
/// `FarmCachedOciDigests` (#702).
const CACHED_OCI_SCHEMA: &str = "farmd/cached-oci-digests/v1";
const CACHED_OCI_FILE_CAP: u64 = 64 * 1024;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CachedOciDigestsFact {
    schema: String,
    observed_secs: u64,
    digests: Vec<String>,
}

fn publish_cached_oci_digests(cfg: &WorkerConfig, observed_secs: u64, digests: Vec<String>) {
    let mut clean = BTreeSet::new();
    for d in digests {
        if sha256_id(&d) {
            clean.insert(d);
        }
    }
    let fact = CachedOciDigestsFact {
        schema: CACHED_OCI_SCHEMA.into(),
        observed_secs,
        digests: clean.into_iter().take(256).collect(),
    };
    let path = cfg.state_dir.join("capacity/cached-oci-digests.json");
    let body = serde_json::to_string(&fact).unwrap_or_default();
    if let Err(why) = atomic_write(&path, body.as_bytes()) {
        eprintln!("farmd launcher: cached oci digests didn't write: {why}");
        let _ = std::fs::remove_file(&path);
    }
}

/// Read `capacity/cached-oci-digests.json` if present, well-formed, and fresh
/// within `READINESS_FUTURE_SECS` / `READINESS_STALE_SECS`. Anything missing,
/// torn, or stale reads as empty so the cron overwrites stale digests in the
/// startd ClassAd.
fn cached_oci_digests_ad(cfg: &WorkerConfig, now: u64) -> Vec<String> {
    let path = cfg.state_dir.join("capacity/cached-oci-digests.json");
    let Some(bytes) = crate::htcondor::read_cap(&path, CACHED_OCI_FILE_CAP)
        .filter(|b| b.len() as u64 <= CACHED_OCI_FILE_CAP)
    else {
        return Vec::new();
    };
    let Ok(fact) = serde_json::from_slice::<CachedOciDigestsFact>(&bytes) else {
        return Vec::new();
    };
    if fact.schema != CACHED_OCI_SCHEMA
        || fact.observed_secs > now.saturating_add(READINESS_FUTURE_SECS)
        || now.saturating_sub(fact.observed_secs) > READINESS_STALE_SECS
    {
        return Vec::new();
    }
    let mut clean = BTreeSet::new();
    for d in fact.digests {
        if sha256_id(&d) {
            clean.insert(d);
        }
    }
    clean.into_iter().take(256).collect()
}

/// The readiness file: one dated verdict per profile, no sweep date
/// beside them, because no reader may judge a profile by its
/// neighbours' clock.
#[derive(Clone, Serialize)]
struct Readiness {
    profiles: BTreeMap<String, ReadinessEntry>,
}

/// What the launcher's readiness writers share. The sweep thread
/// publishes each probe group as it lands and an admission thread
/// publishes a wrapper correction, so one lock serializes the
/// read-merge-write of the file; without it, a sweep group that
/// read the file just before a correction would write its older
/// verdict back over the newer one. `first_sweep_done` tells the
/// admission gate whether a profile with no verdict yet is still
/// being probed or simply unprobed.
#[derive(Default)]
struct ReadinessShared {
    writes: Mutex<()>,
    first_sweep_done: std::sync::atomic::AtomicBool,
}

/// The readiness file judged whole, the way `declared.json` is:
/// exactly the fields the launcher writes, bounded numbers, safe
/// names, and codes in the closed shape. Anything else is no file
/// at all, since a half-read file could vouch for a profile the
/// launcher never probed. Duplicate keys take serde's last reading,
/// as the snapshot's do; the file is the launcher's own, atomically
/// written, so torn means somebody else's hand.
///
/// The one older shape still read is the sweep-dated file a launcher
/// from before per-profile dates writes: every entry takes the
/// sweep's date, which is what that launcher meant by it, so a cron
/// upgraded ahead of its launcher keeps judging the old sweeps
/// instead of closing the node until the restart. Nothing writes
/// that shape any more, and a file mixing the two is no file.
fn parse_readiness(text: &str) -> Option<Readiness> {
    if text.len() > 1 << 16 {
        return None;
    }
    let v: Value = serde_json::from_str(text).ok()?;
    let o = v.as_object()?;
    let legacy = match o.len() {
        1 => None,
        2 => Some(o.get("observed_secs")?.as_u64().filter(|n| *n <= 1 << 55)?),
        _ => return None,
    };
    let entries = o.get("profiles")?.as_object()?;
    if entries.len() > 64 {
        return None;
    }
    let mut profiles = BTreeMap::new();
    for (name, entry) in entries {
        let entry = entry
            .as_object()
            .filter(|e| e.len() == if legacy.is_some() { 2 } else { 3 })?;
        if !safe_id(name) {
            return None;
        }
        let key = match entry.get("key")? {
            Value::Null => None,
            Value::String(k) if sha256_id(k) => Some(k.clone()),
            _ => return None,
        };
        let reason = match entry.get("reason")? {
            Value::Null => None,
            Value::String(r) if readiness_code_ok(r) => Some(r.clone()),
            _ => return None,
        };
        let observed_secs = match legacy {
            Some(at) => at,
            None => entry
                .get("observed_secs")?
                .as_u64()
                .filter(|n| *n <= 1 << 55)?,
        };
        profiles.insert(
            name.clone(),
            ReadinessEntry {
                key,
                reason,
                observed_secs,
            },
        );
    }
    Some(Readiness { profiles })
}

fn read_readiness(cfg: &WorkerConfig) -> Option<Readiness> {
    std::fs::read_to_string(cfg.state_dir.join("capacity/readiness.json"))
        .ok()
        .and_then(|s| parse_readiness(&s))
}

/// One profile's verdict, judged on its own date alone: the moment
/// its probe started where the image was there and the verdict is
/// inside its window, or the closed code that says why not. The
/// cron and the launcher's admission gate both read this, so the ad
/// and the gate can't disagree about a file both can see. A key for
/// another runtime, store, or digest is named before the date,
/// since a config edit is the useful fact however old the probe of
/// the old digest is.
fn profile_readiness(
    file: Option<&Readiness>,
    name: &str,
    profile: &worker::Profile,
    now: u64,
) -> Result<u64, String> {
    let Some(file) = file else {
        return Err("readiness-unavailable".into());
    };
    let Some(entry) = file.profiles.get(name) else {
        return Err("readiness-missing".into());
    };
    if entry.key != profile.executor.image_probe_key() {
        return Err("readiness-key-mismatch".into());
    }
    if entry.observed_secs > now.saturating_add(READINESS_FUTURE_SECS) {
        return Err("readiness-future".into());
    }
    if now.saturating_sub(entry.observed_secs) > READINESS_STALE_SECS {
        return Err("readiness-stale".into());
    }
    match &entry.reason {
        None => Ok(entry.observed_secs),
        Some(code) => Err(code.clone()),
    }
}

/// What the cron publishes from one readiness file: every configured
/// profile ready or unready by name, never a token, since a profile
/// is the thing a digest belongs to and its classes don't change
/// whether the store holds it. Unconfigured entries drop out -- a
/// profile the operator removed isn't capacity -- while a configured
/// one no probe named, named for a different runtime, store, or
/// digest, or dated outside its own window reads unready by that
/// name rather than vanishing into a shorter ready list nobody can
/// explain. Each profile meets the window alone, which is the whole
/// point: one store that wedged, or one verdict a correction left
/// old beside fresh neighbours, drops out by itself instead of
/// taking the warm profiles with it.
///
/// No file or a torn one publishes no ready profile and no date.
/// None of this vetoes: the veto is the operator's and the capacity
/// snapshot's word about the whole node, and cold images still leave
/// the node advertising what it is, with matching closed by
/// Requirements instead.
///
/// `FarmReadyObserved` stays one number, because the job
/// Requirements already in queues ask for one, and a ClassAd
/// expression that parsed a date per profile out of a string would
/// be a second, unproven language for the same fact. Where anything
/// is ready, the number is the oldest ready verdict, chosen after
/// the cron has dropped every stale or future profile, so it sits
/// inside the window whenever the ready list isn't empty and no
/// ready profile is ever lent a younger neighbour's date. Its limit
/// is real but small: between cron runs the oldest ready verdict
/// can cross the window while younger ones haven't, and matching
/// then pauses for all of them until the next cron -- thirty
/// seconds, plus the ad update -- drops the old one and re-dates
/// the list. That pause needs verdicts spread across most of the
/// window, where a parallel sweep dates a whole round within its
/// own bound, so ordinary rounds never approach it. Where nothing
/// is ready, the number is the newest verdict the cron can date
/// (a future claim doesn't lend the others its clock), or the
/// future claim itself, or zero: pool-check reads the cold codes
/// only beside a date it can trust, and a wholly cold store probed
/// a moment ago owes the operator `image-absent` rather than
/// `stale-readiness`.
fn readiness_ad(cfg: &WorkerConfig, observed: u64) -> (Vec<String>, Vec<String>, u64) {
    let file = read_readiness(cfg);
    let (mut ready, mut unready) = (Vec::new(), Vec::new());
    let mut oldest_ready: Option<u64> = None;
    let mut present: Vec<u64> = Vec::new();
    for (name, profile) in &cfg.profiles {
        if let Some(entry) = file.as_ref().and_then(|f| f.profiles.get(name)) {
            present.push(entry.observed_secs);
        }
        match profile_readiness(file.as_ref(), name, profile, observed) {
            Ok(at) => {
                ready.push(name.clone());
                oldest_ready = Some(oldest_ready.map_or(at, |old| old.min(at)));
            }
            Err(code) => unready.push(format!("{name}:{code}")),
        }
    }
    let at = oldest_ready
        .or_else(|| {
            present
                .iter()
                .copied()
                .filter(|at| *at <= observed.saturating_add(READINESS_FUTURE_SECS))
                .max()
        })
        .or_else(|| present.iter().copied().min())
        .unwrap_or(0);
    (ready, unready, at)
}

/// One image-readiness sweep on the host, publishing each verdict as
/// it lands and returning the full errors for the launcher log. The
/// launcher probes because it's the only farmd process that can: the
/// capacity cron runs inside the startd container, where the node's
/// state is mounted read-only and the image store doesn't exist at
/// all, so a probe there would judge a store no job will use.
///
/// Profiles sharing a probe key share one probe, and the distinct
/// groups run in parallel up to [`READINESS_PROBE_PARALLELISM`],
/// each dated by its own probe start. One wedged store therefore
/// costs its own group the probe bound and nothing else: its
/// neighbours publish while it's still out, keeping whatever verdict
/// the slow profile already had until its own answer arrives, and
/// no number of slow stores can make a round stale on arrival the
/// way the sequential sweep could. Profiles no probe can judge
/// publish first, since nothing has to run to know their answer.
/// The errors come back sorted, because groups finish in whatever
/// order their stores answer and the log shouldn't reprint the same
/// cold store just because the order moved.
fn readiness_sweep(
    cfg: &WorkerConfig,
    observed_secs: u64,
    publish: &mut dyn FnMut(BTreeMap<String, ReadinessEntry>),
) -> Vec<String> {
    let started = Instant::now();
    let mut groups: BTreeMap<String, (Vec<String>, executor::Executor)> = BTreeMap::new();
    let mut settled = BTreeMap::new();
    let mut errors = Vec::new();
    for (name, profile) in &cfg.profiles {
        let executor = &profile.executor;
        let key = executor.image_probe_key();
        // The same name the launcher refuses the job with, so a
        // profile this node can't run at all is unready here for
        // that reason instead of for an image nobody looked for.
        // A loaded Podman profile always pins a digest; the
        // keyless arm is defence for a config built by hand.
        let why = if executor.kind != "podman" {
            Some(format!(
                "launcher-container-required: profile {name} isn't Podman work"
            ))
        } else if let Some(key) = key.clone() {
            groups
                .entry(key)
                .or_insert_with(|| (Vec::new(), executor.clone()))
                .0
                .push(name.clone());
            None
        } else {
            Some(format!(
                "image-not-pinned: profile {name} pins no image to probe"
            ))
        };
        if let Some(why) = why {
            errors.push(format!("profile {name}: {why}"));
            settled.insert(
                name.clone(),
                ReadinessEntry {
                    key,
                    reason: Some(readiness_code(&why)),
                    observed_secs,
                },
            );
        }
    }
    publish(settled);
    let groups: Vec<_> = groups.into_iter().collect();
    if !groups.is_empty() {
        let groups = Arc::new(groups);
        let next = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (tx, rx) = std::sync::mpsc::channel();
        for _ in 0..READINESS_PROBE_PARALLELISM.min(groups.len()) {
            let (groups, next, tx) = (groups.clone(), next.clone(), tx.clone());
            std::thread::spawn(move || loop {
                let at = next.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let Some((key, (names, executor))) = groups.get(at) else {
                    return;
                };
                // Dated before the probe runs, so a slow answer
                // wears the age of the question rather than the
                // freshness of its arrival.
                let observed = observed_secs.saturating_add(started.elapsed().as_secs());
                let outcome = executor.probe_image().map(|_| ());
                if tx
                    .send((key.clone(), names.clone(), observed, outcome))
                    .is_err()
                {
                    return;
                }
            });
        }
        // The workers hold the remaining senders, so the channel
        // closes exactly when the last group has answered.
        drop(tx);
        for (key, names, observed, outcome) in rx {
            let reason = match &outcome {
                Ok(()) => None,
                Err(why) => Some(readiness_code(why)),
            };
            if let Err(why) = &outcome {
                errors.extend(names.iter().map(|name| format!("profile {name}: {why}")));
            }
            publish(
                names
                    .into_iter()
                    .map(|name| {
                        (
                            name,
                            ReadinessEntry {
                                key: Some(key.clone()),
                                reason: reason.clone(),
                                observed_secs: observed,
                            },
                        )
                    })
                    .collect(),
            );
        }
    }
    errors.sort();
    errors
}

/// Merge verdicts into the readiness file under the writers' lock,
/// keeping every profile's newest verdict. A sweep group only
/// replaces a strictly older entry, which is what stops a probe
/// that was already out when a wrapper correction landed -- dated
/// before the correction, or in the very same second -- from
/// writing its warm answer back over the cold fact the job just
/// proved. The correction passes `replace_equal`, because it
/// answers a probe of the same second with fresher evidence. The
/// next sweep's probe starts later than either, so recovery needs
/// no special case.
///
/// Entries the config no longer names drop out here rather than
/// accumulating past the parser's cap, and so does a claim dated
/// past the future allowance: a clock that jumped forward and came
/// back would otherwise leave a verdict no honest probe could ever
/// out-date, and the profile would read future forever. A failure
/// is said out loud and removes the old file where it can, as the
/// declared snapshot does: absence reads unready now, where a
/// leftover would keep vouching for images until the staleness
/// bound caught it.
fn publish_readiness_updates(
    cfg: &WorkerConfig,
    shared: &ReadinessShared,
    updates: BTreeMap<String, ReadinessEntry>,
    now: u64,
    replace_equal: bool,
) {
    if updates.is_empty() {
        return;
    }
    let _guard = shared.writes.lock().unwrap_or_else(|why| why.into_inner());
    let mut readiness = read_readiness(cfg).unwrap_or(Readiness {
        profiles: BTreeMap::new(),
    });
    readiness.profiles.retain(|name, entry| {
        cfg.profiles.contains_key(name)
            && entry.observed_secs <= now.saturating_add(READINESS_FUTURE_SECS)
    });
    for (name, entry) in updates {
        let keep = readiness.profiles.get(&name).is_some_and(|old| {
            old.observed_secs > entry.observed_secs
                || (!replace_equal && old.observed_secs == entry.observed_secs)
        });
        if !keep {
            readiness.profiles.insert(name, entry);
        }
    }
    let path = cfg.state_dir.join("capacity/readiness.json");
    let body = serde_json::to_string(&readiness).unwrap_or_default();
    if let Err(why) = atomic_write(&path, body.as_bytes()) {
        eprintln!("farmd launcher: image readiness didn't write: {why}");
        let _ = std::fs::remove_file(&path);
    }
}

/// Correct the file from a wrapper's own preflight, where that
/// preflight proved the sweep stale: the image left between the
/// probe and the job, was replaced badly, or the runtime stopped
/// answering, and without this the cron would keep matching work
/// onto the digest until the next sweep noticed. The profile and
/// every sibling sharing its probe key read cold at once, dated now
/// rather than at the job's admission -- a bundle clone can sit
/// between the two for minutes, and a correction dated then
/// couldn't out-date the warm sweeps that ran meanwhile.
///
/// Only this attempt's `could_not_run` result counts, and only an
/// error the probe itself could have returned, in
/// `executor::image_probe_error`'s vocabulary: a rootful socket or
/// a missing controller isn't a fact about the digest, and the next
/// sweep would erase it with a warm verdict about the image alone.
/// Result text a submitter can shape sits after the wrapper's own
/// reason, never at its head, and a stale result from an earlier
/// generation names that generation. Custody doesn't read this at
/// all, and the caller only asks where custody wasn't held.
fn correct_readiness_from_result(
    cfg: &WorkerConfig,
    shared: &ReadinessShared,
    transfer: &crate::htcondor::Transfer,
    profile: &worker::Profile,
    scratch: &Path,
    generation: u64,
) {
    let Some(bytes) = crate::htcondor::read_cap(&scratch.join("farmd-result.json"), 1 << 20)
        .filter(|b| b.len() <= 1 << 20)
    else {
        return;
    };
    let Ok(result) = serde_json::from_slice::<Value>(&bytes) else {
        return;
    };
    if result["outcome"] != "could_not_run"
        || result["job_id"] != transfer.job.id.as_str()
        || result["generation"].as_u64() != Some(generation)
    {
        return;
    }
    let Some(why) = result["reason"].as_str() else {
        return;
    };
    if !executor::image_probe_error(why) {
        return;
    }
    let Some(key) = profile.executor.image_probe_key() else {
        return;
    };
    let code = readiness_code(why);
    let now = crate::now_ms() / 1000;
    let updates = cfg
        .profiles
        .iter()
        .filter(|(_, sibling)| sibling.executor.image_probe_key().as_deref() == Some(&key))
        .map(|(name, _)| {
            (
                name.clone(),
                ReadinessEntry {
                    key: Some(key.clone()),
                    reason: Some(code.clone()),
                    observed_secs: now,
                },
            )
        })
        .collect();
    publish_readiness_updates(cfg, shared, updates, now, true);
}

/// The launcher's manifest fact, beside the governor fact and the
/// declared snapshot (#3146 validate-spool-typed-request-design).
///
/// A dedicated slow thread publishes it and the capacity cron only
/// reads it, because resolving images inside a thirty-second cron
/// would make a slow runtime look like a dead node. Each publication
/// carries its own observation time, a digest of the exact worker
/// config bytes it judged, and one entry per configured profile: a
/// hermetic claim where the producer resolved one, and the reason
/// it didn't where it couldn't. Keeping the reason in the file
/// matters on the node, since an absent entry could mean an old
/// launcher, a torn publication, or a profile somebody deleted;
/// the reason never reaches the ad, where runtime words don't
/// belong. Host, Docker, cpuset, soak, and background profiles
/// have no producer today, so they publish that refusal rather
/// than a promise the executor never made, and one bad image leaves
/// ordinary work on the node alone.
///
/// The publisher also owns HTCondor's own refusals on every reload.
/// Startup's `attrs` check can't speak for a config an operator
/// edits a minute later, and the reference producer happily
/// fingerprints devices, identities, mounts, delegated cgroups,
/// unconfined seccomp and paths, and wall-timeout-only limits that
/// this wrapper refuses. A profile meeting one of those publishes
/// that reason; an undeclared tier, unsafe static spellings, and a
/// governor outside disposable proof reach every profile and empty
/// the set. The publisher holds the proof environment the cron
/// inside the startd container never sees, so a disposable governed
/// pool keeps its claims instead of meeting a naive `attrs` call in
/// the cron.
///
/// The numbers: the thread publishes at startup, every five
/// minutes, and when the config bytes change on its minute check.
/// Image inspection gets twenty seconds per profile and two minutes
/// for the whole pass, so a wedged runtime empties eligibility
/// before the reader's fifteen-minute staleness bound rather than
/// holding the thread forever. Bounded here means profiles,
/// reasons, time, and the fact the cron reads; the minute check and
/// the hashed load keep `load_config`'s pre-existing shape and put
/// no byte cap on the operator-owned config itself. A claim is a
/// runtime claim, honestly labelled: an image deleted a minute
/// after a pass keeps its token until the next one. A pinned
/// envelope meets that window safely, because the launcher
/// re-derives the claim before displacing anything and the wrapper
/// does it again from its own load, but no submit path pins one
/// and nothing matches on a claim either -- no `START` term, no
/// submit requirement, no lease -- so this stays advertisement, in
/// the same shape the reference worker already sends.
const MANIFESTS_SCHEMA: &str = "farmd/manifests-fact/v1";
const MANIFEST_PUBLISH_EVERY: Duration = Duration::from_secs(5 * 60);
const MANIFEST_CHECK_EVERY: Duration = Duration::from_secs(60);
const MANIFEST_PER_PROFILE: Duration = Duration::from_secs(20);
const MANIFEST_TOTAL: Duration = Duration::from_secs(2 * 60);
/// Sixty-four bounded entries fit far inside this; past it the
/// cron treats the file as torn rather than reading it whole.
const MANIFESTS_FILE_CAP: u64 = 256 << 10;

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ManifestsFact {
    schema: String,
    /// When the pass started, so a claim resolved near its end
    /// doesn't get two minutes of youth it didn't earn.
    observed_secs: u64,
    /// SHA-256 of the exact worker config bytes the pass parsed.
    config_sha256: String,
    /// A list, not a map: JSON objects swallow a duplicate key,
    /// and a duplicate profile is exactly what the cron must see.
    profiles: Vec<ManifestEntry>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ManifestEntry {
    name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    manifest: Option<ManifestAd>,
    /// Why this profile has no claim, cleaned and truncated where
    /// it was produced. Node-local diagnosis, never advertised.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    unavailable: Option<String>,
}

/// How one profile's claim is resolved. Production is
/// [`crate::manifest::manifest_claim`] and nothing else -- the
/// launcher invents no defaults of its own, since fingerprinting a
/// promise the executor never made is worse than no claim. The seam
/// exists so fixtures can drive timeouts and refusals without a
/// runtime that actually wedges.
type ManifestResolver =
    Arc<dyn Fn(&WorkerConfig, &str) -> Result<ManifestAd, String> + Send + Sync>;

fn manifest_resolver() -> ManifestResolver {
    Arc::new(crate::manifest::manifest_claim)
}

/// What one manifest thread carries between passes: the proof
/// environment it started in, and where the next pass starts.
/// Naming the proof here rather than reading the environment in
/// each pass is also what lets a fixture run the disposable
/// governed pool without mutating an environment its neighbours
/// share.
#[derive(Default)]
struct ManifestSchedule {
    disposable_proof: bool,
    next: Option<String>,
}

/// Whether a claim may stand beside this configured profile today:
/// every HTCondor scheduler refusal, plus every config-only shape
/// the producer refuses. This isn't a second producer -- no runtime
/// runs and no fingerprint is derived -- but it's no longer a
/// partial list either, so a hand-written fact claiming a
/// `{job_id}` profile, an unpinned image, or a device grant is a
/// file no launcher produced, whatever its digest says. The cron
/// allows the governor here, since only the publisher can see the
/// disposable proof; the publisher passes its own answer.
fn manifest_profile(
    cfg: &WorkerConfig,
    name: &str,
    p: &worker::Profile,
    governor_allowed: bool,
) -> bool {
    crate::htcondor::scheduler_manifest_refusal(cfg, name, p, governor_allowed).is_none()
        && crate::manifest::config_static_refusal(p, cfg.governor.is_some()).is_ok()
}

/// One profile with no claim, its reason cleaned and bounded
/// where it was produced.
fn manifest_unavailable(name: &str, why: &str) -> ManifestEntry {
    ManifestEntry {
        name: name.into(),
        manifest: None,
        unavailable: Some(truncate_str(
            &clean_text(if why.trim().is_empty() {
                "manifest-unavailable: the resolver gave no reason"
            } else {
                why.trim()
            }),
            300,
        )),
    }
}

/// Whether the veto is the manifest fact's own path, `.` spellings
/// included. Pool templates refuse the name in `capacity/`, but a
/// direct launcher needs the same guard where the harm is: clearing
/// or publishing the fact would erase or create the operator's veto.
fn manifest_veto_collision(cfg: &WorkerConfig) -> bool {
    let plain = |p: &Path| {
        p.components()
            .filter(|c| !matches!(c, std::path::Component::CurDir))
            .collect::<PathBuf>()
    };
    cfg.veto_file
        .as_ref()
        .is_some_and(|v| plain(v) == plain(&cfg.state_dir.join("capacity/manifests.json")))
}

/// Profile order for one pass, rotated to the schedule's next
/// name. A name an edit deleted starts the pass at the first name
/// after it, so the cursor doesn't fall back to the head every
/// time a tail profile goes away.
fn manifest_order(names: &[String], next: Option<&str>) -> Vec<String> {
    let start = next
        .and_then(|n| names.iter().position(|x| x.as_str() >= n))
        .unwrap_or(0);
    names[start..]
        .iter()
        .chain(&names[..start])
        .cloned()
        .collect()
}

/// One bounded publication pass, returning the config digest it
/// judged. `elapsed` is the pass clock, named so a fixture can
/// spend the total bound without sleeping through it.
///
/// The order rotates, because alphabetical passes under a total
/// bound can starve the same late names on every pass while the
/// host is merely hot: resolution pays runtime calls per profile,
/// and 64 profiles don't need two seconds each to spend two
/// minutes. The next pass starts at a profile that timed out under
/// what was left of the total, ahead of the unattempted names
/// behind it, since counting a truncated attempt as an attempt
/// can resonate -- where the attempt arcs divide the set evenly,
/// the same boundary names meet the same short remainder on every
/// pass and never claim at all. Failing that, it starts at the
/// first profile this one never attempted, or one place further
/// round where every profile got an attempt. A timeout under the
/// full per-profile bound doesn't keep the cursor, though: a
/// genuinely wedged profile spends that bound once, and then the
/// rotation moves on rather than handing it the head of every
/// pass. Scheduler refusals cost no runtime call, so they're
/// named before the clock is consulted and a late device profile
/// keeps its own reason rather than a timeout. Entries still
/// publish in name order, since the file's order is for readers
/// and only the attempt order is for fairness.
///
/// Config that won't load publishes nothing and removes nothing:
/// the state directory lives in the config nobody could parse. The
/// file already there doesn't empty itself at the cron by digest,
/// because the cron can't load that config either and prints
/// nothing; the old terms stale out instead, through capacity
/// staleness in `START` where a backend configures it and through
/// the parser's fifteen-minute manifest bound either way. A write
/// that fails removes the old file where it can, the snapshot's
/// rule, since a leftover would keep promising an image this pass
/// just failed to resolve until staleness caught it.
fn publish_manifests_once(
    config: &Path,
    observed_secs: u64,
    per_profile: Duration,
    total: Duration,
    elapsed: &dyn Fn() -> Duration,
    resolve: &ManifestResolver,
    schedule: &mut ManifestSchedule,
) -> Result<String, String> {
    let (cfg, config_sha256) = worker::load_config_hashed(config)?;
    if manifest_veto_collision(&cfg) {
        return Err(
            "manifest-veto-collision: veto_file is capacity/manifests.json; \
             the fact wasn't published and the veto wasn't touched"
                .into(),
        );
    }
    let names: Vec<String> = cfg.profiles.keys().cloned().collect();
    let order = manifest_order(&names, schedule.next.as_deref());
    let mut entries = BTreeMap::new();
    let mut truncated: Option<String> = None;
    let mut unattempted: Option<String> = None;
    for name in &order {
        let profile = &cfg.profiles[name];
        let entry = if let Some(why) = crate::htcondor::scheduler_manifest_refusal(
            &cfg,
            name,
            profile,
            schedule.disposable_proof,
        ) {
            manifest_unavailable(name, &why)
        } else {
            match total.checked_sub(elapsed()).filter(|d| !d.is_zero()) {
                None => {
                    let _ = unattempted.get_or_insert_with(|| name.clone());
                    manifest_unavailable(
                        name,
                        "manifest-timeout: the total publication bound was spent before this profile",
                    )
                }
                Some(remaining) => {
                    let bound = per_profile.min(remaining);
                    match resolve_bounded(&cfg, name, bound, resolve) {
                        Ok(claim)
                            if claim.valid()
                                && manifest_profile(
                                    &cfg,
                                    name,
                                    profile,
                                    schedule.disposable_proof,
                                ) =>
                        {
                            ManifestEntry {
                                name: name.clone(),
                                manifest: Some(claim),
                                unavailable: None,
                            }
                        }
                        Ok(_) => manifest_unavailable(
                            name,
                            "manifest-claim-invalid: the resolver returned a claim no reader may keep",
                        ),
                        Err(failure) => {
                            // Only a real timeout under a bound the
                            // total cut short is owed another attempt
                            // first. The producer's own error, however
                            // it words it, and a timeout that already
                            // had the full bound both let the rotation
                            // move on.
                            if failure.timed_out && bound < per_profile {
                                let _ = truncated.get_or_insert_with(|| name.clone());
                            }
                            manifest_unavailable(name, &failure.why)
                        }
                    }
                }
            }
        };
        entries.insert(name.clone(), entry);
    }
    let next = truncated
        .or(unattempted)
        .or_else(|| order.get(1).cloned())
        .or_else(|| order.first().cloned());
    let fact = ManifestsFact {
        schema: MANIFESTS_SCHEMA.into(),
        observed_secs,
        config_sha256: config_sha256.clone(),
        profiles: entries.into_values().collect(),
    };
    let path = cfg.state_dir.join("capacity/manifests.json");
    let body = serde_json::to_string(&fact).map_err(|e| e.to_string())?;
    write_manifest_fact(&path, body.as_bytes(), &atomic_write)?;
    // Only a publication advances the rotation. A failed pass
    // retries at the next check in the order it owed.
    schedule.next = next;
    Ok(config_sha256)
}

/// The fact's write, with the snapshot's cleanup: a failed write
/// removes the old fact where it can, rather than leaving a
/// promise this pass just failed to resolve.
type FactWriter<'a> = &'a dyn Fn(&Path, &[u8]) -> Result<(), String>;
fn write_manifest_fact(path: &Path, body: &[u8], write: FactWriter) -> Result<(), String> {
    if let Err(why) = write(path, body) {
        let _ = std::fs::remove_file(path);
        return Err(format!("manifest fact didn't write: {why}"));
    }
    Ok(())
}

/// Why a bounded resolution didn't produce a claim, and whether
/// the bound itself ran out. The caller needs that second answer
/// as a fact rather than a reason to match on, since the
/// producer's own error can say "manifest-timeout" too and isn't
/// owed the rotation cursor.
struct ResolveFailure {
    why: String,
    timed_out: bool,
}

/// One profile's resolution, waited on for `bound` at most.
///
/// The producer is synchronous and its preflight makes up to three
/// runtime calls, each bounded at fifteen seconds by the executor,
/// so no deadline passed in here could preempt it at twenty. The
/// resolution therefore runs on a thread of its own and this stops
/// waiting when the bound is spent. Said plainly: the abandoned
/// thread isn't killed, and a later profile in the same pass can
/// overlap it for a while. It finishes on the executor's own bounds
/// -- three calls at fifteen seconds, spawning included only where
/// the host itself isn't wedged -- its answer goes to a receiver
/// nobody holds, and the total bound caps how many a pass can leave
/// behind. What the bound protects is the publication and the node,
/// not the runtime process the executor already bounds.
fn resolve_bounded(
    cfg: &WorkerConfig,
    name: &str,
    bound: Duration,
    resolve: &ManifestResolver,
) -> Result<ManifestAd, ResolveFailure> {
    let failure = |why: String| ResolveFailure {
        why,
        timed_out: false,
    };
    let (tx, rx) = std::sync::mpsc::channel();
    let (cfg, name, resolve) = (cfg.clone(), name.to_string(), resolve.clone());
    std::thread::Builder::new()
        .name("farmd-manifest".into())
        .spawn(move || {
            let _ = tx.send(resolve(&cfg, &name));
        })
        .map_err(|e| {
            failure(format!(
                "manifest-resolver-unavailable: the thread didn't spawn: {e}"
            ))
        })?;
    match rx.recv_timeout(bound) {
        Ok(answer) => answer.map_err(failure),
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => Err(ResolveFailure {
            why: format!("manifest-timeout: resolution didn't finish within {bound:?}"),
            timed_out: true,
        }),
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => Err(failure(
            "manifest-resolver-unavailable: the resolver thread died".into(),
        )),
    }
}

/// Whether a pass is due: none has succeeded yet, the last one is
/// five minutes old, or the config bytes the minute check hashed
/// aren't the bytes it judged. A failed pass records nothing, so
/// every one of those stays true at the next check rather than
/// waiting five minutes on a config somebody already fixed.
fn manifest_due(published: Option<(&str, Duration)>, seen: Option<&str>) -> bool {
    published.is_none_or(|(digest, age)| age >= MANIFEST_PUBLISH_EVERY || seen != Some(digest))
}

/// The slow thread: publish, then check the config bytes every
/// minute and publish again on a change or at five minutes,
/// whichever comes first. It doesn't ride the ten-second declared
/// heartbeat, because image inspection isn't a heartbeat and a
/// wedged runtime shouldn't take the snapshot's freshness with it.
///
/// The minute check reads the config only to hash it, and that hash
/// is a hint: the pass reads the config again and binds its claims
/// to the bytes it parsed, so an edit between check and pass can
/// cost a publication, never a claim about bytes nobody judged. If
/// the config changes during inspection the digest won't match the
/// cron's, and the cron emits empty until the next pass. That's
/// the safe race.
fn manifest_thread(config: PathBuf, resolve: ManifestResolver) {
    let mut published: Option<(Instant, String)> = None;
    let mut schedule = ManifestSchedule {
        disposable_proof: crate::htcondor::disposable_governed_proof(),
        next: None,
    };
    loop {
        let seen = std::fs::read(&config).ok().map(|b| sha256_hex(&b));
        if manifest_due(
            published
                .as_ref()
                .map(|(at, digest)| (digest.as_str(), at.elapsed())),
            seen.as_deref(),
        ) {
            let started = Instant::now();
            match publish_manifests_once(
                &config,
                crate::now_ms() / 1000,
                MANIFEST_PER_PROFILE,
                MANIFEST_TOTAL,
                &|| started.elapsed(),
                &resolve,
                &mut schedule,
            ) {
                Ok(digest) => published = Some((started, digest)),
                Err(why) => eprintln!("farmd launcher: manifest fact didn't publish: {why}"),
            }
        }
        std::thread::sleep(MANIFEST_CHECK_EVERY);
    }
}

/// The manifest terms one capacity ad carries: the tokens, when
/// they were observed, the config digest they're bound to, and
/// the current static identity they have to join -- or the empty
/// set, with no time, digest, or identity at all.
#[derive(Default)]
struct ManifestTerms {
    tokens: String,
    observed: u64,
    digest: String,
    profiles: String,
    labels: String,
    tier: String,
    governed: bool,
}

/// The file is judged whole. Missing, torn, oversize, stale,
/// future-dated, bound to another config, veto-colliding, or
/// carrying a duplicate, unknown, missing, or misshapen entry all
/// read the same way, because none of them is a publication this
/// launcher made about this config. A config whose profile set
/// the file doesn't cover exactly can't be the config it was
/// judged against, whatever the digest field claims, and a claim
/// for a shape the scheduler or the producer refuses empties the
/// set in the same way. Ordinary capacity doesn't veto on any of
/// it; the claims simply disappear, which is also what a node with
/// no resolvable image honestly advertises.
///
/// A judged publication repeats the current profile tokens,
/// labels, tier, and governed identity beside its claims. Those
/// terms are what bind a hot claim to the cold static ad at the
/// parser, and each one compares directly with its static
/// counterpart, so a future matching requirement doesn't have to
/// reconstruct an encoding to ask the same question.
fn manifest_terms(cfg: &WorkerConfig, config_sha256: &str, now: u64) -> ManifestTerms {
    let empty = ManifestTerms::default();
    if manifest_veto_collision(cfg) {
        return empty;
    }
    let Some(static_id) = crate::htcondor::manifest_static(cfg) else {
        return empty;
    };
    let Some(bytes) = crate::htcondor::read_cap(
        &cfg.state_dir.join("capacity/manifests.json"),
        MANIFESTS_FILE_CAP,
    )
    .filter(|b| b.len() as u64 <= MANIFESTS_FILE_CAP) else {
        return empty;
    };
    let Ok(fact) = serde_json::from_slice::<ManifestsFact>(&bytes) else {
        return empty;
    };
    if fact.schema != MANIFESTS_SCHEMA
        || fact.config_sha256 != config_sha256
        || !sha256_id(&fact.config_sha256)
        || !crate::htcondor::manifest_fresh(fact.observed_secs, now)
        || fact.profiles.len() != cfg.profiles.len()
    {
        return empty;
    }
    let mut seen = BTreeSet::new();
    let mut tokens = Vec::new();
    for entry in &fact.profiles {
        let Some(profile) = cfg.profiles.get(&entry.name) else {
            return empty;
        };
        if !safe_id(&entry.name) || !seen.insert(entry.name.as_str()) {
            return empty;
        }
        match (&entry.manifest, &entry.unavailable) {
            // The governor is allowed here on purpose: the
            // publisher already refused it outside disposable
            // proof, and this cron can't see that environment.
            (Some(claim), None)
                if claim.valid() && manifest_profile(cfg, &entry.name, profile, true) =>
            {
                tokens.push(crate::htcondor::manifest_token(&entry.name, claim));
            }
            (None, Some(why)) if !why.is_empty() && why.len() <= 300 => {}
            _ => return empty,
        }
    }
    ManifestTerms {
        tokens: tokens.join(","),
        observed: fact.observed_secs,
        digest: fact.config_sha256,
        profiles: static_id.profiles,
        labels: static_id.labels,
        tier: static_id.tier,
        governed: static_id.governed,
    }
}

/// The startd-cron capacity ad: what this box promises right now, in
/// the units `START` compares requests against. The veto closes
/// admission before matching rather than in the wrapper, where a
/// refusal burns one of the job's attempts. `FarmCapacityObserved`
/// is the declared snapshot's own timestamp, never this cron's clock:
/// a launcher that stopped writing can't look fresh because the cron
/// kept running, so the staleness bound in `START` is what a dead
/// writer runs into. The launcher refreshes the snapshot on a
/// heartbeat, or an idle node would stale out between admissions.
/// Image readiness rides beside it on the same terms: the host
/// launcher probes each profile's pinned digest and writes
/// `capacity/readiness.json`, which both startds see through the
/// read-only capacity mount, and the cron republishes the probes'
/// own dates rather than its own.
///
/// The manifest terms ride along on every successful run, empty
/// set included. Omitting them where the fact is missing or invalid
/// would leave whether an old eligible value survives to how HTCondor
/// drops vanished cron attributes, and that's not a question
/// eligibility should turn on. The scope matters, though: a worker
/// config that won't load makes this return an error and the cron
/// prints nothing at all, so the previous terms stale out through
/// capacity staleness in `START` and the parser's fifteen-minute
/// manifest bound rather than being replaced. Both startds run this
/// cron, so both ads carry the same string; the parser is what
/// believes only the foreground partitionable one.
pub fn capacity_ad(worker_config: &Path) -> Result<String, String> {
    // One read: the digest the fact is judged against has to be
    // the config this ad's own numbers came from.
    let (cfg, digest) = worker::load_config_hashed(worker_config)?;
    Ok(capacity_ad_from(&cfg, &digest, crate::now_ms() / 1000))
}

fn capacity_ad_from(cfg: &WorkerConfig, config_sha256: &str, observed: u64) -> String {
    let presence_budget = worker::resolve_presence_budget(cfg, observed.saturating_mul(1000));
    let vetoed = cfg.veto_file.as_ref().is_some_and(|v| v.exists())
        || presence_budget.as_ref().is_some_and(|b| b.vetoed);
    let millicores = cfg.cpu_millicores.unwrap_or(cfg.cpus * 1000);
    let raw_fact = cfg
        .governor
        .as_ref()
        .and_then(|_| std::fs::read(cfg.state_dir.join("capacity/governor-fact.json")).ok())
        .and_then(|b| serde_json::from_slice::<crate::governor::GovernorFact>(&b).ok());
    let fact = raw_fact.as_ref().and_then(|f| f.resolved(observed * 1000));
    // The band renders from the raw fact: `band_ad` resolves it
    // itself, and resolving a fallback a second time rejects the
    // very state the first resolution produced.
    let band = if fact.is_some() {
        raw_fact
            .as_ref()
            .map(|f| crate::governor::band_ad(f, observed * 1000))
            .unwrap_or_default()
    } else {
        String::new()
    };
    // Governed identity is static in the startd config, and a fact
    // that doesn't resolve vetoes here. That settles no-fact and
    // invalid-fact in code, rather than in whether HTCondor drops
    // cron attributes that vanished.
    let vetoed = vetoed || (cfg.governor.is_some() && fact.is_none());
    // Absent, torn, or misshapen all veto, with no timestamp to
    // be fresh by. Zeros beside `FarmVetoed = False`
    // would promise the whole envelope on no evidence at all, which
    // is what a launcher that never started used to advertise.
    let declared = std::fs::read_to_string(cfg.state_dir.join("capacity/declared.json"))
        .ok()
        .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
        .filter(|d| {
            d.as_object().is_some_and(|o| {
                o.len() == 7
                    && [
                        "cpu",
                        "memory",
                        "background",
                        "disk",
                        "slots",
                        "background_slots",
                        "observed_secs",
                    ]
                    .iter()
                    .all(|k| {
                        o.get(*k)
                            .and_then(Value::as_u64)
                            .is_some_and(|n| n <= 1 << 55)
                    })
            })
        });
    // A stale but valid snapshot keeps its own time and vetoes on it.
    // The launcher republishes every ten seconds and the cron runs
    // every thirty, so ninety seconds is several missed heartbeats
    // rather than a busy host, and it's under the generator's 120s
    // staleness floor for `START`.
    let capacity_observed = declared
        .as_ref()
        .and_then(|d| d["observed_secs"].as_u64())
        .unwrap_or(0);
    let vetoed = vetoed
        || declared.is_none()
        || capacity_observed > observed.saturating_add(30)
        || observed.saturating_sub(capacity_observed) > 90;
    let declared = declared.unwrap_or_default();
    // Always emitted, empty lists and a zero date included, so an
    // ad from this cron never wears the undefined shape
    // Requirements reserves for a cron too old to publish
    // readiness at all. Names are safe ids at config load and
    // codes have the closed shape, so neither list needs quoting
    // past the quotes around it. The ready list is what matching
    // judges; the unready one, `name:code` each, is the operator's.
    let (ready, unready, ready_observed) = readiness_ad(cfg, observed);
    let cached_oci_digests = cached_oci_digests_ad(cfg, observed);
    let (env_milli, env_memory) = if vetoed {
        (0, 0)
    } else if let Some(ref budget) = presence_budget {
        budget.cpu_and_memory_caps(millicores, cfg.memory_bytes)
    } else {
        (millicores, cfg.memory_bytes)
    };
    let env_cpus = env_milli / 1000;
    let env_mem_mib = env_memory >> 20;
    let mut extra = String::new();
    if let Some(ref b) = presence_budget {
        extra.push_str(&format!(
            "FarmBudgetPercent = {}\nFarmBudgetReason = \"{}\"\n",
            b.percent, b.reason
        ));
    }
    if let Some(total_gpu) = cfg.gpu_memory_bytes {
        let free_gpu = if vetoed {
            0
        } else {
            presence_budget
                .as_ref()
                .map_or(total_gpu, |budget| budget.free_gpu_bytes(total_gpu))
        };
        extra.push_str(&format!(
            "FarmGpuMemoryBytes = {total_gpu}\nFarmFreeGpuMemoryBytes = {free_gpu}\n"
        ));
    }
    let m = manifest_terms(cfg, config_sha256, observed);
    format!(
        "{band}{extra}FarmDeclaredCpuMillicores = {}\nFarmDeclaredMemoryBytes = {}\nFarmDeclaredBackgroundBytes = {}\nFarmDeclaredDiskBytes = {}\nFarmDeclaredSlots = {}\nFarmDeclaredBackgroundSlots = {}\nFarmEnvelopeDiskBytes = {}\nFarmCapacityObserved = {capacity_observed}\n\
         FarmVetoed = {}\n\
         FarmEnvelopeCpus = {}\n\
         FarmEnvelopeMemoryMiB = {}\n\
         FarmEnvelopeDiskKiB = {}\n\
         FarmManifests = \"{}\"\n\
         FarmManifestsObserved = {}\n\
         FarmManifestsConfigDigest = \"{}\"\n\
         FarmManifestsProfiles = \"{}\"\n\
         FarmManifestsLabels = \"{}\"\n\
         FarmManifestsDataTier = \"{}\"\n\
         FarmManifestsGoverned = {}\n\
         FarmSlots = {}\n\
         FarmCachedOciDigests = \"{}\"\n\
         FarmReadyProfiles = \"{}\"\n\
         FarmUnreadyProfiles = \"{}\"\n\
         FarmReadyObserved = {ready_observed}\n-\n",
        declared["cpu"].as_u64().unwrap_or(0), declared["memory"].as_u64().unwrap_or(0), declared["background"].as_u64().unwrap_or(0), declared["disk"].as_u64().unwrap_or(0), declared["slots"].as_u64().unwrap_or(0), declared["background_slots"].as_u64().unwrap_or(0), fact.as_ref().map(|f| f.base_disk_bytes).filter(|n| *n > 0).unwrap_or(cfg.disk_bytes), if vetoed { "True" } else { "False" },
        env_cpus,
        env_mem_mib,
        cfg.disk_bytes >> 10,
        m.tokens,
        m.observed,
        m.digest,
        m.profiles,
        m.labels,
        m.tier,
        if m.governed { "True" } else { "False" },
        fact.as_ref().map(|f| f.foreground_slots).unwrap_or(cfg.slots),
        cached_oci_digests.join(","),
        ready.join(","),
        unready.join(","),
    )
}

/// One slot type's `START`: the class it takes, the classification
/// its tier admits, and a capacity ad fresh enough to trust. Every
/// term is a requirement, since `Rank` can't enforce a boundary, and
/// an absent cron attribute leaves the expression undefined, which
/// matches nothing. That's the safe reading of a box whose first
/// capacity run hasn't happened.
///
/// Image readiness isn't duplicated here, and that limit is real:
/// the job ad carries no profile name, so `START` couldn't ask
/// whether this job's digest is in the store without publishing
/// one. The job's Requirements asks instead, which is also where
/// the static profile token already lives, and the launcher asks
/// again on the host before it declares or displaces anything. A
/// cold image is liveness rather than a boundary -- the wrapper's
/// full fresh preflight still refuses the attempt by name -- so an
/// old job, a hand-edited ad, or a stale race that slips past
/// matching costs the start Condor already counted, and it can't
/// move work onto the wrong box or evict background work first.
pub(crate) fn start_expr(slot: &str, tier: &str, staleness: u64, governed: bool) -> String {
    // The launcher's `governor::accounted`, spelled in ClassAd:
    // benchmarks count whole, a factor at or below 1000 is raw (zero
    // included, since a fact may carry it), and the rest rounds up.
    // Plain division here matched benchmarks the launcher then
    // refused, and it put division by zero into governed START.
    fn accounted(value: &str, factor: &str) -> String {
        // ClassAd integers wrap silently at i64, so a declaration at
        // the spec's own 2^55 bound used to account negative and pass
        // the cap. Past 2^53 the value stays raw, which every real
        // bound refuses, and the multiplication can't wrap.
        format!(
            "((TARGET.FarmClass =?= \"benchmark\" || {factor} <= 1000 || {value} > 9007199254740992) ? {value} : ({value} * 1000 + {factor} - 1) / {factor})"
        )
    }
    // ClassAd's ?: binds tighter than *, so an unparenthesised
    // fallback multiplies the exact declaration too. The live proof
    // watched a 1000-millicore job judge as a million.
    let cpu = accounted(
        "(TARGET.FarmCpuMillicores ?: (TARGET.RequestCpus * 1000))",
        "FarmForegroundCpuMilli",
    );
    let mem = accounted(
        "(TARGET.FarmMemoryBytes ?: (TARGET.RequestMemory * 1048576))",
        "FarmForegroundMemoryMilli",
    );
    let bg_mem = accounted(
        "(TARGET.FarmMemoryBytes ?: (TARGET.RequestMemory * 1048576))",
        "FarmBackgroundMemoryMilli",
    );
    let disk = "(TARGET.FarmDiskBytes ?: (TARGET.RequestDisk * 1024))";
    let common = format!(
        "{} && FarmVetoed =?= False && (time() - FarmCapacityObserved) >= -30 && (time() - FarmCapacityObserved) <= {staleness} && (NumDynamicSlots is undefined || NumDynamicSlots < FarmSlots) && TARGET.RequestDisk <= FarmEnvelopeDiskKiB",
        crate::htcondor::start_clauses(slot, tier));
    if slot == "background" {
        let common = format!("{} && FarmVetoed =?= False && (time() - FarmCapacityObserved) >= -30 && (time() - FarmCapacityObserved) <= {staleness}", crate::htcondor::start_clauses(slot,tier));
        // No band term: background runs while the owner is present and
        // compresses under primary work. The rest mirrors the
        // launcher's soak refusal -- concurrency, cap, shared base,
        // shared disk -- and an absent cap is undefined, so a missing
        // or cap-failed fact matches nothing.
        return format!("{common} && TARGET.RequestCpus <= FarmEnvelopeCpus && FarmBackgroundConcurrency >= 1 && FarmDeclaredBackgroundSlots < FarmBackgroundConcurrency && {bg_mem} + FarmDeclaredBackgroundBytes <= FarmSoakMemoryCapBytes && {bg_mem} + FarmDeclaredMemoryBytes + FarmDeclaredBackgroundBytes <= min({{FarmBaseMemoryBytes, FarmEnvelopeMemoryMiB * 1048576}}) && {disk} + FarmDeclaredDiskBytes <= FarmEnvelopeDiskBytes");
    }
    // Governed foreground mirrors `admission_refusal` term for term,
    // apart from the host reserve only the launcher can read. Two jobs
    // in one negotiation cycle still see the same snapshot, since the
    // cron publishes every thirty seconds; the launcher is the quota
    // that settles that race, and its loser waits or spends a start.
    let band = if governed {
        format!(" && FarmDeclaredSlots < FarmSlots && {cpu} + FarmDeclaredCpuMillicores <= FarmBandCpuMillicores && {mem} + FarmDeclaredMemoryBytes <= FarmBandMemoryBytes && {mem} + FarmDeclaredMemoryBytes + FarmDeclaredBackgroundBytes <= FarmBaseMemoryBytes && {disk} + FarmDeclaredDiskBytes <= FarmEnvelopeDiskBytes")
    } else {
        String::new()
    };
    format!("{common} && TARGET.RequestCpus <= FarmEnvelopeCpus && TARGET.RequestMemory <= FarmEnvelopeMemoryMiB{band}")
}

fn collector_requirements(cfg: &PoolConfig) -> String {
    // No clause limits itself with MyType: a sender asserts that
    // string, while the update command picks the collector's table,
    // so a startd clause keyed on it wouldn't bind the same token
    // publishing a schedd ad. Identity plus name is the whole rule.
    // `[.]` rather than `\\.` because the proofs watched the escaped
    // form match nothing live while classad_eval called it true.
    let domain = &cfg.domain;
    let dotted = domain.replace('.', "[.]");
    let server_name = cfg.server.name.replace('.', "[.]");
    let mut clauses = vec![
        // Scope the collector's internal undefined-identity self-ad strictly to
        // the pool's own collector name (`farmd-pool@<host>`) or server name so
        // unauthenticated startd ads can never bypass identity checks (HIGH-8).
        format!(
            "(TARGET.AuthenticatedIdentity is undefined && regexp(\"^(farmd-pool@.*|{server_name}[.]{dotted}(@.*)?)$\", TARGET.Name))"
        ),
        "(TARGET.AuthenticatedIdentity == \"condor@family\")".to_string(),
        format!("(TARGET.AuthenticatedIdentity == \"condor@{domain}\")"),
    ];
    for n in cfg
        .nodes
        .iter()
        .flat_map(|n| [n.name.clone(), format!("{}-bg", n.name)])
    {
        let n = &Node {
            name: n,
            address: String::new(),
            port: 0,
            worker_config: Default::default(),
            backfill: false,
        };
        clauses.push(format!(
            "(TARGET.AuthenticatedIdentity == \"{}@{domain}\" && \
             regexp(\"^(slot[0-9]+(_[0-9]+)?@)?{}[.]{dotted}(@.*)?$\", TARGET.Name))",
            n.name, n.name
        ));
    }
    clauses.join(" || ")
}

fn bracket(address: &str) -> String {
    if address.contains(':') {
        format!("[{address}]")
    } else {
        address.into()
    }
}

/// The configuration every daemon shares, from the shape the pool
/// proofs ran, with standing intervals in place of the proofs'
/// five-second cycles. Daemon traffic rides family and match
/// passwords, so `DAEMON` and `ADMINISTRATOR` stay undefined and deny
/// token holders; `condor@password` stays in `ALLOW_CLIENT` because
/// a signing-key holder presents that identity to its clients.
fn common(cfg: &PoolConfig, name: &str, address: &str, daemons: &str) -> String {
    // Workers and clients dial the forwarding host where one exists;
    // the server keeps binding its own address, on the same port,
    // because TCP_FORWARDING_HOST rewrites the advertised address and
    // keeps the bind port.
    let dial = if name == cfg.server.name {
        cfg.server.address.as_str()
    } else {
        cfg.forwarding_host
            .as_deref()
            .unwrap_or(&cfg.server.address)
    };
    let domain = &cfg.domain;
    let user = &cfg.operator_user;
    let root = cfg.state_root.join(name);
    let root = root.display();
    let eps = cfg
        .nodes
        .iter()
        .flat_map(|n| {
            [
                format!("{}@{domain}", n.name),
                format!("{}-bg@{domain}", n.name),
            ]
        })
        .collect::<Vec<_>>()
        .join(" ");
    let ipv6 = if cfg.server.address.contains(':') {
        "True"
    } else {
        "False"
    };
    format!(
        "RELEASE_DIR = /usr\n\
         LOCAL_DIR = {root}\n\
         LOCAL_CONFIG_FILE = {root}/none.local\n\
         REQUIRE_LOCAL_CONFIG_FILE = false\n\
         LOCAL_CONFIG_DIR =\n\
         RUN = $(LOCAL_DIR)/run/condor\n\
         LOG = $(LOCAL_DIR)/log/condor\n\
         LOCK = $(LOCAL_DIR)/lock/condor\n\
         SPOOL = $(LOCAL_DIR)/lib/condor/spool\n\
         EXECUTE = $(LOCAL_DIR)/lib/condor/execute\n\
         ETC = /etc/condor\n\
         BIN = /usr/bin\n\
         LIB = /usr/lib64/condor\n\
         SBIN = /usr/sbin\n\
         LIBEXEC = /usr/libexec/condor\n\
         SHARE = /usr/share/condor\n\
         SEC_PASSWORD_DIRECTORY = $(LOCAL_DIR)/passwords.d\n\
         SEC_TOKEN_SYSTEM_DIRECTORY = $(LOCAL_DIR)/tokens.d\n\
         SEC_TOKEN_DIRECTORY = $(LOCAL_DIR)/tokens.d\n\
         DAEMON_LIST = {daemons}\n\
         FULL_HOSTNAME = {name}.{domain}\n\
         HOSTNAME = {name}\n\
         HOST_ALIAS = {name}.{domain}\n\
         MASTER_NAME = {name}.{domain}\n\
         SCHEDD_NAME = {name}.{domain}\n\
         STARTD_NAME = {name}.{domain}\n\
         SEC_USE_FAMILY_SESSION = True\n\
         CONDOR_HOST = {server}\n\
         COLLECTOR_HOST = {collector}:{sport}\n\
         COLLECTOR_PORT = {sport}\n\
         COLLECTOR_NAME = farmd-pool\n\
         USE_SHARED_PORT = True\n\
         BIND_ALL_INTERFACES = False\n\
         NETWORK_INTERFACE = {address}\n\
         ENABLE_IPV6 = {ipv6}\n\
         ENABLE_IPV4 = {not6}\n\
         UID_DOMAIN = {domain}\n\
         TRUST_DOMAIN = {domain}\n\
         FILESYSTEM_DOMAIN = {domain}\n\
         TRUST_UID_DOMAIN = True\n\
         SEC_DEFAULT_AUTHENTICATION = REQUIRED\n\
         SEC_DEFAULT_ENCRYPTION = REQUIRED\n\
         SEC_DEFAULT_INTEGRITY = REQUIRED\n\
         SEC_DEFAULT_CRYPTO_METHODS = AES\n\
         SEC_DEFAULT_AUTHENTICATION_METHODS = IDTOKENS\n\
         SEC_DEFAULT_SESSION_DURATION = 3600\n\
         SEC_ENABLE_MATCH_PASSWORD_AUTHENTICATION = True\n\
         SEC_ENABLE_REMOTE_ADMINISTRATION = False\n\
         SEC_ENABLE_TOKEN_REQUEST = False\n\
         SEC_ENABLE_TOKEN_FETCH = False\n\
         SEC_ACCEPT_CAPABILITY_TOKENS = False\n\
         COLLECTOR_DEBUG = D_ALWAYS D_ERROR D_STATUS D_MACHINE\n\
         DENY_ADMINISTRATOR = *\n\
         DENY_CONFIG = *\n\
         DENY_OWNER = *\n\
         DENY_NEGOTIATOR = {eps}\n\
         ALLOW_READ = {user}@{domain} condor@{domain}\n\
         DENY_READ = {eps}\n\
         ALLOW_CLIENT = {user}@{domain} condor@{domain} {eps} condor@password condor@parent condor@family\n\
         ALLOW_WRITE = {user}@{domain}\n\
         ALLOW_NEGOTIATOR = condor@{domain}\n\
         ALLOW_ADVERTISE_STARTD = {eps}\n\
         ALLOW_ADVERTISE_MASTER = {eps} condor@{domain}\n\
         ALLOW_ADVERTISE_SCHEDD = condor@{domain}\n\
         DAGMAN_USE_STRICT = 0\n\
         STARTER_DISABLE_USER_SUPPLIED_TRANSFER_PLUGINS = True\n\
         BASE_CGROUP =\n\
         CGROUP_MEMORY_LIMIT_POLICY = none\n\
         STARTER_ALLOW_RUNAS_OWNER = True\n\
         UPDATE_INTERVAL = 30\n\
         MASTER_UPDATE_INTERVAL = 30\n\
         POLLING_INTERVAL = 5\n\
         NEGOTIATOR_INTERVAL = 20\n\
         NEGOTIATOR_CYCLE_DELAY = 5\n\
         NEGOTIATOR_MIN_INTERVAL = 5\n\
         NEGOTIATOR_PRE_JOB_RANK = 0\n\
         CLAIM_PARTITIONABLE_LEFTOVERS = True\n\
         SCHEDD_INTERVAL = 15\n\
         CCB_HEARTBEAT_INTERVAL = 30\n\
         MAX_JOB_RETIREMENT_TIME = 60\n",
        server = dial,
        collector = bracket(dial),
        sport = cfg.server.port,
        not6 = if ipv6 == "True" { "False" } else { "True" },
    )
}

fn node_extra(cfg: &PoolConfig, node: &Node, w: &WorkerConfig) -> String {
    let root = cfg.state_root.join(&node.name);
    let root = root.display();
    let tier = w.data_tier.as_deref().unwrap();
    let cpus = w.cpu_millicores.unwrap_or(w.cpus * 1000) / 1000;
    // Absolute, from the worker config, in HTCondor's own units. A
    // percentage disk provisions from what the daemon sees, which on
    // a container is the host filesystem, so two nodes with the same
    // config would promise different disks.
    let memory = w.memory_bytes >> 20;
    let disk = w.disk_bytes >> 10;
    // Attrs without its START lines: the pool writes each slot's
    // START once, with capacity terms, rather than relying on
    // HTCondor taking the later redefinition.
    let attrs = node_attrs(w, &node.name, tier);
    let backfill = if node.backfill {
        format!(
            "SLOT_TYPE_2 = cpus={cpus}, memory={memory}, disk={disk}\n\
             SLOT_TYPE_2_PARTITIONABLE = True\n\
             SLOT_TYPE_2_BACKFILL = True\n\
             NUM_SLOTS_TYPE_2 = 1\n\
             SLOT_TYPE_2_START = {}\n\
             SLOT_TYPE_2_PREEMPT = size(ResourceConflict?:\"\") > 0\n",
            start_expr(
                "backfill",
                tier,
                cfg.capacity_staleness_secs,
                w.governor.is_some()
            )
        )
    } else {
        String::new()
    };
    format!(
        "{attrs}\
         USER_JOB_WRAPPER = {root}/shared/launcher-wrapper\n\
         SHARED_PORT_PORT = {port}\n\
         CCB_ADDRESS = {collector}:{sport}\n\
         PRIVATE_NETWORK_NAME = {name}-private\n\
         NUM_CPUS = {cpus}\n\
         MEMORY = {memory}\n\
         DISK = {disk}\n\
         SLOT_TYPE_1 = cpus={cpus}, memory={memory}, disk={disk}\n\
         SLOT_TYPE_1_PARTITIONABLE = True\n\
         NUM_SLOTS_TYPE_1 = 1\n\
         SLOT_TYPE_1_START = {start}\n\
         {backfill}\
         MODIFY_REQUEST_EXPR_REQUESTMEMORY = quantize(RequestMemory, {{ {quantum} }})\n\
         SLOT_WEIGHT = max({{Cpus, Memory / 4096}})\n\
         START = False\n\
         SUSPEND = False\n\
         PREEMPT = False\n\
         KILL = False\n\
         CONTINUE = True\n\
         WANT_SUSPEND = False\n\
         WANT_VACATE = True\n\
         STARTD_CRON_JOBLIST = FARMD_CAPACITY\n\
         STARTD_CRON_FARMD_CAPACITY_EXECUTABLE = {root}/shared/capacity-cron\n\
         STARTD_CRON_FARMD_CAPACITY_PERIOD = 30\n\
         STARTD_CRON_FARMD_CAPACITY_MODE = Periodic\n\
         STARTD_CRON_AUTOPUBLISH = If_Changed\n\
         STARTD_CRON_FARMD_CAPACITY_RECONFIG = False\n\
         STARTD_CRON_FARMD_CAPACITY_KILL = True\n",
        port = node.port,
        collector = bracket(
            cfg.forwarding_host
                .as_deref()
                .unwrap_or(&cfg.server.address)
        ),
        sport = cfg.server.port,
        name = node.name,
        start = start_expr(
            "primary",
            tier,
            cfg.capacity_staleness_secs,
            w.governor.is_some()
        ),
        quantum = cfg.memory_quantum_mib,
    )
}

fn background_extra(cfg: &PoolConfig, node: &Node, w: &WorkerConfig) -> Option<String> {
    let resolved = w.governor.as_ref().and_then(|g| g.resolve().ok())?;
    // The template can't know a remote node's clamps, so the cap
    // resolved against configured memory decides only whether a
    // background startd exists. HTCondor reads MEMORY in MiB and
    // DISK in KiB, with memory as a 32-bit integer, so the bookkeeping
    // numbers book the concurrency and 1 TiB in its units, not bytes:
    // the byte spelling made the startd refuse its own config while
    // pool-check called the node ready. Slot memory is bookkeeping like its
    // CPUs and disk, and the fact's cap in START, resolved by the
    // runtime against the clamped base, is the only memory bound.
    resolved.background_cap(w.memory_bytes)?;
    let conc = resolved.background_concurrency;
    let root = cfg.state_root.join(&node.name);
    let root = root.display();
    let tier = w.data_tier.as_deref().unwrap();
    Some(format!("{}FarmPlacement = \"background\"\nUSER_JOB_WRAPPER = {root}/shared/launcher-wrapper\nSHARED_PORT_PORT = {}\nCCB_ADDRESS = {}:{}\nPRIVATE_NETWORK_NAME = {}-bg-private\nNUM_CPUS = {conc}\nMEMORY = {}\nDISK = 1073741824\nSLOT_TYPE_1 = cpus={conc}, memory={}, disk=1073741824\nSLOT_TYPE_1_PARTITIONABLE = True\nNUM_SLOTS_TYPE_1 = 1\nMODIFY_REQUEST_EXPR_REQUESTMEMORY = quantize(RequestMemory, {{ 128 }})\nSLOT_WEIGHT = max({{Cpus, Memory / 4096}})\nSLOT_TYPE_1_START = {}\nSTART = False\nSUSPEND = False\nPREEMPT = False\nKILL = False\nCONTINUE = True\nWANT_SUSPEND = False\nWANT_VACATE = True\nSTARTD_CRON_JOBLIST = FARMD_CAPACITY\nSTARTD_CRON_FARMD_CAPACITY_EXECUTABLE = {root}/shared/capacity-cron\nSTARTD_CRON_FARMD_CAPACITY_PERIOD = 30\nSTARTD_CRON_FARMD_CAPACITY_MODE = Periodic\nSTARTD_CRON_AUTOPUBLISH = If_Changed\nSTARTD_CRON_FARMD_CAPACITY_RECONFIG = False\nSTARTD_CRON_FARMD_CAPACITY_KILL = True\n",
        node_attrs(w,&node.name,tier),node.port+1000,bracket(cfg.forwarding_host.as_deref().unwrap_or(&cfg.server.address)),cfg.server.port,node.name,conc * 128,conc * 128,
        start_expr("background",tier,cfg.capacity_staleness_secs,true)))
}

fn podman_unit(
    cfg: &PoolConfig,
    name: &str,
    what: &str,
    node: Option<(&Node, &WorkerConfig)>,
) -> String {
    let root = cfg.state_root.join(name);
    let root = root.display().to_string();
    let farmd = cfg.farmd_binary.display();
    // A startd sees its own tree plus exactly what the cron and
    // wrapper name: shared config and scripts, the capacity
    // directory, and the launcher socket directory, all read-only.
    // A read-only bind still accepts socket connects, while unlink
    // and creation come back EROFS, so custody beside the socket
    // stays host-owned in both startds. The foreground token simply
    // doesn't exist in the background container.
    let (extra_dirs, mounts) = match node {
        Some((n, w)) => {
            let fg = cfg.state_root.join(&n.name);
            let shared = fg.join("shared");
            let capacity = w.state_dir.join("capacity");
            let launcher = fg.join("launcher");
            (
                format!(
                    " {} {} {}",
                    shared.display(),
                    capacity.display(),
                    launcher.display()
                ),
                format!(
                    " -v {0}:{0}:ro,z -v {1}:{1}:ro,z -v {2}:{2}:ro,z",
                    shared.display(),
                    capacity.display(),
                    launcher.display()
                ),
            )
        }
        None => (
            String::new(),
            format!(" -v {root}/condor_config:/etc/condor/condor_config:ro,z"),
        ),
    };
    // Generous runaway bounds, not proven needs: a schedd holding a
    // queue gets more than a startd transferring job material, and
    // tmpfs charges the same cgroup. A two-node run won't prove them.
    let memory = if node.is_some() { "4g" } else { "8g" };
    let state_pre = if node.is_none() {
        format!("ExecStartPre=/usr/bin/mkdir -p -m 700 {root}/farmd-state\n         ExecStartPre=/usr/bin/chmod 700 {root}/farmd-state\n         ")
    } else {
        String::new()
    };
    format!(
        "[Unit]\n\
         Description=farmd HTCondor {what} ({name})\n\
         After=network-online.target\n\n\
         [Service]\n\
         # The image is pulled out of band and pinned by digest;\n\
         # --pull=never keeps a registry outage or a moved tag from\n\
         # changing the daemon under a running queue. The containers\n\
         # pin lives at the state root, which no container sees, and\n\
         # seccomp stays the settled runtime default.\n\
         ExecStartPre=/usr/bin/mkdir -p {root}/run/condor {root}/log/condor \\\n\
         \x20 {root}/lock/condor {root}/lib/condor/spool {root}/lib/condor/execute \\\n\
         \x20 {root}/passwords.d {root}/tokens.d{extra_dirs}\n\
         {state_pre}ExecStart=/usr/bin/env -u CONTAINER_HOST -u CONTAINER_CONNECTION \\\n\
         \x20 -u CONTAINERS_CONF -u PODMAN_CONNECTIONS_CONF \\\n\
         \x20 CONTAINERS_CONF_OVERRIDE={state_root}/containers.conf \\\n\
         \x20 /usr/bin/podman run --rm --name farmd-condor-{name} --pull=never \\\n\
         \x20 --init --network=host --userns=keep-id --cap-drop=ALL \\\n\
         \x20 --security-opt no-new-privileges --privileged=false \\\n\
         \x20 --pid=private --ipc=private --uts=private --cgroupns=private \\\n\
         \x20 --cgroups=enabled --env-host=false --http-proxy=false \\\n\
         \x20 --read-only --tmpfs /tmp:rw,size=256m --tmpfs /run:rw,size=64m \\\n\
         \x20 --tmpfs /var/tmp:rw,size=256m --pids-limit=4096 --memory={memory} --memory-swap={memory} \\\n\
         \x20 -v {root}:{root}:Z{mounts} -v {farmd}:{farmd}:ro \\\n\
         \x20 -e CONDOR_CONFIG={root}/condor_config -e HOME={root} \\\n\
         \x20 -e USER={user} --entrypoint /usr/sbin/condor_master \\\n\
         \x20 {image} -f\n\
         ExecStop=/usr/bin/env -u CONTAINER_HOST -u CONTAINER_CONNECTION -u CONTAINERS_CONF -u PODMAN_CONNECTIONS_CONF CONTAINERS_CONF_OVERRIDE={state_root}/containers.conf /usr/bin/podman stop farmd-condor-{name}\n\
         Restart=on-failure\n\
         RestartSec=10\n\
         TimeoutStopSec=120\n\n\
         [Install]\n\
         WantedBy=default.target\n",
        state_root = cfg.state_root.display(),
        user = cfg.operator_user,
        image = cfg.condor_image,
    )
}

fn token_script(cfg: &PoolConfig) -> String {
    let domain = &cfg.domain;
    let root = cfg.state_root.display();
    let life = cfg.token_lifetime_secs;
    let mut out = format!(
        "#!/bin/sh\n\
         # Run once, on the server host, as the operator. It creates the\n\
         # signing key if absent and one scoped token per identity, then\n\
         # stops: moving a node token to its node over an approved\n\
         # channel is the operator's step, and no token value belongs in\n\
         # a log, a template, or a repository. Execute nodes stay keyless,\n\
         # so one node's token can't mint another identity.\n\
         set -eu\n\
         umask 077\n\
         S={root}/{server}\n\
         mkdir -p \"$S/passwords.d\" \"$S/tokens.d\"\n\
         if [ ! -e \"$S/passwords.d/POOL\" ]; then\n\
         \x20 head -c 48 /dev/urandom | od -An -tx1 | tr -d ' \\n' > \"$S/passwords.d/POOL\"\n\
         \x20 chmod 600 \"$S/passwords.d/POOL\"\n\
         fi\n\
         mint() {{ # identity file authz...\n\
         \x20 id=$1; file=$2; shift 2\n\
         \x20 if [ -e \"$file\" ]; then echo \"keeping $file\"; return; fi\n\
         \x20 args=\"\"\n\
         \x20 for z in \"$@\"; do args=\"$args -authz $z\"; done\n\
         \x20 # shellcheck disable=SC2086\n\
         \x20 env -u CONTAINER_HOST -u CONTAINER_CONNECTION -u CONTAINERS_CONF \\\n\
         \x20   -u PODMAN_CONNECTIONS_CONF CONTAINERS_CONF_OVERRIDE={root}/containers.conf \\\n\
         \x20   /usr/bin/podman run --rm --pull=never --network=none --no-hosts \\\n\
         \x20   --userns=keep-id --cap-drop=ALL --security-opt no-new-privileges \\\n\
         \x20   --privileged=false --pid=private --ipc=private --uts=private \\\n\
         \x20   --cgroupns=private --cgroups=enabled --env-host=false --http-proxy=false \\\n\
         \x20   --read-only --tmpfs /tmp:rw,size=64m --pids-limit=256 --memory=512m --memory-swap=512m \\\n\
         \x20   -v \"$S:$S:Z\" -e CONDOR_CONFIG=\"$S/condor_config\" -e HOME=\"$S\" \\\n\
         \x20   --entrypoint /usr/bin/condor_token_create {image} \\\n\
         \x20   -identity \"$id\" -lifetime {life} $args > \"$file.tmp\"\n\
         \x20 chmod 600 \"$file.tmp\" && mv \"$file.tmp\" \"$file\"\n\
         }}\n\
         mint condor@{domain} \"$S/tokens.d/tok\" ADVERTISE_SCHEDD ADVERTISE_MASTER NEGOTIATOR READ CLIENT\n\
         mkdir -p {root}/usr/tokens.d\n\
         mint {user}@{domain} {root}/usr/tokens.d/tok WRITE CLIENT\n",
        server = cfg.server.name,
        image = cfg.condor_image,
        user = cfg.operator_user,
    );
    for name in cfg
        .nodes
        .iter()
        .flat_map(|n| [n.name.clone(), format!("{}-bg", n.name)])
    {
        out += &format!("mkdir -p {root}/{name}/tokens.d {root}/{name}/passwords.d\nmint {name}@{domain} {root}/{name}/tokens.d/tok ADVERTISE_STARTD ADVERTISE_MASTER\n");
    }
    out += "# Copy each node's tokens.d/tok to that node alone. Rotate by\n\
            # removing a token file and rerunning; the lifetime above is\n\
            # the longest a leaked node token stays useful.\n";
    out
}

fn shim(cfg: &PoolConfig, tool: &str) -> String {
    let root = cfg.state_root.display();
    let state = cfg.state_root.join(&cfg.server.name).join("farmd-state");
    let state = state.display();
    format!(
        "#!/bin/sh\n\
         # farmd calls the real tool in the pinned image. The client\n\
         # config and operator token live under usr and the spool\n\
         # under the server state, so those are the only trees here;\n\
         # POOL and node tokens don't exist in this container. Host\n\
         # networking stays, because the tools dial the collector.\n\
         mkdir -p -m 700 {root}/usr {state} && chmod 700 {state} || exit 1\n         W=\"$PWD\"; case \"$W\" in {root}/usr|{root}/usr/*|{state}|{state}/*) ;; *) W={root}/usr;; esac\n\
         exec env -u CONTAINER_HOST -u CONTAINER_CONNECTION -u CONTAINERS_CONF \\\n\
         \x20 -u PODMAN_CONNECTIONS_CONF CONTAINERS_CONF_OVERRIDE={root}/containers.conf \\\n\
         \x20 /usr/bin/podman run --rm --pull=never --network=host --userns=keep-id \\\n\
         \x20 --cap-drop=ALL --security-opt no-new-privileges --privileged=false \\\n\
         \x20 --pid=private --ipc=private --uts=private --cgroupns=private \\\n\
         \x20 --cgroups=enabled --env-host=false --http-proxy=false \\\n\
         \x20 --read-only --tmpfs /tmp:rw,size=256m --tmpfs /run:rw,size=64m \\\n\
         \x20 --pids-limit=512 --memory=2g --memory-swap=2g \\\n\
         \x20 -v {root}/usr:{root}/usr:z -v {state}:{state}:z -w \"$W\" \\\n\
         \x20 -e HOME={root}/usr -e USER={user} \\\n\
         \x20 -e CONDOR_CONFIG=\"$CONDOR_CONFIG\" --entrypoint /usr/bin/{tool} \\\n\
         \x20 {image} \"$@\"\n",
        user = cfg.operator_user,
        image = cfg.condor_image,
    )
}

/// Every file a standing pool needs, printed with the path it belongs
/// at and nothing installed. The header says what the operator still
/// owes, because a template that reads as a deployment invites
/// somebody to skip the checks between the two.
pub fn pool_templates(path: &Path) -> Result<String, String> {
    let Checked {
        cfg,
        workers,
        ephemeral,
    } = check(path)?;
    let root = cfg.state_root.display().to_string();
    let farmd = cfg.farmd_binary.display().to_string();
    let mut files: Vec<(String, String)> = Vec::new();
    let server_extra = format!(
        "SHARED_PORT_PORT = {}\nCOLLECTOR_REQUIREMENTS = {}\nIGNORE_INVALIDATE = {}\n{}",
        cfg.server.port,
        collector_requirements(&cfg),
        if cfg.ignore_invalidate {
            "True"
        } else {
            "False"
        },
        cfg.forwarding_host
            .as_ref()
            .map(|h| format!("TCP_FORWARDING_HOST = {h}\n"))
            .unwrap_or_default(),
    );
    files.push((
        format!("{root}/{}/condor_config", cfg.server.name),
        common(
            &cfg,
            &cfg.server.name,
            &cfg.server.address,
            "MASTER, COLLECTOR, NEGOTIATOR, SCHEDD",
        ) + &server_extra,
    ));
    files.push((
        format!(
            "~/.config/systemd/user/farmd-condor-{}.service",
            cfg.server.name
        ),
        podman_unit(&cfg, &cfg.server.name, "server", None),
    ));
    // The client config the tools run under. It starts no daemon, so
    // its address is the server's and its port is nobody's.
    files.push((
        format!("{root}/usr/condor_config"),
        common(&cfg, "usr", &cfg.server.address, "MASTER"),
    ));
    for (node, w) in cfg.nodes.iter().zip(&workers) {
        let n = &node.name;
        let proof = if std::env::var("FARMD_GOVERNED_CONDOR_PROOF").as_deref() == Ok("disposable") {
            "Environment=FARMD_GOVERNED_CONDOR_PROOF=disposable\n                 "
        } else {
            ""
        };
        files.push((
            format!("{root}/{n}/condor_config"),
            common(&cfg, n, &node.address, "MASTER, STARTD") + &node_extra(&cfg, node, w),
        ));
        files.push((
            format!("~/.config/systemd/user/farmd-condor-{n}.service"),
            podman_unit(&cfg, n, "execute node", Some((node, w))),
        ));
        files.push((
            format!("~/.config/systemd/user/farmd-launcher-{n}.service"),
            format!(
                "[Unit]\n\
                 Description=farmd HTCondor launcher ({n})\n\
                 After=network.target\n\n\
                 [Service]\n\
                 # Host-side on purpose: sibling containers, the socket,\n\
                 # and the aggregate quotas all live where the work runs.\n\
                 # The startd container reaches only the socket.\n\
                 {proof}                 ExecStart={farmd} htcondor launcher --config {root}/{n}/shared/worker.json \\\n\
                 \x20 --node {n} --socket {root}/{n}/launcher/launcher.sock \\\n\
                 \x20 --execute-root {root}/{n}/lib/condor/execute \\\n\
                 \x20 --log {root}/{n}/launcher.jsonl\n\
                 Restart=on-failure\n\
                 RestartSec=5\n\n\
                 [Install]\n\
                 WantedBy=default.target\n"
            ),
        ));
        files.push((
            format!("{root}/{n}/shared/launcher-wrapper  (mode 755)"),
            format!(
                "#!/bin/sh\n\
                 # USER_JOB_WRAPPER inside the startd container. The\n\
                 # transferred executable is ignored, as it always was;\n\
                 # this sends the scratch directory and nothing else.\n\
                 exec {farmd} htcondor launch --socket {root}/{n}/launcher/launcher.sock\n"
            ),
        ));
        files.push((
            format!("{root}/{n}/shared/capacity-cron  (mode 755)"),
            format!(
                "#!/bin/sh\n\
                 # Startd cron passes its job name first, so drop it here\n\
                 # rather than teaching farmd a phantom argument.\n\
                 shift\n\
                 exec {farmd} htcondor capacity-ad --config {root}/{n}/shared/worker.json\n"
            ),
        ));
    }
    for (node, w) in cfg.nodes.iter().zip(&workers) {
        if let Some(extra) = background_extra(&cfg, node, w) {
            let n = format!("{}-bg", node.name);
            files.push((
                format!("{root}/{n}/condor_config"),
                common(&cfg, &n, &node.address, "MASTER, STARTD") + &extra,
            ));
            files.push((
                format!("~/.config/systemd/user/farmd-condor-{n}.service"),
                podman_unit(&cfg, &n, "background startd", Some((node, w))),
            ));
        }
    }
    files.push((
        format!("{root}/containers.conf"),
        crate::executor::PIN_TEXT.into(),
    ));
    files.push((
        format!("{root}/mint-tokens  (mode 755, server host only)"),
        token_script(&cfg),
    ));
    for tool in [
        "condor_submit",
        "condor_submit_dag",
        "condor_q",
        "condor_rm",
        "condor_status",
        "condor_history",
    ] {
        files.push((format!("{root}/bin/{tool}  (mode 755)"), shim(&cfg, tool)));
    }
    files.push((
        format!("{root}/backend.json"),
        format!(
            "{}\n",
            serde_json::to_string_pretty(&json!({
                "backend": "htcondor",
                // Under the server directory, because that unit mounts
                // only its own tree and the schedd reads the spool.
                "state_dir": format!("{root}/{}/farmd-state", cfg.server.name),
                "submitter": cfg.submitter,
                "condor_config": format!("{root}/usr/condor_config"),
                "condor_bin_dir": format!("{root}/bin"),
                "schedd": Value::Null,
                "inventory": cfg.nodes.iter().map(|n| &n.name).collect::<Vec<_>>(),
                "upload_quota_bytes": cfg.upload_quota_bytes,
                "upload_quota_files": cfg.upload_quota_files,
                "capacity_staleness_secs": cfg.capacity_staleness_secs,
            }))
            .unwrap()
        ),
    ));
    let mut out = format!(
        "# farmd HTCondor pool templates -- printed, not installed.\n\
         #\n\
         # One inventory generated the backend list, every ALLOW list,\n\
         # COLLECTOR_REQUIREMENTS, and the token script, so they can't\n\
         # disagree about which nodes exist. Fixed ports sit outside\n\
         # the ephemeral range {}-{}, slots are partitionable with\n\
         # absolute disk, and START judges class, classification, and\n\
         # a capacity ad no older than {}s before anything transfers.\n\
         #\n\
         # Before work runs, an operator still owes: pull the pinned\n\
         # image and containers.conf on every host, copy each node's worker config to\n\
         # {root}/<node>/shared/worker.json, run mint-tokens on the server\n\
         # and move each node token to its node alone, place these\n\
         # files, start the server and wait until condor_status -collector\n         # answers, then start each launcher before its startd. HTCondor\n\
         # suffixes the real hostname onto the schedd name, so read it\n\
         # from `condor_status -schedd -af Name` once the server is up\n\
         # and put that exact name in backend.json's schedd field. Then ask\n\
         # `farmd htcondor pool-check --backend-config {root}/backend.json`\n\
         # and believe it over the daemon logs: a node whose shared\n\
         # port never bound still advertises, without an address.\n\
         #\n\
         {invalidate}         # Nothing here switches a backend default, and no object-store\n\
         # plugin is configured. The host-store plugin seam is where one\n\
         # belongs once bucket ownership and consent are decided; job-\n\
         # supplied transfer plugins stay disabled either way.\n",
        ephemeral.0,
        ephemeral.1,
        cfg.capacity_staleness_secs,
        invalidate = if cfg.ignore_invalidate {
            ""
        } else {
            "# IGNORE_INVALIDATE is OFF in this pool: a node token can invalidate ads it may not publish.\n"
        }
    );
    for (path, body) in files {
        out += &format!("\n# ===== {path}\n{body}");
    }
    Ok(out)
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct LaunchRequest {
    cwd: String,
}

#[derive(Clone)]
struct Declared {
    millicores: u64,
    memory: u64,
    disk: u64,
    class: String,
    background: bool,
    exclusive: bool,
    reclaim: Arc<std::sync::atomic::AtomicBool>,
}
impl Default for Declared {
    fn default() -> Self {
        Self {
            millicores: 0,
            memory: 0,
            disk: 0,
            class: "ci".into(),
            background: false,
            exclusive: false,
            reclaim: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        }
    }
}

/// Launcher bounds from the same resolved fact the cron publishes.
/// A governed box without a valid fact admits nothing.
fn launcher_bounds(cfg: &WorkerConfig, now_ms: u64) -> Result<governor::AdmissionBounds, String> {
    let disk = if cfg.disk_bytes == 0 {
        u64::MAX
    } else {
        cfg.disk_bytes
    };
    if cfg.governor.is_none() {
        return Ok(governor::AdmissionBounds {
            band_cpu: cfg.millicores(),
            band_memory: cfg.memory_bytes,
            static_cpu: cfg.millicores(),
            static_memory: cfg.memory_bytes,
            disk,
            slots: cfg.slots,
            soak_cap: None,
            reserve_bytes: 0,
            foreground_cpu_milli: 1000,
            foreground_memory_milli: 1000,
            background_memory_milli: 1000,
            background_concurrency: 128,
        });
    }
    let f = std::fs::read(cfg.state_dir.join("capacity/governor-fact.json"))
        .ok()
        .and_then(|b| serde_json::from_slice::<governor::GovernorFact>(&b).ok())
        .and_then(|f| f.resolved(now_ms))
        .ok_or("governor-fact-missing: governed launcher admits nothing without a valid fact")?;
    Ok(governor::AdmissionBounds {
        band_cpu: f.cpu_millicores,
        band_memory: f.memory_bytes,
        static_cpu: f.base_cpu_millicores,
        static_memory: f.base_memory_bytes,
        disk: f.base_disk_bytes,
        slots: f.foreground_slots,
        soak_cap: f.soak_memory_cap_bytes,
        reserve_bytes: f.reserve_bytes,
        foreground_cpu_milli: f.foreground_cpu_milli,
        foreground_memory_milli: f.foreground_memory_milli,
        background_memory_milli: f.background_memory_milli,
        background_concurrency: f.background_concurrency,
    })
}

/// The host side of one execute node. The startd container can reach
/// this socket and nothing else on the host, and a request carries a
/// scratch directory alone: the node is this launcher's own, the job
/// is the envelope already in that scratch, and the profile comes
/// from the worker config the wrapper reads. There's no field a
/// caller could use to name another node, another config, or a
/// command.
///
/// HTCondor's bookkeeping isn't a host quota. A backfill slot shadows
/// the primary's resources, a stale ad can match past the envelope,
/// and a starter that retries can arrive twice, so the launcher
/// bounds what actually runs here: one attempt per scratch, the
/// worker's slots in flight, and aggregate declared CPU, memory, and
/// disk inside the worker's totals. A refusal answers `could_not_run`
/// and the schedd retries it, which spends an attempt -- the same
/// price any admission race pays, and why `START` carries the steady
/// state before matching. Image readiness gets the same second
/// judgment here, before custody, reclaim, declaration, or a cgroup:
/// Requirements can't bind an old job, a hand-edited ad, or a digest
/// pruned since the ad, and a job this node can't run mustn't evict
/// background work on its way to finding that out. The gate doesn't
/// make an unpinned retry attempt-free; a pinned claim the box
/// can't prove is the narrow exception, and no submit path pins one
/// yet.
pub struct Launcher {
    config: PathBuf,
    node: String,
    socket: PathBuf,
    execute_root: PathBuf,
    log: Option<PathBuf>,
    program: PathBuf,
    governor: Option<Arc<governor::Runtime>>,
    readiness: Arc<ReadinessShared>,
    /// The producer, named here so a fixture's launcher resolves
    /// no real runtime. Production is always `manifest_claim`.
    manifests: ManifestResolver,
}

/// One arrival at the launcher, as the gates judge it: where its
/// scratch and spawn risk stand, the client that has to stay alive,
/// and the declarations another arrival could have joined meanwhile.
struct LaunchArrival<'a> {
    scratch: &'a Path,
    risk: &'a Path,
    stream: &'a std::os::unix::net::UnixStream,
    state: &'a Mutex<BTreeMap<PathBuf, Declared>>,
}

impl Launcher {
    /// A launcher for one node, running this binary as its wrapper.
    pub fn new(
        config: &Path,
        node: &str,
        socket: &Path,
        execute_root: &Path,
        log: Option<&Path>,
    ) -> Result<Launcher, String> {
        Ok(Launcher {
            config: config.into(),
            node: node.into(),
            socket: socket.into(),
            execute_root: execute_root.into(),
            log: log.map(PathBuf::from),
            program: std::env::current_exe().map_err(|e| e.to_string())?,
            governor: None,
            readiness: Arc::new(ReadinessShared::default()),
            manifests: manifest_resolver(),
        })
    }

    /// Bind the socket and answer until the process stops. The
    /// production caller drops the inherited `CONTAINERS_*`
    /// variables before it gets here, in `cli`, because that's the
    /// process entry and this isn't: a test serves in-process, on a
    /// thread beside other tests, where mutating the environment
    /// would race whatever they're reading.
    pub fn serve(&self) -> Result<(), String> {
        use std::os::unix::fs::PermissionsExt;
        if !safe_id(&self.node) {
            return Err(format!("bad-id: node {:?} must be a safe id", self.node));
        }
        let cfg = worker::load_config(&self.config)?;
        // Governed execution stays refused until disposable proof;
        // the runtime wiring below is what that proof will exercise.
        startd_attrs_from(&cfg, &self.node)?;
        // Before ownership clears anything: a direct launcher
        // whose veto is the manifest fact would otherwise erase
        // the veto at startup, then recreate it with every pass.
        // Pool templates refuse the name earlier still.
        if manifest_veto_collision(&cfg) {
            return Err(
                "manifest-veto-collision: veto_file is capacity/manifests.json; \
                 give the veto its own name in capacity/"
                    .into(),
            );
        }
        let governor = match &cfg.governor {
            Some(g) => Some(governor::start(g.resolve()?, &cfg)?),
            None => None,
        };
        std::fs::create_dir_all(&self.execute_root).map_err(|e| e.to_string())?;
        let root = self
            .execute_root
            .canonicalize()
            .map_err(|e| format!("execute-root {}: {e}", self.execute_root.display()))?;
        let parent = self
            .socket
            .parent()
            .ok_or("launcher socket has no parent")?;
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700))
            .map_err(|e| e.to_string())?;
        // A stale socket from a dead launcher is ours to replace; a
        // live one answers a connect and stays.
        if self.socket.exists() {
            if std::os::unix::net::UnixStream::connect(&self.socket).is_ok() {
                return Err(format!(
                    "launcher-live: {} already answers",
                    self.socket.display()
                ));
            }
            std::fs::remove_file(&self.socket).map_err(|e| e.to_string())?;
        }
        let listener = std::os::unix::net::UnixListener::bind(&self.socket)
            .map_err(|e| format!("bind {}: {e}", self.socket.display()))?;
        std::fs::set_permissions(&self.socket, std::fs::Permissions::from_mode(0o600))
            .map_err(|e| e.to_string())?;
        // Ownership first, then the snapshot. A second launcher fails
        // on the governor lock or the live socket above without erasing
        // residents it doesn't own, and a launcher that failed earlier
        // leaves the old file to stale out rather than a fresh zero.
        // Absence vetoes while custody seeds below.
        let _ = std::fs::remove_file(cfg.state_dir.join("capacity/declared.json"));
        // The last launcher's readiness goes with it, for the same
        // reason and under the same ownership: an inherited file
        // could vouch for a digest pruned while nothing was
        // running, where absence publishes no ready profile until
        // the first sweep below lands.
        let _ = std::fs::remove_file(cfg.state_dir.join("capacity/readiness.json"));
        let _ = std::fs::remove_file(cfg.state_dir.join("capacity/cached-oci-digests.json"));
        // The manifest fact clears at the same moment, for the same
        // reason. A restarted launcher mustn't advertise yesterday's
        // image behind today's process, and absence already reads
        // as the empty set at the cron, so no placeholder has to
        // stand in while the first pass resolves. Clearing it any
        // earlier would let a second launcher erase a live node's
        // eligibility before it refused the socket.
        let _ = std::fs::remove_file(cfg.state_dir.join("capacity/manifests.json"));
        // A risk file that outlived the last launcher is custody
        // nobody proved. The envelope it belonged to isn't in the
        // file, so each one holds the whole node as bound until
        // an operator
        // proves the container gone, removes the file, and
        // restarts the launcher; admitting beside it on a guess is
        // exactly the quota lie the file exists to prevent.
        let mut seeded = BTreeMap::new();
        if let Ok(entries) = std::fs::read_dir(parent) {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if name.starts_with("risk-") {
                    seeded.insert(
                        entry.path(),
                        Declared {
                            millicores: cfg.cpu_millicores.unwrap_or(cfg.cpus * 1000),
                            memory: cfg.memory_bytes,
                            disk: cfg.disk_bytes,
                            // Benchmarks account whole, so unproven
                            // custody holds the node it seeded rather
                            // than a discounted share of it.
                            class: "benchmark".into(),
                            ..Declared::default()
                        },
                    );
                }
            }
        }
        let state: Arc<Mutex<BTreeMap<PathBuf, Declared>>> = Arc::new(Mutex::new(seeded));
        snapshot(&cfg, &state.lock().unwrap());
        // The heartbeat that makes the snapshot's timestamp mean
        // "the launcher is alive and this is its state", rather than
        // "something last changed". It reloads the config each tick
        // and writes nothing where that fails, so a broken config
        // stales the ad closed instead of refreshing it on old totals.
        {
            let (state, config) = (state.clone(), self.config.clone());
            std::thread::spawn(move || loop {
                std::thread::sleep(Duration::from_secs(10));
                if let Ok(cfg) = worker::load_config(&config) {
                    snapshot(&cfg, &state.lock().unwrap());
                }
            });
        }
        // Image readiness, beside the heartbeat and never under
        // the accounting lock: a wedged runtime costs its probe
        // bound here, where it can't hold an admission or a
        // snapshot behind it. The socket is already bound and the
        // accept loop doesn't wait for this thread, since a slow
        // store at startup shouldn't delay a warm profile's first
        // job; the admission gate waits, bounded, only where its
        // own profile has no verdict yet and this first sweep is
        // still out. The first sweep runs at once, since startup
        // just removed the inherited file, and later ones sleep
        // thirty seconds after the sweep they follow rather than on
        // a fixed clock a slow sweep would overrun. The config
        // reloads each sweep, as the heartbeat's does, and a broken
        // one writes nothing, so the last verdicts stale closed
        // instead of refreshing on profiles nobody configured any
        // more. Each group merges into the file as it lands, under
        // the lock a wrapper correction also takes. Full probe
        // errors stay in this log; the file and the ad carry codes.
        // A persistent cold store would otherwise print the same
        // lines twice a minute, so only a changed set of errors
        // prints.
        {
            let config = self.config.clone();
            let readiness = self.readiness.clone();
            std::thread::spawn(move || {
                let mut logged: Vec<String> = Vec::new();
                let mut first = true;
                loop {
                    if let Ok(cfg) = worker::load_config(&config) {
                        let errors =
                            readiness_sweep(&cfg, crate::now_ms() / 1000, &mut |updates| {
                                publish_readiness_updates(
                                    &cfg,
                                    &readiness,
                                    updates,
                                    crate::now_ms() / 1000,
                                    false,
                                )
                            });
                        if errors != logged {
                            for why in &errors {
                                eprintln!(
                                    "farmd launcher: image readiness: {}",
                                    truncate_str(&clean_text(why), 600)
                                );
                            }
                            logged = errors;
                        }
                        let oci_observed = crate::now_ms() / 1000;
                        let digests = worker::probe_cached_oci_digests_for_worker(&cfg);
                        publish_cached_oci_digests(&cfg, oci_observed, digests);
                    }
                    if first {
                        // Set even where the config broke between
                        // startup and here: that sweep isn't coming,
                        // and the gate should refuse by name rather
                        // than wait out its bound on every job.
                        readiness
                            .first_sweep_done
                            .store(true, std::sync::atomic::Ordering::SeqCst);
                        first = false;
                    }
                    std::thread::sleep(Duration::from_secs(30));
                }
            });
        }
        // The manifest thread starts only now, with ownership
        // proved and the old fact gone. Its first pass can take two
        // minutes on a wedged runtime; the socket answers
        // throughout, and the cron emits the empty set until a
        // publication lands.
        {
            let (config, resolve) = (self.config.clone(), self.manifests.clone());
            if let Err(e) = std::thread::Builder::new()
                .name("farmd-manifests".into())
                .spawn(move || manifest_thread(config, resolve))
            {
                eprintln!("farmd launcher: the manifest thread didn't spawn: {e}");
            }
        }
        for stream in listener.incoming() {
            let Ok(stream) = stream else { continue };
            let (state, root) = (state.clone(), root.clone());
            let me = Launcher {
                config: self.config.clone(),
                node: self.node.clone(),
                socket: self.socket.clone(),
                execute_root: self.execute_root.clone(),
                log: self.log.clone(),
                program: self.program.clone(),
                governor: governor.clone(),
                readiness: self.readiness.clone(),
                manifests: self.manifests.clone(),
            };
            std::thread::spawn(move || me.handle(stream, &root, &state));
        }
        Ok(())
    }

    fn record(&self, job: &str, rc: i32, ms: u64, why: &str) {
        let Some(log) = &self.log else { return };
        // Job, outcome, time, and the wrapper's reason. That
        // reason can carry scratch paths; this log stays on the node.
        let line = json!({"at_ms": crate::now_ms(), "node": self.node, "job": job,
                          "rc": rc, "ms": ms, "why": truncate_str(&clean_text(why), 300)});
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(log)
        {
            let _ = writeln!(f, "{line}");
        }
    }

    fn handle(
        &self,
        mut stream: std::os::unix::net::UnixStream,
        root: &Path,
        state: &Mutex<BTreeMap<PathBuf, Declared>>,
    ) {
        let started = Instant::now();
        let (rc, out, err, job) = self.launch(&mut stream, root, state);
        self.record(&job, rc, started.elapsed().as_millis() as u64, &err);
        let _ = stream.write_all(
            json!({"rc": rc, "out": out, "err": err})
                .to_string()
                .as_bytes(),
        );
    }
}

fn peer_uid(stream: &std::os::unix::net::UnixStream) -> Option<u32> {
    use std::os::unix::io::AsRawFd;
    let mut cred: libc::ucred = unsafe { std::mem::zeroed() };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    let rc = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            &mut cred as *mut _ as *mut libc::c_void,
            &mut len,
        )
    };
    (rc == 0).then_some(cred.uid)
}

/// What one envelope declares, bounded before it's believed. A
/// malformed envelope declares nothing and still takes a slot: the
/// wrapper refuses it by its own name, and the launcher doesn't get
/// to invent a second vocabulary for broken transfers.
fn snapshot(cfg: &WorkerConfig, running: &BTreeMap<PathBuf, Declared>) {
    let b = launcher_bounds(cfg, crate::now_ms()).unwrap_or(governor::AdmissionBounds {
        band_cpu: 0,
        band_memory: 0,
        static_cpu: 0,
        static_memory: 0,
        disk: 0,
        slots: 0,
        soak_cap: None,
        reserve_bytes: 0,
        foreground_cpu_milli: 1000,
        foreground_memory_milli: 1000,
        background_memory_milli: 1000,
        background_concurrency: 128,
    });
    let mut u = governor::DeclaredWork::default();
    for j in running.values() {
        u.add_bounded(
            &b,
            if j.background { "soak" } else { &j.class },
            j.millicores,
            j.memory,
            j.disk,
        );
    }
    // `atomic_write` creates the state directory, which a fresh node
    // hasn't got yet, and it uses a unique temporary, since the state
    // mutex only serializes one process. A failure is said out loud and
    // removes the old snapshot where it can: absence vetoes now, where
    // a leftover file would keep promising the envelope until the
    // staleness bound caught it, and the heartbeat heals either way.
    let path = cfg.state_dir.join("capacity/declared.json");
    let body = serde_json::json!({"cpu": u.primary_cpu, "memory": u.primary_memory,
        "background": u.soak_memory, "disk": u.disk, "slots": u.primary_slots,
        "background_slots": u.soak_slots, "observed_secs": crate::now_ms() / 1000});
    if let Err(why) = atomic_write(&path, body.to_string().as_bytes()) {
        eprintln!("farmd launcher: declared snapshot didn't write: {why}");
        let _ = std::fs::remove_file(&path);
    }
}
/// What a validated transfer declares. The shape, state, quotas,
/// generation, and this box's config were all judged before this
/// runs, so nothing here defaults a missing field or invents a
/// second vocabulary for a broken transfer.
/// The shortest victim prefix that satisfies accounted admission and
/// the host reserve together. Those differ by the background factor,
/// so a prefix that stops at admission can leave a survivor whose raw
/// bytes still shed the candidate; the trial keeps selecting while
/// either check refuses, and gives up where no prefix works.
fn select_victims<'a>(
    running: &'a BTreeMap<PathBuf, Declared>,
    bounds: &governor::AdmissionBounds,
    used: governor::DeclaredWork,
    want: &Declared,
    reserve_ok: impl Fn(u64) -> bool,
) -> Option<Vec<&'a Declared>> {
    let mut victims: Vec<_> = running.iter().filter(|(_, j)| j.background).collect();
    victims.sort_by(|(pa, a), (pb, b)| {
        (a.class != "backfill")
            .cmp(&(b.class != "backfill"))
            .then(b.memory.cmp(&a.memory))
            .then(a.class.cmp(&b.class))
            .then(pa.cmp(pb))
    });
    let mut trial = used;
    let mut raw_kept = running
        .values()
        .fold(0u64, |n, j| n.saturating_add(j.memory));
    let mut selected = Vec::new();
    for (_, j) in victims {
        selected.push(j);
        raw_kept = raw_kept.saturating_sub(j.memory);
        trial.soak_memory = trial.soak_memory.saturating_sub(governor::accounted(
            j.memory,
            bounds.background_memory_milli,
            &j.class,
        ));
        trial.soak_slots -= 1;
        trial.disk = trial.disk.saturating_sub(j.disk);
        trial.soak_disk = trial.soak_disk.saturating_sub(j.disk);
        if governor::admission_refusal(
            bounds,
            &trial,
            &want.class,
            want.millicores,
            want.memory,
            want.disk,
        )
        .is_none()
            && reserve_ok(raw_kept)
        {
            return Some(selected);
        }
    }
    None
}

fn declared(t: &crate::htcondor::Transfer, profile: &worker::Profile) -> Result<Declared, String> {
    let (job, r) = (&t.job, &t.job.spec.resources);
    if profile.executor.kind != "podman" {
        return Err(format!(
            "launcher-container-required: profile {} isn't Podman work",
            job.spec.profile
        ));
    }
    Ok(Declared {
        millicores: r.millicores(),
        memory: r.memory_bytes,
        // The priced scratch, not the declaration alone: a zero-disk
        // job still lands an input, a log, and an upload. The log cap
        // clamps the way the wrapper clamps it, rather than pricing
        // whatever the envelope claimed. This bounds admission, not
        // writes, since an ungoverned container has no hard disk quota.
        disk: crate::htcondor::priced_disk(r.disk_bytes, t.upload_quota_bytes, t.log_cap_bytes),
        class: job.spec.class.clone(),
        background: job.spec.background(),
        exclusive: r.exclusive,
        reclaim: Arc::new(std::sync::atomic::AtomicBool::new(false)),
    })
}

/// Whether the wrapper client is gone. The starter signals that
/// client on eviction and cancel, so its stream closing is the only
/// notice the host gets; a peek that reads nothing and doesn't error
/// with EAGAIN means the other end closed.
fn client_gone(stream: &std::os::unix::net::UnixStream) -> bool {
    use std::os::unix::io::AsRawFd;
    let mut byte = 0u8;
    let rc = unsafe {
        libc::recv(
            stream.as_raw_fd(),
            &mut byte as *mut u8 as *mut libc::c_void,
            1,
            libc::MSG_PEEK | libc::MSG_DONTWAIT,
        )
    };
    rc == 0
        || (rc < 0
            && !matches!(
                std::io::Error::last_os_error().raw_os_error(),
                Some(libc::EAGAIN) | Some(libc::EINTR)
            ))
}

fn launcher_duplicate(job: &str) -> (i32, String, String, String) {
    (
        97,
        String::new(),
        "launcher-duplicate: this scratch already has an attempt in flight".into(),
        job.to_string(),
    )
}

/// An ordinary refusal, unless another arrival declared this
/// scratch while a probe was out. The state lock stays held across
/// the recheck and the write, because declaration inserts under the
/// same lock and a check that let go first would still let this
/// refusal land in a live attempt's scratch.
fn refuse_unless_declared(
    scratch: &Path,
    node: &str,
    why: &str,
    job: &str,
    state: &Mutex<BTreeMap<PathBuf, Declared>>,
) -> (i32, String, String, String) {
    let running = state.lock().unwrap();
    if running.contains_key(scratch) {
        return launcher_duplicate(job);
    }
    let rc = crate::htcondor::refuse_scratch(scratch, node, why);
    (rc, String::new(), why.to_string(), job.to_string())
}

/// A manifest mismatch as the launcher's answer, where this start
/// is still the launcher's to answer. A client that went away
/// during the runtime probe gets `None`, so the caller keeps the
/// refusal it already owed -- the wait loop's vacated sentence
/// included -- rather than accounting an eviction as a claim
/// disagreement. Custody in doubt gets no launcher giveback
/// either, and for a stronger reason than the accounting: a
/// retained container record or uncleared spawn risk has to keep
/// its envelope in `state`, which only the ordinary flow through
/// admission and the wrapper does. That flow still rewrites the
/// wrapper's giveback from the state the launcher owns, so the
/// attempt spends either way and nothing here invents a second
/// custody path to save a displacement.
fn manifest_refusal(
    scratch: &Path,
    node: &str,
    risk: &Path,
    stream: &std::os::unix::net::UnixStream,
    job: &str,
    state: &Mutex<BTreeMap<PathBuf, Declared>>,
    mismatch: Option<(crate::htcondor::Giveback, String)>,
) -> Option<(i32, String, String, String)> {
    // The resolver argument has already run by the time this is
    // called, and a runtime probe is long enough for another arrival
    // to declare the same scratch. Judge that first, whatever the
    // claim said, and keep the lock across the write below.
    let running = state.lock().unwrap();
    if running.contains_key(scratch) {
        return Some(launcher_duplicate(job));
    }
    let (giveback, why) = mismatch?;
    if client_gone(stream) || custody_held(scratch, risk) {
        return None;
    }
    let rc = crate::htcondor::giveback_scratch(scratch, node, &why, giveback);
    Some((rc, String::new(), why, job.to_string()))
}

impl Launcher {
    /// The launcher's own image-readiness gate, reading the latest
    /// file on every call and judging this profile on its own date,
    /// in the cron's vocabulary. Matching already asked, but it
    /// can't bind every arrival: a job submitted before readiness
    /// existed, a hand-edited ad, a legacy cron whose undefined
    /// attributes Requirements lets through, a config edit after
    /// the ad, and a digest pruned since the last cron all reach
    /// this socket looking exactly like honest work. This is the
    /// current binary and its sweep thread is running, so there's
    /// no legacy shape to let through here -- cold, stale, future,
    /// key-mismatched, and unprobed all refuse by name, before the
    /// caller touches custody, reclaim, declaration, or a cgroup.
    ///
    /// The one wait is startup. Ownership removed the inherited
    /// file and the first parallel sweep is still out, so a profile
    /// with no verdict yet waits, bounded, for its own answer rather
    /// than spending the start Condor counted on a race with the
    /// launcher's own restart. A warm profile whose group already
    /// landed doesn't wait for a wedged neighbour, a verdict that's
    /// already cold or stale doesn't wait at all, and an evicted
    /// candidate leaves at once. The bound sits well past one
    /// probe's thirty seconds plus spawn overhead on a hot host; a
    /// sweep thread that somehow never answers costs this wait once
    /// per job, not a hang. Past the first sweep nothing waits: a
    /// profile added by a config edit is unprobed until the next
    /// round, and that's a refusal by name, not a queue inside the
    /// launcher.
    fn judge_readiness(
        &self,
        cfg: &WorkerConfig,
        name: &str,
        profile: &worker::Profile,
        stream: &std::os::unix::net::UnixStream,
    ) -> Result<(), String> {
        let deadline = Instant::now() + Duration::from_secs(180);
        loop {
            let file = read_readiness(cfg);
            match profile_readiness(file.as_ref(), name, profile, crate::now_ms() / 1000) {
                Ok(_) => return Ok(()),
                Err(code)
                    if matches!(code.as_str(), "readiness-unavailable" | "readiness-missing")
                        && !self
                            .readiness
                            .first_sweep_done
                            .load(std::sync::atomic::Ordering::SeqCst)
                        && Instant::now() < deadline =>
                {
                    if client_gone(stream) {
                        return Err("launcher-vacated: the wrapper client is gone".into());
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
                Err(code) => {
                    return Err(format!(
                        "{code}: profile {name} isn't image-ready in the launcher's latest verdict, so nothing here declares, displaces, or runs it"
                    ))
                }
            }
        }
    }

    /// One readiness gate's answer, shared by the gate ahead of the
    /// wait and the one on every wait pass so they can't disagree
    /// about a digest that closes between them. A readiness error
    /// first asks whether a pinned claim makes it an attempt-free
    /// giveback, because a dead digest is exactly what
    /// `manifest_mismatch` gives back free, and only a `None`
    /// falls through to the readiness refusal in the readiness
    /// words. The edges are `manifest_refusal`'s, not new ones: an
    /// unpinned job resolves nothing, a client that went away
    /// keeps the vacated sentence, custody in doubt gets no
    /// launcher giveback and meets this gate's ordinary refusal,
    /// exactly as an unpinned cold job does, and a claim the
    /// box still proves beside a stale or future-dated verdict
    /// isn't a mismatch at all, so readiness keeps its ordinary
    /// refusal there. The giveback is for a claim the box can't
    /// prove, not for a verdict that's merely old.
    fn readiness_answer(
        &self,
        cfg: &WorkerConfig,
        transfer: &crate::htcondor::Transfer,
        profile: &worker::Profile,
        arrival: &LaunchArrival<'_>,
    ) -> Option<(i32, String, String, String)> {
        let why = self
            .judge_readiness(cfg, &transfer.job.spec.profile, profile, arrival.stream)
            .err()?;
        let job = &transfer.job.id;
        if let Some(out) = manifest_refusal(
            arrival.scratch,
            &self.node,
            arrival.risk,
            arrival.stream,
            job,
            arrival.state,
            crate::htcondor::manifest_mismatch(cfg, transfer, &*self.manifests),
        ) {
            return Some(out);
        }
        Some(refuse_unless_declared(
            arrival.scratch,
            &self.node,
            &why,
            job,
            arrival.state,
        ))
    }

    fn launch(
        &self,
        stream: &mut std::os::unix::net::UnixStream,
        root: &Path,
        state: &Mutex<BTreeMap<PathBuf, Declared>>,
    ) -> (i32, String, String, String) {
        let refuse = |why: String| (97, String::new(), format!("launcher: {why}"), String::new());
        if peer_uid(stream) != Some(unsafe { libc::geteuid() }) {
            return refuse("peer isn't the operator".into());
        }
        let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));
        // One line, and the client keeps its end open: that stream is
        // how an eviction reaches the host, so reading to end of file
        // would wait for the very death we're listening for.
        let mut bytes = Vec::new();
        let mut byte = [0u8; 1];
        while bytes.len() < (64 << 10) {
            match stream.read(&mut byte) {
                Ok(0) => break,
                Ok(_) if byte[0] == b'\n' => break,
                Ok(_) => bytes.push(byte[0]),
                Err(_) => return refuse("request unreadable".into()),
            }
        }
        let req: LaunchRequest = match serde_json::from_slice(&bytes) {
            Ok(r) => r,
            Err(e) => return refuse(format!("bad request: {e}")),
        };
        // Canonical on both sides, and strictly under the root: a
        // symlinked scratch or the root itself is nobody's attempt.
        let Ok(scratch) = Path::new(&req.cwd).canonicalize() else {
            return refuse("scratch doesn't exist".into());
        };
        let bg = root
            .parent()
            .and_then(|p| p.parent())
            .and_then(|p| p.parent())
            .map(|p| {
                p.with_file_name(format!("{}-bg", self.node))
                    .join("lib/condor/execute")
            });
        if scratch == root
            || !(scratch.starts_with(root) || bg.as_ref().is_some_and(|b| scratch.starts_with(b)))
        {
            return refuse("scratch outside the execute root".into());
        }
        let risk = self.socket.with_file_name(format!(
            "risk-{}",
            &sha256_hex(scratch.display().to_string().as_bytes())[..16]
        ));
        let cfg = match worker::load_config(&self.config) {
            Ok(c) => c,
            Err(e) => {
                // A pinned job whose envelope and start both judge
                // clean takes its attempt back here: there's no
                // config to re-derive from, and displacing work for
                // the wrapper to say the same thing helps nobody.
                // Anything else keeps the load's own refusal.
                if let Ok(transfer) = crate::htcondor::read_transfer(&scratch) {
                    if crate::htcondor::validate_transfer_start(
                        &transfer,
                        crate::htcondor::job_generation(&scratch),
                    )
                    .is_ok()
                    {
                        if let Some(out) = manifest_refusal(
                            &scratch,
                            &self.node,
                            &risk,
                            stream,
                            &transfer.job.id,
                            state,
                            crate::htcondor::manifest_unavailable(&transfer, &e),
                        ) {
                            return out;
                        }
                    }
                }
                return refuse_unless_declared(&scratch, &self.node, &e, "", state);
            }
        };
        // The whole transfer and this box's config, before custody,
        // reclaim, declaration, or a cgroup. A candidate the wrapper
        // would refuse mustn't displace background work first. This is
        // once per admission decision: the wrapper reparses as a
        // second process, so a scratch mutated during the wait isn't
        // bound to this envelope by a hash.
        let transfer = match crate::htcondor::read_transfer(&scratch) {
            Ok(t) => t,
            Err(why) => {
                return refuse_unless_declared(&scratch, &self.node, &why, "", state);
            }
        };
        let job = transfer.job.id.clone();
        let generation = crate::htcondor::job_generation(&scratch);
        // The envelope and the start on their own: a broken pin or
        // an extra start refuses by its own name, before any claim
        // check could turn it into a giveback.
        if let Err(why) = crate::htcondor::validate_transfer_start(&transfer, generation) {
            return refuse_unless_declared(&scratch, &self.node, &why, &job, state);
        }
        let judged = crate::htcondor::wrapper_admission(&cfg, &transfer.job)
            .and_then(|profile| declared(&transfer, profile).map(|want| (profile, want)));
        let (profile, want) = match judged {
            Ok(judged) => judged,
            Err(why) => {
                // The wrapper's classification, said here so the
                // attempt doesn't depend on which process met the
                // drift first: a deleted or grant-edited profile is
                // the claim gone, while a veto or a tier beside a
                // claim this box still proves keeps its ordinary
                // refusal below.
                if let Some(out) = manifest_refusal(
                    &scratch,
                    &self.node,
                    &risk,
                    stream,
                    &job,
                    state,
                    crate::htcondor::manifest_mismatch(&cfg, &transfer, &*self.manifests),
                ) {
                    return out;
                }
                return refuse_unless_declared(&scratch, &self.node, &why, &job, state);
            }
        };
        // A scratch already in flight answers duplicate before
        // any refusal that writes files: a correction can close
        // its digest while it runs, and the gate mustn't write a
        // could-not-run result into a live attempt's scratch. The
        // declaration lock re-checks this, since two arrivals can
        // pass here together.
        if state.lock().unwrap().contains_key(&scratch) {
            return (
                97,
                String::new(),
                "launcher-duplicate: this scratch already has an attempt in flight".into(),
                job,
            );
        }
        // Image readiness on the same terms, and ahead of the risk
        // file and the bundle hash beside custody and reclaim: a
        // digest this store hasn't got shouldn't spend a bundle
        // hash, let alone displace background work, on its way to
        // the refusal the wrapper's preflight would have given it.
        // An unpinned refusal still spends the Condor start, while
        // the shared helper below gives a pinned claim the box
        // can't prove back typed. What the gate saves either way is
        // everything the host would have done first.
        if let Some(out) = self.readiness_answer(
            &cfg,
            &transfer,
            profile,
            &LaunchArrival {
                scratch: &scratch,
                risk: &risk,
                stream,
                state,
            },
        ) {
            return out;
        }
        let timeout_secs = transfer.job.spec.timeout_secs;
        if risk.exists() {
            // Never cleared for a new attempt at the same scratch:
            // the file is unproven custody, and this scratch keeps
            // its envelope in `state` beside the refusal.
            let why = "container-custody-unproven: spawn risk from an earlier attempt still stands, so nothing runs here".to_string();
            return refuse_unless_declared(&scratch, &self.node, &why, &job, state);
        }
        // The input, verified before anything is displaced. A missing
        // or hash-mismatched bundle used to surface in wrapper setup,
        // after background work had already been reclaimed for it.
        if transfer.job.spec.input.kind == "git-bundle" {
            let got = crate::htcondor::read_cap(&scratch.join("farmd-input.bundle"), BLOB_CAP)
                .filter(|b| b.len() as u64 <= BLOB_CAP)
                .map(|b| sha256_hex(&b));
            if got.as_ref() != transfer.job.spec.input.blob_sha256.as_ref() {
                let why =
                    "bundle-hash-mismatch: the transferred input isn't the bundle the record names"
                        .to_string();
                return refuse_unless_declared(&scratch, &self.node, &why, &job, state);
            }
        }
        // The pinned claim, after the bundle and before the wait:
        // background work shouldn't be reclaimed, and no declaration
        // or cgroup should stand, for a job this box already knows
        // it can't prove. This isn't the authority -- the config and
        // the image store have the whole admission wait to change in,
        // so the wrapper re-derives the claim from its own load just
        // before the plan -- but the resolver is the manifest
        // thread's, so both processes judge the promise the
        // publisher made rather than a second spelling of it. The
        // producer's runtime calls carry the executor's own bounds,
        // and an unpinned job resolves nothing.
        if let Some(out) = manifest_refusal(
            &scratch,
            &self.node,
            &risk,
            stream,
            &job,
            state,
            crate::htcondor::manifest_mismatch(&cfg, &transfer, &*self.manifests),
        ) {
            return out;
        }
        // Primary work waits out backfill vacate and soak reclaim,
        // bounded. An unpinned Condor refusal still spends a start
        // today; the typed giveback covers only a pinned claim the
        // box can't prove, which no submit path writes yet, and
        // governed execution stays refused until the live
        // two-backfill proof lands.
        let wait_until = Instant::now() + Duration::from_secs(210);
        loop {
            // A candidate vacated during validation or a wait pass
            // marks no victims and spawns nothing.
            if client_gone(stream) {
                let why = "launcher-vacated: the wrapper client is gone".to_string();
                return refuse_unless_declared(&scratch, &self.node, &why, &job, state);
            }
            if state.lock().unwrap().contains_key(&scratch) {
                return (
                    97,
                    String::new(),
                    "launcher-duplicate: this scratch already has an attempt in flight".into(),
                    job,
                );
            }
            // A veto created during the wait counts too.
            if cfg.veto_file.as_ref().is_some_and(|v| v.exists()) {
                let why = "vetoed: the local veto file exists".to_string();
                return refuse_unless_declared(&scratch, &self.node, &why, &job, state);
            }
            // Readiness again, from the latest file, before this
            // pass can mark victims or declare: the wait can run
            // past a verdict's window, and a correction from
            // another job's preflight can close the digest while
            // this candidate queues. A correction landing after a
            // pass already marked victims can't unmark them, but
            // it still stops the declaration they were marked for.
            if let Some(out) = self.readiness_answer(
                &cfg,
                &transfer,
                profile,
                &LaunchArrival {
                    scratch: &scratch,
                    risk: &risk,
                    stream,
                    state,
                },
            ) {
                return out;
            }
            // The runtime's live bounds where there is one, since
            // `declare` re-judges against those and a fact caught
            // mid-ramp would let reclaim evict for a band that moved.
            let bounds = match self
                .governor
                .as_ref()
                .map(|g| Ok(g.bounds(cfg.slots, cfg.disk_bytes)))
                .unwrap_or_else(|| launcher_bounds(&cfg, crate::now_ms()))
            {
                Ok(b) => b,
                Err(why) => {
                    return refuse_unless_declared(&scratch, &self.node, &why, &job, state);
                }
            };
            let refusal = {
                let mut running = state.lock().unwrap();
                if running.contains_key(&scratch) {
                    return (
                        97,
                        String::new(),
                        "launcher-duplicate: this scratch already has an attempt in flight".into(),
                        job,
                    );
                }
                let mut used = governor::DeclaredWork::default();
                for j in running.values() {
                    used.add_bounded(
                        &bounds,
                        if j.background { "soak" } else { &j.class },
                        j.millicores,
                        j.memory,
                        j.disk,
                    );
                }
                let exclusive_block = (want.exclusive && !running.is_empty())
                    || running.values().any(|j| j.exclusive);
                let fit = if exclusive_block {
                    Some("exclusive")
                } else {
                    governor::admission_refusal(
                        &bounds,
                        &used,
                        if want.background { "soak" } else { &want.class },
                        want.millicores,
                        want.memory,
                        want.disk,
                    )
                };
                match fit {
                    None => {
                        running.insert(scratch.clone(), want.clone());
                        snapshot(&cfg, &running);
                        None
                    }
                    Some(why) => {
                        // No grant file: `soak_blocks` is the policy,
                        // since it already proves this validated
                        // foreground job fits once background work
                        // leaves. The victims are selected before the
                        // reserve check, because the trial evicts only
                        // the prefix admission needs and the survivor
                        // still counts in `declare`'s raw sum.
                        let policy = !exclusive_block
                            && governor::soak_blocks(
                                &bounds,
                                &used,
                                if want.background { "soak" } else { &want.class },
                                want.millicores,
                                want.memory,
                                want.disk,
                                want.exclusive,
                            );
                        let selected = if policy {
                            select_victims(&running, &bounds, used, &want, |raw_kept| {
                                self.governor.as_ref().is_none_or(|g| {
                                    g.declare_blocker(
                                        &(job.clone(), generation),
                                        want.memory,
                                        raw_kept,
                                    )
                                    .is_none()
                                })
                            })
                        } else {
                            None
                        };
                        let blocks = selected.is_some();
                        let selected = selected.unwrap_or_default();
                        if blocks {
                            for j in selected {
                                j.reclaim.store(true, std::sync::atomic::Ordering::SeqCst);
                            }
                        }
                        Some((format!("launcher-quota: {why} (declared primary {}m/{}B soak {}B disk {}B, this {} {}m/{}B/{}B)",
                            used.primary_cpu,used.primary_memory,used.soak_memory,used.disk,want.class,want.millicores,want.memory,want.disk),
                            blocks || (!want.background && want.class!="backfill" && running.values().any(|j| !j.background && j.class=="backfill"))))
                    }
                }
            };
            let Some((why, wait)) = refusal else { break };
            if !wait || Instant::now() >= wait_until || client_gone(stream) {
                return refuse_unless_declared(&scratch, &self.node, &why, &job, state);
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        // The job's own bound plus its setup, never a launcher-wide
        // constant: a fixed ten minutes would kill honest long work
        // and let a wedged short job hold a slot just as long.
        let bound = Duration::from_secs(
            timeout_secs
                .saturating_add(cfg.setup_timeout_secs.saturating_mul(2))
                .saturating_add(120)
                .clamp(60, 7 * 86400),
        );
        if let Some(g) = &self.governor {
            if let Err(why) = g.declare(
                (job.clone(), generation),
                if want.background { "soak" } else { &want.class },
                want.memory,
                want.millicores,
                want.disk,
                cfg.slots,
                cfg.disk_bytes,
            ) {
                let rc = crate::htcondor::refuse_scratch(&scratch, &self.node, &why);
                {
                    let mut s = state.lock().unwrap();
                    s.remove(&scratch);
                    snapshot(&cfg, &s);
                }
                return (rc, String::new(), why, job);
            }
        }
        let job_cg = match &self.governor {
            Some(g) => match g.create_job(
                &job,
                generation,
                &crate::Resources {
                    cpus: want.millicores.div_ceil(1000),
                    cpu_millicores: Some(want.millicores),
                    memory_bytes: want.memory,
                    disk_bytes: want.disk,
                    exclusive: want.exclusive,
                },
                None,
                want.background,
                &want.class,
            ) {
                Ok(c) => Some(c),
                Err(why) => {
                    let rc = crate::htcondor::refuse_scratch(&scratch, &self.node, &why);
                    g.release_declared(&(job.clone(), generation));
                    {
                        let mut s = state.lock().unwrap();
                        s.remove(&scratch);
                        snapshot(&cfg, &s);
                    }
                    return (rc, String::new(), why, job);
                }
            },
            None => None,
        };
        let out = run_wrapper(
            &self.program,
            &self.config,
            &self.node,
            &scratch,
            bound,
            stream,
            &risk,
            &want,
            job_cg.as_ref(),
        );
        if !out.3 {
            // Before the envelope comes back, so the next admission
            // and the next cron both see a digest this job's own
            // preflight just proved cold. Custody held means the
            // result may describe a container nobody proved gone,
            // and readiness doesn't learn from that.
            correct_readiness_from_result(
                &cfg,
                &self.readiness,
                &transfer,
                profile,
                &scratch,
                generation,
            );
            if let Some(cg) = &job_cg {
                let (gone, _) = cg.kill();
                if !gone {
                    if std::fs::write(&risk, b"cgroup-custody-unproven\n").is_err() {
                        eprintln!("farmd launcher: durable risk write failed for {job}");
                    }
                    return unemptied_cgroup(&scratch, &self.node, out, job);
                }
            }
            if let Some(g) = &self.governor {
                g.release_declared(&(job.clone(), generation));
            }
            let _ = std::fs::remove_file(&risk);
            {
                let mut s = state.lock().unwrap();
                s.remove(&scratch);
                snapshot(&cfg, &s);
            }
        }
        (out.0, out.1, out.2, job)
    }
}

/// Whether custody stays unproven. Only state the wrapper or the
/// launcher owns answers: a retained container record, or spawn
/// risk the wrapper didn't clear. The wrapper writes risk before
/// spawn (failing closed where it can't) and clears it only on
/// proven removal, so result text -- which a submitter can shape
/// through an output name, and which a failed write can erase --
/// never decides either direction.
fn custody_held(scratch: &Path, risk: &Path) -> bool {
    scratch.join("farmd-attempt/container.json").exists() || risk.exists()
}

/// A job cgroup that won't empty, found only after the wrapper
/// answered and custody it could see already looked proven. The
/// envelope stays in `state` and the risk file stands, as before;
/// what changes is the result, since a giveback or a reclaim
/// written before the kill would otherwise keep its attempt beside
/// a populated cgroup, with the custody sentence only in this
/// tuple where no coordinator reads it.
fn unemptied_cgroup(
    scratch: &Path,
    node: &str,
    out: (i32, String, String, bool),
    job: String,
) -> (i32, String, String, String) {
    let why = "container-custody-unproven: cgroup still populated";
    let rc = crate::htcondor::custody_refusal(scratch, node, why).unwrap_or(out.0);
    (rc, out.1, why.into(), job)
}

#[allow(clippy::too_many_arguments)]
fn run_wrapper(
    program: &Path,
    config: &Path,
    node: &str,
    scratch: &Path,
    bound: Duration,
    stream: &std::os::unix::net::UnixStream,
    risk: &Path,
    want: &Declared,
    job_cg: Option<&governor::JobCgroup>,
) -> (i32, String, String, bool) {
    use std::os::unix::process::CommandExt;
    let mut cmd = std::process::Command::new(program);
    cmd.args(["htcondor", "wrapper", "--config"])
        .arg(config)
        .args(["--node", node])
        .current_dir(scratch)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .process_group(0)
        .env("FARMD_SPAWN_RISK", risk);
    // A restarted launcher must not admit a full envelope beside
    // containers it no longer knows about, so the wrapper dies with
    // its parent and stops its recorded container on the way.
    unsafe {
        let soak = want.background;
        cmd.pre_exec(move || {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            if soak && libc::setpriority(libc::PRIO_PROCESS, 0, 19) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    // The wrapper's own environment, not the startd's: container
    // storage variables from a proof shell once pointed sibling
    // containers at a tree that wasn't theirs.
    for (k, _) in std::env::vars_os() {
        if k.to_string_lossy().starts_with("CONTAINERS_") {
            cmd.env_remove(&k);
        }
    }
    if let Some(cg) = job_cg {
        cmd.env("FARMD_JOB_LEAF", &cg.leaf);
    }
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            let why = format!("launcher-spawn: {e}");
            return (
                crate::htcondor::refuse_scratch(scratch, node, &why),
                String::new(),
                why,
                false,
            );
        }
    };
    // Drained as it runs: a chatty wrapper would otherwise block
    // on a full pipe until its deadline.
    let drain = |p: Option<std::process::ChildStdout>| {
        std::thread::spawn(move || {
            let mut b = Vec::new();
            if let Some(mut p) = p {
                let _ = p.by_ref().take(64 << 10).read_to_end(&mut b);
                let _ = std::io::copy(&mut p, &mut std::io::sink());
            }
            b
        })
    };
    let out_t = drain(child.stdout.take());
    let err_t = {
        let p = child.stderr.take();
        std::thread::spawn(move || {
            let mut b = Vec::new();
            if let Some(mut p) = p {
                let _ = p.by_ref().take(64 << 10).read_to_end(&mut b);
                let _ = std::io::copy(&mut p, &mut std::io::sink());
            }
            b
        })
    };
    let deadline = Instant::now() + bound;
    let mut evicted = false;
    let mut reclaimed = false;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let err = String::from_utf8_lossy(&err_t.join().unwrap_or_default()).into_owned();
                // Unproven custody keeps its envelope, as on the
                // reference worker, and its text reaches the log.
                let result =
                    std::fs::read_to_string(scratch.join("farmd-result.json")).unwrap_or_default();
                // The plan writes container.json before spawn and
                // discards it only on proven removal, so a retained
                // record is custody unproven whatever the result says
                // or failed to say.
                let hold = custody_held(scratch, risk);
                let reason = serde_json::from_str::<Value>(&result)
                    .ok()
                    .and_then(|v| v["reason"].as_str().map(String::from))
                    .unwrap_or_default();
                // A normal exit isn't proof of custody either: a
                // record an earlier crash retained at this scratch
                // stands beside a giveback that says nothing about
                // it, so the state above decides and the attempt
                // goes back to ordinary.
                let custody = hold
                    .then(|| {
                        crate::htcondor::custody_refusal(
                            scratch,
                            node,
                            "container-custody-unproven: envelope held",
                        )
                    })
                    .flatten();
                return (
                    custody.unwrap_or_else(|| status.code().unwrap_or(97)),
                    String::from_utf8_lossy(&out_t.join().unwrap_or_default()).into_owned(),
                    if custody.is_some() {
                        format!("{err} container-custody-unproven: envelope held; {reason}")
                    } else {
                        format!("{err} {reason}")
                    },
                    hold,
                );
            }
            Ok(None)
                if Instant::now() >= deadline || {
                    reclaimed = want.reclaim.load(std::sync::atomic::Ordering::SeqCst);
                    evicted = client_gone(stream);
                    reclaimed || evicted
                } =>
            {
                // The wrapper's own group, by the pid we spawned. It
                // stops its recorded container on a signal, so TERM
                // first and KILL only what's still there.
                let pid = child.id() as i32;
                unsafe { libc::kill(-pid, libc::SIGTERM) };
                // The wrapper's custody budget, not a round number:
                // cidfile wait, stop, kill, and a 60s removal on a
                // loaded box, with margin. Killing inside it leaves
                // nobody to run the remaining steps.
                let grace = Instant::now() + Duration::from_secs(180);
                while Instant::now() < grace && child.try_wait().ok().flatten().is_none() {
                    std::thread::sleep(Duration::from_millis(100));
                }
                let killed = child.try_wait().ok().flatten().is_none();
                if killed {
                    unsafe { libc::kill(-pid, libc::SIGKILL) };
                }
                let _ = child.wait();
                let why = if reclaimed && !evicted {
                    "background-reclaim: higher work needs this box; the wrapper stopped its container first".to_string()
                } else if evicted {
                    // Eviction or cancel: the starter signalled the
                    // client, and stopping the wrapper group is what
                    // actually reclaims the container. The scratch
                    // keeps a could_not_run record rather than a
                    // result nobody earned.
                    "launcher-evicted: the wrapper client went away, so the attempt stopped"
                        .to_string()
                } else {
                    format!("launcher-timeout: wrapper past {}s", bound.as_secs())
                };
                // Preserve the wrapper's own result where it wrote
                // one; only a wrapper that never answered gets the
                // generic record. A killed or unproven attempt
                // holds its envelope, and an attempt-free result it
                // wrote before the stop doesn't keep the attempt
                // beside that envelope: exit 75 completes the
                // cluster where no retries remain, so a preserved
                // giveback would reach the coordinator exactly as a
                // normal one would.
                let result =
                    std::fs::read_to_string(scratch.join("farmd-result.json")).unwrap_or_default();
                let hold = custody_held(scratch, risk);
                let judged = if hold {
                    format!("{why}; container-custody-unproven: envelope held")
                } else {
                    why
                };
                let why = format!(
                    "{judged} {}",
                    serde_json::from_str::<Value>(&result)
                        .ok()
                        .and_then(|v| v["reason"].as_str().map(String::from))
                        .unwrap_or_default()
                );
                let rc = if reclaimed && !evicted {
                    // The reclaim already rewrites the whole result,
                    // custody sentence included, so its proved path
                    // doesn't move.
                    crate::htcondor::refuse_scratch(scratch, node, &why);
                    0 // terminal until an attempt epoch exists
                } else if let Some(rc) = hold
                    .then(|| crate::htcondor::custody_refusal(scratch, node, &judged))
                    .flatten()
                {
                    rc
                } else if result.trim().is_empty() {
                    crate::htcondor::refuse_scratch(scratch, node, &why)
                } else {
                    75
                };
                return (rc, String::new(), why, hold);
            }
            Ok(None) => {
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(e) => {
                // The launcher couldn't judge its own child, so it
                // holds the envelope; a giveback already in the
                // scratch doesn't leave as one on that say-so.
                let why = format!("container-custody-unproven: envelope held; launcher: {e}");
                let rc = crate::htcondor::custody_refusal(scratch, node, &why).unwrap_or(97);
                return (rc, String::new(), why, true);
            }
        }
    }
}

static LAUNCH_FD: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(-1);
static VACATED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
extern "C" fn on_vacate(_: i32) {
    let fd = LAUNCH_FD.load(std::sync::atomic::Ordering::SeqCst);
    VACATED.store(true, std::sync::atomic::Ordering::SeqCst);
    if fd >= 0 {
        unsafe { libc::shutdown(fd, libc::SHUT_WR) };
    }
}

/// The wrapper client inside the startd container: one scratch
/// directory out, one bounded answer back.
pub fn launch(socket: &Path) -> Result<i32, String> {
    use std::os::unix::io::AsRawFd;
    let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
    unsafe {
        libc::signal(libc::SIGTERM, on_vacate as *const () as usize);
        libc::signal(libc::SIGINT, on_vacate as *const () as usize);
    }
    let mut stream = std::os::unix::net::UnixStream::connect(socket)
        .map_err(|e| format!("launcher {}: {e}", socket.display()))?;
    stream
        .write_all(format!("{}\n", json!({"cwd": cwd})).as_bytes())
        .map_err(|e| e.to_string())?;
    // Eviction can't outrun the result. The starter transfers
    // outputs the moment this client exits, while the launcher
    // still needs seconds to stop the container, so dying on the
    // signal left every reclaimed job held on a missing result.
    // Closing the write side is the same notice the launcher polls
    // for, and waiting for its answer puts the aborted result in
    // the scratch before anything transfers.
    LAUNCH_FD.store(stream.as_raw_fd(), std::sync::atomic::Ordering::SeqCst);
    if VACATED.load(std::sync::atomic::Ordering::SeqCst) {
        on_vacate(0);
    }
    // Bounded once vacated, unbounded before it: an attempt may
    // honestly run for hours, while custody after eviction has the
    // launcher's own 180s grace, and a wedged launcher shouldn't
    // hang the starter past it.
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let mut bytes = Vec::new();
    let mut vacated_at: Option<Instant> = None;
    loop {
        if VACATED.load(std::sync::atomic::Ordering::SeqCst) {
            let at = *vacated_at.get_or_insert_with(Instant::now);
            if at.elapsed() > Duration::from_secs(240) {
                return Err(
                    "launcher didn't answer within 240s of eviction; exiting anyway".into(),
                );
            }
        }
        let mut chunk = [0u8; 8192];
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                bytes.extend_from_slice(&chunk[..n]);
                if bytes.len() > (256 << 10) {
                    break;
                }
            }
            Err(e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::TimedOut
                    || e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e.to_string()),
        }
    }
    let v: Value = serde_json::from_slice(&bytes).map_err(|e| format!("launcher answer: {e}"))?;
    print!("{}", v["out"].as_str().unwrap_or_default());
    eprint!("{}", v["err"].as_str().unwrap_or_default());
    Ok(v["rc"].as_i64().unwrap_or(97) as i32)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("farmd-pool-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// A fake Podman for launcher tests: every digest warm unless a
    /// `cold-<digest>` file sits beside it, and an inspect waits
    /// while a `hold-<digest>` file does, announcing itself as
    /// `probed-<digest>` first. The markers let a test hold the
    /// first sweep open and close a store without a clock.
    fn fake_podman(d: &Path) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let fake = d.join("podman");
        std::fs::write(
            &fake,
            format!(
                "#!/bin/sh\n\
                 case \"$1\" in\n\
                 info) printf '%s' '{{\"version\":{{\"Version\":\"0-fake\"}},\"host\":{{\"arch\":\"amd64\",\"cgroupVersion\":\"v2\",\"cgroupControllers\":[],\"security\":{{\"rootless\":true}}}},\"store\":{{\"graphRoot\":\"/fake\",\"graphDriverName\":\"overlay\"}}}}' ;;\n\
                 image) digest=${{3##*@sha256:}}; : > {d}/probed-$digest; \
                 while [ -e {d}/hold-$digest ]; do sleep 0.05; done; \
                 if [ -e {d}/cold-$digest ]; then echo 'no such image' >&2; exit 1; fi; \
                 printf '[{{\"Architecture\":\"amd64\",\"Os\":\"linux\",\"Digest\":\"sha256:%s\",\"Config\":{{}},\"Size\":123}}]' \"$digest\" ;;\n\
                 esac\n",
                d = d.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        fake
    }

    fn worker_json(_dir: &Path, name: &str, tier: &str, veto: bool) -> Value {
        json!({"state_dir": format!("/srv/pool/{name}/farmd-state"), "slots": 4, "cpus": 8,
            "memory_bytes": 17179869184u64, "disk_bytes": 20000000000u64,
            "labels": ["linux"], "data_tier": tier,
            "veto_file": veto.then(|| format!("/srv/pool/{name}/farmd-state/capacity/veto")),
            "profiles": {"check": {"argv": ["/guest"], "classes": ["ci", "backfill"],
                "executor": {"kind": "podman",
                    "image": format!("localhost/x@sha256:{}", "a".repeat(64))}}}})
    }

    fn pool(dir: &Path) -> (PathBuf, Value) {
        for (name, tier) in [("ep1", "internal"), ("ep2", "approved-only")] {
            std::fs::write(
                dir.join(format!("{name}.json")),
                worker_json(dir, name, tier, name == "ep1").to_string(),
            )
            .unwrap();
        }
        let v = json!({"domain": "pool.invalid", "operator_user": "operator",
            "submitter": "me",
            "condor_image": format!("docker.io/htcondor/htc@sha256:{}", "b".repeat(64)),
            "farmd_binary": "/usr/local/bin/farmd", "state_root": "/srv/pool",
            "server": {"name": "server1", "address": "2001:db8::2", "port": 19618},
            "nodes": [
                {"name": "ep1", "address": "2001:db8::1", "port": 19620,
                 "worker_config": "ep1.json"},
                {"name": "ep2", "address": "2001:db8::3", "port": 19622,
                 "worker_config": "ep2.json", "backfill": false}],
            "ephemeral_ports": {"low": 32768, "high": 60999},
            "token_lifetime_secs": 86400, "upload_quota_bytes": 1048576,
            "upload_quota_files": 8});
        let p = dir.join("pool.json");
        std::fs::write(&p, v.to_string()).unwrap();
        (p, v)
    }

    #[test]
    fn one_inventory_generates_the_whole_pool() {
        let d = dir("templates");
        let (p, _) = pool(&d);
        let t = pool_templates(&p).unwrap();
        for want in [
            // Identity plus name, no MyType, and the family and
            // server-scoped undefined clause the collector needs for its own ads.
            "COLLECTOR_REQUIREMENTS = (TARGET.AuthenticatedIdentity is undefined && regexp(\"^(farmd-pool@.*|server1[.]pool[.]invalid(@.*)?)$\", TARGET.Name)) || (TARGET.AuthenticatedIdentity == \"condor@family\")",
            "regexp(\"^(slot[0-9]+(_[0-9]+)?@)?ep1[.]pool[.]invalid(@.*)?$\", TARGET.Name)",
            "IGNORE_INVALIDATE = True",
            "ALLOW_ADVERTISE_STARTD = ep1@pool.invalid ep1-bg@pool.invalid ep2@pool.invalid ep2-bg@pool.invalid\n",
            "ALLOW_WRITE = operator@pool.invalid\n",
            "DENY_READ = ep1@pool.invalid ep1-bg@pool.invalid ep2@pool.invalid ep2-bg@pool.invalid\n",
            "mint ep2@pool.invalid /srv/pool/ep2/tokens.d/tok ADVERTISE_STARTD ADVERTISE_MASTER",
            "\"inventory\": [\n    \"ep1\",\n    \"ep2\"\n  ]",
            // Absolute disk and a backfill shadow on ep1 alone.
            "SLOT_TYPE_1 = cpus=8, memory=16384, disk=19531250",
            "SLOT_TYPE_2_BACKFILL = True",
            "SLOT_TYPE_2_PREEMPT = size(ResourceConflict?:\"\") > 0",
            "SHARED_PORT_PORT = 19620",
            "CCB_ADDRESS = [2001:db8::2]:19618",
            "PRIVATE_NETWORK_NAME = ep1-private",
            "STARTD_CRON_AUTOPUBLISH = If_Changed",
            "STARTD_ATTRS = FarmNode FarmDataTier FarmProfiles FarmLabels FarmGoverned FarmPlacement FarmCachedOciDigests FarmManifests FarmManifestsObserved FarmManifestsConfigDigest FarmManifestsProfiles FarmManifestsLabels FarmManifestsDataTier FarmManifestsGoverned\n",
            "WANT_VACATE = True",
            "NumDynamicSlots < FarmSlots",
            ">= -30",
            "STARTER_DISABLE_USER_SUPPLIED_TRANSFER_PLUGINS = True",
            "CGROUP_MEMORY_LIMIT_POLICY = none",
            "--pull=never",
            // Isolation: specific read-only mounts, the executor pin
            // at the root no container sees, bounds, networkless mint.
            "-v /srv/pool/ep1/shared:/srv/pool/ep1/shared:ro,z",
            "-v /srv/pool/ep1/farmd-state/capacity:/srv/pool/ep1/farmd-state/capacity:ro,z",
            "-v /srv/pool/ep1/launcher:/srv/pool/ep1/launcher:ro,z",
            "CONTAINERS_CONF_OVERRIDE=/srv/pool/containers.conf",
            "# ===== /srv/pool/containers.conf",
            "--cap-drop=ALL",
            "--read-only --tmpfs /tmp:rw,size=256m",
            "--pids-limit=4096 --memory=8g",
            "--pids-limit=4096 --memory=4g",
            "--network=none --no-hosts",
            "-v /srv/pool/usr:/srv/pool/usr:z -v /srv/pool/server1/farmd-state:/srv/pool/server1/farmd-state:z",
            "env_host=false",
            "printed, not installed",
            "pool-check",
        ] {
            assert!(t.contains(want), "missing {want}:\n{t}");
        }
        assert!(!t.contains("MyType"), "a clause keyed on MyType:\n{t}");
        // No container mounts the whole root or a sibling tree.
        assert!(!t.contains("-v /srv/pool:/srv/pool"), "{t}");
        assert!(
            !t.contains("ep1:/srv/pool/ep1:Z -v /usr/local/bin/farmd"),
            "{t}"
        );
        assert!(
            !t.contains("ALLOW_DAEMON"),
            "daemon traffic is family:\n{t}"
        );
        assert_eq!(t.matches("SLOT_TYPE_2_BACKFILL").count(), 1, "{t}");
        // START, per tier: the approved-only box takes only approved
        // content, and both need a fresh, unvetoed capacity ad.
        assert!(t.contains(
            "member(TARGET.FarmClassification, {\"internal-only\", \"external-approved\"})"
        ));
        assert!(t.contains("TARGET.FarmClassification =?= \"external-approved\""));
        assert!(t.contains("(time() - FarmCapacityObserved) <= 120"));
        assert!(t.contains("FarmVetoed =?= False"));
        assert!(t.contains("TARGET.FarmClass =?= \"backfill\""));
        // No secret value, and no command that starts anything.
        assert!(!t.contains("systemctl"), "{t}");
        assert_eq!(
            t.matches("SLOT_TYPE_1_START =").count(),
            2,
            "duplicate START keys: {t}"
        );
        // Forwarding: workers dial it, the server binds its own.
        let mut v = pool(&d).1;
        v["forwarding_host"] = json!("2001:db8::99");
        std::fs::write(&p, v.to_string()).unwrap();
        let t = pool_templates(&p).unwrap();
        assert!(t.contains("TCP_FORWARDING_HOST = 2001:db8::99"));
        assert!(t.contains("CCB_ADDRESS = [2001:db8::99]:19618"), "{t}");
        assert!(t.contains("CONDOR_HOST = 2001:db8::99"));
        assert!(t.contains("NETWORK_INTERFACE = 2001:db8::2"));
    }

    #[test]
    fn high8_pool_templates_pin_aes_explicit_denies_and_scoped_collector_requirements() {
        let d = dir("high8");
        let (p, _) = pool(&d);
        let t = pool_templates(&p).unwrap();
        assert!(
            t.contains("SEC_DEFAULT_CRYPTO_METHODS = AES\n"),
            "must pin AES crypto:\n{t}"
        );
        for deny in [
            "DENY_ADMINISTRATOR = *\n",
            "DENY_CONFIG = *\n",
            "DENY_OWNER = *\n",
            "DENY_READ = ep1@pool.invalid ep1-bg@pool.invalid ep2@pool.invalid ep2-bg@pool.invalid\n",
            "DENY_NEGOTIATOR = ep1@pool.invalid ep1-bg@pool.invalid ep2@pool.invalid ep2-bg@pool.invalid\n",
        ] {
            assert!(t.contains(deny), "missing explicit deny {deny:?}:\n{t}");
        }
        assert!(
            !t.contains("DENY_DAEMON =") && !t.contains("DENY_WRITE ="),
            "DENY_DAEMON/DENY_WRITE inherit into ADVERTISE_STARTD in HTCondor 26:\n{t}"
        );
        assert!(t.contains("condor_submit_dag"), "missing DAGMan shim:\n{t}");
        assert!(
            t.contains("condor@parent condor@family"),
            "missing DAGMan parent/family client auth:\n{t}"
        );
        assert!(
            !t.contains("COLLECTOR_REQUIREMENTS = (TARGET.AuthenticatedIdentity is undefined) ||"),
            "unscoped AuthenticatedIdentity is undefined must not be allowed:\n{t}"
        );
    }

    #[test]
    fn every_daemon_unit_is_pinned_and_the_background_sees_no_sister() {
        let d = dir("units");
        let (p, _) = pool(&d);
        let Checked { cfg, workers, .. } = check(&p).unwrap();
        let units = [
            podman_unit(&cfg, &cfg.server.name, "server", None),
            podman_unit(
                &cfg,
                "ep1",
                "execute node",
                Some((&cfg.nodes[0], &workers[0])),
            ),
            podman_unit(
                &cfg,
                "ep1-bg",
                "background startd",
                Some((&cfg.nodes[0], &workers[0])),
            ),
        ];
        for u in &units {
            // Start and stop both carry the pin; counting calls is
            // what a document-wide contains check couldn't do.
            assert_eq!(
                u.matches("CONTAINERS_CONF_OVERRIDE=/srv/pool/containers.conf")
                    .count(),
                2,
                "{u}"
            );
            for name in [
                "CONTAINER_HOST",
                "CONTAINER_CONNECTION",
                "CONTAINERS_CONF",
                "PODMAN_CONNECTIONS_CONF",
            ] {
                assert_eq!(u.matches(&format!("-u {name}")).count(), 2, "{u}");
            }
            assert_eq!(u.matches("/usr/bin/podman ").count(), 2, "{u}");
            assert!(
                (u.contains("--memory=8g --memory-swap=8g")
                    || u.contains("--memory=4g --memory-swap=4g"))
                    && u.contains("--cap-drop=ALL"),
                "{u}"
            );
        }
        let bg = &units[2];
        for want in [
            "/ep1/shared:/srv/pool/ep1/shared:ro,z",
            "capacity:/srv/pool/ep1/farmd-state/capacity:ro,z",
            "/ep1/launcher:/srv/pool/ep1/launcher:ro,z",
        ] {
            assert!(bg.contains(want), "{bg}");
        }
        assert!(!bg.contains("-v /srv/pool/ep1:/srv/pool/ep1"), "{bg}");
        assert_eq!(units[1].matches(":ro,z").count(), 3, "{}", units[1]);
        assert!(token_script(&cfg).contains("CONTAINERS_CONF_OVERRIDE=/srv/pool/containers.conf"));
        let shims: Vec<String> = [
            "condor_submit",
            "condor_q",
            "condor_rm",
            "condor_status",
            "condor_history",
        ]
        .iter()
        .map(|t| shim(&cfg, t))
        .collect();
        assert!(shims.iter().all(|s| s
            .matches("CONTAINERS_CONF_OVERRIDE=/srv/pool/containers.conf")
            .count()
            == 1
            && !s.contains("-v /srv/pool:/srv/pool")));
        assert!(token_script(&cfg).contains("--network=none"));
        assert!(units[0].contains("mkdir -p -m 700 /srv/pool/server1/farmd-state"));
        assert!(shims.iter().all(|s| s
            .contains("mkdir -p -m 700 /srv/pool/usr /srv/pool/server1/farmd-state && chmod 700")));
        let (p2, mut v) = pool(&d);
        v["ignore_invalidate"] = json!(false);
        std::fs::write(&p2, v.to_string()).unwrap();
        assert!(pool_templates(&p2)
            .unwrap()
            .contains("IGNORE_INVALIDATE is OFF"));
    }

    #[test]
    fn a_pool_that_would_not_advertise_gets_no_template() {
        let d = dir("refusals");
        let (p, base) = pool(&d);
        let try_pool = |v: &Value| {
            std::fs::write(&p, v.to_string()).unwrap();
            pool_templates(&p).unwrap_err()
        };
        let mut v = base.clone();
        v["nodes"][0]["port"] = json!(40000);
        assert!(try_pool(&v).contains("ephemeral range"), "{}", try_pool(&v));
        let mut v = base.clone();
        v["nodes"][1]["port"] = json!(19620);
        assert!(try_pool(&v).contains("used once"));
        let mut v = base.clone();
        v["condor_image"] = json!("docker.io/htcondor/htc:latest");
        assert!(try_pool(&v).contains("sha256"));
        let mut v = base.clone();
        v["capacity_staleness_secs"] = json!(30);
        assert!(try_pool(&v).contains("in range"));
        let mut v = base.clone();
        v["nodes"][0]["port"] = json!(65000);
        assert!(try_pool(&v).contains("below the ephemeral"));
        let mut v = base.clone();
        v["forwarding_host"] = json!("192.0.2.99");
        assert!(try_pool(&v).contains("family"));
        let mut v = base.clone();
        v["nodes"][0]["address"] = json!("192.0.2.1");
        assert!(try_pool(&v).contains("one family"));
        // Worker shapes refuse by the name the ads would use.
        for (mutate, want) in [
            (
                |w: &mut Value| {
                    w.as_object_mut().unwrap().remove("data_tier");
                },
                "data-tier-undeclared",
            ),
            (
                |w: &mut Value| {
                    w["governor"] = json!({"profile": "devserver", "disk_quota": "ext4-image"});
                },
                "governor-scheduler-unproven",
            ),
            (
                |w: &mut Value| {
                    w["profiles"]["check"]["executor"] = json!({"kind": "host"});
                },
                "family secret",
            ),
            (
                |w: &mut Value| {
                    w["disk_bytes"] = json!(0);
                },
                "absolute",
            ),
            (
                |w: &mut Value| {
                    w["veto_file"] = json!("/elsewhere/veto");
                },
                "capacity cron",
            ),
            (
                // #3172 beside the pool: an uncapped profile that
                // loads cleanly on its own still gets no template,
                // by the same name the startd attrs would use.
                |w: &mut Value| {
                    w["slots"] = json!(1);
                    w["allowed_submitters"] = json!(["me"]);
                    w["profiles"]["check"]["executor"]["limits"] = json!("wall-timeout-only");
                },
                "limits-scheduler-unproven",
            ),
            (
                |w: &mut Value| {
                    w["veto_file"] = json!("/srv/pool/ep1/farmd-state/capacity/declared.json");
                },
                "capacity cron",
            ),
            (
                |w: &mut Value| {
                    w["veto_file"] = json!("/srv/pool/ep1/farmd-state/capacity/readiness.json");
                },
                "capacity cron",
            ),
            (
                |w: &mut Value| {
                    w["veto_file"] = json!("/srv/pool/ep1/farmd-state/capacity/manifests.json");
                },
                "capacity cron",
            ),
            (
                |w: &mut Value| {
                    w["state_dir"] = json!("/srv/pool/ep1/shared/state");
                    w["veto_file"] = json!("/srv/pool/ep1/shared/state/capacity/veto");
                },
                "overlap",
            ),
            (
                |w: &mut Value| {
                    w["state_dir"] = json!("/srv/pool/ep1/farmd state");
                },
                "spelling",
            ),
            (
                |w: &mut Value| {
                    w["state_dir"] = json!("/srv/pool/ep1/a:b");
                },
                "spelling",
            ),
            (
                |w: &mut Value| {
                    w["state_dir"] = json!("/srv/pool/ep1/a[1]*?");
                },
                "spelling",
            ),
        ] as [(fn(&mut Value), &str); 13]
        {
            let mut w = worker_json(&d, "ep1", "internal", true);
            mutate(&mut w);
            std::fs::write(d.join("ep1.json"), w.to_string()).unwrap();
            let e = try_pool(&base);
            assert!(e.contains(want), "want {want}: {e}");
        }
    }

    #[test]
    fn the_capacity_ad_closes_admission_before_matching() {
        let d = dir("capacity");
        let mut w = worker_json(&d, "ep1", "internal", false);
        w["veto_file"] = json!(d.join("veto"));
        w["state_dir"] = json!(d.join("state"));
        let p = d.join("worker.json");
        std::fs::write(&p, w.to_string()).unwrap();
        // No launcher has written yet, so nothing promises capacity.
        assert!(capacity_ad(&p).unwrap().contains("FarmVetoed = True"));
        let cfg: WorkerConfig = serde_json::from_str(&w.to_string()).unwrap();
        snapshot(&cfg, &BTreeMap::new());
        let ad = capacity_ad(&p).unwrap();
        assert!(ad.contains("FarmVetoed = False"), "{ad}");
        assert!(ad.contains("FarmEnvelopeCpus = 8"), "{ad}");
        assert!(ad.contains("FarmSlots = 4\n"), "{ad}");
        // No sweep yet, and the ad still says so in full rather than
        // wearing the undefined shape an old cron leaves.
        assert!(
            ad.contains("FarmReadyProfiles = \"\"\n")
                && ad.contains("FarmUnreadyProfiles = \"check:readiness-unavailable\"\n")
                && ad.ends_with("FarmReadyObserved = 0\n-\n"),
            "{ad}"
        );
        std::fs::write(d.join("veto"), "veto\n").unwrap();
        assert!(capacity_ad(&p).unwrap().contains("FarmVetoed = True"));
    }

    #[test]
    fn a_dated_snapshot_vetoes_absent_torn_stale_and_future() {
        let d = dir("dated-snapshot");
        let mut wv = worker_json(&d, "ep1", "internal", false);
        wv["state_dir"] = json!(d.join("state"));
        let w: WorkerConfig = serde_json::from_value(wv).unwrap();
        let path = w.state_dir.join("capacity/declared.json");
        let ad = |w: &WorkerConfig| capacity_ad_from(w, &"c".repeat(64), 1000);
        // Absent, torn, empty, misshapen, extra, mistyped, and undated
        // all read the same way: vetoed, with no time to be fresh by.
        for body in [
            None,
            Some(""),
            Some("{\"cpu\":1,"),
            Some("{\"cpu\":1,\"memory\":2,\"background\":3}"),
            Some("{\"cpu\":1,\"memory\":2,\"background\":3,\"observed_secs\":1000,\"x\":1}"),
            Some("{\"cpu\":-1,\"memory\":2,\"background\":3,\"observed_secs\":1000}"),
            Some("{\"cpu\":1.5,\"memory\":2,\"background\":3,\"observed_secs\":1000}"),
            Some("[1,2,3,1000]"),
        ] {
            let _ = std::fs::remove_file(&path);
            if let Some(body) = body {
                std::fs::create_dir_all(w.state_dir.join("capacity")).unwrap();
                std::fs::write(&path, body).unwrap();
            }
            let a = ad(&w);
            assert!(
                a.contains("FarmVetoed = True") && a.contains("FarmCapacityObserved = 0\n"),
                "{body:?}: {a}"
            );
        }
        // Distinct numbers, so a transposition can't pass, and the ad
        // carries the snapshot's time rather than the cron's 1000.
        let write = |t: u64| {
            std::fs::write(
                &path,
                json!({"cpu": 111, "memory": 222, "background": 333, "disk": 444, "slots": 5, "background_slots": 6, "observed_secs": t})
                    .to_string(),
            )
            .unwrap()
        };
        for (t, vetoed) in [
            (1000, false),
            (910, false),
            (909, true),
            (100, true),
            (1030, false),
            (1031, true),
        ] {
            write(t);
            let a = ad(&w);
            assert_eq!(a.contains("FarmVetoed = True"), vetoed, "t={t}: {a}");
            assert!(
                a.contains(&format!("FarmCapacityObserved = {t}\n")),
                "t={t}: {a}"
            );
            assert!(
                a.contains("FarmDeclaredCpuMillicores = 111")
                    && a.contains("FarmDeclaredMemoryBytes = 222")
                    && a.contains("FarmDeclaredBackgroundBytes = 333")
                    && a.contains("FarmDeclaredDiskBytes = 444")
                    && a.contains("FarmDeclaredSlots = 5")
                    && a.contains("FarmDeclaredBackgroundSlots = 6"),
                "t={t}: {a}"
            );
        }
    }

    #[test]
    fn the_snapshot_writer_creates_heals_and_carries_custody() {
        let d = dir("snapshot-writer");
        let mut wv = worker_json(&d, "ep1", "internal", false);
        wv["state_dir"] = json!(d.join("missing/state"));
        let w: WorkerConfig = serde_json::from_value(wv).unwrap();
        // A fresh node hasn't got a state directory, and a risk file
        // seeds the whole envelope, so the first publication has to
        // create one and say the node is bound rather than empty.
        let mut seeded = BTreeMap::new();
        seeded.insert(
            d.join("risk-x"),
            Declared {
                millicores: 8000,
                memory: w.memory_bytes,
                disk: w.disk_bytes,
                ..Declared::default()
            },
        );
        snapshot(&w, &seeded);
        let path = w.state_dir.join("capacity/declared.json");
        let v: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(v["cpu"], 8000, "{v}");
        assert_eq!(v["memory"], w.memory_bytes, "{v}");
        assert!(v["observed_secs"].as_u64().is_some_and(|t| t > 0), "{v}");
        assert!(
            capacity_ad_from(&w, &"c".repeat(64), v["observed_secs"].as_u64().unwrap())
                .contains("FarmVetoed = False")
        );
        // Deletion and corruption heal on the next publication, which
        // is what the heartbeat is for; neither needs an admission.
        for break_it in [None, Some("torn")] {
            match break_it {
                None => std::fs::remove_file(&path).unwrap(),
                Some(body) => std::fs::write(&path, body).unwrap(),
            }
            assert!(
                capacity_ad_from(&w, &"c".repeat(64), crate::now_ms() / 1000)
                    .contains("FarmVetoed = True")
            );
            snapshot(&w, &seeded);
            assert!(
                capacity_ad_from(&w, &"c".repeat(64), crate::now_ms() / 1000)
                    .contains("FarmVetoed = False")
            );
        }
    }

    #[test]
    fn readiness_publishes_no_ready_profile_without_vetoing() {
        let d = dir("readiness-ad");
        let mut wv = worker_json(&d, "ep1", "internal", false);
        wv["state_dir"] = json!(d.join("state"));
        wv["profiles"] = json!({
            "alpha": {"argv": ["/guest"], "classes": ["ci"],
                "executor": {"kind": "podman",
                    "image": format!("localhost/x@sha256:{}", "a".repeat(64))}},
            "beta": {"argv": ["/guest"], "classes": ["ci"],
                "executor": {"kind": "podman",
                    "image": format!("localhost/y@sha256:{}", "b".repeat(64))}}});
        let w: WorkerConfig = serde_json::from_value(wv).unwrap();
        let capacity = w.state_dir.join("capacity");
        std::fs::create_dir_all(&capacity).unwrap();
        // A fresh declared snapshot beside every case, so a veto in
        // the ad could only be readiness inventing one.
        std::fs::write(
            capacity.join("declared.json"),
            json!({"cpu": 0, "memory": 0, "background": 0, "disk": 0,
                   "slots": 0, "background_slots": 0, "observed_secs": 1000})
            .to_string(),
        )
        .unwrap();
        let path = capacity.join("readiness.json");
        let key = |name: &str| w.profiles[name].executor.image_probe_key().unwrap();
        let entry = |name: &str, reason: Value, at: u64| json!({"key": key(name), "reason": reason, "observed_secs": at});
        let sweep = |at: u64| {
            json!({"profiles": {
                "alpha": entry("alpha", Value::Null, at),
                "beta": entry("beta", Value::Null, at)}})
        };
        let ad = |body: Option<String>| {
            let _ = std::fs::remove_file(&path);
            if let Some(body) = body {
                std::fs::write(&path, body).unwrap();
            }
            capacity_ad_from(&w, &"c".repeat(64), 1000)
        };
        // Absent, torn, extra at either level, a field missing, a
        // code or key outside its closed shape, an unsafe name, a
        // date that isn't one, and the old sweep date mixed into
        // per-profile entries: no file at all, with no time to be
        // fresh by and the node unvetoed.
        let mut extra_top = sweep(1000);
        extra_top["x"] = json!(1);
        let mut extra_entry = sweep(1000);
        extra_entry["profiles"]["alpha"]["x"] = json!(1);
        let mut missing_field = sweep(1000);
        missing_field["profiles"]["alpha"]
            .as_object_mut()
            .unwrap()
            .remove("reason");
        let mut bad_code = sweep(1000);
        bad_code["profiles"]["alpha"]["reason"] = json!("image-absent: /srv/store");
        let mut bad_key = sweep(1000);
        bad_key["profiles"]["alpha"]["key"] = json!("not-a-hash");
        let mut unsafe_name = sweep(1000);
        unsafe_name["profiles"]["a,b"] = entry("alpha", Value::Null, 1000);
        let mut bad_date = sweep(1000);
        bad_date["profiles"]["alpha"]["observed_secs"] = json!(1000.5);
        let mut mixed = sweep(1000);
        mixed["observed_secs"] = json!(1000);
        for body in [
            None,
            Some(String::new()),
            Some("{\"observed_secs\":1000,".into()),
            Some("[1000]".into()),
            Some(extra_top.to_string()),
            Some(extra_entry.to_string()),
            Some(missing_field.to_string()),
            Some(bad_code.to_string()),
            Some(bad_key.to_string()),
            Some(unsafe_name.to_string()),
            Some(bad_date.to_string()),
            Some(mixed.to_string()),
        ] {
            let a = ad(body.clone());
            assert!(
                a.contains("FarmVetoed = False")
                    && a.contains("FarmReadyProfiles = \"\"\n")
                    && a.contains(
                        "FarmUnreadyProfiles = \"alpha:readiness-unavailable,beta:readiness-unavailable\"\n"
                    )
                    && a.contains("FarmReadyObserved = 0\n"),
                "{body:?}: {a}"
            );
        }
        // The window's edges, with both verdicts dated together. A
        // verdict outside it vouches for nothing and says which
        // side it fell on, still without vetoing the node.
        for (at, ready, code) in [
            (1000, true, ""),
            (820, true, ""),
            (819, false, "readiness-stale"),
            (1030, true, ""),
            (1031, false, "readiness-future"),
        ] {
            let a = ad(Some(sweep(at).to_string()));
            assert!(a.contains("FarmVetoed = False"), "at={at}: {a}");
            assert!(
                a.contains(&format!("FarmReadyObserved = {at}\n")),
                "at={at}: {a}"
            );
            if ready {
                assert!(
                    a.contains("FarmReadyProfiles = \"alpha,beta\"\n")
                        && a.contains("FarmUnreadyProfiles = \"\"\n"),
                    "at={at}: {a}"
                );
            } else {
                assert!(
                    a.contains("FarmReadyProfiles = \"\"\n")
                        && a.contains(&format!(
                            "FarmUnreadyProfiles = \"alpha:{code},beta:{code}\"\n"
                        )),
                    "at={at}: {a}"
                );
            }
        }
        // A subset beside a profile the operator removed: the gone
        // entry drops out, the cold one keeps its code, and every
        // configured profile appears exactly once across the lists.
        let mut subset = sweep(1000);
        subset["profiles"]["beta"]["reason"] = json!("image-absent");
        subset["profiles"]["gone"] = entry("alpha", Value::Null, 1000);
        let a = ad(Some(subset.to_string()));
        assert!(
            a.contains("FarmReadyProfiles = \"alpha\"\n")
                && a.contains("FarmUnreadyProfiles = \"beta:image-absent\"\n")
                && !a.contains("gone"),
            "{a}"
        );
        // A config edit after the probe: a key for another digest
        // can't vouch for this one, and a profile no probe ever
        // named is unready by that name rather than missing from
        // both lists.
        let mut drift = sweep(1000);
        drift["profiles"]["alpha"]["key"] = json!("c".repeat(64));
        drift["profiles"].as_object_mut().unwrap().remove("beta");
        let a = ad(Some(drift.to_string()));
        assert!(
            a.contains("FarmReadyProfiles = \"\"\n")
                && a.contains(
                    "FarmUnreadyProfiles = \"alpha:readiness-key-mismatch,beta:readiness-missing\"\n"
                )
                && a.contains("FarmVetoed = False"),
            "{a}"
        );
        // Dates that disagree, which is what per-profile dating is
        // for. A stale, future, or cold-and-old alpha drops out
        // alone while beta keeps matching on beta's own date; dated
        // whole, every one of these closed the placement or lent
        // alpha beta's freshness.
        for (alpha_at, alpha_reason, code) in [
            (819, Value::Null, "readiness-stale"),
            (100, Value::Null, "readiness-stale"),
            (1031, Value::Null, "readiness-future"),
            (819, json!("image-absent"), "readiness-stale"),
        ] {
            let body = json!({"profiles": {
                "alpha": entry("alpha", alpha_reason, alpha_at),
                "beta": entry("beta", Value::Null, 990)}});
            let a = ad(Some(body.to_string()));
            assert!(
                a.contains("FarmVetoed = False")
                    && a.contains("FarmReadyProfiles = \"beta\"\n")
                    && a.contains(&format!("FarmUnreadyProfiles = \"alpha:{code}\"\n"))
                    && a.contains("FarmReadyObserved = 990\n"),
                "alpha_at={alpha_at}: {a}"
            );
        }
        // Both ready at different ages: the one number Requirements
        // asks for is the oldest ready verdict, so neither profile
        // is lent the other's freshness. A cold profile's age, old
        // or new, doesn't move it.
        let body = json!({"profiles": {
            "alpha": entry("alpha", Value::Null, 850),
            "beta": entry("beta", Value::Null, 990)}});
        let a = ad(Some(body.to_string()));
        assert!(
            a.contains("FarmReadyProfiles = \"alpha,beta\"\n")
                && a.contains("FarmReadyObserved = 850\n"),
            "{a}"
        );
        // Nothing ready still owes pool-check a date it can read
        // the codes beside: the newest verdict the cron can date,
        // where a future claim doesn't lend the others its clock.
        for (alpha, beta, at) in [
            (
                entry("alpha", json!("image-absent"), 900),
                entry("beta", json!("runtime-timeout"), 990),
                990,
            ),
            (
                entry("alpha", Value::Null, 1031),
                entry("beta", json!("image-absent"), 990),
                990,
            ),
            (
                entry("alpha", Value::Null, 800),
                entry("beta", Value::Null, 819),
                819,
            ),
        ] {
            let a = ad(Some(
                json!({"profiles": {"alpha": alpha, "beta": beta}}).to_string(),
            ));
            assert!(
                a.contains("FarmReadyProfiles = \"\"\n")
                    && a.contains(&format!("FarmReadyObserved = {at}\n")),
                "at={at}: {a}"
            );
        }
        // The sweep-dated shape an older launcher still writes, read
        // on its own terms so a cron upgraded first doesn't close
        // the node until the launcher restarts.
        let legacy = json!({"observed_secs": 990, "profiles": {
            "alpha": {"key": key("alpha"), "reason": null},
            "beta": {"key": key("beta"), "reason": "image-absent"}}});
        let a = ad(Some(legacy.to_string()));
        assert!(
            a.contains("FarmReadyProfiles = \"alpha\"\n")
                && a.contains("FarmUnreadyProfiles = \"beta:image-absent\"\n")
                && a.contains("FarmReadyObserved = 990\n"),
            "{a}"
        );
    }

    #[test]
    fn one_sweep_shares_probes_and_withholds_what_the_launcher_cant_run() {
        use std::os::unix::fs::PermissionsExt;
        let d = dir("readiness-sweep");
        // A fake runtime that logs every call, holds the `a` digest,
        // and names a local store in its refusal -- the path that
        // must stay in the launcher log and out of the file.
        let calls = d.join("calls");
        let fake = d.join("podman");
        std::fs::write(
            &fake,
            format!(
                "#!/bin/sh\n\
                 printf '%s\\n' \"$*\" >> {}\n\
                 case \"$1\" in\n\
                 info) printf '%s' '{{\"version\":{{\"Version\":\"0-fake\"}},\"host\":{{\"arch\":\"amd64\",\"cgroupVersion\":\"v2\",\"cgroupControllers\":[],\"security\":{{\"rootless\":true}}}},\"store\":{{\"graphRoot\":\"/fake\",\"graphDriverName\":\"overlay\"}}}}' ;;\n\
                 image) case \"$3\" in\n\
                 *{}*) printf '%s' '[{{\"Architecture\":\"amd64\",\"Os\":\"linux\",\"Digest\":\"sha256:{}\",\"Config\":{{}},\"Size\":123}}]' ;;\n\
                 *) echo 'no such image in /srv/secret-store' >&2; exit 1 ;;\n\
                 esac ;;\n\
                 esac\n",
                calls.display(),
                "a".repeat(64),
                "a".repeat(64)
            ),
        )
        .unwrap();
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        let podman = |digest: &str| {
            json!({"argv": ["/guest"], "classes": ["ci"],
                "executor": {"kind": "podman", "binary": fake.to_string_lossy(),
                    "image": format!("localhost/x@sha256:{}", digest.repeat(64))}})
        };
        let mut wv = worker_json(&d, "ep1", "internal", false);
        wv["state_dir"] = json!(d.join("state"));
        wv["profiles"] = json!({
            "alpha": podman("a"),
            "beta": podman("a"),
            "cold": podman("b"),
            "dock": {"argv": ["/guest"], "classes": ["ci"],
                "executor": {"kind": "docker", "binary": fake.to_string_lossy(),
                    "image": format!("localhost/x@sha256:{}", "a".repeat(64))}},
            "hosty": {"argv": ["/guest"], "classes": ["ci"],
                "executor": {"kind": "host"}}});
        let w: WorkerConfig = serde_json::from_value(wv).unwrap();
        let shared = ReadinessShared::default();
        let errors = readiness_sweep(&w, 1000, &mut |updates| {
            publish_readiness_updates(&w, &shared, updates, 1000, false)
        });
        let readiness = read_readiness(&w).unwrap();
        // Each verdict wears its own probe start, which a hot host
        // may space a second past the round's; the profiles no
        // probe judged keep the round's moment exactly.
        assert!(readiness
            .profiles
            .values()
            .all(|e| (1000..=1030).contains(&e.observed_secs)));
        assert_eq!(readiness.profiles["hosty"].observed_secs, 1000);
        assert_eq!(
            readiness.profiles["alpha"].observed_secs, readiness.profiles["beta"].observed_secs,
            "siblings share one probe, so they share its date"
        );
        // Two distinct digests, two probes: alpha and beta share a
        // key, and neither withheld profile reaches the runtime.
        let calls = std::fs::read_to_string(&calls).unwrap();
        assert_eq!(
            calls.lines().filter(|l| l.starts_with("info")).count(),
            2,
            "{calls}"
        );
        assert_eq!(
            calls
                .lines()
                .filter(|l| l.starts_with("image inspect"))
                .count(),
            2,
            "{calls}"
        );
        // The cold store doesn't poison its neighbours, and the
        // launcher's own refusal name is what the un-runnable
        // profiles wear.
        let reason = |name: &str| readiness.profiles[name].reason.as_deref();
        assert_eq!((reason("alpha"), reason("beta")), (None, None));
        assert_eq!(reason("cold"), Some("image-absent"));
        assert_eq!(reason("dock"), Some("launcher-container-required"));
        assert_eq!(reason("hosty"), Some("launcher-container-required"));
        assert!(readiness.profiles["hosty"].key.is_none());
        // The full error, store path included, is the log's alone.
        assert!(
            errors.iter().any(|e| e.contains("/srv/secret-store")),
            "{errors:?}"
        );
        let body = std::fs::read_to_string(w.state_dir.join("capacity/readiness.json")).unwrap();
        assert!(!body.contains("secret-store"), "{body}");
        assert!(parse_readiness(&body).is_some(), "{body}");
        let a = capacity_ad_from(&w, &"c".repeat(64), 1030);
        assert!(
            a.contains("FarmReadyProfiles = \"alpha,beta\"\n")
                && a.contains("FarmUnreadyProfiles = \"cold:image-absent,dock:launcher-container-required,hosty:launcher-container-required\"\n")
                && a.contains(&format!(
                    "FarmReadyObserved = {}\n",
                    readiness.profiles["alpha"].observed_secs
                )),
            "{a}"
        );
    }

    #[test]
    fn a_wedged_store_holds_only_its_own_profiles() {
        use std::os::unix::fs::PermissionsExt;
        let d = dir("readiness-parallel");
        // Event-chained rather than timed, so a hot host can't
        // reorder it: the slow digest's inspect announces itself
        // and then waits, the fast digest answers only once that
        // announcement exists, and the publish callback releases
        // the slow one. A sequential sweep deadlocks into the
        // probe bound in either order, and a whole-file publish
        // can't show the fast verdict beside the slow profile's
        // older one.
        let fake = d.join("podman");
        std::fs::write(
            &fake,
            format!(
                "#!/bin/sh\n\
                 case \"$1\" in\n\
                 info) printf '%s' '{{\"version\":{{\"Version\":\"0-fake\"}},\"host\":{{\"arch\":\"amd64\",\"cgroupVersion\":\"v2\",\"cgroupControllers\":[],\"security\":{{\"rootless\":true}}}},\"store\":{{\"graphRoot\":\"/fake\",\"graphDriverName\":\"overlay\"}}}}' ;;\n\
                 image) case \"$3\" in\n\
                 *{a}*) while [ ! -e {d}/slow-started ]; do sleep 0.05; done; printf '%s' '[{{\"Architecture\":\"amd64\",\"Os\":\"linux\",\"Digest\":\"sha256:{a}\",\"Config\":{{}},\"Size\":123}}]' ;;\n\
                 *) : > {d}/slow-started; while [ ! -e {d}/release ]; do sleep 0.05; done; printf '%s' '[{{\"Architecture\":\"amd64\",\"Os\":\"linux\",\"Digest\":\"sha256:{b}\",\"Config\":{{}},\"Size\":123}}]' ;;\n\
                 esac ;;\n\
                 esac\n",
                d = d.display(),
                a = "a".repeat(64),
                b = "b".repeat(64)
            ),
        )
        .unwrap();
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        let podman = |digest: &str| {
            json!({"argv": ["/guest"], "classes": ["ci"],
                "executor": {"kind": "podman", "binary": fake.to_string_lossy(),
                    "image": format!("localhost/x@sha256:{}", digest.repeat(64))}})
        };
        let mut wv = worker_json(&d, "ep1", "internal", false);
        wv["state_dir"] = json!(d.join("state"));
        wv["profiles"] = json!({"alpha": podman("a"), "slow": podman("b")});
        let w: WorkerConfig = serde_json::from_value(wv).unwrap();
        let key = |name: &str| w.profiles[name].executor.image_probe_key();
        let entry = |name: &str, reason: Option<&str>, at: u64| ReadinessEntry {
            key: key(name),
            reason: reason.map(String::from),
            observed_secs: at,
        };
        // An earlier round beside a profile the operator removed:
        // the slow verdict has to survive its neighbour's publish,
        // and the gone one has to leave rather than accumulate.
        std::fs::create_dir_all(w.state_dir.join("capacity")).unwrap();
        std::fs::write(
            w.state_dir.join("capacity/readiness.json"),
            json!({"profiles": {
                "alpha": {"key": key("alpha"), "reason": "image-absent", "observed_secs": 900},
                "slow": {"key": key("slow"), "reason": null, "observed_secs": 900},
                "gone": {"key": key("alpha"), "reason": null, "observed_secs": 900}}})
            .to_string(),
        )
        .unwrap();
        let shared = ReadinessShared::default();
        let mut snapshots: Vec<Readiness> = Vec::new();
        let errors = readiness_sweep(&w, 1000, &mut |updates| {
            if updates.is_empty() {
                return;
            }
            let fast = updates.contains_key("alpha");
            publish_readiness_updates(&w, &shared, updates, 1000, false);
            snapshots.push(read_readiness(&w).unwrap());
            if fast {
                std::fs::write(d.join("release"), "").unwrap();
            }
        });
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(snapshots.len(), 2, "one publish per group");
        let first = &snapshots[0];
        assert!(d.join("slow-started").exists());
        assert_eq!(first.profiles["alpha"].reason, None);
        let alpha_at = first.profiles["alpha"].observed_secs;
        assert!((1000..=1030).contains(&alpha_at), "{alpha_at}");
        assert_eq!(
            first.profiles["slow"].observed_secs, 900,
            "the wedged profile kept its older verdict while its neighbour landed"
        );
        assert!(!first.profiles.contains_key("gone"));
        let done = &snapshots[1];
        assert_eq!(done.profiles["slow"].reason, None);
        assert!((1000..=1030).contains(&done.profiles["slow"].observed_secs));

        // The merge keeps each profile's newest verdict. A
        // correction in the probe's own second wins, a sweep group
        // that was already out can't write its warm answer back at
        // that date or an older one, and the next round's later
        // probe recovers the profile without a special case.
        let publish = |updates, now, replace_equal| {
            publish_readiness_updates(&w, &shared, updates, now, replace_equal)
        };
        publish(
            [(
                "alpha".into(),
                entry("alpha", Some("image-absent"), alpha_at),
            )]
            .into(),
            alpha_at,
            true,
        );
        for at in [alpha_at, alpha_at - 1] {
            publish(
                [("alpha".into(), entry("alpha", None, at))].into(),
                alpha_at,
                false,
            );
            assert_eq!(
                read_readiness(&w).unwrap().profiles["alpha"]
                    .reason
                    .as_deref(),
                Some("image-absent"),
                "an in-flight sweep at {at} overwrote the correction"
            );
        }
        publish(
            [("alpha".into(), entry("alpha", None, alpha_at + 1))].into(),
            alpha_at + 1,
            false,
        );
        assert_eq!(read_readiness(&w).unwrap().profiles["alpha"].reason, None);
        // A clock that jumped forward and came back doesn't strand
        // a profile in the future: no honest probe could out-date
        // that claim, so the merge drops it.
        std::fs::write(
            w.state_dir.join("capacity/readiness.json"),
            json!({"profiles": {
                "slow": {"key": key("slow"), "reason": null, "observed_secs": 9000}}})
            .to_string(),
        )
        .unwrap();
        publish(
            [("slow".into(), entry("slow", None, 1010))].into(),
            1010,
            false,
        );
        assert_eq!(
            read_readiness(&w).unwrap().profiles["slow"].observed_secs,
            1010
        );
    }

    #[test]
    fn a_governed_cron_vetoes_a_fact_that_doesnt_resolve() {
        let d = dir("cron-dead-fact");
        let mut wv = worker_json(&d, "ep1", "internal", false);
        wv["state_dir"] = json!(d.join("state"));
        wv["governor"] = json!({"preset": "server", "disk_quota": "ext4-image"});
        let w: WorkerConfig = serde_json::from_value(wv).unwrap();
        snapshot(&w, &BTreeMap::new());
        let now = crate::now_ms() / 1000;
        // A fresh snapshot beside no fact, then a torn one: governed
        // identity is static, and both veto in the cron itself.
        for body in [None, Some("{torn"), Some("{}")] {
            let path = w.state_dir.join("capacity/governor-fact.json");
            let _ = std::fs::remove_file(&path);
            if let Some(body) = body {
                std::fs::write(&path, body).unwrap();
            }
            let a = capacity_ad_from(&w, &"c".repeat(64), now);
            assert!(a.contains("FarmVetoed = True"), "{body:?}: {a}");
            assert!(!a.contains("FarmBandCpuMillicores"), "{body:?}: {a}");
        }
    }

    #[test]
    fn a_manifest_pass_resolves_what_it_can_and_names_the_rest() {
        use std::os::unix::fs::PermissionsExt;
        // The production resolver over a fake runtime, so this
        // judges the wiring rather than a claim the fixture typed:
        // one image resolves, one is absent, and a host profile has
        // no producer. The node stays unvetoed throughout, because
        // ordinary work doesn't depend on any of it.
        let d = dir("manifest-pass");
        let info = r#"{"version":{"Version":"1"},"host":{"security":{"rootless":true},"arch":"amd64","cgroupVersion":"v2","cgroupControllers":["cpu","memory","pids"]},"store":{"graphRoot":"/x","graphDriverName":"overlay"}}"#;
        let script = |name: &str, image: &str| {
            let bin = d.join(name);
            std::fs::write(
                &bin,
                format!("#!/bin/sh\ncase \"$1\" in info) echo '{info}';; image) {image};; *) exit 9;; esac\n"),
            )
            .unwrap();
            std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
            bin
        };
        let good = script("podman-good", r#"cat "$0.inspect""#);
        std::fs::write(
            d.join("podman-good.inspect"),
            format!(
                r#"[{{"Os":"linux","Architecture":"x86_64","Size":123,"Digest":"sha256:{}","RepoDigests":["img@sha256:{}"]}}]"#,
                "b".repeat(64),
                "a".repeat(64)
            ),
        )
        .unwrap();
        let bad = script("podman-bad", "echo no-such-image >&2; exit 1");
        let profile = |bin: &Path| {
            json!({"argv": ["/bin/true", "{checkout}"], "classes": ["ci"],
                "executor": {"kind": "podman",
                    "image": format!("img@sha256:{}", "a".repeat(64)),
                    "binary": bin.to_string_lossy()}})
        };
        let mut w = worker_json(&d, "ep1", "internal", false);
        w["state_dir"] = json!(d.join("state"));
        w["profiles"] = json!({"bad": profile(&bad), "check": profile(&good),
            "hosty": {"argv": ["/bin/true"], "classes": ["ci"]}});
        let config = d.join("worker.json");
        std::fs::write(&config, w.to_string()).unwrap();
        let mut schedule = ManifestSchedule::default();
        let mut publish = || {
            publish_manifests_once(
                &config,
                1000,
                MANIFEST_PER_PROFILE,
                MANIFEST_TOTAL,
                &|| Duration::ZERO,
                &manifest_resolver(),
                &mut schedule,
            )
            .unwrap()
        };
        let digest = publish();
        assert_eq!(digest, sha256_hex(&std::fs::read(&config).unwrap()));
        let fact: Value = serde_json::from_str(
            &std::fs::read_to_string(d.join("state/capacity/manifests.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(fact["schema"], MANIFESTS_SCHEMA, "{fact}");
        assert_eq!(fact["observed_secs"], 1000, "{fact}");
        assert_eq!(fact["config_sha256"], digest, "{fact}");
        let names: Vec<&str> = fact["profiles"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["bad", "check", "hosty"], "{fact}");
        assert!(
            fact["profiles"][0]["unavailable"]
                .as_str()
                .is_some_and(|r| r.contains("image-absent")),
            "{fact}"
        );
        let claim = &fact["profiles"][1]["manifest"];
        assert_eq!(claim["mode"], "hermetic", "{fact}");
        assert_eq!(claim["leased"], false, "{fact}");
        assert_eq!(claim["image_digest"], "b".repeat(64), "{fact}");
        assert!(
            claim["fingerprint"].as_str().is_some_and(sha256_id),
            "{fact}"
        );
        assert!(
            fact["profiles"][2]["unavailable"]
                .as_str()
                .is_some_and(|r| r.contains("no-producer")),
            "{fact}"
        );
        // The cron beside a fresh declared snapshot: the claim
        // travels, the reasons don't, and nothing vetoes.
        std::fs::write(
            d.join("state/capacity/declared.json"),
            json!({"cpu": 0, "memory": 0, "background": 0, "disk": 0, "slots": 0,
                   "background_slots": 0, "observed_secs": 1000})
            .to_string(),
        )
        .unwrap();
        let (cfg, _) = worker::load_config_hashed(&config).unwrap();
        let ad = capacity_ad_from(&cfg, &digest, 1000);
        let token = format!(
            "check:hermetic:false:{}:{}",
            claim["fingerprint"].as_str().unwrap(),
            "b".repeat(64)
        );
        assert!(
            ad.contains(&format!("FarmManifests = \"{token}\"\n")),
            "{ad}"
        );
        assert!(ad.contains("FarmManifestsObserved = 1000\n"), "{ad}");
        assert!(
            ad.contains(&format!("FarmManifestsConfigDigest = \"{digest}\"\n")),
            "{ad}"
        );
        // The current static identity travels beside the claim,
        // in exactly the spelling `attrs` installs.
        let static_id = crate::htcondor::manifest_static(&cfg).unwrap();
        assert!(
            ad.contains(&format!(
                "FarmManifestsProfiles = \"{}\"\n",
                static_id.profiles
            )) && node_attrs(&cfg, "ep1", "internal")
                .contains(&format!("FarmProfiles = \"{}\"", static_id.profiles)),
            "{ad}"
        );
        assert!(ad.contains("FarmManifestsLabels = \"linux\"\n"), "{ad}");
        assert!(
            ad.contains("FarmManifestsDataTier = \"internal\"\n"),
            "{ad}"
        );
        assert!(ad.contains("FarmManifestsGoverned = False\n"), "{ad}");
        assert!(ad.contains("FarmVetoed = False"), "{ad}");
        assert!(
            !ad.contains("image-absent")
                && !ad.contains("no-producer")
                && !ad.contains("bad:hermetic"),
            "{ad}"
        );
        // An edit empties the ad until the next pass judges the new
        // bytes. That's the race a config change during inspection
        // lands in, and it closes rather than advertising a claim
        // about a config nobody runs anymore.
        w["labels"] = json!(["linux", "other"]);
        std::fs::write(&config, w.to_string()).unwrap();
        let (cfg, edited) = worker::load_config_hashed(&config).unwrap();
        assert_ne!(edited, digest);
        let ad = capacity_ad_from(&cfg, &edited, 1000);
        assert!(
            ad.contains("FarmManifests = \"\"\nFarmManifestsObserved = 0\nFarmManifestsConfigDigest = \"\"\n"),
            "{ad}"
        );
        assert!(ad.contains("FarmVetoed = False"), "{ad}");
        assert_eq!(publish(), edited);
        let ad = capacity_ad_from(&cfg, &edited, 1000);
        assert!(
            ad.contains(&format!("FarmManifests = \"{token}\"\n")),
            "{ad}"
        );
        // The binding is the edited config's, so the parser can
        // see the labels moved even though the token didn't.
        assert!(
            ad.contains("FarmManifestsLabels = \"linux,other\"\n"),
            "{ad}"
        );
    }

    #[test]
    fn a_manifest_fact_is_judged_whole_or_not_at_all() {
        let d = dir("manifest-fact-judged");
        let mut wv = worker_json(&d, "ep1", "internal", false);
        wv["state_dir"] = json!(d.join("state"));
        wv["profiles"]["hosty"] =
            json!({"argv": ["/guest"], "classes": ["ci"], "executor": {"kind": "host"}});
        wv["profiles"]["mixed"] = json!({"argv": ["/guest"], "classes": ["ci"],
            "placements": ["foreground", "background"],
            "executor": {"kind": "podman",
                "image": format!("localhost/x@sha256:{}", "a".repeat(64))}});
        // Shapes no producer or scheduler would claim, for the
        // hand-written facts below.
        wv["profiles"]["joby"] = json!({"argv": ["/guest", "{job_id}"], "classes": ["ci"],
            "executor": {"kind": "podman",
                "image": format!("localhost/x@sha256:{}", "a".repeat(64))}});
        wv["profiles"]["kvm"] = json!({"argv": ["/guest"], "classes": ["ci"],
            "executor": {"kind": "podman",
                "image": format!("localhost/x@sha256:{}", "a".repeat(64)),
                "devices": [{"path": "/dev/kvm", "access": "rw"}]}});
        wv["profiles"]["loose"] = json!({"argv": ["/guest"], "classes": ["ci"],
            "executor": {"kind": "podman", "image": "localhost/x:latest"}});
        let w: WorkerConfig = serde_json::from_value(wv).unwrap();
        std::fs::create_dir_all(w.state_dir.join("capacity")).unwrap();
        std::fs::write(
            w.state_dir.join("capacity/declared.json"),
            json!({"cpu": 0, "memory": 0, "background": 0, "disk": 0, "slots": 0,
                   "background_slots": 0, "observed_secs": 10000})
            .to_string(),
        )
        .unwrap();
        let claim = json!({"mode": "hermetic", "leased": false,
            "fingerprint": "a".repeat(64), "image_digest": "b".repeat(64)});
        let valid = || {
            json!({"schema": MANIFESTS_SCHEMA, "observed_secs": 10000,
                "config_sha256": "c".repeat(64),
                "profiles": [{"name": "check", "manifest": claim.clone()},
                             {"name": "hosty", "unavailable": "manifest-no-producer: host"},
                             {"name": "mixed", "unavailable": "manifest-background-unmodelled"},
                             {"name": "joby", "unavailable": "manifest-job-id-argv"},
                             {"name": "kvm", "unavailable": "device-scheduler-unproven: x"},
                             {"name": "loose", "unavailable": "manifest-image-not-digest-pinned"}]})
        };
        let path = w.state_dir.join("capacity/manifests.json");
        let ad_with = |body: Option<String>| {
            let _ = std::fs::remove_file(&path);
            if let Some(body) = body {
                std::fs::write(&path, body).unwrap();
            }
            capacity_ad_from(&w, &"c".repeat(64), 10000)
        };
        let token = format!("check:hermetic:false:{}:{}", "a".repeat(64), "b".repeat(64));
        // The edges of the window, inside it: fifteen minutes old
        // and thirty seconds ahead both still count.
        for observed in [10000, 10000 - 900, 10000 + 30] {
            let mut v = valid();
            v["observed_secs"] = json!(observed);
            let ad = ad_with(Some(v.to_string()));
            assert!(
                ad.contains(&format!("FarmManifests = \"{token}\"\n"))
                    && ad.contains(&format!("FarmManifestsObserved = {observed}\n")),
                "t={observed}: {ad}"
            );
        }
        // No profile resolves is a publication, not an absence: the
        // set is empty and the time and digest still say who judged
        // what, which is how an operator tells it from a dead thread.
        let mut v = valid();
        v["profiles"][0] = json!({"name": "check", "unavailable": "image-absent: x"});
        let ad = ad_with(Some(v.to_string()));
        assert!(
            ad.contains("FarmManifests = \"\"\nFarmManifestsObserved = 10000\n")
                && ad.contains(&format!(
                    "FarmManifestsConfigDigest = \"{}\"\n",
                    "c".repeat(64)
                )),
            "{ad}"
        );
        // A valid fact padded to exactly the file cap still
        // travels; one byte past it is the oversize case below.
        // Padding spaces alone would fail parsing with or without
        // a cap, which is why the valid fact is what's padded.
        let body = valid().to_string();
        let at_cap = format!(
            "{body}{}",
            " ".repeat(MANIFESTS_FILE_CAP as usize - body.len())
        );
        assert_eq!(at_cap.len() as u64, MANIFESTS_FILE_CAP);
        let ad = ad_with(Some(at_cap.clone()));
        assert!(
            ad.contains(&format!("FarmManifests = \"{token}\"\n")),
            "{ad}"
        );
        let mutated = |f: &dyn Fn(&mut Value)| {
            let mut v = valid();
            f(&mut v);
            v.to_string()
        };
        let claimed = |name: &str| {
            json!({"name": name, "manifest": {"mode": "hermetic", "leased": false,
                "fingerprint": "a".repeat(64), "image_digest": "b".repeat(64)}})
        };
        for (name, body) in [
            ("missing", None),
            ("empty", Some(String::new())),
            ("torn", Some("{\"schema\":".into())),
            ("oversize", Some(format!("{at_cap} "))),
            (
                "stale",
                Some(mutated(&|v| v["observed_secs"] = json!(10000 - 901))),
            ),
            (
                "future",
                Some(mutated(&|v| v["observed_secs"] = json!(10000 + 31))),
            ),
            (
                "digest-mismatch",
                Some(mutated(&|v| v["config_sha256"] = json!("d".repeat(64)))),
            ),
            (
                "schema",
                Some(mutated(&|v| v["schema"] = json!("farmd/manifests-fact/v0"))),
            ),
            (
                "duplicate",
                Some(mutated(&|v| v["profiles"][1]["name"] = json!("check"))),
            ),
            (
                "unknown",
                Some(mutated(&|v| v["profiles"][1]["name"] = json!("nope"))),
            ),
            (
                "missing-profile",
                Some(mutated(&|v| {
                    v["profiles"].as_array_mut().unwrap().pop();
                })),
            ),
            (
                "partial-claim",
                Some(mutated(&|v| {
                    v["profiles"][0]["manifest"]
                        .as_object_mut()
                        .unwrap()
                        .remove("fingerprint");
                })),
            ),
            (
                "leased",
                Some(mutated(&|v| {
                    v["profiles"][0]["manifest"]["leased"] = json!(true)
                })),
            ),
            (
                "cached",
                Some(mutated(&|v| {
                    v["profiles"][0]["manifest"]["mode"] = json!("cached")
                })),
            ),
            (
                "uppercase-hex",
                Some(mutated(&|v| {
                    v["profiles"][0]["manifest"]["fingerprint"] = json!("A".repeat(64))
                })),
            ),
            (
                "both",
                Some(mutated(&|v| v["profiles"][0]["unavailable"] = json!("x"))),
            ),
            (
                "neither",
                Some(mutated(&|v| {
                    v["profiles"][1]
                        .as_object_mut()
                        .unwrap()
                        .remove("unavailable");
                })),
            ),
            ("extra-field", Some(mutated(&|v| v["x"] = json!(1)))),
            (
                "host-claim",
                Some(mutated(&|v| v["profiles"][1] = claimed("hosty"))),
            ),
            (
                "background-claim",
                Some(mutated(&|v| v["profiles"][2] = claimed("mixed"))),
            ),
            // Defence in depth in the cron: a hand-written fact
            // claiming shapes the producer or the scheduler
            // refuses empties the set, honest `check` included.
            (
                "job-id-claim",
                Some(mutated(&|v| v["profiles"][3] = claimed("joby"))),
            ),
            (
                "device-claim",
                Some(mutated(&|v| v["profiles"][4] = claimed("kvm"))),
            ),
            (
                "unpinned-claim",
                Some(mutated(&|v| v["profiles"][5] = claimed("loose"))),
            ),
            (
                "empty-reason",
                Some(mutated(&|v| v["profiles"][1]["unavailable"] = json!(""))),
            ),
            (
                "long-reason",
                Some(mutated(&|v| {
                    v["profiles"][1]["unavailable"] = json!("x".repeat(301))
                })),
            ),
        ] {
            let ad = ad_with(body);
            assert!(
                ad.contains(
                    "FarmManifests = \"\"\nFarmManifestsObserved = 0\nFarmManifestsConfigDigest = \"\"\nFarmManifestsProfiles = \"\"\n"
                ),
                "{name}: {ad}"
            );
            // A bad fact never vetoes ordinary capacity.
            assert!(ad.contains("FarmVetoed = False"), "{name}: {ad}");
        }
    }

    #[test]
    fn a_manifest_pass_keeps_its_per_profile_and_total_bounds() {
        let d = dir("manifest-bounds");
        let mut w = worker_json(&d, "ep1", "internal", false);
        w["state_dir"] = json!(d.join("state"));
        let profile = json!({"argv": ["/bin/true"], "classes": ["ci"],
            "executor": {"kind": "podman",
                "image": format!("img@sha256:{}", "a".repeat(64))}});
        w["profiles"] = json!({"a": profile, "b": profile.clone(), "c": profile});
        let config = d.join("worker.json");
        std::fs::write(&config, w.to_string()).unwrap();
        let claim = |leased: bool| ManifestAd {
            mode: "hermetic".into(),
            leased,
            fingerprint: "a".repeat(64),
            image_digest: "b".repeat(64),
        };
        let entries = || -> Value {
            serde_json::from_str(
                &std::fs::read_to_string(d.join("state/capacity/manifests.json")).unwrap(),
            )
            .unwrap()
        };
        // One resolution wedges on a channel nothing releases
        // until the pass is over, under a bound generous enough
        // that an instant sibling isn't racing thread spawn on a
        // hot host. The pass stops waiting for it, the next
        // profile still resolves, and a claim no reader may keep
        // doesn't publish as one.
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let release = Mutex::new(Some(release_rx));
        let wedged: ManifestResolver = Arc::new(move |_, name| match name {
            "a" => {
                if let Some(rx) = release.lock().unwrap().take() {
                    let _ = rx.recv();
                }
                Err("too late".into())
            }
            "b" => Ok(claim(false)),
            _ => Ok(claim(true)),
        });
        publish_manifests_once(
            &config,
            1000,
            Duration::from_secs(5),
            MANIFEST_TOTAL,
            &|| Duration::ZERO,
            &wedged,
            &mut ManifestSchedule::default(),
        )
        .unwrap();
        let _ = release_tx.send(());
        let v = entries();
        assert!(
            v["profiles"][0]["unavailable"]
                .as_str()
                .is_some_and(|r| r.contains("manifest-timeout")),
            "{v}"
        );
        assert_eq!(v["profiles"][1]["manifest"]["mode"], "hermetic", "{v}");
        assert!(
            v["profiles"][2]["unavailable"]
                .as_str()
                .is_some_and(|r| r.contains("manifest-claim-invalid")),
            "{v}"
        );
        // The total bound, spent on the pass's own clock so nothing
        // here sleeps through two minutes: each resolution costs
        // seventy seconds of it, and the third profile never
        // starts. The next pass starts at that unattempted profile
        // instead of starving the same tail name again, while the
        // file itself stays in name order.
        let clock = Arc::new(Mutex::new(Duration::ZERO));
        let calls = Arc::new(Mutex::new(Vec::<String>::new()));
        let (spent, seen) = (clock.clone(), calls.clone());
        let slow: ManifestResolver = Arc::new(move |_, name| {
            seen.lock().unwrap().push(name.into());
            *spent.lock().unwrap() += Duration::from_secs(70);
            Ok(ManifestAd {
                mode: "hermetic".into(),
                leased: false,
                fingerprint: "a".repeat(64),
                image_digest: "b".repeat(64),
            })
        });
        let mut schedule = ManifestSchedule::default();
        let slow_pass = |schedule: &mut ManifestSchedule| {
            *clock.lock().unwrap() = Duration::ZERO;
            calls.lock().unwrap().clear();
            publish_manifests_once(
                &config,
                1000,
                MANIFEST_PER_PROFILE,
                MANIFEST_TOTAL,
                &|| *clock.lock().unwrap(),
                &slow,
                schedule,
            )
            .unwrap();
        };
        slow_pass(&mut schedule);
        let v = entries();
        assert_eq!(*calls.lock().unwrap(), ["a", "b"], "{v}");
        assert_eq!(*clock.lock().unwrap(), Duration::from_secs(140), "{v}");
        assert!(v["profiles"][1]["manifest"].is_object(), "{v}");
        assert!(
            v["profiles"][2]["unavailable"]
                .as_str()
                .is_some_and(|r| r.contains("total publication bound")),
            "{v}"
        );
        slow_pass(&mut schedule);
        let v = entries();
        assert_eq!(*calls.lock().unwrap(), ["c", "a"], "{v}");
        assert!(v["profiles"][0]["manifest"].is_object(), "{v}");
        assert!(
            v["profiles"][1]["unavailable"]
                .as_str()
                .is_some_and(|r| r.contains("total publication bound")),
            "{v}"
        );
        assert!(v["profiles"][2]["manifest"].is_object(), "{v}");
        slow_pass(&mut schedule);
        assert_eq!(*calls.lock().unwrap(), ["b", "c"]);
        // Where every profile got an attempt the start still moves
        // one place round, so a pass that turns slow later doesn't
        // hand the same head profile the whole bound again. A
        // deleted cursor name starts at the name after it.
        let seen = calls.clone();
        let instant: ManifestResolver = Arc::new(move |_, name| {
            seen.lock().unwrap().push(name.into());
            Ok(ManifestAd {
                mode: "hermetic".into(),
                leased: false,
                fingerprint: "a".repeat(64),
                image_digest: "b".repeat(64),
            })
        });
        let mut schedule = ManifestSchedule::default();
        for want in [["a", "b", "c"], ["b", "c", "a"], ["c", "a", "b"]] {
            calls.lock().unwrap().clear();
            publish_manifests_once(
                &config,
                1000,
                MANIFEST_PER_PROFILE,
                MANIFEST_TOTAL,
                &|| Duration::ZERO,
                &instant,
                &mut schedule,
            )
            .unwrap();
            assert_eq!(*calls.lock().unwrap(), want);
        }
        assert_eq!(
            manifest_order(&["a".into(), "c".into()], Some("b")),
            ["c", "a"]
        );
        assert_eq!(
            manifest_order(&["a".into(), "c".into()], Some("z")),
            ["a", "c"]
        );
    }

    #[test]
    fn a_truncated_manifest_timeout_keeps_its_place_in_the_rotation() {
        // The rotation resonance a cold review found: sixteen
        // profiles where seven claim, the eighth meets only what
        // the total has left, and the rest never start. Counting
        // that eighth as attempted starts the next pass behind it,
        // so p07 and p15 take turns meeting the same short
        // remainder and neither ever claims. The truncated profile
        // has to head the next pass instead, with the full bound.
        //
        // The clock and the resolver split the work on purpose,
        // because one real clock for both can't be robust here: a
        // hot host's thread-spawn jitter would move the boundary
        // between profiles, which is exactly the flake this suite
        // doesn't bet on. The scripted pass clock reports ten
        // seconds more at each consultation, so the boundary falls
        // after seven profiles whatever the host is doing. The
        // resolver's sleep is real, though, and the production
        // `recv_timeout` judges it: 200ms of work can't answer a
        // 50ms remainder however quickly its thread starts, a
        // delayed thread times out the same way, and the ten-second
        // full bound leaves spawn on a hot host seconds of room.
        // The abandoned thread touches no shared state, so it can't
        // reach into the next pass either.
        let d = dir("manifest-rotation");
        let mut w = worker_json(&d, "ep1", "internal", false);
        w["state_dir"] = json!(d.join("state"));
        let profile = json!({"argv": ["/bin/true"], "classes": ["ci"],
            "executor": {"kind": "podman",
                "image": format!("img@sha256:{}", "a".repeat(64))}});
        w["profiles"] = Value::Object(
            (0..16)
                .map(|i| (format!("p{i:02}"), profile.clone()))
                .collect(),
        );
        let config = d.join("worker.json");
        std::fs::write(&config, w.to_string()).unwrap();
        fn claim() -> ManifestAd {
            ManifestAd {
                mode: "hermetic".into(),
                leased: false,
                fingerprint: "a".repeat(64),
                image_digest: "b".repeat(64),
            }
        }
        let slow: ManifestResolver = Arc::new(|_, _| {
            std::thread::sleep(Duration::from_millis(200));
            Ok(claim())
        });
        let pass = |schedule: &mut ManifestSchedule,
                    per_profile: Duration,
                    total: Duration,
                    elapsed: &dyn Fn() -> Duration,
                    resolve: &ManifestResolver|
         -> Value {
            publish_manifests_once(
                &config,
                1000,
                per_profile,
                total,
                elapsed,
                resolve,
                schedule,
            )
            .unwrap();
            serde_json::from_str(
                &std::fs::read_to_string(d.join("state/capacity/manifests.json")).unwrap(),
            )
            .unwrap()
        };
        let claimed = |v: &Value| -> Vec<String> {
            v["profiles"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|e| e["manifest"].is_object())
                .map(|e| e["name"].as_str().unwrap().to_string())
                .collect()
        };
        let reason = |v: &Value, name: &str| -> String {
            v["profiles"]
                .as_array()
                .unwrap()
                .iter()
                .find(|e| e["name"].as_str() == Some(name))
                .unwrap()["unavailable"]
                .as_str()
                .unwrap_or_default()
                .to_string()
        };
        let consultations = std::cell::Cell::new(0usize);
        let clock = |step: Duration| {
            let i = consultations.get();
            consultations.set(i + 1);
            step * i as u32
        };
        // Three passes at the resonant shape. The second claims
        // p07, which the old cursor stepped over, and the third
        // claims p15, so both starved names recover instead of the
        // partition repeating. Entries stay in name order, which is
        // why the third row doesn't read in attempt order.
        let mut schedule = ManifestSchedule::default();
        for (want, truncated, unattempted) in [
            (
                ["p00", "p01", "p02", "p03", "p04", "p05", "p06"],
                "p07",
                "p08",
            ),
            (
                ["p07", "p08", "p09", "p10", "p11", "p12", "p13"],
                "p14",
                "p15",
            ),
            (
                ["p00", "p01", "p02", "p03", "p04", "p14", "p15"],
                "p05",
                "p06",
            ),
        ] {
            consultations.set(0);
            let v = pass(
                &mut schedule,
                Duration::from_secs(10),
                Duration::from_secs(70) + Duration::from_millis(50),
                &|| clock(Duration::from_secs(10)),
                &slow,
            );
            assert_eq!(claimed(&v), want, "{v}");
            assert!(
                reason(&v, truncated).contains("didn't finish within 50ms"),
                "{v}"
            );
            assert!(
                reason(&v, unattempted).contains("total publication bound was spent"),
                "{v}"
            );
            assert_eq!(schedule.next.as_deref(), Some(truncated), "{v}");
        }
        // A truncated timeout in the last place keeps the cursor
        // too, with no unattempted name behind it to hide behind.
        let last_slow: ManifestResolver = Arc::new(|_, name| {
            if name == "p15" {
                std::thread::sleep(Duration::from_millis(200));
            }
            Ok(claim())
        });
        let mut schedule = ManifestSchedule::default();
        consultations.set(0);
        let v = pass(
            &mut schedule,
            Duration::from_secs(10),
            Duration::from_secs(70) + Duration::from_millis(50),
            &|| {
                let i = consultations.get();
                consultations.set(i + 1);
                if i < 15 {
                    Duration::ZERO
                } else {
                    Duration::from_secs(70)
                }
            },
            &last_slow,
        );
        assert_eq!(claimed(&v).len(), 15, "{v}");
        assert!(
            reason(&v, "p15").contains("didn't finish within 50ms"),
            "{v}"
        );
        assert_eq!(schedule.next.as_deref(), Some("p15"), "{v}");
        // A timeout under the full bound doesn't keep the cursor: a
        // genuinely wedged profile spends that bound once, and the
        // next pass starts at the name behind it.
        let mut schedule = ManifestSchedule::default();
        consultations.set(0);
        let v = pass(
            &mut schedule,
            Duration::from_millis(100),
            Duration::from_millis(100),
            &|| clock(Duration::from_millis(100)),
            &slow,
        );
        assert!(
            reason(&v, "p00").contains("didn't finish within 100ms"),
            "{v}"
        );
        assert!(
            reason(&v, "p01").contains("total publication bound was spent"),
            "{v}"
        );
        assert_eq!(schedule.next.as_deref(), Some("p01"), "{v}");
        // The producer's own error isn't a timeout, whatever it
        // says. It answers at once under a truncated bound that's
        // still generous, so only a typed timeout can pass this --
        // matching on the reason would hand it the cursor.
        let refused: ManifestResolver =
            Arc::new(|_, _| Err("manifest-timeout: the producer's own words".into()));
        let mut schedule = ManifestSchedule::default();
        consultations.set(0);
        let v = pass(
            &mut schedule,
            Duration::from_secs(20),
            Duration::from_secs(10),
            &|| clock(Duration::from_secs(10)),
            &refused,
        );
        assert!(
            reason(&v, "p00").contains("the producer's own words"),
            "{v}"
        );
        assert_eq!(schedule.next.as_deref(), Some("p01"), "{v}");
    }

    #[test]
    fn the_manifest_thread_keeps_its_cadence() {
        // The numbers relate, and each one is pinned: a check
        // inside the publish interval, a pass that fits inside it
        // too, and a reader bound several missed publications out
        // rather than one busy host away. Five minutes becoming
        // five hours breaks the relation as well as the value.
        assert_eq!(MANIFEST_CHECK_EVERY, Duration::from_secs(60));
        assert_eq!(MANIFEST_PUBLISH_EVERY, Duration::from_secs(300));
        assert_eq!(MANIFEST_PER_PROFILE, Duration::from_secs(20));
        assert_eq!(MANIFEST_TOTAL, Duration::from_secs(120));
        assert!(MANIFEST_PER_PROFILE <= MANIFEST_TOTAL);
        assert!(MANIFEST_TOTAL + MANIFEST_CHECK_EVERY < MANIFEST_PUBLISH_EVERY);
        assert!(
            (MANIFEST_PUBLISH_EVERY + MANIFEST_TOTAL + MANIFEST_CHECK_EVERY).as_secs()
                < crate::htcondor::MANIFEST_MAX_AGE_SECS
        );
        // The due decision itself, driven without sleeps: nothing
        // published, a fresh same-digest pass, each side of five
        // minutes, a config edit, and a config the check couldn't
        // read at all.
        let digest = "c".repeat(64);
        assert!(manifest_due(None, Some(&digest)));
        assert!(manifest_due(None, None));
        assert!(!manifest_due(
            Some((&digest, MANIFEST_PUBLISH_EVERY - Duration::from_secs(1))),
            Some(&digest)
        ));
        assert!(manifest_due(
            Some((&digest, MANIFEST_PUBLISH_EVERY)),
            Some(&digest)
        ));
        assert!(manifest_due(
            Some((&digest, Duration::ZERO)),
            Some(&"d".repeat(64))
        ));
        assert!(manifest_due(Some((&digest, Duration::ZERO)), None));
        // A failed write removes yesterday's fact where it can;
        // the writer seam is what makes that reachable, since a
        // directory the pass can't write is one it can't clean.
        let d = dir("manifest-cadence");
        let path = d.join("manifests.json");
        std::fs::write(&path, "old").unwrap();
        let e = write_manifest_fact(&path, b"new", &|_, _| Err("disk full".into())).unwrap_err();
        assert!(e.contains("disk full"), "{e}");
        assert!(!path.exists());
        write_manifest_fact(&path, b"new", &atomic_write).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "new");
        // Always emits means every successful cron run. A config
        // that won't load returns an error and prints nothing, so
        // the old terms stale out rather than being replaced.
        let config = d.join("worker.json");
        std::fs::write(&config, "{not json").unwrap();
        assert!(capacity_ad(&config).is_err());
    }

    #[test]
    fn a_reloaded_config_meets_the_scheduler_refusals() {
        // Startup checked `attrs` once; these configs are what an
        // operator can edit in a minute later. The resolver would
        // claim every profile, the way the reference producer
        // fingerprints shapes this wrapper refuses, so a claim
        // here would be the publisher's own doing.
        let d = dir("manifest-scheduler");
        let config = d.join("worker.json");
        let image = format!("localhost/x@sha256:{}", "a".repeat(64));
        let honest = json!({"argv": ["/guest"], "classes": ["ci"],
            "executor": {"kind": "podman", "image": image}});
        let profile =
            |executor: Value| json!({"argv": ["/guest"], "classes": ["ci"], "executor": executor});
        let calls = Arc::new(Mutex::new(Vec::<String>::new()));
        let seen = calls.clone();
        let resolver: ManifestResolver = Arc::new(move |_, name| {
            seen.lock().unwrap().push(name.into());
            Ok(ManifestAd {
                mode: "hermetic".into(),
                leased: false,
                fingerprint: "a".repeat(64),
                image_digest: "b".repeat(64),
            })
        });
        std::fs::create_dir_all(d.join("state/capacity")).unwrap();
        std::fs::write(
            d.join("state/capacity/declared.json"),
            json!({"cpu": 0, "memory": 0, "background": 0, "disk": 0, "slots": 0,
                   "background_slots": 0, "observed_secs": 1000})
            .to_string(),
        )
        .unwrap();
        let pass = |w: &Value, schedule: &mut ManifestSchedule| -> (Value, String) {
            std::fs::write(&config, w.to_string()).unwrap();
            calls.lock().unwrap().clear();
            let digest = publish_manifests_once(
                &config,
                1000,
                MANIFEST_PER_PROFILE,
                MANIFEST_TOTAL,
                &|| Duration::ZERO,
                &resolver,
                schedule,
            )
            .unwrap();
            (
                serde_json::from_str(
                    &std::fs::read_to_string(d.join("state/capacity/manifests.json")).unwrap(),
                )
                .unwrap(),
                digest,
            )
        };
        let base = |governor: bool| {
            let mut w = worker_json(&d, "ep1", "internal", false);
            w["state_dir"] = json!(d.join("state"));
            w["allowed_submitters"] = json!(["me"]);
            w["slots"] = json!(1);
            w["profiles"] = json!({"check": honest.clone(), "shape": honest.clone()});
            if governor {
                w["governor"] = json!({"profile": "devserver", "disk_quota": "ext4-image"});
            }
            w
        };
        let reason = |v: &Value, i: usize| {
            v["profiles"][i]["unavailable"]
                .as_str()
                .unwrap_or_default()
                .to_string()
        };
        // Every grant `attrs` refuses, beside an honest profile.
        // An identity and a delegated cgroup require a governor,
        // so their own name has to win for the shape while the
        // governor empties the honest neighbour outside proof.
        for (name, governor, shape, why, check_why) in [
            (
                "device",
                false,
                profile(json!({"kind": "podman", "image": image,
                    "devices": [{"path": "/dev/kvm", "access": "rw"}]})),
                "device-scheduler-unproven",
                None,
            ),
            (
                "identity",
                true,
                profile(json!({"kind": "podman", "image": image,
                    "identity": {"uid": 0, "gid": 0},
                    "capabilities": ["CHOWN", "SETGID", "SETUID"],
                    "build_mount": true, "writable_rootfs": true})),
                "identity-scheduler-unproven",
                Some("governor-scheduler-unproven"),
            ),
            (
                "build",
                false,
                profile(json!({"kind": "podman", "image": image, "build_mount": true})),
                "identity-scheduler-unproven",
                None,
            ),
            (
                "empty-mount",
                false,
                profile(json!({"kind": "podman", "image": image, "empty_mounts": ["/test"]})),
                "empty-mount-scheduler-unproven",
                None,
            ),
            (
                "delegated",
                true,
                profile(json!({"kind": "podman", "image": image, "pids": 128,
                    "delegated_cgroup": true, "seccomp": "unconfined",
                    "systempaths_unconfined": true})),
                "delegated-cgroup-scheduler-unproven",
                Some("governor-scheduler-unproven"),
            ),
            (
                "seccomp",
                false,
                profile(json!({"kind": "podman", "image": image, "seccomp": "unconfined"})),
                "seccomp-scheduler-unproven",
                None,
            ),
            (
                "unmask",
                false,
                profile(json!({"kind": "podman", "image": image, "unmask_proc": true})),
                "unmask-scheduler-unproven",
                None,
            ),
            (
                "systempaths",
                false,
                profile(json!({"kind": "podman", "image": image,
                    "systempaths_unconfined": true})),
                "systempaths-scheduler-unproven",
                None,
            ),
            (
                "wall-timeout",
                false,
                profile(json!({"kind": "podman", "image": image,
                    "limits": "wall-timeout-only"})),
                "limits-scheduler-unproven",
                None,
            ),
            (
                "cpuset",
                false,
                json!({"argv": ["/guest"], "classes": ["ci"], "cpuset": true,
                    "executor": {"kind": "podman", "image": image}}),
                "cpuset-scheduler-unproven",
                None,
            ),
        ] {
            let mut w = base(governor);
            w["profiles"]["shape"] = shape;
            let (v, digest) = pass(&w, &mut ManifestSchedule::default());
            assert!(reason(&v, 1).starts_with(why), "{name}: {v}");
            assert!(
                !calls.lock().unwrap().iter().any(|n| n == "shape"),
                "{name} reached the resolver"
            );
            let (cfg, _) = worker::load_config_hashed(&config).unwrap();
            let ad = capacity_ad_from(&cfg, &digest, 1000);
            assert!(!ad.contains("shape:hermetic"), "{name}: {ad}");
            match check_why {
                Some(why) => {
                    assert!(reason(&v, 0).starts_with(why), "{name}: {v}");
                    assert!(ad.contains("FarmManifests = \"\"\n"), "{name}: {ad}");
                }
                None => {
                    assert!(v["profiles"][0]["manifest"].is_object(), "{name}: {v}");
                    assert!(ad.contains("check:hermetic"), "{name}: {ad}");
                    assert!(ad.contains("FarmVetoed = False"), "{name}: {ad}");
                }
            }
        }
        // Config-wide shapes reach every profile: no tier, static
        // spellings the scheduler won't carry, and a governor
        // nobody proved disposable.
        let mut tierless = base(false);
        tierless.as_object_mut().unwrap().remove("data_tier");
        let mut labelled = base(false);
        labelled["labels"] = json!(["Linux"]);
        for (name, w, why) in [
            ("tierless", tierless, "data-tier-undeclared"),
            ("labelled", labelled, "backend-unsupported-label"),
            ("governed", base(true), "governor-scheduler-unproven"),
        ] {
            let (v, digest) = pass(&w, &mut ManifestSchedule::default());
            assert!(calls.lock().unwrap().is_empty(), "{name}: {v}");
            assert!(
                (0..2).all(|i| reason(&v, i).starts_with(why)),
                "{name}: {v}"
            );
            let (cfg, _) = worker::load_config_hashed(&config).unwrap();
            let ad = capacity_ad_from(&cfg, &digest, 1000);
            assert!(ad.contains("FarmManifests = \"\"\n"), "{name}: {ad}");
        }
        // The disposable governed pool keeps its claims, through
        // the cron as well: the publisher saw the proof, and the
        // cron inside the startd container doesn't re-judge a
        // governor it can't see the environment for. The node
        // still vetoes for want of a governor fact, which is a
        // different term doing its own job.
        let w = base(true);
        let (v, digest) = pass(
            &w,
            &mut ManifestSchedule {
                disposable_proof: true,
                next: None,
            },
        );
        assert!(
            (0..2).all(|i| v["profiles"][i]["manifest"].is_object()),
            "{v}"
        );
        let (cfg, _) = worker::load_config_hashed(&config).unwrap();
        let ad = capacity_ad_from(&cfg, &digest, 1000);
        assert!(ad.contains("check:hermetic"), "{ad}");
        assert!(ad.contains("FarmManifestsGoverned = True\n"), "{ad}");
        assert!(ad.contains("FarmVetoed = True"), "{ad}");
        // A direct launcher whose veto is the fact itself: the
        // pass refuses without touching the veto, and `serve`
        // refuses before ownership could clear it.
        let mut w = base(false);
        w["veto_file"] = json!(d.join("state/capacity/./manifests.json"));
        std::fs::write(&config, w.to_string()).unwrap();
        std::fs::write(d.join("state/capacity/manifests.json"), "veto").unwrap();
        let e = publish_manifests_once(
            &config,
            1000,
            MANIFEST_PER_PROFILE,
            MANIFEST_TOTAL,
            &|| Duration::ZERO,
            &resolver,
            &mut ManifestSchedule::default(),
        )
        .unwrap_err();
        assert!(e.contains("manifest-veto-collision"), "{e}");
        assert_eq!(
            std::fs::read_to_string(d.join("state/capacity/manifests.json")).unwrap(),
            "veto"
        );
        let launcher = Launcher::new(
            &config,
            "ep1",
            &d.join("launcher/launcher.sock"),
            &d.join("execute"),
            None,
        )
        .unwrap();
        let e = launcher.serve().unwrap_err();
        assert!(e.contains("manifest-veto-collision"), "{e}");
        assert_eq!(
            std::fs::read_to_string(d.join("state/capacity/manifests.json")).unwrap(),
            "veto"
        );
    }

    #[test]
    fn a_restarted_launcher_advertises_no_stale_manifest() {
        // Ownership, then the clearing, then the thread. While the
        // first pass is still resolving, the cron emits the empty
        // set over a fresh declared snapshot; a second launcher
        // that refuses the live socket erases nothing.
        let d = dir("manifest-launcher");
        let mut w = worker_json(&d, "ep1", "internal", false);
        w["state_dir"] = json!(d.join("state"));
        let config = d.join("worker.json");
        std::fs::write(&config, w.to_string()).unwrap();
        let capacity = d.join("state/capacity");
        std::fs::create_dir_all(&capacity).unwrap();
        let stale = json!({"schema": MANIFESTS_SCHEMA, "observed_secs": 1,
            "config_sha256": "c".repeat(64),
            "profiles": [{"name": "check", "manifest": {"mode": "hermetic",
                "leased": false, "fingerprint": "a".repeat(64),
                "image_digest": "b".repeat(64)}}]});
        std::fs::write(capacity.join("manifests.json"), stale.to_string()).unwrap();
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let release = Mutex::new(Some(release_rx));
        let socket = d.join("launcher/launcher.sock");
        let mut launcher =
            Launcher::new(&config, "ep1", &socket, &d.join("execute"), None).unwrap();
        launcher.manifests = Arc::new(move |_, _| {
            let _ = entered_tx.send(());
            if let Some(rx) = release.lock().unwrap().take() {
                let _ = rx.recv();
            }
            Err("image-absent: fake".into())
        });
        std::thread::spawn(move || launcher.serve().unwrap());
        entered_rx
            .recv_timeout(Duration::from_secs(60))
            .expect("the manifest thread didn't start its first pass");
        assert!(!capacity.join("manifests.json").exists());
        let ad = capacity_ad(&config).unwrap();
        assert!(ad.contains("FarmManifests = \"\"\n"), "{ad}");
        assert!(ad.contains("FarmVetoed = False"), "{ad}");
        release_tx.send(()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(60);
        while !capacity.join("manifests.json").exists() {
            assert!(Instant::now() < deadline, "no manifest fact landed");
            std::thread::sleep(Duration::from_millis(10));
        }
        let published = std::fs::read_to_string(capacity.join("manifests.json")).unwrap();
        assert!(published.contains("image-absent: fake"), "{published}");
        let second = Launcher::new(&config, "ep1", &socket, &d.join("execute"), None).unwrap();
        let e = second.serve().unwrap_err();
        assert!(e.contains("launcher-live"), "{e}");
        assert_eq!(
            std::fs::read_to_string(capacity.join("manifests.json")).unwrap(),
            published
        );
    }

    #[test]
    fn reclaim_grows_the_prefix_for_the_host_reserve() {
        // Two soak jobs of 100 raw each count 50 accounted at a factor
        // of 4000. A 60-byte job against a 100-byte base needs one gone
        // for admission, but 130 bytes above reserve leaves only 30
        // beside the survivor, so the honest answer is both.
        let bounds = governor::AdmissionBounds {
            band_cpu: 8000,
            band_memory: 100,
            static_cpu: 8000,
            static_memory: 100,
            disk: 1_000_000,
            slots: 4,
            soak_cap: Some(100),
            reserve_bytes: 0,
            foreground_cpu_milli: 1000,
            foreground_memory_milli: 1000,
            background_memory_milli: 4000,
            background_concurrency: 4,
        };
        let mut running = BTreeMap::new();
        for n in ["a", "b"] {
            running.insert(
                PathBuf::from(n),
                Declared {
                    memory: 100,
                    class: "batch".into(),
                    background: true,
                    ..Declared::default()
                },
            );
        }
        let used = governor::DeclaredWork {
            soak_memory: 50,
            soak_slots: 2,
            ..Default::default()
        };
        let want = Declared {
            millicores: 1000,
            memory: 60,
            class: "ci".into(),
            ..Declared::default()
        };
        let both = select_victims(&running, &bounds, used, &want, |kept| kept + 60 <= 130);
        assert_eq!(both.map(|v| v.len()), Some(2));
        // Room above reserve for the survivor, and the prefix stays
        // shortest; no room even empty, and nothing is selected.
        let one = select_victims(&running, &bounds, used, &want, |kept| kept + 60 <= 200);
        assert_eq!(one.map(|v| v.len()), Some(1));
        assert!(select_victims(&running, &bounds, used, &want, |kept| kept + 60 <= 50).is_none());
    }

    fn envelope(scratch: &Path, id: &str, cpus: u64, memory: u64) {
        envelope_class(scratch, id, cpus, memory, "ci")
    }
    fn envelope_class(scratch: &Path, id: &str, cpus: u64, memory: u64, class: &str) {
        std::fs::create_dir_all(scratch).unwrap();
        std::fs::write(scratch.join(".job.ad"), "NumJobStarts = 0\n").unwrap();
        let job = json!({"schema": JOB_SCHEMA, "id": id, "sequence": 1,
            "submitter": "me", "body_sha256": "c".repeat(64),
            "spec": {"idempotency_key": id, "label": id, "class": class,
                "profile": "check", "input": {"kind": "none"},
                "resources": {"cpus": cpus, "memory_bytes": memory,
                              "disk_bytes": 1000, "exclusive": false},
                "requirements": [], "timeout_secs": 30, "max_attempts": 2,
                "outputs": ["out.txt"], "classification": "internal-only"},
            "state": "queued", "submitted_ms": 1, "updated_ms": 1,
            "attempts": [], "cancel_requested": false, "log_bytes": 0,
            "log_truncated": false, "artifacts": [], "missing_outputs": [],
            "stale_rejections": [], "result_reason": null, "exit_code": null,
            "progress": null});
        std::fs::write(
            scratch.join("farmd-job.json"),
            json!({"schema": "farmd/htcondor-transfer/v1", "job": job,
                   "log_cap_bytes": 1048576, "upload_quota_bytes": 1048576,
                   "upload_quota_files": 8})
            .to_string(),
        )
        .unwrap();
    }

    fn envelope_profile(
        scratch: &Path,
        id: &str,
        cpus: u64,
        memory: u64,
        class: &str,
        profile: &str,
    ) {
        envelope_class(scratch, id, cpus, memory, class);
        let path = scratch.join("farmd-job.json");
        let mut v: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        v["job"]["spec"]["profile"] = json!(profile);
        std::fs::write(&path, v.to_string()).unwrap();
    }

    fn ask(socket: &Path, scratch: &Path) -> Value {
        let mut s = std::os::unix::net::UnixStream::connect(socket).unwrap();
        s.write_all(format!("{}\n", json!({"cwd": scratch})).as_bytes())
            .unwrap();
        let mut b = Vec::new();
        s.read_to_end(&mut b).unwrap();
        serde_json::from_slice(&b).unwrap()
    }

    #[test]
    fn a_pinned_mismatch_displaces_nothing() {
        use std::os::unix::fs::PermissionsExt;
        // The launcher's half of #3146, with the manifest thread's
        // resolver seam standing in for the runtime and a background
        // victim already in state. The mismatched candidate is the
        // case; the matching one beside it is what makes the fixture
        // able to fail, since it really does mark that victim.
        let d = dir("manifest-launcher-pinned-mismatch");
        let root = d.join("execute");
        std::fs::create_dir_all(&root).unwrap();
        let mut w = worker_json(&d, "ep1", "internal", false);
        w["state_dir"] = json!(d.join("state"));
        let config = d.join("worker.json");
        std::fs::write(&config, w.to_string()).unwrap();
        let worker = std::fs::read_to_string(&config).unwrap();
        let stub = d.join("stub");
        std::fs::write(
            &stub,
            "#!/bin/sh\n: > started\necho '{\"reason\":\"stub ran\"}' > farmd-result.json\n: > farmd-upload.bin; echo ran > farmd-job.log\nexit 0\n",
        )
        .unwrap();
        std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
        let socket = d.join("launcher/launcher.sock");
        let mut launcher = Launcher::new(&config, "ep1", &socket, &root, None).unwrap();
        launcher.program = stub;
        // This fixture calls `launch` directly, so no sweep is
        // coming: seed the warm verdict the sweep would have left,
        // or the readiness gate sits out its startup bound.
        launcher
            .readiness
            .first_sweep_done
            .store(true, std::sync::atomic::Ordering::SeqCst);
        {
            let cfg = worker::load_config(&config).unwrap();
            std::fs::create_dir_all(cfg.state_dir.join("capacity")).unwrap();
            std::fs::write(
                cfg.state_dir.join("capacity/readiness.json"),
                json!({"profiles": {"check": {
                    "key": cfg.profiles["check"].executor.image_probe_key(),
                    "reason": null, "observed_secs": crate::now_ms() / 1000}}})
                .to_string(),
            )
            .unwrap();
        }
        let proved = json!({"mode": "hermetic", "leased": false,
            "fingerprint": "a".repeat(64), "image_digest": "b".repeat(64)});
        let claim: ManifestAd = serde_json::from_value(proved.clone()).unwrap();
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = calls.clone();
        launcher.manifests = Arc::new(move |_, _| {
            counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(claim.clone())
        });
        let reclaim = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let bg = root.join("bg");
        let state = Mutex::new(BTreeMap::from([(
            bg.clone(),
            Declared {
                memory: 17179869184,
                class: "batch".into(),
                background: true,
                reclaim: reclaim.clone(),
                ..Declared::default()
            },
        )]));
        let ask = |scratch: &Path| {
            let (mut server, mut client) = std::os::unix::net::UnixStream::pair().unwrap();
            client
                .write_all(format!("{}\n", json!({"cwd": scratch})).as_bytes())
                .unwrap();
            let out = launcher.launch(&mut server, &root, &state);
            drop(client);
            out
        };
        let pinned = |scratch: &Path, id: &str, pin: &Value| {
            envelope(scratch, id, 2, 1 << 30);
            let mut transfer: Value = serde_json::from_str(
                &std::fs::read_to_string(scratch.join("farmd-job.json")).unwrap(),
            )
            .unwrap();
            transfer["expected_manifest_claim"] = pin.clone();
            std::fs::write(scratch.join("farmd-job.json"), transfer.to_string()).unwrap();
        };
        let result = |scratch: &Path| -> Value {
            serde_json::from_str(
                &std::fs::read_to_string(scratch.join("farmd-result.json")).unwrap(),
            )
            .unwrap()
        };
        let stale = json!({"mode": "hermetic", "leased": false,
            "fingerprint": "c".repeat(64), "image_digest": "d".repeat(64)});

        // The candidate fits only once the background work leaves,
        // and it already disagrees: a typed giveback at exit 0, no
        // victim marked, no declaration, and the wrapper never ran.
        let mismatch = root.join("mismatch");
        pinned(&mismatch, "job-000001", &stale);
        let (rc, _, why, job) = ask(&mismatch);
        assert_eq!(rc, 0, "{why}");
        assert_eq!(job, "job-000001");
        assert!(
            why.starts_with("manifest-claim-mismatch: expected check:"),
            "{why}"
        );
        let r = result(&mismatch);
        assert_eq!(r["outcome"], "could_not_run", "{r}");
        assert_eq!(r["giveback"]["kind"], "manifest_claim_mismatch", "{r}");
        assert_eq!(r["giveback"]["observed"], proved, "{r}");
        assert!(r.get("timings").is_none(), "setup never ran: {r}");
        assert!(
            !reclaim.load(std::sync::atomic::Ordering::SeqCst),
            "background work was reclaimed for a stale claim"
        );
        assert_eq!(state.lock().unwrap().len(), 1, "a declaration stood");
        assert!(!mismatch.join("started").exists());

        // The control: the same shape pinned to the claim this box
        // proves marks the victim, then runs once the victim's
        // envelope leaves the way a finished reclaim would leave it.
        let matching = root.join("matching");
        pinned(&matching, "job-000002", &proved);
        std::thread::scope(|scope| {
            let running = scope.spawn(|| ask(&matching));
            for _ in 0..6000 {
                if reclaim.load(std::sync::atomic::Ordering::SeqCst) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            assert!(
                reclaim.load(std::sync::atomic::Ordering::SeqCst),
                "the control never displaced anything, so the case above proves nothing"
            );
            state.lock().unwrap().remove(&bg);
            let (rc, _, why, _) = running.join().unwrap();
            assert_eq!(rc, 0, "{why}");
        });
        assert!(matching.join("started").exists());
        assert!(state.lock().unwrap().is_empty());

        // An unpinned job resolves nothing, a deleted profile and a
        // config that won't load take the attempt back here rather
        // than in the wrapper, and custody in doubt keeps the
        // ordinary flow so its envelope stays in state.
        let before = calls.load(std::sync::atomic::Ordering::SeqCst);
        let dark = root.join("dark");
        envelope(&dark, "job-000003", 2, 1 << 30);
        assert_eq!(ask(&dark).0, 0);
        assert!(dark.join("started").exists());
        assert_eq!(
            calls.load(std::sync::atomic::Ordering::SeqCst),
            before,
            "ordinary work paid a runtime call"
        );

        let absent = root.join("absent");
        pinned(&absent, "job-000004", &stale);
        let mut transfer: Value =
            serde_json::from_str(&std::fs::read_to_string(absent.join("farmd-job.json")).unwrap())
                .unwrap();
        transfer["job"]["spec"]["profile"] = json!("gone");
        std::fs::write(absent.join("farmd-job.json"), transfer.to_string()).unwrap();
        let (rc, _, why, _) = ask(&absent);
        assert_eq!(rc, 0, "{why}");
        assert!(why.contains("profile-absent: gone"), "{why}");
        assert!(result(&absent)["giveback"].get("observed").is_none());
        assert!(!absent.join("started").exists());

        let torn = root.join("torn");
        pinned(&torn, "job-000005", &stale);
        std::fs::write(&config, "{torn").unwrap();
        let (rc, _, why, _) = ask(&torn);
        std::fs::write(&config, &worker).unwrap();
        assert_eq!(rc, 0, "{why}");
        assert!(why.contains("the worker config won't load:"), "{why}");
        assert_eq!(result(&torn)["giveback"]["kind"], "manifest_claim_mismatch");
        assert!(!torn.join("started").exists());

        let held = root.join("held");
        pinned(&held, "job-000006", &stale);
        std::fs::create_dir_all(held.join("farmd-attempt")).unwrap();
        std::fs::write(held.join("farmd-attempt/container.json"), "{}").unwrap();
        assert_eq!(ask(&held).0, 0);
        assert!(held.join("started").exists(), "custody lost its flow");
        assert!(
            state
                .lock()
                .unwrap()
                .contains_key(&held.canonicalize().unwrap()),
            "the held envelope left state"
        );

        // A client that went away during the probe gets no launcher
        // giveback: the caller still owes its vacated refusal.
        let (server, client) = std::os::unix::net::UnixStream::pair().unwrap();
        drop(client);
        assert!(manifest_refusal(
            &dark,
            "ep1",
            &d.join("risk-none"),
            &server,
            "job-000003",
            &state,
            Some((
                crate::htcondor::Giveback {
                    kind: crate::htcondor::GivebackKind::ManifestClaimMismatch,
                    observed: None,
                },
                "manifest-claim-mismatch: x".into()
            ))
        )
        .is_none());
    }

    #[test]
    fn a_pinned_cold_digest_gives_back_at_either_readiness_gate() {
        use std::os::unix::fs::PermissionsExt;
        // Readiness and the giveback against each other, which the
        // original stack couldn't test because readiness hadn't
        // landed. The resolver flips cold behind a flag and the
        // readiness file is seeded by hand, since this fixture
        // calls `launch` directly and no sweep is coming.
        let d = dir("manifest-readiness-giveback");
        let root = d.join("execute");
        std::fs::create_dir_all(&root).unwrap();
        let mut w = worker_json(&d, "ep1", "internal", false);
        w["state_dir"] = json!(d.join("state"));
        let config = d.join("worker.json");
        std::fs::write(&config, w.to_string()).unwrap();
        let stub = d.join("stub");
        std::fs::write(
            &stub,
            "#!/bin/sh\n: > started\necho '{\"reason\":\"stub ran\"}' > farmd-result.json\n: > farmd-upload.bin; echo ran > farmd-job.log\nexit 0\n",
        )
        .unwrap();
        std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
        let socket = d.join("launcher/launcher.sock");
        let mut launcher = Launcher::new(&config, "ep1", &socket, &root, None).unwrap();
        launcher.program = stub;
        launcher
            .readiness
            .first_sweep_done
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let cfg = worker::load_config(&config).unwrap();
        let seed = |reason: Value| {
            std::fs::create_dir_all(cfg.state_dir.join("capacity")).unwrap();
            std::fs::write(
                cfg.state_dir.join("capacity/readiness.json"),
                json!({"profiles": {"check": {
                    "key": cfg.profiles["check"].executor.image_probe_key(),
                    "reason": reason, "observed_secs": crate::now_ms() / 1000}}})
                .to_string(),
            )
            .unwrap();
        };
        let proved = json!({"mode": "hermetic", "leased": false,
            "fingerprint": "a".repeat(64), "image_digest": "b".repeat(64)});
        let claim: ManifestAd = serde_json::from_value(proved.clone()).unwrap();
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let cold = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let blocked = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let entered = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let release = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (counted, flipped) = (calls.clone(), cold.clone());
        let (hold, inside, let_go) = (blocked.clone(), entered.clone(), release.clone());
        launcher.manifests = Arc::new(move |_, _| {
            counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if hold.load(std::sync::atomic::Ordering::SeqCst) {
                inside.store(true, std::sync::atomic::Ordering::SeqCst);
                while !let_go.load(std::sync::atomic::Ordering::SeqCst) {
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
            if flipped.load(std::sync::atomic::Ordering::SeqCst) {
                Err("image-absent: fixture".into())
            } else {
                Ok(claim.clone())
            }
        });
        let reclaim = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let bg = root.join("bg");
        let state = Mutex::new(BTreeMap::from([(
            bg,
            Declared {
                memory: 17179869184,
                class: "batch".into(),
                background: true,
                reclaim: reclaim.clone(),
                ..Declared::default()
            },
        )]));
        let ask = |scratch: &Path| {
            let (mut server, mut client) = std::os::unix::net::UnixStream::pair().unwrap();
            client
                .write_all(format!("{}\n", json!({"cwd": scratch})).as_bytes())
                .unwrap();
            let out = launcher.launch(&mut server, &root, &state);
            drop(client);
            out
        };
        let pinned = |scratch: &Path, id: &str| {
            envelope(scratch, id, 2, 1 << 30);
            let mut transfer: Value = serde_json::from_str(
                &std::fs::read_to_string(scratch.join("farmd-job.json")).unwrap(),
            )
            .unwrap();
            transfer["expected_manifest_claim"] = proved.clone();
            std::fs::write(scratch.join("farmd-job.json"), transfer.to_string()).unwrap();
        };
        let result = |scratch: &Path| -> Value {
            serde_json::from_str(
                &std::fs::read_to_string(scratch.join("farmd-result.json")).unwrap(),
            )
            .unwrap()
        };

        // Pinned and already cold at the first gate: a typed
        // giveback, and nothing displaced for it.
        seed(json!("image-absent"));
        let first = root.join("pinned-cold");
        pinned(&first, "job-000001");
        let (rc, _, why, _) = ask(&first);
        assert_eq!(rc, 0, "{why}");
        let r = result(&first);
        assert_eq!(r["giveback"]["kind"], "manifest_claim_mismatch", "{r}");
        assert!(r["giveback"].get("observed").is_none(), "{r}");
        assert!(r.get("timings").is_none(), "setup never ran: {r}");
        assert!(!reclaim.load(std::sync::atomic::Ordering::SeqCst));
        assert_eq!(state.lock().unwrap().len(), 1, "a declaration stood");
        assert!(!first.join("started").exists());
        let risks: Vec<_> = std::fs::read_dir(socket.parent().unwrap())
            .map(|e| {
                e.filter_map(|e| e.ok())
                    .filter(|e| e.file_name().to_string_lossy().starts_with("risk-"))
                    .collect()
            })
            .unwrap_or_default();
        assert!(risks.is_empty(), "a risk file stood for a giveback");

        // The same cold shape without a pin is today's refusal
        // exactly, and it pays no resolver call.
        let before = calls.load(std::sync::atomic::Ordering::SeqCst);
        let plain = root.join("unpinned-cold");
        envelope(&plain, "job-000002", 2, 1 << 30);
        let (rc, _, why, _) = ask(&plain);
        assert_eq!(rc, 75, "{why}");
        assert!(why.starts_with("image-absent: profile check"), "{why}");
        assert!(result(&plain).get("giveback").is_none());
        assert_eq!(
            calls.load(std::sync::atomic::Ordering::SeqCst),
            before,
            "ordinary work paid a runtime call"
        );
        assert!(!reclaim.load(std::sync::atomic::Ordering::SeqCst));

        // Warm and pinned, held in the admission wait by the
        // victim, and the digest closes once a wait pass has really
        // run -- the reclaim flag is what proves the pass, so this
        // can't pass by refusing at the first gate instead. The
        // victim stays marked, honestly, since a giveback can't
        // unmark work a pass already reclaimed.
        seed(Value::Null);
        cold.store(false, std::sync::atomic::Ordering::SeqCst);
        let closing = root.join("closing");
        pinned(&closing, "job-000003");
        let out = std::thread::scope(|scope| {
            let running = scope.spawn(|| ask(&closing));
            for _ in 0..6000 {
                if reclaim.load(std::sync::atomic::Ordering::SeqCst) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            assert!(
                reclaim.load(std::sync::atomic::Ordering::SeqCst),
                "no wait pass marked the victim, so the wait gate proves nothing"
            );
            seed(json!("image-absent"));
            cold.store(true, std::sync::atomic::Ordering::SeqCst);
            running.join().unwrap()
        });
        assert_eq!(out.0, 0, "{}", out.2);
        let r = result(&closing);
        assert_eq!(r["giveback"]["kind"], "manifest_claim_mismatch", "{r}");
        assert!(r["giveback"].get("observed").is_none(), "{r}");
        assert!(!closing.join("started").exists());
        assert!(
            reclaim.load(std::sync::atomic::Ordering::SeqCst),
            "the victim a pass already reclaimed stays marked"
        );
        assert_eq!(state.lock().unwrap().len(), 1, "only the victim stands");

        // The resolver is a runtime probe, and another arrival can
        // declare the same scratch while it's out. Block it, declare
        // the scratch with a sentinel where a result would land, and
        // the recheck under the state lock answers duplicate without
        // writing into the live attempt.
        let raced = root.join("raced");
        pinned(&raced, "job-000004");
        blocked.store(true, std::sync::atomic::Ordering::SeqCst);
        let out = std::thread::scope(|scope| {
            let running = scope.spawn(|| ask(&raced));
            for _ in 0..6000 {
                if entered.load(std::sync::atomic::Ordering::SeqCst) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(
                entered.load(std::sync::atomic::Ordering::SeqCst),
                "the resolver never blocked, so the race proves nothing"
            );
            std::fs::write(raced.join("farmd-result.json"), "live attempt\n").unwrap();
            state
                .lock()
                .unwrap()
                .insert(raced.canonicalize().unwrap(), Declared::default());
            release.store(true, std::sync::atomic::Ordering::SeqCst);
            running.join().unwrap()
        });
        assert_eq!(out.0, 97, "{}", out.2);
        assert!(out.2.starts_with("launcher-duplicate:"), "{}", out.2);
        assert_eq!(
            std::fs::read_to_string(raced.join("farmd-result.json")).unwrap(),
            "live attempt\n",
            "the giveback wrote into a declared scratch"
        );
        assert!(!raced.join("started").exists());

        // The same guard without a probe or a clock in it. A torn
        // transfer refuses before admission even judges the job, so
        // declaring the scratch first is the whole setup: the
        // refusal answers duplicate and leaves the live result,
        // while the undeclared control beside it writes its refusal. Without the control this could pass by writing
        // nothing anywhere.
        blocked.store(false, std::sync::atomic::Ordering::SeqCst);
        let torn = |name: &str, id: &str| {
            let scratch = root.join(name);
            envelope(&scratch, id, 2, 1 << 30);
            std::fs::write(scratch.join("farmd-job.json"), "{torn").unwrap();
            scratch
        };
        let declared = torn("declared-torn", "job-000005");
        std::fs::write(declared.join("farmd-result.json"), "live attempt\n").unwrap();
        state
            .lock()
            .unwrap()
            .insert(declared.canonicalize().unwrap(), Declared::default());
        let (rc, _, why, _) = ask(&declared);
        assert_eq!(rc, 97, "{why}");
        assert!(why.starts_with("launcher-duplicate:"), "{why}");
        assert_eq!(
            std::fs::read_to_string(declared.join("farmd-result.json")).unwrap(),
            "live attempt\n",
            "a pre-declaration refusal wrote into a declared scratch"
        );
        let control = torn("undeclared-torn", "job-000006");
        let (rc, _, why, _) = ask(&control);
        // A torn transfer names no job, so the refusal is the log
        // and the explicit nothing-spawned marker at 1.
        assert_eq!(rc, 1, "{why}");
        assert!(
            std::fs::read_to_string(control.join("farmd-job.log"))
                .unwrap()
                .contains(&why),
            "the control wrote nothing"
        );
        assert!(control.join("farmd-nothing-spawned").exists());
    }

    #[test]
    fn the_launcher_bounds_what_actually_runs_here() {
        use std::os::unix::fs::PermissionsExt;
        let d = dir("launcher");
        let root = d.join("execute");
        std::fs::create_dir_all(&root).unwrap();
        let mut w = worker_json(&d, "ep1", "internal", false);
        w["slots"] = json!(2);
        // A warm fake store in a state directory this test owns:
        // the sweep probes at startup and the gate judges its
        // verdict, and neither owes the host's real store a call.
        w["state_dir"] = json!(d.join("state"));
        w["profiles"]["check"]["executor"]["binary"] = json!(fake_podman(&d).to_string_lossy());
        let config = d.join("worker.json");
        std::fs::write(&config, w.to_string()).unwrap();
        // A stub wrapper: slow scratches hold their declaration by
        // waiting for a release file, so the quota cases below judge
        // state rather than a clock.
        let stub = d.join("stub");
        std::fs::write(
            &stub,
            "#!/bin/sh\nif [ -e slow ]; then : > started; while [ ! -e release ]; do sleep 0.05; done; fi\necho '{\"reason\":\"stub ran\"}' > farmd-result.json; : > farmd-upload.bin; echo ran > farmd-job.log\nexit 0\n",
        )
        .unwrap();
        std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
        let socket = d.join("launcher/launcher.sock");
        let mut launcher = Launcher::new(
            &config,
            "ep1",
            &socket,
            &root,
            Some(&d.join("launcher.jsonl")),
        )
        .unwrap();
        launcher.program = stub;
        // No real runtime in a fixture: the manifest thread resolves
        // through this, the way launches run the stub above.
        launcher.manifests = Arc::new(|_, _| Err("image-absent: fixture".into()));
        std::thread::spawn(move || launcher.serve().unwrap());
        for _ in 0..200 {
            if socket.exists() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        // Outside the root, and the root itself, are nobody's attempt.
        assert_eq!(ask(&socket, &d)["rc"], 97);
        assert_eq!(ask(&socket, &root)["rc"], 97);
        // One slow job declaring six of eight CPUs.
        let slow = root.join("a");
        envelope(&slow, "job-000001", 6, 1 << 30);
        std::fs::write(slow.join("slow"), "").unwrap();
        let (sock, s2) = (socket.clone(), slow.clone());
        let running = std::thread::spawn(move || ask(&sock, &s2));
        for _ in 0..400 {
            if slow.join("started").exists() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(slow.join("started").exists());
        // The same scratch again, and work that leaves the envelope,
        // both answer could_not_run with the three declared files.
        let dup = ask(&socket, &slow);
        assert_eq!(dup["rc"], 97, "{dup}");
        assert!(
            !slow.join("farmd-result.json").exists(),
            "a duplicate wrote into a live scratch"
        );
        assert!(dup["err"].as_str().unwrap().contains("launcher-duplicate"));
        let big = root.join("b");
        envelope(&big, "job-000002", 4, 1 << 30);
        let over = ask(&socket, &big);
        assert_eq!(over["rc"], 75, "{over}");
        assert!(over["err"].as_str().unwrap().contains("launcher-quota"));
        let result: Value =
            serde_json::from_str(&std::fs::read_to_string(big.join("farmd-result.json")).unwrap())
                .unwrap();
        assert_eq!(result["outcome"], "could_not_run");
        assert_eq!(result["job_id"], "job-000002");
        assert_eq!(result["generation"], 1);
        assert!(big.join("farmd-upload.bin").exists());
        // Work that fits beside it runs.
        let small = root.join("c");
        envelope(&small, "job-000003", 2, 1 << 30);
        assert_eq!(ask(&socket, &small)["rc"], 0);
        std::fs::write(slow.join("release"), "").unwrap();
        assert_eq!(running.join().unwrap()["rc"], 0);
        // Every launch recorded, with no path in the record.
        let log = std::fs::read_to_string(d.join("launcher.jsonl")).unwrap();
        assert_eq!(log.lines().count(), 6, "{log}");
        assert!(!log.contains(&d.display().to_string()), "{log}");
        assert!(log.contains("job-000002"), "{log}");
        // A primary job behind backfill waits out the window.
        let bg = root.join("bg");
        envelope_class(&bg, "job-000006", 6, 1 << 30, "backfill");
        std::fs::write(bg.join("slow"), "").unwrap();
        let (sock, b2) = (socket.clone(), bg.clone());
        let bg_t = std::thread::spawn(move || ask(&sock, &b2));
        for _ in 0..400 {
            if bg.join("started").exists() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let prim = root.join("prim");
        envelope(&prim, "job-000007", 4, 1 << 30);
        let (sock, p2) = (socket.clone(), prim.clone());
        let prim_t = std::thread::spawn(move || ask(&sock, &p2));
        std::thread::sleep(Duration::from_millis(300));
        std::fs::write(bg.join("release"), "").unwrap();
        assert_eq!(bg_t.join().unwrap()["rc"], 0);
        assert_eq!(
            prim_t.join().unwrap()["rc"],
            0,
            "primary refused instead of waiting"
        );
        // Eviction: the client dies mid-attempt, and the wrapper
        // group stops with it rather than running to its timeout.
        let gone = root.join("d");
        envelope(&gone, "job-000004", 2, 1 << 30);
        std::fs::write(gone.join("slow"), "").unwrap();
        let mut client = std::os::unix::net::UnixStream::connect(&socket).unwrap();
        client
            .write_all(format!("{}\n", json!({"cwd": gone})).as_bytes())
            .unwrap();
        for _ in 0..400 {
            if gone.join("started").exists() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(gone.join("started").exists());
        drop(client);
        for _ in 0..600 {
            if gone.join("farmd-result.json").exists() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let r: Value =
            serde_json::from_str(&std::fs::read_to_string(gone.join("farmd-result.json")).unwrap())
                .unwrap();
        assert_eq!(r["outcome"], "could_not_run", "{r}");
        assert!(
            r["reason"].as_str().unwrap().contains("launcher-evicted"),
            "{r}"
        );
        // The slot came back with the container.
        let again = root.join("e");
        envelope(&again, "job-000005", 2, 1 << 30);
        assert_eq!(ask(&socket, &again)["rc"], 0);
        // Immediate close: nothing spawned, so nothing holds.
        let early = root.join("early");
        envelope(&early, "job-000008", 2, 1 << 30);
        std::fs::write(early.join("slow"), "").unwrap();
        let mut c = std::os::unix::net::UnixStream::connect(&socket).unwrap();
        c.write_all(format!("{}\n", json!({"cwd": early})).as_bytes())
            .unwrap();
        drop(c);
        std::thread::sleep(Duration::from_millis(500));
        let next = root.join("next");
        envelope(&next, "job-000009", 2, 1 << 30);
        assert_eq!(ask(&socket, &next)["rc"], 0);
        // A retained container record holds, marker or no marker.
        let held = root.join("held");
        envelope(&held, "job-000010", 6, 1 << 30);
        std::fs::create_dir_all(held.join("farmd-attempt")).unwrap();
        std::fs::write(held.join("farmd-attempt/container.json"), "{}").unwrap();
        std::fs::write(held.join("farmd-nothing-spawned"), "").unwrap();
        assert_eq!(ask(&socket, &held)["rc"], 0);
        let squeezed = root.join("squeezed");
        envelope(&squeezed, "job-000011", 6, 1 << 30);
        let r = ask(&socket, &squeezed);
        assert_eq!(r["rc"], 75, "{r}");
    }
    #[test]
    fn the_gate_judges_each_verdict_by_name_and_learns_only_probe_errors() {
        let d = dir("readiness-gate");
        let fake = fake_podman(&d);
        let podman = |digest: &str| {
            json!({"argv": ["/guest"], "classes": ["ci"],
                "executor": {"kind": "podman", "binary": fake.to_string_lossy(),
                    "image": format!("localhost/x@sha256:{}", digest.repeat(64))}})
        };
        let mut wv = worker_json(&d, "ep1", "internal", false);
        wv["state_dir"] = json!(d.join("state"));
        wv["profiles"] =
            json!({"check": podman("a"), "other": podman("b"), "sibling": podman("a")});
        let w: WorkerConfig = serde_json::from_value(wv).unwrap();
        let launcher = Launcher::new(
            &d.join("worker.json"),
            "ep1",
            &d.join("l.sock"),
            &d.join("execute"),
            None,
        )
        .unwrap();
        // No sweep is coming in this test, so an unprobed profile
        // refuses at once instead of waiting out the startup bound.
        launcher
            .readiness
            .first_sweep_done
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let (stream, _peer) = std::os::unix::net::UnixStream::pair().unwrap();
        let judge = |name: &str| launcher.judge_readiness(&w, name, &w.profiles[name], &stream);
        let now = crate::now_ms() / 1000;
        let write = |profiles: Value| {
            std::fs::create_dir_all(w.state_dir.join("capacity")).unwrap();
            std::fs::write(
                w.state_dir.join("capacity/readiness.json"),
                json!({"profiles": profiles}).to_string(),
            )
            .unwrap();
        };
        let entry = |name: &str, reason: Value, at: u64| {
            json!({"key": w.profiles[name].executor.image_probe_key(),
                   "reason": reason, "observed_secs": at})
        };
        // Every refusal by its own name, from the latest file each
        // time: nothing caches a verdict between admissions.
        assert!(judge("check")
            .unwrap_err()
            .starts_with("readiness-unavailable:"));
        for (profiles, code) in [
            (json!({}), "readiness-missing"),
            (
                json!({"check": entry("check", Value::Null, now - 181)}),
                "readiness-stale",
            ),
            (
                json!({"check": entry("check", Value::Null, now + 3600)}),
                "readiness-future",
            ),
            (
                json!({"check": {"key": "c".repeat(64), "reason": null,
                                 "observed_secs": now}}),
                "readiness-key-mismatch",
            ),
            (
                json!({"check": entry("check", json!("image-absent"), now)}),
                "image-absent",
            ),
        ] {
            write(profiles);
            let why = judge("check").unwrap_err();
            assert!(why.starts_with(&format!("{code}: profile check")), "{why}");
        }
        // A stale neighbour doesn't close a warm profile here
        // either, which is the gate's half of per-profile dating.
        write(json!({
            "check": entry("check", Value::Null, now),
            "other": entry("other", Value::Null, now - 9000),
            "sibling": entry("sibling", Value::Null, now)}));
        assert!(judge("check").is_ok());
        assert!(judge("other").unwrap_err().starts_with("readiness-stale:"));

        // Corrections learn only what a probe could have said,
        // about this attempt. A rootful socket isn't a fact about
        // the digest, and an earlier generation's result isn't
        // this job's preflight.
        let scratch = d.join("execute/a");
        envelope(&scratch, "job-000001", 1, 1 << 30);
        let transfer = crate::htcondor::read_transfer(&scratch).unwrap();
        let correct = |outcome: &str, generation: u64, reason: &str| {
            std::fs::write(
                scratch.join("farmd-result.json"),
                json!({"outcome": outcome, "job_id": "job-000001",
                       "generation": generation, "reason": reason})
                .to_string(),
            )
            .unwrap();
            correct_readiness_from_result(
                &w,
                &launcher.readiness,
                &transfer,
                &w.profiles["check"],
                &scratch,
                1,
            );
        };
        correct(
            "could_not_run",
            1,
            "runtime-rootful: podman is not rootless",
        );
        correct("could_not_run", 2, "image-absent: an earlier start");
        correct("succeeded", 1, "image-absent: shaped like one, wasn't one");
        assert!(
            judge("check").is_ok(),
            "a non-probe result corrected the file"
        );
        correct("could_not_run", 1, "runtime-timeout: podman Some(\"info\")");
        let file = read_readiness(&w).unwrap();
        for name in ["check", "sibling"] {
            assert_eq!(
                file.profiles[name].reason.as_deref(),
                Some("runtime-timeout")
            );
            assert!(file.profiles[name].observed_secs >= now);
        }
        assert_eq!(
            file.profiles["other"].observed_secs,
            now - 9000,
            "a different digest kept its own verdict"
        );
        assert!(judge("sibling")
            .unwrap_err()
            .starts_with("runtime-timeout:"));
    }

    #[test]
    fn a_cold_job_displaces_nothing_and_a_correction_closes_the_digest() {
        use std::os::unix::fs::PermissionsExt;
        let d = dir("launcher-readiness");
        let root = d.join("execute");
        std::fs::create_dir_all(&root).unwrap();
        let fake = fake_podman(&d);
        // The warm digest's first probe waits for this test, and
        // the cold one is absent from the start.
        std::fs::write(d.join(format!("hold-{}", "a".repeat(64))), "").unwrap();
        std::fs::write(d.join(format!("cold-{}", "b".repeat(64))), "").unwrap();
        let podman = |digest: &str, classes: Value| {
            json!({"argv": ["/guest"], "classes": classes,
                "executor": {"kind": "podman", "binary": fake.to_string_lossy(),
                    "image": format!("localhost/x@sha256:{}", digest.repeat(64))}})
        };
        let mut w = worker_json(&d, "ep1", "internal", false);
        w["slots"] = json!(2);
        w["state_dir"] = json!(d.join("state"));
        w["profiles"] = json!({
            "check": podman("a", json!(["ci", "backfill"])),
            "cold": podman("b", json!(["ci"])),
            "sibling": podman("a", json!(["ci"]))});
        let config = d.join("worker.json");
        std::fs::write(&config, w.to_string()).unwrap();
        // The stub marks every scratch it runs in, holds slow ones,
        // and can answer one attempt the way a wrapper whose
        // preflight found the digest gone does -- closing the fake
        // store as it goes, so a sweep landing right after agrees
        // with the correction instead of racing it warm.
        let stub = d.join("stub");
        std::fs::write(
            &stub,
            format!(
                "#!/bin/sh\n: > wrapper-ran\n\
                 if [ -e slow ]; then : > started; while [ ! -e release ]; do sleep 0.05; done; fi\n\
                 if [ -e cold-result ]; then : > {}/cold-{}; cat cold-result > farmd-result.json; : > farmd-upload.bin; echo cold > farmd-job.log; exit 75; fi\n\
                 echo '{{\"reason\":\"stub ran\"}}' > farmd-result.json; : > farmd-upload.bin; echo ran > farmd-job.log\n",
                d.display(),
                "a".repeat(64)
            ),
        )
        .unwrap();
        std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
        let socket = d.join("launcher/launcher.sock");
        let mut launcher = Launcher::new(&config, "ep1", &socket, &root, None).unwrap();
        launcher.program = stub;
        std::thread::spawn(move || launcher.serve().unwrap());
        let wait = |path: &Path| {
            for _ in 0..1000 {
                if path.exists() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            panic!("{} never appeared", path.display());
        };
        wait(&socket);
        wait(&d.join(format!("probed-{}", "a".repeat(64))));
        // A warm job during the first sweep waits for its own
        // profile's verdict instead of spending its start on the
        // restart. The socket answered long before the sweep did.
        let first = root.join("first");
        envelope(&first, "job-000001", 2, 1 << 30);
        let (sock, scratch) = (socket.clone(), first.clone());
        let asking = std::thread::spawn(move || ask(&sock, &scratch));
        std::thread::sleep(Duration::from_millis(300));
        assert!(!first.join("wrapper-ran").exists());
        std::fs::remove_file(d.join(format!("hold-{}", "a".repeat(64)))).unwrap();
        assert_eq!(asking.join().unwrap()["rc"], 0);
        assert!(first.join("wrapper-ran").exists());

        // Backfill holding six of eight CPUs, then cold primary
        // work that would queue behind it -- and, on a governed
        // box, mark soak victims -- if readiness weren't judged
        // first. The gate refuses it by name with the backfill
        // untouched, no declaration spent, no risk recorded, and
        // no wrapper run.
        let bg = root.join("bg");
        envelope_class(&bg, "job-000002", 6, 1 << 30, "backfill");
        std::fs::write(bg.join("slow"), "").unwrap();
        let (sock, scratch) = (socket.clone(), bg.clone());
        let running = std::thread::spawn(move || ask(&sock, &scratch));
        wait(&bg.join("started"));
        let declared = || -> Value {
            serde_json::from_str(
                &std::fs::read_to_string(d.join("state/capacity/declared.json")).unwrap(),
            )
            .unwrap()
        };
        assert_eq!(
            (declared()["cpu"].clone(), declared()["slots"].clone()),
            (json!(6000), json!(1))
        );
        let cold = root.join("cold");
        envelope_profile(&cold, "job-000003", 4, 1 << 30, "ci", "cold");
        let r = ask(&socket, &cold);
        assert_eq!(r["rc"], 75, "{r}");
        assert!(
            r["err"]
                .as_str()
                .unwrap()
                .starts_with("image-absent: profile cold"),
            "{r}"
        );
        assert!(!cold.join("wrapper-ran").exists());
        assert_eq!(
            (declared()["cpu"].clone(), declared()["slots"].clone()),
            (json!(6000), json!(1))
        );
        assert!(
            !std::fs::read_dir(d.join("launcher"))
                .unwrap()
                .flatten()
                .any(|e| e.file_name().to_string_lossy().starts_with("risk-")),
            "a cold job recorded spawn risk"
        );
        assert!(
            !bg.join("farmd-result.json").exists(),
            "the backfill was displaced"
        );
        std::fs::write(bg.join("release"), "").unwrap();
        assert_eq!(running.join().unwrap()["rc"], 0);

        // The digest leaves between the sweep and a job: its own
        // preflight closes the profile and its sibling at once, so
        // the next admissions refuse at the gate instead of running
        // another wrapper into the same could-not-run while the
        // cron still matches them.
        let pruned = root.join("pruned");
        envelope(&pruned, "job-000004", 2, 1 << 30);
        std::fs::write(
            pruned.join("cold-result"),
            json!({"outcome": "could_not_run", "job_id": "job-000004",
                   "generation": 1,
                   "reason": "image-absent: the digest is not in the podman store"})
            .to_string(),
        )
        .unwrap();
        let r = ask(&socket, &pruned);
        assert_eq!(r["rc"], 75, "{r}");
        assert!(pruned.join("wrapper-ran").exists());
        for (name, profile, id) in [
            ("next", "check", "job-000005"),
            ("sibling", "sibling", "job-000006"),
        ] {
            let scratch = root.join(name);
            envelope_profile(&scratch, id, 2, 1 << 30, "ci", profile);
            let r = ask(&socket, &scratch);
            assert_eq!(r["rc"], 75, "{r}");
            assert!(
                r["err"]
                    .as_str()
                    .unwrap()
                    .starts_with(&format!("image-absent: profile {profile}")),
                "{r}"
            );
            assert!(
                !scratch.join("wrapper-ran").exists(),
                "{profile} ran a wrapper"
            );
        }
    }

    #[test]
    fn custody_holds_without_a_poll() {
        let d = dir("custody");
        let scratch = d.join("s");
        let risk = d.join("risk");
        std::fs::create_dir_all(scratch.join("farmd-attempt")).unwrap();
        assert!(!custody_held(&scratch, &risk));
        // Risk alone holds, scratch intact or gone: the wrapper
        // clears it only on proven removal, so its presence is the
        // whole answer and result text isn't consulted at all.
        std::fs::write(&risk, "").unwrap();
        assert!(custody_held(&scratch, &risk));
        std::fs::remove_file(&risk).unwrap();
        assert!(!custody_held(&scratch, &risk));
        std::fs::write(scratch.join("farmd-attempt/container.json"), "{}").unwrap();
        assert!(custody_held(&scratch, &risk));
        std::fs::remove_dir_all(&scratch).unwrap();
        std::fs::write(&risk, "").unwrap();
        assert!(custody_held(&scratch, &risk));
    }
    #[test]
    fn custody_state_takes_back_an_attempt_free_result_on_every_exit() {
        use std::os::unix::fs::PermissionsExt;
        // The giveback's own words say nothing about custody in any
        // case here, because that's the crash window the fence
        // exists for: a record retained between the plan and the
        // risk write stands beside the next start's refusal. The
        // launcher's state -- record, risk file, populated cgroup
        // -- is the only thing that decides, and a result that
        // already spends its attempt isn't touched for it.
        let d = dir("custody-exits");
        let stub = d.join("stub");
        std::fs::write(
            &stub,
            "#!/bin/sh\nif [ -e hang ]; then while [ ! -e release ]; do sleep 0.05; done; fi\nexit 0\n",
        )
        .unwrap();
        std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
        let giveback = json!({"giveback": {"kind": "manifest_claim_mismatch"}});
        let answered = |name: &str, outcome: &str, reason: &str, extra: Value| {
            let scratch = d.join(name);
            envelope(&scratch, "job-000001", 2, 1 << 30);
            let mut result = json!({"schema": "farmd/htcondor-result/v1",
                "job_id": "job-000001", "generation": 1, "worker": "ep1",
                "outcome": outcome, "reason": reason, "exit_code": null,
                "missing_outputs": ["out.txt"], "upload": null,
                "log_truncated": false});
            for (k, v) in extra.as_object().unwrap() {
                result[k] = v.clone();
            }
            std::fs::write(scratch.join("farmd-result.json"), result.to_string()).unwrap();
            std::fs::write(scratch.join("farmd-upload.bin"), "").unwrap();
            std::fs::write(scratch.join("farmd-job.log"), "stub\n").unwrap();
            (scratch, d.join(format!("risk-{name}")))
        };
        let run = |scratch: &Path, risk: &Path, bound: Duration, gone: bool, reclaim: bool| {
            let (stream, peer) = std::os::unix::net::UnixStream::pair().unwrap();
            let _peer = (!gone).then_some(peer);
            let want = Declared::default();
            want.reclaim
                .store(reclaim, std::sync::atomic::Ordering::SeqCst);
            run_wrapper(
                &stub,
                &d.join("worker.json"),
                "ep1",
                scratch,
                bound,
                &stream,
                risk,
                &want,
                None,
            )
        };
        let result = |scratch: &Path| -> Value {
            serde_json::from_str(
                &std::fs::read_to_string(scratch.join("farmd-result.json")).unwrap(),
            )
            .unwrap()
        };
        let refused = "the profile this box has isn't the one its ad promised; nothing spawned";
        // A clean giveback leaves exactly as the wrapper wrote it,
        // exit 0 included, or the fence would spend the attempt it
        // exists to keep.
        let (s, risk) = answered("clean", "could_not_run", refused, giveback.clone());
        let out = run(&s, &risk, Duration::from_secs(60), false, false);
        assert_eq!((out.0, out.3), (0, false), "{out:?}");
        assert!(result(&s).get("giveback").is_some(), "{}", result(&s));
        // Normal exit beside a retained record, eviction beside
        // one, and a timeout beside uncleared spawn risk: the same
        // ordinary could-not-run every time, with the launcher's
        // reason first and the wrapper's kept after it. The hanging
        // stub plus a dropped peer or a spent bound reaches the
        // stop without asking a clock how fast the box is.
        for (name, bound, gone, mark) in [
            ("normal", Duration::from_secs(60), false, "launcher"),
            (
                "evicted",
                Duration::from_secs(60),
                true,
                "launcher-evicted:",
            ),
            ("timeout", Duration::ZERO, false, "launcher-timeout:"),
        ] {
            let (s, risk) = answered(name, "could_not_run", refused, giveback.clone());
            if name == "timeout" {
                std::fs::write(&risk, "").unwrap();
            } else {
                std::fs::create_dir_all(s.join("farmd-attempt")).unwrap();
                std::fs::write(s.join("farmd-attempt/container.json"), "{}").unwrap();
            }
            if name != "normal" {
                std::fs::write(s.join("hang"), "").unwrap();
            }
            let out = run(&s, &risk, bound, gone, false);
            assert_eq!((out.0, out.3), (75, true), "{name}: {out:?}");
            let r = result(&s);
            assert_eq!(r["outcome"], "could_not_run", "{name}: {r}");
            assert_eq!(r["generation"], 1, "{name}: {r}");
            assert!(r.get("giveback").is_none(), "{name}: {r}");
            let why = r["reason"].as_str().unwrap();
            assert!(
                why.contains("container-custody-unproven: envelope held")
                    && why.contains(refused)
                    && (name == "normal" || why.starts_with(mark)),
                "{name}: {why}"
            );
        }
        // The proved reclaim stop itself, which comes first and
        // doesn't call `custody_refusal`: it rewrites the whole
        // result through `refuse_scratch` instead, so the custody
        // sentence in what it writes is the only thing that keeps
        // the coordinator from reading it as attempt-free beside
        // a held envelope. The hanging stub with the reclaim flag already
        // set reaches that branch on the first poll. The exact
        // reason is pinned here and judged again beside `bg-reclaim`
        // in the HTCondor fixture, so the pair can't drift apart.
        let (s, risk) = answered("reclaim", "could_not_run", refused, giveback.clone());
        std::fs::create_dir_all(s.join("farmd-attempt")).unwrap();
        std::fs::write(s.join("farmd-attempt/container.json"), "{}").unwrap();
        std::fs::write(s.join("hang"), "").unwrap();
        let out = run(&s, &risk, Duration::from_secs(60), false, true);
        assert_eq!((out.0, out.3), (0, true), "{out:?}");
        let r = result(&s);
        assert_eq!(r["outcome"], "could_not_run", "{r}");
        assert_eq!(r["generation"], 1, "{r}");
        assert!(r.get("giveback").is_none(), "{r}");
        assert_eq!(
            r["reason"],
            "background-reclaim: higher work needs this box; the wrapper stopped its container first; container-custody-unproven: envelope held the profile this box has isn't the one its ad promised; nothing spawned",
            "{r}"
        );
        // Custody doesn't rewrite what already spends its attempt:
        // a job that ran keeps its outcome, and an ordinary
        // could-not-run keeps the timings only it measured.
        let (s, risk) = answered(
            "ran",
            "failed",
            "exit 1",
            json!({"exit_code": 1, "giveback": {"kind": "manifest_claim_mismatch"}}),
        );
        std::fs::create_dir_all(s.join("farmd-attempt")).unwrap();
        std::fs::write(s.join("farmd-attempt/container.json"), "{}").unwrap();
        let out = run(&s, &risk, Duration::from_secs(60), false, false);
        assert_eq!((out.0, out.3), (0, true), "{out:?}");
        assert_eq!(result(&s)["outcome"], "failed", "{}", result(&s));
        assert_eq!(result(&s)["exit_code"], 1, "{}", result(&s));
        let (s, risk) = answered(
            "ordinary",
            "could_not_run",
            "bundle-hash-mismatch: x",
            json!({"timings": {"cache": "none", "bundle_bytes": 0, "fetch_ms": 1,
                                "hash_ms": 0, "clone_ms": 0, "checkout_ms": 0,
                                "verify_ms": 0}}),
        );
        std::fs::write(&risk, "").unwrap();
        let out = run(&s, &risk, Duration::from_secs(60), false, false);
        assert!(out.3, "{out:?}");
        assert_eq!(result(&s)["reason"], "bundle-hash-mismatch: x");
        assert!(result(&s).get("timings").is_some(), "{}", result(&s));
        // The cgroup the kill couldn't empty, where custody is
        // learned after the wrapper answered cleanly. Both
        // attempt-free shapes go back to ordinary -- a reclaim
        // written before the kill is the same hole with older
        // spelling -- and a job that ran still keeps its result.
        for (name, reason, extra) in [
            ("cg-giveback", refused, giveback.clone()),
            (
                "cg-reclaim",
                "background-reclaim: higher work needs this box; the wrapper stopped its container first",
                json!({}),
            ),
        ] {
            let (s, _) = answered(name, "could_not_run", reason, extra);
            let out = unemptied_cgroup(
                &s,
                "ep1",
                (0, String::new(), String::new(), false),
                "job-000001".into(),
            );
            assert_eq!(out.0, 75, "{name}: {out:?}");
            let r = result(&s);
            assert!(r.get("giveback").is_none(), "{name}: {r}");
            assert!(
                r["reason"]
                    .as_str()
                    .unwrap()
                    .starts_with("container-custody-unproven: cgroup still populated; "),
                "{name}: {r}"
            );
        }
        let (s, _) = answered("cg-ran", "succeeded", "exit 0", json!({"exit_code": 0}));
        let out = unemptied_cgroup(
            &s,
            "ep1",
            (0, String::new(), String::new(), false),
            "job-000001".into(),
        );
        assert_eq!(out.0, 0, "{out:?}");
        assert_eq!(result(&s)["outcome"], "succeeded", "{}", result(&s));
    }
    #[test]
    fn reserved_names_refuse() {
        let d = dir("reserved");
        let (p, base) = pool(&d);
        std::fs::write(
            d.join("ep1.json"),
            worker_json(&d, "ep1", "internal", false).to_string(),
        )
        .unwrap();
        for (a, b, op) in [
            ("usr", "ep2", "operator"),
            ("bin", "ep2", "operator"),
            ("mint-tokens", "ep2", "operator"),
            ("Condor", "ep2", "operator"),
            ("ep1", "EP1", "operator"),
            ("operator", "ep2", "Operator"),
            ("e.p1", "ep2", "operator"),
            ("ep1", "ep2", "condor"),
            // Background identities, whoever wears one.
            ("ep1", "ep1-bg", "operator"),
            ("ep1", "EP1-BG", "operator"),
            ("ep1", "ep2", "ep1-bg"),
            ("ep1", "ep2", "EP2-BG"),
        ] {
            let mut v = base.clone();
            v["nodes"][0]["name"] = json!(a);
            v["nodes"][1]["name"] = json!(b);
            v["operator_user"] = json!(op);
            std::fs::write(&p, v.to_string()).unwrap();
            assert!(pool_templates(&p).is_err(), "{a} {b} {op}");
        }
        // The server wearing a background name, and a node whose name
        // only overflows the safe-id bound once `-bg` lands on it.
        for mutate in [
            |v: &mut Value| v["server"]["name"] = json!("ep1-bg"),
            |v: &mut Value| v["server"]["name"] = json!("EP2-BG"),
            |v: &mut Value| v["nodes"][0]["name"] = json!("e".repeat(126)),
        ] {
            let mut v = base.clone();
            mutate(&mut v);
            std::fs::write(&p, v.to_string()).unwrap();
            assert!(pool_templates(&p).is_err(), "{v}");
        }
        // The control: the ordinary inventory still generates, so the
        // reservation didn't refuse every pool.
        std::fs::write(&p, base.to_string()).unwrap();
        assert!(pool_templates(&p).is_ok());
    }
    #[test]
    fn start_bands_are_per_node() {
        // `governor::accounted` term for term: benchmarks whole, a
        // factor at or below 1000 raw, the rest rounded up. The Rust
        // boundary beside each fragment is what the fragment means.
        assert_eq!(governor::accounted(5001, 1250, "benchmark"), 5001);
        assert_eq!(governor::accounted(5001, 0, "ci"), 5001);
        assert_eq!(governor::accounted(5001, 1000, "ci"), 5001);
        assert_eq!(governor::accounted(5001, 1250, "ci"), 4001);
        for slot in ["primary", "backfill"] {
            let g = start_expr(slot, "internal", 120, true);
            for want in [
                "((TARGET.FarmClass =?= \"benchmark\" || FarmForegroundCpuMilli <= 1000 || (TARGET.FarmCpuMillicores ?: (TARGET.RequestCpus * 1000)) > 9007199254740992) ? (TARGET.FarmCpuMillicores ?: (TARGET.RequestCpus * 1000)) : ((TARGET.FarmCpuMillicores ?: (TARGET.RequestCpus * 1000)) * 1000 + FarmForegroundCpuMilli - 1) / FarmForegroundCpuMilli) + FarmDeclaredCpuMillicores <= FarmBandCpuMillicores",
                "((TARGET.FarmClass =?= \"benchmark\" || FarmForegroundMemoryMilli <= 1000 || (TARGET.FarmMemoryBytes ?: (TARGET.RequestMemory * 1048576)) > 9007199254740992) ? (TARGET.FarmMemoryBytes ?: (TARGET.RequestMemory * 1048576)) : ((TARGET.FarmMemoryBytes ?: (TARGET.RequestMemory * 1048576)) * 1000 + FarmForegroundMemoryMilli - 1) / FarmForegroundMemoryMilli) + FarmDeclaredMemoryBytes <= FarmBandMemoryBytes",
                "FarmDeclaredSlots < FarmSlots",
                "+ FarmDeclaredMemoryBytes + FarmDeclaredBackgroundBytes <= FarmBaseMemoryBytes",
                "(TARGET.FarmDiskBytes ?: (TARGET.RequestDisk * 1024)) + FarmDeclaredDiskBytes <= FarmEnvelopeDiskBytes",
                "TARGET.RequestCpus <= FarmEnvelopeCpus",
                "TARGET.RequestMemory <= FarmEnvelopeMemoryMiB",
                "TARGET.RequestDisk <= FarmEnvelopeDiskKiB",
            ] {
                assert!(g.contains(want), "{slot} missing {want}:\n{g}");
            }
            assert!(!g.contains("FarmBand is undefined") && !g.contains("FarmBand ="));
        }
        assert!(!start_expr("primary", "internal", 120, false).contains("FarmBand"));
        let s = start_expr("background", "internal", 120, true);
        for want in [
            "FarmPlacement =?= \"background\"",
            "FarmBackgroundMemoryMilli <= 1000",
            "<= FarmSoakMemoryCapBytes",
            "FarmDeclaredBackgroundSlots < FarmBackgroundConcurrency",
            "+ FarmDeclaredMemoryBytes + FarmDeclaredBackgroundBytes <= min({FarmBaseMemoryBytes, FarmEnvelopeMemoryMiB * 1048576})",
            "+ FarmDeclaredDiskBytes <= FarmEnvelopeDiskBytes",
            "TARGET.RequestCpus <= FarmEnvelopeCpus",
        ] {
            assert!(s.contains(want), "background missing {want}:\n{s}");
        }
        assert!(!s.contains("FarmBand"), "{s}");
    }
    #[test]
    fn soak_slot_is_conditional_and_satisfiable() {
        let d = dir("soak-slot");
        let (_, v) = pool(&d);
        let cfg: PoolConfig = serde_json::from_value(v).unwrap();
        let mut wv = worker_json(&d, "ep1", "internal", false);
        wv["profiles"]["check"]["classes"] = json!(["ci", "backfill", "soak"]);
        wv["governor"] = json!({"profile":"desktop","disk_quota":"ext4-image","soak_memory_cap_bytes":4294967296u64,"background":{"concurrency":4}});
        let w: WorkerConfig = serde_json::from_value(wv.clone()).unwrap();
        let node: Node = serde_json::from_value(
            json!({"name":"ep1","address":"2001:db8::1","port":19620,"worker_config":"ep1.json"}),
        )
        .unwrap();
        assert!(!node_extra(&cfg, &node, &w).contains("SLOT_TYPE_3"));
        let text = background_extra(&cfg, &node, &w).unwrap();
        assert!(text.contains("NUM_CPUS = 4"));
        assert!(
            text.contains("FarmPlacement")
                && text.contains("FarmSoakMemoryCapBytes")
                && !text.contains("BACKFILL"),
            "{text}"
        );
        // Slot memory can't bind: the template doesn't know the
        // node's clamps, so the percent moves nothing here, while
        // START still names the fact's cap and base.
        let memory = |percent: u64| {
            let mut wv = wv.clone();
            wv["governor"] = json!({"preset":"server","disk_quota":"ext4-image",
                "background":{"memory_cap_percent":percent,"concurrency":4}});
            let w: WorkerConfig = serde_json::from_value(wv).unwrap();
            background_extra(&cfg, &node, &w).unwrap()
        };
        assert_eq!(memory(5), memory(80));
        assert!(memory(5).contains(
            "MEMORY = 512\nDISK = 1073741824\nSLOT_TYPE_1 = cpus=4, memory=512, disk=1073741824"
        ));
        assert!(memory(5)
            .contains("MODIFY_REQUEST_EXPR_REQUESTMEMORY = quantize(RequestMemory, { 128 })"));
        // The lawful top of the range, with a cap past any flat slot:
        // memory books concurrency, so 1024 jobs fit beside a cap
        // the slot couldn't spell in bytes anyway.
        let mut big = wv.clone();
        big["memory_bytes"] = json!(512u64 << 30);
        big["governor"] = json!({"preset":"server","disk_quota":"ext4-image",
            "background":{"concurrency":1024}});
        let w: WorkerConfig = serde_json::from_value(big).unwrap();
        assert!(
            w.governor
                .as_ref()
                .unwrap()
                .resolve()
                .unwrap()
                .background_cap(w.memory_bytes)
                .unwrap()
                > 64 << 30
        );
        let text = background_extra(&cfg, &node, &w).unwrap();
        assert!(
            text.contains(
                "NUM_CPUS = 1024\nMEMORY = 131072\nDISK = 1073741824\nSLOT_TYPE_1 = cpus=1024, memory=131072, disk=1073741824"
            ),
            "{text}"
        );
        assert!(
            memory(5).contains("<= FarmSoakMemoryCapBytes")
                && memory(5)
                    .contains("<= min({FarmBaseMemoryBytes, FarmEnvelopeMemoryMiB * 1048576})"),
            "{}",
            memory(5)
        );
        wv["governor"]
            .as_object_mut()
            .unwrap()
            .remove("soak_memory_cap_bytes");
        wv["governor"].as_object_mut().unwrap().remove("background");
        // On by default, and absent only where nothing governs the box.
        let w: WorkerConfig = serde_json::from_value(wv.clone()).unwrap();
        assert!(background_extra(&cfg, &node, &w).is_some());
        wv.as_object_mut().unwrap().remove("governor");
        let w: WorkerConfig = serde_json::from_value(wv).unwrap();
        assert!(background_extra(&cfg, &node, &w).is_none());
    }
    #[test]
    fn launcher_and_cron_read_the_resolved_fact() {
        let d = dir("fact-bounds");
        let mut wv = worker_json(&d, "ep1", "internal", false);
        wv["state_dir"] = json!(d);
        wv["governor"] =
            json!({"profile":"desktop","disk_quota":"ext4-image","soak_memory_cap_bytes":400});
        let w: WorkerConfig = serde_json::from_value(wv).unwrap();
        assert!(
            launcher_bounds(&w, 110000).is_err(),
            "missing fact admits nothing"
        );
        let f = governor::GovernorFact {
            schema: "farmd/governor-fact/v1".into(),
            preset: "desktop".into(),
            presence: "idle".into(),
            band: "ceiling".into(),
            band_source: "governor".into(),
            cpu_millicores: 7000,
            memory_bytes: 8000,
            observed_ms: 100000,
            presence_observed_ms: 99000,
            active_cpu_millicores: 5000,
            active_memory_bytes: 6000,
            max_cpu_millicores: 9000,
            max_memory_bytes: 10000,
            soak_memory_cap_bytes: Some(400),
            base_cpu_millicores: 10000,
            base_memory_bytes: 11000,
            base_disk_bytes: 7000,
            foreground_slots: 3,
            reserve_bytes: 500,
            foreground_cpu_milli: 1250,
            foreground_memory_milli: 1000,
            background_memory_milli: 1250,
            background_concurrency: 128,
            cpu_percent: 0,
            memory_percent: 0,
            memory_shedding: false,
            external_cpu_percent: 0,
            disk_quota: "ext4-image".into(),
        };
        std::fs::create_dir_all(d.join("capacity")).unwrap();
        std::fs::write(
            d.join("capacity/governor-fact.json"),
            serde_json::to_string(&f).unwrap(),
        )
        .unwrap();
        // Stale ceiling resolves to active in both readers.
        let b = launcher_bounds(&w, 220001).unwrap();
        assert_eq!(
            (b.band_cpu, b.band_memory, b.soak_cap),
            (5000, 6000, Some(400))
        );
        // A fresh snapshot beside the stale ceiling: the fallback
        // publishes unvetoed, which double resolution used to delete.
        snapshot(&w, &BTreeMap::new());
        let dated = std::fs::read_to_string(d.join("capacity/declared.json")).unwrap();
        std::fs::write(
            d.join("capacity/declared.json"),
            dated.replace(
                &serde_json::from_str::<Value>(&dated).unwrap()["observed_secs"].to_string(),
                "221",
            ),
        )
        .unwrap();
        let ad = capacity_ad_from(&w, &"c".repeat(64), 221);
        assert!(
            ad.contains("FarmVetoed = False")
                && ad.contains("FarmBandSource = \"fallback\"")
                && ad.contains("FarmSoakMemoryCapBytes = 400"),
            "{ad}"
        );
        assert!(
            ad.contains("FarmBandCpuMillicores = 5000")
                && ad.contains("FarmBandMemoryBytes = 6000")
                && ad.contains("FarmSoakMemoryCapBytes = 400"),
            "{ad}"
        );
        // A future stamp takes the same fallback, named rather than
        // assumed from sharing a branch.
        let mut future = f.clone();
        future.observed_ms = 300000;
        future.presence_observed_ms = 299000;
        std::fs::write(
            d.join("capacity/governor-fact.json"),
            serde_json::to_string(&future).unwrap(),
        )
        .unwrap();
        let ad = capacity_ad_from(&w, &"c".repeat(64), 221);
        assert!(
            ad.contains("FarmVetoed = False")
                && ad.contains("FarmBandSource = \"fallback\"")
                && ad.contains("FarmBandCpuMillicores = 5000"),
            "{ad}"
        );
        // Clamped base below config, with every bound from the fact.
        assert_eq!(
            (
                b.static_cpu,
                b.static_memory,
                b.disk,
                b.slots,
                b.reserve_bytes
            ),
            (10000, 11000, 7000, 3, 500)
        );
        assert_eq!(governor::accounted(5000, 1250, "ci"), 4000);
        assert_eq!(governor::accounted(5000, 1250, "benchmark"), 5000);
        // The same pure admission the reference worker calls.
        assert_eq!(
            governor::admission_refusal(
                &b,
                &governor::DeclaredWork::default(),
                "soak",
                8000,
                400,
                1
            ),
            None
        );
    }

    #[test]
    fn generated_classads_evaluate_in_the_real_evaluator() {
        // Real `classad_eval`, because string assertions can't see
        // operator precedence or undefined arithmetic. The elvis
        // proof watched a 1000-millicore job judge as a million
        // while every exact-clause assertion passed (196f9cae), and
        // the audit fixes beside this test each had a value, not a
        // spelling, wrong: `2^55` wrapping negative, concurrency 0
        // reading as unlimited, and `split` of a missing attribute
        // returning `error`. Every expression below comes from its
        // generator -- `start_expr`, `collector_requirements`, and
        // the `requirements =` line of `submit_text` as rendered,
        // which is what farmd hands `condor_submit` rather than the
        // ad that tool may then add terms of its own to. The machine
        // ad is rendered too, from `node_attrs` and
        // `capacity_ad_from` over a judged fact, so a cron rename
        // fails the true cases instead of escaping. Overrides name
        // the one term a case moves, and jobs mirror submit:
        // exact declarations beside rounded requests, with
        // background requests decoupled.
        //
        // The evaluator isn't the negotiator or the collector,
        // though. A proof watched `classad_eval` read a regexp as
        // true that the live collector matched nothing with, so the
        // collector cases judge the generated `[.]` form here and
        // the live proofs keep the daemon claim. What this catches
        // is the class the proofs shouldn't have to rediscover on
        // every change.
        //
        // Availability follows `FARMD_GOVERNOR_REQUIRED`: the
        // digest-pinned image the pool proofs ran, run through
        // podman with `--pull=never` when it's present, and a skip
        // when it isn't. Test capture hides that skip in an ordinary
        // run, so a green suite alone proves nothing about ClassAds;
        // required mode is the guard. `FARMD_CLASSAD_REQUIRED=1` turns that
        // skip into a failure for a host that's supposed to prove
        // this, `FARMD_CLASSAD_IMAGE` names another pinned image,
        // and `FARMD_CLASSAD_EVAL` names a `classad_eval` binary
        // directly. Naming either is an operator claim, so a named
        // evaluator that isn't there fails rather than skipping.
        const IMAGE: &str = "localhost/htcondor/base@sha256:b35bc44b8852dd1fc8187aaad4103b385fd392edeb05bf4b9bb509e03187e6cf";
        enum Evaluator {
            Direct(String),
            Podman(String),
        }
        // Bounded, with room for a hot machine. Podman starting
        // slowly isn't a ClassAd answer either way.
        fn run(cmd: &mut std::process::Command) -> std::io::Result<std::process::Output> {
            use std::io::Read as _;
            let mut child = cmd
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()?;
            // Both pipes drain beside the wait, since a chatty Podman
            // warning shouldn't hang the test to its deadline.
            let drain = |p: Option<Box<dyn std::io::Read + Send>>| {
                std::thread::spawn(move || {
                    let mut b = Vec::new();
                    if let Some(mut p) = p {
                        let _ = p.read_to_end(&mut b);
                    }
                    b
                })
            };
            let out_pipe = drain(
                child
                    .stdout
                    .take()
                    .map(|p| Box::new(p) as Box<dyn std::io::Read + Send>),
            );
            let err_pipe = drain(
                child
                    .stderr
                    .take()
                    .map(|p| Box::new(p) as Box<dyn std::io::Read + Send>),
            );
            let deadline = Instant::now() + Duration::from_secs(600);
            let status = loop {
                if let Some(status) = child.try_wait()? {
                    break status;
                }
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    panic!("classad evaluator didn't finish in 600s: {cmd:?}");
                }
                std::thread::sleep(Duration::from_millis(50));
            };
            Ok(std::process::Output {
                status,
                stdout: out_pipe.join().unwrap_or_default(),
                stderr: err_pipe.join().unwrap_or_default(),
            })
        }
        let required = std::env::var("FARMD_CLASSAD_REQUIRED").as_deref() == Ok("1");
        let evaluator = if let Ok(path) = std::env::var("FARMD_CLASSAD_EVAL") {
            assert!(
                Path::new(&path).is_file(),
                "FARMD_CLASSAD_EVAL={path} isn't a file"
            );
            Evaluator::Direct(path)
        } else {
            let named = std::env::var("FARMD_CLASSAD_IMAGE").ok();
            let image = named.clone().unwrap_or_else(|| IMAGE.to_string());
            match run(std::process::Command::new("podman").args([
                "image",
                "exists",
                image.as_str(),
            ])) {
                Ok(out) if out.status.success() => Evaluator::Podman(image),
                other => {
                    let why = match other {
                        Ok(out) => format!(
                            "podman image exists exited {} {}",
                            out.status,
                            String::from_utf8_lossy(&out.stderr).trim()
                        ),
                        Err(e) => format!("podman won't run: {e}"),
                    };
                    assert!(
                        !required && named.is_none(),
                        "the classad evaluator is required but {image} isn't present ({why}); \
                         pull or import the pinned image, or name one with \
                         FARMD_CLASSAD_IMAGE or FARMD_CLASSAD_EVAL"
                    );
                    eprintln!(
                        "SKIP classad_eval: the pinned Condor image {image} isn't present \
                         ({why}), so the generated START, COLLECTOR_REQUIREMENTS, and \
                         Requirements weren't evaluated"
                    );
                    return;
                }
            }
        };

        // One ad is a map of already-rendered literals, and `None`
        // in an override means the attribute is absent. That absence
        // is half the matrix, so it shouldn't take a second helper.
        type Ad = BTreeMap<String, String>;
        fn n(v: i64) -> Option<String> {
            Some(v.to_string())
        }
        fn s(v: &str) -> Option<String> {
            Some(format!("{v:?}"))
        }
        fn with(mut ad: Ad, over: &[(&str, Option<String>)]) -> Ad {
            for (key, value) in over {
                match value {
                    Some(value) => {
                        ad.insert(key.to_string(), value.clone());
                    }
                    None => {
                        ad.remove(*key);
                    }
                }
            }
            ad
        }
        fn rendered_ad(text: &str) -> Ad {
            // The cron's bare assignments, keeping the Farm
            // vocabulary alone: `STARTD_ATTRS` is a config list, not
            // a ClassAd value, and the cron's closing `-` has no
            // assignment at all.
            text.lines()
                .filter_map(|l| l.split_once(" = "))
                .filter(|(k, _)| k.starts_with("Farm"))
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect()
        }
        const MIB: i64 = 1 << 20;
        const BAND_CPU: i64 = 4000;
        const BAND_MEM: i64 = 8 * 1024 * MIB;
        const CAP: i64 = 4 * 1024 * MIB;
        const DISK: i64 = 256 * MIB;
        const ENVELOPE_DISK: i64 = 20_000_000_000;
        fn fg(cpu: i64, mem: i64) -> Ad {
            // Submit's shape: requests rounded up to whole units
            // beside the exact declarations START prices with.
            with(
                Ad::new(),
                &[
                    ("FarmClass", s("ci")),
                    ("FarmPlacement", s("foreground")),
                    ("FarmClassification", s("internal-only")),
                    ("RequestCpus", n(((cpu + 999) / 1000).max(1))),
                    ("RequestMemory", n(((mem + MIB - 1) / MIB).max(64))),
                    ("RequestDisk", n(DISK / 1024)),
                    ("FarmCpuMillicores", n(cpu)),
                    ("FarmMemoryBytes", n(mem)),
                    ("FarmDiskBytes", n(DISK)),
                ],
            )
        }
        fn bg(mem: i64) -> Ad {
            // Requests are bookkeeping here, as submit writes them,
            // so the exact memory against the cap is the only memory
            // bound. That's also what makes the wrap case reachable:
            // a foreground request that large would meet the
            // envelope first.
            with(
                Ad::new(),
                &[
                    ("FarmClass", s("batch")),
                    ("FarmPlacement", s("background")),
                    ("FarmClassification", s("internal-only")),
                    ("RequestCpus", n(1)),
                    ("RequestMemory", n(128)),
                    ("RequestDisk", n(1024)),
                    ("FarmCpuMillicores", n(1000)),
                    ("FarmMemoryBytes", n(mem)),
                    ("FarmDiskBytes", n(DISK)),
                ],
            )
        }

        let d = dir("classad-eval");
        let mut wv = worker_json(&d, "ep1", "internal", false);
        wv["state_dir"] = json!(d.join("state"));
        wv["governor"] = json!({"preset": "server", "disk_quota": "ext4-image"});
        wv["profiles"]["check"]["classes"] = json!(["ci", "backfill", "batch"]);
        wv["profiles"]["check"]["placements"] = json!(["foreground", "background"]);
        // A second profile, cold in the sweep below, so the
        // Requirements cases can tell a subset from a full house.
        wv["profiles"]["other"] = json!({"argv": ["/guest"],
            "classes": ["ci", "batch"], "placements": ["foreground", "background"],
            "executor": {"kind": "podman",
                "image": format!("localhost/y@sha256:{}", "b".repeat(64))}});
        let w: WorkerConfig = serde_json::from_value(wv).unwrap();
        snapshot(&w, &BTreeMap::new());
        let now_ms = crate::now_ms();
        // The rendered cron ad carries a real sweep: `check` warm,
        // `other` cold, keys from the config itself. Its date is
        // this moment, which the capacity cases don't lean on; the
        // Requirements cases redate it against the evaluator's own
        // clock below, since a hot host can spend the readiness
        // window starting the container.
        std::fs::write(
            w.state_dir.join("capacity/readiness.json"),
            json!({"profiles": {
                "check": {"key": w.profiles["check"].executor.image_probe_key(),
                          "reason": null, "observed_secs": now_ms / 1000},
                "other": {"key": w.profiles["other"].executor.image_probe_key(),
                          "reason": "image-absent",
                          "observed_secs": now_ms / 1000}}})
            .to_string(),
        )
        .unwrap();
        let now = (now_ms / 1000) as i64;
        let fact = governor::GovernorFact {
            schema: "farmd/governor-fact/v1".into(),
            preset: "server".into(),
            presence: "present".into(),
            band: "active".into(),
            band_source: "governor".into(),
            cpu_millicores: BAND_CPU as u64,
            memory_bytes: BAND_MEM as u64,
            observed_ms: now_ms,
            presence_observed_ms: now_ms,
            active_cpu_millicores: BAND_CPU as u64,
            active_memory_bytes: BAND_MEM as u64,
            max_cpu_millicores: 8000,
            max_memory_bytes: (16 * 1024 * MIB) as u64,
            soak_memory_cap_bytes: Some(CAP as u64),
            base_cpu_millicores: 8000,
            base_memory_bytes: (16 * 1024 * MIB) as u64,
            base_disk_bytes: ENVELOPE_DISK as u64,
            foreground_slots: 4,
            reserve_bytes: 0,
            foreground_cpu_milli: 1000,
            foreground_memory_milli: 1000,
            background_memory_milli: 1000,
            background_concurrency: 4,
            cpu_percent: 50,
            memory_percent: 50,
            memory_shedding: false,
            external_cpu_percent: 0,
            disk_quota: "ext4-image".into(),
        };
        let capacity = |cap: Option<u64>| {
            let mut f = fact.clone();
            f.soak_memory_cap_bytes = cap;
            std::fs::write(
                w.state_dir.join("capacity/governor-fact.json"),
                serde_json::to_string(&f).unwrap(),
            )
            .unwrap();
            rendered_ad(&capacity_ad_from(&w, &"c".repeat(64), now_ms / 1000))
        };
        let node = rendered_ad(&node_attrs(&w, "ep1", "internal"));
        let mut machine = node.clone();
        machine.extend(capacity(Some(CAP as u64)));
        let mut cap_off = node.clone();
        cap_off.extend(capacity(None));
        // The fixtures are the rendered ads, so check they rendered
        // the thing the cases lean on before blaming the evaluator.
        assert_eq!(machine["FarmVetoed"].as_str(), "False", "{machine:?}");
        assert_eq!(machine["FarmSoakMemoryCapBytes"], CAP.to_string());
        assert_eq!(
            cap_off["FarmSoakMemoryCapBytes"].as_str(),
            "0",
            "{cap_off:?}"
        );
        assert!(machine["FarmProfiles"].contains("check:ci:foreground:none"));
        assert!(machine["FarmProfiles"].contains("check:batch:background:none"));
        assert_eq!(machine["FarmReadyProfiles"], "\"check\"", "{machine:?}");
        assert_eq!(
            machine["FarmUnreadyProfiles"], "\"other:image-absent\"",
            "{machine:?}"
        );
        assert_eq!(machine["FarmReadyObserved"], now.to_string(), "{machine:?}");
        // No manifest fact stands on this node, and the cron still
        // rendered every term. The cases below lean on that.
        assert_eq!(machine["FarmManifests"], "\"\"", "{machine:?}");
        assert_eq!(machine["FarmManifestsObserved"], "0", "{machine:?}");
        assert_eq!(machine["FarmManifestsConfigDigest"], "\"\"", "{machine:?}");
        assert_eq!(machine["FarmManifestsProfiles"], "\"\"", "{machine:?}");
        assert_eq!(machine["FarmManifestsGoverned"], "False", "{machine:?}");

        // Staleness is the generator's parameter, and an hour keeps
        // podman startup on a hot machine from becoming part of the
        // test. The stale case is hours out in each direction for
        // the same reason; nothing here waits on a clock.
        let fg_start = start_expr("primary", "internal", 3600, true);
        let bf_start = start_expr("backfill", "internal", 3600, true);
        let bg_start = start_expr("background", "internal", 3600, true);
        let ungoverned = start_expr("primary", "internal", 3600, false);
        let cfg: PoolConfig = serde_json::from_value(pool(&d).1).unwrap();
        let collector = collector_requirements(&cfg);
        let scheduler = crate::htcondor::HtCondorScheduler::new(crate::htcondor::CondorConfig {
            backend: "htcondor".into(),
            state_dir: d.join("coordinator"),
            submitter: "me".into(),
            condor_config: d.join("condor_config"),
            condor_bin_dir: None,
            schedd: None,
            inventory: vec!["ep1".into(), "ep2".into()],
            upload_quota_bytes: 1 << 20,
            upload_quota_files: 8,
            log_cap_bytes: 1 << 20,
            command_timeout_secs: 60,
            capacity_staleness_secs: Some(3600),
        });
        let requirements =
            |class: &str, placement: &str, holds: &[crate::htcondor::GivebackHold]| {
                let job: Job = serde_json::from_value(json!({"schema": JOB_SCHEMA, "id": "job1",
                "sequence": 1, "submitter": "me", "body_sha256": "c".repeat(64),
                "spec": {"idempotency_key": "job1", "label": "job1", "class": class,
                    "profile": "check", "input": {"kind": "none"},
                    "resources": {"cpus": 1, "memory_bytes": 512 * MIB, "disk_bytes": DISK,
                                  "exclusive": false},
                    "requirements": ["linux"], "timeout_secs": 30, "max_attempts": 2,
                    "outputs": [], "classification": "internal-only",
                    "placement": placement},
                "state": "queued", "submitted_ms": 1, "updated_ms": 1, "attempts": [],
                "cancel_requested": false, "log_bytes": 0, "log_truncated": false,
                "artifacts": [], "missing_outputs": [], "stale_rejections": [],
                "result_reason": null, "exit_code": null, "progress": null}))
                .unwrap();
                let text = scheduler.submit_text(&job, 0, 0, 2, None, holds);
                text.lines()
                    .find_map(|l| l.strip_prefix("requirements = "))
                    .unwrap_or_else(|| panic!("no requirements in the submit text:\n{text}"))
                    .to_string()
            };
        let req_fg = requirements("ci", "foreground", &[]);
        let req_bg = requirements("batch", "background", &[]);
        // Giveback holds, an hour out in each direction for the same
        // reason the staleness cases are: podman startup on a hot
        // machine shouldn't be part of the test, so the live hold
        // refuses an hour from now and the expired one refused two
        // hours ago. The backoff arithmetic itself is pinned beside
        // the hold, where no clock runs at all.
        let giveback = crate::htcondor::Giveback {
            kind: crate::htcondor::GivebackKind::ManifestClaimMismatch,
            observed: None,
        };
        let refused = now + 3600;
        let req_held = requirements(
            "ci",
            "foreground",
            &[crate::htcondor::GivebackHold::new(
                "ep1",
                giveback.clone(),
                1,
                refused as u64,
            )],
        );
        let req_expired = requirements(
            "ci",
            "foreground",
            &[crate::htcondor::GivebackHold::new(
                "ep1",
                giveback,
                1,
                (now - 7200) as u64,
            )],
        );

        let mut cases: Vec<(&str, String, Ad, Ad, &str)> = Vec::new();
        let mut add = |name: &'static str, expr: &str, my: Ad, target: Ad, want: &'static str| {
            cases.push((name, expr.to_string(), my, target, want));
        };
        let m = |over: &[(&str, Option<String>)]| with(machine.clone(), over);
        let ordinary = fg(1000, 512 * MIB);
        // Submit's floors, pinned where a case alone couldn't see
        // them: zero would also match.
        let tiny = fg(0, 1);
        assert_eq!(tiny["RequestCpus"], "1");
        assert_eq!(tiny["RequestMemory"], "64");

        // Exact declarations, then each band edge on its own. A job
        // just past the band rounds to a request still inside the
        // envelope, so the band term is what settles the case.
        add(
            "exact-governed",
            &fg_start,
            m(&[]),
            ordinary.clone(),
            "true",
        );
        add("tiny-floors", &fg_start, m(&[]), tiny, "true");
        add(
            "exact-at-band",
            &fg_start,
            m(&[]),
            fg(BAND_CPU, BAND_MEM),
            "true",
        );
        add(
            "past-band-cpu",
            &fg_start,
            m(&[]),
            fg(BAND_CPU + 1, 512 * MIB),
            "false",
        );
        add(
            "past-band-memory",
            &fg_start,
            m(&[]),
            fg(1000, BAND_MEM + 1),
            "false",
        );
        // Fallbacks, both sides of each edge. A raw request would let
        // the past-band job through, and a conversion applied twice
        // would refuse the one at the band; the elvis precedence bug
        // was the second of those. Disk needs a declared resident,
        // since the envelope's KiB term already refuses a request
        // past the whole envelope.
        add(
            "cpu-fallback-at-band",
            &fg_start,
            m(&[]),
            with(
                ordinary.clone(),
                &[("FarmCpuMillicores", None), ("RequestCpus", n(4))],
            ),
            "true",
        );
        add(
            "cpu-fallback-past-band",
            &fg_start,
            m(&[]),
            with(
                ordinary.clone(),
                &[("FarmCpuMillicores", None), ("RequestCpus", n(5))],
            ),
            "false",
        );
        add(
            "memory-fallback-at-band",
            &fg_start,
            m(&[]),
            with(fg(1000, BAND_MEM), &[("FarmMemoryBytes", None)]),
            "true",
        );
        add(
            "memory-fallback-past-band",
            &fg_start,
            m(&[]),
            with(
                ordinary.clone(),
                &[
                    ("FarmMemoryBytes", None),
                    ("RequestMemory", n(BAND_MEM / MIB + 1)),
                ],
            ),
            "false",
        );
        let disk_full = m(&[("FarmDeclaredDiskBytes", n(ENVELOPE_DISK - DISK))]);
        add(
            "disk-fallback-at-shared-boundary",
            &fg_start,
            disk_full.clone(),
            with(ordinary.clone(), &[("FarmDiskBytes", None)]),
            "true",
        );
        add(
            "disk-fallback-past-shared-boundary",
            &fg_start,
            disk_full,
            with(
                ordinary.clone(),
                &[("FarmDiskBytes", None), ("RequestDisk", n(DISK / 1024 + 1))],
            ),
            "false",
        );
        // Discounting needs a declared resident too, because on an
        // empty node a job past the discounted edge rounds to a
        // request the envelope refuses anyway. Half the band resident
        // at a factor of 2000 puts the edge inside the envelope, where
        // ceiling division separates the pair. The refused benchmark
        // wears the admitted ci job's exact numbers.
        let dc = m(&[
            ("FarmDeclaredCpuMillicores", n(BAND_CPU / 2)),
            ("FarmForegroundCpuMilli", n(2000)),
        ]);
        add(
            "discounted-cpu-at-boundary",
            &fg_start,
            dc.clone(),
            fg(BAND_CPU, 512 * MIB),
            "true",
        );
        add(
            "discounted-cpu-past-boundary",
            &fg_start,
            dc.clone(),
            fg(BAND_CPU + 1, 512 * MIB),
            "false",
        );
        add(
            "benchmark-not-discounted",
            &fg_start,
            dc.clone(),
            with(fg(BAND_CPU, 512 * MIB), &[("FarmClass", s("benchmark"))]),
            "false",
        );
        add(
            "benchmark-raw-at-boundary",
            &fg_start,
            dc,
            with(
                fg(BAND_CPU / 2, 512 * MIB),
                &[("FarmClass", s("benchmark"))],
            ),
            "true",
        );
        let dm = m(&[
            ("FarmDeclaredMemoryBytes", n(BAND_MEM / 2)),
            ("FarmForegroundMemoryMilli", n(2000)),
        ]);
        add(
            "discounted-memory-at-boundary",
            &fg_start,
            dm.clone(),
            fg(1000, BAND_MEM),
            "true",
        );
        add(
            "discounted-memory-past-boundary",
            &fg_start,
            dm,
            fg(1000, BAND_MEM + 1),
            "false",
        );
        // At or below 1000 the price is raw, zero included. A judged
        // fact can't carry either -- `resolved` refuses them -- so
        // these are START's own defence: 999 through the discount
        // formula would inflate the job past the band, and zero would
        // divide by it.
        add(
            "factor-zero-raw-at-band",
            &fg_start,
            m(&[
                ("FarmForegroundCpuMilli", n(0)),
                ("FarmForegroundMemoryMilli", n(0)),
            ]),
            fg(BAND_CPU, BAND_MEM),
            "true",
        );
        add(
            "factor-999-raw-at-band",
            &fg_start,
            m(&[("FarmForegroundCpuMilli", n(999))]),
            fg(BAND_CPU, 512 * MIB),
            "true",
        );
        // A pre-placement job carries no placement at all, and
        // foreground is the reading both foreground slots give it.
        add(
            "legacy-placement-absent",
            &fg_start,
            m(&[]),
            with(ordinary.clone(), &[("FarmPlacement", None)]),
            "true",
        );
        // Absence stays distinct. One missing cron term leaves the
        // whole expression undefined, while no capacity at all is
        // plain false, because `=?=` against False settles the veto.
        // Both match nothing, and a case that collapsed them couldn't
        // tell a cron rename from a vetoed box.
        add(
            "missing-capacity-observed",
            &fg_start,
            m(&[("FarmCapacityObserved", None)]),
            ordinary.clone(),
            "undefined",
        );
        add(
            "missing-declared-cpu",
            &fg_start,
            m(&[("FarmDeclaredCpuMillicores", None)]),
            ordinary.clone(),
            "undefined",
        );
        add(
            "missing-band-memory",
            &fg_start,
            m(&[("FarmBandMemoryBytes", None)]),
            ordinary.clone(),
            "undefined",
        );
        add(
            "no-capacity-at-all",
            &fg_start,
            node.clone(),
            ordinary.clone(),
            "false",
        );
        add(
            "vetoed",
            &fg_start,
            m(&[("FarmVetoed", Some("True".into()))]),
            ordinary.clone(),
            "false",
        );
        add(
            "stale-capacity",
            &fg_start,
            m(&[("FarmCapacityObserved", n(now - 7200))]),
            ordinary.clone(),
            "false",
        );
        add(
            "future-capacity",
            &fg_start,
            m(&[("FarmCapacityObserved", n(now + 3600))]),
            ordinary.clone(),
            "false",
        );
        add(
            "declared-slots-full",
            &fg_start,
            m(&[("FarmDeclaredSlots", n(4))]),
            ordinary.clone(),
            "false",
        );
        // ClassAd integers wrap silently at i64. At the spec's own
        // `2^55` bound the discount multiplication used to account
        // negative and pass every cap, which the evaluator called
        // true before the guard; past `2^53` the value stays raw now.
        // The request stays ordinary here so the accounted term, not
        // the envelope, settles it.
        add(
            "wrap-foreground-2pow55",
            &fg_start,
            m(&[("FarmForegroundCpuMilli", n(2000))]),
            with(ordinary.clone(), &[("FarmCpuMillicores", n(1 << 55))]),
            "false",
        );
        add(
            "backfill-legacy-placement",
            &bf_start,
            m(&[]),
            with(
                ordinary.clone(),
                &[("FarmClass", s("backfill")), ("FarmPlacement", None)],
            ),
            "true",
        );
        add(
            "backfill-refuses-ci",
            &bf_start,
            m(&[]),
            ordinary.clone(),
            "false",
        );
        add(
            "ungoverned-has-no-band",
            &ungoverned,
            m(&[]),
            fg(8000, 512 * MIB),
            "true",
        );

        // Background has no band term, so the cap is the bound. The
        // cap-off ad is the rendered one, cap as an explicit zero, and
        // refusal there is arithmetic rather than whether HTCondor
        // drops a cron attribute that vanished. An absent cap stays
        // undefined beside it, for a fact that never rendered at all.
        let soak = bg(512 * MIB);
        add("background-exact", &bg_start, m(&[]), soak.clone(), "true");
        add("background-at-cap", &bg_start, m(&[]), bg(CAP), "true");
        add(
            "background-past-cap",
            &bg_start,
            m(&[]),
            bg(CAP + 1),
            "false",
        );
        add(
            "background-cap-explicit-zero",
            &bg_start,
            cap_off,
            soak.clone(),
            "false",
        );
        add(
            "background-cap-absent",
            &bg_start,
            m(&[("FarmSoakMemoryCapBytes", None)]),
            soak.clone(),
            "undefined",
        );
        // Concurrency zero is nobody, not everybody. `<= 0 ||` read it
        // as unlimited here while the launcher refused, and a judged
        // fact can't carry the zero, so this is START's own defence
        // again -- worth keeping, since the two spellings disagreed.
        add(
            "background-concurrency-zero",
            &bg_start,
            m(&[("FarmBackgroundConcurrency", n(0))]),
            soak.clone(),
            "false",
        );
        add(
            "background-concurrency-full",
            &bg_start,
            m(&[("FarmDeclaredBackgroundSlots", n(4))]),
            soak.clone(),
            "false",
        );
        add(
            "background-discounted-at-cap",
            &bg_start,
            m(&[("FarmBackgroundMemoryMilli", n(2000))]),
            bg(2 * CAP),
            "true",
        );
        add(
            "background-discounted-past-cap",
            &bg_start,
            m(&[("FarmBackgroundMemoryMilli", n(2000))]),
            bg(2 * CAP + 1),
            "false",
        );
        add(
            "background-factor-zero-at-cap",
            &bg_start,
            m(&[("FarmBackgroundMemoryMilli", n(0))]),
            bg(CAP),
            "true",
        );
        // The reachable wrap: background requests are decoupled, so
        // nothing stands between a `2^55` declaration and the cap.
        add(
            "background-wrap-2pow55",
            &bg_start,
            m(&[("FarmBackgroundMemoryMilli", n(2000))]),
            bg(1 << 55),
            "false",
        );
        add(
            "background-missing-declared-bytes",
            &bg_start,
            m(&[("FarmDeclaredBackgroundBytes", None)]),
            soak.clone(),
            "undefined",
        );
        add(
            "background-refuses-foreground",
            &bg_start,
            m(&[]),
            with(soak, &[("FarmPlacement", s("foreground"))]),
            "false",
        );

        // Identity plus name. A node token may publish only its own
        // names, its background startd's included in what it may not,
        // an unknown identity publishes nothing, and a name that
        // keeps going past the domain isn't this node's. An absent
        // identity passes by design, since the collector needs that
        // clause for its own ads.
        let server = with(Ad::new(), &[("Name", s("server1.pool.invalid"))]);
        for (name, want, identity, ad_name) in [
            (
                "collector-node-allowed",
                "true",
                Some("ep1@pool.invalid"),
                "slot1@ep1.pool.invalid",
            ),
            (
                "collector-background-allowed",
                "true",
                Some("ep1-bg@pool.invalid"),
                "slot1_2@ep1-bg.pool.invalid",
            ),
            (
                "collector-family-allowed",
                "true",
                Some("condor@family"),
                "server1.pool.invalid",
            ),
            (
                "collector-condor-domain-allowed",
                "true",
                Some("condor@pool.invalid"),
                "server1.pool.invalid",
            ),
            (
                "collector-undefined-identity-self",
                "true",
                None,
                "farmd-pool@server1.pool.invalid",
            ),
            (
                "collector-undefined-identity-spoof",
                "false",
                None,
                "slot1@ep1.pool.invalid",
            ),
            (
                "collector-foreign-node-name",
                "false",
                Some("ep1@pool.invalid"),
                "slot1@ep2.pool.invalid",
            ),
            (
                "collector-foreign-background-name",
                "false",
                Some("ep1@pool.invalid"),
                "slot1@ep1-bg.pool.invalid",
            ),
            (
                "collector-unknown-identity",
                "false",
                Some("mallory@pool.invalid"),
                "slot1@ep1.pool.invalid",
            ),
            (
                "collector-suffix-spoof",
                "false",
                Some("ep1@pool.invalid"),
                "slot1@ep1.pool.invalid.evil",
            ),
        ] {
            let mut target = with(Ad::new(), &[("Name", s(ad_name))]);
            if let Some(identity) = identity {
                target = with(target, &[("AuthenticatedIdentity", s(identity))]);
            }
            add(name, &collector, server.clone(), target, want);
        }

        // Requirements as submit renders it, judged the way
        // matchmaking scopes it: the job is MY, the machine TARGET,
        // and an unqualified name the job doesn't carry resolves
        // against the machine. The machine is the rendered node ad
        // with the rendered cron ad over it, plus the slot shape
        // HTCondor itself advertises, since readiness is a cron
        // term and a fixture without one couldn't tell a warm
        // digest from the legacy absence. Its date spells `time()`
        // rather than the fixture's moment: the readiness window
        // is three minutes by design, and a hot host can spend
        // that starting the evaluator, which would judge the load
        // and not the expression. The stale and future cases sit
        // hours out on the same clock, and the window's exact
        // edges belong to the capacity test, where no clock moves.
        let slot = with(
            machine.clone(),
            &[
                ("PartitionableSlot", Some("True".into())),
                ("FarmReadyObserved", Some("time()".into())),
            ],
        );
        let job_my = with(Ad::new(), &[("FarmClass", s("ci"))]);
        let r = |over: &[(&str, Option<String>)]| with(slot.clone(), over);
        add(
            "requirements-exact",
            &req_fg,
            job_my.clone(),
            r(&[]),
            "true",
        );
        // A pre-placement node carries only the three-part token, and
        // a foreground job accepts either spelling. Background has no
        // legacy spelling, both as a token a foreground job won't
        // take and as a job the old token won't admit.
        add(
            "requirements-legacy-profile-token",
            &req_fg,
            job_my.clone(),
            r(&[("FarmProfiles", s("check:ci:none"))]),
            "true",
        );
        add(
            "requirements-background-token-only",
            &req_fg,
            job_my.clone(),
            r(&[("FarmProfiles", s("check:ci:background:none"))]),
            "false",
        );
        // A machine ad without the Farm vocabulary refuses cleanly.
        // `split` of a missing attribute returns `error`, not false,
        // which is what these cases called it before the elvis.
        add(
            "requirements-missing-profiles",
            &req_fg,
            job_my.clone(),
            r(&[("FarmProfiles", None)]),
            "false",
        );
        add(
            "requirements-missing-labels",
            &req_fg,
            job_my.clone(),
            r(&[("FarmLabels", None)]),
            "false",
        );
        add(
            "requirements-wrong-label",
            &req_fg,
            job_my.clone(),
            r(&[("FarmLabels", s("other"))]),
            "false",
        );
        add(
            "requirements-foreign-node",
            &req_fg,
            job_my.clone(),
            r(&[("FarmNode", s("ep9"))]),
            "false",
        );
        add(
            "requirements-approved-only-tier",
            &req_fg,
            job_my.clone(),
            r(&[("FarmDataTier", s("approved-only"))]),
            "false",
        );
        add(
            "requirements-static-slot",
            &req_fg,
            job_my.clone(),
            r(&[("PartitionableSlot", None)]),
            "false",
        );
        add(
            "requirements-dynamic-slot",
            &req_fg,
            job_my.clone(),
            r(&[
                ("PartitionableSlot", None),
                ("DynamicSlot", Some("True".into())),
            ]),
            "true",
        );
        // Readiness beside the static token. The rendered ad is
        // already a subset -- `check` warm, `other` cold -- so the
        // exact cases above are the warm half, and these move the
        // one term each. Undefined is the old cron and passes; a
        // ready list without its date stays undefined rather than
        // passing, since only the whole absence is legacy.
        add(
            "requirements-readiness-other-only",
            &req_fg,
            job_my.clone(),
            r(&[
                ("FarmReadyProfiles", s("other")),
                ("FarmUnreadyProfiles", s("check:image-absent")),
            ]),
            "false",
        );
        add(
            "requirements-readiness-empty",
            &req_fg,
            job_my.clone(),
            r(&[("FarmReadyProfiles", s(""))]),
            "false",
        );
        add(
            "requirements-readiness-stale",
            &req_fg,
            job_my.clone(),
            r(&[("FarmReadyObserved", Some("time() - 7200".into()))]),
            "false",
        );
        add(
            "requirements-readiness-future",
            &req_fg,
            job_my.clone(),
            r(&[("FarmReadyObserved", Some("time() + 3600".into()))]),
            "false",
        );
        add(
            "requirements-readiness-zero-date",
            &req_fg,
            job_my.clone(),
            r(&[("FarmReadyObserved", n(0))]),
            "false",
        );
        add(
            "requirements-readiness-undefined-legacy",
            &req_fg,
            job_my.clone(),
            r(&[
                ("FarmReadyProfiles", None),
                ("FarmUnreadyProfiles", None),
                ("FarmReadyObserved", None),
            ]),
            "true",
        );
        add(
            "requirements-readiness-undated",
            &req_fg,
            job_my.clone(),
            r(&[("FarmReadyObserved", None)]),
            "undefined",
        );
        let bg_my = with(Ad::new(), &[("FarmClass", s("batch"))]);
        add(
            "requirements-background-exact",
            &req_bg,
            bg_my.clone(),
            r(&[]),
            "true",
        );
        add(
            "requirements-background-no-legacy",
            &req_bg,
            bg_my.clone(),
            r(&[("FarmProfiles", s("check:batch:none"))]),
            "false",
        );
        // Both startds publish the same sweep through the same
        // mount, so background work meets the same cold store.
        add(
            "requirements-background-readiness-empty",
            &req_bg,
            bg_my.clone(),
            r(&[("FarmReadyProfiles", s(""))]),
            "false",
        );
        add(
            "requirements-background-readiness-undefined-legacy",
            &req_bg,
            bg_my,
            r(&[
                ("FarmReadyProfiles", None),
                ("FarmUnreadyProfiles", None),
                ("FarmReadyObserved", None),
            ]),
            "true",
        );
        // A giveback hold keeps the job off the node that refused it
        // and off nothing else. The slot ad carries no manifest
        // terms, which is the old-cron shape: the elvis makes the
        // hold defined rather than undefined, so the backoff is what
        // settles it. A publication inside the future-skew margin
        // is still the ad that refused, one past it is a fact the
        // refusal couldn't have seen, and an expired hold releases
        // on `time()` alone.
        add(
            "giveback-hold-refusing-node",
            &req_held,
            job_my.clone(),
            r(&[]),
            "false",
        );
        add(
            "giveback-hold-other-node",
            &req_held,
            job_my.clone(),
            r(&[("FarmNode", s("ep2"))]),
            "true",
        );
        add(
            "giveback-hold-stale-publication",
            &req_held,
            job_my.clone(),
            r(&[("FarmManifestsObserved", n(refused + 30))]),
            "false",
        );
        add(
            "giveback-hold-new-publication",
            &req_held,
            job_my.clone(),
            r(&[("FarmManifestsObserved", n(refused + 31))]),
            "true",
        );
        add(
            "giveback-hold-expired",
            &req_expired,
            job_my.clone(),
            r(&[]),
            "true",
        );
        // The manifest terms, over a rendered cron ad for a
        // profile a producer would actually claim -- foreground
        // only, ungoverned, digest-pinned -- rather than the
        // governed mixed-placement machine above. No submit
        // requirement asks for a fingerprint yet, since leased work
        // doesn't exist and inventing its requirement in production
        // would be the wrong slice. These cases pin what the
        // rendered terms have to support when one does: the empty
        // set is defined rather than undefined or an error, the
        // token the cron's own encoder spells matches exactly, and
        // each static term compares directly with its installed
        // counterpart on a fresh foreground ad alone.
        let token = crate::htcondor::manifest_token(
            "check",
            &ManifestAd {
                mode: "hermetic".into(),
                leased: false,
                fingerprint: "a".repeat(64),
                image_digest: "b".repeat(64),
            },
        );
        let mut sv = worker_json(&d, "ep2", "internal", false);
        sv["state_dir"] = json!(d.join("sealed-state"));
        let sealed_cfg: WorkerConfig = serde_json::from_value(sv).unwrap();
        std::fs::create_dir_all(sealed_cfg.state_dir.join("capacity")).unwrap();
        std::fs::write(
            sealed_cfg.state_dir.join("capacity/declared.json"),
            json!({"cpu": 0, "memory": 0, "background": 0, "disk": 0, "slots": 0,
                   "background_slots": 0, "observed_secs": now})
            .to_string(),
        )
        .unwrap();
        std::fs::write(
            sealed_cfg.state_dir.join("capacity/manifests.json"),
            json!({"schema": MANIFESTS_SCHEMA, "observed_secs": now,
                   "config_sha256": "c".repeat(64),
                   "profiles": [{"name": "check", "manifest": {
                       "mode": "hermetic", "leased": false,
                       "fingerprint": "a".repeat(64),
                       "image_digest": "b".repeat(64)}}]})
            .to_string(),
        )
        .unwrap();
        let mut sealed = rendered_ad(&node_attrs(&sealed_cfg, "ep2", "internal"));
        sealed.extend(rendered_ad(&capacity_ad_from(
            &sealed_cfg,
            &"c".repeat(64),
            now as u64,
        )));
        assert_eq!(sealed["FarmManifests"], format!("{token:?}"), "{sealed:?}");
        assert_eq!(sealed["FarmManifestsProfiles"], sealed["FarmProfiles"]);
        assert_eq!(sealed["FarmManifestsLabels"], sealed["FarmLabels"]);
        assert_eq!(sealed["FarmManifestsDataTier"], sealed["FarmDataTier"]);
        assert_eq!(sealed["FarmManifestsGoverned"], sealed["FarmGoverned"]);
        assert_eq!(sealed["FarmVetoed"].as_str(), "False", "{sealed:?}");
        let wants_manifest = format!(
            "(FarmPlacement ?: \"foreground\") =?= \"foreground\" && (time() - FarmManifestsObserved) >= -30 && (time() - FarmManifestsObserved) <= 900 && FarmManifestsProfiles =?= FarmProfiles && FarmManifestsLabels =?= FarmLabels && FarmManifestsDataTier =?= FarmDataTier && FarmManifestsGoverned =?= FarmGoverned && member({token:?}, split(FarmManifests ?: \"\", \",\"))"
        );
        add(
            "manifests-empty-is-defined",
            "FarmManifests =?= \"\" && FarmManifestsObserved =?= 0 && FarmManifestsConfigDigest =?= \"\" && FarmManifestsProfiles =?= \"\" && FarmManifestsLabels =?= \"\" && FarmManifestsDataTier =?= \"\" && FarmManifestsGoverned =?= False",
            m(&[]),
            ordinary.clone(),
            "true",
        );
        add(
            "manifests-empty-matches-nothing",
            &wants_manifest,
            m(&[]),
            ordinary.clone(),
            "false",
        );
        let claimed = |over: &[(&str, Option<String>)]| with(sealed.clone(), over);
        add(
            "manifests-exact-foreground",
            &wants_manifest,
            claimed(&[]),
            ordinary.clone(),
            "true",
        );
        add(
            "manifests-background-refused",
            &wants_manifest,
            claimed(&[("FarmPlacement", s("background"))]),
            ordinary.clone(),
            "false",
        );
        add(
            "manifests-wrong-fingerprint",
            &wants_manifest,
            claimed(&[(
                "FarmManifests",
                s(&token.replace(&"a".repeat(64), &"d".repeat(64))),
            )]),
            ordinary.clone(),
            "false",
        );
        add(
            "manifests-stale",
            &wants_manifest,
            claimed(&[("FarmManifestsObserved", n(now - 7200))]),
            ordinary.clone(),
            "false",
        );
        // Hours ahead, so the `>= -30` term is the only thing that
        // can settle it: the age bound alone is satisfied by any
        // future stamp.
        add(
            "manifests-future",
            &wants_manifest,
            claimed(&[("FarmManifestsObserved", n(now + 7200))]),
            ordinary.clone(),
            "false",
        );
        // The config moved after templates were installed. Each
        // drift keeps the honest token, so only its equality can
        // refuse the claim.
        add(
            "manifests-profile-drift",
            &wants_manifest,
            claimed(&[("FarmManifestsProfiles", s("check:ci:foreground:host"))]),
            ordinary.clone(),
            "false",
        );
        add(
            "manifests-governor-drift",
            &wants_manifest,
            claimed(&[("FarmManifestsGoverned", Some("True".into()))]),
            ordinary.clone(),
            "false",
        );
        add(
            "manifests-absent-old-cron",
            &wants_manifest,
            claimed(&[
                ("FarmManifests", None),
                ("FarmManifestsObserved", None),
                ("FarmManifestsConfigDigest", None),
                ("FarmManifestsProfiles", None),
                ("FarmManifestsLabels", None),
                ("FarmManifestsDataTier", None),
                ("FarmManifestsGoverned", None),
            ]),
            ordinary.clone(),
            "false",
        );
        assert_eq!(
            cases.iter().map(|c| c.0).collect::<BTreeSet<_>>().len(),
            cases.len(),
            "a case name repeats, so its fixtures would overwrite another's"
        );

        // One container for the whole matrix. A podman run per case
        // would make startup, not evaluation, the test's cost, and
        // the script keeps each expression in its own file so quotes
        // and dollars travel as one argument.
        let fixtures = d.join("classad-check");
        std::fs::create_dir_all(&fixtures).unwrap();
        let ad_text = |ad: &Ad| {
            let mut text = "[\n".to_string();
            for (k, v) in ad {
                text += &format!("{k} = {v};\n");
            }
            text += "]\n";
            text
        };
        for (name, expr, my, target, _) in &cases {
            std::fs::write(fixtures.join(format!("{name}.expr")), expr).unwrap();
            std::fs::write(fixtures.join(format!("{name}.my")), ad_text(my)).unwrap();
            std::fs::write(fixtures.join(format!("{name}.target")), ad_text(target)).unwrap();
        }
        std::fs::write(
            fixtures.join("names"),
            cases
                .iter()
                .map(|c| format!("{}\n", c.0))
                .collect::<String>(),
        )
        .unwrap();
        std::fs::write(
            fixtures.join("run.sh"),
            r#"#!/bin/sh
bin=$1
dir=$2
while IFS= read -r name; do
  expr=$(cat "$dir/$name.expr")
  out=$("$bin" -file "$dir/$name.my" -target-file "$dir/$name.target" -quiet "$expr" 2>"$dir/$name.err")
  rc=$?
  printf '%s\t%s\t%s\n' "$name" "$rc" "$out"
done < "$dir/names"
"#,
        )
        .unwrap();
        let output = match &evaluator {
            Evaluator::Direct(path) => run(std::process::Command::new("/bin/sh")
                .arg(fixtures.join("run.sh"))
                .arg(path)
                .arg(&fixtures)),
            Evaluator::Podman(image) => run(std::process::Command::new("podman")
                .args([
                    "run",
                    "--rm",
                    "--pull=never",
                    "--network=none",
                    "--userns=keep-id",
                    "-v",
                ])
                .arg(format!("{0}:{0}:Z", fixtures.display()))
                .args(["--entrypoint", "/bin/sh", image.as_str()])
                .arg(fixtures.join("run.sh"))
                .arg("/usr/bin/classad_eval")
                .arg(&fixtures)),
        }
        .unwrap_or_else(|e| panic!("the classad evaluator wouldn't run: {e}"));
        assert!(
            output.status.success(),
            "the classad evaluator exited {}: {}\n{}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim(),
            String::from_utf8_lossy(&output.stdout)
        );
        let stdout = String::from_utf8(output.stdout).unwrap();
        let mut got: BTreeMap<String, (String, String)> = BTreeMap::new();
        for line in stdout.lines() {
            let mut parts = line.splitn(3, '\t');
            if let Some(name) = parts.next() {
                got.insert(
                    name.to_string(),
                    (
                        parts.next().unwrap_or_default().to_string(),
                        parts.next().unwrap_or_default().to_string(),
                    ),
                );
            }
        }
        // Every case reported at once, since one precedence change
        // usually moves several and the set is the diagnosis.
        let failures: Vec<String> = cases
            .iter()
            .filter_map(|(name, expr, _, _, want)| match got.get(*name) {
                Some((rc, value)) if rc.as_str() == "0" && value.as_str() == *want => None,
                other => Some(format!(
                    "{name}: want {want}, got {other:?}, stderr {}, expression {expr}",
                    std::fs::read_to_string(fixtures.join(format!("{name}.err")))
                        .unwrap_or_default()
                        .trim()
                )),
            })
            .collect();
        assert!(
            failures.is_empty(),
            "{} of {} classad cases didn't evaluate as expected, fixtures in {}:\n{}",
            failures.len(),
            cases.len(),
            fixtures.display(),
            failures.join("\n")
        );
        eprintln!(
            "classad_eval: {} generated-expression cases evaluated as expected",
            cases.len()
        );
    }

    #[test]
    fn capacity_ad_reflects_desktop_presence_and_gpu_budget() {
        let dir = std::env::temp_dir().join(format!("farmd-pool-presence-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let state = dir.join("state");
        std::fs::create_dir_all(state.join("capacity")).unwrap();
        let observed = 1_797_800_000u64;
        std::fs::write(
            state.join("capacity/declared.json"),
            json!({
                "cpu": 0, "memory": 0, "background": 0, "disk": 0,
                "slots": 0, "background_slots": 0, "observed_secs": observed
            })
            .to_string(),
        )
        .unwrap();
        let pfile = dir.join("presence.json");
        let cfg_file = dir.join("worker.json");
        let gpu_16g: u64 = 16 * 1024 * 1024 * 1024;
        std::fs::write(
            &cfg_file,
            json!({
                "state_dir": &state,
                "slots": 16,
                "cpus": 16,
                "memory_bytes": 64u64 * 1024 * 1024 * 1024,
                "disk_bytes": 100u64 * 1024 * 1024 * 1024,
                "gpu_memory_bytes": gpu_16g,
                "presence_files": [&pfile],
                "profiles": {"p": {"argv": ["/bin/true"], "classes": ["ci"]}}
            })
            .to_string(),
        )
        .unwrap();
        let cfg = worker::load_config(&cfg_file).unwrap();

        // Full applies the configured envelope rather than all hardware.
        let idle = tray::presence_snapshot_for(
            Some(10 * 60 * 1000),
            &tray::ControlState::default_full(),
            observed * 1000,
        );
        std::fs::write(&pfile, serde_json::to_vec(&idle).unwrap()).unwrap();
        let ad_idle = capacity_ad_from(&cfg, &"c".repeat(64), observed);
        assert!(ad_idle.contains("FarmVetoed = False\n"), "{ad_idle}");
        // By default Full is as many CPUs as the machine has.
        let full = crate::policy::ModePolicy::default()
            .full
            .cpus
            .min(cfg.cpus as u32);
        assert!(
            ad_idle.contains(&format!("FarmEnvelopeCpus = {full}\n")),
            "{ad_idle}"
        );
        assert!(
            ad_idle.contains("FarmEnvelopeMemoryMiB = 49152\n"),
            "{ad_idle}"
        );
        assert!(ad_idle.contains("FarmBudgetPercent = 100\n"), "{ad_idle}");
        assert!(
            ad_idle.contains("FarmBudgetReason = \"desktop-idle\"\n"),
            "{ad_idle}"
        );
        assert!(
            ad_idle.contains(&format!("FarmGpuMemoryBytes = {gpu_16g}\n")),
            "{ad_idle}"
        );
        assert!(
            ad_idle.contains(&format!("FarmFreeGpuMemoryBytes = {}\n", 14u64 << 30)),
            "{ad_idle}"
        );

        // Active uses the Light envelope and advertises no runnable GPU
        // capacity when that policy freezes GPU jobs.
        let active = tray::presence_snapshot_for(
            Some(5_000),
            &tray::ControlState::default_full(),
            observed * 1000,
        );
        std::fs::write(&pfile, serde_json::to_vec(&active).unwrap()).unwrap();
        let ad_active = capacity_ad_from(&cfg, &"c".repeat(64), observed);
        assert!(ad_active.contains("FarmVetoed = False\n"), "{ad_active}");
        assert!(ad_active.contains("FarmEnvelopeCpus = 6\n"), "{ad_active}");
        assert!(
            ad_active.contains("FarmEnvelopeMemoryMiB = 24576\n"),
            "{ad_active}"
        );
        assert!(
            ad_active.contains("FarmBudgetPercent = 50\n"),
            "{ad_active}"
        );
        assert!(
            ad_active.contains("FarmBudgetReason = \"desktop-active\"\n"),
            "{ad_active}"
        );
        assert!(
            ad_active.contains("FarmFreeGpuMemoryBytes = 0\n"),
            "{ad_active}"
        );

        // Paused -> 0% CPU, 0 GPU, FarmVetoed = True
        let mut paused_ctrl = tray::ControlState::default_full();
        paused_ctrl.apply_action("pause-1h", observed * 1000);
        let paused = tray::presence_snapshot_for(Some(0), &paused_ctrl, observed * 1000);
        std::fs::write(&pfile, serde_json::to_vec(&paused).unwrap()).unwrap();
        let ad_paused = capacity_ad_from(&cfg, &"c".repeat(64), observed);
        assert!(ad_paused.contains("FarmVetoed = True\n"), "{ad_paused}");
        assert!(ad_paused.contains("FarmEnvelopeCpus = 0\n"), "{ad_paused}");
        assert!(ad_paused.contains("FarmBudgetPercent = 0\n"), "{ad_paused}");
        assert!(
            ad_paused.contains("FarmBudgetReason = \"paused\"\n"),
            "{ad_paused}"
        );
        assert!(
            ad_paused.contains("FarmFreeGpuMemoryBytes = 0\n"),
            "{ad_paused}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pool_templates_zero_negotiator_pre_job_rank_and_publish_cached_oci_digests() {
        let d = dir("oci-rank-702");
        let (p, _) = pool(&d);
        let t = pool_templates(&p).unwrap();
        assert!(
            t.contains("NEGOTIATOR_PRE_JOB_RANK = 0\n"),
            "missing NEGOTIATOR_PRE_JOB_RANK = 0 so job rank can decide (#702):\n{t}"
        );

        let state = d.join("state");
        std::fs::create_dir_all(state.join("capacity")).unwrap();
        let cfg_file = d.join("w.json");
        std::fs::write(
            &cfg_file,
            json!({
                "state_dir": &state,
                "data_tier": "internal",
                "slots": 2,
                "cpus": 4,
                "memory_bytes": 8u64 << 30,
                "disk_bytes": 10u64 << 30,
                "profiles": {"p": {"argv": ["/bin/true"], "classes": ["ci"]}}
            })
            .to_string(),
        )
        .unwrap();
        let cfg = worker::load_config(&cfg_file).unwrap();
        let observed = 1_700_000_000u64;
        std::fs::write(
            state.join("capacity/declared.json"),
            json!({"cpu":0,"memory":0,"background":0,"disk":0,"slots":0,"background_slots":0,"observed_secs":observed})
                .to_string(),
        )
        .unwrap();

        // Missing file emits empty attribute rather than leaving stale ad values.
        let empty_ad = capacity_ad_from(&cfg, &"c".repeat(64), observed);
        assert!(
            empty_ad.contains("FarmCachedOciDigests = \"\"\n"),
            "{empty_ad}"
        );

        // Fresh digests are sorted, deduplicated, and bad entries are dropped.
        let d1 = "1".repeat(64);
        let d2 = "a".repeat(64);
        publish_cached_oci_digests(
            &cfg,
            observed,
            vec![d2.clone(), "not-a-digest".into(), d1.clone(), d2.clone()],
        );
        let warm_ad = capacity_ad_from(&cfg, &"c".repeat(64), observed + 10);
        assert!(
            warm_ad.contains(&format!("FarmCachedOciDigests = \"{d1},{d2}\"\n")),
            "{warm_ad}"
        );

        // Stale publication clears back to empty.
        let stale_ad = capacity_ad_from(&cfg, &"c".repeat(64), observed + READINESS_STALE_SECS + 1);
        assert!(
            stale_ad.contains("FarmCachedOciDigests = \"\"\n"),
            "{stale_ad}"
        );

        // Future-dated publication beyond skew allowance clears back to empty.
        publish_cached_oci_digests(&cfg, observed + READINESS_FUTURE_SECS + 5, vec![d1]);
        let future_ad = capacity_ad_from(&cfg, &"c".repeat(64), observed);
        assert!(
            future_ad.contains("FarmCachedOciDigests = \"\"\n"),
            "{future_ad}"
        );

        let _ = std::fs::remove_dir_all(&d);
    }
}
