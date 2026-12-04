// Sending what the outbox holds (`#195 send-resilience`, `#277 send-order`, `#448
// send-dedupe`, `#621 send-double-check`, `#1052 post-to-main`; `#624
// voice-page-modularity`, moved from the legacy script into core/outbox; mu-readcore):
// queueing in the order written, one attempt at a time for a destination, placing a reply
// whose thread is still to be found out, the POST and what became of a lost answer, and the
// automatic retries those attempts arm. The page supplies the transport-shaped API call,
// the clock and timers, the credential, the rendering, and placing a reply's target; this
// owner holds every attempt, wait, queued credential and automatic-retry hold.

import { nextRetryAt, retriesItself as retryDecision } from "./retries.ts";
import type { RetryProof } from "./retries.ts";
import { createOutboxPump, createSendNumbers } from "./pump.ts";
import { editableSend as editableDecision, waitingItsTurn as waitingDecision } from "./state.ts";
import type { OutboxStore } from "./store.ts";
import type { OutgoingPart, OutgoingWire } from "./saved.ts";
import type { CancelSignal, CancellationPort, ClockPort, TimerHandle } from "../../ports/index.ts";

const OUTGOING_TIMEOUT_MS = 60000;
// `#448 send-dedupe`. After a send whose answer never came back, how long the page keeps asking
// the server what became of it (`askOutgoingOutcome`), each ask waiting up to OUTGOING_OUTCOME_WAIT_S
// for a post still in flight; and how often a slow send asks how far it has got.
const OUTGOING_OUTCOME_MS = 120000;
const OUTGOING_OUTCOME_WAIT_S = 20;
const OUTGOING_PROGRESS_MS = 2000;
// `#2644` MUST 3. How many outcome asks a handed row makes while every answer is
// that the server does not know the post (a purge, a rollback, a store that forgot
// it) before the row ends as unconfirmed for the reader: asks, not wall clock, so a
// slow server is asked as often as a fast one. Fifteen asks at the progress cadence
// is half a minute of asking, far past any drain of a post already filed.
const HANDED_UNKNOWN_ASKS = 15;

/** What a composer or reply box asks the outbox to send: the legacy request shape, unchanged. */
export interface OutgoingRequest {
  channel: string;
  threadId?: string | null;
  replyTo?: string | null;
  text: string;
  marksRead?: string | null;
  placement?: "unknown";
  /** Land top-level answering `replyTo` by edge only (`#1052 post-to-main`). */
  postToMain?: boolean;
  /** Post the words exactly as typed, marked raw for what carries them on (`#1135 raw-message-page`). */
  raw?: boolean;
  inPlace?: string;
  inCards?: boolean;
}

/** A live send as dispatch reads and changes it, in place in the shared outbox store. */
export interface DispatchEntry {
  id: string;
  channel: string;
  threadId?: string | null;
  postToMain?: boolean;
  raw?: boolean;
  placement?: "unknown" | null;
  replyTo?: string | null;
  marksRead?: string | null;
  originView: string;
  text: string;
  remaining: string;
  state: string;
  phase: string;
  createdAt: number;
  postedCount: number;
  parts: OutgoingPart[];
  observedParts: string[];
  keyedOnly: boolean;
  mayHavePosted: boolean;
  continueIn: string | null;
  wire: OutgoingWire | null;
  sentAt: number;
  sendStartedAt: number;
  serverMs: number | null;
  upstreamMs: number | null;
  serverTick: boolean;
  upstreamTick: boolean;
  tickFailed: boolean;
  showTimes: boolean;
  detail: string;
  retriesUsed?: number;
  /** Just queued by the composer and never attempted: a lone fresh send goes one at
   * a time as it always has; the batch is for a backlog (`#2644`). */
  fresh?: boolean;
  /** Handed over by THIS page: a reopened page never arms a retry of its own for a
   * send it did not watch go out (`#195`), however the settle reads. */
  handedHere?: boolean;
  /** A posted settle held behind an earlier send to the same destination (`#2644`):
   * settles are learned as they land, but a row is drawn where its send belongs. */
  settledHeld?: SendSettled;
  /** When automatic retrying of this send began (`#2614`); cleared when it is sent or retried by hand. */
  retryingSince?: number;
  /** The outcome check could not say whether this send posted (`#2614`): it waits for a person. */
  outcomeUnknown?: boolean;
  /** The server said a remainder cannot be resent as the same request: no attempt proves safe again. */
  retryPoisoned?: boolean;
  progress?: { posted: number; parts: number } | null;
  confirming?: boolean;
  resolveOnly?: { detail: string } | null;
  echoed?: boolean;
  inPlace?: string;
  inCards?: boolean;
}

/** A request body for one attempt. */
export interface OutgoingBody {
  text: string;
  reply_to?: string;
  thread_id?: string;
  post_to_main?: boolean;
  raw?: boolean;
  idempotency_key?: string;
}

/** One post of a batch hand-over (`#2644`): the reply's fields and its key. */
export interface OutgoingBatchPost {
  channel_id: string;
  text: string;
  reply_to?: string;
  thread_id?: string;
  post_to_main?: boolean;
  raw?: boolean;
  idempotency_key: string;
}

/** A queued post's settle as the live stream carries it (`#2644`). */
export interface SendSettled {
  state: string;
  posted: number;
  parts: OutgoingPart[];
  unsent?: string | null;
  detail?: string | null;
  /** The failure was a moment: the server still holds the post, and it may go again. */
  retryable?: boolean;
}

/** A send failure as dispatch branches on it. */
export type DispatchFailure = Error & {
  network?: boolean;
  timedOut?: boolean;
  status?: number;
  code?: string;
  gatewayStatus?: number;
  removed?: boolean;
  /** A Retry-After answer in milliseconds, when the failure carried one (`#2614`). */
  retryAfterMs?: number;
};

/** An automatic send held for its time, or for the connection. */
export interface OutgoingRetryHold {
  at: number;
  offline: boolean;
  unsent: boolean;
  /** Held because the page is hidden (`#2614`): no timer runs until it is seen again. */
  hidden?: boolean;
  identity: unknown;
  timer: TimerHandle | null;
}

/** Whether the reader follows a confirmed send, decided before it is drawn. */
export interface SentFollow {
  here: boolean;
  pinned: boolean;
  sidePinned: boolean;
}

/** What dispatch asks of the page. */
export interface OutboxDispatchDependencies {
  store: OutboxStore<DispatchEntry>;
  observations: Map<string, Set<string>>;
  now(): number;
  clock: ClockPort;
  cancellation: CancellationPort;
  random(): number;
  api(path: string, options?: { method?: string; body?: OutgoingBody; signal?: CancelSignal }): Promise<unknown>;
  /**
   * Hand the whole backlog over at once (`#2644`): the server files every post durably,
   * posts per destination in the order written, and settles each on the live stream.
   * Absent where the page has no batch transport (unit fixtures); a refusal the server
   * gives as unknown-route is answered as `null` by the page, and dispatch falls back to
   * one attempt at a time, as before.
   */
  batch?(posts: OutgoingBatchPost[]): Promise<{ accepted: string[] } | null>;
  /**
   * Take back posts the server still holds (`#2644` MUST 4): a Dismissed or Edited
   * send's keys. Fire-and-forget from the page: the server drops what is still
   * queued, and names what was already on its way. Absent where the page has no
   * transport for it (unit fixtures), when a dropped row is simply the page's own.
   */
  cancelBatch?(keys: string[]): Promise<unknown>;
  token(): string;
  identity(): unknown;
  online(): boolean;
  /** Whether the page is in view (`#2614`): retries pause while it is hidden. Default in view. */
  visible?(): boolean;
  channelWritable(channel: string): boolean;
  originView(): string;
  persist(): void;
  renderOutgoing(): void;
  renderRows(): void;
  placeReplyTarget(entry: DispatchEntry): Promise<string | null>;
  /** The thread the page already holds for `entry`'s parent, null for the main channel, undefined where unknown (`#2614`). */
  parentThreadOf?(entry: DispatchEntry): string | null | undefined;
  postsOnce(channel: string): boolean;
  serviceOf(channel: string): string;
  readableFailure(error: DispatchFailure, service: string): string;
  readableCause(detail: unknown, service: string): string;
  refusalWords(refusal: unknown, service: string): string;
  redact(text: string): string;
  threadOf(part: OutgoingPart): string | null;
  noteOwnSent(ids: string[]): void;
  armSentReceipt(entry: DispatchEntry): void;
  selectedChannel(): string;
  inDiscord(): boolean;
  followsNewest(side: boolean): boolean;
  /** Whether a composer in that side's list stands fitted to the on-screen keyboard (`#610`). */
  keyboardFitted?(side: boolean): boolean;
  noteSelfAuthor(authorId: unknown): void;
  noteStartsRead(parts: readonly OutgoingPart[]): void;
  appendPart(part: OutgoingPart): void;
  scrollToNewest(side: boolean): void;
  markSentRead(entry: DispatchEntry): void;
  reportColumnReply(entry: DispatchEntry): void;
  columnReplies: Map<string, unknown>;
  quietly(run: () => void): void;
}

/** Dispatch's commands and questions for the page and the other outbox owners. */
export interface OutboxDispatch {
  queue(request: OutgoingRequest, column?: unknown): Promise<void>;
  retry(id: string, automatic?: boolean): Promise<void> | undefined;
  schedule(entry: DispatchEntry): Promise<void>;
  blocker(entry: DispatchEntry): DispatchEntry | null;
  credential(): string;
  noteQueuedUnder(id: string): void;
  retryOf(id: string): OutgoingRetryHold | undefined;
  retryPending(id: string): boolean;
  testKey(id: string): boolean;
  retriesItself(entry: DispatchEntry): boolean;
  editable(entry: DispatchEntry): boolean;
  waitingItsTurn(entry: DispatchEntry): boolean;
  attempting(id: string): boolean;
  /** Settle a handed-over post from its live-stream event (`#2644`). */
  noteSendSettled(id: string, settled: SendSettled): void;
  cancelRetry(id: string): void;
  hold(entry: DispatchEntry, hold: { at: number; offline: boolean; unsent: boolean }): void;
  /** Take an entry out; false when it stays, converted to an outcome ask. */
  drop(id: string): boolean;
  resumeRetries(): void;
  stop(): void;
  pump(): void;
}

interface DispatchJob {
  credential: string;
  stopped: boolean;
  cancel: (() => void) | null;
  attemptOver: boolean;
}

interface PostAnswer {
  state?: unknown;
  error?: unknown;
  detail?: unknown;
  refusal?: unknown;
  posted?: unknown;
  thread_id?: unknown;
  unsent?: unknown;
  uncertain?: unknown;
  retryable?: unknown;
  resumable?: unknown;
  parts?: unknown;
  server_ms?: unknown;
  timing?: { upstream_ms?: unknown; server_ms?: unknown } | null;
}

/** What the server accepts as an idempotency key; the outbox's own ids always are one. */
const IDEMPOTENCY_KEY = /^[A-Za-z0-9_-]{1,64}$/;

/** Dispatch over `deps`, with no attempt in progress and nothing held to go again. */
export function createOutboxDispatch(deps: OutboxDispatchDependencies): OutboxDispatch {
  const outbox = deps.store;
  const now = () => deps.now();
  const outgoingObservations = deps.observations;
  const columnReplies = deps.columnReplies;
  // By entry id, the attempt in progress — a reply being placed, or a POST — and nothing else: a send
  // waiting its turn has no job. See "one destination, in the order written".
  const outgoingJobs = new Map<string, DispatchJob>();
  // By entry id, whoever is waiting for its next attempt to end, and the credential it was queued
  // under. Never saved. See `scheduleOutgoingMessage`.
  const outgoingWaiters = new Map<string, Array<() => void>>();
  const outgoingQueuedUnder = new Map<string, string>();
  const outgoingPump = createOutboxPump();
  /**
   * Entries waiting to go out again on their own, by id: when (`at`), or when the connection returns
   * (`offline`); whether nothing has been attempted yet (`unsent`); the credential it was armed
   * under (`identity`); and its timer. Never saved: see `planOutgoingRetry`.
   */
  const outgoingRetries = new Map<string, OutgoingRetryHold>();
  const outgoingSequence = createSendNumbers();

  const persistOutgoingMessages = () => deps.persist();
  const renderOutgoingEverywhere = () => deps.renderOutgoing();
  const channelPostsOnce = (channel: string) => deps.postsOnce(channel);

  function currentCredential(): string {
    try {
      return deps.token();
    } catch (_error) {
      return "";
    }
  }

  function retriesItself(entry: DispatchEntry): boolean {
    return retryDecision(entry, channelPostsOnce);
  }

  function attempting(id: string): boolean {
    return outgoingJobs.has(id);
  }

  function editable(entry: DispatchEntry): boolean {
    return editableDecision(entry, attempting(entry.id));
  }

  function waitingItsTurn(entry: DispatchEntry): boolean {
    return waitingDecision(entry, attempting(entry.id));
  }

  /**
   * Put `request` in the outbox and send it. `column` is given for a reply sent from a column, which
   * the reader is not shown the outbox row of when it goes, and so is told how it went
   * (`reportColumnReply`, `#277 reply-in-column`). Never saved: a reload shows the outbox as it is.
   */
  function queueOutgoingMessage(request: OutgoingRequest, column: unknown = null): Promise<void> {
    let id: string;
    do {
      id = `outgoing-${now().toString(36)}-${outgoingSequence.next()}-${deps.random().toString(36).slice(2, 9)}`;
    } while (outbox.has(id));
    const entry: DispatchEntry = {
      id, ...request, originView: deps.originView(), createdAt: now(),
      remaining: request.text.trim(), state: "sending", phase: "queued",
      parts: [], observedParts: [], postedCount: 0, detail: "", keyedOnly: true, mayHavePosted: false,
      continueIn: null, wire: null, sentAt: 0,
      // `#621 send-double-check`: two-phase durations from the Send tap, and tick states.
      sendStartedAt: now(), serverMs: null, upstreamMs: null,
      serverTick: false, upstreamTick: false, tickFailed: false, showTimes: false,
      fresh: true,
    };
    outbox.add(entry);
    if (column) columnReplies.set(id, column);
    return scheduleOutgoingMessage(entry);
  }

  /**
   * Send a failed or unconfirmed entry again: because the reader tapped Retry, or — `automatic` —
   * because its wait for an automatic retry ran out.
   */
  function retryOutgoingMessage(id: string, automatic = false): Promise<void> | undefined {
    const entry = outbox.get(id);
    if (!entry || entry.state === "sending" || entry.state === "sent" || !entry.remaining) return undefined;
    cancelOutgoingRetry(id);
    // A person deciding starts the automatic schedule again, should this attempt fail too.
    entry.retriesUsed = automatic ? (entry.retriesUsed || 0) + 1 : 0;
    if (!automatic) {
      entry.retryingSince = undefined;
      entry.outcomeUnknown = false;
    }
    if (!deps.channelWritable(entry.channel)) {
      entry.detail = "This channel is read-only.";
      persistOutgoingMessages();
      renderOutgoingEverywhere();
      return undefined;
    }
    entry.state = "sending";
    entry.phase = "queued";
    entry.detail = "";
    // `#621 send-double-check`: a new attempt starts its ticks and clock again.
    entry.sendStartedAt = now();
    entry.serverMs = null;
    entry.upstreamMs = null;
    entry.serverTick = false;
    entry.upstreamTick = false;
    entry.tickFailed = false;
    entry.showTimes = false;
    outgoingObservations.delete(entry.id);
    return scheduleOutgoingMessage(entry);
  }

  // --- one destination, in the order written ---------------------------------------------------------
  //
  // `#277 send-order`. The owner: "when it retries it ends up sending messages OUT OF ORDER. I.e. I
  // write A then B but B lands first." Messages to one destination were serialised only while a POST
  // was on the wire: when A's POST failed and A went to wait for its automatic retry, the lane was
  // free, B went, and A's retry landed after it. Order is now kept by the outbox itself, in the order
  // its entries were written (the order of `outbox`, which is the order it is saved in, so
  // a reload keeps it):
  //
  //   * A message goes only when every earlier message to the same destination — the channel, and the
  //     thread in it or none — has been SENT. One still sending, waiting to retry, waiting for the
  //     connection, or failed and waiting for the reader holds every later one to that destination,
  //     whose row says what it is waiting behind and why. When that one is sent the queue drains in
  //     order; when it is dismissed, or edited back into its box, the next one goes.
  //   * Never two POSTs on the wire to one destination at once, whatever their order — a send put back
  //     from Dismiss waits for the one already going out.
  //   * Other destinations are not held: a thread does not wait for the main channel or another thread.
  //   * A reply whose thread is still to be found out (`placeReplyTarget`) holds only sends
  //     answering the same parent, which may share its thread, until it is placed (`#2614
  //     vibe-talk-send-auto-retry`); other threads and channels never wait for it. A ticked
  //     post-to-main (`#1052 post-to-main`) is not one of those: its destination is already known,
  //     so it is never placed and holds only its own top-level lane.
  //   * The rest of a post cut in parts, after a 207, goes where the server said the parts after the
  //     first went (`continueIn`, `#263 post-split-per-provider`), so it is in that thread's lane as
  //     well as its own: a message written later into that thread waits for it too.
  //   * A message with nothing left to send — a 207 that handed nothing back — can post nothing more,
  //     so it holds nothing up.
  //
  // Each entry keeps its own id and so its own idempotency key across every attempt (`#195
  // send-resilience`): waiting behind another message changes when it goes, never what it is.

  /** Whether `entry`'s destination is still to be found out before it can post. */
  function needsPlacing(entry: DispatchEntry): boolean {
    return entry.placement === "unknown" && entry.postToMain !== true;
  }

  /** The outbox lane of one destination: a channel, and the thread in it or none. */
  function outgoingDestination(channel: string, threadId: string | null | undefined): string {
    return JSON.stringify([channel, threadId || null]);
  }

  /**
   * The lanes `entry` posts in: its own destination, and the thread the rest of it continues in where
   * that is another. Null for a reply still to be placed, which may post in any lane of its channel.
   */
  function outgoingLanes(entry: DispatchEntry): string[] | null {
    if (needsPlacing(entry)) return null;
    const lanes = [outgoingDestination(entry.channel, entry.threadId)];
    if (entry.continueIn && entry.continueIn !== entry.threadId) {
      lanes.push(outgoingDestination(entry.channel, entry.continueIn));
    }
    return lanes;
  }

  /**
   * The message `entry` has to wait for before it can go, or null when it can go now: by the rules
   * above, the first earlier message in one of its lanes not yet sent, an earlier reply in its channel
   * not yet placed, or a POST in one of its lanes already on the wire. For a reply still to be placed,
   * only an earlier one not yet placed either: one read places both.
   */
  /** Whether two sends answer the same parent, so an unplaced one may be bound for the other's thread. */
  function sameReplyParent(a: DispatchEntry, b: DispatchEntry): boolean {
    return Boolean(a.replyTo && b.replyTo && a.replyTo === b.replyTo);
  }

  function outgoingBlocker(entry: DispatchEntry): DispatchEntry | null {
    const lanes = outgoingLanes(entry);
    let earlier = true;
    for (const other of outbox.values()) {
      if (other === entry) {
        earlier = false;
        continue;
      }
      if (other.channel !== entry.channel || other.state === "sent" || !other.remaining) continue;
      if (needsPlacing(other)) {
        // `#2614 vibe-talk-send-auto-retry`. An unplaced reply once held its whole channel. It now
        // holds only what may share its destination: sends answering the same parent, sends bound
        // for the thread its parent is already held in (the main channel where that is none), and
        // a reply being placed while this one places (one read places both). Every other thread
        // and channel goes at once, so a stuck placing never queues the rest.
        if (!earlier) continue;
        if (sameReplyParent(entry, other)) return other;
        if (lanes === null && other.state === "sending") return other;
        if (lanes !== null && attempting(other.id)) return other;
        if (lanes !== null && deps.parentThreadOf) {
          const parentThread = deps.parentThreadOf(other);
          if (parentThread !== undefined && parentThread === (entry.threadId || null)) return other;
          // Unknown, and its placing already failed: where it goes is still anybody's guess,
          // so what follows in its channel waits for the reader or its next try, as at a reload
          // whose held messages are not read yet.
          if (parentThread === undefined && other.state === "failed") return other;
        }
        continue;
      }
      if (lanes === null) {
        // Placing this one: only a send already on the wire in its channel, which may be bound
        // for the thread this one will join, goes first.
        if (other.state === "sending" && other.phase === "posting") return other;
        continue;
      }
      const otherLanes = outgoingLanes(other);
      if (otherLanes === null || !otherLanes.some((lane) => lanes.includes(lane))) continue;
      if (earlier || (other.state === "sending" && other.phase === "posting")) return other;
    }
    return null;
  }

  /**
   * Put `entry`, just queued or retried, in the outbox's order to go, without making the composer wait
   * for its destination. Answers a promise settled when this attempt is over — sent, failed, or no
   * longer in the outbox — which may be long after it was queued: it waits behind what was written
   * before it.
   */
  function scheduleOutgoingMessage(entry: DispatchEntry): Promise<void> {
    outgoingQueuedUnder.set(entry.id, currentCredential());
    const settled = new Promise<void>((resolve) => {
      outgoingWaiters.set(entry.id, [...(outgoingWaiters.get(entry.id) || []), resolve]);
    });
    persistOutgoingMessages();
    renderOutgoingEverywhere();
    pumpOutgoing();
    return settled;
  }

  /** Let whoever waits for `id`'s attempt go: it is over, or it is out of the outbox. */
  function settleOutgoing(id: string): void {
    const waiters = outgoingWaiters.get(id) || [];
    outgoingWaiters.delete(id);
    outgoingQueuedUnder.delete(id);
    for (const resolve of waiters) resolve();
  }

  // --- the whole backlog at once (`#2644 vibe-talk-send-backlog-server-drain`) -----------------
  //
  // The owner pressed retry once on dozens of held messages and watched them drain one at
  // a time, each waiting on its own confirmation. Now the queued backlog goes to the
  // server in ONE request: the server files each post durably, posts per destination in
  // the order written with destinations in parallel, and settles each post on the live
  // stream. A handed-over entry stays in this page's own store, visibly pending
  // (`sending`, phase `handed`), until its settle event arrives — not merely the batch's
  // acceptance — and a settle the page never hears of leaves the row exactly where a lost
  // answer leaves it today, for `#2614`'s rules on reopen. A server without the batch
  // route answers as unknown and the pump falls back to one attempt at a time, as before.

  let batchInFlight = false;
  let batchUnsupported = false;
  let batchScheduled = false;
  /** Entries marked for the hand-over now gathering, by id (`#2644`). */
  const handingTurn = new Set<string>();

  /**
   * Hand every queued, placed, keyed entry over in one request. Asked on every pump;
   * the asking is coalesced over one turn, so a backlog written or retried in one turn
   * goes as one batch, while a lone send goes at once rather than waiting to be joined.
   */
  function handOffQueued(): void {
    if (!deps.batch || batchInFlight || batchUnsupported) return;
    // Marked at once, in this turn: the row is sending from the tap, not from the
    // coalesced request a turn later. An entry waiting behind another (`#277`) is not
    // marked: its row still says what it waits for, and the server could not order it
    // against a reply whose destination is not yet known. One whose blocker is itself
    // marked for this same hand-over goes with it, in the order written: the marks of
    // one coalesced turn accumulate in `handingTurn` until the request goes.
    // A lone fresh send is not a backlog: it goes one at a time, as it always has, and
    // starts in the composer's own turn. Two or more waiting, or anything that has
    // been attempted before, is a backlog and goes at once.
    const eligible = [...outbox.values()].filter((entry) =>
      entry.state === "sending" && entry.phase === "queued" && !needsPlacing(entry) &&
      !entry.resolveOnly && IDEMPOTENCY_KEY.test(entry.id) && entry.remaining);
    if (!eligible.length) return;
    if (eligible.length < 2 && eligible.every((entry) => entry.fresh)) return;
    let marked = false;
    for (const entry of eligible) {
      const blocker = outgoingBlocker(entry);
      if (blocker && !handingTurn.has(blocker.id) && blocker.phase !== "handing") continue;
      entry.phase = "handing";
      handingTurn.add(entry.id);
      marked = true;
    }
    if (!marked) return;
    persistOutgoingMessages();
    renderOutgoingEverywhere();
    if (batchScheduled) return;
    batchScheduled = true;
    void Promise.resolve().then(() => {
      batchScheduled = false;
      handOffNow();
    });
  }

  /** The hand-over itself: every entry marked for it, in the order written. */
  function handOffNow(): void {
    if (!deps.batch || batchInFlight || batchUnsupported) return;
    handingTurn.clear();
    const queued = [...outbox.values()].filter((entry) =>
      entry.state === "sending" && entry.phase === "handing" && entry.remaining);
    // No online or credential pre-check: the request itself speaks, and a failure
    // falls back to one attempt at a time, whose own checks hold the row properly.
    if (!queued.length) return;
    batchInFlight = true;
    persistOutgoingMessages();
    const posts: OutgoingBatchPost[] = queued.map((entry) => {
      const wire = entry.wire && entry.wire.text === entry.remaining ? entry.wire : null;
      const post: OutgoingBatchPost = {
        channel_id: entry.channel,
        text: entry.remaining,
        idempotency_key: entry.id,
      };
      const replyTo = wire ? wire.replyTo : (entry.replyTo && !entry.continueIn ? entry.replyTo : null);
      const threadId = wire ? wire.threadId : (entry.continueIn || entry.threadId || null);
      if (replyTo) post.reply_to = replyTo;
      if (threadId) post.thread_id = threadId;
      if ((wire ? wire.postToMain : entry.postToMain === true) && !entry.continueIn) post.post_to_main = true;
      if ((wire ? wire.raw : entry.raw === true) && !entry.continueIn) post.raw = true;
      return post;
    });
    deps.batch(posts).then((answer) => {
      batchInFlight = false;
      if (!answer) {
        // An older server: never ask it again, and let the pump send as it always has.
        batchUnsupported = true;
        for (const entry of queued) {
          if (outbox.get(entry.id) === entry && entry.phase === "handing") entry.phase = "queued";
        }
        persistOutgoingMessages();
        pumpOutgoing();
        return;
      }
      const accepted = new Set(answer.accepted);
      for (const entry of queued) {
        if (outbox.get(entry.id) !== entry || entry.phase !== "handing") continue;
        if (!accepted.has(entry.id)) {
          entry.phase = "queued";
          continue;
        }
        entry.phase = "handed";
        entry.handedHere = true;
        const credential = outgoingQueuedUnder.has(entry.id)
          ? outgoingQueuedUnder.get(entry.id)! : currentCredential();
        const job: DispatchJob = { credential, stopped: false, cancel: null, attemptOver: false };
        outgoingJobs.set(entry.id, job);
        watchHanded(entry, job);
      }
      persistOutgoingMessages();
      renderOutgoingEverywhere();
      pumpOutgoing();
    }, () => {
      // The batch route itself failed: send one at a time for this page, as before,
      // rather than asking a failing route on every pump.
      batchInFlight = false;
      batchUnsupported = true;
      for (const entry of queued) {
        if (outbox.get(entry.id) === entry && entry.phase === "handing") entry.phase = "queued";
      }
      persistOutgoingMessages();
      pumpOutgoing();
    });
  }

  /** The outcome-ask body for a handed post: where its wire says it goes, under its key. */
  function handedBody(entry: DispatchEntry): OutgoingBody {
    const wire = entry.wire && entry.wire.text === entry.remaining ? entry.wire : null;
    const body: OutgoingBody = { text: entry.remaining, idempotency_key: entry.id };
    const replyTo = wire ? wire.replyTo : (entry.replyTo && !entry.continueIn ? entry.replyTo : null);
    const threadId = wire ? wire.threadId : (entry.continueIn || entry.threadId || null);
    if (replyTo) body.reply_to = replyTo;
    if (threadId) body.thread_id = threadId;
    if ((wire ? wire.postToMain : entry.postToMain === true) && !entry.continueIn) body.post_to_main = true;
    if ((wire ? wire.raw : entry.raw === true) && !entry.continueIn) body.raw = true;
    return body;
  }

  /**
   * While a handed post's settle has not arrived, ask what became of it, one ask at a
   * time: the event is the way a settle is learned, and this is its safety net for a
   * page whose stream is down or was reconnected across the settle. It posts nothing:
   * the outcome route only ever answers. An answer settles the row through the same
   * `noteSendSettled` the event drives.
   */
  function watchHanded(entry: DispatchEntry, job: DispatchJob): void {
    let unknownAsks = 0;
    const unknown = () => {
      unknownAsks += 1;
      if (unknownAsks < HANDED_UNKNOWN_ASKS) {
        if (!job.stopped && !job.attemptOver) deps.clock.setTimeout(tick, OUTGOING_PROGRESS_MS);
        return;
      }
      // The server does not know this post — purged, rolled back, or never filed:
      // it ends as unconfirmed for the reader, never as Sending for ever.
      noteSendSettled(entry.id, {
        state: "unconfirmed", posted: 0, parts: [],
        detail: "The server no longer holds this post, so whether it was posted cannot be confirmed.",
      });
    };
    const tick = () => {
      if (job.stopped || job.attemptOver || outbox.get(entry.id) !== entry || entry.phase !== "handed") return;
      outgoingOutcome(entry, handedBody(entry), 0, null).then((answer) => {
        if (job.stopped || job.attemptOver || outbox.get(entry.id) !== entry || entry.phase !== "handed") return;
        if (answer && answer.state === "failed") {
          noteSendSettled(entry.id, {
            state: "failed", posted: 0, parts: [],
            detail: String(answer.detail || ""), retryable: true,
          });
          return;
        }
        if (answer && answer.error === "partially_posted") {
          noteSendSettled(entry.id, {
            state: "partial", posted: Math.max(0, Number(answer.posted) || 0), parts: [],
            unsent: typeof answer.unsent === "string" ? answer.unsent : "",
            detail: typeof answer.detail === "string" ? answer.detail : null,
          });
          return;
        }
        if (answer && answer.state !== "posting" &&
            (Array.isArray(answer.parts) ? answer.parts.length : answer.posted)) {
          noteSendSettled(entry.id, { state: "posted", posted: 1, parts: [] });
          return;
        }
        if (!answer) {
          unknown();
          return;
        }
        deps.clock.setTimeout(tick, OUTGOING_PROGRESS_MS);
      }, () => {
        unknown();
      });
    };
    deps.clock.setTimeout(tick, OUTGOING_PROGRESS_MS);
  }

  /**
   * Settle a handed-over entry from its live-stream event: no round trip per message, and
   * the parts travel with the event. A post that landed in part keeps its unsent remainder
   * as `unconfirmed`, as a 207 leaves it today; a failed post is the server's permanent
   * refusal, left to the reader.
   */
  function noteSendSettled(id: string, settled: SendSettled): void {
    const entry = outbox.get(id);
    if (!entry || (entry.phase !== "handed" && entry.phase !== "handing")) return;
    if (settled.state === "posted") {
      // Drawn where its send belongs: an earlier send to the same destination still
      // handed over holds this settle until it settles, or the channel would show
      // the later message above the earlier one. Retried on the progress cadence.
      const destination = outgoingDestination(entry.channel, entry.threadId || null);
      for (const other of outbox.values()) {
        if (other === entry) break;
        if (other.channel !== entry.channel || other.state === "sent" || !other.remaining) continue;
        if (outgoingDestination(other.channel, other.threadId || null) !== destination) continue;
        entry.settledHeld = settled;
        deps.clock.setTimeout(() => {
          const held = entry.settledHeld;
          if (!held) return;
          entry.settledHeld = undefined;
          if (outbox.get(entry.id) === entry) noteSendSettled(entry.id, held);
        }, OUTGOING_PROGRESS_MS);
        return;
      }
      // The post's own answer settles the row through the one success path every send
      // takes (`dispatchOutgoingMessage`, asked without posting): the event says it
      // landed, and the parts, the receipt and the read it marks all follow from that
      // answer, exactly as a send this page posted itself. The ask runs beside the
      // drain, never in its way: the server already holds the outcome.
      const job = outgoingJobs.get(id);
      if (job) job.attemptOver = true;
      outgoingJobs.delete(id);
      entry.resolveOnly = { detail: entry.detail };
      entry.phase = "queued";
      entry.progress = null;
      entry.confirming = false;
      startOutgoing(entry);
      return;
    }
    const job = outgoingJobs.get(id);
    if (job) job.attemptOver = true;
    outgoingJobs.delete(id);
    entry.phase = "";
    entry.progress = null;
    entry.confirming = false;
    if (settled.state === "unconfirmed") {
      // It may have landed and no read could confirm it (`#2644` MUST 1): the
      // reader's to decide, with Retry or Dismiss — never an automatic re-post.
      entry.state = "unconfirmed";
      entry.mayHavePosted = true;
      entry.outcomeUnknown = true;
      entry.tickFailed = true;
      entry.detail = deps.redact(settled.detail
        ? deps.readableCause(settled.detail, deps.serviceOf(entry.channel))
        : "Its delivery could not be confirmed. Check the channel, then Retry or Dismiss.");
    } else if (settled.state === "partial") {
      entry.postedCount += Math.max(0, settled.posted || 0);
      entry.remaining = typeof settled.unsent === "string" ? settled.unsent : "";
      entry.state = "unconfirmed";
      entry.mayHavePosted = true;
      entry.tickFailed = true;
      entry.detail = deps.redact(settled.detail
        ? deps.readableCause(settled.detail, deps.serviceOf(entry.channel))
        : "The remaining delivery could not be confirmed.");
    } else {
      entry.state = "failed";
      entry.tickFailed = true;
      entry.detail = deps.redact(settled.detail
        ? deps.readableCause(settled.detail, deps.serviceOf(entry.channel))
        : "This message was not sent.");
      // A moment, not an answer (`#2644` with `#2614`): the server still holds the
      // post under this key, so handing it over again on the page's own schedule
      // cannot post it twice — the row says it failed and when it goes again, never
      // that it is still Sending. As with a post whose own answer was a moment's
      // failure, it reads unconfirmed: it may have posted, and only its thread waits.
      if (settled.retryable) {
        entry.state = "unconfirmed";
        entry.mayHavePosted = true;
        if (entry.handedHere) {
          const armed = planOutgoingRetry(entry, now(), "not-posted");
          if (armed) entry.retryingSince = entry.retryingSince || now();
        }
      }
    }
    settleOutgoing(id);
    persistOutgoingMessages();
    deps.renderRows();
    if (columnReplies.has(id)) deps.reportColumnReply(entry);
    pumpOutgoing();
  }

  /** Start every queued message that has nothing to wait for any more, in the order written. */
  function pumpOutgoing(): void {
    // Held posted settles first, in the order written: one whose destination has
    // cleared goes through its own settle now that the send before it has settled.
    for (const entry of [...outbox.values()]) {
      const held = entry.settledHeld;
      if (!held || outbox.get(entry.id) !== entry) continue;
      const destination = outgoingDestination(entry.channel, entry.threadId || null);
      let blocked = false;
      for (const other of outbox.values()) {
        if (other === entry) break;
        if (other.channel !== entry.channel || other.state === "sent" || !other.remaining) continue;
        if (outgoingDestination(other.channel, other.threadId || null) === destination) {
          blocked = true;
          break;
        }
      }
      if (!blocked) {
        entry.settledHeld = undefined;
        noteSendSettled(entry.id, held);
      }
    }
    handOffQueued();
    // Whether what waits is a backlog (two or more placed, keyed sends), which the
    // hand-over takes, or a lone send, which starts below as it always has.
    const batchBacklog = [...outbox.values()].filter((entry) =>
      entry.state === "sending" && entry.phase === "queued" && !needsPlacing(entry) &&
      !entry.resolveOnly && IDEMPOTENCY_KEY.test(entry.id) && entry.remaining).length >= 2;
    // Starting one can finish it at once — signed out, offline — and that asks for a pump of its own, which
    // makes this one go round again (`outgoingPump`).
    outgoingPump.pump(() => {
      for (const entry of [...outbox.values()]) {
        if (outbox.get(entry.id) !== entry || entry.state !== "sending" ||
            entry.phase !== "queued" || outgoingJobs.has(entry.id) || outgoingBlocker(entry)) continue;
        // The server takes the whole backlog at once where it has the batch route
        // (`#2644`): a placed, keyed entry waits for the hand-over, not for its own POST.
        // A lone fresh send is no backlog and starts here, as it always has.
        if (deps.batch && !batchUnsupported && !needsPlacing(entry) && !entry.resolveOnly &&
            IDEMPOTENCY_KEY.test(entry.id) && (batchBacklog || !entry.fresh)) continue;
        startOutgoing(entry);
      }
    });
  }

  /** One attempt for a message whose turn it is: placing a reply, or the POST. */
  function startOutgoing(entry: DispatchEntry): void {
    entry.fresh = false;
    // Under the credential it was queued under: a send made by one person is not made by another.
    const credential = outgoingQueuedUnder.has(entry.id) ? outgoingQueuedUnder.get(entry.id)! : currentCredential();
    const job: DispatchJob = { credential, stopped: false, cancel: null, attemptOver: false };
    outgoingJobs.set(entry.id, job);
    const placing = needsPlacing(entry);
    const over = () => {
      if (outgoingJobs.get(entry.id) === job) outgoingJobs.delete(entry.id);
      // An attempt that ended with no outcome is not started again, and again: only a reply it placed
      // is still to be sent, behind whatever is ahead of it where it goes.
      if (entry.state === "sending" && !(placing && !needsPlacing(entry))) {
        Object.assign(entry, { state: "failed", phase: "", detail: entry.detail || "This message was not sent." });
        persistOutgoingMessages();
      }
      if (entry.state !== "sending" || outbox.get(entry.id) !== entry) settleOutgoing(entry.id);
      pumpOutgoing();
    };
    void (placing ? placeOutgoingMessage(entry, job) : dispatchOutgoingMessage(entry, job)).then(over, over);
  }

  /**
   * Whether `entry` cannot go now, saying why on the entry: the sign-in it was queued under is gone,
   * or its channel is read-only. The browser's own idea of the connection is not asked: a phone can
   * report offline while the server answers (`#2730`), so the send is attempted, and a real network
   * failure is held for the connection by the attempt (`planOutgoingRetry`).
   */
  function outgoingCannotGo(entry: DispatchEntry, job: DispatchJob): boolean {
    if (!job.credential || currentCredential() !== job.credential) {
      entry.state = "failed";
      entry.detail = "Sign-in changed before this message was sent. Sign in and retry when ready.";
      return true;
    }
    if (!deps.channelWritable(entry.channel)) {
      entry.state = "failed";
      entry.detail = "This channel is read-only.";
      return true;
    }
    return false;
  }

  /**
   * Find out where a reply to a message the stream left unplaced goes (`placeReplyTarget`), and leave
   * it queued for that destination; `pumpOutgoing` posts it when its turn there comes.
   */
  async function placeOutgoingMessage(entry: DispatchEntry, job: DispatchJob): Promise<void> {
    if (job.stopped) return;
    // When this attempt started: the next one's wait counts from here (`planOutgoingRetry`).
    const startedAt = now();
    try {
      if (outgoingCannotGo(entry, job)) return;
      entry.phase = "placing";
      persistOutgoingMessages();
      renderOutgoingEverywhere();
      let thread: string | null = null;
      try {
        thread = await deps.placeReplyTarget(entry);
      } catch (error) {
        if (job.stopped) return;
        const failure = error as DispatchFailure;
        // Nothing has been posted, so this is a plain failure the reader can retry, never the
        // "unconfirmed" of a POST whose answer was lost.
        entry.state = "failed";
        // `#315 removed-reply-target`. Removed upstream: an answer, and the reader's to Edit or Dismiss.
        if (failure.removed) {
          entry.detail = "The message you answered was removed from the channel, so this was not posted anywhere.";
          return;
        }
        const cause = "The message you answered came in live, and whether it is in a thread could not " +
          `be found out, so this was not posted anywhere: ${failure.message}.`;
        // `#277 send-order`. A read that failed for a moment — timed out, lost its connection, met the
        // chat service's 5xx — goes again on its own, as a lost send does: posting nothing, it cannot
        // post anything twice, and every message written after this reply in its channel waits for
        // it. A message the read does not carry is an answer, and is left to the reader.
        const transient = Boolean(failure.network || failure.timedOut || (failure.status || 0) >= 500 ||
          failure.status === 408 || failure.status === 429 || (failure.gatewayStatus || 0) >= 500);
        const again = transient && planOutgoingRetry(entry, startedAt, true, failure.retryAfterMs || 0);
        if (again) entry.retryingSince = entry.retryingSince || startedAt;
        entry.detail = deps.redact(again ? cause : `${cause} Retry once the channel can be read.`);
        return;
      }
      if (job.stopped) return;
      entry.threadId = thread;
      entry.placement = null;
    } finally {
      if (entry.state === "sending" && !job.stopped) entry.phase = "queued";
      else entry.phase = "";
      persistOutgoingMessages();
      deps.renderRows();
    }
  }

  /**
   * The POST of `body` for `entry`'s attempt `job`, bounded by OUTGOING_TIMEOUT_MS and stopped by
   * `job.cancel`: its answer, or, after a lost answer, the post's own answer found without posting
   * (`askOutgoingOutcome`, `#448 send-dedupe`). Null when the attempt was stopped. Throws what the
   * POST threw otherwise. `armed` is handed the timeout's handle, for the caller to clear.
   */
  async function postOutgoing(
    entry: DispatchEntry,
    job: DispatchJob,
    body: OutgoingBody,
    controller: ReturnType<CancellationPort["create"]>,
    armed: (handle: TimerHandle | null) => void,
  ): Promise<PostAnswer | null> {
    if (body.idempotency_key) watchOutgoingProgress(entry, job, body);
    let timer: TimerHandle | null = null;
    const interruption = new Promise<never>((_resolve, reject) => {
      job.cancel = () => {
        if (controller) controller.abort();
        reject(new Error("The send was interrupted before delivery was confirmed."));
      };
      timer = deps.clock.setTimeout(() => {
        if (controller) controller.abort();
        const late = new Error("The send timed out before delivery was confirmed.") as DispatchFailure;
        late.timedOut = true;
        reject(late);
      }, OUTGOING_TIMEOUT_MS);
    });
    armed(timer);
    const sendTapAt = now();
    entry.sendStartedAt = entry.sendStartedAt || sendTapAt;
    let askedOutcome = false;
    try {
      const payload = await Promise.race([
        deps.api(`/api/v1/channels/${encodeURIComponent(entry.channel)}/reply?ack=accepted`, {
          method: "POST", body, ...(controller ? { signal: controller.signal } : {}),
        }) as Promise<PostAnswer | null>,
        interruption,
      ]);
      if (job.stopped) return null;
      // `#621 send-double-check`: phase one answered; phase two via the outcome long-poll.
      if (payload && payload.state === "accepted") {
        entry.serverMs = Number.isFinite(Number(payload.server_ms)) ? Number(payload.server_ms) : now() - sendTapAt;
        entry.serverTick = true;
        entry.tickFailed = false;
        persistOutgoingMessages();
        renderOutgoingEverywhere();
        const acceptedAt = now();
        askedOutcome = true;
        const found = await askOutgoingOutcome(entry, job, body);
        if (job.stopped) return null;
        if (!found) {
          const late = new Error("The send timed out before delivery was confirmed.") as DispatchFailure;
          late.timedOut = true;
          throw late;
        }
        entry.upstreamMs = found.timing && Number.isFinite(Number(found.timing.upstream_ms))
          ? Number(found.timing.upstream_ms) : now() - acceptedAt;
        entry.upstreamTick = !found.error;
        if (found.timing && Number.isFinite(Number(found.timing.server_ms))) entry.serverMs = Number(found.timing.server_ms);
        return found;
      }
      // Older server: one answer carried both phases; its split is unknown, so the
      // whole elapsed time is upstream-side and the server phase stays unknown.
      if (payload) {
        entry.serverTick = true;
        entry.upstreamMs = now() - sendTapAt;
        entry.upstreamTick = payload.error !== "partially_posted";
      }
      return payload;
    } catch (error) {
      if (timer !== null) deps.clock.clearTimeout(timer);
      armed(null);
      if (job.stopped) return null;
      // `#448 send-dedupe`. The answer was lost — the page stopped waiting, the connection dropped,
      // or something in front of the server answered for it — while the post may still be landing.
      // The owner saw a long message "fail", pressed Retry, and it arrived twice. So the server is
      // asked what became of it before anything is decided, posting nothing.
      const found = !askedOutcome && body.idempotency_key && answerLost(error as DispatchFailure)
        ? await askOutgoingOutcome(entry, job, body) : null;
      if (job.stopped) return null;
      if (!found) throw error;
      return found;
    }
  }

  /** Post one outbox entry whose turn it is. */
  async function dispatchOutgoingMessage(entry: DispatchEntry, job: DispatchJob): Promise<void> {
    if (job.stopped) return;
    let timer: TimerHandle | null = null;
    const controller = deps.cancellation.create();
    // Whether this attempt failed in a way that could succeed later — a timeout, a lost connection,
    // the provider's 5xx — rather than with an answer. Only such a failure goes again on its own.
    let transient = false;
    // Why going again cannot post the same words twice (`#2614`); `unknown` never goes again alone.
    let proof: RetryProof = "unknown";
    let fromPartial = false;
    let retryAfterMs = 0;
    // Whether this attempt itself never reached the server (`#2730`): the hold's offline word
    // follows the attempt, not whatever a later outcome ask observed.
    let networkFailure = false;
    // When this attempt started: the next one's wait counts from here (`planOutgoingRetry`).
    const startedAt = now();
    // The post's answer when it was found without posting (`settleFromServer`), and whether such an
    // ask found nothing, which leaves the entry, and what was said of it, as they were.
    let payloadFound: PostAnswer | null = null;
    let unchanged = false;
    try {
      if (outgoingCannotGo(entry, job)) return;
      entry.phase = "posting";
      persistOutgoingMessages();
      renderOutgoingEverywhere();
      const body: OutgoingBody = { text: entry.remaining };
      // `#263 post-split-per-provider`. The rest of a post whose first part went to the conversation
      // continues where the server said the parts after it went — the first part's thread, for a
      // provider that threads a long message under its first part — and without the reply target,
      // which only the first part carries.
      let replyTo = entry.replyTo && !entry.continueIn ? entry.replyTo : null;
      let threadId = entry.continueIn || entry.threadId || null;
      // `#1052 post-to-main`: asked to land top-level, answering by edge only. The rest of a post
      // cut in parts continues in the new root's thread as ever, so this rides only until then.
      let postToMain = entry.postToMain === true && !entry.continueIn;
      // `#1135 raw-message-page`: asked to go exactly as typed. As post-to-main, the marker rides
      // only until a post cut in parts continues elsewhere, so a remainder is never delivered raw
      // on its own.
      let raw = entry.raw === true && !entry.continueIn;
      // `#448 send-dedupe`. Where these words go is decided by the first attempt that sends them, and
      // every later one says the same, across reloads: the server answers a repeat under the key with
      // the post it made, and a page that has since drawn the reply into the thread it started must
      // not ask for it somewhere else. Only the unsent rest of a 207 is new words, placed afresh.
      if (entry.wire && entry.wire.text === entry.remaining) {
        ({ replyTo, threadId } = entry.wire);
        postToMain = entry.wire.postToMain === true && !entry.continueIn;
        raw = entry.wire.raw === true && !entry.continueIn;
      } else {
        entry.wire = { text: entry.remaining, replyTo, threadId, postToMain: entry.postToMain === true, raw: entry.raw === true };
      }
      if (replyTo) body.reply_to = replyTo;
      if (threadId) body.thread_id = threadId;
      if (postToMain) body.post_to_main = true;
      if (raw) body.raw = true;
      // The entry's id names this post on every attempt, across reloads, so the server can tell a
      // retry from a second message. `#448 send-dedupe`: sent to every provider, since the server
      // itself answers a repeat of a post that landed, or is landing, with that post. Only a provider
      // that honours it upstream (`channelPostsOnce`) also covers a part whose own answer was lost,
      // which is what an automatic retry needs; one attempt anywhere else and the entry can never
      // again prove a retry safe.
      if (IDEMPOTENCY_KEY.test(entry.id)) body.idempotency_key = entry.id;
      if (!channelPostsOnce(entry.channel) || !body.idempotency_key) entry.keyedOnly = false;
      entry.progress = null;
      // `#468 send-dedupe`. Only asking what became of an earlier attempt (`settleFromServer`):
      // nothing is posted, and with no record the entry is left as it was.
      if (entry.resolveOnly) {
        const found = body.idempotency_key ? await askOutgoingOutcome(entry, job, body) : null;
        if (job.stopped) return;
        if (!found) {
          Object.assign(entry, { state: "unconfirmed", detail: entry.resolveOnly.detail });
          unchanged = true;
          return;
        }
        entry.resolveOnly = null;
        payloadFound = found;
      }
      let payload = payloadFound;
      if (!payload) payload = await postOutgoing(entry, job, body, controller, (handle) => { timer = handle; });
      if (job.stopped) return;
      // `#621 send-double-check`: the outcome route says the post failed upstream, with why.
      if (payload && payload.error === "post_failed") {
        entry.state = "unconfirmed";
        entry.mayHavePosted = true;
        entry.tickFailed = true;
        entry.upstreamTick = false;
        outgoingObservations.delete(entry.id);
        entry.detail = deps.redact(payload.detail
          ? deps.readableCause(payload.detail, deps.serviceOf(entry.channel))
          : "The remaining delivery could not be confirmed.");
        // Only an attempt this page made retries on its own; an outcome found for an
        // earlier attempt (`resolveOnly`) leaves the send to the reader. The server still
        // holds the key and says the post was not sent: a positive not-posted answer (`#2614`).
        transient = !payloadFound;
        proof = "not-posted";
        return;
      }
      if (payload && payload.error === "partially_posted") {
        fromPartial = true;
        entry.postedCount += Math.max(0, Number(payload.posted) || 0);
        // Where the unsent text belongs, when the server says: the thread the parts already posted
        // went into. Absent means the conversation, or an older server, and changes nothing.
        if (typeof payload.thread_id === "string" && payload.thread_id && entry.postedCount > 0 &&
            payload.thread_id !== entry.threadId) {
          entry.continueIn = payload.thread_id;
        }
        // An adapter can lose an acknowledgement after delivery. Even a 207 is not proof that the
        // last attempted part failed to arrive; its unsent suffix is the ONLY safe retry candidate.
        entry.remaining = typeof payload.unsent === "string" ? payload.unsent : "";
        // `#444 send-refusal-reason`. Unless the server says the part that failed was answered, not
        // lost (`uncertain` false): then it is certainly not in the channel, and this is a send that
        // was not sent. Calling it unconfirmed — "Retrying cannot post it twice" — sent the owner
        // back to Retry four times over a refusal that the same words meet every time. An older
        // server does not say, and its 207 stays unconfirmed.
        const answered = payload.uncertain === false;
        entry.tickFailed = true;
        entry.upstreamTick = false;
        entry.state = answered ? "failed" : "unconfirmed";
        if (!answered || entry.postedCount > 0) entry.mayHavePosted = true;
        outgoingObservations.delete(entry.id);
        entry.detail = deps.redact(deps.refusalWords(payload.refusal, deps.serviceOf(entry.channel)) || (payload.detail
          ? deps.readableCause(payload.detail, deps.serviceOf(entry.channel))
          : "The remaining delivery could not be confirmed."));
        // Said by the server, which knows whether the provider answered or merely failed to; an
        // older server does not say, and its 207 is left to the reader.
        transient = payload.retryable === true && Boolean(entry.remaining);
        // The 207 itself proves what landed; the unsent remainder is positively not posted.
        // Only where the server says that remainder repeats as the same request, and it does
        // not start with the reply target (which would make it a different request): a
        // remainder the server cannot resend, or does not say it can, waits for the reader
        // (`#2614`, as `retriesItself` has always held for a reply's remainder).
        proof = payload.resumable === true &&
            !((entry.postedCount as number) > 0 && entry.replyTo && !entry.continueIn)
          ? "not-posted" : "unknown";
        // Also the server's to say: whether sending the unsent text again repeats the part that
        // failed as the same request, under the words and key it had. Where it does not — a code
        // block cut across that part, a part repeated among those posted — no later attempt can be
        // recognised as this one, so this entry can never again prove a retry safe. Not said, by an
        // older server, is not proof either.
        if (payload.resumable !== true) {
          entry.keyedOnly = false;
          entry.retryPoisoned = true;
        }
        return;
      }
      const parts = (payload && Array.isArray(payload.parts) && payload.parts.length
        ? payload.parts : payload && payload.posted ? [payload.posted] : []) as Array<OutgoingPart | null>;
      if (!parts.length || parts.some((part) => !part || !part.id ||
          (part.channel_id && String(part.channel_id) !== entry.channel))) {
        throw new Error("The server did not confirm which message was sent.");
      }
      entry.parts = parts.map((part) => ({
        ...part!, id: String(part!.id), channel_id: entry.channel, content: String(part!.content || ""),
      }));
      // `#430 threads-main-own-sent`. Sent from here: the read filters keep it in sight from now on.
      deps.noteOwnSent(entry.parts.map((part) => part.id));
      // `#263 post-split-per-provider`. The rest of a long post may have continued in its first
      // part's thread, where it is drawn rather than here; the receipt for it says which thread.
      if (!entry.threadId) entry.continueIn = entry.parts.slice(1).map((part) => deps.threadOf(part)).find(Boolean) || entry.continueIn;
      const observed = outgoingObservations.get(entry.id) || new Set<string>();
      entry.observedParts = entry.parts.filter((part) => observed.has(part.id)).map((part) => part.id);
      outgoingObservations.set(entry.id, new Set(entry.observedParts));
      entry.state = "sent";
      entry.retryingSince = undefined;
      entry.outcomeUnknown = false;
      entry.upstreamTick = true;
      entry.tickFailed = false;
      if (entry.upstreamMs === null) entry.upstreamMs = Math.max(0, now() - (entry.sendStartedAt || now()) - (entry.serverMs || 0));
      entry.detail = "";
      // `#500 sent-receipts-pile-up`. From now its receipt is shown for a while, then goes.
      entry.sentAt = now();
      deps.armSentReceipt(entry);
      // `#1983 vibe-talk-all-view-send-flash`. The reader does NOT follow their own
      // send to the foot: the follow moved every row on screen by the new row's
      // height (and, at the tap, by the outgoing row's), showed different messages
      // in their place while the post was on its way, and put them back as the
      // receipt went. The row is added at the foot where the reader stands; the
      // newest-line jump is offered for it, as for anything that lands below a
      // reader who is not on the newest line. (Before this, whether the reader
      // followed was decided BEFORE anything this answer changes is drawn,
      // because the first message sent can tell the page who "me" is, and then
      // every row of mine is drawn again as mine (`noteSelfAuthor`), narrower,
      // where a line may wrap onto one more.)
      const here = entry.channel === deps.selectedChannel();
      // Fitted to the keyboard (`#610`), the reader's place is the fitted box and
      // the list's foot under it, and a confirmed send is still followed there, as
      // that regime has always stood; the follow is decided before the row is
      // drawn, as it was. Everywhere else the row stands at the foot unfollowed.
      const pinned = here && deps.inDiscord() && deps.followsNewest(false) &&
        deps.keyboardFitted?.(false) === true;
      const sidePinned = here && deps.followsNewest(true) &&
        deps.keyboardFitted?.(true) === true;
      deps.noteSelfAuthor(entry.parts[0]!.author_id);
      // `#549 own-read-stored`. What he just said starts read, as the server recorded it before answering.
      deps.noteStartsRead(entry.parts);
      if (here) {
        for (const part of entry.parts) deps.appendPart(part);
        if (pinned) deps.scrollToNewest(false);
        if (sidePinned) deps.scrollToNewest(true);
      }
      // `#256 reply-marks-read`. Sent, so what it marks is read: what it answers, or the root of the
      // thread it starts (`#300 reply-marks-read`). Only here: a send that failed, or is unconfirmed,
      // answered nothing yet.
      if (entry.marksRead) deps.markSentRead(entry);
    } catch (error) {
      if (job.stopped) return;
      const failure = error as DispatchFailure;
      entry.tickFailed = true;
      entry.upstreamTick = false;
      if (entry.upstreamMs === null && entry.serverTick) {
        entry.upstreamMs = Math.max(0, now() - (entry.sendStartedAt || now()) - (entry.serverMs || 0));
      }
      entry.state = (failure.status || 0) >= 400 && (failure.status || 0) < 500 &&
          failure.status !== 408 && failure.status !== 429
        ? "failed" : "unconfirmed";
      if (entry.state === "unconfirmed") entry.mayHavePosted = true;
      outgoingObservations.delete(entry.id);
      // The page's own network sentence tells the reader to retry when the connection recovers,
      // which a row that may retry by itself must not say.
      entry.detail = deps.redact(failure.network
        ? "The connection to vibe-talk failed before delivery was confirmed."
        : (failure.gatewayStatus || 0) >= 500 ? `vibe-talk did not answer (HTTP ${failure.gatewayStatus}).`
          : deps.readableFailure(failure, deps.serviceOf(entry.channel)));
      // Never a refusal: a 4xx other than 408 and 429 is an answer, and asking again asks the
      // same question (`#2614`). A gateway's own 5xx page in front of this server is unanswered.
      transient = Boolean(failure.network || failure.timedOut || (failure.status || 0) >= 500 ||
        failure.status === 408 || failure.status === 429 ||
        (failure.gatewayStatus || 0) >= 500 || failure.gatewayStatus === 408);
      retryAfterMs = failure.retryAfterMs || 0;
      networkFailure = Boolean(failure.network);
      if (transient) {
        // `#2614 vibe-talk-send-auto-retry`. Why a repeat cannot post twice: the provider
        // honours the key; the device was offline, so the request never reached the server;
        // or the server itself answered (its own 5xx, 408 or 429, not a gateway's page and
        // not a gateway's JSON), which positively says this post was not posted. Anything
        // else lost its answer, and the outcome ask in `postOutgoing` already could not
        // answer: unknown, and the automatic path stops rather than risk a second post.
        if (entry.retryPoisoned) proof = "unknown";
        else if (retriesItself(entry)) proof = "keyed";
        else if (failure.network && !deps.online()) proof = "never-left";
        else if ((failure.status || 0) > 0 && !(failure.gatewayStatus || 0) && failure.code !== "error") proof = "not-posted";
        else proof = "unknown";
      }
    } finally {
      if (timer !== null) deps.clock.clearTimeout(timer);
      job.cancel = null;
      job.attemptOver = true;
      entry.phase = "";
      entry.progress = null;
      entry.confirming = false;
      entry.resolveOnly = null;
      if (transient && !job.stopped) {
        const armed = planOutgoingRetry(entry, startedAt, proof, retryAfterMs, networkFailure);
        if (armed) {
          entry.retryingSince = entry.retryingSince || startedAt;
          entry.outcomeUnknown = false;
        } else if (proof === "unknown" && !fromPartial && !(entry.postedCount > 0)) {
          // `#2614`. Unknown never re-posts on its own; only this send's thread waits. A post
          // already confirmed in part keeps its own words for the rest.
          entry.outcomeUnknown = true;
          entry.retryingSince = undefined;
        }
      }
      persistOutgoingMessages();
      deps.renderRows();
      // `#277 reply-in-column`. After the rows, the outbox's among them: what is said points at one. Not
      // for a send that signing out stopped, which is the sign-in screen's to explain.
      if (columnReplies.has(entry.id) && !job.stopped && !unchanged) deps.reportColumnReply(entry);
    }
  }

  // --- what became of a send whose answer was lost ---------------------------------------------------
  //
  // `#448 send-dedupe`. The owner sent a long message to a Slack channel, cut in three parts; it took
  // twelve seconds and the page showed it as failed: "that long message appeared to fail to send the
  // first time, and then on retry appeared to succeed, but apparently that caused message duplication."
  // The server had posted every part, under a key no Slack request carries. Now the server remembers
  // each keyed post itself (src/post_keys.rs), and:
  //
  //   * A send whose answer never came back — the page's own timeout, a dropped connection, a gateway's
  //     page in place of the server's answer — asks `POST .../reply/outcome`, which posts nothing and
  //     waits for a post still in flight. The post's own answer is then this attempt's answer: Sent, or
  //     the 207 of a post that landed in part. Only a post the server has no record of is left
  //     unconfirmed, as before, since that proves nothing either way.
  //   * Retry, by hand or on its own, carries the same key to every provider, and the server answers a
  //     repeat of a post that landed, or is landing, with that post.
  //   * While a send is slow, the row says which part is going ("Posting part 2 of 3…"), asked of the
  //     same route every OUTGOING_PROGRESS_MS, so a send that takes seconds never looks stuck.

  /** Whether `error` means the server's answer was lost rather than given. */
  function answerLost(error: DispatchFailure | null | undefined): boolean {
    // A gateway's 5xx is one whether its page is HTML (`gatewayStatus`) or JSON that is not this
    // server's error body (`code` "error", see `api`).
    return Boolean(error && (error.network || error.timedOut || (error.gatewayStatus || 0) >= 500 ||
      error.gatewayStatus === 408 || ((error.status || 0) >= 500 && error.code === "error")));
  }

  /** One ask of the outcome route for `body`'s post: its answer, `202` posting, or a thrown error. */
  function outgoingOutcome(entry: DispatchEntry, body: OutgoingBody, wait: number, signal: CancelSignal | null): Promise<PostAnswer | null> {
    return deps.api(`/api/v1/channels/${encodeURIComponent(entry.channel)}/reply/outcome?wait=${wait}`, {
      method: "POST", body, ...(signal ? { signal } : {}),
    }) as Promise<PostAnswer | null>;
  }

  /**
   * Ask what became of `entry`'s post until it has an answer, for at most OUTGOING_OUTCOME_MS: the
   * post's own answer (a 200's or a 207's body), or null where the server has no record of it, cannot
   * be reached, or the attempt was stopped.
   */
  async function askOutgoingOutcome(entry: DispatchEntry, job: DispatchJob, body: OutgoingBody): Promise<PostAnswer | null> {
    const until = now() + OUTGOING_OUTCOME_MS;
    entry.confirming = true;
    renderOutgoingEverywhere();
    try {
      while (!job.stopped && now() < until) {
        const controller = deps.cancellation.create();
        let timer: TimerHandle | null = null;
        // Each ask ends: a connection gone dead under it would otherwise hold this message, and every
        // one written after it to the same place, until the reader signed out.
        const stop = new Promise<never>((_resolve, reject) => {
          const end = () => {
            if (controller) controller.abort();
            reject(new Error("The ask went unanswered."));
          };
          job.cancel = end;
          timer = deps.clock.setTimeout(end, (OUTGOING_OUTCOME_WAIT_S + 10) * 1000);
        });
        let answer: PostAnswer | null;
        try {
          answer = await Promise.race([
            outgoingOutcome(entry, body, OUTGOING_OUTCOME_WAIT_S, controller && controller.signal), stop,
          ]);
        } catch (_error) {
          return null;
        } finally {
          if (timer !== null) deps.clock.clearTimeout(timer);
        }
        if (job.stopped) return null;
        if (answer && answer.state === "failed") {
          return { error: "post_failed", detail: String(answer.detail || ""), timing: answer.timing || null, uncertain: true };
        }
        if (!answer || answer.state !== "posting") return answer;
        noteOutgoingProgress(entry, answer);
      }
      return null;
    } finally {
      entry.confirming = false;
    }
  }

  /** Take a `202` posting answer's count of parts onto `entry`'s row. */
  function noteOutgoingProgress(entry: DispatchEntry, answer: PostAnswer): void {
    const posted = Math.max(0, Number(answer.posted) || 0);
    const parts = Math.max(0, Number((answer as { parts?: unknown }).parts) || 0);
    if (entry.progress && entry.progress.posted === posted && entry.progress.parts === parts) return;
    entry.progress = { posted, parts };
    renderOutgoingEverywhere();
  }

  /**
   * While `job`'s POST of `body` is on the wire, ask every OUTGOING_PROGRESS_MS how far it has got, one
   * ask at a time. Ends with the attempt. A failed ask changes nothing: it is only for the row's words.
   */
  function watchOutgoingProgress(entry: DispatchEntry, job: DispatchJob, body: OutgoingBody): void {
    const tick = () => {
      if (job.stopped || job.attemptOver || entry.confirming) return;
      outgoingOutcome(entry, body, 0, null).then((answer) => {
        if (!job.stopped && !job.attemptOver && answer && answer.state === "posting") noteOutgoingProgress(entry, answer);
      }, () => {}).finally(() => {
        if (!job.stopped && !job.attemptOver) deps.clock.setTimeout(tick, OUTGOING_PROGRESS_MS);
      });
    };
    deps.clock.setTimeout(tick, OUTGOING_PROGRESS_MS);
  }

  // --- sending again on its own ---------------------------------------------------------------------
  //
  // `#195 send-resilience`. The incident this answers: a slow chat service timed out two sends, each
  // was left as "Delivery unconfirmed. Check history before retrying", and the same words went
  // through from the service's own app a minute later. A send whose answer was lost may or may not
  // have landed, so sending it again is only safe where the second request is recognised as the
  // first. The server says where that is (`idempotent_posts_supported`): there each entry's id goes
  // with every attempt as its idempotency key, the server binds it to each part's text, and the
  // provider posts it at most once. After a partial post that holds for the unsent remainder only
  // where the server says the remainder is `resumable` — the part that failed goes again as the same
  // words under the same key. There, and only there, a transient failure goes again after 3 s, 6 s,
  // 12 s and then every 20 s, six times in all, sooner when the connection returns or the page comes
  // back into view, and then stops and offers Retry. Everywhere else the only automatic send is one
  // that never left the device — held while it knew it was offline, or a reply whose read to find out
  // which thread it goes in failed for a moment (`#277 send-order`), which posted nothing.
  //
  // `#277 send-order`. The waits were 5 s, 15 s and 45 s, counted from when the attempt FAILED. On a
  // slow bridge that was the wrong clock twice over: an attempt it takes half a minute to fail had
  // already waited that long, and a third wait of 45 s came after a failure that took a moment, when
  // a short wait would have found the bridge answering again — and every message written behind it
  // waits as long. So each wait now counts from when the failed attempt started (an attempt that took
  // longer than the wait goes again after the floor), and none is longer than OUTGOING_RETRY_MAX_MS.
  // The row says what it is waiting for and when; a message behind it says what it waits behind.
  //
  // Never after a reload: a reopened page has no record of what its last attempt did, and a send the
  // reader did not watch go out should not go out again on a page they did not ask to send from.
  // The decision itself — whether a send may go again, and when — is retries.ts's (`nextRetryAt`).

  /**
   * After a transient failure of the attempt that started at `startedAt`: arm the next automatic
   * attempt, or leave the row to the reader. Answers whether one was armed.
   *
   * `unposted`: the attempt posted nothing — finding out where a reply goes (`placeOutgoingMessage`)
   * — so going again is safe whether or not the provider honours a key, and spends one of the same
   * OUTGOING_RETRY_ATTEMPTS. `#277 send-order`.
   */
  /** Whether the page is in view; a harness without the answer is taken as in view. */
  function pageVisible(): boolean {
    try {
      return deps.visible ? deps.visible() : true;
    } catch (_error) {
      return true;
    }
  }

  function planOutgoingRetry(entry: DispatchEntry, startedAt: number, proof: RetryProof | boolean = "keyed", retryAfterMs = 0, offline = !deps.online()): boolean {
    const at = nextRetryAt(entry, startedAt, now(), channelPostsOnce, proof, retryAfterMs);
    if (at === null) return false;
    holdOutgoingMessage(entry, { at, offline, unsent: false });
    return true;
  }

  /**
   * Hold `entry` for an automatic send: at `at`, or sooner when the connection returns. A hold for the
   * connection keeps its own wait too (`#2730`): the browser's word on the connection can be wrong, and
   * its `online` event may never come, so a hold that waited for that alone kept the send, and every
   * send behind it, forever.
   */
  function holdOutgoingMessage(entry: DispatchEntry, { at, offline, unsent }: { at: number; offline: boolean; unsent: boolean }): void {
    cancelOutgoingRetry(entry.id);
    const delay = Math.max(0, at - now());
    const hidden = !offline && !pageVisible();
    const waiting: OutgoingRetryHold = { at, offline, unsent, identity: deps.identity(), timer: null };
    if (hidden) waiting.hidden = true;
    waiting.timer = deps.clock.setTimeout(() => fireOutgoingRetry(entry.id), delay);
    outgoingRetries.set(entry.id, waiting);
  }

  function cancelOutgoingRetry(id: string): void {
    const waiting = outgoingRetries.get(id);
    if (!waiting) return;
    if (waiting.timer !== null) deps.clock.clearTimeout(waiting.timer);
    outgoingRetries.delete(id);
  }

  /** The wait is over: go again, whatever the browser says of the connection (`#2730`); a real failure holds it again. */
  function fireOutgoingRetry(id: string): void {
    const waiting = outgoingRetries.get(id);
    const entry = outbox.get(id);
    if (!waiting || !entry) return;
    if (waiting.timer !== null) deps.clock.clearTimeout(waiting.timer);
    waiting.timer = null;
    if (!pageVisible()) {
      waiting.hidden = true;
      renderOutgoingEverywhere();
      return;
    }
    waiting.hidden = false;
    // Signed in as someone else since: this is not a send that person made.
    if (waiting.identity !== deps.identity()) {
      outgoingRetries.delete(id);
      entry.detail = "Sign-in changed before this message was sent again.";
      persistOutgoingMessages();
      renderOutgoingEverywhere();
      return;
    }
    // A hold for a connection was never an attempt, so it spends none of the automatic ones.
    const automatic = !waiting.unsent;
    deps.quietly(() => { void retryOutgoingMessage(id, automatic); });
  }

  /** The connection is back, or the page is in view again after its timers were held. */
  function resumeOutgoingRetries(): void {
    for (const [id, waiting] of [...outgoingRetries]) {
      if (!pageVisible()) continue;
      const due = waiting.offline || waiting.at <= now();
      if (due) fireOutgoingRetry(id);
    }
  }

  function stopOutgoingSends(): void {
    // Nothing goes out on its own for a credential that is going away.
    for (const id of [...outgoingRetries.keys()]) cancelOutgoingRetry(id);
    // Every message on its way, and every one waiting its turn behind another (`#277 send-order`),
    // which has no job of its own to stop.
    for (const entry of outbox.values()) {
      if (entry.state !== "sending") continue;
      const job = outgoingJobs.get(entry.id);
      if (job) job.stopped = true;
      const attempted = entry.phase === "posting";
      entry.state = attempted ? "unconfirmed" : "failed";
      if (attempted) entry.mayHavePosted = true;
      outgoingObservations.delete(entry.id);
      entry.detail = attempted ? "Sign-in changed before delivery was confirmed."
        : "Sign-in changed before this message was sent.";
      if (job && job.cancel) job.cancel();
      entry.phase = "";
      settleOutgoing(entry.id);
    }
    persistOutgoingMessages();
    renderOutgoingEverywhere();
  }

  /**
   * Take an entry out of the outbox, durably, in every column — and let the next message to its
   * destination go, which was waiting behind it (`#277 send-order`).
   */
  function dropOutgoing(id: string): boolean {
    const entry = outbox.get(id);
    // Already on its way from this page (`#2644` MUST 4 (g)): the row does not
    // disappear while its text may still post. It reads as checking, and the
    // outcome ask — or the settle event — shows what became of it.
    if (entry && entry.state === "sending" && entry.phase === "posting" && outgoingJobs.has(id)) {
      entry.state = "unconfirmed";
      entry.mayHavePosted = true;
      entry.detail = "Already sending — checking what became of it.";
      persistOutgoingMessages();
      renderOutgoingEverywhere();
      return false;
    }
    // Held by the server: tell it before the row goes, so the dismissed or edited
    // words are never posted by a later batch or a restart.
    if (entry && (entry.phase === "handed" || entry.phase === "handing" || entry.handedHere)) {
      if (deps.cancelBatch) {
        deps.cancelBatch([id]).then(() => {}, () => {});
      }
    }
    cancelOutgoingRetry(id);
    outbox.remove(id);
    outgoingObservations.delete(id);
    settleOutgoing(id);
    persistOutgoingMessages();
    pumpOutgoing();
    renderOutgoingEverywhere();
    return true;
  }

  return {
    queue: queueOutgoingMessage,
    retry: retryOutgoingMessage,
    schedule: scheduleOutgoingMessage,
    blocker: outgoingBlocker,
    credential: currentCredential,
    noteQueuedUnder: (id) => { outgoingQueuedUnder.set(id, currentCredential()); },
    retryOf: (id) => outgoingRetries.get(id),
    retryPending: (id) => outgoingRetries.has(id),
    testKey: (id) => IDEMPOTENCY_KEY.test(id),
    retriesItself,
    editable,
    waitingItsTurn,
    attempting,
    noteSendSettled,
    cancelRetry: cancelOutgoingRetry,
    hold: holdOutgoingMessage,
    drop: dropOutgoing,
    resumeRetries: resumeOutgoingRetries,
    stop: stopOutgoingSends,
    pump: pumpOutgoing,
  };
}







