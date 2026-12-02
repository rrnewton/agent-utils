// The keepers of the lists' readers (`#218 desktop-dock`, `#229 desktop-two-column`, `#269 approval-card-inline`,
// `#281 view-keys`, `#280 scroll-stability`, `#338 column-overscroll`, `#459 pack-keeps-card-still`, `#214 reply-arrow`;
// `#624 voice-page-modularity`, moved from the legacy script's wiring into view/channel for the plan's step 17): a
// reader on the newest line kept on it as the dock grows under Main's list or the right column's, the right
// column's reader kept on its newest line as what is in it changes size, and the reply arrows measured again as the
// lists' layout changes. The page's acts, owners and the slack come in, under the page's own names; mounted once,
// in the page's order, and taken down again.

import { createListening } from "../dom/index.ts";
import type { SizeWatcher, SizeWatching } from "../dom/index.ts";
import type { UnderListNote, UnderLists } from "./underlists.ts";

/** What the right column's keeper noted of its reader at its last pass or scroll. */
interface Footing {
  readonly foot: boolean;
  readonly width: number;
  readonly height: number;
  readonly context: string;
  /** `#2230`: the newest row of the thread on the right when noted (null for the cards or no rows). */
  readonly newest?: string | null;
}

export interface ListKeepersDependencies<Column> extends SizeWatching {
  /** An element of the page by id, in the column the code is working in, and in the left column. */
  el(id: string): HTMLElement;
  leftEl(id: string): HTMLElement;
  /** The screen and the view up. */
  readonly screens: { screen(): string; view(): string };
  /** What the keepers noted at their last reports (`createUnderLists`). */
  readonly underLists: UnderLists;
  /** Whether the cards are being drawn as a thread opens. */
  readonly cardsDrawn: { opening(): boolean };
  /** The two columns. */
  readonly columns: { readonly main: Column; readonly side: Column & { readonly mode: string } };
  /** Whether two columns are drawn, and whether the thread list stands over Main's list. */
  readonly layoutShown: { columns(): boolean; threadList(): boolean };
  /** A reader within this many px of a list's foot is on its newest line. */
  readonly bottomSlackPx: number;
  /** How much stands under the main screen's lists: the dock, and the send card docked under the thread list. */
  heightUnderLists(): number;
  /** Whether a quick reply holds `area` still, and placing it again (`#727 vt-selection-quick-reply`). */
  quickReplyHolds(area: HTMLElement): boolean;
  placeQuickReply(): void;
  /** Whether a thread's landing still holds, where it is, and placing it again (`#221 read-modes`). */
  entryLandingHolds(): boolean;
  entryState(): { readonly landing: { readonly row: HTMLElement | null; readonly first: HTMLElement | null } };
  placeEntryLanding(row: HTMLElement | null, first: HTMLElement | null): void;
  /** Whether a filter change holds a message in place, and the row it holds (`#243 filter-keeps-selection`). */
  keepFilterHold(): boolean;
  heldFilterRow(): HTMLElement | null;
  /** Put a jump's landed row back where the jump put it, where one holds (`#1224`). Absent: unkept. */
  keepJumpAnchor?(): boolean;
  /** Whether a jump's landed row still holds, without placing it (`#1224`). Absent: never. */
  jumpAnchorHolds?(): boolean;
  /** Whether a walk for the search holds the step back still, in the column the code is working in (`#262`). */
  searchWalkAnchored(): boolean;
  /** The call: whether the reader is writing to the agent, and keeping its box in view (`#241 voice-composer`). */
  voiceCall(): { writingToAgent(): boolean; keepComposerInView(): void };
  /** Keep a box being written in `area` in view as the keyboard shrinks it; whether it did (`#429`). */
  keepWrittenBox(area: HTMLElement, seen: UnderListNote | null, now: UnderListNote): boolean;
  /** Whether a hold keeps room past `area`'s rows (`holdsRoom`, `#2367`): its reader is held there. */
  holdsRoom?(area: HTMLElement): boolean;
  /** Whether a box in `area` is being written in (`boxBeingWritten`): its reader focused there. */
  writingIn(area: HTMLElement): boolean;
  /** The scroll position of the rows' foot of `area` (`footTop`), where the page measures it. */
  footTop?(area: HTMLElement): number;
  /** Whether `area` is within `slack` px of its foot (the page's slack by default), and taking it to its foot. */
  atBottom(area: HTMLElement, slack?: number): boolean;
  followFoot(area: HTMLElement): void;
  /** Take `area` to its foot, or to a measured scroll position, through the scroll owner (`#1251`). */
  toFoot(area: HTMLElement): void;
  toPosition(area: HTMLElement, top: number): void;
  /**
   * Whether a user-caused height change is settling in the scroll owner (`#2076
   * vibe-talk-top-anchor-policy`): while it stands, no foot keeper takes a list to
   * its foot for a size change — the touched row's top is the place kept. Absent:
   * never settling, as before.
   */
  userChangeActive?(): boolean;
  /** Whether the right column is drawn, and showing. */
  sideColumnUp(): boolean;
  sideShowing(): boolean;
  /** Run `act` in `column`. */
  inColumn<T>(column: Column, act: () => T): T;
  /** The room held for a card fitted to the rows, and a reader in the room past the foot held (`#459`, `#338`). */
  fitOverextend(area: HTMLElement): void;
  holdOverscrollReader(area: HTMLElement): void;
  /** Which channel's list the column shows, and whether only the pinned are. */
  channelContextKey(): string;
  pinsView(): { readonly only: boolean };
  /** Measure the reply arrows of the column the code is working in again. */
  measureReplyArrows(): void;
}

/** How far above the rows' foot a reader still counts as resting on it when follow is noted:
 * the room the list itself keeps past its foot (its end padding, and the keyboard's on a
 * phone). A reader's own scroll up past this is reading, and follow is off (`#1185`). */
export const FOLLOW_REST_PX = 12;

/** The keepers, mounted. */
export interface ListKeepers {
  /** Take the right column's scroll listener down and stop every watcher. */
  unmount(): void;
  /**
   * Main's foot note is stale: it was seeded as the reader stood, possibly with the
   * other list in this scroller, and says nothing about where they stand in the list
   * now shown. Until the foot keeper re-takes it on its next report of Main's list,
   * `followingMain` reads false and no scroll of the scroller seeds follow again.
   * A view switch says so itself (`rememberChannelContext`).
   */
  invalidateDock(): void;
  /**
   * Whether Main's reader is following its foot (`#1185 chip-height-snap`): the one follow state,
   * noted from the reader's own scrolls and landings, never from a programmatic scroll. False
   * where sizes cannot be watched.
   */
  followingMain(): boolean;
}

/** Mount the keepers of the lists' readers. */
export function mountListKeepers<Column>(deps: ListKeepersDependencies<Column>): ListKeepers {
  const { listen, unmount: unlisten } = createListening();
  const watchers: SizeWatcher[] = [];
  const watch = (report: () => void): SizeWatcher => {
    const watcher = deps.sizeWatcher(report);
    watchers.push(watcher);
    return watcher;
  };
  const {
    el, leftEl, screens, underLists, cardsDrawn, columns, layoutShown, heightUnderLists, quickReplyHolds, placeQuickReply,
    entryLandingHolds, entryState, placeEntryLanding, keepFilterHold, heldFilterRow, searchWalkAnchored, voiceCall,
    keepWrittenBox, writingIn, footTop, atBottom, followFoot, sideColumnUp, sideShowing, fitOverextend, holdOverscrollReader, channelContextKey,
    pinsView, measureReplyArrows,
  } = deps;
  const inColumn = <T>(column: Column, act: () => T): T => deps.inColumn(column, act);
  const BOTTOM_SLACK_PX = deps.bottomSlackPx;
  /** Main's follow state as a question for the page (`followingMain`); the keeper below teaches it. */
  let mainFollowNow: () => boolean = () => false;
  // `#218 desktop-dock`. On a desk the dock is one row of controls or two, and which depends on what
  // is in it — a call going live, a long channel name, a label changing length. When it grows it takes
  // that height from the bottom of #scroll-area, and a reader on the newest line is left that far above
  // it: a second row is 42px, past BOTTOM_SLACK_PX, so the next turn of the call they just started was
  // no longer followed. On a phone the dock is one height on the main screen and this never acts.
  //
  // So a reader who was on the newest line BEFORE the dock grew is kept on it: within the slack of it
  // once the growth is given back. Anyone further up is left exactly where they are — the list's top
  // edge did not move, and neither does what they are reading. A view switch that grows the dock puts
  // the other list back in its own place first; a place within the slack of its newest line, plus the
  // growth, is taken the rest of the way, and anywhere further up is left alone.
  //
  // THE LIST is what is watched, not the dock, because the list is what changes size whenever this can
  // matter — and also whenever the main screen comes and goes, which is the case this must stay out of:
  // the list is hidden on every other screen, so coming back is a list that was nothing a moment ago,
  // and the dock growing then (the pane returning) is not a reader losing their place. A window that
  // shrinks is not the dock growing either, and it leaves the reader where they are, as `#207`
  // decided. What is kept between reports is the list's height and the dock's.
  //
  // `#269 approval-card-inline` x `#281 view-keys`. The send card docked under the thread list counts
  // as the dock (`heightUnderLists`): it takes its height from the foot of the cards, and of the left
  // column's list behind them, exactly as a second row of the dock does, so a reader at either foot is
  // kept on it as the card comes, and as it grows, and More opens it. Not as it MOVES there from the foot
  // of Main's list, or back (`cardMovedUnderLists`): that list loses the card's height as the card takes
  // it from under the list, and a reader up it is exactly where they were. And as it COMES, the reader
  // at Main's foot is the one who was within the slack of it before (`cardCameUnderLists`): the box at
  // the list's foot shrinks to one line in the same layout, which leaves a reader up the list nearer the
  // foot than the slack plus the growth, and they are not pulled down to it.
  /**
   * How many times the view has switched under these keepers (`invalidateDock`): the
   * foot keeper re-takes its reading on the first report it sees under a new count,
   * rather than acting on one taken while the other list stood in the same scroller.
   */
  let switchCount = 0;
  /** The count the foot keeper has last re-taken its reading under. */
  let footSwitches = 0;
  /**
   * Whether Main's foot note stands from before the last switch: seeded as the reader
   * stood, possibly with the other list in this scroller, it says nothing about where
   * they stand in the list now shown until the foot keeper re-takes it.
   */
  let footStale = false;
  if (deps.canWatchSizes()) {
    watch(() => {
      const area = el("scroll-area");
      const now = { list: area.clientHeight, dock: heightUnderLists() };
      const seen = underLists.main();
      const grew = seen !== null && seen.list > 0 && screens.screen() === "main" ? now.dock - seen.dock : 0;
      const shrank = seen !== null && seen.list > 0 && now.list < seen.list;
      underLists.noteMain(now);
      // `#727 vt-selection-quick-reply`. A list held still for a quick reply is left where it is, as a
      // phone's keyboard comes up for the box and goes again.
      if (quickReplyHolds(area)) {
        placeQuickReply();
        return;
      }
      // `#1224 mention-jump-in-view`. A jump's landed row next: the reader's latest explicit
      // place, ahead of a thread entry's or filter change's older hold and any foot following.
      if (deps.keepJumpAnchor && deps.keepJumpAnchor()) return;
      // `#221 read-modes`. Except a reader just landed on a thread's first unread who has not moved
      // since: on a desk the entry itself wrapped the dock, by putting the thread's name in the picker,
      // and the message is kept at the head however near the end of the list it is.
      if (entryLandingHolds()) {
        placeEntryLanding(entryState().landing.row, entryState().landing.first);
        return;
      }
      // `#243 filter-keeps-selection`. Nor a message a filter change holds in place, which stays put.
      if (keepFilterHold()) return;
      // `#2367 vibe-talk-read-row-moves-start-stop`. Nor a reader a hold stands in room past the rows
      // (a row held across the read strip going, as the bar's second row comes back): taking them to
      // the foot reclaims that room, and the browser's clamp then drops every row by it.
      if (deps.holdsRoom && deps.holdsRoom(area)) return;
      // `#241 voice-composer`. The list shrinking under a reader who is writing in the call's box —
      // the on-screen keyboard coming up, as the viewport asks the browser to lay it out — keeps the
      // box in view rather than letting the list's foot, where the box is, slide under the dock.
      if (shrank && voiceCall().writingToAgent()) {
        voiceCall().keepComposerInView();
        return;
      }
      // `#429 keyboard-hides-bar`: the channel's box and a reply in the stream as well, where they were in view.
      if (keepWrittenBox(area, seen, now)) return;
      // While the Documents pane stands in this scroller, its reader is
      // placed by its own landing (a document's first open lands at its
      // top, `#1264`), and dock growth under it — the bar re-dressing
      // for the reader — must not take that reader to the document's
      // foot (`#1541`, whose faster open let this report land after the
      // document's landing). The note above still stands, so growth is
      // reckoned afresh when a list comes back.
      if (screens.view() === "docs") return;
      if (grew > 0 && seen !== null && seen.gap !== undefined) {
        if (seen.gap <= BOTTOM_SLACK_PX) deps.toFoot(area);
        return;
      }
      if (grew > 0 && atBottom(area, BOTTOM_SLACK_PX + grew)) {
        deps.toFoot(area);
      }
    });
    // The watcher above is placed on the scroller, and on the list itself (`#2617`): a row
    // above a jump's landed target settling taller outside any keeper mutation (a summary
    // or an image arriving in a row already drawn) changes the list's own height and moves
    // the target with it, and only the jump anchor's re-place — asked first in that
    // callback — puts it back. The dock reckoning in the same callback reads only the
    // scroller's and the dock's heights, so a list-height report changes nothing there.
    const dockWatch = watchers[watchers.length - 1] as SizeWatcher;
    dockWatch.observe(el("scroll-area"));
    try {
      dockWatch.observe(el("discord-log"));
    } catch { /* a list this page has not drawn */ }
    // `#229 desktop-two-column`. The same for the right column's reader, under the same dock.
    //
    // `#281 view-keys` x `#280 scroll-stability`. And for the cards, beside Main or across the window as the
    // thread list. There the dock is only as wide as the reading column, so at a desk it wraps where two
    // columns' dock spans the window and does not: on a reload in the thread list the cards were put at
    // their foot and the dock's last button came about 30 ms later, a second row that left the list 43px
    // above its foot for good, since nothing after the placement took it the rest of the way. This does,
    // whatever grew the dock and whenever: a reload, a view key, a channel's longer name. The growth is
    // reckoned from the last report, or from where the cards were last put back as the reader had them in
    // the thread list, in the column as it then stood, the card docked under it included
    // (`cardsPlacedUnderLists`).
    watch(() => {
      const area = leftEl("side-scroll");
      const now = { list: area.clientHeight, dock: heightUnderLists() };
      const seen = underLists.side();
      const grew = seen !== null && seen.list > 0 && screens.screen() === "main" ? now.dock - seen.dock : 0;
      // `#336 draft-return-thread-list`. Not a report from another screen, where the column is not drawn: back on
      // the main screen the growth is reckoned from the column as the reader left it, so a send card that docked
      // under the thread list while Settings or Help was up is the dock growing under them, as it is when it
      // comes while they are on the list. Taken from the hidden column instead, it was no growth at all, and a
      // reader who had left from the foot of the cards came back the card's height above it.
      if (screens.screen() === "main") underLists.noteSide(now);
      // `#429 keyboard-hides-bar`. A box being written in this list, kept in view as the keyboard shrinks it.
      if (screens.screen() === "main" && keepWrittenBox(area, seen, now)) return;
      if (sideColumnUp() && screens.view() === "discord" && columns.side.mode === "list") {
        if (!cardsDrawn.opening() && grew > 0 && atBottom(area, BOTTOM_SLACK_PX + grew)) followFoot(area);
        return;
      }
      if (!sideShowing()) return;
      inColumn(columns.side, () => {
        if (entryLandingHolds()) {
          placeEntryLanding(entryState().landing.row, entryState().landing.first);
          return;
        }
        if (keepFilterHold()) return;
        if (grew > 0 && atBottom(area, BOTTOM_SLACK_PX + grew)) followFoot(area);
      });
    }).observe(leftEl("side-scroll"));
  }
  // `#280 scroll-stability`. THE RIGHT COLUMN'S READER ON ITS NEWEST LINE STAYS ON IT while what is in
  // the list changes size under them with nothing scrolled. The cards are why: the one under the pointer
  // is drawn whole (`#257 summary-truncation`), which in Chromium left the list of threads 43px above its
  // foot the moment the mouse came to rest on its last card — "the thread view also feels like it is not
  // starting out scrolled all the way to the bottom" — and further from it than the slack, the reader had
  // stopped following the threads that moved to the foot. A thread on the right is kept the same way, and
  // so are the same cards across the window as the thread list (`#281 view-keys`).
  //
  // What the reader was doing is the list's state at its LAST SCROLL: a browser delivers scroll events
  // before it reports sizes in the same frame, so a scroll this page made — a landing, a jump, a place
  // kept across a redraw — has been noted by the time a size it changed in the same task is reported,
  // and a reader the page put somewhere else is not "on the newest line" here. Nothing else moves:
  //
  //   * A READER UP THE LIST is left exactly where they are. The browser's own scroll anchoring holds
  //     the card or row they are on through a change above it, and every redraw holds it itself
  //     (`keepingCardPlace`, `settleAfterRead`).
  //   * A LIST TOO SHORT TO SCROLL has its reader at its head as much as at its foot: growing past the
  //     screen, it opens downward under them.
  //   * NOT A RESIZE OF THE COLUMN, nor a change of what it shows — the cards or a thread, another thread,
  //     another screen — which have rules of their own (`#207`, `#218`); the state is noted afresh instead.
  //   * NOT A PLACE ANOTHER RULE HOLDS: a thread's landing on its first unread (`#221`), a message a
  //     filter change holds (`#243`), and the step back a walk for the search holds still (`#262`).
  //
  // Main is left as `#207 scrollback-jump` decided: every redraw and every read that changes its rows keeps
  // the reader itself (`preservingScroll`, `settleAfterRead`), and a newest message growing under a reader
  // on its newest line with nothing redrawn offers the jump to its end.
  if (deps.canWatchSizes()) {
    const area = leftEl("side-scroll");
    let footing: Footing | null = null;
    // What the column is showing: a change of it is not the content changing under the reader. Beside Main
    // or on its own as the thread list (`#281 view-keys`), which is a change of what it shows too.
    const contextOf = () => (sideColumnUp()
      ? `${layoutShown.columns() ? "two" : "list"}|${screens.screen()}|${screens.view()}|${columns.side.mode}|${inColumn(columns.side, () => `${channelContextKey()}|${pinsView().only}`)}`
      : "one");
    // On the newest line, and scrolled to it. What the column shows is noted only by this observer's
    // passes, which a change of it always brings: not on every scroll event.
    // `#2230 vibe-talk-reading-row-stays-put`: the thread's newest row, so a pass can tell a reply that
    // arrived from rows that changed size. The cards keep `#280`'s rule (a card a reply moved to the foot).
    const threadNewest = (): string | null => {
      if (columns.side.mode === "list") return null;
      const rows = [...leftEl("side-log").children].filter((row) => row.hasAttribute("data-id"));
      return rows.length ? (rows[rows.length - 1] as Element).getAttribute("data-id") : null;
    };
    const note = (context = footing ? footing.context : ""): void => {
      footing = { foot: area.scrollTop > 0 && atBottom(area), width: area.clientWidth, height: area.clientHeight, context,
        newest: threadNewest() };
    };
    // Whether the reader may be kept on the newest line now: the right column on screen, and no other rule
    // holding a place in it.
    const free = () => {
      if (!sideColumnUp() || screens.screen() !== "main" || screens.view() !== "discord") return false;
      if (columns.side.mode === "list") return !cardsDrawn.opening();
      return inColumn(columns.side, () => {
        return !entryLandingHolds() && heldFilterRow() === null && !searchWalkAnchored()
          && !(deps.jumpAnchorHolds && deps.jumpAnchorHolds());
      });
    };
    listen(area, "scroll", () => note(), { passive: true });
    const footKeeper = watch(() => {
      // `#459 pack-keeps-card-still`. The room held for a card fitted to the rows first: what came at the foot
      // takes its place, before anything that follows the foot measures it.
      fitOverextend(area);
      // `#338 column-overscroll`. A reader in the room past the foot, the last card changing size under them.
      holdOverscrollReader(area);
      const was = footing;
      const context = contextOf();
      // `#2076`: a user-caused height change settling in this list is held by its
      // touched row's top (the scroll owner's hold), never taken to the foot here.
      // `#2230` (owner 370): nor a reply that arrived in the thread: it lands below the row being read,
      // and the read behind it offers the jump; only rows that changed size are followed here.
      const arrived = was !== null && was.newest !== undefined && was.newest !== null && threadNewest() !== was.newest;
      if (was && was.foot && was.width === area.clientWidth && was.height === area.clientHeight &&
          was.context === context && !atBottom(area, 1) && free() && !arrived &&
          !(deps.userChangeActive && deps.userChangeActive())) {
        followFoot(area);
      }
      note(context);
    });
    // Not the room past the foot (`#338 column-overscroll`), nor the room held for a card (`#459
    // pack-keeps-card-still`), which are the page's own and no content.
    for (const box of area.children) {
      if (box !== leftEl("side-overscroll") && box !== leftEl("side-overextend")) footKeeper.observe(box);
    }
  }
  // `#1144 scrollback-typing-jump`. MAIN'S READER AT ITS FOOT, WRITING, STAYS AT IT as what is in
  // the list changes size under them with nothing scrolled and nothing redrawn: a row at the foot
  // laid out again taller (an image, an embed, a streamed line settling) took the composer at the
  // list's foot down with it until the next key, and left its reader above the slack, no longer
  // following. The right column's keeper above is the shape, with one difference that is the
  // point: follow is ONE STATE, noted only from the reader's own scrolls (a touch, a press, a
  // wheel, as the keyboard's are) and from where the list opened — never from a scroll the
  // browser made revealing the caret in the box, nor from one this page made. Only while a box
  // in the list is being written in: a reader at the foot not writing is #207's, offered the jump.
  if (deps.canWatchSizes()) {
    const area = el("scroll-area");
    let footing: Footing | null = null;
    let readerScrolled = false;
    let typedAt = -Infinity;
    // The layout is part of what the list shows: the thread list over Main, or two columns,
    // leaves Main's reader clamped at a foot that is only that layout's geometry, and a
    // note taken there is not a note of the list that comes back (`#1251 scroll-single-owner`).
    const contextOf = () => `${screens.screen()}|${screens.view()}|${channelContextKey()}|${pinsView().only}|${layoutShown.columns()}|${layoutShown.threadList()}`;
    const note = (foot: boolean, context: string): void => {
      footing = { foot, width: area.clientWidth, height: area.clientHeight, context };
    };
    note(area.scrollTop > 0 && atBottom(area, FOLLOW_REST_PX), contextOf());
    for (const type of ["touchstart", "pointerdown", "wheel"]) {
      listen(area, type, () => { readerScrolled = true; }, { capture: true, passive: true });
    }
    listen(area, "input", () => { typedAt = Date.now(); }, { passive: true });
    let lastHeight: number | null = null;
    let lastTop = 0;
    listen(area, "scroll", () => {
      // A scroll in the instant after text went in, with no reader's hand in it, is the browser
      // revealing the caret: it never turns follow on. The reader's own scrolls, and the page's
      // landings at the foot (a list opening, the Newest chip), note where the reader stands.
      const reveal = !readerScrolled && Date.now() - typedAt < 150;
      const wasReader = readerScrolled;
      readerScrolled = false;
      // A scroll the browser made to keep the reader's rows still while the list changed size
      // under them (its scroll anchoring, as a row at the foot is laid out taller) is not the
      // reader moving either: their place is the keeper's size pass to decide, below.
      const heightNow = area.scrollHeight;
      const anchored = !wasReader && lastHeight !== null && heightNow !== lastHeight &&
        Math.abs(area.scrollTop - lastTop) <= Math.abs(heightNow - lastHeight);
      lastHeight = heightNow;
      lastTop = area.scrollTop;
      if (reveal && footing && !footing.foot) return;
      if (anchored && footing && footing.foot && !atBottom(area, FOLLOW_REST_PX)) return;
      // While a switch's re-take is owed (`invalidateDock`), a scroll of the scroller —
      // the other list's, or the browser clamping this one as its rows go and come — does
      // not seed Main's follow: the foot keeper's re-take below is the first word on it.
      if (footStale) return;
      note(area.scrollTop > 0 && atBottom(area, FOLLOW_REST_PX), footing ? footing.context : contextOf());
    }, { passive: true });
    mainFollowNow = () => !footStale && footing !== null && footing.foot && footing.context === contextOf();
    // `#2395 vibe-talk-reply-box-covers-last-card`: a reply's box open in the stream (its mount drawn,
    // in either column) holds the foot keeper: the room the box keeps under its row is not chased to
    // the foot, and the row being answered stays where Reply left it.
    const inlineReplyOpen = () => ["column-reply", "side-reply"].some((id) => {
      const mount = leftEl(id) as HTMLElement | null | undefined;
      return Boolean(mount) && !(mount as HTMLElement).hidden;
    });
    const free = () => screens.screen() === "main" && screens.view() === "discord" && writingIn(area)
      && !entryLandingHolds() && heldFilterRow() === null && !searchWalkAnchored() && !quickReplyHolds(area)
      && !(deps.jumpAnchorHolds && deps.jumpAnchorHolds()) && !inlineReplyOpen();
    const mainFootKeeper = watch(() => {
      // The view switched since this note was seeded: re-take it from where the reader
      // stands in the list now shown, and follow nothing on this pass (`invalidateDock`).
      // A report while the other list stands (these rows hidden) does not spend it.
      if (footSwitches !== switchCount && el("discord-log").hidden) return;
      if (footSwitches !== switchCount) {
        footSwitches = switchCount;
        footStale = false;
        note(area.scrollTop > 0 && atBottom(area, FOLLOW_REST_PX), contextOf());
        return;
      }
      const was = footing;
      const context = contextOf();
      // `#2076`: as the right column's keeper — a user-caused change settling here
      // is held by its touched row's top, not taken to the foot.
      if (was && was.foot && was.width === area.clientWidth && was.height === area.clientHeight
          && was.context === context && !atBottom(area, 1) && free()
          && !(deps.userChangeActive && deps.userChangeActive())) {
        // To the rows' foot, not past it: room the keyboard keeps under the composer (its inset
        // and the list's end padding past the fitted foot, `#2277`) stays below the keys.
        if (footTop) deps.toPosition(area, footTop(area));
        else followFoot(area);
      }
      // A change of what the list shows (another screen, view, channel or thread) places the
      // reader itself: follow is re-seeded from where they stand now, not carried over it.
      if (was && was.context !== context) note(area.scrollTop > 0 && atBottom(area, FOLLOW_REST_PX), context);
      else if (was) note(was.foot, context);
    });
    for (const box of area.children) mainFootKeeper.observe(box);
  }
  // `#214 reply-arrow`. Where an arrow meets the row directly above it is layout, and layout changes
  // without a redraw: the window resized or turned, the reading column dragged, the reader's type
  // size, a row folding or opening above an arrow. So the channel's list is watched, and the arrows
  // measured again once the observer has returned, as the lists' watch decides the jump (`mountListWatch`).
  // Measuring only moves drawings that are out of the flow, so it cannot resize the list and come round again.
  if (deps.canWatchSizes()) {
    let measureDue = false;
    watch(() => {
      if (measureDue) return;
      measureDue = true;
      setTimeout(() => {
        measureDue = false;
        measureReplyArrows();
      }, 0);
    }).observe(el("discord-log"));
    // `#229 desktop-two-column`. And the right column's, in its column.
    let sideMeasureDue = false;
    watch(() => {
      if (sideMeasureDue) return;
      sideMeasureDue = true;
      setTimeout(() => {
        sideMeasureDue = false;
        if (sideShowing()) inColumn(columns.side, measureReplyArrows);
      }, 0);
    }).observe(leftEl("side-log"));
  }
  return {
    unmount() {
      unlisten();
      for (const watcher of watchers.splice(0)) watcher.disconnect();
    },
    followingMain: () => mainFollowNow(),
    invalidateDock() {
      switchCount++;
      footStale = true;
    },
  };
}
