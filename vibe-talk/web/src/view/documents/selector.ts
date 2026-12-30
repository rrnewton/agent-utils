// The mode popup for the main screen's lower-right button (`#view-switch`, `#3359
// vibe-talk-mode-popup`): the button names the mode being shown, and a press opens a vertical
// menu above it — Voice, Channel, Documents and Transcripts, with a check beside the current
// one — instead of cycling to the next view the way `#1078 bottom-bar-switcher` did. Nothing
// changes until a row is chosen. Shell stands in the list disabled where the page may know
// about it, because `#2865 vibe-talk-shell-terminal-view` has a plan and no backend yet.
// Construction performs no effects: no element is looked up and no listener is added until
// `sync`, `togglePopup` or `mount` is called.

import { createListening } from "../dom/index.ts";
import type { Listening } from "../dom/index.ts";

/** The modes a reader can choose. Shell isn't one until it has a backend (`#2865`). */
export type ModeName = "voice" | "discord" | "docs" | "transcripts";

/** The modes in the popup's order, top to bottom. */
export const MODE_ORDER: readonly ModeName[] = Object.freeze(["voice", "discord", "docs", "transcripts"]);

/** The word shown for each mode: on the button for the current one, and on a row for each. */
export const MODE_LABELS: Readonly<Record<ModeName, string>> = Object.freeze({
  voice: "Voice",
  discord: "Channel",
  docs: "Documents",
  transcripts: "Transcripts",
});

/** What the selector needs from the page. */
export interface ViewSelectorDependencies {
  /** An element of the page by id: `view-switch`, `view-switch-label` and `mode-popup`. */
  byId(id: string): HTMLElement;
  /** The mode being shown now, Transcripts included where its view is up. */
  current(): ModeName;
  /** Settle the kept UI state before a mode change (`uiState.settle`). */
  settleUiState(): void;
  /** Show a pane, the page's own view switch (`showView`). Transcripts stands in the channel's. */
  showView(view: "voice" | "discord" | "docs"): void;
  /** Read the channel just entered (`readEnteredChannel`). */
  readEnteredChannel(restored: boolean): unknown;
  /** Whether the view's scroll place was restored (`viewScroll.restored`). */
  restored(): boolean;
  /** Stop the channel poll on leaving it (`stopDiscordPolling`). */
  stopDiscordPolling(): void;
  /** Show the Documents view, opening `key` where one is named; `from` is the mode left (`#3417`). */
  showDocuments(key?: string, from?: string): Promise<void>;
  /** Open the Transcripts view over the channel pane (`openTranscripts`). Unwired, it isn't offered work. */
  openTranscripts?(): void;
  /**
   * Leave the Transcripts view (`closeTranscripts`). "down" where the
   * mode chosen is somewhere else, so a waiting reply is put down rather
   * than asked for on the way (`#3359` review).
   */
  closeTranscripts?(reply?: "ask" | "keep" | "down"): void;
  /**
   * Whether this page may know a shell exists: a write-scope page only (`#2865`, whose rule is
   * that a read-scope page never shows the Shell view). Unwired or unknown, the row stays away.
   */
  shellOffered?(): boolean;
  /** The popup opened or closed: the page syncs its back levels, where the popup is a menu. */
  onPopupChange?(): void;
  /** Give the focus to the list on screen after a choice the pane didn't change for. */
  settleFocus?(): void;
  /** The address's query part (`window.location.search`). */
  locationSearch(): string;
  /** The document its document-level listeners go on, or null where there is none. */
  documentTarget(): EventTarget | null;
  captureCredential?(): () => boolean;
}

/** The mode selector, once created. */
export interface ViewSelector {
  /**
   * Draw the selector for `current()`: the button's word, mode, title and accessible state, and
   * the popup's rows with the current mode checked. The popup is hidden unless it has been
   * opened (see `togglePopup`).
   */
  sync(): void;
  /** Open the popup with the focus on the current mode, or close it. The mode doesn't change. */
  togglePopup(): void;
  /** Close the popup, choosing nothing. */
  hidePopup(): void;
  /** Whether the popup is up, as the page's back levels read it. */
  popupOpen(): boolean;
  /**
   * Wire the document-level listeners: a tap away from the button and its popup puts the popup
   * away, and so does a key the popup doesn't answer itself, view chords included — no chord
   * leaves an open list standing over what it did. Escape and Back are the page's, through
   * its menu levels. Idempotent.
   */
  mount(): void;
  /** Take down every listener the selector added. */
  unmount(): void;
  /**
   * Show mode `view`, with each mode's entry work. `openingDocument`
   * says a document link is bringing the reader here (`#3417`): that
   * isn't a switch to the list, so Documents keeps the scope it had
   * rather than adopting the channel the link stood in.
   */
  chooseMajorView(view: ModeName, openingDocument?: boolean): void;
  /** One `?name=value` of the address, decoded; null when absent. */
  documentsQueryValue(name: string): string | null;
  /** The document key `?v=docs&d=KEY` names, or undefined for the list. */
  documentsDeepLinkKey(): string | undefined;
}

function setAttributeIfPresent(element: HTMLElement, name: string, value: string): void {
  if (typeof element.setAttribute === "function") element.setAttribute(name, value);
}

function removeAttributeIfPresent(element: HTMLElement, name: string): void {
  if (typeof element.removeAttribute === "function") element.removeAttribute(name);
}

function clearChildren(element: HTMLElement): void {
  if (typeof element.replaceChildren === "function") {
    element.replaceChildren();
    return;
  }
  if (typeof element.removeChild === "function") {
    while (element.firstChild) element.removeChild(element.firstChild);
    return;
  }
  element.textContent = "";
}

function appendChild(parent: HTMLElement, child: HTMLElement): void {
  if (typeof parent.appendChild === "function") {
    parent.appendChild(child);
    return;
  }
  if (typeof parent.append === "function") parent.append(child);
}

/** Whether `event` landed on the button or in its popup, walked up by parent and id. */
function onSelector(event: { target?: unknown }): boolean {
  let node = event.target as { id?: unknown; parentNode?: unknown } | null;
  while (node !== null && typeof node === "object") {
    if (node.id === "mode-popup" || node.id === "view-switch") return true;
    node = (node.parentNode as { id?: unknown; parentNode?: unknown } | null) ?? null;
  }
  return false;
}

/** Create the mode selector. No effects happen here; they wait for an explicit call. */
export function createViewSelector(deps: ViewSelectorDependencies): ViewSelector {
  let mounted = false;
  let shown = false;
  let listening: Listening | null = null;

  const ensureListening = (): Listening => {
    if (!listening) listening = createListening();
    return listening;
  };

  /** The rows a reader can land on, as last drawn: the enabled ones, in order. */
  let rows: HTMLElement[] = [];

  function focusRow(row: HTMLElement | undefined): void {
    if (!row || typeof row.focus !== "function") return;
    row.focus({ preventScroll: true });
    // A short window caps the popup and scrolls it inside (`21-documents.css`), so the
    // focused row is brought into that scroll itself: `preventScroll` alone kept the
    // page still and left Home and End landing on rows clipped out of the panel.
    if (typeof row.scrollIntoView === "function") row.scrollIntoView({ block: "nearest" });
  }

  /** The row holding the focus inside the popup, by its view; null where the focus is elsewhere. */
  function standingView(): string | null {
    const button = deps.byId("view-switch");
    const doc = button.ownerDocument ?? (typeof document !== "undefined" ? document : null);
    const active = doc?.activeElement;
    const container = deps.byId("mode-popup");
    return active && [...(container.children ?? [])].includes(active as Element)
      ? ((active as HTMLElement).getAttribute?.("data-view") ?? null)
      : null;
  }

  function sync(): void {
    const current = deps.current();
    const label = MODE_LABELS[current];
    const button = deps.byId("view-switch");

    const labelElement = deps.byId("view-switch-label");
    labelElement.textContent = label;

    // A menu button, not a toggle: the old `aria-pressed` said whether Voice was up, and a
    // press doesn't press anything now. `data-mode` carries that fact for the stylesheet's
    // lit Voice (`#845 voice-toggle-colours`), and the name says the mode outright.
    const title = `Mode: ${label}. Press to choose another.`;
    button.title = title;
    setAttributeIfPresent(button, "title", title);
    setAttributeIfPresent(button, "aria-label", `Mode: ${label}`);
    setAttributeIfPresent(button, "aria-haspopup", "menu");
    removeAttributeIfPresent(button, "aria-pressed");
    setAttributeIfPresent(button, "data-mode", current);
    if (button.dataset) button.dataset.mode = current;
    setAttributeIfPresent(button, "aria-expanded", String(shown));
    setAttributeIfPresent(button, "aria-controls", "mode-popup");

    // The button's own press is the page's (`pressViewSwitch`, wired by the reply-box mount
    // after `#624` batch 78); it calls `togglePopup()`. Wiring it here too would open and
    // close the popup in one press, so only the rows are wired here.
    const { listen } = ensureListening();

    const container = deps.byId("mode-popup");
    const doc = button.ownerDocument ?? (typeof document !== "undefined" ? document : null);
    // A redraw while the list stands — a client-config answer landing with another
    // scope is the one that matters — replaces the focused row, which would drop the
    // focus on nothing. Remember the row that held it, and give it back below.
    const standing = shown ? standingView() : null;
    container.hidden = !shown;
    clearChildren(container);
    rows = [];

    if (!doc) return;

    const part = (className: string, text: string, hidden = false): HTMLElement => {
      const span = doc.createElement("span");
      span.className = className;
      if (typeof span.classList?.add === "function") span.classList.add(className);
      if (hidden) setAttributeIfPresent(span, "aria-hidden", "true");
      span.textContent = text;
      return span;
    };

    const drawRow = (view: string, words: string, pick: (() => void) | null, note = ""): HTMLElement => {
      // A row, not a <button>: the bar's own buttons are counted and laid out as the dock's
      // controls, and these are a menu over it, not members of it.
      const row = doc.createElement("div");
      row.className = "mode-option";
      if (typeof row.classList?.add === "function") row.classList.add("mode-option");
      setAttributeIfPresent(row, "role", "menuitemradio");
      // One tab stop for the button; the menu's own arrows move inside it, as a menu's should.
      setAttributeIfPresent(row, "tabindex", "-1");
      setAttributeIfPresent(row, "data-view", view);
      if (row.dataset) row.dataset.view = view;
      const checked = view === current;
      setAttributeIfPresent(row, "aria-checked", String(checked));
      if (checked) {
        if (typeof row.classList?.add === "function") row.classList.add("mode-option-current");
        else row.className = `${row.className} mode-option-current`.trim();
      }
      if (pick === null) setAttributeIfPresent(row, "aria-disabled", "true");
      // The check keeps its column on every row, checked or not, so the words line up.
      appendChild(row, part("mode-check", checked ? "✓" : "", true));
      appendChild(row, part("mode-label", words));
      if (note) appendChild(row, part("mode-note", note));
      if (pick !== null) listen(row, "click", () => pick());
      // Every row navigates, the disabled one included: a click can focus Shell, and
      // the arrows, Home, End and Tab have to work from where the reader then stands.
      // Only activation is gated, in `rowKey`.
      listen(row, "keydown", (event: KeyboardEvent) => rowKey(event, row, pick));
      appendChild(container, row);
      return row;
    };

    for (const view of MODE_ORDER) {
      const pick = (): void => {
        hidePopup();
        // The current row only dismisses: choosing the mode already up is no choice, and
        // re-entering it would re-read the channel or reopen a day for nothing.
        if (view !== current) chooseMajorView(view);
        // `showView` settles the focus where the pane changed. Transcripts and the channel
        // share a pane, so a choice between them would otherwise leave the focus on a row
        // the popup just hid.
        deps.settleFocus?.();
      };
      rows.push(drawRow(view, MODE_LABELS[view], pick));
    }
    if (deps.shellOffered?.()) {
      // `#2865`: planned, with no backend behind it. The row is honest about that rather
      // than absent, so the list the owner asked for is the list that stands — and it
      // can't be chosen until a server fact says otherwise. The arrows from a choosable
      // row wrap past it, while a reader a click landed on it can still key away.
      drawRow("shell", "Shell", null, "Not available yet");
    }
    container.hidden = !shown;
    if (standing) {
      // The same row where it's still one a reader can land on; the current row where
      // it isn't, as when the scope that offered Shell is the thing that changed.
      focusRow(([...(container.children ?? [])] as HTMLElement[])
        .find((row) => row.getAttribute?.("data-view") === standing)
        ?? rows[MODE_ORDER.indexOf(current)] ?? rows[0]);
    }
  }

  /**
   * A key on a row: the menu's own, refused so the page doesn't also act on it. The
   * disabled row navigates as the rest do — down wraps to the first choosable row and
   * up goes to the last, since it stands after them all — and only choosing it is
   * refused, quietly, with the list left standing as a tap on it leaves it.
   */
  function rowKey(event: KeyboardEvent, row: HTMLElement, pick: (() => void) | null): void {
    if (event.ctrlKey || event.metaKey || event.altKey) return;
    const at = rows.indexOf(row);
    const move = (to: number): void => {
      event.preventDefault();
      focusRow(rows[(to + rows.length) % rows.length]);
    };
    if (event.key === "ArrowDown") move(at < 0 ? 0 : at + 1);
    else if (event.key === "ArrowUp") move(at < 0 ? rows.length - 1 : at - 1);
    else if (event.key === "Home") move(0);
    else if (event.key === "End") move(rows.length - 1);
    else if (event.key === "Enter" || event.key === " ") {
      event.preventDefault();
      pick?.();
    } else if (event.key === "Tab") {
      // Tab leaves the menu, as it should: close it, stand on the button, and let the
      // browser's own Tab move on from there.
      hidePopup();
      focusRow(deps.byId("view-switch"));
    }
  }

  function togglePopup(): void {
    if (shown) {
      hidePopup();
      return;
    }
    shown = true;
    sync();
    deps.onPopupChange?.();
    focusRow(rows[MODE_ORDER.indexOf(deps.current())] ?? rows[0]);
  }

  function hidePopup(): void {
    if (!shown) return;
    // The redraw replaces every row, so a focus inside the popup would land on
    // nothing — a chord that chooses nowhere new (Ctrl+0 on Voice) or no binding
    // at all (Ctrl+6) left the reader on the body. Where the focus stood inside,
    // it goes back to the button; a choice or a chord that does act settles the
    // focus on its own list from there, and a focus elsewhere isn't touched.
    const standing = standingView();
    shown = false;
    sync();
    if (standing) focusRow(deps.byId("view-switch"));
    deps.onPopupChange?.();
  }

  function mount(): void {
    if (mounted) return;
    const target = deps.documentTarget();
    if (!target) return;
    mounted = true;
    const { listen } = ensureListening();
    // The view chords are the keymap's (`#2107 vibe-talk-shortcut-hover-hints`), so the
    // selector never takes a key here. A chord, or any key landing outside the popup,
    // dismisses it in the document's capture phase: ahead of ordinary dispatch, the view
    // chords included, but behind every everywhere chord the window hears first — Ctrl+[
    // and Ctrl+], search, Go to message, Ctrl+g, Ctrl+8 and Ctrl+S (`#344`). Back closes
    // the popup as its own level, and the rest either settle the focus where they act or
    // leave it inside the popup for a focus this dismissal finds there to go back to the
    // button, so the order changes no end state — the list simply never stands over what
    // a chord did. Escape
    // stays the page's, which closes the popup through its menu levels and puts the focus
    // back on the button.
    listen(target, "keydown", (event: KeyboardEvent) => {
      if (!shown || event.key === "Escape") return;
      if (event.ctrlKey || event.metaKey || !onSelector(event)) hidePopup();
    }, { capture: true });
    // A tap anywhere but the button or its popup puts the popup away, and the tap itself
    // still lands where it was aimed.
    listen(target, "pointerdown", (event: PointerEvent) => {
      if (shown && !onSelector(event)) hidePopup();
    }, { capture: true });
  }

  function unmount(): void {
    mounted = false;
    if (listening) listening.unmount();
    listening = null;
  }

  /** Show mode `view`, with each mode's entry work. */
  function chooseMajorView(view: ModeName, openingDocument = false): void {
    const stands = deps.captureCredential?.() ?? (() => true);
    const stood = stands();
    const leaving = openingDocument ? undefined : deps.current();
    deps.settleUiState();
    if (view === "transcripts") {
      // Its view stands in the channel pane (`#1608`), so the pane comes up first, with the
      // channel's entry read and poll, and the overlay opens over a channel that's current.
      const now = deps.current();
      if (now !== "discord" && now !== "transcripts") {
        deps.showView("discord");
        deps.readEnteredChannel(deps.restored());
        // The entry read can forget nested here (`#3469`); Transcripts
        // doesn't then read its list under the unproved replacement.
        if (stood && !stands()) { sync(); return; }
      }
      deps.openTranscripts?.();
      sync();
      return;
    }
    // Channel means the channel, and Voice or Documents leaving Transcripts up underneath
    // would bring the overlay back on a later return the reader didn't ask for.
    if (view === "discord" && (deps.current() === "discord" || deps.current() === "transcripts")) {
      // The pane standing isn't entered again (`#3359`): a same-view `showView` captures
      // no place and still acts on what an earlier departure left, so a Settings label —
      // or Channel chosen over Transcripts — scrolled a reader part way up a tall channel
      // to its newest line, or to that stale place, and fed the entry read the wrong
      // answer. Closing Transcripts is the whole of this choice, since the channel's
      // polling never stopped. The popup's current row already dismissed itself for a
      // related reason; callers that aren't rows get the same branch here.
      deps.closeTranscripts?.();
      sync();
      return;
    }
    deps.closeTranscripts?.("down");
    deps.showView(view);
    if (view === "discord" && (!stood || stands())) deps.readEnteredChannel(deps.restored());
    else {
      deps.stopDiscordPolling();
      if (view === "docs" && (!stood || stands())) void deps.showDocuments(documentsDeepLinkKey(), leaving);
    }
    sync();
  }

  /** One `?name=value` of the address, decoded; null when absent. */
  function documentsQueryValue(name: string): string | null {
    for (const part of (deps.locationSearch() || "").replace(/^\?/, "").split("&")) {
      const eq = part.indexOf("=");
      if (eq === -1 || part.slice(0, eq) !== name) continue;
      try {
        return decodeURIComponent(part.slice(eq + 1).replace(/\+/g, " "));
      } catch {
        return null;
      }
    }
    return null;
  }

  /** The document key `?v=docs&d=KEY` names, or undefined for the list. */
  function documentsDeepLinkKey(): string | undefined {
    if (documentsQueryValue("v") !== "docs") return undefined;
    return documentsQueryValue("d") || undefined;
  }
  return {
    sync, togglePopup, hidePopup, popupOpen: () => shown, unmount, mount,
    chooseMajorView, documentsQueryValue, documentsDeepLinkKey,
  };
}
