//! `agentctl command-guard-hook` as Claude Code runs it (#2994): the
//! PreToolUse input on stdin, a deny decision (or nothing) on stdout,
//! exit 0; an input it cannot read exits non-zero, which the rendered
//! settings' `|| exit 2` turns into a blocked call.

use std::io::Write as _;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use serde_json::{json, Value};

fn scratch_registry() -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "agentctl-command-guard-hook-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&root).unwrap();
    root
}

fn hook(registry: &PathBuf, input: &str) -> (Option<i32>, String, String) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_agentctl"))
        .arg("--registry")
        .arg(registry)
        .args([
            "--herdr-bin",
            "/nonexistent/herdr",
            "command-guard-hook",
            "--agent",
            "worker",
        ])
        .env("HOME", registry)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    let output = child.wait_with_output().unwrap();
    (
        output.status.code(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

#[test]
fn the_hook_passes_merged_stderr_denies_a_device_and_fails_on_bad_input() {
    let registry = scratch_registry();
    for command in [
        "cmd 2>&1 | head -20",
        "for ((i=0;i<(n-1);i++)); do echo $i; done",
    ] {
        let (code, stdout, stderr) = hook(
            &registry,
            &json!({"tool_name": "Bash", "tool_input": {"command": command}}).to_string(),
        );
        assert_eq!(code, Some(0), "{command}: {stderr}");
        assert!(stdout.trim().is_empty(), "a pass prints nothing: {stdout}");
    }
    let (code, stdout, stderr) = hook(
        &registry,
        &json!({"tool_name": "Bash",
                "tool_input": {"command": "cmd --token secret-value 2>/dev/null"}})
        .to_string(),
    );
    assert_eq!(code, Some(0), "{stderr}");
    let decision: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(decision["hookSpecificOutput"]["permissionDecision"], "deny");
    let reason = decision["hookSpecificOutput"]["permissionDecisionReason"]
        .as_str()
        .unwrap();
    assert!(reason.contains("/dev/ device paths"), "{reason}");
    assert!(!reason.contains("secret-value"), "{reason}");

    // A relative file path with no cwd blocks rather than passing.
    let (code, _, stderr) = hook(
        &registry,
        &json!({"tool_name": "Read", "tool_input": {"file_path": "../dev/null"}}).to_string(),
    );
    assert_ne!(code, Some(0), "no cwd must not pass: {stderr}");
    let (code, _, stderr) = hook(&registry, "not json");
    assert_ne!(code, Some(0), "bad input must not pass");
    assert!(stderr.contains("not JSON"), "{stderr}");
    std::fs::remove_dir_all(&registry).unwrap();
}
