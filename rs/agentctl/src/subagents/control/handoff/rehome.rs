//! Verified lane edges only. This does not exercise chat or retire a coordinator.

use super::*;

impl<A: ManagedApi + ?Sized> ManagedAgents<'_, A> {
    pub(super) fn handoff_for_id(&self, id: &str) -> Result<Journal> {
        let journal = self
            .read_handoff()?
            .ok_or_else(|| fail("no coordinator handoff has been planned"))?;
        if journal.id != id {
            return Err(fail(
                "coordinator handoff ID does not match the active journal",
            ));
        }
        if journal.prepared.is_none() {
            return Err(fail(
                "prepare the successor before acknowledging or moving lanes",
            ));
        }
        Ok(journal)
    }

    fn verify_handoff_brief(
        &self,
        journal: &Journal,
        successor: &Generation,
        message_id: &str,
    ) -> Result<()> {
        agent_queue::queue::validate_message_id(message_id)
            .map_err(|error| fail(error.to_string()))?;
        let queue = self.queue(&successor.name)?;
        if !agent::verified_submission(&queue, message_id) {
            return Err(fail(
                "handoff brief needs a verified processed delivery receipt",
            ));
        }
        let receipt =
            agent::read_private_json(&queue.join("processed").join(format!("{message_id}.json")))?;
        let marker = format!("Handoff brief {}", journal.id);
        if receipt["recipient_agent"] != successor.name
            || receipt["recipient_token"] != agent::token_marker(&successor.token)
            || !receipt["text"]
                .as_str()
                .is_some_and(|text| text.lines().any(|line| line == marker))
        {
            return Err(fail(
                "handoff brief receipt does not match the plan and successor generation",
            ));
        }
        Ok(())
    }

    /// Record the prepared successor's acknowledgement of an admitted handoff brief.
    pub fn acknowledge_coordinator_handoff(&self, id: &str, message_id: &str) -> Result<Value> {
        let _handoff = self.handoff_lock()?;
        let mut journal = self.handoff_for_id(id)?;
        let runtime = agent::SystemRuntime::default();
        let _successor = self.lock_exact_with_runtime(&journal.successor.name, &runtime)?;
        self.verify_handoff_inventory(&journal)?;
        let successor = self.handoff_successor(&journal)?;
        if !self.caller_edge().is_some_and(|caller| {
            caller.agent == successor.name
                && caller.token == successor.token
                && caller.registry == self.registry_text()
        }) {
            return Err(fail(
                "only the proved prepared successor may acknowledge the handoff brief",
            ));
        }
        self.verify_handoff_brief(&journal, &successor, message_id)?;
        match &journal.brief_receipt {
            Some(existing) if existing != message_id => {
                return Err(fail("this handoff already has a different brief receipt"));
            }
            Some(_) => {}
            None => {
                journal.brief_receipt = Some(message_id.to_owned());
                self.save_handoff(&journal)?;
            }
        }
        Ok(journal.report(Ok(())))
    }

    /// Move the original direct lane edges, retaining their owner generation and runtime.
    pub fn rehome_coordinator_handoff(&self, id: &str) -> Result<Value> {
        let _handoff = self.handoff_lock()?;
        let mut journal = self.handoff_for_id(id)?;
        let names: BTreeSet<_> = std::iter::once(journal.outgoing.name.clone())
            .chain(std::iter::once(journal.successor.name.clone()))
            .chain(
                journal
                    .lanes
                    .iter()
                    .map(|lane| lane.generation.name.clone()),
            )
            .collect();
        // Use the same generation locks as start, stop and manage. Designation
        // follows them in the lock order used when a rename updates its designation.
        let runtime = agent::SystemRuntime::default();
        let _generations = names
            .iter()
            .map(|name| self.lock_exact_with_runtime(name, &runtime))
            .collect::<Result<Vec<_>>>()?;
        let _designation = self.designation_lock()?;
        self.verify_handoff_inventory(&journal)?;
        let successor = self.handoff_successor(&journal)?;
        let receipt = journal.brief_receipt.as_deref().ok_or_else(|| {
            fail("a durable successor acknowledgement is required before re-home")
        })?;
        self.verify_handoff_brief(&journal, &successor, receipt)?;
        let edge = Edge {
            agent: successor.name.clone(),
            token: successor.token.clone(),
            registry: self.registry_text(),
            proof: PROOF_ASSIGNED.to_owned(),
            unknown: Default::default(),
        };
        let direct: Vec<_> = journal
            .lanes
            .iter()
            .filter(|lane| lane.parent == journal.outgoing.name)
            .map(|lane| lane.generation.clone())
            .collect();
        for lane in direct {
            let mut record = self.load(&lane.name)?;
            let actual = self.handoff_generation(&record)?;
            let existing = journal
                .moves
                .iter()
                .position(|intent| intent.lane == lane.name);
            let index = match existing {
                Some(index) => {
                    if journal.moves[index].destination != edge {
                        return Err(fail(
                            "recorded lane intent has a different successor generation",
                        ));
                    }
                    index
                }
                None => {
                    if actual != lane {
                        return Err(fail(format!("lane {:?} changed before intent", lane.name)));
                    }
                    journal.moves.push(LaneMove {
                        lane: lane.name.clone(),
                        destination: edge.clone(),
                        applied: false,
                    });
                    self.save_handoff(&journal)?;
                    journal.moves.len() - 1
                }
            };
            let mut moved = lane.clone();
            moved.manager = Some(edge.clone());
            if actual == lane && !journal.moves[index].applied {
                self.handoff_successor(&journal)?;
                self.save_manager_edge(&mut record, Some(&edge))?;
            } else if actual != moved {
                return Err(fail(format!(
                    "lane {:?} no longer matches its original or intended edge",
                    lane.name
                )));
            }
            let readback = self.load(&lane.name)?;
            if self.handoff_generation(&readback)? != moved
                || self.manager_target(&lane.name)? != (successor.name.clone(), false)
            {
                return Err(fail(format!(
                    "cannot verify the new manager route for {:?}",
                    lane.name
                )));
            }
            if !journal.moves[index].applied {
                journal.moves[index].applied = true;
                self.save_handoff(&journal)?;
            }
        }
        if journal.rehome_completed_at.is_none() {
            journal.rehome_completed_at = Some(now_seconds());
            self.save_handoff(&journal)?;
        }
        Ok(journal.report(Ok(())))
    }
}
