//! `agentctl turnover NAME` for headless agents (#686 agent-turnover): ask the agent for one
//! self-contained handoff, then continue the same agent in a fresh harness session that reads
//! that handoff first.
//!
//! The record, its token, its queue and its name stay; only the session changes. Messages sent
//! meanwhile are never refused: they wait in the queue and reach the new session after the
//! handoff. The journal `REGISTRY/.lineage/<name>/turnover.json` names the phase, and rerunning
//! the command continues from it:
//!
//! - `asking`: the handoff request, whose queue identifier the journal recorded before it was
//!   queued, is queued or repaired; the command waits until the handoff file ends with the
//!   request's nonce line and the agent is idle. Without an answer in time it stops and changes
//!   nothing (exit 75); rerun to wait again, `--no-ask` or `--handoff-file` to cancel that
//!   request and replace its handoff, or `--abort` to cancel it and abandon the turnover.
//! - `captured`: the handoff is recorded with its digest and a new session ID is chosen, once
//!   the file as it then stands has a body, the agent's closing nonce where its kind needs one,
//!   and text this build can read whole.
//! - `switching`: the takeover mark (`headless.takeover`, state `turnover`) goes in first, so no
//!   supervisor can start a wrapper on the old session, even one of an older build; the wrapper
//!   stops at a turn boundary; once no process writes the old session, the record switches to
//!   the new one and the mark stays. The lineage gets `ended` (turned-over) and a `generation`
//!   with relation `turnover` and the handoff.
//! - `feeding`: the handoff prompt is queued as urgent under that mark, so no supervisor can
//!   drain waiting messages into the fresh session first (an urgent item queued earlier still
//!   goes before it). The mark goes only once the prompt is pending, in flight or processed
//!   and `starting` is durable; a cancelled or failed prompt is refused with the journal intact.
//! - `starting`: the wrapper starts again (its systemd unit when it had one), a running wrapper
//!   is accepted only on the new session, and the journal is removed.
//!
//! `--abort` is allowed until the wrapper is asked to stop; after that, recovery only goes
//! forward.
//!
//! State a turnover did not write is not acted on (#3041
//! headless-turnover-state-failures). A kept old name resolves to the canonical record first,
//! one private per-agent try-lock serialises the whole command (a concurrent turnover, abort
//! included, is refused by name; no other path takes it, and a try is not a wait, so holding it
//! across the lifecycle and queue locks inverts no order), a journal an older build left under
//! a kept old name is proved and moved to the canonical path under that lock (two journals of
//! one record are refused by name), and the journal is one checked shape per phase, an older
//! build's honest shapes included: its name, token, sessions, nonce, kind, time, digest, queue
//! identifiers, unit and handoff suffix are proved, the handoff derived under the current
//! registry, and unknown keys kept. Queue items are read with the queue's bounded settled
//! looks, so a wrapper draining the request or the prompt is not damage, and a standing prompt
//! is proved whole against the handoff. A paused record, a session other than the phase's old
//! or new one, a foreign mark, and a
//! handoff that is missing, changed, oversize, not text or not the digest recorded are refused
//! before the effect they would have driven. Messages delivered while the agent is still
//! writing its handoff, a rename during an unfenced `asking`, and a same-account replacement
//! between checks remain separate problems; this file does not claim to fence them.

use serde_json::Map;
use sha2::{Digest, Sha256};

use super::takeover::{now_seconds, systemd_unit, TAKEOVER_SCHEMA};
use super::*;

/// Schema of the turnover journal.
const JOURNAL_SCHEMA: &str = "agentctl-turnover/v1";
/// The takeover mark's `state` during a turnover.
const MARK_STATE: &str = "turnover";
/// Longest handoff passed inline; a longer one is passed by its path.
const INLINE_HANDOFF_BYTES: usize = 48 * 1024;
/// How many of the last assistant messages a mechanical handoff quotes.
const MECHANICAL_MESSAGES: usize = 5;
/// Most bytes one journal may hold: a phase, a few identifiers and a path,
/// with headroom for unknown v1 keys. A writer refuses an encoded journal
/// past it, so it never writes one its reader refuses.
const JOURNAL_BYTES: u64 = 64 * 1024;
/// Most bytes one handoff may hold. An agent's handoff is prose for one
/// successor; past this it is refused by name rather than read whole into
/// memory or queued.
const HANDOFF_BYTES: u64 = 4 * 1024 * 1024;
/// How long one mechanical Git call may run.
const GIT_TIMEOUT: Duration = Duration::from_secs(15);
/// Bytes of one Git call's output a mechanical handoff quotes; the rest is
/// named as truncated. The subprocess itself is captured under
/// `client::bounded_output`'s own byte bound.
const GIT_QUOTED_BYTES: usize = 32 * 1024;

/// Options of `agentctl turnover`.
#[derive(Clone, Debug)]
pub struct TurnoverOptions {
    /// How long to wait for the agent's handoff.
    pub handoff_timeout: Duration,
    /// How long to wait for a running turn to end before the wrapper stops.
    pub wait: Duration,
    /// Deliver the handoff request mid-turn as a headless send whose urgent
    /// flag is set, so it waits at urgent lock rank (#2834), and interrupt a
    /// running turn before the stop.
    pub interrupt: bool,
    /// Use this file as the handoff instead of asking the agent.
    pub handoff_file: Option<PathBuf>,
    /// Do not ask: write a mechanical handoff from the agent's records.
    pub no_ask: bool,
    /// Abandon a turnover that has not stopped the wrapper yet.
    pub abort: bool,
}

fn header() -> String {
    crate::sender_header::render(
        &crate::sender_header::Sender::Other("agentctl-turnover".to_owned()),
        crate::sender_header::ROUTE,
    )
}

fn nonce_line(nonce: &str) -> String {
    format!("<!-- agentctl-turnover {nonce} -->")
}

/// The queue identifier of the handoff request `nonce` names, recorded in
/// the journal before anything is queued (#3041), so a crash or a refused
/// send leaves a request a rerun can repair and an abort can cancel.
fn request_id(nonce: &str) -> String {
    format!("turnover-request-{nonce}")
}

/// The queue identifier of the handoff prompt `nonce` names.
fn prompt_id(nonce: &str) -> String {
    format!("turnover-{nonce}")
}

/// The request that asks the agent for its handoff (the owner's template, 2026-10-29).
fn handoff_request(name: &str, path: &Path, nonce: &str) -> String {
    format!(
        "{}\nThis session of {name} is being replaced by a fresh session that continues your work under the same name. Write ONE self-contained handoff for your successor to this file:\n\n{}\n\nYour successor sees only this handoff and the messages still waiting for you. It does not see your original brief or this conversation, so spell everything out rather than referring to it. Cover:\n\n1. Purpose: what this lane is for now, as it stands today. It may have changed since your brief.\n2. State of the work: what is done (commits, branches, landed work, with their identifiers), what is in progress and where, what comes next, and open questions or blockers.\n3. Standing rules: every rule you work under, written out in full: the slot protocol, the gate and landing rules, how and to whom you report, and every constraint or decision you were given along the way.\n4. Open requests: anything you still owe someone (a reply, a report), and how to deliver it.\n\nWrite the whole file, and make its last line exactly:\n\n{}\n\nThen end your turn without starting other work.",
        header(),
        path.display(),
        nonce_line(nonce)
    )
}

/// The new session's first prompt: the orientation a fresh
/// conversation gets (owner 358), then the handoff, or its path and
/// digest when it is long, so a file changed after feeding does not
/// read as the handoff the digest recorded. The sender header stays
/// first, because that header and the prompt's identifier are what
/// make it non-batchable.
fn handoff_prompt(
    name: &str,
    orientation: &str,
    old_session: &str,
    handoff: &str,
    path: &Path,
    digest: &str,
) -> String {
    prompt_text(
        name,
        Some(orientation),
        old_session,
        handoff,
        path,
        Some(digest),
    )
}

/// [`handoff_prompt`], or an older build's prompt for this handoff:
/// no orientation at all, and with no digest its long shape too. A
/// prompt already standing is proved against the prompt a turnover
/// would have written for this handoff, in any of those shapes, so a
/// turnover mid-`feeding` or `starting` when a new build lands
/// still finishes instead of refusing its own prompt.
fn prompt_text(
    name: &str,
    orientation: Option<&str>,
    old_session: &str,
    handoff: &str,
    path: &Path,
    digest: Option<&str>,
) -> String {
    let body = if handoff.len() <= INLINE_HANDOFF_BYTES {
        handoff.trim_end().to_owned()
    } else {
        format!(
            "The handoff is {} bytes{}; read it in full from {} before doing anything else.",
            handoff.len(),
            digest.map_or_else(String::new, |digest| format!(" (sha256 {digest})")),
            path.display()
        )
    };
    let orientation = orientation.map_or_else(String::new, |text| format!("{text}\n\n"));
    format!(
        "{}\n{orientation}You are {name}. You continue the work of this agent's previous session ({old_session}), which was turned over to you. Its handoff follows, and it is all you have of that session. Messages that were still waiting for it come after this one.\n\n{body}",
        header()
    )
}

/// The handoff without its closing nonce line.
fn without_nonce(text: &str, nonce: &str) -> String {
    let line = nonce_line(nonce);
    text.lines()
        .filter(|candidate| candidate.trim() != line)
        .collect::<Vec<_>>()
        .join("\n")
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn field<'a>(journal: &'a Map<String, Value>, key: &str) -> &'a str {
    journal.get(key).and_then(Value::as_str).unwrap_or_default()
}

/// One checked read (#3041): the bytes of a regular file, at most `cap` of
/// them, or `None` when nothing is there. `O_NONBLOCK` means a pipe where
/// the file belongs is rejected by the type check instead of holding the
/// command for ever, a link is followed only where `follow` says a supplied
/// source may be one (it must still resolve to a bounded regular file, and
/// takes no owner rule where an internal file must be this user's), `private`
/// also requires owner-only permissions and no hard link,
/// and a length that changed while it was read is refused rather than taken
/// for the file. An internal handoff takes no private-mode rule: the agent
/// may write it under a normal umask, inside a private directory.
fn checked_read(
    path: &Path,
    cap: u64,
    private: bool,
    follow: bool,
    what: &str,
) -> Result<Option<Vec<u8>>> {
    let mut options = OpenOptions::new();
    options.read(true).custom_flags(
        libc::O_CLOEXEC | libc::O_NONBLOCK | if follow { 0 } else { libc::O_NOFOLLOW },
    );
    let mut file = match options.open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(fail(format!(
                "read the {what} {}: {error}",
                agent_queue::error::display_path(path)
            )))
        }
    };
    let metadata = file.metadata().map_err(|error| {
        fail(format!(
            "read the {what} {}: {error}",
            agent_queue::error::display_path(path)
        ))
    })?;
    // SAFETY: geteuid takes no arguments and cannot fail.
    if !metadata.file_type().is_file()
        || !follow && metadata.uid() != unsafe { libc::geteuid() }
        || private && (metadata.nlink() > 1 || metadata.permissions().mode() & 0o077 != 0)
    {
        return Err(fail(format!(
            "the {what} {} is not a {}regular file{}",
            agent_queue::error::display_path(path),
            if private { "private " } else { "" },
            if follow { "" } else { " this user owns" }
        )));
    }
    if metadata.len() > cap {
        return Err(fail(format!(
            "the {what} {} is {} bytes, over the {cap}-byte limit",
            agent_queue::error::display_path(path),
            metadata.len()
        )));
    }
    let mut bytes = Vec::new();
    Read::by_ref(&mut file)
        .take(cap + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| {
            fail(format!(
                "read the {what} {}: {error}",
                agent_queue::error::display_path(path)
            ))
        })?;
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) != metadata.len() {
        return Err(fail(format!(
            "the {what} {} changed while it was read",
            agent_queue::error::display_path(path)
        )));
    }
    Ok(Some(bytes))
}

/// The journal at `path`, as one private regular file of strict JSON
/// (duplicate keys refused, not last-wins), or `None` when no turnover is
/// in progress. Its shape is [`validate_journal`]'s.
fn read_journal(path: &Path) -> Result<Option<Map<String, Value>>> {
    let Some(bytes) = checked_read(path, JOURNAL_BYTES, true, false, "turnover journal")? else {
        return Ok(None);
    };
    let value: Value = chat_subscription_plugin::decode_strict_json(&bytes).map_err(|error| {
        fail(format!(
            "unreadable {}: {error}",
            agent_queue::error::display_path(path)
        ))
    })?;
    match value {
        Value::Object(journal) if journal.get("schema") == Some(&json!(JOURNAL_SCHEMA)) => {
            Ok(Some(journal))
        }
        _ => Err(fail(format!(
            "{} is not a turnover journal this build reads",
            agent_queue::error::display_path(path)
        ))),
    }
}

fn write_journal(path: &Path, journal: &Map<String, Value>) -> Result<()> {
    let value = Value::Object(journal.clone());
    // What `atomic_json` writes: the pretty document and its newline.
    let encoded = serde_json::to_string_pretty(&value)
        .map_err(|error| fail(error.to_string()))?
        .len()
        + 1;
    if u64::try_from(encoded).unwrap_or(u64::MAX) > JOURNAL_BYTES {
        return Err(fail(format!(
            "the turnover journal {} would be {encoded} bytes, over the {JOURNAL_BYTES}-byte limit",
            agent_queue::error::display_path(path)
        )));
    }
    agent::atomic_json(path, &value).map_err(|error| {
        fail(format!(
            "write {}: {error}",
            agent_queue::error::display_path(path)
        ))
    })
}

/// Remove the journal and publish its directory, so a finished or abandoned
/// turnover does not return after a crash.
fn remove_journal(path: &Path) -> Result<()> {
    fs::remove_file(path).map_err(|error| {
        fail(format!(
            "remove {}: {error}",
            agent_queue::error::display_path(path)
        ))
    })?;
    match path.parent() {
        Some(directory) => agent::sync_directory(directory),
        None => Ok(()),
    }
}

/// A systemd unit a headless wrapper plausibly ran in: the one shape
/// `install-units --headless` renders, for this agent or a name it ran
/// under, and nothing a damaged journal could aim a unit restart at.
fn plausible_unit(unit: &str) -> bool {
    unit.strip_prefix("agentctl-headless-")
        .and_then(|rest| rest.strip_suffix(".service"))
        .is_some_and(agent_queue::registry::is_agent_name)
}

/// A request identifier a turnover wrote: the one its nonce names, or the
/// generated shape an older build queued before it recorded the identifier
/// (twenty digits of nanoseconds, then a process identifier). Anything else
/// could aim an abort's cancellation at another message.
fn plausible_request_id(identifier: &str, nonce: &str) -> bool {
    identifier == request_id(nonce)
        || identifier.split_once('-').is_some_and(|(time, pid)| {
            time.len() == 20
                && !pid.is_empty()
                && time
                    .bytes()
                    .chain(pid.bytes())
                    .all(|byte| byte.is_ascii_digit())
        })
}

/// The handoff number a journal path names, when its tail is exactly
/// `.lineage/<name>/handoffs/<positive>.md`. The head is not judged: a
/// registry that moved keeps its journals, and the caller derives the file
/// under the current registry instead of following the path as written.
fn handoff_number(path: &str, name: &str) -> Option<u64> {
    let parts: Vec<&str> = Path::new(path)
        .components()
        .map(|part| part.as_os_str().to_str())
        .collect::<Option<Vec<_>>>()?;
    let [.., lineage, owner, handoffs, file] = parts.as_slice() else {
        return None;
    };
    if *lineage != crate::lineage::DIRECTORY || *owner != name || *handoffs != "handoffs" {
        return None;
    }
    let stem = file.strip_suffix(".md")?;
    let number: u64 = stem.parse().ok()?;
    (number > 0 && stem == number.to_string()).then_some(number)
}

/// Prove one journal shape per phase (#3041), deriving its handoff under
/// `registry` and leaving unknown keys where they are. Every field a phase
/// acts on is judged here, before any effect: the canonical name, a token,
/// valid unequal sessions where the phase has two, a UUID nonce, the handoff
/// kind, a sane start time, the digest, the request and prompt identifiers,
/// and a plausible headless unit or none. A known field of another phase is
/// refused with the rest, so an unknown phase can no longer fall through to
/// `starting` and an empty new session can no longer stop a wrapper. A
/// future `started_at` is left alone: nothing is judged by it, and a clock
/// that jumped is not a corrupt journal.
fn validate_journal(
    journal: &mut Map<String, Value>,
    registry: &Path,
    name: &str,
    valid_session: &dyn Fn(&str) -> bool,
) -> Result<()> {
    let refuse = |reason: String| -> Result<()> {
        Err(fail(format!(
            "the turnover journal of {name:?} is not one this build acts on: {reason}; \
             its bytes are left alone"
        )))
    };
    let text = |journal: &Map<String, Value>, key: &str| -> Option<String> {
        journal.get(key).and_then(Value::as_str).map(str::to_owned)
    };
    let Some(phase) = text(journal, "phase") else {
        return refuse("phase is not a string".to_owned());
    };
    if !matches!(
        phase.as_str(),
        "asking" | "captured" | "switching" | "feeding" | "starting"
    ) {
        return refuse(format!("phase {phase:?} is not a turnover phase"));
    }
    if text(journal, "name").as_deref() != Some(name) {
        return refuse(format!("it names {:?}, not {name:?}", journal.get("name")));
    }
    let token = text(journal, "token").unwrap_or_default();
    if token.is_empty()
        || token.len() > 256
        || token.bytes().any(|byte| byte <= b' ' || byte == 0x7f)
    {
        return refuse("token is not a record token".to_owned());
    }
    let nonce = text(journal, "nonce").unwrap_or_default();
    if !claude::is_uuid(&nonce) {
        return refuse(format!("nonce {nonce:?} is not a UUID"));
    }
    let old = text(journal, "old_session").unwrap_or_default();
    if !valid_session(&old) {
        return refuse(format!("old_session {old:?} is not a harness session"));
    }
    let kind = text(journal, "handoff_kind").unwrap_or_default();
    if !matches!(kind.as_str(), "agent" | "file" | "mechanical")
        || phase == "asking" && kind != "agent"
    {
        return refuse(format!("handoff_kind {kind:?} does not fit {phase}"));
    }
    if !journal
        .get("started_at")
        .and_then(Value::as_f64)
        .is_some_and(|at| at.is_finite() && at >= 0.0)
    {
        return refuse("started_at is not a unix time".to_owned());
    }
    let Some(number) = text(journal, "handoff_path")
        .as_deref()
        .and_then(|path| handoff_number(path, name))
    else {
        return refuse(format!(
            "handoff_path {:?} is not .lineage/{name}/handoffs/<positive>.md",
            journal.get("handoff_path")
        ));
    };
    if let Some(request) = journal.get("request_id") {
        let Some(request) = request.as_str() else {
            return refuse("request_id is not a string".to_owned());
        };
        if !plausible_request_id(request, &nonce)
            || agent_queue::queue::validate_message_id(request).is_err()
        {
            return refuse(format!(
                "request_id {request:?} is not this turnover's request"
            ));
        }
    }
    let switched = matches!(phase.as_str(), "switching" | "feeding" | "starting");
    for key in ["new_session", "handoff_sha256", "systemd_unit"] {
        if !switched && journal.contains_key(key) {
            return refuse(format!("{key} stands in {phase}, before the switch"));
        }
    }
    if journal
        .get("timed_out")
        .is_some_and(|value| !value.is_boolean())
    {
        return refuse("timed_out is not a boolean".to_owned());
    }
    if phase != "asking" && journal.contains_key("timed_out") {
        // An older build's capture of a whole handoff whose wrapper had
        // already exited kept the timeout's flag, and it then rode through
        // every later phase: that journal is honest, not damaged, and the
        // flag is dropped here so the next write is this build's shape.
        // Only an agent was ever waited on, so another kind is refused.
        if kind != "agent" {
            return refuse(format!("timed_out stands in {phase} of a {kind} handoff"));
        }
        journal.remove("timed_out");
    }
    if switched {
        let new = text(journal, "new_session").unwrap_or_default();
        if !valid_session(&new) || new == old {
            return refuse(format!(
                "new_session {new:?} is not a fresh harness session"
            ));
        }
        let digest = text(journal, "handoff_sha256").unwrap_or_default();
        if digest.len() != 64
            || !digest
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        {
            return refuse("handoff_sha256 is not a SHA-256 digest".to_owned());
        }
        match journal.get("systemd_unit") {
            None | Some(Value::Null) => {}
            Some(Value::String(unit)) if plausible_unit(unit) => {}
            Some(other) => {
                return refuse(format!("systemd_unit {other} is not a headless unit"));
            }
        }
    }
    // The orientation this build journalled before it queued the
    // prompt (owner 358), so the proof renders with the words the
    // prompt actually carries rather than the manager or settings
    // of the rerun. Only feeding writes it, and starting keeps it;
    // an older build's journal simply has none.
    match (phase.as_str(), journal.get("orientation")) {
        ("feeding" | "starting", Some(Value::String(text))) if !text.is_empty() => {}
        ("feeding" | "starting", None) => {}
        (_, Some(_)) => {
            return refuse(format!("orientation stands in {phase}, or isn't text"));
        }
        _ => {}
    }
    match (phase.as_str(), journal.get("prompt_id")) {
        ("starting", Some(Value::String(prompt))) if *prompt == prompt_id(&nonce) => {}
        ("starting", _) => {
            return refuse("prompt_id is not this turnover's handoff prompt".to_owned());
        }
        (_, Some(_)) => return refuse(format!("prompt_id stands in {phase}")),
        _ => {}
    }
    let derived = registry
        .join(crate::lineage::DIRECTORY)
        .join(name)
        .join("handoffs")
        .join(format!("{number}.md"));
    journal.insert(
        "handoff_path".to_owned(),
        json!(derived.display().to_string()),
    );
    Ok(())
}

/// Whether `session` is a session `record`'s harness takes, judged as its
/// own recorded session is: the wrapper spec's harness where it names one,
/// else the record's.
fn valid_record_session(record: &AgentRecord, session: &str) -> bool {
    let harness = record
        .extra
        .get("headless")
        .and_then(|spec| spec["harness"].as_str())
        .unwrap_or(&record.harness);
    hl::adapter::adapter_for(harness).map_or_else(
        || claude::is_uuid(session),
        |adapter| adapter.valid_session_id(session),
    )
}

/// The next handoff number: one more than the largest `<n>.md` in
/// `handoffs`, and past `after` where a replacement must not reuse the
/// number an agent may still write (#3041). A directory or entry that
/// cannot be read, a number no `u64` holds, and `u64::MAX` itself are
/// refused by name instead of answering one.
fn next_handoff(handoffs: &Path, after: u64) -> Result<u64> {
    let entries = fs::read_dir(handoffs).map_err(|error| {
        fail(format!(
            "list the handoffs {}: {error}",
            agent_queue::error::display_path(handoffs)
        ))
    })?;
    let mut largest = after;
    for entry in entries {
        let entry = entry.map_err(|error| {
            fail(format!(
                "list the handoffs {}: {error}",
                agent_queue::error::display_path(handoffs)
            ))
        })?;
        let name = entry.file_name();
        let Some(stem) = name.to_str().and_then(|name| name.strip_suffix(".md")) else {
            continue;
        };
        if stem.is_empty() || !stem.bytes().all(|byte| byte.is_ascii_digit()) {
            continue;
        }
        let number: u64 = stem.parse().map_err(|_| {
            fail(format!(
                "the handoff {} has a number no turnover can follow",
                agent_queue::error::display_path(&entry.path())
            ))
        })?;
        largest = largest.max(number);
    }
    largest.checked_add(1).ok_or_else(|| {
        fail(format!(
            "the handoffs {} have no number left",
            agent_queue::error::display_path(handoffs)
        ))
    })
}

/// Write a handoff no file stands at yet, and sync it and its directory
/// before a journal may name it.
fn write_new_file(path: &Path, text: &str) -> Result<()> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW)
        .open(path)
        .map_err(|error| {
            fail(format!(
                "create {}: {error}",
                agent_queue::error::display_path(path)
            ))
        })?;
    file.write_all(text.as_bytes())
        .and_then(|()| file.sync_all())
        .map_err(|error| {
            fail(format!(
                "write {}: {error}",
                agent_queue::error::display_path(path)
            ))
        })?;
    match path.parent() {
        Some(directory) => agent::sync_directory(directory),
        None => Ok(()),
    }
}

/// Whether `text` ends with `nonce`'s line, blank lines apart.
fn ends_with_nonce(text: &str, nonce: &str) -> bool {
    let line = nonce_line(nonce);
    text.lines()
        .rev()
        .find(|row| !row.trim().is_empty())
        .is_some_and(|last| last.trim() == line)
}

/// A handoff of `kind` this build acts on: a body in every kind, and the
/// final nonce line in an agent's, so an empty supplied file and a
/// nonce-only answer are refused before a wrapper stops (#3041).
fn validate_handoff(text: &str, kind: &str, nonce: &str, path: &Path) -> Result<()> {
    if kind == "agent" && !ends_with_nonce(text, nonce) {
        return Err(fail(format!(
            "the handoff {} does not end with this turnover's nonce line",
            agent_queue::error::display_path(path)
        )));
    }
    if without_nonce(text, nonce).trim().is_empty() {
        return Err(fail(format!(
            "the handoff {} has no body; rerun with --no-ask for a mechanical handoff, or --abort",
            agent_queue::error::display_path(path)
        )));
    }
    Ok(())
}

/// The journal's handoff as it stands now: one checked internal read, text,
/// a body and closing nonce its kind needs, and the recorded digest where
/// the phase has one. Called before a marker, a stop, a feeding and a
/// starting effect, so a missing, changed or unreadable file is found while
/// the journal still says where the turnover stands.
fn read_handoff(journal: &Map<String, Value>) -> Result<String> {
    let path = PathBuf::from(field(journal, "handoff_path"));
    let Some(bytes) = checked_read(&path, HANDOFF_BYTES, false, false, "handoff")? else {
        return Err(fail(format!(
            "the handoff {} is missing; the turnover journal is left intact",
            agent_queue::error::display_path(&path)
        )));
    };
    if let Some(digest) = journal.get("handoff_sha256").and_then(Value::as_str) {
        if sha256_hex(&bytes) != digest {
            return Err(fail(format!(
                "the handoff {} changed since its digest was recorded; \
                 the turnover journal is left intact",
                agent_queue::error::display_path(&path)
            )));
        }
    }
    let text = String::from_utf8(bytes).map_err(|_| {
        fail(format!(
            "the handoff {} is not UTF-8 text",
            agent_queue::error::display_path(&path)
        ))
    })?;
    validate_handoff(
        &text,
        field(journal, "handoff_kind"),
        field(journal, "nonce"),
        &path,
    )?;
    Ok(text)
}

/// `bytes` quoted to at most `cap` bytes at a character boundary, with what
/// was left out named instead of a silent cut.
fn quoted(bytes: &[u8], cap: usize) -> String {
    let text = String::from_utf8_lossy(bytes);
    let text = text.trim_end();
    if text.len() <= cap {
        return text.to_owned();
    }
    let mut end = cap;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!(
        "{}\n[truncated: {} bytes in all]",
        text[..end].trim_end(),
        text.len()
    )
}

/// The working tree as Git shows it, or why it cannot be shown. Each call
/// is bounded in time and capture (#3041), quoted to a named bound, and
/// judged on its own: a status that answers beside a log that does not is
/// evidence, and neither failure reads as an empty tree.
fn git_summary_with(program: &str, cwd: &str, timeout: Duration) -> String {
    let run = |args: &[&str]| -> String {
        let mut command = std::process::Command::new(program);
        command.arg("-C").arg(cwd).args(args);
        match crate::client::bounded_output(command, timeout) {
            Ok(output) if output.status.success() => quoted(&output.stdout, GIT_QUOTED_BYTES),
            Ok(output) => {
                let detail = quoted(&output.stderr, 2048);
                format!(
                    "(unavailable: git {} exited {}{})",
                    args.join(" "),
                    output.status,
                    if detail.is_empty() {
                        String::new()
                    } else {
                        format!(": {detail}")
                    }
                )
            }
            Err(error) => format!("(unavailable: git {}: {error})", args.join(" ")),
        }
    };
    format!(
        "```text\n$ git status --short --branch\n{}\n$ git log --oneline -5\n{}\n```",
        run(&["status", "--short", "--branch"]),
        run(&["log", "--oneline", "-5"])
    )
}

fn git_summary(cwd: &str) -> String {
    git_summary_with("git", cwd, GIT_TIMEOUT)
}

/// The last assistant messages of exactly `old_session` (#3041): an event
/// of a predecessor, or one naming no session, is never quoted as this
/// session's own words.
fn mechanical_messages(events: &[events::Event], old_session: &str) -> Vec<String> {
    events
        .iter()
        .filter(|event| {
            event.kind == "assistant.text" && event.session.as_deref() == Some(old_session)
        })
        .filter_map(|event| event.data["text"].as_str())
        .rev()
        .take(MECHANICAL_MESSAGES)
        .map(|text| events::excerpt(text, 2000))
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect()
}

/// How many inputs still wait, or why that cannot be said: `replaced`
/// is not one of them, where a conversion's cancellation could only
/// tombstone its request because a drain held the queue, so the handoff
/// never names the request just set aside (#3041).
fn queued_count(ids: agent_queue::Result<Vec<String>>, replaced: Option<&str>) -> String {
    match ids {
        Ok(ids) => ids
            .iter()
            .filter(|id| Some(id.as_str()) != replaced)
            .count()
            .to_string(),
        Err(error) => format!("unavailable ({error})"),
    }
}

/// Where one queue identifier stands, with a tombstone judged as the
/// cancellation it effects: a pending or in-flight item a tombstone names
/// will be set aside untyped, and an absent one can never be repaired under
/// that identifier.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Presence {
    Absent,
    Tombstoned,
    State(agent_queue::queue::MessageState),
}

fn presence(root: &Path, identifier: &str) -> Result<Presence> {
    // A settled look (#3041): the request and the prompt are judged while
    // a wrapper may be draining them, so an ordinary move between queue
    // phases is waited out under agent-queue's bound instead of aborting
    // the wait, and a duplicated identifier that still stands then fails.
    let state = agent_queue::queue::settled_message_state(root, identifier)?;
    let tombstone = root
        .join(agent_queue::queue::CANCEL)
        .join(format!("{identifier}.json"));
    let tombstoned = match fs::symlink_metadata(&tombstone) {
        Ok(_) => true,
        Err(error) if error.kind() == io::ErrorKind::NotFound => false,
        Err(error) => {
            return Err(fail(format!(
                "inspect {}: {error}",
                agent_queue::error::display_path(&tombstone)
            )))
        }
    };
    Ok(match (state, tombstoned) {
        (
            None
            | Some(
                agent_queue::queue::MessageState::Pending
                | agent_queue::queue::MessageState::Inflight,
            ),
            true,
        ) => Presence::Tombstoned,
        (Some(state), _) => Presence::State(state),
        (None, false) => Presence::Absent,
    })
}

/// The text of the queue item `identifier` names, in whichever phase it
/// stands, or `None` when no item stands after the queue's bounded
/// settled looks, so a drain moving it is not reported as damage (#3041).
fn queue_text(root: &Path, identifier: &str) -> Result<Option<String>> {
    Ok(
        agent_queue::queue::settled_message(root, identifier)?.and_then(|(_, document)| {
            document
                .get("text")
                .and_then(Value::as_str)
                .map(str::to_owned)
        }),
    )
}

/// The request an older build queued without recording its identifier: the
/// one pending or in-flight item carrying this turnover's exact nonce line
/// (#3041). A processed request is not scanned for, so one an older build
/// delivered and then lost the identifier of may be asked once more under
/// the recorded identifier; an unreadable waiting item, or two matches, is
/// refused instead of guessed at.
fn legacy_request(root: &Path, nonce: &str) -> Result<Option<String>> {
    if fs::symlink_metadata(root).is_err() {
        return Ok(None);
    }
    agent_queue::queue::validate_existing_queue(root)?;
    let directories = agent_queue::queue::QueueDirectories::new(root);
    let line = nonce_line(nonce);
    let mut found: Vec<String> = Vec::new();
    for directory in [
        &directories.inbox,
        &directories.inbox_v2,
        &directories.inflight,
    ] {
        if fs::symlink_metadata(directory).is_err() {
            continue;
        }
        for path in agent_queue::queue::json_paths(directory)? {
            let document = match agent_queue::queue::load_message(&path) {
                Ok(document) => document,
                Err(_) if fs::symlink_metadata(&path).is_err() => continue,
                Err(error) => return Err(fail(error.to_string())),
            };
            if document
                .get("text")
                .and_then(Value::as_str)
                .is_some_and(|text| {
                    text.contains(&line) && text.contains("Write ONE self-contained handoff")
                })
            {
                let identifier = document
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                if path
                    .file_name()
                    .is_none_or(|name| name.to_str() != Some(&format!("{identifier}.json")))
                {
                    return Err(fail(format!(
                        "queue artifact {} contains a different message id",
                        agent_queue::error::display_path(&path)
                    )));
                }
                if plausible_request_id(&identifier, nonce) && !found.contains(&identifier) {
                    found.push(identifier);
                }
            }
        }
    }
    match found.as_slice() {
        [] => Ok(None),
        [only] => Ok(Some(only.clone())),
        many => Err(fail(format!(
            "waiting items {many:?} all carry this turnover's nonce; refusing to guess which \
             request is its own"
        ))),
    }
}

/// Prove the item `identifier` names, where one stands, is the one this
/// turnover queued: a damaged journal must not wait on, cancel or accept
/// another message under a plausible identifier.
fn prove_queue_text(
    root: &Path,
    identifier: &str,
    what: &str,
    ours: &dyn Fn(&str) -> bool,
) -> Result<()> {
    match queue_text(root, identifier)? {
        Some(text) if ours(&text) => Ok(()),
        Some(_) => Err(fail(format!(
            "queue item {identifier} is not this turnover's {what}; the turnover journal is \
             left intact"
        ))),
        None => Err(fail(format!(
            "queue item {identifier} changed while it was read; rerun the turnover"
        ))),
    }
}

fn prove_request(root: &Path, identifier: &str, nonce: &str) -> Result<()> {
    let line = nonce_line(nonce);
    prove_queue_text(root, identifier, "handoff request", &|text| {
        text.contains(&line) && text.contains("Write ONE self-contained handoff")
    })
}

/// Prove a standing prompt is the prompt this turnover would queue for
/// the handoff as it stands, whole (#3041): not its opening alone, so a
/// truncated or replaced body under the nonce-derived identifier is
/// refused although the handoff file's digest was verified. The name it
/// opens with may be the canonical one or a kept old one an older build
/// fed it under, and it takes exactly one of the three shapes a
/// build writes (below). The queue's one text transform of such a
/// prompt is the shown-controls
/// rule (its first line is the sender header, so no deferred opening can
/// stand in it), applied here as the enqueue applied it.
fn prove_prompt(
    root: &Path,
    identifier: &str,
    journal: &Map<String, Value>,
    handoff: &str,
    names: &[String],
) -> Result<()> {
    let body = without_nonce(handoff, field(journal, "nonce"));
    let path = PathBuf::from(field(journal, "handoff_path"));
    let old = field(journal, "old_session");
    let digest = field(journal, "handoff_sha256");
    // The journalled orientation, never a fresh render: a manager
    // or a settings file that changed between feeding and the rerun
    // must not refuse the prompt this turnover queued. Three shapes
    // exist, and they're listed rather than crossed, because the
    // cross also accepted a long oriented prompt with no digest,
    // which no build writes:
    //
    // 1. this build's, the journalled orientation with a digest;
    // 2. the previous build's, no orientation with a digest;
    // 3. an older one's still, no orientation and no digest.
    //
    // The legacy shapes stay even under a journal that already
    // recorded an orientation. That case is reachable honestly:
    // this build journals the words, crashes before the enqueue, an
    // older build reruns the turnover and queues its own untaught
    // prompt, and then a current build has to prove it. A prompt
    // whose orientation somebody stripped by hand produces identical
    // bytes beside an identical journal, so the proof can't tell the
    // two apart without new provenance, and refusing the legacy
    // shape would trade a real downgrade-and-return path for
    // protection against someone editing a queue file they own.
    let orientation = journal.get("orientation").and_then(Value::as_str);
    let shapes: [(Option<&str>, Option<&str>); 3] = [
        (orientation, Some(digest)),
        (None, Some(digest)),
        (None, None),
    ];
    prove_queue_text(root, identifier, "handoff prompt", &|text| {
        names.iter().any(|name| {
            // With no journalled words shape 1 is shape 2; the
            // duplicate costs one comparison.
            shapes.iter().any(|(orientation, digest)| {
                &*crate::agent::with_shown_note(
                    &prompt_text(name, *orientation, old, &body, &path, *digest),
                    Some(identifier),
                ) == text
            })
        })
    })
}

/// Which mark a record holds for the turnover `nonce` names.
#[derive(Clone, Copy, PartialEq)]
enum Mark {
    Absent,
    Ours,
}

fn prove_no_session_writers(
    name: &str,
    harness: &str,
    directory: &Path,
    session: &str,
    scan: impl FnOnce(&str) -> Vec<wrapper::SessionWriter>,
) -> Result<()> {
    let adapter = hl::adapter::adapter_for(harness)
        .ok_or_else(|| fail(format!("unknown headless harness {harness:?}")))?;
    let adapter = adapter
        .for_run(directory, session)
        .map_err(|error| fail(format!("configure {name} conversation binding: {error}")))?
        .unwrap_or(adapter);
    let (native, _) = adapter
        .launch_session(session, false)
        .map_err(|error| fail(format!("read {name} conversation binding: {error}")))?;
    let writers = scan(&native);
    if !writers.is_empty() {
        return Err(fail(format!(
            "process(es) {} still run {harness} on session {native}; rerun agentctl turnover {name} once they exit",
            wrapper::describe_writers(&writers)
        )));
    }
    Ok(())
}

/// Set or clear the takeover mark, refusing a record whose headless spec is
/// not an object instead of the silent no-op a damaged spec once made of
/// both writes (#3041).
fn set_turnover_marker(record: &mut AgentRecord, marker: Option<Value>) -> Result<()> {
    let Some(spec) = record
        .extra
        .get_mut("headless")
        .and_then(Value::as_object_mut)
    else {
        return Err(fail(format!(
            "headless agent {:?} has no wrapper spec object in its record",
            record.name
        )));
    };
    match marker {
        Some(marker) => {
            spec.insert("takeover".to_owned(), marker);
        }
        None => {
            spec.remove("takeover");
        }
    }
    Ok(())
}

fn turnover_marker(nonce: &str, unit: Option<&str>) -> Value {
    json!({
        "schema": TAKEOVER_SCHEMA,
        "token": nonce,
        "state": MARK_STATE,
        "purpose": "turnover",
        "since": now_seconds(),
        "systemd_unit": unit,
    })
}

/// Prove `record` is still the agent and session `journal`'s phase may act
/// on (#3041): its token, a running headless wrapper spec, no pause, the
/// phase's old session before the switch and its new one after it (either
/// while switching, where a crash can stand on both sides), and no mark
/// but this turnover's own once one may stand. A same-token session change
/// or a later pause therefore stops capture, switching, feeding and
/// restarting alike, instead of losing the current session's work.
fn prove_record(record: &AgentRecord, journal: &Map<String, Value>) -> Result<(String, Mark)> {
    let name = &record.name;
    if field(journal, "token") != record.token {
        return Err(fail(format!(
            "agent {name:?} was replaced since its turnover began; agentctl turnover {name} \
             --abort, or remove its turnover journal by hand"
        )));
    }
    if !record.is_headless()
        || record
            .extra
            .get("headless")
            .and_then(Value::as_object)
            .is_none_or(|spec| !known_headless_spec(spec.get("schema")))
    {
        return Err(fail(format!(
            "headless agent {name:?} has no wrapper spec object in its record"
        )));
    }
    if record.lifecycle != "running" {
        return Err(fail(format!(
            "agent {name:?} is {}; nothing to turn over",
            record.lifecycle
        )));
    }
    if record.paused {
        return Err(fail(format!(
            "agent {name:?} is paused; its turnover journal is left intact"
        )));
    }
    let phase = field(journal, "phase");
    let session = record.headless_session()?;
    let old = field(journal, "old_session");
    let new = field(journal, "new_session");
    let fits = match phase {
        "asking" | "captured" => session == old,
        "switching" => session == old || session == new,
        _ => session == new,
    };
    if !fits {
        return Err(fail(format!(
            "agent {name:?} is on session {session}, not the session its {phase} turnover \
             names; the turnover journal is left intact"
        )));
    }
    let recorded = record
        .extra
        .get("headless")
        .and_then(|spec| spec.get("takeover"))
        .filter(|marker| !marker.is_null());
    let mark = match (recorded, takeover_marker(record)) {
        (None, _) => Mark::Absent,
        (Some(_), Some(marker))
            if marker["token"] == field(journal, "nonce") && marker["state"] == MARK_STATE =>
        {
            Mark::Ours
        }
        (Some(_), Some(_)) => {
            return Err(fail(format!(
                "agent {name:?} was taken over meanwhile; finish that first"
            )))
        }
        (Some(_), None) => {
            return Err(fail(format!(
                "headless agent {name:?} holds a takeover mark this build cannot read"
            )))
        }
    };
    if mark == Mark::Ours && matches!(phase, "asking" | "captured") {
        return Err(fail(format!(
            "agent {name:?} holds this turnover's mark in {phase}, before its switch; \
             the turnover journal is left intact"
        )));
    }
    Ok((session, mark))
}

/// A wrapper's status, where one answers as a wrapper: `None` when nothing
/// listens, and an unreachable or refusing socket refused by name rather
/// than read as either.
fn wrapper_status(socket: &Path, name: &str) -> Result<Option<Value>> {
    match hcontrol::request(socket, &json!({"op": "status"}), CONTROL_TIMEOUT) {
        Ok(answer) if answer["ok"] == true => Ok(Some(answer)),
        Ok(answer) => Err(fail(format!(
            "the wrapper of {name:?} refused status: {}; the turnover journal is left intact",
            answer["error"].as_str().unwrap_or("no reason given")
        ))),
        Err(hcontrol::ClientError::NotRunning(_)) => Ok(None),
        Err(error) => Err(fail(format!(
            "the wrapper of {name:?} did not answer: {error}; the turnover journal is left intact"
        ))),
    }
}

/// Refuse a wrapper proved to run a session other than `session` (#3041).
/// Status answers include the session, so a live old-session wrapper can
/// no longer satisfy a feeding or an `already_running`.
fn prove_wrapper_session(answer: &Value, name: &str, session: &str) -> Result<()> {
    if answer["session"].as_str() == Some(session) {
        return Ok(());
    }
    Err(fail(format!(
        "the wrapper of {name:?} runs session {}, not {session}; the turnover journal is \
         left intact",
        answer["session"].as_str().unwrap_or("(none named)")
    )))
}

/// The names `record` is known by: the canonical one first, then the
/// caller's name and every earlier name the record keeps, each once. An
/// older build journalled and fed a turnover under the caller's kept old
/// name, and a rename records that name in the history (or the former
/// names it evicted), so these are the names its journal and its prompt
/// may stand under (#3041).
fn known_names(record: &AgentRecord, caller: &str) -> Vec<String> {
    let mut names = vec![record.name.clone()];
    for name in std::iter::once(caller)
        .chain(record.name_history.iter().map(|entry| entry.name.as_str()))
        .chain(record.former_names.iter().map(String::as_str))
    {
        if agent_queue::registry::is_agent_name(name) && !names.iter().any(|known| known == name) {
            names.push(name.to_owned());
        }
    }
    names
}

impl<A: ManagedApi + ?Sized> ManagedAgents<'_, A> {
    /// One agent's turnover lock (#3041): `locks/<name>.turnover.lock`, tried
    /// and never waited on, held for the whole command, abort included, so
    /// two turnovers cannot choose the same handoff, replace each other's
    /// journal, queue two requests, or race a switch, a feeding and a
    /// journal removal. It has no old layout form, as the viewer lock has
    /// none. The guard is unregistered, so threads of one process contend
    /// too, and no other path takes it: a contender refuses at once, and the
    /// holder's turnover-to-lifecycle-to-queue order inverts nothing.
    fn turnover_lock(&self, name: &str) -> Result<agent_queue::fsio::HeldLock> {
        agent::create_private_directory(&self.registry, "agent registry", true, true)?;
        let locks = agent_queue::registry::locks_directory(&self.registry);
        agent::create_private_directory(&locks, "agent lock collection", false, true)?;
        let path = locks.join(format!("{name}.turnover.lock"));
        let file = agent::open_private_lock(&path, "agent turnover lock")?;
        match FileExt::try_lock_exclusive(&file) {
            Ok(()) => Ok(agent_queue::fsio::HeldLock::unregistered(file)),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => Err(fail(format!(
                "a turnover of {name:?} is already running; refusing a concurrent turnover"
            ))),
            Err(error) => Err(fail(format!("lock the turnover of {name}: {error}"))),
        }
    }

    /// A handoff assembled from the agent's records, for `--no-ask`. Evidence
    /// that cannot be read is named unavailable (#3041), never flattened to
    /// none or zero, and only the old session's own messages are quoted.
    fn mechanical_handoff(
        &self,
        record: &AgentRecord,
        old_session: &str,
        replaced: Option<&str>,
    ) -> Result<String> {
        let directory = self.directory(&record.name)?;
        let (messages, events_error) =
            match events::read_recent(&events::directory(&directory), 4 * 1024 * 1024) {
                Ok(events) => (mechanical_messages(&events, old_session), None),
                Err(error) => (Vec::new(), Some(error.to_string())),
            };
        let pending = queued_count(
            agent_queue::queue::pending_identifiers(&self.queue(&record.name)?),
            replaced,
        );
        let mut text = format!(
            "# Mechanical handoff for {}\n\nThe previous session ({old_session}) was not asked for a handoff (`agentctl turnover --no-ask`). agentctl assembled this from its records, so it is incomplete: read the working tree and the agent's transcript before relying on it.\n\n- Working directory: {}\n- Inputs still queued: {pending}\n\n## Last messages of the previous session\n",
            record.name, record.cwd
        );
        if let Some(error) = events_error {
            text.push_str(&format!("\n(unavailable: {error})\n"));
        } else if messages.is_empty() {
            text.push_str("\n(none in the event log)\n");
        }
        for message in messages {
            text.push_str(&format!("\n> {}\n", message.replace('\n', "\n> ")));
        }
        text.push_str(&format!(
            "\n## Working tree\n\n{}\n",
            git_summary(&record.cwd)
        ));
        Ok(text)
    }

    /// The request identifier `journal` knows, resolving one an older journal lacks
    /// from the waiting queue, or `None` where no agent was
    /// asked. An `asking` journal always answers one: the found waiting
    /// request, else the identifier its nonce names.
    fn known_request(&self, name: &str, journal: &Map<String, Value>) -> Result<Option<String>> {
        if let Some(identifier) = journal.get("request_id").and_then(Value::as_str) {
            return Ok(Some(identifier.to_owned()));
        }
        if field(journal, "handoff_kind") != "agent" {
            return Ok(None);
        }
        let nonce = field(journal, "nonce");
        Ok(Some(
            legacy_request(&self.queue(name)?, nonce)?.unwrap_or_else(|| request_id(nonce)),
        ))
    }

    /// Cancel the request `journal` knows, where it knows one, before an
    /// abort or a conversion (#3041): a pending request can no longer reach
    /// the agent, an absent identifier is tombstoned, and a request already
    /// in flight or processed keeps the turn it began, which the switch
    /// still stops at a boundary.
    fn cancel_request(&self, name: &str, journal: &Map<String, Value>, reason: &str) -> Result<()> {
        let Some(identifier) = self.known_request(name, journal)? else {
            return Ok(());
        };
        let root = self.queue(name)?;
        if presence(&root, &identifier)? != Presence::Absent
            && queue_text(&root, &identifier)?.is_some()
        {
            prove_request(&root, &identifier, field(journal, "nonce"))?;
        }
        agent_queue::queue::cancel(&root, &identifier, reason)?;
        Ok(())
    }

    /// The record's turnover journal, wherever a turnover of it stands
    /// (#3041), under the turnover lock. An older build journalled under
    /// the caller's kept old name while naming the canonical record and
    /// handoff, so canonicalising first alone would leave that turnover
    /// invisible, even to the same alias, and begin a second beside it.
    /// Every known old name is looked at: a journal proved another
    /// generation's by its token (a reused name's own turnover) is left
    /// where it stands, one that cannot be read refuses by name, and this
    /// record's one old-name journal is proved as a journal of the
    /// canonical record and then moved to the canonical path with one
    /// rename, so no crash leaves both. Two journals of this record, the
    /// canonical one beside an old name's included, are the split the
    /// older build could already have written, and are refused by name
    /// instead of guessed between.
    fn turnover_journal(
        &self,
        record: &AgentRecord,
        names: &[String],
        journal_path: &Path,
    ) -> Result<Option<Map<String, Value>>> {
        let judged = |journal: &mut Map<String, Value>| {
            validate_journal(journal, &self.registry, &record.name, &|session| {
                valid_record_session(record, session)
            })
        };
        let mut canonical = read_journal(journal_path)?;
        if let Some(journal) = canonical.as_mut() {
            judged(journal)?;
        }
        let mut old = Vec::new();
        for name in &names[1..] {
            let path = crate::lineage::turnover_path(&self.registry, name);
            let Some(journal) = read_journal(&path)? else {
                continue;
            };
            if journal
                .get("token")
                .and_then(Value::as_str)
                .is_some_and(|token| token != record.token)
            {
                continue;
            }
            old.push((path, journal));
        }
        if !old.is_empty() && (canonical.is_some() || old.len() > 1) {
            let paths: Vec<String> = canonical
                .is_some()
                .then(|| agent_queue::error::display_path(journal_path))
                .into_iter()
                .chain(
                    old.iter()
                        .map(|(path, _)| agent_queue::error::display_path(path)),
                )
                .collect();
            return Err(fail(format!(
                "agent {:?} has {} turnover journals ({}); refusing to guess which turnover \
                 is its own, and their bytes are left alone",
                record.name,
                paths.len(),
                paths.join(", ")
            )));
        }
        let Some((path, mut journal)) = old.pop() else {
            return Ok(canonical);
        };
        judged(&mut journal).map_err(|error| {
            fail(format!(
                "{}: {error}",
                agent_queue::error::display_path(&path)
            ))
        })?;
        crate::lineage::name_directory(&self.registry, &record.name).map_err(fail)?;
        fs::rename(&path, journal_path).map_err(|error| {
            fail(format!(
                "move the turnover journal {} to {}: {error}",
                agent_queue::error::display_path(&path),
                agent_queue::error::display_path(journal_path)
            ))
        })?;
        for directory in [journal_path.parent(), path.parent()].into_iter().flatten() {
            agent::sync_directory(directory)?;
        }
        Ok(Some(journal))
    }

    /// Turn a headless agent over to a fresh session: see the module documentation.
    pub fn turnover_headless(&self, agent_name: &str, options: &TurnoverOptions) -> Result<Value> {
        // The canonical record first (#3041): a kept old name journals,
        // locks and hands off under the name the record and lineage use, so
        // a later canonical command finds the same turnover.
        let name = self.load(agent_name)?.name;
        // An abort starts nothing that did not run before, so it stays allowed.
        if !options.abort {
            self.refuse_beside_solo(&name, "turnover")?;
        }
        let _turnover = self.turnover_lock(&name)?;
        let record = self.load(&name)?;
        if record.name != name {
            return Err(fail(format!(
                "agent {name:?} changed meanwhile; rerun the turnover"
            )));
        }
        if !record.is_headless() {
            return Err(fail(format!(
                "turnover in this build serves headless agents; {name:?} is {} ({})",
                record.mode, record.adapter
            )));
        }
        if let Some(refusal) = super::headless_refusal(&record.harness) {
            return Err(fail(refusal));
        }
        if record.harness == "codex" {
            // The journal names the new session before the switch and
            // proves the wrapper against it after; Codex mints its own
            // thread on the first turn, so neither half can hold yet.
            return Err(fail(format!(
                "turnover doesn't support a headless Codex lane yet (#1233 \
                 headless-codex): its journal names a caller-chosen new session, and \
                 Codex mints its thread itself. Stop {name:?} and start it again with a \
                 handoff brief, or keep the thread it has"
            )));
        }
        let journal_path = crate::lineage::turnover_path(&self.registry, &name);
        let names = known_names(&record, agent_name);
        let journal = self.turnover_journal(&record, &names, &journal_path)?;
        if options.abort {
            return match journal {
                None => Err(fail(format!("no turnover of {name:?} is in progress"))),
                Some(journal)
                    if matches!(field(&journal, "phase"), "asking" | "captured") =>
                {
                    // The known request first, whatever token or pause the
                    // record now holds: an abort is the remedy a replaced
                    // record names, and its request must not stay live.
                    self.cancel_request(&name, &journal, "turnover aborted")?;
                    remove_journal(&journal_path)?;
                    Ok(json!({"name": name, "aborted": true,
                              "phase": journal["phase"], "handoff": journal["handoff_path"]}))
                }
                Some(journal) => Err(fail(format!(
                    "the turnover of {name:?} is past its point of no return ({}); rerun agentctl turnover {name} to finish it",
                    field(&journal, "phase")
                ))),
            };
        }
        // No switch or replace journal should stand beside a
        // headless record, and a turnover mustn't be the verb
        // that walks past one if a record ever carries both. The
        // abort above stays an escape, as it does for a refused
        // sender.
        if let Some(reason) = self.loser_aware_switch_refusal(&record, "a turnover") {
            return Err(fail(reason));
        }
        self.refuse_switch_journal(&record, "a turnover", false)?;
        // #2590: every phase that still enqueues (the handoff request, the
        // handoff itself, or a `starting` prompt that went missing) stops
        // here on a refused sender, before a journal, a stopped wrapper or
        // a switched session. A `starting` whose prompt stands enqueues
        // nothing and always finishes; `--abort` above is never held by the
        // sender either.
        let enqueues = match &journal {
            Some(journal) if field(journal, "phase") == "starting" => {
                presence(&self.queue(&name)?, &prompt_id(field(journal, "nonce")))?
                    == Presence::Absent
            }
            _ => true,
        };
        if enqueues {
            headless_sender()?;
        }
        // Past `--abort`, which writes no record and stays the
        // remedy for a turnover beside a pin. Every other phase
        // stops the wrapper, switches the session, or queues a
        // handoff before its record saves, and the turnover's own
        // journal isn't one of the pins this check reads, so a
        // restart journal or a departure refuses the whole
        // turnover with its journal left intact.
        self.refuse_pinned_record("turnover", &record)?;
        if record.lifecycle != "running" {
            return Err(fail(format!(
                "agent {name:?} is {}; nothing to turn over",
                record.lifecycle
            )));
        }
        {
            let root = self.configuration_root_for_record(&record, true)?;
            let (registry_required, selected, profiles) =
                crate::profiles::required_env_at(&root, record.profile.as_deref())?;
            crate::profiles::check_required_env(
                &record.harness,
                &crate::profiles::effective_environment(&[]),
                &registry_required,
                selected.as_ref(),
                &profiles,
            )?;
        }
        // A slot that's gone refuses while the old session still
        // serves the lane (#3328 review), not after a handoff was
        // asked for or the wrapper stopped. Past the switch the proof
        // isn't repeated here: the wrapper launch re-proves it, and a
        // `starting` turnover whose wrapper already runs the new
        // session must still be able to finish.
        if journal
            .as_ref()
            .is_none_or(|journal| matches!(field(journal, "phase"), "asking" | "captured"))
        {
            self.prove_recorded_headless_slot(&record)?;
        }
        let mut journal = match journal {
            Some(journal) => {
                prove_record(&record, &journal)?;
                journal
            }
            None => self.begin_turnover(&record, options, &journal_path)?,
        };
        if field(&journal, "phase") == "asking" {
            if options.no_ask || options.handoff_file.is_some() {
                let record = self.load(&name)?;
                prove_record(&record, &journal)?;
                self.convert_asking(&record, &mut journal, options, &journal_path)?;
            } else {
                self.ensure_request(&name, &mut journal, options, &journal_path)?;
                if let Some(unreadable) =
                    self.await_handoff(&name, &mut journal, options, &journal_path)?
                {
                    return Ok(json!({
                        "name": name,
                        "turned_over": false,
                        "phase": "asking",
                        "timed_out": true,
                        "handoff": journal["handoff_path"],
                        "message": format!(
                            "no complete handoff within {} s{}; {name} is unchanged. Rerun to wait again, pass --no-ask for a mechanical handoff, or --abort",
                            options.handoff_timeout.as_secs(),
                            unreadable.map_or_else(String::new, |reason| format!(" ({reason})"))
                        ),
                    }));
                }
            }
        }
        if field(&journal, "phase") == "captured" {
            prove_record(&self.load(&name)?, &journal)?;
            let text = read_handoff(&journal)?;
            journal.insert(
                "handoff_sha256".to_owned(),
                json!(sha256_hex(text.as_bytes())),
            );
            let harness = self.load(&name)?.harness;
            let mut session = mint_turnover_session(&harness)?;
            while session == field(&journal, "old_session") {
                session = mint_turnover_session(&harness)?;
            }
            journal.insert("new_session".to_owned(), json!(session));
            journal.insert("phase".to_owned(), json!("switching"));
            write_journal(&journal_path, &journal)?;
        }
        if field(&journal, "phase") == "switching" {
            self.switch_session(&name, &mut journal, options, &journal_path)?;
        }
        // The lifecycle lock comes out of the feeding, which already
        // held it, and stays through the judgement and the launch
        // (#3328 review). Clearing the mark and then letting the lock
        // go left a window in which a revive could launch the wrapper
        // this turnover was about to start, and this turnover would
        // then restart it. Every phase that reaches here has fed, so
        // the lock taken in the other arm is a backstop for a journal
        // shape that somehow didn't, not a second path. The turnover
        // lock stands outside it the whole time, which is the order
        // that lock documents, and nothing in a launch takes the
        // turnover, viewer or identity lock.
        let lock = if matches!(field(&journal, "phase"), "feeding" | "starting") {
            self.ensure_prompt(&name, &mut journal, &journal_path, &names)?
        } else {
            self.lock(&name)?
        };
        // `starting`: bring the wrapper back on the new session, accepting
        // a running one only where its status names that session. The
        // wrapper itself is judged, not the socket alone: a silent
        // socket under a held `headless.lock` is a wrapper starting or
        // stuck, or a holder, and restarting beside one isn't a start.
        let directory = self.directory(&name)?;
        let socket = hcontrol::socket_path(&directory);
        let new_session = field(&journal, "new_session").to_owned();
        let wrapper = match wrapper_state_at(&self.load(&name)?, &directory) {
            WrapperState::Alive(answer) => {
                drop(lock);
                prove_wrapper_session(&answer, &name, &new_session)?;
                json!({"already_running": true})
            }
            WrapperState::Blocked(reason) => {
                return Err(fail(format!(
                    "{reason}; the turnover journal is left intact"
                )))
            }
            WrapperState::Dead => {
                let started = self.start_wrapper_again(
                    &name,
                    journal.get("systemd_unit").and_then(Value::as_str),
                    lock,
                )?;
                let Some(answer) = wrapper_status(&socket, &name)? else {
                    return Err(fail(format!(
                        "the wrapper of {name:?} started and then left no status; \
                         the turnover journal is left intact"
                    )));
                };
                prove_wrapper_session(&answer, &name, &new_session)?;
                started
            }
        };
        prove_record(&self.load(&name)?, &journal)?;
        remove_journal(&journal_path)?;
        Ok(json!({
            "name": name,
            "turned_over": true,
            "old_session": journal["old_session"],
            "new_session": journal["new_session"],
            "handoff": journal["handoff_path"],
            "handoff_sha256": journal["handoff_sha256"],
            "handoff_kind": journal["handoff_kind"],
            "prompt_id": journal["prompt_id"],
            "wrapper": wrapper,
            "next": format!("agentctl console {name}"),
        }))
    }

    /// The handoff an operator supplied, read whole under the handoff bound
    /// before any effect: a readable link may name it, and it must resolve
    /// to a regular text file with a body.
    fn supplied_handoff(&self, source: &Path, nonce: &str) -> Result<String> {
        let Some(bytes) = checked_read(source, HANDOFF_BYTES, false, true, "handoff file")? else {
            return Err(fail(format!(
                "the handoff file {} is missing",
                agent_queue::error::display_path(source)
            )));
        };
        let text = String::from_utf8(bytes).map_err(|_| {
            fail(format!(
                "the handoff file {} is not UTF-8 text",
                agent_queue::error::display_path(source)
            ))
        })?;
        validate_handoff(&text, "file", nonce, source)?;
        Ok(text)
    }

    /// Write the journal of a new turnover, with its handoff captured already when the operator
    /// supplied one or asked for a mechanical one. An `asking` journal records its request
    /// identifier here, before [`Self::ensure_request`] queues anything.
    fn begin_turnover(
        &self,
        record: &AgentRecord,
        options: &TurnoverOptions,
        journal_path: &Path,
    ) -> Result<Map<String, Value>> {
        if record
            .extra
            .get("headless")
            .and_then(|spec| spec.get("takeover"))
            .is_some_and(|marker| !marker.is_null())
        {
            return Err(fail(format!(
                "agent {:?} is taken over or turning over; finish that first (agentctl handback {0}, or agentctl turnover {0})",
                record.name
            )));
        }
        if record.paused {
            return Err(fail(format!("agent {:?} is paused", record.name)));
        }
        if record
            .extra
            .get("headless")
            .and_then(Value::as_object)
            .is_none_or(|spec| !known_headless_spec(spec.get("schema")))
        {
            return Err(fail(format!(
                "headless agent {:?} has no wrapper spec object in its record",
                record.name
            )));
        }
        let old_session = record.headless_session()?;
        let handoffs =
            crate::lineage::handoffs_directory(&self.registry, &record.name).map_err(fail)?;
        let path = handoffs.join(format!("{}.md", next_handoff(&handoffs, 0)?));
        let nonce = claude::random_uuid().map_err(|error| fail(error.to_string()))?;
        let mut journal = Map::new();
        for (key, value) in [
            ("schema", json!(JOURNAL_SCHEMA)),
            ("name", json!(record.name)),
            ("token", json!(record.token)),
            ("old_session", json!(old_session)),
            ("nonce", json!(nonce)),
            ("handoff_path", json!(path.display().to_string())),
            ("started_at", json!(now_seconds())),
        ] {
            journal.insert(key.to_owned(), value);
        }
        if let Some(source) = &options.handoff_file {
            write_new_file(&path, &self.supplied_handoff(source, &nonce)?)?;
            journal.insert("handoff_kind".to_owned(), json!("file"));
            journal.insert("phase".to_owned(), json!("captured"));
        } else if options.no_ask {
            let text = self.mechanical_handoff(record, &old_session, None)?;
            validate_handoff(&text, "mechanical", &nonce, &path)?;
            write_new_file(&path, &text)?;
            journal.insert("handoff_kind".to_owned(), json!("mechanical"));
            journal.insert("phase".to_owned(), json!("captured"));
        } else {
            journal.insert("handoff_kind".to_owned(), json!("agent"));
            journal.insert("request_id".to_owned(), json!(request_id(&nonce)));
            journal.insert("phase".to_owned(), json!("asking"));
        }
        // The journal first, so a rerun after a crash finds the request it made.
        write_journal(journal_path, &journal)?;
        Ok(journal)
    }

    /// Honour `--no-ask` or `--handoff-file` in `asking` (#3041), the recovery
    /// a timeout promises: a supplied file is proved first, the known request
    /// is cancelled, a different handoff number is allocated so a turn still
    /// writing the old file cannot land in it, the replacement is written and
    /// synced, and only then is `captured` published.
    fn convert_asking(
        &self,
        record: &AgentRecord,
        journal: &mut Map<String, Value>,
        options: &TurnoverOptions,
        journal_path: &Path,
    ) -> Result<()> {
        let name = record.name.clone();
        let nonce = field(journal, "nonce").to_owned();
        let supplied = options
            .handoff_file
            .as_ref()
            .map(|source| self.supplied_handoff(source, &nonce))
            .transpose()?;
        if let Some(identifier) = self.known_request(&name, journal)? {
            journal.insert("request_id".to_owned(), json!(identifier));
            write_journal(journal_path, journal)?;
        }
        self.cancel_request(&name, journal, "turnover handoff replaced")?;
        let (kind, text) = match supplied {
            Some(text) => ("file", text),
            None => (
                "mechanical",
                self.mechanical_handoff(
                    record,
                    field(journal, "old_session"),
                    journal.get("request_id").and_then(Value::as_str),
                )?,
            ),
        };
        let handoffs = crate::lineage::handoffs_directory(&self.registry, &name).map_err(fail)?;
        let after = handoff_number(field(journal, "handoff_path"), &name).unwrap_or(0);
        let path = handoffs.join(format!("{}.md", next_handoff(&handoffs, after)?));
        validate_handoff(&text, kind, &nonce, &path)?;
        write_new_file(&path, &text)?;
        journal.insert("handoff_path".to_owned(), json!(path.display().to_string()));
        journal.insert("handoff_kind".to_owned(), json!(kind));
        journal.remove("timed_out");
        journal.insert("phase".to_owned(), json!("captured"));
        write_journal(journal_path, journal)
    }

    /// Make the recorded handoff request stand in the queue (#3041): repair
    /// it where no item or tombstone names it, wait where it is pending, in
    /// flight or processed, and name a cancelled or failed one with its
    /// remedies instead of waiting out a timeout on it. Queueing re-proves
    /// the record under the lifecycle lock, at the request's own lock rank,
    /// so a session that changed meanwhile is asked for nothing.
    fn ensure_request(
        &self,
        name: &str,
        journal: &mut Map<String, Value>,
        options: &TurnoverOptions,
        journal_path: &Path,
    ) -> Result<()> {
        let identifier = self
            .known_request(name, journal)?
            .unwrap_or_else(|| request_id(field(journal, "nonce")));
        if field(journal, "request_id") != identifier {
            journal.insert("request_id".to_owned(), json!(identifier));
            write_journal(journal_path, journal)?;
        }
        let root = self.queue(name)?;
        let nonce = field(journal, "nonce").to_owned();
        match presence(&root, &identifier)? {
            Presence::State(
                agent_queue::queue::MessageState::Pending
                | agent_queue::queue::MessageState::Inflight
                | agent_queue::queue::MessageState::Processed,
            ) => prove_request(&root, &identifier, &nonce),
            Presence::Tombstoned | Presence::State(agent_queue::queue::MessageState::Cancelled) => {
                Err(fail(format!(
                    "the handoff request {identifier} of {name:?} was cancelled; rerun with \
                 --no-ask for a mechanical handoff, or --abort"
                )))
            }
            Presence::State(agent_queue::queue::MessageState::Failed) => Err(fail(format!(
                "the handoff request {identifier} of {name:?} failed; rerun with --no-ask \
                 for a mechanical handoff, or --abort"
            ))),
            Presence::Absent => {
                // #2834: the urgent flag alone raises the rank, as the send
                // this request once went through did.
                let _rank = options
                    .interrupt
                    .then(|| self.raised_lock_rank(LockRank::Urgent));
                {
                    let _lock = self.lock(name)?;
                    crate::relay::assert_sender_current(self).map_err(fail)?;
                    let record = self.load(name)?;
                    prove_record(&record, journal)?;
                    if let Ok(answer) = hcontrol::request(
                        &hcontrol::socket_path(&self.directory(name)?),
                        &json!({"op": "status"}),
                        CONTROL_TIMEOUT,
                    ) {
                        if answer["ok"] == true {
                            prove_wrapper_session(&answer, name, field(journal, "old_session"))?;
                        }
                    }
                    self.enqueue_headless(
                        &root,
                        &handoff_request(name, Path::new(field(journal, "handoff_path")), &nonce),
                        Some(&identifier),
                        if options.interrupt {
                            "urgent"
                        } else {
                            "normal"
                        },
                        if options.interrupt {
                            "now"
                        } else {
                            "turn-boundary"
                        },
                        None,
                        false,
                        None,
                        // Asking for a handoff is a status request, not
                        // the handoff prompt the fresh session gets.
                        SendKind::StatusRequest,
                    )?;
                }
                let _ = self.wake(name);
                Ok(())
            }
        }
    }

    /// Wait until the handoff file ends with the nonce line and the agent is
    /// idle on the old session. `None` once `captured` stands; a timeout
    /// answers why the file could not be read, where it could not, and the
    /// journal then says so. A pause, a session change, a foreign mark, a
    /// request cancelled or failed meanwhile, a wrapper proved to run
    /// another session, and a nonce-only answer are refused at once; a file
    /// still being written, an unreadable one the agent may yet replace, and
    /// a wrapper between answers are waited on.
    fn await_handoff(
        &self,
        name: &str,
        journal: &mut Map<String, Value>,
        options: &TurnoverOptions,
        journal_path: &Path,
    ) -> Result<Option<Option<String>>> {
        let path = PathBuf::from(field(journal, "handoff_path"));
        let nonce = field(journal, "nonce").to_owned();
        let identifier = field(journal, "request_id").to_owned();
        let root = self.queue(name)?;
        let socket = hcontrol::socket_path(&self.directory(name)?);
        let deadline = Instant::now()
            .checked_add(options.handoff_timeout)
            .ok_or_else(|| fail("the handoff timeout is too large"))?;
        let mut unreadable = None;
        loop {
            prove_record(&self.load(name)?, journal)?;
            match presence(&root, &identifier)? {
                Presence::State(
                    agent_queue::queue::MessageState::Pending
                    | agent_queue::queue::MessageState::Inflight
                    | agent_queue::queue::MessageState::Processed,
                ) => {}
                Presence::Absent => {
                    return Err(fail(format!(
                        "the handoff request {identifier} of {name:?} disappeared; rerun \
                         agentctl turnover {name} to repair it"
                    )))
                }
                Presence::Tombstoned
                | Presence::State(agent_queue::queue::MessageState::Cancelled) => {
                    return Err(fail(format!(
                        "the handoff request {identifier} of {name:?} was cancelled; rerun \
                         with --no-ask for a mechanical handoff, or --abort"
                    )))
                }
                Presence::State(agent_queue::queue::MessageState::Failed) => {
                    return Err(fail(format!(
                        "the handoff request {identifier} of {name:?} failed; rerun with \
                         --no-ask for a mechanical handoff, or --abort"
                    )))
                }
            }
            let complete = match checked_read(&path, HANDOFF_BYTES, false, false, "handoff") {
                Ok(Some(bytes)) => match String::from_utf8(bytes) {
                    Ok(text) if ends_with_nonce(&text, &nonce) => {
                        validate_handoff(&text, "agent", &nonce, &path)?;
                        unreadable = None;
                        true
                    }
                    Ok(_) => false,
                    Err(_) => {
                        unreadable = Some(format!(
                            "the handoff {} is not UTF-8 text",
                            agent_queue::error::display_path(&path)
                        ));
                        false
                    }
                },
                Ok(None) => false,
                Err(error) => {
                    unreadable = Some(error.to_string());
                    false
                }
            };
            if complete {
                match hcontrol::request(&socket, &json!({"op": "status"}), CONTROL_TIMEOUT) {
                    Ok(answer) if answer["ok"] == true => {
                        prove_wrapper_session(&answer, name, field(journal, "old_session"))?;
                        if answer["busy"] == false && answer["current"].is_null() {
                            journal.insert("phase".to_owned(), json!("captured"));
                            journal.remove("timed_out");
                            write_journal(journal_path, journal)?;
                            return Ok(None);
                        }
                    }
                    Ok(_) => {}
                    Err(hcontrol::ClientError::NotRunning(_)) => {
                        // The handoff is whole and nothing runs the session: as idle as it gets.
                        journal.insert("phase".to_owned(), json!("captured"));
                        journal.remove("timed_out");
                        write_journal(journal_path, journal)?;
                        return Ok(None);
                    }
                    Err(_) => {}
                }
            }
            if Instant::now() >= deadline {
                journal.insert("timed_out".to_owned(), json!(true));
                write_journal(journal_path, journal)?;
                return Ok(Some(unreadable));
            }
            std::thread::sleep(Duration::from_millis(500));
        }
    }

    /// Fence the old session with the takeover mark, stop the wrapper, switch the record to the
    /// new session under that same mark, and record the lineage. The handoff
    /// is proved before the mark and the stop, and the record again under
    /// every lock that writes it.
    fn switch_session(
        &self,
        name: &str,
        journal: &mut Map<String, Value>,
        options: &TurnoverOptions,
        journal_path: &Path,
    ) -> Result<()> {
        read_handoff(journal)?;
        let record = self.load(name)?;
        let (session, mark) = prove_record(&record, journal)?;
        let old_session = field(journal, "old_session").to_owned();
        let new_session = field(journal, "new_session").to_owned();
        let nonce = field(journal, "nonce").to_owned();
        if session == old_session {
            // The last proof before the mark and the stop (#3328
            // review): asking for a handoff can take the whole timeout,
            // and a slot that went away meanwhile must refuse here,
            // with the old wrapper still serving, rather than at the
            // relaunch after the session already switched.
            self.prove_recorded_headless_slot(&record)?;
            let directory = self.directory(name)?;
            let socket = hcontrol::socket_path(&directory);
            // Judged as feeding and starting judge it (#3041): a refusing
            // or unreachable socket is named before a mark, a unit or a
            // stop, never read as no wrapper, and the stop itself refuses
            // a status or stop answer that is not `ok`.
            let answer = wrapper_status(&socket, name)?;
            if let Some(answer) = &answer {
                prove_wrapper_session(answer, name, &old_session)?;
            }
            if mark == Mark::Absent {
                let unit = answer
                    .as_ref()
                    .and_then(|answer| answer["wrapper_pid"].as_u64())
                    .and_then(systemd_unit)
                    .filter(|unit| plausible_unit(unit));
                journal.insert("systemd_unit".to_owned(), json!(unit));
                write_journal(journal_path, journal)?;
                let _lock = self.lock(name)?;
                let mut fenced = self.load(name)?;
                if prove_record(&fenced, journal)? != (old_session.clone(), Mark::Absent) {
                    return Err(fail(format!("agent {name:?} changed meanwhile")));
                }
                set_turnover_marker(&mut fenced, Some(turnover_marker(&nonce, unit.as_deref())))?;
                self.save(&fenced)?;
            }
            let takeover = TakeoverOptions {
                workspace: None,
                interrupt: options.interrupt,
                wait: options.wait,
                claude_bin: None,
            };
            if let Err(failure) = self.stop_wrapper_for_takeover(&directory, &takeover) {
                if !failure.stop_requested && mark == Mark::Absent {
                    // The wrapper still serves the old session: lift the fence, change nothing.
                    let _ = self.change_marker(name, &record.token, &nonce, |_| false);
                    return Err(failure.error);
                }
                return Err(fail(format!(
                    "{}; the turnover of {name} keeps its place: rerun agentctl turnover {name} once the wrapper has exited",
                    failure.error
                )));
            }
            prove_no_session_writers(
                name,
                &record.harness,
                &directory,
                &old_session,
                wrapper::session_writers,
            )?;
            read_handoff(journal)?;
            let _lock = self.lock(name)?;
            let mut switching = self.load(name)?;
            if prove_record(&switching, journal)? != (old_session.clone(), Mark::Ours) {
                return Err(fail(format!(
                    "agent {name:?} changed meanwhile; the turnover journal is left intact"
                )));
            }
            let Some(spec) = switching
                .extra
                .get_mut("headless")
                .and_then(Value::as_object_mut)
            else {
                return Err(fail(format!(
                    "headless agent {name:?} has no wrapper spec object in its record"
                )));
            };
            spec.insert("session".to_owned(), json!(new_session));
            // The headless session is this record's one conversation
            // selector by construction; any flat selector an older
            // writer left naming another id goes with the old session
            // (#1603 agentctl-orphaned-harness). The mark stays (#3041):
            // feeding clears it, once the prompt stands.
            switching.clear_session_selectors_differing_from(Some(&new_session));
            self.save(&switching)?;
        }
        // Repeats are recognised by the lineage, so a rerun after a crash writes these once.
        let mut ended = Map::new();
        for (key, value) in [
            ("kind", json!("ended")),
            ("reason", json!("turned-over")),
            ("token", json!(record.token)),
            ("harness", json!(record.harness)),
            ("session", json!(old_session)),
            ("cwd", json!(record.cwd)),
        ] {
            ended.insert(key.to_owned(), value);
        }
        let mut generation = Map::new();
        for (key, value) in [
            ("kind", json!("generation")),
            ("relation", json!("turnover")),
            ("token", json!(record.token)),
            ("harness", json!(record.harness)),
            ("session", json!(new_session)),
            ("cwd", json!(record.cwd)),
            (
                "predecessor",
                json!({"token": record.token, "session": old_session}),
            ),
            (
                "handoff",
                json!({"path": journal["handoff_path"], "sha256": journal["handoff_sha256"],
                       "kind": journal["handoff_kind"]}),
            ),
        ] {
            generation.insert(key.to_owned(), value);
        }
        if let Some(model) = &record.model {
            generation.insert("model".to_owned(), json!(model));
        }
        for entry in [ended, generation] {
            if let Err(error) = crate::lineage::append(&self.registry, name, entry) {
                eprintln!("agentctl: lineage of {name} not recorded: {error}");
            }
        }
        journal.insert("phase".to_owned(), json!("feeding"));
        write_journal(journal_path, journal)
    }

    /// Make the handoff prompt stand, then lift the fence (#3041). Under the
    /// lifecycle lock: the handoff and record are proved, a wrapper proved
    /// to run another session or not answering is refused, a pending,
    /// in-flight or processed prompt is proved whole, and a cancelled or
    /// failed one is refused with the journal and any mark as they were
    /// found. A journal with no mark is fenced again only where a prompt
    /// must be queued, before it is queued under its fixed identifier: a
    /// normal `starting`, whose mark is legitimately gone, gains no new
    /// mark from a refusal. Only once `starting` is durable is the mark
    /// cleared, so a supervisor can never drain waiting messages into the
    /// fresh session before the prompt stands. The lifecycle lock goes
    /// back to the caller, which judges and launches the wrapper under
    /// it (#3328 review).
    fn ensure_prompt(
        &self,
        name: &str,
        journal: &mut Map<String, Value>,
        journal_path: &Path,
        names: &[String],
    ) -> Result<LifecycleLock> {
        let text = read_handoff(journal)?;
        let nonce = field(journal, "nonce").to_owned();
        let identifier = prompt_id(&nonce);
        let root = self.queue(name)?;
        let lock = self.lock(name)?;
        let mut record = self.load(name)?;
        let (_, mark) = prove_record(&record, journal)?;
        let socket = hcontrol::socket_path(&self.directory(name)?);
        if let Some(answer) = wrapper_status(&socket, name)? {
            prove_wrapper_session(&answer, name, field(journal, "new_session"))?;
        }
        match presence(&root, &identifier)? {
            Presence::Absent => {
                if mark == Mark::Absent {
                    set_turnover_marker(
                        &mut record,
                        Some(turnover_marker(
                            &nonce,
                            journal.get("systemd_unit").and_then(Value::as_str),
                        )),
                    )?;
                    self.save(&record)?;
                }
                // Render the orientation once and journal it before
                // the prompt queues (owner 358): the successor is a
                // fresh conversation whose handoff is all it has, and
                // a rerun proves or re-queues exactly these words. A
                // standing prompt takes the branch below instead, so
                // an older build's prompt never gains one here.
                let orientation = match journal.get("orientation").and_then(Value::as_str) {
                    Some(text) => text.to_owned(),
                    None => {
                        let text = self.orientation_for_record(&record, name, false);
                        journal.insert("orientation".to_owned(), json!(text));
                        write_journal(journal_path, journal)?;
                        text
                    }
                };
                let path = PathBuf::from(field(journal, "handoff_path"));
                let prompt = handoff_prompt(
                    name,
                    &orientation,
                    field(journal, "old_session"),
                    &without_nonce(&text, &nonce),
                    &path,
                    field(journal, "handoff_sha256"),
                );
                self.enqueue_headless(
                    &root,
                    &prompt,
                    Some(&identifier),
                    "urgent",
                    "now",
                    None,
                    false,
                    None,
                    SendKind::Handoff,
                )?;
                // New work for the fresh session, newly queued under
                // the lifecycle lock this function holds. The record
                // reloads below, so the marker write can't resurrect
                // a stamp cleared here.
                self.clear_finished_for_new_work(&record, SendKind::Handoff);
            }
            Presence::State(
                agent_queue::queue::MessageState::Pending
                | agent_queue::queue::MessageState::Inflight
                | agent_queue::queue::MessageState::Processed,
            ) => prove_prompt(&root, &identifier, journal, &text, names)?,
            Presence::Tombstoned | Presence::State(agent_queue::queue::MessageState::Cancelled) => {
                return Err(fail(format!(
                    "the handoff prompt {identifier} of {name:?} was cancelled; \
                     the turnover journal is left intact"
                )))
            }
            Presence::State(agent_queue::queue::MessageState::Failed) => {
                return Err(fail(format!(
                    "the handoff prompt {identifier} of {name:?} failed; \
                     the turnover journal is left intact"
                )))
            }
        }
        journal.insert("prompt_id".to_owned(), json!(identifier));
        journal.insert("phase".to_owned(), json!("starting"));
        write_journal(journal_path, journal)?;
        let mut record = self.load(name)?;
        prove_record(&record, journal)?;
        set_turnover_marker(&mut record, None)?;
        self.save(&record)?;
        Ok(lock)
    }

    /// Start the wrapper again: its systemd unit restarted when it ran in one, otherwise
    /// the ordinary relaunch. Restart is the load-bearing word (#3328 review): the stopped
    /// wrapper dropped its lock inside `wrapper::run`, so this turnover could switch the
    /// session while the unit's main process still joins a slot-owner bind wrkslots hasn't
    /// answered. A start would no-op beside that active unit, and its clean exit would
    /// leave nothing for `Restart=on-failure` to revive.
    fn start_wrapper_again(
        &self,
        agent_name: &str,
        unit: Option<&str>,
        lock: LifecycleLock,
    ) -> Result<Value> {
        // A turnover is an explicit relaunch: clear any recorded stop first, or the
        // unit-started wrapper would honor it and exit at once (#2695). (A wrapper
        // that completed the turnover's own stop already cleared it; this covers a
        // stop it accepted and died holding, and older wrappers.)
        hcontrol::clear_stop_marker(&self.directory(agent_name)?)
            .map_err(|error| fail(format!("{agent_name}: clear the recorded stop: {error}")))?;
        let mut unit_error = None;
        if let Some(unit) = unit {
            match restart_headless_unit(unit) {
                Ok(()) => {
                    self.wait_for_unit_wrapper(agent_name, unit, lock)?;
                    return Ok(json!({"systemd_unit": unit}));
                }
                Err(error) => unit_error = Some(error),
            }
        }
        let pid = self.launch_wrapper(agent_name, lock)?;
        Ok(
            json!({"pid": pid, "systemd_unit_failed": unit.map(|unit| json!({"unit": unit, "error": unit_error}))}),
        )
    }
}

/// Muse serve expects a UUIDv7 session id (#3473): turnover handed
/// lead-449 a v4 one, and the fresh wrapper crash-looped on invalid
/// `session/start` until the unit hit its start limit. The other
/// harnesses turnover can move take the random UUID they always did,
/// and interactive Muse never sees a chosen id at all, since its
/// fresh arguments ignore the conversation.
fn mint_turnover_session(harness: &str) -> Result<String> {
    if harness == "muse" {
        Ok(crate::headless::muse::uuid_v7())
    } else {
        claude::random_uuid().map_err(|error| fail(error.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OLD: &str = "11111111-1111-4111-8111-111111111111";
    const NEW: &str = "22222222-2222-4222-8222-222222222222";
    const NONCE: &str = "33333333-3333-4333-8333-333333333333";

    fn scratch(label: &str) -> PathBuf {
        static SEQUENCE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let directory = std::env::temp_dir().join(format!(
            "agentctl-turnover-{label}-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        fs::create_dir_all(&directory).unwrap();
        directory
    }

    #[test]
    fn a_muse_turnover_mints_a_uuidv7_session() {
        let session = mint_turnover_session("muse").unwrap();
        assert_eq!(session.len(), 36);
        assert_eq!(&session[14..15], "7", "{session}");
        assert!(
            hl::adapter::adapter_for("muse")
                .unwrap()
                .valid_session_id(&session),
            "{session}"
        );
        // The other harnesses keep their random UUID, and no two
        // mints collide in the ordinary run.
        let claude = mint_turnover_session("claude").unwrap();
        assert!(
            hl::adapter::adapter_for("claude")
                .unwrap()
                .valid_session_id(&claude),
            "{claude}"
        );
        assert_ne!(session, mint_turnover_session("muse").unwrap());
    }

    #[test]
    fn turnover_checks_the_bound_antigravity_writer() {
        let directory = scratch("agy-writer");
        let adapter = hl::adapter::adapter_for("agy").unwrap();
        let adapter = adapter.for_run(&directory, OLD).unwrap().unwrap();
        adapter.record_init_session(NEW).unwrap();

        let error = prove_no_session_writers("agy-test", "agy", &directory, OLD, |session| {
            assert_eq!(session, NEW);
            vec![wrapper::SessionWriter {
                pid: 123,
                program: "agy".to_owned(),
            }]
        })
        .unwrap_err()
        .to_string();
        assert!(
            error.contains("123 (agy)") && error.contains(NEW),
            "{error}"
        );
        prove_no_session_writers("agy-test", "agy", &directory, OLD, |_| Vec::new()).unwrap();
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn the_request_names_the_file_the_nonce_and_the_owners_three_parts() {
        let text = handoff_request(
            "cl-foo",
            Path::new("/r/.lineage/cl-foo/handoffs/1.md"),
            "n-1",
        );
        assert!(
            text.starts_with("[from agentctl-turnover via agentctl]\n"),
            "{text}"
        );
        assert!(text.contains("/r/.lineage/cl-foo/handoffs/1.md"));
        assert!(text.contains("<!-- agentctl-turnover n-1 -->"));
        for part in [
            "Purpose",
            "State of the work",
            "Standing rules",
            "original brief",
        ] {
            assert!(text.contains(part), "{part}: {text}");
        }
        let prompt = handoff_prompt(
            "cl-foo",
            "ORIENTATION",
            "old-1",
            "the handoff",
            Path::new("/h.md"),
            "d",
        );
        // The header stays first (it makes the prompt non-batchable),
        // the orientation follows it, and the handoff still ends it.
        assert_eq!(
            prompt,
            "[from agentctl-turnover via agentctl]\nORIENTATION\n\nYou are cl-foo. You \
             continue the work of this agent's previous session (old-1), which was turned \
             over to you. Its handoff follows, and it is all you have of that session. \
             Messages that were still waiting for it come after this one.\n\nthe handoff"
        );
        let long = "x".repeat(INLINE_HANDOFF_BYTES + 1);
        let prompt = handoff_prompt(
            "cl-foo",
            "ORIENTATION",
            "old-1",
            &long,
            Path::new("/h.md"),
            "abc",
        );
        assert!(
            prompt.contains("from /h.md") && prompt.contains("sha256 abc"),
            "{prompt}"
        );
        assert_eq!(
            without_nonce("a\nb\n<!-- agentctl-turnover n-1 -->\n", "n-1"),
            "a\nb"
        );
        assert_eq!(request_id(NONCE), format!("turnover-request-{NONCE}"));
        assert_eq!(prompt_id(NONCE), format!("turnover-{NONCE}"));
    }

    #[test]
    fn handoff_numbers_follow_the_largest_one_and_fail_closed() {
        let directory = scratch("numbers");
        assert_eq!(next_handoff(&directory, 0).unwrap(), 1);
        assert_eq!(
            next_handoff(&directory, 4).unwrap(),
            5,
            "a replacement number"
        );
        fs::write(directory.join("1.md"), "a").unwrap();
        fs::write(directory.join("7.md"), "b").unwrap();
        fs::write(directory.join("notes.txt"), "c").unwrap();
        fs::write(directory.join("0.md"), "d").unwrap();
        assert_eq!(next_handoff(&directory, 0).unwrap(), 8);
        assert!(next_handoff(&directory.join("missing"), 0).is_err());
        fs::write(directory.join(format!("{}.md", u64::MAX)), "e").unwrap();
        assert!(next_handoff(&directory, 0).is_err(), "no overflow to one");
        fs::remove_file(directory.join(format!("{}.md", u64::MAX))).unwrap();
        fs::write(directory.join("99999999999999999999999.md"), "f").unwrap();
        assert!(next_handoff(&directory, 0).is_err());
        fs::remove_dir_all(directory).unwrap();
    }

    fn journal(phase: &str) -> Map<String, Value> {
        let mut journal = Map::new();
        for (key, value) in [
            ("schema", json!(JOURNAL_SCHEMA)),
            ("name", json!("to-turn")),
            ("token", json!("token-1")),
            ("old_session", json!(OLD)),
            ("nonce", json!(NONCE)),
            (
                "handoff_path",
                json!("/old/registry/.lineage/to-turn/handoffs/3.md"),
            ),
            ("started_at", json!(1.5)),
            ("handoff_kind", json!("agent")),
            ("request_id", json!(request_id(NONCE))),
            ("phase", json!(phase)),
            ("future_key", json!({"kept": true})),
        ] {
            journal.insert(key.to_owned(), value);
        }
        if matches!(phase, "switching" | "feeding" | "starting") {
            journal.insert("new_session".to_owned(), json!(NEW));
            journal.insert("handoff_sha256".to_owned(), json!("a".repeat(64)));
            journal.insert("systemd_unit".to_owned(), json!(null));
        }
        if phase == "starting" {
            journal.insert("prompt_id".to_owned(), json!(prompt_id(NONCE)));
        }
        journal
    }

    fn judged(journal: &mut Map<String, Value>) -> Result<()> {
        validate_journal(journal, Path::new("/current"), "to-turn", &|session| {
            claude::is_uuid(session)
        })
    }

    #[test]
    fn one_journal_shape_per_phase_is_proved_and_unknown_keys_kept() {
        for phase in ["asking", "captured", "switching", "feeding", "starting"] {
            let mut valid = journal(phase);
            judged(&mut valid).unwrap_or_else(|error| panic!("{phase}: {error}"));
            assert_eq!(
                valid["handoff_path"], "/current/.lineage/to-turn/handoffs/3.md",
                "derived under the current registry"
            );
            assert_eq!(valid["future_key"], json!({"kept": true}));
        }
        // Legacy shapes: no request identifier, a generated one, no unit.
        let mut legacy = journal("asking");
        legacy.remove("request_id");
        judged(&mut legacy).unwrap();
        legacy.insert("request_id".to_owned(), json!("00000000000000000001-4242"));
        judged(&mut legacy).unwrap();
        let mut legacy = journal("feeding");
        legacy.remove("systemd_unit");
        legacy.remove("request_id");
        judged(&mut legacy).unwrap();
        for phase in ["feeding", "starting"] {
            let mut oriented = journal(phase);
            oriented.insert("orientation".into(), json!("the orientation"));
            judged(&mut oriented).unwrap_or_else(|error| panic!("{phase}: {error}"));
        }
        // An older build captured a whole handoff whose wrapper had
        // exited without dropping the timeout's flag, and it rode through
        // every later phase: honest in each, and dropped.
        for phase in ["captured", "switching", "feeding", "starting"] {
            let mut legacy = journal(phase);
            legacy.insert("timed_out".to_owned(), json!(true));
            judged(&mut legacy).unwrap_or_else(|error| panic!("{phase}: {error}"));
            assert!(!legacy.contains_key("timed_out"), "{phase}");
        }

        let mut damaged: Vec<(&str, Map<String, Value>)> = Vec::new();
        let mut case =
            |label: &'static str, phase: &str, change: &dyn Fn(&mut Map<String, Value>)| {
                let mut journal = journal(phase);
                change(&mut journal);
                damaged.push((label, journal));
            };
        case("unknown phase", "starting", &|j| {
            j.insert("phase".into(), json!("done"));
        });
        case("phase not string", "asking", &|j| {
            j.insert("phase".into(), json!(1));
        });
        case("another name", "asking", &|j| {
            j.insert("name".into(), json!("other"));
        });
        case("empty token", "asking", &|j| {
            j.insert("token".into(), json!(""));
        });
        case("bad nonce", "asking", &|j| {
            j.insert("nonce".into(), json!("n-1"));
        });
        case("empty old", "asking", &|j| {
            j.insert("old_session".into(), json!(""));
        });
        case("bad kind", "captured", &|j| {
            j.insert("handoff_kind".into(), json!("wish"));
        });
        case("asking mechanical", "asking", &|j| {
            j.insert("handoff_kind".into(), json!("mechanical"));
        });
        case("bad time", "asking", &|j| {
            j.insert("started_at".into(), json!(-1));
        });
        case("time text", "asking", &|j| {
            j.insert("started_at".into(), json!("now"));
        });
        case("arbitrary handoff", "asking", &|j| {
            j.insert("handoff_path".into(), json!("/etc/passwd"));
        });
        case("another handoff", "asking", &|j| {
            j.insert(
                "handoff_path".into(),
                json!("/r/.lineage/other/handoffs/3.md"),
            );
        });
        case("zero handoff", "asking", &|j| {
            j.insert(
                "handoff_path".into(),
                json!("/r/.lineage/to-turn/handoffs/0.md"),
            );
        });
        case("padded handoff", "asking", &|j| {
            j.insert(
                "handoff_path".into(),
                json!("/r/.lineage/to-turn/handoffs/03.md"),
            );
        });
        case("another request", "asking", &|j| {
            j.insert("request_id".into(), json!("someone-elses-message"));
        });
        case("prompt as request", "asking", &|j| {
            j.insert("request_id".into(), json!(prompt_id(NONCE)));
        });
        case("new before switch", "captured", &|j| {
            j.insert("new_session".into(), json!(NEW));
        });
        case("timed out mechanical", "captured", &|j| {
            j.insert("handoff_kind".into(), json!("mechanical"));
            j.insert("timed_out".into(), json!(true));
        });
        case("timed out text", "asking", &|j| {
            j.insert("timed_out".into(), json!("yes"));
        });
        case("empty new", "switching", &|j| {
            j.insert("new_session".into(), json!(""));
        });
        case("equal sessions", "switching", &|j| {
            j.insert("new_session".into(), json!(OLD));
        });
        case("bad digest", "feeding", &|j| {
            j.insert("handoff_sha256".into(), json!("A".repeat(64)));
        });
        case("arbitrary unit", "switching", &|j| {
            j.insert("systemd_unit".into(), json!("sshd.service"));
        });
        case("unit path", "switching", &|j| {
            j.insert(
                "systemd_unit".into(),
                json!("agentctl-headless-../x.service"),
            );
        });
        case("prompt in feeding", "feeding", &|j| {
            j.insert("prompt_id".into(), json!(prompt_id(NONCE)));
        });
        case("another prompt", "starting", &|j| {
            j.insert("prompt_id".into(), json!("turnover-other"));
        });
        case("no prompt", "starting", &|j| {
            j.remove("prompt_id");
        });
        case("orientation before feeding", "switching", &|j| {
            j.insert("orientation".into(), json!("words"));
        });
        case("empty orientation", "feeding", &|j| {
            j.insert("orientation".into(), json!(""));
        });
        case("orientation not text", "starting", &|j| {
            j.insert("orientation".into(), json!(1));
        });
        for (label, mut journal) in damaged {
            assert!(judged(&mut journal).is_err(), "{label} was accepted");
        }
    }

    #[test]
    fn a_standing_prompt_is_proved_whole_and_a_replaced_request_is_not_counted() {
        let directory = scratch("prompt");
        let root = directory.join("queue");
        let lane = root.join("inbox.v2");
        fs::create_dir_all(&lane).unwrap();
        for path in [&root, &lane] {
            fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
        }
        let mut journal = journal("feeding");
        judged(&mut journal).unwrap();
        let identifier = prompt_id(NONCE);
        let names = vec!["to-turn".to_owned(), "old-name".to_owned()];
        let put = |text: &str| {
            fs::write(
                lane.join(format!("{identifier}.json")),
                serde_json::to_string(&json!({
                    "id": identifier, "text": text, "queued_at": 1.5,
                }))
                .unwrap(),
            )
            .unwrap();
        };
        let handoff_path = field(&journal, "handoff_path").to_owned();
        let stored =
            |name: &str, orientation: Option<&str>, handoff: &str, digest: Option<&str>| {
                crate::agent::with_shown_note(
                    &prompt_text(
                        name,
                        orientation,
                        OLD,
                        &without_nonce(handoff, NONCE),
                        Path::new(&handoff_path),
                        digest,
                    ),
                    Some(&identifier),
                )
                .into_owned()
            };
        // The queue's shown-controls transform, under either known name.
        let handoff = format!("body \u{1b} here\n{}\n", nonce_line(NONCE));
        for name in ["to-turn", "old-name"] {
            put(&stored(name, None, &handoff, Some(&"a".repeat(64))));
            prove_prompt(&root, &identifier, &journal, &handoff, &names)
                .unwrap_or_else(|error| panic!("{name}: {error}"));
        }
        // A truncated body and an unknown name, openings and all.
        let handoff = "the handoff\n";
        let whole = stored("to-turn", None, handoff, Some(&"a".repeat(64)));
        put(&whole[..whole.len() - 3]);
        assert!(prove_prompt(&root, &identifier, &journal, handoff, &names).is_err());
        put(&stored(
            "someone-else",
            None,
            handoff,
            Some(&"a".repeat(64)),
        ));
        assert!(prove_prompt(&root, &identifier, &journal, handoff, &names).is_err());
        // A long prompt in this build's shape and an older build's.
        let handoff = "x".repeat(INLINE_HANDOFF_BYTES + 1);
        for digest in [Some("a".repeat(64)), None] {
            put(&stored("old-name", None, &handoff, digest.as_deref()));
            prove_prompt(&root, &identifier, &journal, &handoff, &names).unwrap();
        }
        // Owner 358, both directions. A prompt an older build fed,
        // written out by hand rather than rendered, still proves
        // under a journal with no orientation and under one this
        // build journalled, so a turnover mid-feeding when the new
        // build lands finishes instead of refusing its own prompt.
        let handoff = "the handoff\n";
        let legacy = format!(
            "[from agentctl-turnover via agentctl]\nYou are to-turn. You continue the work \
             of this agent's previous session ({OLD}), which was turned over to you. Its \
             handoff follows, and it is all you have of that session. Messages that were \
             still waiting for it come after this one.\n\nthe handoff"
        );
        put(&legacy);
        prove_prompt(&root, &identifier, &journal, handoff, &names).unwrap();
        let orientation = crate::orientation::render(
            Some("to-turn"),
            Some("lead"),
            &crate::orientation::default_markers(),
            false,
        );
        journal.insert("orientation".into(), json!(orientation));
        judged(&mut journal).unwrap();
        prove_prompt(&root, &identifier, &journal, handoff, &names).unwrap();
        // This build's prompt proves by the journalled words, and a
        // different orientation under the same identifier doesn't.
        put(&stored(
            "to-turn",
            Some(&orientation),
            handoff,
            Some(&"a".repeat(64)),
        ));
        prove_prompt(&root, &identifier, &journal, handoff, &names).unwrap();
        put(&stored(
            "to-turn",
            Some("someone else's words"),
            handoff,
            Some(&"a".repeat(64)),
        ));
        assert!(prove_prompt(&root, &identifier, &journal, handoff, &names).is_err());
        // The three shapes, long, under a journalled orientation: a
        // downgrade that queued either legacy shape still proves,
        // while the oriented-but-digestless cross no build writes
        // doesn't.
        let handoff = "x".repeat(INLINE_HANDOFF_BYTES + 1);
        for (words, digest) in [
            (Some(orientation.as_str()), Some("a".repeat(64))),
            (None, Some("a".repeat(64))),
            (None, None),
        ] {
            put(&stored("to-turn", words, &handoff, digest.as_deref()));
            prove_prompt(&root, &identifier, &journal, &handoff, &names).unwrap();
        }
        put(&stored("to-turn", Some(&orientation), &handoff, None));
        assert!(
            prove_prompt(&root, &identifier, &journal, &handoff, &names).is_err(),
            "no build writes an oriented prompt without a digest"
        );
        fs::remove_dir_all(directory).unwrap();

        assert_eq!(
            queued_count(
                Ok(vec!["request".to_owned(), "waiting".to_owned()]),
                Some("request")
            ),
            "1",
            "a request a drain's lock left tombstoned still pending"
        );
        assert_eq!(queued_count(Ok(vec!["waiting".to_owned()]), None), "1");
        assert!(queued_count(Err(agent_queue::Error::invalid("gone")), None)
            .starts_with("unavailable ("));
    }

    #[test]
    fn checked_reads_refuse_links_pipes_modes_and_oversize() {
        let directory = scratch("reads");
        let file = directory.join("handoff.md");
        fs::write(&file, "body").unwrap();
        assert_eq!(
            checked_read(&file, 16, false, false, "handoff").unwrap(),
            Some(b"body".to_vec())
        );
        assert!(
            checked_read(&directory.join("missing"), 16, false, false, "handoff")
                .unwrap()
                .is_none()
        );
        assert!(
            checked_read(&file, 3, false, false, "handoff").is_err(),
            "oversize"
        );
        let link = directory.join("link.md");
        std::os::unix::fs::symlink(&file, &link).unwrap();
        assert!(
            checked_read(&link, 16, false, false, "handoff").is_err(),
            "internal link"
        );
        assert_eq!(
            checked_read(&link, 16, false, true, "handoff file").unwrap(),
            Some(b"body".to_vec()),
            "a supplied source may be a readable link"
        );
        let pipe = directory.join("pipe");
        assert!(std::process::Command::new("mkfifo")
            .arg(&pipe)
            .status()
            .unwrap()
            .success());
        assert!(
            checked_read(&pipe, 16, false, false, "handoff").is_err(),
            "pipe, no hang"
        );
        assert!(checked_read(&directory, 16, false, false, "handoff").is_err());
        fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(
            checked_read(&file, 16, true, false, "turnover journal").is_err(),
            "a journal is private"
        );
        assert!(
            checked_read(&file, 16, false, false, "handoff").is_ok(),
            "an agent handoff under a normal umask stands"
        );
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
        fs::hard_link(&file, directory.join("hard.md")).unwrap();
        assert!(checked_read(&file, 16, true, false, "turnover journal").is_err());
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn a_journal_is_strict_json_and_a_handoff_has_a_body() {
        let directory = scratch("strict");
        let path = directory.join("turnover.json");
        fs::write(
            &path,
            format!(
                "{{\"schema\": \"{JOURNAL_SCHEMA}\", \"phase\": \"asking\", \"phase\": \"starting\"}}"
            ),
        )
        .unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        assert!(read_journal(&path).is_err(), "duplicate keys");
        fs::write(
            &path,
            "x".repeat(usize::try_from(JOURNAL_BYTES).unwrap() + 1),
        )
        .unwrap();
        assert!(read_journal(&path).is_err(), "oversize journal");
        let handoff = Path::new("/h.md");
        assert!(validate_handoff("", "file", NONCE, handoff).is_err());
        assert!(validate_handoff(" \n", "mechanical", NONCE, handoff).is_err());
        assert!(
            validate_handoff(&format!("{}\n", nonce_line(NONCE)), "agent", NONCE, handoff).is_err(),
            "nonce only"
        );
        assert!(
            validate_handoff("body\n", "agent", NONCE, handoff).is_err(),
            "no nonce"
        );
        assert!(validate_handoff(
            &format!("body\n{}\n\n", nonce_line(NONCE)),
            "agent",
            NONCE,
            handoff
        )
        .is_ok());
        assert!(validate_handoff("body", "file", NONCE, handoff).is_ok());
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn a_mechanical_handoff_quotes_only_the_old_session() {
        let event = |seq: u64, kind: &str, session: Option<&str>, text: &str| events::Event {
            v: 1,
            seq,
            id: format!("evt-1-{seq}"),
            ts: seq,
            agent: "to-turn".to_owned(),
            generation: 1,
            session: session.map(str::to_owned),
            turn: seq,
            causation: None,
            kind: kind.to_owned(),
            data: json!({"text": text}),
        };
        let events = vec![
            event(1, "assistant.text", Some(OLD), "old one"),
            event(2, "assistant.text", Some(NEW), "predecessor or successor"),
            event(3, "assistant.text", None, "no session"),
            event(4, "tool.completed", Some(OLD), "not assistant"),
            event(5, "assistant.text", Some(OLD), "old two"),
        ];
        assert_eq!(mechanical_messages(&events, OLD), ["old one", "old two"]);
        assert!(mechanical_messages(&events, NONCE).is_empty());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn mechanical_git_work_is_bounded_and_names_what_it_left_out() {
        let directory = scratch("git");
        let fake = directory.join("git");
        fs::write(
            &fake,
            "#!/usr/bin/env python3\nimport sys\nif sys.argv[3] == 'status':\n    sys.stdout.write('x' * 40000)\nelse:\n    sys.stderr.write('no log here\\n')\n    raise SystemExit(3)\n",
        )
        .unwrap();
        fs::set_permissions(&fake, fs::Permissions::from_mode(0o700)).unwrap();
        let summary = git_summary_with(
            fake.to_str().unwrap(),
            directory.to_str().unwrap(),
            Duration::from_secs(10),
        );
        assert!(
            summary.contains("[truncated: 40000 bytes in all]"),
            "{summary}"
        );
        assert!(summary.contains("(unavailable: git log"), "{summary}");
        assert!(summary.contains("no log here"), "{summary}");
        assert!(summary.len() < 40_000);
        fs::write(
            &fake,
            "#!/usr/bin/env python3\nimport time\ntime.sleep(30)\n",
        )
        .unwrap();
        let started = Instant::now();
        let summary = git_summary_with(
            fake.to_str().unwrap(),
            directory.to_str().unwrap(),
            Duration::from_millis(100),
        );
        assert!(summary.contains("(unavailable:"), "{summary}");
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "a wedged git held the handoff: {:?}",
            started.elapsed()
        );
        let summary = git_summary_with(
            "/nonexistent/agentctl-git",
            directory.to_str().unwrap(),
            Duration::from_secs(1),
        );
        assert!(summary.contains("(unavailable:"), "{summary}");
        fs::remove_dir_all(directory).unwrap();
    }
}
