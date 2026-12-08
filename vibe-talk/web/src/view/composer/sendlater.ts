// The Send later picker (`#2884 vibe-talk-scheduled-send-and-drafts-list`, owner 2026-12-07: "a
// small clock+send or calendar+send icon similar to other systems and live between cancel and
// Send"). The icon in a composer's row opens it: quick times, each showing the time it resolves to
// (a tap schedules at once, as other systems do), and a date and time of the reader's own with
// Schedule. Choosing hands the composer's words to the server, which posts them at that time with
// no page open; the box clears only once the server holds them, and a refusal leaves the words in
// the box with the reason here.
//
// It stands in the top layer (`popover`) like the label picker: by its icon on a desktop, full width
// at the top on a phone. It is a menu level (`menu:send-later`): Back, Esc, its × and a tap outside
// close it, and the words are untouched. The scheduling itself is the page's (`schedule`).

import { fromLocalInput, localInputValue, quickTimes, timeRefusal, timeWords } from "../../core/outbox/index.ts";

/** Which composer's words a picker schedules: the channel box, the right column's, the reply's. */
export type SendLaterSource = "channel" | "side" | "reply";

/** What the picker asks of the page. */
export interface SendLaterDependencies {
  byId(id: string): HTMLElement;
  now(): number;
  /** Whether the page is a phone's width: the picker goes full width at the top. */
  narrow(): boolean;
  /** The part of the page the keyboard leaves, in viewport coordinates. */
  visibleViewport(): { top: number; height: number; width: number };
  /**
   * Schedule `source`'s words for `at` (ms): resolves "" once the server holds them (the box has
   * cleared), or the reason it did not, the words left where they were.
   */
  schedule(source: SendLaterSource, at: number): Promise<string>;
  /** The back levels changed: put the history in step (`scheduleBackSync`). */
  changed(): void;
}

/** The picker's commands and questions. */
export interface SendLater {
  /** Open the picker for `source`'s words, by its icon `anchor`. */
  open(source: SendLaterSource, anchor: HTMLElement): void;
  /** Close it; `refocus` gives the focus back to its icon. Whether it was open. */
  close(refocus?: boolean): boolean;
  isOpen(): boolean;
  /** Place it again (the keyboard opened or closed). */
  refresh(): void;
  unmount(): void;
}

type TopLayer = HTMLElement & { showPopover?: () => void; hidePopover?: () => void; matches?: (selector: string) => boolean };

/** Make the picker over the markup's `#send-later-panel`, closed. */
export function createSendLater(deps: SendLaterDependencies): SendLater {
  const el = (id: string): HTMLElement => deps.byId(id);
  let opened = false;
  let busy = false;
  let source: SendLaterSource = "channel";
  let anchor: HTMLElement | null = null;
  const cleanups: (() => void)[] = [];
  const listen = (target: EventTarget, type: string, handler: (event: never) => void, options?: boolean): void => {
    target.addEventListener(type, handler as EventListener, options);
    cleanups.push(() => target.removeEventListener(type, handler as EventListener, options));
  };

  function say(preview: string, error: string): void {
    el("send-later-preview").textContent = preview;
    el("send-later-error").textContent = error;
  }

  /** The custom time's words: when it is, or why it cannot be. */
  function sayCustom(): number {
    const at = fromLocalInput((el("send-later-at") as HTMLInputElement).value);
    const refusal = timeRefusal(at, deps.now());
    say(refusal ? "" : `Sends ${timeWords(at, deps.now())}`, refusal);
    return refusal ? Number.NaN : at;
  }

  function drawQuick(): void {
    const chips = quickTimes(deps.now()).map((time) => {
      const chip = document.createElement("button");
      chip.className = "chip send-later-quick-time";
      chip.setAttribute("type", "button");
      chip.setAttribute("data-quick", time.key);
      chip.setAttribute("data-at", String(time.at));
      chip.setAttribute("aria-label", `Send ${timeWords(time.at, deps.now())}`);
      chip.textContent = time.label;
      chip.addEventListener("click", () => void choose(time.at));
      chip.addEventListener("keydown", onKey as EventListener);
      return chip;
    });
    el("send-later-quick").replaceChildren(...chips);
  }

  /** Schedule at `at`: the words go to the server; the picker closes once it holds them. */
  async function choose(at: number): Promise<void> {
    if (busy) return;
    const refusal = timeRefusal(at, deps.now());
    if (refusal) {
      say("", refusal);
      return;
    }
    busy = true;
    el("send-later-schedule").setAttribute("aria-disabled", "true");
    say(`Scheduling for ${timeWords(at, deps.now())}…`, "");
    try {
      const why = await deps.schedule(source, at);
      if (why) say("", why);
      else close(false);
    } finally {
      busy = false;
      el("send-later-schedule").removeAttribute("aria-disabled");
    }
  }

  /** Place it: full width at the top of what the keyboard leaves on a phone, by its icon on a desktop. */
  function place(): void {
    const panel = el("send-later-panel");
    if (typeof panel.getBoundingClientRect !== "function" || typeof window === "undefined") return;
    const edge = 8;
    const view = deps.visibleViewport();
    if (deps.narrow() || !anchor || typeof anchor.getBoundingClientRect !== "function") {
      panel.style.left = `${edge}px`;
      panel.style.right = `${edge}px`;
      panel.style.width = "auto";
      panel.style.top = `${view.top + edge}px`;
      panel.style.maxHeight = `${Math.max(160, view.height - edge * 2)}px`;
      return;
    }
    const box = anchor.getBoundingClientRect();
    const width = Math.min(352, view.width - edge * 2);
    const left = Math.round(Math.min(Math.max(box.right - width, edge), view.width - width - edge));
    panel.style.width = `${width}px`;
    panel.style.right = "auto";
    panel.style.left = `${left}px`;
    const height = panel.getBoundingClientRect().height;
    const above = box.top - 4 - height;
    const top = Math.round(above >= view.top + edge ? above : Math.min(box.bottom + 4, view.top + view.height - edge - height));
    panel.style.top = `${Math.max(view.top + edge, top)}px`;
    panel.style.maxHeight = `${Math.max(160, view.top + view.height - Math.max(view.top + edge, top) - edge)}px`;
  }

  function open(from: SendLaterSource, by: HTMLElement): void {
    if (opened) close(false);
    source = from;
    anchor = by;
    opened = true;
    drawQuick();
    const input = el("send-later-at") as HTMLInputElement;
    input.value = "";
    input.min = localInputValue(deps.now() + 60_000);
    input.max = localInputValue(deps.now() + 30 * 86_400_000);
    say("", "");
    const panel = el("send-later-panel") as TopLayer;
    panel.hidden = false;
    if (typeof panel.showPopover === "function") {
      try {
        if (!(typeof panel.matches === "function" && panel.matches(":popover-open"))) panel.showPopover();
      } catch {
        // Shown by `hidden` alone where the top layer is not available.
      }
    }
    by.setAttribute("aria-expanded", "true");
    place();
    // The first quick time takes the focus: a phone opens no keyboard for a tap.
    const first = el("send-later-quick").children[0] as HTMLElement | undefined;
    first?.focus({ preventScroll: true });
    deps.changed();
  }

  function close(refocus = true): boolean {
    if (!opened) return false;
    opened = false;
    const panel = el("send-later-panel") as TopLayer;
    if (typeof panel.hidePopover === "function") {
      try {
        if (typeof panel.matches === "function" && panel.matches(":popover-open")) panel.hidePopover();
      } catch {
        // Already down.
      }
    }
    panel.hidden = true;
    const by = anchor;
    anchor = null;
    by?.setAttribute("aria-expanded", "false");
    if (refocus && by && typeof by.focus === "function" && by.isConnected !== false) by.focus({ preventScroll: true });
    deps.changed();
    return true;
  }

  /** The picker's keys on each of its controls: Esc closes it, the words untouched. */
  function onKey(event: KeyboardEvent): void {
    if (event.key === "Escape") {
      event.preventDefault();
      close(true);
    }
  }

  listen(el("send-later-close"), "click", () => close(true));
  listen(el("send-later-close"), "keydown", onKey);
  listen(el("send-later-at"), "input", () => void sayCustom());
  listen(el("send-later-at"), "keydown", onKey);
  listen(el("send-later-schedule"), "keydown", onKey);
  listen(el("send-later-schedule"), "click", () => {
    const at = sayCustom();
    if (Number.isFinite(at)) void choose(at);
  });
  // A tap outside the picker (its icon's own tap aside) puts it away.
  if (typeof document !== "undefined") {
    listen(document, "pointerdown", (event: PointerEvent) => {
      if (!opened) return;
      const target = event.target as Node | null;
      const within = (root: HTMLElement | null): boolean => Boolean(root && target && typeof root.contains === "function" && root.contains(target));
      if (within(el("send-later-panel")) || within(anchor)) return;
      close(false);
    }, true);
  }

  return {
    open,
    close,
    isOpen: () => opened,
    refresh() {
      if (opened) place();
    },
    unmount() {
      for (const cleanup of cleanups.splice(0)) cleanup();
    },
  };
}
