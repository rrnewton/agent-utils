// Settings kept on the server (`#457 settings-server-side`; `#624 voice-page-modularity`, moved
// from the legacy script): the reconciler between this device's replica and the server's document.
//
// HOW IT SYNCS, in the replication model's terms (`ai_docs/transient/2026-10-23-replication-model.md`):
// the device's storage stays this device's replica — every reader and writer of a setting is
// unchanged, which is what keeps a setting working offline and at first paint. This is the update
// detector and reconciler between that replica and the server: the archive is the state both sides
// last agreed on, a short timer compares the replica against it and pushes what moved, and what
// another device moved arrives on the live streams as a `settings` event (and by re-read on focus
// and reconnect). Per-key last-writer-wins on the SERVER's stamp: a remote entry is applied only
// when its `updated_ms` is newer than the archive's, and a local change still on its way is left
// to land after it, which is the same rule the server applied in arrival order. First load after
// this shipped seeds the server from this device's values where it holds none — and only there, so
// the second device to load can never clobber the first one's choices with its stale copies. A
// failed push keeps the local value, says so quietly, and retries on the timer, because the replica
// still differs from the archive until the server takes it.

import { is } from "../../contract/index.ts";
import type { ClientSettings, Contract } from "../../contract/index.ts";
import type { ClockPort, StoragePort } from "../../ports/index.ts";
import { IDENTITY_KEY, SYNCED_SETTING_KEYS } from "./keys.ts";

/** How often the replica is compared with the archive. A settings write is a human act; a second
 * and a half is prompt, and far cheaper than asking on every keystroke of a dragged slider. */
const SETTINGS_SYNC_MS = 1750;

/** The largest value the server keeps for one setting, in characters to its bytes: the
 * server's `MAX_VALUE_BYTES`, mirrored so an oversized value is left local here rather
 * than refused there in a batch with everything else. */
const SETTINGS_VALUE_MAX = 64 * 1024;

/** Passes between whole re-reads of the document while nothing local moved: about a
 * minute at `SETTINGS_SYNC_MS`, the backstop behind the stream. */
const SETTINGS_REREAD_PASSES = 34;

/**
 * `#2577 settings-reload-loses-change`. Where this device records, per synced key, the server's stamp and a hash
 * of the value it last agreed, for the first read after the next load. A device record, never synced: written
 * only where the archive changes, and read only by the first read.
 */
export const SETTINGS_RECORD_KEY = "vibe-talk.settings-sync.record";

/** The record's format. A record in another format is an older page's: ignored and cleared. */
const SETTINGS_RECORD_VERSION = 1;

/** What a page found in this device's storage as it loaded (`#2577`), before the sign-in rewrote any value. */
export interface SettingsAtLoad {
  /** Each synced key's value at load, null for none. */
  readonly values: ReadonlyMap<string, string | null>;
  /** The record as it was stored at load, unread; null for none. */
  readonly record: string | null;
}

/**
 * Take what this device holds as the page loads (`#2577`): called once, before the sign-in, whose own writes
 * (a stored value read as this page reads it) are not the reader's changes. Storage that refuses gives nothing
 * back, and the first read keeps the rule it had before the record.
 */
export function captureSettingsAtLoad(storage: StoragePort): SettingsAtLoad {
  try {
    const values = new Map<string, string | null>();
    for (const key of SYNCED_SETTING_KEYS) values.set(key, storage.getItem(key));
    return { values, record: storage.getItem(SETTINGS_RECORD_KEY) };
  } catch (_error) {
    return { values: new Map(), record: null };
  }
}

/** A value's 32-bit FNV-1a hash in hex, "-" for none: the record needs only equality of it (`#2577`). */
function valueHash(value: string | null): string {
  if (value === null) return "-";
  let hash = 0x811c9dc5;
  for (let index = 0; index < value.length; index += 1) {
    hash ^= value.charCodeAt(index);
    hash = Math.imul(hash, 0x01000193) >>> 0;
  }
  return hash.toString(16).padStart(8, "0");
}

/** One key's line in the record: the server's stamp and the agreed value's hash. */
interface RecordedSetting {
  readonly updatedMs: number;
  readonly hash: string;
}

/** The record's keys, when `text` is a record in this format under `scope`; null for anything else. */
function readRecord(text: string | null, scope: string): Map<string, RecordedSetting> | null {
  if (text === null) return null;
  try {
    const parsed: unknown = JSON.parse(text);
    if (!parsed || typeof parsed !== "object") return null;
    const record = parsed as { v?: unknown; scope?: unknown; keys?: unknown };
    if (record.v !== SETTINGS_RECORD_VERSION || record.scope !== scope || !record.keys || typeof record.keys !== "object") {
      return null;
    }
    const keys = new Map<string, RecordedSetting>();
    for (const [key, line] of Object.entries(record.keys)) {
      if (Array.isArray(line) && typeof line[0] === "number" && typeof line[1] === "string") {
        keys.set(key, { updatedMs: line[0], hash: line[1] });
      }
    }
    return keys;
  } catch (_error) {
    return null;
  }
}

/** What this page and the server last agreed for one key: the value (null for none held) and the
 * server's stamp for it. */
export interface AgreedSetting {
  readonly value: string | null;
  readonly updatedMs: number;
}

/** One entry the server holds, as its answers and stream frames carry it. */
type ServerEntry = ClientSettings["settings"][number];

/** What the reconciler asks of the page. */
export interface SettingsSyncDependencies {
  /** The device's storage: the replica. */
  readonly storage: StoragePort;
  /** `#2577`: what the page found as it loaded (`captureSettingsAtLoad`). Without it, the first read keeps the snapshot rule alone. */
  readonly atLoad?: SettingsAtLoad;
  /** `#2577`: names the server and the account the record belongs to (the page passes its origin and token); the token alone without it. */
  recordScope?(): string;
  readonly clock: ClockPort;
  /** A request to the server, decoded against the contract (web/src/core/api `decoded`). */
  decoded<K extends keyof Contract>(
    type: K,
    path: string,
    options?: { method?: string; body?: unknown },
  ): Promise<Contract[K]>;
  /** The token held now, or "" for none. */
  token(): string;
  /** What the token may do, as the server last said: "read", "write", or null for unknown. */
  tokenScope(): string | null;
  /**
   * Put one synced key's kept value into force, as its own control would. Called only after the
   * replica holds the new value.
   */
  apply(key: string): void;
  /**
   * Capture the credential one pass, refresh or frame belongs to (`#3469`);
   * absent in doubles, where no credential can go. The sync's own epoch
   * can't answer this alone, because an epoch doesn't notice anything: a
   * swap nothing captured during a landing left the epoch standing, so the
   * old document applied whole and its record persisted scoped to the
   * replacement. Asking a capture does notice, and runs the forget before
   * it answers false.
   */
  captureCredential?(): () => boolean;
  /** Settings' quiet word about the sync: "" while it is keeping up. */
  status(text: string): void;
  /** The server's settings were read or written: after every read, write and stream frame. */
  landed(): void;
}

/** The reconciler. */
export interface SettingsSync {
  /** What this page and the server last agreed for `key`, if anything. */
  agreed(key: string): AgreedSetting | undefined;
  /** This device's kept value for a synced key, or null where it holds none (or storage is refused). */
  local(key: string): string | null;
  /** Whether the server keeps settings, as its client-config said. */
  setSupported(supported: boolean): void;
  /** Sign-out: the next credential is unproven until proven, and the archive was agreed under this one. */
  forget(): void;
  /**
   * The token is proven: start keeping the replica and the server's document in agreement. True
   * the first time, when the caller makes the first pass and arms the timer (`keepPassing`); on
   * every later call, a pass is made here and false returned.
   */
  start(): boolean;
  /** Arm the self-rescheduling timer: a pass every `SETTINGS_SYNC_MS` after the last ended. */
  keepPassing(): void;
  /** One reconciliation pass. Failures keep every local value and are retried by the timer. */
  syncOnce(): Promise<void>;
  /** Re-read the document, for the moments a missed stream frame could hide in: refocus, reconnect. */
  refresh(): Promise<void>;
  /** One `settings` frame off either live stream. Unreadable frames are dropped. */
  onFrame(frame: { readonly data?: string | null | undefined }): void;
}

/** A reconciler over `deps`, holding nothing agreed yet. */
export function createSettingsSync(deps: SettingsSyncDependencies): SettingsSync {
  /**
   * What this page and the server last agreed, by key. The whole sync is the difference between
   * this and the replica.
   */
  const syncedArchive = new Map<string, AgreedSetting>();

  /** Whether the first read of the server's document has landed: until it has, nothing is pushed,
   * so a load cannot overwrite another device's newer choice with this one's not-yet-checked copy. */
  let settingsSyncReady = false;

  /**
   * Which credential this sync is keeping settings for (`#3469` core review),
   * moved by every `forget` and captured as a pass or refresh starts.
   *
   * The client's own last `stands()` and this landing aren't one step, so a
   * forget already queued between them used to clear the archive and then
   * watch the old first read repopulate it, mark the sync ready, scope its
   * record to the replacement and send its seed under that token — after
   * which recovery saw nothing to ask. Every await here checks the epoch it
   * started in, the catch included, and a pass that lost it lands nothing,
   * words nothing and clears nothing it no longer owns. It isn't the whole
   * guard, though (`#3469`): an epoch only moves where `forget` already
   * ran, so each act takes the session's capture beside it
   * (`captureStanding`), and asking that is what notices a replacement
   * nothing else has captured yet.
   */
  let settingsSyncEpoch = 0;

  /**
   * Whether the act starting now still stands, epoch and credential both
   * (`#3469`). The capture goes first, because taking it is what can
   * notice another tab's replacement and run the forget — epoch included
   * — so an act that began behind a swap answers false from its first ask
   * rather than reading for the replacement. Where the generation has
   * already moved, the capture notices nothing, which is why the epoch is
   * asked too: a forget queued in a gap needs no swap left to spot.
   */
  function captureStanding(): { epoch: number; stands: () => boolean } {
    const credential = deps.captureCredential ? deps.captureCredential() : () => true;
    const epoch = settingsSyncEpoch;
    return { epoch, stands: () => epoch === settingsSyncEpoch && credential() };
  }

  /**
   * The epoch whose push or read is on the wire now, so the timer never stacks
   * a second one on it. `forget` clears it with the epoch's move: leaving the
   * old pass busy until its `finally` would make the replacement's `start`
   * return early and ask nothing at all. A stale pass ending beside the new
   * one then finds another epoch here and leaves the flag to its owner.
   */
  let settingsSyncBusyAt: number | null = null;

  /** False once the server has said it has no such route or no store: settings stay local, unsynced
   * and unretried, rather than asking a question with a permanent answer every second and a half. */
  let settingsSyncSupported = false;

  /** Whether the sync's timer is armed: armed once, by the first proven sign-in. */
  let settingsSyncStarted = false;

  /** Whether the token now held has been proved by a `/client-config` answer. Nothing reads with
   * an unproven token: the sync waits behind the same proof, and signing out un-proves it. */
  let settingsSyncProven = false;

  /**
   * The line a change crosses while no credential stands proven: taken in
   * `start` where no forget set one, and otherwise only as a proven sync
   * becomes unproven (`forget` says why). A key that moves after that and
   * before the next read lands is a change in flight, protected like any
   * other; one that never moved is a migration candidate, and the server's
   * held value rightly wins over it.
   */
  const settingsAtStart = new Map<string, string | null>();

  /** Reconciliation passes since the document was last re-read whole: a missed stream frame
   * (a lagged settings receiver is skipped, never reset) is healed by a slow re-read, not left
   * to whenever the reader next refocuses the page. */
  let settingsPassesSinceRead = 0;

  /**
   * The values this device's push on the wire sent, by key, until its answer has been taken (`#2576
   * settings-sync-stale-echo`). A key the reader moved again since it was sent is still a local change on
   * its way, even where it moved BACK to the value agreed before: that push's answer, or its frame, is an
   * older echo, and the latest local choice wins over it.
   */
  const sentInFlight = new Map<string, string | null>();

  /** `#2577`: the record this load found, by key, once `start` has checked its scope; read only by the first read. */
  let recordAtLoad: Map<string, RecordedSetting> | null = null;

  /** Whom the record belongs to: this server and this account, as a hash; the token itself is never kept. */
  function recordScope(): string {
    try {
      return valueHash(deps.recordScope ? deps.recordScope() : deps.token());
    } catch (_error) {
      // No origin or token to name: a scope no stored record carries, so none is applied.
      return valueHash("");
    }
  }

  /**
   * Write the record from the archive (`#2577`), at the end of each archive update: never on its own path or timer.
   * Two tabs of one device share it, so a key another tab recorded at a newer stamp keeps that line: a tab with an
   * older view never moves a key's agreement back.
   */
  function persistRecord(): void {
    const scope = recordScope();
    let stored: string | null = null;
    try {
      stored = deps.storage.getItem(SETTINGS_RECORD_KEY);
    } catch (_error) {
      return;
    }
    const lines = new Map<string, readonly [number, string]>();
    for (const [key, held] of readRecord(stored, scope) ?? []) lines.set(key, [held.updatedMs, held.hash]);
    for (const [key, agreed] of syncedArchive) {
      const held = lines.get(key);
      if (held && held[0] > agreed.updatedMs) continue;
      lines.set(key, [agreed.updatedMs, valueHash(agreed.value)]);
    }
    const keys = Object.fromEntries([...lines].sort(([one], [two]) => (one < two ? -1 : one > two ? 1 : 0)));
    const text = JSON.stringify({ v: SETTINGS_RECORD_VERSION, scope, keys });
    if (text === stored) return;
    try {
      deps.storage.setItem(SETTINGS_RECORD_KEY, text);
    } catch (_error) {
      // A browser that refuses storage keeps no record: the next load's first read keeps the snapshot rule.
    }
  }

  /**
   * `#2577`. On the first read, whether the reader changed this key before the page loaded, after the last
   * agreement this device recorded, with nothing written to it since: the recorded stamp is still the server's,
   * and the value found at load (before the sign-in rewrote any) is not the one agreed. A newer stamp means another
   * write landed first, and the server's value wins, as it did before there was a record.
   */
  function changedBeforeLoad(entry: ServerEntry): boolean {
    const recorded = recordAtLoad?.get(entry.key);
    const values = deps.atLoad?.values;
    if (!recorded || !values || !values.has(entry.key) || recorded.updatedMs !== entry.updated_ms) return false;
    return valueHash(values.get(entry.key) ?? null) !== recorded.hash;
  }

  /** This device's kept value for a synced key, or null where it holds none. */
  function localSettingValue(key: string): string | null {
    try {
      return deps.storage.getItem(key);
    } catch (_error) {
      return null;
    }
  }

  /** Keep a synced value on this device, or forget it, exactly as the setting's own writer would. */
  function keepLocalSetting(key: string, value: string | null): void {
    try {
      if (value === null) deps.storage.removeItem(key);
      else deps.storage.setItem(key, value);
    } catch (_error) {
      // A browser that refuses storage honours the applied value for this session only.
    }
  }

  /**
   * After a remote value is applied, the archive adopts what this page actually kept. Several
   * settings canonicalize as they apply — a clamped pace, an order this page no longer knows
   * read as the default, a read-aloud voice this device cannot offer kept as its own — and
   * the canonical form is THIS page's reading, not a new choice: pushing it back would move
   * every other device's setting merely because this one opened. A forget is kept a forget:
   * an apply that writes its default back does not resurrect the key.
   */
  function adoptAppliedSetting(key: string, value: string | null, updatedMs: number): void {
    if (value === null) {
      keepLocalSetting(key, null);
      syncedArchive.set(key, { value: null, updatedMs });
      return;
    }
    syncedArchive.set(key, { value: localSettingValue(key), updatedMs });
  }

  /**
   * Whether the credential went while `key` was being applied, with that
   * key left as nobody's pending change where it did (`#3469`).
   *
   * The forget retakes the `settingsAtStart` line from a half-landed
   * document, and the key in flight is the one `adoptAppliedSetting`
   * never got to reconcile: the archive held the server's value, while
   * storage held what the apply actually kept — a canonicalized form, a
   * default written back over a forgotten key, or a merge nobody pushed.
   * Left that way, the replacement's first read read the difference as
   * the reader's own change, kept the local copy over the value its
   * server held, and the next pass pushed it. So the local half of the
   * adopt still happens here — a forget stays a forget, and the line
   * takes what storage holds — while the archive the clear emptied stays
   * empty. Keys the landing had already reconciled need none of this:
   * their archive and storage agreed when the line was taken.
   */
  function interrupted(key: string, value: string | null, stands: () => boolean): boolean {
    if (stands()) return false;
    if (value === null) keepLocalSetting(key, null);
    if (settingsAtStart.has(key)) settingsAtStart.set(key, localSettingValue(key));
    return true;
  }

  /**
   * Take entries the server holds — a read's whole document, a write's answer, a stream frame's
   * changes — into the archive, and into this device where they are newer than what it agreed.
   * With `whole`, a synced key absent from the entries is one the server does not hold.
   */
  function takeServerSettings(
    entries: readonly ServerEntry[], whole: boolean, stands: () => boolean = () => true,
  ): boolean {
    // At entry too (`#3469`), since a document that applies nothing —
    // every value already held, or pending — would otherwise meet its
    // first capture only at the record below, scoped to whoever holds
    // the token by then.
    if (!stands()) return false;
    const seen = new Set<string>();
    for (const entry of entries) {
      if (!SYNCED_SETTING_KEYS.includes(entry.key)) continue;
      seen.add(entry.key);
      const agreed = syncedArchive.get(entry.key);
      if (agreed && entry.updated_ms < agreed.updatedMs) continue;
      const local = localSettingValue(entry.key);
      // A local change the server has not taken yet stands: it lands after this entry and wins
      // by the same arrival rule, and taking the remote value now would lose it silently. On
      // the first read there is no agreement yet, so "changed" is against the snapshot.
      const sent = sentInFlight.get(entry.key);
      const pendingLocal = (agreed
        ? local !== agreed.value
        : (settingsAtStart.has(entry.key) && local !== settingsAtStart.get(entry.key)) || changedBeforeLoad(entry))
        || (sent !== undefined && local !== sent);
      syncedArchive.set(entry.key, { value: entry.value, updatedMs: entry.updated_ms });
      if (pendingLocal || local === entry.value) continue;
      // `#488 slack-app-agents`. Who is who was kept per device until it synced, so the first read
      // finds each device with choices of its own: merged, the server's winning an account both name,
      // and the merge pushed by the next pass (the archive keeps the server's value, which differs).
      if (!agreed && entry.key === IDENTITY_KEY && local !== null && entry.value !== null) {
        const merged = mergedIdentities(local, entry.value);
        if (merged !== null && merged !== entry.value) {
          keepLocalSetting(entry.key, merged);
          deps.apply(entry.key);
          if (interrupted(entry.key, merged, stands)) return false;
          continue;
        }
      }
      keepLocalSetting(entry.key, entry.value);
      deps.apply(entry.key);
      // An apply can run the whole forget nested inside it (`#3469`):
      // the system-messages key reaches the toggle, whose pins and
      // stream capture the credential. Adopting past that resurrects
      // the archive the forget cleared, and the loop would go on
      // applying this document into it. Asking the capture notices a
      // swap the apply itself captured nothing of, and the key in
      // flight is reconciled on the way out (`interrupted`).
      if (interrupted(entry.key, entry.value, stands)) return false;
      adoptAppliedSetting(entry.key, entry.value, entry.updated_ms);
    }
    if (whole) {
      settingsPassesSinceRead = 0;
      for (const key of SYNCED_SETTING_KEYS) {
        if (seen.has(key)) continue;
        // Absent from the whole document: the server does not hold it — never set, or
        // forgotten, or purged. A key this page agreed a value for is forgotten here too,
        // which is also what stops the page that forgot it asking again every pass.
        const agreed = syncedArchive.get(key);
        if (!agreed) {
          // No agreement yet: this is the first read, and a local value here is the
          // migration's seed, not something a forget is clearing.
          syncedArchive.set(key, { value: null, updatedMs: 0 });
          continue;
        }
        const local = localSettingValue(key);
        const sent = sentInFlight.get(key);
        const pendingLocal = local !== agreed.value || (sent !== undefined && local !== sent);
        syncedArchive.set(key, { value: null, updatedMs: agreed.updatedMs });
        if (pendingLocal || local === null) continue;
        keepLocalSetting(key, null);
        deps.apply(key);
        if (interrupted(key, null, stands)) return false;
        adoptAppliedSetting(key, null, agreed.updatedMs);
      }
    }
    // The record is scoped from the token held now (`#3469`), so the
    // landing asks once more before it writes one or says it landed:
    // a swap behind the last apply has no other capture to meet.
    if (!stands()) return false;
    persistRecord();
    deps.landed();
    return true;
  }

  /**
   * Take a push's answer, then settle each key it sent that the reader has not moved since (`#2576`). The
   * answer, and every frame met while the push was on the wire, are in the archive now: a key still at the
   * value it sent but agreed at another lost to that value — another device's newer write, met in a frame
   * that outran this push's own echo, or the earlier device's value a seed may not move — and that value
   * is put into force here, as it would have been had it arrived after the answer. Left as it was, the key
   * would read as a local change and the next pass would push the beaten value back over it.
   */
  function takePushAnswer(
    entries: readonly ServerEntry[], stands: () => boolean = () => true,
  ): boolean {
    if (!takeServerSettings(entries, true, stands)) return false;
    for (const [key, sent] of sentInFlight) {
      const agreed = syncedArchive.get(key);
      const local = localSettingValue(key);
      if (!agreed || local !== sent || local === agreed.value) continue;
      keepLocalSetting(key, agreed.value);
      deps.apply(key);
      if (interrupted(key, agreed.value, stands)) return false;
      adoptAppliedSetting(key, agreed.value, agreed.updatedMs);
    }
    if (!stands()) return false;
    persistRecord();
    return true;
  }

  async function syncSettingsOnce(): Promise<void> {
    if (settingsSyncBusyAt !== null || !settingsSyncSupported || !settingsSyncProven || !deps.token()) return;
    // Whose pass this is, asked after every await below (`#3469` core
    // review), credential captured rather than epoch alone (`#3469`):
    // taking the capture is what notices a swap the timer met first,
    // and that pass then asks nothing for the replacement.
    const { epoch, stands } = captureStanding();
    if (!stands()) return;
    settingsSyncBusyAt = epoch;
    try {
      if (!settingsSyncReady) {
        const held = await deps.decoded("ClientSettings", "/api/v1/client-settings");
        if (!stands()) return;
        // Ready and the seed only where the landing finished (`#3469`):
        // a forget inside it left no archive to be ready with, and a
        // seed built from it would travel under the replacement.
        if (!takeServerSettings(held.settings, true, stands)) return;
        settingsSyncReady = true;
        recordAtLoad = null;
        // The one-time migration: this device's values, offered only where the server holds
        // none. Seeds ride the first push below as their own list, never as sets.
        const seed: ServerEntry[] = [];
        for (const key of SYNCED_SETTING_KEYS) {
          const agreed = syncedArchive.get(key);
          const local = localSettingValue(key);
          if (agreed && agreed.value === null && local !== null) {
            seed.push({ key, value: local, updated_ms: 0 });
          }
        }
        // A read-scope token reads the document and applies it, and writes nothing:
        // asking would only be refused, on every pass, beside work it may do.
        if (seed.length > 0 && deps.tokenScope() !== "read") {
          for (const entry of seed) sentInFlight.set(entry.key, entry.value);
          try {
            const answer = await deps.decoded("ClientSettings", "/api/v1/client-settings", {
              method: "PUT",
              body: { set: [], seed },
            });
            if (!stands()) return;
            // The whole document back: a seed another device beat this one to arrives here as
            // that device's value, and replaces the stale local copy it outraced.
            if (!takePushAnswer(answer.settings, stands)) return;
          } finally {
            // Only its own: a stale pass ending beside the replacement's
            // seed would otherwise take the values that seed still needs.
            if (stands()) sentInFlight.clear();
          }
        }
        if (stands()) deps.status("");
        return;
      }
      const set: ServerEntry[] = [];
      let tooLarge = false;
      for (const key of SYNCED_SETTING_KEYS) {
        const agreed = syncedArchive.get(key);
        const local = localSettingValue(key);
        if (!agreed || local !== agreed.value) {
          // One value over the server's limit refused whole would stop every other
          // setting syncing behind it: it stays local, the rest still go.
          if (local !== null && local.length > SETTINGS_VALUE_MAX) {
            tooLarge = true;
            continue;
          }
          set.push({ key, value: local, updated_ms: 0 });
        }
      }
      if (deps.tokenScope() === "read") {
        if (set.length > 0) {
          deps.status("This token may only read, so settings stay on this device.");
        }
        return;
      }
      if (set.length === 0) {
        settingsPassesSinceRead += 1;
        if (settingsPassesSinceRead >= SETTINGS_REREAD_PASSES) {
          const held = await deps.decoded("ClientSettings", "/api/v1/client-settings");
          if (!stands()) return;
          if (!takeServerSettings(held.settings, true, stands)) return;
        }
        deps.status(tooLarge
          ? "One setting is too large for the server to keep, so it stays on this device."
          : "");
        return;
      }
      if (!stands()) return;
      deps.status("Settings are being saved to the server…");
      for (const entry of set) sentInFlight.set(entry.key, entry.value);
      try {
        const answer = await deps.decoded("ClientSettings", "/api/v1/client-settings", {
          method: "PUT",
          body: { set, seed: [] },
        });
        if (!stands()) return;
        if (!takePushAnswer(answer.settings, stands)) return;
      } finally {
        if (stands()) sentInFlight.clear();
      }
      if (stands()) deps.status("");
    } catch (error) {
      // The credential went while this pass was on the wire (`#3469` review,
      // core review). The epoch, not proven: a replacement may already stand
      // proven by the time a slow old pass fails, and its 404 would mark the
      // new server unsupported and word the new token's status. The forget
      // un-proved the sync on its way through either way, so the timer asks
      // nothing until sign-in proves a token again.
      if (!stands()) return;
      if (settingsSyncRefused(error)) {
        settingsSyncSupported = false;
        deps.status((error as { refusal?: unknown } | null)?.refusal === "scoped"
          ? "This token cannot use synced settings, so yours stay on this device."
          : "This server does not keep settings, so yours stay on this device.");
        return;
      }
      deps.status(
        "Settings are kept on this device for now — saving to the server will retry.");
    } finally {
      if (settingsSyncBusyAt === epoch) settingsSyncBusyAt = null;
    }
  }

  async function refreshServerSettings(): Promise<void> {
    if (settingsSyncBusyAt !== null || !settingsSyncSupported || !settingsSyncReady || !settingsSyncProven || !deps.token()) return;
    const { epoch, stands } = captureStanding();
    if (!stands()) return;
    settingsSyncBusyAt = epoch;
    try {
      const held = await deps.decoded("ClientSettings", "/api/v1/client-settings");
      if (!stands()) return;
      takeServerSettings(held.settings, true, stands);
    } catch (_error) {
      // The timer's next pass and the stream both carry this; a failed re-read
      // says nothing new, and a stale one (`#3469` core review) isn't this
      // credential's failure to carry at all.
      if (!stands()) return;
    } finally {
      if (settingsSyncBusyAt === epoch) settingsSyncBusyAt = null;
    }
  }

  return {
    agreed: (key) => syncedArchive.get(key),
    local: localSettingValue,
    setSupported(supported) {
      settingsSyncSupported = supported;
    },
    forget() {
      const wasProven = settingsSyncProven;
      // The epoch first (`#3469` core review), so a pass whose answer is
      // already queued behind this clear finds itself stale, and busy and
      // the sent values go with it: recovery may ask at once, and a frame
      // under the next token isn't judged against a dead pass's push.
      settingsSyncEpoch += 1;
      settingsSyncBusyAt = null;
      sentInFlight.clear();
      settingsSyncProven = false;
      settingsSyncReady = false;
      settingsSyncSupported = false;
      // The snapshot belongs to the proven-to-unproven transition, and
      // nothing touches it while unproven (`#3469` fold, core review).
      // Every forget retaking it protected only a same-token re-save: on the
      // normal path Save forgets again before storing a replacement, so a
      // preference moved after the refusal became its own snapshot and the
      // server's older value won. A first forget before any proof sets the
      // line too, since a token refused at boot was never proven and a
      // change made on the sign-in screen still deserves one.
      //
      // A key already in flight keeps what was agreed as its line, not the
      // local value, or a change made less than one pass before the forget
      // would equal its own snapshot in exactly the same way. The exception
      // is a seed candidate — absent from the server at no stamp, and unmoved
      // since the last line, as a read-scope token leaves one — because a
      // stale device copy nobody chose shouldn't beat the replacement's. A
      // key nothing was agreed for yet — the first read still on the wire —
      // keeps the line `start` took for the same reason.
      if (wasProven || settingsAtStart.size === 0) {
        const line = new Map<string, string | null>();
        for (const key of SYNCED_SETTING_KEYS) {
          const local = localSettingValue(key);
          const agreed = syncedArchive.get(key);
          const seedCandidate = agreed?.value === null && agreed.updatedMs === 0 &&
            local === settingsAtStart.get(key);
          line.set(key, agreed && local !== agreed.value && !seedCandidate ? agreed.value
            : !agreed && settingsAtStart.has(key) ? settingsAtStart.get(key) ?? null
            : local);
        }
        settingsAtStart.clear();
        for (const [key, value] of line) settingsAtStart.set(key, value);
      }
      syncedArchive.clear();
      // `#2577`: the record was agreed under this credential; the next one starts without it.
      recordAtLoad = null;
      try {
        deps.storage.removeItem(SETTINGS_RECORD_KEY);
      } catch (_error) {
        // Storage that refuses kept no record.
      }
    },
    start() {
      settingsSyncProven = true;
      if (settingsSyncStarted) {
        syncSettingsOnce().catch(() => {});
        return false;
      }
      settingsSyncStarted = true;
      // Only where no forget already took one: a credential can go before the
      // sync ever started, and that snapshot is still the line.
      if (settingsAtStart.size === 0) {
        for (const key of SYNCED_SETTING_KEYS) settingsAtStart.set(key, localSettingValue(key));
      }
      // `#2577`: the record found at load counts only if it is this server's and this account's. Any other — another
      // server's, another token's, an older page's, or unreadable — is ignored and cleared, never applied.
      const scope = recordScope();
      recordAtLoad = readRecord(deps.atLoad?.record ?? null, scope);
      try {
        const stored = deps.storage.getItem(SETTINGS_RECORD_KEY);
        if (stored !== null && readRecord(stored, scope) === null) deps.storage.removeItem(SETTINGS_RECORD_KEY);
      } catch (_error) {
        // Storage that refuses holds no record to clear.
      }
      return true;
    },
    keepPassing() {
      // Self-rescheduling rather than an interval: a slow pass can never stack a second one on itself.
      const tick = (): void => {
        syncSettingsOnce()
          .catch(() => {})
          .then(() => deps.clock.setTimeout(tick, SETTINGS_SYNC_MS));
      };
      deps.clock.setTimeout(tick, SETTINGS_SYNC_MS);
    },
    syncOnce: syncSettingsOnce,
    refresh: refreshServerSettings,
    onFrame(frame) {
      if (!settingsSyncProven || !frame.data) return;
      // The capture at entry (`#3469`): the stream's guard judged the
      // frame before this landing began, and an apply inside it can
      // still notice a replacement and forget — or nothing can, which
      // is why this is the session's capture and not the epoch alone.
      const { stands } = captureStanding();
      if (!stands()) return;
      let payload: unknown = null;
      try {
        payload = JSON.parse(frame.data);
      } catch (_error) {
        return;
      }
      if (!is("ClientSettings", payload)) return;
      takeServerSettings(payload.settings, false, stands);
    },
  };
}

/**
 * `#488 slack-app-agents`. Two devices' who-is-who choices as one, the server's winning an account
 * both name, as the stored JSON; null when either is not a map this page can read.
 */
export function mergedIdentities(local: string, server: string): string | null {
  try {
    const mine: unknown = JSON.parse(local);
    const theirs: unknown = JSON.parse(server);
    const map = (value: unknown): value is Record<string, unknown> =>
      !!value && typeof value === "object" && !Array.isArray(value);
    if (!map(mine) || !map(theirs)) return null;
    return JSON.stringify({ ...mine, ...theirs });
  } catch (_error) {
    return null;
  }
}

/** Whether this refusal is the permanent kind: no such route, or no store to keep settings in. */
function settingsSyncRefused(error: unknown): boolean {
  // No route, no store, a token outside the route's scope, or a write the server will
  // never take as written: asking again in two seconds gets the same answer forever.
  // An invalid token isn't here, because the credential forget un-proves the sync
  // before this is asked, and the next proven token deserves its own answer.
  //
  // A 403 counts only where this server's own code named it scoped (`#3469`
  // fold). A gateway's uncoded 403 says nothing about the credential or the
  // route, and it used to disable sync until the next client-config happened
  // to turn it back on. A 400 and a 404 stay deployment facts without a code,
  // because neither is a judgement of the token: an older server without the
  // route answers 404 with whatever body it has, and a 400 refuses the write
  // as written, which the next pass would write again word for word.
  const failed = error as { status?: unknown; code?: unknown; refusal?: unknown } | null | undefined;
  return !!failed && (failed.status === 404 || failed.status === 400 ||
    failed.refusal === "scoped" || failed.code === "storage_not_configured");
}
