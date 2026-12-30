// Two columns on a desk (`#229 desktop-two-column`, `#281 view-keys`, `#261
// two-column-connectors`, `#269 approval-card-inline`, `#280 scroll-stability`, `#298
// thread-card-header`, `#304 back-gesture-in-app`, `#314 reply-focus-flake`, `#338
// column-overscroll`, `#410 inline-reply-editor`, `#419 threads-view-main-messages`, `#262
// search-load-older`; `#624 voice-page-modularity`, moved from the legacy script into
// view/channel for the plan's step 17): which column the code is working on, what layout is
// on screen (one column, the thread list, or two), going into and out of each, and what the
// right column shows. Esc on the thread list, opening a thread from it and leaving it
// (threadListBack, openThreadFromList, leaveThreadList) stay the page's until entering a
// thread's move takes them. The columns, the store, the cards and everything the layout
// walks are handed in; the words are the page's.

import type { ReaderCarry } from "./channelviews.ts";

/** What the layout last chose was chosen from, for Esc on the thread list (`ListBefore`). */
export interface ListBefore {
  readonly layout: string;
  readonly columns?: unknown;
  readonly channel?: string;
  readonly view?: string;
  readonly thread?: string | null;
  readonly origin?: string | null;
}

/** The layout choice, as the two columns read it (`createLayoutChoice`). */
export interface LayoutChoiceLike {
  chosen(): LayoutName;
  beforeColumns(): LayoutName;
  choose(layout: LayoutName): void;
  noteListBefore(fn: () => { layout: "one"; channel: string; view: string; thread: string | null; origin: string | null } | null): void;
  listBefore(): ListBefore;
  restoreBeforeColumns(columns: unknown): void;
}

/** What the layout shows, as the two columns read it (`createLayoutShown`). */
export interface LayoutShownLike {
  sideUp(): boolean;
  threadList(): boolean;
  columns(): boolean;
  layout(): LayoutName;
  noteFit(fit: boolean): boolean;
  takeListCards(): CardsPlace | null;
  takeLeftColumn(): LeftPlace | null;
  holdListCards(place: CardsPlace): void;
  holdLeftColumn(place: LeftPlace): void;
  holdListPlace(place: ListPlace | null): void;
  askOneColumn(target: OneColumnView): void;
  takeOneColumn(): OneColumnView | null;
  whileRestoring<T>(fn: () => T): T;
  setColumns(on: boolean): void;
  setThreadList(on: boolean): void;
}

/** One column, the thread list, or two (`#281 view-keys`). */
export type LayoutName = "one" | "list" | "two";

/** The one-column view asked for with a layout. */
export interface OneColumnView {
  view: string;
  thread: string | null;
  summary: unknown;
  origin: string | null;
}

/** Where the reader of the left column is (`readerPlace`), as the layout keeps it. */
export interface ReaderPlace {
  pinned: boolean;
  seen: readonly { ids: readonly string[]; top: number }[];
  card?: unknown;
}

/** Where the reader of the left column is, and the view it was read in. */
export interface LeftColumnPlace {
  place: ReaderPlace;
  view: string;
  channel: string;
}

type ListPlace = { place: ReaderPlace; view: string; channel: string };
type CardsPlace = { place: { newest: boolean; id: string | null; offset: number }; placed: { newest: boolean; id: string | null; offset: number } | null; channel: string };
type LeftPlace = { left: LeftColumnPlace; placed: LeftColumnPlace; from: "one" | "two" };

/** A column of the two, as the layout works on it. */
export interface LayoutColumn {
  name: string;
  mode?: string;
}

/** The reply open in a column, as leaving two columns reads it. */
export interface LayoutReplyState {
  docked: boolean;
  target: { id: unknown } | null;
  pending: { id?: string; ready: boolean; typing: boolean } | null;
  focusTaken: boolean;
}

/** What the two-columns layout is handed by the page. */
export interface TwoColumnsDependencies {
  el(id: string): HTMLElement;
  leftEl(id: string): HTMLElement;
  mainColumn(): LayoutColumn;
  sideColumn(): LayoutColumn;
  activeColumn(): LayoutColumn;
  columnSide(): boolean;
  useColumn(column: LayoutColumn): void;
  inColumn<T>(column: unknown, act: () => T): T;
  screen(): string;
  view(): string;
  /** Whether Transcripts stands over the channel (`#3359`), covering the thread list whole where that is the layout. */
  transcriptsOpen(): boolean;
  /** Whether this window draws two columns now, whatever screen is up (`--two-columns-fit`, `#3359`). */
  columnsFitNow(): boolean;
  threading(): boolean;
  selectedChannelId(): unknown;
  selection(): { view: string; threadId: string | null; thread: unknown; origin: string | null };
  channelCanon(): { channel: string; scope: unknown; threads: readonly { id: unknown }[] };
  layoutChoice: LayoutChoiceLike;
  layoutShown: LayoutShownLike;
  settleFocus(): void;
  setStatus(text: string): void;
  noteDeepLinkReaderMove(): void;
  guardQuietly(fn: (...args: never[]) => unknown): (...args: never[]) => unknown;
  renderThreadSelect(): void;
  scheduleColumnLinks(): void;
  scheduleBackSync(): void;
  cardAnchor(): CardsPlace["place"] | null;
  renderSideCards(): void;
  readerPlace(): ReaderPlace;
  keepReaderPlace(place: ReaderPlace): boolean;
  changeChannelView(view: string, thread?: string | null, summary?: unknown, origin?: string | null, place?: ReaderPlace | null): unknown;
  viewOnScreen(): OneColumnView | null;
  rememberView(view: OneColumnView): void;
  settleUiState(): void;
  saveUiState(): void;
  configApplied(): boolean;
  hydrateChannelScope(): void;
  restoreChannelComposer(): void;
  selectSideThread(id: string, summary: unknown): unknown;
  /**
   * `#1838`/`#3505`: the read in progress and taking it up again, for a
   * thread that moves to the right column as two columns come up.
   * Optional: a page or test without a reader carries nothing.
   */
  readerSnapshot?(): ReaderCarry | null;
  /** `#3469`: the credential the widening carry belongs to, as the view switch takes it. Optional for doubles. */
  captureCredential?(): () => boolean;
  resumeReader?(snapshot: ReaderCarry): boolean;
  stopReading?(): void;
  shelveReaderCarry?(snapshot: ReaderCarry): void;
  setReadingMode?(on: boolean): void;
  readingMode?(): boolean;
  /** Any read standing or pending, a document's included: a snapshot
   * can't say that, since it answers null for a document read. */
  readerBusy?(): boolean;
  showSideList(): void;
  renderSearchInAll(): void;
  refreshSearchCount(): void;
  closeReply(options?: unknown): void;
  replyState(): LayoutReplyState;
  nodeWithin(area: HTMLElement, node: unknown): boolean;
  focusLost(): boolean;
  endSearchWalk(column: LayoutColumn): void;
  endRepliesWalk(): void;
  dropReplyArrowTap(): void;
  putRepliesBack(): void;
  rememberChannelDraft(): void;
  rememberChannelContext(): void;
  /** False where a standing hold suppressed the ask (`#3359` review). */
  reopenPendingReply(options?: { emptyBoxLetsGo?: boolean; destinationDrawn?: boolean }): boolean;
  /** Two columns held through their whole entry, remembered thread included. */
  holdingPendingReply<T>(act: () => T): T;
  renderMainToggle(): void;
  renderOrderToggle(): void;
  placeMainCard(): void;
  renderUnpackToggle(): void;
  renderRepliesSearch(): void;
  noteLinkedSelection(): void;
  closeOverscroll(): void;
  renderSideFreshness(): void;
  setTextIfChanged(el: HTMLElement, text: string): void;
  nameSideRegion(name: string): void;
  paintThreadCard(el: HTMLElement, choice: unknown, tally: unknown): void;
  replyTally(): unknown;
  knownThreadChoice(id: string, fallback: unknown): unknown;
  openThreadChoice(): unknown;
  threadName(choice: unknown, limit: number): string;
  threadStillKnown(id: string): boolean;
  defaultChannelView(): string;
  openingChannelView(): OneColumnView;
  followIfPinned(pinned: boolean, slack: number, view: string): void;
  scrollToNewest(): void;
  pinsView(): { only: boolean };
  leaveThreadList(next: LayoutName): unknown;
  catchUpHeldView(): boolean;
  readFilterKeeps(): (message: { id: unknown }) => boolean;
  settleAfterRead(messages: readonly { id: unknown }[], options: unknown): void;
  timelineRows(): { messages: readonly { id: unknown }[] };
  hiddenEmpty(message: { id: unknown }): boolean;
  hidingRead(): boolean;
  channelReadPosition(area: HTMLElement): object;
  syncUnreadReplies(): void;
  placeCardAnchor(place: CardsPlace["place"] | null, follow: boolean): boolean;
  cardsPlacedUnderLists(): void;
  sameCardPlace(a: CardsPlace["place"], b: CardsPlace["place"]): boolean;
  liveFollowersMain(): boolean;
  transcriptPlacePostCard(): void;
  transcriptCardShown(): boolean;
  reopenedViewsIncludes(view: string): boolean;
  channelOnScreen(): boolean;
}

/** The two-columns layout, as the page calls it. */
export interface TwoColumns {
  readonly layoutChoice: LayoutChoiceLike;
  readonly layoutShown: LayoutShownLike;
  readonly sideColumnUp: () => boolean;
  threadListOnScreen(): boolean;
  /** Whether the reader can see the thread list: on screen, and Transcripts not covering it (`#3359`). */
  threadListInSight(): boolean;
  /** Whether the reader can see the channel in the column being worked on (`#3359`). */
  channelInSight(): boolean;
  /** Whether the channel will be in sight in that column once the main screen returns (`#3359`). */
  channelInSightOnReturn(): boolean;
  /** Whether an open reply will still stand among cards Transcripts covers once the main screen returns (`#3359`). */
  replyCoveredOnReturn(): boolean;
  readonly sideThreads: Map<string, { id: string; summary: unknown }>;
  sideShowing(): boolean;
  readonly COLUMNS_TOO_NARROW: string;
  inThisColumn<A extends unknown[]>(fn: (...args: A) => unknown): (...args: A) => unknown;
  columnSteps(): { column: LayoutColumn; resume(): void; pause(): void };
  eachColumn(fn: () => unknown): void;
  inOtherColumn(fn: () => unknown): void;
  followInOtherColumn(): void;
  threadListOffered(): boolean;
  columnsOffered(): boolean;
  renderColumnToggle(): void;
  sideHasBox(): boolean;
  toggleHasBox(): boolean;
  /** `#3416`: these answer with the opening a layout change started, where one did. */
  renderColumns(): unknown;
  moveLayout(now: LayoutName, next: LayoutName, cards?: CardsPlace["place"] | null, left?: LeftColumnPlace | null): unknown;
  leftColumnPlace(): LeftColumnPlace | null;
  keepLeftColumnPlace(left: LeftColumnPlace, back?: LeftColumnPlace | null): void;
  sameLeftPlace(now: LeftColumnPlace, placed: LeftColumnPlace): boolean;
  setLayout(layout: LayoutName, back?: boolean): unknown;
  noteListBefore(): void;
  oneColumnBeforeList(before: ListBefore): OneColumnView;
  columnsFromKeyboard(): boolean;
  toggleColumns(): void;
  chooseView(which: string): void;
  chooseOneColumn(target: OneColumnView): unknown;
  showOneColumnView(target: OneColumnView, record: boolean, place?: ReaderPlace | null): unknown;
  recordViewChoice(): void;
  leftColumnToMain(place?: ReaderPlace | null): void;
  enterColumns(from?: LayoutName, left?: LeftColumnPlace | null): void;
  leaveColumns(next?: LayoutName, left?: LeftColumnPlace | null): (() => void) | null;
  showOneColumnLeft(place?: ReaderPlace | null): unknown;
  enterThreadList(from?: LayoutName, left?: LeftColumnPlace | null): void;
  renderSideMode(): void;
  renderSideColumn(): void;
  sideThreadChoice(): unknown;
}

/** Make the two-columns layout from the page's columns, store and cards. */
export function createTwoColumns(deps: TwoColumnsDependencies): TwoColumns {
  const layoutChoice = deps.layoutChoice;
  const layoutShown = deps.layoutShown;

  // --- two columns on a desk ------------------------------------------------------------------------
  //
  // `#229 desktop-two-column`. The owner, 2026-10-09: he likes the two-column view other chat clients'
  // desktop apps give and uses it a lot, and asked for "a layout button that toggles between single
  // column and double column. When in double column the thread selector greys out because it has a
  // fixed view where main is in the left column and the right column contains the messages from the
  // selected thread. When no thread is selected it contains a list of threads with fixed sized ~3
  // line previews of the 1st message text in EACH thread OR (even better) the 'descriptive-slug: short
  // description from summarization' ... We already have a button for clicking on a message to go into
  // the thread containing it. So we can use that to 'select' different threads from the left column
  // view. We need a button on the right hand side thread column to 'exit' (deselect) the thread and go
  // back to the list."
  //
  // WHERE. Only on a desk (the desktop block of web/voice.css: a fine pointer) in a window at least
  // 1000px wide. At 1000px each column is about 490px, which after a row's insets is about 45
  // characters: the narrowest reading width the width setting itself allows. Narrower than that, one
  // of the two columns would be narrower than the page lets a reader make its only column, so the
  // button is not offered and a window narrowed below it shows one column, keeping the choice for
  // when it is wide again. A phone never sees any of it. The stylesheet decides all of that, and the
  // script asks it, by whether the right column has a box (`renderColumns`): `voice.js` reads no media
  // query and no user agent, which the page suite holds it to.
  //
  // WHAT EACH COLUMN SHOWS. The left is Main, always. (The view picker greyed out here until `#281
  // view-keys` made two columns one of its four views.) The right is the thread selected, read and drawn exactly as a thread is in
  // one column (read modes, the landing on its first unread, reply arrows, reactions, Done, pins, the
  // walk back and its own composer at its foot), with a heading naming it and an X that deselects it.
  // With none selected it is a card per thread: "display_name: summary" where the summariser has named the thread and summed it up, else the
  // text of its first message, three lines at most.
  //
  // SELECTING. Every way into a thread selects it on the right instead of leaving Main: its Thread(N)
  // tag, the "N unread" on a root, the root's "N replies" (which in one column gathers the replies
  // under the root, and here would show them twice, side by side), the view picker, and a card. A
  // plain tap on a message does not: a tap folds and unfolds it, and replacing the right column on
  // every fold would throw away the reader's place in the thread they are reading.
  //
  // THE FILTERS. One search bar, so the search and the Links filter apply to both columns and the
  // count speaks for both: a filter that silently skipped half the screen is the defect `#129` names
  // for the Threads tab. The Pinned filter is a list of the channel's pins, and stands in for the left
  // column's list, as it does in one column. One read mode, for both.
  //
  // THE COST. No timer of its own. The poll that reads Main reads the thread on the right behind it:
  // two different views, one delta each, never the same view twice; with the cards up it asks for the
  // thread list, at most once a minute (`refreshThreadDirectory`). A refresh that brings nothing draws
  // nothing in either column. A live reply in the thread on the right is read once, as the thread.
  //
  // LEAVING. One column again shows the view last chosen in one column, or the one Ctrl+1 or Ctrl+2 or
  // the picker asked for: in two, the left column is Main by the layout, so nothing here touches that
  // choice. The thread selected on the right is kept per channel for the session, and selected again
  // when two columns come back.
  //
  // THE THREAD LIST. `#281 view-keys`. The owner, 2026-10-13: "Recall I wanted thread list view to be
  // converged with the two-column rendering of threads on the right. TBH I think two column view should
  // just be Cmd-4 as the 4th view." So the thread list (Ctrl+3) IS the right column, on its own across
  // the window — its heading, Unread only, the freshness line, "Older threads…" and the cards, one
  // rendering — and two columns (Ctrl+4) are Main beside it. It is drawn at every width, a phone's
  // included (`data-columns="list"` in web/voice.css), over the left column, which stays Main behind it
  // as it is in two columns, so going from one to the other moves nothing but the left column. A card
  // chosen there opens its thread across the window, one column, and Back from that thread is the list
  // again (`openThreadFromList`); its cards never show a thread themselves.
  //
  // HOW. See `COLUMN_IDS` at the head of this file: the code works on one column at a time, the left
  // one except inside `inColumn`. Everything that starts in the right column gets there first: its
  // rows' controls and its own buttons are bound to it when they are made (`inThisColumn`), the keys
  // by the pane the focus is in, and a read, a step back or a seek that waits comes back to it after
  // each wait (`columnSteps`). What changes in one column and shows in both — a Done, a pin, a mode,
  // a filter — is drawn in each (`eachColumn`).



  /** Whether the right column is on screen: beside Main, or on its own as the thread list. */
  const sideColumnUp = layoutShown.sideUp;

  /**
   * Whether the thread list is what is on screen now: the layout, on the channel of the main screen. It
   * waits behind the call's view and the other screens, as two columns do, and the left column's call
   * pane, its box included, is not covered there.
   */
  const threadListOnScreen = () => layoutShown.threadList() && deps.screen() === "main" && deps.view() === "discord";

  /**
   * Whether the reader can SEE the thread list (`#3359 vibe-talk-mode-popup`). Transcripts is a level
   * over it and covers it whole, the cards staying laid out behind the view, so the list is still
   * there — its history level, Escape's way back to it, and every pass that draws its cards keep
   * `threadListOnScreen`, or a live redraw would draw them as two columns' cards and closing the
   * view would find them wrong. What the reader reaches is another question: the panes the keys move
   * through, the focus, the scroll keys, the message box and the cards' own keys all ask this, so
   * none of them can act on cards nobody can see. On screen and not in sight is the covered list.
   */
  const threadListInSight = () => threadListOnScreen() && !deps.transcriptsOpen();

  /**
   * Whether the reader can SEE the channel in the column being worked on (`#3359`), which is what
   * a key no pane owns must ask about the column its act changes. The row keys funnel through a
   * pane, so a hidden list left them nothing; ←, the thread strip, the bookmark, the fold steps,
   * the read mode, the filters and the search ask the channel directly, and each went on acting
   * on rows Transcripts had hidden — ← even left a hidden thread and moved its history. The
   * column is the whole point, since a blanket Transcripts check would take the right thread's
   * keys away beside the view: the left channel is out of sight under Transcripts or behind the
   * thread list, while the right one is in sight whenever it's drawn and the list isn't covered.
   * The screen isn't asked here, as the callers that care already ask it, and the search chord
   * has to judge the channel under Settings before it leaves Settings for it.
   */
  const channelInSight = (): boolean => {
    if (deps.view() !== "discord") return false;
    if (deps.columnSide()) return sideColumnUp() && !(layoutShown.threadList() && deps.transcriptsOpen());
    return !deps.transcriptsOpen() && !layoutShown.threadList();
  };

  /**
   * Whether the channel will be in sight in this column once the main screen
   * returns (`#3359`). Nothing decides a layout off that screen, so a window
   * resized behind Settings leaves `channelInSight` answering for the layout
   * the visit began with: narrowed, it still named a right thread beside a
   * transcript day that closing Settings wouldn't show, and the search chord
   * closed the screen and searched Transcripts standing alone; widened from
   * the covered list with two columns waiting, it refused cards that were
   * about to come back. The layout asked here is `renderColumns`' own choice
   * (`layoutWanted`), at the window's width now — the stylesheet says that
   * width on the root, since the button and the column it usually answers
   * through are hidden with the screen. Only a key judging a return asks
   * this; everything on the main screen keeps the layout that's up.
   */
  const layoutOnReturn = (): LayoutName => layoutWanted(deps.columnsFitNow(), threadListOffered()) || "one";
  const channelInSightOnReturn = (): boolean => {
    if (deps.view() !== "discord") return false;
    const layout = layoutOnReturn();
    if (deps.columnSide()) return layout === "two" || (layout === "list" && !deps.transcriptsOpen());
    return !deps.transcriptsOpen() && layout !== "list";
  };

  /**
   * Whether the reply open now will leave writing with nowhere in sight to
   * go once the main screen returns (`#3359`). A reply among cards the
   * return still covers is the one box drawn, both columns' own hidden
   * while it stands, so Ctrl+S in Settings or Help over it used to close
   * the screen and only then find that out. The layout the return decides
   * is the one asked, as the search asks it: widened from the covered
   * list with two columns waiting, the cards — the reply among them —
   * come back beside Transcripts and the chord writes there.
   *
   * Two columns up now are the other direction, and they aren't this
   * case however narrow the window has become. Closing the screen moves
   * the layout, and leaving two columns puts a docked reply away as a
   * pending one (`leaveColumns`); no pending reply reopens while no
   * channel is in sight (`reopenPendingReply`), so it waits rather than standing
   * among the covered cards, and the channel's box at Transcripts' foot
   * is there to write in. Refusing on the return's layout alone would
   * have taken that box away from a reader who narrowed beside a day.
   */
  const replyCoveredOnReturn = (): boolean =>
    deps.view() === "discord" && deps.transcriptsOpen() && deps.replyState().docked
    && layoutShown.layout() !== "two" && layoutOnReturn() === "list";

  /**
   * By channel, the thread the right column shows, as `{id, summary}`, for this session: two columns
   * left and come back to, or a channel left and come back to, find it selected again.
   *
   * @type {Map<string, {id: string, summary: any}>}
   */
  const sideThreads = new Map();

  // Working on a column (`useColumn`) and running in one (`inColumn`) are the column work's (above, `#624
  // voice-page-modularity`): the column put aside has been worked on and `left`, the one taken up has not.

  /**
   * `fn`, bound to the column being worked on now: a control made while a column is drawn acts in that
   * column whenever it is pressed. The left column's controls work as they always did.
   *
   * @param {(...args: any[]) => any} fn
   * @returns {(...args: any[]) => any}
   */
  function inThisColumn<A extends unknown[]>(fn: (...args: A) => unknown): (...args: A) => unknown {
    const column = deps.activeColumn();
    return (...args) => deps.inColumn(column, () => fn(...args));
  }

  /**
   * The column an asynchronous step was asked for in, kept across its waits.
   *
   * A wait ends in a later task, and every task starts in the left column, since `inColumn` always puts
   * it back. So a step asked for in the right column that waits — a read, a step back, the seek a
   * reply's arrow makes — would go on in the left one, and draw a thread's page into Main's list. Such a
   * step says `resume()` as the first thing after each wait, which brings its own column back, and
   * `pause()` just before each wait after that and on its way out, which gives whatever runs next the
   * left column again. Before its first wait it is still in the code that called it, in that code's
   * column, and `pause()` leaves it there. Only the `await` of an `async` function's promise, which
   * always waits, may stand between the two.
   */
  function columnSteps(): { column: LayoutColumn; resume(): void; pause(): void } {
    const column = deps.activeColumn();
    let resumed = false;
    return {
      column,
      resume() {
        resumed = true;
        deps.useColumn(column);
      },
      pause() {
        if (resumed) deps.useColumn(deps.mainColumn());
      },
    };
  }

  /** Whether the right column is showing a thread now. */
  const sideShowing = () => layoutShown.columns() && deps.sideColumn().mode === "thread";

  /**
   * Run `fn` in every column showing the channel's messages: the left, and the right while it shows a
   * thread. For what is the same in both — a mode, a filter, a Done, a pin — drawn in each.
   *
   * @param {() => unknown} fn
   */
  function eachColumn(fn: () => unknown): void {
    deps.inColumn(deps.mainColumn(), fn);
    if (sideShowing()) deps.inColumn(deps.sideColumn(), fn);
  }

  /**
   * Run `fn` in the column that is not the one being worked on, when both are showing messages: what
   * one column changed in the channel, caught up in the other.
   *
   * @param {() => unknown} fn
   */
  function inOtherColumn(fn: () => unknown): void {
    if (!sideShowing()) return;
    deps.inColumn(deps.columnSide() ? deps.mainColumn() : deps.sideColumn(), fn);
  }

  /**
   * Bring the other column up to date with the store after something in this one changed it — a read
   * that landed, a reply that arrived — as a refresh of its own would: its rows caught up, the newest
   * line followed or the reader's place kept, and on Main the roots' counts of unread replies redrawn.
   */
  function followInOtherColumn(): void {
    inOtherColumn(() => {
      if (deps.catchUpHeldView()) {
        const keeps = deps.readFilterKeeps();
        deps.settleAfterRead(deps.timelineRows().messages.filter((message) => !deps.hiddenEmpty(message) && (!deps.hidingRead() || keeps(message))),
          { keepPosition: true, area: deps.el("scroll-area"), ...deps.channelReadPosition(deps.el("scroll-area")) });
      } else {
        deps.syncUnreadReplies();
      }
    });
  }

  /**
   * Whether the channel has a list of threads to show: a provider with threads, and a channel that is
   * not itself one thread, which has no others. `#281 view-keys`: what the thread list and two columns
   * are offered by, in the picker and to the keys, on any screen.
   */
  function threadListOffered(): boolean {
    const channel = String(deps.selectedChannelId() || "");
    return deps.threading() && channel !== "" && !(deps.channelCanon().channel === channel && deps.channelCanon().scope);
  }

  /**
   * Whether two columns, or the thread list, are offered now: the channel on the main screen, with a
   * list of threads to show (`threadListOffered`). How wide the window is, and whether this is a desk,
   * the stylesheet decides (`#column-toggle` is drawn only in the desktop block at 1000px and wider).
   */
  function columnsOffered(): boolean {
    return deps.screen() === "main" && deps.view() === "discord" && threadListOffered();
  }

  /** The layout button: whether it is offered, and whether it is pressed. */
  function renderColumnToggle(): void {
    const button = deps.leftEl("column-toggle");
    const offered = columnsOffered();
    if (button.hidden === offered) button.hidden = !offered;
    const chosen = layoutChoice.chosen() === "two";
    button.setAttribute("aria-pressed", chosen ? "true" : "false");
    const title = !chosen ? "Show Main and a thread side by side"
      : layoutChoice.beforeColumns() === "list" ? "Back to the thread list" : "Back to one column";
    if (button.title !== title) button.title = title;
  }

  /** Whether the right column has a box, which only web/voice.css can give it. */
  function sideHasBox(): boolean {
    const side = deps.leftEl("side-column");
    return typeof side.getClientRects === "function" && side.getClientRects().length > 0;
  }

  /** Whether the layout button has a box: whether this window is a desk wide enough for two columns. */
  function toggleHasBox(): boolean {
    const button = deps.leftEl("column-toggle");
    return !button.hidden && typeof button.getClientRects === "function" && button.getClientRects().length > 0;
  }

  /**
   * The layout this window gets, or null for one column: the choice, where
   * the channel offers threads (`offered`), with two columns in a window too
   * narrow for them waiting as the layout they were chosen from — the thread
   * list, or one column — until it is wide enough, the choice kept for then
   * (`#281 view-keys`). `renderColumns` draws it, and a key under Settings
   * judges the return by it (`channelInSightOnReturn`, `#3359`), so the two
   * can't disagree about what closing a screen will show.
   */
  function layoutWanted(fit: boolean, offered: boolean): Exclude<LayoutName, "one"> | null {
    const chosen = layoutChoice.chosen();
    let want = offered && chosen !== "one" ? chosen : null;
    if (want === "two" && !fit) want = layoutChoice.beforeColumns() === "list" ? "list" : null;
    return want;
  }

  /**
   * Decide again what is on screen — one column, the thread list, or two columns — and go into it or
   * out of what was. Asked on the changes that can move the answer — the layout chosen, the window
   * resized, the view, the channel, the screen — and never per scroll: asking whether the right column
   * has a box lays the page out. Off the main screen nothing is decided, so a visit to Settings or
   * Reply comes back to the layout as it was.
   */
  function renderColumns(): unknown {
    // From the left column, whichever column asked, as `setLayout` does
    // (`#3359 vibe-talk-mode-popup`). Everything under here reads the left
    // column's selection and changes its view — `moveLayout`, entering and
    // leaving each layout — and a key under Settings now knows its column,
    // so the key closing Settings after a resize can be the right one's.
    // In that column narrowing put All into the hidden right list and left
    // Main standing, while widening from the list read the thread held on
    // the right as the left column's and selected it again.
    if (deps.columnSide()) return deps.inColumn(deps.mainColumn(), () => renderColumns());
    if (deps.screen() !== "main") return;
    renderColumnToggle();
    const screen = deps.leftEl("screen-main");
    const fit = toggleHasBox();
    const fitChanged = layoutShown.noteFit(fit);
    const want = layoutWanted(fit, columnsOffered());
    // `#280 scroll-stability`. Where the reader is in the cards, read before the layout changes the width
    // they are drawn at: between the thread list and two columns they are kept, and put back there.
    const cards = deps.view() === "discord" && screen.getAttribute("data-columns") !== want ? deps.cardAnchor() : null;
    // `#269 approval-card-inline` x `#280 scroll-stability`. And where the reader of the left column is,
    // read before the layout draws that column at another width (`leftColumnPlace`).
    const left = screen.getAttribute("data-columns") !== want ? leftColumnPlace() : null;
    if (screen.getAttribute("data-columns") !== want) {
      if (want) screen.setAttribute("data-columns", want);
      else screen.removeAttribute("data-columns");
      // `#2283 vibe-talk-root-has-rules`. The same fact on the frame, for the status
      // pill's offset in two columns, which stands outside the screen.
      try {
        const frame = deps.leftEl("frame-body");
        if (want) frame.setAttribute("data-columns", want);
        else frame.removeAttribute("data-columns");
      } catch {
        // A host without the frame keeps the screen's own mark.
      }
    }
    // The call's view is one list. Two columns, or the thread list, wait behind it, as they were.
    let opened: unknown;
    if (deps.view() === "discord") {
      const now = layoutShown.layout();
      const next = want !== null && sideHasBox() ? want : "one";
      if (next !== now) opened = moveLayout(now, next, cards, left);
      else if (fitChanged) deps.renderThreadSelect();
    }
    // `#261 two-column-connectors`. The links between the columns, drawn or taken away with them.
    deps.scheduleColumnLinks();
    // `#304 back-gesture-in-app`. The thread list is a level, and two columns are not.
    deps.scheduleBackSync();
    return opened;
  }

  /**
   * From layout `now` to layout `next`: out of the one, then into the other. `#281 view-keys`. Between
   * the thread list and two columns the right column stays as it is, and only the left one comes or goes.
   *
   * `#280 scroll-stability`. THE CARDS ARE PLACED ONCE THE LAYOUT IS WHOLE. The picker names the layout
   * that is up, and a <select> is as wide as what it says: "Thread list" is wider than "Main", and at a
   * desk that wrapped the dock onto a second row after the cards had been opened at their foot, which left
   * the thread list above it in Chromium, 43px from Main and 86px from two columns. So the cards are placed
   * again once the picker says the new layout: where the reader was in them (`cards`, read by
   * `renderColumns` before the layout changed) between the thread list and two columns, which keep them;
   * else where they were just opened, their foot unless a thread was selected from them up the list
   * (`placeOpenedCards`). The dock growing later than that, by something no placement here can wait for —
   * its last button coming in after a reload — is for the right column's dock-growth keeper (`#229`), which
   * takes a reader at the foot of the cards back to it.
   *
   * `#280 scroll-stability` x `#269 approval-card-inline`. Back from two columns to the thread list they
   * were brought from, the reader still where two columns put them in the cards: where they were in the
   * list (`layoutShown.holdListCards`). A send card docked under the list makes its column of cards shorter than two
   * columns' right column, so a reader near the foot of the list was at the foot in two columns, and that
   * is no reason to be at the foot of the list.
   *
   * `#269 approval-card-inline` x `#280 scroll-stability`. THE LEFT COLUMN'S READER IS WHERE THEY WERE
   * BEFORE THE LAYOUT CHANGED (`left`, read by `renderColumns` before it did): in the view the left column
   * goes to, Main into two columns and the view chosen out of them, or in the view it stays on, put back
   * once the picker says the new layout (`keepLeftColumnPlace`). See `leftColumnPlace`. And back to the
   * layout the last change came from, where they were there, unless they moved since (`layoutShown.holdLeftColumn`).
   *
   * @param {"one" | "list" | "two"} now
   * @param {"one" | "list" | "two"} next
   * @param {{newest: boolean, id: string | null, offset: number} | null} [cards]
   * @param {ReturnType<typeof leftColumnPlace>} [left]
   */
  function moveLayout(now: LayoutName, next: LayoutName, cards: CardsPlace["place"] | null = null, left: LeftColumnPlace | null = null): unknown {
    // Spent by this change of layout, whatever it is.
    const held = layoutShown.takeListCards();
    const heldLeft = layoutShown.takeLeftColumn();
    // `#269 approval-card-inline` x `#280 scroll-stability`. Back to the layout the last change came from,
    // the left column's reader where that change left them: where they were there.
    const leftBack = left && heldLeft && heldLeft.from === next && sameLeftPlace(left, heldLeft.placed) ? heldLeft.left : null;
    // `#410 inline-reply-editor`. A reply open in a column of the two that go is opened again in the stream
    // once the next layout is drawn under it, where its message is drawn (`leaveColumns`).
    const handOff = now === "two" ? leaveColumns(next, left) : null;
    const opened = now === "list" ? deps.leaveThreadList(next) : undefined;
    if (next === "two") enterColumns(now, left);
    else if (next === "list") enterThreadList(now, left);
    const kept = now !== "one" && next !== "one" ? cards : null;
    const place = sideColumnUp() && deps.sideColumn().mode === "list" ? kept || deps.cardAnchor() : null;
    const channel = String(deps.selectedChannelId());
    const back = place && kept && now === "two" && held && held.placed && held.channel === channel && deps.sameCardPlace(kept, held.placed)
      ? held.place : null;
    deps.renderThreadSelect();
    if (left && next !== "list") keepLeftColumnPlace(left, leftBack);
    if (back && deps.placeCardAnchor(back, true)) {
      // The card docked again under the list is not the dock growing under a reader two columns had at the
      // foot of their cards (`cardsPlacedUnderLists`).
      deps.cardsPlacedUnderLists();
    } else {
      // Where the card the list's place was on has gone since, the place two columns had.
      deps.placeCardAnchor(place, true);
    }
    if (place && kept && now === "list" && next === "two") layoutShown.holdListCards({ place: kept, placed: deps.cardAnchor(), channel });
    if (left && now !== "list" && next !== "list") {
      const placed = leftColumnPlace();
      if (placed) layoutShown.holdLeftColumn({ left, placed, from: now });
    }
    if (handOff) handOff();
    // `#3359` review: every other move asks too, once the layout has settled. Only two
    // columns going away ran a hand-off, so Escape from the Main-off list to a Main
    // drawing the message left the reply for a poll to revive unasked, and a window
    // widened back did the same where no redraw happened to ask. This is a transition
    // the reader made, so an empty channel or side box the reply will hide lets go of
    // the keys, as it does when Transcripts closes; a poll still takes no box from
    // under their hands. Explicit views clear the waiting reply before they get here
    // (`chooseView`), so this never revives one the reader put down.
    else deps.reopenPendingReply({ emptyBoxLetsGo: true });
    return opened;
  }

  /**
   * Where the reader of the left column is, read by `renderColumns` before a change of layout draws that
   * column at another width: the place `readerPlace` reads there, and the view of the channel it was read
   * in. Null where the reader cannot see that column, behind the thread list (which holds its own place,
   * `layoutShown.holdListPlace`), or behind the call's view. `#269 approval-card-inline` x `#280 scroll-stability`.
   *
   * At a desk the left column is about the window's width in one column and half of it in two, so the
   * moment `data-columns` changes every row of its list is drawn at another width, and so is the send card
   * at its foot. A long draft opened by More was 519px tall in All at 1280x800 in Chromium and 580px beside
   * a thread. The change of layout read the reader's place only after that: Ctrl+4 at the foot of All,
   * card open, read a reader 61px above the foot, on two replies Main lacks, and so not on its newest line.
   * Main was put back where it was last left, 326px above its foot, with Send off screen and the jump
   * offered, and Ctrl+2 then left All 436px above its foot. A reader at the foot of Main itself, where no
   * view changes, was left 61px above it by the card growing under them, and one 12px up was left 109px up.
   * Read before the layout changes, the place is the one the reader had, and is kept where the left column
   * goes or stays (`changeChannelView`, `keepLeftColumnPlace`): at the foot, or on the row they were on.
   *
   * @returns {{place: ReturnType<typeof readerPlace>, view: string, channel: string} | null}
   */
  function leftColumnPlace(): LeftColumnPlace | null {
    if (deps.screen() !== "main" || deps.view() !== "discord" || layoutShown.threadList()) return null;
    return deps.inColumn(deps.mainColumn(), () => ({
      place: deps.readerPlace(),
      view: deps.selection().view,
      channel: String(deps.selectedChannelId()),
    }));
  }

  /**
   * Put the reader of the left column back where they were before the change of layout, `left`, where the
   * column is still on the view and channel it was read in, Main or All, and still on screen: into two
   * columns from Main, and out of them to Main. A view the change switched the column to has kept the place
   * itself (`changeChannelView`). `#269 approval-card-inline` x `#280 scroll-stability`.
   *
   * ...or, back to the layout the last change came from, where the reader was there (`back`,
   * `layoutShown.holdLeftColumn`), where the column is on the view that was read in: Main or All, whichever the way
   * back shows.
   *
   * @param {NonNullable<ReturnType<typeof leftColumnPlace>>} left
   * @param {ReturnType<typeof leftColumnPlace>} [back]
   */
  function keepLeftColumnPlace(left: LeftColumnPlace, back: LeftColumnPlace | null = null): void {
    deps.inColumn(deps.mainColumn(), () => {
      if (deps.screen() !== "main" || deps.view() !== "discord" || layoutShown.threadList()) return;
      if (deps.selection().view !== "main" && deps.selection().view !== "flat") return;
      const channel = String(deps.selectedChannelId());
      const kept = [back, left].find((one) => one !== null && one.view === deps.selection().view && one.channel === channel);
      if (kept) deps.keepReaderPlace(kept.place);
    });
  }

  /**
   * Whether the reader of the left column is where a change of layout left them (`placed`, read as it ended):
   * the same view of the same channel, and on its newest line now and then, or on the same row within a
   * pixel, or on the send card alone at the same height. `#269 approval-card-inline` x `#280 scroll-stability`.
   *
   * ...or on the same row lower down and now at the foot. What stands at the foot of the list settles after
   * the change — the jump offered there goes once the reader is near the foot, and its room with it — and a
   * list grown shorter under a reader is clamped to its foot, moving every row down. In Chromium at a desk a
   * reader 200px up All was at Main's foot in two columns, their row 11px lower than when `placed` was read,
   * and was taken to All's foot by Ctrl+2. Nothing the reader does moves the rows down and leaves them at
   * the foot.
   *
   * @param {NonNullable<ReturnType<typeof leftColumnPlace>>} now
   * @param {NonNullable<ReturnType<typeof leftColumnPlace>>} placed
   */
  function sameLeftPlace(now: LeftColumnPlace, placed: LeftColumnPlace): boolean {
    if (now.view !== placed.view || now.channel !== placed.channel) return false;
    const [a, b] = [now.place, placed.place];
    if (a.pinned && b.pinned) return true;
    const [x, y] = [a.seen[0], b.seen[0]];
    if (x && y) return x.ids.join(" ") === y.ids.join(" ") && (Math.abs(x.top - y.top) <= 1 || (a.pinned && x.top > y.top));
    return !x && !y && typeof a.card === "number" && typeof b.card === "number" && Math.abs(a.card - b.card) <= 1;
  }

  /**
   * Choose layout `layout`, keep the choice, and show it where it can be shown. Two columns chosen in a
   * window too narrow for them are kept for when it is wider, as the layout button always kept them.
   * `back` for a way back to the thread list — out of two columns by their button, out of a thread
   * opened from it — rather than a choice of it: what it was chosen from stays what Esc goes back to.
   *
   * @param {"one" | "list" | "two"} layout
   * @param {boolean} [back]
   */
  function setLayout(layout: LayoutName, back = false): unknown {
    // From the left column, whichever column asked: the layout changes what the left column shows.
    if (deps.columnSide()) return deps.inColumn(deps.mainColumn(), () => setLayout(layout, back));
    deps.noteDeepLinkReaderMove();
    if (layout === "list" && layoutChoice.chosen() !== "list" && !back) noteListBefore();
    layoutChoice.choose(layout);
    const opened = renderColumns();
    deps.renderThreadSelect();
    return opened;
  }

  /**
   * The thread list is being chosen: note what from, for Esc on it to go back to (`listBefore`). `#281
   * view-keys`. Two columns, and the layout their button went back to then; or one column and the view it
   * shows. Never a thread opened from the list itself, which the list is being come back to: the list's
   * Esc would be that thread, and the thread's the list, round and round.
   */
  function noteListBefore(): void {
    layoutChoice.noteListBefore(() => {
      if (deps.selection().view === "thread" && deps.selection().origin === "list") return null;
      const thread = deps.selection().view === "thread" && deps.selection().threadId ? String(deps.selection().threadId) : null;
      return {
        layout: "one", channel: String(deps.selectedChannelId() || ""),
        view: thread ? "thread" : deps.selection().view, thread, origin: thread ? deps.selection().origin : null,
      };
    });
  }


  /**
   * The one-column view Esc on the thread list goes back to: the one it was chosen from, in the channel
   * it was chosen in, while that view can still be shown; else the view the channel opens in — but never
   * a thread opened from the list, whose Esc is the list again, and in its place the channel's default.
   *
   * @param {ListBefore} before
   * @returns {{view: string, thread: string | null, summary: any, origin: string | null}}
   */
  function oneColumnBeforeList(before: ListBefore): OneColumnView {
    const channel = String(deps.selectedChannelId() || "");
    if (before.layout === "one" && before.channel === channel && deps.reopenedViewsIncludes(String(before.view))) {
      if (before.view !== "thread") return { view: String(before.view), thread: null, summary: null, origin: null };
      const id = String(before.thread || "");
      if (id !== "" && deps.threadStillKnown(id)) {
        const summary = deps.channelCanon().threads.find((held) => String(held.id) === id) || null;
        return { view: "thread", thread: id, summary, origin: before.origin || deps.defaultChannelView() };
      }
    }
    const opening = deps.openingChannelView();
    if (opening.view === "thread" && opening.origin === "list") {
      return { view: deps.defaultChannelView(), thread: null, summary: null, origin: null };
    }
    return opening;
  }

  /** Ctrl/Cmd+\: the layout button. */
  function columnsFromKeyboard(): boolean {
    if (!deps.channelOnScreen()) return false;
    toggleColumns();
    // The choice is kept as the button keeps it; a window too narrow to show it says so.
    if (layoutChoice.chosen() === "two" && !layoutShown.columns()) deps.setStatus(COLUMNS_TOO_NARROW);
    return true;
  }

  /** What a choice of two columns says in a window too narrow for them. */
  const COLUMNS_TOO_NARROW = "Two columns need a wider window; they come back when it is wider.";

  /** The reader pressed the layout button: two columns, or back to the layout they were chosen from. */
  function toggleColumns(): void {
    // Back to the thread list, out of two columns, is not a choice of it: its Esc still goes where it did.
    if (layoutChoice.chosen() === "two") setLayout(layoutChoice.beforeColumns(), true);
    else setLayout("two");
    deps.settleFocus();
  }

  /**
   * Show view `which` — "main", "flat", "threads" (the thread list) or "columns" — as Ctrl+1 to Ctrl+4
   * and the picker choose them. `#281 view-keys`. Main and All are one column, the left; the thread list
   * and two columns are layouts, kept as the layout button keeps two columns. Says why where the view
   * cannot be shown: no threads, a channel that is one thread, a window too narrow for two columns.
   *
   * @param {"main" | "flat" | "threads" | "columns"} which
   */
  function chooseView(which: string): void {
    // Two columns ask for a waiting reply only once the layout stands
    // (`#3359` review): no redraw on the way may dock it in a list being
    // left, and entering them restores the remembered side thread, whose
    // own hold nests here — where this choice is itself only a step in an
    // arrival to another thread or the cards, neither asks there. The
    // scope's finally covers the refusals and the narrow window too.
    // Every other view puts the reply down, so it isn't scoped.
    if (which === "columns") {
      deps.holdingPendingReply(() => chooseViewWithin(which));
      return;
    }
    chooseViewWithin(which);
  }

  function chooseViewWithin(which: string): void {
    deps.noteDeepLinkReaderMove();
    if (which !== "main" && !deps.threading()) {
      deps.setStatus("No threads here: Main is all of it.");
      deps.renderThreadSelect();
      return;
    }
    if ((which === "threads" || which === "columns") && !threadListOffered()) {
      deps.setStatus("This channel is a single thread: there is no list of threads to show.");
      deps.renderThreadSelect();
      return;
    }
    // `#277 reply-in-column`. A reply open in a column is put down as its Cancel puts it down, its words
    // kept as a draft, by any view but two columns, which keep the column it is in: the others take that
    // column away, or show the right one's cards. Not opened again by itself, as two columns going by the
    // layout button or a narrowed window open it (`leaveColumns`): the reader chose a view to read.
    if (which !== "columns") {
      // `#3359` review: a waiting reply is put down with the docked one. Ctrl+1 and
      // Ctrl+2 from the Main-off list used to leave it pending in a view drawing its
      // message, and the next poll reopened a reply this very rule says a chosen
      // view doesn't open by itself.
      deps.replyState().pending = null;
      if (deps.replyState().docked) deps.closeReply();
    }
    if (which === "threads") {
      setLayout("list");
      return;
    }
    if (which === "columns") {
      setLayout("two");
      // The scope ending is what asks for a waiting reply (`#3359`
      // review): `moveLayout`'s own ask is suppressed inside it, and a
      // window too narrow for two columns never moves the layout at
      // all, so a reply kept waiting through Transcripts' close would
      // otherwise wait for a poll in a list already drawing its message.
      if (!layoutShown.columns()) deps.setStatus(COLUMNS_TOO_NARROW);
      return;
    }
    chooseOneColumn({ view: which, thread: null, summary: null, origin: null });
  }

  /**
   * One column, showing `target`: the layout left for it, and the view asked for shown and kept as the
   * channel's choice, as a choice made in one column always was.
   *
   * @param {{view: string, thread: string | null, summary: any, origin: string | null}} target
   */
  function chooseOneColumn(target: OneColumnView): unknown {
    if (deps.columnSide()) return deps.inColumn(deps.mainColumn(), () => chooseOneColumn(target));
    deps.noteDeepLinkReaderMove();
    layoutShown.askOneColumn(target);
    const opened = setLayout("one");
    // Already one column: no change of layout showed it.
    const left = layoutShown.takeOneColumn();
    return left ? showOneColumnView(left, true) : opened;
  }


  /**
   * Put the left column on `target`, now that it is one column again. `record` for a view the reader
   * asked for, which becomes the channel's choice; otherwise the view the channel opens in, put back
   * without recording it again, which would turn a channel's default into a choice nobody made.
   *
   * `place`: where the reader of the left column was before the layout changed, for the view it goes to
   * (`changeChannelView`); else read there as it goes. `#269 approval-card-inline` x `#280 scroll-stability`.
   *
   * @param {{view: string, thread: string | null, summary: any, origin: string | null}} target
   * @param {boolean} record
   * @param {ReturnType<typeof readerPlace> | null} [place]
   */
  function showOneColumnView(target: OneColumnView, record: boolean, place: ReaderPlace | null = null): unknown {
    const thread = target.thread === null ? null : String(target.thread);
    const same = target.view === deps.selection().view && thread === (deps.selection().threadId ? String(deps.selection().threadId) : null);
    if (same && !(record && deps.pinsView().only)) {
      if (target.origin) deps.selection().origin = target.origin;
      if (record) recordViewChoice();
      // `#304 back-gesture-in-app`. A thread's way back can be the thread list now, a level more.
      deps.scheduleBackSync();
      return;
    }
    const show = () => deps.changeChannelView(target.view, thread, target.summary, target.origin, place);
    if (record) return deps.guardQuietly(show)();
    return layoutShown.whileRestoring(deps.guardQuietly(show));
  }

  /** Keep the view on screen as its channel's choice, in one column, where nothing switched views to do it. */
  function recordViewChoice(): void {
    if (sideColumnUp() || deps.columnSide()) return;
    const chosen = deps.viewOnScreen();
    if (chosen) deps.rememberView(chosen);
    deps.settleUiState();
    deps.saveUiState();
  }

  /**
   * The left column on Main, as it is whenever the right column is up — beside it, or behind the thread
   * list on its own. Not recorded as the channel's choice: it is the layout's, not the reader's.
   *
   * `place`: where its reader was before the layout changed, for Main to keep (`leftColumnPlace`); else
   * read as Main comes. `#269 approval-card-inline` x `#280 scroll-stability`.
   *
   * @param {ReturnType<typeof readerPlace> | null} [place]
   */
  function leftColumnToMain(place: ReaderPlace | null = null): void {
    if (deps.selection().view === "main") return;
    if (deps.configApplied()) {
      deps.guardQuietly(() => deps.changeChannelView("main", null, null, null, place))();
    } else {
      // A reopen, before sign-in has answered: Main drawn from what this device saved, with no read.
      // Nothing is read on a token nobody has proved; the reopen's own read comes once it is.
      deps.selection().view = "main";
      deps.selection().threadId = null;
      deps.selection().thread = null;
      deps.hydrateChannelScope();
      deps.restoreChannelComposer();
    }
  }

  /**
   * Into two columns: Main on the left, drawn from what the page holds, and on the right the thread the
   * left column was showing, else the one selected there earlier in this session, else the cards — as
   * the thread list left them, coming from it (`#281 view-keys`).
   *
   * `left`: where the reader of the left column was in one column (`leftColumnPlace`), which Main keeps.
   *
   * @param {"one" | "list" | "two"} from
   * @param {ReturnType<typeof leftColumnPlace>} [left]
   */
  function enterColumns(from: LayoutName = "one", left: LeftColumnPlace | null = null): void {
    layoutShown.setColumns(true);
    const channel = String(deps.selectedChannelId());
    const open = deps.selection().view === "thread" && deps.selection().threadId
      ? { id: String(deps.selection().threadId), summary: deps.selection().thread }
      : sideThreads.get(channel) || null;
    // `#1838`/`#3505`: a read in the thread moving to the right is this
    // layout's to carry, not the left column's. Main doesn't draw a
    // thread reply, so the switch below judged the carry against Main
    // alone, said the message wasn't in this view, and shelved it held
    // a moment before the right column drew that very message — the
    // reader then owed a Resume for a layout change they only asked to
    // widen. Captured here and taken up once the side thread lands, it
    // keeps playing (or stays held, where it was held) in the column
    // that draws it. Only that thread: a remembered side thread, and a
    // read in Main or All, keep the view switch's own rules.
    // Whose read it is gets asked before the snapshot (`#3469`), as the view
    // switch's carry asks it. The landing check below reads the screen, and
    // a forget during the landing turns reading mode off and clears the
    // side threads, so that check alone took the shelve branch — where
    // `saveReaderPlace` stamps the record with the identity standing at save
    // time. The old credential's ids, digest and place therefore came back
    // under the replacement, in memory and in both storages, after the
    // forget had taken them away. A capture that no longer stands drops the
    // carry whole: no resume, and no shelve either.
    const credentialStands = deps.captureCredential?.() ?? (() => true);
    const moving = deps.selection().view === "thread" && open !== null &&
      String(deps.selection().threadId) === open.id
      ? deps.readerSnapshot?.() ?? null : null;
    if (moving !== null) deps.stopReading?.();
    leftColumnToMain(left ? left.place : null);
    deps.renderThreadSelect();
    if (open) {
      let opened: unknown;
      try {
        opened = deps.guardQuietly(() => deps.selectSideThread(open.id, open.summary))();
      } catch (error) {
        // `guardQuietly` catches a rejected read, not a throw on the way
        // to it, and the capture is the read's only copy by now — where its
        // credential still stands, since a throw behind a forget nested in
        // the select would otherwise shelve the old read under the new token.
        if (moving !== null && credentialStands()) deps.shelveReaderCarry?.(moving);
        throw error;
      }
      if (moving !== null && credentialStands()) {
        // Both switches saw nothing to carry and turned reading mode off;
        // this carry is the read going on, so the mode stands through the
        // landing unless the reader leaves it there, as autoplay's thread
        // advance holds it. Left off, a press of Read on a slow landing
        // would start a fresh read of the first row, and a shelved capture
        // would record a mode nobody chose.
        deps.setReadingMode?.(true);
        void Promise.resolve(opened).then(() => {
          // A reader who moved on while the thread was landing owns the
          // page now. Two columns stay up behind Voice and Documents, and
          // a document read has no snapshot, so the screen, the view, the
          // mode and any standing read all have to answer here as well as
          // the layout, channel and thread — otherwise channel sound
          // starts over a call, or kills a summary read docked beside it.
          // A read of their own standing drops the capture rather than
          // shelving it over that read's one kept place, and so does a
          // credential that went while the thread was landing (`#3469`):
          // the forget's own clearing is what would send this down the
          // shelve branch below, under the replacement's identity.
          if (!credentialStands()) return;
          if (deps.readerBusy?.()) return;
          if (!layoutShown.columns() || deps.screen() !== "main" || deps.view() !== "discord" ||
              deps.readingMode?.() === false ||
              String(deps.selectedChannelId()) !== channel ||
              sideThreads.get(channel)?.id !== open.id) {
            deps.shelveReaderCarry?.(moving);
            return;
          }
          if (!deps.resumeReader?.(moving)) deps.setReadingMode?.(false);
        });
      }
    }
    else if (from === "list") renderSideMode();
    else deps.showSideList();
    // `#262 search-load-older`. Not one column any more: Search All goes, even where the left column was
    // Main already and nothing above searched it again.
    deps.renderSearchInAll();
  }

  /**
   * Out of two columns: to the view last chosen in one column, or the one asked for (`layoutShown.askOneColumn`);
   * or to the thread list, the left column staying Main behind it. The right column keeps what it shows,
   * held, so two columns come back to it at once.
   *
   * `left`: where the reader of the left column was in two columns (`leftColumnPlace`), which the view
   * shown in one keeps.
   *
   * @param {"one" | "list" | "two"} next
   * @param {ReturnType<typeof leftColumnPlace>} [left]
   * @returns {(() => void) | null} The hand-off of a reply that was open in a column, to run once the
   *   next layout is drawn; else null.
   */
  function leaveColumns(next: LayoutName = "one", left: LeftColumnPlace | null = null): (() => void) | null {
    // `#410 inline-reply-editor`. A reply open in the stream is put away, as a draft, before the views
    // change under it, and opened again in the stream once the layout that follows is drawn, where its
    // message is drawn in sight (`reopenPendingReply`): what this returns, which `moveLayout` runs then.
    // Where no list in sight draws it — Main channel off behind the cards, say — it waits for one.
    const replying = deps.replyState().docked;
    // `#314 reply-focus-flake`. Or had it until the browser took it, the column no longer drawn.
    const typing = replying && (deps.nodeWithin(deps.el("reply-compose"), document.activeElement) || (deps.replyState().focusTaken && deps.focusLost()));
    const target = deps.replyState().target;
    const waiting = replying && target ? { id: String(target.id), typing, ready: false } : null;
    if (replying) deps.closeReply({ restore: false, refocus: false });
    if (waiting) deps.replyState().pending = waiting;
    // `#262 search-load-older`. The right column's walk for the search ends: its list is put aside, held.
    deps.endSearchWalk(deps.sideColumn());
    layoutShown.setColumns(false);
    // ...and the cards' walk, unless the cards stay, across the window as the thread list.
    if (next !== "list") deps.endRepliesWalk();
    if (deps.sideColumn().mode === "thread") {
      deps.inColumn(deps.sideColumn(), () => {
        deps.dropReplyArrowTap();
        deps.putRepliesBack();
        deps.rememberChannelDraft();
        deps.rememberChannelContext();
      });
    }
    deps.renderThreadSelect();
    if (next === "one") showOneColumnLeft(left ? left.place : null);
    // `#262 search-load-older`. One column again: on Main, where the search still matches nothing, Search
    // All is offered at once, not at the next keystroke. Back to Main, nothing above searched it again.
    deps.renderSearchInAll();
    return replying ? () => {
      // Inside a destination's hold this layout isn't the place the
      // reader is going to (`#3359` review), so the ask is suppressed
      // and the outermost scope makes it — typing intact, since that
      // ask still follows at once.
      if (!deps.reopenPendingReply({ destinationDrawn: true })) return;
      // Still waiting: when it opens later, the keys stay where the reader has them by then.
      const still = deps.replyState().pending;
      if (still) still.typing = false;
    } : null;
  }

  /**
   * The left column, one column again: on the view asked for with the layout, else the one the channel
   * opens in. `place`: where its reader was before the layout changed (`showOneColumnView`).
   *
   * @param {ReturnType<typeof readerPlace> | null} [place]
   */
  function showOneColumnLeft(place: ReaderPlace | null = null): unknown {
    const wanted = layoutShown.takeOneColumn();
    if (wanted) return showOneColumnView(wanted, true, place);
    const opening = deps.openingChannelView();
    return showOneColumnView({ view: opening.view, thread: opening.thread, summary: opening.summary, origin: null }, false, place);
  }

  /**
   * Into the thread list: the right column on its own, its cards across the window, over the left
   * column, which goes to Main behind it as it does for two columns. `#281 view-keys`. A thread the right
   * column showed in two columns is put aside, held, for two columns to come back to; the list shows
   * cards, always.
   *
   * @param {"one" | "list" | "two"} from
   * @param {ReturnType<typeof leftColumnPlace>} [left]
   */
  function enterThreadList(from: LayoutName = "one", left: LeftColumnPlace | null = null): void {
    layoutShown.setThreadList(true);
    // `#280 scroll-stability`. Where the reader of the left column is, read while a card is still at the
    // foot of its list, for the way out of the list (`layoutShown.holdListPlace`). `#269 approval-card-inline`: read
    // before the layout changed (`left`, `leftColumnPlace`), where it did: from two columns, Main is drawn
    // across the window behind the list, its rows and the card at another width than the reader saw.
    layoutShown.holdListPlace(deps.inColumn(deps.mainColumn(), () => (deps.selection().view === "main" || deps.selection().view === "flat"
      ? { place: left ? left.place : deps.readerPlace(), view: deps.selection().view, channel: String(deps.selectedChannelId()) } : null)));
    // `#269 approval-card-inline`. A send card waiting at the foot of the left column, behind the list
    // now, is docked under the cards (`placePostCard`) BEFORE they are opened or put back, so that the
    // foot they are placed at is the one above it.
    deps.transcriptPlacePostCard();
    leftColumnToMain();
    if (from === "two" && deps.sideColumn().mode === "list") {
      // The same cards, where the reader was in them.
      renderSideMode();
    } else {
      deps.showSideList();
    }
    deps.renderSearchInAll();
    deps.refreshSearchCount();
  }


  /** Show what the right column is showing — the cards or the thread — and say so in its heading. */
  function renderSideMode(): void {
    // `#338 column-overscroll`. The room past the foot was the rows that were shown: what comes lands on its foot.
    deps.closeOverscroll();
    const thread = deps.sideColumn().mode === "thread";
    if (deps.leftEl("side-list").hidden === !thread) deps.leftEl("side-list").hidden = thread;
    if (deps.leftEl("side-pane").hidden === thread) deps.leftEl("side-pane").hidden = !thread;
    if (deps.leftEl("side-close").hidden === thread) deps.leftEl("side-close").hidden = !thread;
    // `#298 thread-card-header`. Over a thread, the heading is the thread's card, and the words "Thread
    // list" go. Shown here, before the thread is drawn (`selectSideThread` lands it after this returns),
    // so the list under it is already the height the landing measures; the card is a fixed height, so
    // nothing it is filled with later changes that.
    const card = deps.leftEl("side-thread-card");
    if (card.hidden === thread) card.hidden = !thread;
    if (deps.leftEl("side-title").hidden !== thread) deps.leftEl("side-title").hidden = thread;
    // The jump to a thread's newest message is the thread's: over the cards it would jump in a list that
    // is not on screen. A thread selected again decides it afresh (`renderJumpNewest`).
    if (!thread && !deps.leftEl("side-jump-newest").hidden) deps.leftEl("side-jump-newest").hidden = true;
    deps.renderUnpackToggle();
    deps.renderMainToggle();
    deps.renderOrderToggle();
    // `#262 search-load-older`. A thread selected over the cards ends their walk for the search, aborting
    // its read; the cards back are offered it again (`renderSideCards`).
    if (thread) deps.renderRepliesSearch();
    renderSideColumn();
    // `#419 threads-view-main-messages`. The main channel's box at the foot of the cards, or back in its place.
    deps.placeMainCard();
    // What the links join is the card at the top over a thread and the cards in the list otherwise:
    // a change of what the column shows is a new selection for them.
    deps.noteLinkedSelection();
    // `#304 back-gesture-in-app`. A thread on the right is a level; the cards are not.
    deps.scheduleBackSync();
  }

  /**
   * The right column's heading, and with no thread selected its cards. Drawn only where they changed.
   *
   * `#231 two-column-polish`. The scroller is the column's one named region, and its name is the
   * heading's: "Thread list" (`#281 view-keys`: what the picker and the keys call it), or "Thread: " and
   * the thread's name, so a screen reader landing in it says which thread it is in, once.
   *
   * `#298 thread-card-header`. Over a thread the heading is the thread's card (`paintThreadCard`), saying
   * what its card in the list said; the region keeps the thread's name, in the picker's words.
   */
  function renderSideColumn(): void {
    if (!sideColumnUp()) return;
    if (deps.sideColumn().mode === "list") {
      deps.renderSideFreshness();
      deps.setTextIfChanged(deps.leftEl("side-title"), "Thread list");
      deps.nameSideRegion("Thread list");
      deps.renderSideCards();
      return;
    }
    deps.inColumn(deps.sideColumn(), () => {
      deps.renderSideFreshness();
      const open = sideThreadChoice();
      const name = open ? deps.threadName(open, Infinity) : "Thread";
      deps.nameSideRegion(open ? `Thread: ${name}` : "Thread");
      deps.paintThreadCard(deps.leftEl("side-thread-card"), open, deps.replyTally());
    });
  }

  /**
   * The thread the right column shows, as the store names it: the one selected there (`sideThreads`),
   * whether or not its rows are drawn yet — `renderSideMode` asks before `selectSideThread` draws them —
   * else the one its rows are of. Null with neither.
   */
  function sideThreadChoice(): unknown {
    const chosen = sideThreads.get(String(deps.selectedChannelId()));
    return deps.inColumn(deps.sideColumn(), () => {
      if (!chosen) return deps.openThreadChoice();
      const drawn = deps.selection().view === "thread" && String(deps.selection().threadId) === chosen.id;
      return deps.knownThreadChoice(chosen.id, drawn && deps.selection().thread ? deps.selection().thread : chosen.summary);
    });
  }

  /** Name the right column's region `name`, unless it is already called that. */


  return {
    layoutChoice, layoutShown, sideColumnUp, threadListOnScreen, threadListInSight, channelInSight, channelInSightOnReturn, replyCoveredOnReturn, sideThreads, sideShowing,
    COLUMNS_TOO_NARROW, inThisColumn, columnSteps, eachColumn, inOtherColumn, followInOtherColumn,
    threadListOffered, columnsOffered, renderColumnToggle, sideHasBox, toggleHasBox, renderColumns,
    moveLayout, leftColumnPlace, keepLeftColumnPlace, sameLeftPlace, setLayout, noteListBefore,
    oneColumnBeforeList, columnsFromKeyboard, toggleColumns, chooseView, chooseOneColumn,
    showOneColumnView, recordViewChoice, leftColumnToMain, enterColumns, leaveColumns,
    showOneColumnLeft, enterThreadList, renderSideMode, renderSideColumn, sideThreadChoice,
  };
}
