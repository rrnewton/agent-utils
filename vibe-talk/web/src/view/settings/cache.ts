// Saved messages on this server (`#208 persistent-cache`; `#624 voice-page-modularity`, moved from the
// legacy script; plan step 16, view/settings).
//
// The server can keep its own copy of the channel messages it reads, in a file of its own beside its
// store. That is NOT this browser's saved rows (the page's `readMessageCache`, the reader's offline
// copy): it is the SERVER's file, switched by the owner and measured by the server. So, like the voice
// switch, it is drawn from client-config and redrawn from what each PUT or DELETE answered, never from
// the click.
//
//   * SHOWN ONLY WHERE THE SERVER REPORTS IT. No server sends a status to a read token, which
//     cannot act on it. The page hides it from anything but a write token as well, so a status
//     that reached one anyway shows nothing. The help entry is hidden with the group.
//   * SAVING IS ALWAYS ON (`#2846 delete-the-mode`): there is no switch to turn off. Erase asks
//     first, in `#message-cache-confirm`, and only its own button sends; Keep sends nothing at
//     all. Try again sends at once — it asks the server to re-attempt what is troubled (open
//     the file, finish a waiting erase) and erases nothing itself. Both acts redraw from what
//     the server answered, never from the click.

import type { Contract, MessageCacheStatus } from "../../contract/index.ts";
import { serverCacheErases, serverCacheLine } from "../../present/notices/index.ts";
import {
  SERVER_CACHE_ASK,
  SERVER_CACHE_SENDING,
  serverCacheKeepsWords,
  serverCacheUnconfirmed,
  serverHoldsWholeHistory,
} from "../../present/settings/index.ts";
import type { ServerCacheAct } from "../../present/settings/index.ts";

/** A request's failure as the page's server reports one: the server's own words, or the error's. */
type RequestFailure = { readonly detail?: string; readonly message?: string };

/** What the group asks of the page. */
export interface ServerCacheDependencies {
  /** The element with this id (`el`). */
  lookup(id: string): HTMLElement;
  /** A request to the page's server, its answer checked against the contract (`apiDecoded`). */
  decoded<K extends keyof Contract>(type: K, path: string, options?: { method: string; body?: unknown }): Promise<Contract[K]>;
  /** Whether this token may change the server's settings (`tokenScope === "write"`). */
  writable(): boolean;
  /** Redraw Settings' Expand all, which counts only the folds on the page (`settingsFolds.renderAll`). */
  renderFolds(): void;
  /** Redraw the channel box's history, which follows whether a file is open (`channelHistoryBox.render`). */
  renderHistory(): void;
  /**
   * Capture the credential one act belongs to (`#3469`); absent in
   * doubles. This box had no generation of its own, so a swap behind
   * the client's last check let an erase's answer — or its stale
   * error, worded as unconfirmed — stand over the cleared page.
   */
  captureCredential?(): () => boolean;
}

/** The group's read surface and named commands. */
export interface ServerCache {
  /** Whether the server reports a cache whose file is open. */
  open(): boolean;
  /** Whether the server says it holds every message of every channel it caches. `#595 cache-full-history`. */
  holdsWholeHistory(): boolean;
  /** Take down what client-config said: the status, or null when it carries none. */
  apply(status: MessageCacheStatus | null | undefined): void;
  /** Ask the server to re-attempt what is troubled: sends at once, erases nothing itself. */
  retry(): Promise<void>;
  /** Ask before erasing, and wait for the answer at the safe button. */
  ask(act: "erase"): void;
  /** The answer to the question: its own button sends; Keep sends nothing and goes back where it asked. */
  answer(yes: boolean): Promise<void>;
  /**
   * The credential went (`#3469` surfaces follow-up): the erase question
   * goes with it. The status itself stays, which is the named residual in
   * `forgetCredential`.
   */
  forget(): void;
}

/** No status reported, nothing asked or sent. Made where the page keeps the server's settings. */
export function mountServerCache(deps: ServerCacheDependencies): ServerCache {
  /** The status as the server last reported it, or null when it reports none. */
  let serverCache: MessageCacheStatus | null = null;
  /** What is on its way to the server — "erase" or "retry" — or null, so a second press cannot race it. */
  let serverCacheSending: ServerCacheAct | null = null;
  /** Whether the owner is being asked about erasing. */
  let serverCacheAsking: "erase" | null = null;

  /**
   * Draw the group, the limits in its help entry, and any question, from `serverCache`. `note` leads
   * the line: what a request just did, or why it did not.
   */
  function render(note = ""): void {
    const shown = serverCache !== null && deps.writable();
    deps.lookup("message-cache-group").hidden = !shown;
    deps.lookup("help-message-cache").hidden = !shown;
    // `#351 settings-polish`. As with the agent's console link: the group's fold counts for Expand all only shown.
    deps.renderFolds();
    if (!shown) {
      serverCacheAsking = null;
      deps.lookup("message-cache-confirm").hidden = true;
      return;
    }
    const status = serverCache as MessageCacheStatus;
    deps.lookup("message-cache-help-days").textContent = serverCacheKeepsWords(status);
    deps.lookup("message-cache-help-megabytes").textContent = `${status.max_megabytes} MB`;
    const busy = serverCacheSending !== null;
    (deps.lookup("message-cache-erase") as HTMLButtonElement).disabled = busy || !status.available;
    // Try again is offered exactly where something is troubled: no copy open, a copy kept in
    // memory only, or an erase still waiting to finish.
    const troubled = !status.available || status.ephemeral === true || status.erase_pending === true;
    const retry = deps.lookup("message-cache-retry") as HTMLButtonElement;
    retry.disabled = busy;
    const line = busy ? SERVER_CACHE_SENDING[serverCacheSending as ServerCacheAct] : serverCacheLine(status);
    deps.lookup("message-cache-state").textContent = note ? `${note} ${line}` : line;
    const asking = busy ? null : serverCacheAsking;
    deps.lookup("message-cache-confirm").hidden = asking === null;
    // While a question is up its own two buttons are the way on; a third act would blur it.
    deps.lookup("message-cache-erase").hidden = asking !== null;
    retry.hidden = asking !== null || !troubled;
    if (asking !== null) {
      const words = SERVER_CACHE_ASK[asking];
      deps.lookup("message-cache-confirm-text").textContent = words.ask(serverCacheErases(status));
      deps.lookup("message-cache-confirm-yes").textContent = words.yes;
      deps.lookup("message-cache-confirm-no").textContent = words.no;
    }
  }

  function ask(act: "erase"): void {
    if (serverCache === null || serverCacheSending !== null) return;
    // A press that's the first to notice a replacement asks nothing
    // (`#3469`): the forget it ran has just taken this question down.
    if (deps.captureCredential && !deps.captureCredential()()) return;
    if (!serverCache.available) return;
    serverCacheAsking = act;
    render();
    deps.lookup("message-cache-confirm-no").focus();
  }

  /** Send one act, then draw what the server says it LEFT; on failure, what it last said, and why. */
  async function send(act: ServerCacheAct): Promise<void> {
    if (serverCacheSending !== null) return;
    const stands = deps.captureCredential ? deps.captureCredential() : () => true;
    if (!stands()) return;
    serverCacheSending = act;
    render();
    let status: MessageCacheStatus | null = null;
    try {
      status = await deps.decoded(
        "MessageCacheStatus",
        "/api/v1/message-cache",
        act === "erase" ? { method: "DELETE" } : { method: "PUT", body: { enabled: true } }
      );
    } catch (error) {
      serverCacheSending = null;
      if (!stands()) { render(); return; }
      render(serverCacheUnconfirmed((error as RequestFailure).detail || (error as RequestFailure).message));
      return;
    }
    serverCacheSending = null;
    // The status the box already held stays the named residual it was
    // (`#3469`); this answer doesn't join it, and "Erased." isn't said
    // for a credential that went while the erase was on its way.
    if (!stands()) { render(); return; }
    serverCache = status;
    render(act === "erase" ? "Erased." : "");
  }

  return {
    open: () => Boolean(serverCache && serverCache.available),
    holdsWholeHistory: () => serverHoldsWholeHistory(serverCache),
    apply(status) {
      serverCache = status && typeof status.available === "boolean" ? status : null;
      serverCacheAsking = null;
      render();
      // `#602 history-settings-and-limits`. The channel box's history follows whether a copy is open.
      deps.renderHistory();
    },
    async retry() {
      if (serverCache === null) return;
      serverCacheAsking = null;
      await send("retry");
    },
    ask,
    async answer(yes) {
      const act = serverCacheAsking;
      serverCacheAsking = null;
      if (!yes || act === null) {
        render();
        deps.lookup("message-cache-erase").focus();
        return;
      }
      await send(act);
    },
    forget() {
      // This box arms no timer, so it looked safe beside the ones that do,
      // and its question stood until client-config next applied. A
      // recovery that fails offline applies none, which left a destructive
      // confirmation the reader could still answer under a token nothing
      // had proved. Drawn again beside the record, since a question still
      // on screen over a disarmed press doesn't say what a tap does; the
      // status stays as the named residual it was, because what a
      // deployment fact is isn't this question's to settle.
      serverCacheAsking = null;
      render();
    },
  };
}
