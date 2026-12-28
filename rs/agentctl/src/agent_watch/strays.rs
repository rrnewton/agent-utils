//! Strays of a solo login: each pass looks for coding agents that run beside
//! the one agent and tells them once. They are reported, never stopped.

use std::os::unix::fs::MetadataExt as _;

use super::*;
use crate::foreign::procstat::ProcessStat;

/// A process that started just now may be a short helper; the next pass sees
/// it if it stays.
const STRAY_AGE_SECONDS: u64 = 60;

/// A coding agent that is not the login's one agent.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Stray {
    /// Its program, such as `claude`.
    pub program: String,
    /// Its process ID.
    pub pid: i64,
    /// Whether the one agent, or a process of it, started it.
    pub child: bool,
}

fn stat(proc_root: &Path, pid: i64) -> Option<ProcessStat> {
    let raw = std::fs::read(proc_root.join(pid.to_string()).join("stat")).ok()?;
    crate::foreign::procstat::parse_process_stat(&raw)
        .filter(|stat| stat.pid == pid && !matches!(stat.state.as_str(), "Z" | "X" | "x"))
}

fn program(proc_root: &Path, pid: i64) -> Option<String> {
    let comm = std::fs::read_to_string(proc_root.join(pid.to_string()).join("comm")).ok()?;
    let name = comm.trim_end_matches('\n');
    crate::sender_header::HARNESSES
        .contains(&name)
        .then(|| name.to_owned())
}

/// The coding agents of user `uid` below `proc_root`, without the agent whose
/// recorded process is `own`: that process, its process group, and, when it is
/// a wrapper and no harness itself, the harness it runs.
pub(crate) fn find(
    proc_root: &Path,
    uid: u32,
    own: Option<i64>,
    ticks_per_second: u64,
) -> std::result::Result<Vec<Stray>, String> {
    let uptime = std::fs::read_to_string(proc_root.join("uptime"))
        .ok()
        .and_then(|text| text.split('.').next()?.parse::<u64>().ok())
        .ok_or("the uptime cannot be read")?;
    let entries =
        std::fs::read_dir(proc_root).map_err(|error| format!("no process list: {error}"))?;
    let own = own.and_then(|pid| stat(proc_root, pid));
    let own_is_harness = own
        .as_ref()
        .is_some_and(|own| program(proc_root, own.pid).is_some());
    let mut found = Vec::new();
    for entry in entries.flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<i64>().ok())
        else {
            continue;
        };
        if entry.metadata().map_or(true, |data| data.uid() != uid) {
            continue;
        }
        let (Some(name), Some(process)) = (program(proc_root, pid), stat(proc_root, pid)) else {
            continue;
        };
        let started = process.starttime / ticks_per_second.max(1);
        if uptime.saturating_sub(started) < STRAY_AGE_SECONDS {
            continue;
        }
        let mine = own.as_ref().is_some_and(|own| {
            process.pid == own.pid
                || process.pgrp == own.pgrp
                || (!own_is_harness && process.ppid == own.pid)
        });
        // A harness's helper of the same name in its group is no second agent.
        let helper = process.pgrp != pid && program(proc_root, process.pgrp).is_some();
        if mine || helper {
            continue;
        }
        let mut child = false;
        let mut above = process.ppid;
        for _ in 0..64 {
            if above <= 1 {
                break;
            }
            if own.as_ref().is_some_and(|own| own.pid == above) {
                child = true;
                break;
            }
            let Some(next) = stat(proc_root, above) else {
                break;
            };
            above = next.ppid;
        }
        found.push(Stray {
            program: name,
            pid,
            child,
        });
    }
    found.sort_by_key(|stray| stray.pid);
    Ok(found)
}

/// Tell the strays of a solo login once per set. Returns the report row, or
/// null for a login that is not solo.
pub(super) fn report(
    probe: &mut dyn Probe,
    notifier: &mut dyn Notifier,
    state: &mut WatchState,
    now: f64,
    options: &WatchAgentsOptions,
) -> Value {
    let lines: Vec<String> = match probe.strays() {
        None => {
            state.strays_reported.clear();
            return Value::Null;
        }
        Some(Err(why)) => vec![format!("- the search failed: {why}")],
        Some(Ok(strays)) => strays
            .iter()
            .map(|stray| {
                format!(
                    "- {} (process {}){}",
                    stray.program,
                    stray.pid,
                    if stray.child {
                        ", started by the one agent"
                    } else {
                        ""
                    }
                )
            })
            .collect(),
    };
    if lines.is_empty() {
        state.strays_reported.clear();
        return json!([]);
    }
    let fingerprint = lines.join("\n");
    if fingerprint == state.strays_reported || options.check_only {
        return json!(lines);
    }
    let text = format!(
        "[agentctl daemon] this login is solo, but other coding agents run beside its one agent. Nothing was stopped; look at them there:\n{fingerprint}"
    );
    let recipient = probe
        .designated_coordinator()
        .unwrap_or_else(|| options.coordinator.clone());
    match notifier.notify_expiring_with_kind(
        SendKind::WatcherNotice,
        &recipient,
        &text,
        &format!("agent-watch-strays-{}", now as u64),
        Some(NOTICE_TTL),
        Some("strays"),
    ) {
        Ok(_) => state.strays_reported = fingerprint,
        Err(error) => log(format_args!("strays not told: {error}")),
    }
    json!(lines)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Processes(PathBuf);

    impl Processes {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!("agentctl-strays-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(&root).unwrap();
            std::fs::write(root.join("uptime"), "1000.50 3.00\n").unwrap();
            Self(root)
        }
        fn add(&self, pid: i64, comm: &str, ppid: i64, pgrp: i64, started_ticks: u64) {
            let dir = self.0.join(pid.to_string());
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("comm"), format!("{comm}\n")).unwrap();
            let zeros = "0 ".repeat(13);
            std::fs::write(
                dir.join("stat"),
                format!(
                    "{pid} ({comm}) S {ppid} {pgrp} {pgrp} 0 -1 {zeros}{started_ticks} 0 0 0\n"
                ),
            )
            .unwrap();
        }
        fn find(&self, own: Option<i64>) -> Vec<(i64, bool)> {
            let uid = std::fs::metadata(&self.0).unwrap().uid();
            find(&self.0, uid, own, 100)
                .unwrap()
                .into_iter()
                .map(|stray| (stray.pid, stray.child))
                .collect()
        }
    }

    impl Drop for Processes {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn every_other_agent_is_found_and_the_one_agent_is_not() {
        let processes = Processes::new();
        processes.add(10, "claude", 5, 10, 1_000); // the one agent
        processes.add(11, "claude", 10, 10, 2_000); // its helper, same group
        processes.add(12, "bash", 10, 12, 2_000); // a tool call of it
        processes.add(13, "claude", 12, 13, 2_000); // an agent started from there
        processes.add(14, "claude", 13, 13, 2_000); // and that one's helper
        processes.add(20, "codex", 6, 20, 3_000); // started by hand elsewhere
        processes.add(21, "claude", 6, 21, 99_000); // ten seconds old
        processes.add(22, "vim", 6, 22, 1_000);
        assert_eq!(processes.find(Some(10)), [(13, true), (20, false)]);
        // Not running: whatever runs is beside it.
        assert_eq!(
            processes.find(None),
            [(10, false), (13, false), (20, false)]
        );
        // A wrapper runs the harness as its child.
        processes.add(30, "agentctl", 1, 30, 1_000);
        processes.add(31, "claude", 30, 31, 1_000);
        assert_eq!(
            processes.find(Some(30)),
            [(10, false), (13, false), (20, false)]
        );
        let other = u32::MAX;
        assert_eq!(find(&processes.0, other, None, 100).unwrap(), []);
    }
}
