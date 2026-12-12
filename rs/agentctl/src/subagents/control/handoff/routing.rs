//! Record delivery evidence. This path does not advance any traffic owner.

use super::*;

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RouteReceipt {
    message_id: String,
    confirmed_at: f64,
    route: Route,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Route {
    LaneNotice {
        lane: String,
    },
    TeamMessage {
        reply_team: String,
        reply_host: String,
    },
}

fn team_route(receipt: &Value, id: &str, queue: &Path) -> Result<Route> {
    let envelope = &receipt["envelope"];
    let reply = &envelope["reply_to"];
    let reply_team = reply["team"].as_str().filter(|value| !value.is_empty());
    let reply_host = reply["host"].as_str().filter(|value| !value.is_empty());
    let (Some(reply_team), Some(reply_host)) = (reply_team, reply_host) else {
        return Err(fail("team receipt has no complete reply route"));
    };
    let path = receipt["external_delivery_record"]
        .as_str()
        .map(Path::new)
        .filter(|path| path.is_absolute() && path.ends_with(format!("ledger/{id}.json")))
        .ok_or_else(|| fail("team receipt has no matching ledger entry path"))?;
    // The team ledger's atomically replaced entries are owner-writable, mode 0644.
    // Use the shared no-follow, owner-checked reader rather than a raw path read.
    let ledger = agent_queue::fsio::read_json(path).map_err(|error| fail(error.to_string()))?;
    if envelope["schema"] != "agent-teams-message/v1" || envelope["id"] != id {
        return Err(fail("team delivery has a different envelope identity"));
    }
    if ledger["id"] != id || ledger["envelope"] != *envelope {
        return Err(fail("team ledger no longer holds the delivered envelope"));
    }
    if !matches!(ledger["state"].as_str(), Some("accepted" | "delivered")) {
        return Err(fail("team ledger delivery is still unresolved"));
    }
    let target = ledger["target"]["queue_dir"].as_str().map(Path::new);
    if ledger["target"]["kind"] != "agentctl-queue"
        || target.is_none_or(|target| {
            !matches!((fs::canonicalize(target), fs::canonicalize(queue)),
                (Ok(target), Ok(queue)) if target == queue)
        })
    {
        return Err(fail("team ledger names a different queue target"));
    }
    Ok(Route::TeamMessage {
        reply_team: reply_team.to_owned(),
        reply_host: reply_host.to_owned(),
    })
}

impl<A: ManagedApi + ?Sized> ManagedAgents<'_, A> {
    /// The pinned successor acknowledges an actual local delivery after re-home.
    /// Queue state remains with the delivery owner. No route is changed here.
    pub fn acknowledge_coordinator_route(&self, id: &str, message_id: &str) -> Result<Value> {
        agent_queue::queue::validate_message_id(message_id)
            .map_err(|error| fail(error.to_string()))?;
        let _handoff = self.handoff_lock()?;
        let mut journal = self.handoff_for_id(id)?;
        let boundary = journal
            .rehome_completed_at
            .ok_or_else(|| fail("finish re-home before acknowledging a route"))?;
        let runtime = agent::SystemRuntime::default();
        let mut names = vec![&journal.outgoing.name, &journal.successor.name];
        names.extend(journal.lanes.iter().map(|lane| &lane.generation.name));
        names.sort_unstable();
        let _generations = names
            .into_iter()
            .map(|name| self.lock_exact_with_runtime(name, &runtime))
            .collect::<Result<Vec<_>>>()?;
        let _designation = self.designation_lock()?;
        self.verify_handoff_inventory(&journal)?;
        let successor = self.handoff_successor(&journal)?;
        if !self.caller_edge().is_some_and(|caller| {
            caller.agent == successor.name
                && caller.token == successor.token
                && caller.registry == self.registry_text()
        }) {
            return Err(fail(
                "only the proved successor may acknowledge its delivery",
            ));
        }
        if journal
            .route_receipts
            .iter()
            .any(|receipt| receipt.message_id == message_id)
        {
            return Ok(journal.report(Ok(())));
        }
        let old = self.queue(&journal.outgoing.name)?;
        let next = self.queue(&successor.name)?;
        let (outgoing, _) = agent::receipt(&old, message_id)?;
        let (incoming, _) = agent::receipt(&next, message_id)?;
        let outgoing = outgoing["state"].as_str().unwrap_or("unreadable");
        let incoming = incoming["state"].as_str().unwrap_or("unreadable");
        let proved = agent::verified_submission(&next, message_id);
        if outgoing != "unknown" || incoming != "delivered" || !proved {
            let submission = if proved { "proved" } else { "unproved" };
            return Err(fail(format!(
                "route delivery unresolved for {message_id}: outgoing queue {outgoing}, successor queue {incoming} ({submission} submission); inspect both receipts before any replay"
            )));
        }
        let receipt =
            agent::read_private_json(&next.join("processed").join(format!("{message_id}.json")))?;
        let confirmed_at = receipt["confirmed_at"]
            .as_f64()
            .filter(|time| *time >= boundary);
        let Some(confirmed_at) = confirmed_at else {
            return Err(fail("delivery confirmation predates the verified re-home"));
        };
        if receipt["queued_at"]
            .as_f64()
            .is_none_or(|time| time < boundary)
            || receipt["delivery_recipient"]["agent"] != successor.name
            || receipt["delivery_recipient"]["token"] != agent::token_marker(&successor.token)
            || receipt["delivery_pane"] != successor.pane
        {
            return Err(fail(
                "delivery is not a fresh proved submission to this successor generation",
            ));
        }
        let route = if receipt["external_delivery_record"].is_string() {
            team_route(&receipt, message_id, &next)?
        } else {
            let key = receipt[agent_queue::queue::SUPERSEDE_KEY]
                .as_str()
                .unwrap_or_default();
            let lane = journal.lanes.iter().find(|lane| {
                lane.parent == journal.outgoing.name
                    && crate::agent_watch::child_done_matches(
                        message_id,
                        key,
                        &lane.generation.name,
                    )
            });
            let lane = lane.ok_or_else(|| {
                fail("delivery is not a child-done notice from a moved direct lane")
            })?;
            if self.manager_target(&lane.generation.name)? != (successor.name, false) {
                return Err(fail(
                    "lane no longer routes directly to the planned successor",
                ));
            }
            Route::LaneNotice {
                lane: lane.generation.name.clone(),
            }
        };
        if journal
            .route_receipts
            .iter()
            .any(|entry| std::mem::discriminant(&entry.route) == std::mem::discriminant(&route))
        {
            return Err(fail(
                "this handoff already recorded a delivery of that kind",
            ));
        }
        journal.route_receipts.push(RouteReceipt {
            message_id: message_id.to_owned(),
            confirmed_at,
            route,
        });
        self.save_handoff(&journal)?;
        Ok(journal.report(Ok(())))
    }
}
