// One card highlighted (`#277 thread-card-focus`; `#624 voice-page-modularity`, moved from the
// legacy script): by channel, the thread whose card is highlighted for this session, how a card
// is drawn as it stands, and the cards' own acts — a press, the way in, and Esc putting it out.
// Entering a thread is not this owner's: `enterCard` only calls the page's entry acts, handed
// in, and marks the side column as entered from the cards through a handed-in act. Words, order
// and timing are as they were in the script.

import { bindingSentence, bindingText } from "../../present/rows/index.ts";
import type { CardBinding } from "../../present/rows/index.ts";
import { childByClass } from "../dom/index.ts";

/** A list the keys move through, as the lit cards read it (view/shell `KeyPane`). */
export interface LitCardPane {
  scroller(): HTMLElement;
}

/** What the lit cards ask of the page. */
export interface LitCardsDependencies {
  /** Whether the Threads view is up, where a press packs and unpacks instead of highlighting. */
  cardsCycle(): boolean;
  selectedChannelId(): unknown;
  leftById(id: string): HTMLElement;
  noteLinkedSelection(): void;
  rowShown(row: unknown): boolean;
  sidePane(): LitCardPane;
  channelPane(): LitCardPane;
  fitOverscroll(scroller: HTMLElement): void;
  /** Move the scroller by a measured delta, through the scroll owner (`#1251 scroll-single-owner`). */
  nudge(scroller: HTMLElement, delta: number): void;
  bringIntoView(pane: LitCardPane, row: HTMLElement): void;
  noteOverscrollReader(scroller: HTMLElement): void;
  sayRowShortcut(button: HTMLElement, className: string): void;
  // Entering a thread, the page's acts (`#1082` holds the entry itself).
  openThread(id: string, summary: unknown): unknown;
  openThreadFromList(id: string, summary: unknown): unknown;
  selectSideThread(id: string, summary: unknown): unknown;
  markSideFromCards(): void;
  threadListShown(): boolean;
  sideShowing(): boolean;
  focusList(pane: LitCardPane): void;
  columnLinksShown(): boolean;
  sideMode(): string;
  channelOnScreen(): boolean;
  sideColumnUp(): boolean;
  /** Whether the thread list is the layout, and whether the reader can see it (Transcripts covers it, `#3359`). */
  threadListOnScreen(): boolean;
  threadListInSight(): boolean;
  /** Whether Transcripts stands in the left column, hiding that column's lists (`#3359`). */
  transcriptsOpen(): boolean;
  inMainColumn<T>(act: () => T): T;
  selectionView(): string;
  pinsOnly(): boolean;
  paneFor(target: unknown): LitCardPane | null;
  /** Whether the keys are in the right column: Escape is that column's, as Back is (`#277`, `#3359`). */
  inSide(): boolean;
  nodeWithin(root: unknown, node: unknown): boolean;
  keyRow(target: unknown): HTMLElement | null;
  rowInView(pane: LitCardPane, row: HTMLElement): boolean;
}

/** The lit cards' questions and acts. */
export interface LitCards {
  litCard(): string | null;
  cardThread(row: HTMLElement): string;
  paintLitCard(row: HTMLElement, id: string): void;
  paintLitCards(): void;
  syncLitFlags(): void;
  toggleLitCard(id: string, row: HTMLElement): void;
  cardOpener(prefix: string, replies: string, unread: string, open: () => void, binding?: CardBinding | null, onUnread?: () => void): HTMLButtonElement;
  cardCountParts(prefix: string, replies: string, unread: string, empty?: string): Node[];
  bindingMarker(prefix: string, binding: CardBinding): HTMLSpanElement;
  paintBindingMarker(marker: HTMLSpanElement, binding: CardBinding): void;
  enterCard(id: string, summary: unknown, row: HTMLElement): unknown;
  cardRowOnRight(id: string | null): HTMLElement | null;
  litCardOnRight(): string | null;
  cardsOnScreen(): HTMLElement | null;
  cardForArrow(target: HTMLElement): HTMLElement | null;
  putOutLitCard(): boolean;
}

/** Make the lit cards: no card highlighted in any channel yet. */
export function createLitCards(deps: LitCardsDependencies): LitCards {
  /**
   * By channel, the thread whose card is highlighted, for this session.
   */
  const litCards = new Map<string, string>();

  /** The thread whose card is highlighted in the channel on screen, or null. */
  function litCard(): string | null {
    // `#440 thread-card-pack-toggle`. The Threads view highlights no card: a press there packs and unpacks.
    if (deps.cardsCycle()) return null;
    return litCards.get(String(deps.selectedChannelId())) || null;
  }

  /** The thread a card of either list stands for. */
  const cardThread = (row: HTMLElement): string =>
    String(row.getAttribute(row.hasAttribute("data-card") ? "data-id" : "data-context-id"));

  /**
   * Draw `row`, the card of thread `id`, highlighted or not: `data-highlighted` on it, which the stylesheet
   * draws, and its button saying whether the card is expanded. Written only where it changes.
   */
  function paintLitCard(row: HTMLElement, id: string): void {
    const lit = litCard() === id;
    if (row.hasAttribute("data-highlighted") !== lit) {
      if (lit) row.setAttribute("data-highlighted", "true");
      else row.removeAttribute("data-highlighted");
    }
    const button = childByClass(row, row.hasAttribute("data-card") ? "side-card" : "thread-open");
    // In the Threads view, whether the card is shown whole, unpacked or not (`#440 thread-card-pack-toggle`).
    const whole = deps.cardsCycle() && row.hasAttribute("data-card") ? row.getAttribute("data-card-state") !== "collapsed" : lit;
    const expanded = whole ? "true" : "false";
    if (button && button.getAttribute("aria-expanded") !== expanded) button.setAttribute("aria-expanded", expanded);
  }

  /**
   * `#2283 vibe-talk-root-has-rules`. A highlighted card standing in each list, named on
   * the list itself: the stylesheet dims every other card off this mark instead of
   * re-searching the list for the highlighted card on every toggle. Kept wherever the
   * cards' standing changes without a repaint — a search pass dressing them
   * `search-hidden` above all — so the mark never claims a grey-out no card earns.
   */
  function syncLitFlags(): void {
    for (const list of ["side-cards", "thread-list"]) {
      const host = deps.leftById(list);
      const standing = ([...host.children] as HTMLElement[]).some(
        (row) => row.hasAttribute("data-highlighted") && deps.rowShown(row),
      );
      host.toggleAttribute("data-lit", standing);
    }
  }

  /** Draw every card of both lists as the highlight now stands, and the links between the columns with it. */
  function paintLitCards(): void {
    for (const list of ["side-cards", "thread-list"]) {
      for (const row of [...deps.leftById(list).children] as HTMLElement[]) {
        if (row.hasAttribute("data-unpack-thread") || row.hasAttribute("data-main-row")) continue;
        paintLitCard(row, cardThread(row));
      }
    }
    syncLitFlags();
    deps.noteLinkedSelection();
  }

  /**
   * A press on card `row`, of thread `id`: highlighted, or put out when it is the one highlighted. The card
   * stays where it was on the screen, and is then shown whole where it fits: a card grown past the foot of
   * its list comes up as far as shows it, and one taking the highlight from a card above it does not jump
   * up as that one shrinks.
   */
  function toggleLitCard(id: string, row: HTMLElement): void {
    const channel = String(deps.selectedChannelId());
    if (litCards.get(channel) === id) litCards.delete(channel);
    else litCards.set(channel, id);
    const pane = row.parentNode === deps.leftById("side-cards") ? deps.sidePane() : deps.channelPane();
    const before = deps.rowShown(row) ? row.getBoundingClientRect().top : null;
    paintLitCards();
    if (before === null || !row.parentNode) return;
    // `#338 column-overscroll`. In the room past the right column's foot, the room is fitted to the card as it
    // now is before the card is put back: the last card put out would otherwise be held by the end of the list
    // the browser clamped to, and dropped by what it lost.
    deps.fitOverscroll(pane.scroller());
    deps.nudge(pane.scroller(), row.getBoundingClientRect().top - before);
    deps.bringIntoView(pane, row);
    deps.noteOverscrollReader(pane.scroller());
  }

  /**
   * A card's way into its thread: "3 replies · 2 unread", the owner's "N reply M unread" bit, a button of
   * its own beside the card's, which only highlights. Its parts are named for its list, by `prefix`:
   * "side-card" on the right, "thread-card" in the Threads list. With no count and nothing unread it says
   * "Open thread". A screen reader hears what it does, in the words it shows.
   */
  function cardOpener(prefix: string, replies: string, unread: string, open: () => void, binding: CardBinding | null = null, onUnread?: () => void): HTMLButtonElement {
    const parts = cardCountParts(prefix, replies, unread, "Open thread");
    const said = [replies, unread].filter(Boolean).join(" · ");
    const bound = binding ? `, ${bindingSentence(binding)}` : "";
    // `#2691`: where the cards unpack, the "N unread" words are their own press — a button
    // cannot hold a button, so the way in is then two buttons in one chip's clothes: the
    // replies count, which opens the thread as before, and the unread, which stands every
    // unread message open under the card.
    if (onUnread && unread) {
      const chip = document.createElement("span") as unknown as HTMLButtonElement;
      chip.className = `${prefix}-open ${prefix}-open-pair`;
      const count = document.createElement("button") as HTMLButtonElement;
      count.className = `${prefix}-open-count`;
      count.setAttribute("type", "button");
      count.setAttribute("aria-label", said ? `Open this thread, ${said}${bound}` : `Open thread${bound}`);
      count.setAttribute("title", "Open this thread");
      deps.sayRowShortcut(count, `${prefix}-open`);
      count.addEventListener("click", open);
      const fresh = document.createElement("button") as HTMLButtonElement;
      fresh.className = `${prefix}-unread-press`;
      fresh.setAttribute("type", "button");
      fresh.setAttribute("aria-label", `Unpack ${unread}`);
      fresh.setAttribute("title", "Unpack this thread's unread messages");
      fresh.addEventListener("click", onUnread);
      for (const part of parts) {
        const el = part as HTMLElement;
        if (el.classList && el.classList.contains(`${prefix}-unread`)) fresh.append(part);
        else count.append(part);
      }
      chip.append(count, fresh);
      return chip;
    }
    const button = document.createElement("button") as HTMLButtonElement;
    button.className = `${prefix}-open`;
    button.setAttribute("type", "button");
    button.append(...parts);
    button.setAttribute("aria-label", said ? `Open this thread, ${said}${bound}` : `Open thread${bound}`);
    button.setAttribute("title", "Open this thread");
    deps.sayRowShortcut(button, `${prefix}-open`);
    button.addEventListener("click", open);
    return button;
  }

  /**
   * What a card says of its thread's replies, "3 replies · 2 unread", as the parts it is drawn in: the
   * count, and the unread in the accent (`${prefix}-replies`, `${prefix}-unread`). The one place those
   * words and that accent are made, for the button into a card's thread (`cardOpener`) and for the card
   * at the top of an open thread (`paintThreadCard`, `#298 thread-card-header`). With neither, `empty`
   * alone, or nothing for "".
   */
  function cardCountParts(prefix: string, replies: string, unread: string, empty = ""): Node[] {
    const parts: Node[] = [];
    if (replies || (!unread && empty)) {
      const count = document.createElement("span");
      count.className = `${prefix}-replies`;
      count.textContent = replies || empty;
      parts.push(count);
    }
    if (unread) {
      const fresh = document.createElement("span");
      fresh.className = `${prefix}-unread`;
      fresh.textContent = unread;
      if (parts.length) parts.push(document.createTextNode(" · "));
      parts.push(fresh);
    }
    return parts;
  }

  /**
   * A card's binding marker (`#2812`): "@agentname" left of the replies count, in the
   * state its data attribute names. Decorative to a screen reader (the opener's
   * aria-label carries the sentence); its title carries the same sentence for a hover.
   * The words sit on an inner span so the list card's contained foot can keep its
   * spacing inside the marker while the ellipsis stays on the text.
   */
  function bindingMarker(prefix: string, binding: CardBinding): HTMLSpanElement {
    const marker = document.createElement("span");
    marker.className = `${prefix}-binding`;
    marker.setAttribute("aria-hidden", "true");
    const words = document.createElement("span");
    words.className = `${prefix}-binding-text`;
    marker.append(words);
    paintBindingMarker(marker, binding);
    return marker;
  }

  /** Bring `marker` (from `bindingMarker`, or a header card's static span) to what `binding` says, writing only where it changes. */
  function paintBindingMarker(marker: HTMLSpanElement, binding: CardBinding): void {
    if (marker.getAttribute("data-binding-state") !== binding.state) {
      marker.setAttribute("data-binding-state", binding.state);
    }
    const sentence = bindingSentence(binding);
    if (marker.getAttribute("title") !== sentence) marker.setAttribute("title", sentence);
    let words = childByClass(marker, `${marker.className.split(" ")[0]}-text`) as HTMLSpanElement | null;
    if (!words) {
      words = document.createElement("span");
      words.className = `${marker.className.split(" ")[0]}-text`;
      marker.append(words);
    }
    const text = bindingText(binding);
    if (words.textContent !== text) words.textContent = text;
  }

  /**
   * Into the thread of card `row`, by its replies button or →. In two columns on the right, noted as
   * entered from the cards so that ← goes back out to them (`threadOutFromKeyboard`); in one column as
   * any thread opens, its Back the way to the Threads list. From the thread list, across the window, its
   * Back, Esc and ← the way back to the list (`openThreadFromList`, `#281 view-keys`).
   *
   * `#298 thread-card-header`. On the right the keys go into the thread with it, from a click as from →:
   * the button pressed was in the cards, which have just gone, and a browser drops the focus of a control
   * that goes on the page's body, where the next key and the next redraw of Main would not find the
   * right column (`#284 redraw-keeps-pane`).
   */
  function enterCard(id: string, summary: unknown, row: HTMLElement): unknown {
    if (row.parentNode !== deps.leftById("side-cards")) return deps.openThread(id, summary);
    if (deps.threadListShown()) return deps.openThreadFromList(id, summary);
    const opened = deps.selectSideThread(id, summary);
    deps.markSideFromCards();
    if (deps.sideShowing()) deps.focusList(deps.sidePane());
    return opened;
  }

  /** The right column's card of thread `id`, or null. */
  function cardRowOnRight(id: string | null): HTMLElement | null {
    if (id === null) return null;
    return ([...deps.leftById("side-cards").children] as HTMLElement[]).find((row) => row.getAttribute("data-id") === id) || null;
  }

  /** The thread whose card is highlighted while that card shows on the right beside Main, which the links follow; else null. */
  function litCardOnRight(): string | null {
    if (!deps.columnLinksShown() || deps.sideMode() !== "list") return null;
    const row = cardRowOnRight(litCard());
    return row && deps.rowShown(row) ? String(row.getAttribute("data-id")) : null;
  }

  /**
   * The thread cards the reader can see: the right column's while two columns show them, or the
   * thread list does (`#281 view-keys`: the same cards, across the window), or the Threads list in
   * one column. Null otherwise.
   *
   * `#3359`: Transcripts covers the list layout whole and hides the left column's lists in one
   * column, so neither set of cards is in sight while it stands there. Two columns are the other
   * way round, since the view is on the left and the cards beside it are still the reader's.
   * Without the distinction an invisible lit card took the first Escape, and the cards' search
   * and receipts were offered for a list nobody was looking at.
   */
  function cardsOnScreen(): HTMLElement | null {
    if (!deps.channelOnScreen()) return null;
    if (deps.sideColumnUp()) {
      if (deps.threadListOnScreen() && !deps.threadListInSight()) return null;
      return deps.sideMode() === "list" ? deps.leftById("side-cards") : null;
    }
    if (deps.transcriptsOpen()) return null;
    return deps.inMainColumn(() => (deps.selectionView() === "threads" && !deps.pinsOnly() ? deps.leftById("thread-list") : null));
  }

  /**
   * The card → goes into, on the cards on screen — the right column's while the key is for that column,
   * or the Threads list in one column: the card whose own button holds the focus, as Tab leaves it, which
   * is the card the key was pressed on; else, with the keys on a message unpacked under a card, that card,
   * as → on a message of All goes into its thread (`#407 unpack-row-parity`); else the highlighted card
   * while it shows; else, on the right, the card the keys are on, while it is on screen. Null anywhere
   * else.
   */
  function cardForArrow(target: HTMLElement): HTMLElement | null {
    const list = cardsOnScreen();
    const right = list === deps.leftById("side-cards");
    if (!list || (right && deps.paneFor(target) !== deps.sidePane())) return null;
    const rows = ([...list.children] as HTMLElement[])
      .filter((row) => !row.hasAttribute("data-unpack-thread") && !row.hasAttribute("data-main-row") && deps.rowShown(row));
    const held = rows.find((row) => row !== target && deps.nodeWithin(row, target));
    if (held) return held;
    const keyed = right ? deps.keyRow(target) : null;
    const under = keyed ? keyed.getAttribute("data-unpack-thread") : null;
    if (under !== null) return rows.find((row) => cardThread(row) === under) || null;
    const lit = litCard();
    const chosen = lit === null ? undefined : rows.find((row) => cardThread(row) === lit);
    if (chosen) return chosen;
    if (!right) return null;
    const row = deps.keyRow(target);
    return row && row.hasAttribute("data-card") && deps.rowInView(deps.sidePane(), row) ? row : null;
  }

  /**
   * Esc: the highlighted card of the column the keys are in, put out. Whether there
   * was one. In sight isn't enough (`#3359`): a lit card beside a transcript day is
   * plainly visible, and Escape in the day spent itself putting that card out instead
   * of going back to the index. Escape does its own column's work all the way down —
   * the reply, these cards, All's strip, the linked mark and then Back (`#277`) — so
   * the right column's cards answer only the right column's Escape, and the Threads
   * list in one column only the left's. The plain thread list dispatches in the right
   * column, since its cards are the only column the keys can reach, and keeps its Esc.
   */
  function putOutLitCard(): boolean {
    const list = cardsOnScreen();
    if (list && (list === deps.leftById("side-cards")) !== deps.inSide()) return false;
    const lit = litCard();
    const row = list && lit !== null
      ? ([...list.children] as HTMLElement[]).find((one) => cardThread(one) === lit && deps.rowShown(one)) : undefined;
    if (!row || lit === null) return false;
    toggleLitCard(lit, row);
    return true;
  }

  return {
    litCard,
    cardThread,
    paintLitCard,
    paintLitCards,
    syncLitFlags,
    toggleLitCard,
    cardOpener,
    cardCountParts,
    bindingMarker,
    paintBindingMarker,
    enterCard,
    cardRowOnRight,
    litCardOnRight,
    cardsOnScreen,
    cardForArrow,
    putOutLitCard,
  };
}
