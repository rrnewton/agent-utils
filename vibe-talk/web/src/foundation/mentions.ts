// Mentioning a person from a message box (`#2859 vibe-talk-composer-at-autocomplete`): what an
// `@` being typed means, who may be offered for it, and how a picked `@Name` becomes the real
// mention when the words are sent. Pure text rules, shared by the composer's popup, the outbox's
// send, and the drafts that carry a pick between devices; no state and no browser.

/** One person the reader picked from the popup: the account a mention of them names, and their name as the box shows it. */
export interface MentionPick {
  readonly id: string;
  readonly name: string;
}

/** One person the popup may offer, with what ranking them asks about them. */
export interface MentionCandidate {
  readonly id: string;
  readonly name: string;
  /** The provider flagged the account as a bot. Bots are offered: an agent is a legitimate target. */
  readonly bot: boolean;
  /** The person has spoken in the thread the box posts into. */
  readonly inThread: boolean;
  /** When the person last spoke in the messages held, in milliseconds; 0 where none is held. */
  readonly lastSpokeMs: number;
  /** How many held messages the person wrote. */
  readonly spokeCount: number;
}

/** One held message, as candidate gathering reads it. */
export interface MentionSourceMessage {
  readonly authorId: string;
  readonly author: string;
  readonly authorIsBot: boolean;
  readonly timeMs: number;
  readonly inThread: boolean;
}

/** One person as the device's census of a channel keeps them. */
export interface MentionCensusEntry {
  readonly id: string;
  readonly name: string;
  readonly bot: boolean;
  /** When they last spoke or were mentioned, where the server's cache says (`#2870`). */
  readonly lastActiveMs?: number;
}

/** The `@` token being typed at a caret: where its `@` stands, and the partial name after it. */
export interface MentionTrigger {
  readonly at: number;
  readonly query: string;
}

/** How many rows the popup shows at once. */
export const MENTION_POPUP_ROWS = 8;

/** The longest partial name read as one being typed; a longer run is prose, not a name. */
const MENTION_QUERY_MAX = 40;

/** The most picks one draft carries; beyond it the box is a directory, not a message. */
export const MENTION_PICKS_MAX = 64;

const LETTER = /\p{L}/u;
const NAME_CHAR = /[\p{L}\p{N}._'-]/u;
const NAME_CONTINUES = /[\p{L}\p{N}_-]/u;

/** Whether `ch` directly before an `@` makes it part of a word, an address, a run, or a binding word. */
function joinsPrevious(ch: string | undefined): boolean {
  // `#3320`: only the start of the text or whitespace may precede a mention.
  // Anything else - a letter, punctuation, the `!` of a binding word - means
  // the @ belongs to what stands before it, as in `!@kvm-score2`.
  return ch !== undefined && !/\s/u.test(ch);
}

/** The line of `text` the caret at `caret` stands in, as [start, end) offsets. */
function lineAt(text: string, caret: number): [number, number] {
  const start = text.lastIndexOf("\n", caret - 1) + 1;
  const endAt = text.indexOf("\n", caret);
  return [start, endAt === -1 ? text.length : endAt];
}

/** Whether the line starting at `start` is a quote line (`> …`), whose words are someone else's. */
function quoteLine(text: string, start: number): boolean {
  let at = start;
  while (text[at] === " " || text[at] === "\t") at += 1;
  return text[at] === ">";
}

/** Whether the line starting at `start` opens or closes a code fence. */
function fenceLine(text: string, start: number): boolean {
  let at = start;
  while (text[at] === " " || text[at] === "\t") at += 1;
  return text.startsWith("```", at);
}

/** Whether `caret` stands inside a code fence or an inline code span. */
function inCode(text: string, caret: number): boolean {
  let fenced = false;
  let lineStart = 0;
  const [caretLine] = lineAt(text, caret);
  while (lineStart < caretLine) {
    if (fenceLine(text, lineStart)) fenced = !fenced;
    const next = text.indexOf("\n", lineStart);
    if (next === -1) break;
    lineStart = next + 1;
  }
  if (fenced) return true;
  let spans = 0;
  for (let at = caretLine; at < caret; at += 1) {
    if (text[at] === "`") {
      spans += 1;
      while (text[at + 1] === "`") at += 1;
    }
  }
  return spans % 2 === 1;
}

/**
 * The mention token being typed at `caret`, or null where there is none: no `@` token at the
 * caret, an `@` joined to the word before it (an address, a run, the `!@` binding word), a
 * partial name that is prose rather than a name, or a caret inside quoted or code words — a pick
 * there could never convert, so none is offered.
 */
export function mentionTriggerAt(text: string, caret: number): MentionTrigger | null {
  if (!Number.isInteger(caret) || caret < 0 || caret > text.length) return null;
  let start = caret;
  let spaces = 0;
  while (start > 0) {
    const ch = text[start - 1] as string;
    if (NAME_CHAR.test(ch)) {
      spaces = 0;
      start -= 1;
      continue;
    }
    if (ch === " " && spaces === 0 && start < caret && start - 1 >= 0 && NAME_CHAR.test(text[start - 2] ?? "")) {
      spaces = 1;
      start -= 1;
      continue;
    }
    break;
  }
  const query = text.slice(start, caret);
  if (query.length > MENTION_QUERY_MAX) return null;
  if (query !== "" && !LETTER.test(query[0] as string)) return null;
  const at = start - 1;
  if (at < 0 || text[at] !== "@") return null;
  if (joinsPrevious(text[at - 1])) return null;
  const [lineStart] = lineAt(text, caret);
  if (quoteLine(text, lineStart)) return null;
  if (inCode(text, caret)) return null;
  return { at, query };
}

/** A name folded for matching: lower case, marks stripped, spaces single. */
function folded(name: string): string {
  return name.normalize("NFD").replace(/\p{M}/gu, "").toLowerCase().replace(/\s+/gu, " ").trim();
}

/**
 * Who the popup offers for `query`, best first, at most `limit`: a name the query starts, then a
 * name a word of which it starts or which holds it; among equals, the open thread's speakers,
 * then the most recent, then the most spoken, then by name. No query offers everyone ranked.
 */
export function rankMentionCandidates(
  candidates: readonly MentionCandidate[],
  query: string,
  limit: number = MENTION_POPUP_ROWS,
): MentionCandidate[] {
  const wanted = folded(query);
  const scored: { candidate: MentionCandidate; match: number }[] = [];
  for (const candidate of candidates) {
    if (!candidate.id || !candidate.name) continue;
    const name = folded(candidate.name);
    let match = 0;
    if (wanted !== "") {
      if (name.startsWith(wanted)) match = 0;
      else if (name.split(" ").some((word) => word.startsWith(wanted)) || name.includes(wanted)) match = 1;
      else continue;
    }
    scored.push({ candidate, match });
  }
  scored.sort((a, b) =>
    a.match - b.match
    || Number(b.candidate.inThread) - Number(a.candidate.inThread)
    || b.candidate.lastSpokeMs - a.candidate.lastSpokeMs
    || b.candidate.spokeCount - a.candidate.spokeCount
    || folded(a.candidate.name).localeCompare(folded(b.candidate.name))
    || a.candidate.id.localeCompare(b.candidate.id));
  return scored.slice(0, Math.max(0, limit)).map((one) => one.candidate);
}

/**
 * Everyone who may be offered: the authors of the held messages, widened by the channel's census,
 * less the excluded accounts (the reader's own). Held messages say recency, volume, and the
 * thread; the census keeps a person offerable after their messages age out of the held window.
 */
export function mentionCandidatesFrom(
  messages: readonly MentionSourceMessage[],
  census: readonly MentionCensusEntry[],
  excluded: ReadonlySet<string>,
): MentionCandidate[] {
  const byId = new Map<string, MentionCandidate>();
  for (const entry of census) {
    if (!entry.id || !entry.name || excluded.has(entry.id)) continue;
    byId.set(entry.id, { id: entry.id, name: entry.name, bot: entry.bot, inThread: false, lastSpokeMs: entry.lastActiveMs ?? 0, spokeCount: 0 });
  }
  for (const message of messages) {
    if (!message.authorId || !message.author || excluded.has(message.authorId)) continue;
    const held = byId.get(message.authorId);
    byId.set(message.authorId, {
      id: message.authorId,
      name: message.author,
      bot: message.authorIsBot,
      inThread: (held?.inThread ?? false) || message.inThread,
      lastSpokeMs: Math.max(held?.lastSpokeMs ?? 0, message.timeMs),
      spokeCount: (held?.spokeCount ?? 0) + 1,
    });
  }
  return [...byId.values()];
}

/** `text` with its picked mentions made real, and how many were. */
export interface MentionConversion {
  readonly text: string;
  readonly converted: number;
}

/**
 * `text` with each picked `@Name` written as the real mention `<@id>`. A pick is consumed by the
 * first matching occurrence in reading order — longest name first where names share a start — so
 * an `@Name` with no pick left behind it, one in quoted or code words, and one already a real
 * mention all go exactly as typed.
 */
export function convertMentions(text: string, picks: readonly MentionPick[]): MentionConversion {
  const usable = picks.filter((pick) => pick.id !== "" && pick.name !== "");
  if (usable.length === 0 || !text.includes("@")) return { text, converted: 0 };
  const byName = new Map<string, MentionPick[]>();
  for (const pick of usable) {
    const queue = byName.get(pick.name) ?? [];
    queue.push(pick);
    byName.set(pick.name, queue);
  }
  const names = [...byName.keys()].sort((a, b) => b.length - a.length);
  let out = "";
  let converted = 0;
  let fenced = false;
  let lineStart = 0;
  while (lineStart <= text.length) {
    const lineEndAt = text.indexOf("\n", lineStart);
    const lineEnd = lineEndAt === -1 ? text.length : lineEndAt;
    const line = text.slice(lineStart, lineEnd);
    if (fenceLine(text, lineStart)) fenced = !fenced;
    if (fenced || quoteLine(text, lineStart)) {
      out += line;
    } else {
      let at = 0;
      let inSpan = false;
      while (at < line.length) {
        const ch = line[at] as string;
        if (ch === "`") {
          inSpan = !inSpan;
          out += ch;
          at += 1;
          while (line[at] === "`") {
            out += "`";
            at += 1;
          }
          continue;
        }
        if (ch === "@" && !inSpan && !joinsPrevious(line[at - 1]) && line[at - 1] !== "<") {
          const rest = line.slice(at + 1);
          const name = names.find((one) => {
            if (!rest.startsWith(one)) return false;
            const after = rest[one.length];
            // `#3320`: a name ends at whitespace, a comma, a period or the end.
            // A hyphen continues a word, so `@kvm-score2` is never a person.
            return after === undefined || /[\s,.]/u.test(after);
          });
          const queue = name === undefined ? undefined : byName.get(name);
          if (name !== undefined && queue !== undefined && queue.length > 0) {
            const pick = queue.shift() as MentionPick;
            out += `<@${pick.id}>`;
            converted += 1;
            at += 1 + name.length;
            continue;
          }
        }
        out += ch;
        at += 1;
      }
    }
    if (lineEndAt === -1) break;
    out += "\n";
    lineStart = lineEndAt + 1;
  }
  return { text: out, converted };
}

/**
 * `text` with each real mention a pick names written back as `@Name`, for drawing words that are
 * still on their way: the reader sees the name they picked, never the account token.
 */
export function deconvertMentions(text: string, picks: readonly MentionPick[]): string {
  if (picks.length === 0 || !text.includes("<@")) return text;
  const byId = new Map<string, string>();
  for (const pick of picks) {
    if (pick.id !== "" && pick.name !== "" && !byId.has(pick.id)) byId.set(pick.id, pick.name);
  }
  return text.replace(/<@([^<>\s]+)>/gu, (whole, id: string) => {
    const name = byId.get(id);
    return name === undefined ? whole : `@${name}`;
  });
}

/** The picks in `value` that are picks, bounded: anything else a device kept is let go. */
export function mentionPicksOf(value: unknown): MentionPick[] {
  if (!Array.isArray(value)) return [];
  const picks: MentionPick[] = [];
  for (const one of value) {
    if (picks.length >= MENTION_PICKS_MAX) break;
    if (!one || typeof one !== "object") continue;
    const { id, name } = one as { id?: unknown; name?: unknown };
    if (typeof id === "string" && id !== "" && id.length <= 64
      && typeof name === "string" && name !== "" && name.length <= 128 && !/[\r\n]/u.test(name)) {
      picks.push({ id, name });
    }
  }
  return picks;
}
