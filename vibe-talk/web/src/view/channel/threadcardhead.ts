// The card at the top of an open thread, and its fold to a bar (`#298 thread-card-header`,
// `#388 thread-header-collapse`; `#624 voice-page-modularity`, moved from the legacy script):
// what the card was last drawn from, whether its thread is one nobody has answered, the drawing
// of it, and the reader's fold choice kept on the device. The fold's storage key and stored
// value format are the setting's own, handed in untouched, so a saved choice survives this move
// byte for byte. Words, order and timing are as they were in the script.

import { childByClass, nodeWithin } from "../dom/index.ts";
import type { ReplyTally } from "../../core/channels/index.ts";
import { bindingKey } from "../../present/rows/index.ts";
import { systemKind } from "../../core/channels/index.ts";
import { dressSystemMark, systemChip } from "./rows.ts";
import type { CardBinding, ThreadChoice } from "../../present/rows/index.ts";

/** The fold choice, as this owner uses it (core/settings `createKeptSwitch`). */
export interface ThreadCardFoldChoice {
  on(): boolean;
  keep(on: boolean): void;
  set(on: boolean): void;
  stored(): boolean;
}

/** A card's view of its thread, as `cardView` hands it on. */
export interface ThreadCardView {
  readonly text: string;
  readonly mode: string;
  readonly cut: unknown;
  /** The filed slug the header leads with, when the body shows the root instead (`#1563`). */
  readonly slug?: string;
}

/** What the thread card head asks of the page. */
export interface ThreadCardHeadDependencies {
  /** The fold choice, made by core/settings' factory, handed in as a maker (that layer is not this package's to import). */
  makeFoldChoice(): ThreadCardFoldChoice;
  /** The fold setting's own key (`THREAD_CARD_FOLD_KEY`), as the page names it for the settings sync. */
  foldKey: string;
  leftById(id: string): HTMLElement;
  unansweredRoot(root: unknown, count: unknown, held: number, exact: unknown): boolean;
  threadReplyCount(id: string, root: unknown): unknown;
  exactReplyCount(id: string, root: unknown, tally: ReplyTally): unknown;
  cardView(choice: ThreadChoice): ThreadCardView;
  briefAge(at: number): string;
  sideCardReplies(choice: ThreadChoice, tally: ReplyTally): string;
  sideCardUnread(choice: ThreadChoice, tally: ReplyTally): string;
  cardIsSummarized(choice: ThreadChoice): boolean;
  watchPendingSummaries(choices: readonly ThreadChoice[], cardId: string): void;
  threadHue(id: string): unknown;
  markCardLayout(card: HTMLElement, mode: string, cut: unknown): void;
  fillCardText(words: HTMLElement, view: ThreadCardView, text: string): void;
  setTextIfChanged(node: HTMLElement, text: string): void;
  fullLocalAt(when: Date): string | null;
  cardCountParts(prefix: string, replies: string, unread: string): Node[];
  paintBindingMarker(marker: HTMLSpanElement, binding: CardBinding): void;
  scheduleColumnLinks(): void;
  drawnOnPage(node: HTMLElement): boolean;
  atBottom(area: HTMLElement, slack: number): boolean;
  overscrollRoom(area: HTMLElement): number;
  fitOverscroll(area: HTMLElement): void;
  followFoot(area: HTMLElement): void;
  /** Put the list at a measured position, through the scroll owner (`#1251 scroll-single-owner`). */
  toPosition(area: HTMLElement, top: number): void;
  sideShowing(): boolean;
  sideThreadChoice(): ThreadChoice | null;
  replyTally(): ReplyTally;
}

/** The thread card head's acts and the state they own. */
export interface ThreadCardHead {
  /** By the id of each card at the top of a thread, what it was last drawn from. */
  readonly threadCardsDrawn: Map<string, string>;
  /** The fold setting's own key, as handed in. */
  readonly THREAD_CARD_FOLD_KEY: string;
  /** The cards at the top of a thread, one per column, and the list each heads. */
  readonly THREAD_CARD_LISTS: ReadonlyArray<readonly [string, string]>;
  /** Whether the cards at the top of a thread are folded to a bar, kept on the device. */
  readonly threadCardFoldChoice: ThreadCardFoldChoice;
  threadUnanswered(choice: ThreadChoice, tally: ReplyTally): boolean;
  paintThreadCard(card: HTMLElement, choice: ThreadChoice | null, tally: ReplyTally): void;
  renderThreadCardFold(): void;
  threadCardPressed(card: HTMLElement, event: Event): void;
  setThreadCardFolded(folded: boolean): void;
  paintSideThreadCard(tally?: ReplyTally): void;
  /** Empty both cards and what they were drawn from (`#3469` fold). The fold choice stays: it's the reader's. */
  forget(): void;
}

/** Make the thread card head. */
export function createThreadCardHead(deps: ThreadCardHeadDependencies): ThreadCardHead {
  /**
   * By the id of each card at the top of a thread, what it was last drawn from, so a pass that changes
   * nothing writes nothing to it.
   */
  const threadCardsDrawn = new Map<string, string>();

  /**
   * Whether thread `choice` is one nobody has answered, by the rule its grey Thread tag is drawn by
   * (`unansweredRoot`): no colour is spent on it.
   */
  function threadUnanswered(choice: ThreadChoice, tally: ReplyTally): boolean {
    const root = choice.root;
    if (!root || !root.thread) return false;
    const entry = tally.threads.get(choice.id);
    return deps.unansweredRoot(root, deps.threadReplyCount(choice.id, root), entry ? entry.held : 0,
      deps.exactReplyCount(choice.id, root, tally));
  }

  /**
   * Draw `card`, the card at the top of a thread, for thread `choice`, from `tally`: what the thread is
   * about, how long since it moved, its replies and unread, and its colour — or grey, for a thread nobody
   * has answered. Its parts are the elements whose ids are the card's and `-text`, `-age` and `-count`.
   * Written only when what it would draw has changed.
   */
  function paintThreadCard(card: HTMLElement, choice: ThreadChoice | null, tally: ReplyTally): void {
    if (!choice) return;
    const view = deps.cardView(choice);
    const text = view.text;
    const age = deps.briefAge(Number.isFinite(choice.at) ? choice.at : choice.started);
    const replies = deps.sideCardReplies(choice, tally);
    const unread = deps.sideCardUnread(choice, tally);
    const unanswered = threadUnanswered(choice, tally);
    const summarized = deps.cardIsSummarized(choice);
    // `#528 thread-card-markdown-and-cap`. Waiting for its summary, it reads the Threads list again soon.
    deps.watchPendingSummaries([choice], card.id);
    const signature = JSON.stringify([choice.id, view.mode, text, summarized, age, replies, unread, unanswered, bindingKey(choice.binding), systemKind(choice)]);
    if (threadCardsDrawn.get(card.id) === signature) return;
    threadCardsDrawn.set(card.id, signature);
    if (card.getAttribute("data-thread") !== choice.id) card.setAttribute("data-thread", choice.id);
    // `#428 summary-cards-full`. As a list card's text, this card's summary, when that is what it says, is drawn whole.
    if (summarized !== card.hasAttribute("data-summarised-card")) {
      if (summarized) card.setAttribute("data-summarised-card", "");
      else card.removeAttribute("data-summarised-card");
    }
    const state = unanswered ? "start" : "open";
    if (card.getAttribute("data-thread-state") !== state) card.setAttribute("data-thread-state", state);
    const hue = String(deps.threadHue(choice.id));
    if (unanswered) card.style.removeProperty("--thread-hue");
    else if (card.style.getPropertyValue("--thread-hue") !== hue) card.style.setProperty("--thread-hue", hue);
    const button = deps.leftById(`${card.id}-text`);
    let words = childByClass(button, "side-card-text");
    if (!words) {
      words = document.createElement("span");
      words.className = "side-card-text";
      button.append(words);
    }
    // `#528 thread-card-markdown-and-cap`: its root's formatted words, as a list card's.
    deps.markCardLayout(card, view.mode, view.cut);
    deps.fillCardText(words, view, text);
    // `#1563`: with the root's body on show, lead it with the slug so the header names the thread.
    if (view.slug && !(words.textContent || "").startsWith(view.slug)) {
      const lead = document.createElement("strong");
      lead.className = "side-card-slug";
      lead.textContent = `${view.slug} · `;
      words.prepend(lead);
    }
    if (button.getAttribute("title") !== text) button.setAttribute("title", text);
    deps.setTextIfChanged(deps.leftById(`${card.id}-age`), age);
    // `#3469`: the mark at the top of the Weekly Glossary Thread, in the age's
    // facts line, since the shell's grid has no column of its own for it.
    // Made again where writing the age took it out, and dressed from the
    // choice every paint: this card has no read attribute, but it's what the
    // reader sees first, and a thread their reply just surfaced mustn't keep
    // saying System over ordinary work.
    const facts = deps.leftById(`${card.id}-age`);
    if (!childByClass(facts, "system-chip")) facts.append(systemChip());
    dressSystemMark(card, systemKind(choice));
    // `#479 message-time-full-date`. Hovering the open thread's age says the day it last moved, whole.
    const cardLastMoved = Number.isFinite(choice.at) ? choice.at : choice.started;
    const ageNode = deps.leftById(`${card.id}-age`);
    const ageTitle = Number.isFinite(cardLastMoved) ? deps.fullLocalAt(new Date(cardLastMoved)) : null;
    if (ageTitle && ageNode.getAttribute("title") !== ageTitle) ageNode.setAttribute("title", ageTitle);
    // `#2812`: the binding marker in its own column between age and count, from the static
    // span the shell carries there. Attribute, hidden and words move together, so an
    // unbound header keeps today's three-column template and no span auto-places.
    const marker = deps.leftById(`${card.id}-binding`) as HTMLSpanElement;
    if (choice.binding) {
      if (!card.hasAttribute("data-binding")) card.setAttribute("data-binding", "");
      if (marker.hidden) marker.hidden = false;
      deps.paintBindingMarker(marker, choice.binding);
    } else {
      if (card.hasAttribute("data-binding")) card.removeAttribute("data-binding");
      if (!marker.hidden) marker.hidden = true;
    }
    // A span, not the list card's button: the thread is open already. Never "Open thread".
    const count = deps.leftById(`${card.id}-count`);
    count.replaceChildren(...deps.cardCountParts("side-card", replies, unread));
    if (count.hidden !== (!replies && !unread)) count.hidden = !replies && !unread;
    // The link to the card goes, or comes, with the thread's first reply.
    deps.scheduleColumnLinks();
  }

  const THREAD_CARD_FOLD_KEY = deps.foldKey;

  /** The cards at the top of a thread, one per column, and the list each heads. */
  const THREAD_CARD_LISTS: ReadonlyArray<readonly [string, string]> = [["thread-card", "scroll-area"], ["side-thread-card", "side-scroll"]];

  /**
   * Whether the cards at the top of a thread are folded to a bar: the reader's choice, kept on the device and
   * read from it here, as the page loads. ABSENT MEANS OPEN; a browser refusing storage reads as open
   * (`DEVICE_SETTINGS.threadCardFolded.refused`). One owner in web/src/core/settings/switches.ts
   * (`#624 voice-page-modularity`).
   */
  const threadCardFoldChoice = deps.makeFoldChoice();

  /** Draw the cards at the top of a thread folded or open, as `threadCardFoldChoice` says: written only where it changed. */
  function renderThreadCardFold(): void {
    for (const [id] of THREAD_CARD_LISTS) {
      const card = deps.leftById(id);
      if (card.hasAttribute("data-folded") !== threadCardFoldChoice.on()) {
        if (threadCardFoldChoice.on()) card.setAttribute("data-folded", "");
        else card.removeAttribute("data-folded");
      }
      const button = deps.leftById(`${id}-text`);
      const expanded = threadCardFoldChoice.on() ? "false" : "true";
      if (button.getAttribute("aria-expanded") !== expanded) button.setAttribute("aria-expanded", expanded);
    }
  }

  /**
   * A click on `card`, the card at the top of a thread: folded or opened, unless it was on the X or a link
   * in it, which do their own acts, or it ended a selection of the card's text made with the mouse.
   */
  function threadCardPressed(card: HTMLElement, event: Event): void {
    for (let node = event.target as Node | null; node && node !== card; node = node.parentNode) {
      const tag = String((node as HTMLElement).tagName || "").toLowerCase();
      if (tag === "a" || (tag === "button" && node !== deps.leftById(`${card.id}-text`))) return;
    }
    const selection = typeof getSelection === "function" ? getSelection() : null;
    if (selection && !selection.isCollapsed && nodeWithin(card, selection.anchorNode)) return;
    setThreadCardFolded(!threadCardFoldChoice.on());
  }

  /**
   * Fold the cards at the top of a thread to a bar, or open them: kept, and drawn, with every list a card
   * on screen heads scrolled by as far as its top moved, so the rows the reader sees stay where they were.
   * A reader exactly on the newest line is kept on it (`followFoot`); one a little above it stays where
   * they are, not pulled down the slack. In the room past the right column's foot (`#338
   * column-overscroll`) the room is fitted to the column at once: a fold leaves the reader where they are
   * in it, and an opening too, except at the room's end, which keeps its own rule — the last card's top no
   * higher than the middle of the column, which a shorter column has lower — and so lets the rows there
   * down by at most half the card's growth, in the frame the card opens rather than one after.
   */
  function setThreadCardFolded(folded: boolean): void {
    threadCardFoldChoice.keep(folded);
    const held = THREAD_CARD_LISTS.filter(([card]) => deps.drawnOnPage(deps.leftById(card))).map(([, id]) => {
      const area = deps.leftById(id);
      return { area, top: area.getBoundingClientRect().top, scrolled: area.scrollTop,
        foot: deps.atBottom(area, 1) && deps.overscrollRoom(area) === 0 };
    });
    threadCardFoldChoice.set(folded);
    renderThreadCardFold();
    // From the scroll position read before, not the one now: a list grown under a reader near its foot has
    // been clamped to its new end by the layout that measured it, and adding to that put them further up.
    for (const { area, top, scrolled, foot } of held) {
      deps.toPosition(area, scrolled + area.getBoundingClientRect().top - top);
      deps.fitOverscroll(area);
      if (foot) deps.followFoot(area);
    }
    // The line from the root meets the card, or the bar, at its middle.
    deps.scheduleColumnLinks();
  }

  /**
   * Empty both cards, hidden or not (`#3469` fold). Leaving a thread only
   * ever hid its heading, and a paint with no choice returns rather than
   * clearing, so the root's formatted words stayed in the DOM whole — again
   * in the button's tooltip, with the age and its full-date tooltip, the
   * binding marker, the counts and `data-thread` beside them, and the text
   * a third time inside the signature below. The toggle shares this with
   * the credential, since hiding a system thread the reader stands in
   * returns them to the list over exactly that card.
   *
   * The shell's own skeleton stands, emptied, because the next paint fills
   * these elements by id; clearing the signature is what makes that paint
   * write, so a thread still open after a toggle comes back rather than
   * looking already drawn. Nothing here hides or shows a card, either —
   * where the reader stands is the navigation's to say, and it says it
   * after the forget.
   */
  function forget(): void {
    threadCardsDrawn.clear();
    for (const [id] of THREAD_CARD_LISTS) {
      const card = deps.leftById(id);
      for (const attribute of ["data-thread", "data-summarised-card", "data-thread-state",
        "data-binding", "data-system", "data-split-card", "data-card-clamp", "data-summary-pending"]) {
        card.removeAttribute(attribute);
      }
      card.style.removeProperty("--thread-hue");
      const button = deps.leftById(`${id}-text`);
      button.replaceChildren();
      button.removeAttribute("title");
      for (const part of ["age", "binding", "count"]) {
        const node = deps.leftById(`${id}-${part}`);
        node.replaceChildren();
        node.removeAttribute("title");
        node.removeAttribute("data-binding-state");
        // As the shell has them: the binding and the count wait hidden
        // until a paint has something for them, and the age doesn't.
        node.hidden = part !== "age";
      }
    }
  }

  /** The right column's card at the top of its thread, as the rows now stand, after a pass over either column's rows. */
  function paintSideThreadCard(tally: ReplyTally = deps.replyTally()): void {
    if (!deps.sideShowing()) return;
    paintThreadCard(deps.leftById("side-thread-card"), deps.sideThreadChoice(), tally);
  }

  return {
    threadCardsDrawn,
    THREAD_CARD_FOLD_KEY,
    THREAD_CARD_LISTS,
    threadCardFoldChoice,
    threadUnanswered,
    paintThreadCard,
    renderThreadCardFold,
    threadCardPressed,
    setThreadCardFolded,
    paintSideThreadCard,
    forget,
  };
}
