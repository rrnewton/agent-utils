// Browsing channels (`#19 channel-browser`, `#371 channel-search-hash`; `#624 voice-page-modularity`,
// moved from the legacy script; plan step 16, view/settings).
//
// Pasting a link works, but only for someone who already has the link. The bridge can list the
// channels its account sees, so Settings offers that list, searchable, with one tap to add. Adding goes
// through exactly the same `POST /api/v1/channels` as the add form, so a browsed channel is registered,
// probed and stored the same way a pasted one is. What it asks for and says is
// web/src/present/settings's; the channel list it adds to, and the box around it, are the page's.

import {
  ADD_RETRY_TICK_MS,
  DIRECTORY_SEARCH_DELAY_MS,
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
} from "../../present/settings/index.ts";
import type { AddFailure, DirectoryEntry, DirectoryFailure } from "../../present/settings/index.ts";

/** An add waiting for its one retry: when it goes, and the timers that send it and count it down. */
interface AddRetry {
  readonly entry: DirectoryEntry;
  readonly failure: AddFailure;
  readonly at: number;
  /** The service the add was made for, which the retry names again whatever Settings shows by then. */
  readonly provider: string | null;
  timer: ReturnType<typeof setTimeout> | null;
  ticker: ReturnType<typeof setTimeout> | null;
}

/** A page of the directory as the server answers it; anything else reads as no entries. */
type DirectoryPage = { readonly entries?: unknown; readonly next_cursor?: unknown; readonly truncated?: unknown; readonly partial?: unknown; readonly pending?: unknown; readonly as_of_ms?: unknown } | null;

/** What an add answers: the channel list, and the channel added. */
type AddedChannel = { readonly channel?: { readonly id?: unknown } | null } & Record<string, unknown>;

/** What the browser asks of the page. */
export interface ChannelDirectoryDependencies {
  /** The element with this id (`el`). */
  lookup(id: string): HTMLElement;
  /** A request to the page's server (`api`). */
  request(path: string, options?: { method: string; body?: unknown }): Promise<unknown>;
  captureCredential?(): () => boolean;
  /** Whether the channel with this id is on the list (`knownChannel`). */
  known(id: string): boolean;
  /** Open one of the channel box's panels, or none (`showChannelPanel`). */
  showPanel(which: string | null): void;
  /** What the service Settings is showing is called (`settingsServiceName`). */
  serviceName(): string;
  /** The service Settings is showing, with several to choose from; null with one (`settingsService`). */
  provider(): string | null;
  /** A click handler that reports a failure rather than throwing it (`guardQuietly`). */
  guard(run: () => Promise<void>): () => void;
  /** Take the server's channel list as the truth (`adoptChannelList`). */
  adoptChannelList(payload: unknown): void;
  /** Point Settings at the channel with this id (`pointSettingsAt`). */
  pointSettingsAt(id: string): void;
  /** Redraw the channel box (`renderChannelBox`). */
  renderChannelBox(): void;
  /** What the page calls a channel (`channelName`). */
  channelName(channel: unknown): string;
  /**
   * Whether the reader can see this list: Settings is the screen up and the browse panel is open.
   * `#2797 vibe-talk-channel-add-state`: an add's retry goes only while it is, never unseen.
   */
  listShown(): boolean;
  /** The page's clock and timers. */
  now(): number;
  setTimeout(run: () => void, ms: number): ReturnType<typeof setTimeout>;
  clearTimeout(timer: ReturnType<typeof setTimeout>): void;
  /** `#3418 hide-channel`. Which channels are hidden from the bar's picker, and the choice. */
  pickerHidden: { set(id: string, on: boolean): void };
  /** Redraw the bar's picker, where a hide choice changed after a list was adopted. */
  fillReadingSelect(): void;
}

/** The browser's named commands. */
export interface ChannelDirectory {
  /** Open the browse panel, and read the first page unless it is already showing one. */
  open(): Promise<void>;
  /** Search as the owner types, once the typing pauses. */
  scheduleSearch(): void;
  /** Search now, for the text in the box, unless that is already the search on screen. */
  search(): Promise<void>;
  /** Read a page of the directory: the first page of the current search, or the next one. */
  load(more: boolean): Promise<void>;
  /** Retry the stored request that failed or never landed (`#3201`). */
  retry(): Promise<void>;
  /** Draw the rows. */
  render(): void;
  /** Empty the browse list, and drop any answer still on its way: it was for the service that was showing. */
  reset(): void;
  /**
   * `#371 channel-search-hash`. Give up on a read still on its way, as the list closes: its count stops,
   * and its answer is not drawn into a list nobody is looking at.
   */
  giveUp(): void;
  /** The channel with this id is no longer on the list: its entry can be added again. */
  forget(id: string): void;
}

/** Most partial answers one search follows by itself (`#2963`): past it, More is the reader's. */
const DIRECTORY_AUTO_CONTINUES = 25;

/**
 * How long one pending request is repolled (`#3201
 * vibe-talk-directory-pending-first`), at the tick: a sick listing page can
 * spend several request timeouts, a rate-limit wait and the naming of two
 * hundred groups behind the answer, and the local polls are cheap. Past it,
 * Try again is the reader's.
 */
const DIRECTORY_PENDING_LIMIT_MS = 600000;

/** The request still owed an answer: pending, or failed and offered Try again. The built path, so a repoll is identical by construction. */
interface OwedDirectoryRequest {
  readonly path: string;
  readonly asking: string;
  readonly base: DirectoryEntry[];
  since: number;
}

/** Nothing read. Made once, where the page wires its Settings. */
export function mountChannelDirectory(deps: ChannelDirectoryDependencies): ChannelDirectory {
  /**
   * The browse panel's state. `#19 channel-browser`.
   *
   * `generation` is what keeps a slow answer from overwriting a newer one: every fresh search takes
   * a new number, and an answer for an older number is dropped when it arrives. Typing "rel", then
   * "release", must end showing the "release" results however the two requests race.
   */
  const capture = (): (() => boolean) => deps.captureCredential?.() ?? (() => true);
  const channelDirectory: {
    query: string; entries: DirectoryEntry[]; nextCursor: string | null; truncated: boolean; partial: boolean;
    asOfMs: number | null; loading: boolean;
    failed: boolean; generation: number; searchTimer: ReturnType<typeof setTimeout> | null;
    ticker: ReturnType<typeof setTimeout> | null; adding: Set<string>;
    refused: Map<string, AddFailure>; retrying: Map<string, AddRetry>; addedHere: Set<string>; unsure: Set<string>;
    resets: number; leaves: number; autoContinues: number; pending: boolean;
    pendingTimer: ReturnType<typeof setTimeout> | null; owed: OwedDirectoryRequest | null;
  } = {
    query: "",
    entries: [],
    nextCursor: null,
    truncated: false,
    partial: false,
    asOfMs: null,
    loading: false,
    failed: false,
    generation: 0,
    searchTimer: null,
    /** `#371 channel-search-hash`. The timer that says how long the read on its way has taken. */
    ticker: null,
    adding: new Set(),
    /**
     * `#2797 vibe-talk-channel-add-state`. By source: the adds the server refused, each with its
     * refusal, whose rows offer Try again; the adds waiting for their one retry; and the channels
     * added in this page, whose rows say "Added" rather than "Already added".
     */
    refused: new Map(),
    retrying: new Map(),
    addedHere: new Set(),
    /** `#2797`. Refused adds whose outcome the list could not confirm: their rows say "Not confirmed". */
    unsure: new Set(),
    /**
     * `#2797`. How many times the list was emptied for another service (`reset`), and how many times
     * the reader left it (`giveUp`): an add's answer that arrives after either is not drawn as if
     * the reader were still looking at the list it was made from.
     */
    resets: 0,
    leaves: 0,
    autoContinues: 0,
    pending: false,
    pendingTimer: null,
    owed: null,
  };

  const tracked = (entry: DirectoryEntry): boolean => directoryEntryTracked(entry, deps.known);

  /** Stop saying how long the directory read has taken: it answered. */
  function stopTicker(): void {
    if (channelDirectory.ticker !== null) deps.clearTimeout(channelDirectory.ticker);
    channelDirectory.ticker = null;
  }

  /** Stop repolling a pending request (`#3201`). */
  function stopPending(): void {
    if (channelDirectory.pendingTimer !== null) deps.clearTimeout(channelDirectory.pendingTimer);
    channelDirectory.pendingTimer = null;
  }

  /** A short status beside a row's control: what the add is doing, or what it came to. */
  function rowStatus(text: string, refused = false): HTMLElement {
    const status = document.createElement("span");
    status.className = refused ? "directory-tracked directory-refused" : "directory-tracked";
    status.textContent = text;
    return status;
  }

  /** A row's one button. */
  function rowButton(text: string, label: string, run: () => Promise<void>, disabled = false): HTMLButtonElement {
    const button = document.createElement("button");
    button.type = "button";
    button.className = "secondary";
    button.textContent = text;
    button.disabled = disabled;
    button.setAttribute("aria-label", label);
    button.addEventListener("click", deps.guard(run));
    return button;
  }

  /**
   * `#2797 vibe-talk-channel-add-state` (ui-rules R12). Run `redraw`, which may change what is drawn
   * ABOVE the list (an add points the channel box at the channel just added, and its lines change),
   * then scroll back by however far that moved the list, so the row the reader tapped stays where
   * it was on screen.
   */
  function keepingListInPlace(redraw: () => void): void {
    const list = deps.lookup("channel-directory-list");
    const measurable = typeof list.getBoundingClientRect === "function";
    const before = measurable ? list.getBoundingClientRect().top : 0;
    redraw();
    if (!measurable) return;
    const moved = list.getBoundingClientRect().top - before;
    if (!moved) return;
    let scroller: HTMLElement | null = list.parentElement;
    while (scroller && !(scroller.scrollHeight > scroller.clientHeight
      && /(auto|scroll)/.test(getComputedStyle(scroller).overflowY))) {
      scroller = scroller.parentElement;
    }
    if (scroller) scroller.scrollTop += moved;
    else window.scrollBy(0, moved);
  }

  /** Whole seconds until an add's retry goes. */
  const secondsLeft = (retry: AddRetry): number => Math.max(1, Math.ceil((retry.at - deps.now()) / 1000));

  /**
   * Every string is text; nothing from the bridge is ever parsed as markup.
   *
   * `#2797 vibe-talk-channel-add-state`. A row says what its add is doing, from the server's answers
   * alone: Add; Adding…; Retrying in N s with Cancel while a rate-limited add waits for its one retry;
   * Not added with Try again once the server refused it; Added for a channel added in this page; and
   * Already added for one that was on the list before.
   */
  function render(): void {
    const rows = channelDirectory.entries.map((entry) => {
      const row = document.createElement("li");
      const name = document.createElement("span");
      name.className = "directory-name";
      name.textContent = entry.name;
      row.append(name);
      const retry = channelDirectory.retrying.get(entry.source);
      if (tracked(entry)) {
        row.append(rowStatus(channelDirectory.addedHere.has(entry.source) ? "Added" : "Already added"));
      } else if (retry) {
        row.append(
          rowStatus(addRetryStatus(secondsLeft(retry))),
          rowButton("Cancel", `Stop adding ${entry.name}`, async () => cancelRetry(entry)),
        );
      } else if (channelDirectory.adding.has(entry.source)) {
        row.append(rowButton("Adding…", `Add ${entry.name}`, () => addEntry(entry), true));
      } else if (channelDirectory.refused.has(entry.source)) {
        const status = channelDirectory.unsure.has(entry.source) ? "Not confirmed" : "Not added";
        row.append(rowStatus(status, true), rowButton("Try again", `Try adding ${entry.name} again`, () => addEntry(entry)));
      } else {
        row.append(rowButton("Add", `Add ${entry.name}`, () => addEntry(entry)));
      }
      return row;
    });
    deps.lookup("channel-directory-list").replaceChildren(...rows);
    deps.lookup("channel-directory-more").hidden = channelDirectory.nextCursor === null;
    (deps.lookup("channel-directory-more") as HTMLButtonElement).disabled = channelDirectory.loading;
    if (!channelDirectory.failed) deps.lookup("channel-directory-retry").hidden = true;
  }

  /**
   * A failure while showing more keeps the rows already on screen. They are still true, and
   * throwing away a list the owner was scrolling through because page three failed would be worse
   * than saying page three failed.
   */
  async function load(more: boolean): Promise<void> {
    if (!capture()()) return;
    if (!more) channelDirectory.generation += 1;
    const cursor = more ? channelDirectory.nextCursor : null;
    if (more && !cursor) return;
    // A new request supersedes any pending one (`#3201`).
    stopPending();
    channelDirectory.owed = null;
    channelDirectory.pending = false;
    if (!more) {
      channelDirectory.autoContinues = 0;
      channelDirectory.entries = [];
      channelDirectory.nextCursor = null;
      channelDirectory.truncated = false;
      channelDirectory.partial = false;
      channelDirectory.asOfMs = null;
    }
    // `#2963`: an automatic continuation of a partial answer keeps saying the
    // listing is still arriving, not a bare loading line.
    const asking = more && channelDirectory.partial
      ? directorySummary(channelDirectory, deps.serviceName())
      : directoryAskingWords(more, channelDirectory.query);
    await loadPage({
      path: directoryPath(channelDirectory.query, cursor, deps.provider()),
      asking,
      base: more ? [...channelDirectory.entries] : [],
      since: deps.now(),
    }, false);
  }

  /** Arm the one repoll of a pending request (`#3201`): unseen, it asks nothing and waits again. */
  function armPending(request: OwedDirectoryRequest, generation: number, stands: () => boolean): void {
    stopPending();
    channelDirectory.pendingTimer = deps.setTimeout(() => {
      channelDirectory.pendingTimer = null;
      if (generation !== channelDirectory.generation || !stands() || channelDirectory.owed !== request) return;
      if (!deps.listShown()) return armPending(request, generation, stands);
      void loadPage(request, true);
    }, DIRECTORY_TICK_MS);
  }

  /**
   * Issue one directory request (`#3201 vibe-talk-directory-pending-first`).
   * Its entries replace that segment of the rows (`base` plus the page), so a
   * growing pending prefix is never drawn twice; a pending answer is repolled
   * identical at the tick, bounded, spending no auto-continuation; a failure
   * or the limit keeps the rows and the stored request for Try again; a dated
   * complete answer stands unpolled. `quiet` repolls leave "Still listing…"
   * standing instead of counting a local read every second.
   */
  async function loadPage(request: OwedDirectoryRequest, quiet: boolean): Promise<void> {
    const stands = capture();
    if (!stands()) return;
    const generation = channelDirectory.generation;
    channelDirectory.loading = true;
    channelDirectory.failed = false;
    render();
    const said = deps.lookup("channel-directory-state");
    if (!quiet) {
      said.textContent = request.asking;
      // `#371 channel-search-hash`. The line says how long a slow read has taken.
      stopTicker();
      const startedAt = deps.now();
      const tick = (): void => {
        channelDirectory.ticker = null;
        if (generation !== channelDirectory.generation || !stands() || !channelDirectory.loading) return;
        said.textContent = directoryWaitWords(request.asking, deps.now() - startedAt, deps.serviceName());
        channelDirectory.ticker = deps.setTimeout(tick, DIRECTORY_TICK_MS);
      };
      channelDirectory.ticker = deps.setTimeout(tick, DIRECTORY_TICK_MS);
    }
    let payload: DirectoryPage = null;
    try {
      payload = await deps.request(request.path) as DirectoryPage;
    } catch (error) {
      if (generation !== channelDirectory.generation || !stands()) return;
      stopTicker();
      channelDirectory.loading = false;
      channelDirectory.failed = true;
      channelDirectory.pending = false;
      channelDirectory.owed = request;
      render();
      said.textContent = directoryFailureSentence(error as DirectoryFailure, deps.serviceName());
      // Retrying cannot change a refusal or a missing feature; it can change everything else.
      deps.lookup("channel-directory-retry").hidden = directoryFailureIsFinal(error as DirectoryFailure);
      return;
    }
    if (generation !== channelDirectory.generation || !stands()) return;
    stopTicker();
    channelDirectory.loading = false;
    const entries = Array.isArray(payload && payload.entries) ? (payload as { entries: DirectoryEntry[] }).entries : [];
    channelDirectory.entries = [...request.base, ...entries];
    channelDirectory.nextCursor =
      payload && typeof payload.next_cursor === "string" && payload.next_cursor
        ? payload.next_cursor
        : null;
    channelDirectory.truncated = payload !== null && payload.truncated === true;
    channelDirectory.partial = payload !== null && payload.partial === true;
    channelDirectory.pending = payload !== null && payload.pending === true;
    channelDirectory.asOfMs = payload !== null && typeof payload.as_of_ms === "number" ? payload.as_of_ms : null;
    if (channelDirectory.pending) {
      channelDirectory.owed = request;
      // The poll that crosses the limit still went out, so a listing that
      // landed at the boundary is shown rather than refused.
      if (deps.now() - request.since >= DIRECTORY_PENDING_LIMIT_MS) {
        channelDirectory.pending = false;
        channelDirectory.failed = true;
        render();
        said.textContent = directoryPendingLimitWords(deps.serviceName());
        deps.lookup("channel-directory-retry").hidden = false;
        return;
      }
      render();
      said.textContent = directorySummary(channelDirectory, deps.serviceName());
      armPending(request, generation, stands);
      return;
    }
    channelDirectory.owed = null;
    render();
    said.textContent = directorySummary(channelDirectory, deps.serviceName());
    // `#2963 vibe-talk-directory-cold-search`: a partial answer is still listing
    // behind itself; follow its continuation without another search or a press of
    // More, bounded so a listing that never completes cannot loop the page.
    if (directoryShouldContinue(channelDirectory) && deps.listShown()
      && channelDirectory.autoContinues < DIRECTORY_AUTO_CONTINUES) {
      if (!stands()) return;
      channelDirectory.autoContinues += 1;
      await load(true);
    }
  }

  /** Stop an add's retry timers, and forget that it was waiting. */
  function dropRetry(source: string): void {
    const retry = channelDirectory.retrying.get(source);
    if (!retry) return;
    if (retry.timer !== null) deps.clearTimeout(retry.timer);
    if (retry.ticker !== null) deps.clearTimeout(retry.ticker);
    channelDirectory.retrying.delete(source);
  }

  /**
   * `#2797 vibe-talk-channel-add-state`. Wait as the server asked, saying how long is left, then add
   * once more. One retry, as a send makes (`#2614 vibe-talk-send-auto-retry`): if it is refused too,
   * the row offers Try again.
   */
  function scheduleRetry(entry: DirectoryEntry, failure: AddFailure, delay: number, provider: string | null, stands: () => boolean): void {
    const said = deps.lookup("channel-directory-add-state");
    const retry: AddRetry = { entry, failure, at: deps.now() + delay, provider, timer: null, ticker: null };
    channelDirectory.retrying.set(entry.source, retry);
    const tell = (): void => {
      said.textContent = addRetryWords(entry.name, deps.serviceName(), secondsLeft(retry));
    };
    const tick = (): void => {
      retry.ticker = null;
      if (!stands() || channelDirectory.retrying.get(entry.source) !== retry) return;
      // Left unseen (Settings closed), the retry stops: it never goes where nobody can Cancel it.
      if (!deps.listShown()) return cancelRetry(entry);
      render();
      tell();
      retry.ticker = deps.setTimeout(tick, ADD_RETRY_TICK_MS);
    };
    retry.timer = deps.setTimeout(() => {
      retry.timer = null;
      if (!stands() || channelDirectory.retrying.get(entry.source) !== retry) return;
      if (!deps.listShown()) return cancelRetry(entry);
      dropRetry(entry.source);
      void deps.guard(() => addEntry(entry, true, retry.provider))();
    }, delay);
    retry.ticker = deps.setTimeout(tick, ADD_RETRY_TICK_MS);
    render();
    tell();
  }

  /** The reader stopped an add's retry: it stays not added, with Try again. */
  function cancelRetry(entry: DirectoryEntry): void {
    const retry = channelDirectory.retrying.get(entry.source);
    if (!retry) return;
    dropRetry(entry.source);
    refuse(entry, retry.failure);
  }

  /**
   * Mark an add refused, and say so: not added (or, `unsure`, not confirmed either way), why
   * (`words`, else the refusal's), and Try again on its row.
   */
  function refuse(entry: DirectoryEntry, failure: AddFailure, words: string | null = null, unsure = false): void {
    channelDirectory.refused.set(entry.source, failure);
    if (unsure) channelDirectory.unsure.add(entry.source);
    else channelDirectory.unsure.delete(entry.source);
    render();
    deps.lookup("channel-directory-add-state").textContent = words ?? addFailureWords(failure, entry.name, deps.serviceName());
  }

  /**
   * An add whose outcome the page cannot take from the answer is settled from the server's own list:
   * a 409 that says the source is already a channel here, and a failure that never brought an answer
   * back whole (the server may still have finished it). The channel list and this search are read
   * again; the row and the line then say what the picker shows. Already added (or Added, after a lost
   * answer) only when the picker has the channel; not added, or "could not be confirmed" when the
   * list could not be read again, otherwise, and never a claim the picker cannot show.
   */
  async function settleFromServer(entry: DirectoryEntry, failure: AddFailure, stands: () => boolean): Promise<void> {
    const resets = channelDirectory.resets;
    let listRead = true;
    let list: unknown = null;
    try {
      list = await deps.request("/api/v1/channels");
    } catch (_error) {
      listRead = false;
    }
    // `#3469` surfaces review: whose work this is, asked between the two
    // requests and before anything is adopted. The catch used to swallow
    // whatever the list read threw and read the directory anyway, so a
    // token another tab swapped while the first read travelled got a fresh
    // directory read under the unproven replacement — entries drawn and
    // all, since the check after the load only stopped what came next. A
    // refused token was quieter: the client stood the load down, and its
    // failure path left an owed request and a failure sentence over the
    // clear. A reset landing in the microtask after the client's last
    // check is the same crossing on the success path, which is why the
    // list isn't adopted inside the try either.
    if ((resets !== channelDirectory.resets || !stands())) return;
    if (listRead) deps.adoptChannelList(list);
    if ((resets !== channelDirectory.resets || !stands())) return;
    await load(false);
    if ((resets !== channelDirectory.resets || !stands())) return;
    const fresh = channelDirectory.entries.find((one) => one.source === entry.source);
    const said = deps.lookup("channel-directory-add-state");
    if (fresh && fresh.channel_id && deps.known(String(fresh.channel_id))) {
      // `#3418`: Put back, the add form and a browsed add the server answered all clear a
      // stale hide, and this end has to as well, because Help promises Browse does the same
      // thing Put back does. The stale id is reachable in one sync window — one device hides,
      // another removes before the hide lands, so its clear is a no-op and the hide arrives
      // after the removal — and without this the line below calls the channel in the picker
      // while it stands under Hidden. The list was adopted before the fresh row named the
      // channel, so the picker draws again.
      deps.pickerHidden.set(String(fresh.channel_id), false);
      deps.fillReadingSelect();
      // The second fill can forget nested here (`#3469`), as the adoption
      // above could: no refusal is cleared, no entry marked added and no
      // line written for a credential that went inside it.
      if ((resets !== channelDirectory.resets || !stands())) return;
      channelDirectory.refused.delete(entry.source);
      const lost = addOutcomeUnknown(failure);
      if (lost) channelDirectory.addedHere.add(entry.source);
      render();
      said.textContent = lost
        ? `Added. "${entry.name}" is now in the channel picker.`
        : `"${entry.name}" is already in your channel list.`;
      return;
    }
    // Not in the picker: the picker is the truth the row shows, whatever the directory's own flag
    // says, so the row and the line cannot disagree.
    if (fresh) {
      fresh.tracked = false;
      fresh.channel_id = null;
    }
    const confirmed = listRead && !channelDirectory.failed && !channelDirectory.pending;
    if (addOutcomeUnknown(failure)) return refuse(fresh || entry, failure, null, true);
    if (!confirmed) return refuse(fresh || entry, failure, addConflictUnconfirmedWords(entry.name), true);
    refuse(fresh || entry, failure, addConflictUnlistedWords(entry.name));
  }

  /**
   * Add one browsed channel through the ordinary add route, and take the server's answer as the list.
   * `retried` is the one retry a rate-limited add makes by itself; `provider` the service it is for,
   * taken when the reader pressed Add.
   */
  async function addEntry(entry: DirectoryEntry, retried = false, provider: string | null = deps.provider()): Promise<void> {
    if (tracked(entry) || channelDirectory.adding.has(entry.source)) return;
    dropRetry(entry.source);
    channelDirectory.refused.delete(entry.source);
    channelDirectory.unsure.delete(entry.source);
    const stands = capture();
    if (!stands()) return;
    const resets = channelDirectory.resets;
    const leaves = channelDirectory.leaves;
    // `#2797` (ui-rules R12): what an add says goes on its own line BELOW the list, so a sentence
    // that grows from one line to three never moves the rows above it; the line over the list keeps
    // the search's count.
    const said = deps.lookup("channel-directory-add-state");
    const label = directoryLabel(entry.name);
    channelDirectory.adding.add(entry.source);
    render();
    said.textContent = `Adding "${entry.name}" and checking that it can be read…`;
    let payload: AddedChannel | null = null;
    try {
      const body: Record<string, unknown> = { source: entry.source, label };
      // `#355 provider-grouped-channels`. Added to the service it was listed for.
      if (provider !== null) body.provider = provider;
      payload = await deps.request("/api/v1/channels", {
        method: "POST",
        body,
      }) as AddedChannel;
    } catch (error) {
      channelDirectory.adding.delete(entry.source);
      // `#2797 vibe-talk-channel-add-state`. A refusal never marks the entry added: only an answer
      // carrying the list does, or the list read again. The list emptied for another service while
      // this was on its way: nothing of it is drawn there. The reader left the list: no retry, and
      // nothing read again for a list nobody is looking at.
      if ((resets !== channelDirectory.resets || !stands())) return render();
      const failure = error as AddFailure;
      const looking = leaves === channelDirectory.leaves && deps.listShown();
      const delay = retried || !looking ? null : addRetryDelay(failure);
      if (delay !== null) {
        scheduleRetry(entry, failure, delay, provider, stands);
      } else if (looking && (addConflictClaimsListed(failure) || addOutcomeUnknown(failure))) {
        await settleFromServer(entry, failure, stands);
      } else {
        refuse(entry, failure);
      }
      return;
    }
    channelDirectory.adding.delete(entry.source);
    // `#3469` surfaces review: the same order the settle path takes. This
    // used to clear the hide and adopt the list before asking whose list
    // it still was, so a forget landing in the microtask after the
    // client's last check got the old credential's channel list adopted
    // over it. The price is the service switch, which resets Browse too:
    // an add answered after one no longer adopts its list or clears a
    // stale hide here, so the next client-config carries the list and a
    // hide that landed after a removal can still keep the channel under
    // Hidden until the reader puts it back.
    if ((resets !== channelDirectory.resets || !stands())) return render();
    // `#3418`: a browsed add does what Put back does, as Help says, so it clears a hide that
    // landed after another device removed the channel. Before the list is adopted, and
    // whoever is looking by now, because the channel is back on the server's list either way.
    if (payload.channel && payload.channel.id) deps.pickerHidden.set(String(payload.channel.id), false);
    deps.adoptChannelList(payload);
    // The settle's order behind the adoption too (`#3469`): filling the
    // reading picker can run the whole forget nested in this landing,
    // and the row state, the point and the box behind it aren't the
    // replacement's. Plainly, not `render()` — the forget cleared the
    // directory, and drawing it only puts furniture back.
    if ((resets !== channelDirectory.resets || !stands())) return;
    channelDirectory.addedHere.add(entry.source);
    entry.tracked = true;
    entry.channel_id = payload.channel && payload.channel.id ? String(payload.channel.id) : null;
    // A search while the add was on its way (or waiting for its retry) drew new rows for the same
    // source: they are this channel too.
    for (const shown of channelDirectory.entries) {
      if (shown !== entry && shown.source === entry.source) {
        shown.tracked = true;
        shown.channel_id = entry.channel_id;
      }
    }
    if (leaves !== channelDirectory.leaves || !deps.listShown()) {
      // Left meanwhile: the row says Added when the list is opened again; Settings is not moved.
      render();
      said.textContent = `Added. "${deps.channelName(payload.channel || { label })}" is now in the channel picker.`;
      return;
    }
    keepingListInPlace(() => {
      if (entry.channel_id) deps.pointSettingsAt(entry.channel_id);
      // Choosing a service redraws the box itself (`#3469`), so the point
      // gets its own check rather than only the box getting one.
      if (!stands()) return;
      // The box onto the channel just added, as the add form does: with one chat service
      // `pointSettingsAt` only sets the picker, which fires nothing, and who is who names its channel
      // (`#402 who-is-who-channel-box`), so a box left drawn for the last channel says so in words.
      deps.renderChannelBox();
      render();
    });
    // No check between the box and `render()`: the rows are local, and a
    // forget inside the box reset them empty, so drawing them puts
    // nothing back. The sentence is the act that answers to the capture.
    if (!stands()) return;
    // Named from the answer, for the reason the add form gives.
    const added = deps.channelName(payload.channel || { label });
    said.textContent = `Added. "${added}" is now in the channel picker.`;
  }

  async function search(): Promise<void> {
    if (channelDirectory.searchTimer !== null) {
      deps.clearTimeout(channelDirectory.searchTimer);
      channelDirectory.searchTimer = null;
    }
    const query = (deps.lookup("channel-directory-search") as HTMLInputElement).value.trim();
    const showing = !channelDirectory.failed && channelDirectory.entries.length > 0;
    if (query === channelDirectory.query && (showing || channelDirectory.pending)) return;
    channelDirectory.query = query;
    await load(false);
  }

  return {
    async open() {
      deps.showPanel("browse-channel-fields");
      deps.lookup("channel-directory-search").focus();
      if (channelDirectory.pending && channelDirectory.owed && channelDirectory.pendingTimer === null) {
        // Closed while pending (`#3201`): resume the identical request.
        await loadPage(channelDirectory.owed, true);
      } else if (channelDirectory.entries.length === 0 || channelDirectory.failed) {
        await load(false);
      } else {
        render();
      }
    },
    scheduleSearch() {
      if (channelDirectory.searchTimer !== null) deps.clearTimeout(channelDirectory.searchTimer);
      channelDirectory.searchTimer = deps.setTimeout(() => {
        channelDirectory.searchTimer = null;
        search();
      }, DIRECTORY_SEARCH_DELAY_MS);
    },
    search,
    load,
    retry: async () => {
      // The stored request, with a fresh poll budget (`#3201`); else the old guess.
      const owed = channelDirectory.owed;
      if (!owed) return load(channelDirectory.entries.length > 0 && channelDirectory.nextCursor !== null);
      owed.since = deps.now();
      await loadPage(owed, false);
    },
    render,
    reset() {
      stopPending();
      stopTicker();
      channelDirectory.owed = null;
      channelDirectory.pending = false;
      channelDirectory.generation += 1;
      channelDirectory.resets += 1;
      if (channelDirectory.searchTimer !== null) {
        deps.clearTimeout(channelDirectory.searchTimer);
        channelDirectory.searchTimer = null;
      }
      // `#2797 vibe-talk-channel-add-state`. The adds were the other service's: a retry still
      // waiting is stopped, not sent into a list nobody is looking at.
      for (const source of [...channelDirectory.retrying.keys()]) dropRetry(source);
      channelDirectory.refused.clear();
      channelDirectory.unsure.clear();
      channelDirectory.addedHere.clear();
      channelDirectory.query = "";
      channelDirectory.entries = [];
      channelDirectory.nextCursor = null;
      channelDirectory.truncated = false;
      channelDirectory.partial = false;
      channelDirectory.asOfMs = null;
      channelDirectory.loading = false;
      channelDirectory.failed = false;
      (deps.lookup("channel-directory-search") as HTMLInputElement).value = "";
      deps.lookup("channel-directory-state").textContent = "";
      deps.lookup("channel-directory-add-state").textContent = "";
      render();
    },
    giveUp() {
      // `#2797 vibe-talk-channel-add-state`. The reader left the list: a retry still waiting stops,
      // and stays not added with Try again, rather than going unseen where Cancel cannot be reached;
      // an add still on its way arms none.
      channelDirectory.leaves += 1;
      for (const retry of [...channelDirectory.retrying.values()]) cancelRetry(retry.entry);
      // A pending list is not loading between polls (`#3201`); its timer stops
      // either way, and reopening resumes the stored request.
      stopPending();
      if (!channelDirectory.loading) return;
      stopTicker();
      channelDirectory.generation += 1;
      channelDirectory.loading = false;
    },
    forget(id) {
      // The directory is cached while Settings stays open. Put a removed source back into its real
      // state immediately; otherwise reopening Browse in the same page still said "Already added"
      // and offered no way to add it again.
      for (const entry of channelDirectory.entries) {
        if (String(entry.channel_id || "") === String(id)) {
          entry.tracked = false;
          entry.channel_id = null;
          channelDirectory.addedHere.delete(entry.source);
        }
      }
    },
  };
}
