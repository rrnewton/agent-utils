//! `machine add|check|remove|list` end to end: the real binary on both
//! sides, each with its own home directory. The fake `ssh` lets the owner's
//! alias run any command as the machine, and the message key only what the
//! machine's real `authorized_keys` line forces. The fake `systemctl` runs
//! the unit file's own command.

use serde_json::{json, Value};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

static COUNTER: AtomicU64 = AtomicU64::new(0);
const BIN: &str = env!("CARGO_BIN_EXE_agent-teams");
const THEIRS: &str = "# the owner's keys\nssh-rsa AAAAowner owner@laptop";
const HOST_KEY: &str =
    "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIHostKeyHostKeyHostKeyHostKeyHostKeyHost";

const SSH: &str = r#"#!/bin/sh
# Fake ssh: -G, the owner's alias, or the message key.
root=@ROOT@; key=; config=; dump=
while [ $# -gt 0 ]; do case "$1" in
  -G) dump=1; shift;;
  -F) config=$2; shift 2;;
  -i) key=$2; shift 2;;
  -o|-l) shift 2;;
  --) shift; break;;
  *) break;;
esac; done
target=$1; shift
if [ -n "$dump" ]; then
  printf 'hostname cloud.example.net\nport 22\nuser agent\nuserknownhostsfile %s/known\n' "$root"
  [ -e "$root/proxy" ] && echo 'proxyjump other'
  exit 0
fi
[ -e "$root/gone" ] && { echo 'ssh: connect to host cloud.example.net port 22: Connection refused' >&2; exit 255; }
unset AGENT_TEAMS_HOST AGENT_TEAMS_STATE_DIR XDG_CONFIG_HOME XDG_STATE_HOME AGENT_TEAMS_AGENTCTL
export HOME="$root/cloud"
cd "$HOME"
if [ "$config" = none ]; then
  public=$(cut -d' ' -f2 "$key.pub")
  line=$(grep -F " $public " "$HOME/.ssh/authorized_keys") || { echo 'agent@cloud.example.net: Permission denied (publickey).' >&2; exit 255; }
  forced=$(printf '%s\n' "$line" | sed 's/^restrict,command="\([^"]*\)".*/\1/')
  exec $forced
fi
[ "$target" = cloud-alias ] || exit 255
exec sh -c "$*"
"#;

const SYSTEMCTL: &str = r#"#!/bin/sh
# Fake systemctl --user: runs the unit's ExecStart with its Environment.
root=@ROOT@; shift; verb=$1; shift
echo "$verb $*" >> "$root/systemctl.log"
# Only the shell that started the service signals it: this asks and waits.
stop() {
  [ -e "$root/unit.on" ] || return 0
  : > "$root/unit.stop"
  while [ -e "$root/unit.on" ]; do sleep 0.05; done
}
case "$verb" in
  restart) stop
    unit="$root/home/.config/systemd/user/$1"
    run=$(sed -n 's/^ExecStart=//p' "$unit")
    sed -n 's/^Environment="\(.*\)"$/\1/p' "$unit" > "$root/unit.env"
    while IFS= read -r pair; do export "$pair"; done < "$root/unit.env"
    : > "$root/unit.on"
    (
      $run & service=$!
      while [ -d "$root" ] && [ ! -e "$root/unit.stop" ] && kill -0 "$service"; do
        sleep 0.05
      done
      kill -TERM "$service"
      wait "$service"
      # The request first: it must not reach the next service.
      [ -e "$root/unit.stop" ] && mv "$root/unit.stop" "$root/unit.stopped"
      mv "$root/unit.on" "$root/unit.off"
    ) >> "$root/unit.log" 2>&1 &;;
  disable) stop;;
  is-active) [ -e "$root/unit.on" ];;
esac
"#;

struct World {
    root: PathBuf,
}

impl World {
    fn new() -> World {
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let root =
            std::env::temp_dir().join(format!("agent-teams-machine-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for dir in [
            "cloud/.ssh",
            "cloud/.local/bin",
            "bin",
            "home/reg/agents/coord",
        ] {
            std::fs::create_dir_all(root.join(dir)).expect("dir");
        }
        let world = World { root };
        let place = world.root.display().to_string();
        world.program("bin/ssh", &SSH.replace("@ROOT@", &place));
        world.program("bin/systemctl", &SYSTEMCTL.replace("@ROOT@", &place));
        // No agentctl may run for real; both sides get one that refuses.
        world.program("fake-agentctl", "#!/bin/sh\nexit 1\n");
        world.program("cloud/.local/bin/agentctl", "#!/bin/sh\nexit 1\n");
        world.write("known", &format!("cloud.example.net {HOST_KEY}\n"));
        world.write(KEYS, THEIRS);
        world.write("home/reg/coordinator.json", r#"{"name": "coord"}"#);
        world.write("home/reg/agents/coord/agent.json", r#"{"name": "coord"}"#);
        for agent in ["cl-a", "cl-b"] {
            let dir = format!("cloud/work/reg/agents/{agent}");
            std::fs::create_dir_all(world.root.join(&dir)).expect("agent");
            world.write(
                &format!("{dir}/agent.json"),
                &json!({"name": agent}).to_string(),
            );
        }
        world
    }

    fn write(&self, path: &str, text: &str) {
        std::fs::write(self.root.join(path), text).expect("write");
    }

    fn read(&self, path: &str) -> String {
        std::fs::read_to_string(self.root.join(path)).unwrap_or_default()
    }

    fn exists(&self, path: &str) -> bool {
        self.root.join(path).exists()
    }

    fn json(&self, path: &str) -> Value {
        serde_json::from_str(&self.read(path)).unwrap_or(Value::Null)
    }

    fn mode(&self, path: &str) -> u32 {
        let meta = std::fs::metadata(self.root.join(path)).expect(path);
        meta.permissions().mode() & 0o777
    }

    fn program(&self, path: &str, text: &str) {
        self.write(path, text);
        std::fs::set_permissions(self.root.join(path), std::fs::Permissions::from_mode(0o755))
            .expect("mode");
    }

    fn run(&self, args: &[&str]) -> (i32, String) {
        let path = std::env::var("PATH").unwrap_or_default();
        let output = Command::new(BIN)
            .args(args)
            .env("PATH", format!("{}/bin:{path}", self.root.display()))
            .env("HOME", self.root.join("home"))
            .env("AGENT_TEAMS_HOST", "home")
            .env("AGENT_TEAMS_AGENTCTL", self.root.join("fake-agentctl"))
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("XDG_STATE_HOME")
            .env_remove("AGENT_TEAMS_STATE_DIR")
            .env_remove("AGENT_TEAMS_FILE")
            .output()
            .expect("agent-teams");
        (
            output.status.code().unwrap_or(-1),
            format!(
                "{}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            ),
        )
    }

    fn add(&self, more: &[&str]) -> (i32, String) {
        let there = self.root.join("cloud/work/reg").display().to_string();
        let here = self.root.join("home/reg").display().to_string();
        let mut args = vec!["machine", "add", "cloud-1", "--ssh", "cloud-alias"];
        args.extend(["--team", "crew", "--registry", &there]);
        args.extend(["--home-registry", &here]);
        args.extend(more);
        self.run(&args)
    }

    /// Every file under both homes with its content.
    fn files(&self) -> Vec<(PathBuf, Vec<u8>)> {
        let mut out = Vec::new();
        let mut dirs = vec![self.root.join("home"), self.root.join("cloud")];
        while let Some(dir) = dirs.pop() {
            for entry in std::fs::read_dir(dir).expect("dir").flatten() {
                if entry.file_type().expect("type").is_dir() {
                    dirs.push(entry.path());
                } else {
                    let text = std::fs::read(entry.path()).unwrap_or_default();
                    out.push((entry.path(), text));
                }
            }
        }
        out.sort();
        out
    }
}

impl Drop for World {
    fn drop(&mut self) {
        // The fake service of this test, when it still runs.
        if self.exists("unit.on") {
            let _ = std::fs::write(self.root.join("unit.stop"), "");
            let asked = Instant::now();
            while self.exists("unit.on") && asked.elapsed() < Duration::from_secs(10) {
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "timed out: {what}"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
}

const KEYS: &str = "cloud/.ssh/authorized_keys";
const CLOUD_TEAMS: &str = "cloud/.config/agent-teams/teams.json";
const CLOUD_ROUTE: &str = "cloud/.config/agent-teams/routes.d/machine-home.json";
const CLOUD_DECLARATION: &str = "cloud/.local/state/agent-teams/teams.d/crew/declaration.json";
const HOME_TEAMS: &str = "home/.config/agent-teams/teams.json";
const HOME_ROUTE: &str = "home/.config/agent-teams/routes.d/machine-cloud-1.private.json";
const HOME_DECLARATION: &str = "home/.local/state/agent-teams/teams.d/crew/declaration.json";
const KEY: &str = "home/.local/state/agent-teams/ssh/machine-cloud-1";
const PIN: &str = "home/.local/state/agent-teams/ssh/machine-cloud-1.known_hosts";
const RECORD: &str = "home/.local/state/agent-teams/machines/cloud-1.json";
const HEALTH: &str = "home/.local/state/agent-teams/links/machine-cloud-1.json";
const UNIT: &str = "home/.config/systemd/user/agent-teams-link-cloud-1.service";
const APPLY: [&str; 3] = ["--agent", "cl-a", "--apply"];

#[test]
fn a_plan_changes_nothing_and_apply_connects_both_ways() {
    let world = World::new();
    let before = world.files();
    let (code, out) = world.add(&["--agent", "cl-a"]);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("Nothing was changed"), "{out}");
    assert!(!out.contains("cloud.example.net"), "no address: {out}");
    assert_eq!(
        world.files(),
        before,
        "a plan writes nothing on either side"
    );
    assert!(!world.exists("systemctl.log"));
    let planned = out
        .lines()
        .find(|line| line.contains("command=\""))
        .expect("the plan shows the key line")
        .trim()
        .to_string();

    let (code, out) = world.add(&APPLY);
    let log = world.read("unit.log");
    assert!(!out.contains("cloud.example.net"), "no address: {out}");
    for ok in [
        "link service runs",
        "its mail reaches this host",
        "this host's mail reaches it",
        "an agent there takes mail",
        "both sides run the same version",
    ] {
        assert!(out.contains(&format!("ok       {ok}")), "{ok}: {out} {log}");
    }
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("--notify-team crew@home "), "{out}");

    // One more line for the machine, the owner's untouched, a backup.
    let keys = world.read(KEYS);
    assert!(
        keys.starts_with(&format!("{THEIRS}\nrestrict,command=\"")),
        "{keys}"
    );
    assert_eq!(keys.lines().count(), 3, "{keys}");
    let record: serde_json::Value = serde_json::from_str(&world.read(RECORD)).expect("record");
    assert!(
        record["registry"]
            .as_str()
            .is_some_and(|path| path.starts_with('/')),
        "agentctl --on needs it: {record}"
    );
    // The plan showed this very line, only the new key was missing.
    let added = keys.lines().last().expect("line");
    let (before_key, after_key) = planned
        .split_once("<public key made by --apply>")
        .expect("gap");
    let key = added
        .strip_prefix(before_key)
        .and_then(|rest| rest.strip_suffix(after_key))
        .expect("the planned line");
    assert!(key.starts_with("AAAA") && !key.contains(' '), "{key}");
    let (_, again) = world.add(&["--agent", "cl-a"]);
    assert!(again.lines().any(|line| line.trim() == added), "{again}");
    assert!(
        keys.ends_with(" agent-teams-machine:home:cloud-1\n"),
        "{keys}"
    );
    assert!(!keys.contains("--peer-auth"), "{keys}");
    assert_eq!(world.mode(KEYS), 0o600);
    let backups: Vec<_> = world
        .files()
        .into_iter()
        .filter(|(path, _)| path.to_string_lossy().contains("authorized_keys.before-"))
        .collect();
    assert_eq!(backups.len(), 1);
    assert_eq!(backups[0].1, THEIRS.as_bytes());

    // The machine holds no key and no address of home.
    let route = world.json(CLOUD_ROUTE)["routes"]["home"].clone();
    assert_eq!(route["driver"], "uplink");
    assert!(route["target"].is_null() && route["identity"].is_null());
    let cloud = world.root.join("cloud");
    assert!(!world.files().iter().any(|(path, text)| {
        path.starts_with(&cloud)
            && path.file_name().is_some_and(|name| name != "agent-teams")
            && String::from_utf8_lossy(text).contains("PRIVATE KEY")
    }));
    let declaration = world.json(CLOUD_DECLARATION);
    assert_eq!(declaration["members"], true);
    assert_eq!(declaration["deliverer"]["agent"], "cl-a");
    assert_eq!(declaration["limits"]["pace_at_limit"], true);
    assert_eq!(declaration["accepts_from"][0]["sender"], "crew@home");
    assert_eq!(
        world.json(HOME_DECLARATION)["accepts_from"],
        json!([
            {"sender": "crew@cloud-1", "kinds": ["info", "request", "reply"]},
            {"sender": "service:agentctl-watch@cloud-1", "kinds": ["info"]},
        ])
    );
    assert_eq!(
        world.json("cloud/.config/agent-teams/teams.json")["hosts"]["cloud-1"]["services"],
        json!({"agentctl-watch": {"unit": "agent-watch-agents.service", "team": "crew"}})
    );
    assert_eq!(world.mode(HOME_ROUTE), 0o600);
    assert_eq!(world.mode(KEY), 0o600);

    // A second add changes no key line, and can move the unnamed mail.
    let (code, out) = world.add(&["--agent", "cl-b", "--apply"]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(world.read(KEYS), keys);
    assert_eq!(world.json(CLOUD_DECLARATION)["deliverer"]["agent"], "cl-b");
    let entries = world.json(CLOUD_TEAMS)["teams"]["crew"]["entries"].clone();
    assert_eq!(entries.as_array().map(Vec::len), Some(2));
    let (_, out) = world.run(&["machine", "list"]);
    assert!(
        out.contains("cloud-1: team crew, link up, 0 unsettled"),
        "{out}"
    );

    let (code, out) = world.run(&["machine", "remove", "cloud-1"]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(world.read(KEYS), keys, "a plan removes nothing");
    let (code, out) = world.run(&["machine", "remove", "cloud-1", "--apply"]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(world.read(KEYS), format!("{THEIRS}\n"));
    for path in [HOME_ROUTE, UNIT, KEY, PIN, RECORD, CLOUD_ROUTE] {
        assert!(!world.exists(path), "{path}");
    }
    assert!(!world.exists(&format!("{KEY}.pub")));
    assert!(world.json(CLOUD_TEAMS)["hosts"]["home"].is_null());
    assert!(world.json(HOME_TEAMS)["hosts"]["cloud-1"].is_null());
    assert_eq!(world.json(HOME_DECLARATION)["accepts_from"], json!([]));
    assert!(!world.exists("unit.on"), "the service is stopped");
}

#[test]
fn a_host_key_that_is_unknown_or_changed_stops_before_any_change() {
    let world = World::new();
    world.write("known", "other.example.net ssh-ed25519 AAAA\n");
    let before = world.files();
    let (code, out) = world.add(&APPLY);
    assert_eq!(code, 2, "{out}");
    assert!(out.contains("host key is not known"), "{out}");
    assert_eq!(world.files(), before);

    let good = format!("cloud.example.net {HOST_KEY}\n");
    world.write("known", &good);
    let (code, out) = world.add(&APPLY);
    assert_eq!(code, 0, "{out}");
    assert_eq!(world.read(PIN), good);
    world.write("known", &good.replace("HostKey", "EvilKey"));
    let (code, out) = world.add(&APPLY);
    assert_eq!(code, 2, "{out}");
    assert!(out.contains("nothing was replaced"), "{out}");
    assert_eq!(world.read(PIN), good);
}

#[test]
fn whatever_does_not_fit_stops_before_any_change() {
    let world = World::new();
    let agentctl = "cloud/.local/bin/agentctl";
    for (why, more) in [
        ("a jump host", &APPLY[..]),
        ("no answer", &APPLY),
        ("no agentctl there", &APPLY),
        ("an unusable agent name", &["--agent", "a b", "--apply"]),
    ] {
        match why {
            "a jump host" => world.write("proxy", ""),
            "no answer" => world.write("gone", ""),
            "no agentctl there" => {
                std::fs::remove_file(world.root.join(agentctl)).expect("away");
            }
            _ => {}
        }
        let before = world.files();
        let (code, out) = world.add(more);
        assert_eq!(code, 2, "{why}: {out}");
        assert_eq!(world.files(), before, "{why}: {out}");
        for flag in ["proxy", "gone"] {
            let _ = std::fs::remove_file(world.root.join(flag));
        }
        world.program(agentctl, "#!/bin/sh\nexit 1\n");
    }
    // What only the machine itself can refuse leaves its settings alone,
    // and `remove` clears what the attempt left.
    for (why, more) in [
        ("an unknown agent", &["--agent", "cl-x", "--apply"][..]),
        ("nobody for unnamed mail", &["--apply"]),
    ] {
        let (code, out) = world.add(more);
        assert_eq!(code, 2, "{why}: {out}");
        assert_eq!(world.read(KEYS), THEIRS, "{why}");
        assert!(!world.exists(CLOUD_TEAMS) && !world.exists(UNIT), "{why}");
    }
    let (code, out) = world.run(&["machine", "remove", "cloud-1", "--apply"]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(world.read(KEYS), THEIRS);
    assert!(!world.exists(KEY) && !world.exists(RECORD));
}

#[test]
fn removing_a_machine_that_is_gone_says_what_is_left_there() {
    let world = World::new();
    let (code, out) = world.add(&APPLY);
    assert_eq!(code, 0, "{out}");
    world.write("gone", "");
    let (code, out) = world.run(&["machine", "check", "cloud-1"]);
    assert_eq!(code, 1, "{out}");
    assert!(!out.contains("cloud.example.net"), "{out}");
    let (code, out) = world.run(&["machine", "remove", "cloud-1", "--apply"]);
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("agent-teams-machine:home:cloud-1"), "{out}");
    assert!(!world.exists(KEY) && !world.exists(UNIT));
    std::fs::remove_file(world.root.join("gone")).expect("back");
    let (code, out) = world.run(&["machine", "remove", "cloud-1", "--apply"]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(world.read(KEYS), format!("{THEIRS}\n"));
}

#[test]
fn an_outage_is_noticed_and_the_log_names_no_address() {
    let world = World::new();
    let (code, out) = world.add(&APPLY);
    assert_eq!(code, 0, "{out}");
    world.run(&["link", "down", "machine-cloud-1"]);
    wait_for("the session's end", || {
        world.read("unit.log").contains("closed by")
    });
    world.write("gone", "");
    // Without the record of the manual down, the runner tries again.
    std::fs::remove_file(world.root.join(HEALTH)).expect("health");
    wait_for("the refusal", || {
        world.read("unit.log").contains("Connection refused")
    });
    let log = world.read("unit.log");
    assert!(!log.contains("cloud.example.net"), "{log}");
}

/// Review point 1: a host already known by another route is left alone by a
/// refused `add` and by the `remove` after it, on either side.
#[test]
fn an_older_host_of_the_same_name_survives() {
    let older = |host: &str| {
        json!({"schema": "agent-teams-teams/v1",
            "hosts": {host: {"routes": ["older"]}},
            "teams": {"crew": {"primary": host,
                "entries": [{"host": host, "contacts": [{"kind": "host"}]}]}}})
        .to_string()
    };
    let world = World::new();
    std::fs::create_dir_all(world.root.join("home/.config/agent-teams")).expect("config");
    world.write(HOME_TEAMS, &older("cloud-1"));
    let before = world.files();
    let (code, out) = world.add(&APPLY);
    assert_eq!(code, 2, "{out}");
    assert_eq!(world.files(), before, "{out}");

    let world = World::new();
    std::fs::create_dir_all(world.root.join("cloud/.config/agent-teams")).expect("config");
    world.write(CLOUD_TEAMS, &older("home"));
    let (code, out) = world.add(&APPLY);
    assert_eq!(code, 2, "{out}");
    let (code, out) = world.run(&["machine", "remove", "cloud-1", "--apply"]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(world.read(CLOUD_TEAMS), older("home"));
    assert_eq!(world.read(KEYS), THEIRS);
}

/// Review point 4: the owner's login on the machine is nobody else's to read.
#[test]
fn the_record_is_private() {
    let world = World::new();
    let (code, out) = world.add(&APPLY);
    assert_eq!(code, 0, "{out}");
    assert_eq!(world.mode(RECORD), 0o600);
}

/// The plan's line is the written one also where the home directory is a link.
#[test]
fn a_linked_home_directory_changes_nothing_about_the_key_line() {
    let world = World::new();
    let at = |name: &str| world.root.join(name);
    std::fs::rename(at("cloud"), at("cloud-disk")).expect("rename");
    std::os::unix::fs::symlink(at("cloud-disk"), at("cloud")).expect("link");
    let (code, out) = world.add(&["--agent", "cl-a"]);
    assert_eq!(code, 0, "{out}");
    let shown = out
        .lines()
        .find_map(|line| line.trim().split_once("<public key made by --apply>"))
        .expect("the plan shows the key line");
    let (code, out) = world.add(&APPLY);
    assert_eq!(code, 0, "{out}");
    let keys = world.read(KEYS);
    let written = keys.lines().last().expect("line");
    assert!(
        written.starts_with(shown.0) && written.ends_with(shown.1),
        "{shown:?} {written}"
    );
}

const AGENTCTL: &str = r#"#!/bin/sh
# Fake agentctl of the machine: knows only `solo`.
[ "$1 $3" = "--registry solo" ] || exit 1
echo "$2 $4 $5" >> "$HOME/solo.log"
echo '{"solo": null, "other_running_agents": ["cl-b"]}'
"#;

/// `--solo NAME`: the machine's agentctl is told, and names who else runs.
#[test]
fn solo_tells_the_machines_agentctl() {
    let world = World::new();
    let solo = ["--solo", "cl-a", "--apply"];
    // An agentctl that does not know the setting: stop before the first change.
    let keys = world.read(KEYS);
    let (code, out) = world.add(&solo);
    assert_ne!(code, 0, "{out}");
    assert!(out.contains("agentctl 0.56.0 or newer"), "{out}");
    assert_eq!(world.read(KEYS), keys, "no key line");
    world.program("cloud/.local/bin/agentctl", AGENTCTL);
    let (code, out) = world.add(&["--solo", "cl-a"]);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("may bring up only cl-a"), "{out}");
    assert_eq!(world.read("cloud/solo.log"), "", "a plan sets nothing");
    let (code, out) = world.add(&solo);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("still running beside it: cl-b"), "{out}");
    let registry = world.root.join("cloud/work/reg");
    let registry = registry.display();
    assert_eq!(
        world.read("cloud/solo.log"),
        format!("{registry} show \n{registry} set cl-a\n")
    );
    let (code, out) = world.add(&["--solo", "cl-a", "--agent", "cl-b"]);
    assert_ne!(code, 0, "{out}");
}
