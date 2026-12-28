//! The receiving host's protocol endpoint: `serve` verbs and `probe`
//! (design sections 7, 8.3 and 10.2). Verification happens here, on the
//! receiving host, at delivery time.

use crate::deliver::deliverer_for_envelope;
use crate::jsonfile::DataResult;
use crate::ledger::{accept, receipt, AcceptContext, PeerAuth};
use crate::proof::{coordinator_liveness, load_declarations, CoordinatorLiveness};
use serde_json::{json, Value};
use std::path::Path;

/// Handle one serve verb for a peer the caller named itself. Direct
/// mail is judged against that name; a relayed envelope is refused,
/// because no hub has been authenticated (#3115).
pub fn handle_verb(
    state: &Path,
    this_host: &str,
    peer: &str,
    verb: &str,
    payload: &Value,
) -> Value {
    handle_verb_with_peer_auth(state, this_host, peer, PeerAuth::Asserted, verb, payload)
}

/// Handle one serve verb, saying how strongly the route named `peer`.
/// Only a dedicated key's forced command passes `PeerAuth::Key`, and
/// only that peer may carry the one hub hop section 11.6 allows.
pub fn handle_verb_with_peer_auth(
    state: &Path,
    this_host: &str,
    peer: &str,
    peer_auth: PeerAuth,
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
            // A fence from authenticated host H may name only
            // namespaces routed to H in the teams data (#2566 review,
            // option A): the namespace's team entries name their hosts,
            // and a service namespace names hosts registering it. The
            // local peer (this host) may fence its own declared teams.
            // No topology host for a namespace refuses the fence; the
            // local CLI fence is unchanged. This relies on the teams
            // file being correct: a topology edit is now a
            // security-relevant change (noted in #2566).
            let teams_path = std::env::var("AGENT_TEAMS_FILE")
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|_| crate::proof::config_dir().join("teams.json"));
            let teams_file = crate::model::load_teams(&teams_path).ok();
            let hosts_for = |ns: &str| -> Vec<String> {
                let Some(file) = &teams_file else {
                    return Vec::new();
                };
                let mut hosts = Vec::new();
                if let Some(service) = ns.strip_prefix("svc.") {
                    for (host, record) in &file.hosts {
                        if record.services.contains_key(service) {
                            hosts.push(host.clone());
                        }
                    }
                }
                if let Some(record) = file.teams.get(ns) {
                    for entry in &record.entries {
                        hosts.push(entry.host.clone());
                    }
                }
                hosts
            };
            let speaks_for = |ns: &str| {
                hosts_for(ns).iter().any(|host| host == peer)
                    || (peer == this_host
                        && load_declarations(state).is_ok_and(|decls| {
                            decls
                                .iter()
                                .any(|(name, _, _)| name == ns || ns == format!("svc.{name}"))
                        }))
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
            match crate::ledger::fence_from_peer(
                state,
                team,
                id,
                not_after,
                payload["body_sha256"].as_str(),
                Some(ns_for_fence.as_str()),
                Some(peer),
            ) {
                Ok(value) => value,
                Err(e) => json!({"outcome": "error", "detail": e.to_string()}),
            }
        }
        "accept" => match handle_accept(state, this_host, peer, peer_auth, payload) {
            Ok(answer) => answer,
            Err(e) => json!({"outcome": "error", "detail": e.to_string()}),
        },
        other => json!({"outcome": "error", "detail": format!("unknown verb {other:?}")}),
    }
}

fn handle_accept(
    state: &Path,
    this_host: &str,
    peer: &str,
    peer_auth: PeerAuth,
    envelope: &Value,
) -> DataResult<Value> {
    let proof = envelope["from"]["proof"].as_str().unwrap_or("asserted");
    accept_arrival(
        state,
        this_host,
        peer,
        peer_auth,
        envelope,
        &format!("serve:{peer}"),
        &format!("sender proved on {peer} ({proof})"),
    )
}

/// Accept one envelope that arrived by a direct route: find its team,
/// choose the deliverer, and let the ledger judge it. `via` is recorded
/// and rendered; `proof_note` tells the reader who vouches for the sender.
pub fn accept_arrival(
    state: &Path,
    this_host: &str,
    peer: &str,
    peer_auth: PeerAuth,
    envelope: &Value,
    via: &str,
    proof_note: &str,
) -> DataResult<Value> {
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
    let (deliverer, routing_warning) =
        deliverer_for_envelope(state, declaration, &team_state_dir, &ledger_path, envelope)?;
    // The ledger reads the whole relay trace (#3115); serve only says
    // who the route named, and how strongly.
    let ctx = AcceptContext {
        state,
        this_host,
        declaration,
        via,
        proof_note,
        peer_host: peer,
        peer_auth,
        via_chat_relay: false,
        routing_warning,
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
                    "accepts_from": declaration.raw.get("accepts_from").cloned().unwrap_or_else(|| json!([])),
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
