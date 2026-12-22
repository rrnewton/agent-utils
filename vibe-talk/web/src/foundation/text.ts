// Small text helpers for sentences the page writes (`#624 voice-page-modularity`, moved from the
// legacy script).

/** `text` with its first letter capitalised, for a name that opens a sentence. */
export function sentenceStart(text: string): string {
  return text.charAt(0).toUpperCase() + text.slice(1);
}

/**
 * `text` with its timestamp citations removed, for the device voice:
 * the Markdown form `[(09:51 ↩)](<address>)` in a raw answer and the
 * plain rendered `(09:51 ↩)` / `(09:51 ↗)` in a drawn block. Mirrors
 * speakable.rs `drop_timestamp_citations` (`#1823`).
 */
export function withoutTimestampCitations(text: string): string {
  return text
    .replace(/\[\(\d{1,2}:\d{2}(?::\d{2})?\s*[↩↗]\)\]\([^)]*\)/g, "")
    .replace(/\(\d{1,2}:\d{2}(?::\d{2})?\s*[↩↗]\)/g, "")
    .replace(/ +([.,;:!?])/g, "$1")
    .replace(/\s+/g, " ")
    .trim();
}

/**
 * `reader-highlight-sync`. How many characters of a drawn sentence are said: its timestamp
 * citations (`#1823`) are not, so they weigh nothing in the sentence light's shares — weighted
 * as text, a Discuss summary's light spent a fifth of the block on citations nobody says
 * (measured). A sentence of nothing but a citation and its stop is said as nothing.
 */
export function spokenSentenceLength(text: string): number {
  const spoken = withoutTimestampCitations(text);
  return /^[\s.,;:!?…]*$/.test(spoken) ? 0 : spoken.length;
}

/**
 * `#3208 vt-channel-alpha`: channels alphabetical by the name the picker
 * shows (alias first, leading '#' already off), never addition order. The
 * glossary's rule: case- and accent-insensitive, numbers as numbers
 * (builds2 before builds10), then the name as written, then id, so two
 * channels sharing a name never swap between redraws. DMs, group DMs and
 * thread containers are channels here and sort by that same shown name;
 * there is no recent or favourite section to keep on top. Service groups
 * stay in the server's order, alphabetical inside each.
 */
export function channelsAlphabetical<T extends { id: unknown }>(
  channels: readonly T[], nameOf: (channel: T) => string,
): T[] {
  return [...channels].sort((a, b) => {
    const left = nameOf(a);
    const right = nameOf(b);
    const order = left.localeCompare(right, undefined, { sensitivity: "base", numeric: true });
    if (order !== 0) return order;
    if (left !== right) return left < right ? -1 : 1;
    return String(a.id) < String(b.id) ? -1 : String(a.id) > String(b.id) ? 1 : 0;
  });
}

/**
 * `#3364 search-spaces`: where a search term occurs in `text`, as `[start, end]` pairs in
 * `text`'s own offsets. A term arrives folded (or against lower-cased text, as highlighting
 * has it), and one space at either edge asks for a word boundary there — the edge of the
 * text, or a neighbour that isn't alphanumeric (`\p{Alphabetic}` or `\p{N}`, the same set
 * the server's `char::is_alphanumeric` and the language's word-aligned test use; `_` isn't
 * in it). The spaces aren't part of any range. Overlapping occurrences all count, since a
 * rejected one must never step over a hit that starts inside it (`aa ` fails at 0 in "aaa"
 * and hits at 1). The test lives here, below both the search language and the views that
 * paint its hits, so the matcher, the typing fast pass, link checks and every marker read
 * the one rule instead of drifting apart; a typed term never becomes a regular expression — this only asks whether
 * one neighbour character is alphanumeric.
 */
const SEARCH_WORD_CHARACTER = /[\p{Alphabetic}\p{N}]/u;

function searchTermRangeFrom(text: string, marked: string, from: number): [number, number] | null {
  const before = marked.startsWith(" ");
  const after = marked.length > 1 && marked.endsWith(" ");
  const term = marked.replace(/^ +| +$/g, "");
  if (term === "") return null;
  for (let at = text.indexOf(term, from); at >= 0; at = text.indexOf(term, at + 1)) {
    const end = at + term.length;
    const left = at === 0 ? undefined : Array.from(text.slice(Math.max(0, at - 2), at)).pop();
    const right = end >= text.length ? undefined : String.fromCodePoint(text.codePointAt(end) as number);
    if ((!before || left === undefined || !SEARCH_WORD_CHARACTER.test(left)) &&
      (!after || right === undefined || !SEARCH_WORD_CHARACTER.test(right))) {
      return [at, end];
    }
  }
  return null;
}

export function searchTermRanges(text: string, marked: string): Array<[number, number]> {
  const out: Array<[number, number]> = [];
  for (let range = searchTermRangeFrom(text, marked, 0); range; range = searchTermRangeFrom(text, marked, range[0] + 1)) {
    out.push(range);
  }
  return out;
}

/** Whether a search term (`searchTermRanges`) occurs in `text` at all; stops at the first hit, since the matcher and the typing fast pass ask it of every row. */
export function searchTermMatches(text: string, marked: string): boolean {
  return searchTermRangeFrom(text, marked, 0) !== null;
}
