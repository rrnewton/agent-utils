//! The way home for a machine that cannot dial its coordinator.
//!
//! Home opens one `serve` session to the machine (`agent-teams link run
//! ROUTE`, over the route's restricted key) and sends the verb `uplink`.
//! From then on the roles turn: the machine walks its own outbox over
//! that session with the ordinary `accept` and `receipt` verbs, and home
//! answers from its ordinary ledger. Exactly-once, receipts and "ask
//! before resending" are therefore the same code as on every other route.
//!
//! Home trusts nothing the machine says beyond "this came from that
//! machine". [`Gate`] admits three verbs, one peer host and the named
//! teams, caps size and number, writes no ledger entry for anything it
//! refuses, and answers with states only, never with this host's paths.

use crate::jsonfile::{DataError, DataResult};
use crate::ledger::{read_entry, PeerAuth};
use crate::route::{AttemptOutcome, Route};
use crate::timeutil::{now_unix_ms, parse_rfc3339_ms};
use serde_json::{json, Value};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, Read, Write};
use std::path::Path;
use std::rc::Rc;
use std::sync::mpsc::{sync_channel, Receiver, RecvTimeoutError, TryRecvError};
use std::time::{Duration, Instant};

/// Messages one machine may hand over per hour (`uplink.per_hour`).
pub const DEFAULT_PER_HOUR: u64 = 30;
/// Longest message body accepted (`uplink.max_body_bytes`).
pub const DEFAULT_MAX_BODY_BYTES: usize = 16_384;
/// Everything in an envelope beside its body; the header fields are
/// rendered into the coordinator's prompt, so they are bounded too.
const MAX_ENVELOPE_OVERHEAD_BYTES: usize = 4_096;
/// Longest body a route may configure.
const MAX_BODY_BYTES_LIMIT: usize = 65_536;
/// What a machine may send: reports, questions and answers. `hold` and
/// `resume` direct another team's work, whatever an accept rule allows.
pub const KINDS: [&str; 3] = ["info", "request", "reply"];
/// Longest lifetime accepted; an hour is left for unequal clocks.
const MAX_LIFETIME_MS: i64 = (7 * 24 + 1) * 3_600_000;
/// Hand-overs in each [`TRIES_WINDOW_MS`] for each allowed message: a waiting
/// one tries again. The window is short, so a coordinator that comes back
/// has its mail within minutes.
const TRIES_PER_MESSAGE: u64 = 2;
const TRIES_WINDOW_MS: i64 = 5 * 60_000;
/// Requests answered per minute; above it home stops reading for a while.
const FRAMES_PER_MINUTE: usize = 120;
/// How long the machine waits for one answer.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(90);
/// How often the machine looks at its outbox.
const TICK: Duration = Duration::from_millis(500);
/// Full scan even when the outbox directory looks unchanged.
const RESCAN: Duration = Duration::from_secs(60);
/// First and longest wait before an unsettled message is tried again.
const RETRY_FIRST: Duration = Duration::from_secs(5);
const RETRY_MAX: Duration = Duration::from_secs(300);
/// Longest wait between two questions about a message home already has.
/// Short, because `send` counts such messages as unsettled and refuses.
const RECEIPT_MAX: Duration = Duration::from_secs(30);

/// What home accepts over one route's uplink: the route's `uplink` object.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UplinkPolicy {
    /// Teams of this host the machine may write to.
    pub teams: Vec<String>,
    /// Messages per hour from this machine, all senders together.
    pub per_hour: u64,
    /// Longest body.
    pub max_body_bytes: usize,
}

impl UplinkPolicy {
    /// Read the `uplink` object of an ssh route. Absent is no uplink. An
    /// unusable value is an error, never a default: these are limits.
    pub fn from_route(name: &str, raw: &Value) -> DataResult<Option<UplinkPolicy>> {
        let Some(uplink) = raw.get("uplink").filter(|v| !v.is_null()) else {
            return Ok(None);
        };
        let bad = |what: &str| DataError::new("route", format!("route {name:?}: uplink {what}"));
        // The owner's ssh settings may forward an agent or a port, and
        // the machine at the other end is not trusted.
        if raw
            .get("use_user_ssh_config")
            .is_some_and(|value| value != &json!(false))
        {
            return Err(bad("cannot be combined with use_user_ssh_config"));
        }
        let object = uplink.as_object().ok_or_else(|| bad("must be an object"))?;
        if let Some(key) = object.keys().find(|key| {
            !["teams", "per_hour", "max_body_bytes", "comment", "notes"].contains(&key.as_str())
        }) {
            return Err(bad(&format!("has unknown key {key:?}")));
        }
        let teams: Vec<String> = object
            .get("teams")
            .and_then(Value::as_array)
            .map(|list| {
                list.iter()
                    .map(|team| team.as_str().unwrap_or_default().to_string())
                    .collect()
            })
            .unwrap_or_default();
        if teams.is_empty() || !teams.iter().all(|t| crate::model::valid_team_name(t)) {
            return Err(bad("teams must list at least one team of this host"));
        }
        let number = |key: &str, default: u64, max: u64| match object.get(key) {
            None => Ok(default),
            Some(value) => value
                .as_u64()
                .filter(|n| (1..=max).contains(n))
                .ok_or_else(|| bad(&format!("{key} must be 1 to {max}"))),
        };
        Ok(Some(UplinkPolicy {
            teams,
            per_hour: number("per_hour", DEFAULT_PER_HOUR, 1_000)?,
            max_body_bytes: number(
                "max_body_bytes",
                DEFAULT_MAX_BODY_BYTES as u64,
                MAX_BODY_BYTES_LIMIT as u64,
            )? as usize,
        }))
    }

    /// The largest frame home reads. A JSON string can take six bytes for
    /// one body byte (`\u0000`), so a body at its limit always fits.
    fn max_frame_bytes(&self) -> usize {
        self.max_body_bytes * 6 + MAX_ENVELOPE_OVERHEAD_BYTES + 1_024
    }
}

/// Whether a route is either end of an uplink.
pub fn touches(def: &crate::model::RouteDef) -> bool {
    def.driver == "uplink" || def.raw.get("uplink").is_some_and(|v| !v.is_null())
}

/// The longest body the machine may queue: its `uplink` route's own
/// `max_body_bytes`, which setup writes equal to home's limit.
pub fn body_limit(defs: &[&crate::model::RouteDef]) -> usize {
    defs.iter()
        .filter_map(|def| def.raw.get("max_body_bytes").and_then(Value::as_u64))
        .map(|n| n as usize)
        .min()
        .unwrap_or(DEFAULT_MAX_BODY_BYTES)
}

/// Read one `<verb>\n<len>\n<payload>` frame, holding at most `max` bytes.
/// `Ok(None)` is a clean end; an error ends the session.
pub fn read_frame_bounded(
    reader: &mut impl BufRead,
    max: usize,
) -> std::io::Result<Option<(String, Value)>> {
    let invalid = |what: &str| std::io::Error::new(std::io::ErrorKind::InvalidData, what);
    let Some(verb) = read_line_bounded(reader, 32)? else {
        return Ok(None);
    };
    let length = read_line_bounded(reader, 16)?.ok_or_else(|| invalid("frame has no length"))?;
    let length: usize = length
        .parse()
        .map_err(|_| invalid("frame length is not a number"))?;
    if length > max {
        return Err(invalid("frame over the size limit"));
    }
    let mut payload = vec![0u8; length];
    reader.read_exact(&mut payload)?;
    let payload =
        serde_json::from_slice(&payload).map_err(|_| invalid("frame payload is not JSON"))?;
    Ok(Some((verb, payload)))
}

/// One line of at most `max` bytes, without its newline.
pub(crate) fn read_line_bounded(
    reader: &mut impl BufRead,
    max: usize,
) -> std::io::Result<Option<String>> {
    let mut bytes = Vec::new();
    let read = reader
        .by_ref()
        .take(max as u64 + 1)
        .read_until(b'\n', &mut bytes)?;
    if read == 0 {
        return Ok(None);
    }
    if bytes.pop() != Some(b'\n') {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "line is cut off or over the size limit",
        ));
    }
    String::from_utf8(bytes)
        .map(|text| Some(text.trim_end().to_string()))
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidData, "line is not UTF-8"))
}

/// Home's side of the door: what one machine may ask for.
pub struct Gate<'a> {
    /// This host's agent-teams state.
    pub state: &'a Path,
    /// This host's key.
    pub this_host: &'a str,
    /// The machine at the other end, as this host's own route names it.
    pub peer: &'a str,
    /// Teams this host's own `teams.json` places on that machine. No other
    /// team name is believed from it.
    pub senders: &'a [String],
    /// Its limits.
    pub policy: &'a UplinkPolicy,
}

impl Gate<'_> {
    fn via(&self) -> String {
        format!("uplink:{}", self.peer)
    }

    /// Answer one request of the machine.
    pub fn answer(&self, verb: &str, payload: &Value) -> Value {
        match verb {
            "ping" => json!({"outcome": "pong", "protocol": 1}),
            "accept" => self.accept(payload),
            "receipt" => self.receipt(payload),
            _ => refused("this verb is not offered on an uplink"),
        }
    }

    /// Whether ledger entry `entry` is this machine's own message, over
    /// whatever route its first copy came.
    fn owns(&self, entry: &Value) -> bool {
        entry["via"].as_str() == Some(self.via().as_str())
            || entry["envelope"]["from"]["host"].as_str() == Some(self.peer)
    }

    fn receipt(&self, payload: &Value) -> Value {
        let team = payload["team"].as_str().unwrap_or_default();
        let id = payload["id"].as_str().unwrap_or_default();
        let unknown = json!({"known": false, "id": id, "state": "unknown"});
        if !self.policy.teams.iter().any(|t| t == team)
            || !crate::envelope::peer_id_is_renderable(id)
            || !read_entry(self.state, team, id).is_some_and(|entry| self.owns(&entry))
        {
            return unknown;
        }
        let _ = crate::ledger::reconcile_queue_delivery(self.state, team, id);
        let receipt = crate::ledger::receipt(self.state, team, id);
        // States only: a receipt may also carry why this host holds it.
        json!({"known": receipt["known"], "id": id, "state": receipt["state"]})
    }

    fn accept(&self, envelope: &Value) -> Value {
        let id = envelope["id"].as_str().unwrap_or_default();
        let team = envelope["to"]["team"].as_str().unwrap_or_default();
        if !crate::envelope::peer_id_is_renderable(id) {
            return refused("the message ID is malformed");
        }
        if !self.policy.teams.iter().any(|t| t == team)
            || envelope["to"]["host"].as_str() != Some(self.this_host)
        {
            return refused("an uplink reaches only its coordinator's team on this host");
        }
        if envelope["from"]["host"].as_str() != Some(self.peer) {
            return refused("the message claims another machine as its origin");
        }
        let sender = crate::envelope::envelope_sender(envelope);
        // The machine's watcher speaks for one of these teams, and says which.
        let team_there = if sender == WATCHER {
            envelope["reply_to"]["team"].as_str().unwrap_or_default()
        } else {
            &sender
        };
        if !self.senders.iter().any(|known| known == team_there) {
            return refused("this host's teams file has no such team on that machine");
        }
        if envelope.get("relay_trace").is_some_and(|trace| {
            !(trace.is_null() || trace.as_array().is_some_and(|list| list.is_empty()))
        }) {
            return refused("an uplink carries only the machine's own messages");
        }
        let now_ms = now_unix_ms();
        if let Err(why) = check_content(envelope, self.policy.max_body_bytes, now_ms) {
            return refused(&why);
        }
        // The ID is a digest over the sender, its host and its key, so this
        // machine cannot take one that belongs to the same team elsewhere.
        let expected = crate::envelope::message_id_with_agents(
            &sender,
            self.peer,
            &format!("{team}@{}", self.this_host),
            envelope["key"].as_str().unwrap_or_default(),
            crate::envelope::from_agent(envelope),
            None,
        );
        if id != expected {
            return refused("the message ID does not belong to this message");
        }
        // Policy before the ledger, which records every refusal it makes:
        // a machine must not be able to fill this host's state with them.
        let kind = envelope["kind"].as_str().unwrap_or("info");
        let accepted = crate::proof::load_declarations(self.state).is_ok_and(|declarations| {
            declarations
                .iter()
                .any(|(name, _, d)| name == team && d.accepts(&sender, self.peer, kind))
        });
        if !accepted {
            return refused("the receiving team does not accept this sender or kind");
        }
        let recorded = match read_entry(self.state, team, id) {
            Some(entry) if !self.owns(&entry) => {
                return refused("this message ID belongs to another machine");
            }
            Some(entry) if crate::ledger::entry_state(&entry) != "claimed" => {
                if entry["body_sha256"] != envelope["body_sha256"] {
                    return refused("this message ID was used for another text");
                }
                // Accepted but perhaps not queued: the receiver's own
                // hand-over looks again, as often as the tries allow.
                if crate::ledger::entry_state(&entry) != "accepted" || !self.may_try(now_ms) {
                    return json!({"outcome": "known", "state": entry["state"], "detail": ""});
                }
                true
            }
            _ => false,
        };
        if !recorded && !self.within_rate(team, &sender, id, now_ms) {
            return json!({
                "outcome": "undeliverable", "state": "deferred",
                "detail": format!(
                    "paced: at most {} messages an hour from {}; it stays in the outbox and is tried again",
                    self.policy.per_hour, self.peer
                ),
            });
        }
        // The machine chose this word and a person reads it: a word only.
        let proof = envelope["from"]["proof"]
            .as_str()
            .filter(|word| {
                word.len() <= 32 && word.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            })
            .unwrap_or("unnamed");
        let author = if sender == WATCHER {
            "automatic report of the watcher"
        } else {
            "report from an agent"
        };
        let note = format!(
            "{author} on machine {}, not from the owner or a user; sender proved there ({proof})",
            self.peer
        );
        let answer = crate::serve::accept_arrival(
            self.state,
            self.this_host,
            self.peer,
            // Never `Key`: only that could carry a third host's mail.
            PeerAuth::Asserted,
            envelope,
            &self.via(),
            &note,
        )
        .unwrap_or_else(|error| {
            crate::sender::log_event(
                self.state,
                &json!({"event": "uplink", "outcome": "error", "id": id, "peer": self.peer, "reason": error.to_string()}),
            );
            json!({"outcome": "error"})
        });
        let detail = match answer["outcome"].as_str() {
            Some("undeliverable") => "the receiving team cannot take it now",
            Some("route-refused") => "the receiving host refused this route",
            Some("error") => "the receiving host could not process it",
            _ => "",
        };
        json!({"outcome": answer["outcome"], "state": answer["state"], "detail": detail})
    }

    /// This machine's counters: the IDs of the last hour, the hand-overs
    /// left in the current window, and when the last notice was written.
    fn usage(&self, now_ms: i64) -> Usage {
        let raw: Value = std::fs::read_to_string(self.usage_path())
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or(Value::Null);
        let within = |at: &Value, window: i64| {
            at.as_i64()
                .filter(|at| (now_ms - window..=now_ms).contains(at))
        };
        let mut recent = raw["recent"].as_object().cloned().unwrap_or_default();
        recent.retain(|_, at| within(at, 3_600_000).is_some());
        let window = within(&raw["tries_since"], TRIES_WINDOW_MS);
        Usage {
            recent,
            tries: window.map_or(0, |_| raw["tries"].as_u64().unwrap_or(0)),
            tries_since: window.unwrap_or(now_ms),
            noted: within(&raw["noted"], 3_600_000),
        }
    }

    fn usage_path(&self) -> std::path::PathBuf {
        self.state
            .join("uplinks")
            .join(format!("{}.json", self.peer))
    }

    /// What cannot be counted is not handed over.
    fn save(&self, usage: &Usage) -> bool {
        let text = json!({"recent": usage.recent, "tries": usage.tries,
            "tries_since": usage.tries_since, "noted": usage.noted})
        .to_string();
        crate::machine::write_file(&self.usage_path(), text.as_bytes(), 0o600).is_ok()
    }

    fn tries_left(&self, usage: &Usage) -> bool {
        usage.tries < self.policy.per_hour.saturating_mul(TRIES_PER_MESSAGE)
    }

    /// Count one more hand-over of a message already recorded.
    fn may_try(&self, now_ms: i64) -> bool {
        let mut usage = self.usage(now_ms);
        let left = self.tries_left(&usage);
        usage.tries += 1;
        left && self.save(&usage)
    }

    /// Whether message `id` may be handed over now. Every ID handed over is
    /// written down first, delivered or not, so neither an unavailable
    /// coordinator nor a new session lifts the limit.
    fn within_rate(&self, team: &str, sender: &str, id: &str, now_ms: i64) -> bool {
        let mut usage = self.usage(now_ms);
        let known = usage.recent.contains_key(id);
        let room = known || (usage.recent.len() as u64) < self.policy.per_hour;
        if room && self.tries_left(&usage) {
            usage.tries += 1;
            if !known {
                usage.recent.insert(id.to_string(), json!(now_ms));
            }
            return self.save(&usage);
        }
        if usage.noted.is_none() {
            usage.noted = Some(now_ms);
            // The notice itself comes once a day for each sender.
            crate::ledger::note_rate_paced(
                self.state,
                team,
                &format!("{sender}@{}", self.peer),
                id,
                &format!(
                    "paced: machine {} is over its limits ({} new messages an hour, {} hand-overs in 5 minutes); it keeps the rest and tries again",
                    self.peer,
                    self.policy.per_hour,
                    self.policy.per_hour.saturating_mul(TRIES_PER_MESSAGE)
                ),
                now_ms,
            );
            self.save(&usage);
        }
        false
    }
}

/// See [`Gate::usage`]; times are Unix milliseconds.
struct Usage {
    recent: serde_json::Map<String, Value>,
    tries: u64,
    tries_since: i64,
    noted: Option<i64>,
}

/// Everything home asks of a message's content. `send` on the machine asks
/// the same first, so nothing is queued that home would refuse for good.
pub fn check_content(envelope: &Value, max_body_bytes: usize, now_ms: i64) -> Result<(), String> {
    if crate::envelope::to_agent(envelope).is_some() {
        return Err("an uplink reaches the coordinator only, not a named agent".to_string());
    }
    plain_header(envelope)?;
    let Some(body) = envelope["body"].as_str() else {
        return Err("the body is not text".to_string());
    };
    if body.len() > max_body_bytes {
        return Err(format!(
            "the body has {} bytes, the limit is {max_body_bytes}; send a shorter text that points at a file or commit",
            body.len()
        ));
    }
    let mut header = envelope.clone();
    header["body"] = json!("");
    if header.to_string().len() > MAX_ENVELOPE_OVERHEAD_BYTES {
        return Err("the message header is too long".to_string());
    }
    match envelope["not_after"].as_str().and_then(parse_rfc3339_ms) {
        None => Err("the message has no usable not_after".to_string()),
        Some(not_after) if past_replay_horizon(not_after, now_ms) => {
            Err("the message is more than 30 days past its not_after".to_string())
        }
        Some(not_after) if not_after > now_ms + MAX_LIFETIME_MS => {
            Err("the message lives longer than 7 days".to_string())
        }
        Some(_) => Ok(()),
    }
}

/// Check every field the machine controls that a reader sees or that steers
/// an answer. Words only, so none can read as a further field.
fn plain_header(envelope: &Value) -> Result<(), &'static str> {
    let word = |value: &Value, max: usize| {
        value.as_str().is_some_and(|text| {
            (1..=max).contains(&text.len())
                && text
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        })
    };
    let from = &envelope["from"];
    let reply_to = &envelope["reply_to"];
    if !envelope["kind"]
        .as_str()
        .is_some_and(|kind| KINDS.contains(&kind))
    {
        return Err("a machine may send info, request and reply only");
    }
    if !envelope["topic"].is_null() && !word(&envelope["topic"], 64) {
        return Err("a topic is one word of letters, digits, '.', '_' and '-', at most 64");
    }
    if !envelope["not_after"].as_str().is_some_and(|text| {
        text.len() <= 40
            && text
                .bytes()
                .all(|b| b.is_ascii_digit() || b"TZ:.+-".contains(&b))
    }) {
        return Err("the message has no usable not_after");
    }
    let named = !from["agent"].is_null();
    let role = if named { "team-speaker" } else { "coordinator" };
    if (named && !word(&from["agent"], 64)) || from["role"].as_str() != Some(role) {
        return Err("the message names its agent in an unusual way");
    }
    // `reply` goes where this says: back to the sender, nowhere else. The
    // watcher has no inbox; its team there answers for it.
    let watcher = crate::envelope::envelope_sender(envelope) == WATCHER;
    if watcher && !word(&reply_to["team"], 64) {
        return Err("the watcher names no team to answer to");
    }
    // It only reports, also where a rule for the home's own watcher allows more.
    if watcher && envelope["kind"] != "info" {
        return Err("the watcher of a machine may send only info");
    }
    if (!watcher && reply_to["team"] != from["team"])
        || reply_to["host"] != from["host"]
        || reply_to["agent"] != from["agent"]
    {
        return Err("a reply to this message would not go back to its sender");
    }
    let link = &reply_to["in_reply_to"];
    if !link.is_null()
        && !link
            .as_str()
            .is_some_and(crate::envelope::peer_id_is_renderable)
    {
        return Err("the message answers an unusable message ID");
    }
    Ok(())
}

/// The one service whose mail an uplink carries: `agentctl watch-agents
/// --notify-team` on the machine.
pub const WATCHER: &str = "service:agentctl-watch";

fn refused(detail: &str) -> Value {
    json!({"outcome": "refused", "state": "refused", "detail": detail})
}

fn past_replay_horizon(not_after_ms: i64, now_ms: i64) -> bool {
    now_ms >= not_after_ms.saturating_add(crate::ledger::REPLAY_HORIZON_MS)
}

/// Turn a fresh `serve` session into an uplink: read its banner, ask, and
/// return the machine's greeting. Every read is bounded.
pub fn greet(
    reader: &mut impl BufRead,
    writer: &mut impl Write,
    request: &Value,
) -> Result<Value, String> {
    let line = |reader: &mut _, what: &str| match read_line_bounded(reader, 1_024) {
        Ok(Some(line)) => Ok(line),
        Ok(None) => Err(format!("the session closed before its {what}")),
        Err(error) => Err(format!("unreadable {what}: {error}")),
    };
    if !line(reader, "banner")?.starts_with("agent-teams-serve/1 ready ") {
        return Err("no agent-teams banner".to_string());
    }
    let text = request.to_string();
    write!(writer, "uplink\n{}\n{text}", text.len())
        .and_then(|()| writer.flush())
        .map_err(|error| format!("could not ask for the uplink: {error}"))?;
    let answer: Value = serde_json::from_str(&line(reader, "greeting")?)
        .map_err(|_| "the greeting is not JSON".to_string())?;
    if answer["outcome"].as_str() == Some("uplink") && answer["protocol"].as_u64() == Some(1) {
        return Ok(answer);
    }
    Err(format!(
        "the machine refused: {}",
        answer["detail"].as_str().unwrap_or("no reason given")
    ))
}

/// Why a session at home ended.
#[derive(Debug, PartialEq, Eq)]
pub enum SessionEnd {
    /// The machine closed it, or ssh did.
    Closed,
    /// Nothing was heard for the idle limit.
    Silent,
    /// The machine broke the protocol.
    Protocol(String),
    /// This side was asked to stop.
    Stopped,
}

/// Answer the machine's requests until the session ends. `alive` runs
/// after each answered request, `stop` is asked about once a second.
pub fn answer_session(
    gate: &Gate<'_>,
    mut reader: impl BufRead + Send + 'static,
    writer: &mut impl Write,
    idle: Duration,
    mut alive: impl FnMut(),
    mut stop: impl FnMut() -> bool,
) -> SessionEnd {
    // A rendezvous channel: the reader holds one frame, never a backlog.
    let (sender, frames) = sync_channel(0);
    let max = gate.policy.max_frame_bytes();
    std::thread::spawn(move || loop {
        let frame = read_frame_bounded(&mut reader, max);
        let last = !matches!(frame, Ok(Some(_)));
        if sender.send(frame).is_err() || last {
            return;
        }
    });
    let mut heard = Instant::now();
    let mut answered: VecDeque<Instant> = VecDeque::new();
    loop {
        if stop() {
            return SessionEnd::Stopped;
        }
        while answered
            .front()
            .is_some_and(|at| at.elapsed() >= Duration::from_secs(60))
        {
            answered.pop_front();
        }
        if answered.len() >= FRAMES_PER_MINUTE {
            // Not reading is the brake; the machine waits for its answer.
            std::thread::sleep(Duration::from_secs(1));
            heard = Instant::now();
            continue;
        }
        match frames.recv_timeout(Duration::from_secs(1)) {
            Ok(Ok(Some((verb, payload)))) => {
                heard = Instant::now();
                answered.push_back(heard);
                let answer = gate.answer(&verb, &payload);
                if writeln!(writer, "{answer}")
                    .and_then(|()| writer.flush())
                    .is_err()
                {
                    return SessionEnd::Closed;
                }
                alive();
            }
            Ok(Ok(None)) | Err(RecvTimeoutError::Disconnected) => return SessionEnd::Closed,
            Ok(Err(error)) if error.kind() == std::io::ErrorKind::InvalidData => {
                return SessionEnd::Protocol(error.to_string());
            }
            Ok(Err(_)) => return SessionEnd::Closed,
            Err(RecvTimeoutError::Timeout) if heard.elapsed() >= idle => {
                return SessionEnd::Silent;
            }
            Err(RecvTimeoutError::Timeout) => {}
        }
    }
}

/// The machine's end of an open session.
struct Session<W: Write> {
    out: RefCell<W>,
    answers: Receiver<String>,
    closed: Cell<bool>,
}

impl<W: Write> Session<W> {
    /// Whether home closed the session, or said something nobody asked.
    fn ended(&self) -> bool {
        if !matches!(self.answers.try_recv(), Err(TryRecvError::Empty)) {
            self.closed.set(true);
        }
        self.closed.get()
    }

    fn ask(&self, verb: &str, payload: &Value) -> AttemptOutcome {
        if self.ended() {
            return AttemptOutcome::NotDelivered("the uplink session has ended".to_string());
        }
        let text = payload.to_string();
        let sent = {
            let mut out = self.out.borrow_mut();
            write!(out, "{verb}\n{}\n{text}", text.len()).and_then(|()| out.flush())
        };
        if sent.is_err() {
            self.closed.set(true);
            return AttemptOutcome::Ambiguous("the uplink broke while sending".to_string());
        }
        let answer = self
            .answers
            .recv_timeout(ANSWER_TIMEOUT)
            .ok()
            .and_then(|line| serde_json::from_str::<Value>(&line).ok());
        match answer {
            Some(answer) => AttemptOutcome::Answered(answer),
            None => {
                // A late answer would be read as the next request's, so a
                // missing or unreadable one ends the session.
                self.closed.set(true);
                AttemptOutcome::Ambiguous("no usable answer over the uplink".to_string())
            }
        }
    }
}

/// An open session as a route the ordinary walk can use.
struct SessionRoute<W: Write> {
    name: String,
    session: Rc<Session<W>>,
}

impl<W: Write> Route for SessionRoute<W> {
    fn name(&self) -> &str {
        &self.name
    }
    fn skip_reason(&self, _envelope_bytes: usize) -> Option<String> {
        self.session
            .closed
            .get()
            .then(|| "the uplink session has ended".to_string())
    }
    fn run_verb(&self, verb: &str, payload: &Value) -> AttemptOutcome {
        self.session.ask(verb, payload)
    }
}

/// The placeholder route a `send` or `pump` on the machine meets: nothing
/// can be sent now, the message waits for home to open the session.
pub struct WaitingRoute {
    /// Route name.
    pub name: String,
    /// The host that collects.
    pub home: String,
}

impl Route for WaitingRoute {
    fn name(&self) -> &str {
        &self.name
    }
    fn skip_reason(&self, _envelope_bytes: usize) -> Option<String> {
        Some(format!("waits for {} to collect it", self.home))
    }
    fn run_verb(&self, _verb: &str, _payload: &Value) -> AttemptOutcome {
        AttemptOutcome::NotDelivered(format!("waits for {} to collect it", self.home))
    }
}

/// When an unsettled message is tried or asked about again.
struct Retry {
    at: Instant,
    wait: Duration,
}

/// Run the machine's side: send what waits for `home`, ask for receipts
/// and ping, until the session ends.
pub fn send_waiting<W: Write + 'static>(
    state: &Path,
    home: &str,
    mut reader: impl BufRead + Send + 'static,
    out: W,
    ping: Duration,
) -> DataResult<()> {
    let (sender, answers) = sync_channel(1);
    std::thread::spawn(move || {
        while let Ok(Some(line)) = read_line_bounded(&mut reader, MAX_BODY_BYTES_LIMIT) {
            if sender.send(line).is_err() {
                return;
            }
        }
    });
    let session = Rc::new(Session {
        out: RefCell::new(out),
        answers,
        closed: Cell::new(false),
    });
    let routes: Vec<Box<dyn Route>> = vec![Box::new(SessionRoute {
        name: format!("uplink:{home}"),
        session: Rc::clone(&session),
    })];
    let dir = crate::sender::outbox_dir(state);
    std::fs::create_dir_all(&dir)?;
    let mut seen = None;
    let mut scanned = Instant::now();
    let mut pinged = Instant::now();
    let mut retries: HashMap<String, Retry> = HashMap::new();
    while !session.ended() {
        // Read before the scan: a message written during it changes the
        // directory again and is seen on the next tick.
        let changed = std::fs::metadata(&dir).and_then(|m| m.modified()).ok();
        let due = retries.values().any(|retry| retry.at <= Instant::now());
        if (changed != seen || due || scanned.elapsed() >= RESCAN)
            && scan(state, home, &routes, &mut retries)?
        {
            seen = changed;
            scanned = Instant::now();
        }
        if pinged.elapsed() >= ping {
            pinged = Instant::now();
            session.ask("ping", &json!({}));
        }
        std::thread::sleep(TICK);
    }
    Ok(())
}

/// Offer every message for `home` that is due, oldest first. `false` when
/// a `pump` holds the outbox; the caller comes back.
fn scan(
    state: &Path,
    home: &str,
    routes: &[Box<dyn Route>],
    retries: &mut HashMap<String, Retry>,
) -> DataResult<bool> {
    let lock_file = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(state.join("pump.lock"))?;
    if fs2::FileExt::try_lock_exclusive(&lock_file).is_err() {
        return Ok(false);
    }
    let _lock = agent_queue::fsio::HeldLock::new(lock_file);
    let mut waiting: Vec<Value> = std::fs::read_dir(crate::sender::outbox_dir(state))?
        .flatten()
        .filter(|file| crate::ledger::is_entry_file_name(&file.file_name().to_string_lossy()))
        .filter_map(|file| std::fs::read_to_string(file.path()).ok())
        .filter_map(|text| serde_json::from_str::<Value>(&text).ok())
        .filter(|entry| {
            entry["envelope"]["to"]["host"].as_str() == Some(home)
                && !crate::sender::is_terminal(entry["state"].as_str().unwrap_or("deferred"))
        })
        .collect();
    waiting.sort_by_key(|entry| entry["envelope"]["from"]["seq"].as_i64().unwrap_or(0));
    let ids: Vec<String> = waiting.iter().map(entry_id).collect();
    retries.retain(|id, _| ids.contains(id));
    let now_ms = now_unix_ms();
    for (mut entry, id) in waiting.into_iter().zip(ids) {
        if retries
            .get(&id)
            .is_some_and(|retry| retry.at > Instant::now())
        {
            continue;
        }
        // Home cannot tell a replay from first mail after the horizon, so
        // such a message stays here; the overdue notice named it long ago.
        let expired = entry["envelope"]["not_after"]
            .as_str()
            .and_then(parse_rfc3339_ms)
            .is_none_or(|not_after| past_replay_horizon(not_after, now_ms));
        if expired {
            continue;
        }
        if routes[0].skip_reason(0).is_some() {
            break;
        }
        settle(state, home, &mut entry, &id, routes)?;
        if crate::sender::is_terminal(entry["state"].as_str().unwrap_or_default()) {
            retries.remove(&id);
            continue;
        }
        let longest = if entry["state"].as_str().is_some_and(asks_receipt) {
            RECEIPT_MAX
        } else {
            RETRY_MAX
        };
        let wait = retries
            .get(&id)
            .map_or(RETRY_FIRST, |retry| (retry.wait * 2).min(longest));
        retries.insert(
            id,
            Retry {
                at: Instant::now() + wait,
                wait,
            },
        );
    }
    Ok(true)
}

/// Whether home has a message in this state, so only its receipt is open.
fn asks_receipt(state: &str) -> bool {
    !matches!(
        state,
        "deferred" | "ambiguous" | "undeliverable" | "in-custody"
    )
}

fn entry_id(entry: &Value) -> String {
    entry["envelope"]["id"]
        .as_str()
        .unwrap_or_default()
        .to_string()
}

/// One step for one message: a receipt when home already has it, else the
/// ordinary walk over the open session.
fn settle(
    state: &Path,
    home: &str,
    entry: &mut Value,
    id: &str,
    routes: &[Box<dyn Route>],
) -> DataResult<()> {
    let team = entry["envelope"]["to"]["team"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    let before = entry["state"].as_str().unwrap_or("deferred").to_string();
    if asks_receipt(&before) {
        let answer = crate::sender::query_recipient_state(entry, routes, &team);
        let Some(answer) = answer.filter(|answer| answer["known"].as_bool() == Some(true)) else {
            return Ok(());
        };
        let reported = answer["state"].as_str().unwrap_or("accepted").to_string();
        if reported != before {
            entry["state"] = json!(crate::sender::map_receiver_state(&reported));
            crate::sender::record_delivery_outcome(state, entry, &reported);
            crate::jsonfile::write_json_atomic(&crate::sender::outbox_path(state, id), entry)?;
        }
        return Ok(());
    }
    let contact = crate::model::Entry {
        host: home.to_string(),
        coordinator: None,
        contacts: vec![crate::model::Contact::Host],
        routes: None,
    };
    let host = crate::model::Host {
        name: home.to_string(),
        routes: Vec::new(),
        agent_teams: None,
        services: Default::default(),
    };
    let result = crate::sender::walk(state, entry, &contact, &host, routes, &[])?;
    crate::sender::log_event(
        state,
        &json!({"event": "uplink", "id": id, "home": home, "state": result.state}),
    );
    if crate::sender::is_terminal(&result.state) {
        crate::sender::record_delivery_outcome(state, entry, &result.state);
        crate::jsonfile::write_json_atomic(&crate::sender::outbox_path(state, id), entry)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_are_bounded_before_they_are_held() {
        let read = |bytes: &[u8], max| read_frame_bounded(&mut &bytes[..], max);
        let (verb, payload) = read(b"ping\n2\n{}", 2).expect("frame").expect("some");
        assert_eq!((verb.as_str(), payload), ("ping", json!({})));
        assert!(read(b"", 2).expect("clean end").is_none());
        assert!(read(b"ping\n3\n{ }", 2).is_err(), "over the limit");
        assert!(read(b"ping\n999999999999\n", 2).is_err());
        assert!(read(b"ping\n-1\n", 2).is_err());
        assert!(read(b"ping\n2\n{", 2).is_err(), "cut off");
        assert!(read(b"ping\n2\nxx", 2).is_err(), "not JSON");
        assert!(read(&[b'a'; 4096], 2).is_err(), "endless verb line");
    }

    #[test]
    fn a_policy_never_falls_back_to_a_default_for_a_bad_value() {
        let policy = |raw: Value| UplinkPolicy::from_route("r", &raw);
        assert_eq!(policy(json!({})).expect("none"), None);
        let default = policy(json!({"uplink": {"teams": ["home"]}}))
            .expect("policy")
            .expect("some");
        assert_eq!(default.per_hour, DEFAULT_PER_HOUR);
        assert_eq!(default.max_body_bytes, DEFAULT_MAX_BODY_BYTES);
        for bad in [
            json!(true),
            json!({}),
            json!({"teams": []}),
            json!({"teams": ["a/b"]}),
            json!({"teams": [1]}),
            json!({"teams": ["home"], "per_hour": 0}),
            json!({"teams": ["home"], "per_hour": "30"}),
            json!({"teams": ["home"], "max_body_bytes": 10_000_000}),
            json!({"teams": ["home"], "per_hours": 3}),
        ] {
            assert!(policy(json!({"uplink": bad})).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_body_at_the_limit_fits_the_frame_however_it_is_escaped() {
        let policy = UplinkPolicy {
            teams: vec!["home".to_string()],
            per_hour: 1,
            max_body_bytes: 1_000,
        };
        let body = "\u{1}".repeat(1_000);
        assert!(json!(body).to_string().len() < policy.max_frame_bytes());
    }
}
