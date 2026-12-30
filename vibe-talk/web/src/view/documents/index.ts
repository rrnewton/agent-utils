// view/documents (`documents-view-client`): the Documents view — the list of
// documents linked in chat, and the full-screen reader for one of them. Its
// public interface; the page mounts it once and shows it as the `docs` view.

export { createDocumentsList, dedupeDocumentRows, documentIdentity, documentMatchesNameFilter } from "./list.ts";
export type { DocumentsList, DocumentsListDependencies, DocumentsListPlace } from "./list.ts";
export { DOC_BOOKMARKS_KEY, DOC_STATES_KEY, parseDocBookmarks, parseDocStates, serializeDocBookmarks, serializeDocStates, withDocBookmark, withDocFlag } from "./docstate.ts";
export { bookmarkBlockIn, bookmarkChunkOnScreen, bookmarkWords } from "./bookmark.ts";
export type { DocBookmark } from "./bookmark.ts";
export { createDocumentsReader, currentOutlineIndex, highlightSearchTerms, openDocumentNotice } from "./reader.ts";
export { createDocumentsSearch } from "./search.ts";
export type { DocumentsSearch, DocumentsSearchDependencies, DocumentSearchHit } from "./search.ts";
export type { DocumentsReader, DocumentsReaderDependencies, OpenDocument } from "./reader.ts";
export { renderDocumentMarkdown, documentHeadingId } from "./render.ts";
export { listAnchorDelta, listAnchorOf, readerAnchorDelta, readerAnchorOf } from "./viewstate.ts";
export type { ListAnchor, ReaderAnchor } from "./viewstate.ts";
export { documentReadBlocks, setInternalLinkHostProvider, setInternalLinkHosts } from "./blocks.ts";
export type { DocumentReadBlock } from "./blocks.ts";
export { createViewSelector, MODE_LABELS, MODE_ORDER } from "./selector.ts";
export type { ModeName, ViewSelector, ViewSelectorDependencies } from "./selector.ts";
export type { DocumentMention, DocumentRow, DocumentsListAnswer } from "./types.ts";
export { createDocumentsChannelScope, DOCS_CHANNEL_KEY } from "./channelscope.ts";
export type { DocumentsChannelScope, DocumentsChannelScopeDependencies } from "./channelscope.ts";

import { createListening } from "../dom/index.ts";
import { createDocBookmarksStore, createDocStatesStore } from "./docstate.ts";
import type { DocStateStorage } from "./docstate.ts";
import { createDocumentsList, FOLLOW_SLACK_PX } from "./list.ts";
import type { DocumentsListPlace } from "./list.ts";
import { createDocumentsReader, openDocumentNotice } from "./reader.ts";
import { setInternalLinkHostProvider } from "./blocks.ts";
import { centrePopupOver } from "../dom/index.ts";
import { createDocumentsSearch } from "./search.ts";
import type { OpenDocument } from "./reader.ts";
import type { ListAnchor, ReaderAnchor } from "./viewstate.ts";
import { createDocumentsChannelScope } from "./channelscope.ts";
import { credentialStale, credentialStaleError } from "./loadfailure.ts";

/** What the Documents view needs from the page. */
export interface DocumentsViewDependencies {
  api(path: string, options?: { method?: string; body?: unknown; applySystemToggle?: boolean }): Promise<unknown>;
  /** Bring an element into view through the scroll owner (`#1251 scroll-single-owner`). */
  intoView(element: Element, block: string, inline?: string): void;
  /** Move the shared scroller by a measured delta, put it at a measured position, or take it to its foot, through the scroll owner (`#1251 scroll-single-owner`). */
  nudge(scroller: HTMLElement, delta: number): void;
  /** `#3400`: the scroll owner's room-holding write, for the bookmark line. */
  holdRowAt?(area: HTMLElement, row: HTMLElement, delta: number): void;
  /** `#3400`: the scroll owner's scoped room clear, for a document opening. */
  clearRoomsIn?(root: HTMLElement): void;
  toPosition(scroller: HTMLElement, top: number): void;
  toFoot(scroller: HTMLElement): void;
  byId(id: string): HTMLElement;
  /** The page's root element, where the stylesheet reads list-or-reader (`#2283`). Unwired, unmarked. */
  root?(): HTMLElement;
  /** Read one document aloud through the page's shared read-aloud owner (`#1039`). */
  readDocument(doc: {
    key: string; title?: string; texts: readonly string[];
    kinds?: readonly string[];
    sections?: readonly number[];
    onReadingBlock?: (block: number | null, element?: number | null) => unknown;
    onReact?: (block: number, text: string) => unknown;
    reader?: boolean;
  }, from?: { part: number; block: number | null; piece?: number; offset?: number }): unknown;
  /** `#2006`: where a Documents React posts, as kept in Settings. */
  reactPolicy(): "mention" | "discussion";
  /** `#2006`: open the quick reply for a document React, posting through `send` into `channel`. */
  openDocumentReply(quote: string, box: { top: number; bottom: number; left: number; right: number } | null, context: string, send: (text: string) => Promise<void>, channel?: string): unknown;
  /** Stop the reading of document `key`, where that document's is the one playing; no other. */
  stopSpeaking?(key: string): unknown;
  /**
   * The deployment's internal link hosts as client-config names them
   * (`#2007 vibe-talk-speech-short-links`), read on use for the speech rule a
   * device voice applies to a document read. Absent, no host is internal.
   */
  internalLinkHosts?(): readonly string[];
  onStatus?(text: string): unknown;
  /**
   * `#3448 reader-bar-view-buttons`: a refusal in the error panel, which
   * stays, with one named next step where there is one. The status line
   * takes itself away, so it isn't where a jump says it went nowhere.
   */
  onError?(text: string, options?: { readonly actionLabel?: string; readonly onAction?: () => unknown }): unknown;
  /** The open levels changed (a document opened or closed): sync the history. */
  onLevelChange?(): unknown;
  /**
   * The reader's Back button was pressed (`#1082 documents-back-chain`): the
   * page's navigation pops its top back level, the same pop the back gesture
   * takes, so a document opened from a channel returns there. Where the page
   * wires none, the view pops its own chain one step.
   */
  onBack?(): unknown;
  /** Jump to the message that mentioned a document. */
  onJumpToMention?(mention: import("./types.ts").DocumentMention): unknown;
  /**
   * The device storage per-document state is kept in (`#1265`), read on use so
   * an owner made before the ports still works; memory alone without one.
   */
  storage?(): DocStateStorage;
  /** Close the hamburger menu, where the page wired its owner (`#1265`). */
  closeActionMenu?(): unknown;
  /** The channel being read (`#3417`); a switch from it stays in that channel. */
  selectedChannelId?(): string;
  /** The bar picker's All channels value (`ALL_CHANNELS`). */
  allChannels?: string;
  /**
   * The server's channel ids (`#3418`), or null until a list has been
   * adopted: scope validity, never the drawn picker level.
   */
  channelIds?(): readonly string[] | null;
  /**
   * Redraw the bar's picker for the view now standing, at its subject's
   * level (`#3417`, `#3418`). The directory owns the options; this view
   * only says when the subject changed.
   */
  redrawChannelPicker?(): void;
  /** `#3469`: the credential one act belongs to. Optional for doubles. */
  captureCredential?(): () => boolean;
}

/** The Documents view, once mounted. */
export interface DocumentsView {
  /**
   * Show the list (refreshing it) or, with `key`, open that document.
   * `from` is the mode a switch came from (`#3417`): after the first
   * visit, which is All channels, a switch from the channel scopes
   * Documents to that channel. A showing that names no mode — a deep
   * link, a document opened over the view — keeps the chosen scope.
   */
  show(key?: string, from?: string): Promise<void>;
  /** The channel Documents shows, or null for every channel (`#3417`). */
  channelScope(): string | null;
  /** A choice on the bar's selector over Documents: redraw the list under it, the reader unmoved. */
  chooseChannelScope(value: string): void;
  /** Point the bar's one selector at `view`, after a view switch. */
  syncChannelPicker(view: string): void;
  /**
   * The directory rebuilt the picker for a reason of its own — a synced
   * hide, a level, a channel list (`#3418`). The drawing already shows
   * the scope, so this only redraws the list where that scope fell back
   * to All because its channel left the server.
   */
  channelPickerFilled(view: string): void;
  /**
   * Back from the reader one step (`#1082 documents-back-chain`): to the
   * previous document in the open chain, or to the list at the chain's start;
   * stops any reading where it reaches the list. The history's close of a
   * `document` level and the view's own way back both take this one step.
   */
  showList(): void;
  /** The same one step back as `showList`, under its Back name. */
  back(): void;
  /** How many documents are open in the chain (0 on the list): its back levels. */
  depth(): number;
  /** Whether the reader (rather than the list) is up. */
  reading(): boolean;
  /**
   * Start reading the open document aloud (`#2004`): the bottom-bar Read's
   * start while a document is open, through the reader's one start path.
   * Nothing where the list is up.
   */
  readAloud(): void;
  /** The document open in the reader while it is up, else null (`#1040`). */
  current(): OpenDocument | null;
  /** The voice notice for the open document, or null where none is open. */
  documentNotice(): string | null;
  /** Whether the reader's outline pop-up is open (its `menu:outline` back level). */
  outlineOpen(): boolean;
  /** Toggle the reader's outline pop-up, as its button does. */
  toggleOutline(): void;
  /** Close the outline pop-up where open; say whether it was. */
  closeOutline(): boolean;
  /** Whether hidden documents are being shown dimmed (the hamburger toggle). */
  showHidden(): boolean;
  /** Show or stop showing hidden documents, as the hamburger item does. */
  setShowHidden(on: boolean): void;
  /** Per-document state landed from another device: reread and redraw both surfaces. */
  reloadDocStates(): void;
  /** A document flight ended on the live stream (`#2852`): reader and list each take theirs. */
  takeDocumentEvent(event: unknown): void;
  /**
   * The credential is gone (`#3469` review): forget everything this
   * view read with it — the list, the open document, the search hits,
   * the chain and its places, the channel scope — and stop the minute
   * poll and any run still in flight, so no late answer draws or
   * announces anything. The reader's own state stands whole: stars,
   * hidden flags and bookmarks, the bucket and toggles, and the search
   * words they typed. Nothing is read again and the server's cached
   * documents aren't touched. A picker sync after this writes no
   * channel back in; the next showing is what starts the view again.
   */
  forget(): void;
  /** Take down every listener the view added. */
  unmount(): void;
}

/** Mount the Documents view over `#pane-docs`. Construction does nothing. */
export function createDocumentsView(deps: DocumentsViewDependencies): DocumentsView {
  // The reader's speech rule reads the configured internal hosts on use
  // (`#2007`), so a client-config answer landing after construction still counts.
  if (deps.internalLinkHosts) setInternalLinkHostProvider(deps.internalLinkHosts);
  const listening = createListening();
  /**
   * `#2283 vibe-talk-root-has-rules`. List or reader, on the root beside the two views'
   * own `hidden` writes: the stylesheet keys the bar's Documents members off this one fact
   * instead of re-searching the whole document for the views on every toggle.
   */
  function markDocs(which: "list" | "reader"): void {
    const root = deps.root?.();
    if (root && root.getAttribute("data-docs") !== which) root.setAttribute("data-docs", which);
  }
  let readingNow = false;
  let wired = false;
  let liveTimer = 0;
  /** Fetch's size watcher (`#3417`); null where the host has no such thing. */
  let fetchWatcher: ResizeObserver | null = null;
  /**
   * The open chain (`#1082 documents-back-chain`): every document opened
   * through this view, the reader's current one last, each with the shared
   * scroller's place when the next document opened over it. Back pops one.
   * Only the chain's depth leaves the view (as back levels, through the
   * page's wiring); where the chain's first document was opened from — a
   * channel, the list — is the page navigation's jump, not the view's.
   */
  let chain: { key: string; scrollTop: number; anchor: ReaderAnchor | null }[] = [];
  /**
   * The list's place when a document opened from it (`#1264
   * documents-scroll-landings`): where Back to the list lands — the bottom
   * where it was parked there, the exact offset where the reader had
   * scrolled up. Null where no document was opened from the list.
   */
  let listPlace: DocumentsListPlace | null = null;
  /**
   * The documents view state (`#2005 vibe-talk-documents-keep-place`): the
   * list's anchor (its top card and every card's offset, kept beside the raw
   * `listPlace` above) and whether the view was ever entered — the first
   * entry is fresh (the list at its bottom), every later bare showing is a
   * return that restores the anchors. Written by the scroll capture below
   * and at each open; read only by a return.
   */
  let listAnchor: ListAnchor | null = null;
  let entered = false;
  /**
   * A list landing is in flight (a Back or return refresh whose rows have
   * not landed): scrolls in that window describe the transition — the shared
   * scroller still holding the reader's offset over a half-swapped pane —
   * not the list, so the scroll capture must not record them (`#2005`).
   */
  let listLanding = false;
  /**
   * The channel scope changed since the list was drawn (`#3417`): its
   * recorded place names another channel's cards, so the next showing
   * of the list starts at its newest end, as a channel change does.
   */
  let freshList = false;
  /** Which landing refresh owns `listLanding` and the place it lands on (`#3417`). */
  let landingTicket = 0;
  // Which credential this view stands under (`#3469` review), and
  // whether the forget has run since the last showing. The owners
  // below guard their own reads; this epoch covers what the view
  // itself holds across an await — a discussion jump, a React send
  // the composer still owns, an open's landing — while `forgotten`
  // keeps a picker sync that arrives after the forget from writing
  // a channel back into a view nobody has shown again.
  let epoch = 0;
  let forgotten = false;
  // `#3469`: the epoch only moves once a forget runs, so it can't see
  // another tab's swap that nothing has captured yet, and it isn't
  // asked again by itself after a call that starts a read. Acts here
  // capture where they start and re-ask after each such call.
  const capture = (): (() => boolean) => deps.captureCredential?.() ?? (() => true);
  // The Fetch menu's armed clear and the run that owns the button.
  // They live here rather than in `wire()` (`#3469` review): a forget
  // that only fixed the DOM would leave "Clear cached documents"
  // armed for the next press, and a forgotten run settling late
  // would free the button a newer run is using.
  let clearArmed = false;
  let fetchRun = 0;

  /** The shared scroller's place now, or 0 where it cannot be read. */
  function scrollTopNow(): number {
    try {
      const top = deps.byId("scroll-area").scrollTop;
      return typeof top === "number" && Number.isFinite(top) ? top : 0;
    } catch {
      return 0;
    }
  }

  /** The list's place now, where the list is the pane on screen; else null. */
  function listPlaceNow(): DocumentsListPlace | null {
    try {
      if (deps.byId("pane-docs").hidden || deps.byId("docs-list-view").hidden) return null;
      const scroller = deps.byId("scroll-area");
      const top = typeof scroller.scrollTop === "number" && Number.isFinite(scroller.scrollTop) ? scroller.scrollTop : 0;
      const follow = top + scroller.clientHeight >= scroller.scrollHeight - FOLLOW_SLACK_PX;
      return { top, follow };
    } catch {
      return null;
    }
  }

  /** Take the recorded list place, forgetting it; null where none stands. */
  function takeListPlace(): DocumentsListPlace | undefined {
    const place = listPlace;
    listPlace = null;
    return place ?? undefined;
  }

  /** Put the shared scroller back at `top`, where it can be written. */
  function restoreScrollTop(top: number): void {
    try {
      deps.toPosition(deps.byId("scroll-area"), top);
    } catch {
      // A host without the scroller keeps the reader where it opened.
    }
  }

  /**
   * Record where the reader stands in the open document (`#2005`): the raw
   * offset, and its paragraph anchor where one can be measured (the anchor
   * already recorded stands where this look measures nothing).
   */
  function captureReaderPlace(): void {
    if (forgotten) return;
    const topEntry = readingNow ? chain[chain.length - 1] : undefined;
    if (!topEntry) return;
    topEntry.scrollTop = scrollTopNow();
    topEntry.anchor = reader.captureAnchor() ?? topEntry.anchor;
  }

  /**
   * Record where the list stands (`#2005`): its anchor and its raw place,
   * each kept where this look finds nothing (off screen, unmeasured).
   */
  function captureListPlace(): void {
    if (forgotten || readingNow || listLanding) return;
    const anchor = list.capturePlace();
    if (anchor !== null) listAnchor = anchor;
    const raw = listPlaceNow();
    if (raw !== null) listPlace = raw;
  }

  /** Land the open document back on its recorded place: raw, then anchored. */
  function restoreReaderPlace(entry: { scrollTop: number; anchor: ReaderAnchor | null }): void {
    restoreScrollTop(entry.scrollTop);
    const delta = reader.anchorDelta(entry.anchor);
    if (delta !== null && delta !== 0) {
      try {
        deps.nudge(deps.byId("scroll-area"), delta);
      } catch {
        // A host without the scroller keeps the raw place just restored.
      }
    }
  }

  // One store for the list's cards and the reader's header star (`#1265`),
  // over the device storage the page hands in, read on use.
  const docStates = deps.storage
    ? createDocStatesStore({
        getItem: (key) => deps.storage?.().getItem(key) ?? null,
        setItem: (key, value) => deps.storage?.().setItem(key, value),
        removeItem: (key) => deps.storage?.().removeItem(key),
      })
    : createDocStatesStore(null);
  // `#3400`: the bookmarks over the same storage and their own synced key,
  // which a tab from before bookmarks has never heard of and so can't write.
  const docBookmarks = deps.storage
    ? createDocBookmarksStore({
        getItem: (key) => deps.storage?.().getItem(key) ?? null,
        setItem: (key, value) => deps.storage?.().setItem(key, value),
        removeItem: (key) => deps.storage?.().removeItem(key),
      })
    : createDocBookmarksStore(null);
  // Which channel's documents stand here (`#3417`), kept on this device
  // in the same storage, read on use as the states above are.
  const channelScope = createDocumentsChannelScope({
    channelIds: deps.channelIds,
    selectedChannelId: deps.selectedChannelId,
    allChannels: deps.allChannels,
    storage: deps.storage,
  });
  // Whether this view asked for the redraw standing: it applies the scope
  // and refreshes on its own terms below, so the directory's word about
  // the same drawing mustn't start a second read.
  let redrawingPicker = false;
  function redrawChannelPicker(): void {
    if (!deps.redrawChannelPicker) return;
    redrawingPicker = true;
    try {
      deps.redrawChannelPicker();
    } finally {
      redrawingPicker = false;
    }
  }

  const reader = createDocumentsReader({
    api: deps.api,
    captureCredential: deps.captureCredential,
    byId: deps.byId,
    intoView: deps.intoView,
    nudge: deps.nudge,
    holdRowAt: deps.holdRowAt,
    clearRoomsIn: deps.clearRoomsIn,
    readDocument: deps.readDocument,
    stopSpeaking: deps.stopSpeaking,
    star: {
      isStarred: (key) => list.isStarred(key),
      toggle: (key) => list.setStarred(key, !list.isStarred(key)),
    },
    bookmark: docBookmarks,
    onBack: () => {
      // The same pop as the gesture, where the page wired its navigation;
      // the view's own one step where it did not.
      if (deps.onBack) deps.onBack();
      else back();
    },
    onStatus: deps.onStatus,
    // A document opened from a document (`#1081 documents-relative-links`)
    // goes through this same `openDocument` entry a list tap uses — the one
    // open path `#1082 documents-back-chain` builds its chain on.
    onOpenDocument: (key) => openDocument(key),
    onOutlineChange: () => deps.onLevelChange?.(),
    onDocumentReact: (react) => reactToDocument(react),
    onDocumentRow: (key, row) => takeDocumentRow(key, row),
    onDocumentLoadFailed: (key) => documentLoadFailed(key),
  });
  const list = createDocumentsList({
    api: deps.api,
    captureCredential: deps.captureCredential,
    byId: deps.byId,
    nudge: deps.nudge,
    toPosition: deps.toPosition,
    toFoot: deps.toFoot,
    docStates,
    onOpen: (key) => {
      void openDocument(key);
    },
    onMentions: (row) => showMentions(row),
    onStatus: deps.onStatus,
    onStarredOnlyChange: (on) => {
      try {
        const toggle = deps.byId("docs-starred-toggle");
        toggle.setAttribute("aria-pressed", String(on));
        toggle.textContent = on ? "★" : "☆";
      } catch {
        // A host without the bar toggle keeps the filter as it was.
      }
    },
    onDownloadedOnlyChange: (on) => {
      try {
        deps.byId("docs-downloaded-toggle").setAttribute("aria-pressed", String(on));
      } catch {
        // A host without the bar toggle keeps the filter as it was.
      }
    },
  });
  const search = createDocumentsSearch({
    api: deps.api,
    captureCredential: deps.captureCredential,
    byId: deps.byId,
    onOpen: (key, terms) => {
      void openDocument(key, terms);
    },
    // The default search is the list's local name filter (`#1767`); only the
    // "Search text" checkbox takes the field to the server.
    onFilter: (query) => list.setNameFilter(query),
    channelFilter: () => list.channelFilter(),
    onStatus: deps.onStatus,
  });

  /**
   * Put the chosen scope on the list and its search (`#3417`). A changed
   * scope drops the hits found under the old one — words standing in
   * full-text mode search the new channel at once — and owes the list a
   * fresh landing, since its recorded place names another channel's cards.
   */
  function applyChannelScope(): boolean {
    // `#3448`: the reader's jumps answer for the scope standing now,
    // however it changed — a return adopting another channel, a choice
    // behind the reader, a removed channel falling back to All.
    syncJumpTargets();
    if (!list.setChannelFilter(channelScope.scope())) return false;
    search.scopeChanged();
    freshList = true;
    listAnchor = null;
    listPlace = null;
    return true;
  }

  /**
   * One landing refresh, owned by a ticket (`#3417`). The list's stream
   * gives a landing the road: it supersedes whatever stands, while the
   * minute tick, a document event the stale rows still name, a pull and
   * a fetch follow-up all coalesce into the re-read owed behind it, so
   * a batch over a hot server can't leave the reader looking at the old
   * channel. A superseded landing answers false whether it landed late
   * or threw, and the ticket says the same from this side, so a dead
   * one can neither clear the flags a newer landing owns nor report an
   * error it no longer owns. Says whether this ticket's read painted.
   */
  async function refreshWithLanding(place?: DocumentsListPlace): Promise<boolean> {
    const stands = capture();
    if (!stands()) return false;
    const ticket = ++landingTicket;
    listLanding = true;
    try {
      return (await list.refresh(place, { landing: true })) && ticket === landingTicket && stands();
    } finally {
      if (ticket === landingTicket) listLanding = false;
    }
  }

  /** Read the list afresh under its scope, landing at its newest end. */
  async function refreshFreshList(): Promise<void> {
    const stands = capture();
    if (!stands()) return;
    try {
      // A document opened while the rows were in flight keeps its place,
      // and the list still owes Back this landing.
      if (await refreshWithLanding({ top: 0, follow: true }) && stands() && !readingNow) freshList = false;
    } catch (error) {
      if (stands()) sayLoadFailure(error);
    }
  }

  /** A list read's failure, said once — unless it belongs to a gone credential. */
  function sayLoadFailure(error: unknown): void {
    if (credentialStale(error)) return;
    deps.onStatus?.(error instanceof Error ? error.message : "Could not load the documents.");
  }

  /**
   * The filter row reserves Fetch's measured width (`#3417`). On a phone
   * Fetch stands over that row's right end, and its busy labels are far
   * wider than the word at rest, so a fixed reserve would let a counted
   * run cover the chips it was meant to keep reachable. The stylesheet
   * spends this only in the phone regime; a desk keeps Fetch in the bar.
   * A hidden button measures nothing, so a run that counted in Channel
   * leaves the reserve of the label the reader left: every showing of
   * the list re-measures, and a watcher on the button catches the box a
   * window crossing regimes changes without touching the words.
   */
  function reserveFetchRoom(): void {
    try {
      const width = deps.byId("docs-fetch").getBoundingClientRect?.().width;
      if (typeof width !== "number" || !Number.isFinite(width) || width <= 0) return;
      deps.byId("docs-filter-bar").style?.setProperty("--docs-fetch-width", `${Math.ceil(width)}px`);
    } catch {
      // A host that cannot measure keeps the stylesheet's resting reserve.
    }
  }

  // Every Fetch label re-measures the reserve (`#3417`), counted ones included.
  function setFetchLabel(label: string): void {
    try {
      deps.byId("docs-fetch").textContent = label;
    } catch {
      // A host without the button has no label to stand.
    }
    reserveFetchRoom();
  }

  function setBusy(on: boolean, label?: string): void {
    try {
      (deps.byId("docs-fetch") as HTMLButtonElement).disabled = on;
    } catch {
      // A host without the button keeps the list as it was.
    }
    setFetchLabel(on ? (label ?? "Fetching…") : "Fetch");
  }

  /**
   * The bar's selector for `view` (`#3417`, `#3418`). A view switch always
   * redraws it, because the other view's level may not name this subject
   * at all. A scope whose channel left the server's list falls back to
   * All in the scope itself, and the list standing here follows; a hidden
   * scope is still listed by the server, so it doesn't fall anywhere.
   */
  function syncChannelPicker(view: string): void {
    // After the forget, until the next showing (`#3469` review): the
    // page runs its forgets in one pass and a sync may well follow
    // this view's, so the view itself refuses to write a channel back.
    const stands = capture();
    if (!stands() || forgotten) return;
    redrawChannelPicker();
    if (view !== "docs") return;
    if (applyChannelScope() && stands() && entered && !readingNow && freshList) void refreshFreshList();
  }

  /**
   * A redraw this view didn't ask for (`#3418`): browsing Hidden, leaving
   * it, another device's hide and a channel list all rebuild the options,
   * and none of them changes the scope. Only a channel that really left
   * the server does, through the fallback above, and that's the one case
   * with a list to redraw.
   */
  function channelPickerFilled(view: string): void {
    const stands = capture();
    if (!stands() || forgotten || redrawingPicker || view !== "docs") return;
    if (applyChannelScope() && stands() && entered && !readingNow && freshList) void refreshFreshList();
  }

  // ---- React and the discussion jumps (`#2006`) ---------------------------------------------
  //
  // The open document's mentions, which arrive only with its answer
  // (`#3448`, mu-shadow's three blockers). The list's row carries only
  // its read's channel and can predate the current filter, a reload or a
  // deep link has no list row at all, and an old document sits outside
  // the newest-100 window anyway — so that row contributes the name it
  // drew and nothing else, rather than half the mentions standing as
  // knowledge through a terminal failure. The answer's mentions stay
  // unscoped, because a return can adopt another channel behind an open
  // reader nobody re-reads; the scope at use time filters them. Null
  // means no row has landed, and `currentRowFailed` says none is coming.
  let currentRow: Pick<import("./types.ts").DocumentRow, "mentions"> & {
    title?: string; file_name?: string;
  } | null = null;
  let currentName: { title?: string; file_name?: string } | null = null;
  let currentRowFailed = false;

  /** The name the list drew for `key`, where it drew one. */
  function drawnName(key: string): { title?: string; file_name?: string } | null {
    const row = list.rowFor(key);
    return row === null ? null : { title: row.title, file_name: row.file_name };
  }

  /**
   * `#3448`: the row a document answer carried, the one source of
   * mentions. Its mentions stay unscoped here, with `lastMention` applying
   * `#3417`'s scope at use time. Only the document the chain stands on,
   * while it's standing: a fetch landing after Back to the list
   * repopulates nothing behind a hidden reader.
   */
  function takeDocumentRow(key: string, row: {
    title?: string; file_name?: string;
    mentions: import("./types.ts").DocumentMention[];
  }): void {
    if (!readingNow || chain[chain.length - 1]?.key !== key) return;
    currentRow = row;
    currentRowFailed = false;
    syncJumpTargets();
  }

  /** `#3448`: loading ended in a failure; no row is coming for it. */
  function documentLoadFailed(key: string): void {
    if (!readingNow || chain[chain.length - 1]?.key !== key) return;
    if (currentRow !== null) return;
    currentRowFailed = true;
    syncJumpTargets();
  }

  /** Where no mention stands: this channel under a scope, else anywhere. */
  function noMentionWords(): string {
    return channelScope.scope() === null
      ? "No message has mentioned this document yet"
      : "No message in this channel has mentioned this document yet";
  }

  /** The most recent mention of the open document, or null where none is held. */
  function lastMention(): import("./types.ts").DocumentMention | null {
    const scope = channelScope.scope();
    const mentions = (currentRow?.mentions ?? [])
      .filter((mention) => scope === null || mention.channel_id === scope);
    let best: import("./types.ts").DocumentMention | null = null;
    for (const mention of mentions) {
      if (best === null || (mention.posted_ms ?? -1) >= (best.posted_ms ?? -1)) best = mention;
    }
    return best;
  }

  /** The name a discussion root calls this document: its title, else its file name. */
  function discussionName(): string {
    const doc = reader.current();
    return (currentName?.title || currentName?.file_name || currentRow?.title || currentRow?.file_name || doc?.title || "document").trim() || "document";
  }

  /** The discussion root's exact words (`#2006` policy B). */
  function discussionRootText(): string {
    return `Discussion of document ${discussionName()}`;
  }

  /** A fresh idempotency key for one React post. */
  function reactKey(part: string): string {
    return `doc-react-${part}-${Date.now().toString(36)}-${Math.floor(Math.random() * 1e9).toString(36)}`;
  }

  /** The discussion root's message id in `channel`, or null where none stands (first page only). */
  async function findDiscussionRoot(channel: string): Promise<string | null> {
    const wanted = discussionRootText();
    // `#3469`: the one read on a flagged route that doesn't follow the toggle. Nothing it reads
    // is displayed, and a system thread must never be mistaken for the discussion root — the
    // server keeps discussion roots clear of system traffic anyway, so this asks the same way.
    const answer = await deps.api(
      `/api/v1/channels/${encodeURIComponent(channel)}/page?limit=100`,
      { applySystemToggle: false }) as {
        messages?: Array<{ id?: unknown; content?: unknown; text?: unknown; thread_id?: unknown }> } | null;
    for (const message of answer?.messages ?? []) {
      const words = typeof message.content === "string" ? message.content
        : typeof message.text === "string" ? message.text : "";
      if (words.trim() !== wanted) continue;
      if (message.thread_id !== null && message.thread_id !== undefined && String(message.thread_id) !== String(message.id)) continue;
      return typeof message.id === "string" ? message.id : String(message.id ?? "") || null;
    }
    return null;
  }

  /** Post as the owner through the one reply route. */
  async function postReply(channel: string, body: Record<string, unknown>): Promise<{ posted?: { id?: unknown } } | null> {
    return await deps.api(`/api/v1/channels/${encodeURIComponent(channel)}/reply`, {
      method: "POST", body,
    }) as { posted?: { id?: unknown } } | null;
  }

  /** React pressed on the open document's read: open its reply, resolved at Send. */
  /**
   * `#2006`: React on the open document's read. `#2864 vibe-talk-react-keeps-reading`: null where the reply
   * opened, else why not, which React says in the error panel (the status line takes itself away), the
   * read left playing.
   */
  function reactToDocument(react: { key: string; block: number; text: string; box: { top: number; bottom: number; left: number; right: number } | null }): string | null {
    const mention = lastMention();
    if (mention === null) {
      if (currentRowFailed) return "React has nowhere to post: this document's mentions couldn't be read.";
      if (currentRow === null) return "React has nowhere to post yet: this document is still loading.";
      return `React has nowhere to post: ${noMentionWords()[0]!.toLowerCase()}${noMentionWords().slice(1)}.`;
    }
    const policy = deps.reactPolicy();
    const name = discussionName();
    const context = policy === "discussion"
      ? `Replying in 'Discussion of document ${name}' — will start 'Discussion of document ${name}' in the channel that last mentioned it if it is not there yet`
      : `Replying in the thread of the last mention of this document${mention.author ? `, by ${mention.author}` : ""}`;
    const asked = epoch;
    const stands = capture();
    if (!stands()) return "React has nowhere to post yet: this document is still loading.";
    deps.openDocumentReply(react.text, react.box, context, async (text) => {
      // The composer owns this closure (`#3469` review), so the forget
      // can't take it back: it checks for itself, before every post,
      // rather than posting a forgotten document's mention under
      // whatever credential came next.
      const standing = (): void => { if (asked !== epoch || !stands()) throw credentialStaleError(); };
      standing();
      if (policy === "discussion") {
        let root = await findDiscussionRoot(mention.channel_id);
        standing();
        if (root === null) {
          const rootText = discussionRootText();
          let hash = 0;
          for (const ch of react.key) hash = (hash * 31 + ch.charCodeAt(0)) | 0;
          await postReply(mention.channel_id, {
            text: rootText, idempotency_key: `doc-discussion-${(hash >>> 0).toString(36)}`,
          });
          standing();
          root = await findDiscussionRoot(mention.channel_id);
          standing();
          if (root === null) throw new Error("The discussion could not be started; try again.");
        }
        await postReply(mention.channel_id, {
          text, reply_to: root, thread_id: root, idempotency_key: reactKey("reply"),
        });
        return;
      }
      await postReply(mention.channel_id, {
        text,
        reply_to: mention.message_id,
        thread_id: mention.thread_id ?? mention.message_id,
        idempotency_key: reactKey("reply"),
      });
    }, mention.channel_id);
    return null;
  }

  /**
   * `#3448 reader-bar-view-buttons`: whether each jump has somewhere to
   * go, said on the button before it's pressed. A discussion root is
   * only known once it's looked for, so Discussion stands live while a
   * mention exists and explains a missing root on the press; with no
   * mention at all, neither jump pretends. The tooltip says why, and a
   * press still answers in the panel rather than doing nothing.
   */
  function syncJumpTargets(): void {
    // A row that hasn't landed proves nothing, so the jumps stand as
    // drawn until it does; only a known row can say there's no mention.
    const unavailable = currentRowFailed || (currentRow !== null && lastMention() === null);
    const why = noMentionWords();
    const words: Record<string, { title: string; tip: string }> = currentRowFailed
      ? {
        "doc-jump-mention": { title: "Last mention: this document's mentions couldn't be read", tip: "Mentions couldn't be read" },
        "doc-jump-discussion": { title: "Discussion: this document's mentions couldn't be read", tip: "Mentions couldn't be read" },
      }
      : unavailable
      ? {
        "doc-jump-mention": { title: `Last mention: ${why[0]!.toLowerCase()}${why.slice(1)}`,
          tip: channelScope.scope() === null ? "No mention yet" : "No mention in this channel" },
        "doc-jump-discussion": { title: `Discussion: ${why[0]!.toLowerCase()}${why.slice(1)}`,
          tip: channelScope.scope() === null ? "No mention yet" : "No mention in this channel" },
      }
      : {
        "doc-jump-mention": { title: "Jump to last mention: go to the message that mentioned this document last", tip: "Jump to last mention" },
        "doc-jump-discussion": { title: "Jump to discussion: go to this document's discussion", tip: "Jump to discussion" },
      };
    for (const [id, said] of Object.entries(words)) {
      try {
        const button = deps.byId(id);
        button.title = said.title;
        // The focus tip too, or a keyboard reader is offered a jump
        // the button itself says has nowhere to go.
        button.setAttribute("data-tip", said.tip);
        if (unavailable) button.setAttribute("aria-disabled", "true");
        else button.removeAttribute("aria-disabled");
      } catch {
        // A host without the jump buttons keeps the reader as it was.
      }
    }
  }

  /** Jump to last mention: the mentioning message, through the page's jump. */
  function jumpToLastMention(): void {
    const mention = lastMention();
    if (mention === null) {
      deps.onError?.(currentRowFailed ? "This document's mentions couldn't be read, so there's no mention to jump to." : currentRow === null ? "This document is still loading, so its mentions aren't known yet." : `${noMentionWords()}, so there's no mention to jump to.`);
      return;
    }
    deps.onJumpToMention?.(mention);
  }

  /** Jump to discussion: policy B's root, or under A the mention's thread. */
  async function jumpToDiscussion(): Promise<void> {
    const mention = lastMention();
    if (mention === null) {
      deps.onError?.(currentRowFailed ? "This document's mentions couldn't be read, so it has no discussion to jump to." : currentRow === null ? "This document is still loading, so its mentions aren't known yet." : `${noMentionWords()}, so it has no discussion to jump to.`);
      return;
    }
    const stands = capture();
    if (!stands()) return;
    if (deps.reactPolicy() === "discussion") {
      const asked = epoch;
      let root: string | null;
      try {
        root = await findDiscussionRoot(mention.channel_id);
      } catch (error) {
        // A lookup the forget left behind jumps nowhere and says
        // nothing (`#3469` review); it had no catch at all, so a stale
        // answer stood as an unhandled rejection naming the channel.
        if (credentialStale(error) || asked !== epoch || !stands()) return;
        throw error;
      }
      if (asked !== epoch || !stands()) return;
      if (root === null) {
        deps.onError?.("No discussion of this document yet. The last mention is where it was talked about.", {
          actionLabel: "Jump to last mention",
          onAction: () => { deps.onJumpToMention?.(mention); },
        });
        return;
      }
      deps.onJumpToMention?.({
        channel_id: mention.channel_id, message_id: root, thread_id: root,
        posted_ms: null, author: "", label: null,
      });
      return;
    }
    deps.onJumpToMention?.(mention);
  }

  /** The mentioning messages of `row`: straight to one, a choice for several. */
  function showMentions(row: import("./types.ts").DocumentRow): void {
    const mentions = row.mentions ?? [];
    if (mentions.length === 1) {
      deps.onJumpToMention?.(mentions[0]!);
      return;
    }
    if (mentions.length === 0) return;
    const panel = deps.byId("docs-mentions");
    panel.replaceChildren();
    for (const mention of mentions) {
      const item = document.createElement("button");
      item.setAttribute("type", "button");
      item.className = "doc-mention-item";
      const when = mention.posted_ms !== null ? new Date(mention.posted_ms).toLocaleString() : "";
      const snippet = (mention.label ?? "").replace(/\s+/g, " ").slice(0, 80);
      item.textContent = `${mention.author} · ${when}${snippet ? ` — ${snippet}` : ""}`;
      item.addEventListener("click", () => {
        panel.hidden = true;
        deps.onJumpToMention?.(mention);
      });
      panel.appendChild(item);
    }
    panel.hidden = false;
  }

  /** `#1545`: the hamburger's Show hidden belongs to the list alone. */
  function syncShowHiddenOffer(): void {
    try {
      deps.byId("docs-show-hidden").hidden = readingNow;
    } catch {
      // A host without the hamburger item keeps the list as it was.
    }
  }

  /** To the list, the chain forgotten: a view switch here, never a Back step. */
  function toList(redraw = true): void {
    const wasReading = readingNow;
    readingNow = false;
    // Meeting the list is what spends the first visit (`#3417`): a reader
    // who arrived through a document link meets the scope here, on All.
    channelScope.enter();
    syncShowHiddenOffer();
    chain = [];
    if (wasReading) deps.onLevelChange?.();
    reader.close();
    currentRow = null;
    currentName = null;
    currentRowFailed = false;
    // `#3448`: the jumps' visibility is the control pane's draw, which
    // the level change above has already run with no reader standing.
    deps.byId("docs-reader").hidden = true;
    deps.byId("docs-list-view").hidden = false;
    markDocs("list");
    deps.byId("docs-fetch").hidden = false;
    try {
      deps.byId("docs-filter-bar").hidden = false;
      deps.byId("docs-starred-toggle").hidden = false;
      deps.byId("docs-downloaded-toggle").hidden = false;
    } catch {
      // A host without the fixed bar keeps the list as it was.
    }
    try {
      deps.byId("bar-pack").appendChild(deps.byId("audio-source"));
    } catch {
      // A host without the bar pack keeps the toggle where it is.
    }
    reserveFetchRoom();
    // Back from a fetch: the rows redraw with their fetched state, landing
    // where the list was left (`#1264`), applied by the refresh after its
    // rows render however late they arrive; the anchor recorded when the
    // document opened then puts the top card exactly back (`#2005`), where
    // it can be measured. The landing window is guarded: scrolls while the
    // rows are in flight are the transition, not the list, and must not
    // overwrite the anchor being landed on.
    if (redraw && freshList) {
      // The scope changed while the document was open (`#3417`): the
      // reader kept its place, and the list behind it starts at the new
      // channel's newest end rather than another channel's anchor.
      void refreshFreshList();
    } else if (redraw) {
      const place = listAnchor;
      const stands = capture();
      if (!stands()) return;
      void refreshWithLanding(takeListPlace())
        .then((painted) => {
          if (painted && stands() && !readingNow) list.restorePlace(place);
        })
        .catch(() => undefined);
    }
  }

  /**
   * One step back: the previous document, reopened at its scroller place, or
   * the list at the chain's start. This is what the history closing one
   * `document` level does, so gesture and button walk the same chain.
   */
  function back(): void {
    if (readingNow && reader.closeOutline()) return;
    if (!readingNow || chain.length <= 1) {
      toList();
      return;
    }
    chain.pop();
    const previous = chain[chain.length - 1] as { key: string; scrollTop: number; anchor: ReaderAnchor | null };
    // `#3448`: the earlier document's own row, not the one being left —
    // its mentions are what React and the jumps act on.
    currentRow = null;
    currentName = drawnName(previous.key);
    currentRowFailed = false;
    syncJumpTargets();
    // The depth changed before the reopen lands, so its entry syncs at once.
    deps.onLevelChange?.();
    // Stop the reading of the document being left, as reaching the list does.
    reader.close();
    const stands = capture();
    if (!stands()) return;
    void (async () => {
      try {
        await reader.open(previous.key);
      } catch {
        // The reader already said what happened; stay on the reader so Back works.
      }
      if (stands() && readingNow && chain[chain.length - 1] === previous) restoreReaderPlace(previous);
    })();
  }

  async function openDocument(key: string, highlightTerms?: readonly string[]): Promise<void> {
    const stands = capture();
    if (!stands()) return;
    const asked = epoch;
    const current = readingNow ? chain[chain.length - 1] : undefined;
    // A new chain entry is a first open of that document in this chain
    // (`#1264`): it lands at the document's top once drawn. Reopening the
    // document already open is not a first open and keeps its place.
    const firstOpen = !current || current.key !== key;
    if (current) {
      // The place a Back to this document returns to.
      captureReaderPlace();
      // Reopening the document already open adds no step of its own.
      if (current.key !== key) chain.push({ key, scrollTop: 0, anchor: null });
    } else {
      // Opening from the list records the list's place for the return
      // (`#1264`, anchored by `#2005`), before the shared scroller becomes
      // the reader's.
      captureListPlace();
      chain = [{ key, scrollTop: 0, anchor: null }];
    }
    currentRow = null;
    currentName = drawnName(key);
    currentRowFailed = false;
    deps.byId("docs-list-view").hidden = true;
    deps.byId("docs-reader").hidden = false;
    markDocs("reader");
    // The reader's jumps stand with it (`#2006`), drawn by the control
    // pane on the level change below (`#3448`); whether they have
    // somewhere to go is this view's to say.
    syncJumpTargets();
    // Fetch is the list's button and Outline the reader's (`#1544`): never both.
    deps.byId("docs-fetch").hidden = true;
    try {
      deps.byId("docs-filter-bar").hidden = true;
      deps.byId("docs-starred-toggle").hidden = true;
      deps.byId("docs-downloaded-toggle").hidden = true;
    } catch {
      // A host without the fixed bar keeps the list as it was.
    }
    // The audio toggle joins the reader's controls while a document is open
    // (`#1544`); the bar takes it back for the list (in toList, below).
    try {
      deps.byId("control-pane").insertBefore(deps.byId("audio-source"), deps.byId("read-speed"));
    } catch {
      // A host without the reader row keeps the bar's own toggle.
    }
    readingNow = true;
    syncShowHiddenOffer();
    deps.onLevelChange?.();
    let opened = false;
    try {
      await reader.open(key, highlightTerms);
      opened = true;
    } catch {
      // The reader already said what happened; stay on the reader so Back works.
    }
    // Land a first open at the top after the content renders, however late
    // it was fetched (`#1264`), through the view's existing restore surface.
    // A `#fragment` open scrolls on to its heading after this (the reader's
    // click path awaits this open first), and Back to a previous document
    // restores its own saved place the same way.
    // A search open lands at its match instead (`#1266 documents-search`).
    // A forget during the open leaves no document to land, and the
    // scroller belongs to whatever stands now.
    if (opened && asked === epoch && stands() && firstOpen && highlightTerms === undefined) restoreScrollTop(0);
  }

  function wire(): void {
    if (wired) return;
    wired = true;
    // Keep the view state's places current while Documents is up (`#2005`):
    // a switch away hands the shared scroller to another view, so both
    // anchors must already stand recorded when it happens — every scroll
    // refreshes them. Synchronously, asking for no frame of its own: the
    // page's energy profile allows a burst of scrolls one frame in total
    // (`#226`), and a second requester would spend it.
    try {
      listening.listen(deps.byId("scroll-area"), "scroll", () => {
        try {
          if (deps.byId("pane-docs").hidden) return;
        } catch {
          return;
        }
        if (readingNow) captureReaderPlace();
        else captureListPlace();
      });
    } catch {
      // A host without the scroller keeps the places taken at each open.
    }

    // The reader's jumps (`#2006`), where the host drew them.
    try {
      listening.listen(deps.byId("doc-jump-mention"), "click", () => jumpToLastMention());
      listening.listen(deps.byId("doc-jump-discussion"), "click", () => { void jumpToDiscussion(); });
    } catch {
      // A host without the jump buttons keeps the view as it was.
    }
    const button = deps.byId("docs-fetch") as HTMLButtonElement;
    // Fetch has a fixed box at a desk and its label's on a phone, so a
    // window crossing regimes during a counted run changes the width
    // with no label and no showing to see it (`#3417`). The reserve
    // can't feed back into this box: the bar spends it as padding, and
    // the button stands at the row's right edge either way.
    try {
      if (typeof ResizeObserver === "function") {
        fetchWatcher = new ResizeObserver(() => reserveFetchRoom());
        fetchWatcher.observe(button);
      }
    } catch {
      fetchWatcher = null;
    }
    const menu = deps.byId("docs-fetch-menu");
    const since = deps.byId("docs-since");
    // One run owns the button (`#3469` review). A run the forget left
    // behind settles with the stale mark and says nothing; where a
    // newer run has taken the button since, the old one's progress,
    // outcome and `finally` mustn't touch it either.
    const report = (run: Promise<unknown>, done: (value: never) => string): void => {
      const stands = capture();
      const mine = ++fetchRun;
      setBusy(true);
      run.then(
        (value) => { if (mine === fetchRun && stands()) deps.onStatus?.(done(value as never)); },
        (error: unknown) => {
          if (mine === fetchRun && !credentialStale(error)) {
            deps.onStatus?.(error instanceof Error ? error.message : String(error));
          }
        },
      ).finally(() => { if (mine === fetchRun) setBusy(false); });
    };
    // A counted fetch (`#1307 doc-fetch-visible-viewport`): the button reads
    // "Fetching done/total" as each document lands, then returns to "Fetch".
    const reportFetching = (
      run: (progress: (done: number, total: number) => unknown) => Promise<number>,
    ): void => {
      const stands = capture();
      if (!stands()) return;
      const mine = ++fetchRun;
      setBusy(true);
      run((doneCount, total) => {
        if (mine === fetchRun && stands() && total > 0) setFetchLabel(`Fetching ${doneCount}/${total}`);
      }).then(
        (n) => { if (mine === fetchRun && stands()) deps.onStatus?.(`Fetched ${n} document${n === 1 ? "" : "s"}.`); },
        (error: unknown) => {
          if (mine === fetchRun && !credentialStale(error)) {
            deps.onStatus?.(error instanceof Error ? error.message : String(error));
          }
        },
      ).finally(() => { if (mine === fetchRun) setBusy(false); });
    };
    // The bottom bar's Starred toggle (`#1909`, beside the hamburger since
    // `#2001`): the list owns the state; its render syncs this button's
    // pressed dress through the callback.
    try {
      const starredToggle = deps.byId("docs-starred-toggle");
      starredToggle.setAttribute("aria-pressed", String(list.starredOnly()));
      starredToggle.textContent = list.starredOnly() ? "★" : "☆";
      listening.listen(starredToggle, "click", () => {
        list.setStarredOnly(!list.starredOnly());
      });
    } catch {
      // A host without the bar toggle keeps the filter as it was.
    }
    // The Downloaded toggle (`#2001`), left of the star: the row's download
    // glyph, filtering to fetched documents only.
    try {
      const downloadedToggle = deps.byId("docs-downloaded-toggle");
      downloadedToggle.setAttribute("aria-pressed", String(list.downloadedOnly()));
      listening.listen(downloadedToggle, "click", () => {
        list.setDownloadedOnly(!list.downloadedOnly());
      });
    } catch {
      // A host without the bar toggle keeps the filter as it was.
    }
    listening.listen(button, "click", () => {
      const open = menu.hidden;
      menu.hidden = !open;
      if (open) centrePopupOver(menu, button);
      button.setAttribute("aria-expanded", String(open));
      // A Fetch press puts the since prompt away, fetching nothing (`#1308`).
      since.hidden = true;
    });
    for (const item of ["docs-fetch-visible", "docs-fetch-since", "docs-fetch-refresh", "docs-fetch-clear"].map(
      (id) => deps.byId(id),
    )) {
      listening.listen(item, "click", () => {
        const act = item.getAttribute("data-act");
        if (act !== "clear") {
          menu.hidden = true;
          button.setAttribute("aria-expanded", "false");
          clearArmed = false;
        }
        if (act === "visible") reportFetching((progress) => list.fetchVisible(progress));
        else if (act === "since") {
          // Ask since when where the owner is looking (`#1308`): the prompt
          // card hangs above the bar, and its first field takes the focus
          // (its value selected, ready to overtype).
          since.hidden = false;
          centrePopupOver(since, button);
          try {
            const days = deps.byId("docs-since-days") as HTMLInputElement;
            days.focus();
            if (typeof days.select === "function") days.select();
          } catch {
            // A host whose field cannot take the focus still shows the prompt.
          }
        }
        else if (act === "refresh") {
          // The button names what the count counts (`#1309`); the list says
          // the full scope in a status sentence as the run starts.
          const stands = capture();
          if (!stands()) return;
          const mine = ++fetchRun;
          setBusy(true, "Checking fetched…");
          list
            .refreshFetched((doneCount, total) => {
              if (mine === fetchRun && stands() && total > 0) setFetchLabel(`Checking ${doneCount}/${total} fetched…`);
            })
            .then(
              ({ updated, current, skipped }) => {
                if (mine !== fetchRun || !stands()) return;
                deps.onStatus?.(
                  skipped > 0 && updated === 0 && current === 0
                    ? `All ${skipped} fetched document${skipped === 1 ? " was" : "s were"} checked just now.`
                    : skipped > 0
                      ? `${updated} updated, ${current} current, ${skipped} checked just now.`
                      : `${updated} updated, ${current} current.`,
                );
              },
              (error: unknown) => {
                if (mine === fetchRun && !credentialStale(error)) {
                  deps.onStatus?.(error instanceof Error ? error.message : String(error));
                }
              },
            )
            .finally(() => { if (mine === fetchRun) setBusy(false); });
        } else if (act === "clear") {
          if (!clearArmed) {
            clearArmed = true;
            item.textContent = "Delete every cached document?";
            return;
          }
          clearArmed = false;
          item.textContent = "Clear cached documents";
          menu.hidden = true;
          button.setAttribute("aria-expanded", "false");
          report(list.clearCached(), (n) => `Deleted ${n} cached document${n === 1 ? "" : "s"}.`);
        }
      });
    }
    // The hamburger's "Show hidden" (`#1265`): an item in #action-menu, drawn
    // only in this view by the bar, toggling the list's dimmed hidden cards.
    try {
      const showHiddenItem = deps.byId("docs-show-hidden");
      const drawShowHidden = (): void => {
        const on = list.showHidden();
        showHiddenItem.setAttribute("aria-pressed", String(on));
        const label = deps.byId("docs-show-hidden-label");
        if (label) label.textContent = on ? "Hide hidden" : "Show hidden";
      };
      drawShowHidden();
      listening.listen(showHiddenItem, "click", () => {
        list.setShowHidden(!list.showHidden());
        drawShowHidden();
        deps.closeActionMenu?.();
      });
    } catch {
      // A host without the hamburger item keeps the list as it was.
    }
    // Cancel puts the prompt away and fetches nothing (`#1308`).
    listening.listen(deps.byId("docs-since-cancel"), "click", () => {
      since.hidden = true;
    });
    listening.listen(deps.byId("docs-since-go"), "click", () => {
      const days = Number((deps.byId("docs-since-days") as HTMLInputElement).value) || 0;
      const hours = Number((deps.byId("docs-since-hours") as HTMLInputElement).value) || 0;
      since.hidden = true;
      reportFetching((progress) =>
        list.fetchSince(Date.now() - ((days * 24 + hours) * 3_600_000), progress));
    });
  }

  return {
    async show(key?: string, from?: string): Promise<void> {
      const stands = capture();
      if (!stands()) return;
      // A showing is what starts the view again after a forget.
      forgotten = false;
      wire();
      // The scope before any read (`#3417`), and the selector pointed at
      // it in the same task as the pane switch, so the control doesn't
      // paint the channel being read over Documents first.
      channelScope.enter(from, !key && !readingNow);
      redrawChannelPicker();
      applyChannelScope();
      // Applying the scope can search the new channel at once, and
      // that capture can forget nested here (`#3469`).
      if (!stands() || forgotten) return;
      // While the view stays open, keep it current (a minute's re-check).
      if (liveTimer === 0) {
        const tick = (): void => {
          // Starting the refresh doesn't look like a request, but its
          // read captures synchronously, so a tick that's first to
          // notice a swap runs the whole forget nested in itself —
          // minute poll stopped included — and then used to put a
          // fresh timer straight back (`#3469`). Where recovery keeps
          // failing, that timer read the list under an unproved
          // replacement every minute. The tick asks its own capture
          // and the epoch behind the start, and arms nothing then;
          // the next showing arms it again, as the forget says.
          const tickStands = capture();
          if (!tickStands() || forgotten) { liveTimer = 0; return; }
          const asked = epoch;
          if (!deps.byId("pane-docs").hidden) void list.refresh().catch(() => undefined);
          if (!tickStands() || asked !== epoch || forgotten) { liveTimer = 0; return; }
          liveTimer = setTimeout(tick, 60_000) as unknown as number;
        };
        liveTimer = setTimeout(tick, 60_000) as unknown as number;
      }
      if (key) {
        entered = true;
        await openDocument(key);
        return;
      }
      if (!entered) {
        // The first entry ever is FRESH (`#2002` split: fresh lands at the
        // bottom, a return restores): the list as it first stands, however
        // the reader was last left in a prior page life — none stands here.
        entered = true;
        toList(false);
        try {
          if (await refreshWithLanding(takeListPlace()) && stands() && !readingNow) freshList = false;
        } catch (error) {
          sayLoadFailure(error);
        }
        return;
      }
      // A RETURN (`#2005 vibe-talk-documents-keep-place`): exactly the prior
      // screen. An open document was never closed — its content, outline and
      // chain stand — so only its chrome and its place are put back; the
      // list behind it is not redrawn under it. With no document open, the
      // list refreshes and lands where it was left: the recorded place
      // first (as Back lands), refined by its anchor card.
      if (readingNow) {
        deps.byId("docs-list-view").hidden = true;
        deps.byId("docs-reader").hidden = false;
        markDocs("reader");
        deps.byId("docs-fetch").hidden = true;
        try {
          deps.byId("docs-filter-bar").hidden = true;
          deps.byId("docs-starred-toggle").hidden = true;
        } catch {
          // A host without the fixed bar keeps the reader as it was.
        }
        try {
          deps.byId("control-pane").insertBefore(deps.byId("audio-source"), deps.byId("read-speed"));
        } catch {
          // A host without the reader row keeps the bar's own toggle.
        }
        syncShowHiddenOffer();
        const topEntry = chain[chain.length - 1];
        if (topEntry) restoreReaderPlace(topEntry);
        return;
      }
      // Navigation has Fetch back on screen by now (`#3417`), and a run
      // that counted or finished while the reader was away couldn't be
      // measured there. Both list showings take the reserve afresh, as
      // Back and the first entry already did through `toList`.
      reserveFetchRoom();
      if (freshList) {
        // A switch that changed the channel isn't a return to the prior
        // screen (`#3417`): the new channel's list, at its newest end.
        await refreshFreshList();
        return;
      }
      const place = listAnchor;
      let painted = false;
      try {
        painted = await refreshWithLanding(takeListPlace());
      } catch (error) {
        sayLoadFailure(error);
      }
      if (painted && stands()) list.restorePlace(place);
    },
    channelScope: () => channelScope.scope(),
    chooseChannelScope(value: string): void {
      const stands = capture();
      if (!stands()) return;
      forgotten = false;
      wire();
      if (!channelScope.choose(value)) {
        redrawChannelPicker();
        return;
      }
      // The level follows the new scope at once. All picked from the
      // submenu lands on the main level, and a scope the keys stepped to
      // isn't left standing in a level no blur is coming to settle.
      redrawChannelPicker();
      applyChannelScope();
      if (!stands() || forgotten) return;
      // An open document keeps its place (R12): the list behind it owes
      // a fresh landing at Back, and nothing scrolls the reader now.
      if (entered && !readingNow) void refreshFreshList();
    },
    syncChannelPicker,
    channelPickerFilled,
    showList: back,
    back,
    depth: () => (readingNow ? Math.max(1, chain.length) : 0),
    reading: () => readingNow,
    readAloud(): void {
      if (readingNow) reader.readAloud();
    },
    current(): OpenDocument | null {
      return readingNow ? reader.current() : null;
    },
    documentNotice(): string | null {
      const doc = readingNow ? reader.current() : null;
      return doc === null ? null : openDocumentNotice(doc);
    },
    outlineOpen: () => (readingNow ? reader.outlineOpen() : false),
    toggleOutline(): void {
      if (readingNow) reader.toggleOutline();
    },
    closeOutline: (): boolean => (readingNow ? reader.closeOutline() : false),
    showHidden: () => list.showHidden(),
    setShowHidden(on: boolean): void {
      wire();
      list.setShowHidden(on);
      try {
        const item = deps.byId("docs-show-hidden");
        item.setAttribute("aria-pressed", String(on));
        const label = deps.byId("docs-show-hidden-label");
        if (label) label.textContent = on ? "Hide hidden" : "Show hidden";
      } catch {
        // No hamburger item in this host.
      }
    },
    reloadDocStates(): void {
      // Synced stars landing after the forget stay where they were
      // kept; redrawing for them would stand an empty list nobody asked for.
      if (forgotten) return;
      list.reloadStates();
      if (readingNow) {
        reader.refreshStar();
        reader.refreshBookmark();
      }
    },
    takeDocumentEvent(event: unknown): void {
      reader.takeDocumentEvent(event);
      list.takeDocumentEvent(event);
    },
    forget(): void {
      // The view's own guards move before the owners' (`#3469` review),
      // so a waiter one of them settles below already finds its landing
      // and its Fetch run gone. The minute poll is stopped rather than
      // left to notice: it reschedules itself forever once armed, and
      // the next showing arms it again.
      epoch += 1;
      forgotten = true;
      landingTicket += 1;
      fetchRun += 1;
      clearArmed = false;
      if (liveTimer !== 0) clearTimeout(liveTimer);
      liveTimer = 0;
      const wasReading = readingNow;
      readingNow = false;
      chain = [];
      listPlace = null;
      listAnchor = null;
      entered = false;
      listLanding = false;
      freshList = false;
      currentRow = null;
      currentName = null;
      currentRowFailed = false;
      reader.forget();
      list.forget();
      search.forget();
      channelScope.forget();
      // The chrome stands on the list, but not through `toList()`:
      // that would enter the channel scope just removed and read the
      // list again, and its reader close keeps the document for a
      // reopen. Nothing here asks the server anything.
      syncShowHiddenOffer();
      const el = (id: string): HTMLElement | null => {
        try {
          return deps.byId(id) ?? null;
        } catch {
          return null;
        }
      };
      const readerPane = el("docs-reader");
      if (readerPane !== null) readerPane.hidden = true;
      const listView = el("docs-list-view");
      if (listView !== null) listView.hidden = false;
      markDocs("list");
      // Only where Documents is the pane standing: a first sign-in forgets an
      // empty credential too, and Fetch has no business on the call's bar.
      const pane = el("pane-docs");
      if (pane !== null && !pane.hidden) {
        for (const id of ["docs-fetch", "docs-filter-bar", "docs-starred-toggle", "docs-downloaded-toggle"]) {
          const found = el(id);
          if (found !== null) found.hidden = false;
        }
      }
      // The mentions picker carries authors and snippets in its buttons,
      // so it empties as well as closing; the Fetch menu and the since
      // prompt only close, their words being the page's and the reader's.
      const mentions = el("docs-mentions");
      if (mentions !== null) {
        mentions.replaceChildren();
        mentions.hidden = true;
      }
      for (const id of ["docs-fetch-menu", "docs-since"]) {
        const found = el(id);
        if (found !== null) found.hidden = true;
      }
      const clear = el("docs-fetch-clear");
      if (clear !== null) clear.textContent = "Clear cached documents";
      const button = el("docs-fetch");
      if (button !== null) button.setAttribute("aria-expanded", "false");
      setBusy(false);
      syncJumpTargets();
      try {
        deps.byId("bar-pack").appendChild(deps.byId("audio-source"));
      } catch {
        // A host without the bar pack keeps the toggle where it is.
      }
      if (wasReading) deps.onLevelChange?.();
    },
    unmount(): void {
      if (liveTimer !== 0) clearTimeout(liveTimer);
      liveTimer = 0;
      fetchWatcher?.disconnect();
      fetchWatcher = null;
      wired = false;
      listening.unmount();
      list.unmount();
      search.unmount();
      reader.unmount();
    },
  };
}
