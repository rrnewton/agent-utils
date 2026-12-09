// The server's saved copy of messages, in the reader's words (`#624 voice-page-modularity`, moved
// from the legacy script into present/notices): the line under the switch, and what erasing erases.

import type { MessageCacheStatus } from "../../contract/index.ts";
import { dayLabel } from "../time/index.ts";
import { cacheSize, nounCount } from "./counts.ts";

/** The server's codes for trouble with the file it keeps, in the reader's words. */
const SERVER_CACHE_TROUBLE: Readonly<Record<string, string>> = {
  switch_unreadable: "the record it keeps beside its store could not be read",
  switch_unwritable: "the record it keeps beside its store could not be written",
  sqlite_unsupported: "its SQLite lacks something the file needs",
  foreign_file: "a file it did not make is where the file should be",
  filesystem: "the file or its directory could not be made, or is not private",
  sqlite: "SQLite could not open the file",
};

/** `max_days` when the server keeps every day: a full history with no age limit. `#595 cache-full-history`. */
const SERVER_CACHE_NO_AGE_LIMIT = 65535;

/**
 * What the line under the switch says of how much history the server gathers: with a full history,
 * how many channels it holds whole, how far back the walk still under way has reached, and that it
 * waits when the size limit is near. Empty for the recent days alone. `#595 cache-full-history`.
 */
function serverCacheHistory(status: MessageCacheStatus): string {
  const history = status.history;
  if (!history || history.mode !== "full") return "";
  const whole = history.channels > 0 && history.complete === history.channels
    ? " Complete history of every channel."
    : ` Complete history of ${history.complete} of ${nounCount(history.channels, "channel")}.`;
  const reached = history.reached ? new Date(history.reached) : null;
  const going = reached && !Number.isNaN(reached.getTime())
    ? ` Gathering older messages, back to ${dayLabel(reached)} so far.`
    : "";
  const paused = history.paused === "storage" ? " Gathering waits: the size limit is nearly reached." : "";
  return `${whole}${going}${paused}`;
}

/**
 * What a waiting erase adds to the line: one is unfinished, and where the server cannot write
 * its record the owner must erase again before any restart, or the saved messages will still
 * be there afterwards.
 */
function serverCachePending(status: MessageCacheStatus): string {
  if (status.erase_pending !== true) return "";
  return status.reason === "switch_unwritable"
    ? " An erase is still waiting to finish: erase again before restarting this server, or the saved messages will still be there."
    : " An erase is still waiting to finish.";
}

/**
 * The one state line: what the server holds, or why it holds nothing. Saving is always on
 * (`#2846 delete-the-mode`): where the file could not be opened the copy is kept in memory
 * only, and where no copy is open at all the reason says which.
 */
function serverCacheLine(status: MessageCacheStatus): string {
  if (!status.available) {
    if (status.reason === "locked") {
      return `No saved messages here: another copy of this server holds them, so this copy reads everything live.${serverCachePending(status)}`;
    }
    if (status.reason === "sqlite_unsupported") {
      return `No saved messages here: this server's SQLite cannot keep them, so it reads everything live.${serverCachePending(status)}`;
    }
    if (status.reason === "not_open") {
      return `The saved messages are not open yet.${serverCachePending(status)}`;
    }
    const why = SERVER_CACHE_TROUBLE[String(status.reason)];
    return `No saved messages here, so this server reads everything live${why ? `: ${why}` : ""}.${serverCachePending(status)}`;
  }
  const limits = status.max_days === SERVER_CACHE_NO_AGE_LIMIT
    ? `It keeps every day, up to ${status.max_megabytes} MB.`
    : `It keeps at most ${nounCount(status.max_days, "day")} and ${status.max_megabytes} MB.`;
  const kept = status.ephemeral === true
    ? status.reason === "switch_unwritable"
      ? "kept in memory only — forgotten when the server restarts, because the record beside its store cannot be written"
      : "kept in memory only — forgotten when the server restarts, because its file could not be opened"
    : null;
  if (status.messages === 0) {
    return `${kept ? `Saving, ${kept}, and nothing is saved yet.` : "Saving, and nothing is saved yet."} ${limits}${serverCachePending(status)}`;
  }
  const held =
    `Saving: ${nounCount(status.messages, "message")} from ${nounCount(status.channels, "channel")}, ` +
    `${cacheSize(status.bytes)}${kept ? `, ${kept}` : ""}.`;
  // Proven whole from there in at least one channel: not a claim that everything since is held.
  const since = status.oldest_covered ? new Date(status.oldest_covered) : null;
  const whole =
    since && !Number.isNaN(since.getTime()) ? ` Complete in places back to ${dayLabel(since)}.` : "";
  return `${held}${whole}${serverCacheHistory(status)} ${limits}${serverCachePending(status)}`;
}

/**
 * What erasing would erase, as its question names it.
 */
function serverCacheErases(status: MessageCacheStatus): string {
  if (!status.available) return "any file it left";
  if (status.messages === 0) return status.ephemeral === true ? "its memory copy" : "its file";
  return `the ${nounCount(status.messages, "saved message")} (${cacheSize(status.bytes)})`;
}

export { SERVER_CACHE_NO_AGE_LIMIT, SERVER_CACHE_TROUBLE, serverCacheErases, serverCacheHistory, serverCacheLine, serverCachePending };
