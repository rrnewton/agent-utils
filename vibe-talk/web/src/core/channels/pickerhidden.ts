// Channels hidden from the bar's picker (`#3418 hide-channel`): the owner's
// quieter verb beside Remove.
//
// The whole distinction is where this lives. Remove is server state about
// the channel list itself (`#199 removable-config-channels`): the server
// stops answering for the channel, its cached messages are swept, and
// neither search nor the command line can find it again. Hiding is only
// about the picker, so it lives where per-item display choices already
// live — one synced setting (`#457 settings-server-side`, as a document's
// starred/hidden state does in view/documents/docstate.ts): a JSON array
// of channel ids in device storage, mirrored to the server by the
// settings sync and carried to open pages on its live frames, so every
// device converges with no new API. The server's channel list never
// changes, which is why search, the voice agent and the CLI keep seeing
// a hidden channel exactly as before.
//
// This module owns the value's shape only. Storage is handed in, so the
// shape is testable without a device, and every read is the kept value,
// so a synced value from another device needs no reload step here.

/** The synced setting's key: on `SYNCED_KEYS` server-side and the page's list too. */
export const PICKER_HIDDEN_KEY = "vibe-talk.voice.picker-hidden-channels";

/** How many hidden ids are kept: the most recently hidden, far beyond a channel list. */
export const PICKER_HIDDEN_KEPT = 500;

/** The storage the ids are kept in: the device's, as the page hands it. */
export interface PickerHiddenStorage {
  getItem(key: string): string | null;
  setItem(key: string, value: string): void;
  removeItem(key: string): void;
}

/**
 * Parse a kept value into ids, most recently hidden last. Anything
 * unreadable is no choice at all, and so is any entry that isn't a
 * plausible id: a value written by a newer page, or corrupted on one
 * device, must degrade to "nothing hidden" rather than hide a channel
 * nobody chose. Duplicates keep their latest place.
 */
export function parsePickerHidden(raw: string | null): string[] {
  if (!raw) return [];
  let parsed: unknown;
  try {
    parsed = JSON.parse(raw);
  } catch {
    return [];
  }
  if (!Array.isArray(parsed)) return [];
  const ids: string[] = [];
  for (const entry of parsed) {
    if (typeof entry !== "string") continue;
    const id = entry.trim();
    // Only the picker's own submenu entries are refused: an id a service
    // really gives a channel must hide it, whatever shape it has.
    if (!id || id === "*hidden" || id === "*channels") continue;
    const at = ids.indexOf(id);
    if (at >= 0) ids.splice(at, 1);
    ids.push(id);
  }
  // The sync caps one value, so the kept list is bounded by its written
  // size as well as its count, newest first.
  const kept: string[] = [];
  let written = 2;
  for (const id of ids.slice(-PICKER_HIDDEN_KEPT).reverse()) {
    written += JSON.stringify(id).length + 1;
    if (written > 32768) break;
    kept.unshift(id);
  }
  return kept;
}

/** The live store over `storage`. */
export interface PickerHidden {
  /** The hidden ids as kept now. Unknown ids ride along inert: a channel
   * another device removed is simply not drawn, and pruning here could
   * fight a hide that device hadn't synced yet. */
  ids(): ReadonlySet<string>;
  /** Whether channel `id` is hidden from the picker. */
  hidden(id: unknown): boolean;
  /** Hide or show channel `id`. Writes only where the choice changed,
   * so a redraw can't push a setting nobody touched. */
  set(id: string, on: boolean): void;
}

/** A store over `storage`, or over memory alone where none is handed in. */
export function createPickerHidden(
  storage?: (() => PickerHiddenStorage) | PickerHiddenStorage | null,
): PickerHidden {
  let memory: string[] = [];
  let refused = false;
  const kept = (): PickerHiddenStorage | null => {
    try {
      return typeof storage === "function" ? storage() : storage ?? null;
    } catch {
      return null;
    }
  };
  const read = (): string[] => {
    const store = kept();
    if (!store || refused) return [...memory];
    try {
      return parsePickerHidden(store.getItem(PICKER_HIDDEN_KEY));
    } catch {
      return [...memory];
    }
  };
  return {
    ids: () => new Set(read()),
    hidden: (id) => read().includes(String(id)),
    set(id, on) {
      const before = read();
      const at = before.indexOf(String(id));
      if (on === (at >= 0)) return;
      const next = on
        ? [...before, String(id)].slice(-PICKER_HIDDEN_KEPT)
        : before.filter((one) => one !== String(id));
      memory = next;
      const store = kept();
      if (!store) return;
      try {
        // Nothing hidden is no value at all: the shipped default, which
        // the sync carries as a forget rather than an empty list.
        if (next.length === 0) store.removeItem(PICKER_HIDDEN_KEY);
        else store.setItem(PICKER_HIDDEN_KEY, JSON.stringify(next));
      } catch {
        // Storage refused the write, as a full quota does while reads still
        // work: the in-memory copy serves this session from here.
        refused = true;
      }
    },
  };
}
