// This server's own infrastructure traffic in one channel's store (`#3453
// vibe-talk-system-messages`, `#3469 system-messages-page`): which messages
// and threads are system traffic, the rows a page keeps once that traffic
// is left out, and taking it out of a store that holds it.
//
// The server alone decides the class and stamps it on the message, its
// thread record and the thread's summary, so nothing here judges text or
// titles — a phone and a desk can't disagree about a thread, and an edited
// envelope can't change whether the reader sees infrastructure. The stamp
// is an open `{kind, source}` pair: any stamp at all is system, because a
// kind this page has never heard of is still infrastructure.

import type { Message, ThreadSummary } from "../../contract/index.ts";
import type { ChannelCanon } from "./canon.ts";
import { threadOf } from "./canon.ts";
import { noteThreadChanged, removeMessage } from "./incremental.ts";
import { forgetHeight } from "./heights.ts";
import { forgetUnplaced } from "./removals.ts";

/** The parts of a message, a summary or a record this module reads. */
export interface SystemMark {
  system?: unknown;
  thread?: { system?: unknown; id?: unknown } | null;
  root?: SystemMark | null;
  /** A card's choice holds its thread as a summary beside its root, either of which may be the one copy still stamped. */
  summary?: SystemMark | string | null;
  /** A choice's named record, where it holds one beside the summary and the root. */
  named?: SystemMark | null;
}

/**
 * Whether `message` stands in this server's own infrastructure. Both
 * stamps are read: the message carries its own precisely so an unanswered
 * weekly root with no thread record isn't invisible here, and a synthetic
 * copy that kept only its thread record still answers.
 */
export function isSystemMessage(message: SystemMark | null | undefined): boolean {
  if (!message || typeof message !== "object") return false;
  return Boolean(message.system || (message.thread && message.thread.system));
}

/**
 * Whether a thread is system traffic, from whichever copy a surface holds
 * of it: its summary (a rootless card's), its record, or its root. A
 * summary whose own stamp a copy dropped still answers through the root
 * it carries.
 */
export function isSystemThread(thread: SystemMark | string | null | undefined): boolean {
  if (!thread || typeof thread !== "object") return false;
  if (thread.system || (thread.thread && thread.thread.system)) return true;
  return isSystemThread(thread.summary) || isSystemThread(thread.named) || isSystemMessage(thread.root);
}

/**
 * What kind of system traffic `mark` stands in, in the server's own words,
 * or null where it isn't system traffic at all. The kind is only ever a
 * tooltip and part of a reuse signature: a kind this page has never heard
 * of is still infrastructure, so nothing decides anything by matching one.
 * The stamp's `source` isn't read at all, since that's the server's own
 * bookkeeping about how it came to know.
 */
export function systemKind(mark: SystemMark | string | null | undefined): string | null {
  if (!mark || typeof mark !== "object") return null;
  const stamp = mark.system || (mark.thread && mark.thread.system);
  if (stamp && typeof stamp === "object") {
    const kind = (stamp as { kind?: unknown }).kind;
    return typeof kind === "string" && kind ? kind : "system";
  }
  if (stamp) return "system";
  return systemKind(mark.summary) ?? systemKind(mark.named) ?? systemKind(mark.root);
}

/**
 * The rows of a list that can be news (`#3469` review): everything that isn't this
 * server's own infrastructure. `isSystemThread` rather than `isSystemMessage`,
 * because the Threads view hands the arrival bookkeeping thread summaries cast as
 * messages, and a weekly reply moves its summary to the foot there exactly as it
 * moves a reply to the foot of All. The chip still counts rows below the reading
 * position whole — row counts follow the rows — but nothing here is an arrival.
 */
export function newsRows<T extends SystemMark>(rows: readonly T[]): T[] {
  return rows.filter((row) => !isSystemThread(row));
}

/** The id of the last row that can be news, or null where none stands (`newsRows`). */
export function newestNewsId(rows: readonly (SystemMark & { id: unknown })[]): string | null {
  const news = newsRows(rows);
  return news.length ? String((news[news.length - 1] as { id: unknown }).id) : null;
}

/** The ids of the system threads `messages` and `summaries` between them class. */
export function systemThreadIds(
  messages: readonly Message[],
  summaries: readonly ThreadSummary[],
): Set<string> {
  const dropped = new Set<string>();
  for (const message of messages) {
    if (isSystemMessage(message)) {
      const thread = threadOf(message);
      if (thread) dropped.add(thread);
    }
  }
  for (const summary of summaries) {
    if (isSystemThread(summary)) dropped.add(String(summary.id));
  }
  return dropped;
}

/**
 * `messages` and `summaries` with the system traffic left out, and the
 * threads it stood in. A reply whose own copy lost its stamp goes with
 * its thread all the same, because a reply there is infrastructure by
 * where it stands.
 */
export function withoutSystem(
  messages: Message[],
  summaries: ThreadSummary[],
): { messages: Message[]; threads: ThreadSummary[]; dropped: Set<string> } {
  const dropped = systemThreadIds(messages, summaries);
  if (dropped.size === 0 && !messages.some(isSystemMessage)) {
    return { messages, threads: summaries, dropped };
  }
  return {
    messages: messages.filter((message) => {
      const thread = threadOf(message);
      return !isSystemMessage(message) && !(thread !== null && dropped.has(thread));
    }),
    threads: summaries.filter((summary) => !isSystemThread(summary) && !dropped.has(String(summary.id))),
    dropped,
  };
}

/**
 * Take every system row out of `canon`, with everything the store kept
 * beside it, and answer the threads it stood in (`#3469`: hiding purges
 * the canon explicitly). Only one channel's store is in memory at a time,
 * so other channels are the device cache's business, and that never holds
 * a system row in the first place.
 *
 * The auxiliary records go too. A reply gap or an unread seed for a thread
 * nobody holds would be a count with no card under it when the thread is
 * shown again, and an unplaced or removed id left behind is what a late
 * placing answer puts records back on. A system thread's own cover goes
 * for the same reason a saved one's does: a cover alone makes the store
 * claim it still knows the thread. The views' other covers are the
 * caller's — the toggle drops them all, and a fold that only scrubs its
 * page shouldn't.
 */
export function purgeSystem(canon: ChannelCanon): Set<string> {
  const dropped = systemThreadIds(canon.messages, canon.threads);
  for (const held of [...canon.messages]) {
    const thread = threadOf(held);
    if (!isSystemMessage(held) && !(thread !== null && dropped.has(thread))) continue;
    const id = String(held.id);
    removeMessage(canon, id);
    canon.dismissed.delete(id);
    forgetUnplaced(canon, id);
    canon.removed.delete(id);
    forgetHeight(canon, id);
  }
  canon.threads = canon.threads.filter((summary) =>
    !isSystemThread(summary) && !dropped.has(String(summary.id)));
  if (canon.scope !== null && dropped.has(canon.scope)) canon.scope = null;
  for (const id of dropped) {
    canon.replyGaps.delete(id);
    canon.passedOver.delete(id);
    canon.settledByDone.delete(id);
    canon.unreadSeeds.delete(id);
    canon.views.delete(`thread:${id}`);
    noteThreadChanged(canon, id);
  }
  return dropped;
}
