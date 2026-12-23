// The document bookmark's place (`#3400 document-bookmarks`): which chunk a
// press bookmarks, and where a kept bookmark stands in a copy that may have
// changed since it was made. Pure over measured spans and block words, so
// the boundaries are testable without a scroller; the reader owns the line,
// the buttons and every scroll write.
//
// A chunk is exactly one block of the one block model (`blocks.ts`), so a
// place here is a block index — the same index the read speaks, the light
// lights and the navigator ticks, and the three can't disagree.

/** One kept bookmark: the block it stands before, and that block's words. */
export interface DocBookmark {
  /** The block index the line stands before, as the block model counts. */
  readonly block: number;
  /** A short fingerprint of that block's words (`bookmarkWords`). */
  readonly words: string;
}

/** One measured block's vertical span, in viewport coordinates. */
export interface BookmarkSpan {
  readonly top: number;
  readonly bottom: number;
}

/**
 * The chunk a press bookmarks with no read standing: the first whose START
 * stands on the screen, its top inside the band the reader sees. A chunk
 * that started above the fold and merely runs through the screen isn't it,
 * which is why this isn't the Read button's first-meaningful-visible rule
 * (`firstvisible.ts`) — that rule deliberately accepts a chunk well under
 * way, because a read should start on what's in front of the reader.
 *
 * Half a pixel of tolerance at the top edge (R11): a scroll write lands on
 * a whole pixel, so a chunk standing exactly at the fold can measure a
 * fraction above it and still be the first start the reader sees.
 *
 * Where no chunk starts on the screen, the chunk covering it takes the
 * bookmark before itself. One huge paragraph or table can fill the whole
 * band, and refusing there would leave the press doing nothing in exactly
 * the documents that need bookmarks most. Blocks nest, so a nested list
 * item and every item around it can cover the band at once: the deepest —
 * the shortest span, the last of equals — is the chunk the reader is
 * actually in. Null only where nothing stands in the band at all.
 */
export function bookmarkChunkOnScreen(
  spans: readonly (BookmarkSpan | null)[],
  band: { top: number; foot: number },
): number | null {
  let covering: number | null = null;
  let coveringSpan: BookmarkSpan | null = null;
  for (let at = 0; at < spans.length; at += 1) {
    const span = spans[at];
    // An unmeasurable block — one that drew no box at all — starts nothing
    // and covers nothing, and it mustn't refuse the press for the document.
    if (span === null || span === undefined) continue;
    if (span.top >= band.top - 0.5 && span.top < band.foot) return at;
    if (span.bottom > band.top && span.top < band.foot &&
        (coveringSpan === null || span.bottom - span.top <= coveringSpan.bottom - coveringSpan.top)) {
      covering = at;
      coveringSpan = span;
    }
  }
  return covering;
}

/**
 * A short fingerprint of one block's words: enough to find the same
 * paragraph in a changed copy, small enough that five hundred documents'
 * state stays well under the synced setting's size limit, and no words of
 * the document themselves. Whitespace and case don't count, since a
 * reflowed or re-cased paragraph is still the reader's place. Two
 * independent 32-bit hashes, because one would collide often enough across
 * a huge document's blocks to matter, and this has to be synchronous.
 */
export function bookmarkWords(text: string): string {
  const settled = text.replace(/\s+/g, " ").trim().toLowerCase();
  let first = 0x811c9dc5;
  let second = 0x01000193 ^ settled.length;
  for (let at = 0; at < settled.length; at += 1) {
    const code = settled.charCodeAt(at);
    first = Math.imul(first ^ code, 0x01000193);
    second = Math.imul(second ^ (code + at), 0x85ebca6b);
    second ^= second >>> 13;
  }
  const hex = (value: number): string => (value >>> 0).toString(16).padStart(8, "0");
  return hex(first) + hex(second);
}

/**
 * Where a kept bookmark stands in `texts`, the blocks of the copy drawn
 * now. The line follows its paragraph where the words survive — a section
 * added above it shouldn't leave the bookmark on whatever paragraph now
 * holds that number — and the nearest survivor wins where a document
 * repeats a paragraph word for word. Where the words don't survive, the
 * index stands, clamped: an edited paragraph is still the reader's place,
 * and dropping the line would punish them for somebody else's edit. Null
 * only where the document has no blocks to stand before.
 */
export function bookmarkBlockIn(
  bookmark: DocBookmark,
  texts: readonly string[],
): number | null {
  if (texts.length === 0) return null;
  let nearest: number | null = null;
  for (let at = 0; at < texts.length; at += 1) {
    if (bookmarkWords(texts[at]!) !== bookmark.words) continue;
    if (nearest === null || Math.abs(at - bookmark.block) < Math.abs(nearest - bookmark.block)) {
      nearest = at;
    }
  }
  if (nearest !== null) return nearest;
  return Math.max(0, Math.min(bookmark.block, texts.length - 1));
}

/** A kept value as a bookmark, or null where it isn't one. */
export function asDocBookmark(value: unknown): DocBookmark | null {
  if (!value || typeof value !== "object" || Array.isArray(value)) return null;
  const record = value as { b?: unknown; w?: unknown };
  if (typeof record.b !== "number" || !Number.isInteger(record.b) || record.b < 0) return null;
  if (typeof record.w !== "string" || !/^[0-9a-f]{16}$/.test(record.w)) return null;
  return { block: record.b, words: record.w };
}
