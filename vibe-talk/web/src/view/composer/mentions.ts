// The mention popup over a message box (`#2859 vibe-talk-composer-at-autocomplete`): while an
// `@` token is being typed, the people who may be mentioned, best first; picking one writes
// `@Name` in the box and records the pick, so the send can make it a real mention. It stands
// fixed in the top layer over the box, as the label picker stands over its row, so opening,
// filtering and closing move nothing the reader is reading. Who may be offered, where each box's
// picks are kept, and what the words do are the page's; the text rules are foundation's
// (`mentionTriggerAt`, `rankMentionCandidates`).

import { mentionTriggerAt, rankMentionCandidates } from "../../foundation/index.ts";
import type { MentionCandidate, MentionPick, MentionTrigger } from "../../foundation/index.ts";
import { createListening, fixedLeftFromRect, fixedTopFromRect } from "../dom/index.ts";
import type { VisibleBand } from "../dom/index.ts";
import type { ComposerKeyEvent } from "./keys.ts";

/** What the popup asks of the page. */
export interface MentionPopupDependencies {
  /** The message box it completes in. */
  box: HTMLElement;
  /** The shared popup host, standing in the top layer (`#mention-popup`). */
  popup: HTMLElement;
  /** Everyone who may be offered in this box now, unranked. */
  candidates(): MentionCandidate[];
  /** Record a pick for this box's draft, before its words land so the draft's own save sees it. */
  addPick(pick: MentionPick): void;
  /** The pick's insertion is not a paste: the reader's next Enter still sends (`paste-never-sends`). */
  forgetInsertion(box: HTMLElement): void;
  /** Whether the page is laid out for a phone: the popup hangs full width there. */
  narrow(): boolean;
  /** The visible viewport (what the keyboard leaves), for placing on a phone. */
  visibleViewport(): VisibleBand;
}

/** The popup's commands. */
export interface MentionPopup {
  /** A key in the box: true where the popup took it, so Enter there never sends. */
  handleKey(event: ComposerKeyEvent): boolean;
  /** Whether the popup is open with rows to pick. */
  open(): boolean;
  /** Read the caret again: open, narrow, or close as the token now stands. */
  refresh(): void;
  /** Close without picking. */
  close(): void;
  /** Take every listener down again. */
  unmount(): void;
}

/** The gap between the box and the popup above it, on the 4/8 scale. */
const POPUP_GAP_PX = 8;
/** The phone side margin the popup keeps (R10). */
const POPUP_PHONE_MARGIN_PX = 16;

/** Mount the mention popup over `deps.box`. */
export function mountMentionPopup(deps: MentionPopupDependencies): MentionPopup {
  const { listen, unmount } = createListening();
  const box = deps.box as HTMLTextAreaElement;
  const popup = deps.popup;
  let trigger: MentionTrigger | null = null;
  let rows: MentionCandidate[] = [];
  let active = 0;
  let drawn = "";

  function caret(): number {
    return typeof box.selectionStart === "number" ? box.selectionStart : box.value.length;
  }

  function showPopup(): void {
    popup.hidden = false;
    try {
      if (typeof popup.showPopover === "function" && !(typeof popup.matches === "function" && popup.matches(":popover-open"))) {
        popup.showPopover();
      }
    } catch (_error) {
      // Shown by `hidden` alone where the top layer is not available.
    }
  }

  function hidePopup(): void {
    try {
      if (typeof popup.hidePopover === "function" && typeof popup.matches === "function" && popup.matches(":popover-open")) {
        popup.hidePopover();
      }
    } catch (_error) {
      // Already hidden by the attribute below.
    }
    popup.hidden = true;
  }

  function close(): void {
    if (trigger === null && rows.length === 0) return;
    trigger = null;
    rows = [];
    active = 0;
    drawn = "";
    hidePopup();
    box.setAttribute("aria-expanded", "false");
    box.removeAttribute("aria-activedescendant");
  }

  function place(): void {
    try {
      const rect = box.getBoundingClientRect();
      const view = deps.visibleViewport();
      const whole = (value: number): number => Math.round(value);
      popup.style.maxHeight = "";
      if (deps.narrow()) {
        const width = Math.max(0, whole(view.width) - POPUP_PHONE_MARGIN_PX * 2);
        popup.style.left = `${POPUP_PHONE_MARGIN_PX}px`;
        popup.style.width = `${width}px`;
        const room = Math.max(0, whole(rect.top) - whole(view.top) - POPUP_GAP_PX - POPUP_GAP_PX);
        popup.style.maxHeight = `${room}px`;
        popup.style.top = `${fixedTopFromRect(view, Math.max(whole(view.top) + POPUP_GAP_PX, whole(rect.top) - POPUP_GAP_PX - whole(popup.getBoundingClientRect().height)))}px`;
        return;
      }
      popup.style.width = `${whole(rect.width)}px`;
      popup.style.left = `${fixedLeftFromRect(view, whole(rect.left))}px`;
      const height = whole(popup.getBoundingClientRect().height);
      const above = whole(rect.top) - POPUP_GAP_PX - height;
      popup.style.top = `${fixedTopFromRect(view, above >= view.top + POPUP_GAP_PX ? above : whole(rect.bottom) + POPUP_GAP_PX)}px`;
    } catch (_error) {
      // A host that cannot measure keeps the stylesheet's placement.
    }
  }

  function draw(): void {
    const signature = `${rows.map((row) => row.id).join(",")}|${active}`;
    if (signature === drawn) {
      place();
      return;
    }
    drawn = signature;
    popup.replaceChildren(...rows.map((row, index) => {
      const item = document.createElement("div");
      item.className = "mention-row";
      item.id = `mention-row-${index}`;
      item.setAttribute("role", "option");
      item.setAttribute("aria-selected", index === active ? "true" : "false");
      item.setAttribute("aria-label", row.bot ? `${row.name}, bot` : row.name);
      const name = document.createElement("span");
      name.className = "mention-row-name";
      name.textContent = row.name;
      item.append(name);
      if (row.bot) {
        const mark = document.createElement("span");
        mark.className = "mention-row-bot";
        mark.textContent = "bot";
        item.append(mark);
      }
      item.addEventListener("mousedown", (event) => event.preventDefault());
      item.addEventListener("mouseenter", () => {
        if (active !== index) {
          active = index;
          draw();
        }
      });
      item.addEventListener("click", () => pick(row));
      return item;
    }));
    box.setAttribute("aria-expanded", "true");
    box.setAttribute("aria-controls", popup.id);
    box.setAttribute("aria-activedescendant", `mention-row-${active}`);
    showPopup();
    place();
    const activeRow = popup.children[active] as HTMLElement | undefined;
    if (activeRow && typeof activeRow.scrollIntoView === "function") {
      activeRow.scrollIntoView({ block: "nearest" });
    }
  }

  // The trigger Escape dismissed, by its place, words and caret: the Escape's own keyup (and
  // any refresh at that same standing) must not reopen what Escape closed. Typing on changes
  // the standing and the popup offers again; a click or a focus is the reader asking again.
  let dismissed = "";
  const standing = (at: number, query: string): string => `${at}|${query}|${caret()}`;

  function refresh(reopen = false): void {
    if (reopen) dismissed = "";
    if (typeof box.value !== "string") return;
    const next = mentionTriggerAt(box.value, caret());
    if (next === null) {
      close();
      return;
    }
    if (standing(next.at, next.query) === dismissed) {
      close();
      return;
    }
    dismissed = "";
    const ranked = rankMentionCandidates(deps.candidates(), next.query);
    if (ranked.length === 0) {
      close();
      return;
    }
    const sameToken = trigger !== null && trigger.at === next.at;
    trigger = next;
    rows = ranked;
    if (!sameToken || active >= rows.length) active = 0;
    draw();
  }

  function pick(candidate: MentionCandidate): void {
    if (trigger === null) return;
    const end = trigger.at + 1 + trigger.query.length;
    deps.addPick({ id: candidate.id, name: candidate.name });
    const after = box.value[end];
    const insert = `@${candidate.name}${after !== undefined && /\s/u.test(after) ? "" : " "}`;
    const before = box.value;
    let landed = false;
    try {
      if (typeof box.setSelectionRange === "function") box.setSelectionRange(trigger.at, end);
      landed = typeof document.execCommand === "function"
        && document.activeElement === box
        && document.execCommand("insertText", false, insert)
        && box.value !== before;
    } catch (_error) {
      landed = false;
    }
    if (!landed) {
      const value = String(box.value || "");
      box.value = `${value.slice(0, trigger.at)}${insert}${value.slice(end)}`;
      if (typeof box.setSelectionRange === "function") {
        box.setSelectionRange(trigger.at + insert.length, trigger.at + insert.length);
      }
      box.dispatchEvent(typeof InputEvent === "function"
        ? new InputEvent("input", { bubbles: true, inputType: "insertReplacementText", data: insert })
        : Object.assign(typeof Event === "function" ? new Event("input", { bubbles: true }) : { type: "input", bubbles: true, target: box }, { inputType: "insertReplacementText", data: insert }) as Event);
    }
    deps.forgetInsertion(box);
    close();
    refresh();
  }

  function handleKey(event: ComposerKeyEvent): boolean {
    if (trigger === null || rows.length === 0) return false;
    if (event.isComposing || event.keyCode === 229) return false;
    switch (event.key) {
      case "ArrowDown":
        event.preventDefault?.();
        active = (active + 1) % rows.length;
        draw();
        return true;
      case "ArrowUp":
        event.preventDefault?.();
        active = (active + rows.length - 1) % rows.length;
        draw();
        return true;
      case "Enter":
      case "Tab": {
        if (event.ctrlKey || event.metaKey || event.altKey) return false;
        event.preventDefault?.();
        const row = rows[active] as MentionCandidate;
        pick(row);
        return true;
      }
      case "Escape":
        event.preventDefault?.();
        event.stopPropagation?.();
        dismissed = standing(trigger.at, trigger.query);
        close();
        return true;
      default:
        return false;
    }
  }

  listen<Event>(box, "input", () => refresh());
  listen<Event>(box, "click", () => refresh(true));
  listen<Event>(box, "keyup", () => refresh());
  listen<Event>(box, "focus", () => refresh(true));
  listen<FocusEvent>(box, "focusout", (event) => {
    const next = event.relatedTarget as Node | null;
    if (next && typeof popup.contains === "function" && popup.contains(next)) return;
    close();
  });
  const view = box.ownerDocument?.defaultView;
  if (view) listen<Event>(view, "resize", () => {
    if (trigger !== null) place();
  });
  // The list under the box moves as rows arrive; the popup stands over the box, so it follows.
  if (box.ownerDocument) listen<Event>(box.ownerDocument, "scroll", () => {
    if (trigger !== null) place();
  }, { capture: true });

  return {
    handleKey,
    open: () => trigger !== null && rows.length > 0,
    refresh,
    close,
    unmount: () => {
      close();
      unmount();
    },
  };
}
