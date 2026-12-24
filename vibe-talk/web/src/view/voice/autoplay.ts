// Autoplay (`#886 voice-page-autoplay`; `#624 voice-page-modularity`, an owner from the start): a read heard
// to its end goes on to another unread message in the order of the view it was read in, the way the owner works
// through a channel by ear. `#3220 vibe-talk-reverse-autoplay` gives that sweep a direction, because catching
// up isn't always chronological — the owner reads a few recent messages, then wants the older unread behind
// them, newest first. The control is therefore one three-way toggle (off, forward, reverse), and only the
// sweep reverses: each message is still read forwards from its top, so the sentence light, the follow scroll,
// the arrows and the archive at the end behave exactly as they do in forward. When a sweep runs out with unread
// still standing the other way, a banner at the foot of the screen offers the turn in one click, which switches
// the mode and keeps playing. Off by default and kept on this device. Its toggle at the read strip's left and
// its line in the action menu say the same state. A read stopped, hung up on or replaced never ends, so it never
// goes on and raises no banner; a read the reader starts goes on from where it is. Reading, marking read, the
// panes and their rows are the page's. `#2623 vibe-talk-autoplay-back-to-previous-message`: the reads autoplay
// went on from are kept on a short trail (`rememberFinished`/`takePrevious`), so the reader's Back at the next
// read's first chunk can rejoin the last one at its last chunk, as one connected stream, whichever way the
// sweep was running when it got there.

import type { AutoplayMode } from "../../core/settings/index.ts";
import { cardRootOf } from "../channel/index.ts";
import type { ElementById } from "../dom/index.ts";

/**
 * `#3220`. What each control says in each state. A mode switcher names the mode it stands in
 * (`#1399 toggle-labels-active-style` leaves those alone while fixing the on/off labels), and the
 * arrow is the direction down or up the list, so the strip's button reads at a glance in the
 * 48px box a phone gives it. The full name and the tooltip spell out what a press does next.
 */
const AUTOPLAY_WORDS = Object.freeze({ off: "Autoplay", forward: "Autoplay ↓", reverse: "Autoplay ↑" } as const);
const AUTOPLAY_STRIP_WORDS = Object.freeze({ off: "Auto", forward: "Auto ↓", reverse: "Auto ↑" } as const);
const AUTOPLAY_NAMES = Object.freeze({
  off: "Autoplay: off",
  forward: "Autoplay: forward, reading the next unread message below",
  reverse: "Autoplay: reverse, reading the nearest unread message above",
} as const);
const AUTOPLAY_TITLES = Object.freeze({
  off: "Autoplay off. Press to read the next unread message below when one ends",
  forward: "Autoplay forward: when a message ends, read the next unread one below it. Press for reverse",
  reverse: "Autoplay reverse: when a message ends, read the nearest unread one above it. Press for off",
} as const);
/** `#3220`. The toggle's cycle, so one press from off always gives the familiar forward sweep. */
const AUTOPLAY_CYCLE = Object.freeze({ off: "forward", forward: "reverse", reverse: "off" } as const);

/** `#3220`. A direction a sweep can run in, which is a mode that isn't off. */
type Sweep = Exclude<AutoplayMode, "off">;

/**
 * `#2623 vibe-talk-autoplay-back-to-previous-message`. How many finished reads the
 * autoplay trail keeps for Back to walk through: a short walk back over what was
 * just heard, not the sitting's whole history. Each entry is a read's message ids
 * and a segment number, so the cap costs little whatever it is.
 */
const AUTOPLAY_HISTORY_LIMIT = 10;

/**
 * `#2623`. Where a finished read ended, as the read itself names it: its final
 * segment's `part` and `block` (a cloud read), or its final `chunk` (the device
 * voice). Back restarts the read there, so the previous message is rejoined at
 * its last chunk, as one connected stream.
 */
export interface AutoplayResume {
  readonly part: number;
  readonly block: number | null;
  readonly chunk: number | null;
  /** `#3239`: where its last sentence begins, so Back lands on that sentence. */
  readonly heardMs?: number;
}

/** `#2623`. One finished read on the trail: the messages it read (`parts`, as the read named them) and where it ended. */
export interface AutoplayTrailEntry {
  readonly parts: readonly string[];
  readonly at: AutoplayResume;
}

export interface AutoplayDependencies<Pane> {
  byId<K extends keyof ElementById>(id: K): ElementById[K];
  /** The mode kept on this device, and keeping the choice. */
  stored(): AutoplayMode;
  keep(mode: AutoplayMode): void;
  /** The lists a read can be in, the one the reader is working in first. */
  panes(): readonly Pane[];
  /** The rows `pane` shows, in its order. */
  paneRows(pane: Pane): HTMLElement[];
  /** The message ids `row` stands for (none for a card). */
  idsOf(row: HTMLElement): string[];
  /** Whether the message `row` stands for is read, by the rule both read modes share. */
  rowIsRead(row: HTMLElement): boolean;
  /**
   * `#3327`: own unread ids in a row, and whether anything else can be read.
   * `#3416`: an archived root's unread replies are readable too, and `leaving`
   * names the parts just heard, so the row they stand in can still offer the
   * thread (or a grouped row's rest) they weren't.
   */
  autoplayRow?(row: HTMLElement, leaving?: readonly string[]): { own: string[]; readable: boolean };
  markOwnRead?(ids: string[]): void;
  /** The row of `pane` for the message or card `id` as the list is now, or null. */
  paneRowFor(pane: Pane, id: string, card: boolean): HTMLElement | null;
  /**
   * Read `row` aloud: a message row, or a card by its thread's first message.
   * `advance` is true only where autoplay goes on to it (`#2721`): an advance
   * landing places the message top at the top of the visible area, never
   * centred; a read the reader starts is no advance and lands as it always has.
   * A reverse advance lands the same way (`#3220`), because the message is read
   * forwards from its first sentence whichever way the sweep reached it.
   * `#3416`: `hold` cues the read held, as a jump made while held does (`#434`),
   * and a row whose thread has to open first answers with a promise of whether
   * a read started there, so the caller keeps the media keys through the opening.
   */
  read(row: HTMLElement, advance?: boolean, hold?: boolean): boolean | Promise<boolean> | void;
  /** Say `text` on the status line. */
  setStatus(text: string): void;
}

export interface Autoplay {
  /** The mode in force. */
  mode(): AutoplayMode;
  /** Choose a mode, keep it, and take down any turn still on offer. */
  setMode(mode: AutoplayMode): void;
  /** `#3220`. The three-way toggle's press: off, forward, reverse, off again. */
  cycle(): void;
  /** State the choice on the strip's toggle, the menu's item and the banner. */
  render(): void;
  /**
   * A read of `parts` heard to its end, asked BEFORE its messages are marked read (which can redraw the list
   * without them): null where autoplay is off or the read was halted; else what to do once the read's archive
   * (`archived`) is under way, answering whether it started a read. That's the nearest unread row the sweep's
   * way (`#3220`: below in forward, above in reverse), or — the sweep run out with unread still standing the
   * other way — the banner offering the turn, raised at once rather than behind the archive's write. Nothing
   * unread either way says so on the status line, once the archive's own lines are said.
   */
  nextAfter(parts: readonly string[]): ((archived: Promise<unknown>) => boolean | Promise<boolean>) | null;
  /**
   * `#3220`. The banner's one click: switch to the mode it offers and keep playing from the nearest
   * unread message that way, measured again now. Nothing on offer, or nothing left that way, and it
   * reads nothing and takes the banner down.
   */
  goOtherWay(): void;
  /** `#3220`. The banner's ×: no turn, and nothing else changes. */
  dismissTurn(): void;
  /** `#3220`. A fresh read started, so an offer about the sweep before it no longer means anything. */
  readStarted(): void;
  /** The read of message `id`, in progress, goes on to nothing when it ends (Hang up); null forgets a halt (Stop). */
  halt(id: string | null): void;
  /**
   * `#2623`. A read of `parts` heard to its end, ending at `at`: put it on the
   * trail Back walks, newest last, the oldest dropped past
   * `AUTOPLAY_HISTORY_LIMIT`. Only an advance leaves a trail — the caller calls
   * this where autoplay goes on — and with autoplay off nothing is kept.
   */
  rememberFinished(parts: readonly string[], at: AutoplayResume): void;
  /**
   * `#2623`. Take the newest read off the trail for Back to land on, or null
   * where the trail is empty (Back then keeps its old meaning: the read it is
   * in starts again). Taking is the landing's own act: a later Back takes the
   * next one back, so the walk runs newest to oldest.
   */
  takePrevious(): AutoplayTrailEntry | null;
  /** `#3239`: remember where Back left, so Forward returns there. */
  rememberForward(parts: readonly string[], at: AutoplayResume): void;
  takeForward(): AutoplayTrailEntry | null;
  /**
   * #3416 reverse-autoplay-unread. Back at the top in reverse: read the nearest unread row above `parts`, from its
   * top, marking nothing the reader heard read (the owner's own unread it skips still goes
   * read, `#3327`), and held where the read it leaves is held (`#434`). True in reverse even
   * with nothing above, so Back never falls through to the archived trail; false outside
   * reverse, and false where no pane holds the read at all, where `#2623` stands.
   */
  previousUnread(parts: readonly string[], hold?: boolean): boolean;
}

/**
 * `#3220`. The turn the banner is offering: the pane the sweep ran out in, the read it ran out on,
 * the mode a click switches to, how much stood that way when the sweep ended, and the nearest of it
 * by name. The name is what makes the click work under Hide read, where the finished row itself is
 * no longer drawn and there's nothing left to measure from.
 */
interface TurnOffer<Pane> {
  readonly pane: Pane;
  readonly parts: readonly string[];
  readonly to: Sweep;
  readonly count: number;
  readonly id: string;
  readonly card: boolean;
}

/** Off unless the device kept a direction. */
export function createAutoplay<Pane>(deps: AutoplayDependencies<Pane>): Autoplay {
  // Read on first use, and held: a browser that will not keep the choice still gets it for this page.
  let chosen: AutoplayMode | null = null;
  const mode = (): AutoplayMode => (chosen === null ? (chosen = deps.stored()) : chosen);
  let halted: string | null = null;
  // `#3220`: the offer standing in the banner, if any. It doesn't expire, because the reader who
  // was driving, or who set the phone down, is exactly the one who wants it still there; the ×, a
  // mode change and the next read are what take it down.
  let offer: TurnOffer<Pane> | null = null;
  // `#2623`: the finished reads Back can walk, oldest first. It outlives any one
  // read (that is its point), and nothing but Back and the cap shortens it: a
  // read the reader starts goes on from where it is (`#886`), over the same trail.
  const trail: AutoplayTrailEntry[] = [];
  const forward: AutoplayTrailEntry[] = [];

  /** Write `value` on `node` as `name`, where it isn't already there. */
  const state = (node: HTMLElement, name: string, value: string): void => {
    if (node.getAttribute(name) !== value) node.setAttribute(name, value);
  };

  function render(): void {
    const now = mode();
    // Pressed says a sweep is running at all, which is what the shared active style has always
    // carried; the arrow and `data-autoplay` say which way, and the name says it in words.
    const pressed = now === "off" ? "false" : "true";
    const toggle = deps.byId("read-autoplay");
    state(toggle, "aria-pressed", pressed);
    state(toggle, "data-autoplay", now);
    state(toggle, "aria-label", AUTOPLAY_NAMES[now]);
    toggle.title = AUTOPLAY_TITLES[now];
    if (toggle.textContent !== AUTOPLAY_STRIP_WORDS[now]) toggle.textContent = AUTOPLAY_STRIP_WORDS[now];
    deps.byId("autoplay-toggle-label").textContent = AUTOPLAY_WORDS[now];
    const menuToggle = deps.byId("autoplay-toggle");
    if (menuToggle) {
      state(menuToggle, "aria-pressed", pressed);
      state(menuToggle, "data-autoplay", now);
      state(menuToggle, "aria-label", AUTOPLAY_NAMES[now]);
      menuToggle.title = AUTOPLAY_TITLES[now];
    }
    renderTurn();
  }

  /**
   * `#3220`. The banner at the foot of the screen, or nothing where no turn is on offer. The whole
   * banner but its × is the one click, so it doesn't matter where the thumb lands; its words are the
   * act first and the reason under it, with the count the reader is deciding on.
   */
  function renderTurn(): void {
    const banner = deps.byId("autoplay-turn");
    banner.hidden = offer === null;
    if (offer === null) return;
    const backwards = offer.to === "reverse";
    deps.byId("autoplay-turn-title").textContent = backwards ? "↑ Play backwards" : "↓ Play forwards";
    deps.byId("autoplay-turn-words").textContent = backwards
      ? `Nothing unread below · ${offer.count} unread above`
      : `Nothing unread above · ${offer.count} unread below`;
    state(deps.byId("autoplay-turn-go"), "aria-label", backwards
      ? `Nothing unread below. Switch to reverse autoplay and keep playing, ${offer.count} unread above`
      : `Nothing unread above. Switch to forward autoplay and keep playing, ${offer.count} unread below`);
  }

  /** `#3220`. Take the banner down, where one stands. */
  function clearTurn(): void {
    if (offer === null) return;
    offer = null;
    renderTurn();
  }

  /**
   * Whether `row` is the row read as `parts`: by its id, as one of the messages it stands for, or, a card, by its
   * thread's first message, which is what a card reads (its own id is the thread's, which a chat service may give
   * in another form than the message's).
   */
  const holds = (row: HTMLElement, parts: readonly string[]): boolean => {
    if (row.getAttribute("data-id") === parts[0] || deps.idsOf(row).some((id) => parts.includes(id))) return true;
    const root = row.hasAttribute("data-card") ? cardRootOf(row) : null;
    return root !== null && parts.includes(String(root.id));
  };

  /**
   * `#3220`. The unread rows a sweep running `way` from `at` still has, nearest first, so the first
   * is what it reads next and the length is what the banner counts. The row just heard is never one
   * of them — `nextAfter` asks it separately, for work the read wasn't (`#3416`) — which matters
   * here: this is asked before its archive, so it still looks unread. A card,
   * which holds no message, is unread while it says its thread has unread replies, as the n key
   * reads it, and the list's own order is the direction — newest at the foot, so forward runs down
   * it and reverse runs up it into older messages.
   */
  const stillUnread = (row: HTMLElement, parts: readonly string[]): boolean => !holds(row, parts) &&
    (row.hasAttribute("data-card") ? !row.hasAttribute("data-thread-read") : !deps.rowIsRead(row)) &&
    (deps.autoplayRow ? deps.autoplayRow(row).readable : true);
  const sweepFrom = (rows: readonly HTMLElement[], at: number, way: Sweep, parts: readonly string[]): HTMLElement[] =>
    (way === "forward" ? rows.slice(at + 1) : rows.slice(0, at).reverse()).filter((row) => stillUnread(row, parts));

  /** `#3327`: the owner's own unread among `rows`, the read standing in one of them left out of its own row. */
  const ownIn = (rows: readonly HTMLElement[], parts: readonly string[]): string[] => deps.autoplayRow
    ? [...new Set(rows.flatMap((row) => deps.autoplayRow!(row, holds(row, parts) ? parts : undefined).own))] : [];
  const markOwnIn = (rows: readonly HTMLElement[], parts: readonly string[]): void => {
    const own = ownIn(rows, parts);
    if (own.length > 0) deps.markOwnRead?.(own);
  };

  /**
   * `#3416`: read `row` as an advance, found again first — marking the owner's own read, or
   * archiving what just finished, may have drawn the list again. False where the row has gone
   * or the page says nothing started; a promise of that where a thread opens first.
   */
  const readAdvance = (pane: Pane, row: HTMLElement, hold = false): boolean | Promise<boolean> => {
    const found = deps.paneRowFor(pane, row.getAttribute("data-id") || "", row.hasAttribute("data-card")) ||
      (row.isConnected ? row : null);
    if (found === null) return false;
    const started = deps.read(found, true, hold);
    return started instanceof Promise ? started.then((read) => read !== false) : started !== false;
  };

  function setMode(wanted: AutoplayMode): void {
    chosen = wanted === "forward" || wanted === "reverse" ? wanted : "off";
    deps.keep(chosen);
    // `#3220`: an offer was about the sweep that just ended, and choosing a mode by hand answers it.
    offer = null;
    render();
  }

  return {
    mode,
    setMode,
    cycle() {
      setMode(AUTOPLAY_CYCLE[mode()]);
    },
    render,
    nextAfter(parts) {
      const wasHalted = halted !== null && halted === parts[0];
      halted = null;
      const way = mode();
      if (way === "off" || wasHalted || parts.length === 0) return null;
      for (const pane of deps.panes()) {
        const rows = deps.paneRows(pane);
        const at = rows.findIndex((row) => holds(row, parts));
        if (at < 0) continue;
        const own = ownIn(rows, parts);
        const markOwn = () => { if (own.length > 0) deps.markOwnRead?.(own); };
        // `#3416`: the row just heard comes first where it still holds unread work the
        // read wasn't — a root's thread, above all, or a grouped row's rest. Asking only
        // the rows either side of it skipped those replies and could call the sweep done
        // while they stood unread in the row itself.
        const here = deps.autoplayRow && deps.autoplayRow(rows[at]!, parts).readable ? rows[at] : undefined;
        const next = here ?? sweepFrom(rows, at, way, parts)[0];
        if (!next) {
          // `#3220`. The sweep has run out, and the same question the other way is the whole feature:
          // older unread behind a forward sweep through recent messages, or newer unread below a
          // reverse sweep that reached the oldest of them (they may have arrived while it ran). The
          // banner goes up at once, not behind the archive's write to the server, because the owner
          // asked to turn with one quick click and a slow write would hide the offer until it landed.
          const to: Sweep = way === "forward" ? "reverse" : "forward";
          const other = sweepFrom(rows, at, to, parts);
          const nearest = other[0];
          if (nearest) {
            const standing: TurnOffer<Pane> = {
              pane, parts: [...parts], to, count: other.length,
              id: nearest.getAttribute("data-id") || "", card: nearest.hasAttribute("data-card"),
            };
            return () => {
              markOwn();
              offer = standing;
              // The banner stands where the status pill stands, and it's the news: the archive's
              // routine line gives way rather than cover the one click for its six seconds.
              deps.setStatus("");
              renderTurn();
              return false;
            };
          }
          // After the archive's own lines ("1 message marked as dealt with"), or they would say over it at once.
          return (archived) => {
            markOwn();
            void archived.then(() => deps.setStatus(
              way === "forward" ? "Autoplay: nothing unread below." : "Autoplay: nothing unread above."));
            return false;
          };
        }
        return () => {
          markOwn();
          clearTurn();
          return readAdvance(pane, next);
        };
      }
      return null;
    },
    goOtherWay() {
      const standing = offer;
      if (standing === null) return;
      // Measured again at the click, because the list may have been redrawn, refreshed or read in
      // between. Under Hide read the finished row isn't drawn at all, so there's nothing to measure
      // from and the row the offer named stands, while it's still there and still unread.
      const rows = deps.paneRows(standing.pane);
      const at = rows.findIndex((row) => holds(row, standing.parts));
      const named = at < 0 ? deps.paneRowFor(standing.pane, standing.id, standing.card) : null;
      const row = at >= 0
        ? sweepFrom(rows, at, standing.to, standing.parts)[0] ?? null
        : named !== null && stillUnread(named, standing.parts) ? named : null;
      clearTurn();
      if (row === null) return;
      if (at >= 0) markOwnIn(rows, standing.parts);
      // The mode first, so the strip already says which way the sweep runs when this read starts, and
      // the read after it goes on the new way without another press.
      setMode(standing.to);
      void readAdvance(standing.pane, row);
    },
    dismissTurn: clearTurn,
    readStarted() {
      clearTurn();
      // `#3325`: a fresh or autoplay read ends Back's redo. Otherwise Next
      // at its end could revert a persistent reverse sweep to stale work.
      forward.length = 0;
    },
    halt(id) {
      halted = id;
    },
    rememberFinished(parts, at) {
      // `#3239`: the trail is what was read, autoplay or not.
      if (parts.length === 0) return;
      if (trail.length > 0 && trail[trail.length - 1]!.parts.join(" ") === parts.join(" ")) return;
      const whole = (value: number | null) => (value === null ? null : Math.max(0, Math.floor(value) || 0));
      trail.push({
        parts: [...parts],
        at: { part: Math.max(0, Math.floor(at.part) || 0), block: whole(at.block), chunk: whole(at.chunk), heardMs: Math.max(0, at.heardMs || 0) },
      });
      if (trail.length > AUTOPLAY_HISTORY_LIMIT) trail.splice(0, trail.length - AUTOPLAY_HISTORY_LIMIT);
    },
    takePrevious() {
      return trail.pop() ?? null;
    },
    rememberForward(parts, at) {
      if (parts.length === 0) return;
      forward.push({ parts: [...parts], at });
      if (forward.length > AUTOPLAY_HISTORY_LIMIT) forward.splice(0, forward.length - AUTOPLAY_HISTORY_LIMIT);
    },
    takeForward() {
      return forward.pop() ?? null;
    },
    previousUnread(parts, hold = false) {
      if (mode() !== "reverse" || parts.length === 0) return false;
      for (const pane of deps.panes()) {
        const rows = deps.paneRows(pane);
        const at = rows.findIndex((row) => holds(row, parts));
        if (at < 0) continue;
        const previous = sweepFrom(rows, at, "reverse", parts)[0];
        // `#3327` whole: Back marks the owner's own unread it skips, as a natural finish does.
        markOwnIn(rows, parts);
        if (previous) { clearTurn(); void readAdvance(pane, previous, hold); }
        return true;
      }
      // `#3416`: no pane holds the read — a search-hidden row, say — so the sweep can't
      // measure from it. Back keeps its old meaning there rather than doing nothing.
      return false;
    },
  };
}

// What the page and the tests use of it.
export { AUTOPLAY_WORDS, AUTOPLAY_HISTORY_LIMIT };
