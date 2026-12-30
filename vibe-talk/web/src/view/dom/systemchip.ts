// The word this server's own infrastructure wears, wherever a surface shows it
// (`#3469 system-messages-page`). It lives with the DOM primitives rather than in the
// channel view because it knows nothing about channels — a kind string in, a chip and
// an attribute out — and a transcript day needs the same words for a reference to a
// definition answer that a channel row does for the answer itself.

import { setAttributeIfChanged, setHiddenIfChanged, setTextIfChanged } from "./changes.ts";
import { childByClass } from "./tree.ts";

/**
 * The word infrastructure wears in a meta line, built hidden beside Pinned's chip on
 * every surface that can show it — a message row, both cards, the header card, a picker
 * row and a transcript chunk — and dressed by `dressSystemMark`. In words, as Pinned is,
 * and at full strength: dimming already means read here, and this traffic carries no
 * read state at all, so a quieter row would be the wrong claim rather than a milder one.
 * Its own span rather than part of the author line, because the dress hides that line
 * for `me` and `coder` rows and swaps it for "reading" during a read.
 */
export function systemChip(): HTMLElement {
  const chip = document.createElement("span");
  chip.className = "system-chip";
  chip.hidden = true;
  // No words until it's shown: a card's facts line is read whole in places,
  // and "7hSystem" on an ordinary thread would be this chip talking out of turn.
  return chip;
}

/**
 * Dress `row`'s system mark from what the page holds now: `data-system`, and
 * the chip shown with the server's kind in its tooltip alone, or hidden where
 * `kind` is null. A row is built with it and the dress pass revisits it,
 * because a placed far search card meets no dress pass at all while a row
 * kept across a classification change — the owner's reply surfacing a
 * thread, say — would otherwise keep a stale attribute. The kind is never matched on, and the stamp's `source` isn't
 * shown at all: that's the server's bookkeeping.
 */
export function dressSystemMark(row: Element, kind: string | null): void {
  setAttributeIfChanged(row, "data-system", kind === null ? "false" : "true");
  const chip = childByClass(row, "system-chip");
  if (!chip) return;
  setHiddenIfChanged(chip, kind === null);
  setTextIfChanged(chip, kind === null ? "" : "System");
  setAttributeIfChanged(chip, "title",
    kind === null ? "" : `This server's own infrastructure (${kind}). It carries no read state.`);
}
