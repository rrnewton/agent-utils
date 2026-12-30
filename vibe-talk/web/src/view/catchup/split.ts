// `#2263 vibe-talk-discuss-split-pane` (owner request 374): the Discuss panel split into
// panes. The current summary holds still in its own scroller on top; the timeline (outline)
// scrolls on its own below it, at a constant height the reader sets by dragging the boundary
// (the timeline's header row) and can collapse to that one row; the newest follow-up pair
// stands open in its own Latest block between the timeline and the composer, so the composer
// and the latest answer stay in view without the long history above them.
//
// This module owns the timeline pane's size and fold (kept per device through the injected
// keeps, never sent to the server), the boundary's pointer and keyboard handling, the
// collapsed header's count and new-summary hint, which panes have room to stand and
// the clipped-edge marks their fades read (`#3433 clipped-stills`), and the scroll-owner helpers the panel
// draws through: nothing here writes the summary pane's scroll position, and a timeline
// redraw keeps the reader's row where it stood (owner request 370). The stylesheet lays the
// panes out (22-discuss.css); this code only states the choices on the elements.

/** The least the split needs from an entry of the saved timeline. */
export interface SplitEntry {
  kind: string;
  speaker?: string;
  at_ms?: number;
  created_ms?: number;
}

/**
 * The newest follow-up pair, split off the timeline: the trailing turns of a record whose
 * last entry is a turn (no summary made since). A question and its answer move together;
 * a lone trailing turn moves alone. A record ending on a summary has no Latest pair.
 */
export function splitLatestPair<T extends SplitEntry>(entries: readonly T[]): { history: T[]; latest: T[] } {
  let cut = entries.length;
  const last = entries[cut - 1];
  if (last === undefined || last.kind !== "turn") return { history: entries.slice(), latest: [] };
  cut -= 1;
  const before = entries[cut - 1];
  if (last.speaker !== "you" && before !== undefined && before.kind === "turn" && before.speaker === "you") cut -= 1;
  return { history: entries.slice(0, cut), latest: entries.slice(cut) };
}

/** A stable key for one drawn timeline row, so a redraw can find the row the reader was on. */
export function timelineEntryKey(entry: SplitEntry): string {
  return entry.kind === "summary"
    ? `summary:${entry.created_ms ?? 0}`
    : `turn:${entry.at_ms ?? 0}:${entry.speaker ?? ""}`;
}

/** The timeline body's smallest expanded height, in CSS pixels: one folded row. */
export const TIMELINE_MIN_PX = 48;
/** A boundary released with less body than this collapses the timeline instead. */
export const TIMELINE_COLLAPSE_BELOW_PX = 32;
/** One arrow-key step of the boundary. */
export const TIMELINE_STEP_PX = 24;
/** Movement under this is a tap on the header, not a drag. */
export const TIMELINE_DRAG_SLOP_PX = 6;
/** What a drag leaves the Latest pair at the least: its header and about two lines. */
export const LATEST_KEEP_PX = 72;

/** What a released boundary stands at: collapsed, or this kept height. */
export function releasedTimeline(px: number): { collapsed: boolean; height: number } {
  if (!Number.isFinite(px) || px < TIMELINE_COLLAPSE_BELOW_PX) return { collapsed: true, height: TIMELINE_MIN_PX };
  return { collapsed: false, height: Math.max(TIMELINE_MIN_PX, Math.round(px)) };
}

/**
 * The boundary's keys (the WAI-ARIA window splitter): ArrowUp/ArrowDown move it a step,
 * PageUp/PageDown a quarter of the room, Home to the smallest timeline, End to the tallest,
 * Enter (and Space) collapse or restore. Null for any other key. `room` is the summary
 * pane plus the timeline body, `max` the tallest body the panel can show now.
 */
export function timelineKeyAct(
  key: string,
  height: number,
  max: number,
  room: number,
): { kind: "height"; px: number } | { kind: "toggle" } | null {
  const clamp = (px: number): number => Math.max(TIMELINE_MIN_PX, Math.min(Math.max(TIMELINE_MIN_PX, max), Math.round(px)));
  const page = Math.max(TIMELINE_STEP_PX, Math.round(room / 4));
  switch (key) {
    case "ArrowUp": return { kind: "height", px: clamp(height + TIMELINE_STEP_PX) };
    case "ArrowDown": return { kind: "height", px: clamp(height - TIMELINE_STEP_PX) };
    case "PageUp": return { kind: "height", px: clamp(height + page) };
    case "PageDown": return { kind: "height", px: clamp(height - page) };
    case "Home": return { kind: "height", px: TIMELINE_MIN_PX };
    case "End": return { kind: "height", px: clamp(max) };
    case "Enter":
    case " ": return { kind: "toggle" };
    default: return null;
  }
}

/** The collapsed header's hint: earlier summaries that arrived while it stood collapsed. */
export function timelineNewHint(fresh: number): string {
  if (fresh <= 0) return "";
  return fresh === 1 ? "1 new summary" : `${fresh} new summaries`;
}

/**
 * `#3433 clipped-stills`: one pane asking for room. `floor` is the least it can stand at —
 * its header row, or the timeline's header and a row of body — and `want` is what it should
 * keep before a pane behind it gets anything, where that differs: the Latest pair reserves
 * its header and two whole lines, or a summary header beside it would take the second line.
 */
export interface PaneRoom {
  id: string;
  floor: number;
  want?: number;
}

/**
 * The panes that fit `available` pixels, in the order they were asked for. A pane stands
 * whole or not at all, which flex shrink can't say at any floor: a floor of nothing passes
 * through every sliced height as a panel's cap falls, and real floors together overflow a
 * short panel under its sticky composer. Where every floor fits, every pane stands and
 * flex shares what's left, exactly as it did before this manager existed — a reservation
 * is only a tie-breaker under scarcity, and treating Latest's two lines as a floor of
 * their own evicted the timeline from roomy panels where it had always stood beside a
 * Latest pair standing a little under those two lines (`#3433 clipped-stills`, the farm's scene 140).
 * The first pane always stands, even where the fixed
 * rows alone overflow the panel, because that panel scrolls it whole between its sticky
 * head and composer and a panel with no pane at all would have lost the summary for nothing.
 * A pixel of tolerance keeps a pane that fits to within rounding.
 */
export function panesThatFit(available: number, panes: readonly PaneRoom[]): string[] {
  if (panes.reduce((sum, pane) => sum + pane.floor, 0) <= available + 1) return panes.map((pane) => pane.id);
  const standing: string[] = [];
  let room = available;
  for (const pane of panes) {
    if (standing.length > 0 && pane.floor > room + 1) continue;
    standing.push(pane.id);
    room = Math.max(0, room - Math.max(pane.floor, pane.want ?? pane.floor));
  }
  return standing;
}

/**
 * A computed `min-height` in pixels, where the stylesheet's floors are concerned: a length,
 * a share of the panel's content height, or the `max()` of the two a docked summary keeps.
 * Chromium resolves the rest — `calc()`, rems, a measured variable — to pixels already, and
 * anything this doesn't recognise answers null rather than a guess.
 */
export function cssFloorPx(value: string, contentHeight: number): number | null {
  const text = value.trim();
  const length = (one: string): number | null => {
    const px = /^(-?[\d.]+)px$/.exec(one.trim());
    if (px !== null) return Number(px[1]);
    const share = /^(-?[\d.]+)%$/.exec(one.trim());
    return share === null ? null : (Number(share[1]) / 100) * contentHeight;
  };
  const direct = length(text);
  if (direct !== null) return direct;
  const group = /^(max|min)\((.*)\)$/.exec(text);
  if (group === null || group[2] === undefined) return null;
  const parts = group[2].split(",").map(length);
  if (parts.some((part) => part === null)) return null;
  const known = parts as number[];
  return group[1] === "max" ? Math.max(...known) : Math.min(...known);
}

/** The element surface the split reads and writes; a host without one of them skips that part. */
interface SplitElement {
  id?: string;
  hidden?: boolean;
  contains?(other: unknown): boolean;
  classList?: { contains(name: string): boolean };
  textContent: string | null;
  scrollTop?: number;
  scrollHeight?: number;
  clientHeight?: number;
  clientTop?: number;
  children?: ArrayLike<unknown>;
  style?: { setProperty?(name: string, value: string): void; removeProperty?(name: string): void };
  setAttribute(name: string, value: string): void;
  getAttribute(name: string): string | null;
  removeAttribute?(name: string): void;
  getBoundingClientRect?(): { top: number; bottom: number; height: number };
  setPointerCapture?(id: number): void;
  closest?(selector: string): unknown;
  querySelector?(selector: string): unknown;
  querySelectorAll?(selector: string): ArrayLike<unknown>;
  open?: boolean;
}

/** What the split asks of the panel; every keep is read on use and may refuse. */
export interface TimelineSplitDependencies {
  maybe(id: string): HTMLElement | null;
  storedHeight?(): number | null;
  keepHeight?(px: number | null): void;
  storedCollapsed?(): boolean | null;
  keepCollapsed?(collapsed: boolean | null): void;
}

export interface TimelineSplit {
  /** Restate the kept height and fold on the panel (no keep). */
  applyStored(): void;
  /** The kept height in force (null: the stylesheet's default share). */
  height(): number | null;
  collapsed(): boolean;
  setHeight(px: number | null, keep: boolean): void;
  setCollapsed(collapsed: boolean, keep: boolean): void;
  /** State the header for `scope`: the row count, and the hint while collapsed. */
  drawHead(scope: string, rows: number, summaries: number): void;
  /** Take the timeline's reading row before a redraw; the returned call puts it back. */
  holdTimelineRow(scope: string): () => void;
  /** A new Latest pair lands on its answer's first text line; null: no Latest pair stands. */
  showLatest(key: string | null): void;
  /** Restate the fold after the sheet or the layout changed (the half-sheet default). */
  restate(): void;
  /** Decide which panes stand now, for a caller about to focus or scroll into one. */
  stateRoom(): void;
  /**
   * The credential is gone (`#3469` review): the scopes, counts and
   * Latest key the split remembered go, with the header's count and
   * hint. The height and the reader's fold choice are layout, so they
   * stand, as do the observers, which only measure.
   */
  forget(): void;
  /** Wire the boundary (header drag, grip keys, fold button). */
  mount(listen: (el: HTMLElement, type: string, handler: (event: never) => void) => void): void;
}

export function createTimelineSplit(deps: TimelineSplitDependencies): TimelineSplit {
  let kept: number | null = null;
  let folded = false;
  // The reader's own fold choice (null: none yet). Without one the default stands: collapsed
  // on a phone's half sheet while a Latest pair stands there (the Latest pair has the room;
  // liaison, 2026-11-25), open everywhere else.
  let chosenFold: boolean | null = null;
  // Where the Latest block was last put by `alignLatest`, so a resize re-aligns it only while
  // the reader has not scrolled it since.
  let latestAligned: number | null = null;
  // The scope the timeline was last drawn for: the first draw of a scope stands at its
  // newest end (next to Latest); every later draw keeps the reader's row.
  let drawnScope: string | null = null;
  let bottomOnExpand = false;
  let latestShown: string | null = null;
  // `#2263` (liaison): earlier summaries seen per scope while the timeline stood open, so a
  // collapsed header can say a new one arrived without opening itself.
  const seenSummaries = new Map<string, number>();
  let headScope: string | null = null;
  let headRows = 0;
  let headSummaries = 0;
  let drag: { startY: number; startPx: number; startScroll: number; max: number; moved: boolean; wasFolded: boolean; px: number } | null = null;
  // The room and clipped-edge observers stand once per split, as the Latest watcher
  // does; a remount only re-adds the listeners its teardown took down.
  let clipsWatched = false;
  // The summary header as last measured, so its floor survives the pane stepping aside.
  let currentHeadPx: number | null = null;
  let sizeObserver: { observe(target: unknown): void } | null = null;
  // The Latest pair as last seen whole, so a short answer doesn't reserve two lines it
  // hasn't got while it's the pane standing aside.
  let latestNaturalPx: number | null = null;

  const el = (id: string): SplitElement | null => deps.maybe(id) as unknown as SplitElement | null;

  function rectHeight(node: SplitElement | null): number | null {
    if (node === null || typeof node.getBoundingClientRect !== "function") return null;
    try {
      const h = node.getBoundingClientRect().height;
      return Number.isFinite(h) ? h : null;
    } catch {
      return null;
    }
  }

  /** The timeline body's height on screen now, or the kept one where nothing is measured. */
  function bodyHeight(): number {
    if (folded) return 0;
    return rectHeight(el("discuss-timeline")) ?? kept ?? TIMELINE_MIN_PX;
  }

  /**
   * The tallest body the panel shows now: the body, plus the summary pane's room past its header
   * row (a dragged boundary is the reader's, so the summary may go down to that; the stylesheet
   * says the same for a kept height), plus what the Latest pair can give while it still shows a
   * few lines.
   */
  function measuredMax(): { max: number; room: number } {
    const body = bodyHeight();
    const pane = rectHeight(el("discuss-current-section"));
    if (pane === null) return { max: 4000, room: body * 3 };
    const floor = rectHeight(el("discuss-current-head")) ?? 44;
    const latestBox = el("discuss-latest");
    const latest = latestBox === null || latestBox.hidden === true ? 0 : (rectHeight(latestBox) ?? 0);
    const spare = Math.max(0, pane - floor) + Math.max(0, latest - LATEST_KEEP_PX);
    return { max: Math.max(TIMELINE_MIN_PX, Math.round(body + spare)), room: body + pane };
  }

  function stateGrip(): void {
    const grip = el("discuss-split");
    if (grip === null) return;
    const px = folded ? 0 : Math.round(bodyHeight());
    grip.setAttribute("aria-valuenow", String(px));
    grip.setAttribute("aria-valuetext", folded ? "Timeline collapsed" : `Timeline ${px} pixels high`);
  }

  function setVar(px: number | null): void {
    const panel = el("discuss-panel");
    if (panel === null) return;
    const style = panel.style;
    if (px === null) {
      panel.removeAttribute?.("data-timeline-size");
      if (style && typeof style.removeProperty === "function") style.removeProperty("--discuss-timeline-height");
    } else {
      panel.setAttribute("data-timeline-size", "kept");
      if (style && typeof style.setProperty === "function") style.setProperty("--discuss-timeline-height", `${Math.round(px)}px`);
    }
  }

  function setHeight(px: number | null, keep: boolean): void {
    kept = px === null || !Number.isFinite(px) ? null : Math.max(TIMELINE_MIN_PX, Math.round(px));
    setVar(kept);
    stateGrip();
    if (keep) {
      try {
        deps.keepHeight?.(kept);
      } catch {
        // Storage refused: the height holds until a reload.
      }
    }
  }

  /** Whether the panel stands as a phone's half sheet. The stylesheet decides the regime and says
   * so in `--discuss-half-sheet` (22-discuss.css); the script only reads it. */
  function phoneHalf(): boolean {
    const panel = el("discuss-panel");
    if (panel === null || panel.getAttribute("data-sheet") !== "half") return false;
    try {
      const read = (globalThis as unknown as { getComputedStyle?: (node: unknown) => { getPropertyValue(name: string): string } }).getComputedStyle;
      if (typeof read !== "function") return false;
      return read.call(globalThis, panel).getPropertyValue("--discuss-half-sheet").trim() === "1";
    } catch {
      return false;
    }
  }

  function defaultFold(): boolean {
    return phoneHalf() && latestShown !== null;
  }

  function drawHeadText(): void {
    const count = el("discuss-timeline-count");
    if (count !== null) count.textContent = headRows > 0 ? ` · ${headRows}` : "";
    const hint = el("discuss-timeline-new");
    if (hint !== null) {
      const seen = headScope === null ? headSummaries : (seenSummaries.get(headScope) ?? headSummaries);
      const text = folded ? timelineNewHint(headSummaries - seen) : "";
      hint.textContent = text;
      hint.hidden = text === "";
    }
  }

  function setCollapsed(collapsed: boolean, keep: boolean): void {
    if (keep) chosenFold = collapsed;
    showFold(collapsed);
    if (keep) {
      try {
        deps.keepCollapsed?.(collapsed);
      } catch {
        // Storage refused: the fold holds until a reload.
      }
    }
  }

  /** The fold in force: the reader's choice, else the default for where the panel stands. */
  function restate(): void {
    const want = chosenFold ?? defaultFold();
    if (want !== folded) showFold(want);
  }

  function showFold(collapsed: boolean): void {
    folded = collapsed;
    const section = el("discuss-timeline-section");
    if (section !== null) section.setAttribute("data-collapsed", collapsed ? "true" : "false");
    const fold = el("discuss-timeline-fold");
    if (fold !== null) {
      fold.setAttribute("aria-expanded", collapsed ? "false" : "true");
      fold.setAttribute("aria-label", collapsed ? "Expand the timeline" : "Collapse the timeline");
    }
    if (!collapsed) {
      // Opened: whatever stands in it now has been seen.
      if (headScope !== null) seenSummaries.set(headScope, headSummaries);
      if (bottomOnExpand) {
        bottomOnExpand = false;
        const box = el("discuss-timeline");
        if (box !== null) alignNewest(box);
      }
    }
    drawHeadText();
    stateGrip();
  }

  function applyStored(): void {
    let px: number | null = null;
    try {
      px = deps.storedHeight?.() ?? null;
    } catch {
      px = null;
    }
    setHeight(px, false);
    try {
      chosenFold = deps.storedCollapsed?.() ?? null;
    } catch {
      chosenFold = null;
    }
    showFold(chosenFold ?? defaultFold());
  }

  function drawHead(scope: string, rows: number, summaries: number): void {
    headScope = scope;
    headRows = rows;
    headSummaries = summaries;
    // A scope first drawn (this load) or drawn open has seen everything it shows.
    if (!folded || !seenSummaries.has(scope)) seenSummaries.set(scope, summaries);
    const section = el("discuss-timeline-section");
    if (section !== null) section.hidden = rows === 0;
    drawHeadText();
    stateGrip();
  }

  function top(node: SplitElement): number | null {
    if (typeof node.getBoundingClientRect !== "function") return null;
    try {
      return node.getBoundingClientRect().top;
    } catch {
      return null;
    }
  }

  /**
   * The timeline's first draw (and its first opening): the newest history next to Latest, with a
   * WHOLE row at the top: the newest row whose top the pane can scroll to, so no row stands
   * with its first line cut off (liaison, 2026-11-25). With nothing measured, the foot.
   */
  function alignNewest(box: SplitElement): void {
    const max = (box.scrollHeight ?? 0) - (box.clientHeight ?? 0);
    const boxTop = top(box);
    if (boxTop === null) {
      if (typeof box.scrollHeight === "number") box.scrollTop = box.scrollHeight;
      return;
    }
    if (max <= 0) {
      box.scrollTop = 0;
      return;
    }
    const base = box.scrollTop ?? 0;
    let target = 0;
    for (const row of Array.from((box.children ?? []) as ArrayLike<SplitElement>)) {
      if (!row.getAttribute?.("data-entry-key")) continue;
      const rowTop = top(row);
      if (rowTop === null) continue;
      const offset = rowTop - boxTop + base;
      if (offset <= max + 0.5) target = offset;
    }
    box.scrollTop = Math.max(0, Math.round(target));
  }

  function holdTimelineRow(scope: string): () => void {
    const box = el("discuss-timeline");
    const first = drawnScope !== scope;
    drawnScope = scope;
    if (box === null) return () => {};
    if (first) {
      return () => {
        if (folded) bottomOnExpand = true;
        else alignNewest(box);
      };
    }
    const rows = (): SplitElement[] => Array.from((box.children ?? []) as ArrayLike<SplitElement>);
    // The folds the reader opened, per row and inside it: a redraw draws every row folded, and
    // a row that closed under the reader would move everything below it.
    const innerFolds = (row: SplitElement): SplitElement[] =>
      Array.from((row.querySelectorAll?.("details") ?? []) as ArrayLike<SplitElement>);
    const folds = new Map<string, { open: boolean; inner: number[] }>();
    for (const row of rows()) {
      const key = row.getAttribute?.("data-entry-key");
      if (!key) continue;
      const inner: number[] = [];
      innerFolds(row).forEach((fold, at) => {
        if (fold.open === true) inner.push(at);
      });
      folds.set(key, { open: row.open === true, inner });
    }
    const reopen = (): void => {
      for (const row of rows()) {
        const kept = folds.get(row.getAttribute?.("data-entry-key") ?? "");
        if (kept === undefined) continue;
        if (kept.open) row.open = true;
        const inner = innerFolds(row);
        for (const at of kept.inner) {
          const fold = inner[at];
          if (fold !== undefined) fold.open = true;
        }
      }
    };
    const boxTop = top(box);
    if (boxTop === null) return reopen;
    const scrollBefore = box.scrollTop ?? 0;
    let anchor: { key: string; offset: number } | null = null;
    for (const row of rows()) {
      const key = row.getAttribute?.("data-entry-key");
      if (!key || typeof row.getBoundingClientRect !== "function") continue;
      const rect = row.getBoundingClientRect();
      if (rect.bottom > boxTop + 1) {
        anchor = { key, offset: rect.top - boxTop };
        break;
      }
    }
    return () => {
      reopen();
      // Restore the scroll the replace may have clamped, then move by the row's own drift.
      box.scrollTop = scrollBefore;
      if (anchor === null) return;
      const held = anchor;
      const again = top(box);
      const row = rows().find((one) => one.getAttribute?.("data-entry-key") === held.key);
      if (again === null || row === undefined) return;
      const rowTop = top(row);
      if (rowTop === null) return;
      const drift = rowTop - again - held.offset;
      if (Math.abs(drift) >= 0.5) box.scrollTop = (box.scrollTop ?? 0) + drift;
    };
  }

  /**
   * A new Latest pair lands on its answer's first BODY text line (its first list item or
   * paragraph), just under the pair's sticky header (which carries the question): the answer
   * is what is new, and a short Latest block (a phone's half sheet, the keyboard up) would
   * otherwise show the labels, a heading and the question just typed. The "Discuss" label and
   * a leading heading scroll off above; an answer with no such block lands under its label; a
   * pair that fits whole shows whole.
   */
  function alignLatest(): void {
    const box = el("discuss-latest");
    if (box === null) return;
    box.scrollTop = 0;
    latestAligned = 0;
    const text = box.querySelector?.(".discuss-agent li, .discuss-agent p") as SplitElement | null | undefined;
    const label = box.querySelector?.(".discuss-agent .discuss-turn-label") as SplitElement | null | undefined;
    const header = box.querySelector?.(".discuss-qa > summary") as SplitElement | null | undefined;
    if (!label || typeof label.getBoundingClientRect !== "function" || typeof box.getBoundingClientRect !== "function") return;
    try {
      const start = text && typeof text.getBoundingClientRect === "function"
        ? text.getBoundingClientRect().top
        : label.getBoundingClientRect().bottom;
      // From the block's content top (inside its border), where the sticky header stands.
      const border = typeof box.clientTop === "number" ? box.clientTop : 0;
      const offset = start - box.getBoundingClientRect().top - border - (rectHeight(header ?? null) ?? 0);
      // Never past the line: a fraction short leaves the line whole under the header.
      if (offset > 0) box.scrollTop = Math.floor(offset);
      latestAligned = box.scrollTop ?? 0;
    } catch {
      // Nothing measured: the pair stands from its top.
    }
  }

  function showLatest(key: string | null): void {
    const changed = key !== latestShown;
    latestShown = key;
    restate();
    if (changed && key !== null) alignLatest();
    if (key === null) latestAligned = null;
  }

  /**
   * The Latest block changes height when the keyboard comes or goes, or the panes move: put it
   * back on the answer's first line, unless the reader scrolled it since it was put there.
   */
  function watchLatest(): void {
    const box = el("discuss-latest");
    const Observer = (globalThis as unknown as { ResizeObserver?: new (cb: () => void) => { observe(target: unknown): void } }).ResizeObserver;
    if (box === null || typeof Observer !== "function") return;
    try {
      new Observer(() => {
        if (latestAligned === null || box.hidden === true) return;
        if (Math.abs((box.scrollTop ?? 0) - latestAligned) < 1) alignLatest();
      }).observe(box);
    } catch {
      // No observer: the pair keeps where it was put.
    }
  }

  /**
   * `#3433 clipped-stills`: mark one pane's clipped edges for the stylesheet's fade, from
   * where it stands scrolled now, as a document read marks its rows (`#2266 vibe-talk-doc-reader-navigator-campaign`,
   * view/documents/reader.ts). A pixel of tolerance keeps the ends honest, since a browser
   * reports a scroller at its foot a fraction short of it; a pane with no scrollport to speak
   * of clips nothing, and neither does one standing at its sticky header alone, where a foot
   * fade would only fade that header from below. Only a changed mark is written, so scrolling
   * a long summary doesn't restyle it on every event.
   */
  function markScrollerClip(box: SplitElement, headerPx = 0): void {
    const { scrollTop, clientHeight, scrollHeight } = box;
    if (typeof scrollTop !== "number" || typeof clientHeight !== "number"
        || typeof scrollHeight !== "number") return;
    const shown = clientHeight > 1;
    const marks: [string, boolean][] = [
      ["data-clip-top", shown && scrollTop > 1],
      ["data-clip-bottom", shown && clientHeight > headerPx + 2
        && scrollTop + clientHeight < scrollHeight - 1],
    ];
    for (const [name, on] of marks) {
      if ((box.getAttribute(name) !== null) === on) continue;
      if (on) box.setAttribute(name, "");
      else box.removeAttribute?.(name);
    }
  }

  interface ComputedRoom {
    display: string;
    position: string;
    minHeight: string;
    maxHeight: string;
    marginTop: string;
    marginBottom: string;
    paddingTop: string;
    paddingBottom: string;
    borderTopWidth: string;
    borderBottomWidth: string;
    fontSize: string;
    boxSizing: string;
  }

  function computedRoom(node: unknown): ComputedRoom | null {
    const read = (globalThis as unknown as { getComputedStyle?: (el: unknown) => unknown }).getComputedStyle;
    if (typeof read !== "function") return null;
    try {
      const style = read(node) as Partial<ComputedRoom> | null;
      return style !== null && typeof style.display === "string" && typeof style.minHeight === "string"
        ? style as ComputedRoom : null;
    } catch {
      return null;
    }
  }

  /**
   * `#3433 clipped-stills`: decide which panes stand, from the room the panel really has.
   *
   * A floating panel's cap isn't its window's height — the channel composer's lift can
   * squeeze it to 192px in a tall window, and a dragged half sheet can be shorter than any
   * viewport query expects — so this reads the cap where one stands and the panel's own
   * height where it doesn't, measures every fixed row the panel is showing now (an opened
   * status explanation, a draft offer and a Retry all count, which no query could know), and
   * keeps the panes whose stylesheet floors fit what's left. An open search comes first, then
   * the Latest pair, the summary and the timeline; a pane holding the focus comes before all
   * of them, so shrinking a window never takes the focus away with the pane it stood in.
   * The summary's floor is stated first from its header as measured, because its counts line
   * may wrap and a fixed floor was either short of that header or taller than a keyboard-up
   * sheet's whole room for panes.
   */
  function statePaneRoom(): void {
    const panelNode = deps.maybe("discuss-panel");
    const panel = panelNode as unknown as SplitElement | null;
    if (panelNode === null || panel === null || panel.hidden === true) return;
    if (typeof panel.clientHeight !== "number" || panel.clientHeight <= 0) return;
    const panelStyle = computedRoom(panelNode);
    if (panelStyle === null) return;
    const px = (value: string): number => {
      const known = parseFloat(value);
      return Number.isFinite(known) ? known : 0;
    };

    const head = rectHeight(el("discuss-current-head"));
    if (head !== null && head > 0 && head !== currentHeadPx) {
      currentHeadPx = head;
      // The border over the header is the pane's too.
      panel.style?.setProperty?.("--discuss-current-floor", `${Math.round(head + 1)}px`);
    }

    const cap = cssFloorPx(panelStyle.maxHeight, panel.clientHeight);
    const client = cap === null ? panel.clientHeight
      : cap - px(panelStyle.borderTopWidth) - px(panelStyle.borderBottomWidth);
    const content = client - px(panelStyle.paddingTop) - px(panelStyle.paddingBottom);
    const order = ["discuss-search", "discuss-latest", "discuss-current-section", "discuss-timeline-section"];
    const active = (globalThis as { document?: { activeElement?: unknown } }).document?.activeElement;
    const asking: (PaneRoom & { node: SplitElement; urgent: boolean; style: ComputedRoom })[] = [];
    let fixed = 0;
    for (const child of Array.from(panel.children ?? [])) {
      const node = child as SplitElement;
      const style = computedRoom(child);
      if (style === null || style.position === "absolute" || style.position === "fixed") continue;
      // The ask bar's top margin is `auto` on a phone: computed, it is whatever room was
      // left over, which is the very thing being measured.
      const margins = (node.classList?.contains("discuss-ask") === true ? 0 : px(style.marginTop))
        + px(style.marginBottom);
      const id = typeof node.id === "string" ? node.id : "";
      if (order.includes(id)) {
        if (node.hidden === true) {
          // Its owner closed it, so no room mark may survive to eat the focus it takes
          // when it opens again: a search field focused inside `display: none` stays
          // unfocused after the pane appears.
          node.removeAttribute?.("data-room-gone");
          node.removeAttribute?.("data-room-solo");
          continue;
        }
        // The stylesheet sizes everything border-box, so a floor already carries its
        // padding and border; a content-box pane would stand taller by both, and the
        // manager counts what the computed sizing says rather than assuming either.
        const extras = style.boxSizing === "content-box"
          ? px(style.paddingTop) + px(style.paddingBottom) + px(style.borderTopWidth) + px(style.borderBottomWidth) : 0;
        const floor = (cssFloorPx(style.minHeight, content) ?? 0) + extras + margins;
        let want: number | undefined;
        if (id === "discuss-latest") {
          if (typeof node.scrollHeight === "number" && node.scrollHeight > 0) {
            latestNaturalPx = node.scrollHeight + px(style.borderTopWidth) + px(style.borderBottomWidth);
          }
          // Its header and two whole lines, reserved before the summary, but never more
          // than the answer itself stands at or its own cap allows.
          const cap = cssFloorPx(style.maxHeight, content);
          want = Math.min(6.5 * (px(panelStyle.fontSize) || 16),
            latestNaturalPx ?? Number.POSITIVE_INFINITY, cap ?? Number.POSITIVE_INFINITY) + margins;
        }
        asking.push({
          id, node, floor, want, style,
          // The focus, an active boundary drag and a block being read aloud all name a
          // pane the reader is in right now. A pointer drag from a collapsed timeline
          // doesn't always focus the grip, and a lit block in a hidden summary can't be
          // scrolled into view, so none of the three may lose its pane to a priority list.
          urgent: (active !== undefined && active !== null && node.contains?.(active) === true)
            || (drag !== null && id === "discuss-timeline-section")
            || node.querySelector?.("[data-reading-block]") != null,
        });
      } else if (style.display !== "none") {
        fixed += (rectHeight(node) ?? 0) + margins;
      }
    }
    asking.sort((a, b) => Number(b.urgent) - Number(a.urgent) || order.indexOf(a.id) - order.indexOf(b.id));
    const standing = new Set(panesThatFit(content - fixed, asking));
    const kept = asking.find((pane) => standing.has(pane.id));
    // A solo height stands only while the panel overflows around that pane. A panel
    // relaxing a little — the channel composer's lift falling as the channel scrolls —
    // fits the pane normally long before a second pane fits beside it, and a mark left
    // standing there would keep the panel scrolling at a cap whose layout should fit.
    const solo = kept !== undefined && standing.size === 1 && fixed + kept.floor > content + 1 ? kept : undefined;
    for (const pane of asking) {
      const gone = !standing.has(pane.id);
      if ((pane.node.getAttribute("data-room-gone") !== null) !== gone) {
        if (gone) pane.node.setAttribute("data-room-gone", "");
        else pane.node.removeAttribute?.("data-room-gone");
      }
      if (pane !== solo) {
        pane.node.removeAttribute?.("data-room-solo");
        pane.node.style?.removeProperty?.("--discuss-solo-height");
      }
    }
    // One pane in a panel whose fixed rows alone overflow it gets a height worth
    // reading, not its floor: flex held it there, so its own scroller had about a pixel
    // to show through under its sticky header and the answer wasn't readable at any panel
    // scroll position. The window between the sticky head and composer, plus that header,
    // is the least that lets the panel scroll a full window of body into view, and the
    // pane's own content is the most it can use.
    if (solo === undefined) return;
    // The window from the sticky rows' heights, never their positions: a composer
    // standing past the foot would report the overflow itself as room, which is how a
    // 200px half sheet once sized its solo pane at 195px.
    const compose = panel.querySelector?.(".discuss-compose") as SplitElement | null | undefined;
    const ask = panel.querySelector?.(".discuss-ask") as SplitElement | null | undefined;
    const askStyle = ask === null || ask === undefined ? null : computedRoom(ask);
    const askPx = askStyle === null || askStyle.display === "none" || askStyle.position !== "sticky" ? 0
      : (rectHeight(ask ?? null) ?? 0) + Math.min(0, px(askStyle.marginBottom));
    const windowPx = Math.max(0, client - px(panelStyle.paddingTop) - px(panelStyle.paddingBottom)
      - (rectHeight(el("discuss-head")) ?? 0) - (rectHeight(compose ?? null) ?? 0) - askPx);
    const headerPx = solo.id === "discuss-current-section" ? currentHeadPx ?? 45
      : solo.id === "discuss-timeline-section" ? rectHeight(el("discuss-timeline-head")) ?? 40
      : solo.id === "discuss-latest" ? 32 : 48;
    const timeline = el("discuss-timeline");
    const natural = solo.id === "discuss-timeline-section"
      ? headerPx + (timeline?.scrollHeight ?? 0) + 1
      : (solo.node.scrollHeight ?? 0) + px(solo.style.borderTopWidth) + px(solo.style.borderBottomWidth);
    const height = Math.max(solo.floor, Math.min(natural > 0 ? natural : Number.POSITIVE_INFINITY, windowPx + headerPx));
    solo.node.setAttribute("data-room-solo", "");
    solo.node.style?.setProperty?.("--discuss-solo-height", `${Math.round(height)}px`);
  }

  /**
   * Keep the room and the fade marks current. Scrolling is only one way either changes: a
   * redraw, a fold opening, the keyboard, a dragged boundary, the channel composer's lift
   * (written on the panel as a style) and a late image or font swap inside a pane all do it
   * with no scroll event of the pane's own. So the size observer watches the panel, its rows
   * and each scroller's own children, the mutation observer watches what redraws them, and a
   * window resize covers a floating cap growing past a panel that had stopped growing with
   * it. The mutation filter names the attributes that change height and never the marks
   * themselves, or marking a pane would wake its own observer. Each observer stands on its
   * own, since one refusing in this host is no reason to lose the other.
   */
  function watchPaneRoomAndClips(listen: (el: HTMLElement, type: string, handler: (event: never) => void) => void): void {
    const panel = deps.maybe("discuss-panel");
    const boxes: { node: HTMLElement; box: SplitElement; header: () => number }[] = [];
    const heads: [string, () => number][] = [
      ["discuss-current-section", () => currentHeadPx ?? 45],
      ["discuss-timeline", () => 0],
      ["discuss-latest", () => {
        const summary = el("discuss-latest")?.querySelector?.(".discuss-qa > summary");
        return rectHeight(summary as SplitElement | null | undefined ?? null) ?? 32;
      }],
    ];
    for (const [id, header] of heads) {
      const node = deps.maybe(id);
      if (node !== null) boxes.push({ node, box: node as unknown as SplitElement, header });
    }
    if (panel === null && boxes.length === 0) return;
    const refresh = (): void => {
      statePaneRoom();
      for (const { box, header } of boxes) markScrollerClip(box, header());
    };
    // An observer callback may not write sizes itself: Chromium reports a resize loop as
    // a page error where hiding a pane also shrinks the floating panel, and a scene fails
    // on any page error it collects. One animation frame later is also the coalescing the
    // scroll path needs, since the channel composer's lift lands on the panel as a style
    // while the channel scrolls at its foot.
    let queued = false;
    const schedule = (): void => {
      if (queued) return;
      queued = true;
      const frame = (globalThis as { requestAnimationFrame?: (cb: () => void) => void }).requestAnimationFrame;
      if (typeof frame === "function") frame(() => { queued = false; observeSizes(); refresh(); });
      else { queued = false; refresh(); }
    };
    const observeSizes = (): void => {
      if (sizeObserver === null || panel === null) return;
      sizeObserver.observe(panel);
      for (const child of Array.from((panel as unknown as SplitElement).children ?? [])) sizeObserver.observe(child);
      for (const { box } of boxes) {
        for (const child of Array.from(box.children ?? [])) sizeObserver.observe(child);
      }
    };
    refresh();
    for (const { node, box, header } of boxes) listen(node, "scroll", (() => markScrollerClip(box, header())) as never);
    // A pane holding the focus keeps its room, so taking the focus is a room change too.
    if (panel !== null) listen(panel, "focusin", refresh as never);
    if (clipsWatched) return;
    clipsWatched = true;
    const globals = globalThis as unknown as {
      ResizeObserver?: new (cb: () => void) => { observe(target: unknown): void };
      MutationObserver?: new (cb: () => void) => { observe(target: unknown, options: unknown): void };
      addEventListener?: (type: string, handler: () => void) => void;
    };
    globals.addEventListener?.("resize", schedule);
    try {
      if (typeof globals.ResizeObserver === "function") {
        sizeObserver = new globals.ResizeObserver(schedule);
        observeSizes();
      }
    } catch {
      sizeObserver = null;
    }
    try {
      if (panel !== null && typeof globals.MutationObserver === "function") {
        new globals.MutationObserver(schedule).observe(panel, {
          childList: true, subtree: true, characterData: true,
          attributes: true,
          attributeFilter: ["open", "hidden", "class", "style", "data-sheet", "data-timeline-size", "data-collapsed", "data-composing", "data-reading-block"],
        });
      }
    } catch {
      // No mutation observer in this host: sizes, resizes and scrolls still keep it current.
    }
  }

  /** Whether a press lands on the fold-all toggle, which keeps its own click and never drags. */
  function onToggle(target: unknown): boolean {
    const node = target as SplitElement | null;
    if (node === null || typeof node.closest !== "function") return false;
    try {
      return node.closest(".discuss-toggle") !== null;
    } catch {
      return false;
    }
  }

  /**
   * Composing (`data-composing` on the panel while the follow-up composer holds the focus): on a
   * phone the stylesheet sets the Summarize bar aside then. The mark goes when the focus leaves
   * the composer, but never in the middle of a press: a tap elsewhere in the panel takes the
   * focus on its pointerdown, and the bar coming back right then would move the panes' feet
   * under that pointer before its pointerup, so the press would end on something else. So a
   * press in progress finishes first, then the mark goes.
   */
  function mountComposing(listen: (el: HTMLElement, type: string, handler: (event: never) => void) => void): void {
    const panel = deps.maybe("discuss-panel");
    if (panel === null) return;
    const inComposer = (target: unknown): boolean => {
      const node = target as SplitElement | null;
      if (node === null || typeof node.closest !== "function") return false;
      try {
        return node.closest(".discuss-compose") !== null;
      } catch {
        return false;
      }
    };
    let pressing = false;
    let leaving = false;
    const mark = (on: boolean): void => {
      if (on) panel.setAttribute("data-composing", "true");
      else panel.removeAttribute("data-composing");
    };
    listen(panel, "focusin", ((event: FocusEvent) => {
      if (inComposer(event.target)) {
        leaving = false;
        mark(true);
      }
    }) as never);
    listen(panel, "focusout", ((event: FocusEvent) => {
      if (!inComposer(event.target) || inComposer(event.relatedTarget)) return;
      if (pressing) leaving = true;
      else mark(false);
    }) as never);
    listen(panel, "pointerdown", (() => {
      pressing = true;
    }) as never);
    const release = (): void => {
      if (!pressing) return;
      pressing = false;
      if (!leaving) return;
      leaving = false;
      // After this press's click has run (it is dispatched right after pointerup).
      setTimeout(() => {
        const active = (globalThis as { document?: { activeElement?: unknown } }).document?.activeElement;
        if (!inComposer(active)) mark(false);
      }, 0);
    };
    const root = (globalThis as unknown as { document?: HTMLElement }).document;
    if (root !== undefined && typeof (root as { addEventListener?: unknown }).addEventListener === "function") {
      listen(root, "pointerup", release as never);
      listen(root, "pointercancel", release as never);
    }
  }

  function mount(listen: (el: HTMLElement, type: string, handler: (event: never) => void) => void): void {
    mountComposing(listen);
    watchLatest();
    watchPaneRoomAndClips(listen);
    const head = deps.maybe("discuss-timeline-head");
    const fold = deps.maybe("discuss-timeline-fold");
    const grip = deps.maybe("discuss-split");
    let swallowClick = false;
    if (fold !== null) {
      listen(fold, "click", ((event: Event) => {
        if (swallowClick) {
          swallowClick = false;
          if (typeof event.preventDefault === "function") event.preventDefault();
          return;
        }
        setCollapsed(!folded, true);
      }) as never);
    }
    if (head !== null) {
      listen(head, "pointerdown", ((event: PointerEvent) => {
        swallowClick = false;
        if (onToggle(event.target)) return;
        const box = el("discuss-timeline");
        const { max } = measuredMax();
        const startPx = bodyHeight();
        drag = { startY: event.clientY, startPx, startScroll: box?.scrollTop ?? 0, max, moved: false, wasFolded: folded, px: startPx };
      }) as never);
      listen(head, "pointermove", ((event: PointerEvent) => {
        if (drag === null) return;
        const dy = drag.startY - event.clientY;
        if (!drag.moved && Math.abs(dy) < TIMELINE_DRAG_SLOP_PX) return;
        if (!drag.moved) {
          drag.moved = true;
          const holder = head as unknown as SplitElement;
          if (typeof holder.setPointerCapture === "function" && event.pointerId !== undefined) {
            try {
              holder.setPointerCapture(event.pointerId);
            } catch {
              // No pointer to hold: move/up on the header still follow.
            }
          }
          if (folded) setCollapsed(false, false);
        }
        if (typeof event.preventDefault === "function") event.preventDefault();
        const px = Math.max(0, Math.min(drag.max, drag.startPx + dy));
        drag.px = px;
        // Follow the pointer exactly while dragging (below the floor too, so a drag toward
        // collapse is seen); the floor and the collapse are decided on release.
        setVar(Math.max(1, px));
        // The timeline's top edge moves with the boundary: keep its rows where they stand.
        const box = el("discuss-timeline");
        if (box !== null) box.scrollTop = Math.max(0, drag.startScroll - (px - drag.startPx));
        stateGrip();
      }) as never);
      const end = (): void => {
        if (drag === null) return;
        const was = drag;
        drag = null;
        if (!was.moved) return;
        swallowClick = true;
        const released = releasedTimeline(was.px);
        if (released.collapsed) {
          setHeight(kept, false);
          setCollapsed(true, true);
        } else {
          setHeight(released.height, true);
          setCollapsed(false, true);
        }
      };
      listen(head, "pointerup", end as never);
      listen(head, "pointercancel", end as never);
      listen(head, "dblclick", ((event: Event) => {
        if (onToggle(event.target)) return;
        setHeight(null, true);
        setCollapsed(false, true);
      }) as never);
    }
    if (grip !== null) {
      listen(grip, "keydown", ((event: KeyboardEvent) => {
        const { max, room } = measuredMax();
        // Steps go from the kept height (the layout may round the pane a pixel or two under
        // it), so Down then Up comes back to exactly where it was.
        const act = timelineKeyAct(event.key, folded ? 0 : (kept ?? bodyHeight()), max, room);
        if (act === null) return;
        if (typeof event.preventDefault === "function") event.preventDefault();
        if (act.kind === "toggle") {
          setCollapsed(!folded, true);
          return;
        }
        setHeight(act.px, true);
        if (folded) setCollapsed(false, true);
      }) as never);
    }
  }

  return {
    applyStored,
    height: () => kept,
    collapsed: () => folded,
    setHeight,
    setCollapsed,
    drawHead,
    holdTimelineRow,
    showLatest,
    restate,
    forget(): void {
      drawnScope = null;
      headScope = null;
      headRows = 0;
      headSummaries = 0;
      seenSummaries.clear();
      latestShown = null;
      latestAligned = null;
      bottomOnExpand = false;
      drag = null;
      currentHeadPx = null;
      latestNaturalPx = null;
      drawHeadText();
      const section = el("discuss-timeline-section");
      if (section !== null) section.hidden = true;
      // A fold nobody chose stood only because a Latest pair had the
      // room; with no pair, the default it came from no longer holds.
      restate();
    },
    stateRoom: statePaneRoom,
    mount,
  };
}
