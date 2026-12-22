//! Per-agent systemd scopes and freeze/thaw pause (#3334).
//!
//! Slot agents already get a wrkslots scope. An unslotted pane otherwise
//! shares Herdr's session scope, so freezing it would pause the server
//! and every pane. Agentctl therefore moves the fresh pane shell into
//! its own transient scope before the harness starts, keeping the pid
//! through the user manager's StartTransientUnit call.

use std::path::Path;
use std::process::Command;
use std::time::Duration;

/// How long the user manager may take to answer, as the headless
/// unit calls are bounded: a launch must not hold behind a manager
/// that stopped answering, and a show is a read.
const MANAGER_TIMEOUT: Duration = Duration::from_secs(60);
const SHOW_TIMEOUT: Duration = Duration::from_secs(5);

pub(crate) fn unit_name(registry: &Path, agent: &str, token: &str) -> String {
    // FNV is enough to separate registries here; the token makes the
    // generation unique, and neither value needs cryptographic strength.
    let mut hash = 0xcbf29ce484222325_u64;
    for byte in registry.to_string_lossy().bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    let clean: String = agent
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c
            } else {
                '-'
            }
        })
        .collect();
    let generation: String = token
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .take(12)
        .collect();
    format!("agentctl-agent-{hash:08x}-{clean}-{generation}.scope")
}

pub(crate) fn cgroup(pid: u64) -> Option<String> {
    std::fs::read_to_string(format!("/proc/{pid}/cgroup")).ok()
}

pub(crate) fn place_pid(pid: u64, unit: &str) -> Result<(), String> {
    if cgroup(pid).is_some_and(|value| value.contains(&format!("/{unit}"))) {
        return Ok(());
    }
    let mut command = Command::new("busctl");
    command.args([
        "--user",
        "call",
        "org.freedesktop.systemd1",
        "/org/freedesktop/systemd1",
        "org.freedesktop.systemd1.Manager",
        "StartTransientUnit",
        "ssa(sv)a(sa(sv))",
        unit,
        "fail",
        "1",
        "PIDs",
        "au",
        "1",
        &pid.to_string(),
        "0",
    ]);
    let run = crate::client::bounded_output(command, MANAGER_TIMEOUT)
        .map_err(|e| format!("busctl couldn't create {unit}: {e}"))?;
    if !run.status.success() {
        return Err(format!(
            "user manager refused {unit}: {}",
            String::from_utf8_lossy(&run.stderr).trim()
        ));
    }
    for _ in 0..100 {
        if cgroup(pid).is_some_and(|value| value.contains(&format!("/{unit}"))) {
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    Err(format!("pid {pid} didn't land in {unit}"))
}

pub(crate) fn freeze(unit: &str, thaw: bool) -> Result<(), String> {
    let mut command = Command::new(crate::restore::systemctl_program());
    command.args(["--user", if thaw { "thaw" } else { "freeze" }, unit]);
    let run = crate::client::bounded_output(command, MANAGER_TIMEOUT).map_err(|e| e.to_string())?;
    if run.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&run.stderr).trim().to_owned())
    }
}

pub(crate) fn freezer_state(unit: &str) -> String {
    let mut command = Command::new(crate::restore::systemctl_program());
    command.args(["--user", "show", unit, "-p", "FreezerState", "--value"]);
    crate::client::bounded_output(command, SHOW_TIMEOUT)
        .map(|run| String::from_utf8_lossy(&run.stdout).trim().to_owned())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn units_separate_registries_and_generations() {
        assert_ne!(
            unit_name(Path::new("/a"), "lane", "t1"),
            unit_name(Path::new("/b"), "lane", "t1")
        );
        assert_ne!(
            unit_name(Path::new("/a"), "lane", "t1"),
            unit_name(Path::new("/a"), "lane", "t2")
        );
        assert!(unit_name(Path::new("/a"), "la/ne", "t-1").ends_with(".scope"));
    }

    #[test]
    fn unit_names_match_the_python_edition_exactly() {
        // The differentials erase the scope name from both sides, so
        // they can't prove the editions name the same scope. These
        // vectors can: py/tests/test_agentctl_strict_disk.py pins
        // the identical table, registry spelling, punctuation and
        // token truncation included.
        for (registry, agent, token, expected) in [
            (
                "/work/project/.agentctl",
                "lane-1",
                "abc123",
                "agentctl-agent-f95ea9d1047bba62-lane-1-abc123.scope",
            ),
            (
                "/wörk/pro ject/.agentctl",
                "la/ne_2",
                "t-1.2.3.4.5.6.7.8.9.0",
                "agentctl-agent-c386b009f4094a6e-la-ne-2-t1234567890.scope",
            ),
            (
                "/a",
                "lane",
                "t1",
                "agentctl-agent-7d66707b49cd92d-lane-t1.scope",
            ),
            (
                "relative/.agentctl",
                "a",
                "",
                "agentctl-agent-8baf630805e471f6-a-.scope",
            ),
        ] {
            assert_eq!(unit_name(Path::new(registry), agent, token), expected);
        }
    }
}
