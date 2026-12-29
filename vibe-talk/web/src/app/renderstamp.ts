// Held rows redrawn when the server learns where a link goes (`#3510
// discord-short-links`), kept out of the entry module so the entry only wires it.
//
// The server's own render cache wasn't the whole problem, because this page keeps
// rendered rows of its own. A delta carries message changes rather than render changes,
// a full newest-page reconcile can wait fifteen minutes, saved `content_html` survived
// reloads, and a row older than the newest page stayed external until some read happened
// to carry it again. So every timeline answer now carries the stamp of everything that
// places or names a chat link, and this is the page's half of it, in the shape the labels
// revision already set (`postfactolabels.ts`): a read that was happening anyway says the
// stamp moved, and only then does the page ask for anything.
//
// What it asks for is bounded three ways. Only the held rows a link could change
// (`linkSensitive`), only the ones this answer didn't just carry current, and 128 ids to
// an ask, which is the route's own bound. A stamp is tried once in a page's life, so a
// row the server's copy doesn't hold can't make every poll ask again; the saved stamp
// stays where it was instead, and a later reload tries once more. Nothing here reads the
// provider: the route answers from the server's copy alone, and a row it lacks is absent.
//
// The reader's place and read state aren't this module's to lose. Bodies fold into the
// store as new objects for the same ids, Done lives beside the rows rather than in them,
// and the redraw is `followPlacement`'s, which keeps the place as a live arrival does.
// Another tab is no special case either: each tab compares the stamp its own rows were
// drawn under, the saved envelope is read and written whole per save as it always was,
// and a tab that overwrites another's newer entry does so with its own older stamp, which
// the next reload reads as a catch-up owed rather than as current.

import {
  linkSensitive, messageIndex, upsertMessage, upsertThread, withRenderedBody,
} from "../core/channels/index.ts";
import type { ChannelCanon } from "../core/channels/index.ts";
import type { Message, RenderedBodiesResponse } from "../contract/index.ts";

/** The route's bound on one ask (`MAX_RENDERED_BODIES`). */
const CHUNK = 128;

/** What the glue asks of the page. */
export interface RenderStampDependencies {
  /** The store of the channel on screen (a threading provider's; a flat one keeps no store). */
  canon(): ChannelCanon;
  selectedChannel(): string;
  threading(): boolean;
  /** A flat provider's rows as they stand, in time order. */
  listedMessages(): Message[];
  /** A flat provider's drawn rows through `change`, changed rows drawn again with the place kept. */
  patchFlatRows(change: (message: Message) => Message): void;
  /** Held rows redrawn by id from the server's own copy. */
  readRenderedBodies(channel: string, ids: string[]): Promise<RenderedBodiesResponse>;
  /** Re-project from the store and redraw what changed — rows, cards and the side column — keeping the place. */
  redrawHeld(): void;
  /** Read the pins again when they're already loaded: a pin keeps a rendered body of its own. */
  reloadPins(): void;
  saveChannelScope(): void;
}

/** A flat channel's stamp and the rows a moved one left behind. */
export interface FlatRender {
  stamp: string | null;
  stale: Set<string>;
}

/** The glue's commands. */
export interface RenderStamp {
  /** A landed channel read: notes its `render_stamp`, catching held rows up when it moved. */
  noteRead(payload: unknown): void;
  /** A flat channel's stamp state, for the save that writes its rows. */
  flatRender(channel: string): FlatRender;
  /** The stamp a flat channel's saved rows were current at, as they're drawn back. */
  noteFlatRender(channel: string, stamp: string | undefined): void;
  /**
   * The credential is gone (`#3469`): the pending read, the tried stamps, the
   * flat channels and the flight all go, and a catch-up already out stands
   * down whole when it lands. The request itself is stale-safe through the
   * API client, which is what left the rest easy to miss — a read noted while
   * the catch-up was out was replayed from `pending` over the replacement's
   * fresh store, and where the replacement's own read had carried the
   * flight's channel and stamp, nothing had replaced that pending payload.
   */
  forget(): void;
}

/** Nothing noted yet. */
export function mountRenderStamp(deps: RenderStampDependencies): RenderStamp {
  /** Channel → the stamp last tried in this page's life. */
  const attempted = new Map<string, string>();
  /** Channel → a flat channel's stamp state. A threading one's lives in its store. */
  const flat = new Map<string, FlatRender>();
  let inFlight: { channel: string; stamp: string } | null = null;
  let pending: unknown = null;
  // Which credential's stamps these are (`#3469`), as the labels glue keeps
  // its own: a catch-up checks this behind its ask and again in its
  // `finally`, since a superseded flight must neither fold its bodies nor
  // clear — or replay a pending read over — the replacement's flight.
  let generation = 0;

  const flatRender = (channel: string): FlatRender => {
    let state = flat.get(channel);
    if (!state) {
      state = { stamp: null, stale: new Set() };
      flat.set(channel, state);
    }
    return state;
  };

  /** The copies an answer carried, by id: its messages, and the roots of its cards. */
  function carriedCopies(payload: {
    messages?: unknown; threads?: unknown; thread?: unknown;
  }): Map<string, Message[]> {
    const carried = new Map<string, Message[]>();
    const add = (message: unknown): void => {
      if (!message || typeof message !== "object") return;
      const id = String((message as Message).id);
      const copies = carried.get(id);
      if (copies) copies.push(message as Message);
      else carried.set(id, [message as Message]);
    };
    if (Array.isArray(payload.messages)) payload.messages.forEach(add);
    const summaries = [
      ...(Array.isArray(payload.threads) ? payload.threads : []),
      ...(payload.thread ? [payload.thread] : []),
    ];
    for (const summary of summaries) add((summary as { root?: unknown } | null)?.root);
    return carried;
  }

  /**
   * Whether this answer already drew `held` under its stamp. Compared copy by copy
   * rather than by id, because a card's root and the store's message are two copies of
   * one row, and an answer can easily carry the first while the second stays old.
   */
  const carriedCurrent = (held: Message, carried: Map<string, Message[]>): boolean =>
    (carried.get(String(held.id)) || []).some((copy) =>
      copy.content === held.content && copy.content_html === held.content_html &&
      JSON.stringify(copy.heading) === JSON.stringify(held.heading));

  /** Ask for `ids` in chunks; the bodies, or null when any ask failed or the stamp moved under it. */
  async function ask(channel: string, stamp: string, ids: string[], standing: number): Promise<Map<string, RenderedBodiesResponse["bodies"][number]> | null> {
    const bodies = new Map<string, RenderedBodiesResponse["bodies"][number]>();
    for (let at = 0; at < ids.length; at += CHUNK) {
      // A forget between chunks ends the ask here (`#3469`): the next chunk
      // would otherwise go out under the replacement for the old rows' ids.
      if (standing !== generation) return null;
      let answer: RenderedBodiesResponse;
      try {
        answer = await deps.readRenderedBodies(channel, ids.slice(at, at + CHUNK));
      } catch {
        // A background redraw says nothing: the rows stand as they are, the poll's own
        // failure is the one the reader is told about, and a test credential this route
        // refuses shouldn't banner for it.
        return null;
      }
      // Knowledge that moved again mid-catch-up means rows drawn earlier in it may
      // already be behind, and so may the ones the triggering answer carried. Nothing
      // is taken from a catch-up that didn't finish under one stamp; the next read
      // carries the newer one and starts again from the rows as they stand.
      if (answer.render_stamp !== stamp || String(answer.channel_id) !== channel) return null;
      for (const body of answer.bodies) bodies.set(String(body.message_id), body);
    }
    return bodies;
  }

  /** One catch-up, then whatever read landed while it was out. */
  async function catchUp(standing: number, run: () => Promise<void>): Promise<void> {
    try {
      await run();
    } finally {
      // A flight the forget superseded owns neither slot any more (`#3469`):
      // clearing them here would take the replacement's flight down with it,
      // and replaying what stands in `pending` would note a read this flight
      // never saw.
      if (standing !== generation) return;
      inFlight = null;
      const next = pending;
      pending = null;
      if (next) noteRead(next);
    }
  }

  function noteThreading(canon: ChannelCanon, channel: string, stamp: string, payload: never): void {
    if (canon.renderStamp === stamp) return;
    const carried = carriedCopies(payload);
    const held = new Map<string, Message[]>();
    const add = (message: Message): void => {
      const id = String(message.id);
      const copies = held.get(id);
      if (copies) copies.push(message);
      else held.set(id, [message]);
    };
    canon.messages.forEach(add);
    for (const summary of canon.threads) if (summary.root) add(summary.root);
    const ids = [...held]
      .filter(([, copies]) => copies.some((copy) => linkSensitive(copy) && !carriedCurrent(copy, carried)))
      .map(([id]) => id);
    const had = canon.renderStamp;
    // Said before anything is asked, because the read that noted this saves the scope
    // straight after: a reload in the middle of a catch-up must not keep stale HTML.
    canon.renderStale = new Set(ids);
    if (ids.length === 0) {
      canon.renderStamp = stamp;
      return;
    }
    if (had !== null) deps.reloadPins();
    if (attempted.get(channel) === stamp) return;
    attempted.set(channel, stamp);
    inFlight = { channel, stamp };
    const standing = generation;
    void catchUp(standing, async () => {
      const bodies = await ask(channel, stamp, ids, standing);
      // The credential went while the ask was out (`#3469`), whatever the
      // client made of the request itself.
      if (standing !== generation) return;
      // The reader moved on, or the store was opened afresh: these bodies are for rows
      // nobody here holds, and that channel's next read catches its own up.
      if (!bodies || deps.canon() !== canon || String(deps.selectedChannel()) !== channel) return;
      let changed = false;
      const stale = new Set<string>();
      for (const id of ids) {
        const body = bodies.get(id);
        const message = messageIndex(canon).get(id);
        let done = body !== undefined;
        if (message) {
          const next = withRenderedBody(message, body);
          if (body && body.content !== message.content) done = false;
          if (next !== message && upsertMessage(canon, next) !== message) changed = true;
        }
        for (const summary of [...canon.threads]) {
          if (!summary.root || String(summary.root.id) !== id) continue;
          const root = withRenderedBody(summary.root, body);
          if (body && body.content !== summary.root.content) done = false;
          if (root !== summary.root) {
            upsertThread(canon, { ...summary, root });
            changed = true;
          }
        }
        if (!done) stale.add(id);
      }
      canon.renderStale = stale;
      // The new stamp is taken only when every candidate came back. A row the copy
      // lacks keeps the old one, so the saved copy says a catch-up is still owed.
      if (stale.size === 0) canon.renderStamp = stamp;
      if (changed) deps.redrawHeld();
      deps.saveChannelScope();
    });
  }

  function noteFlat(channel: string, stamp: string, payload: never): void {
    const state = flatRender(channel);
    if (state.stamp === stamp) return;
    const carried = carriedCopies(payload);
    const ids = deps.listedMessages()
      .filter((message) => linkSensitive(message) && !carriedCurrent(message, carried))
      .map((message) => String(message.id));
    const had = state.stamp;
    state.stale = new Set(ids);
    if (ids.length === 0) {
      state.stamp = stamp;
      return;
    }
    if (had !== null) deps.reloadPins();
    if (attempted.get(channel) === stamp) return;
    attempted.set(channel, stamp);
    inFlight = { channel, stamp };
    const standing = generation;
    void catchUp(standing, async () => {
      const bodies = await ask(channel, stamp, ids, standing);
      if (standing !== generation) return;
      if (!bodies || deps.threading() || String(deps.selectedChannel()) !== channel) return;
      const stale = new Set<string>();
      for (const id of ids) {
        const body = bodies.get(id);
        const held = deps.listedMessages().find((message) => String(message.id) === id);
        if (!body || (held && body.content !== held.content)) stale.add(id);
      }
      deps.patchFlatRows((message) => withRenderedBody(message, bodies.get(String(message.id))));
      state.stale = stale;
      if (stale.size === 0) state.stamp = stamp;
      deps.saveChannelScope();
    });
  }

  function noteRead(payload: unknown): void {
    const read = payload as { render_stamp?: unknown; channel?: { id?: unknown } } | null;
    const stamp = read?.render_stamp;
    // An older server says none, and a transcript day carries none either.
    if (typeof stamp !== "string" || stamp === "") return;
    const channel = String(read?.channel?.id ?? deps.selectedChannel());
    // Another channel's rows are brought current by that channel's next read, as labels are.
    if (channel !== String(deps.selectedChannel())) return;
    if (inFlight) {
      // One catch-up at a time, and the newest read that landed meanwhile is noted when
      // it finishes, so a stamp that moved twice still ends current.
      if (inFlight.channel !== channel || inFlight.stamp !== stamp) pending = payload;
      return;
    }
    if (deps.threading()) {
      const canon = deps.canon();
      if (String(canon.channel) === channel) noteThreading(canon, channel, stamp, payload as never);
      return;
    }
    noteFlat(channel, stamp, payload as never);
  }

  return {
    noteRead,
    flatRender,
    noteFlatRender(channel, stamp) {
      const state = flatRender(String(channel));
      state.stamp = typeof stamp === "string" ? stamp : null;
      state.stale = new Set();
    },
    forget() {
      // The generation moves first, so a catch-up landing inside this clear
      // — or any time after it — finds itself superseded rather than half
      // forgotten.
      generation += 1;
      pending = null;
      attempted.clear();
      flat.clear();
      inFlight = null;
    },
  };
}
