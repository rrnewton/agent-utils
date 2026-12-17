// The reader's intent, which exists before any audio does (`#3238`).
//
// Paused used to live only on the playing read, so a read that was loading,
// jumping or recovering had no paused state at all: a reply window opened
// over it, and then the audio arrived and talked over the owner. Intent is
// the single source the transport, the reply paths and the players all read.
//
// Transitions, exhaustively:
//
// | state                       | pause/reply | resume     | stop/new read |
// |-----------------------------|-------------|------------|---------------|
// | idle                        | no-op       | no-op      | idle          |
// | loading/jumping/recovering  | held        | playing    | idle          |
// | playing                     | held        | playing    | idle          |
// | held                        | held        | playing    | idle          |
//
// A player starting under a held intent cues up held and makes no sound.
// Stale timers and callbacks carry the generation they were armed under and
// do nothing once it moves, so a late announce or suspend can't talk over a
// pause or unpause a reply.

export type ReadIntent = "idle" | "playing" | "held";

export interface ReaderIntent {
  state(): ReadIntent;
  /** Whether a read exists in any phase, audio or not. */
  active(): boolean;
  held(): boolean;
  generation(): number;
  /** A read was asked for: it plays unless a hold already stands for it. */
  begin(hold?: boolean): number;
  /** Pause whatever phase the read is in. Whether this call held it. */
  pause(): boolean;
  resume(): boolean;
  stop(): void;
  /** Whether a callback armed under `generation` may still act. */
  current(generation: number): boolean;
}

export function createReaderIntent(): ReaderIntent {
  let state: ReadIntent = "idle";
  let generation = 0;
  return {
    state: () => state,
    active: () => state !== "idle",
    held: () => state === "held",
    generation: () => generation,
    begin(hold = false) {
      generation += 1;
      state = hold ? "held" : "playing";
      return generation;
    },
    pause() {
      if (state !== "playing") return false;
      state = "held";
      generation += 1;
      return true;
    },
    resume() {
      if (state !== "held") return false;
      state = "playing";
      generation += 1;
      return true;
    },
    stop() {
      state = "idle";
      generation += 1;
    },
    current(armed) {
      return armed === generation;
    },
  };
}

/**
 * `#3238`: the light follows the measured position, in both directions.
 * While audio arrives the length is an estimate, so the same elapsed speech
 * is a different share from one chunk to the next. Holding the furthest
 * share reached kept a short estimate's mistake for the rest of the segment
 * (sentences ahead, then standing still while the voice caught up), so each
 * look resyncs, bounded inside the segment.
 */
export function resyncThrough(measured: number): number {
  return Number.isFinite(measured) ? Math.min(1, Math.max(0, measured)) : 0;
}
