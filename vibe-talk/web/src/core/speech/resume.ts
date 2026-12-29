// Where a held or carried read had got to when it was interrupted, and how often one ticket may
// be asked for the same block without a fresh gesture from the reader (`#2625
// vibe-talk-read-aloud-block0-asked-twice`). Pure arithmetic over a player's timeline, with no
// browser or page state, so the page's resume paths and their tests share one rule: a resume
// carries on from what was heard, never from the top of a block already heard, and no ticket is
// asked for one block endlessly by machinery (a resume, a view switch, a retry) — only a fresh
// gesture of the reader's asks without limit. `#3505 reader-exact-resume` adds the place itself:
// which scheduled block the audio clock has actually reached, and the record a reload reads it
// back from, so a drill-in, Back and a reload can't disagree about where the reader was.

import { silentBefore } from "./read-steering.ts";
import type { ReadTimeline } from "./read-steering.ts";

/**
 * Why one speech request was made, named on the request itself so the server's log can tell a
 * reader's gesture from the page's own machinery: a tap or start (`tap`), steering to another
 * block or the same one again (`jump`), a held read carried on (`resume`), a read carried over
 * a view switch (`view-switch`), a failure answered (`retry`), or autoplay going on (`autoplay`).
 */
export type ReadReason = "tap" | "jump" | "resume" | "view-switch" | "retry" | "autoplay";

/** The reasons that are the reader's own fresh gesture: they ask without limit and reset the cap. */
export function isGestureReason(reason: string): boolean {
  return reason === "tap" || reason === "jump";
}

/**
 * How much of one part's audio had been heard at `now` (audio-clock seconds), and whether that
 * is all of it. `expectedMs` is how long the part is expected to run (its text at the learned
 * pace) while not all of it has arrived; once it has, its own arrived length rules. The
 * arithmetic is the sentence light's (`showReadingSentence`): time on the clock before the
 * first sample and inside an underrun's gaps is not speech heard.
 */
export function heardPosition(
  timeline: ReadTimeline | null,
  now: number,
  expectedMs: number,
): { heardMs: number; done: boolean } {
  if (timeline === null || timeline.startsAt === null) return { heardMs: 0, done: false };
  // `reader-highlight-sync`: a resumed part's skip is part of what was heard, so a second
  // hold resumes from the whole of it, not from the later of the two stretches.
  const offset = timeline.offset || 0;
  const arrived = offset + timeline.endsAt - timeline.startsAt - silentBefore(timeline, timeline.endsAt);
  const length = timeline.finished ? arrived : Math.max(arrived, expectedMs / 1000);
  const heard = Math.min(now, timeline.endsAt);
  const said = offset + Math.max(0, heard - timeline.startsAt - silentBefore(timeline, heard));
  return { heardMs: Math.round(said * 1000), done: length > 0 && said >= length };
}

/**
 * How many times one ticket (`key`: a prepared URL and its block) may be asked for without a
 * fresh gesture: `ask(key, true)` is a gesture — always allowed, and the count starts over;
 * `ask(key, false)` is machinery (a resume, a view switch, a retry) — allowed while the count
 * since the last gesture is at most `limit`. Beyond that the caller skips the block rather
 * than asking a vendor to say it yet again.
 */
export function createBlockAskLedger(limit: number) {
  const counts = new Map<string, number>();
  return {
    ask(key: string, gesture: boolean): boolean {
      if (gesture) {
        counts.set(key, 0);
        return true;
      }
      const asked = (counts.get(key) ?? 0) + 1;
      counts.set(key, asked);
      return asked <= limit;
    },
  };
}

/**
 * `#3505 reader-exact-resume`. Which of a read's scheduled blocks the voice is in at `now`
 * (audio-clock seconds), by the clock alone: the last block whose first sample, plus the
 * route's `latency`, has reached the speaker. The segment a timer last announced isn't that
 * fact — blocks are scheduled minutes ahead, and on a loaded phone the wakeup that announces
 * one arrives after the clock has crossed into it, so a capture trusting the timer names the
 * paragraph the voice already left. Never before `standing`, either: a jump's target stands
 * scheduled a cushion ahead of the clock, and nothing earlier is being heard instead.
 */
export function dueSegment(
  timelines: readonly (ReadTimeline | null | undefined)[],
  now: number,
  latency = 0,
  standing = 0,
): number {
  let due = standing;
  timelines.forEach((timeline, at) => {
    if (timeline && timeline.startsAt !== null && timeline.startsAt + latency <= now && at > due) due = at;
  });
  return due;
}

/** The reader's place, in the device's storage and this window's (`#3505`). */
export const READER_PLACE_KEY = "vibe-talk.voice.reader-place";

/**
 * `#3505 reader-exact-resume`. How long a kept place may cue itself again: two hours from the
 * moment the reader left it. That's a sitting — a document read through, a phone reclaimed
 * and reopened, another channel glanced at — and it's short enough that a channel opened
 * hours later, or tomorrow, doesn't stand a reader up over a message nobody still means to
 * hear. The place is refreshed as the voice moves and again as the reader walks away from it,
 * so the age judged here is always the age of the departure, never of the read's start.
 */
export const READER_PLACE_MAX_AGE_MS = 2 * 60 * 60 * 1000;

/** Whether `record` is young enough to cue at `now` (`READER_PLACE_MAX_AGE_MS`). */
export function readerPlaceFresh(record: ReaderPlaceRecord, now: number): boolean {
  const age = now - record.at;
  // A clock put back a little is a clock, not a forged record; a place dated well ahead of
  // now would otherwise stay "fresh" until that date arrived.
  return age >= -5 * 60 * 1000 && age <= READER_PLACE_MAX_AGE_MS;
}

/**
 * `#3505 reader-exact-resume`. Heard milliseconds measured at pace `from`, as milliseconds of
 * audio spoken at pace `to` (percents, null where no pace was chosen). The words heard are
 * the fact, and their duration isn't: ten seconds at 100% is five seconds of the same words
 * at 200%, so a resume that dropped ten seconds of the faster audio would skip half a
 * paragraph nobody heard. An unchosen pace counts as 100, which is what the pace box shows
 * for it; a voice agent configured away from its normal speed makes that leg approximate by
 * exactly its own departure, and nothing on the page can know that speed.
 */
export function heardMsAtPace(heardMs: number, from: number | null, to: number | null): number {
  const was = from !== null && from > 0 ? from : 100;
  const now = to !== null && to > 0 ? to : 100;
  return was === now ? heardMs : Math.round((heardMs * was) / now);
}

/**
 * `#3505 reader-exact-resume`. A short digest of what a read's messages said when the read
 * started, or null where any of them couldn't be read then. The read carries it unchanged
 * however often its place is written, because an edit landing during playback isn't words
 * the voice said, however the rows stand when a tick or a departure writes the place.
 * Block, chunk and sentence are
 * positions inside words; an edited message is other words, and dropping heard time into it
 * by a stale index lands nowhere in particular. FNV-1a is plenty here — this tells an edit
 * from the same text, and it guards nothing.
 */
export function readerContentDigest(texts: readonly (string | null | undefined)[]): string | null {
  let hash = 0x811c9dc5;
  for (const text of texts) {
    if (typeof text !== "string") return null;
    for (let at = 0; at < text.length; at += 1) {
      hash ^= text.charCodeAt(at);
      hash = Math.imul(hash, 0x01000193) >>> 0;
    }
    // One message's end is a fact too: "ab" + "c" isn't "a" + "bc".
    hash ^= 0x2f;
    hash = Math.imul(hash, 0x01000193) >>> 0;
  }
  return hash.toString(16).padStart(8, "0");
}

/**
 * `#3505 reader-exact-resume`. Whether the words a kept place indexes can no longer be
 * trusted as the words that were read. A missing digest on either side is a "no" too: a
 * later part deleted meanwhile digests as null, and treating that as unedited resumed by
 * indexes into a row that no longer holds all its messages.
 */
export function readerPlaceEdited(kept: string | null, now: string | null): boolean {
  return kept === null || now === null || kept !== now;
}

/**
 * `#3505 reader-exact-resume`. Whether a kept place may be taken up under the voice now
 * selected. Usually that's the exact voice that spoke, since one cloud voice's heard
 * milliseconds don't land in another's mouth. The one exception is a cloud read the device
 * voice took over — a fallback chain's tail, or Read with device voice — where `voice`
 * names the device that really spoke and `selectedVoice` the cloud selection it spoke
 * under: that selection standing again cues the device chunks it left, rather than waiting
 * for a toggle the reader has no reason to make.
 */
export function readerVoiceStands(
  place: { readonly voice?: string; readonly selectedVoice?: string },
  selected: string,
): boolean {
  return selected === place.voice ||
    (place.voice !== undefined && place.voice.startsWith("browser|") &&
      place.selectedVoice !== undefined && selected === place.selectedVoice);
}

/**
 * `#3505 reader-exact-resume`. Where a message read stands, kept across a reload: the
 * credential and channel it belongs to, the voice that was reading it (a device chunk and a
 * prepared block name different cuts of the same words, so neither means anything to the
 * other voice, and one cloud voice's heard milliseconds don't land in another's mouth
 * either), the pace those milliseconds were measured at, a digest of the words they sit
 * inside, and the snapshot a view switch carries — parts, part, block or chunk, the sentence
 * lit there, how much of the block was heard, and whether the reader had held it.
 */
export interface ReaderPlaceRecord {
  readonly v: 1;
  readonly identity: string;
  readonly channel: string;
  readonly playback: "audio" | "browser";
  /** The exact voice: playback, its source and a chosen catalogue voice (`readVoiceIdentity`). */
  readonly voice: string;
  /**
   * The voice selected when the read started, where the record names one. It differs from
   * `voice` only for a device read under a cloud selection (`readerVoiceStands`); a record
   * written before the field existed keeps the exact-voice rule alone.
   */
  readonly selectedVoice?: string;
  /** The pace the kept audio was spoken at, in percent; null where none was chosen. */
  readonly pace: number | null;
  /** `readerContentDigest` of the read's messages, or null where one couldn't be read. */
  readonly digest: string | null;
  readonly readingMode: boolean;
  readonly id: string;
  readonly parts: string[];
  readonly part: number;
  readonly block: number | null;
  readonly chunk: number | null;
  readonly sentence: number | null;
  readonly heardMs: number;
  readonly heardDone: boolean;
  readonly paused: boolean;
  readonly at: number;
}

/**
 * The record `raw` holds, or null where it holds none this page can trust. Storage is a
 * boundary like the network: another page, an older shape or a hand-edited key must restore
 * nothing rather than cue a reader on a message that was never read, and every number is
 * bounded so a damaged place can't ask a voice to drop a day of audio.
 */
export function readerPlaceOf(raw: string | null): ReaderPlaceRecord | null {
  if (!raw) return null;
  let held: Record<string, unknown> | null = null;
  try {
    held = JSON.parse(raw) as Record<string, unknown> | null;
  } catch (_error) {
    return null;
  }
  if (held === null || typeof held !== "object" || held.v !== 1) return null;
  const word = (value: unknown): value is string =>
    typeof value === "string" && value !== "" && value.length <= 512;
  const place = (value: unknown): value is number | null =>
    value === null || (Number.isInteger(value) && (value as number) >= 0 && (value as number) <= 100_000);
  if (!word(held.identity) || !word(held.channel) || !word(held.id)) return null;
  if (held.playback !== "audio" && held.playback !== "browser") return null;
  if (!word(held.voice)) return null;
  if (held.selectedVoice !== undefined && !word(held.selectedVoice)) return null;
  if (!(held.pace === null || (Number.isFinite(held.pace) && (held.pace as number) > 0 && (held.pace as number) <= 1000))) return null;
  if (!(held.digest === null || (typeof held.digest === "string" && /^[0-9a-f]{8}$/u.test(held.digest)))) return null;
  if (!Array.isArray(held.parts) || held.parts.length === 0 || held.parts.length > 64 ||
      !held.parts.every(word) || held.parts[0] !== held.id) return null;
  if (!Number.isInteger(held.part) || (held.part as number) < 0 || (held.part as number) >= held.parts.length) return null;
  if (!place(held.block) || !place(held.chunk) || !place(held.sentence)) return null;
  if (!Number.isFinite(held.heardMs) || (held.heardMs as number) < 0 || (held.heardMs as number) > 86_400_000) return null;
  if (typeof held.readingMode !== "boolean" || typeof held.heardDone !== "boolean" ||
      typeof held.paused !== "boolean" || !Number.isFinite(held.at)) return null;
  return held as unknown as ReaderPlaceRecord;
}
