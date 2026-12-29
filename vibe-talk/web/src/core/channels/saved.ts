// One channel's store as this device keeps it between visits, and back (`#18 offline-message-cache`;
// `#624 voice-page-modularity`, moved from the legacy script; plan step 10). What reads and writes
// the device's cache, and what else a load restores (the bookmark, thread colours), stay with the
// page; this is only the store's side of it.

import type { Message, ThreadSummary } from "../../contract/index.ts";
import { isTranscriptMessage, isTranscriptSummary } from "../transcripts/index.ts";
import type { ChannelCanon } from "./canon.ts";
import { threadOf } from "./canon.ts";
import { withoutStaleHtml } from "./renderstamp.ts";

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
  const views: Record<string, SavedCover> = {};
  for (const [view, cover] of canon.views) {
    views[view] = { floor: cover.floor, more: cover.more, at: cover.at, notice: cover.notice,
      top: Number.isFinite(cover.top) ? cover.top : null, dense: Number.isFinite(cover.dense) ? cover.dense : null };
  }
  const held = new Set(canon.messages.map((message) => String(message.id)));
  const heldThreads = new Set(canon.messages.map(threadOf).filter((id) => id !== null));
  // `#1886` part A: transcript rows are never saved for a reload either.
  const dropped = new Set<string>();
  for (const message of canon.messages) {
    if (isTranscriptMessage(message)) {
      const thread = threadOf(message);
      if (thread) dropped.add(thread);
    }
  }
  for (const summary of canon.threads) {
    if (isTranscriptSummary(summary)) dropped.add(String(summary.id));
  }
  return {
    mode: "timeline",
    usedAt,
    // `#3510`: a row a moved stamp left behind keeps its words and loses its HTML, and a
    // card's root does the same, so no reload draws a body this page knew was old.
    messages: canon.messages.filter((message) => {
      const thread = threadOf(message);
      return !isTranscriptMessage(message) && !(thread !== null && dropped.has(thread));
    }).map((message) => withoutStaleHtml(message, canon.renderStale)),
    threads: canon.threads.filter((summary) => !isTranscriptSummary(summary)).map((summary) => {
      if (!summary.root) return summary;
      const root = withoutStaleHtml(summary.root, canon.renderStale);
      return root === summary.root ? summary : { ...summary, root };
    }),
    views,
    hasThreads: canon.hasThreads,
    ...(canon.threadContainer ? { threadContainer: true } : {}),
    scope: canon.scope,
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
  const dropped = new Set<string>();
  for (const message of entry.messages) {
    if (isTranscriptMessage(message)) {
      const thread = threadOf(message);
      if (thread) dropped.add(thread);
    }
  }
  for (const summary of entry.threads) {
    if (isTranscriptSummary(summary)) dropped.add(String(summary.id));
  }
  canon.messages = entry.messages.filter((message) => {
    const thread = threadOf(message);
    return !isTranscriptMessage(message) && !(thread !== null && dropped.has(thread));
  });
  canon.threads = entry.threads.filter((summary) => !isTranscriptSummary(summary));
  canon.renderStamp = typeof entry.renderStamp === "string" ? entry.renderStamp : null;
  canon.renderStale = new Set();
  canon.hasThreads = entry.hasThreads;
  canon.threadContainer = entry.threadContainer === true;
  canon.scope = entry.scope || null;
  canon.dismissed = new Set(entry.dismissed.map(String));
  // A reload does not place a message either: what the stream left unplaced stays so until read.
  canon.unplaced = new Set((entry.unplaced || []).map(String));
  // ...nor bring back a message removed upstream: every read from here on is sent after its removal.
  canon.removed = new Map((entry.removed || []).map((id) => [String(id), 0]));
  // `#222 unread-replies`. A copy saved before passed-over threads and Done's settling were both
  // kept may hold a wrong gap for a thread All's page passed over: nothing, which made its unknown
  // replies "N new" for good, past Done; or its whole count, set by Main's read after the copy was
  // cut, which hid an unread answer. Its gaps are not trusted, and All's cover goes with them, so
  // All's own next read places them afresh.
  const trusted = entry.passedOver !== undefined && entry.settledByDone !== undefined;
  canon.replyGaps = trusted ? new Map(Object.entries(entry.replyGaps || {})) : new Map();
  canon.passedOver = new Set((entry.passedOver || []).map(String));
  canon.settledByDone = trusted ? new Map(Object.entries(entry.settledByDone || {})) : new Map();
  for (const [key, cover] of Object.entries(entry.views)) {
    if (!trusted && key === "flat") continue;
    canon.views.set(key, { ...cover, live: false, cursor: null });
  }
}
