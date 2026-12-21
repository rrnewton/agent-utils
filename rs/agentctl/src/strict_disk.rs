//! Strict disk invariants for agent creation and their escalation ladder.
//!
//! `.wrkslots.yml` owns the declaration because wrkslots owns the image,
//! cache root, and isolation the declaration describes. Agentctl asks
//! wrkslots rather than parsing that file itself, so the two can't drift.
//! Only provable violations may ever escalate past a notice; inferred
//! signals report and stay there.

use crate::agent::AgentError;
use std::path::{Path, PathBuf};
use std::process::Command;

type Result<T> = std::result::Result<T, AgentError>;

fn fail(message: impl Into<String>) -> AgentError {
    AgentError::Delivery(message.into())
}

/// The one temporary exception: the registry's designated top
/// coordinator, by name. Sub-coordinators get slots like every lane.
/// A slot-resident coordinator plus the spawn trampoline removes this.
pub(crate) fn designated_coordinator(registry: &Path) -> Option<String> {
    let text = std::fs::read_to_string(registry.join("coordinator.json")).ok()?;
    let value: serde_json::Value = serde_json::from_str(&text).ok()?;
    value["name"].as_str().map(str::to_owned)
}

pub(crate) fn project_root(registry: &Path, cwd: &Path) -> Option<PathBuf> {
    // The registry's project wins: a lane can write a config copy
    // inside its own slot, so the nearest file proves nothing.
    registry
        .parent()
        .filter(|parent| parent.join(".wrkslots.yml").is_file())
        .map(Path::to_path_buf)
        .or_else(|| {
            cwd.ancestors()
                .find(|directory| directory.join(".wrkslots.yml").is_file())
                .map(Path::to_path_buf)
        })
}

fn ask_wrkslots_check(
    registry: &Path,
    project: &Path,
    slot: Option<&str>,
    check: bool,
) -> Result<serde_json::Value> {
    let binary = crate::subagents::project_wrkslots(registry).ok_or_else(|| {
        fail(format!(
            "strict disk mode can't be checked: {} has .wrkslots.yml but no wrkslots is configured; set AGENTCTL_WRKSLOTS_BIN or profiles.json wrkslots",
            project.display()
        ))
    })?;
    let mut command = Command::new(&binary);
    command
        .arg("--project-root")
        .arg(project)
        .arg("strict-provision");
    if let Some(slot) = slot {
        command.arg(slot);
    }
    if check {
        command.arg("--check");
    }
    let output = command
        .output()
        .map_err(|error| fail(format!("wrkslots strict-provision couldn't run: {error}")))?;
    if !output.status.success() {
        return Err(fail(format!(
            "strict disk mode refused this lane: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    serde_json::from_slice(&output.stdout)
        .map_err(|error| fail(format!("wrkslots strict-provision gave no JSON: {error}")))
}

/// Gate one lane creation. Returns the proved slot, or `None` when the
/// workspace isn't strict or the launch is a coordinator.
///
/// Every created agent gets a slot, sub-coordinators included. The
/// designated top coordinator is the one named, temporary exception.
pub(crate) fn gate_creation(
    registry: &Path,
    cwd: &Path,
    agent_name: &str,
    mode: &str,
    slot: Option<&str>,
    project_box: bool,
) -> Result<Option<String>> {
    if designated_coordinator(registry).as_deref() == Some(agent_name) {
        return Ok(None);
    }
    let Some(project) = project_root(registry, cwd) else {
        return Ok(None);
    };
    // Absence stays cheap: only a declaration naming strict_disk
    // requires a current wrkslots at all.
    let declared = std::fs::read_to_string(project.join(".wrkslots.yml"))
        .map_err(|e| fail(format!("strict disk mode couldn't be checked: {e}")))?;
    let top_level = declared.lines().any(|line| {
        let line = line.trim_end();
        !line.starts_with([' ', '\t', '#'])
            && line
                .trim_start_matches(['"', '\''])
                .starts_with("strict_disk")
    }) || (declared.trim_start().starts_with('{')
        && declared.contains("strict_disk"));
    if !top_level {
        return Ok(None);
    }
    let state = ask_wrkslots_check(registry, &project, None, true)?;
    match state.get("strict_disk") {
        Some(serde_json::Value::Bool(true)) => {}
        Some(serde_json::Value::Bool(false)) => return Ok(None),
        _ => {
            return Err(fail(
                "strict disk mode couldn't be checked: wrkslots gave no boolean strict_disk",
            ))
        }
    }
    let _ = mode;
    if project_box {
        return Err(fail(
            "strict disk mode refuses a lane in a project box: a box isn't a registered slot. Create an image slot and pass --slot, or start inside worktrees/slots/<name>",
        ));
    }
    let slot = slot
        .map(str::to_owned)
        .or_else(|| crate::subagents::slot_from_cwd(cwd).map(|(slot,_)| slot))
        .ok_or_else(|| {
            fail(format!(
                "strict disk mode refuses a lane without a slot: {} isn't inside one. Create an image slot with wrkslots, then pass --slot NAME or start inside worktrees/slots/<name>",
                cwd.display()
            ))
        })?;
    ask_wrkslots_check(registry, &project, Some(&slot), false)?;
    Ok(Some(slot))
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Confidence {
    Provable,
    Inferred,
    CouldNotCheck,
}

#[derive(Clone, Debug)]
pub(crate) struct Violation {
    pub(crate) agent: String,
    pub(crate) kind: &'static str,
    pub(crate) confidence: Confidence,
    pub(crate) evidence: String,
    pub(crate) fix: String,
    pub(crate) first_seen: i64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Ladder {
    #[allow(dead_code)]
    Quiet,
    Notice,
    Louder,
    /// Opt-in suspension. Agentctl's pause only holds automation input,
    /// so nothing reaches this rung until #3334 lands a real pause.
    PauseOwed,
}

/// Classify one registry record. False positives are named here rather
/// than filtered later: coordinators, headless lanes until #3328,
/// cloud agents, and teams still in their grace period never appear.
#[allow(clippy::too_many_arguments)]
pub(crate) fn classify(
    agent: &str,
    top_coordinator: bool,
    headless: bool,
    cloud: bool,
    grace_team: bool,
    slot: Option<&str>,
    provision: Option<std::result::Result<(), String>>,
    now: i64,
) -> Option<Violation> {
    if top_coordinator || headless || cloud || grace_team {
        return None;
    }
    let Some(slot) = slot else {
        return Some(Violation {
            agent: agent.into(),
            kind: "no-slot",
            confidence: Confidence::Provable,
            evidence: "registry record names no slot in a strict workspace".into(),
            fix: "create an image slot and restart the lane inside it".into(),
            first_seen: now,
        });
    };
    match provision {
        Some(Ok(())) => None,
        Some(Err(reason)) => Some(Violation {
            agent: agent.into(),
            kind: "slot-not-provisioned",
            confidence: Confidence::Provable,
            evidence: reason,
            fix: format!("migrate {slot} into an image and run wrkslots strict-provision {slot}"),
            first_seen: now,
        }),
        None => Some(Violation {
            agent: agent.into(),
            kind: "could-not-check",
            confidence: Confidence::CouldNotCheck,
            evidence: "wrkslots couldn't answer".into(),
            fix: "fix the checker before judging the lane".into(),
            first_seen: now,
        }),
    }
}

/// Open files and I/O attribution stay inferred (#3330): deleted scopes
/// vanish, direct writes include loop writeback, and another team's
/// processes or a herdr-run shell can look exactly like a leak.
#[allow(dead_code)]
pub(crate) fn inferred(agent: &str, evidence: String, now: i64) -> Violation {
    Violation {
        agent: agent.into(),
        kind: "outside-designated-areas",
        confidence: Confidence::Inferred,
        evidence,
        fix: "look at the named paths; this signal can't prove a leak alone".into(),
        first_seen: now,
    }
}

pub(crate) fn ladder(
    violation: &Violation,
    now: i64,
    grace_secs: i64,
    pause_opt_in: bool,
) -> Ladder {
    match violation.confidence {
        Confidence::CouldNotCheck => Ladder::Notice,
        Confidence::Inferred => Ladder::Notice,
        Confidence::Provable => {
            let age = now - violation.first_seen;
            if age <= 0 {
                Ladder::Notice
            } else if age < grace_secs {
                Ladder::Louder
            } else if pause_opt_in {
                Ladder::PauseOwed
            } else {
                Ladder::Louder
            }
        }
    }
}

pub(crate) fn detect(
    registry: &Path,
    now: i64,
    grace_secs: i64,
    pause_opt_in: bool,
) -> Result<serde_json::Value> {
    let project = registry.parent().map(Path::to_path_buf);
    let Some(project) = project.filter(|p| p.join(".wrkslots.yml").is_file()) else {
        return Ok(serde_json::json!({"strict_disk": false, "violations": []}));
    };
    if ask_wrkslots_check(registry, &project, None, true)?["strict_disk"] != serde_json::json!(true)
    {
        return Ok(serde_json::json!({"strict_disk": false, "violations": []}));
    }
    let top = designated_coordinator(registry);
    let state_path = registry.join("strict-disk-state.json");
    let mut first_seen: std::collections::BTreeMap<String, i64> =
        std::fs::read_to_string(&state_path)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default();
    let mut violations = Vec::new();
    let agents = registry.join("agents");
    for entry in std::fs::read_dir(&agents).map_err(|e| fail(e.to_string()))? {
        let entry = entry.map_err(|e| fail(e.to_string()))?;
        let Ok(text) = std::fs::read_to_string(entry.path().join("agent.json")) else {
            continue;
        };
        let Ok(record) = serde_json::from_str::<serde_json::Value>(&text) else {
            continue;
        };
        let name = record["name"].as_str().unwrap_or_default();
        let slot = record["slot"].as_str();
        let provision =
            slot.and_then(
                |slot| match ask_wrkslots_check(registry, &project, Some(slot), true) {
                    Ok(_) => Some(Ok(())),
                    Err(e) if e.to_string().contains("refused this lane") => {
                        Some(Err(e.to_string()))
                    }
                    Err(_) => None,
                },
            );
        if let Some(v) = classify(
            name,
            top.as_deref() == Some(name),
            false,
            record["harness"] == "agentcloud",
            false,
            slot,
            provision,
            now,
        ) {
            let key = format!("{}:{}", v.agent, v.kind);
            let mut v = v;
            v.first_seen = *first_seen.entry(key).or_insert(now);
            let rung = ladder(&v, now, grace_secs, pause_opt_in);
            let mut paused = serde_json::Value::Null;
            if rung == Ladder::PauseOwed {
                paused = freeze_record(&record);
            }
            violations.push(serde_json::json!({
                "agent": v.agent, "kind": v.kind,
                "confidence": format!("{:?}", v.confidence).to_lowercase(),
                "evidence": v.evidence, "fix": v.fix,
                "first_seen": v.first_seen,
                "ladder": format!("{rung:?}").to_lowercase(),
                "paused": paused,
                "restart": format!("agentctl strict-resume {} && agentctl stop {}, then start it in a provisioned image slot", v.agent, v.agent),
            }));
        }
    }
    first_seen.retain(|k, _| {
        violations.iter().any(|v| {
            *k == format!(
                "{}:{}",
                v["agent"].as_str().unwrap_or_default(),
                v["kind"].as_str().unwrap_or_default()
            )
        })
    });
    let _ = std::fs::write(
        &state_path,
        serde_json::to_string_pretty(&first_seen).unwrap_or_default(),
    );
    Ok(
        serde_json::json!({"strict_disk": true, "violations": violations,
        "pause": if pause_opt_in { "opt-in scope freeze for provable aged violations" } else { "default off" }}),
    )
}

fn record_pid(record: &serde_json::Value) -> Option<u64> {
    ["harness_identity", "custom_process_identity"]
        .iter()
        .find_map(|key| record[*key]["pid"].as_u64())
}

fn scope_of(record: &serde_json::Value) -> std::result::Result<String, String> {
    let pid = record_pid(record).ok_or("record pins no harness process")?;
    let cgroup = crate::agent_scope::cgroup(pid).ok_or("harness cgroup couldn't be read")?;
    let unit = cgroup
        .trim()
        .rsplit('/')
        .next()
        .filter(|unit| unit.ends_with(".scope"))
        .ok_or("harness isn't in a scope")?
        .to_owned();
    // Only a scope agentctl or wrkslots created for one agent may freeze.
    // A session scope, or a launcher slice a harness moved itself into,
    // would pause neighbours, so it refuses by name.
    let recorded = record["agent_scope"].as_str();
    if recorded != Some(unit.as_str()) {
        return Err(format!(
            "harness sits in {unit}, not its recorded per-agent or slot scope; refusing to freeze neighbours"
        ));
    }
    Ok(unit)
}

fn freeze_record(record: &serde_json::Value) -> serde_json::Value {
    match scope_of(record).and_then(|unit| crate::agent_scope::freeze(&unit, false).map(|()| unit))
    {
        Ok(unit) => {
            serde_json::json!({"unit": unit, "state": crate::agent_scope::freezer_state(&unit)})
        }
        Err(reason) => serde_json::json!({"refused": reason}),
    }
}

pub(crate) fn resume(registry: &Path, name: &str) -> Result<serde_json::Value> {
    let path = registry.join("agents").join(name).join("agent.json");
    let record: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).map_err(|e| fail(e.to_string()))?)
            .map_err(|e| fail(e.to_string()))?;
    let unit = scope_of(&record).map_err(fail)?;
    crate::agent_scope::freeze(&unit, true).map_err(fail)?;
    Ok(serde_json::json!({"agent": name, "unit": unit,
        "state": crate::agent_scope::freezer_state(&unit)}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_provable_violations_escalate() {
        let provable = classify("a", false, false, false, false, None, None, 100).unwrap();
        assert_eq!(ladder(&provable, 100, 3600, true), Ladder::Notice);
        assert_eq!(ladder(&provable, 3699, 3600, true), Ladder::Louder);
        assert_eq!(ladder(&provable, 3700, 3600, true), Ladder::PauseOwed);
        assert_eq!(ladder(&provable, 99999, 3600, false), Ladder::Louder);
        let inferred = inferred("a", "open files".into(), 100);
        assert_eq!(ladder(&inferred, 99999, 3600, true), Ladder::Notice);
        let unknown = classify("a", false, false, false, false, Some("s"), None, 100).unwrap();
        assert_eq!(ladder(&unknown, 99999, 3600, true), Ladder::Notice);
    }

    #[test]
    fn creation_gate_refuses_and_provisions() {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("strict-disk-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let registry = root.join(".agentctl");
        std::fs::create_dir_all(root.join("bin")).unwrap();
        std::fs::create_dir_all(&registry).unwrap();
        std::fs::write(root.join(".wrkslots.yml"), "strict_disk: true\n").unwrap();
        let fake = root.join("bin/wrkslots");
        std::fs::write(&fake, "#!/bin/sh\nif [ $# -gt 3 ]; then echo '{\"strict_disk\":true,\"slot\":\"s1\"}'; else echo '{\"strict_disk\":true}'; fi\n").unwrap();
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        // No slot, headless lane, and project box all refuse by name.
        assert!(
            gate_creation(&registry, &root, "lane", "interactive", None, false)
                .unwrap_err()
                .to_string()
                .contains("without a slot")
        );
        let headless = gate_creation(&registry, &root, "lane", "headless", None, false)
            .unwrap_err()
            .to_string();
        assert!(headless.contains("without a slot"));
        assert!(gate_creation(&registry, &root, "lane", "interactive", Some("s1"), true).is_err());
        // A sub-coordinator is a lane here; only the designated name passes.
        assert_eq!(
            gate_creation(
                &registry,
                &root,
                "sub-coord",
                "interactive",
                Some("s1"),
                false
            )
            .unwrap(),
            Some("s1".into())
        );
        assert!(gate_creation(&registry, &root, "sub-coord", "interactive", None, false).is_err());
        std::fs::write(registry.join("coordinator.json"), r#"{"name":"top"}"#).unwrap();
        assert_eq!(
            gate_creation(&registry, &root, "top", "headless", None, false).unwrap(),
            None
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn exemptions_never_appear() {
        for args in [
            (true, false, false, false),
            (false, true, false, false),
            (false, false, true, false),
            (false, false, false, true),
        ] {
            assert!(classify("a", args.0, args.1, args.2, args.3, None, None, 0).is_none());
        }
    }
}
