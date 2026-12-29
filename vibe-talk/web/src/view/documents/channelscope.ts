// The Documents channel scope (`#3417 docs-channel-filter`): which
// channel's documents the list and its full-text search show, or every
// channel's. The bar keeps ONE channel selector (`#discord-channel`, in
// its pack place): over the channel it chooses the channel being read,
// and over Documents the directory draws that same control for the scope
// below, with an All channels choice the channel view never offers,
// because a channel view reads one channel. This module owns the scope
// alone. The directory owns every option, so its Hidden submenu (`#3418
// hide-channel`) can't make a scope look vanished merely because another
// level is drawn. Choosing a scope moves nothing else — the channel being
// read and the voice call, which hears every watched channel, keep what
// they had.
//
// The first visit is All channels, which is what Documents showed before
// this scope existed. After that, a switch from the channel stays in
// that channel, a return from anywhere else keeps the scope last
// chosen, and the choice is kept on this device. A Back that returns to
// the list isn't a switch and never adopts the channel it came from:
// the list it returns to is the one the reader left.

/** Where the chosen scope is kept on this device; unset means never visited. */
export const DOCS_CHANNEL_KEY = "vibe-talk.voice.documents-channel";

/** What the scope needs from the page. */
export interface DocumentsChannelScopeDependencies {
  /**
   * The server's channel ids, from the directory (`#3418 hide-channel`),
   * or null until a list has been adopted at all. Scope validity comes
   * from this list, never the options currently drawn: a visible scope
   * isn't drawn while the reader browses Hidden, and a hidden scope is
   * still a channel the server lists.
   */
  channelIds?(): readonly string[] | null;
  /** The channel being read (`selectedChannelId`); unwired, none is. */
  selectedChannelId?(): string;
  /** The picker's All channels value (`ALL_CHANNELS`), never a channel id. */
  allChannels?: string;
  /** The device storage the choice is kept in, read on use; memory alone without one. */
  storage?(): { getItem(key: string): string | null; setItem(key: string, value: string): void; removeItem?(key: string): void };
}

/** The Documents channel scope, once created. */
export interface DocumentsChannelScope {
  /**
   * The channel Documents shows, or null for every channel. A scope whose
   * channel the server no longer lists falls back to All here, once the
   * list is known; hiding a channel doesn't remove it from that list, so
   * a hidden scope stands. All itself includes hidden channels, because
   * hiding changes the picker and nothing else.
   */
  scope(): string | null;
  /**
   * Documents is being shown, entered from `from` where a mode switch
   * named it. The first visit stays on All channels; a later switch
   * from the channel (Transcripts standing in its pane included) takes
   * that channel. `meetingList` is false where only the reader stands
   * — a document link, a return to an open document — since the
   * selector is hidden there and that arrival shouldn't spend the
   * first visit. Says whether the scope changed.
   */
  enter(from?: string, meetingList?: boolean): boolean;
  /** A choice on the picker over Documents: the All value, or a channel. Says whether the scope changed. */
  choose(value: string): boolean;
  /**
   * The credential is gone (`#3469` review): the scope names a channel
   * that credential read, so it goes from memory and from the device,
   * and the next visit is a first one again. The reader's stars and
   * bookmarks aren't this module's and aren't touched anywhere in the
   * forget — those are theirs, however the token ended.
   */
  forget(): void;
}

/** Create the scope. Nothing is read or drawn until an explicit call. */
export function createDocumentsChannelScope(
  deps: DocumentsChannelScopeDependencies,
): DocumentsChannelScope {
  const all = deps.allChannels ?? "*";
  let loaded = false;
  let visited = false;
  let current: string | null = null;

  function load(): void {
    if (loaded) return;
    loaded = true;
    try {
      const kept = deps.storage?.().getItem(DOCS_CHANNEL_KEY) ?? null;
      if (kept === null || kept === "") return;
      visited = true;
      current = kept === all ? null : kept;
    } catch {
      // A device that cannot retain the choice keeps it for this page.
    }
  }

  function keep(): void {
    try {
      deps.storage?.().setItem(DOCS_CHANNEL_KEY, current ?? all);
    } catch {
      // The scope still works where this browser cannot retain it.
    }
  }

  function set(scope: string | null): boolean {
    load();
    visited = true;
    if (scope === current) {
      keep();
      return false;
    }
    current = scope;
    keep();
    return true;
  }

  return {
    scope(): string | null {
      load();
      if (current !== null) {
        const ids = deps.channelIds?.();
        // Null means no list has landed yet, so it proves nothing and
        // the scope stands. An adopted list without the scope does
        // prove it, empty included: the channel was removed — perhaps
        // the last one there was, or an older server sent no channels —
        // and an invisible filter helps nobody.
        if (ids && !ids.includes(current)) set(null);
      }
      return current;
    },
    enter(from?: string, meetingList = true): boolean {
      load();
      if (!visited && !meetingList) return false;
      if (!visited) {
        // The first visit is the global list Documents always showed,
        // however the reader arrived; the switch below is for a reader
        // who has already met the scope and its All channels choice.
        visited = true;
        current = null;
        keep();
        return false;
      }
      if (from !== "discord" && from !== "transcripts") return false;
      const channel = deps.selectedChannelId?.() ?? "";
      return channel === "" ? false : set(channel);
    },
    choose(value: string): boolean {
      if (value === "") return false;
      return set(value === all ? null : value);
    },
    forget(): void {
      // Loaded, so nothing reads the key back in behind the clear where
      // a host's storage can't remove it; unvisited, so the next meeting
      // with the list is All channels, as a first visit is.
      loaded = true;
      visited = false;
      current = null;
      try {
        deps.storage?.().removeItem?.(DOCS_CHANNEL_KEY);
      } catch {
        // A device that cannot drop the choice keeps it only as bytes:
        // this page has already forgotten it, and a reload's first read
        // is the most such a host can leak.
      }
    },
  };
}
