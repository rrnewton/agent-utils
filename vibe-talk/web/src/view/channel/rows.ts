// A drawn row of messages, read back (`#624 voice-page-modularity`, moved from the legacy script into
// view/channel): whether it is a message row, which messages and ids it stands for and when they were
// sent, whether it is shown, the row standing for one folded into a run, a message's top within it,
// its buttons, its author's label, its place for the bookmark, and finding a message's row in a list.

import type { Message } from "../../contract/index.ts";
import { anchorOfMessage } from "../../core/annotations/index.ts";
import { childByClass } from "../dom/index.ts";
// The system chip is a DOM primitive now (`#3469` review: a transcript day wears the
// same words); re-exported here so the channel surfaces keep naming the rows owner.
export { dressSystemMark, systemChip } from "../dom/index.ts";

/** A row the legacy script drew, carrying the messages it stands for (set as it draws the row). */
type RowElement = Element & { messages?: Message[] };

/** Whether `row` is a message the filters judge: it declares what it is findable by (`searchable`). */
const isMessageRow = (row: Element): boolean => row.getAttribute("data-search") !== null;

/**
 * The messages a rendered row stands for, oldest first.
 *
 * Held ON the element, because the row already is this page's record of what it is showing and a
 * second map keyed by id would have to be kept in step with a list three different reads rebuild.
 */
const rowMessages = (row: Element | null | undefined): Message[] => (row && (row as RowElement).messages) || [];

/**
 * Every Discord id a row stands for, oldest first.
 *
 * Read from the ATTRIBUTE rather than from `rowMessages`, because that is the idiom every other
 * derivation in `renderChannelRows` follows and because it keeps the grouping visible in the
 * document rather than only in a property a debugger has to be told about. `discordNode` writes
 * both from the same array, so they cannot disagree.
 *
 * `#1976 vibe-talk-client-perf`: the split is remembered by the attribute's own
 * string, so the attribute stays the truth — a row regrouped under another
 * `data-ids` simply asks under another key — while a full pass asking every
 * mounted row, several times over, stops splitting and filtering the same words
 * on every ask. The remembered array is shared between asks, so callers read it
 * and never write it (audited where this landed: no caller pushes, splices or
 * sorts what it is handed; one that wants its own copies it). The memory is let
 * go whole past a size no list mounts, rather than grown by every channel a long
 * session visits.
 */
const idsSplit = new Map<string, string[]>();

const idsOf = (row: Element | null | undefined): string[] => {
  const words = String((row && row.getAttribute("data-ids")) || "");
  let ids = idsSplit.get(words);
  if (ids === undefined) {
    if (idsSplit.size >= 32768) idsSplit.clear();
    ids = words.split(" ").filter(Boolean);
    idsSplit.set(words, ids);
  }
  return ids;
};

/** The time a row was sent, in milliseconds, from its first message; NaN when it cannot be read. */
const rowSentMs = (row: Element): number => Date.parse(String((rowMessages(row)[0] || ({} as Partial<Message>)).timestamp || ""));

/**
 * `#2422 search-hits-vanish-after-redraw`: the mark of a placed search result in a list — a server
 * hit standing as a card or a quoted row (olderwalks `placeServerHits`). Those rows are not the
 * store's, so a redraw that builds the list from the store's groups keeps them where they stand
 * instead of removing them: while the search stands they are pinned residents of the list, and
 * only placement (a new answer, a closed search) takes them away.
 */
const SERVER_HIT_MARK = "data-server-hit";

/** Where a placed result stands in time, in milliseconds, as placement noted it. */
const SERVER_HIT_AT = "data-hit-at";

/** `#2426` R4: the mark of a far search hit's seam, placed and kept with the results (olderwalks `hitSeams`). */
const HIT_SEAM_MARK = "data-hit-seam";

/** Whether `row` is a placed search result, or a far result's seam placed with them. */
const isPlacedHit = (row: Element): boolean => row.getAttribute(SERVER_HIT_MARK) !== null || row.getAttribute(HIT_SEAM_MARK) !== null;

/** The placed search results among `list`'s children, in list order. */
const placedHitsOf = (list: Element): Element[] => [...list.children].filter(isPlacedHit);

/**
 * Put each of `hits` (oldest first) in `list` in time order among its message rows: before the
 * first message row sent after it, else at the end. The one placement rule, shared by placement
 * and by every redraw that keeps the placed results; a result already standing there is not moved.
 */
const insertPlacedHits = (list: Element, hits: readonly { at: number; node: Element }[]): void => {
  for (const { at, node } of hits) {
    let before: Element | null = null;
    for (const row of list.children) {
      if (isPlacedHit(row) || !isMessageRow(row)) continue;
      const sent = rowSentMs(row);
      if (Number.isFinite(sent) && sent > at) {
        before = row;
        break;
      }
    }
    if (node.parentNode !== list || node.nextElementSibling !== before) list.insertBefore(node, before);
  }
};

/**
 * After a redraw of `list`, the placed results that stood in it before (`hits`) stand again in
 * time order among the rows drawn — except one whose message the redraw now draws as a real row,
 * which goes, as placement would drop it (`#1864`: a hit is never drawn beside its own row).
 */
const keepPlacedHits = (list: Element, hits: readonly Element[]): void => {
  if (hits.length === 0) return;
  const drawn = new Set([...list.children].filter((row) => !isPlacedHit(row)).flatMap(idsOf));
  const staying: { at: number; node: Element }[] = [];
  for (const node of hits) {
    // `#2426` R4 (review 2c99 item 7): a far hit's seam goes with its hit once the hit is drawn as a real
    // row, however it came to be held (a walk back, a live arrival), as the card does.
    const seamOf = node.getAttribute(HIT_SEAM_MARK);
    if ((seamOf !== null && drawn.has(seamOf)) || idsOf(node).some((id) => drawn.has(id))) {
      if (node.parentNode === list) list.removeChild(node);
      continue;
    }
    staying.push({ at: Number(node.getAttribute(SERVER_HIT_AT)), node });
  }
  staying.sort((a, b) => a.at - b.at);
  insertPlacedHits(list, staying);
};

/**
 * Order `list` as `next` with the fewest moves, passing over the placed results where they stand
 * (`#2422`); `keepPlacedHits` then puts those back in time order among the rows.
 */
const orderRows = (list: Element, next: readonly Element[]): void => {
  let at = 0;
  for (const wanted of next) {
    while (list.children[at] && isPlacedHit(list.children[at] as Element)) at += 1;
    if (list.children[at] !== wanted) list.insertBefore(wanted, list.children[at] ?? null);
    at += 1;
  }
};

/** The time a row's newest message was sent, in milliseconds; NaN when it cannot be read. */
const rowNewestMs = (row: Element): number => {
  const held = rowMessages(row);
  return Date.parse(String((held[held.length - 1] || ({} as Partial<Message>)).timestamp || ""));
};

/**
 * Whether the reader can see `row` in the list: not hidden, and not filtered out by the search.
 * `#1976`: matched in place, not split — whole-list passes ask this of every
 * mounted row several times a press, and the split allocated a word list per ask.
 */
const rowShown = (row: Element): boolean => !(row as HTMLElement).hidden && !/(^|\s)search-hidden(\s|$)/.test(String(row.className));

/** The row on screen standing for `row`: itself, or the line of the collapsed run it is hidden in. */
function shownRowFor<T extends Element>(row: T | null | undefined): T | null | undefined {
  if (!row || row.getAttribute("data-read-run") !== "member" || !row.parentNode) return row;
  // A run's rows are the same kind of element as the row asked about.
  const rows: Element[] = [...row.parentNode.children];
  for (let at = rows.indexOf(row); at >= 0; at -= 1) {
    const sibling = rows[at];
    if (sibling && sibling.getAttribute("data-read-run") === "head") return sibling as T;
  }
  return row;
}

/** The row standing for `row` on the screen — itself, or the line of its collapsed run — or null when none does. */
function standingRow<T extends Element>(row: T | null | undefined): T | null {
  const shown = row ? shownRowFor(row) : null;
  return shown && rowShown(shown) ? shown : null;
}

/**
 * Where message `id` stands in `row`, in the viewport, as the top of a row of its own would: the row's
 * top, less the parts of a combined row (`glom`) drawn above it. A combined row draws each of its
 * messages as a block of its `.body`, in order, so the second half of a long post split in two starts
 * as far below the row's first block as the first half is tall — and, as a row of its own in the
 * Pinned list, its text started right under the author line. The row's own top for its first message,
 * for a row that holds no such message (a run's line, the message standing in for one a filter hides),
 * and for a block its fold has cut off out of sight.
 *
 * From review: a pin found as the second part of a split post was put back by the row's top, and so
 * lower on the screen, by the height of the part above it, than it stood in the Pinned list.
 */
function messageTop(row: Element, id: string | null): number {
  const top = row.getBoundingClientRect().top;
  const ids = idsOf(row);
  const at = id === null ? -1 : ids.indexOf(id);
  if (at <= 0) return top;
  const body = childByClass(row, "body");
  if (!body || body.children.length !== ids.length) return top;
  // The body holds a child per id, checked just above, so both indexes are inside it.
  const start = (body.children[at] as Element).getBoundingClientRect().top;
  if (start >= body.getBoundingClientRect().bottom) return top;
  return top + start - (body.children[0] as Element).getBoundingClientRect().top;
}

const doneButtonOf = (row: Element): HTMLElement | null => childByClass(row, "done-button");

const notNoiseButtonOf = (row: Element): HTMLElement | null => childByClass(row, "not-noise-button");

/** How a row names its author: the display name, and `(bot)` when it is one. */
function authorLabel(row: Element): string {
  const name = row.getAttribute("data-author") || "";
  return row.getAttribute("data-author-bot") === "true" ? `${name} (bot)` : name;
}

/** The anchor for the line just above `row` (`above`), or just below it (`below`). */
function anchorOfRow(row: Element, place: "above" | "below"): ReturnType<typeof anchorOfMessage> | null {
  const held = rowMessages(row);
  const message = place === "below" ? held[held.length - 1] : held[0];
  return message ? anchorOfMessage(message, place) : null;
}

/** The row of `list` holding message `id`, or null. */
function rowIn(list: Element, id: unknown): HTMLElement | null {
  return ([...list.children].find((row) => idsOf(row).includes(String(id))) as HTMLElement | undefined) || null;
}

/** The view each row was built for, noted as it is built (`noteRowBuilt`). */
const rowBuiltFor = new WeakMap<Element, string>();

/**
 * What a build puts on a row, and what the dress paints on it, is the view's: a thread's tag
 * and gather button in Main and in All, neither in the thread's own list; its strip in All
 * alone; its unread count in Main alone. So a row is noted by the view it was built for, and
 * a draw for another view builds it again, as a fresh draw would.
 */
const builtForView = (view: string): string => view;

/** Note the view `row` is being built for, as its draw begins. */
const noteRowBuilt = (row: Element, view: string): void => {
  rowBuiltFor.set(row, builtForView(view));
};

/**
 * Put `groups` on `list`, patching in place (`#1229 keyed-row-patching`): a row whose messages
 * are the very objects it was drawn from keeps its node — its height, its fold, and any
 * selection in it — changed and new groups are built by `build`, gone ones removed, and the
 * rest moved to order. `kept` rows stand above the patched part, untouched, in their order.
 * What a row shows that lives outside its messages (a Done, a fold, a summary) is the dress
 * pass's, which runs after every redraw as it always did. `unchanged` says when a drawn
 * message and an incoming one are the same message: the very object, where the store holds
 * the copies a row was drawn from; word for word (`sameMessage`), where a redraw is handed
 * fresh copies of the same page and no store stands behind it. `view`, when given, is the
 * view being drawn: a row built for another view is built again, as a fresh draw would.
 */
const patchRows = (
  list: Element,
  groups: readonly (readonly Message[])[],
  build: (group: Message[]) => Element,
  kept: readonly Element[] = [],
  unchanged: (drawn: Message, incoming: Message) => boolean = (drawn, incoming) => drawn === incoming,
  view?: string,
): void => {
  // `#2422`: the placed search results are not the store's rows; they are kept, not patched.
  const hits = placedHitsOf(list);
  const byKey = new Map<string, Element[]>();
  for (const row of [...list.children].filter((child) => !isPlacedHit(child)).slice(kept.length)) {
    const key = idsOf(row).join(" ");
    const held = byKey.get(key);
    if (held) held.push(row);
    else byKey.set(key, [row]);
  }
  const next: Element[] = [...kept];
  for (const group of groups) {
    const key = group.map((message) => String(message.id)).join(" ");
    let row = byKey.get(key)?.shift();
    if (row) {
      const drawn = rowMessages(row);
      // A build puts on a row what the view it is built for has (a thread's tag, in Main and
      // All; not in the thread's own list), so a row built for another view is built again.
      const builtFor = rowBuiltFor.get(row);
      if (drawn.length !== group.length || group.some((message, at) => !unchanged(drawn[at] as Message, message)) ||
        (view !== undefined && builtFor !== undefined && builtFor !== builtForView(view))) {
        row = undefined;
      }
    }
    next.push(row ?? build(group as Message[]));
  }
  const keep = new Set(next);
  for (const row of [...list.children]) if (!keep.has(row) && !isPlacedHit(row) && row.parentNode === list) list.removeChild(row);
  orderRows(list, next);
  keepPlacedHits(list, hits);
  listDraws.set(list, (listDraws.get(list) ?? 0) + 1);
};

/** How many times a list has been drawn (`patchRows`), by list. */
const listDraws = new WeakMap<Element, number>();

/** How many times `list` has been drawn (`patchRows`). */
const listDrawCount = (list: Element): number => listDraws.get(list) ?? 0;

export {
  HIT_SEAM_MARK,
  SERVER_HIT_AT,
  SERVER_HIT_MARK,
  anchorOfRow,
  authorLabel,
  doneButtonOf,
  idsOf,
  insertPlacedHits,
  isMessageRow,
  isPlacedHit,
  keepPlacedHits,
  listDrawCount,
  messageTop,
  notNoiseButtonOf,
  noteRowBuilt,
  orderRows,
  patchRows,
  placedHitsOf,
  rowIn,
  rowMessages,
  rowNewestMs,
  rowSentMs,
  rowShown,
  shownRowFor,
  standingRow,
};
export type { RowElement };
