//! Request handlers.
//!
//! Every handler that touches a channel goes through the same three steps, in this order:
//! authorize the caller, resolve the channel against the configured allowlist, then act. Doing
//! them in that order means an unauthenticated caller cannot use error messages to discover which
//! channel snowflakes are configured.

use axum::extract::{Path, Query, Request, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use futures_util::StreamExt as _;
use serde::{Deserialize, Serialize};

use crate::auth::{self, AuthError, Scope};
use crate::chat::{ChatError, SourceClaim};
use crate::conversation::{VoiceSession, VoiceSessionError};
use crate::elevenlabs::{SignedUrl, SignedUrlError};
use crate::model::{ChannelId, ChannelInfo, Message, MessageId, UserId};
use crate::ops::{self, OpError};
use crate::retrieval::Resolution;
use crate::speech::SpeechError;
use crate::state::AppState;
use crate::store::{ConversationId, ConversationSummary, ReadMark, Speaker, StoreError, Turn};
use crate::summary::DigestEntry;
use crate::untrusted;

use crate::contract::LiveDelivery;
pub use crate::contract::{ApiErrorBody, ClientConfigResponse, MessagesResponse, TimelineResponse};

/// An error that can be returned to a caller.
#[derive(Debug)]
pub struct ApiError {
    status: StatusCode,
    code: &'static str,
    detail: String,
    /// How long the caller is asked to wait before trying again, sent as `Retry-After`.
    retry_after: Option<std::time::Duration>,
    /// The answering process's boot identity, on a `post_unknown` answer (`#2869` leg A).
    boot_id: Option<String>,
    /// On a `post_unknown` answer: this process never received the post.
    never_received: bool,
}

impl ApiError {
    pub(crate) fn new(status: StatusCode, code: &'static str, detail: impl Into<String>) -> Self {
        Self {
            status,
            code,
            detail: detail.into(),
            retry_after: None,
            boot_id: None,
            never_received: false,
        }
    }

    /// The same error, naming the answering boot and whether it never
    /// received the post: the `post_unknown` answer's proof fields
    /// (`#2869` leg A).
    pub(crate) fn with_boot_proof(mut self, boot_id: String, never_received: bool) -> Self {
        self.boot_id = Some(boot_id);
        self.never_received = never_received;
        self
    }

    /// The same error, asking the caller to wait `wait` before trying again: a `Retry-After`
    /// header in whole seconds, rounded up, and never zero.
    pub(crate) fn with_retry_after(mut self, wait: std::time::Duration) -> Self {
        self.retry_after = Some(wait);
        self
    }

    /// A request this server understood and will not carry out as written.
    ///
    /// One code, `bad_request`, because a client branches on the code and there is nothing useful
    /// to branch on here: the detail says what to send instead, and every use of this is a shape
    /// the caller can fix by reading it.
    fn bad_request(detail: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, "bad_request", detail)
    }

    /// The code and detail together, for a background job's visible failure record.
    pub(super) fn summary(&self) -> String {
        format!("{}: {}", self.code, self.detail)
    }
}

/// Why a request answered a 5xx, carried on the response for the access middleware's one
/// server-error line (`crate::http::access_layer`). `#611 timeline-read-failures`: the status
/// alone said nothing of which failure it was.
#[derive(Clone, Debug)]
pub struct ServerErrorCause {
    /// The error code the body carries.
    pub code: &'static str,
    /// The detail the body carries: already redacted, as it goes to the caller.
    pub detail: String,
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let cause = self.status.is_server_error().then(|| ServerErrorCause {
            code: self.code,
            detail: self.detail.clone(),
        });
        let mut response = (
            self.status,
            Json(ApiErrorBody {
                error: self.code,
                detail: self.detail,
                boot_id: self.boot_id,
                never_received: self.never_received,
            }),
        )
            .into_response();
        if let Some(cause) = cause {
            response.extensions_mut().insert(cause);
        }
        if let Some(wait) = self.retry_after {
            let seconds = wait.as_secs() + u64::from(wait.subsec_nanos() > 0);
            response.headers_mut().insert(
                header::RETRY_AFTER,
                axum::http::HeaderValue::from(seconds.max(1)),
            );
        }
        response
    }
}

impl From<AuthError> for ApiError {
    fn from(value: AuthError) -> Self {
        match value {
            AuthError::Unauthenticated => Self::new(
                StatusCode::UNAUTHORIZED,
                "unauthenticated",
                value.to_string(),
            ),
            AuthError::Forbidden => {
                Self::new(StatusCode::FORBIDDEN, "forbidden", value.to_string())
            }
        }
    }
}

impl From<ChatError> for ApiError {
    fn from(value: ChatError) -> Self {
        match value.cause() {
            ChatError::Refused(_) => {
                Self::new(StatusCode::BAD_REQUEST, "refused", value.to_string())
            }
            // `#203 incremental-refresh`. 410 rather than 400: nothing about the request was wrong
            // when it was issued; the position it names is gone, and a newest read issues another.
            ChatError::CursorExpired(_) => {
                Self::new(StatusCode::GONE, "cursor_expired", value.to_string())
            }
            _ => Self::new(StatusCode::BAD_GATEWAY, "chat_error", value.to_string()),
        }
    }
}

impl From<SignedUrlError> for ApiError {
    fn from(value: SignedUrlError) -> Self {
        let code = value.code();
        let status = match value {
            // Not the caller's fault and not fixable by retrying: the operator has to set a value
            // and restart. 503 says "this server is not able to do this right now", which is the
            // truth, and it is distinguishable from ElevenLabs having refused us.
            SignedUrlError::NotConfigured(_) => StatusCode::SERVICE_UNAVAILABLE,
            // An upstream failure, reported as one. Not flattened into a 500, and never into a
            // 200 with a URL that would fail later inside the browser.
            SignedUrlError::Transport(_)
            | SignedUrlError::Status { .. }
            | SignedUrlError::Shape(_) => StatusCode::BAD_GATEWAY,
            // Not a 502, whose body a tunnel replaces with a page of its own.
            SignedUrlError::OutOfCredits => StatusCode::PAYMENT_REQUIRED,
        };
        // `Display` for every variant is already redacted at construction; see
        // `SignedUrlError::from_response`.
        Self::new(status, code, value.to_string())
    }
}

impl From<VoiceSessionError> for ApiError {
    fn from(value: VoiceSessionError) -> Self {
        let code = value.code();
        let status = match &value {
            VoiceSessionError::NotConfigured(_) => StatusCode::SERVICE_UNAVAILABLE,
            VoiceSessionError::Provider(SignedUrlError::NotConfigured(_)) => {
                StatusCode::SERVICE_UNAVAILABLE
            }
            VoiceSessionError::Provider(SignedUrlError::OutOfCredits) => {
                StatusCode::PAYMENT_REQUIRED
            }
            VoiceSessionError::Provider(_) => StatusCode::BAD_GATEWAY,
        };
        Self::new(status, code, value.to_string())
    }
}

impl From<SpeechError> for ApiError {
    fn from(value: SpeechError) -> Self {
        let code = value.code();
        let status = match value {
            // A missing provider setting requires operator action rather than a retry.
            SpeechError::NotConfigured { .. } => StatusCode::SERVICE_UNAVAILABLE,
            // The CALLER asked for something impossible, and no vendor call was made. 422 rather
            // than 502: nothing upstream went wrong, and a reader must not be told the voice
            // service is broken because they tapped a message with no words in it.
            SpeechError::Empty => StatusCode::UNPROCESSABLE_ENTITY,
            // Not a 502, whose body a tunnel replaces with a page of its own.
            SpeechError::Backend {
                code: "elevenlabs_out_of_credits",
                ..
            } => StatusCode::PAYMENT_REQUIRED,
            SpeechError::Backend { .. } => StatusCode::BAD_GATEWAY,
            SpeechError::BrowserPlaybackRequired => StatusCode::CONFLICT,
        };
        // Provider adapters redact their errors before crossing the shared speech boundary.
        Self::new(status, code, value.to_string())
    }
}

impl From<OpError> for ApiError {
    fn from(value: OpError) -> Self {
        let code = value.code();
        let status = match value {
            OpError::UnknownChannel | OpError::UnknownMessage | OpError::UnresolvedRef(_) => {
                StatusCode::NOT_FOUND
            }
            OpError::EmptyQuery
            | OpError::InvalidCursor
            | OpError::InvalidRange
            | OpError::InvalidHours
            | OpError::HoursWithSpan
            | OpError::CursorMismatch => StatusCode::BAD_REQUEST,
            OpError::ChannelNotWritable | OpError::TestReadCacheOnly => StatusCode::FORBIDDEN,
            OpError::KeyReused => StatusCode::CONFLICT,
            // A fallback only: the reply route handles this itself, because an `ApiError` body
            // carries a code and prose and this case has to carry the UNSENT TEXT. Reaching here
            // would mean some other caller grew a split path without deciding what to do with the
            // remainder, so it is a loud upstream failure rather than a quiet 500.
            OpError::PartiallyPosted { .. } => StatusCode::BAD_GATEWAY,
            // Only ever one channel's part of a catch-up, never a whole answer; a gateway timeout
            // is what it would be if it were.
            OpError::NotReadInTime => StatusCode::GATEWAY_TIMEOUT,
            OpError::Chat(inner) => return Self::from(inner),
            OpError::Store(inner) => return Self::from(inner),
            OpError::Summarizer(inner) => {
                let code = inner.code();
                // 503 for both: a summariser that is not configured and one that cannot be
                // reached are equally "this server cannot do this right now", and neither is the
                // caller's fault. The CODE tells them apart, which is what a client branches on.
                // The detail is categorised (`#2723` (e)): a gateway's raw answer can
                // carry upstream addresses or tokens, so it goes to the log and the
                // person reading the page gets the plain reason. A not-configured
                // error is this server's own words naming a setting, and keeps them.
                let detail = match &inner {
                    // This server's own words: a setting to add, or a shape
                    // remedy it wrote itself. Neither is an upstream body.
                    crate::summarize::SummaryError::NotConfigured(_)
                    | crate::summarize::SummaryError::Shape(_) => inner.to_string(),
                    other => {
                        tracing::debug!(
                            target: "summarizer_health",
                            error = %other,
                            "a summariser failure is answered with its categorised reason"
                        );
                        crate::summarize::health::plain_reason_text(&other.to_string())
                    }
                };
                return Self::new(StatusCode::SERVICE_UNAVAILABLE, code, detail);
            }
        };
        Self::new(status, code, value.to_string())
    }
}

impl From<StoreError> for ApiError {
    fn from(value: StoreError) -> Self {
        let code = value.code();
        let status = match value {
            // Not the caller's fault and not fixable by retrying: the operator has to configure a
            // path and restart. Same reasoning, and the same status, as a missing ElevenLabs key.
            StoreError::Unavailable(_) => StatusCode::SERVICE_UNAVAILABLE,
            StoreError::NotFound => StatusCode::NOT_FOUND,
            StoreError::BadId(_) => StatusCode::BAD_REQUEST,
            // 413 rather than 400: the request was well formed, it is the amount that is refused,
            // and the client's correct response is to stop appending rather than to retry.
            StoreError::TooLarge(_) => StatusCode::PAYLOAD_TOO_LARGE,
            StoreError::Backend(_) => StatusCode::INTERNAL_SERVER_ERROR,
        };
        Self::new(status, code, value.to_string())
    }
}

impl From<crate::cache::lifecycle::SwitchError> for ApiError {
    fn from(value: crate::cache::lifecycle::SwitchError) -> Self {
        use crate::cache::lifecycle::SwitchError;
        let (status, code) = match value {
            SwitchError::EraseUnsaved => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "message_cache_erase_unsaved",
            ),
        };
        Self::new(status, code, value.to_string())
    }
}

/// The routes the test credential may use at all (`#2060` Part B,
/// deny-by-default after the cold review of 19e8be93): the page's boot
/// configuration, and the cache-served newest timeline page. Everything
/// else is refused at the extractor, so a route added tomorrow is
/// denied until it is listed here. The clone needs exactly these: the
/// page cannot render without its configuration, and the timeline is
/// the measured surface. Config routes beyond client-config, every
/// other read (messages windows, pages, counts, summaries, digest,
/// activity, search, documents, diagnostics, voices, streams) stay
/// off the list.
fn test_read_route_allowed(path: &str) -> bool {
    // Compared by exact shape, never by start-and-end: the timeline
    // route is exactly five segments, so a path that merely ends in
    // "timeline" deeper down (a message id of "timeline" on the
    // messages route) is a different route and is refused. (Axum's
    // MatchedPath would say the same; it needs a dependency feature
    // this crate does not enable.) Second cold review of Part B, B1.
    if path == "/api/v1/client-config" {
        return true;
    }
    let segments: Vec<&str> = path.split('/').filter(|part| !part.is_empty()).collect();
    matches!(
        segments.as_slice(),
        ["api", "v1", "channels", _, "timeline"]
    )
}

/// The test credential's route refusal: distinct from an ordinary 403,
/// so a test report can tell "refused by design" from a broken route.
fn test_read_route_refused() -> ApiError {
    ApiError::new(
        StatusCode::FORBIDDEN,
        "test_read_route_refused",
        "the test credential may only use the routes the test allowlist names",
    )
}

/// The test credential's speech refusal (`#2060` Part B, B1): distinct, so
/// a test report can tell "refused by design" from a broken deployment.
fn test_read_speech_refused() -> ApiError {
    ApiError::new(
        StatusCode::FORBIDDEN,
        "test_read_speech_refused",
        "the test credential cannot use server-side read-aloud; it would share the owner's \
         conversation session",
    )
}

fn require(headers: &HeaderMap, state: &AppState, scope: Scope) -> Result<Scope, ApiError> {
    let header = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok());
    Ok(auth::authorize(header, &state.config.auth, scope)?)
}

/// The write scope, taken from the `Authorization` header and nothing else.
///
/// `#41 post-gate-scope-first`. Axum runs extractors in argument order, and `Json`, `Query` and
/// `Path` each refuse a malformed request with their own 4xx. A handler that checked scope in its
/// body therefore told a read-scope or anonymous caller "your JSON is malformed" (422) before it
/// could say "you may not do this at all" (403/401). Taken as the first extractor after `State`,
/// this answers the scope question first, so a caller without write scope gets the same refusal
/// whatever it sent, and the parsers tell it nothing about what these routes accept.
pub struct WriteScope;

impl axum::extract::FromRequestParts<AppState> for WriteScope {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut axum::http::request::Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        require(&parts.headers, state, Scope::Write)?;
        Ok(Self)
    }
}

/// The read scope, taken from the `Authorization` header and nothing else, carrying the scope the
/// credential actually holds — a write token passes too, and a handler may still tell them apart.
///
/// `#42 api-scope-first`. The same argument as [`WriteScope`], for every route a read token may
/// use: taken straight after `State`, it answers 401 before `Path`, `Query` or `Json` can answer
/// 400 or 422, so the parsers tell an anonymous caller nothing about what the route accepts.
pub struct ReadScope(pub Scope);

impl axum::extract::FromRequestParts<AppState> for ReadScope {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut axum::http::request::Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let scope = require(&parts.headers, state, Scope::Read)?;
        // `#2060` Part B deny-by-default: the test credential is refused
        // here, before any other extractor runs, on every route the
        // allowlist does not name.
        if scope == Scope::TestRead && !test_read_route_allowed(parts.uri.path()) {
            return Err(test_read_route_refused());
        }
        Ok(Self(scope))
    }
}

/// A read scope for a speech route: as [`ReadScope`], except the test
/// credential is refused with the speech refusal. Taken as the first
/// extractor after `State` so the refusal precedes `Path`, `Query` and
/// `Json` (#41/#42 scope-first), as the cold review of 19e8be93 required.
pub struct SpeechScope(pub Scope);

impl axum::extract::FromRequestParts<AppState> for SpeechScope {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut axum::http::request::Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let scope = require(&parts.headers, state, Scope::Read)?;
        if scope == Scope::TestRead {
            return Err(test_read_speech_refused());
        }
        Ok(Self(scope))
    }
}

/// The speech ticket in the path, checked before anything else in the request is read.
///
/// `#42 api-scope-first`. On the two ticket routes the ticket IS the credential — it stands in for
/// the bearer token an `<audio src>` cannot send — so it is checked first for the same reason the
/// scopes are: a caller without a live ticket gets the same 404 whatever query or body it sent. A
/// ticket that does not even decode is just another unknown one.
pub struct SpeechTicket(pub String);

impl axum::extract::FromRequestParts<AppState> for SpeechTicket {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut axum::http::request::Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let Ok(Path(ticket)) =
            <Path<String> as axum::extract::FromRequestParts<AppState>>::from_request_parts(
                parts, state,
            )
            .await
        else {
            return Err(unknown_speech_ticket());
        };
        if !state.speech_tickets.knows(&ticket) {
            return Err(unknown_speech_ticket());
        }
        Ok(Self(ticket))
    }
}

/// The ticket in a failure report's path, with the observation it records under, checked
/// before anything else in the request is read — the [`SpeechTicket`] shape, widened by
/// `#2066` to a ticket already gone (expired or evicted) whose observation the store
/// still keeps: a report arriving after its ticket went is recorded, not refused, while
/// a ticket never held (or undecodable) gets the same 404 whatever query or body came.
pub struct FailureTicket {
    /// The observation the report records under.
    pub observation: String,
}

impl axum::extract::FromRequestParts<AppState> for FailureTicket {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut axum::http::request::Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let Ok(Path(ticket)) =
            <Path<String> as axum::extract::FromRequestParts<AppState>>::from_request_parts(
                parts, state,
            )
            .await
        else {
            return Err(unknown_speech_ticket());
        };
        let Some(observation) = state.speech_tickets.failure_observation(&ticket) else {
            return Err(unknown_speech_ticket());
        };
        Ok(Self { observation })
    }
}

/// The SAME answer for expired and never-existed. Distinguishing them would let a caller probe for
/// the difference, and neither is something the reader can act on differently.
fn unknown_speech_ticket() -> ApiError {
    ApiError::new(
        StatusCode::NOT_FOUND,
        "unknown_speech_ticket",
        "that speech ticket is unknown or has expired; turn read-aloud on again",
    )
}

fn require_ingest(headers: &HeaderMap, state: &AppState) -> Result<(), ApiError> {
    let header = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok());
    let presented = auth::bearer_token(header).ok_or(AuthError::Unauthenticated)?;
    // When ingestion is disabled there is no credential that can authorize this route. Keep that
    // indistinguishable from a wrong credential instead of revealing the route/configuration to
    // an anonymous caller with a special 404.
    let configured = state
        .config
        .ingest
        .token
        .as_ref()
        .ok_or(AuthError::Unauthenticated)?;
    if !configured.matches(presented) {
        return Err(AuthError::Unauthenticated.into());
    }
    Ok(())
}

/// `POST /api/v1/live/short-refs` — one bridge's whole short-reference
/// document for one channel (`#3196 chat-short-refs-push`).
///
/// The ingest credential is checked before the body is read, the body is
/// bounded at 1 MiB as the producer bounds its record, and a channel this
/// server doesn't read is refused. Validation covers the v1 document whole,
/// and a refusal names the field and the rule rather than a value. An
/// unchanged document isn't rewritten, so the producer's heartbeat can't
/// invalidate renders every few minutes.
pub async fn ingest_short_refs(
    State(state): State<AppState>,
    request: Request,
) -> Result<Response, ApiError> {
    require_ingest(request.headers(), &state)?;
    let content_type = request
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .map(str::trim);
    if !content_type.is_some_and(|value| value.eq_ignore_ascii_case("application/json")) {
        return Err(ApiError::new(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "unsupported_media_type",
            "short-reference snapshots require Content-Type: application/json",
        ));
    }
    let body = axum::body::to_bytes(
        request.into_body(),
        crate::short_refs_snapshot::MAX_SNAPSHOT_BYTES,
    )
    .await
    .map_err(|_| {
        ApiError::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            "payload_too_large",
            "a short-reference snapshot may be at most 1 MiB",
        )
    })?;
    let snapshot = crate::short_refs_snapshot::prove(&body)
        .map_err(|why| ApiError::bad_request(format!("the snapshot is refused: {why}")))?;
    // Configuration after the parser, so an authorized caller's malformed
    // body still gets the parser's answer rather than this deployment's.
    let Some(dir) = state.config.render.short_refs_received_dir.clone() else {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "short_refs_not_configured",
            "this server has no [render] short_refs_received_dir, so it takes no short-reference snapshots",
        ));
    };
    // The channel check and the write under the registration lock, which
    // a removal holds from taking the channel off the list through
    // forgetting its snapshot (`#3510`). Without it a heartbeat that
    // checked a moment before a removal could write the snapshot back a
    // moment after the removal forgot it, and a channel nobody reads
    // would keep its references on disk until the orphan sweep. Parsing
    // and proving stay outside, so the lock is held for a lookup and one
    // bounded file write.
    let _registration = state.channel_registration_lock.lock().await;
    if state.channel(&snapshot.channel).is_none() {
        return Err(OpError::UnknownChannel.into());
    }
    // A stale local file covering this channel would keep pruned entries
    // alive beside the fresh one, because the reader merges per
    // `(channel, n)`. Refuse rather than merge two truths.
    for file in &state.config.render.short_refs_files {
        if let Ok(held) = std::fs::read_to_string(file) {
            if let Some(refs) = crate::short_refs::ShortRefs::parse(&held) {
                if refs.covers(&snapshot.channel) {
                    return Err(ApiError::new(
                        StatusCode::CONFLICT,
                        "short_refs_channel_is_local",
                        "a configured local short-refs file already covers that channel, so this server takes no snapshot for it",
                    ));
                }
            }
        }
    }
    let changed = crate::short_refs_snapshot::write(&dir, &snapshot).map_err(|_| {
        ApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "short_refs_write_failed",
            "the snapshot could not be written",
        )
    })?;
    Ok(Json(serde_json::json!({ "accepted": true, "changed": changed })).into_response())
}

/// `POST /api/v1/live/tail/restart` (`#3236`): ask supervision to restart
/// this server's own tail child from its saved cursor, and nothing else.
/// Write scope, no process or service name from the caller, and the watchdog
/// already does this by itself for a dead or silent child.
pub async fn restart_tail(
    State(state): State<AppState>,
    _scope: WriteScope,
) -> Result<Response, ApiError> {
    if !state.config.ingest.tail_enabled() {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "tail_not_configured",
            "this server has no tail to restart",
        ));
    }
    state
        .live
        .tail_restart_wanted
        .store(true, std::sync::atomic::Ordering::SeqCst);
    Ok(Json(serde_json::json!({ "restarting": true })).into_response())
}

/// A normalized event delivered by an external chat adapter.
#[derive(Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum IngestChange {
    /// A new message, in the same normalized form returned by channel reads.
    Create {
        /// The newly created message.
        message: Message,
    },
    /// A complete replacement for an existing message.
    Update {
        /// The message after the update.
        message: Message,
    },
    /// Removal of a message.
    Delete {
        /// Channel containing the removed message.
        channel_id: ChannelId,
        /// Provider-normalized id of the removed message.
        message_id: MessageId,
    },
}

/// One adapter delivery, de-duplicated within this process's bounded recent-event window.
///
/// Producers MUST send at most one request per channel at a time and wait for its response before
/// sending the next event for that channel. `event_id` is opaque, so arrival order is the only
/// ordering information this endpoint has; concurrent requests can arrive in either order.
#[derive(Debug, Deserialize)]
pub struct IngestEventRequest {
    /// Stable retry key for this one provider event.
    pub event_id: String,
    /// True for catch-up/history delivered while a subscription resumes, false only for an event
    /// the adapter knows arrived live.
    pub historical: bool,
    /// The normalized change.
    #[serde(flatten)]
    pub change: IngestChange,
}

/// Acknowledgement returned to an adapter.
#[derive(Debug, Serialize)]
pub struct IngestEventResponse {
    /// True only when this request entered the live hub.
    pub accepted: bool,
    /// True when the same event id was already accepted for this channel.
    pub duplicate: bool,
}

/// A content-free signal that one allowlisted channel may have changed.
///
/// The server deliberately ignores the upstream event body. Its configured provider performs the
/// authoritative read, through the same cursor the periodic reconciliation poll uses.
#[derive(Debug, Deserialize)]
pub struct IngestHintRequest {
    /// Allowlisted channel to read now.
    pub channel_id: ChannelId,
}

/// Maximum decoded JSON request size for one event.
pub const MAX_INGEST_BODY_BYTES: usize = 64 * 1024;

/// Maximum decoded JSON body for one content-free hint.
pub const MAX_HINT_BODY_BYTES: usize = 1_024;

/// `POST /api/v1/live/events` — authenticated provider-neutral push ingestion.
///
/// This credential is deliberately separate from both browser tokens. The route accepts only
/// configured channels, caps the body before JSON extraction, and retains no message history
/// beyond the live hub's bounded reconnect tail. A repeated event id is acknowledged without
/// broadcasting it again while its id remains in this process's bounded de-duplication window.
/// The memory is not durable: a restart, or more than the window's worth of later channel events,
/// permits the retry again. Producers and consumers must therefore tolerate an occasional duplicate.
/// A producer must keep at most one request per channel in flight and settle an uncertain result
/// before sending a later event, because the opaque event id carries no ordering information.
///
/// An event the hub can only hold in memory, because the state store wouldn't answer the
/// classification it needed, answers `503 store_unavailable` with a `Retry-After` rather than
/// an acknowledgement (`#3470`). The contract already says a producer retries a `5xx` and
/// settles it before sending anything later for the channel, so the adapter keeps
/// responsibility for the one message nothing here can read again, and its retry under the
/// same event id deduplicates where the drain published the held copy first.
pub async fn ingest_event(
    State(state): State<AppState>,
    request: Request,
) -> Result<Response, ApiError> {
    // Authenticate before reading or parsing the body. Besides bounding unauthorized work, this
    // keeps a caller without the adapter credential from using parse errors to probe the schema.
    require_ingest(request.headers(), &state)?;
    let content_type = request
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .map(str::trim);
    if !content_type.is_some_and(|value| value.eq_ignore_ascii_case("application/json")) {
        return Err(ApiError::new(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "unsupported_media_type",
            "live events require Content-Type: application/json",
        ));
    }
    let body = axum::body::to_bytes(request.into_body(), MAX_INGEST_BODY_BYTES)
        .await
        .map_err(|_| {
            ApiError::new(
                StatusCode::PAYLOAD_TOO_LARGE,
                "payload_too_large",
                format!("a live event may be at most {MAX_INGEST_BODY_BYTES} bytes"),
            )
        })?;
    let request: IngestEventRequest = serde_json::from_slice(&body)
        .map_err(|_| ApiError::bad_request("the live event body is not valid JSON for this API"))?;

    let IngestEventRequest {
        event_id,
        historical,
        change,
    } = request;
    let (kind, channel_id, mut message) = match change {
        IngestChange::Create { message } => (
            crate::live::LiveKind::Create,
            message.channel_id.clone(),
            message,
        ),
        IngestChange::Update { message } => (
            crate::live::LiveKind::Update,
            message.channel_id.clone(),
            message,
        ),
        IngestChange::Delete {
            channel_id,
            message_id,
        } => {
            let tombstone = Message {
                system: None,
                edited_timestamp: None,
                thread: None,
                id: message_id,
                channel_id: channel_id.clone(),
                author: String::new(),
                author_id: UserId(String::new()),
                author_is_bot: false,
                timestamp: String::new(),
                spoken_time: String::new(),
                reply_to: None,
                content: String::new(),
                spoken_content: String::new(),
                content_html: String::new(),
                noise: false,
                bridge_warning: false,
                labels: Vec::new(),
                plain_labels: Vec::new(),
                manual_labels: Vec::new(),
                reactions: None,
                heading: None,
                mentions: Vec::new(),
                upstream_url: None,
                upstream_app_url: None,
                op_key: None,
                observed_ms: None,
                sent_refs: Vec::new(),
                sent_vestigial: false,
            };
            (crate::live::LiveKind::Delete, channel_id, tombstone)
        }
    };

    validate_ingest_id("event_id", &event_id, crate::live::MAX_EVENT_ID_BYTES)?;
    validate_ingest_id("message id", message.id.as_str(), 512)?;
    let Some(channel) = state.channel(channel_id.as_str()) else {
        return Err(OpError::UnknownChannel.into());
    };
    // One live source per channel. A channel whose provider this server polls is published by
    // the poller; accepting an adapter's copy too would deliver every change twice.
    if state
        .providers
        .key_for(&channel.id)
        .as_deref()
        .and_then(|key| state.providers.entry(key))
        .is_some_and(|entry| entry.live_poll_seconds > 0)
    {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "channel_is_polled",
            "this server polls that channel's provider itself, so it does not accept pushed events for it",
        ));
    }
    // The configured zone and the spoken forms are application concerns, not something every
    // adapter should have to reproduce — and an adapter that tried would be choosing how this
    // server's voice reads, which is not an adapter's call. Whatever arrived in these two fields is
    // OVERWRITTEN rather than trusted. Deletes carry neither a timestamp nor a body and render
    // neither field.
    //
    // This is the live path, so it is the one `read new` relays from: a message reaches the page
    // already carrying the body a voice should say, with no second round trip on the leg that is
    // most latency-sensitive.
    //
    // `#217 markdown-blocks`. Nor is the rendered body an adapter's to supply, and of the three it
    // matters most: it is HTML the page inserts as it stands, so only this server's renderer and
    // sanitizer may write it. Cleared here, for every kind, and rendered again on the way out to
    // each page by `live::judge`; no subscriber of the hub ever sees what an adapter put there.
    // The heading goes with it: it names the words of `content_html` the page hides (`#242
    // rich-headers`).
    //
    // `#427 server-thread-hues`. Nor is the thread's colour an adapter's to supply: ingestion is
    // one of the ways this server first learns of a thread, so a live arrival colours the thread
    // here — at write scope, the server's own act under the adapter credential, which already
    // offers what it publishes to the durable message cache — and the colour then rides the hub's
    // tail to every subscriber. A HISTORICAL delivery only carries a colour already assigned,
    // for the poller's seeding reason (`live::poll_once`): catch-up history is what a browser's
    // one seeding offer must still be able to win for. A delete's tombstone has no thread and
    // colours nothing. All of it is `ops::prepare_arrival`, which a provider's pushed stream
    // record goes through too (`#452 slack-live-ingest`).
    // What classing answered rides with the event to the funnel
    // (`#3470`), which holds a publish it would otherwise drop while the
    // store is away. This route is the case that matters most, since it
    // refuses a channel this server polls: nothing here will read the
    // message again. A delete classes nothing and always goes through,
    // so it carries no failure.
    let unclassed = if kind == crate::live::LiveKind::Delete {
        message.content_html = String::new();
        message.heading = None;
        message.spoken_time = String::new();
        message.spoken_content = String::new();
        false
    } else {
        let scope = if historical {
            crate::auth::Scope::Read
        } else {
            crate::auth::Scope::Write
        };
        ops::prepare_arrival(&state, scope, &channel_id, &mut message).await
    };
    // `#191 read-aloud-first-lag`: a recently fetched copy no longer says what the message says.
    if kind != crate::live::LiveKind::Create {
        state.read_ahead.forget(&channel_id, &message.id);
    }
    let published = state.live.publish_ingested_inner(
        event_id,
        kind,
        historical,
        &channel_id,
        message,
        unclassed,
    );
    if published == crate::live::Published::Held {
        // Held in memory alone (`#3470`), and this channel's only source
        // is the caller. The drain may well publish the copy first, but
        // an acknowledgement would promise what a restart can't keep, so
        // the adapter retries under the same event id instead.
        return Err(ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "store_unavailable",
            "the state store could not answer, so this event is not accepted yet; retry it under the same event id",
        )
        .with_retry_after(std::time::Duration::from_secs(5)));
    }
    let accepted = published == crate::live::Published::New;
    let status = if accepted {
        StatusCode::ACCEPTED
    } else {
        StatusCode::OK
    };
    Ok((
        status,
        Json(IngestEventResponse {
            accepted,
            duplicate: !accepted,
        }),
    )
        .into_response())
}

/// `POST /api/v1/live/hints` — wake one configured provider's existing poll cursor.
///
/// A hint is not a message and carries no chat content. It is safe beside periodic polling because
/// both paths wake the SAME provider reader and advance the SAME in-memory cursor. Repeated hints
/// coalesce before that reader runs; a missed hint is recovered by the provider's configured poll
/// interval. Only channels whose provider actually polls are accepted, because an unconsumed hint
/// would otherwise be acknowledged and silently do nothing.
pub async fn ingest_hint(
    State(state): State<AppState>,
    request: Request,
) -> Result<Response, ApiError> {
    // As for full event ingestion, authenticate before reading or parsing any part of the body.
    require_ingest(request.headers(), &state)?;
    let content_type = request
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .map(str::trim);
    if !content_type.is_some_and(|value| value.eq_ignore_ascii_case("application/json")) {
        return Err(ApiError::new(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "unsupported_media_type",
            "live hints require Content-Type: application/json",
        ));
    }
    let body = axum::body::to_bytes(request.into_body(), MAX_HINT_BODY_BYTES)
        .await
        .map_err(|_| {
            ApiError::new(
                StatusCode::PAYLOAD_TOO_LARGE,
                "payload_too_large",
                format!("a live hint may be at most {MAX_HINT_BODY_BYTES} bytes"),
            )
        })?;
    let request: IngestHintRequest = serde_json::from_slice(&body)
        .map_err(|_| ApiError::bad_request("the live hint body is not valid JSON for this API"))?;
    let Some(channel) = state.channel(request.channel_id.as_str()) else {
        return Err(OpError::UnknownChannel.into());
    };
    let Some(provider_key) = state.providers.key_for(&channel.id) else {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "channel_has_no_provider",
            "that channel is not routed to a configured provider",
        ));
    };
    let Some(provider) = state.providers.entry(&provider_key) else {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "channel_has_no_provider",
            "that channel is not routed to a configured provider",
        ));
    };
    if provider.live_poll_seconds == 0 {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "channel_is_not_polled",
            "that channel's provider has no polling cursor for a change hint to wake",
        ));
    }
    let queue_key = state.providers.is_multi().then_some(provider_key.as_str());
    let accepted = state.live.queue_hint(queue_key, &channel.id);
    let status = if accepted {
        StatusCode::ACCEPTED
    } else {
        StatusCode::OK
    };
    Ok((
        status,
        Json(IngestEventResponse {
            accepted,
            duplicate: !accepted,
        }),
    )
        .into_response())
}

/// What `POST /api/v1/live/tail` did with one stream record. `#452 slack-live-ingest`.
#[derive(Debug, Serialize)]
pub struct TailIngestResponse {
    /// True only when the record put a new message out to the live hub, or acted on a gap or a
    /// reaction.
    pub accepted: bool,
    /// True when every channel the message belongs to already had it.
    pub duplicate: bool,
    /// `published`, `known`, `history`, `ignored`, `unlisted`, `gap` or `hinted`.
    pub outcome: &'static str,
}

/// The conversations an adapter should tail. `#452 slack-live-ingest`.
#[derive(Debug, Serialize)]
pub struct TailChannelsResponse {
    /// Provider conversation ids, sorted: every configured channel of a provider that takes
    /// pushed messages, a channel narrowed to one thread named by its conversation.
    pub conversations: Vec<String>,
}

/// `GET /api/v1/live/tail` — which conversations to tail, under the ingest credential. `#452
/// slack-live-ingest`.
///
/// An adapter asks again from time to time and restarts its stream when the answer changes, so a
/// channel added in the app is tailed without anybody editing the adapter's command.
pub async fn tail_channels(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<TailChannelsResponse>, ApiError> {
    require_ingest(&headers, &state)?;
    Ok(Json(TailChannelsResponse {
        conversations: crate::live_tail::conversations(&state),
    }))
}

/// `POST /api/v1/live/tail` — one record of a provider's own event stream, content and all.
/// `#452 slack-live-ingest`; see [`crate::live_tail`].
///
/// The body is the record exactly as the provider's stream client wrote it, one line of
/// `slack.conversation tail --output=json --include-iris-seq-id`. It is authenticated before it
/// is read, bounded before it is parsed, and checked field by field ([`crate::slack::tail`])
/// before anything of it is used. A message for a configured channel is published at once; one
/// already published, or history, is acknowledged without publishing it again, so an adapter
/// replaying its stream after a restart, or retrying an uncertain delivery, does no harm. Unlike
/// `/api/v1/live/events`, this is accepted for a channel whose provider is polled: the poller
/// and this route publish each message once between them.
///
/// Answers 202 for a record that did something, 200 for one that did not, and 4xx for a record
/// that must not be retried as it is.
pub async fn ingest_tail(
    State(state): State<AppState>,
    request: Request,
) -> Result<Response, ApiError> {
    require_ingest(request.headers(), &state)?;
    let content_type = request
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .map(str::trim);
    if !content_type.is_some_and(|value| value.eq_ignore_ascii_case("application/json")) {
        return Err(ApiError::new(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "unsupported_media_type",
            "stream records require Content-Type: application/json",
        ));
    }
    let body = axum::body::to_bytes(request.into_body(), crate::slack::tail::MAX_RECORD_BYTES)
        .await
        .map_err(|_| {
            ApiError::new(
                StatusCode::PAYLOAD_TOO_LARGE,
                "payload_too_large",
                format!(
                    "a stream record may be at most {} bytes",
                    crate::slack::tail::MAX_RECORD_BYTES
                ),
            )
        })?;
    // Every refusal is said at WARN, by the field and the rule it broke and never by a value,
    // so an operator can tell which shape the stream wrote without any of its text in the log.
    let value: serde_json::Value = serde_json::from_slice(&body).map_err(|error| {
        tracing::warn!(
            field = "record",
            rule = "is not valid JSON",
            line = error.line(),
            column = error.column(),
            "refused a stream record as malformed"
        );
        ApiError::bad_request("the stream record is not valid JSON")
    })?;
    let record = crate::slack::tail::parse(&value).map_err(|error| {
        tracing::warn!(
            field = error.field,
            rule = error.rule,
            "refused a stream record as malformed"
        );
        ApiError::bad_request(error.to_string())
    })?;
    let outcome = crate::live_tail::ingest(&state, record, jiff::Timestamp::now().as_millisecond())
        .await
        .map_err(|error| match error {
            ChatError::Shape(_) => {
                tracing::warn!(
                    field = "slack_message",
                    rule = "is not a message the provider's reads recognize",
                    "refused a stream record as malformed"
                );
                ApiError::bad_request("the stream record is not a message this provider reads")
            }
            other => ApiError::from(OpError::Chat(other)),
        })?;
    use crate::live_tail::TailOutcome;
    let (accepted, duplicate, name) = match outcome {
        TailOutcome::Published => (true, false, "published"),
        TailOutcome::Known => (false, true, "known"),
        TailOutcome::History => (false, false, "history"),
        TailOutcome::Ignored => (false, false, "ignored"),
        TailOutcome::Unlisted => (false, false, "unlisted"),
        TailOutcome::Gap(_) => (true, false, "gap"),
        TailOutcome::Hinted(_) => (true, false, "hinted"),
    };
    let status = if accepted {
        StatusCode::ACCEPTED
    } else {
        StatusCode::OK
    };
    Ok((
        status,
        Json(TailIngestResponse {
            accepted,
            duplicate,
            outcome: name,
        }),
    )
        .into_response())
}

fn validate_ingest_id(field: &str, value: &str, max_bytes: usize) -> Result<(), ApiError> {
    if value.is_empty() || value.trim() != value {
        return Err(ApiError::bad_request(format!(
            "{field} must be non-empty and have no surrounding whitespace"
        )));
    }
    if value.len() > max_bytes {
        return Err(ApiError::bad_request(format!(
            "{field} exceeds the {max_bytes}-byte limit"
        )));
    }
    if value.chars().any(char::is_control) {
        return Err(ApiError::bad_request(format!(
            "{field} must not contain control characters"
        )));
    }
    Ok(())
}

/// `GET /healthz` — liveness: always 200 while the process serves. Deliberately says nothing
/// about the configuration beyond where the startup channel probe stands, `skipped` included. `status` is `starting` while the startup channel probe is pending,
/// and `startup_probe` says why, as `probe pending (rate limited, retry in 12s)`
/// (`#718 vt-startup-probe-restart`).
pub async fn healthz(State(state): State<AppState>) -> impl IntoResponse {
    Json(health_body(&state))
}

/// `GET /readyz` — readiness: 200 once the startup channel probe has passed (or was skipped),
/// 503 while it is pending or after it failed, with the body of `/healthz`.
/// `#718 vt-startup-probe-restart`.
pub async fn readyz(State(state): State<AppState>) -> impl IntoResponse {
    let phase = state.startup_probe.phase();
    let code = if phase.is_ready() {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    (code, Json(health_body(&state)))
}

fn health_body(state: &AppState) -> serde_json::Value {
    let phase = state.startup_probe.phase();
    // Unauthenticated on purpose: overall + headline only (no per-kind detail), so a deploy
    // watch on loopback can grep summariser health without a token. `#1564`.
    let health = crate::diagnostics::summarizer_health(state);
    // `#1848`: the refusal watch's standing: the busiest routes' counts (ids
    // already folded out of their keys) and the last closed window's alerts.
    let routes: Vec<serde_json::Value> = state
        .route_health
        .snapshot()
        .into_iter()
        .take(20)
        .map(|counts| {
            serde_json::json!({
                "route": counts.route,
                "total": counts.total,
                "client_errors": counts.client_errors,
                "server_errors": counts.server_errors,
                "last_status": counts.last_status,
            })
        })
        .collect();
    let alerts: Vec<serde_json::Value> = state
        .route_health
        .alerts()
        .into_iter()
        .map(|alert| {
            serde_json::json!({
                "route": alert.route,
                "total": alert.total,
                "client_errors": alert.client_errors,
                "server_errors": alert.server_errors,
                "dominant_status": alert.dominant_status,
            })
        })
        .collect();
    // `#1998 vibe-talk-github-helper-health-fallback`: the GitHub login
    // helper's standing from its startup/heartbeat check: ok, missing or
    // failing with the `#1997` cause, and the fallback in use. It holds no
    // token — a check drops the token it obtains and keeps only this.
    let helper = state.documents.github_helper_report();
    serde_json::json!({
        "status": phase.status(),
        "service": "vibe-talk",
        "version": env!("CARGO_PKG_VERSION"),
        "startup_probe": phase.describe(),
        "github_helper": {
            "status": helper.status.as_str(),
            "detail": helper.detail,
            "fallback": helper.fallback_text(),
        },
        "summarizer": {
            "overall": health.overall,
            "headline": health.headline,
            "configured": state.summarizer.unavailable_reason().is_none(),
            "backend": state.summarizer.backend(),
            "active_backend": state.summarizer.active_backend(),
            "exhausted_backends": health.exhausted_backends,
            "thread_summaries_enabled": state.summarizer.names_threads()
                && state.summarizer.unavailable_reason().is_none(),
            "discuss_enabled": state.catchup_summarizer.is_some(),
        },
        // `#3233`: counts and instants only. The state file beside the store
        // holds the per-channel receipt, behind the deployment's own files.
        "daily_summaries": super::daily::health(state),
        // `#2723` (liaison 1743 (c)): the posting standing word alone. The
        // public health check names no account: the username and id stay in
        // diagnostics and client-config, behind authentication.
        "posting": crate::posting::standing(state).map(|standing| serde_json::json!({
            "standing": standing.relation.as_str(),
        })),
        "route_health": {
            "routes": routes,
            "alerts": alerts,
        },
        // `#2056`: the day's read-aloud error rates: failures by class,
        // retries, recoveries, give-ups, and interrupted turns by cause.
        // Counts only, as the rest of this body.
        "read_aloud": read_aloud_health(state),
    })
}

/// The day's read-aloud counters for `healthz` (`#2056`), as JSON maps.
fn read_aloud_health(state: &AppState) -> serde_json::Value {
    let shown = state.read_aloud_counters.snapshot();
    let by_class = |counts: &std::collections::BTreeMap<String, u64>| {
        counts
            .iter()
            .map(|(class, count)| (class.clone(), serde_json::json!(count)))
            .collect::<serde_json::Map<String, serde_json::Value>>()
    };
    serde_json::json!({
        "day": shown.day,
        "failures": by_class(&shown.failures),
        "retried": by_class(&shown.retried),
        "recovered": by_class(&shown.recovered),
        "gave_up": by_class(&shown.gave_up),
        "interrupted": {
            "abandoned": shown.abandoned,
            "superseded": shown.superseded,
        },
    })
}

/// Fallback for unrouted paths.
pub async fn not_found() -> ApiError {
    ApiError::new(StatusCode::NOT_FOUND, "not_found", "no such route")
}

/// Channel listing.
#[derive(Debug, Serialize)]
pub struct ChannelsResponse {
    /// Configured channels, each carrying the operator's local alias when he has set one.
    pub channels: Vec<ChannelInfo>,
}

/// `GET /api/v1/channels`
pub async fn list_channels(
    State(state): State<AppState>,
    _scope: ReadScope,
) -> Result<Json<ChannelsResponse>, ApiError> {
    Ok(Json(ChannelsResponse {
        channels: ops::channels(&state).await,
    }))
}

/// The name the operator wants to call a channel. `#39 channel-alias`.
#[derive(Debug, Deserialize)]
pub struct SetAliasRequest {
    /// What to call it. Trimmed and length-checked by [`crate::store::validate_alias`]; blank is
    /// refused rather than treated as a clear, because DELETE is the clear.
    pub alias: String,
}

/// What this server is now calling a channel, and what it is called elsewhere.
#[derive(Debug, Serialize)]
pub struct AliasResponse {
    /// The channel, with `alias` set or cleared as the call asked.
    pub channel: ChannelInfo,
    /// Said on every alias answer for the same reason [`crate::store::INBOX_NOTICE`] is said on
    /// every inbox answer: this is the place a person expects the name to have changed in Discord.
    pub alias_notice: &'static str,
}

/// The standing statement that a channel alias is local and ours.
pub const ALIAS_NOTICE: &str = "A channel alias is vibe-talk's own name for the channel. It is \
                                stored on this server only: the source chat service is not told, the channel is \
                                not renamed there, and nobody outside this deployment sees it. \
                                Clearing it puts the configured label back.";

/// `PUT /api/v1/channels/{channel_id}/alias`
///
/// WRITE scope, like every other durable write here. **The scope is not what keeps the agent
/// out**, and saying so would be a comfortable overstatement: a hosted voice agent is routinely
/// given the write token, because `post_reply` is a write tool it is meant to use. What keeps a
/// model from renaming the channels it is also reporting on is that there is NO TOOL for it —
/// [`crate::mcp::tool_manifest`] offers none, and [`crate::mcp::protocol::dispatch`] refuses any
/// name it cannot find there. The model is handed the alias and cannot choose it.
pub async fn set_alias(
    State(state): State<AppState>,
    _scope: WriteScope,
    Path(channel_id): Path<String>,
    Json(request): Json<SetAliasRequest>,
) -> Result<Response, ApiError> {
    let channel = ops::set_channel_alias(&state, &channel_id, &request.alias).await?;
    Ok(no_store(Json(AliasResponse {
        channel,
        alias_notice: ALIAS_NOTICE,
    })))
}

/// `DELETE /api/v1/channels/{channel_id}/alias` — go back to the configured label.
pub async fn clear_alias(
    State(state): State<AppState>,
    _scope: WriteScope,
    Path(channel_id): Path<String>,
) -> Result<Response, ApiError> {
    let channel = ops::clear_channel_alias(&state, &channel_id).await?;
    Ok(no_store(Json(AliasResponse {
        channel,
        alias_notice: ALIAS_NOTICE,
    })))
}

/// `GET /api/v1/agent-tools` — the voice agent's tool manifest.
pub async fn agent_tools(
    State(state): State<AppState>,
    _scope: ReadScope,
) -> Result<Json<serde_json::Value>, ApiError> {
    let approval = crate::send_approval::current(&state).await;
    let manifest = crate::mcp::tool_manifest_with_services(
        &ops::channels(&state).await,
        &state.providers.service_names(),
        approval,
    );
    Ok(Json(serde_json::json!({ "tools": manifest })))
}

/// `GET /api/v1/client-config`
pub async fn client_config(
    State(state): State<AppState>,
    ReadScope(scope): ReadScope,
) -> Result<Json<ClientConfigResponse>, ApiError> {
    // Only a deployment with several providers describes them one by one. With one, the
    // deployment-wide fields below ARE that provider's, and the answer keeps the shape it had
    // before multi-provider support.
    let described = if state.providers.is_multi() {
        state.providers.entries()
    } else {
        &[]
    };
    let providers: Vec<crate::contract::ProviderDescription> = described
        .iter()
        .map(|entry| crate::contract::ProviderDescription {
            key: entry.key.clone(),
            name: entry.client.provider_name().to_owned(),
            channel_registration_supported: entry.client.supports_channel_registration(),
            channel_discovery_supported: entry.client.supports_channel_discovery(),
            upstream_read_mark_supported: entry.client.supports_upstream_read_mark(),
            upstream_clear_supported: entry.client.supports_upstream_clear(),
            threading_supported: entry.client.supports_threading(),
            replies_in_thread: entry.client.replies_in_thread(),
            broadcast_supported: entry.client.supports_broadcast(),
            idempotent_posts_supported: entry.client.supports_idempotent_posts(),
            live_delivery: live_delivery(&state, Some(&entry.key), entry.live_poll_seconds),
            live_poll_seconds: entry.live_poll_seconds,
            self_author_id: entry.client.self_author_id(),
            owner_author_id: entry.client.owner_author_id(),
            coding_agent_ids: state
                .config
                .provider(&entry.key)
                .map(|provider| provider.coding_agent_user_ids.clone())
                .unwrap_or_default(),
            coding_agents_named_only: state
                .config
                .provider(&entry.key)
                .is_some_and(crate::config::ProviderConfig::coding_agents_named_only),
        })
        .collect();
    // With one provider, the deployment-wide fields are its own.
    let default_provider = state
        .config
        .default_provider_key()
        .and_then(|key| state.config.provider(key));
    let live_poll_seconds = state.config.live_poll_seconds();
    // `#208 persistent-cache`. Only with a `[message_cache]` table, and only to the scope that can
    // switch it.
    let message_cache = match state.message_cache.lifecycle() {
        Some(lifecycle) if scope >= Scope::Write => {
            Some(lifecycle.status(&state.message_cache).await)
        }
        _ => None,
    };
    // `#331 resume-on-websocket`. What a `vibe-talk-v1` bridge last said about taking a recap; an
    // old answer is asked again in the background, never waited for here.
    // `#2060` Part B (second cold review, B2): for the test credential,
    // the kept answer only -- asking again would open a session on the
    // shared voice bridge.
    let bridge = if scope == Scope::TestRead {
        state.voice_bridge.replay_support()
    } else {
        crate::replay::bridge_support(&state)
    };
    Ok(Json(ClientConfigResponse {
        app_name: Some(state.config.app_name.clone()),
        boot_id: Some(state.post_keys.boot_id().to_owned()),
        chat_provider_name: state.chat.provider_name().to_owned(),
        channels: ops::channels(&state).await,
        hidden_channels: if scope >= Scope::Write {
            ops::hidden_channels(&state).await
        } else {
            Vec::new()
        },
        conversational_voice: state.conversation.describe(),
        read_aloud: state.speech.describe(),
        device_voice_pacing: crate::speech::DEVICE_PACING,
        version: env!("CARGO_PKG_VERSION"),
        build_sha: crate::build_info::sha(),
        build_date: crate::build_info::date(),
        uptime_seconds: Some(crate::build_info::uptime_seconds()),
        live_poll_seconds,
        live_delivery: live_delivery(
            &state,
            state.config.default_provider_key(),
            live_poll_seconds,
        ),
        // Only where push is expected: an ingest token says an adapter may
        // publish here. These diagnostics describe the external adapter.
        push_delivery: {
            let doctor = state
                .live
                .push_doctor
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            state
                .config
                .ingest
                .enabled()
                .then_some(crate::contract::PushDelivery {
                    tail_configured: state.config.ingest.tail_enabled(),
                    tail_running: state.live.tail_running(),
                    last_stream_record_ms: state.live.last_stream_record_ms(),
                    last_bridge_record_ms: state.live.last_bridge_record_ms(),
                    poll_seconds: live_poll_seconds,
                    tail_pid: doctor.pid,
                    tail_cursor: doctor.cursor,
                    tail_restarts: doctor.restarts,
                    tail_last_error: doctor.last_error.clone(),
                    tail_conversations: doctor.conversations,
                })
        },
        channel_registration_supported: state.chat.supports_channel_registration(),
        channel_discovery_supported: state.chat.supports_channel_discovery(),
        upstream_read_mark_supported: state.chat.supports_upstream_read_mark(),
        upstream_clear_supported: state.chat.supports_upstream_clear(),
        threading_supported: state.chat.supports_threading(),
        replies_in_thread: state.chat.replies_in_thread(),
        broadcast_supported: state.chat.supports_broadcast(),
        idempotent_posts_supported: state.chat.supports_idempotent_posts(),
        speech_prep_enabled: state.config.speakable.enabled,
        test_read_only: scope == crate::auth::Scope::TestRead,
        internal_link_hosts: state.config.speakable.internal_link_hosts.clone(),
        replay_enabled: crate::replay::offered(
            &state.config.replay,
            &state.config.conversation,
            bridge,
        ),
        replay_unavailable: crate::replay::unavailable(
            &state.config.replay,
            &state.config.conversation,
            bridge,
        ),
        replay_via_profile: crate::replay::via_profile(
            &state.config.replay,
            &state.config.conversation,
            bridge,
        ),
        speech_hold: Some(crate::contract::SpeechHold {
            level_dbfs: state.config.conversation.speech_hold_dbfs,
            cap_ms: state
                .config
                .conversation
                .speech_hold_cap_seconds
                .saturating_mul(1000),
        }),
        transcript_records_supported: true,
        self_author_id: state.chat.self_author_id(),
        owner_author_id: state.chat.owner_author_id(),
        owner_author_ids: crate::own_read::owner_ids(&state.config),
        coding_agent_ids: default_provider
            .map(|provider| provider.coding_agent_user_ids.clone())
            .unwrap_or_default(),
        coding_agents_named_only: default_provider
            .is_some_and(crate::config::ProviderConfig::coding_agents_named_only),
        providers,
        posting_identity: crate::posting::standing(&state).and_then(|standing| {
            // `unknown` (no owner account configured) is diagnostics' alone:
            // the page gets no posting field and shows no banner for it.
            (standing.relation != crate::posting::Relation::Unknown).then(|| {
                crate::contract::PostingIdentity {
                    username: standing.username.clone(),
                    account_id: standing.id,
                    standing: standing.relation.as_str().to_owned(),
                }
            })
        }),
        summaries_unavailable: state.summarizer.unavailable_reason(),
        summarizer_warning: crate::diagnostics::summarizer_health(&state).headline,
        // `#528 thread-card-markdown-and-cap`: only where a summary can come for this caller: a
        // summariser that works, and the write scope, the only one whose reads queue a naming.
        thread_names_supported: scope >= Scope::Write
            && state.summarizer.names_threads()
            && state.summarizer.unavailable_reason().is_none(),
        // `catchup-side-agent`: whether a side agent was built at all, so the page can draw
        // Discuss disabled on a deployment whose summaries come through its ElevenLabs agent
        // instead of offering a button whose every click refuses.
        discuss_available: state.catchup_summarizer.is_some(),
        // `#2156 vibe-talk-wtf-glossary-lookup`: on whenever a side agent exists.
        glossary_available: state.catchup_summarizer.is_some(),
        token_scope: scope.into(),
        // `#2060` Part B: the owner's rules, prompt and prefix stay off
        // the test credential's boot answer, as their own routes refuse it.
        noise_rules: if scope == Scope::TestRead {
            None
        } else {
            noise_rules_view(&state).await
        },
        voice_settings: if scope == Scope::TestRead {
            None
        } else {
            Some(crate::send_approval::view(&state).await)
        },
        voice_prompt: if scope == Scope::TestRead {
            None
        } else {
            Some(crate::voice_prompt::view(&state).await)
        },
        voice_post_prefix: if scope == Scope::TestRead {
            None
        } else {
            Some(crate::post_prefix::view(&state).await)
        },
        message_cache,
        client_settings_supported: true,
        // `#3453`/`#3468`: true now, and no earlier slice could say it.
        // `#3470` made the raw surfaces honour the flag, `#3467` kept the
        // derived ones clear, and `#3468` closed search, the agent tools,
        // the CLI and recap, so the claim finally covers every door rather
        // than the ones that happened to land first. There's no store
        // check beside it on purpose: an unavailable store classifies from
        // the title alone and re-derives surfacing from the held replies,
        // so this is true with a store configured and true without one.
        system_messages_supported: true,
    }))
}

/// `GET /api/v1/voice-post-prefix` — the tag this server puts before every message the voice agent
/// posts. `#303 voice-post-prefix`.
///
/// READ scope: it is in every post the agent makes, which any reader of the channel sees, and it
/// rides on client-config. `no-store`, because it changes when the owner saves.
pub async fn voice_post_prefix(
    State(state): State<AppState>,
    _scope: ReadScope,
) -> Result<Response, ApiError> {
    Ok(no_store(Json(crate::post_prefix::view(&state).await)))
}

/// The owner's tag for what the voice agent posts, from Settings.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VoicePostPrefixRequest {
    /// The tag, exactly as typed. Empty turns tagging off; it is not "go back to the default",
    /// which is `DELETE`.
    pub prefix: String,
}

/// `PUT /api/v1/voice-post-prefix` — save the owner's tag. `#303 voice-post-prefix`.
///
/// WRITE scope, and — as with [`set_voice_settings`] — **the scope is not what keeps the voice
/// agent out**: no tool reaches this route, so a model cannot take its own tag off. An empty tag is
/// saved as such and turns tagging off. 413 `too_large` over the limit, 503
/// `storage_not_configured` with no store.
pub async fn set_voice_post_prefix(
    State(state): State<AppState>,
    _scope: WriteScope,
    Json(request): Json<VoicePostPrefixRequest>,
) -> Result<Response, ApiError> {
    let shown = crate::post_prefix::set(&state, Some(&request.prefix)).await?;
    Ok(no_store(Json(shown)))
}

/// `DELETE /api/v1/voice-post-prefix` — forget the owner's tag, so the shipped default is used
/// again: Settings' "Reset to default". `#303 voice-post-prefix`. Idempotent; WRITE scope, and no
/// tool, for [`set_voice_post_prefix`]'s reason.
pub async fn reset_voice_post_prefix(
    State(state): State<AppState>,
    _scope: WriteScope,
) -> Result<Response, ApiError> {
    let shown = crate::post_prefix::set(&state, None).await?;
    Ok(no_store(Json(shown)))
}

/// `GET /api/v1/voice-prompt` — the owner's additional instructions and his edited system prompt.
/// `#272 voice-agent-instructions`.
///
/// READ scope, because the prompt they are assembled into is served at read scope too, and it
/// rides on client-config. `no-store`, because it changes when he saves.
pub async fn voice_prompt(
    State(state): State<AppState>,
    _scope: ReadScope,
) -> Result<Response, ApiError> {
    Ok(no_store(Json(crate::voice_prompt::view(&state).await)))
}

/// The largest `PUT /api/v1/voice-prompt` body accepted: both texts at their limits, four bytes a
/// character at worst, escaped, with room for the field names.
pub const VOICE_PROMPT_BODY_BYTES: usize = 8
    * (crate::voice_agent::MAX_INSTRUCTIONS_CHARS + crate::voice_agent::MAX_SYSTEM_PROMPT_CHARS)
    + 1_024;

/// A save from Settings' Instructions editor. Each field absent keeps that text as it is.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VoicePromptRequest {
    /// The additional instructions; empty removes them.
    #[serde(default)]
    pub instructions: Option<String>,
    /// The base prompt; empty, or the shipped prompt itself, restores the shipped one.
    #[serde(default)]
    pub system_prompt: Option<String>,
}

/// `PUT /api/v1/voice-prompt` — save the owner's instructions, his system prompt, or both.
/// `#272 voice-agent-instructions`.
///
/// WRITE scope, and — as with [`set_voice_settings`] — **the scope is not what keeps the voice
/// agent out**: no tool reaches this route. Neither text can change what the agent may do; that
/// section is chosen from the token and the send setting when the prompt is assembled. 413
/// `too_large` for a text over its limit, 503 `storage_not_configured` with no store.
pub async fn set_voice_prompt(
    State(state): State<AppState>,
    _scope: WriteScope,
    Json(request): Json<VoicePromptRequest>,
) -> Result<Response, ApiError> {
    if request.instructions.is_none() && request.system_prompt.is_none() {
        return Err(ApiError::bad_request(
            "send `instructions`, `system_prompt`, or both; an empty request would report success \
             for having changed nothing",
        ));
    }
    let settings = crate::voice_prompt::set(
        &state,
        crate::voice_prompt::Change {
            instructions: request.instructions,
            system_prompt: request.system_prompt,
        },
    )
    .await?;
    Ok(no_store(Json(settings)))
}

/// `GET /api/v1/voice-settings` — whether the voice agent asks before it sends.
/// `#264 voice-send-approval`.
///
/// READ scope: it says how the voice agent behaves, which a reader may know, and it rides on
/// client-config too. `no-store`, because it changes when the owner flips it.
pub async fn voice_settings(
    State(state): State<AppState>,
    _scope: ReadScope,
) -> Result<Response, ApiError> {
    Ok(no_store(Json(crate::send_approval::view(&state).await)))
}

/// The owner's answer to "Ask me before the voice agent sends".
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VoiceSettingsRequest {
    /// True: `post_reply` proposes and the owner confirms. False: it posts at once.
    pub ask_before_send: bool,
}

/// `PUT /api/v1/voice-settings` — turn the voice agent's confirmation on or off.
/// `#264 voice-send-approval`.
///
/// WRITE scope, and — as with [`set_noise_rules`] — **the scope is not what keeps the voice agent
/// out**: a hosted agent is routinely given the write token for `post_reply`. What keeps a model
/// from turning its own confirmation off is that NO TOOL reaches this route —
/// [`crate::mcp::tool_manifest`] offers none and [`crate::mcp::protocol::dispatch`] refuses any name
/// it cannot find there. Settings is the only caller. With no store configured it answers 503
/// `storage_not_configured`, and the server keeps asking.
pub async fn set_voice_settings(
    State(state): State<AppState>,
    _scope: WriteScope,
    Json(request): Json<VoiceSettingsRequest>,
) -> Result<Response, ApiError> {
    let settings = crate::send_approval::set(&state, request.ask_before_send).await?;
    Ok(no_store(Json(settings)))
}

/// `GET /api/v1/client-settings` — the owner's synced settings as the server holds
/// them. `#457 settings-server-side`.
///
/// READ scope, as with [`voice_settings`]: what a page needs to draw itself the way
/// its owner left it on another device. With no store configured it answers 503
/// `storage_not_configured` rather than an empty document, so the page keeps its
/// local values and says why they are not syncing instead of seeding into nothing.
pub async fn client_settings(
    State(state): State<AppState>,
    _scope: ReadScope,
) -> Result<Response, ApiError> {
    let settings = state.store.client_settings().await?;
    Ok(no_store(Json(crate::contract::ClientSettings { settings })))
}

/// One page's synced-settings write. `#457 settings-server-side`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClientSettingsRequest {
    /// Choices to store, replacing what the server holds per key; a null value
    /// forgets the key, back to its shipped default.
    #[serde(default)]
    pub set: Vec<crate::client_settings::SyncedSetting>,
    /// This device's local values offered only where the server holds none: the
    /// one-time migration, first writer wins.
    #[serde(default)]
    pub seed: Vec<crate::client_settings::SyncedSetting>,
}

/// `PUT /api/v1/client-settings` — store the owner's synced settings.
/// `#457 settings-server-side`.
///
/// WRITE scope, and — as with [`set_voice_settings`] — NO TOOL reaches it: how the
/// owner's messages are marked and shown is his to set, and a model that could
/// change it could hide messages from the person it reports to. `updated_ms` in the
/// request is ignored: the server stamps the write with its own clock, which is
/// what makes per-key last-writer-wins a statement about one clock rather than
/// about whichever device's clock runs fast. The answer is the whole document as
/// now stored — what a seeding page needs to learn which of its seeds another
/// device beat it to — and the changed entries go out on both live streams so
/// other open pages converge without a reload.
pub async fn set_client_settings(
    State(state): State<AppState>,
    _scope: WriteScope,
    Json(request): Json<ClientSettingsRequest>,
) -> Result<Response, ApiError> {
    let set: Vec<(String, Option<String>)> = request
        .set
        .into_iter()
        .map(|entry| (entry.key, entry.value))
        .collect();
    let seed: Vec<(String, Option<String>)> = request
        .seed
        .into_iter()
        .map(|entry| (entry.key, entry.value))
        .collect();
    crate::client_settings::validate(&set)
        .map_err(|refusal| ApiError::bad_request(refusal.to_string()))?;
    crate::client_settings::validate(&seed)
        .map_err(|refusal| ApiError::bad_request(refusal.to_string()))?;
    if set
        .iter()
        .any(|(key, _)| seed.iter().any(|(other, _)| other == key))
    {
        return Err(ApiError::bad_request(
            "a key cannot be both set and seeded in one write",
        ));
    }
    // A seed with no value seeds nothing; only held values cross.
    let seed: Vec<(String, String)> = seed
        .into_iter()
        .filter_map(|(k, v)| v.map(|v| (k, v)))
        .collect();
    let (settings, changed) = state.store.apply_client_settings(&set, &seed).await?;
    // `#522 thread-card-max-lines`: the one synced setting the server itself acts on.
    state.thread_names.note_settings(&changed);
    // `#536 mark-own-messages-read`: whether, and whose, own messages are read is read afresh.
    state.own_read.forget();
    state.live.publish_settings(changed);
    Ok(no_store(Json(crate::contract::ClientSettings { settings })))
}

/// `GET /api/v1/channels/{channel_id}/drafts` — the channel's synced composer
/// drafts. `#1840 vibe-talk-draft-sync-across-devices`.
///
/// WRITE scope, reads included: a draft is the owner's unsent words, not
/// channel content, so a read token gets 403 and no MCP tool reaches this.
pub async fn composer_drafts(
    State(state): State<AppState>,
    _scope: WriteScope,
    Path(channel_id): Path<String>,
) -> Result<Response, ApiError> {
    let channel = crate::model::ChannelId(channel_id);
    let drafts = state.store.composer_drafts(&channel).await?;
    Ok(no_store(Json(crate::contract::ComposerDrafts { drafts })))
}

/// `PUT /api/v1/channels/{channel_id}/drafts` — store one scope's draft.
/// `#1840`. WRITE scope, no MCP tool: the words are the owner's, unsent.
/// An empty text clears the scope. The answer names what was replaced when
/// it held different words, so the page can say whose edit it replaced.
pub async fn put_composer_draft(
    State(state): State<AppState>,
    _scope: WriteScope,
    Path(channel_id): Path<String>,
    Json(request): Json<crate::contract::PutComposerDraftRequest>,
) -> Result<Response, ApiError> {
    if request.text.len() > crate::store::sqlite::MAX_DRAFT_BYTES {
        return Err(ApiError::bad_request("that draft is too long to sync"));
    }
    // `#2859`: the picks are bounded like the words — a draft is one message being written,
    // not a directory, and a pick's name is one line the box can show.
    if request.mentions.len() > crate::store::sqlite::MAX_DRAFT_MENTIONS {
        return Err(ApiError::bad_request(
            "that draft mentions too many people to sync",
        ));
    }
    for mention in &request.mentions {
        if mention.id.is_empty()
            || mention.id.chars().count() > crate::store::sqlite::MAX_DRAFT_MENTION_ID_CHARS
            || mention
                .id
                .chars()
                .any(|ch| ch.is_whitespace() || ch.is_control())
        {
            return Err(ApiError::bad_request("a mentioned person has no usable id"));
        }
        if mention.name.trim().is_empty()
            || mention.name.chars().count() > crate::store::sqlite::MAX_DRAFT_MENTION_NAME_CHARS
            || mention.name.chars().any(|ch| ch == '\n' || ch == '\r')
        {
            return Err(ApiError::bad_request(
                "a mentioned person has no usable name",
            ));
        }
    }
    if request.device_id.trim().is_empty() || request.device_id.len() > 128 {
        return Err(ApiError::bad_request("a device id is required"));
    }
    if request.device_label.len() > 128 {
        return Err(ApiError::bad_request("that device label is too long"));
    }
    let channel = crate::model::ChannelId(channel_id);
    let thread = request.thread_id.unwrap_or_default();
    let (draft, replaced) = state
        .store
        .put_composer_draft(
            &channel,
            &thread,
            request.scope,
            &request.text,
            &request.mentions,
            &request.device_id,
            &request.device_label,
        )
        .await?;
    Ok(no_store(Json(crate::contract::PutComposerDraftResponse {
        draft,
        replaced,
    })))
}

/// `DELETE /api/v1/channels/{channel_id}/drafts` — forget one scope's draft.
/// `#1840`. WRITE scope. Idempotent: sending or discarding twice is fine.
/// The scope rides in the query, as the bookmark's revision does: a DELETE
/// with a body is a request some stacks never read whole.
pub async fn delete_composer_draft(
    State(state): State<AppState>,
    _scope: WriteScope,
    Path(channel_id): Path<String>,
    Query(request): Query<crate::contract::DeleteComposerDraftRequest>,
) -> Result<Response, ApiError> {
    let channel = crate::model::ChannelId(channel_id);
    let thread = request.thread_id.unwrap_or_default();
    state
        .store
        .delete_composer_draft(&channel, &thread, request.scope)
        .await?;
    Ok(no_store(Json(serde_json::json!({ "deleted": true }))))
}

/// The noise rules for client-config, or `None` when a configured store cannot say what they are.
///
/// Absent rather than an error: client-config is what signs the page in, and a store fault must
/// not lock the owner out of a page that can still read every channel. The editor hides itself
/// instead of showing a list that may not be the one in force.
async fn noise_rules_view(state: &AppState) -> Option<crate::contract::NoiseRules> {
    match ops::noise_rules(state).await {
        Ok(rules) => Some(crate::contract::NoiseRules {
            rules,
            matching: crate::noise::MATCHING_RULE,
        }),
        Err(error) => {
            tracing::warn!(%error, "could not read the noise rules for client-config");
            None
        }
    }
}

/// A replacement list of noise rules. `#196 auto-read-noise`.
#[derive(Debug, Deserialize)]
pub struct NoiseRulesRequest {
    /// Every rule, in order. The whole list: what is not here is removed. Validated by
    /// [`crate::noise::validate_rules`]; empty is allowed and turns the owner's rules off, leaving the
    /// built-in bridge warnings in force (`#3401 bridge-warnings-auto-read`).
    pub rules: Vec<String>,
}

/// `PUT /api/v1/noise-rules` — replace the rules that decide what is read automatically.
///
/// WRITE scope, because the list outlives the process and every device reads it back. And, as
/// with [`set_alias`], **the scope is not what keeps the voice agent out**: a hosted agent is
/// routinely given the write token for `post_reply`. What keeps a model from hiding messages from
/// the owner it reports to is that NO TOOL edits this list — [`crate::mcp::tool_manifest`] offers
/// none and [`crate::mcp::protocol::dispatch`] refuses any name it cannot find there.
///
/// Reading the list needs no route of its own: it rides on client-config.
pub async fn set_noise_rules(
    State(state): State<AppState>,
    _scope: WriteScope,
    Json(request): Json<NoiseRulesRequest>,
) -> Result<Response, ApiError> {
    let rules = ops::set_noise_rules(&state, &request.rules).await?;
    Ok(no_store(Json(crate::contract::NoiseRules {
        rules,
        matching: crate::noise::MATCHING_RULE,
    })))
}

/// Messages the owner says are not noise. `#196 auto-read-noise`.
#[derive(Debug, Deserialize)]
pub struct NotNoiseRequest {
    /// The ids, as the page was served them. At most one page's worth.
    pub messages: Vec<String>,
}

/// `POST /api/v1/channels/{channel_id}/not-noise` — rescue a message a rule caught by mistake.
///
/// WRITE scope, like every durable write. Recorded per message rather than by editing the rules,
/// because a false positive is ONE message: the rule is still right about the other nine, and the
/// owner should not have to weaken it to see the tenth. There is no MCP tool for this either.
pub async fn not_noise(
    State(state): State<AppState>,
    _scope: WriteScope,
    Path(channel_id): Path<String>,
    Json(request): Json<NotNoiseRequest>,
) -> Result<Response, ApiError> {
    if request.messages.is_empty() {
        return Err(ApiError::bad_request(
            "send the `messages` that are not noise; an empty request would report success for \
             having done nothing",
        ));
    }
    let wanted: Vec<MessageId> = request.messages.into_iter().map(MessageId).collect();
    Ok(answered(
        ops::exempt_from_noise(&state, &channel_id, &wanted).await?,
    ))
}

/// How changes reach the live stream for a provider polled every `poll_seconds`.
///
/// Native Discord uses the Gateway first. Other providers with a poller report polling.
fn live_delivery(state: &AppState, key: Option<&str>, poll_seconds: u64) -> LiveDelivery {
    if key.is_some_and(|key| state.providers.uses_discord_gateway(key)) {
        LiveDelivery::Push
    } else if poll_seconds > 0 {
        LiveDelivery::Poll
    } else if state.config.ingest.enabled() {
        LiveDelivery::Push
    } else {
        LiveDelivery::Off
    }
}

/// `GET /api/v1/diagnostics` — re-run every configuration check and say what is wrong.
///
/// Four decisions about this route, each of which could plausibly have gone the other way.
///
/// **READ scope.** It reports configuration health and mints nothing, spends nothing, and writes
/// nothing durable — the storage check takes the write lock and rolls it back precisely so that
/// this stays true for a read-scope caller. What it *does* is name settings and vendor accounts,
/// which is why it is authenticated at all rather than sitting beside `/healthz`.
///
/// **It always answers 200.** The report IS the answer. Returning 503 when a check fails would
/// make the interesting case — six red rows, each with a remedy — arrive at a client as an error
/// with a body it may not even read, and would make this route unusable as the thing you call
/// precisely *because* something is broken.
///
/// **No credential can appear in it.** Every string goes through the deployment's whole secret
/// list on the way out; see [`crate::diagnostics::redacted`]. A test asserts it against a vendor
/// that quotes the key back in its own error body, which is a thing vendors do.
///
/// **`no-store`.** It names accounts, agent ids and file paths, and it is a point-in-time answer;
/// neither a proxy nor a browser should keep it.
pub async fn diagnostics(
    State(state): State<AppState>,
    _scope: ReadScope,
) -> Result<Response, ApiError> {
    let report = crate::diagnostics::run(&state).await;
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(report)).into_response())
}

/// `GET /api/v1/signed-url` — mint a short-lived signed conversation URL for the voice agent.
///
/// Two things about this route are deliberate.
///
/// **It requires the WRITE scope**, even though it reads nothing. What it hands back is a working
/// conversation with the agent, and that agent is configured with a credential of its own: if it
/// holds the write token, then anyone holding a signed URL can ask it to post in the owner's name.
/// The gate on this route therefore has to be at least as strong as the strongest thing the
/// conversation can do. An unauthenticated version of this route would be strictly worse than the
/// public `talk-to` link that enabling authentication just closed.
///
/// **The answer is `no-store`.** The minted URL is itself a bearer credential for the next fifteen
/// minutes; it must not sit in a proxy or a browser cache.
pub async fn signed_url(
    State(state): State<AppState>,
    _scope: WriteScope,
) -> Result<Response, ApiError> {
    let minted: SignedUrl = state
        .elevenlabs
        .signed_url(&state.config.elevenlabs)
        .await?;
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(minted)).into_response())
}

/// The voices the selected read-aloud provider offers, for the Settings picker.
#[derive(Debug, serde::Serialize)]
pub struct ReadAloudVoicesResponse {
    /// Stable provider identifier, as `client-config` reports it.
    pub backend: &'static str,
    /// Every voice the reader may choose, in the provider's order.
    pub voices: Vec<crate::speech::VoiceInfo>,
    /// Whether the voice used when the reader chooses none is among them; absent where that cannot
    /// be told. `#693 voice-settings-validation`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default: Option<crate::speech::DefaultVoice>,
}

/// `GET /api/v1/read-aloud/voices` — the Settings voice picker's list.
///
/// Read scope: a list of public catalogue names, no credentials. A
/// provider with no catalogue answers an empty list under its own name,
/// which the page reads as "no picker for this backend". A provider that
/// cannot list (a refused Wit.ai token) fails loudly through the shared
/// speech mapping, so the picker says why instead of opening empty.
/// `#552 wit-tts-provider`.
pub async fn read_aloud_voices(
    State(state): State<AppState>,
    _scope: ReadScope,
) -> Result<Json<ReadAloudVoicesResponse>, ApiError> {
    let listed = state.speech.catalogue().await?;
    Ok(Json(ReadAloudVoicesResponse {
        backend: state.speech.describe().backend,
        voices: listed.voices,
        default: listed.default,
    }))
}

/// `GET /api/v1/voice-session` — open a session through the configured voice provider.
///
/// Like the compatibility signed-URL endpoint, this requires WRITE scope because a conversation
/// may hold tools with that authority. The descriptor is never cached: some providers return a
/// short-lived bearer URL, and a generic route must honor the strictest provider it can select.
///
/// A session also starts reading every listed channel, in the background. `#210
/// voice-catchup-speed`: the agent's first question comes after its greeting, five to six seconds
/// later, and its catch-up is answered from those reads instead of waiting for them. Single-flight
/// and skipped for a channel read recently enough, so a burst of call starts adds no reads.
pub async fn voice_session(
    State(state): State<AppState>,
    _scope: WriteScope,
) -> Result<Response, ApiError> {
    // `#272 voice-agent-instructions`. Beside the mint rather than after it: asking a hosted agent
    // whether it takes a prompt override is a round trip of its own, and the call is waiting.
    let (session, agent_prompt) = tokio::join!(
        state.conversation.open_session(),
        crate::voice_prompt::for_session(&state)
    );
    let mut session: VoiceSession = session?;
    session.agent_prompt = agent_prompt;
    // `#1303 voice-transcript-share`. Every call gets a server-minted conversation id,
    // beside the relay ticket this same call mints below: a backend that names no
    // conversation (the relayed `vibe-talk-v1` bridge) must still have every turn filed
    // under one stable id, on every device.
    session.conversation_id = Some(crate::conversation::mint_conversation_id());
    // `#553 voice-ws-relay-auth`. A relayed bridge is opened through this server, on a ticket that
    // stands in for the bearer token a browser cannot put on a WebSocket.
    if session.protocol == "vibe-talk-v1" && state.config.conversation.relay_upstream.is_some() {
        // `voice-full-context-restore`. Opted in, one grant bound to the id minted above —
        // a reconnect is a new session with a new id, so its tools journal under the call
        // that asked, and the recap it was armed from already read the earlier one. The
        // plaintext goes only into the ticket record, never this answer.
        let journal = (state.config.replay.enabled && state.config.replay.tool_results)
            .then(|| {
                session
                    .conversation_id
                    .as_deref()
                    .and_then(|id| ConversationId::parse(id).ok())
                    .map(|id| state.tool_journal.mint(id))
            })
            .flatten();
        session.websocket_url = super::voice_socket::page_url(
            state.config.conversation.websocket_url.as_deref(),
            &state.voice_tickets.mint_with_journal(journal),
        );
    }
    let warming = crate::recent::warm(&state);
    tracing::info!(
        channels = warming,
        "voice session opened; reading channels ahead of the agent"
    );
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(session)).into_response())
}

/// How many voice sockets this server is relaying now. `voice-reconnect-intro`.
#[derive(Debug, Serialize)]
pub struct VoiceRelaysResponse {
    /// Sockets being relayed at this moment.
    pub open: usize,
    /// The most relayed at once.
    pub max: usize,
}

/// `GET /api/v1/voice-relays` — how many relayed voice sockets are open, of how many allowed.
///
/// READ scope and counts only: no caller, ticket or upstream is named, so it says whether a
/// restart would cut a call off and nothing about whose. `no-store`, being a point-in-time
/// answer a drain check polls.
pub async fn voice_relays(_scope: ReadScope) -> Response {
    no_store(Json(VoiceRelaysResponse {
        open: super::voice_socket::open_relays(),
        max: super::voice_socket::MAX_RELAYS,
    }))
}

/// `GET /api/v1/voice-agent` — the versioned system prompt and what this caller's agent can do.
///
/// Provider-neutral on purpose: a hosted agent's operator reads the same prompt the QUICKSTART
/// points at, and a deployment-managed bridge fetches it here so the instructions it opens a
/// session with are the reviewed ones rather than a private copy. The tool list is filtered by the
/// same rules as the MCP endpoint's `tools/list`, so the two cannot disagree.
pub async fn voice_agent(
    State(state): State<AppState>,
    ReadScope(scope): ReadScope,
) -> Result<Response, ApiError> {
    // One read of the setting for both, so the prompt and `post_reply`'s confirmation flag cannot
    // straddle a change made between two reads. `#264 voice-send-approval`.
    let approval = crate::send_approval::current(&state).await;
    let manifest = crate::mcp::tool_manifest_with_services(
        &ops::channels(&state).await,
        &state.providers.service_names(),
        approval,
    );
    // `#272 voice-agent-instructions`: the owner's words go into the prompt here, which is how a
    // bridge that fetches this as each call opens carries them.
    let owner = crate::voice_prompt::current(&state).await;
    let mut profile = crate::voice_agent::profile(
        &manifest,
        scope,
        state.chat.provider_name(),
        state.config.timezone.name(),
        approval,
        &owner,
    );
    // `#512 voice-recap-private-stack`. A recap the page armed for the session the bridge is opening
    // goes into its prompt, once: only to the write token, which may read a transcript, and never
    // into the fetch owed to a session this server opened itself (its hello, read-aloud), which
    // nobody talks to. Every write-scope fetch is counted against those, recap or none.
    if scope >= Scope::Write {
        let now = std::time::Instant::now();
        let owed = state.voice_bridge.own_sessions().take_fetch(now);
        if let Some(recap) = state.voice_recap.serve(now, owed) {
            let variant =
                crate::voice_agent::Variant::for_caller(profile.write_available, approval);
            profile.prompt = crate::voice_agent::prompt_with_recap(variant, &owner, Some(&recap));
            // `voice-reconnect-intro`. Only the profile the record was served into says so:
            // the hello, read-aloud and a read token keep the fresh greeting `profile` built.
            profile.greeting = crate::voice_agent::recap_greeting(&recap);
        }
    }
    Ok(no_store(Json(profile)))
}

/// The body of `POST /api/v1/voice-recap`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArmRecapRequest {
    /// The conversation the new session is to be caught up on.
    pub conversation_id: String,
    /// Why it is being caught up: `resume` or `reconnect`. `voice-reconnect-intro`; absent is
    /// `resume`, and anything else is refused rather than read as either.
    #[serde(default)]
    pub reason: crate::voice_recap::RecapReason,
}

/// What `POST /api/v1/voice-recap` armed, described as the replay route describes a record, minus
/// the record itself: the page draws the counts, and never needs the words.
#[derive(Debug, Serialize)]
pub struct ArmRecapResponse {
    /// The recap's number, for `GET` and `DELETE /api/v1/voice-recap/{id}`; absent when nothing was
    /// armed because the record holds no line.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<u64>,
    /// Whether a recap is now armed for the bridge's next profile fetch.
    pub armed: bool,
    /// How many lines it holds.
    pub included: usize,
    /// How many older lines did not fit the budget.
    pub dropped: usize,
    /// Whether the budget, rather than the transcript running out, is what stopped it.
    pub truncated: bool,
    /// Words of the lines it holds.
    pub words: usize,
    /// How many calls its lines come from. `#649 voice-agent-tools`: see
    /// [`crate::replay::recent_turns`].
    pub conversations: usize,
    /// How long it waits for a fetch, in seconds.
    pub expires_in_seconds: u64,
}

/// What became of one recap: the answer to `GET` and `DELETE /api/v1/voice-recap/{id}`.
#[derive(Debug, Serialize)]
pub struct RecapStateResponse {
    /// Which recap.
    pub id: u64,
    /// `armed`, `served`, `withdrawn`, `expired` or `unknown`.
    pub state: crate::voice_recap::RecapState,
}

/// `POST /api/v1/voice-recap` — arm a recap of a conversation for the bridge's next profile fetch.
/// `#512 voice-recap-private-stack`; see [`crate::voice_recap`].
///
/// WRITE scope, like the replay route, because it renders the transcript. Refused with 409 unless
/// this server hands recaps over that way at all ([`crate::replay::via_profile`]): replay on, the
/// websocket backend, and a bridge the operator says fetches the profile. Built with the replay
/// route's own budget, fence and neutralizing; a record with no line in it arms nothing and says
/// how many lines did not fit, as the replay route does.
pub async fn arm_voice_recap(
    State(state): State<AppState>,
    _scope: WriteScope,
    Json(request): Json<ArmRecapRequest>,
) -> Result<Response, ApiError> {
    let id = ConversationId::parse(&request.conversation_id)?;
    let bridge = state.voice_bridge.replay_support();
    if !crate::replay::via_profile(&state.config.replay, &state.config.conversation, bridge) {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "recap_unavailable",
            "this server does not hand a recap over in the voice-agent profile: it needs \
             replay.enabled and replay.bridge_fetches_profile, the websocket backend, and a bridge \
             that has not said it takes the replay frame",
        ));
    }
    let (turns, conversations, ids) =
        crate::replay::recent_turns_and_ids(state.store.as_ref(), &id, &state.config.replay.policy)
            .await?;
    let built = crate::replay::build(&turns, &state.config.replay.policy);
    // `voice-full-context-restore`, profile route only. A journal that cannot be read
    // restores the transcript alone rather than failing the call's recap.
    let tools = if state.config.replay.tool_results && built.included > 0 {
        let mut entries = Vec::new();
        for id in &ids {
            entries.extend(state.store.tool_journal(id).await.unwrap_or_default());
        }
        entries.sort_by_key(|entry| entry.at_ms);
        crate::replay::tool_block(&entries, state.config.replay.tool_max_chars)
    } else {
        crate::replay::ToolBlock::default()
    };
    // A session this server is opening itself (its hello, read-aloud) is owed the next fetch; armed
    // after it has started, the call's own fetch is the one that finds the recap. Bounded: a bridge
    // slow to start one of those delays a call's start by this much at most.
    let own = state.voice_bridge.own_sessions();
    for _ in 0..ARM_WAITS_FOR_OWN_SESSION {
        if !own.opening() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    let armed =
        state
            .voice_recap
            .arm_with_tools(&built, &tools, request.reason, std::time::Instant::now());
    Ok(no_store(Json(ArmRecapResponse {
        id: armed,
        armed: armed.is_some(),
        included: built.included,
        dropped: built.dropped,
        truncated: built.truncated,
        words: built.words,
        conversations: if built.included > 0 { conversations } else { 0 },
        expires_in_seconds: crate::voice_recap::RECAP_TTL.as_secs(),
    })))
}

/// How many tenths of a second arming waits for a session this server is opening itself.
const ARM_WAITS_FOR_OWN_SESSION: u32 = 50;

/// `DELETE /api/v1/voice-recap` — withdraw whatever recap is armed. `#512
/// voice-recap-private-stack`: a page starting a call it hands no recap says so first, so a recap
/// armed by an earlier page — one a reload cut off before it could take it back — is not handed to
/// this call unasked.
pub async fn withdraw_any_voice_recap(
    State(state): State<AppState>,
    _scope: WriteScope,
) -> Result<Response, ApiError> {
    state.voice_recap.withdraw_any(std::time::Instant::now());
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// `GET /api/v1/voice-recap/{id}` — what became of a recap. `#512 voice-recap-private-stack`.
pub async fn voice_recap_state(
    State(state): State<AppState>,
    _scope: WriteScope,
    Path(id): Path<u64>,
) -> Result<Response, ApiError> {
    let now = std::time::Instant::now();
    Ok(no_store(Json(RecapStateResponse {
        id,
        state: state.voice_recap.state(id, now),
    })))
}

/// `DELETE /api/v1/voice-recap/{id}` — withdraw a recap no fetch has taken, and say what it came
/// to: `served` when one already did, so the page's last word on it cannot race the bridge.
/// `#512 voice-recap-private-stack`.
pub async fn withdraw_voice_recap(
    State(state): State<AppState>,
    _scope: WriteScope,
    Path(id): Path<u64>,
) -> Result<Response, ApiError> {
    let now = std::time::Instant::now();
    Ok(no_store(Json(RecapStateResponse {
        id,
        state: state.voice_recap.withdraw(id, now),
    })))
}

/// `POST /api/v1/voice-timing` — record one call's startup phases.
///
/// The body is a closed set of phase offsets (see [`crate::voice_agent::StartupTiming`]); an
/// unknown field is refused, so nothing a person said can reach the log through it. It is logged
/// and not stored: the point is to read the dominant delay off a live deployment, and a durable
/// record would be one more thing to retain and purge.
pub async fn voice_timing(
    _scope: WriteScope,
    body: axum::body::Bytes,
) -> Result<Response, ApiError> {
    let timing: crate::voice_agent::StartupTiming =
        serde_json::from_slice(&body).map_err(|_| {
            ApiError::new(
                StatusCode::BAD_REQUEST,
                "invalid_timing",
                "expected a startup timing record with only the documented phase fields",
            )
        })?;
    timing
        .validate()
        .map_err(|detail| ApiError::new(StatusCode::BAD_REQUEST, "invalid_timing", detail))?;
    tracing::info!("voice_startup {}", timing.log_fields());
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// The body of `POST /api/v1/pair`. Every field is optional, so `{}` mints a default code.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PairRequest {
    /// How long the code lives, in seconds: 1 to 600, default 300.
    #[serde(default)]
    pub ttl_seconds: Option<u64>,
}

/// What `POST /api/v1/pair` answers: the code, once, and when it stops working.
#[derive(Debug, Serialize, Deserialize)]
pub struct PairResponse {
    /// The single-use code. The link is the page's address with `#pair=` and this appended.
    pub code: String,
    /// When the code expires, RFC 3339 in UTC.
    pub expires_at: String,
}

/// What `POST /api/v1/pair/redeem` answers to a live, unused code.
#[derive(Debug, Serialize, Deserialize)]
pub struct PairRedeemResponse {
    /// The write token, which the page stores as its sign-in form would.
    pub token: String,
}

/// The largest redeem body read. A code is 43 characters; anything this size is not a redemption.
pub const PAIR_REDEEM_BODY_BYTES: usize = 1024;

/// `POST /api/v1/pair` — mint a single-use pairing code. `#369 pairing-link`.
///
/// WRITE scope, because the code redeems for the write token: a read-scope caller minting one
/// would be a way to turn the read token into the write token. See [`crate::pairing`].
pub async fn mint_pairing(
    State(state): State<AppState>,
    _scope: WriteScope,
    Json(request): Json<PairRequest>,
) -> Result<Json<PairResponse>, ApiError> {
    let ttl = request.ttl_seconds.map(std::time::Duration::from_secs);
    let minted = state.pairing.mint(ttl).map_err(|error| match error {
        crate::pairing::MintError::BadTtl => {
            ApiError::new(StatusCode::BAD_REQUEST, "invalid_ttl", error.to_string())
        }
        crate::pairing::MintError::TooMany => ApiError::new(
            StatusCode::TOO_MANY_REQUESTS,
            "too_many_pairing_codes",
            error.to_string(),
        ),
    })?;
    Ok(Json(PairResponse {
        code: minted.code,
        expires_at: minted.expires_at.to_string(),
    }))
}

/// `POST /api/v1/pair/redeem` — trade a live pairing code for the write token, once.
/// `#369 pairing-link`.
///
/// No bearer token: the code in the body is the credential, and the bearer layer exempts this one
/// method on this one path. Every refusal is the SAME answer — a malformed body, an unknown code,
/// an expired one and a used one all get 410 — so the route says nothing about which codes exist,
/// and each counts against the client's failure limit, past which further failures get 429 (a live
/// code is still granted). The client is the connection's peer address; see
/// [`crate::pairing::Client`].
pub async fn redeem_pairing(State(state): State<AppState>, request: Request) -> Response {
    let peer = request
        .extensions()
        .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
        .map(|info| info.0.ip());
    let client = crate::pairing::Client::of(peer);
    #[derive(Deserialize)]
    struct Redeem {
        code: String,
    }
    let code = match axum::body::to_bytes(request.into_body(), PAIR_REDEEM_BODY_BYTES).await {
        Ok(body) => serde_json::from_slice::<Redeem>(&body)
            .map(|redeem| redeem.code)
            .unwrap_or_default(),
        Err(_) => String::new(),
    };
    match state.pairing.redeem(&code, client) {
        crate::pairing::Redeemed::Granted => {
            let mut response = Json(PairRedeemResponse {
                token: state.config.auth.write_token.expose().to_owned(),
            })
            .into_response();
            // Said here as well as by the access layer's rule for every `/api/` answer, because
            // this one carries the write token and must never depend on a rule elsewhere.
            response.headers_mut().insert(
                header::CACHE_CONTROL,
                axum::http::HeaderValue::from_static("no-store"),
            );
            response
        }
        crate::pairing::Redeemed::Refused => ApiError::new(
            StatusCode::GONE,
            "pairing_link_invalid",
            "this pairing link has expired or was already used; ask for a new one",
        )
        .into_response(),
        crate::pairing::Redeemed::Limited => {
            let mut response = ApiError::new(
                StatusCode::TOO_MANY_REQUESTS,
                "too_many_attempts",
                "too many failed pairing attempts from this address; wait a minute, then ask for a new link",
            )
            .into_response();
            response.headers_mut().insert(
                header::RETRY_AFTER,
                axum::http::HeaderValue::from_static("60"),
            );
            response
        }
    }
}

/// `POST /api/v1/voice-health` — the page's verdict that the voice service stopped answering.
///
/// The body is closed (see [`crate::voice_health::HealthReport`]): two closed enums, a flag and
/// integers, so an unknown field or value is a 400 and nothing free-form reaches the log. Logged
/// and not stored, like the timing record. The page sends each cause at most once per call; the
/// shared [`crate::voice_health::LogBudget`] is what bounds a page that does not.
pub async fn voice_health(
    State(state): State<AppState>,
    _scope: WriteScope,
    body: axum::body::Bytes,
) -> Result<Response, ApiError> {
    let report: crate::voice_health::HealthReport =
        serde_json::from_slice(&body).map_err(|_| {
            ApiError::new(
                StatusCode::BAD_REQUEST,
                "invalid_health",
                "expected a voice health record with only the documented fields and values",
            )
        })?;
    report
        .validate()
        .map_err(|detail| ApiError::new(StatusCode::BAD_REQUEST, "invalid_health", detail))?;
    let spend = state.voice_health_budget.spend();
    if spend == crate::voice_health::Spend::FirstRefusal {
        tracing::warn!(
            "voice_health_throttled max_lines={} window_s={}",
            crate::voice_health::MAX_LINES_PER_WINDOW,
            crate::voice_health::BUDGET_WINDOW.as_secs()
        );
    }
    if !spend.allowed() {
        return Err(ApiError::new(
            StatusCode::TOO_MANY_REQUESTS,
            "voice_health_throttled",
            "too many voice health records this minute; this one was not logged",
        ));
    }
    if report.is_recovery() {
        tracing::info!("voice_recovered {}", report.log_fields());
    } else if report.is_late_text() {
        // `#649 voice-agent-tools`. Its words did arrive, after the turn they belong to ended.
        tracing::info!("voice_text_late {}", report.log_fields());
    } else if report.is_missing_text() {
        // `#330 voice-long-turn-drop`. Heard, so not unresponsive: its words never arrived as text.
        tracing::warn!("voice_text_missing {}", report.log_fields());
    } else {
        tracing::warn!("voice_unresponsive {}", report.log_fields());
    }
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// What `POST /api/v1/voice-heard` takes. `#511 voice-explicit-send-only`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HeardRequest {
    /// The page's name for the user turn, stable while the turn grows.
    pub key: String,
    /// Everything the user has said in that turn so far.
    pub text: String,
}

/// `POST /api/v1/voice-heard` — the user's words in one turn of a call, as the voice page heard
/// them so far. `#511 voice-explicit-send-only`.
///
/// The server never sees a call's frames, and the voice agent's `post_reply` must quote an ask the
/// user really made, so the page says what it heard: each user turn's whole text as it grows,
/// never its own prompts' echoes. Held in memory for [`crate::send_intent::HEARD_WINDOW`] and
/// bounded; not stored, and not logged.
pub async fn voice_heard(
    State(state): State<AppState>,
    _scope: WriteScope,
    Json(request): Json<HeardRequest>,
) -> Result<Response, ApiError> {
    if request.key.trim().is_empty() {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "invalid_heard",
            "a heard turn needs a key",
        ));
    }
    state.send_intent.hear(&request.key, &request.text);
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// `POST /api/v1/voice-end` — how a call that opened ended, as the page saw it. `#268
/// voice-call-drops`.
///
/// Closed like the health record (see [`crate::voice_health::EndReport`]), logged and not stored,
/// one line per call: `voice_call_ended`, at info when the reader hung up and at warn when anything
/// else ended the call. Bounded by its own [`crate::voice_health::LogBudget`]. For every protocol the
/// page speaks, with the voice service's own close reason and what decides who ended the call
/// (`#330 voice-long-turn-drop`).
pub async fn voice_end(
    State(state): State<AppState>,
    _scope: WriteScope,
    body: axum::body::Bytes,
) -> Result<Response, ApiError> {
    let report: crate::voice_health::EndReport = serde_json::from_slice(&body).map_err(|_| {
        ApiError::new(
            StatusCode::BAD_REQUEST,
            "invalid_end",
            "expected a call-end record with only the documented fields and values",
        )
    })?;
    report
        .validate()
        .map_err(|detail| ApiError::new(StatusCode::BAD_REQUEST, "invalid_end", detail))?;
    let spend = state.voice_end_budget.spend();
    if spend == crate::voice_health::Spend::FirstRefusal {
        tracing::warn!(
            "voice_end_throttled max_lines={} window_s={}",
            crate::voice_health::MAX_LINES_PER_WINDOW,
            crate::voice_health::BUDGET_WINDOW.as_secs()
        );
    }
    if !spend.allowed() {
        return Err(ApiError::new(
            StatusCode::TOO_MANY_REQUESTS,
            "voice_end_throttled",
            "too many call-end records this minute; this one was not logged",
        ));
    }
    if report.by_the_reader() {
        tracing::info!("voice_call_ended {}", report.log_fields());
    } else {
        tracing::warn!("voice_call_ended {}", report.log_fields());
    }
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// The requesting browser's class for the client debug mode's log lines (`#2276`): family and
/// major version from the request's own `User-Agent`, never the string.
fn client_debug_ua(headers: &axum::http::HeaderMap) -> String {
    crate::client_debug::ua_class(
        headers
            .get(axum::http::header::USER_AGENT)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default(),
    )
}

/// `POST /api/v1/scroll-trace` — the last minute of the page's list scrolls, sent by the owner's
/// "Send scroll trace" after a jump he could not explain. `#1144 scrollback-typing-jump`.
///
/// Closed like the voice records (see [`crate::scroll_trace::TraceReport`]), logged and not
/// stored: one `scroll_trace` line for the report, then one `scroll_trace_entry` line per entry,
/// in the order they happened. Bounded by its own [`crate::voice_health::LogBudget`], spent once
/// per report however many lines its entries make. WRITE scope, like the voice records.
pub async fn scroll_trace(
    State(state): State<AppState>,
    _scope: WriteScope,
    headers: axum::http::HeaderMap,
    body: axum::body::Bytes,
) -> Result<Response, ApiError> {
    let report: crate::scroll_trace::TraceReport = serde_json::from_slice(&body).map_err(|_| {
        ApiError::new(
            StatusCode::BAD_REQUEST,
            "invalid_scroll_trace",
            "expected a scroll trace with only the documented fields and values",
        )
    })?;
    report
        .validate()
        .map_err(|detail| ApiError::new(StatusCode::BAD_REQUEST, "invalid_scroll_trace", detail))?;
    let spend = state.scroll_trace_budget.spend();
    if spend == crate::voice_health::Spend::FirstRefusal {
        tracing::warn!(
            "scroll_trace_throttled max_lines={} window_s={}",
            crate::voice_health::MAX_LINES_PER_WINDOW,
            crate::voice_health::BUDGET_WINDOW.as_secs()
        );
    }
    if !spend.allowed() {
        return Err(ApiError::new(
            StatusCode::TOO_MANY_REQUESTS,
            "scroll_trace_throttled",
            "too many scroll traces this minute; this one was not logged",
        ));
    }
    tracing::info!("scroll_trace {}", report.header_fields());
    for (at, entry) in report.entries.iter().enumerate() {
        tracing::info!("scroll_trace_entry {}", entry.log_fields(at));
    }
    // `#2276 vibe-talk-client-debug-mode`: what held the main thread over the same minute.
    if let Some(summary) = &report.debug {
        tracing::info!(
            "client_debug_summary route=scroll_trace {}",
            summary.log_fields(&client_debug_ua(&headers))
        );
    }
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// `POST /api/v1/freeze-report` — the page's record of its own stalls: long tasks, heartbeat
/// freezes, and hides/shows with the backlog at the show. `#2066 vibe-talk-page-freeze`.
///
/// Closed like the voice records (see [`crate::page_freeze::FreezeReport`]), logged and not
/// stored: one `page_freeze_report` line carrying the day's running totals, then one
/// `page_freeze` line per event. Bounded by its own [`crate::voice_health::LogBudget`],
/// spent once per report however many lines its events make, so a freeze flood cannot
/// silence the voice records. The day totals count only reports the budget let through:
/// what was throttled away is not in the log and must not be in its totals either.
/// WRITE scope, like the voice records.
pub async fn page_freeze(
    State(state): State<AppState>,
    _scope: WriteScope,
    headers: axum::http::HeaderMap,
    body: axum::body::Bytes,
) -> Result<Response, ApiError> {
    let report: crate::page_freeze::FreezeReport = serde_json::from_slice(&body).map_err(|_| {
        ApiError::new(
            StatusCode::BAD_REQUEST,
            "invalid_page_freeze",
            "expected a page freeze report with only the documented fields and values",
        )
    })?;
    report
        .validate()
        .map_err(|detail| ApiError::new(StatusCode::BAD_REQUEST, "invalid_page_freeze", detail))?;
    let spend = state.page_freeze_budget.spend();
    if spend == crate::voice_health::Spend::FirstRefusal {
        tracing::warn!(
            "page_freeze_throttled max_lines={} window_s={}",
            crate::voice_health::MAX_LINES_PER_WINDOW,
            crate::voice_health::BUDGET_WINDOW.as_secs()
        );
    }
    if !spend.allowed() {
        return Err(ApiError::new(
            StatusCode::TOO_MANY_REQUESTS,
            "page_freeze_throttled",
            "too many page freeze reports this minute; this one was not logged",
        ));
    }
    let today = crate::clock::iso_from_ms(crate::store::now_ms());
    let day = today.get(..10).unwrap_or("");
    let totals = state.page_freeze_days.note(day, &report);
    tracing::warn!("page_freeze_report {}", report.header_fields(day, &totals));
    for (at, event) in report.events.iter().enumerate() {
        tracing::warn!("page_freeze {}", event.log_fields(at));
        // `#2276 vibe-talk-client-debug-mode`: what code ran in that stall, on its own line
        // under the event it explains (same `i`), timings and code names only.
        if let Some(attribution) = &event.debug {
            tracing::warn!("page_freeze_debug i={at} {}", attribution.log_fields());
        }
    }
    if let Some(summary) = &report.debug {
        tracing::warn!(
            "client_debug_summary route=freeze_report {}",
            summary.log_fields(&client_debug_ua(&headers))
        );
    }
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// `POST /api/v1/channels/{channel_id}/messages/{message_id}/speak`
///
/// Read a message aloud, and hand back the AUDIO rather than a URL to it.
///
/// A POST even though it changes nothing here: it spends money at a vendor, and a GET is fair
/// game for a browser, a proxy or a crawler to fetch speculatively. The key never leaves this
/// process -- the browser could not call ElevenLabs itself without being given an account
/// credential, which is the whole reason this route exists rather than a signed URL.
///
/// The message is looked up in the fetched window by id, so a message this server cannot see is a
/// 404 rather than an invented request. The text sent is the message's OWN text, never anything
/// the caller supplied: this route must not become a way to spend the operator's ElevenLabs
/// balance on arbitrary strings.
pub async fn speak(
    State(state): State<AppState>,
    SpeechScope(caller): SpeechScope,
    Path((channel_id, message_id)): Path<(String, String)>,
    Query(query): Query<SpeakQuery>,
) -> Result<Response, ApiError> {
    // TIMED IN THREE PARTS, because "reading a message aloud is slow" has three candidate causes
    // and they are fixed by completely different work. Looking up the message is a round trip to
    // DISCORD — this route asks for a whole window and finds one message in it. Generating the
    // audio is a round trip to a VENDOR whose cost grows with how much there is to say. The
    // transfer is neither, and on a phone it is not small: nothing here streams, so the reader
    // waits for the last byte of the whole file before the first word is spoken.
    //
    // Reported as `Server-Timing`, which a browser shows per request in its own network panel, so
    // the split can be read off a real deployment against real messages rather than guessed at
    // from a local run against fakes where both round trips are free.
    let began = std::time::Instant::now();
    // `#622 cache-first-reads`: from the message cache when it holds the message whole.
    let message = match ops::held_message(
        &state,
        caller,
        &channel_id,
        &message_id,
        query.thread_id.as_deref(),
    )
    .await?
    {
        Some(message) => message,
        None => {
            ops::message_by_id_scoped(
                &state,
                caller,
                &channel_id,
                &message_id,
                query.limit,
                query.thread_id.as_deref(),
            )
            .await?
            .1
        }
    };
    let looked_up_ms = began.elapsed().as_millis();
    // WHAT IS SENT IS NOT THE RAW MESSAGE. Markdown, hashes, snowflakes and ISO timestamps are all
    // noise when spoken — the voice said "asterisk asterisk deploy asterisk asterisk" and spelled
    // out nineteen-digit ids. `speakable::for_speech` is deterministic and costs nothing; see it
    // for why this is code rather than a prompt.
    //
    // It used to run HERE, on a table of its own. It now reads the body `ops::stamp` already
    // prepared, which matters for the letters and not for the words: a hash named "hash code A" by
    // the page a minute ago is still "hash code A" when this route reads the same message aloud,
    // because both went through the one table on the state.
    let said = message.spoken_body();
    let characters = said.chars().count();
    let asked = std::time::Instant::now();
    let spoken = state
        .speech
        .speak_voiced(
            said,
            state.speech.describe().pace(query.speed),
            query.voice.as_deref(),
        )
        .await;
    match &spoken {
        Ok((_, Some(code))) => state.read_aloud_counters.answered(Err(code)),
        _ => note_vendor_answer(&state, spoken.as_ref().err()),
    }
    let (spoken, _) = spoken?;
    let generated_ms = asked.elapsed().as_millis();
    let bytes = spoken.audio.len();
    // At the vendor's default mp3 bitrate this is roughly sixteen kilobytes per second of speech,
    // so the size is also the plainest available statement of how long the reader is about to
    // listen for — and of how much has to cross a phone connection before they hear any of it.
    tracing::info!(
        message = %message_id,
        characters,
        bytes,
        chat_ms = %looked_up_ms,
        vendor_ms = %generated_ms,
        "read a message aloud"
    );
    let timing = format!(
        "chat;dur={looked_up_ms}, tts;dur={generated_ms}, \
         audio;desc=\"{bytes} bytes for {characters} characters\""
    );
    Ok((
        [
            (header::CONTENT_TYPE, spoken.content_type.as_str()),
            // Audio for one message never goes in a shared cache: it is derived from a channel
            // this server authenticates access to, and the reader's own browser re-asking is
            // cheaper to reason about than a proxy holding somebody else's message.
            (header::CACHE_CONTROL, "no-store"),
            // Not in `http`'s constant list, so named here. One place, one spelling.
            (
                header::HeaderName::from_static("server-timing"),
                timing.as_str(),
            ),
        ],
        spoken.audio,
    )
        .into_response())
}

/// Query parameters for reading a message aloud.
#[derive(Debug, Default, Deserialize)]
pub struct SpeakQuery {
    /// Selected voice for a provider with a catalogue.
    pub voice: Option<String>,
    /// Thread containing the message, when reading a thread or a flattened timeline.
    pub thread_id: Option<String>,
    /// How many recent messages to look through for the id.
    pub limit: Option<u16>,
    /// How fast to read, overriding the agent's own pace for this one request.
    ///
    /// Clamped rather than validated: a slider is a blunt instrument and a request refused for
    /// being slightly out of range would be a tap that did nothing. See
    /// [`crate::speech::Description::pace`].
    pub speed: Option<f64>,
}

/// Whether an `include_system` query flag asks for system messages
/// (`#3453`): a bool, absent meaning hidden, in the one spelling
/// [`crate::system_threads`] settles for every surface. Never `=1`, because
/// the generated tool CLI spells a manifest boolean `true`.
fn system_wanted(include_system: Option<bool>) -> bool {
    include_system == Some(true)
}

/// The system flag alone, for a read with no other query (`#3470`).
#[derive(Debug, Default, Deserialize)]
pub struct SystemQuery {
    /// `true` to include this server's own system messages. Absent or
    /// `false` hides them.
    pub include_system: Option<bool>,
}

/// Query parameters for the reads that name one message: message-by-id and
/// a message summary. Neither honours `include_system` (`#3468`), because
/// naming a message is an explicit ask, so neither has a field to read it
/// from. The digest used to share this struct and doesn't any more: it
/// lists a window, so it took [`DigestQuery`] and the flag with it.
#[derive(Debug, Default, Deserialize)]
pub struct LimitQuery {
    /// Thread containing the message, when the operation addresses a thread message.
    pub thread_id: Option<String>,
    /// How many recent messages to consider.
    pub limit: Option<u16>,
    /// The OTHER messages drawn as part of the same row, comma-separated, oldest first.
    ///
    /// A post over Discord's length limit arrives as a message plus a short remainder and the page
    /// draws them as one row; this is how it says so, so the summary describes the whole piece of
    /// writing rather than the half that stops mid-sentence. Absent for an ordinary single row.
    pub with: Option<String>,
}

/// Query parameters for the messages read. Its own struct rather than
/// [`LimitQuery`] (`#3453`), which message-by-id and message summaries
/// share, so no route that mustn't honour the flag has a field to read it
/// from; `#3468` split [`DigestQuery`] out the same way, for a window that
/// must. Unknown query parameters still pass everywhere, as they always
/// have here; the splits don't change that.
#[derive(Debug, Default, Deserialize)]
pub struct MessagesQuery {
    /// How many recent messages to consider.
    pub limit: Option<u16>,
    /// `true` to show this server's own system messages where they stand, marked
    /// (`#3453 vibe-talk-system-messages`). Absent or `false` hides them.
    pub include_system: Option<bool>,
}

/// `GET /api/v1/channels/{channel_id}/messages`
pub async fn messages(
    State(state): State<AppState>,
    ReadScope(caller): ReadScope,
    Path(channel_id): Path<String>,
    Query(query): Query<MessagesQuery>,
) -> Result<Json<MessagesResponse>, ApiError> {
    let mut window = ops::messages(&state, caller, &channel_id, query.limit).await?;
    // `#3453`: read before anything is retained. `is_whole_channel` is a length
    // against the limit — and the cache-first branch sets that limit to the held
    // count — so a full window holding one weekly root would otherwise report
    // itself as the whole channel. `complete` keeps its pre-filter meaning.
    let complete = window.is_whole_channel();
    let classification = ops::classify_messages(
        &state,
        &window.channel.id,
        &mut window.messages,
        ops::Writes::for_caller(caller),
    )
    .await?;
    let excluded = classification.excluded(system_wanted(query.include_system));
    window
        .messages
        .retain(|message| !excluded.excludes_message(message));
    // `#427 server-thread-hues`: each message carries its thread's colour.
    ops::attach_message_hues(&state, caller, &window.channel.id, &mut window.messages).await;
    let dismissed = ops::dismissed_within(
        &state,
        caller,
        &window.channel.id,
        &window.messages,
        Some(&classification),
    )
    .await?;
    Ok(Json(MessagesResponse {
        complete,
        channel: window.channel,
        messages: window.messages,
        dismissed,
        as_of: window.as_of,
        untrusted_content_notice: untrusted::NOTICE,
    }))
}

/// Query parameters for one step of a walk.
#[derive(Debug, Default, Deserialize)]
pub struct PageQuery {
    /// How many messages this step should return.
    pub limit: Option<u16>,
    /// Step back from this message id, exclusive.
    pub before: Option<String>,
    /// Start of a time span, inclusive, ISO-8601, or a `next_since` handed back unchanged.
    pub since: Option<String>,
    /// End of a time span, exclusive, ISO-8601. Requires `since`.
    pub until: Option<String>,
    /// The span from this many hours ago to now, on this server's clock. Stands alone.
    /// `#190 voice-agent-tools`.
    pub hours: Option<u64>,
    /// `html` to have each message carry its rendered body, `content_html`. `#217 markdown-blocks`.
    pub render: Option<RenderQuery>,
    /// `true` to show this server's own system messages where they stand, marked
    /// (`#3453 vibe-talk-system-messages`). Absent or `false` hides them.
    pub include_system: Option<bool>,
}

/// What a read may be asked to render besides the text it returns. `#217 markdown-blocks`.
///
/// ASKED FOR, on the one route that needs asking: `/page` is the page's history walk for a
/// provider without threads AND the voice agent's `read_page` tool, and a model given HTML beside
/// every message would be reading the same words twice in a form it has no use for. The routes
/// only the page reads — the timeline, the live stream, a post's answer and the pins — render
/// without being asked.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RenderQuery {
    /// Fill each message's `content_html`.
    Html,
}

/// One step of a walk, saying plainly that it is one.
#[derive(Debug, Serialize)]
pub struct PageResponse {
    /// Channel that was read.
    pub channel: ChannelInfo,
    /// Messages, oldest first.
    pub messages: Vec<Message>,
    /// How many this step returned. Never a channel total.
    pub returned: usize,
    /// The page size that applied.
    pub limit: u16,
    /// Whether messages exist beyond this page in the direction of travel.
    pub has_more: bool,
    /// Hand this back as `before` to take the next step back. Absent when there is nothing more.
    pub next_before: Option<String>,
    /// Hand this back as `since`, unchanged, to take the next step of a range walk: usually the
    /// instant of this step's newest message, `~` and its id ([`ops::Page::next_since`]).
    pub next_since: Option<String>,
    /// Which of `messages` the reader has ARCHIVED, so the view can dim them.
    ///
    /// The ordinary channel view shows archived rows greyed rather than hidden, and it can only
    /// do that if the payload says which they are.
    pub dismissed: Vec<MessageId>,
    /// The revision this channel's pins are at, as on a timeline read. `#206 pin-message`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pins_revision: Option<i64>,
    /// The menu labels' revision, as on a timeline read (`#2279 vibe-talk-post-facto-labels`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub labels_revision: Option<i64>,
    /// The render stamp these bodies were drawn under, as on a timeline
    /// read (`#3510 discord-short-links`). Present only when bodies were
    /// drawn (`render=html`): a read that drew nothing has no stamp to
    /// vouch for, and a page must not take one from it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub render_stamp: Option<String>,
    /// This channel's bookmark, as on a timeline read. `#240 reading-bookmark`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bookmark: Option<crate::store::Bookmark>,
    /// When this page's copy was last checked upstream, when it was answered from the copy
    /// (`#2851 page-route-cache-answer`): the dated words' instant, as on a timeline read.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub as_of: Option<String>,
    /// Why this page is dated rather than current (`#2851`): doubt, gate, or refreshing words.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refresh_failed: Option<String>,
    /// A step back's walk is under way (`#2851`): present only while true.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub older_pending: bool,
    /// Standing reminder that the content is third-party text.
    pub untrusted_content_notice: &'static str,
}

/// `GET /api/v1/channels/{channel_id}/page`
pub async fn page(
    State(state): State<AppState>,
    ReadScope(caller): ReadScope,
    Path(channel_id): Path<String>,
    Query(query): Query<PageQuery>,
) -> Result<Json<PageResponse>, ApiError> {
    let mut step = ops::page(
        &state,
        caller,
        &channel_id,
        ops::PageRequest {
            limit: query.limit,
            before: query.before.as_deref(),
            since: query.since.as_deref(),
            until: query.until.as_deref(),
            hours: query.hours,
        },
    )
    .await?;
    // `#3453`: filtered here, which covers all four of `ops::page`'s exits at
    // once, and before rendering and hues so a hidden row records no heading
    // tag or thread colour on its way out. `returned` is the length, so it
    // corrects itself; `has_more` and both cursors stay raw, because recomputing
    // one from filtered rows would re-read the same stretch or hand back no
    // cursor at all when a whole page was hidden.
    let classification = ops::classify_messages(
        &state,
        &step.channel.id,
        &mut step.messages,
        ops::Writes::for_caller(caller),
    )
    .await?;
    let excluded = classification.excluded(system_wanted(query.include_system));
    step.messages
        .retain(|message| !excluded.excludes_message(message));
    // `#3510`: captured before drawing, as on the timeline. This route
    // annotates nothing — a flat channel's threads aren't named here — so
    // what moves its stamp is a snapshot, or a key another read learned.
    let render_stamp = if query.render == Some(RenderQuery::Html) {
        let stamp = crate::render::link_stamp(state.post_keys.boot_id());
        crate::render::fill(
            &state.config,
            &state.headings,
            &step.channel,
            &mut step.messages,
        );
        Some(stamp)
    } else {
        None
    };
    // `#427 server-thread-hues`: each message carries its thread's colour, rendered or not — it
    // is a number, not a second copy of the body, and the read that meets a thread colours it.
    ops::attach_message_hues(&state, caller, &step.channel.id, &mut step.messages).await;
    let dismissed = ops::dismissed_within(
        &state,
        caller,
        &step.channel.id,
        &step.messages,
        Some(&classification),
    )
    .await?;
    let pins_revision = ops::pins_revision(&state, &step.channel.id).await;
    let bookmark = ops::bookmark_state(&state, &step.channel.id).await;
    Ok(Json(PageResponse {
        pins_revision,
        labels_revision: ops::labels_revision(&state),
        render_stamp,
        bookmark,
        returned: step.returned(),
        channel: step.channel,
        messages: step.messages,
        dismissed,
        limit: step.limit,
        has_more: step.has_more,
        next_before: step.next_before.map(|id| id.0),
        next_since: step.next_since,
        as_of: step.as_of,
        refresh_failed: step.refresh_failed,
        older_pending: step.older_pending,
        untrusted_content_notice: untrusted::NOTICE,
    }))
}

/// Query parameters for browsing a channel or its threads.
#[derive(Debug, Default, Deserialize)]
pub struct TimelineQuery {
    /// Main channel, thread list, flattened history, or a selected thread.
    #[serde(default)]
    pub view: crate::threads::TimelineView,
    /// Thread to read; required exactly when `view=thread`.
    pub thread_id: Option<String>,
    /// Opaque backward continuation returned by the previous page.
    pub before: Option<String>,
    /// Opaque forward cursor: the `next_after` of an earlier newest page or delta of this view.
    /// The answer then carries only what changed since. `#203 incremental-refresh`.
    pub after: Option<String>,
    /// Entries requested, clamped to the configured limit and 99.
    pub limit: Option<u16>,
    /// The id of one message to read with its neighbours, from this server's own copy only, in
    /// place of a page: `view=main` or `view=flat`, never with `before` or `after`. `#2426
    /// vibe-talk-sparse-loading-program`; see [`crate::contract::TimelineAround`].
    pub around: Option<String>,
    /// With `around`: how many messages older than it to return. Default
    /// [`AROUND_DEFAULT`], at most [`ops::MAX_PAGE`].
    pub below: Option<u16>,
    /// With `around`: how many messages newer than it to return. Default
    /// [`AROUND_DEFAULT`], at most [`ops::MAX_PAGE`].
    pub above: Option<u16>,
    /// `true` to show this server's own system messages where they stand, marked
    /// (`#3453 vibe-talk-system-messages`). Absent or `false` hides them.
    pub include_system: Option<bool>,
}

/// How many neighbours an `around` read returns on a side it names no count for: the owner's
/// "about ten each way around a target" (`#2426`, choice O3).
pub const AROUND_DEFAULT: u16 = 10;

/// `GET /api/v1/channels/{channel_id}/search` and `GET /api/v1/search`. `#605 server-side-search`.
#[derive(Debug, Deserialize)]
pub struct SearchQuery {
    /// The query, in the search language (`crate::search_query`).
    pub q: String,
    /// The reader's IANA time zone, for `before:` and `after:`; the server's own when absent.
    pub tz: Option<String>,
    /// Only messages created before this instant, in milliseconds since the epoch (exclusive).
    pub below: Option<i64>,
    /// Hits wanted in `hits`: default 50, at most 200. Transcript hits
    /// take the same count of their own (`#3468`).
    pub limit: Option<usize>,
    /// `true` to search this server's own system messages too, where they
    /// stand in `hits`, marked (`#3468`). Absent or `false` hides them in
    /// the SQL, before the budget and the limit, and `=1` isn't a spelling
    /// this accepts: see [`system_wanted`].
    pub include_system: Option<bool>,
}

impl SearchQuery {
    fn ask(self) -> crate::server_search::Ask {
        crate::server_search::Ask {
            q: self.q,
            tz: self.tz,
            below_ms: self.below,
            limit: self.limit,
            include_system: system_wanted(self.include_system),
        }
    }
}

/// `GET /api/v1/channels/{channel_id}/search` — search what the server's own copy of one channel
/// holds. Read scope: both tokens search (`#1338 vibe-talk-search-cli`); a read caller's hits are
/// rendered without recording heading tags, so the search changes no server state. `#605
/// server-side-search`.
pub async fn search_channel(
    State(state): State<AppState>,
    ReadScope(caller): ReadScope,
    Path(channel_id): Path<String>,
    Query(query): Query<SearchQuery>,
) -> Result<Json<crate::contract::SearchResponse>, ApiError> {
    let channel = ops::allowed_channel(&state, &channel_id).await?;
    Ok(Json(
        crate::server_search::search(&state, caller, vec![channel], &query.ask()).await?,
    ))
}

/// `GET /api/v1/channels/{channel_id}/mention-people` (`#2870`): the
/// mentionable people the cache alone knows of one allowlisted channel, for
/// the composer's popup. WRITE scope: only a composer asks, and identities are
/// not a read credential's. A gated copy answers unavailable and empty, never
/// a provider call.
pub async fn mention_people(
    State(state): State<AppState>,
    WriteScope: WriteScope,
    Path(channel_id): Path<String>,
) -> Result<Json<crate::contract::MentionPeopleResponse>, ApiError> {
    let channel = ops::allowed_channel(&state, &channel_id).await?;
    let mut excluded: std::collections::HashSet<String> = crate::own_read::owner_ids(&state.config)
        .into_iter()
        .collect();
    if let Some(client) = state.providers.client_for(&channel.id) {
        excluded.extend(client.self_author_id());
        excluded.extend(client.owner_author_id());
    }
    let sink = std::sync::Arc::clone(&state.message_cache);
    let id = channel.id.clone();
    let answer = tokio::task::spawn_blocking(move || sink.mention_people(&id, &excluded))
        .await
        .unwrap_or(Err(crate::cache::search::SearchRefusal::Blocked));
    Ok(Json(match answer {
        Ok(people) => crate::contract::MentionPeopleResponse {
            available: true,
            people: people
                .into_iter()
                .map(|p| crate::contract::MentionPerson {
                    id: p.id,
                    name: p.name,
                    bot: p.bot,
                    last_active_ms: p.last_active_ms,
                })
                .collect(),
        },
        Err(_) => crate::contract::MentionPeopleResponse {
            available: false,
            people: Vec::new(),
        },
    }))
}

/// `GET /api/v1/channels/{channel_id}/files/{file_id}` (`#1697
/// slack-file-download-through-vibe-talk`): one shared file, fetched once by
/// the server and served to authorised readers. Read scope first, then the
/// allowlisted channel, then the provider's own proof the file is shared
/// there; a caller never names a URL and no credential leaves the server.
pub async fn shared_file(
    State(state): State<AppState>,
    ReadScope(_caller): ReadScope,
    Path((channel_id, file_id)): Path<(String, String)>,
) -> Result<Response, ApiError> {
    let channel = ops::allowed_channel(&state, &channel_id).await?;
    let shape_ok = file_id.len() >= 3
        && file_id.len() <= 33
        && file_id.starts_with('F')
        && file_id
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit());
    if !shape_ok {
        return Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "file_not_found",
            "no such file in this channel",
        ));
    }
    let client = state.providers.client_for(&channel.id).ok_or_else(|| {
        ApiError::new(
            StatusCode::NOT_FOUND,
            "file_not_found",
            "no such file in this channel",
        )
    })?;
    let provider = state.providers.key_for(&channel.id).unwrap_or_default();
    let file = state
        .shared_files
        .file(&provider, client.as_ref(), &channel.id, &file_id)
        .await
        .map_err(|error| match error.cause() {
            crate::chat::ChatError::FileNotShared
            | crate::chat::ChatError::Status { status: 404, .. } => ApiError::new(
                StatusCode::NOT_FOUND,
                "file_not_found",
                "no such file in this channel",
            ),
            crate::chat::ChatError::FileTooLarge => ApiError::new(
                StatusCode::PAYLOAD_TOO_LARGE,
                "file_too_large",
                "the file is over the download bound",
            ),
            _ => ApiError::new(
                StatusCode::BAD_GATEWAY,
                "file_unavailable",
                error.to_string(),
            ),
        })?;
    let name: String = file
        .name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || ".-_".contains(c) {
                c
            } else {
                '_'
            }
        })
        .collect();
    let mimetype = if file.mimetype.bytes().all(|b| b.is_ascii_graphic()) {
        file.mimetype.clone()
    } else {
        "application/octet-stream".to_owned()
    };
    Ok(Response::builder()
        .header(header::CONTENT_TYPE, mimetype)
        .header(
            header::CONTENT_DISPOSITION,
            format!("attachment; filename=\"{name}\""),
        )
        .header(header::CACHE_CONTROL, "no-store")
        .header("x-content-type-options", "nosniff")
        .body(axum::body::Body::from(file.bytes.clone()))
        .expect("a file response"))
}

/// `GET /api/v1/search` — the same, over every channel this server answers for. `#605
/// server-side-search`: the owner's "All channels". `include_system`
/// means what it means on one channel (`#3468`), resolved per channel
/// before any of them spends its budget.
pub async fn search_all(
    State(state): State<AppState>,
    ReadScope(caller): ReadScope,
    Query(query): Query<SearchQuery>,
) -> Result<Json<crate::contract::SearchResponse>, ApiError> {
    let channels = ops::channels(&state).await;
    Ok(Json(
        crate::server_search::search(&state, caller, channels, &query.ask()).await?,
    ))
}

/// Keep the threads a raw-feed view leaves out of `page` (`#1608` design 2,
/// `#3453`): transcripts always, and system threads with their roots unless
/// `show_system`. The page arrives classed and stamped
/// ([`ops::timeline_classed`]), so this only decides rows.
///
/// Cursors stay raw on purpose. `next_before` and `next_after` describe the
/// unfiltered page, and recomputing either from what's left would either
/// re-read the same stretch or hand back no cursor at all when a whole page
/// was hidden. The cost is short pages, a `has_more` that can be true when
/// only infrastructure lies beyond, and a hidden id sealed inside an opaque
/// cursor. The counts aren't this function's to fix afterwards either,
/// because they've already been made for this view (`#3470`):
/// [`ops::timeline_classed`] recounts `has_threads` and a counted
/// shortfall notice from the taught classification before this route sees
/// the page, around recounts its own count, and pinned threads exclude
/// before they page. What a recount can't reach is worth naming rather
/// than leaving the counts looking whole. A bridge carries no counted
/// evidence, so its notice isn't rebuilt and an All page can still count
/// hidden replies in its sentence, while a native forward delta with no
/// standing inventory snapshot loses the cursor's bool once anything is
/// excluded and answers from the page and the copy alone.
fn exclude_classed(
    page: &mut crate::threads::TimelinePage,
    view: crate::threads::TimelineView,
    classification: &crate::classification::Classification,
    show_system: bool,
    requested_thread: Option<&str>,
) {
    let excluded = classification.excluded(show_system);
    if view == crate::threads::TimelineView::Thread {
        // The route knows the id it was asked for before it reads anything, so a
        // deep link doesn't become a way in just because the rows came back
        // carrying no stamp.
        let thread_id = requested_thread
            .map(str::to_owned)
            .or_else(|| page.thread.as_ref().map(|thread| thread.id.clone()))
            .or_else(|| {
                page.messages
                    .iter()
                    .find_map(|message| message.thread.as_ref().map(|thread| thread.id.clone()))
            });
        let notice = thread_id.as_deref().and_then(|id| {
            if classification.is_transcript(id) {
                Some("transcript thread: open it in Transcripts".to_owned())
            } else if !show_system && classification.is_system(id) {
                Some("system thread: turn on \"Show system messages\" to open it".to_owned())
            } else {
                None
            }
        });
        if let Some(notice) = notice {
            // Empty with a notice, whole (`#3470`): a hidden thread leaves
            // no paging field standing to walk it with, and no dated field
            // either, since a stale thread's incomplete sentence counts
            // the replies its root holds. Pending deliberately keeps its
            // dated fields; hidden mustn't. Transcripts get the same
            // clearing rather than the messages alone.
            page.messages.clear();
            page.threads.clear();
            page.thread = None;
            page.has_more = false;
            page.next_before = None;
            page.next_after = None;
            page.delta = None;
            page.settled_below_ms = None;
            page.older_pending = false;
            page.refresh_failed = None;
            page.as_of = None;
            page.stale_reason = None;
            page.newest_read_ms = None;
            page.notice = Some(notice);
            return;
        }
    } else {
        let removed_system = !show_system
            && (page
                .messages
                .iter()
                .any(|message| classification.is_system_message(message))
                || page
                    .threads
                    .iter()
                    .chain(page.thread.iter())
                    .any(|summary| classification.is_system(&summary.id)));
        page.messages
            .retain(|message| !excluded.excludes_message(message));
        page.threads
            .retain(|summary| !excluded.contains_thread(&summary.id));
        if page
            .thread
            .as_ref()
            .is_some_and(|thread| excluded.contains_thread(&thread.id))
        {
            // A channel scoped to one conversation carries its thread on Main,
            // so the summary has to go with the rows.
            page.thread = None;
        }
        if removed_system {
            // `settled_below_ms` says a message a page holds from before it, and
            // this page lacks, is gone. That must not be said about a held system
            // row this answer hid because the flag was off, so a newest page the
            // exclusion took a system row out of carries no settled instant. The
            // cost is real: deletion detection is off on every poll for as long as
            // a weekly thread sits in the newest page, and a transcript alone
            // doesn't pay it, because no page is ever shown one to hold.
            page.settled_below_ms = None;
        }
    }
    if let Some(delta) = &mut page.delta {
        delta
            .removed_threads
            .retain(|thread| !excluded.contains_thread(thread));
        // `deleted` is bare message ids, placed before the read was
        // offered to the copy (`page.deleted_threads`, `#3470`), so a
        // hidden thread's deleted replies go with its root. An id the
        // copy and the hub couldn't place stands, as unknown ids do
        // everywhere here.
        let placed = &page.deleted_threads;
        delta.deleted.retain(|id| {
            !excluded.covers(
                placed.get(id.as_str()).and_then(Option::as_deref),
                id.as_str(),
            )
        });
    }
}

/// Stand the chat messages a page's v2 trace entries say the agent sent
/// into the page, where they happened (`#1886 vibe-talk-transcripts-view`
/// part C): each reference resolved from this server's own cache copy of
/// the channel ([`crate::cache::sink::Sink::held_message`]) — no upstream
/// read starts here, and a reference the cache cannot say is skipped.
/// A resolved copy is marked `sent_vestigial` and carries no references
/// of its own. The page then holds the day in time order again.
///
/// Every addition goes through the classification the route built (`#3453`),
/// because a coordinator's trace entry referencing its definition answer is
/// exactly how infrastructure reached this view unmarked. Hidden means
/// absent and shown means stamped, as on every other surface. Only system
/// traffic is filtered: the excluded set always holds transcripts, and a
/// vestigial message belonging to another transcript isn't this fix's to
/// drop. A title-only thread is recognised too, since the route's
/// classification is the resolved one (`#3470`).
async fn interleave_sent_messages(
    state: &AppState,
    channel: &crate::model::ChannelId,
    page: &mut crate::threads::TimelinePage,
    classification: &crate::classification::Classification,
    show_system: bool,
) {
    let mut additions: Vec<crate::model::Message> = Vec::new();
    let mut handled: std::collections::HashSet<String> = page
        .messages
        .iter()
        .map(|message| message.id.as_str().to_owned())
        .collect();
    for entry in &page.messages {
        for reference in &entry.sent_refs {
            let Some(id) = crate::slack::ids::message_id_from_ts(&reference.msg) else {
                continue;
            };
            if !handled.insert(id.as_str().to_owned()) {
                continue;
            }
            let Some(mut sent) = state.message_cache.held_message(channel, &id).await else {
                continue;
            };
            if classification.is_system_message(&sent) && !show_system {
                continue;
            }
            classification.stamp_message(&mut sent);
            sent.sent_vestigial = true;
            sent.sent_refs = Vec::new();
            additions.push(sent);
        }
    }
    if additions.is_empty() {
        return;
    }
    page.messages.extend(additions);
    page.messages
        .sort_by(|a, b| a.timestamp.cmp(&b.timestamp).then_with(|| a.id.cmp(&b.id)));
}

/// Query parameters for the transcripts index: a page-size limit, held
/// to the same shape as every other read's (`?limit=soon` is refused).
#[derive(Debug, Default, Deserialize)]
pub struct TranscriptsQuery {
    /// Maximum entries requested.
    pub limit: Option<u16>,
    /// Accepted and unused here, as it always was: the index isn't a day.
    pub before: Option<String>,
}

/// Query parameters for one transcripts day, its own struct rather than the
/// index's (`#3453`, as [`MessagesQuery`] has it), so the index, which has
/// no shown state to honour since a system row vetoes the transcript class
/// there, has no field to read the flag from.
#[derive(Debug, Default, Deserialize)]
pub struct TranscriptDayQuery {
    /// Maximum entries requested.
    pub limit: Option<u16>,
    /// Continuation for the next older window of a day: the `next_before`
    /// an earlier day answer carried, verbatim (`#1886` part B: a day is
    /// read newest-first, a window at a time).
    pub before: Option<String>,
    /// `true` to show this server's own system messages where a trace entry
    /// references one, marked (`#3453 vibe-talk-system-messages`). Absent or
    /// `false` leaves them out of the day.
    pub include_system: Option<bool>,
}

/// The window a transcripts day read asks for when it names none
/// (`#1886` part B): a screenful and its margin, never the whole day.
const TRANSCRIPT_WINDOW: u16 = 50;

/// `GET /api/v1/transcripts`: the Transcripts index — classed day-threads,
/// newest day first, then agent. No upstream read: each channel this
/// server answers for resolves from its store rows and the copy's own
/// evidence, in memory, and the index lists what that view classes
/// (`#3470`). Reading store rows first and resolving only the channels
/// they named made this the one surface whose answer depended on what
/// you opened first — layout already hid a trace standing in the copy,
/// while the index didn't include it, so for a while it was nowhere, and
/// without a store it stayed nowhere. What this lists is exactly the
/// transcript threads the resolved copy-and-store view classes, which
/// isn't the same set a raw surface excludes: an unanswered threadless
/// root is excluded everywhere and listed nowhere, by design, since
/// there's no thread to open, and with no cache the index can't see a
/// trace only the page in hand or the hub holds, where a raw read teaches
/// itself both. A thread with a system row isn't listed whatever
/// transcript row it also holds (`#3453`), surfaced included, because the
/// resolved view never calls it a transcript and its home is the channel
/// it stands in. A join promotes an unclaimed trace root, and it appears
/// then.
pub async fn transcripts(
    State(state): State<AppState>,
    ReadScope(caller): ReadScope,
    Query(query): Query<TranscriptsQuery>,
) -> Result<Json<crate::contract::TranscriptsResponse>, ApiError> {
    let _ = query.limit;
    let mut transcripts = Vec::new();
    // One resolve per channel, since the copy's evidence is a channel's
    // own. A configured store that can't answer propagates, as loading
    // does everywhere: guessing empty would list nothing beside raw
    // surfaces that refuse to guess at all. An unavailable store isn't
    // that case, and the copy classes what it proves.
    for channel in ops::channels(&state).await {
        let classification =
            ops::resolved_classification(&state, &channel.id, ops::Writes::in_memory_for(caller))
                .await?;
        for (thread_id, class) in classification.transcripts() {
            transcripts.push(crate::contract::TranscriptThreadInfo {
                channel: channel.clone(),
                thread_id: thread_id.clone(),
                agent: class.agent.clone(),
                team: class.team.clone(),
                day: class.day.clone(),
                source: class.source.as_str(),
            });
        }
    }
    // The store query's own order, with the channel last so two identical
    // copies answer identically where a day, an agent and a thread id tie.
    transcripts.sort_by(|left, right| {
        right
            .day
            .cmp(&left.day)
            .then_with(|| left.agent.cmp(&right.agent))
            .then_with(|| left.thread_id.cmp(&right.thread_id))
            .then_with(|| left.channel.id.cmp(&right.channel.id))
    });
    Ok(Json(crate::contract::TranscriptsResponse {
        transcripts,
        untrusted_content_notice: untrusted::NOTICE,
    }))
}

/// `GET /api/v1/transcripts/{channel_id}/{thread_id}`: one window of one
/// agent-day's chunks, oldest first inside the window, legacy label
/// lines dropped. Without `before` it is the day's NEWEST window; with
/// the `next_before` an answer carried it steps one window older (the
/// page's `has_more` says whether another exists). Never the whole day
/// at once (`#1886` part B). The one surface a transcript thread may be
/// read on (`#1608`).
pub async fn transcript_thread(
    State(state): State<AppState>,
    ReadScope(caller): ReadScope,
    Path((channel_id, thread_id)): Path<(String, String)>,
    Query(query): Query<TranscriptDayQuery>,
) -> Result<Response, ApiError> {
    if query.before.as_ref().is_some_and(|cursor| {
        cursor.is_empty() || cursor.len() > 16384 || cursor.chars().any(char::is_control)
    }) {
        return Err(ApiError::bad_request(
            "before must be a continuation returned by this view",
        ));
    }
    let limit = query
        .limit
        .unwrap_or(TRANSCRIPT_WINDOW)
        .clamp(1, ops::MAX_PAGE);
    let request = crate::threads::TimelineRequest {
        view: crate::threads::TimelineView::Thread,
        thread_id: Some(thread_id.clone()),
        before: query.before.clone(),
        after: None,
        limit,
    };
    // `#1886` addendum-1: opening a day is entering a view, so its read
    // is cache-first like one (`ReadReason::Enter`): a copy the server
    // holds answers at once while the provider read runs behind it,
    // instead of the untagged default that waited out the stand-in
    // (the owner's 4-9 s thread reads). A step back is the page's own
    // older read (`ReadReason::Older`), which `ops` now bounds.
    let reason = if query.before.is_some() {
        crate::read_reason::ReadReason::Older
    } else {
        crate::read_reason::ReadReason::Enter
    };
    let (channel, mut page) = reason
        .scope(ops::timeline(&state, caller, &channel_id, &request))
        .await?;
    let classification = ops::classify_thread_page(
        &state,
        &channel.id,
        &mut page,
        &thread_id,
        ops::Writes::for_caller(caller),
    )
    .await?;
    // The resolved view decides, not the stored transcript row (`#3453`):
    // a thread with a system row isn't a transcript here however it was
    // classed before, and the stamped page can't retain a vetoed class.
    let is_transcript = classification.is_transcript(&thread_id)
        || page
            .messages
            .iter()
            .any(|m| m.thread.as_ref().is_some_and(|t| t.class.is_some()));
    // `#3203 vibe-talk-transcript-pending-open`: a newest page the copy
    // answered dated has not disproven the day's class, only not read it
    // yet. That is pending at once, never a landed poll in the request —
    // and it carries nothing of the page but its dated fields, because
    // dated held rows may be an ordinary thread and this route must not
    // become a transcript-labelled leak. `refresh_failed` does not prove
    // a read is running this instant (a dated page may be schedule-spent
    // or claim-held), which is why this is classification pending, not a
    // read running: bounded re-reads cross the refresh schedule, and a
    // landed provider page with no class is the real 404 below. A
    // `before=` step gets no pending: a legitimate cursor was issued only
    // after classification, whose class the store recorded.
    let classification_pending =
        !is_transcript && query.before.is_none() && page.refresh_failed.is_some();
    if !is_transcript && !classification_pending {
        return Err(ApiError::new(
            axum::http::StatusCode::NOT_FOUND,
            "not_found",
            "not a transcript thread",
        ));
    }
    if classification_pending {
        page.messages.clear();
        page.threads.clear();
        page.thread = None;
        page.has_more = false;
        page.next_before = None;
        page.next_after = None;
        page.delta = None;
        page.settled_below_ms = None;
        page.older_pending = false;
        page.notice = None;
    }
    // `#1886` part C: the messages a v2 entry says the agent sent stand
    // in this timeline where they happened, resolved from this server's
    // own cache copy of the channel (never an upstream read here) and
    // marked vestigial for the page. A reference the cache cannot say
    // is skipped, never invented; one already on the page stands once.
    if !classification_pending {
        interleave_sent_messages(
            &state,
            &channel.id,
            &mut page,
            &classification,
            system_wanted(query.include_system),
        )
        .await;
    }
    for message in &mut page.messages {
        let stripped = crate::transcripts::strip_legacy_label(&message.content).to_owned();
        message.content = stripped;
    }
    crate::render::fill_page(&state.config, &state.headings, &channel, &mut page);
    // Their threads' colours, as a channel read carries them (`#427`),
    // so the page can tint a vestigial entry with its thread's colour.
    ops::attach_page_hues(&state, caller, &channel.id, &mut page).await;
    let returned = page.messages.len();
    Ok(no_store(Json(TimelineResponse {
        pins_revision: None,
        thread_pins_revision: None,
        labels_revision: None,
        // A transcript day's rows join no channel store, and this route
        // annotates nothing, so there's no stamp for a page to compare.
        render_stamp: None,
        channel_summary: None,
        newest_pins: Vec::new(),
        bookmark: None,
        returned,
        channel,
        view: crate::threads::TimelineView::Thread,
        limit,
        page,
        dismissed: Vec::new(),
        reply_dismissals: None,
        page_build: Some(crate::http::assets::page_build()),
        around: None,
        classification_pending,
        untrusted_content_notice: untrusted::NOTICE,
    })))
}

/// Annotate a page, then draw it, answering the stamp it was drawn under.
/// `#3510 discord-short-links`: the order is the fix, so both routes that
/// annotate take it from here rather than each remembering it.
///
/// Annotation is where this server learns a thread's key — which parent an
/// unnamed Discord thread belongs to — and a link drawn before it has
/// nothing to place that thread with, so the very answer that learned the
/// key drew the thread as a channel the page doesn't serve. No delta
/// carries the row again, which left it external until some full read
/// happened to. Annotation also adds the threads renamed since a delta's
/// cursor, and those roots now draw here too instead of riding in on the
/// HTML an earlier request left in the kept copy.
///
/// The stamp is captured between the two, deliberately. Captured after
/// drawing, a snapshot landing mid-request would stamp bodies drawn
/// without it as current; captured before annotation, it wouldn't cover
/// the keys this request just learned. Knowledge that moves during the
/// drawing therefore leaves the stamp behind, and the page's next read
/// sees the difference and catches up.
///
/// `#217 markdown-blocks`: rendering is here and not in `ops`, because
/// these routes' only reader is the page and the operations under them are
/// shared with paths toward a model. `#2060` Part B: a test read must not
/// record heading tags either (the recording is a write to shared
/// rendering state), so it takes the readonly fill, as read-scope search
/// does. `#182 thread-display-names`: known names and sentences ride along
/// on every thread list and thread heading; due threads are queued for the
/// background, and only for a caller with write scope, because a read
/// token never spends the model or fills the cache.
async fn annotate_then_render(
    state: &AppState,
    caller: Scope,
    channel: &crate::model::ChannelInfo,
    request: &crate::threads::TimelineRequest,
    page: &mut crate::threads::TimelinePage,
    classification: &crate::classification::Classification,
) -> String {
    state
        .thread_names
        .annotate_for(
            &crate::summarize::threads::ThreadDeps::from_state(state),
            &channel.id,
            request,
            page,
            caller >= crate::auth::Scope::Write,
            Some(classification),
            ops::Writes::in_memory_for(caller),
        )
        .await;
    let stamp = crate::render::link_stamp(state.post_keys.boot_id());
    if caller == Scope::TestRead {
        crate::render::fill_page_readonly(&state.config, &state.headings, channel, page);
    } else {
        crate::render::fill_page(&state.config, &state.headings, channel, page);
    }
    stamp
}

/// `GET /api/v1/channels/{channel_id}/timeline` — all views share one allowlist boundary.
pub async fn timeline(
    State(state): State<AppState>,
    ReadScope(caller): ReadScope,
    Path(channel_id): Path<String>,
    Query(query): Query<TimelineQuery>,
) -> Result<Response, ApiError> {
    if (query.view == crate::threads::TimelineView::Thread) != query.thread_id.is_some() {
        return Err(ApiError::bad_request(
            "thread_id is required exactly when view=thread",
        ));
    }
    if query.thread_id.as_ref().is_some_and(|id| {
        id.trim().is_empty() || id.len() > 1024 || id.chars().any(char::is_control)
    }) {
        return Err(ApiError::bad_request(
            "thread_id must be a non-empty thread identifier",
        ));
    }
    if query
        .before
        .as_ref()
        .is_some_and(|cursor| cursor.is_empty() || cursor.len() > 16384)
    {
        return Err(ApiError::bad_request(
            "before must be a continuation returned by this view",
        ));
    }
    if query.before.is_some() && query.after.is_some() {
        return Err(ApiError::bad_request(
            "before and after cannot both be given",
        ));
    }
    if query.after.as_ref().is_some_and(|cursor| {
        cursor.is_empty() || cursor.len() > crate::timeline_forward::MAX_ENVELOPE
    }) {
        return Err(ApiError::bad_request(
            "after must be a next_after returned by this view",
        ));
    }
    let around = around_ask(&query)?;
    let show_system = system_wanted(query.include_system);
    let (limit, request, (channel, mut page), around, classification) = match around {
        // `#2426`: a message and its neighbours, from this server's copy alone.
        Some((target, below, above)) => {
            let limit = below.saturating_add(above).saturating_add(1);
            let request = crate::threads::TimelineRequest {
                view: query.view,
                thread_id: None,
                before: None,
                after: None,
                limit,
            };
            // `#3453`: around classes and filters in ops, where the returned
            // messages can be observed before `held` is decided, and carries
            // the classification back so this route still loads one.
            let (channel, page, around, classification) = ops::timeline_around(
                &state,
                caller,
                &channel_id,
                query.view,
                &target,
                (below, above),
                show_system,
            )
            .await?;
            (
                limit,
                request,
                (channel, page),
                Some(around),
                classification,
            )
        }
        None => {
            let limit = state.effective_limit(query.limit).min(ops::MAX_PAGE);
            let request = crate::threads::TimelineRequest {
                view: query.view,
                thread_id: query.thread_id,
                before: query.before,
                after: query.after,
                limit,
            };
            // `#3204 vibe-talk-no-copy-dated-answer` (provisional): an
            // untagged or unknown-word HTTP timeline read is page-shaped,
            // so the server assigns it `page-untagged` here alone —
            // copy or pending at once, truthfully attributed upstream,
            // the access line keeping what arrived. Internal untagged
            // reads (recap, tools) never pass this handler and stay
            // in-band.
            // `#3470`: the classed read, so the copy counts for this view
            // before it formats a sentence about it. Its rows still come
            // back raw for the cursors, and the classification it carries
            // is the one the retain below reads.
            let (channel, page, classification) = if matches!(
                crate::read_reason::ReadReason::current(),
                crate::read_reason::ReadReason::Untagged | crate::read_reason::ReadReason::Other
            ) {
                crate::read_reason::ReadReason::PageUntagged
                    .scope(ops::timeline_classed(
                        &state,
                        caller,
                        &channel_id,
                        &request,
                        show_system,
                    ))
                    .await?
            } else {
                ops::timeline_classed(&state, caller, &channel_id, &request, show_system).await?
            };
            (limit, request, (channel, page), None, classification)
        }
    };
    // `#2858`: stamped here, however the page was answered — upstream, cache, served or
    // around — from memory alone, because a held copy can lose the provider's notice and
    // the composer's title field must not depend on that sentence surviving.
    page.thread_container = state.chat.thread_container(&channel.id);
    // `#1608 agent-transcripts-timeline`, `#3453`: one classification for the
    // request, resolved before the copy counted anything and taught what
    // this page carries before anything is excluded, so the rows this view
    // leaves out go now. The transcript route above keeps its own page.
    exclude_classed(
        &mut page,
        request.view,
        &classification,
        show_system,
        request.thread_id.as_deref(),
    );
    // `#427 server-thread-hues`. Here beside the rendering, for its reason: this route's only
    // reader is the page. A write-scope read colours threads it is the first to meet; a
    // read-scope one only carries colours already assigned, and the page falls back for the rest.
    ops::attach_page_hues(&state, caller, &channel.id, &mut page).await;
    // `#3510`: annotation learns the thread keys, so it runs before a
    // body is drawn, and the stamp between them is what the page compares.
    let render_stamp = annotate_then_render(
        &state,
        caller,
        &channel,
        &request,
        &mut page,
        &classification,
    )
    .await;
    // `#222 unread-replies`. Main's newest page and its deltas also say which replies in its threads
    // are Done, which its own rows cannot: Main shows a root and none of its replies. Not on a step
    // back, whose roots are older than anything the reader is waiting on; not in a channel scoped
    // to one conversation, whose Main holds the replies themselves.
    let replies = request.view == crate::threads::TimelineView::Main
        && request.before.is_none()
        && around.is_none()
        && page.has_threads
        && page.thread.is_none();
    // `#1986 vibe-talk-one-page-complete-rows`: the thread facts this server can count, on the
    // page itself, so a thread row is complete on first render.
    let thread_facts =
        ops::attach_thread_facts(&state, &channel.id, &mut page, &classification, show_system)
            .await;
    let (dismissed, reply_dismissals) = ops::timeline_read_state(
        &state,
        caller,
        &channel.id,
        &page.messages,
        replies,
        &classification,
    )
    .await?;
    // `#206 pin-message`. One indexed lookup on every read, delta included: this is how a refresh
    // that is happening anyway tells the page whether another device changed the pins.
    let pins_revision = ops::pins_revision(&state, &channel.id).await;
    // `#240 reading-bookmark`. One indexed lookup too, for the same reason: this is how a page
    // learns the owner moved the bookmark on his other device.
    let bookmark = ops::bookmark_state(&state, &channel.id).await;
    Ok(no_store(Json(TimelineResponse {
        pins_revision,
        thread_pins_revision: thread_facts.thread_pins_revision,
        // `#2279`: from memory, no store read: the index is written through on every change.
        labels_revision: ops::labels_revision(&state),
        render_stamp: Some(render_stamp),
        channel_summary: thread_facts.channel_summary,
        newest_pins: thread_facts.newest_pins,
        bookmark,
        returned: page.messages.len() + page.threads.len(),
        channel,
        view: request.view,
        limit,
        page,
        dismissed,
        reply_dismissals,
        page_build: Some(crate::http::assets::page_build()),
        around,
        classification_pending: false,
        untrusted_content_notice: untrusted::NOTICE,
    })))
}

/// The `around` form of a timeline read, checked (`#2426 vibe-talk-sparse-loading-program`): the
/// target and how many neighbours to return older and newer, each defaulting to
/// [`AROUND_DEFAULT`] and clamped to [`ops::MAX_PAGE`]. `None` for an ordinary page read.
///
/// # Errors
///
/// A 400 for `around` beside `before` or `after`, in the Thread or Threads view, or naming no
/// message identifier; and for `below` or `above` without `around`.
fn around_ask(query: &TimelineQuery) -> Result<Option<(MessageId, u16, u16)>, ApiError> {
    let Some(target) = &query.around else {
        if query.below.is_some() || query.above.is_some() {
            return Err(ApiError::bad_request(
                "below and above are read only with around",
            ));
        }
        return Ok(None);
    };
    if query.before.is_some() || query.after.is_some() {
        return Err(ApiError::bad_request(
            "around cannot be given with before or after",
        ));
    }
    // A thread's page carries its root and summary, which the copy's rows alone do not rebuild;
    // the thread list is no scope's order at all.
    if matches!(
        query.view,
        crate::threads::TimelineView::Thread | crate::threads::TimelineView::Threads
    ) {
        return Err(ApiError::bad_request("around reads view=main or view=flat"));
    }
    if target.trim().is_empty() || target.len() > 1024 || target.chars().any(char::is_control) {
        return Err(ApiError::bad_request(
            "around must be a non-empty message identifier",
        ));
    }
    let side = |asked: Option<u16>| asked.unwrap_or(AROUND_DEFAULT).min(ops::MAX_PAGE);
    Ok(Some((
        MessageId(target.clone()),
        side(query.below),
        side(query.above),
    )))
}

/// Query parameters for a recap. `#717 vt-unread-recap`.
#[derive(Debug, Default, Deserialize)]
pub struct RecapQuery {
    /// Start of the window, inclusive, in milliseconds since the Unix epoch.
    pub since_ms: Option<i64>,
    /// End of the window, exclusive, in milliseconds since the Unix epoch. Default: now.
    pub until_ms: Option<i64>,
    /// The window of this many hours to now. Stands alone, as on `/page`.
    pub hours: Option<u64>,
    /// `true` to show this server's own system messages where they stand, marked
    /// (`#3468`; `#3453 vibe-talk-system-messages`). Absent or `false` hides them.
    /// Recap joins the flagged reads here rather than the always-excluded ones,
    /// because it isn't Discuss: it's a window an agent asked for, and it was
    /// the one agent-facing window still printing a whole day of infrastructure
    /// unasked. Unread excludes system traffic in either state.
    pub include_system: Option<bool>,
}

/// `GET /api/v1/channels/{channel_id}/recap` — a window of the channel's whole history, thread
/// replies included, oldest first and grouped by thread, every message tagged with the owner's
/// per-message Done state. READ scope; see [`ops::recap`].
pub async fn recap(
    State(state): State<AppState>,
    ReadScope(caller): ReadScope,
    Path(channel_id): Path<String>,
    Query(query): Query<RecapQuery>,
) -> Result<Response, ApiError> {
    let until_ms = query.until_ms.unwrap_or_else(ops::now_ms);
    let since_ms = match (query.hours, query.since_ms) {
        (Some(hours), None) => ops::hours_before(hours, until_ms)?,
        (None, Some(since)) => since,
        _ => {
            return Err(ApiError::bad_request(
                "give since_ms (until_ms optional), or hours alone",
            ));
        }
    };
    let response = ops::recap(
        &state,
        caller,
        &channel_id,
        since_ms,
        until_ms,
        system_wanted(query.include_system),
    )
    .await?;
    Ok(no_store(Json(response)))
}

/// Query parameters for a channel view's layout. `#2426` R5a.
#[derive(Debug, Default, Deserialize)]
pub struct ChannelLayoutQuery {
    /// `main` (the default) or `flat`; a thread's layout has its own route.
    #[serde(default)]
    pub view: crate::threads::TimelineView,
    /// A message of the view: the chunk is the messages older than it. Absent: the newest.
    pub before: Option<String>,
    /// How many messages the chunk carries: 2,000 unless given, at most 5,000.
    pub limit: Option<usize>,
    /// `true` to show this server's own system messages where they stand, marked
    /// (`#3453 vibe-talk-system-messages`). Absent or `false` hides them.
    pub include_system: Option<bool>,
}

/// `GET /api/v1/channels/{channel_id}/layout` — one chunk of a channel view's messages, newest
/// first, each with its id, time, author, the stored body's size and a word of flags, and the
/// view's counts, before any body. READ scope. Answered from this server's own copy alone: no
/// read of the chat service begins for it, inline or behind. See [`crate::channel_layout`].
pub async fn channel_layout(
    State(state): State<AppState>,
    ReadScope(_caller): ReadScope,
    Path(channel_id): Path<String>,
    Query(query): Query<ChannelLayoutQuery>,
) -> Result<Response, ApiError> {
    if !matches!(
        query.view,
        crate::threads::TimelineView::Main | crate::threads::TimelineView::Flat
    ) {
        return Err(ApiError::bad_request(
            "view must be main or flat (a thread has its own layout route)",
        ));
    }
    if let Some(before) = &query.before {
        if before.trim().is_empty() || before.len() > 1024 || before.chars().any(char::is_control) {
            return Err(ApiError::bad_request(
                "before must be a non-empty message identifier",
            ));
        }
    }
    let limit = query
        .limit
        .unwrap_or(crate::channel_layout::DEFAULT_LIMIT)
        .clamp(1, crate::channel_layout::MAX_LIMIT);
    let response = ops::channel_layout(
        &state,
        &channel_id,
        query.view,
        query.before,
        limit,
        system_wanted(query.include_system),
    )
    .await?;
    Ok(no_store(Json(response)))
}

/// Query parameters for a thread's layout. `#2385 vibe-talk-thread-open-layout-first`.
#[derive(Debug, Default, Deserialize)]
pub struct ThreadLayoutQuery {
    /// How many of the thread's newest replies to describe: the page's thread page (50) unless
    /// given, at most a timeline page's maximum.
    pub limit: Option<usize>,
    /// `true` to show this server's own system messages where they stand, marked
    /// (`#3453 vibe-talk-system-messages`). Absent or `false` hides them.
    pub include_system: Option<bool>,
}

/// `GET /api/v1/channels/{channel_id}/threads/{thread_id}/layout` — one thread's reply count and
/// one entry per reply this server holds (id, time, author, the stored body's size, what it is),
/// before any body. READ scope. Answered from this server's own copy alone: no read of the chat
/// service begins for it, inline or behind. See [`crate::thread_layout`].
pub async fn thread_layout(
    State(state): State<AppState>,
    ReadScope(_caller): ReadScope,
    Path((channel_id, thread_id)): Path<(String, String)>,
    Query(query): Query<ThreadLayoutQuery>,
) -> Result<Response, ApiError> {
    if thread_id.trim().is_empty()
        || thread_id.len() > 1024
        || thread_id.chars().any(char::is_control)
    {
        return Err(ApiError::bad_request(
            "thread_id must be a non-empty thread identifier",
        ));
    }
    let limit = query
        .limit
        .unwrap_or(crate::thread_layout::DEFAULT_LIMIT)
        .clamp(1, crate::thread_layout::MAX_LIMIT);
    let response = ops::thread_layout(
        &state,
        &channel_id,
        &thread_id,
        limit,
        system_wanted(query.include_system),
    )
    .await?;
    Ok(no_store(Json(response)))
}

/// Discuss is not available on this deployment's summariser backend. `catchup-side-agent`.
///
/// A distinguishable 503, never the bare summariser-not-configured: a deployment whose
/// summaries come from its ElevenLabs agent is fully configured for summaries, and the
/// answer has to say that this ONE feature needs `[summaries.llm]` rather than imply the
/// deployment is missing a summariser.
fn discuss_not_available() -> ApiError {
    ApiError::new(
        StatusCode::SERVICE_UNAVAILABLE,
        "discuss_not_available_on_this_backend",
        "Discuss needs the LLM summarizer backend ([summaries.llm]); the ElevenLabs agent \
         backend that serves this deployment's summaries does not provide it",
    )
}

/// WTF lookup is not available on this deployment's summariser backend.
/// `#2156 vibe-talk-wtf-glossary-lookup`.
fn glossary_not_available() -> ApiError {
    ApiError::new(
        StatusCode::SERVICE_UNAVAILABLE,
        "glossary_not_available_on_this_backend",
        "Glossary lookup needs the LLM summarizer backend ([summaries.llm]); the ElevenLabs \
         agent backend that serves this deployment's summaries does not provide it",
    )
}

fn glossary_source_view(
    source: &crate::glossary_dynamic::GlossarySource,
) -> crate::contract::GlossarySourceView {
    crate::glossary_grounding::source_view(source)
}

/// A blocking glossary task that didn't finish (`#3462`). The request
/// fails rather than answering from an empty snapshot, which would
/// call every definition grounded on the strength of a panic.
fn glossary_task_error(error: tokio::task::JoinError) -> ApiError {
    ApiError::new(
        StatusCode::INTERNAL_SERVER_ERROR,
        "glossary_check_failed",
        format!("the glossary dependency check did not finish: {error}"),
    )
}

/// `#3211` candidate/extract/delete bodies.
#[derive(Debug, Deserialize)]
pub struct GlossaryCandidateRequest {
    /// selected.
    pub selected: String,
    /// context.
    #[serde(default)]
    pub context: Option<String>,
    /// term.
    #[serde(default)]
    pub term: Option<String>,
    /// question_id.
    #[serde(default)]
    pub question_id: Option<String>,
    /// asked_ms.
    #[serde(default)]
    pub asked_ms: Option<i64>,
}

/// `POST .../glossary/candidate`: trim locally; only an uncertain span
/// (over four words, or a clumsy edge) is narrowed by the model.
pub async fn glossary_candidate_term(
    State(state): State<AppState>,
    _scope: WriteScope,
    Path(channel_id): Path<String>,
    Json(request): Json<GlossaryCandidateRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let _ = ops::allowed_channel(&state, &channel_id).await?;
    let context = request.context.unwrap_or_default();
    let local = crate::glossary_dynamic::candidate_term(&request.selected, &context);
    if !crate::glossary_dynamic::candidate_uncertain(&request.selected, &context) {
        return Ok(Json(
            serde_json::json!({"term": local, "why": "trimmed selection"}),
        ));
    }
    let (Some(summarizer), Some(_model)) = (
        state.catchup_summarizer.clone(),
        state.catchup_model.clone(),
    ) else {
        return Ok(Json(
            serde_json::json!({"term": local, "why": "no model; edit the candidate"}),
        ));
    };
    let prompt = format!(
        "The user dragged a rough selection around a term they don\'t understand in this text. The selection may include neighbouring words, articles, punctuation, or partial words from clumsy fingers; the unknown jargon term is near its centre. Expand a partial term to whole words using the context, drop neighbouring words. What term is the user asking about? State the term alone without any extra participles or context/sentence around it.\nSelection: {}\nContext: {}",
        request.selected.chars().take(500).collect::<String>(),
        context.chars().take(1000).collect::<String>()
    );
    let raw = summarizer
        .complete_prompt("", &prompt)
        .await
        .unwrap_or_default();
    let term = raw
        .lines()
        .next()
        .map(|t| {
            t.trim_matches(|c: char| c.is_whitespace() || "\"`".contains(c))
                .to_owned()
        })
        .filter(|t| !t.is_empty() && t.split_whitespace().count() <= 8)
        .unwrap_or(local);
    Ok(Json(serde_json::json!({"term": term, "why": "narrowed"})))
}

/// `POST .../glossary/delete`: retract a learned term's meanings and proposals (redo).
pub async fn glossary_delete(
    State(state): State<AppState>,
    _scope: WriteScope,
    Path(channel_id): Path<String>,
    Json(request): Json<GlossaryCandidateRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let _ = ops::allowed_channel(&state, &channel_id).await?;
    let term = request.term.unwrap_or(request.selected);
    // The migration, the scopes, the recording stamp and every
    // retraction under one lock in one blocking task (`#3456`): the
    // append waits for the store lock and syncs the store, so a hung
    // CLI holding that lock shouldn't also hold an async worker.
    // Collecting the scopes outside the lock left a meaning another
    // process had just filed standing, and so did stamping here, since
    // replay orders by the stamp rather than by who appended first and
    // a meaning stamped later could win the lock first. A
    // failure answers as one, too. An append refuses outright where the
    // pass ahead of it can't normalize the store, so discarding the
    // result turned every Delete on such a store into a silent no-op
    // that claimed it worked; the reader keeps the term and hears why.
    // The scope rule stays what it was — this channel's own scope beside
    // the legacy one — since whether a reader here may retract a meaning
    // every channel reads is a product call this fix doesn't make.
    if let Some(dir) = crate::glossary_dynamic::state_dir_of(state.config.storage.path.as_deref()) {
        let (held_term, held_channel) = (term.clone(), channel_id.clone());
        tokio::task::spawn_blocking(move || {
            crate::glossary_history::retract_term(
                &crate::glossary_dynamic::glossary_path(&dir),
                &held_term,
                &held_channel,
            )
        })
        .await
        .map_err(|error| {
            ApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                "glossary_delete_failed",
                format!("the glossary delete did not finish: {error}"),
            )
        })?
        .map_err(|error| {
            ApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                "glossary_delete_failed",
                format!("the glossary store didn't finish the deletion: {error}"),
            )
        })?;
    }
    Ok(Json(serde_json::json!({"deleted": true, "term": term})))
}

fn merged_cited_addresses(
    old: Option<&Vec<String>>,
    trusted: &std::collections::HashSet<String>,
) -> Option<Vec<String>> {
    old.map(|_| {
        let mut held: Vec<_> = trusted.iter().cloned().collect();
        held.sort();
        held
    })
}

/// `POST .../glossary/extract`: find a reply after the question and extract.
pub async fn glossary_extract(
    State(state): State<AppState>,
    _scope: WriteScope,
    Path(channel_id): Path<String>,
    Json(request): Json<GlossaryCandidateRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let _ = ops::allowed_channel(&state, &channel_id).await?;
    // `#3364`: an internal term isn't a typed search, so stray edge spaces in it
    // mustn't suddenly demand word boundaries.
    let term = request
        .term
        .clone()
        .unwrap_or_else(|| request.selected.clone())
        .trim()
        .to_owned();
    let found = crate::glossary_resolver::extract_reply(
        &state,
        Scope::Write,
        &channel_id,
        &term,
        request.question_id.as_deref(),
        request.asked_ms.unwrap_or(0),
        crate::glossary_resolver::Budget::reply(),
        &mut crate::glossary_resolver::Spend::default(),
    )
    .await
    .ok()
    .flatten();
    let Some(found) = found else {
        return Ok(Json(serde_json::json!({"state":"unresolved","term":term})));
    };
    // `#3462`: an agent's reply is a definition the popover shows, so
    // it answers for its dependencies the way a lookup does. The
    // node holds the definition that answered, which is a held one
    // where the race went that way.
    let grounding = match found.node.definition.clone() {
        Some(root) => Some(
            crate::glossary_grounding::for_definition(&state, &channel_id, root)
                .await
                .map_err(glossary_task_error)?,
        ),
        None => None,
    };
    Ok(Json(
        serde_json::json!({"state":"found","term":term,"definition":found.definition,"source":{"kind":"message","href":found.href,"label":"agent reply"},"grounding":grounding}),
    ))
}

/// One term's history as the page reads it. The top-level definition
/// stays the standing meaning, so linking and the panel's search keep
/// the shape they had while the dated meanings ride beside it.
fn glossary_term_view(
    term: &crate::glossary_history::TermHistory,
    origin: &str,
    grounding: crate::contract::GlossaryGroundingView,
) -> crate::contract::GlossaryTermView {
    let current = term.current();
    let use_view = |held: &crate::glossary_history::TermUse| crate::contract::GlossaryUseView {
        at_ms: held.at_ms,
        source: glossary_source_view(&held.source),
    };
    crate::contract::GlossaryTermView {
        term: term.term.clone(),
        definition: current
            .map(|one| one.event.definition.clone())
            .unwrap_or_default(),
        source: current
            .and_then(|one| one.event.site.as_ref())
            .map(glossary_source_view),
        origin: origin.to_owned(),
        case_sensitive: current.is_some_and(|one| one.event.case_sensitive),
        meanings: term
            .meanings
            .iter()
            .map(|one| crate::contract::GlossaryMeaningView {
                definition: one.event.definition.clone(),
                source: one.event.site.as_ref().map(glossary_source_view),
                origin: match one.event.origin {
                    crate::glossary_history::DefinitionOrigin::Reviewed => "reviewed",
                    crate::glossary_history::DefinitionOrigin::Learned => "dynamic",
                }
                .to_owned(),
                from_ms: one.from_ms,
                from_date: one.from_date.clone(),
                start_known: one.start_known,
                until_ms: one.until_ms,
                until_date: one.until_date.clone(),
                until_known: one.until_known,
                dependencies: one.event.dependencies.clone(),
                uses: one.uses.len(),
            })
            .collect(),
        proposals: term
            .proposals
            .iter()
            .map(|one| crate::contract::GlossaryProposalView {
                definition: one.definition.clone(),
                source: one.site.as_ref().map(glossary_source_view),
                signals: one
                    .signals
                    .iter()
                    .map(|signal| signal.as_str().to_owned())
                    .collect(),
                requires_person: one.requires_person,
            })
            .collect(),
        first_seen: term.first_seen().map(use_view),
        latest_seen: term.latest_seen().map(use_view),
        grounding,
    }
}

/// `GET /api/v1/glossary/terms` — every term the page renders as a glossary
/// link: reviewed entries first (they win), then dynamic ones.
/// `#2156 vibe-talk-wtf-glossary-lookup`. READ scope: definitions already
/// served to Discuss, plus reader-learned ones.
///
/// Learned rows need a real channel (`#3465`). The page always sends the
/// one it selected, empty before it has one, and omitting it used to serve
/// every channel's learned rows together — one project's slug glossing
/// another's words, which exact-channel scope exists to prevent. A
/// request without a channel therefore gets the reviewed defaults
/// alone, rather than an error a page that hasn't selected anything yet
/// would have to handle, and so does one naming spaces or a channel this
/// server doesn't hold: `channel=nope` isn't empty, so without the check
/// it would take the legacy learned rows through `for_channel` and pick
/// its reviewed entries from an empty label, which may not be the
/// defaults at all. A learned row whose source moved still serves here,
/// because the reader may want its history or want to delete it, but
/// `#3462` stopped it serving as known: every term carries the
/// server's bounded closure over the standing glossary, source checks
/// included, so the link in a message, the popover and the panel all
/// read one verdict instead of the metric calling a definition
/// ungrounded while this route linked it plain.
///
/// Each term carries its dated meanings, its pending proposals and the
/// uses this channel observed (`#3456`). The page needs the whole
/// history of a term it links, because the meaning inside an old
/// message is decided by that message's date and a second request per
/// tap would make the popover wait on the network for facts the term
/// list already had. The dated verdict is the exception, and it
/// doesn't make the popover wait: which meaning of a dependency stood
/// changes inside an interval, so no per-meaning verdict in this list
/// could be true of every message in it, and the popover draws the
/// definition from here at once while `glossary_grounding` answers
/// for the tapped instant. A reviewed term carries one undated meaning and
/// the learned proposals beside it: reviewed wins at every date, so a
/// prior learned meaning isn't offered under it. Uses travel as first
/// and latest seen plus a count per interval, since the endpoints
/// Daily records would otherwise grow this answer with chat volume.
pub async fn glossary_terms(
    State(state): State<AppState>,
    _scope: ReadScope,
    Query(query): Query<GlossaryTermsQuery>,
) -> Result<Response, ApiError> {
    let channel = query
        .channel
        .as_deref()
        .map(str::trim)
        .filter(|held| !held.is_empty() && state.channel(held).is_some());
    // The whole history, uses included, because the rows carry them —
    // and off the async worker (`#3462`), since parsing a uses file
    // that grows with Daily runs and replaying it per channel is file
    // work, not request work. A task that doesn't finish fails the
    // request rather than serving a glossary nobody read.
    let (history, mut dynamic, retracted) = {
        let (held_state, held_channel) = (state.clone(), channel.map(str::to_owned));
        tokio::task::spawn_blocking(move || {
            let history = held_channel.as_deref().and_then(|_| {
                crate::glossary_dynamic::state_dir_of(held_state.config.storage.path.as_deref())
                    .map(|dir| crate::glossary_history::load_history(&dir))
            });
            let (dynamic, retracted) = match (&history, held_channel.as_deref()) {
                (Some(history), Some(channel)) => (
                    history.for_channel(channel),
                    history.retracted_names(channel),
                ),
                _ => (Vec::new(), Vec::new()),
            };
            (history, dynamic, retracted)
        })
        .await
        .map_err(glossary_task_error)?
    };
    // Grouped once for the reviewed entries below, as `for_channel`
    // groups them for its own: asking per entry scanned every use the
    // server had observed, once per reviewed term (`#3456`).
    let mut uses = history
        .as_ref()
        .map(crate::glossary_history::History::grouped_uses)
        .unwrap_or_default();
    let reviewed = crate::glossary_resolver::reviewed_entries(&state, channel);
    // Before the rows are assembled, and over the entries they come
    // from (`#3462`): a verdict from a second read of the store could
    // be about a glossary this answer doesn't carry.
    let grounding = crate::glossary_grounding::standing(&state, &reviewed, &dynamic, &retracted)
        .await
        .map_err(glossary_task_error)?;
    let mut terms: Vec<crate::contract::GlossaryTermView> = Vec::new();
    for entry in &reviewed {
        let norm = crate::glossary_dynamic::normalize(&entry.term);
        // The learned history of a reviewed term contributes its
        // pending proposals and nothing else; uses come from the
        // channel's own observations either way.
        // Every match, not the first. `for_channel` returns one
        // history per norm, and this route shouldn't depend on that
        // alone for reviewed winning: a second history left behind
        // would link the learned gloss beside the reviewed one.
        let mut learned_proposals = Vec::new();
        dynamic.retain(|term| {
            if term.norm == norm {
                learned_proposals.extend(term.proposals.iter().cloned());
                false
            } else {
                true
            }
        });
        let term = crate::glossary_history::TermHistory::reviewed(
            entry,
            channel.map(str::to_owned),
            channel
                .and_then(|channel| uses.remove(&(channel.to_owned(), norm.clone())))
                .unwrap_or_default(),
            learned_proposals,
        );
        if let Some(held) = grounding.get(&norm) {
            terms.push(glossary_term_view(&term, "reviewed", held.clone()));
        }
    }
    for term in &dynamic {
        // A proposal without a meaning isn't a term the page links.
        if term.current().is_none() {
            continue;
        }
        if let Some(held) = grounding.get(&term.norm) {
            terms.push(glossary_term_view(term, "dynamic", held.clone()));
        }
    }
    Ok(Json(crate::contract::GlossaryTermsResponse { terms }).into_response())
}

/// Query of `GET /glossary/terms`.
#[derive(Debug, Default, Deserialize)]
pub struct GlossaryTermsQuery {
    /// The channel whose reviewed and learned terms the page should link.
    /// Absent, empty or not a channel this server holds serves the
    /// reviewed defaults alone.
    pub channel: Option<String>,
}

/// Query of `GET …/glossary/grounding`.
#[derive(Debug, Default, Deserialize)]
pub struct GlossaryGroundingQuery {
    /// The term to check, as the term list displayed it.
    pub term: Option<String>,
    /// The instant to select meanings at, in Unix milliseconds: the
    /// tapped message's. Absent checks the standing glossary.
    pub at_ms: Option<i64>,
}

/// `GET /api/v1/channels/{channel_id}/glossary/grounding` — whether one
/// term's dependencies held at one instant (`#3462 wtf-grounding-page`).
///
/// READ scope and cache only: it reads the dated events, checks the
/// sources against what this server still holds, and spends no
/// retrieval and no model call, so a tap can ask it where a lookup
/// couldn't. A term this channel's glossary doesn't hold, or holds
/// only as a proposal, is a 404 rather than a dangling verdict,
/// because there is no definition here to be dangling.
pub async fn glossary_grounding(
    State(state): State<AppState>,
    _scope: ReadScope,
    Path(channel_id): Path<String>,
    Query(query): Query<GlossaryGroundingQuery>,
) -> Result<Response, ApiError> {
    let _ = ops::allowed_channel(&state, &channel_id).await?;
    let term = query.term.as_deref().map(str::trim).unwrap_or_default();
    if term.is_empty() {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "term is required",
        ));
    }
    let (term, grounding) = crate::glossary_grounding::at(&state, &channel_id, term, query.at_ms)
        .await
        .map_err(glossary_task_error)?
        .ok_or_else(|| {
            ApiError::new(
                StatusCode::NOT_FOUND,
                "glossary_term_not_found",
                "this channel's glossary holds no such term with a meaning to check",
            )
        })?;
    Ok(Json(crate::contract::GlossaryGroundingResponse { term, grounding }).into_response())
}

/// Query of `GET …/glossary/understanding`.
#[derive(Debug, Default, Deserialize)]
pub struct GlossaryUnderstandingQuery {
    /// ET days to cover, 1 to 31. Absent is seven, the daily page's
    /// own window; anything else is refused rather than clamped, so
    /// a caller can't believe it asked for a month and read a week.
    pub days: Option<u32>,
}

/// `GET /api/v1/channels/{channel_id}/glossary/understanding` — what
/// this channel's recent Daily runs couldn't understand, term by
/// term (`#3457 understanding-metric-report`).
///
/// This is the drill-down behind the daily page's aggregate, and the
/// boundary between them is the point. The export that leaves the
/// deployment carries counts and versions alone, because whether
/// recurring term names may appear in a private report is still the
/// owner's decision; the names live here instead, behind the write
/// scope the Discuss record itself takes, for the person who has to
/// define them. Reading the records is file work over a history kept
/// whole, so it runs off the async worker, and each run's terms are
/// bounded with the remainder counted.
pub async fn glossary_understanding(
    State(state): State<AppState>,
    _scope: WriteScope,
    Path(channel_id): Path<String>,
    Query(query): Query<GlossaryUnderstandingQuery>,
) -> Result<Response, ApiError> {
    let _ = ops::allowed_channel(&state, &channel_id).await?;
    let days = query.days.unwrap_or(7);
    if !(1..=31).contains(&days) {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "days must be between 1 and 31",
        ));
    }
    let now_ms = crate::store::now_ms();
    let held_channel = channel_id.clone();
    let (records, torn_lines) = tokio::task::spawn_blocking(move || {
        crate::glossary_dynamic::state_dir_of(state.config.storage.path.as_deref()).map_or_else(
            || (Vec::new(), 0),
            |dir| {
                let (records, torn) = crate::understanding::read_records_counted(&dir);
                (
                    crate::understanding::drilldown_records(&records, &held_channel, days, now_ms),
                    torn,
                )
            },
        )
    })
    .await
    .map_err(glossary_task_error)?;
    const MAX_TERMS: usize = 100;
    let runs = records
        .iter()
        .map(|record| {
            let population = crate::understanding::population_of(record);
            let attention: Vec<_> = record
                .candidates
                .iter()
                .filter(|candidate| candidate.unknown || candidate.status != "grounded")
                .collect();
            crate::contract::GlossaryUnderstandingRunView {
                day: crate::understanding::report_day(record.period.1).unwrap_or_default(),
                period_start_ms: record.period.0,
                period_end_ms: record.period.1,
                outcome: population.outcome,
                truncated: population.truncated,
                measurement: population.measurement,
                unknowns_source: population.unknowns_source,
                extractor: record.extractor.clone(),
                attribution: crate::understanding::attribution_label(
                    record.attribution.as_ref(),
                    &record.model,
                ),
                shown_messages: record.denominators.shown_messages,
                unknown_terms: record.views.unknown_terms,
                candidates: record.denominators.candidates,
                terms_omitted: attention.len().saturating_sub(MAX_TERMS),
                terms: attention
                    .into_iter()
                    .take(MAX_TERMS)
                    .map(|candidate| crate::contract::GlossaryUnderstandingTermView {
                        term: candidate.term.clone(),
                        occurrences: candidate.occurrences,
                        unknown: candidate.unknown,
                        origin: candidate.origin.map(|origin| {
                            match origin {
                                crate::understanding::Origin::Reviewed => "reviewed",
                                crate::understanding::Origin::Learned => "learned",
                            }
                            .to_owned()
                        }),
                        status: candidate.status.clone(),
                        reason: candidate.reason.clone(),
                        in_warmup: candidate.in_warmup,
                    })
                    .collect(),
            }
        })
        .collect();
    Ok(Json(crate::contract::GlossaryUnderstandingResponse {
        days,
        runs,
        torn_lines,
    })
    .into_response())
}

/// Query of `POST …/glossary/lookup`: the operator probe (`#2232`).
#[derive(Debug, Default, Deserialize)]
pub struct GlossaryLookupQuery {
    /// `retrieval` (no model call) or `full`; honoured only with
    /// `[summaries] wtf_probe = true`.
    pub probe: Option<String>,
}

/// `POST /api/v1/channels/{channel_id}/glossary/lookup` — one WTF press:
/// resolve the selected words to a glossary term from cache-only evidence
/// and persist a dynamic entry. `#2156 vibe-talk-wtf-glossary-lookup`.
///
/// WRITE scope: it spends model calls — one, plus the seed's bounded
/// scope retry where the first chose context beside an eligible gloss
/// — and writes deployment state.
/// Cache-only: evidence comes from this server's message cache and its
/// already-fetched documents; the chat upstream is never called.
///
/// `#2232 vibe-talk-wtf-lookup-log-and-replay`: every press, whatever its
/// outcome, appends one record to the private lookup log
/// ([`crate::glossary_lookup_log`]) unless `[summaries] wtf_lookup_log` is
/// off. With `[summaries] wtf_probe` on, `?probe=retrieval|full` skips the
/// learned-entry short-circuit, never saves an entry, and answers with the
/// record as `diagnostics`; `retrieval` stops before the model.
pub async fn glossary_lookup(
    State(state): State<AppState>,
    _scope: WriteScope,
    Path(channel_id): Path<String>,
    Query(query): Query<GlossaryLookupQuery>,
    Json(body): Json<crate::contract::GlossaryLookupRequest>,
) -> Result<Response, ApiError> {
    use crate::glossary_lookup_log as lookup_log;
    let started = std::time::Instant::now();
    let probe = match query.probe.as_deref() {
        None | Some("") => None,
        Some(mode @ ("retrieval" | "full")) => {
            if !state.config.summaries.wtf_probe {
                return Err(ApiError::new(
                    StatusCode::FORBIDDEN,
                    "probe_disabled",
                    "glossary lookup probes need [summaries] wtf_probe = true on this server",
                ));
            }
            Some(if mode == "retrieval" {
                crate::glossary_resolver::Probe::Retrieval
            } else {
                crate::glossary_resolver::Probe::Full
            })
        }
        Some(_) => {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                "bad_request",
                "probe must be retrieval or full",
            ));
        }
    };
    let now = jiff::Timestamp::now();
    // The resolver owns what the words mean; this route keeps probe
    // admission, the log and the page contract (`#3452`).
    let mut resolution = crate::glossary_resolver::resolve(
        &state,
        &channel_id,
        &[crate::glossary_resolver::Seed {
            selected: body.selected.clone(),
            context: body.context.clone().unwrap_or_default(),
            message_id: body.message_id.clone(),
        }],
        crate::glossary_resolver::Budget::lookup(&state),
        crate::glossary_resolver::Policy::wtf(probe),
    )
    .await;
    let mut record = resolution.traces.remove(0);
    let seed = resolution.seeds.remove(0);
    // `#3462`: what the found definition leans on, checked over the
    // glossary the page links rather than the resolver's
    // exact-channel snapshot, so a legacy term the page links isn't
    // called missing here. The definition itself is taken as given,
    // because a probe filed nothing and an append can fail. No
    // dependency spends a retrieval or a model call: the press
    // already spent what it spends on the selected term, its one
    // bounded scope retry included where the scope gate proved that
    // call was needed. A check that
    // doesn't finish fails the request below rather than answering
    // without a verdict, and it waits for the record, since the press
    // really did spend what it spent whether or not its verdict
    // arrived.
    let grounding = match (seed.error.is_none(), seed.state) {
        (true, crate::glossary_resolver::SeedState::Found) => match resolution
            .nodes
            .get(&seed.key)
            .and_then(|node| node.definition.clone())
        {
            Some(root) => crate::glossary_grounding::for_definition(&state, &channel_id, root)
                .await
                .map(Some)
                .map_err(glossary_task_error),
            None => Ok(None),
        },
        _ => Ok(None),
    };
    let result = match (seed.error, grounding) {
        (Some(error), _) => Err(glossary_resolve_error(error)),
        (None, Err(error)) => Err(error),
        (None, Ok(grounding)) => Ok(crate::contract::GlossaryLookupResponse {
            // Unattempted travels as itself now (`#3462`). A press's
            // own budget covers its one term, so this is still the
            // honest name for a state the route shouldn't invent a
            // miss for.
            state: seed.state.as_str().to_owned(),
            term: seed.term,
            definition: seed.definition,
            source: seed.source.as_ref().map(glossary_source_view),
            cached: seed.cached,
            saved: seed.saved,
            reason: seed.reason,
            grounding,
        }),
    };
    record.ms.total = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    if let Err(error) = &result {
        if record.outcome.is_empty() {
            record.outcome = "error".to_owned();
            // The resolver's own code stands where it wrote one
            // (`#3463`): a press whose scope retry came back garbage
            // kept `scope_retry: true` and lost which way the retry
            // failed, because the API's code overwrote it here.
            if record.error.is_none() {
                record.error = Some(error.code.to_owned());
            }
        }
    }
    crate::glossary_lookup_log::file(&state, &mut record, now).await;
    let answer = result?;
    if probe.is_some() {
        Ok(Json(lookup_log::ProbeAnswer {
            answer,
            diagnostics: record,
        })
        .into_response())
    } else {
        Ok(Json(answer).into_response())
    }
}

/// One resolver failure as the API answers it. Daily shares it, so an
/// unattended failure record names the same code a press would see.
pub(super) fn glossary_resolve_error(error: crate::glossary_resolver::ResolveError) -> ApiError {
    use crate::glossary_resolver::ResolveError;
    match error {
        ResolveError::UnknownChannel => OpError::UnknownChannel.into(),
        ResolveError::BadSelection => ApiError::new(
            StatusCode::BAD_REQUEST,
            "bad_request",
            format!(
                "selected must be 1-{} words and at most {} characters",
                crate::glossary_dynamic::MAX_TERM_WORDS,
                crate::glossary_dynamic::MAX_SELECTION_CHARS
            ),
        ),
        ResolveError::NotAvailable => glossary_not_available(),
        ResolveError::Summarizer(other) => ApiError::from(OpError::Summarizer(other)),
    }
}

/// `prompt` with the channel's warm-up in front of it, and the warm-up
/// itself (`#3461`).
///
/// Assembly belongs to calibration. What stays here is the one policy the
/// HTTP layer owns: a channel named for daily summaries admits learned
/// entries to its warm-up, because that cycle exists so later summaries
/// know the terms, while an ordinary channel keeps them popover-only.
pub(super) async fn with_discuss_warmup(
    state: &AppState,
    channel_id: &str,
    prompt: &str,
) -> (String, crate::glossary_calibration::Warmup) {
    let include_learned = crate::glossary_dynamic::DYNAMIC_IN_WARMUP
        || super::daily::is_daily_channel(state, channel_id);
    let warmup =
        crate::glossary_calibration::discuss_warmup(state, channel_id, prompt, include_learned)
            .await;
    let joined = if warmup.text.is_empty() {
        prompt.to_owned()
    } else {
        format!("{}\n\n{prompt}", warmup.text)
    };
    (joined, warmup)
}

/// Whether two saved summaries are the same standing summary.
pub(super) fn same_summary(
    a: Option<&crate::contract::DiscussSummary>,
    b: &crate::contract::DiscussSummary,
) -> bool {
    a.is_some_and(|held| {
        held.created_ms == b.created_ms && held.view == b.view && held.text == b.text
    })
}

pub(super) fn discuss_conflict() -> ApiError {
    ApiError::new(
        StatusCode::CONFLICT,
        "discuss_record_changed",
        "this Discuss summary changed while the model was working; reopen it and try again",
    )
}

/// Unread ids that are genuinely new since `summary`. A daily summary covers
/// the unread messages in its day, so older unread messages aren't news it
/// missed; only messages from its period end onward count.
pub(super) fn new_unread_ids(
    summary: &crate::contract::DiscussSummary,
    fetched: &ops::CatchupFetch,
    built: &crate::catchup::BuiltContext,
) -> Vec<MessageId> {
    let covered: std::collections::HashSet<&str> =
        summary.covered_ids.iter().map(|id| id.as_str()).collect();
    let created: std::collections::HashMap<&str, i64> = fetched
        .messages
        .iter()
        .filter_map(|m| m.created_ms().map(|at| (m.id.as_str(), at)))
        .collect();
    built
        .unread_ids
        .iter()
        .filter(|id| !covered.contains(id.as_str()))
        .filter(|id| {
            summary.view != "daily"
                || created
                    .get(id.as_str())
                    .is_some_and(|at| *at >= summary.created_ms)
        })
        .cloned()
        .collect()
}

/// Query of `GET …/catchup/preview`: the scope, as the POST body's fields name it.
#[derive(Debug, Default, Deserialize)]
pub struct CatchupPreviewQuery {
    /// The thread to cover, whole; absent covers the channel itself.
    pub thread_id: Option<String>,
    /// Which channel view a channel read covers: `"flat"` (the default) or `"main"`.
    pub view: Option<String>,
}

/// The view a Discuss scope names, shared by the preview and the read itself.
///
/// `#1395 discuss-scope-binding`: a channel scope is global — All (`flat`)
/// and Main (`main`) are one scope, fetched the same way, so a Discuss
/// request's window (and the record keyed by channel alone) agrees from
/// either view. The requested name is still echoed in the answer.
fn catchup_view(
    thread_id: Option<&str>,
    view: Option<&str>,
) -> Result<(crate::threads::TimelineView, &'static str), ApiError> {
    use crate::threads::TimelineView;
    if thread_id.is_some() {
        return Ok((TimelineView::Thread, "thread"));
    }
    match view {
        None | Some("flat") => Ok((TimelineView::Flat, "flat")),
        Some("main") => Ok((TimelineView::Flat, "main")),
        // A saved daily summary (#3233) covers the channel flat. Update,
        // New summary and follow-ups over one are ordinary flat reads, and
        // the summary they save says "flat" again.
        Some("daily") => Ok((TimelineView::Flat, "flat")),
        Some(other) => Err(ApiError::bad_request(format!(
            "view is \"flat\" (the default) or \"main\", not {other:?}"
        ))),
    }
}

/// `GET /api/v1/channels/{channel_id}/catchup/preview` — the shape of one Discuss scope
/// before any model is asked (`discuss-summarize-button`): the cached window and its
/// unread set, for the panel's "last N unread since HH:MM" choice. Cache-only, like the
/// read itself; it spends no model call. WRITE scope, as the read's own scope: it settles
/// the owner's own read state on the way through [`ops::dismissed_within`].
pub async fn catchup_preview(
    State(state): State<AppState>,
    _scope: WriteScope,
    Path(channel_id): Path<String>,
    Query(query): Query<CatchupPreviewQuery>,
) -> Result<Response, ApiError> {
    if state.channel(&channel_id).is_none() {
        return Err(OpError::UnknownChannel.into());
    }
    let thread_id = query
        .thread_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty());
    let (view, view_name) = catchup_view(thread_id, query.view.as_deref())?;
    // `#1761`, `#3202`: a thread preview answers what is held and fetches
    // one missing page behind it, so a polling panel watches the held
    // count grow toward the thread's start and never waits on upstream.
    let fill = if thread_id.is_some() {
        ops::CatchupFill::Step
    } else {
        ops::CatchupFill::CacheOnly
    };
    let fetched = crate::read_reason::ReadReason::Discuss
        .scope(ops::catchup_fetch(
            &state,
            Scope::Write,
            ops::CatchupWindowRequest::view_or_thread(
                &channel_id,
                view,
                thread_id,
                state.config.summaries.catchup_window_messages,
            )
            .with_fill(fill),
        ))
        .await?;
    let owner = crate::owner::Owner::of(&state);
    let built = crate::catchup::build_context(&fetched.messages, &fetched.read, &owner);
    let by_id: std::collections::HashMap<&str, &Message> = fetched
        .messages
        .iter()
        .map(|message| (message.id.as_str(), message))
        .collect();
    let unread: Vec<crate::contract::CatchupUnreadRef> = built
        .unread_ids
        .iter()
        .filter_map(|id| by_id.get(id.as_str()))
        .map(|message| crate::contract::CatchupUnreadRef {
            id: message.id.clone(),
            at_ms: message.created_ms(),
            label: crate::catchup::catchup_label(message),
        })
        .collect();
    Ok(no_store(Json(crate::contract::CatchupPreview {
        channel: fetched.channel,
        thread_id: thread_id.map(str::to_owned),
        view: view_name.to_owned(),
        window: crate::contract::CatchupWindow {
            count: fetched.messages.len(),
            unread_count: unread.len(),
            read_count: fetched.messages.len().saturating_sub(unread.len()),
            from_id: fetched.messages.first().map(|message| message.id.clone()),
            through_id: fetched.messages.last().map(|message| message.id.clone()),
            truncated: fetched.truncation.is_truncated(),
            noise_hidden: fetched.noise_hidden,
            system_hidden: fetched.system_hidden,
            fetch_blocked: fetched.fetch_blocked,
        },
        unread,
        fetch_pending: fetched.fetch_pending,
    })))
}

/// `POST /api/v1/channels/{channel_id}/catchup` — one Discuss read: the side agent over the
/// channel's newest window (or one whole thread), in one model call. `catchup-side-agent`.
///
/// WRITE scope: it spends a model call and settles the owner's own read state on the way, as
/// every read through [`ops::dismissed_within`] does. Slice 1 is one-shot and stores
/// nothing: no transcript, no follow-ups, no synced prompt override — the shipped default
/// instruction, hard-wired.
pub async fn catchup(
    State(state): State<AppState>,
    _scope: WriteScope,
    Path(channel_id): Path<String>,
    Json(body): Json<crate::contract::CatchupRequest>,
) -> Result<Response, ApiError> {
    let began = std::time::Instant::now();
    // The allowlist before the backend question, so an unknown channel is a 404 whatever is
    // configured — the handler order every channel route here keeps.
    if state.channel(&channel_id).is_none() {
        return Err(OpError::UnknownChannel.into());
    }
    let Some(agent) = state.catchup_summarizer.clone() else {
        return Err(discuss_not_available());
    };
    let thread_id = body
        .thread_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty());
    let (view, view_name) = catchup_view(thread_id, body.view.as_deref())?;
    let context_began = std::time::Instant::now();
    // `#1761`: a whole-thread read fills its missing older pages first.
    let fill = if thread_id.is_some() {
        ops::CatchupFill::All
    } else {
        ops::CatchupFill::CacheOnly
    };
    // The panel's bound (`discuss-summarize-button`) and an explicitly named
    // uncovered set (`#1843`) ride in the request, so the fetch applies both
    // rather than this handler retaining its way down to them.
    let fetched = crate::read_reason::ReadReason::Discuss
        .scope(ops::catchup_fetch(
            &state,
            Scope::Write,
            ops::CatchupWindowRequest::view_or_thread(
                &channel_id,
                view,
                thread_id,
                state.config.summaries.catchup_window_messages,
            )
            .with_fill(fill)
            .bounded(body.since_ms, body.message_ids.as_deref()),
        ))
        .await?;
    let owner = crate::owner::Owner::of(&state);
    let mut built = crate::catchup::build_context(&fetched.messages, &fetched.read, &owner);
    let (prompt, warmup) = with_discuss_warmup(&state, &channel_id, &built.prompt).await;
    let warmup_chars = warmup.text.chars().count();
    let warmup_fingerprint = warmup.fingerprint;
    let warmup = warmup.text;
    built.prompt = prompt;
    let system = crate::catchup::effective_system_prompt(None);
    let context_ms = u64::try_from(context_began.elapsed().as_millis()).unwrap_or(u64::MAX);
    // Cache-only (`#1348 discuss-cache-only`): a window the cache holds nothing of is
    // answered saying so, with no model call — never a fetch to fill it.
    let held_nothing = fetched.messages.is_empty();
    let mut chunked = false;
    let model_began = std::time::Instant::now();
    let mut completed: Option<crate::summarize::CallWinner> = None;
    let raw = if held_nothing {
        if fetched.system_hidden > 0 {
            // Not "holds nothing": the cache held the exchange, and
            // the window's coverage count names it (`#3467`).
            "Everything this window held was vibe-talk's own system traffic, which \
             Discuss leaves out."
                .to_owned()
        } else if thread_id.is_some() {
            "This server's cache holds nothing of this thread yet. Open it once so the \
             server holds it, then Discuss."
                .to_owned()
        } else {
            "This server's cache holds nothing of this channel yet.".to_owned()
        }
    } else {
        // `#1761`: a window too large for one call is summarized in ordered
        // chunks, then merged — every message covered by exactly one chunk.
        let chunks = crate::catchup::chunk_contexts(&fetched.messages, &fetched.read, &owner);
        if chunks.len() <= 1 {
            let done = agent
                .complete_prompt_with_meta(&system, &built.prompt)
                .await
                .map_err(|error| match error {
                    // A backend with no free-form prompt in the side-agent seat is the same
                    // deployment fact as no side agent at all, and gets the same clear answer.
                    crate::summarize::SummaryError::NotConfigured(_) => discuss_not_available(),
                    other => ApiError::from(OpError::Summarizer(other)),
                })?;
            completed = Some(done.winner());
            done.text
        } else {
            chunked = true;
            let mut answers: Vec<String> = Vec::with_capacity(chunks.len());
            for (index, chunk) in chunks.iter().enumerate() {
                let prompt = if index == 0 && !warmup.is_empty() {
                    format!("{warmup}\n\n{}", chunk.prompt)
                } else {
                    chunk.prompt.clone()
                };
                let done = agent
                    .complete_prompt_with_meta(&system, &prompt)
                    .await
                    .map_err(|error| match error {
                        crate::summarize::SummaryError::NotConfigured(_) => discuss_not_available(),
                        other => ApiError::from(OpError::Summarizer(other)),
                    })?;
                // The saved summary's stamp names the merge, which
                // wrote the text a reader sees. A chunk that fell
                // over to another provider still shaped what the
                // merge could cite, so its winner goes to the log
                // rather than being discarded (`#3457`).
                tracing::info!(
                    channel = %channel_id,
                    chunk = index,
                    winner = %done.winner().label(),
                    "discuss chunk answered"
                );
                answers.push(done.text);
            }
            let done = agent
                .complete_prompt_with_meta(
                    &system,
                    &crate::catchup::merge_prompt(&answers, fetched.messages.len()),
                )
                .await
                .map_err(|error| match error {
                    crate::summarize::SummaryError::NotConfigured(_) => discuss_not_available(),
                    other => ApiError::from(OpError::Summarizer(other)),
                })?;
            completed = Some(done.winner());
            done.text
        }
    };
    let model_ms = if held_nothing {
        0
    } else {
        u64::try_from(model_began.elapsed().as_millis()).unwrap_or(u64::MAX)
    };
    let provider = state.link_provider_key(&fetched.channel);
    let (raw, unknown_terms) = {
        let (raw, parsed) = crate::catchup::split_unknown_terms(&raw);
        (raw, parsed.terms)
    };
    // `#1395 discuss-scope-binding` (Slack 017, cache-only per owner rule
    // 414): a citation outside the window that the cache still resolves
    // stays a link, marked out-of-scope; only ids that resolve to nothing
    // are dropped. The lookup is the cache alone, with no thread named — no
    // provider call is made or begun.
    let outside_ids = crate::catchup::outside_cited_ids(&raw, &fetched.messages);
    // `#3467`: an id the model named from outside the window resolves
    // through the fetch's own classification, so an envelope can't
    // re-enter the packet through the cache lookup.
    let cached =
        ops::catchup_outside_messages(&state, Scope::Write, &fetched, &outside_ids).await?;
    // The bounded fetch is citable whole — read, owner and bridge warnings
    // included — and the view echoes the request, so Main links `v=main`
    // even though the fetch was flat.
    let crate::catchup::AnswerPacket {
        text,
        cited_ids,
        trusted,
        footer_links,
    } = crate::catchup::answer_packet(
        &raw,
        &fetched.messages,
        &owner,
        crate::catchup::CiteScope {
            provider: &provider,
            channel: &channel_id,
            view: view_name,
            scope_thread: thread_id,
        },
        crate::catchup::AnswerPolicies {
            outside: crate::catchup::OutsideCites::CacheResolved(&cached),
            owner: crate::catchup::OwnerCites::Flag,
            footer: crate::catchup::Footer::Unread(&built.unread_ids),
        },
    );
    // `#3232`: no coverage sentence here. It counted fetched messages,
    // noise included, beside the page's unread count, and nothing said
    // which was which; the window carries both and the page prints one line.
    let _ = chunked;
    let text_html = crate::render::body_html_catchup(
        &text,
        crate::render::markup_for(&state.config, &fetched.channel),
        &trusted,
    );
    let stamp = crate::contract::CatchupStamp {
        context_ms,
        model_ms,
        first_token_ms: None,
        total_ms: u64::try_from(began.elapsed().as_millis()).unwrap_or(u64::MAX),
        input_tokens: None,
        output_tokens: None,
        input_chars: if held_nothing {
            0
        } else {
            system.chars().count() + built.prompt.chars().count()
        },
        output_chars: text.chars().count(),
        unknown_term_count: unknown_terms.len(),
    };
    tracing::info!(
        channel = %channel_id,
        thread = thread_id.unwrap_or(""),
        view = view_name,
        context_ms = stamp.context_ms,
        model_ms = stamp.model_ms,
        total_ms = stamp.total_ms,
        input_chars = stamp.input_chars,
        output_chars = stamp.output_chars,
        window = fetched.messages.len(),
        unread = built.unread_ids.len(),
        unknown_term_count = stamp.unknown_term_count,
        unknown_terms = %unknown_terms.join(", "),
        warmup_chars = warmup_chars,
        warmup_fingerprint = warmup_fingerprint,
        "discuss catch-up answered"
    );
    if state.config.summaries.catchup_unknown_terms_log {
        if let Some(state_dir) =
            crate::unknown_terms_log::state_dir_of(state.config.storage.path.as_deref())
        {
            let scope = match thread_id {
                Some(t) => format!("{channel_id}/thread:{t}"),
                None => channel_id.clone(),
            };
            let model = completed
                .as_ref()
                .and_then(|held| held.model.clone())
                .unwrap_or_default();
            let record = crate::unknown_terms_log::UnknownTermsRecord {
                time: jiff::Timestamp::now().to_string(),
                scope,
                model,
                unknown_terms: unknown_terms.clone(),
                unknown_term_count: unknown_terms.len(),
                warmup_fingerprint,
            };
            let path = crate::unknown_terms_log::log_path(&state_dir);
            if let Err(error) = crate::unknown_terms_log::append_record(
                &path,
                &record,
                crate::unknown_terms_log::DEFAULT_MAX_BYTES,
            ) {
                tracing::warn!(error = %error, path = %path.display(), "unknown-terms log append failed");
            }
        }
    }
    let window = crate::contract::CatchupWindow {
        count: fetched.messages.len(),
        unread_count: built.unread_ids.len(),
        read_count: fetched
            .messages
            .len()
            .saturating_sub(built.unread_ids.len()),
        from_id: fetched.messages.first().map(|message| message.id.clone()),
        through_id: fetched.messages.last().map(|message| message.id.clone()),
        truncated: fetched.truncated(),
        noise_hidden: fetched.noise_hidden,
        system_hidden: fetched.system_hidden,
        fetch_blocked: fetched.fetch_blocked,
    };
    // A window that held nothing called no model, so the server's
    // own words carry no provider's name (`#3457` review).
    // `active_backend` used to fill one in from whichever entry
    // happened to be standing, and an unnamed winner likewise stays
    // unnamed: the panel draws the backend alone rather than the
    // configured model standing in for a call it may not have
    // answered.
    let (backend, dialect, model) = match completed {
        Some(held) => (held.backend, held.dialect, held.model.unwrap_or_default()),
        None => (String::new(), None, String::new()),
    };
    // Save the record (`discuss-transcript-persist`): this summary becomes the top,
    // the one it replaces collapses into the timeline. Best-effort beside the answer —
    // a deployment without a store still gets its summary, and says so in the log.
    if !held_nothing {
        let summary = crate::contract::DiscussSummary {
            view: view_name.to_owned(),
            since_ms: body.since_ms,
            window: window.clone(),
            covered_ids: built.unread_ids.clone(),
            cited_ids: cited_ids.clone(),
            cited_addresses: Some({
                let mut held: Vec<_> = trusted.iter().cloned().collect();
                held.sort();
                held
            }),
            fresh_ids: Vec::new(),
            markable_ids: built.markable_ids.clone(),
            footer_links: footer_links.clone(),
            text: text.clone(),
            text_html: text_html.clone(),
            unknown_terms: unknown_terms.clone(),
            backend: backend.clone(),
            dialect: dialect.clone(),
            model: model.clone(),
            stamp: stamp.clone(),
            created_ms: crate::store::now_ms(),
        };
        let channel_key = crate::model::ChannelId(channel_id.clone());
        let thread_key = thread_id.unwrap_or("");
        let lock = state.discuss_record_lock(&channel_id, thread_key);
        let _guard = lock.lock().await;
        match state.store.discuss_record(&channel_key, thread_key).await {
            Ok(mut record) => {
                let record = record.get_or_insert_with(Default::default);
                if let Some(old) = record.current_summary.take() {
                    record
                        .timeline
                        .push(crate::contract::DiscussEntry::Summary {
                            summary: Box::new(old),
                        });
                }
                record.current_summary = Some(summary);
                if let Err(error) = state
                    .store
                    .put_discuss_record(&channel_key, thread_key, record)
                    .await
                {
                    tracing::warn!(%error, "discuss record not saved (put)");
                }
            }
            Err(error) => {
                tracing::warn!(%error, "discuss record not saved (read)");
            }
        }
    }
    Ok(no_store(Json(crate::contract::CatchupResponse {
        channel: fetched.channel,
        thread_id: thread_id.map(str::to_owned),
        view: view_name.to_owned(),
        window,
        unread_ids: built.unread_ids,
        markable_ids: built.markable_ids,
        footer_links,
        cited_ids,
        fresh_ids: Vec::new(),
        text,
        text_html,
        unknown_terms,
        backend,
        dialect,
        model,
        stamp,
    })))
}

/// `GET /api/v1/channels/{channel_id}/catchup/record` — the saved Discuss record
/// (`discuss-transcript-persist`): reopening draws it and asks nothing. WRITE scope,
/// as the read's: transcripts are the owner's own words and answers.
pub async fn catchup_record(
    State(state): State<AppState>,
    _scope: WriteScope,
    Path(channel_id): Path<String>,
    Query(query): Query<CatchupPreviewQuery>,
) -> Result<Response, ApiError> {
    if state.channel(&channel_id).is_none() {
        return Err(OpError::UnknownChannel.into());
    }
    let thread_id = query
        .thread_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty());
    // The view is validated as the read's is, though the record is keyed by scope alone.
    let _ = catchup_view(thread_id, query.view.as_deref())?;
    let channel_key = crate::model::ChannelId(channel_id.clone());
    let record = state
        .store
        .discuss_record(&channel_key, thread_id.unwrap_or(""))
        .await
        .map_err(|error| match error {
            crate::store::StoreError::Unavailable(_) => ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "storage_not_configured",
                "Discuss records need a configured store".to_owned(),
            ),
            other => ApiError::from(OpError::Store(other)),
        })?;
    // The banner's counts (`discuss-summary-staleness-update`, owner go on the banner
    // alone): the saved covered set against the cache's current unread/read, cache-only.
    let staleness = match record
        .as_ref()
        .and_then(|held| held.current_summary.as_ref())
    {
        Some(summary) => {
            let (view, _name) = catchup_view(thread_id, query.view.as_deref())?;
            let fetched = crate::read_reason::ReadReason::Discuss
                .scope(ops::catchup_fetch(
                    &state,
                    Scope::Write,
                    ops::CatchupWindowRequest::view_or_thread(
                        &channel_id,
                        view,
                        thread_id,
                        state.config.summaries.catchup_window_messages,
                    ),
                ))
                .await?;
            let owner = crate::owner::Owner::of(&state);
            let built = crate::catchup::build_context(&fetched.messages, &fetched.read, &owner);
            Some(crate::contract::CatchupStaleness {
                new_unread: new_unread_ids(summary, &fetched, &built).len(),
                marked_read: summary
                    .covered_ids
                    .iter()
                    .filter(|id| fetched.read.contains(id))
                    .count(),
            })
        }
        None => None,
    };
    Ok(no_store(Json(crate::contract::CatchupRecordResponse {
        exists: record.is_some(),
        thread_id: thread_id.map(str::to_owned),
        current_summary: record.clone().and_then(|held| held.current_summary),
        timeline: record.map(|held| held.timeline).unwrap_or_default(),
        staleness,
    })))
}

/// `POST /api/v1/channels/{channel_id}/catchup/update` — one incremental
/// Update (`#1388 discuss-summary-staleness-update`, landing 2): one
/// cache-only model call over only the messages new since the saved summary
/// (unread now and not in its covered set), with the old summary text as
/// context. The merged summary keeps the old text (the page strikes what is
/// read, landing 1), appends the new sections — their cited ids saved as
/// `fresh_ids`, drawn green until read or the next Update — and becomes the
/// record's top; the timeline is untouched, so a reopen shows the same
/// thing. Nothing new costs no model call, and still clears the green.
/// WRITE scope, as the read's.
pub async fn catchup_update(
    State(state): State<AppState>,
    _scope: WriteScope,
    Path(channel_id): Path<String>,
    Json(body): Json<crate::contract::CatchupUpdateRequest>,
) -> Result<Response, ApiError> {
    let began = std::time::Instant::now();
    if state.channel(&channel_id).is_none() {
        return Err(OpError::UnknownChannel.into());
    }
    let Some(agent) = state.catchup_summarizer.clone() else {
        return Err(discuss_not_available());
    };
    let thread_id = body
        .thread_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty());
    let channel_key = crate::model::ChannelId(channel_id.clone());
    let thread_key = thread_id.unwrap_or("");
    let mut record = state
        .store
        .discuss_record(&channel_key, thread_key)
        .await
        .map_err(|error| match error {
            crate::store::StoreError::Unavailable(_) => ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "storage_not_configured",
                "Discuss records need a configured store".to_owned(),
            ),
            other => ApiError::from(OpError::Store(other)),
        })?
        .unwrap_or_default();
    let Some(summary) = record.current_summary.clone() else {
        return Err(ApiError::bad_request(
            "nothing to update yet: Summarize first, then Update".to_owned(),
        ));
    };
    if summary.view == "daily" {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "discuss_daily_summary",
            "a daily summary covers its stated day; use New summary for what arrived since",
        ));
    }
    let (view, view_name) = catchup_view(thread_id, Some(summary.view.as_str()))?;
    let context_began = std::time::Instant::now();
    let fetched = crate::read_reason::ReadReason::Discuss
        .scope(ops::catchup_fetch(
            &state,
            Scope::Write,
            ops::CatchupWindowRequest::view_or_thread(
                &channel_id,
                view,
                thread_id,
                state.config.summaries.catchup_window_messages,
            ),
        ))
        .await?;
    let owner = crate::owner::Owner::of(&state);
    let built = crate::catchup::build_context(&fetched.messages, &fetched.read, &owner);
    let context_ms = u64::try_from(context_began.elapsed().as_millis()).unwrap_or(u64::MAX);
    let covered: std::collections::HashSet<&str> =
        summary.covered_ids.iter().map(|id| id.as_str()).collect();
    let delta_ids: Vec<MessageId> = new_unread_ids(&summary, &fetched, &built);
    // Nothing new: no model call. The Update still clears the green.
    if delta_ids.is_empty() {
        let mut cleared = summary.clone();
        let had_fresh = !cleared.fresh_ids.is_empty();
        cleared.fresh_ids = Vec::new();
        if had_fresh {
            let lock = state.discuss_record_lock(&channel_id, thread_key);
            let _guard = lock.lock().await;
            record = state
                .store
                .discuss_record(&channel_key, thread_key)
                .await
                .map_err(|error| ApiError::from(OpError::Store(error)))?
                .unwrap_or_default();
            if !same_summary(record.current_summary.as_ref(), &summary) {
                return Err(discuss_conflict());
            }
            record.current_summary = Some(cleared.clone());
            state
                .store
                .put_discuss_record(&channel_key, thread_key, &record)
                .await
                .map_err(|error| ApiError::from(OpError::Store(error)))?;
        }
        return Ok(no_store(Json(crate::contract::CatchupResponse {
            channel: fetched.channel,
            thread_id: thread_id.map(str::to_owned),
            view: view_name.to_owned(),
            window: cleared.window.clone(),
            unread_ids: cleared.covered_ids.clone(),
            markable_ids: cleared.markable_ids.clone(),
            footer_links: cleared.footer_links.clone(),
            cited_ids: cleared.cited_ids.clone(),
            fresh_ids: Vec::new(),
            text: cleared.text.clone(),
            text_html: cleared.text_html.clone(),
            unknown_terms: cleared.unknown_terms.clone(),
            backend: cleared.backend.clone(),
            dialect: cleared.dialect.clone(),
            model: cleared.model.clone(),
            stamp: crate::contract::CatchupStamp {
                context_ms,
                model_ms: 0,
                first_token_ms: None,
                total_ms: u64::try_from(began.elapsed().as_millis()).unwrap_or(u64::MAX),
                input_tokens: None,
                output_tokens: None,
                input_chars: 0,
                output_chars: 0,
                unknown_term_count: 0,
            },
        })));
    }
    let delta_set: std::collections::HashSet<MessageId> = delta_ids.iter().cloned().collect();
    let delta_messages: Vec<Message> = fetched
        .messages
        .iter()
        .filter(|message| delta_set.contains(&message.id))
        .cloned()
        .collect();
    let delta_built = crate::catchup::build_context(&delta_messages, &fetched.read, &owner);
    let (mut prompt, _) = with_discuss_warmup(&state, &channel_id, &delta_built.prompt).await;
    prompt.push_str(
        "\n\nThe summary you gave most recently (background: keep it, report only what is new):\n",
    );
    prompt.push_str(&summary.text);
    let system = crate::catchup::effective_system_prompt(None);
    let model_began = std::time::Instant::now();
    let completion = agent
        .complete_prompt_with_meta(&system, &prompt)
        .await
        .map_err(|error| match error {
            crate::summarize::SummaryError::NotConfigured(_) => discuss_not_available(),
            other => ApiError::from(OpError::Summarizer(other)),
        })?;
    let raw = completion.text.clone();
    let delta_winner = completion.winner();
    let model_ms = u64::try_from(model_began.elapsed().as_millis()).unwrap_or(u64::MAX);
    let (raw, delta_terms) = {
        let (raw, parsed) = crate::catchup::split_unknown_terms(&raw);
        (raw, parsed.terms)
    };
    // The delta alone is citable, so an old covered, read or
    // fetched-but-not-delta message counts as outside: the cache resolves
    // it below with no thread named, and it lands in the fresh and merged
    // cited sets without reaching the footer. The owner can only arrive
    // that way too, since a delta holds none of his messages.
    let outside_ids = crate::catchup::outside_cited_ids(&raw, &delta_messages);
    // `#3467`: an id the model named from outside the window resolves
    // through the fetch's own classification, so an envelope can't
    // re-enter the packet through the cache lookup.
    let cached =
        ops::catchup_outside_messages(&state, Scope::Write, &fetched, &outside_ids).await?;
    let provider = state.link_provider_key(&fetched.channel);
    let crate::catchup::AnswerPacket {
        text: delta_text,
        cited_ids: delta_cited,
        mut trusted,
        footer_links: delta_links,
    } = crate::catchup::answer_packet(
        &raw,
        &delta_messages,
        &owner,
        crate::catchup::CiteScope {
            provider: &provider,
            channel: &channel_id,
            view: view_name,
            scope_thread: thread_id,
        },
        crate::catchup::AnswerPolicies {
            outside: crate::catchup::OutsideCites::CacheResolved(&cached),
            owner: crate::catchup::OwnerCites::Flag,
            footer: crate::catchup::Footer::Unread(&delta_built.unread_ids),
        },
    );
    trusted.extend(summary.cited_addresses.iter().flatten().cloned());
    let delta_html = crate::render::body_html_catchup(
        &delta_text,
        crate::render::markup_for(&state.config, &fetched.channel),
        &trusted,
    );
    let nothing_new = delta_text.trim() == "Nothing new since you last read this.";
    // The stamp names whoever wrote the standing text (`#3457`
    // review). A delta that found nothing new keeps that text
    // whole, so stamping it with the delta call's provider made one
    // provider's words read as another's after a quota switch;
    // New-summary already got this right under the same condition.
    // A merged summary does carry the delta, and keeps the delta's
    // winner, as it did before.
    let (backend, dialect, model) = if nothing_new {
        (
            summary.backend.clone(),
            summary.dialect.clone(),
            summary.model.clone(),
        )
    } else {
        (
            delta_winner.backend,
            delta_winner.dialect,
            delta_winner.model.unwrap_or_default(),
        )
    };
    let (text, text_html, fresh_ids) = if nothing_new {
        (summary.text.clone(), summary.text_html.clone(), Vec::new())
    } else {
        let merged_text = summary
            .cited_addresses
            .is_some()
            .then(|| crate::catchup::merge_product_ops(&summary.text, &delta_text))
            .flatten();
        let text = merged_text
            .clone()
            .unwrap_or_else(|| format!("{}\n\n{}", summary.text, delta_text));
        let text_html = if merged_text.is_some() {
            crate::render::body_html_catchup(
                &text,
                crate::render::markup_for(&state.config, &fetched.channel),
                &trusted,
            )
        } else if !summary.text_html.is_empty() && !delta_html.is_empty() {
            format!("{}{}", summary.text_html, delta_html)
        } else if delta_html.is_empty() {
            summary.text_html.clone()
        } else {
            String::new()
        };
        (text, text_html, delta_cited.clone())
    };
    let merged_covered: Vec<MessageId> = summary
        .covered_ids
        .iter()
        .cloned()
        .chain(
            delta_ids
                .iter()
                .filter(|id| !covered.contains(id.as_str()))
                .cloned(),
        )
        .collect();
    let mut merged_cited: Vec<MessageId> = summary.cited_ids.clone();
    for id in &delta_cited {
        if !merged_cited.contains(id) {
            merged_cited.push(id.clone());
        }
    }
    let mut merged_markable: Vec<MessageId> = summary.markable_ids.clone();
    for id in &delta_built.markable_ids {
        if !merged_markable.contains(id) {
            merged_markable.push(id.clone());
        }
    }
    let mut merged_links: Vec<crate::contract::CatchupFooterLink> = summary.footer_links.clone();
    for link in delta_links {
        if merged_links.iter().any(|held| held.id == link.id) {
            continue;
        }
        merged_links.push(link);
    }
    let mut merged_terms: Vec<String> = summary.unknown_terms.clone();
    for term in &delta_terms {
        if !merged_terms.contains(term) {
            merged_terms.push(term.clone());
        }
    }
    let window = crate::contract::CatchupWindow {
        count: fetched.messages.len(),
        unread_count: built.unread_ids.len(),
        read_count: fetched
            .messages
            .len()
            .saturating_sub(built.unread_ids.len()),
        from_id: fetched.messages.first().map(|held| held.id.clone()),
        through_id: fetched.messages.last().map(|held| held.id.clone()),
        truncated: fetched.truncated(),
        noise_hidden: fetched.noise_hidden,
        system_hidden: fetched.system_hidden,
        fetch_blocked: fetched.fetch_blocked,
    };
    let stamp = crate::contract::CatchupStamp {
        context_ms,
        model_ms,
        first_token_ms: None,
        total_ms: u64::try_from(began.elapsed().as_millis()).unwrap_or(u64::MAX),
        input_tokens: None,
        output_tokens: None,
        input_chars: system.chars().count() + prompt.chars().count(),
        output_chars: delta_text.chars().count(),
        unknown_term_count: delta_terms.len(),
    };
    let merged = crate::contract::DiscussSummary {
        view: view_name.to_owned(),
        since_ms: summary.since_ms,
        window: window.clone(),
        covered_ids: merged_covered,
        cited_ids: merged_cited,
        cited_addresses: merged_cited_addresses(summary.cited_addresses.as_ref(), &trusted),
        fresh_ids,
        markable_ids: merged_markable,
        footer_links: merged_links,
        text,
        text_html,
        unknown_terms: merged_terms,
        backend: backend.clone(),
        dialect: dialect.clone(),
        model: model.clone(),
        stamp: stamp.clone(),
        created_ms: crate::store::now_ms(),
    };
    {
        let lock = state.discuss_record_lock(&channel_id, thread_key);
        let _guard = lock.lock().await;
        record = state
            .store
            .discuss_record(&channel_key, thread_key)
            .await
            .map_err(|error| ApiError::from(OpError::Store(error)))?
            .unwrap_or_default();
        if !same_summary(record.current_summary.as_ref(), &summary) {
            return Err(discuss_conflict());
        }
        record.current_summary = Some(merged.clone());
        state
            .store
            .put_discuss_record(&channel_key, thread_key, &record)
            .await
            .map_err(|error| ApiError::from(OpError::Store(error)))?;
    }
    Ok(no_store(Json(crate::contract::CatchupResponse {
        channel: fetched.channel,
        thread_id: thread_id.map(str::to_owned),
        view: view_name.to_owned(),
        window,
        unread_ids: merged.covered_ids.clone(),
        markable_ids: merged.markable_ids.clone(),
        footer_links: merged.footer_links.clone(),
        cited_ids: merged.cited_ids.clone(),
        fresh_ids: merged.fresh_ids.clone(),
        text: merged.text.clone(),
        text_html: merged.text_html.clone(),
        unknown_terms: merged.unknown_terms.clone(),
        backend,
        dialect,
        model,
        stamp,
    })))
}

/// `POST /api/v1/channels/{channel_id}/catchup/new-summary` — one fresh
/// summary (`#2073 vibe-talk-new-summary-button`) over only the messages
/// new since the saved summary (unread now and not in its covered set),
/// with no old summary text as context. The fresh summary becomes the
/// record's top and the previous summary joins the timeline as an earlier
/// summary, so a reopen shows both, oldest first. The body is the Update
/// body (`CatchupUpdateRequest`: the scope alone), and the answer is the
/// usual `CatchupResponse`, so an older page keeps working unchanged.
/// Nothing new refuses without a model call. WRITE scope, as the read's.
pub async fn catchup_new_summary(
    State(state): State<AppState>,
    _scope: WriteScope,
    Path(channel_id): Path<String>,
    Json(body): Json<crate::contract::CatchupUpdateRequest>,
) -> Result<Response, ApiError> {
    let began = std::time::Instant::now();
    if state.channel(&channel_id).is_none() {
        return Err(OpError::UnknownChannel.into());
    }
    let Some(agent) = state.catchup_summarizer.clone() else {
        return Err(discuss_not_available());
    };
    let thread_id = body
        .thread_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty());
    let channel_key = crate::model::ChannelId(channel_id.clone());
    let thread_key = thread_id.unwrap_or("");
    let mut record = state
        .store
        .discuss_record(&channel_key, thread_key)
        .await
        .map_err(|error| match error {
            crate::store::StoreError::Unavailable(_) => ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "storage_not_configured",
                "Discuss records need a configured store".to_owned(),
            ),
            other => ApiError::from(OpError::Store(other)),
        })?
        .unwrap_or_default();
    let Some(summary) = record.current_summary.clone() else {
        return Err(ApiError::bad_request(
            "nothing to summarize anew yet: Summarize first, then New summary".to_owned(),
        ));
    };
    let (view, view_name) = catchup_view(thread_id, Some(summary.view.as_str()))?;
    let context_began = std::time::Instant::now();
    let fetched = crate::read_reason::ReadReason::Discuss
        .scope(ops::catchup_fetch(
            &state,
            Scope::Write,
            ops::CatchupWindowRequest::view_or_thread(
                &channel_id,
                view,
                thread_id,
                state.config.summaries.catchup_window_messages,
            ),
        ))
        .await?;
    let owner = crate::owner::Owner::of(&state);
    let built = crate::catchup::build_context(&fetched.messages, &fetched.read, &owner);
    let context_ms = u64::try_from(context_began.elapsed().as_millis()).unwrap_or(u64::MAX);
    let delta_ids: Vec<MessageId> = new_unread_ids(&summary, &fetched, &built);
    if delta_ids.is_empty() {
        return Err(ApiError::bad_request(
            "no new messages since the last summary".to_owned(),
        ));
    }
    let delta_set: std::collections::HashSet<MessageId> = delta_ids.iter().cloned().collect();
    let delta_messages: Vec<Message> = fetched
        .messages
        .iter()
        .filter(|message| delta_set.contains(&message.id))
        .cloned()
        .collect();
    let delta_built = crate::catchup::build_context(&delta_messages, &fetched.read, &owner);
    let (prompt, _) = with_discuss_warmup(&state, &channel_id, &delta_built.prompt).await;
    let system = crate::catchup::effective_system_prompt(None);
    let model_began = std::time::Instant::now();
    let completion = agent
        .complete_prompt_with_meta(&system, &prompt)
        .await
        .map_err(|error| match error {
            crate::summarize::SummaryError::NotConfigured(_) => discuss_not_available(),
            other => ApiError::from(OpError::Summarizer(other)),
        })?;
    let raw = completion.text.clone();
    let held = completion.winner();
    let (backend, dialect, model) = (held.backend, held.dialect, held.model.unwrap_or_default());
    let model_ms = u64::try_from(model_began.elapsed().as_millis()).unwrap_or(u64::MAX);
    let (raw, delta_terms) = {
        let (raw, parsed) = crate::catchup::split_unknown_terms(&raw);
        (raw, parsed.terms)
    };
    // The delta alone is citable, as an Update's is, and the cache resolves
    // the rest with no thread named. Nothing old joins this packet: a daily
    // summary maps to flat in `catchup_view` rather than being refused, and
    // the trusted set and footer cover this answer alone.
    let outside_ids = crate::catchup::outside_cited_ids(&raw, &delta_messages);
    // `#3467`: an id the model named from outside the window resolves
    // through the fetch's own classification, so an envelope can't
    // re-enter the packet through the cache lookup.
    let cached =
        ops::catchup_outside_messages(&state, Scope::Write, &fetched, &outside_ids).await?;
    let provider = state.link_provider_key(&fetched.channel);
    let crate::catchup::AnswerPacket {
        text,
        cited_ids,
        trusted,
        footer_links,
    } = crate::catchup::answer_packet(
        &raw,
        &delta_messages,
        &owner,
        crate::catchup::CiteScope {
            provider: &provider,
            channel: &channel_id,
            view: view_name,
            scope_thread: thread_id,
        },
        crate::catchup::AnswerPolicies {
            outside: crate::catchup::OutsideCites::CacheResolved(&cached),
            owner: crate::catchup::OwnerCites::Flag,
            footer: crate::catchup::Footer::Unread(&delta_built.unread_ids),
        },
    );
    // The model found no news in the new messages: keep the standing
    // summary on top rather than archive it under an empty one.
    if text.trim() == "Nothing new since you last read this." {
        return Ok(no_store(Json(crate::contract::CatchupResponse {
            channel: fetched.channel,
            thread_id: thread_id.map(str::to_owned),
            view: view_name.to_owned(),
            window: summary.window.clone(),
            unread_ids: summary.covered_ids.clone(),
            markable_ids: summary.markable_ids.clone(),
            footer_links: summary.footer_links.clone(),
            cited_ids: summary.cited_ids.clone(),
            fresh_ids: Vec::new(),
            text: summary.text.clone(),
            text_html: summary.text_html.clone(),
            unknown_terms: summary.unknown_terms.clone(),
            backend: summary.backend.clone(),
            dialect: summary.dialect.clone(),
            model: summary.model.clone(),
            stamp: crate::contract::CatchupStamp {
                context_ms,
                model_ms,
                first_token_ms: None,
                total_ms: u64::try_from(began.elapsed().as_millis()).unwrap_or(u64::MAX),
                input_tokens: None,
                output_tokens: None,
                input_chars: 0,
                output_chars: 0,
                unknown_term_count: 0,
            },
        })));
    }
    let text_html = crate::render::body_html_catchup(
        &text,
        crate::render::markup_for(&state.config, &fetched.channel),
        &trusted,
    );
    let window = crate::contract::CatchupWindow {
        count: delta_messages.len(),
        unread_count: delta_ids.len(),
        read_count: 0,
        from_id: delta_messages.first().map(|held| held.id.clone()),
        through_id: delta_messages.last().map(|held| held.id.clone()),
        truncated: fetched.truncated(),
        // The delta is the window here, and neither hidden count
        // describes it: the fetch counted its whole window, whose older
        // infrastructure this summary didn't leave out of anything.
        noise_hidden: 0,
        system_hidden: 0,
        fetch_blocked: fetched.fetch_blocked,
    };
    let stamp = crate::contract::CatchupStamp {
        context_ms,
        model_ms,
        first_token_ms: None,
        total_ms: u64::try_from(began.elapsed().as_millis()).unwrap_or(u64::MAX),
        input_tokens: None,
        output_tokens: None,
        input_chars: system.chars().count() + prompt.chars().count(),
        output_chars: text.chars().count(),
        unknown_term_count: delta_terms.len(),
    };
    let fresh = crate::contract::DiscussSummary {
        view: view_name.to_owned(),
        since_ms: delta_messages
            .iter()
            .filter_map(|held| held.created_ms())
            .min(),
        window: window.clone(),
        covered_ids: delta_ids.clone(),
        cited_ids: cited_ids.clone(),
        cited_addresses: Some({
            let mut held: Vec<_> = trusted.iter().cloned().collect();
            held.sort();
            held
        }),
        fresh_ids: Vec::new(),
        markable_ids: delta_built.markable_ids.clone(),
        footer_links: footer_links.clone(),
        text: text.clone(),
        text_html: text_html.clone(),
        unknown_terms: delta_terms.clone(),
        backend: backend.clone(),
        dialect: dialect.clone(),
        model: model.clone(),
        stamp: stamp.clone(),
        created_ms: crate::store::now_ms(),
    };
    {
        let lock = state.discuss_record_lock(&channel_id, thread_key);
        let _guard = lock.lock().await;
        record = state
            .store
            .discuss_record(&channel_key, thread_key)
            .await
            .map_err(|error| ApiError::from(OpError::Store(error)))?
            .unwrap_or_default();
        if !same_summary(record.current_summary.as_ref(), &summary) {
            return Err(discuss_conflict());
        }
        if let Some(old) = record.current_summary.take() {
            record
                .timeline
                .push(crate::contract::DiscussEntry::Summary {
                    summary: Box::new(old),
                });
        }
        record.current_summary = Some(fresh);
        state
            .store
            .put_discuss_record(&channel_key, thread_key, &record)
            .await
            .map_err(|error| ApiError::from(OpError::Store(error)))?;
    }
    Ok(no_store(Json(crate::contract::CatchupResponse {
        channel: fetched.channel,
        thread_id: thread_id.map(str::to_owned),
        view: view_name.to_owned(),
        window,
        unread_ids: delta_ids,
        markable_ids: delta_built.markable_ids.clone(),
        footer_links,
        cited_ids,
        fresh_ids: Vec::new(),
        text,
        text_html,
        unknown_terms: delta_terms,
        backend,
        dialect,
        model,
        stamp,
    })))
}

/// The Discuss follow-up's tool hands: cache-only, read-only. `#1356`.
struct DiscussTools {
    state: AppState,
}

#[async_trait::async_trait]
impl crate::summarize::discuss::DiscussExecutor for DiscussTools {
    async fn execute_discuss_tool(
        &self,
        name: &str,
        arguments: serde_json::Value,
    ) -> Result<String, String> {
        crate::mcp::protocol::execute_discuss_tool(&self.state, name, &arguments).await
    }
}

/// How far past the summary's window a follow-up's step-back may reach, in
/// held messages, and how much of each gap message the model reads.
/// `#1865`: enough to find in, small enough that a long gap cannot triple
/// the prompt (the live check that found this measured 60k -> 146k chars
/// when the step-back ran to the recap bound untrimmed).
const FOLLOWUP_GAP_MESSAGES: usize = 192;
const FOLLOWUP_GAP_MESSAGE_CHARS: usize = 320;

/// `POST /api/v1/channels/{channel_id}/catchup/messages` — one follow-up
/// (`discuss-followup-composer`): the side agent answers with the cached window plus
/// the transcript so far, and both turns join the record's timeline. Cache-only, one
/// model call, WRITE scope (it spends one and writes the record).
pub async fn catchup_followup(
    State(state): State<AppState>,
    _scope: WriteScope,
    Path(channel_id): Path<String>,
    Json(body): Json<crate::contract::CatchupFollowupRequest>,
) -> Result<Response, ApiError> {
    if state.channel(&channel_id).is_none() {
        return Err(OpError::UnknownChannel.into());
    }
    let Some(agent) = state.catchup_summarizer.clone() else {
        return Err(discuss_not_available());
    };
    let question = body.text.trim().to_owned();
    if question.is_empty() {
        return Err(ApiError::bad_request(
            "a follow-up question is empty".to_owned(),
        ));
    }
    if question.chars().count() > 4_000 {
        return Err(ApiError::bad_request(
            "a follow-up question is over 4,000 characters".to_owned(),
        ));
    }
    let thread_id = body
        .thread_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty());
    let channel_key = crate::model::ChannelId(channel_id.clone());
    let thread_key = thread_id.unwrap_or("");
    let mut record = state
        .store
        .discuss_record(&channel_key, thread_key)
        .await
        .map_err(|error| match error {
            crate::store::StoreError::Unavailable(_) => ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "storage_not_configured",
                "Discuss records need a configured store".to_owned(),
            ),
            other => ApiError::from(OpError::Store(other)),
        })?
        .unwrap_or_default();
    let Some(summary) = record.current_summary.clone() else {
        return Err(ApiError::bad_request(
            "nothing to continue yet: Summarize first, then ask".to_owned(),
        ));
    };
    let began = std::time::Instant::now();
    let (view, _name) = catchup_view(thread_id, Some(summary.view.as_str()))?;
    let context_began = std::time::Instant::now();
    let fetched = crate::read_reason::ReadReason::Discuss
        .scope(ops::catchup_fetch(
            &state,
            Scope::Write,
            ops::CatchupWindowRequest::view_or_thread(
                &channel_id,
                view,
                thread_id,
                state.config.summaries.catchup_window_messages,
            ),
        ))
        .await?;
    // `#1858`: the context must span from the summary's window through the
    // newest held message. A message the owner asks to find can sit after
    // the summary's through_id yet older than the newest window, where a
    // newest-only fetch never shows it; when the through message is not in
    // what was fetched, step the (still cache-only) walk back — bounded,
    // `#1865`: a capped number of gap messages, each trimmed, never the
    // whole recap bound the first version of this step-back used.
    let window = state.config.summaries.catchup_window_messages;
    let (fetched, widened) = match summary.window.through_id.as_ref() {
        Some(through)
            if thread_id.is_none() && !fetched.messages.iter().any(|held| &held.id == through) =>
        {
            (
                crate::read_reason::ReadReason::Discuss
                    .scope(ops::catchup_fetch(
                        &state,
                        Scope::Write,
                        ops::CatchupWindowRequest::view_or_thread(
                            &channel_id,
                            view,
                            thread_id,
                            window.saturating_add(FOLLOWUP_GAP_MESSAGES),
                        ),
                    ))
                    .await?,
                true,
            )
        }
        _ => (fetched, false),
    };
    // The gap's messages are there to be found, not summarized: each rides
    // trimmed to a cap, while the newest window (what a follow-up is
    // ordinarily about) rides whole. Citation still resolves against the
    // untrimmed fetch below; only the model's reading copy is cut.
    let reading: Vec<Message> = if widened {
        let full_from = fetched.messages.len().saturating_sub(window);
        fetched
            .messages
            .iter()
            .enumerate()
            .map(|(index, held)| {
                if index >= full_from {
                    return held.clone();
                }
                let mut trimmed = held.clone();
                if trimmed.content.chars().count() > FOLLOWUP_GAP_MESSAGE_CHARS {
                    trimmed.content = trimmed
                        .content
                        .chars()
                        .take(FOLLOWUP_GAP_MESSAGE_CHARS)
                        .collect::<String>()
                        + "…";
                }
                trimmed
            })
            .collect()
    } else {
        fetched.messages.clone()
    };
    let owner = crate::owner::Owner::of(&state);
    let built = crate::catchup::build_context(&reading, &fetched.read, &owner);
    let context_ms = u64::try_from(context_began.elapsed().as_millis()).unwrap_or(u64::MAX);
    // The transcript after the window: the current summary, then recent turns.
    // Daily summaries make the timeline grow on its own, so a follow-up
    // carries only the last twelve turns, each bounded.
    let (mut prompt, _) = with_discuss_warmup(&state, &channel_id, &built.prompt).await;
    prompt.push_str("\n\nThe summary you gave most recently:\n");
    prompt.push_str(&summary.text);
    let turns: Vec<_> = record
        .timeline
        .iter()
        .filter_map(|entry| match entry {
            crate::contract::DiscussEntry::Turn { turn } if turn.at_ms >= summary.created_ms => {
                Some(turn)
            }
            _ => None,
        })
        .collect();
    for turn in turns.iter().skip(turns.len().saturating_sub(12)) {
        prompt.push_str(if turn.speaker == "you" {
            "\n\nThe owner then asked:\n"
        } else {
            "\n\nYou answered:\n"
        });
        prompt.push_str(&turn.text.chars().take(2_000).collect::<String>());
    }
    prompt.push_str("\n\nThe owner's new question:\n");
    prompt.push_str(&question);
    // `#1858`: a find-the-message question wants the one message, not a
    // second summary — and for "where I ask", the owner's own message, not
    // a reply about it. Stated on every follow-up, as the summary's own
    // instruction is.
    prompt.push_str(
        "\n\nIf the question asks you to find a specific message — \"find the message where I ask ...\" \
         or similar — answer SHORT: name that one message first and cite it, quote its key line. Then, \
         if the question asks anything more, answer that part in one short line, citing the message it \
         comes from. Do not re-summarize the window. When the owner says \"where I ask\", the message \
         wanted is the owner's own [OWNER] message that matches, not a reply about it.",
    );
    // `#1356 discuss-readonly-tools`: a follow-up may pull more context with the
    // read-only tools, cache only. The channel id rides in the prompt (not the
    // system prompt, which is shared with the first summary) so the model can
    // name it in a tool call.
    prompt.push_str(&format!(
        "\n\nFor tool calls, this channel's channel_id is {channel_id}."
    ));
    // `#2137 vibe-talk-discuss-followup-prompt-and-labels`: a follow-up is not
    // a briefing, so it gets its own system prompt — never the summary's.
    let system = crate::catchup::FOLLOWUP_SYSTEM_PROMPT.to_owned();
    let channels = ops::channels(&state).await;
    let tools = crate::summarize::discuss::discuss_tool_specs(&channels);
    let executor = DiscussTools {
        state: state.clone(),
    };
    let model_began = std::time::Instant::now();
    let raw = agent
        .complete_followup(&system, &prompt, &tools, &executor)
        .await
        .map_err(|error| match error {
            crate::summarize::SummaryError::NotConfigured(_) => discuss_not_available(),
            other => ApiError::from(OpError::Summarizer(other)),
        })?;
    let model_ms = u64::try_from(model_began.elapsed().as_millis()).unwrap_or(u64::MAX);
    let (raw, _terms) = crate::catchup::split_unknown_terms(&raw);
    let provider = state.link_provider_key(&fetched.channel);
    // The untrimmed fetch is citable and nothing else is: there's no cache
    // resolution here, so a citation to a message the read-only tools found
    // outside the fetch is dropped. The owner's own messages stay, flagged,
    // because "find the message where I ask" wants exactly one of those.
    // The view is built by hand rather than through `catchup_view`, since a
    // saved view other than daily goes into the link as it stands.
    let crate::catchup::AnswerPacket { text, trusted, .. } = crate::catchup::answer_packet(
        &raw,
        &fetched.messages,
        &owner,
        crate::catchup::CiteScope {
            provider: &provider,
            channel: &channel_id,
            view: if thread_id.is_some() {
                "thread"
            } else if summary.view == "daily" {
                "flat"
            } else {
                summary.view.as_str()
            },
            scope_thread: thread_id,
        },
        crate::catchup::AnswerPolicies {
            outside: crate::catchup::OutsideCites::Drop,
            owner: crate::catchup::OwnerCites::Flag,
            footer: crate::catchup::Footer::None,
        },
    );
    // As the summary's render (`#1392`): the citation addresses this answer
    // itself built are trusted, so a "find the message" answer links the
    // message it found. `#1844`: a follow-up used the channel render, whose
    // sanitizer strips every relative href, and citations stood as bare text.
    let text_html = crate::render::body_html_catchup(
        &text,
        crate::render::markup_for(&state.config, &fetched.channel),
        &trusted,
    );
    let now = crate::store::now_ms();
    let you = crate::contract::DiscussTurn {
        speaker: "you".to_owned(),
        text: question,
        text_html: String::new(),
        at_ms: now,
    };
    let agent_turn = crate::contract::DiscussTurn {
        speaker: "agent".to_owned(),
        text: text.clone(),
        text_html: text_html.clone(),
        at_ms: now,
    };
    {
        let lock = state.discuss_record_lock(&channel_id, thread_key);
        let _guard = lock.lock().await;
        // Append to the record as it stands now, so a daily summary that
        // landed during the model call isn't erased by this turn.
        record = state
            .store
            .discuss_record(&channel_key, thread_key)
            .await
            .map_err(|error| ApiError::from(OpError::Store(error)))?
            .unwrap_or_default();
        record
            .timeline
            .push(crate::contract::DiscussEntry::Turn { turn: you.clone() });
        record.timeline.push(crate::contract::DiscussEntry::Turn {
            turn: agent_turn.clone(),
        });
        state
            .store
            .put_discuss_record(&channel_key, thread_key, &record)
            .await
            .map_err(|error| ApiError::from(OpError::Store(error)))?;
    }
    Ok(no_store(Json(crate::contract::CatchupFollowupResponse {
        you,
        agent: agent_turn,
        stamp: crate::contract::CatchupStamp {
            context_ms,
            model_ms,
            first_token_ms: None,
            total_ms: u64::try_from(began.elapsed().as_millis()).unwrap_or(u64::MAX),
            input_tokens: None,
            output_tokens: None,
            input_chars: system.chars().count() + prompt.chars().count(),
            output_chars: text.chars().count(),
            unknown_term_count: 0,
        },
    })))
}

/// Query parameters for a bounded count.
#[derive(Debug, Default, Deserialize)]
pub struct CountQuery {
    /// Count only messages at or after this ISO-8601 instant.
    pub since: Option<String>,
    /// Count only messages from this many hours ago to now. Not with `since`.
    /// `#190 voice-agent-tools`.
    pub hours: Option<u64>,
    /// Stop after this many. Clamped by `discord.max_count_scan`.
    pub cap: Option<u32>,
    /// `true` to count this server's own system messages too (`#3468`;
    /// `#3453 vibe-talk-system-messages`). Absent or `false` leaves them
    /// out of every counting path, the cache-first count, the native range
    /// count and the backward walk alike, so which door a caller came
    /// through can't change the number's meaning.
    pub include_system: Option<bool>,
}

/// A bounded count, with the honesty flag attached.
#[derive(Debug, Serialize)]
pub struct CountResponse {
    /// Channel that was counted.
    pub channel: ChannelInfo,
    /// How many messages were seen.
    pub counted: usize,
    /// When true, `counted` is a LOWER BOUND: the cap stopped the walk before the channel ran out.
    pub at_least: bool,
    /// The ceiling that applied.
    pub cap: u32,
    /// Oldest message the walk reached.
    pub oldest_seen: Option<String>,
    /// Newest message the walk started from.
    pub newest_seen: Option<String>,
    /// Messages the walk passed that the owner's noise rules call read, and so did NOT count.
    /// `#196 auto-read-noise`.
    pub noise: usize,
}

/// `GET /api/v1/channels/{channel_id}/count`
pub async fn count(
    State(state): State<AppState>,
    ReadScope(caller): ReadScope,
    Path(channel_id): Path<String>,
    Query(query): Query<CountQuery>,
) -> Result<Json<CountResponse>, ApiError> {
    let tally = ops::count_within(
        &state,
        caller,
        &channel_id,
        query.since.as_deref(),
        query.hours,
        query.cap,
        system_wanted(query.include_system),
    )
    .await?;
    Ok(Json(CountResponse {
        channel: tally.channel,
        counted: tally.counted,
        at_least: tally.at_least,
        cap: tally.cap,
        oldest_seen: tally.oldest_seen.map(|id| id.0),
        newest_seen: tally.newest_seen.map(|id| id.0),
        noise: tally.noise,
    }))
}

/// One message, in full.
#[derive(Debug, Serialize)]
pub struct MessageResponse {
    /// Channel that was read.
    pub channel: ChannelInfo,
    /// The message.
    pub message: Message,
    /// Standing reminder that the content is third-party text.
    pub untrusted_content_notice: &'static str,
}

/// `GET /api/v1/channels/{channel_id}/messages/{message_id}`
///
/// On a provider that looks messages up by id itself the message is found wherever it is in the
/// channel (remote-ops-audit W11). On any other the lookup is within the recent window this server
/// fetches, so a very old message answers 404 rather than silently returning something else.
///
/// An explicit ask stays readable whatever class the message stands in (`#3453`), and there's no
/// flag to honour here, but the answer is classed and stamped like any other read's: a caller
/// folding it into a view shouldn't see infrastructure as an ordinary message. An owner reply
/// this lookup meets surfaces its thread, and a reply whose root the copy holds classes from that
/// root. The op underneath stays internal and unfiltered, since the speak route and the tools
/// read explicit ids through it as well; filtering there would turn an explicit ask into a 404.
pub async fn message_by_id(
    State(state): State<AppState>,
    ReadScope(caller): ReadScope,
    Path((channel_id, message_id)): Path<(String, String)>,
    Query(query): Query<LimitQuery>,
) -> Result<Json<MessageResponse>, ApiError> {
    let (channel, mut message) = ops::message_by_id_scoped(
        &state,
        caller,
        &channel_id,
        &message_id,
        query.limit,
        query.thread_id.as_deref(),
    )
    .await?;
    ops::classify_messages_with_held_roots(
        &state,
        &channel.id,
        std::slice::from_mut(&mut message),
        None,
        ops::Writes::for_caller(caller),
    )
    .await?;
    // `#427 server-thread-hues`: the message carries its thread's colour.
    ops::attach_message_hues(
        &state,
        caller,
        &channel.id,
        std::slice::from_mut(&mut message),
    )
    .await;
    Ok(Json(MessageResponse {
        channel,
        message,
        untrusted_content_notice: untrusted::NOTICE,
    }))
}

/// A speakable channel digest.
#[derive(Debug, Serialize)]
pub struct DigestResponse {
    /// Channel that was read.
    pub channel: ChannelInfo,
    /// One line per message, oldest first.
    pub entries: Vec<DigestEntry>,
    /// Whether the fetch came back short, so `entries.len()` counts the CHANNEL rather than the
    /// window. See [`MessagesResponse::complete`].
    pub complete: bool,
    /// Messages in the window the owner's noise rules call read, which have no entry.
    /// `#196 auto-read-noise`.
    pub noise: usize,
    /// When the copy this digest came from was complete to, RFC 3339, when it was a
    /// held copy rather than a current read (`#2280` S3).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub as_of: Option<String>,
    /// Whether this digest is the held copy while its refresh is still owed: newer
    /// messages may be missing until a later ask.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pending: bool,
    /// Standing reminder that the content is third-party text.
    pub untrusted_content_notice: &'static str,
}

/// Query parameters for a channel digest, split out of [`LimitQuery`] in
/// `#3468`. A digest lists a window, so it has to honour the flag, while
/// message-by-id and a message summary name one message and mustn't;
/// `width` came with it, since nothing else ever read it. Unknown query
/// parameters still pass, as they do everywhere here.
#[derive(Debug, Default, Deserialize)]
pub struct DigestQuery {
    /// How many recent messages to consider.
    pub limit: Option<u16>,
    /// Width of a digest line, in characters.
    pub width: Option<u16>,
    /// `true` to show this server's own system messages where they stand, marked
    /// (`#3468`; `#3453 vibe-talk-system-messages`). Absent or `false` hides them.
    pub include_system: Option<bool>,
}

/// `GET /api/v1/channels/{channel_id}/digest`
pub async fn digest(
    State(state): State<AppState>,
    ReadScope(caller): ReadScope,
    Path(channel_id): Path<String>,
    Query(query): Query<DigestQuery>,
) -> Result<Json<DigestResponse>, ApiError> {
    let digest = ops::digest(
        &state,
        caller,
        &channel_id,
        query.limit,
        query.width,
        system_wanted(query.include_system),
    )
    .await?;
    Ok(Json(DigestResponse {
        channel: digest.channel,
        entries: digest.entries,
        complete: digest.complete,
        noise: digest.noise,
        as_of: digest.as_of,
        pending: digest.pending,
        untrusted_content_notice: untrusted::NOTICE,
    }))
}

/// Query parameters for a catch-up across every listed channel. `#190 voice-agent-tools`.
#[derive(Debug, Default, Deserialize)]
pub struct ActivityQuery {
    /// Hours back from now, on this server's clock. Default 24, clamped to 1..=168.
    pub hours: Option<u64>,
    /// How many of each channel's most recent lines to return. Default 10 (30 with `channel_id`),
    /// clamped to 1..=30.
    pub per_channel_limit: Option<u16>,
    /// Read only this listed channel. `#437 voice-full-text-catchup`.
    pub channel_id: Option<String>,
    /// `true` to show and count this server's own system messages where they
    /// stand, marked (`#3468`; `#3453 vibe-talk-system-messages`). Absent or
    /// `false` hides them, so an infrastructure root can't take a channel's
    /// lines, raise its count, or answer as the newest thing that happened.
    /// This route declares the field by hand because the generated
    /// `recent-activity` builds its request from the manifest: an argument
    /// nobody declares here falls on the floor, as `unread_only` and
    /// `channel_ids` already do.
    pub include_system: Option<bool>,
}

/// The newest message any listed channel holds, as far as the reads saw.
#[derive(Debug, Serialize)]
pub struct ActivityNewest {
    /// Channel it is in.
    pub channel: ChannelInfo,
    /// The message, as a digest line.
    pub entry: DigestEntry,
    /// Whether it falls inside the window that was asked about.
    pub in_window: bool,
}

/// One channel's part of a catch-up.
#[derive(Debug, Serialize)]
pub struct ChannelActivityResponse {
    /// Channel that was read.
    pub channel: ChannelInfo,
    /// Why this channel could not be read, as an error code. Absent when it was read; the other
    /// channels are answered either way.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<&'static str>,
    /// The most recent lines inside the window, oldest first, placeholders excluded.
    pub entries: Vec<DigestEntry>,
    /// Messages inside the window that are not placeholders.
    pub counted: usize,
    /// When true, `counted` is a LOWER BOUND: the read stopped before the start of the window.
    pub at_least: bool,
    /// Placeholders inside the window that the owner's noise rules call read.
    pub noise: usize,
    /// Present when this channel is answered from a copy rather than a read during the call: how
    /// many seconds ago that copy's read began, or, for the message cache's copy, when the cache
    /// last listed the channel's newest end. `#210 voice-catchup-speed`, `#649 voice-agent-tools`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub held_age_seconds: Option<u64>,
}

/// Every listed channel's last few hours.
#[derive(Debug, Serialize)]
pub struct ActivityResponse {
    /// The window that was read, in hours, after clamping.
    pub hours: u64,
    /// Where the window starts, ISO-8601. Inclusive; it runs to the moment of the read.
    pub since: String,
    /// The newest message any channel holds, inside the window or not.
    pub newest: Option<ActivityNewest>,
    /// One entry per listed channel, in list order.
    pub channels: Vec<ChannelActivityResponse>,
    /// Standing reminder that the content is third-party text.
    pub untrusted_content_notice: &'static str,
}

/// `GET /api/v1/activity` — the route behind `recent_activity`. `#190 voice-agent-tools`.
pub async fn activity(
    State(state): State<AppState>,
    ReadScope(caller): ReadScope,
    Query(query): Query<ActivityQuery>,
) -> Result<Json<ActivityResponse>, ApiError> {
    let activity = ops::activity(
        &state,
        caller,
        ops::ActivityRequest {
            hours: query.hours,
            per_channel_limit: query.per_channel_limit,
            channel: query.channel_id.as_deref(),
            now_ms: ops::now_ms(),
            unread_only: false,
            channels: &[],
            include_system: system_wanted(query.include_system),
        },
    )
    .await?;
    let newest = activity.newest().map(|(channel, newest)| ActivityNewest {
        channel: channel.clone(),
        entry: newest.entry.clone(),
        in_window: activity.covers(newest.at_ms),
    });
    let channels = activity
        .channels
        .into_iter()
        .map(|part| match part.read {
            Ok(read) => ChannelActivityResponse {
                channel: part.channel,
                error: None,
                entries: read.entries,
                counted: read.counted,
                at_least: !read.complete,
                noise: read.noise,
                held_age_seconds: match part.currency {
                    ops::Currency::Current => None,
                    ops::Currency::Held { age, .. } | ops::Currency::Cached { age, .. } => {
                        Some(age.as_secs())
                    }
                },
            },
            Err(error) => ChannelActivityResponse {
                channel: part.channel,
                error: Some(error.code()),
                entries: Vec::new(),
                counted: 0,
                at_least: false,
                noise: 0,
                held_age_seconds: None,
            },
        })
        .collect();
    Ok(Json(ActivityResponse {
        hours: activity.hours,
        since: crate::clock::iso_from_ms(activity.since_ms),
        newest,
        channels,
        untrusted_content_notice: untrusted::NOTICE,
    }))
}

/// A semantic-random-access request: describe the message you want.
#[derive(Debug, Deserialize)]
pub struct ResolveRequest {
    /// The description, in the speaker's own words.
    pub query: String,
    /// How many recent messages to search.
    pub limit: Option<u16>,
    /// How many runners-up to return.
    pub max_alternatives: Option<u16>,
    /// `true` to let this server's own system messages stand as candidates,
    /// marked (`#3468`; `#3453 vibe-talk-system-messages`). Absent or `false`
    /// keeps them out of the window altogether, so a definition envelope is
    /// neither the match nor an alternative, and `searched` doesn't count it.
    /// A boolean field in the body rather than a query parameter, because
    /// this route takes a body and the generated `find-message` puts every
    /// argument the path doesn't consume in that body; [`system_wanted`] is
    /// still the one spelling, absent meaning hidden. Discuss and Daily
    /// bodies deliberately have no such field.
    pub include_system: Option<bool>,
}

/// The answer to a resolve request.
#[derive(Debug, Serialize)]
pub struct ResolveResponse {
    /// Channel that was searched.
    pub channel: ChannelInfo,
    /// What was asked for.
    pub query: String,
    /// The match, its runners-up, and whether it was close.
    #[serde(flatten)]
    pub resolution: Resolution,
    /// How many messages were searched, so a caller can say "I only looked at the last 20".
    pub searched: usize,
    /// Standing reminder that the content is third-party text.
    pub untrusted_content_notice: &'static str,
}

/// `POST /api/v1/channels/{channel_id}/resolve` — semantic random access.
pub async fn resolve(
    State(state): State<AppState>,
    ReadScope(caller): ReadScope,
    Path(channel_id): Path<String>,
    Json(request): Json<ResolveRequest>,
) -> Result<Json<ResolveResponse>, ApiError> {
    let (channel, resolution, searched) = ops::resolve(
        &state,
        caller,
        &channel_id,
        &request.query,
        request.limit,
        request.max_alternatives,
        system_wanted(request.include_system),
    )
    .await?;
    Ok(Json(ResolveResponse {
        channel,
        query: request.query,
        resolution,
        searched,
        untrusted_content_notice: untrusted::NOTICE,
    }))
}

/// A request to post into a channel.
#[derive(Debug, Deserialize)]
pub struct ReplyRequest {
    /// The text to post.
    pub text: String,
    /// Message being replied to, when any.
    pub reply_to: Option<String>,
    /// The destination thread; absent posts directly to the configured channel.
    pub thread_id: Option<String>,
    /// Post as a new top-level message answering `reply_to` by reply-to edge only, never in
    /// its thread (`#1052 post-to-main`). Naming a thread as well is refused: the two name
    /// opposite destinations. Absent is the ordinary post.
    #[serde(default)]
    pub post_to_main: bool,
    /// Mark the post raw (`#1136 raw-message-bridge`): the chat bridge types the text into
    /// the bridged agent exactly as written, with no sender header or reply instructions, so
    /// a slash command sent as its own one-line raw message runs. The posted text gains one
    /// trailing `[raw]` line, the text is capped at 4,000 characters, and only the owner's
    /// raw mark is honoured by the bridge. Absent is the ordinary post.
    #[serde(default)]
    pub raw: bool,
    /// Open a new thread under this title in a thread-only channel and post into it
    /// (`#2858 vibe-talk-discord-bridge-open-threads`): the first part is its first
    /// message, the answer's root names the thread, and the same key retried opens one
    /// thread. Naming `thread_id`, `reply_to` or `post_to_main` as well is refused, as
    /// is an empty title or a channel not known to contain only threads. After a 207
    /// that names the thread, the remainder goes to that thread with no title. Absent is
    /// the ordinary post.
    #[serde(default)]
    pub open_thread_title: Option<String>,
    /// Names this post across attempts, so sending it again cannot post it twice where the
    /// provider honours that. `#195 send-resilience`; see [`ops::reply_scoped`].
    ///
    /// One key names one text: a caller sending different words mints a new key. The page uses
    /// its outbox entry's id, which it keeps for the life of the entry and across reloads.
    pub idempotency_key: Option<String>,
}

/// The result of posting.
#[derive(Debug, Serialize)]
pub struct ReplyResponse {
    /// The FIRST message as Discord accepted it.
    ///
    /// Kept as it was, and kept first: a long reply is one answer that ran over, so the part that
    /// carries the reply pointer is the one a caller means by "the message I posted".
    pub posted: Message,
    /// Every part, in order. One element for a reply that fitted.
    pub parts: Vec<Message>,
    /// Two-phase durations when known. `#621 send-double-check`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timing: Option<SendTimingBody>,
}

/// What came back when a split reply got halfway.
#[derive(Debug, Serialize)]
pub struct PartialReplyResponse {
    /// Stable machine-readable code, matching [`ApiErrorBody`] so one branch can read either.
    pub error: &'static str,
    /// Why the next part failed.
    pub detail: String,
    /// How many parts Discord accepted.
    pub posted: usize,
    /// The text that did NOT reach Discord.
    ///
    /// THE ONLY COPY. The caller is about to clear a draft on the strength of this answer, so the
    /// remainder travels in the body rather than being something they must reconstruct by
    /// re-splitting the original the same way this server did.
    pub unsent: String,
    /// Whether the failure was transient — a timeout, a lost connection, a provider's 5xx — so
    /// that sending `unsent` again later could succeed. False for a refusal, which would only be
    /// refused again. `#195 send-resilience`; see [`crate::chat::ChatError::is_transient`].
    pub retryable: bool,
    /// Whether sending `unsent` again — with the same `idempotency_key`, to `thread_id`, and with
    /// the reply target only when `thread_id` is the request's own thread or absent — asks the
    /// provider for the part that failed under the very words and key it had, and for nothing
    /// already posted. Only then can a provider that honours the key recognise a retry of the
    /// part whose arrival nobody knows, so only then may a caller retry on its own or say a retry
    /// cannot post twice. When nothing posted, `unsent` is the request's own text and this is
    /// always true. `#195 send-resilience`; see `ops::unsent_remainder`.
    pub resumable: bool,
    /// The thread `unsent` belongs in, when that is not the conversation itself: the request's
    /// own `thread_id`, or the thread the first part started when the provider continues a long
    /// post under its first part (`#263 post-split-per-provider`). Sending `unsent` there, and
    /// without the reply target when it is not the request's own thread, puts the rest where the
    /// parts already posted went. Absent for the conversation itself.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    /// Whether the part that failed may have been posted anyway — its answer was lost — so
    /// `posted` counts only the parts known to have landed. `#270 voice-transcript-markers`: with
    /// `posted` 0 this is a post nobody can confirm, not one that certainly failed.
    pub uncertain: bool,
    /// The provider's refusal of the part that failed, when it refused it. `#444
    /// send-refusal-reason`. Present only for a 4xx, which says the part was certainly not posted
    /// and that sending the same text again is refused the same way: `status`, the provider's own
    /// `reason`, and `explanation`, that reason in the reader's words, which the page puts after
    /// "<service> refused this message: ".
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refusal: Option<crate::send_refusal::SendRefusal>,
    /// On the commit route only: which proposal this was.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub serial: Option<u64>,
    /// On the commit route only: the send memory's number for this send, under which the voice
    /// page records it. Absent when certainly nothing was posted.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub send_seq: Option<u64>,
    /// Two-phase durations when known. `#621 send-double-check`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timing: Option<SendTimingBody>,
}

impl PartialReplyResponse {
    /// The 207 body for a [`OpError::PartiallyPosted`], or the error back when it is another.
    fn from_error(error: OpError) -> Result<Self, OpError> {
        match error {
            OpError::PartiallyPosted {
                posted,
                unsent,
                cause,
                retryable,
                resumable,
                thread_id,
                uncertain,
                refusal,
                ..
            } => Ok(Self {
                error: "partially_posted",
                detail: cause,
                posted,
                unsent,
                retryable,
                resumable,
                thread_id,
                uncertain,
                refusal: refusal.map(|refusal| *refusal),
                serial: None,
                send_seq: None,
                timing: None,
            }),
            other => Err(other),
        }
    }
}

/// Query of the reply route. `#621 send-double-check`.
#[derive(Debug, Deserialize)]
pub struct ReplyQuery {
    /// `accepted`: answer `202` once the op key is durably claimed; upstream posts in background.
    pub ack: Option<String>,
}

/// The `202` answer of a two-phase send. `#621 send-double-check`.
#[derive(Debug, Serialize)]
pub struct AcceptedResponse {
    /// Always `"accepted"`.
    pub state: &'static str,
    /// The op (idempotency) key naming this send.
    pub op_key: String,
    /// Server accept duration in ms, send-start to durable claim.
    pub server_ms: u64,
    /// Parts the post was cut into.
    pub parts: usize,
}

/// The two send phases as durations. `#621 send-double-check`.
#[derive(Debug, Serialize)]
pub struct SendTimingBody {
    /// Server accept duration in ms.
    pub server_ms: Option<u64>,
    /// Upstream duration in ms (accept to outcome known).
    pub upstream_ms: Option<u64>,
}

impl From<crate::post_keys::SendTiming> for SendTimingBody {
    fn from(t: crate::post_keys::SendTiming) -> Self {
        Self {
            server_ms: t.server_ms,
            upstream_ms: t.upstream_ms,
        }
    }
}

/// `POST /api/v1/channels/{channel_id}/reply` — the only route that speaks in the owner's name.
pub async fn reply(
    State(state): State<AppState>,
    _scope: WriteScope,
    Path(channel_id): Path<String>,
    Query(query): Query<ReplyQuery>,
    Json(request): Json<ReplyRequest>,
) -> Result<Response, ApiError> {
    if query.ack.as_deref() == Some("accepted") {
        if let Some(key) = request.idempotency_key.as_deref() {
            let (server_ms, parts) = ops::reply_accepted(
                &state,
                &channel_id,
                &request.text,
                request.reply_to.as_deref(),
                request.thread_id.as_deref(),
                request.post_to_main,
                request.raw,
                request.open_thread_title.as_deref(),
                key,
                ops::PostOrigin::Owner,
            )
            .await?;
            return Ok((
                StatusCode::ACCEPTED,
                Json(AcceptedResponse {
                    state: "accepted",
                    op_key: key.to_owned(),
                    server_ms,
                    parts,
                }),
            )
                .into_response());
        }
    }
    let result = ops::reply_scoped(
        &state,
        &channel_id,
        &request.text,
        request.reply_to.as_deref(),
        request.thread_id.as_deref(),
        request.post_to_main,
        request.raw,
        request.open_thread_title.as_deref(),
        request.idempotency_key.as_deref(),
        ops::PostOrigin::Owner,
    )
    .await;
    reply_answer(&state, result)
}

/// A post's answer as the reply route gives it: `200` with every part, or `207` for a post that
/// landed in part.
fn reply_answer(
    state: &AppState,
    result: Result<(ChannelInfo, Message, Vec<Message>), ops::OpError>,
) -> Result<Response, ApiError> {
    reply_answer_timed(state, result, None)
}

fn reply_answer_timed(
    state: &AppState,
    result: Result<(ChannelInfo, Message, Vec<Message>), ops::OpError>,
    timing: Option<SendTimingBody>,
) -> Result<Response, ApiError> {
    match result {
        Ok((channel, mut posted, mut parts)) => {
            // The page draws the acknowledged parts before any read brings them back.
            crate::render::fill(
                &state.config,
                &state.headings,
                &channel,
                std::slice::from_mut(&mut posted),
            );
            crate::render::fill(&state.config, &state.headings, &channel, &mut parts);
            Ok(Json(ReplyResponse {
                posted,
                parts,
                timing,
            })
            .into_response())
        }
        // 207 with timing attached below. A machine caller reading only the status must not conclude
        // "sent" — nor "nothing happened", which would have them send the whole thing again and
        // post the first half twice. Multi-Status says exactly what is true: look inside.
        Err(error) => match PartialReplyResponse::from_error(error) {
            Ok(mut partial) => {
                partial.timing = timing;
                Ok((StatusCode::MULTI_STATUS, Json(partial)).into_response())
            }
            Err(other) => Err(other.into()),
        },
    }
}

/// The longest `POST .../reply/outcome` waits for a post in flight, in seconds. Under the usual
/// 30-second proxy idle timeout, as [`PROPOSAL_WAIT_MAX_SECONDS`] is.
pub const OUTCOME_WAIT_MAX_SECONDS: u64 = 25;

/// Query of the outcome route.
#[derive(Debug, Deserialize)]
pub struct OutcomeQuery {
    /// Seconds to wait for a post still in flight to settle, at most
    /// [`OUTCOME_WAIT_MAX_SECONDS`]. Absent answers at once.
    pub wait: Option<u64>,
}

/// What the outcome route answers for a post still in flight: `202`.
#[derive(Debug, Serialize)]
pub struct PostingResponse {
    /// Always `"posting"`.
    pub state: &'static str,
    /// Parts that have landed so far.
    pub posted: usize,
    /// Parts in all; 0 before the post is cut.
    pub parts: usize,
    /// Two-phase durations when known. `#621 send-double-check`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timing: Option<SendTimingBody>,
}

/// `POST /api/v1/channels/{channel_id}/reply/outcome` — what became of a keyed post, posting
/// nothing. `#448 send-dedupe`.
///
/// The body is the reply's own, `idempotency_key` required. A post that landed answers as the
/// reply did — `200`, or `207` for one that landed in part; one still being posted waits up to
/// `?wait=` seconds and then answers `202` with how many parts have landed; one this server does
/// not remember answers `404 post_unknown`, which proves nothing either way.
pub async fn reply_outcome(
    State(state): State<AppState>,
    _scope: WriteScope,
    Path(channel_id): Path<String>,
    Query(query): Query<OutcomeQuery>,
    Json(request): Json<ReplyRequest>,
) -> Result<Response, ApiError> {
    let Some(key) = request.idempotency_key.as_deref() else {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "idempotency_key is required: it names the post to look up",
        ));
    };
    let wait =
        std::time::Duration::from_secs(query.wait.unwrap_or(0).min(OUTCOME_WAIT_MAX_SECONDS));
    let outcome = ops::post_outcome(
        &state,
        &channel_id,
        &request.text,
        request.reply_to.as_deref(),
        request.thread_id.as_deref(),
        request.post_to_main,
        request.raw,
        request.open_thread_title.as_deref(),
        key,
        wait,
    )
    .await?;
    let timing = state.post_keys.timing(key).map(SendTimingBody::from);
    match outcome {
        ops::PostOutcome::Failed(detail) => Ok(Json(serde_json::json!({
            "state": "failed", "detail": detail, "timing": timing,
        }))
        .into_response()),
        ops::PostOutcome::Settled(result) => reply_answer_timed(&state, *result, timing),
        ops::PostOutcome::Posting { posted, parts } => Ok((
            StatusCode::ACCEPTED,
            Json(PostingResponse {
                state: "posting",
                posted,
                parts,
                timing,
            }),
        )
            .into_response()),
        ops::PostOutcome::Unknown {
            boot_id,
            never_received,
        } => Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "post_unknown",
            "this server has no record of that post: it was never received, it certainly posted \
             nothing, or it was sent before a restart",
        )
        .with_boot_proof(boot_id, never_received)),
    }
}

// ---------------------------------------------------------------------------------------------
// `#34 voice-chat-write-confirm`: the post gate's application routes.
//
// A model's `post_reply` only PROPOSES while the owner has the agent ask first (`#264
// voice-send-approval`, the shipped default); these are how the person it speaks for sees the proposal
// and sends or withdraws it. All four need the WRITE token, and NONE of them is a tool — the commit
// in particular must stay out of the manifest, because a model that could reach it would be
// confirming its own post. The handle travels in request bodies, never in a path, so the access
// log's path field cannot hold it. See `crate::post_gate`.
// ---------------------------------------------------------------------------------------------

/// The longest a proposal long-poll may hang, in seconds. Under the usual 30-second proxy idle
/// timeout, so a wait ends in an answer rather than in a proxy's 504.
pub const PROPOSAL_WAIT_MAX_SECONDS: u64 = 25;

/// A request to propose a post. The same fields as `post_reply`'s arguments.
#[derive(Debug, Deserialize)]
pub struct ProposeRequest {
    /// The channel to post to.
    pub channel_id: String,
    /// The exact text.
    pub text: String,
    /// The message it answers, when any.
    pub reply_to: Option<String>,
    /// The user's own words asking for the send. Required while `[conversation]
    /// explicit_send_only` is on. `#511 voice-explicit-send-only`.
    #[serde(default)]
    pub user_request: Option<String>,
}

/// What `POST /api/v1/post-proposals` answers. It carries no handle: the proposing caller may be
/// a model's tool, and the handle is the owner's to spend, through `GET` and the commit route.
#[derive(Debug, Serialize)]
pub struct ProposedResponse {
    /// `false` when it was proposed, which posts nothing; `true` only when the owner has turned off
    /// "Ask me before the voice agent sends" and it was posted at once. `#264 voice-send-approval`.
    pub sent: bool,
    /// The proposal's number, as `GET /api/v1/post-proposals` will report it; for a direct send,
    /// the number its access-log line carries.
    pub serial: u64,
    /// The sentence MCP's `post_reply` answers with, for a caller that relays it to a model.
    pub result: String,
}

/// Query of the proposal long-poll.
#[derive(Debug, Deserialize)]
pub struct PendingQuery {
    /// Seconds to wait for a change, at most [`PROPOSAL_WAIT_MAX_SECONDS`]. Absent answers at once.
    pub wait: Option<u64>,
    /// The serial the caller already shows, so the wait ends when the pending proposal differs.
    /// Absent means the caller shows none.
    pub seen: Option<u64>,
    /// The newest `send_seq` the caller has seen. `#270 voice-transcript-markers`: present, the
    /// answer carries the sends that settled after it and the wait also ends when one does;
    /// absent, the answer carries no sends and waits only on the pending proposal.
    pub sent_after: Option<u64>,
}

/// A commit: the handle, the binding restated, and who confirmed it.
#[derive(Debug, Deserialize)]
pub struct CommitRequest {
    /// The proposal's handle.
    pub handle: String,
    /// The channel, exactly as proposed.
    pub channel_id: String,
    /// The text, exactly as proposed.
    pub text: String,
    /// The reply target, exactly as proposed.
    pub reply_to: Option<String>,
    /// Which confirmation this is.
    pub confirmed_by: ops::ConfirmedBy,
}

/// A cancel: only the handle.
#[derive(Debug, Deserialize)]
pub struct CancelRequest {
    /// The proposal's handle.
    pub handle: String,
}

impl From<crate::post_gate::Refusal> for ApiError {
    fn from(value: crate::post_gate::Refusal) -> Self {
        use crate::post_gate::Refusal;
        let status = match value {
            Refusal::Unknown => StatusCode::NOT_FOUND,
            Refusal::Expired => StatusCode::GONE,
            Refusal::Used | Refusal::Superseded | Refusal::Mismatch => StatusCode::CONFLICT,
        };
        Self::new(status, value.code(), value.sentence())
    }
}

async fn pending_view(
    state: &AppState,
    proposal: crate::post_gate::Proposal,
) -> crate::contract::PendingPost {
    let channel_name =
        crate::send_approval::channel_name(state, &proposal.binding.channel_id).await;
    // `#269 approval-card-inline`: what the card says it answers, in the same words the frozen
    // card will use, from what this server already holds.
    let context = crate::send_approval::reply_context(
        state,
        &proposal.binding.channel_id,
        proposal.binding.reply_to.as_deref(),
    );
    crate::contract::PendingPost {
        serial: proposal.serial,
        instance: state.post_gate.instance().to_owned(),
        expires_in_ms: proposal.expires_in_ms(tokio::time::Instant::now()),
        handle: proposal.handle,
        channel_id: ChannelId(proposal.binding.channel_id),
        channel_name,
        text: proposal.binding.text,
        prefix: proposal.prefix,
        reply_to: proposal.binding.reply_to.map(MessageId),
        reply_to_author: context.author,
        reply_to_excerpt: context.excerpt,
        thread_name: context.thread_name,
    }
}

/// `POST /api/v1/post-proposals` — what `post_reply` does, for a caller that speaks REST rather
/// than MCP: propose a post and post nothing, or — when the owner has turned off "Ask me before the
/// voice agent sends" — post it at once. `#264 voice-send-approval`.
///
/// A direct send that fails partway answers like the reply route: 207 with the unsent remainder.
pub async fn propose_post(
    State(state): State<AppState>,
    _scope: WriteScope,
    Json(request): Json<ProposeRequest>,
) -> Result<Response, ApiError> {
    let outcome = crate::send_approval::voice_post(
        &state,
        &request.channel_id,
        &request.text,
        request.reply_to.as_deref(),
        request.user_request.as_deref(),
        crate::store::SendOrigin::Rest,
    )
    .await;
    match outcome {
        // `#511 voice-explicit-send-only`. Nothing proposed or posted: the user did not ask.
        Ok(crate::send_approval::VoicePost::Refused { refusal }) => Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "send_not_requested",
            refusal.sentence(),
        )),
        Ok(crate::send_approval::VoicePost::Proposed { channel, proposal }) => {
            Ok(Json(ProposedResponse {
                sent: false,
                serial: proposal.serial,
                result: ops::proposal_notice(&channel, &proposal),
            })
            .into_response())
        }
        Ok(crate::send_approval::VoicePost::Sent {
            channel,
            serial,
            parts,
            text,
            reply_to,
            ..
        }) => Ok(Json(ProposedResponse {
            sent: true,
            serial,
            result: crate::send_approval::sent_notice(&channel, &text, reply_to.as_deref(), &parts),
        })
        .into_response()),
        // The same words to the same place moments after an earlier direct send: nothing posted.
        // Answered as that send was when it is known to have posted — an idempotent replay — and
        // refused with the sentence otherwise, so no caller reads a repeat as a new post.
        Ok(crate::send_approval::VoicePost::Repeat {
            channel,
            earlier,
            text,
        }) => {
            let result = crate::send_approval::repeat_notice(&channel, &earlier, &text);
            if earlier.outcome == crate::post_gate::DirectOutcome::Sent {
                Ok(Json(ProposedResponse {
                    sent: true,
                    serial: earlier.serial,
                    result,
                })
                .into_response())
            } else {
                Err(ApiError::new(StatusCode::CONFLICT, "post_repeated", result))
            }
        }
        Err(error) => match PartialReplyResponse::from_error(error) {
            Ok(partial) => Ok((StatusCode::MULTI_STATUS, Json(partial)).into_response()),
            Err(other) => Err(other.into()),
        },
    }
}

/// `GET /api/v1/post-proposals` — the post waiting for confirmation, long-polled.
///
/// Without `wait` it answers at once. With it, the answer waits until the pending proposal is no
/// longer the one numbered `seen` — a new one, or none because it was sent, cancelled, or expired
/// — or until `wait` seconds pass.
///
/// `#270 voice-transcript-markers`: with `sent_after`, the answer also carries the send memory's
/// sends past that number, and the wait ends when one settles. Every answer says how far the
/// memory has numbered (`sends_through`), what became of the proposals the gate remembers
/// (`settled`), and the server's clock (`now_ms`).
pub async fn pending_post(
    State(state): State<AppState>,
    _scope: WriteScope,
    Query(query): Query<PendingQuery>,
) -> Result<Json<crate::contract::PendingPostResponse>, ApiError> {
    let proposal = match query.wait {
        None | Some(0) => state.post_gate.pending(),
        Some(seconds) => {
            let wait = std::time::Duration::from_secs(seconds.min(PROPOSAL_WAIT_MAX_SECONDS));
            state
                .post_gate
                .wait_for_change(query.seen, query.sent_after, wait)
                .await
        }
    };
    let instance = state.post_gate.instance();
    let (sends, sends_through) = match query.sent_after {
        Some(after) => {
            let (sends, through) = state.post_gate.sends_after(after);
            (
                sends
                    .into_iter()
                    .map(|send| crate::contract::VoiceSend::published(send, instance))
                    .collect(),
                through,
            )
        }
        None => (Vec::new(), state.post_gate.sends_through()),
    };
    let proposal = match proposal {
        Some(proposal) => Some(pending_view(&state, proposal).await),
        None => None,
    };
    Ok(Json(crate::contract::PendingPostResponse {
        proposal,
        instance: instance.to_owned(),
        sends,
        sends_through: Some(sends_through),
        settled: state
            .post_gate
            .fates()
            .into_iter()
            .map(|(serial, fate)| crate::contract::ProposalSettled { serial, fate })
            .collect(),
        now_ms: Some(crate::store::now_ms()),
    }))
}

/// `POST /api/v1/post-proposals/commit` — the owner confirmed; post it, once.
///
/// Refused, posting nothing, with `proposal_unknown` (404), `proposal_expired` (410), or
/// `proposal_used`, `proposal_superseded`, `proposal_mismatch` (409). A post that fails after the
/// gate accepted answers like the reply route: 207 with the unsent remainder when part went out.
pub async fn commit_post(
    State(state): State<AppState>,
    _scope: WriteScope,
    Json(request): Json<CommitRequest>,
) -> Result<Response, ApiError> {
    let restated = crate::post_gate::Binding {
        channel_id: request.channel_id,
        text: request.text,
        reply_to: request.reply_to,
    };
    match ops::commit_proposal(&state, &request.handle, &restated, request.confirmed_by).await {
        Ok(ops::Committed {
            serial,
            send_seq,
            mut posted,
            mut parts,
        }) => {
            if let Some(channel) = state.channel(&restated.channel_id) {
                crate::render::fill(
                    &state.config,
                    &state.headings,
                    &channel,
                    std::slice::from_mut(&mut posted),
                );
                crate::render::fill(&state.config, &state.headings, &channel, &mut parts);
            }
            Ok(Json(crate::contract::CommittedPostResponse {
                serial,
                send_seq,
                posted,
                parts,
            })
            .into_response())
        }
        Err(ops::CommitError::Refused(why)) => Err(why.into()),
        Err(ops::CommitError::Post {
            error,
            serial,
            send_seq,
        }) => match PartialReplyResponse::from_error(*error) {
            Ok(partial) => Ok((
                StatusCode::MULTI_STATUS,
                Json(PartialReplyResponse {
                    serial: Some(serial),
                    send_seq,
                    ..partial
                }),
            )
                .into_response()),
            Err(other) => Err(other.into()),
        },
    }
}

/// `POST /api/v1/post-proposals/cancel` — withdraw the pending proposal without posting it.
pub async fn cancel_post(
    State(state): State<AppState>,
    _scope: WriteScope,
    Json(request): Json<CancelRequest>,
) -> Result<StatusCode, ApiError> {
    ops::cancel_proposal(&state, &request.handle)?;
    Ok(StatusCode::NO_CONTENT)
}

/// A slow-path question for the coding agents.
#[derive(Debug, Deserialize)]
pub struct AskRequest {
    /// The question.
    pub question: String,
}

/// `POST /api/v1/channels/{channel_id}/ask` — the slow-path seam. Not implemented in v0.
pub async fn ask(
    State(state): State<AppState>,
    _scope: WriteScope,
    Path(channel_id): Path<String>,
    Json(request): Json<AskRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let info = state.channel(&channel_id).ok_or(OpError::UnknownChannel)?;
    match state.agent.ask(&info.id, &request.question).await {
        Ok(answer) => Ok(Json(serde_json::json!({ "answer": answer }))),
        Err(error) => Err(ApiError::new(
            StatusCode::NOT_IMPLEMENTED,
            "agent_backend_unavailable",
            error.to_string(),
        )),
    }
}

/// Query parameters for the two live streams. Their own struct (`#3453`),
/// since neither route took a query before this.
#[derive(Debug, Default, Deserialize)]
pub struct StreamQuery {
    /// `true` to carry this server's own system messages where they stand,
    /// marked (`#3453 vibe-talk-system-messages`). Absent or `false` hides
    /// them, so a page from
    /// before the flag reads the channel the way it always did. The flag
    /// belongs to the connection, so toggling it means reconnecting.
    pub include_system: Option<bool>,
}

/// `GET /api/v1/channels/{channel_id}/stream` — Server-Sent Events for one channel.
///
/// Read scope, and the same allowlist as every other channel route: see [`ops::watch`] for why the
/// gate is there rather than here. A channel outside the configuration answers `404
/// unknown_channel`, never a 200 that streams nothing.
///
/// **`Last-Event-ID` is honoured.** A browser reconnecting sends back the last `id:` it saw and
/// gets only what came after it, out of the hub's bounded replay tail. That is what "reconnection
/// must not duplicate or drop messages" means in practice, and the two failure directions are
/// treated differently on purpose: a repeat is de-duplicated by id on the page, and a subscriber
/// that fell too far behind gets one `event: reset` and the stream ENDS, so the page re-reads
/// through `/messages` rather than silently skipping the gap.
///
/// **Every event says whether it is `replayed`.** An attach with no `Last-Event-ID` gets the whole
/// tail, and on the wire a replayed message is otherwise indistinguishable from one that arrived a
/// moment ago — so a page could not avoid announcing two hundred old messages to a live, billed
/// conversation as news. See [`crate::live::events`].
///
/// **`?include_system=true` carries this server's own system messages** (`#3453`), marked and where they
/// stand, in the replay tail and live alike; without it they're skipped with no id of their own,
/// so a reconnect re-skips them or delivers them if the thread has since surfaced. The flag belongs
/// to the connection, which is why toggling it means reconnecting. A landed thread list follows the
/// same flag, and transcripts drop out of both whatever it's set to.
///
/// **`Cache-Control: no-store`** because the body is channel text belonging to one credential, and
/// **`X-Accel-Buffering: no`** because an nginx-shaped reverse proxy in front of this will
/// otherwise buffer the response and deliver nothing until it is large enough — which presents as
/// a stream that works locally and is dead behind the tunnel.
///
/// One more thing a reader of the access log needs: **this route leaves exactly one line, at
/// attach, with `millis=0`**. [`crate::http::access_layer::log_requests`] returns as soon as the
/// status is known, and for a streaming body that is before a single event has gone out — so a
/// stream held open for an hour still logs zero milliseconds. A test in `tests/logging.rs` pins
/// that rather than leaving it to be misread as an instant request.
pub async fn stream(
    State(state): State<AppState>,
    ReadScope(caller): ReadScope,
    headers: HeaderMap,
    Path(channel_id): Path<String>,
    Query(query): Query<StreamQuery>,
) -> Result<Response, ApiError> {
    let after = headers
        .get("last-event-id")
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| crate::model::MessageId(value.to_owned()));
    let (channel, subscription) = ops::watch(&state, &channel_id, after.as_ref())?;
    let body = axum::response::sse::Sse::new(crate::live::events(
        subscription,
        state.clone(),
        channel,
        caller,
        system_wanted(query.include_system),
    ))
    .keep_alive(axum::response::sse::KeepAlive::new().interval(std::time::Duration::from_secs(15)));
    Ok((
        [
            (header::CACHE_CONTROL, "no-store"),
            (
                axum::http::HeaderName::from_static("x-accel-buffering"),
                "no",
            ),
        ],
        body,
    )
        .into_response())
}

/// `GET /api/v1/live/stream` — every listed channel's arrivals, as Server-Sent Events. `#337
/// voice-relay-silent`.
///
/// A message arrived in a channel the owner watches while he was in a call, and the call never
/// heard of it: the page followed one stream, the channel on screen's, so a message anywhere else
/// could not reach the agent however it was set to read new messages out. A page in a call reads
/// this as well, and relays what it carries.
///
/// The same read scope, headers and access-log line as [`stream`], and the same payloads; what
/// differs is said at [`crate::live::all_events`]: nothing of the past on a fresh attach, one
/// cursor over every channel as each event's `id`, a channel off the list not carried, and a
/// cursor it cannot resume from answered with `event: reset`. `?include_system=true` means what it means
/// on [`stream`], except that a suppressed envelope goes out as a
/// bare cursor here, as a message for a channel off the list does.
pub async fn stream_all(
    State(state): State<AppState>,
    ReadScope(caller): ReadScope,
    headers: HeaderMap,
    Query(query): Query<StreamQuery>,
) -> Response {
    let after = headers
        .get("last-event-id")
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let subscription = state.live.subscribe_all(after);
    let body = axum::response::sse::Sse::new(crate::live::all_events(
        subscription,
        state.clone(),
        caller,
        system_wanted(query.include_system),
    ))
    .keep_alive(axum::response::sse::KeepAlive::new().interval(std::time::Duration::from_secs(15)));
    (
        [
            (header::CACHE_CONTROL, "no-store"),
            (
                axum::http::HeaderName::from_static("x-accel-buffering"),
                "no",
            ),
        ],
        body,
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use crate::http::assets::VOICE_JS;

    mod page_source {
        include!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/support/page_source.rs"
        ));
    }

    fn voice_source() -> String {
        page_source::page_source(&[
            "src/view/voice",
            "src/present/call",
            "src/core/speech",
            "src/view/channel/scrollkeep.ts",
            "src/view/channel/folding.ts",
            "src/view/channel/channelrows.ts",
        ])
    }

    fn channel_name_source() -> String {
        // Only the owners moved out of voice.js join its existing label rule. Presentation
        // metadata (for example a call seam's label) is a different domain.
        page_source::page_source(&[
            "src/view/voice",
            "src/view/settings",
            "src/view/channel/readcore.ts",
            "src/view/channel/olderwalks.ts",
            "src/view/channel/channelhead.ts",
            "src/view/shell/channeldirectory.ts",
        ])
    }

    #[test]
    fn the_voice_page_pluralizes_and_prefers_the_operators_own_clock() {
        // Both defects were fixed first on the older page that used to be served at `/` and never
        // carried across, and this guard only covered that page — so the page the owner actually
        // uses kept printing "message(s)" and UTC while the suite stayed green. That page is gone
        // (`#302 root-is-the-app`); the guard is over the one page there is.
        assert!(
            !VOICE_JS.contains("(s)"),
            "web/voice.js still renders a parenthesised plural"
        );
        assert!(
            voice_source().contains("function channelSummary("),
            "the count helper is what keeps the fetch window from being read as a channel total"
        );
        assert!(
            voice_source().contains("complete !== true"),
            "a server too old to send `complete` must be treated as unknown, not as complete"
        );
        // How a message's time is worded moved into the presentation module (`#624
        // voice-page-modularity`), which the page runs as it is.
        assert!(
            include_str!("../../web/src/present/time/clock.ts").contains("message.spoken_time ||"),
            "the channel view must prefer the zone-converted time the server already computed"
        );
    }

    #[test]
    fn the_relay_quotes_the_prepared_body_and_the_row_still_shows_the_raw_one() {
        let source = voice_source();
        // Two claims, and a guard that only made the first would let the fix undo itself. The
        // relay must say the PREPARED body — quoting `content` there is how `read new` came to
        // spell nineteen-digit ids out loud, and it happened because that turn is the one built
        // in the browser rather than on the server. And the row must keep showing the RAW body:
        // a letter is only recoverable because the id it stands for is on the screen beside it,
        // so a page that showed the prepared text in both places would have made the
        // substitution lossy rather than merely quiet.
        let relay = function_body(&source, "function relayLine(");
        assert!(
            relay.contains("message.spoken_content ||"),
            "the call relays the raw body again, so ids are read aloud digit by digit"
        );
        // `combinedContent` is the single place a channel row's text comes from, so it is the
        // single place this half can be checked. It must read the raw field and nothing else. It
        // is web/src/present/rows' now (`#624 voice-page-modularity`), which the page runs as is.
        let row = include_str!("../../web/src/present/rows/rowdata.ts")
            .split_once("const combinedContent =")
            .map(|(_, rest)| rest.split_once(";\n").map_or(rest, |(body, _)| body))
            .expect("web/src/present/rows/rowdata.ts no longer defines `combinedContent`");
        assert!(
            row.contains("m.content"),
            "the channel row must render what was actually written"
        );
        assert!(
            !row.contains("spoken_content"),
            "the channel row shows the spoken rewrite, so the id a letter stands for is nowhere \
             on screen and the substitution has become lossy"
        );
    }

    /// One function body in the page sources, including a function nested in a mounted owner.
    /// Its closing brace is at the declaration's indentation. Stopping at the next column-zero
    /// declaration would silently include sibling functions after an owner move.
    fn function_body<'a>(source: &'a str, signature: &str) -> &'a str {
        let start = source
            .find(signature)
            .unwrap_or_else(|| panic!("the page sources no longer define `{signature}`"));
        let line = source[..start].rsplit('\n').next().unwrap_or("");
        let indent: String = line
            .chars()
            .take_while(|character| character.is_whitespace())
            .collect();
        let rest = &source[start + signature.len()..];
        let end = rest.find(&format!("\n{indent}}}")).unwrap_or_else(|| {
            panic!("`{signature}` has no closing brace at its declaration's indentation")
        });
        &rest[..end]
    }

    #[test]
    fn function_body_does_not_borrow_a_nested_siblings_calls() {
        let source = "export function mount() {\n  function first() {\n    keep();\n  }\n  async function second() {\n    foldable();\n  }\n}\n";
        assert!(function_body(source, "function first(").contains("keep()"));
        assert!(!function_body(source, "function first(").contains("foldable()"));
        assert!(function_body(source, "function second(").contains("foldable()"));
    }

    #[test]
    fn both_message_lists_on_the_voice_page_fold_long_messages_the_same_way() {
        let source = voice_source();
        // `#47 scrollback-stability`. The page renders two message lists — the voice transcript
        // and the channel view — and the whole point of the folding work is that they behave
        // IDENTICALLY, because they sit one switch apart and a reader moves between them without
        // thinking about it. That is not a property of a shared helper existing; it is a property
        // of both call sites using it. A fix landed on one list and not the other is the exact
        // defect this file's other guard was written for, and it cost a round trip that time.
        assert!(
            source.contains("function foldable("),
            "the folding idiom must be ONE function, not a behaviour each list implements"
        );
        // `function line(` used to be the transcript's entry here. `#128 transcript-history`
        // split BUILDING a transcript row from PLACING one, for the same reason `#63` split the
        // seam: a row restored from the record is PREPENDED above the reader in one anchored
        // mutation, so it cannot go through the function that appends to the end and follows.
        // `turnNode` is now the thing that decides what a turn looks like, and therefore the
        // thing that has to fold. The property asserted is unchanged; the name moved.
        // `#270 voice-transcript-markers`: a frozen send card is a row of the transcript too, and
        // folds a long message as every other row does.
        for renderer in [
            "function turnNode(",
            "function discordNode(",
            "function sentCardNode(",
        ] {
            assert!(
                function_body(&source, renderer).contains("foldable("),
                "`{renderer}` in the page sources no longer folds long messages, so the two message \
                 lists on the page disagree about what a long message looks like"
            );
        }
        // Which only means anything while both places that put a turn on screen go through it:
        // the live call's `line`, and the run of restored turns the walk back prepends. A second
        // row builder is how the record ends up folding differently from the call.
        for placer in ["function line(", "function restoredRun("] {
            assert!(
                function_body(&source, placer).contains("turnNode("),
                "`{placer}` in the page sources builds a transcript row of its own instead of the \
                 one that folds"
            );
        }
        // And the anchoring that goes with it: an arrival must be conditional, never the old
        // unconditional jump.
        assert!(
            source.contains("function followIfPinned("),
            "an arrival must follow the newest line only when the reader was already there"
        );
        // `function seam(` used to be in this list. `#63 status-line-placement` split BUILDING a
        // seam from PLACING one — the channel's summary is a seam at the head of its own list, and
        // placing it at the end of the transcript would be wrong — so the thing that appends to
        // the transcript, and therefore the thing that has to decide whether to follow, is
        // `transcriptSeam`. The property asserted is unchanged; the name of the function that has
        // to satisfy it moved.
        // `#269 approval-card-inline` and `#270 voice-transcript-markers` put more things at the
        // end of the list: the send card, and what it becomes — a frozen card, or a draft's "Not
        // sent" line — which `placeInConversation` puts there. Each follows only a reader who was
        // already at the newest line.
        for renderer in [
            "function line(",
            "function transcriptSeam(",
            "function showPostProposal(",
            "function placeInConversation(",
        ] {
            let body = function_body(&source, renderer);
            assert!(
                body.contains("followIfPinned("),
                "`{renderer}` in the page sources appends without deciding whether to follow"
            );
            assert!(
                !body.contains("scrollToNewest("),
                "`{renderer}` in the page sources scrolls on every arrival again, which is the \
                 defect: a reader looking at older messages gets thrown to the bottom"
            );
        }
        // And the function that moves the card between the lists never scrolls one.
        assert!(
            !function_body(&source, "function placePostCard(").contains("scrollToNewest("),
            "`placePostCard` in the page sources scrolls the list it puts the card in"
        );
    }

    #[test]
    fn typed_input_on_the_voice_page_has_exactly_one_send_path() {
        let source = voice_source();
        // `#43 typed-input`. The same argument as the folding guard above, one issue later. Three
        // things now put a client event on the conversation socket — the composer's Send, the
        // Enter key, and the presence ping while somebody is typing — and `#59 text-entry-button`
        // and `#60 canned-prompt-buttons` add more. Each one that grows its own
        // `socket.send(JSON.stringify(...))` is a place the guards can drift: the readyState
        // check, the visible refusal when there is no call, the local echo of the turn and the
        // de-duplication of the vendor's echo all live in these two functions, and a second copy
        // gets some subset of them.
        //
        // So: one writer, and the composer's callers go through it.
        assert!(
            source.contains("function sendClientEvent("),
            "the one place a JSON client event reaches the conversation socket is gone"
        );
        for caller in ["function sendUserMessage(", "function noteComposing("] {
            assert!(
                function_body(&source, caller).contains("sendClientEvent("),
                "`{caller}` in the page sources writes to the socket by some other route, so the \
                 readyState guard and the visible refusal are no longer on every send"
            );
        }
        // The audio path is the ONE deliberate exception, and it is documented as one in
        // the page sources: it is called every 4096 samples, holds the socket in a closure and does
        // its own readyState check. Pinned so that "the exception" cannot quietly become "the
        // rule" by a second hot-path send appearing beside it.
        assert!(
            function_body(&source, "function startCapture(").contains("user_audio_chunk"),
            "the microphone frames no longer go out from startCapture"
        );
        assert_eq!(
            source.matches("user_audio_chunk:").count(),
            1,
            "the page writes microphone frames from more than one place"
        );
        // A typed turn is rendered locally because the vendor may never echo it back, which makes
        // suppressing the echo — if there is one — the other half of the same decision. Losing
        // either half puts the sentence on screen twice or not at all.
        let typed = function_body(&source, "function sendUserMessage(");
        assert!(
            typed.contains("line(\"you\""),
            "a typed turn is no longer rendered when it is sent, so it exists only if the vendor \
             chooses to echo it"
        );
        assert!(
            source.contains("function isEchoOfTyped("),
            "nothing suppresses the vendor's echo of a typed turn, so it can render twice"
        );
    }

    /// Every place the page names a channel, and the one function that decides the name.
    ///
    /// The list is the point. `#39 channel-alias` reached the voice agent and this page while the
    /// older page then served at `/` went on printing the configured label, so one deployment
    /// showed two names for one channel; a renderer added beside these and written against the
    /// label directly would do the same within one page.
    // Both pickers and the head of the channel on its three writers.
    // loadOlderPage writes older pages; drawChannelPage writes the newest page and late reads.
    const NAMES_A_CHANNEL: &[&str] = &[
        "function fillChannelSelect(",
        "function drawChannelPage(",
        "function loadOlderPage(",
        "function restateChannelSeam(",
    ];

    #[test]
    fn the_page_calls_a_channel_what_the_operator_called_it() {
        // `#39 channel-alias`. `ChannelInfo::display_name` is the rule on this side of the wire;
        // `channelName` is the same rule in the browser. The RULE is asserted over the bytes the
        // page is served, and so is every call site of it.
        let source = channel_name_source();
        let name = "the legacy page and its voice/settings owners";
        let rule = function_body(&source, "function channelName(");
        assert!(
            rule.contains("channel.alias"),
            "{name} defines channelName without consulting the operator's own name for the \
             channel"
        );
        assert!(
            rule.contains("channel.label"),
            "{name} defines channelName without the configured label as its fallback, so \
             clearing an alias would leave the channel with no name at all"
        );
        for renderer in NAMES_A_CHANNEL {
            let body = function_body(&source, renderer);
            assert!(
                body.contains("channelName("),
                "`{renderer}` in {name} names a channel without going through channelName, \
                 so this deployment can show two different names for one channel"
            );
            assert!(
                !body.contains(".label"),
                "`{renderer}` in {name} reads the configured label directly again, which is \
                 the defect: the alias is ignored wherever that is done"
            );
        }
    }

    #[test]
    fn the_page_grows_no_second_opinion_about_a_channels_name() {
        let source = channel_name_source();
        // The other half, and the half that keeps the list above honest: a call site added later
        // is not covered by a list written today. `.label` is the shape of the defect, so it is
        // allowed in exactly two places — the fallback inside `channelName`, and the channel
        // facts line in Settings (`#3418 hide-channel` extracted it from the alias editor, so a
        // Hide can redraw that line alone), which names the configured label deliberately so
        // the owner can see what clearing would go back to.
        assert_eq!(
            channel_label_reads_in_voice_page(&source),
            3,
            "the page reads a channel's configured label somewhere other than the fallback \
             inside channelName and the two sentences the channel facts line shows"
        );
        assert_eq!(
            function_body(&source, "function renderChannelFacts(")
                .matches(".label")
                .count(),
            2,
            "the channel facts line in Settings must be where the other two readings of the \
             configured label are; if they moved, this count is guarding the wrong thing"
        );
        assert!(
            function_body(&source, "function renderAliasEditor(")
                .contains("renderChannelFacts(channel)"),
            "the alias editor no longer draws the channel facts line, so the configured label \
             the count above allows is not what Settings shows beside the name"
        );
    }

    fn channel_label_reads_in_voice_page(source: &str) -> usize {
        // Read-aloud metadata also has a label. Exempt only its accesses in the function that
        // binds `speech` to `config.read_aloud`; channel.label in that same function still counts.
        let config = function_body(source, "function applyClientConfig(");
        assert!(config.contains("const speech = config.read_aloud;"));
        let without_speech_label = config.replace("speech.label", "speech_provider_name");
        source
            .replacen(config, &without_speech_label, 1)
            .matches(".label")
            .count()
    }

    #[test]
    fn speech_metadata_exemption_does_not_hide_direct_channel_labels() {
        let source = channel_name_source();
        let config = function_body(&source, "function applyClientConfig(");
        let changed = source.replacen(config, &format!("{config}\n  heading = channel.label;"), 1);
        assert_eq!(channel_label_reads_in_voice_page(&changed), 4);
        let changed = format!("{source}\nheading = speech.label;\n");
        assert_eq!(channel_label_reads_in_voice_page(&changed), 4);
    }
}

// --- durable state: the conversation transcript, and this server's own inbox ----------------
//
// These five conversation routes are the only handlers on this server that do not consult
// `ops::allowed`, because a conversation is not a channel: it is the owner's own session with
// the agent, held on this page, and there is no allowlist for it. What takes the place of that
// gate is `ConversationId::parse`, which every one of them runs first.
//
// ALL OF THEM REQUIRE THE WRITE SCOPE, including the reads. A transcript is the owner's own
// speech plus whatever channel text the agent read aloud to him, which is strictly more sensitive
// than a digest of a channel he already allowlisted — and the web app, the only thing that uses
// these, already holds the write token. A read-scope token deliberately gets 403 here, and a test
// asserts that rather than assuming it.
//
// NONE OF THEM IS AN MCP TOOL, and a test in tests/mcp.rs holds that line. The model does not
// need the owner's transcript to answer a question about a channel, and text that reaches a model
// is text that leaves this machine.

/// A stored conversation listing.
#[derive(Debug, Serialize)]
pub struct ConversationsResponse {
    /// Conversations, most recently active first.
    pub conversations: Vec<ConversationSummary>,
    /// Standing reminder that a transcript quotes third-party channel text.
    pub untrusted_content_notice: &'static str,
}

/// `GET /api/v1/conversations`
pub async fn list_conversations(
    State(state): State<AppState>,
    _scope: WriteScope,
) -> Result<Response, ApiError> {
    let conversations = state.store.conversations().await?;
    Ok(no_store(Json(ConversationsResponse {
        conversations,
        untrusted_content_notice: untrusted::NOTICE,
    })))
}

/// One stored conversation, in full.
#[derive(Debug, Serialize)]
pub struct ConversationResponse {
    /// The conversation's id.
    pub id: ConversationId,
    /// Its turns, oldest first.
    pub turns: Vec<Turn>,
    /// Standing reminder that a transcript quotes third-party channel text.
    pub untrusted_content_notice: &'static str,
}

/// Whether a transcript read includes record rows. `#270 voice-transcript-markers`.
#[derive(Debug, Default, Deserialize)]
pub struct RecordsQuery {
    /// `1` for record rows — sends, markers — and every row's detail. Absent is a read exactly as
    /// a page from before them made it.
    pub records: Option<u8>,
}

impl RecordsQuery {
    fn wanted(&self) -> bool {
        self.records == Some(1)
    }
}

/// `GET /api/v1/conversations/{conversation_id}`
pub async fn conversation(
    State(state): State<AppState>,
    _scope: WriteScope,
    Path(conversation_id): Path<String>,
    Query(query): Query<RecordsQuery>,
) -> Result<Response, ApiError> {
    let id = ConversationId::parse(&conversation_id)?;
    // Record rows and details stay out of what a page did not ask for. `#270
    // voice-transcript-markers`: the store hands back everything, because the replay reads it.
    let turns = state.store.turns(&id).await?;
    let turns = if query.wanted() {
        turns
    } else {
        turns
            .into_iter()
            .filter_map(Turn::without_records)
            .collect()
    };
    Ok(no_store(Json(ConversationResponse {
        id,
        turns,
        untrusted_content_notice: untrusted::NOTICE,
    })))
}

/// Query parameters for one step of a walk back through the transcript.
#[derive(Debug, Default, Deserialize)]
pub struct TranscriptQuery {
    /// How many turns this step should return. Clamped to
    /// [`crate::store::MAX_TRANSCRIPT_PAGE`]; defaults to
    /// [`crate::store::DEFAULT_TRANSCRIPT_PAGE`].
    pub limit: Option<u16>,
    /// The `next` token from the previous step. Absent means "start at the newest".
    pub before: Option<String>,
    /// `1` for record rows and details. `#270 voice-transcript-markers`; see [`RecordsQuery`].
    pub records: Option<u8>,
}

/// One turn of the record, with what a page needs to place it.
#[derive(Debug, Serialize)]
pub struct TranscriptTurn {
    /// Which conversation it was said in, so a reader can be shown where one call ended.
    pub conversation_id: ConversationId,
    /// Its position within that conversation.
    pub seq: i64,
    /// Who said it.
    pub speaker: Speaker,
    /// What was said. UNTRUSTED when the agent was reading a channel aloud.
    pub text: String,
    /// When the server recorded it.
    pub at_ms: i64,
    /// What the row records beyond words, on a read that asked for records. `#270
    /// voice-transcript-markers`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<crate::store::TurnDetail>,
}

/// One step backwards through everything that has been said.
#[derive(Debug, Serialize)]
pub struct TranscriptResponse {
    /// The turns, NEWEST FIRST. The page reverses what it draws; see
    /// [`crate::store::StateStore::transcript`] for why the limit is applied at this end.
    pub turns: Vec<TranscriptTurn>,
    /// Whether anything older than the last of them is still held.
    pub has_more: bool,
    /// Hand this back as `before` to take the next step. Absent only when nothing came back.
    pub next_before: Option<String>,
    /// The page size that actually applied, after clamping.
    pub limit: u16,
    /// Standing reminder that a transcript quotes third-party channel text.
    pub untrusted_content_notice: &'static str,
}

/// `GET /api/v1/transcript`
///
/// **Write scope, like every other route over the transcript**, and for the reason in the block
/// comment above them: this is the owner's own speech plus whatever channel text the agent read
/// out to him.
///
/// A SEPARATE ROUTE FROM `GET /api/v1/conversations/{id}`, not a `limit` bolted onto it. The two
/// answer different questions and a single route could not answer both honestly: that one returns
/// ONE conversation whole, which is what resuming needs and what a page cannot bound; this one
/// returns the newest N turns from ANYWHERE, which is what browsing needs and which no
/// conversation-shaped read can express — the newest forty turns routinely span two calls, and on
/// a long call they are a suffix of one.
pub async fn transcript(
    State(state): State<AppState>,
    _scope: WriteScope,
    Query(query): Query<TranscriptQuery>,
) -> Result<Response, ApiError> {
    // Parsed, never trusted, and a bad one is refused rather than quietly treated as "start from
    // the newest": silently rewinding a walk puts the reader somewhere other than where they were
    // with nothing on screen saying so.
    let before = query
        .before
        .as_deref()
        .map(crate::store::TranscriptCursor::parse)
        .transpose()?;
    let limit = query
        .limit
        .unwrap_or(crate::store::DEFAULT_TRANSCRIPT_PAGE)
        .clamp(1, crate::store::MAX_TRANSCRIPT_PAGE);
    let page = state
        .store
        .transcript(limit, before.as_ref(), query.records == Some(1))
        .await?;
    Ok(no_store(Json(TranscriptResponse {
        has_more: page.has_more,
        next_before: page
            .next
            .as_ref()
            .map(crate::store::TranscriptCursor::encode),
        limit,
        turns: page
            .turns
            .into_iter()
            .map(|entry| TranscriptTurn {
                conversation_id: entry.conversation,
                seq: entry.seq,
                speaker: entry.turn.speaker,
                text: entry.turn.text,
                at_ms: entry.turn.at_ms,
                detail: entry.turn.detail,
            })
            .collect(),
        untrusted_content_notice: untrusted::NOTICE,
    })))
}

/// A reconstruction of an earlier conversation, and everything needed to describe it honestly.
#[derive(Debug, Serialize)]
pub struct ReplayResponse {
    /// The payload to send on the new socket. EMPTY when there is nothing to resume from.
    pub text: String,
    /// How many turns are in it.
    pub included: usize,
    /// How many older turns were left out. Non-zero means the interface must say "in part".
    pub dropped: usize,
    /// Whether the budget, rather than the transcript running out, is what stopped it.
    pub truncated: bool,
    /// How many words the included lines hold, counting only what was said or sent, split on
    /// whitespace. `#270 voice-transcript-markers`: what the new conversation's seam says it was
    /// sent.
    pub words: usize,
    /// How many calls its lines come from: the conversation asked for and the ones before it, up
    /// to [`crate::replay::RECAP_SPAN_MS`] back. `#649 voice-agent-tools`.
    pub conversations: usize,
    /// The budget that produced it.
    pub policy: crate::replay::ReplayPolicy,
    /// How the page should hand `text` to the hosted vendor. A `vibe-talk-v1` call sends it in the
    /// protocol's `replay` frame instead, whatever this says (`#331 resume-on-websocket`).
    pub transport: crate::replay::Transport,
    /// Whether the operator has turned resuming on at all.
    ///
    /// Reported rather than answered with a 404, because "off" and "nothing to resume from" are
    /// different things the page has to say differently. A route that refused would collapse them.
    pub enabled: bool,
    /// Standing reminder that a transcript quotes third-party channel text.
    pub untrusted_content_notice: &'static str,
}

/// `GET /api/v1/conversations/{conversation_id}/replay`
///
/// **Write scope, like every other conversation route**, and for the same reason: what comes back
/// is the transcript itself, rendered. If a read token could fetch this it could fetch the
/// transcript, and the block comment above says why it may not.
///
/// Server-side rather than in the page, for two reasons. The budget policy is then testable in
/// Rust and shared with the billed harness that is the only thing able to say whether the vendor
/// honours the payload at all; and the transcript already lives here, so building it in the
/// browser would mean shipping the whole record to the page in order to throw most of it away.
///
/// **Disabled is a 200, not a refusal.** `enabled: false` with an empty `text` is a state the page
/// renders ("the agent starts fresh"); a 404 would be indistinguishable from a conversation that
/// was never stored, and the page would say the wrong one of those two things.
pub async fn replay(
    State(state): State<AppState>,
    _scope: WriteScope,
    Path(conversation_id): Path<String>,
) -> Result<Response, ApiError> {
    let id = ConversationId::parse(&conversation_id)?;
    let settings = &state.config.replay;
    // Not fetched at all when resuming is off. The point of the setting is that prior conversation
    // content is not re-sent to a vendor, and a server that assembled the payload anyway and let
    // the page decide would have already read the whole transcript to do it.
    let (built, conversations) = if settings.enabled {
        let (turns, conversations) =
            crate::replay::recent_turns(state.store.as_ref(), &id, &settings.policy).await?;
        (
            crate::replay::build(&turns, &settings.policy),
            conversations,
        )
    } else {
        (crate::replay::build(&[], &settings.policy), 0)
    };
    let conversations = if built.included > 0 { conversations } else { 0 };
    Ok(no_store(Json(ReplayResponse {
        text: built.text,
        included: built.included,
        dropped: built.dropped,
        truncated: built.truncated,
        words: built.words,
        conversations,
        policy: built.policy,
        transport: settings.transport,
        enabled: settings.enabled,
        untrusted_content_notice: untrusted::NOTICE,
    })))
}

/// One turn to record.
///
/// `#270 voice-transcript-markers` adds the record rows, each checked by
/// [`ops::record_turn`]: a `sent` row names a settled send by `send` and carries no text, a
/// `marker` row carries `marker` and no text, and a `you` row may carry `answer`.
#[derive(Debug, Deserialize)]
pub struct AppendTurnRequest {
    /// Who said it.
    pub speaker: Speaker,
    /// What was said. Empty, or absent, on a record row.
    #[serde(default)]
    pub text: String,
    /// For a `sent` row: the send memory's number for the send it records.
    #[serde(default)]
    pub send: Option<u64>,
    /// For a `you` row: the proposal this spoken answer sent.
    #[serde(default)]
    pub answer: Option<u64>,
    /// For a `marker` row: the marker.
    #[serde(default)]
    pub marker: Option<serde_json::Value>,
}

/// What the store did with it.
#[derive(Debug, Serialize)]
pub struct AppendTurnResponse {
    /// The conversation it went into.
    pub id: ConversationId,
    /// The turn as stored, including the SERVER's timestamp — the page must render this rather
    /// than its own clock, or a restored transcript is stamped with the moment it was reloaded.
    pub turn: Turn,
}

/// `POST /api/v1/conversations/{conversation_id}/turns`
pub async fn append_turn(
    State(state): State<AppState>,
    _scope: WriteScope,
    Path(conversation_id): Path<String>,
    Json(request): Json<AppendTurnRequest>,
) -> Result<Response, ApiError> {
    let id = ConversationId::parse(&conversation_id)?;
    let turn = ops::record_turn(
        &state,
        &id,
        request.speaker,
        request.text,
        ops::RecordAsk {
            send: request.send,
            answer: request.answer,
            marker: request.marker,
        },
    )
    .await
    .map_err(|error| match error {
        ops::RecordError::Store(store) => ApiError::from(store),
        ops::RecordError::Bad(detail) => {
            ApiError::new(StatusCode::BAD_REQUEST, "bad_record", detail)
        }
        ops::RecordError::SendUnknown => ApiError::new(
            StatusCode::NOT_FOUND,
            "send_unknown",
            "this server no longer remembers that send: it restarted, or the send is older than \
             its memory",
        ),
        ops::RecordError::SendRecorded => ApiError::new(
            StatusCode::CONFLICT,
            "send_recorded",
            "that send is already in a transcript",
        ),
    })?;
    Ok(no_store(Json(AppendTurnResponse { id, turn })))
}

/// `DELETE /api/v1/conversations/{conversation_id}`
pub async fn forget_conversation(
    State(state): State<AppState>,
    _scope: WriteScope,
    Path(conversation_id): Path<String>,
) -> Result<Response, ApiError> {
    let id = ConversationId::parse(&conversation_id)?;
    state.store.forget_conversation(&id).await?;
    // Its sends, still in the post gate's memory, are part of what was forgotten. `#270
    // voice-transcript-markers`.
    state.post_gate.forget_sends_claimed_into(id.as_str());
    state.tool_journal.forget(&id);
    // `#512 voice-recap-private-stack`. A recap waiting for the bridge may be a copy of it.
    state.voice_recap.forget();
    Ok(no_store(Json(serde_json::json!({ "forgotten": 1 }))))
}

/// `DELETE /api/v1/conversations`
///
/// It also empties the post gate's send memory (`#270 voice-transcript-markers`): the messages the
/// voice agent sent in the last quarter of an hour, which a page files into the transcript, are
/// part of the record the owner just asked to forget.
pub async fn forget_conversations(
    State(state): State<AppState>,
    _scope: WriteScope,
) -> Result<Response, ApiError> {
    let forgotten = state.store.forget_all_conversations().await?;
    state.tool_journal.forget_all();
    state.post_gate.forget_sends();
    // `#511 voice-explicit-send-only`. What the user said lately is part of that record too.
    state.send_intent.forget();
    // `#512 voice-recap-private-stack`. So is a recap waiting for the bridge's fetch.
    state.voice_recap.forget();
    Ok(no_store(Json(
        serde_json::json!({ "forgotten": forgotten }),
    )))
}

/// What `DELETE /api/v1/storage` erases, by name: every table the store's purge empties, as a
/// reader of the answer knows them, and the message cache file. `tests/message_cache_switch.rs`
/// checks it against the tables the store's purge deletes from.
pub const PURGED: &[&str] = &[
    "conversations",
    "read_marks",
    "summaries",
    "dismissals",
    // `#549 own-read-stored`.
    "own_decided",
    "upstream_clear",
    // `#602 history-settings-and-limits`.
    "history_modes",
    "aliases",
    "noise_rules",
    "noise_exemptions",
    "pins",
    // `#2279 vibe-talk-post-facto-labels`.
    "message_labels",
    // `#1550 thread-list-pins`.
    "thread_pins",
    "thread_pin_revisions",
    "bookmarks",
    "thread_hues",
    "voice_settings",
    "voice_prompt",
    "voice_post_prefix",
    "client_settings",
    "post_keys",
    // `#934 voice-page-reply-parent-arrow`.
    "reply_pointers",
    // `discuss-transcript-persist`.
    "discuss_records",
    // `#1608 agent-transcripts-timeline`.
    "thread_class",
    // `#3453 vibe-talk-system-messages`.
    "system_thread",
    // `#1840 vibe-talk-draft-sync-across-devices`.
    "composer_drafts",
    "tool_journal",
    "message_cache",
];

/// `DELETE /api/v1/storage` — erase EVERYTHING this server holds in its store.
///
/// The operator's erase, and the only complete one of the store there is over HTTP. It is not a
/// complete erase of memory: see the end of this comment for the copies of channel text it leaves.
/// `DELETE /api/v1/conversations` clears transcripts and deliberately leaves the read marks
/// alone, because the two are different records and a control that quietly does more than it
/// says is the failure this project is written against. This route says it does all of it: the
/// transcripts, this server's read marks, the cached summaries — which are the one thing on
/// disk written by third parties — and the per-message inbox overlay `#50 todo-view` adds.
///
/// Write scope, obviously. It exists because [`crate::store::StateStore::purge_everything`] was
/// otherwise trait surface with three implementations and no caller: an erase nobody can invoke
/// is not an erase, it is a claim in a document.
///
/// It also turns every channel's clear-unread setting back to off (`#232 upstream-mark-read`), in
/// the running loop as well as in the store, so nothing more is marked read at a provider once
/// Settings says Off.
///
/// And it empties five of the copies of channel text held in memory: read-aloud's recently
/// fetched messages ([`crate::read_ahead::ReadAhead::clear`], `#191 read-aloud-first-lag`), the
/// messages ElevenLabs has spoken ([`crate::held_audio::HeldAudio::clear`], `#683
/// elevenlabs-credits`), the
/// voice catch-up's channel windows with their journalled pushes
/// ([`crate::recent::RecentWindows::clear`], `#210 voice-catchup-speed`), the recent reads a
/// bridge's recent-view shadow holds waiting for their check ([`crate::recent_view::Shadow::clear`],
/// `#208 persistent-cache`), and the voice agent's recent sends
/// ([`crate::post_gate::PostGate::forget_sends`], `#270 voice-transcript-markers`). The first
/// four refuse what a read already running when the purge came brings back, so none can be
/// refilled from before it; a shadow check already running keeps only counts from its read; and a
/// send still on its way when the purge came is filed nowhere when it settles.
///
/// **It does not empty every copy in memory**, and nothing written about it may say it does. These
/// outlive it until they age out, are evicted, or the process restarts:
///
/// * the live stream's replay tail: up to [`crate::live::REPLAY_TAIL`] published changes per
///   channel, with their text, which a page that attaches after the purge is sent;
/// * read-aloud tickets: each holds one message's text as it will be spoken, at most
///   [`crate::speech_tickets::MAX_TICKETS`] of them, for up to
///   [`crate::speech_tickets::TICKET_TTL`];
/// * thread names and their one-sentence summaries already read from the summary cache: this route
///   erases the rows, but [`crate::summarize::threads::ThreadNames`] answers from what it read
///   before;
/// * the sentences the Wit.ai and local voices have spoken, a bounded number of each; and
/// * smaller records, such as the paren tags [`crate::heading::HeadingTags`] has seen.
///
/// Only a restart clears every copy held in memory.
///
/// `#208 persistent-cache`. It erases the message cache file too, which is not in the store: the
/// open one is erased and, while the cache is on, reopened empty, and any other cache file this
/// server made goes with it. The owner's switch for the cache lives beside the store rather than in
/// it, so a purge neither turns the cache back on nor off. The answer's `purged` names every table
/// the store's purge empties, and `message_cache`.
pub async fn purge_storage(
    State(state): State<AppState>,
    _scope: WriteScope,
) -> Result<Response, ApiError> {
    let clearing = state.live.upstream_clear();
    let changing = clearing.changing().await;
    // The send log's memory first, so a post settling during the purge is not filed after it.
    // `#471 replication-c5-post-keys`.
    state.post_keys.forget_settled();
    // `#934 voice-page-reply-parent-arrow`: and which message each reply answered, in memory as in
    // the store.
    state.reply_pointers.forget();
    state.store.purge_everything().await?;
    state.tool_journal.forget_all();
    let forgotten = clearing.forget_all();
    drop(changing);
    // `#602 history-settings-and-limits`. Every channel back to the server's history mode, and
    // nothing queued to be read next.
    state.live.history().clear();
    // Not durable, so not in the list below, but channel text all the same.
    state.read_ahead.clear();
    state.speech.forget_held();
    state.landed.clear();
    state.live.recent().clear();
    state.recent_view_shadow.clear();
    // `#208 persistent-cache`. The message cache file is not in the store, and is erased with it:
    // reopened empty while the cache is on, and the owner's switch, which lives beside the store
    // rather than in it, left as it is.
    // The purge runs whatever the configuration says, since a table taken out leaves an earlier
    // configuration's file for days and this is what erases it then; it is told of only when it
    // erased something, so that a server with no cache logs what it did before the cache existed.
    if let Some(lifecycle) = state.message_cache.lifecycle() {
        let bytes = lifecycle.purge(&state.message_cache).await;
        if bytes > 0 {
            tracing::info!(
                bytes,
                "the store was erased, and every message cache file this server made with it"
            );
        }
    }
    state.post_gate.forget_sends();
    // `#628 documents-index-server`. The fold and its fetched copies go too.
    state.documents.index.clear();
    state.documents.clear_cache();
    // `#511 voice-explicit-send-only`. What the user said lately is part of that record too.
    state.send_intent.forget();
    // `#512 voice-recap-private-stack`. So is a recap waiting for the bridge's fetch.
    state.voice_recap.forget();
    // `#536 mark-own-messages-read`: the synced settings went with the purge.
    state.own_read.forget();
    if forgotten > 0 {
        tracing::info!(
            channels = forgotten,
            "upstream-clear: the store was erased, so every channel is off and nothing more is \
             marked read at its provider"
        );
    }
    Ok(no_store(Json(serde_json::json!({
        "purged": PURGED,
        "detail": "every durable record this server holds has been erased; the store is still \
                   open and usable",
    }))))
}

/// The cache's switch, for a server that has none started: there is no table to switch.
fn message_cache_lifecycle(
    state: &AppState,
) -> Result<&std::sync::Arc<crate::cache::lifecycle::Lifecycle>, ApiError> {
    state.message_cache.lifecycle().ok_or_else(|| {
        ApiError::new(
            StatusCode::CONFLICT,
            "message_cache_not_started",
            "this server has no message cache lifecycle started",
        )
    })
}

/// `PUT /api/v1/message-cache` — the owner's cache verbs. `#208
/// persistent-cache`, `#2846 serve-off-upstream-first`.
///
/// The cache is always on; there is no off state to switch to.
/// `{"enabled": false}` is ERASE: the pending record is written beside the
/// store FIRST, then every cache file this server made is erased and a
/// fresh copy opened; a record that cannot be written still erases the
/// open copy and answers 500 `message_cache_erase_unsaved`, the erase held
/// in memory until retried. `{"enabled": true}` honours any pending erase
/// and (re)opens the file cache, a no-op status when it is already open.
/// Both answer the [`crate::contract::MessageCacheStatus`] they left.
///
/// WRITE scope, and — as with [`set_voice_settings`] — NO TOOL reaches it: the cache is the
/// owner's to keep or throw away. See [`crate::cache::lifecycle`].
pub async fn set_message_cache(
    State(state): State<AppState>,
    _scope: WriteScope,
    Json(request): Json<crate::contract::MessageCacheRequest>,
) -> Result<Response, ApiError> {
    let lifecycle = message_cache_lifecycle(&state)?;
    let status = if request.enabled {
        lifecycle.switch_on(&state.message_cache).await?
    } else {
        lifecycle.switch_off(&state.message_cache).await?
    };
    // An erase (or a pending one honoured) must not leave a landed page
    // handing erased rows back, nor a spent schedule delaying the refill.
    state.landed.clear();
    state.refresh_schedule.clear();
    Ok(no_store(Json(status)))
}

/// `DELETE /api/v1/message-cache` — erase the message cache and keep it on. `#208
/// persistent-cache`, `#2846 serve-off-upstream-first`.
///
/// The same erase as `PUT {"enabled": false}`: the pending record first,
/// then the copy erased and a fresh one opened. WRITE scope, NO TOOL, as
/// [`set_message_cache`].
pub async fn erase_message_cache(
    State(state): State<AppState>,
    _scope: WriteScope,
) -> Result<Response, ApiError> {
    let lifecycle = message_cache_lifecycle(&state)?;
    let status = lifecycle.erase_now(&state.message_cache).await?;
    state.landed.clear();
    state.refresh_schedule.clear();
    Ok(no_store(Json(status)))
}

/// This server's own inbox state.
#[derive(Debug, Serialize)]
pub struct InboxResponse {
    /// Every configured channel, marked or not.
    pub channels: Vec<ops::InboxEntry>,
    /// Said on every inbox answer, not buried in a document: this read state is not Discord's,
    /// in either direction. See [`crate::store::INBOX_NOTICE`].
    pub read_state_notice: &'static str,
}

/// `GET /api/v1/inbox`
pub async fn inbox(State(state): State<AppState>, _scope: ReadScope) -> Result<Response, ApiError> {
    let channels = ops::inbox(&state).await?;
    Ok(no_store(Json(InboxResponse {
        channels,
        read_state_notice: crate::store::INBOX_NOTICE,
    })))
}

/// How far to move a read mark.
#[derive(Debug, Deserialize)]
pub struct MarkReadRequest {
    /// The newest message the owner has been shown.
    pub message_id: String,
    /// Selected thread, when the message came from a thread timeline.
    pub thread_id: Option<String>,
    /// The epoch of the mark the caller last saw (`read_epoch` in `/inbox`, `epoch` here). When
    /// given and the mark has been forgotten since, nothing is written and `applied` is false.
    /// `#458 replication-c9-lattice-fixes`.
    #[serde(default)]
    pub epoch: Option<i64>,
}

/// The mark after the move.
#[derive(Debug, Serialize)]
pub struct MarkReadResponse {
    /// The channel it is about.
    pub channel: ChannelInfo,
    /// The mark as it now stands. Not necessarily what was asked for: a mark never moves
    /// backwards, so a stale client is told where the mark really is. `null` only when the mark
    /// was not applied and the channel has none.
    pub mark: Option<ReadMark>,
    /// False when the request named an epoch the channel has moved past.
    pub applied: bool,
    /// The channel's read-mark epoch as it now stands.
    pub epoch: i64,
    /// See [`crate::store::INBOX_NOTICE`]. Repeated on the mutating route too, because this is
    /// exactly where someone expects the Discord badge to clear.
    pub read_state_notice: &'static str,
}

/// How far to move the source provider's read cursor, and why.
#[derive(Debug, Deserialize)]
pub struct UpstreamReadRequest {
    /// The message to move it through.
    pub message_id: String,
    /// The thread the message stands in, when the caller knows it. The owner's explicit mark
    /// checks that the thread holds the message; an automatic one (`after_reply`) takes it as a
    /// guard alone, so a message in this server's own system thread isn't marked past where the
    /// copy can't place it yet (`#3470`).
    pub thread_id: Option<String>,
    /// The page asks because a reply it sent answered this message (`#300 reply-marks-read`), or
    /// because the owner pressed Shift+E on it to read and collapse it (`#295
    /// shift-e-read-collapse`), not because the owner pressed **Mark read in**. Such a mark is not
    /// asked of the provider again for a message this server has marked through already, nor for
    /// one before it. See [`crate::reply_read`].
    #[serde(default)]
    pub after_reply: bool,
}

/// The result of moving the source provider's read cursor.
#[derive(Debug, Serialize)]
pub struct UpstreamReadResponse {
    /// Channel whose provider cursor moved.
    pub channel: ChannelInfo,
    /// Inclusive message boundary requested by the caller.
    pub through: MessageId,
    /// The contract common to every provider implementation.
    pub upstream_read_notice: &'static str,
    /// For a mark asked `after_reply`, what it came to: `marked`, or `already_marked` and `behind`
    /// when this server had marked that message, or a later one, already and asked nothing; or
    /// `thread_channel` and `scope_unknown` when the provider's cursor covers more than this
    /// channel, or its provider cannot say whether it does, and nothing was asked (`#300
    /// reply-marks-read`); or `system_thread`, asking nothing, when the message stands in this
    /// server's own system thread (`#3470`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outcome: Option<crate::reply_read::UpstreamMark>,
}

/// What a successful source-provider read mark means.
pub const UPSTREAM_READ_NOTICE: &str = "The source chat provider's read cursor was moved through this message. Read cursors only move forward; thread-level behavior is defined by the provider.";

/// What a reply's mark that was not asked of the provider means. `#300 reply-marks-read`.
pub const UPSTREAM_READ_NOT_ASKED_NOTICE: &str = "The source chat provider was not asked to move its read cursor: here it covers more than this channel, the provider cannot say whether it does, or the message stands in vibe-talk's own system thread, and a mark that follows a reply never clears messages vibe-talk never received.";

/// `POST /api/v1/channels/{channel_id}/upstream-read`
pub async fn mark_read_upstream(
    State(state): State<AppState>,
    _scope: WriteScope,
    Path(channel_id): Path<String>,
    Json(request): Json<UpstreamReadRequest>,
) -> Result<Response, ApiError> {
    let channel = state.channel(&channel_id).ok_or(OpError::UnknownChannel)?;
    let through = MessageId(request.message_id);
    // The owner's explicit mark keeps its membership check. An automatic
    // mark takes the thread as a guard alone, as the channel cursor does:
    // proving membership costs a provider read this path deliberately
    // avoids, and a thread it can't prove is exactly the cold copy the
    // guard exists for (`#3470` delta review).
    if !request.after_reply {
        if let Some(thread_id) = request.thread_id.as_deref() {
            ops::message_by_id_scoped(
                &state,
                Scope::Write,
                &channel_id,
                through.as_str(),
                None,
                Some(thread_id),
            )
            .await?;
        }
    }
    let outcome = if request.after_reply {
        // Refused exactly as the provider refuses the owner's own mark, so the route has one answer
        // for a provider that cannot move its marker, whoever asks.
        let marked = crate::reply_read::mark_upstream(
            &state,
            &channel.id,
            &through,
            request.thread_id.as_deref(),
        )
        .await?;
        if marked == crate::reply_read::UpstreamMark::Unsupported {
            return Err(OpError::Chat(crate::chat::ChatError::Refused(
                "the configured chat provider does not support upstream read marks".to_owned(),
            ))
            .into());
        }
        Some(marked)
    } else {
        // The owner's own mark always asks: it can name any message, and the provider's check,
        // read fresh, is what keeps it forward. What it moved is noted, so that a reply to it
        // later, or to anything before it, does not ask again; and a refusal that says the cursor
        // covers more than the channel is noted, so that no reply asks it.
        if let Err(error) = state.chat.mark_read_upstream(&channel.id, &through).await {
            state.reply_reads.note_refused(&channel.id, &error).await;
            return Err(OpError::Chat(error).into());
        }
        state.reply_reads.note_marked(&channel.id, &through).await;
        None
    };
    let upstream_read_notice = match &outcome {
        Some(
            crate::reply_read::UpstreamMark::ThreadChannel
            | crate::reply_read::UpstreamMark::ScopeUnknown
            | crate::reply_read::UpstreamMark::SystemThread,
        ) => UPSTREAM_READ_NOT_ASKED_NOTICE,
        _ => UPSTREAM_READ_NOTICE,
    };
    Ok(no_store(Json(UpstreamReadResponse {
        channel,
        through,
        upstream_read_notice,
        outcome,
    })))
}

/// What the owner chose for clearing a channel's unread state at its provider.
/// `#232 upstream-mark-read`.
///
/// Only the mode. Pushing the newest message at once is its own act, `POST .../upstream-clear/now`
/// (`#253 upstream-clear-polish`), so that pressing it can never also change the mode a stale page
/// last saw.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpstreamClearRequest {
    /// Off, a dry run, or on.
    pub mode: crate::store::UpstreamClearMode,
}

/// One channel's history state, with its own mode as the store holds it. `#602
/// history-settings-and-limits`.
async fn history_view(
    state: &AppState,
    channel: &ChannelId,
) -> Result<crate::contract::ChannelHistoryState, ApiError> {
    // The store is the record of the owner's choice; with none configured there is no choice to
    // keep, and the page offers none.
    let (own, settable) = match state.store.history_modes().await {
        Ok(settings) => (
            settings
                .into_iter()
                .find(|setting| &setting.channel == channel)
                .map(|setting| setting.mode),
            true,
        ),
        Err(StoreError::Unavailable(_)) => (None, false),
        Err(error) => return Err(error.into()),
    };
    let state = state.clone();
    let channel = channel.clone();
    tokio::task::spawn_blocking(move || {
        crate::backfill::channel_state(&state, &channel, own, settable)
    })
    .await
    .map_err(|error| {
        ApiError::from(ChatError::Transport(format!(
            "the history read did not finish: {error}"
        )))
    })
}

/// `GET /api/v1/channels/{channel_id}/history` — how much of the channel's history the message
/// cache holds, how far back the backfill reads it and why, and how its walk into older history
/// is going. `#602 history-settings-and-limits`.
pub async fn channel_history(
    State(state): State<AppState>,
    _scope: ReadScope,
    Path(channel_id): Path<String>,
) -> Result<Response, ApiError> {
    let channel = state.channel(&channel_id).ok_or(OpError::UnknownChannel)?;
    Ok(no_store(Json(history_view(&state, &channel.id).await?)))
}

/// `PUT /api/v1/channels/{channel_id}/history` — the channel's own history mode: `recent`,
/// `full`, or `default` to follow `[message_cache] backfill`. `#602 history-settings-and-limits`.
///
/// WRITE scope, and NO MCP TOOL: how much of the owner's history this server gathers, and how
/// hard it reads the provider to do so, is his to decide.
pub async fn set_channel_history(
    State(state): State<AppState>,
    _scope: WriteScope,
    Path(channel_id): Path<String>,
    Json(request): Json<crate::contract::HistoryModeRequest>,
) -> Result<Response, ApiError> {
    use crate::contract::HistoryModeChoice;
    use crate::store::HistoryMode;
    let channel = state.channel(&channel_id).ok_or(OpError::UnknownChannel)?;
    let mode = match request.mode {
        HistoryModeChoice::Recent => Some(HistoryMode::Recent),
        HistoryModeChoice::Full => Some(HistoryMode::Full),
        HistoryModeChoice::Default => None,
    };
    let at_ms = jiff::Timestamp::now().as_millisecond();
    state
        .store
        .set_history_mode(&channel.id, mode, at_ms)
        .await?;
    state.live.history().set(&channel.id, mode);
    tracing::info!(
        channel = %channel.id,
        mode = mode.map_or("default", HistoryMode::as_str),
        "history: channel {} ({}) set to {} in Settings",
        channel.id,
        channel.alias.as_deref().unwrap_or(&channel.label),
        mode.map_or("the server's setting", HistoryMode::as_str),
    );
    Ok(no_store(Json(history_view(&state, &channel.id).await?)))
}

/// `POST /api/v1/channels/{channel_id}/history/prioritize` — read this channel's older history
/// next: it goes to the front of the backfill's queue, its walk into older history runs before
/// any other channel of its provider, at the provider's backfill ceiling, and it leaves the queue
/// when that walk reaches the channel's beginning (at once when the cache already holds it all).
/// Answers 202 with the channel's history state; poll `GET .../history` for progress. `#602
/// history-settings-and-limits`; what search's "Search further back" calls.
///
/// WRITE scope and no MCP tool, like the mode. Refused when the server's backfill is off or no
/// cache is open: nothing would read it.
pub async fn prioritize_channel_history(
    State(state): State<AppState>,
    _scope: WriteScope,
    Path(channel_id): Path<String>,
) -> Result<Response, ApiError> {
    let channel = state.channel(&channel_id).ok_or(OpError::UnknownChannel)?;
    let backfill_on = state.config.message_cache.backfill != crate::config::CacheBackfill::Off;
    let open = state
        .message_cache
        .cache()
        .is_some_and(|cache| cache.is_open());
    if !backfill_on || !open {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "history_backfill_off",
            "this server's message cache does not gather history: the backfill is off or no \
             cache is open",
        ));
    }
    // A channel the cache does not hold would be dropped from the queue at the backfill's next
    // step, unread.
    if state.message_cache.chan_key(&channel.id).is_none() {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "history_not_cached",
            "this channel is not in this server's message cache",
        ));
    }
    // A channel the cache already holds whole has nothing further back: it is not queued, and
    // the answer says so (`complete`, no `queue_position`).
    let before = history_view(&state, &channel.id).await?;
    if before.complete {
        return Ok((StatusCode::ACCEPTED, no_store(Json(before))).into_response());
    }
    state
        .live
        .history()
        .prioritize(&channel.id, jiff::Timestamp::now().as_millisecond());
    tracing::info!(channel = %channel.id, "history: channel {} asked to be read next", channel.id);
    let body = history_view(&state, &channel.id).await?;
    Ok((StatusCode::ACCEPTED, no_store(Json(body))).into_response())
}

/// `DELETE /api/v1/channels/{channel_id}/history/prioritize` — take the channel off the queue;
/// its walk goes on in the backfill's usual order. `#602 history-settings-and-limits`.
pub async fn cancel_channel_history_priority(
    State(state): State<AppState>,
    _scope: WriteScope,
    Path(channel_id): Path<String>,
) -> Result<Response, ApiError> {
    let channel = state.channel(&channel_id).ok_or(OpError::UnknownChannel)?;
    state.live.history().cancel(&channel.id);
    Ok(no_store(Json(history_view(&state, &channel.id).await?)))
}

/// The longest `POST .../upstream-clear/now` holds the request, reading the channel's newest
/// message included, before answering that the push is still on its way. Long enough for a bridge
/// to answer one push, and under the 60 s read timeout common to reverse proxies, so a slow push is
/// answered `waiting` rather than cut off by the proxy as a gateway timeout.
/// `#253 upstream-clear-polish`.
pub const UPSTREAM_CLEAR_NOW_WAIT: std::time::Duration = std::time::Duration::from_secs(45);

/// Whether `channel`'s own provider can clear its unread state.
fn upstream_clear_supported(state: &AppState, channel: &ChannelId) -> bool {
    state
        .providers
        .client_for(channel)
        .is_some_and(|client| client.supports_upstream_clear())
}

/// One channel's upstream-clear state, from the store and the running loop.
async fn upstream_clear_view(
    state: &AppState,
    channel: ChannelInfo,
) -> Result<crate::contract::UpstreamClearState, ApiError> {
    let supported = upstream_clear_supported(state, &channel.id);
    let setting = state
        .store
        .upstream_clear_settings()
        .await?
        .into_iter()
        .find(|setting| setting.channel == channel.id)
        .unwrap_or_else(|| crate::store::UpstreamClearSetting::unset(channel.id.clone()));
    let live = state.live.upstream_clear().status(&channel.id);
    // `#3471`: this channel's backend, or the generic words — never the list.
    let provider_name = state
        .chat
        .provider_name_for(&channel.id)
        .unwrap_or("the chat service")
        .to_owned();
    Ok(crate::contract::UpstreamClearState {
        channel,
        provider_name,
        supported,
        mode: if supported {
            setting.mode
        } else {
            crate::store::UpstreamClearMode::Off
        },
        enabled_at_ms: setting.enabled_at_ms,
        pushed: setting.pushed.as_ref().map(Into::into),
        previous_cursor: setting.previous_cursor,
        last: setting.last.as_ref().map(Into::into),
        failures: setting.failures,
        pending: live.pending,
        retry_at_ms: live.retry_at_ms,
        unavailable: live.unavailable,
    })
}

/// `GET /api/v1/channels/{channel_id}/upstream-clear` — whether this server clears the channel's
/// unread state at its provider, and what it last did. `#232 upstream-mark-read`.
pub async fn upstream_clear(
    State(state): State<AppState>,
    _scope: ReadScope,
    Path(channel_id): Path<String>,
) -> Result<Response, ApiError> {
    let channel = state.channel(&channel_id).ok_or(OpError::UnknownChannel)?;
    Ok(no_store(Json(upstream_clear_view(&state, channel).await?)))
}

/// `PUT /api/v1/channels/{channel_id}/upstream-clear` — turn clearing the channel's unread state
/// at its provider off, to a dry run, or on. `#232 upstream-mark-read`.
///
/// WRITE scope, and NO MCP TOOL: on, it marks every message in the channel read in the owner's
/// own client, people's messages included, which is a decision about his attention that only he
/// makes. Turning it on pushes nothing by itself; the next message that arrives is pushed, and
/// with it everything before it.
pub async fn set_upstream_clear(
    State(state): State<AppState>,
    _scope: WriteScope,
    Path(channel_id): Path<String>,
    Json(request): Json<UpstreamClearRequest>,
) -> Result<Response, ApiError> {
    let channel = state.channel(&channel_id).ok_or(OpError::UnknownChannel)?;
    if request.mode != crate::store::UpstreamClearMode::Off
        && !upstream_clear_supported(&state, &channel.id)
    {
        return Err(ChatError::Refused(
            "this channel's chat provider cannot clear its unread state automatically".to_owned(),
        )
        .into());
    }
    let at_ms = jiff::Timestamp::now().as_millisecond();
    // The store and the running loop change together, never interleaved with another save or an
    // erase; see `Candidates::changing`.
    let changing = state.live.upstream_clear().changing().await;
    let setting = state
        .store
        .set_upstream_clear_mode(&channel.id, request.mode, at_ms)
        .await?;
    state.live.upstream_clear().set_mode(
        &channel.id,
        setting.mode,
        crate::upstream_clear::stored_floor(&setting),
    );
    drop(changing);
    tracing::info!(
        channel = %channel.id,
        mode = setting.mode.as_str(),
        "upstream-clear: channel {} ({}) set to {} in Settings",
        channel.id,
        channel.alias.as_deref().unwrap_or(&channel.label),
        setting.mode.as_str(),
    );
    Ok(no_store(Json(upstream_clear_view(&state, channel).await?)))
}

/// `POST /api/v1/channels/{channel_id}/upstream-clear/now` — Settings' "Mark read now" (or "Try it
/// now" in a dry run): push the channel's newest message at once, and answer what it came to.
/// `#253 upstream-clear-polish`.
///
/// WRITE scope and no MCP tool, like the setting itself. It changes no setting: a channel that is
/// off is refused, so a page that still shows On after another device turned it off cannot turn
/// it back on by pressing this. The push goes through the running loop like any other, so it is
/// never two provider calls at once and never moves the marker backwards; this request only waits,
/// at most [`UPSTREAM_CLEAR_NOW_WAIT`] in all, for the loop to record it. A channel waiting out a
/// failure keeps its wait: the message goes at the retry, and the answer says so.
///
/// The outcome is what answered THIS press (`Candidates::wait_for`): `pushed` only when the push
/// that covers the pressed message was taken by the provider, `failed` when it failed, `changed`
/// when the setting changed meanwhile, and the recorded attempt rides along so the page says what
/// it came to from that attempt rather than from whatever `state.last` holds by now.
pub async fn upstream_clear_now(
    State(state): State<AppState>,
    _scope: WriteScope,
    Path(channel_id): Path<String>,
) -> Result<Response, ApiError> {
    use crate::contract::UpstreamClearNowOutcome as Outcome;
    use crate::store::UpstreamClearResult;
    use crate::upstream_clear::{PushNow, Settled};

    // One deadline for the whole request, the read of the newest message included.
    let deadline = tokio::time::Instant::now() + UPSTREAM_CLEAR_NOW_WAIT;
    let channel = state.channel(&channel_id).ok_or(OpError::UnknownChannel)?;
    let candidates = state.live.upstream_clear();
    let off = || {
        ApiError::from(ChatError::Refused(
            "clearing unread is off for this channel; turn it on, or to a dry run, and save first"
                .to_owned(),
        ))
    };
    if candidates.mode(&channel.id) == crate::store::UpstreamClearMode::Off {
        return Err(off());
    }
    // `#307 slack-reply-live`: the newest message the live stream would offer, never a thread reply
    // a provider reads apart.
    let newest = tokio::time::timeout_at(
        deadline,
        crate::upstream_clear::newest_to_push(state.chat.as_ref(), &channel.id),
    )
    .await
    .map_err(|_elapsed| {
        ChatError::Transport(format!(
            "the channel's newest message could not be read within {} s, so nothing was pushed",
            UPSTREAM_CLEAR_NOW_WAIT.as_secs()
        ))
    })??;
    let newest = newest.as_ref();
    let mut attempt = None;
    let outcome = match newest {
        None => Outcome::NoMessage,
        Some(newest) => match candidates.push_now(&channel.id, newest) {
            PushNow::Off => return Err(off()),
            PushNow::Unavailable => Outcome::Unavailable,
            PushNow::Unplaceable => Outcome::NoMessage,
            PushNow::Covered => Outcome::Covered,
            PushNow::RetryWaiting => Outcome::RetryWaiting,
            PushNow::Queued(ticket) => {
                match candidates.wait_for(&channel.id, ticket, deadline).await {
                    Settled::Recorded(recorded) => {
                        let outcome = match recorded.result {
                            UpstreamClearResult::Advanced
                            | UpstreamClearResult::AlreadyRead
                            | UpstreamClearResult::DryRun => Outcome::Pushed,
                            UpstreamClearResult::Failed => Outcome::Failed,
                            UpstreamClearResult::Skipped => Outcome::Skipped,
                            UpstreamClearResult::Unavailable => Outcome::Unavailable,
                        };
                        attempt = Some(crate::contract::UpstreamClearAttemptView::from(&recorded));
                        outcome
                    }
                    Settled::RetryWaiting => Outcome::RetryWaiting,
                    Settled::Unavailable => Outcome::Unavailable,
                    Settled::Changed => Outcome::Changed,
                    Settled::Waiting => Outcome::Waiting,
                }
            }
        },
    };
    tracing::info!(
        channel = %channel.id,
        outcome = outcome.as_str(),
        "upstream-clear: channel {} ({}) pushed now from Settings: {}",
        channel.id,
        channel.alias.as_deref().unwrap_or(&channel.label),
        outcome.as_str(),
    );
    Ok(no_store(Json(crate::contract::UpstreamClearNowResponse {
        outcome,
        message_id: newest.map(|newest| newest.id.clone()),
        message_at_ms: newest
            .and_then(crate::upstream_clear::position)
            .map(|position| position.0),
        attempt,
        state: upstream_clear_view(&state, channel).await?,
    })))
}

/// `POST /api/v1/channels/{channel_id}/read`
pub async fn mark_read(
    State(state): State<AppState>,
    _scope: WriteScope,
    Path(channel_id): Path<String>,
    Json(request): Json<MarkReadRequest>,
) -> Result<Response, ApiError> {
    let (channel, change) = ops::mark_read(
        &state,
        &channel_id,
        &crate::model::MessageId(request.message_id),
        request.thread_id.as_deref(),
        request.epoch,
    )
    .await?;
    Ok(no_store(Json(MarkReadResponse {
        channel,
        mark: change.mark,
        applied: change.applied,
        epoch: change.epoch,
        read_state_notice: crate::store::INBOX_NOTICE,
    })))
}

/// `DELETE /api/v1/channels/{channel_id}/read`
pub async fn forget_read_mark(
    State(state): State<AppState>,
    _scope: WriteScope,
    Path(channel_id): Path<String>,
) -> Result<Response, ApiError> {
    let (channel, epoch) = ops::forget_read_mark(&state, &channel_id).await?;
    Ok(no_store(Json(serde_json::json!({
        "channel": channel,
        "epoch": epoch,
        "read_state_notice": crate::store::INBOX_NOTICE,
    }))))
}

/// Which messages to mark as dealt with, or put back.
///
/// Exactly one of the two, and supplying both is a refusal rather than a precedence rule: a
/// caller that sent both meant one of them, and guessing which would be wrong half the time in a
/// way that quietly clears a backlog.
#[derive(Debug, Default, Deserialize)]
pub struct DismissRequest {
    /// The messages named one by one.
    #[serde(default)]
    pub messages: Vec<String>,
    /// Or: everything in the window at or before this one. The boundary is INCLUDED.
    #[serde(default)]
    pub through: Option<String>,
    /// The window the caller READ the list with, so `through` cannot clear more than was shown.
    ///
    /// The same number sent with the list the caller read. Without it a client that paged three messages
    /// and gave up on them would clear the default fifty, because the boundary would be resolved
    /// against a window it never displayed — clearing work the owner never saw, which is the worst
    /// failure this view has. Ignored when `messages` names the ids one by one: there the window is
    /// only an existence check, so narrowing it could only refuse an id the caller really did see.
    #[serde(default)]
    pub limit: Option<u16>,
}

/// What a dismissal or a restoration actually did.
#[derive(Debug, Serialize)]
pub struct InboxChangeResponse {
    /// The channel and the exact set that changed.
    #[serde(flatten)]
    pub change: ops::InboxChange,
    /// How many messages changed state. The list beside it is what an undo needs; this is what a
    /// confirmation says out loud.
    pub count: usize,
    /// See [`crate::store::INBOX_NOTICE`]. Repeated on the mutating routes, because this is
    /// exactly where someone expects the Discord badge to move.
    pub read_state_notice: &'static str,
}

fn answered(change: ops::InboxChange) -> Response {
    let count = change.messages.len();
    no_store(Json(InboxChangeResponse {
        change,
        count,
        read_state_notice: crate::store::INBOX_NOTICE,
    }))
}

/// Why a dismissal that names both ways of choosing, or neither, is refused.
///
/// Held as constants so the match below stays one line per case and reads as the table of four it
/// is. Guessing between the two would be wrong half the time, and the wrong half CLEARS A BACKLOG.
const NAMES_BOTH_WAYS: &str = "send either `messages` or `through`, not both: they are different \
                               acts and guessing which one you meant would clear a backlog by \
                               accident";
const NAMES_NEITHER: &str = "send `messages` or `through`; an empty request would report success \
                             for having done nothing";

/// `POST /api/v1/channels/{channel_id}/dismiss`
pub async fn dismiss(
    State(state): State<AppState>,
    _scope: WriteScope,
    Path(channel_id): Path<String>,
    Json(request): Json<DismissRequest>,
) -> Result<Response, ApiError> {
    let change = match (request.through, request.messages.is_empty()) {
        (Some(_), false) => return Err(ApiError::bad_request(NAMES_BOTH_WAYS)),
        (Some(through), true) => {
            // WITH the window the caller read the list with. See `DismissRequest::limit`.
            let boundary = crate::model::MessageId(through);
            ops::declare_bankruptcy(&state, Scope::Write, &channel_id, &boundary, request.limit)
                .await?
        }
        (None, false) => {
            let wanted: Vec<crate::model::MessageId> = request
                .messages
                .into_iter()
                .map(crate::model::MessageId)
                .collect();
            ops::dismiss(&state, &channel_id, &wanted).await?
        }
        (None, true) => return Err(ApiError::bad_request(NAMES_NEITHER)),
    };
    Ok(answered(change))
}

/// `POST /api/v1/channels/{channel_id}/restore`
pub async fn restore(
    State(state): State<AppState>,
    _scope: WriteScope,
    Path(channel_id): Path<String>,
    Json(request): Json<DismissRequest>,
) -> Result<Response, ApiError> {
    if request.messages.is_empty() {
        return Err(ApiError::bad_request(
            "send the `messages` an earlier dismissal reported; restoring nothing is not an undo",
        ));
    }
    let wanted: Vec<crate::model::MessageId> = request
        .messages
        .into_iter()
        .map(crate::model::MessageId)
        .collect();
    Ok(answered(ops::restore(&state, &channel_id, &wanted).await?))
}

/// What "Apply to existing messages" marked read. `#549 own-read-stored`.
#[derive(Debug, Serialize)]
pub struct OwnReadApplied {
    /// Each channel and exactly what was marked in it, oldest first: what the undo puts back,
    /// through `POST /api/v1/channels/{channel_id}/restore`.
    pub changes: Vec<ops::InboxChange>,
    /// How many messages were marked, in all.
    pub count: usize,
    /// See [`crate::store::INBOX_NOTICE`].
    pub read_state_notice: &'static str,
}

/// `POST /api/v1/own-read/apply`
///
/// "Apply to existing messages", beside "Mark my own messages as read" in Settings: every message of
/// the owner's whose first read state this server has decided, and that is not Done now, is marked
/// read. `#549 own-read-stored`;
/// see [`ops::apply_own_read`].
pub async fn apply_own_read(
    State(state): State<AppState>,
    _scope: WriteScope,
) -> Result<Response, ApiError> {
    let changes = ops::apply_own_read(&state).await?;
    let count = changes.iter().map(|change| change.messages.len()).sum();
    Ok(no_store(Json(OwnReadApplied {
        changes,
        count,
        read_state_notice: crate::store::INBOX_NOTICE,
    })))
}

// --- pinned messages ------------------------------------------------------------------------------
//
// `#206 pin-message`. READ scope to list, WRITE scope to pin or unpin — the split every durable
// write here takes, because a pin outlives the process and another device reads it back. And, as
// with `#39 channel-alias` and `#196 auto-read-noise`, the scope is not what keeps a voice agent
// out: no MCP tool lists, pins or unpins, so a model is never handed the list and cannot change it.

/// The standing statement that a pin here is this server's own.
pub const PINS_NOTICE: &str =
    "Pins are vibe-talk's own. They are kept on this server and shown on \
                               every device signed in to it; the source chat service's own pinned \
                               messages are not read, and pinning here pins nothing there.";

/// What to keep of a message being pinned. Its id is the path's; everything else is the row the
/// page is showing, as it holds it. See [`crate::store::PinSnapshot`] for what each field is for.
#[derive(Debug, Deserialize)]
pub struct PinRequest {
    /// The author's display name.
    pub author: String,
    /// The author's id.
    pub author_id: String,
    /// Whether the provider flagged the author as a bot.
    #[serde(default)]
    pub author_is_bot: bool,
    /// The message's text as the page holds it. Cut to [`crate::store::MAX_PIN_TEXT_CHARS`]
    /// here, not refused.
    pub content: String,
    /// When the message was sent, ISO-8601, as the page was served it.
    pub timestamp: String,
    /// The thread the message is in, when it is in one.
    #[serde(default)]
    pub thread_id: Option<String>,
    /// Whether the message is that thread's root.
    #[serde(default)]
    pub thread_root: bool,
}

/// Fill each pin's `upstream_url`: its message's own address in its service, formed by the
/// channel's provider as on a read, so a row drawn from a pin alone offers its link like a
/// loaded message does. `#408 copy-upstream-link`.
fn fill_pin_links<'p>(
    state: &AppState,
    channel: &crate::model::ChannelInfo,
    pins: impl IntoIterator<Item = &'p mut crate::store::Pin>,
) {
    let Some(client) = state.providers.client_for(&channel.id) else {
        return;
    };
    for pin in pins {
        let thread = pin
            .snapshot
            .thread_id
            .as_deref()
            .map(|id| crate::threads::MessageThread {
                class: None,
                system: None,
                hue: None,
                display_name: None,
                summary: None,
                id: id.to_owned(),
                root_message_id: None,
                is_root: pin.snapshot.thread_root,
                broadcast: false,
                reply_count: None,
                reply_count_exact: false,
                unread_count: None,
                unread_exact: false,
                last_reply_at: None,
                last_reply_author: None,
                last_reply_author_id: None,
                last_reply_excerpt: None,
                participants: Vec::new(),
                participants_more: 0,
                pinned: None,
                root_done: None,
                replies_done: None,
                binding: None,
            });
        pin.upstream_url =
            client.upstream_url(&channel.id, &pin.snapshot.message_id, thread.as_ref());
        pin.upstream_app_url =
            client.upstream_app_url(&channel.id, &pin.snapshot.message_id, thread.as_ref());
    }
}

/// Query parameters for the message pins (`#3453`). Thread-pin records get no
/// flag of their own: they're ids and times, and the page needs them to know a
/// pin still stands.
#[derive(Debug, Default, Deserialize)]
pub struct PinsQuery {
    /// `true` to show this server's own system messages where they stand, marked
    /// (`#3453 vibe-talk-system-messages`). Absent or `false` hides them.
    pub include_system: Option<bool>,
}

/// `GET /api/v1/channels/{channel_id}/pins` — every pin in the channel, oldest message first.
pub async fn pins(
    State(state): State<AppState>,
    _scope: ReadScope,
    Path(channel_id): Path<String>,
    Query(query): Query<PinsQuery>,
) -> Result<Response, ApiError> {
    let (channel, mut pins) =
        ops::pins(&state, &channel_id, system_wanted(query.include_system)).await?;
    crate::render::fill_pins(&state.config, &state.headings, &channel, &mut pins.pins);
    fill_pin_links(&state, &channel, &mut pins.pins);
    Ok(no_store(Json(crate::contract::PinsResponse {
        channel,
        pins: pins.pins,
        revision: pins.revision,
        limit: crate::store::MAX_PINS_PER_CHANNEL,
        pins_notice: PINS_NOTICE,
        untrusted_content_notice: untrusted::NOTICE,
    })))
}

/// `PUT /api/v1/channels/{channel_id}/pins/{message_id}` — pin a message. Idempotent.
///
/// PUT because the act is "make this message pinned": sending it twice leaves the same state,
/// and the second answers `changed: false`. At [`crate::store::MAX_PINS_PER_CHANNEL`] the oldest
/// other pin in the channel is unpinned to make room and named in `unpinned`.
pub async fn pin_message(
    State(state): State<AppState>,
    _scope: WriteScope,
    Path((channel_id, message_id)): Path<(String, String)>,
    Json(request): Json<PinRequest>,
) -> Result<Response, ApiError> {
    let snapshot = crate::store::PinSnapshot {
        message_id: MessageId(message_id),
        author: request.author,
        author_id: UserId(request.author_id),
        author_is_bot: request.author_is_bot,
        content: request.content,
        truncated: false,
        timestamp: request.timestamp,
        thread_id: request.thread_id,
        thread_root: request.thread_root,
    };
    let (channel, mut change) = ops::pin(&state, &channel_id, &snapshot).await?;
    crate::render::fill_pins(&state.config, &state.headings, &channel, &mut change.pin);
    fill_pin_links(&state, &channel, &mut change.pin);
    Ok(no_store(Json(crate::contract::PinChangeResponse {
        channel,
        message_id: snapshot.message_id,
        pinned: true,
        changed: change.changed,
        pin: change.pin,
        unpinned: change.unpinned,
        revision: change.revision,
        pins_notice: PINS_NOTICE,
    })))
}

/// `GET /api/v1/channels/{channel_id}/thread-pins` — the owner's explicit thread pins.
/// `#1550 thread-list-pins`. Read scope. Separate from message pins: no snapshots.
pub async fn thread_pins(
    State(state): State<AppState>,
    _scope: ReadScope,
    Path(channel_id): Path<String>,
) -> Result<Response, ApiError> {
    let (channel, pins) = ops::thread_pins(&state, &channel_id).await?;
    Ok(no_store(Json(crate::contract::ThreadPinsResponse {
        channel,
        records: pins.records,
        revision: pins.revision,
    })))
}

/// `PUT /api/v1/channels/{channel_id}/thread-pins/{thread_id}` — pin a thread. Idempotent.
pub async fn pin_thread(
    State(state): State<AppState>,
    _scope: WriteScope,
    Path((channel_id, thread_id)): Path<(String, String)>,
) -> Result<Response, ApiError> {
    let (channel, change) = ops::set_thread_pin(&state, &channel_id, &thread_id, true).await?;
    Ok(no_store(Json(crate::contract::ThreadPinChangeResponse {
        channel,
        thread_id,
        pinned: true,
        changed: change.changed,
        revision: change.revision,
    })))
}

/// The pinned-threads read's query: a page size and the route's own keyset
/// continuation. `#2919 thread-picker-pinned-paging`.
#[derive(Debug, Deserialize)]
pub struct PinnedThreadsQuery {
    /// How many pinned threads to return. Defaults to the configured fetch limit.
    pub limit: Option<u16>,
    /// The `next_before` an earlier answer handed back, unchanged.
    pub before: Option<String>,
    /// `true` to show this server's own system messages where they stand, marked
    /// (`#3453 vibe-talk-system-messages`). Absent or `false` hides them.
    pub include_system: Option<bool>,
}

/// The channel's pinned threads as summaries, one keyset page: read scope, answered
/// from this server's own records and copy with no upstream call. `#2919
/// thread-picker-pinned-paging`.
///
/// The summaries pass through the timeline route's serve-time pipeline in its order
/// — classification, hues, filed names, rendering, thread facts — so a pinned
/// row agrees with the same thread's card everywhere else.
pub async fn pinned_threads(
    State(state): State<AppState>,
    ReadScope(caller): ReadScope,
    Path(channel_id): Path<String>,
    Query(query): Query<PinnedThreadsQuery>,
) -> Result<Response, ApiError> {
    let before = match &query.before {
        None => None,
        Some(raw) => {
            let parsed = raw.split_once(':').and_then(|(ms, id)| {
                let ms: i64 = ms.parse().ok()?;
                (ms >= 0 && !id.is_empty() && id.len() <= 1024 && !id.chars().any(char::is_control))
                    .then(|| (ms, id.to_owned()))
            });
            match parsed {
                Some(before) => Some(before),
                None => {
                    return Err(ApiError::bad_request(
                        "before must be a continuation returned by this route",
                    ));
                }
            }
        }
    };
    let limit = state.effective_limit(query.limit).min(ops::MAX_PAGE);
    let show_system = system_wanted(query.include_system);
    let (channel, mut answered) =
        ops::pinned_threads(&state, &channel_id, usize::from(limit), before, show_system).await?;
    let page = &mut answered.page;
    // `#3453`: ops settled classification before it paged and carried it back,
    // so stamping and excluding here is a no-op in effect rather than a second
    // decision that could disagree with `total`.
    answered.classification.stamp_page(page);
    exclude_classed(
        page,
        crate::threads::TimelineView::Threads,
        &answered.classification,
        show_system,
        None,
    );
    ops::attach_page_hues(&state, caller, &channel.id, page).await;
    let request = crate::threads::TimelineRequest {
        view: crate::threads::TimelineView::Threads,
        limit,
        ..crate::threads::TimelineRequest::default()
    };
    // `#3510`: the timeline's pipeline in its order, annotation first, so
    // a pinned card that teaches this server its thread's parent doesn't
    // draw its own link external. The stamp isn't carried: these summaries
    // join the thread list's store, whose timeline reads carry it.
    let _stamp = annotate_then_render(
        &state,
        caller,
        &channel,
        &request,
        page,
        &answered.classification,
    )
    .await;
    let thread_facts = ops::attach_thread_facts(
        &state,
        &channel.id,
        page,
        &answered.classification,
        show_system,
    )
    .await;
    Ok(no_store(Json(crate::contract::PinnedThreadsResponse {
        channel,
        threads: std::mem::take(&mut answered.page.threads),
        has_more: answered.page.has_more,
        next_before: answered.page.next_before.take(),
        total: answered.total,
        revision: thread_facts
            .thread_pins_revision
            .unwrap_or(answered.revision),
        notice: answered.notice,
    })))
}

/// The resolve read's query: one of a number, a slug, a pasted link.
/// `#2927 goto-message`.
#[derive(Debug, Deserialize)]
pub struct ShortRefQuery {
    /// `message` or `thread`, with `n`.
    pub kind: Option<String>,
    /// The short-reference number, digits.
    pub n: Option<String>,
    /// A thread's filed slug.
    pub slug: Option<String>,
    /// A pasted chat message link.
    pub url: Option<String>,
}

/// What a typed reference names: read scope, answered from this server's own
/// tables with no upstream call. `#2927 goto-message`.
///
/// Numbers resolve strictly in the named channel; a pasted link names its
/// own. A reference that resolves to nothing is a 404 whose detail is plain
/// words for the modal; a malformed query is a 400.
pub async fn resolve_short_ref(
    State(state): State<AppState>,
    _scope: ReadScope,
    Path(channel_id): Path<String>,
    Query(query): Query<ShortRefQuery>,
) -> Result<Response, ApiError> {
    let asked = match (&query.url, &query.slug, &query.kind, &query.n) {
        (Some(url), None, None, None) if !url.is_empty() => ops::RefQuery::Link(url.clone()),
        (None, Some(slug), None, None) => {
            if !crate::summarize::threads::valid_thread_slug(slug) {
                return Err(ApiError::bad_request(
                    "slug must be a thread slug: two to four hyphenated words",
                ));
            }
            ops::RefQuery::Slug(slug.clone())
        }
        (None, None, Some(kind), Some(n)) => {
            let kind: &'static str = match kind.as_str() {
                "message" => "message",
                "thread" => "thread",
                _ => return Err(ApiError::bad_request("kind must be message or thread")),
            };
            let number: u64 = n
                .parse()
                .ok()
                .filter(|_| !n.is_empty() && n.bytes().all(|byte| byte.is_ascii_digit()))
                .ok_or_else(|| ApiError::bad_request("n must be a whole number"))?;
            ops::RefQuery::Number { kind, n: number }
        }
        _ => return Err(ApiError::bad_request("give kind and n, a slug, or a url")),
    };
    let (channel, resolved) = ops::resolve_short_ref(&state, &channel_id, &asked).await?;
    Ok(no_store(Json(crate::contract::ShortRefResponse {
        channel,
        service: resolved.service,
        kind: resolved.kind.to_owned(),
        message: resolved.message,
        thread: resolved.thread,
    })))
}

/// `DELETE /api/v1/channels/{channel_id}/thread-pins/{thread_id}` — unpin a thread.
/// Idempotent, and RECORDS the unpin: a bang-bound thread (pinned by default)
/// stays unpinned until it is pinned again.
pub async fn unpin_thread(
    State(state): State<AppState>,
    _scope: WriteScope,
    Path((channel_id, thread_id)): Path<(String, String)>,
) -> Result<Response, ApiError> {
    let (channel, change) = ops::set_thread_pin(&state, &channel_id, &thread_id, false).await?;
    Ok(no_store(Json(crate::contract::ThreadPinChangeResponse {
        channel,
        thread_id,
        pinned: false,
        changed: change.changed,
        revision: change.revision,
    })))
}

/// `DELETE /api/v1/channels/{channel_id}/pins/{message_id}` — unpin a message. Idempotent.
pub async fn unpin_message(
    State(state): State<AppState>,
    _scope: WriteScope,
    Path((channel_id, message_id)): Path<(String, String)>,
) -> Result<Response, ApiError> {
    let message = MessageId(message_id);
    let (channel, change) = ops::unpin(&state, &channel_id, &message).await?;
    Ok(no_store(Json(crate::contract::PinChangeResponse {
        channel,
        message_id: message,
        pinned: false,
        changed: change.changed,
        pin: None,
        unpinned: change.unpinned,
        revision: change.revision,
        pins_notice: PINS_NOTICE,
    })))
}

// --- hashtag labels ------------------------------------------------------------------------------
//
// `#1825 vibe-talk-hashtag-labels`. READ scope to browse, WRITE scope to group,
// and NO MCP TOOL, for the `#39` reason the pins give.

/// The standing statement that the labels and groups are this server's own.
pub const LABELS_NOTICE: &str = "Labels are vibe-talk's own, derived from message \
                                 text on this server and shown on every device signed in \
                                 to it; nothing is sent to the source chat service. \
                                 Counts cover the loaded history only.";

/// `GET /api/v1/labels` — every label in the loaded history, counted, with the groups.
pub async fn labels(State(state): State<AppState>, scope: ReadScope) -> Result<Response, ApiError> {
    let ops::Labels {
        labels,
        plain,
        groups,
    } = ops::labels(&state, scope.0).await?;
    Ok(no_store(Json(crate::contract::LabelsResponse {
        labels,
        plain,
        groups: groups.groups,
        groups_revision: groups.revision,
        labels_notice: LABELS_NOTICE,
    })))
}

/// `GET /api/v1/channels/{channel_id}/message-labels` — every message of the channel with a
/// label added from its menu, as served now (`#2279`). Read scope. Complete for the channel.
pub async fn message_labels(
    State(state): State<AppState>,
    _scope: ReadScope,
    Path(channel_id): Path<String>,
    Query(query): Query<SystemQuery>,
) -> Result<Response, ApiError> {
    let (channel, messages, revision) =
        ops::channel_message_labels(&state, &channel_id, system_wanted(query.include_system))
            .await?;
    Ok(no_store(Json(crate::contract::MessageLabelsResponse {
        channel_id: channel.id,
        messages,
        revision,
    })))
}

/// The most ids one rendered-bodies ask may name (`#3510`). A page's
/// candidates are the held rows a chat link could change, which is
/// ordinarily a handful; the bound keeps one ask to one copy lookup and a
/// page of rendering, and a page holding more asks in chunks.
pub const MAX_RENDERED_BODIES: usize = 128;

/// The body a rendered-bodies ask may carry: [`MAX_RENDERED_BODIES`] ids
/// of at most 1024 bytes each, with room for the JSON around them.
pub const RENDERED_BODIES_BODY_BYTES: usize = 256 * 1024;

/// `POST /api/v1/channels/{channel_id}/rendered-bodies` — held rows
/// redrawn by id from this server's own copy alone (`#3510
/// discord-short-links`). Read scope, and no MCP tool, for the pins'
/// reason: only the page holds rendered rows.
///
/// A POST although it changes nothing a caller can see, because the ask is
/// a list of ids and a query string would cap it far below the bound. Ids
/// and never words: the copy says what a message says, exactly as speech
/// preparation insists, so this can't become a way to render arbitrary
/// text or to learn where a constructed link would go. A row the copy
/// lacks is absent rather than fetched — no upstream call happens here,
/// before the answer or behind it.
pub async fn rendered_bodies(
    State(state): State<AppState>,
    _scope: ReadScope,
    Path(channel_id): Path<String>,
    Json(request): Json<crate::contract::RenderedBodiesRequest>,
) -> Result<Response, ApiError> {
    if request.message_ids.len() > MAX_RENDERED_BODIES {
        return Err(ApiError::bad_request(format!(
            "message_ids may name at most {MAX_RENDERED_BODIES} messages"
        )));
    }
    if request.message_ids.iter().any(|id| {
        id.as_str().trim().is_empty()
            || id.as_str().len() > 1024
            || id.as_str().chars().any(char::is_control)
    }) {
        return Err(ApiError::bad_request(
            "message_ids must be non-empty message identifiers",
        ));
    }
    let ids: Vec<String> = request.message_ids.iter().map(|id| id.0.clone()).collect();
    let (channel, mut messages) = ops::held_bodies(&state, &channel_id, &ids).await?;
    // Before drawing, as on the timeline: knowledge that moves during the
    // drawing leaves this stamp behind, and the page catches up again
    // rather than trusting bodies drawn without it.
    let render_stamp = crate::render::link_stamp(state.post_keys.boot_id());
    crate::render::fill(&state.config, &state.headings, &channel, &mut messages);
    Ok(no_store(Json(crate::contract::RenderedBodiesResponse {
        channel_id: channel.id,
        render_stamp,
        bodies: messages
            .into_iter()
            .map(|message| crate::contract::RenderedBody {
                message_id: message.id,
                content: message.content,
                content_html: message.content_html,
                heading: message.heading,
            })
            .collect(),
    })))
}

/// `PUT /api/v1/channels/{channel_id}/message-labels/{message_id}` — add one label to one
/// message from its menu (`#2279 vibe-talk-post-facto-labels`). Idempotent. Write scope.
/// The body names the label (`{"name": "#kvm"}`); a thread reply is named by its own id.
pub async fn add_message_label(
    State(state): State<AppState>,
    _scope: WriteScope,
    Path((channel_id, message_id)): Path<(String, String)>,
    Json(request): Json<crate::contract::MessageLabelRequest>,
) -> Result<Response, ApiError> {
    message_label_answer(&state, &channel_id, message_id, &request.name, true).await
}

/// `DELETE /api/v1/channels/{channel_id}/message-labels/{message_id}` — remove one label the
/// menu added (`#2279`). Idempotent. Write scope. A label the message text carries stays, and
/// the answer says so (`text_derived`).
pub async fn remove_message_label(
    State(state): State<AppState>,
    _scope: WriteScope,
    Path((channel_id, message_id)): Path<(String, String)>,
    Json(request): Json<crate::contract::MessageLabelRequest>,
) -> Result<Response, ApiError> {
    message_label_answer(&state, &channel_id, message_id, &request.name, false).await
}

async fn message_label_answer(
    state: &AppState,
    channel_id: &str,
    message_id: String,
    name: &str,
    present: bool,
) -> Result<Response, ApiError> {
    let (_channel, outcome) =
        ops::set_message_label(state, channel_id, &MessageId(message_id), name, present).await?;
    Ok(no_store(Json(
        crate::contract::MessageLabelChangeResponse {
            event: outcome.event,
            name: outcome.name.stored(),
            changed: outcome.changed,
            text_derived: outcome.text_derived,
            labels_notice: LABELS_NOTICE,
        },
    )))
}

/// `POST /api/v1/label-groups` — combine spellings under one display. Write scope.
pub async fn create_label_group(
    State(state): State<AppState>,
    _scope: WriteScope,
    Json(request): Json<crate::contract::LabelGroupRequest>,
) -> Result<Response, ApiError> {
    let groups = ops::create_label_group(&state, &request.display, &request.spellings).await?;
    Ok(no_store(Json(crate::contract::LabelGroupsResponse {
        groups: groups.groups,
        revision: groups.revision,
        labels_notice: LABELS_NOTICE,
    })))
}

/// `PUT /api/v1/label-groups/{id}` — rename a group or edit its spellings. Write scope.
pub async fn update_label_group(
    State(state): State<AppState>,
    _scope: WriteScope,
    Path(id): Path<String>,
    Json(request): Json<crate::contract::LabelGroupRequest>,
) -> Result<Response, ApiError> {
    let id: i64 = id
        .parse()
        .map_err(|_| ApiError::from(crate::store::StoreError::NotFound))?;
    let groups = ops::update_label_group(&state, id, &request.display, &request.spellings).await?;
    Ok(no_store(Json(crate::contract::LabelGroupsResponse {
        groups: groups.groups,
        revision: groups.revision,
        labels_notice: LABELS_NOTICE,
    })))
}

/// `DELETE /api/v1/label-groups/{id}` — dissolve a group. Write scope.
pub async fn dissolve_label_group(
    State(state): State<AppState>,
    _scope: WriteScope,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    let id: i64 = id
        .parse()
        .map_err(|_| ApiError::from(crate::store::StoreError::NotFound))?;
    let groups = ops::dissolve_label_group(&state, id).await?;
    Ok(no_store(Json(crate::contract::LabelGroupsResponse {
        groups: groups.groups,
        revision: groups.revision,
        labels_notice: LABELS_NOTICE,
    })))
}

// --- the reading bookmark ------------------------------------------------------------------------
//
// `#240 reading-bookmark`. READ scope to see it, WRITE scope to move or clear it, and NO MCP TOOL,
// for the `#39` reason the pins give: the scope is not what keeps a voice agent out.

/// The standing statement that the bookmark is this server's own and marks nothing read.
pub const BOOKMARK_NOTICE: &str = "The bookmark is vibe-talk's own. It is kept on this server \
                                   and shown on every device signed in to it; setting it marks \
                                   nothing read, and nothing is sent to the source chat service.";

/// Where to put a channel's bookmark. See [`crate::store::BookmarkAnchor`] for each field.
#[derive(Debug, Deserialize)]
pub struct BookmarkRequest {
    /// The message the line is drawn next to.
    pub message_id: String,
    /// Which side of it; above unless said.
    #[serde(default = "above")]
    pub place: crate::store::BookmarkPlace,
    /// When that message was sent, ISO-8601, as the page was served it.
    pub timestamp: String,
    /// The thread that message is in, when it is in one.
    #[serde(default)]
    pub thread_id: Option<String>,
    /// Only if this is the revision stored now; a stale one is answered 409. Absent: whatever is
    /// stored, which is the owner's own act.
    #[serde(default)]
    pub if_revision: Option<i64>,
}

fn above() -> crate::store::BookmarkPlace {
    crate::store::BookmarkPlace::Above
}

/// The condition a clear may carry, in the query string because a DELETE has no body.
#[derive(Debug, Default, Deserialize)]
pub struct BookmarkClearQuery {
    /// Only if this is the revision stored now, as on a PUT.
    #[serde(default)]
    pub if_revision: Option<i64>,
}

/// A conditional write that lost: [`crate::contract::BookmarkResponse`] with an
/// [`ApiErrorBody`]'s two fields beside it.
#[derive(Debug, Serialize)]
struct BookmarkConflict {
    error: &'static str,
    detail: &'static str,
    #[serde(flatten)]
    answer: crate::contract::BookmarkResponse,
}

/// The answer to a bookmark write: 200 with where it is, or 409 with where it is when the write's
/// `if_revision` was stale.
fn bookmark_answered(channel: ChannelInfo, change: crate::store::BookmarkChange) -> Response {
    let answer = crate::contract::BookmarkResponse {
        channel,
        bookmark: change.bookmark,
        changed: change.changed,
        bookmark_notice: BOOKMARK_NOTICE,
    };
    if change.applied {
        return no_store(Json(answer));
    }
    let mut response = no_store(Json(BookmarkConflict {
        error: "bookmark_moved",
        detail: "the bookmark was moved since the revision this write named; the answer says \
                 where it is now",
        answer,
    }));
    *response.status_mut() = StatusCode::CONFLICT;
    response
}

/// `GET /api/v1/channels/{channel_id}/bookmark`
pub async fn bookmark(
    State(state): State<AppState>,
    _scope: ReadScope,
    Path(channel_id): Path<String>,
) -> Result<Response, ApiError> {
    let (channel, bookmark) = ops::bookmark(&state, &channel_id).await?;
    Ok(no_store(Json(crate::contract::BookmarkResponse {
        channel,
        bookmark,
        changed: false,
        bookmark_notice: BOOKMARK_NOTICE,
    })))
}

/// `PUT /api/v1/channels/{channel_id}/bookmark` — put the bookmark next to a message.
///
/// PUT because the act is "make the bookmark be here": sent twice it leaves the same state, and the
/// second answers `changed: false` at the same revision.
pub async fn set_bookmark(
    State(state): State<AppState>,
    _scope: WriteScope,
    Path(channel_id): Path<String>,
    Json(request): Json<BookmarkRequest>,
) -> Result<Response, ApiError> {
    let anchor = crate::store::BookmarkAnchor {
        message_id: MessageId(request.message_id),
        place: request.place,
        timestamp: request.timestamp,
        thread_id: request.thread_id,
    };
    let (channel, change) =
        ops::set_bookmark(&state, &channel_id, Some(&anchor), request.if_revision).await?;
    Ok(bookmark_answered(channel, change))
}

/// `DELETE /api/v1/channels/{channel_id}/bookmark` — take the bookmark away. Idempotent.
pub async fn clear_bookmark(
    State(state): State<AppState>,
    _scope: WriteScope,
    Path(channel_id): Path<String>,
    Query(query): Query<BookmarkClearQuery>,
) -> Result<Response, ApiError> {
    let (channel, change) = ops::set_bookmark(&state, &channel_id, None, query.if_revision).await?;
    Ok(bookmark_answered(channel, change))
}

/// One colour a browser remembers, offered to seed this server's. `#427 server-thread-hues`.
#[derive(Debug, Deserialize)]
pub struct ThreadHueSeed {
    /// The thread, in its channel-scoped opaque id.
    pub thread_id: String,
    /// The colour the browser draws it in, in degrees of hue: a whole number, or a fractional
    /// one from the page's own arithmetic before `#427`, which is rounded to the nearest degree.
    pub hue: f64,
    /// When its root message was posted, ISO-8601, when the browser has the root to hand.
    #[serde(default)]
    pub root_at: Option<String>,
    /// When the browser last drew the thread, in Unix milliseconds: the order the seeds take, so
    /// "most recently assigned" here reads as "most recently drawn" did there.
    #[serde(default)]
    pub last_drawn_ms: Option<i64>,
}

/// A browser's remembered colours for one channel, offered once. `#427 server-thread-hues`.
#[derive(Debug, Deserialize)]
pub struct ThreadHueSeedRequest {
    /// The colours on offer, at most [`MAX_THREAD_HUE_SEEDS`].
    pub hues: Vec<ThreadHueSeed>,
}

/// How many colours one seeding may offer: one channel's whole kept memory, which is what the
/// store keeps of a channel. A body past it is refused whole rather than trimmed, because which
/// third of a channel's colours to keep is not this route's to guess.
pub const MAX_THREAD_HUE_SEEDS: usize = crate::store::MAX_THREAD_HUES_PER_CHANNEL;

/// The largest seeding body: [`MAX_THREAD_HUE_SEEDS`] offers, each a thread id at its own
/// ceiling, a hue and two instants, in JSON — with room to spare, and still one small request.
pub const THREAD_HUE_SEED_BODY_BYTES: usize = 512_000;

/// The answer to a seeding: what was taken, and the colours as they now stand.
#[derive(Debug, Serialize)]
pub struct ThreadHueSeedResponse {
    /// The channel seeded.
    pub channel: ChannelInfo,
    /// How many of the offered colours were taken: the rest named threads already coloured.
    pub seeded: u64,
    /// Every hue the channel now has, by thread id — the page adopts these, its own included
    /// where they were taken and this server's where it had decided first.
    pub hues: std::collections::BTreeMap<String, u16>,
}

/// `POST /api/v1/channels/{channel_id}/thread-hues` — offer the colours this browser remembers.
///
/// WRITE scope, and NO MCP TOOL, for the `#39` reason that runs through this file: it writes
/// durable state every device reads back. The migration from `#396 thread-color-memory`, where
/// each browser kept its own colours: the first write-scope page to offer them files them for
/// every thread the server has not coloured yet, so what the owner sees today is what every
/// device sees from then on. First writer wins — a second device's different memory recolours
/// nothing — and the answer hands back the colours as they stand, so the offering page adopts
/// the server's where it had decided first.
/// `#1843 vibe-talk-discuss-uncovered-messages-line`: one seeded message's
/// request and answer for the fake-seed route.
#[derive(Debug, Deserialize)]
pub struct FakeSeedRequest {
    /// The seeded message's author display name (never the owner).
    pub author: String,
    /// The seeded message's text.
    pub text: String,
    /// When it was posted, Unix milliseconds; absent mints it at the fake's next instant.
    #[serde(default)]
    pub at_ms: Option<i64>,
    /// The thread this message belongs to, where a walk seeds one (`#1843`).
    #[serde(default)]
    pub thread_id: Option<String>,
    /// Whether this message is the named thread's root.
    #[serde(default)]
    pub thread_root: bool,
    /// The named thread's root message, for a reply in it.
    #[serde(default)]
    pub root_message_id: Option<crate::model::MessageId>,
    /// For a thread root only: its exact reply count, which each reply seeded in the thread
    /// after raises by one (`#2385`). Absent: the root carries no count, as before.
    #[serde(default)]
    pub reply_count: Option<u64>,
    /// Whether this channel contains only threads (`#2858`), marked before the message
    /// is seeded so a walk can seed a forum's roots into a forum.
    #[serde(default)]
    pub thread_container: bool,
}

/// What the fake-seed route answers: the seeded message's id.
#[derive(Debug, Serialize)]
pub struct FakeSeedResponse {
    /// The seeded message.
    pub id: crate::model::MessageId,
}

/// Seed one non-owner message into a test instance's fake backend (`#1843`).
/// Only an instance serving the in-memory fake has anything to seed; every
/// other deployment answers 404, as if the route were not there.
pub async fn fake_seed(
    State(state): State<AppState>,
    _scope: WriteScope,
    Path(channel_id): Path<String>,
    Json(request): Json<FakeSeedRequest>,
) -> Result<Json<FakeSeedResponse>, ApiError> {
    let channel = crate::model::ChannelId(channel_id);
    if request.thread_container {
        // No fake, no mark: the seeding below answers the same 404 it always did.
        let _ = state.providers.mark_fake_thread_container(&channel);
    }
    let seeded = match &request.thread_id {
        Some(thread_id) => state.providers.seed_fake_thread_message(
            &channel,
            &request.author,
            &request.text,
            request.at_ms,
            thread_id,
            request.thread_root,
            request.root_message_id.as_ref(),
            request.reply_count,
        ),
        None => state.providers.seed_fake_message(
            &channel,
            &request.author,
            &request.text,
            request.at_ms,
        ),
    };
    match seeded {
        Some(id) => Ok(Json(FakeSeedResponse { id })),
        None => Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "not_found",
            "this instance serves no fake backend to seed",
        )),
    }
}

/// Offer the thread colours a browser remembers for the threads the server
/// has not coloured (`#427 server-thread-hues`): first writer wins.
pub async fn seed_thread_hues(
    State(state): State<AppState>,
    _scope: WriteScope,
    Path(channel_id): Path<String>,
    Json(request): Json<ThreadHueSeedRequest>,
) -> Result<Json<ThreadHueSeedResponse>, ApiError> {
    if request.hues.len() > MAX_THREAD_HUE_SEEDS {
        return Err(ApiError::bad_request(format!(
            "at most {MAX_THREAD_HUE_SEEDS} thread colours may be offered at once"
        )));
    }
    let mut seeds: Vec<(crate::thread_hues::HueRef, u16, i64)> = Vec::new();
    for offered in request.hues {
        crate::store::validate_thread_hue_id(&offered.thread_id)
            .map_err(|error| ApiError::bad_request(error.to_string()))?;
        if !offered.hue.is_finite() || !(0.0..360.0).contains(&offered.hue) {
            return Err(ApiError::bad_request(
                "a hue must be at least 0 and under 360 degrees",
            ));
        }
        // The page's hues could be fractional; the server's are whole degrees (see
        // `crate::thread_hues`). Round rather than truncate, and keep 359.5 and up inside the
        // wheel by wrapping to 0, the colour it names.
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let hue = (offered.hue.round() as i64).rem_euclid(360) as u16;
        let root_at_ms = offered
            .root_at
            .as_deref()
            .and_then(crate::clock::instant_ms);
        seeds.push((
            crate::thread_hues::HueRef {
                thread_id: offered.thread_id,
                root_at_ms,
            },
            hue,
            offered.last_drawn_ms.unwrap_or(i64::MIN),
        ));
    }
    // Oldest drawn first, as the browser handed its colours out: assignment order here is what
    // later threads' "most recently assigned" reads.
    seeds.sort_by(|a, b| (a.2, &a.0.thread_id).cmp(&(b.2, &b.0.thread_id)));
    let seeds: Vec<(crate::thread_hues::HueRef, u16)> = seeds
        .into_iter()
        .map(|(wanted, hue, _drawn)| (wanted, hue))
        .collect();
    let (channel, seeded, rows) = ops::seed_thread_hues(&state, &channel_id, &seeds).await?;
    Ok(Json(ThreadHueSeedResponse {
        channel,
        seeded,
        hues: rows
            .into_iter()
            .map(|row| (row.thread_id, row.hue))
            .collect(),
    }))
}

/// One message, summarised.
#[derive(Debug, Serialize)]
pub struct MessageSummaryResponse {
    /// The channel it came from.
    pub channel: ChannelInfo,
    /// The message it is about.
    pub message_id: String,
    /// Whether it was below the threshold, served from the cache, or generated now. A page shows
    /// the original for `below_threshold`; a shortened copy of something already short would be
    /// a claim that work was done.
    #[serde(flatten)]
    pub outcome: ops::SummaryOutcome,
    /// Which backend produced it, said out loud so a page can never imply a model summary it did
    /// not get.
    pub backend: &'static str,
    /// The cache key's policy component. Changes the moment any setting that decides what a
    /// summary says changes.
    pub version: String,
    /// The length below which nothing is summarised, so a client can avoid asking at all.
    pub threshold_chars: usize,
    /// How long the summariser took, in milliseconds, or `null` when none was called.
    ///
    /// Answered rather than merely logged because the question "how does a round trip to a hosted
    /// conversational agent compare with a full-size model" is one a deployment should be able to
    /// answer from its own traffic, on the first real run, without instrumenting anything.
    /// `null` for a cache hit or a message below the threshold: a zero would claim the vendor
    /// answered instantly, which is a different thing from not having asked it.
    pub generated_in_ms: Option<u64>,
    /// Standing reminder that a summary of third-party text is still third-party text.
    pub untrusted_content_notice: &'static str,
}

/// `GET /api/v1/channels/{channel_id}/messages/{message_id}/summary`
pub async fn message_summary(
    State(state): State<AppState>,
    ReadScope(caller): ReadScope,
    Path((channel_id, message_id)): Path<(String, String)>,
    Query(query): Query<LimitQuery>,
) -> Result<Json<MessageSummaryResponse>, ApiError> {
    // `#564 message-summary-toggle`. Before anything is fetched or asked: the owner's synced
    // "Summarize collapsed messages" is off unless he turned it on, and a summary he has switched
    // off is a model call nobody wants. A page that still asks — an older script, a client that
    // does not read the setting — is told why. With no store, settings live on each device and the
    // page alone decides, as it always did.
    match state.store.client_settings().await {
        Ok(settings) if !crate::client_settings::summarize_collapsed(&settings) => {
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                "summaries_off",
                "Summarize collapsed messages is off in the owner's settings, so no summary is \
                 generated",
            ));
        }
        Ok(_) | Err(StoreError::Unavailable(_)) => {}
        Err(error) => return Err(error.into()),
    }
    // The granted scope, not the required one: a read token may be served FROM the cache but
    // never writes to it. See `ops::summarize_message`.
    // Empty segments dropped rather than rejected: `with=` and a trailing comma both mean "no
    // others", and refusing them would turn a harmless way of writing the URL into a 400.
    let also: Vec<String> = query
        .with
        .as_deref()
        .unwrap_or_default()
        .split(',')
        .filter(|part| !part.is_empty())
        .map(str::to_owned)
        .collect();
    let answer = ops::summarize_message_scoped(
        &state,
        caller,
        &channel_id,
        &message_id,
        &also,
        query.limit,
        query.thread_id.as_deref(),
    )
    .await?;
    Ok(Json(MessageSummaryResponse {
        channel: answer.channel,
        message_id,
        outcome: answer.outcome,
        backend: state.summarizer.describe(),
        version: state.summary_version.to_string(),
        threshold_chars: state.config.summaries.threshold_chars,
        generated_in_ms: answer.generated_in_ms,
        untrusted_content_notice: untrusted::NOTICE,
    }))
}

/// Answer with `Cache-Control: no-store`.
///
/// Every durable-state answer is the owner's own speech or his reading position. Neither belongs
/// in a proxy cache or in a browser's back-forward cache, and the transcript routes are the first
/// on this server whose body is private to one person rather than merely credentialed.
fn no_store<T: IntoResponse>(body: T) -> Response {
    ([(header::CACHE_CONTROL, "no-store")], body).into_response()
}

/// What read-aloud mode asks for the moment it is turned on.
#[derive(Debug, Deserialize)]
pub struct PrepareSpeechRequest {
    /// Thread shared by these messages; absent uses the ordinary channel window.
    pub thread_id: Option<String>,
    /// The messages currently on screen, in the order they are drawn.
    pub ids: Vec<String>,
    /// The pace the reader has chosen, if they have chosen one.
    pub speed: Option<f64>,
    /// The voice the reader has chosen in Settings, for a provider with a
    /// catalogue. `#552 wit-tts-provider`.
    pub voice: Option<String>,
    /// How many recent messages to look through for those ids.
    pub limit: Option<u16>,
}

/// One message, ready to play.
#[derive(Debug, Serialize)]
pub struct PreparedSpeech {
    /// The Discord message id, so the page can hang this on the right row.
    pub message_id: String,
    /// Where to play it from. Carries its own authority; see [`crate::speech_tickets`].
    pub url: String,
    /// `#376 read-aloud-blocks`. The blocks the page draws this message as, in order, when there
    /// is more than one: block `k` plays from `url` with `block=k`. Absent for a message of one
    /// block, which `url` plays whole, as it plays every message for a page older than this.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub blocks: Vec<PreparedBlock>,
}

/// One block of a prepared message. `#376 read-aloud-blocks`.
#[derive(Debug, Serialize)]
pub struct PreparedBlock {
    /// The element it is drawn as, so the page can check it walks the same blocks.
    pub kind: crate::render::BlockKind,
    /// Whether it says anything. A block of nothing speakable is drawn and never played.
    pub spoken: bool,
    /// How many characters it says. `#379 read-aloud-sentences`: the page times the sentence it
    /// lights against the block's audio by this, until the block's audio has all arrived.
    pub chars: usize,
    /// `#486 read-aloud-pieces`. Which drawn block this is a piece of, counting from 0 in drawing
    /// order: a block too long or too bulleted to read in one go is read as several pieces, each
    /// listed here in order with the same `element`.
    pub element: usize,
    /// Which piece of that drawn block this is, from 0.
    pub piece: usize,
    /// How many pieces that drawn block is read in, so the page can check it cuts it the same way.
    pub pieces: usize,
}

/// Everything the page needs to make a tap instant.
#[derive(Debug, Serialize)]
pub struct PrepareSpeechResponse {
    /// One entry per id that resolved. An id this server cannot see is simply absent.
    pub prepared: Vec<PreparedSpeech>,
    /// How long these stay playable, so the page knows when to ask again.
    pub expires_in_seconds: u64,
}

/// `POST /api/v1/channels/{channel_id}/speech/prepare`
///
/// DO THE WORK BEFORE THE TAP, NOT DURING IT.
///
/// A tap used to pay for four round trips in series: a window of fifty messages from Discord to
/// find one by id, the speech normalisation of its text, a lookup of which voice the agent speaks
/// in, and only then the audio. The reader sat through all of it having already been shown the very
/// text they were waiting to hear.
///
/// This does the first three ONCE, for everything on screen, at the moment read-aloud is switched
/// on — one Discord window covers every id instead of one window per tap — and hands back a ticket
/// per message. What is left for the tap is a map lookup and the vendor.
///
/// Asking the vendor for its voice here is not incidental: it is also what opens the TLS connection
/// that the audio request then reuses.
///
/// `#191 read-aloud-first-lag`. THE TAP MAY BE WAITING ON THIS, so it does as little as it can:
///
/// - the provider warm-up starts first and is not awaited (see
///   [`crate::read_ahead::ReadAhead::start_warm_up`]);
/// - messages the page fetched in the last thirty seconds are read from memory rather than fetched
///   again, and what is missing is fetched once per window, or concurrently in a thread (see
///   [`crate::read_ahead::messages_for_speech`]);
/// - one content-free line records how long each phase took.
pub async fn prepare_speech(
    State(state): State<AppState>,
    SpeechScope(caller): SpeechScope,
    Path(channel_id): Path<String>,
    Json(request): Json<PrepareSpeechRequest>,
) -> Result<Json<PrepareSpeechResponse>, ApiError> {
    let preparation_began = std::time::Instant::now();
    if state.speech.describe().playback == crate::speech::Playback::Browser {
        return Err(SpeechError::BrowserPlaybackRequired.into());
    }
    let thread = request.thread_id.as_deref();
    if thread.is_some() && request.ids.len() > usize::from(ops::MAX_PAGE) {
        return Err(ApiError::bad_request(
            "too many messages in one speech preparation",
        ));
    }
    // The allowlist, before anything is started or read.
    let channel = state.channel(&channel_id).ok_or(OpError::UnknownChannel)?;
    // Best effort: a provider can move transport establishment and session readiness ahead of
    // the tap. Failure still belongs to the actual playback request, where it is actionable.
    let warm_up = if state
        .read_ahead
        .start_warm_up(std::sync::Arc::clone(&state.speech))
    {
        "started"
    } else {
        "already_running"
    };
    let found = crate::read_ahead::messages_for_speech(
        &state,
        caller,
        &channel,
        thread,
        &request.ids,
        request.limit,
        preparation_began,
    )
    .await?;
    // `#622 cache-first-reads`: for the access line.
    crate::cache_first::note(if found.fetches == 0 {
        crate::cache_first::Source::Held
    } else {
        crate::cache_first::Source::Fetched
    });
    let normalizing = std::time::Instant::now();
    let now = jiff::Timestamp::now().as_millisecond();
    let markup = crate::render::markup_for(&state.config, &channel);
    let mut resolved = Vec::new();
    for id in &request.ids {
        // Silently absent rather than a 404 for the batch. The page sends what it has on screen,
        // and a row that scrolled out from under the request is not an error the reader did
        // anything to cause — failing the whole batch over one id would lose the other forty.
        let Some(message) = found.messages.get(id) else {
            continue;
        };
        let said = crate::speakable::for_speech_configured(
            &crate::speakable::with_mention_names(&message.content, &message.mentions),
            now,
            &state.config.timezone,
            &state.config.speakable.internal_link_hosts,
        );
        if said.trim().is_empty() {
            continue;
        }
        let blocks = spoken_blocks(
            message,
            markup,
            now,
            &state.config.timezone,
            &state.config.speakable.internal_link_hosts,
        );
        resolved.push((message.id.0.clone(), said, blocks));
    }
    // Message preparation is lookup, fetch and normalization. The provider warm-up is a separate
    // phase, running beside this one and logged when it ends; its readiness reaches the tap
    // through the warmed stream.
    let preparation_ms = millis(preparation_began.elapsed());
    tracing::info!(
        ids = request.ids.len(),
        threaded = thread.is_some(),
        recent_hits = found.hits,
        cache_hits = found.cache_hits,
        fetches = found.fetches,
        joined_fetch = found.joined,
        fetch_behind = found.behind,
        missing = found.missing,
        resolved = resolved.len(),
        lookup_ms = millis(found.lookup),
        fetch_ms = millis(found.fetch),
        normalize_ms = millis(normalizing.elapsed()),
        preparation_ms,
        warm_up,
        "read-aloud preparation"
    );
    let mut prepared = Vec::new();
    for (message_id, said, blocks) in resolved {
        let described = blocks
            .iter()
            .map(|block| PreparedBlock {
                kind: block.kind,
                spoken: !block.said.trim().is_empty(),
                chars: block.said.trim().chars().count(),
                element: block.element,
                piece: block.piece,
                pieces: block.pieces,
            })
            .collect();
        let ticket = state.speech_tickets.mint(crate::speech_tickets::Prepared {
            channel: channel.id.0.clone(),
            message: message_id.clone(),
            said,
            blocks: blocks.into_iter().map(|block| block.said).collect(),
            speed: state.speech.describe().pace(request.speed),
            voice: request
                .voice
                .as_deref()
                .map(str::trim)
                .filter(|voice| !voice.is_empty())
                .map(str::to_owned),
            observation: crate::speech_tickets::fresh_observation(),
            preparation_ms,
        });
        prepared.push(PreparedSpeech {
            message_id,
            url: format!("/api/v1/speech/{ticket}"),
            blocks: described,
        });
    }
    Ok(Json(PrepareSpeechResponse {
        prepared,
        expires_in_seconds: crate::speech_tickets::TICKET_TTL.as_secs(),
    }))
}

/// One piece of a drawn block, as [`spoken_blocks`] lists it.
struct SpokenBlock {
    kind: crate::render::BlockKind,
    /// The drawn block, its piece, and how many pieces it is read in (`#486 read-aloud-pieces`).
    element: usize,
    piece: usize,
    pieces: usize,
    said: String,
}

/// `#376 read-aloud-blocks`. What each block of `message` says, in the order the page draws its
/// blocks (see [`crate::render::source_blocks`]); empty when it is one block.
///
/// `#486 read-aloud-pieces`. Each drawn block in the pieces [`crate::render::read_pieces`] cuts it
/// into, but a code block, which is said as a short description of it, whole, and a table, a piece
/// for each row under its header (`#847 read-aloud-table-rows`,
/// [`crate::speakable::table_row_sources`]). Empty when the whole message is one piece.
///
/// Every block through the same speech rules as the whole message, sharing one set of short names
/// so a hash is "hash code A" in whichever block it is said.
fn spoken_blocks(
    message: &crate::model::Message,
    markup: crate::render::Markup,
    now: i64,
    zone: &crate::clock::Zone,
    hosts: &[String],
) -> Vec<SpokenBlock> {
    spoken_blocks_for(
        &message.content,
        markup,
        &message.mentions,
        now,
        zone,
        hosts,
    )
}

/// [`spoken_blocks`] for text chat rendering drew that is not a channel message: a Discuss
/// summary, with no mentions to name. `#1039 documents-read-parity`. A document is not this,
/// because the reader drew it with its own block model ([`prepare_document_speech`]).
fn spoken_blocks_for(
    content: &str,
    markup: crate::render::Markup,
    mentions: &[crate::model::MentionName],
    now: i64,
    zone: &crate::clock::Zone,
    hosts: &[String],
) -> Vec<SpokenBlock> {
    spoken_source_blocks(
        crate::render::source_blocks(content, markup, mentions),
        mentions,
        now,
        zone,
        hosts,
    )
}

/// Cut `blocks` into pieces and say each one, as [`spoken_blocks`] describes. The blocks arrive
/// already cut by whoever drew them, which is the only thing a document and a message disagree
/// about (`#3398 highlighted-paragraph-hold`): the pieces, the speech rules and the ticket are
/// the same for both. A block with nothing to say keeps its element, since the page drew one.
fn spoken_source_blocks(
    blocks: Vec<crate::render::SourceBlock>,
    mentions: &[crate::model::MentionName],
    now: i64,
    zone: &crate::clock::Zone,
    hosts: &[String],
) -> Vec<SpokenBlock> {
    use crate::render::BlockKind;
    // `read-chunk-balance`: a message that is one block is cut finer than a block of a longer one.
    let alone = blocks.len() == 1;
    let cut: Vec<(BlockKind, Vec<String>)> = blocks
        .iter()
        .map(|block| {
            // A code block is said as a description of it, and a block whose source still holds a
            // fence (the whole text, when the tree and the HTML disagree) is never cut through its
            // code: each whole. A table is read a row at a time (`#847 read-aloud-table-rows`).
            let fenced = block.source.contains("```") || block.source.contains("~~~");
            let pieces: Vec<String> = match block.kind {
                BlockKind::Table => crate::speakable::table_row_sources(&block.source),
                BlockKind::Code => vec![block.source.clone()],
                _ if fenced => vec![block.source.clone()],
                _ => crate::render::read_pieces(&block.source, alone)
                    .into_iter()
                    .map(str::to_owned)
                    .collect(),
            };
            // A block of nothing a piece can hold is still a block the page draws: kept whole.
            let pieces = if pieces.is_empty() {
                vec![block.source.clone()]
            } else {
                pieces
            };
            (block.kind, pieces)
        })
        .collect();
    if cut.iter().map(|(_, pieces)| pieces.len()).sum::<usize>() < 2 {
        return Vec::new();
    }
    let mut names = crate::speakable::Names::default();
    let mut spoken = Vec::new();
    for (element, (kind, pieces)) in cut.into_iter().enumerate() {
        let count = pieces.len();
        for (piece, source) in pieces.into_iter().enumerate() {
            let said = crate::speakable::for_speech_with_configured(
                &crate::speakable::with_mention_names(
                    crate::render::piece_source(&source),
                    mentions,
                ),
                now,
                zone,
                &mut names,
                hosts,
            );
            spoken.push(SpokenBlock {
                kind,
                element,
                piece,
                pieces: count,
                said,
            });
        }
    }
    spoken
}

/// Query parameters for playing a prepared message.
#[derive(Debug, Default, Deserialize)]
pub struct PlayQuery {
    /// Opaque id the page gives one tap. A request naming a different selection from the read in
    /// progress interrupts it; parts of one selection play in order. Letters, digits, `-` and `_`,
    /// at most 64. Omitted, the read queues behind whatever is playing.
    pub selection: Option<String>,
    /// `#376 read-aloud-blocks`. One block of the message, counting from 0 in the order the
    /// preparation listed them. Omitted, the whole message.
    pub block: Option<usize>,
    /// `#2625 vibe-talk-read-aloud-block0-asked-twice`. Why the page asks for this audio: a
    /// short slug naming the reader's gesture (`tap`, `jump`) or the page's own machinery
    /// (`resume`, `view-switch`, `retry`, `autoplay`), recorded on the request's log line so a
    /// repeated ask can be told from a reader asking again. Omitted by pages older than the
    /// field. At most 32 lowercase letters, digits, `-` and `_`.
    pub reason: Option<String>,
}

/// Keep how the read-aloud voice answered a real read, for the health check
/// ([`crate::service_health`]). A message with nothing to say asked it nothing.
fn note_vendor_answer(state: &AppState, error: Option<&SpeechError>) {
    match error {
        None => state.read_aloud_counters.answered(Ok(())),
        Some(SpeechError::Empty) => {}
        Some(error) => state.read_aloud_counters.answered(Err(error.code())),
    }
}

fn millis(duration: std::time::Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

/// `GET /api/v1/speech/{ticket}` — the whole of the tap.
///
/// NO `Authorization` HEADER, AND THAT IS THE POINT. An `<audio src>` cannot send one, and without
/// an `<audio src>` the browser cannot stream: it would have to fetch the whole file into a blob
/// first, which is the wait this change exists to remove. So the ticket carries its own authority.
/// It is 256 unguessable bits naming one already-resolved message and it expires in minutes; see
/// [`crate::speech_tickets`] for the whole of that argument.
///
/// A GET, unlike `/speak`, because this is now safe to re-issue: the ticket was minted deliberately
/// and names text this server chose. What a speculative fetch costs is one already-authorised
/// message being generated slightly early.
pub async fn play_speech(
    State(state): State<AppState>,
    SpeechTicket(ticket): SpeechTicket,
    Query(query): Query<PlayQuery>,
) -> Result<Response, ApiError> {
    let selection = query.selection.as_deref();
    if selection.is_some_and(|selection| {
        selection.is_empty()
            || selection.len() > 64
            || !selection
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    }) {
        return Err(ApiError::bad_request(
            "selection must be 1 to 64 letters, digits, '-' or '_'",
        ));
    }
    // `#2625`: the ask's reason, validated as the failure reports' reasons are
    // (`speech_playback_failure`): a short slug, or nothing from an older page.
    if query.reason.as_deref().is_some_and(|reason| {
        reason.is_empty()
            || reason.len() > 32
            || !reason
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
    }) {
        return Err(ApiError::bad_request(
            "reason must be 1 to 32 lowercase letters, digits, '_' or '-'",
        ));
    }
    // `SpeechTicket` found it live a moment ago, but it can lapse in between.
    let Some(prepared) = state.speech_tickets.claim(&ticket) else {
        return Err(unknown_speech_ticket());
    };
    let said = match query.block {
        None => prepared.said.as_str(),
        // A message of one block is its own block 0.
        Some(0) if prepared.blocks.is_empty() => prepared.said.as_str(),
        Some(block) => prepared
            .blocks
            .get(block)
            .map(String::as_str)
            .ok_or_else(|| {
                ApiError::new(
                    StatusCode::NOT_FOUND,
                    "unknown_speech_block",
                    "that prepared message has no such block",
                )
            })?,
    };
    // `#548 cloud-read-failures`. A ticket plays again (a re-read, a jump back): what failed an
    // earlier stream of this read does not answer for this one.
    state
        .speech_tickets
        .clear_stream_failure(&ticket, query.block);
    let requested = std::time::Instant::now();
    let begun = async {
        let mut stream = state
            .speech
            .speak_stream_voiced(said, prepared.speed, selection, prepared.voice.as_deref())
            .await?;
        match stream.chunks.next().await {
            Some(Ok(chunk)) => Ok((stream, chunk)),
            Some(Err(error)) => Err(error),
            None => Err(SpeechError::Backend {
                code: "speech_no_audio",
                detail: "the speech provider completed without returning audio".to_owned(),
            }),
        }
    }
    .await;
    if let Err(error) = &begun {
        note_vendor_answer(&state, Some(error));
    }
    let (stream, first_audio) = match begun {
        Ok(begun) => begun,
        Err(error) => {
            // A tunnel replaces a 502's body with a page of its own, so the reason is kept under
            // the ticket too, where the page asks for it.
            let detail = error.to_string();
            tracing::warn!(
                observation = prepared.observation,
                block = query.block,
                reason = query.reason.as_deref(),
                code = error.code(),
                "a read-aloud got no audio"
            );
            state
                .speech_tickets
                .record_stream_failure(&ticket, query.block, error.code(), &detail);
            return Err(error.into());
        }
    };
    let request_to_first_audio = requested.elapsed();
    let session = stream.session;
    let (request_connection, request_session_start, yielded) =
        session.map_or(Default::default(), |session| {
            (
                session.waited.connection,
                session.waited.start,
                session.yielded,
            )
        });
    let server_timing = crate::speech_tickets::ServerTiming {
        request_to_first_audio_ms: millis(request_to_first_audio),
        request_connection_ms: millis(request_connection),
        request_session_start_ms: millis(request_session_start),
        yield_ms: millis(yielded),
        // A remainder rather than a separate stopwatch, so the four phases sum exactly.
        first_audio_ms: millis(
            request_to_first_audio
                .saturating_sub(request_connection)
                .saturating_sub(request_session_start)
                .saturating_sub(yielded),
        ),
        session,
    };
    state
        .speech_tickets
        .record_server_timing(&ticket, query.block, server_timing);
    tracing::info!(
        observation = prepared.observation,
        message_preparation_ms = prepared.preparation_ms,
        // A count, not content: whether the provider's wait for its first audio grows with the
        // length of what it was asked to say. `#375 read-aloud-latency`.
        said_chars = said.chars().count(),
        block = query.block,
        // `#2625`: why the page asked — a reader's gesture or the page's own machinery.
        reason = query.reason.as_deref(),
        // `#683 elevenlabs-credits`: played from memory, so these characters were not bought.
        held = stream.held,
        session = session.map(|session| session.generation),
        turn = session.map(|session| session.turn),
        session_reused = session.map(|session| session.reused),
        retried = session.map(|session| session.retried),
        session_connection_ms = session.map(|session| millis(session.setup.connection)),
        session_start_ms = session.map(|session| millis(session.setup.start)),
        request_connection_ms = server_timing.request_connection_ms,
        request_session_start_ms = server_timing.request_session_start_ms,
        yield_ms = server_timing.yield_ms,
        first_audio_ms = server_timing.first_audio_ms,
        request_to_first_audio_ms = server_timing.request_to_first_audio_ms,
        "read-aloud audio reached the server"
    );
    let mut timing = format!(
        "message_prepare;dur={}, request_connect;dur={}, session_start;dur={}, yield;dur={}, first_audio;dur={}, request_to_first_audio;dur={}",
        prepared.preparation_ms,
        server_timing.request_connection_ms,
        server_timing.request_session_start_ms,
        server_timing.yield_ms,
        server_timing.first_audio_ms,
        server_timing.request_to_first_audio_ms,
    );
    if let Some(session) = session {
        use std::fmt::Write as _;
        let _ = write!(
            timing,
            ", session;desc=\"generation={} turn={} reused={}\"",
            session.generation, session.turn, session.reused
        );
    }
    // A header and the first audio are enough to start playback. Only a complete,
    // non-silent read can replace a dependency check. A cancelled HTTP response
    // never polls EOF and therefore contributes no proof.
    let mut nonzero = first_audio.iter().any(|b| *b != 0);
    let mut odd = first_audio.len() % 2 != 0;
    let prefix = stream
        .preamble
        .into_iter()
        .map(Ok::<_, SpeechError>)
        .chain(std::iter::once(Ok(first_audio)));
    // `#563 read-aloud-fallback-chain`: when a chain chose the voice for
    // this block, name it on the response, so the page can tell the
    // reader who is speaking.
    let spoken_by = stream.voice.clone();
    // `#548 cloud-read-failures`. A voice service that fails a read after its first audio (silent
    // audio, then an error naming why) can only cut the response off. Its reason is kept under the
    // ticket, where the page asks for it (`speech_stream_failure`) before trying the read again.
    let tickets = std::sync::Arc::clone(&state.speech_tickets);
    let counters = std::sync::Arc::clone(&state.read_aloud_counters);
    let failed_block = query.block;
    let observation = prepared.observation.clone();
    let primary = state.speech.describe();
    let is_primary = primary.chain.is_empty() || spoken_by.as_ref() == Some(&primary.label);
    if !is_primary {
        // The backup only speaks after a refusal. Even if the reader
        // cancels this body, the earlier primary proof is already stale.
        counters.answered(Err("primary_voice_failed"));
    }
    let proof = std::sync::Arc::clone(&counters);
    let held = stream.held;
    let mut remaining = stream.chunks;
    let mut failed = false;
    let checked = futures_util::stream::poll_fn(move |cx| {
        use std::task::Poll;
        let item = remaining.poll_next_unpin(cx);
        match &item {
            Poll::Ready(Some(Ok(bytes))) => {
                nonzero |= bytes.iter().any(|b| *b != 0);
                odd ^= bytes.len() % 2 != 0;
            }
            Poll::Ready(Some(Err(_))) => failed = true,
            // Held audio says nothing about how the voice service is doing now.
            Poll::Ready(None) if !failed && is_primary && !held => {
                proof.answered(if nonzero && !odd {
                    Ok(())
                } else {
                    Err("empty_or_silent_audio")
                });
            }
            _ => {}
        }
        item
    });
    let chunks = checked.inspect(move |chunk| {
        let Err(error) = chunk else { return };
        // `#2056`: every stream failure is counted by class, superseded
        // included. A supersede is the reader's choice, so it is logged at
        // info and not kept as a failure reason for the page to ask after;
        // anything else is a failure the page may retry or give up on.
        counters.failure(error.code());
        if error.code() == "conversation_speech_superseded" {
            tracing::info!(
                observation = observation.as_str(),
                block = failed_block,
                code = error.code(),
                "a read-aloud's audio stream was superseded by another selection"
            );
            return;
        }
        let detail = error.to_string();
        tracing::warn!(
            observation = observation.as_str(),
            block = failed_block,
            code = error.code(),
            detail = detail.as_str(),
            "a read-aloud's audio stream ended in an error"
        );
        counters.answered(Err(error.code()));
        tickets.record_stream_failure(&ticket, failed_block, error.code(), &detail);
    });
    let body = axum::body::Body::from_stream(futures_util::stream::iter(prefix).chain(chunks));
    let mut response = (
        [
            (header::CONTENT_TYPE, stream.content_type.as_str()),
            (header::CACHE_CONTROL, "no-store"),
            // There is no length to seek within and none is claimed. A browser told it may range
            // over a stream that cannot will ask for one and stall.
            (header::ACCEPT_RANGES, "none"),
            (
                header::HeaderName::from_static("server-timing"),
                timing.as_str(),
            ),
        ],
        body,
    )
        .into_response();
    // `#563 read-aloud-fallback-chain`: when a chain chose the voice for
    // this block, name it, so the page can tell the reader who is
    // speaking. A label is public text; no credential can be one.
    if let Some(voice) = spoken_by.as_deref() {
        if let Ok(value) = axum::http::HeaderValue::from_str(voice) {
            response
                .headers_mut()
                .insert(header::HeaderName::from_static("x-read-aloud-voice"), value);
        }
    }
    Ok(response)
}

/// Browser-side milestones for one prepared audio element. Durations contain no page or message
/// content and are capped before logging so malformed clients cannot create absurd observations.
#[derive(Debug, Deserialize)]
pub struct SpeechPlaybackTiming {
    /// Tap until `play()` was invoked, including any preparation join.
    pub tap_to_play_ms: u64,
    /// Audio-source creation until the browser had the first media frame (`loadeddata`).
    pub request_to_loaded_ms: u64,
    /// First media frame until the `playing` event, our closest browser-visible audible boundary.
    pub loaded_to_playing_ms: u64,
    /// Tap until `playing`, measured directly rather than reconstructed.
    pub tap_to_audible_ms: u64,
    /// Tap until the first sample loud enough to be speech was due at the speaker.
    ///
    /// `playing` counts the provider's leading silence as audible; this does not. Absent when the
    /// page could not hear its own samples (the `<audio>` fallback) or no speech arrived in time,
    /// and from pages older than it. `#191 read-aloud-first-lag`.
    #[serde(default)]
    pub tap_to_speech_ms: Option<u64>,
}

/// Which read a playback report is about. `#376 read-aloud-blocks`.
#[derive(Debug, Default, Deserialize)]
pub struct TimingQuery {
    /// The block that read played, as [`PlayQuery::block`] names it; omitted, the whole message.
    pub block: Option<usize>,
}

/// Record the browser half of an already-authorized read-aloud observation.
///
/// There is intentionally no bearer header: the random ticket is the same narrow capability the
/// audio element used for playback. The report adds only bounded durations and cannot select text.
pub async fn speech_playback_timing(
    State(state): State<AppState>,
    SpeechTicket(ticket): SpeechTicket,
    Query(read): Query<TimingQuery>,
    Json(timing): Json<SpeechPlaybackTiming>,
) -> Result<StatusCode, ApiError> {
    const MAX_TIMING_MS: u64 = 10 * 60 * 1_000;
    if [
        timing.tap_to_play_ms,
        timing.request_to_loaded_ms,
        timing.loaded_to_playing_ms,
        timing.tap_to_audible_ms,
        timing.tap_to_speech_ms.unwrap_or(0),
    ]
    .into_iter()
    .any(|value| value > MAX_TIMING_MS)
    {
        return Err(ApiError::bad_request(
            "read-aloud timing values must be at most 600000 milliseconds",
        ));
    }
    let Some((prepared, server)) = state.speech_tickets.observed_timing(&ticket, read.block) else {
        return Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "unknown_speech_ticket",
            "that speech timing ticket is unknown, expired, or has not produced audio",
        ));
    };
    // `loadeddata` happens after the server had its first audio chunk AND that chunk crossed the
    // network into the browser's decoder. Both intervals start at the same request, so what is
    // left after removing the server's share is delivery plus browser buffering — without having
    // to compare the host's clock with the phone's.
    let transfer_ms = timing
        .request_to_loaded_ms
        .saturating_sub(server.request_to_first_audio_ms);
    tracing::info!(
        observation = prepared.observation,
        message_preparation_ms = prepared.preparation_ms,
        said_chars = read
            .block
            .and_then(|block| prepared.blocks.get(block))
            .unwrap_or(&prepared.said)
            .chars()
            .count(),
        block = read.block,
        session = server.session.map(|session| session.generation),
        turn = server.session.map(|session| session.turn),
        session_reused = server.session.map(|session| session.reused),
        request_connection_ms = server.request_connection_ms,
        request_session_start_ms = server.request_session_start_ms,
        yield_ms = server.yield_ms,
        first_audio_ms = server.first_audio_ms,
        request_to_first_audio_ms = server.request_to_first_audio_ms,
        transfer_ms,
        browser_playback_ms = timing.loaded_to_playing_ms,
        tap_to_play_ms = timing.tap_to_play_ms,
        tap_to_audible_ms = timing.tap_to_audible_ms,
        tap_to_speech_ms = timing.tap_to_speech_ms,
        "read-aloud reached audible playback"
    );
    Ok(StatusCode::NO_CONTENT)
}

/// `#548 cloud-read-failures`. Why this read's audio stream ended in an error, when it did: the page
/// asks after a read that was cut off, so a voice that names its failure (speech access denied, say)
/// is not taken for a dropped connection and tried again. `404 no_speech_failure` when the stream
/// did not fail, or has not yet.
///
/// No bearer header: the ticket is the capability, as for the audio itself.
pub async fn speech_stream_failure(
    State(state): State<AppState>,
    SpeechTicket(ticket): SpeechTicket,
    Query(read): Query<TimingQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let Some((code, detail)) = state.speech_tickets.stream_failure(&ticket, read.block) else {
        return Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "no_speech_failure",
            "that read's audio stream has not failed",
        ));
    };
    Ok(Json(serde_json::json!({ "error": code, "detail": detail })))
}

/// `#548 cloud-read-failures`. Why the page stopped a read of an already-authorized message.
#[derive(Debug, Deserialize)]
pub struct SpeechPlaybackFailure {
    /// A short slug: `silent` (audio arrived, none of it speech), `no_audio` (no speech within the
    /// page's limit), `refused` (the audio request was answered with an error), and so on.
    pub reason: String,
    /// What the reader was told. Bounded and logged as given; it names no message content.
    #[serde(default)]
    pub detail: String,
    /// `#2056`. Whether the page judges this failure worth trying again.
    /// Absent from pages older than the field, which are counted as before.
    #[serde(default)]
    pub recoverable: Option<bool>,
    /// `#2056`. Whether a retry was attempted for this failure.
    #[serde(default)]
    pub retried: Option<bool>,
    /// `#2056`. How the failure ended: `recovered`, `gave_up`, or `stopped`
    /// (the reader's own stop, not a failure outcome). A short slug, validated
    /// like `reason`; anything else is refused.
    #[serde(default)]
    pub outcome: Option<String>,
}

/// Record that the page stopped a read because the voice failed it, so the failure is in this
/// server's log and its diagnostics and not only on the phone.
///
/// No bearer header, as for [`speech_playback_timing`]: the ticket is the capability, and the
/// report carries a slug and a short sentence, never text to speak.
pub async fn speech_playback_failure(
    State(state): State<AppState>,
    // Checked first like the SpeechTicket it widens (`#42`, `#2066`): a report
    // arriving after its ticket expired or was evicted is still recorded, under
    // the observation kept for it; one never held gets the same 404 as ever.
    ticket: FailureTicket,
    Query(read): Query<TimingQuery>,
    Json(failure): Json<SpeechPlaybackFailure>,
) -> Result<StatusCode, ApiError> {
    const MAX_REASON: usize = 32;
    const MAX_DETAIL: usize = 300;
    let reason = failure.reason.trim();
    if reason.is_empty()
        || reason.len() > MAX_REASON
        || !reason
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
    {
        return Err(ApiError::bad_request(
            "reason must be 1 to 32 lowercase letters, digits, '_' or '-'",
        ));
    }
    let detail: String = failure
        .detail
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_DETAIL)
        .collect();
    // `#2056`: the retry outcome, where the page says one. Only the three
    // outcomes the page can mean are accepted; anything else is refused
    // rather than echoed into the log or the counters.
    let outcome = match failure.outcome.as_deref() {
        None | Some("recovered" | "gave_up" | "stopped") => failure.outcome.as_deref(),
        Some(_) => {
            return Err(ApiError::bad_request(
                "outcome must be recovered, gave_up, or stopped",
            ));
        }
    };
    let observation = ticket.observation;
    // `#2056`: one structured line per page-reported failure, with the
    // page's own judgement of it, and the day's counters kept beside it.
    tracing::warn!(
        observation,
        block = read.block,
        reason,
        recoverable = failure.recoverable,
        retried = failure.retried,
        outcome,
        detail = detail.as_str(),
        "the page stopped a read-aloud the voice failed"
    );
    state
        .speech_tickets
        .record_failure(crate::speech_tickets::ReadFailure {
            reason: reason.to_owned(),
            detail,
            at: std::time::SystemTime::now(),
        });
    state.read_aloud_counters.failure(reason);
    if failure.retried == Some(true) {
        state.read_aloud_counters.retried(reason);
    }
    match outcome {
        Some("recovered") => state.read_aloud_counters.recovered(reason),
        Some("gave_up") => state.read_aloud_counters.gave_up(reason),
        _ => {}
    }
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Debug)]
struct Present<T> {
    present: bool,
    value: Option<T>,
}

impl<T> Default for Present<T> {
    fn default() -> Self {
        Self {
            present: false,
            value: None,
        }
    }
}

impl<'de, T> Deserialize<'de> for Present<T>
where
    T: Deserialize<'de>,
{
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        Ok(Self {
            present: true,
            value: Option::<T>::deserialize(deserializer)?,
        })
    }
}

/// One page of the channel directory, as the browser asks for it. `#19 channel-browser`.
#[derive(Debug, Deserialize)]
pub struct ChannelDirectoryQuery {
    /// Case-insensitive name filter. Trimmed; blank lists everything.
    #[serde(default)]
    pub q: Option<String>,
    /// Opaque continuation returned by the previous page of the same search.
    #[serde(default)]
    pub cursor: Option<String>,
    /// Entries per page, `1..=50`, default 25.
    #[serde(default)]
    pub limit: Option<u16>,
    /// The configured key of the one chat service to list, for a server that reads several.
    /// `#355 provider-grouped-channels`. Omitted, every service that can list its channels is
    /// walked in turn behind one cursor, as before. A cursor belongs to the walk that issued it:
    /// one from another service's walk is refused.
    #[serde(default)]
    pub provider: Option<String>,
}

/// A channel the bridge can see, and whether this app already tracks it.
#[derive(Debug, Serialize)]
pub struct ChannelDirectoryEntry {
    /// Opaque reference to send back as `source` when adding it.
    pub source: String,
    /// The channel's display name upstream.
    pub name: String,
    /// Whether a channel in this app's list already reads this source.
    pub tracked: bool,
    /// That channel's id, when tracked.
    pub channel_id: Option<ChannelId>,
    /// The key of the chat service that listed it, on a page asked of one service in a server
    /// that reads several; absent otherwise. `#355 provider-grouped-channels`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
}

/// One page of the channel directory.
#[derive(Debug, Serialize)]
pub struct ChannelDirectoryResponse {
    /// Entries in the bridge's order.
    pub entries: Vec<ChannelDirectoryEntry>,
    /// Continuation for the next page, or null on the last one.
    pub next_cursor: Option<String>,
    /// Whether the bridge stopped listing before the end of what its account can see.
    pub truncated: bool,
    /// Whether more of the listing is still being walked behind this answer;
    /// without `pending`, follow `next_cursor` for the rest. `#2963 vibe-talk-directory-cold-search`.
    pub partial: bool,
    /// Whether this exact request is incomplete while the listing is walked
    /// and named behind it: repoll it unchanged (partial, no cursor, the held
    /// prefix). `#3201 vibe-talk-directory-pending-first`.
    pub pending: bool,
    /// When the oldest listing page behind this answer was read (ms since the epoch),
    /// when it rests on a kept page past its fresh keep; null when every page is fresh.
    pub as_of_ms: Option<i64>,
}

/// `GET /api/v1/channel-directory` — browse the channels the bridge can see. `#19 channel-browser`.
///
/// WRITE SCOPE, like adding. The list names every channel the bridge's account can see, not only
/// the ones this app reads, and its only purpose is choosing one to add, so a read-only token has
/// no business enumerating it. No MCP tool, for the reason `add_channel` has none.
///
/// Tracked entries are marked here rather than by the bridge alone: a source is tracked when the
/// bridge's existing registration for it, or the source itself, is a channel in this app's list.
/// A source the router wrote with a service's key in front (`work:C0123`) is compared without
/// the key, and only with a channel of that service. `#355 provider-grouped-channels`.
///
/// With `provider`, only that service is listed (`#355 provider-grouped-channels`): Settings asks
/// for the service it is showing. A server with one service lists it either way.
pub async fn channel_directory(
    State(state): State<AppState>,
    _scope: WriteScope,
    Query(query): Query<ChannelDirectoryQuery>,
) -> Result<Response, ApiError> {
    use crate::directory::{
        DirectoryRequest, DEFAULT_LIMIT, MAX_LIMIT, MAX_QUERY_CHARS, MAX_TOKEN_BYTES,
    };

    // With one service the field is not read, as in the add request.
    let scope =
        match named_provider(query.provider.as_deref()).filter(|_| state.providers.is_multi()) {
            None => None,
            Some(key) => Some(
                state
                    .providers
                    .entry(key)
                    .ok_or_else(|| unknown_provider(&state))?,
            ),
        };
    let (can_list, refusal) = match scope {
        Some(entry) => (
            entry.client.supports_channel_discovery(),
            format!("{} cannot list channels", entry.client.provider_name()),
        ),
        // `#3471`: unscoped among several, the refusal is about all of them, so it
        // names none as the one that cannot list.
        None if state.providers.is_multi() => (
            state.chat.supports_channel_discovery(),
            "None of the configured chat services can list channels".to_owned(),
        ),
        None => (
            state.chat.supports_channel_discovery(),
            format!("{} cannot list channels", state.chat.provider_name()),
        ),
    };
    if !can_list {
        return Err(ApiError::new(
            StatusCode::NOT_IMPLEMENTED,
            "channel_directory_unsupported",
            format!("{refusal} through this chat connector; add one by link or reference instead"),
        ));
    }
    let search = query
        .q
        .as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty());
    if search.is_some_and(|text| {
        text.chars().count() > MAX_QUERY_CHARS || text.chars().any(char::is_control)
    }) {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "invalid_directory_query",
            format!("a search must be at most {MAX_QUERY_CHARS} characters of ordinary text"),
        ));
    }
    if query.cursor.as_deref().is_some_and(|cursor| {
        cursor.is_empty() || cursor.len() > MAX_TOKEN_BYTES || cursor.chars().any(char::is_control)
    }) {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "invalid_directory_cursor",
            "cursor must be a continuation returned by the previous page",
        ));
    }
    let limit = query.limit.unwrap_or(DEFAULT_LIMIT);
    if !(1..=MAX_LIMIT).contains(&limit) {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "invalid_directory_limit",
            format!("limit must be between 1 and {MAX_LIMIT}"),
        ));
    }
    let request = DirectoryRequest {
        // `#371 channel-search-hash`: "#builds" finds what "builds" finds, at every provider.
        query: search.and_then(crate::directory::name_filter),
        cursor: query.cursor,
        limit,
    };
    let scope = scope.filter(|_| state.providers.is_multi());
    let page = match scope {
        Some(entry) => {
            state
                .providers
                .discover_channels_of(&entry.key, &request)
                .await
        }
        None => state.chat.discover_channels(&request).await,
    }
    .map_err(directory_error)?;
    // What this local answer recorded — a pending page, a stale listing — is
    // walked and named behind it (`#3201 vibe-talk-directory-pending-first`).
    // Only on Ok: a consumed stored failure must not respawn the walk.
    {
        let state = state.clone();
        let key = scope.map(|entry| entry.key.clone());
        tokio::spawn(async move {
            match key {
                Some(key) => state.providers.refresh_channel_directory_of(&key).await,
                None => state.chat.refresh_channel_directory().await,
            }
        });
    }
    // Each listed channel and the service it is read through.
    let local: std::collections::BTreeMap<String, Option<String>> = state
        .all_channels()
        .into_iter()
        .map(|channel| (channel.id.as_str().to_owned(), channel.provider))
        .collect();
    let entries = page
        .entries
        .into_iter()
        .map(|entry| {
            let (written, bare) = state.providers.split_key(&entry.source);
            let lister = scope.map(|service| service.key.as_str()).or(written);
            let listed_here = |id: &str| {
                local.get(id).is_some_and(|provider| {
                    lister.is_none_or(|key| provider.as_deref().is_none_or(|owner| owner == key))
                })
            };
            let channel_id = entry
                .registered_channel_id
                .filter(|id| local.contains_key(id.as_str()))
                .or_else(|| listed_here(bare).then(|| ChannelId(bare.to_owned())));
            ChannelDirectoryEntry {
                source: entry.source,
                name: entry.name,
                tracked: channel_id.is_some(),
                channel_id,
                provider: scope.map(|service| service.key.clone()),
            }
        })
        .collect();
    Ok(no_store(Json(ChannelDirectoryResponse {
        entries,
        next_cursor: page.next_cursor,
        truncated: page.truncated,
        partial: page.partial,
        pending: page.pending,
        as_of_ms: page.as_of_ms,
    })))
}

/// Keep the three failures a person can act on apart: the bridge said no, the bridge does not
/// offer a directory, and the bridge refused this particular request. Everything else is the
/// ordinary upstream failure.
fn directory_error(error: ChatError) -> ApiError {
    let status = match error.cause() {
        ChatError::Status { status, .. } => Some(*status),
        _ => None,
    };
    match status {
        Some(401 | 403) => ApiError::new(
            StatusCode::FORBIDDEN,
            "channel_directory_denied",
            error.to_string(),
        ),
        Some(404 | 405 | 501) => ApiError::new(
            StatusCode::NOT_IMPLEMENTED,
            "channel_directory_unsupported",
            error.to_string(),
        ),
        Some(400) => ApiError::new(
            StatusCode::BAD_REQUEST,
            "channel_directory_rejected",
            error.to_string(),
        ),
        _ => error.into(),
    }
}

/// Adding a channel from inside the app.
#[derive(Debug, Deserialize)]
pub struct AddChannelRequest {
    /// A direct Discord snowflake. Used when provider-managed registration is disabled.
    #[serde(default)]
    id: Present<String>,
    /// A provider-neutral channel link or reference. Used when managed registration is enabled.
    #[serde(default)]
    source: Present<String>,
    /// What to call it. The configured channels get theirs from the file; this one gets it here.
    label: String,
    /// Whether the bridge may POST here. Omission defaults to false for direct targets. Managed
    /// targets must omit the field entirely because their bridge declares the policy.
    #[serde(default)]
    writable: Present<bool>,
    /// The configured key of the chat service the channel is on, for a server that reads several.
    /// `#355 provider-grouped-channels`. It decides whether the channel is registered (a link or
    /// reference, as `source`) or added directly (an `id`), by what THAT service does. Omitted, a
    /// link goes to the service that recognises it and an id to the default service, as before.
    #[serde(default)]
    provider: Option<String>,
}

/// What happened when a channel was added, removed, or shown again.
#[derive(Debug, Serialize)]
pub struct AddChannelResponse {
    /// The channel the change was about.
    pub channel: ChannelInfo,
    /// Every channel, so the page can redraw its pickers from one answer.
    pub channels: Vec<ChannelInfo>,
    /// Configured channels now off the list, so Settings can redraw what it offers to show again
    /// from the same answer. `#199 removable-config-channels`.
    pub hidden_channels: Vec<ChannelInfo>,
}

/// The answer every change to the channel list gives: the channel it was about, and the list as
/// it now stands both ways.
///
/// The channel is taken from those lists when it is in one, so it wears the owner's alias exactly
/// as the pickers will; a channel that has left both, an added one just removed, is answered as
/// given.
async fn channel_list_answer(state: &AppState, channel: ChannelInfo) -> Response {
    let channels = ops::channels(state).await;
    let hidden_channels = ops::hidden_channels(state).await;
    let channel = channels
        .iter()
        .chain(&hidden_channels)
        .find(|listed| listed.id == channel.id)
        .cloned()
        .unwrap_or(channel);
    no_store(Json(AddChannelResponse {
        channel,
        channels,
        hidden_channels,
    }))
}

/// Put a hidden configured channel back on the list, store first and then memory.
///
/// The store first for the reason [`add_channel`] writes it first: a store that refused would
/// otherwise leave the channel showing until the next restart and then silently gone again.
async fn unhide_configured_channel(state: &AppState, id: &ChannelId) -> Result<(), ApiError> {
    state.store.unhide_channel(id).await?;
    if let Ok(mut hidden) = state.hidden_channels.write() {
        hidden.remove(id);
    }
    state.refresh_routes();
    tracing::info!(channel = %id, "configured channel shown again in the app");
    Ok(())
}

/// The configured channel `id` when the owner has hidden it, so that asking to ADD it can put it
/// back instead of refusing a channel he can no longer see. `#199 removable-config-channels`.
fn hidden_configured(state: &AppState, id: &str) -> Option<ChannelInfo> {
    state
        .configured_channel(id)
        .filter(|channel| state.channel(channel.id.as_str()).is_none())
}

/// A provider key a request named, trimmed, or `None` when it named none.
fn named_provider(key: Option<&str>) -> Option<&str> {
    key.map(str::trim).filter(|key| !key.is_empty())
}

/// The refusal of a provider key no configured service has, naming the ones there are.
/// `#355 provider-grouped-channels`.
fn unknown_provider(state: &AppState) -> ApiError {
    let keys: Vec<&str> = state
        .providers
        .entries()
        .iter()
        .map(|entry| entry.key.as_str())
        .collect();
    ApiError::new(
        StatusCode::BAD_REQUEST,
        "unknown_provider",
        format!(
            "no chat service is configured under that key; this server has: {}",
            keys.join(", ")
        ),
    )
}

/// Refuse adding a channel from the app for a second account of one service, before anything is
/// created upstream. `#355 provider-grouped-channels`: the channel would be stored under the
/// namespace both accounts share, and filed under the first account the moment the routes are
/// re-derived. `#356 provider-namespace-per-key` is the fix.
fn refuse_shared_namespace(state: &AppState, key: &str) -> Result<(), ApiError> {
    let Some(first) = state.providers.namespace_owner_before(key) else {
        return Ok(());
    };
    let name = state
        .providers
        .entry(key)
        .map_or(key, |entry| entry.client.provider_name());
    let first_name = first.client.provider_name();
    Err(ApiError::new(
        StatusCode::CONFLICT,
        "provider_namespace_shared",
        format!(
            "{name} ({key}) uses the same API base as {first_name} ({}), which is configured \
             before it, so a channel added here would be filed under {first_name} ({}) and read \
             through that account. Add this channel in the server's configuration file instead, \
             with provider = \"{key}\".",
            first.key, first.key
        ),
    ))
}

/// Whether an added row is a direct channel, one no bridge registered: recorded with no
/// namespace, or, where several providers each record theirs, under a provider that does not
/// manage registration. `#355 provider-grouped-channels`.
fn added_directly(state: &AppState, row: &crate::store::AddedChannel) -> bool {
    match row.registration_provider.as_deref() {
        None => true,
        Some(namespace) => {
            state.providers.is_multi()
                && state
                    .providers
                    .entries()
                    .iter()
                    .find(|entry| entry.namespace == namespace)
                    .is_some_and(|entry| !entry.client.supports_channel_registration())
        }
    }
}

/// `POST /api/v1/channels` — add a channel without editing a file or redeploying.
///
/// WRITE SCOPE, AND NO MCP TOOL. Adding a channel widens what this bridge can read, and if
/// `writable` is set, what it can say. That is the operator's decision and nobody else's — least of
/// all the voice agent's, which would otherwise be able to grant itself a new place to post in the
/// middle of a conversation. The same reasoning that keeps `set_alias` out of the tool manifest
/// applies here with more force, so this route is reachable from the app and from nothing else.
///
/// THE CHANNEL IS PROBED BEFORE IT IS ACCEPTED. Adding the bot to a Discord SERVER is not the same
/// as adding it to a private CHANNEL, and a snowflake with a typo in it looks identical to a
/// correct one. So this reads a message before agreeing, and hands back the probe's own words when
/// it cannot — the same sentences the startup check uses, rather than a second opinion about the
/// same failure.
///
/// ADDING A CONFIGURED CHANNEL THE OWNER HID SHOWS IT AGAIN. `#199 removable-config-channels`. To
/// him it is not on the list, so the directory offers it and a pasted id names it; refusing it as
/// "already configured" would leave no way back through the act he reached for.
///
/// SEVERAL SERVICES. `#355 provider-grouped-channels`. The request may name the service
/// (`provider`), and then that service's own answer decides between registering a link and adding
/// an id. A direct addition records its service's namespace, as a registration does, so the
/// channel keeps its service when the routes are re-derived and across a restart; it is bound to
/// its service before the probe, which could not otherwise reach it. With no service named, an id
/// goes to the default service, and is refused by name when there is none. A second account of
/// one service is refused before anything is created upstream (`refuse_shared_namespace`).
pub async fn add_channel(
    State(state): State<AppState>,
    _scope: WriteScope,
    Json(request): Json<AddChannelRequest>,
) -> Result<Response, ApiError> {
    // `#2797 vibe-talk-channel-add-state`. A person is waiting on this answer from here on. When
    // the service rate-limits the check briefly, the first attempt is rolled back and its lock
    // released, the add waits as the service asked, and the whole add runs once more from the top
    // under the lock: so nothing that takes the lock waits on this wait, and the second attempt
    // answers from the list as it is then, whatever another add or removal did meanwhile.
    let started = tokio::time::Instant::now();
    match add_channel_once(&state, &request, started, true).await? {
        AddAttempt::Answered(response) => Ok(response),
        AddAttempt::WaitThenAgain(wait, _) => {
            tokio::time::sleep(wait).await;
            match add_channel_once(&state, &request, started, false).await? {
                AddAttempt::Answered(response) => Ok(response),
                // Not offered a wait, the second attempt never asks for one; were it to, its own
                // refusal is the answer.
                AddAttempt::WaitThenAgain(_, refusal) => Err(refusal),
            }
        }
    }
}

/// What one attempt at adding a channel came to. `#2797 vibe-talk-channel-add-state`.
enum AddAttempt {
    /// The answer to send.
    Answered(Response),
    /// The check was rate-limited briefly and everything this attempt did was undone: wait this
    /// long, then add again. With the refusal this attempt would have answered.
    WaitThenAgain(std::time::Duration, ApiError),
}

/// One attempt at [`add_channel`], whole: registration, the check, the store, under the
/// lifecycle lock. `started` is when the person began waiting, which the check's budget
/// and the one wait are both measured from; `may_wait` on the first attempt only.
async fn add_channel_once(
    state: &AppState,
    request: &AddChannelRequest,
    started: tokio::time::Instant,
    may_wait: bool,
) -> Result<AddAttempt, ApiError> {
    let label = request.label.trim();
    if label.is_empty() {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "invalid_channel_label",
            "give the channel a name so it can be told apart in the picker",
        ));
    }

    let multi = state.providers.is_multi();
    // The service named, among several; with one, every answer is that one's, named or not, and
    // the field is not read at all, so a one-service server answers as it always did.
    let named = match named_provider(request.provider.as_deref()).filter(|_| multi) {
        None => None,
        Some(key) => Some(
            state
                .providers
                .entry(key)
                .ok_or_else(|| unknown_provider(state))?,
        ),
    };
    let managed = match named {
        Some(entry) => entry.client.supports_channel_registration(),
        None => state.chat.supports_channel_registration(),
    };
    // `#3471 provider-name-from-backend`: the service this addition actually goes
    // to. Named, or the only one, or the default a direct id belongs to; a managed
    // registration below replaces it with the registrar the router chooses, and the
    // channel's owner replaces it again once that is known. The router's list of
    // services never stands here, because no channel is on all of them.
    let (mut service, mut discord_itself) = named
        .map(|entry| {
            (
                entry.client.provider_name().to_owned(),
                entry.client.is_discord_itself(),
            )
        })
        .or_else(|| {
            (!multi).then(|| {
                (
                    state.chat.provider_name().to_owned(),
                    state.chat.is_discord_itself(),
                )
            })
        })
        .or_else(|| {
            state
                .config
                .default_provider_key()
                .and_then(|key| state.providers.entry(key))
                .map(|entry| {
                    (
                        entry.client.provider_name().to_owned(),
                        entry.client.is_discord_itself(),
                    )
                })
        })
        .unwrap_or_else(|| ("The chat service".to_owned(), false));
    // One transaction spans an upstream registration plus the local probe/store update. The two
    // systems cannot commit atomically, so serialize the whole managed lifecycle and make rollback
    // compensation unable to race another add or removal. Among several providers a direct
    // addition is bound to its provider from before the probe until the store has it, and a
    // concurrent re-derivation of the routes would drop that binding, so it is serialized too.
    let lifecycle = if managed || multi {
        Some(state.channel_registration_lock.lock().await)
    } else {
        None
    };
    let registered = if managed {
        if request.id.present || request.writable.present {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                "invalid_channel_registration",
                "this provider manages channel registration; send a source and label, without an id or writable field",
            ));
        }
        let source = request
            .source
            .value
            .as_deref()
            .map(str::trim)
            .filter(|source| !source.is_empty())
            .ok_or_else(|| {
                ApiError::new(
                    StatusCode::BAD_REQUEST,
                    "invalid_channel_source",
                    "give a channel link or provider reference",
                )
            })?;
        // The reference without a service key in front of it, which is what a configured or a
        // direct channel would be called. `#355 provider-grouped-channels`.
        let (written, bare) = state.providers.split_key(source);
        if let (Some(entry), Some(written)) = (named, written) {
            if written != entry.key {
                return Err(ApiError::new(
                    StatusCode::BAD_REQUEST,
                    "provider_mismatch",
                    format!(
                        "that reference names the {written} service, not {}",
                        entry.key
                    ),
                ));
            }
        }
        // A configured channel the owner hid is not "already a channel" to him: the directory
        // offers it as one he can add, and adding it shows it again. Nothing is registered
        // upstream for it, because the file, not this route, is what owns it.
        if let Some(configured) = hidden_configured(state, bare) {
            unhide_configured_channel(state, &configured.id).await?;
            return Ok(AddAttempt::Answered(
                channel_list_answer(state, configured).await,
            ));
        }
        let source_is_static = state
            .config
            .channels
            .iter()
            .any(|channel| channel.id.as_str() == bare);
        let source_is_direct = state.added_channels.read().ok().is_some_and(|added| {
            added
                .iter()
                .any(|channel| channel.channel.as_str() == bare && added_directly(state, channel))
        });
        if source_is_static || source_is_direct {
            let (code, detail) = if source_is_static {
                (
                    "channel_is_configured",
                    "that source is already a channel owned by the static configuration",
                )
            } else {
                (
                    "channel_already_present",
                    "that source is already a directly managed local channel",
                )
            };
            return Err(ApiError::new(StatusCode::CONFLICT, code, detail));
        }
        // The service the registration goes to, checked before anything is created upstream:
        // the one named, or the one the router would choose.
        if multi {
            let registrar = named.map_or_else(
                || state.providers.registrar_key(source),
                |entry| Some(entry.key.as_str()),
            );
            if let Some(key) = registrar {
                refuse_shared_namespace(state, key)?;
                if let Some(entry) = state.providers.entry(key) {
                    service = entry.client.provider_name().to_owned();
                    discord_itself = entry.client.is_discord_itself();
                }
            }
        }
        let qualified = match named {
            Some(entry) if written.is_none() => format!("{}:{bare}", entry.key),
            _ => source.to_owned(),
        };
        // `#2797 vibe-talk-channel-add-state`. The lookup is one try too (`try_once`): a client
        // gives up at its first rate limit instead of waiting and sending again on its own, so the
        // add's one wait below is the only one it makes. It is still SENT while the service is
        // limiting other reads (a hurried read would be paused unsent then, and a thread link,
        // whose lookup reads the thread, could never be added). Nothing is registered yet, so a
        // limit here has nothing to undo.
        match crate::read_reason::try_once(state.chat.register_channel(&qualified, label)).await {
            Ok(registered) => Some(registered),
            Err(error) => {
                let Some(asked) = error.retry_after() else {
                    return Err(ApiError::from(error));
                };
                let refusal = channel_check_unchecked(&service, false, Some(asked));
                if let Some(wait) = may_wait
                    .then(|| add_check_wait(started.elapsed(), Some(asked)))
                    .flatten()
                {
                    return Ok(AddAttempt::WaitThenAgain(wait, refusal));
                }
                return Err(refusal);
            }
        }
    } else {
        if request.source.present {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                "channel_registration_unsupported",
                format!(
                    "{service} requires a channel id through this chat adapter; channel links and provider references are not supported"
                ),
            ));
        }
        None
    };

    let id = match registered.as_ref() {
        Some(channel) => channel.id.as_str(),
        None => request
            .id
            .value
            .as_deref()
            .map(str::trim)
            .unwrap_or_default(),
    };
    // Which provider owns the channel, and the namespace that records it across a restart. A
    // managed registration was bound to its provider by the router; a direct id belongs to the
    // service named, or else to the deployment's default provider.
    let provider_key = match registered.as_ref() {
        Some(channel) => state.providers.key_for(&channel.id),
        None => named.map_or_else(
            || state.config.default_provider_key().map(str::to_owned),
            |entry| Some(entry.key.clone()),
        ),
    };
    if let Some(entry) = provider_key
        .as_deref()
        .and_then(|key| state.providers.entry(key))
    {
        service = entry.client.provider_name().to_owned();
        discord_itself = entry.client.is_discord_itself();
    }
    // Among several providers every addition records its provider's namespace: it is what says
    // which provider owns the channel when the routes are next derived, which this route does
    // itself once the channel is stored. `#355 provider-grouped-channels`.
    let registration_provider = if managed || multi {
        state.registration_namespace(provider_key.as_deref())
    } else {
        None
    };
    let registration_provider = registration_provider.as_deref();
    // A direct id is a Discord snowflake, unless the named service is certain the id is its own
    // (a Slack channel id, for a Slack that does not register channels). Only a bare id: a service
    // is certain of its own links too, and a link is not an id.
    let direct_id = |id: &str| {
        id.chars().all(|c| c.is_ascii_digit())
            || (id.chars().all(|c| c.is_ascii_alphanumeric())
                && named
                    .is_some_and(|entry| entry.client.claims_source(id) == SourceClaim::Certain))
    };
    if id.is_empty() || (!managed && !direct_id(id)) {
        let wanted = if named.is_some() {
            "its own channel id, not a link,"
        } else {
            "a numeric channel id"
        };
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "invalid_channel_id",
            format!(
                "{service} requires {wanted} through this chat adapter. Ask the deployment operator for the channel ID."
            ),
        ));
    }
    if let Some(configured) = hidden_configured(state, id) {
        // The same as a hidden source above: a direct id, or a link that resolved to one. The
        // file's label and write policy stand, not the ones in this request, because the file is
        // what owns the channel. A registration the bridge just answered is left alone for the
        // reason given below: the id is owned outside this transaction, so nothing here may
        // delete it upstream. A direct add that holds no lifecycle lock yet takes it here so that
        // showing the channel cannot interleave with a concurrent hide.
        let _hide_lifecycle = if lifecycle.is_some() {
            None
        } else {
            Some(state.channel_registration_lock.lock().await)
        };
        unhide_configured_channel(state, &configured.id).await?;
        return Ok(AddAttempt::Answered(
            channel_list_answer(state, configured).await,
        ));
    }
    if state
        .config
        .channels
        .iter()
        .any(|channel| channel.id.as_str() == id)
    {
        // A colliding id is already owned outside this registration transaction. Never issue a
        // compensating DELETE for it, even if the bridge incorrectly claims it was just created.
        let (code, detail) = if managed {
            (
                "channel_is_configured",
                "this source resolves to a channel owned by the static configuration; managed registration cannot replace it",
            )
        } else {
            (
                "channel_already_present",
                "that channel is already in the list",
            )
        };
        return Err(ApiError::new(StatusCode::CONFLICT, code, detail));
    }
    // After the file's own channels, which belong to their configured provider whatever this
    // request names: showing a hidden one again needs no service, and is not an addition from the
    // app that a second account must be refused.
    if registered.is_none() && multi {
        let Some(key) = provider_key.as_deref() else {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                "provider_required",
                format!(
                    "this server reads {}, and none of them is the default; say which service the channel is on",
                    state.chat.provider_name()
                ),
            ));
        };
        refuse_shared_namespace(state, key)?;
    }
    let existing = state.added_channels.read().ok().and_then(|added| {
        added
            .iter()
            .find(|channel| channel.channel.as_str() == id)
            .cloned()
    });
    if existing
        .as_ref()
        .is_some_and(|channel| channel.registration_provider.as_deref() != registration_provider)
    {
        // As above, the colliding row belongs to another lifecycle. Do not let the new bridge's
        // `created` claim authorize deletion of that pre-existing channel id.
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "channel_already_present",
            "that channel is already in the list under a different registration policy",
        ));
    }

    let candidate = ChannelInfo {
        id: crate::model::ChannelId(id.to_owned()),
        label: label.to_owned(),
        writable: registered.as_ref().map_or_else(
            || request.writable.value.unwrap_or(false),
            |channel| channel.writable,
        ),
        alias: None,
        added: true,
        provider: provider_key.clone(),
        write_source: None,
    };
    let rollback_if_failed = if existing.is_none() {
        registered.as_ref()
    } else {
        None
    };
    // A direct addition among several providers reaches its provider only once bound to it. Every
    // refusal from here on goes through `rollback_registration`, whose re-derivation of the
    // routes drops the binding again. `#355 provider-grouped-channels`.
    if registered.is_none() && multi {
        if let Some(key) = provider_key.as_deref() {
            state
                .providers
                .bind_key(&candidate.id, key)
                .map_err(|error| {
                    ApiError::new(
                        StatusCode::CONFLICT,
                        "channel_already_present",
                        error.to_string(),
                    )
                })?;
        }
    }
    // The same read the startup check makes, against the one channel being added, as
    // the waiting person's own read and inside what is left of their patience: a check
    // queued behind the service's rate-limit budget must not hold them past it
    // (`#2949 vibe-talk-channel-add-slow-slack-timeout`).
    let check_budget = ADD_CHECK_PATIENCE
        .saturating_sub(ADD_CHECK_ANSWER_MARGIN)
        .saturating_sub(started.elapsed());
    let (diagnosis, asked) =
        crate::probe::probe_channel_with_wait(state.chat.as_ref(), &candidate, Some(check_budget))
            .await;
    if matches!(
        diagnosis,
        crate::probe::Diagnosis::RateLimited | crate::probe::Diagnosis::TimedOut(_)
    ) {
        // `#2797 vibe-talk-channel-add-state`. A rate limit proves nothing about the channel, and
        // the startup check's remedy for it is advice for an operator. The check is a one-try read
        // (the startup probe's priority), so a limit ends it at once, however short. Undone either
        // way; a short limit, on the first attempt, is waited out once by [`add_channel`] with
        // this attempt's lock released; a longer one is answered at once with its wait, and the
        // page asks again then. A check that ran out of the person's patience proves as
        // little, and is answered the same way (`#2949`).
        rollback_registration(state, rollback_if_failed).await;
        let refusal = channel_check_unchecked(
            &service,
            matches!(diagnosis, crate::probe::Diagnosis::TimedOut(_)),
            asked,
        );
        if let Some(wait) = may_wait
            .then(|| add_check_wait(started.elapsed(), asked))
            .flatten()
        {
            return Ok(AddAttempt::WaitThenAgain(wait, refusal));
        }
        return Err(refusal);
    }
    if !matches!(diagnosis, crate::probe::Diagnosis::Readable { .. }) {
        rollback_registration(state, rollback_if_failed).await;
        return Err(ApiError::new(
            StatusCode::BAD_GATEWAY,
            "channel_unreadable",
            // The PROBE'S own remedy, not a sentence written here. One explanation of "the bot
            // cannot see this channel", used by the startup check and by this route alike.
            diagnosis.remedy_for(&service, discord_itself),
        ));
    }

    let added_at_ms = existing.as_ref().map_or_else(
        || jiff::Timestamp::now().as_millisecond(),
        |channel| channel.added_at_ms,
    );
    if let Err(error) = state
        .store
        .add_channel(
            &candidate.id,
            &candidate.label,
            candidate.writable,
            registration_provider,
            added_at_ms,
        )
        .await
    {
        rollback_registration(state, rollback_if_failed).await;
        return Err(error.into());
    }
    // The store first, then the live list. Written the other way round, a store that refused would
    // leave a channel reachable until the next restart and then silently gone.
    let stored = crate::store::AddedChannel {
        channel: candidate.id.clone(),
        label: candidate.label.clone(),
        writable: candidate.writable,
        registration_provider: registration_provider.map(str::to_owned),
        added_at_ms,
    };
    if let Ok(mut added) = state.added_channels.write() {
        if let Some(current) = added
            .iter_mut()
            .find(|channel| channel.channel == stored.channel)
        {
            *current = stored;
        } else {
            added.push(stored);
        }
    }
    state.refresh_routes();
    tracing::info!(channel = %candidate.id, writable = candidate.writable, managed, provider = provider_key.as_deref().unwrap_or_default(), "channel added or reconciled in the app");
    Ok(AddAttempt::Answered(
        channel_list_answer(state, candidate).await,
    ))
}

/// How long a person adding a channel is kept waiting, in all, before the add answers.
/// `#2797 vibe-talk-channel-add-state`.
const ADD_CHECK_PATIENCE: std::time::Duration = std::time::Duration::from_secs(30);
/// What is kept back from [`ADD_CHECK_PATIENCE`] for the check after the wait, and the answer.
const ADD_CHECK_ANSWER_MARGIN: std::time::Duration = std::time::Duration::from_secs(5);
/// The shortest wait before checking again: a client holds a rate-limited method briefly even
/// when the service asked for no wait at all.
const ADD_CHECK_MIN_WAIT: std::time::Duration = std::time::Duration::from_millis(250);

/// The one wait an add makes before checking a rate-limited channel again, `elapsed` into the
/// add: as long as the service `asked` (at least [`ADD_CHECK_MIN_WAIT`]), and only when that, the
/// second check and the answer still fit in [`ADD_CHECK_PATIENCE`]. `None`: answer at once.
fn add_check_wait(
    elapsed: std::time::Duration,
    asked: Option<std::time::Duration>,
) -> Option<std::time::Duration> {
    let wait = asked.map_or(ADD_CHECK_MIN_WAIT, |asked| asked.max(ADD_CHECK_MIN_WAIT));
    (elapsed + wait + ADD_CHECK_ANSWER_MARGIN <= ADD_CHECK_PATIENCE).then_some(wait)
}

/// The refusal of an add whose check could not be made: 503, with the wait the service
/// asked for as `Retry-After` when it named one. One code for a rate limit and for a
/// check that ran out of the person's patience, because the page's one retry keys on
/// it and both prove nothing about the channel; the words say which it was. `#2797
/// vibe-talk-channel-add-state`, `#2949 vibe-talk-channel-add-slow-slack-timeout`.
fn channel_check_unchecked(
    service: &str,
    timed_out: bool,
    wait: Option<std::time::Duration>,
) -> ApiError {
    let error = ApiError::new(
        StatusCode::SERVICE_UNAVAILABLE,
        "channel_check_rate_limited",
        if timed_out {
            format!(
                "{service} did not answer in time, so the channel could not be checked. \
                 It was not added; try again in a moment."
            )
        } else {
            format!(
                "{service} is limiting how fast this app can read right now, so the channel could not \
                 be checked. It was not added; try again in a moment."
            )
        },
    );
    match wait {
        Some(wait) => error.with_retry_after(wait),
        None => error,
    }
}

async fn rollback_registration(
    state: &AppState,
    registered: Option<&crate::chat::RegisteredChannel>,
) {
    if let Some(registered) = registered.filter(|registration| registration.created) {
        if let Err(error) = state.chat.unregister_channel(&registered.id).await {
            tracing::warn!(channel = %registered.id, %error, "could not roll back channel registration");
        }
    }
    // A registration binds its channel to a provider before the probe can read it. Re-deriving
    // the routes from the allowlist drops that binding when the channel did not make it in.
    state.refresh_routes();
}

/// `DELETE /api/v1/channels/{channel_id}` — take a channel off the list.
///
/// TWO KINDS OF CHANNEL, TWO MEANINGS, ONE VERB FOR THE OWNER. `#199 removable-config-channels`.
/// One added in the app is forgotten: its row goes, and a managed registration is withdrawn
/// upstream. One from the configuration file is HIDDEN: this server never writes that file, so
/// deleting the channel would last until the next restart and then undo itself — the reason this
/// route used to refuse. Recording the hide in the store is what makes it last instead; the file
/// still says the channel exists, and `DELETE .../hidden` or adding it again brings it back.
///
/// Either way it stops being reachable, not only listed, because [`AppState::channel`] stops
/// answering for it. Hiding a configured channel touches nothing upstream. Without a store the
/// hide is refused by name rather than held in memory until the next restart, which would be the
/// same silent undo the old refusal existed to prevent.
///
/// Either way its cached summaries and thread sentences are deleted too, and its thread names
/// kept (`#208 persistent-cache`): a summary is a second at-rest copy of the channel's text, and
/// the channel is no longer on the list it was read under. A failure there is logged, not
/// returned: the channel is already off the list, and the age limit still collects them.
///
/// WRITE scope, and NO MCP TOOL, for the reason [`set_alias`] has none: the list is the owner's.
pub async fn remove_channel(
    State(state): State<AppState>,
    _scope: WriteScope,
    Path(channel_id): Path<String>,
) -> Result<Response, ApiError> {
    let _managed_lifecycle = state.channel_registration_lock.lock().await;
    if let Some(configured) = state.configured_channel(&channel_id) {
        // Idempotent: hiding one already hidden keeps the first instant and answers the same list,
        // so a retry after a lost answer is not an error.
        state
            .store
            .hide_channel(&configured.id, crate::store::now_ms())
            .await?;
        if let Ok(mut hidden) = state.hidden_channels.write() {
            hidden.insert(configured.id.clone());
        }
        state.refresh_routes();
        let summaries_deleted = ops::forget_channel_summaries(
            state.store.as_ref(),
            &state.thread_names,
            &configured.id,
        )
        .await;
        tracing::info!(
            channel = %channel_id,
            summaries_deleted,
            "configured channel hidden in the app"
        );
        return Ok(channel_list_answer(&state, configured).await);
    }
    let added_channel = state.added_channels.read().ok().and_then(|added| {
        added
            .iter()
            .find(|channel| channel.channel.as_str() == channel_id)
            .cloned()
    });
    let Some(added_channel) = added_channel else {
        return Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "unknown_channel",
            "that channel is not in the added-channel list",
        ));
    };
    if let Some(provider) = added_channel.registration_provider.as_deref() {
        if !state.providers.knows_namespace(provider) {
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                "channel_provider_mismatch",
                "that channel belongs to a different provider registration; restore its original bridge configuration before removing it",
            ));
        }
        // The bridge contract makes DELETE idempotent and answers 204 even when an earlier attempt
        // already removed the upstream registration. This ordering deliberately permits retry when
        // the upstream delete succeeds but the following local store write fails.
        state
            .chat
            .unregister_channel(&added_channel.channel)
            .await?;
    }
    state
        .store
        .remove_added_channel(&added_channel.channel)
        .await?;
    // `#1840`: a channel forgotten for good takes its synced drafts with it.
    // A hidden configured channel keeps them: unhiding brings the channel back.
    state
        .store
        .clear_channel_drafts(&added_channel.channel)
        .await?;
    if let Ok(mut added) = state.added_channels.write() {
        added.retain(|channel| channel.channel != added_channel.channel);
    }
    state.refresh_routes();
    let summaries_deleted = ops::forget_channel_summaries(
        state.store.as_ref(),
        &state.thread_names,
        &added_channel.channel,
    )
    .await;
    tracing::info!(channel = %channel_id, summaries_deleted, "channel removed in the app");
    Ok(channel_list_answer(
        &state,
        ChannelInfo {
            id: crate::model::ChannelId(channel_id),
            label: String::new(),
            writable: false,
            alias: None,
            added: true,
            provider: None,
            write_source: None,
        },
    )
    .await)
}

/// `DELETE /api/v1/channels/{channel_id}/hidden` — show a hidden configured channel again.
/// `#199 removable-config-channels`.
///
/// The one channel route that addresses a channel OUTSIDE the allowlist, and only ever one the
/// configuration file names: anything else is `unknown_channel`, so this cannot admit a channel
/// the operator never listed. Showing one that is not hidden answers the list as it stands.
///
/// WRITE scope, and NO MCP TOOL, the same as taking it off.
pub async fn show_channel(
    State(state): State<AppState>,
    _scope: WriteScope,
    Path(channel_id): Path<String>,
) -> Result<Response, ApiError> {
    let _managed_lifecycle = state.channel_registration_lock.lock().await;
    let Some(configured) = state.configured_channel(&channel_id) else {
        return Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "unknown_channel",
            "only a channel named in this server's configuration file can be taken off the list or put back",
        ));
    };
    unhide_configured_channel(&state, &configured.id).await?;
    Ok(channel_list_answer(&state, configured).await)
}

/// One document row of `GET /api/v1/documents`. `#628 documents-index-server`.
#[derive(Serialize)]
pub struct DocumentRow {
    /// Canonical document key.
    pub key: String,
    /// Document kind: `github_markdown`, `github_file`, `paste`, `google_doc`,
    /// `github_issue`, `github_gist`. `#1176 doc-kind-buckets`.
    pub kind: &'static str,
    /// Issue number, for `github_issue` rows; else null. `#1176 doc-kind-buckets`.
    pub issue_number: Option<u64>,
    /// Front-matter status, for fetched `github_issue` rows; else null.
    pub issue_status: Option<String>,
    /// The address as linked.
    pub url: String,
    /// Last path segment.
    pub file_name: String,
    /// Real title when fetched, else the link label, else the file name.
    pub title: String,
    /// Whether a fetched copy is in the bounded server cache.
    pub fetched: bool,
    /// Cached content version, when fetched.
    pub version: Option<String>,
    /// When the cached copy was fetched, in Unix milliseconds.
    pub fetched_ms: Option<i64>,
    /// Where the document lives now, when a moved fetch found it elsewhere.
    pub moved_to: Option<String>,
    /// How many messages link this document.
    pub mention_count: usize,
    /// First mention, in Unix milliseconds, when known.
    pub first_mentioned_ms: Option<i64>,
    /// Latest mention, in Unix milliseconds, when known.
    pub last_mentioned_ms: Option<i64>,
    /// Every mention, oldest first.
    pub mentions: Vec<crate::documents::Mention>,
    /// A fetch flight is running or queued for this document
    /// (`#2852 documents-held-first-paint`); present only while true.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub fetching: bool,
    /// The last failed flight's outcome, said in place (`#2852`);
    /// cleared on success or a new start.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fetch_error: Option<crate::contract::DocumentFetchError>,
}

fn document_row(state: &AppState, entry: &crate::documents::Entry) -> DocumentRow {
    document_row_scoped(state, entry, None)
}

/// One row under a channel scope (`#3417 docs-channel-filter`): its
/// mentions, their count and their times are that channel's alone, so a
/// document linked recently somewhere else doesn't sort as this channel's
/// newest, and React in this view answers a mention here.
fn document_row_scoped(
    state: &AppState,
    entry: &crate::documents::Entry,
    channel: Option<&str>,
) -> DocumentRow {
    let mentions: Vec<crate::documents::Mention> = entry
        .mentions
        .iter()
        .filter(|mention| channel.is_none_or(|channel| mention.channel_id == channel))
        .cloned()
        .collect();
    let cached = state.documents.cached(&entry.key);
    let fetch_state = state.documents.fetch_state(&entry.key);
    DocumentRow {
        key: entry.key.clone(),
        kind: entry.kind.as_str(),
        issue_number: (entry.kind == crate::documents::DocKind::GithubIssue)
            .then(|| crate::documents::issue_number_of(&entry.locator.path))
            .flatten(),
        issue_status: cached.as_ref().and_then(|c| c.issue_status.clone()),
        url: entry.locator.url.clone(),
        file_name: entry.file_name.clone(),
        title: cached
            .as_ref()
            .map_or_else(|| entry.display_name().to_owned(), |c| c.title.clone()),
        fetched: cached.is_some(),
        version: cached.as_ref().map(|c| c.version.clone()),
        fetched_ms: cached.as_ref().map(|c| c.fetched_ms),
        moved_to: cached.as_ref().and_then(|c| c.moved_to.clone()),
        mention_count: mentions.len(),
        first_mentioned_ms: mentions.iter().filter_map(|m| m.posted_ms).min(),
        last_mentioned_ms: mentions.iter().filter_map(|m| m.posted_ms).max(),
        mentions,
        fetching: fetch_state.fetching,
        fetch_error: fetch_state
            .fetch_error
            .map(|failure| crate::contract::DocumentFetchError {
                detail: failure.detail,
                at_ms: failure.at_ms,
            }),
    }
}

/// Query of `GET /api/v1/documents`.
#[derive(Deserialize)]
pub struct DocumentsQuery {
    /// At most this many rows (default 100, at most 500).
    pub limit: Option<usize>,
    /// Only documents last mentioned before this Unix millisecond.
    pub before_ms: Option<i64>,
    /// Only documents mentioned in this channel.
    pub channel: Option<String>,
    /// Sync cursor: return what changed since this fold revision.
    pub since_revision: Option<u64>,
    /// The other half of that cursor (`#3467` cold review): the
    /// `classification_digest` the answer at `since_revision` carried.
    /// A digest that doesn't match this snapshot's — or none at all —
    /// resyncs whole, because classification moves without the fold
    /// moving and a revision can't say which keys it moved.
    pub classification_digest: Option<String>,
}

/// `GET /api/v1/documents` — the fold, in mention order (newest last).
/// READ scope; the read path reads only the cached fold, never a scan.
/// The payload is the same record the page keeps locally: its `revision`
/// versions it, and `since_revision` syncs newer state onto the local copy.
/// More state only enriches the local view; HTTP answers stay `no-store`
/// like every `/api/` answer (`#223`), so the local copy is the page's.
///
/// System mentions never list (`#3467`), and no flag asks for them: a
/// document only a definition answer linked isn't reading the owner
/// did, while one ordinary conversation linked stands with the
/// infrastructure stripped. Both answers describe one snapshot of the
/// fold, captured before classification's awaited reads, and carry its
/// `classification_digest` beside the revision. A sync whose digest
/// matches sends the fold's own changes; one whose digest doesn't —
/// a title arrived, the owner joined, a thread was renamed away, or the
/// cursor predates the field — resyncs whole, since sending only today's
/// classed keys would always miss yesterday's.
pub async fn list_documents(
    State(state): State<AppState>,
    scope: ReadScope,
    Query(query): Query<DocumentsQuery>,
) -> Result<Response, ApiError> {
    let body = if let Some(since) = query.since_revision {
        let sync = ops::document_sync(
            &state,
            scope.0,
            since,
            query.classification_digest.as_deref(),
        )
        .await?;
        serde_json::json!({
            "revision": sync.revision,
            "classification_digest": sync.classification_digest,
            "changed": sync.changed.iter().map(|e| document_row(&state, e)).collect::<Vec<_>>(),
            "deleted": sync.deleted,
            "truncated": sync.truncated,
            "total": sync.total,
        })
    } else {
        let view = ops::document_view(&state, scope.0).await?;
        let limit = query.limit.unwrap_or(100).clamp(1, 500);
        let channel = query.channel.as_deref();
        // When this scope last linked an entry (`#3417`): the channel's own
        // mention time orders the list and pages it, as the global one does
        // for every channel.
        let scoped_last = |entry: &crate::documents::Entry| {
            entry
                .mentions
                .iter()
                .filter(|mention| channel.is_none_or(|channel| mention.channel_id == channel))
                .filter_map(|mention| mention.posted_ms)
                .max()
        };
        let mut entries = view.entries;
        if let Some(channel) = channel {
            entries.retain(|e| e.mentions.iter().any(|m| m.channel_id == channel));
            entries.sort_by(|a, b| {
                scoped_last(a)
                    .unwrap_or(i64::MIN)
                    .cmp(&scoped_last(b).unwrap_or(i64::MIN))
                    .then_with(|| a.key.cmp(&b.key))
            });
        }
        if let Some(before) = query.before_ms {
            entries.retain(|e| scoped_last(e).is_some_and(|ms| ms < before));
        }
        let total = entries.len();
        let start = total.saturating_sub(limit);
        let documents: Vec<DocumentRow> = entries[start..]
            .iter()
            .map(|e| document_row_scoped(&state, e, channel))
            .collect();
        serde_json::json!({
            "documents": documents,
            "total": total,
            "revision": view.revision,
            "classification_digest": view.classification_digest,
        })
    };
    Ok(Json(body).into_response())
}

/// `GET /api/v1/documents/{key}` — one document, with content when fetched.
/// READ scope. The key is percent-decoded by the router.
pub async fn get_document(
    State(state): State<AppState>,
    _scope: ReadScope,
    Path(key): Path<String>,
) -> Result<Response, ApiError> {
    let entry = state.documents.index.get(&key).ok_or_else(|| {
        ApiError::new(
            StatusCode::NOT_FOUND,
            "unknown_document",
            "no such document",
        )
    })?;
    let cached = state.documents.cached(&key);
    Ok(Json(serde_json::json!({
        "document": document_row(&state, &entry),
        "content": cached.as_ref().map(|c| c.content.clone()),
        "outline": cached.as_ref().map(|c| c.outline.clone()).unwrap_or_default(),
    }))
    .into_response())
}

/// Query of `GET /api/v1/documents/search`.
#[derive(Deserialize)]
pub struct DocumentSearchQuery {
    /// The query, in the shared search language.
    pub q: Option<String>,
    /// At most this many hits (default 20, at most 50).
    pub limit: Option<usize>,
    /// Only documents mentioned in this channel (`#3417 docs-channel-filter`).
    pub channel: Option<String>,
}

/// `GET /api/v1/documents/search?q=...` — search the FETCHED documents only
/// (`#1266 documents-search`): the message search's language and matching
/// (`crate::search_query`) over each cached copy's title plus body. READ
/// scope, as the list. The answer's `searched` counts the fetched copies
/// examined, so the bounded cache's reach is stated, never silent.
pub async fn search_documents(
    State(state): State<AppState>,
    scope: ReadScope,
    Query(query): Query<DocumentSearchQuery>,
) -> Result<Response, ApiError> {
    let text = query.q.unwrap_or_default();
    if text.chars().count() > crate::server_search::MAX_QUERY_CHARS {
        return Err(ApiError::bad_request("query too long"));
    }
    let parsed = crate::search_query::parse(&text);
    if parsed.is_empty() {
        return Err(ApiError::bad_request("give a search query"));
    }
    // `#3467`: only copies a reader may see are examined, so a
    // definition answer's source can't surface here either.
    let found = ops::search_documents_visible(
        &state,
        scope.0,
        &parsed,
        query.limit.unwrap_or(20),
        query.channel.as_deref(),
    )
    .await?;
    Ok(Json(serde_json::json!({
        "hits": found.hits.iter().map(|hit| serde_json::json!({
            "key": hit.key,
            "title": hit.title,
            "kind": hit.kind.as_str(),
            "fetched_ms": hit.fetched_ms,
            "title_match": hit.title_match,
            "snippet": hit.snippet,
            "snippet_start": hit.snippet_start,
        })).collect::<Vec<_>>(),
        "searched": found.searched,
        "terms": found.terms,
        "untrusted_content_notice": crate::untrusted::NOTICE,
    }))
    .into_response())
}

/// Body of the document fetch routes.
#[derive(Deserialize)]
pub struct FetchDocumentBody {
    /// Document key to fetch.
    pub key: Option<String>,
    /// How many recent unfetched documents to fetch (fetch-recent; 1 to 20).
    pub limit: Option<usize>,
    /// Replace a cached copy with the newest version (the update chip's tap).
    /// Without it, fetching a cached document is idempotent and returns it.
    pub refresh: Option<bool>,
    /// Await the fetch and answer with its outcome, as every caller did
    /// before `#2852 documents-held-first-paint`. Absent (the page's
    /// call): the fetch starts behind the answer, which carries the
    /// held state at once. A caller already under the server's own tool
    /// reason always waits (no tool fetches today: the document tools and
    /// speech prepare read the held copy; this keeps it that way).
    pub wait: Option<bool>,
}

fn fetch_error(error: crate::documents::FetchError) -> ApiError {
    match error {
        crate::documents::FetchError::Unsupported(kind) => ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "document_not_fetchable",
            format!("no fetcher for {kind} documents yet"),
        ),
        crate::documents::FetchError::Failed(detail) => {
            ApiError::new(StatusCode::BAD_GATEWAY, "document_fetch_failed", detail)
        }
        // This server's own answer for a stalled upstream (`#2241`): JSON,
        // naming the upstream, before any front end's timeout can answer
        // with its own error page instead.
        crate::documents::FetchError::TimedOut(detail) => ApiError::new(
            StatusCode::GATEWAY_TIMEOUT,
            "document_fetch_timeout",
            detail,
        ),
        // The flight stored nothing: the document left the index
        // mid-flight (`#2852`), so the waiter gets the same refusal
        // an unindexed key gets — never fetched metadata.
        crate::documents::FetchError::StoredNothing => ApiError::new(
            StatusCode::NOT_FOUND,
            "unknown_document",
            "no such document",
        ),
    }
}

/// `POST /api/v1/documents/fetch` — fetch one document on demand.
/// WRITE scope: fetching spends the deployment's credentials.
pub async fn fetch_document(
    State(state): State<AppState>,
    _scope: WriteScope,
    Json(body): Json<FetchDocumentBody>,
) -> Result<Response, ApiError> {
    let key = body
        .key
        .filter(|k| !k.trim().is_empty())
        .ok_or_else(|| ApiError::bad_request("give a document key"))?;
    if state.documents.index.get(&key).is_none() {
        // Admission (`#1081 documents-relative-links`): a document followed
        // from another document may never have been mentioned in chat. A key
        // that canonicalises under this deployment's recognised kinds
        // registers (mention-less) and fetches below; anything else is
        // refused and never indexed. Fetching still spends the deployment's
        // credentials, so this stays behind the WRITE scope above — a read
        // token is refused by the extractor before any of this runs.
        if state.documents.index.register_key(&key).is_none() {
            return Err(ApiError::bad_request(
                "not a document key this server can fetch",
            ));
        }
    }
    // `#2852 documents-held-first-paint`: a page caller's fetch
    // starts behind the answer (the held state at once, the flight
    // single-flighted, its outcome by document event); `wait: true`
    // and tool-scope callers keep the synchronous answer verbatim.
    let wait = body.wait.unwrap_or(false)
        || crate::read_reason::ReadReason::current() == crate::read_reason::ReadReason::Tool;
    if !wait {
        let answer = state
            .documents
            .start_fetch(&key, body.refresh.unwrap_or(false))
            .map_err(fetch_error)?;
        return Ok(Json(serde_json::json!({
            "key": key,
            "fetching": answer.fetching,
            "held": answer.held.as_ref().map(|held| serde_json::json!({
                "version": held.version,
                "fetched_ms": held.fetched_ms,
            })),
        }))
        .into_response());
    }
    let fetched = if body.refresh.unwrap_or(false) {
        state.documents.fetch_one_refresh(&key).await
    } else {
        state.documents.fetch_one(&key).await
    }
    .map_err(fetch_error)?;
    Ok(Json(serde_json::json!({
        "fetched": [{
            "key": fetched.key,
            "title": fetched.title,
            "version": fetched.version,
            "fetched_ms": fetched.fetched_ms,
        }],
    }))
    .into_response())
}

/// `POST /api/v1/documents/fetch-recent` — fetch the most recent unfetched
/// documents (at most 20). WRITE scope, as [`fetch_document`].
pub async fn fetch_recent_documents(
    State(state): State<AppState>,
    _scope: WriteScope,
    Json(body): Json<FetchDocumentBody>,
) -> Result<Response, ApiError> {
    // `#2852`: the batch answers at once with its attempt list; the
    // flights run sequentially behind it. `wait: true` and
    // tool-scope callers keep the synchronous batch.
    // `#3467`: the batch chooses from what a reader may see, so it
    // neither spends credentials on a document only infrastructure
    // linked nor names one in its attempts. An explicit fetch by key
    // stays exactly as it was.
    let entries = ops::document_view(&state, Scope::Write).await?.entries;
    if !body.wait.unwrap_or(false)
        && crate::read_reason::ReadReason::current() != crate::read_reason::ReadReason::Tool
    {
        let attempts = state.documents.start_fetch_recent(
            body.limit.unwrap_or(crate::documents::MAX_FETCH_RECENT),
            entries,
        );
        let rows: Vec<_> = attempts
            .iter()
            .map(|attempt| serde_json::json!({ "key": attempt.key, "state": attempt.state }))
            .collect();
        return Ok(Json(serde_json::json!({ "attempts": rows })).into_response());
    }
    let fetched = state
        .documents
        .fetch_recent(
            body.limit.unwrap_or(crate::documents::MAX_FETCH_RECENT),
            entries,
        )
        .await;
    let rows: Vec<_> = fetched
        .iter()
        .map(|f| {
            serde_json::json!({
                "key": f.key, "title": f.title, "version": f.version,
                "fetched_ms": f.fetched_ms,
            })
        })
        .collect();
    Ok(Json(serde_json::json!({ "fetched": rows })).into_response())
}

/// `GET /api/v1/documents/{key}/freshness` — whether the source holds a newer
/// version than the cached one. WRITE scope: checking spends the deployment's
/// credentials (and may run the paste command), as fetching does. Best effort.
pub async fn document_freshness(
    State(state): State<AppState>,
    _scope: WriteScope,
    Path(key): Path<String>,
) -> Result<Response, ApiError> {
    if state.documents.index.get(&key).is_none() {
        return Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "unknown_document",
            "no such document",
        ));
    }
    let freshness = state.documents.freshness(&key).await.map_err(fetch_error)?;
    Ok(Json(freshness).into_response())
}

/// `DELETE /api/v1/documents/cache` — drop every fetched copy (the index of
/// linked documents stays). WRITE scope. Answers how many were held.
pub async fn clear_documents_cache(
    State(state): State<AppState>,
    _scope: WriteScope,
) -> Result<Response, ApiError> {
    let cleared = state.documents.cache_len();
    state.documents.clear_cache();
    Ok(Json(serde_json::json!({ "cleared": cleared })).into_response())
}

/// What document read-aloud asks for, beside the key in its path.
#[derive(Debug, Deserialize)]
pub struct PrepareDocumentSpeechRequest {
    /// The pace the reader has chosen, if they have chosen one.
    pub speed: Option<f64>,
    /// The voice the reader has chosen in Settings, for a provider with a
    /// catalogue. `#552 wit-tts-provider`.
    pub voice: Option<String>,
}

/// A Discuss summary's read key (`#1501`), parsed: its scope and the saved
/// summary's generation. The page builds `discuss:<channel>|<thread>|<ms>`
/// (`discussReadKey`); a thread id never carries `|`, so the first and last
/// separators bound it.
fn parse_discuss_read_key(key: &str) -> Option<(String, String, i64)> {
    let rest = key.strip_prefix("discuss:")?;
    let (channel, rest) = rest.split_once('|')?;
    let (thread, created) = rest.rsplit_once('|')?;
    if channel.is_empty() {
        return None;
    }
    let created_ms: i64 = created.parse().ok()?;
    Some((channel.to_owned(), thread.to_owned(), created_ms))
}

/// The saved words for a Discuss read key (`#1530`): the current summary of
/// the scope's record, a superseded timeline summary with that generation,
/// or — for a generation not named yet (0, a fresh Summarize before its
/// record redraw) — the current summary. None where the record holds no
/// summary by that name.
async fn discuss_summary_text(
    state: &AppState,
    channel: &str,
    thread: &str,
    created_ms: i64,
) -> Option<String> {
    let record = state
        .store
        .discuss_record(&crate::model::ChannelId(channel.to_owned()), thread)
        .await
        .ok()??;
    let current = record.current_summary.as_ref();
    if created_ms == 0 {
        return current.map(|summary| summary.text.clone());
    }
    if let Some(summary) = current.filter(|summary| summary.created_ms == created_ms) {
        return Some(summary.text.clone());
    }
    record.timeline.iter().find_map(|entry| match entry {
        crate::contract::DiscussEntry::Summary { summary } if summary.created_ms == created_ms => {
            Some(summary.text.clone())
        }
        _ => None,
    })
}

/// `POST /api/v1/documents/{key}/speech/prepare` — mint a speech ticket for a
/// cached document, as [`prepare_speech`] mints one per channel message.
/// READ scope; the key is percent-decoded by the router, as in [`get_document`].
///
/// The text spoken is the server's cached copy, never anything the caller
/// sends: a ticket names text this server chose, which is what keeps a
/// caller's arbitrary text from spending the vendor through the ticket. A
/// document this server has not fetched, or one with nothing speakable in it,
/// is simply absent from `prepared`, as an unresolved message id is;
/// preparing never fetches. `#1039 documents-read-parity`.
///
/// A Discuss summary (`#1501`) rides this same route under a `discuss:` key
/// that is never a Documents key (`#1530 discuss-summary-cloud-read-404`):
/// its words are the summary this server saved in the scope's Discuss
/// record, looked up by scope and generation, so a read after a reload or a
/// close/reopen — which derives the same key from the same record — speaks
/// the same saved words. A Discuss key naming no saved summary is
/// `unknown_discuss_summary`, never `unknown_document`.
pub async fn prepare_document_speech(
    State(state): State<AppState>,
    SpeechScope(_caller): SpeechScope,
    Path(key): Path<String>,
    Json(request): Json<PrepareDocumentSpeechRequest>,
) -> Result<Json<PrepareSpeechResponse>, ApiError> {
    let preparation_began = std::time::Instant::now();
    if state.speech.describe().playback == crate::speech::Playback::Browser {
        return Err(SpeechError::BrowserPlaybackRequired.into());
    }
    let discuss = parse_discuss_read_key(&key);
    let discuss_text = match &discuss {
        Some((channel, thread, created_ms)) => Some(
            discuss_summary_text(&state, channel, thread, *created_ms)
                .await
                .ok_or_else(|| {
                    ApiError::new(
                        StatusCode::NOT_FOUND,
                        "unknown_discuss_summary",
                        "no saved Discuss summary for this scope",
                    )
                })?,
        ),
        None => None,
    };
    if discuss.is_none() && state.documents.index.get(&key).is_none() {
        return Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "unknown_document",
            "no such document",
        ));
    }
    // Best effort, as channel preparation: transport and session readiness
    // move ahead of the tap, and a failure still belongs to playback.
    let _warm_up_started = state
        .read_ahead
        .start_warm_up(std::sync::Arc::clone(&state.speech));
    let content = match discuss_text {
        Some(text) => text,
        None => {
            let Some(cached) = state.documents.cached(&key) else {
                return Ok(Json(PrepareSpeechResponse {
                    prepared: Vec::new(),
                    expires_in_seconds: crate::speech_tickets::TICKET_TTL.as_secs(),
                }));
            };
            // `#2004`: an issue is drawn and cut from its body alone (the
            // reader's header carries the front matter), so its speech is
            // cut from that body too — never the YAML, and with block
            // indices that name the drawn blocks.
            let is_issue = state
                .documents
                .index
                .get(&key)
                .is_some_and(|entry| entry.kind == crate::documents::DocKind::GithubIssue);
            if is_issue {
                crate::documents::issue_body(&cached.content).to_owned()
            } else {
                cached.content
            }
        }
    };
    let now = jiff::Timestamp::now().as_millisecond();
    let said = crate::speakable::for_speech_configured(
        &content,
        now,
        &state.config.timezone,
        &state.config.speakable.internal_link_hosts,
    );
    if said.trim().is_empty() {
        return Ok(Json(PrepareSpeechResponse {
            prepared: Vec::new(),
            expires_in_seconds: crate::speech_tickets::TICKET_TTL.as_secs(),
        }));
    }
    // `#3398 highlighted-paragraph-hold`: a document is cut with the reader's own block model,
    // at any size, so element N is drawn block N. It used to go through the channel renderer,
    // which past 16 KiB answers blank-line runs and left a long read hundreds of blocks behind
    // the body. A Discuss summary keeps that cut, because chat rendering is what drew it.
    let blocks = if discuss.is_some() {
        spoken_blocks_for(
            &content,
            crate::render::Markup::default(),
            &[],
            now,
            &state.config.timezone,
            &state.config.speakable.internal_link_hosts,
        )
    } else {
        spoken_source_blocks(
            crate::render::document_source_blocks(&content),
            &[],
            now,
            &state.config.timezone,
            &state.config.speakable.internal_link_hosts,
        )
    };
    let preparation_ms = millis(preparation_began.elapsed());
    let described = blocks
        .iter()
        .map(|block| PreparedBlock {
            kind: block.kind,
            spoken: !block.said.trim().is_empty(),
            chars: block.said.trim().chars().count(),
            element: block.element,
            piece: block.piece,
            pieces: block.pieces,
        })
        .collect();
    let ticket = state.speech_tickets.mint(crate::speech_tickets::Prepared {
        channel: String::new(),
        message: key.clone(),
        said,
        blocks: blocks.into_iter().map(|block| block.said).collect(),
        speed: state.speech.describe().pace(request.speed),
        voice: request
            .voice
            .as_deref()
            .map(str::trim)
            .filter(|voice| !voice.is_empty())
            .map(str::to_owned),
        observation: crate::speech_tickets::fresh_observation(),
        preparation_ms,
    });
    Ok(Json(PrepareSpeechResponse {
        prepared: vec![PreparedSpeech {
            message_id: key,
            url: format!("/api/v1/speech/{ticket}"),
            blocks: described,
        }],
        expires_in_seconds: crate::speech_tickets::TICKET_TTL.as_secs(),
    }))
}

#[cfg(test)]
mod add_check_wait_tests {
    use super::{add_check_wait, ADD_CHECK_MIN_WAIT};
    use std::time::Duration;

    #[test]
    fn an_add_waits_once_only_for_a_limit_that_fits_the_persons_wait() {
        // `#2797 vibe-talk-channel-add-state`.
        let secs = Duration::from_secs;
        assert_eq!(add_check_wait(secs(0), Some(secs(3))), Some(secs(3)));
        assert_eq!(
            add_check_wait(secs(0), Some(Duration::ZERO)),
            Some(ADD_CHECK_MIN_WAIT)
        );
        assert_eq!(add_check_wait(secs(0), None), Some(ADD_CHECK_MIN_WAIT));
        // 30 s in all, 5 of them kept for the second check and the answer.
        assert_eq!(add_check_wait(secs(0), Some(secs(25))), Some(secs(25)));
        assert_eq!(add_check_wait(secs(0), Some(secs(26))), None);
        assert_eq!(add_check_wait(secs(20), Some(secs(5))), Some(secs(5)));
        assert_eq!(
            add_check_wait(secs(20), Some(secs(6))),
            None,
            "the time already spent counts"
        );
        assert_eq!(add_check_wait(secs(0), Some(secs(600))), None);
    }
}

#[cfg(test)]
mod transcript_exclusion_tests {
    use super::{
        exclude_classed, merged_cited_addresses, system_wanted, ActivityQuery, CountQuery,
        DigestQuery, LimitQuery, Query, RecapQuery, ResolveRequest,
    };
    use crate::classification::Classification;
    use crate::glossary_resolver::search_reached;
    use crate::model::ChannelId;
    use crate::threads::{TimelineDelta, TimelinePage, TimelineView};

    async fn class_of(page: &TimelinePage) -> Classification {
        let mut classification = Classification::empty(&ChannelId("C1".to_owned()));
        classification
            .observe_page(&crate::store::fake::FakeStore::new(), page, false)
            .await
            .expect("derived");
        classification
    }

    fn weekly(id: &str) -> crate::model::Message {
        let mut message = classed(&crate::system_threads::glossary_definition_title(
            "2026-12-21",
        ));
        message.id = crate::model::MessageId(id.to_owned());
        let thread = message.thread.as_mut().expect("a thread");
        thread.class = None;
        thread.id = "weekly".to_owned();
        thread.root_message_id = Some(crate::model::MessageId(id.to_owned()));
        message
    }

    fn classed(content: &str) -> crate::model::Message {
        let mut message = crate::cache::fixtures::message("m1", "agent", content, 1_000);
        message.thread = Some(crate::threads::MessageThread {
            class: Some(crate::transcripts::ThreadClass {
                agent: "coordx".to_owned(),
                team: None,
                day: "2026-11-15".to_owned(),
                source: crate::transcripts::ClassSource::Metadata,
            }),
            system: None,
            hue: None,
            display_name: None,
            summary: None,
            id: "1700.0001".to_owned(),
            root_message_id: None,
            is_root: true,
            broadcast: false,
            reply_count: Some(2),
            reply_count_exact: true,
            unread_count: None,
            unread_exact: false,
            last_reply_at: None,
            last_reply_author: None,
            last_reply_author_id: None,
            last_reply_excerpt: None,
            participants: Vec::new(),
            participants_more: 0,
            pinned: None,
            root_done: None,
            replies_done: None,
            binding: None,
        });
        message
    }

    #[tokio::test]
    async fn transcripts_leave_every_raw_feed_view() {
        // `#1608`: Main/Flat drop their messages, Threads drops the summary,
        // and a direct Thread read answers empty. `#3453` gives that read the
        // classification-pending clearing whole, where it used to leave its
        // paging fields standing.
        let plain = crate::cache::fixtures::message("m0", "owner", "hello", 500);
        for view in [TimelineView::Main, TimelineView::Flat] {
            let mut page = TimelinePage {
                messages: vec![plain.clone(), classed("thinking")],
                settled_below_ms: Some(900),
                ..TimelinePage::default()
            };
            let classification = class_of(&page).await;
            exclude_classed(&mut page, view, &classification, true, None);
            assert_eq!(
                page.messages.len(),
                1,
                "shown system never shows a transcript"
            );
            assert_eq!(page.messages[0].content, "hello");
            assert_eq!(
                page.settled_below_ms,
                Some(900),
                "no page holds a transcript, so deletion detection stays on"
            );
        }
        let mut page = TimelinePage {
            messages: vec![classed("thinking")],
            has_more: true,
            next_before: Some("older".to_owned()),
            next_after: Some("forward".to_owned()),
            settled_below_ms: Some(900),
            older_pending: true,
            ..TimelinePage::default()
        };
        let classification = class_of(&page).await;
        exclude_classed(
            &mut page,
            TimelineView::Thread,
            &classification,
            false,
            Some("1700.0001"),
        );
        assert!(page.messages.is_empty() && page.thread.is_none());
        assert!(!page.has_more && !page.older_pending);
        assert_eq!(
            (page.next_before, page.next_after, page.settled_below_ms),
            (None, None, None)
        );
        assert!(page.notice.is_some());
    }

    #[tokio::test]
    async fn a_hidden_system_row_costs_the_settled_instant_and_a_shown_one_doesnt() {
        // `#3453`, the map's contract over the scout's preference: the answer
        // must not tell a page a held system row is gone because the flag was
        // off, even though that disables deletion detection while the weekly
        // thread sits in the newest page.
        assert!(system_wanted(Some(true)));
        assert!(!system_wanted(None) && !system_wanted(Some(false)));
        let plain = crate::cache::fixtures::message("m0", "owner", "hello", 500);
        let page = || TimelinePage {
            messages: vec![plain.clone(), weekly("m2")],
            settled_below_ms: Some(900),
            next_before: Some("raw-cursor".to_owned()),
            delta: Some(TimelineDelta {
                more: false,
                complete: true,
                deleted: vec![
                    crate::model::MessageId("m2".to_owned()),
                    crate::model::MessageId("m0".to_owned()),
                ],
                removed_threads: vec!["weekly".to_owned(), "ordinary".to_owned()],
            }),
            ..TimelinePage::default()
        };
        let mut hidden = page();
        let classification = class_of(&hidden).await;
        classification.stamp_page(&mut hidden);
        exclude_classed(
            &mut hidden,
            TimelineView::Main,
            &classification,
            false,
            None,
        );
        assert_eq!(hidden.messages.len(), 1);
        assert_eq!(hidden.settled_below_ms, None);
        assert_eq!(
            hidden.next_before.as_deref(),
            Some("raw-cursor"),
            "cursors stay raw"
        );
        let delta = hidden.delta.expect("a delta");
        assert_eq!(delta.removed_threads, ["ordinary"]);
        assert_eq!(
            delta
                .deleted
                .iter()
                .map(|id| id.as_str())
                .collect::<Vec<_>>(),
            ["m0"],
            "the excluded root goes; a deleted reply can't be placed"
        );

        let mut shown = page();
        classification.stamp_page(&mut shown);
        exclude_classed(&mut shown, TimelineView::Main, &classification, true, None);
        assert_eq!(shown.messages.len(), 2);
        assert_eq!(shown.settled_below_ms, Some(900));
        assert!(
            shown.messages[1]
                .thread
                .as_ref()
                .is_some_and(|thread| thread.system.is_some()),
            "shown where it stands, and marked"
        );
    }

    #[tokio::test]
    async fn a_hidden_system_thread_answers_empty_by_the_id_that_was_asked_for() {
        // `#3453`: the rows carry no stamp here, as a cached copy's wouldn't, so
        // the requested id is what decides.
        let mut page = TimelinePage {
            messages: vec![weekly("m2")],
            has_more: true,
            next_before: Some("older".to_owned()),
            ..TimelinePage::default()
        };
        let classification = class_of(&page).await;
        // A copy whose rows lost the thread altogether.
        page.messages[0].thread = None;
        exclude_classed(
            &mut page,
            TimelineView::Thread,
            &classification,
            false,
            Some("weekly"),
        );
        assert!(page.messages.is_empty() && !page.has_more);
        assert_eq!(page.next_before, None);
        assert!(
            page.notice
                .as_deref()
                .is_some_and(|notice| notice.contains("Show system messages")),
            "{:?}",
            page.notice
        );
    }

    #[test]
    fn the_tool_and_recap_routes_declare_the_flag_in_the_one_spelling() {
        // `#3468`: the generated tool CLI builds these requests from the
        // manifest, so an argument a struct doesn't declare falls on the
        // floor without a word. Each window route declares it, absent
        // means hidden, and `=1` is refused rather than read as true. The
        // digest's `width` rides its own struct now, while the reads that
        // name one message keep `LimitQuery` and ignore the flag as they
        // ignore any parameter they don't declare.
        let query = |text: &str| text.parse::<axum::http::Uri>().expect("a URI");
        let digest = Query::<DigestQuery>::try_from_uri(&query(
            "/digest?limit=5&width=80&include_system=true",
        ))
        .expect("the digest query parses")
        .0;
        assert_eq!((digest.limit, digest.width), (Some(5), Some(80)));
        assert!(system_wanted(digest.include_system));
        assert!(system_wanted(
            Query::<ActivityQuery>::try_from_uri(&query("/activity?include_system=true"))
                .expect("the activity query parses")
                .0
                .include_system
        ));
        assert!(system_wanted(
            Query::<CountQuery>::try_from_uri(&query("/count?cap=3&include_system=true"))
                .expect("the count query parses")
                .0
                .include_system
        ));
        assert!(system_wanted(
            Query::<RecapQuery>::try_from_uri(&query("/recap?hours=24&include_system=true"))
                .expect("the recap query parses")
                .0
                .include_system
        ));
        for hidden in ["/digest", "/digest?include_system=false"] {
            assert!(!system_wanted(
                Query::<DigestQuery>::try_from_uri(&query(hidden))
                    .expect("a hidden digest query parses")
                    .0
                    .include_system
            ));
        }
        assert!(
            Query::<DigestQuery>::try_from_uri(&query("/digest?include_system=1")).is_err(),
            "=1 isn't a spelling of the flag"
        );
        assert!(
            Query::<LimitQuery>::try_from_uri(&query("/messages/M1?limit=5&include_system=true"))
                .is_ok(),
            "an explicit ask ignores a flag it doesn't declare"
        );
        // `find_message` takes a body, so the flag is a boolean field there
        // and absent still means hidden: an older caller's body has to keep
        // working unchanged.
        let shown: ResolveRequest =
            serde_json::from_str(r#"{"query":"gate","include_system":true}"#)
                .expect("the resolve body parses");
        assert!(system_wanted(shown.include_system));
        let older: ResolveRequest = serde_json::from_str(r#"{"query":"gate"}"#)
            .expect("a body without the flag still parses");
        assert!(!system_wanted(older.include_system));
    }

    #[test]
    fn legacy_citations_stay_incomplete_and_pagination_knows_its_end() {
        let trusted = std::collections::HashSet::from(["?delta".to_owned()]);
        // Sectioned legacy, then an unsectioned delta, then another Update:
        // incompleteness propagates, so no later merge can re-render it.
        assert_eq!(merged_cited_addresses(None, &trusted), None);
        assert_eq!(
            merged_cited_addresses(Some(&Vec::new()), &trusted),
            Some(vec!["?delta".to_owned()])
        );
        assert!(
            search_reached(Some(200), None, 100),
            "exhausted search finished"
        );
        assert!(search_reached(None, Some(100), 100));
        assert!(
            !search_reached(None, Some(200), 100),
            "budget-stopped empty pages didn't reach"
        );
        assert!(!search_reached(Some(200), Some(200), 100));
    }
}
