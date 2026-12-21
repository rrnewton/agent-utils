//! `-C`, the grouped top level and the `--json` core reads, through the real
//! binary.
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
        let record = json!({
            "schema": 1,
            "name": name,
            "token": "00000000000000000000000000000002",
            "harness": "claude",
            "adapter": "herdr",
            "backend": "herdr",
            "mode": "interactive",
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
            .args(arguments)
            .stdin(Stdio::null());
        for name in [
            "AGENTCTL_REGISTRY",
            "AGENTCTL_AGENT",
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
        command.output().expect("run agentctl")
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
        "Delivery evidence:",
        "Names and harnesses:",
        "Operations:",
        "Recovery:",
        "Learn more:",
    ] {
        assert!(page.contains(heading), "no {heading:?}:\n{page}");
    }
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
