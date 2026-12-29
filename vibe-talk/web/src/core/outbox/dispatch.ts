// Sending what the outbox holds (`#195 send-resilience`, `#277 send-order`, `#448
// send-dedupe`, `#621 send-double-check`, `#1052 post-to-main`; `#624
// voice-page-modularity`, moved from the legacy script into core/outbox; mu-readcore):
// queueing in the order written, one attempt at a time for a destination, placing a reply
// whose thread is still to be found out, the POST and what became of a lost answer, and the
// automatic retries those attempts arm. The page supplies the transport-shaped API call,
// the clock and timers, the credential, the rendering, and placing a reply's target; this
// owner holds every attempt, wait, queued credential and automatic-retry hold.

import { OUTGOING_RETRY_FLOOR_MS, nextRetryAt, outgoingRetryWait, retriesItself as retryDecision } from "./retries.ts";
import type { RetryProof } from "./retries.ts";
import { createOutboxPump, createSendNumbers } from "./pump.ts";
import { editableSend as editableDecision, waitingItsTurn as waitingDecision } from "./state.ts";
import type { OutboxStore } from "./store.ts";
import type { OutgoingPart, OutgoingWire } from "./saved.ts";
import { convertMentions, mentionPicksOf } from "../../foundation/index.ts";
import type { MentionPick } from "../../foundation/index.ts";
import type { CancelSignal, CancellationPort, ClockPort, TimerHandle } from "../../ports/index.ts";

const OUTGOING_TIMEOUT_MS = 60000;
// `#448 send-dedupe`. After a send whose answer never came back, how long the page keeps asking
// the server what became of it (`askOutgoingOutcome`), each ask waiting up to OUTGOING_OUTCOME_WAIT_S
// for a post still in flight; and how often a slow send asks how far it has got.
const OUTGOING_OUTCOME_MS = 120000;
const OUTGOING_OUTCOME_WAIT_S = 20;
const OUTGOING_PROGRESS_MS = 2000;
// `#3507 uncertain-send-blocks-later`. How many confirmation asks may fail to settle an accepted
// post, while the page has observed the server reachable, before the row goes to the reader as
// may-have-posted and stops holding what is behind it. The asks run on the retry waits (3 s, 6 s,
// 12 s, then 20 s), so six gives an ordinary slow confirmation about a minute of waits, plus
// whatever the asks themselves took, before order yields. Asks that never reached the server
// don't count: nothing behind the send could have gone anywhere then either, and `#2869`'s
// confirm-on-reconnect must not be spent in a tunnel.
const OUTGOING_CONFIRM_ASKS = 6;

/** What a composer or reply box asks the outbox to send: the legacy request shape, unchanged. */
export interface OutgoingRequest {
  channel: string;
  threadId?: string | null;
  replyTo?: string | null;
  text: string;
  marksRead?: string | null;
  /** The thread `marksRead` stands in, captured with it (`#3470 vibe-talk-system-messages`); never the destination, which post-to-main nulls. */
  marksReadThread?: string | null;
  placement?: "unknown";
  /** Land top-level answering `replyTo` by edge only (`#1052 post-to-main`). */
  postToMain?: boolean;
  /** Post the words exactly as typed, marked raw for what carries them on (`#1135 raw-message-page`). */
  raw?: boolean;
  /** Open a thread under this title in a thread-only channel (`#2858`); absent otherwise. */
  threadTitle?: string;
  /** The people the writer picked to mention (`#2859`): each picked `@Name` in `text` goes as its real mention. A raw send takes the words exactly as typed, picks included in that. */
  mentions?: readonly MentionPick[];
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
  threadTitle?: string;
  placement?: "unknown" | null;
  replyTo?: string | null;
  marksRead?: string | null;
  /** The thread `marksRead` stands in, as the request captured it or placement found it (`#3470`). */
  marksReadThread?: string | null;
  originView: string;
  text: string;
  /** What is still to go, with picked mentions already made real (`#2859`); `text` keeps the words as written. */
  remaining: string;
  /** The people this send picked to mention (`#2859`), for drawing its unsent remainder by name. */
  mentions: MentionPick[];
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
  /** Confirmation asks armed for this send since its last post (`#2869`); this count shapes the waits. */
  confirmAsks?: number;
  /** Confirmation asks since its last post that couldn't settle it while the server was reachable (`#3507`). */
  confirmUnsettled?: number;
  /** This page's own attempt was accepted by the server (`#2869`): its confirmation asks may settle it. */
  confirmOwn?: boolean;
  /** When automatic retrying of this send began (`#2614`); cleared when it is sent or retried by hand. */
  retryingSince?: number;
  /** The outcome check could not say whether this send posted (`#2614`): it waits for a person. */
  outcomeUnknown?: boolean;
  /** The server said a remainder cannot be resent as the same request: no attempt proves safe again. */
  retryPoisoned?: boolean;
  /**
   * The server process this entry's last post was attempted against (`#2869` leg A), recorded
   * when that attempt started: a no-record outcome answer naming this same boot and
   * `never_received` proves the post never reached it. Null where no attempt has posted, or
   * the server never named a boot.
   */
  attemptBootId?: string | null;
  progress?: { posted: number; parts: number } | null;
  confirming?: boolean;
  /**
   * A credential forget marked this entry (`#3469` fold): asking what became
   * of it may learn what landed, and nothing automatic may post it, retry a
   * remainder or mark Done behind it. The flag is the entry's rather than
   * one settle's, because a stream echo, a confirmation hold put back from
   * Dismiss and a reload all meet the entry after that settle is over. Only
   * the reader's Retry clears it here; Edit clears it by dropping the entry
   * and keeping the words as a draft (`takeback.ts`).
   */
  askOnly?: boolean;
  /** This attempt only asks what became of an earlier one, and posts nothing itself. */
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
  open_thread_title?: string;
  idempotency_key?: string;
}

/** A send failure as dispatch branches on it. */
export type DispatchFailure = Error & {
  network?: boolean;
  timedOut?: boolean;
  /** The server accepted the post and its confirmation was then lost (`#2869`). */
  accepted?: boolean;
  /** The outcome ask proved this attempt's post never reached the server process it was sent to (`#2869` leg A). */
  neverLeft?: boolean;
  /** The error body the server answered with, where it carried one (`ApiRequestError.body`). */
  body?: unknown;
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
  /** Held to ask what became of an accepted send, never to post it again (`#2869`). */
  confirmOnly?: boolean;
  /** Inherited from the entry when the hold was armed (`#3469` fold), never passed in by a caller who might forget it. */
  askOnly?: boolean;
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
  token(): string;
  captureCredential?(): () => boolean;
  identity(): unknown;
  online(): boolean;
  /** The server process client-config last named (`boot_id`, `#2869` leg A), or null where none was named. */
  serverBoot(): string | null;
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
  /** `#2858`: a titled send landed in the thread it opened, on the channel still selected. */
  openedThread?(entry: DispatchEntry, threadId: string): void;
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
  cancelRetry(id: string): void;
  hold(entry: DispatchEntry, hold: { at: number; offline: boolean; unsent: boolean; confirmOnly?: boolean }): void;
  drop(id: string): void;
  resumeRetries(): void;
  stop(): void;
  pump(): void;
}

interface DispatchJob {
  credential: string;
  stopped: boolean;
  /** Finding out where a reply goes, rather than posting it (`#3469`: stopping treats the two differently). */
  placing: boolean;
  cancel: (() => void) | null;
  attemptOver: boolean;
  stands: () => boolean;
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

  // `#3469`: stopping only happens once a forget runs, so a job's
  // landings, its progress ticks and its finally ask the capture the
  // job started under beside it. Asking is what notices another
  // tab's swap in the gap behind the client's last check, and the
  // forget that follows stops the job properly.
  const stopped = (job: DispatchJob): boolean => job.stopped || !job.stands();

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
      // `#2859`: the words still to go carry each picked mention made real, once, here — a retry
      // or a remainder then sends the same words every time, and `text` keeps `@Name` for the
      // row and for Edit. A raw send goes exactly as typed, so nothing is converted for it.
      remaining: request.raw ? request.text.trim()
        : convertMentions(request.text.trim(), request.mentions ?? []).text,
      mentions: mentionPicksOf([...(request.mentions ?? [])]),
      state: "sending", phase: "queued",
      parts: [], observedParts: [], postedCount: 0, detail: "", keyedOnly: true, mayHavePosted: false,
      continueIn: null, wire: null, sentAt: 0,
      // `#621 send-double-check`: two-phase durations from the Send tap, and tick states.
      sendStartedAt: now(), serverMs: null, upstreamMs: null,
      serverTick: false, upstreamTick: false, tickFailed: false, showTimes: false,
    };
    outbox.add(entry);
    if (column) columnReplies.set(id, column);
    return scheduleOutgoingMessage(entry);
  }

  /**
   * Send a failed or unconfirmed entry again: because the reader tapped Retry, or — `automatic` —
   * because its wait for an automatic retry ran out. `held` is a hold firing
   * either way, since an unsent hold spends no automatic attempt and so
   * isn't `automatic`, but nobody pressed anything for it either.
   */
  function retryOutgoingMessage(id: string, automatic = false, held = false): Promise<void> | undefined {
    const entry = outbox.get(id);
    if (!entry || entry.state === "sending" || entry.state === "sent" || !entry.remaining) return undefined;
    cancelOutgoingRetry(id);
    // `#3469` fold. An automatic hold isn't a fresh decision by anybody, so
    // it doesn't send an ask-only entry: a plain hold put back from Dismiss,
    // say, whose ask marker the saved copy didn't carry. The one automatic
    // continuation that may go is an ask still being placed (`resolveOnly`
    // stands), and dispatch holds that to asking when it gets there.
    if ((automatic || held) && entry.askOnly && !entry.resolveOnly) return undefined;
    // A person deciding starts the automatic schedule again, should this attempt fail too.
    entry.retriesUsed = automatic ? (entry.retriesUsed || 0) + 1 : 0;
    if (!automatic) {
      entry.retryingSince = undefined;
      entry.outcomeUnknown = false;
    }
    if (!deps.channelWritable(entry.channel)) {
      entry.detail = "This channel is read-only.";
      persistOutgoingMessages();
      // `#3507 uncertain-send-blocks-later`: the hold this retry cancelled may have been the
      // only thing holding the queue behind an uncertain send, so what's behind it gets judged
      // on its own terms rather than standing queued.
      pumpOutgoing();
      renderOutgoingEverywhere();
      return undefined;
    }
    // The reader pressing Retry is the decision the forget was waiting for,
    // made under the token standing now (`#3469` fold). Only once the retry
    // can actually go: a read-only channel refusing it hasn't sent anything,
    // so it doesn't leave the entry open to a stream echo either.
    if (!automatic && !held) entry.askOnly = false;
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
  //     thread in it or none — has been SENT, with the one exception below. One still sending,
  //     waiting to retry, waiting for the connection, still being confirmed, or failed and waiting
  //     for the reader holds every later one to that destination, whose row says what it is waiting
  //     behind and why. When that one is sent the queue drains in order; when it is dismissed, or
  //     edited back into its box, the next one goes.
  //   * `#3507 uncertain-send-blocks-later` (owner UI P0 item 175). A send that may already have
  //     posted, with nothing armed to move it, holds nobody: the may-have-posted row, one a closed
  //     page left unconfirmed, and the unsent rest of a partial post the server wouldn't call
  //     resumable. `#2614` left that case holding its own thread, so nothing written after it went
  //     until the reader adjudicated a row the page itself couldn't, and a reload made it worse,
  //     since retry holds aren't saved. The boundary is the state the page holds the send in, not
  //     a proof about the post. A send in `failed` — a permanent refusal among them — keeps its
  //     place, because holding the queue is what keeps its Retry landing where it was written. A
  //     post the server positively said wasn't sent can still be passed over once its hold goes
  //     away without an attempt, through a reload, a changed sign-in or a read-only channel, since
  //     it stands unconfirmed then and nothing here remembers the proof. That is the right side to
  //     err on: the page no longer knows, and the row doesn't claim it does. An uncertain send may
  //     already stand in its place, which is where later messages belong after it. If it hadn't
  //     landed and the reader retries it once they've gone, it lands after them under its own key —
  //     the reader's decision when they make it. Nothing re-posts on its own that didn't before.
  //     A confirmation that never settles reaches the same state rather than holding the lane
  //     forever (`planConfirmRetry`): after OUTGOING_CONFIRM_ASKS asks that couldn't settle it
  //     while the server was reachable, the reader gets the may-have-posted row and the queue
  //     drains. From the reader's seat a row stuck asking piles messages up exactly as one stuck
  //     on may-have-posted does, whatever its words, and asking posts nothing, so stopping the
  //     asks can't post anything twice.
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
  //     well as its own: a message written later into that thread waits for it too, where an
  //     automatic remainder is armed for it.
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
   * Whether `entry` may already have posted and nothing in the page will move it (`#3507
   * uncertain-send-blocks-later`): unconfirmed, with no automatic hold armed — no re-post, no hold
   * for the connection, no confirmation ask still to make, and a hold waiting out a hidden page
   * counts as armed. An unconfirmed send the page is still moving answers false here, which is
   * what keeps an ordinary transient failure, and a slow confirmation, from breaking the order.
   * No attempt test is wanted beside those two: an attempt runs as `sending`, turns unconfirmed
   * only in its own tail, and decides its hold before anything draws a row, so a row drawn there
   * already tells the truth about the queue behind it.
   */
  function uncertainAndIdle(entry: DispatchEntry): boolean {
    return entry.state === "unconfirmed" && !outgoingRetries.has(entry.id);
  }

  /**
   * The message `entry` has to wait for before it can go, or null when it can go now: by the rules
   * above, the first earlier message in one of its lanes not yet sent and not merely uncertain, an
   * earlier reply in its channel not yet placed, or a POST in one of its lanes already on the wire.
   * For a reply still to be placed, only an earlier one not yet placed either: one read places both.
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
      // `#3507 uncertain-send-blocks-later`: passed over in every lane it posts in, and as an
      // unplaced reply too, since a reply whose delivery nobody can confirm was posted somewhere
      // or nowhere and either way nothing here will settle it. What follows keeps its own order:
      // the first send behind it that the page still moves holds the rest as it always did.
      if (uncertainAndIdle(other)) continue;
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

  /** Start every queued message that has nothing to wait for any more, in the order written. */
  function pumpOutgoing(): void {
    // Starting one can finish it at once — signed out, offline — and that asks for a pump of its own, which
    // makes this one go round again (`outgoingPump`).
    outgoingPump.pump(() => {
      for (const entry of [...outbox.values()]) {
        if (outbox.get(entry.id) !== entry || entry.state !== "sending" ||
            entry.phase !== "queued" || outgoingJobs.has(entry.id) || outgoingBlocker(entry)) continue;
        startOutgoing(entry);
      }
    });
  }

  /** One attempt for a message whose turn it is: placing a reply, or the POST. */
  function startOutgoing(entry: DispatchEntry): void {
    // `#3469` fold, the backstop under every door: an ask-only entry starts
    // only as an ask. The known doors already hold that — settles set
    // `resolveOnly`, automatic retries and the load refuse the rest — but a
    // queued entry is exactly what some later pump would post without ever
    // having decided anything, so the attempt itself won't start as a post.
    if (entry.askOnly && !entry.resolveOnly) {
      entry.state = entry.mayHavePosted ? "unconfirmed" : "failed";
      entry.phase = "";
      entry.detail = entry.detail || (entry.mayHavePosted
        ? "Sign-in changed before delivery was confirmed."
        : "Sign-in changed before this message was sent.");
      persistOutgoingMessages();
      renderOutgoingEverywhere();
      settleOutgoing(entry.id);
      return;
    }
    // Under the credential it was queued under: a send made by one person is not made by another.
    const credential = outgoingQueuedUnder.has(entry.id) ? outgoingQueuedUnder.get(entry.id)! : currentCredential();
    const placing = needsPlacing(entry);
    const job: DispatchJob = { credential, stopped: false, placing, cancel: null, attemptOver: false,
      stands: deps.captureCredential?.() ?? (() => true) };
    outgoingJobs.set(entry.id, job);
    const over = () => {
      if (outgoingJobs.get(entry.id) === job) outgoingJobs.delete(entry.id);
      // `#3469`. A stopped job touches nothing: stopping already decided
      // the entry, cleared the attempt's flags and settled its waiters, and the
      // entry may belong to a fresh Retry by now, whose waiter this would
      // otherwise resolve by id while failing an attempt that's genuinely
      // running. The pump runs either way, since a Retry queued behind a
      // stopped posting job is started by that pump and by nothing else.
      if (!stopped(job)) {
        // An attempt that ended with no outcome is not started again, and again: only a reply it placed
        // is still to be sent, behind whatever is ahead of it where it goes.
        if (entry.state === "sending" && !(placing && !needsPlacing(entry))) {
          Object.assign(entry, { state: "failed", phase: "", detail: entry.detail || "This message was not sent." });
          persistOutgoingMessages();
        }
        if (entry.state !== "sending" || outbox.get(entry.id) !== entry) settleOutgoing(entry.id);
      }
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
    if (stopped(job)) return;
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
        if (stopped(job)) return;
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
        // it. A message the read does not carry is an answer, and is left to the reader. An
        // ask-only entry is only ever here as an ask (`startOutgoing`), and its
        // hold inherits both that marker and the flag, so placing it again
        // still ends in asking rather than posting (`#3469` fold).
        const transient = Boolean(failure.network || failure.timedOut || (failure.status || 0) >= 500 ||
          failure.status === 408 || failure.status === 429 || (failure.gatewayStatus || 0) >= 500);
        const again = transient && planOutgoingRetry(entry, startedAt, true, failure.retryAfterMs || 0);
        if (again) entry.retryingSince = entry.retryingSince || startedAt;
        entry.detail = deps.redact(again ? cause : `${cause} Retry once the channel can be read.`);
        return;
      }
      if (stopped(job)) return;
      entry.threadId = thread;
      // `#3470 vibe-talk-system-messages`: placement's answer is the target's own thread
      // where it stands in one, read from the store or the channel itself, so it
      // corrects a guard captured earlier as well as filling an empty one. A root
      // answers null, and that takes nothing away: the guard may already name the
      // thread it heads, and the server's store row covers a root by its own id.
      if (thread) entry.marksReadThread = thread;
      entry.placement = null;
    } finally {
      // `#3469`. Stopped, this `finally` is a no-op: the stop already
      // persisted and rendered, and clearing the phase here would clear
      // the fresh attempt's, which is placing again by now.
      if (!stopped(job)) {
        entry.phase = entry.state === "sending" ? "queued" : "";
        persistOutgoingMessages();
        deps.renderRows();
      }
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
    // `#2869` leg A: which server process this attempt posts to, taken now — before the POST —
    // so a later no-record answer can be told apart from a restarted server's.
    entry.attemptBootId = deps.serverBoot();
    let askedOutcome = false;
    try {
      const payload = await Promise.race([
        deps.api(`/api/v1/channels/${encodeURIComponent(entry.channel)}/reply?ack=accepted`, {
          method: "POST", body, ...(controller ? { signal: controller.signal } : {}),
        }) as Promise<PostAnswer | null>,
        interruption,
      ]);
      if (stopped(job)) return null;
      // `#621 send-double-check`: phase one answered; phase two via the outcome long-poll.
      if (payload && payload.state === "accepted") {
        entry.serverMs = Number.isFinite(Number(payload.server_ms)) ? Number(payload.server_ms) : now() - sendTapAt;
        entry.serverTick = true;
        entry.tickFailed = false;
        persistOutgoingMessages();
        renderOutgoingEverywhere();
        const acceptedAt = now();
        askedOutcome = true;
        const ask = await askOutgoingOutcome(entry, job, body);
        const found = ask.found;
        if (stopped(job)) return null;
        if (!found) {
          const late = new Error("The send timed out before delivery was confirmed.") as DispatchFailure;
          late.timedOut = true;
          // The server holds this post's claim and the ask merely could not learn its end
          // (`#2869`): asking again posts nothing, so the attempt holds to ask, not to re-post.
          // A no-record answer is not that: it proves nothing either way and stays the reader's —
          // unless it proves the post never reached this process (`neverLeft`, leg A), which
          // frees the attempt to post again instead.
          if (ask.neverLeft) late.neverLeft = true;
          else if (!ask.unknown) late.accepted = true;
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
      if (stopped(job)) return null;
      // `#448 send-dedupe`. The answer was lost — the page stopped waiting, the connection dropped,
      // or something in front of the server answered for it — while the post may still be landing.
      // The owner saw a long message "fail", pressed Retry, and it arrived twice. So the server is
      // asked what became of it before anything is decided, posting nothing.
      const ask = !askedOutcome && body.idempotency_key && answerLost(error as DispatchFailure)
        ? await askOutgoingOutcome(entry, job, body) : null;
      const found = ask ? ask.found : null;
      if (stopped(job)) return null;
      if (!found) {
        // The ask proved the post never reached the server process it was sent to (`#2869` leg A):
        // the failure carries that proof, and the attempt may post again on its own.
        if (ask && ask.neverLeft) (error as DispatchFailure).neverLeft = true;
        throw error;
      }
      return found;
    }
  }

  /** Post one outbox entry whose turn it is. */
  async function dispatchOutgoingMessage(entry: DispatchEntry, job: DispatchJob): Promise<void> {
    if (stopped(job)) return;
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
    // `#3469` fold. An ask-only entry's ask learns what landed and stops
    // there, whichever door asked — the forget's settle, a stream echo, a
    // confirmation hold: no fresh post on a never-left answer, no automatic
    // retry of a remainder or after a failure landing the answer, and no
    // Done write behind a send it finds. The entry stays the reader's to
    // retry under the token standing when they do.
    const askOnly = entry.askOnly === true;
    // The server accepted this post and its confirmation was lost, or a confirmation ask could not
    // reach the server (`#2869`): hold to ask again, which posts nothing, instead of stopping.
    let confirmAgain = false;
    let confirmOffline = false;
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
      // `#2858`: the title opens the thread once. A 207 that named where the rest goes
      // (`continueIn`) has already opened it, so the remainder carries no title again.
      let threadTitle = entry.continueIn ? undefined : entry.threadTitle;
      // `#448 send-dedupe`. Where these words go is decided by the first attempt that sends them, and
      // every later one says the same, across reloads: the server answers a repeat under the key with
      // the post it made, and a page that has since drawn the reply into the thread it started must
      // not ask for it somewhere else. Only the unsent rest of a 207 is new words, placed afresh.
      if (entry.wire && entry.wire.text === entry.remaining) {
        ({ replyTo, threadId } = entry.wire);
        postToMain = entry.wire.postToMain === true && !entry.continueIn;
        raw = entry.wire.raw === true && !entry.continueIn;
        threadTitle = entry.continueIn ? undefined : entry.wire.threadTitle;
      } else {
        entry.wire = { text: entry.remaining, replyTo, threadId, postToMain: entry.postToMain === true, raw: entry.raw === true,
          ...(threadTitle ? { threadTitle } : {}) };
      }
      if (replyTo) body.reply_to = replyTo;
      if (threadId) body.thread_id = threadId;
      if (postToMain) body.post_to_main = true;
      if (raw) body.raw = true;
      if (threadTitle) body.open_thread_title = threadTitle;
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
        const ask = body.idempotency_key ? await askOutgoingOutcome(entry, job, body) : { found: null, unknown: false, neverLeft: false };
        const found = ask.found;
        if (stopped(job)) return;
        if (!found && ask.neverLeft && !askOnly) {
          // The earlier post provably never reached the server process it was sent to
          // (`#2869` leg A): nothing was posted, so this attempt simply posts, as a fresh one.
          // Not where the ask was a forget's: never-left is then exactly what
          // the reader needs to know before deciding for themselves, and the
          // branch below leaves the entry unconfirmed for their Retry.
          entry.resolveOnly = null;
          entry.confirmAsks = 0;
          entry.confirmUnsettled = 0;
          entry.confirmOwn = false;
        } else if (!found) {
          Object.assign(entry, { state: "unconfirmed", detail: entry.resolveOnly.detail });
          unchanged = true;
          // An ask that never reached the server proves nothing about the post (`#2869`): hold to
          // ask again. A no-record answer still leaves the send to the reader, as before — and
          // where this page's own accepted post is the one the server lost, it says so.
          if (!ask.unknown && !ask.neverLeft && body.idempotency_key) {
            confirmAgain = true;
            confirmOffline = !deps.online();
          } else if (entry.confirmOwn) {
            entry.outcomeUnknown = true;
            entry.retryingSince = undefined;
          }
          return;
        }
        entry.resolveOnly = null;
        payloadFound = found;
      } else {
        // A fresh post of this page's: its confirmation asks start their count again (`#2869`).
        entry.confirmAsks = 0;
        entry.confirmUnsettled = 0;
        entry.confirmOwn = false;
      }
      let payload = payloadFound;
      if (!payload) payload = await postOutgoing(entry, job, body, controller, (handle) => { timer = handle; });
      if (stopped(job)) return;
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
        // earlier attempt (`resolveOnly`) leaves the send to the reader — unless the ask was
        // this page's own confirmation chain for an attempt it made (`#2869`). The server still
        // holds the key and says the post was not sent: a positive not-posted answer (`#2614`).
        transient = !askOnly && (!payloadFound || entry.confirmOwn === true);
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
        transient = !askOnly && payload.retryable === true && Boolean(entry.remaining);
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
      // Drawing a part saves the scope, which can forget nested here
      // (`#3469`); no Done write or thread opening follows the clear.
      if (stopped(job)) return;
      // `#256 reply-marks-read`. Sent, so what it marks is read: what it answers, or the root of the
      // thread it starts (`#300 reply-marks-read`). Only here: a send that failed, or is unconfirmed,
      // answered nothing yet.
      if (entry.marksRead && !askOnly) deps.markSentRead(entry);
      // `#2858`: the new thread opens in view, only where its channel is still the one
      // selected (`here`, decided above, and checked again where the page opens it).
      const opened = entry.threadTitle && here ? deps.threadOf(entry.parts[0]!) : null;
      if (opened) deps.openedThread?.(entry, opened);
    } catch (error) {
      if (stopped(job)) return;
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
      // Nor an ask-only entry (`#3469` fold): an ask made no post of its own,
      // so a failure here — landing the answer, say — has no post to retry
      // on its own, whatever shape the failure arrived in.
      transient = !askOnly && Boolean(failure.network || failure.timedOut || (failure.status || 0) >= 500 ||
        failure.status === 408 || failure.status === 429 ||
        (failure.gatewayStatus || 0) >= 500 || failure.gatewayStatus === 408);
      retryAfterMs = failure.retryAfterMs || 0;
      networkFailure = Boolean(failure.network);
      // Accepted, then unconfirmed (`#2869`): this page's attempt, so its confirmation asks may
      // settle it, and the hold they take is to ask again, never to post again.
      if (failure.accepted) {
        confirmAgain = true;
        confirmOffline = !deps.online();
        entry.confirmOwn = true;
      }
      if (transient) {
        // `#2614 vibe-talk-send-auto-retry`. Why a repeat cannot post twice: the provider
        // honours the key; the device was offline, so the request never reached the server;
        // or the server itself answered (its own 5xx, 408 or 429, not a gateway's page and
        // not a gateway's JSON), which positively says this post was not posted. Anything
        // else lost its answer, and the outcome ask in `postOutgoing` already could not
        // answer: unknown, and the automatic path stops rather than risk a second post.
        if (failure.neverLeft) proof = "never-left";
        else if (entry.retryPoisoned) proof = "unknown";
        else if (retriesItself(entry)) proof = "keyed";
        else if (failure.network && !deps.online()) proof = "never-left";
        else if ((failure.status || 0) > 0 && !(failure.gatewayStatus || 0) && failure.code !== "error") proof = "not-posted";
        else proof = "unknown";
      }
    } finally {
      if (timer !== null) deps.clock.clearTimeout(timer);
      job.cancel = null;
      job.attemptOver = true;
      // `#3469`. The job's own timer and cancel end here either way, and
      // nothing of the entry's does where the job stopped: stopping cleared
      // this attempt's flags itself, so a stopped continuation has no tidying
      // left that could justify clearing the queued Retry behind it.
      if (!stopped(job)) {
        entry.phase = "";
        entry.progress = null;
        entry.confirming = false;
        entry.resolveOnly = null;
        if (confirmAgain) {
          if (planConfirmRetry(entry, startedAt, confirmOffline)) {
            entry.retryingSince = entry.retryingSince || startedAt;
            entry.outcomeUnknown = false;
          } else {
            // `#3507 uncertain-send-blocks-later`. The confirmation budget is spent, so this is now
            // the reader's row, in the words a lost answer would have left it in: may-have-posted,
            // where a post already confirmed in part keeps its own delivery-unconfirmed words for
            // the rest. The pump that follows this attempt drains what was queued behind it.
            entry.retryingSince = undefined;
            if (!(entry.postedCount > 0)) entry.outcomeUnknown = true;
          }
        } else if (transient) {
          const armed = planOutgoingRetry(entry, startedAt, proof, retryAfterMs, networkFailure);
          if (armed) {
            entry.retryingSince = entry.retryingSince || startedAt;
            entry.outcomeUnknown = false;
          } else if (proof === "unknown" && !fromPartial && !(entry.postedCount > 0)) {
            // `#2614`. Unknown never re-posts on its own. It doesn't hold its thread either
            // (`#3507 uncertain-send-blocks-later`): the pump that follows this attempt drains
            // what was queued behind it. A post already confirmed in part keeps its own words
            // for the rest.
            entry.outcomeUnknown = true;
            entry.retryingSince = undefined;
          }
        }
        persistOutgoingMessages();
        deps.renderRows();
        // `#277 reply-in-column`. After the rows, the outbox's among them: what is said points at one. Not
        // for a send that signing out stopped, which is the sign-in screen's to explain.
        if (columnReplies.has(entry.id) && !unchanged) deps.reportColumnReply(entry);
      }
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
   * post's own answer (a 200's or a 207's body), or no answer — with `unknown` saying the server
   * answered that it has no record of the post, as against a server that could not be reached at
   * all (`#2869`): the first proves nothing either way, the second only proves the ask failed.
   * `neverLeft` is the one no-record answer that does prove something (`#2869` leg A): the
   * answering process is the very one this attempt posted to (`attemptBootId`), and it says it
   * never received the post — so posting again cannot post it twice. A restarted server (a
   * different boot), an older one naming none, or no marker stays `unknown`.
   */
  async function askOutgoingOutcome(entry: DispatchEntry, job: DispatchJob, body: OutgoingBody): Promise<{ found: PostAnswer | null; unknown: boolean; neverLeft: boolean }> {
    const until = now() + OUTGOING_OUTCOME_MS;
    entry.confirming = true;
    renderOutgoingEverywhere();
    try {
      while (!stopped(job) && now() < until) {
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
        } catch (error) {
          const failure = error as DispatchFailure;
          const noRecord = failure.code === "post_unknown" || failure.status === 404;
          const said = (failure.body && typeof failure.body === "object" ? failure.body : {}) as { boot_id?: unknown; never_received?: unknown };
          const neverLeft = noRecord && said.never_received === true &&
            typeof said.boot_id === "string" && said.boot_id !== "" &&
            entry.attemptBootId != null && said.boot_id === entry.attemptBootId;
          return { found: null, unknown: noRecord && !neverLeft, neverLeft };
        } finally {
          if (timer !== null) deps.clock.clearTimeout(timer);
        }
        if (stopped(job)) return { found: null, unknown: false, neverLeft: false };
        if (answer && answer.state === "failed") {
          return { found: { error: "post_failed", detail: String(answer.detail || ""), timing: answer.timing || null, uncertain: true }, unknown: false, neverLeft: false };
        }
        if (!answer || answer.state !== "posting") return { found: answer, unknown: false, neverLeft: false };
        noteOutgoingProgress(entry, answer);
      }
      return { found: null, unknown: false, neverLeft: false };
    } finally {
      // `#3469`: a stopped job touches nothing here either, the flag included.
      if (!stopped(job)) entry.confirming = false;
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
      if (stopped(job) || job.attemptOver || entry.confirming) return;
      outgoingOutcome(entry, body, 0, null).then((answer) => {
        if (!stopped(job) && !job.attemptOver && answer && answer.state === "posting") noteOutgoingProgress(entry, answer);
      }, () => {}).finally(() => {
        if (!stopped(job) && !job.attemptOver) deps.clock.setTimeout(tick, OUTGOING_PROGRESS_MS);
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
    // `#3469` fold. No automatic re-post hold for an ask-only entry, whatever
    // branch asked for one. An ask still being placed is the exception, and
    // it isn't a re-post: its hold goes back to placing, then to asking.
    if (entry.askOnly && !entry.resolveOnly) return false;
    const at = nextRetryAt(entry, startedAt, now(), channelPostsOnce, proof, retryAfterMs);
    if (at === null) return false;
    holdOutgoingMessage(entry, { at, offline, unsent: false });
    return true;
  }

  /**
   * Hold `entry` to ask again what became of its accepted post (`#2869`), on the same waits a
   * re-post would take, counted from when the attempt that could not confirm it started. Asking
   * posts nothing, so no proof is asked for; the count of asks is its own, so a later re-post's
   * waits are not spent by asking.
   *
   * Answers whether a hold was armed. `#3507 uncertain-send-blocks-later` bounds the asks that
   * couldn't settle the post while the server was reachable — the outcome route answering 5xx,
   * an ask timing out, or a server still calling the post in flight after a whole ask chain —
   * because that hold otherwise keeps its destination's queue for as long as the server stays
   * broken in that one narrow way. Stopping is safe in a way stopping a re-post wouldn't need to
   * be: the send goes to the reader rather than back on the wire, its key doesn't change, and the
   * server's own lane still has the accepted post ahead of anything posted after it. A copy the
   * stream later delivers, or a load's settle ask, can still settle the row, and both need the
   * hold gone (`settleFromServer`). Offline asks don't spend the budget, so a long tunnel keeps
   * `#2869`'s confirm-on-reconnect. A send the page is still re-posting keeps no such bound: its
   * attempts are the thing that will land it, and a destination refusing them transiently would
   * refuse what stands behind it too.
   */
  function planConfirmRetry(entry: DispatchEntry, startedAt: number, offline: boolean): boolean {
    if (!offline) {
      entry.confirmUnsettled = (entry.confirmUnsettled || 0) + 1;
      if (entry.confirmUnsettled >= OUTGOING_CONFIRM_ASKS) return false;
    }
    const used = entry.confirmAsks || 0;
    entry.confirmAsks = used + 1;
    const at = Math.max(startedAt + outgoingRetryWait(used), now() + OUTGOING_RETRY_FLOOR_MS);
    holdOutgoingMessage(entry, { at, offline, unsent: false, confirmOnly: true });
    return true;
  }

  /**
   * Hold `entry` for an automatic send: at `at`, or sooner when the connection returns. A hold for the
   * connection keeps its own wait too (`#2730`): the browser's word on the connection can be wrong, and
   * its `online` event may never come, so a hold that waited for that alone kept the send, and every
   * send behind it, forever.
   */
  function holdOutgoingMessage(entry: DispatchEntry, { at, offline, unsent, confirmOnly }: { at: number; offline: boolean; unsent: boolean; confirmOnly?: boolean }): void {
    cancelOutgoingRetry(entry.id);
    const delay = Math.max(0, at - now());
    const hidden = !offline && !pageVisible();
    const waiting: OutgoingRetryHold = { at, offline, unsent, identity: deps.identity(), timer: null };
    if (confirmOnly) waiting.confirmOnly = true;
    // Inherited here rather than handed in (`#3469` fold): take-back restoring
    // a hold names only its time and shape, and a caller who had to remember
    // the flag is a caller who could drop it, as Undo once did.
    if (entry.askOnly) waiting.askOnly = true;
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
      // `#3507 uncertain-send-blocks-later`: dropping the hold may have taken away the only
      // thing holding the queue, so the queue is judged again here rather than at the next send.
      pumpOutgoing();
      renderOutgoingEverywhere();
      return;
    }
    // The hold is spent as it fires: a standing left in the map would keep the
    // row reading as held (its timer gone, nothing to fire it) where the
    // attempt it starts settles without arming another — a confirmation ask
    // answered no-record leaves the send to the reader, not confirming (`#2869`).
    outgoingRetries.delete(id);
    // A confirmation hold asks again and posts nothing (`#2869`): the resolve-only attempt, whose
    // answer settles the send or arms its next step, exactly as a settle ask from the stream does.
    if (waiting.confirmOnly) {
      entry.resolveOnly = { detail: entry.detail };
      entry.state = "sending";
      entry.phase = "queued";
      deps.quietly(() => { void scheduleOutgoingMessage(entry); });
      return;
    }
    // A hold for a connection was never an attempt, so it spends none of the automatic ones.
    const automatic = !waiting.unsent;
    deps.quietly(() => { void retryOutgoingMessage(id, automatic, true); });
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
    // This is only ever that moment — a forget, a sign-out, a replacement
    // being saved — so it's also where the entries themselves are marked
    // (`#3469` fold), every one not sent and not just the ones on their way:
    // a failed send put back from Dismiss or a remainder a stream echo asks
    // about later was still written under the credential that's going. The
    // save below persists the mark, so a reload doesn't undo it. Entries
    // dismissed before this moment aren't here to mark; their store marks
    // them in the same forget (`dismissed.ts`), and an entry another page
    // writes to this device's outbox afterwards is that page's to mark when
    // it notices, since this page never reads the outbox again.
    for (const entry of outbox.values()) {
      if (entry.state !== "sent") entry.askOnly = true;
    }
    for (const id of [...outgoingRetries.keys()]) cancelOutgoingRetry(id);
    // Every message on its way, and every one waiting its turn behind another (`#277 send-order`),
    // which has no job of its own to stop.
    for (const entry of outbox.values()) {
      if (entry.state !== "sending") continue;
      const job = outgoingJobs.get(entry.id);
      if (job) {
        job.stopped = true;
        // `#3469`. A placing job gives its entry back here. Its read posts
        // nothing and has no cancel to end it early, so a job left in the
        // map would own the entry until that read answered — the pump
        // skipping the reader's Retry, and other work waiting behind a
        // dead attempt meanwhile. A posting job stays, because its cancel
        // really does abort the wire, and dropping it early would let a
        // second POST start beside one the server may still be holding.
        if (job.placing) outgoingJobs.delete(entry.id);
      }
      const attempted = entry.phase === "posting";
      entry.state = attempted ? "unconfirmed" : "failed";
      if (attempted) entry.mayHavePosted = true;
      outgoingObservations.delete(entry.id);
      entry.detail = attempted ? "Sign-in changed before delivery was confirmed."
        : "Sign-in changed before this message was sent.";
      // `#3469`. The attempt's own flags go with it here, rather than in a
      // continuation that may land after a fresh Retry has taken the
      // entry: that's what lets a stopped job touch nothing at all, and it
      // keeps a standing or queued ask's marker from turning the reader's
      // Retry into another ask.
      entry.progress = null;
      entry.confirming = false;
      entry.resolveOnly = null;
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
  function dropOutgoing(id: string): void {
    cancelOutgoingRetry(id);
    outbox.remove(id);
    outgoingObservations.delete(id);
    settleOutgoing(id);
    persistOutgoingMessages();
    pumpOutgoing();
    renderOutgoingEverywhere();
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
    cancelRetry: cancelOutgoingRetry,
    hold: holdOutgoingMessage,
    drop: dropOutgoing,
    resumeRetries: resumeOutgoingRetries,
    stop: stopOutgoingSends,
    pump: pumpOutgoing,
  };
}







