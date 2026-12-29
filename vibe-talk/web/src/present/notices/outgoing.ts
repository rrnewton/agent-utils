// What an unsent row says (`#195 send-resilience`, `#430 threads-main-own-sent`;
// `#624 voice-page-modularity`, moved from the legacy script into present/notices;
// mu-readcore): why it waits, what goes first, and how long a send took. Pure over
// snapshots: the blocker, the retry hold and whether the answered message was removed
// are read by the caller and passed in, with the time.

import { sentenceStart } from "../../foundation/index.ts";
import { fmtDuration } from "./counts.ts";

/** After this long retrying, the row says how long it has been retrying (`#2614`). */
const OUTGOING_RETRY_LONG_MS = 120000;

/** A pending send as its row's words read it. Unknown saved fields ride along unread. */
export interface OutgoingStatusEntry {
  id: string;
  channel: string;
  state: string;
  phase?: string;
  text: string;
  remaining?: string;
  postedCount?: number;
  mayHavePosted?: boolean;
  sentAt?: number;
  parts: readonly { readonly id: string }[];
  observedParts: readonly string[];
  placement?: string;
  replyTo?: string | null;
  detail?: string;
  retryingSince?: number;
  outcomeUnknown?: boolean;
  progress?: { posted: number; parts: number } | null;
  confirming?: boolean;
  serverMs?: number | null;
  upstreamMs?: number | null;
  sendStartedAt?: number;
  createdAt?: number;
};

/** An armed retry as the words read it. */
export interface OutgoingRetryHold {
  at: number;
  offline: boolean;
  unsent: boolean;
  /** Held to ask again, never to post again (`#2869`). */
  confirmOnly?: boolean;
}

export function outgoingStatusWords(entry: OutgoingStatusEntry, blocker: OutgoingStatusEntry | null, retry: OutgoingRetryHold | undefined, blockerRetry: OutgoingRetryHold | undefined, blockerRemoved: boolean, now: number, blockerEditable: boolean, canRetry: boolean, blockerSnippet: string, service = "The chat service"): string {
  if (entry.state === "sending") {
    if (entry.phase === "queued") {
      const ahead = blocker;
      return ahead ? `Waiting to send… ${waitingBehindWords(ahead, blockerRetry, blockerRemoved, now, blockerEditable, blockerSnippet)}` : "Waiting to send…";
    }
    if (entry.phase === "placing") return "Finding out which thread the message you answered is in…";
    // `#448 send-dedupe`. A slow send says what it is doing, so it never looks stuck: which part is
    // going, for a post cut in several, and after a lost answer, that it is finding out.
    const progress = entry.progress;
    if (progress && progress.parts > 1) {
      return `Posting part ${Math.min(progress.posted + 1, progress.parts)} of ${progress.parts}…`;
    }
    // `#3471 provider-name-from-backend`: `service` names this entry's channel's own
    // backend, so a Discord channel never hears that Slack is slow, or the reverse.
    return entry.confirming ? `Sending… ${sentenceStart(service)} is slow to confirm…` : "Sending…";
  }
  if (entry.state === "sent") return "Sent.";
  const prefix = (entry.postedCount || 0) > 0
    ? `${entry.postedCount} part${entry.postedCount === 1 ? "" : "s"} confirmed. ` : "";
  // `#195 send-resilience`. Waiting to go again on its own: say so, and when, so a row that is
  // about to fix itself does not read as a failure the reader has to act on.
  const waiting = retry;
  if (waiting && waiting.confirmOnly) {
    // `#2869`: the server accepted this send and only its confirmation is missing, so the row
    // says it asks again, and when — never that it sends again.
    const seconds = Math.max(1, Math.round((waiting.at - now) / 1000));
    return waiting.offline ? `${prefix}Offline. Confirming in ${seconds} s.` : `${prefix}Confirming… Asking again in ${seconds} s.`;
  }
  if (waiting && waiting.offline) {
    // `#2869`: the hold fires on its own timer (and sooner on any server answer), so its words
    // count to that firing rather than promising an online event that may never come.
    const seconds = Math.max(1, Math.round((waiting.at - now) / 1000));
    return waiting.unsent ? `${prefix}Offline. Will send in ${seconds} s.` : `${prefix}Offline. Retrying in ${seconds} s.`;
  }
  if (waiting) {
    // `#2614 vibe-talk-send-auto-retry`, liaison 1452. Lead with when it goes again and who
    // did not answer, like the freshness pill: the wait first, the reason after the dot.
    const who = entry.detail && entry.detail.startsWith("vibe-talk did not answer") ? "vibe-talk" : service;
    const since = entry.retryingSince || 0;
    if (since && now - since >= OUTGOING_RETRY_LONG_MS) {
      const minutes = Math.max(2, Math.floor((now - since) / 60000));
      return `${prefix}Sending… Retrying for ${minutes} min · ${who} didn't answer.`;
    }
    const seconds = Math.max(1, Math.round((waiting.at - now) / 1000));
    // A reply still being placed failed at reading, not at posting: say that instead.
    if (entry.detail && entry.detail.includes("could not be found out")) {
      return `${prefix}Retrying in ${seconds} s · still finding out which thread it goes in.`;
    }
    return `${prefix}Retrying in ${seconds} s · ${who} didn't answer.`;
  }
  // `#3507 uncertain-send-blocks-later`: nothing is armed for either row below, so neither holds
  // the queue. The row says that, because the old reading invited the reader to clear it before
  // writing anything else to that place.
  if (entry.outcomeUnknown) {
    return `${prefix}May have posted. Check the thread, then Retry or Dismiss. Messages you send after it still go out.`;
  }
  if (entry.state === "unconfirmed") {
    return canRetry
      ? `${prefix}Delivery unconfirmed. Retrying cannot post it twice. Messages you send after it still go out. ${entry.detail}`
      : `${prefix}Delivery unconfirmed. Check history before retrying to avoid a duplicate. Messages you send after it still go out. ${entry.detail}`;
  }
  return `${prefix}Not sent. ${entry.detail}`;
}

/**
 * `#430 threads-main-own-sent`. The messages this page has sent, by id, for as long as it is open. The
 * owner, 2026-10-22, on a phone: "even when I've toggled Main on in thread list View on mobile. I still
 * don't see the message that I just sent to the main channel." The owner's own messages count as read
 * (`ownReadSwitch`), so under Hide read the Threads view's main rows, rebuilt through the read filter, left
 * it out; Main showed it only because its live append skips that filter, until its next redraw. So a
 * message sent from here is one the read filters keep (`readFilterKeeps`, `mainRowMessages`), in every
 * list alike, for the rest of the page's life: what the reader has just said never vanishes as they say it.
 *
 * `#466 reply-promotes-thread`, `#500 sent-receipts-pile-up`. When each was acknowledged, too, kept on
 * the device for OWN_POST_GRACE_MS, so a reload in the grace keeps the page's own post against a read
 * from older state as the page that sent it did (`ownPostStands`). The owner is web/src/core/outbox
 * `createOwnPosts` (`#624 voice-page-modularity`).
 *
 * @type {import("./src/core/outbox/index.ts").OwnPosts}
 */

export function waitingBehindWords(ahead: OutgoingStatusEntry, retry: OutgoingRetryHold | undefined, removed: boolean, now: number, aheadEditable: boolean, aheadSnippet: string): string {
  const which = `“${aheadSnippet}” goes first`;
  if (ahead.state === "sending") {
    return ahead.placement === "unknown" ? `${which}, once it is known which thread it goes in.`
      : ahead.phase === "queued" ? `${which}, and is waiting its turn too.` : `${which}, and is still sending.`;
  }
  const waiting = retry;
  if (waiting && waiting.confirmOnly) {
    const seconds = Math.max(1, Math.round((waiting.at - now) / 1000));
    return `${which}, and asks again in ${seconds} s.`;
  }
  if (waiting && waiting.offline) {
    const seconds = Math.max(1, Math.round((waiting.at - now) / 1000));
    return `${which}, and goes again in ${seconds} s.`;
  }
  if (waiting) {
    const seconds = Math.max(1, Math.round((waiting.at - now) / 1000));
    return `${which}, and goes again in ${seconds} s.`;
  }
  // No uncertain head reaches here (`#3507 uncertain-send-blocks-later`): one the page is still
  // moving answered with its hold above, and one with nothing armed isn't a blocker at all, so
  // the head left is a send the page holds as failed. That boundary is the state, not a proof
  // about every post that was once known not to have landed: one of those is passed over once its
  // hold goes away and it stands unconfirmed.
  // Only the actions its row offers, so the reader is never sent to a button that is not there.
  const actions = ["Retry", ...(aheadEditable ? ["Edit"] : [])];
  const choice = `${actions.join(", ")} or Dismiss it to let this one go.`;
  // `#315 removed-reply-target`. Refused, not undecided: Retry sends it nowhere either.
  if (ahead.placement === "unknown" && ahead.replyTo && removed) {
    return `${which}, and was not sent: the message it answers was removed. ` +
      `${aheadEditable ? "Edit or Dismiss" : "Dismiss"} it to let this one go.`;
  }
  return ahead.placement === "unknown"
    ? `${which}, and was not sent: which thread it goes in is not known yet. ${choice}`
    : `${which}, and was not sent. ${choice}`;
}

/**
 * Put `entry`, just queued or retried, in the outbox's order to go, without making the composer wait
 * for its destination. Answers a promise settled when this attempt is over — sent, failed, or no
 * longer in the outbox — which may be long after it was queued: it waits behind what was written
 * before it.
 */

export function sendTimingTextWords(entry: OutgoingStatusEntry, service: string, now: number): string {
  const server = entry.serverMs;
  const upstream = entry.upstreamMs;
  const total = server !== null && server !== undefined && upstream !== null && upstream !== undefined ? server + upstream
    : Math.max(0, now - (entry.sendStartedAt || entry.createdAt || now));
  const up = upstream === null ? "…" : `+${fmtDuration(upstream)}`;
  return `server ${fmtDuration(server)} · ${service} ${up} · total ${fmtDuration(total)}`;
}

/** Whether `error` means the server's answer was lost rather than given. */
