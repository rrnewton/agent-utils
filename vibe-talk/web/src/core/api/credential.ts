// Which credential a request belongs to, and what a refusal of it means (`#3469
// system-messages-page` review). The toggle's epoch answers for flagged reads alone,
// and it moves for a reason that has nothing to do with the token, so it couldn't
// answer for the credential as well: a directory read, a pinned page, a search, a
// transcript window or a buffered stream frame started before a revocation could
// still land after it, fold into what the clear had just emptied, and write the
// device cache again. Every bearer transport therefore captures this
// generation as it goes out — the central client, both streams, and the speech
// fetch, which carries bytes and can't go through the client — and an answer whose
// generation has moved is nobody's, success, failure, refusal and dropped
// connection alike. Three things aren't bearer transports, and this
// generation doesn't reach them as they travel. A prepared speech ticket is a
// capability the server checks on its own, with a ten-minute life there
// (`TICKET_TTL`), so a ticket minted before a credential went can still be
// played until it expires — a residual the forget can only answer by dropping
// the tickets it knows about — and the voice socket opens at an address a
// bearer request minted, then carries no token of this page's at all. Pairing
// redemption is the third, and the one an earlier wording of this paragraph
// claimed by accident (`#3469` fold review): it carries no token to capture,
// since the single-use code in its body is the credential, and it's a direct
// `fetch` for exactly that reason. What it returns enters through Save, which
// forgets and adopts like any other replacement.

import { is } from "../../contract/index.ts";
import type { ApiErrorBody } from "../../contract/index.ts";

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

/**
 * The server's error body in a refusal, where the body is one of its own.
 *
 * The whole contract body, as the REST client requires it: a stream used to
 * take any JSON object with a string `error`, and speech parsed its own the
 * same way, so a gateway's JSON spelling `unauthenticated` — and nothing
 * else of this server's — could wipe the page through a stream or a speech
 * fetch where the client would have kept every row. Every bearer transport
 * that reads a refusal outside the client comes through here now; speech
 * takes the body, because it owes the reader the detail, and a stream takes
 * the code alone (`refusalCodeOf`). What remains is narrower and worth
 * naming: a gateway that spells the whole `ApiErrorBody`, code and detail
 * both, is indistinguishable from this server here, because nothing in the
 * body is signed.
 */
export function refusalBodyOf(text: string): ApiErrorBody | null {
  try {
    const payload: unknown = text ? JSON.parse(text) : null;
    return is("ApiErrorBody", payload) ? payload : null;
  } catch (_error) {
    return null;
  }
}

/** The server's error code in a refusal body (`refusalBodyOf`), or null. */
export function refusalCodeOf(text: string): string | null {
  const body = refusalBodyOf(text);
  return body && body.error !== "" ? body.error : null;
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

/** The credential every bearer transport captures, and the one place a refusal ends it. */
export interface CredentialSession {
  /**
   * The credential standing now, for one request about to go out — or null,
   * where the request must not go out at all.
   *
   * The session remembers the token it last saw, which is what lets a capture
   * notice another tab's replacement with nothing in flight: comparing an old
   * capture couldn't, so a stream reconnecting after a swap attached with the
   * new token while the old rows and device cache stood. Null answers three
   * cases. Noticing a replacement just ran the forget, and the noticing
   * request is the last thing the old credential does rather than the first
   * thing the new one does — a settings write that noticed would otherwise
   * send a body it built from the old archive under the replacement, and a
   * stream would attach once before its generation check discarded the body.
   * An empty token has nothing to send. And a token the server already refused
   * outright stays down until the reader saves one again, so no stray timer
   * can spend a whole clear on a 401 the page has already taken. Recovery
   * belongs to the forget in every case, never to the request that noticed.
   */
  capture(): CredentialCapture | null;
  /**
   * The credential state one non-request act belongs to, as a closure
   * answering whether that state still stands (`#3469`).
   *
   * A request capture answers null for a replacement it just noticed,
   * for no token, and for a refused token alike, because none of them
   * may go on the wire. Navigation isn't a request, though: a
   * signed-out reader can open Settings and Help from sign-in, and
   * treating those three nulls as one made Back between their places
   * do nothing while the visits index had already moved. This capture
   * therefore remembers the generation, the token and the refusal as
   * they stood, empty and refused included. An act that notices a
   * replacement at its start never stands, and one whose state moves
   * underneath it — a swap another helper noticed first, an invalid refusal,
   * an invalidation, a local adoption — stops standing at its next
   * ask. A state that simply hasn't changed stands, so the reads
   * inside an ordinary signed-out act still stand down on their own
   * request captures rather than on this one.
   */
  captureAct(): () => boolean;
  /** Whether `capture` still describes the credential the page holds. */
  stands(capture: CredentialCapture): boolean;
  /**
   * Look at storage again, for the page's `storage` listener (`#3469` fold):
   * another tab changed something, and where the token is what moved, the
   * replacement is noticed now rather than at the next request or frame.
   * Answers whether a replacement was noticed and forgotten.
   */
  recheck(): boolean;
  /**
   * End the generation standing now, before anything it read is cleared: a
   * replacement token, a sign-out, or the forget itself. An answer already on
   * the wire then can't rebuild what the clear takes away.
   *
   * The token held now becomes the one last seen, because the screen-identity
   * check reaches the forget with another tab's replacement already in
   * storage and no capture has noticed it yet: without this, the first capture
   * behind that clear would spot the same replacement and run the whole forget
   * a second time. A refusal standing isn't cleared here, though. The forget a
   * refusal caused invalidates on its way through, and a refused token that
   * revived itself inside its own clear is exactly what standing it down is for.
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
   * The reader changed storage here to `expected` — Save stored a token, a
   * pairing did, or sign-out removed one — so that's what's seen, and no
   * refusal stands against it.
   *
   * A local change is adopted rather than noticed. Save has already forgotten
   * what the old token read before it stored the replacement, and sign-out
   * forgets before it removes the token, so spotting either as another tab's
   * replacement would run the clear again behind the act that just ran it.
   * Clearing the refusal is the other half: saving the same token again is
   * the reader asking for it again, and the timers its refusal stood down may
   * run behind the proof sign-in makes.
   *
   * Naming the change is what closes the window behind it (`#3469` core
   * review). Storage is another process's to write between Save's readback
   * and this call, and adopting whatever stood then took that tab's token on
   * with no clear at all — worst on a same-token Save, where no forget had
   * run and the old rows stood for the new proof to apply a config over. A
   * plain `recheck` in front wouldn't do, since it would spot this page's own
   * replacement first. One reading here decides instead: the change named is
   * adopted, and anything else is noticed as the replacement it is, or left
   * alone where storage has simply come back to what was seen.
   */
  adopt(expected: string): void;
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
  /**
   * The token this session last saw in storage, starting with the one held as
   * it was made. Every capture reads storage afresh — nothing caches the
   * token — so this one remembered string is the whole of what noticing
   * another tab needs.
   */
  let seen = held();
  /**
   * Another tab replaced the token, or signed out, where storage no longer
   * holds what this session last saw. The generation ends and what the old
   * token read is forgotten here, once, whichever path notices first: a
   * capture about to go out, an answer or frame asking whether it still
   * stands, or the storage listener. Discarding the noticing frame alone
   * would leave rows and a device cache standing under a credential that
   * never read them, and the refusal goes with the token it was about.
   */
  const noticeReplacement = (now: string = held()): boolean => {
    if (now === seen) return false;
    seen = now;
    generation += 1;
    refusedToken = null;
    forget("replaced");
    return true;
  };
  const stands = (capture: CredentialCapture): boolean => {
    // A generation already ended notices nothing. The forget that ended it
    // owns what happens next — a local save stores its replacement and adopts
    // it in the same act — and a late answer spotting that token as another
    // tab's would clear the page a second time.
    if (capture.generation !== generation) return false;
    if (noticeReplacement()) return false;
    return capture.token === seen;
  };

  return {
    capture() {
      if (noticeReplacement()) return null;
      if (seen === "" || refusedToken === seen) return null;
      return { generation, token: seen };
    },
    captureAct() {
      // The act that noticed the swap isn't the replacement's to
      // finish, exactly as the noticing request isn't its to send.
      if (noticeReplacement()) return () => false;
      const heldGeneration = generation;
      const heldSeen = seen;
      const heldRefusal = refusedToken;
      return () => {
        // Generation first: a helper inside the act may already have
        // noticed a swap and forgotten for it, after which storage
        // agrees with `seen` again and only the generation remembers.
        if (generation !== heldGeneration) return false;
        if (noticeReplacement()) return false;
        return seen === heldSeen && refusedToken === heldRefusal;
      };
    },
    stands,
    recheck: noticeReplacement,
    invalidate() {
      generation += 1;
      seen = held();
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
    adopt(expected) {
      const now = held();
      if (now !== expected) {
        noticeReplacement(now);
        return;
      }
      seen = now;
      refusedToken = null;
    },
    noteAnswered(capture) {
      if (stands(capture) && refusedToken === capture.token) refusedToken = null;
    },
  };
}
