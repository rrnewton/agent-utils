// Which people each message box has picked to mention (`#2859
// vibe-talk-composer-at-autocomplete`): by the same key the box's draft is kept under, saved on
// the device as the picks are made, so a restored draft still converts its picks at send. The
// picks leave with the draft — sent, discarded, or emptied — and a synced draft carries its own
// copy between devices (see draftsync.ts).

import { MENTION_PICKS_MAX, mentionPicksOf } from "../../foundation/index.ts";
import type { MentionPick } from "../../foundation/index.ts";
import type { StoragePort } from "../../ports/index.ts";
import { storedExactly as storedExactlyIn } from "./storage.ts";

/** Where the device keeps them, by draft key. */
const MENTION_PICKS_KEY = "vibe-talk.mention-picks";

/** What the owner asks of the page. */
export interface MentionPicksDependencies {
  readonly storage: StoragePort;
  /** The device's quota is full: give up the saved channel rows first (`dropMessageCache`). */
  makeRoom(): void;
}

/** The owner's named commands. */
export interface MentionPicksStore {
  /** The picks of draft `key`, in the order they were made; none where it has none. */
  get(key: string): MentionPick[];
  /** Draft `key`'s picks are `picks` now, here and on the device. */
  set(key: string, picks: readonly MentionPick[]): void;
  /** One more pick for draft `key`, here and on the device. */
  add(key: string, pick: MentionPick): void;
  /** Draft `key` has no picks now, here and on the device. */
  delete(key: string): void;
  /** Take back what the device kept; storage absent or an interrupted write leaves none. */
  load(): void;
}

/** An owner holding no picks. */
export function createMentionPicks(deps: MentionPicksDependencies): MentionPicksStore {
  const byKey = new Map<string, MentionPick[]>();
  const storedExactly = (encoded: string): boolean => storedExactlyIn(deps.storage, MENTION_PICKS_KEY, encoded);
  function save(): void {
    try {
      const encoded = JSON.stringify(Object.fromEntries(byKey));
      if (storedExactly(encoded)) return;
      deps.makeRoom();
      storedExactly(encoded);
    } catch (_error) {
      // Composing still works in this page; the picks are held here.
    }
  }
  return {
    get: (key) => [...(byKey.get(key) ?? [])],
    set(key, picks) {
      const held = mentionPicksOf([...picks]);
      if (held.length > 0) byKey.set(key, held);
      else byKey.delete(key);
      save();
    },
    add(key, pick) {
      const held = byKey.get(key) ?? [];
      if (held.length >= MENTION_PICKS_MAX) return;
      byKey.set(key, [...held, pick]);
      save();
    },
    delete(key) {
      if (byKey.delete(key)) save();
    },
    load() {
      try {
        const saved: unknown = JSON.parse(deps.storage.getItem(MENTION_PICKS_KEY) || "{}");
        for (const [key, value] of Object.entries((saved || {}) as object)) {
          const picks = mentionPicksOf(value);
          if (picks.length > 0) byKey.set(key, picks);
        }
      } catch (_error) {
        // Storage may be absent or contain an interrupted write; composing still works.
      }
    },
  };
}
