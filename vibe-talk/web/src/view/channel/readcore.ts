// The channel's timeline as the page reads and draws it (`#203 incremental-refresh`, `#220
// view-switch-instant`, `#226 page-energy-profile`, `#308 live-reply-in-main`, `#310
// stale-live-read-flicker`, `#316 late-counts-resurrect`; `#624 voice-page-modularity`, moved from
// the legacy script into view/channel; mu-readcore): the refresh (a full read or a chain of
// deltas), the step back, the store drawn with no request, the rows a view switch draws from
// what the store already holds, and All read behind Main for Main's counts. The wire itself —
// one read, when it was sent, in what order — is the reader's (core/sync `createTimelineReader`);
// what a landed page does to the reader's place, the chips and the other column is the page's,
// passed in. One instance for the whole page: the column is resolved on every call, and captured
// explicitly across a wait (`columnSteps`), never read ambiently after one.

import type { ChannelLayoutResponse, Message, ThreadSummary, TimelineResponse } from "../../contract/index.ts";
import {
  answerUnplaced,
  applyDiscard,
  DISCORD_PAGE_LIMIT,
  foldDeltaIn,
  foldLiveIn,
  foldPageIn,
  heldNow,
  inViewOf,
  mergedEditCopy,
  newerPageSpeaksFor,
  pageFoldIn,
  planResidency,
  projectionOf,
  restoreCanon,
  sameMessage,
  tailEditNewer,
  threadOf,
  timeOf,
} from "../../core/channels/index.ts";
import type { ChannelCanon, ChannelStore, CopyOrder, PageBoundary, PageFold, Removals, ReplyTally, ResidencyBudgetShape, SavedTimeline } from "../../core/channels/index.ts";
/** The reader (core/sync `createTimelineReader`), as this view uses it. */
export interface TimelineReaderLike {
  readTimeline(path: string, options?: { signal?: CancelSignal; asking?: () => void }): Promise<TimelineResponse>;
  timelinePath(before?: string | null, after?: string | null, reason?: string | null): string;
  readReasonOf(options: { readAs?: string; reason?: string | readonly (string | undefined)[] } | null | undefined): string | null;
  withReadReason(path: string, options: { readAs?: string; reason?: string | readonly (string | undefined)[] } | null | undefined): string;
  olderReadReason(): string;
  forwardCursor(reason: string | readonly (string | undefined)[] | undefined): string | null;
  joinedDeltas(pages: readonly TimelineResponse[]): TimelineResponse;
  landedAnswer(pages: readonly TimelineResponse[]): { messages: Message[]; threads: ThreadSummary[]; delta: { complete: boolean } | null } | null;
  staleAsOf(payload: TimelineResponse): number | null;
}
import { READ_MODE_LABELS, READ_MODE_TITLES, READ_MODE_VERBS, allNoticeWords, nextReadMode } from "../../present/rows/index.ts";
import { PENDING_REPLY_PX_DEFAULT, createOlderPager, gapsAboveFloor, islandBudget, noteRepliesLeftOut, placeStretch, removeMessage, timeOfId, typicalRowPx, upsertMessage, upsertThread } from "../../core/channels/index.ts";
import { createIslandView } from "./islandview.ts";
import { isMessageRow, patchRows, rowNewestMs, rowShown, shownRowFor } from "./rows.ts";
import { cardRunIds, threadCardId } from "./cards.ts";
import { childByClass } from "../dom/index.ts";
import { neighbourStayed, rowNeighbours } from "./cardplace.ts";
import { answeredThread } from "../../core/channels/index.ts";
import { gapCountFrom, gapHeightFromLayout, isSystemMessage, newestNewsId, newsRows } from "../../core/channels/index.ts";
import { READ_RUN_PEEL_SIZE, foldedRunText, isNoise, joinsGroup } from "../../present/rows/index.ts";
import type { CancelSignal, Cancellation, ClockPort } from "../../ports/index.ts";

/** The read lock's holder (core/sync `ReadHolder`), as this view makes one (`#3205`). */
export interface ReadHolder<Column> {
  readonly column: Column;
  readonly identity: string;
  readonly options: TimelineReadOptions | undefined;
  readonly cancellation: Cancellation | null;
  preempted: boolean;
  stillCurrent(): boolean;
}

/** The view on screen in the column being worked on (`selection()`). */
export interface TimelineSelection {
  view: string;
  threadId: string | null;
  thread: ThreadSummary | null;
}

/** The column being worked on's rows (`timelineRows()`). */
export interface TimelineRows {
  messages: Message[];
  threads: ThreadSummary[];
}

/** The column being worked on's walk back (`olderPages()`). */
export interface TimelineOlderPages {
  cursor: string | null;
  moreAbove: boolean | undefined;
  inFlight: boolean;
  step: Promise<void> | null;
  deferred: boolean;
  /** `#2264`: see `OlderPagesRecord` (web/src/view/channel/olderpages.ts). */
  pendingAt?: string | null;
  failedAt?: string | null;
  /** `#2851`: see `OlderPagesRecord`. */
  walkEndedAt?: string | null;
  walkEndedOk?: boolean;
  /** `#2426` R2: see `OlderPagesRecord`. */
  aroundSeed?: string | null;
  /** vt-older-empty-no-pending: unmarked empty steps at one cursor, bounded. */
  emptyAt?: string | null;
  emptySteps?: number;
}

/** The column being worked on's read state (`loadState()`), as far as this view touches it. */
export interface TimelineLoadState {
  generation: number;
  freshAt: number;
  freshness: string;
}

/** The column being worked on's entry state (`entryState()`), as far as this view touches it. */
export interface TimelineEntryState {
  threadOwed: string | null;
  threadAwaitsRead: boolean;
  readOwed: string | null;
}

/** One column of the two, as working on it reads it. */
export interface TimelineColumn {
  readonly selection: TimelineSelection;
  readonly rows: TimelineRows;
  readonly older: TimelineOlderPages;
  readonly load: TimelineLoadState;
  readonly entry: TimelineEntryState;
}

/** Working on a captured column across a wait (`columnSteps()`). */
export interface TimelineColumnSteps {
  readonly column: TimelineColumn;
  pause(): void;
  resume(): void;
}

/** Why a refresh was asked for (`queueDiscordLoad` merges them). */
export interface TimelineReadOptions {
  keepPosition?: boolean;
  quiet?: boolean;
  ownAct?: boolean;
  reason?: string | readonly (string | undefined)[];
  readAs?: string;
}

/** A read given up on, kept so its late answer can still land. */
export interface TimelineAbandonedRead {
  key: string;
  context: string;
  channel: string;
  view: string;
  thread: string | null;
  canon: ChannelCanon;
  column: TimelineColumn;
  sent: string | null;
  held: Map<string, Message> | null;
  sentAt: number;
  live: number;
  news: number;
  number: number;
  /** `#3469`: the credential this read captured where it started. */
  stands?: () => boolean;
}

/** What the timeline view asks of the page: the legacy names, each asked as it is needed. */
export interface TimelineViewDependencies {
  el(id: string): HTMLElement;
  /**
   * `#2276 vibe-talk-client-debug-mode`: the debug mode's span helper, where the page wires one
   * (absent, or the mode off: just the call). A thin wrap around existing calls, nothing more.
   */
  debugSpan?<T>(name: string, fn: () => T): T;

  selection(): TimelineSelection & { view: string; threadId: string | null };
  timelineRows(): TimelineRows;
  olderPages(): TimelineOlderPages;
  loadState(): TimelineLoadState;
  listState(): { newestId: string | null; backlog: number; runRows: number };
  entryState(): TimelineEntryState;
  doneState(): { archived: Set<string> };
  selectedChannelId(): string;
  channelContextKey(): string;
  channelStore: ChannelStore;
  providerFacts: { threading(): boolean };
  messageCache: {
    readMessageCache(): { scopes: Record<string, { mode: string; bookmark?: unknown; usedAt?: number } | undefined> } | null;
    writeMessageCache(cache: unknown, channel: string): void;
    forgetChannelScopes(matches: (id: string) => boolean): void;
  };
  restoreSavedBookmark(channel: string, bookmark: unknown): void;
  noteServerThreadHuesIn(messages: readonly Message[], threads: readonly ThreadSummary[], channel?: string, saved?: boolean): void;
  knownChannel(channel: string): TimelineResponse["channel"];
  viewKey(view?: string, thread?: string | null): string;
  reader: TimelineReaderLike;
  /**
   * `#2426` R5b: the current channel's layout chunk of `view` below message `before` (the R5a route,
   * from the server's copy), at most `limit` entries (one where unsaid), or null where it has none
   * (an old server, a failed read).
   */
  readChannelLayout?(view: string, before: string, limit?: number): Promise<ChannelLayoutResponse | null>;
  /** `#2867`: measure the far search seams near the reader's band, on scroll. Optional for doubles. */
  measureFarSeams?(): void;
  timelineDeltaPages: number;
  isCursorRefusal(error: unknown): boolean;
  abandonedReads: {
    held(key: string, options?: TimelineReadOptions | null): boolean;
    holdKey(): string;
    abandon<T>(answer: Promise<T>, read: { key: string; channel: string; sentAt: number; live: number; news: number; canon: unknown; generation?: number; number?: number }, land: (payload: T) => void, settled?: ((landed: boolean, unused: T | null) => void) | null): void;
    /** The toggle re-issued this read (`#3469`); absent in doubles. */
    askedAgain?(read: { key: string; channel: string; sentAt: number }, sentAt: number): void;
  };
  channelReads: {
    claim(context: string | null, holder?: ReadHolder<TimelineColumn>): boolean;
    /** `#3205`: preempt the holder for this claimant, where the lock's rule allows. Absent in doubles. */
    preempt?(column: TimelineColumn, identity: string, options?: TimelineReadOptions): boolean;
    cursorOwed(): boolean;
    oweCursor(owed: boolean): void;
    queued(column: TimelineColumn): boolean;
    payCursor(): void;
  };
  queueDiscordLoad(options?: TimelineReadOptions): void;
  finishDiscordLoad(column?: TimelineColumn): Promise<void>;
  replayLedger: { start(): unknown; mutationAwaits(): boolean };
  columnReadsSent: Map<TimelineColumn, { context: string; read: unknown; full: boolean }>;
  landAbandonedTimelineRead(payload: TimelineResponse, read: TimelineFoldRead): void;
  queuePlaceUnplaced(): void;
  heldMessage(id: string): Message | null;
  removedUpstream(id: string): boolean;
  setStatus(text: string): void;
  prepareSpeech(): void;
  guardQuietly(fn: (...args: never[]) => unknown): (...args: never[]) => unknown;
  settleReplays(read: unknown, answer: { messages: Message[]; threads: ThreadSummary[]; delta: { complete: boolean } | null } | null): void;
  liveSeen(channel: string): number;
  liveNews(channel: string): number;
  readsAsked(): number;
  readOrderNow(): number;
  sentNumberOf(payload: TimelineResponse): number;
  refreshFailed(payload: TimelineResponse): boolean;
  within<T>(ms: number, request: (signal: CancelSignal | undefined) => Promise<T>, abandoned?: ((answer: Promise<T>) => void) | null, cancellation?: Cancellation | null, caller?: CancelSignal | null, actor?: string): Promise<T>;
  /** Who a timeout on `path` names (`#3471`); absent in doubles, where vibe-talk stands. */
  actorFor?(path: string): string;
  /** `#3207`: core/api's one read timeout, handed in (this package may not name it). */
  readTimeoutMs: number;
  /** `#3205`: cancellations for a read holder's whole chain. Absent in doubles: no preemption. */
  cancellation?: { create(): Cancellation | null };
  clock: ClockPort;
  /** Whether the channel's live stream is open now, to hear the `older` event on (`#2264`). */
  streamAttached(): boolean;
  discordNode(messages: Message[]): HTMLElement;
  threadCards(threads: readonly ThreadSummary[]): HTMLElement[];
  glom(messages: readonly Message[]): Message[][];
  idsOf(row: Element | null | undefined): string[];
  rowMessages(row: Element | null | undefined): Message[];
  hiddenEmpty(message: Message): boolean;
  hidingRead(): boolean;
  readFilterKeeps(thread?: unknown): (message: Message) => boolean;
  gatheredParent(): string | null;
  observeOutgoingMessages(messages: readonly Message[]): void;
  noteArchived(payload: TimelineResponse, replace: boolean): void;
  noteFreshRead(payload: TimelineResponse, stands?: () => boolean): boolean;
  noteChannelReadFailure(error: unknown): void;
  renderChannelLoading(on: boolean, quiet?: boolean, background?: boolean): void;
  backgroundRead(options?: TimelineReadOptions): boolean;
  renderChannelNavigation(): void;
  renderChannelSeam(label: string): void;
  renderOlderControl(): void;
  renderScrollTools(): void;
  renderTodoControls(): void;
  renderChannelRows(): void;
  setChannelFreshness(state: string): void;
  renderOutgoingMessages(): void;
  channelSummary(count: number, whole: boolean | undefined, name: string): string;
  channelName(channel: TimelineResponse["channel"]): string;
  clearChannelScreen(): void;
  holdingReplyArrows(draw: () => void): void;
  holdingScrollTools<T>(draw: () => T): T;
  renderChannelFreshness(): void;
  preservingScroll(mutate: () => void): void;
  columnWork: { active(): TimelineColumn; side(): boolean };
  catchUpHeldView(words?: boolean): boolean;
  catchUpFromAll(): void;
  syncUnreadReplies(): void;
  followInOtherColumn(): void;
  keepEntryLanding(mark: unknown): boolean;
  entryLandingMark(): unknown;
  payThreadEntry(): void;
  /**
   * `#2385 vibe-talk-thread-open-layout-first`: draw or take away the boxes for the open thread's
   * replies on their way (`createPendingReplies`); `read`, a count may have risen with no read of
   * the thread on its way: read it now. Absent: no boxes.
   */
  syncPendingReplies?(options?: { read?: boolean }): void;
  /**
   * `#3505 reader-exact-resume`: rows have landed, so a reader the page reopened with may
   * find its message drawn now. Absent: no kept reader.
   */
  readerRowsLanded?(): void;
  saveChannelScope(): void;
  requestVisibleSummaries(): void;
  seamsAfterMidnight(): void;
  applySearch(): void;
  columnSteps(): TimelineColumnSteps;
  inColumn<T>(column: TimelineColumn, fn: () => T): T;
  inOtherColumn(fn: () => void): void;
  replyTally(): ReplyTally;
  unseenReplies(id: string, message: Message, tally: unknown): number;
  followPlacement(): void;
  unplacedCount(): number;
  heldUnansweredRoot(id: string | null): Message | null;
  copyLedger: CopyOrder;
  removalRecord: Removals;
  removedAfterRead(canon: ChannelCanon, id: string, versions: unknown): boolean;
  ownPostStands(id: string): boolean;
  /** `#2230`: whether message `id` was posted from this page through a confirmed card (`OwnPosts.confirmedHere`). */
  ownConfirmed?(id: string): boolean;
  foldReadState(payload: TimelineResponse, view: string): boolean;
  noteReplyGaps(payload: TimelineResponse, view: string, older: boolean, delta: boolean, before: unknown): void;
  noteServerPageBuild(payload: TimelineResponse): void;
  renderColumns(): void;
  threadPresenceNote(hasThreads: boolean | undefined, inThread: boolean): void;
  syncCanonDismissed(): void;
  olderTriggerPx: number;
  inThisColumn(fn: (...args: never[]) => unknown): (...args: never[]) => unknown;
  pinsView(): { only: boolean };
  searchOffered(): boolean;
  pullToRefresh: { fingerDown(): boolean };
  heldFilterRow(): Element | null;
  /** The row a jump just landed on, held as the place until the reader moves (`#1224`). Absent: unkept. */
  jumpAnchorRow?(): Element | null;
  scrollAnchor(area: HTMLElement): Element | null;
  /** The reader's text selection in `area` and putting it back (`#1209`), as the scroll keeper's. */
  selectionIn?(area: HTMLElement): { id: string; start: number; end: number } | null;
  restoreSelectionIn?(area: HTMLElement, selection: { id: string; start: number; end: number }): void;
  followsNewest(area: HTMLElement): boolean;
  visibleList(): HTMLElement;
  noiseSettings: { renderCount(): void };
  combineOn(): boolean;
  columns: { main: TimelineColumn; side: TimelineColumn & { mode: string } };
  sideShowing(): boolean;
  openThreadRootId(): string | null;
  isOpenThreadRoot(row: Element, rootId: string | null): boolean;
  readRunWords(row: Element): string;
  placeInReadRun(row: Element, role: string, count: number, pinned?: number, unread?: number): void;
  isPinnedId(id: unknown): boolean;
  runDaysOf(row: Element): string;
  renderReplyLinks(): void;
  leftEl(id: string): HTMLElement;
  cardRunKey(): string;
  cardRunRows(head: Element): Element[];
  screensScreen(): string;
  cardsDrawnForget(): void;
  renderSideColumn(): void;
  keepSelection(): void;
  searchField: { open(): boolean; links(): boolean; query(): string };
  authorChosen(): string;
  /** `#3506`: Unread only on the search bar. Optional for doubles. */
  unreadOnly?(): boolean;
  searchTyped(query: string): boolean;
  stillToDo(message: Message, done?: ReadonlySet<string>): boolean;
  screenBelongsToToken(): boolean;
  /**
   * Capture the credential one read belongs to (`#3469`); absent in
   * doubles, where no credential can go. The toggle's epoch can't
   * answer this: a forget moves the load generation instead, so a
   * threaded read that lost its credential swallowed the stale error
   * and answered true, and its caller read the side column under an
   * unproved replacement and re-armed the poll the forget stopped.
   */
  captureCredential?(): () => boolean;
  readModes: { hiding(): boolean; mode(): string };
  readLedger: { epoch(): number; noteSent(payload: unknown, sent: number): void };
  api(path: string, options?: { signal?: CancelSignal; asking?: () => void }): Promise<TimelineResponse>;
  currentDiscordLoad(generation: number, channel: string, readingTodo: boolean): boolean;
  noChannelWords: string;
  notePinsRevision(revision: unknown): void;
  noteBookmark(payload: unknown): void;
  plainReach: { noteNewest(saved: boolean, kept: number, before: number, messages: number, at: string | undefined): void; gapFrom(): number | null; restore(gap: number | null): void };
  noiseRenderCount(): void;
  foldedOneIds(key: string): Set<string>;
  foldedOnes: Map<string, Set<string>>;
  readRuns: { plan(rows: unknown, key: string, joins: unknown, idsFor?: unknown, forcedIds?: Set<string>, isPinned?: (id: string) => boolean, unreadOf?: (row: Element) => number): Map<Element, { role: string; count: number; pinned: number; unread: number }>; open(key: string, ids: string[]): void; peel(key: string, ids: string[]): void; mixed(): boolean };
  /** Fold every revealed row back to its head line: a message out of a fold starts collapsed. */
  collapseRevealed(rows: readonly Element[]): void;
  setReadMode(mode: string): void;
  setJumpNewest(wanted: boolean, view?: string, arrived?: number | null): void;
  scrollToNewest(): void;
  keepFilterHold(): boolean;
  unplacedNext(): number;
  threadPresence: { note(hasThreads: boolean | undefined, inThread: boolean): void };
  openThreadName(): string;
  captureScroll(): { pinned: boolean; anchor: Element | null; top: number };
  restoreScroll(mark: { pinned: boolean; anchor: Element | null; top: number }): void;
  /** Move the list by a measured delta, or put it at a measured position, through the scroll owner (`#1251 scroll-single-owner`). */
  nudge(area: HTMLElement, delta: number): void;
  toPosition(area: HTMLElement, top: number): void;
  /**
   * `#2292 vibe-talk-windowed-composer-foot-fight`: the scroll owner's composer hold, for the
   * writers here that run outside its holds (a read's landing). The held
   * composer's top where it stands in view, else null; and the owner's one write putting it
   * back there (its foot the keyboard's fitted foot, `#2277`). Absent: no composer is kept here.
   */
  heldComposerTop?(area: HTMLElement): number | null;
  keepComposer?(area: HTMLElement, beforeTop: number): boolean;
  /**
   * `#2427 vibe-talk-windowed-default-on`: how many rows a channel view keeps resident (its newest
   * window), from the device settings (core/settings/residency.ts). Absent or null: everything held
   * stays resident. `#2426` R2 reads its `islandRows` too: a far-back reader's island.
   */
  residency?(): ResidencyBudgetShape | null;
  /**
   * `#2862 vibe-talk-windowed-lists-setting`: how eagerly the list loads, from Settings' Message loading
   * (core/settings/loading.ts), read on each check: how close to the top the next older page is read, and
   * how far beyond the screen a seam fills. Absent or null: `olderTriggerPx` and the islands' own margin.
   */
  loading?(): { olderTriggerPx: number; gapFillMarginPx: number } | null;
  screensView(): string;
  renderJumpNewest(): void;
  /** Whether system messages are effectively shown (`#3469`). Absent: shown, so no fold scrubs. */
  systemShown?(): boolean;
  /** The toggle's epoch (`#3469`): a read made of several requests answers for one epoch only. */
  systemEpoch?(): number;
  /** The kept choice, before the server has said anything: a load with it on drops restored covers. */
  systemMessagesWanted?(): boolean;
}

/** What folding a late page asks: the view it read, its store and what it held. */
export interface TimelineFoldRead {
  context: string;
  channel: string;
  view: string;
  thread: string | null;
  canon: ChannelCanon;
  column?: unknown;
  sent?: string | null;
  held?: Map<string, Message> | null;
  stands?: () => boolean;
}

/** The timeline view's commands and questions: the legacy names, unchanged. */
export interface TimelineView {
  /**
   * `#2426` R3, links always work: read `target` and about ten messages each way from the server's
   * copy (`around`) and land them as an island of the current channel view (or a stretch joining
   * what it holds). True when the target is now held; false (nothing changed) when the view has no
   * islands, the server lacks the read or the target, or the reader went elsewhere meanwhile.
   */
  jumpAround(target: string, place?: (box: HTMLElement) => void): Promise<boolean>;
  /** `#2426` R4: a search hit sent whole, folded as an island of one with no read. */
  foldHitAsIsland(hit: Message): boolean;
  /**
   * `#2426` R4: whether `hit` can stand in the current view as an island (folded whole, or grown by
   * around): the one test the fold, its promise to the place-keeper and the seams all ask.
   */
  canFoldAsIsland(hit: Message): boolean;
  /**
   * `#2426` R4: a far search hit's island grows by one around read. `wanted` (asked as the read lands):
   * whether the growth is still wanted (the search it was tapped in still stands); if not, nothing lands.
   * `stillOn`: whether the reader is still where they tapped, so the hit is put where its card stands as
   * the read lands; otherwise the row being read holds, as for every landing, and nothing more moves.
   */
  growAround(target: string, stillOn?: () => boolean, wanted?: () => boolean, anchored?: (yes: boolean) => void): Promise<boolean>;
  /** `#2426` R4: the seams of the current view's held history, oldest first. */
  viewGaps(): readonly { olderId: string; olderMs: number; newerId: string; newerMs: number }[];
  /**
   * `#2867`: a stretch between two edges measured from the server's copy (its count and priced
   * actual height at `basePx`, capped in the asking at `capPx`), or null where it cannot say.
   */
  measureBetween(olderId: string, newerId: string, basePx: number, capPx: number):
    Promise<{ count: number; exact: boolean; heightPx: number | null; capped: boolean } | null>;
  /** `#2426` R4: the time of the oldest message the current view holds (its own rows), or null. */
  viewOldestMs(): number | null;
  loadCanon(channel: string): void;
  /**
   * Drop every cover, cursor and measure the reads drew (`#3469`): the store's views, the
   * residency boundaries, the plain channel's reach and the islands' seams. The rows stay —
   * ordinary rows are the same rows in either state, and the read that follows proves a new
   * stretch over them.
   */
  forgetReadState(): void;
  drawProjection(): boolean;
  walkCursorOwed(): boolean;
  heldViewRows(): Message[];
  drawHeldRows(rows: readonly Message[], freshAt: number, freshness: string): boolean;
  rowsAsDrawn(pages: readonly TimelineResponse[]): boolean;
  applyTimelinePage(payload: TimelineResponse, older?: boolean, saved?: boolean, delta?: boolean, rows?: readonly Message[] | null, held?: Map<string, Message> | null): Message[];
  renderCachedTimeline(): void;
  mutationAwaitsRead(): boolean;
  loadTimeline(options?: TimelineReadOptions): Promise<void>;
  foldLateTimelinePage(payload: TimelineResponse, read: TimelineFoldRead): void;
  loadOlderTimeline(signal?: CancelSignal): Promise<void>;
  foldLiveMessage(message: Message, live?: boolean, replayed?: boolean, read?: unknown): Message;
  /**
   * `#3206 vibe-talk-paint-landed-pages`: an edit or delete frame applied at once — merged
   * onto the held copy, or the row removed — with the reader held, the re-read behind it
   * unchanged. A tail edit only where its version is known newer; an unheld edit inserts
   * nothing. Hidden, the store takes it and nothing paints. True where it applied.
   */
  applyLiveMutation(edit: Message | null, removedId: string | null, channel: string, fromTail: boolean, hidden: boolean): boolean;
  /**
   * False where the screen wasn't the token's, or the credential went during
   * the read — a failure that lost it in its own catch included (`#3469`).
   * Throws are ordinary failures while it stands, plus the invalid refusal
   * that ended it, whose words the reader is owed.
   */
  loadDiscord(options?: TimelineReadOptions): Promise<boolean>;
  placeReplyTarget(entry: { replyTo?: unknown; channel?: string }): Promise<string | null>;
  loadOlder(signal?: CancelSignal): Promise<void> | null;
  maybeLoadOlder(): void;
  takeDeferredOlder(): void;
  takeOlderEvent(event: { channel_id?: unknown; view?: unknown; thread_id?: unknown; before?: unknown; ok?: unknown }): void;
  olderStepHeld(): boolean;
  /** False only where the row was drawn earlier than the foot (a replayed older message). */
  appendChannelRow(arriving: Message, live?: boolean, folded?: boolean): boolean;
  appendToColumns(arriving: Message, live?: boolean, replayed?: boolean): Message;
  applyReadRuns(): void;
  readRunPlan(rows: unknown, key: string, joins: unknown, idsFor?: unknown, forcedIds?: Set<string>): Map<Element, { role: string; count: number; pinned: number; unread: number }>;
  readRunRows(row: Element): Element[];
  openReadRun(row: Element): void;
  openPinnedRun(row: Element): void;
  peelReadRun(row: Element, edge: "first" | "last"): void;
  renderReadModeControl(): void;
  readRunsSuspended(): boolean;
  applyNewestPage(payload: TimelineResponse, saved?: boolean): number;
  channelReadPosition(area: HTMLElement): { wasAtNewest: boolean; previousTop: number; anchorId: string | null; anchorTop: number; around: { marks: { id: string; top: number }[]; near: ReturnType<typeof rowNeighbours> } | null };
  settleAfterRead(messages: readonly Message[], how: { area: HTMLElement; keepPosition: boolean; ownAct?: boolean; wasAtNewest: boolean; previousTop: number; anchorId?: string | null; anchorTop?: number; around?: { marks: { id: string; top: number }[]; near: ReturnType<typeof rowNeighbours> } | null; heldPlaceAt?: number; composerTop?: number | null }): void;
  landedReadPosition(area: HTMLElement, keepPosition: boolean, sentAtNewest: boolean): { wasAtNewest: boolean; keepPosition: boolean; previousTop: number; anchorId: string | null; anchorTop: number; around: { marks: { id: string; top: number }[]; near: ReturnType<typeof rowNeighbours> } | null; composerTop: number | null };
  rowIsRead(row: Element): boolean;
  rowIsUnread(row: Element): boolean;
  cycleReadMode(): void;
  inView(message: Message, view: string, thread: string | null, scope?: string | null): boolean;
  foldTimelinePage(payload: TimelineResponse, older: boolean, view?: string, thread?: string | null, held?: Map<string, Message> | null): void;
  foldTimelineDelta(payload: TimelineResponse, sent: string | null, view?: string, thread?: string | null): boolean;
  projectView(view?: string, thread?: string | null): Message[] | null;
  holdingMessage(mutate: () => void): void;
  dispose(): void;
}

/** `#2426` R3: a link's first fill, messages each way around its target (owner choice O3: about ten). */
const LINK_AROUND_EACH_WAY = 10;
/**
 * `#2264 vibe-talk-all-view-older-load-stuck`: how long after a pending step back the page asks again
 * by itself, with no live stream open to hear the walk end on (live delivery off, or the stream down),
 * and with one, as the backstop for an `older` event a reconnect lost. Either repeat costs the server
 * nothing upstream: it begins no walk while the view's walk runs.
 */
export const OLDER_RECHECK_UNATTACHED_MS = 15000;
export const OLDER_RECHECK_ATTACHED_MS = 30000;
/**
 * vt-older-empty-no-pending: an empty step at the same cursor that says more
 * exists is pending by definition, whatever marks it carries (measured: the
 * retake after a pending step answered empty, has_more, no older_pending, no
 * refresh_failed, and the reader at the top stalled). Unmarked, it is retaken
 * soon and bounded; a walk that keeps answering nothing becomes the failed
 * state the reader can retry knowingly, never a loop.
 */
export const OLDER_EMPTY_RECHECK_MS = 15000;
const OLDER_EMPTY_STEPS = 10;
export function emptyOlderRetry(
  record: { emptyAt?: string | null; emptySteps?: number }, sent: string,
): boolean {
  if (record.emptyAt !== sent) { record.emptyAt = sent; record.emptySteps = 0; }
  record.emptySteps = (record.emptySteps || 0) + 1;
  return record.emptySteps <= OLDER_EMPTY_STEPS;
}

/** How many older pages `pagesBackTo` follows at most. */
const REPLY_JUMP_PAGES = 5;

/** The timeline view over `deps`: reads drawn, pages folded, the walk back walked. */
export function createTimelineView(deps: TimelineViewDependencies): TimelineView {
  const el = deps.el;
  // `#2276`: the debug mode's span helper, or the plain call where the page wires none.
  const span = <T>(name: string, fn: () => T): T => (deps.debugSpan ? deps.debugSpan(name, fn) : fn());
  const selection = deps.selection;
  const timelineRows = deps.timelineRows;
  const olderPages = deps.olderPages;
  const loadState = deps.loadState;
  const listState = deps.listState;
  const entryState = deps.entryState;
  const doneState = deps.doneState;
  const selectedChannelId = deps.selectedChannelId;
  const channelContextKey = deps.channelContextKey;
  const channelStore = deps.channelStore;
  const providerFacts = deps.providerFacts;
  const messageCache = deps.messageCache;
  const timelineReader = deps.reader;
  const TIMELINE_DELTA_PAGES = deps.timelineDeltaPages;
  const isCursorRefusal = deps.isCursorRefusal;
  const abandonedReads = deps.abandonedReads;
  const channelReads = deps.channelReads;
  const queueDiscordLoad = deps.queueDiscordLoad;
  const finishDiscordLoad = deps.finishDiscordLoad;
  const sentNumberOf = deps.sentNumberOf;
  const refreshFailed = deps.refreshFailed;
  const within = deps.within;
  const CHANNEL_READ_TIMEOUT_MS = deps.readTimeoutMs;
  // `#3471 provider-name-from-backend`: every read here is one channel's, so its timeout
  // names that channel's service, taken from the path as the request goes out. A reader
  // who switches channel while it's on the wire can't rename the read they left.
  const readWithin = <T>(path: string, request: (signal: CancelSignal | undefined) => Promise<T>,
    abandoned?: ((answer: Promise<T>) => void) | null, cancellation?: Cancellation | null,
    caller?: CancelSignal | null): Promise<T> =>
    within(CHANNEL_READ_TIMEOUT_MS, request, abandoned, cancellation, caller, deps.actorFor?.(path));
  const copyLedger = deps.copyLedger;
  const removalRecord = deps.removalRecord;
  const removedAfterRead = deps.removedAfterRead;
  const ownPostStands = deps.ownPostStands;
  const readOrder = { asked: () => deps.readsAsked() };
  const orderNow = () => deps.readOrderNow();
  const liveEvents = { seen: (channel: string) => deps.liveSeen(channel), news: (channel: string) => deps.liveNews(channel) };
  const replayLedger = deps.replayLedger;
  const columnReadsSent = deps.columnReadsSent;
  const landAbandonedTimelineRead = deps.landAbandonedTimelineRead;
  const queuePlaceUnplaced = deps.queuePlaceUnplaced;
  const setStatus = deps.setStatus;
  const guardQuietly = deps.guardQuietly;
  const readAloudOwner = () => ({ prepareSpeech: deps.prepareSpeech });
  const renderChannelFreshness = deps.renderChannelFreshness;
  const searchField = deps.searchField;
  const authorFilters = { chosen: () => deps.authorChosen() };
  const searchTyped = deps.searchTyped;
  const cardsDrawn = { forget: () => deps.cardsDrawnForget() };
  const renderSideColumn = deps.renderSideColumn;
  const keepSelection = deps.keepSelection;
  const stillToDo = deps.stillToDo;
  const inThisColumn = deps.inThisColumn;
  const pinsView = deps.pinsView;
  const searchOffered = deps.searchOffered;
  const pullToRefresh = deps.pullToRefresh;
  const heldFilterRow = deps.heldFilterRow;
  const jumpAnchorRow = deps.jumpAnchorRow;
  const scrollAnchor = deps.scrollAnchor;
  const followsNewest = deps.followsNewest;
  const visibleList = deps.visibleList;
  const noiseSettings = deps.noiseSettings;
  const combineSwitch = { on: () => deps.combineOn() };
  const columns = deps.columns;
  const sideShowing = deps.sideShowing;
  const openThreadRootId = deps.openThreadRootId;
  const isOpenThreadRoot = deps.isOpenThreadRoot;
  const readRunWords = deps.readRunWords;
  const placeInReadRun = deps.placeInReadRun;
  const runDaysOf = deps.runDaysOf;
  const renderReplyLinks = deps.renderReplyLinks;
  const leftEl = deps.leftEl;
  const cardRunKey = deps.cardRunKey;
  const cardRunRows = deps.cardRunRows;
  const OLDER_TRIGGER_PX = deps.olderTriggerPx;
  /** `#2862`: the Message loading choice's numbers, or null for the shipped ones. */
  const loadingNow = (): { olderTriggerPx: number; gapFillMarginPx: number } | null => (deps.loading ? deps.loading() : null);
  const preservingScroll = deps.preservingScroll;
  const columnWork = deps.columnWork;
  const settleReplays = deps.settleReplays;
  const unplacedArrivals = { count: () => deps.unplacedCount(), next: () => deps.unplacedNext() };
  const noteServerPageBuild = deps.noteServerPageBuild;
  const capture = (): (() => boolean) => deps.captureCredential?.() ?? (() => true);
  const noteServerThreadHuesIn = deps.noteServerThreadHuesIn;
  const renderColumns = deps.renderColumns;
  const foldReadState = deps.foldReadState;
  const noteReplyGaps = deps.noteReplyGaps;
  const captureScroll = deps.captureScroll;
  const restoreScroll = deps.restoreScroll;
  const renderJumpNewest = deps.renderJumpNewest;
  const threadPresence = deps.threadPresence;
  const openThreadName = deps.openThreadName;
  const discordNode = deps.discordNode;
  const threadCards = deps.threadCards;
  const glom = deps.glom;
  // `#2426` R5b + `#2867`: a stretch between two edges measured from the server's copy — its count
  // from the edges' places in the view (`newer`, how many are at or newer than each), and its priced
  // actual height from a layout chunk below the newer edge, priced only until the cap is reached
  // (each entry prices at least the base, so `ceil(cap / base)` entries always settle it; the newer
  // edge's own one-entry answer already carries the first). A measure costs at most three reads per
  // edge pair, asked once: each read is a range count on the server (about 1.5 SQLite steps per
  // newer message): load-invariant, never per frame.
  const measureBetween = async (olderId: string, newerId: string, basePx: number, capPx: number):
    Promise<{ count: number; exact: boolean; heightPx: number | null; capped: boolean } | null> => {
    // `#3469`: one measure is two or three reads, and the central client re-issues only the
    // one that was on the wire when the toggle moved. An edge answered before it and an edge
    // answered after would count a stretch that exists in neither state, so the whole measure
    // goes again — the same rule the client applies to one request, at this size.
    const stands = capture();
    if (!stands()) return null;
    for (;;) {
      const epoch = deps.systemEpoch ? deps.systemEpoch() : 0;
      const measured = await measureOnce(olderId, newerId, basePx, capPx, stands);
      // A credential that went isn't measured again (`#3469`): the
      // toggle's re-issue would read the layout under its replacement.
      if (!stands()) return null;
      if (!deps.systemEpoch || deps.systemEpoch() === epoch) return measured;
    }
  };
  const measureOnce = async (olderId: string, newerId: string, basePx: number, capPx: number, stands: () => boolean):
    Promise<{ count: number; exact: boolean; heightPx: number | null; capped: boolean } | null> => {
    const view = selection().view;
    if (!deps.readChannelLayout || (view !== "main" && view !== "flat")) return null;
    const [older, newer] = await Promise.all([deps.readChannelLayout(view, olderId), deps.readChannelLayout(view, newerId)]);
    if (!stands()) return null;
    if (!older || !newer || older.total === null || newer.total === null) return null;
    const count = gapCountFrom(older.newer, newer.newer);
    if (count === null) return null;
    const exact = older.total_exact && newer.total_exact;
    if (count === 0) return { count, exact, heightPx: 0, capped: false };
    const needed = basePx > 0 && Number.isFinite(basePx) && capPx > 0 && Number.isFinite(capPx)
      ? Math.max(1, Math.ceil(capPx / basePx)) : count;
    let entries = newer.entries;
    if (needed > 1) {
      const chunk = await deps.readChannelLayout(view, newerId, Math.min(count, needed));
      if (!stands()) return null;
      if (chunk && chunk.total !== null) entries = chunk.entries;
    }
    const priced = gapHeightFromLayout(entries, count, basePx, capPx);
    if (!priced) return { count, exact, heightPx: null, capped: false };
    return {
      count,
      exact,
      heightPx: priced.complete ? priced.heightPx : null,
      capped: !priced.complete && priced.heightPx >= capPx,
    };
  };

  // `#2426` R2: the islands of the channel list (islandview.ts): a far-back reader's island breaks
  // off from the newest window, the stretch between is let go of and stands as a seam, and a seam
  // fills from the side the reader comes from. Channel views of a threading provider only: a
  // provider without threads draws its older steps straight into the list, not from the store.
  const islands = createIslandView({
    list: () => el("discord-log"),
    area: () => el("scroll-area"),
    canon: () => channelStore.current(),
    viewKey: () => viewKey(),
    view: () => selection().view,
    shown: () => timelineRows().messages,
    readingRow: () => (jumpAnchorRow ? jumpAnchorRow() : null) || heldFilterRow() || scrollAnchor(el("scroll-area")),
    idsOf: (row) => idsOf(row),
    // The residency layer's pins (#2427: the jump anchor, the selection, a row being replied to, read
    // aloud or pending) and the placed search hits (#2422), which stay while the search stands.
    pinned: () => new Set([...residencyPins(),
      ...[...el("discord-log").children].filter((row) => row.hasAttribute("data-server-hit")).flatMap((row) => idsOf(row))]),
    searchOpen: () => searchOffered(),
    filtering: () => readRunsSuspended(),
    budget: () => {
      const view = selection().view;
      if (!providerFacts.threading() || (view !== "main" && view !== "flat") || screens.view() !== "discord") return null;
      const resident = deps.residency ? deps.residency() : null;
      if (resident) return { newestRows: resident.newestRows, islandRows: resident.islandRows };
      return islandBudget((el("scroll-area").clientWidth || 0) < 600);
    },
    // `#2862`: how far out a seam starts filling, as Message loading says.
    fillMarginPx: () => {
      const loading = loadingNow();
      return loading ? loading.gapFillMarginPx : null;
    },
    holding: (change) => preservingScroll(change),
    // `#2551 search-fill-unfiltered`: a fill (or a break-off) redraws inside `holding`. Where a filter chooses rows,
    // the search's pass over what it brought runs in the same anchored mutation (as `#262` for a step back), so the
    // rows the filter hides never stand: a seam tapped before a search, whose read answers once the words and Mine
    // are in, showed every row it read.
    redraw: () => {
      islandRedraw();
      if (readRunsSuspended()) applySearch();
    },
    measureBetween,
    readAround: async (id, below, above) => {
      const path = `${timelineReader.timelinePath(null, null, "older")}&around=${encodeURIComponent(id)}&below=${below}&above=${above}`;
      try {
        return await readWithin(path, (signal) => timelineReader.readTimeline(path, { signal }));
      } catch (_error) {
        return null;
      }
    },
    foldAround: (payload) => foldAroundPage(payload),
    forget: (ids) => { const canon = channelStore.current(); for (const id of ids) removeMessage(canon, id); },
    trimTop: (firstId, firstMs) => {
      const cover = channelStore.current().views.get(viewKey());
      if (cover) {
        cover.floor = firstMs;
        cover.more = true;
        cover.cursor = null;
      }
      olderPages().cursor = null;
      olderPages().moreAbove = true;
      olderPages().aroundSeed = firstId;
    },
    save: () => saveChannelScope(),
    captureCredential: deps.captureCredential,
    now: () => Date.now(),
  });

  const idsOf = deps.idsOf;
  const rowMessages = deps.rowMessages;
  const hiddenEmpty = deps.hiddenEmpty;
  const hidingRead = deps.hidingRead;
  const readFilterKeeps = deps.readFilterKeeps;
  const gatheredParent = deps.gatheredParent;
  const observeOutgoingMessages = deps.observeOutgoingMessages;
  const noteArchived = deps.noteArchived;
  const noteFreshRead = deps.noteFreshRead;
  const noteChannelReadFailure = deps.noteChannelReadFailure;
  const renderChannelLoading = deps.renderChannelLoading;
  const backgroundRead = deps.backgroundRead;
  const renderChannelNavigation = deps.renderChannelNavigation;
  const renderChannelSeam = deps.renderChannelSeam;
  const renderOlderControl = deps.renderOlderControl;
  const renderScrollTools = deps.renderScrollTools;
  const renderTodoControls = deps.renderTodoControls;
  const renderChannelRows = deps.renderChannelRows;
  const setChannelFreshness = deps.setChannelFreshness;
  const renderOutgoingMessages = deps.renderOutgoingMessages;
  const channelSummary = deps.channelSummary;
  const channelName = deps.channelName;
  const clearChannelScreen = deps.clearChannelScreen;
  const holdingReplyArrows = deps.holdingReplyArrows;
  const holdingScrollTools = deps.holdingScrollTools;
  const catchUpHeldView = deps.catchUpHeldView;
  const catchUpFromAll = deps.catchUpFromAll;
  const syncUnreadReplies = deps.syncUnreadReplies;
  const followInOtherColumn = deps.followInOtherColumn;
  const keepEntryLanding = deps.keepEntryLanding;
  const entryLandingMark = deps.entryLandingMark;
  const payThreadEntry = deps.payThreadEntry;
  const syncPendingReplies = (options?: { read?: boolean }): void => {
    if (deps.syncPendingReplies) deps.syncPendingReplies(options);
    // `#3505`: every landed reading settles here, which is when a kept reader can be cued.
    if (deps.readerRowsLanded) deps.readerRowsLanded();
  };
  const saveChannelScope = deps.saveChannelScope;
  const requestVisibleSummaries = deps.requestVisibleSummaries;
  const seamsAfterMidnight = deps.seamsAfterMidnight;
  const applySearch = deps.applySearch;
  const columnSteps = deps.columnSteps;
  const inColumn = deps.inColumn;
  const inOtherColumn = deps.inOtherColumn;
  const replyTally = deps.replyTally;
  const heldUnansweredRoot = deps.heldUnansweredRoot;
  const restoreSavedBookmark = deps.restoreSavedBookmark;
  const knownChannel = deps.knownChannel;
  const screens = { view: () => deps.screensView() };
  const olderPager = createOlderPager();
  const screenBelongsToToken = deps.screenBelongsToToken;
  const readModes = deps.readModes;
  const readLedger = deps.readLedger;
  const api = deps.api;
  const currentDiscordLoad = deps.currentDiscordLoad;

  const plainReach = deps.plainReach;
  const foldedOneIds = deps.foldedOneIds;
  const foldedOnes = deps.foldedOnes;
  const readRuns = deps.readRuns;
  const setReadMode = deps.setReadMode;
  const setJumpNewest = deps.setJumpNewest;
  const scrollToNewest = deps.scrollToNewest;
  const keepFilterHold = deps.keepFilterHold;
  let disposed = false;
  const unchangedDeltas = new WeakSet<object>();

const viewKey = deps.viewKey;

/** Whether `message` belongs in `view` (web/src/core/channels `inViewOf`), in this channel's scope by default. */

function inView(message: Message, view: string, thread: string | null, scope: string | null = channelStore.current().scope): boolean {
  return inViewOf(message, view, thread, scope);
}

// `mergeIntoCanon` and `upsertThreadSummary` are web/src/core/channels's, and take the store they
// fold into (`#624 voice-page-modularity`).


/**
 * Fold a page read for a view — the current one by default — into the store. Never a message removed
 * upstream after the read was sent; and `held`, when given, is the store's copies as a late read was
 * sent (`heldNow`): it is folded only over the copies older than it (`pageFold`, `#316
 * late-counts-resurrect`, `#310 stale-live-read-flicker`). What it takes stands where it was sent
 * (`copyOrder`).
 *
 * @param {any} payload
 * @param {boolean} older
 * @param {string} [view]
 * @param {string | null} [thread]
 * @param {Map<string, any> | null} [held]
 */

function pageFold(canon: ChannelCanon, payload: TimelineResponse, held: Map<string, Message> | null): PageFold {
  return pageFoldIn(canon, payload, held, {
    number: sentNumberOf(payload),
    ledger: copyLedger,
    removedAfterRead,
    newerPageSpeaksFor,
    ownPostStands,
  });
}

/**
 * Fold a DELTA — what changed in a view since its forward cursor — into the store (web/src/core/channels
 * `foldDeltaIn`, `#203 incremental-refresh`, which says why each rule is what it is): false, and nothing
 * touched, when the cover no longer holds the cursor the read was sent with. What it does to the page
 * besides the store is passed in, to happen where it always did: Done forgotten for a deleted message,
 * read state folded, the replies the store lacks noted, an unchanged delta marked (`unchangedDeltas`).
 */

function foldTimelinePage(payload: TimelineResponse, older: boolean, view: string = selection().view, thread: string | null = selection().threadId, held: Map<string, Message> | null = null): void {
  const channel = String(selectedChannelId());
  // `#529 page-build-stale-notice`.
  noteServerPageBuild(payload);
  // `#427 server-thread-hues`: the colours this read carries, taken before anything it brought
  // is drawn, so its rows never show a fallback colour the server has already decided.
  noteServerThreadHuesIn(payload.messages || [],
    [...(payload.threads || []), payload.thread].filter((x): x is ThreadSummary => Boolean(x)), channel);
  if (channelStore.current().channel !== channel) {
    loadCanon(channel);
    // Copies of another store say nothing of this one's.
    held = null;
  }
  // The store's part (web/src/core/channels `foldPageIn`); what it does to the page besides the store is
  // passed in, to happen where it always did.
  foldPageIn(channelStore.current(), payload, older, view, thread, viewKey(view, thread), held, {
    ledger: copyLedger,
    removals: removalRecord,
    numberOf: () => sentNumberOf(payload),
    foldOf: (heldNow) => pageFold(channelStore.current(), payload, heldNow),
    scopeChanged: () => {
      Promise.resolve().then(renderColumns);
    },
    staleAsOf: () => timelineReader.staleAsOf(payload),
    foldReadState: () => {
      foldReadState(payload, view);
    },
    noteReplyGaps: (before) => noteReplyGaps(payload, view, older, false, before),
    systemShown: () => (deps.systemShown ? deps.systemShown() : true),
  });
  notePageBoundary(payload, view, viewKey(view, thread));
}

/**
 * What a page of a view, `payload`, may fold into store `canon` (web/src/core/channels `pageFoldIn`,
 * `#316 late-counts-resurrect`, which says why each rule is what it is), its read placed in the order of
 * reads (`sentNumberOf`), with the copy ledger, the server's record of removals (`removedAfterRead`),
 * whether a newer newest page speaks for a message (`newerPageSpeaksFor`) and whether the reader's own
 * fresh post stands (`ownPostStands`).
 *
 * @param {any} canon
 * @param {VibeTalk.TimelineResponse} payload
 * @param {Map<string, any> | null} held
 */

function foldTimelineDelta(payload: TimelineResponse, sent: string | null, view: string = selection().view, thread: string | null = selection().threadId): boolean {
  // `#529 page-build-stale-notice`: a delta says which page the server serves as a full read does.
  noteServerPageBuild(payload);
  // `#427 server-thread-hues`: a delta's new threads carry their colours, as a page's do.
  noteServerThreadHuesIn(payload.messages || [],
    [...(payload.threads || []), payload.thread].filter((x): x is ThreadSummary => Boolean(x)));
  return foldDeltaIn(channelStore.current(), payload, sent, view, viewKey(view, thread), {
    ledger: copyLedger,
    removals: removalRecord,
    numberOf: () => sentNumberOf(payload),
    readsSent: () => readOrder.asked(),
    forgetArchived: (id) => doneState().archived.delete(id),
    foldReadState: () => foldReadState(payload, view),
    noteReplyGaps: (before) => noteReplyGaps(payload, view, false, true, before),
    markUnchanged: () => { unchangedDeltas.add(payload); },
    staleAsOf: () => timelineReader.staleAsOf(payload),
    systemShown: () => (deps.systemShown ? deps.systemShown() : true),
  });
}

/** The delta pages `foldTimelineDelta` found changed nothing. `#226 page-energy-profile`. */

function foldLiveMessage(message: Message, live = false, replayed = false, read: number | null = null): Message {
  const channel = String(selectedChannelId());
  if (channelStore.current().channel !== channel) loadCanon(channel);
  // `#427 server-thread-hues`: a live message carries its thread's colour, taken before it is
  // drawn — a thread met first through the stream is the server's colour from its first row.
  noteServerThreadHuesIn([message], [], channel);
  return foldLiveIn(channelStore.current(), message, live, replayed, read, {
    ledger: copyLedger,
    orderNow: () => orderNow(),
    nextArrival: () => unplacedArrivals.next() as number,
  });
}

/**
 * `#3206 vibe-talk-paint-landed-pages`: what an edit or delete frame already knows, painted
 * at once instead of waiting out the lock and a re-read — which still follows, unchanged, to
 * reconcile labels, counts and cards. Threading: the merged copy stands at `orderNow()`, not
 * as posted (`foldLiveIn`'s held-copy rule would let a read already on the wire take its stale
 * copy back over the edit), and each covered column redraws from the store with its reader
 * held (`followPlacement`); an uncovered view and the thread cards keep what they had until
 * the re-read. A plain channel's rows are the DOM, rebuilt from the drawn constituents and
 * patched in place under the same hold.
 */
function applyLiveMutation(edit: Message | null, removedId: string | null, channel: string, fromTail: boolean, hidden: boolean): boolean {
  const stands = capture();
  if (!stands() || String(channel) !== String(selectedChannelId())) return false;
  const id = String(edit ? edit.id : removedId);
  if (providerFacts.threading()) {
    const canon = channelStore.current();
    if (canon.channel !== String(channel)) return false;
    if (edit) {
      const held = canon.messages.find((copy) => String(copy.id) === id);
      if (!held || (fromTail && !tailEditNewer(held, edit))) return false;
      const merged = mergedEditCopy(held, edit);
      upsertMessage(canon, merged);
      copyLedger.orderCopy(merged, orderNow());
      if (threadOf(merged)) canon.unplaced.delete(id);
    } else {
      if (!removeMessage(canon, id)) return false;
      canon.dismissed.delete(id);
      doneState().archived.delete(id);
    }
    if (hidden) saveChannelScope();
    else deps.followPlacement();
    return stands();
  }
  return inColumn(columns.main, () => {
    const list = el("discord-log");
    const drawn = [...list.children].flatMap((row) => rowMessages(row));
    const held = drawn.find((copy) => String(copy.id) === id);
    if (!held || (edit && fromTail && !tailEditNewer(held, edit))) return false;
    const rows = (edit
      ? drawn.map((copy) => (String(copy.id) === id ? mergedEditCopy(copy, edit) : copy))
      : drawn.filter((copy) => String(copy.id) !== id)).filter((copy) => !hiddenEmpty(copy));
    holdingMessage(() => {
      patchRows(list, glom(rows), (group) => discordNode(group), [], (was, incoming) => was === incoming, selection().view);
      islands.placeGaps();
      holdingReplyArrows(renderChannelRows);
      renderOlderControl();
    });
    return true;
  });
}

/**
 * The current view's rows from the store, or null when no page has covered this view
 * (web/src/core/channels `projectionOf`).
 */

function projectView(view: string = selection().view, thread: string | null = selection().threadId): Message[] | null {
  return projectionOf(channelStore.current(), viewKey(view, thread), view, thread) as Message[];
}

/** The read state of the rows on screen is the store's read state for those rows. */

function holdingMessage(mutate: () => void): void {
  const area = el("scroll-area");
  const mark = captureScroll();
  // `#1976 vibe-talk-client-perf`: the position's anchor is the mark's, when
  // the mark holds a row of the list on screen. Both captures prefer the
  // jump's landed row, then a filter's held row, then the first drawn row
  // past the edge, in that order and with nothing between them, so asking
  // again only re-ran the anchor's binary search and re-read its top (~12
  // rect reads of every e). A mark holding anything else — a search walk's
  // chip, a row of another list, nothing — is not the position's answer,
  // and the position is captured whole, as before.
  const known = screens.view() === "discord" && mark.anchor && mark.anchor.parentNode === visibleList()
    ? { row: mark.anchor, top: mark.top } : null;
  const position = channelReadPosition(area, known);
  mutate();
  if (mark.pinned || (mark.anchor && mark.anchor.parentNode)) {
    restoreScroll(mark);
    return;
  }
  const held = heldRowAfter(position);
  if (held && screens.view() === "discord") deps.nudge(area, held.row.getBoundingClientRect().top - held.top);
  renderJumpNewest();
}

/** Re-project the already fetched timeline after a local preference or archive change. */

function loadCanon(channel: string): void {
  channelStore.open(channel);
  const cache = messageCache.readMessageCache();
  const entry = cache ? cache.scopes[String(channel)] : undefined;
  if (!entry || entry.mode !== "timeline") return;
  // What the device kept of it (web/src/core/channels `restoreCanon`).
  restoreCanon(channelStore.current(), entry as SavedTimeline);
  // `#3469`: a load with the switch on keeps the saved rows and drops every restored cover.
  // The device never saved a system row, so a cover here claims a stretch that's missing
  // exactly the rows the reader asked for — and with a cover standing, the read that follows
  // could be a delta, which would never bring them. Taken from the kept choice rather than
  // the effective one, because the server hasn't said anything yet and the rows it may not
  // be able to class are the same rows either way. The price is the saved list until that
  // read lands, since nothing proves a view complete meanwhile.
  if (deps.systemMessagesWanted && deps.systemMessagesWanted()) channelStore.current().views.clear();
  restoreSavedBookmark(channel, entry.bookmark);
  // `#427 server-thread-hues`: the saved rows were saved as they were served, colours on them,
  // so a reload draws the server's colours before any read lands — not this browser's fallback.
  noteServerThreadHuesIn(channelStore.current().messages, channelStore.current().threads, String(channel), true);
  entry.usedAt = Date.now();
  messageCache.writeMessageCache(cache, String(channel));
}

/**
 * `#3469`: everything a read proved goes, and nothing a read brought does. A cover is a claim
 * about a stretch — complete, floored here, continuing from this cursor, with these gaps in it —
 * and every word of that claim was drawn under one flag. Keeping one would let the next read be
 * a delta from its cursor, which is precisely the read that can't bring the rows just shown or
 * take away the ones just hidden. Residency boundaries and the plain reach are the same claim in
 * other shapes, and a column's sent record would let a refresh soon after count this view as
 * read already.
 */
function forgetReadState(): void {
  channelStore.current().views.clear();
  residencyBoundaries.clear();
  columnReadsSent.clear();
  plainReach.restore(null);
  islands.forget();
}

/**
 * Draw the current view from the store, with no request. False when no page has covered it. Saved
 * rows go through the same applier a read uses, so they are built, filtered and grouped exactly as
 * fetched ones — but WITHOUT retiring anything from the outbox: only the server seeing a message
 * proves it was delivered.
 */

function drawProjection(): boolean {
  const cover = channelStore.current().views.get(viewKey());
  if (!cover) return false;
  const channel = selectedChannelId();
  const payload = {
    channel: knownChannel(channel),
    thread: selection().view === "thread"
      ? channelStore.current().threads.find((held) => String(held.id) === selection().threadId) || selection().thread
      : null,
    has_threads: channelStore.current().hasThreads,
    has_more: cover.more,
    next_before: cover.cursor,
    notice: cover.notice,
    dismissed: [...channelStore.current().dismissed],
  };
  try {
    timelineRows().messages = [];
    timelineRows().threads = [];
    applyTimelinePage(payload as TimelineResponse, false, true);
  } catch (_error) {
    // A saved row this version cannot draw is a damaged entry, not a reason to break the page.
    clearChannelScreen();
    messageCache.forgetChannelScopes((id) => id === String(channel));
    return false;
  }
  listState().newestId = newestNewsId(timelineRows().messages);
  loadState().freshAt = cover.at;
  delete cover.landedHidden;
  setChannelFreshness(cover.live ? "fresh" : "saved");
  // Main drawn from All's cover, read in this page: older history is known to exist, and the step
  // back to it is Main's own first read (`walkCursorOwed`). `#220 view-switch-instant`.
  if (cover.fromAll && cover.live && cover.more) {
    olderPages().moreAbove = true;
    renderOlderControl();
  }
  // A delivered send whose row is saved here shows once, as that row — but its receipt stays until
  // the server itself is seen to have the message.
  renderOutgoingMessages();
  return true;
}

/**
 * `#2427 vibe-talk-windowed-default-on`: the page boundaries each view's reads folded, by channel
 * and view key: the oldest row of a page that said more exists, and the cursor that reads exactly
 * what is older than it. Residency gives rows up only down to one of these, so the walk back
 * starts where the kept rows begin (core/channels/residency.ts).
 */
const residencyBoundaries = new Map<string, PageBoundary[]>();
const RESIDENCY_BOUNDARIES_KEPT = 64;
let residencyApplying = false;

function boundaryKey(key: string): string {
  return `${channelStore.current().channel}\u0000${key}`;
}

/** Note the boundary a folded page of `view` (under view key `key`) gives, if it gives one. */
function notePageBoundary(payload: TimelineResponse, view: string, key: string): void {
  if (view !== "main" && view !== "flat") return;
  const messages = payload.messages || [];
  const oldest = messages[0] as Message | undefined;
  if (payload.has_more !== true || !payload.next_before || !oldest) return;
  const oldestMs = timeOf(oldest, "timestamp");
  if (!Number.isFinite(oldestMs)) return;
  const held = residencyBoundaries.get(boundaryKey(key)) || [];
  const kept = held.filter((boundary) => boundary.oldestId !== String(oldest.id));
  kept.push({ oldestId: String(oldest.id), oldestMs, nextBefore: String(payload.next_before) });
  residencyBoundaries.set(boundaryKey(key), kept.slice(-RESIDENCY_BOUNDARIES_KEPT));
}

/** The ids the reader's text selection touches in the list: never given up while it stands. */
function selectedRowIds(list: HTMLElement): string[] {
  const chosen = document.getSelection();
  if (!chosen || chosen.isCollapsed || chosen.rangeCount === 0) return [];
  const ids: string[] = [];
  for (const node of [chosen.anchorNode, chosen.focusNode]) {
    const element = node instanceof Element ? node : node ? node.parentElement : null;
    const row = element ? element.closest("#discord-log > li") : null;
    if (row && list.contains(row)) ids.push(...idsOf(row));
  }
  return ids;
}

/**
 * The rows residency never gives up, in the channel list: the row a jump landed on (the reader's
 * latest explicit place), the reader's selection, the row a reply box is open on (its draft with
 * it) and the row being read aloud, or asked to be. One set for every residency policy (`#2426`'s
 * islands read it too).
 */
function residencyPins(): ReadonlySet<string> {
  const list = el("discord-log");
  const jumped = jumpAnchorRow ? jumpAnchorRow() : null;
  const marked = [...list.querySelectorAll(
    ":scope > li[data-replying], :scope > li[data-reading='true'], :scope > li[data-pending='true']")].flatMap(idsOf);
  return new Set<string>([...(jumped ? idsOf(jumped) : []), ...selectedRowIds(list), ...marked]);
}

/**
 * Keep the view's residency (core/channels/residency.ts): when the reader stood at the newest of
 * Main or All (`wasAtNewest`, judged before the read or arrival drew: what lands then stands below
 * them, `#2230`) with no search open and the view holds more than its newest window, give up the
 * oldest run down to a page boundary, from the store and every view, and redraw the view from the
 * store with the reader's place held. Called after a read lands and after an arrival is drawn.
 */
function applyResidency(wasAtNewest: boolean): void {
  if (residencyApplying || !deps.residency || !providerFacts.threading()) return;
  const view = selection().view;
  if ((view !== "main" && view !== "flat") || screens.view() !== "discord" || columnWork.side()) return;
  const budget = deps.residency();
  if (!budget || timelineRows().messages.length <= budget.newestRows) return;
  const canon = channelStore.current();
  if (canon.channel !== String(selectedChannelId())) return;
  const list = el("discord-log");
  const atNewest = wasAtNewest;
  const key = viewKey();
  const pins = residencyPins();
  const plan = planResidency({
    held: timelineRows().messages.map((message) => ({ id: String(message.id), ms: timeOf(message, "timestamp") })),
    pins,
    anchor: atNewest ? null : "reader",
    atNewest,
    searchOpen: searchField.open(),
    boundaries: residencyBoundaries.get(boundaryKey(key)) || [],
    bytesOf: () => 0,
  }, budget);
  const span = plan.discard[0];
  if (!span) return;
  residencyApplying = true;
  try {
    const done = applyDiscard(canon, span, { viewKey: key, pins, stillToDo: (message, dismissed) => stillToDo(message, dismissed) });
    if (!done.removed.length) return;
    for (const raised of done.raised) {
      const held = residencyBoundaries.get(boundaryKey(raised));
      if (held) residencyBoundaries.set(boundaryKey(raised), held.filter((boundary) => boundary.oldestMs >= span.cutMs));
      // `#2426` R2: a far-back island given up takes the seam below it along: its stretch is under the
      // raised floor now, which the walk back reaches from the cursor.
      const cover = canon.views.get(raised);
      if (cover && cover.gaps) {
        const standing = gapsAboveFloor(cover.gaps, cover.floor);
        if (standing.length) cover.gaps = standing;
        else delete cover.gaps;
      }
    }
    // The rows given up stand above the reader. They are taken out of the list as they are, nothing
    // else redrawn (a redraw's landing work would clear the "N new" an arrival below the reader just
    // counted), and the row the reader is on is put back where it stood by the scroll owner's one
    // relative write. Not `preservingScroll`: a reader within rest slack of the foot counts as pinned
    // there, and being put back on the foot would clear that count too.
    const area = el("scroll-area");
    const held = scrollAnchor(area);
    const heldId = held ? held.getAttribute("data-context-id") || idsOf(held)[0] || null : null;
    const heldTop = held ? held.getBoundingClientRect().top : 0;
    timelineRows().messages = (projectView() || []) as Message[];
    olderPages().moreAbove = true;
    olderPages().cursor = span.nextBefore;
    const kept = new Set(canon.messages.map((message) => String(message.id)));
    for (const row of [...list.children]) {
      const ids = idsOf(row);
      if (ids.length > 0 && ids.every((id) => !kept.has(id))) row.remove();
    }
    islands.placeGaps();
    renderOlderControl();
    const again = heldId ? [...list.children].find((row) => (row.getAttribute("data-context-id") || idsOf(row)[0]) === heldId) : null;
    if (again) deps.nudge(area, again.getBoundingClientRect().top - heldTop);
    saveChannelScope();
  } finally {
    residencyApplying = false;
  }
}

/**
 * Whether the view on screen has older history but no cursor to walk back on: Main drawn from All's
 * cover, which has All's floor and All's word that more exists but not a cursor of Main's own. Its
 * first step back is Main's newest page, read behind the rows (`readWalkCursor`): Main's fifty
 * reach further back than the roots among All's fifty, and the page brings the cursor the walk goes
 * on from. `#220 view-switch-instant`.
 */

function walkCursorOwed(): boolean {
  if (olderPages().cursor || channelStore.current().channel !== String(selectedChannelId())) {
    return false;
  }
  // A page that said more exists and carried no cursor, whatever the view's cover: one a
  // server before `#510 cache-serve-every-read` answered from its message cache.
  if (channelReads.cursorOwed()) return true;
  if (!providerFacts.threading()) return false;
  const cover = channelStore.current().views.get(viewKey());
  return Boolean(cover && cover.fromAll && cover.live && cover.more);
}

/**
 * The rows of the current view the store holds though no page has covered the view, to draw while
 * its read is on the wire. `#220 view-switch-instant`. ONLY THE STRETCH ANOTHER COVER VOUCHES FOR,
 * so that what is drawn is one continuous piece of the view, never two with the messages between
 * them unread: for All, Main's cover, which holds every message posted to the channel itself from
 * its floor up, with the replies the page has met among them; for a thread, All's, from its floor
 * up (a thread All reaches from its start is covered already, `inheritAllCover`). An old thread read
 * for itself is not joined to Main's newest page as All, nor a thread's root to its newest replies.
 * Empty when no cover vouches — and for Main, which is drawn from All or read, and the Threads list.
 *
 * `#252 thread-button-state`. A thread nobody has answered, whose root the store holds, is that root
 * alone, by its own count: drawn from it when All does not reach it, so the grey Thread tag opens it
 * at once, ready for its first reply, wherever the root was found. Its read still follows.
 */

function heldViewRows(): Message[] {
  if (!providerFacts.threading() || (selection().view !== "flat" && selection().view !== "thread") ||
      channelStore.current().channel !== String(selectedChannelId())) return [];
  const base = channelStore.current().views.get(viewKey(selection().view === "flat" ? "main" : "flat"));
  const rows = !base || (base.more && base.floor === null) ? [] : channelStore.current().messages.filter((message) =>
    inView(message, selection().view, selection().threadId) && !(base.more && timeOf(message, "timestamp") < (base.floor as number)));
  const root = rows.length === 0 && selection().view === "thread" ? heldUnansweredRoot(selection().threadId) : null;
  return root ? [root] : rows;
}

/**
 * Draw a view no page has covered from `rows`, rows of it the store already holds, with no request:
 * as current as the view the reader came from, `freshAt` and `freshness`. `#220
 * view-switch-instant`. Main to All before All was ever read is the case: Main's rows and every
 * reply the page has met between them are up at once, and the read behind them adds what only All
 * can say. NEVER A COVER — nothing here proves the view complete — so the view's read is still owed,
 * and the walk back waits for it. False, with nothing drawn, when there is nothing to draw.
 */

function drawHeldRows(rows: readonly Message[], freshAt: number, freshness: string): boolean {
  if (!rows.length) return false;
  const channel = selectedChannelId();
  const payload = {
    channel: knownChannel(channel),
    thread: selection().view === "thread"
      ? channelStore.current().threads.find((held) => String(held.id) === selection().threadId) || selection().thread
      : null,
    has_threads: channelStore.current().hasThreads,
    // Whether older history exists is unknown until the read says.
    has_more: true,
    next_before: null,
    notice: "",
    dismissed: [...channelStore.current().dismissed],
  };
  try {
    timelineRows().messages = [];
    timelineRows().threads = [];
    applyTimelinePage(payload as TimelineResponse, false, true, false, rows);
  } catch (_error) {
    // Rows this version cannot draw: the read draws the view instead.
    return false;
  }
  listState().newestId = newestNewsId(timelineRows().messages);
  loadState().freshAt = freshAt;
  setChannelFreshness(freshness);
  renderOutgoingMessages();
  return true;
}

// `#222 unread-replies`. DONE HERE RACES THE READS ON THE WIRE. A read sent before a Done or a put
// back reached the server answers with the read state from before it, and folding that would undo
// the reader's own act until the next read: a reply dealt with in its thread counted as unread on
// Main again. So each local write is remembered by message id until a read sent after it settled can
// speak for that message: while the write is on its way no read does, and once it is settled only a
// read sent after. The epoch moves at every write's start and end; a read records it when sent. The
// epoch, the local writes and when each read was sent are the ledger's (web/src/core/annotations
// `createReadLedger`, `#624 voice-page-modularity`), here where they stood.

function rowsAsDrawn(pages: readonly TimelineResponse[]): boolean {
  if (selection().view === "threads" || gatheredParent() !== null || entryState().threadOwed !== null) return false;
  if (!pages.every((page) => (page.dismissed || []).every((id) => doneState().archived.has(String(id))))) return false;
  const projected = projectView();
  if (!projected) return false;
  const keeps = readFilterKeeps();
  const groups = glom(projected.filter((message) => !hidingRead() || keeps(message)));
  const rows = el("discord-log").children;
  if (rows.length !== groups.length) return false;
  for (let i = 0; i < groups.length; i += 1) {
    const drawn = rowMessages(rows[i] as Element);
    const group = groups[i] as Message[];
    if (drawn.length !== group.length || group.some((message, at) => drawn[at] !== message)) return false;
  }
  return true;
}

/**
 * Draw a page: a newest page, an older one (`older`), saved rows (`saved`), or a delta the caller
 * has already folded into the store (`delta`, `#203 incremental-refresh`). A delta is drawn exactly
 * as a refresh that keeps the reader's place is — the store's projection of the view — but it says
 * nothing about older history, so the walk back keeps its cursor, and it names only the archived
 * rows among its own. `rows`, with `saved`, draws those rows of the store in place of a projection:
 * a view no page has covered yet, drawn from what the store holds for it (`drawHeldRows`). `held`, for
 * a newest page, is the store's copies as its read was sent (`heldNow`): it is folded only over the
 * copies older than it (`pageFold`, `#310 stale-live-read-flicker`).
 *
 * @param {any} payload
 * @param {boolean} [older]
 * @param {boolean} [saved]
 * @param {boolean} [delta]
 * @param {any[] | null} [rows]
 * @param {Map<string, any> | null} [held]
 */

function applyTimelinePage(payload: TimelineResponse, older = false, saved = false, delta = false, rows: readonly Message[] | null = null, held: Map<string, Message> | null = null): Message[] {
  if (!saved) observeOutgoingMessages(payload.messages || []);
  const previousCount = selection().view === "threads" ? timelineRows().threads.length : timelineRows().messages.length;
  const incoming = selection().view === "threads" ? payload.threads || [] : payload.messages || [];
  // Into the channel's store, and this view back out of it: what the reader sees is the store's
  // projection, so a row another view corrected or the stream delivered is here too.
  const heldRows = selection().view === "threads" ? timelineRows().threads : timelineRows().messages;
  if (!saved && !delta) span("page-fold", () => foldTimelinePage(payload, older, selection().view, selection().threadId, held));
  // `#2843`: a dated empty page makes no cover, so an uncovered view projects
  // nothing; the rows already drawn are what the reader has, and stand.
  const datedEmpty = !saved && !delta && refreshFailed(payload) && incoming.length === 0;
  const merged = (rows || span("page-project", () => projectView()) || (datedEmpty ? heldRows : [])) as Message[];
  if (selection().view === "threads") timelineRows().threads = merged as unknown as ThreadSummary[];
  else timelineRows().messages = merged;
  // Retain the oldest cursor when a refresh retained the history already walked back to.
  if (saved) {
    // Saved on the device, a cursor is never kept, so whether older history exists is unknown
    // until a read supplies one — the seam says so and the walk-back control waits. A projection
    // of a view read in this page has its live cursor.
    olderPages().moreAbove = payload.has_more === true ? (payload.next_before ? true : undefined) : false;
    olderPages().cursor = payload.next_before || null;
  } else if (!delta && (older || merged.length <= incoming.length || previousCount === 0 ||
      // No cursor to retain — saved rows, or Main drawn from All's cover (`walkCursorOwed`, `#220
      // view-switch-instant`), whose history reaches below this page: walking back from the page's
      // own cursor re-reads rows the store holds, which only add, rather than never walking at all.
      (olderPages().moreAbove !== false && !olderPages().cursor))) {
    olderPages().moreAbove = payload.has_more === true;
    olderPages().cursor = payload.next_before || null;
    channelReads.oweCursor(payload.has_more === true && !payload.next_before);
  }
  const cover = channelStore.current().views.get(viewKey());
  if (cover && !saved && !delta) cover.cursor = olderPages().cursor;
  if (!refreshFailed(payload) || payload.has_threads === true || selection().view === "thread") {
    threadPresence.note(payload.has_threads, selection().view === "thread");
  }
  if (payload.thread) selection().thread = payload.thread;
  noteArchived(payload, !delta && !older && merged.length <= incoming.length);
  const keeps = readFilterKeeps();
  const shown = timelineRows().messages.filter((message) => !hiddenEmpty(message) && (!hidingRead() || keeps(message)));
  if (older) {
    // Keep existing elements attached to the same messages: scroll restoration holds one of
    // those elements as its anchor, and recreating it would throw away the reader's position.
    const list = el("discord-log");
    const heldIds = new Set([...list.children].flatMap(idsOf));
    list.replaceChildren(...glom(shown.filter((m) => !heldIds.has(String(m.id)))).map(discordNode), ...list.children);
    islands.placeGaps();
    const cards = el("thread-list");
    const heldThreads = new Set([...cards.children].map((row) => row.getAttribute("data-context-id")));
    cards.replaceChildren(...threadCards(timelineRows().threads.filter((t) => !heldThreads.has(String(t.id)))), ...cards.children);
  } else {
    // The reader's text selection is kept across the rebuild, as at a landing (`#1209`).
    const list = el("discord-log");
    const keptSelection = deps.selectionIn ? deps.selectionIn(list) : null;
    const groups = glom(shown);
    span("page-draw", () => {
      patchRows(list, groups, (group) => discordNode(group), [], (drawn, incoming) => drawn === incoming, selection().view);
      islands.placeGaps();
    });
    el("thread-list").replaceChildren(...threadCards(timelineRows().threads));
    if (keptSelection && deps.restoreSelectionIn) deps.restoreSelectionIn(list, keptSelection);
  }
  // The arrows are measured once, by the pass over the search every caller ends with. `#226`.
  holdingReplyArrows(renderChannelRows);
  renderChannelNavigation();
  renderOlderControl();
  const notice = allNoticeWords(payload.notice || "", {
    threading: providerFacts.threading(), view: selection().view,
    messages: timelineRows().messages, tally: () => replyTally(),
  });
  el("timeline-notice").textContent = notice;
  el("timeline-notice").hidden = !notice;
  el("inbox-note").textContent = (payload as { read_state_notice?: string }).read_state_notice || "";
  listState().backlog = shown.length;
  renderTodoControls();
  el("clear-backlog").hidden = true;
  const label = selection().view === "threads"
    ? `${timelineRows().threads.length} recent thread${timelineRows().threads.length === 1 ? "" : "s"}`
    : channelSummary(shown.length, olderPager.loadedIsWhole(olderPages().moreAbove), selection().view === "thread"
      ? openThreadName() : channelName(payload.channel));
  renderChannelSeam(label);
  return (selection().view === "threads" ? timelineRows().threads : shown) as Message[];
}


/**
 * `preservingScroll` for a redraw that REBUILDS the rows, which takes its anchor with it: the reader
 * is held on the same MESSAGE, found again by id, or on the line of the collapsed run it has joined.
 * `#221 read-modes`: a message dealt with under Fold read joins a run, a mode change collapses
 * or hides whole runs above the reader, and a pixel offset kept across either lands on whatever
 * message has moved into that pixel. Kept to the offset as before when the message is not drawn.
 */

function renderCachedTimeline(): void {
  if (!providerFacts.threading() || selection().view === "threads") return;
  const keeps = readFilterKeeps();
  const shown = timelineRows().messages.filter((message) => !hiddenEmpty(message) && (!hidingRead() || keeps(message)));
  const redraw = () => {
    // The selection is kept across the rebuild (`#1209 selection-survives-updates`), and the
    // rebuild itself patches in place (`#1229 keyed-row-patching`).
    const list = el("discord-log");
    const keptSelection = deps.selectionIn ? deps.selectionIn(list) : null;
    const groups = glom(shown);
    patchRows(list, groups, (group) => discordNode(group), [], (drawn, incoming) => drawn === incoming, selection().view);
    islands.placeGaps();
    if (keptSelection && deps.restoreSelectionIn) deps.restoreSelectionIn(list, keptSelection);
    holdingReplyArrows(renderChannelRows);
    listState().backlog = shown.length;
    renderTodoControls();
    renderChannelSeam(channelSummary(
      shown.length,
      olderPager.loadedIsWhole(olderPages().moreAbove),
      selection().view === "thread"
        ? openThreadName()
        : channelName(knownChannel(selectedChannelId()))
    ));
  };
  const stands = capture();
  if (!stands()) return;
  holdingMessage(redraw);
  renderScrollTools();
  requestVisibleSummaries();
  // Asking for summaries can forget nested here (`#3469`); speech
  // isn't then prepared for rows the clear took away.
  if (stands()) guardQuietly(readAloudOwner().prepareSpeech)();
}

// --- reading only what changed -------------------------------------------------------------------
//
// `#203 incremental-refresh`. The owner: "This is the common case inner loop for how we use the
// application all the time. It is important for this to be efficient. Right now my refreshes feel
// very slow." Every refresh used to re-read the newest page of the view, and behind a bridge that
// could mean re-scanning a channel's whole history. Now a newest read hands back `next_after`, and
// a refresh with that cursor asks only for what changed since: a DELTA, folded into the store
// without the newest page's deletion-by-absence, which a delta must never apply.
//
// WHICH READ. A full read on entering a view, changing channel, a stream reset, an expired or
// mismatched cursor, a delta that runs past `TIMELINE_DELTA_PAGES`, and every
// `TIMELINE_RECONCILE_MS`. Otherwise a delta — as far as the channel's deltas reach. A bridge with a
// change record answers COMPLETE deltas, edits and deletions included, so every refresh there is
// one. Any other backend answers additions only, so its channel keeps the full poll it always had
// and its edits and deletions are no slower; deltas there serve a live arrival and a return to the
// page, where speed is the point.

// How old a view's last newest read may be (`TIMELINE_RECONCILE_MS`), how many delta pages one refresh
// follows (`TIMELINE_DELTA_PAGES`), how long a hidden page refreshes after (`VISIBLE_REFRESH_MS`), when
// the pill says the service is slow (`STALE_AS_OF_MS`) and why a read may be a delta (`DELTA_REASONS`)
// are web/src/core/sync's, with the choice of cursor (`#624 voice-page-modularity`).

/** Whether an edit or removal from the replay tail is waiting for a read to answer it. */

function mutationAwaitsRead(): boolean {
  return replayLedger.mutationAwaits();
}



// Whether the server can no longer continue from a cursor (`isCursorRefusal`) is web/src/core/sync's.

/**
 * After a page the server answered from its own copy, the next read comes at the normal poll
 * cadence: whether a stand-in answer ever shortens that wait is web/src/core/sync's
 * (`createStandInRetries`, `#624 voice-page-modularity`); since `#1227 poll-storm-stale-thread`
 * it never does — the server refreshes on its own schedule and pushes what it brings.
 *
 * @type {import("./src/core/sync/index.ts").StandInRetries}
 */

async function loadTimeline(options?: TimelineReadOptions): Promise<void> {
  if (disposed) return;
  // Whose read this is (`#3469`), before anything is claimed: a capture
  // that stands down here — a replacement it just noticed, a refusal —
  // is a read the transport wouldn't send, and the forget it ran owns
  // what happens next.
  const stands = deps.captureCredential?.() ?? (() => true);
  if (!stands()) return;
  // `remote-ops-audit` W7. No poll while a read of this view the page gave up on may still be running at
  // the server. Every other read goes.
  if (abandonedReads.held(abandonedReads.holdKey(), options)) return;
  const generation = ++loadState().generation;
  // `#229 desktop-two-column`. The column this read is for: its work after every wait is done there.
  const steps = columnSteps();
  const context = channelContextKey();
  const holdKey = abandonedReads.holdKey();
  const channel = String(selectedChannelId());
  const [view, thread, canon] = [selection().view, selection().threadId, channelStore.current()];
  if (!channel) return;
  // `#3205 vibe-talk-read-lock-preempt`: the holder, its identity the context and one
  // cancellation for the whole chain, delta pages and the walk back included.
  const hold: ReadHolder<TimelineColumn> = {
    column: steps.column, identity: context, options,
    cancellation: deps.cancellation ? deps.cancellation.create() : null, preempted: false,
    stillCurrent: () => inColumn(steps.column, () => context === channelContextKey()),
  };
  if (!channelReads.claim(context, hold)) {
    if (!channelReads.preempt?.(steps.column, context, options)) queueDiscordLoad(options);
    return;
  }
  const read = replayLedger.start();
  // `#3469`: this chain answers for one toggle state only. The central client re-issues the
  // request that was on the wire when the toggle moved, but it can't see a page this chain is
  // already holding while it walks back, or a cursor an earlier delta page gave it. A chain
  // the toggle overtook therefore folds nothing more and lets go of the lock: the read the
  // toggle queued behind it does the work whole, from no cover.
  const epoch = deps.systemEpoch ? deps.systemEpoch() : 0;
  const overtaken = (): boolean => deps.systemEpoch !== undefined && deps.systemEpoch() !== epoch;
  const area = el("scroll-area");
  const position = channelReadPosition(area);
  const keepPosition = Boolean(options && options.keepPosition);
  // `#220 view-switch-instant`. A read behind rows a view switch drew: no loading line over them,
  // and what it adds was only not drawn before, not something that arrived. Asked of a list with
  // rows in it: a quiet read queued with one for a view that has nothing to draw shows the line.
  const ownAct = Boolean(options && options.ownAct);
  const rowsUp = el(view === "threads" ? "thread-list" : "discord-log").children.length > 0;
  // `#2291 vibe-talk-top-anchor-arrival-27px-race`. A refresh nobody asked for, over rows on screen,
  // never puts the in-flow line up over them, however slow: the pill says "refreshing…".
  const quietLoading = Boolean(options && options.quiet) && rowsUp;
  const backgroundLoading = rowsUp && backgroundRead(options);
  renderChannelLoading(true, quietLoading, backgroundLoading);
  /** @type {VibeTalk.TimelineResponse[]} every page this refresh folded, in order */
  const landed: TimelineResponse[] = [];
  /** @type {VibeTalk.TimelineResponse[]} the delta pages among them, still to be drawn */
  const deltas: TimelineResponse[] = [];
  let sent = timelineReader.forwardCursor(options && options.reason);
  // What a refresh asking for this view again soon after may count as read already. `#231`.
  const record = { context, read, full: sent === null };
  columnReadsSent.set(steps.column, record);
  const sameStore = () => canon === channelStore.current() && canon.channel === channel &&
    String(selectedChannelId()) === channel;
  const stillCurrent = () =>
    inColumn(steps.column, () => generation === loadState().generation && context === channelContextKey());
  // `#220 view-switch-instant`. Rows a switch drew from the store for a view no page has covered,
  // read behind them (`drawHeldRows`): the newest page replaces them, and the message the reader is
  // on may be older than that page reaches.
  const behindHeld = keepPosition && view !== "threads" && sameStore() && !canon.views.has(viewKey(view, thread)) &&
    timelineRows().messages.length > 0;
  /** Draw the delta pages folded so far, as the one refresh they are. */
  const drawDeltas = (partial = false) => {
    if (!stands()) return;
    // `#3206`: a chain of unchanged pages so far paints nothing (`#226`'s no-draw refresh).
    if (partial && deltas.every((page) => unchangedDeltas.has(page))) return;
    renderChannelLoading(false);
    // `#226 page-energy-profile`. Nothing changed, and every row on screen is the row a redraw
    // would draw: the refresh says how fresh the rows are and draws nothing.
    if (!partial && keepPosition && !ownAct && entryState().readOwed !== context &&
        deltas.every((page) => unchangedDeltas.has(page)) && rowsAsDrawn(deltas)) {
      timelineRows().messages = projectView() || timelineRows().messages;
      observeOutgoingMessages(deltas.flatMap((page) => page.messages || []));
      if (!noteFreshRead(deltas[deltas.length - 1] as TimelineResponse, stands)) return;
      saveChannelScope();
      if (!stands()) return;
      // The thread picker's ages ("13h · 16") are one thing on screen a clock moves; the days
      // between the rows, past midnight, are the other (`#250 date-separators`).
      renderChannelNavigation();
      seamsAfterMidnight();
      // `#3505 reader-exact-resume`: nothing changed is still a reading that landed. A
      // shelved reader waiting for one — a read that stood over it has ended, say — can't
      // be left waiting for a quiet channel to change, and the rows it would cue against
      // are exactly the rows this delta just proved current.
      if (deps.readerRowsLanded) deps.readerRowsLanded();
      return;
    }
    // Where the reader is now, not where they were when the read went out. `#280 scroll-stability`.
    // `#3206`: a partial paint never moves the reader, whatever the read was asked as; the
    // final settle keeps today's semantics exactly. Arrivals need no chain base: each settle
    // counts its own page from the newest the last left, and the jump chip accumulates them,
    // so the chain counts whole and a reader who jumped meanwhile counts only what followed.
    const landed = landedReadPosition(area, partial ? true : keepPosition, position.wasAtNewest);
    const at = partial ? { ...landed, keepPosition: true } : landed;
    // One pass over the scroll tools, at the end, however often settling asks. `#226`.
    const kept = holdingScrollTools(() => {
      const messages = applyTimelinePage(timelineReader.joinedDeltas(deltas), false, false, true);
      settleAfterRead(messages as readonly Message[], { area, ...at, ownAct: partial ? false : ownAct });
      // `#3206`: final-only — a page saying more claims no freshness and trims no store.
      // Noting it can forget nested here (`#3469`), as the save can.
      if (!partial && !noteFreshRead(deltas[deltas.length - 1] as TimelineResponse, stands)) return false;
      if (!stands()) return false;
      saveChannelScope();
      if (!stands()) return false;
      // `#2427`: what the store keeps resident, once the read has landed and settled.
      if (!partial) applyResidency(at.wasAtNewest);
      renderScrollTools();
      return true;
    });
    if (!kept) return;
    requestVisibleSummaries();
    if (!stands()) return;
    // `#2385`: the replies this read brought take their boxes' places; boxes go before the landing
    // is kept, so its measure is of the rows alone.
    syncPendingReplies();
    if (!partial) {
      if (entryState().readOwed === context) entryState().readOwed = null;
      payThreadEntry();
      syncPendingReplies();
    }
    // What it changed in the store may show in the other column too. `#229 desktop-two-column`.
    followInOtherColumn();
    if (partial) renderChannelLoading(true, quietLoading, backgroundLoading);
  };
  try {
    for (;;) {
      const path = timelineReader.timelinePath(null, sent, timelineReader.readReasonOf(options ? { readAs: options.readAs, reason: options.reason } : options));
      // What the stream had left unplaced when this went out, which a newest page of All answers for.
      const seenArrivals = unplacedArrivals.count();
      // `#310 stale-live-read-flicker`. And the store's copies as it went out: a newest page is folded
      // only over the copies older than it (`pageFold`). A message the stream drew while it was out is
      // newer than it, and this page, landing after, redrew the column without it until the next read
      // put it back.
      const held = heldNow(canon);
      /** @type {VibeTalk.TimelineResponse} */
      let payload;
      try {
        steps.pause();
        // `remote-ops-audit` W7. Given up on, the read is kept, and its view held (`abandonRead`).
        const abandoned = { key: holdKey, context, channel, view, thread, canon, column: steps.column, sent, held,
          sentAt: Date.now(), live: liveEvents.seen(channel), news: liveEvents.news(channel), number: 0, stands };
        const asked = readWithin(path, (signal) => timelineReader.readTimeline(path,
          { signal, asking: () => abandonedReads.askedAgain?.(abandoned, Date.now()) }),
          // Once it settles, the placing read that waited for it goes (`placeUnplacedWaits`). `#308`.
          (answer) => abandonedReads.abandon(answer, abandoned, (late) => landAbandonedTimelineRead(late, abandoned),
            queuePlaceUnplaced), hold.cancellation);
        abandoned.number = readOrder.asked();
        payload = await asked;
        steps.resume();
      } catch (error) {
        steps.resume();
        if (hold.preempted) throw error;
        // A cursor the server can no longer continue is not a failed refresh. Forget it and read
        // the newest page now, in the same hold: the pill says "refreshing…" and nothing else.
        if (sent && isCursorRefusal(error) && sameStore() && stands()) {
          const cover = canon.views.get(viewKey(view, thread));
          if (cover && cover.newest === sent) cover.newest = null;
          sent = null;
          continue;
        }
        throw error;
      }
      // The capture beside the epoch and generation (`#3469`): an
      // unnoticed swap moved neither, and the client's last check and
      // this landing aren't one step.
      if (hold.preempted || overtaken() || !stands()) return;
      const current = generation === loadState().generation && context === channelContextKey();
      // Folded by what ARRIVED, never by what was asked: a bridge that ignored `after` answers
      // with the newest page it is, and that is folded as one.
      if (sent && payload.delta) {
        if (!sameStore() || !foldTimelineDelta(payload, sent, view, thread)) {
          // Overtaken partway through a chain — the thread selector's own read of the list moved
          // its cursor on meanwhile. What the pages before this one brought is in the store
          // already, so it is drawn now rather than left off screen until the next read.
          if (deltas.length && current && sameStore()) drawDeltas();
          return;
        }
        landed.push(payload);
        // `#308 live-reply-in-main`. All's changes, to the last of them, say where every message
        // they carry is, and that one they do not carry is not new in All.
        if (view === "flat" && !payload.delta.more && !refreshFailed(payload)) answerUnplaced(canon, seenArrivals);
        if (!current) {
          // Read for a view the reader has since left, or overtaken by a read queued behind it:
          // the store has it, so that view is current from its next showing.
          (canon.views.get(viewKey(view, thread)) as { landedHidden: boolean }).landedHidden = true;
          if (context === channelContextKey()) {
            // Words and all, unless that read is queued behind this one: it draws them.
            catchUpHeldView(!channelReads.queued(steps.column));
            renderChannelFreshness();
          } else if (view === "flat") {
            catchUpFromAll();
          }
          // A read of All or of a thread brings replies, and their read state, that Main counts.
          syncUnreadReplies();
          followInOtherColumn();
          if (stands()) saveChannelScope();
          return;
        }
        deltas.push(payload);
        if (payload.delta.more) {
          // `#3206 vibe-talk-paint-landed-pages`: the page that landed paints now, the
          // overflow's fourth included; a failure behind it leaves it standing.
          drawDeltas(true);
          if (!stands()) return;
          if (deltas.length < TIMELINE_DELTA_PAGES && payload.next_after) {
            sent = payload.next_after;
            continue;
          }
          // Still more after that many pages: read the newest page, AFTER dropping the view's
          // cover, as an explicit refresh does. The store keeps its rows, but the new page starts
          // coverage afresh instead of claiming continuity across what was not read.
          // `#3206`: the drawn rows and their cursor stand while it hangs — DOM and state
          // agree — and its projection replaces both when it lands.
          channelStore.current().views.delete(viewKey());
          deltas.length = 0;
          sent = null;
          continue;
        }
        drawDeltas();
        return;
      }
      landed.push(payload);
      // `#308 live-reply-in-main`. All's newest page has said where every message it carries is, and
      // that one it does not carry is not there to be placed.
      // Not a page the server answered from its own copy (`#611`), which may lag what arrived.
      if (view === "flat" && sameStore() && !refreshFailed(payload)) answerUnplaced(canon, seenArrivals);
      // Under rows drawn from the store, a reader off the newest line keeps their message: the view
      // is walked back to it before anything is drawn, so the list changes once, under them. The
      // message they are on NOW, which the wait for this page gave them time to change. `#277`.
      const reading = behindHeld && current ? channelReadPosition(area) : position;
      const anchored = behindHeld && current && !reading.wasAtNewest && reading.anchorId
        ? timelineRows().messages.find((message) => String(message.id) === reading.anchorId) : null;
      const placeAt = timeOf(anchored, "timestamp");
      steps.pause();
      const walk = Number.isFinite(placeAt)
        ? await inColumn(steps.column, () => pagesBackTo(payload, placeAt, () => stillCurrent() && stands(), hold))
        : { pages: [] as TimelineResponse[], heldAt: null as { cursor: string; pending: boolean } | null };
      const older = walk.pages;
      steps.resume();
      // `#3205`: the walk swallows its fetch errors, an abort included; a preempted holder
      // bails unfolded here rather than settling the reader at the top of a partial walk,
      // and the requeued read does it whole.
      if (hold.preempted || overtaken() || !stands()) return;
      if (!current || !stillCurrent()) {
        foldLateTimelinePage(payload, { context, channel, view, thread, canon, column: steps.column, held, stands });
        return;
      }
      // Remove the in-flow indicator before measuring or restoring scroll. In
      // real browsers scrollTop is clamped when it disappears, but making the
      // order explicit also keeps the viewport model deterministic.
      renderChannelLoading(false);
      // Where the reader is now — among the held rows, which the walk gave them time to change, or
      // in whatever list was up while the read was out. `#280 scroll-stability`.
      const landedAt = landedReadPosition(area, keepPosition, position.wasAtNewest);
      const at = behindHeld ? { ...landedAt, heldPlaceAt: placeAt } : landedAt;
      // ...unless what is on screen came from the device or a read that failed: those rows are what
      // the reader has, and the refresh MERGES into them rather than replacing them with one page.
      // Not for a page the server answered from its own copy (`#611 timeline-read-failures`): what is
      // on screen stands, as it does when a read fails.
      if (!keepPosition && loadState().freshness === "fresh" && !refreshFailed(payload)) {
        // An explicit refresh starts a fresh provider snapshot. Retaining old pages here would
        // retain their expiring cursor forever, even though the newest request made a new one.
        timelineRows().messages = [];
        timelineRows().threads = [];
        olderPages().cursor = null;
        olderPages().moreAbove = false;
        channelStore.current().views.delete(viewKey());
      }
      // A thread entered on rows the store held has landed on its first unread among them: asked
      // BEFORE the rows are rebuilt, which takes the landed row with it. `#221 read-modes`. So has
      // one entered on rows it held for replies they lack (`entryState().readOwed`, `#222 unread-replies`).
      const owed = entryState().readOwed === context;
      const landing = behindHeld || owed ? entryLandingMark() : null;
      const kept = holdingScrollTools(() => {
        let messages = applyTimelinePage(payload, false, false, false, null, sameStore() ? held : null);
        for (const page of older) messages = applyTimelinePage(page, true);
        settleAfterRead(messages as readonly Message[], { area, ...at, ownAct });
        if (!noteFreshRead(payload, stands)) return false;
        saveChannelScope();
        if (!stands()) return false;
        // `#2427`: what the store keeps resident, once the read has landed and settled.
        applyResidency(at.wasAtNewest);
        renderScrollTools();
        return true;
      });
      // A forget nested in the noting or the save (`#3469`): the walk's
      // pending cursor, its recheck timer and the summary asks below
      // aren't this read's to arm over the clear.
      if (!kept) return;
      // `#3206`: a walk the server answered pending or backed-off is recorded now the newest
      // page is applied and its cursor is the column's, so the walk-end event (or the recheck
      // backstop, as a step back arms it) lands the anchor stretch instead of dropping it.
      if (walk.heldAt && olderPages().cursor === walk.heldAt.cursor) {
        const cursor = walk.heldAt.cursor;
        olderPages().pendingAt = walk.heldAt.pending ? cursor : null;
        olderPages().failedAt = walk.heldAt.pending ? null : cursor;
        if (walk.heldAt.pending) {
          deps.clock.setTimeout(() => inColumn(steps.column, () => {
            if (!stands() || olderPages().pendingAt !== cursor || olderPages().cursor !== cursor) return;
            olderPages().pendingAt = null;
            guardQuietly(loadOlder)();
          }), deps.streamAttached() ? OLDER_RECHECK_ATTACHED_MS : OLDER_RECHECK_UNATTACHED_MS);
        }
        renderOlderControl();
      }
      requestVisibleSummaries();
      if (!stands()) return;
      // `#2385`: the replies this read brought take their boxes' places; boxes go before the landing
      // is kept, so its measure is of the rows alone. Any still standing for replies this read did
      // not bring go once nothing is on its way for them (the second call).
      syncPendingReplies();
      // A thread entered with nothing of it on the page lands here, on its first read, and one landed
      // on held rows is landed again on what the read drew: LAST, once the freshness pill and the
      // chips it is measured against are up, as on every other entry. `#221 read-modes`.
      if (owed) entryState().readOwed = null;
      if (landing) keepEntryLanding(landing);
      payThreadEntry();
      syncPendingReplies();
      followInOtherColumn();
      return;
    }
  } catch (error) {
    // `#3205`: an aborted holder leaves quietly — no pill, no failure, no landing spent.
    if (!hold.preempted && !overtaken() && stands() && generation === loadState().generation && context === channelContextKey()) {
      // A landing left to this read is not paid by a later one: that finds a reader who has been
      // reading the rows the failure left up. `#221 read-modes`.
      if (entryState().threadAwaitsRead) entryState().threadOwed = null;
      entryState().threadAwaitsRead = false;
      if (entryState().readOwed === context) entryState().readOwed = null;
      // `#2385`: no read is on its way for the boxes any more; they say "loading" of nothing.
      syncPendingReplies();
      noteChannelReadFailure(error);
      throw error;
    }
  } finally {
    // `#3205`: delta pages folded before an abort are safe — the cursor advanced with each —
    // and a superseded view's are marked landed hidden, as a late page's are. The chain
    // settles replays as failed: a partial chain must not answer for a tail edit in the
    // remainder it never read, and its sent record answers for nothing either.
    if (hold.preempted && landed.some((page) => page.delta) && sameStore() && !hold.stillCurrent()) {
      const cover = canon.views.get(viewKey(view, thread));
      if (cover) cover.landedHidden = true;
    }
    // A chain whose credential went settles nothing at all (`#3469`).
    // Waiting replay events were the old stream's, and settling them
    // here queued a Main read that `finishDiscordLoad` then released
    // under the unproved replacement; the forget clears the ledger,
    // and this check keeps a chain the forget overtook from refilling
    // the queue behind it. The lock still goes back below either way.
    if (stands()) {
      // `#3469`: a chain the toggle overtook settles the same way, and for the same reason.
      settleReplays(read, hold.preempted || overtaken() ? null : timelineReader.landedAnswer(landed));
    }
    // A read that brought nothing back answers for nothing.
    if ((!landed.length || hold.preempted || overtaken() || !stands()) && columnReadsSent.get(steps.column) === record) columnReadsSent.delete(steps.column);
    steps.pause();
    await finishDiscordLoad(steps.column);
  }
}

/**
 * The reader switched views while this newest page was on its way. It is still the newest page of
 * the view it was read for, so the store keeps it — the same store, for the same channel and
 * token: a cleared screen or another channel is a new store, and the page is dropped. Without
 * this, a switch during the cold-start refresh would leave that view "saved" until the poll.
 * `read.held`, when the read gives it, is the store's copies as it was sent (`pageFold`).
 */

function foldLateTimelinePage(payload: TimelineResponse, read: TimelineFoldRead): void {
  const stands = read.stands ?? capture();
  if (!stands()) return;
  if (!providerFacts.threading() || channelStore.current() !== read.canon || read.canon.channel !== read.channel ||
      String(selectedChannelId()) !== read.channel) return;
  // Asked in the column the read was for, which is the one whose view it may be. `#229`.
  if (read.column && read.column !== columnWork.active()) {
    inColumn(read.column as TimelineColumn, () => foldLateTimelinePage(payload, read));
    return;
  }
  foldTimelinePage(payload, false, read.view, read.thread, read.held || null);
  // A dated empty answer made no cover (`#2843`), so there may be none to mark.
  const lateCover = channelStore.current().views.get(viewKey(read.view, read.thread));
  if (lateCover) lateCover.landedHidden = true;
  if (read.context === channelContextKey()) {
    // Back on the view it was read for: that view is current now, not only on its next showing.
    // `#221 read-modes`. The read behind held rows that another read overtook — a live message, the
    // poll, the page shown again, or the reader out of the thread and back before it landed — is
    // still that read: a landing made on the held rows is kept through it, and one left to it is paid.
    // On what the page says is read, as that read would have drawn it: the first unread message and
    // the runs of read messages are decided by it.
    const landing = entryLandingMark();
    noteArchived(payload, false);
    // Words and all, unless a read of this view is queued behind this one: it draws them.
    catchUpHeldView(!channelReads.queued(columnWork.active()));
    renderChannelFreshness();
    syncPendingReplies();
    if (entryState().readOwed === read.context) entryState().readOwed = null;
    if (landing) keepEntryLanding(landing);
    payThreadEntry();
  } else if (read.view === "flat") {
    // All's page answers for Main, and for a thread drawn from All, now on screen — in either column.
    catchUpFromAll();
    inOtherColumn(catchUpFromAll);
  }
  // A read of All or of a thread brings replies, and their read state, that Main counts.
  syncUnreadReplies();
  if (read.view !== "flat") followInOtherColumn();
  saveChannelScope();
  // The save can forget (`#3469`), and the sync below can read a
  // thread: it isn't read under the unproved replacement.
  if (!stands()) return;
  // `#2385`: boxes this thread's own late read answered go (nothing is on its way for them now); and
  // a read of another view that raised the open thread's count above what is held (Main's first read,
  // landing after the reader went into a thread drawn from the saved copy) reads the thread now and
  // draws its boxes, rather than leaving the replies to the next poll.
  syncPendingReplies(read.context !== channelContextKey() ? { read: true } : {});
}

/**
 * The older pages of the view `payload` is the newest page of, read until one reaches back to
 * `placeAt` — the time of the message the reader is on — for at most `REPLY_JUMP_PAGES`, while
 * `current()` holds. `#220 view-switch-instant`. A step that fails ends the walk: what was read is
 * drawn, and the reader is put as near their message as that reaches (`settleAfterRead`).
 *
 * @param {VibeTalk.TimelineResponse} payload
 * @param {number} placeAt
 * @param {() => boolean} current
 * @returns {Promise<VibeTalk.TimelineResponse[]>}
 */

async function pagesBackTo(payload: TimelineResponse, placeAt: number, current: () => boolean, hold: ReadHolder<TimelineColumn>): Promise<{ pages: TimelineResponse[]; heldAt: { cursor: string; pending: boolean } | null }> {
  const steps = columnSteps();
  /** @type {VibeTalk.TimelineResponse[]} */
  const pages: TimelineResponse[] = [];
  let heldAt: { cursor: string; pending: boolean } | null = null;
  let last = payload;
  try {
    while (pages.length < REPLY_JUMP_PAGES && last.has_more === true && last.next_before &&
        !(timeOf((last.messages || [])[0], "timestamp") <= placeAt)) {
      const sent = last.next_before;
      const path = timelineReader.timelinePath(sent, null, "older");
      try {
        steps.pause();
        last = await readWithin(path, (signal) => timelineReader.readTimeline(path, { signal }), null, hold.cancellation);
        steps.resume();
      } catch (_error) {
        steps.resume();
        break;
      }
      if (!current()) break;
      // `#3206`: an empty step at the same cursor is the server fetching them
      // (`older_pending`) or backed off, as a step back reads it: stop, rather than burn
      // the walk's pages on instant repeats, and name the cursor for the caller to record.
      if (last.next_before === sent && last.has_more === true &&
          (last.messages || []).length === 0 && (last.threads || []).length === 0) {
        heldAt = { cursor: sent, pending: last.older_pending === true || !refreshFailed(last) };
        break;
      }
      pages.push(last);
    }
    return { pages, heldAt };
  } finally {
    steps.pause();
  }
}

/**
 * The first step back in a view with no cursor to take it from (`walkCursorOwed`): the view's own
 * newest page, read behind its rows, keeping the reader's place. The control says the step is under
 * way meanwhile, as for any step. `#220 view-switch-instant`.
 */

/**
 * Whether `pages` is still the record this column walks with (`#3469` review).
 * The toggle and a side reset replace the record whole rather than clearing
 * it, so identity is the generation: a step asked before that holds the old
 * object, and everything it used to write through `olderPages()` after its
 * wait — the cursor check, `failedAt`, and above all the `finally` clearing
 * `inFlight` — landed on the replacement instead. An overtaken step settling
 * late therefore unlocked the step that replaced it, and a scroll could start
 * a second walk beside that one. Its answer goes too: the central client
 * re-issues the request under the new flag, but the cursor it was sent from
 * belongs to covers the toggle dropped.
 */
function stepStanding(pages: ReturnType<typeof olderPages>): boolean {
  return olderPages() === pages;
}

async function readWalkCursor(): Promise<void> {
  const stands = capture();
  if (!stands()) return;
  const steps = columnSteps();
  const pages = olderPages();
  pages.inFlight = true;
  renderOlderControl();
  try {
    steps.pause();
    if (!(await loadDiscord({ keepPosition: true, quiet: true, reason: "enter", readAs: timelineReader.olderReadReason() }))) return;
    steps.resume();
  } catch (error) {
    steps.resume();
    if (!(error && (error as { shownInPill?: boolean }).shownInPill)) throw error;
  } finally {
    if (stepStanding(pages) && stands()) {
      pages.inFlight = false;
      renderOlderControl();
    }
    steps.pause();
  }
}

/** @param {AbortSignal} [signal] Stops the read on the wire: see `loadOlder`. */

async function loadOlderTimeline(signal?: CancelSignal, retried = false): Promise<void> {
  // Identity is the generation here, and an unnoticed swap replaces
  // no record (`#3469`): this step's capture is asked beside it at
  // every landing, retry and timer, and behind the search pass and
  // the save, either of which can forget nested in the stretch.
  const stands = capture();
  if (!stands()) return;
  // `#2426` R2: after a top trim the walk goes on below the oldest row held, by one around read.
  const seed = !olderPages().cursor && olderPages().moreAbove ? olderPages().aroundSeed || null : null;
  if (!seed && !olderPages().cursor && olderPages().moreAbove && !olderPages().inFlight && walkCursorOwed()) {
    await readWalkCursor();
    return;
  }
  if (!olderPages().moreAbove || (!olderPages().cursor && !seed) || olderPages().inFlight) return;
  // `#229 desktop-two-column`. The column this step is for, which its work after the wait is done in.
  const steps = columnSteps();
  const context = channelContextKey();
  const pages = olderPages();
  const sent = pages.cursor;
  pages.inFlight = true;
  renderOlderControl();
  try {
    const path = seed
      ? `${timelineReader.timelinePath(null, null, timelineReader.olderReadReason())}&around=${encodeURIComponent(seed)}&below=${DISCORD_PAGE_LIMIT}&above=0`
      : timelineReader.timelinePath(sent, null, timelineReader.olderReadReason());
    steps.pause();
    let payload;
    try {
      // `#3207`: timed, Stop combined into the wire signal. A hung socket is the tap
      // path (failedAt below), never an auto-recheck loop; pending is the auto path.
      payload = await readWithin(path,
        (wire) => timelineReader.readTimeline(path, { signal: wire }), null, null, signal ?? null);
    } finally {
      steps.resume();
    }
    if (!stepStanding(pages) || !stands() || context !== channelContextKey()) return;
    // `#2549 older-step-discarded-by-read`: what this answer depends on is the channel it was
    // read in and the cursor (or seed) it was sent from — not the global read generation, which
    // every unrelated read moves (a mutation delta, a poll) while the step is on the wire. Such
    // a read never moves the walk's cursor, so the page still merges. Only a cursor a full read
    // has since moved makes the answer stale: then the step is taken again from the cursor now
    // held, once, and a second stale answer is shown as failed on the control — a press is
    // never silently dropped to an idle button.
    if (seed ? olderPages().aroundSeed !== seed : olderPages().cursor !== sent) {
      if (!retried && olderPages().moreAbove) {
        olderPages().inFlight = false;
        // Awaited: this step's `finally` clears `inFlight` and redraws the control, and it
        // must not run until the retry has settled — the step is in flight throughout.
        return await loadOlderTimeline(signal, true);
      }
      olderPages().failedAt = olderPages().cursor;
      return;
    }
    olderPages().inFlight = false;
    if (seed) {
      olderPages().aroundSeed = null;
      // A server without the read answered its newest page, which says nothing below the seed: the
      // walk goes on from a newest read's cursor instead (re-reading rows the store holds only adds).
      const around = (payload as { around?: { held?: unknown } }).around;
      if (!around || around.held !== true) {
        olderPages().cursor = null;
        channelReads.oweCursor(true);
        return;
      }
    }
    // `#2264 vibe-talk-all-view-older-load-stuck`. An empty step at the same cursor is the server
    // saying no rows can be given yet: its one walk of the view is fetching them (`older_pending`),
    // and the stream's `older` event says when it ends (`takeOlderEvent`); or a failed walk backs the
    // view off, and only the reader's tap tries again. Either way nothing is drawn, the cursor stays,
    // and the scroll takes no further step meanwhile (`maybeLoadOlder`): every one used to start
    // another walk upstream, and the control said "Loading older" for good.
    if (sent !== null && payload.next_before === sent && payload.has_more === true &&
        (payload.messages || []).length === 0 && (payload.threads || []).length === 0 &&
        // A search walk (signalled) owns its empty pages (#578: they spend its
        // budget and it says nothing older came); only a reader's own step
        // takes an unmarked empty as pending.
        (payload.older_pending === true || refreshFailed(payload) || !signal)) {
      const unmarked = payload.older_pending !== true && !refreshFailed(payload);
      const pending = payload.older_pending === true ||
        (unmarked && emptyOlderRetry(olderPages(), sent));
      // `#2851`: the walk may already have ended, its event remembered in
      // `walkEndedAt` for arriving before this answer. Consume it now: rows
      // brought means the step is taken again at once (after this step settles,
      // on the next clock turn); a failed walk is the failed state, not pending.
      if (pending && olderPages().walkEndedAt === sent) {
        const brought = olderPages().walkEndedOk === true;
        olderPages().walkEndedAt = null;
        olderPages().walkEndedOk = false;
        // `#2843`: brought rows are still pending until the retake below, so a
        // search walk waiting on this step sees one pending step, not a page.
        olderPages().pendingAt = brought ? sent : null;
        olderPages().failedAt = brought ? null : sent;
        if (brought) {
          deps.clock.setTimeout(() => inColumn(steps.column, () => {
            if (!stepStanding(pages) || !stands() || olderPages().cursor !== sent || olderPages().pendingAt !== sent) return;
            olderPages().pendingAt = null;
            guardQuietly(loadOlder)();
          }), 0);
        }
        return;
      }
      olderPages().pendingAt = pending ? sent : null;
      olderPages().failedAt = pending ? null : sent;
      if (pending) {
        deps.clock.setTimeout(() => inColumn(steps.column, () => {
          if (!stepStanding(pages) || !stands() || olderPages().pendingAt !== sent || olderPages().cursor !== sent) return;
          olderPages().pendingAt = null;
          guardQuietly(loadOlder)();
        }), unmarked ? OLDER_EMPTY_RECHECK_MS : deps.streamAttached() ? OLDER_RECHECK_ATTACHED_MS : OLDER_RECHECK_UNATTACHED_MS);
      }
      return;
    }
    olderPages().pendingAt = null;
    olderPages().failedAt = null;
    if (olderPages().walkEndedAt === sent) {
      olderPages().walkEndedAt = null;
      olderPages().walkEndedOk = false;
    }
    preservingScroll(() => {
      applyTimelinePage(payload, true);
      // `#262 search-load-older`. The search's pass over the rows that just arrived, inside the same
      // anchored mutation, where a filter chooses rows: drawn and only then hidden, they would take
      // their height away outside it, and a reader who is not at the head of the list — one who
      // scrolled away from a walk for the search — would be moved by it, or dropped at the foot.
      if (readRunsSuspended()) applySearch();
    });
    if (!stands()) return;
    saveChannelScope();
    if (!stands()) return;
    // `#2426` R2: a reader this far back may hold more than the budgets: the middle breaks off. Never
    // at the cost of the step itself: a failure here is reported quietly, the step stands.
    guardQuietly(() => islands.maybeBreakOff())();
    if (!stands()) return;
    renderScrollTools();
    requestVisibleSummaries();
  } catch (error) {
    // Stopped by the walk that asked for it: no failure, and nothing to draw. `#262 search-load-older`.
    if (signal && signal.aborted) return;
    if (!stepStanding(pages) || !stands() || context !== channelContextKey()) return;
    // `#2549`: a read that failed for a step the walk no longer holds is stale the same way a
    // stale answer is: retaken once from the cursor now held, or shown as failed — never
    // silently swallowed because an unrelated read started while it was on the wire.
    if (seed ? olderPages().aroundSeed !== seed : olderPages().cursor !== sent) {
      if (!retried && olderPages().moreAbove) {
        olderPages().inFlight = false;
        return await loadOlderTimeline(signal, true);
      }
      olderPages().failedAt = olderPages().cursor;
      return;
    }
    if (/cursor.*expired|snapshot.*expired/i.test((error as { detail?: string; message?: string }).detail || (error as { message?: string }).message || "")) {
      olderPages().inFlight = false;
      olderPages().cursor = null;
      olderPages().moreAbove = false;
      steps.pause();
      try {
        await inColumn(steps.column, () => loadTimeline({ keepPosition: false, reason: "expired" }));
      } finally {
        steps.resume();
      }
      if (stepStanding(pages) && stands() && context === channelContextKey()) {
        setStatus("This history snapshot expired. Refreshed the newest messages; scroll up to load older history again.");
      }
      return;
    }
    // `#3207`: a timeout holds the step for the reader's tap, or scroll re-asks the
    // hung socket at once. A seed step has no cursor to hold it by, and stands as before.
    if ((error as { timedOut?: boolean }).timedOut && sent !== null) olderPages().failedAt = sent;
    throw error;
  } finally {
    // Only the standing record's own step unlocks it (`stepStanding`).
    if (stepStanding(pages) && stands()) {
      pages.inFlight = false;
      renderOlderControl();
    }
    steps.pause();
  }
}

/** Save before clearing an editor; storage refusal never prevents an intentional send (`outbox`). */

function applyNewestPage(payload: TimelineResponse, saved = false): number {
  const list = el("discord-log");
  const messages = payload.messages || [];
  if (!saved) observeOutgoingMessages(messages);
  const oldest = messages.length ? (messages[0] as Message).id : null;
  // Compared on the row's NEWEST constituent, so a combined row is kept only when the whole of it
  // is older than this page — otherwise a message would be on screen twice, once in each row.
  const newestOf = (li: Element) => {
    const ids = idsOf(li);
    return ids.length > 0 ? ids[ids.length - 1] : li.getAttribute("data-id");
  };
  const before = [...list.children].filter(isMessageRow);
  // `#2851 page-route-cache-answer`, as in the timeline fold (`#611`): a page the
  // server answered from its own copy adds and updates rows and answers for
  // nothing it lacks — the copy may have gaps and may lag. Rows newer than the
  // page's newest are kept beside it (a lagging copy must not take a row the
  // reader holds off the screen), and a dated empty page keeps the whole list
  // and the walk's cursor: it is the server saying its read lands behind it,
  // not that the channel is empty.
  const dated = refreshFailed(payload);
  if (dated && messages.length === 0) {
    renderOlderControl();
    return list.children.length;
  }
  const newest = messages.length ? (messages[messages.length - 1] as Message).id : null;
  const kept =
    payload.has_more === true && oldest
      ? [...list.children].filter((li) => olderPager.snowflakeOlder(newestOf(li), oldest))
      : [];
  // Held rows newer than a dated page's newest: the copy lags them, so they stand
  // again at the foot once the page is drawn (`patchRows`' kept rows stand above
  // the patched part, which is the wrong end for these).
  const lagging = dated && newest
    ? [...list.children].filter((li) => isMessageRow(li) && olderPager.snowflakeOlder(newest, newestOf(li)))
    : [];
  // `#578 search-status-clarity`. Every message row kept is older than the whole page: none of it
  // reaches down into what was loaded, so messages may lie between that no read brought, and the rows
  // kept are scattered below the page (`historyReach`). Once a gap, always one, until a fresh list.
  const keptRows = kept.filter(isMessageRow);
  plainReach.noteNewest(saved, keptRows.length, before.length, messages.length,
    messages.length > 0 ? (messages[0] as Message).timestamp : undefined);
  // The reader's text selection is kept across the rebuild, as at a landing (`#1209`).
  const keptSelection = deps.selectionIn ? deps.selectionIn(list) : null;
  patchRows(list, glom(messages), (group) => discordNode(group), kept,
    (drawn, incoming) => drawn === incoming || sameMessage(drawn, incoming), selection().view);
  if (lagging.length > 0) list.append(...lagging);
  islands.placeGaps();
  if (keptSelection && deps.restoreSelectionIn) deps.restoreSelectionIn(list, keptSelection);
  // The archive BEFORE the derivation that reads it. `kept` rows were already on screen and their
  // ids are still in the set from the read that brought them, so a reset here would un-grey them.
  noteArchived(payload, kept.length === 0);
  // AFTER the rows exist: every row's replied state and speaker are facts about the list as it now
  // stands rather than about the page that just arrived.
  renderChannelRows();
  // Only when nothing was kept. If older rows survived, the cursor that belongs to them is the one
  // the older walk left behind, and overwriting it with this page's would rewind the walk.
  if (kept.length === 0) {
    olderPages().moreAbove = olderPager.normaliseHasMore(payload.has_more);
    olderPages().cursor = payload.next_before || null;
  }
  renderOlderControl();
  return list.children.length;
}

/**
 * The step back under way, or null: a column's `olderPages().step`.
 *
 * `#204 reply-arrow`. A second caller while a step is in flight is handed THAT step rather than
 * turned away. The automatic trigger and the button never notice the difference — they asked for
 * a step, and one is coming — but the walk a reply's arrow makes counts the pages it reads, and
 * one turned away would have counted a page it never saw and looked for its message too early.
 */

/**
 * One step further back.
 *
 * Guarded against re-entry rather than debounced: the automatic trigger fires on every scroll
 * event, and a phone produces a lot of those.
 *
 * `signal`, `#262 search-load-older`: the walk for the search stops its read on the wire with it. A
 * step aborted that way ends quietly, as no failure. A scroll that asks while it is under way is handed
 * the same step, and goes with it.
 *
 * @param {AbortSignal} [signal]
 */

function loadOlder(signal?: CancelSignal): Promise<void> | null {
  // `#3235`: a step the server answered pending is its walk's to finish.
  // Scrolls, taps and citation seeks all come through here, and measured
  // live they asked the same cursor dozens of times in two minutes while
  // one walk ran. The walk's event or its bounded recheck clears the mark
  // before retaking the step, so nothing here can be that retake.
  if (olderPages().cursor !== null && olderPages().pendingAt === olderPages().cursor) return null;
  // A click's event is not a signal.
  const abort = signal && typeof signal === "object" && "aborted" in signal ? signal : undefined;
  const pages = olderPages();
  if (pages.step === null) {
    // The step is this column's, and so is forgetting it, in the task it ends in. `#229`.
    // Forgotten on the record it was started on (`#3469` review): through
    // `olderPages()` an overtaken step clearing `step` took the replacement's
    // promise with it, so the next scroll started a walk beside that one.
    const step = (providerFacts.threading() ? loadOlderTimeline(abort) : loadOlderPage(abort)).finally(inThisColumn(() => {
      if (pages.step === step) pages.step = null;
    }));
    pages.step = step;
  }
  return pages.step;
}

/**
 * `loadOlder` for a provider without threads: one step of the plain channel page.
 *
 * @param {AbortSignal} [signal]
 */

async function loadOlderPage(signal?: CancelSignal, retried = false): Promise<void> {
  const stands = capture();
  if (!stands()) return;
  const steps = columnSteps();
  if (olderPages().moreAbove !== true || !olderPages().cursor || olderPages().inFlight) {
    return;
  }
  const channel = selectedChannelId();
  if (!channel) {
    return;
  }
  const pages = olderPages();
  const sent = pages.cursor;
  pages.inFlight = true;
  renderOlderControl();
  try {
    let payload;
    // `#3216`: as every timeline read, this step records when it was sent, so a page
    // sent before a Done cannot speak for that message when it lands after it.
    const sentEpoch = readLedger.epoch();
    try {
      const path = `/api/v1/channels/${encodeURIComponent(channel)}/page` +
          `?limit=${DISCORD_PAGE_LIMIT}&before=${encodeURIComponent(sent as string)}&render=html` +
          `&reason=${timelineReader.olderReadReason()}`;
      payload = await readWithin(path, (wire) => api(path, { signal: wire }), null, null, signal ?? null);
    } catch (error) {
      // Stopped by the walk that asked for it: no failure, and nothing to draw. `#262`.
      if (signal && signal.aborted) return;
      if (!stepStanding(pages) || !stands()) return;
      // `#2549`: a read that failed for a step the walk no longer holds: retaken once from the
      // cursor now held, or shown as failed on the control — as in `loadOlderTimeline`.
      if (channel === selectedChannelId() && olderPages().cursor !== sent) {
        if (!retried && olderPages().moreAbove) {
          olderPages().inFlight = false;
          return await loadOlderPage(signal, true);
        }
        olderPages().failedAt = olderPages().cursor;
        return;
      }
      if ((error as { timedOut?: boolean }).timedOut && channel === selectedChannelId()) {
        olderPages().failedAt = sent;
      }
      throw error;
    }
    if (!stepStanding(pages) || !stands()) return;
    if (payload && typeof payload === "object") readLedger.noteSent(payload, sentEpoch);
    if (channel !== selectedChannelId()) return;
    // `#2549 older-step-discarded-by-read`: as in `loadOlderTimeline`, the answer is stale
    // only when the cursor it was sent from is no longer the walk's — a read that merely
    // started meanwhile (which is all the global generation ever recorded) does not stale it.
    if (olderPages().cursor !== sent) {
      if (!retried && olderPages().moreAbove) {
        olderPages().inFlight = false;
        return await loadOlderPage(signal, true);
      }
      olderPages().failedAt = olderPages().cursor;
      return;
    }
    // `#2851 page-route-cache-answer`, as in `loadOlderTimeline` (`#2264`): an empty
    // step at the same cursor is the server saying no rows can be given yet — its one
    // walk of the view is fetching them (`older_pending`), and the stream's `older`
    // event says when it ends (`takeOlderEvent`); or a failed walk backs the view
    // off, and only the reader's tap tries again. Either way nothing is drawn, the
    // cursor stays, and the scroll takes no further step meanwhile
    // (`maybeLoadOlder`). The page route answers step-backs through that same older
    // machinery now, so its pending page takes this branch too; without it the step
    // would re-ask at once and the control would say "Loading older" for good.
    if (sent !== null && payload.next_before === sent && payload.has_more === true &&
        (payload.messages || []).length === 0 && (payload.threads || []).length === 0 &&
        // A search walk (signalled) owns its empty pages (#578: they spend its
        // budget and it says nothing older came); only a reader's own step
        // takes an unmarked empty as pending.
        (payload.older_pending === true || refreshFailed(payload) || !signal)) {
      const unmarked = payload.older_pending !== true && !refreshFailed(payload);
      const pending = payload.older_pending === true ||
        (unmarked && emptyOlderRetry(olderPages(), sent));
      // `#2851`: the walk's event may have beaten this answer here too (see
      // `loadOlderTimeline`): consume it the same way.
      if (pending && olderPages().walkEndedAt === sent) {
        const brought = olderPages().walkEndedOk === true;
        olderPages().walkEndedAt = null;
        olderPages().walkEndedOk = false;
        // `#2843`: brought rows are still pending until the retake below, so a
        // search walk waiting on this step sees one pending step, not a page.
        olderPages().pendingAt = brought ? sent : null;
        olderPages().failedAt = brought ? null : sent;
        if (brought) {
          deps.clock.setTimeout(() => inColumn(steps.column, () => {
            if (!stepStanding(pages) || !stands() || olderPages().cursor !== sent || olderPages().pendingAt !== sent) return;
            olderPages().pendingAt = null;
            guardQuietly(loadOlder)();
          }), 0);
        }
        return;
      }
      olderPages().pendingAt = pending ? sent : null;
      olderPages().failedAt = pending ? null : sent;
      if (pending) {
        deps.clock.setTimeout(() => inColumn(steps.column, () => {
          if (!stepStanding(pages) || !stands() || olderPages().pendingAt !== sent || olderPages().cursor !== sent) return;
          olderPages().pendingAt = null;
          guardQuietly(loadOlder)();
        }), unmarked ? OLDER_EMPTY_RECHECK_MS : deps.streamAttached() ? OLDER_RECHECK_ATTACHED_MS : OLDER_RECHECK_UNATTACHED_MS);
      }
      return;
    }
    olderPages().pendingAt = null;
    olderPages().failedAt = null;
    if (olderPages().walkEndedAt === sent) {
      olderPages().walkEndedAt = null;
      olderPages().walkEndedOk = false;
    }
    // `#427 server-thread-hues`: the step back's colours, before its rows are built.
    noteServerThreadHuesIn(payload.messages || [], [], String(channel));
    observeOutgoingMessages(payload.messages || []);
    const list = el("discord-log");
    // Only rows not already drawn arrive: a step the copy answers in part
    // re-serves rows the list holds, and prepending those again would
    // draw every one of them twice (as `applyTimelinePage`'s older path
    // already guards).
    const drawnIds = new Set([...list.children].flatMap(idsOf));
    const arriving = glom((payload.messages || []).filter((message) => !drawnIds.has(String(message.id)))).map(discordNode);
    // The step is OVER before the anchored mutation, so that every consequence of it — the rows,
    // the summary and the control's final state — is one change of height rather than three. The
    // block below is synchronous, so there is no window in which a second step could start.
    olderPages().moreAbove = olderPager.normaliseHasMore(payload.has_more);
    olderPages().cursor = payload.next_before || null;
    olderPages().inFlight = false;
    // Prepending is a mutation ABOVE the viewport, which is the one case browser scroll anchoring
    // does not handle. Same helper as the fold control, deliberately.
    // Additive: this step PREPENDS, so the rows already on screen keep the archive they arrived
    // with and these older ones bring their own.
    noteArchived(payload, false);
    preservingScroll(() => {
      list.replaceChildren(...arriving, ...list.children);
      // Inside the anchored mutation with everything else that changes height. A step back can
      // reveal the QUESTION a loaded answer belongs to, so this is not merely bookkeeping for the
      // new rows — older rows already on screen can become "replied" because of them.
      renderChannelRows();
      // Re-stated inside the SAME anchored mutation. It sits above everything that just arrived,
      // so rewriting it afterwards would be a second change of height above the viewport and the
      // reader would move by whatever the difference happened to be.
      renderChannelSeam(
        channelSummary(list.children.length, olderPager.loadedIsWhole(olderPages().moreAbove), channelName(payload.channel))
      );
      // `#262 search-load-older`. And the search's pass over them, where a filter chooses rows, as in
      // `loadOlderTimeline`: rows drawn and only then hidden would move a reader not at the head.
      if (readRunsSuspended()) applySearch();
      // ...and so is this, for exactly the same reason and one nobody photographs: the LAST step
      // of the walk HIDES #load-older, which is a sibling above the log inside the scrolling
      // element. Taking its height away outside the anchor jerks the reader by the height of a
      // button on the one step where they have finally arrived at the beginning.
      renderOlderControl();
    });
    if (!stands()) return;
    saveChannelScope();
    if (!stands()) return;
    renderScrollTools();
    // The rows that just arrived above the viewport are candidates too, and the reader is right
    // at the top of them. `#49 cached-summaries`.
    requestVisibleSummaries();
  } finally {
    // The success path has already done both, and doing them again is a no-op. This is here for
    // the FAILURE path, where the step must stop reporting itself in flight — its own record's
    // step, never a replacement's (`stepStanding`).
    if (stepStanding(pages) && stands()) {
      pages.inFlight = false;
      renderOlderControl();
    }
  }
}

/**
 * `#2426` R2: the current channel view drawn again from the store, keyed in place, with its seams:
 * after a break-off let rows go, or a fill brought some into a gap. The caller holds the row being
 * read (`preservingScroll`).
 */

function islandRedraw(): void {
  const rows = projectView();
  if (!rows) return;
  timelineRows().messages = rows;
  const keeps = readFilterKeeps();
  const shown = rows.filter((message) => !hiddenEmpty(message) && (!hidingRead() || keeps(message)));
  const list = el("discord-log");
  const keptSelection = deps.selectionIn ? deps.selectionIn(list) : null;
  patchRows(list, glom(shown), (group) => discordNode(group), [], (drawn, incoming) => drawn === incoming, selection().view);
  islands.placeGaps();
  if (keptSelection && deps.restoreSelectionIn) deps.restoreSelectionIn(list, keptSelection);
  holdingReplyArrows(renderChannelRows);
  listState().backlog = shown.length;
  renderChannelSeam(channelSummary(shown.length, olderPager.loadedIsWhole(olderPages().moreAbove),
    channelName(knownChannel(selectedChannelId()))));
}

/**
 * `#2426` R2: an around answer (one stretch of the view, id-based) into the store, every view, by id:
 * no cover's floor moves and nothing is removed by absence (it is a stretch, not a newest page).
 * Answers the view's messages it carried, as the store keeps them.
 */

function foldAroundPage(payload: TimelineResponse): Message[] {
  const canon = channelStore.current();
  noteServerThreadHuesIn(payload.messages || [], [], String(selectedChannelId()));
  observeOutgoingMessages(payload.messages || []);
  const carried: Message[] = [];
  for (const message of payload.messages || []) {
    const kept = upsertMessage(canon, message);
    if (inView(kept, selection().view, selection().threadId)) carried.push(kept);
  }
  for (const thread of payload.threads || []) upsertThread(canon, thread);
  // Slack's All: the threads whose replies the server could not prove whole came as roots alone;
  // their chips say so (replycounts.ts) until the thread's own read brings them.
  const leftOut = (payload as { around?: { replies_left_out?: unknown } }).around?.replies_left_out;
  if (Array.isArray(leftOut)) noteRepliesLeftOut(canon, leftOut);
  noteArchived(payload, false);
  return carried;
}

/** `#2426` R3: one message and its neighbours, from the server's copy, as an island of this view. */

/**
 * `#2426` R3 (owner request 383): the box a link jumps to at once, before its message is read: a
 * dashed place where the message will land, by the time its id says it was written (at the head of
 * the list when it says nothing), brought to the middle of the screen. The message, once it comes,
 * takes the box's place.
 */

function standLinkBox(target: string, place?: (box: HTMLElement) => void): HTMLElement {
  const list = el("discord-log");
  const area = el("scroll-area");
  const box = document.createElement("li");
  box.className = "pending-reply link-box";
  box.setAttribute("data-link-box", target);
  box.setAttribute("aria-busy", "true");
  const line = document.createElement("span");
  line.className = "pending-replies-line";
  line.textContent = "Loading the message…";
  box.append(line);
  const ms = timeOfId(target);
  const before = ms === null ? null : [...list.children].find((row) => isMessageRow(row) && rowNewestMs(row) > ms) || null;
  // As tall as a typical message where it stands (review 0a3d, R12): the message then lands with its
  // top near the box's top, not 66 px above it.
  const rows = [...list.children].filter((row) => isMessageRow(row));
  const at = before ? rows.indexOf(before) : rows.length;
  const near = rows.slice(Math.max(0, at - 8), at + 8).map((row) => row.getBoundingClientRect().height);
  box.style.height = `${typicalRowPx(near, PENDING_REPLY_PX_DEFAULT, (area.clientHeight || 0) * 0.6)}px`;
  // The neighbours older than it come with it (ten each way): their boxes stand above it now, so the
  // box can stand mid-screen at once and the message, when it comes, takes its place without moving.
  const above = Array.from({ length: LINK_AROUND_EACH_WAY }, () => {
    const neighbour = document.createElement("li");
    neighbour.className = "pending-reply link-box-neighbour";
    neighbour.setAttribute("aria-hidden", "true");
    neighbour.style.height = `${PENDING_REPLY_PX_DEFAULT}px`;
    return neighbour;
  });
  preservingScroll(() => {
    const at = before || (ms === null ? list.firstElementChild : null);
    for (const neighbour of above) list.insertBefore(neighbour, at);
    list.insertBefore(box, at);
  });
  linkBoxNeighbours.set(box, above);
  if (place) {
    place(box);
  } else {
    const rect = box.getBoundingClientRect();
    const band = area.getBoundingClientRect();
    deps.nudge(area, rect.top - (band.top + (area.clientHeight - rect.height) / 2));
  }
  return box;
}

const linkBoxNeighbours = new WeakMap<HTMLElement, HTMLElement[]>();

async function jumpAround(target: string, place?: (box: HTMLElement) => void): Promise<boolean> {
  const view = selection().view;
  if (!providerFacts.threading() || (view !== "main" && view !== "flat")) return false;
  const context = channelContextKey();
  // The row the reader stood on before the box: a read that brings nothing to land puts them back on
  // it (review e1d6/0a3d, R12), rather than wherever taking the boxes out leaves the scroll.
  const area = el("scroll-area");
  const was = scrollAnchor(area);
  const wasId = was ? was.getAttribute("data-context-id") || idsOf(was)[0] || null : null;
  const wasTop = was ? was.getBoundingClientRect().top : 0;
  const wasAtFoot = area.scrollHeight - area.scrollTop - area.clientHeight <= 1;
  const box = standLinkBox(target, place);
  let landed = false;
  try {
    landed = await jumpAroundFrom(target, view, context);
    return landed;
  } finally {
    const standing = [box, ...(linkBoxNeighbours.get(box) || [])].filter((node) => node.parentNode);
    if (standing.length) preservingScroll(() => { for (const node of standing) node.parentNode?.removeChild(node); });
    if (!landed && context === channelContextKey()) {
      const again = wasId ? [...el("discord-log").children].find((row) => (row.getAttribute("data-context-id") || idsOf(row)[0]) === wasId) : undefined;
      if (wasAtFoot) deps.nudge(area, area.scrollHeight - area.scrollTop - area.clientHeight);
      else if (again) deps.nudge(area, again.getBoundingClientRect().top - wasTop);
    }
  }
}

async function jumpAroundFrom(target: string, view: string, context: string, beforeLand?: () => boolean): Promise<boolean> {
  const stands = capture();
  if (!stands()) return false;
  const path = `${timelineReader.timelinePath(null, null, "older")}&around=${encodeURIComponent(target)}&below=${LINK_AROUND_EACH_WAY}&above=${LINK_AROUND_EACH_WAY}`;
  let payload: TimelineResponse;
  try {
    payload = await readWithin(path, (signal) => timelineReader.readTimeline(path, { signal }));
  } catch (_error) {
    return false;
  }
  const around = (payload as { around?: { held?: unknown; more_below?: unknown } }).around;
  if (!stands() || !around || around.held !== true || context !== channelContextKey() || selection().view !== view) return false;
  // `#2426` R4: what the caller measures in the same task as the landing, before it (a far card's place);
  // false: the caller no longer wants the stretch (a growth whose search the reader closed), and nothing lands.
  if (beforeLand && !beforeLand()) return false;
  preservingScroll(() => {
    landStretch(payload, around.more_below !== false, null);
    // The landing that follows (in the same task, before any paint) centres the message where the
    // box was centred (`place`), so it takes the box's place.
    islandRedraw();
    // `#2426` R4, as `#262`: where the search's filter chooses rows, its pass over the rows that just
    // arrived runs inside the same anchored mutation: drawn and only then hidden, they would take
    // their height away outside it and move the reader.
    if (readRunsSuspended()) applySearch();
  });
  if (!stands()) return false;
  saveChannelScope();
  return stands() && timelineRows().messages.some((row) => String(row.id) === target);
}

/**
 * Fold `payload`'s messages into the store and place them as an island of the view (islands.ts
 * `placeStretch`): under everything held the floor moves down to them, with an uncounted seam above
 * the held rows; touching what is held, the held stretch grows; inside a seam, it narrows or splits.
 * `moreBelow` says whether older history exists below the stretch; `seed` is the message a step back
 * from under the new floor reads around when the payload brought no cursor (R4's island of one).
 */
function landStretch(payload: TimelineResponse, moreBelow: boolean, seed: string | null): void {
  const before = timelineRows().messages.map((row) => ({ id: String(row.id), ms: timeOf(row, "timestamp") }));
  const arrived = foldAroundPage(payload);
  const stretch = arrived.map((row) => ({ id: String(row.id), ms: timeOf(row, "timestamp") })).sort((a, b) => a.ms - b.ms);
  const cover = channelStore.current().views.get(viewKey());
  if (!cover) return;
  const placed = placeStretch(before, cover.gaps || [], stretch);
  if (placed.gaps.length) cover.gaps = placed.gaps;
  else delete cover.gaps;
  if (placed.lowersFloor && placed.floorMs !== null) {
    cover.floor = moreBelow ? placed.floorMs : null;
    cover.more = moreBelow;
    cover.cursor = payload.next_before || null;
    olderPages().cursor = payload.next_before || null;
    olderPages().moreAbove = moreBelow;
    olderPages().aroundSeed = payload.next_before ? null : seed;
  }
}

/**
 * `#2426` R4: a search hit the server sent whole, folded into the store as an island of one with no
 * read (the reader's act asked for it: a clear with the reader on it). False where islands do not
 * apply (another view, another channel, a message the view does not show).
 */
/**
 * `#2426` R4 (review 2c99 item 1): the time of the oldest message the current view holds, from its own
 * rows: never the channel store's oldest, which also holds thread reads, pins and other views.
 */
function viewOldestMs(): number | null {
  let oldest: number | null = null;
  for (const message of timelineRows().messages) {
    const ms = Date.parse(String(message.timestamp || ""));
    if (Number.isFinite(ms) && (oldest === null || ms < oldest)) oldest = ms;
  }
  return oldest;
}

function canFoldAsIsland(hit: Message): boolean {
  const view = selection().view;
  if (!providerFacts.threading() || (view !== "main" && view !== "flat") || screens.view() !== "discord") return false;
  if (String(hit.channel_id || "") !== String(selectedChannelId())) return false;
  return inView(hit, view, selection().threadId);
}

function foldHitAsIsland(hit: Message): boolean {
  const stands = capture();
  if (!stands() || !canFoldAsIsland(hit)) return false;
  const id = String(hit.id);
  const held = () => timelineRows().messages.some((row) => String(row.id) === id);
  if (held()) return true;
  preservingScroll(() => {
    landStretch({ messages: [hit], threads: [], next_before: null } as unknown as TimelineResponse, true, id);
    islandRedraw();
    if (readRunsSuspended()) applySearch();
  });
  if (!stands()) return false;
  saveChannelScope();
  return stands() && held();
}

/**
 * `#2426` R4: a far search hit's island grows by around: one id-based read of the hit and its
 * neighbours, landed as an island. False when the read failed, brought nothing, or the reader left.
 */
async function growAround(target: string, stillOn: () => boolean = () => true, wanted: () => boolean = () => true,
  anchored?: (yes: boolean) => void): Promise<boolean> {
  const view = selection().view;
  if (!providerFacts.threading() || (view !== "main" && view !== "flat")) return false;
  // Anchored on the hit itself (liaison 1165, rule 370): the card gives way to the hit's real row,
  // which stands where the card stood as the read lands.
  const area = el("scroll-area");
  // The card's place is taken in the same task as the landing, just before it (review f1ec N2): whatever
  // moved it since the tap (the page placing a late answer, a chip's jump, the reader) moved it on screen
  // too, so the hit takes the place the card has then, never the one it had at the tap. The hit is the
  // anchor when the card stands on screen then (the reader is at it); otherwise the row being read
  // holds, as for every landing (preservingScroll in jumpAroundFrom).
  // A growth whose search the reader closed while the read was out lands nothing (review f1ec W1): its
  // card went with the search, and an island the reader no longer asked for would draw under them.
  let top: number | null = null;
  const measure = (): boolean => {
    if (!wanted()) return false;
    // The card standing for the hit then, found by id (a placement since the tap may have drawn it anew).
    const card = [...el("discord-log").children].find((row) => row.hasAttribute("data-server-hit") &&
      (idsOf(row).includes(target) || row.getAttribute("data-id") === target));
    if (!card) return true;
    const box = area.getBoundingClientRect();
    const cardBox = card.getBoundingClientRect();
    top = cardBox.height > 0 && cardBox.bottom > box.top && cardBox.top < box.top + (area.clientHeight || 0) ? cardBox.top : null;
    return true;
  };
  const grown = await jumpAroundFrom(target, view, channelContextKey(), measure);
  // Only for a reader still where they tapped (review 2c99 item 2): one who scrolled while the read was
  // out, or closed the search, keeps the place the landing held for them (rule 370).
  let held = false;
  if (grown && top !== null && stillOn()) {
    const row = [...el("discord-log").children].find((one) => !one.hasAttribute("data-server-hit") && idsOf(one).includes(target));
    // Only a row with a box (review b241 F1): one the search's own filter hides as it lands (words with
    // Links or an author, which the server's answer was not asked for) has none, and measuring it would
    // move the list by the card's whole top. Then the row being read holds, as for every landing.
    if (row && row.getClientRects().length > 0) {
      deps.nudge(area, row.getBoundingClientRect().top - top);
      held = true;
    }
  }
  if (anchored) anchored(held);
  return grown;
}

/** The reader has arrived at the top of what is loaded. Take the next step for them. */

function maybeLoadOlder() {
  // Each starter here can capture and forget nested in this scroll
  // (`#3469`); no later one runs behind a forget an earlier one ran.
  const stands = capture();
  if (!stands()) return;
  // `#2426` R2: a seam the reader is reaching fills from their side (islandview.ts), at the head or not.
  if (screens.view() === "discord") guardQuietly(() => islands.onScroll())();
  if (!stands()) return;
  // `#2867`: a far search seam the reader is reaching is measured (its count and blank), at the head or not.
  const measureFar = deps.measureFarSeams;
  if (screens.view() === "discord" && measureFar) guardQuietly(() => measureFar())();
  if (!stands()) return;
  // `#2426` R3: a link's box stands at the head while its message is read: the head reached that
  // way is the link's place, not the reader asking for older history.
  if ([...el("discord-log").children].some((row) => row.hasAttribute("data-link-box"))) return;
  // Not at the head of the Pinned list, which is every pin already: older history adds none to it, and
  // a step taken behind it reads for a list that is not on screen. A pin older than what is loaded is
  // walked back to when the filter goes (`walkToFilterAnchor`, `#243 filter-keeps-selection`).
  if (screens.view() !== "discord" || pinsView().only || olderPages().moreAbove !== true || olderPages().inFlight) {
    return;
  }
  // `#262 search-load-older`. Nor while a filter chooses rows, where the step back offers a bounded walk
  // instead (`searchOffered`). Measured in Chromium: once a search emptied the list, each step's page,
  // drawn and then hidden by the search, moved the scroll position at the head enough to fire the next
  // step, and the page read the channel's whole history back that nobody asked for.
  if (searchOffered()) return;
  // `#2264`: nor while the server is fetching this step's rows, or after it could not: the stream's
  // `older` event, or the reader's tap, takes the step then.
  if (olderStepHeld()) return;
  // `#2862 vibe-talk-windowed-lists-setting`: how close to the top counts is Message loading's (Eager
  // reads ahead of the reader; Lazy and Balanced wait for the top), read now so a change applies at once.
  // Only once the reader has left the newest: at the newest, residency gives the oldest rows up again
  // (`applyResidency`), so a read-ahead there could take back what the next arrival lets go of, and the
  // shipped distance stands.
  const area = el("scroll-area");
  const loading = loadingNow();
  const trigger = loading && !followsNewest(area) ? loading.olderTriggerPx : OLDER_TRIGGER_PX;
  if (area.scrollTop > trigger) {
    return;
  }
  // `#68 pull-to-refresh`. A FINGER ON THE GLASS SUSPENDS THIS STEP — not just a finger that has
  // already been recognised as a pull. Two reasons, and the second is the one that makes both
  // features reachable at once:
  //
  //   * prepending history under a finger that is mid-drag moves the ground the reader is
  //     steering by, which is the fight this design exists to avoid; and
  //   * the pull can only begin where the list has run out, so a step back that fires the instant
  //     the top comes into range — `preservingScroll` then putting the reader back at a positive
  //     offset — is a step that makes the top UNREACHABLE while any history remains. That is
  //     every channel this issue is about.
  //
  // Suspended, never dropped: the step is remembered and taken the moment the finger lifts, which
  // is what keeps `#65 scrollback-paging` automatic rather than turning it into a button.
  if (pullToRefresh.fingerDown()) {
    olderPages().deferred = true;
    return;
  }
  guardQuietly(loadOlder)();
}

/**
 * Whether the column's next step back waits on the server (`#2264`): its cursor's step was answered
 * `older_pending`, or its walk failed. Only while that is still the column's cursor.
 */
function olderStepHeld(): boolean {
  const older = olderPages();
  return older.cursor !== null && (older.pendingAt === older.cursor || older.failedAt === older.cursor);
}

/**
 * The stream's `older` event (`#2264 vibe-talk-all-view-older-load-stuck`): the server's walk of a
 * view's older history, begun for a step back it answered `older_pending`, ended. In each column whose
 * step that was (same channel, view, thread and cursor): when the walk brought its rows, the step is
 * taken again at once, and the server answers it from what the walk brought; when it failed, the
 * control says so and offers the retry.
 */
function takeOlderEvent(event: { channel_id?: unknown; view?: unknown; thread_id?: unknown; before?: unknown; ok?: unknown }): void {
  const stands = capture();
  if (!stands()) return;
  const take = () => {
    if (!stands()) return;
    const older = olderPages();
    if (typeof event.before !== "string" || older.cursor !== event.before) return;
    if (String(selectedChannelId()) !== String(event.channel_id) || selection().view !== event.view) return;
    if (selection().view === "thread" && String(selection().threadId) !== String(event.thread_id)) return;
    // `#2851`: a walk the copy serves ends in the same instant it answers the step
    // pending, and its event races that answer on another connection. An event
    // that beats the answer is remembered for the pending branch to consume when
    // the answer lands, rather than dropped for arriving first.
    if (older.pendingAt !== event.before) {
      if (older.inFlight) {
        older.walkEndedAt = event.before;
        older.walkEndedOk = event.ok === true;
      }
      return;
    }
    older.pendingAt = null;
    if (event.ok === true) {
      guardQuietly(loadOlder)();
    } else {
      older.failedAt = event.before;
      renderOlderControl();
    }
  };
  take();
  inOtherColumn(take);
}

/** The finger has left the glass. Take the step that was refused while it was down. */

function takeDeferredOlder() {
  if (!olderPages().deferred) {
    return;
  }
  olderPages().deferred = false;
  maybeLoadOlder();
}

// --- pulling the channel down to refresh it -----------------------------------------------------
//
// `#68 pull-to-refresh`. The owner found the channel hours out of date and reached for the gesture
// his thumb already makes: "especially when I swipe up on this view and it shows me something very
// stale." `4e3d850` fixed the staleness itself — the view re-reads on entry and polls while it is
// up — and that covers being stale AND WAITING. It gives no way to say "refresh, NOW".
//
// THE TWO GESTURES AT THIS END OF THE LIST ARE TOLD APART BY WHERE THE LIST RAN OUT, and the rule
// is two sentences long because it has to leave BOTH of them reachable on a channel that still has
// history above the reader — which is every channel this issue is about:
//
//   1. A FINGER ON THE GLASS SUSPENDS THE AUTOMATIC STEP BACK (`maybeLoadOlder` above). Deferred,
//      not dropped: it is taken the moment the finger lifts.
//   2. THE PULL'S TRAVEL IS MEASURED FROM WHERE THE LIST RAN OUT, never from where the finger
//      landed. An overscroll begins at the edge, so the pixels the finger spent getting to the top
//      are scrolling and only the pixels after it are a pull.
//
// Together those give the reader one continuous motion for each meaning, and neither is a mode:
//
//   * drag up through the history — the list scrolls; if the finger lifts within OLDER_TRIGGER_PX
//     of the top the deferred step fires and the walk back continues, `#65 scrollback-paging`;
//   * drag DOWN until the list runs out and keep going — the extra PULL_ARM_PX past the edge is
//     the overscroll, and that is the pull. `overscroll-behavior: contain` on #scroll-area is what
//     leaves that overscroll to this page rather than letting the browser's own pull-to-refresh
//     reload the whole application.
//
// The earlier reading of this — "judged by the scroll position at touchstart" — is what rule 2
// replaces, and it was wrong in a way no test then reached: arriving at the top of a paged channel
// fires the step back, `preservingScroll` restores the reader to a positive offset, and so
// `scrollTop === 0` at touchstart was a state a reader on a channel with history could never be
// in. The gesture existed only once the whole channel had been walked back.
//
// Rule 2 keeps what that reading got right, and for the reason it was chosen: a flick started a
// little below the top runs the list out within a single frame, so the first touchmove the page
// sees already reports zero. Anchoring at the edge means that flick has travelled nothing yet —
// judging it from where the finger IS would turn ordinary scrolling into a refresh.
//
// `keepPosition: false`, unlike Refresh and unlike the poll. This is a gesture made AT THE TOP of
// the history asking for what is new, and "keep my place" there means "stay at the oldest thing
// you have loaded", which is the opposite of the request. The button keeps its place because it
// is pressed from wherever the reader happens to be reading.
//
// ...AND PULLING UP PAST THE NEWEST MESSAGE. `#188 pull-refresh-bottom`. The same gesture at the
// other end of the list, which is the end the owner actually reads at: "I want pull UP to trigger
// refresh even IF messages were loaded in the past." The pull above answers only a reader at the
// TOP. Before anything has loaded, that is everyone — an empty list is at its top — which is why
// it seemed to work then; once a channel has loaded, the reader is parked at the newest line, a
// whole history away from it. Bouncing against the bottom did nothing, and showed nothing.
//
// ONE GESTURE, TWO EDGES, and the edge is whichever end of the list ran out under the finger. A
// list too short to scroll is at both ends at once, and there the direction decides: down is the
// top's pull, up is the bottom's. The axis test, the second-finger refusal, the threshold and the
// refusal during a step back are shared, because a second gesture beside this one would be a
// second set of rules about what counts as a pull, and the two would drift. What differs, and why:
//
//   * A PULL UP MUST BEGIN WITH THE READER PARKED AT THE NEWEST LINE — `atBottom` at touchstart,
//     the same test that decides whether a re-read follows them. The top cannot ask this (rule 1:
//     the step back makes "already at the top" unreachable on a paged channel), but nothing pages
//     in at the bottom, so the bottom can. It is what keeps a fling from refreshing: a drag that
//     starts in the history and runs the list out is a scroll however far the finger goes after
//     it. Only a reader who stopped at the bottom and pulled again is asking.
//   * ITS TRAVEL IS STILL MEASURED FROM WHERE THE LIST REALLY RAN OUT, which is rule 2 — to within
//     PULL_EDGE_SLACK_PX, not `atBottom`'s thumb-sized slack. The pixels inside that slack still
//     scroll, and pixels that scroll are not a pull.
//   * `keepPosition: true`, like the poll. The reader is AT the newest line, which is the one place
//     "keep my place" and "show me the newest" are the same instruction — and keeping it means a
//     refresh does not throw away the history they walked back through to get here.
//   * A READ ALREADY IN FLIGHT IS THE REFRESH. A poll, the stream's catch-up or the cold start's
//     re-read is reading what the reader asked for, so the release waits for it and reports it
//     rather than putting a second read on the wire behind it — whether it was already on the wire
//     when the finger landed or began while the finger was down. The top's pull is NOT offered
//     over a read in flight, as before: its release asks `loadDiscord` directly, which can only
//     queue behind that read and return at once, and it would report a refresh that had not
//     happened. The foot has to be offered there all the same. On a weak signal a channel read can
//     hang for as long as the connection stalls, which is just when the owner bounces against the
//     bottom, and a pull that showed nothing then would be "I don't get a refresh that shows in
//     the UI" all over again.
//   * WHAT IT REPORTS IS ABOUT THE VIEW IT WAS ASKED OVER, AND FROM THE RELEASE ON. A reader on a
//     slow read taps another tab, another thread or another channel; the read they pulled for is
//     then folded away for later, and the freshness the page restores belongs to the view they
//     went to. Said at the foot, that would be "Updated" at a time the reader never refreshed,
//     with "new messages" for rows that arrived with a different view. So the result is dropped
//     once the view is not the one pulled, and "Updated" needs a read that landed since the
//     release.
//   * IT SAYS WHAT IT FOUND, ITSELF. At the top the affordance gives way to the freshness pill,
//     which then says "Updated 07:15" or "Refresh failed" in the same place. From the bottom that
//     pill is a screen away, so the affordance says it, for PULL_RESULT_MS, and goes.
//
// Chrome's OWN pull-to-refresh is not a concern at either end, and must not become one: it
// reloads the whole application — the live stream, a call, the reader's place — to re-read a list
// this page can re-read by itself. `overscroll-behavior: none` on the document and `contain` on
// #scroll-area already keep every overscroll on this list: `contain` rather than `none`, so the
// platform's own stretch at the edge still shows, which is the bounce the owner described and a
// fair cue that the list has run out.
//
// The gesture itself — the touch it follows, its thresholds (PULL_ARM_PX, PULL_EDGE_SLACK_PX,
// PULL_RISE_PX, PULL_RESULT_MS, PULL_WAIT_MS) and the affordance's words (PULL_LABELS) — is
// web/src/view/channel's (`createPullToRefresh`, `#624 voice-page-modularity`); what a refresh reads is
// here.

function settleAfterRead(messages: readonly Message[], how: { area: HTMLElement; keepPosition: boolean; ownAct?: boolean; wasAtNewest: boolean; previousTop: number; anchorId?: string | null; anchorTop?: number; around?: { marks: { id: string; top: number }[]; near: ReturnType<typeof rowNeighbours> } | null; heldPlaceAt?: number; composerTop?: number | null }): void {
  const previous = listState().newestId;
  // `#3469` review: infrastructure is never arrival news, in any channel. The whole
  // computation runs over the rows that can be news, rather than the chip filtering
  // afterwards, so a mixed read counts only its ordinary half and the toggle itself
  // invents nothing — showing an old weekly thread whose reply stands newest leaves
  // the baseline where it stood, and hiding it can't make `previousAt` negative.
  // `newestId` holds that baseline everywhere it's written, and nothing else reads
  // it as a display cursor. The rows themselves are all drawn either way, and the
  // chip's count of rows below the reading position still follows them whole.
  const news = newsRows(messages);
  const newest = news.length ? String((news[news.length - 1] as Message).id) : null;
  const moved = newest !== null && listState().newestId !== null && newest !== listState().newestId;
  // `#2230 vibe-talk-reading-row-stays-put`: the reader's own sends among what this read brought (the
  // outbox's, `ownPostStands`, and a confirmed card's, `ownConfirmed`) are never counted as arrivals on
  // the jump, and a confirmed card's is followed at the foot as it always was (below). How many
  // arrived is counted from the message that was newest before; when it is not in the list any more
  // (more arrived than one read holds, or it was deleted) only that something did (`#207`).
  const previousAt = previous === null ? -1 : news.findIndex((message) => String(message.id) === previous);
  const fresh = moved && previousAt >= 0 ? news.slice(previousAt + 1).map((message) => String(message.id)) : [];
  const confirmed = (id: string): boolean => deps.ownConfirmed?.(id) === true;
  const othersFresh = fresh.filter((id) => !ownPostStands(id) && !confirmed(id));
  const followsOwnSend = fresh.some(confirmed);
  const arrived = moved && how.ownAct !== true && (previousAt < 0 || othersFresh.length > 0);
  const arrivedCount = previousAt >= 0 ? othersFresh.length : null;
  listState().newestId = newest;
  // `#243 filter-keeps-selection`. A message a filter change holds in place stays where that change
  // put it, whatever this read measured when it was sent — before the change, perhaps — and whether or
  // not the reader was on the newest line then.
  if (how.keepPosition && keepFilterHold()) {
    if (arrived) {
      setJumpNewest(true, "discord", arrivedCount);
    } else {
      renderJumpNewest();
    }
    return;
  }
  // `#2230 vibe-talk-reading-row-stays-put` (owner 370, superseding `#1209`'s follow-at-rest): a
  // keeping read that is not the reader's own act holds the row being read at the foot too. What it
  // brought lands below that row, seen past its bottom edge, and the jump says it came; only the
  // reader's own acts (`ownAct`: entering, a setting they changed) still take them to the newest.
  // A list with nothing drawn before (`previous === null`) and a walk back (`heldPlaceAt`) land
  // as they always did.
  // The reader's own confirmed card coming back is theirs to see: followed, as before.
  const holdsAtFoot = how.wasAtNewest && how.ownAct !== true && previous !== null && how.heldPlaceAt === undefined &&
    !followsOwnSend;
  if (how.keepPosition && (!how.wasAtNewest || holdsAtFoot)) {
    // A pixel offset is not a place in a conversation: an edit or deletion above it changes which
    // message occupies that pixel. Prefer the same rendered message at the same viewport offset.
    // A deleted anchor has no semantic destination, so only that case falls back to the old offset.
    // ...or the line of the collapsed run it has joined since. `#221 read-modes`.
    // `#612 view-stability`: in the Threads list, not after a card a reply moved to the foot (`heldRowAfter`).
    const held = heldRowAfter(how);
    // `#2292 vibe-talk-windowed-composer-foot-fight`: while the composer the reader is writing in
    // held the view as the read landed (`composerTop`, `#1839`), it is the place kept, not a row:
    // the scroll owner's one composer write puts it back (its foot the keyboard's fitted foot,
    // `#2277`), and the row restore below stands down. Restoring the row after the owner had
    // kept the composer is what moved the composer 46 px with windowed lists on.
    const composerKept = typeof how.composerTop === "number" && how.heldPlaceAt === undefined && deps.keepComposer
      ? deps.keepComposer(how.area, how.composerTop) : false;
    if (composerKept) {
      // Kept above; the jump below is still decided.
    } else if (held && Number.isFinite(how.anchorTop)) {
      deps.toPosition(how.area, how.previousTop);
      deps.nudge(how.area, held.row.getBoundingClientRect().top - held.top);
    } else if (how.heldPlaceAt !== undefined) {
      // As near as the read reaches: the top, when everything it brought is newer than the reader's
      // message — the walk back goes on from there — and otherwise the newest line.
      if (!(messages.length > 0 && timeOf(messages[0], "timestamp") > how.heldPlaceAt)) {
        scrollToNewest();
        setJumpNewest(false, "discord");
        return;
      }
      deps.toPosition(how.area, 0);
    } else {
      deps.toPosition(how.area, how.previousTop);
    }
    if (arrived) {
      // How many, the reader's own sends left out (`arrivedCount`). `#207 scrollback-jump`.
      setJumpNewest(true, "discord", arrivedCount);
    } else if (holdsAtFoot) {
      renderJumpNewest();
    }
  } else if (!how.keepPosition || previous === null || how.heldPlaceAt !== undefined ||
      (moved && !(newest !== null && ownPostStands(newest)))) {
    scrollToNewest();
    setJumpNewest(false, "discord");
  } else {
    // `#1983 vibe-talk-all-view-send-flash`. A keeping read that brought nothing new
    // does not take the reader to the foot: after their own send the new row already
    // stands at the foot, and following it here would move every row on screen by
    // its height for the rest of the read, then put them back as the receipt goes.
    // The reader stays where they are; the jump is decided where they stand. A read
    // behind held rows (`heldPlaceAt`) still lands as it always did: the foot it
    // follows is the true foot of a list that was only partly drawn.
    renderJumpNewest();
  }
}

/**
 * Where the reader is as a read LANDS, for `settleAfterRead`: measured then, never when the read was
 * sent. `#280 scroll-stability`. The owner, 2026-10-13: "I swear I just saw an instance where it jumped
 * me to the bottom of the screen in the main message view (two column mode)... I don't think I touched
 * anything. I think it was something updating underneath." A read is on the wire for as long as the
 * server takes — seconds, behind a bridge — and every read took the reader's place as it went out:
 * one sent while the reader was on the newest line, who then scrolled up to read, threw them back to
 * the bottom when it landed, and one sent while they were further up put them back where they had been
 * before they scrolled. Measured in Chromium (tests/scroll_stability_browser.py). What was true at the
 * send is kept for one question only: `sentAtNewest`, whether the reader was then on the newest line.
 *
 * A read that would take the reader to the newest message — entering the channel over rows already up,
 * saved on this device or drawn by an earlier read — finds them where they are when it lands too: a
 * reader who was on the newest line when it went out and has scrolled away since is reading, and is
 * left there, with the jump to the newest offered for what arrived. One who was not on the newest line
 * when it went out — a pull at the head of the list, a walk back whose snapshot expired — is taken to
 * the newest as asked, as before.
 *
 * Asked once the in-flow loading line over the rows has gone (`renderChannelLoading(false)`): the rows
 * as they stand without it, which is where a browser's own scroll anchoring has held them as it came
 * and went, and where the reader was before it came.
 *
 * @param {HTMLElement} area
 * @param {boolean} keepPosition
 * @param {boolean} sentAtNewest
 */

function landedReadPosition(area: HTMLElement, keepPosition: boolean, sentAtNewest: boolean): { wasAtNewest: boolean; keepPosition: boolean; previousTop: number; anchorId: string | null; anchorTop: number; around: { marks: { id: string; top: number }[]; near: ReturnType<typeof rowNeighbours> } | null; composerTop: number | null } {
  const at = channelReadPosition(area);
  // `#2292 vibe-talk-windowed-composer-foot-fight`: and where the held composer stood in view as
  // the read landed, for `settleAfterRead`: while it holds the view, it is the place kept.
  const composerTop = deps.heldComposerTop ? deps.heldComposerTop(area) : null;
  return { ...at, keepPosition: keepPosition || (sentAtNewest && !at.wasAtNewest), composerTop };
}

/**
 * Capture the channel row the reader is looking at before an authoritative replacement.
 *
 * `#612 view-stability`: in the Threads list, whose cards re-sort as replies come, `around` too — the cards on
 * screen, fully shown first, and each card's neighbours — for when the card held is the one that moved
 * (`heldRowAfter`). The lists of messages are in the order sent, and hold their reader by the row alone.
 */

function channelReadPosition(area: HTMLElement, known: { row: Element; top: number } | null = null): { wasAtNewest: boolean; previousTop: number; anchorId: string | null; anchorTop: number; around: { marks: { id: string; top: number }[]; near: ReturnType<typeof rowNeighbours> } | null } {
  // A message a filter change holds in place is the one kept, and the newest line is not followed.
  // `#243 filter-keeps-selection`. A jump's landed row ahead of it: the reader's latest explicit
  // place, as `captureScroll` prefers it (`#1224 mention-jump-in-view`) — a read landing that
  // rebuilds every row re-finds it by id in `heldRowAfter`, where holding the first row on
  // screen instead would let changed rows between the two move the landed row off its place.
  const anchor = known ? known.row
    : screens.view() === "discord" ? (jumpAnchorRow ? jumpAnchorRow() : null) || heldFilterRow() || scrollAnchor(area) : null;
  const anchorIds = anchor ? idsOf(anchor) : [];
  return {
    wasAtNewest: screens.view() === "discord" && followsNewest(area),
    previousTop: area.scrollTop,
    anchorId: anchor ? anchor.getAttribute("data-context-id") || anchorIds[0] || null : null,
    anchorTop: known ? known.top : anchor ? anchor.getBoundingClientRect().top : 0,
    around: anchor && visibleList() === el("thread-list") ? threadListAround(area) : null,
  };
}

/**
 * The Threads list's cards on screen in `area`, fully shown first, with where each stands, and every card's
 * neighbours (`rowNeighbours`). `#612 view-stability`.
 *
 * @param {HTMLElement} area
 * @returns {ListAround}
 */

function threadListAround(area: HTMLElement): { marks: { id: string; top: number }[]; near: ReturnType<typeof rowNeighbours> } {
  const top = area.getBoundingClientRect().top;
  const foot = top + (area.clientHeight || 0);
  const cards = /** @type {HTMLElement[]} */ ([...el("thread-list").children]).filter((row) => row.hasAttribute("data-context-id"));
  // `#1976 vibe-talk-client-perf`: shown cards stand in list order with
  // non-decreasing bottoms, so a binary search finds the first reaching
  // into the band and only the band is measured, as `scrollAnchor` does —
  // measuring every card was a rect read per thread on every capture here.
  const standing = cards.filter((row) => rowShown(row));
  let lo = 0;
  let hi = standing.length;
  while (lo < hi) {
    const mid = (lo + hi) >> 1;
    if ((standing[mid] as HTMLElement).getBoundingClientRect().bottom > top) hi = mid;
    else lo = mid + 1;
  }
  const shown: { row: HTMLElement; box: DOMRect }[] = [];
  for (let at = lo; at < standing.length; at += 1) {
    const row = standing[at] as HTMLElement;
    const box = row.getBoundingClientRect();
    if (box.top >= foot && box.bottom > box.top) break;
    if (box.bottom > top && box.top < foot) shown.push({ row, box });
  }
  const whole = ({ box }: { box: DOMRect }) => box.top >= top - 1 && box.bottom <= foot + 1;
  const marks = [...shown.filter(whole), ...shown.filter((one) => !whole(one))]
    .map(({ row, box }) => ({ id: threadCardId(row), top: box.top }));
  return { marks, near: rowNeighbours(cards, threadCardId) };
}

/**
 * The cards of the Threads list on screen as a place was read: each card's id and the top of its box, fully
 * shown first, and every card's neighbours. `#612 view-stability`.
 *
 * @typedef {{marks: {id: string, top: number}[], near: Map<string, {prev: string | null, next: string | null}>}} ListAround
 */

/**
 * The row a list holds its reader by once it is drawn again, as `channelReadPosition` read the place, and the
 * top it stood at then: the same message, found by id, or the line of the collapsed run it has joined since
 * (`#221 read-modes`). Null when it is not drawn.
 *
 * `#612 view-stability`. In the Threads list, not a card that has moved, re-sorted to the foot by a reply: the first
 * card on screen then that still stands beside a card it stood beside, and where it stood. The owner: "Whatever
 * I'm looking at should not jump away."
 *
 * @param {{anchorId?: string | null, anchorTop?: number, around?: ListAround | null}} position
 * @returns {{row: Element, top: number} | null}
 */

function heldRowAfter(position: { anchorId?: string | null; anchorTop?: number; around?: { marks: { id: string; top: number }[]; near: ReturnType<typeof rowNeighbours> } | null }): { row: Element; top: number } | null {
  if (!position.anchorId) return null;
  const rows = [...visibleList().children];
  const around = position.around;
  if (around && visibleList() === el("thread-list")) {
    const now = rowNeighbours(rows.filter((row) => row.hasAttribute("data-context-id")), threadCardId);
    if (!neighbourStayed(position.anchorId, now, around.near)) {
      for (const mark of around.marks) {
        const row = rows.find((one) => one.getAttribute("data-context-id") === mark.id);
        if (row && rowShown(row) && neighbourStayed(mark.id, now, around.near)) return { row, top: mark.top };
      }
    }
  }
  const row = shownRowFor(rows.find((candidate) =>
    candidate.getAttribute("data-context-id") === position.anchorId || idsOf(candidate).includes(position.anchorId as string)));
  return row ? { row, top: Number(position.anchorTop) } : null;
}

/**
 * @param {{keepPosition?: boolean, quiet?: boolean, ownAct?: boolean, reason?: string | (string | undefined)[], readAs?: string}} [options]
 *   `keepPosition` marks a RE-read of a channel already on screen — the background poll, or the
 *   Refresh button. It must not drag the reader to the bottom while they are reading older
 *   messages; it follows the newest line only if that is where they already were. The FIRST load
 *   of a channel is the other case and does not pass it: arriving at the top of a long history
 *   means scrolling past everything already read. `reason` says what asked for the read — one of
 *   `DELTA_REASONS`, or `enter`, `reset`, `expired` — which decides whether a timeline read may ask
 *   only for what changed; absent reads in full. A queued read carries the reasons of every
 *   trigger it stands for (`queueDiscordLoad`). `#203 incremental-refresh`. `quiet` and `ownAct`
 *   are a read behind rows a view switch has already drawn (`readBehindSwitch`, `#220
 *   view-switch-instant`): it shows no loading line over them, and what it adds is not counted as
 *   arrived. `readAs` is only the word the read sends the server (`readReasonOf`), and decides nothing.
 */

async function loadDiscord(options?: TimelineReadOptions): Promise<boolean> {
  // The answer matters (`#3469` fold). A mismatch just ran the whole credential
  // forget, so reading on would ask under a token nobody has proved — and,
  // before the screen was claimed for a saved replacement, it was how a manual
  // read cleared a session sign-in had just proved and then read behind the
  // clear. It answers false for exactly that, because leaving quietly wasn't
  // safe where every caller stood: one reading the side column in the same
  // continuation read the cleared side under the unproven replacement before
  // recovery's zero timer fired, the screen having been claimed for that
  // token by the clear itself.
  //
  // A credential that goes DURING the read answers false too (`#3469`),
  // which this comment used to promise without the code doing it. The
  // threaded chain swallows its stale error wherever the generation
  // moved, and a swap during the walk back doesn't even raise one, so
  // no error can carry the news: the capture taken here is asked again
  // on every way out. Every other way out still answers true, a queued
  // or held read included, since the credential stands and the side is
  // its to read.
  //
  // The boolean is the whole contract, throws included (`#3469`). The
  // client's last check can pass, another tab can write the replacement
  // while the catch words an ordinary failure, and the `finally`'s own
  // capture then notices it and forgets — after which the error that
  // reached the poll carried neither a refusal nor `credentialStale`,
  // so the poll read it as the network and armed itself behind the
  // clear. The wrapper below asks the capture once the chain's own
  // `finally` has finished, which is the first moment that can tell,
  // and a read that lost its credential answers false whatever ordinary
  // failure it was about to throw. Ordinary failures still throw while
  // the credential stands, so the poll and the pull keep the failure
  // they word. The refusal that ended the credential is the one
  // exception, and the page tests caught it: the capture doesn't stand
  // precisely because that 401 ran the forget, but the reader is still
  // owed its words on the error panel, and every caller already reads
  // `refusal: "invalid"` as standing down without re-arming.
  if (!screenBelongsToToken()) return false;
  const stands = deps.captureCredential?.() ?? (() => true);
  if (!stands()) return false;
  try {
    return await loadDiscordHeld(options, stands);
  } catch (error) {
    if (!stands() && (error as { refusal?: unknown } | null)?.refusal !== "invalid") return false;
    throw error;
  }
}

async function loadDiscordHeld(options: TimelineReadOptions | undefined, stands: () => boolean): Promise<boolean> {
  if (providerFacts.threading()) { await loadTimeline(options); return stands(); }
  // `remote-ops-audit` W7. As for a timeline read (`loadTimeline`).
  const holdKey = abandonedReads.holdKey();
  if (abandonedReads.held(holdKey, options)) return stands();
  const generation = ++loadState().generation;
  const keepPosition = Boolean(options && options.keepPosition);
  const channel = selectedChannelId();
  if (!channel) {
    setStatus(deps.noChannelWords);
    return stands();
  }
  // Not a timeline read: no view's read is out (`channelReads.readContext`). `#3205`: its
  // holder's identity is the channel, so switching channel preempts it and a poll does not.
  const column = columnWork.active();
  const hold: ReadHolder<TimelineColumn> = {
    column, identity: String(channel), options,
    cancellation: deps.cancellation ? deps.cancellation.create() : null, preempted: false,
    stillCurrent: () => String(selectedChannelId()) === String(channel),
  };
  if (!channelReads.claim(null, hold)) {
    if (!channelReads.preempt?.(column, String(channel), options)) queueDiscordLoad(options);
    return stands();
  }
  const area = el("scroll-area");
  const position = channelReadPosition(area);
  // `#2291 vibe-talk-top-anchor-arrival-27px-race`. As for a timeline read: a refresh nobody asked
  // for, over rows on screen, never puts the in-flow line up over them; the pill says "refreshing…".
  renderChannelLoading(true, false, el("discord-log").children.length > 0 && backgroundRead(options));
  try {
    if (!keepPosition) {
      setStatus("fetching the channel…");
    }
    // `render=html`: this route is also the voice agent's `read_page`, so its bodies are rendered
    // only when asked. `#217 markdown-blocks`.
    const path = timelineReader.withReadReason(
      `/api/v1/channels/${encodeURIComponent(channel)}/page?limit=${DISCORD_PAGE_LIMIT}&render=html`, options);
    // Per attempt, as a timeline read's is (`#3469` review): a bookmark settled between
    // an overtaken read and its replacement doesn't speak over the replacement.
    let sent = readLedger.epoch();
    // `remote-ops-audit` W7. Given up on, the read is kept, and its view held (`abandonRead`).
    const abandoned = { key: holdKey, channel: String(channel), sentAt: Date.now(),
      live: liveEvents.seen(String(channel)), news: liveEvents.news(String(channel)), canon: null,
      generation };
    const payload = await readWithin(path, (signal) => api(path, { signal, asking: () => {
      sent = readLedger.epoch();
      abandonedReads.askedAgain?.(abandoned, Date.now());
    } }),
      (answer) => abandonedReads.abandon(answer, abandoned, (late) => {
        if (late && typeof late === "object") readLedger.noteSent(late, sent);
        drawChannelPage(late, area, landedReadPosition(area, true, false), stands);
      }), hold.cancellation);
    if (hold.preempted || !stands()) return stands();
    // When it was sent, for `noteBookmark`: a bookmark write settled since speaks over it.
    if (payload && typeof payload === "object") readLedger.noteSent(payload, sent);
    if (!currentDiscordLoad(generation, channel, false)) {
      return stands();
    }
    renderChannelLoading(false);
    // Where the reader is now, not where they were when the read went out. `#280 scroll-stability`.
    drawChannelPage(payload, area, landedReadPosition(area, keepPosition, position.wasAtNewest), stands);
  } catch (error) {
    if (hold.preempted) return stands();
    if (stands() && currentDiscordLoad(generation, channel, false)) {
      noteChannelReadFailure(error);
      // `#3505`: the reading settled, though it brought nothing — an offline reopen still
      // cues its reader from the rows it left up, as a timeline failure already did.
      if (deps.readerRowsLanded) deps.readerRowsLanded();
    }
    throw error;
  } finally {
    await finishDiscordLoad(column);
  }
  return stands();
}

/**
 * Draw the newest page of a channel without threads that `loadDiscord` read, the reader placed by `at`
 * (`landedReadPosition`). Also the late answer of such a read given up on (`abandonRead`).
 *
 * @param {any} payload
 * @param {HTMLElement} area
 * @param {ReturnType<typeof landedReadPosition>} at
 */

function drawChannelPage(payload: TimelineResponse, area: HTMLElement, at: ReturnType<typeof landedReadPosition>, stands: () => boolean = capture()): void {
  if (!stands()) return;
  // `#427 server-thread-hues`: this walk's messages carry their threads' colours too.
  noteServerThreadHuesIn(payload.messages || [], []);
  const loaded = applyNewestPage(payload);
  // Inline, at the head of the list, rather than on the transient strip. `#63
  // status-line-placement`: this is a standing fact about what you are looking at, and the strip
  // takes itself away after a few seconds.
  renderChannelSeam(channelSummary(loaded, olderPager.loadedIsWhole(olderPages().moreAbove), channelName(payload.channel)));
  // What is drawn: an empty message the reader hides is not news at the foot (`#386 hide-empty-messages`).
  const messages = (payload.messages || []).filter((message) => !hiddenEmpty(message));
  settleAfterRead(messages, { area, ...at });
  // `#2851 page-route-cache-answer`: the page route answers from the server's copy,
  // dated (`as_of`, `refresh_failed`), like a timeline read — so a landed page says
  // how fresh its rows are through the same noting a timeline read takes, never
  // "fresh" by default: a warm copy is dated by its head check or its oldest held
  // observation, and a cold or gated copy's dated empty page must not claim to be
  // current while its read lands behind it.
  if (!noteFreshRead(payload, stands)) return;
  saveChannelScope();
  if (!stands()) return;
  renderScrollTools();
  // Every row here is new — `applyNewestPage` replaced the list — so the ones on screen have to
  // be asked about again. The summaries owner's `summariesAsked` is what stops that being a second
  // request for a message already answered, which matters most here: this runs every DISCORD_POLL_MS.
  requestVisibleSummaries();
  // `#3505 reader-exact-resume`: an unthreaded channel's landed page is a landed reading too.
  // It never passed through `syncPendingReplies`, so a reader kept for such a channel cued
  // only from the saved copy at boot, and one shelved for another channel never cued at all.
  if (deps.readerRowsLanded) deps.readerRowsLanded();
}

// --- the to-do view: what you have not dealt with yet ---------------------------------------------
//
// `#50 todo-view`. A long backlog of assistant messages is a to-do list in practice, and until now
// nothing on this page could tell the ones that still want attention from the ones already handled.
//
// A SUB-TOGGLE of the channel view rather than a third tab, because it is the same list filtered.
// Turning it on reads a DIFFERENT route — `/todo`, which is the recent window minus what has been
// dealt with — rather than filtering the rows already on screen. That is deliberate: the walk-back
// cursor belongs to the unfiltered channel, and a filtered list paged by an unfiltered cursor would
// step over messages without saying so. So `#load-older` is absent in this mode, and the view is
// honestly the recent window.
//
// THE ONE THING THIS MODE HAS TO SAY OUT LOUD, from `#61 unread-status`: this read state is OURS.
// Discord shares none with a bot, so nothing here is read from the Discord app and nothing here is
// written back to it. `#inbox-note` carries the server's own sentence, quoted rather than rewritten
// here, so the page and the server cannot come to describe the posture differently.
//
// WHAT IS NOT HERE, and why. The issue asks for a SWIPE to dismiss and a PRESS-AND-HOLD to declare
// bankruptcy. Those are a gesture layer — horizontal intent disambiguated from vertical, on the one
// list this page scrolls — and they are a change of their own; this lands the acts themselves, each
// reachable by a control a keyboard can also get to, so the gestures become a second way in rather
// than the only way. It also asks for a message to leave the list when it is REPLIED to; that is
// derived state and needs a reply reference on the server's Message, which is a wire-format change.
// Both are follow-ups, and until the second one lands "dealt with" here is always DECLARED — which
// is why nothing in this file has to decide what happens when derived and declared disagree.

// Is the reader looking at the to-do list rather than the whole channel? Kept across a reload with
// the rest of what was on screen, in `UI_STATE_KEY`. `#189 restore-ui-state`. Since `#221 read-modes`
// this is Hide read, the third of the read modes: the mode being "hide", set only with it. It keeps a
// question of its own (`readModes.hiding()`) because every read path already asks it the one question
// it answers, which is whether read messages are left out of the list.
//
// The mode itself, its names (READ_MODES, READ_MODE_LABELS, READ_MODE_VERBS, READ_MODE_SAID,
// READ_MODE_TITLES), its kept copy (READ_MODE_KEY), what an old record means (`savedReadMode`) and the
// cycle (`nextReadMode`) are web/src/present/rows' (`createReadMode`, `#624 voice-page-modularity`):
// `readModes.mode()` is the mode, and `readModes.hiding()` this question.

/**
 * Put one row in the channel list in time order, and keep everything that DESCRIBES the list in step.
 *
 * TWO paths add a row without a read: a message arriving on the live stream, and a reply this page
 * has just posted. Both are the same fact — the list on screen is now longer than the last `/todo`
 * answer said — and both are wrong in the same way if only the row moves. In to-do mode a message
 * that has just arrived has by definition not been dealt with, so it is one more thing to do, and
 * the head of the list, the backlog count and the bulk control have to say so in the same moment
 * the row appears. Otherwise the view contradicts itself: "nothing left to deal with" written
 * directly above a message, a bulk control hidden while there is something to clear, or a count
 * that says two over a list of three — which `clearBacklog` would then clear all three of.
 *
 * Outside the mode this is an ordinary append, because nothing on screen is claiming a count.
 *
 * `live` says which of the two it is: only the stream's copy can leave a message's thread unknown.
 */

function appendChannelRow(arriving: Message, live = false, folded = false, heldStands?: () => boolean): boolean {
  const stands = heldStands ?? capture();
  if (!stands()) return false;
  // The store's copy, which may keep a thread record this one arrived without. `folded`: the caller
  // folded it already, for every column at once (`appendToColumns`).
  const message = providerFacts.threading() && !folded ? foldLiveMessage(arriving, live) : arriving;
  // Saved once, from the left column: the store is the channel's, not a column's. `#229`.
  const save = () => {
    if (!columnWork.side()) saveChannelScope();
  };
  if ([...el("discord-log").children].some((row) => idsOf(row).includes(String(message.id)))) {
    if (providerFacts.threading()) save();
    return true;
  }
  if (providerFacts.threading()) {
    const id = threadOf(message);
    if (selection().view === "threads" ||
        (selection().view === "thread" && id !== selection().threadId) ||
        (selection().view === "main" && !inView(message, "main", null))) {
      // Not this view's row, but the store has it, and so will the next start. On Main a reply is
      // one more to count on its root's chip, and may bring the root back under Hide read.
      syncUnreadReplies();
      save();
      return true;
    }
    // In time order, not at the foot: a replayed message can be older than the window
    // on screen, and a later draw from these rows must not put it back below newer ones.
    if (!timelineRows().messages.some((held) => String(held.id) === String(message.id))) {
      const at = timeOf(message, "timestamp");
      const later = Number.isFinite(at)
        ? timelineRows().messages.findIndex((held) => timeOf(held, "timestamp") > at) : -1;
      if (later < 0) timelineRows().messages.push(message);
      else timelineRows().messages.splice(later, 0, message);
    }
  }
  // `#196 auto-read-noise`. A placeholder arriving while Hide read is on is already read: it is
  // held with the rest of the channel, and the list — and its count — are not told about it.
  if (hidingRead() && isNoise(message)) {
    save();
    if (stands()) noiseSettings.renderCount();
    return true;
  }
  // `#386 hide-empty-messages`. An empty message is held with the rest and drawn nowhere.
  if (hiddenEmpty(message)) {
    save();
    return true;
  }
  const list = el("discord-log");
  // `#2292 vibe-talk-windowed-composer-foot-fight`: where the composer the reader is writing in
  // stood before this row was drawn above it. The redraw's own hold (`holdingRows`) measures it only
  // after the row stands, below its place, and could only bring it back inside the band's edge, a
  // list padding short of the foot the list's foot keeper then took it back to (8 px each arrival
  // at the desk). Put back from here instead, by the scroll owner's one composer write.
  const area = el("scroll-area");
  const composerTop = deps.heldComposerTop ? deps.heldComposerTop(area) : null;
  // `#2427`: whether the reader stood at the newest before this row was drawn below them.
  const wasAtNewest = screens.view() === "discord" && followsNewest(area);
  // The stream's replay tail can deliver a message older than the page on screen (just
  // above its window, with no read behind it on a flat channel): it stands before the
  // first row sent after it, never below the newest until the poll. Only a row at the
  // foot joins the row above it, as below; one put in earlier is drawn on its own, so
  // no neighbouring row is rebuilt under the reader.
  const sentAt = timeOf(message, "timestamp");
  const before = Number.isFinite(sentAt)
    ? [...list.children].find((row) => {
        const held = rowMessages(row);
        return held.length > 0 && timeOf(held[0], "timestamp") > sentAt;
      }) ?? null
    : null;
  const append = () => {
    // A LIVE ARRIVAL CAN JOIN THE ROW ABOVE IT, and it has to be given the chance: the second half
    // of a split post usually arrives over the stream a fraction of a second after the first, so
    // appending it unconditionally would leave exactly the pair this feature exists for as two rows
    // until the next poll happened to redraw them together.
    const rows = [...list.children];
    const last = rows[rows.length - 1];
    const held = rowMessages(last);
    if (before) {
      list.insertBefore(discordNode([message]), before);
    } else if (held.length > 0 && joinsGroup(held[held.length - 1], message, combineSwitch.on(), doneState().archived)) {
      // The row is REBUILT rather than edited: one constructor for a row, wherever it came from.
      list.replaceChildren(...rows.slice(0, -1), discordNode([...held, message]));
    } else {
      list.append(discordNode([message]));
    }
    // `#84 reply-aware-dismissal`. Re-derive the row states with the new row in place. It is here, in the one
    // appender, rather than at each of its callers: an arriving message can be the ANSWER to
    // something already on screen, so the row that changes is not necessarily the one just added.
    renderChannelRows();
  };
  // `#215 reply-coalesce`. With replies gathered, a new reply to the parent joins the stack, which
  // is ABOVE the foot of the list: the reader below it is held where they are reading.
  // A row put in above the reader holds their place too, as a gathered stack does.
  if (gatheredParent() !== null || before) preservingScroll(append);
  else append();
  if (composerTop !== null && deps.keepComposer) deps.keepComposer(area, composerTop);
  // A live arrival and an acknowledged send are both what a reload should show next.
  save();
  if (!stands()) return false;
  // `#2427`: an arrival grows the view at its foot; what it keeps resident is decided once it stands.
  if (providerFacts.threading() && !columnWork.side()) applyResidency(wasAtNewest);
  return before === null;
}

/**
 * A message that arrived, or was sent from here: into the store once, and onto each column showing
 * messages it belongs in. `#229 desktop-two-column`. Answers the copy the store kept. `replayed`, a
 * copy the stream replayed (`foldLiveMessage`).
 */

function appendToColumns(arriving: Message, live = false, replayed = false): Message {
  const stands = capture();
  if (!stands()) return arriving;
  const message = providerFacts.threading() ? foldLiveMessage(arriving, live, replayed) : arriving;
  inColumn(columns.main, () => appendChannelRow(message, live, true, stands));
  // The main column's save can forget (`#3469`); the side column
  // doesn't then draw the arrival the clear took away.
  if (stands() && sideShowing()) inColumn(columns.side, () => appendChannelRow(message, live, true, stands));
  return message;
}

/**
 * Archive or unarchive ONE row, whichever it is asking for.
 *
 * Both the swipe and the row's button come through here, so the two cannot drift into two notions
 * of what the gesture means.
 */

function readRunPlan(rows: unknown, key: string, joins: unknown, idsFor: unknown = idsOf, forcedIds: Set<string> = new Set<string>()): Map<Element, { role: string; count: number; pinned: number; unread: number }> {
  // `#2691`: a run's unread count from its rows' real read state, so a Shift+O fold of unread
  // rows says "M unread" and never calls them read. Counted message by message rather than
  // "not read, so all of it" (`#3469`): infrastructure the reader folded by hand, or Last K
  // folded for them, isn't unread, and the old reading would have its line say so. A card
  // holds no messages of its own and only a read card joins a card run, whose line counts
  // none of what it folds as unread anyway (`foldCardRuns`).
  return readRuns.plan(rows, key, joins, idsFor, forcedIds, (id: string) => deps.isPinnedId(id),
    (row: Element) => rowMessages(row).filter((message) => stillToDo(message)).length);
}

/**
 * The messages the reader folded away one by one (Shift+O, `#480 fold-one-message-key`), per view
 * as `readRuns` keeps opened runs: ids, so a redraw draws them folded again, in any read mode — a
 * thread being worked through keeps the parts closed up until their line is opened, which takes
 * them out of this set (`openReadRun`). In memory only, as an opened run is: a reload lays the
 * thread out afresh.
 */

function readRunRows(row: Element): Element[] {
  const rows = [...(row.parentNode || el("discord-log")).children];
  let head = rows.indexOf(row as never);
  while (head > 0 && (rows[head] as Element).getAttribute("data-read-run") === "member") head -= 1;
  const run = [rows[head] as Element];
  for (let at = head + 1; at < rows.length && (rows[at] as Element).getAttribute("data-read-run") === "member"; at += 1) {
    run.push(rows[at] as Element);
  }
  return run;
}

function applyReadRuns(): void {
  const key = viewKey();
  const forced = foldedOneIds(key);
  // `#480 fold-one-message-key`: messages folded away one by one collapse in any read mode.
  const collapsing = (readModes.mode() === "fold" || forced.size > 0) && !readRunsSuspended();
  if (!collapsing && listState().runRows === 0) return;
  const list = el("discord-log");
  const rows = [...list.children];
  const rootId = collapsing ? openThreadRootId() : null;
  // Nor a row of replies the reader gathered under their message (`#215 reply-coalesce`): they were
  // gathered to be read together, and a line in the stack would break the bridge. Nor a root on Main
  // whose thread holds an unread reply (`#222 unread-replies`): Hide read keeps it, so Fold read
  // does, by the attribute the pass has just set from the same rule.
  const placed = collapsing ? readRunPlan(rows, key, (row: Element) => !isOpenThreadRoot(row, rootId) &&
    !row.hasAttribute("data-coalesce") && !row.hasAttribute("data-unread-replies") &&
    // `#2623` (liaison 1497): nor the row the shared hold keeps in place — the message just
    // finished, staying visible under the jump anchor until the reader moves on.
    row !== (jumpAnchorRow ? jumpAnchorRow() : null) &&
    ((readModes.mode() === "fold" && rowIsRead(row)) || idsOf(row).some((id) => forced.has(id))),
    idsOf, forced) : new Map();
  listState().runRows = placed.size;
  const want = (row: Element) => placed.get(row) || { role: null, count: 0, pinned: 0, unread: 0 };
  const changed = rows.some((row: Element) => {
    const { role, count, pinned, unread } = want(row);
    return (row.getAttribute("data-read-run") || null) !== role ||
      (role === "head" && readRunWords(row) !== foldedRunText(count, unread, runDaysOf(row), pinned));
  });
  renderReadModeControl();
  if (!changed) return;
  const apply = () => {
    for (const row of rows) {
      const { role, count, pinned, unread } = want(row);
      placeInReadRun(row, role, count, pinned, unread);
    }
  };
  // Only where the list is the one on screen: anywhere else there is no reader in it to hold.
  if (deps.screensScreen() === "main" && screens.view() === "discord") preservingScroll(apply);
  else apply();
  // Which row is directly above a reply has changed with what is drawn, and its arrow with it.
  renderReplyLinks();
}

/**
 * The rows of the collapsed run `row` belongs to, its line's row first: in its own list, the channel's
 * or the cards' with threads unpacked under them, where a card ends a block's run (`#407
 * unpack-row-parity`).
 */

function openReadRun(row: Element): void {
  if (!row || !row.hasAttribute("data-read-run")) return;
  const thread = row.getAttribute("data-unpack-thread");
  // `#432 read-mode-unify`. A run of read threads (and Main's read messages) over the cards: kept open by
  // what its cards and rows stand for, and the cards drawn again.
  if (thread === null && row.parentNode === leftEl("side-cards")) {
    const runRows = cardRunRows(row);
    deps.collapseRevealed(runRows);
    readRuns.open(cardRunKey(), runRows.flatMap(cardRunIds));
    cardsDrawn.forget();
    renderSideColumn();
    renderReadModeControl();
    keepSelection();
    return;
  }
  const key = thread === null ? viewKey() : viewKey("thread", thread);
  const runRows = readRunRows(row);
  const ids = runRows.flatMap(idsOf);
  deps.collapseRevealed(runRows);
  readRuns.open(key, ids);
  // Opening a run is also un-folding what was folded into it one by one (`#480 fold-one-message-key`).
  const folded = foldedOnes.get(key);
  if (folded) for (const id of ids) folded.delete(id);
  if (folded && folded.size === 0) foldedOnes.delete(key);
  if (thread !== null) {
    cardsDrawn.forget();
    renderSideColumn();
    renderReadModeControl();
    // The block is new rows: the selection, its Tab stop and its focus go to the run's first row's.
    keepSelection();
    return;
  }
  applyReadRuns();
  renderScrollTools();
  requestVisibleSummaries();
}

/**
 * Peel one edge of the folded run `row` heads: reveal its oldest (`first`) or newest (`last`)
 * `READ_RUN_PEEL_SIZE` messages while the rest stays folded behind its line, whose count drops
 * by what was revealed. Every revealed row starts collapsed, as a whole-line open's do.
 */
function peelReadRun(row: Element, edge: "first" | "last"): void {
  if (!row || !row.hasAttribute("data-read-run")) return;
  const thread = row.getAttribute("data-unpack-thread");
  if (thread === null && row.parentNode === leftEl("side-cards")) {
    const runRows = cardRunRows(row);
    const take = edge === "first" ? runRows.slice(0, READ_RUN_PEEL_SIZE) : runRows.slice(-READ_RUN_PEEL_SIZE);
    if (take.length === 0) return;
    deps.collapseRevealed(take);
    readRuns.peel(cardRunKey(), take.flatMap(cardRunIds));
    cardsDrawn.forget();
    renderSideColumn();
    renderReadModeControl();
    keepSelection();
    return;
  }
  const key = thread === null ? viewKey() : viewKey("thread", thread);
  const runRows = readRunRows(row);
  const ordered = edge === "first" ? runRows : [...runRows].reverse();
  const take: Element[] = [];
  let revealed = 0;
  for (const one of ordered) {
    take.push(one);
    revealed += idsOf(one).length;
    if (revealed >= READ_RUN_PEEL_SIZE) break;
  }
  if (take.length === 0) return;
  const ids = take.flatMap(idsOf);
  deps.collapseRevealed(take);
  readRuns.peel(key, ids);
  const folded = foldedOnes.get(key);
  if (folded) for (const id of ids) folded.delete(id);
  if (folded && folded.size === 0) foldedOnes.delete(key);
  if (thread !== null) {
    cardsDrawn.forget();
    renderSideColumn();
    renderReadModeControl();
    keepSelection();
    return;
  }
  applyReadRuns();
  renderScrollTools();
  requestVisibleSummaries();
}

function openPinnedRun(row: Element): void {
  if (!row || !row.hasAttribute("data-read-run")) return;
  const thread = row.getAttribute("data-unpack-thread");
  if (thread === null && row.parentNode === leftEl("side-cards")) {
    const runRows = cardRunRows(row);
    const ids = runRows.flatMap(cardRunIds).filter((id) => deps.isPinnedId(id));
    if (ids.length === 0) return;
    readRuns.peel(cardRunKey(), ids);
    cardsDrawn.forget();
    renderSideColumn();
    renderReadModeControl();
    keepSelection();
    return;
  }
  const key = thread === null ? viewKey() : viewKey("thread", thread);
  const runRows = readRunRows(row);
  const ids = runRows.flatMap(idsOf).filter((id) => deps.isPinnedId(id));
  if (ids.length === 0) return;
  const revealed = runRows.filter((one) => idsOf(one).some((id) => deps.isPinnedId(id)));
  deps.collapseRevealed(revealed);
  readRuns.peel(key, ids);
  if (thread !== null) {
    cardsDrawn.forget();
    renderSideColumn();
    renderReadModeControl();
    keepSelection();
    return;
  }
  applyReadRuns();
  renderScrollTools();
  requestVisibleSummaries();
}

/**
 * The row now standing in the cards for `row`, a card or a Main row a redraw of the cards took away (an
 * opened run of read threads, `#432 read-mode-unify`): the new one of the same kind and id, or null.
 *
 * @param {Element} row
 * @returns {HTMLElement | null}
 */

function renderReadModeControl() {
  const button = el("todo-filter");
  // `#1399 toggle-labels-active-style`: the label is fixed ("Fold read"); on/off is aria-pressed and the shared active style.
  const label = READ_MODE_LABELS.fold;
  // Two words in two spans, so a desk can stack them; made here when the markup's are absent.
  const words = el("todo-filter-label");
  let verb = childByClass(words, "read-mode-verb");
  if (!verb) {
    verb = document.createElement("span");
    verb.className = "read-mode-verb";
    const noun = document.createElement("span");
    noun.className = "read-mode-noun";
    noun.textContent = " read";
    words.replaceChildren(verb, noun);
  }
  if (verb.textContent !== READ_MODE_VERBS.fold) verb.textContent = READ_MODE_VERBS.fold as string;
  // The mode's own icon, and only it, by `hidden`: an icon is something a test of the dock can ask
  // for by that attribute, as it asks of every other control's.
  for (const icon of [...button.children]) {
    if (!String(icon.getAttribute("class") || "").split(/\s+/).includes("read-mode-icon")) continue;
    const mine = icon.getAttribute("data-mode") === readModes.mode();
    if (icon.hasAttribute("hidden") === mine) icon.toggleAttribute("hidden", !mine);
  }
  // Written only when they change: this runs with every redraw of the controls.
  const mixed = readRuns.mixed() || (readModes.mode() !== "fold" &&
    [...foldedOnes.values()].some((ids) => ids.size > 0));
  const state = mixed ? "mixed" : readModes.mode() === "fold" ? "folded" : "unfolded";
  const said = {
    "data-read-mode": readModes.mode(),
    "data-fold-state": state,
    "aria-pressed": state === "mixed" ? "mixed" : state === "folded" ? "true" : "false",
    "aria-label": label,
    title: mixed ? "Some read runs are open. Tap to fold them all." : READ_MODE_TITLES[readModes.mode()],
  };
  for (const [name, value] of Object.entries(said)) {
    if (button.getAttribute(name) !== value) button.setAttribute(name, value as string);
  }
}

/** Is `row` read, by the one rule both read modes share? Every message it stands for has to be. */

function cycleReadMode() {
  // `#3326`: mixed first becomes fully folded; setReadMode clears opened
  // and peeled runs even when fold is already the mode.
  const mixed = readRuns.mixed() || (readModes.mode() !== "fold" &&
    [...foldedOnes.values()].some((ids) => ids.size > 0));
  setReadMode(mixed ? "fold" : nextReadMode(readModes.mode()));
}

/**
 * Which LOADED messages the reader has archived, as the server reported them.
 *
 * Held here rather than read off the rows because it is the server's answer, not a fact about the
 * DOM: a row is greyed BECAUSE it is in this set, and the set survives the list being rebuilt by a
 * poll. The ordinary channel view dims these; the To do filter never shows them at all, so in that
 * mode this stays empty and nothing consults it.
 *
 * Only ever the ids in the window on screen — see `ops::dismissed_within`. The store holds every
 * dismissal the channel ever had, and sending the lot would grow without bound.
 *
 * A column's own record (`#624 voice-page-modularity`, plan step 15, as `freshOlderPages`): `archived`,
 * the set just described, a fresh empty one for each column.
 *
 * @returns {{archived: Set<string>}}
 */

function rowIsRead(row: Element): boolean {
  const held = rowMessages(row);
  // `#1906 vibe-talk-agent-replies-to-owner-root-not-surfaced`: a Main root whose thread
  // holds unread replies (drawn `data-unread-replies` by `drawThreadChips`) is not read
  // for navigation: Shift+Up/Down, the jump-to-unread chip and the next-unread keys must
  // land on it, as they land on a thread card with unread replies (`data-thread-read`).
  // The root's own messages may all be read — the owner's own are read on arrival
  // (`#1881`) — while the agent's answers in its thread are not.
  // `#3469 system-messages-page`: infrastructure is not read, whatever else
  // it isn't. It carries no read state at all, so "nothing here is still to
  // do" mustn't fold it under Fold read or dim a card holding it; whoever
  // wants the unread side asks `rowIsUnread`, which answers no for it too.
  // A mixed row shouldn't exist (`joinsGroup` keeps the two apart), and if
  // one ever slips through it's unread while ordinary work in it is
  // outstanding and never wholly read, which is the honest pair.
  return held.length > 0 && !row.hasAttribute("data-unread-replies") &&
    held.every((message) => !isSystemMessage(message) && !stillToDo(message));
}

/**
 * Whether `row` still wants the reader: a Main root whose thread holds
 * unread replies (`#1906`), or a message in it still to do. Not the
 * opposite of `rowIsRead` any more (`#3469`) — a system row is neither, so
 * `n`, Shift+arrows, the Unread chip, thread entry and the long-message
 * unread step all ask this, while folding goes on asking after read.
 * Ordinary movement doesn't change: the keys take anything shown with a
 * `data-id`, so a system row stays reachable, selectable and answerable.
 */
function rowIsUnread(row: Element): boolean {
  return row.hasAttribute("data-unread-replies") || rowMessages(row).some((message) => stillToDo(message));
}

/** Is `row` the root of the thread on screen? By identity, never by position: older replies may not be loaded. */

function readRunsSuspended() {
  // `#3506`: Unread only chooses rows too, so Fold read steps aside for it
  // as it does for the words — a read run's line over rows the toggle hid
  // would count messages nobody can open, and the step back owes a search
  // further back while it stands.
  return searchField.open() && (searchField.links() || Boolean(deps.unreadOnly?.()) || authorFilters.chosen() !== "everyone" || searchTyped(searchField.query()));
}

/**
 * Whether Hide read is leaving read messages out of the list now. `#262 search-load-older`: not while a
 * filter chooses rows on a provider with threads, where Hide read steps aside as Fold read does
 * (`readRunsSuspended`) — an old match is read by definition, and a search that walks back under Hide
 * read would draw almost nothing of what it read and say it had searched it. The read mode the reader
 * chose is untouched, and closing the search brings it back. Without threads Hide read is a read of
 * its own (`loadTodo`), and stays in force.
 */


  /**
   * Settle where a reply to an unplaced message goes, before anything is posted, and answer the
   * thread it belongs in or null for the main channel. `#185 reply-new-thread`.
   *
   * From the store when a read has placed the message since Reply was opened; otherwise from one
   * read of All, which carries every message with the thread record its live copy lacked. A message
   * that read does not carry cannot be placed and the reply is not posted at all: guessing the main
   * channel is exactly what turned the answer of 2026-10-04 into a thread of its own.
   *
   * NOR ONE REMOVED UPSTREAM (`noteRemoved`), before the read or while it was out: the reply is not
   * posted, and no read is made for it. `#315 removed-reply-target`. Its bare copy, held until the read
   * behind the removal lands, is not a message placed on the main channel.
   */
  async function placeReplyTarget(entry: { replyTo?: unknown; channel?: string }): Promise<string | null> {
    const stands = capture();
    const stale = (): never => {
      const error = new Error("the credential changed while the request was on the wire") as Error & { credentialStale: true };
      error.name = "AbortError";
      error.credentialStale = true;
      throw error;
    };
    if (!stands()) stale();
    const id = String(entry.replyTo);
    const current = (): boolean => String(deps.selectedChannelId()) === String(entry.channel);
    const refuseRemoved = (): void => {
      if (!current() || !deps.removedUpstream(id)) return;
      const error = new Error("the message you answered was removed from the channel") as Error & { removed?: boolean };
      error.removed = true;
      throw error;
    };
    refuseRemoved();
    const held = current() ? deps.heldMessage(id) : null;
    if (held && !deps.channelStore.current().unplaced.has(id)) return answeredThread(held);
    // Bounded like every other timeline read here (`#3469`): this read
    // owns a placing send until it ends, and an unbounded one left a
    // stopped job holding its entry for as long as the server took.
    // The timeout carries `timedOut`, which the outbox already reads
    // as a transient hold and retries on its own, so nothing here has
    // to word it as an answer about the message.
    const path = `/api/v1/channels/${encodeURIComponent(String(entry.channel))}/timeline?view=flat&limit=${DISCORD_PAGE_LIMIT}` +
      "&reason=reply-place";
    const payload = await readWithin(path, (signal) => timelineReader.readTimeline(path, { signal }));
    // Channel identity alone can't see an unnoticed swap (`#3469`),
    // and this landing folds and saves what it read.
    if (!stands()) stale();
    const messages = payload.messages || [];
    if (current()) {
      const number = deps.sentNumberOf(payload);
      for (const message of messages) {
        if (deps.channelStore.current().unplaced.has(String(message.id))) foldLiveMessage(message, false, false, number);
      }
      deps.saveChannelScope();
    }
    refuseRemoved();
    const found = messages.find((message) => String(message.id) === id);
    if (!found) {
      // `#2843`: a dated answer's copy may not hold it yet, so its absence
      // proves nothing. Nothing is posted either way; only the words differ.
      throw new Error(refreshFailed(payload)
        ? "the channel is still being read, so try again in a moment"
        : "it is not among the channel's newest messages");
    }
    return answeredThread(found);
  }

  return {
    placeReplyTarget,
    jumpAround, foldHitAsIsland, canFoldAsIsland, growAround, viewGaps: () => channelStore.current().views.get(viewKey())?.gaps || [], viewOldestMs, measureBetween, loadCanon, forgetReadState, drawProjection, walkCursorOwed, heldViewRows, drawHeldRows,
    rowsAsDrawn, applyTimelinePage,
    renderCachedTimeline, mutationAwaitsRead, loadTimeline, foldLateTimelinePage,
    loadOlderTimeline, foldLiveMessage, applyLiveMutation, inView, projectView, holdingMessage, foldTimelinePage, foldTimelineDelta,
    loadDiscord, loadOlder, maybeLoadOlder, takeDeferredOlder, takeOlderEvent, olderStepHeld, appendChannelRow, appendToColumns, applyReadRuns, readRunPlan, readRunRows, cycleReadMode, readRunsSuspended, rowIsRead, rowIsUnread, openReadRun, openPinnedRun, peelReadRun, renderReadModeControl, applyNewestPage, channelReadPosition, settleAfterRead, landedReadPosition,
    dispose() { disposed = true; },
  };
}
