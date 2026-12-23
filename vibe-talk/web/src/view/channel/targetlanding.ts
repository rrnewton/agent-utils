// The one landing for a jump target (`#2617 vibe-talk-jump-target-stays-put`, owner rule 370 /
// ui-rules R12, owner 2026-11-30 on DRY): every way the reader is taken to a named message — a
// link, a bookmark, a back-link, a reply arrow, a reply count, a search hit, a Draft chip jump
// (`#2815`) — places its row
// through here, and only here is the stay-put hold armed (`jumpanchor.ts`): the row is opened
// whole, placed by the caller's one placement (centred, at the head, at the bookmark's line),
// and then held where the placement put it, so rows loading above or below it afterwards fill
// in around it and never move it. No caller arms the hold itself; a static test in tests/js
// fails if the hold is noted anywhere else. The hold's release is the jump anchor's own (the
// reader scrolls, the list's context changes, the next landing takes it).

/** What the one target landing asks of the page. */
export interface TargetLandingDependencies {
  /** Open `row` whole, as every landing does (`#1585 linked-message-always-expanded`). */
  expand(row: HTMLElement): void;
  /** Arm the stay-put hold on `row`, holding message `id` (the jump anchor's note). */
  note(row: HTMLElement, id: string): void;
  /**
   * Stamp the jump as the reader's input on the list `row` stands in (`#2373`). A reply arrow,
   * a search hit, a bookmark or a link is a button, so no hand listener sees the reader move;
   * this landing is the one place every one of them arrives, a read's own advance included —
   * the reader is being taken somewhere either way, and a place owed from before it must not
   * put them back. Optional for doubles.
   */
  noteReaderJump?(row: HTMLElement): void;
}

/** The one target landing's command. */
export interface TargetLanding {
  /**
   * Land on `row`, holding message `id`: open it whole, place it with `place` (the caller's
   * geometry for this kind of jump), then arm the stay-put hold where the placement left it.
   * True when a row was landed on.
   */
  landOnTarget(row: HTMLElement | null | undefined, id: string, place: (row: HTMLElement) => void): boolean;
}

/** Make the one target landing from the page's expansion and hold. */
export function createTargetLanding(deps: TargetLandingDependencies): TargetLanding {
  return {
    landOnTarget(row, id, place) {
      if (!row) return false;
      if (deps.noteReaderJump) deps.noteReaderJump(row);
      deps.expand(row);
      place(row);
      deps.note(row, String(id));
      return true;
    },
  };
}
