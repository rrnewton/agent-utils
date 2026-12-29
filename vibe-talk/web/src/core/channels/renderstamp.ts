// Which held rows a moved render stamp can change, and what a redrawn body does to one
// (`#3510 discord-short-links`, `#624 voice-page-modularity`).
//
// Every timeline answer carries the stamp of everything that places or names a chat link:
// the short-reference snapshots, and the thread keys and names this server has learned. A
// delta carries message changes rather than render changes, so that stamp is the only way
// a page learns that rows it already holds were drawn under knowledge the server has
// moved past. It then asks for those rows by id, and only those: redrawing a whole store
// because one thread was named would spend a phone's connection and the server's renderer
// on bodies that cannot differ by a character.
//
// What can differ is decided from the server's own marks first. A recognized chat link
// carries `data-msg` however it was drawn, placed or external, and an unresolved tagged
// or emoji citation carries `shortref-unknown`, so the HTML names nearly every candidate
// itself. The words cover the rest: a bare number the server couldn't resolve stayed
// ordinary text with no mark at all, and a row whose stale HTML wasn't saved has no marks
// left to read. The word check is deliberately wider than the server's token rules — a
// near-miss costs one id in a bounded ask, while a miss costs a link that stays external
// — but it isn't a second recognizer, and nothing here decides where a link goes.

import type { Message, RenderedBody } from "../../contract/index.ts";

/**
 * The words that may hold a citation: the tagged and emoji forms, and a bare
 * number with its noun. The hosts the server recognises a message address on
 * (`src/message_links.rs`) stand below, on their own.
 */
const CITATION_WORDS =
  /:(?:thread|email|msg|issue):\d|🧵 ?\d|✉️? ?\d|\b(?:thread|reply|message|msg|owner|my) \d{3,}\b/i;
// Addresses, not wording (`#3471`): the hosts stand on their own, as the
// Google ones do, because a host glued to a sentence of citation words
// reads to the provider-name guard as a service named for a reader.
const ADDRESS_WORDS = /discord(?:app)?\.com\/|slack\.com\/|slack:\/\//i;
const GOOGLE_CHAT_WORDS = /(?:chat|mail)\.google\.com\//i;

/** Whether a moved render stamp could change how `message`'s body draws. */
export function linkSensitive(message: Message): boolean {
  const html = typeof message.content_html === "string" ? message.content_html : "";
  if (html.includes("data-msg=") || html.includes("shortref-unknown")) return true;
  const words = typeof message.content === "string" ? message.content : "";
  return CITATION_WORDS.test(words) || ADDRESS_WORDS.test(words) || GOOGLE_CHAT_WORDS.test(words);
}

/**
 * `held` wearing the body the server redrew for it, or `held` itself when there's
 * nothing to lay over it.
 *
 * Nothing, in two cases. The words must still be exactly the words that were drawn,
 * because an edit either side hasn't seen would otherwise put one message's HTML over
 * another's text; that row comes back on the read that brings the edit. And a body that
 * says what the row already says keeps the store's object, so no row is drawn again for
 * a stamp that moved elsewhere in the channel.
 */
export function withRenderedBody(held: Message, body: RenderedBody | undefined): Message {
  if (!body || body.content !== held.content) return held;
  const html = body.content_html || undefined;
  const heading = body.heading ?? undefined;
  if (held.content_html === html && JSON.stringify(held.heading) === JSON.stringify(heading)) {
    return held;
  }
  const next: Message = { ...held };
  if (html === undefined) delete next.content_html;
  else next.content_html = html;
  if (heading === undefined) delete next.heading;
  else next.heading = heading;
  return next;
}

/**
 * `message` as this device may save it while its body is stale: the words, without the
 * HTML drawn under knowledge the server has moved past.
 *
 * The row on screen keeps its body, because a whole external address the reader can
 * still tap beats plain text that lost its Markdown. The saved copy doesn't, and the
 * stamp saved beside it stays where it was, so a reload asks again rather than trusting
 * either. The heading stays: it's read from the words alone, and a plain body draws it
 * as well as a rendered one does.
 */
export function withoutStaleHtml(message: Message, stale: ReadonlySet<string>): Message {
  if (!stale.has(String(message.id)) || message.content_html === undefined) return message;
  const next: Message = { ...message };
  delete next.content_html;
  return next;
}
