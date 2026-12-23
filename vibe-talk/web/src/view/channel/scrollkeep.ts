// Leaving the reader looking at the same thing across a change (`#47 scrollback-stability`, `#51
// reply-view`, `#206 pin-message`, `#207 scrollback-jump`, `#221 read-modes`, `#243
// filter-keeps-selection`, `#262 search-load-older`; `#624 voice-page-modularity`, moved from the legacy
// script into view/channel): the list on screen, the message the reader's eye is on, where they are
// captured as and put back by, and following a new turn only where they were already at the newest line.
// Explicit, rather than the browser's scroll anchoring, which a change above the viewport defeats. The
// filters' held row, the search walk's control, and the jump to the newest are the page's.

import { shrinkCase } from "./anchorpolicy.ts";
import type { AnchorCheck } from "./anchorpolicy.ts";
import { HIT_SEAM_MARK, shownRowFor } from "./rows.ts";
import { visibleBand as calibratedBand } from "../dom/index.ts";

/**
 * Why the change a mark is taken for happens (`#2354 two-column-search-replies-place-left-scroll`,
 * owner 370). A change named "other" in a channel list (a search re-render, server hits, summaries,
 * a regroup, the pins, the fold-read pass, a walk's own note: growth the reader did not cause there,
 * such as a walk in the other column) never takes a reader at the foot to the newest line: it holds
 * the row being read by its top, and the jump offers what came below. An "arrival" (a new message) or
 * the reader's own act there ("reader-act"), like a change that names no cause, follows the newest
 * line from the foot as before. Each "other" is one argument at its caller, so a change the owner
 * wants followed again is a one-line flip.
 */
export type ScrollCause = "arrival" | "reader-act" | "other";

/** Where the reader is: on the newest line, or which element their eye is on and how far down it sits. */
export interface ScrollMark {
  readonly pinned: boolean;
  readonly anchor: Element | null;
  readonly top: number;
  /** The anchor row's message id, where it has one: a redraw that replaces the row is re-found by it. */
  readonly anchorId?: string | null;
  /** The held composer's viewport top as the mark was taken, where it stood in view (`#1839`). */
  readonly composerTop?: number | null;
  /** When the reader last gave input in the view, as the mark was taken (`#1880`): a restore made after later input would move a view the reader has taken over. */
  readonly inputAt?: number;
  /** The list's scroll position as the mark was taken (`#1880b`): how far the reader has scrolled since is the part of a restore that is theirs, not the change's. */
  readonly scrollTop?: number;
  /**
   * Whether the change this mark was taken for is one the reader caused (`#2076
   * vibe-talk-top-anchor-policy`): their own act on a message — a click, a fold, a
   * details sheet — whose height change holds the touched row's top and never
   * follows the foot, even at the end of the history. Arrivals are not user-caused.
   */
  readonly userCaused?: boolean;
  /** The last hold-opening act as the mark was taken (`#2076`): a restore made
   * after a later fold or press would follow the foot over the anchor that act
   * just made, as `#1880`'s input stamp guards a reader's scroll. */
  readonly actAt?: number;
  /** Why the change happens (`#2354`): "other" holds a reader at the foot by their row in a
   * channel list; any other cause, or none, follows the newest line from the foot as before. */
  readonly cause?: ScrollCause;
  /**
   * `#2507` guard (a): the row drawn below the anchor as the mark was taken (never a far search card's
   * seam, which placement takes away), its message id and its top then. Held, at that top, when the
   * anchor stands with no box (`heldRow`).
   */
  readonly below?: Element | null;
  readonly belowId?: string | null;
  readonly belowTop?: number;
}

/** A walk for the search whose control holds still while it reads, as far as keeping the reader reads it. */
interface AnchoredWalk {
  anchored: boolean;
  chipTop: number;
}

/** What keeping the reader asks of the page. */
export interface ScrollKeepingDependencies {
  /** The page's element by id (`el`), in the column being worked on. */
  el(id: string): HTMLElement;
  /** Whether the main screen is the one shown (`currentScreen === "main"`). */
  onMain(): boolean;
  /** The view the reader is on: "discord" for the channel, else the call's. */
  currentView(): string;
  /** The view the channel shows in the column being worked on (`selection().view`). */
  channelView(): string;
  /** Whether the Pinned filter stands in for the channel's list (`pinsView().only`). */
  pinnedOnly(): boolean;
  /** The row a filter change holds in place, or null (`heldFilterRow`). */
  heldFilterRow(): HTMLElement | null;
  /** The row a jump just landed on, held as the place until the reader moves (`#1224`). Absent: unkept. */
  jumpAnchorRow?(): HTMLElement | null;
  /** The walk for the search in the column being worked on, or null. */
  searchWalk(): AnchoredWalk | null;
  /** Whether `area` is at its newest line (`atBottom`), within `slack` where one is named. */
  atBottom(area: HTMLElement, slack?: number): boolean;
  /** How far above the foot rest still counts as following it (`FOLLOW_REST_PX`). */
  restSlackPx: number;
  /** Take the reader to the newest line (`scrollToNewest`). */
  scrollToNewest(): void;
  /** Decide the jump to the newest from where the reader is (`renderJumpNewest`). */
  renderJumpNewest(): void;
  /** Raise the jump to the newest over `view`, counting `turns` new turns (`setJumpNewest`). */
  setJumpNewest(on: boolean, view: string, turns: number): void;
  /**
   * The reader's text selection in `area`, where one stands (`#1209 selection-survives-updates`):
   * the message it stands in and its ends' distances into that row's words, or null. And putting
   * such a selection back where the row was rebuilt (`restoreSelectionIn`). Absent: unkept.
   */
  selectionIn?(area: HTMLElement): { id: string; start: number; end: number } | null;
  restoreSelectionIn?(area: HTMLElement, selection: { id: string; start: number; end: number }): void;
  /**
   * The composer the reader is writing in while it holds the view (`#1839
   * vibe-talk-composer-stays-in-view-while-dictating`): its element while a message box has
   * focus or input arrived in one within the last few seconds, else null. While it stands, a
   * redraw is held on the composer, never on a message: the reader is dictating into that box,
   * and a hold that puts it off screen is the defect, whatever message it preserves. Absent:
   * unkept, as before.
   */
  composerHeld?(): Element | null;
  /**
   * `#2277 vibe-talk-key-scroll-freezes-11-26`: while the keyboard has a box fitted, that
   * composer's foot as the keyboard's jump brings it to the keyboard's top (its Send row
   * included, the keyboard's room under it left out), so keeping the composer in view keeps the
   * same foot the jump does; null otherwise, where the composer's whole box is kept. Absent: null.
   */
  composerFoot?(composer: Element): number | null;
  /**
   * Whether Read is actively following (`#1856 vibe-talk-read-aloud-follow-not-yanked-up`):
   * a message is playing and not held. While it stands, a redraw is held on nothing: the
   * follow keeps the read sentence on screen, and restoring a pre-redraw anchor (or the
   * newest line) over it is the yank the owner reported. The priority lives here, in the
   * one scroll owner, beside the composer's (`#1839`). Absent: never following.
   */
  readFollowing?(): boolean;
  /**
   * The live anchor debug mode's ear (`#2091`, owner 308 (c)): where it stands,
   * the owner hands it each settled reader-caused change to judge by the one
   * invariant (`anchorpolicy`). Absent, or the mode off: nothing is judged.
   */
  anchorDebug?(check: AnchorCheck & { action: string }): void;
}

/**
 * How many of `rows` — one list's, in their order — stand below the reading position: below the
 * last row wholly on screen between `head` and `foot`, the edges of the list's window as its
 * caller reads them. What the jump to the newest counts (`#1057 newest-count-chip`): how
 * much reading is left between here and the newest line, in the rows this view draws.
 *
 * Rows stand in list order, so their tops do not decrease: a binary search finds the first row
 * starting at or below `foot`, and only the rows on screen around it are measured — a count asked
 * for as the reader scrolls never measures the whole of a long history.
 */
export function rowsBelowReadingPosition(rows: readonly HTMLElement[], head: number, foot: number): number {
  let lo = 0;
  let hi = rows.length;
  while (lo < hi) {
    const mid = (lo + hi) >> 1;
    if ((rows[mid] as HTMLElement).getBoundingClientRect().top < foot) lo = mid + 1;
    else hi = mid;
  }
  let at = -1;
  for (let i = lo - 1; i >= 0; i -= 1) {
    const box = (rows[i] as HTMLElement).getBoundingClientRect();
    if (box.bottom <= head) break;
    if (box.top >= head - 1 && box.bottom <= foot + 1) {
      at = i;
      break;
    }
  }
  if (at < 0) {
    // Nothing stands wholly on screen — a row taller than the room, most likely. The reader is on
    // the last row any of which shows, and what follows it is below them.
    at = lo > 0 && (rows[lo - 1] as HTMLElement).getBoundingClientRect().bottom > head ? lo - 1 : -1;
  }
  return rows.length - 1 - at;
}

/** The keeper's commands and questions. */
export interface ScrollKeeping {
  /** The list the reader is actually looking at. Both panes share one scrolling element. */
  visibleList(): HTMLElement;
  /** The channel's rows as they are on screen: the Pinned filter's list while it is on, the channel's otherwise. */
  shownChannelList(): HTMLElement;
  /** The message the reader's eye is on: the first one not already scrolled off the top. */
  scrollAnchor(area: HTMLElement): Element | null;
  /** Run a mutation and leave the reader looking at the same thing afterwards; `cause` "other"
   * holds a reader at the foot by their row instead of following its growth (`#2354`). */
  preservingScroll(mutate: () => void, cause?: ScrollCause): void;
  /** Hold `anchor` at `targetTop` in `area` across `mutate`, the selection kept as in
   * `preservingScroll` (`#2552`: a search gap's press holds the pressed line's place,
   * not the page's reading row). */
  preservingScrollAt(area: HTMLElement, anchor: Element, targetTop: number, mutate: () => void): void;
  /**
   * Collapse or expand `row` in `area` under the per-act anchor choice (`#1251
   * scroll-single-owner`, `#1215 collapse-anchor-below`, `#2076
   * vibe-talk-top-anchor-policy`): the touched row's top is held wherever it stands
   * on screen, even at the end of the history — following the foot is for arrivals,
   * never for the reader's own act; with its top above the viewport the next drawn
   * row is held and the history above absorbs the change; with neither on screen
   * (inside a row taller than the room) the collapsed row is centered.
   */
  preservingCollapse(area: HTMLElement, row: HTMLElement, head: number, foot: number, mutate: () => void): void;
  /**
   * Shrink `row` in `area` — an archive (Done) in fold-read mode, or any collapse
   * of a message to a fold line where the row itself may leave the screen
   * (`#2091 vibe-talk-shrink-anchor-policy`): the three shrink cases of
   * `anchorpolicy` — the content above holds (top on screen), the content just
   * below holds (top off-screen above, bottom on screen), or the seam lands at
   * the viewport's centre (spanning both edges). Opens the user-caused hold
   * (`#2076`) like the collapse act, so the foot keepers and the next-unread
   * scroll cannot override the anchored shrink while it settles.
   */
  preservingShrink(area: HTMLElement, row: HTMLElement, head: number, foot: number, mutate: () => void): void;
  /**
   * `preservingShrink` for an act that completes across awaits (`#2091`): the
   * anchor is re-asserted every frame until the act has settled and the anchor
   * has stood still for three frames, so a redraw that folds the run once the
   * act's write answers is held by the same three cases, never by the generic
   * redraw's hold.
   */
  preservingShrinkAsync(area: HTMLElement, row: HTMLElement, head: number, foot: number, mutate: () => Promise<void>): Promise<void>;
  /** Whether a shrink's settle loop still stands (`#2091`). */
  shrinkSettling(): boolean;
  /** Whether the latest shrink's act has settled (`#2091`): the next-unread
   * move waits for the act, not for the loop's whole guard window. */
  shrinkActSettled(): boolean;
  /**
   * Whether a user-caused height change is settling (`#2076`): the reader's own act
   * opened a hold (a fold, a click in the list within the act window), and until it
   * clears the foot keepers write nothing and an arrival is counted on the jump
   * chip instead of followed. The one question every foot writer outside the
   * arrival path asks.
   */
  userChangeActive(): boolean;
  /**
   * Open the user-caused hold for an act that changes a message's height outside
   * the collapse act (`#2076`): an expand-all step, a details sheet. The act's own
   * restore and the keeper pass after it keep the touched top; arrivals chip.
   */
  beginUserChange(): void;
  /**
   * The room past the rows' foot this owner is holding in `area` (`#2076`): a
   * user-caused shrink at the foot (a fold, a sheet closing) whose touched top is
   * held by standing the list in room it adds below its last row, as the right
   * column's rooms do (`#338`, `#459`). No message stands in it; the foot measures
   * count it as room, and the next deliberate write to the foot reclaims it. Only
   * room that's drawn in `area` counts (`#3400`): a hidden pane's room isn't in
   * the shown view's geometry, so counting it would shorten that view's foot.
   */
  footRoom(area: HTMLElement): number;
  /** Whether a hold keeps drawn room in `area` past its rows' foot (the foot room or the floor under a
   * held place, `#2076`, `#2285`): a reader standing in it is held there, not following the foot
   * (`#2367`). A hidden pane's floor doesn't veto the shown view's keepers (`#3400`). */
  holdsRoom(area: HTMLElement): boolean;
  /**
   * Hold `row`'s top after a change moved it `delta` px down the viewport (`#2285`, the
   * label-chip tap): `nudge`'s write, with the room the list lacks added where it cannot
   * scroll that far — past the foot by a floor under the content (kept to what the place shown
   * needs), above the head by room on the list element itself, which goes unseen once scrolled
   * wholly off the top.
   */
  holdRowAt(area: HTMLElement, row: Element, delta: number): void;
  /** Take the rooms a tap held away (`#2285`: the room above the rows, whose height it answers,
   * and the floor under the content), where they're drawn in `area` — or, with no area named,
   * in every column, for a filter change placing each of them. For a keeper that places the
   * reader right after, never a bare call. */
  clearTapRooms(area?: HTMLElement): number;
  /** Take away only the rooms that belong to `root` (`#3400`): for a document opening in a
   * scroller it shares with a channel list, whose own room isn't the reader's to spend. */
  clearRoomsIn(root: HTMLElement): void;
  /** The head room on record in `area`, summed over its panes (`#2285`, `#3400`): a record
   * query, not drawn room, since reclaim refuses a room it can't measure and the tests read
   * a hidden pane's parked room through it. */
  headRoom(area: HTMLElement): number;
  /**
   * Run a redraw of the channel's rows with the reader held where they are, and nothing
   * else decided: no jump recount, which the landing that asked for the redraw owns.
   */
  holdingRows(mutate: () => void): void;
  /** Take `area` to its foot: the one foot write, for the keepers that decide when (`#1251`). */
  toFoot(area: HTMLElement): void;
  /** Move `area` by `delta` px: the one relative write, for a holder that measured the move (`#1251`). */
  nudge(area: HTMLElement, delta: number): void;
  /** Put `area` at scroll position `top`: the one absolute write, for a keeper's measured foot (`#1251`). */
  toPosition(area: HTMLElement, top: number): void;
  /** A wheel turn's smooth scroll of `area` by `px`, by the plain write where no `scrollBy` stands (`#1251`). */
  wheelBy(area: HTMLElement, px: number): void;
  /** Glide `area` to position `top` with `behavior` (the reader's glide preference), by the plain write where no `scrollTo` stands (`#1251`). */
  glideTo(area: HTMLElement, top: number, behavior: string): void;
  /** Bring `element` into view at `block` (and `inline`, where a caller names it), where the browser offers it: the one `scrollIntoView` write (`#1251`). */
  intoView(element: Element, block: string, inline?: string): void;
  /** `preservingScroll` for a change that resizes the list's window or the room at its head. */
  holdingReader(mutate: () => void): void;
  /** Where the reader is: which message their eye is on, and how far down the viewport it sits;
   * `cause` names why the change it is taken for happens (`#2354`). */
  captureScroll(cause?: ScrollCause): ScrollMark;
  /** Whether the reader has scrolled or touched since `mark` was captured (`#1880`): holders outside this owner (the filter anchor's) ask it of their own capture instead of tracking input a second time. */
  userMovedSince(mark: ScrollMark): boolean;
  /** `#2506`: whether the reader's own input moved the list `area` since `mark` was taken. A list the
   * reader never gave input on (or one this owner never watched) has not moved; input on another list,
   * the left one while the thread on the right is placed, does not count. */
  userMovedSinceIn(area: Element | null, mark: { readonly inputAt?: number }): boolean;
  /** The reader-input stamp alone, cheaply (`#1894`): a `{ inputAt }` mark for `userMovedSince` without a capture's layout reads. */
  inputStamp(): number;
  /**
   * Put the reader back where `captureScroll` found them. False only where
   * the mark names no row standing now, so a caller with another place in
   * hand can use it; true where this placed the reader, or where another
   * owner (a held composer, a following read, the reader's own later
   * input) rightly answers for the list instead. `deliberate` is the
   * reader's own navigation back to the mark (`#3359` review): it ends a
   * standing gesture first — corrections queued through the fling land
   * before anything here is measured — and never queues its own write
   * behind that gesture, because whoever asked is about to read where
   * the reader is. Ordinary corrections still wait for momentum
   * (`#3302`); deliberate jumps never queued there either.
   */
  restoreScroll(mark: ScrollMark, options?: { deliberate?: boolean }): boolean;
  /** A turn arrived: follow it only if the reader had not scrolled away. */
  followIfPinned(pinned: boolean, turns?: number, view?: string): void;
  /**
   * `#2292 vibe-talk-windowed-composer-foot-fight`: the held composer's top where it stands in
   * view in `area` now (`composerBefore`), else null; and putting it back at `beforeTop` with
   * this owner's one composer write (`keepComposerInView`, the keyboard's fitted foot kept).
   * For a writer that runs outside this owner's holds (a read's landing): while the composer
   * holds the view it is the place kept, never a row,
   * so such a writer stands its own row hold down and asks for this one instead.
   */
  heldComposerTop(area: HTMLElement): number | null;
  keepComposer(area: HTMLElement, beforeTop: number): boolean;
  /**
   * Which of `rows` stand at least partly in the visible message area
   * (`#1734 vibe-talk-search-view-scroll-default`): the shared scroller's box,
   * cut down to the `visualViewport` where one stands, so an on-screen
   * keyboard shrinks the area exactly as it shrinks what the reader sees.
   */
  rowsOnScreen(rows: readonly Element[]): Element[];
}

/** Keeping the reader in the page's lists. */
/** The keys that scroll the list from the keyboard; the same set the read's start watch uses
 * (`SCROLL_KEYS` in view/voice/followscroll.ts, `#2527`). */
const READER_SCROLL_KEYS: ReadonlySet<string> = new Set(["ArrowUp", "ArrowDown", "PageUp", "PageDown", "Home", "End", " "]);

/** `#2545`: rendering frames the list stands still before a reader's gesture with nothing else to end it is over. */
const QUIET_FRAMES = 3;

/**
 * `#2545`: whether the key `event` (heard anywhere in the document) is the reader scrolling `area`: a
 * scroll key, not typed into a field, with focus on the list, inside it, or on the page itself (the
 * body, where a click on blank page or a header leaves it, and whose keys scroll the list). Focus on
 * another control (a header button: Space presses it) is not. One key path for every watch of the
 * reader's hand (`#2553`: the read's start watch is to share it).
 */
export function isReaderScrollKey(event: Event, area: HTMLElement): boolean {
  if (!READER_SCROLL_KEYS.has((event as KeyboardEvent).key)) return false;
  const target = event.target as HTMLElement | null;
  if (target && (target.isContentEditable || /^(INPUT|TEXTAREA|SELECT)$/.test(target.tagName || ""))) return false;
  const doc = area.ownerDocument;
  return !target || target === area || (typeof area.contains === "function" && area.contains(target))
    || (!!doc && (target === (doc.body as unknown) || target === (doc.documentElement as unknown)));
}

export function createScrollKeeping(deps: ScrollKeepingDependencies): ScrollKeeping {
  const el = deps.el;
  /** Owner holds currently being applied; a redraw inside one is held by the outer hold. */
  let holdDepth = 0;

  // --- the reader's own input (`#1880 vibe-talk-no-programmatic-scroll-after-user-scroll`) ------
  //
  // Once the reader has scrolled or touched in a view, no programmatic write may move it
  // again except their own next action. The holders below therefore remember when the
  // reader last gave input, and a capture remembers it too: a restore whose capture is
  // older than the latest input would put back a place the reader has since left, which
  // is the upward jump the owner kept meeting (a settle restore, a composer keep and an
  // anchor re-place all did it, each after a live arrival rebuilt the rows). Wheel and
  // touch are the reader unambiguously; a scroll is theirs unless it promptly follows
  // one of this owner's own writes, as the follow's pause tells its own (`#1587`).

  /** When the reader last scrolled or touched in the view, in `Date.now` terms. */
  let userInputAt = Number.NEGATIVE_INFINITY;
  /** `#2506 right-thread-loses-place-on-left-scroll`: when the reader last gave input on each list, by its
   * scroll area (`userInputAt` is any list's). Two columns are two lists: a wheel on the left one is not
   * the reader moving the thread on the right. */
  const listInputAt = new WeakMap<Element, number>();
  /** When the reader last wheeled or touched (`#2091`): unambiguous reader input,
   * never a scroll event the shrink's own height change caused. */
  let readerInputAt = Number.NEGATIVE_INFINITY;
  /** Whether a shrink's settle loop still stands (`#2091`), and its generation:
   * a new shrink supersedes an older loop, which must never fight it. */
  let shrinkActive = false;
  let shrinkGen = 0;
  let shrinkActDoneGen = 0;
  /** Whether a user-caused height change's hold stands (`#2076`), and which opening it is. */
  let userHold = false;
  let holdGen = 0;
  /** When a hold-opening act last ran (`#2076`): only the acts that change a
   * message's height open one — a fold, an expand-all step, a details sheet — never
   * a navigation key or a selection press, whose lists keep their own rules. */
  let holdActAt = Number.NEGATIVE_INFINITY;
  /**
   * One pane's rooms (`#3400`): the floor, head room and foot room a single
   * content block of a scroller can hold at once. The keeper used to hold one
   * of each for the whole page, which guarding the clears couldn't fix — a
   * channel hold that needed a room of its own evicted the hidden document's
   * in the same breath, and refusing it would only have traded the document's
   * parked place for the shown row's pixel. One set per pane keeps the useful
   * part of that design, since a second clear inside one document still drops
   * and accounts for that document's earlier head room, while another pane —
   * or the other column, drawn at the same time — gets a set of its own.
   */
  interface PaneRooms {
    /** The scroller the pane stands in, as it stood when its first room was made. */
    readonly area: HTMLElement;
    /** The scroller's own child that holds the rows, or the scroller itself
     * where a row names no pane (`roomSetFor`). */
    readonly pane: HTMLElement;
    /** The room past the foot held for a user-caused shrink (`#2076`): its height, the
     * list it stands under, and that list's own padding as it was before the room. */
    foot: { list: HTMLElement; px: number; padding: string } | null;
    /** The room above the rows held so a tapped row keeps its top where the list
     * cannot scroll far enough up (`#2285`): how far it moved the rows, the list
     * it stands in, and that list's own top padding as it was before the room.
     * The displacement and the padding are kept apart, because padding can stop
     * a first row's margin collapsing through the list and move the rows by
     * more than itself (`#3400`; the thread lists' gap seam does this today).
     * `base` is the list's own top padding in px when the room was added. */
    head: { list: HTMLElement; px: number; padPx: number; padding: string; base: number } | null;
    /** The floor held under a tapped row's content (`#2285`): the scroller's child kept at least
     * `px` tall so the held place stays reachable, and that child's own min-height before. */
    floor: { box: HTMLElement; min: string; px: number } | null;
  }
  /** Every pane that's holding a room, in this keeper's columns. A set leaves
   * once its last room goes, so empty sets don't pile up behind the columns. */
  const roomSets = new Set<PaneRooms>();
  /** How many times this owner has written the place (`#2091`): a settle loop
   * tells its own writes from another owner's by the count. */
  let ownWriteCount = 0;
  /** The port the input watch stands on; re-armed when the column swaps its area. */
  let inputPort: HTMLElement | null = null;

  /** `#2545`: whether the reader's hand is on the list: a wheel, a touch drag, a press on its
   * scrollbar or a scroll key, until that gesture has settled (`scrollend`, or `QUIET_FRAMES` frames
   * standing still where nothing else ends it: `watchQuiet`). Only a scroll while it stands is the reader's. */
  let readerHand = false;
  /** Whether the reader's open gesture has scrolled the list yet (a fling under way). */
  let handScrolled = false;
  /** Whether the open gesture is a scroll key from outside the list (focus on the body), not yet
   * stamped as the reader's input. Every column's keeper hears that key, and only the list it scrolls
   * is the reader's, so it stamps at that list's first scroll (`#2545`, two columns); until then this
   * owner's own write does not end it either, so the key's scroll stays the reader's. */
  let handUnstamped = false;
  /** Where this owner's last direct write put the list's place, until the next scroll event: that
   * event, standing there within a pixel, is the write's own echo, never the reader's, even with the
   * reader's hand still on the list (a starved device can report the fling's end long after it). */
  let echoTop: number | null = null;
  /** `#3302`: keeper corrections held while a fling owns the list, flushed as it settles. */
  const heldHolds: Array<() => void> = [];
  /** Rendering frames since the reader's open gesture last scrolled (or opened), and whether a frame
   * loop is counting them (`watchQuiet`). */
  let quietFrames = 0;
  let quietWatching = false;
  /** The document listeners of the current port, taken off when the watch moves to another area. */
  let portDocListeners: (() => void) | null = null;

  /** This owner is about to write the list's place: the scroll it causes is not the reader's. A hand
   * whose gesture moved nothing (a wheel at the list's end) gives way to this write; one still
   * scrolling (a fling's momentum) holds until its scroll settles, where the browser reports that,
   * and only the momentum counts: the write's own echo does not (`noteWritten`). */
  function noteOwnWrite(): void {
    ownWriteCount += 1;
    if (!handScrolled && !handUnstamped) endHand();
  }

  /** The reader's gesture is over: no scroll is theirs until their hand comes back. */
  function endHand(): void {
    readerHand = false;
    handScrolled = false;
    handUnstamped = false;
    // `#3302`: on iOS a scrollTop write during momentum stops the fling dead, so keeper
    // corrections wait for the gesture; deliberate jumps never queued here.
    for (const hold of heldHolds.splice(0)) hold();
  }

  /**
   * End the reader's gesture once the list has stood still for `QUIET_FRAMES` rendering frames, where
   * nothing else ends it: a gesture that scrolled nothing (no scroll, so no `scrollend`), and any
   * gesture where the browser has no `scrollend` (Safari before 26.2). Frames, not a clock: a starved
   * device renders fewer of them, and a list still moving scrolls in every frame it renders. Where the
   * browser reports `scrollend`, a gesture that scrolled waits for it (a held scrollbar rests without
   * scrolling).
   */
  function watchQuiet(): void {
    quietFrames = 0;
    if (quietWatching || typeof requestAnimationFrame !== "function") return;
    quietWatching = true;
    const step = (): void => {
      if (!readerHand || (handScrolled && scrollEndSupported())) { quietWatching = false; return; }
      quietFrames += 1;
      if (quietFrames >= QUIET_FRAMES) { endHand(); quietWatching = false; return; }
      requestAnimationFrame(step);
    };
    requestAnimationFrame(step);
  }

  /** This owner has just set `area`'s place directly: its scroll event will stand where the place is now. */
  function noteWritten(area: HTMLElement): void {
    echoTop = area.scrollTop;
  }

  /** This owner hands the list's place to the browser to move (a smooth scroll, a scroll into view):
   * the page takes the scroll over, so the reader's gesture ends here and none of that scroll is theirs. */
  function noteOwnGlide(): void {
    noteOwnWrite();
    endHand();
    echoTop = null;
  }

  /** Whether the browser reports a scroll settling (`scrollend`), which ends a reader's gesture. */
  function scrollEndSupported(): boolean {
    return typeof window !== "undefined" && "onscrollend" in window;
  }

  /**
   * Open the user-caused hold (`#2076`): for the act's own restore and the keeper
   * pass that follows it (three frames), no foot writer moves the list and no
   * arrival is followed — the touched row's top is the place kept. Where no frames
   * run (a fake DOM), the hold ends with the task: nothing async races it there.
   */
  function openUserHold(): void {
    userHold = true;
    holdActAt = Date.now();
    const gen = ++holdGen;
    if (typeof requestAnimationFrame === "function") {
      let frames = 3;
      const step = (): void => {
        if (gen !== holdGen) return;
        frames -= 1;
        if (frames <= 0) { userHold = false; return; }
        requestAnimationFrame(step);
      };
      requestAnimationFrame(step);
    } else if (typeof queueMicrotask === "function") {
      queueMicrotask(() => { if (gen === holdGen) userHold = false; });
    } else {
      userHold = false;
    }
  }

  /** Whether a user-caused height change is settling (`#2076`): its hold stands.
   * Only acts that change a message's height open one, so a keeper or arrival
   * gated by this is never held off by a navigation key or a selection press. */
  function userChangeActive(): boolean {
    return userHold;
  }

  /** `pane`'s room set in `area`, made where it hasn't got one yet. */
  function roomSet(area: HTMLElement, pane: HTMLElement): PaneRooms {
    for (const rooms of roomSets) if (rooms.area === area && rooms.pane === pane) return rooms;
    const rooms: PaneRooms = { area, pane, foot: null, head: null, floor: null };
    roomSets.add(rooms);
    return rooms;
  }

  /**
   * The room set `row`'s rooms belong to: its pane's, the scroller's own child
   * that holds it (`#3400`). A row with no parent chain to its scroller names
   * no pane — a stand-in DOM, or a list a redraw has already detached — and
   * its scroller holds one shared set for those, which is the old behaviour
   * kept deliberately and scoped to that scroller, since nothing there can
   * tell one pane from another. A row standing in the page always names its
   * pane, so the shared set never decides a real place.
   */
  function roomSetFor(area: HTMLElement, row: Element): PaneRooms {
    return roomSet(area, contentBlock(area, row) ?? area);
  }

  /** The room sets standing in `area`, or every column's where none is named:
   * a snapshot, since a clear can take a set's last room while this walks it. */
  function roomsIn(area?: HTMLElement): PaneRooms[] {
    return [...roomSets].filter((rooms) => area === undefined || rooms.area === area);
  }

  /** A set whose last room has gone isn't kept. A hold that dropped one room
   * to make another puts the set back as it adds (`addHeadRoom` and friends). */
  function forgetRooms(rooms: PaneRooms): void {
    if (rooms.foot === null && rooms.head === null && rooms.floor === null) roomSets.delete(rooms);
  }

  /** Whether `element` stands in `area`, where this host can say. One that
   * can't — no `contains` at all — is taken at the set's word, which recorded
   * the scroller its room was made in. */
  function standingIn(element: HTMLElement, area: HTMLElement): boolean {
    return typeof area.contains !== "function" || area.contains(element);
  }

  /** Give the list under `anchor` `px` more room past its foot (`#2076`), in
   * that anchor's own pane. */
  function addFootRoom(area: HTMLElement, anchor: Element, px: number): void {
    const list = anchor.parentNode as HTMLElement | null;
    if (!list || typeof list.style !== "object" || px <= 0) return;
    const rooms = roomSetFor(area, anchor);
    let foot = rooms.foot;
    if (foot === null || foot.list !== list) {
      clearFootRoom(rooms);
      foot = { list, px: 0, padding: list.style.paddingBottom || "" };
      rooms.foot = foot;
    }
    roomSets.add(rooms);
    foot.px += px;
    list.style.paddingBottom = `${foot.px}px`;
  }

  /** Take a pane's held room past the foot away (`#2076`): the rows' foot is the foot again. */
  function clearFootRoom(rooms: PaneRooms): void {
    if (rooms.foot === null) return;
    rooms.foot.list.style.paddingBottom = rooms.foot.padding;
    rooms.foot = null;
    forgetRooms(rooms);
  }

  /** Take away the foot room drawn in `area`, and only that: a reader's scroll
   * or a write to the foot here doesn't reclaim a hidden pane's (`#3400`). */
  function clearDrawnFootRooms(area: HTMLElement): void {
    for (const rooms of roomsIn(area)) {
      if (rooms.foot !== null && drawnRoom(rooms.foot.list, area)) clearFootRoom(rooms);
    }
  }

  /**
   * The room held past the foot that's drawn in `area`, else 0 (`#2076`,
   * `#3400`). This asks for a box, as the clears do, rather than for
   * containment: preserving a hidden room is what made the wrong answer live
   * long enough to matter, and its number then shortened the shown view's
   * `footGap` and `footTop` by a room its `scrollHeight` never contained.
   */
  function footRoom(area: HTMLElement): number {
    let px = 0;
    for (const rooms of roomsIn(area)) {
      if (rooms.foot !== null && drawnRoom(rooms.foot.list, area)) px += rooms.foot.px;
    }
    return px;
  }

  function holdsRoom(area: HTMLElement): boolean {
    if (footRoom(area) > 0) return true;
    // A hidden floor isn't the shown view's to stand in either: counted here,
    // it vetoed the dock keeper and the chips' foot following for as long as
    // the document stayed parked (`#3400`).
    return roomsIn(area).some((rooms) => rooms.floor !== null && rooms.floor.px > 0
      && drawnRoom(rooms.floor.box, area));
  }

  /** An element's drawn top, or null where this host lays nothing out for it. */
  function measuredTop(element: Element): number | null {
    if (typeof element.getBoundingClientRect !== "function") return null;
    try {
      const rect = element.getBoundingClientRect();
      if (!rect || !Number.isFinite(rect.top)) return null;
      return rect.top === 0 && rect.bottom === 0 ? null : rect.top;
    } catch {
      return null;
    }
  }

  /**
   * Give `list` room above its first row until `row` has really moved `px`
   * down (`#2285`, `#3400`), on the list element itself, and answer how far
   * past `px` it had to go. The padding is measured rather than trusted:
   * where it stops a first row's margin collapsing through the list, the
   * rows move by the margin as well, so the padding settles smaller than
   * the room it makes. A room smaller than that margin can't be landed by
   * padding at all — any padding releases the whole margin — so the excess
   * goes back to the caller, whose scroll absorbs it. The record's `px` keeps
   * the displacement either way, since that's what reclaiming the room undoes.
   * A host whose rects don't follow its padding keeps the old arithmetic.
   * Dropping a different list's room happens inside `rooms` alone, so a hold
   * in one pane never spends another pane's place.
   */
  function addHeadRoom(rooms: PaneRooms, list: HTMLElement, row: Element, px: number): number {
    if (typeof list.style !== "object" || px <= 0) return 0;
    let head = rooms.head;
    if (head === null || head.list !== list) {
      clearHeadRoom(rooms);
      head = {
        list, px: 0, padPx: 0, padding: list.style.paddingTop || "",
        base: typeof getComputedStyle === "function" ? parseFloat(getComputedStyle(list).paddingTop) || 0 : 0,
      };
      rooms.head = head;
    }
    roomSets.add(rooms);
    const setPad = (pad: number): void => {
      head.padPx = pad;
      list.style.paddingTop = `${head.base + pad}px`;
    };
    const before = measuredTop(row);
    setPad(head.padPx + px);
    if (before === null) {
      head.px += px;
      return 0;
    }
    let after = measuredTop(row);
    if (after === null || after - before <= 0) {
      head.px += px;
      return 0;
    }
    let moved = after - before;
    for (let tries = 0; tries < 2 && Math.abs(moved - px) > 0.01; tries += 1) {
      const wantedPad = head.padPx + (px - moved);
      if (wantedPad <= 0) break;
      setPad(wantedPad);
      after = measuredTop(row);
      if (after === null) break;
      moved = after - before;
    }
    head.px += moved;
    return moved - px;
  }

  /**
   * Whether a room's element is drawn, in `area` where one is named (`#3400`).
   * Views share a scroller here, so a hidden document's pane still sits inside
   * the area a channel scrolls; what says the room is this view's to spend, or
   * to count at its foot, is a box, not containment. A box that can't be read
   * counts as drawn everywhere this is asked, so a host with no layout keeps
   * the old behaviour as one answer rather than several: nothing survives a
   * deliberate clear there, and the foot counts what the clear would take.
   * Reclaim still leaves a room whose place it can't measure, as it always has.
   */
  function drawnRoom(element: HTMLElement | null, area?: HTMLElement): boolean {
    if (element === null) return false;
    if (area !== undefined && !standingIn(element, area)) return false;
    if (typeof element.getBoundingClientRect !== "function") return true;
    try {
      const rect = element.getBoundingClientRect();
      // A box with no top to report isn't a hidden one; only the empty box
      // a `display: none` pane measures says nobody can see the room.
      return !rect || !Number.isFinite(rect.top) || !(rect.top === 0 && rect.bottom === 0);
    } catch {
      return true;
    }
  }

  /** Take the rooms a tap held away (`#2285`): the room above the rows, whose height it
   * answers, and the floor, where they're drawn in `area` — a channel filter change
   * doesn't spend a hidden reader's floor (`#3400`). With no area named it takes what's
   * drawn in every column, since that caller places each of them right after; a caller
   * placing one list names its area. */
  function clearTapRooms(area?: HTMLElement): number {
    let px = 0;
    for (const rooms of roomsIn(area)) {
      if (rooms.floor !== null && drawnRoom(rooms.floor.box, area)) clearFloor(rooms);
      if (rooms.head !== null && drawnRoom(rooms.head.list, area)) px += clearHeadRoom(rooms);
    }
    return px;
  }

  /** Take a pane's held room above the rows away and answer how far it had moved them (`#2285`). */
  function clearHeadRoom(rooms: PaneRooms): number {
    if (rooms.head === null) return 0;
    const px = rooms.head.px;
    rooms.head.list.style.paddingTop = rooms.head.padding;
    rooms.head = null;
    forgetRooms(rooms);
    return px;
  }

  /**
   * Take away only the rooms that belong to `root` (`#3400`): the head and
   * foot room standing in it, and the floor under the pane that holds it.
   * A document opening asks for this, since the room its predecessor's
   * bookmark held would otherwise stand as a blank gap over the new
   * document, while a channel list's room in the same scroller isn't the
   * reader's to spend. Each room answers for itself rather than the pane
   * answering for all of them, so the documents list trading places with
   * the reader inside one pane keeps a room the body never held.
   */
  function clearRoomsIn(root: HTMLElement): void {
    const belongs = (element: HTMLElement | undefined): boolean => element !== undefined
      && (element === root
        || (typeof root.contains === "function" && root.contains(element))
        || (typeof element.contains === "function" && element.contains(root)));
    for (const rooms of roomsIn()) {
      if (belongs(rooms.head?.list)) clearHeadRoom(rooms);
      if (belongs(rooms.foot?.list)) clearFootRoom(rooms);
      if (belongs(rooms.floor?.box)) clearFloor(rooms);
    }
  }

  /** The head room on record in `area`, summed over its panes (`#2285`): not
   * drawn room, as the interface says, and a room whose list a redraw has
   * detached from the scroller isn't on its record any more. */
  function headRoom(area: HTMLElement): number {
    let px = 0;
    for (const rooms of roomsIn(area)) {
      if (rooms.head !== null && standingIn(rooms.head.list, area)) px += rooms.head.px;
    }
    return px;
  }

  /**
   * Reclaim the room above the rows once it is scrolled wholly off the top (`#2285`): the
   * room goes and the place moves up by how far the room had moved the rows, in the same
   * task, so no frame shows anything below it move. The room's own place is what says
   * it's off the top, not the scroll offset (`#3400`): a document's room can stand well
   * below the scroller's head, inside a list under two paragraphs, and reclaiming it at
   * a scroll of its height held the rows while jumping everything above the room down by
   * that height. Each pane's room is judged on its own place, measured fresh
   * after the last reclaim moved the scroll, and a room nobody can see isn't
   * reclaimed at all, since another view scrolling in the shared scroller
   * shouldn't spend its place on a hidden document. A host that draws no
   * boxes keeps the scroll-offset test alone.
   */
  function reclaimHeadRoom(area: HTMLElement): void {
    for (const rooms of roomsIn(area)) {
      const head = rooms.head;
      if (head === null || head.px <= 0 || !drawnRoom(head.list, area)) continue;
      const px = head.px;
      if (area.scrollTop < px) continue;
      if (typeof head.list.getBoundingClientRect === "function"
        && typeof area.getBoundingClientRect === "function") {
        const listTop = measuredTop(head.list);
        let areaTop: number | null = null;
        try {
          const rect = area.getBoundingClientRect();
          areaTop = rect && Number.isFinite(rect.top) ? rect.top : null;
        } catch {
          areaTop = null;
        }
        if (listTop === null || areaTop === null) continue;
        if (listTop + px > areaTop + 0.5) continue;
      }
      const top = area.scrollTop;
      clearHeadRoom(rooms);
      noteOwnWrite();
      area.scrollTop = top - px;
      noteWritten(area);
    }
  }

  /** The scroller's own child that holds `row` (the pane its list and composer stand in), else null. */
  function contentBlock(area: HTMLElement, row: Element): HTMLElement | null {
    let at = row as HTMLElement | null;
    while (at && at.parentElement !== area) at = at.parentElement;
    return at && typeof at.style === "object" ? at : null;
  }

  /**
   * Raise the floor under the content until `area` can scroll to `wanted` (`#2285`), exactly.
   * The floor is a least height on the scroller's own child that holds the row (its pane), so
   * the room it makes stands below everything in it — the rows, the search's server line, the
   * composer — and content that shrinks there afterwards (the composer giving back the floating
   * chips' room, a line folding) shrinks into the floor instead of taking the foot up and letting
   * the browser's clamp move the row. `scrollHeight` measures the content only where it
   * overflows, so the block is measured once with a floor high enough to overflow, and the floor
   * is then set to what the place needs.
   */
  function raiseFloor(area: HTMLElement, row: Element, wanted: number): void {
    const view = area.clientHeight || 0;
    if (wanted <= area.scrollHeight - view) return;
    const box = contentBlock(area, row);
    if (!box) return;
    // The box is the pane, so its own set is where the floor belongs: raising
    // this pane's floor no longer takes a hidden pane's away first.
    const rooms = roomSet(area, box);
    let floor = rooms.floor;
    if (floor === null || floor.box !== box) {
      clearFloor(rooms);
      floor = { box, min: box.style.minHeight || "", px: 0 };
      rooms.floor = floor;
    }
    roomSets.add(rooms);
    const probe = Math.ceil(box.getBoundingClientRect().height + view + wanted);
    box.style.minHeight = `${probe}px`;
    const around = area.scrollHeight - probe;
    floor.px = Math.max(0, Math.ceil(view + wanted - around));
    box.style.minHeight = `${floor.px}px`;
  }

  /** Take a pane's floor away (`#2285`): the content's own height is the foot again. */
  function clearFloor(rooms: PaneRooms): void {
    if (rooms.floor === null) return;
    rooms.floor.box.style.minHeight = rooms.floor.min;
    rooms.floor = null;
    forgetRooms(rooms);
  }

  /**
   * Lower each drawn floor to what the place shown needs (`#2285`), on every scroll: only room
   * below the viewport's foot goes, so nothing on screen moves, and a reader scrolling up from
   * a held place gives the room back as they go instead of meeting a clamp. Gone at the head,
   * or once the content stands taller than the floor by itself. A hidden pane's floor isn't
   * trimmed by another view's spare scroll, and the spare is read fresh for each pane, since
   * lowering one floor is what changes it.
   */
  function trimFloor(area: HTMLElement): void {
    for (const rooms of roomsIn(area)) {
      const floor = rooms.floor;
      if (floor === null || !drawnRoom(floor.box, area)) continue;
      // At the head no place needs room past the foot.
      if (area.scrollTop <= 0) {
        clearFloor(rooms);
        continue;
      }
      const spare = area.scrollHeight - (area.clientHeight || 0) - area.scrollTop;
      if (spare <= 0.5) continue;
      floor.px = Math.max(0, Math.ceil(floor.px - spare));
      floor.box.style.minHeight = `${floor.px}px`;
      if (floor.box.getBoundingClientRect().height > floor.px + 0.5) clearFloor(rooms);
    }
  }

  /**
   * Hold `row`'s top where it was after a change that moved it by `delta` px down the
   * viewport (`#2285`): the scroll write the filter keeper makes (`nudge`), but where the
   * list cannot scroll that far — it fits, or the row is near either end — the room it
   * lacks is added instead of the browser's clamp moving the row: past the foot by the
   * user-caused hold's own room (`writeHold`, `#2076`), above the head by room on the
   * list itself. Answers nothing; the row stands where it stood.
   */
  function holdRowAt(area: HTMLElement, row: Element, delta: number): void {
    if (Math.abs(delta) <= 0.5) return;
    // The scroll watch reclaims the room this may add; stand it before there is any.
    watchInput(area);
    const wanted = area.scrollTop + delta;
    if (wanted >= 0) {
      raiseFloor(area, row, wanted);
      writeHold(area, row, delta);
      return;
    }
    const list = row.parentNode as HTMLElement | null;
    if (!list) return;
    // One head room stands for a pane, and a document can ask for it on
    // several parents in turn — the body for a paragraph, a list for an
    // item (`#3400`). Dropping the old room moves the row by its whole
    // height where it stood above, and the delta was measured while it
    // still stood, so what the drop did joins what the new room owes
    // rather than jumping the row by the earlier room. Another pane's room
    // isn't dropped here at all: it stands in a set of its own, so needing
    // room in the channel doesn't spend a hidden document's parked place.
    const rooms = roomSetFor(area, row);
    let need = -wanted;
    if (rooms.head !== null && rooms.head.list !== list) {
      const before = measuredTop(row);
      clearHeadRoom(rooms);
      const after = measuredTop(row);
      if (before !== null && after !== null) need += before - after;
    }
    const excess = need > 0 ? addHeadRoom(rooms, list, row, need) : -need;
    const place = Math.max(0, excess);
    // The excess is spent as scroll, and a list that fits the screen hasn't
    // any to spend (`#3400`): the floor makes the place reachable first, as
    // it does for a hold past the foot, rather than the clamp leaving the
    // card where the released margin put it.
    if (place > 0) raiseFloor(area, row, place);
    forgetRooms(rooms);
    if (area.scrollTop !== place) {
      noteOwnWrite();
      area.scrollTop = place;
      noteWritten(area);
    }
  }

  /**
   * Write `area`'s place to hold an anchor's top (`#2076`): where holding it would
   * scroll past the foot of what stands — a user-caused shrink at the end of the
   * history — the room past the foot is grown by the deficit first, so the top
   * holds and the foot lifts, as the policy asks, instead of the browser's clamp
   * taking every row up by the shrink.
   */
  function writeHold(area: HTMLElement, anchor: Element, delta: number, deferred = false): void {
    if (Math.abs(delta) <= 0.5) return;
    if (handScrolled) { heldHolds.push(() => writeHold(area, anchor, delta, true)); return; }
    const max = Math.max(0, area.scrollHeight - (area.clientHeight || 0));
    // `#3322`: a correction deferred through a fling is judged where the reader
    // settled, not where the content changed. The reader may have reached an
    // end meanwhile, so the end absorbs the rest; inventing room there would
    // scroll them thousands of pixels past the rows and hide later arrivals.
    const wanted = deferred
      ? Math.min(Math.max(area.scrollTop + delta, 0), max)
      : area.scrollTop + delta;
    if (Math.abs(wanted - area.scrollTop) <= 0.5) return;
    // `#2564`: scrollHeight is the content's height rounded to a whole pixel, and the browser lands the write on the
    // nearest whole pixel no further than scrollHeight - clientHeight. Room sized from the rounded height can fall
    // short by up to a pixel, and the reader's row is then left up to a pixel off instead of at most half: room
    // for the pixel the write lands on, and one more for the rounding of the height itself.
    const landing = Math.round(wanted);
    if (landing > max) addFootRoom(area, anchor, landing - max + 1);
    noteOwnWrite();
    area.scrollTop = wanted;
    noteWritten(area);
  }

  /**
   * Move `area` by `delta`, or not at all when it would not move (`#2066
   * vibe-talk-page-freeze`): every other writer in the page already guards this way
   * (readcore, threadentry, the read-aloud follow), and an unguarded same-value write
   * is still a style-and-scroll pass per redraw — the owner's trace shows writes to
   * the same `scrollTop` on almost every frame. Skipping the write also skips the
   * own-write note, so a reader's scroll inside the next second is not mistaken for
   * this keeper's echo. Answers whether it wrote.
   */
  function writeDelta(area: HTMLElement, delta: number): boolean {
    if (Math.abs(delta) <= 0.5) return false;
    noteOwnWrite();
    area.scrollTop += delta;
    noteWritten(area);
    return true;
  }

  /** Put `area` at `top` (clamped as the browser clamps it), or not at all when already there. */
  function writeTo(area: HTMLElement, top: number): boolean {
    const max = Math.max(0, area.scrollHeight - area.clientHeight);
    const clamped = Math.min(Math.max(top, 0), max);
    if (Math.abs(area.scrollTop - clamped) <= 0.5) return false;
    noteOwnWrite();
    area.scrollTop = top;
    noteWritten(area);
    return true;
  }

  /**
   * Stand the input watch on `area`, once a port. `#2545 scrollkeep-own-write-window`: whose scroll
   * it was is decided by the reader's hand, never by the clock. A scroll while the reader's hand is
   * on the list (a wheel, a touch, a press on the scrollbar, a scroll key outside a text field, until
   * that gesture has settled) is the reader's; any other scroll is the page's, however late its event
   * arrives. It replaced "a scroll more than 1000 ms after this owner's own write is the reader's",
   * which a busy device broke: the late echo of a page write read as the reader moving, and a
   * search clear folded the list after only the page had moved it.
   */
  function watchInput(area: HTMLElement): void {
    if (inputPort === area || typeof area.addEventListener !== "function") return;
    inputPort = area;
    const stamp = () => { userInputAt = Date.now(); readerInputAt = userInputAt; listInputAt.set(area, userInputAt); };
    // A hand already on the list keeps what it has scrolled (a drag's next move, a wheel's next notch).
    // A hand on this list itself is the reader's input at once; a scroll key from outside it is stamped
    // only by the scroll it causes here (`handUnstamped`).
    const hand = (onList: boolean): void => {
      if (!readerHand) { handScrolled = false; handUnstamped = !onList; } else if (onList) handUnstamped = false;
      readerHand = true;
      if (onList) stamp();
      watchQuiet();
    };
    const onListHand = (): void => hand(true);
    area.addEventListener("wheel", onListHand, { passive: true });
    // A touch is the reader's input (`#2091`), but only a drag scrolls: a tap opens no hand, so the
    // page's next write is never credited to the reader who tapped a card.
    area.addEventListener("touchstart", stamp, { passive: true });
    area.addEventListener("touchmove", onListHand, { passive: true });
    // The scrollbar is the port itself under the pointer; a row, a button or a chip is not.
    area.addEventListener("pointerdown", (event: Event) => { if (event.target === area) hand(true); }, { passive: true });
    // Keys and the gesture's end are heard on the document, in its capture phase, and taken off when
    // the watch moves to another area. A scroll key reaches the list with focus on the body too (a click
    // on blank page or a header leaves it there): `isReaderScrollKey`. `scrollend` does not bubble, but
    // every ancestor sees it on the way down, so the list itself carries no `scrollend` listener of
    // this owner's: the keyboard counts those, as the scroll ends a page key waits for.
    if (portDocListeners) portDocListeners();
    portDocListeners = null;
    const doc = area.ownerDocument;
    if (doc && typeof doc.addEventListener === "function") {
      // With focus on the body, the key reaches every column's keeper: it is this list's only if this
      // list then scrolls.
      const keys = (event: Event): void => {
        if (!isReaderScrollKey(event, area)) return;
        const target = event.target as Node | null;
        hand(!!target && (target === area || (typeof area.contains === "function" && area.contains(target))));
      };
      const ended = (event: Event): void => { if (event.target === area) endHand(); };
      doc.addEventListener("keydown", keys, { capture: true });
      doc.addEventListener("scrollend", ended, { capture: true, passive: true });
      portDocListeners = () => {
        if (typeof doc.removeEventListener !== "function") return;
        doc.removeEventListener("keydown", keys, { capture: true });
        doc.removeEventListener("scrollend", ended, { capture: true });
      };
    }
    area.addEventListener("scroll", () => {
      // This owner's own write's echo stands where the write put the place; a fling's momentum moves on from it.
      const echo = echoTop !== null && Math.abs(area.scrollTop - echoTop) <= 1;
      echoTop = null;
      // Room above the rows scrolled wholly off the top goes unseen, and the floor under a
      // held place keeps only what the place shown needs (`#2285`).
      reclaimHeadRoom(area);
      trimFloor(area);
      // The reader's own scroll (not a page write) reclaims the held room past the foot
      // (`#2076`): the place is theirs again, room included.
      if (readerHand && !echo) {
        handScrolled = true;
        quietFrames = 0;
        if (handUnstamped) { handUnstamped = false; stamp(); } else { userInputAt = Date.now(); listInputAt.set(area, userInputAt); }
        clearDrawnFootRooms(area);
      }
    }, { passive: true });
  }

  /** Whether the reader has given input since `mark` was taken. */
  function userMovedSince(mark: ScrollMark): boolean {
    return mark.inputAt !== undefined && userInputAt > mark.inputAt;
  }

  function userMovedSinceIn(area: Element | null, mark: { readonly inputAt?: number }): boolean {
    if (mark.inputAt === undefined) return false;
    // No list named: any list's input counts, as `userMovedSince` has it.
    if (!area) return userInputAt > mark.inputAt;
    const at = listInputAt.get(area);
    return at !== undefined && at > mark.inputAt;
  }

  /**
   * The write that holds an anchor at the place the reader's own scroll chose (`#1880b`):
   * a change above the anchor moves its drawn top by its growth, and holding the list's
   * scroll position still would let that growth push what the reader is reading down the
   * screen by the same amount. So the write is the change's own displacement — the
   * anchor's drawn-top delta plus however far the reader has scrolled since the
   * capture — never the capture's place. With no reader scroll since, it is the
   * classic hold exactly.
   */
  function compensatedDelta(area: HTMLElement, mark: ScrollMark, topNow: number): number {
    // Only a view the reader themselves scrolled since the capture is compensated
    // (`#1880b`, scoped): deliberate flows (a filter walk, an older-page load) move
    // the list between capture and restore by their own writes, and counting those
    // as the reader's scroll over-compensates exactly the places they anchor.
    if (!userMovedSince(mark)) return topNow - mark.top;
    const userDelta = mark.scrollTop !== undefined ? area.scrollTop - mark.scrollTop : 0;
    return (topNow - mark.top) + userDelta;
  }

  function visibleList(): HTMLElement {
    return el(deps.currentView() === "discord"
      ? (deps.channelView() === "threads" && !deps.pinnedOnly() ? "thread-list" : shownChannelList().id)
      : "transcript");
  }

  function shownChannelList(): HTMLElement {
    return el(deps.pinnedOnly() ? "pinned-log" : "discord-log");
  }

  /**
   * This is the anchor everything below is measured against. A browser has its own scroll anchoring,
   * and it is exactly the wrong tool here — it is defeated by a mutation ABOVE the viewport, which
   * is precisely what collapsing a message the reader has already scrolled past is.
   */
  function scrollAnchor(area: HTMLElement): Element | null {
    const edge = area.getBoundingClientRect().top;
    const items = visibleList().children;
    // `#1920 vibe-talk-main-thread-switch-and-scroll-lag`: the anchor is the first drawn row
    // reaching past the edge, and drawn rows stand in list order with non-decreasing bottoms,
    // so a binary search finds it in O(log n) measured rows however long the history is. The
    // `#1913` scans this replaces walked from the head, or up from the foot, and a reader
    // parked mid-list — the ordinary case on a long channel — paid one layout read per row
    // between the foot (or the head) and the screen on every capture: about a thousand reads
    // on a 2000-row channel, inside every view switch and every held redraw. Rows with no
    // box of their own (hidden, or members of a collapsed run of read messages, `#221
    // read-modes`) are left out before the search, as `readerPlace` leaves them out, so the
    // measured bottoms never decrease.
    const drawn: Element[] = [];
    for (const li of items) {
      if (li.getAttribute("data-read-run") === "member") continue;
      if ((li as HTMLElement).hidden) continue;
      // `#2257`: a row a search hides has no box either (its class, read without a layout read);
      // measured, its zero bottom would break the search's order and pick a hidden anchor.
      if (/(^|\s)search-hidden(\s|$)/.test(li.getAttribute("class") || "")) continue;
      drawn.push(li);
    }
    let lo = 0;
    let hi = drawn.length;
    while (lo < hi) {
      const mid = (lo + hi) >> 1;
      if ((drawn[mid] as HTMLElement).getBoundingClientRect().bottom > edge) hi = mid;
      else lo = mid + 1;
    }
    const found = drawn[lo];
    if (found) return found;
    return items.length > 0 ? items[items.length - 1] as Element : null;
  }

  /**
   * Capture the anchor's offset, mutate, measure it again, and move the scroll position by the
   * difference. Explicit, because the alternative is trusting browser scroll anchoring, and the
   * whole point is that it does not hold for a change made above the viewport.
   *
   * A reader who was already at the bottom is the one exception: for them "the same thing" IS the
   * newest line, so the view follows it — unless the change is their own act (`#2076`): then the
   * row they touched is held by its top, like any other reader, and only an arrival follows.
   * A change named "other" in a channel list does not follow at all (`#2354`): growth the reader did
   * not cause there holds the reader at the foot by their row as well.
   */
  function preservingScroll(mutate: () => void, cause?: ScrollCause): void {
    const mark = captureScroll(cause);
    // A rebuild inside takes the reader's text selection with the rows it replaces: kept, and
    // put back on the rebuilt row after (`#1209 selection-survives-updates`).
    const area = el("scroll-area");
    const selection = deps.selectionIn ? deps.selectionIn(area) : null;
    holdDepth += 1;
    try {
      mutate();
    } finally {
      holdDepth -= 1;
    }
    restoreScroll(mark);
    if (selection && deps.restoreSelectionIn) deps.restoreSelectionIn(area, selection);
  }

  /**
   * The error panel above #scroll-area, the freshness pill's room inside it: browser scroll anchoring
   * holds for neither, so the line being read, or the newest line, would move by the change's height:
   * 74-89px for a failed refresh's panel (`#33 error-banner-scroll-shift`).
   *
   * Not for a reader at the very top, nor off the main screen. At the top the first row is the
   * anchor, and holding it would scroll the header out of view: that reader is meant to see the
   * header move down. Off the main screen there is no list on screen to hold.
   */
  function holdingReader(mutate: () => void): void {
    if (deps.onMain() && el("scroll-area").scrollTop > 0) preservingScroll(mutate);
    else mutate();
  }

  /**
   * Split out of `preservingScroll` so that `#51 reply-view` can use the same mechanism across a
   * screen change, where the two halves are separated by everything the reader does on the reply
   * screen. One mechanism, two callers: an anchor is strictly better than a saved `scrollTop` here
   * as well, because hiding an element is allowed to reset its scroll position to zero — and a
   * restore expressed as a DELTA against the anchor is correct whether the browser did that or not.
   */
  function captureScroll(cause?: ScrollCause): ScrollMark {
    const area = el("scroll-area");
    watchInput(area);
    // `#1224 mention-jump-in-view`. A jump's landed row is the reader's latest explicit place:
    // what changes after it holds that row first, not the row that happens to stand at the top.
    const landed = deps.jumpAnchorRow ? deps.jumpAnchorRow() : null;
    if (landed) return { pinned: false, anchor: landed, top: landed.getBoundingClientRect().top, inputAt: userInputAt, scrollTop: area.scrollTop };
    // `#243 filter-keeps-selection`. While a filter change holds a message in place, that message is
    // where the reader is, and the newest line is not followed: nothing but the reader moves it.
    const held = deps.heldFilterRow();
    if (held) return { pinned: false, anchor: held, top: held.getBoundingClientRect().top, inputAt: userInputAt, scrollTop: area.scrollTop };
    // `#262 search-load-older`. While a walk for the search reads older pages, its control holds still and
    // the matches open under it — never the newest line followed, on a list short enough to be at its
    // foot — until the reader scrolls it away, which lets it go. At the head of the list it may have moved
    // without the reader: the sentence above it that nothing matched goes once something does, and there is
    // no room above to keep it where it stood. Measured only while a walk runs.
    const walk = deps.searchWalk();
    if (walk && walk.anchored) {
      const chip = el("load-older");
      const top = chip.getBoundingClientRect().top;
      if (!chip.hidden && (Math.abs(top - walk.chipTop) <= 1 || area.scrollTop <= 1)) {
        walk.chipTop = top;
        return { pinned: false, anchor: chip, top, inputAt: userInputAt, scrollTop: area.scrollTop };
      }
      walk.anchored = false;
    }
    const anchor = scrollAnchor(area);
    const below = anchor ? drawnBelow(anchor) : null;
    return {
      // Rest, not the slack, as `followsNewest` reads it (`#1209`'s near-foot case).
      pinned: deps.atBottom(area, deps.restSlackPx),
      anchor,
      top: anchor ? anchor.getBoundingClientRect().top : 0,
      anchorId: anchor ? anchor.getAttribute("data-id") : null,
      below,
      belowId: below ? below.getAttribute("data-id") : null,
      belowTop: below ? below.getBoundingClientRect().top : undefined,
      composerTop: composerBefore(area),
      inputAt: userInputAt,
      scrollTop: area.scrollTop,
      // The top-anchor rule is the channel lists' (`#2076`): the call transcript
      // keeps its own following contract for a tapped card (`#431`), so a hold
      // never reclassifies a change there.
      userCaused: userHold && deps.currentView() === "discord",
      actAt: holdActAt,
      cause,
    };
  }

  /** The next drawn row below `row` in its list: the first sibling with a box of its own. */
  function nextDrawnRow(row: Element): Element | null {
    const parent = row.parentNode;
    if (!parent) return null;
    const kids = [...parent.children];
    for (let at = kids.indexOf(row) + 1; at < kids.length; at += 1) {
      const next = kids[at] as Element;
      if (next.getAttribute("data-read-run") === "member") continue;
      const box = next.getBoundingClientRect();
      if (box.bottom > box.top) return next;
    }
    return null;
  }

  /**
   * `#2507` guard (a): the row drawn below `row` in its list, read without a layout read until one is
   * found (as `scrollAnchor` reads what is drawn): not hidden, not a member of a collapsed read run, not
   * hidden by a search, and not a far search card's seam (placement takes that away). Null when none.
   */
  function drawnBelow(row: Element): Element | null {
    for (let next = row.nextElementSibling; next; next = next.nextElementSibling) {
      if ((next as HTMLElement).hidden || next.getAttribute("data-read-run") === "member") continue;
      if (next.getAttribute(HIT_SEAM_MARK) !== null) continue;
      if (/(^|\s)search-hidden(\s|$)/.test(next.getAttribute("class") || "")) continue;
      return next;
    }
    return null;
  }

  /** Whether `row` has a box to measure: a row the page's own filter hides has none, and its top reads 0. */
  function hasBox(row: Element): boolean {
    const box = row.getBoundingClientRect();
    return box.bottom > box.top;
  }

  /** `row` in the list as drawn now: itself while it stands there, else the row a redraw put back for message `id`. */
  function standingNow(row: Element | null | undefined, id: string | null | undefined): Element | null {
    if (row && row.parentNode) return row;
    if (!id) return null;
    return [...visibleList().children].find((one) => one.getAttribute("data-id") === id) ?? null;
  }

  /**
   * The row a restore holds for `mark`, and the top it holds it at: the anchor (or the row a redraw put
   * back for its message, re-found by id), or the line of the read run it joined (`shownRowFor`), at the
   * mark's top. `#2507` guard (a): never a row with no box — one the page's own filter hides, live or
   * re-found — whose top reads 0, so holding it moved the list by the old row's whole top: the row drawn
   * below it as the mark was taken is held instead, at ITS top then, so every row still on screen stays
   * where it stood (rule 370). An anchor gone altogether — deleted, or a
   * reply the view now standing doesn't draw (`#3359` review) — takes the
   * same row below, which the guard used to reach only for a boxless one:
   * returning before it left whatever offset another view had put in the
   * shared scroller standing. Null when neither stands with a box.
   */
  function heldRow(mark: ScrollMark): { row: Element; top: number } | null {
    const anchor = standingNow(mark.anchor, mark.anchorId);
    const shown = anchor ? (shownRowFor(anchor) || anchor) as Element : null;
    if (shown && hasBox(shown)) return { row: shown, top: mark.top };
    const below = standingNow(mark.below, mark.belowId);
    const belowShown = below ? (shownRowFor(below) || below) as Element : null;
    if (belowShown && mark.belowTop !== undefined && hasBox(belowShown)) {
      return { row: belowShown, top: mark.belowTop };
    }
    return null;
  }

  /** Hold `anchor` at `targetTop` in `area` across `mutate`, the selection kept as in `preservingScroll`. */
  function preservingScrollAt(area: HTMLElement, anchor: Element, targetTop: number, mutate: () => void): void {
    const selection = deps.selectionIn ? deps.selectionIn(area) : null;
    const list = anchor.parentNode;
    const id = anchor.getAttribute ? anchor.getAttribute("data-id") : null;
    // `#2507` guard (a): the row below, held at its own top should the anchor come back with no box.
    const below = drawnBelow(anchor);
    const belowId = below ? below.getAttribute("data-id") : null;
    const belowTop = below ? below.getBoundingClientRect().top : undefined;
    mutate();
    // `#2279 vibe-talk-post-facto-labels`: an act whose redraw REBUILT the touched row (its
    // message changed, so the row was drawn again) holds the row that stands for it now, found
    // in the same list by its message id, as it would have held the row itself.
    let kept: Element | null = anchor;
    if (!anchor.parentNode && list && id !== null) {
      kept = ([...(list as Element).children] as Element[]).find((row) => row.getAttribute("data-id") === id) ?? null;
    }
    const shown = kept && kept.parentNode ? (shownRowFor(kept) || kept) as Element : null;
    const keptBelow = below && below.parentNode ? below
      : belowId && list ? ([...(list as Element).children] as Element[]).find((row) => row.getAttribute("data-id") === belowId) ?? null : null;
    if (shown && hasBox(shown)) {
      writeHold(area, shown, shown.getBoundingClientRect().top - targetTop);
    } else if (keptBelow && belowTop !== undefined && hasBox(keptBelow)) {
      writeHold(area, keptBelow, keptBelow.getBoundingClientRect().top - belowTop);
    }
    deps.renderJumpNewest();
    if (selection && deps.restoreSelectionIn) deps.restoreSelectionIn(area, selection);
  }

  function toFoot(area: HTMLElement): void {
    // A deliberate write to the foot reclaims the held room (`#2076`): the rows'
    // foot is the foot the reader is taken to. So do the tap's rooms (`#2285`),
    // where they're drawn in this area — an arrival following the channel's
    // foot doesn't lose a hidden reader the place it was parked in (`#3400`).
    clearDrawnFootRooms(area);
    clearTapRooms(area);
    writeTo(area, area.scrollHeight);
  }

  function nudge(area: HTMLElement, delta: number): void {
    writeDelta(area, delta);
  }

  function toPosition(area: HTMLElement, top: number): void {
    writeTo(area, top);
  }

  function wheelBy(area: HTMLElement, px: number): void {
    noteOwnGlide();
    if (typeof area.scrollBy === "function") area.scrollBy({ top: px, behavior: "smooth" });
    else area.scrollTop += px;
  }

  function glideTo(area: HTMLElement, top: number, behavior: string): void {
    noteOwnGlide();
    if (typeof area.scrollTo === "function") area.scrollTo({ top, behavior: behavior as ScrollBehavior });
    else area.scrollTop = top;
  }

  function intoView(element: Element, block: string, inline?: string): void {
    noteOwnGlide();
    if (typeof element.scrollIntoView !== "function") return;
    if (inline === undefined) element.scrollIntoView({ block: block as ScrollLogicalPosition });
    else element.scrollIntoView({ block: block as ScrollLogicalPosition, inline: inline as ScrollLogicalPosition });
  }

  /** The band the reader actually sees, in viewport coordinates: shrunk by the keyboard. */
  function visibleBand(area: HTMLElement): { head: number; foot: number } {
    const box = area.getBoundingClientRect();
    const shown = typeof window !== "undefined" ? calibratedBand(window) : null;
    const band = shown && shown.height > 0 ? { head: Math.max(box.top, shown.top), foot: Math.min(box.bottom, shown.bottom) } : { head: box.top, foot: box.bottom };
    // The bottom chrome (the dock bar) stands over the foot of the screen: a composer
    // kept merely inside the visual viewport can still sit under it with its Send row
    // cut off (`#1839`, liaison on the first shots). The band ends at the bar's top.
    try {
      const dock = el("dock");
      if (dock) {
        const top = dock.getBoundingClientRect().top;
        if (top > band.head && top < band.foot) band.foot = top;
      }
    } catch (_error) {
      // No dock to measure: the viewport's own foot is the band's.
    }
    return band;
  }

  /** Whether `rect` stands even partly in `band`. */
  function inBand(rect: DOMRect, band: { head: number; foot: number }): boolean {
    return rect.height > 0 && rect.bottom > band.head && rect.top < band.foot;
  }

  /**
   * Keep the held composer where it stood, with one measured write (`#1839`): while the
   * reader is dictating, the box they are writing in is the place kept, not a message - but
   * only where the box stood in view as the change began. A reader who has scrolled up
   * into the scrollback with the box still focused is reading, and is left on their
   * message as before (`#1144`): the guard never yanks them back down to the box.
   * False where no composer holds the view, or it stood out of view, so the caller
   * keeps its own hold.
   */
  function keepComposerInView(area: HTMLElement, beforeTop: number | null, userDelta = 0): boolean {
    const composer = deps.composerHeld ? deps.composerHeld() : null;
    if (!composer || beforeTop === null) return false;
    const rect = composer.getBoundingClientRect();
    if (!rect || rect.height <= 0) return true;
    // `#1880b`: the place kept is where the reader's own scroll since the capture
    // left the box, not where it stood at the capture.
    let delta = rect.top - (beforeTop - userDelta);
    // The restore can still leave the box past an edge (the list grew at the foot):
    // bring it just inside, never through the history between. `#2277`: with the keyboard up,
    // its foot is the one the keyboard's jump keeps (`composerFoot`), not the box's padded bottom.
    // `#3224 vibe-talk-full-width-gate-fallout`: priced before the write, not after it. The
    // restore and the edge correction used to be two writes, and where the rows' new heights
    // left the foot a pixel past the keys the second undid the first within the same
    // millisecond — the list written back and forth, which the geometry walk counts. Where
    // the browser clamps the one write at the list's end, an edge correction could not have
    // moved it further anyway.
    const band = visibleBand(area);
    const fitted = deps.composerFoot ? deps.composerFoot(composer) : null;
    const foot = (fitted === null ? rect.bottom : fitted) - delta;
    if (foot > band.foot) delta += foot - band.foot;
    else if (rect.top - delta < band.head) delta += rect.top - delta - band.head;
    writeDelta(area, delta);
    return true;
  }

  /** The held composer's top as a change begins, where it stood in view; else null. */
  function composerBefore(area: HTMLElement): number | null {
    const composer = deps.composerHeld ? deps.composerHeld() : null;
    if (!composer) return null;
    const rect = composer.getBoundingClientRect();
    return rect && inBand(rect, visibleBand(area)) ? rect.top : null;
  }

  function holdingRows(mutate: () => void): void {
    if (holdDepth > 0) {
      mutate();
      return;
    }
    const mark = captureScroll();
    const area = el("scroll-area");
    const composerWas = composerBefore(area);
    const selection = deps.selectionIn ? deps.selectionIn(area) : null;
    holdDepth += 1;
    try {
      mutate();
    } finally {
      holdDepth -= 1;
    }
    if (keepComposerInView(area, composerWas, userMovedSince(mark) && mark.scrollTop !== undefined ? area.scrollTop - mark.scrollTop : 0)) {
      if (selection && deps.restoreSelectionIn) deps.restoreSelectionIn(area, selection);
      return;
    }
    // `#1856`: while Read is following, the redraw is held on nothing: the follow will
    // put the reader back on the sentence being read, and any anchor restore here is a
    // second writer moving the list the other way.
    if (deps.readFollowing && deps.readFollowing()) {
      if (selection && deps.restoreSelectionIn) deps.restoreSelectionIn(area, selection);
      return;
    }
    const held = heldRow(mark);
    if (held) writeHold(area, held.row, compensatedDelta(area, { ...mark, top: held.top }, held.row.getBoundingClientRect().top));
    if (selection && deps.restoreSelectionIn) deps.restoreSelectionIn(area, selection);
  }

  function preservingCollapse(area: HTMLElement, row: HTMLElement, head: number, foot: number, mutate: () => void): void {
    // The reader's own act in a channel list (`#2076`): its hold stands over the
    // keeper pass that follows, so nothing takes the list to its foot while the
    // fold settles. The call transcript is not a channel list: a tapped card
    // there keeps the foot it was following (`#431 voice-transcript-expand`).
    if (deps.currentView() === "discord") openUserHold();
    // A live held anchor (a filter hold, a search walk, a landed jump on another row) owns
    // the reader's place over this act's own choice, as `captureScroll` has it: the act's
    // readerActed is what ends such a hold, and it has not run here.
    const jump = deps.jumpAnchorRow ? deps.jumpAnchorRow() : null;
    if (deps.heldFilterRow() || (deps.searchWalk && deps.searchWalk()) || (jump && jump !== row)) {
      preservingScroll(mutate);
      return;
    }
    if (deps.currentView() !== "discord" && deps.atBottom(area, deps.restSlackPx)) {
      mutate();
      writeTo(area, area.scrollHeight);
      deps.renderJumpNewest();
      return;
    }
    // No foot branch in a channel list (`#2076 vibe-talk-top-anchor-policy`): at
    // the end of the history the touched row is held by its top like anywhere
    // else, and what is below it moves — the composer lifting off the bottom
    // included. Following the foot is the arrival path's (`followIfPinned`).
    const box = row.getBoundingClientRect();
    if (box.top >= head - 1) {
      preservingScrollAt(area, row, box.top, mutate);
    } else if (box.bottom <= foot + 1) {
      const next = nextDrawnRow(row);
      if (next) preservingScrollAt(area, next, next.getBoundingClientRect().top, mutate);
      else preservingScrollAt(area, row, box.top, mutate);
    } else {
      preservingScrollCentered(area, row, head, foot, mutate);
    }
  }

  /** The last drawn row above `row` in its list: the nearest sibling with a box of its own. */
  function prevDrawnRow(row: Element): Element | null {
    const parent = row.parentNode;
    if (!parent) return null;
    const kids = [...parent.children];
    for (let at = kids.indexOf(row) - 1; at >= 0; at -= 1) {
      const prev = kids[at] as Element;
      if (prev.getAttribute("data-read-run") === "member") continue;
      const box = prev.getBoundingClientRect();
      if (box.bottom > box.top) return prev;
    }
    return null;
  }

  /**
   * Open a shrink session on `row` (`#2091`): the case, the anchor that holds,
   * and `apply`, which writes the list back to it. Null where another hold owns
   * the reader's place (a filter hold, a search walk, a landed jump), where the
   * caller falls back to `preservingScroll`.
   */
  function shrinkSession(area: HTMLElement, row: HTMLElement, head: number, foot: number): { apply(): number | null; judge(): AnchorCheck | null; inputAtStart: number } | null {
    const jump = deps.jumpAnchorRow ? deps.jumpAnchorRow() : null;
    if (deps.heldFilterRow() || (deps.searchWalk && deps.searchWalk()) || (jump && jump !== row)) return null;
    if (!row.parentNode) return null;
    const box = row.getBoundingClientRect();
    const kind = shrinkCase(box, head, foot);
    const prev = prevDrawnRow(row);
    const next = nextDrawnRow(row);
    // What holds, by case: above it the row's own top (the fold line stands
    // where the row stood); below it the next drawn row's top; spanning, the
    // seam — where the rows before and after meet, at the fold line.
    const prevBottom = prev ? prev.getBoundingClientRect().bottom : box.top;
    const belowY = next ? next.getBoundingClientRect().top : box.bottom;
    const inputAtStart = readerInputAt;
    // Where the content above the shrink will stand: the row itself, or — where
    // it folds into a run of read rows above it — that run's head, whose top is
    // the first thing above the shrink that must hold. Read rows above that
    // will join the run are walked over by their archived dress.
    let headTop = box.top;
    let headEl: Element = row;
    {
      let el: Element = row;
      for (;;) {
        const above = prevDrawnRow(el);
        if (!above || above.getAttribute("data-archived") !== "true") break;
        el = above;
      }
      headEl = el;
      headTop = el.getBoundingClientRect().top;
    }
    const headId = headEl.getAttribute("data-id");
    // The row as drawn now: a redraw may replace its element, so it is re-found
    // by its message id at each measure, as `restoreScroll` re-finds its anchor.
    const rowId = row.getAttribute("data-id");
    const currentRow = (): Element | null => {
      if (row.parentNode) return row;
      if (!rowId) return null;
      const found = [...visibleList().children].find((one) => one.getAttribute("data-id") === rowId);
      return found ? found as Element : null;
    };
    // Where the anchor stands now, and the element to hold room for it: by case,
    // the row's own top (the fold line stands where the row stood), the next
    // drawn row's top, or the seam — where the rows before and after meet, at
    // the fold/run line standing for the row.
    const measure = (): { el: Element; y: number; target: number } | null => {
      const cur = currentRow();
      if (kind === "above") {
        // The captured head, re-found by id: the standing element must not
        // change identity mid-shrink (the row, then its run's head), or the
        // loop chases two tops at once.
        let standing: Element | null = headEl.parentNode ? headEl : null;
        if (!standing && headId) {
          const found = [...visibleList().children].find((one) => one.getAttribute("data-id") === headId);
          standing = found ? found as Element : null;
        }
        if (!standing && cur) standing = shownRowFor(cur) as Element;
        if (standing && standing.parentNode) {
          const rect = standing.getBoundingClientRect();
          if (rect.bottom > rect.top) return { el: standing, y: rect.top, target: headTop };
        }
        if (prev && prev.parentNode) return { el: prev, y: prev.getBoundingClientRect().bottom, target: prevBottom };
        return null;
      }
      if (kind === "below") {
        // The first row still drawn below the shrink: the next row may itself
        // fold into the run (archived into it), so this is found again at each
        // measure, not held from before the shrink.
        if (cur && cur.parentNode) {
          const kids = [...cur.parentNode.children];
          for (let at = kids.indexOf(cur) + 1; at < kids.length; at += 1) {
            const one = kids[at] as Element;
            if (one.getAttribute("data-read-run") === "member") continue;
            const rect = one.getBoundingClientRect();
            if (rect.bottom > rect.top) return { el: one, y: rect.top, target: belowY };
          }
        }
        if (prev && prev.parentNode) return { el: prev, y: prev.getBoundingClientRect().bottom, target: prevBottom };
        return null;
      }
      const shown = cur ? shownRowFor(cur) : null;
      if (shown && shown.parentNode) {
        const rect = (shown as Element).getBoundingClientRect();
        if (rect.bottom > rect.top) return { el: shown as Element, y: (rect.top + rect.bottom) / 2, target: (head + foot) / 2 };
      }
      if (prev && prev.parentNode && next && next.parentNode) {
        return { el: prev, y: (prev.getBoundingClientRect().bottom + next.getBoundingClientRect().top) / 2, target: (head + foot) / 2 };
      }
      return null;
    };
    const apply = (): number | null => {
      const now = measure();
      if (!now) return null;
      const delta = now.y - now.target;
      if (Math.abs(delta) > 0.5) writeHold(area, now.el, delta);
      return Math.abs(delta);
    };
    // The settled change as the one invariant judges it (`#2091` (a)): the
    // anchor's target and where it stands, the seam against the centre.
    const judge = (): AnchorCheck | null => {
      const now = measure();
      if (!now) return null;
      if (kind === "seam") return { kind, beforeY: now.target, afterY: now.y, seamY: now.y, centreY: now.target };
      return { kind, beforeY: now.target, afterY: now.y };
    };
    return { apply, judge, inputAtStart };
  }

  function preservingShrink(area: HTMLElement, row: HTMLElement, head: number, foot: number, mutate: () => void): void {
    // The reader's own act, as the collapse act's (`#2076`): its hold stands over
    // the keeper pass that follows, so nothing takes the list to its foot — and
    // no next-unread scroll lands — while the shrink settles. That scroll is a
    // separate, reader-intended move made after the settle (donekeys).
    if (deps.currentView() === "discord") openUserHold();
    const session = shrinkSession(area, row, head, foot);
    if (!session) {
      preservingScroll(mutate);
      return;
    }
    const selection = deps.selectionIn ? deps.selectionIn(area) : null;
    mutate();
    session.apply();
    deps.renderJumpNewest();
    if (selection && deps.restoreSelectionIn) deps.restoreSelectionIn(area, selection);
  }

  async function preservingShrinkAsync(area: HTMLElement, row: HTMLElement, head: number, foot: number, mutate: () => Promise<void>): Promise<void> {
    if (deps.currentView() === "discord") openUserHold();
    const session = shrinkSession(area, row, head, foot);
    if (!session) {
      await mutate();
      return;
    }
    const selection = deps.selectionIn ? deps.selectionIn(area) : null;
    // Re-assert the anchor every frame while the act completes: the dress,
    // then the redraw that folds the run once the write answers, then the
    // re-read landing that follows it — each held by the same three cases.
    // The loop ends when the anchor and the list's height have stood still
    // for 6 frames after the act settles (frame-based, never a clock), when
    // the reader wheels or touches, or when another owner writes the place
    // after the act settles (a keyboard scroll, a deliberate move): that
    // write owns the place now. The next-unread move waits for this settle
    // (donekeys, via `shrinkSettling`), so it never fights the loop.
    let settled = false;
    let settledWriteCount = -1;
    let loopWriteCount = 0;
    shrinkActive = true;
    const gen = ++shrinkGen;
    if (typeof requestAnimationFrame === "function") {
      let still = 0;
      let writes = 0;
      let lastHeight = area.scrollHeight;
      const step = (): void => {
        if (gen !== shrinkGen) return;
        if (readerInputAt > session.inputAtStart) { shrinkActive = false; return; }
        if (settled && settledWriteCount >= 0 && ownWriteCount - settledWriteCount > loopWriteCount) {
          shrinkActive = false;
          return;
        }
        const beforeWrites = ownWriteCount;
        const off = session.apply();
        loopWriteCount += ownWriteCount - beforeWrites;
        if (off === null) { shrinkActive = false; return; }
        // A holder that will not hold after 24 corrected frames is owned by
        // another keeper (a landing's, a walk's): fighting it frame after
        // frame would keep the list moving, which is the defect itself.
        writes = off > 0.5 ? writes + 1 : 0;
        if (writes >= 24) { shrinkActive = false; return; }
        const height = area.scrollHeight;
        still = settled && off <= 0.5 && height === lastHeight ? still + 1 : 0;
        lastHeight = height;
        if (still < 6) requestAnimationFrame(step);
        else shrinkActive = false;
      };
      requestAnimationFrame(step);
    } else {
      shrinkActive = false;
    }
    try {
      await mutate();
    } finally {
      settled = true;
      shrinkActDoneGen = gen;
      settledWriteCount = ownWriteCount;
      session.apply();
      loopWriteCount = ownWriteCount - settledWriteCount;
      if (deps.anchorDebug) {
        const judged = session.judge();
        if (judged) deps.anchorDebug({ ...judged, action: "archive-shrink" });
      }
      deps.renderJumpNewest();
      if (selection && deps.restoreSelectionIn) deps.restoreSelectionIn(area, selection);
    }
  }

  /** Center `row` in `area`'s room across `mutate`, the selection kept as in `preservingScroll`. */
  function preservingScrollCentered(area: HTMLElement, row: HTMLElement, head: number, foot: number, mutate: () => void): void {
    const selection = deps.selectionIn ? deps.selectionIn(area) : null;
    mutate();
    if (!row.parentNode) {
      deps.renderJumpNewest();
    } else {
      const rect = row.getBoundingClientRect();
      writeDelta(area, rect.top + (rect.bottom - rect.top) / 2 - (head + foot) / 2);
      deps.renderJumpNewest();
    }
    if (selection && deps.restoreSelectionIn) deps.restoreSelectionIn(area, selection);
  }

  function restoreScroll(mark: ScrollMark, options: { deliberate?: boolean } = {}): boolean {
    const area = el("scroll-area");
    watchInput(area);
    // `#3359` review: a deliberate return takes the scroll over, as a
    // glide does (`noteOwnGlide`). A fling still standing in the shared
    // scroller — the reader flicked a transcript day and chose a label
    // before it settled — queued this restore behind its momentum, so
    // the returning reply and the label's filter both read the day's
    // offset, and the queued delta landed on whatever they had made of
    // it. Ending the gesture here flushes corrections queued through
    // it before anything below is measured, and this write then stands
    // where they can read it. The echo goes too: the place is about to
    // be this owner's, not the fling's.
    if (options.deliberate) { endHand(); echoTop = null; }
    // `#1839`: while the composer holds the view and stood in view as the change began,
    // it outranks both the newest line and the message anchor - putting either back can
    // carry the box being dictated into off screen. `mark.composerTop` is its place then.
    if (keepComposerInView(area, typeof mark.composerTop === "number" ? mark.composerTop : null, userMovedSince(mark) && mark.scrollTop !== undefined ? area.scrollTop - mark.scrollTop : 0)) return true;
    // `#1880`: the reader has scrolled or touched since this mark was taken (a live
    // read landed while they were up the thread) and no composer keep answered for
    // the view: the newest line is not followed, and with no anchor there is
    // nothing to compensate. With an anchor, the write below compensates only the
    // change's own displacement (`#1880b`), never the capture's place.
    if (userMovedSince(mark) && (mark.pinned || !mark.anchor)) {
      deps.renderJumpNewest();
      return true;
    }
    // `#1856`: while Read is following, no restore at all — neither the newest line nor
    // the captured anchor may be put back over the sentence being read.
    if (deps.readFollowing && deps.readFollowing()) return true;
    // `#2076`: a user-caused change never follows the foot, even at the end of the
    // history: the anchor below is held by its top and everything below it moves.
    // Nor does a restore whose capture predates the reader's act (a read sent
    // before a fold, landing after it): following the foot there would undo the
    // anchor the act just made, so it is held like the act's own change.
    const actedSince = mark.actAt !== undefined && holdActAt > mark.actAt;
    // `#2354`, owner 370: growth the reader did not cause in a channel list ("other": a search
    // re-render, server hits, summaries, a walk in the other column) holds the row being read, even
    // at the foot, and the jump offers it, as an arrival under a reader on the newest line already
    // does (`#2230`). A list still at its foot after the change has nothing below to offer: the
    // reader is on the newest line as they were, and no row is measured (`#249`). The call
    // transcript keeps its own following contract (`#431`), as for `#2076`.
    const holdsFoot = mark.cause === "other" && deps.currentView() === "discord";
    if (mark.pinned && holdsFoot && deps.atBottom(area, deps.restSlackPx)) return true;
    if (mark.pinned && !mark.userCaused && !actedSince && !holdsFoot) {
      deps.scrollToNewest();
      return true;
    }
    // A redraw that replaced the anchor's row has taken the held node with it: the row is
    // re-found by its message id in the list as drawn now, and held by the new node. An anchor
    // that has just joined a collapsed run of read messages is held by the run's line, where it
    // went (`#221 read-modes`). `#2507` guard (a): one with no box is never measured (`heldRow`).
    // A mark naming no row standing now leaves the position alone and
    // says so: a caller coming back from another view has a wider place
    // to fall back on (`closeTranscripts`), and an ordinary redraw has
    // nothing better than where the list stands.
    const held = heldRow(mark);
    if (!held) {
      deps.renderJumpNewest();
      return false;
    }
    writeHold(area, held.row, compensatedDelta(area, { ...mark, top: held.top }, held.row.getBoundingClientRect().top));
    // Wherever that put the reader decides the jump, now: up the history it is offered, on the
    // newest line it is not. `#207 scrollback-jump`.
    deps.renderJumpNewest();
    return true;
  }

  /**
   * `pinned` is measured BEFORE the append, because appending is itself what changes the answer.
   * When it is false the scroll position is left exactly alone and the "Newest" chip appears —
   * silently leaving the reader in place would be the other half of the same defect, since they
   * would have no way of knowing something had arrived at all.
   *
   * AND ONLY WHILE THE TRANSCRIPT IS THE LIST ON SCREEN. `pinned` is measured on #scroll-area, which
   * both panes share, so a turn arriving while the reader is over on the channel was asking "is the
   * reader at the bottom of the CHANNEL?" and following the answer: it scrolled the channel and put
   * the channel's chip away, and it never raised the transcript's. A call goes on talking while you
   * read a backlog, so that is the ordinary case, not a corner — and its cost was silence. The turn
   * belongs to a list nobody is looking at, so the only right act is to raise that list's chip.
   */
  function followIfPinned(pinned: boolean, turns = 0, view = "voice"): void {
    // `#2076`: while a user-caused change is settling, an arrival never undoes the
    // touched row's anchor: it is counted on the jump chip like any arrival the
    // reader is not following, with no retroactive follow when the hold clears —
    // only a later arrival whose own capture finds the reader at the foot sticks.
    if (pinned && deps.currentView() === view && !(view === "discord" && userChangeActive())) {
      deps.scrollToNewest();
      return;
    }
    // Named explicitly: `line()` and `seam()` append to the transcript, so they leave `view` as the
    // transcript's. Letting it default to `currentView` would raise a chip over the channel list. The
    // send card (`#269 approval-card-inline`) is the one caller that names a view: it is the next
    // message of whichever list is on screen. `turns` is how many new turns this was, for the count
    // the jump shows: a turn growing as it is spoken, a seam or the card is a change below and not
    // another message. `#207 scrollback-jump`.
    deps.setJumpNewest(true, view, turns);
  }

  function rowsOnScreen(rows: readonly Element[]): Element[] {
    if (rows.length === 0) return [];
    const area = el("scroll-area");
    const box = area.getBoundingClientRect();
    let head = box.top;
    let foot = box.bottom;
    if (typeof window !== "undefined") {
      const shown = calibratedBand(window);
      if (shown.height > 0) { head = Math.max(head, shown.top); foot = Math.min(foot, shown.bottom); }
    }
    if (foot <= head) return [];
    // `#1913`: the rows handed in stand displayed (the caller leaves out hidden ones, whose
    // boxes are all zero), in list order, so their bottoms do not decrease: a binary search
    // finds the first row reaching into the band, and only the rows on screen around it are
    // measured — noting the screen for a keystroke never measures a long history.
    let lo = 0;
    let hi = rows.length;
    while (lo < hi) {
      const mid = (lo + hi) >> 1;
      if ((rows[mid] as Element).getBoundingClientRect().bottom > head) hi = mid;
      else lo = mid + 1;
    }
    const onScreen: Element[] = [];
    for (let at = lo; at < rows.length; at += 1) {
      const rect = (rows[at] as Element).getBoundingClientRect();
      // Past the foot, nothing further down can come back onto the screen.
      if (rect.top >= foot && rect.bottom > rect.top) break;
      if (rect.bottom > rect.top && rect.bottom > head && rect.top < foot) onScreen.push(rows[at] as Element);
    }
    return onScreen;
  }

  return { visibleList, shownChannelList, scrollAnchor, preservingScroll, preservingScrollAt, preservingCollapse, preservingShrink, preservingShrinkAsync, shrinkSettling: () => shrinkActive, shrinkActSettled: () => shrinkActDoneGen === shrinkGen, holdingRows, toFoot, nudge, toPosition, wheelBy, glideTo, intoView, holdingReader, captureScroll, restoreScroll, followIfPinned, rowsOnScreen, userMovedSince, userMovedSinceIn, inputStamp: () => userInputAt, userChangeActive, beginUserChange: openUserHold, footRoom, holdsRoom, holdRowAt, clearTapRooms, clearRoomsIn, headRoom,
    heldComposerTop: composerBefore, keepComposer: (area: HTMLElement, beforeTop: number) => keepComposerInView(area, beforeTop) };
}
