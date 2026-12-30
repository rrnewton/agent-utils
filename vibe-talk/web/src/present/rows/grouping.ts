// Which messages are drawn as one row (`#624 voice-page-modularity`, moved from the legacy script into
// present/rows): a coding agent's post its client split in two, or any two the same author sent within
// a few seconds in the same thread, shown together (the legacy script's "two messages that are really
// one" note). Only drawn: the data model stays one-to-one with the chat service.

import type { Message } from "../../contract/index.ts";
import { isSystemMessage, threadOf } from "../../core/channels/index.ts";
import { messageDate } from "../time/index.ts";

/** How close two messages have to be to be shown as one. */
const GLOM_WINDOW_MS = 5000;

/**
 * Does the SERVER say this message is read automatically? `#196 auto-read-noise`.
 *
 * The flag and nothing else. The server decides it from the owner's noise rules against the
 * message's text as it reads NOW, on every read, and this page deliberately has no copy of the
 * matcher: two predicates would disagree the first time either one changed, and the one that
 * decides what the agent hears is the server's.
 *
 * Like `markOwnRead` and unlike the declared archive, it is implied: nothing is recorded per
 * message, there is no undo, and an edit or a removed rule brings the message straight back.
 */
function isNoise(message: Pick<Message, "noise"> | null | undefined): boolean {
  return Boolean(message) && (message as Pick<Message, "noise">).noise === true;
}

/**
 * The thread a message counts as in for combining: none for a POTENTIAL root — a root no reply
 * has reached yet (`is_root` with a reply count of 0), which is how the server names every
 * ordinary channel message so the reader can start its thread (`#287 discord-start-thread`).
 * Such a message is on the channel, not in a thread of its own: the split halves of one long
 * post each arrive as one (`#1557 discord-split-merge-regression`), and the cache's own store
 * already reads an unanswered root the same way (`thread_id` in `src/cache/rows.rs`). A root
 * WITH replies keeps its thread, so it still heads — and only heads — a combined row, as a
 * Slack long post's first part does with the parts that continue in its thread (`#463`).
 */
function groupThreadOf(message: Message): string | null {
  const thread = message.thread;
  if (thread && thread.is_root && (thread.reply_count ?? 0) === 0) {
    return null;
  }
  return threadOf(message);
}

/** Whether `message` heads a real thread, so it may head a row but never join one. */
function headsThread(message: Message): boolean {
  return Boolean(message.thread && message.thread.is_root && (message.thread.reply_count ?? 0) !== 0);
}

/**
 * Does `message` belong with the one before it? Never while the reader has turned combining off
 * (the Combine messages switch, `DEVICE_SETTINGS.combineMessages`, passed in).
 *
 * A missing or unparseable timestamp is a NO. Guessing that two messages were sent together when
 * the page cannot tell when either was sent would be combining on no evidence at all.
 */
function joinsGroup(previous: Message | null | undefined, message: Message, combineMessages: boolean,
  archived?: ReadonlySet<string>): boolean {
  if (!combineMessages || !previous) {
    return false;
  }
  if (groupThreadOf(previous) !== groupThreadOf(message) || headsThread(message)) {
    return false;
  }
  if (String(previous.author_id || "") !== String(message.author_id || "")) {
    return false;
  }
  // `#196 auto-read-noise`. A placeholder and the answer that follows it seconds later are two
  // rows, not one: combined, the row would be neither read nor quiet, and the placeholder's text
  // would sit at the head of the real message.
  if (isNoise(previous) !== isNoise(message)) {
    return false;
  }
  // `#3469 system-messages-page`: infrastructure and ordinary work are two
  // rows for the same reason. A thread keeps most of them apart already,
  // but an unanswered weekly root and an ordinary message from the same
  // bridge account can fall inside the window, and a mixed row would have
  // no honest System mark, Done button or read state.
  if (isSystemMessage(previous) !== isSystemMessage(message)) {
    return false;
  }
  // `#3216 vibe-talk-archive-comes-back`: as with noise, an archived message and an unread
  // one are two rows. Combined, the row is archived only when every part is, so a delayed
  // second half (a lagging stream, a reply a later page brings) put a message the reader
  // had just archived back to unread on screen.
  if (archived && archived.has(String(previous.id)) !== archived.has(String(message.id))) {
    return false;
  }
  const before = messageDate(previous);
  const after = messageDate(message);
  if (before === null || after === null) {
    return false;
  }
  const gap = after.getTime() - before.getTime();
  return gap >= 0 && gap <= GLOM_WINDOW_MS;
}

// Re-exported for the views that may name present/rows but not core/channels
// (the voice call's relay, read-aloud's preparation), so the stamp still has
// one reader rather than a copy per layer.
export { GLOM_WINDOW_MS, isNoise, isSystemMessage, joinsGroup };
