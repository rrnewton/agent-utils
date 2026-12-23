// A thread's strip in All, and selecting a thread there (`#299 all-thread-strip`; `#624
// voice-page-modularity`, moved from the legacy script into view/channel): the strip on each
// row of All, the selection it makes, and Main brought up to date with its threads' replies.
// Why each behaves as it does is told where the legacy script held them. The unanswered-thread
// group stays with the page until the reply-counts move.

import type { Message } from "../../contract/index.ts";
import { threadOf } from "../../core/channels/index.ts";
import { idsOf, rowMessages } from "./rows.ts";

/** A row carrying its strip. */
type StripRow = HTMLElement & { threadStrip?: HTMLElement | null };

/** What the strip asks of the page. */
export interface ThreadStripDependencies {
  byId(id: string): HTMLElement;
  inThisColumn<A extends unknown[]>(fn: (...args: A) => void): (...args: A) => void;
  inColumn<T>(column: unknown, fn: () => T): T;
  mainColumn(): unknown;
  side(): boolean;
  selection(): { view: string };
  selectedChannelId(): string;
  heldMessages(): Message[];
  threadHue(id: unknown): string;
  sayRowShortcut(el: Element, name: string): void;
  /** `float: false` announces the words without floating them over the rows (`#2920`). */
  setStatus(text: string, options?: { readonly float?: boolean }): void;
  threadName(choice: unknown): string;
  knownThreadChoice(id: string, summary: unknown): unknown;
  channelOnScreen(): boolean;
  /** Whether the reader can see the channel in the column being worked on (`#3359`). */
  channelInSight(): boolean;
  layoutThreadList(): boolean;
  pinsOnly(): boolean;
  rowForAct(target: unknown): { row: HTMLElement | null; took: boolean };
  threading(): boolean;
  hidingRead(): boolean;
  readFilterKeeps(): (message: Message) => boolean;
  renderCachedTimeline(): void;
  renderChannelRows(): void;
  /** Decide Main's Unread chip again, in the column it stands over (`#3359`). */
  renderJumpUnread(): void;
  hiddenEmpty(message: Message): boolean;
  drawnIds(): string[];
  fromGatheredThread(row: Element): boolean;
  canonChannel(): string;
  timelineMessages(): Message[];
  /** Redraw the thread picker/select, whose rows carry thread unread badges (`#1906`). Optional. */
  renderThreadSelect?(): void;
  /** Rebuild the thread list's cards from the store (`#2632`: their unread counts follow a local mark). Optional. */
  renderThreadCards?(): void;
}

/** The strip's commands and questions. */
export interface ThreadStrip {
  allThreadSelected(): string | null;
  drawingAll(): boolean;
  markListView(): void;
  paintThreadStrip(row: HTMLElement, id: string | null): void;
  paintAllThreadFocus(): void;
  toggleAllThreadFocus(id: string): void;
  clearAllThreadFocus(): boolean;
  threadStripFromKeyboard(target: unknown): boolean;
  syncUnreadReplies(): void;
}

/** No thread selected in All. */
export function createThreadStrip(deps: ThreadStripDependencies): ThreadStrip {
  const el = deps.byId;

  const allThreadFocus = new Map<string, string>();

  function allThreadSelected(): string | null {
    return allThreadFocus.get(String(deps.selectedChannelId())) || null;
  }

  function drawingAll(): boolean {
    return !deps.side() && deps.selection().view === "flat";
  }

  function markListView(): void {
    const list = el("discord-log");
    if (list.getAttribute("data-view") !== deps.selection().view) list.setAttribute("data-view", deps.selection().view);
  }

  function paintThreadStrip(row: HTMLElement, id: string | null): void {
    const held = (row as StripRow).threadStrip || null;
    if (id === null) {
      if (held && !(held as HTMLElement).hidden) (held as HTMLElement).hidden = true;
      if (row.hasAttribute("data-thread-strip")) row.removeAttribute("data-thread-strip");
      return;
    }
    const strip = held || threadStrip(row);
    const hue = String(deps.threadHue(id));
    if (strip.style.getPropertyValue("--thread-hue") !== hue) strip.style.setProperty("--thread-hue", hue);
    if (strip.hidden) strip.hidden = false;
    if (!row.hasAttribute("data-thread-strip")) row.setAttribute("data-thread-strip", "");
  }

  function threadStrip(row: HTMLElement): HTMLElement {
    const strip = document.createElement("button");
    strip.className = "thread-strip";
    strip.setAttribute("type", "button");
    strip.setAttribute("aria-label", "Select this thread");
    strip.setAttribute("aria-pressed", "false");
    strip.setAttribute("title", "Select this thread: the messages not in it dim. Again, or Esc, lets go");
    deps.sayRowShortcut(strip, "thread-strip");
    strip.addEventListener("click", deps.inThisColumn(() => {
      const id = threadOf(rowMessages(row)[0] as never);
      if (id) toggleAllThreadFocus(id);
    }));
    const first = row.firstChild as HTMLElement | null;
    const arrow = first && String(first.className || "").split(/\s+/).includes("reply-jump") ? first : null;
    row.insertBefore(strip, arrow ? arrow.nextSibling : first);
    (row as StripRow).threadStrip = strip;
    return strip;
  }

  function paintAllThreadFocus(): void {
    if (deps.side()) return;
    const list = el("discord-log");
    const channel = String(deps.selectedChannelId());
    let id = deps.selection().view === "flat" ? allThreadSelected() : null;
    if (id !== null && deps.heldMessages().length >= 0 && deps.canonChannel() === channel && !deps.heldMessages().some((message) => threadOf(message as never) === id)) {
      allThreadFocus.delete(channel);
      id = null;
    }
    if (id === null) {
      if (list.hasAttribute("data-focus-thread")) list.removeAttribute("data-focus-thread");
    } else if (list.getAttribute("data-focus-thread") !== id) {
      list.setAttribute("data-focus-thread", id);
    }
    paintFocusMark(id);
    for (const row of [...list.children] as HTMLElement[]) {
      const held = rowMessages(row);
      const within = id !== null && held.some((message) => threadOf(message as never) === id);
      if (row.hasAttribute("data-thread-in") !== within) {
        if (within) row.setAttribute("data-thread-in", "");
        else row.removeAttribute("data-thread-in");
      }
      const strip = (row as StripRow).threadStrip as HTMLElement | null | undefined;
      if (!strip) continue;
      const pressed = id !== null && held.length > 0 && threadOf(held[0] as never) === id ? "true" : "false";
      if (strip.getAttribute("aria-pressed") !== pressed) strip.setAttribute("aria-pressed", pressed);
    }
  }

  /** Whether the mark's × is listened to yet: the shell's markup is there before any selection is drawn. */
  let markWired = false;

  /**
   * `#2920 vibe-talk-thread-selected-mark`. The floating "Thread selected: name ×" in the chips row, up exactly
   * while a selection is drawn in All on screen (not under the Pinned filter or the thread list, where Esc would
   * not let go of it either). Its name and tooltip carry the whole name; the stylesheet shortens what it shows on a
   * narrow row. Every part is written only where it changed, as the strips are.
   */
  function paintFocusMark(id: string | null): void {
    const mark = el("thread-focus-mark");
    if (!markWired) {
      markWired = true;
      el("thread-focus-clear").addEventListener("click", letGoFromMark);
    }
    // `#2920` (liaison 2219): while the mark is up the list keeps a lane at its foot for the chips row, so
    // at rest the mark covers no row's words or controls anywhere in the list (the rule in the `#299` block).
    const screen = el("screen-main");
    if (id === null || !deps.channelOnScreen() || !deps.channelInSight() || deps.layoutThreadList() || deps.pinsOnly()) {
      if (!mark.hidden) mark.hidden = true;
      if (screen.hasAttribute("data-thread-mark")) screen.removeAttribute("data-thread-mark");
      return;
    }
    if (!screen.hasAttribute("data-thread-mark")) screen.setAttribute("data-thread-mark", "");
    const name = String(deps.threadName(deps.knownThreadChoice(id, null)));
    const label = `Thread selected: ${name}`;
    const named = el("thread-focus-name");
    if (named.textContent !== name) named.textContent = name;
    if (mark.getAttribute("aria-label") !== label) mark.setAttribute("aria-label", label);
    const words = el("thread-focus-words");
    if (words.getAttribute("title") !== label) words.setAttribute("title", label);
    const dot = el("thread-focus-dot");
    const hue = String(deps.threadHue(id));
    if (dot.style.getPropertyValue("--thread-hue") !== hue) dot.style.setProperty("--thread-hue", hue);
    if (mark.hidden) mark.hidden = false;
  }

  /** The mark's ×: let go as Esc does, and hand the keys to the list, since the × itself has just gone. */
  function letGoFromMark(): void {
    if (!clearAllThreadFocus()) {
      // Up where Esc would not let go: let go all the same, so the mark never outlives its selection.
      allThreadFocus.delete(String(deps.selectedChannelId()));
      deps.inColumn(deps.mainColumn(), () => paintAllThreadFocus());
    }
    deps.inColumn(deps.mainColumn(), () => el("scroll-area").focus({ preventScroll: true }));
  }

  function toggleAllThreadFocus(id: string): void {
    const channel = String(deps.selectedChannelId());
    const letting = allThreadFocus.get(channel) === id;
    if (letting) allThreadFocus.delete(channel);
    else allThreadFocus.set(channel, id);
    paintAllThreadFocus();
    if (letting) {
      deps.setStatus("Thread selection cleared.", { float: false });
      return;
    }
    const rows = [...el("discord-log").children] as HTMLElement[];
    const here = rows.flatMap(idsOf).length;
    const mine = rows.filter((row) => row.hasAttribute("data-thread-in")).flatMap(idsOf).length;
    // `#2920`: announced, not floated over the rows: the mark in the chips row says it, and stays.
    deps.setStatus(`Thread selected: ${deps.threadName(deps.knownThreadChoice(id, null))} — ${mine} of ${here} messages here. Esc clears it.`, { float: false });
  }

  function clearAllThreadFocus(): boolean {
    // All stands in the left column, so only that column's Escape lets its thread go
    // (`#3359`): coming back to Main to judge it, as the sight check must, would
    // otherwise spend the right column's Escape on a strip beside it. The mark's own
    // × runs in the left column, where the mark stands, and keeps working.
    if (deps.side()) return false;
    return deps.inColumn(deps.mainColumn(), () => {
      if (!deps.channelOnScreen() || !deps.channelInSight() || deps.layoutThreadList() || deps.pinsOnly() || deps.selection().view !== "flat") return false;
      const channel = String(deps.selectedChannelId());
      if (!allThreadFocus.has(channel)) return false;
      allThreadFocus.delete(channel);
      paintAllThreadFocus();
      deps.setStatus("Thread selection cleared.", { float: false });
      return true;
    });
  }

  function threadStripFromKeyboard(target: unknown): boolean {
    const { row, took } = deps.rowForAct(target);
    const strip = row ? (row as StripRow).threadStrip : null;
    if (!strip || (strip as HTMLElement).hidden) return took;
    (strip as HTMLElement).click();
    return true;
  }

  function syncUnreadReplies(): void {
    if (!deps.threading() || deps.canonChannel() !== String(deps.selectedChannelId())) return;
    // `#2632`: in the thread list the cards and the picker read the same fold as Main's chips,
    // so a local read-state change rebuilds them there — the return (Escape from a thread)
    // restores held card DOM this is the re-read for. No request is made. Only the list's own
    // cards: the side column's cards are redrawn by their own paths, and redrawing them here
    // would paint a highlight the Threads list lit onto them (`thread-card-focus`). Other
    // views keep their early return, as before.
    if (deps.selection().view === "threads") {
      if (deps.renderThreadCards) deps.renderThreadCards();
      if (deps.renderThreadSelect) deps.renderThreadSelect();
      return;
    }
    if (deps.selection().view !== "main") return;
    if (deps.hidingRead()) {
      const keeps = deps.readFilterKeeps();
      const wanted = deps.timelineMessages().filter((message) => !deps.hiddenEmpty(message) && keeps(message))
        .map((message) => String(message.id)).sort().join(" ");
      const drawn = [...el("discord-log").children].filter((row) => !deps.fromGatheredThread(row)).flatMap(idsOf).sort().join(" ");
      if (wanted !== drawn) {
        deps.renderCachedTimeline();
        if (deps.renderThreadSelect) deps.renderThreadSelect();
        return;
      }
    }
    deps.renderChannelRows();
    // `#3359`: and the chip those counts are offered through. This pass is
    // the one that brings Main's roots up to date, often when nothing else
    // of Main's is drawn — a reply marked Done or put back in the thread
    // beside it, a reply that arrived — so it's the one that has to decide
    // the chip, here in Main's own column. The side column's jump pass
    // can't, since an empty right thread would decide it instead, and a
    // side scroll shouldn't walk every one of Main's rows for the measure
    // either. A count that changed the rows themselves went through
    // `renderCachedTimeline` above, whose tools already decided it.
    deps.inColumn(deps.mainColumn(), () => deps.renderJumpUnread());
    // The picker's rows carry the same threads' unread badges; keep them current too.
    if (deps.renderThreadSelect) deps.renderThreadSelect();
  }

  return {
    allThreadSelected, drawingAll, markListView, paintThreadStrip, paintAllThreadFocus,
    toggleAllThreadFocus, clearAllThreadFocus, threadStripFromKeyboard, syncUnreadReplies,
  };
}
