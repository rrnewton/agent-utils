// Sending again on its own (`#195 send-resilience`, `#277 send-order`, `#2614 vibe-talk-send-auto-retry`;
// `#624 voice-page-modularity`, moved from the legacy script; plan step 12): when a send goes out again by
// itself, and how long it waits first. The page arms the timer and draws the row; this is only the
// decision.
//
// A transient failure goes again after 3 s, 6 s, 12 s and then every 20 s, with no attempt cap: it
// retries until it is posted or permanently refused, pausing while offline or hidden and firing at
// once when the connection returns or the page is seen again. Each wait counts from when the failed
// attempt STARTED (an attempt that took longer than the wait goes again after the floor). A
// Retry-After answer, when one is given, wins over the backoff.
//
// Whether a re-post may happen at all is the proof the failure carries (`RetryProof`): a provider
// that honours the send's key upstream makes any repeat safe; a positive not-posted answer from
// the server (it still holds the key and says the post was not sent) makes this repeat safe; a
// send that never left the device posted nothing by construction. Anything else — the answer was
// lost and what became of the post is unknown — never re-posts on its own: that row stops and
// asks, so the automatic path never posts twice.

/**
 * `#195 send-resilience`. A send goes out again on its own after the first wait, then after each
 * wait this many times the last, never more than the longest — 3 s, 6 s, 12 s, 20 s, 20 s, … —
 * with no cap on how many times (`#2614 vibe-talk-send-auto-retry`). `#277 send-order`: the waits
 * were 5 s, 15 s and 45 s, counted from the failure, and a message behind one waits for it.
 */
const OUTGOING_RETRY_FIRST_MS = 3000;
const OUTGOING_RETRY_FACTOR = 2;
const OUTGOING_RETRY_MAX_MS = 20000;
const OUTGOING_RETRY_FLOOR_MS = 1000;
/** Kept for the waits' shape; transient retries no longer stop at a count (`#2614`). */
const OUTGOING_RETRY_ATTEMPTS = 6;

/** What a failed attempt proved about whether its words reached the service. */
export type RetryProof = "keyed" | "not-posted" | "never-left" | "unknown";

/** What `retriesItself` reads of an outbox entry. */
export interface RetryFacts {
  readonly keyedOnly?: boolean;
  readonly channel: string;
  readonly postedCount?: number;
  readonly replyTo?: unknown;
  readonly continueIn?: unknown;
  readonly retriesUsed?: number;
}

/**
 * Whether sending `entry` again cannot post what may already have landed: every attempt so far
 * carried its key to a provider that honours it (`postsOnce`, by the server's account of `entry`'s
 * channel).
 *
 * Not for a remainder that starts with the reply, though. After a 207 the unsent text goes again
 * with the reply target, which makes its first part a different request from the part that failed
 * — and that part is exactly the one whose arrival nobody knows. (The server's 207 says so as well,
 * by not calling that remainder `resumable`; this does not depend on it.) A remainder continuing in
 * the first part's thread goes without the reply target, as the part that failed did, so it is not
 * one of those. `#263 post-split-per-provider`.
 */
function retriesItself(entry: RetryFacts, postsOnce: (channel: string) => boolean): boolean {
  return entry.keyedOnly === true && postsOnce(entry.channel) &&
    !((entry.postedCount as number) > 0 && entry.replyTo && !entry.continueIn);
}

/**
 * The wait before automatic attempt `used` + 1, from when the attempt before it started: 3 s, 6 s,
 * 12 s, then OUTGOING_RETRY_MAX_MS. `#277 send-order`.
 */
function outgoingRetryWait(used: number): number {
  return Math.min(OUTGOING_RETRY_MAX_MS, OUTGOING_RETRY_FIRST_MS * OUTGOING_RETRY_FACTOR ** used);
}

/**
 * After a transient failure of `entry`'s attempt that started at `startedAt`: when its next automatic
 * attempt goes, at `now` or later, or null to leave the row to the reader.
 *
 * `proof` says why going again cannot post the same words twice: `never-left` (the attempt posted
 * nothing — held offline, or finding out where a reply goes), `not-posted` (the server positively
 * answered that the post was not sent), or `keyed` (the provider honours the key, decided by
 * `retriesItself`). `unknown` — the answer was lost and the outcome check could not answer — never
 * goes again on its own. The legacy boolean `true` reads as `never-left`. `retryAfterMs`, when the
 * failure carried one, wins over the backoff.
 */
function nextRetryAt(
  entry: RetryFacts,
  startedAt: number,
  now: number,
  postsOnce: (channel: string) => boolean,
  proof: RetryProof | boolean = "keyed",
  retryAfterMs = 0,
): number | null {
  const kind: RetryProof = proof === true ? "never-left" : proof === false ? "keyed" : proof;
  if (kind === "unknown") return null;
  if (kind === "keyed" && !retriesItself(entry, postsOnce)) return null;
  const used = entry.retriesUsed || 0;
  const backoff = Math.max(startedAt + outgoingRetryWait(used), now + OUTGOING_RETRY_FLOOR_MS);
  return retryAfterMs > 0 ? Math.max(backoff, now + retryAfterMs) : backoff;
}

export { OUTGOING_RETRY_ATTEMPTS, OUTGOING_RETRY_FLOOR_MS, nextRetryAt, outgoingRetryWait, retriesItself };
