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
// goes on and raises no banner; a read the reader starts goes on from where it is. `#3416`: a thread autoplay
// itself opens is a diversion, not a new sweep — its unread replies are heard as one unit, in their own order,
// and then the sweep comes back to the root or card it left from and carries on the same way, so no banner or
// status line is ever measured over the thread alone. A thread the reader opened by hand keeps its pane-scoped
// sweep, because that read did not divert anything. Reading, marking read, the panes and their rows are the
// page's. `#2623 vibe-talk-autoplay-back-to-previous-message`: the reads autoplay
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

/**
 * `#3416`. What reading one row did, where a plain whether isn't enough: `thread` names a thread the page
 * opened for the row, and `empty` says that thread, once drawn, held nothing unread that wasn't the owner's
 * own — replies reported unread can arrive read, or turn out to be the owner's. An empty opening is the one
 * failure the sweep moves past, because the reader did nothing to interrupt it; a read that didn't start for
 * any other reason (the channel changed, another read took the floor) leaves the sweep where the reader put it.
 */
export interface AutoplayReadOutcome {
  readonly started: boolean;
  readonly thread?: string;
  readonly empty?: boolean;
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
   * thread (or a grouped row's rest) they weren't. `thread` names the thread
   * reading the row would open, where the row holds nothing to read directly,
   * so a sweep that already found that thread empty doesn't open it again.
   */
  autoplayRow?(row: HTMLElement, leaving?: readonly string[]): { own: string[]; readable: boolean; thread?: string | null };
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
   * and a row whose thread has to open first answers with a promise of what the
   * opening did ({@link AutoplayReadOutcome}), so the caller keeps the media keys
   * through the opening and the sweep knows where it has diverted to.
   */
  read(row: HTMLElement, advance?: boolean, hold?: boolean):
    boolean | AutoplayReadOutcome | Promise<boolean | AutoplayReadOutcome> | void;
  /**
   * `#3416`: whether `parts` stands in thread `thread` while that thread is still open. The sweep asks
   * before it treats a read as its own diversion, so a read the reader started somewhere else — a plain
   * message in the other column, say — is never finished as though it were the thread's.
   */
  inThread?(thread: string, parts: readonly string[]): boolean;
  /**
   * `#3416`: come back out of thread `thread`, which autoplay opened from `pane`, and draw that pane's list
   * again where opening the thread took it off the screen. False where the reader moved on while it closed
   * (another channel, another read, reading mode left), which stands the sweep down rather than fighting them.
   */
  leaveThread?(pane: Pane, thread: string): boolean | Promise<boolean>;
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

/** One row by name, so it can be found again in a list drawn since: its id, whether it's a card, and its messages. */
interface RowName {
  readonly id: string;
  readonly card: boolean;
  readonly ids: readonly string[];
}

/**
 * `#3416`. Where a sweep stands in a list: the pane, the rows as they stood when the sweep last saw the list,
 * and which of them it stands on. The whole order rides along, not just the row, because the row itself may not
 * be drawn when the sweep comes back — Hide read takes the finished row and the thread's root off the list, and
 * Fold read folds them into a run — while its neighbours say where between the rows still drawn it stood. What
 * is unread is never taken from here: the list as drawn now says that, so a message that arrived or was read
 * elsewhere while the sweep was away is counted as it stands.
 */
interface SweepPlace<Pane> {
  readonly pane: Pane;
  readonly order: readonly RowName[];
  readonly at: number;
}

/**
 * `#3220`. The turn the banner is offering: where the sweep ran out ({@link SweepPlace}, which is what makes
 * the click work under Hide read, where the finished row itself is no longer drawn), the mode a click switches
 * to, and how much stood that way when the sweep ended.
 */
interface TurnOffer<Pane> {
  readonly place: SweepPlace<Pane>;
  readonly to: Sweep;
  readonly count: number;
}

/**
 * `#3416`. A thread autoplay opened itself, and what it owes a return to: the root or card it left from, in
 * the list that held it, and the way the sweep was running when it diverted. One at a time is all there can
 * be, since a thread's own rows head no thread the sweep could open from inside it.
 */
interface Diversion<Pane> {
  readonly place: SweepPlace<Pane>;
  readonly thread: string;
  readonly way: Sweep;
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
  // `#3416`: the thread autoplay diverted into, if any. It stands only while the read is the sweep's own:
  // choosing a mode by hand, a halted read, and a read that turns out to stand somewhere else each drop it.
  let diversion: Diversion<Pane> | null = null;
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

  /** A list as the sweep finds it now, and where its place falls in it. */
  interface Measured {
    readonly rows: HTMLElement[];
    /** The row the sweep stands on, where the list still draws it. */
    readonly at: number | null;
    /** Where the rows below the place start, where the row itself isn't drawn. */
    readonly split: number;
  }

  const nameOf = (row: HTMLElement): RowName => ({
    id: row.getAttribute("data-id") || "", card: row.hasAttribute("data-card"), ids: deps.idsOf(row),
  });
  const placeOf = (pane: Pane, rows: readonly HTMLElement[], at: number): SweepPlace<Pane> =>
    ({ pane, order: rows.map(nameOf), at });
  // A card is its thread; a message row is found by its id or by any message it stood for, since a
  // redraw may group what it held differently from the draw the sweep remembered.
  const isNamed = (row: HTMLElement, name: RowName): boolean => row.hasAttribute("data-card") === name.card &&
    (name.card ? row.getAttribute("data-id") === name.id
      : (name.id !== "" && row.getAttribute("data-id") === name.id) || deps.idsOf(row).some((id) => name.ids.includes(id)));

  /**
   * `#3416`. Where `place` falls in its pane's list as drawn now. The row itself where it still stands;
   * else between the nearest remembered neighbours still drawn, which is the same place said by what
   * Hide read or Fold read left on the list. Rows that arrived where the missing row stood count as
   * below it, since what arrives is newer than the place the sweep left.
   */
  const measure = (place: SweepPlace<Pane>): Measured => {
    const rows = deps.paneRows(place.pane);
    const named = place.order[place.at];
    const at = named ? rows.findIndex((row) => isNamed(row, named)) : -1;
    if (at >= 0) return { rows, at, split: at + 1 };
    for (let before = place.at - 1; before >= 0; before -= 1) {
      const found = rows.findIndex((row) => isNamed(row, place.order[before]!));
      if (found >= 0) return { rows, at: null, split: found + 1 };
    }
    for (let after = place.at + 1; after < place.order.length; after += 1) {
      const found = rows.findIndex((row) => isNamed(row, place.order[after]!));
      if (found >= 0) return { rows, at: null, split: found };
    }
    // Nothing the sweep remembered is drawn any more, so its old position is all that's left to go on.
    return { rows, at: null, split: Math.min(rows.length, Math.max(0, place.at)) };
  };

  /**
   * `#3220`. Whether a row still holds unread work for the sweep. A card, which holds no message, is
   * unread while it says its thread has unread replies, as the n key reads it. `#3416`: `spent` names
   * the threads this run of the sweep already opened and found empty, so a count the page hasn't caught
   * up with yet can't send it back into the same thread or inflate the banner with it.
   */
  const stillUnread = (row: HTMLElement, spent?: ReadonlySet<string>): boolean => {
    // `#3469 system-messages-page`: the sweep steps over infrastructure in
    // both directions, and the turn banner doesn't count it, since both
    // read this one question. The work below would come back empty anyway —
    // direct work is `stillToDo`, and a card's thread fold answers nothing
    // for a system thread, which is the case worth naming because a card
    // always asks after its thread while a Main root asks only under its
    // unread chip. Said outright all the same, so no count the page hasn't
    // caught up with can send a sweep into a weekly envelope, and so a
    // system card doesn't walk the store for a pass it doesn't need.
    if (row.getAttribute("data-system") === "true") return false;
    if (row.hasAttribute("data-card") ? row.hasAttribute("data-thread-read") : deps.rowIsRead(row)) return false;
    if (!deps.autoplayRow) return true;
    const work = deps.autoplayRow(row);
    return work.readable && !(work.thread && spent?.has(work.thread));
  };

  /**
   * `#3220`. The unread rows a sweep running `way` from `measured` still has, nearest first, so the first
   * is what it reads next and the length is what the banner counts. The row it stands on is never one of
   * them — callers ask that row separately, for work the read wasn't (`#3416`) — which matters here: this
   * is asked before that read's archive, so the row still looks unread. The list's own order is the
   * direction — newest at the foot, so forward runs down it and reverse runs up it into older messages.
   */
  const sweepFrom = (measured: Measured, way: Sweep, spent?: ReadonlySet<string>): HTMLElement[] =>
    (way === "forward"
      ? measured.rows.slice(measured.at === null ? measured.split : measured.at + 1)
      : measured.rows.slice(0, measured.at === null ? measured.split : measured.at).reverse())
      .filter((row) => stillUnread(row, spent));

  /**
   * `#3416`: the row the sweep stands on, where it still holds unread work — a root's thread, above all,
   * or a grouped row's rest, or the second thread a grouped row heads once the sweep is back from the
   * first. `leaving` names the parts just heard, so that read isn't offered to itself again.
   */
  const workHere = (measured: Measured, leaving?: readonly string[], spent?: ReadonlySet<string>):
  HTMLElement | undefined => {
    if (measured.at === null || !deps.autoplayRow) return undefined;
    const row = measured.rows[measured.at]!;
    // `#3469`: a read the reader started by hand on a system row finishes
    // there, and the sweep carries on to the next ordinary unread rather
    // than finding work in the row it stands on. Stepping over infrastructure
    // means not choosing it, never stopping behind it.
    if (row.getAttribute("data-system") === "true") return undefined;
    const work = deps.autoplayRow(row, leaving);
    return work.readable && !(work.thread && spent?.has(work.thread)) ? row : undefined;
  };

  /** `#3327`: the owner's own unread among `rows`, the read standing in one of them left out of its own row. */
  const ownIn = (rows: readonly HTMLElement[], parts: readonly string[] = []): string[] => deps.autoplayRow
    ? [...new Set(rows.flatMap((row) =>
      deps.autoplayRow!(row, parts.length > 0 && holds(row, parts) ? parts : undefined).own))] : [];
  const markOwnIn = (rows: readonly HTMLElement[], parts: readonly string[] = []): void => {
    const own = ownIn(rows, parts);
    if (own.length > 0) deps.markOwnRead?.(own);
  };

  /**
   * `#3416`: read `row` as an advance, found again first — marking the owner's own read, or archiving what
   * just finished, may have drawn the list again. Nothing started where the row has gone; a promise of
   * what the opening did where a thread opens first.
   */
  const readAdvance = (pane: Pane, row: HTMLElement, hold = false):
  AutoplayReadOutcome | Promise<AutoplayReadOutcome> => {
    const found = deps.paneRowFor(pane, row.getAttribute("data-id") || "", row.hasAttribute("data-card")) ||
      (row.isConnected ? row : null);
    if (found === null) return { started: false };
    const asked = deps.read(found, true, hold);
    const outcome = (read: boolean | AutoplayReadOutcome | void): AutoplayReadOutcome =>
      read !== null && typeof read === "object" ? read : { started: read !== false };
    return asked instanceof Promise ? asked.then(outcome) : outcome(asked);
  };
  const startedOf = (outcome: AutoplayReadOutcome | Promise<AutoplayReadOutcome>): boolean | Promise<boolean> =>
    outcome instanceof Promise ? outcome.then((read) => read.started) : outcome.started;

  /**
   * `#3416`. The sweep has run out the way it was running, measured over the list it stands in — the list
   * it diverted from, where it diverted, never the thread alone. Unread still standing the other way
   * raises the banner at once, not behind an archive's write to the server, because the owner asked to
   * turn with one quick click and a slow write would hide the offer until it landed; nothing either way
   * says so once the archive's own lines are said, or they would say over it at once.
   */
  const runOut = (place: SweepPlace<Pane>, measured: Measured, way: Sweep,
    archived?: Promise<unknown>, spent?: ReadonlySet<string>,
    other = sweepFrom(measured, way === "forward" ? "reverse" : "forward", spent)): boolean => {
    if (other.length > 0) {
      offer = { place, to: way === "forward" ? "reverse" : "forward", count: other.length };
      // The banner stands where the status pill stands, and it's the news: the archive's
      // routine line gives way rather than cover the one click for its six seconds.
      deps.setStatus("");
      renderTurn();
      return false;
    }
    const say = () => deps.setStatus(
      way === "forward" ? "Autoplay: nothing unread below." : "Autoplay: nothing unread above.");
    if (archived) void archived.then(say); else say();
    return false;
  };

  /**
   * `#3416`. Come back out of `thread` to the list the sweep opened it from, then `act` there. Where the
   * reader moved on while the thread closed, or chose another mode meanwhile, the sweep stands down
   * instead: whatever they're doing now isn't its to interrupt.
   */
  const backFrom = (place: SweepPlace<Pane>, thread: string, way: Sweep,
    act: () => boolean | Promise<boolean>): boolean | Promise<boolean> => {
    const left = deps.leaveThread ? deps.leaveThread(place.pane, thread) : true;
    const go = (stood: boolean): boolean | Promise<boolean> => stood && mode() === way ? act() : false;
    return left instanceof Promise ? left.then(go) : go(left);
  };

  /**
   * `#3416`. Read `row` of the list the sweep stands in, and take responsibility for where that leaves it.
   * A thread the page opened becomes the sweep's diversion, so finishing the thread comes back here; a
   * thread that turned out to hold nothing is left again at once and the sweep carries on the same way,
   * to the next row or to the banner measured without it, rather than stopping inside a thread nobody
   * asked to be left in.
   */
  function readInList(place: SweepPlace<Pane>, rows: readonly HTMLElement[], row: HTMLElement, way: Sweep,
    hold: boolean, archived: Promise<unknown> | undefined, spent: Set<string>): boolean | Promise<boolean> {
    const at = rows.indexOf(row);
    const standing = at >= 0 ? placeOf(place.pane, rows, at) : place;
    const asked = readAdvance(place.pane, row, hold);
    const settled = (outcome: AutoplayReadOutcome): boolean | Promise<boolean> => {
      if (outcome.started) {
        diversion = outcome.thread ? { place: standing, thread: outcome.thread, way } : null;
        return true;
      }
      if (!outcome.empty || !outcome.thread || spent.has(outcome.thread)) return false;
      spent.add(outcome.thread);
      return backFrom(standing, outcome.thread, way, () => goOn(standing, way, hold, archived, spent));
    };
    return asked instanceof Promise ? asked.then(settled) : settled(asked);
  }

  /**
   * `#3416`. The list measured again, as it stands now, and the sweep carried on `way` from `place`: work
   * in the row it stands on first, then the nearest unread that way, then the banner or the status line
   * over what's actually left. Measuring again is the point — a thread can take a while to hear, and the
   * list behind it isn't the list the sweep left.
   */
  function goOn(place: SweepPlace<Pane>, way: Sweep, hold: boolean,
    archived: Promise<unknown> | undefined, spent: Set<string>): boolean | Promise<boolean> {
    const measured = measure(place);
    const next = workHere(measured, undefined, spent) ?? sweepFrom(measured, way, spent)[0];
    const other = next ? [] : sweepFrom(measured, way === "forward" ? "reverse" : "forward", spent);
    markOwnIn(measured.rows);
    clearTurn();
    return next ? readInList(place, measured.rows, next, way, hold, archived, spent)
      : runOut(place, measured, way, archived, spent, other);
  }

  /**
   * `#3416`: the diversion `parts` belongs to, where the read really is the sweep's own thread read. A read
   * the reader started somewhere else while a thread stood open drops the diversion, so its finish runs in
   * the list it's actually in.
   */
  const diversionFor = (parts: readonly string[], way: Sweep): Diversion<Pane> | null => {
    if (diversion === null) return null;
    if (diversion.way !== way || !deps.inThread?.(diversion.thread, parts)) diversion = null;
    return diversion;
  };

  function setMode(wanted: AutoplayMode): void {
    chosen = wanted === "forward" || wanted === "reverse" ? wanted : "off";
    deps.keep(chosen);
    // `#3220`: an offer was about the sweep that just ended, and choosing a mode by hand answers it.
    offer = null;
    // `#3416`: a mode chosen by hand starts its own sweep where the read stands, so no return is owed.
    diversion = null;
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
      if (way === "off" || wasHalted || parts.length === 0) {
        // `#3416`: a halted read ends no sweep, so it leaves no return standing either.
        if (wasHalted) diversion = null;
        return null;
      }
      const diverted = diversionFor(parts, way);
      for (const pane of deps.panes()) {
        const rows = deps.paneRows(pane);
        const at = rows.findIndex((row) => holds(row, parts));
        if (at < 0) continue;
        const own = ownIn(rows, parts);
        const markOwn = () => { if (own.length > 0) deps.markOwnRead?.(own); };
        const measured: Measured = { rows, at, split: at + 1 };
        if (diverted) {
          // `#3416`. Inside a thread autoplay opened, the thread is heard as one unit in its own
          // order, whichever way the sweep outside it runs: it was entered at its first unread reply,
          // so a reverse sweep that asked only above that reply called the thread finished with its
          // later replies still standing, and offered a turn that threw reverse away. What stands
          // above is heard too, from its earliest, where a jump inside the thread left some behind.
          const above = sweepFrom(measured, "reverse");
          const next = workHere(measured, parts) ?? sweepFrom(measured, "forward")[0] ?? above[above.length - 1];
          if (next) {
            return () => {
              markOwn();
              clearTurn();
              return startedOf(readAdvance(pane, next));
            };
          }
          // The thread is finished, so the sweep comes back to the root or card it left from and
          // carries on the same way from there, banner and all. Nothing is said about what is left
          // until the list behind the thread has been measured again.
          return (archived) => {
            markOwn();
            clearTurn();
            diversion = null;
            return backFrom(diverted.place, diverted.thread, way,
              () => goOn(diverted.place, way, false, archived, new Set()));
          };
        }
        const place = placeOf(pane, rows, at);
        // `#3416`: the row just heard comes first where it still holds unread work the
        // read wasn't — a root's thread, above all, or a grouped row's rest. Asking only
        // the rows either side of it skipped those replies and could call the sweep done
        // while they stood unread in the row itself.
        const next = workHere(measured, parts) ?? sweepFrom(measured, way)[0];
        if (!next) {
          // `#3220`. The sweep has run out, and the same question the other way is the whole feature:
          // older unread behind a forward sweep through recent messages, or newer unread below a
          // reverse sweep that reached the oldest of them (they may have arrived while it ran).
          const other = sweepFrom(measured, way === "forward" ? "reverse" : "forward");
          return (archived) => {
            markOwn();
            return runOut(place, measured, way, archived, undefined, other);
          };
        }
        return (archived) => {
          markOwn();
          clearTurn();
          return readInList(place, rows, next, way, false, archived, new Set());
        };
      }
      // No pane holds the read, diversion or not, so there's nothing to measure a sweep from.
      diversion = null;
      return null;
    },
    goOtherWay() {
      const standing = offer;
      if (standing === null) return;
      // Measured again at the click, because the list may have been redrawn, refreshed or read in
      // between. `#3416`: the place the offer kept says where the sweep ran out even where Hide read
      // no longer draws that row, so the turn reads the nearest unread that way as the list stands
      // now, and a thread it opens is the new sweep's diversion like any other.
      const measured = measure(standing.place);
      const row = sweepFrom(measured, standing.to)[0] ?? null;
      clearTurn();
      if (row === null) return;
      markOwnIn(measured.rows);
      // The mode first, so the strip already says which way the sweep runs when this read starts, and
      // the read after it goes on the new way without another press.
      setMode(standing.to);
      void readInList(standing.place, measured.rows, row, standing.to, false, undefined, new Set());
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
      const diverted = diversionFor(parts, "reverse");
      for (const pane of deps.panes()) {
        const rows = deps.paneRows(pane);
        const at = rows.findIndex((row) => holds(row, parts));
        if (at < 0) continue;
        const measured: Measured = { rows, at, split: at + 1 };
        const previous = sweepFrom(measured, "reverse")[0];
        // `#3327` whole: Back marks the owner's own unread it skips, as a natural finish does.
        markOwnIn(rows, parts);
        if (!diverted) {
          if (previous) {
            clearTurn();
            void readInList(placeOf(pane, rows, at), rows, previous, "reverse", hold, undefined, new Set());
          }
          return true;
        }
        // `#3416`. Back inside a thread autoplay opened: an unread reply above is the previous
        // unread, and where none stands the press comes back out of the thread to the older unread
        // in the list it was opened from, held where this read is held. Doing nothing at the first
        // reply broke the K-presses rule as soon as a thread intervened. The thread itself is not
        // the answer — Back marks nothing read, so it still stands unread in its root's row — unless
        // nothing older stands anywhere, where reopening it is the press staying put.
        clearTurn();
        if (previous) {
          void startedOf(readAdvance(pane, previous, hold));
          return true;
        }
        diversion = null;
        void backFrom(diverted.place, diverted.thread, "reverse", () => {
          const origin = measure(diverted.place);
          const older = sweepFrom(origin, "reverse")[0];
          const standing = older ? undefined : workHere(origin);
          markOwnIn(origin.rows);
          const row = older ?? standing;
          return row ? readInList(diverted.place, origin.rows, row, "reverse", hold, undefined, new Set())
            : runOut(diverted.place, origin, "reverse");
        });
        return true;
      }
      // `#3416`: no pane holds the read — a search-hidden row, say — so the sweep can't
      // measure from it. Back keeps its old meaning there rather than doing nothing.
      diversion = null;
      return false;
    },
  };
}

// What the page and the tests use of it.
export { AUTOPLAY_WORDS, AUTOPLAY_HISTORY_LIMIT };
