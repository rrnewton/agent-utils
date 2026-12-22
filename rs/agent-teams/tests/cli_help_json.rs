//! Slice 1 of the CLI cleanup (#3358 agent-teams-cli-slice1): help from
//! one command table, `--json` answered or refused by name everywhere,
//! and option values that belong to the command. Real binary, real
//! state directories, local route, as in cli_e2e.

use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

static COUNTER: AtomicU64 = AtomicU64::new(0);

struct World {
    root: PathBuf,
    config: PathBuf,
    state: PathBuf,
}

impl World {
    fn new() -> World {
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let root =
            std::env::temp_dir().join(format!("agent-teams-help-json-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let config = root.join("config/agent-teams");
        let state = root.join("state");
        std::fs::create_dir_all(config.join("routes.d")).expect("config");
        std::fs::create_dir_all(&state).expect("state");
        std::fs::create_dir_all(root.join("bin")).expect("bin");
        std::fs::create_dir_all(root.join("runtime")).expect("runtime");
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o700));
        std::fs::write(
            config.join("teams.json"),
            r#"{
  "schema": "agent-teams-teams/v1",
  "hosts": {"host-a": {"routes": ["local"]}},
  "teams": {
    "tools": {"primary": "host-a", "entries": [{"host": "host-a", "contacts": [{"kind": "host"}]}]},
    "sim": {"primary": "host-a", "entries": [{"host": "host-a", "contacts": [{"kind": "host"}]}]}
  }
}
"#,
        )
        .expect("teams.json");
        World {
            config: root.join("config"),
            root,
            state,
        }
    }

    fn run(&self, args: &[&str]) -> (i32, String, String) {
        let output = Command::new(env!("CARGO_BIN_EXE_agent-teams"))
            .args(args)
            .env("XDG_CONFIG_HOME", &self.config)
            .env("AGENT_TEAMS_STATE_DIR", &self.state)
            .env("AGENT_TEAMS_HOST", "host-a")
            .env("XDG_STATE_HOME", self.root.join("xdg-state"))
            .env("XDG_RUNTIME_DIR", self.root.join("runtime"))
            // A test may plant a fake ssh here; nothing else changes,
            // because the real PATH still follows it.
            .env(
                "PATH",
                format!(
                    "{}:{}",
                    self.root.join("bin").display(),
                    std::env::var("PATH").unwrap_or_default()
                ),
            )
            // No drain or designation read may reach a real agentctl.
            .env("AGENT_TEAMS_AGENTCTL", self.root.join("no-agentctl"))
            .output()
            .expect("run agent-teams");
        (
            output.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&output.stdout).into_owned(),
            String::from_utf8_lossy(&output.stderr).into_owned(),
        )
    }

    fn init_both(&self) {
        let pid = std::process::id().to_string();
        for (team, from) in [("tools", "sim"), ("sim", "tools")] {
            let (code, out, err) = self.run(&[
                "init",
                team,
                "--coordinator-self",
                "--coordinator-pid",
                &pid,
                "--deliver",
                "hook-inbox",
                "--accepts-from",
                from,
            ]);
            assert_eq!(code, 0, "init {team}: {out} {err}");
        }
    }

    fn send_json(&self, key: &str) -> (i32, String, String) {
        self.run(&[
            "send",
            "tools",
            "--from-team",
            "sim",
            "--text",
            "Hold landing.",
            "--key",
            key,
            "--json",
        ])
    }

    fn write_json(&self, path: &std::path::Path, value: &serde_json::Value) {
        std::fs::create_dir_all(path.parent().expect("parent")).expect("dir");
        std::fs::write(path, serde_json::to_string(value).expect("json")).expect("write");
    }

    fn read_json(&self, path: &std::path::Path) -> serde_json::Value {
        serde_json::from_str(&std::fs::read_to_string(path).expect("read")).expect("json")
    }

    /// A defined ssh route and a fake ssh that answers one ping frame
    /// and, asked to exit a master, prints noise on both streams the
    /// way a ProxyCommand might.
    fn ssh_link(&self) {
        self.write_json(
            &self.config.join("agent-teams/routes.d/ssh.json"),
            &serde_json::json!({"schema": "agent-teams-routes/v1", "routes": {"link-b": {
                "driver": "ssh", "target": "host-b.example.net",
                "link": {"mode": "persistent", "ping_seconds": 30, "down_after_failures": 3}}}}),
        );
        let ssh = self.root.join("bin/ssh");
        std::fs::write(
            &ssh,
            "#!/bin/sh\ncase \" $* \" in *\" -O exit \"*) echo 'proxy noise on stdout'; echo 'Exit request sent.' >&2; exit 0;; esac\necho 'agent-teams-serve/1 ready host-b boot-1'\ncat >/dev/null\necho '{\"boot_id\":\"boot-1\"}'\n",
        )
        .expect("fake ssh");
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&ssh, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    }

    /// A defined relay route whose post command appends the post to a
    /// file, so a posted announce leaves an effect to read back.
    fn relay_route(&self) -> PathBuf {
        let channel = self.root.join("channel.txt");
        self.write_json(
            &self.config.join("agent-teams/routes.d/relay.json"),
            &serde_json::json!({"schema": "agent-teams-routes/v1", "routes": {"relay-coord": {
                "driver": "command", "mode": "relay", "channel": "CHAN1",
                "sender_id": "UBOTTOOLS",
                "post_argv": ["/bin/sh", "-c", format!("cat \"$1\" >> '{}'", channel.display()), "sh", "{text_file}"],
                "max_envelope_bytes": 10000, "limits": {"per_hour": 100}}}}),
        );
        channel
    }
}

impl Drop for World {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// Stdout is one JSON document and nothing else, which is the whole
/// promise `--json` makes.
fn document(out: &str) -> serde_json::Value {
    serde_json::from_str(out).unwrap_or_else(|e| panic!("stdout isn't one document ({e}): {out}"))
}

#[test]
fn help_teaches_each_command_and_refuses_names_that_arent() {
    let world = World::new();
    let (code, top, _) = world.run(&["--help"]);
    assert_eq!(code, 0);
    assert_eq!(world.run(&["help"]).1, top);
    assert_eq!(world.run(&[]).0, 2, "bare invocation still exits 2");
    for needle in ["Message a team", "Run by routes", "relay", "drain-one"] {
        assert!(top.contains(needle), "{top}");
    }

    // The spelling the skill has always taught, and its twin.
    let (code, send, err) = world.run(&["send", "--help"]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(world.run(&["help", "send"]).1, send);
    assert!(send.contains("--in-reply-to"), "{send}");
    assert!(send.contains("77 backpressure"), "{send}");

    // A subcommand's help is its command's, and an unknown subcommand
    // names the real ones instead of printing everything.
    let (code, relay, _) = world.run(&["relay", "status", "--help"]);
    assert_eq!(code, 0);
    assert!(relay.contains("quarantine dismiss"), "{relay}");
    assert_eq!(world.run(&["help", "relay", "quarantine"]).1, relay);
    let (code, _, err) = world.run(&["help", "relay", "nosuch"]);
    assert_eq!(code, 2);
    assert!(err.contains("quarantine"), "{err}");
    let (code, out, err) = world.run(&["help", "nosuch"]);
    assert_eq!(code, 2);
    assert!(out.is_empty(), "{out}");
    assert!(err.contains("unknown command"), "{err}");

    // The canonical subcommand spellings, in the positions the help
    // itself teaches: a fleet before accepts' verb, relay's nested
    // verbs, and an option before the verb.
    for (args, needle) in [
        (
            vec!["accepts", "tools", "add-kind", "--help"],
            "add-kind SENDER",
        ),
        (
            vec!["relay", "quarantine", "list", "--help"],
            "quarantine dismiss",
        ),
        (
            vec!["relay", "possibly", "dismiss", "--help"],
            "possibly dismiss",
        ),
        (
            vec!["relay", "--team", "tools", "status", "--help"],
            "quarantine dismiss",
        ),
    ] {
        let (code, out, err) = world.run(&args);
        assert_eq!(code, 0, "{args:?}: {out} {err}");
        assert!(out.contains(needle), "{args:?}: {out}");
    }
    // After an argument rather than a verb it still isn't help.
    let (code, _, err) = world.run(&["relay", "confirm", "s1", "--help"]);
    assert_eq!(code, 2, "{err}");
    assert!(err.contains("no announcement candidate"), "{err}");

    // Late in the line, --help and --version belong to the command.
    let (code, out, _) = world.run(&["status", "tm-unknown", "--help"]);
    assert_eq!(code, 76, "{out}");
    assert!(out.contains("unknown here"), "{out}");
    let (code, out, _) = world.run(&["status", "tm-unknown", "--version"]);
    assert_eq!(code, 76, "{out}");

    // Topology keeps the wider rule it has always had.
    let (code, out, _) = world.run(&["topology", "--help", "check"]);
    assert_eq!(code, 0);
    assert!(out.contains("topology check"), "{out}");
}

#[test]
fn a_value_is_a_value_and_argv_keeps_everything_after_it() {
    let world = World::new();
    world.init_both();
    // --json as a body is a body, and the answer stays text.
    let (code, out, err) = world.run(&[
        "send",
        "tools",
        "--from-team",
        "sim",
        "--key",
        "value-json",
        "--text",
        "--json",
    ]);
    assert_eq!(code, 75, "{out} {err}");
    assert!(
        serde_json::from_str::<serde_json::Value>(&out).is_err(),
        "{out}"
    );
    let (code, out, _) = world.run(&["outbox", "--json"]);
    assert_eq!(code, 0);
    let rows = document(&out);
    assert_eq!(rows[0]["envelope"]["body"], "--json", "{out}");

    let (code, out, err) = world.run(&[
        "send",
        "tools",
        "--from-team",
        "sim",
        "--key",
        "value-version",
        "--text",
        "--version",
    ]);
    assert_eq!(code, 75, "{out} {err}");

    // A deliverer flag spelled like one of ours stays the deliverer's.
    let pid = std::process::id().to_string();
    let (code, out, err) = world.run(&[
        "init",
        "solo",
        "--coordinator-self",
        "--coordinator-pid",
        &pid,
        "--deliver",
        "command",
        "--argv",
        "/bin/echo",
        "--json",
        "--teams",
        "mine",
        "--version",
    ]);
    assert_eq!(code, 0, "{out} {err}");
    let declaration: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(world.state.join("teams.d/solo/declaration.json"))
            .expect("declaration"),
    )
    .expect("json");
    assert_eq!(
        declaration["deliverer"]["argv"],
        serde_json::json!(["/bin/echo", "--json", "--teams", "mine", "--version"])
    );

    // A --argv an option took as its value stays that value in the
    // handler too, and the registry beside it survives. The global
    // scan always shielded these; declare_team's raw search for the
    // token gave it back and lost the registry on the way.
    let registry = world.root.join("reg").to_string_lossy().into_owned();
    let (code, out, err) = world.run(&[
        "init",
        "solo4",
        "--accepts-from",
        "--argv",
        "--registry",
        &registry,
        "--json",
    ]);
    assert_eq!(code, 0, "{out} {err}");
    let declaration = world.read_json(&world.state.join("teams.d/solo4/declaration.json"));
    assert_eq!(declaration["deliverer"]["registry"], registry.as_str());
    assert_eq!(declaration["accepts_from"][0]["sender"], "--argv");
    let (code, out, err) = world.run(&["init", "solo5", "--registry", "--argv", "--json"]);
    assert_eq!(code, 0, "{out} {err}");
    document(&out);
    let declaration = world.read_json(&world.state.join("teams.d/solo5/declaration.json"));
    assert_eq!(declaration["deliverer"]["registry"], "--argv");
    // Join reads the same head, so it can't take its fleet from inside
    // the deliverer command.
    let (code, _, err) = world.run(&["join", "--registry", &registry, "--argv", "fleet"]);
    assert_eq!(code, 2, "{err}");
    assert!(err.contains("join needs a FLEET name"), "{err}");
}

#[test]
fn failures_answer_one_document_with_no_id_or_state_in_it() {
    let world = World::new();
    for args in [
        vec!["--json"],
        vec!["nosuch", "--json"],
        vec!["status", "--json"],
        vec!["--json", "show", "--teams", "/nonexistent/teams.json"],
        vec!["relay", "nosuch", "--json"],
    ] {
        let (code, out, err) = world.run(&args);
        assert_eq!(code, 2, "{args:?}: {out} {err}");
        let value = document(&out);
        assert_eq!(value["schema"], "agent-teams-error/v1", "{args:?}");
        assert_eq!(value["exit_code"], 2);
        assert!(value.get("id").is_none(), "{args:?}: {out}");
        assert!(value.get("state").is_none(), "{args:?}: {out}");
        // The person watching still gets the message, whole.
        assert!(
            err.contains(value["error"].as_str().expect("error")),
            "{err}"
        );
    }
    let (_, out, _) = world.run(&["status", "--json"]);
    assert_eq!(document(&out)["command"], "status");
    let (_, out, _) = world.run(&["--json"]);
    assert!(document(&out)["command"].is_null());
    // A parse failure after the command still names it.
    let (code, out, _) = world.run(&["--json", "send", "--teams"]);
    assert_eq!(code, 2, "{out}");
    assert_eq!(document(&out)["command"], "send");

    // Without the flag, stdout stays empty on an error, as it always has.
    let (code, out, err) = world.run(&["status"]);
    assert_eq!(code, 2);
    assert!(out.is_empty(), "{out}");
    assert!(err.contains("status needs an ID"), "{err}");

    let (code, out, _) = world.run(&["--json", "--version"]);
    assert_eq!(code, 0);
    assert_eq!(document(&out)["schema"], "agent-teams-version/v1");
    let (code, out, _) = world.run(&["--version"]);
    assert_eq!(code, 0);
    assert!(out.starts_with("agent-teams "), "{out}");
}

#[test]
fn the_unknown_id_keeps_its_codes_in_both_forms() {
    let world = World::new();
    // Pinned rather than aligned: text says uncertain, the JSON path
    // maps "unknown" through the state table.
    assert_eq!(world.run(&["status", "tm-nope"]).0, 76);
    let (code, out, _) = world.run(&["status", "tm-nope", "--json"]);
    assert_eq!(code, 75, "{out}");
    assert!(document(&out)["outbox"].is_null());
    let (code, out, _) = world.run(&["receipt", "tm-nope"]);
    assert_eq!(code, 75, "{out}");
    assert_eq!(document(&out)["known"], false);
    let (code, out, _) = world.run(&["seen", "tm-nope", "--json"]);
    assert_eq!(code, 1, "{out}");
    assert_eq!(document(&out)["known"], false);
}

#[test]
fn retries_and_verdicts_stay_one_document() {
    let world = World::new();
    world.init_both();
    let (code, out, err) = world.send_json("retry-me");
    assert_eq!(code, 75, "{out} {err}");
    let id = document(&out)["id"].as_str().expect("id").to_string();

    // The same key again: JSON, with the phrase a service caller reads
    // carried in the document.
    let (code, out, err) = world.send_json("retry-me");
    assert_eq!(code, 75, "{out} {err}");
    let value = document(&out);
    assert_eq!(value["id"], id.as_str());
    assert_eq!(value["retry"], true);
    assert!(out.contains("retry of the same key"), "{out}");

    // A key conflict is 65 and one error document, with no custody in it.
    let (code, out, _) = world.run(&[
        "send",
        "tools",
        "--from-team",
        "sim",
        "--text",
        "Different.",
        "--key",
        "retry-me",
        "--json",
    ]);
    assert_eq!(code, 65, "{out}");
    let value = document(&out);
    assert_eq!(value["code"], "refused-conflict");
    assert!(value.get("state").is_none(), "{out}");

    // Retract advertised --json and ignored it.
    let (code, out, err) = world.run(&["retract", &id, "--json"]);
    assert_eq!(code, 65, "{out} {err}");
    assert_eq!(document(&out)["outcome"], "retracted");

    // Check's verdict is its document at exit 1, with nothing after it.
    let fresh = World::new();
    let (code, out, _) = fresh.run(&["check", "--json"]);
    assert_eq!(code, 1, "{out}");
    assert_eq!(document(&out)["ok"], false);

    // Trust-key's refusal used to be prose even under the flag.
    let (code, out, err) = world.run(&["relay", "trust-key", "tools@host-a", "--json"]);
    assert_eq!(code, 1, "{out} {err}");
    assert_eq!(document(&out)["ok"], false);
}

#[test]
fn readers_and_writers_gained_documents_and_protocol_refuses_first() {
    let world = World::new();
    let pid = std::process::id().to_string();
    let (code, out, err) = world.run(&[
        "join",
        "tools",
        "--coordinator-self",
        "--coordinator-pid",
        &pid,
        "--deliver",
        "hook-inbox",
        "--json",
    ]);
    assert_eq!(code, 0, "{out} {err}");
    let value = document(&out);
    assert_eq!(value["schema"], "agent-teams-join/v1");
    assert_eq!(value["added"], false, "tools already has an entry: {out}");
    assert_eq!(value["init"]["deliverer"], "hook-inbox");
    assert!(!value["init"]["warnings"]
        .as_array()
        .expect("warnings")
        .is_empty());

    for (args, schema) in [
        (vec!["pump", "--json"], "agent-teams-pump/v1"),
        (vec!["prune", "--json"], "agent-teams-prune/v1"),
        (
            vec!["link", "status", "--json"],
            "agent-teams-link-status/v1",
        ),
        (
            vec!["relay", "possibly", "--json"],
            "agent-teams-relay-possibly/v1",
        ),
        (
            vec!["relay", "quarantine", "retry", "--json"],
            "agent-teams-relay-quarantine-retry/v1",
        ),
        (
            vec!["relay", "keygen", "--team", "tools", "--json"],
            "agent-teams-relay-keygen/v1",
        ),
        (
            vec!["relay", "ban", "s1", "--json"],
            "agent-teams-relay-ban/v1",
        ),
        (
            vec!["relay", "unban", "s1", "--json"],
            "agent-teams-relay-ban/v1",
        ),
    ] {
        let (code, out, err) = world.run(&args);
        assert_eq!(code, 0, "{args:?}: {out} {err}");
        assert_eq!(document(&out)["schema"], schema, "{args:?}");
    }
    // Nothing recorded is a verdict in a document, not prose.
    for args in [
        vec!["relay", "untrust-key", "sim@host-a", "--json"],
        vec!["relay", "reset-sig-v2", "sim@host-a", "--json"],
        vec!["relay", "quarantine", "dismiss", "nope", "--json"],
    ] {
        let (code, out, err) = world.run(&args);
        assert_eq!(code, 1, "{args:?}: {out} {err}");
        document(&out);
    }
    // The keygen document carries no seed.
    let (_, out, _) = world.run(&["relay", "keygen", "--team", "tools", "--json"]);
    assert!(!out.contains("seed"), "{out}");

    // Refusals arrive before any effect, and the error names the
    // refusal: an unknown body, a non-ssh link and an undefined relay
    // route would each fail at 2 without one, so the code alone
    // wouldn't prove anything. The known body, the defined ssh link
    // and the defined relay route get their own cases below.
    let body_out = world.root.join("body.txt");
    let body_out = body_out.to_string_lossy().into_owned();
    for args in [
        vec!["body", "tm-nope", "--out", &body_out, "--json"],
        vec!["ssh", "enroll", "--peer", "host-b", "--json"],
        vec!["hook", "--json"],
        vec!["serve", "--stdio", "--json"],
        vec!["link", "run", "local", "--json"],
        vec!["relay", "setup", "--json"],
        vec!["quickstart", "--json"],
        vec!["relay", "announce", "--route", "r", "--print", "--json"],
    ] {
        let (code, out, err) = world.run(&args);
        assert_eq!(code, 2, "{args:?}: {out} {err}");
        let value = document(&out);
        assert_eq!(value["schema"], "agent-teams-error/v1", "{args:?}");
        assert!(
            value["error"]
                .as_str()
                .expect("error")
                .contains("has no --json form"),
            "{args:?}: {out}"
        );
    }
    assert!(
        !std::path::Path::new(&body_out).exists(),
        "a refused body wrote a file"
    );
    assert!(
        !world.state.join("ssh").exists(),
        "a refused enroll made a key"
    );
}

#[test]
fn old_spellings_still_parse_the_way_callers_spell_them() {
    let world = World::new();
    world.init_both();
    // Globals before the command, --json after it and leading, flags in
    // any order, documented-but-ignored flags, extra positionals, and
    // the deliverer's --state-dir after drain-one.
    // The flag names a second directory and the pump's lock lands
    // there, so the case fails where the scan drops the flag and the
    // environment supplies the same answer.
    let pumped = world.root.join("pumped-state");
    let state = pumped.to_string_lossy().into_owned();
    let (code, out, err) = world.run(&["--state-dir", &state, "pump", "--deferred"]);
    assert_eq!(code, 0, "{out} {err}");
    assert!(pumped.join("pump.lock").exists(), "the pump ran elsewhere");
    assert!(!world.state.join("pump.lock").exists());
    assert_eq!(world.run(&["--json", "outbox"]).0, 0);
    assert_eq!(world.run(&["check", "tools", "--json"]).0, 0);
    assert_eq!(world.run(&["link", "status", "nosuch", "extra"]).0, 0);
    assert_eq!(
        world
            .run(&["relay", "setup", "--repo-url", "https://example.invalid/r"])
            .0,
        0
    );
    assert_eq!(world.run(&["probe"]).0, 0);
    let (code, out, _) = world.run(&["receipt", "tm-nope", "--team", "tools"]);
    assert_eq!(code, 75, "{out}");
    // serve --stdio, with no frame on stdin, is still the protocol.
    let (code, out, _) = world.run(&["serve", "--stdio", "--peer", "host-b"]);
    assert_eq!(code, 0);
    assert!(out.starts_with("agent-teams-serve/1 ready "), "{out}");
}

#[test]
fn backpressure_at_77_is_a_document_that_claims_no_custody() {
    let world = World::new();
    world.init_both();
    let outbox = world.state.join("outbox");
    std::fs::create_dir_all(&outbox).expect("outbox");
    for n in 1..=3 {
        let id = format!("tm-sim-{n:016}");
        std::fs::write(
            outbox.join(format!("{id}.json")),
            serde_json::to_string(&serde_json::json!({
                "id": id, "addressed_to": "tools", "state": "deferred",
                "created_at": "2999-01-01T00:00:00.000Z",
                "envelope": {"id": id, "key": id, "body": "earlier"}, "attempts": [],
            }))
            .expect("entry"),
        )
        .expect("write");
    }
    // A body that spells the override isn't the override, either.
    let (code, out, err) = world.run(&[
        "send",
        "tools",
        "--from-team",
        "sim",
        "--key",
        "bp",
        "--text",
        "--queue-anyway",
        "--json",
    ]);
    assert_eq!(code, 77, "{out} {err}");
    let value = document(&out);
    assert_eq!(value["code"], "backpressure");
    assert_eq!(value["exit_code"], 77);
    assert!(
        value.get("id").is_none() && value.get("state").is_none(),
        "{out}"
    );
    assert!(err.contains("3 unsettled"), "{err}");
    assert_eq!(std::fs::read_dir(&outbox).expect("outbox").count(), 3);
}

#[test]
fn the_deliverers_drain_one_spelling_and_argv_ownership_hold() {
    let world = World::new();
    world.init_both();
    // A second directory, not the environment's: the drain's lock and
    // event log landing there is what proves the trailing flag was
    // read, where exit 0 and empty stdout proved nothing.
    let drained = world.root.join("drained-state");
    std::fs::create_dir_all(&drained).expect("drained");
    let state = drained.to_string_lossy().into_owned();
    let queue = world.root.join("queue").to_string_lossy().into_owned();
    let registry = world.root.join("reg").to_string_lossy().into_owned();
    // Exactly the order the deliverer generates, --state-dir trailing.
    // The agentctl it would spawn doesn't exist, so the drain logs a
    // spawn failure in that state directory and prints nothing.
    let (code, out, err) = world.run(&[
        "drain-one",
        "--queue-dir",
        &queue,
        "--registry",
        &registry,
        "--agent",
        "a1",
        "--id",
        "tm-nope",
        "--ready-timeout",
        "0",
        "--state-dir",
        &state,
        "--team",
        "tools",
    ]);
    assert_eq!(code, 0, "{out} {err}");
    assert!(out.is_empty(), "{out}");
    assert!(
        drained.join("auto-drain-a1.lock").exists(),
        "the drain ran elsewhere"
    );
    let log = std::fs::read_to_string(drained.join("team-log.jsonl")).expect("drain log");
    assert!(log.contains("spawn-failed"), "{log}");
    assert!(!world.state.join("auto-drain-a1.lock").exists());
    let (code, out, _) = world.run(&[
        "drain-one",
        "--queue-dir",
        &queue,
        "--registry",
        &registry,
        "--agent",
        "a1",
        "--id",
        "tm-nope",
        "--ready-timeout",
        "0",
        "--json",
    ]);
    assert_eq!(code, 2, "{out}");
    assert!(
        document(&out)["error"]
            .as_str()
            .expect("error")
            .contains("has no --json form"),
        "{out}"
    );

    // A deliverer's flags can't grant a sender or pick a registry, and
    // a registry declaration keeps the command it was given.
    let pid = std::process::id().to_string();
    let (code, out, err) = world.run(&[
        "init",
        "solo2",
        "--coordinator-self",
        "--coordinator-pid",
        &pid,
        "--deliver",
        "command",
        "--argv",
        "/bin/echo",
        "--accepts-from",
        "evil",
        "--registry",
        "/nope",
    ]);
    assert_eq!(code, 0, "{out} {err}");
    let read = |team: &str| -> serde_json::Value {
        serde_json::from_str(
            &std::fs::read_to_string(world.state.join(format!("teams.d/{team}/declaration.json")))
                .expect("declaration"),
        )
        .expect("json")
    };
    assert_eq!(read("solo2")["accepts_from"], serde_json::json!([]));
    assert_eq!(read("solo2")["coordinator"]["designation"], "pinned");
    let (code, out, err) = world.run(&[
        "init",
        "solo3",
        "--registry",
        &registry,
        "--deliver",
        "command",
        "--argv",
        "/bin/echo",
        "hi",
    ]);
    assert_eq!(code, 0, "{out} {err}");
    assert_eq!(
        read("solo3")["deliverer"]["argv"],
        serde_json::json!(["/bin/echo", "hi"])
    );

    // Help and version mean the same in either order with --json.
    assert_eq!(world.run(&["--help", "--json"]).0, 2);
    let (code, out, _) = world.run(&["--version", "--json"]);
    assert_eq!(code, 0);
    assert_eq!(document(&out)["schema"], "agent-teams-version/v1");
    // An unknown --argv in a send doesn't swallow a genuine --json.
    let (code, out, err) = world.run(&[
        "send",
        "tools",
        "--from-team",
        "sim",
        "--key",
        "stray",
        "--text",
        "hi",
        "--argv",
        "x",
        "--json",
    ]);
    assert_eq!(code, 75, "{out} {err}");
    document(&out);
}

/// The new documents with something in them. An empty outbox, no ssh
/// routes and an empty quarantine can't catch a row that's missing a
/// field its schema promises, and did not.
#[test]
fn pump_rows_are_uniform_and_a_known_body_still_refuses() {
    let world = World::new();
    world.init_both();
    let (code, out, err) = world.send_json("pump-walk");
    assert_eq!(code, 75, "{out} {err}");
    let walked = document(&out)["id"].as_str().expect("id").to_string();
    // One entry no team answers for, with no state recorded at all,
    // and one refused ID the pump won't reopen.
    for (id, entry) in [
        (
            "tm-sim-0000000000000001",
            serde_json::json!({"id": "tm-sim-0000000000000001", "addressed_to": "ghost",
                "created_at": "2999-01-01T00:00:00.000Z", "attempts": [],
                "envelope": {"id": "tm-sim-0000000000000001", "key": "gone",
                             "body": "earlier", "from": {"team": "sim"}}}),
        ),
        (
            "tm-sim-0000000000000002",
            serde_json::json!({"id": "tm-sim-0000000000000002", "addressed_to": "tools",
                "state": "refused", "created_at": "2999-01-01T00:00:00.000Z", "attempts": [],
                "envelope": {"id": "tm-sim-0000000000000002", "key": "refused-key",
                             "body": "earlier", "from": {"team": "sim"}}}),
        ),
    ] {
        world.write_json(&world.state.join(format!("outbox/{id}.json")), &entry);
    }
    let (code, out, err) = world.run(&["pump", "--retry-refused", "--json"]);
    assert_eq!(code, 75, "{out} {err}");
    let value = document(&out);
    assert_eq!(value["ran"], true);
    assert_eq!(value["worst"], 75);
    let rows = value["entries"].as_array().expect("entries");
    assert_eq!(rows.len(), 3, "{out}");
    // The versioned schema is uniform on the day it ships: every row
    // carries every field, with a string state.
    for row in rows {
        for field in ["id", "outcome", "state", "reason", "exit_code"] {
            assert!(row.get(field).is_some(), "{row} misses {field}");
        }
        assert!(row["state"].is_string(), "{row}");
    }
    let row = |id: &str| rows.iter().find(|r| r["id"] == id).expect("row");
    assert_eq!(row(&walked)["outcome"], "walked");
    assert_eq!(row(&walked)["exit_code"], 75);
    assert!(row(&walked)["reason"].is_null());
    assert_eq!(row("tm-sim-0000000000000001")["outcome"], "skipped");
    assert_eq!(row("tm-sim-0000000000000001")["state"], "deferred");
    assert!(row("tm-sim-0000000000000001")["exit_code"].is_null());
    assert!(
        row("tm-sim-0000000000000001")["reason"]
            .as_str()
            .expect("reason")
            .contains("ghost"),
        "{out}"
    );
    assert_eq!(row("tm-sim-0000000000000002")["outcome"], "refused");
    assert!(row("tm-sim-0000000000000002")["exit_code"].is_null());

    // A held lock is a document that says nothing was done.
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(world.state.join("pump.lock"))
        .expect("lock file");
    fs2::FileExt::lock_exclusive(&lock).expect("hold the pump lock");
    let (code, out, err) = world.run(&["pump", "--json"]);
    assert_eq!(code, 0, "{out} {err}");
    assert_eq!(document(&out)["ran"], false);
    fs2::FileExt::unlock(&lock).expect("release");

    // body refuses a known ID before writing, which the same call
    // without the flag then proves was there to write.
    let body_out = world.root.join("body.txt");
    let body_path = body_out.to_string_lossy().into_owned();
    let (code, out, _) = world.run(&["body", &walked, "--out", &body_path, "--json"]);
    assert_eq!(code, 2, "{out}");
    assert!(document(&out)["error"]
        .as_str()
        .expect("error")
        .contains("has no --json form"));
    assert!(!body_out.exists(), "a refused body wrote a file");
    let (code, out, err) = world.run(&["body", &walked, "--out", &body_path]);
    assert_eq!(code, 0, "{out} {err}");
    assert_eq!(
        std::fs::read_to_string(&body_out).expect("body"),
        "Hold landing."
    );

    // Resolve answers what it settled.
    let (code, out, err) = world.run(&["resolve", &walked, "--mark-delivered", "--json"]);
    assert_eq!(code, 0, "{out} {err}");
    let value = document(&out);
    assert_eq!(value["schema"], "agent-teams-resolve/v1");
    assert_eq!(value["state"], "delivered");
    assert_eq!(value["team"], "tools");
}

#[test]
fn a_stale_link_an_up_link_and_a_joined_team_answer_documents() {
    let world = World::new();
    world.ssh_link();
    world.write_json(
        &world.state.join("links/link-b.json"),
        &serde_json::json!({"state": "down", "since": "2020-01-01T00:00:00Z",
            "checked_at": "2020-01-01T00:00:00Z", "consecutive_failures": 3, "manual": false}),
    );
    let (code, out, err) = world.run(&["link", "status", "link-b", "--json"]);
    assert_eq!(code, 0, "{out} {err}");
    let value = document(&out);
    let link = &value["links"][0];
    assert_eq!(link["route"], "link-b");
    assert_eq!(
        link["health"]["state"], "down",
        "health is an object: {out}"
    );
    assert_eq!(link["health"]["consecutive_failures"], 3);
    assert_eq!(link["stale"], true);
    assert!(
        link["stale_reason"]
            .as_str()
            .expect("reason")
            .contains("last checked"),
        "{out}"
    );

    // run refuses a defined ssh link by name; local would have failed
    // as not an ssh route whether the refusal existed or not.
    let (code, out, _) = world.run(&["link", "run", "link-b", "--json"]);
    assert_eq!(code, 2, "{out}");
    assert!(document(&out)["error"]
        .as_str()
        .expect("error")
        .contains("has no --json form"));

    let (code, out, err) = world.run(&["link", "up", "link-b", "--json"]);
    assert_eq!(code, 0, "{out} {err}");
    let value = document(&out);
    assert_eq!(value["schema"], "agent-teams-link/v1");
    assert_eq!(value["state"], "up");
    assert_eq!(value["peer_boot_id"], "boot-1");

    // The fake ssh prints noise on stdout when asked to exit the
    // master. The document is still all that stdout carries.
    let (code, out, err) = world.run(&["link", "down", "link-b", "--json"]);
    assert_eq!(code, 0, "{out} {err}");
    assert!(!out.contains("proxy noise"), "{out}");
    assert!(!err.contains("Exit request"), "{err}");
    let value = document(&out);
    assert_eq!(value["state"], "down");
    assert_eq!(value["manual"], true);
    let (code, out, _) = world.run(&["link", "status", "link-b", "--json"]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(
        document(&out)["links"][0]["stale"],
        false,
        "a manual down is a decision"
    );

    // Join that really adds the entry, beside the added:false case.
    let pid = std::process::id().to_string();
    let (code, out, err) = world.run(&[
        "join",
        "solo",
        "--coordinator-self",
        "--coordinator-pid",
        &pid,
        "--deliver",
        "hook-inbox",
        "--json",
    ]);
    assert_eq!(code, 0, "{out} {err}");
    let value = document(&out);
    assert_eq!(value["added"], true, "{out}");
    assert_eq!(value["team"], "solo");
    let teams = world.read_json(&world.config.join("agent-teams/teams.json"));
    assert_eq!(teams["teams"]["solo"]["entries"][0]["host"], "host-a");
}

/// Confirm is one of the three commands this slice is named for, and
/// its unconfirmed branch is the one that changed from four prose
/// lines to a document at exit 1.
#[test]
fn confirm_announce_and_a_rekey_stay_one_document_each() {
    let world = World::new();
    world.init_both();
    let channel = world.relay_route();

    // --print refuses a defined relay route before the effect that
    // mattered: it creates no signing key and posts nothing.
    let announce = [
        "relay",
        "announce",
        "--route",
        "relay-coord",
        "--team",
        "tools",
        "--repo-url",
        "https://example.invalid/org/repo.git",
    ];
    let mut refused = announce.to_vec();
    refused.extend(["--print", "--json"]);
    let (code, out, err) = world.run(&refused);
    assert_eq!(code, 2, "{out} {err}");
    assert!(document(&out)["error"]
        .as_str()
        .expect("error")
        .contains("has no --json form"));
    assert!(!channel.exists(), "a refused announce posted");
    assert!(
        !world.state.join("relay/keys/tools@host-a.json").exists(),
        "a refused announce made a key"
    );
    let mut posted = announce.to_vec();
    posted.push("--json");
    let (code, out, err) = world.run(&posted);
    assert_eq!(code, 0, "{out} {err}");
    let value = document(&out);
    assert_eq!(value["schema"], "agent-teams-relay-announce/v1");
    assert_eq!(value["channel"], "CHAN1");
    assert_eq!(value["sender_id"], "UBOTTOOLS");
    let text = std::fs::read_to_string(&channel).expect("channel");
    assert!(text.contains("tools@host-a"), "{text}");

    // A candidate no route can confirm, because no team answers for it.
    let peers = world.state.join("relay/peers.json");
    world.write_json(
        &peers,
        &serde_json::json!({"schema": "agent-teams-relay-peers/v1", "confirmed": [],
            "candidates": [{"sender_id": "UGHST", "team": "ghost", "host": "host-b",
                            "repo_id": null, "pubkey": null, "poster": "UGHST",
                            "route": "relay-coord", "seen_at": "2026-12-22T00:00:00.000Z"}]}),
    );
    let (code, out, err) = world.run(&["relay", "confirm", "UGHST", "--json"]);
    assert_eq!(code, 1, "{out} {err}");
    let value = document(&out);
    assert_eq!(value["schema"], "agent-teams-relay-confirm/v1");
    assert_eq!(value["confirmed"], false);
    assert_eq!(value["team"], "ghost");
    assert!(value["source"].is_null());
    assert_eq!(value["delivered"], serde_json::json!([]));
    assert!(
        value["fix"]
            .as_str()
            .expect("fix")
            .contains("--owner-approved"),
        "{out}"
    );
    // Nothing was admitted on the claim alone.
    assert_eq!(world.read_json(&peers)["confirmed"], serde_json::json!([]));
    let (code, out, err) = world.run(&["relay", "confirm", "UGHST", "--owner-approved", "--json"]);
    assert_eq!(code, 0, "{out} {err}");
    let value = document(&out);
    assert_eq!(value["confirmed"], true);
    assert_eq!(value["source"], "owner");

    // A re-key used to print the old key in front of its document.
    let (code, out, err) = world.run(&["relay", "trust-key", "tools@host-a", "--json"]);
    assert_eq!(code, 0, "{out} {err}");
    let fresh = document(&out)["pubkey"]
        .as_str()
        .expect("pubkey")
        .to_string();
    assert!(document(&out).get("replaced_pubkey").is_none());
    let mut store = world.read_json(&peers);
    store["keys"][0]["pubkey"] = serde_json::json!("the-key-trusted-before");
    world.write_json(&peers, &store);
    let (code, out, err) = world.run(&["relay", "trust-key", "tools@host-a", "--json"]);
    assert_eq!(code, 1, "{out} {err}");
    assert_eq!(document(&out)["old_pubkey"], "the-key-trusted-before");
    let (code, out, err) =
        world.run(&["relay", "trust-key", "tools@host-a", "--replace", "--json"]);
    assert_eq!(code, 0, "{out} {err}");
    let value = document(&out);
    assert_eq!(value["pubkey"], fresh.as_str());
    assert_eq!(value["replaced_pubkey"], "the-key-trusted-before");

    // A held post and a possibly-delivered part, rather than the
    // empty documents on their own.
    world.write_json(
        &world.state.join("relay/quarantine.json"),
        &serde_json::json!({"schema": "agent-teams-relay/v1", "posts": [
            {"id": "q1", "peer_sender": "UGHST", "route": "relay-coord",
             "quarantined_at": "2026-12-22T00:00:00.000Z", "reason": "stranger"}]}),
    );
    let (code, out, err) = world.run(&["relay", "quarantine", "list", "--json"]);
    assert_eq!(code, 0, "{out} {err}");
    assert_eq!(document(&out)[0]["id"], "q1");
    let (code, out, err) = world.run(&["relay", "quarantine", "retry", "q1", "--json"]);
    assert_eq!(code, 0, "{out} {err}");
    assert_eq!(document(&out)["results"][0]["id"], "q1");
    let (code, out, err) = world.run(&["relay", "quarantine", "dismiss", "q1", "--json"]);
    assert_eq!(code, 0, "{out} {err}");
    assert_eq!(document(&out)["removed"], true);

    let id = "tm-sim-0123456789abcdef";
    world.write_json(
        &world.state.join(format!("relay/body-parts/{id}.json")),
        &serde_json::json!({"schema": "agent-teams-body-parts/v1", "id": id,
            "route": "relay-coord", "peer_sender": "UGHST", "channel": "CHAN1",
            "thread": "", "to_team": "tools", "post_text": "", "first_at": 0, "last_at": 0,
            "envelope": {"id": id, "body_parts": 2}, "parts": {"2": "the late half"},
            "orphans": [], "state": "assembling", "delivered_parts": [1],
            "possibly_parts": [2]}),
    );
    let (code, out, err) = world.run(&["relay", "possibly", "--json"]);
    assert_eq!(code, 0, "{out} {err}");
    assert_eq!(document(&out)["held"][0]["id"], id);
    assert_eq!(document(&out)["held"][0]["parts"], serde_json::json!([2]));
    let (code, out, err) = world.run(&["relay", "possibly", "dismiss", id, "--json"]);
    assert_eq!(code, 0, "{out} {err}");
    let value = document(&out);
    assert_eq!(value["dismissed"], true);
    assert_eq!(value["parts"][0]["text"], "the late half");
    assert_eq!(value["parts"][0]["index"], 2);
}

/// The table carries each command's handler, so the top level can't
/// drift. The verb matches inside relay, link, accepts, ssh, topology
/// and quarantine are still hand-written, and help can't prove them:
/// the help check returns before any of them runs.
#[test]
fn every_verb_the_table_names_is_a_verb_that_runs() {
    let world = World::new();
    world.init_both();
    world.ssh_link();
    let topology = world.root.join("topology.d");
    std::fs::create_dir_all(&topology).expect("topology");
    let topology = topology.to_string_lossy().into_owned();
    let lines: [Vec<&str>; 28] = [
        vec!["relay", "setup"],
        vec!["relay", "status", "--json"],
        vec!["relay", "announce"],
        vec!["relay", "teams", "--json"],
        vec!["relay", "confirm"],
        vec!["relay", "trust-key"],
        vec!["relay", "keys", "--json"],
        vec!["relay", "untrust-key"],
        vec!["relay", "reset-sig-v2"],
        vec!["relay", "ban"],
        vec!["relay", "unban"],
        vec!["relay", "alarms", "--json"],
        vec!["relay", "keygen"],
        vec!["relay", "quarantine", "--json"],
        vec!["relay", "quarantine", "list", "--json"],
        vec!["relay", "quarantine", "retry", "--json"],
        vec!["relay", "quarantine", "dismiss", "nope", "--json"],
        vec!["relay", "quarantine", "drop", "nope", "--json"],
        vec!["relay", "possibly", "--json"],
        vec!["relay", "possibly", "dismiss", "nope", "--json"],
        vec!["link", "status", "--json"],
        vec!["link", "up"],
        vec!["link", "run"],
        vec!["link", "down", "link-b", "--json"],
        vec!["ssh", "enroll"],
        vec!["topology", "check", "--dir", &topology, "--json"],
        vec!["accepts", "tools", "add-kind", "sim", "info", "--json"],
        vec!["accepts", "tools", "remove-kind", "sim", "info", "--json"],
    ];
    for args in &lines {
        let (code, out, err) = world.run(args);
        let said = format!("{out}{err}");
        assert!(code != -1, "{args:?} didn't exit cleanly");
        for refusal in [
            "unknown command",
            "relay subcommands:",
            "relay quarantine subcommands:",
            "link subcommands:",
            "unknown link verb",
            "ssh subcommands:",
            "topology subcommands:",
            "accepts FLEET [add-kind",
        ] {
            assert!(
                !said.contains(refusal),
                "{args:?} answered {refusal:?}: {said}"
            );
        }
    }
    // The accepts amendment really ran, rather than failing elsewhere.
    let declaration = world.read_json(&world.state.join("teams.d/tools/declaration.json"));
    let kinds = declaration["accepts_from"][0]["kinds"].clone();
    assert!(
        !kinds
            .as_array()
            .expect("kinds")
            .iter()
            .any(|k| k.as_str() == Some("info")),
        "{kinds}"
    );
}
