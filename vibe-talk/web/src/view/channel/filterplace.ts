// A filter changed: the reader's message stays where it is on the screen (`#243
// filter-keeps-selection`, `#239 single-selection`, `#212 link-filter`, `#221 read-modes`,
// `#262 search-load-older`, `#727 vt-selection-quick-reply`; `#624 voice-page-modularity`,
// moved from the legacy script into view/channel for the plan's step 17): one rule, applied
// by one helper, for every change of what the list shows. The anchor before the change, its
// row put back after it, the hold while the reader has not acted, and the walk back to an
// anchor older than everything loaded. The columns, the panes and the list are handed in;
// the words are the page's.

import { createFilterChanges } from "./filterchanges.ts";
import type { FilterChanges } from "./filterchanges.ts";
import { idsOf, isMessageRow, isPlacedHit, standingRow } from "./rows.ts";
import { nodeWithin, visibleBand } from "../dom/index.ts";
import { timeOf } from "../../core/channels/index.ts";

/** The message the last filter change kept in place (`freshFilterState`). */
export interface FilterState {
  hold: FilterHold | null;
}

/** A fresh record of a column's filters' hold (`freshFilterState`). */
export function freshFilterState(): FilterState {
  return { hold: null };
}

/** The hold of the last filter change (`filterState().hold`). */
export interface FilterHold {
  key: string;
  row: HTMLElement | null;
  ids: string[] | null;
  offset: number;
  at: number;
  origin: FilterAnchor;
  mark: string | null;
}

/** Where the reader was before a filter change (`filterAnchor`). */
export interface FilterAnchor {
  /** The scroll owner's mark at the anchor's capture (`#1894`): a placement
   * that would nudge the list asks whether the reader moved since it. */
  placeMark?: unknown;
  newest: boolean;
  row: HTMLElement | null;
  ids: string[];
  selected: string | null;
  drawn: boolean;
  focused: boolean;
  time: number;
  offset: number;
  alternate: FilterAnchor | null;
  /** `#2260`: taken from a reader at the head of the list with search words typed (`atSearchHead`):
   * where the change hides the row they read, they keep the list's head, not a place for the nearest
   * row that the list as it now stands may not be able to hold. */
  head?: boolean;
  /** `#2423`: the search result the reader was looking at when the search's words cleared
   * (`foundAnchor`); it keeps its top, and the search's entry place is not put back over it. */
  found?: boolean;
  /** `#2423`: the row the search's entry landing took the reader to (`holdFilterRow`), carried by the
   * holds that keep it: the reader landed on a result, so clearing the search keeps what they found. */
  landed?: boolean;
}

/** A pane's selection mark, as the filter place reads it. */
export interface FilterMark {
  id: string;
  drawn?: boolean;
}

/** A column's pane, as the filter place reads it. */
export interface FilterPane {
  marks: Map<string, { id: string; card: boolean; drawn: boolean; index: number }>;
  context(): string;
  head(): number;
  foot(): number;
  head(): number;
  foot(): number;
}

/** What the filter-kept place is handed by the page. */
export interface FilterPlaceDependencies {
  el(id: string): HTMLElement;
  activeFilter(): FilterState;
  activeColumn(): unknown;
  columnSide(): boolean;
  /** `#2262`: whether the channel list's own search is open with words in it. Optional for doubles. */
  searchWordsTyped?(): boolean;
  mainColumn(): unknown;
  sideColumn(): unknown;
  inColumn<T>(column: unknown, act: () => T): T;
  eachColumn(act: () => void): void;
  screen(): string;
  view(): string;
  renderOlderControl(): void;
  dismissStatus(): void;
  filterPlace(): string;
  pinsView(): { only: boolean };
  visibleList(): HTMLElement;
  listEmptied(): boolean;
  atBottom(area: HTMLElement, slack?: number): boolean;
  /** How far above the foot rest still counts as following it (`FOLLOW_REST_PX`). */
  restSlackPx: number;
  quickReplyHolds(area: HTMLElement): boolean;
  endSearchWalks(): void;
  scrollToNewest(): void;
  /** Move the list by a measured delta, or put it at a measured position, through the scroll owner (`#1251 scroll-single-owner`). */
  nudge(area: HTMLElement, delta: number): void;
  toPosition(area: HTMLElement, top: number): void;
  /**
   * `#2285`: hold a tapped row's top through the scroll owner, with the room the list lacks added
   * where it cannot scroll that far (`holdRowAt`), and take that room away before a placement
   * (`clearTapRooms`). Optional for doubles: without them a tap places by `nudge`, clamped.
   */
  holdRowAt?(area: HTMLElement, row: HTMLElement, delta: number): void;
  clearTapRooms?(): number;
  /** The scroll owner's reader-input stamp, and whether the reader moved since one (`#1894`, guard from `#1880`). Optional for doubles. */
  inputStamp?(): number;
  userMovedSince?(mark: unknown): boolean;
  renderJumpNewest(): void;
  guardQuietly<A extends unknown[]>(fn: (...args: A) => unknown): (...args: A) => unknown;
  /** `float: false` (`#2442` R5): announced in the polite live region, floated over no row. */
  setStatus(text: string, options?: { readonly float?: boolean }): void;
  sidePane(): FilterPane;
  channelPane(): FilterPane;
  markOf(pane: FilterPane): FilterMark | null;
  markedRow(pane: FilterPane, mark: FilterMark | null): HTMLElement | null;
  rowInView(pane: FilterPane, row: HTMLElement): boolean;
  takeRow(pane: FilterPane, row: HTMLElement, focus: boolean): void;
  rowOf(pane: FilterPane, row: HTMLElement): HTMLElement | null;
  paneRows(pane: FilterPane): HTMLElement[];
  releaseRow(pane: FilterPane, row?: HTMLElement): void;
  rowTimeTabStop(row: HTMLElement, on: boolean): void;
  drawSelection(): void;
  hidingRead(): boolean;
  threading(): boolean;
  timelineRows(): { messages: readonly { id: unknown; timestamp?: unknown }[] };
  olderPages(): { moreAbove: boolean; cursor: unknown };
  loadOlder(): Promise<void> | null;
  walkCursorOwed(): boolean;
  channelContextKey(): string;
  scrollAnchor(area: HTMLElement): HTMLElement | null;
  listPlaceTop(area: Element): number;
  floatingClearance(area: Element): number;
  messageTop(row: HTMLElement, id: string | null): number;
  rowMessages(row: HTMLElement): readonly { timestamp?: unknown }[];
  clearEntryLanding(): void;
  sideShowing(): boolean;
  /**
   * `#2426` R4: whether a search closing with `row` (a server search card) as the found message keeps
   * it, folded into the list as an island. Optional for doubles: absent, no card is kept.
   */
  keepsFoundCard?(row: HTMLElement): boolean;
  /**
   * `#2557 filter-walk-past-far-cards`: whether a far search card stands in the list on screen.
   * Optional for doubles: absent, the list itself is looked at for a placed hit.
   */
  farCardsStanding?(): boolean;
  captureCredential?(): () => boolean;
}

/** The filter-kept place, as the page calls it. */
export interface FilterPlace {
  readonly filterChanges: FilterChanges;
  filterKey(): string;
  filterState(): FilterState;
  endFilterWalk(): void;
  anchorAt(row: HTMLElement, selection?: FilterMark | null): FilterAnchor;
  /**
   * `#2426` R4: the row the change under way holds as the message the reader found (`#2423`), as it was
   * measured before the change; null outside such a change or where none was measured (never measured
   * again in the middle of a change: review 2c99 item 5).
   */
  foundRow(): HTMLElement | null;
  anchorHolder(anchor: FilterAnchor): HTMLElement | null;
  anchorRow(anchor: FilterAnchor): HTMLElement | null;
  nearestShownRow(anchor: FilterAnchor): HTMLElement | null;
  currentFilterHold(): { hold: FilterHold; row: HTMLElement | null } | null;
  heldFilterRow(): HTMLElement | null;
  readerActed(): void;
  followsNewest(area: HTMLElement): boolean;
  keepFilterHold(): boolean;
  filterAnchor(): FilterAnchor | null;
  keepingFilterPlace<T>(change: () => T, tapped?: HTMLElement | null, clearing?: boolean): T;
  placeFilterAnchor(anchor: FilterAnchor | null, wasEmptied?: boolean, walked?: boolean, room?: boolean): void;
  settlePendingFilterPlace(): void;
  /** `#2346`: hold `row` where it stands now, as a filter change holds the row it kept. */
  holdFilterRow(row: HTMLElement): void;
  holdFastPassRow(kept: HTMLElement, read: HTMLElement, readTop: number): void;
}

/** Make the filter-kept place from the page's columns, panes and list. */
export function createFilterPlace(deps: FilterPlaceDependencies): FilterPlace {
  const filterChanges = createFilterChanges();

  /** The column being worked on's record of its filters' hold (`freshFilterState`). */
  function filterState(): FilterState {
    return deps.activeFilter();
  }


  /** How many older pages a filter change reads, at most, to find the message it is keeping. */
  const FILTER_WALK_PAGES = 10;

  /** What the status line says while a walk back is under way: put away with the walk when it ends early. */
  const FILTER_WALK_STATUS = "Loading earlier messages…";

  /**
   * `#2442` R5 (liaison 1156): the substitute sentence last said (`filterHiddenSentence`), with the
   * selected message it is about and the column it was said in, while it may still stand on the status
   * line. It is true only while that message is hidden (`dropStaleSubstitute`).
   */
  let substituteSaid: { text: string; selected: string; column: unknown } | null = null;

  /**
   * `#3469`: which takeover a filter change belongs to, moved whenever
   * something ends its walk from outside — another change, a jump, the
   * reader's own act, and the credential forget, which ends the walk here
   * even where none is under way. A change that reads places its anchor
   * again when the read lands, and that continuation carried no generation
   * at all: a plain channel's read-mode change slow enough for a recovery
   * to repopulate the cursor started a fresh walk for the old anchor. Only
   * the asynchronous place asks it, so local filtering under a refused
   * token keeps working exactly as it did.
   */
  let filterPlaceGeneration = 0;

  /**
   * End the walk back for a filter change, where it is: another change, a jump, a view or channel, or the
   * reader's own act has taken over. Its line on the status strip goes with it, unless something has
   * said something else there since.
   */
  function endFilterWalk(own = false): void {
    if (!own) filterPlaceGeneration += 1;
    if (!filterChanges.endWalk()) return;
    deps.inColumn(deps.mainColumn(), deps.renderOlderControl);
    if (!deps.el("status-line").hidden && deps.el("status").textContent === FILTER_WALK_STATUS) deps.dismissStatus();
  }

  /**
   * `#2442` R5 (liaison 1156: "announce, don't float; and it shouldn't survive the clear at all"): the
   * substitute sentence says the selected message is hidden and the nearest one stands in its place. A
   * change that shows that message again (the search cleared by Escape, the X, the magnifier or the
   * field emptied; a filter turned off) makes it false, and it goes, as `endFilterWalk` takes its own
   * line away; anything said on the line since stands.
   */
  function dropStaleSubstitute(): void {
    const said = substituteSaid;
    if (said === null) return;
    if (deps.el("status-line").hidden || deps.el("status").textContent !== said.text) {
      substituteSaid = null;
      return;
    }
    const gone = said.column === deps.sideColumn() && !deps.sideShowing();
    if (!gone && !deps.inColumn(said.column, () => anchorRow({ row: null, ids: [said.selected] } as unknown as FilterAnchor) !== null)) return;
    substituteSaid = null;
    deps.dismissStatus();
  }

  /** Which list a filter's place is in: the view on screen, and whether the Pinned list stands in for it. */
  const filterKey = () => JSON.stringify([deps.filterPlace(), deps.pinsView().only]);

  /** The anchor `row` makes, the selection's details given in `selection` when it is the selected row. */
  function anchorAt(row: HTMLElement, selection: FilterMark | null = null): FilterAnchor {
    const messages = deps.rowMessages(row);
    const ids = idsOf(row);
    const kept = selection ? [selection.id, ...ids.filter((id) => id !== selection.id)] : ids;
    return {
      placeMark: deps.inputStamp ? { inputAt: deps.inputStamp() } : undefined,
      newest: false,
      row,
      ids: kept,
      selected: selection ? selection.id : null,
      drawn: Boolean(selection && selection.drawn),
      focused: Boolean(selection && nodeWithin(row, document.activeElement)),
      time: messages.length ? timeOf(messages[0], "timestamp") : NaN,
      // Of the message itself, which is the row's top but in a combined row (`messageTop`).
      // From the list's place, not its top edge, which the search moves (`listPlaceTop`).
      offset: deps.messageTop(row, kept.length ? (kept[0] as string) : null) - deps.listPlaceTop(deps.el("scroll-area")),
      alternate: null,
    };
  }

  /** `#2285`: the row of the list on screen that holds `row` (itself, or the card it stands in), else null. */
  function listChildHolding(row: HTMLElement): HTMLElement | null {
    const list = deps.visibleList();
    let at: HTMLElement | null = row;
    while (at && at.parentNode !== list) at = at.parentElement;
    return at && isMessageRow(at) ? standingRow(at) as HTMLElement | null : null;
  }

  /**
   * The row holding the anchor's message in the list on screen, shown or not: the same element when
   * the list kept it, else the row holding its selected message, else any of its messages.
   */
  function anchorHolder(anchor: FilterAnchor): HTMLElement | null {
    const list = deps.visibleList();
    if (anchor.row && anchor.row.parentNode === list) return anchor.row;
    const rows = [...list.children] as HTMLElement[];
    for (const id of anchor.ids) {
      const found = rows.find((row) => idsOf(row).includes(id));
      if (found) return found;
    }
    return null;
  }

  /** The row on screen standing for the anchor's message, or null when the list does not show it. */
  const anchorRow = (anchor: FilterAnchor): HTMLElement | null => standingRow(anchorHolder(anchor)) as HTMLElement | null;

  /**
   * The message shown nearest the anchor's, for an anchor the new filter hides: in the list's own order
   * when the list holds its row — the next one shown first, then the one before, then one further each
   * way — and else by time, the later first when two are as near.
   */
  function nearestShownRow(anchor: FilterAnchor): HTMLElement | null {
    const rows = ([...deps.visibleList().children] as HTMLElement[]).filter(isMessageRow);
    const holder = anchorHolder(anchor);
    const at = holder ? rows.indexOf(holder) : -1;
    if (at >= 0) {
      for (let step = 1; step < rows.length; step += 1) {
        for (const index of [at + step, at - step]) {
          const shown = index >= 0 && index < rows.length ? standingRow(rows[index] as HTMLElement) as HTMLElement | null : null;
          if (shown) return shown;
        }
      }
      return null;
    }
    if (!Number.isFinite(anchor.time)) return null;
    let best: HTMLElement | null = null;
    let bestGap = Infinity;
    let bestLater = false;
    for (const row of rows) {
      const shown = standingRow(row) as HTMLElement | null;
      const times = deps.rowMessages(row).map((message) => timeOf(message, "timestamp")).filter(Number.isFinite);
      if (!shown || times.length === 0) continue;
      const first = Math.min(...times);
      const last = Math.max(...times);
      const gap = anchor.time < first ? first - anchor.time : anchor.time > last ? anchor.time - last : 0;
      const later = first >= anchor.time;
      if (gap < bestGap || (gap === bestGap && later && !bestLater)) {
        best = shown;
        bestGap = gap;
        bestLater = later;
      }
    }
    return best;
  }

  /**
   * The hold of the last filter change, while it still holds — the same list on the main screen, and
   * the reader not moved: the list where the change left it, or the kept row where the change put it —
   * as `{ hold, row }`, `row` null for a list the filters emptied, or one its message has gone from.
   * Null, and the hold forgotten, once the reader has moved.
   */
  function currentFilterHold(): { hold: FilterHold; row: HTMLElement | null } | null {
    const hold = filterState().hold;
    if (hold === null) return null;
    if (deps.screen() !== "main" || hold.key !== filterKey()) {
      filterState().hold = null;
      return null;
    }
    if (hold.ids === null) return deps.listEmptied() ? { hold, row: null } : null;
    const area = deps.el("scroll-area");
    const row = anchorRow({ row: hold.row, ids: hold.ids } as FilterAnchor);
    const unmoved = Math.abs(area.scrollTop - hold.at) <= 1 || (row !== null &&
      Math.abs(row.getBoundingClientRect().top - deps.listPlaceTop(area) - hold.offset) <= 1);
    if (!unmoved) {
      filterState().hold = null;
      return null;
    }
    // `row` null: its message has gone from the list — a read of what Hide read leaves — under a reader
    // who has not moved, and the anchor that change was asked to keep is placed again (`keepFilterHold`).
    return { hold, row };
  }

  /** The row a filter change is holding in place now, or null. What the place-keeping below asks first. */
  function heldFilterRow(): HTMLElement | null {
    const held = currentFilterHold();
    return held ? held.row : null;
  }

  /**
   * The reader did something in the list of the column being worked on: pressed in it, chose another
   * message, opened or closed one, pressed a key that acts on the messages. The message the last filter
   * change held is let go, and the place-keeping measures from wherever the reader is now — their own act
   * on a message from that message, as it would have been with no filter change before it — and a walk
   * back still under way for that change ends where it is.
   *
   * From review: a hold that lasted until the reader scrolled was still every `preservingScroll`'s
   * anchor after they had moved on, so folding a message just above the kept one, fully on screen, put
   * the first 140px of the message folded above the screen. The reader's own act is the end of what a
   * filter change put in place.
   */
  function readerActed(): void {
    filterState().hold = null;
    if (!deps.columnSide()) endFilterWalk();
  }

  /**
   * Whether the reader on the list's newest line is following it: not while a filter change holds a
   * message in place, which nothing but the reader moves. Every "follow the newest line" asks this.
   */
  function followsNewest(area: HTMLElement): boolean {
    // `#727 vt-selection-quick-reply`. Never a list held still for a quick reply.
    if (deps.quickReplyHolds(area)) return false;
    // Rest, not the slack (`#1209`'s near-foot case, owner reply 298): a reader parked above
    // the list's own end room is reading, and an arrival offers them the jump instead of
    // taking them to the foot.
    return deps.atBottom(area, deps.restSlackPx) && heldFilterRow() === null;
  }

  /**
   * Put the held row back where the filter change put it, after something below or above it changed —
   * or, when its message has gone from the list, put the anchor that change was asked to keep in its
   * place again, as the change would have. False, moving nothing, when nothing is held.
   */
  function keepFilterHold(): boolean {
    const held = currentFilterHold();
    if (held === null || held.hold.ids === null) return false;
    if (held.row === null) {
      placeFilterAnchor(held.hold.origin, false, true);
      return filterState().hold !== null;
    }
    const row = held.row;
    const area = deps.el("scroll-area");
    const delta = row.getBoundingClientRect().top - deps.listPlaceTop(area) - held.hold.offset;
    // `#2463 search-typing-foot-jump` (owner 370, ui-rules R12): where the place the row is held
    // at cannot be scrolled to — the reader stands at the foot and the change grew the list above
    // the row (the settled search pass's seam room, 36 px a standing row) — a bare nudge is
    // clamped by the browser to the foot and the row falls by the part that could not land
    // (87 px in the gate traces), the same clamp `placeFilterAnchor` already holds against
    // (`#2346`). Hold the row with the room the list lacks instead; a place the list can scroll
    // to is nudged as before.
    if (deps.holdRowAt && outOfReach(area, delta)) deps.holdRowAt(area, row, delta);
    else deps.nudge(area, delta);
    filterState().hold = { ...held.hold, row, ids: idsOf(row).length ? idsOf(row) : held.hold.ids, at: area.scrollTop };
    return true;
  }

  /**
   * `#2262` (owner 370): a reader at the very top of a list that fits on the screen is at its head as
   * much as at its newest line. With words in the channel list's own search, a change there keeps the
   * head row where it stands, as it does at the top of a longer list: following the newest line would
   * take the reader down by what the search adds at the foot (its server line) less what it adds at the
   * head (the chip panel's room), moving the row they read.
   */
  /**
   * `#2346` (owner 370): hold `row` where it stands now, as a filter change holds the row it kept. The
   * search's entry landing at the newest hits holds the row it landed on, so neither a later restore
   * nor the chips' keeper follows the foot from it as the search's own line and chips change height.
   */
  function holdFilterRow(row: HTMLElement): void {
    const area = deps.el("scroll-area");
    const pane = deps.view() === "discord" ? (deps.columnSide() ? deps.sidePane() : deps.channelPane()) : null;
    const mark = pane ? deps.markOf(pane) : null;
    filterState().hold = {
      key: filterKey(), row, ids: idsOf(row), at: area.scrollTop, origin: { ...anchorAt(row), landed: true },
      offset: row.getBoundingClientRect().top - deps.listPlaceTop(area), mark: mark ? mark.id : null,
    };
  }

  /**
   * `#2424` (owner 370): the search's fast pass (`#1913`, `#2257`) kept `kept` where `read` stood at
   * `readTop` as the key came. Hold it as a filter change holds its row, so the settled pass after the
   * typing keeps it; the hold's origin stays the place read before the search (the earlier hold's
   * while the reader has not moved, else `read` where it stood), as typing a search and closing it
   * gives back.
   */
  function holdFastPassRow(kept: HTMLElement, read: HTMLElement, readTop: number): void {
    const area = deps.el("scroll-area");
    const prior = currentFilterHold();
    const pane = deps.view() === "discord" ? (deps.columnSide() ? deps.sidePane() : deps.channelPane()) : null;
    const mark = pane ? deps.markOf(pane) : null;
    const origin = prior ? prior.hold.origin : { ...anchorAt(read), offset: readTop - deps.listPlaceTop(area) };
    filterState().hold = {
      key: filterKey(), row: kept, ids: idsOf(kept), at: area.scrollTop, origin,
      offset: kept.getBoundingClientRect().top - deps.listPlaceTop(area), mark: mark ? mark.id : null,
    };
  }

  /** `#2346`: whether the search has words in it now (a filter change of the search's own). */
  function searchWordsIn(): boolean {
    return Boolean(deps.searchWordsTyped && deps.searchWordsTyped());
  }

  /** `#2346`: whether moving `area` by `delta` asks for a place past either end the list can scroll to. */
  function outOfReach(area: HTMLElement, delta: number): boolean {
    const wanted = area.scrollTop + delta;
    return wanted < -0.5 || wanted > area.scrollHeight - (area.clientHeight || 0) + 0.5;
  }

  function atSearchHead(area: HTMLElement): boolean {
    return !deps.columnSide() && area.scrollTop <= 0 && Boolean(deps.searchWordsTyped && deps.searchWordsTyped());
  }

  /** Measure the anchor of a filter change in the column being worked on, or null with no list on screen. */
  function filterAnchor(): FilterAnchor | null {
    if (deps.screen() !== "main") return null;
    const area = deps.el("scroll-area");
    const pane = deps.view() === "discord" ? (deps.columnSide() ? deps.sidePane() : deps.channelPane()) : null;
    const mark = pane ? deps.markOf(pane) : null;
    const chosen = pane ? deps.markedRow(pane, mark) : null;
    const showing = Boolean(pane && mark && chosen && deps.rowInView(pane, chosen));
    const held = currentFilterHold();
    // The anchor the last change was asked to keep, while the reader has neither moved nor chosen
    // another message since: a filter turned on and off again is a round trip. Focused only where the
    // focus is now.
    if (held && (!showing || held.hold.mark === (mark ? mark.id : null))) {
      const origin = held.hold.origin;
      const asked = { ...origin, focused: Boolean(origin.selected !== null && held.row &&
        nodeWithin(held.row, document.activeElement)) };
      return held.row === null ? asked : { ...asked, alternate: anchorAt(held.row) };
    }
    if (showing && pane && mark && chosen) return anchorAt(chosen, mark);
    const atHead = atSearchHead(area);
    if (deps.atBottom(area) && !atHead) {
      return { placeMark: deps.inputStamp ? { inputAt: deps.inputStamp() } : undefined,
        newest: true, row: null, ids: [], selected: null, drawn: false, focused: false, time: NaN, offset: 0,
        alternate: null };
    }
    const head = pane ? pane.head() : deps.floatingClearance(area);
    const foot = pane ? pane.foot() : area.getBoundingClientRect().top + (area.clientHeight || 0);
    const first = [...deps.visibleList().children].find((row) => {
      if (!isMessageRow(row) || standingRow(row) !== row) return false;
      const box = row.getBoundingClientRect();
      return box.bottom > head && box.top < foot;
    });
    if (!first) return null;
    const anchor = anchorAt(first as HTMLElement);
    return atHead ? { ...anchor, head: true } : anchor;
  }

  /**
   * `#2423` (owner 2026-11-27, rule 370; scoped by the liaison): the message the reader found among a
   * search's results, measured while its words still choose the rows. Found only where the reader
   * highlighted a result (the selection, lit by a desk's pointer or chosen by a tap or the keys, on a
   * shown row), or landed on the results: the search's entry landing took them there, or they moved in
   * the results themselves since the search last placed them. That message is the selected one, else
   * the shown row nearest the middle of the screen (the one the eye is on). Null where they did neither
   * (typed and closed where they were: the search's hold puts back the place they read before it, as
   * `#243`/`#1968` have it), with no list on screen, or with no row shown.
   */
  function foundAnchor(): FilterAnchor | null {
    // The channel list's own: the right column (cards, a thread) keeps its own place through the close
    // as before. With two columns up too (`#2445`): the right column's foot no longer takes the left
    // column's chips room, which a found row held on the left grew under its thread.
    if (deps.screen() !== "main" || deps.columnSide()) return null;
    const area = deps.el("scroll-area");
    const pane = deps.view() === "discord" ? (deps.columnSide() ? deps.sidePane() : deps.channelPane()) : null;
    const mark = pane ? deps.markOf(pane) : null;
    const chosen = pane ? deps.markedRow(pane, mark) : null;
    if (pane && mark && chosen && deps.rowInView(pane, chosen)) return { ...anchorAt(chosen, mark), found: true };
    const held = currentFilterHold();
    // `#2426` R4: an emptied list's hold (every loaded row hidden, `#212`) is where that list opens,
    // and it stands while the list stays emptied however the reader scrolls. Once they have scrolled
    // from it among the server's cards below, the card they read is the message they found, where the
    // clear keeps that card (folded as an island); any other found row keeps today's close. Scrolled by
    // the reader's own hand (review 2c99 item 10): the scroll owner's input since the hold was taken.
    const origin = held !== null ? held.hold.origin : null;
    const readerScrolled = !origin || origin.placeMark === undefined || !deps.userMovedSince || deps.userMovedSince(origin.placeMark);
    const leftEmptied = held !== null && held.hold.ids === null && Math.abs(area.scrollTop - held.hold.at) > 1 && readerScrolled;
    if (held !== null && !held.hold.origin.landed && !leftEmptied) return null;
    const head = pane ? pane.head() : deps.floatingClearance(area);
    let foot = pane ? pane.foot() : area.getBoundingClientRect().top + (area.clientHeight || 0);
    // The screen the reader sees: above an open keyboard, and above the dock bar where it stands
    // over the list's foot (as the scroll owner's visible band has it).
    if (typeof window !== "undefined") { const shown = visibleBand(window); if (shown.height > 0) foot = Math.min(foot, shown.bottom); }
    try {
      const dock = deps.el("dock").getBoundingClientRect().top;
      if (dock > head && dock < foot) foot = dock;
    } catch {
      // No dock bar: the list's own foot.
    }
    const middle = (head + foot) / 2;
    let best: HTMLElement | null = null;
    let bestGap = Infinity;
    for (const row of deps.visibleList().children) {
      if (!isMessageRow(row) || standingRow(row) !== row) continue;
      const box = row.getBoundingClientRect();
      if (box.bottom <= head || box.top >= foot) continue;
      // The middle of the part on screen, so a long message cut by an edge counts where it shows.
      const gap = Math.abs((Math.max(box.top, head) + Math.min(box.bottom, foot)) / 2 - middle);
      if (gap < bestGap) {
        best = row as HTMLElement;
        bestGap = gap;
      }
    }
    if (leftEmptied && !(best && deps.keepsFoundCard && deps.keepsFoundCard(best))) return null;
    return best ? { ...anchorAt(best), found: true } : null;
  }

  /** `#2423`: whether the list's rows were last chosen with search words in the field (`keepingFilterPlace`). */
  let searchWordsShown = false;

  /** `#2426` R4: the found message measured by the change under way (`keepingFilterPlace`), or null. */
  let measuredFound: FilterAnchor | null = null;

  /**
   * Run `change`, a change of what the list shows, keeping the reader's message where it is on the
   * screen in every column showing messages. A `change` that returns a promise — a read — is waited
   * for, and the reader placed when it lands. Returns what `change` returns. A change whose
   * credential went doesn't run at all (`#3469`), nested inside another change included.
   *
   * `tapped` (`#2285`, owner thread 168 and rule 370): the row whose label chip the reader tapped.
   * It is the anchor in the column showing it, whatever the reader had selected or scrolled to,
   * and it keeps its top exactly: where the list the change leaves cannot scroll that far (it fits
   * the screen, or the row is near an end), the scroll owner adds the room it lacks instead of
   * letting the browser's clamp move the row.
   *
   * @template T
   * @param {() => T} change
   * @returns {T}
   */
  function keepingFilterPlace<T>(change: () => T, tapped: HTMLElement | null = null, clearing = false): T {
    const stands = deps.captureCredential?.() ?? (() => true);
    // Asked before the change, and before the nested shortcut, so
    // that path stands down too (`#3469`). The capture itself may be
    // what noticed the swap and ran the forget; running the change
    // anyway put an `applySearch`, a read-mode redraw or a pin
    // refilter over the clear, and its own fresh captures validated
    // the replacement. The cast is because the signature promises
    // `T`, and it's honest in practice: the only caller that reads
    // the value is `setReadMode`, where a falsy answer already means
    // no read went out, and the rest discard it. A `T | undefined`
    // signature would ripple through the dependency types in
    // `pins.ts` and `rowlinks.ts` for no behavioral gain.
    if (!stands()) return undefined as T;
    if (filterChanges.changing()) return change();
    /** @type {Array<[ColumnFields, FilterAnchor | null, boolean, boolean, FilterAnchor | null]>} */
    const kept: Array<[unknown, FilterAnchor | null, boolean, boolean, FilterAnchor | null]> = [];
    // `#2423`: rows a search's words chose, which this change clears (the bar closing says so in
    // `clearing`; the field emptied has no words left in it already): the message found among them is
    // measured too, before the rows they hid come back around it. A change that keeps the words reads
    // no more of the layout than before.
    const wordsBefore = searchWordsShown;
    const measureFound = wordsBefore && (clearing || !searchWordsIn());
    deps.eachColumn(() => {
      const standing = tapped ? listChildHolding(tapped) : null;
      const found = !standing && measureFound ? foundAnchor() : null;
      kept.push([deps.activeColumn(), standing ? anchorAt(standing) : filterAnchor(), deps.listEmptied(), standing !== null, found]);
      // A landing a thread's entry made, or still owes, is spent: the reader has acted since. `#221`.
      deps.clearEntryLanding();
    });
    // A walk back for an earlier change is over: this one decides where the reader goes.
    endFilterWalk();
    // `#2426` R4: the found message as measured before the change, for a change that asks which row it
    // is (`foundRow`: a far search card folded into the list so this very hold keeps it).
    const foundBefore = kept.map((one) => one[4]).find((one) => one !== null && one.row !== null) || null;
    measuredFound = foundBefore;
    let result: T;
    try {
      result = filterChanges.whileChanging(change);
    } finally {
      measuredFound = null;
    }
    // `#2423` (owner 2026-11-27, rule 370): the search's words cleared — Escape, the X, the
    // magnifier, the field emptied. The message the reader found keeps its top exactly, as a tapped
    // row does (with the room the list lacks where it cannot scroll that far), not the place the
    // search's last hold would take them back to, nor the newest line they stood at in the results.
    searchWordsShown = searchWordsIn();
    const cleared = wordsBefore && !searchWordsShown;
    // `#2285`: the rooms an earlier tap held (above the rows, the floor under them) go before this
    // change places anyone; the anchors were measured on screen, so the placement below puts each
    // back where it stood.
    if (deps.clearTapRooms) deps.clearTapRooms();
    const place = (landed = false): void => {
      if (!stands()) return;
      for (const [column, measured, wasEmptied, tappedRoom, found] of kept) {
        if (column === deps.sideColumn() && !deps.sideShowing()) continue;
        const anchor = cleared && found ? found : measured;
        const room = tappedRoom || (found !== null && anchor === found);
        deps.inColumn(column, () => {
          // Once a read has landed, only for a reader still where the change put them.
          if (!landed || currentFilterHold() !== null) placeFilterAnchor(anchor, wasEmptied, false, room);
        });
      }
      // `#2442` R5: whatever the anchors were, a change that showed the selected message again ends the
      // sentence saying it is hidden.
      dropStaleSubstitute();
    };
    // At once, on the rows on screen; and for a change that reads, again on the rows the read drew.
    place();
    if (result && typeof (result as { then?: unknown }).then === "function") {
      // `#3469`: taken after the change and its first place, so a landing
      // the change itself made doesn't stand its own continuation down.
      // Anything that takes over while the read is out — the forget above
      // all, whose recovery can repopulate the cursor before this read
      // settles — moves the generation, and the old anchor is then neither
      // placed nor walked back to.
      const generation = filterPlaceGeneration;
      return (result as unknown as Promise<unknown>).then((value) => {
        if (generation === filterPlaceGeneration && stands()) place(true);
        return value;
      }) as T;
    }
    return result;
  }

  /**
   * Put the reader back on `anchor` in the column being worked on, after a filter change. `wasEmptied`
   * is whether the filters had emptied the list before it; `walked` that older pages were read for the
   * anchor already, and none is read again.
   *
   * `#212 link-filter`, from review, still holds where nothing is left: an EMPTIED list is taken to its
   * head, where the sentence saying why is. Its rows are gone but the list is not short — the channel's
   * composer stays below every list — and a reader left anywhere else had that sentence under the bar
   * or the kinds of link it names, or above the screen. The anchor is kept for the change that fills it
   * again. A list filled again with no anchor to go back to opens at its newest line, as a list does.
   */
  function placeFilterAnchor(anchor: FilterAnchor | null, wasEmptied = false, walked = false, room = false): void {
    if (deps.screen() !== "main") return;
    const area = deps.el("scroll-area");
    if (deps.listEmptied()) {
      deps.toPosition(area, 0);
      // Kept for what fills the list again — the newest line too: Pinned turned on there before the pins
      // were read shows "Loading…" until they land, and they land at the newest pin, not the oldest.
      filterState().hold = anchor
        ? { key: filterKey(), row: null, ids: null, offset: 0, at: area.scrollTop, origin: anchor, mark: null } : null;
      deps.renderJumpNewest();
      return;
    }
    if (!anchor || anchor.newest) {
      filterState().hold = null;
      if (anchor || wasEmptied) deps.scrollToNewest();
      else deps.renderJumpNewest();
      return;
    }
    let row = anchorRow(anchor);
    let offset = anchor.offset;
    let id = anchor.ids.length ? (anchor.ids[0] as string) : null;
    if (!row && anchor.alternate) {
      row = anchorRow(anchor.alternate);
      offset = anchor.alternate.offset;
      id = anchor.alternate.ids.length ? (anchor.alternate.ids[0] as string) : null;
    }
    // `#2557`: while a far search card stands, never walk back through the plain older step;
    // fall through to the substitute below (the far card, or the nearest shown card or row).
    if (!row && !walked && !farCardsStanding() && olderThanLoaded(anchor)) {
      filterState().hold = null;
      deps.guardQuietly(walkToFilterAnchor)(anchor);
      return;
    }
    const substitute = row ? null : nearestShownRow(anchor);
    const placed = row || substitute;
    if (!placed) {
      filterState().hold = null;
      deps.renderJumpNewest();
      return;
    }
    // The message's own top where it is part of a combined row (`messageTop`), the row's otherwise.
    // `#1894`: never after the reader has moved since the anchor was taken -
    // a late landing (an extra bucket's hits interleaving) must not take
    // them back; the rows stand where they landed and the reader stays.
    const readerMoved = anchor.placeMark !== undefined && deps.userMovedSince
      ? deps.userMovedSince(anchor.placeMark) : false;
    if (!readerMoved) {
      const delta = deps.messageTop(placed, row ? id : null) - deps.listPlaceTop(area) - offset;
      // `#2285`: a tapped row keeps its top even where the list cannot scroll that far.
      if (room && row && deps.holdRowAt) deps.holdRowAt(area, placed, delta);
      // `#2260` (owner 370): a reader at the head whose row the change hid stays at the head. The
      // nearest row put in the hidden row's place asks for a place below the head that a list the
      // search shortened to about a screen cannot hold: the browser clamps it back a frame later,
      // and the list moves twice under the reader.
      else if (!row && anchor.head) deps.toPosition(area, 0);
      // `#2346` (owner 370): a search that left the list too short to scroll to the place the row
      // stood holds it by its top with the room the list lacks, as a tapped row is held, instead of
      // a nudge the browser clamps to the foot. Clamped there, the reader counted as at the newest
      // line, and the list's next height change (the search's own line, the chips) moved the row
      // twice more: once by the browser's clamp, once by a restore following the foot.
      // Where the reader's row went and the nearest hit takes its place, the hit stands clear of the
      // floating search bar (its own room, 8px under the bar), not partly under it as the hidden row was.
      else if (deps.holdRowAt && searchWordsIn() && outOfReach(area, delta)) {
        const clear = row ? 0 : deps.floatingClearance(area) + 8 - (deps.messageTop(placed, null) - delta);
        deps.holdRowAt(area, placed, clear > 0 ? delta - clear : delta);
      }
      else deps.nudge(area, delta);
    }
    carrySelection(anchor, placed, substitute !== null);
    const pane = deps.view() === "discord" ? (deps.columnSide() ? deps.sidePane() : deps.channelPane()) : null;
    const mark = pane ? deps.markOf(pane) : null;
    filterState().hold = {
      key: filterKey(), row: placed, ids: idsOf(placed), at: area.scrollTop, origin: anchor,
      offset: placed.getBoundingClientRect().top - deps.listPlaceTop(area), mark: mark ? mark.id : null,
    };
    deps.renderJumpNewest();
    // `#2442` R5: said while the selection is hidden, announced in the polite live region and floated
    // over no row (the pill stood over the very rows it was about); ended by the change showing it again.
    if (substitute && anchor.selected !== null) {
      const text = filterHiddenSentence(anchor, walked);
      substituteSaid = { text, selected: anchor.selected, column: deps.activeColumn() };
      deps.setStatus(text, { float: false });
    } else {
      dropStaleSubstitute();
    }
  }

  /**
   * The selection goes with the message a filter change kept: the selection of the list now drawn, its
   * ring and its focus as they were (`#239 single-selection`). For a message the filter hides, the
   * selection stays on it, to come back with it, unless the focus was in its row: then the focus and the
   * selection go to the message shown in its place, as `keepSelection` hands them on.
   */
  function carrySelection(anchor: FilterAnchor, row: HTMLElement, substituted: boolean): void {
    if (anchor.selected === null || deps.view() !== "discord") return;
    const pane = deps.columnSide() ? deps.sidePane() : deps.channelPane();
    if (deps.rowOf(pane, row) !== row) return;
    if (substituted) {
      if (anchor.focused) deps.takeRow(pane, row, true);
      return;
    }
    pane.marks.set(pane.context(), { id: anchor.selected, card: row.hasAttribute("data-card"), drawn: anchor.drawn,
      index: deps.paneRows(pane).indexOf(row) });
    if (anchor.drawn) {
      deps.releaseRow(pane, row);
      row.setAttribute("tabindex", "0");
      deps.rowTimeTabStop(row, true);
      // The focus too, when it was on the row: a change that took the row away dropped it to the page,
      // as a redraw does (`keepSelection`). A control the reader clicked keeps it, as #239 has it.
      if (anchor.focused) row.focus({ preventScroll: true });
    } else {
      deps.releaseRow(pane);
    }
    deps.drawSelection();
  }

  /**
   * What the status line says when the selected message is not shown after a filter change, and the
   * nearest message is in its place: why, in words that fit one line of a 360px phone (`setStatus`).
   */
  function filterHiddenSentence(anchor: FilterAnchor, walked: boolean): string {
    if (deps.pinsView().only) return "Not pinned — the nearest pin is here.";
    if (anchorHolder(anchor)) return "Filtered out — the nearest is here.";
    if (walked && olderThanLoaded(anchor)) return `Over ${FILTER_WALK_PAGES} pages back — oldest is here.`;
    // Under Hide read a channel without threads reads only what is left, so a message it hides is in
    // no list this page holds; with threads it is held, and drawn in none.
    if (deps.hidingRead() && (!deps.threading() || deps.timelineRows().messages.some((message) => anchor.ids.includes(String(message.id))))) {
      return "Hide read hides it — nearest is here.";
    }
    return "Not in this view — nearest is here.";
  }

  /**
   * `#2557 filter-walk-past-far-cards`: whether a far search card stands in the list on screen.
   * While one stands, the plain older page must never be read for a filter anchor: that page is
   * drawn at the list's head, above every far card and out of time order, and the hits it loads
   * then lose both their card and their row. The card is already in the list, so the reader is
   * placed on it, or on the nearest shown card or row, instead.
   */
  function farCardsStanding(): boolean {
    if (deps.farCardsStanding) return deps.farCardsStanding();
    return [...deps.visibleList().children].some((row) =>
      typeof (row as HTMLElement).getAttribute === "function" && isPlacedHit(row as HTMLElement));
  }

  /** Whether the anchor's message is older than everything the channel's list has loaded, with more above it. */
  function olderThanLoaded(anchor: FilterAnchor): boolean {
    if (deps.columnSide() || deps.view() !== "discord" || deps.pinsView().only || deps.olderPages().moreAbove !== true ||
        !Number.isFinite(anchor.time)) return false;
    const loaded = deps.threading() ? deps.timelineRows().messages : ([...deps.el("discord-log").children] as HTMLElement[]).flatMap(deps.rowMessages);
    const times = loaded.map((message) => timeOf(message, "timestamp")).filter(Number.isFinite);
    return times.length === 0 || anchor.time < Math.min(...times);
  }

  /**
   * Read older pages until the anchor's message is loaded, or the history reaches back past it, and put
   * the reader on it then — at most `FILTER_WALK_PAGES` of them. Meanwhile the reader is at the head of
   * the list, where the step-back line says "Loading earlier messages…". Another filter change, another
   * view or another channel, a jump, the reader's own act in the list (`readerActed`), or the reader
   * scrolling while a page is read, ends the walk where it is: it never pulls them back.
   */
  async function walkToFilterAnchor(anchor: FilterAnchor): Promise<void> {
    const stands = deps.captureCredential?.() ?? (() => true);
    if (!stands()) return;
    // `#2557`: a far card standing since the walk was asked for ends it before any plain
    // older page is read; the reader is placed on the substitute instead.
    if (farCardsStanding()) {
      placeFilterAnchor(anchor, false, true);
      return;
    }
    // `#262 search-load-older`. A walk for the search gives way to this one.
    deps.endSearchWalks();
    const walk = filterChanges.startWalk(deps.channelContextKey());
    const area = deps.el("scroll-area");
    const current = () => stands() && filterChanges.isWalk(walk) && walk.context === deps.channelContextKey() && !deps.pinsView().only &&
      deps.screen() === "main" && deps.view() === "discord";
    deps.toPosition(area, 0);
    deps.renderOlderControl();
    deps.renderJumpNewest();
    deps.setStatus(FILTER_WALK_STATUS);
    let pages = 0;
    let scrolled = false;
    try {
      while (pages < FILTER_WALK_PAGES && current() && !farCardsStanding() && olderThanLoaded(anchor) &&
          (deps.olderPages().cursor || deps.walkCursorOwed())) {
        pages += 1;
        // The row the walk left the reader on, at the head of the list. A step keeps the row the reader
        // is on where it is (`preservingScroll`), so this one anywhere else afterwards is a reader who
        // scrolled while the page was read. A list too short to scroll follows its newest line instead,
        // and has nothing to scroll away in.
        const top = deps.atBottom(area) ? null : deps.scrollAnchor(area);
        const was = top ? top.getBoundingClientRect().top : 0;
        await deps.loadOlder();
        if (!current()) return;
        if (top && top.parentNode && Math.abs(top.getBoundingClientRect().top - was) > 1) {
          scrolled = true;
          return;
        }
        // The step keeps the rows the reader was looking at; the walk keeps the line saying it goes on.
        deps.toPosition(area, 0);
      }
    } finally {
      if (filterChanges.isWalk(walk)) {
        const place = stands() && !scrolled && walk.context === deps.channelContextKey() && !deps.pinsView().only;
        // `#3469`: the walk ending itself is no takeover, so the change
        // that started it keeps its asynchronous place.
        endFilterWalk(true);
        if (place) {
          placeFilterAnchor(anchor, false, true);
          // `#2453` filter-walk-landing-note-floats: announced, not floated, as `#2365` and `#2426` R3 have
          // their landings. The row standing where the reader left it is the confirmation; the pill
          // stood over it and the rows around it.
          if (anchorRow(anchor)) {
            deps.setStatus(anchor.selected !== null ? "Here is the selected message." : "Here is where you were.", { float: false });
          }
        }
      }
    }
  }

  /**
   * A list the filters emptied has rows again by something other than the reader — the pins landing
   * under a Pinned filter turned on before they had — and the anchor of the change that emptied it is
   * placed now. A filter change it waited through has placed the reader already.
   */
  function settlePendingFilterPlace(): void {
    const hold = filterState().hold;
    if (hold === null || hold.ids !== null || hold.key !== filterKey() || deps.listEmptied() || filterChanges.changing()) return;
    placeFilterAnchor(hold.origin, true);
  }

  /**
   * Open or close the field.
   *
   * Closing CLEARS, rather than leaving a query parked behind a closed control. A filter still in
   * force with nothing on screen saying so is the worst state this feature can be in: the reader
   * concludes the messages are gone. Closing is a change of what the list shows, and keeps the
   * reader's message where it is (`keepingFilterPlace`).
   */


  return {
    filterChanges, filterKey,
    filterState, endFilterWalk, anchorAt, anchorHolder, anchorRow, nearestShownRow,
    currentFilterHold, heldFilterRow, readerActed, followsNewest, keepFilterHold, filterAnchor,
    keepingFilterPlace, placeFilterAnchor, settlePendingFilterPlace, holdFilterRow, holdFastPassRow,
    foundRow: () => (measuredFound && measuredFound.row ? measuredFound.row : null),
  };
}
