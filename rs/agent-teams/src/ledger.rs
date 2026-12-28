//! The receiver ledger (the durable seen-set) and `accept`: atomic claim
//! before hand-over, fences, and crash recovery (design sections 8.3, 8.4
//! and 9.2). One file per ID under `teams.d/<team>/ledger/`.

use crate::deliver::{Deliverer, Handover};
use crate::envelope::{check_envelope, envelope_sender, sha256_hex};
use crate::jsonfile::{
    create_private_dir_all, write_json_atomic, write_new, write_new_atomic, DataResult,
};
use crate::model::Declaration;
use crate::timeutil::{age_text, format_rfc3339_ms, now_unix_ms, parse_rfc3339_ms};
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};

/// Where a team's ledger lives.
pub fn ledger_dir(state: &Path, team: &str) -> PathBuf {
    state.join("teams.d").join(team).join("ledger")
}

/// Path of one ledger entry.
pub fn entry_path(state: &Path, team: &str, id: &str) -> PathBuf {
    ledger_dir(state, team).join(format!("{id}.json"))
}

/// Whether a directory entry name is exactly `<message-id>.json` (not a
/// backup `<id>.json.<stamp>` left by an atomic rewrite, nor a temp file).
/// Directory scans must use this: backups parse as stale entries and would
/// otherwise be walked, listed, or superseded a second time (live-trial
/// finding, 2026-10-25: pump walked the same outbox entry twice).
pub fn is_entry_file_name(name: &str) -> bool {
    name.strip_suffix(".json")
        .is_some_and(crate::envelope::valid_message_id)
}

/// Read a ledger entry, if present. A pure read: never recovers (section 9.2).
/// An ID with path separators never reaches a path join (#2566 review):
/// callers resolve raw peer IDs to their minted local ID first.
pub fn read_entry(state: &Path, team: &str, id: &str) -> Option<Value> {
    if id.contains(['/', '\\']) || id.contains("..") {
        return None;
    }
    let text = fs::read_to_string(entry_path(state, team, id)).ok()?;
    serde_json::from_str(&text).ok()
}

/// The state recorded in an entry, if any.
pub fn entry_state(entry: &Value) -> &str {
    entry.get("state").and_then(Value::as_str).unwrap_or("?")
}

/// Take the ledger's short lock (never the queue's delivery lock).
fn lock_ledger(dir: &Path) -> DataResult<fs::File> {
    use fs2::FileExt;
    fs::create_dir_all(dir)?;
    let file = fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(dir.join(".ledger.lock"))?;
    file.lock_exclusive()?;
    Ok(file)
}

fn unlock(file: fs::File) {
    let _ = fs2::FileExt::unlock(&file);
}

/// How strongly the route named the peer (#3115 mesh-relay-auth).
///
/// `Key` is a dedicated key's forced command: `ssh enroll` writes both
/// `--peer` and `--peer-auth key` into the `authorized_keys` line, so
/// the key's holder chooses neither. Every other route is `Asserted`,
/// including an owner's ssh configuration and a command route, because
/// the caller runs `serve` through an ordinary shell or its equivalent
/// and names the peer itself. That distinction is not a boundary
/// against shell access, which is already account access; it is what
/// stops a peer who holds only a restricted key, or only a route, from
/// vouching for a third host by naming it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PeerAuth {
    /// A dedicated key's forced command named the peer.
    Key,
    /// The caller named the peer itself.
    Asserted,
}

impl PeerAuth {
    /// Parse `serve --peer-auth`; anything else is not a spelling here.
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "key" => Some(Self::Key),
            "asserted" => Some(Self::Asserted),
            _ => None,
        }
    }
}

/// One hub hop, as section 11.6 records it. The trace is
/// envelope-supplied, so the fields say only what the hub claims; the
/// receiver binds them to its authenticated peer before it believes
/// any of them.
#[derive(Debug, Clone)]
struct RelayHop {
    relay: String,
    from_peer: String,
    peer_auth: PeerAuth,
}

/// Read `relay_trace` whole (#3115). Absent and empty both mean a
/// direct envelope. Anything else must be exactly one well-formed
/// record: reading only the first hop, as `serve` used to, honoured a
/// two-hop trace whose first hop was the accepted hub, and a trace
/// that did not parse read as no trace at all.
fn relay_hop(envelope: &Value) -> Result<Option<RelayHop>, String> {
    let Some(trace) = envelope.get("relay_trace") else {
        return Ok(None);
    };
    let Some(hops) = trace.as_array() else {
        return Err("relay_trace is not a list of hops".to_string());
    };
    if hops.is_empty() {
        return Ok(None);
    }
    if hops.len() != 1 {
        return Err(format!(
            "relay_trace has {} hops; exactly one relay is allowed",
            hops.len()
        ));
    }
    let hop = &hops[0];
    if !hop.is_object() {
        return Err("relay_trace hop is not a record".to_string());
    }
    let field = |name: &str| -> Result<String, String> {
        hop.get(name)
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
            .ok_or_else(|| format!("relay_trace hop has no {name}"))
    };
    let received_at = field("received_at")?;
    if parse_rfc3339_ms(&received_at).is_none() {
        return Err("relay_trace hop received_at is not a timestamp".to_string());
    }
    Ok(Some(RelayHop {
        relay: field("relay")?,
        from_peer: field("from_peer")?,
        peer_auth: PeerAuth::parse(&field("peer_auth")?)
            .ok_or_else(|| "relay_trace hop peer_auth is not key or asserted".to_string())?,
    }))
}

/// Context for one `accept` on the receiving host.
pub struct AcceptContext<'a> {
    /// State directory root.
    pub state: &'a Path,
    /// This host's key.
    pub this_host: &'a str,
    /// Declaration of the receiving team.
    pub declaration: &'a Declaration,
    /// Route the envelope arrived by (rendered and recorded).
    pub via: &'a str,
    /// How the sender was proved, as rendered.
    pub proof_note: &'a str,
    /// Host the route named as the peer; empty when unknown. A direct
    /// envelope must claim this host as `from.host`. The ledger reads
    /// `relay_trace` itself on every path in, so no caller can drop or
    /// truncate a trace by forgetting to pass it along (#3115).
    pub peer_host: &'a str,
    /// How strongly the route named that peer. Only `Key` may carry a
    /// relayed envelope, because only then did something other than
    /// the caller choose the hub's name.
    pub peer_auth: PeerAuth,
    /// Arrived by the chat relay: the same-host coordinator fallback never
    /// applies, because a relay peer's asserted `from.host` must not turn
    /// it into a local coordinator.
    pub via_chat_relay: bool,
    /// Why this envelope was not delivered to the speaker it named
    /// (#3135 org-move-team-speaker), from the envelope-aware
    /// deliverer constructor. Rendered as a warning line under the
    /// tag, so a revoked, unknown or unverifiable speaker address
    /// reaches the coordinator loudly rather than being lost.
    pub routing_warning: Option<String>,
}

/// The answer `accept` gives.
#[derive(Debug, Clone)]
pub struct AcceptAnswer {
    /// `accepted` only for a proved hand-over in this call (#863
    /// relay-mirror-rewalk); otherwise `known`, `refused`, `conflict`,
    /// `route-refused`, or `undeliverable`.
    pub outcome: String,
    /// Ledger state after the call, when an entry exists.
    pub state: Option<String>,
    /// Detail for the sender's log.
    pub detail: String,
    /// Receiver findings (for example `hook-only`).
    pub findings: Vec<String>,
}

impl AcceptAnswer {
    fn route_refused(detail: impl Into<String>) -> Self {
        AcceptAnswer {
            outcome: "route-refused".to_string(),
            state: None,
            detail: detail.into(),
            findings: Vec::new(),
        }
    }
    /// JSON form for the serve protocol.
    pub fn to_json(&self) -> Value {
        json!({
            "outcome": self.outcome,
            "state": self.state,
            "detail": self.detail,
            "findings": self.findings,
        })
    }
}

/// A body above this many bytes, and above the team's `max_bytes`, reaches the coordinator as a
/// saved file: its path, its sha256 and its first lines, never inline (#2420, lead-014:
/// lossless without flooding a lane's context).
pub const PANE_INLINE_MAX_BYTES: usize = 16_384;
/// How long past its own `not_after` a ledger entry is kept (design 9.2), and so how late a
/// message can arrive with a replay still ruled out by the ledger (#2420 R4).
pub const REPLAY_HORIZON_MS: i64 = 30 * 86_400_000;
/// The first-line warning of a message more than [`REPLAY_HORIZON_MS`] past its `not_after`.
pub const REPLAY_UNPROVEN_WARNING: &str =
    "UNVERIFIED: more than 30 days late; a replay cannot be ruled out; reconfirm before acting";
/// The proof shown for such a message, in place of the route's proof.
const REPLAY_UNPROVEN_PROOF: &str = "sender UNVERIFIED (a replay cannot be ruled out)";

/// A sender at this many times its hourly rate limit is paced, not delivered at once (#2420 R6).
pub const RATE_RUNAWAY_FACTOR: u64 = 10;

/// Raise the alarm for a paced runaway sender: one notice per sender per UTC day
/// (`notices/rate-paced-<sender>-<YYYY-MM-DD>.json`; agentctl watch-agents tells the coordinator
/// once), and a team-log event for every paced message.
pub(crate) fn note_rate_paced(
    state: &Path,
    team: &str,
    sender: &str,
    id: &str,
    detail: &str,
    now_ms: i64,
) {
    let notice = json!({
        "event": "rate-paced-notice", "team": team, "id": id, "sender": sender,
        "reason": detail, "at": format_rfc3339_ms(now_ms),
    });
    crate::sender::log_event(state, &notice);
    let day = format_rfc3339_ms(now_ms)
        .get(..10)
        .unwrap_or("day")
        .to_string();
    let name = format!(
        "rate-paced-{}-{day}",
        crate::envelope::sender_namespace(sender)
    );
    let notices = state.join("teams.d").join(team).join("notices");
    if !notices.join(format!("{name}.json")).exists()
        && !state
            .join("teams.d")
            .join(team)
            .join("notices-told")
            .join(format!("{name}.json"))
            .exists()
    {
        write_notice(&notices, &name, &notice);
    }
}

/// The first-line warning of a message a newer one superseded (#2420 R7).
pub fn superseded_warning(newer_id: &str) -> String {
    format!("superseded by {newer_id}: reconfirm before acting")
}

/// The first-line warning of a message delivered after its `not_after` (#2420 R4).
/// Prints the parsed time, never the raw peer string (#2566 review).
pub fn late_warning(not_after_ms: i64, now_ms: i64) -> String {
    format!(
        "late: its not_after {} passed {} ago; reconfirm before acting",
        format_rfc3339_ms(not_after_ms),
        age_text(now_ms.saturating_sub(not_after_ms))
    )
}

/// How much of a saved body is shown inline: its first lines, at most this many bytes.
const PREVIEW_MAX_BYTES: usize = 2_000;
const PREVIEW_MAX_LINES: usize = 20;

/// What a delivery says beside the message when a check did not pass (#2420 relay-never-lossy,
/// owner decision 2026-11-27: a warning at most, never a lossy transport). `head` warnings ride
/// on the first line (late, superseded); `under` warnings are the `[relay warning: ...]` line
/// under the team tag; `proof_note` replaces the proof in the meta line; `display_body` replaces
/// the body shown (a saved body's preview).
#[derive(Debug, Clone, Default)]
struct DeliveryWarnings {
    head: Vec<String>,
    under: Vec<String>,
    proof_note: Option<String>,
    display_body: Option<String>,
}

impl DeliveryWarnings {
    fn from_body_warning(routing_warning: Option<&str>, body_warning: Option<&str>) -> Self {
        // The routing warning leads: who this was meant for matters
        // before anything about its body (#3135).
        let mut under: Vec<String> = routing_warning.map(str::to_string).into_iter().collect();
        under.extend(body_warning.map(str::to_string));
        DeliveryWarnings {
            under,
            ..Default::default()
        }
    }

    fn all(&self) -> Vec<String> {
        self.head.iter().chain(self.under.iter()).cloned().collect()
    }

    fn render(&self, ctx: &AcceptContext<'_>, envelope: &Value) -> crate::envelope::RenderedText {
        let shown = self.display_body.as_ref().map(|body| {
            let mut copy = envelope.clone();
            copy["body"] = json!(body);
            copy
        });
        let head = (!self.head.is_empty()).then(|| self.head.join("; "));
        let under = (!self.under.is_empty()).then(|| self.under.join("; "));
        crate::envelope::render_with_headers(
            shown.as_ref().unwrap_or(envelope),
            ctx.via,
            self.proof_note.as_deref().unwrap_or(ctx.proof_note),
            head.as_deref(),
            under.as_deref(),
        )
    }
}

/// Where a team keeps bodies too large to show inline: `teams.d/<team>/bodies/<id>.txt`.
pub fn body_file_path(state: &Path, team: &str, id: &str) -> PathBuf {
    state
        .join("teams.d")
        .join(team)
        .join("bodies")
        .join(format!("{id}.txt"))
}

/// Save a body too large to show inline and return the file and the sha256 of what it really
/// holds (#2420, lead-014): written once to the first free name (`<id>.txt`, then
/// `<id>-2.txt`, ...), so a later delivery of the same message gets its own file and none is ever
/// overwritten; read-only (0444) inside the team's private (0700) bodies directory; read back
/// and hashed before its path is delivered. Kept as long as its ledger entry
/// (pruned by [`remove_entry_files`] with it). Ordinary bodies are not
/// duplicated here (#2566 review): the ledger claim already stores the
/// full envelope, which is what `agent-teams body` reads.
fn save_body(state: &Path, team: &str, id: &str, body: &str) -> std::io::Result<(PathBuf, String)> {
    use std::os::unix::fs::PermissionsExt;
    let first = body_file_path(state, team, id);
    let dir = first.parent().unwrap_or(state).to_path_buf();
    create_private_dir_all(&dir)?;
    for copy in 1..=99 {
        let path = if copy == 1 {
            first.clone()
        } else {
            dir.join(format!("{id}-{copy}.txt"))
        };
        if write_new_atomic(&path, body.as_bytes())? {
            fs::set_permissions(&path, fs::Permissions::from_mode(0o444))?;
            let digest = sha256_hex(&fs::read(&path)?);
            return Ok((path, digest));
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "99 saved copies of this body already exist",
    ))
}

/// Read one saved body file without following symlinks and with a size
/// cap (#2566 review): a FIFO or an unbounded file is never loaded.
fn read_body_file_capped(path: &Path) -> Option<String> {
    use std::io::Read as _;
    use std::os::unix::fs::OpenOptionsExt as _;
    const CAP: u64 = 8 * 1024 * 1024;
    let mut file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > CAP {
        return None;
    }
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    // Bounded read: at most CAP+1, never an unbounded read_to_end (#2566 review).
    std::io::Read::by_ref(&mut file)
        .take(CAP + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > CAP {
        return None;
    }
    String::from_utf8(bytes).ok()
}

/// The stored byte-exact body for `agent-teams body ID` (#2566),
/// keyed by `(team, id)` when `team` is given. Sources: the sender
/// outbox envelope, a receiver ledger envelope, or a saved body file.
/// Every returned body verifies against its own source's stored
/// `body_sha256`. When verified copies under different teams disagree
/// and no team is named, the refusal says the ID is ambiguous and
/// prints nothing (#2566 review) — never another team's body. Success
/// returns `(body, sha256, source)` so the caller can say which copy
/// it printed.
pub fn stored_body(
    state: &Path,
    id: &str,
    team: Option<&str>,
) -> Result<(String, String, String), String> {
    // (team label, body, stored hash, source description)
    let mut candidates: Vec<(String, String, Option<String>, String)> = Vec::new();
    if let Some(entry) = crate::sender::read_outbox(state, id) {
        if let Some(envelope) = entry.get("envelope") {
            let owner = envelope
                .get("from")
                .and_then(|f| f.get("team"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            if team.is_none_or(|want| want == owner) {
                if let Some(body) = envelope.get("body").and_then(Value::as_str) {
                    candidates.push((
                        owner,
                        body.to_string(),
                        envelope
                            .get("body_sha256")
                            .and_then(Value::as_str)
                            .map(str::to_string),
                        "sender outbox".to_string(),
                    ));
                }
            }
        }
    }
    let teams_dir = state.join("teams.d");
    let mut teams: Vec<String> = Vec::new();
    if let Ok(entries) = fs::read_dir(&teams_dir) {
        for entry in entries.flatten() {
            teams.push(entry.file_name().to_string_lossy().into_owned());
        }
    }
    teams.sort();
    for name in &teams {
        if !crate::model::valid_team_name(name) {
            continue;
        }
        if team.is_some_and(|want| want != name) {
            continue;
        }
        let mut team_hash: Option<String> = None;
        if let Some(entry) = read_entry(state, name, id) {
            team_hash = entry
                .get("body_sha256")
                .and_then(Value::as_str)
                .or_else(|| {
                    entry
                        .get("envelope")
                        .and_then(|e| e.get("body_sha256"))
                        .and_then(Value::as_str)
                })
                .map(str::to_string);
            if let Some(body) = entry
                .get("envelope")
                .and_then(|e| e.get("body"))
                .and_then(Value::as_str)
            {
                candidates.push((
                    name.clone(),
                    body.to_string(),
                    team_hash.clone(),
                    format!("team {name} ledger"),
                ));
            }
        }
        let dir = state.join("teams.d").join(name).join("bodies");
        if let Ok(entries) = fs::read_dir(&dir) {
            let mut files: Vec<PathBuf> = entries
                .flatten()
                .map(|file| file.path())
                .filter(|path| {
                    path.file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|fname| {
                            fname == format!("{id}.txt")
                                || (fname.starts_with(&format!("{id}-")) && fname.ends_with(".txt"))
                        })
                })
                .collect();
            files.sort();
            for path in files {
                if let Some(text) = read_body_file_capped(&path) {
                    candidates.push((
                        name.clone(),
                        text,
                        team_hash.clone(),
                        format!("team {name} saved body file"),
                    ));
                }
            }
        }
    }
    if candidates.is_empty() {
        return Err(format!(
            "no stored body for {id}: no outbox entry, ledger envelope, or saved body file holds it (it may have been pruned with its ledger entry)"
        ));
    }
    let mut verified: Vec<(String, String, String, String)> = Vec::new();
    let mut unverifiable = false;
    for (owner, body, hash, source) in &candidates {
        let digest = sha256_hex(body.as_bytes());
        match hash {
            Some(want) if want == &digest => {
                verified.push((owner.clone(), body.clone(), digest, source.clone()))
            }
            Some(_) => {}
            None => unverifiable = true,
        }
    }
    if verified.is_empty() {
        return Err(
            if unverifiable && candidates.iter().all(|c| c.2.is_none()) {
                format!("stored body for {id} refused: no stored body_sha256 to verify it against; nothing printed")
            } else {
                format!("stored body for {id} refused: its sha256 does not match the stored body_sha256; nothing printed")
            },
        );
    }
    let digests: std::collections::BTreeSet<&str> = verified.iter().map(|v| v.2.as_str()).collect();
    if digests.len() > 1 && team.is_none() {
        let owners: Vec<String> = verified
            .iter()
            .map(|v| format!("team {} ({})", v.0, v.3))
            .collect();
        return Err(format!(
            "stored body for {id} is ambiguous: verified copies disagree across {}; name the team with --team; nothing printed",
            owners.join(", ")
        ));
    }
    let (owner, body, digest, source) = verified.into_iter().next().unwrap();
    let source = if owner.is_empty() {
        source
    } else {
        format!("{source} of team {owner}")
    };
    Ok((body, digest, source))
}

/// The size check (#2420 R3): a body over max_bytes is delivered with a warning; above
/// PANE_INLINE_MAX_BYTES too, it is saved to a file (see [`save_body`]) and the coordinator gets
/// the path, the file's sha256 checked against the envelope's signed hash, and the first lines,
/// so nothing is lost and a lane's context is not flooded.
fn check_size(
    ctx: &AcceptContext<'_>,
    envelope: &Value,
    id: &str,
    warnings: &mut DeliveryWarnings,
) {
    let team = &ctx.declaration.team;
    let body = envelope["body"].as_str().unwrap_or_default();
    let limit = ctx.declaration.max_bytes;
    // Both the raw and the escaped lengths matter (#2566 review): a
    // short body of controls renders many times larger in the pane.
    let escaped_len0 = crate::envelope::escape_body_lines(body).0.len();
    if body.len() <= limit && escaped_len0 <= limit {
        return;
    }
    let mut warning = format!(
        "{} bytes ({} escaped), over this team's max_bytes {limit}",
        body.len(),
        escaped_len0
    );
    // The cap is on what reaches the pane (#2566 review): measure the
    // escaped rendering, where one control byte becomes ~7 bytes.
    if escaped_len0 > limit.max(PANE_INLINE_MAX_BYTES) {
        match save_body(ctx.state, team, id, body) {
            Ok((path, digest)) => {
                let signed = envelope["body_sha256"].as_str().unwrap_or_default();
                let verdict = if digest == signed {
                    "matches its signed hash".to_string()
                } else {
                    format!("UNVERIFIED: its signed hash is {signed}")
                };
                warning.push_str(&format!(
                    "; full body saved: {} sha256 {digest}, {verdict}",
                    path.display()
                ));
                warnings.display_body = Some(body_preview(body));
            }
            Err(error) => {
                warning.push_str(&format!("; saving it failed ({error}), shown inline"));
            }
        }
    }
    crate::sender::log_event(
        ctx.state,
        &json!({"event": "accept", "outcome": "over-max-bytes-delivered", "team": team, "id": id, "bytes": body.len(), "limit": limit}),
    );
    warnings.under.push(warning);
}

/// The first lines of a body, at most [`PREVIEW_MAX_LINES`] lines and [`PREVIEW_MAX_BYTES`].
fn body_preview(body: &str) -> String {
    let mut preview = String::new();
    for line in body.lines().take(PREVIEW_MAX_LINES) {
        if preview.len() + line.len() + 1 > PREVIEW_MAX_BYTES {
            let room = PREVIEW_MAX_BYTES.saturating_sub(preview.len());
            let mut end = room.min(line.len());
            while end > 0 && !line.is_char_boundary(end) {
                end -= 1;
            }
            preview.push_str(&line[..end]);
            preview.push('\n');
            break;
        }
        preview.push_str(line);
        preview.push('\n');
    }
    preview.push_str("…\n");
    preview
}

/// Record a refusal of the message as a durable ledger entry (a fence in
/// effect, section 9.4). Caller holds the ledger lock and has confirmed no
/// entry exists.
fn write_terminal(
    state: &Path,
    team: &str,
    id: &str,
    entry_state_name: &str,
    envelope: &Value,
    detail: &str,
) -> DataResult<()> {
    let entry = json!({
        "id": id,
        "state": entry_state_name,
        "body_sha256": envelope.get("body_sha256"),
        "sender": envelope_sender(envelope),
        "from_host": envelope["from"]["host"],
        "key": envelope.get("key"),
        "not_after": envelope.get("not_after"),
        "created_at": envelope.get("created_at"),
        "recorded_at": format_rfc3339_ms(now_unix_ms()),
        "detail": detail,
    });
    let _ = write_new_atomic(
        &entry_path(state, team, id),
        format!("{}\n", serde_json::to_string_pretty(&entry)?).as_bytes(),
    )?;
    Ok(())
}

/// Write an undeliverable notice as `NOTICES/<id>.json`, replacing an earlier one for the same
/// message by rename: no backup copy beside it (a sender retrying every few minutes would pile
/// them up) and no read of the old file, which `agentctl watch-agents` may be moving away at the
/// same moment. Best-effort: the event is in the team log either way.
fn write_notice(notices: &Path, id: &str, notice: &Value) {
    let write = || -> std::io::Result<()> {
        fs::create_dir_all(notices)?;
        let tmp = notices.join(format!(".{id}.tmp-{}", std::process::id()));
        fs::write(&tmp, format!("{notice:#}\n"))?;
        fs::rename(&tmp, notices.join(format!("{id}.json")))
    };
    let _ = write();
}

/// The `accepts_from` policy refusal (#779): the sender address and kind
/// that were refused, then only that sender's rules in declaration order.
/// The detail is stored in the ledger and returned over serve and in a
/// relay receipt, so the whole policy is never listed and every
/// peer-supplied or declaration string in it is escaped.
fn accepts_from_refusal(
    declaration: &Declaration,
    sender: &str,
    host: &str,
    kind: &str,
    team: &str,
) -> String {
    let escape = crate::envelope::escape_field;
    let rules = declaration.accept_rules_for(sender);
    let evidence = if rules.is_empty() {
        format!("no accepts_from rule for {}", escape(sender))
    } else {
        let listed = rules
            .iter()
            .map(|rule| {
                let kinds = if rule.kinds.is_empty() {
                    "all kinds".to_string()
                } else {
                    rule.kinds
                        .iter()
                        .map(|kind| escape(kind))
                        .collect::<Vec<_>>()
                        .join(", ")
                };
                format!("{} [{kinds}]", escape(&rule.sender))
            })
            .collect::<Vec<_>>()
            .join("; ");
        format!("accepts_from for {}: {listed}", escape(sender))
    };
    format!(
        "sender {}@{} may not send kind {} to team {} ({evidence})",
        escape(sender),
        escape(host),
        escape(kind),
        escape(team)
    )
}

/// Whether a `team-speaker` proof from this host is one the sending
/// team's own registry still grants (#3135 org-move-team-speaker).
///
/// The proof string alone proves nothing here, and it does not have
/// to: the sending team's declaration on this host names its
/// registry, so agentctl can be asked for that registry's resolved
/// speakers and the named person checked against the answer. The
/// agent fields must also be trustworthy in themselves, since a
/// signed envelope with its `sig4` stripped could name anyone. Any
/// failure — no declaration, a team without speaker queues, an
/// agentctl too old to answer, a grant since revoked — simply leaves
/// the same-host default closed, as it was for every speaker before.
fn same_host_speaker(ctx: &AcceptContext<'_>, envelope: &Value, sender: &str) -> bool {
    if envelope["from"]["proof"].as_str() != Some("team-speaker")
        || envelope["from"]["role"].as_str() != Some("team-speaker")
        || !crate::relay::agent_fields_trusted(envelope)
    {
        return false;
    }
    let Some(agent) = crate::envelope::from_agent(envelope) else {
        return false;
    };
    let Ok(declarations) = crate::proof::load_declarations(ctx.state) else {
        return false;
    };
    let Some((_, _, declaration)) = declarations.iter().find(|(team, _, _)| team == sender) else {
        return false;
    };
    if !crate::proof::speaker_eligible(declaration) {
        return false;
    }
    crate::proof::team_roster(declaration).is_ok_and(|speakers| speakers.current(agent).is_some())
}

/// Accept one envelope on this host. Claims the ID in the ledger before any
/// hand-over; a second arrival returns the recorded state.
pub fn accept(
    ctx: &AcceptContext<'_>,
    envelope: &Value,
    deliverer: &dyn Deliverer,
) -> DataResult<AcceptAnswer> {
    accept_checked(ctx, envelope, deliverer, None)
}

/// [`accept`] for an envelope whose body no longer matches its signed hash (#2420): it is
/// delivered as received, with `warning` shown under its team tag, instead of being refused.
/// The ledger keys and dedupes it by its ID and signed hash exactly as [`accept`] does, so a
/// copy of a message already delivered is `known`, never a second delivery.
pub fn accept_with_body_warning(
    ctx: &AcceptContext<'_>,
    envelope: &Value,
    deliverer: &dyn Deliverer,
    warning: &str,
) -> DataResult<AcceptAnswer> {
    accept_checked(ctx, envelope, deliverer, Some(warning))
}

/// [`accept`] for a partial delivery of a message sent in parts (#2420 R12): `head` rides on the
/// first line (which parts were verified and which are missing), `under` is the warning line
/// under the tag, and the body may differ from the whole-body hash. The ledger keys and dedupes
/// it by its ID and signed hash as [`accept`] does.
pub fn accept_with_warnings(
    ctx: &AcceptContext<'_>,
    envelope: &Value,
    deliverer: &dyn Deliverer,
    head: Option<&str>,
    under: Option<&str>,
) -> DataResult<AcceptAnswer> {
    accept_checked_with(ctx, envelope, deliverer, under, head, true)
}

fn accept_checked(
    ctx: &AcceptContext<'_>,
    envelope: &Value,
    deliverer: &dyn Deliverer,
    body_warning: Option<&str>,
) -> DataResult<AcceptAnswer> {
    accept_checked_with(ctx, envelope, deliverer, body_warning, None, false)
}

fn accept_checked_with(
    ctx: &AcceptContext<'_>,
    envelope: &Value,
    deliverer: &dyn Deliverer,
    body_warning: Option<&str>,
    head: Option<&str>,
    body_may_differ: bool,
) -> DataResult<AcceptAnswer> {
    // Opportunistic retention pruning (its own ledger lock, taken and
    // released before accept's): entries past their horizon are exactly
    // the ones no live envelope can need, since any replay of them is
    // refused on not_after below.
    let _ = prune_team(ctx.state, &ctx.declaration.team, now_unix_ms());
    let team = &ctx.declaration.team;
    // A peer ID outside the renderable character set is never refused
    // and never rendered (#2566 review, warn-and-deliver): mint a safe
    // local ID for the record, the tag and the reply trailer, keep the
    // raw ID only as escaped data in the claim, and warn on delivery.
    let raw_id = envelope["id"].as_str().unwrap_or_default().to_string();
    let mut local_envelope: Option<Value> = None;
    let mut peer_id_warning: Option<String> = None;
    if !crate::envelope::peer_id_is_renderable(&raw_id) {
        let local = crate::envelope::local_id_for_peer(&raw_id, &envelope_sender(envelope));
        let mut copy = envelope.clone();
        copy["id"] = json!(local.clone());
        peer_id_warning = Some(format!(
            "peer id rejected, shown as {local}; 1 unrenderable peer id neutralized"
        ));
        local_envelope = Some(copy);
    }
    let envelope: &Value = local_envelope.as_ref().unwrap_or(envelope);
    // Route refusals first: no ledger entry, nothing fenced (section 9.4).
    if let Err(reason) = check_envelope(envelope) {
        if !(reason == "body-hash-mismatch" && (body_warning.is_some() || body_may_differ)) {
            return Ok(AcceptAnswer::route_refused(format!(
                "envelope refused: {reason}"
            )));
        }
    }
    let id = envelope["id"].as_str().unwrap_or_default().to_string();
    let to_team = envelope["to"]["team"].as_str().unwrap_or_default();
    let to_host = envelope["to"]["host"].as_str().unwrap_or_default();
    if to_host != ctx.this_host {
        return Ok(AcceptAnswer::route_refused(format!(
            "addressed to host {to_host}, not {}",
            ctx.this_host
        )));
    }
    if to_team != team {
        return Ok(AcceptAnswer::route_refused(format!(
            "addressed to team {to_team}, not {team}"
        )));
    }
    let sender_ns = crate::envelope::sender_namespace(&envelope_sender(envelope));
    if !id.starts_with(&format!("tm-{sender_ns}-")) {
        return Ok(AcceptAnswer::route_refused(
            "message ID does not belong to its sender",
        ));
    }
    let relay = match relay_hop(envelope) {
        Ok(relay) => relay,
        Err(reason) => return Ok(AcceptAnswer::route_refused(reason)),
    };
    let from_host = envelope["from"]["host"].as_str().unwrap_or_default();
    if relay.is_none() && !ctx.peer_host.is_empty() && from_host != ctx.peer_host {
        return Ok(AcceptAnswer::route_refused(format!(
            "envelope claims host {from_host}, route peer is {}",
            ctx.peer_host
        )));
    }
    if let Some(hop) = &relay {
        // `relay_trace` is envelope-supplied (#779, #3115), so naming
        // an accepted hub proves nothing by itself. The hub must be
        // the peer a dedicated key authenticated, the declaration
        // must accept that hub, and the hop must name the origin the
        // envelope claims; that hub is then the one vouching for
        // `from.host`. Otherwise any peer could skip the direct peer
        // check above and claim a host-scoped sender, and a chat or
        // local copy carrying a trace has no hub present at all.
        let escape = crate::envelope::escape_field;
        if ctx.peer_auth != PeerAuth::Key {
            return Ok(AcceptAnswer::route_refused(format!(
                "relayed envelope needs an authenticated hub peer; route peer {} is asserted",
                escape(ctx.peer_host)
            )));
        }
        if ctx.peer_host.is_empty() || hop.relay != ctx.peer_host {
            return Ok(AcceptAnswer::route_refused(format!(
                "envelope claims relay from {}, route peer is {}",
                escape(&hop.relay),
                escape(ctx.peer_host)
            )));
        }
        if !ctx
            .declaration
            .accepts_relay_from
            .iter()
            .any(|h| h == &hop.relay)
        {
            return Ok(AcceptAnswer::route_refused(format!(
                "relay from {} not accepted by team {team}",
                escape(&hop.relay)
            )));
        }
        if hop.from_peer != from_host {
            return Ok(AcceptAnswer::route_refused(format!(
                "relay hop says the hub received it from {}, envelope claims host {}",
                escape(&hop.from_peer),
                escape(from_host)
            )));
        }
        // A star hop joins three hosts. The hub's own mail goes to
        // `accept` directly, a copy relayed by its destination never
        // travelled, and a hub may not hand this host its own mail
        // back, explicit sender rule or not.
        if hop.relay == from_host || hop.relay == ctx.this_host || from_host == ctx.this_host {
            return Ok(AcceptAnswer::route_refused(format!(
                "relay hop is not three hosts: origin {}, hub {}, this host {}",
                escape(from_host),
                escape(&hop.relay),
                escape(ctx.this_host)
            )));
        }
        if envelope.get("private").and_then(Value::as_bool) == Some(true) {
            return Ok(AcceptAnswer::route_refused(
                "private envelope may not arrive by hub relay",
            ));
        }
    }
    let relay_proof = relay.as_ref().map(|hop| {
        let proof = envelope["from"]["proof"].as_str().unwrap_or("asserted");
        let vouched = match hop.peer_auth {
            PeerAuth::Key => format!("{from_host} authenticated to {} by its key", hop.relay),
            PeerAuth::Asserted => format!("{from_host} asserted to {}", hop.relay),
        };
        format!(
            "proved on {from_host} ({proof}), relayed by {} ({vouched})",
            hop.relay
        )
    });
    let dir = ledger_dir(ctx.state, team);
    let lock = lock_ledger(&dir)?;
    // A fence written before arrival under the sender-unknown mint bars
    // this copy too (#2566 review): it is found by its raw peer ID.
    if peer_id_warning.is_some() {
        let alt = resolve_local_id(ctx.state, team, &raw_id);
        if alt != id {
            if let Some(fenced) = read_entry(ctx.state, team, &alt) {
                // The raw-ID fence (#2566 review) refuses a copy that
                // claims another host than the fence's peer host (both
                // hosts named), and a copy from the fence's own sender
                // namespace and host (or a fence recording neither); a
                // different sender's copy from the fence's host is not
                // barred by it.
                let fence_matches =
                    fenced
                        .get("sender")
                        .and_then(Value::as_str)
                        .is_none_or(|recorded| {
                            crate::envelope::sender_namespace(recorded)
                                == crate::envelope::sender_namespace(&envelope_sender(envelope))
                        })
                        && fenced
                            .get("peer_host")
                            .and_then(Value::as_str)
                            .is_none_or(|host| {
                                host == envelope["from"]["host"].as_str().unwrap_or_default()
                            });
                let host_mismatch =
                    fenced
                        .get("peer_host")
                        .and_then(Value::as_str)
                        .is_some_and(|host| {
                            host != envelope["from"]["host"].as_str().unwrap_or_default()
                        });
                if host_mismatch && entry_state(&fenced) == "fenced" {
                    unlock(lock);
                    return Ok(AcceptAnswer {
                        outcome: "refused".to_string(),
                        state: Some("fenced".to_string()),
                        detail: format!(
                            "ID is fenced by peer host {}; this message claims host {}",
                            crate::envelope::escape_field(
                                fenced["peer_host"].as_str().unwrap_or("?")
                            ),
                            crate::envelope::escape_field(
                                envelope["from"]["host"].as_str().unwrap_or("?")
                            )
                        ),
                        findings: Vec::new(),
                    });
                }
                if fence_matches && entry_state(&fenced) == "fenced" {
                    unlock(lock);
                    return Ok(AcceptAnswer {
                        outcome: "refused".to_string(),
                        state: Some("fenced".to_string()),
                        detail: "fenced before arrival under its raw peer ID".to_string(),
                        findings: Vec::new(),
                    });
                }
            }
        }
    }
    // A fence under this ID bars every later copy (#2566 review): one
    // claiming another host than the fence's peer host is refused here
    // with both hosts named (escaped); one from the fence's own host,
    // or under a fence that recorded no host, is refused by the
    // existing-entry check below (state fenced: `refused`, or
    // `conflict` when its body differs). Neither path writes or removes
    // the fence, and the receiver keeps no copy of a refused message.
    if let Some(existing) = read_entry(ctx.state, team, &id) {
        if entry_state(&existing) == "fenced" {
            let host_matches = existing
                .get("peer_host")
                .and_then(Value::as_str)
                .is_none_or(|host| host == envelope["from"]["host"].as_str().unwrap_or_default());
            if !host_matches {
                unlock(lock);
                return Ok(AcceptAnswer {
                    outcome: "refused".to_string(),
                    state: Some("fenced".to_string()),
                    detail: format!(
                        "ID is fenced by peer host {}; this message claims host {}",
                        crate::envelope::escape_field(
                            existing["peer_host"].as_str().unwrap_or("?")
                        ),
                        crate::envelope::escape_field(
                            envelope["from"]["host"].as_str().unwrap_or("?")
                        )
                    ),
                    findings: Vec::new(),
                });
            }
        }
    }
    // Existing entry: same body returns its state; different body conflicts.
    if let Some(existing) = read_entry(ctx.state, team, &id) {
        let same_body = existing.get("body_sha256") == envelope.get("body_sha256");
        let recorded_state = entry_state(&existing).to_string();
        unlock(lock);
        if !same_body {
            return Ok(AcceptAnswer {
                outcome: "conflict".to_string(),
                state: Some(recorded_state),
                detail: "same ID with a different body".to_string(),
                findings: Vec::new(),
            });
        }
        // The recorded target outranks the deliverer this arrival was
        // routed with (#3135). Every caller already routes through
        // `deliverer_for_envelope`, which honours the ledger first;
        // rebuilding here too closes the race where another arrival
        // claimed the ID between that routing and this lock, so
        // recovery and nudges can never reach a different queue.
        let recorded = crate::deliver::recorded_deliverer(
            ctx.state,
            ctx.declaration,
            &ctx.state.join("teams.d").join(team),
            &entry_path(ctx.state, team, &id),
            envelope,
        )
        .filter(|(rebuilt, _)| rebuilt.target() != deliverer.target());
        let (deliverer, routing_warning) = match &recorded {
            Some((rebuilt, warning)) => (rebuilt.as_ref(), warning.as_deref()),
            None => (deliverer, ctx.routing_warning.as_deref()),
        };
        // A crashed claim is recovered here (and in drain), never in receipt.
        // While the claimer is still alive this is a concurrent hand-over,
        // not a crash: report `claimed` and let the owner finish it.
        if recorded_state == "claimed" {
            let claimer_alive = existing
                .get("claimer_pid")
                .and_then(Value::as_u64)
                .is_some_and(|pid| {
                    pid != u64::from(std::process::id())
                        && crate::proof::identity_of(pid).is_some_and(|live| {
                            existing
                                .get("claimer_ticks")
                                .and_then(Value::as_u64)
                                .is_none_or(|ticks| ticks == live.starttime_ticks)
                        })
                });
            if claimer_alive {
                return Ok(AcceptAnswer {
                    outcome: "known".to_string(),
                    state: Some("claimed".to_string()),
                    detail: "hand-over in progress".to_string(),
                    findings: Vec::new(),
                });
            }
            // A claim whose not_after passed before its recovery was set `expired` and never
            // delivered (#2420 R4): it is recovered late, with the late warning first. Its
            // ledger entry exists, so a replay is ruled out whatever the age.
            let mut warnings = DeliveryWarnings::from_body_warning(routing_warning, body_warning);
            warnings.proof_note = relay_proof.clone();
            if let Some(warning) = &peer_id_warning {
                warnings.head.push(warning.clone());
            }
            warnings.head.extend(head.map(str::to_string));
            check_size(ctx, envelope, &id, &mut warnings);
            let not_after_ms = existing
                .get("not_after")
                .and_then(Value::as_str)
                .and_then(parse_rfc3339_ms)
                .unwrap_or(0);
            let now_ms = now_unix_ms();
            if not_after_ms > 0 && not_after_ms <= now_ms {
                warnings.head.push(late_warning(not_after_ms, now_ms));
            }
            let recovered = recover_claim(ctx, envelope, deliverer, &existing, &warnings)?;
            return Ok(recovered);
        }
        // A retry of an accepted-but-maybe-undrained item nudges delivery:
        // the first hand-over's drain may have died with its serve process
        // or never run (live-trial step 3/5 finding).
        if recorded_state == "accepted" {
            deliverer.nudge(&id);
        }
        return Ok(AcceptAnswer {
            outcome: if recorded_state == "refused" || recorded_state == "fenced" {
                "refused".to_string()
            } else {
                "known".to_string()
            },
            state: Some(recorded_state),
            detail: "already recorded".to_string(),
            findings: Vec::new(),
        });
    }

    // Undeliverable before any claim (#721): a target agent that is missing
    // or archived can never read its queue, so answering `accepted` here
    // would silently lose the message. No ledger entry is written (the
    // sender keeps the message in its outbox and retries after the fix);
    // the receiving host records a notice under notices/, which agentctl
    // watch-agents tells the coordinator. The answer carries state
    // `deferred`: a sender predating this outcome records the state it is
    // given, and `deferred` is one every build's pump retries.
    if let Some(reason) = deliverer.undeliverable_reason() {
        let notice = json!({
            "event": "undeliverable-notice", "team": team, "id": id,
            "sender": envelope_sender(envelope), "reason": reason,
            "at": format_rfc3339_ms(now_unix_ms()),
        });
        crate::sender::log_event(ctx.state, &notice);
        write_notice(
            &ctx.state.join("teams.d").join(team).join("notices"),
            &id,
            &notice,
        );
        unlock(lock);
        return Ok(AcceptAnswer {
            outcome: "undeliverable".to_string(),
            state: Some("deferred".to_string()),
            detail: reason,
            findings: Vec::new(),
        });
    }

    // Policy and freshness refusals of the message are durable (section 9.4).
    let sender = envelope_sender(envelope);
    // `from.host` needs no second proof here (#779): a direct route has
    // already checked it against the peer, a chat relay admitted the
    // envelope under a signed team@host or its legacy poster mapping, and
    // a relayed envelope reached here only from the authenticated,
    // accepted hub its one hop names, which vouches for it.
    let kind = envelope["kind"].as_str().unwrap_or("info");
    let now_ms = now_unix_ms();
    let not_after_raw = envelope["not_after"].as_str().unwrap_or_default();
    let not_after_parsed = parse_rfc3339_ms(not_after_raw);
    // A missing, non-string or unparseable not_after gets its own
    // warning and keeps its proof (#2566 review): it is not an old
    // message, and never UNVERIFIED for this reason.
    let not_after_unparseable = not_after_parsed.is_none();
    let not_after_ms = not_after_parsed.unwrap_or(if not_after_unparseable {
        now_ms + 86_400_000
    } else {
        0
    });
    let refuse = |state_name: &str, detail: String, lock: fs::File| -> DataResult<AcceptAnswer> {
        write_terminal(ctx.state, team, &id, state_name, envelope, &detail)?;
        unlock(lock);
        Ok(AcceptAnswer {
            outcome: "refused".to_string(),
            state: Some(state_name.to_string()),
            detail,
            findings: Vec::new(),
        })
    };
    if !ctx.declaration.accepts(&sender, from_host, kind) {
        // Same-host default: a sender with no explicit rule is accepted
        // when it is another team's designated coordinator on THIS host,
        // proved by harness ancestry, at its own registered address —
        // or, since #3135, a lieutenant of such a team whose grant the
        // sending team's own registry still confirms (see
        // `same_host_speaker`; the proof string alone never suffices).
        // Trust model: same user, same host - such a coordinator could
        // already type into this pane by hand; the ledger still claims
        // the ID and every other policy (size, ttl, rate) still applies.
        // An explicit rule for the sender always wins, including one
        // that lists other kinds only, one scoped to another host, and
        // one whose host is malformed (#779): a typo'd host fails closed
        // instead of reopening this default.
        let explicit = ctx.declaration.has_accept_rule_for(&sender);
        let same_host_default = !explicit
            && relay.is_none()
            && !ctx.via_chat_relay
            && envelope["from"]["host"].as_str() == Some(ctx.this_host)
            && crate::hostindex::live_coordinator_for_team(&sender).is_some()
            && (envelope["from"]["proof"].as_str() == Some("harness-ancestry")
                || same_host_speaker(ctx, envelope, &sender));
        if !same_host_default {
            return refuse(
                "refused",
                accepts_from_refusal(ctx.declaration, &sender, from_host, kind, team),
                lock,
            );
        }
    }
    // Policy and freshness checks past this point never refuse the message (#2420
    // relay-never-lossy, owner decision 2026-11-27: a warning at most, never a lossy
    // transport); each failed check is one short warning on the delivered text.
    let mut warnings =
        DeliveryWarnings::from_body_warning(ctx.routing_warning.as_deref(), body_warning);
    warnings.proof_note = relay_proof;
    if let Some(warning) = &peer_id_warning {
        warnings.head.push(warning.clone());
    }
    warnings.head.extend(head.map(str::to_string));
    if not_after_unparseable {
        warnings.under.push(
            "not_after unparseable; delivered with its proof, expiry not enforced; a replay after this entry is pruned cannot be ruled out".to_string(),
        );
    }
    check_size(ctx, envelope, &id, &mut warnings);
    // A message past its not_after was a terminal `expired` (#2420 R4): it is delivered late,
    // the warning on its first line naming the not_after, so it never reads as a fresh
    // instruction (lead-014). The ledger dedupes every copy while it keeps entries, until
    // REPLAY_HORIZON_MS past not_after; later than that, a replay cannot be ruled out, so the
    // message is delivered as UNVERIFIED, without its proof, and raises one alarm (coordb).
    let mut replay_unproven = false;
    if not_after_ms <= now_ms {
        if now_ms >= not_after_ms.saturating_add(REPLAY_HORIZON_MS) {
            replay_unproven = true;
            warnings.head.push(REPLAY_UNPROVEN_WARNING.to_string());
            warnings.proof_note = Some(REPLAY_UNPROVEN_PROOF.to_string());
        } else {
            warnings.head.push(late_warning(not_after_ms, now_ms));
        }
    }
    let created_ms = envelope["created_at"]
        .as_str()
        .and_then(parse_rfc3339_ms)
        .unwrap_or(now_ms);
    // A TTL beyond max_ttl_seconds is delivered and logged (#2420 R5): the entry keeps the
    // envelope's own not_after, so the ledger still dedupes every copy for as long as it lives.
    if not_after_ms - created_ms > ctx.declaration.max_ttl_seconds * 1000 {
        crate::sender::log_event(
            ctx.state,
            &json!({"event": "accept", "outcome": "over-max-ttl-delivered", "team": team, "id": id, "max_ttl_seconds": ctx.declaration.max_ttl_seconds}),
        );
    }
    // Rate: arrivals from one sender in the trailing hour, counted on durable recorded_at
    // (the window slides). Over per_sender_per_hour was a terminal `refused` (#2420 R6, the
    // liaison's ruling): the message is delivered with a warning instead. Only a runaway, at
    // RATE_RUNAWAY_FACTOR times the limit, is paced: answered `deferred` with nothing recorded,
    // so its sender keeps it and retries once the window slides, and one alarm per sender per
    // day tells the coordinator.
    if ctx.declaration.per_sender_per_hour > 0 {
        let limit = ctx.declaration.per_sender_per_hour;
        let window_start = now_ms - 3_600_000;
        let recent = list_entries(ctx.state, team)
            .iter()
            .filter(|entry| {
                same_origin(entry, &sender, from_host)
                    && entry
                        .get("recorded_at")
                        .and_then(Value::as_str)
                        .and_then(parse_rfc3339_ms)
                        .is_some_and(|at| at >= window_start)
            })
            .count() as u64;
        let factor = if ctx.declaration.pace_at_limit {
            1
        } else {
            RATE_RUNAWAY_FACTOR
        };
        let pace_at = limit.saturating_mul(factor);
        if recent >= pace_at {
            let detail = format!(
                "paced: {recent} arrivals from {sender} in the last hour (paced from {pace_at}, \
                 {factor} times its limit {limit}); nothing recorded, the sender keeps \
                 it and retries"
            );
            note_rate_paced(ctx.state, team, &sender, &id, &detail, now_ms);
            unlock(lock);
            return Ok(AcceptAnswer {
                outcome: "undeliverable".to_string(),
                state: Some("deferred".to_string()),
                detail,
                findings: Vec::new(),
            });
        }
        if recent >= limit {
            crate::sender::log_event(
                ctx.state,
                &json!({"event": "accept", "outcome": "over-rate-delivered", "team": team, "id": id, "sender": sender, "recent": recent, "limit": limit}),
            );
            warnings.under.push(format!(
                "sender over its rate: {recent} in the last hour, limit {limit}"
            ));
        }
    }
    // Topic rule (section 12.1): an older message than the newest taken for delivery on its
    // topic started `superseded` and was never delivered (#2420 R7). It is delivered, the
    // warning first: "superseded by <newer id>: reconfirm before acting".
    if let Some(topic) = envelope["topic"].as_str() {
        if let Some((newer, newer_id)) = newest_on_topic(ctx.state, team, &sender, from_host, topic)
        {
            let order = (created_ms, envelope["from"]["seq"].as_i64().unwrap_or(0));
            if order < newer {
                warnings.head.push(superseded_warning(&newer_id));
            }
        }
    }

    // Claim: exclusive create naming the hand-over target, before hand-over.
    let target = deliverer.target();
    let claim = json!({
        "id": id,
        "state": "claimed",
        "body_sha256": envelope.get("body_sha256"),
        "sender": sender,
        "key": envelope.get("key"),
        "topic": envelope.get("topic"),
        "seq": envelope["from"]["seq"],
        "created_at": envelope.get("created_at"),
        "not_after": envelope.get("not_after"),
        "via": ctx.via,
        "claimer_pid": std::process::id(),
        "claimer_ticks": crate::proof::identity_of(u64::from(std::process::id())).map(|i| i.starttime_ticks),
        "claimer_boot_id": crate::timeutil::boot_id(),
        "target": {
            "kind": target.kind,
            "queue_dir": target.queue_dir.map(|p| p.to_string_lossy().into_owned()),
            "inbox_dir": target.inbox_dir.map(|p| p.to_string_lossy().into_owned()),
            // The agent beside the queue (#3135): recovery, nudges,
            // late parts and retract rebuild this target, so a claim
            // can never be retyped into another agent's queue after a
            // revocation or a coordinator handover.
            "agent": target.agent,
        },
        "routing_warning": ctx.routing_warning,
        "recorded_at": format_rfc3339_ms(now_ms),
        "envelope": envelope,
    });
    let mut claim = claim;
    if peer_id_warning.is_some() {
        // The raw peer ID survives exactly as received (the JSON writer
        // escapes it), never rendered (#2566 review).
        claim["peer_id_raw"] = json!(raw_id);
        claim["peer_id_rejections"] = json!(1);
    }
    if !warnings.all().is_empty() {
        claim["delivery_warnings"] = json!(warnings.all());
    }
    if replay_unproven {
        // Kept REPLAY_HORIZON_MS from now, not from its long-past not_after, so a copy of this
        // post arriving again is a known duplicate for that long.
        claim["not_after"] = json!(format_rfc3339_ms(now_ms));
    }
    let claimed = write_new_atomic(
        &entry_path(ctx.state, team, &id),
        format!("{}\n", serde_json::to_string_pretty(&claim)?).as_bytes(),
    )?;
    unlock(lock);
    if !claimed {
        // Lost the race to another arrival; report what it recorded.
        if let Some(existing) = read_entry(ctx.state, team, &id) {
            return Ok(AcceptAnswer {
                outcome: "known".to_string(),
                state: Some(entry_state(&existing).to_string()),
                detail: "claimed concurrently".to_string(),
                findings: Vec::new(),
            });
        }
        return Ok(AcceptAnswer::route_refused("claim race without an entry"));
    }

    // Supersede older untyped messages on the topic and explicit keys.
    apply_supersede(ctx, envelope)?;

    if replay_unproven {
        let notice = json!({
            "event": "replay-unproven-notice", "team": team, "id": id, "sender": sender,
            "reason": format!(
                "delivered as UNVERIFIED: more than 30 days past its not_after {}, so a replay cannot be ruled out; reconfirm with the sender before acting",
                envelope["not_after"].as_str().unwrap_or("?")
            ),
            "at": format_rfc3339_ms(now_ms),
        });
        crate::sender::log_event(ctx.state, &notice);
        write_notice(
            &ctx.state.join("teams.d").join(team).join("notices"),
            &id,
            &notice,
        );
    }
    let rendered = warnings.render(ctx, envelope);
    let outcome = crate::deliver::handover_sanitized(
        deliverer,
        &id,
        envelope,
        &rendered.text,
        rendered.header_lines,
    );
    finish_handover(ctx, &id, outcome)
}

/// Record the result of a hand-over in the ledger entry.
fn finish_handover(
    ctx: &AcceptContext<'_>,
    id: &str,
    outcome: Handover,
) -> DataResult<AcceptAnswer> {
    let team = &ctx.declaration.team;
    let path = entry_path(ctx.state, team, id);
    let lock = lock_ledger(&ledger_dir(ctx.state, team))?;
    let Some(mut entry) = read_entry(ctx.state, team, id) else {
        unlock(lock);
        return Ok(AcceptAnswer::route_refused("ledger entry vanished"));
    };
    // A retract that landed during the hand-over wins.
    if entry_state(&entry) == "retracted" {
        unlock(lock);
        return Ok(AcceptAnswer {
            outcome: "known".to_string(),
            state: Some("retracted".to_string()),
            detail: "retracted during hand-over".to_string(),
            findings: Vec::new(),
        });
    }
    // A failed hand-over (the inbox could not be written, the queue proved the item absent,
    // the deliverer could not start) is not a refusal of the message (#2420 R8): recording a
    // terminal `refused` made every later copy `known`, so the message was never delivered.
    // The claim is released instead, nothing stays recorded, and the answer is `deferred`, a
    // state every sender's pump retries; the coordinator is told by a notice, as for an
    // undeliverable target.
    if let Handover::Refused(reason) = &outcome {
        let _ = fs::remove_file(&path);
        unlock(lock);
        let detail = format!("hand-over failed, nothing recorded; the sender retries: {reason}");
        let notice = json!({
            "event": "handover-failed-notice", "team": team, "id": id,
            "reason": reason, "at": format_rfc3339_ms(now_unix_ms()),
        });
        crate::sender::log_event(ctx.state, &notice);
        write_notice(
            &ctx.state.join("teams.d").join(team).join("notices"),
            id,
            &notice,
        );
        return Ok(AcceptAnswer {
            outcome: "undeliverable".to_string(),
            state: Some("deferred".to_string()),
            detail,
            findings: Vec::new(),
        });
    }
    let (new_state, answer_outcome, detail) = match &outcome {
        Handover::Accepted => (
            "accepted",
            "accepted",
            "handed to the deliverer".to_string(),
        ),
        Handover::Refused(_) => unreachable!("handled above"),
        Handover::PossiblySubmitted(reason) => ("possibly_submitted", "known", reason.clone()),
    };
    entry["state"] = json!(new_state);
    entry["detail"] = json!(detail);
    entry["recorded_at"] = json!(format_rfc3339_ms(now_unix_ms()));
    write_json_atomic(&path, &entry)?;
    unlock(lock);
    Ok(AcceptAnswer {
        outcome: answer_outcome.to_string(),
        state: Some(new_state.to_string()),
        detail,
        findings: Vec::new(),
    })
}

/// Recover a `claimed` entry whose claimer died (section 9.2): re-run the
/// hand-over only when the deliverer proves the ID absent; non-idempotent
/// deliverers settle as `possibly_submitted`.
fn recover_claim(
    ctx: &AcceptContext<'_>,
    envelope: &Value,
    deliverer: &dyn Deliverer,
    existing: &Value,
    warnings: &DeliveryWarnings,
) -> DataResult<AcceptAnswer> {
    let id = envelope["id"].as_str().unwrap_or_default();
    match deliverer.contains(id) {
        Some(true) => {
            let mut entry = existing.clone();
            entry["state"] = json!("accepted");
            entry["detail"] = json!("recovered: found with the deliverer");
            write_json_atomic(&entry_path(ctx.state, &ctx.declaration.team, id), &entry)?;
            // `known`, not `accepted`: the deliverer already held it,
            // so this call handed over nothing (#863).
            Ok(AcceptAnswer {
                outcome: "known".to_string(),
                state: Some("accepted".to_string()),
                detail: "recovered after claim".to_string(),
                findings: Vec::new(),
            })
        }
        Some(false) => {
            let rendered = warnings.render(ctx, envelope);
            let outcome = crate::deliver::handover_sanitized(
                deliverer,
                id,
                envelope,
                &rendered.text,
                rendered.header_lines,
            );
            finish_handover(ctx, id, outcome)
        }
        None => {
            let mut entry = existing.clone();
            entry["state"] = json!("possibly_submitted");
            entry["detail"] = json!("recovery: deliverer cannot prove absence");
            write_json_atomic(&entry_path(ctx.state, &ctx.declaration.team, id), &entry)?;
            Ok(AcceptAnswer {
                outcome: "known".to_string(),
                state: Some("possibly_submitted".to_string()),
                detail: "claimed but hand-over unprovable; a human resolves it".to_string(),
                findings: Vec::new(),
            })
        }
    }
}

/// The newest `((created_ms, seq), id)` taken for delivery per sender and topic.
fn newest_on_topic(
    state: &Path,
    team: &str,
    sender: &str,
    host: &str,
    topic: &str,
) -> Option<((i64, i64), String)> {
    let dir = ledger_dir(state, team);
    let entries = fs::read_dir(dir).ok()?;
    let mut newest: Option<((i64, i64), String)> = None;
    for entry in entries.flatten() {
        if !is_entry_file_name(&entry.file_name().to_string_lossy()) {
            continue;
        }
        let Some(text) = fs::read_to_string(entry.path()).ok() else {
            continue;
        };
        let Ok(value) = serde_json::from_str::<Value>(&text) else {
            continue; // the lock file and any partial write are not entries
        };
        let taken = matches!(
            entry_state(&value),
            "claimed" | "accepted" | "typing" | "presented" | "delivered"
        );
        if !taken
            || !same_origin(&value, sender, host)
            || value.get("topic").and_then(Value::as_str) != Some(topic)
        {
            continue;
        }
        let created = value
            .get("created_at")
            .and_then(Value::as_str)
            .and_then(parse_rfc3339_ms)
            .unwrap_or(0);
        let seq = value.get("seq").and_then(Value::as_i64).unwrap_or(0);
        let id = value
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("?")
            .to_string();
        if newest
            .as_ref()
            .is_none_or(|(order, _)| (created, seq) > *order)
        {
            newest = Some(((created, seq), id));
        }
    }
    newest
}

/// Whether a ledger entry came from `sender` on `host`. One team may have
/// agents on several hosts; topics, supersedes and rates count for each
/// host alone, so a cloud machine has no say over the team's other mail.
/// An entry of an older build may not name its host; it matches any.
fn same_origin(entry: &Value, sender: &str, host: &str) -> bool {
    entry["sender"].as_str() == Some(sender)
        && entry["envelope"]["from"]["host"]
            .as_str()
            .or_else(|| entry["from_host"].as_str())
            .is_none_or(|known| known == host)
}

/// Mark older undelivered messages this one supersedes with `superseded_by` (sections 12.1,
/// 12.2); they are still delivered, with that warning first (#2420 R7).
fn apply_supersede(ctx: &AcceptContext<'_>, envelope: &Value) -> DataResult<()> {
    let team = &ctx.declaration.team;
    let sender = envelope_sender(envelope);
    let host = envelope["from"]["host"].as_str().unwrap_or_default();
    let topic = envelope["topic"].as_str();
    let supersedes: Vec<String> = envelope["supersedes"]
        .as_array()
        .map(|list| {
            list.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let my_created = envelope["created_at"]
        .as_str()
        .and_then(parse_rfc3339_ms)
        .unwrap_or(0);
    let my_id = envelope["id"].as_str().unwrap_or_default();
    let dir = ledger_dir(ctx.state, team);
    let Ok(entries) = fs::read_dir(&dir) else {
        return Ok(());
    };
    for entry in entries.flatten() {
        if !is_entry_file_name(&entry.file_name().to_string_lossy()) {
            continue;
        }
        let Ok(text) = fs::read_to_string(entry.path()) else {
            continue;
        };
        let Ok(mut other) = serde_json::from_str::<Value>(&text) else {
            continue;
        };
        let other_id = other["id"].as_str().unwrap_or_default().to_string();
        if other_id == my_id || entry_state(&other) != "accepted" {
            continue;
        }
        let same_topic = topic.is_some()
            && other.get("topic").and_then(Value::as_str) == topic
            && same_origin(&other, &sender, host)
            && other
                .get("created_at")
                .and_then(Value::as_str)
                .and_then(parse_rfc3339_ms)
                .unwrap_or(0)
                < my_created;
        let named = same_origin(&other, &sender, host)
            && other
                .get("key")
                .and_then(Value::as_str)
                .is_some_and(|key| supersedes.iter().any(|k| k == key));
        if same_topic || named {
            // Superseding cancelled the older message's delivery with a tombstone (#2420 R7):
            // it is still delivered, and a hook inbox shows "superseded by <id>" on its first
            // line. The entry stays `accepted`, so its delivery is tracked as usual.
            other["superseded_by"] = json!(my_id);
            write_json_atomic(&entry.path(), &other)?;
            crate::sender::log_event(
                ctx.state,
                &json!({"event": "supersede", "outcome": "marked-still-delivered", "team": team, "id": other_id, "superseded_by": my_id}),
            );
        }
    }
    Ok(())
}

/// A lock-free tombstone beside the deliverer's store (section 12.2).
///
/// A queue's tombstone is written by the queue library itself, so its lane is private (a
/// directory made under the usual 022 umask stops every reader of the queue) and an item still
/// waiting is set aside at once when no drain holds the queue. A hook inbox's tombstone is a
/// private file in a private directory.
pub fn write_tombstone(deliverer: &dyn Deliverer, id: &str, reason: &str) {
    let target = deliverer.target();
    match (&target.queue_dir, &target.inbox_dir) {
        (Some(queue), _) => {
            let _ = agent_queue::queue::cancel(queue, id, reason);
        }
        (None, Some(inbox)) => {
            let cancel_dir = inbox.join("cancel");
            if create_private_dir_all(&cancel_dir).is_ok() {
                let body =
                    json!({"id": id, "reason": reason, "at": format_rfc3339_ms(now_unix_ms())});
                let _ = write_new(
                    &cancel_dir.join(format!("{id}.json")),
                    body.to_string().as_bytes(),
                );
            }
        }
        _ => {}
    }
}

/// The local ID an ID is recorded under in `team` (#2566 review): the
/// entry whose `peer_id_raw` matches exactly, else the ID itself when
/// renderable, else a minted `tm-peer-` ID. Lookups by a raw hostile
/// ID therefore find the minted message instead of missing forever.
pub fn resolve_local_id(state: &Path, team: &str, id: &str) -> String {
    // Renderable IDs are recorded under themselves (#2566 review):
    // never scan the ledger for them.
    if crate::envelope::peer_id_is_renderable(id) {
        return id.to_string();
    }
    // Fast path before any scan (#2566 review): the sender-unknown
    // mint is a direct file probe.
    let peer_mint = crate::envelope::local_id_for_peer(id, "");
    if let Some(entry) = read_entry(state, team, &peer_mint) {
        if entry.get("peer_id_raw").and_then(Value::as_str) == Some(id) {
            return peer_mint;
        }
    }
    // Unrenderable: keyed on (sender team, raw ID) (#2566 review):
    // the entry whose stored sender mints exactly its recorded local
    // ID from this raw ID. A second sender sharing the raw ID has a
    // different mint, so neither gets the other's entry; with no such
    // entry the sender-unknown mint is returned, never another's.
    let matches: Vec<Value> = list_entries(state, team)
        .into_iter()
        .filter(|entry| entry.get("peer_id_raw").and_then(Value::as_str) == Some(id))
        .collect();
    if let Some(entry) = matches.iter().find(|entry| {
        crate::envelope::local_id_for_peer(id, entry["sender"].as_str().unwrap_or_default())
            == entry["id"].as_str().unwrap_or_default()
    }) {
        return entry["id"].as_str().unwrap_or(id).to_string();
    }
    crate::envelope::local_id_for_peer(id, "")
}

/// `fence`: bar an ID before it arrives, or return its recorded state.
pub fn fence(
    state: &Path,
    team: &str,
    id: &str,
    not_after: &str,
    body_sha256: Option<&str>,
) -> DataResult<Value> {
    fence_from(state, team, id, not_after, body_sha256, None)
}

/// [`fence`] from an authenticated peer: the sender namespace is
/// recorded on the entry, and accept honours the fence only for that
/// sender (#2566 review), so one sender's fence never bars another's.
pub fn fence_from(
    state: &Path,
    team: &str,
    id: &str,
    not_after: &str,
    body_sha256: Option<&str>,
    sender: Option<&str>,
) -> DataResult<Value> {
    fence_from_peer(state, team, id, not_after, body_sha256, sender, None)
}

/// [`fence_from`] with the authenticated fencing peer host (#2566
/// review): accept honours the fence only for a message from that host.
pub fn fence_from_peer(
    state: &Path,
    team: &str,
    id: &str,
    not_after: &str,
    body_sha256: Option<&str>,
    sender: Option<&str>,
    peer_host: Option<&str>,
) -> DataResult<Value> {
    if !crate::model::valid_team_name(team) {
        return Ok(json!({"outcome": "error", "detail": "bad team or message ID"}));
    }
    // An unrenderable ID is fenced under its minted local ID, with the
    // raw ID kept exactly as data (#2566 review), never as a file name.
    let raw = id;
    let dir = ledger_dir(state, team);
    let lock = lock_ledger(&dir)?;
    // Resolved under the lock, so the check and the write are one step.
    let local = resolve_local_id(state, team, id);
    let id: &str = &local;
    if let Some(existing) = read_entry(state, team, id) {
        let recorded = entry_state(&existing).to_string();
        unlock(lock);
        return Ok(json!({"outcome": "known", "state": recorded}));
    }
    let mut entry = json!({
        "id": id,
        "state": "fenced",
        "body_sha256": body_sha256,
        "not_after": not_after,
        "recorded_at": format_rfc3339_ms(now_unix_ms()),
        "detail": "fenced by the sender before trying another contact",
    });
    if local != raw {
        entry["peer_id_raw"] = json!(raw);
    }
    if let Some(sender) = sender {
        entry["sender"] = json!(sender);
    }
    if let Some(peer_host) = peer_host {
        entry["peer_host"] = json!(peer_host);
    }
    let written = write_new_atomic(
        &entry_path(state, team, id),
        format!("{}\n", serde_json::to_string_pretty(&entry)?).as_bytes(),
    )?;
    unlock(lock);
    if written {
        Ok(json!({"outcome": "fenced", "state": "fenced"}))
    } else if let Some(existing) = read_entry(state, team, id) {
        Ok(json!({"outcome": "known", "state": entry_state(&existing)}))
    } else {
        Ok(json!({"outcome": "fenced", "state": "fenced"}))
    }
}

/// Queue directories that may now hold `id` for a ledger entry whose
/// recorded queue belonged to a coordinator record that was later
/// archived, replaced or re-designated (#2029): the recorded queue
/// (layout-relocated), every archived generation of that agent, and the
/// current designated coordinator's queue. First hit wins; the recorded
/// queue is always first so a live item is never shadowed by history.
fn queue_candidates(recorded: &Path) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    let mut push = |path: PathBuf| {
        if !out.contains(&path) {
            out.push(path);
        }
    };
    push(agent_queue::registry::relocated(recorded));
    // Derive (registry, agent) only from a recognised layout:
    // .../agents/<agent>/queue, .../archive/<entry>/queue, or a legacy
    // .../<agent>/queue whose parent is a real registry (it holds
    // coordinator.json or agents/). Anything else (a scratch queue
    // root in a temp dir) has no registry to scan.
    let Some(agent_dir) = recorded.parent() else {
        return out;
    };
    let name = agent_dir.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let parent = agent_dir.parent();
    let (registry, agent) = match parent.and_then(|p| p.file_name()).and_then(|n| n.to_str()) {
        Some("agents") => (
            parent.and_then(|p| p.parent()).map(Path::to_path_buf),
            Some(name.to_string()),
        ),
        Some("archive") => {
            let recorded_name = fs::read_to_string(agent_dir.join("agent.json"))
                .ok()
                .and_then(|text| serde_json::from_str::<Value>(&text).ok())
                .and_then(|value| value.get("name").and_then(Value::as_str).map(str::to_owned));
            (
                parent.and_then(|p| p.parent()).map(Path::to_path_buf),
                recorded_name,
            )
        }
        _ => {
            let is_registry = parent
                .is_some_and(|p| p.join("coordinator.json").exists() || p.join("agents").is_dir());
            if is_registry && agent_queue::registry::is_agent_name(name) {
                (parent.map(Path::to_path_buf), Some(name.to_string()))
            } else {
                (None, None)
            }
        }
    };
    if let (Some(registry), Some(agent)) = (registry, agent) {
        // Archived generations of exactly this agent: the entry's own
        // record names it, never a file-name prefix.
        if agent_queue::registry::archived(&registry, &agent).unwrap_or(false) {
            if let Ok(entries) = fs::read_dir(registry.join("archive")) {
                for entry in entries.flatten() {
                    let record = fs::read_to_string(entry.path().join("agent.json"))
                        .ok()
                        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
                        .and_then(|value| {
                            value.get("name").and_then(Value::as_str).map(str::to_owned)
                        });
                    if record.as_deref() == Some(agent.as_str()) {
                        push(entry.path().join("queue"));
                    }
                }
            }
        }
        let designated = fs::read_to_string(registry.join("coordinator.json"))
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            .and_then(|value| value.get("name").and_then(Value::as_str).map(str::to_owned));
        if let Some(designated) = designated {
            if designated != agent {
                if let Ok(dir) = agent_queue::registry::directory(&registry, &designated) {
                    push(dir.join("queue"));
                }
            }
        }
    }
    out
}

/// Whether a queue directory lives under an `archive/` generation.
fn in_archive(queue_dir: &Path) -> bool {
    queue_dir
        .components()
        .any(|part| part.as_os_str() == "archive")
}

/// Fold the agentctl queue's real outcome for an accepted entry back
/// into the ledger (#2029): confirmed `processed` becomes `delivered`,
/// an unconfirmed `processed` (still `queued`/`inflight`, never proved
/// typed) becomes `stranded`, `cancelled` becomes its set-aside
/// terminal state, `failed` with revive proof of never-typed becomes
/// `failed` and any other `failed` stays `possibly_submitted`, and an
/// item `inflight` or missing only in an archived/gone queue becomes
/// `stranded`. This is how a sender's receipt ever leaves `accepted`:
/// `accept` ends at hand-over, but typing finishes later and usually
/// in a different process. Called on receipt/status/seen reads and by
/// the drain. Returns the new state when it changed one. Only entries
/// still `accepted` with an `agentctl-queue` target are touched.
pub fn reconcile_queue_delivery(state: &Path, team: &str, id: &str) -> Option<String> {
    use agent_queue::queue::MessageState;
    let lock = lock_ledger(&ledger_dir(state, team)).ok()?;
    let mut entry = read_entry(state, team, id)?;
    if entry_state(&entry) != "accepted" {
        unlock(lock);
        return None;
    }
    let target = entry.get("target")?;
    if target.get("kind").and_then(Value::as_str) != Some("agentctl-queue") {
        unlock(lock);
        return None;
    }
    let recorded = PathBuf::from(target.get("queue_dir").and_then(Value::as_str)?);
    let candidates = queue_candidates(&recorded);
    let mut found: Option<(PathBuf, MessageState)> = None;
    for queue_dir in &candidates {
        if let Ok(Some(queue_state)) = agent_queue::queue::message_state(queue_dir, id) {
            found = Some((queue_dir.clone(), queue_state));
            break;
        }
    }
    let (new_state, detail): (&str, String) = match found {
        Some((queue_dir, MessageState::Processed)) => {
            let item = fs::read_to_string(queue_dir.join("processed").join(format!("{id}.json")))
                .ok()
                .and_then(|text| serde_json::from_str::<Value>(&text).ok());
            let delivery_state = item
                .as_ref()
                .and_then(|item| item.get("delivery_state"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let confirmed = item.as_ref().is_some_and(|item| {
                item.get("confirmed_at").is_some() || item.get("transcript_proof").is_some()
            });
            if confirmed {
                (
                    "delivered",
                    "typed into the recipient pane (queue item processed)".to_string(),
                )
            } else {
                // No confirmation: never call it delivered. An item that
                // was actually attempted may have been typed, so it is
                // possibly_submitted; only an item with no attempt at
                // all (attempts 0, or a block/error before any attempt)
                // is known stranded.
                let attempts = item
                    .as_ref()
                    .and_then(|item| {
                        item.get("delivery_attempts")
                            .and_then(Value::as_u64)
                            .or_else(|| item.get("tui_delivery_attempts").and_then(Value::as_u64))
                    })
                    .unwrap_or(0);
                if attempts > 0 {
                    (
                        "possibly_submitted",
                        format!(
                            "queue item filed processed with delivery_state \
                             {delivery_state:?} after {attempts} attempt(s) and no \
                             delivery confirmation; may have been typed"
                        ),
                    )
                } else {
                    (
                        "stranded",
                        format!(
                            "stranded: queue item filed processed with delivery_state \
                             {delivery_state:?}, no delivery attempt and no \
                             confirmation; never typed"
                        ),
                    )
                }
            }
        }
        Some((queue_dir, MessageState::Cancelled)) => {
            let item = fs::read_to_string(queue_dir.join("cancelled").join(format!("{id}.json")))
                .ok()
                .and_then(|text| serde_json::from_str::<Value>(&text).ok());
            let reason = item
                .as_ref()
                .and_then(|item| item.get("cancel_reason"))
                .and_then(Value::as_str)
                .unwrap_or("cancelled")
                .to_string();
            if reason == "expired" {
                (
                    "expired",
                    "set aside untyped at drain: past not_after".to_string(),
                )
            } else if reason.starts_with("stranded") {
                ("stranded", format!("set aside untyped: {reason}"))
            } else {
                (
                    "retracted",
                    "set aside untyped at drain: tombstoned".to_string(),
                )
            }
        }
        Some((queue_dir, MessageState::Failed)) => {
            let error =
                fs::read_to_string(queue_dir.join("failed").join(format!("{id}.json.error")))
                    .ok()
                    .and_then(|text| serde_json::from_str::<Value>(&text).ok())
                    .and_then(|sidecar| sidecar.get("error")?.as_str().map(str::to_owned));
            match error {
                Some(reason)
                    if reason.starts_with("archived by revive")
                        || reason.contains("not delivered") =>
                {
                    ("failed", reason)
                }
                _ => (
                    "possibly_submitted",
                    "queue quarantined the item as possibly submitted; settle with resolve"
                        .to_string(),
                ),
            }
        }
        Some((queue_dir, MessageState::Pending)) if in_archive(&queue_dir) => (
            "stranded",
            "stranded: item left pending in an archived recipient queue; never typed".to_string(),
        ),
        Some((queue_dir, MessageState::Inflight)) if in_archive(&queue_dir) => (
            "stranded",
            "stranded: item left inflight in an archived recipient queue; never confirmed typed"
                .to_string(),
        ),
        Some(_) => {
            unlock(lock);
            return None;
        }
        None => {
            // Nowhere holds the item. That is stranded only when the
            // recorded queue itself is gone (archived away); a live
            // queue that simply has not got it yet changes nothing.
            if recorded.exists() {
                unlock(lock);
                return None;
            }
            (
                "stranded",
                "stranded: recorded recipient queue is gone and no current or archived queue holds the item"
                    .to_string(),
            )
        }
    };
    entry["state"] = json!(new_state);
    entry["detail"] = json!(detail);
    // A terminal state ends any hold the receiver reported (#834).
    if let Some(entry) = entry.as_object_mut() {
        entry.remove("held");
    }
    entry["delivered_at"] = if new_state == "delivered" {
        json!(format_rfc3339_ms(now_unix_ms()))
    } else {
        Value::Null
    };
    let written = write_json_atomic(&entry_path(state, team, id), &entry);
    // #904: a possibly_submitted outcome is reported back toward the sender
    // as a reply-kind outcome report under this team's notices, so the
    // sender's next receipt query (and any watcher reading notices) learns
    // the message may not have arrived instead of seeing bare `accepted`.
    if matches!(new_state, "possibly_submitted" | "failed" | "stranded") {
        let notice = json!({
            "event": "delivery-outcome", "direction": "received", "kind": "reply",
            "team": team, "sender": entry.get("sender"), "id": id,
            "outcome": new_state, "detail": detail.clone(), "reason": detail,
            "at": format_rfc3339_ms(now_unix_ms()),
        });
        crate::sender::log_event(state, &notice);
        write_notice(
            &state.join("teams.d").join(team).join("notices"),
            &format!("delivery-outcome-{id}"),
            &notice,
        );
    }
    unlock(lock);
    written.ok()?;
    Some(new_state.to_string())
}

/// Record that an accepted entry's queue item is held at this receiver (#834
/// agentctl-composer-unreadable-escalation): the drain that ran for it typed nothing and
/// gave `reason`, such as an unreadable composer. The entry stays `accepted` (it may still be
/// typed), but `held` {since, reason, checked_at} and `detail` say why it has not been, so a
/// sender asking for a receipt learns that its message is waiting and why instead of seeing a
/// bare `accepted`. `since` keeps the first report. Returns whether the entry was written:
/// only an `accepted` entry whose queue item is still pending is.
pub fn note_held(state: &Path, team: &str, id: &str, reason: &str) -> bool {
    use agent_queue::queue::MessageState;
    let Ok(lock) = lock_ledger(&ledger_dir(state, team)) else {
        return false;
    };
    let written = (|| {
        let mut entry = read_entry(state, team, id)?;
        if entry_state(&entry) != "accepted" {
            return None;
        }
        let target = entry.get("target")?;
        if target.get("kind").and_then(Value::as_str) != Some("agentctl-queue") {
            return None;
        }
        let queue_dir = agent_queue::registry::relocated(&PathBuf::from(
            target.get("queue_dir").and_then(Value::as_str)?,
        ));
        if !matches!(
            agent_queue::queue::message_state(&queue_dir, id)
                .ok()
                .flatten(),
            Some(MessageState::Pending)
        ) {
            return None;
        }
        let now = format_rfc3339_ms(now_unix_ms());
        // Opaque drain reason, capped receiver-side before ledger (#2326).
        // Agentctl already cuts its own draft excerpt to 40 characters and
        // never quotes a person's draft; this bounds every other reason.
        let reason: String = crate::envelope::sanitize_controls(reason)
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(512)
            .collect();
        let since = entry
            .get("held")
            .and_then(|held| held.get("since"))
            .and_then(Value::as_str)
            .map_or_else(|| now.clone(), str::to_owned);
        entry["detail"] = json!(format!(
            "held at the receiver since {since}: nothing was typed; {reason}"
        ));
        entry["held"] = json!({"since": since, "reason": reason, "checked_at": now});
        write_json_atomic(&entry_path(state, team, id), &entry).ok()
    })();
    unlock(lock);
    written.is_some()
}

/// Sender/ledger states after which an entry can never move again and
/// may be pruned at its retention horizon. `possibly_submitted` and
/// `claimed`/`accepted` are never terminal here: the former needs a
/// human, the latter may still be typed.
const PRUNABLE_STATES: [&str; 8] = [
    "delivered",
    "expired",
    "superseded",
    "retracted",
    "fenced",
    "refused",
    "lost",
    "failed",
];

/// The retention horizon of one entry in Unix ms: 30 days past its own
/// stored `not_after` (design 9.2). Entries without a parseable
/// `not_after` have no horizon and are never pruned.
fn retention_horizon_ms(entry: &Value) -> Option<i64> {
    let not_after = entry.get("not_after").and_then(Value::as_str).or_else(|| {
        entry
            .get("envelope")
            .and_then(|envelope| envelope.get("not_after"))
            .and_then(Value::as_str)
    })?;
    match parse_rfc3339_ms(not_after) {
        Some(ms) => Some(ms + REPLAY_HORIZON_MS),
        // An unparseable not_after still prunes (#2566 review): horizon
        // from when the entry was recorded.
        None => entry
            .get("recorded_at")
            .and_then(Value::as_str)
            .and_then(parse_rfc3339_ms)
            .map(|ms| ms + REPLAY_HORIZON_MS),
    }
}

/// Delete one entry file and any atomic-write backups (`<id>.json.<stamp>`)
/// beside it.
fn remove_entry_files(dir: &Path, id: &str) {
    let base = format!("{id}.json");
    let _ = fs::remove_file(dir.join(&base));
    // Bodies saved because they were too large to show inline (`<id>.txt`, `<id>-N.txt`) live
    // as long as their entry.
    if let Some(team_dir) = dir.parent() {
        if let Ok(saved) = fs::read_dir(team_dir.join("bodies")) {
            for file in saved.flatten() {
                let name = file.file_name().to_string_lossy().into_owned();
                let copy = name
                    .strip_prefix(id)
                    .and_then(|rest| rest.strip_suffix(".txt"))
                    .is_some_and(|middle| {
                        middle.is_empty()
                            || middle.strip_prefix('-').is_some_and(|n| {
                                !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())
                            })
                    });
                if copy {
                    let _ = fs::remove_file(file.path());
                }
            }
        }
    }
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with(&format!("{base}.")) && name.len() > base.len() + 1 {
                let _ = fs::remove_file(entry.path());
            }
        }
    }
}

/// Prune one team's ledger: terminal entries whose retention horizon has
/// passed. Returns how many entries were removed.
pub fn prune_team(state: &Path, team: &str, now_ms: i64) -> DataResult<usize> {
    let dir = ledger_dir(state, team);
    let lock = lock_ledger(&dir)?;
    let mut removed = 0;
    for entry in list_entries(state, team) {
        let Some(id) = entry.get("id").and_then(Value::as_str) else {
            continue;
        };
        if !PRUNABLE_STATES.contains(&entry_state(&entry)) {
            continue;
        }
        if retention_horizon_ms(&entry).is_some_and(|horizon| horizon <= now_ms) {
            remove_entry_files(&dir, id);
            removed += 1;
        }
    }
    unlock(lock);
    Ok(removed)
}

/// Prune every team's ledger under `state`. Returns `(team, removed)`
/// pairs for teams that lost entries.
pub fn prune_all(state: &Path, now_ms: i64) -> DataResult<Vec<(String, usize)>> {
    let mut out = Vec::new();
    let teams_dir = state.join("teams.d");
    if let Ok(entries) = fs::read_dir(&teams_dir) {
        for entry in entries.flatten() {
            let team = entry.file_name().to_string_lossy().into_owned();
            if crate::model::valid_team_name(&team) {
                let removed = prune_team(state, &team, now_ms)?;
                if removed > 0 {
                    out.push((team, removed));
                }
            }
        }
    }
    Ok(out)
}

/// Prune the sender-side outbox: terminal entries (per
/// [`crate::sender::is_terminal`]) past the same retention horizon.
/// Outbox entries carry their envelope's `not_after` (see
/// [`retention_horizon_ms`]); entries without one are kept.
pub fn prune_outbox(state: &Path, now_ms: i64) -> DataResult<usize> {
    let dir = state.join("outbox");
    let Ok(entries) = fs::read_dir(&dir) else {
        return Ok(0);
    };
    let mut removed = 0;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(id) = name.strip_suffix(".json") else {
            continue;
        };
        if !crate::envelope::valid_message_id(id) {
            continue;
        }
        let Ok(text) = fs::read_to_string(entry.path()) else {
            continue;
        };
        let Ok(document) = serde_json::from_str::<Value>(&text) else {
            continue;
        };
        let state_name = document
            .get("state")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if !crate::sender::is_terminal(state_name) {
            continue;
        }
        if retention_horizon_ms(&document).is_some_and(|horizon| horizon <= now_ms) {
            remove_entry_files(&dir, id);
            removed += 1;
        }
    }
    Ok(removed)
}

/// `receipt`: a pure read of the ledger (never recovers).
pub fn receipt(state: &Path, team: &str, id: &str) -> Value {
    let local = resolve_local_id(state, team, id);
    let id: &str = &local;
    match read_entry(state, team, id) {
        Some(entry) => json!({
            "known": true,
            "id": id,
            "state": entry_state(&entry),
            "detail": entry.get("detail"),
            "held": entry.get("held"),
            "sender": entry.get("sender"),
            "recorded_at": entry.get("recorded_at"),
        }),
        None => json!({"known": false, "id": id, "state": "unknown"}),
    }
}

/// Retract a message that has not been typed yet (section 12.1).
pub fn retract(state: &Path, team: &str, id: &str, deliverer: &dyn Deliverer) -> DataResult<Value> {
    let lock = lock_ledger(&ledger_dir(state, team))?;
    let local = resolve_local_id(state, team, id);
    let id: &str = &local;
    let Some(mut entry) = read_entry(state, team, id) else {
        unlock(lock);
        return Ok(json!({"outcome": "unknown", "id": id}));
    };
    match entry_state(&entry) {
        "accepted" | "claimed" => {
            entry["state"] = json!("retracted");
            entry["detail"] = json!("retracted by the sender");
            write_json_atomic(&entry_path(state, team, id), &entry)?;
            unlock(lock);
            write_tombstone(deliverer, id, "retracted");
            Ok(json!({"outcome": "retracted", "state": "retracted"}))
        }
        other => {
            unlock(lock);
            Ok(json!({"outcome": "too-late", "state": other}))
        }
    }
}

/// List ledger entries in a state (for `status` and drain recovery).
pub fn list_entries(state: &Path, team: &str) -> Vec<Value> {
    let dir = ledger_dir(state, team);
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out: Vec<Value> = entries
        .flatten()
        .filter(|entry| is_entry_file_name(&entry.file_name().to_string_lossy()))
        .filter_map(|entry| fs::read_to_string(entry.path()).ok())
        .filter_map(|text| serde_json::from_str(&text).ok())
        .collect();
    out.sort_by_key(|entry| entry["id"].as_str().unwrap_or_default().to_string());
    out
}

/// Body hash of an envelope file body, for fence calls from the outbox.
pub fn body_hash(body: &str) -> String {
    sha256_hex(body.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::deliver::{HandoverTarget, HookInboxDeliverer};
    use std::os::unix::fs::PermissionsExt;

    struct QueueTarget(PathBuf);

    impl Deliverer for QueueTarget {
        fn kind(&self) -> &str {
            "agentctl-queue"
        }
        fn target(&self) -> HandoverTarget {
            HandoverTarget {
                kind: self.kind().to_string(),
                queue_dir: Some(self.0.clone()),
                inbox_dir: None,
                agent: None,
            }
        }
        fn handover(&self, _id: &str, _envelope: &Value, _rendered: &str) -> Handover {
            Handover::Refused("not used".to_string())
        }
        fn contains(&self, _id: &str) -> Option<bool> {
            None
        }
    }

    fn mode(path: &Path) -> u32 {
        fs::symlink_metadata(path).unwrap().permissions().mode() & 0o777
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "agent-teams-ledger-{name}-{}-{}",
            std::process::id(),
            now_unix_ms()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn accepts_from_refusal_names_the_address_and_only_that_senders_rules() {
        let declaration = |accepts_from: Value| {
            crate::model::parse_declaration(json!({"team": "tools", "accepts_from": accepts_from}))
                .expect("declaration")
        };
        let scoped = declaration(json!([
            {"sender": "sim@host-c", "kinds": ["info", "request"]},
            {"sender": "other@host-z", "kinds": ["info"]},
            {"sender": "sim@host-d", "kinds": []},
        ]));
        assert_eq!(
            accepts_from_refusal(&scoped, "sim", "host-b", "info", "tools"),
            "sender sim@host-b may not send kind info to team tools \
             (accepts_from for sim: sim@host-c [info, request]; sim@host-d [all kinds])"
        );
        assert_eq!(
            accepts_from_refusal(&scoped, "stranger", "host-b", "info", "tools"),
            "sender stranger@host-b may not send kind info to team tools \
             (no accepts_from rule for stranger)"
        );
        // Peer-supplied and declaration strings are escaped: none of them
        // can break the line or forge a bracketed field in a receipt.
        let sender = "sim\n[forged";
        let hostile = declaration(json!([
            {"sender": format!("{sender}@host-c"), "kinds": ["info\n]"]},
        ]));
        let detail = accepts_from_refusal(&hostile, sender, "host-b\r", "info\t]", "tools");
        assert!(!detail.contains(['\n', '\r', '\t']), "{detail}");
        assert!(detail.contains(r"sim\n(forged@host-b\r"), "{detail}");
        assert!(detail.contains(r"kind info\t)"), "{detail}");
        assert!(detail.contains(r"[info\n)]"), "{detail}");
    }

    #[test]
    fn stored_body_verifies_and_prune_removes_saved_bodies() {
        // #2566: the raw read refuses by name on a hash mismatch, and a
        // saved body is pruned together with its ledger entry.
        let state = scratch("stored-body");
        let _ = fs::remove_dir_all(&state);
        fs::create_dir_all(&state).unwrap();
        let team = "tools";
        let id = "tm-sim-2566000000000001";
        let body = "[from a@b]\nbyte exact";
        let (path, digest) = save_body(&state, team, id, body).unwrap();
        assert_eq!(mode(&path), 0o444);
        let entry = json!({
            "id": id, "state": "delivered", "body_sha256": digest,
            "not_after": "2020-01-01T00:00:00.000Z",
            "envelope": {"id": id, "body": body, "body_sha256": digest},
        });
        write_json_atomic(&entry_path(&state, team, id), &entry).unwrap();
        let (got, got_digest, source) = stored_body(&state, id, None).unwrap();
        assert_eq!((got, got_digest), (body.to_string(), digest.clone()));
        assert!(source.contains("tools"), "{source}");
        // Same ID under a second team with a different body: ambiguous
        // without --team, resolved with it (#2566 review).
        let other_body = "other team's body";
        let other = json!({
            "id": id, "state": "delivered",
            "body_sha256": sha256_hex(other_body.as_bytes()),
            "not_after": "2020-01-01T00:00:00.000Z",
            "envelope": {"id": id, "body": other_body, "body_sha256": sha256_hex(other_body.as_bytes())},
        });
        write_json_atomic(&entry_path(&state, "sim", id), &other).unwrap();
        let ambiguous = stored_body(&state, id, None).unwrap_err();
        assert!(ambiguous.contains("ambiguous"), "{ambiguous}");
        assert_eq!(
            stored_body(&state, id, Some("sim")).unwrap().0,
            other_body.to_string()
        );
        let _ = fs::remove_file(entry_path(&state, "sim", id));
        // Tamper with the saved copies: every candidate now mismatches.
        for copy in std::fs::read_dir(path.parent().unwrap()).unwrap().flatten() {
            if copy.file_name().to_string_lossy().starts_with(id) {
                let _ =
                    std::fs::set_permissions(copy.path(), std::fs::Permissions::from_mode(0o600));
                std::fs::write(copy.path(), "tampered").unwrap();
            }
        }
        let mut bad = entry.clone();
        bad["envelope"]["body"] = json!("tampered");
        write_json_atomic(&entry_path(&state, team, id), &bad).unwrap();
        let refusal = stored_body(&state, id, None).unwrap_err();
        assert!(refusal.contains("does not match"), "{refusal}");
        // Prune at a horizon past the entry removes entry and body together.
        let removed = prune_team(&state, team, now_unix_ms()).unwrap();
        assert_eq!(removed, 1);
        assert!(!entry_path(&state, team, id).exists());
        assert!(!path.exists(), "saved body pruned with its entry");
        assert!(stored_body(&state, id, None)
            .unwrap_err()
            .contains("no stored body"));
        let _ = fs::remove_dir_all(&state);
    }

    /// #557 agent-teams-cancel-perms: under the usual 022 umask a tombstone once made the
    /// queue's `cancel/` 0755 with a 0644 file, and every reader of the queue then refused it.
    #[test]
    fn tombstones_and_hook_inbox_items_are_private_under_umask_022() {
        // SAFETY: umask has no preconditions; 022 is the usual default, so other tests are
        // unaffected.
        unsafe { libc::umask(0o022) };
        let dir = scratch("tombstone");

        let queue = dir.join("registry/coordinator/queue");
        agent_queue::queue::prepare(&queue).unwrap();
        write_tombstone(&QueueTarget(queue.clone()), "tm-a-1", "retracted");
        let cancel = queue.join("cancel");
        assert_eq!(mode(&cancel), 0o700);
        assert_eq!(mode(&cancel.join("tm-a-1.json")), 0o600);
        // The queue's own readers accept the result.
        assert_eq!(
            agent_queue::queue::message_state(&queue, "tm-a-1").unwrap(),
            None
        );

        let inbox = dir.join("hook-inbox");
        let hook = HookInboxDeliverer {
            inbox_dir: inbox.clone(),
            ledger_path: dir.join("ledger/tm-b-1.json"),
        };
        assert!(matches!(
            hook.handover("tm-b-1", &json!({"id": "tm-b-1"}), "hello"),
            Handover::Accepted
        ));
        write_tombstone(&hook, "tm-b-1", "retracted");
        assert_eq!(mode(&inbox), 0o700);
        assert_eq!(mode(&inbox.join("tm-b-1.json")), 0o600);
        assert_eq!(mode(&inbox.join("cancel")), 0o700);
        assert_eq!(mode(&inbox.join("cancel/tm-b-1.json")), 0o600);

        let _ = fs::remove_dir_all(&dir);
    }
}
