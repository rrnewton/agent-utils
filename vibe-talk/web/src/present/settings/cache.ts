// What Settings' group for the server's own message cache says (`#208 persistent-cache`, `#595
// cache-full-history`; `#624 voice-page-modularity`, moved from the legacy script into present/settings).
// The status line and what an erase takes are web/src/present/notices's; the group is
// web/src/view/settings's.

import type { MessageCacheStatus } from "../../contract/index.ts";
import { SERVER_CACHE_NO_AGE_LIMIT, nounCount } from "../notices/index.ts";

/** The acts the group sends: erase (which empties the copy), and retry (which re-attempts what is troubled). */
type ServerCacheAct = "erase" | "retry";

/** What the line says while a request is out. */
const SERVER_CACHE_SENDING: { readonly [act in ServerCacheAct]: string } = Object.freeze({
  erase: "Erasing the saved messages…",
  retry: "Trying again…",
});

/** The question before erasing, and its two buttons. */
const SERVER_CACHE_ASK: { readonly [act in "erase"]: { readonly ask: (what: string) => string; readonly yes: string; readonly no: string } } =
  Object.freeze({
    erase: {
      ask: (what: string) => `Erase ${what} now? Saving carries on in an empty copy.`,
      yes: "Erase now",
      no: "Keep them",
    },
  });

/**
 * Whether the server says it holds every message of every channel it caches back to its beginning,
 * so of the one on screen too. The status counts channels and never names one, so a server still
 * gathering one channel says this of none. `#595 cache-full-history`.
 */
function serverHoldsWholeHistory(serverCache: MessageCacheStatus | null): boolean {
  const history = serverCache && serverCache.available ? serverCache.history : null;
  return Boolean(history && history.mode === "full" && history.channels > 0 &&
    history.complete === history.channels);
}

/** How long the server keeps messages, as its help entry says it. */
const serverCacheKeepsWords = (status: MessageCacheStatus): string =>
  status.max_days === SERVER_CACHE_NO_AGE_LIMIT ? "their whole history" : nounCount(status.max_days, "day");

/** Why the line says nothing changed: the server did not confirm the switch. */
const serverCacheUnconfirmed = (why: string | undefined): string => `The server did not confirm that: ${why}`;

export { SERVER_CACHE_ASK, SERVER_CACHE_SENDING, serverCacheKeepsWords, serverCacheUnconfirmed, serverHoldsWholeHistory };
export type { ServerCacheAct };
