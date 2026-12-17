// The read-aloud controls (`#567 pace-stepper`, `#376 read-aloud-blocks`, `#627 scrubber-thumb-arrows`, `#442
// read-strip-order`, `#434 read-aloud-pause`, `#451 read-strip-followups`, `#886 voice-page-autoplay`; `#624
// voice-page-modularity`, moved from the legacy script's wiring into view/voice for the plan's step 17): the pace's
// steps and box, the strip's arrows, its grip on a desk, its three-way Autoplay toggle and the turn banner at a sweep's end (`#3220`), the window resizing under it, Read and
// Stop under the list. What each does is the read-aloud owner's and the page's; mounted once, in the page's order,
// and taken down again.

import { createListening } from "../dom/index.ts";

export interface ReadControlsDependencies {
  /** An element of the page by id. */
  byId(id: string): HTMLElement;
  /** The window, where it can be listened to, for its resizes; null where it cannot. */
  win(): EventTarget | null;
  /** The pace: a step, and the box's value taken up. */
  stepReadSpeed(direction: number): unknown;
  commitReadSpeedBox(): unknown;
  /** A step through the read's blocks, or its sections. */
  stepReading(delta: number): unknown;
  stepSection(delta: number): unknown;
  /** The strip's grip on a desk: pressed, moved, let go, its keys, and the strip put back. */
  onReadGripDown(event: PointerEvent): unknown;
  onReadGripMove(event: PointerEvent): unknown;
  onReadGripUp(): unknown;
  onReadGripKey(event: KeyboardEvent): unknown;
  moveReadSteer(offset: null): unknown;
  /** `#2266`: the strip's width handle on a desk: pressed, moved, let go, its keys, the usual width restored. */
  onReadResizeDown(event: PointerEvent): unknown;
  onReadResizeMove(event: PointerEvent): unknown;
  onReadResizeUp(): unknown;
  onReadResizeKey(event: KeyboardEvent): unknown;
  setReadSteerWidth(px: number | null): unknown;
  /** Hold the strip inside the window. */
  placeReadSteer(): unknown;
  /** `#886 voice-page-autoplay`. Forgetting a Hang up's halt. */
  forgetAutoplayHalt(): unknown;
  /** `#3220 vibe-talk-reverse-autoplay`. The three-way toggle's press, the banner's one click the other way, and its ×. */
  cycleAutoplay(): unknown;
  goOtherWay(): unknown;
  dismissAutoplayTurn(): unknown;
  /** Whether a read plays or is held, its Pause and Resume, and the message still being fetched, if any. */
  readInProgress(): boolean;
  toggleReadingPaused(): unknown;
  /**
   * `#1967 vibe-talk-reader-pause-on-any-composer`. The document, for the focus arriving in a reply
   * composer; null where it cannot be listened to.
   */
  doc(): EventTarget | null;
  /** A reply composer took the focus while a read plays: hold the read before anything is heard into it. */
  pauseForComposer(): unknown;
  pendingRead(): string | null;
  /** Whether reading mode is on, turning it on or off, and leaving it with the read (Stop). */
  readingMode(): boolean;
  setReadingMode(on: boolean): unknown;
  leaveReadingMode(): unknown;
}

/** The listeners, mounted. */
export interface ReadControls {
  /** Take every listener down again. */
  unmount(): void;
}

/** Mount the read-aloud controls' listeners. */
export function mountReadControls(deps: ReadControlsDependencies): ReadControls {
  const { listen, unmount } = createListening();
  const el = (id: string): HTMLElement => deps.byId(id);
  listen(el("read-speed-down"), "click", () => deps.stepReadSpeed(-1));
  listen(el("read-speed-up"), "click", () => deps.stepReadSpeed(1));
  listen(el("read-speed-box"), "change", () => deps.commitReadSpeedBox());
  listen(el("read-speed-box"), "blur", () => deps.commitReadSpeedBox());
  listen<KeyboardEvent>(el("read-speed-box"), "keydown", (event) => {
    if (event.key === "Enter") {
      event.preventDefault();
      deps.commitReadSpeedBox();
    } else if (event.key === "ArrowUp" || event.key === "ArrowDown") {
      event.preventDefault();
      deps.stepReadSpeed(event.key === "ArrowUp" ? 1 : -1);
    }
  });
  // `#376 read-aloud-blocks`. Through the blocks of the read in progress.
  listen(el("read-prev"), "click", () => { deps.stepReading(-1); });
  listen(el("read-next"), "click", () => { deps.stepReading(1); });
  listen(el("read-section-prev"), "click", () => { deps.stepSection(-1); });
  listen(el("read-section-next"), "click", () => { deps.stepSection(1); });
  // `#442 read-strip-order`. The strip moved on a desk, by its grip: pointer, keys, double-click home.
  listen<PointerEvent>(el("read-steer-grip"), "pointerdown", (event) => deps.onReadGripDown(event));
  listen<PointerEvent>(el("read-steer-grip"), "pointermove", (event) => deps.onReadGripMove(event));
  listen(el("read-steer-grip"), "pointerup", () => deps.onReadGripUp());
  listen(el("read-steer-grip"), "pointercancel", () => deps.onReadGripUp());
  listen(el("read-steer-grip"), "lostpointercapture", () => deps.onReadGripUp());
  listen<KeyboardEvent>(el("read-steer-grip"), "keydown", (event) => deps.onReadGripKey(event));
  listen(el("read-steer-grip"), "dblclick", () => { deps.moveReadSteer(null); });
  // `#2266`. The strip's width on a desk, by its right-edge handle.
  listen<PointerEvent>(el("read-steer-resize"), "pointerdown", (event) => deps.onReadResizeDown(event));
  listen<PointerEvent>(el("read-steer-resize"), "pointermove", (event) => deps.onReadResizeMove(event));
  listen(el("read-steer-resize"), "pointerup", () => deps.onReadResizeUp());
  listen(el("read-steer-resize"), "pointercancel", () => deps.onReadResizeUp());
  listen(el("read-steer-resize"), "lostpointercapture", () => deps.onReadResizeUp());
  listen<KeyboardEvent>(el("read-steer-resize"), "keydown", (event) => deps.onReadResizeKey(event));
  listen(el("read-steer-resize"), "dblclick", () => { deps.setReadSteerWidth(null); });
  // `#886 voice-page-autoplay`, `#3220 vibe-talk-reverse-autoplay`. The strip's three-way Autoplay
  // toggle, and the banner at the end of a sweep: its one click, and its ×.
  listen(el("read-autoplay"), "click", () => deps.cycleAutoplay());
  listen(el("autoplay-turn-go"), "click", () => deps.goOtherWay());
  listen(el("autoplay-turn-dismiss"), "click", () => deps.dismissAutoplayTurn());
  const win = deps.win();
  if (win !== null) listen(win, "resize", () => deps.placeReadSteer());
  listen(el("read-aloud"), "click", () => {
    // `#434 read-aloud-pause`: while a read is playing or held, this button is its Pause/Resume —
    // the media keys by another reach. Leaving the mode is what this button does with nothing
    // playing, and what Stop beside it does while a read plays
    // (`#442 read-strip-order`). `#451 read-strip-followups`: a read started with s outside the
    // mode pauses here too, where it used to enter the mode over a read still playing.
    if (deps.readInProgress()) {
      deps.toggleReadingPaused();
      return;
    }
    // A read still being fetched: this button says Stop there, and stops it — leaving the mode with
    // it where the mode is on, as its Stop always has (`leaveReadingMode`).
    if (deps.pendingRead() !== null) {
      deps.leaveReadingMode();
      return;
    }
    deps.setReadingMode(!deps.readingMode());
  });
  // `#2216`: the tile can be tapped from this moment (see preferenceswitches).
  const readTile = el("read-aloud") as { setAttribute?: (name: string, value: string) => void };
  if (typeof readTile.setAttribute === "function") readTile.setAttribute("data-wired", "true");
  listen(el("read-aloud-stop"), "click", () => deps.leaveReadingMode());
  // `#886 voice-page-autoplay`. Stop forgets a Hang up's halt, as nothing it stopped will end and go on.
  listen(el("read-aloud-stop"), "click", () => deps.forgetAutoplayHalt());
  // `#1967 vibe-talk-reader-pause-on-any-composer`. THE one focus choke point: every way of putting
  // the cursor into a reply composer — the row's Reply or Quote reply, the selection chip or its strip
  // twin, React, the dock icon, the Draft chip, a keyboard shortcut, a tap into the box itself — ends
  // in a `focusin` on one of the two reply composers, the docked `#reply-text` (moved between its
  // column hosts) or the floating `#quick-reply-text`. A playing read is held there, before any
  // microphone (the page's dictation, which guards itself too, or the keyboard's) can hear it.
  const doc = deps.doc();
  if (doc !== null) {
    // `#3238`: reply initiation itself pauses, synchronously on the press,
    // before any window opens or microphone starts; focus stays the net.
    listen<Event>(doc, "pointerdown", (event) => {
      const target = event && event.target as { closest?: (s: string) => unknown; id?: unknown } | null;
      if (target && typeof target.closest === "function"
        && target.closest(".reply-button, .quote-reply, #read-react, #quick-reply, .quick-reply-button, [data-shortcut='reply']")) {
        deps.pauseForComposer();
      }
    });
    listen<FocusEvent>(doc, "focusin", (event) => {
      const target = event && event.target as { readonly id?: unknown } | null;
      if (target && (target.id === "reply-text" || target.id === "quick-reply-text")) deps.pauseForComposer();
    });
  }
  return { unmount };
}
