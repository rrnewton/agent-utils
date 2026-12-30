// Navigation orchestration over the channel: the phone's back gesture and the browser's Back
// (`#304 back-gesture-in-app`, `#423 back-key-consistency`), Back and Forward through the places
// visited, deep links (`#462 webapp-deep-links`) and in-app message links (`#543
// in-app-message-links`, `#580 open-in-chat-jump`); `#624 voice-page-modularity`, step 17.
//
// WHAT THIS OWNS. Only the legacy orchestration: reading where the reader stands from the page's
// screens, columns and selection, deciding what a Back closes and in what order, showing a visited
// place, keeping the address in step with the place, applying the link the page opened by, and
// jumping to (and back from) a message a link names. The state machines are NOT here: the history
// entries are `core/navigation`'s `BackStack`, the visited places its `Visits`, the opened-by link
// its `DeepLinks`, and the jumps its `LinkJumps`. Those owners are created here from the factories
// the page injects, in the order the legacy script created them, so this file needs no import of
// `core/navigation` (the architecture row for `view/shell` admits only the foundations, the ports
// and `view/dom`): every core shape it speaks of is the structural shape below, satisfied by the
// core owners the page passes in.
//
// EVERY DEPENDENCY IS A THUNK. The legacy script defined these functions over state declared
// after them (`screens` at the screens section, `layoutChoice` near the end of the file) and
// relied on function declarations being hoisted. A factory's destructured functions are `const`s,
// so nothing below may read a dependency's value while `createPageNavigation` itself runs: each
// dep is called only inside a returned function, never at creation. See NOTES.md (TDZ/ordering).

import type { DeepLinkRef, MessageLinkRef } from "../../foundation/index.ts";
import { messageLinkRef } from "../../foundation/index.ts";
import type { ClockPort } from "../../ports/index.ts";
import { nodeWithin } from "../dom/index.ts";
import type { Screens } from "./screens.ts";

/** A place on a channel's main screen (structural twin of `core/navigation`'s `ChannelPlace`). */
export interface NavChannelPlace {
  screen: "main";
  channel: string;
  layout: "one" | "list" | "two";
  view: string | null;
  thread: string | null;
  origin: string | null;
  side: string | null;
}

/** Any place: a channel's, or Settings or Help over the channel place they were opened from. */
export type NavPlace = NavChannelPlace | {
  screen: "settings" | "help";
  channel: string;
  under: NavChannelPlace | null;
  from: string | null;
  entry: string | null;
};

/** The window's history, as far as the entries and the address use it. */
export interface NavHistoryPort {
  readonly state: unknown;
  pushState(state: unknown, title: string, url?: string): void;
  replaceState(state: unknown, title: string, url?: string): void;
  back(): void;
  go(delta: number): void;
  scrollRestoration?: string;
}

/** What a link asks for: its channel, view, thread and message, each null where it says none. */
export interface NavDeepLinkWanted {
  readonly channel: string | null;
  readonly view: string | null;
  readonly thread: string | null;
  readonly message: DeepLinkRef | null;
  /** `#2080`: the raw `m` value where one was present but unreadable by this page, else null. */
  readonly messageRaw?: string | null;
}

/** The history entries' owner, as created by `core/navigation`'s `createBackStack`. */
export interface NavBackStack {
  started(): boolean;
  deferred(): boolean;
  start(): boolean;
  schedule(): void;
  pop(state: unknown): void;
}

/** What creating the history entries asks of this orchestration (its `BackStackDependencies`). */
export interface NavBackStackDependencies {
  readonly clock: ClockPort;
  readonly session: string;
  history(): NavHistoryPort | null;
  index(): number | null;
  mayPush(): boolean;
  levels(): string[];
  close(tag: string): void;
  failed(message: string): void;
  notePlace(): void;
  syncAddress(): void;
  applyLink(): void;
}

/** The visited places' owner, as created by `core/navigation`'s `createVisits`. */
export interface NavVisits {
  note(place: NavPlace | null): void;
  walk(step: number, here: string, showable: (place: NavPlace) => boolean, go: (place: NavPlace) => void): boolean;
  arriving(): boolean;
  position(): { readonly at: number; readonly length: number };
}

/** The opened-by link's owner, as created by `core/navigation`'s `createDeepLinks`. */
export interface NavDeepLinks {
  wanted(): NavDeepLinkWanted | null;
  focus(): DeepLinkRef | null;
  setFocus(ref: DeepLinkRef | null): void;
  written(): string | null;
  noteWritten(address: string): void;
  applied(): boolean;
  markApplied(): void;
  applying(): boolean;
  setApplying(applying: boolean): void;
  epoch(): number;
  noteReaderMove(): void;
  readerMoves(): number;
  readerMoved(): boolean;
  showing(): boolean;
  arrive<T>(run: () => T): T;
  signOut(): void;
}

/** Where the reader was when a jump was taken (structural twin of `core/navigation`'s `LinkSpot`). */
export interface NavLinkSpot {
  readonly place: NavChannelPlace | null;
  readonly column: "main" | "side";
  readonly pinned: boolean;
  readonly anchor: string | null;
  readonly offset: number;
  readonly focus: DeepLinkRef | null;
  /**
   * `#2270 vibe-talk-linked-bubble-follows-back`: the "Linked message" mark as it stood when the
   * jump was taken (null: none, or the reader had put it out), so Back puts it back with the view.
   * Absent where it was not read (an older spot, a test double): Back leaves the mark as it is.
   */
  readonly mark?: { readonly channel: string; readonly id: string } | null;
  readonly call?: boolean;
  readonly docs?: boolean;
  /** `#2884 vibe-talk-scheduled-send-and-drafts-list`: taken from the Drafts list, which Back reopens. */
  readonly drafts?: boolean;
}

/** A jump taken (structural twin of `core/navigation`'s `LinkJump`). */
export interface NavLinkJump {
  readonly spot: NavLinkSpot;
  readonly below: readonly string[];
  landed: string[] | null;
  /** The document this jump opened (`#1082 documents-back-chain`), where it opened one. */
  readonly doc?: string;
}

/** The jumps' owner, as created by `core/navigation`'s `createLinkJumps`. */
export interface NavLinkJumps {
  top(): NavLinkJump | undefined;
  take(jump: NavLinkJump): number;
  undo(): NavLinkJump | undefined;
  holds(jump: NavLinkJump): boolean;
  current(ticket: number): boolean;
  nextTicket(): number;
  returnStarted(): void;
  returnEnded(): void;
  levels(levels: string[]): string[];
  forget(): void;
}

/** A message, as far as a link made from it reads it. */
export interface NavMessage {
  readonly id: unknown;
  readonly channel_id?: unknown;
  readonly thread?: { readonly is_root?: unknown; readonly root_message_id?: unknown } | null;
}

/** Why a timeline read was asked for, as the timeline view accepts it. */
export interface NavReadOptions {
  keepPosition?: boolean;
  quiet?: boolean;
  ownAct?: boolean;
  reason?: string | readonly (string | undefined)[];
  readAs?: string;
}

/** The gathered replies' record, as far as changing channel clears it. */
export interface NavGatherState {
  gathered: unknown;
}

/** The list record, as far as changing channel resets it. */
export interface NavListState {
  rowsGathered: boolean;
  newestId: unknown;
}

/** The older-pages record, as far as changing channel resets it. */
export interface NavOlderPages {
  moreAbove: boolean;
  cursor: unknown;
}

/** The load record, as far as changing channel resets it. */
export interface NavLoadState {
  freshAt: number;
  freshness: string;
}

/** Where each view was left, as `showView` reads and writes it. */
export interface NavViewScroll {
  leave(view: string, place: { top: number; atNewest: boolean }): void;
  enter(view: string): number | null;
}

/** A captured scroll place, as the scroll owner captures and restores it. */
export interface NavScrollMark {
  pinned: boolean;
  anchor: Element | null;
  top: number;
  anchorId?: string | null;
}

/** The read-aloud owner, as far as leaving the channel stops or keeps a read. */
export interface NavReadOwner {
  readonly nowPlaying: { readonly kind?: unknown } | null;
  readonly pendingRead: unknown;
  readingMode: boolean;
  stopReading(): void;
  /**
   * `#3505 reader-exact-resume`: keep a message read's exact place held as the reader walks
   * away from it (false where none stands), and cue a kept one where its message is drawn
   * again. Optional: a page without a reader simply stops, as before.
   */
  shelveReader?(): boolean;
  tryRestoreReader?(): void;
}

/** What the page injects: the core factories, created owners' ports, and every page act, all thunked. */
export interface PageNavigationDependencies<Column, ThreadLike, Pane> {
  // The core owners' factories (the page's prelude names), injected so this package imports no core.
  createBackStack(deps: NavBackStackDependencies): NavBackStack;
  createVisits(): NavVisits;
  createDeepLinks(deps: { search(): string; arriving(): boolean }): NavDeepLinks;
  createLinkJumps(): NavLinkJumps;
  /** What tells one place from another (`core/navigation`'s `visitKey`), injected for the same reason. */
  visitKey(place: NavPlace | null | undefined): string;
  /** The query for a channel place (`core/navigation`'s `deepLinkQuery`), injected for the same reason. */
  deepLinkQuery(place: NavChannelPlace, ref?: DeepLinkRef | null): string;
  readonly clock: ClockPort;
  /** This page load's own name for the entries it makes (`BACK_SESSION`, kept in the legacy script). */
  readonly session: string;
  /** Whether something over the channel is open (`rowMenus.open` etc. are read through `openMenus`). */
  // Page state, read only inside the returned functions.
  screens(): Pick<Screens, "screen" | "beforeSettings" | "helpReturn" | "setHelpReturn" | "view" | "setView">;
  /** The page's root element, where the stylesheet reads which pane is up (`#2283`). Unwired, unmarked. */
  root?(): HTMLElement;
  el(id: string): HTMLElement;
  leftEl(id: string): HTMLElement;
  inSide(): boolean;
  mainColumn(): Column;
  inColumn<T>(column: Column, act: () => T): T;
  sideColumn(): Column;
  sideMode(): string;
  sideThreadId(channel: string): string | null;
  selectedChannelId(): unknown;
  selection(): { view: string; threadId: unknown; origin: string | null };
  layoutColumns(): boolean;
  layoutThreadList(): boolean;
  layoutFit(): boolean;
  listBefore(): { layout: string; channel?: string; view?: string; thread?: string | null };
  sideThreadsHas(channel: string): boolean;
  replyDocked(): boolean;
  // Menus and screens.
  rowMenuOpen(): { root: Node; close(): void; button: { focus(options?: { preventScroll?: boolean }): void } | null } | null;
  promptsOpen(): boolean;
  actionMenuOpen(): boolean;
  closeSpeedPopover(): void;
  setPromptsOpen(open: boolean): void;
  setActionMenuOpen(open: boolean): void;
  closeDismissedPopout(): boolean;
  focusList(pane: Pane): void;
  sidePane(): Pane;
  focusLost(): boolean;
  closeSideThread(): void;
  closeHelp(stands?: () => boolean): void;
  closeSettings(): void;
  closeReply(): void;
  /** Whether a document is open in the Documents view (its back level). */
  documentOpen(): boolean;
  /**
   * How many documents are open in the Documents view's chain
   * (`#1082 documents-back-chain`), where the page wires it: one back level
   * each. Unwired, an open document counts as the one level it always was.
   */
  documentDepth?(): number;
  /**
   * Whether the open document's outline pop-up is open, and its close
   * (`#1038 documents-outline-popup`): its `menu:outline` level. Unwired, the
   * pop-up element itself is read and its button pressed.
   */
  documentOutlineOpen?(): boolean;
  closeDocumentOutline?(): boolean;
  /**
   * Whether the full-screen glossary is up, and its close (`#2233 vibe-talk-glossary-popup`): its
   * `menu:glossary` level, on top of everything, so one Back closes the glossary alone and leaves
   * what is under it (an open Discuss included) as it was. Unwired, there is no glossary.
   */
  glossaryOpen?(): boolean;
  closeGlossary?(): boolean;
  /**
   * `#2884 vibe-talk-scheduled-send-and-drafts-list`: whether the Drafts list is up, its close, and
   * its reopening after a jump taken from it is undone (Back puts the reader back, then the list).
   * Its `menu:drafts` level is a menu's. Unwired, there is no list.
   */
  draftsListOpen?(): boolean;
  closeDraftsList?(): boolean;
  reopenDraftsList?(): void;
  /**
   * Whether the Go to message box is up, and its close (`#2927 goto-message`):
   * its `menu:goto` level, so one Back closes the box alone. Unwired, there
   * is no box.
   */
  gotoOpen?(): boolean;
  closeGoto?(): boolean;
  /**
   * Whether the mode popup is up, and its close (`#3359 vibe-talk-mode-popup`): its
   * `menu:mode` level, so one Back or Escape closes the list alone and changes no mode.
   * Unwired, there is no popup.
   */
  modePopupOpen?(): boolean;
  closeModePopup?(): void;
  /**
   * Whether Transcripts stands over the channel, and its close (`#3359
   * vibe-talk-mode-popup`): a level of its own above the channel's, so one Back
   * leaves Transcripts for the thread or list it opened over, rather than closing
   * that thread underneath while the button still says Transcripts. Unwired,
   * there is no Transcripts view.
   */
  transcriptsOpen?(): boolean;
  closeTranscripts?(): void;
  /**
   * Whether a day is open over the Transcripts index, and its way back there
   * (`#3359`): a level over the view's own, as each open document is, so Back
   * from a day finds the index and the next Back leaves Transcripts.
   */
  transcriptDayOpen?(): boolean;
  closeTranscriptDay?(): void;
  /** Close the open document one step: the previous one, or its list. */
  closeDocument(): void;
  threadListBack(): void;
  /** A waiting reply held through a whole arrival (`#3359` review): the
   * preliminary way back is itself a settled layout, and entering two
   * columns restores the remembered side thread. Every destination on the
   * way nests its hold in this one, so only the arrival asks. */
  holdingPendingReply<T>(act: () => T): T;
  leaveThread(): void;
  showScreen(name: string, stands?: () => boolean): boolean;
  showHelp(entry: string | null): void;
  // Places and views.
  helpEntries(): readonly { id: unknown; open: boolean }[];
  threadListOffered(): boolean;
  threadStillKnown(id: string): boolean;
  threading(): boolean;
  chooseView(which: "main" | "flat" | "threads" | "columns"): void;
  selectSideThread(id: string): void;
  openThreadFromList(id: string): void;
  chooseOneColumn(choice: { view: string; thread: string; summary: ThreadLike | null; origin: string }): void;
  defaultChannelView(): string;
  threadsOfChannel(): readonly ThreadLike[];
  threadIdOf(thread: ThreadLike): unknown;
  // Deep links and jumps.
  token(): string;
  channels(): readonly { id: unknown }[];
  chooseChannel(id: string): void;
  toggleModePopup(): void;
  loadDiscord(options: NavReadOptions): Promise<boolean>;
  readSideColumn(reason: string, since: number): Promise<boolean>;
  captureCredential?(): () => boolean;
  /** The credential state a place act belongs to (`#3469`): it stands for no token and a refused one. */
  captureCredentialAct?(): () => boolean;
  scheduleDiscordPoll(): void;
  putDockedReplyAway(): void;
  gatherState(): NavGatherState;
  listState(): NavListState;
  dropReplyArrowTap(): void;
  applyChannelProvider(): void;
  rememberActiveChannel(chosen?: boolean): void;
  rememberChannelDraft(): void;
  openChannelView(): void;
  forgetThreadPresence(): void;
  timelineRows(): { messages: unknown[]; threads: unknown[] };
  clearChannelContexts(): void;
  restoreThreadHues(channel: unknown): void;
  seedServerThreadHues(channel: unknown): unknown;
  restoreChannelComposer(): void;
  olderPages(): NavOlderPages;
  payReadCursor(): void;
  renderOlderControl(): void;
  loadState(): NavLoadState;
  hydrateChannelScope(): boolean;
  renderChannelFreshness(): void;
  saveUiState(): void;
  pinsOnly(): boolean;
  ensurePins(): void;
  renderChannelRows(): void;
  resetSideColumn(reopen?: boolean): void;
  renderColumns(): void;
  startChannelStream(channel: unknown): void;
  viewScroll(): NavViewScroll;
  atBottom(area: HTMLElement): boolean;
  viewMark(name: string): NavScrollMark | undefined;
  setViewMark(name: string, mark: NavScrollMark): void;
  holdChannelPlace(): void;
  placePostCard(): void;
  syncDocumentsSelector(): void;
  /** Point the bar's one channel selector at the view now up (`#3417`). */
  syncDocumentsChannelPicker?(view: string): void;
  syncDiscussView(): void;
  forgetJumpNewest(name: string): void;
  dismissStatus(): void;
  readAloudOwner(): NavReadOwner;
  renderCallControls(): void;
  renderControlBar(): void;
  renderChannelNavigation(): void;
  placeChipsOverComposer(): void;
  viewKey(): string;
  viewsHas(key: string): boolean;
  /** The notice a view's cover carries (`#3469`): a hidden thread's answer names itself there. Optional for doubles. */
  viewNotice?(key: string): string;
  readsBusy(): boolean;
  readsStarted(): number;
  seekMessage(target: string, land: () => unknown, elsewhere: () => unknown): Promise<void>;
  rowHolding(id: string): Element | null;
  answeredElsewhere(target: string): boolean;
  providerNameOf(channel: string): string;
  providerName(): string;
  threadOf(message: NavMessage): string | null;
  setStatus(text: string): void;
  showError(message: string, options?: { readonly stay?: boolean; readonly actionLabel?: string; readonly onAction?: () => unknown }): void;
  /** `#2080`: take the persistent link-failure notice away after a retry lands. */
  clearError?(): void;
  /** `#2080`: read one older page, for a link retry that loads further back. */
  loadOlder?(): unknown;
  /** `#2080`: reload the page, for a link this page's code cannot read. */
  reloadPage?(): void;
  guardQuietly<A extends unknown[], R>(run: (...args: A) => R): (...args: A) => Promise<Awaited<R>>;
  settleFocus(): void;
  /** `#2815`: put the floating quick reply away, its words kept as its draft, as a jump's return does. */
  closeQuickReply(): void;
  replyOnScreen(): boolean;
  // Linked mark (owned by `view/channel`'s `createLinkedMark`, still created in the legacy script).
  setLinkedMark(channel: string, id: string): void;
  /** `#2270`: the linked mark now (null: none). Optional for doubles. */
  linkedMark?(): { channel: string; id: string } | null;
  /** `#2270`: put the linked mark out, as Back restoring a spot that had none does (not the reader's dismissal). Optional for doubles. */
  putOutLinkedMark?(): void;
  cardsCycle(): boolean;
  /** Whether the right column stands with its cards up, beside Main or on its own (`#3359`). */
  sideCardsUp(): boolean;
  /** Whether the reader can see the channel in the column being worked on (`#3359`). */
  channelInSight(): boolean;
  rowShown(row: HTMLElement): boolean;
  visibleList(): HTMLElement;
  rowOnScreen(row: HTMLElement): boolean;
  openReadRun(row: HTMLElement): void;
  setSearchOpen(open: boolean): void;
  finishPackSlide(): void;
  headOfList(area: HTMLElement, row: HTMLElement): number;
  /** Put a scroller at a measured position, through the scroll owner (`#1251 scroll-single-owner`). */
  toPosition(area: HTMLElement, top: number): void;
  renderScrollTools(): void;
  revealRow(row: HTMLElement, center: boolean): void;
  /**
   * The one target landing (`#2617`, view/channel `createTargetLanding`): places the row and
   * arms its stay-put hold. Optional where a host does not wire it; the placement alone then.
   */
  landOnTarget?(row: HTMLElement, id: string, place: (row: HTMLElement) => void): boolean;
  /**
   * Back undid the jump that made the landing in the column being worked on
   * (`#2261 vibe-talk-summary-link-back-race`): end that landing — its flash and
   * its per-frame re-assert — and let go of the jump's anchor (`#1224`) on the
   * row the reader is leaving. Optional where a host wires neither.
   */
  leaveLanding?(): void;
  /**
   * `#1959 vibe-talk-reader-one-click-jump`. Whether the read-aloud reader
   * is active (playing or pending) at the tap. Unwired, no jump starts a read.
   */
  readerActive?(): boolean;
  /** `#1959`. Start reading message `id` from its start, restarting it where it is the one already reading. */
  startReadingMessage?(id: string): unknown;
  /** `#1959`. The tap-to-reading-start timing line for a read jump. */
  noteReadJump?(info: { id: string; ms: number }): void;
  /** `#1959`. A millisecond clock for the read-jump timing; `Date.now` unwired. */
  nowMs?(): number;
  idsOf(row: HTMLElement): string[];
  // In-app links.
  inAppLinksOn(): boolean;
  /** Open the document `key` in the in-app reader (a marked document link). */
  openDocument(key: string): void;
  channelLabel(channel: string): string;
  renderedText(node: Element): string;
  inThisColumn<T>(act: (event: T) => void): (event: T) => void;
  captureScroll(): NavScrollMark;
  listPlaceTop(area: HTMLElement): number;
  sideShowing(): boolean;
  restoreScroll(place: NavScrollMark): void;
  scrollToNewest(): void;
  bumpReplyJump(): void;
  settleUiState(): void;
  viewRestored(): boolean;
  stopDiscordPolling(): void;
  storedOpenInView(): "flat" | "main";
  writeClipboardText(text: string): Promise<boolean>;
  copiedRefusedText(): string;
  pullWaitMs(): number;
  delay(ms: number): Promise<void>;
  userActivation(): { hasBeenActive: boolean } | null;
  layoutRestoring(): boolean;
  locationSearch(): string;
  locationOrigin(): string;
  locationPathname(): string;
  navigationIndex(): number | null;
  historyPort(): NavHistoryPort | null;
}

/** The orchestration's commands and questions, under the legacy script's own names. */
export interface PageNavigation {
  readonly backStack: NavBackStack;
  readonly visits: NavVisits;
  readonly deepLinks: NavDeepLinks;
  readonly linkJumps: NavLinkJumps;
  backHistory(): NavHistoryPort | null;
  historyIndex(): number | null;
  mayPushHistory(): boolean;
  openMenus(): string[];
  closeOpenMenu(name: string): boolean;
  backLevels(): string[];
  screenLevelsNow(): string[];
  closeSideByX(): void;
  closeBackLevel(tag: string): void;
  scheduleBackSync(): void;
  onBackPop(event: { state: unknown } | null): void;
  startBackStack(): void;
  channelPlace(): NavChannelPlace | null;
  currentPlace(): NavPlace | null;
  notePlace(): void;
  channelPlaceShowable(place: NavChannelPlace | null): boolean;
  placeShowable(place: NavPlace): boolean;
  showChannelPlace(place: NavChannelPlace): void;
  showPlace(place: NavPlace): void;
  placeFromKeyboard(step: number): boolean;
  noteDeepLinkReaderMove(): void;
  deepLinkReaderMoved(): boolean;
  deepLinkRefOf(message: NavMessage): DeepLinkRef;
  deepLinkFromAddress(): NavDeepLinkWanted | null;
  deepLinkFor(ref: DeepLinkRef): string;
  syncDeepLinkAddress(): void;
  linkedRowShown(row: HTMLElement): boolean;
  landOnDeepLink(id: string, center?: boolean, linked?: boolean): boolean;
  waitForDeepLink(ready: () => boolean): Promise<boolean>;
  applyDeepLink(): Promise<void>;
  copyDeepLink(message: NavMessage): Promise<boolean>;
  keepsInApp(ref: MessageLinkRef | null): boolean;
  messageLinkLabel(ref: MessageLinkRef): string;
  wireMessageLinks(box: Element): void;
  onMessageLinkTap(ref: MessageLinkRef, event: {
    ctrlKey?: boolean; metaKey?: boolean; shiftKey?: boolean; altKey?: boolean; button?: number;
    preventDefault?: () => void; stopPropagation?: () => void;
  } | null, shortKind?: string | null, from?: Element | null): void;
  linkJumpSpot(): NavLinkSpot;
  withLinkJumps(levels: string[]): string[];
  arriveOnChannel(channel: string): void;
  arriveAtPlace(place: NavChannelPlace): void;
  jumpToDocumentLink(key: string, from?: Element | null): void;
  documentBack(): void;
  /**
   * Jump to a linked message; resolves whether the jump still stands when it settles. `opts` turns
   * off a link tap's side effects for a jump that is not a link tap (`#2815`'s Draft jump): no read
   * start, no Linked mark or linked status. The address still follows the reader.
   */
  jumpToMessageLink(ref: MessageLinkRef, from?: Element | null, opts?: { readStart?: boolean; linked?: boolean; drafts?: boolean }): Promise<boolean>;
  /**
   * `#2815 vibe-talk-draft-jump-pushes-back`: jump to a message a list on screen already draws,
   * landing it where it is in the column worked on, with its own jump level (`#2273`), and with
   * none of a link tap's side effects (no Linked mark, no linked status, no read start). Resolves
   * whether the jump still stands when it settles.
   */
  jumpToDrawnMessage(ref: MessageLinkRef, opts?: { drafts?: boolean }): Promise<boolean>;
  /**
   * `#2815`: jump into a thread as a `:thread:` link does (its side thread in two columns, its
   * thread view in one), with none of a link tap's side effects. Resolves whether the jump stands.
   * `opts.drafts` (`#2884`): taken from the Drafts list, so the jump's Back reopens it.
   */
  jumpToThread(channel: string, thread: string, opts?: { drafts?: boolean }): Promise<boolean>;
  /**
   * `#2884 vibe-talk-scheduled-send-and-drafts-list`: jump to another channel as its channel link
   * does (no message, no thread), with none of a link tap's side effects; false for the channel on
   * screen (a place jump there is `#2819`'s). Resolves whether the jump stands.
   */
  jumpToChannel(channel: string, opts?: { drafts?: boolean }): Promise<boolean>;
  /** `#2080 vibe-talk-summary-link-stays-in-view`: jump without leaving the view on screen
   * where that view can show the message (a summary's citation tap). */
  jumpToMessageInPlace(ref: MessageLinkRef): Promise<void>;
  /** `#2080`: jump landing in `view` (a Discuss return-to-bound tap). */
  jumpToMessageInView(ref: MessageLinkRef, view: "flat" | "main"): Promise<void>;
  jumpToSentMessage(ref: MessageLinkRef): Promise<void>;
  /** `#2863 vibe-talk-message-pop-out`: a link tapped in a popped-out message's window, landed
   * here with the `#2080` stay rule; the channel's view comes up first from another view. */
  jumpFromPopout(ref: MessageLinkRef, shortKind?: string | null): Promise<void>;
  /** `#2080`: a link whose mark this page cannot read: say so persistently, with Reload. */
  showStaleLinkFailure(): void;
  /**
   * `#2927 goto-message`: jump to what a typed reference names — a short
   * reference's jump for `shortKind` "thread"/"email", a message link's
   * otherwise — from the channel's view, the call's, or Documents, as one
   * Back level.
   */
  jumpToGotoRef(shortKind: "thread" | "email" | null, ref: MessageLinkRef, opts?: { drafts?: boolean }): Promise<void>;
  returnFromLinkJump(): void;
  putBackOnSpot(spot: NavLinkSpot): boolean;
  pressViewSwitch(): void;
  readEnteredChannel(keepPosition: boolean): Promise<void>;
  changeSelectedChannel(): Promise<void>;
  showView(name: string): void;
}

/** How long opening from a link waits for sign-in and a first read, in `pullWaitMs` waits. */
const DEEP_LINK_WAITS = 600;

/**
 * `#1959 vibe-talk-reader-one-click-jump`. The owner's invariant as one
 * decision: a message link tapped while the reader is active starts reading
 * that message once the jump has landed it; every other tap keeps the old
 * behaviour exactly. Pure, so the page tests drive every case directly.
 */
export function shouldStartReadingAfterJump(input: {
  readerActive: boolean;
  messageId: string | null;
  landed: boolean;
  current: boolean;
}): boolean {
  return input.readerActive && input.messageId !== null && input.messageId !== "" &&
    input.landed && input.current;
}

/** The orchestration, with nothing created yet: the owners below are made in the legacy order. */
export function createPageNavigation<Column, ThreadLike, Pane>(deps: PageNavigationDependencies<Column, ThreadLike, Pane>): PageNavigation {
  const el = deps.el;

  // --- the phone's back gesture, and the browser's Back (`#304`) --------------------------------
  // The long rationale (what opens over the channel, THE HISTORY MIRRORS WHAT IS OPEN, THE GESTURE
  // CLOSES WHAT THE BUTTON CLOSES, a reload standing on the earlier load's entries, a menu being an
  // entry too) stays with the legacy script's section head, which this factory replaces; it is the
  // design record for the deps below and for `core/navigation`'s `BackStack`, whose header carries
  // the same account from the owner's side.

  // The page's own history entries: one owner in `core/navigation` (`createBackStack`). What is open
  // (`backLevels`) and how each level closes (`closeBackLevel`) are this factory's, below.
  const backStack: NavBackStack = deps.createBackStack({
    clock: deps.clock,
    session: deps.session,
    history: () => backHistory(),
    index: () => historyIndex(),
    mayPush: () => mayPushHistory(),
    levels: () => backLevels(),
    close: (tag) => closeBackLevel(tag),
    failed: (message) => deps.showError(message),
    notePlace: () => notePlace(),
    syncAddress: () => syncDeepLinkAddress(),
    applyLink: () => deps.guardQuietly(applyDeepLink)(),
  });

  /** The window's history, where it can be written; null in a host without one. */
  function backHistory(): NavHistoryPort | null {
    return deps.historyPort();
  }

  /**
   * Where the browser is in the tab's history, by the Navigation API where it has one; null elsewhere.
   * Counted from the first of the run of this origin's entries the browser is in, so in an installed app,
   * whose window starts at the app, it is how many entries of the app's own there are under this one.
   */
  function historyIndex(): number | null {
    return deps.navigationIndex();
  }

  /** Whether the page may push an entry now: not before the reader has ever touched it, where the browser says. */
  function mayPushHistory(): boolean {
    const activation = deps.userActivation();
    return !activation || activation.hasBeenActive !== false;
  }

  /** The menus open now, as levels, in the order Escape closes them. */
  function openMenus(): string[] {
    const open: string[] = [];
    if (deps.rowMenuOpen()) open.push("menu:row");
    if (!el("speed-popover").hidden) open.push("menu:pace");
    if (deps.promptsOpen()) open.push("menu:prompts");
    if (deps.actionMenuOpen()) open.push("menu:actions");
    // `#348 settings-dynamic-lists`. The pop-out over Recently dismissed, on Settings.
    if (!el("dismissed-send-popout").hidden) open.push("menu:dismissed");
    // `#1038 documents-outline-popup`. The outline; unwired, its toggle's expanded word tells it.
    const outlineToggle = el("doc-outline-open");
    if (deps.documentOutlineOpen
      ? deps.documentOutlineOpen()
      : typeof outlineToggle.getAttribute === "function" && outlineToggle.getAttribute("aria-expanded") === "true") {
      open.push("menu:outline");
    }
    // `#2233 vibe-talk-glossary-popup`. The full-screen glossary covers everything, so it is the top.
    if (deps.glossaryOpen?.()) open.push("menu:glossary");
    // `#2884 vibe-talk-scheduled-send-and-drafts-list`. The Drafts list, over all of it.
    if (deps.draftsListOpen?.()) open.push("menu:drafts");
    // `#2927 goto-message`. The Go to message box covers what it opened over.
    if (deps.gotoOpen?.()) open.push("menu:goto");
    // `#3359 vibe-talk-mode-popup`. The mode list, over the bar it opened from.
    if (deps.modePopupOpen?.()) open.push("menu:mode");
    return open;
  }

  /**
   * Close menu `name` as Escape closes it, and say whether it was open. The ⋯ menu gives the focus back
   * to the ⋯ that opened it when the focus was inside it — an item just hidden is a focus on nothing —
   * and the pace popover and the prompts tray give it to their buttons.
   */
  function closeOpenMenu(name: string): boolean {
    const rowMenu = deps.rowMenuOpen();
    if (name === "menu:row" && rowMenu) {
      const { root, close, button } = rowMenu;
      const inside = nodeWithin(root, document.activeElement);
      close();
      if (inside && button && typeof button.focus === "function") button.focus({ preventScroll: true });
      return true;
    }
    if (name === "menu:pace" && !el("speed-popover").hidden) {
      deps.closeSpeedPopover();
      el("read-speed").focus();
      return true;
    }
    if (name === "menu:prompts" && deps.promptsOpen()) {
      deps.setPromptsOpen(false);
      el("prompts-open").focus();
      return true;
    }
    if (name === "menu:actions" && deps.actionMenuOpen()) {
      deps.setActionMenuOpen(false);
      el("action-menu-open").focus();
      return true;
    }
    if (name === "menu:dismissed" && !el("dismissed-send-popout").hidden) return deps.closeDismissedPopout();
    if (name === "menu:glossary") return deps.glossaryOpen?.() ? Boolean(deps.closeGlossary?.()) : false;
    if (name === "menu:drafts") return deps.draftsListOpen?.() ? Boolean(deps.closeDraftsList?.()) : false;
    if (name === "menu:goto") return deps.gotoOpen?.() ? Boolean(deps.closeGoto?.()) : false;
    if (name === "menu:mode" && deps.modePopupOpen?.()) {
      deps.closeModePopup?.();
      el("view-switch").focus({ preventScroll: true });
      return true;
    }
    if (name === "menu:outline") {
      if (deps.closeDocumentOutline) return deps.closeDocumentOutline();
      const toggle = el("doc-outline-open");
      if (typeof toggle.getAttribute === "function" && toggle.getAttribute("aria-expanded") === "true" &&
        typeof toggle.click === "function") {
        toggle.click();
        if (typeof toggle.focus === "function") toggle.focus({ preventScroll: true });
        return true;
      }
    }
    return false;
  }

  /**
   * What a Back would close now, the first-opened first: the levels the page keeps an entry for. Read
   * in the left column, the one worked on outside `inColumn`.
   */
  function backLevels(): string[] {
    // `#543 in-app-message-links`. A jump by a link is a level over what was open when it was taken.
    return withLinkJumps(screenLevelsNow());
  }

  /**
   * What is open now, as levels, the first-opened first, without the jumps taken by links. Read in the
   * left column, the one worked on outside `inColumn`.
   */
  function screenLevelsNow(): string[] {
    if (deps.inSide()) return deps.inColumn(deps.mainColumn(), screenLevelsNow);
    const levels = screenLevels(deps.screens().screen());
    // On top of everything, in every browser: see "A MENU IS AN ENTRY TOO" in the section head.
    levels.push(...openMenus());
    return levels;
  }

  /**
   * The levels of screen `name`, with those of the screen it covers under it: Settings over the screen
   * it was opened from, Help over Settings or over where "?" was pressed (`helpReturn`). The sign-in
   * screen is the bottom of everything, with none.
   */
  function screenLevels(name: string, depth = 0): string[] {
    if (depth > 2) return [];
    if (name === "main") return channelLevels();
    if (name === "settings") return [...screenLevels(deps.screens().beforeSettings(), depth + 1), "settings"];
    if (name === "help") return [...screenLevels(deps.screens().helpReturn(), depth + 1), "help"];
    return [];
  }

  /**
   * What is open over the channel's own view: the right column's thread in two columns; the thread list,
   * over what Esc on it goes back to; a thread in one column, over the thread list it was opened from;
   * a reply open in a list, and Transcripts over all of it (`#3359`). Nothing on the
   * call's view, which waits in front of them.
   */
  function channelLevels(): string[] {
    // Each document open in the Documents view's chain is a level of its own
    // (`#1082 documents-back-chain`): the view owns the chain, this only asks
    // its depth, and each level's close is the view's one step back. Menus
    // still go on top of them all, in `screenLevelsNow`.
    if (deps.screens().view() === "docs") {
      const wired = deps.documentDepth ? deps.documentDepth() : -1;
      const depth = Number.isFinite(wired) && wired >= 0 ? Math.floor(wired) : deps.documentOpen() ? 1 : 0;
      const count = depth > 0 ? depth : deps.documentOpen() ? 1 : 0;
      return Array.from({ length: count }, () => "document");
    }
    if (deps.screens().view() !== "discord") return [];
    const levels: string[] = [];
    if (deps.layoutColumns()) {
      if (deps.sideMode() === "thread") levels.push("side");
    } else if (deps.layoutThreadList()) {
      levels.push(...underThreadList(), "list");
    } else if (deps.selection().view === "thread") {
      if (deps.selection().origin === "list" && deps.threadListOffered()) levels.push(...underThreadList(), "list");
      levels.push("thread");
    }
    if (deps.replyDocked()) levels.push("reply");
    // `#3359`: the view the reader is looking at is the top level, whatever channel
    // place stands under it, and a day open over its index is one level more.
    // Menus still go above them, in `screenLevelsNow`.
    if (deps.transcriptsOpen?.()) {
      levels.push("transcripts");
      if (deps.transcriptDayOpen?.()) levels.push("transcript-day");
    }
    return levels;
  }

  /**
   * What Esc on the thread list goes back to, where that is itself something a Back closes: a thread in
   * one column, or two columns with a thread on the right (`threadListBack`). So the list chosen over a
   * thread is one entry more, and its Back finds the thread's entry still there.
   */
  function underThreadList(): string[] {
    const channel = String(deps.selectedChannelId() || "");
    const before = deps.listBefore();
    if (before.layout === "two") return deps.layoutFit() && deps.sideThreadsHas(channel) ? ["side"] : [];
    const thread = before.layout === "one" && before.channel === channel && before.view === "thread";
    return thread && before.thread ? ["thread"] : [];
  }

  /** The X of the right column: its thread goes and the cards come back, the keys going to them if they had none. */
  function closeSideByX(): void {
    deps.closeSideThread();
    // The X has gone with the thread: the keys go to the cards.
    if (document.activeElement === el("side-close") || deps.focusLost()) deps.focusList(deps.sidePane());
  }

  /** Close level `tag` as its own Back, X or Escape closes it. */
  function closeBackLevel(tag: string): void {
    if (tag.startsWith("menu:")) closeOpenMenu(tag);
    else if (tag === "help") deps.closeHelp();
    else if (tag === "settings") deps.closeSettings();
    else if (tag === "reply") deps.closeReply();
    else if (tag === "side") closeSideByX();
    else if (tag === "list") deps.threadListBack();
    else if (tag === "thread") deps.leaveThread();
    else if (tag === "document") deps.closeDocument();
    else if (tag === "transcript-day") {
      deps.closeTranscriptDay?.();
      deps.settleFocus();
    }
    else if (tag === "transcripts") {
      deps.closeTranscripts?.();
      deps.settleFocus();
    }
    else if (tag === "jump") returnFromLinkJump();
  }

  /**
   * The reader's own Back button (`#1082 documents-back-chain`): the same pop
   * the gesture takes — the top level, whatever it is (a menu first, then a
   * document step, then the jump that opened the chain from a channel). With
   * nothing open over the document, its close is the fallback.
   */
  function documentBack(): void {
    const levels = backLevels();
    if (levels.length === 0) {
      deps.closeDocument();
      return;
    }
    closeBackLevel(levels[levels.length - 1] as string);
    scheduleBackSync();
  }

  /** Put the history in step with what is open, at the end of the task that changed it (`BackStack.schedule`). */
  function scheduleBackSync(): void {
    backStack.schedule();
  }

  /**
   * The browser went back (or forward) to another entry: close one thing for each entry it went back
   * through, as the Back of each thing closed would (`BackStack.pop`).
   */
  function onBackPop(event: { state: unknown } | null): void {
    backStack.pop(event ? event.state : null);
  }

  /**
   * Keep the history in step from here on. The page takes the entry it opened on for its own: at the
   * depth an earlier load gave it, standing on that load's entries under it, never more than the browser
   * says there are entries of the page's own under it; or, holding anything else, as its base. The browser
   * is told not to move the document on a Back, the lists keeping their own places (`#280
   * scroll-stability`); and an entry put off until the reader's first touch is pushed then.
   *
   * ORDERING: the legacy script calls this LAST, with every part of the page defined. Keep that call
   * last in `voice.js`; do not fold it into this factory's creation. The `popstate` listener
   * registered here is the destructured `onBackPop` itself, the same function object the legacy
   * script's callers name (see NOTES.md for the test control that matched its registration text).
   */
  function startBackStack(): void {
    if (backStack.start()) {
      window.addEventListener("popstate", onBackPop);
    }
    const touched = (): void => {
      if (backStack.deferred()) scheduleBackSync();
    };
    for (const type of ["pointerup", "keydown", "click"]) document.addEventListener(type, touched, true);
    scheduleBackSync();
  }

  // --- Back and Forward through the places visited (`#423`) --------------------------------------
  // THE RULE, THE SPECIAL CASES and WHAT STAYS are told in the legacy script's section head and in
  // `core/navigation`'s `Visits` header; only the page-reading half is here.

  // The places visited on this channel: one owner in `core/navigation` (`createVisits`).
  const visits: NavVisits = deps.createVisits();

  /** The place on the channel now, read in the left column, whose state is the page's; null on the call's view. */
  function channelPlace(): NavChannelPlace | null {
    if (deps.inSide()) return deps.inColumn(deps.mainColumn(), channelPlace);
    if (deps.screens().view() !== "discord") return null;
    const channel = String(deps.selectedChannelId() || "");
    if (!channel) return null;
    const place: NavChannelPlace = { screen: "main", channel, layout: "one", view: null, thread: null, origin: null, side: null };
    if (deps.layoutColumns()) {
      place.layout = "two";
      const side = deps.sideMode() === "thread" ? deps.sideThreadId(channel) : null;
      place.side = side ? String(side) : null;
    } else if (deps.layoutThreadList()) {
      place.layout = "list";
    } else {
      place.view = deps.selection().view;
      if (deps.selection().view === "thread") {
        place.thread = deps.selection().threadId ? String(deps.selection().threadId) : null;
        place.origin = deps.selection().origin || null;
      }
    }
    return place;
  }

  /** The place the reader is at now: the channel's, or Settings or Help over the screen they were opened from. */
  function currentPlace(): NavPlace | null {
    if (deps.screens().screen() === "main") return channelPlace();
    if (deps.screens().screen() !== "settings" && deps.screens().screen() !== "help") return null;
    const under = deps.screens().beforeSettings() === "main" ? channelPlace() : null;
    const open = deps.screens().screen() === "help" ? deps.helpEntries().find((entry) => entry.open) : null;
    return {
      screen: deps.screens().screen() as "settings" | "help", channel: String(deps.selectedChannelId() || ""), under,
      from: deps.screens().screen() === "help" ? deps.screens().helpReturn() : null,
      entry: open ? String(open.id).replace(/^help-/, "") : null,
    };
  }

  /** Note the place the reader is at, as the one after the place they were at, unless it is that place. */
  function notePlace(): void {
    visits.note(currentPlace());
  }

  /** Whether channel place `place` can be shown now. */
  function channelPlaceShowable(place: NavChannelPlace | null): boolean {
    if (!place) return true;
    if (place.channel !== String(deps.selectedChannelId() || "")) return false;
    if (place.layout === "two") return deps.layoutFit() && deps.threadListOffered() && (!place.side || deps.threadStillKnown(place.side));
    if (place.layout === "list") return deps.threadListOffered();
    if (place.view === "thread") return place.thread !== null && deps.threadStillKnown(place.thread);
    return place.view === "main" || deps.threading();
  }

  /** Whether `place` can be shown now: its channel the one chosen, and what it shows still there. */
  function placeShowable(place: NavPlace): boolean {
    if (place.screen === "main") return channelPlaceShowable(place);
    return place.channel === String(deps.selectedChannelId() || "") && channelPlaceShowable(place.under);
  }

  /**
   * Put the channel on place `place`, by the close Esc uses where `place` is what is under what is open
   * (see THE SPECIAL CASES), and by the views' own choosing for whatever is left to change.
   */
  function showChannelPlace(place: NavChannelPlace): void {
    if (deps.inSide()) {
      deps.inColumn(deps.mainColumn(), () => showChannelPlace(place));
      return;
    }
    // Arriving, not choosing: Back and Forward, and a link being applied. `#462 webapp-deep-links`.
    deepLinks.arrive(() => showChannelPlaceWithin(place));
  }

  /** `showChannelPlace`, with `#462 webapp-deep-links`'s arriving-not-choosing already noted. */
  function showChannelPlaceWithin(place: NavChannelPlace): void {
    if (deps.screens().screen() !== "main" || deps.screens().view() !== "discord") return;
    // One capture for the arrival (`#3469`), taken before the reply
    // hold. The preliminary step below — `leaveThread`,
    // `threadListBack`, closing the side column — reads and can
    // forget, and choosing a view or selecting a side thread behind
    // it captures afresh, which after a forget validates the
    // replacement for the old place.
    const stands = deps.captureCredential?.() ?? (() => true);
    if (!stands()) return;
    // Held before the preliminary way back, which is itself a settled
    // layout (`#3359` review): Back or Forward from the list first went
    // to whatever Escape would show, where clearing Pinned docked a
    // waiting reply in Main or All, and only then opened the thread or
    // the columns that put that docked reply down. The count is what
    // makes the whole arrival one destination: the way back, two
    // columns and the remembered side thread they restore each nest a
    // hold here and release it without asking, so a thread-only reply
    // in that remembered thread isn't docked there for another thread
    // or the cards to put away. The scope's finally asks whatever
    // happened, an arrival landing on its preliminary step included,
    // while Main, All and the list chosen outright have already put
    // the reply down.
    deps.holdingPendingReply(() => {
      const now = channelPlace();
      if (now && now.layout === "one" && now.view === "thread" && now.origin === "list" && place.layout === "list") deps.leaveThread();
      else if (now && now.layout === "list" && place.layout !== "list") deps.threadListBack();
      else if (now && now.layout === "two" && now.side && place.layout === "two" && !place.side) closeSideByX();
      // The hold's `finally` still asks about the reply, which is
      // fine: the forget cleared it, so there's nothing to dock.
      if (!stands()) return;
      if (deps.visitKey(channelPlace()) === deps.visitKey(place)) return;
      if (place.layout === "list") {
        deps.chooseView("threads");
      } else if (place.layout === "two") {
        if (!deps.layoutColumns()) deps.chooseView("columns");
        // Laying the columns out reads too, so the side thread behind
        // it gets the same ask the preliminary step did.
        if (!stands()) return;
        const shown = deps.sideMode() === "thread" ? deps.sideThreadId(place.channel) : null;
        if (place.side && (!shown || String(shown) !== place.side)) deps.selectSideThread(place.side);
        else if (!place.side && deps.sideMode() === "thread") closeSideByX();
      } else if (place.view === "thread") {
        const id = String(place.thread);
        if (place.origin === "list" && deps.threadListOffered()) deps.openThreadFromList(id);
        else {
          const summary = deps.threadsOfChannel().find((held) => String(deps.threadIdOf(held)) === id) || null;
          deps.chooseOneColumn({ view: "thread", thread: id, summary, origin: place.origin || deps.defaultChannelView() });
        }
      } else {
        deps.chooseView(place.view as "main" | "flat");
      }
    });
  }

  /**
   * Go to place `place`: off the screens over the channel, the channel on the place under, and on
   * to its screen.
   *
   * One act capture covers the screens in this act (`#3469
   * system-messages-page`). The channel arrival captured and asked on
   * its own, but its refusal didn't stop the screen behind it: a swap
   * in another tab and then Back to a Settings place had the arrival
   * notice the swap, run the whole forget and return, after which
   * showing Settings pointed it at the reading channel and refreshed
   * its routes, each capturing fresh and finding the replacement
   * simply standing there. Help reached from Settings took the same
   * door. An act capture isn't a request capture, though, and the
   * first version of this guard used one: no token and a refused
   * token answered null exactly as a noticed replacement did, so
   * Back and Forward between Settings and Help stopped working in
   * precisely the states with no credential to protect, and the
   * visits index had already moved when the act refused, which let
   * `notePlace` overwrite the place landed on. Only a state that
   * moves stops this act now. Ordinary signed-out and refused
   * navigation shows its screens, the refreshes inside stand down on
   * their own request captures, and the channel arrival keeps its
   * request capture, since moving the channel is the half that reads.
   * The capture travels into Help's close and into Settings, whose
   * own asks between its helpers are what end the sequence there; the
   * asks here cover the screens and the channel around them.
   */
  function showPlace(place: NavPlace): void {
    const stands = deps.captureCredentialAct?.() ?? (() => true);
    if (!stands()) return;
    if (deps.screens().screen() === "help" && deps.visitKey(place) !== deps.visitKey(currentPlace())) deps.closeHelp(stands);
    if (!stands()) return;
    const under = place.screen === "main" ? place : place.under;
    if (deps.screens().screen() === "settings" && (place.screen === "main" || (place.screen === "help" && place.from !== "settings"))) {
      deps.closeSettings();
    }
    if (!stands()) return;
    if (deps.screens().screen() === "main" && under) showChannelPlace(under);
    if (!stands()) return;
    if (place.screen === "settings" && deps.screens().screen() !== "settings") deps.showScreen("settings", stands);
    if (!stands()) return;
    if (place.screen === "help" && deps.screens().screen() !== "help") {
      if (place.from === "settings" && deps.screens().screen() !== "settings") deps.showScreen("settings", stands);
      if (!stands()) return;
      deps.screens().setHelpReturn(deps.screens().screen());
      deps.showHelp(place.entry);
    }
  }

  /**
   * Ctrl/Cmd+[ (`step` -1) and Ctrl/Cmd+] (+1): back to the place before, or forward to the place after. See
   * the rule in the section head. Always takes the chord, so it is never the browser's Back or Forward.
   */
  function placeFromKeyboard(step: number): boolean {
    if (deps.inSide()) return deps.inColumn(deps.mainColumn(), () => placeFromKeyboard(step));
    const menus = openMenus();
    if (menus.length > 0) {
      closeOpenMenu(menus[menus.length - 1] as string);
      return true;
    }
    if (deps.screens().screen() === "main" && deps.screens().view() !== "discord") {
      deps.setStatus("Back and Forward go through the channel's views; the call has none.");
      return true;
    }
    // `#3359`: Transcripts is a level over the channel's places, not one of them, so
    // the place keys never move the channel underneath it. Back takes the top of
    // it as the gesture does — an open day to its index, then the view itself;
    // forward has nowhere to go until it's left.
    if (deps.screens().screen() === "main" && deps.transcriptsOpen?.()) {
      if (step < 0) {
        closeBackLevel(deps.transcriptDayOpen?.() ? "transcript-day" : "transcripts");
        scheduleBackSync();
      } else {
        deps.setStatus("Nothing to go forward to.");
      }
      return true;
    }
    if (step < 0 && deps.replyOnScreen()) {
      deps.closeReply();
      deps.settleFocus();
      return true;
    }
    // `#2273`: a link jump on top is undone as the browser's Back undoes it — its level
    // closed, its history entry gone back through, the reader put back on its spot —
    // not walked past as a visited place, which left the jump standing and the reader
    // wherever the place's own entry put them.
    if (step < 0) {
      const levels = backLevels();
      if (levels[levels.length - 1] === "jump") {
        closeBackLevel("jump");
        scheduleBackSync();
        deps.settleFocus();
        return true;
      }
    }
    notePlace();
    const here = deps.visitKey(currentPlace());
    // Passed over: what cannot be shown now, and the place the reader is at (`Visits.walk`).
    if (visits.walk(step, here, placeShowable, (place) => {
      showPlace(place);
      notePlace();
    })) {
      if (deps.screens().screen() === "main") deps.settleFocus();
      return true;
    }
    // Nothing noted behind, as after a reload or a change of channel that opened on something over a view
    // (the thread list, a thread opened from it): Back closes it as Esc does, onto what is under it.
    if (step < 0) {
      const levels = backLevels().filter((tag) => tag !== "reply" && !tag.startsWith("menu:"));
      if (levels.length > 0) {
        closeBackLevel(levels[levels.length - 1] as string);
        if (deps.screens().screen() === "main") deps.settleFocus();
        return true;
      }
    }
    deps.setStatus(step < 0 ? "Nothing to go back to." : "Nothing to go forward to.");
    return true;
  }


  // --- deep links: the address names the view, and can name a message (`#462`) -------------------
  // The address FOLLOWS, it never leads navigation, except at the open: told in the legacy section
  // head and in `core/navigation`'s `DeepLinks` header. The link's reading, focus, written address,
  // applied/applying, reader choices and sign-out epoch are that owner's; showing its place,
  // landing on its message and writing the address are here.

  // The link the page opened by: one owner in `core/navigation` (`createDeepLinks`).
  const deepLinks: NavDeepLinks = deps.createDeepLinks({
    search: () => deps.locationSearch(),
    // A layout the page itself restores (a turned or resized window) is no choice.
    arriving: () => visits.arriving() || deps.layoutRestoring(),
  });

  /**
   * Whether any of `row` shows in the column the keys are in: that column's cards, or
   * the list it shows, between what floats over its head and its foot. A mark scrolled
   * out of sight is not what Esc is asked about, and neither is one in the other
   * column (`#3359`): a linked row or card beside a transcript day is plainly visible,
   * and Escape in the day spent itself on that mark instead of going back to the
   * index, while the mark's own column kept no way to say the key was its. A message
   * marked in both columns still answers either, since each column holds a drawing of
   * it. (The linked mark itself stays in the legacy script; see NOTES.md.)
   */
  function linkedRowShown(row: HTMLElement): boolean {
    if (deps.screens().screen() !== "main" || deps.screens().view() !== "discord" || !deps.rowShown(row)) return false;
    if (row.parentNode === deps.leftEl("side-cards")) {
      // The cards wherever they stand with the right column up — beside Transcripts in
      // two columns as much as across the window, which `cardsCycle` (the list layout
      // alone) said nobody could see. Laid out behind Transcripts is not in sight,
      // however its box measures, and the cards' own column is the one asked.
      if (!deps.inSide() || !deps.sideCardsUp() || !deps.channelInSight()) return false;
      const box = row.getBoundingClientRect();
      const area = deps.leftEl("side-scroll").getBoundingClientRect();
      return box.bottom > area.top && box.top < area.bottom;
    }
    return deps.channelInSight() && row.parentNode === deps.visibleList() && deps.rowOnScreen(row);
  }

  /**
   * Note a choice of view or channel the reader made, for `applyDeepLink` to lose to. A layout the
   * page itself restores is no choice (the owner's `arriving` dep already says so).
   */
  function noteDeepLinkReaderMove(): void {
    deepLinks.noteReaderMove();
  }

  /** Whether the reader has chosen anywhere of their own since the link was first read. */
  function deepLinkReaderMoved(): boolean {
    return deepLinks.readerMoved();
  }

  /** A message's durable identity as a link names it: its service, channel, id, and thread. */
  function deepLinkRefOf(message: NavMessage): DeepLinkRef {
    const channel = String((message && message.channel_id) || deps.selectedChannelId() || "");
    const described = deps.providerNameOf(channel);
    const name = described ? described : deps.providerName();
    const thread = deps.threadOf(message);
    const record = message && message.thread;
    const root = !record || record.is_root === true || String(record.root_message_id || "") === String(message.id);
    return {
      provider: String(name || "").toLowerCase(), channel, message: String(message.id),
      thread: thread && !root ? thread : null,
    };
  }

  /**
   * The link the page opened by, read from the query once; null for a plain open. A reload standing
   * on an address this tab wrote is read the same way.
   */
  function deepLinkFromAddress(): NavDeepLinkWanted | null {
    return deepLinks.wanted();
  }

  /** A whole link to `ref`'s message, opening where it stands: its thread, or Main for a root. */
  function deepLinkFor(ref: DeepLinkRef): string {
    const place: NavChannelPlace = {
      screen: "main", channel: ref.channel, layout: "one",
      view: ref.thread ? "thread" : "main", thread: ref.thread, origin: null, side: null,
    };
    return `${deps.locationOrigin()}/?${deps.deepLinkQuery(place, ref)}`;
  }

  /**
   * Keep the address saying where the reader is: the channel place's query, replaced into the current
   * entry with its state untouched. Only a channel place is written — Settings, Help and the call
   * keep the channel's address under them, as a link copied there should still name it.
   */
  function syncDeepLinkAddress(): void {
    const history = backHistory();
    if (!history) return;
    const place = deps.screens().screen() === "main" ? channelPlace() : null;
    if (!place) return;
    const focused = deepLinks.focus();
    const focus = focused && focused.channel === place.channel &&
      (!focused.thread || place.thread === focused.thread || place.side === focused.thread ||
        place.view === "flat") ? focused : null;
    const query = deps.deepLinkQuery(place, focus);
    const address = `${deps.locationPathname() || "/"}?${query}`;
    const standing = `${deps.locationPathname() || "/"}${deps.locationSearch() || ""}`;
    // Only the standing entry's own address is compared: what another entry (behind Back, ahead of
    // Forward) was left saying is corrected when the reader stands on it again.
    if (address === standing) return;
    try {
      history.replaceState(history.state, "", address);
      deepLinks.noteWritten(address);
    } catch (_error) {
      // A host that refuses the address keeps the page; only its link is stale.
    }
  }

  /**
   * Land on the linked message where a row holds it, centred in the visible list area
   * (`#2147 vibe-talk-linked-jump-centers-target`; the reply arrow's own landing keeps the
   * head). Over the
   * Threads view's cards, a thread's first message is its card: a link to it lands on the card, at the
   * head of the list, never on the hidden column under the cards nor on the root's row unpacked
   * beneath it.
   */
  function landOnDeepLink(id: string, center = true, linked = true): boolean {
    const cardOf = (): HTMLElement | null => (deps.cardsCycle() ? [...deps.leftEl("side-cards").children]
      .find((one) => one.hasAttribute("data-card") && (one as HTMLElement & { cardRoot?: { id: unknown } }).cardRoot &&
        String((one as HTMLElement & { cardRoot?: { id: unknown } }).cardRoot?.id) === String(id)) as HTMLElement || null : null);
    let card = cardOf();
    if (card) {
      if (String(card.className).split(/\s+/).includes("search-hidden")) deps.setSearchOpen(false);
      // A card folded into a run of read threads: the run opened, which draws the cards anew.
      deps.openReadRun(card);
      card = cardOf() || card;
      // `#890 voice-page-linked-highlight`. Marked before it is brought on screen.
      if (linked) deps.setLinkedMark(String(deps.selectedChannelId()), String(id));
      if (!deps.rowShown(card)) {
        deps.setStatus("Hide read is hiding that message.");
        return true;
      }
      const area = deps.leftEl("side-scroll");
      deps.finishPackSlide();
      deps.toPosition(area, deps.headOfList(area, card));
      deps.renderScrollTools();
      if (linked) deps.setStatus("Here is the linked message's card.");
      return true;
    }
    const row = deps.rowHolding(id);
    if (!row) return false;
    if (String(row.className).split(/\s+/).includes("search-hidden")) deps.setSearchOpen(false);
    deps.openReadRun(row as HTMLElement);
    if (linked) deps.setLinkedMark(String(deps.selectedChannelId()), String(id));
    // `#2617`: through the one target landing, which places the row and arms its stay-put
    // hold (`#1224`): what arrives above it after this holds this row, not the first on screen.
    const landed = (deps.rowHolding(id) || row) as HTMLElement;
    if (deps.landOnTarget) deps.landOnTarget(landed, String(id), (r) => deps.revealRow(r, center));
    else deps.revealRow(landed, center);
    deps.renderScrollTools();
    if (linked) deps.setStatus("Here is the linked message.");
    return true;
  }

  /** Wait `waits` short waits for `ready`, as the seek walk waits for a read in flight. */
  async function waitForDeepLink(ready: () => boolean): Promise<boolean> {
    for (let waited = 0; waited < DEEP_LINK_WAITS && !ready(); waited += 1) {
      await deps.delay(deps.pullWaitMs());
    }
    return ready();
  }

  /**
   * Whether a seek has to open All before it can find `target` (`#3225
   * vibe-talk-discuss-summary-links`). A link that names the thread on screen is
   * never answered elsewhere, however little of that thread the page holds: the
   * owner's summary covered 53 messages, the thread held a window of them, and
   * a citation older than the window counted as held nowhere, so the seek opened
   * All and Discuss re-scoped away from the summary he was using as an index.
   * The island read doesn't apply in a thread (the server reads `around` in Main
   * or All alone), so the thread's own walk back is what finds it, in place.
   */
  function seekOpensAll(target: string, linkThread: string | null): boolean {
    const selection = deps.selection();
    if (linkThread && selection.view === "thread" && String(linkThread) === String(selection.threadId ?? "")) return false;
    return deps.threading() && selection.view !== "flat" && deps.answeredElsewhere(target);
  }

  /**
   * Open where the link says, once: its channel over the restored one, its view over the channel's
   * chosen one, its message landed on by the reply arrow's walk. Best-effort in every part, said in
   * the status line where it cannot be done: an unreadable part never breaks the open.
   */
  async function applyDeepLink(): Promise<void> {
    const wanted = deepLinkFromAddress();
    if (!wanted || deepLinks.applied() || deepLinks.applying()) return;
    const epoch = deepLinks.epoch();
    deepLinks.setApplying(true);
    try {
      // Until the channel itself is on screen: applied over sign-in or the call view, the page's own
      // open would simply overwrite it. Giving up here is not final — the next place noted kicks this
      // again (`scheduleBackSync`); applied is only ever set past this wait.
      if (!await waitForDeepLink(() => Boolean(deps.token()) && deps.channels().length > 0 &&
          Boolean(deps.selectedChannelId()) && deps.screens().screen() === "main" && deps.screens().view() === "discord")) return;
      const stands = deps.captureCredential?.() ?? (() => true);
      if (!stands()) return;
      deepLinks.markApplied();
      // A reader who chose a channel or a view while that wait ran is not moved at all.
      if ((epoch !== deepLinks.epoch() || !stands()) || deepLinkReaderMoved()) return;
      const wantedChannel = (wanted.message && wanted.message.channel) || wanted.channel;
      if (wantedChannel) {
        if (!deps.channels().some((channel) => String(channel.id) === wantedChannel)) {
          deps.setStatus("That link names a channel this server does not read.");
          syncDeepLinkAddress();
          return;
        }
        if (String(deps.selectedChannelId()) !== wantedChannel) {
          deps.chooseChannel(wantedChannel);
          // The link's own arrival on its channel is no choice of the reader's.
          deepLinks.arrive(() => changeSelectedChannel());
        }
      }
      if (!stands()) return;
      if (deps.screens().view() !== "discord") showView("discord");
      const channel = String(deps.selectedChannelId());
      const startPlace = channelPlace();
      const startVisit = visits.position();
      // The channel's own first read decides its opening view as it lands; a place put on before it
      // would be decided over. Wait for that read, then put the link's place on — unless the reader
      // has navigated for themselves meanwhile.
      await waitForDeepLink(() => String(deps.selectedChannelId()) !== channel ||
        (deps.readsStarted() > 0 && deps.viewsHas(deps.viewKey())));
      if ((epoch !== deepLinks.epoch() || !stands()) || String(deps.selectedChannelId()) !== channel) return;
      const thread = wanted.thread || (wanted.message && wanted.message.thread) || null;
      let place: NavChannelPlace | null = null;
      if (wanted.view === "threads") {
        place = { screen: "main", channel, layout: "list", view: null, thread: null, origin: null, side: null };
      } else if (wanted.view === "columns") {
        place = { screen: "main", channel, layout: "two", view: null, thread: null, origin: null, side: thread };
      } else if (wanted.view === "thread" || (!wanted.view && thread)) {
        if (thread) place = { screen: "main", channel, layout: "one", view: "thread", thread, origin: "main", side: null };
      } else if (wanted.view === "all") {
        place = { screen: "main", channel, layout: "one", view: "flat", thread: null, origin: null, side: null };
      } else if (wanted.view === "main") {
        place = { screen: "main", channel, layout: "one", view: "main", thread: null, origin: null, side: null };
      }
      // The reader moved while the read was coming: the link loses, quietly.
      const stood = channelPlace();
      const moved = deepLinkReaderMoved() ||
        visits.position().at !== startVisit.at || visits.position().length !== startVisit.length ||
        (startPlace && stood && deps.visitKey(stood) !== deps.visitKey(startPlace));
      if (moved && !(place && stood && deps.visitKey(stood) === deps.visitKey(place))) return;
      // Already there: showing it again would only redraw and re-read under a settled reader.
      const standing = Boolean(place && stood && deps.visitKey(stood) === deps.visitKey(place));
      if (!standing && place && channelPlaceShowable(place)) {
        showChannelPlace(place);
      } else if (!standing && place && place.view === "thread" && place.thread) {
        // Not yet known is not gone: a thread named before its channel was read opens by id.
        deps.holdingPendingReply(() => deps.chooseOneColumn({ view: "thread", thread: place.thread as string, summary: null, origin: "main" }));
      } else if (!standing && place) {
        deps.setStatus("That link's view cannot be shown here; showing the channel instead.");
      }
      syncDeepLinkAddress();
      // A thread the server positively said holds nothing here (`#3469` review): the
      // reader goes to the channel instead of standing in an empty thread. This can't
      // be decided before the read where nothing stands, because a hidden weekly
      // thread, a deleted one and an ordinary one this device has never cached all
      // look the same until the page asks — gating on what's known would break the
      // common case to fix the rare one, which is what "not yet known is not gone"
      // above refuses. The cover is what makes it honest afterwards: a fresh empty
      // answer makes one, while a dated empty answer and a hard failure make none, so
      // only a server that said "nothing here" moves anybody.
      //
      // Drawn rows end the wait at once, as a drawn target ends the seek's below
      // (`#3205`). A thread this device has cached draws its rows at once and reads
      // behind them, and the read lock is the channel's whole — so waiting for it to
      // go quiet held an ordinary message link for the whole thirty seconds whenever
      // that read, or one queued with it, was slow, while its message stood on
      // screen. Rows standing are the
      // answer this check wanted — the thread isn't empty — whatever the read behind
      // them still owes. The two-columns side thread needs none of this, since its
      // place has to be known to be showable.
      if (place && place.view === "thread" && place.thread &&
          deps.selection().view === "thread" && String(deps.selection().threadId) === place.thread) {
        const moves = deepLinks.readerMoves();
        const drawn = (): boolean => deps.selection().view === "thread" &&
          String(deps.selection().threadId) === place.thread &&
          deps.timelineRows().messages.length > 0;
        await waitForDeepLink(() => String(deps.selectedChannelId()) !== channel || drawn() ||
          (deps.viewsHas(deps.viewKey()) && !deps.readsBusy()));
        if ((epoch !== deepLinks.epoch() || !stands()) || String(deps.selectedChannelId()) !== channel ||
            deepLinks.readerMoves() !== moves) return;
        if (deps.viewsHas(deps.viewKey()) && deps.selection().view === "thread" &&
            String(deps.selection().threadId) === place.thread &&
            deps.timelineRows().messages.length === 0 &&
            !deps.threadsOfChannel().some((held) => String(deps.threadIdOf(held)) === place.thread)) {
          // The route names a hidden thread in its notice — system, with the switch
          // that opens it, or a transcript, with where it opens — and the cover keeps
          // that notice. Read it before leaving, since the channel's own view has a
          // cover of its own. Only those two notices travel: a container's notice can
          // ride an empty thread's page too, and it isn't why this one is empty.
          // Deleted and nonexistent stay indistinguishable, and keep the plainer words.
          const notice = deps.viewNotice ? deps.viewNotice(deps.viewKey()) : "";
          const named = /^(system|transcript) thread: /.test(notice)
            ? `${notice.charAt(0).toUpperCase()}${notice.slice(1)}. Showing the channel instead.`
            : null;
          deps.chooseView(deps.defaultChannelView() as "main" | "flat");
          syncDeepLinkAddress();
          // A message link gets the persistent error its seek would have produced,
          // rather than a Load older offer for a thread that isn't open any more.
          if (wanted.message) deps.showError(named ?? "That message couldn't be found in this channel.", { stay: true });
          else deps.setStatus(named ?? "That link's thread isn't available here; showing the channel instead.");
          return;
        }
      }
      if (wanted.view === "voice") {
        deps.setStatus("Links never start a call.");
      }
      if (!wanted.message) {
        // `#2080`: an `m` this page cannot read is a newer link, not no link.
        if (wanted.messageRaw) showStaleLinkFailure();
        return;
      }
      deepLinks.setFocus(wanted.message);
      syncDeepLinkAddress();
      const movesBeforeSeek = deepLinks.readerMoves();
      const target = wanted.message.message;
      // The first read of the view now open, waited for as a seek waits for All to land.
      // `#3205`: a target already drawn ends the wait; the seek lands it at once, and a
      // read landing after is held by the landing machinery.
      await waitForDeepLink(() => String(deps.selectedChannelId()) !== channel ||
        Boolean(deps.rowHolding(target)) ||
        (deps.viewsHas(deps.viewKey()) && !deps.readsBusy()));
      if ((epoch !== deepLinks.epoch() || !stands()) || String(deps.selectedChannelId()) !== channel) return;
      // Chosen while the read landed: the seek would walk views the reader just left.
      if (deepLinks.readerMoves() !== movesBeforeSeek) {
        deepLinks.setFocus(null);
        syncDeepLinkAddress();
        return;
      }
      await deps.seekMessage(target, () => landOnDeepLink(target),
        () => seekOpensAll(target, thread));
      if (!stands()) return;
      if (!deps.rowHolding(target)) {
        deepLinks.setFocus(null);
        syncDeepLinkAddress();
        // `#2080` landed-or-reason: the opened-by link names its failure too.
        showLinkFailure(target);
      }
    } finally {
      deepLinks.setApplying(false);
    }
  }

  /** Copy this message's vibe-talk link, and say whether it went. The ⋯ menu's third copy. */
  async function copyDeepLink(message: NavMessage): Promise<boolean> {
    const copied = await deps.writeClipboardText(deepLinkFor(deepLinkRefOf(message)));
    deps.setStatus(copied ? "Copied the vibe-talk link." : deps.copiedRefusedText());
    return copied;
  }

  // --- in-app message links (`#543`, `#580`) -------------------------------------------------------
  // THE SERVER RECOGNIZES, THE PAGE DECIDES; THE JUMP walks as a `#462` link's open does; BACK
  // COMES BACK as one `#304` level: told in the legacy section head. The switch (`inAppLinks`,
  // `core/settings`) and Settings' presentation of it stay in the legacy script (NOTES.md); this
  // factory reads the switch through `deps.inAppLinksOn()`.

  /** Whether a link to `ref` is this app's now: the switch on, and its channel one this server reads. */
  function keepsInApp(ref: MessageLinkRef | null): boolean {
    return deps.inAppLinksOn() && Boolean(ref) && deps.channels().some((channel) => String(channel.id) === (ref as MessageLinkRef).channel);
  }

  /** The words for a link to `ref` whose text was only its address: where it goes, in this app's names. */
  function messageLinkLabel(ref: MessageLinkRef): string {
    const what = ref.message ? (ref.thread ? "reply" : "message") : ref.thread ? "thread" : null;
    const channel = `#${deps.channelLabel(ref.channel)}`;
    return what ? `${channel} › ${what}` : channel;
  }

  /**
   * Make the links to messages in a body just drawn this app's, where they are: each one marked by
   * the server is given a tap that jumps, decided again when it is tapped, and one this app takes is
   * marked for the stylesheet and, if its text was its address, named.
   */
  function wireMessageLinks(box: Element): void {
    const walk = (node: Element): void => {
      for (const kid of node.children) {
        if (String(kid.tagName).toLowerCase() !== "a") {
          walk(kid);
          continue;
        }
        const docKey = kid.getAttribute("data-doc");
        if (docKey) {
          kid.addEventListener("click", deps.inThisColumn((event: Event) => {
            const tap = event as { ctrlKey?: boolean; metaKey?: boolean; shiftKey?: boolean; altKey?: boolean; button?: number; preventDefault?: () => void };
            if (tap.ctrlKey || tap.metaKey || tap.shiftKey || tap.altKey || (tap.button || 0) > 0) return;
            if (typeof tap.preventDefault === "function") tap.preventDefault();
            jumpToDocumentLink(docKey, kid);
          }));
          kid.setAttribute("data-in-app", "");
          kid.setAttribute("title", "Opens here");
        }
        const ref = messageLinkRef(kid.getAttribute("data-msg"));
        if (!ref) {
          // `#2080`: a marked link whose mark this page cannot read was minted by a
          // newer server: say so and offer Reload instead of leaving the tap to
          // follow the raw address with no word. Unmarked links are untouched.
          if (kid.getAttribute("data-msg")) {
            kid.addEventListener("click", deps.inThisColumn((event: Event) => {
              const tap = event as { ctrlKey?: boolean; metaKey?: boolean; shiftKey?: boolean; altKey?: boolean; button?: number; preventDefault?: () => void; stopPropagation?: () => void };
              if (tap.ctrlKey || tap.metaKey || tap.shiftKey || tap.altKey || (tap.button || 0) > 0) return;
              if (typeof tap.preventDefault === "function") tap.preventDefault();
              if (typeof tap.stopPropagation === "function") tap.stopPropagation();
              showStaleLinkFailure();
            }));
            kid.setAttribute("data-in-app", "");
            kid.setAttribute("title", "Newer than this page");
          }
          continue;
        }
        const shortKind = kid.getAttribute("data-shortref");
        kid.addEventListener("click", deps.inThisColumn((event: Event) => onMessageLinkTap(ref, event as {
          ctrlKey?: boolean; metaKey?: boolean; shiftKey?: boolean; altKey?: boolean; button?: number;
          preventDefault?: () => void; stopPropagation?: () => void;
        }, shortKind, kid)));
        if (!keepsInApp(ref)) continue;
        const href = String(kid.getAttribute("href") || "");
        kid.setAttribute("data-in-app", "");
        if (deps.renderedText(kid) === href) {
          const label = messageLinkLabel(ref);
          kid.replaceChildren(document.createTextNode(label));
        }
        kid.setAttribute("title", "Opens here");
      }
    };
    walk(box);
  }

  /**
   * A tap on a link to a message: a jump, when the link is this app's and nothing asks for another
   * tab. Otherwise the browser follows the address, as for any link. `from` is the link tapped:
   * the row holding it is the reader's spot (`#2273`), as a document link's is (`#1082`).
   */
  function onMessageLinkTap(ref: MessageLinkRef, event: {
    ctrlKey?: boolean; metaKey?: boolean; shiftKey?: boolean; altKey?: boolean; button?: number;
    preventDefault?: () => void; stopPropagation?: () => void;
  } | null, shortKind?: string | null, from?: Element | null): void {
    if (!keepsInApp(ref)) return;
    if (event && (event.ctrlKey || event.metaKey || event.shiftKey || event.altKey || (event.button || 0) > 0)) return;
    if (event && typeof event.preventDefault === "function") event.preventDefault();
    if (event && typeof event.stopPropagation === "function") event.stopPropagation();
    if (shortKind === "thread" || shortKind === "email") {
      void deps.guardQuietly(jumpToShortRef)(shortKind, ref, from ?? null);
      return;
    }
    void deps.guardQuietly(jumpToMessageLink)(ref, from ?? null);
  }

  /**
   * A tap on a short reference (`#1565 vibe-talk-short-ref-links`): a `:thread:` drills into
   * its thread at the top — on the right in two columns, in the thread view otherwise — and
   * an `:email:` highlights its message where the current view already shows it, else makes
   * it visible by landing in All. Both reuse the message-link jump and its Back level.
   */
  /** Highlight a just-opened thread's root: its first row, revealed, and lit as a linked message is unless `linked` is off (`#2815`). */
  async function highlightThreadRoot(channel: string, notId?: string, side = false, linked = true, stands: () => boolean = deps.captureCredential?.() ?? (() => true)): Promise<void> {
    // The side list is named outright: the column context does not survive an await.
    const list = (): HTMLElement => {
      if (!side) return deps.visibleList();
      const thread = deps.leftEl("side-thread-list");
      return thread && !thread.hidden && thread.children.length > 0 ? thread : deps.leftEl("side-list");
    };
    const firstRow = (): HTMLElement | undefined =>
      ([...list().children] as HTMLElement[]).find((row) => row.getAttribute("data-id"));
    await waitForDeepLink(() => {
      const row = firstRow();
      return Boolean(row) && (!notId || row!.getAttribute("data-id") !== notId);
    });
    if (!stands()) return;
    const first = firstRow() || list().children[0] as HTMLElement | undefined;
    if (!first) return;
    const id = first.getAttribute("data-context-id") || deps.idsOf(first)[0];
    if (!id) return;
    if (linked) deps.setLinkedMark(channel, String(id));
    deps.revealRow(first, false);
  }

  async function jumpToShortRef(kind: string, ref: MessageLinkRef, from: Element | null = null,
    opts: { readStart?: boolean; linked?: boolean; drafts?: boolean } = {}): Promise<boolean> {
    const stands = deps.captureCredential?.() ?? (() => true);
    if (!stands() || deps.screens().screen() !== "main" || deps.screens().view() !== "discord") return false;
    const here = String(deps.selectedChannelId() || "");
    if (kind === "thread" && ref.thread) {
      const now = ref.channel === here ? channelPlace() : null;
      if (now && now.layout === "two") {
        const spot = draftSpot(tapSpot(from), opts);
        const under = linkJumps.top();
        if (under && under.landed === null) under.landed = screenLevelsNow();
        const jump: NavLinkJump = { spot, below: backLevels(), landed: null };
        linkJumps.take(jump);
        scheduleBackSync();
        try {
          const beforeRow = deps.inColumn(deps.sideColumn(), () => {
            const thread = deps.leftEl("side-thread-list");
            const list = thread && !thread.hidden ? thread : deps.leftEl("side-list");
            return ([...list.children] as HTMLElement[])
              .find((row) => row.getAttribute("data-id"))?.getAttribute("data-id") || undefined;
          });
          arriveAtPlace({ screen: "main", channel: ref.channel, layout: "two", view: null, thread: null, origin: null, side: ref.thread });
          if (opts.linked !== false) deps.setStatus("Here is the linked thread.");
          if (stands()) await highlightThreadRoot(ref.channel, beforeRow, true, opts.linked !== false, stands);
        } finally {
          if (jump.landed === null && linkJumps.holds(jump)) {
            jump.landed = screenLevelsNow();
            scheduleBackSync();
          }
        }
        return linkJumps.holds(jump);
      }
      // One column, from All, Main or another thread (or another channel): the thread
      // view itself, root highlighted, with the message jump's Back level.
      const spot = draftSpot(tapSpot(from), opts);
      return deps.inColumn(deps.mainColumn(), async () => {
        const landed = await jumpFromSpot(ref, spot, opts);
        if (landed && stands()) await highlightThreadRoot(ref.channel, undefined, false, opts.linked !== false, stands);
        return landed && stands();
      });
    }
    if (kind === "email" && ref.message && ref.channel === here && deps.rowHolding(ref.message)) {
      return jumpToHeldMessage(ref, draftSpot(tapSpot(from), opts), opts.linked !== false);
    }
    if (kind === "email") {
      const spot = draftSpot(tapSpot(from), opts);
      return deps.inColumn(deps.mainColumn(), () => jumpFromSpot(ref, spot, { view: "flat", center: true, ...opts }));
    }
    return jumpToMessageLink(ref, from, opts);
  }

  // The jumps taken by links: one owner in `core/navigation` (`createLinkJumps`).
  const linkJumps: NavLinkJumps = deps.createLinkJumps();

  /**
   * `#2273 vibe-talk-cross-view-back-lands-wrong`: an `:email:` short reference to a
   * message the list on screen already draws lands it where it is, in the column it
   * was tapped in — and is still a link jump, with the reader's spot and a Back level
   * of its own, as every other link's landing is. Landing it without one left the
   * level of an EARLIER jump on top, so Back undid that one and put the reader on its
   * spot: an unrelated older message, "Back where you were".
   */
  async function jumpToHeldMessage(ref: MessageLinkRef, spot: NavLinkSpot, linked = true): Promise<boolean> {
    const stands = deps.captureCredential?.() ?? (() => true);
    if (!stands()) return false;
    const target = ref.message as string;
    const under = linkJumps.top();
    // A jump still under way when this one is taken: what it had opened by now is its own.
    if (under && under.landed === null) under.landed = screenLevelsNow();
    const jump: NavLinkJump = { spot, below: backLevels(), landed: null };
    const ticket = linkJumps.take(jump);
    scheduleBackSync();
    try {
      deepLinks.setFocus({ provider: String(deps.providerNameOf(ref.channel) || ref.service).toLowerCase(), channel: ref.channel, message: target, thread: ref.thread });
      // A Back while the walk is under way ends it: nothing lands over the place put back.
      await deps.seekMessage(target, () => stands() && linkJumps.current(ticket) && landOnDeepLink(target, true, linked), () => false);
    } finally {
      // Landed, or given up: what is open now is the jump's, and what opens after is over it.
      if (jump.landed === null && linkJumps.holds(jump)) {
        jump.landed = screenLevelsNow();
        scheduleBackSync();
      }
    }
    return linkJumps.holds(jump);
  }

  /** Where the reader is, to come back to: the place, the column, and the message their eye is on. */
  function linkJumpSpot(): NavLinkSpot {
    const column = deps.inSide() ? "side" : "main";
    const place = channelPlace();
    const mark = deps.captureScroll();
    const anchor = mark.anchor;
    return {
      place, column, pinned: mark.pinned,
      anchor: anchor ? anchor.getAttribute("data-context-id") || deps.idsOf(anchor as HTMLElement)[0] || null : null,
      offset: anchor ? mark.top - deps.listPlaceTop(el("scroll-area")) : 0,
      focus: deepLinks.focus(),
      ...markNow(),
      call: false,
    };
  }

  /** `#2270`: the linked mark as it stands, for a spot (nothing where the mark cannot be read). */
  function markNow(): { mark?: { channel: string; id: string } | null } {
    if (typeof deps.linkedMark !== "function") return {};
    const linked = deps.linkedMark();
    return { mark: linked ? { channel: String(linked.channel), id: String(linked.id) } : null };
  }

  /**
   * `#2270`: put the linked mark back as `spot` had it -- on its message, or out -- before the row
   * is put back, so the bubble's height comes back with it below the row's top and the restore
   * holds the row there. A spot that never read the mark leaves it as it is, and so does a reader
   * who put the jump's own mark out (its x or Esc) before Back: no mark stands, and Back does not
   * bring an older one back over that choice (`#890`).
   */
  function restoreMark(spot: NavLinkSpot): void {
    if (spot.mark === undefined) return;
    if (typeof deps.linkedMark === "function" && deps.linkedMark() === null) return;
    if (spot.mark === null) {
      if (typeof deps.putOutLinkedMark === "function") deps.putOutLinkedMark();
      return;
    }
    deps.setLinkedMark(spot.mark.channel, spot.mark.id);
  }

  /** The levels a Back would close, with the jumps taken by links among them (`LinkJumps.levels`). */
  function withLinkJumps(levels: string[]): string[] {
    return linkJumps.levels(levels);
  }

  /**
   * Where to come back to from a link tapped at `from` (`#2273`): the row holding it, at its
   * height now, as for a document link — so Back puts back the very message the reader
   * tapped in, whatever changed above it while they were away (a Linked mark moved off a
   * row there, say); without a link to measure, the eye's anchor (`linkJumpSpot`).
   */
  function tapSpot(from: Element | null): NavLinkSpot {
    return from ? documentLinkSpot(from) : linkJumpSpot();
  }

  /** `#2884`: `spot`, marked as taken from the Drafts list where `opts` says so (its Back reopens the list). */
  function draftSpot(spot: NavLinkSpot, opts: { drafts?: boolean }): NavLinkSpot {
    return opts.drafts ? { ...spot, drafts: true } : spot;
  }

  /**
   * Where to come back to from a document link tapped at `from`
   * (`#1082 documents-back-chain`): the jump spot, with its anchor the linking
   * message itself where the row holding the link can be named, at its height
   * now — so Back puts that message back on screen, not merely near it.
   */
  function documentLinkSpot(from: Element | null): NavLinkSpot {
    const base = linkJumpSpot();
    let node: Element | null = from;
    for (let depth = 0; node && depth < 12; depth += 1) {
      let id: string | null = null;
      try {
        id = node.getAttribute("data-context-id") || deps.idsOf(node as HTMLElement)[0] || null;
      } catch (_error) {
        id = null;
      }
      if (id) {
        let offset = base.offset;
        try {
          offset = node.getBoundingClientRect().top - deps.listPlaceTop(el("scroll-area"));
        } catch (_error) {
          // Unmeasured, the eye's own anchor height is still the spot to keep.
        }
        return { ...base, pinned: false, anchor: id, offset };
      }
      node = node.parentElement || (node.parentNode as unknown as Element | null);
    }
    return base;
  }

  /**
   * Open document `key` from a message (`#1082 documents-back-chain`): a link
   * jump like a message link's — the spot taken first, the jump one level
   * from the tap, the document the level it landed on — so Back returns to
   * the channel and the linking message instead of the documents list. Off
   * the channel's view there is no spot to take: the document just opens, as
   * it always did.
   */
  function jumpToDocumentLink(key: string, from?: Element | null): void {
    // Opening is the left column's act, wherever the link was tapped
    // (`#1336 doc-back-side-thread-hidden`), as `jumpToMessageLink`'s jump
    // is: in the right column `showView`'s `el("pane-discord")` is
    // `#side-pane`, so opening from a side thread there hid that thread
    // instead of the channel's pane, and nothing put it back. The spot is
    // taken first, in the tapped column; only the open moves.
    const openIt = (): void => deps.inColumn(deps.mainColumn(), () => deps.openDocument(key));
    if (deps.screens().screen() !== "main" || deps.screens().view() !== "discord") {
      openIt();
      return;
    }
    const spot = documentLinkSpot(from ?? null);
    const under = linkJumps.top();
    // A jump still under way when this one is taken: what it had opened is its own.
    if (under && under.landed === null) under.landed = screenLevelsNow();
    const jump: NavLinkJump = { spot, below: backLevels(), landed: null, doc: key };
    linkJumps.take(jump);
    scheduleBackSync();
    try {
      openIt();
    } finally {
      // Landed, in the reader or on its failure: what is open now — the
      // document's levels — is the jump's, and a further document opened
      // from it is a level over the jump.
      if (jump.landed === null && linkJumps.holds(jump)) {
        jump.landed = screenLevelsNow();
        scheduleBackSync();
      }
    }
  }

  /**
   * Wait for the channel on screen to have read the view it shows, or to be left; false when
   * it was left. `#3205 vibe-talk-read-lock-preempt`: `drawn`, where the jump names a
   * message (or Back its anchor), ends the wait the moment that row is drawn — saved rows
   * included — since the seek tries arriving first and a read landing after holds the
   * landed row. A jump naming no message keeps the whole wait.
   */
  async function linkJumpRead(channel: string, ticket: number, drawn?: () => boolean, stands: () => boolean = () => true): Promise<boolean> {
    await waitForDeepLink(() => !linkJumps.current(ticket) || String(deps.selectedChannelId()) !== channel ||
      Boolean(drawn && drawn()) ||
      (deps.readsStarted() > 0 && deps.viewsHas(deps.viewKey()) && !deps.readsBusy()));
    return stands() && linkJumps.current(ticket) && String(deps.selectedChannelId()) === channel;
  }

  /** Choose channel `channel` as a link's arrival, which is no choice of the reader's (`#462`). */
  function arriveOnChannel(channel: string): void {
    deps.chooseChannel(channel);
    deepLinks.arrive(() => changeSelectedChannel());
  }

  /** Put channel place `place` on as an arrival: by the views' own choosing, or a thread by its id. */
  function arriveAtPlace(place: NavChannelPlace): void {
    if (deps.visitKey(channelPlace()) === deps.visitKey(place)) return;
    if (channelPlaceShowable(place)) {
      showChannelPlace(place);
    } else if (place.view === "thread" && place.thread) {
      // Not yet known is not gone: opened by id, as a link's thread is, and named by the read after.
      deepLinks.arrive(() => deps.holdingPendingReply(() => deps.chooseOneColumn({ view: "thread", thread: place.thread as string, summary: null, origin: place.origin || "main" })));
    }
  }

  /**
   * Jump to what a link names: see THE JUMP in the section head. The reader's spot is taken first,
   * and the jump is a level from the start, so its entry is pushed in the tap's own task and a Back
   * at any point undoes it.
   */
  async function jumpToMessageLink(ref: MessageLinkRef, from: Element | null = null,
    opts: { readStart?: boolean; linked?: boolean; drafts?: boolean } = {}): Promise<boolean> {
    if (deps.screens().screen() !== "main" || deps.screens().view() !== "discord") return false;
    // Where the reader is, in the column the link was tapped in; the jump itself is the left column's.
    const spot = draftSpot(tapSpot(from), opts);
    return deps.inColumn(deps.mainColumn(), () => jumpFromSpot(ref, spot, opts));
  }

  /**
   * `#2815 vibe-talk-draft-jump-pushes-back`: the held-message jump for a caller that is not a link
   * tap (the Draft chip): the spot is the eye's anchor in the column worked on, the landing carries
   * no Linked mark or linked status, and no read starts. The address still follows the reader.
   */
  async function jumpToDrawnMessage(ref: MessageLinkRef, opts: { drafts?: boolean } = {}): Promise<boolean> {
    if (deps.screens().screen() !== "main" || deps.screens().view() !== "discord") return false;
    if (!ref.message) return false;
    return jumpToHeldMessage(ref, draftSpot(linkJumpSpot(), opts), false);
  }

  /** `#2815`: the `:thread:` jump for the Draft chip's thread composer, with no link side effects. */
  async function jumpToThread(channel: string, thread: string, opts: { drafts?: boolean } = {}): Promise<boolean> {
    return jumpToShortRef("thread", { service: "", channel, message: "", thread }, null,
      { readStart: false, linked: false, drafts: opts.drafts === true });
  }

  /**
   * `#2884 vibe-talk-scheduled-send-and-drafts-list`: the channel link's jump (`jumpFromSpot` with
   * no message and no thread) for a main box's draft in another channel, with no link side effects.
   * The channel on screen is not a jump: false, and nothing said (`#2819` owns a place jump there).
   */
  async function jumpToChannel(channel: string, opts: { drafts?: boolean } = {}): Promise<boolean> {
    if (deps.screens().screen() !== "main" || deps.screens().view() !== "discord") return false;
    if (!channel || channel === String(deps.selectedChannelId() || "")) return false;
    const spot = draftSpot(linkJumpSpot(), opts);
    return deps.inColumn(deps.mainColumn(), () => jumpFromSpot({ service: "", channel, message: null, thread: null },
      spot, { readStart: false, linked: false }));
  }

  /**
   * `#2080`: a summary's tap, which stays in the view on screen where that view can
   * show the message (see the stay rule in `jumpFromSpot`). Still one link-jump
   * level, so Back returns to the reader's previous position in the same view.
   */
  async function jumpToMessageInPlace(ref: MessageLinkRef): Promise<void> {
    if (deps.screens().screen() !== "main" || deps.screens().view() !== "discord") return undefined;
    const spot = linkJumpSpot();
    await deps.inColumn(deps.mainColumn(), () => jumpFromSpot(ref, spot, { stay: true }));
  }

  /** `#2080`: a summary's return-to-bound tap: land in the bound scope's own view. */
  async function jumpToMessageInView(ref: MessageLinkRef, view: "flat" | "main"): Promise<void> {
    if (deps.screens().screen() !== "main" || deps.screens().view() !== "discord") return undefined;
    const spot = linkJumpSpot();
    await deps.inColumn(deps.mainColumn(), () => jumpFromSpot(ref, spot, { view }));
  }

  /**
   * Jump to the message a sent card names (`#580 open-in-chat-jump`), from the call's view or the
   * channel's: a link's jump (`jumpFromSpot`), landing in the view Settings names (All unless the
   * reader chose Main) with the message centred and lit. From the call's view the channel's view
   * comes up as part of the jump, and its Back is the call's view again.
   */
  async function jumpToSentMessage(ref: MessageLinkRef): Promise<void> {
    if (deps.screens().screen() !== "main") return undefined;
    const { spot, enter } = channelEntryFor(ref);
    await deps.inColumn(deps.mainColumn(), () => jumpFromSpot(ref, spot, { view: deps.storedOpenInView(), center: true, enter }));
  }

  /**
   * The spot a jump from the main screen's current view takes, and how it brings the channel's
   * view up first where another view is on screen (`#580`): from the call's view or Documents
   * the spot is that view, and Back returns to it; on the channel's view it is the reader's spot.
   */
  function channelEntryFor(ref: MessageLinkRef): { spot: NavLinkSpot; enter: (() => Promise<void>) | null } {
    const fromDocs = deps.screens().view() === "docs";
    const fromCall = deps.screens().view() !== "discord" && !fromDocs;
    const spot: NavLinkSpot = fromDocs
      ? { place: null, column: "main", pinned: false, anchor: null, offset: 0, focus: deepLinks.focus(), docs: true }
      : fromCall
        ? { place: null, column: "main", pinned: false, anchor: null, offset: 0, focus: deepLinks.focus(), call: true }
        : linkJumpSpot();
    const enter = fromCall || fromDocs ? async (): Promise<void> => {
      deps.settleUiState();
      showView("discord");
      // A channel the jump changes to is read as it is chosen; the one already chosen is read here.
      if (String(deps.selectedChannelId()) === ref.channel) await readEnteredChannel(deps.viewRestored());
    } : null;
    return { spot, enter };
  }

  /**
   * `#2863 vibe-talk-message-pop-out`: a link tapped in a popped-out message's window, which
   * drives this one. A summary's tap is the model (`#2080`): the message lands in the view on
   * screen where that view can show it, with the Linked message bubble, or the persistent panel
   * says why — never a silent no-op. Each tap is one link-jump level, so Back undoes it. From
   * the call's view or Documents the channel's view comes up first, as a sent card's Open in
   * channel does (`#580`); over Help or Settings, those close first, the tap being the reader's
   * explicit ask for the message. A short reference does what its tap does in the channel
   * (`#1565`).
   */
  async function jumpFromPopout(ref: MessageLinkRef, shortKind: string | null = null): Promise<void> {
    if (deps.screens().screen() === "help") deps.closeHelp();
    if (deps.screens().screen() === "settings") deps.closeSettings();
    if (deps.screens().screen() !== "main") {
      deps.showError("Sign in here first: links from a popped-out message open in this window.", { stay: true });
      return undefined;
    }
    if (deps.screens().view() === "discord" && (shortKind === "thread" || shortKind === "email")) {
      await jumpToShortRef(shortKind, ref, null);
      return undefined;
    }
    const { spot, enter } = channelEntryFor(ref);
    await deps.inColumn(deps.mainColumn(), () => jumpFromSpot(ref, spot, { stay: true, enter }));
  }

  /**
   * Jump to what a typed reference names (`#2927 goto-message`): the jump a
   * tap on that reference would take — a short reference's for a typed
   * number or slug, a message link's for a pasted link — from wherever the
   * reader is. On the channel's view those jumps are taken as they stand,
   * spot and all (`tapSpot(null)` is the reader's place). From the call's
   * view or Documents the channel's view comes up inside the jump, as a sent
   * card's does, and Back returns there.
   */
  async function jumpToGotoRef(shortKind: "thread" | "email" | null, ref: MessageLinkRef,
    opts: { drafts?: boolean } = {}): Promise<void> {
    if (deps.screens().screen() !== "main") return undefined;
    const fromDocs = deps.screens().view() === "docs";
    const fromCall = deps.screens().view() !== "discord" && !fromDocs;
    if (!fromCall && !fromDocs) {
      // `#2884`: taken from the Drafts list, the jump's Back reopens it.
      if (shortKind) { await jumpToShortRef(shortKind, ref, null, opts); return undefined; }
      await jumpToMessageLink(ref, null, opts);
      return undefined;
    }
    // Captured before the jump and handed to the highlight
    // (`#3469`). `jumpFromSpot` holds its own capture internally, so
    // a jump that lost its credential stopped there — but the
    // highlight behind it took a fresh one by default, under the
    // replacement, and could mark whatever row recovery put first.
    // Asked here as well as passed: a capture that noticed the swap
    // itself mustn't be followed by the jump's fresh one.
    const stands = deps.captureCredential?.() ?? (() => true);
    if (!stands()) return undefined;
    const spot: NavLinkSpot = fromDocs
      ? { place: null, column: "main", pinned: false, anchor: null, offset: 0, focus: deepLinks.focus(), docs: true }
      : { place: null, column: "main", pinned: false, anchor: null, offset: 0, focus: deepLinks.focus(), call: true };
    const enter = async (): Promise<void> => {
      deps.settleUiState();
      showView("discord");
      if (String(deps.selectedChannelId()) === ref.channel) await readEnteredChannel(deps.viewRestored());
    };
    return deps.inColumn(deps.mainColumn(), async () => {
      await jumpFromSpot(ref, spot, shortKind === "email" ? { view: "flat", center: true, enter } : { enter });
      if (shortKind === "thread" && stands()) await highlightThreadRoot(ref.channel, undefined, false, true, stands);
    });
  }

  /**
   * `jumpToMessageLink` from `spot`, in the left column. `options.view` (`#580`) is the view to land
   * a message in, "flat" for All or "main", where the channel's layout leaves the choice to the jump:
   * never over two columns, which keep their own. A linked message lands centred in the
   * visible list area (`#2147`) unless `options.center` is explicitly false. `options.enter`
   * runs once the jump is a level, before anything else.
   */
  /**
   * `#2080 vibe-talk-summary-link-stays-in-view` (with OWNER 306): the landed-or-reason
   * contract. A jump that could not land its message says why in the persistent error
   * panel (it does not fade like the status line) and names the next step: Load older
   * (which then retries the landing) where more history exists, or a plain not-found
   * where the channel's read history is complete. A link this page cannot parse at
   * all (minted by a newer server) says so and offers Reload. Never a silent no-op.
   */
  function showLinkFailure(target: string): void {
    if (deps.olderPages().moreAbove) {
      deps.showError("That message is further back than what's loaded.", {
        stay: true,
        actionLabel: "Load older",
        onAction: async () => {
          try {
            await deps.loadOlder?.();
          } catch {
            // The failed read is reported where every failed read is.
          }
          if (landOnDeepLink(target)) deps.clearError?.();
          else showLinkFailure(target);
        },
      });
    } else {
      deps.showError("That message couldn't be found in this channel.", { stay: true });
    }
  }

  /** `#2080`: a link whose shape this page cannot read: fail visibly, offer Reload. */
  function showStaleLinkFailure(): void {
    deps.showError("This link is newer than this page and can't be opened by it.", {
      stay: true,
      actionLabel: "Reload",
      onAction: () => deps.reloadPage?.(),
    });
  }

  async function jumpFromSpot(ref: MessageLinkRef, spot: NavLinkSpot, options: {
    view?: "flat" | "main"; center?: boolean; enter?: (() => Promise<void>) | null;
    /** `#2080`: stay in the view on screen where it can show the message (summary taps). */
    stay?: boolean;
    /** `#2815`: false turns off a link tap's side effects (no read start, no Linked mark or status). */
    readStart?: boolean; linked?: boolean;
  } = {}): Promise<boolean> {
    const stands = deps.captureCredential?.() ?? (() => true);
    if (!stands()) return false;
    const here = String(deps.selectedChannelId() || "");
    if (ref.channel === here && !ref.message && !ref.thread) {
      deps.setStatus("That link is to this channel.");
      return false;
    }
    const under = linkJumps.top();
    // A jump still under way when another is taken: what it had opened by now is its own.
    if (under && under.landed === null) under.landed = screenLevelsNow();
    // From the call's view nothing is open under the jump: what the channel's view shows is the jump's.
    const jump: NavLinkJump = { spot, below: spot.call ? [] : backLevels(), landed: null };
    const ticket = linkJumps.take(jump);
    scheduleBackSync();
    try {
      if (options.enter) await options.enter();
      if ((!stands() || !linkJumps.current(ticket))) return linkJumps.holds(jump);
      if (ref.channel !== here) {
        arriveOnChannel(ref.channel);
        if (!await linkJumpRead(ref.channel, ticket, ref.message ? () => Boolean(deps.rowHolding(ref.message as string)) : undefined, stands)) return linkJumps.holds(jump);
      }
      const channel = ref.channel;
      const now = channelPlace();
      let place: NavChannelPlace | null = null;
      const want = deps.threading() && ref.message && !(now && now.layout === "two") ? options.view || null : null;
      // `#2080` stay rule (summary taps): All shows every message in place, replies
      // included, so it never switches; the open thread shows its own messages in
      // place; Main shows roots in place and falls back to All (the same global
      // scope) for a reply it cannot show. Opening a thread stays explicit.
      const stayHere = Boolean(options.stay) && !want && Boolean(now && now.layout === "one" &&
        (now.view === "flat" ||
          (now.view === "thread" && ref.thread !== null && String(ref.thread) === String(now.thread ?? ""))));
      if (want === "flat") {
        // All: every message in the order sent, a reply among them, so no thread is opened.
        place = { screen: "main", channel, layout: "one", view: "flat", thread: null, origin: null, side: null };
      } else if (options.stay && !want && now && now.layout === "one" && now.view === "main" && ref.thread && deps.threading()) {
        place = { screen: "main", channel, layout: "one", view: "flat", thread: null, origin: null, side: null };
      } else if (ref.thread && deps.threading() && !stayHere) {
        const origin = want === "main" ? "main"
          : now && now.layout === "one" && (now.view === "main" || now.view === "flat") ? now.view
            : now && now.view === "thread" && (now.origin === "main" || now.origin === "flat") ? now.origin
              : deps.defaultChannelView();
        place = { screen: "main", channel, layout: "one", view: "thread", thread: ref.thread, origin, side: null };
      } else if (want === "main") {
        place = { screen: "main", channel, layout: "one", view: "main", thread: null, origin: null, side: null };
      } else if (ref.message && !stayHere && now && (now.layout === "list" || (now.layout === "one" && now.view === "thread"))) {
        // `#3225`: never where the stay rule already answered. A thread's own
        // message is excluded from the thread branch above *because* the jump
        // stays, and without this guard it fell through to here and opened the
        // view the thread was opened from — All, with the summary re-scoped away.
        // A root message is on the channel's own timeline: the view a thread was opened from, or the
        // channel's own, where the thread list or a thread cannot show it.
        const view = now.layout === "one" && (now.origin === "main" || now.origin === "flat") ? now.origin : deps.defaultChannelView();
        place = { screen: "main", channel, layout: "one", view: view === "flat" ? "flat" : "main", thread: null, origin: null, side: null };
      }
      if (place) {
        arriveAtPlace(place);
        if (!await linkJumpRead(channel, ticket, ref.message ? () => Boolean(deps.rowHolding(ref.message as string)) : undefined, stands)) return linkJumps.holds(jump);
      }
      if (!ref.message) {
        if (options.linked !== false) {
          deps.setStatus(ref.thread ? "Here is the linked thread." : `Here is #${deps.channelLabel(channel)}.`);
        }
        return linkJumps.holds(jump);
      }
      const name = deps.providerNameOf(channel);
      deepLinks.setFocus({ provider: String(name || ref.service).toLowerCase(), channel, message: ref.message, thread: ref.thread });
      const target = ref.message;
      // `#1959`: whether the reader was active is the tap's fact, taken
      // before the walk; a read the walk itself ends must not revive it.
      const readerWasActive = deps.readerActive ? deps.readerActive() : false;
      const tapAt = deps.nowMs ? deps.nowMs() : Date.now();
      let landed = false;
      // A Back while the walk looks further back ends it: nothing lands over the place put back.
      await deps.seekMessage(target, () => {
        const ok = stands() && linkJumps.current(ticket) && landOnDeepLink(target, options.center !== false, options.linked !== false);
        if (ok) landed = true;
        return ok;
      },
        () => stands() && linkJumps.current(ticket) && seekOpensAll(target, ref.thread));
      if (stands() && linkJumps.current(ticket) && !deps.rowHolding(target)) deepLinks.setFocus(null);
      // `#2080` landed-or-reason: no bubble landed, so say why, persistently.
      if (stands() && linkJumps.current(ticket) && !landed && !deps.rowHolding(target)) showLinkFailure(target);
      // `#1959 vibe-talk-reader-one-click-jump`: the landing above has
      // expanded the row and put its top on screen (revealRow re-asserts
      // while the Discuss sheet settles); now, with no second tap, start
      // reading that message from its start.
      if (options.readStart !== false && shouldStartReadingAfterJump({
        readerActive: readerWasActive, messageId: target, landed,
        current: stands() && linkJumps.current(ticket),
      }) && deps.startReadingMessage) {
        deps.startReadingMessage(target);
        if (deps.noteReadJump) {
          deps.noteReadJump({ id: target, ms: (deps.nowMs ? deps.nowMs() : Date.now()) - tapAt });
        }
      }
    } finally {
      // Landed, or given up: what is open now is the jump's, and what opens after is over it.
      if (jump.landed === null && linkJumps.holds(jump)) {
        jump.landed = screenLevelsNow();
        scheduleBackSync();
      }
    }
    return linkJumps.holds(jump);
  }

  /** Undo the last jump: its level goes at once, and the reader is put back where they were. */
  function returnFromLinkJump(): void {
    const jump = linkJumps.undo();
    if (!jump) return;
    // A walk the jump's seek is still making is over: its next step finds another ticket.
    deps.bumpReplyJump();
    // ...and so is what its landing still does on its own (`#2261`): the landing's
    // re-assert would put the row the reader is leaving back on screen over the place
    // the return puts back, one frame after it. Ended now, in the tap's own task,
    // before any wait the return makes; the jump landed in the left column.
    if (deps.leaveLanding) {
      deps.inColumn(deps.mainColumn(), () => deps.leaveLanding?.());
      // ...and a jump that landed where it was tapped, in the right column (`#2273`), ends there too.
      if (jump.spot.column === "side" && deps.sideShowing()) deps.inColumn(deps.sideColumn(), () => deps.leaveLanding?.());
    }
    // `#2815`: the floating quick reply belongs to the place being left; its words stay kept as
    // its draft, and the chip offers it again from the restored spot.
    deps.closeQuickReply();
    // `#2884`: the jump a jump taken during the return would stand over, so a list reopening sees it.
    const under = linkJumps.top();
    linkJumps.returnStarted();
    void deps.guardQuietly(returnToLinkSpot)(jump.spot).finally(() => {
      linkJumps.returnEnded();
      scheduleBackSync();
      // Focus stranded in a box the return hid settles on the restored list; a shown text field
      // keeps its focus, as `settleFocus` decides everywhere.
      deps.settleFocus();
      // `#2884 vibe-talk-scheduled-send-and-drafts-list`: a jump taken from the Drafts list comes
      // back to the list, over the spot just put back, unless another jump was taken meanwhile.
      if (jump.spot.drafts && linkJumps.top() === under) {
        deps.reopenDraftsList?.();
        scheduleBackSync();
      }
    });
  }

  /**
   * Put the reader back on `spot`: its channel, its place, and the message their eye was on, at the
   * same height — walked back to if it is no longer in the list, as a link's message is.
   */
  async function returnToLinkSpot(spot: NavLinkSpot): Promise<void> {
    const stands = deps.captureCredential?.() ?? (() => true);
    if (!stands()) return;
    const ticket = linkJumps.nextTicket();
    // A jump from the Documents list goes back to it, at its scroll place (kept per view).
    if (spot.docs) {
      if (deps.screens().screen() !== "main" || deps.screens().view() === "docs") return;
      deps.settleUiState();
      showView("docs");
      deps.stopDiscordPolling();
      deps.setStatus("Back on the Documents list.");
      return;
    }
    // `#580 open-in-chat-jump`. A jump from the call's view goes back to it, where the reader was.
    if (spot.call) {
      if (deps.screens().screen() !== "main" || deps.screens().view() === "voice") return;
      deps.settleUiState();
      showView("voice");
      deps.stopDiscordPolling();
      deps.setStatus("Back on the call's view.");
      return;
    }
    const place = spot.place;
    if (!place || deps.screens().screen() !== "main") return;
    // `#1082 documents-back-chain`. A jump into a document comes back from the
    // Documents view: close its chain (each close is one step, so close until
    // none is open), put the channel's view back up, and read the channel it
    // names where it is already the chosen one, as a jump entering it does.
    if (deps.screens().view() === "docs") {
      for (let step = 0; step < 16 && deps.documentOpen(); step += 1) deps.closeDocument();
      deps.settleUiState();
      showView("discord");
      if (String(deps.selectedChannelId() || "") === place.channel) {
        await readEnteredChannel(deps.viewRestored());
      }
    } else if (deps.screens().view() !== "discord") return;
    if (!stands() || !deps.channels().some((channel) => String(channel.id) === place.channel)) return;
    // `#3205`: Back's anchor drawn, in the column it will be put back in, ends either wait.
    const anchorDrawn = spot.anchor && !spot.pinned ? (): boolean => deps.inColumn(
      spot.column === "side" && deps.sideShowing() ? deps.sideColumn() : deps.mainColumn(),
      () => [...deps.visibleList().children].some((candidate) =>
        candidate.getAttribute("data-context-id") === spot.anchor || deps.idsOf(candidate as HTMLElement).includes(String(spot.anchor)))) : undefined;
    if (String(deps.selectedChannelId()) !== place.channel) {
      arriveOnChannel(place.channel);
      if (!await linkJumpRead(place.channel, ticket, anchorDrawn, stands)) return;
    }
    arriveAtPlace(place);
    if (!await linkJumpRead(place.channel, ticket, anchorDrawn, stands)) return;
    deepLinks.setFocus(spot.focus);
    syncDeepLinkAddress();
    const column = spot.column === "side" && deps.sideShowing() ? deps.sideColumn() : deps.mainColumn();
    restoreMark(spot);
    const put = (): boolean => deps.inColumn(column, () => putBackOnSpot(spot));
    if (spot.pinned || !spot.anchor) {
      if (spot.pinned) deps.inColumn(column, deps.scrollToNewest);
      deps.setStatus("Back where you were.");
      return;
    }
    if (put()) return;
    const anchor = spot.anchor;
    await deps.inColumn(column, () => deps.seekMessage(anchor, () => stands() && linkJumps.current(ticket) && putBackOnSpot(spot),
      () => deps.threading() && deps.selection().view !== "flat" && deps.answeredElsewhere(anchor)));
  }

  /** Put the row `spot` names at the height it was, in the column being worked on; false when it is not drawn. */
  function putBackOnSpot(spot: NavLinkSpot): boolean {
    const row = [...deps.visibleList().children].find((candidate) =>
      candidate.getAttribute("data-context-id") === spot.anchor || deps.idsOf(candidate as HTMLElement).includes(String(spot.anchor)));
    if (!row) return false;
    deps.restoreScroll({ pinned: false, anchor: row as HTMLElement, top: deps.listPlaceTop(el("scroll-area")) + spot.offset });
    deps.setStatus("Back where you were.");
    return true;
  }

  // --- entering a channel, and changing it -----------------------------------------------------

  /** The mode button, pressed: open or close its popup, changing no mode (`#3359`). */
  function pressViewSwitch(): void {
    // The selector owns the popup and, through `chooseMajorView`, each mode's entry
    // work once a row is chosen: entering the channel re-reads it (keeping the
    // position on a return), and any other pane stops its polling.
    deps.toggleModePopup();
  }

  /** Read the channel just entered, and keep reading it while it stays on screen. */
  function readEnteredChannel(keepPosition: boolean): Promise<void> {
    return deps.guardQuietly(async () => {
      let refused = false;
      // This entry's own capture (`#3469`), asked in the `finally`
      // too: a capture that notices a swap here ends the entry,
      // since reading on would read under the unproved replacement
      // the forget just claimed the screen for.
      const stands = deps.captureCredential?.() ?? (() => true);
      if (!stands()) return;
      try {
        // A return finds the channel's store as it was left, so it asks only for what changed.
        const since = deps.readsStarted();
        const read = await deps.loadDiscord(keepPosition ? { keepPosition: true, reason: "visible" } : { reason: "enter" });
        // The screen wasn't the token's: the forget's recovery owns the next
        // read, side column and poll included (`#3469` fold).
        if (!read) { refused = true; return; }
        // ...and the right column's thread, or its list of threads. `#229 desktop-two-column`.
        // Its boolean counts as Main's does (`#3469`): a side read that
        // met the swap mustn't leave the `finally` re-arming the poll.
        if (!(await deps.readSideColumn(keepPosition ? "visible" : "enter", since))) refused = true;
      } catch (error) {
        // As the poll's own refusal (`#3469` fold): a credential the read just
        // lost stopped the poll in its forget, and arming it here would undo
        // that stop behind the clear. A scoped failure still polls.
        const failure = error as { refusal?: unknown; credentialStale?: unknown } | null;
        if (failure && (failure.refusal === "invalid" || failure.credentialStale)) refused = true;
        throw error;
      } finally {
        // Armed after an ordinary failure too: offline is exactly when the reader needs the page to try again.
        if (deps.screens().view() === "discord" && !refused && stands()) {
          deps.scheduleDiscordPoll();
        }
      }
    })();
  }
  // Both wrapped in a lambda rather than passed straight through: a DOM listener is handed the
  // EVENT as its first argument, and `loadDiscord`'s first argument is its options object. Reading
  // `keepPosition` off a MouseEvent happens to answer false, which is the right answer by accident
  // and stops being right the moment another option is added.
  //
  // Refresh keeps your place. It is a re-read of the channel you are already looking at, and being
  // thrown to the bottom of it is the same defect as a background poll doing so — the fact that you
  // asked for fresh messages is not a request to stop reading the one in front of you. A reader who
  // was at the bottom still follows, which is the case where "keep my place" and "show me the
  // newest" are the same instruction.
  // Changing channel is not a re-read; it is a different history, and its bottom is where to start.
  // The walk back resets with it: a cursor from one channel means nothing in another, and carrying
  // one across would ask the server to step back from a message that is not there.
  function changeSelectedChannel(): Promise<void> {
    // From the left column, whichever column the key that asked for it was in. `#229 desktop-two-column`.
    if (deps.inSide()) return deps.inColumn(deps.mainColumn(), changeSelectedChannel);
    // One capture for the change (`#3469`): offering hues, hydrating,
    // ensuring pins and starting the stream can each capture and
    // forget nested here, and no later step — the stream, the first
    // read — goes out under the unproved replacement.
    const stands = deps.captureCredential?.() ?? (() => true);
    if (!stands()) return Promise.resolve();
    // `#3505 reader-exact-resume`: a message read belongs to the channel being left, so it's
    // shelved held at its exact place before that channel's rows go — it used to play on over
    // the new channel, and its kept place was filed under whichever channel the tick found.
    // Coming back cues it again where its message is drawn, within the place's age.
    deps.readAloudOwner().shelveReader?.();
    noteDeepLinkReaderMove();
    // `#277 reply-in-column`. A reply open in a column answers a message of the channel being left.
    deps.putDockedReplyAway();
    // `#215 reply-coalesce`. Gathered replies belong to the channel they were gathered in, whose rows
    // are about to go — and so does a tap on an arrow still waiting to jump, which would otherwise walk
    // this channel's history for a message of the last one.
    deps.gatherState().gathered = null;
    deps.listState().rowsGathered = false;
    deps.dropReplyArrowTap();
    deps.applyChannelProvider();
    // This window's, and the one a new window opens on. `#265 window-channel-memory`.
    deps.rememberActiveChannel(true);
    deps.rememberChannelDraft();
    // `#205 channel-view-memory`. Another channel opens in the view the reader chose there, and in ITS
    // default — All where it has threads — when they chose none: a choice made in the last channel is
    // that channel's, and it waits there for the reader to come back. The first read is the view's.
    deps.settleUiState();
    deps.openChannelView();
    deps.forgetThreadPresence();
    deps.timelineRows().messages = [];
    deps.timelineRows().threads = [];
    deps.clearChannelContexts();
    // `#396 thread-color-memory`. The channel's own colours, as this device last drew them.
    deps.restoreThreadHues(deps.selectedChannelId());
    // `#427 server-thread-hues`: and offered to the server, as at sign-in — issued before this
    // channel's first read below, not awaited by it.
    void deps.seedServerThreadHues(deps.selectedChannelId());
    el("thread-list").replaceChildren();
    deps.restoreChannelComposer();
    deps.olderPages().moreAbove = false;
    deps.olderPages().cursor = null;
    deps.payReadCursor();
    deps.listState().newestId = null;
    el("discord-log").replaceChildren();
    // The summary goes with the rows it is about. It is written only inside `loadDiscord`, which
    // THROWS when the read fails — so leaving it standing means a failed change of channel shows
    // the previous channel's name and a count of messages that are no longer on the screen, which
    // is the most confident possible way of being wrong.
    el("channel-summary").replaceChildren();
    deps.renderOlderControl();
    deps.loadState().freshAt = 0;
    deps.loadState().freshness = "fresh";
    // `#18 offline-message-cache`. The new channel as this device last saw it, until the read below
    // answers — which then merges into those rows rather than replacing them.
    if (!stands()) return Promise.resolve();
    const saved = deps.hydrateChannelScope();
    if (!stands()) return Promise.resolve();
    deps.renderChannelFreshness();
    if (saved) deps.scrollToNewest();
    deps.saveUiState();
    // `#206 pin-message`. Under the Pinned filter the new channel's pins are what the reader is about
    // to look at, so they are read now rather than after its first read reports their revision.
    if (deps.pinsOnly()) {
      deps.ensurePins();
      deps.renderChannelRows();
    }
    // `#229 desktop-two-column`. The right column shows this channel's thread selected earlier in
    // the session, or its cards; and a channel without threads is one column.
    if (!stands()) return Promise.resolve();
    deps.resetSideColumn(true);
    deps.renderColumns();
    // A stream follows ONE channel, and a cursor from the old one means nothing in the new one —
    // the same reason the walk-back cursor is dropped two lines above.
    if (!stands()) return Promise.resolve();
    deps.startChannelStream(deps.selectedChannelId());
    if (!stands()) return Promise.resolve();
    // Nothing reads behind this one, so its answer isn't this caller's.
    return deps.loadDiscord(saved && deps.screens().view() === "discord" ? { keepPosition: true, reason: "enter" } : { reason: "enter" }).then(() => {});
  }

  function showView(name: string): void {
    // `#277 reply-in-column`. The call's view is one list, with no column for a reply to be open in.
    if (name !== "discord") deps.putDockedReplyAway();
    // Written down BEFORE the panes swap, because after that the scroll position belongs to
    // whichever pane is now up and says nothing about where the reader was.
    const leaving = deps.screens().view();
    if (leaving && leaving !== name) {
      const area = el("scroll-area");
      deps.viewScroll().leave(leaving, { top: area.scrollTop, atNewest: deps.atBottom(area) });
      if (leaving === "discord") deps.setViewMark(leaving, deps.captureScroll());
      // ...and, leaving the channel, the message the reader was on, for a reopen. `#189 restore-ui-state`.
      if (leaving === "discord") deps.holdChannelPlace();
    }
    deps.screens().setView(name);
    // `#2283 vibe-talk-root-has-rules`. Which pane is up, on the root beside the panes' own
    // `hidden` below: the stylesheet keys the dock, the header and the Documents chrome off
    // this one fact instead of re-searching the whole document for the pane on every toggle.
    const root = deps.root?.();
    if (root && root.getAttribute("data-pane") !== name) root.setAttribute("data-pane", name);
    el("pane-voice").hidden = name !== "voice";
    el("pane-discord").hidden = name !== "discord";
    el("pane-docs").hidden = name !== "docs";
    el("docs-fetch").hidden = name !== "docs";
    el("docs-filter-bar").hidden = name !== "docs";
    el("docs-starred-toggle").hidden = name !== "docs";
    el("docs-downloaded-toggle").hidden = name !== "docs";
    // `#269 approval-card-inline`. A waiting draft is the next message of the list now on screen, put
    // there BEFORE the place in that list is restored, which counts it.
    deps.placePostCard();
    const discord = name === "discord";
    // The selector says the mode on the button (`#3359`), Transcripts included where its
    // view stands in the channel pane; the stylesheet lights Voice from `data-mode`
    // (`#845 voice-toggle-colours`).
    deps.syncDocumentsSelector();
    // The same selector in the same place (`#3417`): Documents shows its
    // scope with All channels, and every other view gets the channel
    // being read back, a Back to the list included — that return isn't
    // a switch, so the scope it left is the scope standing there.
    deps.syncDocumentsChannelPicker?.(name);
    deps.syncDiscussView();
    // Both panes share ONE scroll container, so a switch swaps the content out from under a
    // scrollTop that belonged to the other pane. On a FIRST entry, landing on the newest message is
    // right and landing at the top is badly wrong: arriving at the top of a long channel means
    // scrolling past everything already read to reach the thing you opened it for.
    //
    // On every entry AFTER that, it is the reader's place, and throwing it away is the same defect
    // one level up. A glance at the transcript and back should not cost forty messages of scrolling.
    //
    // ...unless the place they left was THE NEWEST LINE, which is an instruction rather than an
    // offset: turns can land in the transcript while the reader is over on the channel, and putting
    // them back at the number the bottom used to be is the same "your place moved" defect wearing the
    // fix's clothes. See `viewScroll`.
    const top = deps.viewScroll().enter(name);
    const returning = top !== null;
    if (returning) {
      const mark = name === "discord" ? deps.viewMark(name) : undefined;
      if (mark && mark.anchor) deps.restoreScroll(mark);
      else deps.toPosition(el("scroll-area"), top);
    } else {
      deps.scrollToNewest();
    }
    // Only when the reader really was taken to the newest message. Clearing it on a RETURN would
    // hide a chip that is pointing at something they have not seen.
    if (!returning) {
      deps.forgetJumpNewest(name);
    }
    // Told to the caller (`viewScroll.restored()`, kept by `enter` above), because restoring the position
    // here is only half of it: entering the channel also RE-READS it, and a read that does not know it is a
    // return settles to the newest message and undoes this immediately. See the view-switch handler.
    // The chips belong to the list you are looking at, and you are now looking at a different one.
    deps.renderScrollTools();
    deps.renderChannelFreshness();
    // A channel word ("fetching the channel…") is not the Documents reader's news.
    if (name === "docs") deps.dismissStatus();
    // Leaving the channel takes the sound with it: audio that goes on playing over the transcript
    // is audio the reader cannot see the source of, on a list where the next thing it does is
    // archive a message. `#3505 reader-exact-resume`: the place stays, though. A document link
    // tapped with partial attention is the owner's accident, and Documents and Voice both shelve
    // a message read held at its exact paragraph and sentence — shelved before the mode goes,
    // since the record carries it — so Back finds the reader just where it was, except paused.
    // `#1039 documents-read-parity`: kind-aware still. Entering Documents keeps a document read
    // — that view is its source; entering the channel or the call stops a document read, whose
    // strip and source are the reader's, and a shelved message read under it survives that stop.
    const readOwner = deps.readAloudOwner();
    const nowReading = readOwner.nowPlaying;
    const documentReading = Boolean(
      (nowReading && nowReading.kind === "document") ||
      (!nowReading && typeof readOwner.pendingRead === "string" && readOwner.pendingRead.startsWith("doc:")));
    if (!discord) {
      if (name !== "docs" || !documentReading) {
        if (!readOwner.shelveReader?.()) readOwner.stopReading();
      }
      readOwner.readingMode = false;
    } else if (documentReading) {
      readOwner.stopReading();
    }
    // Read replaces Talk in this view, so the control pane has to be re-decided on every switch.
    deps.renderCallControls();
    // ...and so does the channel picker, which is a member of the bar now rather than a row at the
    // top of the scrollback. LAST, and after `currentView` is set, for the same reason `showScreen`
    // ends this way: the bar decides what it shows from the view that is now up. `#83
    // channel-selector-in-bar`.
    deps.renderControlBar();
    deps.renderChannelNavigation();
    // `#229 desktop-two-column`. One column or two is the channel's layout.
    deps.renderColumns();
    // `#245 done-feedback`. The chips stand on the channel's message box, which only the channel has.
    deps.placeChipsOverComposer();
    // The call's controls (Sound, Clear, Talk) are not the Documents view's.
    // `#1505 documents-read-controls-highlight-tap`, widened by
    // `#1515 page-update-reload-loses-controls`: while the Documents
    // reader is open the pane stays, so its Read is the reader's transport
    // in every reader state — a standing read's Pause included, and the
    // first Read after a reload included (a read cannot survive one, so
    // gating on it left the reopened reader with no bar at all).
    if (deps.screens().screen() === "main") el("control-pane").hidden = name === "docs" && !documentReading && !deps.documentOpen();
    deps.saveUiState();
    // `#224 keyboard-shortcuts`. The list on screen takes the focus, so that the scroll keys move it.
    // Above all off the view switch: left holding the focus from the click that pressed it, it took
    // the next Space as another press and switched straight back. Only on the main screen: a view
    // changed behind Settings must not take the focus from the control the reader is on there.
    if (leaving !== name && deps.screens().screen() === "main") deps.settleFocus();
    // `#3505`: the channel is up, its rows and place restored, so a reader shelved on the way
    // out cues itself held where it left off. A message this view doesn't draw waits for the
    // reading that lands behind it, as a reload's does.
    if (discord) readOwner.tryRestoreReader?.();
    // `#304 back-gesture-in-app`. The call's view waits in front of whatever the channel had open.
    scheduleBackSync();
  }

  return {
    backStack, visits, deepLinks, linkJumps,
    backHistory, historyIndex, mayPushHistory, openMenus, closeOpenMenu, backLevels, screenLevelsNow,
    closeSideByX, closeBackLevel, scheduleBackSync, onBackPop, startBackStack,
    channelPlace, currentPlace, notePlace, channelPlaceShowable, placeShowable, showChannelPlace,
    showPlace, placeFromKeyboard,
    noteDeepLinkReaderMove, deepLinkReaderMoved, deepLinkRefOf, deepLinkFromAddress, deepLinkFor,
    syncDeepLinkAddress, linkedRowShown, landOnDeepLink, waitForDeepLink, applyDeepLink, copyDeepLink,
    keepsInApp, messageLinkLabel, wireMessageLinks, onMessageLinkTap, linkJumpSpot, withLinkJumps,
    arriveOnChannel, arriveAtPlace, jumpToDocumentLink, documentBack, jumpToMessageLink, jumpToDrawnMessage, jumpToThread, jumpToChannel, jumpToMessageInPlace, jumpToMessageInView, jumpToSentMessage, jumpFromPopout, jumpToGotoRef,
    showStaleLinkFailure, returnFromLinkJump, putBackOnSpot, pressViewSwitch, readEnteredChannel, changeSelectedChannel, showView,
  };
}
