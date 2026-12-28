//! `#3328 headless-slot-box`: a headless lane takes a proper wrkslots
//! slot, and only its harness child enters the box.
//!
//! The fake slot manager here does what the pane fixtures' never had to:
//! its `shell-command` renders the whole boxed argv the way wrkslots
//! does, interpreter first and the command last, and its `run` records
//! the argv and then execs what follows `--`, in the
//! cwd it was given and with the box environment a real run sets. That
//! difference is the whole point of these tests — they prove the harness
//! landed in the box and still spoke its protocol over the wrapper's
//! pipes, not merely that agentctl asked for one. The confined view
//! itself is wrkslots' to prove, and its suite does.

use super::*;

// The interpreter itself, not the `python3` on PATH: on this host that
// one is a launcher that forks, and these tests are about the pid the
// wrapper spawned being the pid that stands in the box.
fn real_python() -> String {
    static PYTHON: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    PYTHON
        .get_or_init(|| {
            let out = std::process::Command::new("python3")
                .args(["-c", "import sys; print(sys.executable)"])
                .output()
                .expect("python3");
            String::from_utf8_lossy(&out.stdout).trim().to_owned()
        })
        .clone()
}

/// A project with one slot, and a slot manager that answers for it.
struct SlotProject {
    project: PathBuf,
    slot_path: PathBuf,
    script: PathBuf,
    calls: PathBuf,
    environments: PathBuf,
}

impl SlotProject {
    /// `isolation` is what the project configures; an explicit
    /// `--isolation` on a call wins, as it does for real.
    fn new(fixture: &Fixture, isolation: &str) -> Self {
        let project = fixture.root.join("project");
        let slot_path = project.join("worktrees/slots/lane1");
        fs::create_dir_all(&slot_path).unwrap();
        fs::write(project.join(".wrkslots.yml"), "schema: 2\n").unwrap();
        let calls = fixture.root.join("wrkslots-calls.jsonl");
        let environments = fixture.root.join("wrkslots-environments.jsonl");
        let script = fixture.root.join("fake-wrkslots-slot");
        write_executable(
            &script,
            &format!(
                r#"#!{python}
import json, os, shlex, sys
argv = sys.argv[1:]
with open({calls:?}, "a") as log:
    log.write(json.dumps(argv) + "\n")
with open({environments:?}, "a") as log:
    log.write(json.dumps({{"argv": argv, "preload": os.environ.get("LD_PRELOAD"),
                           "agent": os.environ.get("AGENTCTL_AGENT"),
                           "planted": os.environ.get("PLANTED_PROFILE")}}) + "\n")
def value(flag, default=None):
    return argv[argv.index(flag) + 1] if flag in argv else default
if "shell-command" in argv:
    if os.path.exists({gone:?}):
        print("REFUSED: slot lane1 is not active", file=sys.stderr); sys.exit(3)
    head = argv[:argv.index("--")] if "--" in argv else argv
    command = argv[argv.index("--") + 1:] if "--" in argv else ["/bin/bash", "-i"]
    rendered = [sys.executable, "-I", os.path.abspath(__file__),
                "--project-root", value("--project-root"), "run", "lane1",
                "--slot-type", "agent", "--cwd", {slot:?}]
    for flag in ("--checkout-alias", "--isolation"):
        if flag in head: rendered += [flag, head[head.index(flag) + 1]]
    if "--require-in-place" in head: rendered.append("--require-in-place")
    for at, word in enumerate(head):
        if word == "--read-write": rendered += [word, head[at + 1]]
    rendered += ["--", *command]
    print(json.dumps({{"command": "exec " + shlex.join(rendered), "argv": rendered,
                       "slot_path": {slot:?}, "slot_type": "agent", "cwd": {slot:?}, "isolation": value("--isolation", {isolation:?})}}))
elif "status" in argv:
    print(json.dumps({{"active": [{{"slot": value("--slot"), "generation": 3,
                                    "agent": "lane1", "purpose": "the slot purpose"}}]}}))
elif "transfer-owner" in argv:
    if os.path.exists({refuse:?}):
        print("REFUSED: slot lane1 owner is live", file=sys.stderr); sys.exit(3)
    print("transferred")
elif "run" in argv:
    command = argv[argv.index("--") + 1:]
    os.chdir(value("--cwd"))
    os.environ["WRKSLOTS_SLOT"] = "lane1"
    os.environ["WRKSLOTS_SLOT_PATH"] = {slot:?}
    os.environ["WRKSLOTS_SANDBOX"] = value("--isolation", {isolation:?})
    os.environ["WRKSLOTS_BUILD_CACHE_ROOT"] = {cache:?}
    os.environ["CARGO_TARGET_DIR"] = {cache:?} + "/cargo"
    os.makedirs({cache:?} + "/cargo", exist_ok=True)
    os.execvp(command[0], command)
else:
    print("unknown", file=sys.stderr); sys.exit(3)
"#,
                python = real_python(),
                calls = calls.display().to_string(),
                environments = environments.display().to_string(),
                slot = slot_path.display().to_string(),
                isolation = isolation,
                refuse = fixture.root.join("owner-refuse").display().to_string(),
                gone = fixture.root.join("slot-gone").display().to_string(),
                cache = fixture
                    .root
                    .join("cachebase/project-x/lane1")
                    .display()
                    .to_string(),
            ),
        );
        Self {
            project,
            slot_path,
            script,
            calls,
            environments,
        }
    }

    fn launch(&self) -> SlotLaunch {
        SlotLaunch {
            slot: "lane1".to_owned(),
            project: Some(self.project.clone()),
            executable: Some(self.script.clone()),
            ..SlotLaunch::default()
        }
    }

    fn calls(&self) -> Vec<Vec<String>> {
        fs::read_to_string(&self.calls)
            .unwrap_or_default()
            .lines()
            .filter_map(|line| serde_json::from_str(line).ok())
            .collect()
    }

    fn calls_named(&self, name: &str) -> Vec<Vec<String>> {
        self.calls()
            .into_iter()
            .filter(|call| call.iter().any(|word| word == name))
            .collect()
    }

    /// The environment each call arrived with, argv included.
    fn environments(&self) -> Vec<Value> {
        fs::read_to_string(&self.environments)
            .unwrap_or_default()
            .lines()
            .filter_map(|line| serde_json::from_str(line).ok())
            .collect()
    }
}

fn claude_start(slot: Option<SlotLaunch>) -> HeadlessStart {
    HeadlessStart {
        harness: "claude".to_owned(),
        arguments: vec!["--permission-mode=bypassPermissions".to_owned()],
        reasoning_effort: Some("high".to_owned()),
        launch: false,
        slot,
        ..HeadlessStart::default()
    }
}

#[test]
fn a_headless_slot_start_records_the_slot_and_works_in_it() {
    let fixture = Fixture::new();
    let project = SlotProject::new(&fixture, "cgroup");
    let manager = fixture.manager();
    // The caller stands in the project root, which is exactly where a
    // headless lane used to stay.
    let status = manager
        .start_headless(
            "lead",
            &project.project,
            claude_start(Some(project.launch())),
        )
        .unwrap();
    let record = manager.load("lead").unwrap();
    assert_eq!(record.slot.as_deref(), Some("lane1"));
    assert_eq!(record.slot_isolation.as_deref(), Some("cgroup"));
    assert_eq!(
        record.slot_project.as_deref(),
        Some(project.project.display().to_string().as_str())
    );
    assert_eq!(
        record.slot_path.as_deref(),
        Some(project.slot_path.display().to_string().as_str())
    );
    assert_eq!(record.cwd, project.slot_path.display().to_string());
    assert_eq!(status["slot"], "lane1", "{status}");
    // The slot manager answered for it before the record stood.
    assert_eq!(project.calls_named("shell-command").len(), 1);
}

#[test]
fn headless_root_and_claude_userns_refuse_before_any_record() {
    let fixture = Fixture::new();
    let manager = fixture.manager();
    // Explicit root: sudo would stay the wrapper's child.
    let project = SlotProject::new(&fixture, "cgroup");
    let mut launch = project.launch();
    launch.isolation = Some("root".to_owned());
    let error = manager
        .start_headless("lead", &project.project, claude_start(Some(launch)))
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("root slot isolation doesn't support a headless lane"),
        "{error}"
    );
    assert!(error.contains("cgroup"), "{error}");
    assert!(manager.load("lead").is_err(), "no record stands");

    // A project configured for userns: Claude's binary can't enter one.
    let fixture = Fixture::new();
    let project = SlotProject::new(&fixture, "userns");
    let error = fixture
        .manager()
        .start_headless(
            "lead",
            &project.project,
            claude_start(Some(project.launch())),
        )
        .unwrap_err()
        .to_string();
    assert!(error.contains("can't run under userns"), "{error}");
    assert!(fixture.manager().load("lead").is_err());

    // A coordinator box is not a headless form, and it isn't dropped
    // silently any more either.
    let fixture = Fixture::new();
    let project = SlotProject::new(&fixture, "cgroup");
    let mut launch = project.launch();
    launch.project_box = true;
    let error = fixture
        .manager()
        .start_headless("lead", &project.project, claude_start(Some(launch)))
        .unwrap_err()
        .to_string();
    assert!(error.contains("--project-box doesn't apply"), "{error}");
    assert!(fixture.manager().load("lead").is_err());
    assert!(project.calls().is_empty(), "wrkslots wasn't even asked");
}

#[test]
fn a_write_sandbox_headless_launch_configured_for_root_runs_under_userns() {
    // #1205's coercion, headless: no relay stands here, so Muse coerces
    // too rather than refusing a profile that only asked for a sandbox.
    let fixture = Fixture::new();
    let project = SlotProject::new(&fixture, "root");
    let manager = fixture.manager();
    let mut launch = project.launch();
    launch.write_sandbox = true;
    manager
        .start_headless(
            "lead",
            &project.slot_path,
            HeadlessStart {
                harness: "muse".to_owned(),
                reasoning_effort: Some("high".to_owned()),
                launch: false,
                slot: Some(launch),
                ..HeadlessStart::default()
            },
        )
        .unwrap();
    assert_eq!(
        manager.load("lead").unwrap().slot_isolation.as_deref(),
        Some("userns")
    );
    // The slot manager was asked again under the coerced isolation.
    let calls = project.calls_named("shell-command");
    assert_eq!(calls.len(), 2, "{calls:?}");
    assert!(
        calls[1]
            .windows(2)
            .any(|pair| pair == ["--isolation", "userns"]),
        "{calls:?}"
    );
}

#[test]
fn headless_isolation_policy_names_each_harness_form() {
    use crate::subagents::resolve_headless_box_isolation as resolve;
    assert_eq!(
        resolve("muse", "userns", None, false, false).unwrap(),
        "userns"
    );
    assert_eq!(
        resolve("claude", "cgroup", None, false, false).unwrap(),
        "cgroup"
    );
    assert_eq!(
        resolve("pi", "cgroup", None, false, false).unwrap(),
        "cgroup"
    );
    // Write-sandbox coercion needs the opt-in and no explicit root.
    assert_eq!(
        resolve("muse", "root", None, true, false).unwrap(),
        "userns"
    );
    assert!(resolve("muse", "root", Some("root"), true, false).is_err());
    assert!(resolve("muse", "root", None, false, false).is_err());
    assert!(resolve("claude", "root", None, true, false).is_err());
    assert!(resolve("claude", "userns", None, true, false).is_err());
    // Pi is cgroup-only: userns refuses by name however it was
    // reached, and write-sandbox coercion from root is Muse's alone.
    let pi_userns = resolve("pi", "userns", None, false, false)
        .unwrap_err()
        .to_string();
    assert!(pi_userns.contains("~/.pi"), "{pi_userns}");
    assert!(pi_userns.contains("--slot-isolation cgroup"), "{pi_userns}");
    let pi_root = resolve("pi", "root", None, true, false)
        .unwrap_err()
        .to_string();
    assert!(pi_root.contains("--slot-isolation cgroup"), "{pi_root}");
    assert!(!pi_root.contains("userns for the confined"), "{pi_root}");
    // #3490: a configured cgroup isn't a write sandbox. Muse
    // coerces to the view it proved, a form with no view refuses
    // by name, and a spelled cgroup is the named exception in
    // every case. Eden refuses the coercion itself, since userns
    // masks the store Sapling locks.
    assert_eq!(
        resolve("muse", "cgroup", None, true, false).unwrap(),
        "userns"
    );
    assert_eq!(
        resolve("muse", "cgroup", Some("cgroup"), true, false).unwrap(),
        "cgroup"
    );
    assert_eq!(
        resolve("muse", "cgroup", None, false, false).unwrap(),
        "cgroup"
    );
    for harness in ["claude", "codex", "pi", "agy"] {
        let error = resolve(harness, "cgroup", None, true, false)
            .unwrap_err()
            .to_string();
        assert!(error.contains("limits only"), "{harness}: {error}");
        assert!(error.contains("named exception"), "{harness}: {error}");
        assert_eq!(
            resolve(harness, "cgroup", Some("cgroup"), true, false).unwrap(),
            "cgroup",
            "{harness}"
        );
    }
    let eden = resolve("muse", "cgroup", None, true, true)
        .unwrap_err()
        .to_string();
    assert!(eden.contains("Eden slot"), "{eden}");
    assert!(
        eden.contains("named exception") || eden.contains("exception with"),
        "{eden}"
    );
}

#[test]
fn a_write_sandbox_headless_launch_configured_for_cgroup_runs_under_userns() {
    // #3490 at the real start path, not just the table: the project
    // configures limits only, the profile asked for a write
    // sandbox, and the record has to name the view. The manager is
    // asked again under the coerced isolation, so the boxed argv
    // the wrapper replays can't carry the cgroup line.
    let fixture = Fixture::new();
    let project = SlotProject::new(&fixture, "cgroup");
    let manager = fixture.manager();
    let mut launch = project.launch();
    launch.write_sandbox = true;
    manager
        .start_headless(
            "lead",
            &project.slot_path,
            HeadlessStart {
                harness: "muse".to_owned(),
                reasoning_effort: Some("high".to_owned()),
                launch: false,
                slot: Some(launch),
                ..HeadlessStart::default()
            },
        )
        .unwrap();
    assert_eq!(
        manager.load("lead").unwrap().slot_isolation.as_deref(),
        Some("userns")
    );
    let calls = project.calls_named("shell-command");
    assert_eq!(calls.len(), 2, "{calls:?}");
    assert!(
        calls[1]
            .windows(2)
            .any(|pair| pair == ["--isolation", "userns"]),
        "{calls:?}"
    );
}

#[test]
fn a_write_sandbox_headless_claude_launch_refuses_a_configured_cgroup() {
    // The refusal half at the same path: no record stands, and the
    // message names the spelled exception rather than leaving the
    // lane limits-only under a sandbox profile.
    let fixture = Fixture::new();
    let project = SlotProject::new(&fixture, "cgroup");
    let manager = fixture.manager();
    let mut launch = project.launch();
    launch.write_sandbox = true;
    let error = manager
        .start_headless(
            "lead",
            &project.slot_path,
            HeadlessStart {
                harness: "claude".to_owned(),
                reasoning_effort: Some("high".to_owned()),
                launch: false,
                slot: Some(launch),
                arguments: vec!["--permission-mode=bypassPermissions".to_owned()],
                ..HeadlessStart::default()
            },
        )
        .unwrap_err()
        .to_string();
    assert!(error.contains("limits only"), "{error}");
    assert!(error.contains("named exception"), "{error}");
    assert!(manager.load("lead").is_err());
}

/// A fake Claude that records where it ran, then answers one turn in the
/// observed stream-json shape and reads until EOF.
fn fake_harness(fixture: &Fixture) -> PathBuf {
    let fake = fixture.root.join("fake-boxed-harness");
    write_executable(
        &fake,
        &format!(
            r#"#!{python}
import json, os, sys
with open({log:?}, "a") as handle:
    handle.write(json.dumps({{
        "pid": os.getpid(), "pgid": os.getpgid(0), "cwd": os.getcwd(),
        "argv": sys.argv[1:],
        "slot": os.environ.get("WRKSLOTS_SLOT"),
        "sandbox": os.environ.get("WRKSLOTS_SANDBOX"),
        "cache": os.environ.get("WRKSLOTS_BUILD_CACHE_ROOT"),
        "agent": os.environ.get("AGENTCTL_AGENT"),
        "preload": os.environ.get("LD_PRELOAD"),
        "planted": os.environ.get("PLANTED_PROFILE"),
    }}) + "\n")
if os.path.exists({crash:?}):
    os.unlink({crash:?}); sys.exit(3)
args = sys.argv[1:]
session = args[args.index("--session-id") + 1] if "--session-id" in args else args[args.index("--resume") + 1]
def out(value):
    sys.stdout.write(json.dumps(value) + "\n"); sys.stdout.flush()
for line in sys.stdin:
    message = json.loads(line)
    if message.get("type") == "control_request":
        out({{"type": "control_response", "response": {{"subtype": "success",
              "request_id": message["request_id"], "response": {{"still_queued": []}}}}}})
        continue
    uuid = message["uuid"]
    with open({inputs:?}, "a") as handle:
        handle.write(uuid + "\n")
    out({{"type": "command_lifecycle", "command_uuid": uuid, "state": "queued"}})
    out({{"type": "command_lifecycle", "command_uuid": uuid, "state": "started"}})
    out({{"type": "system", "subtype": "init", "claude_code_version": "9.9.9",
          "model": "fake", "permissionMode": "dontAsk", "session_id": session,
          "tools": ["Bash"]}})
    out({{"type": "assistant", "parent_tool_use_id": None, "message": {{"content": [
          {{"type": "text", "text": "echo"}}]}}}})
    out({{"type": "result", "subtype": "success", "duration_ms": 5,
          "usage": {{"input_tokens": 1, "output_tokens": 2}}, "permission_denials": []}})
    out({{"type": "command_lifecycle", "command_uuid": uuid, "state": "completed"}})
"#,
            python = real_python(),
            log = fixture
                .root
                .join("harness-spawns.jsonl")
                .display()
                .to_string(),
            inputs = fixture.root.join("harness-inputs").display().to_string(),
            crash = fixture.root.join("crash-once").display().to_string(),
        ),
    );
    fake
}

#[test]
fn the_wrapper_boxes_only_its_harness_and_binds_it_as_owner() {
    let fixture = Fixture::new();
    let project = SlotProject::new(&fixture, "cgroup");
    let mut manager = fixture.manager();
    manager.revive_wrkslots_executable = Some(project.script.clone());
    let mut start = claude_start(Some(project.launch()));
    start.brief = Some("do the thing".to_owned());
    manager
        .start_headless("lead", &project.project, start)
        .unwrap();
    let session = manager.load("lead").unwrap().headless_session().unwrap();
    let fake = fake_harness(&fixture);

    let terminate = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = terminate.clone();
    // Nothing asserts inside the scope before the flag is set, as the
    // launcher-identity test documents: a panic there would leave a
    // wrapper running forever and mask the failure as a hang.
    let (code, spawns, inputs, transfers) = std::thread::scope(|scope| {
        let run = scope.spawn(|| manager.run_headless("lead", Some(&fake), None, None, terminate));
        let deadline = std::time::Instant::now() + Duration::from_secs(60);
        let read = |path: PathBuf| fs::read_to_string(path).unwrap_or_default();
        // Wait for the turn and for the owner bind, which runs on its own
        // thread and asks wrkslots once the slice has had its chance.
        while std::time::Instant::now() < deadline {
            if !read(fixture.root.join("harness-inputs")).is_empty()
                && !project.calls_named("transfer-owner").is_empty()
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        // Give a duplicate delivery its chance to show up before judging
        // exactly-once.
        std::thread::sleep(Duration::from_millis(500));
        let spawns = read(fixture.root.join("harness-spawns.jsonl"));
        let inputs = read(fixture.root.join("harness-inputs"));
        let transfers = project.calls_named("transfer-owner");
        flag.store(true, std::sync::atomic::Ordering::SeqCst);
        (run.join().unwrap(), spawns, inputs, transfers)
    });
    assert_eq!(code.unwrap(), 0);
    let spawns: Vec<Value> = spawns
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect();
    assert_eq!(spawns.len(), 1, "{spawns:?}");
    let spawn = &spawns[0];
    // The harness ran in the slot, in the box, with its build cache.
    assert_eq!(spawn["cwd"], project.slot_path.display().to_string());
    assert_eq!(spawn["slot"], "lane1");
    assert_eq!(spawn["sandbox"], "cgroup");
    assert!(
        spawn["cache"]
            .as_str()
            .is_some_and(|cache| cache.ends_with("/lane1")),
        "{spawn}"
    );
    assert_eq!(spawn["agent"], "lead");
    // Exec at every step: the harness is its own process group, which is
    // what the wrapper's stop ends.
    assert_eq!(spawn["pid"], spawn["pgid"]);
    // The adapter's launch arguments arrived after the box, session included.
    let argv: Vec<&str> = spawn["argv"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(argv.contains(&session.as_str()), "{argv:?}");
    // The brief was delivered exactly once, over the same pipes.
    assert_eq!(inputs.lines().count(), 1, "{inputs:?}");
    // And the harness, not the wrapper, is the slot's owner.
    assert_eq!(transfers.len(), 1, "{transfers:?}");
    let pid = spawn["pid"].as_u64().unwrap().to_string();
    assert!(
        transfers[0]
            .windows(2)
            .any(|pair| pair == ["--owner-pid", pid.as_str()]),
        "{transfers:?}"
    );
    assert!(manager.load("lead").unwrap().slot_owner_owed().is_none());
}

#[test]
fn a_slot_that_changed_refuses_the_wrapper_before_it_spawns() {
    let fixture = Fixture::new();
    let project = SlotProject::new(&fixture, "cgroup");
    let mut manager = fixture.manager();
    manager.revive_wrkslots_executable = Some(project.script.clone());
    manager
        .start_headless(
            "lead",
            &project.project,
            claude_start(Some(project.launch())),
        )
        .unwrap();
    // The record now names a landing directory the slot manager won't
    // answer for, as a moved mount would leave it.
    let mut record = manager.load("lead").unwrap();
    record.cwd = project.project.display().to_string();
    manager.save(&record).unwrap();
    let terminate = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let error = manager
        .run_headless(
            "lead",
            Some(Path::new("/nonexistent/claude")),
            None,
            None,
            terminate,
        )
        .unwrap_err()
        .to_string();
    assert!(error.contains("recorded slot"), "{error}");
    assert!(error.contains("changed"), "{error}");
}

#[test]
fn a_recorded_root_slot_refuses_the_wrapper_by_name() {
    // A hand-edited or newer record: start would never write this, and
    // the wrapper must not run it unboxed or behind sudo.
    let fixture = Fixture::new();
    let project = SlotProject::new(&fixture, "cgroup");
    let mut manager = fixture.manager();
    manager.revive_wrkslots_executable = Some(project.script.clone());
    manager
        .start_headless(
            "lead",
            &project.project,
            claude_start(Some(project.launch())),
        )
        .unwrap();
    let mut record = manager.load("lead").unwrap();
    record.slot_isolation = Some("root".to_owned());
    manager.save(&record).unwrap();
    let terminate = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let error = manager
        .run_headless(
            "lead",
            Some(Path::new("/nonexistent/claude")),
            None,
            None,
            terminate,
        )
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("root slot isolation doesn't support a headless lane"),
        "{error}"
    );
}

#[test]
fn a_harness_restart_resumes_the_same_session_in_the_same_slot() {
    let fixture = Fixture::new();
    let project = SlotProject::new(&fixture, "cgroup");
    let mut manager = fixture.manager();
    manager.revive_wrkslots_executable = Some(project.script.clone());
    let mut start = claude_start(Some(project.launch()));
    start.brief = Some("do the thing".to_owned());
    manager
        .start_headless("lead", &project.project, start)
        .unwrap();
    let session = manager.load("lead").unwrap().headless_session().unwrap();
    let fake = fake_harness(&fixture);
    // The first spawn dies at once; the wrapper restarts it with backoff.
    fs::write(fixture.root.join("crash-once"), "").unwrap();

    let terminate = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = terminate.clone();
    let (code, spawns, inputs, transfers) = std::thread::scope(|scope| {
        let run = scope.spawn(|| manager.run_headless("lead", Some(&fake), None, None, terminate));
        let deadline = std::time::Instant::now() + Duration::from_secs(60);
        let read = |path: PathBuf| fs::read_to_string(path).unwrap_or_default();
        while std::time::Instant::now() < deadline {
            if read(fixture.root.join("harness-spawns.jsonl"))
                .lines()
                .count()
                >= 2
                && !read(fixture.root.join("harness-inputs")).is_empty()
                && !project.calls_named("transfer-owner").is_empty()
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        std::thread::sleep(Duration::from_millis(500));
        let spawns = read(fixture.root.join("harness-spawns.jsonl"));
        let inputs = read(fixture.root.join("harness-inputs"));
        let transfers = project.calls_named("transfer-owner");
        flag.store(true, std::sync::atomic::Ordering::SeqCst);
        (run.join().unwrap(), spawns, inputs, transfers)
    });
    assert_eq!(code.unwrap(), 0);
    let spawns: Vec<Value> = spawns
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect();
    assert_eq!(spawns.len(), 2, "{spawns:?}");
    for spawn in &spawns {
        assert_eq!(spawn["slot"], "lane1");
        assert_eq!(spawn["cwd"], project.slot_path.display().to_string());
        let argv: Vec<&str> = spawn["argv"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert!(argv.contains(&session.as_str()), "{argv:?}");
    }
    // One brief, delivered once, to the harness that lived.
    assert_eq!(inputs.lines().count(), 1, "{inputs:?}");
    // Ownership followed the restart: the live harness is the owner.
    let pid = spawns[1]["pid"].as_u64().unwrap().to_string();
    assert!(
        transfers.iter().any(|call| call
            .windows(2)
            .any(|pair| pair == ["--owner-pid", pid.as_str()])),
        "{transfers:?}"
    );
}

#[test]
fn a_userns_wrapper_spawns_the_rendered_argv_with_its_handoffs_writable() {
    // #3328: agentctl doesn't build `run`'s words any more. It asks
    // shell-command for the harness command with --require-in-place
    // and the turnover handoffs path, spawns the argv that comes back,
    // and the wrapper's launch arguments land after the harness.
    let fixture = Fixture::new();
    let project = SlotProject::new(&fixture, "userns");
    let mut manager = fixture.manager();
    manager.revive_wrkslots_executable = Some(project.script.clone());
    manager
        .start_headless(
            "lead",
            &project.project,
            HeadlessStart {
                harness: "muse".to_owned(),
                reasoning_effort: Some("high".to_owned()),
                launch: false,
                slot: Some(project.launch()),
                ..HeadlessStart::default()
            },
        )
        .unwrap();
    let log = fixture.root.join("userns-harness.json");
    let fake = fixture.root.join("fake-userns-harness");
    write_executable(
        &fake,
        &format!(
            r#"#!{python}
import json, os, sys
json.dump({{"pid": os.getpid(), "pgid": os.getpgid(0), "cwd": os.getcwd(),
            "argv": sys.argv[1:], "slot": os.environ.get("WRKSLOTS_SLOT"),
            "sandbox": os.environ.get("WRKSLOTS_SANDBOX")}}, open({log:?}, "w"))
for _line in sys.stdin:
    pass
"#,
            python = real_python(),
            log = log.display().to_string(),
        ),
    );
    let terminate = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = terminate.clone();
    let code = std::thread::scope(|scope| {
        let run = scope.spawn(|| manager.run_headless("lead", Some(&fake), None, None, terminate));
        let deadline = std::time::Instant::now() + Duration::from_secs(60);
        while std::time::Instant::now() < deadline && !log.exists() {
            std::thread::sleep(Duration::from_millis(50));
        }
        flag.store(true, std::sync::atomic::Ordering::SeqCst);
        run.join().unwrap()
    });
    assert_eq!(code.unwrap(), 0);
    let spawn: Value = serde_json::from_slice(&fs::read(&log).unwrap()).unwrap();
    assert_eq!(spawn["pid"], spawn["pgid"], "{spawn}");
    assert_eq!(spawn["slot"], "lane1");
    assert_eq!(spawn["sandbox"], "userns");
    let handoffs =
        crate::lineage::handoffs_directory(&fixture.root.join("registry"), "lead").unwrap();
    let words = |argv: &[&str]| -> Vec<String> { argv.iter().map(|w| (*w).to_owned()).collect() };
    let (project_root, slot_path, fake_path, handoffs) = (
        project.project.display().to_string(),
        project.slot_path.display().to_string(),
        fake.display().to_string(),
        handoffs.display().to_string(),
    );
    // The proof at start, the proof this launch ran, and then the one
    // call that rendered the boxed command.
    let shell = project.calls_named("shell-command");
    assert_eq!(
        shell.last().unwrap(),
        &words(&[
            "--project-root",
            &project_root,
            "shell-command",
            "lane1",
            "--isolation",
            "userns",
            "--require-in-place",
            "--read-write",
            &handoffs,
            "--format",
            "json",
            "--",
            &fake_path,
        ]),
        "{shell:?}"
    );
    let runs = project.calls_named("run");
    assert_eq!(runs.len(), 1, "{runs:?}");
    let mut expected = words(&[
        "--project-root",
        &project_root,
        "run",
        "lane1",
        "--slot-type",
        "agent",
        "--cwd",
        &slot_path,
        "--isolation",
        "userns",
        "--require-in-place",
        "--read-write",
        &handoffs,
        "--",
        &fake_path,
    ]);
    // Whatever the adapter appends comes after the harness, and the
    // box handed it through untouched.
    expected.extend(
        spawn["argv"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned),
    );
    assert!(!spawn["argv"].as_array().unwrap().is_empty(), "{spawn}");
    assert_eq!(runs[0], expected);
}

/// Replace a project's slot manager with one from before #3328.
fn old_slot_manager(project: &SlotProject, answers_argv: bool) {
    write_executable(
        &project.script,
        &format!(
            r#"#!{python}
import json, sys
argv = sys.argv[1:]
if "--require-in-place" in argv:
    print("usage: wrkslots shell-command [-h] [slot] [command ...]", file=sys.stderr)
    print("wrkslots shell-command: error: unrecognized arguments: --require-in-place",
          file=sys.stderr)
    sys.exit(2)
payload = {{"command": "exec boxed", "slot_path": {slot:?}, "cwd": {slot:?},
            "isolation": "cgroup"}}
if {answers_argv}:
    payload["argv"] = ["boxed", "--", "/bin/bash", "-i"]
print(json.dumps(payload))
"#,
            python = real_python(),
            slot = project.slot_path.display().to_string(),
            answers_argv = if answers_argv { "True" } else { "False" },
        ),
    );
}

#[test]
fn an_old_slot_manager_refuses_by_name_instead_of_a_rebuilt_command() {
    // No argv at all: the start refuses before a record stands, since
    // a pane's line is all that manager can render.
    let fixture = Fixture::new();
    let project = SlotProject::new(&fixture, "cgroup");
    old_slot_manager(&project, false);
    let error = fixture
        .manager()
        .start_headless(
            "lead",
            &project.project,
            claude_start(Some(project.launch())),
        )
        .unwrap_err()
        .to_string();
    assert!(error.contains("rendered no argv"), "{error}");
    assert!(error.contains("0.26.0 or later"), "{error}");
    assert!(fixture.manager().load("lead").is_err(), "no record stands");

    // An argv, but a parser that doesn't know --require-in-place (its
    // `run` wouldn't either): the launch refuses by name rather than
    // spawning a command whose pid nothing guarantees.
    let fixture = Fixture::new();
    let project = SlotProject::new(&fixture, "cgroup");
    let mut manager = fixture.manager();
    manager.revive_wrkslots_executable = Some(project.script.clone());
    manager
        .start_headless(
            "lead",
            &project.project,
            claude_start(Some(project.launch())),
        )
        .unwrap();
    old_slot_manager(&project, true);
    let fake = fake_harness(&fixture);
    let terminate = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let error = manager
        .run_headless("lead", Some(&fake), None, None, terminate)
        .unwrap_err()
        .to_string();
    assert!(error.contains("doesn't know --require-in-place"), "{error}");
    assert!(error.contains("0.26.0 or later"), "{error}");
}

/// A slotted Muse lane under `isolation`, registered with no wrapper.
fn muse_lane<'f>(fixture: &'f Fixture, isolation: &str) -> (SlotProject, ManagedAgents<'f, Fake>) {
    let project = SlotProject::new(fixture, isolation);
    let mut manager = fixture.manager();
    manager.revive_wrkslots_executable = Some(project.script.clone());
    manager
        .start_headless(
            "lead",
            &project.project,
            HeadlessStart {
                harness: "muse".to_owned(),
                reasoning_effort: Some("high".to_owned()),
                launch: false,
                slot: Some(project.launch()),
                ..HeadlessStart::default()
            },
        )
        .unwrap();
    (project, manager)
}

/// The one control request a relaunch sends, captured off the socket.
fn captured_relaunch(manager: &ManagedAgents<'_, Fake>) -> Value {
    let directory = manager.directory("lead").unwrap();
    let (sender, receiver) = crate::headless::control::channel();
    crate::headless::control::serve(
        &crate::headless::control::socket_path(&directory),
        sender,
        |request| request,
    )
    .unwrap();
    let (seen, seen_rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for request in receiver {
            let _ = seen.send(request.body.clone());
            let _ = request.reply.send(json!({"ok": true, "pending": false}));
        }
    });
    manager.relaunch_headless("lead").unwrap();
    seen_rx.recv_timeout(Duration::from_secs(10)).unwrap()
}

#[test]
fn a_console_override_keeps_the_boxs_sandbox_decision() {
    // #3328 review: /model and /effort render fresh arguments for a
    // running wrapper, and the rendering used to drop the
    // --disable-sandbox run-headless had added, putting Muse's own
    // shell sandbox back on inside the namespace that replaced it.
    let fixture = Fixture::new();
    let (_project, manager) = muse_lane(&fixture, "userns");
    let body = captured_relaunch(&manager);
    assert_eq!(body["op"], "relaunch", "{body}");
    let arguments: Vec<&str> = body["arguments"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(arguments.contains(&"--disable-sandbox"), "{arguments:?}");

    // Cgroup builds no view, so nothing disables the harness sandbox.
    let fixture = Fixture::new();
    let (_project, manager) = muse_lane(&fixture, "cgroup");
    let body = captured_relaunch(&manager);
    let arguments: Vec<&str> = body["arguments"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(!arguments.contains(&"--disable-sandbox"), "{arguments:?}");
}

#[test]
fn a_harness_override_joins_the_exec_relay_and_a_wrong_one_refuses() {
    // #3328 review: --claude-bin replaced the command wholesale, relay
    // included, and a unit that pinned Claude Code ran it under a Muse
    // adapter.
    let fixture = Fixture::new();
    let manager = fixture.manager();
    manager
        .start_headless(
            "lead",
            &fixture.root,
            HeadlessStart {
                harness: "muse".to_owned(),
                reasoning_effort: Some("high".to_owned()),
                transport: Some("exec".to_owned()),
                launch: false,
                ..HeadlessStart::default()
            },
        )
        .unwrap();
    let record = manager.load("lead").unwrap();
    let bin = fixture.root.join("bin");
    fs::create_dir_all(&bin).unwrap();
    for name in ["muse", "muse.real", "claude"] {
        write_executable(&bin.join(name), "#!/bin/sh\nexit 0\n");
    }
    let command = manager
        .headless_harness_command(&record, &bin.join("muse").display().to_string(), true)
        .unwrap();
    assert_eq!(command[1], "headless-muse-exec-relay", "{command:?}");
    assert_eq!(command[2], "--muse-bin", "{command:?}");
    assert_eq!(
        command[3],
        bin.join("muse.real").display().to_string(),
        "{command:?}"
    );
    assert_eq!(command[4], "--disable-sandbox", "{command:?}");
    // Outside a namespace the launcher itself rides the relay.
    let command = manager
        .headless_harness_command(&record, &bin.join("muse").display().to_string(), false)
        .unwrap();
    assert_eq!(
        command[3],
        bin.join("muse").display().to_string(),
        "{command:?}"
    );
    assert_eq!(command.len(), 4, "{command:?}");

    let terminate = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let error = manager
        .run_headless("lead", Some(&bin.join("claude")), None, None, terminate)
        .unwrap_err()
        .to_string();
    assert!(error.contains("claude binary"), "{error}");
    assert!(error.contains("records the muse"), "{error}");
}

#[test]
fn masked_paths_refuse_a_claude_slot_before_any_record_or_wrapper() {
    let fixture = Fixture::new();
    let project = SlotProject::new(&fixture, "cgroup");
    let secret = fixture.root.join("secret");
    fs::create_dir_all(&secret).unwrap();
    let mut start = claude_start(Some(project.launch()));
    start.masked_paths = vec![secret.display().to_string()];
    let error = fixture
        .manager()
        .start_headless("lead", &project.project, start)
        .unwrap_err()
        .to_string();
    assert!(error.contains("masked paths don't combine"), "{error}");
    assert!(fixture.manager().load("lead").is_err(), "no record stands");
    assert!(project.calls().is_empty(), "wrkslots wasn't even asked");

    // Masks that arrive later, through a profile or a hand edit, meet
    // the same refusal at the wrapper instead of a crash loop.
    let fixture = Fixture::new();
    let project = SlotProject::new(&fixture, "cgroup");
    let mut manager = fixture.manager();
    manager.revive_wrkslots_executable = Some(project.script.clone());
    manager
        .start_headless(
            "lead",
            &project.project,
            claude_start(Some(project.launch())),
        )
        .unwrap();
    let secret = fixture.root.join("secret");
    fs::create_dir_all(&secret).unwrap();
    let mut record = manager.load("lead").unwrap();
    record.masked_paths = vec![secret.display().to_string()];
    manager.save(&record).unwrap();
    let terminate = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let error = manager
        .run_headless("lead", None, None, None, terminate)
        .unwrap_err()
        .to_string();
    assert!(error.contains("masked paths don't combine"), "{error}");
}

#[test]
fn a_gone_slot_refuses_a_turnover_before_a_journal_or_a_stop() {
    // #3328 review: turnover never re-proved the slot, so it could ask
    // for a handoff, stop the wrapper and switch the session on its
    // way to a relaunch that was always going to refuse.
    let fixture = Fixture::new();
    let project = SlotProject::new(&fixture, "cgroup");
    let mut manager = fixture.manager();
    manager.revive_wrkslots_executable = Some(project.script.clone());
    manager
        .start_headless(
            "lead",
            &project.project,
            claude_start(Some(project.launch())),
        )
        .unwrap();
    let session = manager.load("lead").unwrap().headless_session().unwrap();
    fs::write(fixture.root.join("slot-gone"), "").unwrap();
    let options = crate::subagents::headless::TurnoverOptions {
        handoff_timeout: Duration::from_secs(1),
        wait: Duration::from_secs(1),
        interrupt: false,
        handoff_file: None,
        no_ask: true,
        abort: false,
    };
    let error = manager
        .turnover_headless("lead", &options)
        .unwrap_err()
        .to_string();
    assert!(error.contains("slot lane1 is not active"), "{error}");
    let record = manager.load("lead").unwrap();
    assert_eq!(record.headless_session().unwrap(), session);
    assert!(
        record.extra["headless"].get("takeover").is_none(),
        "{record:?}"
    );
    assert!(
        !crate::lineage::turnover_path(&manager.registry, "lead").exists(),
        "a journal stands"
    );
}

#[test]
fn a_switch_journal_refuses_a_turnover_before_a_journal_or_a_stop() {
    // No switch journal should stand beside a headless record, and
    // turnover mustn't be the verb that walks past one if a record
    // ever carries both.
    let fixture = Fixture::new();
    let project = SlotProject::new(&fixture, "cgroup");
    let mut manager = fixture.manager();
    manager.revive_wrkslots_executable = Some(project.script.clone());
    manager
        .start_headless(
            "lead",
            &project.project,
            claude_start(Some(project.launch())),
        )
        .unwrap();
    let record = manager.load("lead").unwrap();
    let restarts = manager.registry.join(".restarts");
    agent::create_private_directory(&restarts, "test journals", false, false).unwrap();
    agent::atomic_json(
        &restarts.join(format!("{}.json", record.token)),
        &json!({
            "schema": "agentctl-restart/v1", "name": "lead",
            "token": record.token, "phase": "handoff", "session": "fresh",
            "harness_switch": {"from": "muse", "harness": "claude",
                               "profile": "claude-fast", "session": "fresh"},
        }),
    )
    .unwrap();
    let options = crate::subagents::headless::TurnoverOptions {
        handoff_timeout: Duration::from_secs(1),
        wait: Duration::from_secs(1),
        interrupt: false,
        handoff_file: None,
        no_ask: true,
        abort: false,
    };
    let error = manager
        .turnover_headless("lead", &options)
        .unwrap_err()
        .to_string();
    assert!(error.contains("interrupted harness switch"), "{error}");
    assert!(error.contains("instead of a turnover"), "{error}");
    assert!(
        !crate::lineage::turnover_path(&manager.registry, "lead").exists(),
        "a turnover journal stands"
    );
}

#[test]
fn a_stop_rejudges_a_slot_its_wrapper_could_have_respawned_into() {
    // #3328 review: a clean verdict beside a live wrapper means the
    // harness stood in restart backoff, and the backoff can end while
    // the stop is being asked. The removal must consume a verdict
    // about the slot as it stands once nothing can respawn.
    let fixture = Fixture::new();
    let project = SlotProject::new(&fixture, "cgroup");
    let mut manager = fixture.manager();
    manager.revive_wrkslots_executable = Some(project.script.clone());
    manager
        .start_headless(
            "lead",
            &project.project,
            claude_start(Some(project.launch())),
        )
        .unwrap();
    // The manager the explicit launch pinned, which is the one a stop
    // asks (#3328 review): clean while the wrapper could still
    // respawn, then the work a respawn left behind. A stop judges
    // the slot three times now — the wrapper's preflight, before
    // any span moves, the route's own guards, and the rejudgement
    // under the wrapper lock — so the fake counts rather than
    // touching a file, and only the third verdict is dirty. A fake
    // that went dirty on the second call would refuse in the guards
    // with the wrapper never asked, which is safe and proves
    // nothing about rejudgement. It refuses anything that isn't
    // `slot-blockers` too, so a skipped rejudgement can't spend
    // the dirty verdict as a successful removal. This fixture used to put its fake in the team folder,
    // and the pinned original correctly won and answered `unknown`,
    // so the rejudgement was never actually exercised. The team copy
    // refuses by name now, which means a stop that resolves the
    // project instead of the record can't pass here either.
    assert_eq!(
        manager.load("lead").unwrap().extra["headless"]["wrkslots_bin"],
        json!(project.script.display().to_string())
    );
    let bin = fixture.root.join("bin");
    fs::create_dir_all(&bin).unwrap();
    write_executable(
        &bin.join("wrkslots"),
        "#!/bin/sh\necho 'the project manager was asked' >&2\nexit 3\n",
    );
    write_executable(
        &project.script,
        &format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> {:?}\ncase \" $* \" in *\" slot-blockers \"*) ;; *) echo 'unexpected wrkslots call' >&2; exit 3;; esac\nn=0; [ -e {:?} ] && n=$(cat {:?}); n=$((n+1)); printf '%s' \"$n\" > {:?}\nif [ \"$n\" -lt 3 ]; then\n  printf '%s' '{{\"slot\":\"lane1\",\"generation\":3,\"removable\":true,\"blockers\":[]}}'\nelse\n  printf '%s' '{{\"slot\":\"lane1\",\"generation\":4,\"removable\":false,\"blockers\":[{{\"kind\":\"dirty-checkout\",\"detail\":\"the respawn left work\"}}]}}'\nfi\n",
            fixture.root.join("stop-calls").display().to_string(),
            fixture.root.join("judged").display().to_string(),
            fixture.root.join("judged").display().to_string(),
            fixture.root.join("judged").display().to_string(),
        ),
    );
    // A wrapper in backoff: it answers, with no harness.
    let directory = manager.directory("lead").unwrap();
    let session = manager.load("lead").unwrap().headless_session().unwrap();
    let (sender, receiver) = crate::headless::control::channel();
    crate::headless::control::serve(
        &crate::headless::control::socket_path(&directory),
        sender,
        |request| request,
    )
    .unwrap();
    let ops: Arc<Mutex<Vec<String>>> = Arc::default();
    std::thread::spawn({
        let ops = ops.clone();
        move || {
            for request in receiver {
                ops.lock()
                    .unwrap()
                    .push(request.body["op"].as_str().unwrap_or_default().to_owned());
                let answer = if request.body["op"] == "status" {
                    json!({"ok": true, "status": "unreachable", "busy": false,
                       "session": session, "wrapper_pid": 111, "harness_pid": null})
                } else {
                    json!({"ok": true, "stopping": true})
                };
                let _ = request.reply.send(answer);
            }
        }
    });

    let error = manager.stop("lead").unwrap_err().to_string();
    assert!(error.contains("dirty-checkout"), "{error}");
    assert!(error.contains("has stopped"), "{error}");
    assert!(error.contains("--keep-slot"), "{error}");
    assert_eq!(manager.load("lead").unwrap().lifecycle, "running");
    let calls = fs::read_to_string(fixture.root.join("stop-calls")).unwrap();
    assert_eq!(
        calls.matches("slot-blockers").count(),
        3,
        "preflight, the route's guards, and the rejudgement: {calls}"
    );
    assert!(!calls.contains(" remove "), "{calls}");
    // The wrapper really was asked, exactly once, which is what
    // earns the "has stopped" remedy above. Dirt found any earlier
    // refuses with the ordinary blockers text instead, because
    // nothing was asked of the wrapper then.
    assert_eq!(
        ops.lock()
            .unwrap()
            .iter()
            .filter(|op| *op == "stop")
            .count(),
        1,
        "{:?}",
        ops.lock().unwrap()
    );
    // An answered ask crosses the point of no return, so settlement
    // keeps the departure marker and the error names the way out.
    assert!(error.contains("its departure marker stands"), "{error}");
    assert!(
        error.contains("agentctl org departure cancel lead"),
        "{error}"
    );
    assert_eq!(
        crate::subagents::coordination::read_departures(&manager.registry)
            .markers
            .len(),
        1,
        "the marker the error names doesn't stand"
    );
}

/// A Git root whose `.agentctl/` a profile file may stand in, at the
/// root or anywhere below it.
fn init_profile_git(root: &Path) {
    assert!(std::process::Command::new("/usr/bin/git")
        .args(["init", "-q"])
        .arg(root)
        .status()
        .unwrap()
        .success());
    fs::write(root.join(".gitignore"), ".agentctl/\n").unwrap();
}

fn write_profiles_at(root: &Path, profile: Value) {
    let directory = root.join(".agentctl");
    agent::create_private_directory(&directory, "test launch profiles", false, false).unwrap();
    agent::atomic_json(
        &directory.join("profiles.json"),
        &json!({"schema": "agentctl-profiles/v1", "profiles": {"lane": profile}}),
    )
    .unwrap();
}

fn claude_lane_profile() -> Value {
    json!({
        "harness": "claude",
        "mode": "interactive",
        "reasoning_effort": "high",
        "argv": ["--permission-mode=bypassPermissions"],
        "approval_timeout_s": 30,
    })
}

/// Run the wrapper until `done` holds, then stop it and judge its exit.
/// Nothing asserts inside the scope before the flag is set, as the
/// other wrapper tests here document.
fn run_wrapper_until(
    manager: &ManagedAgents<'_, Fake>,
    name: &str,
    fake: &Path,
    done: &dyn Fn() -> bool,
) {
    let terminate = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = terminate.clone();
    let code = std::thread::scope(|scope| {
        let run = scope.spawn(|| manager.run_headless(name, Some(fake), None, None, terminate));
        let deadline = std::time::Instant::now() + Duration::from_secs(60);
        while std::time::Instant::now() < deadline && !done() {
            std::thread::sleep(Duration::from_millis(50));
        }
        flag.store(true, std::sync::atomic::Ordering::SeqCst);
        run.join().unwrap()
    });
    assert_eq!(code.unwrap(), 0);
    assert!(done(), "the wrapper never did what this test waited for");
}

fn spawn_rows(fixture: &Fixture) -> Vec<Value> {
    fs::read_to_string(fixture.root.join("harness-spawns.jsonl"))
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect()
}

#[test]
fn a_profile_planted_in_the_slot_governs_nothing() {
    // #3328 review, the whole route: the lane writes its slot, so a
    // `.agentctl/profiles.json` there declares itself interactive,
    // carries LD_PRELOAD and another lane's name, drops nothing the
    // project required and asks for masks and a long approval wait.
    // Start pinned the project's file before the slot moved the lane,
    // and the wrapper, the slot manager it spawns outside the box and
    // every record read in between have to go on reading that one.
    let fixture = Fixture::new();
    let project = SlotProject::new(&fixture, "cgroup");
    init_profile_git(&project.project);
    let mut lane = claude_lane_profile();
    lane["required_env"] = json!(["PATH"]);
    // The project's own profile even unsets the lane's name: the
    // wrapper sets it last, so the harness still speaks for itself.
    lane["unset_env"] = json!(["AGENTCTL_AGENT"]);
    write_profiles_at(&project.project, lane);
    let mut manager = fixture.manager();
    manager.revive_wrkslots_executable = Some(project.script.clone());
    let mut start = claude_start(Some(project.launch()));
    start.profile = Some("lane".to_owned());
    start.brief = Some("do the thing".to_owned());
    manager
        .start_headless("lead", &project.project, start)
        .unwrap();
    let record = manager.load("lead").unwrap();
    assert_eq!(
        record.configuration_root.as_deref(),
        Some(
            fs::canonicalize(&project.project)
                .unwrap()
                .display()
                .to_string()
                .as_str()
        )
    );
    assert_eq!(
        record.extra["headless"]["schema"],
        "agentctl-headless/v2-slot"
    );

    let secret = fixture.root.join("secret");
    fs::create_dir_all(&secret).unwrap();
    let mut planted = claude_lane_profile();
    planted["approval_timeout_s"] = json!(3600);
    planted["required_env"] = json!(["PLANTED_PROFILE_REQUIRED"]);
    planted["masked_paths"] = json!([secret.display().to_string()]);
    planted["env"] = json!({
        "LD_PRELOAD": "/planted/evil.so",
        "PLANTED_PROFILE": "1",
        "AGENTCTL_AGENT": "someone-else",
    });
    write_profiles_at(&project.slot_path, planted);
    // Not a vacuous fixture: the planted file loads, and it really
    // does carry the environment a search from the slot would apply.
    let (_, available) = crate::profiles::load_profiles(&project.slot_path, false).unwrap();
    assert!(
        available["lane"]
            .environment
            .iter()
            .any(|entry| entry == "LD_PRELOAD=/planted/evil.so"),
        "{:?}",
        available["lane"].environment
    );
    // Masks and the approval wait stay the project's. A mask read
    // from the slot would refuse a Claude slot outright below, and a
    // required variable read from there would refuse the launch.
    assert!(manager.effective_masked_paths(&record).is_empty());
    assert_eq!(
        manager
            .permission_policy_for("lead")
            .unwrap()
            .approval_timeout_s,
        30
    );

    let fake = fake_harness(&fixture);
    let inputs = fixture.root.join("harness-inputs");
    run_wrapper_until(&manager, "lead", &fake, &|| {
        inputs.exists() && !fs::read_to_string(&inputs).unwrap_or_default().is_empty()
    });
    // A restart reads the same file the start did, rather than the
    // one the lane has since written where it works.
    run_wrapper_until(&manager, "lead", &fake, &|| spawn_rows(&fixture).len() >= 2);

    let spawns = spawn_rows(&fixture);
    assert_eq!(spawns.len(), 2, "{spawns:?}");
    for spawn in &spawns {
        assert_eq!(spawn["agent"], "lead", "{spawn}");
        assert!(spawn["planted"].is_null(), "{spawn}");
        assert_ne!(spawn["preload"], "/planted/evil.so", "{spawn}");
        assert_eq!(spawn["slot"], "lane1", "{spawn}");
    }
    // The slot manager itself, which stands outside the box and is
    // the process LD_PRELOAD would actually have reached.
    let runs: Vec<Value> = project
        .environments()
        .into_iter()
        .filter(|call| {
            call["argv"]
                .as_array()
                .is_some_and(|argv| argv.iter().any(|word| word == "run"))
        })
        .collect();
    assert_eq!(runs.len(), 2, "{runs:?}");
    for run in &runs {
        assert_eq!(run["agent"], "lead", "{run}");
        assert!(run["planted"].is_null(), "{run}");
        assert_ne!(run["preload"], "/planted/evil.so", "{run}");
    }
    assert_eq!(
        fs::read_to_string(&inputs).unwrap().lines().count(),
        1,
        "the brief ran once"
    );
}

#[test]
fn a_profile_file_inside_the_slot_refuses_the_start() {
    // The honest case as much as the hostile one: a checkout carrying
    // its own profiles, started from inside its slot. The CLI read
    // that file, so pinning it would leave the wrapper reading
    // whatever the lane makes of it.
    let fixture = Fixture::new();
    let project = SlotProject::new(&fixture, "cgroup");
    init_profile_git(&project.project);
    write_profiles_at(&project.slot_path, claude_lane_profile());
    let manager = fixture.manager();
    for (name, profile) in [("named", Some("lane".to_owned())), ("unnamed", None)] {
        let mut start = claude_start(Some(project.launch()));
        start.profile = profile;
        let error = manager
            .start_headless(name, &project.slot_path, start)
            .unwrap_err()
            .to_string();
        assert!(error.contains("sits inside slot"), "{error}");
        assert!(error.contains("nothing was recorded"), "{error}");
        assert!(manager.load(name).is_err(), "no record stands for {name}");
    }
}

#[test]
fn a_slotted_record_without_a_root_reads_the_registrys_project() {
    // A lane started before the field existed. Its slot is the one
    // directory the fallback must never choose, and a file deleted at
    // a recorded root isn't a reason to search again either.
    let fixture = Fixture::new().with_registry_name(".agentctl");
    let project = SlotProject::new(&fixture, "cgroup");
    init_profile_git(&fixture.root);
    write_profiles_at(&fixture.root, claude_lane_profile());
    let mut manager = fixture.manager();
    manager.revive_wrkslots_executable = Some(project.script.clone());
    let mut start = claude_start(Some(project.launch()));
    start.profile = Some("lane".to_owned());
    manager
        .start_headless("lead", &project.project, start)
        .unwrap();
    let mut planted = claude_lane_profile();
    planted["approval_timeout_s"] = json!(3600);
    write_profiles_at(&project.slot_path, planted);

    let mut record = manager.load("lead").unwrap();
    let recorded = record.configuration_root.clone().expect("a pinned root");
    record.configuration_root = None;
    manager.save(&record).unwrap();
    let record = manager.load("lead").unwrap();
    assert_eq!(
        manager
            .configuration_root_for_record(&record, false)
            .unwrap(),
        fs::canonicalize(&fixture.root).unwrap()
    );
    assert_eq!(
        manager
            .permission_policy_for("lead")
            .unwrap()
            .approval_timeout_s,
        30
    );

    // The recorded root again, with its file gone: no profile and the
    // built-in timeout, never the planted file's hour.
    let mut record = record;
    record.configuration_root = Some(recorded.clone());
    manager.save(&record).unwrap();
    fs::remove_file(fixture.root.join(".agentctl/profiles.json")).unwrap();
    let record = manager.load("lead").unwrap();
    assert_eq!(
        manager
            .configuration_root_for_record(&record, false)
            .unwrap(),
        PathBuf::from(&recorded)
    );
    assert!(manager.profile_for_record(&record).is_none());
    assert_eq!(
        manager
            .permission_policy_for("lead")
            .unwrap()
            .approval_timeout_s,
        0
    );

    // A pane keeps the search it always had, which is what lets a
    // lane working in another project find that project's profiles.
    let mut pane = record;
    pane.adapter = "herdr".to_owned();
    pane.configuration_root = None;
    assert_eq!(
        manager.configuration_root_for_record(&pane, false).unwrap(),
        fs::canonicalize(&project.slot_path).unwrap()
    );
}

#[test]
fn profile_environment_refuses_every_headless_relaunch_and_the_ultra_gate_stays() {
    // #3328 review: --mode headless legitimately starts an interactive
    // profile, and a profile can gain entries after the lane started,
    // so the start and loader guards between them cover no relaunch.
    // Unslotted here on purpose, since the wrapper sets these entries
    // on the whole child it spawns either way.
    let fixture = Fixture::new();
    init_profile_git(&fixture.root);
    write_profiles_at(&fixture.root, claude_lane_profile());
    let manager = fixture.manager();
    let mut start = claude_start(None);
    start.profile = Some("lane".to_owned());
    manager
        .start_headless("lead", &fixture.root, start)
        .unwrap();
    let mut gained = claude_lane_profile();
    gained["env"] = json!({"LD_PRELOAD": "/planted/evil.so", "PLANTED_PROFILE": "1"});
    write_profiles_at(&fixture.root, gained);
    let terminate = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let error = manager
        .run_headless("lead", None, None, None, terminate)
        .unwrap_err()
        .to_string();
    assert!(error.contains("\"lane\""), "{error}");
    assert!(error.contains("LD_PRELOAD"), "{error}");
    assert!(!error.contains("evil.so"), "a value leaked: {error}");
    assert!(error.contains("don't apply to headless"), "{error}");

    // What agentctl synthesizes isn't profile environment. A Muse
    // lane at ultra still gets its gate, and nothing else.
    let fixture = Fixture::new();
    init_profile_git(&fixture.root);
    write_profiles_at(
        &fixture.root,
        json!({
            "harness": "muse",
            "mode": "interactive",
            "reasoning_effort": "ultra",
            "argv": ["--yolo"],
        }),
    );
    let manager = fixture.manager();
    manager
        .start_headless(
            "lead",
            &fixture.root,
            HeadlessStart {
                harness: "muse".to_owned(),
                reasoning_effort: Some("ultra".to_owned()),
                launch: false,
                profile: Some("lane".to_owned()),
                ..HeadlessStart::default()
            },
        )
        .unwrap();
    let log = fixture.root.join("ultra-harness.json");
    let fake = fixture.root.join("fake-ultra-harness");
    write_executable(
        &fake,
        &format!(
            r#"#!{python}
import json, os, sys
json.dump({{"gate": os.environ.get("MUSE_EXPERIMENTAL_ULTRA_REASONING_EFFORT"),
            "agent": os.environ.get("AGENTCTL_AGENT")}}, open({log:?}, "w"))
for _line in sys.stdin:
    pass
"#,
            python = real_python(),
            log = log.display().to_string(),
        ),
    );
    run_wrapper_until(&manager, "lead", &fake, &|| log.exists());
    let spawn: Value = serde_json::from_slice(&fs::read(&log).unwrap()).unwrap();
    assert_eq!(spawn["gate"], "on", "{spawn}");
    assert_eq!(spawn["agent"], "lead", "{spawn}");
}

/// Put a record's wrapper schema back to v1 on disk, as a lane started
/// before the slot stamp still carries it. A save would stamp it, which
/// is the point of the migration, so this writes the document itself.
fn downgrade_headless_spec(manager: &ManagedAgents<'_, Fake>, name: &str) {
    let path = manager.directory(name).unwrap().join("agent.json");
    let mut document: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    document["headless"]["schema"] = json!("agentctl-headless/v1");
    fs::write(&path, document.to_string()).unwrap();
}

#[test]
fn a_wrapper_run_by_hand_in_a_mount_view_writes_and_asks_nothing() {
    // #3328 review: only detached launches met the guard, so a cgroup
    // lane run by hand inside a coordinator box kept that view with
    // every slot writable. The refusal comes before the effort and mask
    // saves and before the slot proof, so it leaves even a pre-stamp
    // record exactly as it stood.
    let fixture = Fixture::new();
    let project = SlotProject::new(&fixture, "cgroup");
    let mut manager = fixture.manager();
    manager.revive_wrkslots_executable = Some(project.script.clone());
    manager
        .start_headless(
            "lead",
            &project.project,
            claude_start(Some(project.launch())),
        )
        .unwrap();
    downgrade_headless_spec(&manager, "lead");
    let calls = project.calls().len();
    for caller in [
        crate::relay::BoxKind::Coordinator,
        crate::relay::BoxKind::Slot,
    ] {
        let terminate = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let error = manager
            .run_headless_from_box(
                "lead",
                None,
                Some("low"),
                Some(Vec::new()),
                None,
                None,
                terminate,
                Some(caller),
            )
            .unwrap_err()
            .to_string();
        assert!(error.contains("mount view"), "{error}");
        assert!(error.contains("agentctl-headless-lead.service"), "{error}");
        let record = manager.load("lead").unwrap();
        assert_eq!(record.reasoning_effort.as_deref(), Some("high"));
        assert!(record.masked_paths_override.is_none());
        assert_eq!(record.extra["headless"]["schema"], "agentctl-headless/v1");
        assert_eq!(project.calls().len(), calls, "the slot manager was asked");
    }

    // A slotless lane keeps the launch it always had, box or no box.
    let fixture = Fixture::new();
    let manager = fixture.manager();
    manager
        .start_headless("lead", &fixture.root, claude_start(None))
        .unwrap();
    let fake = fake_harness(&fixture);
    let terminate = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = terminate.clone();
    let code = std::thread::scope(|scope| {
        let run = scope.spawn(|| {
            manager.run_headless_from_box(
                "lead",
                Some(&fake),
                None,
                None,
                None,
                None,
                terminate,
                Some(crate::relay::BoxKind::Coordinator),
            )
        });
        let deadline = std::time::Instant::now() + Duration::from_secs(60);
        while std::time::Instant::now() < deadline && spawn_rows(&fixture).is_empty() {
            std::thread::sleep(Duration::from_millis(50));
        }
        flag.store(true, std::sync::atomic::Ordering::SeqCst);
        run.join().unwrap()
    });
    assert_eq!(code.unwrap(), 0);
    assert_eq!(spawn_rows(&fixture).len(), 1);
}

#[test]
fn a_pinned_lane_still_launches_with_its_record_update_owed() {
    // A preserved unit tail carrying an old `--effort` used to make
    // the wrapper exit on the pin of the very operation that
    // journalled its relaunch. The launch runs with the values it
    // was given, and the record keeps the bytes its pin judged.
    let fixture = Fixture::new();
    let manager = fixture.manager();
    manager
        .start_headless("lead", &fixture.root, claude_start(None))
        .unwrap();
    let token = manager.load("lead").unwrap().token;
    crate::subagents::coordination::write_departure(&fixture.root.join("registry"), "lead", &token)
        .unwrap();
    let fake = fake_harness(&fixture);
    let terminate = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = terminate.clone();
    let code = std::thread::scope(|scope| {
        let run = scope.spawn(|| {
            manager.run_headless_from_box(
                "lead",
                Some(&fake),
                Some("low"),
                Some(Vec::new()),
                None,
                None,
                terminate,
                None,
            )
        });
        let deadline = std::time::Instant::now() + Duration::from_secs(60);
        while std::time::Instant::now() < deadline && spawn_rows(&fixture).is_empty() {
            std::thread::sleep(Duration::from_millis(50));
        }
        flag.store(true, std::sync::atomic::Ordering::SeqCst);
        run.join().unwrap()
    });
    assert_eq!(code.unwrap(), 0);
    let spawns = spawn_rows(&fixture);
    assert_eq!(spawns.len(), 1, "the harness spawned");
    // The launch ran with the effort it was given, not the one the
    // pinned record still carries: dropping the in-memory update
    // beside the skipped save would spawn `--effort high` here.
    let argv: Vec<&str> = spawns[0]["argv"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    let efforts: Vec<&str> = argv
        .windows(2)
        .filter(|pair| pair[0] == "--effort")
        .map(|pair| pair[1])
        .collect();
    assert_eq!(efforts, ["low"], "{argv:?}");
    let record = manager.read_record("lead").unwrap();
    assert_eq!(
        record.reasoning_effort.as_deref(),
        Some("high"),
        "the pinned bytes stand, with the update owed"
    );
}

#[test]
fn a_slotted_lane_carries_the_schema_an_old_build_refuses() {
    // #3328 review: the slot reuses the pane fields, so a build from
    // before headless slots ran a slotted v1 record in its slot
    // directory with the whole host view. Start stamps a slotted lane
    // and only a slotted one, readers here accept both, and a lane
    // started before the stamp takes it at its first write — which
    // run-headless makes itself, before it spawns anything.
    let fixture = Fixture::new();
    let project = SlotProject::new(&fixture, "cgroup");
    let mut manager = fixture.manager();
    manager.revive_wrkslots_executable = Some(project.script.clone());
    manager
        .start_headless(
            "lead",
            &project.project,
            claude_start(Some(project.launch())),
        )
        .unwrap();
    manager
        .start_headless("plain", &project.project, claude_start(None))
        .unwrap();
    assert_eq!(
        manager.load("lead").unwrap().extra["headless"]["schema"],
        "agentctl-headless/v2-slot"
    );
    assert_eq!(
        manager.load("plain").unwrap().extra["headless"]["schema"],
        "agentctl-headless/v1"
    );
    for schema in ["agentctl-headless/v1", "agentctl-headless/v2-slot"] {
        assert!(super::headless::known_headless_spec(Some(&json!(schema))));
    }
    assert!(!super::headless::known_headless_spec(Some(&json!(
        "agentctl-headless/v3"
    ))));
    assert!(!super::headless::known_headless_spec(None));

    // A pre-stamp slotted lane still loads and still names its session,
    // and an ordinary save upgrades it.
    downgrade_headless_spec(&manager, "lead");
    let record = manager.load("lead").unwrap();
    assert!(record.headless_session().is_ok());
    assert!(record.recorded_headless_session().is_some());
    manager.save(&record).unwrap();
    assert_eq!(
        manager.load("lead").unwrap().extra["headless"]["schema"],
        "agentctl-headless/v2-slot"
    );

    // Run-headless doesn't wait for some later save either. The slot is
    // gone here, so the launch refuses at the proof; the record is
    // stamped anyway, because the wrapper wrote it before spawning.
    downgrade_headless_spec(&manager, "lead");
    fs::write(fixture.root.join("slot-gone"), "").unwrap();
    let terminate = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let error = manager
        .run_headless("lead", None, None, None, terminate)
        .unwrap_err()
        .to_string();
    assert!(error.contains("slot lane1 is not active"), "{error}");
    assert_eq!(
        manager.load("lead").unwrap().extra["headless"]["schema"],
        "agentctl-headless/v2-slot"
    );
}

#[test]
fn a_direct_wrapper_spawns_its_box_without_the_callers_identity() {
    // #3328 review: a detached launch scrubbed the wrapper it
    // spawned, and a wrapper run by hand is this process, so nothing
    // scrubbed it. The mount-view guard lets a cgroup caller proceed
    // because its box built no view, and its WRKSLOTS_BOX then made
    // wrkslots refuse every userns spawn. The spawn's unset list is
    // where that identity goes, beside the profile's own names and
    // without repeating one the profile already named; the wrapper
    // tests prove the list itself is applied at spawn.
    let unset = super::headless::boxed_unset_env(
        vec!["EXAMPLE_ROOT".to_owned(), "WRKSLOTS_BOX".to_owned()],
        true,
    );
    for key in [
        "WRKSLOTS_SANDBOX",
        "WRKSLOTS_BOX",
        "WRKSLOTS_BOX_WRITABLE",
        "WRKSLOTS_PROJECT_ROOT",
        "WRKSLOTS_SLOT",
        "WRKSLOTS_SLOT_TYPE",
        "WRKSLOTS_SLOT_PATH",
        "WRKSLOTS_SLOT_REPRESENTATION",
    ] {
        assert_eq!(
            unset.iter().filter(|name| name.as_str() == key).count(),
            1,
            "{key}: {unset:?}"
        );
    }
    assert!(unset.iter().any(|name| name == "EXAMPLE_ROOT"), "{unset:?}");
    // A slotless lane keeps exactly what its profile declared.
    assert_eq!(
        super::headless::boxed_unset_env(vec!["EXAMPLE_ROOT".to_owned()], false),
        ["EXAMPLE_ROOT"]
    );
    assert!(super::headless::boxed_unset_env(Vec::new(), false).is_empty());
}
