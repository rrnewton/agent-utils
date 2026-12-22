// The shortcut hover hint (`#2107 vibe-talk-shortcut-hover-hints`): every button that also has a
// keyboard shortcut shows that shortcut while a fine pointer rests on it, and while it holds
// keyboard focus. The words are computed from the keymap at show time (`createKeyHints`), in the
// reader's own modifier words, so a hint cannot drift from its binding: nothing here writes a
// title, and a button drawn later needs no wiring. The tooltip is `aria-hidden`: a screen reader
// reads the same keys from `aria-keyshortcuts`, and the hint must not announce them twice. It
// never covers the button it describes where the viewport admits a place beside it, never moves
// content, and goes away on pointer leave, Escape, any key, a press, a scroll or a resize.
// A coarse pointer never raises it: a hover says its own kind, and a focus is asked of the
// input-kinds owner, so the script keeps no second opinion about the device.

import { createListening } from "../dom/index.ts";

/**
 * How long a pointer (or the focus) rests before the hint shows, in milliseconds: one short
 * show-delay for hover and focus alike, prompt beside the browser's own title delay. Tests drive
 * the timers and check the event and the condition, never this number in time.
 */
export const TOOLTIP_DELAY_MS = 150;

/** The gap between a button and its hint, and the hint's least distance from a viewport edge, in px. */
const TOOLTIP_GAP_PX = 8;

/** A node an event can land on, as far as finding its button reads it. */
export interface TooltipNode {
  readonly tagName?: unknown;
  readonly parentNode?: unknown;
  getAttribute?(name: string): string | null;
}

/** A button (or select, input, link) a hint can describe. */
export interface TooltipCandidate extends TooltipNode {
  readonly id?: string;
  readonly className?: unknown;
  readonly dataset?: { readonly value?: string; readonly view?: string };
  readonly textContent?: string | null;
  readonly isConnected?: boolean;
  /** A button's disabled state, either spelling: the attribute the bar uses, or the property. */
  readonly disabled?: boolean;
  /** A select's chosen value and options, for naming what it currently chooses. */
  readonly value?: string;
  readonly selectedOptions?: readonly { readonly textContent?: string | null }[];
  readonly options?: readonly { readonly value?: string; readonly textContent?: string | null }[];
  /** Its children, each with the text an option names its choice by. */
  readonly children?: readonly (TooltipNode & { readonly textContent?: string | null })[];
  getAttribute(name: string): string | null;
  setAttribute(name: string, value: string): void;
  removeAttribute(name: string): void;
  getBoundingClientRect(): { left: number; top: number; right: number; bottom: number; width: number; height: number };
}

/** The hint element, as far as showing it writes it. */
export interface TooltipElement {
  className: string;
  hidden: boolean;
  readonly style: { left: string; top: string };
  readonly offsetWidth: number;
  readonly offsetHeight: number;
  setAttribute(name: string, value: string): void;
  append(...nodes: unknown[]): void;
  replaceChildren(...nodes: unknown[]): void;
  remove(): void;
  /** Top-layer showing, where the browser offers it: a row menu renders there, and the hint must stand over it. */
  showPopover?(): void;
  hidePopover?(): void;
}

/** What the hint asks of the page. */
export interface KeyTooltipDependencies {
  /** The live words for the page control `id` (`createKeyHints`), or "". */
  controlWords(id: string): string;
  /** The live words for a row button of class `className`, or "". */
  rowWords(className: string): string;
  /** The live words for the view `viewChoice` names, or "". */
  viewWords(viewChoice: string): string;
  /** The words for a Send or new-line button `id`, or null where it is neither. */
  sendWords(id: string): string | null;
  /**
   * Whether a focus may raise the hint: the reader last used the keys or the mouse, as the
   * input-kinds owner reads it — never a script opinion about the device. A hover needs no
   * such word: the pointer event itself says mouse or pen, and a touch is turned away there.
   */
  keyboardFocus(): boolean;
  /** Arm `run` after `ms`; the page's timers where not given. */
  setTimer?(run: () => void, ms: number): unknown;
  /** Forget a timer armed by `setTimer`. */
  clearTimer?(timer: unknown): void;
  /** The viewport's size, for placing the hint; the window's where not given. */
  viewport?(): { width: number; height: number };
}

/** The hint, mounted. */
export interface KeyTooltip {
  /** Take the hint and its listeners down again. */
  unmount(): void;
}

const CANDIDATE_TAGS = new Set(["BUTTON", "SELECT", "INPUT", "A"]);

/** The button `target` is on, or null: the nearest ancestor that is a button, select, input, link, `role="button"` or a mode popup row. */
function candidateOf(target: unknown): TooltipCandidate | null {
  let node = target as TooltipNode | null;
  while (node !== null && typeof node === "object") {
    const tag = String(node.tagName || "").toUpperCase();
    const role = typeof node.getAttribute === "function" ? node.getAttribute("role") : null;
    if (CANDIDATE_TAGS.has(tag) || role === "button" || role === "menuitemradio") return node as TooltipCandidate;
    node = (node.parentNode as TooltipNode | null) ?? null;
  }
  return null;
}

/** Whether `node` stands inside `candidate` (itself included). */
function within(candidate: TooltipCandidate, node: unknown): boolean {
  let at = node as TooltipNode | null;
  while (at !== null && typeof at === "object") {
    if (at === (candidate as TooltipNode)) return true;
    at = (at.parentNode as TooltipNode | null) ?? null;
  }
  return false;
}

/** Mount the shortcut hover hint. One hint element for the page, shown for one button at a time. */
export function mountKeyTooltip(deps: KeyTooltipDependencies): KeyTooltip {
  const { listen, unmount: takeListeners } = createListening();
  const setTimer = deps.setTimer ?? ((run: () => void, ms: number): unknown => setTimeout(run, ms));
  const clearTimer = deps.clearTimer ?? ((timer: unknown): void => { clearTimeout(timer as ReturnType<typeof setTimeout>); });
  const viewport = deps.viewport ?? ((): { width: number; height: number } => ({
    width: document.documentElement.clientWidth, height: document.documentElement.clientHeight,
  }));

  const tip = document.createElement("div") as unknown as TooltipElement;
  tip.className = "key-tooltip";
  tip.setAttribute("aria-hidden", "true");
  tip.hidden = true;
  const inTopLayer = typeof tip.showPopover === "function" && typeof tip.hidePopover === "function";
  if (inTopLayer) tip.setAttribute("popover", "manual");
  let popoverShown = false;
  // On the document element, as the thread picker's popup stands: the body keeps only the page's own.
  document.documentElement.appendChild(tip as unknown as Node);

  /** The `title` taken off each shown button while its hint stands, to put back on hide. */
  const stashedTitles = new WeakMap<TooltipCandidate, string>();
  let pending: { candidate: TooltipCandidate; words: string; timer: unknown } | null = null;
  let shown: TooltipCandidate | null = null;

  /** The words `candidate`'s hint shows, from the registry as it stands now; "" where no live key presses it. */
  function wordsFor(candidate: TooltipCandidate): string {
    const id = typeof candidate.id === "string" ? candidate.id : "";
    if (id !== "") {
      const send = deps.sendWords(id);
      if (send !== null) return send;
      const byId = deps.controlWords(id);
      if (byId !== "") return byId;
    }
    const value = candidate.dataset?.value ?? candidate.getAttribute("data-value");
    if (value) {
      const byValue = deps.viewWords(value);
      if (byValue !== "") return byValue;
    }
    const view = candidate.dataset?.view ?? candidate.getAttribute("data-view");
    if (view) {
      const byView = deps.viewWords(view);
      if (byView !== "") return byView;
    }
    const classes = typeof candidate.className === "string" ? candidate.className.split(/\s+/) : [];
    for (const className of classes) {
      const byClass = deps.rowWords(className);
      if (byClass !== "") return byClass;
    }
    return "";
  }

  function cancelPending(): void {
    if (pending !== null) {
      clearTimer(pending.timer);
      pending = null;
    }
  }

  function hide(): void {
    cancelPending();
    if (shown === null) return;
    const stashed = stashedTitles.get(shown);
    if (stashed !== undefined && shown.getAttribute("title") === null) shown.setAttribute("title", stashed);
    stashedTitles.delete(shown);
    shown = null;
    if (popoverShown) {
      tip.hidePopover?.();
      popoverShown = false;
    }
    tip.hidden = true;
  }

  /** Place the hint beside `candidate` on whole pixels (R11): below, above, right, then left — the first place wholly in the viewport. */
  function place(candidate: TooltipCandidate): void {
    const rect = candidate.getBoundingClientRect();
    const { width: viewWidth, height: viewHeight } = viewport();
    const width = tip.offsetWidth;
    const height = tip.offsetHeight;
    const gap = TOOLTIP_GAP_PX;
    const clampX = Math.min(Math.max(Math.round(rect.left), gap), Math.max(gap, viewWidth - width - gap));
    const clampY = Math.min(Math.max(Math.round(rect.top), gap), Math.max(gap, viewHeight - height - gap));
    let x = clampX;
    let y = Math.round(rect.bottom) + gap;
    if (y + height > viewHeight - gap) y = Math.round(rect.top) - gap - height;
    if (y < gap) {
      // No room under or over it: beside it, right first, then left, its top held in the viewport.
      y = clampY;
      x = Math.round(rect.right) + gap;
      if (x + width > viewWidth - gap) x = Math.round(rect.left) - gap - width;
      if (x < gap) { x = clampX; y = Math.min(Math.round(rect.bottom) + gap, Math.max(gap, viewHeight - height - gap)); }
    }
    tip.style.left = `${x}px`;
    tip.style.top = `${y}px`;
  }

  /** Whether `candidate` stands disabled: its shortcut cannot run, so its hint promises none. */
  function isDisabled(candidate: TooltipCandidate): boolean {
    return candidate.disabled === true || candidate.getAttribute("aria-disabled") === "true";
  }

  /** The words for `candidate`'s label line: a select names what it chooses, any other button its title, name or text. */
  function labelFor(candidate: TooltipCandidate, title: string | null): string {
    const aria = candidate.getAttribute("aria-label");
    if (String(candidate.tagName || "").toUpperCase() === "SELECT") {
      const chosen = candidate.selectedOptions?.[0]?.textContent
        ?? candidate.options?.find((option) => option.value === candidate.value)?.textContent
        ?? (candidate.children || []).find((kid) => String(kid.tagName || "").toUpperCase() === "OPTION"
          && (kid as { value?: string }).value === candidate.value)?.textContent;
      const text = String(chosen || "").replace(/\s+/g, " ").trim();
      if (text !== "") return aria ? `${aria.charAt(0).toUpperCase()}${aria.slice(1)}: ${text}` : text;
    }
    return (title || aria || String(candidate.textContent || "").replace(/\s+/g, " ").trim()).trim();
  }

  function show(candidate: TooltipCandidate, words: string): void {
    hide();
    const title = candidate.getAttribute("title");
    if (title !== null) {
      stashedTitles.set(candidate, title);
      candidate.removeAttribute("title");
    }
    const label = labelFor(candidate, title);
    const kids: unknown[] = [];
    if (label !== "" && label !== words) {
      const said = document.createElement("span") as unknown as { className: string; textContent: string };
      said.className = "key-tooltip-label";
      said.textContent = label;
      kids.push(said);
    }
    if (words !== "") {
      const keys = document.createElement("kbd");
      keys.textContent = words;
      kids.push(keys);
    }
    tip.replaceChildren(...kids);
    tip.hidden = false;
    if (inTopLayer && !popoverShown) {
      tip.showPopover?.();
      popoverShown = true;
    }
    place(candidate);
    shown = candidate;
  }

  function schedule(candidate: TooltipCandidate, words: string): void {
    cancelPending();
    const timer = setTimer(() => {
      pending = null;
      // The words are read again as the hint shows, from the registry as it stands then; a
      // button drawn away meanwhile (a row redrawn under the pointer) shows nothing. A button
      // disabled meanwhile keeps its label line (its reason) and loses the shortcut line.
      if (candidate.isConnected === false) return;
      const now = isDisabled(candidate) ? "" : wordsFor(candidate);
      if (now !== "" || labelFor(candidate, candidate.getAttribute("title")) !== "") show(candidate, now);
    }, TOOLTIP_DELAY_MS);
    pending = { candidate, words, timer };
  }

  /** A rest on `candidate` (pointer or focus): its hint after the one short delay, or nothing where no live key presses it. */
  function rest(candidate: TooltipCandidate | null, fine: boolean): void {
    if (candidate === null || !fine) return;
    if (candidate === shown || candidate === pending?.candidate) return;
    const words = isDisabled(candidate) ? "" : wordsFor(candidate);
    if (words === "" && labelFor(candidate, candidate.getAttribute("title")) === "") {
      hide();
      return;
    }
    if (words === "" && wordsFor(candidate) === "") {
      hide();
      return;
    }
    if (shown !== null && shown !== candidate) hide();
    schedule(candidate, words);
  }

  listen<PointerEvent>(document, "pointerover", (event) => {
    if (event.pointerType === "touch") return;
    rest(candidateOf(event.target), true);
  });
  listen<PointerEvent>(document, "pointerout", (event) => {
    const candidate = candidateOf(event.target);
    if (candidate === null || within(candidate, event.relatedTarget)) return;
    if (pending?.candidate === candidate) cancelPending();
    if (shown === candidate) hide();
  });
  listen<FocusEvent>(document, "focusin", (event) => {
    rest(candidateOf(event.target), deps.keyboardFocus());
  });
  listen<FocusEvent>(document, "focusout", (event) => {
    const candidate = candidateOf(event.target);
    if (candidate === null) return;
    if (pending?.candidate === candidate) cancelPending();
    if (shown === candidate) hide();
  });
  listen<PointerEvent>(document, "pointerdown", () => { hide(); });
  listen<KeyboardEvent>(document, "keydown", () => { hide(); });
  listen<Event>(document, "scroll", () => { hide(); }, { capture: true });
  listen<Event>(window, "resize", () => { hide(); });

  return {
    unmount() {
      hide();
      takeListeners();
      tip.remove();
    },
  };
}
