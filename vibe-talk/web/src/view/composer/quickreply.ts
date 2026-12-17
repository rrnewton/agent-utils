// The quoted words' and the quick-reply box's listeners (`#267 quote-reply`, `#726 vt-selection-chip`, `#727
// vt-selection-quick-reply`, `#819 voice-page-quoted-reply-and-draft-chip`, `#821 voice-page-read-aloud-react`, `#829
// voice-page-dictation-polish`, `#846 draft-chip-honest`; `#624 voice-page-modularity`, moved from the legacy script's
// wiring into view/composer for the plan's step 17): words selected in a message, the chips that quote them, the
// floating box's keys, Send and Cancel and its question, its microphone, the Draft chip and React, a tap outside
// that puts the box down, and the lists and the window that move it. What each does is the page's; mounted once,
// in the page's order, and taken down again.

import { createListening, nodeWithin } from "../dom/index.ts";

export interface QuickReplyListenersDependencies {
  /** An element of the page by id, and one of the left column's (the chips and the paused read's strip). */
  byId(id: string): HTMLElement;
  leftById(id: string): HTMLElement;
  /** Words selected in one message make its Reply a Quote reply. */
  noteQuoteSelection(): unknown;
  /** The selection chip, or its twin in the paused read's strip, pressed. */
  pressSelectionChip(): unknown;
  /** `#1717 vibe-talk-quote-reply-dismiss-x`. The X beside the selection chip, pressed: clear the selection. */
  dismissSelection(): unknown;
  /** The box's Send, Cancel, and its question answered. */
  sendQuickReply(): unknown;
  cancelQuickReply(): unknown;
  answerQuickReplyDiscard(discard: boolean): unknown;
  /** Close the box, its words kept. */
  closeQuickReply(): unknown;
  /** `#1315 floating-reply-dock`. The dock icon: the draft goes into the reply in the stream, focused. */
  dockQuickReply(): unknown;
  /** Any other key in the box: the message boxes' own keys. */
  onBoxKey(event: KeyboardEvent): unknown;
  /** Watch what is pasted or dropped into the box. */
  watchBoxInsertions(box: HTMLElement): unknown;
  /** What is written in the box, kept as it is written. */
  noteQuickReplyInput(): unknown;
  /** While dictation listens: the keyboard asked back; its toggle pressed; listening stopped. */
  showKeyboard(): unknown;
  toggleDictation(): unknown;
  stopDictation(): unknown;
  /** The Draft chip, and React in the paused read's strip, pressed. */
  pressDraftChip(): unknown;
  reactToHeldSentence(): unknown;
  /** Whether the box is open; putting it down puts what was written back under its message. */
  quickReplyOpen(): boolean;
  putDownQuickReply(): boolean;
  /** Take the click a put-down tap ends in, so it presses nothing else (`rowGestures.claimClick`). */
  claimClick(): unknown;
  /** A list scrolled, and the box placed again as the window's visible part changes. */
  quickReplyListMoved(target: EventTarget | null): unknown;
  visualViewport(): EventTarget | null;
  placeQuickReply(): unknown;
  /** Whether words are held, and the chip placed over them again. */
  selectionHeld(): boolean;
  placeSelectionChip(): unknown;
}

/** The listeners, mounted. */
export interface QuickReplyListeners {
  /** Take every listener down again. */
  unmount(): void;
}

/** A press that takes neither the selection nor the focus from the words it quotes. */
function keepSelection(event: Event): void {
  event.preventDefault();
}

/** Mount the quoted words' and the quick-reply box's listeners. */
export function mountQuickReplyListeners(deps: QuickReplyListenersDependencies): QuickReplyListeners {
  const { listen, unmount } = createListening();
  const el = (id: string): HTMLElement => deps.byId(id);
  const left = (id: string): HTMLElement => deps.leftById(id);
  listen<Event>(document, "selectionchange", () => deps.noteQuoteSelection());
  // `#726 vt-selection-chip`, and its twin in the paused read's strip (`#819`).
  // `#3213 vt-android-quote-reply`: the click behind a chip touch is that
  // press's, claimed below wherever it lands. Let go at the next press
  // (the capture `pointerdown` under the box), so a touch sent no click
  // cannot claim a later one.
  let chipTouchClick = false;
  for (const id of ["selection-chip", "read-steer-quote"]) {
    listen<Event>(left(id), "mousedown", keepSelection);
    // `#3213`: Android Chrome collapses the selection on the tap and may
    // send no click at all, so a finger acts on its way down, with the held
    // snapshot. Mouse and keys keep the click.
    listen<PointerEvent>(left(id), "pointerdown", (event) => {
      if (!event || (event.pointerType !== "touch" && event.pointerType !== "pen")) return;
      chipTouchClick = true;
      event.preventDefault();
      deps.pressSelectionChip();
    });
    listen<Event>(left(id), "click", () => deps.pressSelectionChip());
  }
  // Opening on the way down takes the chip away on the next frame, so a
  // click a frame behind the touch is retargeted to whatever now stands
  // under the finger -- claiming it on the chip alone let a held read's
  // strip Quote start the row under it reading over the open box. Heard
  // before anything it lands on; a keyboard click (no detail) is never it.
  listen<MouseEvent>(document, "click", (event) => {
    if (!chipTouchClick || !event || !(event.detail > 0)) return;
    chipTouchClick = false;
    event.preventDefault();
    event.stopPropagation();
  }, { capture: true });
  // `#1717 vibe-talk-quote-reply-dismiss-x`. The X beside the chip: no focus taken on the way down,
  // and the press stopped there, so it never reaches the card under it (which a tap would fold)
  // nor any list handler that could move the reader's place.
  const dismissChip = left("selection-chip-dismiss");
  listen<Event>(dismissChip, "mousedown", keepSelection);
  listen<PointerEvent>(dismissChip, "pointerdown", (event) => { event.stopPropagation(); });
  listen<Event>(dismissChip, "click", (event) => {
    event.preventDefault();
    event.stopPropagation();
    deps.dismissSelection();
  });
  listen<Event>(el("quick-reply-dock"), "click", () => deps.dockQuickReply());
  listen<Event>(el("quick-reply-send"), "click", () => deps.sendQuickReply());
  listen<Event>(el("quick-reply-cancel"), "click", () => deps.cancelQuickReply());
  listen<Event>(el("quick-reply-discard-yes"), "click", () => deps.answerQuickReplyDiscard(true));
  // `#846 draft-chip-honest`. Esc on the question is Esc on the box: it closes, its words kept, and goes no further.
  for (const id of ["quick-reply-discard-yes", "quick-reply-discard-no"]) {
    listen<KeyboardEvent>(el(id), "keydown", (event) => {
      if (!event || event.key !== "Escape" || event.isComposing) return;
      if (typeof event.preventDefault === "function") event.preventDefault();
      if (typeof event.stopPropagation === "function") event.stopPropagation();
      deps.closeQuickReply();
    });
  }
  listen<Event>(el("quick-reply-discard-no"), "click", () => deps.answerQuickReplyDiscard(false));
  const box = el("quick-reply-text");
  listen<KeyboardEvent>(box, "keydown", (event) => {
    if (event && event.key === "Escape") {
      event.preventDefault();
      event.stopPropagation();
      deps.closeQuickReply();
      return undefined;
    }
    return deps.onBoxKey(event);
  });
  deps.watchBoxInsertions(box);
  // `#819`. Kept on the device as it is written, dictation included.
  listen<Event>(box, "input", () => deps.noteQuickReplyInput());
  // `#829 voice-page-dictation-polish`. A tap in the box while it listens asks for the keyboard back.
  // `#3210 vt-reader-mic-toggle`. The microphone toggle stops listening or resumes it; a pointer press
  // takes no focus, so the box keeps its focus and caret and typing carries on, while the keyboard reaches
  // the button itself (Tab, then Enter or Space) as any button.
  listen<Event>(box, "pointerdown", () => deps.showKeyboard());
  listen<Event>(el("quick-reply-mic"), "mousedown", keepSelection);
  listen<Event>(el("quick-reply-mic"), "click", () => deps.toggleDictation());
  // `#3210`. Focus leaving the pop-up for another control stops the microphone: nobody is speaking into a
  // box they have left. Focus moving inside it (the toggle, Send, the discard question) does not, and nor
  // does focus going to nothing -- a tap on the pop-up's own words, or the browser's microphone prompt --
  // where a tap outside the pop-up closes it (below), which stops listening as closing always has.
  listen<FocusEvent>(el("quick-reply"), "focusout", (event) => {
    const next = event && event.relatedTarget as Node | null;
    if (next && !nodeWithin(el("quick-reply"), next)) deps.stopDictation();
  });
  listen<Event>(left("draft-chip"), "click", () => deps.pressDraftChip());
  // `#821 voice-page-read-aloud-react`. React, in the paused read's strip.
  listen<Event>(el("read-react"), "click", () => deps.reactToHeldSentence());
  // A tap outside the box and the chips that open it puts the box down, heard before anything it lands on.
  // `#1402 docked-cancel-putdown`. A tap that put a reply down claims the click behind it, as a swipe
  // or a hold does (`rowGestures.claimClick`): the press is the put-down's, and its click does not also
  // unfold the tall folded row it landed on, which would carry the box just opened below the list's foot.
  let putDownPress = false;
  listen<PointerEvent>(document, "pointerdown", (event) => {
    // A new press ends a chip touch's claim (`chipTouchClick`); a chip's own sets it again below.
    chipTouchClick = false;
    if (!deps.quickReplyOpen()) return;
    const target = (event && event.target) as Node | null;
    if (target && (nodeWithin(el("quick-reply"), target) || nodeWithin(left("selection-chip"), target) ||
      nodeWithin(left("read-steer-quote"), target) || nodeWithin(left("draft-chip"), target) ||
      nodeWithin(left("read-react"), target))) return;
    putDownPress = deps.putDownQuickReply();
  }, { capture: true });
  listen<PointerEvent>(document, "pointerup", () => {
    if (!putDownPress) return;
    putDownPress = false;
    deps.claimClick();
  }, { capture: true });
  listen<PointerEvent>(document, "pointercancel", () => {
    putDownPress = false;
  }, { capture: true });
  listen<Event>(document, "scroll", (event) => deps.quickReplyListMoved(event && event.target), { capture: true, passive: true });
  const viewport = deps.visualViewport();
  if (viewport && typeof viewport.addEventListener === "function") {
    listen<Event>(viewport, "resize", () => deps.placeQuickReply());
    listen<Event>(viewport, "scroll", () => deps.placeQuickReply());
  }
  // A list scrolled under the selection carries the words, and the chip goes with them.
  listen<Event>(document, "scroll", () => { if (deps.selectionHeld()) deps.placeSelectionChip(); }, { capture: true, passive: true });
  return { unmount };
}
