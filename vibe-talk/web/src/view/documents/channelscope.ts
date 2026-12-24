// The Documents channel scope (`#3417 docs-channel-filter`): which
// channel's documents the list and its full-text search show, or every
// channel's. The bar keeps ONE channel selector (`#discord-channel`, in
// its pack place): over the channel it chooses the channel being read,
// and over Documents this module points that same control at the scope
// below, with an All channels choice the channel view never offers,
// because a channel view reads one channel. Choosing a scope moves
// nothing else — the channel being read and the voice call, which hears
// every watched channel, keep what they had.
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
  /** An element of the page by id: `discord-channel`. */
  byId(id: string): HTMLElement;
  /** The channel being read (`selectedChannelId`); unwired, none is. */
  selectedChannelId?(): string;
  /** The picker's All channels value (`ALL_CHANNELS`), never a channel id. */
  allChannels?: string;
  /** The device storage the choice is kept in, read on use; memory alone without one. */
  storage?(): { getItem(key: string): string | null; setItem(key: string, value: string): void };
}

/** The Documents channel scope, once created. */
export interface DocumentsChannelScope {
  /** The channel Documents shows, or null for every channel. */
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
   * Point the bar's selector at `view`: Documents gains All channels at
   * its head and shows the scope; every other view gets the channel
   * picker back exactly as it stood. A scope whose channel the picker
   * no longer lists falls back to All channels, and the caller hears
   * that as a change worth a refresh.
   */
  syncPicker(view: string): boolean;
}

/** The option values `element` holds, service groups included. */
function optionValues(element: HTMLElement): string[] {
  const values: string[] = [];
  const walk = (node: HTMLElement): void => {
    for (const kid of [...(node.children ?? [])] as HTMLElement[]) {
      if (String(kid.tagName ?? "").toUpperCase() === "OPTION") {
        values.push(String((kid as unknown as HTMLOptionElement).value ?? ""));
      } else walk(kid);
    }
  };
  walk(element);
  return values;
}

/** Create the scope. Nothing is read or drawn until an explicit call. */
export function createDocumentsChannelScope(
  deps: DocumentsChannelScopeDependencies,
): DocumentsChannelScope {
  const all = deps.allChannels ?? "*";
  let loaded = false;
  let visited = false;
  let current: string | null = null;
  // The channel picker's own words, taken before Documents first
  // borrows the control, so giving it back needs no second copy of them.
  let pickerWords: { title: string; label: string | null } | null = null;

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

  function picker(): HTMLSelectElement | null {
    try {
      return (deps.byId("discord-channel") as HTMLSelectElement) ?? null;
    } catch {
      return null;
    }
  }

  return {
    scope(): string | null {
      load();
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
    syncPicker(view: string): boolean {
      load();
      const select = picker();
      if (!select) return false;
      try {
        if (pickerWords === null) {
          pickerWords = {
            title: String(select.title ?? ""),
            label: typeof select.getAttribute === "function"
              ? select.getAttribute("aria-label")
              : null,
          };
        }
        const standing = [...(select.children ?? [])] as HTMLElement[];
        const allOption = standing.find((kid) =>
          String(kid.tagName ?? "").toUpperCase() === "OPTION" &&
          String((kid as unknown as HTMLOptionElement).value ?? "") === all);
        if (view !== "docs") {
          if (allOption) select.removeChild(allOption);
          select.title = pickerWords.title;
          if (pickerWords.label !== null) select.setAttribute?.("aria-label", pickerWords.label);
          else select.removeAttribute?.("aria-label");
          // The selection's own projection again: the channel being read,
          // which a Documents choice never moved.
          select.value = deps.selectedChannelId?.() ?? "";
          return false;
        }
        let changed = false;
        const channels = optionValues(select).filter((value) => value !== all && value !== "");
        if (current !== null && channels.length > 0 && !channels.includes(current)) {
          // The channel left the picker (removed, or another deployment's
          // kept choice): an invisible filter helps nobody.
          changed = set(null);
        }
        if (!allOption) {
          const option = document.createElement("option");
          option.value = all;
          // Short, because the phone's selector is under 90px: the
          // control's own name and the channel names under it say the rest.
          option.textContent = "All";
          select.insertBefore(option, select.firstChild);
        }
        select.title = "Which channel's documents to show, or all channels.";
        select.setAttribute?.("aria-label", "documents channel");
        select.value = current ?? all;
        return changed;
      } catch {
        // A host without the bar's selector keeps the scope itself.
        return false;
      }
    },
  };
}
