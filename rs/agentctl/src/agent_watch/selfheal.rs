//! A provably stuck headless turn recovers itself (#3473
//! agentctl-stuck-turn-selfheal), without another team noticing.
//!
//! The incident behind this sweep had every signal a person would want and
//! no rule that could act on one. A headless coordinator sat in one turn for
//! a day and a half after a policy denial never reached its harness, with
//! owner work queueing behind it, while the bridge alarmed every five
//! minutes and the watcher reported a silent lane it wasn't allowed to
//! touch: pane auto-interrupt needs a screen, the recovery ladder needs a
//! screen, the designated coordinator gets no episodes, and the health
//! sweep calls anything `working` healthy however old the turn is.
//!
//! There's deliberately no maximum turn length here. A gate that runs for
//! hours is legitimate work, and a wall-clock cap would kill it for taking
//! the time it needs. What this sweep bounds is *progress*: a turn whose
//! event log, tool counters and declared progress metric all stand still
//! across rechecks, while owner work waits past its own bound. Coordinators
//! get a much tighter bound than workers, because a coordinator's queue
//! holds the owner and a coordinator doing hours of silent work in its own
//! session is already the failure. A broken invariant — a denied approval
//! whose call never completed, with nothing else open and no tool process
//! under the harness — doesn't wait for the owner to be inconvenienced at
//! all, since that turn can't advance however long anybody leaves it.
//!
//! Recovery escalates one step at a time, with a cooldown between steps and
//! a bound on the whole episode: a notice past the stuck agent, an
//! interrupt of the exact turn (a no-retry note queues first, so the next
//! turn reads why), a wrapper restart that keeps the session and the queue,
//! and a replacement coordinator only when the ladder can name its proof.
//! Nothing here answers an approval, touches a queue item, or acts on a log
//! it couldn't read.

use super::*;

/// How a stuck headless turn may be recovered (#3473).
#[derive(Clone, Debug)]
pub struct SelfHeal {
    /// No progress for this long, with owner work waiting, makes a
    /// worker's turn a candidate. Zero turns the whole sweep off.
    pub after: Duration,
    /// The same bound for the designated coordinator, whose queue holds
    /// the owner.
    pub coordinator_after: Duration,
    /// A denied approval whose call never completed is a candidate after
    /// this long, whatever waits behind it.
    pub denied_after: Duration,
    /// Agents the sweep must never act on.
    pub opt_out: Vec<String>,
    /// Profile for replacing a live coordinator the ladder couldn't
    /// recover. Its own switch, because `--health-turnover` consented to
    /// replacing a rechecked-dead one, which isn't the same permission.
    pub replace_profile: Option<String>,
}

impl SelfHeal {
    /// The defaults a watcher runs with unless its flags say otherwise:
    /// five hours for a worker, an hour for a coordinator, five minutes
    /// for a denial that never produced a result.
    #[must_use]
    pub const fn defaults() -> Self {
        Self {
            after: Duration::from_secs(5 * 3600),
            coordinator_after: Duration::from_secs(3600),
            denied_after: Duration::from_secs(300),
            opt_out: Vec::new(),
            replace_profile: None,
        }
    }

    /// Off entirely, for fixtures whose subject isn't this sweep.
    #[must_use]
    pub const fn off() -> Self {
        Self {
            after: Duration::ZERO,
            coordinator_after: Duration::ZERO,
            denied_after: Duration::ZERO,
            opt_out: Vec::new(),
            replace_profile: None,
        }
    }
}

/// Rechecks must be at least this far apart before stillness counts. One
/// pass can't tell a silent tool from a busy one, since a tool's counters
/// only mean something beside the counters a minute ago.
const RECHECK_SECONDS: f64 = 60.0;
/// An exhausted episode isn't tried again for this long.
const COOLDOWN_SECONDS: f64 = 6.0 * 3600.0;
/// Failed steps one episode may take before it gives up and alarms.
const MAX_FAILURES: u32 = 3;

/// One stuck turn under the sweep, persisted so the rechecks, the step it
/// reached and its cooldown survive watcher restarts.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub(super) struct SelfHealEntry {
    /// The turn and the evidence that names it; a different one is a
    /// different episode, whatever the last one reached.
    fingerprint: String,
    /// `denied` or `silent`.
    kind: String,
    /// The tool counters and progress value last seen. Any movement here
    /// is progress, and the episode starts over.
    counters: BTreeMap<String, (u64, u64)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    progress: Option<String>,
    /// Passes that found this exact turn still, rechecks included.
    checks: u32,
    first_seen_at: f64,
    last_check_at: f64,
    /// `watching`, `noticed`, `interrupted`, `restarted`, `replaced` or
    /// `exhausted`.
    stage: String,
    stage_at: f64,
    #[serde(default)]
    failures: u32,
    /// Recovery notes that couldn't queue. They don't spend the ladder's
    /// failure budget, since nothing was interrupted by any of them.
    #[serde(default)]
    note_failures: u32,
    /// Retries of an owed recovery itself, apart from the ladder's
    /// failures, so a debt that starts at three still tells somebody.
    #[serde(default)]
    owed_failures: u32,
    /// What each step did, for the proof a replacement must name.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    steps: Vec<Value>,
    /// The judged turn and progress, so a later pass can tell proved
    /// progress from a pass that simply couldn't judge the agent.
    #[serde(default)]
    turn: u64,
    #[serde(default)]
    progress_seq: u64,
    #[serde(default)]
    coordinator: bool,
    /// When a pass last actually saw this agent. Unknown and unchecked
    /// passes keep the episode; only a long absence prunes it.
    #[serde(default)]
    last_seen_at: f64,
    /// The proof a relaunch or replacement still owes, when a step
    /// stopped something and couldn't finish.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    owed_proof: Option<Value>,
}

/// What one pass proved about one turn.
struct Finding {
    kind: &'static str,
    fingerprint: String,
    counters: BTreeMap<String, (u64, u64)>,
    progress: Option<String>,
    turn: u64,
    progress_seq: u64,
    silent_seconds: f64,
    bound_seconds: f64,
    owner_waiting: usize,
    owner_oldest_seconds: Option<f64>,
    detail: String,
    /// The call that owes a result and its decision, for an honest note.
    refused: Option<(String, String, String, String)>,
    record_token: Option<String>,
    coordinator: bool,
}

impl Finding {
    fn grace(&self) -> f64 {
        match self.kind {
            "denied" => 120.0,
            _ if self.coordinator => 300.0,
            _ => 900.0,
        }
    }

    fn proof(&self, entry: &SelfHealEntry) -> Value {
        json!({
            "kind": self.kind,
            "turn": self.turn,
            "progress_seq": self.progress_seq,
            "silent_seconds": self.silent_seconds.round(),
            "bound_seconds": self.bound_seconds,
            "owner_waiting": self.owner_waiting,
            "owner_oldest_seconds": self.owner_oldest_seconds.map(f64::round),
            "checks": entry.checks,
            "first_seen_at": entry.first_seen_at,
            "steps": entry.steps,
            "counters": self.counters,
            "progress": self.progress,
            "record_token": self.record_token,
            "detail": self.detail,
        })
    }
}

/// Whether this observation proves a stuck turn, and on what evidence.
/// `owner` is this pass's waiting-owner row for the agent, when it has one.
///
/// Every refusal here is a case where the watcher can't know. A log it
/// couldn't read, a harness whose processes it couldn't sample, work
/// re-parented into a scope it can't name, an approval genuinely waiting
/// for a person, a wrapper restarting its harness: none of those is a
/// stuck turn, and none of them becomes one by standing still.
fn finding(
    observation: &Observation,
    coordinator: bool,
    owner: Option<&Value>,
    now: f64,
    options: &WatchAgentsOptions,
) -> Option<Finding> {
    let policy = &options.self_heal;
    if policy.after.is_zero()
        || policy.opt_out.iter().any(|name| name == &observation.name)
        || observation.finish_only
        || observation.status != "working"
    {
        return None;
    }
    let view = observation.headless.as_ref()?;
    if view.unreadable.is_some() || view.restarting {
        return None;
    }
    let busy_since = view.busy_since?;
    let last_progress = view.last_progress_at?;
    let work = observation.work.as_ref()?;
    if work.scope_unverified || work.cgroup_unreadable || !work.scoped_live.is_empty() {
        return None;
    }
    // A prompt waiting for a person holds the turn legitimately, unless
    // it's the very prompt whose decision never produced a result.
    if let Some((id, ..)) = &view.pending_approval {
        if !view
            .unresolved_decisions
            .iter()
            .any(|(open, ..)| open == id)
        {
            return None;
        }
    }
    let silent = (now - last_progress).max(0.0);
    let counters: BTreeMap<String, (u64, u64)> = work
        .items
        .iter()
        .map(|item| (item.key.clone(), (item.cpu_ticks, item.io_bytes)))
        .collect();
    if observation
        .progress
        .as_ref()
        .is_some_and(|reading| reading.error.is_some())
    {
        return None;
    }
    let progress = observation
        .progress
        .as_ref()
        .and_then(|reading| reading.value.clone());
    let owner_waiting = owner
        .and_then(|row| row["waiting"].as_u64())
        .and_then(|count| usize::try_from(count).ok())
        .unwrap_or(0);
    let owner_oldest = owner.and_then(|row| row["oldest_seconds"].as_f64());
    let open: Vec<&str> = view.open_tools.iter().map(|(id, ..)| id.as_str()).collect();
    let base = |kind, bound: Duration, detail, refused| Finding {
        kind,
        fingerprint: format!(
            "{kind}/turn-{}/seq-{}/open-{}",
            view.turn,
            view.last_progress_seq,
            open.join(",")
        ),
        counters: counters.clone(),
        progress: progress.clone(),
        turn: view.turn,
        progress_seq: view.last_progress_seq,
        silent_seconds: silent,
        bound_seconds: bound.as_secs_f64(),
        owner_waiting,
        owner_oldest_seconds: owner_oldest,
        detail,
        refused,
        record_token: observation.record_token.clone(),
        coordinator,
    };
    // A denied call owes a result at once. When it's the only call open
    // and no tool process runs under the harness, nothing in that turn can
    // advance it, so this doesn't wait for owner work to pile up.
    if let Some((id, tool_use_id, tool, summary, at, decision)) = view.unresolved_decisions.first()
    {
        let only_refused = view.open_tools.iter().all(|(open, ..)| {
            view.unresolved_decisions
                .iter()
                .any(|(_, refused, ..)| refused == open)
        });
        if only_refused
            && work.items.is_empty()
            && now - at >= policy.denied_after.as_secs_f64()
            && silent >= policy.denied_after.as_secs_f64()
        {
            return Some(base(
                "denied",
                policy.denied_after,
                format!(
                    "approval {id} was decided {decision} {} min ago and its {tool} call ({summary}) \
                     never completed; it's the only call open and no tool runs under the \
                     harness, so turn {} can't advance",
                    ((now - at) / 60.0).round(),
                    view.turn
                ),
                Some((id.clone(), tool.clone(), summary.clone(), decision.clone())),
            ));
        }
        let _ = tool_use_id;
    }
    // Everything else needs owner work past its bound as well as silence.
    // A worker nobody is waiting on keeps its long turn.
    let bound = if coordinator {
        policy.coordinator_after
    } else {
        policy.after
    };
    // A coordinator with a call open may be waiting on internal
    // subagents, a remote call or a lock, none of which a headless
    // observation can see; that isn't proof, however silent it is. A
    // worker's open call at least has to have a local process whose
    // counters the rechecks can judge.
    if (coordinator && !view.open_tools.is_empty())
        || (!view.open_tools.is_empty() && work.items.is_empty())
    {
        return None;
    }
    let owner_bound = options
        .owner_stuck
        .as_secs_f64()
        .clamp(300.0, bound.as_secs_f64().max(300.0));
    if bound.is_zero()
        || silent < bound.as_secs_f64()
        || owner_oldest.is_none_or(|oldest| oldest < owner_bound)
    {
        return None;
    }
    Some(base(
        "silent",
        bound,
        format!(
            "turn {} has made no progress for {} min (it's been open {} min) while \
             {owner_waiting} owner request(s) wait, the oldest {} min",
            view.turn,
            (silent / 60.0).round(),
            ((now - busy_since) / 60.0).round(),
            (owner_oldest.unwrap_or(0.0) / 60.0).round()
        ),
        None,
    ))
}

/// The note queued before an interrupt, so the next turn reads why its
/// predecessor ended and doesn't simply try the refused call again.
fn recovery_note(agent: &str, finding: &Finding) -> String {
    match &finding.refused {
        Some((id, tool, summary, decision)) if decision == "denied" => format!(
            "[agentctl daemon] Your previous turn was interrupted by the watcher. \
             Approval {id} denied a {tool} call ({summary}), no result for that call ever \
             arrived, and the turn couldn't advance, so it was ended rather than left to \
             sit. Don't retry that call: it was refused, and nothing about the refusal has \
             changed. Say what you were trying to do, use an allowed route if there is \
             one, and carry on with the work queued behind it. Your session and queue \
             were kept whole."
        ),
        Some((id, tool, summary, decision)) => format!(
            "[agentctl daemon] Your previous turn was interrupted by the watcher. \
             Approval {id} was decided {decision} for a {tool} call ({summary}), but no \
             result ever arrived and the turn couldn't advance, so it was ended rather \
             than left to sit. The call may not have run; check what it left before you \
             decide whether it still needs doing. Your session and queue were kept whole."
        ),
        None => format!(
            "[agentctl daemon] Your previous turn was interrupted by the watcher after it \
             made no progress for {} minutes while owner work waited behind it. Nothing \
             was discarded: your session and queue were kept whole, and any tool that was \
             running may have been ended with the turn, so check what it left before you \
             rely on it. Report where you were, then carry on. ({agent}, turn {})",
            (finding.silent_seconds / 60.0).round(),
            finding.turn
        ),
    }
}

/// Append one audit row. A step that can't be recorded isn't taken, since
/// an unattended recovery nobody can reconstruct is worse than a late one.
fn audit(state: &WatchState, row: &Value) -> Result<()> {
    let Some(path) = &state.state_path else {
        return Ok(());
    };
    let path = path.with_file_name("self-heal.jsonl");
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|error| fail(format!("open {}: {error}", path.display())))?;
    writeln!(file, "{row}").map_err(|error| fail(format!("write {}: {error}", path.display())))
}

/// One pass of the sweep over the lanes this pass observed and the
/// designated coordinator, which ordinary episodes skip and this sweep
/// doesn't.
///
/// A pass that couldn't judge an agent changes nothing about its episode.
/// Unchecked agents never reach `observations` at all, and an unreadable
/// log or an unsampled harness proves no more than absence does, so the
/// rechecks, the step reached and the six-hour cooldown all survive until
/// a pass proves the turn moved or ended.
pub(super) fn sweep(
    probe: &mut dyn Probe,
    notifier: &mut dyn Notifier,
    state: &mut WatchState,
    observations: &[Observation],
    owner_waits: &[Value],
    now: f64,
    options: &WatchAgentsOptions,
) -> Vec<Value> {
    // --owner-stuck-minutes 0 silences the ordinary notice, not owner work
    // itself, so the sweep reads the queues itself in that case.
    let own_waits;
    let owner_waits = if options.owner_stuck.is_zero() {
        let mut by_agent: BTreeMap<String, Vec<f64>> = BTreeMap::new();
        for prompt in probe.waiting_owner_prompts() {
            by_agent
                .entry(prompt.agent)
                .or_default()
                .push(prompt.queued_at);
        }
        own_waits = by_agent
            .into_iter()
            .map(|(agent, queued)| {
                json!({"agent": agent, "waiting": queued.len(),
                       "oldest_seconds": queued.iter().map(|at| (now - at).max(0.0))
                           .fold(0.0, f64::max)})
            })
            .collect::<Vec<_>>();
        &own_waits
    } else {
        owner_waits
    };
    let mut subjects: Vec<(Observation, bool)> = observations
        .iter()
        .map(|row| (row.clone(), false))
        .collect();
    if let Some(coordinator) = probe.coordinator_observation() {
        if !subjects.iter().any(|(row, _)| row.name == coordinator.name) {
            subjects.push((coordinator, true));
        } else if let Some(subject) = subjects
            .iter_mut()
            .find(|(row, _)| row.name == coordinator.name)
        {
            subject.1 = true;
        }
    }
    let routes = direct_routes(state);
    let mut rows = Vec::new();
    // Relaunches and replacements a stopped wrapper still owes come first,
    // and they don't need a finding: the agent they stopped won't read as
    // working until somebody finishes them.
    if !options.check_only {
        let owed: Vec<String> = state
            .self_heal
            .iter()
            .filter(|(_, entry)| {
                entry.stage.ends_with("-owed")
                    && now - entry.stage_at >= 60.0 * f64::from(entry.failures.min(15) + 1)
            })
            .map(|(name, _)| name.clone())
            .collect();
        for agent in owed {
            rows.push(retry_owed(notifier, state, &routes, &agent, now, options));
        }
    }
    for (observation, coordinator) in &subjects {
        if state
            .self_heal
            .get(&observation.name)
            .is_some_and(|entry| entry.stage.ends_with("-owed"))
        {
            continue;
        }
        if !options.check_only {
            if let Some(entry) = state.self_heal.get_mut(&observation.name) {
                entry.last_seen_at = now;
            }
        }
        let owner = owner_waits
            .iter()
            .find(|row| row["agent"] == observation.name.as_str());
        match finding(observation, *coordinator, owner, now, options) {
            Some(found) => rows.push(advance(
                probe,
                notifier,
                state,
                &routes,
                &observation.name,
                &found,
                now,
                options,
            )),
            None if !options.check_only && proved_clear(observation, state) => {
                state.self_heal.remove(&observation.name);
            }
            None => {}
        }
    }
    if !options.check_only {
        // Only a long absence prunes an episode, so a removed agent's
        // entry doesn't stand forever and a flapping one keeps its cooldown.
        state.self_heal.retain(|_, entry| {
            entry.stage.ends_with("-owed") || now - entry.last_seen_at < 86_400.0
        });
    }
    rows
}

/// Whether a readable log proves the judged turn moved or ended. Anything
/// else — no log, an unreadable one, the same turn no longer qualifying —
/// is a pass that couldn't judge, and the episode stands.
fn proved_clear(observation: &Observation, state: &WatchState) -> bool {
    let Some(entry) = state.self_heal.get(&observation.name) else {
        return false;
    };
    let Some(view) = observation.headless.as_ref() else {
        return false;
    };
    view.unreadable.is_none()
        && (view.busy_since.is_none()
            || view.turn != entry.turn
            || view.last_progress_seq != entry.progress_seq)
}

/// Tell somebody past the stuck agent that a person is needed.
fn tell_person(
    routes: &DirectRoutes,
    notifier: &mut dyn Notifier,
    agent: &str,
    text: &str,
    tag: &str,
    now: f64,
    options: &WatchAgentsOptions,
) {
    let _ = tell_about_expiring(
        routes,
        notifier,
        agent,
        &BTreeSet::from([agent.to_owned()]),
        text,
        &format!("agent-watch-self-heal-{agent}-{tag}-{}", now as u64),
        options,
        Some(Duration::from_secs(3600)),
        Some(&format!("self-heal:{agent}")),
    );
}

/// Finish a relaunch or replacement a stopped wrapper still owes. These
/// retry on their own schedule and never cool down into silence, since the
/// agent is down until one of them lands.
fn retry_owed(
    notifier: &mut dyn Notifier,
    state: &mut WatchState,
    routes: &DirectRoutes,
    agent: &str,
    now: f64,
    options: &WatchAgentsOptions,
) -> Value {
    let entry = state.self_heal.get(agent).cloned().unwrap_or_default();
    let proof = entry.owed_proof.clone().unwrap_or_else(|| json!({}));
    let outcome = if entry.stage == "restart-owed" {
        notifier.self_heal_relaunch(agent, &proof)
    } else {
        match options.self_heal.replace_profile.as_deref() {
            Some(profile) => notifier.self_heal_replace_coordinator(agent, profile, &proof),
            None => Err(fail("no replacement profile is configured any more")),
        }
    };
    let _ = audit(
        state,
        &json!({"at": now, "agent": agent, "step": entry.stage,
        "outcome": match &outcome {
            Ok(detail) => json!({"detail": detail}),
            Err(error) => json!({"error": error.to_string()}),
        }}),
    );
    match outcome {
        Ok(detail) => {
            if entry.stage == "replace-owed" {
                state.health_turnovers.insert(agent.to_owned(), now);
                state.health_turnover_owed.remove(agent);
            }
            state.self_heal.remove(agent);
            json!({"agent": agent, "action": entry.stage, "stage": "done",
                   "outcome": detail})
        }
        Err(error) if error.to_string().starts_with("self-heal-orphan:") => {
            tell_person(routes, notifier, agent,
                &format!("[agentctl daemon] {agent} needs a person: {error}. The watcher won't replace it over a live harness."),
                "orphan", now, options);
            // Only a person can clear an orphan, so the debt ends here
            // rather than retrying forever.
            let entry = state.self_heal.get_mut(agent).expect("still owed");
            entry.stage = "exhausted".to_owned();
            entry.stage_at = now;
            json!({"agent": agent, "action": "give-up", "stage": "exhausted",
                   "outcome": {"error": error.to_string()}})
        }
        Err(error) if error.to_string().starts_with("self-heal-moved:") => {
            state.self_heal.remove(agent);
            json!({"agent": agent, "action": entry.stage, "stage": "moved",
                   "outcome": {"error": error.to_string()}})
        }
        Err(error) => {
            let entry = state.self_heal.get_mut(agent).expect("still owed");
            entry.stage_at = now;
            entry.failures += 1;
            entry.owed_failures += 1;
            if entry.owed_failures == 3 {
                let _ = tell_about_expiring(
                    routes,
                    notifier,
                    agent,
                    &BTreeSet::from([agent.to_owned()]),
                    &format!(
                        "[agentctl daemon] {agent}'s recovery keeps failing and still \
                         stands owed: {error}. The watcher keeps retrying with backoff."
                    ),
                    &format!("agent-watch-self-heal-{agent}-owed-{}", now as u64),
                    options,
                    Some(Duration::from_secs(3600)),
                    Some(&format!("self-heal:{agent}")),
                );
            }
            json!({"agent": agent, "action": entry.stage, "stage": entry.stage,
                   "outcome": {"error": error.to_string()}})
        }
    }
}

/// Move one episode along, at most one step per pass.
#[allow(clippy::too_many_arguments)]
fn advance(
    probe: &mut dyn Probe,
    notifier: &mut dyn Notifier,
    state: &mut WatchState,
    routes: &DirectRoutes,
    agent: &str,
    found: &Finding,
    now: f64,
    options: &WatchAgentsOptions,
) -> Value {
    if options.check_only {
        // A diagnostic pass reports and mutates nothing, cooldowns and
        // replacement proof included.
        let entry = state.self_heal.get(agent).cloned().unwrap_or_default();
        return row(agent, found, &entry, "due", Value::Null);
    }
    let entry = state.self_heal.entry(agent.to_owned()).or_default();
    if entry.fingerprint != found.fingerprint
        || entry.counters != found.counters
        || entry.progress != found.progress
    {
        // Progress, or another turn entirely. Counters that moved are the
        // long gate this sweep must never touch, so the episode starts
        // over however far the last one had gone.
        *entry = SelfHealEntry {
            fingerprint: found.fingerprint.clone(),
            kind: found.kind.to_owned(),
            counters: found.counters.clone(),
            progress: found.progress.clone(),
            checks: 1,
            first_seen_at: now,
            last_check_at: now,
            stage: "watching".to_owned(),
            stage_at: now,
            turn: found.turn,
            progress_seq: found.progress_seq,
            coordinator: found.coordinator,
            last_seen_at: now,
            ..SelfHealEntry::default()
        };
        return row(agent, found, entry, "watching", Value::Null);
    }
    if now - entry.last_check_at >= RECHECK_SECONDS {
        entry.checks += 1;
        entry.last_check_at = now;
    }
    if entry.stage == "exhausted" && now - entry.stage_at < COOLDOWN_SECONDS {
        return row(agent, found, entry, "cooling-down", Value::Null);
    }
    if entry.stage == "exhausted" {
        entry.stage = "watching".to_owned();
        entry.stage_at = now;
        entry.failures = 0;
        entry.note_failures = 0;
        entry.owed_failures = 0;
        entry.steps.clear();
    }
    // Stillness needs a recheck before it means anything.
    if entry.checks < 2 {
        return row(agent, found, entry, "watching", Value::Null);
    }
    let due = entry.stage == "watching" || now - entry.stage_at >= found.grace();
    if !due {
        return row(agent, found, entry, "waiting", Value::Null);
    }
    let step = match entry.stage.as_str() {
        "watching" => "notice",
        "noticed" => "interrupt",
        "interrupted" => "restart-wrapper",
        "restarted" if found.coordinator => "replace-coordinator",
        _ => "give-up",
    };
    let proof = found.proof(entry);
    let outcome = take_step(
        probe, notifier, state, routes, agent, found, step, now, options,
    );
    // A turn that moved ends the episode where it stands; nothing else
    // about it may be tried.
    if outcome
        .as_ref()
        .is_err_and(|error| error.to_string().starts_with("self-heal-moved:"))
    {
        state.self_heal.remove(agent);
        return json!({"agent": agent, "action": step, "stage": "moved",
                      "detail": found.detail});
    }
    let mut orphan_notice = None;
    let entry = state.self_heal.get_mut(agent).expect("the entry stands");
    let result = match outcome {
        Ok((stage, detail)) => {
            entry.stage = stage.to_owned();
            entry.stage_at = now;
            entry.steps.push(json!({"step": step, "at": now,
                                    "outcome": "ok", "detail": detail}));
            if step == "replace-coordinator" {
                state.health_turnovers.insert(agent.to_owned(), now);
                state.health_turnover_owed.remove(agent);
            }
            row(agent, found, entry, step, detail)
        }
        Err(error) => {
            let message = error.to_string();
            let class = if message.starts_with("self-heal-unknown:") {
                "unknown"
            } else if message.starts_with("self-heal-owed:") {
                "owed"
            } else {
                "refused"
            };
            if message.starts_with("self-heal-note:") {
                entry.note_failures += 1;
            } else {
                entry.failures += 1;
            }
            entry.stage_at = now;
            entry.steps.push(json!({
                "step": step, "at": now, "outcome": class, "error": message,
            }));
            // What failed decides what stands. A note that couldn't queue
            // means the interrupt never ran, so it stays due; a stopped
            // wrapper owes a relaunch; a replacement that stopped its
            // coordinator owes the replacement. Only a refusal or an
            // unknown outcome moves the ladder on.
            if message.starts_with("self-heal-orphan:") {
                entry.stage = "exhausted".to_owned();
                orphan_notice = Some(message.clone());
            } else if class == "owed"
                || (class == "unknown" && matches!(step, "restart-wrapper" | "replace-coordinator"))
            {
                entry.stage = if step == "replace-coordinator" {
                    "replace-owed".to_owned()
                } else {
                    "restart-owed".to_owned()
                };
                entry.owed_proof = Some(proof);
                entry.owed_failures = 0;
            } else if message.starts_with("self-heal-note:") {
                if entry.note_failures >= MAX_FAILURES {
                    // The note will never queue; the restart is still due
                    // rather than an exhausted episode.
                    entry.stage = "interrupted".to_owned();
                }
            } else if entry.failures >= MAX_FAILURES || step == "give-up" {
                entry.stage = "exhausted".to_owned();
            } else if step == "interrupt" {
                entry.stage = "interrupted".to_owned();
            } else if step == "restart-wrapper" {
                entry.stage = "restarted".to_owned();
            } else if step == "replace-coordinator" {
                entry.stage = "exhausted".to_owned();
            }
            row(agent, found, entry, step, json!({"error": message}))
        }
    };
    if let Some(message) = orphan_notice {
        tell_person(
            routes,
            notifier,
            agent,
            &format!(
                "[agentctl daemon] {agent} needs a person: {message}. The watcher won't \
                 replace it over a live harness."
            ),
            "orphan",
            now,
            options,
        );
    }
    // The step is durable before the pass goes on, so a crash after it
    // can't replay an interrupt or a restart on the same turn.
    if let Some(path) = state.state_path.clone() {
        if let Err(error) = save_state(state, &path) {
            log(format_args!("self-heal state couldn't be saved: {error}"));
        }
    }
    result
}

fn row(agent: &str, found: &Finding, entry: &SelfHealEntry, action: &str, detail: Value) -> Value {
    json!({
        "agent": agent,
        "coordinator": found.coordinator,
        "kind": found.kind,
        "turn": found.turn,
        "silent_seconds": found.silent_seconds.round(),
        "owner_waiting": found.owner_waiting,
        "checks": entry.checks,
        "stage": entry.stage,
        "action": action,
        "detail": found.detail,
        "outcome": detail,
    })
}

/// Whether the ladder has proved enough to replace a coordinator. Every
/// item is named, and a missing one is the refusal, never a judgement call
/// made quietly at three in the morning.
fn replacement_proof(
    found: &Finding,
    entry: &SelfHealEntry,
    state: &WatchState,
    agent: &str,
    now: f64,
    options: &WatchAgentsOptions,
) -> std::result::Result<Value, String> {
    let taken = |step: &str| {
        entry.steps.iter().any(|row| {
            row["step"] == step && matches!(row["outcome"].as_str(), Some("ok" | "refused") | None)
        })
    };
    let mut missing = Vec::new();
    if !found.coordinator {
        missing.push("the agent isn't the designated coordinator");
    }
    if options.self_heal.replace_profile.is_none() {
        missing.push("no replacement profile is configured (--self-heal-replace-profile PROFILE)");
    }
    if entry.checks < 4 {
        missing.push("fewer than four rechecks found the same turn still");
    }
    for (step, what) in [
        ("notice", "nobody was told first"),
        ("interrupt", "the exact turn wasn't interrupted first"),
        ("restart-wrapper", "the wrapper wasn't restarted first"),
    ] {
        if !taken(step) {
            missing.push(what);
        }
    }
    if state
        .health_turnovers
        .get(agent)
        .is_some_and(|at| now - at < COOLDOWN_SECONDS)
    {
        missing.push("this coordinator was already turned over inside six hours");
    }
    // A failed step may be exactly why replacement is warranted. The
    // proof carries each step's outcome — ok, refused, unknown or owed —
    // rather than counting names, and the production check re-proves the
    // same stuck turn before it stops anything.
    if found.kind != "denied" && found.owner_waiting == 0 {
        missing.push("no owner work waits behind it");
    }
    if missing.is_empty() {
        Ok(found.proof(entry))
    } else {
        Err(format!(
            "replacement refused, because {}",
            missing.join(", and ")
        ))
    }
}

#[allow(clippy::too_many_arguments)]
fn take_step(
    probe: &mut dyn Probe,
    notifier: &mut dyn Notifier,
    state: &mut WatchState,
    routes: &DirectRoutes,
    agent: &str,
    found: &Finding,
    step: &str,
    now: f64,
    options: &WatchAgentsOptions,
) -> Result<(&'static str, Value)> {
    let entry = state.self_heal.get(agent).cloned().unwrap_or_default();
    let route = probe.restart_route(agent);
    let route_text = route.as_deref().map_or_else(
        || "No systemd unit names this wrapper, so there's no unit to restart by hand.".to_owned(),
        |route| format!("Its exact restart route is `{route}`."),
    );
    audit(
        state,
        &json!({"at": now, "agent": agent, "step": step, "intent": true,
                "restart_route": route, "proof": found.proof(&entry)}),
    )?;
    let tell = |notifier: &mut dyn Notifier, text: &str| {
        tell_about_expiring(
            routes,
            notifier,
            agent,
            &BTreeSet::from([agent.to_owned()]),
            text,
            &format!("agent-watch-self-heal-{agent}-{step}-{}", now as u64),
            options,
            Some(Duration::from_secs(3600)),
            Some(&format!("self-heal:{agent}")),
        )
    };
    let outcome = match step {
        "notice" => {
            let text = format!(
                "[agentctl daemon] {agent} is stuck and the watcher will recover it if it \
                 doesn't move: {}. Nothing has been interrupted yet. The ladder is an \
                 interrupt of that exact turn, then a wrapper restart that keeps the \
                 session and the queue{}. {route_text}",
                found.detail,
                if found.coordinator {
                    ", then a replacement coordinator only with proof"
                } else {
                    ""
                }
            );
            Ok((
                "noticed",
                // A notice nobody can receive mustn't gate recovery: the
                // lone coordinator with no fallback and no alarm bridge is
                // exactly the case this sweep exists for, and the audit
                // log carries the evidence either way.
                tell(notifier, &text)
                    .unwrap_or_else(|error| json!({"notice_error": error.to_string()})),
            ))
        }
        "interrupt" => {
            // The note queues first. An interrupt whose explanation
            // couldn't be queued would leave the next turn to guess, and
            // guessing is how a refused call gets tried again.
            match notifier.notify_with_kind(
                SendKind::WatcherNotice,
                agent,
                &recovery_note(agent, found),
                &format!("agent-watch-self-heal-note-{agent}-{}", found.turn),
            ) {
                Ok(_) => notifier
                    .self_heal_interrupt(agent, &found.proof(&entry))
                    .map(|detail| ("interrupted", detail)),
                Err(error) => Err(fail(format!(
                    "self-heal-note: the recovery note couldn't be queued, so nothing \
                     was interrupted: {error}"
                ))),
            }
        }
        "restart-wrapper" => notifier
            .self_heal_restart_wrapper(agent, &found.proof(&entry), route.as_deref())
            .map(|detail| ("restarted", detail)),
        "replace-coordinator" => {
            match replacement_proof(found, &entry, state, agent, now, options) {
                Ok(proof) => {
                    let profile = options
                        .self_heal
                        .replace_profile
                        .as_deref()
                        .expect("the proof named a profile");
                    notifier
                        .self_heal_replace_coordinator(agent, profile, &proof)
                        .map(|detail| ("replaced", detail))
                }
                Err(refusal) => Err(fail(refusal)),
            }
        }
        _ => {
            let text = format!(
                "[agentctl daemon] {agent} is still stuck and the watcher has run out of \
                 steps it may take alone: {}. It tried {}. {route_text} A person or \
                 another coordinator has to decide what happens next; the watcher won't \
                 try again for six hours.",
                found.detail,
                entry
                    .steps
                    .iter()
                    .filter_map(|row| row["step"].as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            );
            Ok((
                "exhausted",
                tell(notifier, &text)
                    .unwrap_or_else(|error| json!({"notice_error": error.to_string()})),
            ))
        }
    };
    let _ = audit(
        state,
        &json!({"at": now, "agent": agent, "step": step,
        "outcome": match &outcome {
            Ok((stage, detail)) => json!({"stage": stage, "detail": detail}),
            Err(error) => json!({"error": error.to_string()}),
        }}),
    );
    outcome
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::headless::watch::View;
    use crate::work_state::{WorkItem, WorkSample};

    #[derive(Default)]
    struct FakeProbe {
        coordinator: Option<Observation>,
    }

    impl Probe for FakeProbe {
        fn observe(&mut self) -> Result<Vec<Observation>> {
            Ok(Vec::new())
        }
        fn coordinator_observation(&mut self) -> Option<Observation> {
            self.coordinator.clone()
        }
        fn restart_route(&mut self, agent: &str) -> Option<String> {
            Some(format!(
                "systemctl --user restart agentctl-headless-{agent}.service"
            ))
        }
    }

    /// A fake stuck headless agent and everything the sweep did to it. The
    /// queue stands for the real one: no step may take anything out of it.
    #[derive(Default)]
    struct FakeNotifier {
        sent: Vec<(String, String)>,
        actions: Vec<String>,
        proofs: Vec<Value>,
        fail: BTreeSet<String>,
        queue: Vec<String>,
        notice_fails: bool,
        note_fails: bool,
        owed: bool,
        moved: bool,
        replace_orphan: bool,
        replace_unknown: bool,
    }

    impl FakeNotifier {
        fn act(&mut self, step: &str, proof: &Value) -> Result<Value> {
            self.actions.push(step.to_owned());
            self.proofs.push(proof.clone());
            if self.fail.contains(step) {
                return Err(fail(
                    if step == "replace-coordinator" && self.replace_orphan {
                        "self-heal-orphan: a harness is running without its wrapper".to_owned()
                    } else if step == "replace-coordinator" && self.replace_unknown {
                        "self-heal-unknown: its event log can't be read".to_owned()
                    } else if self.moved {
                        "self-heal-moved: the turn ended on its own".to_owned()
                    } else if step == "restart-wrapper" && self.owed {
                        "self-heal-unknown: the stop may still have applied".to_owned()
                    } else {
                        format!("the wrapper refused {step}")
                    },
                ));
            }
            Ok(json!({"step": step}))
        }
    }

    impl Notifier for FakeNotifier {
        fn notify(&mut self, to: &str, text: &str, _id: &str) -> Result<String> {
            if self.note_fails && text.contains("previous turn was interrupted") {
                return Err(fail("the queue couldn't be written"));
            }
            if self.notice_fails && text.contains("the watcher will recover it") {
                return Err(fail("nobody can receive this"));
            }
            self.sent.push((to.to_owned(), text.to_owned()));
            Ok("queued".to_owned())
        }
        fn owner_alarm(&mut self, text: &str, _id: &str) -> Result<String> {
            if self.notice_fails {
                return Err(fail("no alarm bridge is configured"));
            }
            self.sent.push(("owner".to_owned(), text.to_owned()));
            Ok("alarmed".to_owned())
        }
        fn self_heal_interrupt(&mut self, _agent: &str, proof: &Value) -> Result<Value> {
            self.act("interrupt", proof)
        }
        fn self_heal_restart_wrapper(
            &mut self,
            _agent: &str,
            proof: &Value,
            _route: Option<&str>,
        ) -> Result<Value> {
            self.act("restart-wrapper", proof)
        }
        fn self_heal_relaunch(&mut self, _agent: &str, _proof: &Value) -> Result<Value> {
            self.act("restart-owed", &json!({}))
        }
        fn self_heal_replace_coordinator(
            &mut self,
            _agent: &str,
            _profile: &str,
            proof: &Value,
        ) -> Result<Value> {
            self.act("replace-coordinator", proof)
        }
    }

    fn options() -> WatchAgentsOptions {
        WatchAgentsOptions {
            self_heal: SelfHeal {
                replace_profile: Some("coordinator".to_owned()),
                ..SelfHeal::defaults()
            },

            ..super::super::tests::options()
        }
    }

    /// A headless lane in a turn that last progressed at `progress_at`.
    fn lane(name: &str, progress_at: f64) -> Observation {
        Observation {
            name: name.to_owned(),
            status: "working".to_owned(),
            screen: None,
            has_delivered: true,
            has_pending: true,
            detail: String::new(),
            recipient: None,
            backlog: crate::turn_state::Backlog::default(),
            work: Some(WorkSample::default()),
            progress: None,
            harness: Some("muse".to_owned()),
            transcript: None,
            headless: Some(View {
                last_seq: 42,
                last_event_at: Some(progress_at),
                turn: 7,
                busy_since: Some(progress_at - 120.0),
                last_progress_at: Some(progress_at),
                last_progress_seq: 42,
                ..View::default()
            }),
            standing: false,
            pinned: false,
            record_token: None,
            finish_only: false,
            proved_gone: false,
        }
    }

    fn denied(name: &str, at: f64) -> Observation {
        let mut row = lane(name, at);
        let view = row.headless.as_mut().unwrap();
        view.open_tools = vec![("t1".into(), "shell".into(), "git push".into(), at - 3.0)];
        view.unresolved_decisions = vec![(
            "a42".into(),
            "t1".into(),
            "shell".into(),
            "git push".into(),
            at,
            "denied".into(),
        )];
        row
    }

    fn owner(name: &str, waiting: u64, oldest: f64) -> Vec<Value> {
        vec![json!({"agent": name, "waiting": waiting, "oldest_seconds": oldest})]
    }

    fn tool(cpu: u64) -> WorkSample {
        WorkSample {
            items: vec![WorkItem {
                key: "tool:9:1".into(),
                step: None,
                root: Some(9),
                command: "cargo test".into(),
                processes: 4,
                cpu_ticks: cpu,
                io_bytes: cpu * 10,
                started_at: None,
                waits_on: None,
            }],
            ..WorkSample::default()
        }
    }

    struct Run {
        probe: FakeProbe,
        notifier: FakeNotifier,
        state: WatchState,
        options: WatchAgentsOptions,
    }

    impl Run {
        fn new() -> Self {
            Self {
                probe: FakeProbe::default(),
                notifier: FakeNotifier {
                    queue: vec!["owner-1".into(), "owner-2".into()],
                    ..FakeNotifier::default()
                },
                state: WatchState::default(),
                options: options(),
            }
        }
        fn pass(&mut self, rows: &[Observation], waits: &[Value], now: f64) -> Vec<Value> {
            sweep(
                &mut self.probe,
                &mut self.notifier,
                &mut self.state,
                rows,
                waits,
                now,
                &self.options,
            )
        }
    }

    #[test]
    fn a_denied_call_with_no_result_is_recovered_in_minutes() {
        // The incident, at its own scale: no owner work has to pile up
        // first, because that turn can't advance.
        let mut run = Run::new();
        let row = denied("lane", 1_000.0);
        let rows = run.pass(std::slice::from_ref(&row), &[], 1_301.0);
        assert_eq!(rows[0]["action"], "watching", "{rows:?}");
        let rows = run.pass(std::slice::from_ref(&row), &[], 1_361.0);
        assert_eq!(rows[0]["action"], "notice", "{rows:?}");
        assert!(run.notifier.actions.is_empty());
        let notice = &run.notifier.sent[0].1;
        assert!(notice.contains("a42"), "{notice}");
        assert!(
            notice.contains("systemctl --user restart agentctl-headless-lane.service"),
            "the alarm names the exact route: {notice}"
        );
        // The cooldown holds: a pass a minute later takes no step.
        let rows = run.pass(std::slice::from_ref(&row), &[], 1_421.0);
        assert_eq!(rows[0]["action"], "waiting", "{rows:?}");
        let rows = run.pass(std::slice::from_ref(&row), &[], 1_481.0);
        assert_eq!(rows[0]["action"], "interrupt", "{rows:?}");
        assert_eq!(run.notifier.actions, ["interrupt"]);
        // The no-retry note queued before the interrupt, to the lane itself.
        let note = run
            .notifier
            .sent
            .iter()
            .find(|(to, _)| to == "lane")
            .map(|(_, text)| text.clone())
            .expect("a note for the next turn");
        assert!(note.contains("Don't retry that call"), "{note}");
        assert!(note.contains("git push"), "{note}");
        assert_eq!(run.notifier.proofs[0]["turn"], 7);
        assert_eq!(run.notifier.proofs[0]["progress_seq"], 42);
        assert_eq!(
            run.notifier.queue,
            ["owner-1", "owner-2"],
            "the queue stands"
        );
    }

    #[test]
    fn progress_in_any_form_keeps_the_sweep_away() {
        let waits = owner("lane", 3, 20_000.0);
        // A gate whose counters move, however silent its log is.
        let mut run = Run::new();
        for (index, now) in [20_000.0, 20_600.0, 21_200.0, 30_000.0]
            .into_iter()
            .enumerate()
        {
            let mut row = lane("lane", 1_000.0);
            row.work = Some(tool(100 + index as u64 * 500));
            let rows = run.pass(std::slice::from_ref(&row), &waits, now);
            assert_eq!(rows[0]["action"], "watching", "{rows:?}");
        }
        assert!(run.notifier.actions.is_empty() && run.notifier.sent.is_empty());
        // A declared progress metric that moved.
        let mut run = Run::new();
        for (value, now) in [
            ("step 3", 20_000.0),
            ("step 4", 21_000.0),
            ("step 5", 22_000.0),
        ] {
            let mut row = lane("lane", 1_000.0);
            row.progress = Some(crate::progress_metric::Reading {
                value: Some(value.to_owned()),
                ..Default::default()
            });
            run.pass(std::slice::from_ref(&row), &waits, now);
        }
        assert!(run.notifier.actions.is_empty() && run.notifier.sent.is_empty());
        // A log that moved, and a turn that ended.
        let mut run = Run::new();
        run.pass(&[lane("lane", 1_000.0)], &waits, 20_000.0);
        assert!(run
            .pass(&[lane("lane", 20_500.0)], &waits, 20_600.0)
            .is_empty());
        let mut ended = lane("lane", 1_000.0);
        ended.headless.as_mut().unwrap().busy_since = None;
        assert!(run.pass(&[ended], &waits, 30_000.0).is_empty());
        assert!(run.notifier.actions.is_empty());
    }

    #[test]
    fn what_the_watcher_cant_know_never_qualifies() {
        let waits = owner("lane", 3, 20_000.0);
        let cases: Vec<(&str, Observation)> = {
            let mut unreadable = lane("lane", 1_000.0);
            unreadable.headless.as_mut().unwrap().unreadable = Some("permission denied".into());
            let mut unsampled = lane("lane", 1_000.0);
            unsampled.work = None;
            let mut scoped = lane("lane", 1_000.0);
            scoped.work.as_mut().unwrap().scoped_live = vec![77];
            let mut unverified = lane("lane", 1_000.0);
            unverified.work.as_mut().unwrap().scope_unverified = true;
            let mut asking = lane("lane", 1_000.0);
            asking.headless.as_mut().unwrap().pending_approval =
                Some(("a9".into(), "shell".into(), "git push".into(), 1_000.0));
            let mut restarting = lane("lane", 1_000.0);
            restarting.headless.as_mut().unwrap().restarting = true;
            let mut sibling = denied("lane", 1_000.0);
            sibling.headless.as_mut().unwrap().open_tools.push((
                "t2".into(),
                "shell".into(),
                "cargo test".into(),
                999.0,
            ));
            vec![
                ("unreadable log", unreadable),
                ("unsampled harness", unsampled),
                ("work in another scope", scoped),
                ("scope unverified", unverified),
                ("approval waiting for a person", asking),
                ("wrapper restarting", restarting),
                // A sibling call still open: the denied fast path waits, and
                // this pass is far inside the silent bound.
                ("sibling still open", sibling),
            ]
        };
        for (name, row) in cases {
            let mut run = Run::new();
            let now = if name == "sibling still open" {
                1_400.0
            } else {
                30_000.0
            };
            assert!(run.pass(&[row], &waits, now).is_empty(), "{name}");
            assert!(run.notifier.actions.is_empty(), "{name}");
        }
        // Silence alone isn't enough for a worker nobody waits on.
        let mut run = Run::new();
        assert!(run.pass(&[lane("lane", 1_000.0)], &[], 30_000.0).is_empty());
        assert!(run
            .pass(&[lane("lane", 1_000.0)], &owner("lane", 1, 60.0), 30_000.0)
            .is_empty());
    }

    #[test]
    fn workers_keep_their_long_turns_and_coordinators_dont() {
        let mut run = Run::new();
        // Two silent hours with owner work waiting: a worker is left alone.
        assert!(run
            .pass(
                &[lane("lane", 1_000.0)],
                &owner("lane", 2, 7_000.0),
                8_200.0
            )
            .is_empty());
        // The coordinator isn't, and its notice never waits in its own queue.
        run.probe.coordinator = Some(lane("coordinator", 1_000.0));
        let waits = owner("coordinator", 9, 7_000.0);
        run.pass(&[], &waits, 8_200.0);
        let rows = run.pass(&[], &waits, 8_300.0);
        assert_eq!(rows[0]["action"], "notice", "{rows:?}");
        assert_eq!(rows[0]["coordinator"], true);
        assert!(
            run.notifier.sent.iter().all(|(to, _)| to != "coordinator"),
            "{:?}",
            run.notifier.sent
        );
        // Five silent hours is the worker's bound.
        let mut run = Run::new();
        run.pass(
            &[lane("lane", 1_000.0)],
            &owner("lane", 1, 18_000.0),
            19_100.0,
        );
        let rows = run.pass(
            &[lane("lane", 1_000.0)],
            &owner("lane", 1, 18_100.0),
            19_200.0,
        );
        assert_eq!(rows[0]["action"], "notice", "{rows:?}");
    }

    #[test]
    fn the_ladder_escalates_once_a_step_and_then_cools_down() {
        let mut run = Run::new();
        run.notifier.fail = ["interrupt".to_owned(), "restart-wrapper".to_owned()]
            .into_iter()
            .collect();
        let row = denied("lane", 1_000.0);
        let mut actions = Vec::new();
        for now in [
            1_301.0, 1_361.0, 1_481.0, 1_601.0, 1_721.0, 1_841.0, 3_000.0,
        ] {
            let rows = run.pass(std::slice::from_ref(&row), &[], now);
            actions.push(rows[0]["action"].as_str().unwrap().to_owned());
        }
        assert_eq!(
            actions,
            [
                "watching",
                "notice",
                "interrupt",
                "restart-wrapper",
                "give-up",
                "cooling-down",
                "cooling-down"
            ]
        );
        assert_eq!(run.notifier.actions, ["interrupt", "restart-wrapper"]);
        let alarm = run.notifier.sent.last().unwrap().1.clone();
        assert!(alarm.contains("run out of steps"), "{alarm}");
        assert!(
            alarm.contains("systemctl --user restart agentctl-headless-lane.service"),
            "{alarm}"
        );
        assert_eq!(run.notifier.queue, ["owner-1", "owner-2"]);
        // Six hours later it may look again, from the start.
        let rows = run.pass(
            std::slice::from_ref(&row),
            &[],
            1_721.0 + COOLDOWN_SECONDS + 1.0,
        );
        assert_eq!(rows[0]["action"], "notice", "{rows:?}");
    }

    #[test]
    fn opt_out_and_check_only_act_on_nobody() {
        let mut run = Run::new();
        run.options.self_heal.opt_out = vec!["lane".to_owned()];
        assert!(run
            .pass(&[denied("lane", 1_000.0)], &[], 30_000.0)
            .is_empty());
        let mut run = Run::new();
        run.options.self_heal = SelfHeal::off();
        assert!(run
            .pass(&[denied("lane", 1_000.0)], &[], 30_000.0)
            .is_empty());
        let mut run = Run::new();
        run.options.check_only = true;
        run.pass(&[denied("lane", 1_000.0)], &[], 1_301.0);
        let rows = run.pass(&[denied("lane", 1_000.0)], &[], 1_361.0);
        assert_eq!(rows[0]["action"], "due", "{rows:?}");
        assert!(run.notifier.actions.is_empty() && run.notifier.sent.is_empty());
    }

    #[test]
    fn a_replacement_needs_every_item_of_its_proof() {
        // A worker never reaches it, however stuck it is.
        let mut run = Run::new();
        let row = denied("lane", 1_000.0);
        for now in [1_301.0, 1_361.0, 1_481.0, 1_601.0, 1_721.0] {
            run.pass(std::slice::from_ref(&row), &[], now);
        }
        assert!(!run
            .notifier
            .actions
            .contains(&"replace-coordinator".to_owned()));
        // A coordinator with no turnover profile configured is refused by
        // name, and the ladder alarms instead of improvising one.
        let mut run = Run::new();
        run.options.self_heal.replace_profile = None;
        run.probe.coordinator = Some(denied("coordinator", 1_000.0));
        let mut last = Vec::new();
        for now in [1_301.0, 1_361.0, 1_481.0, 1_601.0, 1_721.0] {
            last = run.pass(&[], &[], now);
        }
        assert_eq!(last[0]["action"], "replace-coordinator", "{last:?}");
        assert!(
            last[0]["outcome"]["error"]
                .as_str()
                .unwrap()
                .contains("no replacement profile"),
            "{last:?}"
        );
        assert!(!run
            .notifier
            .actions
            .contains(&"replace-coordinator".to_owned()));
        // With a profile, four rechecks and both earlier steps, it goes
        // ahead once, and the proof names what was tried.
        let mut run = Run::new();
        run.probe.coordinator = Some(denied("coordinator", 1_000.0));
        for now in [1_301.0, 1_361.0, 1_481.0, 1_601.0, 1_721.0, 1_841.0] {
            run.pass(&[], &[], now);
        }
        assert_eq!(
            run.notifier.actions,
            ["interrupt", "restart-wrapper", "replace-coordinator"]
        );
        let proof = run.notifier.proofs.last().unwrap();
        assert!(proof["checks"].as_u64().unwrap() >= 4, "{proof}");
        assert_eq!(proof["steps"].as_array().unwrap().len(), 3, "{proof}");
        // The proof check itself refuses a short ladder.
        let found = finding(
            &denied("coordinator", 1_000.0),
            true,
            None,
            2_000.0,
            &options(),
        )
        .unwrap();
        let refusal = replacement_proof(
            &found,
            &SelfHealEntry::default(),
            &WatchState::default(),
            "coordinator",
            2_000.0,
            &options(),
        )
        .expect_err("nothing was tried");
        assert!(refusal.contains("four rechecks"), "{refusal}");
        assert!(refusal.contains("wasn't interrupted"), "{refusal}");
        assert!(refusal.contains("wasn't restarted"), "{refusal}");
    }

    #[test]
    fn a_notice_nobody_can_receive_never_gates_recovery() {
        // The lone coordinator: no fallback, no alarm bridge. That used to
        // exhaust the episode without one recovery step.
        let mut run = Run::new();
        run.notifier.notice_fails = true;
        run.probe.coordinator = Some(denied("coordinator", 1_000.0));
        for now in [1_301.0, 1_361.0, 1_481.0] {
            run.pass(&[], &[], now);
        }
        assert_eq!(run.notifier.actions, ["interrupt"]);
    }

    #[test]
    fn unknown_passes_keep_the_episode_and_its_cooldown() {
        let mut run = Run::new();
        run.notifier.fail = ["interrupt".to_owned(), "restart-wrapper".to_owned()]
            .into_iter()
            .collect();
        let row = denied("lane", 1_000.0);
        for now in [1_301.0, 1_361.0, 1_481.0, 1_601.0, 1_721.0] {
            run.pass(std::slice::from_ref(&row), &[], now);
        }
        assert_eq!(run.state.self_heal["lane"].stage, "exhausted");
        // Absent, then unreadable: neither proves anything.
        run.pass(&[], &[], 2_000.0);
        let mut blind = denied("lane", 1_000.0);
        blind.headless.as_mut().unwrap().unreadable = Some("permission denied".into());
        run.pass(&[blind], &[], 2_100.0);
        let rows = run.pass(std::slice::from_ref(&row), &[], 2_200.0);
        assert_eq!(rows[0]["action"], "cooling-down", "{rows:?}");
        assert_eq!(run.notifier.actions, ["interrupt", "restart-wrapper"]);
        // Proved progress clears it.
        let mut moved = lane("lane", 2_150.0);
        moved.headless.as_mut().unwrap().last_progress_seq = 43;
        run.pass(&[moved], &[], 2_300.0);
        assert!(!run.state.self_heal.contains_key("lane"));
    }

    #[test]
    fn check_only_mutates_nothing_and_a_failed_note_keeps_the_interrupt_due() {
        let mut run = Run::new();
        run.options.check_only = true;
        for now in [1_301.0, 1_361.0, 5_000.0] {
            run.pass(&[denied("lane", 1_000.0)], &[], now);
        }
        assert!(run.state.self_heal.is_empty());
        let mut run = Run::new();
        run.notifier.note_fails = true;
        let row = denied("lane", 1_000.0);
        for now in [1_301.0, 1_361.0, 1_481.0] {
            run.pass(std::slice::from_ref(&row), &[], now);
        }
        assert!(run.notifier.actions.is_empty(), "nothing was interrupted");
        assert_eq!(run.state.self_heal["lane"].stage, "noticed");
        run.notifier.note_fails = false;
        run.pass(std::slice::from_ref(&row), &[], 1_601.0);
        assert_eq!(run.notifier.actions, ["interrupt"]);
    }

    #[test]
    fn a_stopped_wrapper_owes_its_relaunch() {
        let mut run = Run::new();
        run.notifier.fail = ["restart-wrapper".to_owned()].into_iter().collect();
        run.notifier.owed = true;
        let row = denied("lane", 1_000.0);
        for now in [1_301.0, 1_361.0, 1_481.0, 1_601.0] {
            run.pass(std::slice::from_ref(&row), &[], now);
        }
        assert_eq!(run.state.self_heal["lane"].stage, "restart-owed");
        let rows = run.pass(&[], &[], 1_800.0);
        assert_eq!(rows[0]["action"], "restart-owed", "{rows:?}");
        assert!(!run.state.self_heal.contains_key("lane"));
    }

    #[test]
    fn a_coordinator_waiting_on_a_call_is_left_alone() {
        let mut run = Run::new();
        let mut row = lane("coordinator", 1_000.0);
        row.headless.as_mut().unwrap().open_tools = vec![(
            "t1".into(),
            "subagent".into(),
            "cold review".into(),
            1_000.0,
        )];
        row.work = Some(tool(100));
        run.probe.coordinator = Some(row);
        assert!(run
            .pass(&[], &owner("coordinator", 5, 9_000.0), 10_000.0)
            .is_empty());
        // A worker's open call needs a local process to judge.
        let mut run = Run::new();
        let mut row = lane("lane", 1_000.0);
        row.headless.as_mut().unwrap().open_tools =
            vec![("t1".into(), "mcp".into(), "remote call".into(), 1_000.0)];
        assert!(run
            .pass(&[row], &owner("lane", 1, 19_000.0), 20_000.0)
            .is_empty());
    }

    #[test]
    fn note_failures_dont_spend_the_ladder() {
        let mut run = Run::new();
        run.notifier.note_fails = true;
        run.notifier.fail = ["interrupt".to_owned()].into_iter().collect();
        let row = denied("lane", 1_000.0);
        for now in [1_301.0, 1_361.0, 1_481.0, 1_601.0] {
            run.pass(std::slice::from_ref(&row), &[], now);
        }
        run.notifier.note_fails = false;
        let rows = run.pass(std::slice::from_ref(&row), &[], 1_721.0);
        assert_eq!(rows[0]["action"], "interrupt", "{rows:?}");
        let rows = run.pass(std::slice::from_ref(&row), &[], 1_841.0);
        assert_eq!(rows[0]["action"], "restart-wrapper", "{rows:?}");
    }

    #[test]
    fn an_owed_replacement_that_moved_clears_its_debt() {
        let mut run = Run::new();
        run.state.self_heal.insert(
            "coordinator".to_owned(),
            SelfHealEntry {
                stage: "replace-owed".to_owned(),
                stage_at: 1_000.0,
                owed_proof: Some(json!({"turn": 7})),
                ..SelfHealEntry::default()
            },
        );
        run.notifier.fail = ["replace-coordinator".to_owned()].into_iter().collect();
        run.notifier.moved = true;
        let rows = run.pass(&[], &[], 2_000.0);
        assert_eq!(rows[0]["stage"], "moved", "{rows:?}");
        assert!(run.state.self_heal.is_empty());
        assert!(run.state.health_turnover_owed.is_empty());
    }

    #[test]
    fn an_orphan_reaches_a_person_on_the_first_attempt() {
        let mut run = Run::new();
        run.notifier.fail = [
            "interrupt".to_owned(),
            "restart-wrapper".to_owned(),
            "replace-coordinator".to_owned(),
        ]
        .into_iter()
        .collect();
        run.notifier.replace_orphan = true;
        run.probe.coordinator = Some(denied("coordinator", 1_000.0));
        for now in [1_301.0, 1_361.0, 1_481.0, 1_601.0, 1_721.0] {
            run.pass(&[], &[], now);
        }
        assert_eq!(run.state.self_heal["coordinator"].stage, "exhausted");
        assert!(
            run.notifier
                .sent
                .iter()
                .any(|(_, text)| text.contains("needs a person")),
            "{:?}",
            run.notifier.sent
        );
    }

    #[test]
    fn a_debt_that_starts_at_three_failures_still_tells_somebody() {
        let mut run = Run::new();
        run.notifier.fail = [
            "interrupt".to_owned(),
            "restart-wrapper".to_owned(),
            "replace-coordinator".to_owned(),
        ]
        .into_iter()
        .collect();
        run.notifier.replace_unknown = true;
        run.probe.coordinator = Some(denied("coordinator", 1_000.0));
        for now in [1_301.0, 1_361.0, 1_481.0, 1_601.0, 1_721.0] {
            run.pass(&[], &[], now);
        }
        assert_eq!(run.state.self_heal["coordinator"].stage, "replace-owed");
        assert_eq!(run.state.self_heal["coordinator"].failures, 3);
        for now in [2_000.0, 2_500.0, 3_500.0] {
            run.pass(&[], &[], now);
        }
        assert!(
            run.notifier
                .sent
                .iter()
                .any(|(_, text)| text.contains("keeps failing")),
            "{:?}",
            run.notifier.sent
        );
        // An orphan ends that debt, the cooldown passes, and the revived
        // ladder owes a second recovery. Its counter starts fresh, so the
        // coordinator that's down by then still gets a notice.
        run.notifier.replace_unknown = false;
        run.notifier.replace_orphan = true;
        run.pass(&[], &[], 6_000.0);
        assert_eq!(run.state.self_heal["coordinator"].stage, "exhausted");
        run.notifier.replace_orphan = false;
        run.notifier.replace_unknown = true;
        let base = 6_000.0 + COOLDOWN_SECONDS + 1.0;
        for offset in [0.0, 120.0, 240.0, 360.0] {
            run.pass(&[], &[], base + offset);
        }
        assert_eq!(run.state.self_heal["coordinator"].stage, "replace-owed");
        for offset in [700.0, 1_200.0, 2_200.0] {
            run.pass(&[], &[], base + offset);
        }
        assert_eq!(
            run.notifier
                .sent
                .iter()
                .filter(|(_, text)| text.contains("keeps failing"))
                .count(),
            2,
            "{:?}",
            run.notifier.sent
        );
    }

    #[test]
    fn every_step_lands_in_the_audit_log() {
        let directory = std::env::temp_dir().join(format!(
            "agentctl-self-heal-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&directory).unwrap();
        let mut run = Run::new();
        run.state.state_path = Some(directory.join("agent-watch.json"));
        let row = denied("lane", 1_000.0);
        for now in [1_301.0, 1_361.0, 1_481.0] {
            run.pass(std::slice::from_ref(&row), &[], now);
        }
        let log = fs::read_to_string(directory.join("self-heal.jsonl")).unwrap();
        let rows: Vec<Value> = log
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(rows.len(), 4, "{log}");
        assert_eq!(rows[0]["step"], "notice");
        assert_eq!(rows[0]["intent"], true);
        assert_eq!(
            rows[0]["restart_route"],
            "systemctl --user restart agentctl-headless-lane.service"
        );
        assert_eq!(rows[2]["step"], "interrupt");
        assert_eq!(rows[3]["outcome"]["stage"], "interrupted");
        fs::remove_dir_all(&directory).ok();
    }
}
