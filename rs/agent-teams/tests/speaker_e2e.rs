//! Team speakers end to end (#3135 org-move-team-speaker): the real
//! binary, real queues, and a fake agentctl that answers
//! `coordinator show` and `org speaker list` from fixture files.
//!
//! The other e2e suites pin the test process itself as every
//! coordinator, which cannot tell a lieutenant apart from their
//! coordinator. Here each lieutenant is a long-lived helper process
//! that runs the binary, so it has a real identity of its own — and
//! because the helper is a child of the test process, the lieutenant
//! is genuinely nested under the coordinator's process. Nothing here
//! touches a live registry, a live teams state, or real mail.

use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

static COUNTER: AtomicU64 = AtomicU64::new(0);
const GRANT: &str = "0123456789abcdef0123456789abcdef";
const GRANT2: &str = "fedcba9876543210fedcba9876543210";
const KINDS: &str = r#"["info", "request", "hold", "resume", "reply"]"#;

struct World {
    root: PathBuf,
    config: PathBuf,
    state: PathBuf,
    index: PathBuf,
    agentctl: PathBuf,
}

impl World {
    fn new() -> World {
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let root =
            std::env::temp_dir().join(format!("agent-teams-speaker-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let config = root.join("config/agent-teams");
        let state = root.join("state");
        let index = root.join("index");
        std::fs::create_dir_all(config.join("routes.d")).expect("config");
        std::fs::create_dir_all(&state).expect("state");
        std::fs::create_dir_all(&index).expect("index");
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o700));
        let entry = r#"{"primary": "host-a", "entries": [{"host": "host-a", "contacts": [{"kind": "host"}]}]}"#;
        std::fs::write(
            config.join("teams.json"),
            format!(
                r#"{{"schema": "agent-teams-teams/v1",
                    "hosts": {{"host-a": {{"routes": ["local"]}}}},
                    "teams": {{"alpha": {entry}, "beta": {entry}, "gamma": {entry}}}}}"#
            ),
        )
        .expect("teams.json");
        // The fake agentctl: the designated name from the registry's
        // own file, and the resolved speakers a test wrote there.
        let agentctl = root.join("agentctl");
        std::fs::write(
            &agentctl,
            "#!/bin/sh\n\
             reg=$2\n\
             case \"$3 $4 $5\" in\n\
             'coordinator show ') name=$(sed -n 's/.*\"name\":\"\\([^\"]*\\)\".*/\\1/p' \"$reg/coordinator.json\"); printf '{\"designated\":true,\"name\":\"%s\"}\\n' \"$name\" ;;\n\
             'org speaker list') cat \"$reg/speakers.json\" ;;\n\
             *) exit 1 ;;\n\
             esac\n",
        )
        .expect("fake agentctl");
        std::fs::set_permissions(&agentctl, std::fs::Permissions::from_mode(0o755))
            .expect("fake mode");
        World {
            config: root.join("config"),
            root,
            state,
            index,
            agentctl,
        }
    }

    fn registry(&self, team: &str) -> PathBuf {
        self.root.join(format!("reg-{team}"))
    }

    fn command(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_agent-teams"));
        command
            .env("XDG_CONFIG_HOME", &self.config)
            .env("AGENT_TEAMS_STATE_DIR", &self.state)
            .env("AGENT_TEAMS_HOST", "host-a")
            .env("AGENTCTL_COORDINATOR_INDEX_DIR", &self.index)
            .env("AGENT_TEAMS_AGENTCTL", &self.agentctl)
            .env_remove("AGENTCLOUD_SESSION_ID");
        command
    }

    fn run(&self, args: &[&str]) -> (i32, String, String) {
        let output = self.command().args(args).output().expect("run agent-teams");
        (
            output.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&output.stdout).into_owned(),
            String::from_utf8_lossy(&output.stderr).into_owned(),
        )
    }

    /// Hand one envelope to `accept` exactly as a route would, which
    /// is how an older build's reply (no agent fields at all) and a
    /// tampered signature are tested.
    fn accept(&self, envelope: &serde_json::Value) -> serde_json::Value {
        let mut child = self
            .command()
            .args(["accept", "--protocol", "1", "--envelope", "-"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("accept");
        child
            .stdin
            .take()
            .expect("stdin")
            .write_all(envelope.to_string().as_bytes())
            .expect("envelope");
        let output = child.wait_with_output().expect("wait");
        let out = String::from_utf8_lossy(&output.stdout).into_owned();
        serde_json::from_str(&out).unwrap_or_else(|_| {
            panic!(
                "accept json: {out} {}",
                String::from_utf8_lossy(&output.stderr)
            )
        })
    }

    fn agent(&self, team: &str, name: &str, identity: &serde_json::Value, parent: Option<&str>) {
        let dir = self.registry(team).join("agents").join(name);
        std::fs::create_dir_all(&dir).expect("agent dir");
        std::fs::write(
            dir.join("agent.json"),
            serde_json::json!({
                "name": name, "harness_identity": identity,
                "managed_by": parent.map(|agent| serde_json::json!({"agent": agent})),
            })
            .to_string(),
        )
        .expect("record");
    }

    /// Declare one team delivering through its registry's queues,
    /// with no auto-drain: the queue item itself is the evidence.
    fn declare(&self, team: &str, coordinator: &str, accepts: &[&str]) {
        let registry = self.registry(team);
        std::fs::create_dir_all(registry.join("agents")).expect("registry");
        std::fs::write(
            registry.join("coordinator.json"),
            serde_json::json!({"name": coordinator}).to_string(),
        )
        .expect("designation");
        self.speakers(team, coordinator, &[]);
        let dir = self.state.join("teams.d").join(team);
        std::fs::create_dir_all(&dir).expect("team dir");
        let rules: Vec<serde_json::Value> = accepts
            .iter()
            .map(|sender| {
                serde_json::json!({"sender": sender,
                    "kinds": serde_json::from_str::<serde_json::Value>(KINDS).unwrap()})
            })
            .collect();
        std::fs::write(
            dir.join("declaration.json"),
            serde_json::json!({
                "schema": "agent-teams-declaration/v1", "team": team,
                "deliverer": {"kind": "agentctl-queue",
                              "registry": registry.to_string_lossy(), "auto_drain": false},
                "coordinator": {"designation": "registry"},
                "accepts_from": rules, "may_send_to": [],
                "limits": {"max_bytes": 8192, "per_sender_per_hour": 0, "max_ttl_seconds": 604800},
                "default_ttl_seconds": 7200, "accepts_relay_from": [], "relay_channels": [],
            })
            .to_string(),
        )
        .expect("declaration");
    }

    fn speakers(&self, team: &str, coordinator: &str, rows: &[serde_json::Value]) {
        std::fs::write(
            self.registry(team).join("speakers.json"),
            serde_json::json!({
                "schema": "agentctl-team-speakers/v1",
                "registry": self.registry(team).to_string_lossy(),
                "coordinator": {"name": coordinator}, "speakers": rows,
            })
            .to_string(),
        )
        .expect("speakers");
    }

    fn grant(&self, team: &str, coordinator: &str, names: &[&str]) {
        let rows: Vec<serde_json::Value> = names
            .iter()
            .enumerate()
            .map(|(n, name)| {
                serde_json::json!({"name": name,
                    "grant_id": if n == 0 { GRANT } else { GRANT2 },
                    "granted_by": coordinator, "granted_at": 1_700_000_000,
                    "current": true, "reason": null})
            })
            .collect();
        self.speakers(team, coordinator, &rows);
    }

    fn queue_dir(&self, team: &str, agent: &str) -> PathBuf {
        self.registry(team).join("agents").join(agent).join("queue")
    }

    fn queued(&self, team: &str, agent: &str, id: &str) -> Option<serde_json::Value> {
        let path = self
            .queue_dir(team, agent)
            .join("inbox.v2")
            .join(format!("{id}.json"));
        serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
    }

    fn text(&self, team: &str, agent: &str, id: &str) -> String {
        self.queued(team, agent, id)
            .unwrap_or_else(|| panic!("{id} should be in {team} {agent}'s queue"))["text"]
            .as_str()
            .unwrap_or_default()
            .to_string()
    }

    fn outbox(&self, id: &str) -> serde_json::Value {
        serde_json::from_str(
            &std::fs::read_to_string(self.state.join("outbox").join(format!("{id}.json")))
                .expect("outbox"),
        )
        .expect("outbox json")
    }

    fn ledger(&self, team: &str, id: &str) -> serde_json::Value {
        serde_json::from_str(
            &std::fs::read_to_string(
                self.state
                    .join("teams.d")
                    .join(team)
                    .join("ledger")
                    .join(format!("{id}.json")),
            )
            .expect("ledger"),
        )
        .expect("ledger json")
    }
}

impl Drop for World {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// One registered agent who is not the test process: a shell that
/// stays alive and runs the binary on request, so the binary's
/// ancestry really contains this agent below the coordinator.
struct Helper {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<std::process::ChildStdout>,
    root: PathBuf,
    runs: u64,
}

fn quoted(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

impl Helper {
    fn new(world: &World) -> Helper {
        let mut child = Command::new("/bin/sh")
            .env("XDG_CONFIG_HOME", &world.config)
            .env("AGENT_TEAMS_STATE_DIR", &world.state)
            .env("AGENT_TEAMS_HOST", "host-a")
            .env("AGENTCTL_COORDINATOR_INDEX_DIR", &world.index)
            .env("AGENT_TEAMS_AGENTCTL", &world.agentctl)
            .env_remove("AGENTCLOUD_SESSION_ID")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("helper shell");
        let stdin = child.stdin.take().expect("helper stdin");
        let stdout = BufReader::new(child.stdout.take().expect("helper stdout"));
        Helper {
            child,
            stdin,
            stdout,
            root: world.root.clone(),
            runs: 0,
        }
    }

    fn pid(&self) -> u32 {
        self.child.id()
    }

    fn identity(&self) -> serde_json::Value {
        identity_of(u64::from(self.pid()))
    }

    fn run(&mut self, args: &[&str]) -> (i32, String, String) {
        self.run_env(args, &[])
    }

    fn run_env(&mut self, args: &[&str], envs: &[(&str, &str)]) -> (i32, String, String) {
        self.runs += 1;
        let stem = self
            .root
            .join(format!("helper-{}-{}", self.pid(), self.runs));
        let out_path = stem.with_extension("out");
        let err_path = stem.with_extension("err");
        let mut line = String::new();
        for (name, value) in envs {
            line.push_str(&format!("{name}={} ", quoted(value)));
        }
        line.push_str(&quoted(env!("CARGO_BIN_EXE_agent-teams")));
        for arg in args {
            line.push(' ');
            line.push_str(&quoted(arg));
        }
        line.push_str(&format!(
            " >{} 2>{}; printf 'DONE %s\\n' \"$?\"\n",
            quoted(&out_path.to_string_lossy()),
            quoted(&err_path.to_string_lossy())
        ));
        self.stdin
            .write_all(line.as_bytes())
            .expect("helper command");
        self.stdin.flush().expect("helper flush");
        let mut done = String::new();
        self.stdout.read_line(&mut done).expect("helper answer");
        let code: i32 = done
            .trim()
            .strip_prefix("DONE ")
            .unwrap_or_else(|| panic!("helper answered {done:?}"))
            .parse()
            .expect("exit code");
        (
            code,
            std::fs::read_to_string(&out_path).unwrap_or_default(),
            std::fs::read_to_string(&err_path).unwrap_or_default(),
        )
    }
}

impl Drop for Helper {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn identity_of(pid: u64) -> serde_json::Value {
    serde_json::to_value(
        agent_queue::identity::observe(pid)
            .expect("observe process")
            .identity,
    )
    .expect("identity json")
}

fn me() -> serde_json::Value {
    identity_of(u64::from(std::process::id()))
}

fn dead() -> serde_json::Value {
    let mut identity = me();
    identity["starttime_ticks"] =
        serde_json::json!(identity["starttime_ticks"].as_u64().unwrap() + 999_999);
    identity
}

/// Alpha with a granted lieutenant `lt`, an ungranted one `lt2` and
/// a worker, plus beta and gamma coordinators. The coordinators are
/// the test process; `--from-team` says which one is sending.
fn setup() -> (World, Helper, Helper, Helper) {
    let world = World::new();
    let lt = Helper::new(&world);
    let lt2 = Helper::new(&world);
    let worker = Helper::new(&world);
    setup_teams(&world, &lt, &lt2, &worker, &["alpha"]);
    (world, lt, lt2, worker)
}

fn setup_teams(world: &World, lt: &Helper, lt2: &Helper, worker: &Helper, beta_accepts: &[&str]) {
    world.declare("alpha", "coord", &["beta", "gamma"]);
    world.agent("alpha", "coord", &me(), None);
    world.agent("alpha", "lt", &lt.identity(), Some("coord"));
    world.agent("alpha", "lt2", &lt2.identity(), Some("coord"));
    world.agent("alpha", "w1", &worker.identity(), Some("lt"));
    world.agent("alpha", "w2", &dead(), Some("lt2"));
    world.grant("alpha", "coord", &["lt"]);
    world.declare("beta", "bcoord", beta_accepts);
    world.agent("beta", "bcoord", &me(), None);
    world.declare("gamma", "gcoord", &["alpha"]);
    world.agent("gamma", "gcoord", &me(), None);
}

/// The ID of one accepted `--json` send.
fn sent(result: &(i32, String, String)) -> String {
    let (code, out, err) = result;
    assert_eq!(*code, 75, "send should be accepted: {out} {err}");
    let value: serde_json::Value = serde_json::from_str(out).expect("send json");
    assert_eq!(value["state"], "accepted", "{out}");
    value["id"].as_str().expect("id").to_string()
}

/// An envelope as another build would have written it.
fn crafted(
    id: &str,
    from_team: &str,
    to_team: &str,
    kind: &str,
    in_reply_to: Option<&str>,
    body: &str,
) -> serde_json::Value {
    let now = agent_teams::timeutil::now_unix_ms();
    agent_teams::envelope::build_envelope(
        id,
        &format!("crafted-{id}"),
        from_team,
        "host-a",
        1,
        "harness-ancestry",
        to_team,
        "host-a",
        kind,
        None,
        &[],
        false,
        now,
        now + 7_200_000,
        in_reply_to,
        body,
    )
}

#[test]
fn a_granted_lieutenant_sends_and_is_answered_in_their_own_queue() {
    let (world, mut lt, _lt2, _worker) = setup();
    // Nested under the coordinator's process, and still themselves.
    let question = sent(&lt.run(&[
        "send",
        "beta",
        "--from-team",
        "alpha",
        "--text",
        "Can sim land?",
        "--key",
        "q1",
        "--json",
    ]));
    let outbox = world.outbox(&question);
    let envelope = &outbox["envelope"];
    assert_eq!(envelope["from"]["team"], "alpha");
    assert_eq!(envelope["from"]["agent"], "lt");
    assert_eq!(envelope["from"]["role"], "team-speaker");
    assert_eq!(envelope["from"]["proof"], "team-speaker");
    assert_eq!(envelope["reply_to"]["agent"], "lt");
    assert!(envelope["to"].get("agent").is_none());
    assert!(question.starts_with("tm-alpha-"), "{question}");
    // The local record reply routing trusts.
    assert_eq!(outbox["proof"]["agent"], "lt");
    assert_eq!(outbox["proof"]["grant_id"], GRANT);

    let text = world.text("beta", "bcoord", &question);
    let lines: Vec<&str> = text.lines().collect();
    assert!(
        lines[0].starts_with("[from alpha@host-a via agent-teams · to: beta@host-a · id: "),
        "{}",
        lines[0]
    );
    assert!(lines[1].contains("team speaker lt;"), "{}", lines[1]);
    assert_eq!(world.ledger("beta", &question)["target"]["agent"], "bcoord");

    // The reply needs no flag: it is addressed to the speaker, and
    // the link it always carried is still there.
    let answer = sent(&world.run(&[
        "reply",
        &question,
        "--from-team",
        "beta",
        "--text",
        "Yes.",
        "--json",
    ]));
    let envelope = world.outbox(&answer)["envelope"].clone();
    assert_eq!(envelope["to"]["agent"], "lt");
    assert_eq!(envelope["reply_to"]["in_reply_to"], question);
    assert!(
        envelope["from"].get("agent").is_none(),
        "a coordinator names nobody"
    );
    assert!(world.text("alpha", "lt", &answer).contains("Yes."));
    assert!(world.queued("alpha", "coord", &answer).is_none());
    assert_eq!(world.ledger("alpha", &answer)["target"]["agent"], "lt");

    // Fresh mail to one agent, and the lieutenant answering it.
    let fresh = sent(&world.run(&[
        "send",
        "alpha",
        "--from-team",
        "beta",
        "--to-agent",
        "lt",
        "--text",
        "Fresh for you.",
        "--key",
        "fresh1",
        "--json",
    ]));
    assert!(world.text("alpha", "lt", &fresh).contains("Fresh for you."));
    assert!(world.queued("alpha", "coord", &fresh).is_none());
    let back = sent(&lt.run(&[
        "reply",
        &fresh,
        "--from-team",
        "alpha",
        "--text",
        "Got it.",
        "--queue-anyway",
        "--json",
    ]));
    assert!(world
        .text("beta", "bcoord", &back)
        .contains("team speaker lt;"));

    // Retract tombstones the queue that holds the message.
    let (code, out, err) = world.run(&["retract", &fresh]);
    assert!(out.contains("retracted"), "{code} {out} {err}");
    assert!(world.queued("alpha", "lt", &fresh).is_none());
    assert!(world
        .queue_dir("alpha", "lt")
        .join("cancelled")
        .join(format!("{fresh}.json"))
        .exists());
    assert!(!world.queue_dir("alpha", "coord").exists());
}

#[test]
fn ungranted_lieutenants_workers_and_old_agentctl_are_refused() {
    let (world, mut lt, mut lt2, mut worker) = setup();
    let send = |helper: &mut Helper| {
        helper.run(&[
            "send",
            "beta",
            "--from-team",
            "alpha",
            "--text",
            "hello",
            "--json",
        ])
    };
    let (code, out, err) = send(&mut lt2);
    assert_ne!(code, 0, "{out} {err}");
    assert!(
        format!("{out}{err}").contains("sender-not-coordinator (you are lt2, a lieutenant"),
        "nested, and still not the coordinator: {out} {err}"
    );
    assert!(format!("{out}{err}").contains("agentctl org speaker grant lt2"));
    let (code, out, err) = send(&mut worker);
    assert_ne!(code, 0, "{out} {err}");
    assert!(format!("{out}{err}").contains("you are w1; only the designated coordinator"));
    assert!(!world.queue_dir("beta", "bcoord").join("inbox.v2").exists());

    // An agentctl too old to answer means no speakers, and says so
    // rather than blaming the granted lieutenant.
    let (code, out, err) = lt.run_env(
        &[
            "send",
            "beta",
            "--from-team",
            "alpha",
            "--text",
            "hello",
            "--json",
        ],
        &[("AGENT_TEAMS_AGENTCTL", "/bin/false")],
    );
    assert_ne!(code, 0, "{out} {err}");
    assert!(
        format!("{out}{err}").contains("does not answer `org speaker list`")
            && format!("{out}{err}").contains("probably too old"),
        "{out} {err}"
    );
}

#[test]
fn identical_messages_from_coordinator_and_lieutenant_stay_two_messages() {
    let (world, mut lt, _lt2, _worker) = setup();
    let args = [
        "send",
        "beta",
        "--from-team",
        "alpha",
        "--text",
        "Hold landing.",
        "--json",
    ];
    let coordinators = sent(&world.run(&args));
    let lieutenants = sent(&lt.run(&args));
    assert_ne!(coordinators, lieutenants);
    assert!(world.queued("beta", "bcoord", &coordinators).is_some());
    assert!(world.queued("beta", "bcoord", &lieutenants).is_some());
    // Each of them repeating themselves is still a retry.
    for (result, id) in [
        (world.run(&args), &coordinators),
        (lt.run(&args), &lieutenants),
    ] {
        let (_code, out, err) = result;
        assert!(out.contains(id) && out.contains("retry"), "{out} {err}");
    }
    // The addressed agent is part of the identity too.
    let to_coordinator = sent(&world.run(&[
        "send",
        "alpha",
        "--from-team",
        "beta",
        "--text",
        "Same words.",
        "--key",
        "same",
        "--json",
    ]));
    let to_speaker = sent(&world.run(&[
        "send",
        "alpha",
        "--from-team",
        "beta",
        "--to-agent",
        "lt",
        "--text",
        "Same words.",
        "--key",
        "same",
        "--json",
    ]));
    assert_ne!(to_coordinator, to_speaker);
    assert!(world.queued("alpha", "coord", &to_coordinator).is_some());
    assert!(world.queued("alpha", "lt", &to_speaker).is_some());
    // And another local team's key was never this team's retry.
    let gammas = sent(&world.run(&[
        "send",
        "alpha",
        "--from-team",
        "gamma",
        "--text",
        "Same words.",
        "--key",
        "same",
        "--queue-anyway",
        "--json",
    ]));
    assert!(gammas.starts_with("tm-gamma-"), "{gammas}");
}

#[test]
fn a_reply_with_no_agent_fields_reaches_the_speaker_and_wrong_teams_do_not() {
    let (world, mut lt, _lt2, _worker) = setup();
    let question = sent(&lt.run(&[
        "send",
        "beta",
        "--from-team",
        "alpha",
        "--text",
        "Question?",
        "--key",
        "q-old",
        "--json",
    ]));
    // An older build's reply: in_reply_to, and no agent field anywhere.
    let old = crafted(
        "tm-beta-aaaaaaaaaaaaaaaa",
        "beta",
        "alpha",
        "reply",
        Some(&question),
        "Answer from an old build.",
    );
    assert!(!agent_teams::envelope::has_agent_fields(&old));
    let answer = world.accept(&old);
    assert_eq!(answer["outcome"], "accepted", "{answer}");
    assert!(world
        .text("alpha", "lt", "tm-beta-aaaaaaaaaaaaaaaa")
        .contains("Answer from an old build."));
    assert!(world
        .queued("alpha", "coord", "tm-beta-aaaaaaaaaaaaaaaa")
        .is_none());

    // Gamma knows the ID, but the original was not sent to gamma.
    let forged = crafted(
        "tm-gamma-bbbbbbbbbbbbbbbb",
        "gamma",
        "alpha",
        "reply",
        Some(&question),
        "I know that ID too.",
    );
    let answer = world.accept(&forged);
    assert_eq!(answer["outcome"], "accepted", "{answer}");
    assert!(world
        .queued("alpha", "coord", "tm-gamma-bbbbbbbbbbbbbbbb")
        .is_some());
    assert!(world
        .queued("alpha", "lt", "tm-gamma-bbbbbbbbbbbbbbbb")
        .is_none());

    // So does an ID this host has never sent.
    let unknown = crafted(
        "tm-beta-cccccccccccccccc",
        "beta",
        "alpha",
        "reply",
        Some("tm-alpha-dddddddddddddddd"),
        "Answer to nothing.",
    );
    assert_eq!(world.accept(&unknown)["outcome"], "accepted");
    assert!(world
        .queued("alpha", "coord", "tm-beta-cccccccccccccccc")
        .is_some());
}

#[test]
fn revocation_reroutes_new_mail_and_a_claim_keeps_its_recorded_queue() {
    let (world, mut lt, _lt2, _worker) = setup();
    let question = sent(&lt.run(&[
        "send",
        "beta",
        "--from-team",
        "alpha",
        "--text",
        "Question?",
        "--key",
        "q-revoke",
        "--json",
    ]));
    let claimed = sent(&world.run(&[
        "send",
        "alpha",
        "--from-team",
        "beta",
        "--to-agent",
        "lt",
        "--text",
        "Claimed, then the receiver died.",
        "--key",
        "claimed1",
        "--json",
    ]));
    // The crash the ledger recovers from: a claim whose claimer is
    // gone and whose queue item never landed.
    let mut entry = world.ledger("alpha", &claimed);
    entry["state"] = serde_json::json!("claimed");
    entry["claimer_pid"] = serde_json::json!(999_999_999_u64);
    entry.as_object_mut().unwrap().remove("detail");
    std::fs::write(
        world
            .state
            .join("teams.d/alpha/ledger")
            .join(format!("{claimed}.json")),
        entry.to_string(),
    )
    .expect("claimed entry");
    std::fs::remove_file(
        world
            .queue_dir("alpha", "lt")
            .join("inbox.v2")
            .join(format!("{claimed}.json")),
    )
    .expect("queue item never landed");

    // Revoked: agentctl no longer lists the grant at all.
    world.speakers("alpha", "coord", &[]);
    let envelope = world.outbox(&claimed)["envelope"].clone();
    let answer = world.accept(&envelope);
    assert_eq!(answer["state"], "accepted", "{answer}");
    assert!(
        world.queued("alpha", "lt", &claimed).is_some(),
        "a claimed entry recovers into the queue it recorded"
    );
    assert!(world.queued("alpha", "coord", &claimed).is_none());

    // New arrivals stop reaching the lieutenant, fresh mail and
    // replies alike, and each one says why where the coordinator
    // reads it.
    let fresh = sent(&world.run(&[
        "send",
        "alpha",
        "--from-team",
        "beta",
        "--to-agent",
        "lt",
        "--text",
        "After the revocation.",
        "--key",
        "after1",
        "--queue-anyway",
        "--json",
    ]));
    let text = world.text("alpha", "coord", &fresh);
    assert!(text.contains("After the revocation."), "{text}");
    assert!(
        text.contains(
            "[relay warning: addressed to lt: lt is not a current team speaker of this team; \
             delivered to the coordinator]"
        ),
        "{text}"
    );
    assert!(world.queued("alpha", "lt", &fresh).is_none());
    // The warning rides the claim, so a crashed hand-over recovered
    // later still says who the mail was meant for.
    let mut entry = world.ledger("alpha", &fresh);
    entry["state"] = serde_json::json!("claimed");
    entry["claimer_pid"] = serde_json::json!(999_999_999_u64);
    std::fs::write(
        world
            .state
            .join("teams.d/alpha/ledger")
            .join(format!("{fresh}.json")),
        entry.to_string(),
    )
    .expect("claimed again");
    std::fs::remove_file(
        world
            .queue_dir("alpha", "coord")
            .join("inbox.v2")
            .join(format!("{fresh}.json")),
    )
    .expect("item never landed");
    let envelope = world.outbox(&fresh)["envelope"].clone();
    assert_eq!(world.accept(&envelope)["state"], "accepted");
    assert!(world
        .text("alpha", "coord", &fresh)
        .contains("addressed to lt: lt is not a current team speaker"));

    let reply = sent(&world.run(&[
        "reply",
        &question,
        "--from-team",
        "beta",
        "--text",
        "Late answer.",
        "--queue-anyway",
        "--json",
    ]));
    let text = world.text("alpha", "coord", &reply);
    assert!(text.contains("delivered to the coordinator"), "{text}");
    assert!(world.queued("alpha", "lt", &reply).is_none());

    // An unknown speaker, and the lieutenant's own next send.
    let unknown = sent(&world.run(&[
        "send",
        "alpha",
        "--from-team",
        "beta",
        "--to-agent",
        "nobody",
        "--text",
        "Who?",
        "--key",
        "who1",
        "--queue-anyway",
        "--json",
    ]));
    assert!(world
        .text("alpha", "coord", &unknown)
        .contains("nobody is not a current team speaker"));
    let (code, out, err) = lt.run(&[
        "send",
        "beta",
        "--from-team",
        "alpha",
        "--text",
        "again",
        "--key",
        "again1",
        "--json",
    ]);
    assert_ne!(code, 0, "revocation stops new sends: {out} {err}");

    // A team without speaker queues answers the same way, in its
    // coordinator's inbox with the reason.
    let dir = world.state.join("teams.d/delta");
    std::fs::create_dir_all(&dir).expect("delta");
    std::fs::write(
        dir.join("declaration.json"),
        serde_json::json!({
            "schema": "agent-teams-declaration/v1", "team": "delta",
            "deliverer": {"kind": "hook-inbox"},
            "coordinator": {"designation": "registry"},
            "accepts_from": [{"sender": "beta",
                "kinds": serde_json::from_str::<serde_json::Value>(KINDS).unwrap()}],
            "limits": {"max_bytes": 8192, "per_sender_per_hour": 0, "max_ttl_seconds": 604800},
        })
        .to_string(),
    )
    .expect("delta declaration");
    let mut envelope = crafted(
        "tm-beta-eeeeeeeeeeeeeeee",
        "beta",
        "delta",
        "info",
        None,
        "For lt.",
    );
    agent_teams::envelope::stamp_agent_fields(&mut envelope, None, Some("lt"));
    assert_eq!(world.accept(&envelope)["outcome"], "accepted");
    let item: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(dir.join("hook-inbox/tm-beta-eeeeeeeeeeeeeeee.json"))
            .expect("hook item"),
    )
    .expect("json");
    assert!(
        item["text"]
            .as_str()
            .unwrap_or_default()
            .contains("no speaker queues"),
        "{item}"
    );
}

#[test]
fn signed_agent_fields_without_a_valid_sig4_steer_nothing() {
    let (world, mut lt, _lt2, _worker) = setup();
    world.grant("alpha", "coord", &["lt", "lt2"]);
    let question = sent(&lt.run(&[
        "send",
        "beta",
        "--from-team",
        "alpha",
        "--text",
        "Question?",
        "--key",
        "q-sig4",
        "--json",
    ]));
    let _ = agent_teams::relay::ensure_signing_key(&world.state, "beta", "host-a").expect("key");
    let signed = |world: &World, mut envelope: serde_json::Value| {
        agent_teams::relay::sign_envelope(&world.state, &mut envelope).expect("sign");
        envelope
    };

    // A valid sig4 routes exactly as the fields say.
    let mut good = crafted(
        "tm-beta-1111111111111111",
        "beta",
        "alpha",
        "info",
        None,
        "Signed for lt.",
    );
    agent_teams::envelope::stamp_agent_fields(&mut good, None, Some("lt"));
    let good = signed(&world, good);
    assert!(good["relay"]["sig4"].is_string());
    assert_eq!(world.accept(&good)["outcome"], "accepted");
    assert!(world
        .queued("alpha", "lt", "tm-beta-1111111111111111")
        .is_some());

    // Tampered after signing: the envelope no longer verifies, so
    // neither its fields nor its reply link can steer it.
    let mut tampered = crafted(
        "tm-beta-2222222222222222",
        "beta",
        "alpha",
        "reply",
        Some(&question),
        "Tampered.",
    );
    agent_teams::envelope::stamp_agent_fields(&mut tampered, None, Some("lt"));
    let mut tampered = signed(&world, tampered);
    tampered["to"]["agent"] = serde_json::json!("lt2");
    assert!(!agent_teams::relay::verify_envelope(&tampered));
    assert_eq!(world.accept(&tampered)["outcome"], "accepted");
    let text = world.text("alpha", "coord", "tm-beta-2222222222222222");
    assert!(text.contains("lack a valid relay.sig4"), "{text}");
    assert!(world
        .queued("alpha", "lt", "tm-beta-2222222222222222")
        .is_none());
    assert!(world
        .queued("alpha", "lt2", "tm-beta-2222222222222222")
        .is_none());

    // Stripped sig4: the fields are ignored, while the signed
    // in_reply_to still carries the reply to the lieutenant.
    let mut stripped = crafted(
        "tm-beta-3333333333333333",
        "beta",
        "alpha",
        "reply",
        Some(&question),
        "Stripped.",
    );
    agent_teams::envelope::stamp_agent_fields(&mut stripped, Some("blt"), Some("lt2"));
    stripped["from"]["proof"] = serde_json::json!("team-speaker");
    let mut stripped = signed(&world, stripped);
    stripped["relay"].as_object_mut().unwrap().remove("sig4");
    assert!(agent_teams::relay::verify_envelope(&stripped));
    assert_eq!(world.accept(&stripped)["outcome"], "accepted");
    let text = world.text("alpha", "lt", "tm-beta-3333333333333333");
    assert!(text.contains("lack a valid relay.sig4"), "{text}");
    assert!(
        !text.contains("team speaker blt"),
        "no unproved name: {text}"
    );
    assert!(world
        .queued("alpha", "lt2", "tm-beta-3333333333333333")
        .is_none());
}

#[test]
fn the_same_host_default_verifies_a_speaker_in_the_sending_registry() {
    let world = World::new();
    let mut lt = Helper::new(&world);
    let lt2 = Helper::new(&world);
    let worker = Helper::new(&world);
    // Beta has no explicit rule for alpha at all.
    setup_teams(&world, &lt, &lt2, &worker, &[]);
    std::fs::write(
        world.index.join("alpha.json"),
        serde_json::json!({
            "schema": "agentctl-coordinator-index/v1",
            "registry": world.registry("alpha").to_string_lossy(),
            "name": "coord", "token": "alpha-generation",
            "harness_cwd": world.root.to_string_lossy(),
            "harness_identity": me(), "repo_origins": [], "team": "alpha", "updated_at": 0,
        })
        .to_string(),
    )
    .expect("index entry");

    let id = sent(&lt.run(&[
        "send",
        "beta",
        "--from-team",
        "alpha",
        "--text",
        "No rule, same host.",
        "--key",
        "same-host1",
        "--json",
    ]));
    assert!(world.queued("beta", "bcoord", &id).is_some());

    // The proof string alone is not enough: an ungranted lieutenant
    // naming themselves a speaker is refused, durably, because the
    // receiver asks alpha's own registry.
    let mut forged = crafted(
        "tm-alpha-4444444444444444",
        "alpha",
        "beta",
        "info",
        None,
        "Trust me.",
    );
    forged["from"]["proof"] = serde_json::json!("team-speaker");
    agent_teams::envelope::stamp_agent_fields(&mut forged, Some("lt2"), None);
    let answer = world.accept(&forged);
    assert_eq!(answer["outcome"], "refused", "{answer}");
    assert_eq!(
        world.ledger("beta", "tm-alpha-4444444444444444")["state"],
        "refused"
    );
    assert!(world
        .queued("beta", "bcoord", "tm-alpha-4444444444444444")
        .is_none());
    // A granted name with a stripped sig4 is not enough either.
    let _ = agent_teams::relay::ensure_signing_key(&world.state, "alpha", "host-a").expect("key");
    let mut stripped = crafted(
        "tm-alpha-5555555555555555",
        "alpha",
        "beta",
        "info",
        None,
        "Stripped.",
    );
    stripped["from"]["proof"] = serde_json::json!("team-speaker");
    agent_teams::envelope::stamp_agent_fields(&mut stripped, Some("lt"), None);
    agent_teams::relay::sign_envelope(&world.state, &mut stripped).expect("sign");
    stripped["relay"].as_object_mut().unwrap().remove("sig4");
    assert_eq!(world.accept(&stripped)["outcome"], "refused");
}

/// `members`: every running registered agent speaks as itself without a
/// grant, is answered in its own queue, and unnamed mail stays with the
/// coordinator. An agent that is not running is no address.
#[test]
fn in_a_members_team_every_running_agent_speaks_for_itself() {
    let (world, _lt, mut lt2, mut worker) = setup();
    let args = |key: &'static str| {
        [
            "send",
            "beta",
            "--from-team",
            "alpha",
            "--text",
            "Done.",
            "--key",
            key,
            "--json",
        ]
    };
    let (code, _, err) = worker.run(&args("before"));
    assert_eq!(code, 2, "{err}");
    let path = world.state.join("teams.d/alpha/declaration.json");
    let mut declaration: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).expect("read")).expect("json");
    declaration["members"] = serde_json::json!(true);
    std::fs::write(&path, declaration.to_string()).expect("write");
    // No grant is asked for: agentctl's list may even be unusable.
    std::fs::write(world.registry("alpha").join("speakers.json"), "broken").expect("speakers");

    let from_worker = sent(&worker.run(&args("m1")));
    let from_lt2 = sent(&lt2.run(&args("m1")));
    assert_ne!(from_worker, from_lt2, "two people, two messages");
    assert_eq!(
        world.outbox(&from_worker)["envelope"]["from"]["agent"],
        "w1"
    );
    assert!(world.text("beta", "bcoord", &from_worker).contains("w1"));

    let answer = sent(&world.run(&[
        "reply",
        &from_worker,
        "--from-team",
        "beta",
        "--text",
        "Thanks.",
        "--json",
    ]));
    assert!(world.text("alpha", "w1", &answer).contains("Thanks."));
    assert!(world.queued("alpha", "coord", &answer).is_none());

    let send = |to_agent: Option<&str>, key: &str| {
        let mut args = vec![
            "send",
            "alpha",
            "--from-team",
            "beta",
            "--text",
            "Task.",
            "--key",
            key,
            "--json",
            "--queue-anyway",
        ];
        args.extend(to_agent.iter().flat_map(|name| ["--to-agent", *name]));
        sent(&world.run(&args))
    };
    let named = send(Some("lt2"), "named");
    assert!(world.queued("alpha", "lt2", &named).is_some());
    let unnamed = send(None, "unnamed");
    assert!(world.queued("alpha", "coord", &unnamed).is_some());
    let gone = send(Some("w2"), "gone");
    assert!(world
        .text("alpha", "coord", &gone)
        .contains("that agent is not running"));
    let nobody = send(Some("../../x"), "nobody");
    assert!(world.queued("alpha", "coord", &nobody).is_some());
}

#[test]
fn init_sets_and_keeps_members_and_a_bad_value_is_refused() {
    let world = World::new();
    let registry = world.registry("alpha");
    let registry = registry.to_str().expect("path");
    let path = world.state.join("teams.d/alpha/declaration.json");
    let members = || {
        serde_json::from_str::<serde_json::Value>(&std::fs::read_to_string(&path).expect("read"))
            .expect("json")["members"]
            .clone()
    };
    let (code, _, err) = world.run(&["init", "alpha", "--registry", registry]);
    assert_eq!(code, 0, "{err}");
    assert!(members().is_null());
    let (code, _, err) = world.run(&["init", "alpha", "--registry", registry, "--members"]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(members(), true);
    world.run(&["init", "alpha", "--registry", registry]);
    assert_eq!(members(), true, "a re-init keeps it");
    let (code, _, err) = world.run(&[
        "init",
        "alpha",
        "--registry",
        registry,
        "--members",
        "--deliver",
        "hook-inbox",
    ]);
    assert_eq!(code, 2, "{err}");
    let raw = serde_json::json!({"team": "alpha", "members": "yes"});
    assert!(agent_teams::model::parse_declaration(raw).is_err());
}
