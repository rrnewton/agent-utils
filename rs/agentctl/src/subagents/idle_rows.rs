//! Row idle measurement and `agentctl idle` (#2990
//! agentctl-idle-measurement): status, list, tabs and the timeline all
//! read one measurement, from a session-pinned transcript or a headless
//! agent's exact event log. No persisted timeline is added.

use super::*;
use crate::harness::transcript::{Activity, TurnEnd};
use crate::headless::events::{self, Event};
use crate::idle::Measurement;

/// Bytes of a headless log read for turn ends: the watcher's window, so
/// rows and the watcher see the same visible ends.
const HEADLESS_WINDOW_BYTES: u64 = crate::headless::watch::RECENT_BYTES;
/// Largest `agentctl idle --limit`.
pub(crate) const IDLE_MAX_LIMIT: usize = 1_000;

pub(super) fn now_seconds() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |elapsed| elapsed.as_secs_f64())
}

/// A headless measurement from events, oldest first. A `turn.started`,
/// started input, open tool or pending approval after the newest end
/// leaves the turn open; a harness exit or stop that interrupts an open
/// turn proves no clean idle start, so idle stays null. The outcome is
/// the event's own word, `completed` when an older event names none.
pub(super) fn headless_measurement(now: f64, status: &str, events: &[Event]) -> Measurement {
    let mut ends = Vec::new();
    let mut turn_open = false;
    let mut tool_open = false;
    let mut approvals: Vec<String> = Vec::new();
    for event in events {
        match event.kind.as_str() {
            "turn.started" | "input.started" => turn_open = true,
            "tool.started" => tool_open = true,
            "tool.completed" => tool_open = false,
            "approval.requested" if event.data["policy"] != "deny-at-once" => {
                approvals.push(event.data["id"].as_str().unwrap_or_default().to_owned());
            }
            // `approval.refused` is an answer not taken; still pending.
            "approval.decided" => {
                let id = event.data["id"].as_str().unwrap_or_default();
                approvals.retain(|pending| pending != id);
            }
            "turn.completed" => {
                turn_open = false;
                tool_open = false;
                approvals.clear();
                ends.push(TurnEnd {
                    at: event.ts as f64 / 1_000.0,
                    outcome: event.data["outcome"]
                        .as_str()
                        .unwrap_or("completed")
                        .to_owned(),
                });
            }
            // An exit while a turn ran ends it unrecorded: keep it open
            // for idle purposes. An exit while idle changes nothing.
            "lifecycle.harness_exited" | "lifecycle.stopped" if turn_open => {
                tool_open = false;
                approvals.clear();
            }
            _ => {}
        }
    }
    Measurement::measure(
        now,
        status,
        ends,
        turn_open || tool_open || !approvals.is_empty(),
        "headless-events",
    )
}

impl<A: ManagedApi + ?Sized> ManagedAgents<'_, A> {
    /// One record's measurement at `now` under live `status`.
    /// Interactive rows measure only after a successful probe
    /// (`probed`), from the transcript of the record's own pinned
    /// session: no process hint is passed, so a reused pid or another
    /// session the process holds can never be read, and an agent with
    /// no recorded session, an agy or unknown TUI, and a cloud agent
    /// report explicit nulls. Headless rows always read the bounded
    /// event window, so a dead wrapper keeps its recorded end while
    /// [`Measurement::measure`] leaves idle null outside idle/done.
    /// Cost: at most one bounded transcript tail (4 MiB) or event
    /// window per row; status had no transcript read to reuse, and an unchanged
    /// transcript is cached on this manager by length and mtime.
    pub(super) fn idle_measurement(
        &self,
        record: &AgentRecord,
        status: &str,
        now: f64,
        probed: bool,
        live_session: Option<&str>,
    ) -> Measurement {
        if record.is_cloud() {
            return Measurement::default();
        }
        if record.is_headless() {
            let Ok(directory) = self.directory(&record.name) else {
                return Measurement::default();
            };
            return events::read_recent(&events::directory(&directory), HEADLESS_WINDOW_BYTES)
                .map_or_else(
                    |_| Measurement::default(),
                    |events| headless_measurement(now, status, &events),
                );
        }
        if !probed {
            return Measurement::default();
        }
        let activity = self.transcript_activity(record, live_session);
        Measurement::from_activity(now, status, activity.as_ref())
    }

    /// The stamp-cached transcript activity of an interactive record's
    /// own pinned session, shared by the idle clock and the probed
    /// row's latest model (#2838 agentctl-model-failure-idle), so a
    /// status probe reads the bounded tail at most once and an unchanged
    /// transcript is not reread. `None` for a harness agentctl does not
    /// know, no recorded session, or no transcript found; no process
    /// hint is passed, as [`Self::idle_measurement`] says.
    pub(super) fn transcript_activity(
        &self,
        record: &AgentRecord,
        live_session: Option<&str>,
    ) -> Option<Activity> {
        let adapter = crate::harness::adapter(&record.harness)?;
        // The verified pane's own session wins over the record's.
        let session = live_session
            .map(str::to_owned)
            .or_else(|| record.effective_native_session().map(|native| native.value))
            .or_else(|| record.session_value.clone())
            .filter(|session| !session.is_empty())?;
        #[cfg(test)]
        let test_home = TEST_HARNESS_HOME.with(|home| home.borrow().clone());
        #[cfg(not(test))]
        let test_home: Option<PathBuf> = None;
        let home = test_home
            .or_else(|| record.runtime_home.clone().map(PathBuf::from))
            .or_else(crate::harness::home);
        crate::harness::transcript::read_cached(
            adapter,
            &crate::harness::transcript::Hints {
                session: Some(&session),
                cwd: Some(Path::new(&record.cwd)),
                home: home.as_deref(),
                pid: None,
                proc: None,
            },
            Some(&self.idle_transcripts),
        )
    }
}

/// The `agentctl idle` document, pure (#2990): agents by name, each
/// with its current measurement and visible turn ends oldest first.
/// `since`/`until` (Unix seconds, both inclusive) filter ends only,
/// never the current measurement; `limit` bounds ends across every
/// agent, keeping the newest by `(at, agent, outcome)`.
pub(super) fn idle_timeline(
    now: f64,
    mut agents: Vec<(String, String, Measurement)>,
    since: Option<f64>,
    until: Option<f64>,
    limit: usize,
) -> Value {
    agents.sort_by(|left, right| left.0.cmp(&right.0));
    let mut ends: Vec<(f64, String, String, Option<String>)> = agents
        .iter()
        .flat_map(|(name, _, measurement)| {
            measurement
                .ends
                .iter()
                .filter(|end| {
                    since.is_none_or(|since| end.at >= since)
                        && until.is_none_or(|until| end.at <= until)
                })
                .map(|end| {
                    (
                        end.at,
                        name.clone(),
                        end.outcome.clone(),
                        measurement.idle_source.clone(),
                    )
                })
                .collect::<Vec<_>>()
        })
        .collect();
    ends.sort_by(|left, right| {
        left.0
            .total_cmp(&right.0)
            .then_with(|| left.1.cmp(&right.1))
            .then_with(|| left.2.cmp(&right.2))
    });
    let truncated = ends.len() > limit;
    if truncated {
        ends.drain(..ends.len() - limit);
    }
    let returned = ends.len();
    json!({
        "schema": "agentctl-idle/v1",
        "generated_at": now,
        "since": since,
        "until": until,
        "limit": limit,
        "turn_ends_returned": returned,
        "turn_ends_truncated": truncated,
        "agents": agents.iter().map(|(name, status, measurement)| json!({
            "name": name,
            "agent_status": status,
            "last_turn_end_at": measurement.last_turn_end_at,
            "last_turn_end_outcome": measurement.last_turn_end_outcome,
            "idle_seconds": measurement.idle_seconds,
            "idle_source": measurement.idle_source,
            "turn_ends": ends.iter()
                .filter(|(_, agent, _, _)| agent == name)
                .map(|(at, _, outcome, source)| json!({
                    "at": at, "outcome": outcome, "source": source,
                }))
                .collect::<Vec<_>>(),
        })).collect::<Vec<_>>(),
    })
}

impl<A: ManagedApi + ?Sized> ManagedAgents<'_, A> {
    /// `agentctl idle` (#2990): probe the named agents (every listed
    /// agent when none is named) with the fleet listing's bounds, then
    /// measure each exactly as its status row does.
    pub fn idle(
        &self,
        names: &[String],
        since: Option<f64>,
        until: Option<f64>,
        limit: usize,
    ) -> Result<Value> {
        if !(1..=IDLE_MAX_LIMIT).contains(&limit) {
            return Err(fail(format!(
                "--limit must be from 1 to {IDLE_MAX_LIMIT}, not {limit}"
            )));
        }
        for (flag, bound) in [("--since", since), ("--until", until)] {
            if bound.is_some_and(|bound| !bound.is_finite()) {
                return Err(fail(format!("{flag} must be finite Unix seconds")));
            }
        }
        if let (Some(since), Some(until)) = (since, until) {
            if since > until {
                return Err(fail("--since must not be after --until".to_owned()));
            }
        }
        let selected: Vec<String> = if names.is_empty() {
            self.listed_names()?
        } else {
            let mut selected: Vec<String> = names.to_vec();
            selected.sort();
            selected.dedup();
            for name in &selected {
                self.load(name)?;
            }
            selected
        };
        let rows = self.probe_named_bounded(&selected);
        let now = now_seconds();
        let agents = selected
            .iter()
            .zip(&rows)
            .map(|(name, row)| {
                let status = row["agent_status"].as_str().unwrap_or("unknown").to_owned();
                let probed = row["probe_error"].is_null() && row.get("record_error").is_none();
                let measurement = self.load(name).map_or_else(
                    |_| Measurement::default(),
                    |record| {
                        self.idle_measurement(
                            &record,
                            &status,
                            now,
                            probed,
                            row["session_value"].as_str().filter(|_| {
                                row["session_agent"]
                                    .as_str()
                                    .is_none_or(|agent| agent == record.harness)
                            }),
                        )
                    },
                );
                (name.clone(), status, measurement)
            })
            .collect();
        Ok(idle_timeline(now, agents, since, until, limit))
    }

    /// Add the four idle fields to every row of a `tabs` listing
    /// (#2990). The census keeps its contract — no live probe per
    /// record while it gathers — and only a verified single row-owner
    /// ([`crate::tabs::tab_idle_owners`]) is then probed, all of them
    /// at once under the fleet listing's worker and deadline bounds,
    /// so a tab clock is its status row's clock, transcript or
    /// headless events alike. A timed-out or unmeasured owner keeps
    /// the row's bare-shell or orphan clock, if any.
    pub fn enrich_tab_listing(&self, listing: &mut Value) {
        let Some(rows) = listing["tabs"].as_array().cloned() else {
            return;
        };
        let claims: Vec<crate::tabs::IdleClaim> = self
            .listed_names()
            .unwrap_or_default()
            .iter()
            .filter_map(|name| self.load(name).ok())
            .map(|record| crate::tabs::IdleClaim {
                name: record.name.clone(),
                pane_id: record.pane_id.clone(),
                viewer_tab_id: record.viewer_tab(),
            })
            .collect();
        let owners = crate::tabs::tab_idle_owners(&rows, &claims);
        let mut names: Vec<String> = owners.iter().flatten().cloned().collect();
        names.sort();
        names.dedup();
        let measurements: BTreeMap<String, Measurement> = names
            .iter()
            .zip(self.probe_named_bounded(&names))
            .map(|(name, row)| {
                (
                    name.clone(),
                    Measurement {
                        last_turn_end_at: row["last_turn_end_at"].as_f64(),
                        last_turn_end_outcome: row["last_turn_end_outcome"]
                            .as_str()
                            .map(str::to_owned),
                        idle_seconds: row["idle_seconds"].as_f64(),
                        idle_source: row["idle_source"].as_str().map(str::to_owned),
                        ends: Vec::new(),
                    },
                )
            })
            .collect();
        if let Some(rows) = listing["tabs"].as_array_mut() {
            crate::tabs::apply_tab_idle(rows, &owners, &measurements);
        }
    }
}
