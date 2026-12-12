//! Durable preparation for coordinator succession. Routing and exit need
//! independent readiness evidence and are outside this command's authority.

use super::*;

mod rehome;
mod routing;

const SCHEMA: &str = "agentctl-coordinator-handoff/v1";

fn forbidden_chat_argument(argument: &str) -> bool {
    matches!(
        argument.split('=').next(),
        Some("--channels" | "--dangerously-load-development-channels" | "--plugin-dir")
    )
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct Generation {
    name: String,
    token: String,
    harness: String,
    pane: String,
    workspace: String,
    cwd: String,
    session: Option<String>,
    process: CustomProcessIdentity,
    slot: Option<String>,
    manager: Option<Edge>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct Lane {
    generation: Generation,
    parent: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct Successor {
    name: String,
    profile: String,
    cwd: PathBuf,
    harness: String,
    model: Option<String>,
    reasoning_effort: Option<String>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Journal {
    schema: String,
    id: String,
    planned_at: f64,
    designation_at: f64,
    designation_token: String,
    outgoing: Generation,
    lanes: Vec<Lane>,
    successor: Successor,
    prepared: Option<Generation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    brief_receipt: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    moves: Vec<LaneMove>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    rehome_completed_at: Option<f64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    route_receipts: Vec<routing::RouteReceipt>,
}

/// An intent retains the original edge in the immutable planned lane inventory.
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct LaneMove {
    lane: String,
    destination: Edge,
    applied: bool,
}

impl Journal {
    fn purpose(&self) -> String {
        format!("Coordinator handoff preparation {}", self.id)
    }

    fn report(&self, verification: Result<()>) -> Value {
        let (verified, blocker) = match verification {
            Ok(()) => (true, None),
            Err(error) => (false, Some(error.to_string())),
        };
        let lanes: Vec<_> = self
            .lanes
            .iter()
            .map(|lane| {
                json!({
                    "name": lane.generation.name,
                    "parent": lane.parent,
                    "pane": lane.generation.pane,
                    "slot": lane.generation.slot,
                    "direct": lane.parent == self.outgoing.name,
                })
            })
            .collect();
        json!({
            "schema": self.schema,
            "id": self.id,
            "phase": if self.rehome_completed_at.is_some() || !self.moves.is_empty() { "rehome" } else if self.prepared.is_some() { "prepared" } else { "planned" },
            "brief_receipt": self.brief_receipt,
            "rehome_completed_at": self.rehome_completed_at,
            "lane_routes_verified": verified && self.rehome_completed_at.is_some(),
            "route_receipts": self.route_receipts,
            "lane_moves": self.moves.iter().map(|intent| json!({
                "lane": intent.lane, "applied": intent.applied
            })).collect::<Vec<_>>(),
            "verified": verified,
            "blocker": blocker,
            "planned_at": self.planned_at,
            "outgoing": self.outgoing.name,
            "successor": self.successor.name,
            "successor_pane": self.prepared.as_ref().map(|generation| &generation.pane),
            "profile": self.successor.profile,
            "harness": self.successor.harness,
            "cwd": self.successor.cwd,
            "lanes": lanes,
            "launch_purpose": self.purpose(),
            "routing_ready": false,
            "exit_ready": false,
            "next": if self.rehome_completed_at.is_some() {
                "Acknowledge a verified lane notice and explicitly addressed team receipt; designation, chat and exit remain gated"
            } else if self.prepared.is_some() {
                "Acknowledge the handoff brief and re-home lanes; chat routing and exit require separate proof"
            } else {
                "Verify the profile is chat-disabled, start it with --no-edges and the launch purpose, then run coordinator handoff prepare"
            },
        })
    }
}

impl<A: ManagedApi + ?Sized> ManagedAgents<'_, A> {
    fn handoff_directory(&self) -> PathBuf {
        self.registry.join("coordinator-handoffs")
    }

    fn handoff_lock(&self) -> Result<File> {
        agent::validate_private_directory(&self.registry, "agent registry", false)?;
        let directory = self.handoff_directory();
        agent::create_private_directory(&directory, "coordinator handoff directory", false, false)?;
        let lock =
            agent::open_private_lock(&directory.join("prepare.lock"), "handoff preparation lock")?;
        lock.lock_exclusive()
            .map_err(|error| fail(error.to_string()))?;
        Ok(lock)
    }

    fn read_handoff(&self) -> Result<Option<Journal>> {
        self.read_handoff_at(&self.handoff_directory().join("active.json"))
    }

    fn read_handoff_at(&self, path: &Path) -> Result<Option<Journal>> {
        match fs::symlink_metadata(path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(fail(format!("cannot inspect coordinator handoff: {error}"))),
            Ok(_) => {}
        }
        agent::validate_private_directory(&self.registry, "agent registry", false)?;
        agent::validate_private_directory(
            &self.handoff_directory(),
            "coordinator handoff directory",
            false,
        )?;
        let journal: Journal = serde_json::from_value(agent::read_private_json(path)?)
            .map_err(|error| fail(format!("cannot read coordinator handoff: {error}")))?;
        if journal.schema != SCHEMA {
            return Err(fail("unsupported coordinator handoff journal schema"));
        }
        Ok(Some(journal))
    }

    fn save_handoff(&self, journal: &Journal) -> Result<()> {
        let document = serde_json::to_value(journal).map_err(|error| fail(error.to_string()))?;
        agent::atomic_json(&self.handoff_directory().join("active.json"), &document)
    }

    fn handoff_generation(&self, record: &AgentRecord) -> Result<Generation> {
        if record.lifecycle != "running" || record.is_cloud() || record.is_headless() {
            return Err(fail(format!(
                "handoff needs a running local interactive agent: {:?}",
                record.name
            )));
        }
        let process = record
            .acting_process()
            .filter(|identity| self.client.process_liveness(identity) == ProcessLiveness::Alive)
            .ok_or_else(|| {
                fail(format!(
                    "cannot prove the live process of {:?}",
                    record.name
                ))
            })?;
        let pane = self.checked(record)?;
        Ok(Generation {
            name: record.name.clone(),
            token: record.token.clone(),
            harness: record.harness.clone(),
            pane: pane.pane_id,
            workspace: pane.workspace_id,
            cwd: pane.cwd,
            session: pane.session_value,
            process: process.clone(),
            slot: record.slot.clone(),
            manager: record.edge(MANAGED_BY),
        })
    }

    fn handoff_inventory(&self, successor: &str) -> Result<(Designation, Generation, Vec<Lane>)> {
        let records = every_record_at(&self.registry)?;
        let (designation, outgoing) = self
            .designated_record(&records)?
            .and_then(|(designation, record)| record.map(|record| (designation, record)))
            .ok_or_else(|| fail("handoff needs a designated coordinator with a running record"))?;
        if outgoing.name == successor {
            return Err(fail("successor must differ from the outgoing coordinator"));
        }
        let nodes = Self::control_nodes(&records);
        let registry = Path::new(&self.registry);
        let mut lanes = Vec::new();
        for record in &records {
            if record.name == outgoing.name || record.name == successor {
                continue;
            }
            let mut parents = manager_chain(&nodes, registry, &record.name);
            let parent = if parents.is_empty() {
                outgoing.name.clone()
            } else {
                parents.remove(0)
            };
            lanes.push(Lane {
                generation: self.handoff_generation(record)?,
                parent,
            });
        }
        Ok((designation, self.handoff_generation(&outgoing)?, lanes))
    }

    fn read_successor_profile(
        &self,
        name: &str,
        profile: &str,
        cwd: &Path,
    ) -> Result<(Successor, Vec<String>)> {
        super::name(name)?;
        let cwd = fs::canonicalize(cwd).map_err(|error| {
            fail(format!(
                "cannot resolve successor working directory: {error}"
            ))
        })?;
        if !cwd.is_dir() {
            return Err(fail("successor working directory must be a directory"));
        }
        let root = crate::profiles::configuration_root(&cwd, &self.registry, false)?;
        let (_, profiles) = crate::profiles::load_profiles(&root, false)?;
        let launch = profiles
            .get(profile)
            .ok_or_else(|| fail(format!("unknown launch profile {profile:?}")))?;
        if launch.mode != "interactive" || launch.cloud.is_some() {
            return Err(fail(
                "handoff preparation requires a local interactive launch profile",
            ));
        }
        if launch
            .argv
            .iter()
            .any(|argument| forbidden_chat_argument(argument))
        {
            return Err(fail(
                "handoff preparation refuses a profile that explicitly loads channels or plugins",
            ));
        }
        Ok((
            Successor {
                name: name.to_owned(),
                profile: profile.to_owned(),
                cwd,
                harness: launch.harness.clone(),
                model: launch.model.clone(),
                reasoning_effort: launch.reasoning_effort.clone(),
            },
            launch.argv.clone(),
        ))
    }

    fn verify_handoff_inventory(&self, journal: &Journal) -> Result<()> {
        let (designation, outgoing, mut lanes) = self.handoff_inventory(&journal.successor.name)?;
        if designation.set_at != journal.designation_at
            || designation.token != journal.designation_token
            || outgoing != journal.outgoing
        {
            return Err(fail(
                "outgoing coordinator or designation generation changed",
            ));
        }
        for (actual, expected) in lanes.iter_mut().zip(&journal.lanes) {
            if actual.generation.name != expected.generation.name {
                break;
            }
            if let Some(intent) = journal
                .moves
                .iter()
                .find(|intent| intent.lane == actual.generation.name)
            {
                if actual.generation.manager.as_ref() == Some(&intent.destination)
                    && actual.parent == intent.destination.agent
                {
                    actual.generation.manager = expected.generation.manager.clone();
                    actual.parent = expected.parent.clone();
                } else if intent.applied {
                    return Err(fail(format!(
                        "applied handoff edge for {:?} changed",
                        intent.lane
                    )));
                }
            }
        }
        if lanes != journal.lanes {
            return Err(fail("lane inventory or a recorded lane generation changed"));
        }
        let spec = &journal.successor;
        if &self
            .read_successor_profile(&spec.name, &spec.profile, &spec.cwd)?
            .0
            != spec
        {
            return Err(fail("successor launch profile changed"));
        }
        Ok(())
    }

    fn handoff_successor(&self, journal: &Journal) -> Result<Generation> {
        let spec = &journal.successor;
        let record = self.load(&spec.name)?;
        if record.name != spec.name
            || record.adapter != "herdr"
            || record.paused
            || record.resume.is_some()
            || record.profile.as_deref() != Some(&spec.profile)
            || record.created_at < journal.planned_at
            || record.purpose().as_deref() != Some(journal.purpose().as_str())
            || record.harness != spec.harness
            || record.model != spec.model
            || record.reasoning_effort != spec.reasoning_effort
            || Path::new(&record.cwd) != spec.cwd
            || record.edge(MANAGED_BY).is_some()
        {
            return Err(fail(
                "successor record does not match the planned fresh profile launch; check --profile, --cwd, --no-edges and --purpose",
            ));
        }
        let (_, profile_argv) =
            self.read_successor_profile(&spec.name, &spec.profile, &spec.cwd)?;
        let recorded_launch = record
            .launch_spec
            .as_ref()
            .filter(|launch| {
                launch["source"] == "start"
                    && launch["schema"] == launch_spec::SCHEMA
                    && launch["profile"] == spec.profile
            })
            .ok_or_else(|| fail("successor needs a recorded managed start launch"))?;
        let actual_argv = recorded_launch["argv"]
            .as_array()
            .ok_or_else(|| fail("successor managed start has no recorded launch arguments"))?;
        if actual_argv
            .iter()
            .filter_map(Value::as_str)
            .any(forbidden_chat_argument)
            || record
                .arguments
                .iter()
                .any(|argument| forbidden_chat_argument(argument))
        {
            return Err(fail(
                "successor recorded launch explicitly loads channels or plugins",
            ));
        }
        if record.user_args.as_ref() != Some(&profile_argv)
            || recorded_launch["argv"] != json!(record.arguments)
        {
            return Err(fail("successor recorded launch arguments do not match the checked profile and managed start"));
        }
        let generation = self.handoff_generation(&record)?;
        if generation.session.is_none()
            || std::iter::once(&journal.outgoing)
                .chain(journal.lanes.iter().map(|lane| &lane.generation))
                .any(|other| {
                    other.pane == generation.pane
                        || other.process == generation.process
                        || (other.harness == generation.harness
                            && other.session == generation.session)
                })
        {
            return Err(fail(
                "successor needs its own observed native conversation, pane and process",
            ));
        }
        if journal
            .prepared
            .as_ref()
            .is_some_and(|pinned| pinned != &generation)
        {
            return Err(fail("prepared successor generation changed"));
        }
        Ok(generation)
    }

    /// Persist one preparation intent, leaving the old coordinator in charge.
    pub fn plan_coordinator_handoff(
        &self,
        successor: &str,
        profile: &str,
        cwd: &Path,
    ) -> Result<Value> {
        let _lock = self.handoff_lock()?;
        let (successor, _) = self.read_successor_profile(successor, profile, cwd)?;
        if let Some(journal) = self.read_handoff()? {
            if journal.successor != successor {
                return Err(fail(
                    "this registry already has a different active coordinator handoff",
                ));
            }
            return Ok(journal.report(self.verify_coordinator_handoff(&journal)));
        }
        if !self.record_absent(&successor.name)? || self.resolve_alias(&successor.name)?.is_some() {
            return Err(fail("choose an unused successor name before planning"));
        }
        let (designation, outgoing, lanes) = self.handoff_inventory(&successor.name)?;
        let journal = Journal {
            schema: SCHEMA.to_owned(),
            id: crate::chat_runtime::random_operation_uuid()
                .map_err(|error| fail(error.to_string()))?,
            planned_at: now_seconds(),
            designation_at: designation.set_at,
            designation_token: designation.token,
            outgoing,
            lanes,
            successor,
            prepared: None,
            brief_receipt: None,
            moves: Vec::new(),
            rehome_completed_at: None,
            route_receipts: Vec::new(),
        };
        self.save_handoff(&journal)?;
        Ok(journal.report(Ok(())))
    }

    fn verify_coordinator_handoff(&self, journal: &Journal) -> Result<()> {
        self.verify_handoff_inventory(journal)?;
        if journal.prepared.is_some() {
            self.handoff_successor(journal)?;
        }
        Ok(())
    }

    /// Inspect the durable phase and recheck live evidence without writing anything.
    pub fn coordinator_handoff_status(&self) -> Result<Value> {
        let journal = self
            .read_handoff()?
            .ok_or_else(|| fail("no coordinator handoff has been planned"))?;
        Ok(journal.report(self.verify_coordinator_handoff(&journal)))
    }

    /// Pin the exact successor produced by the planned `start` command. A retry
    /// verifies the same generation and never adopts a replacement by name.
    pub fn prepare_coordinator_handoff(&self, id: &str) -> Result<Value> {
        let _lock = self.handoff_lock()?;
        let mut journal = self
            .read_handoff()?
            .ok_or_else(|| fail("no coordinator handoff has been planned"))?;
        if journal.id != id {
            return Err(fail(
                "coordinator handoff ID does not match the active journal",
            ));
        }
        self.verify_handoff_inventory(&journal)?;
        let successor = self.handoff_successor(&journal)?;
        if journal.prepared.is_none() {
            journal.prepared = Some(successor);
            self.save_handoff(&journal)?;
        }
        Ok(journal.report(Ok(())))
    }
    /// Archive an exact preparation journal without consulting or changing its agents.
    pub fn abort_coordinator_handoff(&self, id: &str) -> Result<Value> {
        if !crate::chat_runtime::valid_operation_uuid(id) {
            return Err(fail("invalid coordinator handoff ID"));
        }
        let _lock = self.handoff_lock()?;
        let directory = self.handoff_directory();
        let archive = directory.join(format!("{id}.aborted.json"));
        let active = self.read_handoff()?;
        if let Some(archived) = self.read_handoff_at(&archive)? {
            if archived.id != id || active.as_ref().is_some_and(|journal| journal.id == id) {
                return Err(fail(
                    "coordinator handoff archive conflicts with active state",
                ));
            }
            agent::sync_directory(&directory)?;
            return Ok(json!({"id": id, "phase": "aborted", "replayed": true, "archive": archive}));
        }
        if !active.as_ref().is_some_and(|journal| journal.id == id) {
            return Err(fail(
                "coordinator handoff ID does not match the active journal",
            ));
        }
        if active.is_some_and(|journal| !journal.moves.is_empty()) {
            return Err(fail("lane re-home may already have changed an edge; rollback is not supported by preparation abort"));
        }
        fs::rename(directory.join("active.json"), &archive)
            .map_err(|error| fail(format!("cannot archive coordinator handoff: {error}")))?;
        agent::sync_directory(&directory)?;
        Ok(json!({"id": id, "phase": "aborted", "replayed": false, "archive": archive}))
    }
}
