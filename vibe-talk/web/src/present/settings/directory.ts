// What Settings' channel browser asks for and says (`#19 channel-browser`, `#371 channel-search-hash`;
// `#624 voice-page-modularity`, moved from the legacy script into present/settings). The browser itself
// is web/src/view/settings's.

import { sentenceStart } from "../../foundation/index.ts";

/** How long typing pauses before a search is sent, so each keystroke is not its own request. */
const DIRECTORY_SEARCH_DELAY_MS = 250;
/** Entries asked for per page. */
const DIRECTORY_PAGE_SIZE = 25;
/** The longest label the add form accepts, which a browsed name is cut to. */
const CHANNEL_LABEL_MAX = 60;
/** How often the line under the search says how long a read has taken, and after how long it explains why. */
const DIRECTORY_TICK_MS = 1000;
const DIRECTORY_SLOW_MS = 3000;

/** One channel the chat service lists, as the browser holds it. */
interface DirectoryEntry {
  name: string;
  source: string;
  tracked?: boolean;
  channel_id?: string | null;
}

/** A failed read of the directory or a failed add, as the page's server reports one. */
interface DirectoryFailure {
  readonly status?: number;
  readonly code?: string;
  readonly detail?: string;
  readonly message?: string;
}

/** Whether this directory entry is already a channel in the picker; `known` says whether an id is one. */
function directoryEntryTracked(entry: DirectoryEntry, known: (id: string) => boolean): boolean {
  return (
    entry.tracked === true ||
    (entry.channel_id !== null &&
      entry.channel_id !== undefined &&
      known(entry.channel_id))
  );
}

/** The path that reads a page of the directory: of the search `query`, after `cursor`, of `provider`'s channels. */
function directoryPath(query: string, cursor: string | null, provider: string | null): string {
  let path = `/api/v1/channel-directory?limit=${DIRECTORY_PAGE_SIZE}`;
  if (query) path += `&q=${encodeURIComponent(query)}`;
  if (cursor) path += `&cursor=${encodeURIComponent(cursor)}`;
  // `#355 provider-grouped-channels`. With several services, only the one Settings is showing.
  if (provider !== null) path += `&provider=${encodeURIComponent(provider)}`;
  return path;
}

/** The line while a page is read: more of the list, a search, or the first page. */
const directoryAskingWords = (more: boolean, query: string): string => more
  ? "Loading more channels…"
  : query
    ? `Searching for "${query}"…`
    : "Loading channels…";

/**
 * The line once a read has taken `waited` ms: how long, and once it is slow, why.
 * `#371 channel-search-hash`.
 */
function directoryWaitWords(asking: string, waited: number, serviceName: string): string {
  const seconds = Math.max(1, Math.round(waited / 1000));
  const why = waited >= DIRECTORY_SLOW_MS
    ? ` ${sentenceStart(serviceName)} can take a while to list its channels.`
    : "";
  return `${asking} ${seconds} s so far.${why}`;
}

/** Whether a failed read is one that trying again cannot fix. */
function directoryFailureIsFinal(error: DirectoryFailure): boolean {
  return error.status === 401 || error.status === 403 || error.status === 501;
}

/** What to say when the directory could not be read, by the kind of failure it was. */
function directoryFailureSentence(error: DirectoryFailure, serviceName: string): string {
  if (error.code === "channel_directory_denied") {
    return (
      `${sentenceStart(serviceName)} does not allow this app to list channels. ` +
      "A channel can still be added by pasting its link under Add a channel."
    );
  }
  if (error.status === 401 || error.status === 403) {
    return "This sign-in cannot browse channels: browsing needs the token that can add channels.";
  }
  if (error.status === 501) {
    return (
      "This chat connector cannot list channels. " +
      "A channel can still be added by pasting its link under Add a channel."
    );
  }
  return `Could not load channels. ${error.detail || error.message}`;
}

/** The listing's date as a time of day, for a dated answer (`#2963`). */
function directoryAsOfWords(asOfMs: number): string {
  const at = new Date(asOfMs);
  const hh = String(at.getUTCHours()).padStart(2, "0");
  const mm = String(at.getUTCMinutes()).padStart(2, "0");
  return `Listing as of ${hh}:${mm} UTC.`;
}

/**
 * Whether a partial answer continues by itself: more of the listing is still being
 * walked behind it, and the continuation is in hand. `#2963
 * vibe-talk-directory-cold-search`.
 */
function directoryShouldContinue(
  shown: { readonly partial?: boolean; readonly pending?: boolean; readonly nextCursor: string | null },
): boolean {
  // Pending is repolled unchanged, never continued (`#3201`).
  return shown.pending !== true && shown.partial === true && shown.nextCursor !== null;
}

/** The line when a pending listing never lands within its poll limit (`#3201`). */
function directoryPendingLimitWords(serviceName: string): string {
  return `Could not load channels. ${sentenceStart(serviceName)} has not finished listing them yet. Try again.`;
}

/** The standing sentence under the search box once a page has arrived. */
function directorySummary(
  shown: {
    readonly query: string; readonly entries: readonly unknown[]; readonly nextCursor: string | null;
    readonly truncated: boolean; readonly partial?: boolean; readonly asOfMs?: number | null;
  },
  serviceName: string,
): string {
  const count = shown.entries.length;
  const dated = typeof shown.asOfMs === "number" ? ` ${directoryAsOfWords(shown.asOfMs)}` : "";
  if (shown.partial) {
    // Still listing: no matches yet is never a final none (`#2963`).
    return count === 0
      ? `Still listing ${serviceName} channels…${shown.query ? ` No matches for "${shown.query}" yet.` : ""}${dated}`
      : `${count} ${count === 1 ? "channel" : "channels"} shown so far. Still listing…${dated}`;
  }
  if (count === 0) {
    return shown.query
      ? `No channels match "${shown.query}".${dated}`
      : `No channels are available in ${serviceName} yet.${dated}`;
  }
  const many = `${count} ${count === 1 ? "channel" : "channels"} shown`;
  if (shown.nextCursor) return `${many}. More are available.${dated}`;
  if (shown.truncated) {
    return `${many}. The list stopped early, so search by name to find others.${dated}`;
  }
  return `${many}.${dated}`;
}

/** The label a browsed channel is added under: its name, cut to what the add form accepts. */
const directoryLabel = (name: string): string => Array.from(name).slice(0, CHANNEL_LABEL_MAX).join("").trim();

// --- a channel being added (`#2797 vibe-talk-channel-add-state`) ---------------------------------
//
// The owner, 2026-12-04: "I added a new channel ... when I went back to my channel list it was not
// there ... tried to add it again, it said it was already added". The server had refused the add
// twice (the service was limiting reads, so the new channel could not be checked), and the page had
// said so only as a status line in an operator's words; then the add that worked read "Already added".
// So a refused add says, first of all, that the channel was NOT added, and the server stays the one
// source of truth for what is on the list.

/** A failed add, as the page's request reports one: the server's status, code and sentence, or none of them. */
interface AddFailure extends DirectoryFailure {
  /** The server was never reached, or its answer was lost on the way. */
  readonly network?: boolean;
  /** Something answered that was not this server's JSON: a proxy's or gateway's page, at this status. */
  readonly gatewayStatus?: number;
  /** The page stopped waiting for the answer. */
  readonly timedOut?: boolean;
  /** How long the answer asked to be left alone (`Retry-After`), in ms. */
  readonly retryAfterMs?: number;
}

/** The code a server answers an add with when the service limited the read that checks the channel. */
const ADD_RATE_LIMITED = "channel_check_rate_limited";
/** The 409 codes that say the source is already a channel here: the list is read again before believing them. */
const ADD_CONFLICT_CODES: readonly string[] = Object.freeze(["channel_already_present", "channel_is_configured"]);
/** The wait before the one retry, when a rate-limited answer names none. */
const ADD_RETRY_DEFAULT_MS = 5000;
/** The longest wait an add retries after by itself; a longer one is left to the reader's Try again. */
const ADD_RETRY_MAX_MS = 60000;
/** How often the wait for the retry is counted down on screen. */
const ADD_RETRY_TICK_MS = 1000;

/**
 * How long a refused add waits before it tries once more by itself, or null when it does not: only a
 * service that limited the check is worth asking again unasked, and only within a minute. Whole
 * seconds, so the countdown on screen ends exactly when the retry goes.
 */
function addRetryDelay(failure: AddFailure): number | null {
  if (failure.code !== ADD_RATE_LIMITED) return null;
  const asked = typeof failure.retryAfterMs === "number" && failure.retryAfterMs > 0 ? failure.retryAfterMs : ADD_RETRY_DEFAULT_MS;
  if (asked > ADD_RETRY_MAX_MS) return null;
  return Math.max(1, Math.ceil(asked / 1000)) * 1000;
}

/**
 * Whether a failed add may have been added anyway: no answer from the server came back whole (the
 * connection failed, the page stopped waiting, or a proxy answered), so the server may still have
 * finished it. The list is read again before anything is said.
 */
const addOutcomeUnknown = (failure: AddFailure): boolean =>
  failure.network === true || failure.timedOut === true || typeof failure.gatewayStatus === "number";

/** Whether a 409 says the source is already a channel here, which the list is read again to confirm. */
const addConflictClaimsListed = (failure: AddFailure): boolean =>
  failure.status === 409 && typeof failure.code === "string" && ADD_CONFLICT_CODES.includes(failure.code);

/** The line while an add waits for its one retry, `seconds` from now. */
const addRetryWords = (name: string, serviceName: string, seconds: number): string =>
  `"${name}" was not added yet: ${sentenceStart(serviceName)} is busy. Retrying in ${seconds} s.`;

/** The row's own short status while it waits for the retry. */
const addRetryStatus = (seconds: number): string => `Retrying in ${seconds} s`;

/** The server's own reason for a refusal, as a sentence: its detail, else its status line without the code. */
function addReason(failure: AddFailure): string {
  const said = (failure.detail || String(failure.message || "").replace(/^HTTP \d+ [a-z0-9_]+: /, "")).trim();
  if (!said || said === "(no detail)") return "";
  const sentence = sentenceStart(said);
  return /[.!?]$/.test(sentence) ? sentence : `${sentence}.`;
}

/**
 * What a failed add says: that the channel was not added, why, and whether trying again can help.
 *
 * Every status and code reads as "not added", including a code this page has never seen, so a page
 * left open across a server upgrade still tells the truth when the server answers in a new way.
 */
function addFailureWords(failure: AddFailure, name: string, serviceName: string): string {
  const lead = `"${name}" was not added`;
  if (failure.code === ADD_RATE_LIMITED) {
    return `${lead}: ${sentenceStart(serviceName)} is busy right now, so it could not be checked. Try again in a moment.`;
  }
  if (addOutcomeUnknown(failure)) {
    const why = typeof failure.gatewayStatus === "number"
      ? `the answer did not come back whole (HTTP ${failure.gatewayStatus})`
      : failure.timedOut ? "vibe-talk did not answer in time" : "vibe-talk could not be reached";
    return `"${name}" may not have been added: ${why}. Check the channel list, or try again.`;
  }
  const reason = addReason(failure);
  // A refusal (4xx) is an answer that asking again repeats; anything else is a moment that can pass.
  const passing = failure.status === undefined || failure.status >= 500 || failure.status === 429;
  return [`${lead}.`, reason, passing ? "Try again." : ""].filter(Boolean).join(" ");
}

/**
 * What a 409 says when the list read again does not have the channel: not added, and not "already
 * added" either, which the page could not show.
 */
const addConflictUnlistedWords = (name: string): string =>
  `"${name}" was not added. The server refused it as a duplicate, but no channel for it is in your list.`;

/** What a 409 says when the list could not be read again to confirm it: neither added nor not. */
const addConflictUnconfirmedWords = (name: string): string =>
  `"${name}" could not be confirmed: the server says it is already a channel here, but the list could not be read again to show it. Reload the list to check.`;

export {
  ADD_RETRY_TICK_MS,
  CHANNEL_LABEL_MAX,
  DIRECTORY_PAGE_SIZE,
  DIRECTORY_SEARCH_DELAY_MS,
  DIRECTORY_SLOW_MS,
  DIRECTORY_TICK_MS,
  addConflictClaimsListed,
  addConflictUnconfirmedWords,
  addConflictUnlistedWords,
  addFailureWords,
  addOutcomeUnknown,
  addRetryDelay,
  addRetryStatus,
  addRetryWords,
  directoryAskingWords,
  directoryEntryTracked,
  directoryFailureIsFinal,
  directoryFailureSentence,
  directoryLabel,
  directoryPath,
  directoryPendingLimitWords,
  directoryShouldContinue,
  directorySummary,
  directoryWaitWords,
};
export type { AddFailure, DirectoryEntry, DirectoryFailure };
