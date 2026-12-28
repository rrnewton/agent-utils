//! `machine add | check | remove | list`: one command that makes a cloud
//! machine's agents reachable from this host, and one that undoes it.
//!
//! The two sides share this file. Home (this host) holds the message key,
//! the routes and the link's user service. The machine's side runs there,
//! over the owner's own ssh access, as `machine side join|leave|check`
//! with a JSON request on stdin. The machine gets no key and no address of
//! home: its settings name home by label only.
//!
//! These are the only commands that edit an `authorized_keys` file or call
//! `systemctl`, and `add` and `remove` change nothing without `--apply`.

use crate::jsonfile::{read_json, write_json_atomic, DataError, DataResult};
use crate::model::{valid_host_name, valid_team_name, RouteDef};
use crate::route::{AttemptOutcome, Route, SshRoute};
use serde_json::{json, Value};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Kinds home may send to the machine.
const KINDS_MACHINE: [&str; 5] = ["info", "request", "hold", "resume", "reply"];
/// Where the machine's route to home lives, under its `routes.d`.
const HOME_ROUTE_FILE: &str = "machine-home.json";
/// That route's name.
const HOME_ROUTE: &str = "home";
/// A day: mail waits out an outage.
const DEFAULT_TTL_SECONDS: i64 = 86_400;
/// How long `add` waits for the link to come up.
const LINK_WAIT: Duration = Duration::from_secs(40);
/// Longest wait for one admin ssh command, the program's copy included.
const ADMIN_TIMEOUT: Duration = Duration::from_secs(300);

/// This host's places, as the command line resolved them.
#[derive(Debug, Clone)]
pub struct Place {
    /// agent-teams state directory.
    pub state: PathBuf,
    /// agent-teams configuration directory.
    pub config: PathBuf,
    /// The `teams.json` in use.
    pub teams_file: PathBuf,
    /// This host's key.
    pub host: String,
}

impl Place {
    fn route_file(&self, name: &str) -> PathBuf {
        // `.private`: it holds the machine's address.
        self.config
            .join("routes.d")
            .join(format!("machine-{name}.private.json"))
    }
    fn key(&self, name: &str) -> PathBuf {
        self.state.join("ssh").join(format!("machine-{name}"))
    }
    fn known_hosts(&self, name: &str) -> PathBuf {
        self.state
            .join("ssh")
            .join(format!("machine-{name}.known_hosts"))
    }
    fn record(&self, name: &str) -> PathBuf {
        self.state.join("machines").join(format!("{name}.json"))
    }
    fn link_health(&self, name: &str) -> PathBuf {
        self.state
            .join("links")
            .join(format!("{}.json", route_name(name)))
    }
    fn unit_file(&self, name: &str) -> PathBuf {
        self.config
            .parent()
            .unwrap_or(&self.config)
            .join("systemd/user")
            .join(unit_name(name))
    }
    fn declaration(&self, team: &str) -> PathBuf {
        self.state
            .join("teams.d")
            .join(team)
            .join("declaration.json")
    }
}

fn route_name(name: &str) -> String {
    format!("machine-{name}")
}

fn unit_name(name: &str) -> String {
    format!("agent-teams-link-{name}.service")
}

fn stop(message: impl Into<String>) -> DataError {
    DataError::new("stopped", message)
}

/// A name that goes into file names, a unit file and a forced command.
fn plain_name(name: &str) -> bool {
    valid_host_name(name)
        && !name.starts_with(['-', '.'])
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.' || b == b'_')
}

/// A path that needs no quoting in a shell, a unit file or a forced command.
fn plain_path(path: &str) -> bool {
    path.starts_with('/')
        && path
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"/-._+@".contains(&b))
}

/// What `machine add` was asked for.
#[derive(Debug, Clone)]
pub struct Request {
    /// The machine's host key in both `teams.json` files.
    pub name: String,
    /// The owner's ssh alias (or `user@host`) for it.
    pub ssh: String,
    /// `ssh -F` file, when not the default one.
    pub ssh_config: Option<String>,
    /// The team both sides belong to.
    pub team: String,
    /// The agentctl registry on the machine.
    pub registry: String,
    /// Who there gets mail that names nobody; else its coordinator.
    pub agent: Option<String>,
    /// Like `agent`, and agentctl there brings up no other agent.
    pub solo: Option<String>,
    /// This host's registry, needed when the team is not declared yet.
    pub home_registry: Option<String>,
    /// This host's key, for a host that has no usable one yet.
    pub home_name: Option<String>,
}

/// The owner's own ssh access: used by `add`, `check` and `remove` only.
struct Admin<'a> {
    ssh: &'a str,
    config: Option<&'a str>,
}

impl Admin<'_> {
    fn command(&self) -> Command {
        let mut command = Command::new("ssh");
        if let Some(config) = self.config {
            command.args(["-F", config]);
        }
        // Given here, these win over the file: an unknown host key stops.
        command.args(["-o", "BatchMode=yes", "-o", "StrictHostKeyChecking=yes"]);
        command.args(["-o", "ConnectTimeout=10", "-o", "ServerAliveInterval=15"]);
        // The machine is not trusted: it gets no agent and no port of ours.
        command.args(["-o", "ForwardAgent=no", "-o", "ForwardX11=no"]);
        command.args(["-o", "ClearAllForwardings=yes"]);
        command
    }

    /// Run a shell command there with `input` on stdin.
    fn run(&self, remote: &str, input: &[u8]) -> Result<String, String> {
        let mut child = self
            .command()
            .args(["--", self.ssh, remote])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("ssh failed to start: {e}"))?;
        let mut stdin = child.stdin.take();
        let input = input.to_vec();
        let feed = std::thread::spawn(move || {
            if let Some(stdin) = stdin.as_mut() {
                let _ = stdin.write_all(&input);
            }
        });
        let pid = child.id();
        let (sender, done) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let stderr = child.stderr.take();
            let errors = std::thread::spawn(move || read_some(stderr));
            let stdout = read_some(child.stdout.take());
            let stderr = errors.join().unwrap_or_default();
            let _ = sender.send(child.wait().map(|status| std::process::Output {
                status,
                stdout,
                stderr,
            }));
        });
        let output = match done.recv_timeout(ADMIN_TIMEOUT) {
            Ok(output) => output.map_err(|e| format!("ssh failed: {e}"))?,
            Err(_) => {
                // The child is ours and unreaped, so the number is still its own.
                if let Ok(pid) = i32::try_from(pid) {
                    unsafe { libc::kill(pid, libc::SIGTERM) };
                }
                return Err("no answer in time".to_string());
            }
        };
        let _ = feed.join();
        if output.status.success() {
            return Ok(String::from_utf8_lossy(&output.stdout).into_owned());
        }
        // ssh's own messages name the address; say only what kind it is.
        let text = String::from_utf8_lossy(&output.stderr);
        if output.status.code() == Some(255) {
            return Err(if text.contains("Host key verification failed") {
                "its host key is not known, or it changed; compare the fingerprint and connect once by hand".to_string()
            } else {
                "it cannot be reached or refuses the login".to_string()
            });
        }
        let last: String = text
            .lines()
            .last()
            .unwrap_or("no message")
            .chars()
            .take(300)
            .collect();
        Err(crate::envelope::escape_field(&last))
    }

    /// The effective settings: `ssh -G`, no connection.
    fn settings(&self) -> DataResult<Vec<(String, String)>> {
        let output = self
            .command()
            .args(["-G", "--", self.ssh])
            .output()
            .map_err(|e| stop(format!("ssh failed to start: {e}")))?;
        if !output.status.success() {
            return Err(stop("ssh does not accept this alias or configuration file"));
        }
        Ok(String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter_map(|line| line.split_once(' '))
            .map(|(key, value)| (key.to_ascii_lowercase(), value.trim().to_string()))
            .collect())
    }
}

/// The first 256 KiB of what the machine says; then the pipe closes.
fn read_some(pipe: Option<impl std::io::Read>) -> Vec<u8> {
    use std::io::Read;
    let mut bytes = Vec::new();
    if let Some(pipe) = pipe {
        let _ = pipe.take(262_144).read_to_end(&mut bytes);
    }
    bytes
}

/// How the message key reaches the machine, taken from the owner's settings.
struct Target {
    /// Argument for ssh: a host, or `ssh://host:port`.
    destination: String,
    user: String,
    /// Pinned host key lines.
    known_hosts: String,
}

fn resolve_target(admin: &Admin<'_>) -> DataResult<Target> {
    let settings = admin.settings()?;
    let get = |key: &str| {
        settings
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    };
    for key in ["proxyjump", "proxycommand"] {
        if get(key).is_some_and(|value| value != "none") {
            return Err(stop(format!(
                "the alias uses {key}; a message route connects directly, so this machine cannot be added"
            )));
        }
    }
    let host = get("hostname").unwrap_or(admin.ssh).to_string();
    let port = get("port").unwrap_or("22").to_string();
    let user = get("user").unwrap_or_default().to_string();
    if user.is_empty() || host.starts_with('-') || user.starts_with('-') {
        return Err(stop("the alias resolves to no usable user and host"));
    }
    let listed = |name: &str| {
        if port == "22" {
            name.to_string()
        } else {
            format!("[{name}]:{port}")
        }
    };
    let pinned_as = listed(&host);
    let looked_up = get("hostkeyalias")
        .filter(|alias| *alias != "none")
        .map_or_else(|| pinned_as.clone(), str::to_string);
    let mut known_hosts = String::new();
    let files = ["userknownhostsfile", "globalknownhostsfile"]
        .into_iter()
        .filter_map(get)
        .flat_map(str::split_whitespace);
    for file in files {
        let Ok(output) = Command::new("ssh-keygen")
            .args(["-F", &looked_up, "-f"])
            .arg(crate::jsonfile::expand_home(file))
            .output()
        else {
            continue;
        };
        for line in String::from_utf8_lossy(&output.stdout).lines() {
            if line.starts_with("@revoked") {
                return Err(stop("a host key of this machine is marked as revoked"));
            }
            if line.starts_with(['#', '@']) {
                continue;
            }
            let mut fields = line.split_whitespace().skip(1);
            if let (Some(kind), Some(key)) = (fields.next(), fields.next()) {
                let pin = format!("{pinned_as} {kind} {key}\n");
                if !known_hosts.contains(&pin) {
                    known_hosts.push_str(&pin);
                }
            }
        }
    }
    if known_hosts.is_empty() {
        return Err(stop(
            "its host key is not known here; compare the fingerprint, connect once by hand, then run this again",
        ));
    }
    Ok(Target {
        destination: if port == "22" {
            host
        } else if host.contains(':') {
            format!("ssh://[{host}]:{port}")
        } else {
            format!("ssh://{host}:{port}")
        },
        user,
        known_hosts,
    })
}

/// What a look at the machine found; the look changes nothing there.
struct Seen {
    /// Where the program runs from, links resolved as the machine sees them.
    program: String,
    program_sha256: String,
}

fn look(admin: &Admin<'_>, registry: &str) -> DataResult<Seen> {
    let script = format!(
        "printf 'at-platform=%s\\n' \"$(uname -s)/$(uname -m)\"; printf 'at-path=%s\\n' \"$(readlink -m \"$HOME/{PROGRAM}\")\"; \
         [ -d '{registry}' ] && echo at-registry=yes; \
         {{ command -v agentctl || ls \"$HOME/.local/bin/agentctl\"; }} >/dev/null 2>&1 && echo at-agentctl=yes; \
         printf 'at-program=%s\\n' \"$(sha256sum \"$HOME/{PROGRAM}\" 2>/dev/null | cut -d' ' -f1)\"; true"
    );
    let text = admin.run(&script, b"").map_err(stop)?;
    let get = |key: &str| {
        text.lines()
            .filter_map(|line| line.strip_prefix(key)?.strip_prefix('='))
            .next()
            .unwrap_or_default()
            .trim()
            .to_string()
    };
    let here = Command::new("uname")
        .arg("-sm")
        .output()
        .map(|o| {
            String::from_utf8_lossy(&o.stdout)
                .trim()
                .replacen(' ', "/", 1)
        })
        .unwrap_or_default();
    let there = get("at-platform");
    if there != here {
        return Err(stop(format!(
            "the machine is {}, this host is {here}; its program cannot be copied from here",
            crate::envelope::escape_field(&there)
        )));
    }
    if get("at-registry") != "yes" {
        return Err(stop(format!(
            "there is no agentctl registry {registry} on the machine"
        )));
    }
    if get("at-agentctl") != "yes" {
        return Err(stop(
            "agentctl is not installed on the machine; without it nothing wakes an agent there",
        ));
    }
    let program = get("at-path");
    if !plain_path(&program) {
        return Err(stop("the machine's home directory has an unusual path"));
    }
    Ok(Seen {
        program,
        program_sha256: get("at-program"),
    })
}

/// The program's place under the home directory, on both sides. Ours alone,
/// so a rerun of `add` may replace it.
const PROGRAM: &str = ".local/share/agent-teams/bin/agent-teams";

/// Create or replace a file through a temporary one beside it.
pub(crate) fn write_file(path: &Path, bytes: &[u8], mode: u32) -> DataResult<()> {
    let dir = path.parent().unwrap_or(Path::new("/"));
    std::fs::create_dir_all(dir)?;
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let tmp = dir.join(format!(".{name}.tmp-{}", std::process::id()));
    let _ = std::fs::remove_file(&tmp);
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(&tmp)?;
    let written = file
        .set_permissions(std::fs::Permissions::from_mode(mode))
        .and_then(|()| file.write_all(bytes))
        .and_then(|()| file.sync_all())
        .and_then(|()| std::fs::rename(&tmp, path));
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    Ok(written?)
}

fn remove_file(path: &Path) -> DataResult<bool> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

/// Read a JSON file, or `default` when there is none. A damaged file stops.
fn read_or(path: &Path, default: Value) -> DataResult<Value> {
    if path.exists() {
        read_json(path)
    } else {
        Ok(default)
    }
}

/// The object at `value[key]`, created when absent.
fn object<'a>(
    value: &'a mut Value,
    key: &str,
) -> DataResult<&'a mut serde_json::Map<String, Value>> {
    let map = value
        .as_object_mut()
        .ok_or_else(|| stop("a settings file is not an object"))?;
    map.entry(key.to_string())
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or_else(|| stop(format!("{key} in a settings file is not an object")))
}

/// Add `other` to a `teams.json` beside this host, both with `team`.
fn join_teams(place: &Place, home: &str, team: &str, other: &str, host: Value) -> DataResult<()> {
    let empty = json!({"schema": "agent-teams-teams/v1", "hosts": {}, "teams": {}});
    let mut raw = read_or(&place.teams_file, empty)?;
    let before = raw.clone();
    let hosts = object(&mut raw, "hosts")?;
    hosts
        .entry(place.host.clone())
        .or_insert_with(|| json!({"routes": ["local"]}));
    if let Some(existing) = hosts.get(other) {
        if existing["routes"] != host["routes"] {
            return Err(stop(format!(
                "teams.json already reaches {other} by another route; nothing was replaced"
            )));
        }
    }
    hosts.insert(other.to_string(), host);
    let teams = object(&mut raw, "teams")?;
    let entry = teams
        .entry(team.to_string())
        .or_insert_with(|| json!({"primary": home}));
    let list = entry
        .as_object_mut()
        .ok_or_else(|| stop(format!("team {team} in teams.json is not an object")))?
        .entry("entries")
        .or_insert_with(|| json!([]))
        .as_array_mut()
        .ok_or_else(|| stop(format!("team {team} in teams.json has no entries list")))?;
    for host in [place.host.as_str(), other] {
        if !list.iter().any(|e| e["host"].as_str() == Some(host)) {
            list.push(json!({"host": host, "contacts": [{"kind": "host"}]}));
        }
    }
    crate::model::parse_teams(raw.clone(), &place.teams_file)?;
    if raw != before {
        write_json_atomic(&place.teams_file, &raw)?;
    }
    Ok(())
}

/// Take `other` out of `teams.json` again, if it is there by `route`, which
/// only this setup writes. A host reached another way is not ours to remove.
fn leave_teams(place: &Place, team: &str, other: &str, route: &str) -> DataResult<bool> {
    if !place.teams_file.exists() {
        return Ok(false);
    }
    let mut raw = read_json(&place.teams_file)?;
    if raw["hosts"][other]["routes"] != json!([route]) {
        return Ok(false);
    }
    if let Some(hosts) = raw["hosts"].as_object_mut() {
        hosts.shift_remove(other);
    }
    if let Some(list) = raw["teams"][team]["entries"].as_array_mut() {
        list.retain(|entry| entry["host"].as_str() != Some(other));
    }
    write_json_atomic(&place.teams_file, &raw)?;
    Ok(true)
}

/// Put one `accepts_from` rule into a declaration value.
fn accept(declaration: &mut Value, sender: &str, kinds: &[&str]) -> DataResult<()> {
    let rules = declaration
        .as_object_mut()
        .ok_or_else(|| stop("a declaration is not an object"))?
        .entry("accepts_from")
        .or_insert_with(|| json!([]))
        .as_array_mut()
        .ok_or_else(|| stop("accepts_from in a declaration is not a list"))?;
    if !rules.iter().any(|r| r["sender"].as_str() == Some(sender)) {
        rules.push(json!({"sender": sender, "kinds": kinds}));
    }
    Ok(())
}

/// Take that rule out again.
fn refuse(place: &Place, team: &str, sender: &str) -> DataResult<bool> {
    let path = place.declaration(team);
    if !path.exists() {
        return Ok(false);
    }
    let mut raw = read_json(&path)?;
    let Some(rules) = raw["accepts_from"].as_array_mut() else {
        return Ok(false);
    };
    let count = rules.len();
    rules.retain(|rule| rule["sender"].as_str() != Some(sender));
    if rules.len() == count {
        return Ok(false);
    }
    write_json_atomic(&path, &raw)?;
    Ok(true)
}

fn new_declaration(team: &str, registry: &str) -> Value {
    json!({
        "schema": "agent-teams-declaration/v1",
        "team": team,
        "deliverer": {"kind": "agentctl-queue", "registry": registry},
        "coordinator": {"designation": "registry"},
        "accepts_from": [],
        "may_send_to": [],
        "limits": {"max_bytes": 8192, "per_sender_per_hour": 30, "max_ttl_seconds": 604800},
        "default_ttl_seconds": DEFAULT_TTL_SECONDS,
        "accepts_relay_from": [],
        "relay_channels": [],
        "updated_by": "agent-teams machine add",
    })
}

/// Stands in the plan for a key that `--apply` will make.
const NEW_KEY: &str = "ssh-ed25519 <public key made by --apply>";

/// The marker that makes an `authorized_keys` line ours.
fn key_marker(home: &str, name: &str) -> String {
    format!("agent-teams-machine:{home}:{name}")
}

/// The one line: a forced command and nothing else. No `--peer-auth key`,
/// so home cannot pass on a third host's mail with it either.
fn key_line(program: &str, home: &str, name: &str, public: &str) -> DataResult<String> {
    let mut fields = public.split_whitespace();
    let (kind, key) = (
        fields.next().unwrap_or_default(),
        fields.next().unwrap_or_default(),
    );
    let base64 = |b: u8| b.is_ascii_alphanumeric() || b"+/=".contains(&b);
    if kind != "ssh-ed25519" || key.len() < 40 || !key.bytes().all(base64) {
        return Err(stop("the public key is not an ed25519 key"));
    }
    marked_line(program, home, name, &format!("{kind} {key}"))
}

/// The line around the public key; the plan shows it before there is one.
fn marked_line(program: &str, home: &str, name: &str, public: &str) -> DataResult<String> {
    if !plain_path(program) {
        return Err(stop("the program has an unusual path"));
    }
    Ok(format!(
        "restrict,command=\"{program} serve --stdio --peer {home}\" {public} {}",
        key_marker(home, name)
    ))
}

fn is_marked(line: &[u8], marker: &str) -> bool {
    line.starts_with(b"restrict,command=\"")
        && line
            .strip_suffix(marker.as_bytes())
            .is_some_and(|rest| rest.ends_with(b" "))
}

/// `authorized_keys` with our marked line set to `line`, or taken out.
/// Every other byte stays; `None` when nothing changes.
fn edit_keys(text: &[u8], marker: &str, line: Option<&str>) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() + 512);
    let mut placed = false;
    for piece in text.split_inclusive(|b| *b == b'\n') {
        let bare = piece.strip_suffix(b"\n").unwrap_or(piece);
        if !is_marked(bare, marker) {
            out.extend_from_slice(piece);
            continue;
        }
        if let (Some(line), false) = (line, placed) {
            out.extend_from_slice(line.as_bytes());
            out.push(b'\n');
            placed = true;
        }
    }
    if let (Some(line), false) = (line, placed) {
        if !out.is_empty() && !out.ends_with(b"\n") {
            out.push(b'\n');
        }
        out.extend_from_slice(line.as_bytes());
        out.push(b'\n');
    }
    (out != text).then_some(out)
}

/// Apply [`edit_keys`] to the account's file, with a backup beside it.
fn write_keys(marker: &str, line: Option<&str>) -> DataResult<bool> {
    let dir = crate::jsonfile::expand_home("~/.ssh");
    let path = dir.join("authorized_keys");
    let is_link = std::fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_symlink());
    if is_link {
        return Err(stop("authorized_keys is a link; it was not touched"));
    }
    let text = match std::fs::read(&path) {
        Ok(text) => Some(text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(e.into()),
    };
    let Some(edited) = edit_keys(text.as_deref().unwrap_or_default(), marker, line) else {
        return Ok(false);
    };
    if !dir.exists() {
        std::fs::create_dir_all(&dir)?;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
    }
    if let Some(text) = &text {
        let backup = dir.join(format!(
            "authorized_keys.before-agent-teams-{}",
            crate::timeutil::now_unix_ms()
        ));
        write_file(&backup, text, 0o600)?;
    }
    write_file(&path, &edited, 0o600)?;
    Ok(true)
}

/// The machine's side, run there by home over the owner's ssh.
pub fn side(place: &Place, verb: &str, request: &Value) -> DataResult<Value> {
    let text = |key: &str| request[key].as_str().unwrap_or_default().to_string();
    let (name, home, team) = (text("name"), text("home"), text("team"));
    if !plain_name(&name) || !plain_name(&home) || !valid_team_name(&team) || name == home {
        return Err(stop("the request names no usable host or team"));
    }
    match verb {
        "join" => side_join(place, request, &name, &home, &team),
        "leave" => {
            let mut done = Vec::new();
            // The door first: nobody may enter while the rest goes.
            if write_keys(&key_marker(&home, &name), None)? {
                done.push("key line taken out of authorized_keys");
            }
            if remove_file(&place.config.join("routes.d").join(HOME_ROUTE_FILE))? {
                done.push("route to home deleted");
            }
            if leave_teams(place, &team, &home, HOME_ROUTE)? {
                done.push("home taken out of teams.json");
                refuse(place, &team, &format!("{team}@{home}"))?;
            }
            Ok(json!({"done": done}))
        }
        "check" => {
            let declared = crate::model::load_declaration(&place.declaration(&team))?;
            let health = crate::health::evaluate(&declared);
            let keys = std::fs::read(crate::jsonfile::expand_home("~/.ssh/authorized_keys"))
                .unwrap_or_default();
            let marker = key_marker(&home, &name);
            Ok(json!({
                "host": place.host,
                "version": env!("CARGO_PKG_VERSION"),
                "key": keys.split(|b| *b == b'\n').any(|line| is_marked(line, &marker)),
                // Mail reaches somebody, and there is somebody to wake.
                "receiver": health.undeliverable().is_none(),
                "waiting": waiting_for(place, &home),
            }))
        }
        _ => Err(DataError::new(
            "usage",
            "machine side: join, leave or check",
        )),
    }
}

fn side_join(
    place: &Place,
    request: &Value,
    name: &str,
    home: &str,
    team: &str,
) -> DataResult<Value> {
    // Everything that can refuse comes before the first change.
    let program = std::env::current_exe()?.to_string_lossy().into_owned();
    if request["program"]
        .as_str()
        .is_some_and(|shown| shown != program)
    {
        return Err(stop(format!(
            "the program there runs from {program}, not from the path the plan showed"
        )));
    }
    let line = key_line(
        &program,
        home,
        name,
        request["public_key"].as_str().unwrap_or_default(),
    )?;
    let named = place.config.join("host");
    let known = std::fs::read_to_string(&named).unwrap_or_default();
    if !known.trim().is_empty() && known.trim() != name {
        return Err(stop(format!(
            "this machine already calls itself {:?}",
            known.trim()
        )));
    }
    let registry = request["registry"].as_str().unwrap_or_default();
    if !Path::new(registry).is_dir() {
        return Err(stop(format!("there is no registry {registry}")));
    }
    let agent = request["agent"].as_str();
    if let Some(agent) = agent {
        let names = agent_queue::registry::names(Path::new(registry))
            .map_err(|e| stop(format!("the registry is unreadable: {e}")))?;
        if !names.iter().any(|known| known == agent) {
            return Err(stop(format!("the registry has no agent {agent:?}")));
        }
    } else if crate::proof::registry_coordinator_name(Path::new(registry)).is_none() {
        return Err(stop(
            "the registry has no designated coordinator; name the agent that gets mail with --agent",
        ));
    }
    let solo = agent.filter(|_| request["solo"] == json!(true));
    if solo.is_some() {
        agentctl_solo(registry, &["show"])?;
    }
    let path = place.declaration(team);
    let mut declaration = read_or(&path, new_declaration(team, registry))?;
    let declared = declaration["deliverer"]["registry"]
        .as_str()
        .map(crate::jsonfile::expand_home);
    if declared.as_deref() != Some(Path::new(registry)) {
        return Err(stop(format!(
            "team {team} is already declared here for another registry"
        )));
    }
    declaration["members"] = json!(true);
    if let Some(agent) = agent {
        declaration["deliverer"]["agent"] = json!(agent);
    }
    object(&mut declaration, "limits")?.insert("pace_at_limit".to_string(), json!(true));
    accept(&mut declaration, &format!("{team}@{home}"), &KINDS_MACHINE)?;
    crate::model::parse_declaration(declaration.clone())?;

    let mut place = place.clone();
    place.host = name.to_string();
    let host =
        json!({"routes": [HOME_ROUTE], "comment": "the coordinator's host; it collects our mail"});
    join_teams(&place, home, team, home, host)?;
    register_watcher(&place, team)?;
    write_file(&named, format!("{name}\n").as_bytes(), 0o644)?;
    let route = json!({"schema": "agent-teams-routes/v1", "routes": {HOME_ROUTE: {
        "driver": "uplink", "max_body_bytes": crate::uplink::DEFAULT_MAX_BODY_BYTES}}});
    write_json_atomic(&place.config.join("routes.d").join(HOME_ROUTE_FILE), &route)?;
    write_json_atomic(&path, &declaration)?;
    std::fs::set_permissions(&place.state, std::fs::Permissions::from_mode(0o700))?;
    // The command by its short name, unless one is there already.
    let command = crate::jsonfile::expand_home("~/.local/bin/agent-teams");
    if std::fs::symlink_metadata(&command).is_err() {
        std::fs::create_dir_all(command.parent().unwrap_or(Path::new("/")))?;
        std::os::unix::fs::symlink(&program, &command)?;
    }
    let mut done = vec!["settings written".to_string()];
    if let Some(agent) = solo {
        let report = agentctl_solo(registry, &["set", agent])?;
        done.push(format!("agentctl brings up only {agent}"));
        let others: Vec<&str> = report["other_running_agents"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        if !others.is_empty() {
            done.push(format!("still running beside it: {}", others.join(", ")));
        }
    }
    // The door last.
    write_keys(&key_marker(home, name), Some(&line))?;
    done.push("key line in authorized_keys".to_string());
    Ok(json!({ "done": done }))
}

/// Let `agentctl watch-agents --notify-team` of this host send as a service,
/// from the unit its guide installs. An entry that is there stays.
fn register_watcher(place: &Place, team: &str) -> DataResult<()> {
    let mut raw = read_json(&place.teams_file)?;
    let host = object(&mut raw["hosts"], &place.host)?;
    let services = host.entry("services").or_insert_with(|| json!({}));
    let name = crate::uplink::WATCHER.trim_start_matches("service:");
    if services[name].is_null() {
        services[name] = json!({"unit": "agent-watch-agents.service", "team": team});
        crate::model::parse_teams(raw.clone(), &place.teams_file)?;
        write_json_atomic(&place.teams_file, &raw)?;
    }
    Ok(())
}

/// `agentctl solo ...` for `registry` on this host. `show` changes nothing
/// and fails for an agentctl that does not know the setting.
fn agentctl_solo(registry: &str, words: &[&str]) -> DataResult<Value> {
    let answer = Command::new(crate::proof::agentctl_binary())
        .args(["--registry", registry, "solo"])
        .args(words)
        .stdin(Stdio::null())
        .output()?;
    match serde_json::from_slice(&answer.stdout) {
        Ok(report) if answer.status.success() => Ok(report),
        _ => Err(stop(format!(
            "`agentctl solo {}` failed; it needs agentctl 0.56.0 or newer: {}",
            words.join(" "),
            crate::envelope::escape_field(
                &String::from_utf8_lossy(&answer.stderr)
                    .chars()
                    .take(300)
                    .collect::<String>()
            )
        ))),
    }
}

/// Unsettled messages for `host` in this outbox.
fn waiting_for(place: &Place, host: &str) -> usize {
    std::fs::read_dir(crate::sender::outbox_dir(&place.state))
        .map(|files| {
            files
                .flatten()
                .filter(|f| crate::ledger::is_entry_file_name(&f.file_name().to_string_lossy()))
                .filter_map(|f| read_json(&f.path()).ok())
                .filter(|entry| {
                    entry["envelope"]["to"]["host"].as_str() == Some(host)
                        && !crate::sender::is_terminal(
                            entry["state"].as_str().unwrap_or("deferred"),
                        )
                })
                .count()
        })
        .unwrap_or(0)
}

/// Run `machine side VERB` on the machine and show what it did.
fn ask_side(
    admin: &Admin<'_>,
    program: &str,
    verb: &str,
    request: &Value,
) -> Result<Value, String> {
    let answer = admin.run(
        &format!("{program} machine side {verb}"),
        request.to_string().as_bytes(),
    )?;
    let answer: Value = answer
        .lines()
        .last()
        .and_then(|line| serde_json::from_str(line).ok())
        .ok_or_else(|| "its answer is unreadable".to_string())?;
    for done in answer["done"].as_array().into_iter().flatten().take(10) {
        let done: String = done
            .as_str()
            .unwrap_or_default()
            .chars()
            .take(200)
            .collect();
        println!("  there: {}", crate::envelope::escape_field(&done));
    }
    Ok(answer)
}

/// `machine add`: the plan, and with `apply` the setup.
pub fn add(place: &Place, request: &Request, apply: bool) -> DataResult<i32> {
    let mut place = place.clone();
    let named = request.home_name.as_ref().filter(|n| **n != place.host);
    if let Some(home_name) = named {
        if place.config.join("host").exists() || place.teams_file.exists() {
            return Err(stop(format!(
                "this host already calls itself {:?}",
                place.host
            )));
        }
        place.host.clone_from(home_name);
    }
    let place = &place;
    let name = request.name.as_str();
    if !plain_name(name) || name == place.host {
        return Err(DataError::new(
            "usage",
            format!("{name:?} is no usable machine name"),
        ));
    }
    if !valid_team_name(&request.team) || request.ssh.starts_with('-') {
        return Err(DataError::new("usage", "unusable --team or --ssh"));
    }
    if !plain_name(&place.host) {
        return Err(stop(format!(
            "this host's name {:?} does not fit (lower case letters, digits, - and .); choose one with --home-name",
            place.host
        )));
    }
    if !plain_path(&request.registry) {
        return Err(DataError::new(
            "usage",
            "--registry is the registry's absolute path on the machine, without spaces",
        ));
    }
    if request.solo.is_some() && request.agent.is_some() && request.solo != request.agent {
        return Err(DataError::new(
            "usage",
            "--solo NAME also gets the mail that names nobody; leave --agent out",
        ));
    }
    let agent = request.solo.as_deref().or(request.agent.as_deref());
    if agent.is_some_and(|agent| !plain_name(agent)) {
        return Err(DataError::new("usage", "unusable --agent or --solo"));
    }
    let record_path = place.record(name);
    let record = read_or(&record_path, Value::Null)?;
    if !record.is_null() && record["team"].as_str() != Some(request.team.as_str()) {
        return Err(stop(format!(
            "{name} was added for team {}; remove it first",
            record["team"]
        )));
    }
    if place.teams_file.exists() {
        let known = &read_json(&place.teams_file)?["hosts"][name];
        if !known.is_null() && known["routes"] != json!([route_name(name)]) {
            return Err(stop(format!(
                "teams.json already reaches a host {name} by another route; choose another name"
            )));
        }
    }
    let declaration_path = place.declaration(&request.team);
    let mut declaration = match (&request.home_registry, declaration_path.exists()) {
        (_, true) => read_json(&declaration_path)?,
        (Some(registry), false) => new_declaration(
            &request.team,
            &crate::jsonfile::expand_home(registry).to_string_lossy(),
        ),
        (None, false) => {
            return Err(stop(format!(
                "team {} is not declared on this host; name its registry here with --home-registry",
                request.team
            )));
        }
    };
    accept(
        &mut declaration,
        &format!("{}@{name}", request.team),
        &crate::uplink::KINDS,
    )?;
    accept(
        &mut declaration,
        &format!("{}@{name}", crate::uplink::WATCHER),
        &["info"],
    )?;
    crate::model::parse_declaration(declaration.clone())?;
    let admin = Admin {
        ssh: &request.ssh,
        config: request.ssh_config.as_deref(),
    };
    let target = resolve_target(&admin)?;
    let pin = place.known_hosts(name);
    let pinned = std::fs::read_to_string(&pin).unwrap_or_default();
    if !pinned.is_empty() && pinned != target.known_hosts {
        return Err(stop(
            "the machine's host key is not the one pinned before; nothing was replaced. If the machine was rebuilt, remove it and add it again",
        ));
    }
    let seen = look(&admin, &request.registry)?;
    let program = seen.program;
    let own = std::env::current_exe()?;
    let own_bytes = std::fs::read(&own)?;
    let own_sha256 = crate::envelope::sha256_hex(&own_bytes);
    let home_program = crate::jsonfile::expand_home(&format!("~/{PROGRAM}"));
    if !plain_path(&home_program.to_string_lossy()) {
        return Err(stop("this account's home directory has an unusual path"));
    }

    let line = match std::fs::read_to_string(place.key(name).with_extension("pub")) {
        Ok(public) => key_line(&program, &place.host, name, &public)?,
        Err(_) => marked_line(&program, &place.host, name, NEW_KEY)?,
    };

    println!("machine {name} for team {}:", request.team);
    println!(
        "  there: program {PROGRAM} {}",
        if seen.program_sha256 == own_sha256 {
            "(there already)"
        } else {
            "copied"
        }
    );
    println!(
        "  there: agent-teams settings; every running agent of the registry may write to {}@{}",
        request.team, place.host
    );
    println!(
        "  there: mail that names nobody goes to {}",
        agent.unwrap_or("the registry's designated coordinator")
    );
    if let Some(solo) = &request.solo {
        println!("  there: agentctl may bring up only {solo} from now on; agents that run stay");
    }
    println!("  there: one marked line in ~/.ssh/authorized_keys, with a backup of the file:");
    println!("    {line}");
    println!(
        "    (`restrict`: no terminal, no forwarding; `command`: this program, whatever is asked)"
    );
    println!("  here: a message key for this machine, its host key pinned, a route, an entry in teams.json");
    println!(
        "  here: team {} accepts info, request and reply from {name}, and info from its watcher",
        request.team
    );
    println!("  here: user service {}, started", unit_name(name));
    if named.is_some() {
        println!("  here: this host is called {} from now on", place.host);
    }
    if !apply {
        println!("Nothing was changed. Run it again with --apply to do this.");
        return Ok(0);
    }

    // The record first: `remove` can then clean up after any failure.
    // Private, for it may name the owner's login there.
    let record = json!({"schema": "agent-teams-machine/v1", "name": name, "team": request.team,
        "ssh": request.ssh, "ssh_config": request.ssh_config, "program": program,
        "registry": request.registry});
    write_file(&record_path, format!("{record:#}\n").as_bytes(), 0o600)?;
    if named.is_some() {
        write_file(
            &place.config.join("host"),
            format!("{}\n", place.host).as_bytes(),
            0o644,
        )?;
    }
    let ssh_dir = place.state.join("ssh");
    std::fs::create_dir_all(&ssh_dir)?;
    std::fs::set_permissions(&ssh_dir, std::fs::Permissions::from_mode(0o700))?;
    write_file(&pin, target.known_hosts.as_bytes(), 0o600)?;
    let key = place.key(name);
    if !key.exists() {
        let made = Command::new("ssh-keygen")
            .args(["-q", "-t", "ed25519", "-N", "", "-C", "agent-teams", "-f"])
            .arg(&key)
            .stdin(Stdio::null())
            .status()?;
        if !made.success() {
            return Err(stop("ssh-keygen failed"));
        }
    }
    let public = std::fs::read_to_string(key.with_extension("pub"))?;
    if std::fs::read(&home_program).map_or(true, |bytes| bytes != own_bytes) {
        write_file(&home_program, &own_bytes, 0o755)?;
    }
    if seen.program_sha256 != own_sha256 {
        let dir = program.trim_end_matches("/agent-teams");
        let copy = format!(
            "set -e; umask 077; mkdir -p {dir}; t=$(mktemp {dir}/.new-XXXXXX); trap 'rm -f \"$t\"' EXIT; \
             cat > \"$t\"; chmod 755 \"$t\"; \"$t\" --version >/dev/null; mv -f \"$t\" {program}"
        );
        admin.run(&copy, &own_bytes).map_err(|e| {
            stop(format!(
                "the program could not be copied or does not run there: {e}"
            ))
        })?;
    }
    let side = json!({"name": name, "home": place.host, "team": request.team,
        "registry": request.registry, "agent": agent, "public_key": public.trim(),
        "solo": request.solo.is_some(),
        "program": program});
    ask_side(&admin, &program, "join", &side)
        .map_err(|e| stop(format!("the machine's side stopped: {e}")))?;

    let route = json!({"schema": "agent-teams-routes/v1", "routes": {route_name(name): {
        "driver": "ssh", "target": target.destination, "user": target.user,
        "identity": key.to_string_lossy(), "known_hosts": pin.to_string_lossy(),
        "link": {"mode": "persistent"},
        "uplink": {"teams": [request.team]}}}});
    write_file(
        &place.route_file(name),
        format!("{route:#}\n").as_bytes(),
        0o600,
    )?;
    let host = json!({"routes": [route_name(name)], "agent_teams": program});
    join_teams(place, &place.host, &request.team, name, host)?;
    write_json_atomic(&declaration_path, &declaration)?;
    start_service(place, name, &home_program)?;
    println!("Set up. Waiting for the link ...");
    let started = Instant::now();
    while started.elapsed() < LINK_WAIT && !link_is_up(place, name) {
        std::thread::sleep(Duration::from_millis(500));
    }
    let code = check(place, Some(name), false)?;
    if code == 0 {
        println!(
            "First message: agent-teams send {}@{name} --text '...'",
            request.team
        );
        println!(
            "Alerts from there: agentctl watch-agents --notify-team {}@{} (see the user guide)",
            request.team, place.host
        );
    }
    Ok(code)
}

/// One environment line for the unit, quoted as systemd wants it.
fn unit_environment(key: &str, value: &str) -> String {
    let value = value
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('%', "%%");
    format!("Environment=\"{key}={value}\"\n")
}

fn systemctl(args: &[&str]) -> Result<(), String> {
    let output = Command::new("systemctl")
        .arg("--user")
        .args(args)
        .output()
        .map_err(|e| format!("systemctl failed to start: {e}"))?;
    if output.status.success() {
        return Ok(());
    }
    let text = String::from_utf8_lossy(&output.stderr);
    Err(crate::envelope::escape_field(
        text.lines().last().unwrap_or("no message"),
    ))
}

fn start_service(place: &Place, name: &str, program: &Path) -> DataResult<()> {
    let mut environment = unit_environment("AGENT_TEAMS_HOST", &place.host);
    for key in [
        "PATH",
        "XDG_CONFIG_HOME",
        "XDG_STATE_HOME",
        "AGENT_TEAMS_STATE_DIR",
        "AGENT_TEAMS_AGENTCTL",
        "AGENTCTL_COORDINATOR_INDEX_DIR",
    ] {
        if let Ok(value) = std::env::var(key) {
            if !value.contains('\n') {
                environment.push_str(&unit_environment(key, &value));
            }
        }
    }
    // KillMode=process: a stop must not cut a delivery that is being typed.
    let unit = format!(
        "# Written by `agent-teams machine add {name}`, deleted by `machine remove {name}`.\n\
         [Unit]\nDescription=agent-teams link to {name}\nStartLimitIntervalSec=0\n\n\
         [Service]\n{environment}ExecStart={} link run {}\nRestart=always\nRestartSec=10\n\
         KillMode=process\n\n[Install]\nWantedBy=default.target\n",
        program.display(),
        route_name(name)
    );
    write_file(&place.unit_file(name), unit.as_bytes(), 0o600)?;
    let unit = unit_name(name);
    systemctl(&["daemon-reload"])
        .and_then(|()| systemctl(&["enable", &unit]))
        .and_then(|()| systemctl(&["restart", &unit]))
        .map_err(|e| stop(format!("the link's user service did not start: {e}")))
}

fn link_is_up(place: &Place, name: &str) -> bool {
    let Ok(state) = read_json(&place.link_health(name)) else {
        return false;
    };
    let fresh = state["checked_at"]
        .as_str()
        .and_then(crate::timeutil::parse_rfc3339_ms)
        .is_some_and(|at| (crate::timeutil::now_unix_ms() - at).abs() < 120_000);
    state["state"].as_str() == Some("up") && fresh
}

/// `machine remove`: undo `add`, also when the machine is gone.
pub fn remove(place: &Place, name: &str, apply: bool) -> DataResult<i32> {
    let record = known(place, name)?;
    let team = record["team"].as_str().unwrap_or_default();
    println!("remove machine {name} (team {team}):");
    println!("  here: service, route, key, pinned host key, teams.json entry, accept rule");
    println!("  there: our line in authorized_keys, the route to this host, its teams.json entry and accept rule");
    println!("  kept: message history on both sides, the program there; no agent is stopped");
    let waiting = waiting_for(place, name);
    if waiting > 0 {
        println!("  note: {waiting} unsettled message(s) for {name} will never arrive");
    }
    if !apply {
        println!("Nothing was changed. Run it again with --apply to do this.");
        return Ok(0);
    }
    let mut left: Vec<String> = Vec::new();
    let unit = place.unit_file(name);
    if unit.exists() {
        if let Err(e) = systemctl(&["disable", "--now", &unit_name(name)]) {
            left.push(format!(
                "here: service {} may still run: {e}",
                unit_name(name)
            ));
        }
        remove_file(&unit)?;
        let _ = systemctl(&["daemon-reload"]);
    }
    let admin = Admin {
        ssh: record["ssh"].as_str().unwrap_or_default(),
        config: record["ssh_config"].as_str(),
    };
    let request = json!({"name": name, "home": place.host, "team": team});
    let program = record["program"].as_str().unwrap_or_default();
    if !plain_path(program) {
        left.push("there: everything; the record names no program".to_string());
    } else if let Err(e) = ask_side(&admin, program, "leave", &request) {
        left.push(format!(
            "there: the line ending in {} in ~/.ssh/authorized_keys, and the settings ({e}). \
             Its key is deleted here, so the line opens nothing",
            key_marker(&place.host, name)
        ));
    }
    let key = place.key(name);
    for path in [
        place.route_file(name),
        key.with_extension("pub"),
        key,
        place.known_hosts(name),
        place.link_health(name),
        place
            .state
            .join("links")
            .join(format!("{}.uplink.lock", route_name(name))),
    ] {
        if let Err(e) = remove_file(&path) {
            left.push(format!("here: {}: {e}", path.display()));
        }
    }
    if leave_teams(place, team, name, &route_name(name))? {
        refuse(place, team, &format!("{team}@{name}"))?;
        refuse(place, team, &format!("{}@{name}", crate::uplink::WATCHER))?;
    }
    if left.is_empty() {
        remove_file(&place.record(name))?;
        println!("Removed.");
        return Ok(0);
    }
    println!("Removed, except:");
    for line in left {
        println!("  {line}");
    }
    println!(
        "Run it again when the machine answers, or delete {} if it is gone for good.",
        place.record(name).display()
    );
    Ok(1)
}

fn known(place: &Place, name: &str) -> DataResult<Value> {
    if !plain_name(name) || !place.record(name).exists() {
        return Err(DataError::new(
            "usage",
            format!("no machine {name:?}; see `agent-teams machine list`"),
        ));
    }
    read_json(&place.record(name))
}

fn names(place: &Place) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(place.state.join("machines"))
        .map(|files| {
            files
                .flatten()
                .filter_map(|f| {
                    f.file_name()
                        .to_string_lossy()
                        .strip_suffix(".json")
                        .map(str::to_string)
                })
                .filter(|name| plain_name(name))
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

/// `machine list`: what this host knows, without asking any machine.
pub fn list(place: &Place, as_json: bool) -> DataResult<i32> {
    let mut rows = Vec::new();
    for name in names(place) {
        let record = known(place, &name)?;
        let up = link_is_up(place, &name);
        let waiting = waiting_for(place, &name);
        rows.push(json!({"name": name, "team": record["team"], "link_up": up, "waiting": waiting}));
        if !as_json {
            println!(
                "{name}: team {}, link {}, {waiting} unsettled message(s) for it",
                record["team"].as_str().unwrap_or("?"),
                if up { "up" } else { "DOWN" }
            );
        }
    }
    if as_json {
        println!("{}", json!({ "machines": rows }));
    } else if rows.is_empty() {
        println!("no machines; see `agent-teams machine add`");
    }
    Ok(0)
}

/// `machine check`: read-only, both sides, one line for each finding.
pub fn check(place: &Place, name: Option<&str>, as_json: bool) -> DataResult<i32> {
    let wanted = match name {
        Some(name) => vec![name.to_string()],
        None => names(place),
    };
    let mut rows = Vec::new();
    for name in wanted {
        let record = known(place, &name)?;
        let mut row = |what: &str, ok: bool, hint: &str| {
            rows.push(json!({"machine": name, "check": what, "ok": ok, "hint": hint}));
            if !as_json {
                match ok {
                    true => println!("{name}: ok       {what}"),
                    false => println!("{name}: PROBLEM  {what}: {hint}"),
                }
            }
        };
        let active = systemctl(&["is-active", "--quiet", &unit_name(&name)]).is_ok();
        row(
            "link service runs",
            active,
            &format!("systemctl --user status {}", unit_name(&name)),
        );
        row(
            "its mail reaches this host",
            link_is_up(place, &name),
            "the link is down; the service's log says why",
        );
        let pong = read_json(&place.route_file(&name)).ok().is_some_and(|raw| {
            let def = RouteDef {
                name: route_name(&name),
                driver: "ssh".to_string(),
                raw: raw["routes"][route_name(&name)].clone(),
                source: place.route_file(&name),
            };
            let program = record["program"].as_str().unwrap_or("agent-teams");
            let mut route = SshRoute::from_def(
                &def.name,
                &def.raw,
                &place.host,
                program,
                &place.state.join("links"),
            );
            route.control_path = None;
            matches!(
                route.run_verb("ping", &json!({})),
                AttemptOutcome::Answered(_)
            )
        });
        row(
            "this host's mail reaches it",
            pong,
            "the message key is refused or the machine is unreachable; `machine add` again repairs it",
        );
        let admin = Admin {
            ssh: record["ssh"].as_str().unwrap_or_default(),
            config: record["ssh_config"].as_str(),
        };
        let request = json!({"name": name, "home": place.host, "team": record["team"]});
        let program = record["program"].as_str().unwrap_or_default();
        if !plain_path(program) {
            row("the record is usable", false, "`machine add` again");
            continue;
        }
        match ask_side(&admin, program, "check", &request) {
            Err(e) => row("the owner's ssh access works", false, &e),
            Ok(there) => {
                row(
                    "an agent there takes mail",
                    there["receiver"].as_bool() == Some(true),
                    "the agent that gets mail is missing or not running; `machine add` again with --agent",
                );
                row(
                    "both sides run the same version",
                    there["version"].as_str() == Some(env!("CARGO_PKG_VERSION")),
                    "`machine add` again copies this host's version",
                );
            }
        }
    }
    let ok = rows.iter().all(|row| row["ok"].as_bool() == Some(true));
    if as_json {
        println!("{}", json!({"ok": ok, "checks": rows}));
    } else if rows.is_empty() {
        println!("no machines; see `agent-teams machine add`");
    }
    Ok(i32::from(!ok))
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIABCDEFGHIJKLMNOPQRSTUVWXYZabcdef x@y";

    #[test]
    fn only_our_own_line_ever_changes() {
        let marker = key_marker("home", "cloud-1");
        let line = key_line("/home/u/p/agent-teams", "home", "cloud-1", KEY).expect("line");
        assert!(line.starts_with(
            "restrict,command=\"/home/u/p/agent-teams serve --stdio --peer home\" ssh-ed25519 "
        ));
        for theirs in [
            &b""[..],
            b"ssh-rsa AAAA someone\n",
            b"# note\r\n\nssh-rsa AAAA no newline at the end",
            b"\xff\xfe not text\n",
            b"ssh-rsa AAAA agent-teams-machine:home:cloud-1\n",
            b"restrict,command=\"x\" ssh-rsa AAAA agent-teams-machine:home:cloud-10\n",
        ] {
            let added = edit_keys(theirs, &marker, Some(&line)).expect("added");
            assert!(added.starts_with(theirs));
            assert!(added.ends_with(format!("{line}\n").as_bytes()));
            assert_eq!(edit_keys(&added, &marker, Some(&line)), None, "once only");
            let newer = line.replace("/p/", "/q/");
            let changed = edit_keys(&added, &marker, Some(&newer)).expect("changed");
            assert_eq!(changed.len(), added.len(), "replaced, not added");
            let removed = edit_keys(&changed, &marker, None).expect("removed");
            let mut want = theirs.to_vec();
            if !want.is_empty() && !want.ends_with(b"\n") {
                want.push(b'\n');
            }
            assert_eq!(removed, want);
            assert_eq!(edit_keys(theirs, &marker, None), None);
        }
    }

    #[test]
    fn a_forced_command_takes_no_unusual_input() {
        for bad in [
            "",
            "ssh-rsa AAAAC3NzaC1lZDI1NTE5AAAAIABCDEFGHIJKLMNOPQRSTUVWXYZabcdef",
            "ssh-ed25519 short",
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIABCDEFGHIJKLMNOPQRSTUVW\"XYZabcdef",
        ] {
            assert!(key_line("/p", "home", "c", bad).is_err(), "{bad}");
        }
        for path in ["relative", "/a b", "/a\"b", "/a$b", "/a\nb", "/a%b"] {
            assert!(key_line(path, "home", "c", KEY).is_err(), "{path}");
        }
        for name in ["", "-x", ".x", "a b", "a/b", "a\"b", "a%b", "a\n"] {
            assert!(!plain_name(name), "{name:?}");
        }
    }

    #[test]
    fn a_unit_value_cannot_start_another_setting() {
        assert_eq!(
            unit_environment("PATH", "/a\"b\\c%d"),
            "Environment=\"PATH=/a\\\"b\\\\c%%d\"\n"
        );
    }
}
