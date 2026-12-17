// The Drafts list (`#2884 vibe-talk-scheduled-send-and-drafts-list`, owner 2026-12-07): with more than
// one draft off screen, the Draft chip opens this list of them instead of stepping through them one tap
// at a time. Each row says where the draft is (its channel, and the thread, reply or quote it is in), the
// start of its words and how long ago it was written, newest first. A row opens its draft in place by
// the Draft chip's own jump (`#2815`), marked as taken from the list, so Back puts the reader back where
// they were AND brings the list back, its row focused; a second Back closes the list.
//
// It stands in the top layer (`popover`) like the label picker, so opening it never moves the list under
// it (owner rule 370): full width at the top of the visible viewport on a phone, by the chip on a desktop.
// It is a menu level (`menu:drafts`): Back, Esc, its × and a tap outside close it. The drafts, their words
// and the jump are the reply session's; this owner only lists them and asks for the one picked.

import { briefAge } from "../../present/time/index.ts";
import { fixedLeftFromRect, fixedTopFromRect } from "../dom/index.ts";
import type { VisibleBand } from "../dom/index.ts";

/** A draft as the list reads it (the reply session's `OfferedDraft`). */
export interface DraftsListDraft {
  readonly kind: string;
  readonly key: string;
  readonly channel?: string;
  readonly at?: number;
}

/** One row of the list, as drawn. */
export interface DraftsListRow {
  readonly draft: DraftsListDraft;
  /** Where the draft is: its channel, then the thread, reply or quote it is written in. */
  readonly place: string;
  /** The start of its words, on one line (the stylesheet cuts it). */
  readonly words: string;
  /** How long ago it was written (`briefAge`); empty where that is not known. */
  readonly age: string;
  /** The row's accessible name: place, age and the start of the words. */
  readonly label: string;
}

/** What describing a draft asks of the page. */
export interface DraftsListDescribing {
  /** A channel's name, without its `#`. */
  channelLabel(channel: string): string;
  /** The draft's words, as its own store keeps them. */
  words(draft: DraftsListDraft): string;
  /** The first words of message `id` where the page holds it (the channel on screen); "" where it does not. */
  heldStart(channel: string, id: string): string;
}

/** What the list asks of the page. */
export interface DraftsListDependencies extends DraftsListDescribing {
  byId(id: string): HTMLElement;
  /** The drafts the chip offers now, newest first (the reply session's `draftsOffScreen`). */
  offered(): DraftsListDraft[];
  /** Go to `draft` and open it in place (the reply session's `openDraft`), as asked from the list. */
  openDraft(draft: DraftsListDraft, opts: { drafts: true }): Promise<void>;
  /** `#3214`: delete that draft from its store and the ledger. */
  deleteDraft(draft: DraftsListDraft): void;
  /** Whether the page is a phone's width: the list goes full width at the top. */
  narrow(): boolean;
  /** The part of the page the keyboard leaves, in viewport coordinates. */
  visibleViewport(): VisibleBand;
  /** The back levels changed: put the history in step (`scheduleBackSync`). */
  changed(): void;
  /** Run `run`, its failure reported where the page reports them. */
  guard(run: () => Promise<void>): void;
}

/** The list's commands and questions. */
export interface DraftsList {
  /** Open the list over what is on screen, its first row focused. */
  open(): void;
  /** Close it; `refocus` gives the focus back to the chip (Esc, ×, Back). Whether it was open. */
  close(refocus?: boolean): boolean;
  isOpen(): boolean;
  /** After a jump taken from it is undone: open it again with the row that was picked focused. */
  reopen(): void;
  /** Place it again (the keyboard opened or closed). */
  refresh(): void;
  unmount(): void;
}

type TopLayer = HTMLElement & { showPopover?: () => void; hidePopover?: () => void; matches?: (selector: string) => boolean };

/** The longest start of a quoted message or quote a row's place line names, in characters. */
const PLACE_QUOTE_MAX = 48;
/** The longest start of the words a row's accessible name carries, in characters. */
const LABEL_WORDS_MAX = 120;

/** `text` on one line, its runs of space made one; cut to `max` characters with an ellipsis. */
function oneLine(text: string, max = Infinity): string {
  const flat = String(text || "").replace(/\s+/g, " ").trim();
  return flat.length > max ? `${flat.slice(0, max - 1).trimEnd()}…` : flat;
}

/** A draft's identity in the list: its kind and its key. */
export function draftsListIdentity(draft: DraftsListDraft): string {
  return `${draft.kind}\n${draft.key}`;
}

/** Where `draft` is written, as its row's place line says it. */
export function draftPlace(draft: DraftsListDraft, describe: DraftsListDescribing): string {
  const channel = String(draft.channel || "");
  const name = `#${describe.channelLabel(channel) || channel}`;
  if (draft.kind === "composer") {
    let thread: unknown = null;
    try {
      thread = (JSON.parse(draft.key) as unknown[])[1] ?? null;
    } catch (_error) {
      thread = null;
    }
    if (!thread) return name;
    const start = oneLine(describe.heldStart(channel, String(thread)), PLACE_QUOTE_MAX);
    return start ? `${name} · in thread “${start}”` : `${name} · in a thread`;
  }
  if (draft.kind === "reply") {
    const start = oneLine(describe.heldStart(channel, draft.key), PLACE_QUOTE_MAX);
    return start ? `${name} · reply to “${start}”` : `${name} · reply`;
  }
  const quote = oneLine(draft.key.split("\n").slice(2).join("\n"), PLACE_QUOTE_MAX);
  return quote ? `${name} · quoting “${quote}”` : name;
}

/** The rows for `drafts`, in the order given (newest first, as the chip offers them). */
export function draftsListRows(drafts: readonly DraftsListDraft[], describe: DraftsListDescribing): DraftsListRow[] {
  return drafts.map((draft) => {
    const place = draftPlace(draft, describe);
    const words = oneLine(describe.words(draft));
    const age = typeof draft.at === "number" && draft.at > 0 ? briefAge(draft.at) : "";
    const ageWords = age === "now" ? "just now" : age ? `${age} ago` : "";
    const label = [`Draft in ${place}`, ageWords, oneLine(words, LABEL_WORDS_MAX)].filter(Boolean).join(", ");
    return { draft, place, words, age, label };
  });
}

/** Make the list over the markup's `#drafts-list`, closed. */
export function createDraftsList(deps: DraftsListDependencies): DraftsList {
  const el = (id: string): HTMLElement => deps.byId(id);
  let opened = false;
  /** The row last picked, so a return focuses it again. */
  let picked = "";
  /** The rows drawn now, in order. */
  let drawn: DraftsListRow[] = [];
  const cleanups: (() => void)[] = [];
  const listen = (target: EventTarget, type: string, handler: (event: never) => void, options?: boolean): void => {
    target.addEventListener(type, handler as EventListener, options);
    cleanups.push(() => target.removeEventListener(type, handler as EventListener, options));
  };

  function rowButtons(): HTMLElement[] {
    return [...el("drafts-list-rows").children].map((item) => ((item as HTMLElement).children[0] as HTMLElement | undefined) ?? null)
      .filter((button): button is HTMLElement => Boolean(button));
  }

  function draw(): void {
    drawn = draftsListRows(deps.offered(), deps);
    const items = drawn.map((row, index) => {
      const item = document.createElement("li");
      item.className = "drafts-list-row";
      const button = document.createElement("button");
      button.className = "drafts-list-open";
      button.setAttribute("type", "button");
      button.setAttribute("id", `drafts-list-row-${index}`);
      button.setAttribute("data-draft", draftsListIdentity(row.draft));
      button.setAttribute("aria-label", row.label);
      const meta = document.createElement("span");
      meta.className = "drafts-list-meta";
      const place = document.createElement("span");
      place.className = "drafts-list-place";
      place.textContent = row.place;
      meta.append(place);
      if (row.age) {
        const age = document.createElement("span");
        age.className = "drafts-list-age";
        age.textContent = row.age;
        meta.append(age);
      }
      const words = document.createElement("span");
      words.className = "drafts-list-words";
      words.textContent = row.words;
      button.append(meta, words);
      button.addEventListener("click", () => pick(row.draft));
      button.addEventListener("keydown", onKey as EventListener);
      const trash = document.createElement("button");
      trash.className = "drafts-list-trash";
      trash.setAttribute("type", "button");
      trash.setAttribute("aria-label", `Delete draft: ${row.label}`);
      trash.setAttribute("title", "Delete draft");
      trash.textContent = "🗑";
      trash.addEventListener("click", (event) => { event.stopPropagation(); trashDraft(row.draft, index); });
      trash.addEventListener("keydown", onKey as EventListener);
      item.append(button, trash);
      return item;
    });
    if (items.length === 0) {
      const empty = document.createElement("li");
      empty.className = "drafts-list-empty";
      empty.textContent = "No drafts";
      items.push(empty);
    }
    el("drafts-list-rows").replaceChildren(...items);
  }

  /** Place the list: full width at the top of what the keyboard leaves on a phone, by the chip on a desktop. */
  function place(): void {
    const list = el("drafts-list");
    if (typeof list.getBoundingClientRect !== "function" || typeof window === "undefined") return;
    const edge = 8;
    const view = deps.visibleViewport();
    const anchor = el("draft-chip");
    if (deps.narrow() || typeof anchor.getBoundingClientRect !== "function") {
      list.style.left = `${edge}px`;
      list.style.right = `${edge}px`;
      list.style.width = "auto";
      list.style.top = `${fixedTopFromRect(view, view.top + edge)}px`;
      list.style.maxHeight = `${Math.max(120, view.height - edge * 2)}px`;
      return;
    }
    const box = anchor.getBoundingClientRect();
    const width = Math.min(400, view.width - edge * 2);
    // Its right edge on the chip's, as the label picker stands under its ⋯: over the reading column.
    const left = Math.round(Math.min(Math.max(box.right - width, edge), view.width - width - edge));
    list.style.width = `${width}px`;
    list.style.right = "auto";
    list.style.left = `${fixedLeftFromRect(view, left)}px`;
    // Over the chip where it fits (the chip stands at the list's foot), else under it.
    const height = list.getBoundingClientRect().height;
    const above = box.top - 4 - height;
    const top = Math.round(above >= view.top + edge ? above : Math.min(box.bottom + 4, view.top + view.height - edge - height));
    list.style.top = `${fixedTopFromRect(view, Math.max(view.top + edge, top))}px`;
    list.style.maxHeight = `${Math.max(120, view.top + view.height - Math.max(view.top + edge, top) - edge)}px`;
  }

  function show(focusOn: string): void {
    draw();
    if (drawn.length === 0) return;
    opened = true;
    const list = el("drafts-list") as TopLayer;
    list.hidden = false;
    if (typeof list.showPopover === "function") {
      try {
        if (!(typeof list.matches === "function" && list.matches(":popover-open"))) list.showPopover();
      } catch {
        // Shown by `hidden` alone where the top layer is not available.
      }
    }
    el("draft-chip").setAttribute("aria-expanded", "true");
    place();
    const buttons = rowButtons();
    const at = Math.max(0, drawn.findIndex((row) => draftsListIdentity(row.draft) === focusOn));
    buttons[at]?.focus({ preventScroll: true });
    deps.changed();
  }

  function close(refocus = true): boolean {
    if (!opened) return false;
    opened = false;
    const list = el("drafts-list") as TopLayer;
    if (typeof list.hidePopover === "function") {
      try {
        if (typeof list.matches === "function" && list.matches(":popover-open")) list.hidePopover();
      } catch {
        // Already down.
      }
    }
    list.hidden = true;
    el("draft-chip").setAttribute("aria-expanded", "false");
    const chip = el("draft-chip");
    if (refocus && !chip.hidden && typeof chip.focus === "function") chip.focus({ preventScroll: true });
    deps.changed();
    return true;
  }

  /** A row picked: the list goes and the jump is taken in the same task, so its Back entry replaces the list's. */
  function pick(draft: DraftsListDraft): void {
    picked = draftsListIdentity(draft);
    close(false);
    deps.guard(() => deps.openDraft(draft, { drafts: true }));
  }

  /** `#3214`: delete in place; the menu stays, focus on the next row or its close. */
  function trashDraft(draft: DraftsListDraft, index: number): void {
    deps.deleteDraft(draft);
    draw();
    place();
    const buttons = rowButtons();
    (buttons[Math.min(index, buttons.length - 1)] ?? el("drafts-list-close")).focus({ preventScroll: true });
  }

  function move(step: number | "first" | "last"): void {
    const buttons = rowButtons();
    if (buttons.length === 0) return;
    const at = buttons.indexOf(document.activeElement as HTMLElement);
    const next = step === "first" ? 0 : step === "last" ? buttons.length - 1
      : Math.min(Math.max((at < 0 ? -1 : at) + step, 0), buttons.length - 1);
    buttons[next]?.focus({ preventScroll: true });
  }

  /**
   * The list's keys, on each of its controls (a row's button, its ×): Esc closes it, the arrows, Home and
   * End move among the rows. Taken as the list's own (`preventDefault`), so the page's key listener leaves
   * them alone and they never move the selection in the list under it.
   */
  function onKey(event: KeyboardEvent): void {
    if (event.key === "Escape") {
      event.preventDefault();
      close(true);
    } else if (event.key === "ArrowDown" || event.key === "ArrowUp") {
      event.preventDefault();
      move(event.key === "ArrowDown" ? 1 : -1);
    } else if (event.key === "Delete") {
      const at = rowButtons().indexOf(document.activeElement as HTMLElement);
      const row = at >= 0 ? drawn[at] : undefined;
      if (row) { event.preventDefault(); trashDraft(row.draft, at); }
    } else if (event.key === "Home" || event.key === "End") {
      event.preventDefault();
      move(event.key === "Home" ? "first" : "last");
    }
  }

  listen(el("drafts-list-close"), "click", () => close(true));
  listen(el("drafts-list-close"), "keydown", onKey);
  // A tap outside the list (the chip's own tap aside, which opens or keeps it) puts it away.
  if (typeof document !== "undefined") {
    listen(document, "pointerdown", (event: PointerEvent) => {
      if (!opened) return;
      const target = event.target as Node | null;
      const list = el("drafts-list");
      const chip = el("draft-chip");
      const within = (root: HTMLElement): boolean => Boolean(target && typeof root.contains === "function" && root.contains(target));
      if (within(list) || within(chip)) return;
      close(false);
    }, true);
  }

  return {
    open: () => show(""),
    close,
    isOpen: () => opened,
    reopen() {
      if (opened) return;
      show(picked);
    },
    refresh() {
      if (opened) place();
    },
    unmount() {
      for (const cleanup of cleanups.splice(0)) cleanup();
    },
  };
}
