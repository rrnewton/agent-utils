//! After a restore: the deterministic "I'm back" summary and catch-up prompts (#746).
//!
//! The summary is the same fixed text the coordinator's own notice carries, posted to
//! every other registry that names the coordinator (its chat bridges), and each agent
//! the restore revived gets one standard catch-up prompt. Everything is queued with
//! `queue_identified`, never drained: a restore must not sit inside a send while a lane
//! is mid-turn. Each kind carries a supersede key (#1372, on #1156), so a later
//! epoch's prompt replaces an earlier epoch's still-undelivered one untyped instead
//! of stacking in the inbox; the per-epoch message ID (#3039) still makes a
//! same-epoch rerun a no-op, while a user-manager restart in the same boot gets
//! identities of its own.
//! is mid-turn, and a message that matters arrives with the next drain. Agents are
//! addressed in the report's own order, which the restore built managers-first.

use std::path::Path;

use serde_json::{json, Value};

use crate::agent::SendKind;
use crate::restore::{resume_brief_template, RestoreConfig, RestoreEpoch};
use crate::subagents::{ManagedAgents, ManagedApi};

/// One queued message's outcome, as the report records it.
fn queued(
    name: &str,
    message_id: &str,
    result: crate::subagents::Result<crate::agent::QueueResult>,
) -> Value {
    match result {
        Ok(result) => json!({
            "name": name,
            "action": "queued",
            "message_id": message_id,
            "outcome": json!(result)["outcome"],
        }),
        Err(error) => json!({
            "name": name,
            "action": "refused",
            "message_id": message_id,
            "reason": error.to_string(),
        }),
    }
}

/// The epoch-scoped stable ID of one after-restore message (#3039).
fn message_id(kind: &str, epoch: &RestoreEpoch, name: &str) -> String {
    format!("restore-{kind}-{}-{name}", epoch.message_key())
}

/// Post the restore summary to each bridge registry and queue each revived agent's
/// catch-up prompt. Returns the per-message outcomes for the report. Never blocks on
/// a pane and never fails the restore: every refusal is recorded, not raised.
pub fn after_restore<A: ManagedApi + ?Sized>(
    client: &A,
    registry: &Path,
    config: &RestoreConfig,
    report: &Value,
    summary: Option<&str>,
    epoch: &RestoreEpoch,
) -> Value {
    let mut bridges = Vec::new();
    if let Some(summary) = summary {
        for other in &config.also_registered {
            let id = message_id("imback", epoch, &other.name);
            let result = (|| -> crate::subagents::Result<crate::agent::QueueResult> {
                let manager = ManagedAgents::new(client, &other.registry)?;
                manager.queue_identified_kind(
                    &other.name,
                    summary,
                    None,
                    Some("restore-imback"),
                    Some(&id),
                    SendKind::Restore,
                )
            })();
            bridges.push(queued(&other.name, &id, result));
        }
    }
    let mut catch_up = Vec::new();
    match ManagedAgents::new(client, registry) {
        Err(error) => catch_up.push(json!({
            "name": registry.display().to_string(),
            "action": "refused",
            "reason": error.to_string(),
        })),
        Ok(manager) => {
            let rows = report["agents"].as_array().cloned().unwrap_or_default();
            for row in rows.iter().filter(|row| {
                matches!(
                    row["action"].as_str(),
                    Some("revived" | "revived-fresh" | "promoted")
                )
            }) {
                let Some(name) = row["name"].as_str() else {
                    continue;
                };
                let id = message_id("catchup", epoch, name);
                let text = catch_up_text(name, row, report, epoch);
                catch_up.push(queued(
                    name,
                    &id,
                    manager.queue_identified_kind(
                        name,
                        &text,
                        None,
                        Some("restore-catchup"),
                        Some(&id),
                        // Catch-up is work, beside the notices.
                        SendKind::Brief,
                    ),
                ));
            }
        }
    }
    json!({"bridges": bridges, "catch_up": catch_up})
}

/// Queue the configured resume brief once per revived or promoted lane
/// (#1131), under a per-epoch message ID a same-epoch rerun recognises
/// (#3039). Returns the per-lane outcomes for the report, or
/// `Value::Null` when no template is in force. Skipped, excluded, and
/// refused lanes receive nothing: they never came back to brief. The
/// coordinator gets the recovery notice, not a brief.
pub fn resume_briefs<A: ManagedApi + ?Sized>(
    client: &A,
    registry: &Path,
    config: &RestoreConfig,
    report: &Value,
    epoch: &RestoreEpoch,
) -> Value {
    let Some(template) = resume_brief_template(config) else {
        return Value::Null;
    };
    let manager = match ManagedAgents::new(client, registry) {
        Ok(manager) => manager,
        Err(error) => {
            return json!([{
                "name": registry.display().to_string(),
                "action": "refused",
                "reason": error.to_string(),
            }]);
        }
    };
    let rows = report["agents"].as_array().cloned().unwrap_or_default();
    let mut briefs = Vec::new();
    for row in rows.iter().filter(|row| {
        matches!(
            row["action"].as_str(),
            Some("revived" | "revived-fresh" | "promoted")
        )
    }) {
        let Some(name) = row["name"].as_str() else {
            continue;
        };
        let id = message_id("brief", epoch, name);
        let text = render_resume_brief(template, config, report, row);
        // A same-epoch rerun recognises its brief by the id's definite state (#2874):
        // a send naming an existing id answers that state instead of refusing the
        // duplicate, so the receipt decides before anything queues. Only a brief
        // in transit, held or delivered is already-queued (#3039): a failed or
        // cancelled one briefed nobody, so it refuses by name and the coordinator
        // counts the lane unbriefed. An unknown or unreadable receipt leaves the
        // queue itself to answer.
        let existing = manager
            .receipt(name, &id)
            .ok()
            .map(|(document, _)| document);
        let row_outcome = match existing
            .as_ref()
            .and_then(|document| document["state"].as_str())
        {
            Some("pending" | "held" | "inflight" | "delivered") => json!({
                "name": name,
                "action": "already-queued",
                "message_id": id,
                "outcome": "already-queued",
            }),
            Some(state @ ("failed" | "cancelled")) => {
                let detail = existing
                    .as_ref()
                    .and_then(|document| {
                        ["detail", "reason", "resend"]
                            .into_iter()
                            .find_map(|key| document[key].as_str().filter(|text| !text.is_empty()))
                    })
                    .unwrap_or("no reason recorded");
                json!({
                    "name": name,
                    "action": "refused",
                    "message_id": id,
                    "reason": format!("this epoch's brief is already {state}: {detail}"),
                })
            }
            _ => {
                match manager.queue_identified_kind(
                    name,
                    &text,
                    None,
                    Some("restore-brief"),
                    Some(&id),
                    SendKind::Brief,
                ) {
                    Ok(result) => json!({
                        "name": name,
                        "action": "queued",
                        "message_id": id,
                        "outcome": json!(result)["outcome"],
                    }),
                    Err(error) => json!({
                        "name": name,
                        "action": "refused",
                        "message_id": id,
                        "reason": error.to_string(),
                    }),
                }
            }
        };
        briefs.push(row_outcome);
    }
    json!(briefs)
}

/// Render one lane's brief from the facts the report already holds.
fn render_resume_brief(
    template: &str,
    config: &RestoreConfig,
    report: &Value,
    row: &Value,
) -> String {
    let seconds = |value: &Value| match value {
        Value::Number(number) => number.to_string(),
        _ => "unknown".to_owned(),
    };
    let (slot, slot_outcome) = slot_outcome(row);
    let values: [(&str, String); 8] = [
        (
            "boot_id",
            report["boot_id"].as_str().unwrap_or("?").to_owned(),
        ),
        ("boot_time", seconds(&report["boot_time"])),
        ("finished_at", seconds(&report["finished_at"])),
        ("agent", row["name"].as_str().unwrap_or("?").to_owned()),
        (
            "coordinator",
            config
                .coordinator
                .clone()
                .unwrap_or_else(|| "none".to_owned()),
        ),
        ("slot", slot),
        ("slot_outcome", slot_outcome),
        (
            "report",
            report["report"].as_str().unwrap_or("?").to_owned(),
        ),
    ];
    // One pass over the template, exactly as validation reads it
    // (#3039): any whitespace inside the braces renders, and a value
    // is never rescanned, so a placeholder a slot reason happens to
    // carry stays the reason's own text. A placeholder validation
    // would have refused (unknown or unclosed) stays as written.
    let mut rendered = String::new();
    let mut rest = template;
    while let Some(open) = rest.find("{{") {
        let after = &rest[open + 2..];
        let Some(close) = after.find("}}") else {
            break;
        };
        let name = after[..close].trim();
        rendered.push_str(&rest[..open]);
        match values.iter().find(|(known, _)| *known == name) {
            Some((_, value)) => rendered.push_str(value),
            None => rendered.push_str(&rest[open..open + 2 + close + 2]),
        }
        rest = &after[close + 2..];
    }
    rendered.push_str(rest);
    rendered
}

/// The `slot` and `slot_outcome` facts of one lane's row: a refused
/// transfer names the refusal and its remedy, never "rebind is done".
fn slot_outcome(row: &Value) -> (String, String) {
    let owner = &row["slot_owner"];
    let slot = owner["slot"].as_str().unwrap_or("none").to_owned();
    let outcome = match owner["action"].as_str() {
        Some("transferred") => {
            "slot rebind done (the slot owner is the revived harness)".to_owned()
        }
        Some("refused") => format!(
            "slot rebind REFUSED: {}; run {}",
            owner["reason"].as_str().unwrap_or("no reason recorded"),
            owner["remedy"].as_str().unwrap_or("agentctl rebind-slot")
        ),
        Some("skipped") => format!(
            "slot rebind not done: {}; run {}",
            owner["reason"].as_str().unwrap_or("not transferred"),
            owner["remedy"].as_str().unwrap_or("agentctl rebind-slot")
        ),
        _ if slot != "none" => "slot rebind outcome not recorded".to_owned(),
        _ => "no slot".to_owned(),
    };
    (slot, outcome)
}

/// The one standard catch-up prompt. Fixed wording, so a lane can recognise it.
/// What restarted follows the report (#3039), as the coordinator's notice
/// does: a user-manager restart is never called a host restart, and a run
/// that detected no restart claims none.
fn catch_up_text(name: &str, row: &Value, report: &Value, epoch: &RestoreEpoch) -> String {
    let fresh = row["action"].as_str() == Some("revived-fresh");
    let boot_id = &epoch.boot_id;
    let restored = if report["manager_restart_detected"] == true {
        format!("after the user manager restarted (boot {boot_id})")
    } else if report["restart_detected"] == true {
        format!("after the host restarted (boot {boot_id})")
    } else {
        format!("on the current boot {boot_id}")
    };
    format!(
        "[agentctl restore] {name}: you were restored {restored}. \
         Read your queued messages first, then check the state of your work and continue where \
         you left off.{}",
        if fresh {
            " Your conversation started fresh with no memory of the previous one, and no launch brief carried your task over: reconstruct it from your working tree, your notes and handoff files, and your queued messages."
        } else {
            ""
        }
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn epoch(manager: Option<&str>) -> RestoreEpoch {
        RestoreEpoch {
            boot_id: "boot-123456789".to_owned(),
            user_manager: manager.map(str::to_owned),
        }
    }

    #[test]
    fn catch_up_text_is_fixed_and_names_the_fresh_start() {
        let revived = json!({"name": "lane", "action": "revived"});
        let host = json!({"restart_detected": true});
        let text = catch_up_text("lane", &revived, &host, &epoch(None));
        assert!(
            text.contains("after the host restarted (boot boot-123456789)"),
            "{text}"
        );
        assert!(text.contains("continue where"), "{text}");
        assert!(!text.contains("started fresh"), "{text}");
        let fresh = json!({"name": "lane", "action": "revived-fresh"});
        let text = catch_up_text("lane", &fresh, &host, &epoch(None));
        assert!(text.contains("started fresh"), "{text}");
        // No fresh restore path sends a launch brief, so the pitch
        // must not claim one holds the task (owner 358).
        assert!(
            text.contains("no launch brief carried your task over"),
            "{text}"
        );
        // #3039: a user-manager restart is not a host restart, and a
        // run that detected no restart claims none.
        let manager = json!({"restart_detected": true, "manager_restart_detected": true});
        let text = catch_up_text("lane", &fresh, &manager, &epoch(Some("invocation:m2")));
        assert!(
            text.contains("after the user manager restarted (boot boot-123456789)"),
            "{text}"
        );
        assert!(!text.contains("host restarted"), "{text}");
        assert!(text.contains("started fresh"), "{text}");
        let text = catch_up_text("lane", &revived, &json!({}), &epoch(None));
        assert!(
            text.contains("on the current boot boot-123456789"),
            "{text}"
        );
        assert!(!text.contains("restarted"), "{text}");
        // An unknown manager keeps the legacy ID; a known one appends
        // the epoch hash, never the manager identity.
        assert_eq!(
            message_id("catchup", &epoch(None), "lane"),
            "restore-catchup-boot-123-lane"
        );
        assert_eq!(
            message_id("catchup", &epoch(Some("invocation:m1")), "lane"),
            "restore-catchup-boot-123-11dc89c0f1c7-lane"
        );
        assert_ne!(
            message_id("catchup", &epoch(Some("invocation:m1")), "lane"),
            message_id("catchup", &epoch(Some("invocation:m2")), "lane")
        );
    }

    #[test]
    fn a_brief_renders_every_legal_spacing_in_one_pass() {
        // #3039: validation trims any whitespace inside the braces, so
        // rendering does too, and a value is never rescanned.
        let config = RestoreConfig::load(Path::new("/nonexistent-agentctl-3039")).unwrap();
        let report = json!({
            "boot_id": "boot-1", "boot_time": 10, "finished_at": 20,
            "report": "/reports/boot-1.json",
        });
        let row = json!({
            "name": "lane", "action": "revived",
            "slot_owner": {
                "slot": "slot01", "action": "refused",
                "reason": "held {{report}} and {{ agent }}",
                "remedy": "agentctl rebind-slot lane",
            },
        });
        let text = render_resume_brief(
            "{{  agent  }}|{{\tagent\n}}|{{slot_outcome}}|{{ report }}",
            &config,
            &report,
            &row,
        );
        assert_eq!(
            text,
            "lane|lane|slot rebind REFUSED: held {{report}} and {{ agent }}; \
             run agentctl rebind-slot lane|/reports/boot-1.json"
        );
        // What validation would have refused stays as written.
        assert_eq!(
            render_resume_brief("{{bogus}} {{agent", &config, &report, &row),
            "{{bogus}} {{agent"
        );
    }
}
