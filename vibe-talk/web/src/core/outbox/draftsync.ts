// Synced composer drafts (`#1840 vibe-talk-draft-sync-across-devices`): the
// owner's unsent words, kept on their own server so another device can offer
// them. Device storage stays the offline source of truth (see drafts.ts);
// this is only the rendezvous. The clock and the timer are handed in, so a
// test drives the idle sync with no wall-clock. A draft's mention picks ride
// with its words (`#2859`), so a draft continued on another device still
// converts the people its writer picked there.

import { mentionPicksOf } from "../../foundation/index.ts";
import type { MentionPick } from "../../foundation/index.ts";

/** Which composer a synced draft belongs to. */
export type SyncedDraftScope = "main" | "discuss";

/** One draft's address: a channel, its thread ("" is the channel), a composer. */
export interface SyncedDraftKey {
  readonly channel: string;
  readonly thread: string;
  readonly scope: SyncedDraftScope;
}

/** One synced draft, as the server holds it. */
export interface SyncedDraft {
  readonly channel_id: string;
  readonly thread_id: string;
  readonly scope: SyncedDraftScope;
  readonly text: string;
  /** The people the draft's writer picked to mention (`#2859`); absent where none were picked, or from an older server. */
  readonly mentions?: readonly MentionPick[];
  readonly device_id: string;
  readonly device_label: string;
  readonly updated_ms: number;
  readonly version: number;
}

/** The server side of the sync, as the page's API client provides it. */
export interface DraftSyncTransport {
  getDrafts(channel: string): Promise<{ drafts: SyncedDraft[] }>;
  putDraft(
    channel: string,
    body: {
      thread_id?: string;
      scope: SyncedDraftScope;
      text: string;
      mentions?: readonly MentionPick[];
      device_id: string;
      device_label: string;
      base_version?: number;
    },
  ): Promise<{ draft: SyncedDraft | null; replaced: SyncedDraft | null }>;
  deleteDraft(
    channel: string,
    body: { thread_id?: string; scope: SyncedDraftScope },
  ): Promise<unknown>;
}

/** What the sync asks of the page. */
export interface DraftSyncDependencies {
  readonly transport: DraftSyncTransport;
  deviceId(): string;
  deviceLabel(): string;
  /** Whether idle typing syncs by itself; the Save button works either way. */
  autosync(): boolean;
  schedule(run: () => void, ms: number): unknown;
  cancel(handle: unknown): void;
  /** A sync landed; `replaced` names the different words it replaced, if any. */
  onSaved(key: SyncedDraftKey, replaced: SyncedDraft | null): void;
  /**
   * Capture the credential an act belongs to, as a closure answering whether
   * it still stands (`#3469` fold). Required, since an optional one with a
   * permissive default is exactly how a unit stays unguarded.
   */
  captureCredential(): () => boolean;
}

/** How long typing must sit idle before it syncs by itself. */
export const DRAFT_AUTOSYNC_IDLE_MS = 3000;

/** What a fetched draft means for the box that would show it. */
export type DraftOffer =
  | { readonly kind: "none" }
  | { readonly kind: "adopt"; readonly draft: SyncedDraft }
  | { readonly kind: "offer"; readonly draft: SyncedDraft };

/**
 * Decide what a remote draft means beside the words already in the box:
 * nothing when it is this device's own echo or the same words, an adoption
 * when the box is empty, and an offer — never an overwrite — otherwise.
 */
export function decideDraftOffer(
  remote: SyncedDraft | null,
  localText: string,
  ownDeviceId: string,
): DraftOffer {
  if (!remote || !remote.text.trim()) return { kind: "none" };
  if (remote.text === localText) return { kind: "none" };
  if (remote.device_id === ownDeviceId) return { kind: "none" };
  if (!localText.trim()) return { kind: "adopt", draft: remote };
  return { kind: "offer", draft: remote };
}

/** The composer drafts' cross-device sync. */
export interface DraftSync {
  /** Typing happened: remember the latest words and their mention picks, and, when allowed, idle-sync. */
  noteTyped(key: SyncedDraftKey, text: string, picks?: readonly MentionPick[]): void;
  /** The Save draft button: sync these words and their mention picks now, whatever the setting. */
  saveNow(key: SyncedDraftKey, text: string, picks?: readonly MentionPick[]): Promise<void>;
  /** The words went out or were discarded: forget them everywhere. */
  clear(key: SyncedDraftKey): Promise<void>;
  /** Every live draft the server holds for a channel. */
  fetchChannel(channel: string): Promise<SyncedDraft[]>;
  /**
   * Retry what a failed sync kept, latest words per scope only. Sign-in
   * calls this where a proof lands (`#3469`), beside the online and
   * visibility flushes: words typed during recovery kept their pending
   * entry, but their idle timer had already fired against a transport
   * that wasn't available yet and deleted itself on the way, so no
   * timer was left to send them when the token stood proved.
   */
  flushPending(): Promise<void>;
  /**
   * The credential went (`#3469` fold): every debounce cancelled and pending
   * sync emptied, with nothing sent. The words themselves aren't this
   * owner's to drop — the device copy behind every scope is the draft, and
   * the reader syncs it again deliberately by typing or pressing Save.
   */
  forget(): void;
}

/** The sync over `deps`; one pending latest text per scope, nothing more. */
export function createDraftSync(deps: DraftSyncDependencies): DraftSync {
  // Each entry carries the credential its words were typed under (`#3469`
  // fold). Clearing this map alone couldn't be the boundary: a flush walks a
  // snapshot of it, and a sync already on the wire put itself back in its
  // catch-all. The transport gate worked against the page too, since the
  // forget made the config unapplied, the call threw "not available yet",
  // and the catch kept the words pending for the next online flush to PUT
  // under the replacement.
  interface Pending { key: SyncedDraftKey; text: string; picks: MentionPick[]; stands: () => boolean }
  const pending = new Map<string, Pending>();
  const timers = new Map<string, unknown>();
  const idOf = (key: SyncedDraftKey): string =>
    `${key.channel}\n${key.thread}\n${key.scope}`;

  function cancelTimer(id: string): void {
    const handle = timers.get(id);
    if (handle !== undefined) {
      deps.cancel(handle);
      timers.delete(id);
    }
  }

  async function sync(entry: Pending): Promise<void> {
    const { key, text, picks, stands } = entry;
    const id = idOf(key);
    // Not this scope's pending words any more — a newer keystroke, a clear,
    // or the credential forget replaced them while a flush held its snapshot.
    if (pending.get(id) !== entry) return;
    if (!stands()) {
      pending.delete(id);
      return;
    }
    try {
      if (!text.trim()) {
        await deps.transport.deleteDraft(key.channel, {
          thread_id: key.thread || undefined,
          scope: key.scope,
        });
        if (pending.get(id) === entry) pending.delete(id);
        return;
      }
      const answer = await deps.transport.putDraft(key.channel, {
        thread_id: key.thread || undefined,
        scope: key.scope,
        text,
        ...(picks.length > 0 ? { mentions: picks } : {}),
        device_id: deps.deviceId(),
        device_label: deps.deviceLabel(),
      });
      // The client's last check and this landing aren't one step, so a forget
      // queued between them still keeps "Draft saved" off the cleared page.
      if (!stands()) {
        if (pending.get(id) === entry) pending.delete(id);
        return;
      }
      // Deleted during the flight — cleared on sending, or the box emptied:
      // nothing is pending any more, so this landing doesn't say "saved"
      // over words that went. The request itself couldn't be cancelled, and
      // whether the server took it before or after a clear's DELETE is the
      // wire's ordering, which stays a residual here.
      if (!pending.has(id)) return;
      // A newer keystroke during the flight keeps its own pending words.
      if (pending.get(id) === entry) pending.delete(id);
      deps.onSaved(key, answer.replaced);
    } catch {
      // Offline or refused: the device copy is the draft; retry later, but
      // only while the credential these words were typed under stands, and
      // only where they're still this scope's pending words. A clear during
      // the flight deleted them, and a missing entry was once put back here
      // for the next flush to PUT again, resurrecting a draft the reader had
      // just sent or discarded; a newer keystroke replaced them likewise.
      if (!stands()) {
        if (pending.get(id) === entry) pending.delete(id);
        return;
      }
      if (pending.get(id) === entry) pending.set(id, entry);
    }
  }

  return {
    noteTyped(key, text, picks = []) {
      const stands = deps.captureCredential();
      const id = idOf(key);
      cancelTimer(id);
      // Blank words are no draft: nothing to sync, and no timer left armed
      // for a later clear to have to cancel.
      if (!text.trim()) {
        pending.delete(id);
        return;
      }
      // Nowhere to land: no token, a refused one, or a replacement this
      // capture just noticed and forgot. The device copy holds the words.
      if (!stands()) {
        pending.delete(id);
        return;
      }
      pending.set(id, { key, text, picks: mentionPicksOf([...picks]), stands });
      if (!deps.autosync()) return;
      timers.set(
        id,
        deps.schedule(() => {
          timers.delete(id);
          const held = pending.get(id);
          if (held) void sync(held);
        }, DRAFT_AUTOSYNC_IDLE_MS),
      );
    },
    saveNow(key, text, picks = []) {
      const stands = deps.captureCredential();
      cancelTimer(idOf(key));
      if (!stands()) {
        pending.delete(idOf(key));
        return Promise.resolve();
      }
      const entry = { key, text, picks: mentionPicksOf([...picks]), stands };
      pending.set(idOf(key), entry);
      return sync(entry);
    },
    async clear(key) {
      const stands = deps.captureCredential();
      const id = idOf(key);
      cancelTimer(id);
      pending.delete(id);
      // A DELETE is a write like any other: one with nowhere to land isn't sent.
      if (!stands()) return;
      try {
        await deps.transport.deleteDraft(key.channel, {
          thread_id: key.thread || undefined,
          scope: key.scope,
        });
      } catch {
        // Already gone locally; the server copy ages out on its own.
      }
    },
    async fetchChannel(channel) {
      const answer = await deps.transport.getDrafts(channel);
      return answer.drafts;
    },
    async flushPending() {
      for (const held of [...pending.values()]) {
        await sync(held);
      }
    },
    forget() {
      for (const id of [...timers.keys()]) cancelTimer(id);
      pending.clear();
    },
  };
}

const DRAFT_DEVICE_KEY = "vibe-talk.draft-device";

/** This device's stable draft identity, kept in device storage. */
export function draftDeviceId(storage: {
  getItem(key: string): string | null;
  setItem(key: string, value: string): void;
}, freshId: () => string): string {
  try {
    const held = storage.getItem(DRAFT_DEVICE_KEY);
    if (held) return held;
    const made = freshId();
    storage.setItem(DRAFT_DEVICE_KEY, made);
    return made;
  } catch {
    return freshId();
  }
}

/** A coarse device label from a capability token, for the continue offer. */
export function draftDeviceLabel(capability: string): string {
  if (/mobile/i.test(capability)) return "phone";
  if (/tablet/i.test(capability)) return "tablet";
  return "laptop";
}

/** "3 min ago" beside a draft's server stamp, for the continue offer. */
export function draftAgeWords(updatedMs: number, nowMs: number): string {
  const minutes = Math.max(0, Math.round((nowMs - updatedMs) / 60000));
  if (minutes < 1) return "just now";
  if (minutes === 1) return "1 min ago";
  if (minutes < 60) return `${minutes} min ago`;
  const hours = Math.round(minutes / 60);
  return hours === 1 ? "1 hr ago" : `${hours} hr ago`;
}
