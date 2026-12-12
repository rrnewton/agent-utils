//! Real-binary smoke for opt-in `--pid-namespaces`, unboxed.
//!
//! The default-off leg always runs. The namespaced legs need unprivileged
//! user namespaces, which some hosts deny: there the run must refuse loudly
//! before any step starts (asserted), and only then does this test skip the
//! in-namespace assertions, saying so.

use std::path::{Path, PathBuf};
use std::process::Command;

/// Run the built binary once; return (exit code, stdout+stderr, journal).
fn run(
    dir: &Path,
    name: &str,
    document: &serde_json::Value,
    extra: &[&str],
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
