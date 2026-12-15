//! Read-only views of a bridge's own records for `chat health` and `chat latency` (#677
//! chat-bridge-repoint), and the liveness markers and small documents those reports read (#3030
//! chat-health-reply-evidence). The views take the shared state lock, write nothing, and contact
//! nothing; a reply they read and cannot read is an error naming it, never no reply, and no
//! marker or small state file can hang a worker or a report.

use super::*;

/// The times one retained request reached each stage, from the bridge's records. Chat providers
/// such as Slack keep no time on a reaction, so these records are the only source.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct RequestTimes {
    /// The request key.
    pub key: String,
    /// The provider thread the request was posted in.
    pub thread_id: String,
    /// When the provider says the message was posted, when its time could be read.
    pub posted_at_millis: Option<u64>,
    /// When the bridge stored the message as a request.
    pub admitted_at_millis: u64,
    /// When the acknowledgement reaction (the first) was confirmed added.
    pub acknowledged_at_millis: Option<u64>,
    /// When a headless target's queue accepted the prompt (its queue
    /// item's `queued_at`), before the model started it (#1313).
    /// Absent for terminal targets and older records, never zero.
    pub accepted_at_millis: Option<u64>,
    /// When the prompt was verified typed into the agent, or a headless model started it: the
    /// moment the receipt reaction (the second) is queued.
    pub delivered_at_millis: Option<u64>,
    /// When the provider accepted the request's first sent reply, when that reply recorded a
    /// time. A permanently refused reply before it is not that reply.
    pub first_reply_sent_at_millis: Option<u64>,
    /// When the provider accepted the request's last sent reply, when that reply recorded a
    /// time. A permanently refused reply after it neither erases nor rewinds it.
    pub last_reply_sent_at_millis: Option<u64>,
    /// `pending`, `submitting`, `delivered` or `delivery_uncertain`.
    pub phase: &'static str,
    /// Why the prompt is not typed, or why its delivery is uncertain.
    pub delivery_error: Option<String>,
    /// Replies captured for the request.
    pub replies_captured: u32,
    /// Whether the request's replies are closed.
    pub replies_closed: bool,
    /// An operator settlement's kind (`delivered` or `abandoned`), when settled (#784).
    pub settlement: Option<String>,
    /// What it was delivered to, stamped at delivery (#897 chat-latency-stamps).
    pub stamp: Option<DeliveryStamp>,
    /// The target's turn for it, from its transcript (#897).
    pub turn_timing: Option<TurnTiming>,
}

/// One reply that is not sent, as `chat health` reports it. Retry fields are read when the
/// record carries them, and are `None` otherwise.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct UnsentReply {
    /// The request key.
    pub key: String,
    /// The reply's number within its request.
    pub ordinal: u32,
    /// Its phase as recorded, such as `pending`, `sending` or `failed`; a phase a newer build
    /// wrote lists as it is.
    pub phase: String,
    /// When the reply was captured.
    pub captured_at_millis: Option<u64>,
    /// Send attempts the outbound helper has made for it.
    pub send_attempts: Option<u64>,
    /// The helper's code for the last failed attempt, such as `operation_conflict`.
    pub last_send_failure_code: Option<String>,
    /// When the last attempt failed.
    pub last_send_failure_at_millis: Option<u64>,
    /// Why the reply will never be sent, when that is settled.
    pub send_permanent_failure: Option<String>,
}

/// The marker file whose modification time is the provider worker's last item.
const PROVIDER_ALIVE_FILE: &str = "provider-alive";
/// The marker file whose modification time is the owner loop's last round, and whose text is the
/// stall bound it runs with, in whole seconds (`0`: no bound).
const OWNER_LOOP_ALIVE_FILE: &str = "owner-loop-alive";
/// Where the coordinator's reply text comes from, and the replies its transcript holds that the
/// bridge never captured, as the owner loop last recorded them (#783 chat-reply-capture-miss).
const REPLY_SOURCE_FILE: &str = "reply-source.json";
const BOUND_REPLY_SOURCES_FILE: &str = "bound-reply-sources.json";
/// Most bound readers one document names, each with bounded misses (#3073).
const MAX_BOUND_REPLY_SOURCES_BYTES: usize = 1024 * 1024;
/// The largest small document or `reply-source.json` read, and the largest small document
/// written, so the writer never writes an alarm file its reader drops.
const MAX_SMALL_DOCUMENT_BYTES: usize = 256 * 1024;
/// The most text a marker carries: the owner loop's stall bound in whole seconds.
const MAX_MARKER_TEXT_BYTES: u64 = 64;

/// Whether the file a descriptor named is the tool's own private regular file: this account's,
/// no group or other bits, and at most one link. No links left is the complete earlier copy an
/// atomic rename replaced after the open, as the record reader has it; more than one is a hard
/// link to it.
fn private_regular_file(metadata: &fs::Metadata) -> bool {
    // SAFETY: geteuid takes no arguments and cannot fail.
    metadata.file_type().is_file()
        && metadata.uid() == unsafe { libc::geteuid() }
        && metadata.nlink() <= 1
        && metadata.permissions().mode() & 0o077 == 0
}

/// A marker as one checked descriptor: when it was written, in Unix milliseconds, with, when
/// `text` is asked, at most [`MAX_MARKER_TEXT_BYTES`] whose length did not change while they
/// were read, so an age and its bound name one copy. `O_NONBLOCK` means a pipe where a marker
/// belongs is refused by its type instead of blocking the worker that touches it, the owner loop
/// or the health command meant to diagnose them, and no link is followed, so a directory or a
/// pipe's modification time is never a liveness age. Only asked-for text is bounded: the
/// checkpoint's age is read here too, and it is longer than a marker's text.
fn marker_evidence(path: &Path, text: bool) -> Option<(u64, Option<Vec<u8>>)> {
    let mut file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    let metadata = file.metadata().ok()?;
    if !private_regular_file(&metadata) || (text && metadata.len() > MAX_MARKER_TEXT_BYTES) {
        return None;
    }
    let written = u64::try_from(
        metadata
            .modified()
            .ok()?
            .duration_since(UNIX_EPOCH)
            .ok()?
            .as_millis(),
    )
    .ok()?;
    if !text {
        return Some((written, None));
    }
    let mut bytes = Vec::new();
    Read::by_ref(&mut file)
        .take(MAX_MARKER_TEXT_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) != metadata.len() {
        return None;
    }
    Some((written, Some(bytes)))
}

fn modified_age(path: &Path, now_millis: u64) -> Option<u64> {
    let (written, _) = marker_evidence(path, false)?;
    // A service can beat between health's clock read and its marker read, so a modification time
    // a little ahead of `now_millis` is age zero, never a refusal.
    Some(now_millis.saturating_sub(written))
}

/// Replace `path` with exactly `bytes`: a unique private temporary beside it, created new
/// without following a link, renamed into place, and removed on failure, so a pipe or a link at
/// a predictable temporary name hangs nothing and has no target truncated, two writers share no
/// temporary, and a reader sees a whole earlier or later copy, never a torn one. A `durable`
/// write syncs the file and then the directory its rename changed; the best-effort markers stay
/// unsynced. Compact bytes, not `atomic_json`'s pretty ones, which would grow
/// `reply-source.json` toward its existing cap for no gain.
fn write_atomic_bytes(path: &Path, bytes: &[u8], durable: bool) -> Result<()> {
    let parent = path.parent().ok_or_else(|| {
        ChatRuntimeError::invalid(format!("chat state path has no parent: {}", path.display()))
    })?;
    let (temporary, mut file) =
        agent_queue::fsio::temporary_file(parent).map_err(agent::AgentError::from)?;
    let written = (|| -> Result<()> {
        file.write_all(bytes)?;
        if durable {
            file.sync_all()?;
        }
        fs::rename(&temporary, path)?;
        if durable {
            agent_queue::fsio::sync_directory(parent).map_err(agent::AgentError::from)?;
        }
        Ok(())
    })();
    if written.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    written
}

/// `error`, naming the reply at `path`: the strict-JSON and validation errors do not, and health
/// that fails on unreadable evidence must say which reply an operator has to repair.
fn reply_evidence_error(path: &Path, error: ChatRuntimeError) -> ChatRuntimeError {
    ChatRuntimeError::invalid(format!(
        "cannot read reply evidence {}: {error}",
        path.display()
    ))
}

/// The reply at `path` as plain JSON, with its phase: an object whose `request_key` and
/// `ordinal` are the path's and whose `phase` is a string, and no stricter, so a future phase or
/// retry field from another build, or a bare identity and phase, is read where the typed record
/// would refuse it. That is the one judgment both readers make past the send pointer, the times
/// probing the next ordinal and the unsent list reporting it, because health reads the times
/// first and latency reads them alone: a typed probe there would fail both commands on exactly
/// the record the plain reader was kept to list. Missing, corrupt, duplicate, public, linked,
/// pipe, over-cap, wrong-identity and phase-less evidence is still an error naming the path.
fn plain_reply_evidence(path: &Path, key: &str, ordinal: u32) -> Result<(Value, String)> {
    let reply = read_document::<Value>(path, MAX_REPLY_RECORD_BYTES)
        .map_err(|error| reply_evidence_error(path, error))?;
    let phase = reply
        .as_object()
        .and_then(|object| {
            (object.get("request_key").and_then(Value::as_str) == Some(key)
                && object.get("ordinal").and_then(Value::as_u64) == Some(u64::from(ordinal)))
            .then(|| object.get("phase").and_then(Value::as_str))
            .flatten()
        })
        .map(str::to_owned);
    let Some(phase) = phase else {
        return Err(ChatRuntimeError::invalid(format!(
            "reply evidence {} is not an object for the request and ordinal its path names, \
             with a phase",
            path.display()
        )));
    };
    Ok((reply, phase))
}

/// Unix milliseconds of an RFC 3339 time such as `2026-10-22T13:57:48.649079Z` or
/// `2026-10-22T09:57:48-04:00`; `None` for anything else, and for a time before the epoch. One
/// judgment, the prompt stamp's: real month lengths, an offset to 23:59, and digits only, so an
/// operator's `2026-02-31` is refused where it was silently the third of March and `+99:99` was
/// a time. A leap second takes that reading too, the last millisecond of the second before it,
/// where a second parser here rolled it into the next minute.
#[must_use]
pub fn parse_rfc3339_millis(text: &str) -> Option<u64> {
    let instant = crate::prompt_time::rfc3339_instant(text)?;
    let millis = i128::from(instant.seconds) * 1_000 + i128::from(instant.nanos / 1_000_000);
    u64::try_from(millis).ok()
}

impl BridgeState {
    /// The recorded times of `record`'s first and last sent replies, from its terminal prefix.
    ///
    /// The prefix starts at the durable send pointer and extends only while the next ordinal is
    /// itself `sent` or `failed`: that is a crash between a reply's terminal write and the
    /// pointer's, and a dropped held reply, not a search of the queue. That ordinal is probed as
    /// plain JSON ([`plain_reply_evidence`]) and any other phase stops the extension, a future
    /// build's or a bare record's included, so no non-terminal reply fails the times before the
    /// unsent list can list it; only a `sent` or `failed` ordinal admitted gets the typed read,
    /// as do the pointer's own, so a bare terminal phase is no record to admit and a
    /// non-terminal or unknown phase a scan meets inside it is still a named error. It is scanned
    /// forward to its first `sent` reply and backward to its last, with the replies read cached,
    /// and those replies' own times are reported, never the earliest or latest known time, so an
    /// old first reply with no recorded time stays `None` instead of borrowing the second's and
    /// a permanent failure at either end neither erases nor rewinds the sent replies beside it.
    /// An ordinary request costs about the two reads it always cost plus the first unsent one,
    /// and a terminal ordinal admitted past the pointer is read plain to decide and typed to
    /// admit; only a prefix that opens or closes with many permanent failures reads those, and
    /// no population is scanned under the snapshot lock to answer health. Every read made is
    /// propagated, wrapped with its path, and a non-terminal reply met inside the pointer's own
    /// prefix is an error, not a guess. A corrupt reply neither scan meets stays for startup
    /// recovery.
    fn sent_reply_times(&self, record: &RequestRecord) -> Result<(Option<u64>, Option<u64>)> {
        let mut cache: BTreeMap<u32, (ReplyPhase, Option<u64>)> = BTreeMap::new();
        let mut evidence = |ordinal: u32| -> Result<(ReplyPhase, Option<u64>)> {
            if let Some(read) = cache.get(&ordinal) {
                return Ok(read.clone());
            }
            let path = self.reply_path(&record.key, ordinal);
            let reply = self
                .read_reply(&record.key, ordinal)
                .map_err(|error| reply_evidence_error(&path, error))?;
            let read = (reply.phase, reply.sent_at_millis);
            cache.insert(ordinal, read.clone());
            Ok(read)
        };
        let mut end = record.next_send_ordinal.saturating_sub(1);
        while end < record.reply_count {
            let ordinal = end + 1;
            let path = self.reply_path(&record.key, ordinal);
            let (_, phase) = plain_reply_evidence(&path, &record.key, ordinal)?;
            if !matches!(phase.as_str(), "sent" | "failed") {
                break;
            }
            // Admitted only on its typed record, cached for the scans.
            evidence(ordinal)?;
            end = ordinal;
        }
        if end == 0 {
            return Ok((None, None));
        }
        // `Some(time)` is a sent reply, whose recorded time may itself be absent; `None` is a
        // permanent failure the scan steps over.
        let mut sent = |ordinal: u32| -> Result<Option<Option<u64>>> {
            let (phase, sent_at_millis) = evidence(ordinal)?;
            match phase {
                ReplyPhase::Sent => Ok(Some(sent_at_millis)),
                ReplyPhase::Failed => Ok(None),
                ReplyPhase::Pending | ReplyPhase::Sending => {
                    Err(ChatRuntimeError::invalid(format!(
                        "reply evidence {} is {} inside the terminal prefix its send pointer \
                         names",
                        self.reply_path(&record.key, ordinal).display(),
                        reply_phase_name(&phase)
                    )))
                }
            }
        };
        let mut first = None;
        for ordinal in 1..=end {
            if let Some(time) = sent(ordinal)? {
                first = time;
                break;
            }
        }
        let mut last = None;
        for ordinal in (1..=end).rev() {
            if let Some(time) = sent(ordinal)? {
                last = time;
                break;
            }
        }
        Ok((first, last))
    }

    /// Every retained request's stage times, oldest admission first.
    ///
    /// # Errors
    ///
    /// The state cannot be read, or a reply this reads is missing, corrupt or not the private
    /// evidence its path names, which is named rather than read as no reply. A future phase or a
    /// bare non-terminal record past the send pointer is none of those: it stops the prefix, as the
    /// unsent list lists it.
    pub fn request_times(&self) -> Result<Vec<RequestTimes>> {
        let _snapshot = self.lock_state_snapshot()?;
        let mut records = self.request_records()?;
        records.sort_by(|(left, _), (right, _)| {
            (left.admitted_at_millis, &left.key).cmp(&(right.admitted_at_millis, &right.key))
        });
        let mut times = Vec::with_capacity(records.len());
        for (record, _) in records {
            let (first_reply_sent_at_millis, last_reply_sent_at_millis) =
                self.sent_reply_times(&record)?;
            times.push(RequestTimes {
                posted_at_millis: parse_rfc3339_millis(&record.message.created_at),
                thread_id: record.message.thread_id.clone(),
                admitted_at_millis: record.admitted_at_millis,
                acknowledged_at_millis: record.ack_completed_at_millis,
                accepted_at_millis: record.accepted_at_millis,
                delivered_at_millis: record.delivered_at_millis,
                first_reply_sent_at_millis,
                last_reply_sent_at_millis,
                phase: request_phase_name(&record.phase),
                delivery_error: record.delivery_error.clone(),
                replies_captured: record.reply_count,
                replies_closed: record.reply_closed,
                settlement: record
                    .settlement
                    .as_ref()
                    .map(|settlement| settlement.kind.as_str().to_owned()),
                stamp: record.stamp.clone(),
                turn_timing: record.turn_timing.clone(),
                key: record.key,
            });
        }
        Ok(times)
    }

    /// Every captured reply of a retained request that is not sent, read as plain JSON so that
    /// retry fields recorded by any build are reported. Identity and a phase are still required,
    /// and no stricter record is: a future phase or retry field from another build lists, which is
    /// why this is not a typed reply read, and capture and retry fields stay optional.
    ///
    /// # Errors
    ///
    /// The state cannot be read, or a reply the request record says exists is missing under the
    /// snapshot lock, corrupt, public, linked, over its cap, or not an object for the request and
    /// ordinal its path names, with a phase. Each is named rather than skipped, so health never
    /// calls a bridge ok with a stuck reply it never listed.
    pub fn unsent_replies(&self) -> Result<Vec<UnsentReply>> {
        let _snapshot = self.lock_state_snapshot()?;
        let mut unsent = Vec::new();
        for (record, _) in self.request_records()? {
            for ordinal in record.next_send_ordinal.max(1)..record.next_reply_ordinal {
                let path = self.reply_path(&record.key, ordinal);
                let (reply, phase) = plain_reply_evidence(&path, &record.key, ordinal)?;
                if phase == "sent" {
                    continue;
                }
                let text = |name: &str| reply[name].as_str().map(str::to_owned);
                unsent.push(UnsentReply {
                    key: record.key.clone(),
                    ordinal,
                    phase: phase.clone(),
                    captured_at_millis: reply["captured_at_millis"].as_u64(),
                    send_attempts: reply["send_attempts"].as_u64(),
                    last_send_failure_code: text("last_send_failure_code"),
                    last_send_failure_at_millis: reply["last_send_failure_at_millis"].as_u64(),
                    // Only the settled case its field promises. A permanently refused threaded
                    // send records the refusal while the reply stays `sending` under its
                    // top-level fallback, so copying it whatever the phase reported a fallback
                    // still to send as never to be sent and took it out of the stuck count; its
                    // attempts, failure code and capture time are what judge it.
                    send_permanent_failure: (phase == "failed")
                        .then(|| text("send_permanent_failure"))
                        .flatten(),
                });
            }
        }
        Ok(unsent)
    }

    /// Touch `provider-alive` in the state directory: the provider worker does at each item it
    /// takes from an open subscription, heartbeats included, at most every few seconds, so its
    /// modification time says the event stream is alive even on a quiet channel. Only the time
    /// changes and nothing is synced; a failure is ignored. The open follows no link and waits on
    /// no pipe, and the same descriptor contract its reader requires is checked before the touch,
    /// so a pipe, link or foreign file loses the touch instead of blocking the provider worker for
    /// ever, best-effort as it always was.
    pub(crate) fn note_provider_alive(&self) {
        if !matches!(self.try_begin_mutation(), Ok(Some(_))) {
            return;
        }
        let Ok(file) = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(self.root.join(PROVIDER_ALIVE_FILE))
        else {
            return;
        };
        if file
            .metadata()
            .is_ok_and(|metadata| private_regular_file(&metadata))
        {
            let _ = file.set_modified(SystemTime::now());
        }
    }

    /// How long ago the provider worker last took an item from an open subscription, in
    /// milliseconds; `None` when no service built with this record has run on the state, or its
    /// marker is not the tool's own private regular file.
    #[must_use]
    pub fn provider_alive_age_millis(&self, now_millis: u64) -> Option<u64> {
        modified_age(&self.root.join(PROVIDER_ALIVE_FILE), now_millis)
    }

    /// Rewrite `owner-loop-alive` in the state directory: the owner loop does at each round, at
    /// most every few seconds, so its modification time says the loop is turning, and its text
    /// records `stall_after`, the bound past which `chat health` calls a quiet loop stalled.
    /// Nothing is synced; a failure is ignored. The whole marker is renamed into place, never
    /// truncated and then written, so a health read between the two can no longer see an empty or
    /// partial bound it cannot tell from no bound. The text stays whole seconds, rounded up for a
    /// nonzero bound so health never calls a loop stalled before its watchdog would.
    pub(crate) fn note_owner_loop_alive(&self, stall_after: Option<Duration>) {
        if !matches!(self.try_begin_mutation(), Ok(Some(_))) {
            return;
        }
        let seconds = stall_after.map_or(0, |bound| {
            if bound.is_zero() {
                0
            } else {
                bound
                    .as_secs()
                    .saturating_add(u64::from(bound.subsec_nanos() > 0))
            }
        });
        let _ = write_atomic_bytes(
            &self.root.join(OWNER_LOOP_ALIVE_FILE),
            format!("{seconds}\n").as_bytes(),
            false,
        );
    }

    /// How long ago the owner loop last turned, in milliseconds, with the stall bound it ran with
    /// (`None`: no bound); `None` when no service built with this record has run on the state.
    /// Age and bound name one checked copy, and the bound is digits with an optional final
    /// newline, nothing else, `0` being no bound: a present marker that is a pipe, link,
    /// directory, public, hard-linked, oversize or not that text is `None` whole, never an age
    /// with a silently dropped bound a stalled loop could hide behind.
    #[must_use]
    pub fn owner_loop_alive(&self, now_millis: u64) -> Option<(u64, Option<Duration>)> {
        let (written, text) = marker_evidence(&self.root.join(OWNER_LOOP_ALIVE_FILE), true)?;
        let text = text?;
        let digits = text.strip_suffix(b"\n").unwrap_or(&text);
        if digits.is_empty() || !digits.iter().all(u8::is_ascii_digit) {
            return None;
        }
        let seconds: u64 = std::str::from_utf8(digits).ok()?.parse().ok()?;
        let bound = (seconds > 0).then(|| Duration::from_secs(seconds));
        Some((now_millis.saturating_sub(written), bound))
    }

    /// Rewrite `reply-source.json` in the state directory with `document`: where the
    /// coordinator's reply text comes from and the capture misses, which the owner loop records
    /// when they change. Nothing is synced; a failure is ignored.
    pub(crate) fn note_reply_source(&self, document: &Value) {
        if !matches!(self.try_begin_mutation(), Ok(Some(_))) {
            return;
        }
        let _ = write_atomic_bytes(
            &self.root.join(REPLY_SOURCE_FILE),
            format!("{document}\n").as_bytes(),
            false,
        );
    }

    /// Replace the small document `name` in the state directory with `document`, privately and
    /// atomically: the owner alarm's state and silence (#830 chat-bridge-warning-backoff). Its file
    /// sync is kept and the directory sync its rename lacked is gained, and two `chat alarm`
    /// writers no longer share one predictable temporary.
    ///
    /// # Errors
    ///
    /// The document cannot be written, or its encoded bytes, final newline included, pass the
    /// limit its reader takes, refused before anything is written and naming the size and cap.
    pub(crate) fn write_small_document(&self, name: &str, document: &Value) -> Result<()> {
        let _gate = self.begin_mutation()?;
        let path = self.root.join(name);
        let encoded = format!("{document}\n");
        if encoded.len() > MAX_SMALL_DOCUMENT_BYTES {
            return Err(ChatRuntimeError::invalid(format!(
                "small document {} is {} bytes, over the {MAX_SMALL_DOCUMENT_BYTES}-byte limit",
                path.display(),
                encoded.len()
            )));
        }
        write_atomic_bytes(&path, encoded.as_bytes(), true)
    }

    /// The small document `name` in the state directory, when it exists and parses: through the
    /// record reader, so bounded, private and regular, no link followed, strict JSON with
    /// duplicate keys refused, and a length that changed refused. Absence, corruption and a pipe
    /// all stay `None`, because the callers that could say more keep their shape, but none of them
    /// hangs the owner loop that reads the alarm silence at every alarm step, and a present file is
    /// never truncated into a different document.
    #[must_use]
    pub(crate) fn small_document(&self, name: &str) -> Option<Value> {
        read_document(&self.root.join(name), MAX_SMALL_DOCUMENT_BYTES).ok()
    }

    /// `reply-source.json`, when a service built with it recorded one and it parses, through the
    /// same checked record reader as a small document.
    #[must_use]
    pub fn reply_source_record(&self) -> Option<Value> {
        read_document(&self.root.join(REPLY_SOURCE_FILE), MAX_SMALL_DOCUMENT_BYTES).ok()
    }

    /// Rewrite `bound-reply-sources.json` (#3073): every bound reader, its
    /// source or honest problem, and its capture misses. Best effort, as
    /// [`Self::note_reply_source`] is. An oversized document becomes a
    /// small degraded summary in its place, because leaving the previous
    /// readers there would report a fleet that no longer stands.
    pub(crate) fn note_bound_reply_sources(&self, document: &Value) {
        // Best effort never means ungated (#3085): an archived or
        // fenced bridge takes no sources document either.
        if !matches!(self.try_begin_mutation(), Ok(Some(_))) {
            return;
        }
        let encoded = format!("{document}\n");
        let encoded = if encoded.len() > MAX_BOUND_REPLY_SOURCES_BYTES {
            let summary = serde_json::json!({
                "schema": document["schema"],
                "agent": document["agent"],
                "readers": [],
                "problems": [{
                    "stored_agent": "(all bound agents)",
                    "problem": "sources-oversized",
                    "detail": format!(
                        "the bound reply sources document was {} bytes, over the \
                         {MAX_BOUND_REPLY_SOURCES_BYTES}-byte limit, so its {} reader(s) and \
                         {} problem(s) are counted here rather than named; the previous \
                         document was replaced, not kept",
                        encoded.len(),
                        document["readers"].as_array().map_or(0, Vec::len),
                        document["problems"].as_array().map_or(0, Vec::len),
                    ),
                    "request_count": 0,
                    "reply_ids": [],
                }],
                "limits": document["limits"],
                "cursors": document["cursors"],
                "written_at_millis": document["written_at_millis"],
            });
            format!("{summary}\n")
        } else {
            encoded
        };
        let _ = write_atomic_bytes(
            &self.root.join(BOUND_REPLY_SOURCES_FILE),
            encoded.as_bytes(),
            false,
        );
    }

    /// `bound-reply-sources.json`, when a service recorded one and it parses.
    #[must_use]
    pub fn bound_reply_sources(&self) -> Option<Value> {
        read_document(
            &self.root.join(BOUND_REPLY_SOURCES_FILE),
            MAX_BOUND_REPLY_SOURCES_BYTES,
        )
        .ok()
    }

    /// The process holding this state's runner lease, that is the running `chat run`, if any.
    /// Exclusive contention is proved first ([`Self::runner_lease_held`]), so a shared probe
    /// lock or a link at `.run.lock` to an unrelated locked file names no runner (#3049
    /// chat-lookup-state-failures); `/proc/locks` then only names the holder it can see.
    #[must_use]
    pub fn runner_pid(&self) -> Option<u64> {
        self.runner_lease_held()
            .then(|| crate::lock_wait::holder_of(&self.root.join(".run.lock")))
            .flatten()
    }

    /// Whether this state's runner lease is held exclusively.
    /// `/proc/locks` leaves out a lock whose holder is in a PID namespace the reader cannot see,
    /// as from a sandboxed shell with its own `/proc`, so `chat health` there called a running
    /// bridge down (#2338). This tries a shared lock without waiting on a proved private
    /// regular `.run.lock` of this user, no link followed and no pipe waited on, and releases
    /// it at once: refused means an exclusive holder, the only kind a runner takes. An absent
    /// or damaged lock is stopped, because no runner could have taken its lease through it.
    /// A runner starting in that instant tries its lease again
    /// ([`BridgeState::acquire_runner_lease`]).
    #[must_use]
    pub fn runner_lease_held(&self) -> bool {
        let Ok(file) = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(self.root.join(".run.lock"))
        else {
            return false;
        };
        // SAFETY: geteuid has no preconditions.
        let uid = unsafe { libc::geteuid() };
        if !file.metadata().is_ok_and(|metadata| {
            metadata.is_file() && metadata.uid() == uid && metadata.mode() & 0o077 == 0
        }) {
            return false;
        }
        match fs2::FileExt::try_lock_shared(&file) {
            Ok(()) => {
                let _ = fs2::FileExt::unlock(&file);
                false
            }
            Err(error) => error.raw_os_error() == fs2::lock_contended_error().raw_os_error(),
        }
    }

    /// How long ago the checkpoint, which the provider worker rewrites with each batch it commits,
    /// was last written, in milliseconds; `None` when it is not the tool's own private regular
    /// file, so no link, directory or pipe lends it a modification time.
    #[must_use]
    pub fn checkpoint_age_millis(&self, now_millis: u64) -> Option<u64> {
        modified_age(&self.root.join("checkpoint.json"), now_millis)
    }
}

#[cfg(test)]
mod tests {
    use crate::chat_runtime::tests::{config, indexed_delivery, temporary};

    use super::*;

    /// A real bridge state with no request, for the markers and documents.
    fn bare(name: &str) -> (BridgeState, PathBuf) {
        let root = temporary(name);
        let state = BridgeState::initialize(&root, config()).expect("initialize");
        (state, root)
    }

    /// A real bridge state holding one admitted request, whose records a test then puts in their
    /// terminal shapes directly, as the runtime tests do.
    fn bridge(name: &str) -> (BridgeState, String, PathBuf) {
        let (state, root) = bare(name);
        let key = state
            .admit_batch(&indexed_delivery(1, 1))
            .expect("admission")
            .new_request_keys
            .remove(0);
        (state, key, root)
    }

    fn reply(key: &str, ordinal: u32, phase: ReplyPhase, sent: Option<u64>) -> ReplyRecord {
        let mut reply =
            ReplyRecord::new(key, ordinal, format!("reply {ordinal}")).expect("reply record");
        reply.captured_at_millis = 100;
        reply.phase = phase;
        match reply.phase {
            ReplyPhase::Sent => {
                reply.provider_message_id = Some(format!("messages/{ordinal}"));
                reply.sent_at_millis = sent;
                reply.send_attempts = 1;
            }
            ReplyPhase::Failed => {
                reply.send_permanent_failure =
                    Some("the provider permanently refused it".to_owned());
                reply.send_attempts = 1;
            }
            ReplyPhase::Pending | ReplyPhase::Sending => {}
        }
        reply
    }

    /// `key`'s request record saying `count` replies exist and the pointer is at `next_send`,
    /// with no reply file left from an earlier shape.
    fn counts(state: &BridgeState, key: &str, count: u32, next_send: u32, bytes: u64) {
        for entry in fs::read_dir(state.root.join("replies")).expect("replies") {
            let _ = fs::remove_file(entry.expect("reply entry").path());
        }
        let mut request = state.read_request(key).expect("request");
        request.reply_count = count;
        request.next_reply_ordinal = count + 1;
        request.next_send_ordinal = next_send;
        request.reply_bytes = bytes;
        write_document(&state.request_path(key), &request).expect("request shape");
    }

    fn shape(state: &BridgeState, key: &str, replies: &[ReplyRecord], next_send: u32) {
        counts(
            state,
            key,
            u32::try_from(replies.len()).expect("reply count"),
            next_send,
            replies.iter().map(|reply| reply.reserved_bytes).sum(),
        );
        for reply in replies {
            write_document(&state.reply_path(key, reply.ordinal), reply).expect("reply shape");
        }
    }

    fn clear(path: &Path) {
        if fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_dir()) {
            let _ = fs::remove_dir(path);
        } else {
            let _ = fs::remove_file(path);
        }
    }

    fn write_private(path: &Path, bytes: &[u8]) {
        clear(path);
        fs::write(path, bytes).expect("private file");
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).expect("private mode");
    }

    fn fifo(path: &Path) {
        clear(path);
        let name = CString::new(path.as_os_str().as_bytes()).expect("pipe path");
        // SAFETY: `name` is a valid NUL-terminated path; mkfifo only creates the node.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
    }

    /// `work` on a thread, with a guard that bounds how long a hang may last, not how fast a
    /// loaded host must answer.
    fn promptly<T: Send + 'static>(label: &str, work: impl FnOnce() -> T + Send + 'static) -> T {
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = sender.send(work());
        });
        receiver
            .recv_timeout(Duration::from_secs(60))
            .unwrap_or_else(|_| panic!("{label} must not hang"))
    }

    fn refused<T: std::fmt::Debug>(result: Result<T>, path: &Path, label: &str) {
        let error = result.expect_err(label).to_string();
        assert!(
            error.contains(&path.display().to_string()),
            "{label}: {error}"
        );
    }

    fn mode(path: &Path) -> u32 {
        fs::metadata(path).expect("metadata").permissions().mode() & 0o777
    }

    #[test]
    fn sent_times_are_the_first_and_last_sent_replies_of_the_terminal_prefix() {
        // #3030 chat-health-reply-evidence, with no corruption anywhere: only ordinals 1 and the
        // pointer's last were read, so a permanent failure erased or rewound the replies the
        // provider had accepted beside it, and the live latency stages lost the request.
        let (state, key, root) = bridge("observe-sent-times");
        let sent = |ordinal, time| reply(&key, ordinal, ReplyPhase::Sent, time);
        let failed = |ordinal| reply(&key, ordinal, ReplyPhase::Failed, None);
        let pending = |ordinal| reply(&key, ordinal, ReplyPhase::Pending, None);
        let cases = vec![
            ("no replies", Vec::new(), 1, (None, None)),
            (
                "an ordinary sent pair",
                vec![sent(1, Some(1_000)), sent(2, Some(2_000))],
                3,
                (Some(1_000), Some(2_000)),
            ),
            (
                "a failure first",
                vec![failed(1), sent(2, Some(2_000))],
                3,
                (Some(2_000), Some(2_000)),
            ),
            (
                "a failure last",
                vec![sent(1, Some(1_000)), sent(2, Some(2_000)), failed(3)],
                4,
                (Some(1_000), Some(2_000)),
            ),
            (
                "failures at both ends",
                vec![failed(1), sent(2, Some(2_000)), failed(3)],
                4,
                (Some(2_000), Some(2_000)),
            ),
            (
                "nothing sent",
                vec![failed(1), failed(2), pending(3)],
                3,
                (None, None),
            ),
            (
                "a crash between the sent write and the pointer's",
                vec![sent(1, Some(1_000)), pending(2)],
                1,
                (Some(1_000), Some(1_000)),
            ),
            (
                "a dropped held reply at the pointer",
                vec![sent(1, Some(1_000)), failed(2), pending(3)],
                2,
                (Some(1_000), Some(1_000)),
            ),
            (
                "an old first reply with no time borrows none",
                vec![sent(1, None), sent(2, Some(2_000))],
                3,
                (None, Some(2_000)),
            ),
            (
                "an old last reply with no time borrows none",
                vec![sent(1, Some(1_000)), sent(2, None)],
                3,
                (Some(1_000), None),
            ),
            (
                "a sent reply after the first unsent one is no queue search",
                vec![pending(1), sent(2, Some(2_000))],
                1,
                (None, None),
            ),
        ];
        for (label, replies, next_send, expected) in cases {
            shape(&state, &key, &replies, next_send);
            let times = state.request_times().expect(label);
            assert_eq!(
                (
                    times[0].first_reply_sent_at_millis,
                    times[0].last_reply_sent_at_millis
                ),
                expected,
                "{label}"
            );
        }
        // Neither scan meets a corrupt reply between the sent ends, because no population is
        // read under the snapshot lock to answer health; startup recovery judges that one.
        shape(
            &state,
            &key,
            &[
                sent(1, Some(1_000)),
                sent(2, Some(1_500)),
                sent(3, Some(2_000)),
            ],
            4,
        );
        write_private(&state.reply_path(&key, 2), b"{truncated");
        let times = state.request_times().expect("the ends alone");
        assert_eq!(
            (
                times[0].first_reply_sent_at_millis,
                times[0].last_reply_sent_at_millis
            ),
            (Some(1_000), Some(2_000))
        );
        // A non-terminal reply a scan does meet inside the pointer's own prefix is an error
        // naming it, at either end, not a guess.
        for (label, replies, ordinal) in [
            ("pending first", vec![pending(1), sent(2, Some(2_000))], 1),
            ("pending last", vec![sent(1, Some(1_000)), pending(2)], 2),
        ] {
            shape(&state, &key, &replies, 3);
            refused(
                state.request_times(),
                &state.reply_path(&key, ordinal),
                label,
            );
        }
        fs::remove_dir_all(&root).expect("cleanup");
    }

    #[test]
    fn unreadable_reply_evidence_is_an_error_naming_it_and_a_future_record_still_lists() {
        // #3030: both readers dropped every reply they could not read, although the request says
        // the ordinal exists and the snapshot lock excludes writers, so health could call a
        // bridge ok with a stuck reply it never listed. One reply at the pointer is read by both.
        let (state, key, root) = bridge("observe-unreadable-reply");
        let path = state.reply_path(&key, 1);
        let pending = reply(&key, 1, ReplyPhase::Pending, None);
        let both = |state: &BridgeState, label: &str| {
            refused(state.request_times(), &path, label);
            refused(state.unsent_replies(), &path, label);
        };
        shape(&state, &key, std::slice::from_ref(&pending), 1);
        fs::remove_file(&path).expect("missing reply");
        both(&state, "missing");
        write_private(&path, b"{truncated");
        both(&state, "corrupt");
        write_private(
            &path,
            format!(
                "{{\"request_key\":\"{key}\",\"request_key\":\"{key}\",\"ordinal\":1,\
                 \"phase\":\"pending\"}}\n"
            )
            .as_bytes(),
        );
        both(&state, "a duplicate key");
        write_private(&path, &vec![b'x'; MAX_REPLY_RECORD_BYTES + 1]);
        both(&state, "over the cap");
        shape(&state, &key, std::slice::from_ref(&pending), 1);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).expect("public reply");
        both(&state, "public");
        let target = root.join("reply-target.json");
        write_document(&target, &pending).expect("link target");
        clear(&path);
        std::os::unix::fs::symlink(&target, &path).expect("linked reply");
        both(&state, "linked");
        fifo(&path);
        let worker = state.clone();
        let errors = promptly("a pipe reply", move || {
            (
                worker.request_times().expect_err("times").to_string(),
                worker.unsent_replies().expect_err("unsent").to_string(),
            )
        });
        assert!(
            errors.0.contains(&path.display().to_string()),
            "{}",
            errors.0
        );
        assert!(
            errors.1.contains(&path.display().to_string()),
            "{}",
            errors.1
        );

        // The plain-JSON reader requires the identity its path names and a phase: a phase-less
        // document was `unknown`, and a `sent` document for another ordinal was skipped.
        for (label, document) in [
            (
                "another request",
                json!({"request_key": "0".repeat(64), "ordinal": 1, "phase": "pending"}),
            ),
            (
                "another ordinal",
                json!({"request_key": key, "ordinal": 2, "phase": "pending"}),
            ),
            (
                "a sent reply for another ordinal",
                json!({"request_key": key, "ordinal": 2, "phase": "sent"}),
            ),
            ("no phase", json!({"request_key": key, "ordinal": 1})),
            (
                "a phase that is no string",
                json!({"request_key": key, "ordinal": 1, "phase": 1}),
            ),
            ("no object", json!(["pending"])),
        ] {
            counts(&state, &key, 1, 1, pending.reserved_bytes);
            write_document(&path, &document).expect(label);
            // The probe past the pointer too, not only the list: health reads the times first.
            both(&state, label);
        }
        // And no stricter, in both readers together: health calls `request_times` before
        // `unsent_replies` (and latency calls it alone), so a future phase and retry field from
        // another build, and a bare identity and phase, must stop the terminal prefix rather
        // than fail the typed read the plain-JSON reader was kept to avoid. At the pointer with
        // the sent times before it intact, and again after crash-lag terminal ordinals the
        // pointer has not passed.
        for future in [true, false] {
            for crash_lag in [false, true] {
                let label = match (future, crash_lag) {
                    (true, false) => "a future record at the pointer",
                    (true, true) => "a future record after a crash lag",
                    (false, false) => "a bare record at the pointer",
                    (false, true) => "a bare record after a crash lag",
                };
                let (ordinal, replies, next_send) = if crash_lag {
                    (
                        3,
                        vec![
                            reply(&key, 1, ReplyPhase::Sent, Some(1_000)),
                            reply(&key, 2, ReplyPhase::Failed, None),
                            reply(&key, 3, ReplyPhase::Pending, None),
                        ],
                        1,
                    )
                } else {
                    (
                        2,
                        vec![
                            reply(&key, 1, ReplyPhase::Sent, Some(1_000)),
                            reply(&key, 2, ReplyPhase::Pending, None),
                        ],
                        2,
                    )
                };
                shape(&state, &key, &replies, next_send);
                let document = if future {
                    json!({"request_key": key, "ordinal": ordinal,
                           "phase": "paced_by_a_newer_build",
                           "captured_at_millis": 123, "send_attempts": 2,
                           "last_send_failure_code": "paced",
                           "future_retry": {"after_millis": 5},
                           "send_permanent_failure": "not settled"})
                } else {
                    json!({"request_key": key, "ordinal": ordinal, "phase": "pending"})
                };
                write_document(&state.reply_path(&key, ordinal), &document).expect(label);
                let times = state.request_times().expect(label);
                assert_eq!(
                    (
                        times[0].first_reply_sent_at_millis,
                        times[0].last_reply_sent_at_millis
                    ),
                    (Some(1_000), Some(1_000)),
                    "{label}"
                );
                let unsent = state.unsent_replies().expect(label);
                // A crash lag also lists the failed ordinal the pointer has not passed.
                assert_eq!(unsent.len(), if crash_lag { 2 } else { 1 }, "{label}");
                let listed = unsent.last().expect(label);
                assert_eq!(listed.ordinal, ordinal, "{label}");
                if future {
                    assert_eq!(listed.phase, "paced_by_a_newer_build", "{label}");
                    assert_eq!(listed.captured_at_millis, Some(123), "{label}");
                    assert_eq!(listed.send_attempts, Some(2), "{label}");
                    assert_eq!(
                        listed.last_send_failure_code.as_deref(),
                        Some("paced"),
                        "{label}"
                    );
                    assert_eq!(listed.send_permanent_failure, None, "{label}");
                } else {
                    assert_eq!(listed.phase, "pending", "{label}");
                    assert_eq!(listed.captured_at_millis, None, "{label}");
                }
            }
        }
        // The plain probe is only past the pointer, and only to decide admission: a future
        // phase a scan meets inside the pointer's own prefix is still the typed read's named
        // error, and a bare `sent` or `failed` past it is no terminal record to admit.
        counts(&state, &key, 1, 2, pending.reserved_bytes);
        write_document(
            &path,
            &json!({"request_key": key, "ordinal": 1, "phase": "paced_by_a_newer_build"}),
        )
        .expect("future reply inside the pointer");
        refused(state.request_times(), &path, "future inside the pointer");
        for phase in ["sent", "failed"] {
            counts(&state, &key, 1, 1, pending.reserved_bytes);
            write_document(
                &path,
                &json!({"request_key": key, "ordinal": 1, "phase": phase}),
            )
            .expect("bare terminal reply");
            refused(state.request_times(), &path, phase);
        }
        // A sent reply the pointer has not passed yet is still no unsent reply.
        shape(
            &state,
            &key,
            &[reply(&key, 1, ReplyPhase::Sent, Some(1_000))],
            1,
        );
        assert!(state.unsent_replies().expect("crash lag").is_empty());
        fs::remove_dir_all(&root).expect("cleanup");
    }

    #[test]
    fn a_fallback_still_to_send_is_not_a_reply_that_will_never_be_sent() {
        // #3030: a permanently refused threaded send records the refusal while the reply stays
        // `sending` under its top-level fallback, and copying the field whatever the phase made
        // health degrade it as will-not-be-sent and exclude it from the stuck count.
        let (state, key, root) = bridge("observe-fallback");
        let mut fallback = reply(&key, 1, ReplyPhase::Sending, None);
        fallback.captured_at_millis = 123;
        fallback.send_attempts = 3;
        fallback.last_send_failure_code = Some("operation_conflict".to_owned());
        fallback.last_send_failure_at_millis = Some(456);
        fallback.send_permanent_failure = Some(
            "the threaded send was permanently refused; posting the reply at the top level \
             of the channel instead"
                .to_owned(),
        );
        fallback.send_fallback_request_id =
            Some(random_operation_uuid().expect("fallback operation"));
        shape(&state, &key, &[fallback], 1);
        let unsent = state.unsent_replies().expect("the fallback lists");
        assert_eq!(unsent.len(), 1);
        assert_eq!(unsent[0].phase, "sending");
        assert_eq!(unsent[0].send_permanent_failure, None);
        assert_eq!(unsent[0].captured_at_millis, Some(123));
        assert_eq!(unsent[0].send_attempts, Some(3));
        assert_eq!(
            unsent[0].last_send_failure_code.as_deref(),
            Some("operation_conflict")
        );
        assert_eq!(unsent[0].last_send_failure_at_millis, Some(456));
        // The settled case keeps its reason, at the pointer as a crash or a drop leaves it.
        shape(
            &state,
            &key,
            &[
                reply(&key, 1, ReplyPhase::Failed, None),
                reply(&key, 2, ReplyPhase::Pending, None),
            ],
            1,
        );
        let unsent = state.unsent_replies().expect("the failed reply lists");
        assert_eq!(unsent.len(), 2);
        assert_eq!(unsent[0].phase, "failed");
        assert_eq!(
            unsent[0].send_permanent_failure.as_deref(),
            Some("the provider permanently refused it")
        );
        assert_eq!(
            (
                unsent[1].phase.as_str(),
                unsent[1].send_permanent_failure.as_deref()
            ),
            ("pending", None)
        );
        fs::remove_dir_all(&root).expect("cleanup");
    }

    #[test]
    fn a_pipe_marker_hangs_no_worker_and_no_link_lends_an_age() {
        // #3030: the provider worker opened its marker write-only and followed links, so a pipe
        // there blocked that worker for ever, and an age accepted a link's, a directory's or a
        // pipe's modification time.
        let (state, root) = bare("observe-provider-marker");
        let path = root.join(PROVIDER_ALIVE_FILE);
        assert_eq!(state.provider_alive_age_millis(unix_millis()), None);
        state.note_provider_alive();
        assert_eq!(mode(&path), 0o600);
        assert!(state.provider_alive_age_millis(unix_millis()).is_some());
        // A beat between health's clock read and its marker read is age zero.
        assert_eq!(state.provider_alive_age_millis(0), Some(0));
        // The checkpoint initialize wrote is longer than a marker's text and keeps its age.
        let checkpoint = root.join("checkpoint.json");
        assert!(fs::metadata(&checkpoint).expect("checkpoint").len() > MAX_MARKER_TEXT_BYTES);
        assert!(state.checkpoint_age_millis(unix_millis()).is_some());

        fifo(&path);
        let worker = state.clone();
        assert_eq!(
            promptly("a pipe provider marker", move || {
                worker.note_provider_alive();
                worker.provider_alive_age_millis(unix_millis())
            }),
            None
        );
        assert!(
            !fs::symlink_metadata(&path)
                .expect("the pipe is left")
                .file_type()
                .is_file(),
            "the touch was lost, not the worker"
        );
        let target = root.join("marker-target");
        write_private(&target, b"keep");
        let touched = fs::metadata(&target)
            .expect("target")
            .modified()
            .expect("time");
        clear(&path);
        std::os::unix::fs::symlink(&target, &path).expect("linked marker");
        state.note_provider_alive();
        assert_eq!(state.provider_alive_age_millis(unix_millis()), None);
        assert_eq!(fs::read(&target).expect("target bytes"), b"keep");
        assert_eq!(
            fs::metadata(&target)
                .expect("target")
                .modified()
                .expect("time"),
            touched,
            "no link target was touched"
        );
        write_private(&path, b"");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).expect("public marker");
        let touched = fs::metadata(&path)
            .expect("marker")
            .modified()
            .expect("time");
        state.note_provider_alive();
        assert_eq!(state.provider_alive_age_millis(unix_millis()), None);
        assert_eq!(
            fs::metadata(&path)
                .expect("marker")
                .modified()
                .expect("time"),
            touched,
            "a foreign file loses the touch"
        );
        clear(&path);
        fs::create_dir(&path).expect("directory marker");
        state.note_provider_alive();
        assert_eq!(state.provider_alive_age_millis(unix_millis()), None);
        write_private(&path, b"");
        fs::hard_link(&path, root.join("marker-hard-link")).expect("hard-linked marker");
        assert_eq!(state.provider_alive_age_millis(unix_millis()), None);

        clear(&checkpoint);
        std::os::unix::fs::symlink(&target, &checkpoint).expect("linked checkpoint");
        assert_eq!(state.checkpoint_age_millis(unix_millis()), None);
        fifo(&checkpoint);
        let worker = state.clone();
        assert_eq!(
            promptly("a pipe checkpoint", move || {
                worker.checkpoint_age_millis(unix_millis())
            }),
            None
        );
        fs::remove_dir_all(&root).expect("cleanup");
    }

    #[test]
    fn the_owner_loop_bound_is_one_whole_checked_copy_or_no_marker() {
        // #3030: the bound was truncated in place and then written, its age and text were two
        // path lookups, and every failure mapped to no bound, so a torn read called a stalled
        // loop ok, and a pipe there hung its unbounded read and its write.
        let (state, root) = bare("observe-owner-marker");
        let path = root.join(OWNER_LOOP_ALIVE_FILE);
        assert_eq!(state.owner_loop_alive(unix_millis()), None);
        state.note_owner_loop_alive(Some(Duration::from_secs(300)));
        assert_eq!(fs::read(&path).expect("marker bytes"), b"300\n");
        assert_eq!(mode(&path), 0o600);
        let (_, bound) = state
            .owner_loop_alive(unix_millis())
            .expect("a turning loop");
        assert_eq!(bound, Some(Duration::from_secs(300)));
        assert_eq!(
            state.owner_loop_alive(0),
            Some((0, Some(Duration::from_secs(300))))
        );
        for (label, given, text, bound) in [
            ("no bound", None, "0\n", None),
            ("a zero bound", Some(Duration::ZERO), "0\n", None),
            (
                "a fractional bound rounds up",
                Some(Duration::from_millis(60_500)),
                "61\n",
                Some(Duration::from_secs(61)),
            ),
            (
                "a subsecond bound is not no bound",
                Some(Duration::from_millis(500)),
                "1\n",
                Some(Duration::from_secs(1)),
            ),
        ] {
            state.note_owner_loop_alive(given);
            assert_eq!(fs::read_to_string(&path).expect(label), text, "{label}");
            assert_eq!(
                state.owner_loop_alive(unix_millis()).expect(label).1,
                bound,
                "{label}"
            );
        }
        write_private(&path, b"300");
        assert_eq!(
            state.owner_loop_alive(unix_millis()).expect("no newline").1,
            Some(Duration::from_secs(300))
        );
        // Exactly the text cap reads; one byte over is no marker, although its zeros parse.
        write_private(&path, format!("{}\n", "0".repeat(63)).as_bytes());
        assert_eq!(
            state.owner_loop_alive(unix_millis()).expect("at the cap").1,
            None
        );
        write_private(&path, format!("{}\n", "0".repeat(64)).as_bytes());
        assert_eq!(state.owner_loop_alive(unix_millis()), None, "oversize");

        for torn in [
            &b""[..],
            b"\n",
            b"30x\n",
            b" 300\n",
            b"300 \n",
            b"300\n\n",
            b"300\r\n",
            b"+300\n",
            b"-1\n",
            b"999999999999999999999\n",
            b"\xff\n",
        ] {
            write_private(&path, torn);
            assert_eq!(
                state.owner_loop_alive(unix_millis()),
                None,
                "torn text {torn:?} is None whole, never an age with no bound"
            );
        }
        write_private(&path, b"300\n");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).expect("public marker");
        assert_eq!(state.owner_loop_alive(unix_millis()), None, "public");
        write_private(&path, b"300\n");
        fs::hard_link(&path, root.join("owner-hard-link")).expect("hard-linked marker");
        assert_eq!(state.owner_loop_alive(unix_millis()), None, "hard-linked");
        clear(&path);
        fs::create_dir(&path).expect("directory marker");
        assert_eq!(state.owner_loop_alive(unix_millis()), None, "a directory");
        let target = root.join("owner-target");
        write_private(&target, b"300\n");
        clear(&path);
        std::os::unix::fs::symlink(&target, &path).expect("linked marker");
        assert_eq!(state.owner_loop_alive(unix_millis()), None, "a link");
        // The best-effort write replaces a link without touching its target, and a pipe without
        // hanging, where the truncated-in-place write followed one and blocked on the other.
        state.note_owner_loop_alive(Some(Duration::from_secs(61)));
        assert_eq!(fs::read(&target).expect("target bytes"), b"300\n");
        assert_eq!(
            state
                .owner_loop_alive(unix_millis())
                .expect("replaced link")
                .1,
            Some(Duration::from_secs(61))
        );
        fifo(&path);
        let worker = state.clone();
        assert_eq!(
            promptly("a pipe owner marker", move || {
                let read = worker.owner_loop_alive(unix_millis());
                worker.note_owner_loop_alive(Some(Duration::from_secs(300)));
                (
                    read,
                    worker
                        .owner_loop_alive(unix_millis())
                        .map(|(_, bound)| bound),
                )
            }),
            (None, Some(Some(Duration::from_secs(300))))
        );
        assert!(fs::metadata(&path).expect("replaced pipe").is_file());
        fs::remove_dir_all(&root).expect("cleanup");
    }

    #[test]
    fn small_documents_never_hang_truncate_or_share_a_predictable_temporary() {
        // #3030: a plain open and a capped `take` hung the owner loop on a pipe alarm silence
        // and truncated a present file into a different document, one predictable
        // create-and-truncate temporary per file hung on a pipe and truncated a link's target,
        // and the small-document writer wrote past the cap its reader takes.
        let (state, root) = bare("observe-small-documents");
        let alarm = root.join("owner-alarm.json");
        let source = root.join(REPLY_SOURCE_FILE);
        assert_eq!(state.small_document("owner-alarm.json"), None);
        assert_eq!(state.reply_source_record(), None);
        state
            .write_small_document("owner-alarm.json", &json!({"silence": 1}))
            .expect("alarm document");
        assert_eq!(fs::read(&alarm).expect("alarm bytes"), b"{\"silence\":1}\n");
        assert_eq!(mode(&alarm), 0o600);
        assert_eq!(
            state.small_document("owner-alarm.json"),
            Some(json!({"silence": 1}))
        );
        state.note_reply_source(&json!({"source": "transcript"}));
        assert_eq!(
            fs::read(&source).expect("source bytes"),
            b"{\"source\":\"transcript\"}\n",
            "the compact bytes the writer always wrote"
        );
        assert_eq!(
            state.reply_source_record(),
            Some(json!({"source": "transcript"}))
        );

        for (label, bytes) in [
            ("corrupt", &b"{truncated"[..]),
            ("a duplicate key", b"{\"a\":1,\"a\":2}\n"),
            ("trailing data", b"{\"a\":1} {\"b\":2}\n"),
        ] {
            write_private(&alarm, bytes);
            assert_eq!(state.small_document("owner-alarm.json"), None, "{label}");
            write_private(&source, bytes);
            assert_eq!(state.reply_source_record(), None, "{label}");
        }
        write_private(&alarm, b"{\"silence\":1}\n");
        fs::set_permissions(&alarm, fs::Permissions::from_mode(0o644)).expect("public alarm");
        assert_eq!(state.small_document("owner-alarm.json"), None, "public");
        let target = root.join("document-target.json");
        write_private(&target, b"{\"silence\":1}\n");
        clear(&alarm);
        std::os::unix::fs::symlink(&target, &alarm).expect("linked alarm");
        assert_eq!(state.small_document("owner-alarm.json"), None, "a link");
        clear(&source);
        std::os::unix::fs::symlink(&target, &source).expect("linked source");
        assert_eq!(state.reply_source_record(), None, "a link");
        fifo(&alarm);
        fifo(&source);
        let worker = state.clone();
        assert_eq!(
            promptly("pipe documents", move || {
                (
                    worker.small_document("owner-alarm.json"),
                    worker.reply_source_record(),
                )
            }),
            (None, None)
        );

        // Exactly the cap, newline included, writes and reads; one byte over is refused by the
        // writer with the file byte-identical, and read as none however it got there.
        let sized = |bytes: usize| {
            let empty = format!("{}\n", json!({"x": ""})).len();
            json!({"x": "a".repeat(bytes - empty)})
        };
        state
            .write_small_document("owner-alarm.json", &sized(MAX_SMALL_DOCUMENT_BYTES))
            .expect("exactly the cap");
        assert_eq!(
            fs::metadata(&alarm).expect("alarm").len(),
            u64::try_from(MAX_SMALL_DOCUMENT_BYTES).expect("cap")
        );
        assert_eq!(
            state
                .small_document("owner-alarm.json")
                .expect("at the cap")["x"]
                .as_str()
                .expect("padding")
                .len(),
            sized(MAX_SMALL_DOCUMENT_BYTES)["x"]
                .as_str()
                .expect("padding")
                .len()
        );
        let before = fs::read(&alarm).expect("alarm bytes");
        let error = state
            .write_small_document("owner-alarm.json", &sized(MAX_SMALL_DOCUMENT_BYTES + 1))
            .expect_err("one byte over")
            .to_string();
        assert!(
            error.contains(&(MAX_SMALL_DOCUMENT_BYTES + 1).to_string())
                && error.contains(&MAX_SMALL_DOCUMENT_BYTES.to_string()),
            "the size and the cap: {error}"
        );
        assert_eq!(
            fs::read(&alarm).expect("alarm bytes"),
            before,
            "byte-identical"
        );
        write_private(
            &alarm,
            format!("{}\n", sized(MAX_SMALL_DOCUMENT_BYTES + 1)).as_bytes(),
        );
        assert_eq!(
            state.small_document("owner-alarm.json"),
            None,
            "one byte over"
        );
        // Reply source keeps no invented retention decision: past the cap it still reads as none.
        state.note_reply_source(&sized(MAX_SMALL_DOCUMENT_BYTES + 1));
        assert_eq!(
            state.reply_source_record(),
            None,
            "reply source over the cap"
        );

        // A pipe or a link at either old predictable temporary name changes nothing, and a pipe
        // or link at the destination is replaced without hanging or touching a target.
        fifo(&root.join(".owner-alarm.json.tmp"));
        let kept = root.join("temporary-target");
        write_private(&kept, b"keep");
        std::os::unix::fs::symlink(&kept, root.join(".reply-source.json.tmp"))
            .expect("linked temporary");
        fifo(&alarm);
        clear(&source);
        std::os::unix::fs::symlink(&kept, &source).expect("linked source");
        let worker = state.clone();
        promptly("documents past pipes and links", move || {
            worker
                .write_small_document("owner-alarm.json", &json!({"silence": 2}))
                .expect("alarm past a pipe temporary");
            worker.note_reply_source(&json!({"source": "screen"}));
        });
        assert_eq!(
            state.small_document("owner-alarm.json"),
            Some(json!({"silence": 2}))
        );
        assert_eq!(
            state.reply_source_record(),
            Some(json!({"source": "screen"}))
        );
        assert_eq!(fs::read(&kept).expect("target bytes"), b"keep");
        assert!(!fs::symlink_metadata(root.join(".owner-alarm.json.tmp"))
            .expect("the pipe temporary is left")
            .file_type()
            .is_file());
        fs::remove_dir_all(&root).expect("cleanup");
    }

    #[test]
    fn rfc3339_times_parse_with_fractions_and_offsets() {
        assert_eq!(parse_rfc3339_millis("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(
            parse_rfc3339_millis("2026-10-22T13:57:48.649079Z"),
            Some(1_792_677_468_649)
        );
        assert_eq!(
            parse_rfc3339_millis("2026-10-22T09:57:48.6-04:00"),
            Some(1_792_677_468_600)
        );
        assert_eq!(
            parse_rfc3339_millis("2024-02-29T12:00:00+00:00"),
            Some(1_709_208_000_000)
        );
        // #3030: one RFC 3339 judgment. A leap second is the last millisecond before the minute,
        // an offset goes to 23:59, and no time before the epoch is one.
        assert_eq!(
            parse_rfc3339_millis("2016-12-31T23:59:60Z"),
            Some(1_483_228_799_999)
        );
        assert_eq!(
            parse_rfc3339_millis("2026-01-02T23:59:00+23:59"),
            Some(1_767_312_000_000)
        );
        assert_eq!(parse_rfc3339_millis("1969-12-31T23:59:59.999Z"), None);
        for bad in [
            "",
            "2026-10-22",
            "2026-13-01T00:00:00Z",
            "2026-10-22T13:57:48",
            "x",
            "2026-02-31T00:00:00Z",
            "2026-02-29T00:00:00Z",
            "2026-04-31T00:00:00Z",
            "2026-10-22T13:57:48+24:00",
            "2026-10-22T13:57:48+99:99",
            "2026-10-22T13:57:48++1:00",
            "2026-10-22T13:57:48+01:+5",
            "2026-10-22T13:57:48+23:60",
        ] {
            assert_eq!(parse_rfc3339_millis(bad), None, "{bad}");
        }
    }
}
