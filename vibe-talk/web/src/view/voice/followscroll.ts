// Follow-scroll for autoplay read-aloud (`#1587 autoplay-follow-scroll`): while a read
// plays, keep the highlighted sentence (or, with no sentence light, the row being read)
// in the middle third of the visible list. Pure geometry and pause state, so the rule
// is testable without a browser; `read-aloud.ts` supplies the live rects and performs
// the scroll. The port is `#scroll-area` as laid out: with Discuss docked the
// stylesheet ends it at the panel's top edge (`#1526`), so its rect already excludes
// the panel and no Discuss-specific math belongs here.

/** The comfortable band: the middle third of the port, as viewport-pixel edges. */
export function followBand(portTop: number, portBottom: number): { top: number; bottom: number } {
  const third = (portBottom - portTop) / 3;
  return { top: portTop + third, bottom: portBottom - third };
}

/** Whether `target` (viewport-pixel edges) sits inside `band`. */
export function inFollowBand(targetTop: number, targetBottom: number, band: { top: number; bottom: number }): boolean {
  return targetTop >= band.top && targetBottom <= band.bottom;
}

/**
 * The scroll delta that centres `target` in `band`, or 0 where it already sits in
 * the band: follow only when the highlight leaves the comfortable third, then bring
 * it to the middle rather than nudging it to the nearest edge.
 */
export function followDelta(targetTop: number, targetBottom: number, band: { top: number; bottom: number }): number {
  if (inFollowBand(targetTop, targetBottom, band)) return 0;
  return (targetTop + targetBottom) / 2 - (band.top + band.bottom) / 2;
}

/**
 * `#2721 vibe-talk-autoplay-advance-top-aligned`. The scroll delta that puts
 * `targetTop` (a message's drawn top, viewport pixels) at `headTop` (the top
 * of the visible area: below the header and any banner, at the floating
 * clearance plus the landing gap). An autoplay advance lands by this, never
 * by centring: centring a message taller than the port puts its top — and
 * its first highlighted sentence — above the visible area.
 */
export function topAlignDelta(targetTop: number, headTop: number): number {
  return targetTop - headTop;
}

/**
 * `reader-huge-msg-scroll`. The follow for a target in a row taller than the
 * port (the row itself, or the lit sentence inside it): never centring, which
 * lands a huge row on its middle and yanks the list back up whenever a shorter
 * sentence follows a taller one. A target taller than the port, or standing
 * above it, aligns its top to the port's top (`topAlignDelta`); a target
 * wholly in the port is left alone; a target below the port lands with its
 * top a quarter of the port down. A forward read therefore starts at the
 * message's top and scrolls only downward, following the part being read.
 */
export function tallFollowDelta(
  targetTop: number,
  targetBottom: number,
  portTop: number,
  portBottom: number,
): number {
  const span = portBottom - portTop;
  if (targetBottom - targetTop > span) return topAlignDelta(targetTop, portTop);
  if (targetTop >= portTop && targetBottom <= portBottom) return 0;
  if (targetTop < portTop) return topAlignDelta(targetTop, portTop);
  // Below, or out of the foot: never negative. A long sentence whose top already
  // stands above the quarter and whose foot leaves the port is left where it is —
  // its start is on screen, and putting its top a quarter down would scroll back up.
  return Math.max(0, targetTop - (portTop + Math.round(span / 4)));
}

/** Whether a tall follow's target stands wholly in the port (its band: no centring). */
export function inTallPort(
  targetTop: number,
  targetBottom: number,
  portTop: number,
  portBottom: number,
): boolean {
  return targetTop >= portTop && targetBottom <= portBottom;
}

// The first-visible rule Read starts by (`#2003`) lives with the DOM
// geometry (view/dom/firstvisible.ts), shared with the Documents reader;
// re-exported here with the follow's own geometry.
export { firstMeaningfulVisible, MEANINGFUL_VISIBLE_PX } from "../dom/index.ts";

/** Smooth unless the reader prefers reduced motion, where the follow jumps. */
export function followBehavior(reducedMotion: boolean): "smooth" | "auto" {
  return reducedMotion ? "auto" : "smooth";
}

/**
 * Whether following is paused for `readId`. Rule: a scroll the follow itself did not
 * cause (the reader scrolling, dragging or flicking) pauses following until the
 * highlight is back in the band or a different read starts; a programmatic follow
 * scroll never pauses it.
 */
export function createFollowPause(now: () => number = () => Date.now()) {
  let pausedFor: string | null = null;
  let ownScrollAt = Number.NEGATIVE_INFINITY;
  return {
    /** The follow is about to scroll: the scroll event it promptly causes is not the reader's. */
    noteOwnScroll(): void { ownScrollAt = now(); },
    /** The follow's scroll reached where it was headed: the next scroll event is not its own. */
    ownScrollLanded(): void { ownScrollAt = Number.NEGATIVE_INFINITY; },
    /** The reader's hand on the list: whatever scrolls next is theirs, a follow under way or not. */
    readerHand(): void { ownScrollAt = Number.NEGATIVE_INFINITY; },
    /** A scroll event on the port: the reader's own scroll pauses following. A smooth follow
     *  makes an event a frame until it lands, and every one of them is the follow's: counting
     *  only the first left following paused by its own second frame, and the sentence being
     *  read off screen. A second with none ends it — a stale flag must not swallow a later
     *  scroll of the reader's (the jump-chip walk scrolls away and waits). */
    noteScroll(readId: string): void {
      if (now() - ownScrollAt < 1000) { ownScrollAt = now(); return; }
      pausedFor = readId;
    },
    /** Pause following for `readId` outright (`#2527`: the reader scrolled before the read began). */
    pause(readId: string): void { pausedFor = readId; },
    /** Whether following stands paused for `readId` now, without the band check `paused` makes (`#2527`). */
    isPausedFor(readId: string): boolean { return pausedFor === readId; },
    paused(readId: string, targetInBand: boolean): boolean {
      if (pausedFor === null) return false;
      if (pausedFor !== readId || targetInBand) { pausedFor = null; return false; }
      return true;
    },
    reset(): void { pausedFor = null; ownScrollAt = Number.NEGATIVE_INFINITY; },
  };
}

export type FollowPause = ReturnType<typeof createFollowPause>;

/** Keys that scroll the list the keyboard stands in (`#2527`). */
export const SCROLL_KEYS: ReadonlySet<string> = new Set(["ArrowUp", "ArrowDown", "PageUp", "PageDown", "Home", "End", " "]);

/**
 * `#2527 read-start-follow-after-reader-scroll`. The window between pressing Read and the read's
 * start (its first part ready, the player started), where `#1588`'s start-follow brings the row
 * into the band. A scroll of the READER's own in that window (their hand on the list: a wheel, a
 * touch drag, the scrollbar, a scroll key, then the scroll it makes) cancels the start-follow for
 * that read: the reader's latest act wins (rule 370). A page-made move (a redraw's scroll keeping,
 * a jump, the follow's own scroll) brings no hand with it, so it never counts. No timer: the hand
 * and the scroll decide, however long the start takes.
 */
export function createStartScrollWatch() {
  let openFor: string | null = null;
  let hand = false;
  let moved = false;
  return {
    /** A fresh read was asked for: its window opens. */
    open(readId: string): void { openFor = readId; hand = false; moved = false; },
    /** The reader's hand on the list (a wheel, a touch drag, the scrollbar, a scroll key). */
    readerHand(): void { if (openFor !== null) hand = true; },
    /** The list scrolled: the reader's own when their hand came first in this window. */
    scrolled(): void { if (openFor !== null && hand) moved = true; },
    /** The read began: whether the reader scrolled in its window. The window closes. */
    close(readId: string): boolean {
      const scrolled = openFor === readId && moved;
      openFor = null; hand = false; moved = false;
      return scrolled;
    },
  };
}

export type StartScrollWatch = ReturnType<typeof createStartScrollWatch>;
