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
    /** A scroll event on the port: the reader's own scroll pauses following. A follow's
     *  own event is only recognised promptly — a stale flag must not swallow a later
     *  scroll of the reader's (the jump-chip walk scrolls away and waits). */
    noteScroll(readId: string): void {
      if (now() - ownScrollAt < 1000) { ownScrollAt = Number.NEGATIVE_INFINITY; return; }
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
