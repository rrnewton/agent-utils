//! Production live-status probe for `!who` (#2841).

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::chat_runtime::who::{
    WhoProbeAgent, WhoProbeFacts, WhoProbeFailure, WhoStatusProbe, WhoTurnError,
};
use crate::client::HerdrClient;
use crate::subagents::ManagedAgents;

type ProbeCache = BTreeMap<(String, String), (Instant, Option<WhoProbeFacts>)>;

/// Owned inputs for one bridge process's `!who` probe.
#[derive(Clone, Debug)]
pub(crate) struct ServiceWhoProbe {
    client: HerdrClient,
    registry: PathBuf,
    transcripts: Arc<crate::harness::transcript::Cache>,
    cache: Arc<Mutex<ProbeCache>>,
    in_flight: Arc<AtomicBool>,
}

/// Whole-answer deadline while admission holds the bridge state lock.
/// Sequential slow-but-successful answers for disjoint agents can still
/// cost up to this deadline each; single flight bounds concurrent and
/// timed-out probes, not a whole batch.
const WHO_PROBE_DEADLINE: Duration = Duration::from_secs(5);
/// Batch reuse window: several `!who` answers in one batch probe once.
const WHO_PROBE_CACHE: Duration = Duration::from_secs(10);

impl ServiceWhoProbe {
    pub(crate) fn new(client: HerdrClient, registry: PathBuf) -> Self {
        Self {
            client,
            registry,
            transcripts: Arc::default(),
            cache: Arc::default(),
            in_flight: Arc::default(),
        }
    }

    fn facts(&self, row: &Value, proc_view: &crate::work_state::PassProc) -> WhoProbeFacts {
        let error = row["probe_error"].as_str().map(str::to_owned);
        let failure = if row["record_error"] == true {
            Some(WhoProbeFailure::RecordError(
                error.unwrap_or_else(|| "record could not be read".to_owned()),
            ))
        } else if row["probe_timed_out"] == true {
            Some(WhoProbeFailure::TimedOut)
        } else if row["move_pending"] == true {
            Some(WhoProbeFailure::MovePending(
                error.unwrap_or_else(|| "move incomplete".to_owned()),
            ))
        } else if matches!(row["agent_status"].as_str(), Some("dead" | "unreachable")) {
            error.map(WhoProbeFailure::Unreachable)
        } else {
            error.map(WhoProbeFailure::RecordError)
        };
        let adapter = row["adapter"].as_str();
        let transcript = if row["record_error"] == true
            || adapter == Some("agentcloud")
            || adapter == Some(crate::headless::ADAPTER)
        {
            None
        } else {
            let identity = if row["harness_identity"].is_object() {
                &row["harness_identity"]
            } else {
                &row["custom_process_identity"]
            };
            let work = identity["pid"]
                .as_u64()
                .and_then(|pid| u32::try_from(pid).ok())
                .and_then(|pid| {
                    crate::work_state::sample(proc_view, pid, identity["starttime_ticks"].as_u64())
                });
            crate::agent_watch::transcript_for_row(row, work.as_ref(), proc_view, &self.transcripts)
        };
        WhoProbeFacts {
            verified_status: row["agent_status"].as_str().map(str::to_owned),
            reported_status: row["herdr_agent_status"].as_str().map(str::to_owned),
            failure,
            turn_error: transcript
                .and_then(|activity| activity.turn_error)
                .map(|error| WhoTurnError {
                    detail: error.detail,
                }),
            blank_working: row.get("blank_working").is_some()
                || row["name"].as_str().is_some_and(|name| {
                    crate::blank_working::current(&self.registry, name).is_some()
                }),
        }
    }
}

impl ServiceWhoProbe {
    fn probe_uncached(&self, agents: &[WhoProbeAgent]) -> BTreeMap<String, WhoProbeFacts> {
        let Ok(manager) = ManagedAgents::new(&self.client, &self.registry) else {
            return BTreeMap::new();
        };
        let manager = manager.with_cloud_list_timeout(Duration::from_secs(4));
        let names: Vec<String> = agents.iter().map(|agent| agent.name.clone()).collect();
        let rows = manager.probe_named_bounded(&names);
        let proc_view = crate::work_state::PassProc::default();
        // Transcript tails are local file reads; keep them bounded by
        // the same worker count as the status probe.
        let slots: Vec<std::sync::Mutex<Option<(String, WhoProbeFacts)>>> =
            agents.iter().map(|_| std::sync::Mutex::new(None)).collect();
        let next = std::sync::atomic::AtomicUsize::new(0);
        std::thread::scope(|scope| {
            for _ in 0..8_usize.clamp(1, agents.len().max(1)) {
                scope.spawn(|| loop {
                    let index = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let (Some(agent), Some(row)) = (agents.get(index), rows.get(index)) else {
                        break;
                    };
                    // A reused name racing the snapshot gets no facts.
                    if row["record_error"] != true && row["token"].as_str() != Some(&agent.token) {
                        continue;
                    }
                    *slots[index].lock().expect("who probe lock poisoned") =
                        Some((agent.name.clone(), self.facts(row, &proc_view)));
                });
            }
        });
        slots
            .into_iter()
            .filter_map(|slot| slot.into_inner().expect("who probe lock poisoned"))
            .collect()
    }
}

struct FlightGuard(Arc<AtomicBool>);

impl Drop for FlightGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

fn probe_cached(
    cache: &Arc<Mutex<ProbeCache>>,
    in_flight: &Arc<AtomicBool>,
    agents: &[WhoProbeAgent],
    deadline: Duration,
    window: Duration,
    run: impl FnOnce(Vec<WhoProbeAgent>) -> BTreeMap<String, WhoProbeFacts> + Send + 'static,
) -> BTreeMap<String, WhoProbeFacts> {
    let now = Instant::now();
    let mut out = BTreeMap::new();
    let mut missing = Vec::new();
    {
        let cache = cache.lock().expect("who probe cache poisoned");
        for agent in agents {
            match cache.get(&(agent.name.clone(), agent.token.clone())) {
                Some((at, facts)) if now.duration_since(*at) < window => {
                    if let Some(facts) = facts {
                        out.insert(agent.name.clone(), facts.clone());
                    }
                }
                _ => missing.push(agent.clone()),
            }
        }
    }
    if missing.is_empty() {
        return out;
    }
    let remember_negative = |missing: &[WhoProbeAgent]| {
        let mut cache = cache.lock().expect("who probe cache poisoned");
        for agent in missing {
            cache.insert(
                (agent.name.clone(), agent.token.clone()),
                (Instant::now(), None),
            );
        }
    };
    if in_flight.swap(true, Ordering::AcqRel) {
        // Single flight: a detached probe from an earlier answer in
        // this batch is still running, so do not spawn another.
        remember_negative(&missing);
        return out;
    }
    let (sender, receiver) = std::sync::mpsc::channel();
    let flight = in_flight.clone();
    let requested = missing.clone();
    std::thread::spawn(move || {
        // A panic in the probe must not leave the bridge single-flight
        // flag set for the rest of its life.
        let _guard = FlightGuard(flight);
        let fresh = run(requested);
        let _ = sender.send(fresh);
    });
    let Ok(fresh) = receiver.recv_timeout(deadline) else {
        // Timeout is cached per agent too: N answers in one admission
        // batch cost one deadline, not N deadlines under the state lock.
        remember_negative(&missing);
        return out;
    };
    {
        let mut cache = cache.lock().expect("who probe cache poisoned");
        for agent in &missing {
            cache.insert(
                (agent.name.clone(), agent.token.clone()),
                (Instant::now(), fresh.get(&agent.name).cloned()),
            );
        }
    }
    out.extend(fresh);
    out
}

impl WhoStatusProbe for ServiceWhoProbe {
    fn probe(&self, agents: &[WhoProbeAgent]) -> BTreeMap<String, WhoProbeFacts> {
        let probe = self.clone();
        probe_cached(
            &self.cache,
            &self.in_flight,
            agents,
            WHO_PROBE_DEADLINE,
            WHO_PROBE_CACHE,
            move |missing| probe.probe_uncached(&missing),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn timeout_is_negative_cached_and_single_flight() {
        let cache = Arc::new(Mutex::new(ProbeCache::new()));
        let in_flight = Arc::new(AtomicBool::new(false));
        let calls = Arc::new(AtomicUsize::new(0));
        let (release, released) = std::sync::mpsc::channel::<()>();
        let released = Arc::new(Mutex::new(released));
        let agent = |name: &str| WhoProbeAgent {
            name: name.to_owned(),
            token: format!("t-{name}"),
        };
        let run = {
            let calls = calls.clone();
            let released = released.clone();
            move |_: Vec<WhoProbeAgent>| {
                calls.fetch_add(1, Ordering::Relaxed);
                let _ = released.lock().unwrap().recv();
                BTreeMap::new()
            }
        };
        assert!(probe_cached(
            &cache,
            &in_flight,
            &[agent("a")],
            Duration::from_millis(10),
            WHO_PROBE_CACHE,
            run,
        )
        .is_empty());
        // Same agent: negative cache. Different agent: single flight.
        for name in ["a", "b"] {
            let calls = calls.clone();
            assert!(probe_cached(
                &cache,
                &in_flight,
                &[agent(name)],
                Duration::from_millis(10),
                WHO_PROBE_CACHE,
                move |_| {
                    calls.fetch_add(1, Ordering::Relaxed);
                    BTreeMap::new()
                },
            )
            .is_empty());
        }
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        let _ = release.send(());
    }

    #[test]
    fn panicking_probe_clears_single_flight() {
        let cache = Arc::new(Mutex::new(ProbeCache::new()));
        let in_flight = Arc::new(AtomicBool::new(false));
        let agent = WhoProbeAgent {
            name: "a".to_owned(),
            token: "t-a".to_owned(),
        };
        assert!(probe_cached(
            &cache,
            &in_flight,
            std::slice::from_ref(&agent),
            Duration::from_secs(5),
            WHO_PROBE_CACHE,
            |_| panic!("probe exploded"),
        )
        .is_empty());
        assert!(!in_flight.load(Ordering::Acquire));
        let calls = Arc::new(AtomicUsize::new(0));
        let counted = calls.clone();
        // Zero window stands in for the next cache window.
        let _ = probe_cached(
            &cache,
            &in_flight,
            &[agent],
            Duration::from_secs(5),
            Duration::ZERO,
            move |_| {
                counted.fetch_add(1, Ordering::Relaxed);
                BTreeMap::new()
            },
        );
        assert_eq!(calls.load(Ordering::Relaxed), 1);
    }
}
