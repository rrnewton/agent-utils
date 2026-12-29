// The Documents list (`#1022 documents-view-client`, batch A): one bordered card
// per document the fold knows, forward chronological like the message views
// (`#1079 documents-chronological`) — oldest at the top, newest at the bottom,
// opening at the bottom. Older documents page in upward; a drag up parked at
// the bottom refreshes, the message views' gesture. Unfetched cards are
// dimmed; fetched ones are full saturation, with when they were fetched said
// quietly. A card names the document only: its real title once fetched, its
// file name before that. The kind label is the small link out to the source.
// All words from the server are untrusted, so every visible string goes
// through `textContent`.

import { createListening } from "../dom/index.ts";
import { createDocStatesStore, docStateOf } from "./docstate.ts";
import type { DocStatesStore } from "./docstate.ts";
import type { DocumentRow, DocumentsListAnswer } from "./types.ts";
import { listAnchorDelta, listAnchorOf } from "./viewstate.ts";
import { credentialStale, credentialStaleError, documentLoadFailure } from "./loadfailure.ts";
import type { ListAnchor } from "./viewstate.ts";

export interface DocumentsListDependencies {
  api(path: string, options?: { method?: string; body?: unknown }): Promise<unknown>;
  captureCredential?(): () => boolean;
  byId(id: string): HTMLElement;
  /** Move the shared scroller by a measured delta, put it at a measured position, or take it to its foot, through the scroll owner (`#1251 scroll-single-owner`). */
  nudge(scroller: HTMLElement, delta: number): void;
  toPosition(scroller: HTMLElement, top: number): void;
  toFoot(scroller: HTMLElement): void;
  onOpen(key: string): unknown;
  onMentions?(row: DocumentRow): unknown;
  onStatus?(text: string): unknown;
  /** Per-document starred/hidden state (`#1265 documents-star-hide`); memory alone without one. */
  docStates?: DocStatesStore;
  /** The bottom bar's Starred toggle (`#1909`): told whenever the starred-only state changes, so its pressed dress follows. */
  onStarredOnlyChange?(on: boolean): unknown;
  /** The bottom bar's Downloaded toggle (`#2001`): told whenever the downloaded-only state changes, so its pressed dress follows. */
  onDownloadedOnlyChange?(on: boolean): unknown;
}

/** A list place a return lands on (`#1264 documents-scroll-landings`). */
export interface DocumentsListPlace {
  top: number;
  follow: boolean;
}

/** The Documents list's commands. */
export interface DocumentsList {
  /**
   * Redraw from the server, in the list's one refresh stream (`#3417`).
   * With `place`, land there after the rows render (the bottom where
   * `follow`, else exactly `top`); without it, keep the scroller's
   * current place by the same rule. A landing — a named place, or
   * `landing` where the place itself is nothing recorded — supersedes
   * whatever stands, as a scope change does. Every bare ask (the minute
   * tick, a document event, a pull, a fetch follow-up) instead joins
   * one owed re-read behind the read standing, so each read paints
   * before the next one starts and a batch can't starve the reader.
   * Says whether this ask's read is the one that painted: a superseded
   * read answers false whether it landed late or threw, and its caller
   * mustn't apply a landing, clear a flag, or report an error on the
   * strength of an answer that painted nothing.
   */
  refresh(place?: DocumentsListPlace, options?: { landing?: boolean }): Promise<boolean>;
  /** Fetch the unfetched rows whose cards are on screen, newest first; how many arrived. */
  fetchVisible(progress?: (done: number, total: number) => unknown): Promise<number>;
  /** Fetch unfetched rows last mentioned at or after `cutoffMs`. */
  fetchSince(cutoffMs: number, progress?: (done: number, total: number) => unknown): Promise<number>;
  /** Start the most recent unfetched documents' sequential batch behind the answer (`#2852`), redraw its fetching rows, and say how many attempts stand; completions land by document event. */
  fetchRecent(): Promise<number>;
  /** A document flight ended on the live stream (`#2852`): its row re-reads where the list is up. */
  takeDocumentEvent(event: unknown): void;
  /** Check fetched rows for newer versions, updating them; progress as each check completes. Just-checked rows are skipped and counted. */
  refreshFetched(progress?: (done: number, total: number) => unknown): Promise<{ updated: number; current: number; skipped: number }>;
  /** Drop every cached copy and redraw; how many were held. */
  clearCached(): Promise<number>;
  /** Whether hidden documents are being shown (dimmed, with Unhide). */
  showHidden(): boolean;
  /** Show or stop showing hidden documents; the hamburger's toggle (`#1265`). */
  setShowHidden(on: boolean): void;
  /** Star or unstar one document, as its card's and the reader's star do. */
  setStarred(key: string, on: boolean): void;
  /** Whether one document is starred. */
  isStarred(key: string): boolean;
  /** Hide one document, offering Undo as a swipe does; unhide with `undoHide`. */
  hide(key: string): void;
  /** Take back the hide the Undo chip currently offers; say whether it did. */
  undoHide(): boolean;
  /** State from another device landed: reread it and redraw. */
  reloadStates(): void;
  /** Whether only starred documents are showing (the bottom bar's star toggle, `#1909`). */
  starredOnly(): boolean;
  /** Show only starred documents, or all, composed with the current bucket. */
  setStarredOnly(on: boolean): void;
  /** Whether only downloaded (fetched) documents are showing (the bottom bar's download toggle, `#2001`). */
  downloadedOnly(): boolean;
  /** Show only downloaded documents, or all, composed with the bucket and Starred. */
  setDownloadedOnly(on: boolean): void;
  /**
   * Scope the list to one channel's documents, or to every channel where
   * `channel` is null (`#3417 docs-channel-filter`). The scope goes to the
   * server on every list read, so paging and the total are the channel's
   * own; changing it ends any read still in flight for the old scope.
   * Says whether the scope changed. The caller refreshes where it wants
   * the new scope drawn now.
   */
  setChannelFilter(channel: string | null): boolean;
  /** The channel the list is scoped to, or null for every channel. */
  channelFilter(): string | null;
  /** Narrow the list to documents whose name matches `text`, locally (`#1767`); blank shows all. */
  setNameFilter(text: string): void;
  /** The current local name filter's text. */
  nameFilter(): string;
  /**
   * The list's place for the view state (`#2005 vibe-talk-documents-keep-place`):
   * the top card, every card's offset, and whether parked at the bottom; null
   * where no card's place can be measured (off screen, no boxes).
   */
  capturePlace(): ListAnchor | null;
  /** Put a captured place back: the foot where parked there, else its anchor card. */
  restorePlace(place: ListAnchor | null): void;
  /** The row held for `key`, or null where the list has not drawn it (`#2006`). */
  rowFor(key: string): DocumentRow | null;
  /**
   * The credential is gone (`#3469` review): every row the list read
   * goes, in memory and on screen, the refresh stream settles without
   * starting the read it owed, and a bulk run still in flight stops
   * where it stands instead of dispatching the rest of its rows under
   * whatever credential comes next. The bucket, the toggles and the
   * name filter are the reader's own choices, so they stand; so do
   * their stars and hidden flags, which this forget never touches.
   * Nothing here asks the server anything — the fetched copies are
   * the server's cache, not this device's to delete.
   */
  forget(): void;
  unmount(): void;
}

/** One caller waiting on the refresh stream (`#3417`). */
interface RefreshWaiter {
  stands: () => boolean;
  resolve(painted: boolean): void;
  reject(error: unknown): void;
}

/**
 * One read of the refresh stream: the place it lands on, the landing
 * waiting on it where one is, and the bare asks it answers. A landing
 * rides separately because an owed re-read can inherit it, place and
 * all, where its own read failed.
 */
interface RefreshRun {
  stands: () => boolean;
  place?: DocumentsListPlace;
  landing?: RefreshWaiter;
  waiters: RefreshWaiter[];
}

const LIST_ID = "documents-list";
/** One list read (`#3417`): the channel scope rides every page, or the older pages would widen it again. */
function listPath(limit: number, channel: string | null, beforeMs?: number): string {
  const scope = channel === null ? "" : `&channel=${encodeURIComponent(channel)}`;
  const before = beforeMs === undefined ? "" : `&before_ms=${beforeMs}`;
  return `/api/v1/documents?limit=${limit}${scope}${before}`;
}
const FETCH_PATH = "/api/v1/documents/fetch";
const FETCH_RECENT_PATH = "/api/v1/documents/fetch-recent";
const FRESHNESS_PATH = (key: string) => `/api/v1/documents/${encodeURIComponent(key)}/freshness`;
const FETCH_RECENT_LIMIT = 10;
/** How many freshness checks (each with its refetch, where one is due) Refresh runs at once (`#1309 doc-refresh-progress`). */
const REFRESH_CHECK_CONCURRENCY = 4;
/** How long a completed freshness check counts as just-checked and is skipped, in ms (`#1309`). */
export const FRESH_CHECK_SKIP_MS = 5 * 60_000;

/** How many documents a bulk fetch holds in flight at once (`#1307 doc-fetch-visible-viewport`). */
const FETCH_CONCURRENCY = 4;

/** One fetched entry of `POST /documents/fetch`'s answer, as far as patching a row reads it. */
interface FetchedEntryPatch {
  title: string | null;
  version: string | null;
  fetched_ms: number | null;
}

/** The patch `answer` carries for `key`, or null where it carries none readable. */
function fetchedPatchOf(answer: unknown, key: string): FetchedEntryPatch | null {
  const fetched = (answer as { fetched?: unknown } | null)?.fetched;
  if (!Array.isArray(fetched)) return null;
  for (const entry of fetched) {
    const one = entry as { key?: unknown; title?: unknown; version?: unknown; fetched_ms?: unknown } | null;
    if (!one || one.key !== key) continue;
    return {
      title: typeof one.title === "string" ? one.title : null,
      version: typeof one.version === "string" ? one.version : null,
      fetched_ms: typeof one.fetched_ms === "number" && Number.isFinite(one.fetched_ms) ? one.fetched_ms : null,
    };
  }
  return null;
}

/** The type-filter buckets of `#1176 doc-kind-buckets`: gists sit with pastes. */
export type DocumentBucket = "markdown" | "pastes" | "issues" | "other";

/** Which bucket a wire kind belongs to. */
export function bucketOfKind(kind: string): DocumentBucket {
  if (kind === "github_issue") return "issues";
  if (kind === "paste" || kind === "github_gist") return "pastes";
  if (kind === "github_markdown") return "markdown";
  return "other";
}

const BUCKET_BUTTONS: readonly { bucket: DocumentBucket | "all"; label: string }[] = [
  { bucket: "all", label: "All" },
  { bucket: "markdown", label: "Markdown" },
  { bucket: "pastes", label: "Pastes" },
  { bucket: "issues", label: "Issues" },
  { bucket: "other", label: "Other files" },
];

const ICON_PATHS: Record<string, string[]> = {
  issue: ["M12 21a9 9 0 1 0 0-18 9 9 0 0 0 0 18z", "M12 8h.01", "M11 12h1v4h1"],
  github: [
    "M6 3v12",
    "M18 9a3 3 0 1 0 0-6 3 3 0 0 0 0 6z",
    "M6 21a3 3 0 1 0 0-6 3 3 0 0 0 0 6z",
    "M18 9a9 9 0 0 1-9 9",
  ],
  paste: ["M8 2h8v4H8z", "M8 4H6v18h12V4h-2", "M9 12h6M9 16h6"],
  file: ["M6 2h8l4 4v16H6z", "M14 2v4h4"],
};

function iconFor(kind: string): SVGSVGElement {
  // The SVG namespace from any icon the page already draws (no address is named here).
  const anySvg = typeof document.querySelector === "function" ? document.querySelector("svg") : null;
  const ns = anySvg ? anySvg.namespaceURI : "";
  const svg = (ns ? document.createElementNS(ns, "svg") : document.createElement("svg")) as unknown as SVGSVGElement;
  svg.setAttribute("viewBox", "0 0 24 24");
  svg.setAttribute("class", "doc-icon-svg");
  svg.setAttribute("aria-hidden", "true");
  svg.setAttribute("fill", "none");
  svg.setAttribute("stroke", "currentColor");
  svg.setAttribute("stroke-width", "1.7");
  svg.setAttribute("stroke-linecap", "round");
  svg.setAttribute("stroke-linejoin", "round");
  const paths =
    kind === "github_issue"
      ? ICON_PATHS.issue
      : kind === "paste" || kind === "github_gist"
        ? ICON_PATHS.paste
        : kind.startsWith("github")
          ? ICON_PATHS.github
          : ICON_PATHS.file;
  for (const d of paths ?? []) {
    const path = (ns ? document.createElementNS(ns, "path") : document.createElement("path")) as unknown as SVGPathElement;
    path.setAttribute("d", d);
    svg.appendChild(path);
  }
  return svg;
}

function fetchedAgo(ms: number | null, now: number): string {
  if (ms === null) return "";
  const seconds = Math.max(0, Math.floor((now - ms) / 1000));
  if (seconds < 60) return "fetched just now";
  const minutes = Math.floor(seconds / 60);
  if (minutes < 60) return `fetched ${minutes}m ago`;
  const hours = Math.floor(minutes / 60);
  if (hours < 24) return `fetched ${hours}h ago`;
  return `fetched ${Math.floor(hours / 24)}d ago`;
}

function mentionedAgo(ms: number | null, now: number): string {
  if (ms === null) return "";
  const seconds = Math.max(0, Math.floor((now - ms) / 1000));
  if (seconds < 60) return "mentioned just now";
  const minutes = Math.floor(seconds / 60);
  if (minutes < 60) return `mentioned ${minutes} min ago`;
  const hours = Math.floor(minutes / 60);
  if (hours < 24) return `mentioned ${hours}h ago`;
  return `mentioned ${Math.floor(hours / 24)}d ago`;
}

/** The name a card shows: the real title, unless it reads as message prose. */
function displayTitle(row: DocumentRow): string {
  if (!row.fetched) return row.file_name;
  const title = row.title.trim();
  if (title === "" || title.length > 90 || title.includes("\n")) return row.file_name;
  return title;
}

/** Oldest mention first, newest at the bottom, as the message views run. */
function byOldest(a: DocumentRow, b: DocumentRow): number {
  return (a.last_mentioned_ms ?? 0) - (b.last_mentioned_ms ?? 0);
}

/**
 * The limited local name match (`#1767 vibe-talk-documents-list-filename-search`):
 * every word of `query`, folded lower-case, appears in the words the list
 * already holds for `row` — its file name, its title, and its key and address
 * (which carry owner/repo and path). Purely local: no server round trip, and
 * a blank query matches everything. Fetched times are shown on cards but are
 * never matched; the match is name and title only.
 */
export function documentMatchesNameFilter(row: DocumentRow, query: string): boolean {
  const words = query.toLowerCase().split(/\s+/).filter((word) => word !== "");
  if (words.length === 0) return true;
  const haystack = [row.file_name, row.title, displayTitle(row), row.key, row.url]
    .join("\n")
    .toLowerCase();
  return words.every((word) => haystack.includes(word));
}

/**
 * The document a row names, ignoring which address named it (`#1263
 * documents-list-cards`): a GitHub file linked at two refs (or by its blob
 * and raw addresses, which mint one key) is one document, so its identity
 * is owner/repo and path, never the ref. Other kinds are their key.
 */
export function documentIdentity(row: DocumentRow): string {
  if (row.key.startsWith("github:")) {
    const rest = row.key.slice("github:".length);
    const slash = rest.indexOf("/");
    const at = rest.indexOf("@", slash);
    const colon = rest.indexOf(":", at);
    if (slash > 0 && at > slash && colon > at) {
      const owner = rest.slice(0, slash).toLowerCase();
      const repo = rest.slice(slash + 1, at).toLowerCase();
      return `github:${owner}/${repo}:${rest.slice(colon + 1)}`;
    }
  }
  return row.key;
}

/**
 * One row per document (`#1263 documents-list-cards`): exact-key repeats
 * and same-document rows (two addresses for one file) collapse into one
 * entry. The fetched copy, else the newest-mentioned, names the entry;
 * mentions union by mentioning message, and the entry is fetched if any
 * of its copies is.
 */
export function dedupeDocumentRows(rows: readonly DocumentRow[]): DocumentRow[] {
  const groups = new Map<string, DocumentRow[]>();
  for (const row of rows) {
    const identity = documentIdentity(row);
    const group = groups.get(identity);
    if (group) group.push(row);
    else groups.set(identity, [row]);
  }
  const out: DocumentRow[] = [];
  for (const group of groups.values()) {
    if (group.length === 1) {
      out.push(group[0]!);
      continue;
    }
    const ranked = [...group].sort((a, b) => {
      if (a.fetched !== b.fetched) return a.fetched ? -1 : 1;
      return (b.last_mentioned_ms ?? 0) - (a.last_mentioned_ms ?? 0);
    });
    const rep = ranked[0]!;
    const byMessage = new Map<string, DocumentRow["mentions"][number]>();
    for (const row of group) {
      for (const mention of row.mentions ?? []) {
        byMessage.set(`${mention.channel_id}\u001f${mention.message_id}`, mention);
      }
    }
    const mentions = [...byMessage.values()].sort(
      (a, b) => (a.posted_ms ?? 0) - (b.posted_ms ?? 0),
    );
    const mentioned = group.flatMap((row) => row.mentions ?? []);
    const times = (pick: (row: DocumentRow) => number | null) =>
      group.map(pick).filter((ms): ms is number => ms !== null);
    const firsts = times((row) => row.first_mentioned_ms);
    const lasts = times((row) => row.last_mentioned_ms);
    const fetcheds = times((row) => row.fetched_ms);
    out.push({
      ...rep,
      fetched: group.some((row) => row.fetched),
      fetched_ms: fetcheds.length ? Math.max(...fetcheds) : rep.fetched_ms,
      mentions,
      mention_count: mentioned.length > 0 ? mentions.length : group.reduce((sum, row) => sum + row.mention_count, 0),
      first_mentioned_ms: firsts.length ? Math.min(...firsts) : rep.first_mentioned_ms,
      last_mentioned_ms: lasts.length ? Math.max(...lasts) : rep.last_mentioned_ms,
    });
  }
  return out;
}

/** How far past the bottom a drag up must travel to refresh, in px: the channel pull's arm. */
const REFRESH_PULL_PX = 64;
/** How close to the true bottom counts as parked there for the pull, in px (the channel's slack). */
const PULL_EDGE_SLACK_PX = 2;
/** How close to the bottom counts as following the newest across a refresh, in px. */
export const FOLLOW_SLACK_PX = 24;
/** How near the top scrolling pages older documents in, in px. */
const OLDER_TRIGGER_PX = 500;

/** How far a card swipe goes before letting go hides it, in px: the message rows' commit. */
const HIDE_SWIPE_COMMIT_PX = 90;
/** How far a finger moves before a card press is a swipe or a scroll, in px: the rows' start. */
const HIDE_SWIPE_START_PX = 12;
/** How long the Undo chip offers to put a hidden document back, in ms: the Done Undo's window. */
const HIDE_UNDO_MS = 10_000;

export function createDocumentsList(deps: DocumentsListDependencies): DocumentsList {
  const listening = createListening();
  // Which credential's list this is (`#3469` review). The refresh stream
  // has its generation below, but the bulk runs never captured one: a
  // fetch held mid-run would go on dispatching its pending rows, patching
  // cards and naming files on the status line after the credential that
  // read those rows was gone. Every run captures this epoch and checks
  // it before it dispatches, after every await, and before it draws or
  // reports; the forget moves it before it clears anything.
  let epoch = 0;
  const busy = new Set<string>();
  const errors = new Map<string, string>();
  // When each fetched row last completed a freshness check, in ms (`#1309`):
  // this page session only, so a repeated Refresh skips the just-checked.
  const freshCheckedAt = new Map<string, number>();
  const states: DocStatesStore = deps.docStates ?? createDocStatesStore(null);
  let rowsNow: readonly DocumentRow[] = [];
  // The channel scope (`#3417 docs-channel-filter`): null reads every channel,
  // and `rowsChannel` says which scope the held window was read under, so a
  // refresh for a new scope never merges the old channel's pages into it.
  let channelScope: string | null = null;
  let rowsChannel: string | null | undefined = undefined;
  // The type filter's state lives with the list's other view state (no new
  // persistence key): `#1176 doc-kind-buckets`.
  let bucketFilter: DocumentBucket | "all" = "all";
  // Starred-only (`#1265`, on the bottom bar since `#1909`): a row must pass it and the bucket both.
  // Both toolbar toggles are this page session's state, as Starred has always
  // been: a reload returns the full list, and what survives a reload is the
  // per-document state itself (a document's star, its fetched copy).
  let starredOnly = false;
  // Downloaded-only (`#2001`): a row must be fetched, as its download button shows.
  let downloadedOnly = false;
  // Hidden documents shown dimmed (the hamburger's "Show hidden"); this device only.
  let showingHidden = false;
  // The local name filter (`#1767`): narrows by file name/title as the owner
  // types, composed with the bucket, Starred and hidden filters, never
  // reordering, and re-applied by every render (so live refreshes keep it).
  let nameFilterText = "";
  // The hide the Undo chip offers to take back, and its timer.
  let undoOffer: { key: string; timer: ReturnType<typeof setTimeout> } | null = null;
  // A committed swipe's click, claimed so the card does not also open.
  let swipeClaimedClick = false;

  /**
   * Stop a run whose epoch the forget has moved past (`#3469` review),
   * in the one shape its callers already know to keep quiet about. A run
   * that merely returned its counts would be announced — "0 updated, N
   * current" over a list that no longer stands — and one that returned
   * a row failure would name the file it failed on.
   */
  const capture = (): (() => boolean) => deps.captureCredential?.() ?? (() => true);
  function checkEpoch(asked: number, stands: () => boolean): void {
    // The epoch only moves once a forget runs (`#3469`); asking the
    // run's capture is what notices another tab's swap in the gap
    // behind the client's last check.
    if (asked === epoch && stands()) return;
    throw credentialStaleError();
  }

  function visibleRows(): readonly DocumentRow[] {
    const held = states.states();
    return rowsNow.filter((row) => {
      // The server scoped the read; this keeps a redraw between a scope
      // change and its answer from showing the old channel's cards.
      if (channelScope !== null && !(row.mentions ?? []).some((mention) => mention.channel_id === channelScope)) return false;
      if (bucketFilter !== "all" && bucketOfKind(row.kind) !== bucketFilter) return false;
      const state = docStateOf(held, row.key);
      if (state.hidden && !showingHidden) return false;
      if (starredOnly && !state.starred) return false;
      if (downloadedOnly && !row.fetched) return false;
      if (!documentMatchesNameFilter(row, nameFilterText)) return false;
      return true;
    });
  }

  /** The vertical span `element` reports, or null where it reports none readable. */
  function rectOf(element: unknown): { top: number; bottom: number } | null {
    try {
      const host = element as { getBoundingClientRect?: () => { top?: unknown; bottom?: unknown } } | null | undefined;
      if (!host || typeof host.getBoundingClientRect !== "function") return null;
      const rect = host.getBoundingClientRect();
      if (!rect || typeof rect.top !== "number" || typeof rect.bottom !== "number") return null;
      if (!Number.isFinite(rect.top) || !Number.isFinite(rect.bottom)) return null;
      return { top: rect.top, bottom: rect.bottom };
    } catch {
      return null;
    }
  }

  /**
   * The band of the shared scroller the reader can see, in viewport coordinates: the
   * scroller's own span where it can be measured, else the viewport's, else null.
   */
  function visibleBand(): { top: number; bottom: number } | null {
    const scroller = scrollerOrNull();
    if (scroller) {
      const rect = rectOf(scroller);
      if (rect && rect.bottom > rect.top) return rect;
    }
    const height = (globalThis as { innerHeight?: unknown }).innerHeight;
    if (typeof height === "number" && Number.isFinite(height) && height > 0) {
      return { top: 0, bottom: height };
    }
    return null;
  }

  /** The rendered `.doc-card` elements, each with the document key it names. */
  function cardElements(): readonly { key: string; element: unknown }[] {
    let list: HTMLElement | null = null;
    try {
      list = deps.byId(LIST_ID) ?? null;
    } catch {
      return [];
    }
    if (!list) return [];
    const keyOf = (element: unknown): string | null => {
      const host = element as { getAttribute?: (name: string) => unknown } | null | undefined;
      if (!host || typeof host.getAttribute !== "function") return null;
      const key = host.getAttribute("data-key");
      return typeof key === "string" && key !== "" ? key : null;
    };
    const host = list as unknown as {
      querySelectorAll?: (selector: string) => Iterable<unknown>;
      children?: ArrayLike<unknown>;
    };
    if (typeof host.querySelectorAll === "function") {
      try {
        const found = [...host.querySelectorAll(".doc-card")]
          .map((element) => ({ key: keyOf(element), element }))
          .filter((card): card is { key: string; element: unknown } => card.key !== null);
        if (found.length > 0) return found;
      } catch {
        // Fall through to the children below.
      }
    }
    const kids = host.children;
    if (!kids) return [];
    const found: { key: string; element: unknown }[] = [];
    for (const kid of Array.from(kids)) {
      const className = String((kid as { className?: unknown } | null)?.className ?? "");
      if (!className.split(/\s+/).includes("doc-card")) continue;
      const key = keyOf(kid);
      if (key !== null) found.push({ key, element: kid });
    }
    return found;
  }

  /**
   * The unfetched rows "Fetch visible" reaches (`#1307 doc-fetch-visible-viewport`):
   * drawn, non-busy rows whose rendered cards intersect the scroller's visible band.
   * Degrade rule: where no drawn card reports usable geometry — no
   * `getBoundingClientRect`, or all-zero rects, as the fake-DOM tests draw them — the
   * screen cannot scope the fetch, so every drawn unfetched row counts as on screen
   * rather than none of them fetching. The same holds where no band can be measured.
   */
  function rowsOnScreen(): readonly DocumentRow[] {
    const drawn = visibleRows().filter((row) => !row.fetched && !busy.has(row.key));
    if (drawn.length === 0) return drawn;
    const cards = cardElements();
    if (cards.length === 0) return drawn;
    const rects = new Map<string, { top: number; bottom: number } | null>();
    for (const card of cards) rects.set(card.key, rectOf(card.element));
    const usable = (
      rect: { top: number; bottom: number } | null | undefined,
    ): rect is { top: number; bottom: number } =>
      rect !== null && rect !== undefined && !(rect.top === 0 && rect.bottom === 0);
    if (!drawn.some((row) => usable(rects.get(row.key)))) return drawn;
    const band = visibleBand();
    if (!band) return drawn;
    return drawn.filter((row) => {
      const rect = rects.get(row.key);
      return usable(rect) && rect.bottom > band.top && rect.top < band.bottom;
    });
  }

  function endUndoOffer(): void {
    if (undoOffer) clearTimeout(undoOffer.timer);
    undoOffer = null;
  }

  function hideRow(row: DocumentRow): void {
    states.setHidden(row.key, true);
    endUndoOffer();
    const offer = { key: row.key, timer: setTimeout(() => { undoOffer = null; render(rowsNow); }, HIDE_UNDO_MS) };
    undoOffer = offer;
    deps.onStatus?.(`Hid ${row.file_name}.`);
    render(rowsNow);
  }

  function cardFor(row: DocumentRow): HTMLElement {
    const isBusy = busy.has(row.key) || row.fetching === true;
    const state = docStateOf(states.states(), row.key);
    const card = document.createElement("div");
    card.className = row.fetched ? "doc-card" : "doc-card doc-unfetched";
    if (isBusy) card.className += " doc-busy";
    if (state.hidden) card.className += " doc-hidden";
    if (state.starred) card.className += " doc-starred";
    card.setAttribute("role", "button");
    card.setAttribute("tabindex", "0");
    card.setAttribute("data-key", row.key);
    if (isBusy) card.setAttribute("aria-busy", "true");

    const icon = document.createElement("span");
    icon.className = "doc-icon";
    icon.appendChild(iconFor(row.kind));
    card.appendChild(icon);

    const texts = document.createElement("span");
    texts.className = "doc-texts";
    const title = document.createElement("span");
    title.className = "doc-title";
    title.textContent =
      row.kind === "github_issue" && row.issue_number !== null && row.issue_number !== undefined
        ? `#${row.issue_number} ${displayTitle(row)}`
        : displayTitle(row);
    // One meta line (`#1263 documents-list-cards`): file name, mentioned and
    // fetched times, the mentions as plain linked text, and the kind label
    // linking out — all on one line, the file name ellipsising first.
    const meta = document.createElement("span");
    meta.className = "doc-meta";
    const failed = errors.get(row.key)
      ?? (row.fetch_error ? `Could not fetch it. ${row.fetch_error.detail}` : undefined);
    if (isBusy) meta.textContent = "Fetching…";
    else if (failed) {
      meta.textContent = failed;
      // The way out stays on a failed card (`#1980`): the source itself,
      // GitHub by name where that is where it lives.
      if (/^https?:\/\/[^/]+/i.test(row.url)) {
        const out = document.createElement("a");
        out.className = "doc-open-source";
        out.href = row.url;
        out.target = "_blank";
        out.rel = "noopener noreferrer";
        out.textContent = /github\.com/i.test(row.url) ? "Open on GitHub" : "Open source";
        out.addEventListener("click", (event) => event.stopPropagation());
        meta.appendChild(document.createTextNode(" · "));
        meta.appendChild(out);
      }
    }
    else if (row.moved_to) meta.textContent = `moved to ${row.moved_to}`;
    else {
      // Only the parts that have text, joined by the separator (`#1994
      // documents-list-meta-separators`): an empty part — a document no
      // message mentioned, so no mentioned-ago — used to leave its
      // separator behind ("·· fetched just now · 0 mentions").
      const parts: Node[] = [];
      if (row.file_name) {
        const file = document.createElement("span");
        file.className = "doc-meta-file";
        file.textContent = row.file_name;
        file.title = row.file_name;
        parts.push(file);
      }
      const mentioned = mentionedAgo(row.last_mentioned_ms, Date.now());
      if (mentioned) parts.push(document.createTextNode(mentioned));
      if (row.kind === "github_issue" && row.issue_status) {
        parts.push(document.createTextNode(row.issue_status));
      }
      if (row.fetched && row.fetched_ms !== null) {
        const fetchedText = fetchedAgo(row.fetched_ms, Date.now());
        if (fetchedText) {
          const fetched = document.createElement("span");
          fetched.textContent = fetchedText;
          fetched.title = new Date(row.fetched_ms).toLocaleString();
          parts.push(fetched);
        }
      }
      const mentions = document.createElement("button");
      mentions.setAttribute("type", "button");
      mentions.className = "doc-mentions-link";
      mentions.textContent = `${row.mention_count} ${row.mention_count === 1 ? "mention" : "mentions"}`;
      listening.listen(mentions, "click", (event: Event) => {
        event.stopPropagation();
        deps.onMentions?.(row);
      });
      parts.push(mentions);
      if (row.kind) {
        const kindLink = document.createElement("a");
        kindLink.className = "doc-kind";
        kindLink.href = row.url;
        kindLink.target = "_blank";
        kindLink.rel = "noopener noreferrer";
        kindLink.textContent = row.kind;
        kindLink.addEventListener("click", (event) => event.stopPropagation());
        parts.push(kindLink);
      }
      for (const [index, part] of parts.entries()) {
        if (index > 0) meta.appendChild(document.createTextNode(" · "));
        meta.appendChild(part);
      }
    }
    texts.append(title, meta);
    card.appendChild(texts);

    const download = document.createElement("button");
    download.setAttribute("type", "button");
    download.className = "doc-download";
    download.textContent = isBusy ? "…" : row.fetched ? "✓" : "↓";
    download.setAttribute("aria-label", row.fetched ? `${row.file_name} is fetched` : `Fetch ${row.file_name}`);
    download.title = download.getAttribute("aria-label") ?? "";
    listening.listen(download, "click", (event: Event) => {
      event.stopPropagation();
      if (!row.fetched) void fetchOnly(row);
    });
    card.appendChild(download);

    // The star (`#1265`): a small toggle on every card, filled where starred.
    const star = document.createElement("button");
    star.setAttribute("type", "button");
    star.className = "doc-star";
    star.textContent = state.starred ? "★" : "☆";
    star.setAttribute("aria-pressed", String(state.starred));
    star.setAttribute("aria-label", state.starred ? `Unstar ${row.file_name}` : `Star ${row.file_name}`);
    star.title = star.getAttribute("aria-label") ?? "";
    listening.listen(star, "click", (event: Event) => {
      event.stopPropagation();
      states.setStarred(row.key, !state.starred);
      render(rowsNow);
    });
    card.appendChild(star);

    // Hide, or Unhide where hidden cards are being shown: the desktop equivalent
    // of the swipe, and the only way back short of Undo.
    const hide = document.createElement("button");
    hide.setAttribute("type", "button");
    hide.className = state.hidden ? "doc-unhide" : "doc-hide";
    hide.textContent = state.hidden ? "Unhide" : "Hide";
    hide.setAttribute("aria-label", `${hide.textContent} ${row.file_name}`);
    listening.listen(hide, "click", (event: Event) => {
      event.stopPropagation();
      if (state.hidden) {
        states.setHidden(row.key, false);
        render(rowsNow);
      } else {
        hideRow(row);
      }
    });
    card.appendChild(hide);

    // Swipe to hide (`#1265`): the message rows' gesture in shape — a touch
    // pointer stream, the axis decided once at 12px, the card following the
    // finger, 90px committing on release, and the click behind a committed
    // swipe claimed so it does not also open. A mouse never swipes here; the
    // Hide button above is its equivalent.
    let swipe: { x: number; y: number; dragging: boolean; active: boolean } | null = null;
    listening.listen(card, "pointerdown", (event: PointerEvent) => {
      swipeClaimedClick = false;
      if (!event || event.pointerType === "mouse") {
        swipe = null;
        return;
      }
      swipe = { x: event.clientX, y: event.clientY, dragging: false, active: true };
    });
    listening.listen(card, "pointermove", (event: PointerEvent) => {
      if (!swipe?.active) return;
      const dx = event.clientX - swipe.x;
      const dy = event.clientY - swipe.y;
      if (!swipe.dragging) {
        if (Math.abs(dx) < HIDE_SWIPE_START_PX && Math.abs(dy) < HIDE_SWIPE_START_PX) return;
        if (Math.abs(dy) >= Math.abs(dx)) {
          swipe.active = false;
          return;
        }
        swipe.dragging = true;
      }
      const style = (card as HTMLElement).style;
      if (style) style.transform = `translateX(${dx}px)`;
    });
    const finishSwipe = (event: PointerEvent): void => {
      if (!swipe?.active) return;
      const dx = swipe.dragging ? event.clientX - swipe.x : 0;
      swipe = null;
      const style = (card as HTMLElement).style;
      if (style) style.transform = "";
      if (Math.abs(dx) >= HIDE_SWIPE_COMMIT_PX && !state.hidden) {
        swipeClaimedClick = true;
        hideRow(row);
      }
    };
    listening.listen(card, "pointerup", finishSwipe);
    listening.listen(card, "pointercancel", () => {
      swipe = null;
      const style = (card as HTMLElement).style;
      if (style) style.transform = "";
    });

    listening.listen(card, "click", () => {
      if (swipeClaimedClick) {
        swipeClaimedClick = false;
        return;
      }
      open(row);
    });
    listening.listen(card, "keydown", (event: KeyboardEvent) => {
      if (event.key === "Enter" || event.key === " ") {
        event.preventDefault();
        open(row);
      }
    });
    return card;
  }

  const outer = createListening();
  let wiredOuter = false;
  let loadingOlder = false;
  // `#3206`: which refresh is the newest; a superseded one paints nothing, however late it lands.
  let refreshGeneration = 0;
  // The refresh stream (`#3417`): the read standing, and the bare asks
  // coalesced into the one re-read owed behind it. Only a landing or a
  // scope change takes the standing read's place; nothing else starts
  // a read beside it, which is what let a document-event batch and a
  // landing supersede each other without either painting.
  let refreshStanding: RefreshRun | null = null;
  let refreshOwed: RefreshWaiter[] | null = null;
  // How many landings and scope changes have taken the list somewhere
  // else (`#3417`): a place captured before one describes the list the
  // reader left, so a fetch that ends after it mustn't restore it.
  let refreshLandings = 0;
  // Whether the last render put a captured place back (`#1999`): a refresh
  // whose redraw already restored the reader's relative place must not be
  // overwritten by the absolute offset the refresh captured before its reads.
  let anchoredOnRender = false;
  let totalNow = 0;

  /** The shared scroller, where the page has one; null in a host without it. */
  function scrollerOrNull(): HTMLElement | null {
    try {
      return deps.byId("scroll-area") ?? null;
    } catch {
      return null;
    }
  }

  /** Whether `scroller` is parked at its bottom, within `slack` px. */
  function atBottom(scroller: HTMLElement, slack: number): boolean {
    return scroller.scrollTop + scroller.clientHeight >= scroller.scrollHeight - slack;
  }

  /**
   * Whether the list is the pane on screen. The scroller is shared with the other views, so
   * its scrolling must page documents only while documents are what is being read; where the
   * panes cannot be asked (a partial host), the list counts as on screen as it always did.
   */
  function listOnScreen(): boolean {
    try {
      const pane = deps.byId("pane-docs");
      const view = deps.byId("docs-list-view");
      if (pane && pane.hidden) return false;
      if (view && view.hidden) return false;
      return true;
    } catch {
      return true;
    }
  }

  function wireOuter(list: HTMLElement): void {
    if (wiredOuter) return;
    wiredOuter = true;
    const scroller = deps.byId("scroll-area");
    outer.listen(scroller, "scroll", () => {
      if (!listOnScreen()) return;
      const near = scroller.scrollTop < OLDER_TRIGGER_PX;
      if (near && !loadingOlder && rowsNow.length < totalNow) void loadOlder();
    });
    // Drag up parked at the bottom to refresh: the channel list's pull-up gesture, in kind.
    // The list's own handling rather than the channel's owner, whose every dependency is a
    // channel read; the meaning is the same — parked at the newest end, drag past the edge,
    // release to refresh. The shared scroller's contained overscroll leaves the platform's
    // own stretch showing on both views, which is the only animation either needs.
    let pullY: number | null = null;
    outer.listen(list, "touchstart", (event: TouchEvent) => {
      pullY = atBottom(scroller, PULL_EDGE_SLACK_PX) ? (event.touches[0]?.clientY ?? null) : null;
    });
    outer.listen(list, "touchend", (event: TouchEvent) => {
      const start = pullY;
      pullY = null;
      const end = event.changedTouches[0]?.clientY;
      if (start !== null && end !== undefined && start - end > REFRESH_PULL_PX && atBottom(scroller, PULL_EDGE_SLACK_PX)) {
        // Only a read that painted is current (`#3469` review): a
        // superseded or forgotten one answers false, and saying the
        // list is current over it would announce a list that isn't there.
        void refresh()
          .then((painted) => { if (painted) deps.onStatus?.("The list is current."); })
          .catch(() => undefined);
      }
    });
    outer.listen(list, "touchcancel", () => {
      pullY = null;
    });
  }

  async function loadOlder(): Promise<void> {
    // The held rows belong to another scope (`#3417`): the trigger read
    // their count and total, but their oldest row is a foreign cursor, and
    // a page started just after the change captures the fresh refresh's
    // own generation, so no later guard would stop it splicing the new
    // channel's older documents onto the old window.
    const stands = capture();
    if (!stands() || rowsChannel !== channelScope) return;
    const oldest = rowsNow.reduce<number | null>(
      (min, row) => (row.last_mentioned_ms !== null && (min === null || row.last_mentioned_ms < min) ? row.last_mentioned_ms : min),
      null,
    );
    if (oldest === null) return;
    loadingOlder = true;
    const scope = channelScope;
    const generation = refreshGeneration;
    const asked = epoch;
    try {
      const answer = (await deps.api(listPath(100, scope, oldest))) as DocumentsListAnswer;
      // A scope change or a refresh while this page was in flight makes it
      // another list's page (`#3417`): painting it would merge the old
      // channel's older documents into the new scope.
      if (generation !== refreshGeneration || !stands() || scope !== channelScope) return;
      const older = Array.isArray(answer?.documents) ? answer.documents : [];
      const seen = new Set(rowsNow.map((row) => row.key));
      // Older cards land ABOVE the reader: keep the card under their eye in place by the
      // height the redraw added over it, measured across the render itself.
      const scroller = scrollerOrNull();
      const heightBefore = scroller ? scroller.scrollHeight : 0;
      // Paging keeps its own anchor below (the height the older cards added),
      // so the redraw must not also keep the filter-change anchor (`#1908`).
      render([...rowsNow, ...older.filter((row) => !seen.has(row.key))], false);
      if (scroller && listOnScreen()) {
        const grew = scroller.scrollHeight - heightBefore;
        if (grew > 0) deps.nudge(scroller, grew);
      }
    } catch {
      // Scrolling on is its own retry.
    } finally {
      // A page the forget left behind doesn't free the paging a later
      // list started (`#3469` review); within one epoch nothing else
      // could have started, since this flag is what held it.
      if (asked === epoch && stands()) loadingOlder = false;
    }
  }

  function bucketBar(): HTMLElement {
    const bar = document.createElement("div");
    bar.className = "doc-buckets";
    bar.setAttribute("role", "group");
    bar.setAttribute("aria-label", "Document type");
    const hasOther = rowsNow.some((row) => bucketOfKind(row.kind) === "other");
    for (const { bucket, label } of BUCKET_BUTTONS) {
      // "Other files" exists only while a row needs it (`#1176`).
      if (bucket === "other" && !hasOther && bucketFilter !== "other") continue;
      const button = document.createElement("button");
      button.setAttribute("type", "button");
      button.className = "doc-bucket";
      button.setAttribute("data-bucket", bucket);
      button.textContent = label;
      button.setAttribute("aria-pressed", String(bucketFilter === bucket));
      listening.listen(button, "click", () => {
        bucketFilter = bucket;
        render(rowsNow);
      });
      bar.appendChild(button);
    }
    // Starred is no longer a chip here (`#1909`): it is the star icon
    // toggle on the bottom control bar, so this row's mutually exclusive
    // buckets can show exactly one pressed. It still composes: a row must
    // pass `starredOnly` and the bucket both (see `visibleRows`).
    return bar;
  }

  /**
   * Put the bucket bar in the fixed dock host (`#docs-filter-bar`, `#1909`)
   * where the page provides one, so it stands above the bottom bar and
   * never scrolls or wraps with the list. A host without that element (the
   * fake-DOM suites) keeps the bar as the list's last child, as before.
   */
  function placeBucketBar(list: HTMLElement): void {
    let host: HTMLElement | null = null;
    try {
      host = deps.byId("docs-filter-bar") ?? null;
    } catch {
      host = null;
    }
    if (host && host !== list) host.replaceChildren(bucketBar());
    else list.appendChild(bucketBar());
  }

  /** The Undo chip a hide leaves behind, in the Done Undo's shape. */
  function undoChip(): HTMLElement | null {
    if (!undoOffer) return null;
    const row = rowsNow.find((one) => one.key === undoOffer?.key);
    const chip = document.createElement("button");
    chip.setAttribute("type", "button");
    chip.className = "chip doc-undo";
    chip.setAttribute("id", "docs-undo");
    chip.textContent = `Undo hide ${row ? row.file_name : "document"}`;
    listening.listen(chip, "click", () => {
      if (undoHide()) deps.onStatus?.("Document is back in the list.");
    });
    return chip;
  }

  function undoHide(): boolean {
    if (!undoOffer) return false;
    const key = undoOffer.key;
    endUndoOffer();
    states.setHidden(key, false);
    render(rowsNow);
    return true;
  }

  /** A rect a place can be kept by, or null where it reports none usable. */
  function usableRect(element: unknown): { top: number; bottom: number } | null {
    const rect = rectOf(element);
    if (rect === null || (rect.top === 0 && rect.bottom === 0)) return null;
    return rect;
  }

  /**
   * The reader's place before a redraw (`#1908 vibe-talk-documents-back-and-filter-place`):
   * the first card at or below the visible band's top, with every drawn card's
   * top, so the redraw can put that card back at the same height. Null where
   * no usable geometry stands (a host without rects, the list off screen), in
   * which case the redraw leaves the scroller exactly as it found it.
   */
  function captureAnchor(): { key: string; tops: Map<string, number>; order: string[] } | null {
    if (!listOnScreen()) return null;
    const band = visibleBand();
    if (!band) return null;
    const tops = new Map<string, number>();
    const order: string[] = [];
    let anchor: string | null = null;
    for (const card of cardElements()) {
      const rect = usableRect(card.element);
      if (!rect) continue;
      tops.set(card.key, rect.top);
      order.push(card.key);
      if (anchor === null && rect.bottom > band.top) anchor = card.key;
    }
    return anchor === null ? null : { key: anchor, tops, order };
  }

  /**
   * Put the captured place back after a redraw: the anchor card at its old
   * height, or — where the filter took it — the nearest surviving card at
   * its own old height, so a reader near the bottom stays near the bottom
   * and nothing ever lands the list at its top. One measured nudge through
   * the scroll owner, only where the redraw actually moved the card.
   */
  function restoreAnchor(capture: { key: string; tops: Map<string, number>; order: string[] } | null): boolean {
    if (!capture) return false;
    const scroller = scrollerOrNull();
    if (!scroller || !listOnScreen()) return false;
    const now = new Map<string, number>();
    for (const card of cardElements()) {
      const rect = usableRect(card.element);
      if (rect) now.set(card.key, rect.top);
    }
    let key: string | null = now.has(capture.key) ? capture.key : null;
    if (key === null) {
      const at = capture.order.indexOf(capture.key);
      for (let i = at + 1; key === null && i < capture.order.length; i += 1) {
        if (now.has(capture.order[i]!)) key = capture.order[i]!;
      }
      for (let i = at - 1; key === null && i >= 0; i -= 1) {
        if (now.has(capture.order[i]!)) key = capture.order[i]!;
      }
    }
    if (key === null) return false;
    const before = capture.tops.get(key);
    const after = now.get(key);
    if (before === undefined || after === undefined) return false;
    const delta = after - before;
    if (delta !== 0) deps.nudge(scroller, delta);
    return true;
  }

  /**
   * One named card's place (`#1999 vibe-talk-documents-download-jump`): its
   * top in viewport coordinates, or null where it is not drawn measurably.
   * A download tap holds its own card, not just whichever card stands at
   * the band's top: the fetch-state redraws that follow must not move the
   * card under the reader's finger, however the rows above it reflow.
   */
  function captureCardPlace(key: string): { key: string; top: number } | null {
    for (const card of cardElements()) {
      if (card.key !== key) continue;
      const rect = usableRect(card.element);
      return rect ? { key, top: rect.top } : null;
    }
    return null;
  }

  /** Put a captured card back at its top, by one measured nudge where it moved. */
  function restoreCardPlace(place: { key: string; top: number } | null): void {
    if (!place) return;
    const scroller = scrollerOrNull();
    if (!scroller || !listOnScreen()) return;
    for (const card of cardElements()) {
      if (card.key !== place.key) continue;
      const rect = usableRect(card.element);
      if (!rect) return;
      const delta = rect.top - place.top;
      if (delta !== 0) deps.nudge(scroller, delta);
      return;
    }
  }

  /**
   * The list's place as the view state keeps it (`#2005`): the same anchor a
   * redraw keeps (`#1908`), named for a return after the pane was hidden —
   * captured while the list is on screen, restored after its rows render
   * again, however late they arrive. Null off screen or unmeasured, where
   * the caller keeps the raw offset it already holds.
   */
  function capturePlace(): ListAnchor | null {
    if (!listOnScreen()) return null;
    const band = visibleBand();
    if (!band) return null;
    const cards: { key: string; top: number; bottom: number }[] = [];
    for (const card of cardElements()) {
      const rect = usableRect(card.element);
      if (rect) cards.push({ key: card.key, top: rect.top, bottom: rect.bottom });
    }
    const scroller = scrollerOrNull();
    const follow = scroller !== null && atBottom(scroller, FOLLOW_SLACK_PX);
    return listAnchorOf(cards, band.top, follow);
  }

  /** Put a captured place back (`#2005`): one measured nudge, or the foot. */
  function restorePlace(place: ListAnchor | null): void {
    if (!place) return;
    const scroller = scrollerOrNull();
    if (!scroller || !listOnScreen()) return;
    if (place.follow) {
      deps.toFoot(scroller);
      return;
    }
    const band = visibleBand();
    if (!band) return;
    const cards: { key: string; top: number }[] = [];
    for (const card of cardElements()) {
      const rect = usableRect(card.element);
      if (rect) cards.push({ key: card.key, top: rect.top });
    }
    const delta = listAnchorDelta(place, cards, band.top);
    if (delta !== null && delta !== 0) deps.nudge(scroller, delta);
  }

  function render(rows: readonly DocumentRow[], keepAnchor = true): void {
    anchoredOnRender = false;
    const anchor = keepAnchor ? captureAnchor() : null;
    rowsNow = dedupeDocumentRows(rows).sort(byOldest);
    listening.unmount();
    const list = deps.byId(LIST_ID);
    wireOuter(list);
    deps.onStarredOnlyChange?.(starredOnly);
    deps.onDownloadedOnlyChange?.(downloadedOnly);
    if (rows.length === 0) {
      const note = document.createElement("p");
      note.className = "doc-empty";
      note.textContent = channelScope === null ? "No documents yet." : "No documents in this channel.";
      list.replaceChildren(note);
      placeBucketBar(list);
      return;
    }
    const shown = visibleRows();
    const head = document.createElement("p");
    head.className = "doc-list-head";
    // `#1783 vibe-talk-review-nits-1761-1762-1767` (c): with a filter active
    // (name/title words, a bucket, or Starred — anything that narrows the
    // cards below every loaded document) the line says how many of the loaded
    // documents are showing, not the unfiltered total; unfiltered it reads
    // as before, against the server's total where one was stated.
    head.textContent = shown.length !== rowsNow.length
      ? `Oldest first · ${shown.length} of ${rowsNow.length} documents · newest at the bottom`
      : `Oldest first · ${totalNow || rowsNow.length} documents · newest at the bottom`;
    const cards = shown.map(cardFor);
    const undo = undoChip();
    if (shown.length === 0) {
      const note = document.createElement("p");
      note.className = "doc-empty";
      const filterWords = nameFilterText.trim();
      note.textContent = filterWords !== ""
        ? `No documents match "${filterWords}".`
        : starredOnly && downloadedOnly
          ? "No starred downloaded documents."
          : starredOnly
            ? "No starred documents."
            : downloadedOnly
              ? "No downloaded documents."
              : "No documents of this type.";
      list.replaceChildren(head, note, ...(undo ? [undo] : []));
      placeBucketBar(list);
      return;
    }
    // The filter chips stand in the fixed dock bar above the bottom bar
    // (`#1909`), not as the list's last row: they stay put while the list
    // scrolls and never wrap onto a second row. The Undo chip stays in
    // the list, just above where the cards end.
    list.replaceChildren(head, ...cards, ...(undo ? [undo] : []));
    placeBucketBar(list);
    // The redraw moved the cards, not the reader (`#1908`): put the place
    // captured above back before anything else reads the scroller. A caller
    // landing somewhere named (a refresh's follow or recorded place) writes
    // after this and wins, as it always has.
    anchoredOnRender = restoreAnchor(anchor);
    // Arrow keys walk the cards; Enter opens (above).
    listening.listen(list, "keydown", (event: KeyboardEvent) => {
      if (event.key !== "ArrowDown" && event.key !== "ArrowUp") return;
      const cardsNow = [...list.querySelectorAll(".doc-card")];
      const at = cardsNow.indexOf(document.activeElement as Element);
      if (at === -1) return;
      event.preventDefault();
      const next = cardsNow[at + (event.key === "ArrowDown" ? 1 : -1)] as HTMLElement | undefined;
      if (next) next.focus();
    });
  }

  /**
   * Fetch one row, saying what landed: the answer's patch for it, `null` where the fetch
   * landed without a readable entry, or `false` where it failed — the failure recorded
   * on the row and said, as a single fetch always has.
   */
  async function fetchRowEntry(row: DocumentRow, asked: number, stands: () => boolean): Promise<FetchedEntryPatch | null | false> {
    try {
      // An explicit download or bulk run keeps its awaited shape (`#2852`):
      // its busy card, progress and count are the outcome, so it waits —
      // single-flighted on the server with any reader flight for the key.
      const answer = await deps.api(FETCH_PATH, { method: "POST", body: { key: row.key, wait: true } });
      checkEpoch(asked, stands);
      return fetchedPatchOf(answer, row.key);
    } catch (error) {
      // A stale answer isn't this row's failure (`#3469` review), and
      // neither is any answer that lands after the forget: recording it
      // would put the file's name back on the status line from a row
      // only this closure still holds. The run stops instead.
      if (credentialStale(error)) throw error;
      checkEpoch(asked, stands);
      // vibe-talk's own cause as it wrote it; anything else — a proxy's or
      // tunnel's error page above all — in the reader's words, which say whose
      // answer it was and never the raw parse error (`#2241`).
      const detail = (error as { detail?: unknown })?.detail;
      const words = typeof detail === "string" && detail.trim() !== ""
        ? detail.trim()
        : documentLoadFailure(error, row.url).reason;
      errors.set(row.key, `Could not fetch it. ${words}`);
      deps.onStatus?.(`Could not fetch ${row.file_name}. ${words}`);
      return false;
    }
  }

  async function fetchRow(row: DocumentRow, asked: number, stands: () => boolean): Promise<boolean> {
    return (await fetchRowEntry(row, asked, stands)) !== false;
  }

  /** Mark `key` fetched in the drawn rows, from its fetch answer's patch where one landed. */
  function patchFetched(key: string, patch: FetchedEntryPatch | null): void {
    rowsNow = rowsNow.map((row) => (row.key === key
      ? {
          ...row,
          fetched: true,
          title: patch?.title ?? row.title,
          version: patch ? patch.version : row.version,
          fetched_ms: patch ? patch.fetched_ms : row.fetched_ms,
        }
      : row));
  }

  async function fetchOnly(row: DocumentRow): Promise<void> {
    const stands = capture();
    if (!stands() || busy.has(row.key) || row.fetched) return;
    // Hold the tapped card across every state change this tap causes
    // (`#1999`): the busy redraw, the error redraw, and the success
    // refresh (whose re-read can re-title cards and grow them) each get
    // the card put back at the top the tap found it at.
    const place = captureCardPlace(row.key);
    const era = refreshLandings;
    const asked = epoch;
    const hadError = errors.has(row.key);
    busy.add(row.key);
    errors.delete(row.key);
    render(rowsNow);
    restoreCardPlace(place);
    let ok: boolean;
    try {
      ok = await fetchRow(row, asked, stands);
    } catch (error) {
      // The forget already cleared the busy set and the card with it;
      // deleting the key here could free a later list's fetch of the
      // same document (`#3469` review).
      if (credentialStale(error)) return;
      throw error;
    }
    if (asked !== epoch || !stands()) return;
    busy.delete(row.key);
    if (ok) {
      try {
        await refresh();
      } catch (error) {
        if (credentialStale(error)) return;
        throw error;
      } finally {
        // Behind a landing this re-read paints the list the reader was
        // taken to (`#3417`); the tapped card's old top isn't a place
        // in it, however the card itself came along.
        if (era === refreshLandings && stands()) restoreCardPlace(place);
      }
      // A retry that lands replaces the failure it retried (`#1999`): the
      // status line must not go on saying the fetched document failed.
      if (hadError && asked === epoch && stands()) deps.onStatus?.(`Fetched ${row.file_name}.`);
    } else {
      render(rowsNow);
      if (era === refreshLandings) restoreCardPlace(place);
    }
  }

  // A tap opens at once, fetched or not (`#2852 documents-held-first-paint`):
  // the reader paints what the server holds and owns the fetch behind that
  // paint, so no upstream answer gates the tap. The explicit download and
  // bulk fetches keep their busy cards and awaited shape (`wait: true`);
  // the server's single flight per key is shared with the reader, so
  // opening a busy row joins its flight instead of spending a second.
  function open(row: DocumentRow): void {
    deps.onOpen(row.key);
  }

  /**
   * One read of the stream. The generation guards every await in it,
   * a rejection included (`#3417`): a read a landing or a scope change
   * superseded answers false however it ended, so a dead landing
   * can't report its error and a dead page can't reach its caller.
   * Only the read still standing throws.
   */
  async function refreshRead(place: DocumentsListPlace | undefined, stands: () => boolean): Promise<boolean> {
    const generation = ++refreshGeneration;
    try {
      return await refreshReadAt(generation, place, stands);
    } catch (error) {
      if (generation !== refreshGeneration || !stands()) return false;
      throw error;
    }
  }

  async function refreshReadAt(generation: number, place: DocumentsListPlace | undefined, stands: () => boolean): Promise<boolean> {
    // Keep the reader's place across the redraw, as the message views do: a reader parked
    // at the bottom follows newly appended documents there (which is also how entering the
    // list at its newest end lands at the bottom); anyone else stays where they were.
    // A caller returning to the list (`#1264`) names the place instead: it was
    // recorded when the document opened, because by return time the shared
    // scroller holds the reader's place, not the list's.
    const scroller = scrollerOrNull();
    const follow = place ? place.follow : scroller !== null && listOnScreen() && atBottom(scroller, FOLLOW_SLACK_PX);
    const top = place ? place.top : scroller ? scroller.scrollTop : 0;
    // The loaded window is the reader's (`#1908 vibe-talk-documents-back-and-filter-place`):
    // pages scrolled in above the newest page are part of the list the reader
    // left, so a refresh — above all a Back from a document — re-reads the
    // whole held window instead of dropping everything above the first page
    // (which silently unlisted older starred rows). The first read asks for
    // the held count outright (the server caps it at 500); older pages follow
    // by mention time until the window is covered again.
    const scope = channelScope;
    // Only a window read under this scope is the reader's window here: a
    // new channel starts from its newest page, however far the old one paged.
    const held = rowsChannel === scope ? rowsNow : [];
    const heldCount = held.length;
    const heldOldest = held.reduce<number | null>(
      (min, row) => (row.last_mentioned_ms !== null && (min === null || row.last_mentioned_ms < min) ? row.last_mentioned_ms : min),
      null,
    );
    const firstPath = listPath(heldCount >= 100 ? Math.min(500, heldCount * 2) : 100, scope);
    const answer = (await deps.api(firstPath)) as DocumentsListAnswer;
    if (generation !== refreshGeneration || !stands()) return false;
    totalNow = typeof answer?.total === "number" ? answer.total : 0;
    let fresh: readonly DocumentRow[] = Array.isArray(answer?.documents) ? answer.documents : [];
    // `#3206 vibe-talk-paint-landed-pages`: each page paints as it lands, fresh merged over
    // the held window by key — a partial render of the fresh rows alone would drop the
    // paged-in window, anchor included. Deletions land only at the final exact render; a
    // mid-chain failure leaves the merged list standing. The foot is followed only where
    // the reader still stands there as the page lands, and a named place wins at the end.
    const paintPartial = (): void => {
      const keys = new Set(fresh.map((row) => row.key));
      const following = !place && scroller !== null && listOnScreen() && atBottom(scroller, FOLLOW_SLACK_PX);
      rowsChannel = scope;
      render([...held.filter((row) => !keys.has(row.key)), ...fresh]);
      if (following && scroller) landAtFoot(scroller);
    };
    if (heldOldest !== null) {
      const oldestOf = (rows: readonly DocumentRow[]): number | null => rows.reduce<number | null>(
        (min, row) => (row.last_mentioned_ms !== null && (min === null || row.last_mentioned_ms < min) ? row.last_mentioned_ms : min),
        null,
      );
      let oldest = oldestOf(fresh);
      const more = (): boolean => oldest !== null && (oldest > heldOldest || dedupeDocumentRows(fresh).length < heldCount);
      if (more()) paintPartial();
      while (more()) {
        if (!stands()) return false;
        const page = (await deps.api(listPath(100, scope, oldest!))) as DocumentsListAnswer;
        if (generation !== refreshGeneration || !stands()) return false;
        const older = Array.isArray(page?.documents) ? page.documents : [];
        if (older.length === 0) break;
        const heldBefore = dedupeDocumentRows(fresh).length;
        fresh = [...fresh, ...older];
        const next = oldestOf(older);
        if (next === null || (next >= oldest! && dedupeDocumentRows(fresh).length <= heldBefore)) break;
        oldest = next;
        if (more()) paintPartial();
      }
    }
    if (!stands()) return false;
    rowsChannel = scope;
    render(fresh);
    if (scroller && listOnScreen()) {
      if (follow) landAtFoot(scroller);
      // A named place (Back) always wins. Otherwise the redraw's own
      // relative anchor (`#1908`) already holds the reader where the
      // reflow left them; the absolute offset captured before the reads
      // would undo it wherever a card above changed height (`#1999`).
      else if (place || !anchoredOnRender) deps.toPosition(scroller, top);
    }
    return true;
  }

  /**
   * Drive the stream from `first` until nothing is owed (`#3417`). The
   * read standing always settles — painting, answered false where a
   * landing or a scope change superseded it, or throwing where it
   * still stands — before the owed re-read starts, so a continuing
   * batch costs reads without starving the reader. A run another one
   * replaced settles its own callers and stops there, since the newer
   * driver owns whatever is owed; that's also what keeps a hung
   * superseded read from holding the stream behind it.
   *
   * A landing that painted is answered at once and the re-read behind
   * it is bare, so it keeps wherever the reader has moved to. A
   * landing whose read failed hasn't landed anyone, so the re-read
   * inherits it whole rather than painting the new channel at the
   * offset it captured; only a failure with nothing owed reaches it.
   */
  async function driveRefresh(first: RefreshRun): Promise<void> {
    let run = first;
    for (;;) {
      if (!run.stands()) {
        for (const waiter of run.waiters) waiter.resolve(false);
        run.landing?.resolve(false);
        if (refreshStanding === run) refreshStanding = null;
        return;
      }
      refreshStanding = run;
      let painted = false;
      let failure: { error: unknown } | null = null;
      try {
        painted = await refreshRead(run.place, run.stands);
      } catch (error) {
        failure = { error };
      }
      if (failure !== null) {
        for (const waiter of run.waiters) waiter.reject(failure.error);
        if (refreshStanding !== run) {
          run.landing?.resolve(false);
          return;
        }
        const owed = refreshOwed;
        refreshOwed = null;
        if (owed === null) {
          refreshStanding = null;
          run.landing?.reject(failure.error);
          return;
        }
        run = { place: run.landing ? run.place : undefined, landing: run.landing, waiters: owed, stands: owed[0]?.stands ?? run.stands };
        continue;
      }
      for (const waiter of run.waiters) waiter.resolve(painted);
      run.landing?.resolve(painted);
      if (refreshStanding !== run) return;
      const owed = refreshOwed;
      refreshOwed = null;
      if (owed === null) {
        refreshStanding = null;
        return;
      }
      run = { waiters: owed, stands: owed[0]?.stands ?? run.stands };
    }
  }

  /** Start the owed re-read where nothing stands; a scope change can leave one behind it. */
  function pumpRefresh(): void {
    if (refreshStanding !== null || refreshOwed === null) return;
    const waiters = refreshOwed;
    refreshOwed = null;
    void driveRefresh({ waiters, stands: waiters[0]?.stands ?? capture() });
  }

  function refresh(place?: DocumentsListPlace, options?: { landing?: boolean }): Promise<boolean> {
    const stands = capture();
    if (!stands()) return Promise.resolve(false);
    return new Promise<boolean>((resolve, reject) => {
      const waiter: RefreshWaiter = { resolve, reject, stands };
      // A landing supersedes whatever stands, and a named place is one
      // however it was asked. What was already owed stays owed behind
      // it, since the asks that coalesced there still want their read.
      if (options?.landing || place !== undefined) {
        refreshLandings += 1;
        void driveRefresh({ place, landing: waiter, waiters: [], stands });
        return;
      }
      if (refreshStanding !== null) {
        (refreshOwed ??= []).push(waiter);
        return;
      }
      const waiters = refreshOwed ?? [];
      refreshOwed = null;
      waiters.push(waiter);
      void driveRefresh({ waiters, stands });
    });
  }

  /**
   * Land at the foot and stay there (`#2002 vibe-talk-documents-fresh-load-bottom`):
   * heights that settle in the frames just after the landing (cards
   * finishing their dress, an older page paging in above) grow the list
   * under a parked reader, so the foot is re-asserted on the next frames
   * while the scroller still stands where the landing left it. A reader
   * who scrolls away in those frames keeps their place: their offset no
   * longer matches the landing's.
   */
  function landAtFoot(scroller: HTMLElement): void {
    deps.toFoot(scroller);
    let landedTop = scroller.scrollTop;
    const raf = (globalThis as { requestAnimationFrame?: unknown }).requestAnimationFrame;
    if (typeof raf !== "function") return;
    const asked = epoch;
    const stands = capture();
    let frames = 0;
    const again = (): void => {
      frames += 1;
      // Frames owed to a forgotten list don't scroll the next one.
      if (asked !== epoch || !stands() || !listOnScreen()) return;
      if (Math.abs(scroller.scrollTop - landedTop) <= 1 && !atBottom(scroller, 1)) {
        deps.toFoot(scroller);
        landedTop = scroller.scrollTop;
      }
      if (frames < 3) (raf as (callback: () => void) => void)(again);
    };
    (raf as (callback: () => void) => void)(again);
  }

  /**
   * Fetch `targets` newest first with at most `FETCH_CONCURRENCY` in flight (`#1307`).
   * Each row patches into `rowsNow` from its own fetch answer and redraws as it lands,
   * so cards flip one by one and no list re-read follows the run. `progress` hears
   * (done, total) at the start and as each fetch completes, landed or failed.
   */
  async function fetchMany(
    targets: readonly DocumentRow[],
    progress?: (done: number, total: number) => unknown,
  ): Promise<number> {
    const pending = targets
      .filter((row) => !row.fetched && !busy.has(row.key))
      .sort((a, b) => (b.last_mentioned_ms ?? 0) - (a.last_mentioned_ms ?? 0));
    const total = pending.length;
    const stands = capture();
    const asked = epoch;
    checkEpoch(asked, stands);
    let arrived = 0;
    let done = 0;
    let next = 0;
    progress?.(0, total);
    async function worker(): Promise<void> {
      while (true) {
        // Before the dispatch, not only after the answer: the rows
        // still pending are the forgotten credential's (`#3469` review).
        checkEpoch(asked, stands);
        const at = next;
        next += 1;
        if (at >= total) return;
        const row = pending[at]!;
        if (busy.has(row.key)) {
          done += 1;
          progress?.(done, total);
          continue;
        }
        busy.add(row.key);
        errors.delete(row.key);
        render(rowsNow);
        const entry = await fetchRowEntry(row, asked, stands);
        checkEpoch(asked, stands);
        busy.delete(row.key);
        if (entry !== false) {
          patchFetched(row.key, entry);
          arrived += 1;
        }
        done += 1;
        progress?.(done, total);
        render(rowsNow);
      }
    }
    await Promise.all(
      Array.from({ length: Math.min(FETCH_CONCURRENCY, total) }, () => worker()),
    );
    checkEpoch(asked, stands);
    return arrived;
  }

  return {
    refresh,
    fetchVisible: (progress) => fetchMany(rowsOnScreen(), progress),
    fetchSince: (cutoffMs: number, progress) =>
      fetchMany(visibleRows().filter((row) => (row.last_mentioned_ms ?? 0) >= cutoffMs), progress),
    async fetchRecent(): Promise<number> {
      const stands = capture();
      const asked = epoch;
      checkEpoch(asked, stands);
      const answer = (await deps.api(FETCH_RECENT_PATH, {
        method: "POST",
        body: { limit: FETCH_RECENT_LIMIT },
      })) as { attempts?: unknown } | null;
      const attempts = Array.isArray(answer?.attempts) ? answer.attempts.length : 0;
      checkEpoch(asked, stands);
      await refresh();
      checkEpoch(asked, stands);
      return attempts;
    },
    async refreshFetched(progress) {
      // Say the scope (`#1309`): fetched rows only, and among them only the
      // ones not checked within FRESH_CHECK_SKIP_MS. `total` is that checked
      // set, so progress never reads as a bare fraction of something unnamed.
      const stands = capture();
      const asked = epoch;
      checkEpoch(asked, stands);
      const fetchedRows = rowsNow.filter((row) => row.fetched);
      const now = Date.now();
      const toCheck: DocumentRow[] = [];
      let skipped = 0;
      for (const row of fetchedRows) {
        const checkedAt = freshCheckedAt.get(row.key);
        if (checkedAt !== undefined && now - checkedAt < FRESH_CHECK_SKIP_MS) {
          skipped += 1;
        } else {
          if (checkedAt !== undefined) freshCheckedAt.delete(row.key);
          toCheck.push(row);
        }
      }
      const total = toCheck.length;
      if (total === 0) return { updated: 0, current: 0, skipped };
      deps.onStatus?.(`Checking ${total} fetched document${total === 1 ? "" : "s"} for updates.`);
      let updated = 0;
      let current = 0;
      let done = 0;
      // What a refetch answered for its row, patched in below instead of a
      // full redraw from the server where every update carried one.
      const patches = new Map<string, { title?: string; version?: string | null; fetched_ms?: number }>();
      // One row's whole check as a unit: the freshness read and, where it
      // reports an update, the refetch after it. A failed check or refetch
      // counts current (as it always did) but leaves the row unmarked, so
      // the next Refresh retries it while skipping the rows that answered.
      async function checkOne(row: DocumentRow): Promise<void> {
        let fresh: { update_available?: unknown } | null = null;
        try {
          fresh = (await deps.api(FRESHNESS_PATH(row.key))) as { update_available?: unknown } | null;
        } catch (error) {
          // A stale check hasn't found the row current (`#3469` review):
          // counting it so would keep the pool checking the forgotten
          // credential's rows and then announce the total.
          if (credentialStale(error)) throw error;
          checkEpoch(asked, stands);
          current += 1;
          return;
        }
        checkEpoch(asked, stands);
        if (fresh?.update_available !== true) {
          freshCheckedAt.set(row.key, Date.now());
          current += 1;
          return;
        }
        try {
          const answer = (await deps.api(FETCH_PATH, {
            method: "POST",
            body: { key: row.key, refresh: true, wait: true },
          })) as { fetched?: unknown } | null;
          const raw = Array.isArray(answer?.fetched) ? answer.fetched[0] : null;
          if (raw && typeof raw === "object") {
            const one = raw as { title?: unknown; version?: unknown; fetched_ms?: unknown };
            const patch: { title?: string; version?: string | null; fetched_ms?: number } = {};
            if (typeof one.title === "string") patch.title = one.title;
            const version = one.version;
            if (typeof version === "string") patch.version = version;
            else if (version === null) patch.version = null;
            if (typeof one.fetched_ms === "number") patch.fetched_ms = one.fetched_ms;
            if (patch.title !== undefined || patch.fetched_ms !== undefined) patches.set(row.key, patch);
          }
          checkEpoch(asked, stands);
          freshCheckedAt.set(row.key, Date.now());
          updated += 1;
        } catch (error) {
          if (credentialStale(error)) throw error;
          checkEpoch(asked, stands);
          current += 1;
        }
      }
      // A small pool over the checks; progress fires as each one completes.
      let nextIndex = 0;
      async function worker(): Promise<void> {
        while (nextIndex < toCheck.length) {
          checkEpoch(asked, stands);
          const row = toCheck[nextIndex]!;
          nextIndex += 1;
          await checkOne(row);
          checkEpoch(asked, stands);
          done += 1;
          progress?.(done, total);
        }
      }
      await Promise.all(
        Array.from({ length: Math.min(REFRESH_CHECK_CONCURRENCY, total) }, () => worker()),
      );
      checkEpoch(asked, stands);
      if (updated > 0) {
        if (patches.size >= updated) {
          render(rowsNow.map((row) => {
            const patch = patches.get(row.key);
            if (!patch) return row;
            return {
              ...row,
              fetched: true,
              ...(patch.title !== undefined ? { title: patch.title } : {}),
              ...(patch.version !== undefined ? { version: patch.version } : {}),
              ...(patch.fetched_ms !== undefined ? { fetched_ms: patch.fetched_ms } : {}),
            };
          }));
        } else {
          // An update answered without its new title/version: read the rows
          // back rather than leave a stale card wearing a fresh check mark.
          await refresh();
        }
      }
      checkEpoch(asked, stands);
      return { updated, current, skipped };
    },
    async clearCached(): Promise<number> {
      const stands = capture();
      const asked = epoch;
      checkEpoch(asked, stands);
      const answer = (await deps.api("/api/v1/documents/cache", { method: "DELETE" })) as {
        cleared?: unknown;
      } | null;
      const cleared = typeof answer?.cleared === "number" ? answer.cleared : 0;
      checkEpoch(asked, stands);
      await refresh();
      checkEpoch(asked, stands);
      return cleared;
    },
    showHidden: () => showingHidden,
    setShowHidden(on: boolean): void {
      showingHidden = on === true;
      render(rowsNow);
    },
    setStarred(key: string, on: boolean): void {
      states.setStarred(key, on);
      render(rowsNow);
    },
    isStarred: (key: string) => docStateOf(states.states(), key).starred,
    hide(key: string): void {
      const row = rowsNow.find((one) => one.key === key);
      if (row) hideRow(row);
      else {
        states.setHidden(key, true);
        render(rowsNow);
      }
    },
    undoHide,
    reloadStates(): void {
      states.reload();
      render(rowsNow);
    },
    starredOnly: () => starredOnly,
    setStarredOnly(on: boolean): void {
      starredOnly = on === true;
      render(rowsNow);
    },
    downloadedOnly: () => downloadedOnly,
    setDownloadedOnly(on: boolean): void {
      downloadedOnly = on === true;
      render(rowsNow);
    },
    setChannelFilter(channel: string | null): boolean {
      const scope = typeof channel === "string" && channel !== "" ? channel : null;
      if (scope === channelScope) return false;
      channelScope = scope;
      // Reads in flight are the old scope's: their answers paint nothing,
      // and the stream doesn't wait behind one, however long it hangs.
      // The held rows stay until the new scope's answer replaces them, and
      // `visibleRows` keeps the old channel's cards off any redraw meanwhile.
      refreshGeneration += 1;
      refreshLandings += 1;
      refreshStanding = null;
      // A caller that wants the new scope drawn now starts its landing in
      // this same task, and what's owed rides behind it. Where none does
      // — a document open over the list — the owed read still goes.
      if (refreshOwed !== null) {
        if (typeof queueMicrotask === "function") queueMicrotask(pumpRefresh);
        else pumpRefresh();
      }
      endUndoOffer();
      return true;
    },
    channelFilter: () => channelScope,
    setNameFilter(text: string): void {
      nameFilterText = typeof text === "string" ? text : "";
      render(rowsNow);
    },
    nameFilter: () => nameFilterText,
    capturePlace,
    restorePlace,
    rowFor: (key) => rowsNow.find((row) => row.key === key) ?? null,
    takeDocumentEvent(value: unknown): void {
      const key = (value as { key?: unknown } | null)?.key;
      if (typeof key !== "string" || busy.has(key)) return;
      if (!rowsNow.some((row) => row.key === key) || !listOnScreen()) return;
      errors.delete(key);
      // The stream coalesces a batch (`#3417`): events during a read join
      // the one re-read owed behind it, never one read per document and
      // never a read beside a landing. The minute's re-check says the
      // same rows where this one fails.
      void refresh().catch(() => undefined);
    },
    forget(): void {
      // Every guard moves before anything clears (`#3469` review), so a
      // continuation landing in between finds itself forgotten rather
      // than drawing over the clear. The stream settles rather than
      // dropping its waiters: an owed list left standing would start a
      // fresh read after the forget, and one dropped unresolved would
      // hang its callers. `driveRefresh` sees the standing run isn't
      // its own any more and stops there.
      epoch += 1;
      refreshGeneration += 1;
      refreshLandings += 1;
      const standing = refreshStanding;
      const owed = refreshOwed;
      refreshStanding = null;
      refreshOwed = null;
      standing?.landing?.resolve(false);
      for (const waiter of standing?.waiters ?? []) waiter.resolve(false);
      for (const waiter of owed ?? []) waiter.resolve(false);
      endUndoOffer();
      busy.clear();
      errors.clear();
      freshCheckedAt.clear();
      rowsNow = [];
      rowsChannel = undefined;
      channelScope = null;
      totalNow = 0;
      loadingOlder = false;
      anchoredOnRender = false;
      swipeClaimedClick = false;
      // The cards' and chips' listeners go with the cards. The list and
      // its filter bar empty rather than rendering an empty list, whose
      // bucket chips would still say what kinds the old list held; the
      // bucket, toggles and name filter behind them are the reader's.
      listening.unmount();
      for (const id of [LIST_ID, "docs-filter-bar"]) {
        try {
          deps.byId(id)?.replaceChildren();
        } catch {
          // A host without the element holds nothing to clear there.
        }
      }
    },
    unmount(): void {
      endUndoOffer();
      wiredOuter = false;
      outer.unmount();
      listening.unmount();
    },
  };
}
