// Walking back for older rows, and for a search (`#65 scrollback-paging`, `#262
// search-load-older`, `#578 search-status-clarity`; `#624 voice-page-modularity`, moved from the
// legacy script into view/channel; mu-readcore): the step-back control and seam, the search's
// bounded walk over older pages, the server search and the cards' replies walk rendering. The
// walk record itself lives on the column (`column.searchWalk`), the same object the page's own
// readers see; this owner only drives it. Distinct from view/voice/readcontrols.ts
// (`mountReadControls`, the read-aloud controls) — names here are the OlderWalks surface.

import type { ScrollCause } from "./scrollkeep.ts";
import type { Message, SearchScope } from "../../contract/index.ts";
import { DISCORD_PAGE_LIMIT, exactReplyCount, gapActualAt, gapBlankPx, gapCountWords, pendingReplyPx, systemKind, threadOf } from "../../core/channels/index.ts";
import type { ChannelStore, ReplyTally } from "../../core/channels/index.ts";
import { failureWords, searchMomentWords, searchWalkProgress, searchWalkWords } from "../../present/notices/index.ts";
import { classWords, setClassWord, setTextIfChanged } from "../dom/index.ts";
import { GAP_FILL_MARGIN_PX } from "./islandview.ts";
import { HIT_SEAM_MARK, SERVER_HIT_AT, SERVER_HIT_MARK, dressSystemMark, insertPlacedHits, isMessageRow, rowSentMs, rowShown, systemChip } from "./rows.ts";
import type { TimelineColumn, TimelineColumnSteps, TimelineOlderPages, TimelineSelection } from "./readcore.ts";
import type { CancelSignal } from "../../ports/index.ts";

/** One walk back for a search, on its column (`column.searchWalk`). */
export interface SearchWalk {
  key: string;
  context: string;
  ticket: number;
  held: Set<string>;
  pages: number;
  read: number;
  cursorRead: boolean;
  found: number;
  arrived: number;
  started: number;
  controller: AbortController | null;
  stopping: boolean;
  ended: boolean;
  anchored: boolean;
  chipTop: number;
  promise: Promise<void> | null;
  stands?: () => boolean;
}

/** A column with its search walk on it. */
export type OlderWalkColumn = TimelineColumn & { searchWalk: SearchWalk | null; searchNote: { key: string; text: string } | null; searched?: { loaded: number; buckets?: { main: number; threads: number; transcripts: number } } | null };

/** How far back the rows on screen reach, as the search line says it. */
export interface OlderHistoryReach {
  total: number; proven: boolean; saved: boolean; dense: number; scattered: number;
  from: number | null; start: boolean; whole: boolean; topLevel: boolean; threads: number; full: number;
}

/** What walking back asks of the page: the legacy names, each asked as it is needed. */
export interface OlderWalksDependencies {
  el(id: string): HTMLElement;
  leftEl(id: string): HTMLElement;
  selection(): TimelineSelection;
  selectedChannelId(): string;
  channelContextKey(): string;
  viewKey(view?: string, thread?: string | null): string;
  olderPages(): TimelineOlderPages;
  channelStore: ChannelStore;
  providerFacts: { threading(): boolean };
  readModes: { hiding(): boolean; mode(): string };
  searchField: { open(): boolean; query(): string; links(): boolean; linksUrlsOnly?(): boolean; linksIncludeText?(): boolean };
  searchIdentity(query: string): string;
  searchTyped(query: string): boolean;
  filterKey(): string;
  linkKindsHidden(): Iterable<string>;
  authorChoosing(): string;
  /** `#3506`: Unread only on the search bar. Optional for doubles. */
  unreadOnly?(): boolean;
  /** `#3506`: whether a message is still to do, against `done` where given (`stillToDo`). Optional for doubles. */
  stillToDo?(message: Message, done?: ReadonlySet<string>): boolean;
  /** `#3506`: whether this page wrote a read act for the message (the read ledger's `written`). */
  readWritten?(id: string): boolean;
  pinsOnly(): boolean;
  readRunsSuspended(): boolean;
  screensView(): string;
  columnWork: { active(): OlderWalkColumn; side(): boolean };
  columns: { main: OlderWalkColumn; side: OlderWalkColumn & { mode: string } };
  sideShowing(): boolean;
  inColumn<T>(column: TimelineColumn, fn: () => T): T;
  columnSteps(): TimelineColumnSteps;
  filterChanges: { walking(): boolean };
  replyJumpCurrent(): number;
  endFilterWalk(): void;
  readerActed(): void;
  guardQuietly(fn: (...args: never[]) => unknown): (...args: never[]) => unknown;
  renderJumpNewest(): void;
  applySearch(): void;
  /**
   * `#2502 search-unmatched-count-spans-cards`: the far cards or their seams were placed, rebuilt or taken away. They
   * end the hidden stretches the "unmatched" lines count, so the lines are drawn again.
   */
  seamsChanged?(): void;
  /**
   * `#2425`: where the search's own date window starts (its latest top-level after: day, at the
   * start of that day in the reader's zone), in milliseconds, or null with no such date. Absent:
   * no window.
   */
  searchWindowFromMs?(): number | null;
  /** `#2200`: redraw "X of Y loaded" from the fold after the chips move. Optional for doubles. */
  refreshSearchCount?(): void;
  preservingScroll(mutate: () => void, cause?: ScrollCause): void;
  /** `#2354`: the scroll owner's reader-input stamp (`inputStamp`): changes with the reader's every scroll, touch or key. Optional for doubles. */
  inputStamp?(): number;
  /** `#2256`: open the scroll owner's user-caused hold (`#2076`), so the restore that follows keeps
   * the reader's row by its top even at the list's foot. Optional for doubles. */
  beginUserChange?(): void;
  /** Put `area` at a measured scroll position through the scroll owner (`#1251`). */
  toPosition(area: HTMLElement, top: number): void;
  /** Move `area` by a measured delta through the scroll owner (`#1251`'s one relative write). */
  nudge(area: HTMLElement, delta: number): void;
  /** Bring `element` into view through the scroll owner (`#1251`). */
  intoView?(element: Element, block: string): void;
  setStatus(text: string): void;
  walkCursorOwed(): boolean;
  loadOlder(signal?: CancelSignal): Promise<void> | null;
  pullFingerDown(): boolean;
  idsOf(row: Element | null | undefined): string[];
  rowMessages(row: Element | null | undefined): Message[];
  rowDay(row: Element): number;
  plainReach: { saved(): boolean; gapFrom(): number | null };
  replyTally(): ReplyTally;
  threadPresenceAny(): boolean;
  /** The chat service a channel is read through (`chatServiceOf`, `#3471`). */
  chatServiceOf(channel: string): string;
  /** `#1608`: whether the Transcripts screen is the one searching (its bucket defaults on). */
  transcriptsOpen?(): boolean;
  /** `#1608`: a transcript hit tapped — open the Transcripts view at that message. */
  openTranscriptHit?(hit: Message): void;
  serverSearchOwner: {
    state(): { key: string; ticket: number; loading: boolean; failed: string; hits: Message[]; transcriptHits?: Message[]; scopes: SearchScope[]; dismissed?: Map<string, Set<string>>; examined: number; resume: number | null };
    allChannels(): boolean;
    schedule(key: string, open: boolean): void;
    chooseAllChannels(on: unknown): void;
    run(more: boolean): Promise<void>;
    more(): Promise<void>;
    forget(): void;
  };
  serverFactsTokenScope(): string;
  serverCopyOpen(): boolean;
  historyReadToStart(): boolean;
  keepingCardPlace(change: () => void): void;
  api(path: string, options?: unknown): Promise<unknown>;
  captureCredential?(): () => boolean;
  channelName(channel: unknown): string;
  channelDirectoryChannels(): { id: unknown }[];
  jumpToMessageLink(ref: unknown): void;
  messageBody(message: Message): Node;
  heldMessagesById(): Map<string, Message>;
  /** `#2251`: whether `message` matches the words in the search field (the filter's own
   * matcher), for the held messages outside a thread view's scope. Optional for doubles. */
  messageMatchesQuery?(message: Message): boolean;
  /** `#1786 vibe-talk-search-scope-server-hits`. Draw one in-scope server hit as a normal message card. */
  serverCardNode?(hit: Message): HTMLElement;
  /**
   * `#2507`: the page's own filters beyond the words (Links, the author filter) as a far card must pass
   * them, as a loaded row passes them (searchrows `placedCardFilter`), or null while none is in force.
   * Optional for doubles.
   */
  cardFilter?(): ((row: Element) => boolean) | null;
  /** `#2507` (review F2): what decides "me" changed this many times (identities `revision`). Optional for doubles. */
  identityRevision?(): number;
  /**
   * `#2426` R4: a far hit's island grows by one around read (readcore `growAround`), the hit held where
   * its card stood while `stillOn()` (the reader still where they tapped).
   */
  growAround?(target: string, stillOn?: () => boolean, wanted?: () => boolean, anchored?: (yes: boolean) => void): Promise<boolean>;
  /** `#2426` R4: a hit sent whole, folded as an island of one with no read (readcore `foldHitAsIsland`). */
  foldHitAsIsland?(hit: Message): boolean;
  /** `#2426` R4: whether a hit can stand as an island in the view (readcore `canFoldAsIsland`). */
  canFoldAsIsland?(hit: Message): boolean;
  /** `#2426` R4: the seams of the view's held history (readcore `viewGaps`), oldest first. */
  viewGaps?(): readonly { olderId: string; olderMs: number; newerId: string; newerMs: number }[];
  /**
   * `#2867`: a stretch between two edges measured from the server's copy (readcore `measureBetween`):
   * its count and priced actual height at `basePx`, capped in the asking at `capPx`; null where it
   * cannot say (an edge outside the view, an old server, a failed read). Absent: far seams keep their
   * words with no number, at the chunk height.
   */
  measureBetween?(olderId: string, newerId: string, basePx: number, capPx: number):
    Promise<{ count: number; exact: boolean; heightPx: number | null; capped: boolean } | null>;
  /** `#2426` R4: the oldest message the view holds, from its own rows (readcore `viewOldestMs`). */
  viewOldestMs?(): number | null;
  /** `#2426` R4: the row a clear holds as the found message (filterplace `foundRow`, `#2423`), or null. */
  foundRow?(): HTMLElement | null;
  markSearchHits(row: Element, terms: unknown): void;
  searchParsed(query: string): { terms: string[] };
  gathering: { stop(): void; start(channel: string): Promise<void>; state(): { channel: string; failed: string; state: { reached_ms?: number; oldest_ms?: number; eta_s?: number; complete?: boolean; held_reason?: string } | null } };
  searchFurtherRunning(): boolean;
  repliesWalks: {
    current(): { stopping: boolean; arrived: number; pages: number } | null;
    search(): void;
    end(): void;
    holds(walk: unknown): boolean;
    noteFor(key: () => string): string;
    forgetNote(): void;
  };
  sideCardsShown(): boolean;
  layoutColumnsShown(): boolean;
  sidePaneValue: unknown;
  screensScreen(): string;
  lastPaneCurrent(): unknown;
  channelName(channel: string): string;
  /** Whether system messages are shown (`#3469`); part of every search's key. */
  systemShown?(): boolean;
  /**
   * `#3469`: whether client-config has applied for the credential now held, so a
   * token nothing has proved yet isn't asked with. Optional in doubles, where it has.
   */
  configApplied?(): boolean;
}

/** The older walks' commands: the legacy names, unchanged. */
export interface OlderWalks {
  /** `#2867`: measure the far seams near the reader's band (on scroll, beside the island seams' fill). */
  measureFarSeams(): void;
  renderOlderControl(): void;
  olderControlPressed(): void;
  searchOlder(): void;
  searchOlderFromField(): boolean;
  searchReplies(): void;
  searchOffered(): boolean;
  searchKey(): string;
  endSearchWalks(): void;
  endSearchWalk(column: OlderWalkColumn): Promise<void> | null;
  stopSearchWalk(column: TimelineColumn): void;
  renderSearchOlderNote(): void;
  searchFurtherPressed(): Promise<void>;
  chooseSearchAllChannels(on: boolean): void;
  renderRepliesSearch(): void;
  renderServerSearch(): void;
  /** `#3506`: a change to the room at the lists' head, with both scrollers' readers held. */
  holdingHeadChange(mutate: () => void): void;
  serviceWords(): string;
  repliesFloor(): number | null;
  repliesSearchOffered(): boolean;
  allCover(): { live: boolean; more: boolean; cursor: string | null } | undefined | null;
  allLoaded(): boolean;
  repliesKey(): string;
  endRepliesWalk(): void;
  historyReach(): OlderHistoryReach;
  scheduleServerSearch(): void;
  /** `#1913`: retire the bucket chips when the typed query no longer matches the answered one. */
  retireStaleBuckets(loadedHits?: number): void;
  /** `#2200`: whether a bucket chip stands, for the search filter (null: fold not standing). */
  bucketOnFor(id: string): boolean | null;
  /** `#2200`: the one search-result fold's counts per chip and their sum (null: fold not standing). */
  foldCounts(): {
    counts: Map<string, number>; total: number;
    loadedSelected: number; freshSelected: number; outsideSelected: number;
  } | null;
  /** `#2251`: where the server's search of this channel starts below (null: from the newest). */
  serverAskBelowMs(): number | null;
  /** `#2269`: whether the server's search answered the words on screen over this channel's whole history. */
  serverAnsweredWholeHistory(): boolean;
  /**
   * `#2426` R4: whether a search closing with `row` as the found message keeps it: a far card folded
   * whole into the list as an island of one (`foldReaderHits`).
   */
  foldsOnClear(row: HTMLElement): boolean;
  channelViewWords(): string;
  oldestLoadedMs(): number | null;
  toggleServerHits(): void;
  /** `#1797`. A bucket chip tapped: interleave its hits in the timeline, or put them away. */
  toggleBucket(id: string): void;
  /**
   * End every walk and forget the server search whole (`#3469`): its hits, the rows placed
   * from them, the seams and their measures, and the fold's counts. An open search is asked
   * again under the new flag, since its key carries the toggle; a `credential` forget
   * asks nothing, because no credential stands to ask with.
   */
  forgetSearchState(how?: "toggle" | "credential"): void;
  dispose(): void;
}

/** How many older pages one walk for a search reads at most. */
export const SEARCH_OLDER_PAGES = 5;
/** How long one walk for a search may run, in milliseconds. */
export const SEARCH_OLDER_MS = 15000;
/** How many hits end a walk for a search early. */
export const SEARCH_OLDER_HITS = 3;
/** How soon a second tap on the step-back control stops the walk, in milliseconds. */
export const SEARCH_OLDER_TAP_MS = 500;
/** `#2843`: how often a search walk looks to see whether the pending step it waits on has landed. The `older` event or the step's own recheck retakes it; this only notices. */
export const SEARCH_PENDING_POLL_MS = 100;
/** `#2843`: how long one pending step may hold a search walk before it says so and fails. */
export const SEARCH_PENDING_WAIT_MS = 120000;

/** One bucket's definition: its chip, its defaults, and where its hits come from (`#1797`). */
export interface SearchBucketDef {
  /** Stable bucket id; its chip is `search-bucket-<id>`. */
  id: string;
  /** The chip's words after the count, or a function of the bucket view. */
  words: string | ((view: string) => string);
  /** Whether the bucket starts on, for the screen the search starts from. */
  defaultOn(view: string): boolean;
  /**
   * An outside hit supply (the Agent Transcripts bucket, `#1608`): synchronous
   * reads of a list populated before the row renders. Built-in buckets have
   * none; theirs come from the server's answer.
   */
  source?: { count(): number; hits(): { at: number; node: HTMLElement }[]; clear(): void };
}

const searchBucketDefs: SearchBucketDef[] = [
  { id: "thread", words: "in this thread", defaultOn: (view) => view === "thread" },
  // `#1894 vibe-talk-search-extra-hits-off-by-default`: only the home bucket
  // (this thread in a thread view, main elsewhere, Transcripts on its own
  // screen) starts on at a new search; every extra bucket is the reader's
  // tap on its chip away, never an uninvited interleave that moves them.
  { id: "main", words: "in main", defaultOn: (view) => view !== "thread" && view !== "transcripts" },
  // `#2200` (owner 349): searching in All searches the whole view — Main and
  // Threads both start on there. In Main only Main starts on, as before.
  { id: "threads", words: (view) => (view === "thread" ? "in other threads" : "in threads"),
    defaultOn: (view) => view === "flat" },
];

/** The bucket registry: `#1608` plugs its Agent Transcripts bucket in here. */
export const searchBuckets = {
  register(def: SearchBucketDef): void {
    searchBucketDefs.push(def);
  },
  defs: (): readonly SearchBucketDef[] => searchBucketDefs,
};

/** The older walks over `deps`. */
/** How long a walk waits with a finger down (view/channel pull). */
const PULL_WAIT_MS = 50;

export function mountOlderWalks(deps: OlderWalksDependencies): OlderWalks {
  const el = deps.el;
  const leftEl = deps.leftEl;
  const selection = deps.selection;
  const selectedChannelId = deps.selectedChannelId;
  const channelContextKey = deps.channelContextKey;
  const viewKey = deps.viewKey;
  const olderPages = deps.olderPages;
  const channelStore = deps.channelStore;
  const providerFacts = deps.providerFacts;
  const readModes = deps.readModes;
  const searchField = deps.searchField;
  const searchIdentity = deps.searchIdentity;
  const searchTyped = deps.searchTyped;
  const filterKey = deps.filterKey;
  const authorChoosing = deps.authorChoosing;
  const columnWork = deps.columnWork;
  const columns = deps.columns;
  const sideShowing = deps.sideShowing;
  const inColumn = deps.inColumn;
  const columnSteps = deps.columnSteps;
  const filterChanges = deps.filterChanges;
  const guardQuietly = deps.guardQuietly;
  const renderJumpNewest = deps.renderJumpNewest;
  const applySearch = deps.applySearch;
  const preservingScroll = deps.preservingScroll;
  const setStatus = deps.setStatus;
  const walkCursorOwed = deps.walkCursorOwed;
  const loadOlder = deps.loadOlder;
  const idsOf = deps.idsOf;
  const rowMessages = deps.rowMessages;
  const plainReach = deps.plainReach;
  const replyTally = deps.replyTally;
  const linkKinds = { hidden: () => deps.linkKindsHidden() };
  const readRunsSuspended = deps.readRunsSuspended;
  const screens = { view: () => deps.screensView(), screen: () => deps.screensScreen() };
  const rowDay = deps.rowDay;
  const threadPresence = { any: () => deps.threadPresenceAny() };
  const channelDirectory = { channels: () => deps.channelDirectoryChannels() };
  const endFilterWalk = deps.endFilterWalk;
  const readerActed = deps.readerActed;
  const pullToRefresh = { fingerDown: () => deps.pullFingerDown() };
  const sideCardsShown = deps.sideCardsShown;
  const layoutShown = { columns: () => deps.layoutColumnsShown() };
  const lastPane = { current: () => deps.lastPaneCurrent() };
  const sidePane = deps.sidePaneValue;
  const repliesWalks = deps.repliesWalks;
  const serverSearchOwner = deps.serverSearchOwner;
  const serverSearchNow = () => deps.serverSearchOwner.state();
  const gathering = deps.gathering;
  const serverFacts = { tokenScope: () => deps.serverFactsTokenScope() };
  const stopSearchFurther = () => deps.gathering.stop();
  const searchFurtherRunning = deps.searchFurtherRunning;
  const serverCopyOpen = deps.serverCopyOpen;
  const historyReadToStart = deps.historyReadToStart;
  const keepingCardPlace = deps.keepingCardPlace;
  const api = deps.api;
  const channelName = deps.channelName;
  const jumpToMessageLink = deps.jumpToMessageLink;
  const messageBody = deps.messageBody;
  const heldMessagesById = deps.heldMessagesById;
  const markSearchHits = deps.markSearchHits;
  const searchParsed = deps.searchParsed;
  const pinsView = () => ({ only: deps.pinsOnly() });
  const replyJumpTicket = { current: () => deps.replyJumpCurrent() };
  const SERVER_SEARCH_REASONS: Record<string, string> = {
    no_cache: "it keeps no copy",
    not_kept: "it keeps no copy of this channel",
    unverified: "its account is still being checked",
    suspended: "the chat service refused its credential",
    in_doubt: "access to this channel is in doubt",
    read_scope: "this device holds the read-only token",
  };
  let disposed = false;
  void disposed;

// `#3469`: the toggle is in every search key — the columns', the server's and the cards'
// replies walk alike — so a walk or a growth started under one flag is no longer the
// search on screen under the other, and the server is asked again rather than standing
// on an answer that examined a different set of messages.
const systemShown = () => (deps.systemShown ? deps.systemShown() : false);
const configApplied = () => (deps.configApplied ? deps.configApplied() : true);
const searchKey = () => JSON.stringify([filterKey(), searchField.open() ? searchIdentity(searchField.query()) : null, searchField.open() && searchField.links(),
  searchField.linksUrlsOnly?.() || false, searchField.linksIncludeText?.() || false,
  [...linkKinds.hidden()], authorChoosing(), Boolean(deps.unreadOnly?.()), readModes.mode(), systemShown()]);

/**
 * Whether the step back of the column being worked on offers to search further back: a filter choosing
 * rows over a list of the channel's messages with older history, and not over the Pinned list. Not on a
 * chat service without threads under Hide read, whose list is a read of its own (`loadTodo`), where the
 * empty sentence says how out instead.
 */

function searchOffered() {
  return readRunsSuspended() && screens.view() === "discord" && selection().view !== "threads" && !pinsView().only &&
    olderPages().moreAbove === true && !(readModes.hiding() && !providerFacts.threading()) && (!columnWork.side() || sideShowing()) &&
    !olderOutsideDates();
}

/**
 * `#2425` follow-up (liaison): whether everything older than the column's oldest loaded message
 * lies before the search's own date window, so a search further back could only answer empty.
 * Then nothing is offered to search there; the control says why instead.
 */
function olderOutsideDates(): boolean {
  const from = deps.searchWindowFromMs?.() ?? null;
  if (from === null || !searchField.open()) return false;
  const sent = oldestLoadedMs();
  return sent !== null && from >= sent;
}

/** The view a column shows, as a sentence names it. */

function channelViewWords() {
  if (!providerFacts.threading()) return "this channel";
  return selection().view === "thread" ? "this thread" : selection().view === "flat" ? "All" : "Main";
}

/**
 * When the oldest message loaded in the column being worked on was sent, in milliseconds, or null.
 * `#2504 search-ask-floor-counts-cards`: a row the list holds, never a server hit placed among them (a far
 * result card, another channel's quote): those are drawn as message rows but not loaded. Counted as loaded,
 * the oldest far card set the server's next ask floor when the view has no gaps (`serverAskBelowMs`), so a
 * refined word asked only below the oldest card, and every older match went; it also named the card's
 * minute in "Search before …", in "outside your dates" (`olderOutsideDates`) and in "Searched … back to …".
 */

function oldestLoadedMs() {
  for (const row of el("discord-log").children) {
    if (!isMessageRow(row) || row.hasAttribute(SERVER_HIT_MARK)) continue;
    if (rowDay(row) !== null) return rowSentMs(row);
  }
  return null;
}

// --- how far back, with no gaps -------------------------------------------------------------------
//
// `#578 search-status-clarity`. The owner, 2026-10-27, of "Nothing in the 82 messages loaded so far,
// back to yesterday": "It doesn't explain what are these 82 messages loaded. Is that a dense
// chronological history from time T0-present? Or just whatever random sparse set we have loaded? I
// think a dense suffix of messages is the easiest to reason about. You could even say that we have 'X
// messages back to DATETIME with no gaps, plus Y scattered messages before that.'" So the channel's
// summary, the sentence over a search that matched nothing, and what a walk further back found all say
// it in those terms, from one account of the list (`historyReach`), to the minute: a day alone did not
// move when a press brought fifty more messages of the same day, and the owner saw "THE SAME button".
//
// A STRETCH WITH NO GAPS IS ONE THE READS PROVED. Where the chat service has threads, the view's cover
// in the channel's store says how far back its pages reach (`coverView`): each step back is read from
// the cursor the one before it handed over, and a newest read that reaches down into what an earlier
// read carried joins it. One that does not — the page was away while more than a page of messages
// arrived — leaves a gap the rows do not show, and the cover keeps where it is (`cover.dense`): the
// messages above it are the stretch, and those below are SCATTERED. Without threads, the plain page's
// newest read does the same (`PlainReach.gapFrom`). Rows saved on this device that no read has checked claim
// no stretch at all, nor does a list no read has said anything of.
//
// ALL ON A CHAT SERVICE WITH THREADS IS TOP-LEVEL MESSAGES FIRST. Its pages hold every top-level message
// and, on Slack, the replies of at most ten of their threads; and a reply posted since in a thread
// started further back is in no page of the stretch. So All claims its top-level messages, and says of
// the threads started in the stretch how many it holds every reply of (`exactReplyCount`): "every
// top-level message back to Oct 26, 3:14 PM (no gaps), and every reply in 20 of their 31 threads". It
// is whole only when it reaches the start and holds every reply of every thread: the "112 messages …
// all of it is loaded" the owner was shown on 2026-10-25 was the start of the top-level messages alone
// (`#521 server-side-search`, its Phase 0).
//
// WHERE: the search runs in this browser, over what is loaded, and a walk further back fetches older
// messages from the chat service through the server. The server's own search of its message cache,
// and the chat services' search, are designed in `#521 server-side-search` and not built, so nothing
// here says either searched.

/**
 * Without threads: the instant below which the rows loaded are scattered, and whether the rows on screen
 * were drawn from this device with no read landed since (web/src/core/channels `createPlainReach`, `#624
 * voice-page-modularity`).
 */

function historyReach(): { total: number; proven: boolean; saved: boolean; dense: number; scattered: number; from: number | null; start: boolean; whole: boolean; topLevel: boolean; threads: number; full: number } {
  // `#2435`: a placed server result (`data-server-hit`) is not part of what this browser holds and
  // searched: counted here it read as "plus 4 scattered older ones" beside "None match", over the
  // very cards that match.
  const rows = [...el("discord-log").children].filter((row) => isMessageRow(row) && !row.hasAttribute("data-absorbed") &&
    !row.hasAttribute(SERVER_HIT_MARK));
  const weight = (row: Element) => Math.max(1, idsOf(row).length);
  const total = rows.reduce((sum, row) => sum + weight(row), 0);
  // A channel with no thread at all has nothing in All but its top-level messages.
  const topLevel = providerFacts.threading() && selection().view === "flat" && threadPresence.any();
  /** @type {HistoryReach} */
  const reach = { total, proven: false, saved: false, dense: 0, scattered: total, from: null as number | null, start: false,
    whole: false, topLevel, threads: 0, full: 0 };
  /** @type {number | null} below this instant, a row is scattered */
  let floor: number | null = null;
  if (providerFacts.threading()) {
    const cover = channelStore.current().channel === String(selectedChannelId()) ? channelStore.current().views.get(viewKey()) : undefined;
    if (!cover) return reach;
    // Saved on this device and not read since: what it held when saved, and nothing it may have missed.
    reach.saved = !cover.live;
    const gap = Number.isFinite(cover.dense) ? cover.dense : null;
    if (cover.more === false && gap === null) reach.start = true;
    else if (reach.saved) floor = -Infinity;
    else if (gap !== null) floor = Number.isFinite(cover.floor) ? Math.max(gap, cover.floor as number) : gap;
    else if (cover.more === true && Number.isFinite(cover.floor)) floor = cover.floor;
    else return reach;
  } else {
    // Hide read's own list is a to-do list, not a stretch of the channel (`loadTodo`).
    if (readModes.hiding() || olderPages().moreAbove === undefined) return reach;
    // Drawn from this device: what was saved, and nothing it may have missed since.
    reach.saved = plainReach.saved();
    if (plainReach.gapFrom() !== null) floor = plainReach.gapFrom();
    else if (olderPages().moreAbove === false) reach.start = true;
    else floor = -Infinity;
  }
  reach.proven = !reach.saved;
  reach.scattered = 0;
  const tally = topLevel ? replyTally() : null;
  for (const row of rows) {
    const sent = rowSentMs(row);
    // A row whose time does not read is one the reads brought all the same, and counted with them.
    if (floor !== null && sent < floor) {
      reach.scattered += weight(row);
      continue;
    }
    reach.dense += weight(row);
    if (Number.isFinite(sent) && (reach.from === null || sent < reach.from)) reach.from = sent;
    if (!tally) continue;
    for (const message of rowMessages(row)) {
      const id = threadOf(message);
      if (!id || !message.thread || message.thread.is_root !== true) continue;
      const count = exactReplyCount(id, message, tally);
      if (count === 0) continue;
      reach.threads += 1;
      const entry = tally.threads.get(id);
      if (count !== null && (entry ? entry.held : 0) >= count) reach.full += 1;
    }
  }
  reach.whole = reach.start && reach.full === reach.threads;
  return reach;
}

/** The chat service the channel on screen is read from, as a sentence names it: "Slack", or "the chat service". */

function serviceWords() {
  return deps.chatServiceOf(selectedChannelId());
}

/** What the last walk in the column being worked on found, under its control, until the search changes. */

function renderSearchOlderNote() {
  const note = el("search-older-note");
  const held = columnWork.active().searchNote;
  if (held && held.key !== searchKey()) columnWork.active().searchNote = null;
  const current = columnWork.active().searchNote;
  const said = current ? current.text : "";
  setTextIfChanged(note, said);
  if (note.hidden !== (said === "")) note.hidden = said === "";
}

/**
 * Whether walk `walk` in `column` is still the reader's: the same search, the same list, no jump since,
 * no filter change's walk back, and in the right column a thread still showing. Asked in that column.
 */

function searchWalkHolds(walk: SearchWalk, column: OlderWalkColumn): boolean {
  // The capture beside the ticket and key (`#3469`): an unnoticed
  // swap moved none of them, and asking it here is what notices one
  // at every step, wait and landing this walk already guards.
  return (!walk.stands || walk.stands()) && !walk.ended && column.searchWalk === walk && searchKey() === walk.key &&
    channelContextKey() === walk.context && replyJumpTicket.current() === walk.ticket && !filterChanges.walking() &&
    (column !== columns.side || sideShowing());
}

/**
 * End `column`'s walk where it is, saying nothing of it: the read on the wire is aborted, and its
 * control says what it says with no walk. The walk's promise, to wait for, or null with none.
 *
 * @param {ColumnFields} column
 */

function endSearchWalk(column: OlderWalkColumn): Promise<void> | null {
  const walk = column.searchWalk;
  if (!walk) return null;
  walk.ended = true;
  column.searchWalk = null;
  if (walk.controller) walk.controller.abort();
  inColumn(column, renderOlderControl);
  return walk.promise;
}

/**
 * End the walk in either column, and the cards' (`endRepliesWalk`): something else is about to read
 * older pages, or move the reader.
 */

function endSearchWalks() {
  endSearchWalk(columns.main);
  endSearchWalk(columns.side);
  endRepliesWalk();
}

/**
 * Count what `walk` has found so far in the column being worked on: the messages, in shown rows, of the
 * rows above every row that was loaded when it started — the rows it prepended — and how many messages
 * those rows hold in all. A live arrival, or a poll, lands below them, and is never counted.
 */

function countSearchWalk(walk: SearchWalk): void {
  const rows = [...el("discord-log").children].filter(isMessageRow);
  let found = 0;
  let arrived = 0;
  for (const row of rows) {
    const ids = idsOf(row);
    if (ids.some((id) => walk.held.has(id))) break;
    arrived += ids.length;
    if (rowShown(row)) found += ids.length;
  }
  walk.found = found;
  walk.arrived = arrived;
}

/**
 * What a walk that has ended says under its control: see the head of this section, and
 * web/src/present/notices `searchWalkWords`, which says why it always says something; from this page's
 * service name, budget and oldest row.
 *
 * @param {any} walk
 * @param {string} reason
 * @param {unknown} [failure] what the read that failed threw, with `reason` "failed"
 */

function searchWalkNote(walk: SearchWalk, reason: string, failure: unknown = null): string {
  return searchWalkWords(walk, reason, {
    service: serviceWords(),
    budgetSeconds: Math.round(SEARCH_OLDER_MS / 1000),
    oldest: oldestLoadedMs(),
    viewWords: () => channelViewWords(),
    failure: () => failureWords(failure),
  });
}

/**
 * Search further back in the column being worked on: read older pages until the bounds at the head of
 * this section stop it, and say what it found. Does nothing where the step back does not offer it.
 */

function searchOlder() {
  const stands = deps.captureCredential?.() ?? (() => true);
  if (!stands()) return Promise.resolve();
  if (!searchOffered() || columnWork.active().searchWalk || (filterChanges.walking() && !columnWork.side())) return Promise.resolve();
  const column = columnWork.active();
  // `#229 desktop-two-column`. The column the walk is in, which its work after every wait is done in.
  const steps = columnSteps();
  // One at a time on the page: a walk in the other column ends, and is waited for, so two reads never
  // overlap; so does the cards' (`searchReplies`). A filter change's walk back gives way, and the tap is
  // the reader's act in the list.
  const others = [endSearchWalk(column === columns.main ? columns.side : columns.main), endRepliesWalk()]
    .filter((one): one is Promise<void> => one !== null);
  endFilterWalk();
  readerActed();
  const area = el("scroll-area");
  const chip = el("load-older");
  // The walk starts with its control in view: older matches arrive under it, and that is where the
  // reader should be looking — not far down a list of matches, nor still in the search field.
  if (chip.getBoundingClientRect().top < area.getBoundingClientRect().top) deps.toPosition(area, 0);
  const walk: SearchWalk = {
    key: searchKey(),
    context: channelContextKey(),
    ticket: replyJumpTicket.current(),
    held: new Set([...el("discord-log").children].flatMap(idsOf)),
    pages: 0,
    // The steps that landed, Main's own newest page among them (`walkCursorOwed`): what a stopped walk read.
    read: 0,
    cursorRead: false,
    found: 0,
    arrived: 0,
    started: Date.now(),
    controller: typeof AbortController === "function" ? new AbortController() : null,
    stopping: false,
    ended: false,
    // The control holds still while the walk runs (`captureScroll`), until the reader moves it.
    anchored: true,
    chipTop: chip.getBoundingClientRect().top,
    promise: /** @type {Promise<void> | null} */ (null),
    stands,
  };
  column.searchWalk = walk;
  columnWork.active().searchNote = null;
  renderOlderControl();
  renderJumpNewest();
  walk.promise = (async () => {
    let reason = "done";
    /** @type {unknown} what the read that failed threw */
    let failure = null;
    try {
      if (others.length > 0) {
        steps.pause();
        await Promise.all(others.map((one) => one.catch(() => {})));
        steps.resume();
      }
      let last = 0;
      // `#2843`: waiting on the server's walk is not the reader's fetching budget.
      let pendingMs = 0;
      while (walk.pages < SEARCH_OLDER_PAGES) {
        if (!searchWalkHolds(walk, column) || walk.stopping) break;
        if (olderPages().moreAbove !== true) {
          reason = "start";
          break;
        }
        if (!olderPages().cursor && !walkCursorOwed() && olderPages().step === null) {
          // Older history said to exist, and no cursor to reach it by: said, never a page that was not read.
          if (walk.pages === 0 && !walk.cursorRead) reason = "nowhere";
          break;
        }
        if (walk.pages > 0 && Date.now() - walk.started - pendingMs + last > SEARCH_OLDER_MS) {
          reason = "budget";
          break;
        }
        // A finger on the glass holds the next page, as it holds a step back (`maybeLoadOlder`).
        while (pullToRefresh.fingerDown() && searchWalkHolds(walk, column) && !walk.stopping) {
          steps.pause();
          await new Promise((resolve) => setTimeout(resolve, PULL_WAIT_MS));
          steps.resume();
        }
        if (!searchWalkHolds(walk, column) || walk.stopping) break;
        // Main drawn from All's cover takes its first step from its own newest page (`walkCursorOwed`),
        // which is no older page, and is not counted as one; once, for the cursor the walk goes on from.
        // What older messages it brings are counted as found like any others.
        const owed = olderPages().step === null && !olderPages().cursor && walkCursorOwed();
        if (owed && walk.cursorRead) break;
        walk.cursorRead = walk.cursorRead || owed;
        renderOlderControl();
        const cursor = olderPages().cursor;
        // `#2843`: a step the server answers pending (its one walk fetching
        // the rows, `loadOlder` recording `pendingAt`) is no page and spends
        // none of the budget. The walk waits where it is — the `older` event
        // or the step's own recheck retakes it — and counts the page only
        // once it lands. A backed-off step (`failedAt`) fails the walk
        // rather than ending it as done. Bounded, and Stop or a change of
        // search ends the wait.
        let landed = false;
        let waitingSince: number | null = null;
        while (!landed) {
          const began = Date.now();
          const step = loadOlder(walk.controller ? walk.controller.signal : undefined);
          steps.pause();
          try {
            await step;
          } finally {
            steps.resume();
          }
          if (!owed) last = Date.now() - began;
          // A step Stop aborted ends quietly, and brought nothing.
          if (walk.controller && walk.controller.signal.aborted) break;
          if (!searchWalkHolds(walk, column) || walk.stopping) break;
          if (owed || cursor === null) {
            landed = true;
            break;
          }
          if (olderPages().failedAt === cursor && olderPages().cursor === cursor) {
            throw new Error("the server's walk back failed and it is backing off");
          }
          if (olderPages().pendingAt !== cursor) {
            landed = true;
            break;
          }
          waitingSince = waitingSince === null ? Date.now() : waitingSince;
          while (olderPages().pendingAt === cursor ||
              (olderPages().inFlight && olderPages().cursor === cursor && olderPages().failedAt !== cursor)) {
            if (Date.now() - waitingSince > SEARCH_PENDING_WAIT_MS) {
              throw new Error("the older messages are still being read");
            }
            steps.pause();
            await new Promise((resolve) => setTimeout(resolve, SEARCH_PENDING_POLL_MS));
            steps.resume();
            if (!searchWalkHolds(walk, column) || walk.stopping) break;
          }
          pendingMs += Date.now() - waitingSince;
          waitingSince = Date.now();
          if (!searchWalkHolds(walk, column) || walk.stopping) break;
          if (olderPages().failedAt === cursor && olderPages().cursor === cursor) {
            throw new Error("the server's walk back failed and it is backing off");
          }
          // Landed behind the event or recheck: the cursor moved, or history
          // ended. Still at the same cursor with nothing in flight, the
          // retake brought no answer, so this walk asks the step itself.
          landed = olderPages().cursor !== cursor || olderPages().moreAbove !== true;
        }
        if (!landed) break;
        if (!owed) walk.pages += 1;
        walk.read += 1;
        if (!searchWalkHolds(walk, column) || walk.stopping) break;
        countSearchWalk(walk);
        // `#2503`: the far cards' seams stand against what the list holds now (`placeHitsForWalk`).
        if (column === columns.main) inColumn(columns.main, placeHitsForWalk);
        // How many have come so far, on the control (`searchWalkProgress`).
        renderOlderControl();
        if (walk.found >= SEARCH_OLDER_HITS) break;
      }
      if (walk.stopping) reason = "stopped";
      else if (reason !== "budget" && olderPages().moreAbove === false && walk.pages > 0) reason = "start";
    } catch (error) {
      if (!stands() || walk.ended || walk.stopping || (walk.controller && walk.controller.signal.aborted)) {
        reason = walk.stopping ? "stopped" : "done";
      } else {
        reason = "failed";
        failure = error;
        // The failure itself is reported where every failed read is; this says the search stopped, and
        // the note under the control says why, until the search changes (`searchWalkNote`).
        setStatus("Could not search further back — try again.");
        throw error;
      }
    } finally {
      if (column.searchWalk === walk) {
        // A page that landed as Stop was pressed is counted with the rest. A walk another list or
        // another search has taken over from says nothing there.
        let holds = searchWalkHolds(walk, column);
        if (holds) countSearchWalk(walk);
        // `#2503`: and after a last step that Stop cut short before the loop placed for it.
        if (holds && column === columns.main) inColumn(columns.main, placeHitsForWalk);
        // `#3469`: asked again after the placement, never cached across it.
        // Measuring the far seams starts reads whose capture can notice
        // another tab's replacement and run the whole forget nested inside
        // the placement, and the cached answer then wrote this walk's note
        // back over the clear. The record goes only while it's still this
        // walk, for the same reason.
        holds = holds && column.searchWalk === walk && searchWalkHolds(walk, column);
        if (column.searchWalk === walk) column.searchWalk = null;
        const text = holds ? searchWalkNote(walk, reason, failure) : "";
        column.searchNote = text ? { key: walk.key, text } : null;
        const write = () => {
          renderOlderControl();
          // The empty sentence's count and day, held while the walk read, now said once.
          applySearch();
        };
        // Under a control that held still, the note simply opens under it; under a reader who moved
        // away, their place is kept.
        if (!stands()) return;
        if (walk.anchored || area.scrollTop === 0) write();
        else preservingScroll(write, "other");
      }
      steps.pause();
    }
  })();
  return walk.promise;
}

/** Stop `column`'s walk at the end of the read on the wire, which is aborted; its control says "Stopping…". */

function stopSearchWalk(column: OlderWalkColumn): void {
  const walk = column.searchWalk;
  if (!walk || walk.stopping) return;
  walk.stopping = true;
  if (walk.controller) walk.controller.abort();
  inColumn(column, renderOlderControl);
}

/**
 * The step back pressed, in the column being worked on: Stop while a walk for the search is under way
 * (not in its first moments, which are the same tap again), the search further back while it offers
 * that, and else one step back, as ever.
 */

function olderControlPressed() {
  const walk = columnWork.active().searchWalk;
  if (walk) {
    if (Date.now() - walk.started >= SEARCH_OLDER_TAP_MS) stopSearchWalk(columnWork.active());
    return undefined;
  }
  if (searchOffered() && !(filterChanges.walking() && !columnWork.side())) return searchOlder();
  return loadOlder();
}

/**
 * Enter in the search field: search further back in the column holding the keys while the right
 * column shows a thread, else the left; nothing where its step back does not offer that. Whether a
 * walk began.
 *
 * Over the cards, their threads' older replies (`searchReplies`) instead: across the window as the
 * thread list, where Main behind it is out of sight; and in two columns with the keys in the cards, or
 * where Main has nothing older to search.
 */

function searchOlderFromField() {
  if (sideCardsShown()) {
    const left = layoutShown.columns() && inColumn(columns.main, () => searchOffered() && columns.main.searchWalk === null);
    const cards = !left || lastPane.current() === sidePane;
    // The cards' walk under way is not the left column's to end.
    if (cards && repliesWalks.current() !== null) return false;
    if (cards && repliesSearchOffered()) {
      guardQuietly(searchReplies)();
      return true;
    }
    if (!left) return false;
  }
  const column = sideShowing() && lastPane.current() === sidePane ? columns.side : columns.main;
  if (!inColumn(column, () => searchOffered() && column.searchWalk === null)) return false;
  guardQuietly(() => inColumn(column, searchOlder))();
  return true;
}

// --- the server's copy, searched (`#605`, `#607` and `#608 server-side-search`) ----------------------
//
// The owner, 2026-10-27: search the server's own copy first; upstream search is deferred, so the line
// says "no upstream search"; and it says exactly what was searched — "No upstream search · this page:
// back to DATE · server: back to DATE (complete / still expanding) · N messages searched". Hits the
// server holds older than what this page has loaded come alone (question 9), each with "Show in
// channel", the in-app jump (`#543`); "All channels" widens the server's search to every channel the
// server answers for (question 8; the current channel by default).
//
// THE SERVER ANSWERS ONLY FROM WHAT IT MAY HAND OUT. Its copy is searched under the rules a served read
// keeps (src/server_search.rs): a channel it may not answer for says why, and the line says so rather
// than claiming a search that did not happen. The page asks only where client-config says a copy is
// open, and it asks once per search, a moment after the typing pauses; a change of search, channel or
// the box asks again, and an answer to an older question is dropped.

// The search sent to the server — its key, ticket, hits, scopes, how much it examined and where it
// resumes, the rest it waits for (SERVER_SEARCH_DELAY_MS), and whether it covers every channel
// (`#search-all-channels`, for this page's life) — is web/src/core/search's
// (`createServerSearch`, `#624 voice-page-modularity`); which search is on screen, its request and
// drawing what came back are here.

function serverSearchKeyNow() {
  if (!searchField.open() || screens.screen() !== "main" || screens.view() !== "discord" || !searchTyped(searchField.query())) return "";
  const channel = String(selectedChannelId() || "");
  if (!channel) return "";
  // `#2251`: a thread view asks the server differently (no floor: see
  // `serverAskBelowMs`), so its search is another ask; entering or leaving a
  // thread asks once. Moving between threads keeps the one answer.
  return JSON.stringify([serverSearchOwner.allChannels() ? "*" : channel, searchIdentity(searchField.query()),
    systemShown(), ...(threadScoped() ? ["thread"] : [])]);
}

/** `#2251 vibe-talk-search-current-view-scope`: whether the search is scoped
 * to the thread on screen (a thread view in the main column). */
function threadScoped(): boolean {
  return selection().view === "thread" && Boolean(selection().threadId);
}

/**
 * `#2251`: where the server's search of this channel starts below. Main and
 * All ask only below their oldest loaded row (the rows above are searched
 * here). A thread view asks from the newest: its rows are one thread's, so
 * the rest of the channel — main and the other threads, the offers under
 * the bar — would otherwise be asked only below the thread's own oldest row,
 * and every newer match there missed.
 */
function serverAskBelowMs(): number | null {
  if (threadScoped()) return null;
  // `#2426` R4 (review 2c99 item 6): with islands below the newest stretch (a link's, a kept search
  // hit's), the server is asked below that stretch's oldest row, so the history in the gaps is searched
  // too; the held islands' own rows are not drawn twice (`serverFreshHits`).
  const gaps = deps.viewGaps ? deps.viewGaps() : [];
  const newest = gaps.reduce<number | null>((best, gap) => (best === null || gap.newerMs > best ? gap.newerMs : best), null);
  const oldest = oldestLoadedMs();
  return newest !== null && (oldest === null || newest > oldest) ? newest : oldest;
}

/**
 * `#2269 vibe-talk-search-reach-sentence-beside-server-hits`: whether the server's search answered
 * the words on screen over this channel's whole history -- so "this search does not reach yet"
 * would be false beside its hits. True only for an answer to this very search (its key), back
 * (not pending), not failed, nothing left to fetch (no resume, overall or for the channel), with
 * this channel's copy searched and held whole (`scope.whole`, `#595 cache-full-history`). Any
 * other state -- the copy closed, the ask refused or failed, the answer still on its way, or one
 * that stopped short -- leaves the browser's own search the only one that answered.
 */
function serverAnsweredWholeHistory(): boolean {
  if (!serverCopyOpen()) return false;
  const key = serverSearchKeyNow();
  const now = serverSearchNow();
  if (key === "" || key !== now.key || now.loading || now.failed !== "" || now.resume !== null) return false;
  const channel = String(selectedChannelId() || "");
  const scope = now.scopes.find((one) => String(one.channel.id) === channel);
  // `#2962`: a saved copy searched while its account is still being checked
  // may be whole as saved, but it is not the channel's whole history now.
  return scope !== undefined && scope.state === "searched" && scope.whole === true && scope.stale_serve !== true &&
    (scope.resume_below_ms === undefined || scope.resume_below_ms === null);
}

/**
 * Ask the server again if the search wanted has changed since it was last asked: after every pass of
 * the search in the left column, and when All channels is ticked. Cheap when nothing changed.
 */

/** The scope the placed server hits were last drawn for (`#1786`). */
let placedScopeKey = "";



/** `#1913`: the typing-fast pass's note that the words changed: retire the chips the answered
 * query earned (see `hideBucketChips`). The server ask itself stays with the full pass. */
function retireStaleBuckets(loadedHits?: number): void {
  const key = serverSearchKeyNow();
  if (key !== "" && key !== serverSearchNow().key) {
    hideBucketChips();
    reserveHeadRoom(loadedHits === undefined ? searchedLoadedHits() : loadedHits);
  }
}

/** `#2256`: how many loaded messages the last full pass found for the words in the field (the
 * fold's loaded half, before the bucket gate). */
function searchedLoadedHits(): number {
  const loaded = columns.main.searched?.buckets;
  return loaded ? loaded.main + loaded.threads + loaded.transcripts : 0;
}

/**
 * `#2256 vibe-talk-search-head-room-no-shift` (owner 370): a change at the head or the foot of the
 * list that the reader's search makes (the chip panel's head room, the server line at the foot)
 * keeps the row being read where it stands. Scrolled into the list, the change goes through the
 * scroll owner's user-caused hold, which keeps the row by its top even at the foot (`#2230`: what
 * lands below the reader is seen past its bottom edge). At the very top there is no hold: the
 * change lands with the key's own relayout, so the first result lays out below the panel's room
 * and never under the panel (`#2254`).
 *
 * `#3508 mobile-thread-list-blank`: that hold is Main's alone, and Main
 * isn't the only list this room moves. In Main the room is padding inside
 * `#scroll-area`, so holding a row absorbs it; over the thread list the
 * same room is `#side-column`'s top padding (20-desktop-regime.css),
 * outside `#side-scroll` entirely, so the list's window itself slides
 * and shrinks while its scroll position never changes. Measured at
 * 465px, counts that wrapped the chips onto a second row carried a
 * scrolled card 46.4px down the screen while the hidden Main behind it
 * absorbed the correction. Every caller here can do that — the measured
 * rows, the room first reserved or dropped, the long count's line
 * (`#3506 mobile-search-unread-only`, through `writeSearchCount`), and
 * the server line at Main's foot, whose change simply won't move the
 * cards — so the cards are held here, once, beside Main rather than instead of it: Main stays
 * laid out behind the list and its reader's place is still real.
 *
 * The hold is in viewport coordinates, because it has to be.
 * `keepingCardPlace` stores a card's offset inside its scroller, and a
 * window and a card that slide together keep that offset exactly, so
 * it would measure no move and write nothing. What stands in for the
 * cards is the first of `#side-scroll`'s children with a box — the
 * cards' list, or a thread open in the column — since a change outside
 * the scroller moves everything in it by the one amount.
 *
 * Measuring what that content did after the change, rather than pricing
 * the padding, is what makes the ends come out right. At the foot a
 * room that shrinks is absorbed by the browser's own clamp and the
 * content doesn't move, so the delta reads nothing and nothing counts
 * the clamp twice; a room that grows there leaves the reader a chip row
 * above the newest card, and the delta is exactly what returns them.
 * Two columns carry no bucket padding on the side column at all, so the
 * delta is nothing there too, and a list laid out behind Transcripts
 * keeps its cards' place because hidden isn't unlaid-out. At the very
 * top the cards get no hold either, as Main's don't, and near it a room
 * that shrinks by more than the reader had scrolled clamps at the top:
 * that's the list's own end, not a place anyone can keep. The
 * correction is synchronous and nothing settles after it — the foot
 * keeper watches the content's size, which padding outside the
 * scroller never changed, and the watchers that do see this list
 * resize only fit the room past its foot and redraw its jump.
 */
function holdingHeadChange(mutate: () => void): void {
  // The left screen's own list by id, never the column being worked on:
  // `el("scroll-area")` is this same element inside the side column, and
  // measuring after the hold below is what keeps that case honest too,
  // since a change that hold already absorbed reads as no move here.
  const side = leftEl("side-scroll");
  let held: { node: HTMLElement; top: number } | null = null;
  if (side.scrollTop > 0) {
    for (const child of side.children) {
      if ((child as HTMLElement).hidden || typeof child.getBoundingClientRect !== "function") continue;
      const rect = child.getBoundingClientRect();
      if (rect.height > 0) {
        held = { node: child as HTMLElement, top: rect.top };
        break;
      }
    }
  }
  if (el("scroll-area").scrollTop <= 0) {
    mutate();
  } else {
    if (deps.beginUserChange) deps.beginUserChange();
    preservingScroll(mutate, "other");
  }
  if (held === null) return;
  const now = held.node.getBoundingClientRect();
  // The owner skips a write that wouldn't move the list (`#2066`), so a
  // change the cards never felt costs this one measurement and no more.
  if (now.height > 0) deps.nudge(side, now.top - held.top);
}

/**
 * `#2256`: the head room for the chip panel is decided at the KEY that starts an answer, in the
 * same pass as the key's own filter, so the answer landing neither adds nor drops it under the
 * reader. Words with loaded hits will stand chips (the fold counts them while the answer loads),
 * so the room is reserved now; words with none drop a standing room now, with the rows the key
 * took away, instead of at the settle. Only where the server is asked at all (`serverCopyOpen`);
 * elsewhere the chips' own render decides it as before.
 */
function reserveHeadRoom(loadedHits: number): void {
  if (!serverCopyOpen()) return;
  const screenMain = el("screen-main");
  const want = loadedHits > 0;
  if (want === screenMain.hasAttribute("data-bucket-head")) return;
  holdingHeadChange(() => {
    if (want) screenMain.setAttribute("data-bucket-head", "");
    else screenMain.removeAttribute("data-bucket-head");
  });
}

/** `#1913`: take the bucket chips down while a new query's answer is pending, so the previous
 * query's counts never stand for the words now in the field. One hidden write per chip; the
 * fresh counts are drawn by `renderServerSearch` when the debounced answer lands. */
/** `#2283 vibe-talk-root-has-rules`. Any bucket chip standing, named on the screen beside
 * the row's own `hidden` writes (its only writers, here): the separator's rule reads it
 * there instead of re-searching the freshness anchor for a chip on every toggle. */
function markBuckets(on: boolean): void {
  el("screen-main").toggleAttribute("data-buckets", on);
}

/**
 * `#3508 mobile-thread-list-blank`: how many rows the bucket panel's chips
 * actually stand on, or null where this host lays nothing out for them.
 * The stylesheet sizes the head room from this (`data-bucket-rows`,
 * 09-to-do-view.css), because a breakpoint can't know it: the counts and
 * the phone's own font decide whether three chips share a line, and
 * guessing two rows at phone width left a whole row of blank space above
 * the thread list wherever they did, while larger type wrapped them to
 * three and the panel covered the heading instead. `#3506
 * mobile-search-unread-only`'s column regimes need the same measurement,
 * since a guess spread over every two-row column left a typed search at
 * 600px with 54px of nothing under a one-row panel.
 */
function bucketRows(): number | null {
  const row = el("search-bucket-row");
  if (row.hidden || typeof row.getBoundingClientRect !== "function") return null;
  const tops: number[] = [];
  for (const chip of row.children) {
    if ((chip as HTMLElement).hidden || typeof chip.getBoundingClientRect !== "function") continue;
    const rect = chip.getBoundingClientRect();
    if (!(rect.height > 0)) return null;
    if (!tops.some((top) => Math.abs(rect.top - top) <= 2)) tops.push(rect.top);
  }
  return tops.length > 0 ? Math.min(tops.length, 4) : null;
}

/** `#3508`: the measured rows onto the screen, held as a head change is; a line that didn't move writes nothing. */
function noteBucketRows(rows: number | null = bucketRows()): void {
  if (rows === null) return;
  const screenMain = el("screen-main");
  if (screenMain.getAttribute("data-bucket-rows") === String(rows)) return;
  holdingHeadChange(() => screenMain.setAttribute("data-bucket-rows", String(rows)));
}

function hideBucketChips(): void {
  const row = el("search-bucket-row");
  if (!row.hidden) row.hidden = true;
  markBuckets(false);
  for (const def of searchBucketDefs) {
    const chip = bucketChip(def.id);
    if (!chip) continue;
    if (!chip.hidden) chip.hidden = true;
    setTextIfChanged(chip, "");
  }
}

/** `#2354`: the search the reader last started in a thread (by opening the thread under it, or by
 * starting it there): the thread's context, the search's key and the reader-input stamp then. */
let threadSearchStart: { context: string; key: string; input: number } | null = null;

function noteThreadSearchStart(key: string): void {
  if (selection().view !== "thread" || key === "" || typeof deps.inputStamp !== "function") {
    threadSearchStart = null;
    return;
  }
  const context = channelContextKey();
  if (threadSearchStart === null || threadSearchStart.context !== context || threadSearchStart.key !== key) {
    threadSearchStart = { context, key, input: deps.inputStamp() };
  }
}

/** `#2354`: whether the server's answer now landing completes that search for the reader: the same
 * thread and search, and no scroll, touch or key of theirs since it was started. */
function answerCompletesThreadSearch(): boolean {
  const start = threadSearchStart;
  return start !== null && typeof deps.inputStamp === "function" && selection().view === "thread" &&
    start.context === channelContextKey() && start.key === serverSearchKeyNow() && start.input === deps.inputStamp();
}

function scheduleServerSearch() {
  const key = serverSearchKeyNow();
  // `#3469`: a standing query isn't asked until client-config applies for
  // the credential now held. The words are the reader's and survive a
  // replacement, while the forgotten owner holds no key, so any render
  // before the proof — the deferred full pass, the mark timer — used to
  // count the same query as a new search and send it under a token nothing
  // had proved. The gate returns before registering a non-empty key, and
  // before the scope and thread-start notes beside it, rather than merely
  // calling the copy closed: an owner holding the key with nothing asked is
  // the poisoned state itself, since the pass after the proof would see its
  // own key and never ask. That pass comes from the channel read sign-in
  // pays afterwards, so the query still gets asked exactly once. Gating on
  // the config rather than a known scope keeps an older server working,
  // because it says no scope at all and the page is meant to ask and read
  // the refusal. Closing the search (no key) still clears as it always has.
  if (key !== "" && !configApplied()) return;
  const stands = deps.captureCredential?.() ?? (() => true);
  if (key !== "" && !stands()) return;
  noteThreadSearchStart(key);
  // A gathering asked for elsewhere, or with the search closed, is no longer watched here; the
  // server's own bump clears itself once the walk reaches the channel's beginning.
  if (gathering.state().channel !== "" && (key === "" || !searchFurtherRunning())) stopSearchFurther();
  // `#1913` (liaison (B) on `#1899`): a new query retires the standing chips at once; their
  // counts described the last query, and the server's answer for this one is still to come.
  if (key !== "" && key !== serverSearchNow().key) {
    hideBucketChips();
    reserveHeadRoom(searchedLoadedHits());
  }
  serverSearchOwner.schedule(key, serverCopyOpen());
  // `#1786`: the same search in a new scope (another thread, another channel
  // view) partitions the same hits differently, and the view's redraw took
  // the placed rows away: draw them again for this scope. Scope changes are
  // the reader's acts, never keystrokes, so this stays off the typing path.
  const scope = key === "" ? "" : `${selection().view}:${selection().threadId || ""}:` +
    `${String(selectedChannelId() || "")}:${serverSearchOwner.allChannels()}:${cardFilterKey()}`;
  if (scope !== placedScopeKey) {
    placedScopeKey = scope;
    if (scope !== "" && stands()) renderServerSearch();
  }
}

/** This browser's time zone, which the server resolves `before:` and `after:` in. */

function serverScopeWords() {
  const serverSearch = serverSearchNow();
  if (serverFacts.tokenScope() === "read") return `server: not searched (${SERVER_SEARCH_REASONS.read_scope})`;
  if (!serverCopyOpen()) return "server: keeps no copy";
  if (serverSearch.failed) return `server: could not be searched (${serverSearch.failed})`;
  if (serverSearch.loading && serverSearch.scopes.length === 0) return "server: searching…";
  const scopes = serverSearch.scopes;
  if (scopes.length === 0) return "server: not searched yet";
  const searched = scopes.filter((scope) => scope.state === "searched");
  const more = serverSearch.resume !== null;
  if (serverSearchOwner.allChannels()) {
    const whole = searched.filter((scope) => scope.whole && scope.stale_serve !== true).length;
    const stale = searched.some((scope) => scope.stale_serve === true)
      ? " (saved copy; the account is still being checked)" : "";
    // Every channel searched reaches back at least as far as the NEWEST of their reaches, and only
    // when each one says how far it reached.
    const backs = searched.map((scope) => scope.searched_back_to_ms);
    const all = backs.length > 0 && backs.every((ms) => typeof ms === "number");
    const back = all ? `, all back to ${searchMomentWords(Math.max(.../** @type {number[]} */ (backs)))}` : "";
    const left = scopes.length - searched.length;
    return `server: ${searched.length} of ${scopes.length} channel${scopes.length === 1 ? "" : "s"}` +
      `${back}${more ? " so far" : ""}${whole > 0 ? `, ${whole} whole` : ""}${left > 0 ? `, ${left} not searched` : ""}${stale}`;
  }
  const scope = scopes[0] as SearchScope;
  if (scope.state !== "searched") {
    return `server: not searched (${SERVER_SEARCH_REASONS[scope.reason || ""] || "it could not answer"})`;
  }
  // `#2962`: never "(complete)" for a copy whose account is still being
  // checked after a restart: the results are the saved copy's, said as such.
  const state = scope.stale_serve === true ? " (saved copy; the account is still being checked)"
    : scope.whole ? " (complete)" : scope.expanding ? " (still expanding)" : "";
  if (typeof scope.searched_back_to_ms === "number") {
    return `server: back to ${searchMomentWords(scope.searched_back_to_ms)}${more ? " so far" : ""}${state}`;
  }
  // No stretch the server vouches it holds whole was searched to its end: say what was done.
  if (more) return `server: its newest part searched so far${state}`;
  return `server: all it holds searched, with gaps${state}`;
}

/** The line: what was searched, where, and how far back, in one sentence. */

function searchScopeLine() {
  const loaded = columns.main.searched ? columns.main.searched.loaded : 0;
  const from = oldestLoadedMs();
  const page = historyReadToStart() && historyReach().whole ? "this page: back to the first message"
    : from === null ? "this page: nothing loaded" : `this page: back to ${searchMomentWords(from)}`;
  // Over every channel the server searched this channel's newest too: counted once.
  const total = (serverSearchOwner.allChannels() && serverSearchNow().scopes.length > 0 ? 0 : loaded) + serverSearchNow().examined;
  return ["No upstream search", page, serverScopeWords(), searchFurtherWords(),
    `${total} message${total === 1 ? "" : "s"} searched`].filter((part) => part !== "").join(" · ");
}

/** One hit of the server's, alone: who, where, when, what it says, and the way to it in its channel. */

function serverHitNode(hit: Message): HTMLElement {
  const li = document.createElement("li");
  li.className = "server-hit";
  li.setAttribute("data-id", String(hit.id));
  li.setAttribute("data-channel", String(hit.channel_id));
  const meta = document.createElement("div");
  meta.className = "meta server-hit-meta";
  const who = document.createElement("span");
  who.className = "who";
  who.textContent = String(hit.author || "");
  meta.append(who);
  if (serverSearchOwner.allChannels()) {
    // The answer names every channel it searched, the one the page knows by the owner's name.
    const scope = serverSearchNow().scopes.find((one) => String(one.channel.id) === String(hit.channel_id));
    const where = document.createElement("span");
    where.textContent = `#${channelName(channelDirectory.channels().find((one) => String(one.id) === String(hit.channel_id)) ||
      (scope ? scope.channel : { id: hit.channel_id }))}`;
    meta.append(where);
  }
  const when = document.createElement("span");
  const at = Date.parse(hit.timestamp);
  when.textContent = Number.isNaN(at) ? "" : searchMomentWords(at);
  meta.append(when);
  if (hit.thread && hit.thread.is_root === false) {
    const reply = document.createElement("span");
    // `#1786 vibe-talk-search-scope-server-hits`. The thread's slug when known:
    // the filed `display_name` of its summary, else the root's own copy of it.
    const threadId = threadOf(hit);
    const summary = threadId ? channelStore.current().threads.find((one) => String(one.id) === threadId) : undefined;
    const slug = String((summary && summary.display_name) || hit.thread.display_name || "").trim();
    reply.textContent = slug ? `in thread ${slug}` : "in a thread";
    meta.append(reply);
  }
  // `#3469`: a quoted hit says what it is where it stands, another
  // channel's included, and at full strength — a hit carries no Done act of
  // its own, so the mark is the whole of what this surface owes. In this
  // channel a hit draws as a real card instead, and that card carries the
  // same mark from where it's built (`discordNode`), since no dress pass
  // reaches a placed hit.
  meta.append(systemChip());
  const show = document.createElement("button");
  show.className = "chip server-hit-show";
  show.setAttribute("type", "button");
  show.textContent = "Show in channel";
  show.addEventListener("click", () => guardQuietly(() => jumpToMessageLink({
    service: deps.chatServiceOf(String(hit.channel_id)),
    channel: String(hit.channel_id),
    message: String(hit.id),
    thread: hit.thread && hit.thread.is_root === false ? String(hit.thread.id) : null,
  }))());
  // As a row's parts are, so the search's marks find its words (`findableParts`).
  const body = document.createElement("div");
  body.className = "body";
  body.append(messageBody(hit));
  li.append(meta, body, show);
  dressSystemMark(li, systemKind(hit));
  markSearchHits(li, searchParsed(searchField.query()).terms);
  return li;
}

/** Whether the reader has tapped the server's line open (`#1762`). */
let serverExpanded = false;
/** The query identity the expanded view was opened for; a new one collapses it. */
let serverExpandedFor = "";

/** The server's hits this page does not already hold. */
function serverFreshHits(): Message[] {
  const serverSearch = serverSearchNow();
  const channel = String(selectedChannelId() || "");
  const held = heldMessagesById();
  const onScreen = onScreenMessageIds();
  if (threadScoped()) return threadScopeHits(serverSearch.hits, channel, held, onScreen);
  // `#1864 vibe-talk-whole-threads-no-duplicate-hits`: a hit whose real row
  // already stands in the timeline is not fresh, even when the store does
  // not hold it yet — the server-rendered first paint draws rows the store
  // has not folded, and drawing the hit again beside its own row showed
  // every hit twice.
  return serverSearch.hits.filter((hit) => !(String(hit.channel_id) === channel &&
    (held.has(String(hit.id)) || onScreen.has(String(hit.id)))));
}

/**
 * `#2251`: a thread view's hits beyond its own rows. The thread's rows are
 * the only ones on screen, so a message of main or of another thread is
 * never "already shown" there, held or not: the server's hits outside the
 * rows, plus every held message outside the thread that matches (the page's
 * own state; the server's copy can lag it), each once. These are what the
 * "in main" and "in other threads" offers count and, turned on, place.
 */
function threadScopeHits(hits: readonly Message[], channel: string, held: Map<string, Message>, onScreen: Set<string>): Message[] {
  const seen = new Set<string>();
  const out: Message[] = [];
  for (const hit of hits) {
    const id = String(hit.id);
    if (String(hit.channel_id) === channel && onScreen.has(id)) continue;
    seen.add(`${hit.channel_id} ${id}`);
    out.push(hit);
  }
  if (!deps.messageMatchesQuery) return out;
  const thread = String(selection().threadId);
  for (const message of held.values()) {
    const id = String(message.id);
    if (onScreen.has(id) || seen.has(`${channel} ${id}`)) continue;
    if (threadOf(message) === thread) continue;
    if (!deps.messageMatchesQuery(message)) continue;
    // A held message carries no channel of its own here: it is this channel's.
    out.push(message.channel_id ? message : { ...message, channel_id: channel } as Message);
  }
  return out;
}

// `#1786 vibe-talk-search-scope-server-hits`. The scope on screen: this thread in
// a thread view, else this channel. A fresh hit is in scope when it belongs to
// it; in-scope hits draw as normal cards in the timeline (a sparse simulation
// of loading further back: just those messages, placed by time), and the rest
// wait behind the chip under the search bar as quoted hits.

// `#1797 vibe-talk-search-bucket-toggles` (owner 145/146, refining `#1786`):
// the server's fresh hits fall into buckets — this thread, main, threads
// ("other threads" in a thread view) — and a row of toggle chips under the
// search bar, one per bucket with hits, says how many and whether they stand
// in the timeline. Enabled buckets interleave chronologically: the home
// bucket (this thread in a thread view, main elsewhere) as normal cards in
// this channel, the rest quoted. A thread root counts once, in main.

/** Which bucket toggles stand on, and the search identity they were set for. */
const bucketOn = new Map<string, boolean>();
let bucketsFor = "";
/** The screen the standing toggles were defaulted for. */
let bucketsView = "";

/** The screen the search is judged from, as the defaults table names it. */
function bucketView(): string {
  // `#1608`: searching from the Transcripts screen defaults its bucket on.
  if (deps.transcriptsOpen && deps.transcriptsOpen()) return "transcripts";
  return selection().view;
}

/**
 * Every bucket back to its default for this screen: on a new search (which
 * also clears outside supplies), and on a screen change under the same
 * search (the defaults table is per starting screen).
 */
function resetBuckets(identity: string, newSearch: boolean): void {
  bucketsFor = identity;
  const view = bucketView();
  bucketsView = view;
  for (const def of searchBucketDefs) {
    bucketOn.set(def.id, def.defaultOn(view));
    if (newSearch && def.source) def.source.clear();
  }
}

const bucketOnNow = (id: string): boolean => bucketOn.get(id) === true;

/** The bucket `hit` counts in, once only: this thread, else main for a root or an unthreaded message, else its thread's. */
function hitBucket(hit: Message): string {
  const tid = threadOf(hit);
  if (selection().view === "thread" && tid !== null &&
    String(hit.channel_id) === String(selectedChannelId() || "") &&
    tid === String(selection().threadId)) return "thread";
  if (!tid || (hit.thread && hit.thread.is_root === true)) return "main";
  return "threads";
}

const byHitTime = (a: Message, b: Message): number =>
  (Date.parse(a.timestamp) || 0) - (Date.parse(b.timestamp) || 0);

/** The grouping last built, and the answer state it was built from. */
let bucketHitsCache: { key: string; grouped: Map<string, Message[]> } | null = null;

/** Fresh hits per built-in bucket, oldest first in each. Built once per
 * answer state: `serverFreshHits` builds the held-message map and scans
 * every row on screen, and both the chip render and the fold asked for
 * the grouping per answer, paying that walk twice (search-typing-fast). */
/**
 * `#3506 mobile-search-unread-only`: whether a far hit is still
 * unread. This page's dismissal set only covers its window, so the server
 * names which of its hits you've dismissed, by channel, and they're judged
 * with the same `stillToDo` a loaded row is — noise and hidden empties
 * included. Another channel's hit isn't exempt: its scope named its marks
 * too. A channel no scope named them for (an older server, or one that
 * wasn't searched) can't prove a hit unread, so the hit doesn't stand
 * rather than standing as a guess. Local facts still count for this
 * channel: a message the page already holds is judged by the page, since a
 * thread view's offers include held messages no server answer has met yet,
 * and a read act this page wrote outranks the answer's marks either way.
 * That second one needs the ledger (`readWritten`), because the page's own
 * set can't tell a message put back here from one it never met: without
 * it a Done took its far card away, but the Undo beside it couldn't bring
 * the card back until a new search ran.
 *
 * One seam stays, and the issue says so plainly. This judges the hit
 * itself, where a loaded Main root also stands for its unread replies. A
 * far root you've dismissed whose replies don't match the words therefore
 * doesn't stand, even while those replies are waiting; the replies aren't
 * hits, and no scope names a thread's unread state. If a reply does match,
 * it stands as its own Threads hit.
 */
function hitUnread(hit: Message, held?: Map<string, Message>): boolean {
  if (!searchField.open() || !deps.unreadOnly?.()) return true;
  const channel = String(hit.channel_id);
  const here = channel === String(selectedChannelId() || "");
  if (here && (held?.has(String(hit.id)) || deps.readWritten?.(String(hit.id)))) {
    return !deps.stillToDo || deps.stillToDo(hit);
  }
  const dismissed = serverSearchNow().dismissed?.get(channel);
  if (!dismissed) return false;
  if (deps.stillToDo && !deps.stillToDo(hit, dismissed)) return false;
  if (!deps.stillToDo && dismissed.has(String(hit.id))) return false;
  return !here || !deps.stillToDo || deps.stillToDo(hit);
}

function bucketHits(): Map<string, Message[]> {
  const now = serverSearchNow();
  const key = `${now.ticket}|${now.hits.length}|${(now.transcriptHits || []).length}|` +
    `${String(selectedChannelId() || "")}|${columns.main.searched?.loaded || 0}|${el("discord-log").children.length}|` +
    // `#2251`: a thread view's offers read the held store and the thread.
    `${threadScoped() ? `${String(selection().threadId)}|${heldMessagesById().size}|${searchField.query()}` : ""}|` +
    cardFilterKey();
  if (bucketHitsCache && bucketHitsCache.key === key) return bucketHitsCache.grouped;
  const grouped = new Map<string, Message[]>();
  // `#2507` (liaison 1206): a hit in this channel stands as a card only when its row would pass the
  // page's own filters once loaded (Links, the author filter). One the filter would hide is not drawn
  // at all: no card, no seam, no count — so a growth never gives way to a row the filter hides.
  const passes = deps.cardFilter && deps.serverCardNode ? deps.cardFilter() : null;
  const channel = String(selectedChannelId() || "");
  const heldHere = threadScoped() ? heldMessagesById() : undefined;
  for (const hit of serverFreshHits()) {
    const id = hitBucket(hit);
    // `#3506`: before any card is built, so a read hit gets no card, no
    // seam and no count, in this channel or in another.
    if (!hitUnread(hit, heldHere)) continue;
    if (passes && String(hit.channel_id) === channel && !passes(placedCard(hit, id))) continue;
    const held = grouped.get(id);
    if (held) held.push(hit);
    else grouped.set(id, [hit]);
  }
  for (const hits of grouped.values()) hits.sort(byHitTime);
  bucketHitsCache = { key, grouped };
  return grouped;
}

/** How many hits each bucket holds, from the server's answer or its own supply. */
function bucketCounts(grouped: Map<string, Message[]>): Map<string, number> {
  const counts = new Map<string, number>();
  for (const def of searchBucketDefs) {
    counts.set(def.id, def.source ? def.source.count() : (grouped.get(def.id) || []).length);
  }
  return counts;
}

/**
 * `#2200 vibe-talk-search-tab-counts-match-cards`: THE search-result fold.
 * One computation over the client's result state — the loaded matches the
 * filter tallied (`searched.buckets`, counted before the bucket gate) plus
 * the server's fresh hits per bucket — partitioned disjointly, from which
 * the chips, the "X of Y loaded" line and the placed cards all read. A hit
 * that loads for real moves from the fresh half to the loaded half and the
 * counts do not move; an edited query recomputes the same fold from the
 * same state, so it lands where a fresh query lands.
 */
function searchFoldCounts(grouped: Map<string, Message[]>): Map<string, number> {
  return searchFoldParts(grouped).counts;
}

/** The fold's two halves per bucket: loaded matches and fresh server hits. */
function searchFoldParts(grouped: Map<string, Message[]>): {
  counts: Map<string, number>;
  parts: Map<string, { loaded: number; fresh: number }>;
} {
  const loaded = columns.main.searched?.buckets || { main: 0, threads: 0, transcripts: 0 };
  const fresh = bucketCounts(grouped);
  const counts = new Map<string, number>();
  const parts = new Map<string, { loaded: number; fresh: number }>();
  for (const def of searchBucketDefs) {
    let loadedPart = 0;
    if (def.id === "thread") loadedPart = loaded.main + loaded.threads;
    else if (def.id === "threads") loadedPart = bucketView() === "thread" ? 0 : loaded.threads;
    else if (def.id === "main") loadedPart = bucketView() === "thread" ? 0 : loaded.main;
    else if (def.id === "transcripts") loadedPart = loaded.transcripts;
    const freshPart = fresh.get(def.id) || 0;
    counts.set(def.id, loadedPart + freshPart);
    parts.set(def.id, { loaded: loadedPart, fresh: freshPart });
  }
  return { counts, parts };
}

/** `#2200`: whether the fold stands for the search in the field: a server
 * search was asked and has answered (or is answering). A purely local
 * search — no server copy in play — keeps the older behaviour and no chips. */
function foldStanding(): boolean {
  const now = serverSearchNow();
  return now.key !== "" && (now.scopes.length > 0 || now.loading || now.hits.length > 0 || (now.transcriptHits || []).length > 0);
}

/** The fold last computed, and the state it was computed from. */
let foldCache: {
  key: string; counts: Map<string, number>; total: number;
  loadedSelected: number; freshSelected: number; outsideSelected: number;
} | null = null;

/** `#2200`: the fold as the search filter reads it — counts and total, or
 * null where no server search stands for the words in the field. Computed
 * once per state it reads (the loaded tally's three numbers, the server
 * answer's ticket and hit counts, the view): the count line asks on every
 * pass of the filter, and recomputing walks every held message
 * (`heldMessagesById` builds its map per call), which stretched the
 * typing walk's frames until a debounced server ask landed between keys
 * (search-typing-fast on the stack gate). */
function foldCounts(): {
  counts: Map<string, number>; total: number;
  loadedSelected: number; freshSelected: number; outsideSelected: number;
} | null {
  if (!foldStanding()) return null;
  const now = serverSearchNow();
  const loaded = columns.main.searched?.buckets || { main: 0, threads: 0, transcripts: 0 };
  const view = bucketView();
  const key = `${now.ticket}|${now.hits.length}|${(now.transcriptHits || []).length}|` +
    `${loaded.main},${loaded.threads},${loaded.transcripts}|${view}|${bucketsFor}|` +
    // `#2507`: the hits a filter drops are not counted (`bucketHits`): a filter toggle recounts.
    `${[...bucketOn.entries()].join()}|${cardFilterKey()}`;
  if (foldCache && foldCache.key === key) return foldCache;
  const { counts, parts } = searchFoldParts(bucketHits());
  // The count's first number is the sum of the SELECTED chips: an
  // unselected chip is an offer, never part of the count (liaison,
  // #2200). In a thread view that is the thread bucket alone unless the
  // reader turned another bucket on there.
  let total = 0;
  let loadedSelected = 0;
  let freshSelected = 0;
  // `#2251`: in a thread view, what the reader turned on from outside the
  // thread (main, other threads, transcripts): said apart on the count line.
  let outsideSelected = 0;
  for (const def of searchBucketDefs) {
    if (def.id === "thread" && view !== "thread") continue;
    if (!bucketOnNow(def.id)) continue;
    total += counts.get(def.id) || 0;
    loadedSelected += parts.get(def.id)?.loaded || 0;
    freshSelected += parts.get(def.id)?.fresh || 0;
    if (view === "thread" && def.id !== "thread") outsideSelected += counts.get(def.id) || 0;
  }
  foldCache = { key, counts, total, loadedSelected, freshSelected, outsideSelected };
  return foldCache;
}

/** The last search key whose identity was parsed, and the answer. */
let identityCache: { key: string; identity: string } | null = null;

/** `#2200`: whether a bucket chip stands, as the filter asks it — null where
 * the fold is not standing for this search (the identity the toggles were
 * defaulted for is not the search in the field). The identity parse is
 * remembered per key: the filter asks per row, and parsing the key per
 * row was real per-key work (search-typing-fast on the stack gate). */
function bucketOnFor(id: string): boolean | null {
  const key = serverSearchNow().key;
  if (!foldStanding()) return null;
  if (!identityCache || identityCache.key !== key) {
    let identity = key;
    try {
      const parsed = JSON.parse(key) as unknown;
      if (Array.isArray(parsed)) identity = String(parsed[1] ?? key);
    } catch (_error) { /* the key itself is the identity */ }
    identityCache = { key, identity };
  }
  if (identityCache.identity !== bucketsFor) return null;
  // `#2251`: the toggles were defaulted for another screen (the reader just left a thread,
  // say) and the server render that re-defaults them has not run yet: this screen's
  // defaults answer meanwhile. A pass asked between the view change and that render (the
  // refilter on Back runs one) would otherwise gate this view's rows with the last view's
  // toggles — in All with a thread's "this thread only", every row — and write "None match".
  if (bucketView() !== bucketsView) {
    const def = searchBucketDefs.find((one) => one.id === id);
    return def ? def.defaultOn(bucketView()) : false;
  }
  return bucketOnNow(id);
}

/**
 * Every message id the timeline already stands a real row for, server-placed
 * rows aside (`#1864`): the on-screen half of "already held", for rows the
 * store has not folded (the server-rendered first paint).
 */
function onScreenMessageIds(): Set<string> {
  const ids = new Set<string>();
  for (const row of el("discord-log").children) {
    if (row.hasAttribute(SERVER_HIT_MARK)) continue;
    for (const id of idsOf(row)) ids.add(id);
  }
  return ids;
}

/** Take every row the server search placed out of the timeline again. */
function clearServerHits(): void {
  const list = el("discord-log");
  let took = false;
  for (const node of [...list.children]) {
    if (node.hasAttribute(SERVER_HIT_MARK) || node.hasAttribute(HIT_SEAM)) {
      list.removeChild(node);
      took = true;
    }
  }
  if (el("server-hits").children.length > 0) el("server-hits").replaceChildren();
  if (took && deps.seamsChanged) deps.seamsChanged();
}

/** The Agent Transcripts bucket's fresh hits, oldest first (`#1608`). */
function transcriptBucketHits(): Message[] {
  const held = heldMessagesById();
  const onScreen = onScreenMessageIds();
  return [...(serverSearchNow().transcriptHits || [])]
    .filter((hit) => !held.has(String(hit.id)) && !onScreen.has(String(hit.id)) && hitUnread(hit, held))
    .sort(byHitTime);
}

// The transcripts bucket plugs into the #1797 row (agreed interface with
// mu-searchscope): off by default everywhere except the Transcripts
// screen; tapping a hit opens that day in the Transcripts view.
searchBuckets.register({
  id: "transcripts",
  // `#2200`: shortened so the three chips fit one row at phone width; the
  // full name stays on the chip's aria-label in the page.
  words: "in Transcripts",
  defaultOn: (view) => view === "transcripts",
  source: {
    count: () => transcriptBucketHits().length,
    hits: () => transcriptBucketHits().map((hit) => {
      const node = serverHitNode(hit);
      node.addEventListener("click", () => {
        if (deps.openTranscriptHit) deps.openTranscriptHit(hit);
      });
      return { at: Date.parse(hit.timestamp) || 0, node };
    }),
    clear: () => {},
  },
});

/**
 * Place the enabled buckets' hits in the timeline, chronologically among the
 * loaded rows: the home bucket's in-channel hits as normal cards, every other
 * enabled hit as a quoted row between them. Rebuilt on every server render,
 * so a hit the page has since loaded for real goes (it is no longer fresh)
 * and its real row stands instead.
 */
/** The placement last built, and the answer state it was built from. */
let placedFor = "";

/** `#2422`: the rows that placement put in the list. The memo above stands only while every one
 * of them still stands there; a list rebuilt around them otherwise left a blank page. */
let placedNow: Element[] = [];

/** Placed rows by hit, bucket and shape, reused across answers. Entries for
 * hits a later answer no longer holds are simply never placed again. */
const placedNodes = new Map<string, HTMLElement>();

/** A hit's placed row in this channel (a result card) for bucket `bucket`, built once and reused. */
function placedCard(hit: Message, bucket: string): HTMLElement {
  // `#3469`: the kind in the key, since these rows outlive the answer that
  // built them and a hit doesn't stand in the store for a dress pass to
  // restamp. A thread the owner's reply surfaced builds its card again.
  const nodeKey = `${hit.id}|${bucket}|card|${systemKind(hit) ?? ""}`;
  let node = placedNodes.get(nodeKey);
  if (!node) {
    node = deps.serverCardNode ? deps.serverCardNode(hit) : serverHitNode(hit);
    placedNodes.set(nodeKey, node);
  }
  return node;
}

/** Another channel's hit as placed (a quote, a pointer to it) for bucket `bucket`, built once and reused. */
function placedQuote(hit: Message, bucket: string): HTMLElement {
  const nodeKey = `${hit.id}|${bucket}|quote|${systemKind(hit) ?? ""}`;
  let node = placedNodes.get(nodeKey);
  if (!node) {
    node = serverHitNode(hit);
    placedNodes.set(nodeKey, node);
  }
  return node;
}

/** `#2507`: the page's own filters a far card is judged by, as they stand now (part of every key that
 * decides which cards stand: the hits by bucket, the placement, the scope a filter toggle redraws). */
function cardFilterKey(): string {
  const author = authorChoosing();
  // Who "me" is decides Mine and Theirs (review F2): a choice in Settings, or our own account learned, judges again.
  const who = author !== "everyone" && deps.identityRevision ? deps.identityRevision() : 0;
  // `#3506`: Unread only, and which of the answer's hits read state drops
  // now. The toggle alone wouldn't recount a Done made on a far card, or a
  // put-back, or marks a later page of the same search brought; the hits
  // are a few hundred at most, and only while the toggle stands.
  const unread = searchField.open() && Boolean(deps.unreadOnly?.());
  const now = serverSearchNow();
  const held = unread && threadScoped() ? heldMessagesById() : null;
  const dropped = unread
    ? [...now.hits, ...(now.transcriptHits || [])]
      .filter((hit) => !hitUnread(hit, held ?? undefined))
      .map((hit) => `${hit.channel_id} ${hit.id}`)
    : [];
  return JSON.stringify([searchField.open() && searchField.links(), searchField.linksUrlsOnly?.() || false, searchField.linksIncludeText?.() || false, [...linkKinds.hidden()], author, who, unread, dropped]);
}

/** `#2426` R4: the hit each placed card stands for, so the reader's acts can fold it (no read). */
const placedHit = new WeakMap<Element, Message>();

/** `#2426` R4: a far hit's seams, by hit and side, reused across placements. */
const seamNodes = new Map<string, HTMLElement>();

/**
 * The time of the oldest message the view holds, from the view's own rows (readcore `viewOldestMs`):
 * never the channel store's oldest, which holds thread reads, pins and the other views too (review 2c99
 * item 1: a thread opened on the right older than Main's window took every far card's seam away).
 */
function heldOldestMs(): number | null {
  const held = deps.viewOldestMs ? deps.viewOldestMs() : null;
  // `#2503`: a chat service without threads keeps no timeline rows for its view (its list is read page by page), so
  // there the oldest row the list holds is read from the list itself, never a placed far card (`oldestLoadedMs`,
  // `#2504`). Without it no far card there had a seam, and each stood on the held rows as if the stretch were loaded.
  return held !== null || providerFacts.threading() ? held : oldestLoadedMs();
}

/** `#2426` R4: whether `hit` can stand as an island here: the fold's, the seams' and the place-keeper's one test. */
function islandable(hit: Message): boolean {
  return Boolean(deps.canFoldAsIsland && deps.canFoldAsIsland(hit));
}

/**
 * `#2426` R4 (liaison 1165): a card older than everything the view holds is an island of one. It never
 * stands on the held rows as if the stretch between were loaded: a seam below each such card says
 * "Messages not loaded", and tapping it grows that hit by an around read (readcore `growAround`), the
 * card giving way to the real rows on the hit. Each seam
 * is placed like a card (its time a half millisecond off its hit's), filtered with its card's bucket.
 */
/**
 * `#2867`: a far seam's measure, asked of the server once per view and edge pair (an answer with the
 * base it was priced at, or null for one it could not give — an edge outside the view, as a far
 * reply in Main is — and a pending ask holds its place), never once per frame or scroll.
 */
type FarMeasure = { count: number; exact: boolean; heightPx: number | null; capped: boolean; basePx: number };
const farMeasures = new Map<string, FarMeasure | null | "asking">();
/**
 * `#3469`: which forget the measures belong to, moved by `forgetSearchState`
 * beside the clear. The island fills beside these carry a generation and
 * these didn't, so a measure answered after a forget refilled the cache
 * with counts from mixed edges that the replacement was later served.
 */
let farMeasureGeneration = 0;
/** `#2867`: the stretch each far seam stands for, by seam key (`id|side`, passive seams suffixed). */
const farEdges = new Map<string, { olderId: string; newerId: string }>();
/**
 * `#2867`: the blank each far seam was dressed at, and the list width it was dressed for, by seam
 * key. A blank is geometry at a width: while the width stands it does not change, whatever the
 * median over the rows now standing does (a growth puts taller rows in that median, and every seam
 * re-rolling its blank at once moves the rows between them). Its count words still settle as its
 * measure lands; a width change dresses it anew.
 */
const farBlanks = new Map<string, { width: number; blank: number }>();

/**
 * `#2867`: one medium message's height at the width now drawn — the median height of the held
 * message rows standing in the list (placed cards and seams are not held rows), or the named
 * fallback while nothing stands to measure.
 */
function farMediumPx(): number {
  const heights: number[] = [];
  for (const row of [...el("discord-log").children]) {
    const node = row as HTMLElement;
    if (node.hasAttribute && (node.hasAttribute("data-server-hit") || node.hasAttribute("data-hit-seam") || node.hasAttribute("data-island-gap"))) continue;
    if (!deps.idsOf(row).length) continue;
    heights.push(node.getBoundingClientRect().height);
  }
  return pendingReplyPx(heights);
}

/** `#2867`: the id of the oldest held message row standing in the list, or null where none stands. */
function oldestHeldRowId(): string | null {
  for (const row of [...el("discord-log").children]) {
    const node = row as HTMLElement;
    if (node.hasAttribute && (node.hasAttribute("data-server-hit") || node.hasAttribute("data-hit-seam") || node.hasAttribute("data-island-gap"))) continue;
    const ids = deps.idsOf(row);
    if (ids.length) return ids[0] as string;
  }
  return null;
}

/**
 * `#2867`: dress a far seam standing for the stretch between `olderId` and `newerId` — its count
 * words where the stretch is measured, and its blank at min(actual height, one medium message): the
 * chunk while unmeasured (or priced only to the cap), the priced actual under it where had. The
 * passive seam keeps its own words with the count in them and stays no control; the tappable seam's
 * whole blank is its button (the stylesheet).
 */
function dressFarSeam(seam: HTMLElement, olderId: string, newerId: string, medium: number): void {
  const known = farMeasures.get(`${deps.viewKey()}|${olderId}|${newerId}`);
  const measured = known && known !== "asking" ? known : null;
  const key = `${seam.getAttribute(HIT_SEAM)}|${seam.getAttribute("data-hit-side") || ""}${classWords(seam).includes("island-gap-passive") ? "|passive" : ""}`;
  const width = el("discord-log").clientWidth;
  const dressed = farBlanks.get(key);
  let blank: number;
  if (dressed && dressed.width === width && seam.getAttribute("data-gap-blank") !== null) {
    // Dressed at this width already: its blank stands. A measure that lands now settles its words
    // and, where its priced actual stands under the blank it was born at, shrinks it to that actual
    // priced at its own base — never re-priced by a median the standing rows have since moved.
    const actual = measured && !measured.capped && measured.heightPx !== null ? measured.heightPx : null;
    blank = actual === null || !measured ? dressed.blank : Math.min(dressed.blank, gapBlankPx(actual, measured.basePx));
  } else {
    const actual = measured && !measured.capped && measured.heightPx !== null
      ? gapActualAt(measured.heightPx, measured.basePx, medium) : null;
    blank = gapBlankPx(actual, medium);
  }
  farBlanks.set(key, { width, blank });
  const counted = measured ? String(measured.count) : "";
  if (seam.getAttribute("data-gap-count") !== counted) seam.setAttribute("data-gap-count", counted);
  if (seam.getAttribute("data-gap-blank") !== String(blank)) seam.setAttribute("data-gap-blank", String(blank));
  if (seam.style.height !== `${blank}px`) seam.style.height = `${blank}px`;
  if (classWords(seam).includes("island-gap-passive")) {
    wordPassiveSeam(seam, stepBackNamed(), measured);
    return;
  }
  const line = seam.firstElementChild as HTMLElement | null;
  if (!line) return;
  const id = seam.getAttribute(HIT_SEAM) || "";
  const words = growing.has(id)
    ? (measured ? `Loading — ${gapCountWords(measured.count, measured.exact).replace(" not loaded", "")}` : "Loading messages…")
    : (measured ? gapCountWords(measured.count, measured.exact) : "Messages not loaded");
  if (line.textContent !== words) line.textContent = words;
  seam.setAttribute("aria-busy", growing.has(id) ? "true" : "false");
}

/**
 * `#2867`: measure the far seams standing in or near the band the reader sees (the fill margin, as
 * the island seams are measured): a seam far off screen is not read, so its measure is not asked.
 * Called after the seams are placed and on scroll. An answer dresses its seam inside one hold of
 * the reader's row, so the words and the blank change without moving it.
 */
function measureFarSeams(): void {
  if (!deps.measureBetween) return;
  const list = el("discord-log");
  const standing = [...list.children].filter((row) => (row as HTMLElement).hasAttribute
    && (row as HTMLElement).hasAttribute(HIT_SEAM)) as HTMLElement[];
  if (!standing.length) return;
  const area = el("scroll-area");
  const box = area.getBoundingClientRect();
  const top = box.top - GAP_FILL_MARGIN_PX;
  const bottom = box.top + (area.clientHeight || 0) + GAP_FILL_MARGIN_PX;
  let medium: number | null = null;
  const stands = deps.captureCredential?.() ?? (() => true);
  if (!stands()) return;
  const generation = farMeasureGeneration;
  for (const seam of standing) {
    // `#3469`: an ask below can notice a replacement and run the forget
    // nested inside this loop, and the seams and edges cached above are
    // the old credential's from there on, so nothing more is asked.
    if (generation !== farMeasureGeneration || !stands()) return;
    const key = `${seam.getAttribute(HIT_SEAM)}|${seam.getAttribute("data-hit-side") || ""}${classWords(seam).includes("island-gap-passive") ? "|passive" : ""}`;
    const edges = farEdges.get(key);
    if (!edges) continue;
    const asked = `${deps.viewKey()}|${edges.olderId}|${edges.newerId}`;
    const known = farMeasures.get(asked);
    if (known === "asking" || known === null) continue;
    if (known) continue;
    const rect = seam.getBoundingClientRect();
    if (rect.bottom < top || rect.top > bottom) continue;
    if (medium === null) medium = farMediumPx();
    const basePx = medium;
    farMeasures.set(asked, "asking");
    deps.measureBetween(edges.olderId, edges.newerId, basePx, basePx).then((answer) => {
      if (generation !== farMeasureGeneration || !stands()) return;
      const measured: FarMeasure | null = answer ? { ...answer, basePx } : null;
      farMeasures.set(asked, measured);
      if (!measured || !seam.isConnected) return;
      preservingScroll(() => dressFarSeam(seam, edges.olderId, edges.newerId, farMediumPx()));
      if (stands() && deps.seamsChanged) deps.seamsChanged();
    }, () => { if (generation === farMeasureGeneration && stands()) farMeasures.set(asked, null); });
  }
}

function hitSeams(placed: readonly { at: number; node: HTMLElement }[]): { at: number; node: HTMLElement }[] {
  const oldest = heldOldestMs();
  // Islands are Main's and All's (readcore `growAround`): a thread view's hits stay as they were.
  if (oldest === null || !deps.growAround || threadScoped()) return [];
  const gaps = deps.viewGaps ? deps.viewGaps() : [];
  // Where a card stands outside what the view holds: under its oldest row, or inside one of its seams.
  const gapOf = (at: number) => gaps.find((one) => at > one.olderMs && at < one.newerMs);
  const where = (at: number): string | null => {
    if (at < oldest) return "under";
    const gap = gapOf(at);
    return gap ? `gap:${gap.olderMs}` : null;
  };
  // `#2503 far-card-not-islandable-no-seam`: every far card, not only those that can stand as islands here. A card
  // that cannot (a far reply in Main with "in threads" on: nothing in Main would grow; any far card on a chat service
  // without threads) takes a passive seam instead, which says the stretch is not loaded and is no control.
  const cards = placed.filter(({ node }) => node.getAttribute(SERVER_HIT_MARK) === "card" && placedHit.has(node));
  const seams: { at: number; node: HTMLElement }[] = [];
  const medium = cards.length ? farMediumPx() : 0;
  // One seam below each far card, which grows that card: between two far cards, and between the
  // newest of them and the rows held. The oldest stands under the list's head, whose "Older messages"
  // control already says that older history is not loaded, so no seam of its own above it. A run inside
  // one of the view's seams starts on held rows (the island under that seam), so its first card has a
  // seam above it too. Its newest card takes one below as well (review 2c99 item 3): the store's own
  // seam stands at the gap's older edge, above the run, and the search hides it.
  cards.forEach(({ at, node }, index) => {
    const run = where(at);
    if (run === null) return;
    const hit = placedHit.get(node) as Message;
    const bucket = node.getAttribute("data-bucket") || "";
    // A run inside a seam starts on held rows (the island below the seam): a seam above its first card.
    const previous = cards[index - 1];
    const next = cards[index + 1];
    // (Not named `seam`: the transcript's seam builder has exactly two callers, counted by name in tests/js.)
    const seamOf = islandable(hit) ? hitSeam : passiveSeam;
    const passive = seamOf === passiveSeam;
    const place = (side: string, olderId: string, newerId: string) => {
      const node2 = seamOf(String(hit.id), side, bucket);
      farEdges.set(`${String(hit.id)}|${side}${passive ? "|passive" : ""}`, { olderId, newerId });
      dressFarSeam(node2, olderId, newerId, medium);
      seams.push({ at: side === "above" ? at - 0.5 : at + 0.5, node: node2 });
    };
    if (run !== "under" && (!previous || where(previous.at) !== run)) {
      const gap = gapOf(at);
      if (gap) place("above", gap.olderId, String(hit.id));
    }
    // Below: to the next card of the run, else to the rows held (the gap's newer edge, or the
    // view's oldest held row under the head).
    const nextHit = next && where(next.at) === run ? placedHit.get(next.node) as Message : null;
    const gap = gapOf(at);
    const newerId = nextHit ? String(nextHit.id)
      : gap ? gap.newerId : oldestHeldRowId() ?? String(hit.id);
    place("below", String(hit.id), newerId);
  });
  return seams;
}

/**
 * `#2503` (liaison 1325): what the step back at the list's head is called while it offers to search further back,
 * as its label begins: the one source for that label and for the passive seams that point the reader at it, so a
 * new name for the control is the seams' too.
 */
function stepBackName(sent: number | null): string {
  return `Search ${selection().view === "thread" ? "replies " : ""}${sent === null ? "older messages" : "before"}`;
}

/** `#2503`: the step back's name while it is drawn offering to search further back (its label begins so), else null. */
function stepBackNamed(): string | null {
  const button = el("load-older") as HTMLButtonElement;
  if (button.hidden) return null;
  const name = stepBackName(oldestLoadedMs());
  return (button.textContent || "").startsWith(name) ? name : null;
}

/** `#2503`: the classes of a passive seam's two openings, the desk's and the phone's (the stylesheet shows one). */
const PASSIVE_WIDE = "island-gap-passive-wide";
const PASSIVE_NARROW = "island-gap-passive-narrow";

/**
 * `#2503` (liaisons 1324, 1325): what a passive seam says, chosen each time the list or the step back is drawn. While
 * the step back is drawn offering to search further back, it names that control by its own name: the way, during a
 * search, to load what the seam stands for (a search loads nothing on a scroll up, `#262`). While it is not (a walk
 * under way, a date window above what is loaded, a chat service without threads under Hide read), it says to close
 * the search, after which a scroll up loads older messages again.
 */
function wordPassiveSeam(seam: HTMLElement, named: string | null, measured: FarMeasure | null = null): void {
  // `#2867`: the count stands in the words where the stretch is measured, so the wording key carries it.
  const key = `${named ?? ""}|${measured ? `${measured.count}${measured.exact ? "" : "+"}` : ""}`;
  // Children read by their class words, not by a `:scope` selector (the page's test fixtures have none).
  const held = [...seam.children].find((child) => classWords(child).includes("island-gap-passive-words"));
  if (seam.getAttribute("data-passive-named") === key && held) return;
  seam.setAttribute("data-passive-named", key);
  const words = document.createElement("span");
  words.className = "island-gap-passive-words";
  const text = document.createElement("span");
  text.className = "island-gap-passive-text";
  if (named !== null) {
    const wide = document.createElement("span");
    wide.className = PASSIVE_WIDE;
    wide.textContent = measured ? gapCountWords(measured.count, measured.exact) : "Older messages not loaded";
    const narrow = document.createElement("span");
    narrow.className = PASSIVE_NARROW;
    narrow.textContent = measured ? `${measured.count}${measured.exact ? "" : "+"} not loaded` : "Not loaded";
    // Elements only, each with its words (the page's test fixtures append no bare strings).
    const rest = document.createElement("span");
    rest.textContent = ` · “${named}” at the top loads them`;
    text.append(wide, narrow, rest);
  } else {
    text.textContent = measured
      ? `${gapCountWords(measured.count, measured.exact)} · close the search to load them`
      : "Older messages not loaded · close the search to load them";
  }
  words.append(text);
  // Only its own words change: a search's "N unmatched messages" line it carries (seams.ts, `#2502`) stays.
  if (held) {
    seam.insertBefore(words, held);
    seam.removeChild(held);
  } else {
    const above = [...seam.children].find((child) => classWords(child).includes("row-seam") && !classWords(child).includes("row-seam-below"));
    seam.insertBefore(words, above ? above.nextSibling : seam.firstChild);
  }
}

/** `#2503`: every passive seam in the list being worked on, worded for the step back as it is drawn now. */
function wordPassiveSeams(): void {
  const seams = ([...el("discord-log").children] as HTMLElement[]).filter((row) => classWords(row).includes("island-gap-passive"));
  if (seams.length === 0) return;
  const named = stepBackNamed();
  for (const seam of seams) {
    // `#2867`: keep the count the seam's measure gave it standing in its words.
    const edges = farEdges.get(`${seam.getAttribute(HIT_SEAM)}|${seam.getAttribute("data-hit-side") || ""}|passive`);
    const known = edges ? farMeasures.get(`${deps.viewKey()}|${edges.olderId}|${edges.newerId}`) : null;
    wordPassiveSeam(seam, named, known && known !== "asking" ? known : null);
  }
}

/**
 * `#2503`: the seam below (or above) a far card that cannot stand as an island: the same place in the list as a far
 * card's seam (`HIT_SEAM`, so it goes with its hit, ends a hidden stretch and is kept with the placed results), but no
 * control: plain words in a muted line, no button, no focus, no tap. A far card never stands on the held rows as if
 * the stretch between were loaded (R4).
 */
function passiveSeam(id: string, side: string, bucket: string): HTMLElement {
  const key = `${id}|${side}|passive`;
  let seam = seamNodes.get(key);
  if (!seam) {
    seam = document.createElement("li");
    seam.className = "island-gap island-gap-passive";
    seam.setAttribute(HIT_SEAM, id);
    seam.setAttribute("data-hit-side", side);
    seamNodes.set(key, seam);
  }
  wordPassiveSeam(seam, stepBackNamed());
  seam.setAttribute("data-bucket", bucket);
  setClassWord(seam as never, "search-hidden", false);
  return seam;
}

function hitSeam(id: string, side: string, bucket: string): HTMLElement {
  const key = `${id}|${side}`;
  let seam = seamNodes.get(key);
  if (!seam) {
    seam = document.createElement("li");
    seam.className = "island-gap";
    seam.setAttribute(HIT_SEAM, id);
    seam.setAttribute("data-hit-side", side);
    const line = document.createElement("button");
    line.type = "button";
    line.className = "read-run island-gap-line";
    line.textContent = "Messages not loaded";
    line.addEventListener("click", (event) => {
      event.stopPropagation();
      void growHit(id);
    });
    seam.append(line);
    seamNodes.set(key, seam);
  }
  seam.setAttribute("data-bucket", bucket);
  setClassWord(seam as never, "search-hidden", false);
  return seam;
}

/** The attribute a far hit's seam carries: the hit it grows (rows.ts keeps such seams with the placed results). */
const HIT_SEAM = HIT_SEAM_MARK;
/** Hits whose growth is on the wire (a second tap meanwhile asks nothing more). */
const growing = new Set<string>();

/**
 * A tap on a far hit's seam grows the hit. Only a tap: while the search stands, its filter hides the
 * neighbours a growth brings and shortens the list until every seam is "near", so growing by reaching
 * would read the history behind every hit for rows nobody sees.
 */
async function growHit(id: string): Promise<void> {
  const stands = deps.captureCredential?.() ?? (() => true);
  if (!stands() || !deps.growAround || growing.has(id)) return;
  growing.add(id);
  // `#2867`: the hit's seams say the growth is on its way (and say it again once it lands, below).
  for (const side of ["above", "below"]) {
    const seam = seamNodes.get(`${id}|${side}`);
    const edges = farEdges.get(`${id}|${side}`);
    if (seam && edges) dressFarSeam(seam, edges.olderId, edges.newerId, farMediumPx());
  }
  // The reader at the tap (review 2c99 item 2): their input stamp and the search they tapped in. A reader
  // who scrolls, swipes or types while the read is out, or closes the search, is not moved back to the
  // card's place when it lands.
  const input = deps.inputStamp ? deps.inputStamp() : null;
  const key = searchKey();
  // The growth is wanted while the search it was tapped in stands; a closed search lands nothing.
  const wanted = () => stands() && searchField.open() && searchKey() === key;
  const stillOn = () => wanted() && (input === null || !deps.inputStamp || deps.inputStamp() === input);
  // Whether the landing held the hit where its card stood (else the row being read held).
  let anchored = false;
  try {
    await deps.growAround(id, stillOn, wanted, (yes) => { anchored = yes; });
  } finally {
    growing.delete(id);
  }
  // The hit is held now (its card goes: rows.ts `keepPlacedHits`), and the seams of the far cards left
  // are placed again against the new oldest held row. For a reader still at the hit (review f1ec N2), the
  // hit keeps the place the landing gave it through that placement: a seam it brings between the row the
  // scroll owner holds and the hit (a new gap run's first card) would otherwise move the hit.
  if (!stands()) return;
  placedFor = "";
  const area = el("scroll-area");
  const grown = stillOn()
    ? [...el("discord-log").children].find((row) => row.getAttribute(SERVER_HIT_MARK) === null && idsOf(row).includes(id))
    : undefined;
  // `#2507` (review F1): a grown row the page's own filter hides has no place to keep (no card the
  // filter would hide is drawn, so this is defence in depth): the row the landing held in its stead —
  // the message row drawn below it (scrollkeep guard (a)) — keeps its place through the placement.
  const hit = !grown ? undefined : anchored ? grown : grown.getClientRects().length === 0 ? drawnMessageBelow(grown) : undefined;
  const box = area.getBoundingClientRect();
  const at = hit ? hit.getBoundingClientRect() : null;
  const shown = at !== null && at.height > 0 && at.bottom > box.top && at.top < box.top + (area.clientHeight || 0);
  renderServerSearch();
  if (!stands()) return;
  if (hit && at && shown && hit.isConnected) {
    const delta = hit.getBoundingClientRect().top - at.top;
    if (Math.abs(delta) > 0.5) deps.toPosition(area, area.scrollTop + delta);
  }
}

/** `#2507`: the message row drawn below `row` (a card or a loaded row, never a seam), or undefined. */
function drawnMessageBelow(row: Element): Element | undefined {
  for (let next = row.nextElementSibling; next; next = next.nextElementSibling) {
    if (next.getAttribute("data-id") === null || next.getAttribute("data-read-run") === "member") continue;
    if (next.getClientRects().length > 0) return next;
  }
  return undefined;
}

/**
 * `#2426` R4: a search closing with the reader on a far card keeps it: the card the clear holds as
 * the message the reader found (`#2423`'s choice: the selected row, else the one nearest the middle of
 * the screen) is folded into the store as an island of one (it was sent whole: no read), so that hold
 * keeps the reader on its row once the cards go. The other cards go with the search, as before.
 */
function foldReaderHits(): void {
  if (!deps.foundRow) return;
  const found = deps.foundRow();
  const hit = found ? foldableHit(found) : null;
  if (hit && deps.foldHitAsIsland) deps.foldHitAsIsland(hit);
}

/** `#2426` R4: the hit behind `row` when it is a far card a clear folds whole (`foldReaderHits`), or null. */
function foldableHit(row: HTMLElement): Message | null {
  if (!deps.foldHitAsIsland || threadScoped()) return null;
  const hit = placedHit.get(row);
  if (!hit || row.getAttribute(SERVER_HIT_MARK) !== "card" || !islandable(hit)) return null;
  const oldest = heldOldestMs();
  if (oldest === null) return null;
  const gaps = deps.viewGaps ? deps.viewGaps() : [];
  const at = Date.parse(String(hit.timestamp || ""));
  return at < oldest || gaps.some((gap) => at > gap.olderMs && at < gap.newerMs) ? hit : null;
}

function foldsOnClear(row: HTMLElement): boolean {
  return foldableHit(row) !== null;
}

/**
 * `#2503`: a walk step's rows against the far cards: a card the list never draws as a row (a far reply in Main) keeps
 * its card, and its "not loaded" seam goes once the step loaded the stretch around it. The placement alone, whose key
 * reads what the view holds (`placeServerHits`), so it rebuilds only when the step changed that. Never the whole
 * server render on each step (its search pass, chips and bucket defaults): with it, the step back's own count stopped
 * advancing on a second press (two_column's search-advance: "the sentence did not advance").
 */
function placeHitsForWalk(): void {
  if (serverSearchNow().key === "" || placedNow.length === 0) return;
  preservingScroll(() => placeServerHits(bucketHits()), "other");
}

function placeServerHits(grouped: Map<string, Message[]>): void {
  // Rebuilding every placed card on every render is real work per answer
  // (a full row render each); when the answer, the toggles and the view
  // are unchanged since the last build, the rows already standing are
  // that build. A hit loaded for real since changes the hit counts the
  // key reads, so it rebuilds then.
  const now = serverSearchNow();
  // `#2503`: and what the view holds, where the far cards' seams stand by (`hitSeams`): a card the list never draws as
  // a row (a far reply in Main) keeps its card when a walk further back loads the stretch around it, and its seam
  // must then go, not go on saying the stretch is not loaded.
  const gaps = deps.viewGaps ? deps.viewGaps() : [];
  const key = `${now.ticket}|${now.hits.length}|${(now.transcriptHits || []).length}|` +
    `${[...grouped.values()].map((hits) => hits.length).join()}|` +
    `${[...bucketOn.entries()].join()}|${bucketView()}|${String(selectedChannelId() || "")}|${serverSearchOwner.allChannels()}|` +
    `${heldOldestMs()}|${gaps.map((gap) => `${gap.olderMs}-${gap.newerMs}`).join()}|` +
    cardFilterKey();
  const list = el("discord-log");
  if (key === placedFor && placedNow.every((node) => node.parentNode === list)) return;
  placedFor = key;
  clearServerHits();
  const placed: { at: number; node: HTMLElement }[] = [];
  const channel = String(selectedChannelId() || "");
  for (const def of searchBucketDefs) {
    if (!bucketOnNow(def.id)) continue;
    if (def.source) {
      for (const { at, node } of def.source.hits()) {
        if (!node.hasAttribute(SERVER_HIT_MARK)) node.setAttribute(SERVER_HIT_MARK, "quote");
        node.setAttribute("data-bucket", def.id);
        placed.push({ at, node });
      }
      continue;
    }
    for (const hit of grouped.get(def.id) || []) {
      // `#2200`: an enabled bucket's hit in this channel is a normal result
      // card, whichever bucket admitted it — the quote style remains only
      // for another channel's hits, which are pointers, not this channel's
      // cards.
      const asCard = String(hit.channel_id) === channel;
      // A hit already built for this bucket and shape keeps its row: a
      // refined query whose answer holds the same hits reuses the cards
      // instead of rendering them again per answer.
      const node = asCard ? placedCard(hit, def.id) : placedQuote(hit, def.id);
      node.setAttribute(SERVER_HIT_MARK, asCard ? "card" : "quote");
      node.setAttribute("data-bucket", def.id);
      // A reused row may carry the filter's hidden word from when its
      // bucket was off (the filter hid it in the list, then placement
      // took it out): placing it is showing it, so the word comes off.
      // The filter's own per-row bit reconciles with the class it wears.
      setClassWord(node as never, "search-hidden", false);
      // Marked like every other hit on the page (the quoted hits are at their
      // build in `serverHitNode`); later filter passes re-mark it as a row.
      // A reused row is re-marked for the current query here.
      markSearchHits(node, searchParsed(searchField.query()).terms);
      placedHit.set(node, hit);
      placed.push({ at: Date.parse(hit.timestamp) || 0, node });
    }
  }
  placed.sort((a, b) => a.at - b.at);
  placed.push(...hitSeams(placed));
  placed.sort((a, b) => a.at - b.at);
  // `#2422`: each placed row carries its time, so a redraw that keeps it (rows.ts `keepPlacedHits`)
  // puts it back by the same rule as here.
  for (const { at, node } of placed) node.setAttribute(SERVER_HIT_AT, String(at));
  insertPlacedHits(list, placed);
  placedNow = placed.map(({ node }) => node);
  if (deps.seamsChanged) deps.seamsChanged();
  // `#2867`: the seams just placed are measured where the reader can reach them (their rects stand now).
  measureFarSeams();
}

/** A bucket's chip, or null where the page has none (a bucket plugged in later brings its own). */
function bucketChip(id: string): HTMLButtonElement | null {
  try {
    return el(`search-bucket-${id}`) as HTMLButtonElement;
  } catch (_error) {
    return null;
  }
}

/** A bucket chip tapped: interleave its hits in the timeline, or put them away. */
function toggleBucket(id: string): void {
  bucketOn.set(id, !bucketOnNow(id));
  // `#2200`: the toggle filters the loaded rows too, through the one filter
  // pass, before the chips are redrawn from the fold.
  deps.applySearch();
  renderServerSearch();
  if (!bucketOnNow(id)) return;
  // The reader asked to see them: bring the bucket's first hit into view (it
  // usually stands far above), through the scroll owner (`#1251`).
  for (const row of el("discord-log").children) {
    if (row.getAttribute("data-bucket") !== id) continue;
    if (deps.intoView) deps.intoView(row, "nearest");
    break;
  }
}

/** What the one tappable line says, from the answer as it stands. */
function serverLineWords(): string {
  const serverSearch = serverSearchNow();
  if (serverSearch.failed) return "The server could not be searched — tap for details";
  if (serverSearch.loading && serverSearch.hits.length === 0) return "Searching the server…";
  if (serverSearch.scopes.length === 0) return "Search the server";
  const fresh = serverFreshHits();
  if (fresh.length === 0) return "No more hits on the server";
  // `#1786`: the hits themselves stand in the timeline now (in-scope as cards,
  // outside behind the chip), so the foot line only opens the search's details.
  return "Server search details";
}

/** The line tapped: draw the snippets on demand, or put them away again. */
function toggleServerHits(): void {
  if (serverExpanded) {
    serverExpanded = false;
    renderServerSearch();
    return;
  }
  const stands = deps.captureCredential?.() ?? (() => true);
  if (!stands()) return;
  serverExpanded = true;
  serverExpandedFor = serverSearchNow().key;
  const serverSearch = serverSearchNow();
  // Nothing asked yet (the typing never settled, or the copy is closed): ask now.
  if (!serverSearch.loading && serverSearch.hits.length === 0 && !serverSearch.failed &&
    serverSearch.key !== "" && configApplied() && serverCopyOpen()) {
    void guardQuietly(() => serverSearchOwner.run(false))();
  }
  if (stands()) renderServerSearch();
}

/**
 * Draw the server's search as it stands (`#1762 vibe-talk-server-hits-collapsed-line`,
 * scoped by `#1786` and bucketed by `#1797 vibe-talk-search-bucket-toggles`): the
 * enabled buckets' fresh hits are placed in the timeline (home as cards, the
 * rest quoted), the bucket chip row under the search bar says each bucket's
 * count and state, and the foot keeps one tappable line opening the scope
 * line, All channels, More and Search further back. While typing nothing here
 * runs at all (the schedule is a no-op for the same search), so an answer
 * landing is the only moment the timeline gains rows.
 */

function renderServerSearch() {
  const serverSearch = serverSearchNow();
  const section = el("server-search");
  const wanted = serverSearch.key !== "";
  // `#2283 vibe-talk-root-has-rules`. The server search section standing, on the frame
  // beside its own `hidden` below, for the status pill's place.
  el("frame-body").toggleAttribute("data-server-search", wanted);
  // `#2256`: the server's line appearing at the foot lands below the row being read, held.
  if (section.hidden === wanted) {
    if (wanted) holdingHeadChange(() => { section.hidden = false; });
    else section.hidden = true;
  }
  if (!wanted) {
    serverExpanded = false;
    bucketsFor = "";
    foldReaderHits();
    clearServerHits();
    const rowOff = el("search-bucket-row");
    if (!rowOff.hidden) rowOff.hidden = true;
    markBuckets(false);
    // `#2256`: no words, no room: a cleared or closed search releases the reservation (held), so
    // the next search's first key decides it afresh and a reopened search brings no stale band.
    const mainOff = el("screen-main");
    if (mainOff.hasAttribute("data-bucket-head")) holdingHeadChange(() => mainOff.removeAttribute("data-bucket-head"));
    return;
  }
  // A typed query is a new search: its details wait for a fresh tap and its
  // buckets go back to this screen's defaults. Widening to every channel
  // (the key's first part) keeps the views the reader opened.
  const identityOf = (key: string): string => {
    try {
      const parsed = JSON.parse(key) as unknown;
      return Array.isArray(parsed) ? String(parsed[1] ?? key) : key;
    } catch (_error) {
      return key;
    }
  };
  if (serverExpanded && serverExpandedFor !== "" &&
    identityOf(serverSearch.key) !== identityOf(serverExpandedFor)) serverExpanded = false;
  const identity = identityOf(serverSearch.key);
  // `#2200`: a fresh answer (re)defaults the buckets — the loaded rows are
  // re-filtered under them at once, so the timeline and the chips never
  // speak for different searches. Only where a toggle actually moved:
  // an answer landing between keystrokes whose defaults already stand
  // must not land a settled pass in the typing (search-typing-fast).
  const togglesBefore = [...bucketOn.entries()];
  let reset = false;
  if (identity !== bucketsFor) { resetBuckets(identity, true); reset = true; }
  else if (bucketView() !== bucketsView) { resetBuckets(identity, false); reset = true; }
  if (reset && ([...bucketOn.entries()].join() !== togglesBefore.join() ||
    togglesBefore.length === 0)) deps.applySearch();
  // `#3469`: the owner replaces its record whole on a forget or a new
  // search, so identity is the generation here. A pass or a placement
  // below can notice a replacement and run the forget nested inside this
  // render, and everything cached above — the grouped hits, the counts,
  // the expanded line — describes a search nobody holds from there on.
  if (serverSearchNow() !== serverSearch) return;
  const all = serverSearchOwner.allChannels();
  // `#1786`: the bottom separator is retired — the hits stand in the
  // timeline, and the bucket row under the search bar speaks for them.
  const sep = el("server-sep");
  if (!sep.hidden) sep.hidden = true;
  const line = el("server-line") as HTMLButtonElement;
  setTextIfChanged(line, serverLineWords());
  const expanded = serverExpanded ? "true" : "false";
  if (line.getAttribute("aria-expanded") !== expanded) line.setAttribute("aria-expanded", expanded);
  const detail = el("server-detail");
  if (detail.hidden === serverExpanded) detail.hidden = !serverExpanded;
  // The bucket row under the search bar: one toggle chip per bucket in
  // scope, drawn from THE fold (`searchFoldCounts`), never from the fresh
  // hits alone. `#2200`: every in-scope chip stands while a search stands —
  // a zero count is shown, never a lone chip — so the breakdown the reader
  // sees always sums to the "X of Y loaded" line beside it.
  const grouped = bucketHits();
  const counts = searchFoldCounts(grouped);
  const view = bucketView();
  // `#2251 vibe-talk-search-current-view-scope`: a thread view is scoped to
  // its thread, so its row also stands when the thread holds no hit but
  // main or another thread does — "0 in this thread", pressed, beside the
  // offers is the reader's visible way to widen in place. Elsewhere the row
  // stands for the results the count counts, as `#2200` has it.
  let inScopeHits = 0;
  for (const def of searchBucketDefs) {
    if (def.id !== "thread" || view === "thread") inScopeHits += counts.get(def.id) || 0;
  }
  const rowStands = foldStanding() &&
    ((foldCounts()?.total || 0) > 0 || (view === "thread" && inScopeHits > 0));
  let anyChip = false;
  for (const def of searchBucketDefs) {
    const chip = bucketChip(def.id);
    if (!chip) continue;
    const inScope = def.id !== "thread" || view === "thread";
    // With no result anywhere the row stays down (the `#1899` follow-up:
    // no empty panel over the head of the list); with any result, every
    // in-scope chip stands.
    const show = inScope && rowStands;
    if (chip.hidden === show) chip.hidden = !show;
    if (!show) continue;
    anyChip = true;
    const count = counts.get(def.id) || 0;
    const words = typeof def.words === "function" ? def.words(view) : def.words;
    setTextIfChanged(chip, `${count} ${words}`);
    const pressed = bucketOnNow(def.id) ? "true" : "false";
    if (chip.getAttribute("aria-pressed") !== pressed) chip.setAttribute("aria-pressed", pressed);
  }
  // `#2200`: the list's head reservation (`--bucket-head`) stands while a
  // chip stands or an answer is pending, on this page-side flag — never on
  // chip visibility alone, so retiring the chips for a refined query (the
  // typing-fast pass) drops no reserved head and shifts nothing. Settled
  // with no chips, the reservation is released through the scroll owner,
  // whose hold puts the reader's row back at its place in the same frame,
  // so the release moves nothing they see (`#1899`).
  const screenMain = el("screen-main");
  // `#2256`: pending counts only for words with loaded hits, as the key decided (`reserveHeadRoom`):
  // words with none take no room while their answer loads, so a search that settles with no chip
  // neither adds nor releases anything under the reader. Normally already decided at the key; a
  // late add or release (fresh hits standing chips, the last chip going) is held the same way.
  const reserve = anyChip || (serverSearchNow().key !== "" && serverSearchNow().loading && searchedLoadedHits() > 0);
  if (reserve && !screenMain.hasAttribute("data-bucket-head")) {
    holdingHeadChange(() => screenMain.setAttribute("data-bucket-head", ""));
  }
  if (!reserve && screenMain.hasAttribute("data-bucket-head")) {
    holdingHeadChange(() => screenMain.removeAttribute("data-bucket-head"));
  }
  const bucketRow = el("search-bucket-row");
  // The row stands only while a chip stands (`#1899` follow-up, liaison
  // scene 80): with no bucket hits it takes no space at all, so its opaque
  // panel never covers the head of the list. While an answer is pending
  // the chips are simply not up yet; the head the row will take is the
  // panel's stable height once they land (`#243` still holds for the
  // reader's place through `preservingScroll` below). (`#1852`: Whole
  // threads moved to the search bar, so the row carries buckets alone.)
  if (bucketRow.hidden === anyChip) bucketRow.hidden = !anyChip;
  markBuckets(anyChip);
  // `#3508`: with the chips drawn, the room above is the rows they took.
  // In this same pass, so no frame ever shows the width's guess beside
  // the panel that disproves it; a refined query keeps the last measured
  // rows while its chips are retired, which is the stable room `#1899`
  // asks for, and its own chips correct it when they land.
  if (anyChip) noteBucketRows();
  // `#1901 vibe-talk-search-late-hits-shift-anchor`: a late round (a gated
  // second page, a Search-further-back grow) inserts its hits above the
  // reader's anchor with scrollTop unchanged, shifting what they read down
  // (+105.9 / +287 px measured). Hold the anchor through the placement with
  // the #1880 scroll owner's hold (`preservingScroll`): it restores the
  // anchor's rect.top after, moves nothing for insertions below it, and a
  // reader pinned at the newest end follows it there instead. The hold's
  // own scroll pass can unmark a placed card (it holds no loaded search
  // text for the filter to mark by), so the placed cards are marked again
  // after it, as `placeServerHits` marked them inside it.
  // `#2354`: hits are growth the reader did not cause ("other": the row being read holds, even at
  // the foot), except while they complete the reader's own act: the answer to the search a thread
  // was opened under (or the reader started in it), with nothing scrolled, touched or pressed since,
  // is part of that landing, followed and parked below the chip panel (`#2200`, `#2258`), as before.
  preservingScroll(() => placeServerHits(grouped), answerCompletesThreadSearch() ? "reader-act" : "other");
  if (serverSearchNow() !== serverSearch) return;
  // `#2354`: the search's full pass over what the answer placed (which rows stand, the None-match
  // line's words of `#2269`, the count), now, for every reader. It used to run only as a side
  // effect of the newest line being followed here (`scrollToNewest` redrawing the tools), so a
  // reader up the list, or one held at the foot, kept what the list said before the answer.
  applySearch();
  if (serverSearchNow() !== serverSearch) return;
  for (const row of el("discord-log").children) {
    if (row.getAttribute(SERVER_HIT_MARK) === "card") markSearchHits(row, searchParsed(searchField.query()).terms);
  }
  // (The thread-entry landing lives in the count's render, which runs on
  // every pass after the thread's messages draw; this render can precede
  // them.)
  // `#2200`: the "X of Y loaded" line reads the same fold the chips just drew.
  if (deps.refreshSearchCount) deps.refreshSearchCount();
  if (!serverExpanded) return;
  setTextIfChanged(el("search-scope"), searchScopeLine());
  const checkbox = el("search-all-channels") as HTMLInputElement;
  if (checkbox.checked !== all) checkbox.checked = all;
  const more = serverSearch.resume !== null && !serverSearch.loading && !serverSearch.failed;
  if (el("server-more").hidden === more) el("server-more").hidden = !more;
  renderSearchFurther();
}

// `#608 server-side-search`. "Search further back": the server is asked to gather this channel's older
// history next (`#602 history-settings-and-limits`' prioritize, POST .../history/prioritize), at its
// own pace under the chat service's limits; the page asks how far it has got every few seconds, says
// so on the line, and searches the server's copy again each time it holds older messages. Stop takes
// the request back (DELETE). Never automatic: the owner chose a button over background scans.

// Gathering the channel's older history — the ask, its run, the walk's state, why it failed and the
// poll (SEARCH_FURTHER_POLL_MS) — is web/src/core/search's (`createGathering`, `#624
// voice-page-modularity`); its requests and drawing it are here.

function searchFurtherOffered() {
  if (serverSearchNow().key === "" || serverSearchOwner.allChannels() || !serverCopyOpen() || serverFacts.tokenScope() === "read") return false;
  const scope = serverSearchNow().scopes[0] as SearchScope | undefined;
  return scope !== undefined && scope.state === "searched" && !scope.whole;
}

/** The line's words for a gathering under way, or "". */

function searchFurtherWords() {
  if (!searchFurtherRunning()) return "";
  if (gathering.state().failed) return `gathering older history: ${gathering.state().failed}`;
  const state = gathering.state().state;
  if (!state) return "asking the server to gather older history…";
  const reached = typeof state.reached_ms === "number" ? state.reached_ms : state.oldest_ms;
  const back = typeof reached === "number" ? ` back to ${searchMomentWords(reached)}` : "";
  const eta = typeof state.eta_s === "number" ? `, about ${Math.max(1, Math.round(state.eta_s / 60))} min left` : "";
  if (state.complete) return `gathered the whole channel${back}`;
  if (state.held_reason === "rate_limited") return `gathering older history paused by the chat service's limit${back}`;
  return `gathering older history${back}${eta}`;
}

/** Show Search further back, or Stop while a gathering this page asked for runs. */

function renderSearchFurther() {
  const button = el("search-further") as HTMLButtonElement;
  const running = searchFurtherRunning();
  const offered = running || searchFurtherOffered();
  if (button.hidden === offered) button.hidden = !offered;
  setTextIfChanged(button, running ? "Stop gathering older history" : "Search further back");
}

/** The press: ask the server to gather this channel's older history next, or take that back. */

async function searchFurtherPressed() {
  // `#3469`: the button hides with the forgotten key, but the press itself
  // never asked whether it was offered, so a stale surface could still
  // send the prioritize (or its DELETE) under a replacement nothing has
  // proved. The gathering's own poll and `grew` pass need no gate here:
  // the forget stops the run, and the schedule above stands the re-ask down.
  const stands = deps.captureCredential?.() ?? (() => true);
  if (!stands() || !configApplied()) return;
  const channel = String(selectedChannelId() || "");
  if (!channel) return;
  if (searchFurtherRunning()) {
    stopSearchFurther();
    if (!stands() || !configApplied()) return;
    await api(`/api/v1/channels/${encodeURIComponent(channel)}/history/prioritize`, { method: "DELETE" })
      .catch(() => null);
    return;
  }
  await gathering.start(channel);
}

/** All channels ticked or unticked: the server is asked again over the channels it now names. */

function chooseSearchAllChannels(on: boolean): void {
  serverSearchOwner.chooseAllChannels(on);
  scheduleServerSearch();
}

// --- searching the threads' replies further back ----------------------------------------------------
//
// `#262 search-load-older`, the cards' half. The owner's search found nothing in two columns, and the
// walk above was not enough to find it there: their left column is Main, which holds a thread's first
// message and none of its replies, and the cards on the right were searched by the replies the page
// already held (`filterSideCards`) with no way to read any further back. Measured in the page suite, a
// word said only in older replies was found nowhere in two columns, nor over the thread list, however
// far back Main was walked, where one column on All walks back and finds every one.
//
// So WHILE A SEARCH IS TYPED OVER THE CARDS — in two columns, or the thread list on its own at any
// width, a phone's included — the head of the cards says "Search replies before Oct 3": the day All's
// pages reach back to, every reply since then being held. A tap on it, or Enter in the search field
// where the cards have the keys (`searchOlderFromField`), reads All's older pages, which hold every
// thread's replies, into the channel's store, drawing them in no list; the cards are searched again by
// the replies held, a card found by them says "in replies" (`markReplyMatch`), and its thread opened
// shows what was found. Where All has no cursor of its own — never drawn, or saved on this device —
// its newest page is read first, behind the rows as a read of All behind Main is, and is not counted.
// The bounds are the walk's above, in threads: at most `SEARCH_OLDER_PAGES` pages, within
// `SEARCH_OLDER_MS`, ending at the end of the page that brings `SEARCH_OLDER_HITS` threads. Meanwhile
// the control says "Fetching… 50 older messages · Stop", and a tap on it stops the read on the wire.
//
// WHAT IT FOUND is the threads whose cards the filters show now and did not when it started, among those
// a page it read brought a message of: a thread arriving live meanwhile is shown, but is not the walk's
// find, nor ends it. Said once under the control until the search changes, with how far back the replies
// now reach. A reply it read that says every word, in a thread with no card — not in the threads loaded,
// its first message older than All reaches — is said too, so that "back to" claims no more than was
// searched. It says how it ended whatever it found: stopped, at the start of the channel, out of time,
// or with nothing more.
// Once All reaches the start of the channel no walk is offered, and a list the search empties says all
// of it is loaded (`sideListState`). Any change to the search, a thread selected on the right, the
// cards leaving the screen or another channel ends a walk where it is; one walk at a time on the page,
// with the columns' (`searchOlder`), each ending the other.
//
// THE PAGE ONLY. It reads All's older pages as a step back in All does; nothing on the server is new.

// The cards' walk under way and what the last one found, and the walk itself: one owner in
// web/src/core/search/replies.ts (`#624 voice-page-modularity`), made below where its parts are.

/**
 * Everything the cards' walk depends on: a change in any of it ends the walk, and clears
 * its note. The system-messages toggle is one of them (`#3469` review — this was the third
 * key, and the one that didn't carry it): a note saying how much a shown-state walk
 * examined described a different search once the reader hid that traffic, and
 * `noteFor` drops a note whose key no longer matches where the cards redraw.
 */

const repliesKey = () => JSON.stringify([String(selectedChannelId()), searchField.open() ? searchIdentity(searchField.query()) : null, systemShown()]);

/** All's cover in the selected channel's store, or null where no page of All has covered it. */

function allCover() {
  if (channelStore.current().channel !== String(selectedChannelId())) return null;
  return channelStore.current().views.get(viewKey("flat")) || null;
}

/** Whether All reaches the start of the channel, so that the store holds every reply it has. */

const allLoaded = () => {
  const cover = allCover();
  return Boolean(cover && cover.more === false);
};

/** Whether the right column's cards are on screen: two columns with no thread on the right, or the thread list. */

function repliesSearchOffered() {
  // `#3469`: not before the proof. The forget clears the views but leaves
  // the store naming this channel, so the cards went on offering the walk
  // and a tap or Enter read All's newest page under the replacement.
  return configApplied() && providerFacts.threading() && sideCardsShown() && searchField.open() && searchTyped(searchField.query()) &&
    channelStore.current().channel === String(selectedChannelId()) && !channelStore.current().scope && !allLoaded();
}

/** The instant All's pages reach back to, or null where that is not known. */

function repliesFloor() {
  const cover = allCover();
  return cover && cover.more !== false && Number.isFinite(cover.floor) ? cover.floor : null;
}


/** The cards the search and the read mode show now, by thread id. */

function repliesWalkHolds(walk: unknown): boolean {
  return repliesWalks.holds(walk);
}

/** End the cards' walk where it is, saying nothing of it; its read on the wire is aborted. Its promise, or null. */

function endRepliesWalk() {
  return repliesWalks.end();
}

/**
 * The control at the head of the cards and the note under it, as the walk, the search and All's reach
 * say: hidden where nothing is offered and nothing is under way. A walk that a change has made nobody's
 * ends first. The reader's place in the cards is kept as either comes or goes (`keepingCardPlace`).
 */

function renderRepliesSearch() {
  const under = repliesWalks.current();
  if (under && !repliesWalkHolds(under)) {
    endRepliesWalk();
    return;
  }
  const walk = repliesWalks.current();
  const said = repliesWalks.noteFor(repliesKey);
  const button = leftEl("side-search-replies") as HTMLButtonElement;
  const note = leftEl("side-replies-note");
  const offered = walk !== null || repliesSearchOffered();
  let label = button.textContent;
  if (walk) {
    label = walk.stopping ? "Stopping…" : searchWalkProgress(walk);
  } else if (offered) {
    // `#578 search-status-clarity`. To the minute, as the columns' control says it.
    const floor = repliesFloor();
    label = floor === null ? "Search thread replies" : `Search replies before ${searchMomentWords(floor)}`;
  }
  const draw = () => {
    if (button.hidden === offered) button.hidden = !offered;
    setTextIfChanged(note, said);
    if (note.hidden !== (said === "")) note.hidden = said === "";
  };
  if (button.hidden === offered || note.textContent !== said || note.hidden !== (said === "")) keepingCardPlace(draw);
  setTextIfChanged(button, label);
  const disabled = walk ? walk.stopping : false;
  if (button.disabled !== disabled) button.disabled = disabled;
  const name = offered && !walk ? `${label}: fetches up to ${SEARCH_OLDER_PAGES * DISCORD_PAGE_LIMIT} older messages ` +
    `of the whole channel, replies and all, from vibe-talk, and searches them here.` : "";
  if ((button.getAttribute("aria-label") || "") !== name) {
    if (name) button.setAttribute("aria-label", name);
    else button.removeAttribute("aria-label");
  }
}

/**
 * One page of the cards' walk into the channel's store, as one of All's own goes in: an older page as a
 * step back in All folds one (`applyTimelinePage`), All's cover reaching back with it and keeping its
 * cursor for All's own step back where this page is where that cover now ends; All's newest page, read
 * for a cursor, as a read of All behind Main is (`foldLateTimelinePage`), from the store's copies as it
 * was sent (`held`). Main's counts follow the replies it brings, and the cards are drawn and searched
 * again from the store.
 *
 * @param {VibeTalk.TimelineResponse} payload
 * @param {boolean} newest
 * @param {Map<string, any> | null} held
 * @param {{channel: string, canon: any}} walk
 */


/**
 * What a cards' walk that has ended says under its control: see the head of this section. And after it,
 * the matching replies it read in threads with no card (`repliesUnlisted`).
 */


/** How many threads with a reply cards' walk `walk` read saying every word have no card. */


/**
 * How cards' walk `walk` ended, and what it found: see the head of this section, and web/src/present/notices
 * `repliesWalkWords`; from this page's service name, budget and All's reach.
 *
 * @param {any} walk
 * @param {string} reason
 * @param {unknown} [failure] what the read that failed threw, with `reason` "failed"
 */


/**
 * The cards' walk back through All's older pages for the search, while one is under way, and what the last
 * one found (web/src/core/search `createRepliesWalk`, `#624 voice-page-modularity`): the bounds at the head
 * of this section, the reads, and how it ended. Reading a page, folding it and drawing the control are here.
 */

function searchReplies() {
  return repliesWalks.search();
}

/** Stop the cards' walk at the end of the read on the wire, which is aborted; its control says "Stopping…". */


function renderOlderControl() {
  const button = el("load-older") as HTMLButtonElement;
  // `#262 search-load-older`. A walk for the search that a change has made nobody's ends first, so
  // nothing below says it is still searching.
  const running = columnWork.active().searchWalk;
  if (running && !searchWalkHolds(running, columnWork.active())) endSearchWalk(columnWork.active());
  const walk = columnWork.active().searchWalk;
  // Not over the Pinned filter: its list is every pin already, and older history adds none.
  const hidden = olderPages().moreAbove !== true || pinsView().only;
  if (button.hidden !== hidden) button.hidden = hidden;
  // `#243 filter-keeps-selection`. A walk back to the message a filter change is keeping says what it
  // is doing, where the reader waits for it.
  const walking = filterChanges.walking() && !columnWork.side();
  const offered = !walking && walk === null && searchOffered();
  // A tap while a step of the scroll's is on the wire starts the search, which takes that step as its
  // first page; and a walk under way is stopped by one, unless it is already stopping.
  const disabled = walk ? walk.stopping : olderPages().inFlight && !offered;
  if (button.disabled !== disabled) button.disabled = disabled;
  let label = olderPages().inFlight ? (walking ? "Loading earlier messages…" : "Loading older messages…") : "Older messages";
  // `#2264 vibe-talk-all-view-older-load-stuck`: the server is fetching this step's rows, or could not.
  const older = olderPages();
  if (!older.inFlight && older.cursor !== null && older.pendingAt === older.cursor) {
    label = `vibe-talk is fetching older history…`;
  } else if (!older.inFlight && older.cursor !== null && older.failedAt === older.cursor) {
    label = `vibe-talk couldn't get older history. Tap to try again`;
  }
  // `#2425` follow-up: with a date window standing wholly above what is loaded, the step back would
  // search outside the reader's dates: it says so, and offers nothing.
  const outside = !walk && !walking && olderOutsideDates();
  if (outside) {
    const sent = oldestLoadedMs();
    label = `Before ${sent === null ? "these" : searchMomentWords(sent)}: outside your dates`;
    if (!button.disabled) button.disabled = true;
  }
  if (walk) {
    label = walk.stopping ? "Stopping…" : searchWalkProgress(walk);
  } else if (outside) {
    // Said above: nothing inside the dates lies further back.
  } else if (offered) {
    // `#578 search-status-clarity`. To the minute, so that every press that brings anything older moves it.
    const sent = oldestLoadedMs();
    // `#2503`: its name from the one source the passive seams that point at it read too (`stepBackName`).
    label = sent === null ? stepBackName(sent) : `${stepBackName(sent)} ${searchMomentWords(sent)}`;
  }
  setTextIfChanged(button, label);
  // `#2503`: the passive seams name this control only while it is drawn naming itself (worded each draw).
  wordPassiveSeams();
  const name = offered ? `${label}: fetches up to ${SEARCH_OLDER_PAGES * DISCORD_PAGE_LIMIT} older messages from ` +
    `vibe-talk and searches them here. Enter in the search field does the same.` : "";
  if ((button.getAttribute("aria-label") || "") !== name) {
    if (name) button.setAttribute("aria-label", name);
    else button.removeAttribute("aria-label");
  }
  renderSearchOlderNote();
}

// --- searching further back ------------------------------------------------------------------------
//
// `#262 search-load-older`. The owner, 2026-10-12: "searching for a term XYZ in two column view found
// zero hits; in one column, scrolling up while searching loaded older pages and found 3 ... 2 column
// view should not PRECLUDE loading hits". The search filters what is loaded, and a step back was fired
// only by the list's scroll position reaching its head, which under a filter nothing bounded: measured in
// Chromium, a search that emptied the list chained steps back through the channel's whole history, each
// page drawn and hidden moving the position enough to fire the next; on Main, which holds no replies,
// that is a walk to the start that finds nothing. The step back meanwhile said "Older messages" and
// nothing about finding. So the scroll's own step gives way while a filter chooses rows
// (`maybeLoadOlder`), and the search's walk below is the one way back, bounded, and the reader's.
//
// WHILE A FILTER CHOOSES ROWS (a term, Links or whose messages), each column's step back says "Search
// before Oct 3, 9:02 AM", the oldest message that column reaches back to (to the minute since `#578
// search-status-clarity`). A tap on it, or Enter in the search field, walks
// back AT MOST `SEARCH_OLDER_PAGES` older pages within `SEARCH_OLDER_MS`, and stops at the end of the
// page that brings `SEARCH_OLDER_HITS` new matches. Every tap is the reader's consent to that much and
// no more: nothing chains pages on its own. Meanwhile the control says "Fetching… 50 older messages · Stop",
// and a tap on it stops the read on the wire. Any change to the search ends the walk, and so do closing the
// right column's thread, leaving two columns, another channel or view, a jump, and a filter change's
// own walk back (`walkToFilterAnchor`). One walk at a time on the page.
//
// WHAT IT FOUND is counted only among messages older than where it started, so a message arriving
// live, or a poll, can neither stop it nor be reported as found; and in messages, as the count is. It
// is said once, under the control, until the search changes (`searchNote`), with what was fetched and
// from where, or why nothing could be (`searchWalkNote`). The matches appear under
// the control, which holds still while the walk runs, with `#250 date-separators`' line saying how many
// unmatched messages are between, and `#249 search-highlight`'s marks on them.
//
// THE PAGE ONLY. No route is new, and nothing reaches the server that a scroll up would not have sent.

/** How many older pages one tap of "Search before …", or Enter in the search field, reads at most. */

  // `#3508`: the panel wraps and unwraps as the width, the type or the
  // counts change, and not every one of those redraws the search — a
  // rotation redraws nothing here. The room follows the panel itself.
  // Sizing the list's head moves no part of the panel (it floats on its
  // anchor), so this can't answer its own change.
  if (typeof ResizeObserver === "function") {
    new ResizeObserver(() => noteBucketRows()).observe(el("search-bucket-row"));
  }


  function forgetSearchState(how: "toggle" | "credential" = "toggle"): void {
    // The walks and the gathering end first: each one reads older pages from a cursor
    // the forget is dropping, the filter's own walk back is no different, and a
    // gathering left polling would ask again on its timer and redraw the search.
    stopSearchFurther();
    endSearchWalks();
    endFilterWalk();
    repliesWalks.forgetNote();
    for (const column of [columns.main, columns.side]) {
      column.searchNote = null;
      inColumn(column, clearServerHits);
    }
    serverSearchOwner.forget();
    placedNodes.clear();
    placedFor = "";
    placedNow = [];
    placedScopeKey = "";
    seamNodes.clear();
    farMeasureGeneration += 1;
    farMeasures.clear();
    farEdges.clear();
    farBlanks.clear();
    foldCache = null;
    identityCache = null;
    // Retention rather than reuse (`#3469` fold): its key carries the search
    // ticket the forget above just moved, so it wouldn't be served again,
    // but the grouped messages themselves stayed in memory.
    bucketHitsCache = null;
    threadSearchStart = null;
    hideBucketChips();
    if (how === "credential") return;
    // An open search asks again: its key carries the toggle, so this is a new question and
    // not a re-ask of one already answered. A shut one schedules nothing.
    scheduleServerSearch();
  }

  return {
    measureFarSeams, holdingHeadChange,
    forgetSearchState,
    renderOlderControl, olderControlPressed, searchOlder, searchOlderFromField,
    searchReplies, searchOffered, searchKey, endSearchWalks, endSearchWalk, stopSearchWalk,
    renderSearchOlderNote, historyReach, renderServerSearch, searchFurtherPressed, chooseSearchAllChannels, renderRepliesSearch, scheduleServerSearch, retireStaleBuckets, channelViewWords, oldestLoadedMs, toggleServerHits, toggleBucket, serviceWords, repliesFloor, repliesSearchOffered, allCover, allLoaded, repliesKey, endRepliesWalk, bucketOnFor, foldCounts, serverAskBelowMs, serverAnsweredWholeHistory, foldsOnClear,
    dispose() { disposed = true; },
  };
}
