// One channel's store as this device keeps it between visits, and back (`#18 offline-message-cache`;
// `#624 voice-page-modularity`, moved from the legacy script; plan step 10). What reads and writes
// the device's cache, and what else a load restores (the bookmark, thread colours), stay with the
// page; this is only the store's side of it.

import type { Message, ThreadSummary } from "../../contract/index.ts";
import { isTranscriptMessage, isTranscriptSummary } from "../transcripts/index.ts";
import type { ChannelCanon } from "./canon.ts";
import { threadOf } from "./canon.ts";
import { withoutStaleHtml } from "./renderstamp.ts";
import { isSystemMessage, isSystemThread, systemThreadIds } from "./system.ts";

/**
 * The rows this device may keep of a store, and the threads the rest stood in: no transcript
 * (`#1886` part A) and no system traffic (`#3469`). System rows never enter the message cache (the UI record strips a system summary too, keeping its id),
 * which is what makes showing them a real refetch by construction rather than an unhiding of
 * rows the page carried all along. Both directions take this, so a copy an older or buggier
 * page saved can't bring either class back on a reload.
 */
function keptRows(messages: Message[], threads: ThreadSummary[]):
{ messages: Message[]; threads: ThreadSummary[]; dropped: Set<string> } {
  const dropped = systemThreadIds(messages, threads);
  for (const message of messages) {
    if (isTranscriptMessage(message)) {
      const thread = threadOf(message);
      if (thread) dropped.add(thread);
    }
  }
  for (const summary of threads) {
    if (isTranscriptSummary(summary)) dropped.add(String(summary.id));
  }
  return {
    messages: messages.filter((message) => {
      const thread = threadOf(message);
      return !isTranscriptMessage(message) && !isSystemMessage(message) &&
        !(thread !== null && dropped.has(thread));
    }),
    threads: threads.filter((summary) =>
      !isTranscriptSummary(summary) && !isSystemThread(summary) && !dropped.has(String(summary.id))),
    dropped,
  };
}

/**
 * Thread presence as the kept rows can still support it (`#3469` review). A channel saved
 * while system traffic stood carries `hasThreads` from a read that saw the weekly thread,
 * and the rows beside it no longer hold that thread at all — so where the dropping took
 * something and nothing kept names a thread, presence goes back to unknown, which both
 * owners already say as false. Where the dropping took nothing the fact stands whole,
 * since an ordinary thread too far back to have been read is exactly what it remembers.
 * That leaves one residual, named rather than chased: a channel whose only thread is
 * system traffic too far back to have been read looks just like that one, and the first
 * fresh read settles it.
 */
function presenceKept(
  hasThreads: boolean,
  before: { messages: readonly unknown[]; threads: readonly unknown[] },
  kept: { messages: Message[]; threads: ThreadSummary[] },
  scope: string | null,
): boolean {
  if (!hasThreads) return false;
  if (kept.messages.length === before.messages.length &&
      kept.threads.length === before.threads.length) return true;
  return kept.threads.some((summary) => String(summary.id) !== scope) ||
    kept.messages.some((message) => {
      const thread = threadOf(message);
      return thread !== null && thread !== scope;
    });
}

/** What is kept of one view's cover: not its cursors, which have expired by the time they are read. */
export interface SavedCover {
  floor: number | null;
  more: boolean;
  at: number;
  notice: string;
  top: number | null;
  dense: number | null;
}

/** A channel's store as saved in timeline mode. */
export interface SavedTimeline {
  mode: "timeline";
  usedAt: number;
  messages: Message[];
  threads: ThreadSummary[];
  views: Record<string, SavedCover>;
  hasThreads: boolean;
  /** `#2858`: a thread-only channel; absent (an older save, or an ordinary channel) is false. */
  threadContainer?: boolean;
  scope: string | null;
  dismissed: string[];
  unplaced?: string[];
  removed?: string[];
  replyGaps?: Record<string, number>;
  passedOver?: string[];
  settledByDone?: Record<string, number>;
  /**
   * `#3510 discord-short-links`: the render stamp these bodies are current at. Absent
   * from a save that predates it, which the first read after a reload then catches up.
   * The cache version doesn't move for it, as it didn't for the fields above: an older
   * page ignores it, and this one reads an older save as unknown rather than current.
   */
  renderStamp?: string;
  bookmark?: unknown;
}

/** `canon` as this device saves it, used at `usedAt`, with the bookmark `bookmark` beside it. */
export function savedTimelineOf(canon: ChannelCanon, usedAt: number, bookmark: unknown): SavedTimeline {
  const kept = keptRows(canon.messages, canon.threads);
  const views: Record<string, SavedCover> = {};
  for (const [view, cover] of canon.views) {
    // `#3469`: a dropped thread's own cover isn't saved either. A cover alone makes the store
    // claim it still knows the thread (`threadStillKnown`), so a reload could reopen a system
    // thread whose rows were never saved. Ordinary covers go across as they stand, even where a
    // system row set their floor: they're truthful hidden, and a load with the switch on drops
    // them rather than trusting a stretch that's missing exactly the rows left out here.
    if (view.startsWith("thread:") && kept.dropped.has(view.slice("thread:".length))) continue;
    views[view] = { floor: cover.floor, more: cover.more, at: cover.at, notice: cover.notice,
      top: Number.isFinite(cover.top) ? cover.top : null, dense: Number.isFinite(cover.dense) ? cover.dense : null };
  }
  // The held sets are the kept rows', taken after the dropping: trimming filters dismissed,
  // unplaced and removed again by what it kept, but the reply gaps, the passed-over threads and
  // Done's settling aren't filtered a second time, so system thread ids would survive in all three.
  const held = new Set(kept.messages.map((message) => String(message.id)));
  const heldThreads = new Set(kept.messages.map(threadOf).filter((id) => id !== null));
  return {
    mode: "timeline",
    usedAt,
    // `#3510`: a row a moved stamp left behind keeps its words and loses its HTML, and a
    // card's root does the same, so no reload draws a body this page knew was old.
    // `#3469`'s kept rows come first, since system traffic doesn't enter the cache at all.
    messages: kept.messages.map((message) => withoutStaleHtml(message, canon.renderStale)),
    threads: kept.threads.map((summary) => {
      if (!summary.root) return summary;
      const root = withoutStaleHtml(summary.root, canon.renderStale);
      return root === summary.root ? summary : { ...summary, root };
    }),
    views,
    hasThreads: presenceKept(canon.hasThreads, canon, kept, canon.scope),
    ...(canon.threadContainer ? { threadContainer: true } : {}),
    scope: canon.scope !== null && kept.dropped.has(canon.scope) ? null : canon.scope,
    dismissed: [...canon.dismissed].filter((id) => held.has(id)),
    unplaced: [...canon.unplaced].filter((id) => held.has(id)),
    // `#315 removed-reply-target`. What it still holds of what was removed upstream: the read that
    // takes it out may never have landed, and a reply to it is still refused after a reload.
    removed: [...canon.removed.keys()].filter((id) => held.has(id)),
    // Only for threads the store still holds something of: the rest have no chip to draw.
    replyGaps: Object.fromEntries([...canon.replyGaps].filter(([id]) => heldThreads.has(id))),
    passedOver: [...canon.passedOver].filter((id) => heldThreads.has(id)),
    settledByDone: Object.fromEntries([...canon.settledByDone].filter(([id]) => heldThreads.has(id))),
    ...(canon.renderStamp === null ? {} : { renderStamp: canon.renderStamp }),
    bookmark,
  };
}

/** Fill `canon` (a fresh, empty store) from what this device saved of its channel, `entry`. */
export function restoreCanon(canon: ChannelCanon, entry: SavedTimeline): void {
  // `#1886 vibe-talk-transcripts-view` part A: a copy saved before
  // transcript threads were kept out of the raw feed does not bring
  // them back on a reload: classed messages, trace-titled roots, their
  // threads' other messages, and their summaries are left behind.
  // `#3469` says the same of system traffic, and of everything saved
  // beside it — its ids in the held sets, its threads' gaps and covers.
  const kept = keptRows(entry.messages, entry.threads);
  canon.messages = kept.messages;
  canon.threads = kept.threads;
  // Only what the dropping took goes: a gap for a thread whose messages trimming cut is still
  // that thread's gap, so nothing here is filtered down to the rows that happen to stand.
  const standing = new Set(kept.messages.map((message) => String(message.id)));
  const gone = new Set(entry.messages.map((message) => String(message.id)).filter((id) => !standing.has(id)));
  canon.renderStamp = typeof entry.renderStamp === "string" ? entry.renderStamp : null;
  canon.renderStale = new Set();
  canon.hasThreads = presenceKept(entry.hasThreads, entry, kept, entry.scope);
  canon.threadContainer = entry.threadContainer === true;
  canon.scope = entry.scope && !kept.dropped.has(entry.scope) ? entry.scope : null;
  canon.dismissed = new Set(entry.dismissed.map(String).filter((id) => !gone.has(id)));
  // A reload does not place a message either: what the stream left unplaced stays so until read.
  canon.unplaced = new Set((entry.unplaced || []).map(String).filter((id) => !gone.has(id)));
  // ...nor bring back a message removed upstream: every read from here on is sent after its removal.
  canon.removed = new Map((entry.removed || []).map(String).filter((id) => !gone.has(id)).map((id) => [id, 0]));
  // `#222 unread-replies`. A copy saved before passed-over threads and Done's settling were both
  // kept may hold a wrong gap for a thread All's page passed over: nothing, which made its unknown
  // replies "N new" for good, past Done; or its whole count, set by Main's read after the copy was
  // cut, which hid an unread answer. Its gaps are not trusted, and All's cover goes with them, so
  // All's own next read places them afresh.
  const trusted = entry.passedOver !== undefined && entry.settledByDone !== undefined;
  canon.replyGaps = trusted
    ? new Map(Object.entries(entry.replyGaps || {}).filter(([id]) => !kept.dropped.has(id))) : new Map();
  canon.passedOver = new Set((entry.passedOver || []).map(String).filter((id) => !kept.dropped.has(id)));
  canon.settledByDone = trusted
    ? new Map(Object.entries(entry.settledByDone || {}).filter(([id]) => !kept.dropped.has(id))) : new Map();
  for (const [key, cover] of Object.entries(entry.views)) {
    if (!trusted && key === "flat") continue;
    if (key.startsWith("thread:") && kept.dropped.has(key.slice("thread:".length))) continue;
    canon.views.set(key, { ...cover, live: false, cursor: null });
  }
}
