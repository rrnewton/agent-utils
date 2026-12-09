// Where a held or carried read had got to when it was interrupted, and how often one ticket may
// be asked for the same block without a fresh gesture from the reader (`#2625
// vibe-talk-read-aloud-block0-asked-twice`). Pure arithmetic over a player's timeline, with no
// browser or page state, so the page's resume paths and their tests share one rule: a resume
// carries on from what was heard, never from the top of a block already heard, and no ticket is
// asked for one block endlessly by machinery (a resume, a view switch, a retry) — only a fresh
// gesture of the reader's asks without limit.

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
