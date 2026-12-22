//! Strict disk invariants for agent creation and their escalation ladder.
//!
//! `.wrkslots.yml` owns the declaration because wrkslots owns the image,
//! cache root, and isolation the declaration describes. Agentctl parses
//! that one key with the suite's own YAML reader, in one place, so
//! creation and detection can't disagree about whether a project is
//! strict; wrkslots still proves and provisions the slot itself. Only
//! provable violations may ever escalate past a notice; inferred
//! signals and a checker that couldn't answer report and stay there.

use crate::agent::AgentError;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

type Result<T> = std::result::Result<T, AgentError>;

/// How long one `wrkslots strict-provision` may run, as a slot
/// `shell-command` query is bounded.
const CHECKER_TIMEOUT: Duration = Duration::from_secs(60);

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

/// What `.wrkslots.yml` says about strict disk mode, parsed.
///
/// Absence and `false` are different answers, and both stay cheap:
/// neither needs wrkslots configured, current, or even present. Every
/// edition reads the same three states with the same parser, so a
/// spelling one edition refuses can't launch unboxed in the other.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Declaration {
    Absent,
    Off,
    On,
}

/// The one parsed strict answer, with the project that gave it.
///
/// `None` means no project config stands over this registry and
/// working directory at all. A config that can't be read, isn't a
/// mapping, or names `strict_disk` as anything but a boolean refuses
/// by name rather than reading as absent, because wrkslots itself
/// refuses that file and a lane launched past it would be unboxed.
pub(crate) fn declaration(registry: &Path, cwd: &Path) -> Result<Option<(PathBuf, Declaration)>> {
    let Some(project) = project_root(registry, cwd) else {
        return Ok(None);
    };
    let path = project.join(".wrkslots.yml");
    if std::fs::symlink_metadata(&path)
        .map(|metadata| metadata.file_type().is_symlink())
        .unwrap_or(false)
    {
        return Err(fail(format!(
            "strict disk mode couldn't be checked: {} is a symlink, which wrkslots refuses",
            path.display()
        )));
    }
    let text = std::fs::read_to_string(&path)
        .map_err(|e| fail(format!("strict disk mode couldn't be checked: {e}")))?;
    let (document, _) = crate::yamlconfig::load_document(&text)
        .map_err(|e| fail(format!("strict disk mode couldn't be checked: {e}")))?;
    if document.is_null() {
        // An empty or comment-only file declares nothing.
        return Ok(Some((project, Declaration::Absent)));
    }
    let Some(document) = document.as_object() else {
        return Err(fail(format!(
            "strict disk mode couldn't be checked: {} must be a mapping",
            path.display()
        )));
    };
    let answer = match document.get("strict_disk") {
        None => Declaration::Absent,
        Some(serde_json::Value::Bool(false)) => Declaration::Off,
        Some(serde_json::Value::Bool(true)) => Declaration::On,
        Some(_) => return Err(fail("strict_disk isn't a boolean")),
    };
    Ok(Some((project, answer)))
}

/// The project root when, and only when, it declares strict mode.
fn strict_project(registry: &Path, cwd: &Path) -> Result<Option<PathBuf>> {
    Ok(match declaration(registry, cwd)? {
        Some((project, Declaration::On)) => Some(project),
        _ => None,
    })
}

/// What the wrkslots checker proved, refused, or couldn't answer.
///
/// The three don't collapse. A traceback, a usage error, a timeout,
/// a missing binary and garbled JSON all mean the checker couldn't
/// answer, and none of them may age into a freeze; only wrkslots'
/// own typed refusal (exit 3, `REFUSED:`) naming one of the
/// provisioning facts `strict-provision` judges is provable.
pub(crate) enum Checker {
    Proved(serde_json::Value),
    Refused(String),
    CouldNotCheck(String),
}

/// The provisioning refusals `wrkslots strict-provision` raises
/// itself. Its other refusals — a corrupt config, an unreadable
/// registry — say the checker couldn't judge the lane, not that the
/// lane is unprovisioned, so they don't appear here.
const PROVISION_REFUSALS: &[&str] = &[
    "is not an active slot on",
    "isn't on an image mount",
    "needs a configured build_cache_root",
    "exists and isn't the build-cache symlink",
    "is absent; strict-provision would create it",
    "doesn't declare strict_disk; nothing to provision",
];

fn typed_refusal(status: Option<i32>, stderr: &str) -> Option<String> {
    if status != Some(3) {
        return None;
    }
    let reason = stderr
        .lines()
        .find_map(|line| line.trim().strip_prefix("REFUSED:"))?
        .trim()
        .to_owned();
    // A build-out link pointing elsewhere is the one refusal whose
    // wording carries two paths rather than a fixed phrase.
    let known = PROVISION_REFUSALS
        .iter()
        .any(|phrase| reason.contains(phrase))
        || (reason.contains(" points at ") && reason.contains(", not "));
    known.then_some(reason)
}

fn ask_wrkslots(
    registry: &Path,
    project: &Path,
    slot: &str,
    check: bool,
    executable: Option<&Path>,
) -> Checker {
    let Some(binary) = executable
        .map(Path::to_path_buf)
        .or_else(|| crate::subagents::project_wrkslots(registry))
    else {
        return Checker::CouldNotCheck(format!(
            "{} has .wrkslots.yml but no wrkslots is configured; set AGENTCTL_WRKSLOTS_BIN or profiles.json wrkslots",
            project.display()
        ));
    };
    let mut command = Command::new(&binary);
    command
        .arg("--project-root")
        .arg(project)
        .args(["strict-provision", slot]);
    if check {
        command.arg("--check");
    }
    let output = match crate::client::bounded_output(command, CHECKER_TIMEOUT) {
        Ok(output) => output,
        Err(error) => {
            return Checker::CouldNotCheck(format!(
                "wrkslots strict-provision couldn't run: {error}"
            ))
        }
    };
    let stderr = String::from_utf8_lossy(&output.stderr);
    if !output.status.success() {
        if let Some(reason) = typed_refusal(output.status.code(), &stderr) {
            return Checker::Refused(reason);
        }
        let detail = stderr.trim();
        let detail: String = detail.chars().take(2000).collect();
        return Checker::CouldNotCheck(format!(
            "wrkslots strict-provision exited {}{}",
            output
                .status
                .code()
                .map(|code| code.to_string())
                .unwrap_or_else(|| "on a signal".to_owned()),
            if detail.is_empty() {
                " with nothing on stderr".to_owned()
            } else {
                format!(": {detail}")
            }
        ));
    }
    let document: serde_json::Value = match serde_json::from_slice(&output.stdout) {
        Ok(document) => document,
        Err(error) => {
            return Checker::CouldNotCheck(format!(
                "wrkslots strict-provision gave no JSON: {error}"
            ))
        }
    };
    // A success that doesn't name this slot, its directory and its
    // build cache proved nothing, however cleanly it exited.
    if document["strict_disk"] != serde_json::json!(true)
        || document["slot"].as_str() != Some(slot)
        || !document["slot_dir"]
            .as_str()
            .is_some_and(|p| Path::new(p).is_absolute())
        || !document["build_cache"]
            .as_str()
            .is_some_and(|p| Path::new(p).is_absolute())
    {
        return Checker::CouldNotCheck(format!(
            "wrkslots strict-provision didn't prove slot {slot}: {document}"
        ));
    }
    // `--check` creates nothing, so it has to verify the cargo
    // directory it skips creating; agentctl looks for itself rather
    // than trusting a checker that may predate that rule. A slot
    // with a link and no cache is unprovisioned, provably.
    let cargo = Path::new(document["build_cache"].as_str().unwrap_or_default()).join("cargo");
    if !cargo.is_dir() {
        return Checker::Refused(format!(
            "{} is absent; strict-provision would create it",
            cargo.display()
        ));
    }
    Checker::Proved(document)
}

/// One strict lane creation, prepared before anything is provisioned.
///
/// Planning parses the declaration and names the slot, and that's
/// all it does. The caller resolves the launch through the slot
/// manager next — which is where a directory imitating the `slots`
/// convention inside a checkout gets refused — and only a resolved
/// launch reaches [`provision`], so provisioning can't create a
/// cache and a link for a slot the lane wasn't standing in.
#[derive(Clone, Debug)]
pub(crate) struct CreationPlan {
    pub(crate) project: PathBuf,
    pub(crate) slot: String,
    /// The directory the slot was derived from, when the caller
    /// named no slot. It rides into the launch so the resolver can
    /// make the slot manager agree this is the slot it keeps there.
    pub(crate) derived_slot_path: Option<PathBuf>,
}

/// Plan one lane creation, or `None` when the workspace isn't strict
/// or the launch is the designated coordinator.
///
/// Every created agent gets a slot, sub-coordinators included. The
/// designated top coordinator is the one named, temporary exception.
pub(crate) fn plan_creation(
    registry: &Path,
    cwd: &Path,
    agent_name: &str,
    slot: Option<&str>,
    project_box: bool,
) -> Result<Option<CreationPlan>> {
    if designated_coordinator(registry).as_deref() == Some(agent_name) {
        return Ok(None);
    }
    let Some(project) = strict_project(registry, cwd)? else {
        return Ok(None);
    };
    if project_box {
        return Err(fail(
            "strict disk mode refuses a lane in a project box: a box isn't a registered slot. Create an image slot and pass --slot, or start inside worktrees/slots/<name>",
        ));
    }
    let (slot, derived_slot_path) = match slot {
        Some(slot) => (slot.to_owned(), None),
        None => {
            let (slot, path) = crate::subagents::slot_from_cwd(cwd).ok_or_else(|| {
                fail(format!(
                    "strict disk mode refuses a lane without a slot: {} isn't inside one. Create an image slot with wrkslots, then pass --slot NAME or start inside worktrees/slots/<name>",
                    cwd.display()
                ))
            })?;
            (slot, Some(path))
        }
    };
    Ok(Some(CreationPlan {
        project,
        slot,
        derived_slot_path,
    }))
}

/// Provision a prepared lane's slot, after the resolver proved it.
///
/// `resolved` is the directory the slot manager keeps the slot at,
/// where a resolver ran; a checker naming another directory refuses
/// the launch rather than boxing the lane somewhere else. Creation
/// fails closed on every checker answer but a proof, though it
/// still says which kind of answer it got.
pub(crate) fn provision(
    registry: &Path,
    plan: &CreationPlan,
    executable: Option<&Path>,
    resolved: Option<&Path>,
) -> Result<()> {
    match ask_wrkslots(registry, &plan.project, &plan.slot, false, executable) {
        Checker::Proved(document) => {
            if let Some(resolved) = resolved {
                let named = Path::new(document["slot_dir"].as_str().unwrap_or_default());
                let named = std::fs::canonicalize(named).unwrap_or_else(|_| named.to_path_buf());
                if named != resolved {
                    return Err(fail(format!(
                        "strict disk mode couldn't be checked: wrkslots provisioned slot {:?} at {}, but the slot manager keeps it at {}",
                        plan.slot,
                        named.display(),
                        resolved.display()
                    )));
                }
            }
            Ok(())
        }
        Checker::Refused(reason) => Err(fail(format!(
            "strict disk mode refused this lane: {reason}"
        ))),
        Checker::CouldNotCheck(reason) => Err(fail(format!(
            "strict disk mode couldn't be checked: {reason}"
        ))),
    }
}

/// Plan and provision in one step, for a caller with an explicit
/// slot and no resolver of its own (the trampoline, whose child
/// start resolves and provisions again before any record stands).
pub(crate) fn gate_creation(
    registry: &Path,
    cwd: &Path,
    agent_name: &str,
    slot: Option<&str>,
    project_box: bool,
) -> Result<Option<String>> {
    let Some(plan) = plan_creation(registry, cwd, agent_name, slot, project_box)? else {
        return Ok(None);
    };
    provision(registry, &plan, None, None)?;
    Ok(Some(plan.slot))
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
    /// Opt-in suspension, reached only by a provable violation aged
    /// past the grace period.
    PauseOwed,
}

/// Classify one live registry record.
///
/// The caller has already read the record's lifecycle, so only a
/// running or starting lane reaches here; a stopped, stopping or
/// failed record isn't judged at all. The designated coordinator
/// and a cloud agent are the named false positives. A headless lane
/// isn't one any more — #3328 gave it a slot, so it's judged like
/// any other lane — and neither is a grace period, which the ladder
/// applies to a violation's age rather than hiding the violation.
pub(crate) fn classify(
    agent: &str,
    top_coordinator: bool,
    cloud: bool,
    slot: Option<&str>,
    provision: Option<Checker>,
    now: i64,
) -> Option<Violation> {
    if top_coordinator || cloud {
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
        Some(Checker::Proved(_)) => None,
        Some(Checker::Refused(reason)) => Some(Violation {
            agent: agent.into(),
            kind: "slot-not-provisioned",
            confidence: Confidence::Provable,
            evidence: reason,
            fix: format!("migrate {slot} into an image and run wrkslots strict-provision {slot}"),
            first_seen: now,
        }),
        Some(Checker::CouldNotCheck(reason)) => Some(Violation {
            agent: agent.into(),
            kind: "could-not-check",
            confidence: Confidence::CouldNotCheck,
            evidence: reason,
            fix: "fix the checker before judging the lane".into(),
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
/// processes or a helper shell can look exactly like a leak.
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

/// Whether a record is a live lane this detector may judge.
///
/// The lifecycle decides, and only `running` and `starting` count:
/// a stopping lane is already leaving, and a stopped, archived or
/// failed record is history. An unreadable or missing lifecycle
/// proves no live lane either.
fn live(record: &serde_json::Value) -> bool {
    matches!(record["lifecycle"].as_str(), Some("running" | "starting"))
}

/// Whether a record is a headless wrapper lane, as its adapter says.
fn headless(record: &serde_json::Value) -> bool {
    record["adapter"].as_str() == Some(crate::headless::ADAPTER)
}

fn cloud(record: &serde_json::Value) -> bool {
    record["adapter"].as_str() == Some("agentcloud")
        || record["harness"].as_str() == Some("agentcloud")
}

/// One absolute path a record holds, where it holds one at all.
///
/// Detection reads the record as raw JSON, so a relative or empty
/// spelling proves nothing here however the typed loader would have
/// judged it; it counts as absent rather than naming a project
/// relative to whoever runs the check.
fn recorded_path(record: &serde_json::Value, key: &str) -> Option<PathBuf> {
    record[key]
        .as_str()
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
}

fn canonical(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// Judge the slot one record actually holds, in its own project.
///
/// A slot name isn't an identity. Records legitimately carry slots
/// from another project (`--slot-project`, or a pre-strict record
/// revived under no strict rules), and names like `lane1` collide
/// across projects easily, so asking the registry's project about
/// the name would clear a plain foreign slot whenever a provisioned
/// namesake stood at home, and just as easily age a provisioned
/// foreign lane toward a freeze for a namesake nobody provisioned.
/// The record's `slot_project` therefore decides who gets asked,
/// with the root holding its `slot_path` standing in for an older
/// record that holds only the path, and a self-referential project
/// healed the way revive and restore heal one (#1140). A record
/// holding neither can't be checked at all: a namesake's answer
/// isn't evidence about this lane, and could-not-check never ages
/// into a freeze.
///
/// The path still has to agree with the proof. The recorded project
/// keeping that slot somewhere else proves a directory this lane
/// isn't standing in, which is a provable fact about the lane
/// rather than a checker that couldn't answer.
fn record_provision(registry: &Path, record: &serde_json::Value, slot: &str) -> Checker {
    let slot_path = recorded_path(record, "slot_path");
    let project = recorded_path(record, "slot_project").and_then(|project| {
        // A self-referential recording names the slot directory as
        // its own root, so forcing it would read the slot's config
        // copy; the real root is the one holding the slot.
        match &slot_path {
            Some(path) if canonical(&project) == canonical(path) => {
                crate::subagents::discovered_slot_project(path)
            }
            _ => Some(project),
        }
    });
    let Some(project) = project.or_else(|| {
        slot_path
            .as_deref()
            .and_then(crate::subagents::discovered_slot_project)
    }) else {
        return Checker::CouldNotCheck(format!(
            "the record names slot {slot:?} but no slot_project or slot_path this check can judge, and a namesake slot in the registry's project proves nothing about this lane"
        ));
    };
    match ask_wrkslots(registry, &project, slot, true, None) {
        Checker::Proved(document) => {
            let named = Path::new(document["slot_dir"].as_str().unwrap_or_default());
            match &slot_path {
                Some(path) if canonical(named) != canonical(path) => {
                    Checker::Refused(format!(
                        "the record keeps slot {slot:?} at {}, but {} keeps it at {}; the proof is for another directory, so this lane's slot isn't the provisioned one",
                        path.display(),
                        project.display(),
                        named.display()
                    ))
                }
                _ => Checker::Proved(document),
            }
        }
        answer => answer,
    }
}

pub(crate) fn detect(
    registry: &Path,
    now: i64,
    grace_secs: i64,
    pause_opt_in: bool,
) -> Result<serde_json::Value> {
    if grace_secs < 0 {
        return Err(fail("--grace-secs must not be negative"));
    }
    // The parsed declaration answers first, exactly as creation
    // reads it. A project that never declared strict mode, or
    // declared it off, isn't asked for a wrkslots at all, so
    // strict-check works where none is configured or current. The
    // registry's project decides only whether this registry is
    // strict; each lane's own record decides which project gets
    // asked about its slot.
    let standing = registry.parent().unwrap_or(registry);
    if strict_project(registry, standing)?.is_none() {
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
    let mut entries: Vec<PathBuf> = match std::fs::read_dir(&agents) {
        Ok(entries) => entries
            .map(|entry| {
                entry
                    .map(|entry| entry.path())
                    .map_err(|e| fail(e.to_string()))
            })
            .collect::<Result<Vec<_>>>()?,
        // A registry with no agents directory holds no lanes.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(error) => return Err(fail(error.to_string())),
    };
    entries.sort();
    for path in entries {
        let Ok(text) = std::fs::read_to_string(path.join("agent.json")) else {
            continue;
        };
        let Ok(record) = serde_json::from_str::<serde_json::Value>(&text) else {
            continue;
        };
        if !live(&record) {
            continue;
        }
        let name = record["name"].as_str().unwrap_or_default();
        if name.is_empty() {
            continue;
        }
        let slot = record["slot"].as_str().filter(|slot| !slot.is_empty());
        let exempt = top.as_deref() == Some(name) || cloud(&record);
        // Detection creates nothing: --check, in the record's own
        // project, and only for a live lane it may actually judge.
        let provision = if exempt {
            None
        } else {
            slot.map(|slot| record_provision(registry, &record, slot))
        };
        if let Some(v) = classify(
            name,
            top.as_deref() == Some(name),
            cloud(&record),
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
                "headless": headless(&record),
                "lifecycle": record["lifecycle"],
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
        "pause": if pause_opt_in { "opt-in freeze of a recorded agent_scope for provable aged violations" } else { "default off" }}),
    )
}

fn record_pid(record: &serde_json::Value) -> Option<u64> {
    ["harness_identity", "custom_process_identity"]
        .iter()
        .find_map(|key| record[*key]["pid"].as_u64())
}

fn scope_of(record: &serde_json::Value) -> std::result::Result<String, String> {
    // Only the scope agentctl recorded for this one agent may
    // freeze. Launch records one for an unslotted interactive pane
    // alone, so a slotted lane in its wrkslots scope and a headless
    // lane in its wrapper unit both refuse here by name; nothing
    // proves either unit holds this lane and nobody else.
    let recorded = record["agent_scope"].as_str().ok_or(
        "the record holds no agent_scope, which launch records for an unslotted interactive pane alone; a slotted or headless lane isn't frozen",
    )?;
    let pid = record_pid(record).ok_or("record pins no harness process")?;
    let cgroup = crate::agent_scope::cgroup(pid).ok_or("harness cgroup couldn't be read")?;
    let unit = cgroup
        .trim()
        .rsplit('/')
        .next()
        .filter(|unit| unit.ends_with(".scope"))
        .ok_or("harness isn't in a scope")?
        .to_owned();
    // A session scope, or a launcher slice a harness moved itself
    // into, would pause neighbours, so it refuses by name.
    if recorded != unit {
        return Err(format!(
            "harness sits in {unit}, not its recorded agent_scope {recorded}; refusing to freeze neighbours"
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
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::{AtomicU64, Ordering};

    static SEQUENCE: AtomicU64 = AtomicU64::new(0);

    struct Project {
        root: PathBuf,
        registry: PathBuf,
    }

    impl Project {
        fn new(config: &str) -> Self {
            let root = std::env::temp_dir().join(format!(
                "strict-disk-{}-{}",
                std::process::id(),
                SEQUENCE.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = std::fs::remove_dir_all(&root);
            let registry = root.join(".agentctl");
            std::fs::create_dir_all(root.join("bin")).unwrap();
            std::fs::create_dir_all(&registry).unwrap();
            std::fs::write(root.join(".wrkslots.yml"), config).unwrap();
            Self { root, registry }
        }

        fn config(&self, config: &str) {
            std::fs::write(self.root.join(".wrkslots.yml"), config).unwrap();
        }

        /// Install a fake checker as the team folder's wrkslots, and
        /// return the log it appends its argv to.
        fn checker(&self, body: &str) -> PathBuf {
            let log = self.root.join("checker-calls");
            let fake = self.root.join("bin/wrkslots");
            std::fs::write(
                &fake,
                format!(
                    "#!/bin/sh\necho \"$@\" >> {:?}\n{body}\n",
                    log.display().to_string()
                ),
            )
            .unwrap();
            std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
            log
        }

        /// A checker that proves slot s1 the way wrkslots does,
        /// creating the cargo directory only when it may.
        fn proving_checker(&self) -> PathBuf {
            let slot = self.root.join("worktrees/slots/s1");
            let cache = self.root.join("cache/s1");
            std::fs::create_dir_all(&slot).unwrap();
            self.checker(&format!(
                "case \" $* \" in *\" --check \"*) ;; *) mkdir -p {cache:?}/cargo ;; esac\n\
                 echo '{{\"strict_disk\":true,\"slot\":\"s1\",\"slot_dir\":{slot:?},\"build_cache\":{cache:?}}}'",
                slot = slot.display().to_string(),
                cache = cache.display().to_string(),
            ))
        }

        /// A live lane holding this project's own s1, recorded the
        /// way a launch records one. A bare slot name wouldn't do:
        /// detection can't judge one, so a fixture holding only the
        /// name would test the refusal to ask rather than the answer.
        fn slotted(&self, adapter: &str) -> serde_json::Value {
            serde_json::json!({
                "name": "lane", "lifecycle": "running", "adapter": adapter,
                "slot": "s1",
                "slot_project": self.root.display().to_string(),
                "slot_path": self.root.join("worktrees/slots/s1").display().to_string(),
            })
        }

        fn record(&self, record: serde_json::Value) {
            let name = record["name"].as_str().unwrap().to_owned();
            let directory = self.registry.join("agents").join(name);
            std::fs::create_dir_all(&directory).unwrap();
            std::fs::write(directory.join("agent.json"), record.to_string()).unwrap();
        }
    }

    impl Drop for Project {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn only_provable_violations_escalate() {
        let provable = classify("a", false, false, None, None, 100).unwrap();
        assert_eq!(ladder(&provable, 100, 3600, true), Ladder::Notice);
        assert_eq!(ladder(&provable, 3699, 3600, true), Ladder::Louder);
        assert_eq!(ladder(&provable, 3700, 3600, true), Ladder::PauseOwed);
        assert_eq!(ladder(&provable, 99999, 3600, false), Ladder::Louder);
        let inferred = inferred("a", "open files".into(), 100);
        assert_eq!(ladder(&inferred, 99999, 3600, true), Ladder::Notice);
        let unknown = classify(
            "a",
            false,
            false,
            Some("s"),
            Some(Checker::CouldNotCheck("traceback".into())),
            100,
        )
        .unwrap();
        assert_eq!(unknown.kind, "could-not-check");
        assert_eq!(ladder(&unknown, 99999, 3600, true), Ladder::Notice);
    }

    #[test]
    fn exemptions_never_appear() {
        assert!(classify("a", true, false, None, None, 0).is_none());
        assert!(classify("a", false, true, None, None, 0).is_none());
        // A headless lane is judged: #3328 gave it a slot, and the
        // detector reads its adapter rather than assuming one.
        assert!(headless(&serde_json::json!({"adapter": "harness-wrapper"})));
        assert!(classify("a", false, false, None, None, 0).is_some());
    }

    #[test]
    fn the_declaration_is_parsed_not_scanned() {
        let project = Project::new("schema: 2\n");
        let answer = |project: &Project| {
            declaration(&project.registry, &project.root)
                .map(|found| found.map(|(_, answer)| answer))
        };
        for (config, expected) in [
            ("schema: 2\n", Declaration::Absent),
            ("# strict_disk: true\nschema: 2\n", Declaration::Absent),
            ("notes: \"strict_disk: true\"\n", Declaration::Absent),
            ("nested:\n  strict_disk: true\n", Declaration::Absent),
            ("", Declaration::Absent),
            ("strict_disk: false # true\n", Declaration::Off),
            ("strict_disk: FALSE\n", Declaration::Off),
            ("strict_disk: true\n", Declaration::On),
            ("strict_disk: True # on purpose\n", Declaration::On),
            ("'strict_disk': TRUE\n", Declaration::On),
            ("\"strict\\u005fdisk\": true\n", Declaration::On),
            ("{\"strict_disk\": true}\n", Declaration::On),
        ] {
            project.config(config);
            assert_eq!(answer(&project).unwrap(), Some(expected), "{config:?}");
        }
        // Anything but a boolean refuses by name, and so does a file
        // wrkslots itself wouldn't read.
        for config in [
            "strict_disk: yes\n",
            "strict_disk: \"true\"\n",
            "strict_disk: null\n",
            "strict_disk: 1\n",
            "strict_disk: true\nstrict_disk: false\n",
            "- strict_disk\n",
            "strict_disk: [true\n",
        ] {
            project.config(config);
            assert!(answer(&project).is_err(), "{config:?} read as an answer");
        }
    }

    #[test]
    fn a_slot_copy_cant_defeat_the_registrys_project() {
        let project = Project::new("strict_disk: true\n");
        project.proving_checker();
        let slot = project.root.join("worktrees/slots/s1");
        // The lane writes copies saying nothing, then saying off;
        // the registry's project decides either way, and the slot
        // it derives carries the directory it was derived from.
        for copy in ["schema: 2\n", "strict_disk: false\n"] {
            std::fs::write(slot.join(".wrkslots.yml"), copy).unwrap();
            let plan = plan_creation(&project.registry, &slot, "lane", None, false)
                .unwrap()
                .expect("the registry's project is strict");
            assert_eq!(plan.project, project.root);
            assert_eq!(plan.slot, "s1");
            assert_eq!(
                plan.derived_slot_path.as_deref(),
                Some(std::fs::canonicalize(&slot).unwrap().as_path())
            );
        }
        // And the converse: a slot copy can't invent strict mode
        // for a project that declared it off.
        project.config("strict_disk: false\n");
        std::fs::write(slot.join(".wrkslots.yml"), "strict_disk: true\n").unwrap();
        assert!(plan_creation(&project.registry, &slot, "lane", None, false)
            .unwrap()
            .is_none());
        assert_eq!(
            detect(&project.registry, 100, 3600, true).unwrap()["strict_disk"],
            false
        );
    }

    #[test]
    fn creation_gate_refuses_and_provisions() {
        let project = Project::new("strict_disk: true\n");
        let calls = project.proving_checker();
        // No slot and a project box refuse by name, headless included:
        // the gate is the same one, and planning asked wrkslots nothing.
        assert!(
            plan_creation(&project.registry, &project.root, "lane", None, false)
                .unwrap_err()
                .to_string()
                .contains("without a slot")
        );
        assert!(plan_creation(&project.registry, &project.root, "lane", Some("s1"), true).is_err());
        assert!(!calls.exists(), "planning provisioned something");
        // A sub-coordinator is a lane here; only the designated name passes.
        assert_eq!(
            gate_creation(
                &project.registry,
                &project.root,
                "sub-coord",
                Some("s1"),
                false
            )
            .unwrap(),
            Some("s1".into())
        );
        assert!(project.root.join("cache/s1/cargo").is_dir());
        std::fs::write(
            project.registry.join("coordinator.json"),
            r#"{"name":"top"}"#,
        )
        .unwrap();
        assert_eq!(
            gate_creation(&project.registry, &project.root, "top", None, false).unwrap(),
            None
        );
        // A checker naming another directory than the resolver proved
        // refuses the launch.
        let plan = plan_creation(&project.registry, &project.root, "lane", Some("s1"), false)
            .unwrap()
            .unwrap();
        let error = provision(&project.registry, &plan, None, Some(&project.root))
            .unwrap_err()
            .to_string();
        assert!(error.contains("keeps it at"), "{error}");
    }

    #[test]
    fn detection_asks_nothing_of_a_project_that_isnt_strict() {
        // No wrkslots configured at all, then one that would explode:
        // absence and false answer from the declaration alone.
        let project = Project::new("schema: 2\n");
        project.record(serde_json::json!({
            "name": "lane", "lifecycle": "running", "adapter": "herdr"}));
        for config in ["schema: 2\n", "strict_disk: false\n"] {
            project.config(config);
            let report = detect(&project.registry, 100, 3600, true).unwrap();
            assert_eq!(
                report,
                serde_json::json!({"strict_disk": false, "violations": []})
            );
        }
        let calls = project.checker("echo Traceback >&2; exit 1");
        assert_eq!(
            detect(&project.registry, 100, 3600, true).unwrap()["strict_disk"],
            false
        );
        assert!(
            !calls.exists(),
            "a non-strict project was asked for a checker"
        );
    }

    #[test]
    fn a_broken_checker_never_ages_into_a_freeze() {
        for body in [
            // A traceback, a usage error, a corrupt-config refusal,
            // silence, and JSON that proves nothing.
            "echo 'Traceback (most recent call last)' >&2; echo 'KeyError: slot' >&2; exit 1",
            "echo 'error: unrecognized arguments: strict-provision' >&2; exit 2",
            "echo 'REFUSED: configuration is malformed: line 3' >&2; exit 3",
            "exit 75",
            "echo 'not json'",
            "echo '{\"strict_disk\":true}'",
            "echo '{\"strict_disk\":true,\"slot\":\"other\",\"slot_dir\":\"/x\",\"build_cache\":\"/y\"}'",
        ] {
            let project = Project::new("strict_disk: true\n");
            project.checker(body);
            project.record(project.slotted("harness-wrapper"));
            let report = detect(&project.registry, 100, 3600, true).unwrap();
            let violation = &report["violations"][0];
            assert_eq!(violation["kind"], "could-not-check", "{body}: {report}");
            assert_eq!(violation["confidence"], "couldnotcheck", "{body}");
            assert_eq!(violation["headless"], true, "{body}");
            // Aged far past the grace period with pause opted in, it
            // still only notices and freezes nothing.
            let report = detect(&project.registry, 999_999, 3600, true).unwrap();
            assert_eq!(report["violations"][0]["ladder"], "notice", "{body}: {report}");
            assert_eq!(report["violations"][0]["paused"], serde_json::Value::Null);
        }
        // A missing checker is the same answer, not a refusal.
        let project = Project::new("strict_disk: true\n");
        project.record(project.slotted("herdr"));
        let report = detect(&project.registry, 100, 3600, true).unwrap();
        assert_eq!(
            report["violations"][0]["kind"], "could-not-check",
            "{report}"
        );
        assert!(
            report["violations"][0]["evidence"]
                .as_str()
                .unwrap()
                .contains("no wrkslots is configured"),
            "{report}"
        );
    }

    #[test]
    fn detection_judges_live_lanes_and_verifies_the_cargo_directory() {
        let project = Project::new("strict_disk: true\n");
        let calls = project.proving_checker();
        for (name, lifecycle) in [
            ("stopped-lane", "stopped"),
            ("stopping-lane", "stopping"),
            ("failed-lane", "launch_failed"),
            ("archived-lane", "archived"),
        ] {
            project.record(serde_json::json!({
                "name": name, "lifecycle": lifecycle, "adapter": "herdr"}));
        }
        project.record(serde_json::json!({
            "name": "cloud", "lifecycle": "running",
            "adapter": "agentcloud", "harness": "agentcloud"}));
        project.record(project.slotted("harness-wrapper"));
        // The link stands and the checker says proved, but --check
        // created no cargo directory, so the slot is unprovisioned.
        let report = detect(&project.registry, 100, 3600, false).unwrap();
        let violations = report["violations"].as_array().unwrap();
        assert_eq!(violations.len(), 1, "{report}");
        assert_eq!(violations[0]["agent"], "lane");
        assert_eq!(violations[0]["kind"], "slot-not-provisioned");
        assert_eq!(violations[0]["confidence"], "provable");
        assert!(violations[0]["evidence"]
            .as_str()
            .unwrap()
            .contains("/cargo is absent"));
        assert!(
            !project.root.join("cache/s1/cargo").exists(),
            "--check created it"
        );
        // Provisioned for real, the same live headless lane is clean,
        // and detection only ever asked with --check.
        std::fs::create_dir_all(project.root.join("cache/s1/cargo")).unwrap();
        let report = detect(&project.registry, 200, 3600, false).unwrap();
        assert_eq!(report["violations"], serde_json::json!([]), "{report}");
        let asked = std::fs::read_to_string(&calls).unwrap();
        assert!(
            asked.lines().all(|line| line.ends_with("--check")),
            "{asked}"
        );
        // A typed refusal is provable, and the grace period is the
        // ladder's: louder inside it, a pause owed only past it.
        project.checker("echo \"REFUSED: slot s1 at /x isn't on an image mount\" >&2; exit 3");
        let report = detect(&project.registry, 300, 3600, true).unwrap();
        assert_eq!(report["violations"][0]["ladder"], "notice", "{report}");
        let report = detect(&project.registry, 400, 3600, true).unwrap();
        assert_eq!(report["violations"][0]["ladder"], "louder", "{report}");
        let report = detect(&project.registry, 3900, 3600, true).unwrap();
        assert_eq!(report["violations"][0]["ladder"], "pauseowed", "{report}");
        assert!(detect(&project.registry, 400, -1, true).is_err());
    }

    #[test]
    fn detection_judges_the_records_own_slot_not_a_namesake() {
        // Both directions of the collision. The lane holds s1 in a
        // foreign project while the registry's project holds an s1
        // of its own, and the checker answers by --project-root, so
        // asking at home would get exactly the wrong answer twice.
        fn proof(slot: &Path, cache: &Path) -> String {
            format!(
                "echo '{{\"strict_disk\":true,\"slot\":\"s1\",\"slot_dir\":{:?},\"build_cache\":{:?}}}'",
                slot.display().to_string(),
                cache.display().to_string()
            )
        }
        fn refusal(root: &Path) -> String {
            format!(
                "echo \"REFUSED: slot s1 at {} isn't on an image mount\" >&2; exit 3",
                root.join("worktrees/slots/s1").display()
            )
        }
        let project = Project::new("strict_disk: true\n");
        std::fs::create_dir_all(project.root.join("foreign")).unwrap();
        // Discovery canonicalises, so the fixture does too; a
        // symlinked temp directory would otherwise spell the same
        // project two ways and the checker would answer at home.
        let foreign = std::fs::canonicalize(project.root.join("foreign")).unwrap();
        for root in [&project.root, &foreign] {
            std::fs::create_dir_all(root.join("worktrees/slots/s1")).unwrap();
            std::fs::create_dir_all(root.join("cache/s1/cargo")).unwrap();
            std::fs::write(root.join(".wrkslots.yml"), "strict_disk: true\n").unwrap();
        }
        let home_proof = proof(
            &project.root.join("worktrees/slots/s1"),
            &project.root.join("cache/s1"),
        );
        let foreign_proof = proof(
            &foreign.join("worktrees/slots/s1"),
            &foreign.join("cache/s1"),
        );
        let lane = |extra: serde_json::Value| {
            let mut record = serde_json::json!({
                "name": "lane", "lifecycle": "running",
                "adapter": "herdr", "slot": "s1",
            });
            record
                .as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            record
        };
        project.record(lane(serde_json::json!({
            "slot_project": foreign.display().to_string(),
            "slot_path": foreign.join("worktrees/slots/s1").display().to_string(),
        })));
        let checker = |abroad: &str, home: &str| {
            project.checker(&format!(
                "if [ \"$2\" = {:?} ]; then {abroad}; else {home}; fi",
                foreign.display().to_string()
            ))
        };
        // A plain foreign slot isn't cleared by the provisioned
        // namesake at home.
        let calls = checker(&refusal(&foreign), &home_proof);
        let report = detect(&project.registry, 100, 3600, true).unwrap();
        assert_eq!(
            report["violations"].as_array().unwrap().len(),
            1,
            "{report}"
        );
        assert_eq!(report["violations"][0]["kind"], "slot-not-provisioned");
        assert_eq!(report["violations"][0]["confidence"], "provable");
        assert!(
            report["violations"][0]["evidence"]
                .as_str()
                .unwrap()
                .contains(&foreign.join("worktrees/slots/s1").display().to_string()),
            "{report}"
        );
        // And a provisioned foreign lane doesn't collect a provable
        // violation, aged toward a freeze, for the plain namesake.
        checker(&foreign_proof, &refusal(&project.root));
        let report = detect(&project.registry, 999_999, 3600, true).unwrap();
        assert_eq!(report["violations"], serde_json::json!([]), "{report}");
        // An older record holding only the path, and one whose
        // project names the slot itself, both reach the root holding
        // the slot rather than the registry's.
        for extra in [
            serde_json::json!({
                "slot_path": foreign.join("worktrees/slots/s1").display().to_string(),
            }),
            serde_json::json!({
                "slot_project": foreign.join("worktrees/slots/s1").display().to_string(),
                "slot_path": foreign.join("worktrees/slots/s1").display().to_string(),
            }),
        ] {
            project.record(lane(extra));
            let report = detect(&project.registry, 200, 3600, true).unwrap();
            assert_eq!(report["violations"], serde_json::json!([]), "{report}");
        }
        // The path still has to agree: the foreign project proving
        // s1 somewhere else proves a directory this lane isn't in.
        project.record(lane(serde_json::json!({
            "slot_project": foreign.display().to_string(),
            "slot_path": foreign.join("worktrees/slots/s1").display().to_string(),
        })));
        std::fs::create_dir_all(foreign.join("worktrees/slots/other")).unwrap();
        checker(
            &proof(
                &foreign.join("worktrees/slots/other"),
                &foreign.join("cache/s1"),
            ),
            &home_proof,
        );
        let report = detect(&project.registry, 300, 3600, true).unwrap();
        assert_eq!(
            report["violations"][0]["kind"], "slot-not-provisioned",
            "{report}"
        );
        assert!(
            report["violations"][0]["evidence"]
                .as_str()
                .unwrap()
                .contains("another directory"),
            "{report}"
        );
        // Every question went to the record's own project.
        let asked = std::fs::read_to_string(&calls).unwrap();
        assert!(
            asked.lines().all(|line| {
                line == format!(
                    "--project-root {} strict-provision s1 --check",
                    foreign.display()
                )
            }),
            "{asked}"
        );
        // A bare name can't be judged at all, and no namesake gets
        // asked in its place.
        project.record(lane(serde_json::json!({})));
        let report = detect(&project.registry, 999_999, 3600, true).unwrap();
        assert_eq!(
            report["violations"][0]["kind"], "could-not-check",
            "{report}"
        );
        assert_eq!(report["violations"][0]["ladder"], "notice", "{report}");
        assert_eq!(std::fs::read_to_string(&calls).unwrap(), asked);
    }

    #[test]
    fn a_lane_with_no_recorded_scope_refuses_the_freeze_by_name() {
        // Launch records agent_scope for an unslotted interactive
        // pane alone, so the slotted and headless shapes have no
        // unit this check may freeze, whatever scope or service the
        // harness actually sits in.
        for record in [
            serde_json::json!({"slot": "s1", "adapter": "herdr",
                               "harness_identity": {"pid": 424242}}),
            serde_json::json!({"slot": "s1", "adapter": "harness-wrapper",
                               "harness_identity": {"pid": 424242}}),
        ] {
            let reason = scope_of(&record).expect_err("no recorded scope");
            assert!(reason.contains("holds no agent_scope"), "{reason}");
            assert!(reason.contains("isn't frozen"), "{reason}");
        }
    }
}
