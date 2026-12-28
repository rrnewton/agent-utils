//! The uplink end to end: the real binary on both sides, with a fake
//! `ssh` that starts the machine's `serve` under its own state; and the
//! two halves joined by a socket pair that a test can cut at any byte.
//! "home" runs on host-a, "fleet" on host-b, which cannot dial host-a.

use agent_teams::envelope::build_envelope;
use agent_teams::uplink::{answer_session, send_waiting, Gate, SessionEnd, UplinkPolicy};
use serde_json::{json, Value};
use std::io::{BufReader, Write};
use std::net::Shutdown;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

static COUNTER: AtomicU64 = AtomicU64::new(0);
const BIN: &str = env!("CARGO_BIN_EXE_agent-teams");

struct World {
    root: PathBuf,
}

/// `link run`, ended with the test.
struct Runner(Child);

impl Drop for Runner {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl World {
    fn new(uplink: &str) -> World {
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let root =
            std::env::temp_dir().join(format!("agent-teams-uplink-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let world = World { root };
        let entry = |host: &str| json!({"primary": host, "entries": [{"host": host, "contacts": [{"kind": "host"}]}]});
        for (host, routes, defs) in [
            (
                "host-a",
                json!({"host-a": {"routes": ["local"]}, "host-b": {"routes": ["to-b"], "agent_teams": BIN}}),
                json!({"to-b": {"driver": "ssh", "target": "host-b.example.net",
                    "link": {"mode": "persistent", "ping_seconds": 1, "down_after_failures": 1},
                    "uplink": serde_json::from_str::<Value>(uplink).expect("uplink")}}),
            ),
            (
                "host-b",
                json!({"host-b": {"routes": ["local"]}, "host-a": {"routes": ["home"]}}),
                json!({"home": {"driver": "uplink"}}),
            ),
        ] {
            let config = world.config(host).join("agent-teams");
            std::fs::create_dir_all(config.join("routes.d")).expect("config");
            std::fs::create_dir_all(world.state(host)).expect("state");
            std::fs::set_permissions(world.state(host), std::fs::Permissions::from_mode(0o700))
                .expect("mode");
            let teams = json!({"schema": "agent-teams-teams/v1", "hosts": routes, "teams": {
                "home": entry("host-a"), "fleet": entry("host-b"), "crew": entry("host-b")}});
            std::fs::write(config.join("teams.json"), teams.to_string()).expect("teams");
            let defs = json!({"schema": "agent-teams-routes/v1", "routes": defs});
            std::fs::write(config.join("routes.d/r.json"), defs.to_string()).expect("routes");
        }
        // The fake ssh: refuses while the machine is "down", else runs what
        // a forced command would, as host-b.
        let bin = world.root.join("bin");
        std::fs::create_dir_all(&bin).expect("bin");
        std::fs::write(
            bin.join("ssh"),
            format!(
                "#!/bin/sh\n[ -e '{root}/down' ] && exit 255\n\
                 XDG_CONFIG_HOME='{config}' AGENT_TEAMS_STATE_DIR='{state}' AGENT_TEAMS_HOST=host-b \
                 exec '{BIN}' serve --stdio --peer host-a\n",
                root = world.root.display(),
                config = world.config("host-b").display(),
                state = world.state("host-b").display(),
            ),
        )
        .expect("ssh");
        std::fs::set_permissions(bin.join("ssh"), std::fs::Permissions::from_mode(0o755))
            .expect("ssh mode");
        world.init("host-a", "home", &["fleet", "crew"]);
        world.init("host-b", "fleet", &["home"]);
        world.init("host-b", "crew", &["home"]);
        world
    }

    fn init(&self, host: &str, team: &str, accepts: &[&str]) {
        let pid = std::process::id().to_string();
        let mut args = vec![
            "init",
            team,
            "--coordinator-self",
            "--coordinator-pid",
            &pid,
        ];
        args.extend(["--deliver", "hook-inbox"]);
        for from in accepts {
            args.extend(["--accepts-from", from]);
        }
        let (code, out, err) = self.run(host, &args);
        assert_eq!(code, 0, "init {team}: {out} {err}");
    }

    fn config(&self, host: &str) -> PathBuf {
        self.root.join(host).join("config")
    }

    fn state(&self, host: &str) -> PathBuf {
        self.root.join(host).join("state")
    }

    fn command(&self, host: &str, args: &[&str]) -> Command {
        let path = std::env::var("PATH").unwrap_or_default();
        let mut command = Command::new(BIN);
        command
            .args(args)
            .env("PATH", format!("{}/bin:{path}", self.root.display()))
            .env("XDG_CONFIG_HOME", self.config(host))
            .env("AGENT_TEAMS_STATE_DIR", self.state(host))
            .env("AGENT_TEAMS_HOST", host);
        command
    }

    fn run(&self, host: &str, args: &[&str]) -> (i32, String, String) {
        let output = self.command(host, args).output().expect("agent-teams");
        (
            output.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&output.stdout).into_owned(),
            String::from_utf8_lossy(&output.stderr).into_owned(),
        )
    }

    /// Queue one message and return its ID.
    fn send(&self, host: &str, from: &str, to: &str, text: &str) -> String {
        let (code, out, err) = self.run(
            host,
            &[
                "send",
                to,
                "--from-team",
                from,
                "--text",
                text,
                "--json",
                "--queue-anyway",
            ],
        );
        assert_eq!(code, 75, "{out} {err}");
        let value: Value = serde_json::from_str(&out).expect("send json");
        value["id"].as_str().expect("id").to_string()
    }

    fn start_link(&self) -> Runner {
        Runner(
            self.command("host-a", &["link", "run", "to-b"])
                .stdout(Stdio::null())
                .spawn()
                .expect("link run"),
        )
    }

    /// Message bodies waiting in a team's hook inbox.
    fn inbox(&self, host: &str, team: &str) -> Vec<String> {
        let dir = self
            .state(host)
            .join("teams.d")
            .join(team)
            .join("hook-inbox");
        std::fs::read_dir(dir)
            .map(|files| {
                files
                    .flatten()
                    .filter(|f| f.path().extension().is_some_and(|x| x == "json"))
                    .filter_map(|f| std::fs::read_to_string(f.path()).ok())
                    .collect()
            })
            .unwrap_or_default()
    }

    fn ledger_count(&self) -> usize {
        agent_teams::ledger::list_entries(&self.state("host-a"), "home").len()
    }

    fn outbox_state(&self, host: &str, id: &str) -> String {
        agent_teams::sender::read_outbox(&self.state(host), id).expect("outbox entry")["state"]
            .as_str()
            .unwrap_or_default()
            .to_string()
    }

    /// One session over a socket pair. `cut` ends it after that many bytes
    /// of the machine's requests, `answers` after that many answers.
    fn session(&self, policy: &UplinkPolicy, cut: Option<usize>, answers: Option<usize>) {
        let (home, machine) = UnixStream::pair().expect("pair");
        let state = self.state("host-b");
        let reader = BufReader::new(machine.try_clone().expect("clone"));
        let out = CutWriter {
            stream: machine,
            bytes: cut,
            writes: None,
        };
        let sender = std::thread::spawn(move || {
            send_waiting(&state, "host-a", reader, out, Duration::from_secs(1)).expect("machine");
        });
        let state = self.state("host-a");
        let senders = ["fleet".to_string(), "crew".to_string()];
        let gate = Gate {
            state: &state,
            this_host: "host-a",
            peer: "host-b",
            senders: &senders,
            policy,
        };
        let started = Instant::now();
        let end = answer_session(
            &gate,
            BufReader::new(home.try_clone().expect("clone")),
            &mut CutWriter {
                stream: home.try_clone().expect("clone"),
                bytes: None,
                writes: answers,
            },
            Duration::from_secs(20),
            || {},
            || started.elapsed() > Duration::from_secs(4),
        );
        assert_ne!(end, SessionEnd::Silent);
        let _ = home.shutdown(Shutdown::Both);
        sender.join().expect("machine thread");
    }
}

impl Drop for World {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// A stream that breaks after so many bytes, or so many lines.
struct CutWriter {
    stream: UnixStream,
    bytes: Option<usize>,
    writes: Option<usize>,
}

impl Write for CutWriter {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        let mut allowed = data.len();
        if let Some(left) = self.bytes.as_mut() {
            allowed = allowed.min(*left);
            *left -= allowed;
        }
        if self.writes == Some(0) {
            allowed = 0;
        }
        if allowed == 0 {
            let _ = self.stream.shutdown(Shutdown::Both);
            return Err(std::io::ErrorKind::BrokenPipe.into());
        }
        let written = self.stream.write(&data[..allowed])?;
        if data[..written].contains(&b'\n') {
            if let Some(left) = self.writes.as_mut() {
                *left -= 1;
            }
        }
        Ok(written)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.stream.flush()
    }
}

fn policy(per_hour: u64) -> UplinkPolicy {
    UplinkPolicy {
        teams: vec!["home".to_string()],
        per_hour,
        max_body_bytes: 1_000,
    }
}

fn wait_for(what: &str, seconds: u64, mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(
            start.elapsed() < Duration::from_secs(seconds),
            "timed out waiting: {what}"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
}

const UPLINK: &str = r#"{"teams": ["home"]}"#;

#[test]
fn mail_goes_both_ways_and_the_sender_gets_proof() {
    let world = World::new(UPLINK);
    let (code, out, err) = world.run(
        "host-b",
        &[
            "send",
            "home",
            "--from-team",
            "fleet",
            "--text",
            "Build is red.",
        ],
    );
    assert_eq!(code, 75, "{out} {err}");
    assert!(
        format!("{out}{err}").contains("waits for host-a to collect it"),
        "{out} {err}"
    );
    let _link = world.start_link();
    wait_for("the machine's mail", 20, || {
        world.inbox("host-a", "home").len() == 1
    });

    let (_, out, _) = world.run("host-a", &["hook", "--team", "home"]);
    assert!(out.contains("Build is red."), "{out}");
    assert!(
        out.contains("report from an agent on machine host-b, not from the owner or a user"),
        "{out}"
    );
    assert!(out.contains("via uplink:host-b"), "{out}");
    world.run("host-a", &["hook", "--team", "home"]);

    let entry = agent_teams::ledger::list_entries(&world.state("host-a"), "home").remove(0);
    let id = entry["id"].as_str().expect("id").to_string();
    wait_for("the receipt", 30, || {
        world.outbox_state("host-b", &id) == "delivered"
    });
    let (code, out, err) = world.run("host-b", &["status", &id]);
    assert_eq!(code, 0, "{out} {err}");

    let (code, out, err) = world.run(
        "host-a",
        &["reply", &id, "--from-team", "home", "--text", "Fix it."],
    );
    assert_eq!(code, 75, "{out} {err}");
    assert_eq!(world.inbox("host-b", "fleet").len(), 1);
}

#[test]
fn mail_from_both_sides_waits_out_an_outage() {
    let world = World::new(UPLINK);
    std::fs::write(world.root.join("down"), "").expect("down");
    let _link = world.start_link();
    let up = world.send("host-b", "fleet", "home", "from the machine");
    let down = world.send("host-a", "home", "fleet", "from home");
    std::thread::sleep(Duration::from_secs(3));
    assert_eq!(world.ledger_count(), 0);
    assert_eq!(world.outbox_state("host-b", &up), "deferred");
    let expires = agent_teams::sender::read_outbox(&world.state("host-a"), &down).expect("entry")
        ["envelope"]["not_after"]
        .as_str()
        .and_then(agent_teams::timeutil::parse_rfc3339_ms)
        .expect("not_after");
    assert!(
        expires > agent_teams::timeutil::now_unix_ms() + 23 * 3_600_000,
        "mail to a machine lives a day"
    );
    std::fs::remove_file(world.root.join("down")).expect("up");
    wait_for("both messages", 40, || {
        world.inbox("host-a", "home").len() == 1 && world.inbox("host-b", "fleet").len() == 1
    });
}

#[test]
fn link_down_ends_the_session_and_link_up_brings_it_back() {
    let world = World::new(UPLINK);
    let _link = world.start_link();
    world.send("host-b", "fleet", "home", "one");
    wait_for("the first message", 20, || world.ledger_count() == 1);
    let (code, _, err) = world.run("host-a", &["link", "down", "to-b"]);
    assert_eq!(code, 0, "{err}");
    std::thread::sleep(Duration::from_secs(3));
    world.send("host-b", "fleet", "home", "two");
    std::thread::sleep(Duration::from_secs(3));
    assert_eq!(world.ledger_count(), 1, "a manual down holds");
    world.run("host-a", &["link", "up", "to-b"]);
    wait_for("the second message", 20, || world.ledger_count() == 2);

    let (code, _, err) = world.run("host-a", &["link", "run", "to-b"]);
    assert_ne!(code, 0);
    assert!(err.contains("holds this uplink"), "{err}");
}

/// Cut the line inside the verb, the length, the envelope, right after it,
/// and before each answer: one copy arrives, and the sender learns of it.
#[test]
fn a_cut_at_any_step_neither_loses_nor_doubles_a_message() {
    let cuts = [
        (Some(0), None),
        (Some(3), None),
        (Some(8), None),
        (Some(300), None),
        (None, Some(0)),
        (None, Some(1)),
    ];
    let runs: Vec<_> = cuts
        .into_iter()
        .map(|(bytes, answers)| {
            std::thread::spawn(move || {
                let world = World::new(UPLINK);
                let id = world.send("host-b", "fleet", "home", "only once");
                world.session(&policy(30), bytes, answers);
                world.session(&policy(30), None, None);
                assert_eq!(world.ledger_count(), 1, "cut {bytes:?} {answers:?}");
                assert_eq!(world.inbox("host-a", "home").len(), 1);
                assert_eq!(world.outbox_state("host-b", &id), "accepted");
            })
        })
        .collect();
    for run in runs {
        run.join().expect("cut");
    }
}

#[test]
fn two_senders_at_once_each_arrive_once() {
    let world = World::new(UPLINK);
    let _link = world.start_link();
    std::thread::scope(|scope| {
        for team in ["fleet", "crew"] {
            let world = &world;
            scope.spawn(move || {
                for n in 0..5 {
                    world.send("host-b", team, "home", &format!("{team} {n}"));
                }
            });
        }
    });
    wait_for("ten messages", 40, || world.ledger_count() == 10);
    let bodies = world.inbox("host-a", "home").join("\n");
    assert_eq!(world.inbox("host-a", "home").len(), 10);
    for n in 0..5 {
        assert!(bodies.contains(&format!("fleet {n}")) && bodies.contains(&format!("crew {n}")));
    }
}

#[test]
fn the_gate_opens_for_this_machines_own_mail_to_its_coordinator_only() {
    let world = World::new(UPLINK);
    let state = world.state("host-a");
    let senders = ["fleet".to_string()];
    let policy = policy(30);
    let gate = Gate {
        state: &state,
        this_host: "host-a",
        peer: "host-b",
        senders: &senders,
        policy: &policy,
    };
    let now = agent_teams::timeutil::now_unix_ms();
    let envelope = |body: &str, not_after: i64| {
        let id = agent_teams::envelope::message_id("fleet", "host-b", "home@host-a", body);
        build_envelope(
            &id,
            body,
            "fleet",
            "host-b",
            now,
            "harness-ancestry",
            "home",
            "host-a",
            "info",
            None,
            &[],
            false,
            now,
            not_after,
            None,
            body,
        )
    };
    let good = envelope("fine", now + 3_600_000);
    let changed = |path: &[&str], value: Value| {
        let mut changed = good.clone();
        let mut at = &mut changed;
        for key in path {
            at = &mut at[*key];
        }
        *at = value;
        changed
    };
    for verb in ["probe", "fence", "uplink", "accept\n", ""] {
        assert_eq!(
            gate.answer(verb, &json!({}))["outcome"],
            "refused",
            "{verb}"
        );
    }
    for (why, bad) in [
        ("another team", changed(&["to", "team"], json!("other"))),
        ("another host", changed(&["to", "host"], json!("host-c"))),
        (
            "a forged origin",
            changed(&["from", "host"], json!("host-c")),
        ),
        (
            "home as origin",
            changed(&["from", "host"], json!("host-a")),
        ),
        (
            "a team not on it",
            changed(&["from", "team"], json!("home")),
        ),
        (
            "a named agent",
            changed(&["to", "agent"], json!("cl-other")),
        ),
        (
            "a relayed one",
            changed(&["relay_trace"], json!([{"host": "host-c"}])),
        ),
        (
            "a malformed trace",
            changed(&["relay_trace"], json!("host-c")),
        ),
        ("a bad ID", changed(&["id"], json!("../../x"))),
        (
            "a long topic",
            changed(&["topic"], json!("x".repeat(5_000))),
        ),
        ("no expiry", changed(&["not_after"], json!(null))),
        ("a long body", envelope(&"x".repeat(1_001), now + 3_600_000)),
        ("a very old one", envelope("old", now - 31 * 86_400_000)),
        ("no envelope", json!([])),
    ] {
        let answer = gate.answer("accept", &bad);
        assert_eq!(answer["outcome"], "refused", "{why}: {answer}");
        assert!(!answer
            .to_string()
            .contains(world.root.to_str().expect("root")));
    }
    assert_eq!(world.ledger_count(), 0, "a refusal writes nothing at home");

    let answer = gate.answer("accept", &good);
    assert_eq!(answer["outcome"], "accepted", "{answer}");
    assert_eq!(gate.answer("accept", &good)["state"], "accepted");
    assert_eq!(world.ledger_count(), 1);
    assert_eq!(world.inbox("host-a", "home").len(), 1);

    // Another machine learns nothing about it and cannot take its ID.
    let receipt = json!({"team": "home", "id": good["id"]});
    assert_eq!(gate.answer("receipt", &receipt)["known"], true);
    let other = Gate {
        peer: "host-c",
        ..gate
    };
    assert_eq!(other.answer("receipt", &receipt)["known"], false);
    let mut stolen = good.clone();
    stolen["from"]["host"] = json!("host-c");
    assert_eq!(other.answer("accept", &stolen)["outcome"], "refused");
}

#[test]
fn a_flood_is_paced_with_one_notice_and_nothing_is_lost() {
    let world = World::new(UPLINK);
    let ids: Vec<String> = (0..5)
        .map(|n| world.send("host-b", "fleet", "home", &format!("flood {n}")))
        .collect();
    world.session(&policy(2), None, None);
    assert_eq!(world.ledger_count(), 2);
    // A new session does not start a new allowance.
    world.session(&policy(2), None, None);
    assert_eq!(world.ledger_count(), 2);
    let deferred = ids
        .iter()
        .filter(|id| world.outbox_state("host-b", id) == "deferred")
        .count();
    assert_eq!(deferred, 3, "the rest waits at the sender");
    let notices = std::fs::read_dir(world.state("host-a").join("teams.d/home/notices"))
        .map(|files| files.flatten().count())
        .unwrap_or(0);
    assert_eq!(notices, 1, "one notice, not one per message");
    world.session(&policy(30), None, None);
    assert_eq!(world.ledger_count(), 5);
}

#[test]
fn a_body_home_would_refuse_is_never_queued() {
    let world = World::new(UPLINK);
    let long = world.root.join("long.txt");
    std::fs::write(&long, "x".repeat(16_385)).expect("long");
    let (code, out, err) = world.run(
        "host-b",
        &[
            "send",
            "home",
            "--from-team",
            "fleet",
            "--file",
            long.to_str().expect("path"),
        ],
    );
    assert_eq!(code, 2, "{out} {err}");
    assert!(err.contains("nothing was queued"), "{err}");
    let (_, out, _) = world.run("host-b", &["outbox", "--json"]);
    assert!(!out.contains("tm-"), "{out}");
}

#[test]
fn a_machine_gives_its_mail_only_to_a_host_it_names_as_home() {
    let world = World::new(UPLINK);
    world.send("host-b", "fleet", "home", "secret");
    let mut child = world
        .command("host-b", &["serve", "--stdio", "--peer", "host-c"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("serve");
    child
        .stdin
        .as_mut()
        .expect("stdin")
        .write_all(b"uplink\n2\n{}")
        .expect("frame");
    let output = child.wait_with_output().expect("serve ends");
    let out = String::from_utf8_lossy(&output.stdout);
    assert!(out.contains("no uplink route to host"), "{out}");
    assert!(!out.contains("secret"), "{out}");
}
