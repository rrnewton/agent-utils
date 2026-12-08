// What a typed "go to message" text names (`#2927 goto-message`): the reading
// of whatever the reader pastes into the modal. Agents write message
// references in shapes the renderer cannot link — `(:1863):` is the owner's
// example — so the reading is forgiving about wrapping and separators, and
// strict about what it claims: one number, one thread, one link, or nothing.
// The numbers themselves are the server's (`GET …/short-refs/resolve`); this
// module only says what was typed, and reads a vibe-talk deep link itself,
// whose parts are already in the page's own spelling.

import { deepLinkRefFrom } from "./refs.ts";
import type { MessageLinkRef } from "./refs.ts";

/** What a pasted text is read as. */
export type GotoReading =
  | { readonly kind: "message"; readonly n: number }
  | { readonly kind: "thread"; readonly n: number }
  | { readonly kind: "thread-slug"; readonly slug: string }
  | { readonly kind: "issue"; readonly n: number }
  | { readonly kind: "link"; readonly url: string }
  | { readonly kind: "ref"; readonly shortKind: "thread" | null; readonly ref: MessageLinkRef }
  | { readonly kind: "none" };

const NONE: GotoReading = { kind: "none" };

/** A thread slug as the server holds it to shape: two to four hyphenated words. */
const SLUG = /^[a-z0-9]+(?:-[a-z0-9]+){1,3}$/;

/** The number in `digits` (commas dropped), or null past what a short reference numbers. */
function numberOf(digits: string): number | null {
  const clean = digits.replace(/,/g, "");
  if (clean.length === 0 || clean.length > 15) return null;
  const n = Number(clean);
  return Number.isSafeInteger(n) ? n : null;
}

/** `text` with its wrapping punctuation taken off, repeatedly: brackets, quotes, backticks, a trailing colon or full stop. */
function unwrapped(text: string): string {
  let out = text.trim();
  for (;;) {
    // `(:1863):` wears its colon outside the bracket: take the trailing
    // punctuation first, then the bracket it hid.
    const stripped = out.replace(/[:.]+$/, "");
    if (stripped !== out && stripped.length > 0) {
      out = stripped.trim();
      continue;
    }
    const pairs: ReadonlyArray<readonly [string, string]> = [
      ["(", ")"], ["[", "]"], ["{", "}"], ["<", ">"], ['"', '"'], ["'", "'"], ["`", "`"],
    ];
    const pair = pairs.find(([open, close]) =>
      out.length > open.length + close.length && out.startsWith(open) && out.endsWith(close));
    if (!pair) return out;
    out = out.slice(pair[0].length, out.length - pair[1].length).trim();
  }
}

/** The address a pasted text carries whole: a bare address, or a Markdown link's. */
function wholeAddress(text: string): string | null {
  const markdown = /^\[[^\]]*\]\((\S+)\)$/.exec(text);
  const address = markdown ? markdown[1]! : text;
  if (/^(?:https?|slack):\/\/\S+$/.test(address) || /^slack:\S+$/.test(address)) {
    // A sentence's full stop is not part of the address.
    return address.replace(/[.,;]+$/, "");
  }
  return null;
}

/** One query part's value in `address`, percent-decoded; null when absent. The foundation is
 * platform-neutral, so the query is read by hand rather than through `URL`. */
function queryPart(address: string, name: string): string | null {
  const at = address.indexOf("?");
  if (at < 0) return null;
  for (const pair of address.slice(at + 1).split("#")[0]!.split("&")) {
    const eq = pair.indexOf("=");
    if (eq < 0 || pair.slice(0, eq) !== name) continue;
    try {
      return decodeURIComponent(pair.slice(eq + 1).replace(/\+/g, " "));
    } catch (_error) {
      return pair.slice(eq + 1);
    }
  }
  return null;
}

/** What a vibe-talk address names (its `m`, or its thread `c`/`t`), read here; null for any other address. */
function vibeTalkRef(address: string): GotoReading | null {
  const deep = deepLinkRefFrom(queryPart(address, "m"));
  if (deep) {
    return {
      kind: "ref", shortKind: null,
      ref: { service: deep.provider, channel: deep.channel, message: deep.message, thread: deep.thread },
    };
  }
  const channel = queryPart(address, "c");
  const thread = queryPart(address, "t");
  if (channel && thread) {
    return { kind: "ref", shortKind: "thread", ref: { service: "", channel, message: null, thread } };
  }
  return null;
}

/**
 * What `text` is read as: a message or thread number (bare, mangled, well-formed, or drawn), a
 * thread slug, an issue number (recognised so the modal can say it is not a message), a pasted
 * link, or nothing. The shapes agents produce — `(:1863):`, `:1863`, `#1863` — name the message
 * their number names; two numbers, or words around one, name nothing.
 */
export function readGotoText(text: unknown): GotoReading {
  const raw = unwrapped(String(text ?? ""));
  if (!raw) return NONE;

  // A whole address: a vibe-talk link is read here; any other goes to the
  // server's recognizer, which knows the chat services' shapes.
  const address = wholeAddress(raw) || (raw.startsWith("?") ? raw : null);
  if (address) return vibeTalkRef(address) ?? { kind: "link", url: address };

  // The drawn forms, as copied text carries them: 🧵60, 🧵060/slug, 🧵slug, ✉️1863.
  const drawnThread = /^🧵\s*(\d[\d,]*)\s*(?:\/\s*[a-z0-9-]+)?$/.exec(raw);
  if (drawnThread) {
    const n = numberOf(drawnThread[1]!);
    return n === null ? NONE : { kind: "thread", n };
  }
  const drawnSlug = /^🧵\s*([a-z0-9]+(?:-[a-z0-9]+){1,3})$/.exec(raw);
  if (drawnSlug) return { kind: "thread-slug", slug: drawnSlug[1]! };
  const drawnMessage = /^✉️?\s*(\d[\d,]*)$/.exec(raw);
  if (drawnMessage) {
    const n = numberOf(drawnMessage[1]!);
    return n === null ? NONE : { kind: "message", n };
  }

  // The written forms: :thread:60, :email:1863, :msg:12, :issue:1565, and the
  // same said in words (thread 60, message 1863).
  const written = /^:?(thread|email|msg|message|issue)(?:\s*[:#-]?\s*|\s+)(\d[\d,]*)$/i.exec(raw);
  if (written) {
    const n = numberOf(written[2]!);
    if (n === null) return NONE;
    const word = written[1]!.toLowerCase();
    if (word === "thread") return { kind: "thread", n };
    if (word === "issue") return { kind: "issue", n };
    return { kind: "message", n };
  }

  // A bare slug: two to four hyphenated words, as thread names are filed.
  if (SLUG.test(raw) && raw.length <= 64) return { kind: "thread-slug", slug: raw };

  // A bare or mangled number: 1863, :1863, #1863, (:1863): (unwrapped above),
  // 1,863, a sentence's trailing full stop.
  const bare = /^[:#]?\s*(\d[\d,]*)\s*[:.]?$/.exec(raw);
  if (bare) {
    const n = numberOf(bare[1]!);
    return n === null ? NONE : { kind: "message", n };
  }
  return NONE;
}
