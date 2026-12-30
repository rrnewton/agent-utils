// The channel's timeline reads on the wire (`#203 incremental-refresh`, `#220 view-switch-instant`, `#229
// desktop-two-column`; `#624 voice-page-modularity`, moved from the legacy script into core/sync): one read
// at a time across both columns, the view the one out is for, and the read queued behind it by the column it
// is for — one each, so a read of the thread on the right never stands in for a refresh of Main or the
// other way round. The one queued read stands for every trigger that asked meanwhile (`joinQueuedReads`).
// And whether the last live page said more exists above but carried no cursor to walk back on.
// Reading, and what each read draws, are the page's (`loadDiscord`, `finishDiscordLoad`).

import { joinQueuedReads } from "./streams.ts";
import type { QueuedReadOptions } from "./streams.ts";
import type { Cancellation } from "../../ports/index.ts";

/**
 * The holder of the one read (`#3205 vibe-talk-read-lock-preempt`): which column and identity
 * it reads (a timeline context, or a plain channel's id — judged by identity, never by
 * generation, which every same-column claimant bumps), what it was asked for, the cancellation
 * its whole chain runs on, whether a successor has preempted it, and whether its identity is
 * still its column's, asked at release for the requeue.
 */
export interface ReadHolder<Column> {
  readonly column: Column;
  readonly identity: string;
  readonly options: QueuedReadOptions | undefined;
  readonly cancellation: Cancellation | null;
  preempted: boolean;
  stillCurrent(): boolean;
}

/** The reads' commands and questions, over the page's columns. */
export interface ChannelReads<Column> {
  /** Whether a read is on the wire. */
  busy(): boolean;
  /**
   * The view a timeline read on the wire is for (the page's channel context), or null: a switch back to a
   * view whose read is still out lets that read land rather than queueing another.
   */
  readContext(): string | null;
  /** A read for view `context` (null where it is not a timeline read) goes on the wire, where none is: whether it may. */
  claim(context: string | null, holder?: ReadHolder<Column>): boolean;
  /**
   * `#3205`: a read for `identity` in `column` that lost the claim takes the lock over where
   * the holder is superseded (its own column, another identity, any reason) or the claimant
   * is the reader's act in the other column (`ownAct`, or an enter/pull reason): the successor
   * queues with priority and the holder is aborted. True where it did; false — same identity,
   * a background read, no holder record or no cancellation — leaves the caller to queue as
   * reads always have. One lock still: parallel reads would race the shared store.
   */
  preempt(column: Column, identity: string, options: QueuedReadOptions | undefined): boolean;
  /** Remember the newest read asked for in `column` while another is on the wire, joined with any queued there. */
  queue(column: Column, options: QueuedReadOptions | undefined): void;
  /** Whether a read is queued for `column`. */
  queued(column: Column): boolean;
  /** The options of the read queued for `column`, or undefined: what a probe of the joined read reads. */
  pending(column: Column): QueuedReadOptions | undefined;
  /** Forget the read queued for `column`, unread. */
  drop(column: Column): void;
  /**
   * The credential went (`#3469` review): nothing queued behind the read on the
   * wire goes out after it, its preempted victim included, so the forget isn't
   * followed at once by a read with the token that was just refused.
   */
  forgetQueued(): void;
  /**
   * The read on the wire has ended: none is from now on, and the read queued for the first of `columns`
   * that has one is taken, or null.
   */
  release(columns: readonly Column[]): { column: Column; options: QueuedReadOptions | undefined } | null;
  /**
   * Whether the last live page said more exists above but carried no cursor to walk back on — a page a server
   * before `#510 cache-serve-every-read` answered from its message cache (`#384 cache-serve`); a server now
   * mints a cursor of its own for such a page. The first step back then owes the view a read of its own
   * newest page first.
   */
  cursorOwed(): boolean;
  /** A live page has landed: whether it owes the walk a cursor. */
  oweCursor(owed: boolean): void;
  /** The cursor is owed no longer: read, or the view is another. */
  payCursor(): void;
}

/** No read out, none queued. */
export function createChannelReads<Column>(): ChannelReads<Column> {
  let discordFetchInFlight = false;
  let timelineReadContext: string | null = null;
  let holder: ReadHolder<Column> | null = null;
  let priority: Column | null = null;
  const discordQueuedLoads = new Map<Column, { options: QueuedReadOptions | undefined }>();
  let discordWalkCursorOwed = false;

  return {
    busy: () => discordFetchInFlight,
    readContext: () => timelineReadContext,
    claim(context, held) {
      if (discordFetchInFlight) return false;
      discordFetchInFlight = true;
      timelineReadContext = context;
      holder = held || null;
      return true;
    },
    preempt(column, identity, options) {
      if (!discordFetchInFlight || !holder || !holder.cancellation) return false;
      const reasons = options && Array.isArray(options.reason) ? options.reason : [options ? options.reason : undefined];
      const userAct = Boolean(options && options.ownAct) ||
        [...reasons, options ? options.readAs : undefined].some((reason) => reason === "enter" || reason === "pull");
      const superseded = holder.column === column && holder.identity !== identity;
      if (!superseded && !(holder.column !== column && userAct)) return false;
      const queued = discordQueuedLoads.get(column);
      discordQueuedLoads.set(column, { options: queued ? joinQueuedReads(queued.options, options) : options });
      priority = column;
      holder.preempted = true;
      holder.cancellation.abort();
      return true;
    },
    queue(column, options) {
      const queued = discordQueuedLoads.get(column);
      discordQueuedLoads.set(column, { options: queued ? joinQueuedReads(queued.options, options) : options });
    },
    queued: (column) => discordQueuedLoads.has(column),
    pending(column) {
      const queued = discordQueuedLoads.get(column);
      return queued ? queued.options : undefined;
    },
    drop(column) {
      discordQueuedLoads.delete(column);
    },
    forgetQueued() {
      discordQueuedLoads.clear();
      priority = null;
      if (holder) holder.preempted = false;
    },
    release(columns) {
      discordFetchInFlight = false;
      timelineReadContext = null;
      // `#3205`: a preempted victim whose identity is still its column's goes back in the
      // queue, every reason merged with any read queued there (whose options win), so a
      // reset is never collapsed into a delta; a superseded one is simply gone. The
      // successor that preempted it goes first, whatever order the columns are named in.
      if (holder && holder.preempted && holder.stillCurrent()) {
        const queued = discordQueuedLoads.get(holder.column);
        discordQueuedLoads.set(holder.column,
          { options: queued ? joinQueuedReads(holder.options, queued.options) : holder.options });
      }
      holder = null;
      const first = priority !== null && discordQueuedLoads.has(priority) ? priority : undefined;
      priority = null;
      const next = first !== undefined ? first : columns.find((one) => discordQueuedLoads.has(one));
      if (next === undefined) return null;
      const queued = discordQueuedLoads.get(next) as { options: QueuedReadOptions | undefined };
      discordQueuedLoads.delete(next);
      return { column: next, options: queued.options };
    },
    cursorOwed: () => discordWalkCursorOwed,
    oweCursor(owed) {
      discordWalkCursorOwed = owed;
    },
    payCursor() {
      discordWalkCursorOwed = false;
    },
  };
}
