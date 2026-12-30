// Islands in the channel list (`#2426 vibe-talk-sparse-loading-program`, slice R2): the view half of
// core/channels/islands.ts. A far-back reader's island breaks off from the newest window, the
// stretch between is let go of and drawn as a seam that says how much is not loaded, and reaching a
// seam fills it from the side the reader comes from with one id-based read, which never moves the
// row being read (owner rule 370). The newest window always stays, so the newest is a scroll away.
//
// What to let go of, where the gaps stand and how a fill narrows one are decided in core (pure); this
// module measures, draws the seams, and asks the page for its reads and redraws.

import type { Message, TimelineResponse } from "../../contract/index.ts";
import type { ChannelCanon, IslandBudget, ViewGap } from "../../core/channels/index.ts";
import { countClosesGap, gapActualAt, gapBlankPx, gapCountShown, gapForRun, gapLine, gapPlaces, narrowGap, pendingReplyPx, planBreakOff, planTopTrim, timeOf, withGap } from "../../core/channels/index.ts";

/** Seams stand where the reader can reach them before they fill: this far beyond the band, in px. */
export const GAP_FILL_MARGIN_PX = 600;
/** One fill asks for this many messages past the gap's edge (a page, as a step back asks). */
export const GAP_FILL_PAGE = 50;
/** A break-off waits until what is held passes the budgets by this many rows, so it is not taken back and forth. */
export const BREAK_OFF_SLACK = 25;
/** A seam whose fill failed or brought nothing is not filled again by scrolling for this long (a tap still fills it). */
export const GAP_RETRY_MS = 20000;

/** What the islands ask of the page. */
export interface IslandViewDependencies {
  /** The channel list (`#discord-log`) and its scroller (`#scroll-area`), or null when not drawn. */
  list(): HTMLElement | null;
  area(): HTMLElement | null;
  /** The current channel's store, the view's key in it, and the view ("main", "flat", ...). */
  canon(): ChannelCanon;
  viewKey(): string;
  view(): string;
  /** The current view's rows as drawn, oldest first. */
  shown(): readonly Message[];
  /** The row being read: the jump's landed row, a held filter row, else the first row on screen. */
  readingRow(): Element | null;
  /** The ids of the rows a row element stands for. */
  idsOf(row: Element): string[];
  /** Ids that must stay held: the selection, a jump target, the speaking row. */
  pinned(): ReadonlySet<string>;
  /** Whether a search is open (nothing is let go of while one is: its results are read from what is held). */
  searchOpen(): boolean;
  /**
   * `#2426` R4: whether the search bar stands over the list. Its filter shortens the list so every seam
   * is "near": seams do not fill by reaching while it stands. A fill that lands while it stands (its read
   * asked before the search) has its rows judged by the filter: `redraw` runs the search's pass
   * (`#2551 search-fill-unfiltered`).
   */
  filtering?(): boolean;
  /** How much one view keeps, or null for no islands (the Threads list, a thread). */
  budget(): IslandBudget | null;
  /**
   * `#2862 vibe-talk-windowed-lists-setting`: how far beyond the band, in px, a seam starts filling and is
   * counted, as Settings' Message loading says. Absent, or null: `GAP_FILL_MARGIN_PX` (Balanced).
   */
  fillMarginPx?(): number | null;
  /** Hold the row being read across `change` with the one scroll owner (`preservingScroll`). */
  holding(change: () => void): void;
  /**
   * Draw the current view again from the store, patching in place (the seams are put back after it), and, where
   * a search's filter chooses rows, run its pass over what was drawn (`#2551`).
   */
  redraw(): void;
  /** One id-based read of the current view (`around`), or null when it failed. */
  readAround(id: string, below: number, above: number): Promise<TimelineResponse | null>;
  /**
   * `#2426` R5b + `#2867`: a gap measured from the server's copy — how many of the current view's
   * messages lie between its edges and whether that is exact (two layout reads), and the stretch's
   * priced actual height at `basePx`, capped in the asking at `capPx`: `heightPx` is the priced sum
   * where every message was priced, else null, and `capped` says the pricing reached the cap, so the
   * actual is at least the cap. Null where it cannot say (an old server, serving off, a failed read),
   * and the seam then keeps its words with no number. Absent: no gap is counted or priced.
   */
  measureBetween?(olderId: string, newerId: string, basePx: number, capPx: number):
    Promise<{ count: number; exact: boolean; heightPx: number | null; capped: boolean } | null>;
  /** Fold an around answer into the store, every view, without moving any cover's floor; the view's messages it carried. */
  foldAround(payload: TimelineResponse): Message[];
  /** Let go of these messages from the store (every view). */
  forget(ids: readonly string[]): void;
  /**
   * The rows older than `firstId` (at `firstMs`) went: the view's cover is floored there with more
   * below, and its next step back reads around `firstId` (no cursor reaches below it any more).
   */
  trimTop(firstId: string, firstMs: number): void;
  /** Save the channel's copy on the device, as after any change of what is held. */
  save(): void;
  /** The wall clock, in ms. */
  now(): number;
  captureCredential?(): () => boolean;
}

/** The islands' operations for one column. */
export interface IslandView {
  /** After any draw: the seams, where the view's gaps stand. */
  placeGaps(): void;
  /** After a step back, a fill or a landing: let the middle go if a far-back reader holds too much. */
  maybeBreakOff(): boolean;
  /** On scroll: fill a seam the reader is reaching. */
  onScroll(): void;
  /** The current view's gaps. */
  gaps(): readonly ViewGap[];
  /** Forget every seam, count and measure (`#3469`): the gaps themselves went with their covers. */
  forget(): void;
}

const GAP_ATTR = "data-island-gap";

/** The seams standing in `list`, its own children only. */
function seamsIn(list: Element): HTMLElement[] {
  return [...list.children].filter((node) => (node as HTMLElement).hasAttribute && (node as HTMLElement).hasAttribute(GAP_ATTR)) as HTMLElement[];
}

export function createIslandView(deps: IslandViewDependencies): IslandView {
  /** How far beyond the band a seam fills and is counted: Message loading's margin, else Balanced's. */
  const fillMargin = (): number => {
    const chosen = deps.fillMarginPx ? deps.fillMarginPx() : null;
    return typeof chosen === "number" && Number.isFinite(chosen) && chosen >= 0 ? chosen : GAP_FILL_MARGIN_PX;
  };
  const filling = new Set<string>();
  /** Moved by `forget`, so a fill or a measure asked before it lands nothing. */
  let generation = 0;
  /** When a seam's last fill failed or brought nothing, by key: scrolling waits GAP_RETRY_MS after it. */
  const stalled = new Map<string, number>();
  /** Seams whose last fill failed (an error, or no around answer): they say "· tap to load" (liaison 1126). */
  const failed = new Set<string>();
  /**
   * `#2426` R5b + `#2867`: each unmeasured gap's measure, asked of the server once per view and edge
   * pair (an answer with the base it was priced at, or null for one it could not give; a pending ask
   * holds its place), never once per frame or scroll.
   */
  type Measure = { count: number; exact: boolean; heightPx: number | null; capped: boolean; basePx: number };
  const counts = new Map<string, Measure | null | "asking">();
  /**
   * `#2867`: the base each standing gap's own `heightPx` was measured or priced at, by gap key, so a
   * width change re-prices it by ratio (`gapActualAt`) instead of asking again. A gap with no entry
   * (joined, or restored) is taken at the current medium.
   */
  const bases = new Map<string, number>();
  /**
   * `#2867`: the blank each seam was dressed at, and the list width it was dressed for, by gap key.
   * A blank is geometry at a width: while the width stands it does not change, whatever the median
   * over the rows now standing does (rows landing beside it move that median by a pixel or two, and
   * a seam re-rolling its blank moves the rows under it). Its count words still settle as its
   * measure lands, shrinking it to a priced actual under the chunk at that actual's own base; a
   * width change dresses it anew.
   */
  const blanks = new Map<string, { width: number; blank: number }>();

  const keyOf = (gap: ViewGap): string => `${gap.olderId}|${gap.newerId}`;

  function gapsNow(): readonly ViewGap[] {
    const cover = deps.canon().views.get(deps.viewKey());
    return cover && cover.gaps ? cover.gaps : [];
  }

  function setGaps(gaps: readonly ViewGap[]): void {
    const cover = deps.canon().views.get(deps.viewKey());
    if (!cover) return;
    if (gaps.length) cover.gaps = gaps;
    else delete cover.gaps;
  }

  /** A seam's node, built once per gap and kept while its gap stands. */
  const seams = new Map<string, HTMLElement>();

  /**
   * `#2867`: one medium message's height at the width now drawn — the median height of the message
   * rows standing in the list (seams and cards the search placed are not held rows and do not count),
   * or the named fallback while nothing stands to measure. Measured only where a seam stands.
   */
  function mediumPx(): number {
    const list = deps.list();
    if (!list) return pendingReplyPx([]);
    const heights: number[] = [];
    for (const row of [...list.children]) {
      const node = row as HTMLElement;
      if (node.hasAttribute && (node.hasAttribute(GAP_ATTR) || node.hasAttribute("data-hit-seam") || node.hasAttribute("data-server-hit"))) continue;
      if (!deps.idsOf(row).length) continue;
      heights.push(node.getBoundingClientRect().height);
    }
    return pendingReplyPx(heights);
  }

  /**
   * `#2867`: the gap's actual height at `medium`, or null where it is not had (unmeasured, or priced
   * only up to the cap, so the actual is at least the cap and the blank is the chunk either way). A
   * layout-priced height re-prices by its answer's base; a measured one by the base it was measured at.
   */
  function actualFor(gap: ViewGap, medium: number): number | null {
    const known = counts.get(`${deps.viewKey()}|${keyOf(gap)}`);
    if (known && known !== "asking") {
      if (known.capped) return null;
      if (known.heightPx !== null) return gapActualAt(known.heightPx, known.basePx, medium);
    }
    if (gap.heightPx === null) return null;
    return gapActualAt(gap.heightPx, bases.get(keyOf(gap)) ?? medium, medium);
  }

  function seamFor(gap: ViewGap, medium: number): HTMLElement {
    const key = keyOf(gap);
    let seam = seams.get(key);
    if (!seam) {
      seam = document.createElement("li");
      seam.setAttribute(GAP_ATTR, key);
      seam.className = "island-gap";
      const line = document.createElement("button");
      line.type = "button";
      line.className = "read-run island-gap-line";
      line.addEventListener("click", (event) => {
        event.stopPropagation();
        const standing = gapsNow().find((one) => keyOf(one) === key);
        if (standing) void fill(standing, sideTowardReader(seam as HTMLElement), true);
      });
      seam.append(line);
      seams.set(key, seam);
    }
    // What it stands for, for the jump to the newest's count (folding.ts): the number it says, or "" unknown.
    // A copy's inexact 0 says no number (`gapCountShown`), so the jump counts its stretch as still open.
    const shown = gapCountShown(gap);
    const counted = shown === null ? "" : String(shown);
    if (seam.getAttribute("data-gap-count") !== counted) seam.setAttribute("data-gap-count", counted);
    // `#2867`: the blank the seam stands in — min(actual height, one medium message), whole pixels,
    // the words centred in it and the whole blank the tap target (the stylesheet). The attribute
    // names the drawn height beside the count it stands for. Dressed once at a width, it stands at
    // that width (`blanks` above): only a priced actual under it shrinks it, at that actual's base.
    const width = deps.list()?.clientWidth ?? 0;
    const dressed = blanks.get(key);
    let blank: number;
    if (dressed && dressed.width === width && seam.getAttribute("data-gap-blank") !== null) {
      const known = counts.get(`${deps.viewKey()}|${key}`);
      const priced = known && known !== "asking" && !known.capped && known.heightPx !== null
        ? { actual: known.heightPx, base: known.basePx }
        : gap.heightPx !== null ? { actual: gap.heightPx, base: bases.get(key) ?? medium } : null;
      blank = priced ? Math.min(dressed.blank, gapBlankPx(priced.actual, priced.base)) : dressed.blank;
    } else {
      blank = gapBlankPx(actualFor(gap, medium), medium);
    }
    blanks.set(key, { width, blank });
    if (seam.getAttribute("data-gap-blank") !== String(blank)) seam.setAttribute("data-gap-blank", String(blank));
    if (seam.style.height !== `${blank}px`) seam.style.height = `${blank}px`;
    const line = seam.firstElementChild as HTMLElement;
    // An uncounted seam (a link's island, `#2426` R3) says what it is doing without a count.
    const loading = shown === null ? "Loading messages…" : `Loading — ${gapLine(gap).replace(" not loaded", "")}`;
    const words = filling.has(key) ? loading : gapLine(gap, failed.has(key));
    if (line.textContent !== words) line.textContent = words;
    seam.setAttribute("aria-busy", filling.has(key) ? "true" : "false");
    return seam;
  }

  function placeGaps(): void {
    const list = deps.list();
    if (!list) return;
    const places = deps.budget() ? gapPlaces(deps.shown(), gapsNow()) : new Map<string, ViewGap>();
    // `#2867`: the medium message's height is measured only where a seam stands to draw.
    const medium = places.size ? mediumPx() : 0;
    const wanted = new Set<HTMLElement>();
    for (const row of [...list.children]) {
      if ((row as HTMLElement).hasAttribute && (row as HTMLElement).hasAttribute(GAP_ATTR)) continue;
      const ids = deps.idsOf(row);
      const last = ids[ids.length - 1];
      const gap = last !== undefined ? places.get(last) : undefined;
      if (!gap) continue;
      const seam = seamFor(gap, medium);
      wanted.add(seam);
      if (row.nextElementSibling !== seam) list.insertBefore(seam, row.nextElementSibling);
    }
    for (const node of seamsIn(list)) {
      if (!wanted.has(node)) node.remove();
    }
    for (const [key, seam] of seams) if (!wanted.has(seam)) { seams.delete(key); blanks.delete(key); }
    const standingKeys = new Set(gapsNow().map(keyOf));
    for (const key of bases.keys()) if (!standingKeys.has(key)) bases.delete(key);
    measureNear();
    if (failed.size) {
      const standing = new Set(gapsNow().map(keyOf));
      for (const key of failed) if (!standing.has(key)) failed.delete(key);
    }
  }

  /** The measured height of the rows standing for `ids` in the list, or null when one is not drawn. */
  function measured(ids: ReadonlySet<string>): number | null {
    const list = deps.list();
    if (!list) return null;
    let total = 0;
    let seen = 0;
    for (const row of [...list.children]) {
      const rowIds = deps.idsOf(row);
      if (!rowIds.length || !rowIds.every((id) => ids.has(id))) continue;
      total += (row as HTMLElement).getBoundingClientRect().height;
      seen += rowIds.length;
    }
    return seen === ids.size ? total : null;
  }

  function maybeBreakOff(): boolean {
    const stands = deps.captureCredential?.() ?? (() => true);
    if (!stands()) return false;
    const budget = deps.budget();
    const list = deps.list();
    if (!budget || !list || deps.searchOpen()) return false;
    const rows = deps.shown();
    // Nothing to let go of while what is held fits the budgets: no measuring, no pins asked.
    if (rows.length <= budget.newestRows + budget.islandRows + BREAK_OFF_SLACK) return false;
    const anchorRow = deps.readingRow();
    const anchorIds = anchorRow ? deps.idsOf(anchorRow) : [];
    if (!anchorIds.length) return false;
    const held = rows.map((row) => ({ id: String(row.id), ms: timeOf(row, "timestamp") }));
    const anchor = held.findIndex((row) => row.id === anchorIds[0]);
    const pins = new Set([...deps.pinned(), ...anchorIds]);
    const at = anchor < 0 ? null : anchor;
    const runs = planBreakOff(held, at, pins, budget, BREAK_OFF_SLACK);
    const top = planTopTrim(held, at, pins, budget, BREAK_OFF_SLACK);
    if (!runs && top === null) return false;
    const canon = deps.canon();
    let gaps = [...gapsNow()];
    const forget: string[] = [];
    for (const run of runs || []) {
      const ids = new Set(held.slice(run.first, run.last + 1).map((row) => row.id));
      const gap = gapForRun(held, run, measured(ids));
      if (!gap) continue;
      // Every message of the store between the run's edges goes, in any view (a reply between two
      // of Main's rows too), but never a pinned one: the store keeps one continuous piece per island.
      for (const message of canon.messages) {
        const id = String(message.id);
        if (pins.has(id)) continue;
        const ms = timeOf(message, "timestamp");
        if (ids.has(id) || (ms > gap.olderMs && ms < gap.newerMs)) forget.push(id);
      }
      gaps = withGap(gaps, gap);
    }
    const first = top !== null ? held[top] : undefined;
    if (first) {
      // The top trim: every message older than the island's first row, in any view, but no pin (the
      // plan stops at the oldest pinned row, so none is older than `first`). Gaps above it go too.
      for (const message of canon.messages) {
        const id = String(message.id);
        if (!pins.has(id) && timeOf(message, "timestamp") < first.ms) forget.push(id);
      }
      gaps = gaps.filter((gap) => gap.olderMs >= first.ms);
    }
    if (!forget.length) return false;
    // `#2867`: the rows about to go were measured at the width now drawn; their gaps' heights are
    // priced at this medium, so a later width re-prices them by ratio.
    const medium = mediumPx();
    const beforeKeys = new Set(gapsNow().map(keyOf));
    for (const gap of gaps) {
      if (gap.heightPx !== null && !beforeKeys.has(keyOf(gap))) bases.set(keyOf(gap), medium);
    }
    const gone = new Set(forget);
    // Another view's cover that lost a row would draw the rest without them: it is read again on
    // entry instead (a view no page has covered is read, views.ts), never shown with a silent hole.
    for (const [key, cover] of canon.views) {
      if (key === deps.viewKey() || key === "threads") continue;
      const lost = canon.messages.some((message) => gone.has(String(message.id)) && coverHolds(key, message, cover.floor, cover.more));
      if (lost) canon.views.delete(key);
    }
    deps.holding(() => {
      deps.forget(forget);
      setGaps(gaps);
      if (first) deps.trimTop(first.id, first.ms);
      deps.redraw();
    });
    if (!stands()) return false;
    deps.save();
    return stands();
  }

  /** Whether a view's cover vouched for `message` (its view, at or above its floor). */
  function coverHolds(key: string, message: Message, floor: number | null, more: boolean): boolean {
    const ms = timeOf(message, "timestamp");
    if (more && floor !== null && ms < floor) return false;
    const thread = (message.thread as { id?: unknown; is_root?: unknown } | undefined) || undefined;
    if (key === "flat") return true;
    if (key === "main") return !thread || thread.is_root === true;
    if (key.startsWith("thread:")) return Boolean(thread && String(thread.id) === key.slice("thread:".length));
    return false;
  }

  /** The side a seam is filled from: the side the reader stands on. */
  function sideTowardReader(seam: HTMLElement): "older" | "newer" {
    const area = deps.area();
    if (!area) return "older";
    const box = area.getBoundingClientRect();
    const middle = box.top + (area.clientHeight || 0) / 2;
    const rect = seam.getBoundingClientRect();
    // Below the band's middle: the reader is above it, on its older side.
    return rect.top >= middle ? "older" : "newer";
  }

  async function fill(gap: ViewGap, side: "older" | "newer", asked = false, heldStands?: () => boolean): Promise<void> {
    const stands = heldStands ?? (deps.captureCredential?.() ?? (() => true));
    if (!stands()) return;
    const key = keyOf(gap);
    if (filling.has(key)) return;
    const stalledAt = stalled.get(key);
    if (!asked && stalledAt !== undefined && deps.now() - stalledAt < GAP_RETRY_MS) return;
    filling.add(key);
    const askedIn = generation;
    placeGaps();
    let payload: TimelineResponse | null = null;
    const view = deps.viewKey();
    try {
      const anchor = fillAnchor(gap, side);
      payload = side === "older"
        ? await deps.readAround(anchor, 0, GAP_FILL_PAGE)
        : await deps.readAround(anchor, GAP_FILL_PAGE, 0);
    } finally {
      if (askedIn === generation) filling.delete(key);
    }
    // The reader moved to another view or channel while it was out: nothing to land here.
    if (askedIn !== generation || !stands() || deps.viewKey() !== view) return;
    const standing = gapsNow().find((one) => keyOf(one) === key);
    // Only an around answer narrows a gap: a server without the read answers its newest page, which
    // says nothing about this stretch (and would look like the far edge, closing the gap on a hole).
    const around = payload ? (payload as { around?: { held?: unknown; more_below?: unknown; more_above?: unknown } }).around : undefined;
    if (!payload || !around || around.held !== true) failed.add(key);
    else failed.delete(key);
    if (!payload || !standing || !around || around.held !== true) {
      stalled.set(key, deps.now());
      placeGaps();
      return;
    }
    const exhausted = side === "older" ? around.more_above === false : around.more_below === false;
    deps.holding(() => {
      const arrived = deps.foldAround(payload as TimelineResponse);
      const narrowed = narrowGap(standing, side, arrived, exhausted);
      if (narrowed === standing) stalled.set(key, deps.now());
      else stalled.delete(key);
      // `#2867`: the narrowed gap's height is the old height scaled, priced at the old base; carry
      // the base to its new key. A capped gap's height stays unhad, and its new key is measured afresh.
      if (narrowed && narrowed !== standing && narrowed.heightPx !== null) {
        const known = counts.get(`${view}|${key}`);
        const oldBase = bases.get(key) ?? (known && known !== "asking" ? known.basePx : undefined);
        if (oldBase !== undefined) bases.set(keyOf(narrowed), oldBase);
      }
      const rest = gapsNow().filter((one) => keyOf(one) !== key);
      setGaps(narrowed ? withGap(rest, narrowed) : rest);
      deps.redraw();
    });
    // The redraw's search pass can forget nested here (`#3469`).
    if (!stands()) return;
    deps.save();
    if (stands()) maybeBreakOff();
  }

  /**
   * The message a fill reads around: the gap's edge on `side`, or, where that edge is a thread reply,
   * the nearest top-level message beside it on the same side. Slack's All is Main's stretch with its
   * threads' replies, so the server answers around a reply with the reply alone; around a top-level
   * message it brings the stretch.
   */
  function fillAnchor(gap: ViewGap, side: "older" | "newer"): string {
    const rows = deps.shown();
    const edge = side === "older" ? gap.olderId : gap.newerId;
    const at = rows.findIndex((row) => String(row.id) === edge);
    if (at < 0) return edge;
    const topLevel = (row: Message): boolean => {
      const thread = row.thread as { is_root?: unknown } | null | undefined;
      return !thread || thread.is_root === true;
    };
    if (side === "older") {
      for (let probe = at; probe >= 0; probe -= 1) if (topLevel(rows[probe] as Message)) return String((rows[probe] as Message).id);
    } else {
      for (let probe = at; probe < rows.length; probe += 1) if (topLevel(rows[probe] as Message)) return String((rows[probe] as Message).id);
    }
    return edge;
  }

  /**
   * On scroll: fill a seam the reader is reaching. No frame is asked for (the page's scroll handling
   * asks its one), and nothing is measured while no seam stands, which is nearly always.
   */
  /**
   * `#2426` R5b + `#2867`: measure the gaps whose seams stand in or near the band the reader sees (the
   * fill margin) and that still lack a count or an actual height: a seam far off screen is not read, so
   * its measure is not asked. Each view's edge pair is asked once; the answer becomes the gap's count
   * and priced height in one hold of the reader's row, so the words and the blank change without
   * moving the row being read. The pricing base and cap are both the medium message's height now.
   */
  function measureNear(heldStands?: () => boolean): void {
    const stands = heldStands ?? (deps.captureCredential?.() ?? (() => true));
    if (!stands() || !deps.measureBetween || !deps.budget()) return;
    const list = deps.list();
    const area = deps.area();
    if (!list || !area) return;
    const standing = seamsIn(list);
    if (!standing.length) return;
    const box = area.getBoundingClientRect();
    const margin = fillMargin();
    const top = box.top - margin;
    const bottom = box.top + (area.clientHeight || 0) + margin;
    const view = deps.viewKey();
    let medium: number | null = null;
    for (const seam of standing) {
      if (!stands()) return;
      const key = seam.getAttribute(GAP_ATTR);
      const gap = gapsNow().find((one) => keyOf(one) === key);
      if (!gap || (gap.count !== null && gap.heightPx !== null)) continue;
      const asked = `${view}|${key}`;
      const known = counts.get(asked);
      if (known === "asking" || known === null) continue;
      // Known already (the gap stood unmeasured again, after a redraw): put back what it still lacks,
      // after this pass, outside it. A capped answer has no height to put back: the blank is the chunk.
      if (known) {
        // The generation travels with the microtask (`#3469` review): a toggle
        // in the same task drops the counts, and a measure put back behind it
        // would price a gap from covers nobody holds any more.
        const askedIn = generation;
        if (gap.count === null || known.heightPx !== null) {
          queueMicrotask(() => { if (askedIn === generation && stands()) applyMeasure(view, key as string, known, stands); });
        }
        continue;
      }
      const rect = seam.getBoundingClientRect();
      if (rect.bottom < top || rect.top > bottom) continue;
      if (medium === null) medium = mediumPx();
      const basePx = medium;
      counts.set(asked, "asking");
      const askedIn = generation;
      deps.measureBetween(gap.olderId, gap.newerId, basePx, basePx).then((answer) => {
        if (askedIn !== generation || !stands()) return;
        const measured: Measure | null = answer ? { ...answer, basePx } : null;
        counts.set(asked, measured);
        if (measured) applyMeasure(view, key as string, measured, stands);
      }, () => { if (askedIn === generation && stands()) counts.set(asked, null); });
    }
  }

  /** Give the gap `key` of `view`, while it stands unmeasured, its count and priced height, and redraw its seam. */
  function applyMeasure(view: string, key: string, answer: Measure, stands: () => boolean): void {
    if (!stands() || deps.viewKey() !== view) return;
    const gaps = gapsNow();
    const at = gaps.findIndex((one) => keyOf(one) === key && (one.count === null || one.heightPx === null));
    if (at < 0) return;
    const standing = gaps[at] as ViewGap;
    // An exact 0 proves the edges adjacent (liaison 1373): the gap closes and its seam goes, inside
    // the reader's hold, and the copy is saved without it. Only an answer setting the count can
    // close it; a counted gap's later pricing answer never re-opens the question.
    if (standing.count === null && countClosesGap(answer)) {
      deps.holding(() => {
        setGaps(gaps.filter((_, index) => index !== at));
        placeGaps();
      });
      deps.save();
      return;
    }
    // Nothing to put back (a capped answer over a counted gap): the seam already draws the chunk.
    if (standing.count !== null && (standing.heightPx !== null || answer.heightPx === null)) return;
    const measured: ViewGap = {
      ...standing,
      count: standing.count ?? answer.count,
      countExact: standing.count === null ? answer.exact : standing.countExact,
      heightPx: standing.heightPx ?? answer.heightPx,
    };
    deps.holding(() => {
      setGaps(gaps.map((one, index) => (index === at ? measured : one)));
      if (seams.has(key)) seamFor(measured, mediumPx());
    });
  }

  function onScroll(): void {
    const stands = deps.captureCredential?.() ?? (() => true);
    if (!stands()) return;
    measureNear(stands);
    if (!stands()) return;
    if (!deps.budget() || (deps.filtering && deps.filtering())) return;
    const list = deps.list();
    const area = deps.area();
    if (!list || !area) return;
    const standing = seamsIn(list);
    if (!standing.length) return;
    const box = area.getBoundingClientRect();
    const margin = fillMargin();
    const top = box.top - margin;
    const bottom = box.top + (area.clientHeight || 0) + margin;
    for (const seam of standing) {
      const rect = seam.getBoundingClientRect();
      if (rect.bottom < top || rect.top > bottom) continue;
      const key = seam.getAttribute(GAP_ATTR);
      const gap = gapsNow().find((one) => keyOf(one) === key);
      if (!stands()) return;
      if (gap) void fill(gap, sideTowardReader(seam), false, stands);
    }
  }

  function forget(): void {
    generation += 1;
    filling.clear();
    stalled.clear();
    failed.clear();
    counts.clear();
    bases.clear();
    blanks.clear();
    seams.clear();
  }

  return { placeGaps, maybeBreakOff, onScroll, gaps: gapsNow, forget };
}
