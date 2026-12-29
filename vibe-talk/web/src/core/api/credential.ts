// Which credential a request belongs to, and what a refusal of it means (`#3469
// system-messages-page` review). The toggle's epoch answers for flagged reads alone,
// and it moves for a reason that has nothing to do with the token, so it couldn't
// answer for the credential as well: a directory read, a pinned page, a search, a
// transcript window or a buffered stream frame started before a revocation could
// still land after it, fold into what the clear had just emptied, and write the
// device cache again. Every authenticated transport therefore captures this
// generation as it goes out — the central client, both streams, and the speech
// fetch, which carries bytes and can't go through the client — and an answer whose
// generation has moved is nobody's, success, failure, refusal and dropped
// connection alike.

/** One request's credential, taken as the request goes out. */
export interface CredentialCapture {
  readonly generation: number;
  /** The token the request actually sends, so another tab replacing it counts too. */
  readonly token: string;
}

/**
 * What the server refused, by its own code rather than by the status alone.
 *
 * `invalid` is the one case where the credential itself is gone. `scoped` is a
 * valid credential meeting a route, channel or feature it may not use: a read
 * token opening Discuss, whose preview and record want write scope, or the test
 * credential meeting its allowlist while it measures the timeline that same
 * credential exists to measure. Treating the second as the first wiped rows the
 * token may perfectly well read, which is the regression this separation closes.
 */
export type RefusalKind = "invalid" | "scoped";

/**
 * The 403 codes this server answers (`src/http/api.rs` and `OpError::code`), whole.
 * A list rather than "any other 403", because a proxy's JSON in front of the server
 * isn't this server speaking and shouldn't be read as either kind; page and server
 * ship in one binary, so a scoped code added there belongs here in the same change.
 */
const SCOPED_CODES: ReadonlySet<string> = new Set([
  // A valid token without the scope the route wants (`AuthError::Forbidden`).
  "forbidden",
  // The test credential outside its allowlist, its speech, or a read its cache
  // can't answer without calling the provider.
  "test_read_route_refused",
  "test_read_speech_refused",
  "test_read_cache_only",
  // One channel, one feature, or one act refused, with the credential untouched.
  "channel_not_writable",
  "channel_directory_denied",
  "probe_disabled",
  "send_not_requested",
]);

/**
 * The refusal `status` and the body's `code` make together, or null where they
 * make neither. The code decides: `unauthenticated` is the only invalid token
 * this server sends, and a 401 or 403 carrying no code of its own — a gateway's
 * JSON, a proxy's page — says nothing about the credential, however it is worded
 * for the reader.
 */
export function classifyRefusal(status: number, code: string | null | undefined): RefusalKind | null {
  if (status === 401 && code === "unauthenticated") return "invalid";
  if (status === 403 && code !== null && code !== undefined && SCOPED_CODES.has(code)) return "scoped";
  return null;
}

/** The server's error code in a refusal body, where the body is one of its own. */
export function refusalCodeOf(text: string): string | null {
  try {
    const payload: unknown = text ? JSON.parse(text) : null;
    if (!payload || typeof payload !== "object") return null;
    const code = (payload as { error?: unknown }).error;
    return typeof code === "string" && code !== "" ? code : null;
  } catch (_error) {
    return null;
  }
}

/**
 * An answer to a request whose credential no longer stands. An abort by name,
 * because that's what it is to every caller — work the page has already replaced,
 * leaving quietly — and marked, so the places that retry, re-issue or word a
 * failure can tell it from a caller's own cancellation.
 */
export function credentialStaleError(): Error & { credentialStale: true } {
  const error = new Error("the credential changed while the request was on the wire") as
    Error & { credentialStale: true };
  error.name = "AbortError";
  error.credentialStale = true;
  return error;
}

/** Whether `error` is a superseded credential's answer, which nobody should word or retry. */
export function isCredentialStale(error: unknown): boolean {
  return Boolean(error && typeof error === "object" &&
    (error as { credentialStale?: unknown }).credentialStale === true);
}

/** The credential every transport captures, and the one place a refusal ends it. */
export interface CredentialSession {
  /** The credential standing now, for one request about to go out. */
  capture(): CredentialCapture;
  /** Whether `capture` still describes the credential the page holds. */
  stands(capture: CredentialCapture): boolean;
  /**
   * End the generation standing now, before anything it read is cleared: a
   * replacement token, a sign-out, or the forget itself. An answer already on
   * the wire then can't rebuild what the clear takes away.
   */
  invalidate(): void;
  /**
   * Take a transport's refusal. An invalid token that still stands ends its
   * generation here, first, and only then asks the page to forget what it read,
   * so no concurrent answer can land inside the clear; a refusal of a generation
   * already ended — an old token answering after the reader saved its
   * replacement — touches nothing and answers null. A scoped refusal answers
   * `scoped` and ends nothing, which is how a stream knows not to retry it.
   */
  refuse(capture: CredentialCapture, status: number, code: string | null | undefined): RefusalKind | null;
  /** Whether the token held now is one the server has already refused outright. */
  refused(): boolean;
  /**
   * The reader asked for this credential again — Save, or a pairing — so the
   * timers a refusal stood down may run behind the proof sign-in makes.
   */
  revive(): void;
  /** A request under `capture` was answered: a token the server takes again isn't refused. */
  noteAnswered(capture: CredentialCapture): void;
}

/**
 * A session over the token as `token` reads it, asking `forget` to clear what an
 * invalid credential read. `forget` runs after the generation has moved, never
 * before it.
 */
export function createCredentialSession(
  token: () => string,
  forget: (why: "invalid" | "replaced") => void,
): CredentialSession {
  let generation = 0;
  /** The token the server refused outright, until it changes or the reader retries it. */
  let refusedToken: string | null = null;

  const held = (): string => {
    try {
      return token();
    } catch (_error) {
      // Storage the browser refuses holds no credential this page can prove.
      return "";
    }
  };
  const stands = (capture: CredentialCapture): boolean => {
    if (capture.generation !== generation) return false;
    if (capture.token === held()) return true;
    // Another tab replaced the token, and this page wasn't told. The first
    // answer or frame that notices ends the generation and forgets what the
    // old token read, since discarding that one frame alone would leave its
    // rows and cache standing under a credential that never read them.
    generation += 1;
    refusedToken = null;
    forget("replaced");
    return false;
  };

  return {
    capture: () => ({ generation, token: token() }),
    stands,
    invalidate() {
      generation += 1;
    },
    refuse(capture, status, code) {
      if (!stands(capture)) return null;
      const kind = classifyRefusal(status, code);
      if (kind !== "invalid") return kind;
      refusedToken = capture.token;
      generation += 1;
      forget("invalid");
      return kind;
    },
    refused: () => refusedToken !== null && refusedToken !== "" && refusedToken === held(),
    revive() {
      refusedToken = null;
    },
    noteAnswered(capture) {
      if (stands(capture) && refusedToken === capture.token) refusedToken = null;
    },
  };
}
