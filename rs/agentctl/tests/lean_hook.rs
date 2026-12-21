//! `agentctl lean-hook` as Claude Code runs it (#2322): the PreToolUse input
//! on stdin, a deny decision (or nothing) on stdout, exit 0; an input it
//! cannot read exits non-zero, which the rendered settings' `|| exit 2`
//! turns into a blocked call.

use std::io::Write as _;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use serde_json::{json, Value};

fn scratch_registry() -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "agentctl-lean-hook-{}-{}",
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
            "lean-hook",
            "--agent",
            "lead",
            "--bash-timeout",
            "30",
            "--lane",
            "lead-hands",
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
fn the_hook_passes_reads_denies_writes_and_fails_on_bad_input() {
    let registry = scratch_registry();
    let (code, stdout, stderr) = hook(
        &registry,
        &json!({"tool_name": "Bash", "tool_input": {"command": "git log -1 && cat x"}}).to_string(),
    );
    assert_eq!(code, Some(0), "{stderr}");
    assert!(stdout.trim().is_empty(), "a pass prints nothing: {stdout}");

    let (code, stdout, stderr) = hook(
        &registry,
        &json!({"tool_name": "Bash", "tool_input": {"command": "rm -rf build"}}).to_string(),
    );
    assert_eq!(code, Some(0), "{stderr}");
    let decision: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(decision["hookSpecificOutput"]["permissionDecision"], "deny");
    let reason = decision["hookSpecificOutput"]["permissionDecisionReason"]
        .as_str()
        .unwrap();
    assert!(
        reason.contains("agentctl send lead-hands --queue-only"),
        "{reason}"
    );

    // A send to a lane the hook lists passes without reading any record; one to an agent
    // no managed_by edge ties to the lead is refused (the scratch registry has no records).
    let (code, stdout, _) = hook(
        &registry,
        &json!({"tool_name": "Bash",
                "tool_input": {"command": "agentctl send lead-hands --queue-only 'H1: build'"}})
        .to_string(),
    );
    assert_eq!(code, Some(0));
    assert!(stdout.trim().is_empty(), "{stdout}");
    let (code, stdout, _) = hook(
        &registry,
        &json!({"tool_name": "Bash",
                "tool_input": {"command": "agentctl send stranger --queue-only hi"}})
        .to_string(),
    );
    assert_eq!(code, Some(0));
    assert!(stdout.contains("is not one of your lanes"), "{stdout}");

    // #3052: a global after the subcommand moves nothing. The lane is
    // proved in this registry, so an interrupt naming another registry
    // after the verb is refused by the real hook, not only in the table.
    let (code, stdout, _) = hook(
        &registry,
        &json!({"tool_name": "Bash",
                "tool_input": {"command":
                    "agentctl interrupt lead-hands --registry /other/.agentctl"}})
        .to_string(),
    );
    assert_eq!(code, Some(0));
    assert!(stdout.contains("only before the subcommand"), "{stdout}");

    // The tier, through the real hook: the exact reads the new help
    // spells pass, and a prefix of one doesn't.
    for (command, passes) in [
        ("agentctl adv delivery requests --json", true),
        ("agentctl adv chat health", true),
        ("agentctl adv delivery req", false),
        ("agentctl adv recovery restore", false),
        ("agentctl adv chat health -C /other", false),
    ] {
        let (code, stdout, _) = hook(
            &registry,
            &json!({"tool_name": "Bash", "tool_input": {"command": command}}).to_string(),
        );
        assert_eq!(code, Some(0), "{command}");
        assert_eq!(stdout.trim().is_empty(), passes, "{command}: {stdout}");
    }

    let (code, _, stderr) = hook(&registry, "not json");
    assert_ne!(code, Some(0), "bad input must not pass");
    assert!(stderr.contains("not JSON"), "{stderr}");
    std::fs::remove_dir_all(&registry).unwrap();
}
