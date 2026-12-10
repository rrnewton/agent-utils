// When a voice call carries on after the voice service loses a turn, and when it ends instead (`#352
// voice-reconnect-on-bridge-error`; `#624 voice-page-modularity`, moved from the legacy script; plan
// step 13). Why a call reconnects at all, and what it hands the new session, is told where the legacy
// script reconnects (`reconnectCall`).

/** The bridge's words for "this session is lost; open another": an `error` ending in "; reconnect". */
const RECONNECT_ASKED = /;\s*reconnect\s*\.?\s*$/iu;

/** "turn 4 never started": the turn the bridge says never began. */
const LOST_TURN = /\bturn\s+(\d+)\s+never\s+started\b/iu;

/**
 * How soon after one automatic reconnect another request ends the call instead: a bridge that keeps
 * losing turns is not hidden behind reconnects.
 */
const RECONNECT_MIN_GAP_MS = 60000;

/** The most automatic reconnects in one call: the request after them ends it. */
const RECONNECTS_PER_CALL_MAX = 3;

/**
 * How long a reconnect waits for this call's turns to reach the server before it asks for the record
 * it hands the new session, so that the record holds what was just said.
 */
const RECONNECT_RECORDS_WAIT_MS = 3000;

/** Full-jitter backoff for a dropped connection: the first wait is drawn from under this. */
const DROP_RECONNECT_BASE_MS = 500;

/** The longest one wait between tries at a dropped connection is drawn from under. */
const DROP_RECONNECT_CAP_MS = 15000;

/** How long, in all, the page keeps trying to carry a call on after its connection dropped. */
const DROP_RECONNECT_DEADLINE_MS = 180000;

/** A session up at least this long was stable, so a drop of it starts the per-call bounds afresh. */
const DROP_RECONNECT_STABLE_MS = 60000;

/** Close codes that are plainly a connection going away rather than a verdict on the call. */
const DROP_CLOSE_CODES = new Set([1001, 1006, 1012, 1013]);

/** What of a call these decisions read. */
export interface ReconnectingCall {
  /** The session's protocol: only `vibe-talk-v1` can carry a call on to a new session. */
  readonly protocol: string | null | undefined;
  /** Whether that session started: before `session_started` there is no session to carry on from. */
  readonly v1Ready: boolean | undefined;
  /** How many times this call has reconnected automatically. */
  readonly reconnects: number;
  /** When it last did, by the wall clock; 0 or null when it never has. */
  readonly lastReconnectAt: number | null | undefined;
}

/**
 * Does the voice service's `error` (`said`) ask the client to reconnect, on a `vibe-talk-v1` session
 * that started?
 */
export function reconnectAsked(call: ReconnectingCall, said: string): boolean {
  return call.protocol === "vibe-talk-v1" && Boolean(call.v1Ready) && RECONNECT_ASKED.test(said);
}

/**
 * Whether a call asked to reconnect at `now` carries on (`reconnect`), or ends at the bound: past
 * RECONNECTS_PER_CALL_MAX reconnects (`count`), or within RECONNECT_MIN_GAP_MS of the last (`soon`).
 */
export function reconnectVerdict(call: ReconnectingCall, now: number): "count" | "soon" | "reconnect" {
  if (call.reconnects >= RECONNECTS_PER_CALL_MAX) return "count";
  if (call.lastReconnectAt && now - call.lastReconnectAt < RECONNECT_MIN_GAP_MS) return "soon";
  return "reconnect";
}

/**
 * Did a started `vibe-talk-v1` session's socket drop in a way worth carrying the call on from?
 * The going-away codes (1001, 1006, 1012, 1013) do, and so does a reason ending in
 * "; reconnect" — the server's own word, as on a 1011 for a silent client or a lost bridge --
 * but never a normal close (1000) or a policy refusal (1008), whatever the reason says. A plain
 * 1005, a protocol or payload verdict (1002, 1003, 1007, 1009, 1010, 1014), a plain 1011 and an
 * application code (4xxx) say nothing that a fresh session would fix.
 */
export function dropReconnectable(call: ReconnectingCall, code: number, reason: string): boolean {
  if (call.protocol !== "vibe-talk-v1" || !call.v1Ready) return false;
  if (code === 1000 || code === 1008) return false;
  return DROP_CLOSE_CODES.has(code) || RECONNECT_ASKED.test(reason || "");
}

/** Whether a close before a replacement session started is terminal: policy, protocol, or application. */
export function dropRetryTerminalClose(code: number): boolean {
  return code >= 4000 || [1002, 1003, 1007, 1008, 1009, 1010].includes(code);
}

/**
 * The wait before try `tries` (0 for the first) at a dropped connection: full jitter, drawn
 * uniformly from under DROP_RECONNECT_BASE_MS doubled per try already made, capped at
 * DROP_RECONNECT_CAP_MS. `random` answers in [0, 1), as Math.random does.
 */
export function dropReconnectDelayMs(tries: number, random: () => number = Math.random): number {
  const ceiling = Math.min(DROP_RECONNECT_CAP_MS, DROP_RECONNECT_BASE_MS * 2 ** Math.max(0, tries));
  return Math.floor(random() * ceiling);
}

export {
  DROP_RECONNECT_BASE_MS,
  DROP_RECONNECT_CAP_MS,
  DROP_RECONNECT_DEADLINE_MS,
  DROP_RECONNECT_STABLE_MS,
  LOST_TURN,
  RECONNECT_ASKED,
  RECONNECT_MIN_GAP_MS,
  RECONNECT_RECORDS_WAIT_MS,
  RECONNECTS_PER_CALL_MAX,
};
