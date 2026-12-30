// One request to the vibe-talk server, with the token, and one error taxonomy out of it
// (`#624 voice-page-modularity`, moved from the legacy script). Transport, timers and
// cancellation come in as ports; what the page knows and the core does not (the token, its
// message cache, the name of the chat service) comes in as dependencies.

import { decode, is } from "../../contract/index.ts";
import { createCredentialSession, credentialStaleError, isCredentialStale } from "./credential.ts";
import type { CredentialSession, RefusalKind } from "./credential.ts";
import type { Contract } from "../../contract/index.ts";
import type {
  CancelSignal,
  Cancellation,
  CancellationPort,
  ClockPort,
  HttpPort,
  HttpRequestInit,
  HttpResponse,
  TimerHandle,
} from "../../ports/index.ts";

/**
 * What {@link ServerApi.request} throws: an ordinary Error, plus the facts a caller branches on.
 *
 * `timedOut` and `shownInPill` are the page's own, from `#195 send-resilience`: the page stopped
 * waiting for the answer, and the freshness pill already says the read failed. `gatewayStatus` is
 * the status of a failed answer that was not this server's JSON — a proxy's own 502 or 504 page —
 * kept apart from `status` so nothing words it as the chat service's failure.
 */
export type ApiRequestError = Error & {
  network?: boolean;
  /** A refusal this server's code named (`refusal` below), never a status alone. */
  refused?: boolean;
  /** The server's code judged (`#3469` review): the token gone, or one route out of its scope. */
  refusal?: RefusalKind;
  /** This request's credential was superseded on the wire; its answer is nobody's. */
  credentialStale?: boolean;
  status?: number;
  code?: string;
  detail?: string;
  timedOut?: boolean;
  shownInPill?: boolean;
  gatewayStatus?: number;
  /** A Retry-After answer in milliseconds, when one was given (`#2614`). */
  retryAfterMs?: number;
  body?: unknown;
};

/**
 * `#195 send-resilience`, one figure since `#3207`: how long a read may run before the page
 * stops waiting. Above what a slow service ordinarily takes, well inside the server's own
 * bound; the server answers at once now, so a socket this old is a sick proxy. Views that
 * may not name this package take it as a dependency.
 */
export const CHANNEL_READ_TIMEOUT_MS = 20000;

/** What a caller may say about one request. */
export interface ApiRequestOptions {
  method?: string;
  body?: unknown;
  signal?: CancelSignal | undefined;
  /**
   * Whether this request follows the reader's system-messages toggle (`#3469`). Absent: it
   * does, where the route is one the page flags. False is for a read that displays nothing
   * it reads and must stay clear of system traffic in both states — Documents' search for a
   * discussion root, which the server keeps clear of it anyway.
   */
  applySystemToggle?: boolean;
  /**
   * A physical request is about to go out (`#3469` review). Called once per attempt,
   * synchronously before the wire, so a caller keeping read order or a poll hold can
   * describe the request that actually produced the answer rather than the first one
   * the toggle overtook. Ordinary callers don't need it: `decoded` already reports
   * every attempt through the page's own `asking`.
   */
  asking?: () => void;
}

/**
 * The system-messages toggle as the page holds it (`#3469`): whether system traffic is
 * effectively shown — the kept switch on, on a server that understands it — and an epoch
 * that moves with every effective change, before anything is dropped or read again.
 */
export interface SystemReadsState {
  readonly shown: boolean;
  readonly epoch: number;
}

/**
 * The routes the page flags with `include_system=true` while system messages are shown
 * (`#3469`), matched whole so nothing beside them can slip in. The server declares the flag
 * on more routes than these, and the rest are deliberately not here: agents and tools read
 * the messages, recap, count, digest, activity and resolve routes and the page never calls
 * them, and the all-channel stream draws nothing, so flagging it would only feed
 * infrastructure to a call. Explicit asks have no field to read the flag from — speaking a
 * message, preparing speech, a summary, a short reference, a message by id — and catchup,
 * documents, the labels tally, the transcripts index and the thread-pin records exclude
 * system traffic always. Lists are named without their member routes, so a pin or a label
 * write's neighbour can't match either.
 */
const SYSTEM_READ_ROUTES: readonly RegExp[] = [
  /^\/api\/v1\/search(?:[?#]|$)/,
  /^\/api\/v1\/channels\/[^/?#]+\/(?:timeline|page|search|layout|pins|pinned-threads|message-labels)(?:[?#]|$)/,
  /^\/api\/v1\/channels\/[^/?#]+\/threads\/[^/?#]+\/layout(?:[?#]|$)/,
  /^\/api\/v1\/transcripts\/[^/?#]+\/[^/?#]+(?:[?#]|$)/,
];

/** Whether `path` is one of the reads the system-messages toggle flags (`#3469`). */
export function isSystemReadPath(path: string): boolean {
  return SYSTEM_READ_ROUTES.some((route) => route.test(path));
}

/**
 * `path` carrying the flag, or not. Shown spells it `include_system=true` — the server
 * settles on that spelling, never `=1` — and hidden omits it altogether, any copy a caller
 * wrote included, so the toggle is the one thing that decides it.
 */
function withSystemFlag(path: string, shown: boolean): string {
  const [head, ...rest] = path.split("?");
  const query = rest.join("?").split("&").filter((part) =>
    part !== "" && part.split("=")[0] !== "include_system");
  if (shown) query.push("include_system=true");
  return query.length ? `${head}?${query.join("&")}` : head as string;
}

/** The ports a {@link ServerApi} runs on. */
export interface ApiPorts {
  readonly http: HttpPort;
  readonly clock: ClockPort;
  readonly cancellation: CancellationPort;
}

/** What the page knows that a request needs. Each is asked at the moment it is needed. */
export interface ApiDependencies {
  /** The bearer token to send. */
  token(): string;
  /**
   * The server refused the token itself: everything it read goes, on every surface
   * (`#3469` review). Central, because the caller that would clear them may already
   * have been told to ignore its own failure — a read the toggle overtook reports
   * nothing, and a read the page gave up on never did. A scoped 403 never reaches
   * here, and neither does a token the reader has already replaced.
   */
  credentialInvalid(): void;
  /**
   * The credential every transport captures (`./credential.ts`). Absent, this client
   * keeps one of its own over `token` and `credentialInvalid`, which is what a double
   * without streams wants; the page hands in the one its streams share.
   */
  credential?: CredentialSession;
  /** A decoded request of `type` is about to be sent. */
  asking(type: keyof Contract): void;
  /** A request reached the server and got an answer of any kind (`#2730`). */
  noteReachable?(): void;
  /** A request never reached the server (`#2730`). */
  noteUnreachable?(): void;
  /**
   * The system-messages toggle as it stands now (`#3469`). Absent: no read is flagged and
   * no answer is ever discarded, which is what a double or a tool without the toggle wants.
   */
  systemReads?(): SystemReadsState;
}

/** The server, as the page asks it. */
export interface ServerApi {
  request(path: string, options?: ApiRequestOptions): Promise<unknown>;
  decoded<K extends keyof Contract>(type: K, path: string, options?: ApiRequestOptions): Promise<Contract[K]>;
  within<T>(
    ms: number,
    request: (signal: CancelSignal | undefined) => Promise<T>,
    abandoned?: ((answer: Promise<T>) => void) | null,
    cancellation?: Cancellation | null,
    caller?: CancelSignal | null,
    actor?: string,
  ): Promise<T>;
}

/** A {@link ServerApi} on `ports`, asking `deps` for what only the page knows. */
export function createApi(ports: ApiPorts, deps: ApiDependencies): ServerApi {
  const credential = deps.credential ?? createCredentialSession(deps.token, () => deps.credentialInvalid());
  /**
   * The bound `within` gave one request, keyed by the signal it handed the request
   * (`#3469` review). The toggle's re-issue happens inside `request`, where the timer
   * around the whole logical read isn't in reach, and the signal is the one thing both
   * halves already share — every bounded caller wraps exactly one request and passes
   * that signal to it. Naming the bound in the options instead would have put an opaque
   * token through a dozen dependency shapes that may not name this package, for callers
   * who'd only ever pass it back here.
   */
  const bounds = new WeakMap<CancelSignal, {
    attempt(reissued: boolean, run: () => Promise<unknown>): Promise<unknown>;
  }>();
  /** Signals that are only a bound's key, where the platform can't cancel a request. */
  const boundOnly = new WeakSet<CancelSignal>();
  /**
   * The server answers with a real taxonomy — 503 `elevenlabs_not_configured` names the exact
   * setting that is missing, 502 `elevenlabs_error` carries the vendor's status and message,
   * including things only the vendor knows, such as an API key that lacks the `convai_write`
   * permission. Flattening that to "could not start" would throw away the only sentence that says
   * what to fix, so all of it is passed through.
   */
  /**
   * One request, with the system-messages toggle applied here and nowhere else (`#3469`).
   *
   * A flagged read carries `include_system=true` only while system traffic is shown, and
   * its answer counts only for the epoch it was sent in. The toggle moves the epoch before
   * it drops anything, so a read that was already on the wire comes back describing the
   * other state: its rows would rebuild a cover the toggle just dropped, claim history the
   * shown view doesn't hold, or strip the labels off rows it brought. No existing guard
   * catches that, because a toggle changes neither the channel nor the context key, and a
   * read for the same view queues behind the one on the wire rather than preempting it. So
   * the answer is discarded — a failure as much as a success, since a failure from the other
   * state says nothing about this one — and the same request goes again under the epoch now
   * standing, for as long as the reader keeps moving the toggle. A caller that aborted is
   * one exception: it asked to stop, and it gets what stopping gave it. A refusal is the
   * other (`#3469` review). A refusal the server's code names describes the credential
   * rather than the toggle state, so the epoch has nothing to say about it, and asking
   * again only lets a dropped connection answer in its place — which is how rows a
   * revoked token read stayed on screen labelled offline. A superseded credential's
   * answer isn't re-issued either: the forget that ended it owns whatever reads next.
   *
   * Central on purpose. The page builds these paths in a dozen places, and a helper each
   * caller had to remember is a helper one of them would forget; the epoch would have
   * needed a check at every landing besides.
   */
  async function request(path: string, options?: ApiRequestOptions): Promise<unknown> {
    return requestAttempts(path, options, () => options?.asking?.());
  }

  /**
   * {@link request}, reporting each physical attempt through `asking` as it goes out.
   * Each attempt also runs under its own share of the caller's bound (`bounds`): a
   * replacement isn't the overtaken request with a new flag, so it doesn't inherit
   * whatever was left of that request's wait, and one sent after the page gave up
   * doesn't escape a bound altogether.
   */
  async function requestAttempts(
    path: string,
    options: ApiRequestOptions | undefined,
    asking: () => void,
  ): Promise<unknown> {
    const flagged = ((options && options.method) || "GET") === "GET" &&
      (!options || options.applySystemToggle !== false) && deps.systemReads !== undefined &&
      isSystemReadPath(path);
    if (!flagged) {
      return requestOnce(path, options, asking);
    }
    const systemReads = deps.systemReads as () => SystemReadsState;
    const bound = options?.signal ? bounds.get(options.signal) : undefined;
    let reissued = false;
    for (;;) {
      const sent = systemReads();
      const stale = (): boolean =>
        systemReads().epoch !== sent.epoch && !(options && options.signal && options.signal.aborted);
      const attempt = (): Promise<unknown> => requestOnce(withSystemFlag(path, sent.shown), options, asking);
      try {
        const payload = await (bound ? bound.attempt(reissued, attempt) : attempt());
        if (!stale()) return payload;
      } catch (error) {
        if (!stale() || (error as ApiRequestError).refusal || isCredentialStale(error)) throw error;
      }
      reissued = true;
    }
  }

  async function requestOnce(
    path: string,
    options: ApiRequestOptions | undefined,
    asking: () => void,
  ): Promise<unknown> {
    // `#3469` review: the credential this attempt belongs to, taken before the wire
    // and asked after every wait on it. The header sends the capture's token rather
    // than a second reading, so the request can't carry one credential while its
    // answer is judged by another.
    const capture = credential.capture();
    if (!capture) {
      // Nothing goes out (`#3469` fold): the capture just noticed another tab's
      // replacement and forgot what the old token read, or storage holds no
      // token, or it holds the one the server already refused outright. The
      // noticing request must not travel — its body and its route were chosen
      // under the old credential, whatever token the header would carry now —
      // and a refused one meeting its 401 again would spend a whole clear on
      // every stray timer. Stale, so callers that retry, re-issue or word a
      // failure leave it alone; a refusal still standing is named as one
      // besides, because a watch that stops on a refused token would otherwise
      // keep turning its timer against a request that never leaves.
      const error = credentialStaleError() as ApiRequestError;
      if (credential.refused()) {
        error.refusal = "invalid";
        error.refused = true;
      }
      throw error;
    }
    // Only a request that really goes out is counted as one. `asking` moves the
    // page's read order and its poll holds, and a capture that stood the request
    // down sent nothing for either to describe.
    asking();
    const stands = (): void => {
      if (!credential.stands(capture)) throw credentialStaleError();
    };
    const headers: Record<string, string> = { Authorization: `Bearer ${capture.token}` };
    const init: HttpRequestInit = { method: (options && options.method) || "GET", headers };
    // A bound-only signal never reaches the transport: it isn't one the platform knows.
    if (options && options.signal && !boundOnly.has(options.signal)) init.signal = options.signal;
    // Only when there IS one. A GET with a Content-Type and no body is a request that says it is
    // carrying JSON and is not, which some proxies treat as a malformed request rather than as a
    // harmless extra header.
    if (options && options.body !== undefined) {
      headers["Content-Type"] = "application/json";
      init.body = JSON.stringify(options.body);
    }
    /**
     * A connection that dropped, wherever in the request it dropped. The body
     * takes the same guard as the fetch (`#3469` fold): neither wait's failure
     * describes the server where the credential moved meanwhile, and a request
     * this page itself aborted leaves as an abort in both places rather than
     * as a network failure in one of them.
     */
    const transportFailure = (cause: unknown): never => {
      // A superseded credential's dropped connection says nothing about the server
      // the page is reading now, so it neither marks it offline nor reaches a caller.
      stands();
      // `#3205 vibe-talk-read-lock-preempt`: a request this page itself aborted says nothing
      // about the server: never offline, and named so its holder can leave quietly.
      if (options && options.signal && options.signal.aborted) {
        const aborted: ApiRequestError = new Error("aborted");
        aborted.name = "AbortError";
        aborted.cause = cause;
        throw aborted;
      }
      deps.noteUnreachable?.();
      const action = init.method === "GET" ? "loading data" : "saving your change";
      const error: ApiRequestError = new Error(
        `Could not reach vibe-talk while ${action}. Your current screen is still available; retry when the connection recovers.`
      );
      error.cause = cause;
      error.network = true;
      throw error;
    };
    let response: HttpResponse;
    try {
      response = await ports.http.fetch(path, init);
    } catch (cause) {
      response = transportFailure(cause);
    }
    stands();
    // Any answer at all — even an HTTP error — is the server reachable (`#2730`).
    deps.noteReachable?.();
    // `#2614 vibe-talk-send-auto-retry`. A Retry-After answer (seconds, or an HTTP date) rides
    // on the failure, so a rate-limited send waits as long as it was told to.
    let retryAfterMs = 0;
    try {
      const given = response.headers && response.headers.get("Retry-After");
      if (given) {
        const seconds = Number(given);
        const at = Number.isFinite(seconds) ? seconds * 1000 : Date.parse(given) - Date.now();
        if (Number.isFinite(at) && at > 0) retryAfterMs = at;
      }
    } catch (_error) { /* no header to honour */ }
    let text: string;
    try {
      text = await response.text();
    } catch (cause) {
      // A body that drops mid-read used to escape raw (`#3469` fold), carrying
      // neither `credentialStale` nor `refusal`, so the toggle read it as an
      // ordinary failure from the other state and asked again under a token the
      // page had just refused or replaced. Guarded as the fetch is, it answers
      // stale exactly where the credential moved, and the toggle leaves it alone.
      text = transportFailure(cause);
    }
    // The body is a wait like any other: a slow one can outlive the credential that
    // asked for it, and its rows are exactly what the forget just took away.
    stands();
    let payload: unknown = null;
    try {
      payload = text ? JSON.parse(text) : null;
    } catch (_error) {
      const error: ApiRequestError = new Error(`vibe-talk returned non-JSON (HTTP ${response.status})`);
      if (!response.ok) error.gatewayStatus = response.status;
      if (retryAfterMs) error.retryAfterMs = retryAfterMs;
      throw error;
    }
    if (!response.ok) {
      // The server's error body is part of the wire contract. Anything else on a failed response —
      // a proxy's page, a gateway's JSON — is not this server speaking, so it names no code of its
      // own and the status line says so rather than inventing one.
      const body = is("ApiErrorBody", payload) ? payload : null;
      const detail = body && body.detail ? body.detail : "(no detail)";
      const code = body && body.error ? body.error : "error";
      const error: ApiRequestError = new Error(`HTTP ${response.status} ${code}: ${detail}`);
      // The code says which refusal this is (`#3469` review), and only the session
      // acts on it: an invalid token ends its generation and forgets what it read,
      // whatever the method, while a scoped 403 — Discuss under a read token, the
      // test credential's allowlist, a read-only channel — keeps every row that
      // token may read. Anything without this server's own body names no code, so
      // a gateway's 401 can't clear the page either.
      const refusal = credential.refuse(capture, response.status, body ? code : null);
      if (refusal) error.refusal = refusal;
      // Coded only, the same judgement (`#3469` fold). `refused` used to go by
      // status alone, so a gateway's uncoded 401 on client-config cleared
      // nothing — rightly — and still bounced the reader to the sign-in form and
      // stopped the poll, blaming the token for a proxy. Only a refusal this
      // server named means "your token is wrong" or out of its scope; everything
      // else is a server unhappy for a reason signing in again won't fix.
      error.refused = refusal !== null;
      // THE MACHINE-READABLE HALF, kept rather than folded into the sentence. The server answers
      // with a taxonomy — `summarizer_not_configured` is a fact about the DEPLOYMENT, while
      // `summarizer_error` is a fact about one attempt — and a caller that has to tell those apart
      // would otherwise be matching substrings of prose the server is free to rewrite. The sentence
      // is for the reader; these two are for the code.
      error.status = response.status;
      error.code = code;
      if (retryAfterMs) error.retryAfterMs = retryAfterMs;
      // ...and the server's own sentence on its own, for the places that want prose rather than a
      // diagnosis. `error.message` is the right thing on a status line, where the code and the
      // status are what an operator acts on; it is the wrong thing in a standing sentence that a
      // reader is meant to understand.
      error.detail = body && body.detail ? body.detail : "";
      // ...and the whole answer, for the one refusal that carries the state it refused against: a
      // bookmark moved meanwhile (409), which says where it is now. `#240 reading-bookmark`.
      error.body = payload;
      throw error;
    }
    credential.noteAnswered(capture);
    return payload;
  }

  /**
   * {@link request}, with the answer checked against the wire contract before anything reads it.
   *
   * The page and the server ship in one binary, so a body that does not match is a defect — or
   * something between them rewriting it — rather than version skew to tolerate. It fails the way
   * the request itself would have: one error, whose sentence names the type and the field that is
   * wrong, instead of a missing property surfacing as `undefined` somewhere far from the cause.
   */
  async function decoded<K extends keyof Contract>(
    type: K,
    path: string,
    options?: ApiRequestOptions,
  ): Promise<Contract[K]> {
    // `remote-ops-audit` W7. Every timeline read the page sends passes here, and is told to the
    // page as it is sent, so a read given up on can tell whether any was sent after it. Every
    // attempt, since `#3469`: a re-issue the toggle caused is a timeline read on the wire like
    // any other, and counting only the first would leave the order describing a request whose
    // answer nobody used. The page's count moves first, so a caller's own `asking` can read it.
    const payload = await requestAttempts(path, options, () => {
      deps.asking(type);
      options?.asking?.();
    });
    try {
      return decode(type, payload);
    } catch (cause) {
      const error: ApiRequestError = new Error(
        `vibe-talk returned a malformed answer — ${(cause as { message?: unknown }).message}. Reload the page; if this persists, ` +
          `the page and the server disagree about the wire format.`
      );
      error.cause = cause;
      throw error;
    }
  }

  /**
   * A request that stops waiting after `ms`, failing as a timeout the reader can be told about
   * rather than as a "refreshing…" nobody ends.
   *
   * `#195 send-resilience`. The server bounds its own read of a slow chat service, but at a figure
   * set for the service — fifty seconds, in the incident this was written for — not for a reader
   * looking at the screen. Giving up here does not cancel the server's read; it only stops this
   * page waiting on it.
   *
   * `abandoned`, when given, is handed the request still on the wire when the wait is given up, and
   * the request is then not aborted: its answer, if it comes, is the caller's to use or drop.
   * Without it the request is aborted, as it always was.
   *
   * The bound is per physical attempt, not per logical read (`#3469` review). A toggle that
   * overtakes a read nineteen seconds in used to leave its replacement one second, which
   * manufactured a timeout out of the reader moving a switch; the timer is armed again whole
   * as the replacement goes out instead. Where the page has already given up — only an
   * abandoned read can be re-issued then, since the other kind was aborted — nobody is
   * waiting who could be told, so the replacement gets a hard bound of the same length and
   * is aborted at it. Keeping that one late would buy nothing: the toggle's own reset read
   * is the read that matters by then, and an unbounded replacement could spend another of
   * the server's bounds beside the poll its hold was meant to keep away. The hold itself
   * moves too, through the caller's `asking`.
   *
   * `#3471 provider-name-from-backend`: `actor` is who the timeout names, and it defaults to
   * vibe-talk, because vibe-talk is the only thing every request here actually asked. A caller
   * whose request really is one channel's read passes that channel's service, captured as the
   * request goes out; client-config, an all-channels search and this server's own records never
   * blame a chat service they didn't ask, and a reader switching channel mid-read can't rename
   * the read they left.
   */
  async function within<T>(
    ms: number,
    request: (signal: CancelSignal | undefined) => Promise<T>,
    abandoned: ((answer: Promise<T>) => void) | null = null,
    cancellation: Cancellation | null = null,
    caller: CancelSignal | null = null,
    actor = "vibe-talk",
  ): Promise<T> {
    // `#3205`: the holder's own cancellation where one is given, so a preempting read can
    // abort a chain the timeout alone would have left on the wire for its late answer.
    // The timeout still aborts only where there is no abandoned handler, as before.
    // `#3207`: a caller signal (a search walk's Stop) is combined, never used as the
    // controller: its abort reaches the wire at once, and the timeout aborts only this
    // request's own controller, so a timed-out step is a failure, not a silent Stop.
    // A controller even where the answer may be kept late: the signal is how the request
    // finds this bound when the toggle re-issues it, and a replacement sent after the page
    // gave up has to be abortable at its own bound. The timeout below still doesn't abort
    // the attempt it gave up on.
    const controller = cancellation || ports.cancellation.create();
    const signal: CancelSignal = controller ? controller.signal : { aborted: false };
    if (!controller) boundOnly.add(signal);
    const stopWire = (): void => { controller?.abort(); };
    if (caller && controller) {
      if (caller.aborted) controller.abort();
      else caller.addEventListener?.("abort", stopWire);
    }
    let timer: TimerHandle | null = null;
    let gaveUp = false;
    const timedOut = (): ApiRequestError => {
      const error: ApiRequestError = new Error(
        `${actor} did not answer within ` +
          `${Math.round(ms / 1000)} seconds.`
      );
      error.timedOut = true;
      return error;
    };
    let refuse: (error: ApiRequestError) => void = () => {};
    const late = new Promise<never>((_resolve, reject) => { refuse = reject; });
    const arm = (): void => {
      timer = ports.clock.setTimeout(() => {
        gaveUp = true;
        if (controller && !abandoned) controller.abort();
        refuse(timedOut());
      }, ms);
    };
    arm();
    bounds.set(signal, {
      attempt(reissued, run) {
        if (!reissued) return run();
        if (!gaveUp) {
          if (timer !== null) ports.clock.clearTimeout(timer);
          arm();
          return run();
        }
        let boundTimer: TimerHandle | null = null;
        const tooLate = new Promise<never>((_resolve, reject) => {
          boundTimer = ports.clock.setTimeout(() => {
            controller?.abort();
            reject(timedOut());
          }, ms);
        });
        return Promise.race([run(), tooLate]).finally(() => {
          if (boundTimer !== null) ports.clock.clearTimeout(boundTimer);
        });
      },
    });
    const asked = request(signal);
    try {
      return await Promise.race([asked, late]);
    } catch (error) {
      if (gaveUp && abandoned) abandoned(asked);
      throw error;
    } finally {
      if (timer !== null) ports.clock.clearTimeout(timer);
      caller?.removeEventListener?.("abort", stopWire);
    }
  }

  return { request, decoded, within };
}
