//! One bridge's binding truth, without tokens (#3056 chat-binding-health).
//!
//! The same derived document backs the read-only
//! `chat binding-health` command and the running bridge's
//! `binding-health.json`, following `short-refs.json`: a reader
//! configures a local bridge file and never reads raw bindings,
//! registry records, or request records itself. Token resolution
//! stays here. Health is durable record state at `as_of_millis`,
//! never proved pane liveness: a record can say `running` while
//! its pane is dead, and nothing here contacts Herdr or the
//! provider.
//!
//! The running publisher is also the one producer of a sink's
//! `binding.changed` wake (#3060 chat-authorship-events): after
//! it writes a revision that differs from the one this process
//! last wrote, it queues the document's channels and revision
//! on the one startup sink it shares with the delivery worker.
//! No CLI write queues one, a heartbeat with the same revision
//! queues none, and poll stays truth where a wake is lost.
//!
//! Privacy is by construction, not redaction. The document is built
//! field by field, so no raw token (even under `--show-tokens`),
//! path, request key, message text, error, actor, pane, or
//! free-form ended reason can enter it. Channel, thread, and root
//! ids are the plan's join keys and the only provider ids carried.

use super::*;

use crate::subagents::{BindingRegistry, BindingRegistryAgent, RegistryCompleteness};

/// The published file in the bridge state directory.
pub(crate) const BINDING_HEALTH_FILE: &str = "binding-health.json";
/// The document schema, CLI and file alike.
pub(crate) const BINDING_HEALTH_SCHEMA: &str = "agentctl-chat-binding-health/v1";
/// How often a turning owner loop recomputes binding health. This
/// is the delivery scan's own period, which already reads every
/// retained request record; relevant changes made by another
/// process (a CLI bind, a rename, a registry edit) have no
/// in-process dirty flag, so a bounded recompute and revision
/// compare is what notices them.
pub(crate) const BINDING_HEALTH_CHECK_INTERVAL: Duration = Duration::from_secs(10);
/// How long a turning owner loop may leave the published file
/// unwritten when nothing changed. A round can block in delivery,
/// so this bounds loop progress, not wall time: a stalled loop
/// lets the file go stale, which is itself the signal. A separate
/// publisher thread would mask that stall, so there is none.
pub(crate) const BINDING_HEALTH_HEARTBEAT: Duration = Duration::from_secs(30);

/// One retained request, narrowed at the read to the facts health
/// counts. The record's key, text, error, and tokens never leave
/// the locked snapshot.
struct RequestFact {
    channel_id: String,
    thread_id: String,
    phase: RequestPhase,
    settled: bool,
    admitted_at_millis: u64,
}

impl RequestFact {
    /// Not delivered and not settled. `chat health` has no one
    /// undelivered field, so this names it plainly: fresh pending
    /// work and unsettled uncertain work count, an abandoned
    /// request counts in nothing.
    fn undelivered(&self) -> bool {
        self.phase != RequestPhase::Delivered && !self.settled
    }

    /// `chat health`'s stalled: the delivery alarm's rule
    /// ([`DeliveryEntry::stalled`], at least [`DELIVERY_STALL_AFTER`]
    /// since admission, boundary inclusive) with uncertain requests
    /// taken back out, because health reports those separately.
    /// `chat status` keeps them in; this document follows health.
    fn stalled(&self, as_of_millis: u64) -> bool {
        self.undelivered()
            && self.phase != RequestPhase::DeliveryUncertain
            && Duration::from_millis(as_of_millis.saturating_sub(self.admitted_at_millis))
                >= DELIVERY_STALL_AFTER
    }

    fn uncertain(&self) -> bool {
        self.phase == RequestPhase::DeliveryUncertain && !self.settled
    }
}

pub(crate) fn registry_status(status: RegistryCompleteness) -> &'static str {
    match status {
        RegistryCompleteness::Ok => "ok",
        RegistryCompleteness::Partial => "partial",
        RegistryCompleteness::Unavailable => "unavailable",
    }
}

/// A record lifecycle as the document may carry it: the raw word
/// when it is one bounded token, so a future lifecycle stays
/// visible, and nothing when a record carries free-form words.
pub(crate) fn shown_lifecycle(lifecycle: &str) -> Option<String> {
    (!lifecycle.is_empty()
        && lifecycle.len() <= 64
        && lifecycle.as_bytes()[0].is_ascii_alphabetic()
        && lifecycle
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-'))
    .then(|| lifecycle.to_owned())
}

/// Record-state health of one lifecycle: `running` and `starting`
/// are `running`, every other word, known or future, is
/// `not_running`.
pub(crate) fn lifecycle_health(lifecycle: &str) -> &'static str {
    match lifecycle {
        "running" | "starting" => "running",
        _ => "not_running",
    }
}

/// The closed ended-reason code for one stored reason. The stored
/// words never publish: a CLI end reason can carry an actor and
/// operator words after `cli-end:`.
fn ended_reason_code(reason: Option<&str>) -> &'static str {
    match reason {
        Some("owner-end") => "owner_end",
        Some("replaced") => "replaced",
        Some("renamed") => "renamed",
        Some("agent-stopped") => "agent_stopped",
        Some(reason) if reason == "cli-end" || reason.starts_with("cli-end:") => "cli_end",
        Some(reason) if reason == "rebound" || reason.starts_with("rebound:") => "rebound",
        _ => "other",
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// One row's bridge-scoped identity: channel, thread, root, and
/// opened time, each length-prefixed so no separator inside an id
/// can forge another tuple. The exact tuple rename targets use,
/// hashed so a consumer can diff rows without a persisted id.
/// Shared, never copied: a binding notice stamps the id of its
/// exact row through this one hash (#3060).
pub(crate) fn binding_id(binding: &bang::ThreadBinding) -> String {
    let mut bytes = b"agentctl-chat-binding-health/binding/v1\0".to_vec();
    for field in [
        &binding.channel_id,
        &binding.thread_id,
        &binding.root_message_id,
    ] {
        bytes.extend_from_slice(&u64::try_from(field.len()).unwrap_or(u64::MAX).to_be_bytes());
        bytes.extend_from_slice(field.as_bytes());
    }
    bytes.extend_from_slice(&binding.opened_at_millis.to_be_bytes());
    format!("sha256:{}", sha256_hex(&bytes))
}

/// `value` in a canonical JSON form: object keys sorted here, never
/// left to a map order a workspace feature could change.
fn canonical(value: &Value, out: &mut Vec<u8>) {
    match value {
        Value::Null => out.extend_from_slice(b"null"),
        Value::Bool(true) => out.extend_from_slice(b"true"),
        Value::Bool(false) => out.extend_from_slice(b"false"),
        Value::Number(number) => out.extend_from_slice(number.to_string().as_bytes()),
        Value::String(text) => out
            .extend_from_slice(&serde_json::to_vec(text).expect("a string always encodes as JSON")),
        Value::Array(items) => {
            out.push(b'[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(b',');
                }
                canonical(item, out);
            }
            out.push(b']');
        }
        Value::Object(fields) => {
            let mut keys: Vec<&String> = fields.keys().collect();
            keys.sort();
            out.push(b'{');
            for (index, key) in keys.iter().enumerate() {
                if index > 0 {
                    out.push(b',');
                }
                canonical(&Value::String((*key).clone()), out);
                out.push(b':');
                canonical(&fields[key.as_str()], out);
            }
            out.push(b'}');
        }
    }
}

/// What resolving one binding against the registry read decided.
struct Resolution {
    status: &'static str,
    via: Option<&'static str>,
    current_agent_name: Option<String>,
    lifecycle: Option<String>,
}

/// Resolve `binding` as admission does ([`resolve_bound_target`]),
/// with the completeness admission discards. A nonempty token
/// resolves only by current or former token, first record in
/// registered-name order answering to either, so a reused name is
/// never identity and the named agent is the one admission picks.
/// Missing needs a complete read; a partial read leaves an
/// unmatched token unknown, and an unavailable registry leaves
/// every token row unknown. An empty token needs no registry, as
/// admission needs none for it: it is name-only even when the
/// registry is unavailable, with no holder or lifecycle then, and
/// otherwise the stored name and, when a record holds it now, that
/// record's lifecycle, which proves nothing about identity.
fn resolve(
    binding: &bang::ThreadBinding,
    status: RegistryCompleteness,
    agents: &[BindingRegistryAgent],
) -> Resolution {
    let unknown = Resolution {
        status: "unknown",
        via: None,
        current_agent_name: None,
        lifecycle: None,
    };
    if binding.agent_token.is_empty() {
        let holder = (status != RegistryCompleteness::Unavailable)
            .then(|| agents.iter().find(|agent| agent.name == binding.agent_name))
            .flatten();
        return Resolution {
            status: "name_only",
            via: Some("stored_name"),
            current_agent_name: holder.map(|agent| agent.name.clone()),
            lifecycle: holder.map(|agent| agent.lifecycle.clone()),
        };
    }
    if status == RegistryCompleteness::Unavailable {
        return unknown;
    }
    match agents.iter().find(|agent| {
        agent.token == binding.agent_token || agent.former_tokens.contains(&binding.agent_token)
    }) {
        Some(agent) => Resolution {
            status: "resolved",
            via: Some(if agent.token == binding.agent_token {
                "current_token"
            } else {
                "former_token"
            }),
            current_agent_name: Some(agent.name.clone()),
            lifecycle: Some(agent.lifecycle.clone()),
        },
        None if status == RegistryCompleteness::Ok => Resolution {
            status: "missing",
            ..unknown
        },
        None => unknown,
    }
}

/// Whether the row still owes a bridge notice, by the flush's own
/// regeneration rule: a pending rename or ending source, or a
/// replaced source no later row of its thread superseded.
fn notice_pending(
    index: usize,
    bindings: &[bang::ThreadBinding],
    last_by_thread: &BTreeMap<&str, usize>,
) -> bool {
    let binding = &bindings[index];
    binding.pending_notice.is_some()
        || (binding.ended_reason.as_deref() == Some("replaced")
            && binding.replaced_by.is_some()
            && last_by_thread.get(binding.thread_id.as_str()) == Some(&index))
}

/// One current row. `admission_route` is what admission would
/// choose for a permanent owner's ordinary message from this
/// durable state, not a delivery promise. A granted sender always
/// goes to the bridge target, so the route names the owner case.
/// An unconfigured or relay channel admits no such message and
/// routes unknown; outbound off and every ended row go to the
/// target. Otherwise a resolved active binding routes to its agent
/// even when the record is not running, an empty-token binding
/// routes by its stored name even when nobody holds it, and an
/// active token a complete empty registry cannot answer also keeps
/// the stored name, because admission with no snapshot agents
/// does. A missing token beside other records falls back to the
/// target. An unknown token resolution routes unknown; a
/// name-only row routes by its stored name even then.
fn row(
    index: usize,
    bindings: &[bang::ThreadBinding],
    status: RegistryCompleteness,
    agents: &[BindingRegistryAgent],
    config: &BridgeConfiguration,
    requests: &BTreeMap<(String, String), (u64, Option<u64>)>,
    last_by_thread: &BTreeMap<&str, usize>,
) -> Value {
    let binding = &bindings[index];
    let resolution = resolve(binding, status, agents);
    let active = binding.is_active();
    let health = if !active {
        "ended"
    } else {
        match resolution.status {
            "resolved" => resolution
                .lifecycle
                .as_deref()
                .map_or("unknown", lifecycle_health),
            "name_only" => "unconfirmed",
            "missing" => "missing",
            _ => "unknown",
        }
    };
    let (route_kind, route_agent): (&str, Option<String>) =
        if !config.channel_ids.contains(&binding.channel_id)
            || config.is_relay_channel(&binding.channel_id)
        {
            ("unknown", None)
        } else if !active || !config.outbound_enabled {
            ("bridge_target", Some(config.agent_name.clone()))
        } else {
            match resolution.status {
                "resolved" => ("bound_agent", resolution.current_agent_name.clone()),
                "name_only" => ("bound_agent", Some(binding.agent_name.clone())),
                "missing" if agents.is_empty() => ("bound_agent", Some(binding.agent_name.clone())),
                "missing" => ("bridge_target", Some(config.agent_name.clone())),
                _ => ("unknown", None),
            }
        };
    let (undelivered, oldest) = requests
        .get(&(binding.channel_id.clone(), binding.thread_id.clone()))
        .copied()
        .unwrap_or((0, None));
    json!({
        "binding_id": binding_id(binding),
        "channel_id": binding.channel_id,
        "thread_id": binding.thread_id,
        "root_message_id": binding.root_message_id,
        "state": if active { "active" } else { "ended" },
        "stored_agent_name": binding.agent_name,
        "generation": (!binding.agent_token.is_empty())
            .then(|| crate::subagents::token_marker(&binding.agent_token)),
        "opened_at_millis": binding.opened_at_millis,
        "ended_at_millis": if active { None } else { binding.ended_at_millis },
        "ended_reason_code": if active {
            None
        } else {
            Some(ended_reason_code(binding.ended_reason.as_deref()))
        },
        "superseded_by_thread_id": if active {
            None
        } else {
            binding.superseded_by_thread_id.clone()
        },
        "notice_pending": notice_pending(index, bindings, last_by_thread),
        "resolution": {
            "status": resolution.status,
            "via": resolution.via,
            "current_agent_name": resolution.current_agent_name,
            "lifecycle": resolution.lifecycle.as_deref().and_then(shown_lifecycle),
        },
        "health": health,
        "admission_route": {"kind": route_kind, "agent_name": route_agent},
        "requests": {
            "undelivered": undelivered,
            "oldest_undelivered_at_millis": oldest,
        },
    })
}

fn count<I: Iterator>(items: I) -> u64 {
    u64::try_from(items.count()).unwrap_or(u64::MAX)
}

/// The whole document from one snapshot. Rows are one current row
/// per channel and thread, sorted by both: the active row, else
/// the last ended row in file order, which is the order the flush
/// already calls newest. Duplicate active rows or a state this
/// build does not know makes the thread unknown with no row. A
/// duplicate identity tuple is always an anomaly, and suppresses
/// the row only when the current row itself is the duplicated
/// one, so old damage cannot hide a clear current binding forever.
/// Row request counts
/// need not sum to the bridge count: unbound and anomalous threads
/// hold requests too. `revision` hashes every published fact
/// except `as_of_millis` itself, so a heartbeat with the same
/// facts advances freshness without looking like a change, while
/// a request crossing the stalled bound is a changed fact and
/// changes the revision with no durable write in between, as an
/// alias expiring is. The target's health and lifecycle are its
/// registered record's, else the record its live rename alias
/// reaches; `target.agent_name` and every route stay the
/// configured name, because adding a current target name is a
/// schema choice this slice does not make.
fn document(
    as_of_millis: u64,
    config: &BridgeConfiguration,
    repoint: super::repoint::BindingHealthRepoint,
    bindings: &[bang::ThreadBinding],
    requests: &[RequestFact],
    registry: &BindingRegistry,
) -> Value {
    let status = registry.completeness;
    let agents = &registry.agents;
    let mut by_thread: BTreeMap<(&str, &str), Vec<usize>> = BTreeMap::new();
    let mut last_by_thread: BTreeMap<&str, usize> = BTreeMap::new();
    for (index, binding) in bindings.iter().enumerate() {
        by_thread
            .entry((&binding.channel_id, &binding.thread_id))
            .or_default()
            .push(index);
        last_by_thread.insert(&binding.thread_id, index);
    }
    let mut thread_requests: BTreeMap<(String, String), (u64, Option<u64>)> = BTreeMap::new();
    for request in requests.iter().filter(|request| request.undelivered()) {
        let entry = thread_requests
            .entry((request.channel_id.clone(), request.thread_id.clone()))
            .or_insert((0, None));
        entry.0 = entry.0.saturating_add(1);
        entry.1 = Some(entry.1.map_or(request.admitted_at_millis, |oldest| {
            oldest.min(request.admitted_at_millis)
        }));
    }
    let mut rows = Vec::new();
    let mut anomalies = Vec::new();
    for ((channel_id, thread_id), indices) in &by_thread {
        let mut codes: Vec<&str> = Vec::new();
        let tuple = |index: usize| {
            let binding = &bindings[index];
            (
                &binding.channel_id,
                &binding.thread_id,
                &binding.root_message_id,
                binding.opened_at_millis,
            )
        };
        let mut tuples = BTreeSet::new();
        let mut duplicated = BTreeSet::new();
        for &index in indices {
            if !tuples.insert(tuple(index)) {
                duplicated.insert(tuple(index));
            }
        }
        if !duplicated.is_empty() {
            codes.push("duplicate_binding_tuple");
        }
        let duplicate_active = indices
            .iter()
            .filter(|&&index| bindings[index].is_active())
            .count()
            > 1;
        if duplicate_active {
            codes.push("duplicate_active_binding");
        }
        let unknown_state = indices
            .iter()
            .any(|&index| !matches!(bindings[index].state.as_str(), "active" | "ended"));
        if unknown_state {
            codes.push("unknown_binding_state");
        }
        anomalies.extend(
            codes.iter().map(
                |code| json!({"code": code, "channel_id": channel_id, "thread_id": thread_id}),
            ),
        );
        let index = indices
            .iter()
            .copied()
            .find(|&index| bindings[index].is_active())
            .unwrap_or_else(|| *indices.last().expect("a grouped thread has a row"));
        if duplicate_active || unknown_state || duplicated.contains(&tuple(index)) {
            continue;
        }
        rows.push(row(
            index,
            bindings,
            status,
            agents,
            config,
            &thread_requests,
            &last_by_thread,
        ));
    }
    anomalies.sort_by(|left, right| {
        let key = |value: &Value| {
            (
                value["code"].as_str().unwrap_or_default().to_owned(),
                value["channel_id"].as_str().unwrap_or_default().to_owned(),
                value["thread_id"].as_str().unwrap_or_default().to_owned(),
            )
        };
        key(left).cmp(&key(right))
    });
    // The read proves an alias record only for an unregistered
    // target, so the registered record standing first is the
    // whole precedence.
    let target = (status != RegistryCompleteness::Unavailable)
        .then(|| {
            agents
                .iter()
                .find(|agent| agent.name == config.agent_name)
                .or(registry.alias_target.as_ref())
        })
        .flatten();
    let (target_health, target_lifecycle) = match (status, target) {
        (_, Some(agent)) => (
            lifecycle_health(&agent.lifecycle),
            shown_lifecycle(&agent.lifecycle),
        ),
        (RegistryCompleteness::Ok, None) => ("missing", None),
        _ => ("unknown", None),
    };
    let (pending, last) = repoint;
    let bridge = json!({
        "channel_ids": config.channel_ids,
        "registry_status": registry_status(status),
        "target": {
            "agent_name": config.agent_name,
            "health": target_health,
            "lifecycle": target_lifecycle,
        },
        "repoint": {
            "pending": pending,
            "last": last.map(|(from, to, at)| {
                json!({"from_agent": from, "to_agent": to, "at_millis": at})
            }),
        },
        "requests": {
            "undelivered": count(requests.iter().filter(|r| r.undelivered())),
            "stalled": count(requests.iter().filter(|r| r.stalled(as_of_millis))),
            "uncertain": count(requests.iter().filter(|r| r.uncertain())),
            "oldest_undelivered_at_millis": requests.iter()
                .filter(|r| r.undelivered())
                .map(|r| r.admitted_at_millis)
                .min(),
        },
    });
    let mut hashed = b"agentctl-chat-binding-health/revision/v1\0".to_vec();
    canonical(
        &json!({
            "schema": BINDING_HEALTH_SCHEMA,
            "bridge": bridge,
            "bindings": rows,
            "anomalies": anomalies,
        }),
        &mut hashed,
    );
    json!({
        "schema": BINDING_HEALTH_SCHEMA,
        "as_of_millis": as_of_millis,
        "revision": format!("sha256:{}", sha256_hex(&hashed)),
        "bridge": bridge,
        "bindings": rows,
        "anomalies": anomalies,
    })
}

impl BridgeState {
    /// The binding-health document computed fresh (#3056),
    /// read-only. Bridge config, bindings, repoint, and retained
    /// requests are read under one shared state lock, so they are
    /// one snapshot and a repoint cannot split the target from its
    /// record; the registry, a live alias chain for an
    /// unregistered target included, is read after that lock is
    /// released, never under it and under no registry lock, so the
    /// binding lock order stands and a registry edit in between is
    /// the stated coherence limit.
    /// An unreadable bindings, repoint, config, or request record
    /// refuses the whole document: counts from a partial request
    /// read would be false, and a good published file must never
    /// be replaced with a false empty one. Registry trouble is
    /// data instead (`partial` or `unavailable`), because a
    /// display reader needs the document more than a verdict.
    /// Reply files are not read, so bad reply evidence cannot
    /// block binding truth. `as_of_millis` is taken after the lock
    /// stands, unless a test fixes it.
    pub(crate) fn binding_health_document(
        &self,
        registry: &Path,
        as_of_millis: Option<u64>,
    ) -> Result<Value> {
        Ok(self
            .binding_health_snapshot(registry, as_of_millis, false)?
            .expect("a blocking snapshot always stands"))
    }

    /// [`Self::binding_health_document`], deferring with `None`
    /// when `try_lock` finds the state lock busy: the owner loop's
    /// publisher must never wait behind an admission batch or a CLI
    /// bind holding the lock across a provider post, in a round, in
    /// backoff, or at a clean stop. The fresh CLI may wait.
    fn binding_health_snapshot(
        &self,
        registry: &Path,
        as_of_millis: Option<u64>,
        try_lock: bool,
    ) -> Result<Option<Value>> {
        let snapshot = if try_lock {
            let lock = open_existing_private_state_lock(&self.root.join(".state.lock"))?;
            match FileExt::try_lock_shared(&lock) {
                Ok(()) => agent_queue::fsio::HeldLock::new(lock),
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(None),
                Err(error) => return Err(ChatRuntimeError::Io(error)),
            }
        } else {
            self.lock_state_snapshot()?
        };
        let as_of_millis = as_of_millis.unwrap_or_else(unix_millis);
        let (config, bindings, repoint, requests) = {
            let _snapshot = snapshot;
            let config = self.read_grant_configuration_locked()?.config;
            let bindings = self.thread_bindings()?;
            let repoint = self.binding_health_repoint_locked()?;
            let requests = self
                .request_records()?
                .into_iter()
                .map(|(record, _bytes)| RequestFact {
                    channel_id: record.message.channel_id,
                    thread_id: record.message.thread_id,
                    phase: record.phase,
                    settled: record.settlement.is_some(),
                    admitted_at_millis: record.admitted_at_millis,
                })
                .collect::<Vec<_>>();
            (config, bindings, repoint, requests)
        };
        let read =
            crate::subagents::binding_registry(registry, Some((&config.agent_name, as_of_millis)));
        Ok(Some(document(
            as_of_millis,
            &config,
            repoint,
            &bindings,
            &requests,
            &read,
        )))
    }
}

/// The running bridge's binding-health writer (#3056): recompute
/// at most every [`BINDING_HEALTH_CHECK_INTERVAL`] of loop
/// progress, write atomically when the revision changed or the
/// heartbeat is due, and keep the old file on any failure. Only
/// the owner loop's current state publishes; clones serving the
/// provider or replies can hold a pre-repoint config. It is the
/// one `binding.changed` producer (#3060): admission, a CLI bind
/// or unbind, a rename, a repoint, a sweep, a rebind, and a
/// rename queued by another writer queue no wake of their
/// own, and a running bridge notices each at its next check.
/// A down or stuck loop wakes nobody, which is the stall
/// signal standing.
pub(crate) struct BindingHealthPublisher {
    checked: Option<Instant>,
    written: Option<Instant>,
    revision: Option<String>,
    sink: Option<Arc<crate::chat_event_sink::EventSink>>,
}

impl BindingHealthPublisher {
    /// The publisher on the startup sink the worker serves, so a
    /// config edit alone wakes nobody (#3060): kinds, names, URL,
    /// token path, and caps change only at restart.
    pub(crate) fn new(sink: Option<Arc<crate::chat_event_sink::EventSink>>) -> Self {
        Self {
            checked: None,
            written: None,
            revision: None,
            sink,
        }
    }

    /// Publish when due; whether a check ran and succeeded, so a
    /// skipped or lock-deferred check never clears a logged
    /// failure. With `final_check` the interval is waived, as at
    /// loop end, but only a changed or never-written revision
    /// writes, so stopping never freshens a stale clock. A failed
    /// check still counts as checked, so a broken file is retried
    /// at the next interval instead of on every loop beat; a busy
    /// state lock defers without counting, so the next beat tries
    /// the lock again. `as_of_millis` is fixed only by tests.
    ///
    /// A successful write of a revision that differs from the one
    /// this process last wrote queues one `binding.changed` wake
    /// per sink that asked (#3060). The first write of a process
    /// counts, because work may have changed while the bridge was
    /// down; a heartbeat with the same revision queues nothing,
    /// and a returned earlier revision counts again, under a
    /// fresh id. A failed snapshot or write queues nothing and
    /// advances no revision. The final check follows the same
    /// rule, with no delivery promised at stop: the queue stands
    /// for the next run, under its age and count bounds. Queueing
    /// is synchronous on the owner loop after the health write,
    /// on the startup sink, from the channels, revision, and label
    /// of the document just written, never a config reread. A wake
    /// never waits for the dropped-count lock, but a stalled
    /// filesystem can still delay the loop, so no wall-time bound
    /// stands. An enqueue failure logs and loses that wake; the
    /// revision still advances, and poll catches it.
    pub(crate) fn tick(
        &mut self,
        state: &BridgeState,
        registry: &Path,
        now: Instant,
        as_of_millis: Option<u64>,
        final_check: bool,
    ) -> Result<bool> {
        if !final_check
            && self.checked.is_some_and(|checked| {
                now.saturating_duration_since(checked) < BINDING_HEALTH_CHECK_INTERVAL
            })
        {
            return Ok(false);
        }
        // The gate as a try, like the snapshot lock: this publisher
        // must never wait, and a deregistration holding the gate
        // defers the check without counting it. A journal is an
        // error, counted as checked like a failed snapshot.
        let _gate = match state.try_begin_mutation() {
            Ok(Some(gate)) => gate,
            Ok(None) => return Ok(false),
            Err(error) => {
                self.checked = Some(now);
                return Err(error);
            }
        };
        let document = match state.binding_health_snapshot(registry, as_of_millis, true) {
            Ok(Some(document)) => document,
            Ok(None) => return Ok(false),
            Err(error) => {
                self.checked = Some(now);
                return Err(error);
            }
        };
        self.checked = Some(now);
        let revision = document["revision"].as_str().unwrap_or_default().to_owned();
        // Against the revision this process last wrote, so the
        // first write counts and a returned revision counts again
        // (#3060). `self.revision` moves only after a write below.
        let changed = self.revision.as_deref() != Some(&revision);
        if !changed
            && (final_check
                || self.written.is_some_and(|written| {
                    now.saturating_duration_since(written) < BINDING_HEALTH_HEARTBEAT
                }))
        {
            return Ok(true);
        }
        // A failed write returns here: no revision advances and
        // no wake queues, so the next check tries the same change.
        write_document(&state.root.join(BINDING_HEALTH_FILE), &document)?;
        self.written = Some(now);
        self.revision = Some(revision.clone());
        if changed {
            // Advanced first, on purpose: an enqueue failure loses
            // this wake and poll catches it, rather than every
            // later beat trying the broken sink again.
            if let Some(sink) = &self.sink {
                queue_binding_changed(sink, &document, &revision);
            }
        }
        Ok(true)
    }
}

/// Queue the wake for the document just written (#3060) on the
/// startup sink. The label, channels, and revision are that
/// document's own, never a config reread or the sink's startup
/// target: the configured channel list, not row channels outside
/// it. The sink bounds, mints, and logs an enqueue failure. A
/// channel list this build did not write as strings reads empty,
/// which the sink refuses by bound rather than a shortened list
/// waking the wrong readers.
fn queue_binding_changed(
    sink: &crate::chat_event_sink::EventSink,
    document: &Value,
    revision: &str,
) {
    let label = document["bridge"]["target"]["agent_name"]
        .as_str()
        .unwrap_or_default();
    let channels: Vec<String> = document["bridge"]["channel_ids"]
        .as_array()
        .and_then(|ids| {
            ids.iter()
                .map(|id| id.as_str().map(str::to_owned))
                .collect::<Option<Vec<_>>>()
        })
        .unwrap_or_default();
    sink.record_binding_changed(label, &channels, revision);
}

/// One retained request for the bridge-down watcher (#3059),
/// narrowed at the read: no key, text, target, or raw reason. The
/// closed code is the shared owner-alarm reason kind, or
/// `busy_or_unattempted` under the shared busy rule.
#[derive(Clone, Debug)]
pub(crate) struct BridgeAlertRequest {
    pub phase: RequestPhase,
    pub settled: bool,
    pub admitted_at_millis: u64,
    pub busy: bool,
    pub code: &'static str,
}

/// One bridge for the bridge-down watcher (#3059): config target
/// and channel count, retained request facts, the acknowledgement
/// stamp, and the runner lease. No bindings, so bad bindings
/// cannot hide old work, and no replies, keys, text, tokens, or
/// channel ids.
#[derive(Clone, Debug)]
pub(crate) struct BridgeAlertState {
    pub target: String,
    pub channels: u64,
    pub requests: Vec<BridgeAlertRequest>,
    pub acked_at_millis: Option<u64>,
    pub ack_unreadable: bool,
    pub runner_running: bool,
}

/// Read the bridge at `root` fresh for the watcher (#3059), under
/// one try-locked shared state lock. `Ok(None)` is a busy lock,
/// deferred and never waited on; any other failure is the
/// caller's `state_unreadable`, state written elsewhere or older state
/// included, never a skip. An unreadable silence file is no
/// acknowledgement, said as a fact rather than a failed read.
/// The runner lease is asked after the lock.
pub(crate) fn bridge_alert_state(root: &Path) -> Result<Option<BridgeAlertState>> {
    let state = BridgeState::inspect(root)?;
    let lock = open_existing_private_state_lock(&state.root.join(".state.lock"))?;
    let snapshot = match FileExt::try_lock_shared(&lock) {
        Ok(()) => agent_queue::fsio::HeldLock::new(lock),
        Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(None),
        Err(error) => return Err(ChatRuntimeError::Io(error)),
    };
    let (target, channels, requests, acked_at_millis, ack_unreadable) = {
        let _snapshot = snapshot;
        let config = state.read_grant_configuration_locked()?.config;
        let requests = state
            .request_records()?
            .into_iter()
            .map(|(record, _bytes)| {
                let reason = record
                    .delivery_error
                    .as_deref()
                    .filter(|_| record.phase != RequestPhase::Delivered)
                    .map(without_composer_preview);
                let busy =
                    crate::chat_service::owner_alarm::waiting_on_busy_agent(reason.as_deref());
                BridgeAlertRequest {
                    code: if busy {
                        "busy_or_unattempted"
                    } else {
                        crate::chat_service::owner_alarm::reason_kind(
                            reason.as_deref().unwrap_or_default(),
                            false,
                        )
                    },
                    phase: record.phase,
                    settled: record.settlement.is_some(),
                    admitted_at_millis: record.admitted_at_millis,
                    busy,
                }
            })
            .collect::<Vec<_>>();
        let silence_path = state
            .root
            .join(crate::chat_service::owner_alarm::SILENCE_FILE);
        let present = fs::symlink_metadata(&silence_path).is_ok();
        let silence = state
            .small_document(crate::chat_service::owner_alarm::SILENCE_FILE)
            .and_then(|document| {
                crate::forward_compat::decode::<crate::chat_service::owner_alarm::Silence>(document)
                    .ok()
            })
            .map(|(silence, _)| silence);
        (
            config.agent_name,
            count(config.channel_ids.iter()),
            requests,
            silence
                .as_ref()
                .and_then(|silence| silence.bridge_down_acked_at_millis),
            present && silence.is_none(),
        )
    };
    Ok(Some(BridgeAlertState {
        target,
        channels,
        requests,
        acked_at_millis,
        ack_unreadable,
        runner_running: state.runner_lease_held(),
    }))
}

#[cfg(test)]
mod tests;
