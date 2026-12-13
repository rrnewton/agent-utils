//! Real-binary smoke for opt-in `--pid-namespaces`, unboxed.
//!
//! The default-off leg always runs. The namespaced legs need unprivileged
//! user namespaces, which some hosts deny: there the run must refuse loudly
//! before any step starts (asserted), and only then does this test skip the
//! in-namespace assertions, saying so.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Run the built binary once; return (exit code, stdout+stderr, journal).
fn run(
    dir: &Path,
    name: &str,
    document: &serde_json::Value,
    extra: &[&str],
) -> (Option<i32>, String, String) {
    run_with_env(dir, name, document, extra, &[])
}

fn run_with_env(
    dir: &Path,
    name: &str,
    document: &serde_json::Value,
    extra: &[&str],
    env: &[(&str, &str)],
) -> (Option<i32>, String, String) {
    let dag = dir.join(format!("{name}.json"));
    std::fs::write(&dag, serde_json::to_vec(document).unwrap()).unwrap();
    let logs = dir.join(format!("{name}-logs"));
    let mut command = Command::new(env!("CARGO_BIN_EXE_dagrun"));
    command
        .args([
            "run",
            "--dag",
            dag.to_str().unwrap(),
            "--unsafe-no-cgroups",
            "--no-profile",
            "--no-profile-feedback",
        ])
        .args(extra)
        .env("DAGRUN_LOG_DIR", &logs);
    // The cargo-test process may itself be a delegated validation child;
    // each run here is a fresh top-level run with its own journal.
    for name in [
        "DAGRUN_OUTER_RUN",
        "DAGRUN_DELEGATED_CGROUP",
        "DAGRUN_DELEGATED_UNBOXED",
        "DAGRUN_IN_SCOPE",
        "DAGRUN_SCOPE_UNIT",
        "DAGRUN_DIRECT_CGROUP",
        "DAGRUN_FORCE_SCOPE_ATTEMPT",
        "DAGRUN_EXPECTED_OUTER_MEMORY_MAX_BYTES",
        "DAGRUN_EXPECTED_OUTER_CPU_COUNT",
        "DAGRUN_NO_STEP_LOGS",
    ] {
        command.env_remove(name);
    }
    for (key, value) in env {
        command.env(key, value);
    }
    let output = command.output().expect("failed to spawn dagrun");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let journal = std::fs::read_to_string(logs.join("journal.jsonl")).unwrap_or_default();
    (output.status.code(), text, journal)
}

fn field<'a>(text: &'a str, key: &str) -> &'a str {
    text.split_whitespace()
        .find_map(|part| part.strip_prefix(key))
        .unwrap_or_else(|| panic!("no {key} in {text:?}"))
}

fn fixture() -> PathBuf {
    let dir = std::env::temp_dir().join(format!("dagrun_pid_ns_smoke_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn pid_namespaces_default_off_then_namespaced_with_reported_opt_out() {
    let dir = fixture();

    // Default off: no console line, and the journal says so explicitly.
    let plain = serde_json::json!({"steps": [
        {"group": "g", "job": "plain", "cmd": "true", "timeout": 60,
         "pid_namespace_opt_out_reason": "unused without the flag"}
    ]});
    let (code, text, journal) = run(&dir, "plain", &plain, &[]);
    assert_eq!(code, Some(0), "{text}");
    assert!(!text.contains("[scheduler] pid namespaces:"), "{text}");
    assert!(journal.contains(r#""pid_namespaces":"false""#), "{journal}");
    assert!(
        journal.contains(r#""pid_namespace":"host-default""#),
        "{journal}"
    );

    // Namespaced: the step proves its own namespace from inside, the
    // opt-out runs on the host, and both are named on the console.
    let ns_file = dir.join("ns.txt");
    let host_file = dir.join("host.txt");
    let document = serde_json::json!({"steps": [
        {"group": "g", "job": "ns", "timeout": 60, "cmd": format!(
            "read -r self _ < /proc/self/stat; test -d /proc/1 && \
             printf 'pid=%s ppid=%s proc=%s\\n' \"$$\" \"$PPID\" \"$self\" > {}",
            ns_file.display()
        )},
        {"group": "g", "job": "host", "timeout": 60,
         "cmd": format!("printf 'host\\n' > {}", host_file.display()),
         "pid_namespace_opt_out_reason": "needs host pids"}
    ]});
    let (code, text, journal) = run(&dir, "ns", &document, &["--pid-namespaces"]);
    if text.contains("pid namespaces are unavailable") {
        // The refusal is the contract on such a host: hard fail, no step.
        assert_eq!(code, Some(1), "{text}");
        assert!(
            text.contains("no step was started and the run was not degraded to host processes"),
            "{text}"
        );
        assert!(!ns_file.exists() && !host_file.exists(), "{text}");
        eprintln!("SKIP pid_namespace_smoke in-namespace legs: namespaces unavailable here");
        let _ = std::fs::remove_dir_all(&dir);
        return;
    }
    assert_eq!(code, Some(0), "{text}");
    assert!(
        text.contains(
            "[scheduler] pid namespaces: 1 step(s) namespaced; \
             opt-outs: g.host (needs host pids)"
        ),
        "{text}"
    );
    let proof = std::fs::read_to_string(&ns_file).unwrap();
    assert_ne!(field(&proof, "pid="), "1", "{proof}");
    assert_eq!(field(&proof, "ppid="), "1", "{proof}");
    assert_eq!(field(&proof, "proc="), field(&proof, "pid="), "{proof}");
    assert!(host_file.exists(), "{text}");
    assert!(journal.contains(r#""pid_namespaces":"true""#), "{journal}");
    assert!(
        journal.contains(r#""pid_namespace":"namespace""#),
        "{journal}"
    );
    assert!(
        journal.contains(r#""pid_namespace":"host-opt-out""#),
        "{journal}"
    );
    assert!(
        journal.contains(r#""pid_namespace_opt_out_reason":"needs host pids""#),
        "{journal}"
    );

    // BASH_ENV is sourced only by the inner bash: appending its parent
    // would leave a host line first if the outer bash sourced it too.
    let startup = dir.join("startup.sh");
    let sourced = dir.join("sourced.txt");
    std::fs::write(
        &startup,
        format!("printf 'ppid=%s\\n' \"$PPID\" >> {}\n", sourced.display()),
    )
    .unwrap();
    let held = serde_json::json!({"steps": [
        {"group": "g", "job": "held", "cmd": "true", "timeout": 60,
         "env": {"BASH_ENV": startup.to_str().unwrap()}}
    ]});
    let (code, text, _journal) = run(&dir, "held", &held, &["--pid-namespaces"]);
    assert_eq!(code, Some(0), "{text}");
    assert_eq!(std::fs::read_to_string(&sourced).unwrap(), "ppid=1\n");

    // Ambient startup can neither fail (`exit 42`) nor spoof the probe
    // (token + `exit 0`); the marker staying absent proves the pass was
    // the payload's own. The step overrides BASH_ENV empty, so only a
    // contaminated probe could run it.
    let ambient_marker = dir.join("ambient-ran");
    for (name, tail) in [
        ("ambient42", "exit 42"),
        ("ambient-spoof", "echo DAGRUN_PID_NAMESPACE_OK; exit 0"),
    ] {
        let startup = dir.join(format!("{name}.sh"));
        std::fs::write(
            &startup,
            format!("printf x >> {}; {tail}\n", ambient_marker.display()),
        )
        .unwrap();
        let doc = serde_json::json!({"steps": [
            {"group": "g", "job": "a", "cmd": "true", "timeout": 60,
             "env": {"BASH_ENV": ""}}
        ]});
        let (code, text, _) = run_with_env(
            &dir,
            name,
            &doc,
            &["--pid-namespaces"],
            &[
                ("BASH_ENV", startup.to_str().unwrap()),
                ("SHELLOPTS", "xtrace"),
                ("LD_PRELOAD", "/nonexistent-dagrun-2922.so"),
            ],
        );
        assert_eq!(code, Some(0), "{name}: {text}");
        assert!(
            !ambient_marker.exists(),
            "ambient BASH_ENV reached the probe"
        );
    }

    // The hostile step-environment classes an empty outer environment
    // closes by construction: a PATH bash shim, SHELLOPTS=xtrace with a
    // command-substitution PS4, an exported BASH_FUNC_exec%% (which used
    // to replace the wrapper exec and still report PASS), and LD_PRELOAD.
    // Every step must really run, inside, with its environment intact.
    let shim_dir = dir.join("shim");
    std::fs::create_dir_all(&shim_dir).unwrap();
    let shim_ran = dir.join("shim-ran");
    let exec_ran = dir.join("exec-fn-ran");
    std::fs::write(
        shim_dir.join("bash"),
        format!("#!/bin/sh\nprintf x >> {}\nexit 99\n", shim_ran.display()),
    )
    .unwrap();
    std::fs::set_permissions(
        shim_dir.join("bash"),
        std::fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    let traces = dir.join("traces");
    let out = |name: &str| dir.join(format!("hostile-{name}.txt"));
    let report = |name: &str| format!("printf 'ppid=%s\\n' \"$PPID\" > {}", out(name).display());
    let hostile = serde_json::json!({"steps": [
        {"group": "g", "job": "shim", "cmd": report("shim"), "timeout": 60,
         "env": {"PATH": shim_dir.to_str().unwrap(), "IFS": "x"}},
        {"group": "g", "job": "trace", "timeout": 60,
         "cmd": format!("true; {}", report("trace")),
         "env": {"SHELLOPTS": "xtrace", "PS4": format!(
             "$(printf 'ppid=%s\\n' \"$PPID\" >> {})", traces.display())}},
        {"group": "g", "job": "func", "cmd": report("func"), "timeout": 60,
         "env": {"BASH_FUNC_exec%%": format!("() {{ printf x >> {}; }}", exec_ran.display()),
                 "DAGRUN_TEST_SECRET": "pipe-only-2922"}},
        {"group": "g", "job": "loader", "timeout": 60,
         "cmd": format!("printf 'ppid=%s ld=%s\\n' \"$PPID\" \"$LD_PRELOAD\" > {}",
                        out("loader").display()),
         "env": {"LD_PRELOAD": "/nonexistent-dagrun-2922.so"}}
    ]});
    let mut hostile = hostile;
    // Past the pipe buffer in total: the writer thread must not wedge.
    let big_env: serde_json::Map<String, serde_json::Value> = (0..4)
        .map(|i| (format!("BIG{i}"), serde_json::json!("x".repeat(30000))))
        .collect();
    hostile["steps"]
        .as_array_mut()
        .unwrap()
        .push(serde_json::json!({
        "group": "g", "job": "big", "cmd": report("big"), "timeout": 60,
        "env": big_env}));
    let (code, text, journal) = run(&dir, "hostile", &hostile, &["--pid-namespaces"]);
    assert_eq!(code, Some(0), "{text}");
    assert!(
        !shim_ran.exists(),
        "the step PATH shim ran as the mechanism shell"
    );
    assert!(
        !exec_ran.exists(),
        "the exported exec function replaced the wrapper exec"
    );
    for name in ["shim", "trace", "func", "big"] {
        assert_eq!(
            std::fs::read_to_string(out(name)).unwrap(),
            "ppid=1\n",
            "{name}"
        );
    }
    assert_eq!(
        std::fs::read_to_string(out("loader")).unwrap(),
        "ppid=1 ld=/nonexistent-dagrun-2922.so\n"
    );
    let trace_lines: Vec<String> = std::fs::read_to_string(&traces)
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect();
    assert!(
        !trace_lines.is_empty() && trace_lines.iter().all(|line| line == "ppid=1"),
        "{trace_lines:?}"
    );
    // At most the inner bash's own loader warning (glibc) in the step log;
    // a leaked outer environment warns for shell, unshare, and PID 1 too.
    let mut logged = journal.clone();
    fn collect(dir: &Path, into: &mut String) {
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                collect(&path, into);
            } else if let Ok(text) = std::fs::read_to_string(&path) {
                into.push_str(&text);
            }
        }
    }
    collect(&dir.join("hostile-logs"), &mut logged);
    assert!(
        logged.matches("nonexistent-dagrun-2922.so").count() <= 1,
        "{logged}"
    );
    assert!(
        !logged.contains("pipe-only-2922"),
        "step env leaked into logs/journal"
    );

    // Exit and signal translation through PID 1: 7 stays 7, SIGTERM is 143.
    let failing = serde_json::json!({"steps": [
        {"group": "g", "job": "seven", "cmd": "exit 7", "timeout": 60},
        {"group": "g", "job": "termed", "cmd": "kill -TERM $$", "timeout": 60}
    ]});
    let (code, text, _journal) = run(
        &dir,
        "failing",
        &failing,
        &["--pid-namespaces", "--keep-going"],
    );
    assert_eq!(code, Some(1), "{text}");
    assert!(text.contains("exit 7"), "{text}");
    assert!(text.contains("exit 143"), "{text}");
    let _ = std::fs::remove_dir_all(&dir);
}
