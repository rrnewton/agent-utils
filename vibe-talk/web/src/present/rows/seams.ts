// What the lines between a list's rows say (`#249 search-highlight`, `#250 date-separators`, `#439
// search-unmatched-separators`; `#624 voice-page-modularity`, moved from the legacy script into
// present/rows). The decision only: given what each row is — shown or not, a collapsed run's head or
// member, its day, how many messages it stands for — which line stands above or below each shown row
// and what a collapsed run's line says of its days. Drawing the lines is view/channel's.

import { dayRangeWords } from "../time/index.ts";
import type { DayClock } from "../time/index.ts";
import { gapWords } from "./labels.ts";

/** One row of a list, as far as its lines read it. */
export interface SeamRow {
  /** Its part in a collapsed run (`data-read-run`): "head", "member", or null for none. */
  readonly role: string | null;
  /** Whether it is shown: not filtered out, not hidden as read. */
  readonly shown: boolean;
  /** Its day (`dayKeyOf`), or null: no readable time, or a gathered reply drawn out of time order. */
  readonly day: number | null;
  /** How many messages it stands for. */
  readonly count: number;
  /**
   * `#2502 search-unmatched-count-spans-cards`: a row that ends a hidden stretch and stands for none of its
   * messages: a far search card, its seam, or an island's gap seam (what lies across it was never loaded
   * between). While a filter chooses rows, no gap is counted across it and no line is wanted on it.
   */
  readonly barrier?: boolean;
}

/** A line: a day (`kind` "day") or an unmatched gap ("gap"), and its words. */
export interface Seam {
  readonly kind: string;
  readonly words: string;
}

/** The lines a list wants, by the index of the row each stands on. */
export interface SeamPlan {
  /** What each shown row that is not a run's member has above and below it (and, `#2502`, a barrier its stretch's line). */
  readonly wanted: Map<number, { above: Seam | null; below: Seam | null }>;
  /** What each collapsed run's line says of its days, by the index of its head ("" for nothing). */
  readonly runDays: Map<number, string>;
}

/**
 * The lines between `rows`. For each row shown, the days it brings — its own, and those of the
 * stretch hidden before it — later than the last day already said are said once, as one range: on
 * the stretch's line where there is one (an unmatched gap while `gaps`, a filter choosing rows, or a
 * collapsed run's own line), and otherwise as a day rule of its own above the row. A gap after the
 * last row shown is drawn below that row. `clock` is "today", read once a pass.
 */
function seamPlan(rows: readonly SeamRow[], gaps: boolean, clock: DayClock): SeamPlan {
  const wanted = new Map<number, { above: Seam | null; below: Seam | null }>();
  const runDays = new Map<number, string>();
  // The latest day already said, and the stretch since the last row shown: its messages, its days.
  let said: number | null = null;
  let hidden = 0;
  let hiddenDays: (number | null)[] = [];
  let last: number | null = null;
  // The days among `days` later than the last said, as `{from, to}`, or null.
  const fresh = (days: (number | null)[]): { from: number; to: number } | null => {
    const later = days.filter((day): day is number => day !== null && (said === null || day > said));
    return later.length ? { from: Math.min(...later), to: Math.max(...later) } : null;
  };
  // `#2502`: the barrier the stretch now hidden began after, while no row has been shown since it.
  let afterBarrier: number | null = null;
  const lineOn = (at: number, below: boolean, seam: Seam): void => {
    const lines = wanted.get(at) || { above: null, below: null };
    if (below) lines.below = seam;
    else lines.above = seam;
    wanted.set(at, lines);
  };
  // The stretch hidden since the last row shown, or since a barrier, ends (at the barrier `endAt`, or at the end):
  // its gap is a line saying only its own messages and days. It stands below the last row shown; with none on its
  // side, right after the barrier it began after (liaison 1247), or, at the head of the list, above the barrier
  // that ends it.
  const closeStretch = (endAt: number | null): void => {
    if (gaps && hidden > 0) {
      const span = fresh(hiddenDays);
      const gap: Seam = { kind: "gap", words: gapWords(hidden, span ? dayRangeWords(span.from, span.to, clock) : "") };
      if (last !== null) lineOn(last, true, gap);
      else if (afterBarrier !== null) lineOn(afterBarrier, true, gap);
      else if (endAt !== null) lineOn(endAt, false, gap);
      if (span) said = said === null ? span.to : Math.max(said, span.to);
    }
    hidden = 0;
    hiddenDays = [];
  };
  for (let at = 0; at < rows.length; at += 1) {
    const row = rows[at] as SeamRow;
    // `#2502`: while a filter chooses rows, a barrier ends the stretch hidden before it, and the next stretch is
    // counted from it: no line stands across it, and none below a row on its other side.
    if (row.barrier) {
      if (gaps) {
        closeStretch(at);
        last = null;
        afterBarrier = at;
      }
      continue;
    }
    // A row hidden in a collapsed run is said by its run's line.
    if (row.role === "member") continue;
    if (!row.shown) {
      hidden += row.count;
      hiddenDays.push(row.day);
      continue;
    }
    if (row.role === "head") {
      // The run's line says the days the run brings, from the first of them to its last.
      const days = [row.day];
      for (let next = at + 1; next < rows.length && (rows[next] as SeamRow).role === "member"; next += 1) {
        days.push((rows[next] as SeamRow).day);
      }
      const span = fresh([...hiddenDays, ...days]);
      runDays.set(at, span ? dayRangeWords(span.from, span.to, clock) : "");
      if (span) said = span.to;
      wanted.set(at, { above: null, below: null });
    } else {
      const own = row.day;
      const span = fresh([...hiddenDays, own]);
      // Up to the row's own day, which the line stands right above.
      const days = span ? dayRangeWords(span.from, own === null ? span.to : own, clock) : "";
      let above: Seam | null = null;
      if (gaps && hidden > 0) above = { kind: "gap", words: gapWords(hidden, days) };
      else if (days) above = { kind: "day", words: days };
      wanted.set(at, { above, below: null });
      if (span) said = Math.max(span.to, own === null ? span.to : own);
    }
    hidden = 0;
    hiddenDays = [];
    last = at;
    afterBarrier = null;
  }
  closeStretch(null);
  return { wanted, runDays };
}

// What the page and the tests use of it.
export { seamPlan };
