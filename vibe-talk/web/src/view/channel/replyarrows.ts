// Following a reply up to what it answers (`#204 reply-arrow`, `#214 reply-arrow`, `#215
// reply-coalesce`'s one tap, `#226 page-energy-profile`, `#228 reply-visible`; `#624
// voice-page-modularity`, moved from the legacy script into view/channel for the plan's step 17):
// the arrow in a reply's gutter, the jump to the message it answers (on screen, in All, or
// further back), the way back, and where each adjacent arrow meets the row above. The columns'
// records, the list and everything the jump walks are handed in; the words are the page's.

import { DISCORD_PAGE_LIMIT } from "../../core/channels/index.ts";
import { idsOf, rowShown } from "./rows.ts";
import { replyArrowOf, setArrowReach, setMarkerLift } from "./replies.ts";
import { PULL_WAIT_MS } from "./pull.ts";
import { expandLandedRow } from "./fold.ts";
import { visibleBand } from "../dom/index.ts";

/** How far below the floating line a row lands, so its top edge is not flush against the pill. */
export const REPLY_LANDING_GAP_PX = 8;

/** A reply jump's ticket: bumped by each tap, and a walk whose ticket has moved on stops. */
export interface ReplyJumpTicket {
  current(): number;
  bump(): void;
}

/** A row of the list, with the arrow this owner puts on a reply's row. */
export interface ReplyArrowRow extends HTMLElement {
  replyArrowButton?: HTMLElement | null;
}

/** A column's own record of its reply arrows and jumps (`freshReplyArrows`). */
export interface ReplyArrowsState {
  back: { id: string; context: string } | null;
  landed: { row: ReplyArrowRow; timer: ReturnType<typeof setTimeout> } | null;
  tap: { arrow: HTMLElement; jump: () => void; timer: ReturnType<typeof setTimeout> } | null;
  settling: ReturnType<typeof setTimeout> | null;
  held: number;
  owed: boolean;
  countsDrawn: boolean;
}

/** A fresh record of a column's reply arrows (`freshReplyArrows`). */
export function freshReplyArrows(): ReplyArrowsState {
  return { back: null, landed: null, tap: null, settling: null, held: 0, owed: false, countsDrawn: false };
}

/** What the reply arrows and the jump walk are handed by the page. */
export interface ReplyArrowsDependencies {
  el(id: string): HTMLElement;
  leftEl(id: string): HTMLElement;
  inThisColumn<A extends unknown[]>(fn: (...args: A) => void): (...args: A) => void;
  guardQuietly(fn: (...args: never[]) => unknown): (...args: never[]) => unknown;
  gatherFromReply(row: ReplyArrowRow): void;
  filterState(): { hold: unknown };
  endFilterWalk(): void;
  endSearchWalks(): void;
  selectLanded(row: ReplyArrowRow): void;
  setSearchOpen(open: boolean): void;
  openReadRun(row: ReplyArrowRow): void;
  renderScrollTools(): void;
  /** Move the list by a measured delta, through the scroll owner (`#1251 scroll-single-owner`). */
  nudge(area: HTMLElement, delta: number): void;
  setStatus(text: string): void;
  channelContextKey(): string;
  heldMessage(id: string): unknown;
  inView(message: unknown, view: string, threadId: string | null): boolean;
  selection(): { view: string; threadId: string | null };
  threading(): boolean;
  olderPages(): { moreAbove: boolean; cursor: unknown; inFlight?: boolean; pendingAt?: string | null };
  viewKey(): string;
  channelCanon(): { views: Map<string, { more?: boolean }> };
  selectedChannelId(): unknown;
  changeChannelView(view: string): Promise<void>;
  channelReadsBusy(): boolean;
  loadOlder(): Promise<void> | null;
  /**
   * `#2426` R3, links always work: the target and its neighbours from the server's copy, as an island
   * of the view (readcore `jumpAround`). True when the target is now held. Absent: the walk alone.
   */
  jumpAround?(target: string, place?: (box: HTMLElement) => void): Promise<boolean>;
  /** The one target landing (`#2617`, `createTargetLanding`): places the row and arms its stay-put hold. Optional in doubles. */
  landOnTarget?(row: HTMLElement, id: string, place: (row: HTMLElement) => void): boolean;
  /**
   * `#3469`: the credential a seek belongs to, captured as it starts, as a closure answering
   * whether it still stands. Optional in doubles, where it always stands.
   */
  captureCredential?(): () => boolean;
  walkCursorOwed(): boolean;
  hidingRead(): boolean;
  timelineMessages(): readonly { id: unknown }[];
  hiddenEmpty(message: unknown): boolean;
  readHiding(): boolean;
  layoutColumns(): boolean;
  columnSteps(): { pause(): void; resume(): void };
  activeArrows(): ReplyArrowsState;
  replyJumpTicket(): ReplyJumpTicket;
}

/** The reply arrows, the jump and its way back, as the page calls them. */
export interface ReplyArrows {
  readonly replyJumpTicket: ReplyJumpTicket;
  replyArrows(): ReplyArrowsState;
  dropReplyArrowTap(): void;
  replyArrow(row: ReplyArrowRow): HTMLElement;
  rowHolding(id: string): ReplyArrowRow | null;
  listPlaceTop(area: Element): number;
  floatingClearance(area: Element): number;
  drawnTop(row: Element): number;
  rowOnScreen(row: Element): boolean;
  revealRow(row: ReplyArrowRow, center?: boolean): void;
  putOutLanding(row: ReplyArrowRow): void;
  /** End the landing in this column, whatever row it is on: its flash and its re-assert (`#2261`). */
  endLanding(): void;
  replyReturnRow(): ReplyArrowRow | null;
  backToReply(): void;
  landOnAnswered(target: string, from: string): boolean;
  answeredElsewhere(id: string): boolean;
  historyReadToStart(): boolean;
  jumpToAnswered(reply: ReplyArrowRow): Promise<void>;
  seekMessage(target: string, arrive: () => unknown, openAll: () => unknown): Promise<void>;
  measureReplyArrows(): void;
  holdingReplyArrows(draw: () => void): void;
  rootFontPx(): number;
}

/** Make the reply arrows and the jump from the page's columns, list and reads. */
export function createReplyArrows(deps: ReplyArrowsDependencies): ReplyArrows {
  // arrow from the left side of the box pointing upward. And clicking on the arrow should jump to
  // the message it is a reply to."
  //
  // So a reply is inset from the left by one touch target, and that gutter holds an arrow: out of
  // the row's left side, round the corner and up. It is a BUTTON the full width of the gutter at the
  // head of the row, and a tap on it takes the reader to the message the reply answers. Where that
  // message is decides what the tap has to do, in this order:
  //
  //   1. ON SCREEN in this view, in a row of its own or as one constituent of a combined row. That
  //      row is scrolled to the head of the list, under the floating pill and glass, and lit for a
  //      moment.
  //   2. NOT A MESSAGE THIS VIEW SHOWS — a thread reply seen from Main, a main-channel message seen
  //      from inside a thread — or one the page has never read: the tap opens All. All is the one
  //      view that holds every message, so it is the one view in which "not found" means not in the
  //      channel; and the reply itself is in it too, which keeps the way back one tap away. It is
  //      opened the way the picker opens it, so it is also the view this channel is kept in
  //      (`#205 channel-view-memory`): the page reopens where the reader was left, as for any change
  //      of view. All that has to be read is waited for, behind any read already on the wire.
  //   3. FURTHER BACK THAN WHAT IS LOADED: older pages are read, at most REPLY_JUMP_PAGES of them,
  //      and the status line says so as each one is asked for. Bounded, because a message deleted
  //      upstream is never found, and an unbounded walk would read the whole channel looking for it.
  //   4. NOT FOUND: the status line says which — older than what is loaded even after the walk, or
  //      not in the channel's history at all — rather than leaving a tap that visibly did nothing.
  //      The second only when a read has said the history ends there (`historyReadToStart`).
  //
  // Every one of those sentences is short, because the status line is one line, ellipsised: on a
  // 360px phone about 38 characters of it show, and a sentence whose point came after that showed
  // only its preamble.
  //
  // THE WAY BACK is a chip, "Back to reply", over the list beside the Bookmark chip. Leaving the reader where
  // the jump put them, and letting them scroll back, is what happens when the reply is still on
  // screen after the jump, and then no chip is offered. But a reply whose question was five pages up
  // is five pages down from where the tap landed, and the standing rule of this page is that the
  // reader does not lose their place (`#47 scrollback-stability`). The chip goes once it is used,
  // once the reply is back on screen however it got there, and once the list it points into is no
  // longer the one on screen.
  //
  // NONE OF THE ROW'S OWN ACTS FIRE. The arrow is inside the row, and a tap on the row folds it or
  // reads it aloud (`tapRow`): the arrow's click stops at the arrow. A finger that comes down on the
  // arrow is not the start of a swipe or a press-and-hold on the row either (`swipeable`).
  //
  // TWO TAPS are another act: they gather the conversation the reply is in under its first message
  // (`#215 reply-coalesce`, below). So one tap waits `REPLY_DOUBLE_TAP_MS` before it jumps, long enough
  // to know a second is not coming. And since `#214 reply-arrow` the arrow is one of two, drawn by
  // whether the row above is the message it answers; see the section after this one.

  /** How many older pages one tap on a reply's arrow may read, looking for what the reply answers.
   * Counted in rows (`#2851`): partial pages spend only the rows they bring. */
  const REPLY_JUMP_PAGES = 5;

  /**
   * How many no-progress steps back one walk waits out (`#1911`): since
   * `#1886` a step back the server's copy cannot prove is answered with an
   * empty page at the same cursor while the provider read fills the cache in
   * the background, so a step that moved nothing proves nothing about where
   * the message is and must not spend one of the walk's pages. Bounded, like
   * the pages: a target the fill never brings is still given up on.
   */
  const REPLY_JUMP_STALLS = 10;

  /** How long the row a jump lands on stays lit: long enough to find, gone before it is clutter. */
  const REPLY_LANDED_MS = 2000;

  /** The arrow's accessible name and its tooltip. No channel data in it, for the reason Reply has none. */
  const REPLY_JUMP_NAME = "Jump to the message this answers";

  /**
   * Every tap on an arrow takes a ticket, and a walk whose ticket has moved on stops where it is: a generation,
   * bumped by each tap and by the way back from a jump (web/src/core/sync `createStreamGeneration`, `#624
   * voice-page-modularity`).
   */
  const replyJumpTicket = deps.replyJumpTicket();


  /** The column being worked on's record of its reply arrows (`freshReplyArrows`). */
  function replyArrows(): ReplyArrowsState {
    return deps.activeArrows();
  }

  // The reply the last jump left, as `{ id, context }`, while "Back to reply" is offered; else null. Kept per column: `replyArrows().back` (`freshReplyArrows`, `#624 voice-page-modularity`).

  // The row lit by the last landing, and the timer that puts it out. Kept per column: `replyArrows().landed` (`freshReplyArrows`, `#624 voice-page-modularity`).

  /**
   * How long a tap on a reply's arrow waits to learn whether a second tap follows, in milliseconds.
   * `#215 reply-coalesce`: two taps gather the conversation the reply is in under its first message,
   * and one tap still jumps to the message it answers.
   *
   * WHY A DELAY AT ALL. The first tap of two cannot be told from a single tap until the second has
   * had its chance to arrive, and the owner asked that a double tap never first jump away — a jump
   * scrolls the list, and the second tap would then land on whatever the scroll put under the
   * finger. So a single tap waits this long. A quarter of a second is about the shortest window in
   * which a deliberate double tap reliably lands, mouse or thumb, and short enough that the jump
   * still reads as the answer to the tap.
   */
  const REPLY_DOUBLE_TAP_MS = 250;

  // The first tap on an arrow, waiting for a possible second, as `{ arrow, jump, timer }`; else null. Kept per column: `replyArrows().tap` (`freshReplyArrows`, `#624 voice-page-modularity`).

  /*
   * The timer of the moment after two taps on an arrow gathered, while taps on an arrow or on the X are
   * ignored; else null. A third tap that close is the same gesture running on, not a new one — a hand
   * that taps three times, or a mouse that reports three clicks — and it lands where the gathering has
   * just changed what is under the finger: on the X that has appeared in the gutter, which would put
   * the replies straight back, or on an arrow, which would wait and then jump away from them.
   **/
  // Kept per column: `replyArrows().settling` (`freshReplyArrows`, `#624 voice-page-modularity`).

  /** Forget a tap on an arrow still waiting to jump: the list it would have jumped in is going. */
  function dropReplyArrowTap(): void {
    const tap = replyArrows().tap;
    if (tap) clearTimeout(tap.timer);
    replyArrows().tap = null;
  }

  /**
   * The control in a reply's gutter. `li` is the reply's own row.
   *
   * One tap jumps to the message the reply answers; two, within `REPLY_DOUBLE_TAP_MS`, gather the
   * conversation the reply is in under its first message (`#215 reply-coalesce`, `conversationHead`),
   * and a third that soon after is ignored (`replyArrows().settling`). Counted from the clicks themselves
   * rather than from `dblclick`, which a phone does not reliably send for two taps — and a keyboard's
   * Enter, pressed twice, is two clicks as well.
   */
  function replyArrow(li: ReplyArrowRow): HTMLElement {
    const arrow = document.createElement("button");
    arrow.className = "reply-jump";
    arrow.setAttribute("type", "button");
    arrow.setAttribute("aria-label", REPLY_JUMP_NAME);
    // The tooltip says what the second tap does, where a pointer can rest to read it. The accessible
    // name stays what one tap does.
    arrow.setAttribute("title", `${REPLY_JUMP_NAME}. Double-tap to gather its whole conversation.`);
    // Which of the two arrows `#214 reply-arrow` draws, decided by `renderReplyLinks` once the row is
    // in the list: the row above is the one it answers, or it is not.
    arrow.setAttribute("data-reply-style", "disconnected");
    // The arrow itself is drawn by web/voice.css on this empty span: a line out of the row's side,
    // round the corner and up, with a head on it. Drawn rather than typed, because a glyph is
    // whatever the phone's font makes of it — "↰" is a hairline in one font and an emoji in
    // another — and the owner asked for something he could see.
    const mark = document.createElement("span");
    mark.className = "reply-jump-mark";
    mark.setAttribute("aria-hidden", "true");
    arrow.append(mark);
    // `#228 reply-visible`. On the row, for the pass that asks which replies are joined to the row
    // above by this arrow (`renderReplyCounts`), without walking the row for it.
    li.replyArrowButton = arrow;
    arrow.addEventListener("click", deps.inThisColumn((event: Event) => {
      // The row's own tap handler would fold the row, or start reading it aloud in reading mode. It
      // already ignores a click on a button, and this does not rely on that: the click ends here.
      if (event) event.stopPropagation();
      if (replyArrows().settling !== null) return;
      const tap0 = replyArrows().tap;
      if (tap0 && tap0.arrow === arrow) {
        dropReplyArrowTap();
        replyArrows().settling = setTimeout(deps.inThisColumn(() => {
          replyArrows().settling = null;
        }), REPLY_DOUBLE_TAP_MS);
        deps.guardQuietly(() => deps.gatherFromReply(li))();
        return;
      }
      // A first tap on ANOTHER arrow still waiting is that arrow's single tap, and it is taken now:
      // the reader has moved on to this one, and dropping it would be a tap that did nothing.
      const waiting = replyArrows().tap;
      if (waiting) {
        clearTimeout(waiting.timer);
        replyArrows().tap = null;
        waiting.jump();
      }
      // Both bound to this column: the wait ends in a later task. `#229 desktop-two-column`.
      const tap = {
        arrow,
        jump: deps.inThisColumn(() => deps.guardQuietly(() => jumpToAnswered(li))()),
        timer: setTimeout(deps.inThisColumn(() => {
          if (replyArrows().tap === tap) replyArrows().tap = null;
          tap.jump();
        }), REPLY_DOUBLE_TAP_MS),
      };
      replyArrows().tap = tap;
    }));
    return arrow;
  }

  /** The row on screen that holds message `id`: its own row, or the combined row it is part of. */
  function rowHolding(id: string): ReplyArrowRow | null {
    return ([...deps.el("discord-log").children].find((row) => idsOf(row).includes(String(id))) as ReplyArrowRow | undefined) || null;
  }

  /**
   * The top of the list's PLACE, in viewport pixels: its box's top, less the room its top edge is moved
   * down by — the pill's line (`#324 live-pill-covers-row`), or what hangs under the open search bar on a
   * narrow phone (`#251 author-filter`), both in web/voice.css. Steady as that room comes and goes, which
   * opening and closing the search does, so a height in the window measured from here is the same height
   * after it. The list's own top moves with the room, and a row put back by it moved with it.
   *
   * @param {Element} area
   */
  function listPlaceTop(area: Element): number {
    const top = area.getBoundingClientRect().top;
    const style = typeof window.getComputedStyle === "function" ? window.getComputedStyle(area) : null;
    return top - (style ? parseFloat(style.marginTop) || 0 : 0);
  }

  /**
   * Where the floating line over the head of the list ends, in viewport pixels: the bottom of the
   * freshness pill, of the search bar, or of the chrome hanging under that bar, whichever is lower,
   * or the list's own top when none is up. A row put any higher than this is under them.
   */
  function floatingClearance(area: Element): number {
    let clear = area.getBoundingClientRect().top;
    // `#229 desktop-two-column`. The pill and the glass float over the left column only.
    if (area !== deps.leftEl("scroll-area")) return clear;
    // `#2721`: any notice banner shown at the head of `#screen-main` (the summaries
    // banner, the connection banner) bounds the visible area too. Both stand in
    // flow above the scroller today, so the scroller's own top already sits below
    // them; taking their bottoms keeps the one head clearance true if a banner
    // ever floats. `#2720`'s dismissed-state marker is likewise in flow in the
    // banner's slot, so it is covered by the scroller-top term and needs no id here.
    // `#3506`: the bucket panel and the Links menu stand in that stack
    // too. The list's own top edge moves below the discs and the menu,
    // but the panel floats over the head room below them, so a landing
    // priced from the bar alone put its row under the chips.
    for (const id of ["channel-freshness", "search-float", "link-kinds", "search-bucket-row",
      "connection-banner", "summarizer-health-banner"]) {
      const node = deps.el(id);
      if (node.hidden) continue;
      const box = node.getBoundingClientRect();
      if (box.height > 0) clear = Math.max(clear, box.bottom);
    }
    return clear;
  }

  /**
   * Where `row` starts on screen, in viewport pixels: the top of its tile, or of the lines it draws above
   * the tile in the room it keeps there — a day's rule or a gap's line (`#250 date-separators`, `#249
   * search-highlight`), and the bookmark's line when it is above the row (`#240 reading-bookmark`).
   *
   * `#324 live-pill-covers-row`. A landing put the TILE just under the floating line, so the lines over
   * it were put above the line: entering a thread landed on its root and drew the root's date rule under
   * "Live · updated". A row is landed by where it starts.
   *
   * @param {Element} row
   */
  function drawnTop(row: Element): number {
    let top = row.getBoundingClientRect().top;
    for (const child of row.children) {
      const classes = String(child.className).split(/\s+/);
      const above = (classes.includes("row-seam") && !classes.includes("row-seam-below")) ||
        (classes.includes("bookmark-line") && row.getAttribute("data-bookmark") === "above");
      if (!above) continue;
      const box = child.getBoundingClientRect();
      if (box.height > 0) top = Math.min(top, box.top);
    }
    return top;
  }

  /**
   * Where the list the reader can actually see ends, in viewport pixels (`#2147
   * vibe-talk-linked-jump-centers-target`): the scroller's own foot, cut by the
   * shrunk visual viewport when the on-screen keyboard is up, and by the top of
   * a Discuss sheet that spans the list's whole width (the phone sheet stands
   * over the list's foot; a desk panel beside the list cuts nothing off it).
   */
  function visibleListFoot(area: Element, head: number): number {
    const box0 = area.getBoundingClientRect();
    let foot = box0.bottom;
    // The scroller's own viewport, where it reports one: its rect can run
    // taller (a fixture's content-tall box, a layout viewport under a
    // keyboard), and only the client height is ever on screen at once.
    if (area.clientHeight > 0) foot = Math.min(foot, box0.top + area.clientHeight);
    try {
      if (typeof window !== "undefined") { const shown = visibleBand(window); if (shown.height > 0) foot = Math.min(foot, shown.bottom); }
    } catch (_error) {
      // No visual viewport to read: the scroller's own foot stands.
    }
    try {
      const panel = deps.el("discuss-panel");
      if (panel && !panel.hidden && typeof panel.getBoundingClientRect === "function") {
        const box = area.getBoundingClientRect();
        const sheet = panel.getBoundingClientRect();
        if (sheet.height > 0 && sheet.left <= box.left + 1 && sheet.right >= box.right - 1 &&
          sheet.top > head && sheet.top < foot) foot = sheet.top;
      }
    } catch (_error) {
      // No Discuss sheet to measure: the scroller's own foot stands.
    }
    return foot;
  }

  /** Whether any of `row` shows between the floating line and the foot of the list. */
  function rowOnScreen(row: Element): boolean {
    const area = deps.el("scroll-area");
    const box = row.getBoundingClientRect();
    const head = floatingClearance(area);
    return box.bottom > head && box.top < visibleListFoot(area, head);
  }

  /**
   * Put `row` on screen and light it for a moment: at the head of the list, just under the
   * floating line, or — for a linked-message landing (`center`, `#2147`) — in the middle of
   * the list area the reader can actually see (above a phone Discuss sheet, inside the
   * keyboard-shrunk viewport; see `visibleListFoot`).
   *
   * At the HEAD rather than centred by default, because what follows a question is usually
   * its answer: the most room below the row is the best chance the reply is still on screen,
   * and then there is nothing to come back from. A row nearer the end of the list than a
   * screenful stops where the list does (the scroller clamps the write); a centred row
   * taller than the visible area aligns its top under the floating line instead.
   */
  function revealRow(row: ReplyArrowRow, center = false): void {
    // `#1585 linked-message-always-expanded`. Every landing comes through here — a link,
    // a reply arrow, a reply count, a sent message — so the target is opened whole first,
    // before its height is measured: the reader asked for this message, in full.
    expandLandedRow(row);
    const area = deps.el("scroll-area");
    // The reader asked for this message: a filter change's hold, and its walk back, give way. `#243`.
    deps.filterState().hold = null;
    deps.endFilterWalk();
    const clear = floatingClearance(area) + REPLY_LANDING_GAP_PX;
    // `#580 open-in-chat-jump`, `#2147`: centred in the visible room under what floats over
    // the list, or under the top as anywhere else when it is too tall to be.
    const height = row.getBoundingClientRect().bottom - drawnTop(row);
    const foot = center ? visibleListFoot(area, clear) : area.getBoundingClientRect().bottom;
    const lead = center ? (height >= foot - clear ? clear : (clear + foot - height) / 2) : clear;
    deps.nudge(area, drawnTop(row) - lead);
    const prior = replyArrows().landed;
    if (prior) {
      clearTimeout(prior.timer);
      prior.row.removeAttribute("data-landed");
    }
    row.setAttribute("data-landed", "true");
    const landed = {
      row,
      timer: setTimeout(deps.inThisColumn(() => {
        row.removeAttribute("data-landed");
        if (replyArrows().landed === landed) replyArrows().landed = null;
      }), REPLY_LANDED_MS),
    };
    replyArrows().landed = landed;
    // `#239 single-selection`. The message the reader asked for is the one every key now acts on, and
    // the flash is on it: never a lit row beside a selected one.
    deps.selectLanded(row);
    // `#1820 vibe-talk-summary-strikethrough-live`. The nudge above is
    // measured once, but the landing's own turn is not the last word on
    // layout: the Discuss sheet's animated drop to partial, a row above
    // expanding, or content still loading can move the row off screen
    // after it — the owner's one-time "clicked back and it was NOT on
    // screen". Re-assert over the next frames, each frame the condition
    // check (no wall-clock budget): stop the moment the row is on
    // screen, leaves the list, or a newer landing replaces this one.
    // `#2147`: a centred landing is only done when it stands centred
    // (or top-aligned-tall, or at a clamped list end) — merely on screen
    // is where the sheet's drop left it, half a screen low.
    const centredNow = (): boolean => {
      const here = deps.el("scroll-area");
      const headHere = floatingClearance(here) + REPLY_LANDING_GAP_PX;
      const footHere = visibleListFoot(here, headHere);
      const boxHere = row.getBoundingClientRect();
      const heightHere = boxHere.bottom - drawnTop(row);
      if (heightHere >= footHere - headHere) return drawnTop(row) <= headHere + 12;
      const maxHere = here.scrollHeight - here.clientHeight;
      if (here.scrollTop <= 1 || here.scrollTop >= maxHere - 1) return boxHere.bottom > headHere && boxHere.top < footHere;
      return Math.abs((drawnTop(row) + boxHere.bottom) / 2 - (headHere + footHere) / 2) <= 32;
    };
    if (typeof requestAnimationFrame === "function") {
      let frames = 0;
      let lastSettled: readonly [number, number] | null = null;
      const reassert = (): void => {
        frames += 1;
        if (replyArrows().landed !== landed) return;
        if (!row.isConnected) return;
        if (center ? centredNow() : rowOnScreen(row)) return;
        if (frames > 30) return;
        const again = deps.el("scroll-area");
        const clearAgain = floatingClearance(again) + REPLY_LANDING_GAP_PX;
        const heightAgain = row.getBoundingClientRect().bottom - drawnTop(row);
        const footAgain = center ? visibleListFoot(again, clearAgain) : again.getBoundingClientRect().bottom;
        const leadAgain = center ? (heightAgain >= footAgain - clearAgain ? clearAgain : (clearAgain + footAgain - heightAgain) / 2) : clearAgain;
        deps.nudge(again, drawnTop(row) - leadAgain);
        if (center ? centredNow() : rowOnScreen(row)) return;
        // Settled and still off screen — the list is clamped at its end, or the row
        // is taller than the room for it: another frame would measure and write the
        // same place again (`#2066 vibe-talk-page-freeze`, the owner's same-value
        // write trace). A layout that is still moving changes one of these readings.
        const settled: readonly [number, number] = [again.scrollTop, drawnTop(row)];
        if (lastSettled && settled[0] === lastSettled[0] && settled[1] === lastSettled[1]) return;
        lastSettled = settled;
        if (frames <= 30) requestAnimationFrame(reassert);
      };
      requestAnimationFrame(reassert);
    }
  }

  /** Put out the flash of the last landing, unless it is on `row`. See `drawSelection`. */
  function putOutLanding(row: ReplyArrowRow): void {
    const landed = replyArrows().landed;
    if (!landed || landed.row === row) return;
    endLanding();
  }

  /**
   * End the landing standing in this column, whatever row it is on
   * (`#2261 vibe-talk-summary-link-back-race`): its flash goes out, and its
   * re-assert (`revealRow`'s per-frame loop, which asks whether its landing is
   * still the column's) stops at its next frame. Back undoing the jump that
   * made the landing calls this before it puts the reader back: a landing
   * still re-asserting would put its row back over the restored place on the
   * very next frame, and with the list then near its head an older page loads
   * and holds that wrong place for good (captured in the summary-link walk:
   * restore at 26 ms, the landing's first re-assert frame at 29 ms).
   */
  function endLanding(): void {
    const landed = replyArrows().landed;
    if (!landed) return;
    clearTimeout(landed.timer);
    landed.row.removeAttribute("data-landed");
    replyArrows().landed = null;
  }

  /**
   * The reply "Back to reply" would return to: on screen in the list the jump left it in, or null.
   * A different channel, view or thread is a different list, and the chip goes with the list.
   */
  function replyReturnRow(): ReplyArrowRow | null {
    const back = replyArrows().back;
    if (back === null) return null;
    if (back.context !== deps.channelContextKey()) {
      replyArrows().back = null;
      return null;
    }
    return rowHolding(back.id);
  }

  /** "Back to reply": where the jump started, lit as the landing was. */
  function backToReply(): void {
    const row = replyReturnRow();
    const back = replyArrows().back;
    const backId = back ? back.id : "";
    replyArrows().back = null;
    if (row) {
      // `#2617`: through the one target landing, as every jump target.
      if (deps.landOnTarget) deps.landOnTarget(row, backId, (r) => revealRow(r as ReplyArrowRow));
      else revealRow(row);
      deps.setStatus("Back at the reply.");
    }
    deps.renderScrollTools();
  }

  /**
   * Take the reader to the message `target` if a row on screen holds it, and offer the way back to
   * the reply `from` if the landing took it off the screen. False, and nothing moved, when no row
   * holds it.
   */
  function landOnAnswered(target: string, from: string): boolean {
    const row = rowHolding(target);
    if (!row) return false;
    // The reader asked for this message by name. A search that filtered it out is closed rather
    // than left standing over a row that cannot be scrolled to, because it is not drawn.
    if (String(row.className).split(/\s+/).includes("search-hidden")) deps.setSearchOpen(false);
    // ...and a run of read messages it is collapsed into is opened, for the same reason. `#221 read-modes`.
    deps.openReadRun(row);
    // `#2617`: through the one target landing, as every jump target.
    if (deps.landOnTarget) deps.landOnTarget(row, target, (r) => revealRow(r as ReplyArrowRow));
    else revealRow(row);
    const reply = rowHolding(from);
    replyArrows().back = reply && reply !== row && !rowOnScreen(reply) ? { id: from, context: deps.channelContextKey() } : null;
    deps.renderScrollTools();
    deps.setStatus("Here is the message it answers.");
    return true;
  }

  /**
   * Whether message `id` is one the view on screen cannot show: in another part of the channel, or
   * never read by this page at all, so nothing says which part it is in.
   */
  function answeredElsewhere(id: string): boolean {
    const held = deps.heldMessage(id);
    return held === null || !deps.inView(held, deps.selection().view, deps.selection().threadId);
  }

  /**
   * Whether a read has said the view on screen reaches back to the start of its history, so that a
   * message not in it is not in that part of the channel at all.
   *
   * Not the same as nothing being above the rows. A view no read has landed for yet has nothing
   * above it either: `olderPages().moreAbove` starts false. That is All, opened by a jump while another
   * read held the line, and the message the jump is for may be on the page still to come. Where the
   * provider has threads, only the store's cover for the view says which of the two it is.
   */
  function historyReadToStart(): boolean {
    if (deps.olderPages().moreAbove !== false) return false;
    if (!deps.threading()) return true;
    const cover = deps.channelCanon().views.get(deps.viewKey());
    return Boolean(cover && cover.more === false);
  }

  /** The tap on a reply's arrow. See the head of this section for the order of the four cases. */
  async function jumpToAnswered(reply: ReplyArrowRow): Promise<void> {
    const target = String(reply.getAttribute("data-reply-to") || "");
    const from = String(reply.getAttribute("data-id") || "");
    if (!target) return;
    await seekMessage(target, () => landOnAnswered(target, from),
      () => deps.threading() && deps.selection().view !== "flat" && answeredElsewhere(target));
  }

  /**
   * Bring the row holding message `target` into the list and hand it to `arrive`, which says whether
   * it was there to be acted on. The walk the arrow's jump makes, in the order the head of this
   * section gives, shared since `#215 reply-coalesce` with the gathering of a message's replies,
   * which looks for the message the same way and does something else when it finds it.
   *
   * `openAll` says whether All has to be opened before the message can be found or acted on: for the
   * jump, a message the view on screen cannot show; for the gathering, any view but All. Every call
   * takes a ticket, so a later tap, on either control, ends a walk still under way.
   */
  /**
   * `#2426` R3: put a link's box where the landing will centre its message (`revealRow`'s rule: centred
   * in the visible room under what floats over the list), so the message, when it comes, stands where
   * the box stood, centre on centre.
   */
  function placeLikeLanding(node: HTMLElement): void {
    const area = deps.el("scroll-area");
    const clear = floatingClearance(area) + REPLY_LANDING_GAP_PX;
    const box = node.getBoundingClientRect();
    const foot = visibleListFoot(area, clear);
    const lead = box.height >= foot - clear ? clear : (clear + foot - box.height) / 2;
    deps.nudge(area, box.top - lead);
  }

  async function seekMessage(target: string, arrive: () => unknown, openAll: () => unknown): Promise<void> {
    // `#3469`: whose seek this is, taken before it ends the other walks or arrives
    // anywhere. The reads below guard themselves, but a stale island answer reads
    // here as an ordinary miss and a forgotten step as one that landed, so the
    // walk itself has to know its credential went, or it walks on wherever the
    // replacement's own reads repopulated the cursor. A capture that doesn't
    // stand at once means this tap noticed the replacement and ran the forget
    // nested inside itself, so the tap drops rather than becoming the
    // replacement's first act.
    const stands = deps.captureCredential ? deps.captureCredential() : () => true;
    if (!stands()) return;
    // `#229 desktop-two-column`. The column the walk is in, which its work after every wait is done in,
    // given back before the walk's promise settles, whichever way it ends.
    const steps = deps.columnSteps();
    // A walk back for a filter change gives way to this one, which takes the reader somewhere else. `#243`.
    // So does a walk for the search. `#262 search-load-older`.
    deps.endFilterWalk();
    deps.endSearchWalks();
    try {
      replyJumpTicket.bump();
      const ticket = replyJumpTicket.current();
      const channel = String(deps.selectedChannelId());
      // `#3469`: whether this walk is still the reader's — its ticket, its
      // channel and the credential it captured, asked as one wherever the
      // ticket was asked alone, and where nothing asked at all: leaving a
      // wait, before each read it starts, and before its final line. The
      // forget replaces the older record whole and often reopens the very
      // context a walk captured, so neither the ticket nor the context can
      // tell a replacement from an ordinary miss.
      const mine = () => stands() && ticket === replyJumpTicket.current() &&
        String(deps.selectedChannelId()) === channel;
      const mineIn = (context: string) => mine() && context === deps.channelContextKey();
      if (!mine()) return;
      if (arrive()) return;
      // The reader's own filter, said plainly rather than walked past: the message is loaded, read,
      // and Hide read is the reason it is not drawn. No walk would find it. Asked again wherever the
      // list has just changed, because All, or an older page, may be what brings the message in.
      const hiddenAsRead = () => {
        if (!(deps.hidingRead() && deps.threading() && !rowHolding(target) &&
            deps.timelineMessages().some((message) => String(message.id) === target))) {
          return false;
        }
        deps.setStatus("Hide read is hiding that message.");
        return true;
      };
      if (hiddenAsRead()) return;
      // `#386 hide-empty-messages`. Nor would any walk find an empty message while the reader hides those:
      // the store holds it, and no list draws it.
      const held = deps.threading() ? deps.heldMessage(target) : null;
      if (held && deps.hiddenEmpty(held)) {
        deps.setStatus("Settings hides that empty message.");
        return;
      }
      // `#2426` R3: a message older than what is held lands at once from the server's copy, ten each way
      // around it, as an island of its own; the walk back below is what is left for a server without
      // the read, or a target its copy does not hold yet.
      // A step back already on the wire (a search walk's, just ended above; a reopen's head step)
      // lands first, as it always has: the island read waits for it, then reads around the target
      // in the view on screen — before All opens for it, and before any walk back page by page.
      const islandLanding = async (): Promise<"landed" | "gone" | "miss"> => {
        if (!deps.jumpAround) return "miss";
        // A step back on the wire (a reopen's head step, say) lands first: it may bring the
        // target itself, and the island read after it is still before any walk back page by page.
        // Its settle is a microtask chain once its answer (or its abort) is in, so yield to those
        // first; the timer wait is for a read still on the wire.
        for (let yields = 0; yields < 50 && deps.olderPages().inFlight; yields += 1) await Promise.resolve();
        while (deps.olderPages().inFlight) {
          if (!mine()) return "gone";
          steps.pause();
          await new Promise((resolve) => setTimeout(resolve, PULL_WAIT_MS));
          steps.resume();
          if (!mine()) return "gone";
          if (arrive() || hiddenAsRead()) return "landed";
        }
        // `#3469`: on leaving the wait, and before the read it starts. A
        // forget during the wait replaces the older record whole, so the
        // fresh one isn't in flight and the loop simply exits, with the
        // context below captured afterwards — nothing else here would
        // notice, and the island read would go out under the replacement.
        if (!mine()) return "gone";
        const context = deps.channelContextKey();
        deps.setStatus("Loading the message…");
        let placed = false;
        try {
          const step = deps.jumpAround(target, placeLikeLanding);
          steps.pause();
          placed = await step;
          steps.resume();
        } catch (error) {
          steps.resume();
          throw error;
        }
        if (!mineIn(context)) return "gone";
        return placed && (arrive() || hiddenAsRead()) ? "landed" : "miss";
      };
      // The island read in the view on screen comes before All is opened for it (`#2867`): an unheld
      // target is not yet known to be answered elsewhere, and Main's own around read lands a root
      // where the link said Main. A target the view's copy does not hold (a reply, in Main) misses
      // and All opens as it always has.
      if (!deps.layoutColumns() && openAll()) {
        const first = await islandLanding();
        if (first !== "miss") return;
      }
      // Never in two columns, whose left column is Main by the layout, and whose right column is a thread
      // a reply's arrow or a gathering does not leave. `#229 desktop-two-column`.
      if (!deps.layoutColumns() && openAll()) {
        // `#3469`: before the read the view change starts, as before every
        // other. `stillAll` below asks the same currency after the change
        // and its queued wait, since the forget often reopens All itself
        // and the view alone can't tell whose All it is.
        if (!mine()) return;
        deps.setStatus("Not in this view — opening All…");
        // The reader went somewhere else while All was being read: the tap is over.
        const stillAll = () =>
          mine() && deps.selection().view === "flat";
        try {
          const opening = deps.changeChannelView("flat");
          steps.pause();
          await opening;
          steps.resume();
        } catch (error) {
          steps.resume();
          // As for a step back that fails, below: reported where every failed read is, and the status
          // line no longer says All is being opened.
          if (stillAll()) deps.setStatus("Could not read All — try again.");
          throw error;
        }
        // All not held by this page nor covered by the store, and another read — a poll of Main, say —
        // on the wire when the tap came: All's read is queued behind it, and `changeChannelView`
        // returned with nothing drawn. Waited for, as a pull up waits for a read already in flight,
        // because until All has landed an empty list says nothing about where the message is.
        while (deps.channelReadsBusy() && !deps.channelCanon().views.has(deps.viewKey()) && stillAll()) {
          steps.pause();
          await new Promise((resolve) => setTimeout(resolve, PULL_WAIT_MS));
          steps.resume();
        }
        if (!stillAll()) return;
        if (arrive() || hiddenAsRead()) return;
        if (!deps.channelCanon().views.has(deps.viewKey())) {
          // All's read failed, and that is reported where every failed read is. Nothing was learned
          // about the message, so nothing is said about it either — whether or not the rows the page
          // already held for All are up (`#220 view-switch-instant`): those are not All read.
          deps.setStatus("Could not read All — try again.");
          return;
        }
      }
      if (await islandLanding() !== "miss") return;
      let walked = 0;
      let stalls = 0;
      // Cursors this walk has already stood at: a step that returns to one
      // is going in a circle, however it moved on the way.
      const seenCursors = new Set<string>();
      // Main drawn from All takes its first step from its own read (`walkCursorOwed`, `#220`).
      while (deps.olderPages().moreAbove === true && (deps.olderPages().cursor || deps.walkCursorOwed())) {
        // `#3469`: at the head of every step. A step the forget overtook
        // returns quietly, so without this the walk counts the
        // replacement's rows against the old walk's budget and reads on.
        if (!mine()) return;
        // `#2851`: the budget is rows, not steps — a step the copy answers in
        // part (its proven suffix, a few rows) moves the cursor without
        // bringing a page, and counting it as one spent the whole budget on
        // partial pages before the walk behind them landed the target's page.
        if (walked >= REPLY_JUMP_PAGES * DISCORD_PAGE_LIMIT) break;
        const cursorBefore = deps.olderPages().cursor;
        // Rows a step brought are the message ids it drew that were not
        // drawn before it: the timeline projection counts them on the
        // timeline route, but a plain channel's step prepends its rows
        // without extending that projection, and counting the projection
        // alone left such a walk's budget unspent however far it read.
        const drawnBefore = new Set([...deps.el("discord-log").children].flatMap((row) => idsOf(row)));
        const context = deps.channelContextKey();
        deps.setStatus(`Looking further back: page ${Math.min(REPLY_JUMP_PAGES, Math.floor(walked / DISCORD_PAGE_LIMIT) + 1)} of ${REPLY_JUMP_PAGES}…`);
        try {
          const step = deps.loadOlder();
          steps.pause();
          await step;
          steps.resume();
        } catch (error) {
          steps.resume();
          // The failure itself is reported where every failed read is; this only stops the status
          // line from going on saying a walk is under way.
          if (mine()) deps.setStatus("Could not look further back.");
          throw error;
        }
        // Another tap, another channel or another view: this walk is nobody's any more.
        if (!mineIn(context)) return;
        if (arrive() || hiddenAsRead()) return;
        // `#2851`: a step that ended `older_pending` at this cursor is a walk
        // under way, not a stall — its answer returned at once while the walk
        // runs behind it, so counting it here and stepping again burns the
        // stall budget in milliseconds and abandons the seek before the walk
        // lands. Wait for the walk to end (its `older` event retakes the step,
        // or the recheck does), then judge this step by where the cursor and
        // the target stand. A bare empty same-cursor answer with no walk
        // pending still counts as a stall below, as it always has.
        while (cursorBefore !== null &&
            String(deps.olderPages().cursor) === String(cursorBefore) &&
            (deps.olderPages().pendingAt === String(cursorBefore) || deps.olderPages().inFlight)) {
          steps.pause();
          await new Promise((resolve) => setTimeout(resolve, PULL_WAIT_MS));
          steps.resume();
          if (!mineIn(context)) return;
          if (arrive() || hiddenAsRead()) return;
        }
        // `#1911`: only a step that moved the cursor is one of the walk's
        // pages. A step at the same cursor is the server's copy answering
        // while its background fill runs (`#1886`): wait for the fill and
        // step again there, a bounded number of times. The pages a moving
        // step spends are the rows it brought (`#2851`): a partial page
        // spends only its rows, never a whole page of the budget. A step
        // that moves the cursor back to one this walk already stood at
        // brought the walk in a circle (its page re-served rows already
        // held): that is a stall too, or the walk never ends.
        const cursorAfter = String(deps.olderPages().cursor);
        if (cursorAfter !== String(cursorBefore) && !seenCursors.has(cursorAfter)) {
          seenCursors.add(cursorAfter);
          walked += [...deps.el("discord-log").children]
            .flatMap((row) => idsOf(row))
            .filter((id) => !drawnBefore.has(id)).length;
          stalls = 0;
        } else {
          stalls += 1;
          if (stalls > REPLY_JUMP_STALLS) break;
          // Step again at once: the step just taken was itself a full read,
          // whose own wait on the provider is what paces the retry — no
          // clock of this page's is waited on here.
          if (!mineIn(context)) return;
        }
      }
      // `#3469`: and before the final line, which would otherwise say
      // "Older than what is loaded" over a list the forget emptied.
      if (!mine()) return;
      if (deps.readHiding() && !deps.threading()) {
        deps.setStatus("Not in this list — Hide read is on.");
      } else if (historyReadToStart()) {
        deps.setStatus("Not in this channel's history.");
      } else if (walked > 0) {
        const pages = Math.ceil(walked / DISCORD_PAGE_LIMIT);
        deps.setStatus(`Further back than ${pages} page${pages === 1 ? "" : "s"} — scroll up.`);
      } else {
        deps.setStatus("Older than what is loaded.");
      }
    } finally {
      steps.pause();
    }
  }

  // --- two arrows: the message directly above, or one somewhere else ------------------------------
  //
  // `#214 reply-arrow`. The owner, on his desk, 2026-10-08: "the arrows make it look like the reply
  // points to the message directly above it. But that's misleading when that's not actually the reply
  // chain." Every reply drew the same arrow, out of its upper left and straight up, so every reply
  // looked like the answer to whatever happened to be above it. There are two now:
  //
  //   * ADJACENT. The row directly above holds the message the reply answers. The arrow keeps its
  //     right angle at the box's upper left, and its shaft now runs up across the gap between the two
  //     rows until its head TOUCHES that row: the arrow is a connection, not a gesture upward.
  //   * DISCONNECTED. Anything else — the message is further up, in another view, or not loaded. The
  //     arrow comes out of the MIDDLE of the box's left side and leaves at about forty-five degrees,
  //     a different shape at a different height, so it cannot be read as pointing at the row above.
  //
  // "DIRECTLY ABOVE" is the previous row the reader can SEE in this list: a row the search or Links
  // is hiding is skipped, a message Hide read leaves out is not drawn at all, and the row may be a
  // combined one, which holds the message when any of its constituents is it. Decided again by
  // `renderReplyLinks` whenever what is above a row can have changed — a redraw, a refresh, an older
  // page, a filter, the gathering below.
  //
  // WHERE THE HEAD MEETS IT is layout, so it is measured (`measureReplyArrows`). The arrow's shaft
  // sits in the reply's gutter, and the row above does not always reach over it: the owner's own rows
  // are inset from the left, by far more than a gutter on a desk, and a reply above a reply has its
  // own gutter where this one's shaft would land. Three cases, from where that row's left edge is:
  //
  //   * left of the shaft, by its rounded corner and more: the head meets its bottom edge;
  //   * inside the gutter: the shaft moves right until it is under that edge, and still meets it;
  //   * at or beyond the reply's own box: no shaft in the gutter can reach the bottom edge, so it
  //     rises past it and turns right, and the head meets the row's LEFT side, near its foot.

  /**
   * How far left of a reply's box its arrow's shaft runs, in rem: where
   * web/voice.css draws it. `#3363 vibe-talk-reply-bridges` moved it out
   * from 1.2rem, which left more than half the 2.75rem gutter empty: the
   * head drawn round the shaft still keeps 0.4rem of the gutter beyond it.
   */
  const REPLY_SHAFT_REM = 1.85;

  /**
   * Where a disconnected bridge's spine runs, in rem from its leftmost box.
   * Nearer than an adjacent shaft, because its one head leaves the spine
   * diagonally, up and to the left, and needs the rest of the gutter.
   */
  const REPLY_BRIDGE_REM = 1.6;

  /** How far in from a row's left edge its bottom edge is flat, past the rounded corner, in rem. */
  const REPLY_CORNER_REM = 0.6;

  /** The nearest a moved shaft may come to the reply's own box, its head clear of the box, in rem. */
  const REPLY_SHAFT_CLEAR_REM = 0.65;

  /** The shortest run to the row's side that has room for its corner and its head, in rem. */
  const REPLY_RUN_MIN_REM = 0.9;

  /**
   * `#228 reply-visible`. How far right of a row's lower-left corner the point of a head under its
   * foot must be, in rem, for the head to keep clear of a circle centred on that corner: half the
   * head's width, the disc's radius, and a gap, which also keeps a press on the head off the circle.
   */
  const REPLY_HUB_CLEAR_REM = 1.1;

  /** The rem on this page, in pixels: the arrow's drawing is in rem and its measurements in pixels. */
  function rootFontPx(): number {
    const style = typeof window.getComputedStyle === "function"
      ? window.getComputedStyle(document.documentElement) : null;
    const size = style ? parseFloat(style.fontSize) : NaN;
    return Number.isFinite(size) && size > 0 ? size : 16;
  }

  /**
   * Where each adjacent arrow meets the row above, and where each bridge's
   * one spine runs, from where the rows are laid out. A head meets the row
   * above on its bottom edge (`data-reply-reach="below"`, with
   * `--reply-shift` the distance a singleton's shaft moved right to get
   * under it) or on its left side (`"side"`, with `--reply-run` the
   * distance from the shaft to that side). See the head of this section.
   * Nothing is measured in a list that is not laid out — off the channel,
   * or behind another screen — and the next resize, which showing it is,
   * measures.
   *
   * `#3363 vibe-talk-reply-bridges`. A bridge can't take its spine from any
   * one row: on a desk the owner's reply keeps his wider inset, so a run
   * mixing speakers has boxes at different edges and a spine hung from
   * each would step sideways at every row. The spine instead runs the
   * shaft's distance left of the run's LEFTMOST box, moved right only
   * where an adjacent head has to come up under the parent's flat foot,
   * and each member is told its own branch's length (`--reply-branch`).
   * That keeps the spine in every member's gutter and the branches level
   * with their own rows. Until this pass runs, the stylesheet's default
   * branch draws the phone's one-inset shape, which is also the shape a
   * desk run of one speaker has. Each spine segment is also told the room
   * above its row (`--reply-rise`), so a day's rule or a bookmark's line
   * between two members doesn't leave the spine short of the row above;
   * an adjacent singleton's head crosses that room the same way.
   *
   * `#226 page-energy-profile`. EVERY RECTANGLE IS READ BEFORE ANYTHING IS WRITTEN. Reading one after
   * an arrow's attributes were written made the browser lay the list out again, so a redraw paid one
   * layout per adjacent arrow, two or three times over: in a profile of live traffic this function
   * and the row-by-row geometry it asked for were a third of the page's work. Now one layout, and only
   * what changed is written, so a second measure of an unchanged list lays nothing out again. Nothing
   * at all is asked of a list with no adjacent arrow and no bridge, nor of a hidden page, which has no
   * frame to draw and is measured when it is shown again (`replyArrows().owed`); nor inside a redraw,
   * which measures once, at its end (`holdingReplyArrows`).
   */
  function measureReplyArrows(): void {
    if (replyArrows().held > 0) {
      replyArrows().owed = true;
      return;
    }
    replyArrows().owed = false;
    const list = deps.el("discord-log");
    type Member = { row: Element; arrow: HTMLElement };
    const groups: { members: Member[]; above: Element | null; adjacent: boolean; bridge: boolean }[] = [];
    let above: Element | null = null;
    let open: (typeof groups)[number] | null = null;
    for (const row of list.children) {
      if (!rowShown(row)) continue;
      // `#1976 vibe-talk-client-perf`: the builder's reference, never a walk of a
      // row with no arrow to find (`replyArrowOf`).
      const arrow = replyArrowOf(row);
      const run = arrow?.getAttribute("data-reply-run");
      if (arrow && run === "first") {
        open = { members: [{ row, arrow }], above, adjacent: arrow.getAttribute("data-reply-style") === "adjacent", bridge: true };
        groups.push(open);
      } else if (arrow && open && (run === "middle" || run === "last")) {
        open.members.push({ row, arrow });
        if (run === "last") open = null;
      } else {
        open = null;
        if (arrow && above && arrow.getAttribute("data-reply-style") === "adjacent") {
          groups.push({ members: [{ row, arrow }], above, adjacent: true, bridge: false });
        }
      }
      above = row;
    }
    if (groups.length === 0) return;
    if (document.hidden) {
      replyArrows().owed = true;
      return;
    }
    if (list.hidden || !(list.getBoundingClientRect().width > 0)) return;
    const rem = rootFontPx();
    // Padding edges, which are where web/voice.css hangs an arrow (`right: 100%`),
    // and the row above's border edge, which is what a head meets.
    const measured = groups.map((group) => {
      const boxes = group.members.map(({ row }) => row.getBoundingClientRect());
      const over = group.above && (group.adjacent || group.bridge) ? group.above.getBoundingClientRect() : null;
      return {
        lefts: group.members.map(({ row }, one) => (boxes[one] as DOMRect).left + ((row as HTMLElement).clientLeft || 0)),
        // From the foot of the row above to this row's padding edge, per member.
        rises: boxes.map((box, one) => {
          const previous = one === 0 ? over : boxes[one - 1];
          return previous ? box.top + (((group.members[one] as Member).row as HTMLElement).clientTop || 0) - previous.bottom : null;
        }),
        aboveLeft: group.adjacent && over ? over.left : null,
      };
    });
    groups.forEach((group, at) => {
      const { lefts, rises, aboveLeft } = measured[at] as { lefts: number[]; rises: (number | null)[]; aboveLeft: number | null };
      const leftmost = Math.min(...lefts);
      const first = group.members[0] as Member;
      // `#228 reply-visible`. A row with a circle on its corner as well: the circle is lifted up the
      // row's side, out of the way of a head that comes up under its foot too near the corner for
      // both. A head that meets the row's side is raised instead, by web/voice.css.
      const hub = first.arrow.hasAttribute("data-reply-hub");
      let spine = leftmost - (group.adjacent ? REPLY_SHAFT_REM : REPLY_BRIDGE_REM) * rem;
      if (group.adjacent && aboveLeft !== null && group.above) {
        const dx = aboveLeft - leftmost;
        // Where the head would have to be to meet the flat of that row's bottom edge, and how far a
        // turn to its side would have to run, both from the leftmost padding edge.
        const meets = dx + REPLY_CORNER_REM * rem;
        const run = dx + REPLY_SHAFT_REM * rem;
        if (meets <= -REPLY_SHAFT_CLEAR_REM * rem || run < REPLY_RUN_MIN_REM * rem) {
          // Under it. A row whose edge is so close to the box that neither fits — closer than a turn
          // has room for, too close for the shaft to come up under its flat — is met as near its
          // corner as the shaft may go.
          const furthest = (REPLY_SHAFT_REM - REPLY_SHAFT_CLEAR_REM) * rem;
          const shift = Math.min(furthest, Math.max(0, meets + REPLY_SHAFT_REM * rem));
          spine += shift;
          if (group.bridge) {
            if (first.arrow.getAttribute("data-reply-reach") !== "below") first.arrow.setAttribute("data-reply-reach", "below");
            if (first.arrow.style.getPropertyValue("--reply-run") !== "") first.arrow.style.removeProperty("--reply-run");
          } else {
            setArrowReach(first.arrow, "below", "--reply-shift", `${shift.toFixed(2)}px`, "--reply-run");
          }
          if (hub) setMarkerLift(group.above, shift - REPLY_SHAFT_REM * rem - dx < REPLY_HUB_CLEAR_REM * rem);
        } else {
          setArrowReach(first.arrow, "side", "--reply-run", `${run.toFixed(2)}px`, "--reply-shift");
          if (hub) setMarkerLift(group.above, false);
        }
      }
      group.members.forEach(({ arrow }, one) => {
        if (group.bridge) {
          const branch = `${((lefts[one] as number) - spine).toFixed(2)}px`;
          if (arrow.style.getPropertyValue("--reply-branch") !== branch) {
            arrow.style.setProperty("--reply-branch", branch);
          }
        }
        // A disconnected bridge's spine starts at its first branch, so only
        // segments that climb to a row above need the room they cross.
        const rise = rises[one];
        if (rise !== null && rise !== undefined && (one > 0 || group.adjacent)) {
          const value = `${rise.toFixed(2)}px`;
          if (arrow.style.getPropertyValue("--reply-rise") !== value) {
            arrow.style.setProperty("--reply-rise", value);
          }
        }
      });
    });
  }

  // How many redraws are under way that measure the arrows once, at their end. `#226`. Kept per column: `replyArrows().held` (`freshReplyArrows`, `#624 voice-page-modularity`).
  // Whether the arrows want measuring: asked inside a redraw, or of a hidden page. `#226`. Kept per column: `replyArrows().owed` (`freshReplyArrows`, `#624 voice-page-modularity`).

  /**
   * Run `draw`, a redraw of the rows, measuring the arrows once at its end rather than at every pass
   * inside it — the pass over the rows measures, and so does the search pass that every redraw ends
   * with (`renderScrollTools`). Should neither come, the end of this task measures. `#226
   * page-energy-profile`.
   */
  function holdingReplyArrows(draw: () => void): void {
    replyArrows().held += 1;
    try {
      return draw();
    } finally {
      replyArrows().held -= 1;
      if (replyArrows().held === 0 && replyArrows().owed) {
        // In the column whose rows were drawn: the end of this task is in the left one. `#229`.
        const measure = deps.inThisColumn(() => {
          if (replyArrows().held === 0 && replyArrows().owed && !document.hidden) measureReplyArrows();
        });
        Promise.resolve().then(measure);
      }
    }
  }
  return {
    replyJumpTicket, replyArrows, dropReplyArrowTap, replyArrow, rowHolding, listPlaceTop,
    floatingClearance, drawnTop, rowOnScreen, revealRow, putOutLanding, endLanding, replyReturnRow, backToReply,
    landOnAnswered, answeredElsewhere, historyReadToStart, jumpToAnswered, seekMessage,
    measureReplyArrows, holdingReplyArrows, rootFontPx,
  };
}

