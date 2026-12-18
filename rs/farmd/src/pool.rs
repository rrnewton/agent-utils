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

use crate::htcondor::startd_attrs_from;
use crate::worker::{self, WorkerConfig};
use crate::*;
use serde::Deserialize;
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
            .any(|p| p.to_string_lossy().chars().any(|c| c.is_whitespace() || c.is_control() || "$`\"'\\;|&<>(){}".contains(c)))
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
    let mut judge = |name: &str, address: &str, port: u16| -> Result<(), String> {
        let ip: IpAddr = address
            .parse()
            .map_err(|_| bad_pool(format!("{name}: address must be an IP literal")))?;
        if ip.is_ipv6() != server_ip.is_ipv6() {
            return Err(bad_pool(format!(
                "{name}: address family differs from the server's; one pool, one family"
            )));
        }
        if !safe_id(name) || name.contains('.') || !names.insert(name.to_ascii_lowercase()) {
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
    judge(&cfg.server.name, &cfg.server.address, cfg.server.port)?;
    let base = path.parent().unwrap_or(Path::new("."));
    let mut workers = Vec::new();
    for node in &cfg.nodes {
        judge(&node.name, &node.address, node.port)?;
        let worker_path = if node.worker_config.is_absolute() {
            node.worker_config.clone()
        } else {
            base.join(&node.worker_config)
        };
        let w = worker::load_config(&worker_path)
            .map_err(|e| bad_pool(format!("{}: {e}", node.name)))?;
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
        if let Some(veto) = &w.veto_file {
            if !veto.starts_with(cfg.state_root.join(&node.name)) {
                return Err(bad_pool(format!(
                    "{}: veto_file must live under {}/{} so the capacity cron in the container can see it",
                    node.name,
                    cfg.state_root.display(),
                    node.name
                )));
            }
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
        workers.push(w);
    }
    Ok(Checked {
        cfg,
        workers,
        ephemeral,
    })
}

/// The startd-cron capacity ad: what this box promises right now, in
/// the units `START` compares requests against. The veto closes
/// admission before matching rather than in the wrapper, where a
/// refusal burns one of the job's attempts. `FarmCapacityObserved`
/// changes on every run, so `If_Changed` republishes each period and
/// the staleness bound in `START` is what a dead cron runs into.
pub fn capacity_ad(worker_config: &Path) -> Result<String, String> {
    let cfg = worker::load_config(worker_config)?;
    Ok(capacity_ad_from(&cfg, crate::now_ms() / 1000))
}

fn capacity_ad_from(cfg: &WorkerConfig, observed: u64) -> String {
    let vetoed = cfg.veto_file.as_ref().is_some_and(|v| v.exists());
    let millicores = cfg.cpu_millicores.unwrap_or(cfg.cpus * 1000);
    format!(
        // Daemon ClassAd hook output: attributes, then a lone dash
        // ending the ad (manual, startd cron job output).
        "FarmCapacityObserved = {observed}\n\
         FarmVetoed = {}\n\
         FarmEnvelopeCpus = {}\n\
         FarmEnvelopeMemoryMiB = {}\n\
         FarmEnvelopeDiskKiB = {}\n\
         FarmSlots = {}\n-\n",
        if vetoed { "True" } else { "False" },
        millicores / 1000,
        cfg.memory_bytes >> 20,
        cfg.disk_bytes >> 10,
        cfg.slots,
    )
}

/// One slot type's `START`: the class it takes, the classification
/// its tier admits, and a capacity ad fresh enough to trust. Every
/// term is a requirement, since `Rank` can't enforce a boundary, and
/// an absent cron attribute leaves the expression undefined, which
/// matches nothing. That's the safe reading of a box whose first
/// capacity run hasn't happened.
fn start_expr(class_backfill: bool, tier: &str, staleness: u64) -> String {
    format!(
        "{} \
         && FarmVetoed =?= False \
         && (time() - FarmCapacityObserved) >= -30 \
         && (time() - FarmCapacityObserved) <= {staleness} \
         && (NumDynamicSlots is undefined || NumDynamicSlots < FarmSlots) \
         && TARGET.RequestCpus <= FarmEnvelopeCpus \
         && TARGET.RequestMemory <= FarmEnvelopeMemoryMiB \
         && TARGET.RequestDisk <= FarmEnvelopeDiskKiB",
        crate::htcondor::start_clauses(class_backfill, tier)
    )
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
    let mut clauses = vec![
        "(TARGET.AuthenticatedIdentity is undefined)".to_string(),
        "(TARGET.AuthenticatedIdentity == \"condor@family\")".to_string(),
        format!("(TARGET.AuthenticatedIdentity == \"condor@{domain}\")"),
    ];
    for n in &cfg.nodes {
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
        .map(|n| format!("{}@{domain}", n.name))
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
         SEC_DEFAULT_AUTHENTICATION_METHODS = IDTOKENS\n\
         SEC_DEFAULT_SESSION_DURATION = 3600\n\
         SEC_ENABLE_MATCH_PASSWORD_AUTHENTICATION = True\n\
         SEC_ENABLE_REMOTE_ADMINISTRATION = False\n\
         SEC_ENABLE_TOKEN_REQUEST = False\n\
         SEC_ENABLE_TOKEN_FETCH = False\n\
         SEC_ACCEPT_CAPABILITY_TOKENS = False\n\
         COLLECTOR_DEBUG = D_ALWAYS D_ERROR D_STATUS D_MACHINE\n\
         ALLOW_READ = {user}@{domain} condor@{domain}\n\
         DENY_READ = {eps}\n\
         ALLOW_CLIENT = {user}@{domain} condor@{domain} {eps} condor@password\n\
         ALLOW_WRITE = {user}@{domain}\n\
         ALLOW_NEGOTIATOR = condor@{domain}\n\
         ALLOW_ADVERTISE_STARTD = {eps}\n\
         ALLOW_ADVERTISE_MASTER = {eps} condor@{domain}\n\
         ALLOW_ADVERTISE_SCHEDD = condor@{domain}\n\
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
    let attrs: String = startd_attrs_from(w, &node.name)
        .unwrap()
        .lines()
        .filter(|l| !l.contains("_START ="))
        .map(|l| format!("{l}\n"))
        .collect();
    let backfill = if node.backfill {
        format!(
            "SLOT_TYPE_2 = cpus={cpus}, memory={memory}, disk={disk}\n\
             SLOT_TYPE_2_PARTITIONABLE = True\n\
             SLOT_TYPE_2_BACKFILL = True\n\
             NUM_SLOTS_TYPE_2 = 1\n\
             SLOT_TYPE_2_START = {}\n\
             SLOT_TYPE_2_PREEMPT = size(ResourceConflict?:\"\") > 0\n",
            start_expr(true, tier, cfg.capacity_staleness_secs)
        )
    } else {
        String::new()
    };
    format!(
        "{attrs}\
         USER_JOB_WRAPPER = {root}/launcher-wrapper\n\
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
         STARTD_CRON_FARMD_CAPACITY_EXECUTABLE = {root}/capacity-cron\n\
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
        start = start_expr(false, tier, cfg.capacity_staleness_secs),
        quantum = cfg.memory_quantum_mib,
    )
}

fn podman_unit(cfg: &PoolConfig, name: &str, what: &str) -> String {
    let root = cfg.state_root.join(name);
    let root = root.display();
    let farmd = cfg.farmd_binary.display();
    format!(
        "[Unit]\n\
         Description=farmd HTCondor {what} ({name})\n\
         After=network-online.target\n\n\
         [Service]\n\
         # The image is pulled out of band and pinned by digest;\n\
         # --pull=never keeps a registry outage or a moved tag from\n\
         # changing the daemon under a running queue.\n\
         ExecStartPre=/usr/bin/mkdir -p {root}/run/condor {root}/log/condor \
\
         \x20 {root}/lock/condor {root}/lib/condor/spool {root}/lib/condor/execute \
\
         \x20 {root}/passwords.d {root}/tokens.d\n\
         ExecStart=/usr/bin/podman run --rm --name farmd-condor-{name} --pull=never \\\n\
         \x20 --init --network=host --userns=keep-id \\\n\
         \x20 -v {root}:{root}:Z -v {farmd}:{farmd}:ro \\\n\
         \x20 -e CONDOR_CONFIG={root}/condor_config -e HOME={root} \\\n\
         \x20 -e USER={user} --entrypoint /usr/sbin/condor_master \\\n\
         \x20 {image} -f\n\
         ExecStop=/usr/bin/podman stop farmd-condor-{name}\n\
         Restart=on-failure\n\
         RestartSec=10\n\
         TimeoutStopSec=120\n\n\
         [Install]\n\
         WantedBy=default.target\n",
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
         \x20 /usr/bin/podman run --rm --pull=never --network=host --userns=keep-id \\\n\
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
    for n in &cfg.nodes {
        out += &format!(
            "mkdir -p {root}/{}/tokens.d {root}/{}/passwords.d\n\
             mint {}@{domain} {root}/{}/tokens.d/tok ADVERTISE_STARTD ADVERTISE_MASTER\n",
            n.name, n.name, n.name, n.name
        );
    }
    out += "# Copy each node's tokens.d/tok to that node alone. Rotate by\n\
            # removing a token file and rerunning; the lifetime above is\n\
            # the longest a leaked node token stays useful.\n";
    out
}

fn shim(cfg: &PoolConfig, tool: &str) -> String {
    let root = cfg.state_root.display();
    format!(
        "#!/bin/sh\n\
         # farmd calls the real tool in the pinned image; the spool it\n\
         # names lives under the state root, which is the one tree the\n\
         # container sees.\n\
         W=\"$PWD\"; case \"$W\" in {root}|{root}/*) ;; *) W={root};; esac\n\
         exec /usr/bin/podman run --rm --pull=never --network=host --userns=keep-id \\\n\
         \x20 -v {root}:{root}:Z -w \"$W\" -e HOME={root}/usr -e USER={user} \\\n\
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
        podman_unit(&cfg, &cfg.server.name, "server"),
    ));
    // The client config the tools run under. It starts no daemon, so
    // its address is the server's and its port is nobody's.
    files.push((
        format!("{root}/usr/condor_config"),
        common(&cfg, "usr", &cfg.server.address, "MASTER"),
    ));
    for (node, w) in cfg.nodes.iter().zip(&workers) {
        let n = &node.name;
        files.push((
            format!("{root}/{n}/condor_config"),
            common(&cfg, n, &node.address, "MASTER, STARTD") + &node_extra(&cfg, node, w),
        ));
        files.push((
            format!("~/.config/systemd/user/farmd-condor-{n}.service"),
            podman_unit(&cfg, n, "execute node"),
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
                 ExecStart={farmd} htcondor launcher --config {root}/{n}/worker.json \\\n\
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
            format!("{root}/{n}/launcher-wrapper  (mode 755)"),
            format!(
                "#!/bin/sh\n\
                 # USER_JOB_WRAPPER inside the startd container. The\n\
                 # transferred executable is ignored, as it always was;\n\
                 # this sends the scratch directory and nothing else.\n\
                 exec {farmd} htcondor launch --socket {root}/{n}/launcher/launcher.sock\n"
            ),
        ));
        files.push((
            format!("{root}/{n}/capacity-cron  (mode 755)"),
            format!(
                "#!/bin/sh\n\
                 # Startd cron passes its job name first, so drop it here\n\
                 # rather than teaching farmd a phantom argument.\n\
                 shift\n\
                 exec {farmd} htcondor capacity-ad --config {root}/{n}/worker.json\n"
            ),
        ));
    }
    files.push((
        format!("{root}/mint-tokens  (mode 755, server host only)"),
        token_script(&cfg),
    ));
    for tool in [
        "condor_submit",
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
         # image on every host, copy each node's worker config to\n\
         # {root}/<node>/worker.json, run mint-tokens on the server\n\
         # and move each node token to its node alone, place these\n\
         # files, and start the launcher before its startd. HTCondor\n\
         # suffixes the real hostname onto the schedd name, so read it\n\
         # from `condor_status -schedd -af Name` once the server is up\n\
         # and put that exact name in backend.json's schedd field. Then ask\n\
         # `farmd htcondor pool-check --backend-config {root}/backend.json`\n\
         # and believe it over the daemon logs: a node whose shared\n\
         # port never bound still advertises, without an address.\n\
         #\n\
         # Nothing here switches a backend default, and no object-store\n\
         # plugin is configured. The host-store plugin seam is where one\n\
         # belongs once bucket ownership and consent are decided; job-\n\
         # supplied transfer plugins stay disabled either way.\n",
        ephemeral.0, ephemeral.1, cfg.capacity_staleness_secs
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

#[derive(Default, Clone, Copy)]
struct Declared {
    millicores: u64,
    memory: u64,
    disk: u64,
    backfill: bool,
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
/// state before matching.
pub struct Launcher {
    config: PathBuf,
    node: String,
    socket: PathBuf,
    execute_root: PathBuf,
    log: Option<PathBuf>,
    program: PathBuf,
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
        })
    }

    /// Bind the socket and answer until the process stops.
    pub fn serve(&self) -> Result<(), String> {
        use std::os::unix::fs::PermissionsExt;
        if !safe_id(&self.node) {
            return Err(format!("bad-id: node {:?} must be a safe id", self.node));
        }
        let cfg = worker::load_config(&self.config)?;
        startd_attrs_from(&cfg, &self.node)?;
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
                            backfill: false,
                        },
                    );
                }
            }
        }
        let state: Arc<Mutex<BTreeMap<PathBuf, Declared>>> = Arc::new(Mutex::new(seeded));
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
fn declared(scratch: &Path, cfg: &WorkerConfig) -> (String, Declared, u64, Option<String>) {
    let text = std::fs::read(scratch.join("farmd-job.json"))
        .ok()
        .filter(|b| b.len() <= 1 << 20);
    let Some(v) = text.and_then(|b| serde_json::from_slice::<Value>(&b).ok()) else {
        return (String::new(), Declared::default(), 0, None);
    };
    let job = &v["job"];
    let spec = &job["spec"];
    let r = &spec["resources"];
    let get = |v: &Value| v.as_u64().unwrap_or(0);
    let profile = spec["profile"].as_str().unwrap_or_default();
    // Arbitrary work is container work by its shape, never by a
    // local profile lookup it doesn't have. The envelope isn't
    // authenticated here -- the wrapper verifies the signature --
    // so this only decides which door the attempt takes, and the
    // wrapper refuses the shape until the HTCondor slice runs it.
    let container = spec["arbitrary"].is_object()
        || cfg
            .profiles
            .get(profile)
            .is_some_and(|p| p.executor.kind == "podman");
    (
        job["id"].as_str().unwrap_or_default().into(),
        Declared {
            millicores: r["cpu_millicores"].as_u64().unwrap_or_else(|| get(&r["cpus"]) * 1000),
            memory: get(&r["memory_bytes"]),
            // The priced scratch, not the declaration alone: a
            // zero-disk job still lands an input, a log, and an
            // upload. This bounds admission, not writes, since an
            // ungoverned container has no hard disk quota.
            disk: get(&r["disk_bytes"]).max(
                get(&v["upload_quota_bytes"])
                    .saturating_add(get(&v["log_cap_bytes"]))
                    .saturating_add(64 << 20),
            ),
            backfill: spec["class"].as_str() == Some("backfill"),
        },
        get(&spec["timeout_secs"]),
        (!container && cfg.profiles.contains_key(profile))
            .then(|| format!("launcher-container-required: profile {profile} isn't Podman work, and a host job here could read a daemon's environ and the family secret in it")),
    )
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

impl Launcher {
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
        if scratch == root || !scratch.starts_with(root) {
            return refuse("scratch outside the execute root".into());
        }
        let cfg = match worker::load_config(&self.config) {
            Ok(c) => c,
            Err(e) => {
                let rc = crate::htcondor::refuse_scratch(&scratch, &self.node, &e);
                return (rc, String::new(), e, String::new());
            }
        };
        let (job, want, timeout_secs, not_container) = declared(&scratch, &cfg);
        if let Some(why) = not_container {
            let rc = crate::htcondor::refuse_scratch(&scratch, &self.node, &why);
            return (rc, String::new(), why, job);
        }
        let totals = Declared {
            millicores: cfg.cpu_millicores.unwrap_or(cfg.cpus * 1000),
            memory: cfg.memory_bytes,
            disk: cfg.disk_bytes,
            backfill: false,
        };
        // A primary job can arrive inside the vacate window of the
        // backfill it displaced, through no fault of its own. Wait
        // out that window, bounded, rather than refusing it and
        // spending an attempt; anything else refuses at once.
        let wait_until = Instant::now() + Duration::from_secs(210);
        loop {
            let refusal = {
                let mut running = state.lock().unwrap();
                let sum = running.values().fold(Declared::default(), |a, b| Declared {
                    millicores: a.millicores.saturating_add(b.millicores),
                    memory: a.memory.saturating_add(b.memory),
                    disk: a.disk.saturating_add(b.disk),
                    backfill: a.backfill || b.backfill,
                });
                if running.contains_key(&scratch) {
                    return (
                        97,
                        String::new(),
                        "launcher-duplicate: this scratch already has an attempt in flight".into(),
                        job,
                    );
                }
                let why = if running.len() as u64 >= cfg.slots {
                    Some(format!(
                        "launcher-quota: {} attempts in flight against {} slots",
                        running.len(),
                        cfg.slots
                    ))
                } else if sum.millicores.saturating_add(want.millicores) > totals.millicores
                    || sum.memory.saturating_add(want.memory) > totals.memory
                    || (totals.disk > 0 && sum.disk.saturating_add(want.disk) > totals.disk)
                {
                    Some(format!(
                        "launcher-quota: declared {}m/{}B/{}B in flight plus this job's {}m/{}B/{}B leaves the worker's {}m/{}B/{}B",
                        sum.millicores, sum.memory, sum.disk,
                        want.millicores, want.memory, want.disk,
                        totals.millicores, totals.memory, totals.disk
                    ))
                } else {
                    None
                };
                match why {
                    None => {
                        running.insert(scratch.clone(), want);
                        None
                    }
                    Some(w) => Some((w, sum.backfill)),
                }
            };
            let Some((why, backfill_in_flight)) = refusal else {
                break;
            };
            if want.backfill
                || !backfill_in_flight
                || Instant::now() >= wait_until
                || client_gone(stream)
            {
                let rc = crate::htcondor::refuse_scratch(&scratch, &self.node, &why);
                return (rc, String::new(), why, job);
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
        let risk = self.socket.with_file_name(format!(
            "risk-{}",
            &sha256_hex(scratch.display().to_string().as_bytes())[..16]
        ));
        if risk.exists() {
            // Never cleared for a new attempt at the same scratch:
            // the file is unproven custody, and this scratch keeps
            // its envelope in `state` beside the refusal.
            let why = "container-custody-unproven: spawn risk from an earlier attempt still stands, so nothing runs here".to_string();
            let rc = crate::htcondor::refuse_scratch(&scratch, &self.node, &why);
            return (rc, String::new(), why, job);
        }
        let out = run_wrapper(
            &self.program,
            &self.config,
            &self.node,
            &scratch,
            bound,
            stream,
            &risk,
        );
        if !out.3 {
            let _ = std::fs::remove_file(&risk);
            state.lock().unwrap().remove(&scratch);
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

fn run_wrapper(
    program: &Path,
    config: &Path,
    node: &str,
    scratch: &Path,
    bound: Duration,
    stream: &std::os::unix::net::UnixStream,
    risk: &Path,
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
        cmd.pre_exec(|| {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) != 0 {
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
                return (
                    status.code().unwrap_or(97),
                    String::from_utf8_lossy(&out_t.join().unwrap_or_default()).into_owned(),
                    format!("{err} {reason}"),
                    hold,
                );
            }
            Ok(None)
                if Instant::now() >= deadline || {
                    evicted = client_gone(stream);
                    evicted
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
                let why = if evicted {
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
                // holds its envelope.
                let result =
                    std::fs::read_to_string(scratch.join("farmd-result.json")).unwrap_or_default();
                let hold = custody_held(scratch, risk);
                let why = if hold {
                    format!("{why}; container-custody-unproven: envelope held")
                } else {
                    why
                };
                let why = format!(
                    "{why} {}",
                    serde_json::from_str::<Value>(&result)
                        .ok()
                        .and_then(|v| v["reason"].as_str().map(String::from))
                        .unwrap_or_default()
                );
                let rc = if result.trim().is_empty() {
                    crate::htcondor::refuse_scratch(scratch, node, &why)
                } else {
                    75
                };
                return (rc, String::new(), why, hold);
            }
            Ok(None) => {
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(e) => return (97, String::new(), format!("launcher: {e}"), true),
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

    fn worker_json(dir: &Path, name: &str, tier: &str, veto: bool) -> Value {
        json!({"state_dir": dir.join(format!("{name}-state")), "slots": 4, "cpus": 8,
            "memory_bytes": 17179869184u64, "disk_bytes": 20000000000u64,
            "labels": ["linux"], "data_tier": tier,
            "veto_file": veto.then(|| format!("/srv/pool/{name}/veto")),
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
            // undefined clauses the collector needs for its own ads.
            "COLLECTOR_REQUIREMENTS = (TARGET.AuthenticatedIdentity is undefined) || (TARGET.AuthenticatedIdentity == \"condor@family\")",
            "regexp(\"^(slot[0-9]+(_[0-9]+)?@)?ep1[.]pool[.]invalid(@.*)?$\", TARGET.Name)",
            "IGNORE_INVALIDATE = True",
            "ALLOW_ADVERTISE_STARTD = ep1@pool.invalid ep2@pool.invalid\n",
            "ALLOW_WRITE = operator@pool.invalid\n",
            "DENY_READ = ep1@pool.invalid ep2@pool.invalid\n",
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
            "WANT_VACATE = True",
            "NumDynamicSlots < FarmSlots",
            ">= -30",
            "STARTER_DISABLE_USER_SUPPLIED_TRANSFER_PLUGINS = True",
            "CGROUP_MEMORY_LIMIT_POLICY = none",
            "--pull=never",
            "printed, not installed",
            "pool-check",
        ] {
            assert!(t.contains(want), "missing {want}:\n{t}");
        }
        assert!(!t.contains("MyType"), "a clause keyed on MyType:\n{t}");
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
        ] as [(fn(&mut Value), &str); 6]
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
        let p = d.join("worker.json");
        std::fs::write(&p, w.to_string()).unwrap();
        let ad = capacity_ad(&p).unwrap();
        assert!(ad.contains("FarmVetoed = False"), "{ad}");
        assert!(ad.contains("FarmEnvelopeCpus = 8"), "{ad}");
        assert!(ad.contains("FarmSlots = 4\n-\n"), "{ad}");
        std::fs::write(d.join("veto"), "veto\n").unwrap();
        assert!(capacity_ad(&p).unwrap().contains("FarmVetoed = True"));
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

    fn ask(socket: &Path, scratch: &Path) -> Value {
        let mut s = std::os::unix::net::UnixStream::connect(socket).unwrap();
        s.write_all(format!("{}\n", json!({"cwd": scratch})).as_bytes())
            .unwrap();
        let mut b = Vec::new();
        s.read_to_end(&mut b).unwrap();
        serde_json::from_slice(&b).unwrap()
    }

    #[test]
    fn the_launcher_bounds_what_actually_runs_here() {
        use std::os::unix::fs::PermissionsExt;
        let d = dir("launcher");
        let root = d.join("execute");
        std::fs::create_dir_all(&root).unwrap();
        let mut w = worker_json(&d, "ep1", "internal", false);
        w["slots"] = json!(2);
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
        ] {
            let mut v = base.clone();
            v["nodes"][0]["name"] = json!(a);
            v["nodes"][1]["name"] = json!(b);
            v["operator_user"] = json!(op);
            std::fs::write(&p, v.to_string()).unwrap();
            assert!(pool_templates(&p).is_err(), "{a} {b} {op}");
        }
    }
}
