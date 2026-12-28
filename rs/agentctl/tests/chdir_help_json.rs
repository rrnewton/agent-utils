//! `-C`, the grouped top level, the `adv` tier and the `--json` core
//! reads, through the real binary.
//!
//! The fixture is a scratch project with one registered lane, a stand-in
//! `herdr` that answers the reads and nothing else, and a scratch home, so
//! nothing live is touched and a warning about tab hygiene still goes to
//! standard error where it belongs. That last part matters here: every
//! `--json` assertion parses standard output as one whole document, so a
//! warning that leaked onto it would fail the test rather than pass quietly.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

use serde_json::{json, Value};

struct Scratch {
    root: PathBuf,
}

impl Scratch {
    fn new(label: &str) -> Self {
        let root = std::env::temp_dir().join(format!(
            "agentctl-chdir-help-json-{label}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        for directory in [
            "project/.agentctl/agents/lane",
            "project/a/b",
            "project/temp",
            "other/agents",
            "bin",
            "state",
            "config",
        ] {
            fs::create_dir_all(root.join(directory)).expect("create scratch directory");
        }
        for directory in [
            "project/.agentctl",
            "project/.agentctl/agents",
            "project/.agentctl/agents/lane",
            "other",
            "other/agents",
        ] {
            fs::set_permissions(root.join(directory), fs::Permissions::from_mode(0o700))
                .expect("make scratch directory private");
        }
        // The stand-in answers the reads these tests make: one idle pane for
        // the lane, and its text. Anything else fails, as an absent Herdr
        // would.
        let herdr = format!(
            "#!/bin/sh\n\
             case \"$1 $2\" in\n\
             \x20 \"agent list\") printf '{{\"result\":{{\"agents\":[]}}}}\\n' ;;\n\
             \x20 \"pane list\") printf '{{\"result\":{{\"panes\":[{{\"pane_id\":\"w1:p-lane\",\"tab_id\":\"w1:t1\",\"workspace_id\":\"w1\"}}]}}}}\\n' ;;\n\
             \x20 \"tab list\") printf '{{\"result\":{{\"tabs\":[]}}}}\\n' ;;\n\
             \x20 \"workspace list\") printf '{{\"result\":{{\"workspaces\":[]}}}}\\n' ;;\n\
             \x20 \"agent get\") printf '{{\"result\":{{\"agent\":{{\"name\":\"lane\",\"pane_id\":\"w1:p-lane\",\"revision\":1,\"state_change_seq\":1}}}}}}\\n' ;;\n\
             \x20 \"pane get\") printf '{{\"result\":{{\"pane\":{{\"pane_id\":\"w1:p-lane\",\"tab_id\":\"w1:t1\",\"workspace_id\":\"w1\",\"cwd\":\"{}\",\"agent\":\"claude\",\"agent_status\":\"idle\"}}}}}}\\n' ;;\n\
             \x20 \"pane read\") cat {}/pane.txt 2>/dev/null || printf 'hello from pane\\nsecond line\\n' ;;\n\
             \x20 *) exit 1 ;;\n\
             esac\n",
            root.join("project").display(),
            root.display()
        );
        for (name, body) in [
            ("herdr", herdr.as_str()),
            ("systemctl", "#!/bin/sh\nexit 1\n"),
        ] {
            let path = root.join("bin").join(name);
            fs::write(&path, body).expect("write stand-in");
            fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).expect("stand-in mode");
        }
        let scratch = Self { root };
        scratch.register("lane");
        scratch
    }

    fn register(&self, name: &str) {
        self.register_as(name, "claude", "herdr", "interactive");
    }

    fn register_as(&self, name: &str, harness: &str, adapter: &str, mode: &str) {
        let directory = self.root.join("project/.agentctl/agents").join(name);
        fs::create_dir_all(&directory).expect("agent directory");
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o700))
            .expect("agent directory mode");
        let record = json!({
            "schema": 1,
            "name": name,
            "token": "00000000000000000000000000000002",
            "harness": harness,
            "adapter": adapter,
            "backend": "herdr",
            "mode": mode,
            "cwd": self.root.join("project"),
            "created_at": 1_793_806_065.0,
            "lifecycle": "running",
            "workspace_id": "w1",
            "tab_id": "w1:t1",
            "pane_id": format!("w1:p-{name}"),
            "arguments": [],
        });
        let path = self
            .root
            .join("project/.agentctl/agents")
            .join(name)
            .join("agent.json");
        fs::write(&path, record.to_string()).expect("write agent record");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).expect("record mode");
    }

    /// A row this build can't read, beside the lane it can.
    fn break_a_record(&self) {
        let directory = self.root.join("project/.agentctl/agents/broken");
        fs::create_dir_all(&directory).expect("broken directory");
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).expect("mode");
        let path = directory.join("agent.json");
        fs::write(&path, "{nope").expect("broken record");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).expect("record mode");
    }

    fn configure_requests(&self) {
        fs::write(
            self.root.join("project/.agentctl/status-requests.json"),
            r#"{"status_files": "temp/{agent}-status.md", "repage_minutes": 20}"#,
        )
        .expect("requests configuration");
    }

    fn registry(&self) -> String {
        self.root.join("project/.agentctl").display().to_string()
    }

    fn run(&self, arguments: &[&str]) -> Output {
        self.run_with_env(arguments, &[])
    }

    fn run_with_env(&self, arguments: &[&str], environment: &[(&str, &str)]) -> Output {
        self.command(arguments, environment)
            .output()
            .expect("run agentctl")
    }

    fn command(&self, arguments: &[&str], environment: &[(&str, &str)]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_agentctl"));
        command
            .current_dir(&self.root)
            .env("HOME", &self.root)
            .env("AGENTCTL_HOME", self.root.join("plugin"))
            .env("XDG_STATE_HOME", self.root.join("state"))
            .env("XDG_CONFIG_HOME", self.root.join("config"))
            .env(
                "PATH",
                format!("{}:/usr/bin:/bin", self.root.join("bin").display()),
            )
            // No ambient bridge, as the chat tests have it: a chat
            // command here names no state directory, and `chat alarm
            // ack` is a mutation, so discovery must find nothing at
            // all rather than a bridge on the developer's machine.
            .env("AGENTCTL_CHAT_BRIDGE_INDEX", "off")
            .args(arguments)
            .stdin(Stdio::null());
        for name in [
            "AGENTCTL_REGISTRY",
            "AGENTCTL_AGENT",
            "AGENTCTL_CHAT_BRIDGE",
            "AGENTCTL_TERM_BACKEND",
            "AGENTCTL_COORDINATOR_INDEX_DIR",
            "AGENTCTL_WRKSLOTS_BIN",
            "AGENT_UTILS_CHECKOUT",
            "HERDR_SOCKET_PATH",
            "HERDR_PANE_ID",
            "AGENTCLOUD_SESSION_ID",
            "AGENTCLOUD_ORCHESTRATOR_URL",
        ] {
            command.env_remove(name);
        }
        for (name, value) in environment {
            command.env(name, value);
        }
        command
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// Standard output as one JSON document and nothing else. `from_slice`
/// refuses trailing content, so this is the purity assertion as well.
fn document(output: &Output, what: &str) -> Value {
    serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
        panic!(
            "{what}: standard output isn't one JSON document ({error}):\n{}\nstandard error:\n{}",
            text(&output.stdout),
            text(&output.stderr)
        )
    })
}

fn code(output: &Output) -> i32 {
    output.status.code().expect("an exit status")
}

#[test]
fn chdir_runs_the_command_where_it_names() {
    let scratch = Scratch::new("chdir");
    // Discovery starts where `-C` landed, so a nested directory finds the
    // project registry above it and the listing names that registry.
    for arguments in [
        vec!["-C", "project/a/b", "list", "--json", "--no-probe"],
        vec!["-Cproject/a/b", "list", "--json", "--no-probe"],
        vec!["-C=project/a/b", "list", "--json", "--no-probe"],
        vec!["--chdir", "project/a/b", "list", "--json", "--no-probe"],
        vec!["--chdir=project/a/b", "list", "--json", "--no-probe"],
        // Cumulative, as git has it: each directory is relative to the one
        // before it.
        vec![
            "-C",
            "project",
            "-C",
            "a",
            "-C",
            "b",
            "list",
            "--json",
            "--no-probe",
        ],
        vec![
            "-C",
            "project/a",
            "-C",
            "..",
            "list",
            "--json",
            "--no-probe",
        ],
    ] {
        let output = scratch.run(&arguments);
        assert_eq!(code(&output), 0, "{arguments:?}: {}", text(&output.stderr));
        let listed = document(&output, "list --json");
        assert_eq!(listed["schema"], "agentctl-list/v1", "{arguments:?}");
        assert_eq!(listed["registry"], scratch.registry(), "{arguments:?}");
        assert_eq!(listed["agents"][0]["name"], "lane", "{arguments:?}");
    }

    // An explicit registry still wins, and a relative one is relative to
    // where `-C` landed rather than to where the caller stood. A `..`
    // stays in the spelling the envelope names, because the kernel
    // doesn't fold it lexically either.
    let other = scratch.root.join("other").display().to_string();
    for (arguments, registry) in [
        (
            vec![
                "-C",
                "project/a/b",
                "--registry",
                other.as_str(),
                "list",
                "--json",
                "--no-probe",
            ],
            other.clone(),
        ),
        (
            vec![
                "-C",
                "project",
                "list",
                "--json",
                "--no-probe",
                "--registry",
                "../other",
            ],
            format!("{}/project/../other", scratch.root.display()),
        ),
        (
            vec![
                "-C",
                "project",
                "--registry",
                "./a/../../other",
                "list",
                "--json",
                "--no-probe",
            ],
            format!("{}/project/a/../../other", scratch.root.display()),
        ),
    ] {
        let output = scratch.run(&arguments);
        assert_eq!(code(&output), 0, "{arguments:?}: {}", text(&output.stderr));
        let listed = document(&output, "list --json");
        assert_eq!(listed["registry"], registry, "{arguments:?}");
        assert_eq!(listed["agents"], json!([]), "{arguments:?}");
    }

    // With a link in the path that spelling is the exact one. The
    // manager opens `link/../reg` through the link, so folding the
    // `..` away would name `reg` beside the caller, another team's
    // registry or nothing at all.
    fs::create_dir_all(scratch.root.join("elsewhere/sub")).expect("linked directory");
    fs::create_dir_all(scratch.root.join("elsewhere/reg/agents")).expect("linked registry");
    for directory in ["elsewhere/reg", "elsewhere/reg/agents"] {
        fs::set_permissions(
            scratch.root.join(directory),
            fs::Permissions::from_mode(0o700),
        )
        .expect("make scratch directory private");
    }
    std::os::unix::fs::symlink(
        scratch.root.join("elsewhere/sub"),
        scratch.root.join("link"),
    )
    .expect("link");
    let output = scratch.run(&["--registry", "link/../reg", "list", "--json", "--no-probe"]);
    assert_eq!(code(&output), 0, "{}", text(&output.stderr));
    let listed = document(&output, "linked list --json");
    assert_eq!(
        listed["registry"],
        format!("{}/link/../reg", scratch.root.display()),
        "the envelope named a directory the manager never opened"
    );

    // A failure names the directory as it was typed, with exit 2 and
    // nothing on standard output. It applies to quickstart too, which needs
    // no registry at all.
    for (arguments, expected) in [
        (
            vec!["-C", "nope", "quickstart"],
            "agentctl: cannot change directory to 'nope': No such file or directory\n",
        ),
        (
            vec!["-C", "project", "-C", "nope", "list"],
            "agentctl: cannot change directory to 'nope': No such file or directory\n",
        ),
        (
            vec!["-C", "bin/herdr", "list"],
            "agentctl: cannot change directory to 'bin/herdr': Not a directory\n",
        ),
        (
            vec!["-C", "nope"],
            "agentctl: cannot change directory to 'nope': No such file or directory\n",
        ),
    ] {
        let output = scratch.run(&arguments);
        assert_eq!(code(&output), 2, "{arguments:?}");
        assert!(
            output.stdout.is_empty(),
            "{arguments:?}: {}",
            text(&output.stdout)
        );
        assert_eq!(text(&output.stderr), expected, "{arguments:?}");
    }
    // Top level only, through the binary as well as the parser.
    let output = scratch.run(&["-C", "project", "list", "-C", "a"]);
    assert_eq!(code(&output), 2);
    assert!(
        text(&output.stderr).contains("unexpected argument '-C'"),
        "{}",
        text(&output.stderr)
    );
}

#[test]
fn bare_agentctl_is_the_grouped_help() {
    let scratch = Scratch::new("help");
    let bare = scratch.run(&[]);
    let help = scratch.run(&["--help"]);
    assert_eq!(code(&bare), 0);
    assert_eq!(bare.stdout, help.stdout, "bare agentctl isn't --help");
    assert!(bare.stderr.is_empty(), "{}", text(&bare.stderr));
    let page = text(&bare.stdout);
    for heading in [
        "Work with an agent:",
        "Look at what's happening:",
        "Coordinate:",
        "Names and harnesses:",
        "Learn more:",
    ] {
        assert!(page.contains(heading), "no {heading:?}:\n{page}");
    }
    // What moved under `adv` left the page whole, headings included.
    for gone in ["\nDelivery evidence:\n", "\nOperations:\n", "\nRecovery:\n"] {
        assert!(!page.contains(gone), "the top level kept {gone:?}:\n{page}");
    }
    for name in ["watch-agents", "restore-teams", "anchor", "receipt"] {
        assert!(
            !page.contains(&format!("\n  {name} ")),
            "the top level still lists {name}:\n{page}"
        );
    }
    assert!(page.contains("\n  adv "), "{page}");
    assert!(!page.contains("lean-hook"), "{page}");
    // A subcommand still documents the globals the top level points at.
    let status = scratch.run(&["status", "--help"]);
    assert_eq!(code(&status), 0);
    assert!(text(&status.stdout).contains("--registry"));
}

#[test]
fn json_reads_carry_a_schema_and_leave_the_default_alone() {
    let scratch = Scratch::new("json");
    scratch.configure_requests();

    // Without the flag nothing changes. The default and the versioned
    // document differ in the schema and in nothing else, which is checked by
    // comparing whole documents rather than by naming a few fields. A status
    // row already carries its record's schema, so that one gives way.
    for (arguments, schema) in [
        (
            vec!["-C", "project", "status", "lane"],
            "agentctl-status/v1",
        ),
        (vec!["-C", "project", "doctor"], "agentctl-doctor/v1"),
        (
            vec!["-C", "project", "profiles"],
            "agentctl-profiles-listing/v1",
        ),
        (
            vec!["-C", "project", "capabilities"],
            "agentctl-capabilities/v1",
        ),
        (
            vec!["-C", "project", "receipt", "lane", "m1"],
            "agentctl-receipt/v1",
        ),
        (
            vec!["-C", "project", "doctor", "--archived-native-sessions"],
            "agentctl-doctor-archived-native-sessions/v1",
        ),
    ] {
        let default = scratch.run(&arguments);
        let mut with_json = arguments.clone();
        with_json.push("--json");
        let versioned = scratch.run(&with_json);
        assert_eq!(code(&default), code(&versioned), "{arguments:?}");
        let mut before = document(&default, "default");
        let mut after = document(&versioned, "--json");
        assert_eq!(after["schema"], schema, "{arguments:?}");
        before.as_object_mut().expect("object").remove("schema");
        after.as_object_mut().expect("object").remove("schema");
        assert_eq!(before, after, "{arguments:?} changed besides its schema");
    }
    let status = document(&scratch.run(&["-C", "project", "status", "lane"]), "status");
    assert_eq!(status["schema"], 1, "the default keeps the record's schema");

    // `list` is the one shape that needed an envelope, because a bare array
    // has nowhere to put a version.
    let rows = document(
        &scratch.run(&["-C", "project", "list", "--no-probe"]),
        "list",
    );
    let listed = document(
        &scratch.run(&["-C", "project", "list", "--no-probe", "--json"]),
        "list --json",
    );
    assert!(rows.is_array(), "the default is still the bare array");
    assert_eq!(listed["agents"], rows);
    assert_eq!(listed["registry"], scratch.registry());
    assert!(
        listed["agents"][0]["capabilities"].is_array(),
        "capabilities didn't reach the row: {listed}"
    );

    // `read` gains a document where it had raw text, and the text is exactly
    // what the default prints.
    let raw = scratch.run(&["-C", "project", "read", "lane"]);
    assert_eq!(code(&raw), 0, "{}", text(&raw.stderr));
    let read = document(
        &scratch.run(&["-C", "project", "read", "lane", "--json"]),
        "read",
    );
    assert_eq!(
        read,
        json!({
            "schema": "agentctl-read/v1",
            "name": "lane",
            "output": "tail",
            "text": text(&raw.stdout),
        })
    );

    // The commands that already took `--json` gain a schema in place, and
    // their text rendering is untouched.
    for (arguments, schema) in [
        (vec!["-C", "project", "tree", "--json"], "agentctl-tree/v1"),
        (
            vec!["-C", "project", "history", "lane", "--json"],
            "agentctl-history/v1",
        ),
        (
            vec!["-C", "project", "history", "--session", "nope", "--json"],
            "agentctl-history-session/v1",
        ),
        (
            vec!["-C", "project", "requests", "--json"],
            "agentctl-requests/v1",
        ),
        (
            vec![
                "-C",
                "project",
                "status",
                "lane",
                "--message",
                "m1",
                "--json",
            ],
            "agentctl-receipt/v1",
        ),
    ] {
        let output = scratch.run(&arguments);
        assert_eq!(document(&output, "json")["schema"], schema, "{arguments:?}");
    }
    // An empty session census is a document that exits 1, not a failure.
    let session = scratch.run(&["-C", "project", "history", "--session", "nope", "--json"]);
    assert_eq!(code(&session), 1);
    assert_eq!(document(&session, "session")["owners"], json!([]));
    let tree = scratch.run(&["-C", "project", "tree"]);
    assert!(
        text(&tree.stdout).contains("lane (running)"),
        "{}",
        text(&tree.stdout)
    );
}

#[test]
fn nonzero_documents_keep_themselves_and_failures_get_one() {
    let scratch = Scratch::new("nonzero");
    scratch.break_a_record();

    // An incomplete listing is the trap this slice had to avoid: the
    // envelope goes on after capabilities reach the rows and after the
    // incomplete check reads them, so both survive.
    let listed = scratch.run(&["-C", "project", "list", "--json", "--no-probe"]);
    assert_eq!(code(&listed), 1, "{}", text(&listed.stderr));
    let listed = document(&listed, "incomplete list");
    assert_eq!(listed["schema"], "agentctl-list/v1");
    let rows = listed["agents"].as_array().expect("rows");
    let lane = rows.iter().find(|row| row["name"] == "lane").expect("lane");
    let broken = rows
        .iter()
        .find(|row| row["name"] == "broken")
        .expect("broken");
    assert!(
        lane["capabilities"].is_array(),
        "capabilities were dropped: {listed}"
    );
    assert_eq!(broken["record_error"], true);

    // The rest of the documents that exit nonzero, each keeping its own
    // shape and status instead of becoming an error envelope.
    for (arguments, expected_code, schema) in [
        (
            vec!["-C", "project", "doctor", "--json"],
            1,
            "agentctl-doctor/v1",
        ),
        (
            vec!["-C", "project", "receipt", "lane", "m1", "--json"],
            1,
            "agentctl-receipt/v1",
        ),
        (
            vec!["-C", "project", "history", "ghost", "--json"],
            1,
            "agentctl-history/v1",
        ),
        // Unconfigured, so this is the failure document with its
        // failed-queue rows beside the error.
        (
            vec!["-C", "project", "requests", "--json"],
            1,
            "agentctl-requests/v1",
        ),
    ] {
        let output = scratch.run(&arguments);
        assert_eq!(
            code(&output),
            expected_code,
            "{arguments:?}: {}",
            text(&output.stderr)
        );
        let value = document(&output, "nonzero document");
        assert_eq!(value["schema"], schema, "{arguments:?}");
        assert_ne!(value["schema"], "agentctl-error/v1", "{arguments:?}");
    }
    let requests = document(
        &scratch.run(&["-C", "project", "requests", "--json"]),
        "requests",
    );
    assert!(requests["failed_queue"].is_array(), "{requests}");
    assert!(requests["error"].is_string(), "{requests}");

    // A runtime failure: one document on standard output, the same message
    // on standard error, and the exit status the failure always had.
    for (arguments, command, expected_code) in [
        (
            vec!["-C", "project", "status", "ghost", "--json"],
            "status",
            75,
        ),
        (vec!["-C", "project", "read", "ghost", "--json"], "read", 75),
        (
            vec!["-C", "project", "receipt", "ghost", "m1", "--json"],
            "receipt",
            75,
        ),
        // A partial session census is a usage failure from inside the
        // command, not a parse error, so it answers in JSON too.
        (
            vec!["-C", "project", "history", "--session", "s1", "--json"],
            "history",
            2,
        ),
        (
            vec![
                "-C", "project", "read", "lane", "--output", "last", "--json",
            ],
            "read",
            2,
        ),
    ] {
        let output = scratch.run(&arguments);
        assert_eq!(
            code(&output),
            expected_code,
            "{arguments:?}: {}",
            text(&output.stdout)
        );
        let value = document(&output, "error document");
        assert_eq!(value["schema"], "agentctl-error/v1", "{arguments:?}");
        assert_eq!(value["command"], command, "{arguments:?}");
        assert_eq!(value["exit_code"], expected_code, "{arguments:?}");
        let message = value["error"].as_str().expect("a message");
        assert!(!message.is_empty(), "{arguments:?}");
        assert_eq!(
            text(&output.stderr),
            format!("agentctl: {message}\n"),
            "{arguments:?}"
        );
    }

    // Without the flag a failure still prints nothing on standard output,
    // and a parse error stays clap's prose with or without it.
    let plain = scratch.run(&["-C", "project", "status", "ghost"]);
    assert_eq!(code(&plain), 75);
    assert!(plain.stdout.is_empty(), "{}", text(&plain.stdout));
    for arguments in [
        vec!["-C", "project", "status", "--json"],
        vec!["-C", "project", "list", "--json", "--bogus"],
        vec!["--json", "list"],
    ] {
        let output = scratch.run(&arguments);
        assert_eq!(code(&output), 2, "{arguments:?}");
        assert!(
            output.stdout.is_empty(),
            "{arguments:?}: {}",
            text(&output.stdout)
        );
        assert!(text(&output.stderr).contains("Usage:"), "{arguments:?}");
    }
}

#[test]
fn chdir_runs_before_help_version_and_parse_errors() {
    let scratch = Scratch::new("parser");
    // The documented contract in both editions, as `git -C /nope --help`
    // has it. Clap answers help and version as errors, so applying the
    // chain after a successful parse made every one of these answer from
    // the wrong directory.
    for arguments in [
        vec!["-C", "missing", "--help"],
        vec!["--help", "-C", "missing"],
        vec!["-C", "missing", "--version"],
        vec!["--userguide", "-C", "missing"],
        vec!["-C", "missing", "list", "--help"],
        vec!["-C", "missing", "--bogus"],
        vec!["-C", "missing", "--registry"],
    ] {
        let output = scratch.run(&arguments);
        assert_eq!(code(&output), 2, "{arguments:?}");
        assert!(
            output.stdout.is_empty(),
            "{arguments:?}: {}",
            text(&output.stdout)
        );
        assert_eq!(
            text(&output.stderr),
            "agentctl: cannot change directory to 'missing': No such file or directory\n",
            "{arguments:?}"
        );
    }
}

#[test]
fn printed_commands_name_the_discovered_registry_and_herdr() {
    let scratch = Scratch::new("recovery");
    let nested = scratch.root.join("project/a/b");
    let recovery = format!(
        "Recovery command: agentctl --registry={} --herdr-bin={} doctor\n",
        scratch.registry(),
        nested.join("bin/herdr").display()
    );
    // A runtime refusal and a parse error alike. The same command
    // without `--bogus` discovers the project's registry, so the
    // recovery has to name that one rather than a `.agentctl` under the
    // nested directory, and the Herdr absolute there rather than
    // relative to a prompt the caller isn't standing in.
    for arguments in [
        vec![
            "-C",
            "project/a/b",
            "--herdr-bin",
            "./bin/herdr",
            "stop",
            "ghost",
        ],
        vec![
            "-C",
            "project/a/b",
            "--herdr-bin",
            "./bin/herdr",
            "stop",
            "lane",
            "--bogus",
        ],
    ] {
        let output = scratch.run(&arguments);
        assert!(
            text(&output.stderr).contains(&recovery),
            "{arguments:?}: {}",
            text(&output.stderr)
        );
    }
    // The environment decides before the upward walk, and a bare Herdr
    // stays a PATH lookup.
    let env_registry = scratch.root.join("env-reg").display().to_string();
    let output = scratch.run_with_env(
        &["-C", "project/a/b", "stop", "lane", "--bogus"],
        &[("AGENTCTL_REGISTRY", env_registry.as_str())],
    );
    assert!(
        text(&output.stderr).contains(&format!(
            "Recovery command: agentctl --registry={env_registry} --herdr-bin=herdr doctor\n"
        )),
        "{}",
        text(&output.stderr)
    );
}

#[test]
fn read_json_masks_a_token_in_plain_terminal_text() {
    let scratch = Scratch::new("read-token");
    let token = "17938060650000000000000000000002";
    // No archive path here, because one of those needles scans the whole
    // string anyway, which is how a casual check of this looked fine.
    let pane = format!(
        "token is {token} ok\n--expected-token={token}\ncommit {}\n",
        "a".repeat(40)
    );
    fs::write(scratch.root.join("pane.txt"), &pane).expect("pane text");

    // The default is raw terminal text by design. The versioned document
    // is the form a script saves and shares, and it promises masking.
    let raw = scratch.run(&["-C", "project", "read", "lane"]);
    assert_eq!(code(&raw), 0, "{}", text(&raw.stderr));
    assert_eq!(text(&raw.stdout), pane);
    let output = scratch.run(&["-C", "project", "read", "lane", "--json"]);
    assert_eq!(code(&output), 0, "{}", text(&output.stderr));
    assert!(
        !text(&output.stdout).contains(token),
        "{}",
        text(&output.stdout)
    );
    assert!(
        text(&output.stdout).contains("sha256:"),
        "{}",
        text(&output.stdout)
    );
    assert!(
        text(&output.stdout).contains(&"a".repeat(40)),
        "a commit isn't a token: {}",
        text(&output.stdout)
    );
    let shown = scratch.run(&["--show-tokens", "-C", "project", "read", "lane", "--json"]);
    assert!(
        text(&shown.stdout).contains(token),
        "{}",
        text(&shown.stdout)
    );
}

#[test]
fn adv_lists_itself_and_every_help_form_answers() {
    let scratch = Scratch::new("adv-help");
    // The top level's prose carries the middle exception, so nobody has
    // to earn the usage error to learn where a global may stand.
    let top = scratch.run(&["--help"]);
    assert_eq!(code(&top), 0, "{}", text(&top.stderr));
    let collapsed = text(&top.stdout)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    assert!(
        collapsed.contains(
            "they work before the command as well as after it -- before 'adv' or \
             after the full command, for an advanced one"
        ),
        "{collapsed}"
    );
    let listing = scratch.run(&["adv"]);
    assert_eq!(code(&listing), 0, "{}", text(&listing.stderr));
    assert!(listing.stderr.is_empty(), "{}", text(&listing.stderr));
    let page = text(&listing.stdout);
    assert!(
        page.starts_with("Advanced commands\n\nUsage: agentctl adv <GROUP> <COMMAND> [OPTIONS]\n"),
        "{page}"
    );
    for group in ["delivery", "session", "ops", "recovery", "chat"] {
        assert!(
            page.contains(&format!("\n  {group} ")),
            "no {group}:\n{page}"
        );
    }
    // Every form a person might type, and the listings agree however
    // they're asked for.
    for arguments in [
        vec!["adv", "--help"],
        vec!["adv", "-h"],
        vec!["help", "adv"],
    ] {
        let output = scratch.run(&arguments);
        assert_eq!(code(&output), 0, "{arguments:?}");
        assert!(output.stderr.is_empty(), "{arguments:?}");
        assert_eq!(output.stdout, listing.stdout, "{arguments:?}");
    }
    for (group, heading, sample) in [
        ("delivery", "Delivery evidence", "receipt"),
        ("session", "Naming internals", "rebind-slot"),
        ("ops", "Operations", "watch-agents"),
        ("recovery", "Recovery", "restore-teams"),
        ("chat", "Chat administration", "health"),
    ] {
        let bare = scratch.run(&["adv", group]);
        assert_eq!(code(&bare), 0, "{group}: {}", text(&bare.stderr));
        assert!(bare.stderr.is_empty(), "{group}");
        let page = text(&bare.stdout);
        assert!(
            page.starts_with(&format!(
                "agentctl adv {group}: {heading}\n\nUsage: agentctl adv {group} <COMMAND> [OPTIONS]\n"
            )),
            "{page}"
        );
        assert!(page.contains(&format!("\n  {sample} ")), "{page}");
        for arguments in [
            vec!["adv", group, "--help"],
            vec!["adv", group, "-h"],
            vec!["help", "adv", group],
        ] {
            let output = scratch.run(&arguments);
            assert_eq!(code(&output), 0, "{arguments:?}");
            assert_eq!(output.stdout, bare.stdout, "{arguments:?}");
        }
    }
    assert_eq!(
        scratch.run(&["adv", "r"]).stdout,
        scratch.run(&["adv", "recovery"]).stdout,
        "a group prefix lists the group"
    );
    // A verb's page is clap's, the same page by every spelling, and
    // `--registry` is still documented in it.
    let watch = scratch.run(&["watch", "--help"]);
    assert_eq!(code(&watch), 0);
    assert!(text(&watch.stdout).contains("--registry"));
    assert_eq!(
        scratch.run(&["adv", "ops", "watch", "--help"]).stdout,
        watch.stdout
    );
    assert_eq!(
        scratch.run(&["help", "adv", "ops", "watch"]).stdout,
        scratch.run(&["help", "watch"]).stdout
    );
    assert_eq!(
        scratch
            .run(&["help", "adv", "recovery", "team", "act"])
            .stdout,
        scratch.run(&["help", "team", "act"]).stdout
    );
    assert_eq!(
        scratch.run(&["adv", "chat", "health", "--help"]).stdout,
        scratch.run(&["chat", "health", "--help"]).stdout
    );
    // `chat help` is still a real command, and its page points at the
    // administration rather than promising every verb.
    let page = scratch.run(&["chat", "help"]);
    assert_eq!(code(&page), 0, "{}", text(&page.stderr));
    assert!(
        text(&page.stdout).contains("agentctl adv chat"),
        "{}",
        text(&page.stdout)
    );
    let missing = scratch.run(&["chat", "help", "007"]);
    assert_eq!(code(&missing), 0, "{}", text(&missing.stderr));
    assert!(
        text(&missing.stdout).contains("007"),
        "{}",
        text(&missing.stdout)
    );

    // Prefixes never guess, in any group, and the top level refuses
    // one as it always did.
    for (arguments, expected) in [
        (
            vec!["adv", "delivery", "r"],
            "agentctl: ambiguous adv prefix 'r' in 'adv delivery': receipt, requests\n",
        ),
        (
            vec!["adv", "session", "b"],
            "agentctl: ambiguous adv prefix 'b' in 'adv session': bind-session, bind-profile\n",
        ),
        (
            vec!["adv", "ops", "w"],
            "agentctl: ambiguous adv prefix 'w' in 'adv ops': watch, watch-agents\n",
        ),
        (
            vec!["adv", "rec", "res"],
            "agentctl: ambiguous adv prefix 'res' in 'adv recovery': restore, restore-teams, reset\n",
        ),
        (
            vec!["adv", "chat", "gra"],
            "agentctl: ambiguous adv prefix 'gra' in 'adv chat': grant, grants, grant-limit\n",
        ),
        (
            vec!["adv", "bogus"],
            "agentctl: unknown adv group 'bogus' (groups: delivery, session, ops, recovery, chat)\n",
        ),
        (
            vec!["adv", "ops", "bogus"],
            "agentctl: unknown adv command 'bogus' in 'adv ops' (run 'agentctl adv ops' to list its commands)\n",
        ),
        (
            vec!["adv", "--registry", "/r", "ops", "watch"],
            "agentctl: unexpected '--registry' inside 'adv'; global options go before 'adv' or after the full command\n",
        ),
        (
            vec!["adv", "ops", "--registry", "/r", "watch"],
            "agentctl: unexpected '--registry' inside 'adv ops'; global options go before 'adv' or after the full command\n",
        ),
    ] {
        let output = scratch.run(&arguments);
        assert_eq!(code(&output), 2, "{arguments:?}");
        assert!(output.stdout.is_empty(), "{arguments:?}: {}", text(&output.stdout));
        assert_eq!(text(&output.stderr), expected, "{arguments:?}");
    }
    for arguments in [vec!["wat"], vec!["watch-a"], vec!["chat", "hea"]] {
        let output = scratch.run(&arguments);
        assert_eq!(code(&output), 2, "{arguments:?}");
        assert!(output.stdout.is_empty(), "{arguments:?}");
        assert!(
            text(&output.stderr).contains("unrecognized subcommand"),
            "{arguments:?}: {}",
            text(&output.stderr)
        );
    }
    // An exact name typed whole isn't punished for its siblings.
    for arguments in [
        vec!["adv", "ops", "watch", "--help"],
        vec!["adv", "ops", "migrate", "--help"],
        vec!["adv", "recovery", "restore", "--help"],
        vec!["adv", "chat", "grant", "--help"],
        vec!["adv", "chat", "retire", "--help"],
    ] {
        let output = scratch.run(&arguments);
        assert_eq!(code(&output), 0, "{arguments:?}: {}", text(&output.stderr));
    }
}

#[test]
fn adv_and_the_old_spelling_run_identically_in_a_pipe() {
    let scratch = Scratch::new("adv-run");
    scratch.configure_requests();
    // One command per group, both ways, whole output compared: the
    // alias adds nothing anywhere a caller captures, which is the
    // promise every existing script depends on.
    for (old, canonical) in [
        (
            vec!["-C", "project", "receipt", "lane", "m1", "--json"],
            vec![
                "-C", "project", "adv", "delivery", "receipt", "lane", "m1", "--json",
            ],
        ),
        (
            vec!["-C", "project", "requests", "--json"],
            vec!["-C", "project", "adv", "delivery", "requests", "--json"],
        ),
        (
            vec!["-C", "project", "anchor", "ghost"],
            vec!["-C", "project", "adv", "session", "anchor", "ghost"],
        ),
        (
            vec!["-C", "project", "health"],
            vec!["-C", "project", "adv", "ops", "health"],
        ),
        (
            vec!["-C", "project", "restore-teams"],
            vec!["-C", "project", "adv", "recovery", "restore-teams"],
        ),
        (
            vec!["-C", "project", "chat", "alarm", "ack"],
            vec!["-C", "project", "adv", "chat", "alarm", "ack"],
        ),
        (
            vec!["-C", "project", "tabs", "--help"],
            vec!["-C", "project", "adv", "ops", "tabs", "--help"],
        ),
    ] {
        let before = scratch.run(&old);
        let after = scratch.run(&canonical);
        assert_eq!(code(&after), code(&before), "{canonical:?}");
        assert_eq!(after.stdout, before.stdout, "{canonical:?}");
        assert_eq!(after.stderr, before.stderr, "{canonical:?}");
        assert!(
            !text(&before.stderr).contains("old spelling"),
            "a pipe got the terminal note: {old:?}"
        );
    }
    // Bare restore-teams is still a usage error rather than discovery
    // of the project it stands in.
    let output = scratch.run(&["-C", "project", "adv", "recovery", "restore-teams"]);
    assert_eq!(code(&output), 2, "{}", text(&output.stdout));
    assert!(
        text(&output.stderr).contains("no host-wide discovery"),
        "{}",
        text(&output.stderr)
    );

    // A `--json` alias is one document, and the error document names
    // the canonical verb rather than the tier it was reached through.
    for arguments in [
        vec!["-C", "project", "receipt", "ghost", "m1", "--json"],
        vec![
            "-C", "project", "adv", "delivery", "receipt", "ghost", "m1", "--json",
        ],
    ] {
        let output = scratch.run(&arguments);
        assert_eq!(code(&output), 75, "{arguments:?}");
        let value = document(&output, "receipt error");
        assert_eq!(value["schema"], "agentctl-error/v1", "{arguments:?}");
        assert_eq!(value["command"], "receipt", "{arguments:?}");
        assert!(
            !text(&output.stderr).contains("old spelling"),
            "{arguments:?}: {}",
            text(&output.stderr)
        );
    }

    // Globals before `adv` and after the full verb, and a directory
    // and a value that spell the tier.
    let registry = scratch.registry();
    let expected = scratch.run(&["-C", "project", "receipt", "lane", "m1", "--json"]);
    for arguments in [
        vec![
            "--registry",
            &registry,
            "adv",
            "delivery",
            "receipt",
            "lane",
            "m1",
            "--json",
        ],
        vec![
            "adv",
            "delivery",
            "receipt",
            "lane",
            "m1",
            "--json",
            "--registry",
            &registry,
        ],
        vec!["-C", "project", "adv", "d", "rece", "lane", "m1", "--json"],
    ] {
        let output = scratch.run(&arguments);
        assert_eq!(
            code(&output),
            code(&expected),
            "{arguments:?}: {}",
            text(&output.stderr)
        );
        assert_eq!(output.stdout, expected.stdout, "{arguments:?}");
    }
    fs::create_dir_all(scratch.root.join("adv/.agentctl/agents")).expect("adv directory");
    for directory in ["adv/.agentctl", "adv/.agentctl/agents"] {
        fs::set_permissions(
            scratch.root.join(directory),
            fs::Permissions::from_mode(0o700),
        )
        .expect("mode");
    }
    let listed = scratch.run(&["-C", "adv", "list", "--json", "--no-probe"]);
    assert_eq!(code(&listed), 0, "{}", text(&listed.stderr));
    assert_eq!(
        document(&listed, "list in adv")["registry"],
        format!("{}/adv/.agentctl", scratch.root.display())
    );
    let valued = scratch.run(&[
        "--registry",
        "adv/.agentctl",
        "list",
        "--json",
        "--no-probe",
    ]);
    assert_eq!(code(&valued), 0, "{}", text(&valued.stderr));
    // Prompt text spelling the tier is a prompt. The send itself may
    // not deliver against the stand-in, but nothing may read it as a
    // command on the way.
    let sent = scratch.run(&[
        "-C",
        "project",
        "send",
        "lane",
        "--queue-only",
        "--",
        "adv ops watch",
    ]);
    assert!(
        !text(&sent.stderr).contains("unknown adv"),
        "{}",
        text(&sent.stderr)
    );
}

#[test]
fn a_double_dash_a_help_global_and_a_listing_still_meet_clap() {
    let scratch = Scratch::new("adv-clap");
    // Clap refuses a double dash where a command would go, and the
    // prescan doesn't rescue any spelling from that: dropping the
    // marker for a rewrite once ran `-- adv ops watch` while
    // `-- watch` kept clap's error, with a note on top. A global
    // after `help` is a name to clap, so it isn't skipped either.
    // The exact sentences are clap's own; what this pins is the exit
    // status, the empty standard output and whose error it is.
    for arguments in [
        vec!["--", "adv", "ops", "watch"],
        vec!["--", "adv"],
        vec!["--", "help", "adv", "ops"],
        vec!["--", "watch"],
        vec![
            "-C", "project", "--", "adv", "delivery", "receipt", "lane", "m1",
        ],
        vec!["chat", "--", "health"],
        vec!["help", "--", "adv", "ops"],
        vec!["help", "--registry", "/r", "adv", "ops"],
        vec!["help", "--registry", "/r", "adv", "ops", "watch"],
    ] {
        let output = scratch.run(&arguments);
        assert_eq!(code(&output), 2, "{arguments:?}: {}", text(&output.stdout));
        assert!(output.stdout.is_empty(), "{arguments:?}");
        assert!(!output.stderr.is_empty(), "{arguments:?}");
        assert!(
            !text(&output.stderr).contains("unknown adv")
                && !text(&output.stderr).contains("old spelling"),
            "{arguments:?}: {}",
            text(&output.stderr)
        );
    }

    // A listing isn't a way past global validation. The scan only
    // places those globals, so the real parser judges them first,
    // for a help target exactly as for `adv` itself.
    for arguments in [
        vec!["--term-backend", "bogus", "adv"],
        vec!["--term-backend", "bogus", "adv", "ops"],
        vec!["--term-backend", "bogus", "adv", "ops", "--help"],
        vec!["--term-backend", "bogus", "help", "adv"],
        vec!["--term-backend", "bogus", "help", "adv", "ops"],
    ] {
        let output = scratch.run(&arguments);
        assert_eq!(code(&output), 2, "{arguments:?}");
        assert!(
            output.stdout.is_empty(),
            "{arguments:?}: {}",
            text(&output.stdout)
        );
        assert!(
            text(&output.stderr).contains("unknown terminal backend"),
            "{arguments:?}: {}",
            text(&output.stderr)
        );
    }
    // Sound globals change nothing about the listing itself.
    assert_eq!(
        scratch.run(&["--registry", "/r", "adv"]).stdout,
        scratch.run(&["adv"]).stdout
    );
    assert_eq!(
        scratch
            .run(&["--registry", "/r", "help", "adv", "ops"])
            .stdout,
        scratch.run(&["adv", "ops"]).stdout
    );
    assert_eq!(code(&scratch.run(&["--term-backend", "tmux", "adv"])), 0);
}

/// Standard error as a terminal sees it, through a real pty, with
/// standard output still a pipe a caller could parse. The console
/// test's launcher is far more than this needs: nothing here reads a
/// controlling terminal or an ancestry, so the child just inherits
/// the slave as its standard error. Both streams drain on their
/// own threads while the child runs, because either one can fill
/// while the other stays open: the guide alone is far larger than
/// a pipe holds, so reading the terminal to end of file first
/// leaves the child blocked inside its write and the helper
/// waiting for an exit that can't happen. The wait is bounded
/// too, which turns a hang of any other kind into a named failure
/// instead of a suite that never answers.
#[cfg(target_os = "linux")]
fn run_with_terminal_stderr(scratch: &Scratch, arguments: &[&str]) -> (Output, String) {
    use std::io::Read as _;
    use std::os::unix::io::FromRawFd as _;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    // Every command run through here answers at once, even on a
    // loaded farm. Sixty seconds is the hang backstop the other
    // binary-driving suites already use, not a latency claim.
    const RUN_LIMIT: Duration = Duration::from_secs(60);

    let (mut master_fd, mut slave_fd) = (-1, -1);
    // SAFETY: openpty fills both descriptors or fails, and the null
    // name, termios and winsize are its documented defaults.
    let opened = unsafe {
        libc::openpty(
            &mut master_fd,
            &mut slave_fd,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    assert_eq!(opened, 0, "openpty failed");
    // SAFETY: fcntl only marks the two descriptors close-on-exec, as
    // the console test's launcher does, so a child spawned by a
    // parallel test can't inherit the slave and hold this terminal
    // open past the agentctl that owns it; the spawn duplicates the
    // slave as standard error without the flag.
    unsafe {
        libc::fcntl(master_fd, libc::F_SETFD, libc::FD_CLOEXEC);
        libc::fcntl(slave_fd, libc::F_SETFD, libc::FD_CLOEXEC);
    }
    // SAFETY: both descriptors are this test's, and each is owned by
    // exactly one File from here on.
    let mut master = unsafe { fs::File::from_raw_fd(master_fd) };
    let slave = unsafe { fs::File::from_raw_fd(slave_fd) };
    let mut command = scratch.command(arguments, &[]);
    command.stdout(Stdio::piped()).stderr(Stdio::from(slave));
    let mut child = command.spawn().expect("run agentctl on a pty");
    drop(command);
    let deadline = Instant::now() + RUN_LIMIT;
    // The slave moved into the command, so the master answers end of
    // file once the child is gone. Linux reports that as EIO rather
    // than a clean zero, which is the end of the same stream.
    let (terminal_sender, terminal_reader) = mpsc::channel();
    std::thread::spawn(move || {
        let mut terminal = Vec::new();
        let mut chunk = [0_u8; 4096];
        let result = loop {
            match master.read(&mut chunk) {
                Ok(0) => break Ok(terminal),
                Ok(count) => terminal.extend_from_slice(&chunk[..count]),
                Err(error) if error.raw_os_error() == Some(libc::EIO) => break Ok(terminal),
                Err(error) => break Err(format!("read the pty: {error}")),
            }
        };
        let _ = terminal_sender.send(result);
    });
    let mut piped = child.stdout.take().expect("piped standard output");
    let (output_sender, output_reader) = mpsc::channel();
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let result = piped
            .read_to_end(&mut bytes)
            .map(|_| bytes)
            .map_err(|error| format!("read the piped output: {error}"));
        let _ = output_sender.send(result);
    });
    let status = loop {
        match child.try_wait().expect("poll agentctl") {
            Some(status) => break status,
            None if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                panic!(
                    "agentctl {arguments:?} ran longer than {RUN_LIMIT:?} \
                     with a terminal for standard error and was killed"
                );
            }
            None => std::thread::sleep(Duration::from_millis(10)),
        }
    };
    // The streams drained while the child ran, so what's left is
    // their end of file. A descendant that inherited one and kept
    // it open would hold that end past the child's exit; the same
    // deadline covers the wait for it, and the failure names the
    // stream rather than leaving the suite hanging on it.
    let receive = |reader: mpsc::Receiver<Result<Vec<u8>, String>>, stream: &str| match reader
        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
    {
        Ok(Ok(bytes)) => bytes,
        Ok(Err(error)) => panic!("{error}"),
        Err(mpsc::RecvTimeoutError::Timeout) => panic!(
            "agentctl {arguments:?} exited, but {stream} didn't close \
                 within {RUN_LIMIT:?}"
        ),
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            panic!("the thread draining {stream} for agentctl {arguments:?} died")
        }
    };
    let terminal = receive(terminal_reader, "the terminal");
    let output = Output {
        status,
        stdout: receive(output_reader, "the piped output"),
        stderr: Vec::new(),
    };
    (output, text(&terminal))
}

#[cfg(target_os = "linux")]
#[test]
fn an_old_spelling_warns_a_terminal_and_no_one_else() {
    let scratch = Scratch::new("adv-terminal");
    let (output, terminal) = run_with_terminal_stderr(
        &scratch,
        &["-C", "project", "receipt", "lane", "m1", "--json"],
    );
    assert_eq!(code(&output), 1, "{terminal}");
    assert!(
        terminal.contains(
            "agentctl: note: 'agentctl receipt' is now 'agentctl adv delivery receipt'; \
             the old spelling still works"
        ),
        "{terminal}"
    );
    // Standard output kept its contract even here.
    assert_eq!(
        document(&output, "terminal receipt")["schema"],
        "agentctl-receipt/v1"
    );
    let (output, terminal) =
        run_with_terminal_stderr(&scratch, &["-C", "project", "chat", "alarm", "ack"]);
    assert_ne!(code(&output), 0, "{terminal}");
    assert!(
        terminal.contains("'agentctl chat alarm' is now 'agentctl adv chat alarm'"),
        "{terminal}"
    );
    // The canonical spelling, a command that stayed, a help target
    // and a line clap refuses are all silent on the same terminal.
    for arguments in [
        vec![
            "-C", "project", "adv", "delivery", "receipt", "lane", "m1", "--json",
        ],
        vec!["-C", "project", "list", "--json", "--no-probe"],
        vec!["help", "watch"],
        vec!["chat", "help", "health"],
        vec!["--", "watch"],
        vec!["chat", "--", "health"],
    ] {
        let (_, terminal) = run_with_terminal_stderr(&scratch, &arguments);
        assert!(
            !terminal.contains("old spelling"),
            "{arguments:?}: {terminal}"
        );
    }
}

/// What a fresh pipe on this host holds before a writer blocks.
#[cfg(target_os = "linux")]
fn pipe_capacity() -> usize {
    let mut descriptors = [-1, -1];
    // SAFETY: pipe fills both descriptors or fails, fcntl only
    // reads the new pipe's capacity, and both ends close here.
    let capacity = unsafe {
        assert_eq!(libc::pipe(descriptors.as_mut_ptr()), 0, "pipe failed");
        let capacity = libc::fcntl(descriptors[0], libc::F_GETPIPE_SZ);
        libc::close(descriptors[0]);
        libc::close(descriptors[1]);
        capacity
    };
    usize::try_from(capacity).expect("a pipe capacity")
}

#[cfg(target_os = "linux")]
#[test]
fn a_terminal_run_drains_a_guide_larger_than_the_pipe() {
    // The terminal helper used to read the pty to end of file before
    // it touched the piped output. A guide larger than the pipe
    // stops the child inside its write, so the child never exits,
    // the terminal never ends, and each side waits on the other.
    // The plain run comes first so the size claim rests on the
    // guide this binary actually prints, not on a remembered one.
    let scratch = Scratch::new("adv-terminal-guide");
    let plain = scratch.run(&["userguide"]);
    assert_eq!(code(&plain), 0, "{}", text(&plain.stderr));
    let capacity = pipe_capacity();
    assert!(
        plain.stdout.len() > capacity,
        "the guide is {} bytes and a pipe holds {capacity}, so this \
         case no longer reaches the deadlock it names",
        plain.stdout.len()
    );
    let (output, terminal) = run_with_terminal_stderr(&scratch, &["userguide"]);
    assert_eq!(code(&output), 0, "{terminal}");
    assert!(
        output.stdout == plain.stdout,
        "the terminal run returned {} guide bytes against the plain \
         run's {}",
        output.stdout.len(),
        plain.stdout.len()
    );
    assert!(output.stderr.is_empty());
    assert!(terminal.is_empty(), "{terminal}");
}

#[test]
fn harness_verbs_refuse_the_wrong_harness_by_name() {
    // The audit slice 2 owed: each of these already refused rather
    // than half-working, and the tests now pin what it found. The
    // listing sentence names the harness; this is the run agreeing.
    let scratch = Scratch::new("harness-verbs");
    scratch.register_as("headless", "claude", "harness-wrapper", "headless");
    scratch.register_as("unknown", "unknown", "herdr", "interactive");
    for (arguments, needle) in [
        // The interactive Claude Code lane, against the two verbs
        // whose limits it crosses.
        (vec!["-C", "project", "compact", "lane"], "is not headless"),
        (
            vec!["-C", "project", "set-effort", "lane", "ultra"],
            "is not supported for harness \"claude\"",
        ),
        (
            vec!["-C", "project", "set-model", "lane", "some-model", "--live"],
            "runs claude",
        ),
        // A goal needs a pane, and an unrecognised harness takes
        // neither structured setting.
        (
            vec!["-C", "project", "goal", "headless", "finish it"],
            "is a headless agent",
        ),
        (
            vec!["-C", "project", "set-effort", "unknown", "high"],
            "reasoning effort is not supported for harness \"unknown\"",
        ),
        (
            vec!["-C", "project", "set-model", "unknown", "some-model"],
            "model is not supported for harness \"unknown\"",
        ),
    ] {
        let output = scratch.run(&arguments);
        assert_ne!(code(&output), 0, "{arguments:?}: {}", text(&output.stdout));
        assert!(
            text(&output.stderr).contains(needle),
            "{arguments:?}: {}",
            text(&output.stderr)
        );
    }
    // Nothing was recorded by a refusal.
    let record = fs::read_to_string(
        scratch
            .root
            .join("project/.agentctl/agents/lane/agent.json"),
    )
    .expect("lane record");
    assert!(!record.contains("ultra"), "{record}");
    assert!(!record.contains("some-model"), "{record}");
    // `codex-goal` names no agent at all, so its refusal is about the
    // registry options that don't apply to it.
    let output = scratch.run(&["--registry", "/r", "codex-goal", "get", "thread"]);
    assert_eq!(code(&output), 2, "{}", text(&output.stderr));
    assert!(
        text(&output.stderr).contains("do not apply to codex-goal"),
        "{}",
        text(&output.stderr)
    );
}

#[test]
fn chdir_into_a_slot_boxes_a_write_sandbox_lane_to_it() {
    // A profile's write_sandbox used to read the slot out of --cwd
    // lexically, so the default --cwd . after -C into a slot refused a
    // command that was standing in the slot it asked to be boxed to.
    // The lane registers without launching, which is as far as a fake
    // slot manager can honestly take it: the record is where the slot,
    // its project and the working directory land.
    let scratch = Scratch::new("write-sandbox");
    let project = scratch.root.join("project");
    let slot = project.join("worktrees/slots/lane1");
    fs::create_dir_all(slot.join("sub")).expect("slot directories");
    fs::write(project.join(".wrkslots.yml"), "schema: 2\n").expect("slot configuration");
    // The profile config has to be ignored by Git before agentctl reads it.
    let git = Command::new("/usr/bin/git")
        .args(["init", "-q"])
        .arg(&project)
        .env("HOME", &scratch.root)
        .status()
        .expect("git init");
    assert!(git.success(), "git init {git}");
    fs::write(project.join(".gitignore"), ".agentctl/\n").expect("gitignore");
    let profiles = project.join(".agentctl/profiles.json");
    fs::write(
        &profiles,
        r#"{"schema":"agentctl-profiles/v1","profiles":{"boxed":{"harness":"claude","mode":"interactive","reasoning_effort":"high","argv":["--permission-mode=bypassPermissions"],"write_sandbox":true,"slot_isolation":"cgroup"}}}"#,
    )
    .expect("profiles");
    fs::set_permissions(&profiles, fs::Permissions::from_mode(0o600)).expect("profiles mode");
    let manager = scratch.root.join("bin/fake-wrkslots");
    fs::write(
        &manager,
        format!(
            "#!/bin/sh\nprintf '%s\\n' '{{\"command\":\"exec boxed-shell\",\"argv\":[\"boxed-shell\"],\
             \"slot_path\":\"{0}\",\"slot_type\":\"agent\",\"cwd\":\"{0}\",\"isolation\":\"cgroup\"}}'\n",
            slot.display()
        ),
    )
    .expect("fake slot manager");
    fs::set_permissions(&manager, fs::Permissions::from_mode(0o700)).expect("manager mode");

    let registry = scratch.registry();
    let absolute = manager.display().to_string();
    // The middle spelling also names the manager relative to where -C
    // landed. The manager itself runs in the slot directory, where
    // ../../../bin would be the project's bin, so it only starts if
    // agentctl settled the path in its own process first.
    for (name, chdir, cwd, wrkslots) in [
        (
            "boxed-dot",
            "project/worktrees/slots/lane1",
            None,
            absolute.as_str(),
        ),
        (
            "boxed-name",
            "project/worktrees/slots",
            Some("lane1"),
            "../../../bin/fake-wrkslots",
        ),
        (
            "boxed-below",
            "project",
            Some("worktrees/slots/lane1/sub"),
            absolute.as_str(),
        ),
    ] {
        let mut arguments = vec![
            "-C",
            chdir,
            "--registry",
            &registry,
            "start",
            name,
            "--profile",
            "boxed",
            "--mode",
            "headless",
            "--no-launch",
        ];
        if let Some(cwd) = cwd {
            arguments.extend(["--cwd", cwd]);
        }
        let output = scratch.run_with_env(&arguments, &[("AGENTCTL_WRKSLOTS_BIN", wrkslots)]);
        assert_eq!(
            code(&output),
            0,
            "{arguments:?}:\n{}\n{}",
            text(&output.stdout),
            text(&output.stderr)
        );
        let started = document(&output, "boxed start");
        assert_eq!(started["slot"], "lane1", "{arguments:?}: {started}");
        assert_eq!(
            started["cwd"],
            fs::canonicalize(&slot)
                .expect("canonical slot")
                .display()
                .to_string(),
            "{arguments:?}: {started}"
        );
        assert_eq!(
            started["slot_project"],
            fs::canonicalize(&project)
                .expect("canonical project")
                .display()
                .to_string(),
            "{arguments:?}: {started}"
        );
    }
}

#[test]
fn doctor_names_and_retires_an_orphaned_restart_journal() {
    // #3492 through the real binary: bare doctor finds it, the
    // repair carries its own schema under --json, and the flag
    // won't combine with another doctor report.
    let scratch = Scratch::new("orphan-journal");
    let registry = scratch.root.join("project/.agentctl");
    let token = "00000000000000000000000000000009";
    let archived = registry.join("archive").join(format!("gone-{token}"));
    for directory in [
        registry.join("archive"),
        archived.clone(),
        registry.join(".restarts"),
    ] {
        fs::create_dir_all(&directory).expect("directory");
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).expect("mode");
    }
    let record = json!({
        "schema": 1, "name": "gone", "token": token, "harness": "claude",
        "adapter": "herdr", "backend": "herdr", "mode": "interactive",
        "cwd": scratch.root.join("project"), "created_at": 1_793_806_065.0,
        "lifecycle": "stopped", "workspace_id": "w1", "tab_id": "w1:t9",
        "pane_id": "w1:p-gone", "arguments": [],
    });
    let record_path = archived.join("agent.json");
    fs::write(&record_path, record.to_string()).expect("archived record");
    fs::set_permissions(&record_path, fs::Permissions::from_mode(0o600)).expect("mode");
    let journal = registry.join(".restarts").join(format!("{token}.json"));
    let journal_bytes = json!({
        "schema": "agentctl-restart/v1", "name": "gone", "old_token": token,
        "session": "session-1", "started_at": 1_793_806_065.0, "phase": "exited",
    })
    .to_string();
    fs::write(&journal, &journal_bytes).expect("journal");
    fs::set_permissions(&journal, fs::Permissions::from_mode(0o600)).expect("mode");
    let registry_text = scratch.registry();

    let output = scratch.run(&["--registry", &registry_text, "doctor", "--json"]);
    assert_eq!(code(&output), 1, "{}", text(&output.stdout));
    let report = document(&output, "doctor");
    let finding = report["registry"]
        .as_array()
        .expect("registry findings")
        .iter()
        .find(|row| row["finding"] == "orphan-restart-journal")
        .unwrap_or_else(|| panic!("{report}"))
        .clone();
    assert_eq!(finding["agent"], "gone");
    assert!(finding["remedy"]
        .as_str()
        .expect("remedy")
        .contains("--repair-orphan-restart-journals"));
    assert!(
        !text(&output.stdout).contains(token),
        "{}",
        text(&output.stdout)
    );
    assert!(journal.exists(), "bare doctor changed something");

    for conflicting in [
        "--repair-labels",
        "--repair-native-sessions",
        "--archived-native-sessions",
        "--archived-native-sessions-apply",
        "--show-full-session-ids",
    ] {
        let output = scratch.run(&[
            "--registry",
            &registry_text,
            "doctor",
            "--repair-orphan-restart-journals",
            conflicting,
        ]);
        assert_eq!(code(&output), 2, "{conflicting}: {}", text(&output.stderr));
        assert!(journal.exists());
    }

    let output = scratch.run(&[
        "--registry",
        &registry_text,
        "doctor",
        "--repair-orphan-restart-journals",
        "--json",
    ]);
    assert_eq!(code(&output), 0, "{}", text(&output.stderr));
    let report = document(&output, "repair");
    assert_eq!(
        report["schema"],
        "agentctl-doctor-orphan-restart-journals/v1"
    );
    assert_eq!(report["retired"].as_array().expect("retired").len(), 1);
    assert!(
        !text(&output.stdout).contains(token),
        "{}",
        text(&output.stdout)
    );
    assert!(!journal.exists());
    let retired: Vec<_> = fs::read_dir(registry.join(".restarts/custody/retired"))
        .expect("custody")
        .flatten()
        .collect();
    assert_eq!(retired.len(), 1);
    assert_eq!(
        fs::read_to_string(retired[0].path()).expect("custody bytes"),
        journal_bytes
    );

    // A proved journal that can't move exits 1, with the failure
    // in the same document rather than an error that drops the rest.
    fs::write(&journal, &journal_bytes).expect("journal again");
    fs::set_permissions(&journal, fs::Permissions::from_mode(0o600)).expect("mode");
    fs::set_permissions(
        registry.join(".restarts"),
        fs::Permissions::from_mode(0o500),
    )
    .expect("read-only restarts");
    let output = scratch.run(&[
        "--registry",
        &registry_text,
        "doctor",
        "--repair-orphan-restart-journals",
        "--json",
    ]);
    fs::set_permissions(
        registry.join(".restarts"),
        fs::Permissions::from_mode(0o700),
    )
    .expect("restore restarts");
    assert_eq!(code(&output), 1, "{}", text(&output.stdout));
    let report = document(&output, "failed repair");
    assert_eq!(report["failures"].as_array().expect("failures").len(), 1);
    assert!(!text(&output.stdout).contains(token));

    // Help says the flag writes, that it's Rust-only, and which
    // schema the report carries.
    let output = scratch.run(&["doctor", "--help"]);
    let help = text(&output.stdout);
    for needle in [
        "--repair-orphan-restart-journals",
        "The Rust edition only",
        "agentctl-doctor-orphan-restart-journals/v1",
        "Read-only unless --repair-labels, --repair-orphan-restart-journals",
    ] {
        assert!(help.contains(needle), "{needle}:\n{help}");
    }
}
