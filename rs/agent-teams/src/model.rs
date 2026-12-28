//! The read-only model (phase P1): `teams.json`, `routes.d/*.json` and per-host
//! `declaration.json`, parsed as typed views over the raw JSON so `comment` and
//! `notes` survive machine rewrites (design sections 5 and 6).

use crate::jsonfile::{check_schema, read_json, unknown_keys, DataError, DataResult};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// A team name must match `^[a-z0-9-]{1,32}$` (design section 5).
pub fn valid_team_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 32
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// A host key must fit the team-tag grammar (design section 8.1):
/// starts alphanumeric, then alphanumerics, `-` or `.`, at most 63 bytes.
pub fn valid_host_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    match bytes.next() {
        Some(b) if b.is_ascii_lowercase() || b.is_ascii_digit() => {}
        _ => return false,
    }
    name.len() <= 63
        && bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'.')
}

/// One contact of a team entry: a destination with its own dedupe authority.
#[derive(Debug, Clone, PartialEq)]
pub enum Contact {
    /// The entry host's `agent-teams accept`, whatever its deliverer.
    Host,
    /// An agent-runtime session reached through a session-mode command route.
    Session {
        /// Route name that reaches the session.
        route: String,
        /// Runtime session identifier.
        session: String,
    },
}

impl Contact {
    /// Short label for tables and logs.
    pub fn label(&self) -> String {
        match self {
            Contact::Host => "host".to_string(),
            Contact::Session { session, .. } => format!("session:{session}"),
        }
    }
}

/// One entry: the coordinator of one team on one host, with ordered contacts.
#[derive(Debug, Clone)]
pub struct Entry {
    /// Host key into `hosts`.
    pub host: String,
    /// Informational coordinator name; the host's declaration is authoritative.
    pub coordinator: Option<String>,
    /// Ordered contacts.
    pub contacts: Vec<Contact>,
    /// This entry's own ordered route names, when it carries one (#770
    /// agent-teams-relay-fallback-route). Overrides the team's and the
    /// host's lists, so a relay route can be a fallback for one team on
    /// one host without routing every team on that host over it.
    pub routes: Option<Vec<String>>,
}

/// One team in `teams.json`.
#[derive(Debug, Clone)]
pub struct Team {
    /// Team name.
    pub name: String,
    /// Human description.
    pub description: Option<String>,
    /// Preferred host when `send TEAM` names no host.
    pub primary: Option<String>,
    /// Entries, in file order.
    pub entries: Vec<Entry>,
    /// This team's own ordered route names, when it carries one (#770).
    /// Applies to every entry of the team; an entry's list wins over it.
    pub routes: Option<Vec<String>>,
    /// Last human or `discover --apply` confirmation (raw object).
    pub reviewed: Option<Value>,
}

/// One registered service on a host.
#[derive(Debug, Clone)]
pub struct ServiceEntry {
    /// The systemd unit the sender process must be inside.
    pub unit: String,
    /// The team this service sends as, when it names one (#861).
    pub team: Option<String>,
}

/// One host in `teams.json`.
#[derive(Debug, Clone)]
pub struct Host {
    /// Host key.
    pub name: String,
    /// Ordered route names to try for `host` contacts on this host.
    pub routes: Vec<String>,
    /// Path of the `agent-teams` binary on that host.
    pub agent_teams: Option<String>,
    /// Registered services on this host: name -> entry.
    pub services: BTreeMap<String, ServiceEntry>,
}

/// The parsed `teams.json`, keeping the raw value for rewrites.
#[derive(Debug, Clone)]
pub struct TeamsFile {
    /// Raw JSON, with comments and key order.
    pub raw: Value,
    /// Hosts by key.
    pub hosts: BTreeMap<String, Host>,
    /// Teams by name.
    pub teams: BTreeMap<String, Team>,
    /// Star topology hubs in order (design section 11.5); empty when unconfigured.
    pub hubs: Vec<String>,
    /// Unknown top-level keys (warnings; errors under `--strict`).
    pub warnings: Vec<String>,
}

const TEAMS_KNOWN: &[&str] = &["schema", "hosts", "teams", "topology", "trials"];
const HOST_KNOWN: &[&str] = &["routes", "agent_teams", "services"];
const TEAM_KNOWN: &[&str] = &[
    "description",
    "primary",
    "entries",
    "policy_hint",
    "reviewed",
    "routes",
];
const ENTRY_KNOWN: &[&str] = &["host", "coordinator", "contacts", "routes"];
const CONTACT_KNOWN: &[&str] = &["kind", "route", "session"];

/// Load and validate a `teams.json`.
pub fn load_teams(path: &Path) -> DataResult<TeamsFile> {
    let raw = read_json(path)?;
    check_schema(&raw, "teams", path)?;
    parse_teams(raw, path)
}

/// Parse a teams value (also used by `import` for its proposal).
pub fn parse_teams(raw: Value, path: &Path) -> DataResult<TeamsFile> {
    let obj = raw
        .as_object()
        .ok_or_else(|| DataError::new("parse", format!("{}: not an object", path.display())))?;
    let mut warnings = Vec::new();
    for key in unknown_keys(obj, TEAMS_KNOWN) {
        warnings.push(format!("teams.json: unknown key {key:?}"));
    }
    let mut hosts = BTreeMap::new();
    if let Some(hosts_obj) = obj.get("hosts").and_then(Value::as_object) {
        for (name, value) in hosts_obj {
            if !valid_host_name(name) {
                warnings.push(format!("host {name:?} does not fit the team-tag grammar"));
            }
            let host_obj = value.as_object().cloned().unwrap_or_default();
            for key in unknown_keys(&host_obj, HOST_KNOWN) {
                warnings.push(format!("host {name}: unknown key {key:?}"));
            }
            let routes = string_list(host_obj.get("routes"));
            let mut services = BTreeMap::new();
            if let Some(svc) = host_obj.get("services").and_then(Value::as_object) {
                for (svc_name, svc_value) in svc {
                    if let Some(unit) = svc_value.get("unit").and_then(Value::as_str) {
                        let team = svc_value.get("team").and_then(Value::as_str);
                        if let Some(team_name) = team {
                            if !valid_team_name(team_name) {
                                warnings.push(format!(
                                    "host {name}: service {svc_name} names invalid team {team_name:?}"
                                ));
                                continue;
                            }
                        }
                        services.insert(
                            svc_name.clone(),
                            ServiceEntry {
                                unit: unit.to_string(),
                                team: team.map(str::to_string),
                            },
                        );
                    }
                }
            }
            hosts.insert(
                name.clone(),
                Host {
                    name: name.clone(),
                    routes,
                    agent_teams: host_obj
                        .get("agent_teams")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    services,
                },
            );
        }
    }
    let mut teams = BTreeMap::new();
    if let Some(teams_obj) = obj.get("teams").and_then(Value::as_object) {
        for (name, value) in teams_obj {
            if !valid_team_name(name) {
                return Err(DataError::new(
                    "parse",
                    format!(
                        "{}: team name {name:?} must match ^[a-z0-9-]{{1,32}}$",
                        path.display()
                    ),
                ));
            }
            let team_obj = value.as_object().cloned().unwrap_or_default();
            for key in unknown_keys(&team_obj, TEAM_KNOWN) {
                warnings.push(format!("team {name}: unknown key {key:?}"));
            }
            let mut entries = Vec::new();
            if let Some(list) = team_obj.get("entries").and_then(Value::as_array) {
                for item in list {
                    let entry_obj = item.as_object().cloned().unwrap_or_default();
                    for key in unknown_keys(&entry_obj, ENTRY_KNOWN) {
                        warnings.push(format!("team {name} entry: unknown key {key:?}"));
                    }
                    let host = entry_obj
                        .get("host")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    let mut contacts = Vec::new();
                    if let Some(list) = entry_obj.get("contacts").and_then(Value::as_array) {
                        for contact in list {
                            let contact_obj = contact.as_object().cloned().unwrap_or_default();
                            for key in unknown_keys(&contact_obj, CONTACT_KNOWN) {
                                warnings.push(format!("team {name} contact: unknown key {key:?}"));
                            }
                            match contact_obj.get("kind").and_then(Value::as_str) {
                                Some("host") => contacts.push(Contact::Host),
                                Some("session") => contacts.push(Contact::Session {
                                    route: contact_obj
                                        .get("route")
                                        .and_then(Value::as_str)
                                        .unwrap_or_default()
                                        .to_string(),
                                    session: contact_obj
                                        .get("session")
                                        .and_then(Value::as_str)
                                        .unwrap_or_default()
                                        .to_string(),
                                }),
                                other => warnings.push(format!(
                                    "team {name}: contact kind {other:?} is not host or session"
                                )),
                            }
                        }
                    }
                    entries.push(Entry {
                        host,
                        coordinator: entry_obj
                            .get("coordinator")
                            .and_then(Value::as_str)
                            .map(str::to_string),
                        contacts,
                        routes: routes_field(
                            entry_obj.get("routes"),
                            &mut warnings,
                            &format!("team {name} entry"),
                        ),
                    });
                }
            }
            teams.insert(
                name.clone(),
                Team {
                    name: name.clone(),
                    description: team_obj
                        .get("description")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    primary: team_obj
                        .get("primary")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    entries,
                    routes: routes_field(
                        team_obj.get("routes"),
                        &mut warnings,
                        &format!("team {name}"),
                    ),
                    reviewed: team_obj.get("reviewed").cloned(),
                },
            );
        }
    }
    let hubs = obj
        .get("topology")
        .and_then(|t| t.get("hubs"))
        .map(|v| string_list(Some(v)))
        .unwrap_or_default();
    Ok(TeamsFile {
        raw,
        hosts,
        teams,
        hubs,
        warnings,
    })
}

/// A `routes` field: present-but-not-a-list warns instead of silently
/// becoming an empty list (which would strand the team with no routes).
fn routes_field(
    value: Option<&Value>,
    warnings: &mut Vec<String>,
    what: &str,
) -> Option<Vec<String>> {
    match value {
        None => None,
        Some(Value::Array(_)) => Some(string_list(value)),
        Some(_) => {
            warnings.push(format!("{what}: \"routes\" is not a list; ignoring it"));
            None
        }
    }
}

/// The ordered route names for one entry (#770): the entry's own list
/// wins, then its team's, then the host's. Older files carry neither, so
/// they keep today's host-wide behaviour unchanged.
pub fn effective_route_names(host: &Host, team: Option<&Team>, entry: &Entry) -> Vec<String> {
    if let Some(routes) = &entry.routes {
        return routes.clone();
    }
    if let Some(routes) = team.and_then(|team| team.routes.as_ref()) {
        return routes.clone();
    }
    host.routes.clone()
}

fn string_list(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

impl TeamsFile {
    /// Pick the entry for `TEAM[@HOST]`: the named host, else this host, else
    /// `primary`, else refuse (design question 2, recommendation).
    pub fn pick_entry<'a>(
        &'a self,
        team: &str,
        host: Option<&str>,
        this_host: &str,
    ) -> DataResult<&'a Entry> {
        let team_obj = self.teams.get(team).ok_or_else(|| {
            DataError::new("unknown-team", format!("no team {team:?} in teams.json"))
        })?;
        if let Some(host) = host {
            return team_obj
                .entries
                .iter()
                .find(|e| e.host == host)
                .ok_or_else(|| {
                    DataError::new(
                        "unknown-entry",
                        format!("team {team} has no entry on host {host}"),
                    )
                });
        }
        if let Some(entry) = team_obj.entries.iter().find(|e| e.host == this_host) {
            return Ok(entry);
        }
        if let Some(primary) = &team_obj.primary {
            if let Some(entry) = team_obj.entries.iter().find(|e| &e.host == primary) {
                return Ok(entry);
            }
        }
        if team_obj.entries.len() == 1 {
            return Ok(&team_obj.entries[0]);
        }
        Err(DataError::new(
            "ambiguous-entry",
            format!("team {team} has entries on several hosts; name one as {team}@HOST"),
        ))
    }
}

/// One route definition from `routes.d`.
#[derive(Debug, Clone)]
pub struct RouteDef {
    /// Route name.
    pub name: String,
    /// Driver: `local`, `ssh`, `command` or `uplink`.
    pub driver: String,
    /// Raw definition, interpreted by the driver.
    pub raw: Value,
    /// File it came from.
    pub source: PathBuf,
}

/// All routes found on the search path, in one namespace.
#[derive(Debug, Default)]
pub struct RoutesFile {
    /// Routes by name.
    pub routes: BTreeMap<String, RouteDef>,
    /// Warnings collected while loading.
    pub warnings: Vec<String>,
}

/// Directory list for route files: the config `routes.d`, then
/// `AGENT_TEAMS_ROUTES_PATH` entries, then `--routes` directories (section 6.3).
pub fn route_dirs(config_dir: &Path, extra: &[PathBuf]) -> Vec<PathBuf> {
    let mut dirs = vec![config_dir.join("routes.d")];
    if let Ok(path_var) = std::env::var("AGENT_TEAMS_ROUTES_PATH") {
        for part in path_var.split(':') {
            if !part.is_empty() {
                dirs.push(PathBuf::from(part));
            }
        }
    }
    dirs.extend(extra.iter().cloned());
    dirs
}

/// Load every `*.json` in the route directories, in name order. Files named
/// `*.example.json` are placeholders and are refused as live routes (section 6.3).
pub fn load_routes(dirs: &[PathBuf]) -> DataResult<RoutesFile> {
    let mut out = RoutesFile::default();
    out.routes.insert(
        "local".to_string(),
        RouteDef {
            name: "local".to_string(),
            driver: "local".to_string(),
            raw: Value::Object(Default::default()),
            source: PathBuf::from("<built-in>"),
        },
    );
    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        let mut files: Vec<PathBuf> = entries
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().is_some_and(|x| x == "json"))
            .collect();
        files.sort();
        for file in files {
            let file_name = file
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            if file_name.ends_with(".example.json") {
                out.warnings.push(format!(
                    "{}: example route file, not loaded as a live route",
                    file.display()
                ));
                continue;
            }
            if file_name.ends_with(".private.json") {
                check_private_ignored(&file, &mut out.warnings);
            }
            let raw = read_json(&file)?;
            check_schema(&raw, "routes", &file)?;
            let Some(routes) = raw.get("routes").and_then(Value::as_object) else {
                out.warnings
                    .push(format!("{}: no routes object", file.display()));
                continue;
            };
            for (name, value) in routes {
                if out.routes.contains_key(name) {
                    return Err(DataError::new(
                        "duplicate-route",
                        format!(
                            "route {name:?} defined twice (second in {})",
                            file.display()
                        ),
                    ));
                }
                let driver = value
                    .get("driver")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                out.routes.insert(
                    name.clone(),
                    RouteDef {
                        name: name.clone(),
                        driver,
                        raw: value.clone(),
                        source: file.clone(),
                    },
                );
            }
        }
    }
    Ok(out)
}

/// Warn when a `*.private.json` sits in a Git working tree without being ignored.
fn check_private_ignored(file: &Path, warnings: &mut Vec<String>) {
    let Some(dir) = file.parent() else { return };
    let status = std::process::Command::new("git")
        .args(["-C", &dir.to_string_lossy(), "check-ignore", "-q", "--"])
        .arg(file)
        .stderr(std::process::Stdio::null())
        .status();
    match status {
        Ok(s) if s.success() => {}
        Ok(_) => {
            // Not ignored; only warn when inside a working tree at all.
            let inside = std::process::Command::new("git")
                .args([
                    "-C",
                    &dir.to_string_lossy(),
                    "rev-parse",
                    "--is-inside-work-tree",
                ])
                .output()
                .map(|o| o.status.success())
                .unwrap_or(false);
            if inside {
                warnings.push(format!(
                    "{}: private route file inside a Git working tree but not git-ignored",
                    file.display()
                ));
            }
        }
        Err(_) => {}
    }
}

/// How the coordinator of a declared team is designated on this host.
#[derive(Debug, Clone, PartialEq)]
pub enum Designation {
    /// The agentctl registry's own coordinator designation.
    Registry,
    /// A pinned harness identity (`init --coordinator-self`).
    Pinned {
        /// Boot ID of the pinned process.
        boot_id: String,
        /// Process ID.
        pid: i64,
        /// `/proc/<pid>/stat` start ticks.
        starttime_ticks: i64,
        /// Executable device (0 when the declaration predates recording it).
        executable_device: u64,
        /// Executable inode (0 when the declaration predates recording it).
        executable_inode: u64,
    },
}

/// One chat relay channel in a declaration (design section 10.6, provider-neutral):
/// the receiving bridge admits only `peers` in `channel`, and each peer sender ID
/// speaks for exactly one team (a fleet on one host: `FLEET@HOST` in relay mappings). One bot per
/// team in legacy mode: a sender ID must never speak for two teams, and
/// no peer ID may equal this bridge's own bot user ID. Signed mode (the
/// default once a team has a key from `relay keygen` or `relay announce`)
/// does not identify teams by sender ID at all: each team@host signs its
/// envelopes and receipts with its own key, the announce carries the
/// public key, and only a confirmed key (trusted route or owner) admits
/// posts, whatever bot carried them — so several teams and fleets may
/// share one bot and one channel. With no key, the sender mapping above
/// is the weaker legacy mode. `fleet`, when set, scopes the channel
/// to one fleet: posts naming another fleet are refused there.
#[derive(Debug, Clone, PartialEq)]
pub struct RelayChannel {
    /// Route name the envelopes arrive by (`relay-in --route`).
    pub route: String,
    /// Provider channel/space identifier.
    pub channel: String,
    /// Fleet this channel is scoped to, when it carries one fleet only.
    pub fleet: Option<String>,
    /// Peer sender ID -> the one team it may speak for (`TEAM@HOST`, or a bare
    /// fleet name meaning that fleet on any host).
    pub peers: std::collections::BTreeMap<String, String>,
    /// Argv template that posts a receipt in the post's thread
    /// (`{channel}`, `{thread}`, `{text_file}` placeholders); empty means
    /// `relay-in` only prints the receipt for its caller to post.
    pub receipt_argv: Vec<String>,
    /// Seconds between stranger-alarm repeats for this channel (default 1800).
    pub alarm_interval_seconds: u64,
}

/// One `accepts_from` entry of a declaration.
#[derive(Debug, Clone)]
pub struct AcceptRule {
    /// Sender: a fleet, `fleet@host`, or `service:NAME[@host]` (#779).
    pub sender: String,
    /// Message kinds accepted from this sender.
    pub kinds: Vec<String>,
    /// `peer` (default) or `operator`.
    pub authority: String,
}

/// A team's declaration on the receiving host (section 6.4).
#[derive(Debug, Clone)]
pub struct Declaration {
    /// Raw JSON.
    pub raw: Value,
    /// Team name.
    pub team: String,
    /// Deliverer kind: `agentctl-queue`, `hook-inbox` or `command`.
    pub deliverer_kind: String,
    /// Deliverer configuration (raw object).
    pub deliverer: Value,
    /// Coordinator designation.
    pub designation: Designation,
    /// Who may send to this team.
    pub accepts_from: Vec<AcceptRule>,
    /// Where this team's agents may send (empty means unset: no restriction).
    /// Each entry is `team` (any host) or `team@host` (only that host) (#843).
    pub may_send_to: Vec<String>,
    /// Maximum body bytes.
    pub max_bytes: usize,
    /// Arrivals accepted from one sender per hour (`0` = no limit).
    pub per_sender_per_hour: u64,
    /// Hold mail back from the first message over `per_sender_per_hour`,
    /// instead of delivering it with a warning.
    pub pace_at_limit: bool,
    /// Maximum TTL in seconds.
    pub max_ttl_seconds: i64,
    /// Default TTL in seconds.
    pub default_ttl_seconds: i64,
    /// Hubs whose relayed envelopes this host accepts (section 11.6).
    pub accepts_relay_from: Vec<String>,
    /// Chat relay channels this team receives envelopes through (section 10.6).
    pub relay_channels: Vec<RelayChannel>,
    /// Every live registered agent of the team may send as itself and be
    /// addressed by name, without a grant of its own.
    pub members: bool,
}

/// Load a declaration file.
pub fn load_declaration(path: &Path) -> DataResult<Declaration> {
    let raw = read_json(path)?;
    check_schema(&raw, "declaration", path)?;
    parse_declaration(raw)
}

/// Parse a declaration value.
pub fn parse_declaration(raw: Value) -> DataResult<Declaration> {
    let team = raw
        .get("team")
        .and_then(Value::as_str)
        .ok_or_else(|| DataError::new("parse", "declaration has no team"))?
        .to_string();
    let deliverer = raw.get("deliverer").cloned().unwrap_or(Value::Null);
    let deliverer_kind = deliverer
        .get("kind")
        .and_then(Value::as_str)
        .unwrap_or("hook-inbox")
        .to_string();
    let designation = match raw
        .get("coordinator")
        .and_then(|c| c.get("designation"))
        .and_then(Value::as_str)
    {
        Some("pinned") => {
            let identity = raw
                .get("coordinator")
                .and_then(|c| c.get("harness_identity"))
                .cloned()
                .unwrap_or(Value::Null);
            Designation::Pinned {
                boot_id: identity
                    .get("boot_id")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                pid: identity.get("pid").and_then(Value::as_i64).unwrap_or(0),
                starttime_ticks: identity
                    .get("starttime_ticks")
                    .and_then(Value::as_i64)
                    .unwrap_or(0),
                executable_device: identity
                    .get("executable_device")
                    .and_then(Value::as_u64)
                    .unwrap_or(0),
                executable_inode: identity
                    .get("executable_inode")
                    .and_then(Value::as_u64)
                    .unwrap_or(0),
            }
        }
        _ => Designation::Registry,
    };
    let mut accepts_from = Vec::new();
    if let Some(list) = raw.get("accepts_from").and_then(Value::as_array) {
        for item in list {
            accepts_from.push(AcceptRule {
                sender: item
                    .get("sender")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                kinds: string_list(item.get("kinds")),
                authority: item
                    .get("authority")
                    .and_then(Value::as_str)
                    .unwrap_or("peer")
                    .to_string(),
            });
        }
    }
    let members = match raw.get("members") {
        None | Some(Value::Null) => false,
        Some(value) => value
            .as_bool()
            .ok_or_else(|| DataError::new("parse", "declaration: members must be true or false"))?,
    };
    let limits = raw.get("limits").cloned().unwrap_or(Value::Null);
    let mut relay_channels = Vec::new();
    if let Some(list) = raw.get("relay_channels").and_then(Value::as_array) {
        for item in list {
            let mut peers = std::collections::BTreeMap::new();
            if let Some(obj) = item.get("peers").and_then(Value::as_object) {
                for (sender, team) in obj {
                    if let Some(team) = team.as_str() {
                        peers.insert(sender.clone(), team.to_string());
                    }
                }
            }
            relay_channels.push(RelayChannel {
                route: item
                    .get("route")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                channel: item
                    .get("channel")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                fleet: item
                    .get("fleet")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                peers,
                receipt_argv: string_list(item.get("receipt_argv")),
                alarm_interval_seconds: item
                    .get("alarm_interval_seconds")
                    .and_then(Value::as_u64)
                    .filter(|seconds| *seconds > 0)
                    .unwrap_or(1800),
            });
        }
    }
    Ok(Declaration {
        raw: raw.clone(),
        team,
        deliverer_kind,
        deliverer,
        designation,
        accepts_from,
        may_send_to: string_list(raw.get("may_send_to")),
        max_bytes: limits
            .get("max_bytes")
            .and_then(Value::as_u64)
            .unwrap_or(8192) as usize,
        per_sender_per_hour: limits
            .get("per_sender_per_hour")
            .and_then(Value::as_u64)
            .unwrap_or(0),
        pace_at_limit: match limits.get("pace_at_limit") {
            None | Some(Value::Null) => false,
            Some(value) => value.as_bool().ok_or_else(|| {
                DataError::new("parse", "declaration: pace_at_limit must be true or false")
            })?,
        },
        max_ttl_seconds: limits
            .get("max_ttl_seconds")
            .and_then(Value::as_i64)
            .unwrap_or(604_800),
        default_ttl_seconds: raw
            .get("default_ttl_seconds")
            .and_then(Value::as_i64)
            .unwrap_or(7200),
        accepts_relay_from: string_list(raw.get("accepts_relay_from")),
        relay_channels,
        members,
    })
}

/// Split one `accepts_from` sender into its sender and host parts (#779):
/// no `@` is a bare sender, one `@` scopes it to the host after it. The rule
/// is parsed, never matched by formatting `sender@host`, so a peer-supplied
/// sender that itself carries an `@` cannot match a scoped rule as a bare
/// name. A second `@` lands in the host part.
fn accept_rule_parts(rule: &str) -> (&str, Option<&str>) {
    match rule.split_once('@') {
        Some((sender, host)) => (sender, Some(host)),
        None => (rule, None),
    }
}

impl Declaration {
    /// Whether `sender` on `host` may send a message of `kind` to this team.
    /// A bare rule matches any host, an empty one included; a host-scoped
    /// rule (`fleet@host`, `service:NAME@host`) matches only that host, and
    /// one whose host part is not a valid host name matches nothing, never
    /// the bare sender. Bare senders and kinds are not validated, so a
    /// legacy service name keeps working. Several rules for one sender are
    /// a union.
    pub fn accepts(&self, sender: &str, host: &str, kind: &str) -> bool {
        self.accepts_from.iter().any(|rule| {
            let (rule_sender, rule_host) = accept_rule_parts(&rule.sender);
            rule_sender == sender
                && rule_host.is_none_or(|rule_host| valid_host_name(rule_host) && rule_host == host)
                && (rule.kinds.is_empty() || rule.kinds.iter().any(|k| k == kind))
        })
    }

    /// The `accepts_from` rules naming `sender`, in declaration order:
    /// bare, host-scoped and malformed-host rules alike.
    pub fn accept_rules_for(&self, sender: &str) -> Vec<&AcceptRule> {
        self.accepts_from
            .iter()
            .filter(|rule| accept_rule_parts(&rule.sender).0 == sender)
            .collect()
    }

    /// Whether any `accepts_from` rule names `sender`. A host-scoped rule
    /// for another host, or one with a malformed host, still counts: it is
    /// explicit policy for that sender, so it must not silently reopen the
    /// same-host default in the ledger.
    pub fn has_accept_rule_for(&self, sender: &str) -> bool {
        self.accepts_from
            .iter()
            .any(|rule| accept_rule_parts(&rule.sender).0 == sender)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn names_validate() {
        assert!(valid_team_name("tools"));
        assert!(valid_team_name("team-1"));
        assert!(!valid_team_name("Tools"));
        assert!(!valid_team_name(""));
        assert!(valid_host_name("host-a"));
        assert!(valid_host_name("host-a.example.net"));
        assert!(!valid_host_name("-host"));
        assert!(!valid_host_name("Host"));
    }

    #[test]
    fn accepts_from_host_scoped_rules() {
        // #779: a bare rule is today's policy; `fleet@host` and
        // `service:NAME@host` pin the sending instance.
        let declaration = |accepts_from: Value| {
            parse_declaration(json!({"team": "tools", "accepts_from": accepts_from}))
                .expect("declaration")
        };
        let bare = declaration(json!([{"sender": "sim", "kinds": ["info"]}]));
        assert!(bare.accepts("sim", "host-a", "info"));
        assert!(bare.accepts("sim", "host-b", "info"));
        assert!(bare.accepts("sim", "", "info"));
        assert!(!bare.accepts("sim", "host-a", "hold"), "kinds still gate");
        assert!(bare.has_accept_rule_for("sim"));
        assert!(!bare.has_accept_rule_for("other"));

        let scoped = declaration(json!([{"sender": "sim@host-a", "kinds": ["info"]}]));
        assert!(scoped.accepts("sim", "host-a", "info"));
        assert!(!scoped.accepts("sim", "host-b", "info"));
        assert!(!scoped.accepts("sim", "", "info"));
        assert!(!scoped.accepts("sim", "host-a", "hold"), "kinds still gate");
        assert!(scoped.has_accept_rule_for("sim"));
        // The rule is parsed, not compared with a formatted address: a
        // peer-supplied sender carrying the `@` matches no part of it.
        assert!(!scoped.accepts("sim@host-a", "host-a", "info"));
        assert!(!scoped.has_accept_rule_for("sim@host-a"));
        let dotted = declaration(json!([{"sender": "sim@host-a.example.net", "kinds": ["info"]}]));
        assert!(dotted.accepts("sim", "host-a.example.net", "info"));
        assert!(!dotted.accepts("sim", "host-a", "info"));

        // Several rules for one sender are a union: scoped all-kinds plus
        // a bare hold means hold from anywhere, the rest only from host-a.
        let union = declaration(json!([
            {"sender": "sim@host-a", "kinds": []},
            {"sender": "other@host-b", "kinds": ["info"]},
            {"sender": "sim", "kinds": ["hold"]},
        ]));
        assert!(union.accepts("sim", "host-a", "info"));
        assert!(union.accepts("sim", "host-b", "hold"));
        assert!(union.accepts("sim", "", "hold"));
        assert!(!union.accepts("sim", "host-b", "info"));
        assert_eq!(
            union
                .accept_rules_for("sim")
                .iter()
                .map(|rule| rule.sender.as_str())
                .collect::<Vec<_>>(),
            ["sim@host-a", "sim"],
            "only that sender's rules, in declaration order"
        );

        let service =
            declaration(json!([{"sender": "service:tick-hub@host-a", "kinds": ["info"]}]));
        assert!(service.accepts("service:tick-hub", "host-a", "info"));
        assert!(!service.accepts("service:tick-hub", "host-b", "info"));
        assert!(service.has_accept_rule_for("service:tick-hub"));
        // Bare senders are not validated: a legacy service name still works.
        let legacy = declaration(json!([{"sender": "service:Old_Name", "kinds": []}]));
        assert!(legacy.accepts("service:Old_Name", "host-b", "info"));

        // A malformed scoped host matches nothing, not even an envelope
        // claiming that host, but it is still explicit for its sender.
        for rule in ["sim@", "sim@Host-A", "sim@a@b"] {
            let malformed = declaration(json!([{"sender": rule, "kinds": []}]));
            for host in ["", "host-a", "Host-A", "a@b"] {
                assert!(!malformed.accepts("sim", host, "info"), "{rule} {host:?}");
            }
            assert!(malformed.has_accept_rule_for("sim"), "{rule}");
            assert!(!malformed.has_accept_rule_for("other"), "{rule}");
        }
    }

    #[test]
    fn teams_parse_and_pick() {
        let raw = json!({
            "schema": "agent-teams-teams/v1",
            "comment": "kept",
            "hosts": {"host-a": {"routes": ["local"]}, "host-b": {"routes": ["ssh-b"]}},
            "teams": {"tools": {"primary": "host-b", "entries": [
                {"host": "host-a", "contacts": [{"kind": "host"}]},
                {"host": "host-b", "contacts": [{"kind": "host"}, {"kind": "session", "route": "r", "session": "s1"}]}
            ]}}
        });
        let parsed = parse_teams(raw, Path::new("teams.json")).expect("parse");
        assert_eq!(parsed.raw["comment"], "kept");
        let entry = parsed
            .pick_entry("tools", None, "host-a")
            .expect("pick own host");
        assert_eq!(entry.host, "host-a");
        let entry = parsed
            .pick_entry("tools", None, "host-z")
            .expect("pick primary");
        assert_eq!(entry.host, "host-b");
        assert_eq!(entry.contacts.len(), 2);
    }

    #[test]
    fn per_team_and_per_entry_routes_override_the_host_list() {
        let raw = json!({
            "schema": "agent-teams-teams/v1",
            "hosts": {"host-a": {"routes": ["local", "ssh-a"]}},
            "teams": {
                "tools": {"routes": ["local", "relay-coord"], "entries": [
                    {"host": "host-a", "contacts": [{"kind": "host"}]},
                    {"host": "host-a", "routes": ["ssh-a"], "contacts": [{"kind": "host"}]}
                ]},
                "sim": {"entries": [{"host": "host-a", "contacts": [{"kind": "host"}]}]}
            }
        });
        let parsed = parse_teams(raw, Path::new("teams.json")).expect("parse");
        let host = &parsed.hosts["host-a"];
        let tools = &parsed.teams["tools"];
        assert_eq!(
            effective_route_names(host, Some(tools), &tools.entries[0]),
            ["local", "relay-coord"]
        );
        assert_eq!(
            effective_route_names(host, Some(tools), &tools.entries[1]),
            ["ssh-a"]
        );
        let sim = &parsed.teams["sim"];
        assert_eq!(
            effective_route_names(host, Some(sim), &sim.entries[0]),
            ["local", "ssh-a"]
        );
        assert!(parsed.warnings.is_empty(), "{:?}", parsed.warnings);
    }
}
