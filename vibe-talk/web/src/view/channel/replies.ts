// A row's replies as the DOM draws them (`#624 voice-page-modularity`, moved from the legacy script into
// view/channel; `#228 reply-visible`, `#215 reply-coalesce`, `#267 quote-reply`): the circle's lift and the
// arrows' reach written only where they change, where a gathered reply's stack hangs, a gutter piece put
// or taken, and whether Reply can say "Quote" without moving its header line.

import { childByClass, nodeWithin } from "../dom/index.ts";
import { idsOf, rowShown } from "./rows.ts";

/**
 * A row remembering the reply parts built on it: its arrow (`replyArrow`) and its
 * thread-replies chip (`addThreadDecoration`), each `null` once the row is settled
 * as standing without one. Undefined is a row not yet settled.
 */
type ReplyPartRow = HTMLElement & {
  replyArrowButton?: HTMLElement | null;
  threadRepliesChip?: HTMLElement | null;
  gutterPieces?: Map<string, Element | null>;
};

/**
 * `#1976 vibe-talk-client-perf`. The arrow in `row`'s gutter, or null, from the
 * reference its builder left on the row rather than a walk of the row. A search's
 * full pass asks this of every mounted row twice (`renderReplyLinks`, then
 * `measureReplyArrows`), and `childByClass` remembers only what it FOUND, so every
 * row with no arrow — most of them — was walked whole, class by class, on every
 * pass. The remembered null is the point. A row no builder dressed (one a test or
 * a hand made) is walked once, and only where `data-reply-to` says an arrow could
 * stand — the frame writes that before any arrow is made — and what the walk
 * settles, found or not, is remembered the same way. A reference no longer in the
 * row is stale and settled again, so a part taken away is never dressed off-page.
 */
function replyArrowOf(row: Element): HTMLElement | null {
  const host = row as ReplyPartRow;
  const held = host.replyArrowButton;
  if (held !== undefined && (held === null || nodeWithin(row, held))) return held;
  const found = row.getAttribute("data-reply-to") ? childByClass(row, "reply-jump") : null;
  host.replyArrowButton = found;
  return found;
}

/**
 * `#1976 vibe-talk-client-perf`. The thread-replies chip on `row`, or null, as
 * `replyArrowOf` reads the arrow: `addThreadDecoration` leaves the chip or a null
 * on every row it dresses, which is every message row built, and it is the chip's
 * one maker, so the null stands. A row it never dressed is walked once and the
 * answer remembered; a chip no longer in the row is settled again.
 */
function threadRepliesChipOf(row: Element): HTMLElement | null {
  const host = row as ReplyPartRow;
  const held = host.threadRepliesChip;
  if (held !== undefined && (held === null || nodeWithin(row, held))) return held;
  const found = childByClass(row, "thread-replies");
  host.threadRepliesChip = found;
  return found;
}

/**
 * `#3363 vibe-talk-reply-bridges`. What one row's arrow draws, decided from
 * the rows the reader can see around it: whether what it answers stands
 * directly above it (`#214 reply-arrow`), and where it sits in a bridge of
 * consecutive replies to that one message, or null where it draws its own
 * arrow alone. A bridge's members all carry the bridge's own answer to
 * "adjacent": the spine meets the parent, or leaves diagonally, for every
 * branch on it, so the circle's pass joins them to the parent together.
 */
interface ReplyArrowPlace {
  adjacent: boolean;
  run: "first" | "middle" | "last" | null;
}

/**
 * `#3363 vibe-talk-reply-bridges`. Every arrowed row's place, by row.
 *
 * A run is two or more rows the reader can SEE, one after another with no
 * shown row between them, whose arrows name the same `data-reply-to`. What
 * the list holds but doesn't show can't join or break one: a search-hidden
 * row, a member of a collapsed read run and a row Hide read never drew all
 * leave their neighbours consecutive on screen, exactly as the adjacent
 * arrow already read the row above. Rows the page hasn't loaded aren't in
 * `rows` at all, so a run at the head of the loaded stretch is simply the
 * replies drawn there, and an older page arriving above decides it again.
 *
 * A shown row that isn't an ordinary reply breaks the run it stands in,
 * because a spine drawn through it would claim a connection its own row
 * doesn't make. That covers a message answering something else or nothing
 * (mixed replies, replies separated in All), the line of a collapsed read
 * run, and an island's gap seam, which has no ids of its own, so a bridge
 * never crosses messages that aren't loaded. A search's unmatched line, a
 * day's rule and a bookmark are only room above a row, which the measuring
 * pass crosses, as the adjacent arrow always crossed what a search hides.
 * A row holding the target itself — a combined row or a cycle in a
 * provider's pointers — breaks one as well, after which the replies below
 * can meet that row as their parent. Gathered rows (`stacked`) keep the
 * bridge they already have, so they break a run too rather than growing a
 * second one. A fold changes only a
 * row's height, which the stylesheet's spine follows, so folded and open
 * rows run together.
 *
 * Only the first row of a run can be adjacent to anything, so the run is
 * adjacent where the shown row above it holds the target and isn't a read
 * run's line. Every other shape — the parent further up, off screen above
 * the loaded stretch, hidden, or not loaded — is the disconnected bridge,
 * whose one diagonal head points at nothing drawn.
 */
function replyArrowPlaces(rows: readonly Element[], stacked: ReadonlySet<Element>): Map<Element, ReplyArrowPlace> {
  const places = new Map<Element, ReplyArrowPlace>();
  const targetOf = (row: Element): string => String(row.getAttribute("data-reply-to") || "");
  // The shown row above each row, hidden rows included: a hidden arrow
  // keeps the style the screen above it gives it, as it always did.
  const aboveOf = new Map<Element, Element | null>();
  let above: Element | null = null;
  for (const row of rows) {
    aboveOf.set(row, above);
    if (rowShown(row)) above = row;
  }
  const adjacentTo = (over: Element | null, row: Element): boolean =>
    over !== null && over.getAttribute("data-read-run") !== "head" &&
    idsOf(over).includes(targetOf(row));
  const ordinary = (row: Element): boolean => {
    const target = targetOf(row);
    return Boolean(target) && replyArrowOf(row) !== null && !stacked.has(row) &&
      row.getAttribute("data-read-run") !== "head" && !idsOf(row).includes(target);
  };
  const shown = rows.filter((row) => rowShown(row));
  for (let at = 0; at < shown.length;) {
    const row = shown[at] as Element;
    if (!ordinary(row)) {
      at += 1;
      continue;
    }
    let end = at + 1;
    while (end < shown.length && ordinary(shown[end] as Element) &&
      targetOf(shown[end] as Element) === targetOf(row)) end += 1;
    if (end - at >= 2) {
      const adjacent = adjacentTo(aboveOf.get(row) ?? null, row);
      for (let one = at; one < end; one += 1) {
        places.set(shown[one] as Element, {
          adjacent,
          run: one === at ? "first" : one === end - 1 ? "last" : "middle",
        });
      }
    }
    at = end;
  }
  for (const row of rows) {
    if (!replyArrowOf(row) || places.has(row)) continue;
    places.set(row, { adjacent: adjacentTo(aboveOf.get(row) ?? null, row), run: null });
  }
  return places;
}

/** Lift `row`'s circle up its side, or put it back on the corner, where that differs. `#228`. */
function setMarkerLift(row: Element, lift: boolean): void {
  if (lift !== row.hasAttribute("data-reply-lift")) {
    if (lift) row.setAttribute("data-reply-lift", "true");
    else row.removeAttribute("data-reply-lift");
  }
}

/** Write one arrow's reach and its distance, and clear the other distance, where they differ. */
function setArrowReach(arrow: HTMLElement, reach: string, property: string, value: string, other: string): void {
  if (arrow.getAttribute("data-reply-reach") !== reach) arrow.setAttribute("data-reply-reach", reach);
  if (arrow.style.getPropertyValue(property) !== value) arrow.style.setProperty(property, value);
  if (arrow.style.getPropertyValue(other) !== "") arrow.style.removeProperty(other);
}

/** Whether `row` holds only replies a gathered thread put in this list, which are not the list's own. */
const fromGatheredThread = (row: Element): boolean => row.hasAttribute("data-gathered-thread");

/**
 * What the row's speaker and shape put its left edge at, in the words web/voice.css keys a gathered
 * reply's inset on (`data-stack-under`): the stack hangs one gutter in from its parent's edge, so the
 * bridge's spine is under the parent and comes out of its foot whoever sent it.
 */
function stackUnder(row: Element): string {
  const who = row.getAttribute("data-who");
  if (row.getAttribute("data-is-reply") === "true") return who === "me" ? "me-reply" : "reply";
  return who === "me" || who === "coder" ? who : "third";
}

/**
 * Put `make()` at the head of `row` when `wanted` and it is not there, and take it away when not.
 *
 * `#1976 vibe-talk-client-perf`: matched on the whole class attribute, in a plain
 * loop over the row's own children. Both pieces this is asked for are made wearing
 * that one class and no other (`bridgePiece`, `ungatherButton`), and a search's
 * full pass asks after both on every mounted row, so spreading the children and
 * splitting every class attribute was allocation for a question one comparison
 * answers. Exact is also the truer match: an unpacked block's pack triangle wears
 * `reply-ungather unpack-pack` for the X's drawing, and it is not the gathering's
 * X for this to take away.
 */
function gutterPiece(row: Element, name: string, wanted: boolean, make: (row: Element) => Node): void {
  // `#1976 vibe-talk-client-perf`: the piece this row was last settled with,
  // null included, as `replyArrowOf` remembers the arrow. This is the one
  // maker and taker of both pieces (the pack triangle wears another class
  // besides), and every tools pass asks after both on every mounted row, so
  // the child walk was two scans of every row's children per press to
  // learn what the last pass settled. A piece no longer in the row — its
  // children replaced wholesale — is stale and settled by the walk again.
  const host = row as ReplyPartRow;
  const pieces = host.gutterPieces ?? (host.gutterPieces = new Map());
  let held = pieces.get(name);
  if (held === undefined || (held !== null && held.parentNode !== row)) {
    held = null;
    const kids = row.children;
    for (let at = 0; at < kids.length; at += 1) {
      const kid = kids[at] as Element;
      if (String(kid.className || "") === name) {
        held = kid;
        break;
      }
    }
    pieces.set(name, held);
  }
  if (wanted && !held) {
    const made = make(row) as Element;
    row.replaceChildren(made, ...row.children);
    pieces.set(name, made);
  } else if (!wanted && held) {
    row.removeChild(held);
    pieces.set(name, null);
  }
}

/**
 * Where everything on a row's header line stands: the line's height, the top of each thing on it
 * measured from the line's own top, and the author's width. Empty where the engine lays nothing out.
 */
function headerLayout(meta: Element | null | undefined): number[] {
  if (!meta || typeof meta.getBoundingClientRect !== "function") return [];
  const line = meta.getBoundingClientRect();
  const kids = meta.children || [];
  const tops: number[] = [];
  for (let at = 0; at < kids.length; at += 1) {
    const kid = kids[at] as Element;
    if (typeof kid.getBoundingClientRect !== "function") continue;
    const box = kid.getBoundingClientRect();
    tops.push(box.top - line.top);
    // `#377 compact-collapsed-rows`. The name gives way on a full line, so a longer label can cut it
    // without moving anything up or down: its width is part of where it stands.
    if (String(kid.className || "").split(" ").includes("msg-author")) tops.push(box.width);
  }
  return [line.height, ...tops];
}

/**
 * `#267 quote-reply`. Whether `button` can read `full` without moving anything on its row's header
 * line from where it stands as `plain`: drawn both ways in one go, which the reader never sees, and
 * measured. Leaves the button as `full`, and its width as `plain` in `quoteWidth`, for
 * `drawReplyLabel` to finish.
 */
function quoteLabelFits(button: HTMLElement & { quoteWidth?: string }, plain: string, full: string): boolean {
  // The header line itself, not the row's controls that Reply is held among (`#377`).
  const held = button.parentNode;
  const meta = (held && String((held as Element).className || "") === "row-acts" ? held.parentNode : held) as Element | null;
  if (!meta || typeof button.getBoundingClientRect !== "function") return true;
  button.removeAttribute("data-quote");
  button.style.width = "";
  button.textContent = plain;
  const before = headerLayout(meta);
  const plainWidth = button.getBoundingClientRect().width;
  button.quoteWidth = `${plainWidth}px`;
  button.setAttribute("data-quote", "true");
  button.textContent = full;
  // `#377 compact-collapsed-rows`. A collapsed row in a narrow list draws no Reply until words of it
  // are selected, and then draws it whole: there is no plain label in place to keep the line as it was.
  // Unless whole it takes the header onto a second line, which a time that says its day leaves less
  // room for (`#729 vt-older-message-dates`): then "Quote", at its own width.
  if (!(plainWidth > 0)) {
    button.quoteWidth = "";
    return (headerLayout(meta)[0] ?? 0) <= (before[0] ?? 0) + 0.5;
  }
  const after = headerLayout(meta);
  return before.length === after.length && before.every((value, at) => Math.abs(value - (after[at] as number)) <= 0.5);
}

export { fromGatheredThread, gutterPiece, headerLayout, quoteLabelFits, replyArrowOf, replyArrowPlaces, setArrowReach, setMarkerLift, stackUnder, threadRepliesChipOf };
export type { ReplyArrowPlace };
