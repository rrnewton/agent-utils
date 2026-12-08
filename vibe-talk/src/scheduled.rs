//! Scheduled sends (`#2884 vibe-talk-scheduled-send-and-drafts-list`).
//!
//! The owner, 2026-12-07: "Give me a scheduled send button in vibe-talk itself too ... that
//! scheduled draft message should immediately sync to the server ... The scheduled event is
//! happening inside the server even if my client is fully offline." So the SERVER holds every
//! scheduled send: the page hands it over at once, and this module posts it at its time through
//! the page's own send pipeline ([`ops::reply_scoped`]), with no page open, on Slack and Discord.
//! Until it goes, the owner can change it, send it now or cancel it, from any device.
//!
//! It posts as the owner later with no owner present, so its rules are a security boundary:
//!
//! - **Exactly once.** Every change is one compare-and-set on the row's `version`
//!   ([`crate::store::StateStore::swap_scheduled_send`]). The worker CLAIMS a due send (pending to
//!   sending) durably BEFORE any provider call, so an edit, a cancel, a send-now and the worker race
//!   on one version and exactly one wins; nothing changes a send that is being posted.
//! - **Never a double send, never a lost one.** A send found `sending` at startup (the server
//!   stopped while posting it) is never posted again blind: the post-key record answers whether it
//!   went ([`ops::post_outcome`]); where it does not know, a provider that turns a repeat of the
//!   key into the first post ([`crate::chat::OpKeyDedupe`]) lets it go again under the same key;
//!   otherwise it is `uncertain`, shown to the owner, and posted again only on their tap.
//! - **Never surprise-late.** A send whose time passed while the server could not post it, by
//!   more than [`LATE_GRACE_MS`], is `missed` and waits for the owner, never posted hours late in
//!   their name; nothing is dropped.
//! - **The owner's identity, and theirs alone.** It posts with the provider's configured token, the
//!   same identity as the page's Send; the row keeps no credential. Each row records a one-way
//!   fingerprint of the write token that scheduled it; if that token has been replaced by its time
//!   (rotated after a leak), the send is `held` for the owner's confirmation.
//!
//! Every state change is published as the live side-channel event `scheduled`, so every open page
//! keeps its rows and its Drafts list current; a page refetches the list when it reconnects.

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::Notify;

use crate::chat::OpKeyDedupe;
use crate::contract::{ScheduleSendRequest, ScheduledOutcome, ScheduledSend, ScheduledSendEdit, ScheduledState};
use crate::ops::{self, OpError, PostOutcome};
use crate::state::AppState;
use crate::store::{CreateScheduled, StoreError, StoredScheduledSend};

/// How late past its time a send still posts on its own: 15 minutes. Later than that (the server
/// was down or the host asleep) it is `missed` and waits for the owner. An open call for the owner
/// (`#2884` Notes): the alternative is always posting late.
pub const LATE_GRACE_MS: i64 = 15 * 60 * 1000;
/// How far ahead a send may be scheduled: 30 days (an open call for the owner, `#2884` Notes).
pub const HORIZON_MS: i64 = 30 * 24 * 60 * 60 * 1000;
/// How soon a send may be scheduled: at least 30 seconds ahead, so "later" is never "now".
pub const MIN_LEAD_MS: i64 = 30 * 1000;
/// The most open scheduled sends held at once (an open call for the owner, `#2884` Notes).
pub const MAX_OPEN: usize = 500;
/// The largest scheduled words accepted, in bytes: the same bound as a synced composer draft's.
pub const MAX_TEXT_BYTES: usize = 32 * 1024;
/// How long a settled send (sent or cancelled) is kept so the page can say "Sent at 9:00": 7 days.
pub const SETTLED_KEEP_MS: i64 = 7 * 24 * 60 * 60 * 1000;
/// The longest the worker sleeps between looks, so a clock jump or a host suspend is caught.
pub const RECHECK: Duration = Duration::from_secs(60);

/// What the page says about a send the server stopped while posting.
const UNCERTAIN_RESTART: &str =
    "The server stopped while posting this, and the chat service cannot show whether it went. Check the thread, then Send now or Dismiss.";
/// What the page says about a send whose time passed while the server could not post it.
const MISSED_DETAIL: &str = "Its time passed while the server could not post it, so it was not sent late. Send now, edit or cancel.";
/// What the page says about a send held because the write token changed.
const HELD_DETAIL: &str =
    "The server's write token changed after this was scheduled, so it waits for you. Send now to post it, or cancel.";

/// The scheduler's shared part (`#2884`): how a route wakes the worker, the fingerprint of the
/// write token in force, and the clock (the store's, honouring the screenshots' fake-now anchor).
pub struct Scheduled {
    wake: Notify,
    write_fingerprint: String,
    clock: Box<dyn Fn() -> i64 + Send + Sync>,
}

impl Scheduled {
    /// The scheduler for a server whose write token is `write_token`, on the store's clock.
    #[must_use]
    pub fn new(write_token: &str) -> Self {
        Self::with_clock(write_token, Box::new(crate::store::now_ms))
    }

    /// The scheduler on `clock` (milliseconds since the epoch): for tests, which move it by hand.
    #[must_use]
    pub fn with_clock(write_token: &str, clock: Box<dyn Fn() -> i64 + Send + Sync>) -> Self {
        Self {
            wake: Notify::new(),
            write_fingerprint: token_fingerprint(write_token),
            clock,
        }
    }

    /// Wake the worker: a send changed, so its next time may have too.
    pub fn wake(&self) {
        self.wake.notify_one();
    }

    /// The fingerprint of the write token in force.
    #[must_use]
    pub fn fingerprint(&self) -> &str {
        &self.write_fingerprint
    }

    /// The time now, by this scheduler's clock.
    #[must_use]
    pub fn now_ms(&self) -> i64 {
        (self.clock)()
    }
}

/// A one-way fingerprint of a write token (`#2884`): enough to tell whether the token that
/// scheduled a send is still the one in force, and nothing that could stand in for it.
#[must_use]
pub fn token_fingerprint(token: &str) -> String {
    let mut input = b"vibe-talk scheduled send v1\0".to_vec();
    input.extend_from_slice(token.as_bytes());
    let digest = ring::digest::digest(&ring::digest::SHA256, &input);
    digest.as_ref()[..16].iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Why a scheduled-send request was refused (`#2884`); the routes turn each into its status.
#[derive(Debug)]
pub enum ScheduleError {
    /// The request itself is wrong: a bad id, empty or too many words, a time outside the window.
    Invalid(String),
    /// The id already names another scheduled send.
    KeyReused,
    /// Too many open scheduled sends are held already.
    Full,
    /// No scheduled send has that id.
    NotFound,
    /// It changed since the version the request was made against; this is how it stands.
    Changed(Box<ScheduledSend>),
    /// It is past the point where this act is allowed (posting, posted, cancelled); this is how it stands.
    Settled(Box<ScheduledSend>),
    /// The destination refused: unknown channel, not writable, and the like.
    Op(OpError),
    /// The store failed, or there is none.
    Store(StoreError),
}

impl From<StoreError> for ScheduleError {
    fn from(error: StoreError) -> Self {
        Self::Store(error)
    }
}

/// Every scheduled send held, soonest first, with the server's clock (`GET /api/v1/scheduled`).
///
/// # Errors
///
/// [`ScheduleError::Store`] when the store fails or there is none.
pub async fn list(state: &AppState) -> Result<(Vec<ScheduledSend>, i64), ScheduleError> {
    let rows = state.store.scheduled_sends().await?;
    Ok((rows.into_iter().map(|row| row.send).collect(), state.scheduled.now_ms()))
}

/// Check a page's id for a send: the idempotency key rule (1–64 of `[A-Za-z0-9_-]`).
fn valid_id(id: &str) -> bool {
    (1..=64).contains(&id.len()) && id.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

/// Check the words: present, and within [`MAX_TEXT_BYTES`].
fn check_text(text: &str) -> Result<(), ScheduleError> {
    if text.trim().is_empty() {
        return Err(ScheduleError::Invalid("a scheduled send needs words".to_owned()));
    }
    if text.len() > MAX_TEXT_BYTES {
        return Err(ScheduleError::Invalid(format!("a scheduled send holds at most {MAX_TEXT_BYTES} bytes")));
    }
    Ok(())
}

/// Check the time: at least [`MIN_LEAD_MS`] ahead and at most [`HORIZON_MS`].
fn check_time(send_at_ms: i64, now_ms: i64) -> Result<(), ScheduleError> {
    if send_at_ms < now_ms + MIN_LEAD_MS {
        return Err(ScheduleError::Invalid("choose a time at least a minute ahead".to_owned()));
    }
    if send_at_ms > now_ms + HORIZON_MS {
        return Err(ScheduleError::Invalid("choose a time within 30 days".to_owned()));
    }
    Ok(())
}

/// Tell every open page, and wake the worker.
fn changed(state: &AppState, send: &ScheduledSend) {
    state.live.publish_scheduled(crate::contract::LiveScheduledEvent { send: send.clone() });
    state.scheduled.wake();
}

/// Schedule a send (`POST /api/v1/scheduled`). The destination is checked now (allowed, writable)
/// and again when it goes. The same id with the same words, destination and time answers the send
/// as held: a retry after a lost answer schedules nothing twice. `authorized_by` is the fingerprint
/// of the write token the request came with.
///
/// # Errors
///
/// A [`ScheduleError`] naming why nothing was scheduled.
pub async fn schedule(state: &AppState, request: ScheduleSendRequest) -> Result<(ScheduledSend, bool), ScheduleError> {
    let now = state.scheduled.now_ms();
    if !valid_id(&request.id) {
        return Err(ScheduleError::Invalid("a scheduled send's id is 1-64 of A-Z, a-z, 0-9, - and _".to_owned()));
    }
    check_text(&request.text)?;
    if request.post_to_main && request.thread_id.is_some() {
        return Err(ScheduleError::Invalid("post_to_main cannot name a thread".to_owned()));
    }
    let info = ops::allowed_channel(state, &request.channel_id).await.map_err(ScheduleError::Op)?;
    if !info.writable {
        return Err(ScheduleError::Op(OpError::ChannelNotWritable));
    }
    let send = ScheduledSend {
        id: request.id.clone(),
        channel_id: request.channel_id.clone(),
        thread_id: request.thread_id.clone(),
        reply_to: request.reply_to.clone(),
        post_to_main: request.post_to_main,
        raw: request.raw,
        text: request.text.clone(),
        send_at_ms: request.send_at_ms,
        created_ms: now,
        updated_ms: now,
        version: 1,
        state: ScheduledState::Pending,
        attempt_ms: None,
        outcome: None,
        device_label: request.device_label.chars().take(80).collect(),
    };
    let row = StoredScheduledSend { send, authorized_by: state.scheduled.fingerprint().to_owned(), attempt_key: None };
    // A retry is checked against what is held before the time window: a retry that arrives after
    // its first answer was lost must not be refused for a time that has since come closer.
    if let Some(held) = state.store.scheduled_send(&request.id).await? {
        return same_request(held.send, &request).map(|send| (send, false));
    }
    check_time(request.send_at_ms, now)?;
    match state.store.create_scheduled_send(&row, MAX_OPEN).await? {
        CreateScheduled::Created(stored) => {
            changed(state, &stored.send);
            Ok((stored.send, true))
        }
        CreateScheduled::Exists(held) => same_request(held.send, &request).map(|send| (send, false)),
        CreateScheduled::Full => Err(ScheduleError::Full),
    }
}

/// The held send, when `request` asks for exactly it again; else the id is reused.
fn same_request(held: ScheduledSend, request: &ScheduleSendRequest) -> Result<ScheduledSend, ScheduleError> {
    let same = held.channel_id == request.channel_id
        && held.thread_id == request.thread_id
        && held.reply_to == request.reply_to
        && held.post_to_main == request.post_to_main
        && held.raw == request.raw
        && held.text == request.text
        && held.send_at_ms == request.send_at_ms;
    if same { Ok(held) } else { Err(ScheduleError::KeyReused) }
}

/// The held row for `id` at `version`, refusing a missing one and one that changed since.
async fn at_version(state: &AppState, id: &str, version: i64) -> Result<StoredScheduledSend, ScheduleError> {
    let row = state.store.scheduled_send(id).await?.ok_or(ScheduleError::NotFound)?;
    if row.send.version != version {
        return Err(ScheduleError::Changed(Box::new(row.send)));
    }
    Ok(row)
}

/// Write `next` over `row` (one compare-and-set on `row`'s version), publish it and answer it; a
/// lost race answers how the send stands now.
async fn swap(state: &AppState, row: &StoredScheduledSend, next: StoredScheduledSend) -> Result<ScheduledSend, ScheduleError> {
    if state.store.swap_scheduled_send(row.send.version, &next).await? {
        changed(state, &next.send);
        return Ok(next.send);
    }
    match state.store.scheduled_send(&row.send.id).await? {
        Some(now) => Err(ScheduleError::Changed(Box::new(now.send))),
        None => Err(ScheduleError::NotFound),
    }
}

/// `row` moved on one version to `state` at `now`.
fn advanced(row: &StoredScheduledSend, to: ScheduledState, now: i64) -> StoredScheduledSend {
    let mut next = row.clone();
    next.send.version += 1;
    next.send.updated_ms = now;
    next.send.state = to;
    next
}

/// Change a waiting send's words or time (`PATCH /api/v1/scheduled/{id}`). A send that missed its
/// time, was held, or failed is put back to waiting by the edit, at a time ahead. The edit is the
/// owner's own act, so it takes the write token now in force.
///
/// # Errors
///
/// A [`ScheduleError`]: refused, changed since, or past changing.
pub async fn edit(state: &AppState, id: &str, edit: ScheduledSendEdit) -> Result<ScheduledSend, ScheduleError> {
    let now = state.scheduled.now_ms();
    let row = at_version(state, id, edit.version).await?;
    if !matches!(row.send.state, ScheduledState::Pending | ScheduledState::Missed | ScheduledState::Held | ScheduledState::Failed) {
        return Err(ScheduleError::Settled(Box::new(row.send)));
    }
    let mut next = advanced(&row, ScheduledState::Pending, now);
    if let Some(text) = edit.text {
        check_text(&text)?;
        next.send.text = text;
    }
    let send_at = edit.send_at_ms.unwrap_or(row.send.send_at_ms);
    check_time(send_at, now)?;
    next.send.send_at_ms = send_at;
    next.send.outcome = None;
    next.authorized_by = state.scheduled.fingerprint().to_owned();
    swap(state, &row, next).await
}

/// Post a send now (`POST /api/v1/scheduled/{id}/send-now`): it is made due at once and the worker
/// claims it as it claims any. A send that may have gone (`uncertain`) or went in part goes again
/// only by this, the owner's own tap, and under a key of its own, so the provider never takes it
/// for the first attempt.
///
/// # Errors
///
/// A [`ScheduleError`]: changed since, or past sending.
pub async fn send_now(state: &AppState, id: &str, version: i64) -> Result<ScheduledSend, ScheduleError> {
    let now = state.scheduled.now_ms();
    let row = at_version(state, id, version).await?;
    let mut next = advanced(&row, ScheduledState::Pending, now);
    match row.send.state {
        ScheduledState::Pending | ScheduledState::Missed | ScheduledState::Held | ScheduledState::Failed => {}
        ScheduledState::Uncertain => {
            next.attempt_key = Some(retry_key(&row));
        }
        ScheduledState::Partial => {
            // The rest only: what went stays posted.
            let unsent = row.send.outcome.as_ref().and_then(|outcome| outcome.unsent.clone()).unwrap_or_default();
            if unsent.trim().is_empty() {
                return Err(ScheduleError::Settled(Box::new(row.send)));
            }
            next.send.text = unsent;
            next.attempt_key = Some(retry_key(&row));
        }
        ScheduledState::Sending | ScheduledState::Sent | ScheduledState::Cancelled => {
            return Err(ScheduleError::Settled(Box::new(row.send)));
        }
    }
    next.send.send_at_ms = now;
    next.send.outcome = None;
    next.authorized_by = state.scheduled.fingerprint().to_owned();
    swap(state, &row, next).await
}

/// A fresh key for an owner's repeat of a send: the id and the version it is asked at.
fn retry_key(row: &StoredScheduledSend) -> String {
    let base: String = row.send.id.chars().take(52).collect();
    format!("{base}-r{}", row.send.version)
}

/// Cancel a send before it goes (`POST /api/v1/scheduled/{id}/cancel`); the page puts its words
/// back in its box as a draft.
///
/// # Errors
///
/// A [`ScheduleError`]: changed since, or past cancelling.
pub async fn cancel(state: &AppState, id: &str, version: i64) -> Result<ScheduledSend, ScheduleError> {
    let now = state.scheduled.now_ms();
    let row = at_version(state, id, version).await?;
    if !matches!(row.send.state, ScheduledState::Pending | ScheduledState::Missed | ScheduledState::Held | ScheduledState::Failed) {
        return Err(ScheduleError::Settled(Box::new(row.send)));
    }
    swap(state, &row, advanced(&row, ScheduledState::Cancelled, now)).await
}

/// Let go of a send the owner has seen settle badly (`POST /api/v1/scheduled/{id}/dismiss`): one
/// that failed, may have gone, went in part, missed its time or was held. It is kept as cancelled
/// for [`SETTLED_KEEP_MS`], its outcome still readable.
///
/// # Errors
///
/// A [`ScheduleError`]: changed since, or nothing to dismiss.
pub async fn dismiss(state: &AppState, id: &str, version: i64) -> Result<ScheduledSend, ScheduleError> {
    let now = state.scheduled.now_ms();
    let row = at_version(state, id, version).await?;
    if !matches!(
        row.send.state,
        ScheduledState::Failed | ScheduledState::Uncertain | ScheduledState::Partial | ScheduledState::Missed | ScheduledState::Held
    ) {
        return Err(ScheduleError::Settled(Box::new(row.send)));
    }
    swap(state, &row, advanced(&row, ScheduledState::Cancelled, now)).await
}

/// The key a row's next post goes under: its own id, or the key an owner's repeat gave it.
fn key_of(row: &StoredScheduledSend) -> String {
    row.attempt_key.clone().unwrap_or_else(|| row.send.id.clone())
}

/// One pass of the worker (`#2884`): every due waiting send is claimed and posted, or held for the
/// owner (missed its time, or the write token changed); settled sends past keeping are forgotten.
/// Answers how many it acted on.
///
/// # Errors
///
/// [`StoreError`] when the store fails; a failure posting one send settles that send, never the pass.
pub async fn run_due(state: &AppState) -> Result<usize, StoreError> {
    let now = state.scheduled.now_ms();
    let mut acted = 0;
    for row in state.store.scheduled_sends().await? {
        if row.send.state != ScheduledState::Pending || row.send.send_at_ms > now {
            continue;
        }
        acted += 1;
        if now - row.send.send_at_ms > LATE_GRACE_MS {
            hold(state, &row, ScheduledState::Missed, MISSED_DETAIL, now).await?;
        } else if row.authorized_by != state.scheduled.fingerprint() {
            hold(state, &row, ScheduledState::Held, HELD_DETAIL, now).await?;
        } else {
            fire(state, row).await?;
        }
    }
    state.store.prune_scheduled_sends(now - SETTLED_KEEP_MS).await?;
    Ok(acted)
}

/// Put a due send aside for the owner as `to`, saying `detail`. A lost race leaves it to the winner.
async fn hold(state: &AppState, row: &StoredScheduledSend, to: ScheduledState, detail: &str, now: i64) -> Result<(), StoreError> {
    let mut next = advanced(row, to, now);
    next.send.outcome = Some(ScheduledOutcome { detail: Some(detail.to_owned()), ..ScheduledOutcome::default() });
    if state.store.swap_scheduled_send(row.send.version, &next).await? {
        changed(state, &next.send);
    }
    Ok(())
}

/// Claim one due send and post it. The claim (pending to sending) is committed before any provider
/// call; a send another writer changed first is left to them.
async fn fire(state: &AppState, row: StoredScheduledSend) -> Result<(), StoreError> {
    let now = state.scheduled.now_ms();
    let mut claimed = advanced(&row, ScheduledState::Sending, now);
    claimed.send.attempt_ms = Some(now);
    if !state.store.swap_scheduled_send(row.send.version, &claimed).await? {
        return Ok(());
    }
    changed(state, &claimed.send);
    let send = &claimed.send;
    let key = key_of(&claimed);
    let result = ops::reply_scoped(
        state,
        &send.channel_id,
        &send.text,
        send.reply_to.as_deref(),
        send.thread_id.as_deref(),
        send.post_to_main,
        send.raw,
        Some(&key),
    )
    .await;
    let (to, outcome) = settled_from(result);
    settle(state, &claimed, to, outcome).await
}

/// Write a claimed send's outcome. Nothing else may change a send that is being posted, so this
/// compare-and-set holds; if it ever did not, the send stays `sending` and the next start reconciles it.
async fn settle(state: &AppState, claimed: &StoredScheduledSend, to: ScheduledState, outcome: ScheduledOutcome) -> Result<(), StoreError> {
    let mut done = advanced(claimed, to, state.scheduled.now_ms());
    done.send.outcome = Some(outcome);
    if state.store.swap_scheduled_send(claimed.send.version, &done).await? {
        changed(state, &done.send);
    } else {
        tracing::error!(id = %claimed.send.id, "a scheduled send changed while it was being posted; left for the next start to reconcile");
    }
    Ok(())
}

/// What a post's answer makes of a scheduled send.
fn settled_from(result: ops::PostResult) -> (ScheduledState, ScheduledOutcome) {
    match result {
        Ok((_info, _first, parts)) => (
            ScheduledState::Sent,
            ScheduledOutcome { posted: parts.iter().map(|part| part.id.0.clone()).collect(), ..ScheduledOutcome::default() },
        ),
        Err(OpError::PartiallyPosted { posted, unsent, cause, uncertain, refusal, first, .. }) => {
            let detail = refusal.map(|refusal| refusal.explanation.clone()).unwrap_or(cause);
            let posted_ids: Vec<String> = first.map(|message| vec![message.id.0.clone()]).unwrap_or_default();
            if uncertain {
                (ScheduledState::Uncertain, ScheduledOutcome { posted: posted_ids, unsent: Some(unsent), detail: Some(detail) })
            } else if posted == 0 {
                (ScheduledState::Failed, ScheduledOutcome { posted: Vec::new(), unsent: None, detail: Some(detail) })
            } else {
                (ScheduledState::Partial, ScheduledOutcome { posted: posted_ids, unsent: Some(unsent), detail: Some(detail) })
            }
        }
        Err(OpError::Chat(error)) if error.may_have_delivered() => {
            (ScheduledState::Uncertain, ScheduledOutcome { detail: Some(error.to_string()), ..ScheduledOutcome::default() })
        }
        Err(error) => (ScheduledState::Failed, ScheduledOutcome { detail: Some(error.to_string()), ..ScheduledOutcome::default() }),
    }
}

/// At startup (`#2884`), settle every send the server stopped while posting. Never a blind repost:
/// the post-key record answers where it knows; a provider that dedupes the key lets it go again
/// under the same key; otherwise it is `uncertain` for the owner. Answers how many it settled.
///
/// # Errors
///
/// [`StoreError`] when the store fails.
pub async fn reconcile(state: &AppState) -> Result<usize, StoreError> {
    let now = state.scheduled.now_ms();
    let mut settled = 0;
    for row in state.store.scheduled_sends().await? {
        if row.send.state != ScheduledState::Sending {
            continue;
        }
        settled += 1;
        let send = &row.send;
        let key = key_of(&row);
        let known = ops::post_outcome(
            state,
            &send.channel_id,
            &send.text,
            send.reply_to.as_deref(),
            send.thread_id.as_deref(),
            send.post_to_main,
            send.raw,
            &key,
            Duration::ZERO,
        )
        .await;
        match known {
            Ok(PostOutcome::Settled(result)) => {
                let (to, outcome) = settled_from(*result);
                settle(state, &row, to, outcome).await?;
            }
            Ok(PostOutcome::Failed(why)) => {
                settle(state, &row, ScheduledState::Failed, ScheduledOutcome { detail: Some(why), ..ScheduledOutcome::default() }).await?;
            }
            _ if repeat_is_safe(state, &row, now) => {
                // The provider turns a repeat of this key into the first post: going again cannot
                // post twice. Put back to waiting, due now, under the same key.
                let mut next = advanced(&row, ScheduledState::Pending, now);
                next.send.attempt_ms = None;
                if state.store.swap_scheduled_send(row.send.version, &next).await? {
                    changed(state, &next.send);
                }
            }
            _ => {
                settle(
                    state,
                    &row,
                    ScheduledState::Uncertain,
                    ScheduledOutcome { detail: Some(UNCERTAIN_RESTART.to_owned()), ..ScheduledOutcome::default() },
                )
                .await?;
            }
        }
    }
    Ok(settled)
}

/// Whether posting `row` again under its key can never post it twice: the provider turns a repeat
/// of the key into the first post, always, or within a window its claim is still inside.
fn repeat_is_safe(state: &AppState, row: &StoredScheduledSend, now: i64) -> bool {
    let carrier = state.chat.op_key_carrier(&crate::model::ChannelId(row.send.channel_id.clone()));
    if !carrier.carried {
        return false;
    }
    match carrier.dedupes {
        OpKeyDedupe::Always => true,
        OpKeyDedupe::Within { seconds } => {
            let since = now - row.send.attempt_ms.unwrap_or(i64::MIN / 2);
            // Read conservatively: half the provider's window.
            since >= 0 && since < i64::try_from(seconds).unwrap_or(0) * 500
        }
        OpKeyDedupe::Never => false,
    }
}

/// The worker (`#2884`): once the startup probe is ready, reconcile, then loop: post what is due,
/// sleep until the next send's time (at most [`RECHECK`]) or until a route wakes it.
pub fn spawn(state: AppState) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        if !state.startup_probe.ready().await {
            return;
        }
        if let Err(error) = reconcile(&state).await {
            tracing::warn!(%error, "scheduled sends: the startup reconcile could not read the store");
        }
        loop {
            if let Err(error) = run_due(&state).await {
                tracing::warn!(%error, "scheduled sends: a pass could not read the store");
            }
            let wait = next_wait(&state).await;
            tokio::select! {
                () = tokio::time::sleep(wait) => {}
                () = state.scheduled.wake.notified() => {}
            }
        }
    })
}

/// How long the worker sleeps: until the soonest waiting send's time, at most [`RECHECK`].
async fn next_wait(state: &AppState) -> Duration {
    let now = state.scheduled.now_ms();
    let soonest = match state.store.scheduled_sends().await {
        Ok(rows) => rows.iter().filter(|row| row.send.state == ScheduledState::Pending).map(|row| row.send.send_at_ms).min(),
        Err(_) => None,
    };
    match soonest {
        Some(at) if at > now => Duration::from_millis(u64::try_from(at - now).unwrap_or(0)).min(RECHECK),
        Some(_) => Duration::ZERO,
        None => RECHECK,
    }
}

/// The scheduler, shared (`AppState::scheduled`).
pub type SharedScheduled = Arc<Scheduled>;
