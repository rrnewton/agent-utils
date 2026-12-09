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

