// Per-document state (`#1265 documents-star-hide`, `#3400 document-bookmarks`):
// which documents the owner has starred and which they have hidden from the
// list, and where each one's bookmark line stands. It lives where per-item
// state already lives — synced settings (`#457 settings-server-side`, as a thread's
// card choice does in `present/rows/packing.ts`): a JSON map in device storage
// under `DOC_STATES_KEY`, mirrored to the server by the settings sync, so phone
// and desktop converge on the server's copy with no new API. This module owns the
// value's shape only: parsing, asking, toggling and keeping it bounded. Storage
// itself is handed in, so the shape is testable without a device.
//
// The bookmarks keep a synced key of their own, and that separation is the
// point rather than tidiness. A tab still running the page from before
// bookmarks existed parses `doc-states` into flags alone and writes the whole
// value back on its next star, so a bookmark riding that value would be
// erased by a stale tab doing something ordinary — every bookmark at once,
// on every device. A key that tab has never heard of is one it can't write.

import { asDocBookmark } from "./bookmark.ts";
import type { DocBookmark } from "./bookmark.ts";

export type { DocBookmark } from "./bookmark.ts";

/** The synced setting's key: on `SYNCED_KEYS` server-side and the page's list too. */
export const DOC_STATES_KEY = "vibe-talk.voice.doc-states";

/** How many documents' state is kept: the most recently changed, far beyond a list's window. */
export const DOC_STATES_KEPT = 500;

/** The bookmarks' own synced key (`#3400`); the header says why it isn't the one above. */
export const DOC_BOOKMARKS_KEY = "vibe-talk.voice.doc-bookmarks";

/**
 * The most bytes either value may carry. The server refuses a synced value
 * past 64 KiB, and a count of entries can't promise that bound on its own: a
 * canonical key runs to a couple of hundred bytes for a deep repository
 * path, so five hundred of them pass the limit while the count stands
 * satisfied, and the mirror then refuses every write in silence. Both maps
 * drop their oldest entries until the kept form itself fits here, with room
 * to spare under the server's bound.
 */
export const DOC_STATE_VALUE_BYTES = 48 * 1024;

/** The UTF-8 size of `value`, which is what the server measures. */
function valueBytes(value: string): number {
  return typeof TextEncoder === "function" ? new TextEncoder().encode(value).length : value.length;
}

/**
 * `next` cut to what may be kept: the newest `DOC_STATES_KEPT` entries, and
 * then fewer where `serialize` still runs past `DOC_STATE_VALUE_BYTES`. The
 * entry just changed stands last, so it's never the one dropped unless it
 * alone won't fit, and no single document key comes close.
 */
function bounded<V>(next: Map<string, V>, serialize: (map: ReadonlyMap<string, V>) => string): Map<string, V> {
  while (next.size > DOC_STATES_KEPT) next.delete(next.keys().next().value as string);
  while (next.size > 1 && valueBytes(serialize(next)) > DOC_STATE_VALUE_BYTES) {
    next.delete(next.keys().next().value as string);
  }
  return next;
}

/** One document's state: starred, hidden, or (where neither) not in the map at all. */
export interface DocState {
  readonly starred: boolean;
  readonly hidden: boolean;
}

/** Every document's state, by canonical key, most recently changed last. */
export type DocStates = ReadonlyMap<string, DocState>;

/** The storage the state is kept in: the device's, as the page hands it. */
export interface DocStateStorage {
  getItem(key: string): string | null;
  setItem(key: string, value: string): void;
  removeItem(key: string): void;
}

/** Parse a kept value into states; anything unreadable or flagless is no state. */
export function parseDocStates(raw: string | null): Map<string, DocState> {
  const states = new Map<string, DocState>();
  if (!raw) return states;
  let parsed: unknown;
  try {
    parsed = JSON.parse(raw);
  } catch {
    return states;
  }
  if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) return states;
  for (const [key, flags] of Object.entries(parsed as Record<string, unknown>)) {
    if (!flags || typeof flags !== "object" || Array.isArray(flags)) continue;
    const record = flags as { s?: unknown; h?: unknown };
    const state = { starred: record.s === 1, hidden: record.h === 1 };
    if (state.starred || state.hidden) states.set(key, state);
  }
  return states;
}

/** The kept form of `states`: only the flags each document actually carries. */
export function serializeDocStates(states: DocStates): string {
  const out: Record<string, { s?: 1; h?: 1 }> = {};
  for (const [key, state] of states) {
    if (!state.starred && !state.hidden) continue;
    out[key] = { ...(state.starred ? { s: 1 as const } : {}), ...(state.hidden ? { h: 1 as const } : {}) };
  }
  return JSON.stringify(out);
}

/** Document `key`'s state in `states`, or neither flag where it has none. */
export function docStateOf(states: DocStates, key: string): DocState {
  return states.get(key) ?? { starred: false, hidden: false };
}

/**
 * `states` with document `key`'s one flag set as `on`, most recently changed:
 * the entry moves to the end, an entry left with neither flag is dropped, and
 * the map is cut to the newest `DOC_STATES_KEPT` so the synced value stays
 * well under the server's size limit.
 */
export function withDocFlag(
  states: DocStates,
  key: string,
  flag: "starred" | "hidden",
  on: boolean,
): Map<string, DocState> {
  const next = new Map(states);
  const current = docStateOf(next, key);
  const updated = { ...current, [flag]: on };
  next.delete(key);
  if (updated.starred || updated.hidden) next.set(key, updated);
  return bounded(next, serializeDocStates);
}

/** The live store over `storage`: every read is the kept value, every toggle writes it back. */
export interface DocStatesStore {
  /** The states as kept now. */
  states(): Map<string, DocState>;
  /** Star or unstar document `key`. */
  setStarred(key: string, on: boolean): void;
  /** Hide or unhide document `key`. */
  setHidden(key: string, on: boolean): void;
  /** Read again from storage, as a synced value from another device lands. */
  reload(): Map<string, DocState>;
}

/** A store over `storage`, or over memory alone where no storage is handed in. */
export function createDocStatesStore(storage?: DocStateStorage | null): DocStatesStore {
  let memory = new Map<string, DocState>();
  const read = (): Map<string, DocState> => {
    if (!storage) return new Map(memory);
    try {
      return parseDocStates(storage.getItem(DOC_STATES_KEY));
    } catch {
      return new Map(memory);
    }
  };
  const write = (states: Map<string, DocState>): void => {
    memory = new Map(states);
    if (!storage) return;
    try {
      storage.setItem(DOC_STATES_KEY, serializeDocStates(states));
    } catch {
      // Storage refused: the in-memory copy still serves this session.
    }
  };
  return {
    states: read,
    setStarred(key, on) {
      write(withDocFlag(read(), key, "starred", on));
    },
    setHidden(key, on) {
      write(withDocFlag(read(), key, "hidden", on));
    },
    reload: read,
  };
}

/** Every document's bookmark, by canonical key, most recently changed last (`#3400`). */
export type DocBookmarks = ReadonlyMap<string, DocBookmark>;

/** Parse a kept bookmarks value; anything that isn't a bookmark is no bookmark. */
export function parseDocBookmarks(raw: string | null): Map<string, DocBookmark> {
  const marks = new Map<string, DocBookmark>();
  if (!raw) return marks;
  let parsed: unknown;
  try {
    parsed = JSON.parse(raw);
  } catch {
    return marks;
  }
  if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) return marks;
  for (const [key, value] of Object.entries(parsed as Record<string, unknown>)) {
    const mark = asDocBookmark(value);
    if (mark !== null) marks.set(key, mark);
  }
  return marks;
}

/** The kept form of `marks`. */
export function serializeDocBookmarks(marks: DocBookmarks): string {
  const out: Record<string, { b: number; w: string }> = {};
  for (const [key, mark] of marks) out[key] = { b: mark.block, w: mark.words };
  return JSON.stringify(out);
}

/**
 * `marks` with document `key`'s bookmark as `bookmark`, or none, most
 * recently changed and bounded as the flags are (`bounded`).
 */
export function withDocBookmark(
  marks: DocBookmarks,
  key: string,
  bookmark: DocBookmark | null,
): Map<string, DocBookmark> {
  const next = new Map(marks);
  next.delete(key);
  if (bookmark !== null) next.set(key, bookmark);
  return bounded(next, serializeDocBookmarks);
}

/** The live bookmarks over `storage`, beside the flags and never in their value. */
export interface DocBookmarksStore {
  /** Document `key`'s bookmark, or null where it has none. */
  of(key: string): DocBookmark | null;
  /** Put document `key`'s bookmark where `bookmark` says, or take it away. */
  set(key: string, bookmark: DocBookmark | null): void;
}

/** A bookmarks store over `storage`, or over memory alone where none is handed in. */
export function createDocBookmarksStore(storage?: DocStateStorage | null): DocBookmarksStore {
  let memory = new Map<string, DocBookmark>();
  const read = (): Map<string, DocBookmark> => {
    if (!storage) return new Map(memory);
    try {
      return parseDocBookmarks(storage.getItem(DOC_BOOKMARKS_KEY));
    } catch {
      return new Map(memory);
    }
  };
  return {
    of: (key) => read().get(key) ?? null,
    set(key, bookmark) {
      const next = withDocBookmark(read(), key, bookmark);
      memory = new Map(next);
      if (!storage) return;
      try {
        storage.setItem(DOC_BOOKMARKS_KEY, serializeDocBookmarks(next));
      } catch {
        // Storage refused: the in-memory copy still serves this session.
      }
    },
  };
}
