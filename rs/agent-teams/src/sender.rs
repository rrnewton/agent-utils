//! The sender side: outbox, the route walk, and `pump`
//! (design sections 8.4, 9.3, 9.4 and 11.1).

use crate::jsonfile::{write_json_atomic, DataResult};
use crate::model::{Contact, Entry, Host};
use crate::route::{AttemptOutcome, Route};
use crate::timeutil::{format_rfc3339_ms, now_unix_ms, parse_rfc3339_ms};
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};

/// The outbox directory.
pub fn outbox_dir(state: &Path) -> PathBuf {
    state.join("outbox")
}

/// Path of one outbox entry.
pub fn outbox_path(state: &Path, id: &str) -> PathBuf {
    outbox_dir(state).join(format!("{id}.json"))
}

/// Read an outbox entry.
pub fn read_outbox(state: &Path, id: &str) -> Option<Value> {
    let text = fs::read_to_string(outbox_path(state, id)).ok()?;
    serde_json::from_str(&text).ok()
}

/// Find the outbox entry for one message identity: sender, the
/// agents involved, addressed-to and key. The agents matter as much
/// as the team (#3135 org-move-team-speaker) — a lieutenant's
/// identical message is not a retry of the coordinator's, and the
/// sender itself belongs in the match for the same reason another
/// local team's key was never this team's retry.
pub fn find_by_key(
    state: &Path,
    sender: &str,
    addressed_to: &str,
    key: &str,
    from_agent: Option<&str>,
    to_agent: Option<&str>,
) -> Option<Value> {
    let dir = outbox_dir(state);
    let entries = fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        if !crate::ledger::is_entry_file_name(&entry.file_name().to_string_lossy()) {
            continue;
        }
        let Ok(text) = fs::read_to_string(entry.path()) else {
            continue;
        };
        let Ok(value) = serde_json::from_str::<Value>(&text) else {
            continue;
        };
        let envelope = &value["envelope"];
        if value.get("addressed_to").and_then(Value::as_str) == Some(addressed_to)
            && envelope.get("key").and_then(Value::as_str) == Some(key)
            && crate::envelope::envelope_sender(envelope) == sender
            && crate::envelope::from_agent(envelope) == from_agent
            && crate::envelope::to_agent(envelope) == to_agent
        {
            return Some(value);
        }
    }
    None
}

/// Write a new outbox entry (envelope, proof, attempts so far).
pub fn write_outbox(
    state: &Path,
    envelope: &Value,
    addressed_to: &str,
    proof: &Value,
) -> DataResult<Value> {
    let id = envelope["id"].as_str().unwrap_or_default();
    let entry = json!({
        "id": id,
        "addressed_to": addressed_to,
        "envelope": envelope,
        "proof": proof,
        "state": "deferred",
        "pinned_contact": Value::Null,
        "attempts": [],
        "created_at": format_rfc3339_ms(now_unix_ms()),
    });
    write_json_atomic(&outbox_path(state, id), &entry)?;
    Ok(entry)
}

fn record_attempt(
    entry: &mut Value,
    contact: &str,
    route: &str,
    verb: &str,
    class: &str,
    detail: &str,
) {
    let attempt = json!({
        "at": format_rfc3339_ms(now_unix_ms()),
        "contact": contact,
        "route": route,
        "verb": verb,
        "classification": class,
        "detail": detail,
    });
    if let Some(list) = entry["attempts"].as_array_mut() {
        list.push(attempt);
    }
}

/// What an answered accept attempt records as its detail (#3118
/// agent-teams-refusal-detail). Only a refusal carries the receiver's
/// reason beside the state, because that's the rule an operator has
/// to amend; a success or a detail-free refusal keeps the bare state
/// it always recorded, so this doesn't reshape every attempt.
fn answered_attempt_detail(answer: &Value, answered_state: &str) -> String {
    let detail = (answer.get("outcome").and_then(Value::as_str) == Some("refused"))
        .then(|| answer.get("detail").and_then(Value::as_str))
        .flatten()
        .filter(|detail| !detail.is_empty());
    match detail {
        Some(detail) => format!("{answered_state}: {detail}"),
        None => answered_state.to_string(),
    }
}

/// One step of the walk, printed by `send`.
#[derive(Debug, Clone)]
pub struct WalkStep {
    /// Contact label.
    pub contact: String,
    /// Route name.
    pub route: String,
    /// What happened.
    pub detail: String,
}

/// Result of a walk over an outbox entry.
#[derive(Debug, Clone)]
pub struct WalkResult {
    /// Sender-side state after the walk.
    pub state: String,
    /// Steps for display.
    pub steps: Vec<WalkStep>,
    /// Exit code per design section 16.
    pub exit_code: i32,
}

/// The sender-side exit code for a message state (design section 16).
pub fn exit_code_for(state: &str) -> i32 {
    match state {
        "delivered" | "journaled" => 0,
        "accepted" | "deferred" | "awaiting-pull" | "in-custody" | "claimed" | "typing"
        | "presented" | "undeliverable" => 75,
        "ambiguous" | "ambiguous-expired" | "possibly_submitted" | "lost" | "failed"
        | "stranded" => 76,
        "expired" | "superseded" | "retracted" | "refused" | "fenced" | "journaled-halted" => 65,
        _ => 75,
    }
}

/// Whether a ledger state is terminal for the sender.
pub fn is_terminal(state: &str) -> bool {
    matches!(
        state,
        "delivered"
            | "expired"
            | "superseded"
            | "retracted"
            | "refused"
            | "fenced"
            | "journaled"
            | "journaled-halted"
            | "failed"
    )
}

/// How long past its `not_after` an undelivered message runs before its one overdue notice
/// (#2420 R13).
pub const OVERDUE_NOTICE_AFTER_MS: i64 = 86_400_000;

/// Tell the sending team, once, that a message is still undelivered a day past its `not_after`:
/// `overdue_notice_at` on the outbox entry, a team-log event, and a notice in
/// `teams.d/<sending team>/notices/` for agentctl watch-agents (#2420 R13).
fn note_overdue(
    state: &Path,
    entry_value: &mut Value,
    envelope: &Value,
    id: &str,
    now_state: &str,
) {
    let now_ms = now_unix_ms();
    entry_value["overdue_notice_at"] = json!(format_rfc3339_ms(now_ms));
    let team = envelope["from"]["team"].as_str().unwrap_or_default();
    let notice = json!({
        "event": "overdue-notice", "team": team, "id": id, "sender": team,
        "addressed_to": entry_value["addressed_to"],
        "reason": format!(
            "still {now_state} to {} a day past its not_after {}; the pump keeps retrying it (agent-teams outbox shows it)",
            entry_value["addressed_to"].as_str().unwrap_or("?"),
            envelope["not_after"].as_str().unwrap_or("?")
        ),
        "at": format_rfc3339_ms(now_ms),
    });
    log_event(state, &notice);
    if crate::model::valid_team_name(team) && crate::envelope::valid_message_id(id) {
        let notices = state.join("teams.d").join(team).join("notices");
        let _ = fs::create_dir_all(&notices);
        let _ = write_json_atomic(&notices.join(format!("{id}.json")), &notice);
    }
}

/// Run the walk for one outbox entry against its entry's contacts.
/// `routes_for` maps a host contact to its candidate routes in order.
/// `mirrors` are mirror-enabled relay routes (#782): when a direct
/// (non-relay) accept reports it handed the message over in this walk,
/// the same envelope is also posted through each of them, under the
/// same ID (#863 relay-mirror-rewalk: a `known` or receipt answer
/// settles without a copy, so enabling mirror later never backfills).
/// A mirror attempt is recorded in the outbox (verb `mirror`) and the
/// team log, is attempted at most once per route for a message, and
/// never changes the delivery state,
/// the exit code, or retry behaviour — `pump` never retries a mirror.
pub fn walk(
    state: &Path,
    entry_value: &mut Value,
    team_entry: &Entry,
    host: &Host,
    routes_for: &[Box<dyn Route>],
    mirrors: &[Box<dyn Route>],
) -> DataResult<WalkResult> {
    let envelope = entry_value["envelope"].clone();
    let id = envelope["id"].as_str().unwrap_or_default().to_string();
    let not_after_ms = envelope["not_after"]
        .as_str()
        .and_then(parse_rfc3339_ms)
        .unwrap_or(0);
    let mut steps = Vec::new();
    let mut final_state = entry_value["state"]
        .as_str()
        .unwrap_or("deferred")
        .to_string();
    let mut any_ambiguous = entry_value["attempts"].as_array().is_some_and(|list| {
        list.iter()
            .any(|a| a.get("classification").and_then(Value::as_str) == Some("ambiguous"))
    });
    // Whether a direct (non-relay) accept reported the hand-over in
    // THIS walk (raw outcome `accepted`): only that mirrors (#782,
    // #863). A `known` re-walk, a receipt, an answer that names no
    // outcome, and a message the relay already carried (in this walk
    // or an earlier one) are not mirrored. The answer decides, never
    // the stored state: a crash can leave a held message `deferred`.
    let mut direct_handover_this_walk = false;
    let relay_route_names: Vec<&str> = routes_for
        .iter()
        .filter(|route| route.is_relay())
        .map(|route| route.name())
        .chain(mirrors.iter().map(|route| route.name()))
        .collect();
    let previously_relayed = entry_value["attempts"].as_array().is_some_and(|list| {
        list.iter().any(|a| {
            a.get("verb").and_then(Value::as_str) == Some("accept")
                && a.get("classification").and_then(Value::as_str) == Some("answered")
                && a.get("route")
                    .and_then(Value::as_str)
                    .is_some_and(|name| relay_route_names.contains(&name))
        })
    });
    // A route skipped because the envelope alone exceeds its post cap:
    // surfaced as a visible outbox reason if nothing delivers (#763).
    let mut too_large_skip: Option<(String, String)> = None;
    let pinned: Option<String> = entry_value["pinned_contact"].as_str().map(str::to_string);
    // A reason from an earlier walk is stale once this walk runs; an
    // `undeliverable` answer below records it again.
    if let Some(entry) = entry_value.as_object_mut() {
        entry.remove("undeliverable");
    }

    'contacts: for contact in &team_entry.contacts {
        let label = match contact {
            Contact::Host => format!("host@{}", team_entry.host),
            Contact::Session { .. } => contact.label(),
        };
        if let Some(pinned_label) = &pinned {
            if &label != pinned_label {
                continue;
            }
        }
        if !matches!(contact, Contact::Host) {
            // Session contacts ride command routes in session mode; not yet
            // driven by this walk. Recorded as a definite skip of this walk.
            steps.push(WalkStep {
                contact: label.clone(),
                route: "-".to_string(),
                detail: "session contacts are not driven yet".to_string(),
            });
            continue;
        }
        let mut contact_released = false;
        let mut contact_settled: Option<String> = None;
        for route in routes_for {
            if let Some(reason) = route.skip_reason(route.size_for_skip(&envelope)) {
                if reason.contains("max_post_bytes") {
                    too_large_skip = Some((route.name().to_string(), reason.clone()));
                }
                steps.push(WalkStep {
                    contact: label.clone(),
                    route: route.name().to_string(),
                    detail: format!("skipped ({reason})"),
                });
                record_attempt(
                    entry_value,
                    &label,
                    route.name(),
                    "accept",
                    "not-delivered",
                    &reason,
                );
                continue;
            }
            if envelope["private"].as_bool() == Some(true) && route.exposes_body() {
                steps.push(WalkStep {
                    contact: label.clone(),
                    route: route.name().to_string(),
                    detail: "skipped (--private: route exposes the body)".to_string(),
                });
                continue;
            }
            // The attempt record is written before the route runs (section 11.1).
            record_attempt(entry_value, &label, route.name(), "accept", "started", "");
            write_json_atomic(&outbox_path(state, &id), entry_value)?;
            let outcome = route.run_verb("accept", &envelope);
            match outcome {
                AttemptOutcome::Answered(answer) => {
                    let answered_outcome = answer
                        .get("outcome")
                        .and_then(Value::as_str)
                        .unwrap_or("accepted");
                    // Record what the receiver actually said: a refusal of
                    // the route carries no state, and must never be logged
                    // as "accepted" (live-trial finding, 2026-10-25).
                    let answered_state = answer
                        .get("state")
                        .and_then(Value::as_str)
                        .unwrap_or(answered_outcome)
                        .to_string();
                    let attempt_detail = answered_attempt_detail(&answer, &answered_state);
                    record_attempt(
                        entry_value,
                        &label,
                        route.name(),
                        "accept",
                        "answered",
                        &attempt_detail,
                    );
                    steps.push(WalkStep {
                        contact: label.clone(),
                        route: route.name().to_string(),
                        detail: format!("{answered_outcome}: {answered_state}"),
                    });
                    if answered_outcome == "route-refused" {
                        // Definite for this attempt only; try the next route.
                        continue;
                    }
                    if answered_outcome == "undeliverable" {
                        // The receiving host's delivery target is missing or
                        // archived (#721): nothing was claimed there, so the
                        // message stays in the outbox as `deferred` (the
                        // state every build's pump retries), with the reason
                        // beside it, for retry after the fix.
                        let reason = answer
                            .get("detail")
                            .and_then(Value::as_str)
                            .unwrap_or("undeliverable")
                            .to_string();
                        entry_value["pinned_contact"] = json!(label);
                        entry_value["undeliverable"] = json!(reason);
                        steps.push(WalkStep {
                            contact: label.clone(),
                            route: route.name().to_string(),
                            detail: reason,
                        });
                        contact_settled = Some("deferred".to_string());
                        break;
                    }
                    if answered_outcome == "conflict" {
                        entry_value["pinned_contact"] = json!(label);
                        contact_settled = Some("refused".to_string());
                        steps.push(WalkStep {
                            contact: label.clone(),
                            route: route.name().to_string(),
                            detail: "conflict: this ID already holds a different body".to_string(),
                        });
                        break;
                    }
                    if answered_outcome == "error" {
                        // The receiver could not process it; nothing was
                        // necessarily accepted. Ask later, never settle.
                        any_ambiguous = true;
                        entry_value["pinned_contact"] = json!(label);
                        contact_settled = Some("ambiguous".to_string());
                        break;
                    }
                    entry_value["pinned_contact"] = json!(label);
                    // The raw outcome, not the settlement default above:
                    // an answer that does not say it handed over does
                    // not mirror (#863).
                    direct_handover_this_walk = !route.is_relay()
                        && answer.get("outcome").and_then(Value::as_str) == Some("accepted");
                    contact_settled = Some(map_receiver_state(&answered_state));
                    break;
                }
                AttemptOutcome::Skipped(reason) => {
                    // Typed definite skip (e.g. too large after escaping):
                    // surface it like a skip_reason and try the next route.
                    if reason.contains("max_post_bytes") {
                        too_large_skip = Some((route.name().to_string(), reason.clone()));
                    }
                    record_attempt(
                        entry_value,
                        &label,
                        route.name(),
                        "accept",
                        "not-delivered",
                        &reason,
                    );
                    steps.push(WalkStep {
                        contact: label.clone(),
                        route: route.name().to_string(),
                        detail: format!("skipped ({reason})"),
                    });
                }
                AttemptOutcome::NotDelivered(reason) => {
                    record_attempt(
                        entry_value,
                        &label,
                        route.name(),
                        "accept",
                        "not-delivered",
                        &reason,
                    );
                    steps.push(WalkStep {
                        contact: label.clone(),
                        route: route.name().to_string(),
                        detail: format!("not-delivered ({reason})"),
                    });
                }
                AttemptOutcome::Ambiguous(reason) => {
                    any_ambiguous = true;
                    record_attempt(
                        entry_value,
                        &label,
                        route.name(),
                        "accept",
                        "ambiguous",
                        &reason,
                    );
                    steps.push(WalkStep {
                        contact: label.clone(),
                        route: route.name().to_string(),
                        detail: format!("ambiguous ({reason}); asking"),
                    });
                    // Ask before resending (section 9.3).
                    let asked = ask_receipt(
                        entry_value,
                        routes_for,
                        &label,
                        &id,
                        envelope["to"]["team"].as_str().unwrap_or_default(),
                    );
                    match asked {
                        Some(known) if known["known"].as_bool() == Some(true) => {
                            let known_state =
                                known["state"].as_str().unwrap_or("accepted").to_string();
                            entry_value["pinned_contact"] = json!(label);
                            // No mirror (#863): a receipt proves the
                            // receiver holds it, not that this walk put
                            // it there.
                            contact_settled = Some(map_receiver_state(&known_state));
                            steps.push(WalkStep {
                                contact: label.clone(),
                                route: route.name().to_string(),
                                detail: format!("receipt: {known_state}"),
                            });
                        }
                        Some(_) => {
                            // Unknown at the receiver: resend once, same ID.
                            steps.push(WalkStep {
                                contact: label.clone(),
                                route: route.name().to_string(),
                                detail: "receipt: unknown; resending once with the same ID"
                                    .to_string(),
                            });
                            record_attempt(
                                entry_value,
                                &label,
                                route.name(),
                                "accept",
                                "started",
                                "resend after unknown",
                            );
                            match route.run_verb("accept", &envelope) {
                                AttemptOutcome::Answered(answer) => {
                                    let st = answer["state"].as_str().unwrap_or("accepted");
                                    // The resend is an attempt like any
                                    // other, and a refusal here needs its
                                    // reason as much as the first one did.
                                    let attempt_detail = answered_attempt_detail(&answer, st);
                                    record_attempt(
                                        entry_value,
                                        &label,
                                        route.name(),
                                        "accept",
                                        "answered",
                                        &attempt_detail,
                                    );
                                    entry_value["pinned_contact"] = json!(label);
                                    direct_handover_this_walk = !route.is_relay()
                                        && answer.get("outcome").and_then(Value::as_str)
                                            == Some("accepted");
                                    contact_settled = Some(map_receiver_state(st));
                                }
                                _ => {
                                    contact_settled = Some("ambiguous".to_string());
                                }
                            }
                        }
                        None => {
                            contact_settled = Some("ambiguous".to_string());
                        }
                    }
                    break;
                }
            }
        }
        if let Some(settled) = contact_settled {
            final_state = settled;
            break 'contacts;
        }
        // All routes definite and undelivered: the contact is released only
        // when no attempt to it was ever ambiguous (else a fence is needed).
        if !any_ambiguous {
            contact_released = true;
        }
        if contact_released {
            continue 'contacts;
        }
        final_state = "ambiguous".to_string();
        break 'contacts;
    }

    // A message still deferred or ambiguous past its not_after was set `expired` (or
    // `ambiguous-expired`), and the pump never tried it again (#2420 R13): it stays as it is and
    // the pump keeps retrying it; current receivers deliver it late, the warning on its first
    // line. OVERDUE_NOTICE_AFTER_MS past not_after, ONE notice tells the sending team.
    if (final_state == "deferred" || final_state == "ambiguous")
        && not_after_ms > 0
        && now_unix_ms() > not_after_ms.saturating_add(OVERDUE_NOTICE_AFTER_MS)
        && entry_value
            .get("overdue_notice_at")
            .is_none_or(Value::is_null)
    {
        note_overdue(state, entry_value, &envelope, &id, &final_state);
    }
    let _ = host;
    if !matches!(
        final_state.as_str(),
        "delivered" | "accepted" | "claimed" | "typing" | "presented" | "journaled"
    ) {
        if let Some((route, reason)) = &too_large_skip {
            entry_value["undeliverable"] =
                json!(format!("too large for relay route {route}: {reason}"));
        }
    }
    entry_value["state"] = json!(final_state);
    // The delivery state is durable BEFORE any mirror post: a hung or
    // killed mirror can never leave the outbox in its pre-delivery
    // state or change the exit code this walk reports.
    write_json_atomic(&outbox_path(state, &id), entry_value)?;

    // Mirror phase (#782): a copy for the owner to watch, posted only
    // when a direct accept reported the hand-over in this walk (#863:
    // `known` and receipt answers settle without one, so enabling
    // mirror later never backfills) and no earlier walk already
    // carried it over the relay. It posts the same signed envelope
    // and ID (so the receiver's ledger absorbs it as a
    // duplicate), counts against the mirror route's own mirror limit,
    // and is attempted at most once per route — the attempt is recorded
    // (and written) before the post runs, so even a kill during the post
    // is never retried by a later `pump`. Its outcome is recorded and
    // logged, never folded into the state.
    let delivered_state = matches!(
        final_state.as_str(),
        "delivered" | "accepted" | "claimed" | "typing" | "presented" | "journaled"
    );
    if direct_handover_this_walk && delivered_state && !previously_relayed && !mirrors.is_empty() {
        let label = format!("host@{}", team_entry.host);
        let private = envelope["private"].as_bool() == Some(true);
        for mirror in mirrors {
            let already = entry_value["attempts"].as_array().is_some_and(|list| {
                list.iter().any(|a| {
                    a.get("verb").and_then(Value::as_str) == Some("mirror")
                        && a.get("route").and_then(Value::as_str) == Some(mirror.name())
                })
            });
            if already {
                continue;
            }
            record_attempt(
                entry_value,
                &label,
                mirror.name(),
                "mirror",
                "mirror-started",
                "",
            );
            // The delivery is already durable; a failed write here must
            // not fail the send or change its exit code.
            let _ = write_json_atomic(&outbox_path(state, &id), entry_value);
            let (class, detail) = if private {
                (
                    "mirror-skipped",
                    "--private: route exposes the body".to_string(),
                )
            } else if let Some(reason) = mirror.mirror_skip_reason(mirror.size_for_skip(&envelope))
            {
                ("mirror-skipped", reason)
            } else {
                match mirror.run_mirror(&envelope) {
                    AttemptOutcome::Answered(answer) => (
                        "mirror-posted",
                        answer["state"].as_str().unwrap_or("posted").to_string(),
                    ),
                    AttemptOutcome::Skipped(reason) => ("mirror-skipped", reason),
                    AttemptOutcome::NotDelivered(reason) => ("mirror-failed", reason),
                    AttemptOutcome::Ambiguous(reason) => ("mirror-failed", reason),
                }
            };
            if let Some(attempt) = entry_value["attempts"].as_array_mut().and_then(|list| {
                list.iter_mut().rev().find(|a| {
                    a.get("verb").and_then(Value::as_str) == Some("mirror")
                        && a.get("route").and_then(Value::as_str) == Some(mirror.name())
                })
            }) {
                attempt["classification"] = json!(class);
                attempt["detail"] = json!(detail);
            }
            log_event(
                state,
                &json!({"event": "mirror", "id": id, "route": mirror.name(), "outcome": class, "detail": detail}),
            );
            steps.push(WalkStep {
                contact: label.clone(),
                route: mirror.name().to_string(),
                detail: format!("mirror: {class} ({detail})"),
            });
            let _ = write_json_atomic(&outbox_path(state, &id), entry_value);
        }
    }
    Ok(WalkResult {
        state: final_state.clone(),
        steps,
        exit_code: exit_code_for(&final_state),
    })
}

/// The reported delivery outcome a sender is told about (#904
/// agent-teams-delivery-outcome): the recipient-side ledger state folded
/// into four stored outcomes; status may display expired held too. Terminal recipient
/// failures other than `possibly_submitted` are `failed`; anything still
/// in flight is `pending`.
#[must_use]
pub fn delivery_outcome(recipient_state: &str) -> &'static str {
    match recipient_state {
        "delivered" | "journaled" => "delivered",
        "possibly_submitted" => "possibly_submitted",
        "failed" | "stranded" => "failed",
        "refused" | "fenced" | "expired" | "retracted" | "superseded" | "lost"
        | "ambiguous-expired" | "journaled-halted" => "failed",
        _ => "pending",
    }
}

/// Ask the recipient for its ledger state over the first route that
/// answers (the existing `receipt` serve verb, which first reconciles the
/// recipient's queue). Trust note: the answer is accepted only from a
/// route built for the addressed contact — a skipped route is never its
/// authority (see `ask_receipt`) — and it is recorded as a reply-kind
/// report from the recipient team, never as a new instruction.
pub fn query_recipient_state(
    entry_value: &mut Value,
    routes: &[Box<dyn Route>],
    team: &str,
) -> Option<Value> {
    let id = entry_value["envelope"]["id"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    let label = entry_value["addressed_to"]
        .as_str()
        .unwrap_or("recipient")
        .to_string();
    ask_receipt(entry_value, routes, &label, &id, team)
}

/// Record a recipient-reported state in the sender's ledger (its outbox
/// entry): `delivery_outcome`, when it was reported and the raw recipient
/// state. When the outcome first becomes `possibly_submitted` or `failed`
/// the sender gets a durable notice — `teams.d/<team>/notices/delivery-outcome-<id>.json`,
/// kind `reply` (an outcome report is a reply from the recipient team,
/// accepted under the same allowlist as any reply; it carries no body to
/// act on) plus a team-log event — once, not on every later query.
/// Returns the outcome.
pub fn record_delivery_outcome(state: &Path, entry: &mut Value, recipient_state: &str) -> String {
    let outcome = delivery_outcome(recipient_state).to_string();
    let id = entry["envelope"]["id"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    let already_noticed = entry
        .get("outcome_notice_at")
        .is_some_and(|at| !at.is_null());
    entry["delivery_outcome"] = json!(outcome);
    entry["delivery_outcome_recipient_state"] = json!(recipient_state);
    entry["delivery_outcome_at"] = json!(format_rfc3339_ms(now_unix_ms()));
    if matches!(outcome.as_str(), "possibly_submitted" | "failed") {
        let sender = entry["envelope"]["from"]["team"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        let team = entry["envelope"]["reply_to"]["team"]
            .as_str()
            .filter(|team| crate::model::valid_team_name(team))
            .unwrap_or(&sender)
            .to_string();
        if crate::model::valid_team_name(&team) && crate::envelope::peer_id_is_renderable(&id) {
            let team_dir = state.join("teams.d").join(&team);
            let name = format!("delivery-outcome-{id}.json");
            let path = team_dir.join("notices").join(&name);
            let told = team_dir.join("notices-told").join(&name);
            // Old builds marked an unwatched notice as told; re-emit only
            // when neither the new notice nor its told record exists.
            if !already_noticed || (!path.exists() && !told.exists()) {
                let at = format_rfc3339_ms(now_unix_ms());
                let notice = json!({
                    "event": "delivery-outcome", "direction": "sent", "kind": "reply",
                    "team": team, "sender": sender, "id": id, "outcome": outcome,
                    "recipient_state": recipient_state,
                    "addressed_to": entry["addressed_to"],
                    "reason": recipient_state, "at": at,
                });
                let write = || -> std::io::Result<()> {
                    fs::create_dir_all(path.parent().expect("notice dir"))?;
                    let tmp = path.with_extension(format!("tmp-{}", std::process::id()));
                    fs::write(&tmp, format!("{notice:#}\n"))?;
                    fs::rename(&tmp, &path)
                };
                if write().is_ok() {
                    log_event(state, &notice);
                    entry["outcome_notice_at"] = json!(at);
                }
            }
        }
    }
    outcome
}

/// Map a receiver ledger state onto the sender-side state.
pub fn map_receiver_state(state: &str) -> String {
    match state {
        "fenced" => "refused".to_string(),
        // The first #721 build's spelling; retried as `deferred`.
        "undeliverable" => "deferred".to_string(),
        // The receiver had no route for it (no declaration or relay channel yet): retried
        // as `deferred`, never left `in-custody` (#2420 R9).
        "route-refused" => "deferred".to_string(),
        other => other.to_string(),
    }
}

/// Ask the receiver for a receipt over the first route that answers.
fn ask_receipt(
    entry_value: &mut Value,
    routes: &[Box<dyn Route>],
    label: &str,
    id: &str,
    team: &str,
) -> Option<Value> {
    let payload = json!({"id": id, "team": team});
    for route in routes {
        // A skipped route is not this contact's authority: its ledger (for
        // example this host's own, via a skipped local route) answering
        // "unknown" must never license a resend (live-trial finding,
        // 2026-10-25). The walk's accept loop already honours skips.
        if route.skip_reason(0).is_some() {
            continue;
        }
        match route.run_verb("receipt", &payload) {
            AttemptOutcome::Answered(answer) => {
                record_attempt(
                    entry_value,
                    label,
                    route.name(),
                    "receipt",
                    "answered",
                    answer["state"].as_str().unwrap_or("?"),
                );
                return Some(answer);
            }
            AttemptOutcome::NotDelivered(reason) => {
                record_attempt(
                    entry_value,
                    label,
                    route.name(),
                    "receipt",
                    "not-delivered",
                    &reason,
                );
            }
            AttemptOutcome::Ambiguous(reason) => {
                record_attempt(
                    entry_value,
                    label,
                    route.name(),
                    "receipt",
                    "ambiguous",
                    &reason,
                );
            }
            AttemptOutcome::Skipped(reason) => {
                record_attempt(
                    entry_value,
                    label,
                    route.name(),
                    "receipt",
                    "not-delivered",
                    &reason,
                );
            }
        }
    }
    None
}

/// The next per-host sender sequence number (topic order only, section 8.1).
pub fn next_seq(state: &Path) -> i64 {
    let path = state.join("seq.json");
    let current: i64 = fs::read_to_string(&path)
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|value| value.get("seq")?.as_i64())
        .unwrap_or(0);
    let next = current + 1;
    let _ = write_json_atomic(&path, &json!({"seq": next}));
    next
}

/// Append one line to `team-log.jsonl` (section 13; never the body).
pub fn log_event(state: &Path, event: &Value) {
    use std::io::Write;
    let _ = fs::create_dir_all(state);
    if let Ok(mut file) = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(state.join("team-log.jsonl"))
    {
        // One formatted buffer, one write: a short-lived serve process
        // must never leave a torn line behind.
        let _ = file.write_all(format!("{event}\n").as_bytes());
    }
}

#[cfg(test)]
mod outcome_tests {
    use super::*;
    use crate::route::AttemptOutcome;
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, Mutex};

    fn temp_state(name: &str) -> PathBuf {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "agent-teams-outcome-{name}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A route whose `receipt` verb is answered by the recipient side's
    /// own serve handler over its state — the serve/route machinery,
    /// without a subprocess.
    struct ServeRoute {
        state: PathBuf,
        host: String,
    }

    impl Route for ServeRoute {
        fn name(&self) -> &str {
            "serve-test"
        }
        fn run_verb(&self, verb: &str, payload: &Value) -> AttemptOutcome {
            AttemptOutcome::Answered(crate::serve::handle_verb(
                &self.state,
                &self.host,
                &self.host,
                verb,
                payload,
            ))
        }
    }

    #[test]
    fn outcomes_fold_recipient_states() {
        assert_eq!(delivery_outcome("delivered"), "delivered");
        assert_eq!(delivery_outcome("possibly_submitted"), "possibly_submitted");
        assert_eq!(delivery_outcome("refused"), "failed");
        assert_eq!(delivery_outcome("expired"), "failed");
        assert_eq!(delivery_outcome("accepted"), "pending");
        assert_eq!(delivery_outcome("claimed"), "pending");
        assert_eq!(delivery_outcome("unknown"), "pending");
    }

    #[test]
    fn a_cancelled_before_typing_delivery_reports_possibly_submitted_to_the_sender() {
        // End to end (#904): the recipient accepted a message, its queue
        // item was cancelled before typing and parked in failed/, and the
        // sender — who only ever saw `accepted` — queries the recipient
        // through serve/route and records the reported outcome.
        let receiver = temp_state("receiver");
        let sender = temp_state("sender");
        let id = "tm-sim-0123456789abcdef";
        // Recipient queue with the cancelled item in failed/.
        let queue = receiver.join("queue");
        agent_queue::queue::prepare(&queue).unwrap();
        fs::write(
            queue.join("failed").join(format!("{id}.json")),
            json!({"id": id, "text": "hello", "queued_at": 1.0}).to_string(),
        )
        .unwrap();
        // Recipient ledger: accepted, handed to that queue.
        let ledger = crate::ledger::ledger_dir(&receiver, "recv");
        fs::create_dir_all(&ledger).unwrap();
        fs::write(
            crate::ledger::entry_path(&receiver, "recv", id),
            json!({
                "id": id, "state": "accepted",
                "target": {"kind": "agentctl-queue", "queue_dir": queue.to_string_lossy()},
            })
            .to_string(),
        )
        .unwrap();
        // Sender outbox: still `accepted`.
        let mut entry = json!({
            "id": id, "addressed_to": "recv@host-a", "state": "accepted",
            "envelope": {"id": id, "key": "k1", "from": {"team": "sim"}}, "attempts": [],
        });
        let routes: Vec<Box<dyn Route>> = vec![Box::new(ServeRoute {
            state: receiver.clone(),
            host: "host-a".to_string(),
        })];
        let answer = query_recipient_state(&mut entry, &routes, "recv").expect("recipient answers");
        assert_eq!(answer["state"], "possibly_submitted", "{answer}");
        let outcome =
            record_delivery_outcome(&sender, &mut entry, answer["state"].as_str().unwrap());
        assert_eq!(outcome, "possibly_submitted");
        assert_eq!(entry["delivery_outcome"], "possibly_submitted");
        // The sender got a notice, once.
        let notice_path = sender
            .join("teams.d/sim/notices")
            .join(format!("delivery-outcome-{id}.json"));
        let notice: Value =
            serde_json::from_str(&fs::read_to_string(&notice_path).unwrap()).unwrap();
        assert_eq!(notice["kind"], "reply");
        assert_eq!(notice["outcome"], "possibly_submitted");
        let noticed_at = entry["outcome_notice_at"].clone();
        let _ = record_delivery_outcome(&sender, &mut entry, "possibly_submitted");
        assert_eq!(
            entry["outcome_notice_at"], noticed_at,
            "notice is once only"
        );
        // The recipient recorded its reply-kind outcome report too.
        assert!(receiver
            .join("teams.d/recv/notices")
            .join(format!("delivery-outcome-{id}.json"))
            .is_file());
        let _ = fs::remove_dir_all(&receiver);
        let _ = fs::remove_dir_all(&sender);
    }

    #[test]
    fn outcome_notice_uses_reply_team_and_reemits_an_old_unwatched_notice() {
        let state = temp_state("outcome-migration");
        let id = "tm-svc.nightly-0123456789abcdef";
        let told = state.join("teams.d/tools/notices-told");
        fs::create_dir_all(&told).unwrap();
        fs::write(told.join(format!("{id}.json")), "{}").unwrap();
        let mut entry = json!({
            "id": id, "addressed_to": "recv@host-a", "state": "accepted",
            "outcome_notice_at": "2026-01-01T00:00:00.000Z",
            "envelope": {"id": id, "from": {"team": "svc.nightly"},
                         "reply_to": {"team": "tools"}},
        });
        assert_eq!(
            record_delivery_outcome(&state, &mut entry, "failed"),
            "failed"
        );
        let path = state
            .join("teams.d/tools/notices")
            .join(format!("delivery-outcome-{id}.json"));
        let notice: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(notice["team"], "tools");
        assert_eq!(notice["sender"], "svc.nightly");
        assert_eq!(notice["direction"], "sent");
        let _ = fs::remove_dir_all(&state);
    }

    const MIRROR_ID: &str = "tm-sim-0123456789abcdef";

    /// A direct route answering one scripted outcome per verb, in order.
    /// Local serve cannot lose its own answer deterministically, so the
    /// ambiguous paths are scripted in serve's real JSON shapes; the
    /// relay e2e proves the real receiver says `known` on a re-walk.
    struct ScriptedRoute {
        answers: Arc<Mutex<VecDeque<(&'static str, AttemptOutcome)>>>,
    }

    impl Route for ScriptedRoute {
        fn name(&self) -> &str {
            "scripted-direct"
        }
        fn run_verb(&self, verb: &str, _payload: &Value) -> AttemptOutcome {
            let (expected, answer) = self
                .answers
                .lock()
                .expect("script lock")
                .pop_front()
                .unwrap_or_else(|| panic!("unscripted verb {verb}"));
            assert_eq!(verb, expected, "scripted verbs in order");
            answer
        }
    }

    /// A mirror relay route that only counts its posts.
    struct CountingMirror {
        posts: Arc<AtomicU64>,
    }

    impl Route for CountingMirror {
        fn name(&self) -> &str {
            "counting-mirror"
        }
        fn run_verb(&self, verb: &str, _payload: &Value) -> AttemptOutcome {
            panic!("a mirror route runs only run_mirror here, got {verb}")
        }
        fn is_relay(&self) -> bool {
            true
        }
        fn is_mirror(&self) -> bool {
            true
        }
        fn run_mirror(&self, _envelope: &Value) -> AttemptOutcome {
            self.posts.fetch_add(1, Ordering::SeqCst);
            AttemptOutcome::Answered(json!({
                "outcome": "posted", "state": "in-custody",
                "detail": "mirror copy posted to the relay channel",
            }))
        }
    }

    fn accepted_answer() -> AttemptOutcome {
        AttemptOutcome::Answered(json!({
            "outcome": "accepted", "state": "accepted",
            "detail": "handed to the deliverer", "findings": [],
        }))
    }

    fn known_answer(state: &str) -> AttemptOutcome {
        AttemptOutcome::Answered(json!({
            "outcome": "known", "state": state,
            "detail": "already recorded", "findings": [],
        }))
    }

    /// Walk one fresh deferred entry through `script` and assert where it
    /// settles and how many mirror copies that walk posts (#863).
    fn assert_mirror_case(
        name: &str,
        script: Vec<(&'static str, AttemptOutcome)>,
        expected_state: &str,
        expected_mirrors: u64,
    ) -> Value {
        let state = temp_state(name);
        let now_ms = now_unix_ms();
        let envelope = crate::envelope::build_envelope(
            MIRROR_ID,
            "mirror-key",
            "sim",
            "host-a",
            1,
            "test-ancestry",
            "tools",
            "host-a",
            "info",
            None,
            &[],
            false,
            now_ms,
            now_ms + 7_200_000,
            None,
            "mirror eligibility",
        );
        let mut entry =
            write_outbox(&state, &envelope, "tools@host-a", &json!({})).expect("outbox");
        let team_entry = Entry {
            host: "host-a".into(),
            coordinator: None,
            contacts: vec![Contact::Host],
            routes: None,
        };
        let host = Host {
            name: "host-a".into(),
            routes: vec!["scripted-direct".into()],
            agent_teams: None,
            services: std::collections::BTreeMap::new(),
        };
        let answers = Arc::new(Mutex::new(VecDeque::from(script)));
        let routes: Vec<Box<dyn Route>> = vec![Box::new(ScriptedRoute {
            answers: answers.clone(),
        })];
        let posts = Arc::new(AtomicU64::new(0));
        let mirrors: Vec<Box<dyn Route>> = vec![Box::new(CountingMirror {
            posts: posts.clone(),
        })];
        let result = walk(&state, &mut entry, &team_entry, &host, &routes, &mirrors).expect("walk");
        assert!(
            answers.lock().expect("script lock").is_empty(),
            "{name}: the whole script ran"
        );
        assert_eq!(result.state, expected_state, "{name}: walk state");
        assert_eq!(
            posts.load(Ordering::SeqCst),
            expected_mirrors,
            "{name}: mirror posts"
        );
        let _ = fs::remove_dir_all(&state);
        entry
    }

    fn answered_details(entry: &Value) -> Vec<String> {
        entry["attempts"]
            .as_array()
            .expect("attempts")
            .iter()
            .filter(|a| a["verb"] == "accept" && a["classification"] == "answered")
            .map(|a| a["detail"].as_str().expect("detail").to_string())
            .collect()
    }

    #[test]
    fn only_a_refused_attempt_carries_the_receiver_reason() {
        // #3118 agent-teams-refusal-detail: the sender has to name the
        // accepts_from rule to amend, while successes and detail-free
        // refusals keep the bare state they always recorded.
        let refused = |state: &str, detail: &str| {
            AttemptOutcome::Answered(json!({
                "outcome": "refused", "state": state,
                "detail": detail, "findings": [],
            }))
        };
        let reason = "accepts_from has no rule for sim@host-a (kind info)";
        let entry = assert_mirror_case(
            "refusal-detail",
            vec![("accept", refused("refused", reason))],
            "refused",
            0,
        );
        assert_eq!(answered_details(&entry), [format!("refused: {reason}")]);
        // A fence answers refused under its own state; its reason rides too.
        let entry = assert_mirror_case(
            "refusal-fenced",
            vec![("accept", refused("fenced", "fenced before arrival"))],
            "refused",
            0,
        );
        assert_eq!(answered_details(&entry), ["fenced: fenced before arrival"]);
        let entry = assert_mirror_case(
            "refusal-bare",
            vec![("accept", refused("refused", ""))],
            "refused",
            0,
        );
        assert_eq!(answered_details(&entry), ["refused"]);
        let entry = assert_mirror_case(
            "refusal-success",
            vec![("accept", accepted_answer())],
            "accepted",
            1,
        );
        assert_eq!(answered_details(&entry), ["accepted"]);
        // The resend after an unknown receipt recorded no answered
        // attempt at all, so a refusal there lost its reason entirely.
        let entry = assert_mirror_case(
            "refusal-resend",
            vec![
                ("accept", AttemptOutcome::Ambiguous("answer lost".into())),
                (
                    "receipt",
                    AttemptOutcome::Answered(
                        json!({"known": false, "id": MIRROR_ID, "state": "unknown"}),
                    ),
                ),
                ("accept", refused("refused", reason)),
            ],
            "refused",
            0,
        );
        assert_eq!(answered_details(&entry), [format!("refused: {reason}")]);
    }

    #[test]
    fn only_a_direct_handover_in_this_walk_mirrors() {
        // #863 relay-mirror-rewalk (a): the answer decides, never the
        // stored outbox state, so crash-left-deferred and ambiguous
        // entries a receiver already holds are covered too. Every case
        // starts deferred with no mirror attempt recorded.
        assert_mirror_case(
            "mirror-accepted",
            vec![("accept", accepted_answer())],
            "accepted",
            1,
        );
        assert_mirror_case(
            "mirror-known-accepted",
            vec![("accept", known_answer("accepted"))],
            "accepted",
            0,
        );
        assert_mirror_case(
            "mirror-known-delivered",
            vec![("accept", known_answer("delivered"))],
            "delivered",
            0,
        );
        // Settlement defaults a missing outcome to `accepted`; mirror
        // eligibility reads the raw answer, which said no hand-over.
        assert_mirror_case(
            "mirror-no-outcome",
            vec![(
                "accept",
                AttemptOutcome::Answered(json!({
                    "state": "accepted", "detail": "handed to the deliverer",
                    "findings": [],
                })),
            )],
            "accepted",
            0,
        );
        // A receipt proves the receiver holds it, not that this walk put
        // it there: a fresh send whose accept answer was lost gets no copy.
        assert_mirror_case(
            "mirror-receipt-known",
            vec![
                ("accept", AttemptOutcome::Ambiguous("answer lost".into())),
                (
                    "receipt",
                    AttemptOutcome::Answered(json!({
                        "known": true, "id": MIRROR_ID, "state": "accepted",
                        "detail": "handed to the deliverer",
                    })),
                ),
            ],
            "accepted",
            0,
        );
        // The resend after an unknown receipt is an accept like any
        // other: its own hand-over mirrors, a `known` does not.
        let unknown = || {
            AttemptOutcome::Answered(json!({"known": false, "id": MIRROR_ID, "state": "unknown"}))
        };
        assert_mirror_case(
            "mirror-resend-accepted",
            vec![
                ("accept", AttemptOutcome::Ambiguous("answer lost".into())),
                ("receipt", unknown()),
                ("accept", accepted_answer()),
            ],
            "accepted",
            1,
        );
        assert_mirror_case(
            "mirror-resend-known",
            vec![
                ("accept", AttemptOutcome::Ambiguous("answer lost".into())),
                ("receipt", unknown()),
                ("accept", known_answer("accepted")),
            ],
            "accepted",
            0,
        );
    }
}
