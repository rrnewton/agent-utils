//! The receiving host's protocol endpoint: `serve` verbs and `probe`
//! (design sections 7, 8.3 and 10.2). Verification happens here, on the
//! receiving host, at delivery time.

use crate::deliver::deliverer_for;
use crate::jsonfile::DataResult;
use crate::ledger::{accept, receipt, AcceptContext};
use crate::proof::{coordinator_liveness, load_declarations, CoordinatorLiveness};
use serde_json::{json, Value};
use std::path::Path;

/// Handle one serve verb. `peer` is the authenticated (or asserted) origin host.
pub fn handle_verb(
    state: &Path,
    this_host: &str,
    peer: &str,
    verb: &str,
    payload: &Value,
) -> Value {
    match verb {
        "ping" => json!({
            "outcome": "pong",
            "host": this_host,
            "boot_id": crate::timeutil::boot_id(),
            "protocol": 1,
        }),
        "probe" => probe(state, this_host),
        "receipt" => {
            let team = payload["team"].as_str().unwrap_or_default();
            let id = payload["id"].as_str().unwrap_or_default();
            if !crate::model::valid_team_name(team) {
                return json!({"known": false, "id": id, "state": "unknown"});
            }
            // Resolve a raw peer ID to its minted entry first (#2566
            // review), then reconcile that queue item; the read stays pure.
            let local = crate::ledger::resolve_local_id(state, team, id);
            let _ = crate::ledger::reconcile_queue_delivery(state, team, &local);
            receipt(state, team, id)
        }
        "fence" => {
            let team = payload["team"].as_str().unwrap_or_default();
            let id = payload["id"].as_str().unwrap_or_default();
            let not_after = payload["not_after"].as_str().unwrap_or_default();
            // A peer may fence only IDs in a namespace it speaks for
            // (#2566 review): a sender this team's declaration accepts,
            // the team itself or its service form. The map is the
            // receiving declaration's own accepts list — never the
            // payload's say-so — so one sender cannot bar another's.
            let declarations = load_declarations(state).unwrap_or_default();
            let accepted: Vec<String> = declarations
                .iter()
                .find(|(name, _, _)| name == team)
                .map(|(_, _, declaration)| {
                    declaration
                        .accepts_from
                        .iter()
                        .map(|rule| rule.sender.clone())
                        .collect()
                })
                .unwrap_or_default();
            // The authenticated peer speaks for a namespace only when
            // this team's declaration accepts that sender; the team's
            // own namespace belongs to this host, so a remote peer
            // (peer != this_host) never speaks for it (#2566 review).
            let speaks_for = |ns: &str| {
                (peer == this_host && (ns == team || ns == format!("svc.{team}")))
                    || accepted.iter().any(|sender| {
                        crate::envelope::sender_namespace(sender) == ns || sender == ns
                    })
            };
            let claimed = id
                .strip_prefix("tm-")
                .and_then(|rest| rest.rsplit_once('-').map(|(ns, _)| ns.to_string()));
            let ns_for_fence = if crate::envelope::peer_id_is_renderable(id) {
                id[3..id.len() - 17].to_string()
            } else {
                claimed.clone().unwrap_or_default()
            };
            let ns_ok = if crate::envelope::peer_id_is_renderable(id) {
                speaks_for(&ns_for_fence)
            } else {
                claimed.as_deref().is_some_and(speaks_for)
                    || crate::ledger::read_entry(
                        state,
                        team,
                        &crate::ledger::resolve_local_id(state, team, id),
                    )
                    .is_some_and(|entry| {
                        speaks_for(&crate::envelope::sender_namespace(
                            entry["sender"].as_str().unwrap_or_default(),
                        ))
                    })
            };
            if !ns_ok {
                return json!({"outcome": "error", "detail": "fence ID namespace does not belong to a team this peer speaks for"});
            }
            match crate::ledger::fence_from(
                state,
                team,
                id,
                not_after,
                payload["body_sha256"].as_str(),
                Some(ns_for_fence.as_str()),
            ) {
                Ok(value) => value,
                Err(e) => json!({"outcome": "error", "detail": e.to_string()}),
            }
        }
        "accept" => match handle_accept(state, this_host, peer, payload) {
            Ok(answer) => answer,
            Err(e) => json!({"outcome": "error", "detail": e.to_string()}),
        },
        other => json!({"outcome": "error", "detail": format!("unknown verb {other:?}")}),
    }
}

fn handle_accept(state: &Path, this_host: &str, peer: &str, envelope: &Value) -> DataResult<Value> {
    let to_team = envelope["to"]["team"].as_str().unwrap_or_default();
    let declarations = load_declarations(state)?;
    let Some((_, _, declaration)) = declarations.iter().find(|(team, _, _)| team == to_team) else {
        return Ok(json!({
            "outcome": "route-refused",
            "state": Value::Null,
            "detail": format!("no declaration for team {to_team} on this host"),
        }));
    };
    let ledger_path =
        crate::ledger::entry_path(state, to_team, &crate::envelope::delivered_id(envelope));
    let team_state_dir = state.join("teams.d").join(to_team);
    let deliverer = deliverer_for(declaration, &team_state_dir, &ledger_path)?;
    let proof = envelope["from"]["proof"].as_str().unwrap_or("asserted");
    let proof_note = format!("sender proved on {peer} ({proof})");
    let relayed_by = envelope
        .get("relay_trace")
        .and_then(Value::as_array)
        .and_then(|trace| trace.first())
        .and_then(|hop| hop.get("relay"))
        .and_then(Value::as_str);
    let ctx = AcceptContext {
        state,
        this_host,
        declaration,
        via: &format!("serve:{peer}"),
        proof_note: &proof_note,
        relayed_by,
        peer_host: peer,
        via_chat_relay: false,
    };
    let answer = accept(&ctx, envelope, deliverer.as_ref())?;
    Ok(answer.to_json())
}

/// `probe --json`: what this host's own tools say (design section 7).
pub fn probe(state: &Path, this_host: &str) -> Value {
    let mut teams = Vec::new();
    let mut findings = Vec::new();
    match load_declarations(state) {
        Ok(declarations) => {
            for (team, path, declaration) in &declarations {
                let registry = declaration
                    .deliverer
                    .get("registry")
                    .and_then(Value::as_str)
                    .map(crate::jsonfile::expand_home);
                let liveness = coordinator_liveness(&declaration.designation, registry.as_deref());
                match &liveness {
                    CoordinatorLiveness::Live => {}
                    CoordinatorLiveness::NotLive => {
                        findings.push(json!({
                            "kind": "coordinator-not-live",
                            "team": team,
                            "detail": "the designated coordinator is not live (no live harness process with its recorded identity, and no active agentcloud session)",
                        }));
                    }
                    CoordinatorLiveness::Unreachable(reason) => {
                        findings.push(json!({
                            "kind": "coordinator-liveness-unverified",
                            "team": team,
                            "detail": format!("the designated coordinator's liveness is unverified: the agentcloud orchestrator is unreachable ({reason})"),
                        }));
                    }
                }
                let mut relay_peers = serde_json::Map::new();
                let mut relay_channels = Vec::new();
                for entry in &declaration.relay_channels {
                    for (sender, peer_team) in &entry.peers {
                        relay_peers.insert(sender.clone(), json!(peer_team));
                    }
                    relay_channels.push(json!({
                        "route": entry.route, "channel": entry.channel,
                        "fleet": entry.fleet, "peers": entry.peers,
                    }));
                }
                let coordinator = crate::proof::coordinator_identity(
                    &declaration.designation,
                    registry.as_deref(),
                );
                teams.push(json!({
                    "team": team,
                    "declaration": path.to_string_lossy(),
                    "deliverer": declaration.deliverer_kind,
                    "relay_peers": relay_peers,
                    "relay_pubkey": crate::relay::own_public_key(state, team, this_host),
                    "relay_channels": relay_channels,
                    "coordinator_live": liveness == CoordinatorLiveness::Live,
                    "coordinator_liveness": match &liveness {
                        CoordinatorLiveness::Live => "live",
                        CoordinatorLiveness::NotLive => "not-live",
                        CoordinatorLiveness::Unreachable(_) => "unverified",
                    },
                    "coordinator": coordinator.map(|c| json!({
                        "boot_id": c.boot_id, "pid": c.pid, "starttime_ticks": c.starttime_ticks,
                    })),
                }));
            }
        }
        Err(e) => findings.push(json!({"kind": "declaration-error", "detail": e.to_string()})),
    }
    json!({
        "outcome": "probe",
        "host": this_host,
        "boot_id": crate::timeutil::boot_id(),
        "protocol": 1,
        "teams": teams,
        "findings": findings,
        "echo": "agent-teams-probe",
    })
}
