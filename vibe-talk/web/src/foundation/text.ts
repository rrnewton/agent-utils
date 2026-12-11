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

