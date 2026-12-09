// Tests for web/src/core/channels/islands.ts on its own (`#2426 vibe-talk-sparse-loading-program`,
// slice R2): where a far-back reader's island breaks off from the newest window, the gaps a break-off
// leaves, where they stand among the rows, and how a fill narrows and closes them. Pure: no DOM.

import { test } from "node:test";
import assert from "node:assert/strict";

import { moduleForTests } from "../../../web/build.mjs";

const CHANNELS = await moduleForTests("src/core/channels/index.ts");
const { GAP_BLANK_MIN_PX, GAP_COUNT_FLOOR_PLUS, countClosesGap, gapActualAt, gapBlankPx, gapCountFrom, gapCountShown, gapCountWords, gapForRun, gapHeightFromLayout, gapLine, gapPlaces, gapsAboveFloor, narrowGap, placeStretch, planBreakOff, planTopTrim, seamsBelow, typicalRowPx, withGap } = CHANNELS;

const T0 = Date.parse("2026-11-01T00:00:00Z");
const held = (n) => Array.from({ length: n }, (_, i) => ({ id: String(1000 + i), ms: T0 + i * 60000 }));
const message = (i) => ({ id: String(1000 + i), timestamp: new Date(T0 + i * 60000).toISOString(), content: `m${i}` });
const BUDGET = { newestRows: 150, islandRows: 100 };

test("`#2426` R2: no break-off while the reader is in the newest window, or while what is held fits", () => {
  const rows = held(600);
  assert.equal(planBreakOff(rows, null, new Set(), BUDGET), null, "no reader, no break-off");
  assert.equal(planBreakOff(rows, 599, new Set(), BUDGET), null, "at the foot");
  assert.equal(planBreakOff(rows, 450, new Set(), BUDGET), null, "inside the newest 150");
  assert.equal(planBreakOff(held(250), 10, new Set(), BUDGET), null, "250 held fit 150 + 100");
  assert.equal(planBreakOff(held(260), 10, new Set(), BUDGET, 20), null, "inside the slack");
});

test("`#2426` R2: a far-back reader keeps an island around them and the newest window; the middle goes", () => {
  const rows = held(600);
  const plan = planBreakOff(rows, 100, new Set(), BUDGET);
  // Island: 100 rows around index 100 (49 above, 50 below): 51..150. Newest window: 450..599.
  assert.deepStrictEqual(plan, [{ first: 151, last: 449 }]);
  const kept = rows.length - (449 - 151 + 1);
  assert.equal(kept, BUDGET.newestRows + BUDGET.islandRows + 51, "kept = newest + island + the rows older than the island");
  // An island at the very top keeps its full size inside the held stretch.
  assert.deepStrictEqual(planBreakOff(rows, 0, new Set(), BUDGET), [{ first: 100, last: 449 }]);
  // An island that would touch the newest window is no break-off.
  assert.equal(planBreakOff(rows, 420, new Set(), BUDGET), null);
});

test("`#2426` R2: a pinned row between stays, splitting what goes into runs; the plan's properties hold at random", () => {
  const rows = held(600);
  const pins = new Set(["1300"]);
  assert.deepStrictEqual(planBreakOff(rows, 100, pins, BUDGET), [{ first: 151, last: 299 }, { first: 301, last: 449 }]);
  let seed = 7;
  const rand = () => { seed = (seed * 1103515245 + 12345) % 2147483648; return seed / 2147483648; };
  for (let trial = 0; trial < 300; trial += 1) {
    const n = 1 + Math.floor(rand() * 900);
    const r = held(n);
    const anchor = Math.floor(rand() * n);
    const pinSet = new Set(Array.from({ length: Math.floor(rand() * 5) }, () => String(1000 + Math.floor(rand() * n))));
    const budget = { newestRows: 1 + Math.floor(rand() * 200), islandRows: 1 + Math.floor(rand() * 200) };
    const plan = planBreakOff(r, anchor, pinSet, budget) || [];
    const gone = new Set();
    for (const run of plan) for (let at = run.first; at <= run.last; at += 1) gone.add(at);
    assert.ok(!gone.has(anchor), "the row being read went");
    for (let at = Math.max(0, n - budget.newestRows); at < n; at += 1) assert.ok(!gone.has(at), "a newest-window row went");
    for (const at of gone) assert.ok(!pinSet.has(r[at].id), "a pinned row went");
    for (const at of gone) assert.ok(at > anchor, "a row older than the reader went: that is the floor's business");
    for (const run of plan) assert.ok(r[run.first - 1] && r[run.last + 1], "a run is not between two held rows");
    if (plan.length) assert.ok(n - gone.size >= budget.newestRows + Math.min(budget.islandRows, anchor + 1), "kept less than the budgets");
  }
});

test("`#2426` R2: a run leaves a gap with its edges, count and height; gaps stand above the first row past their older edge", () => {
  const rows = held(600);
  const gap = gapForRun(rows, { first: 151, last: 449 }, 29910.4);
  assert.deepStrictEqual(gap, { olderId: "1150", olderMs: rows[150].ms, newerId: "1450", newerMs: rows[450].ms, count: 299, heightPx: 29910 });
  assert.equal(gapForRun(rows, { first: 0, last: 9 }, null), null, "a run at the top is the floor, not a gap");
  assert.equal(gapLine(gap), "299 messages not loaded");
  assert.equal(gapLine({ ...gap, count: 1 }), "1 message not loaded");
  assert.equal(gapLine({ ...gap, count: null }), "Messages not loaded");
  assert.equal(gapLine(gap, true), "299 messages not loaded · tap to load", "a failed fill's seam says it is tappable");
  assert.equal(gapLine({ ...gap, count: null }, true), "Messages not loaded · tap to load");
  const shown = [...Array.from({ length: 151 }, (_, i) => message(i)), ...Array.from({ length: 150 }, (_, i) => message(450 + i))];
  const places = gapPlaces(shown, [gap]);
  assert.deepStrictEqual([...places.keys()], ["1150"]);
  // The older edge let go of in turn: the gap still stands, above the first newer row.
  const lessShown = shown.filter((row) => row.id !== "1150");
  assert.deepStrictEqual([...gapPlaces(lessShown, [gap]).keys()], ["1149"]);
  // Nothing newer than it: not between two islands, left out.
  assert.equal(gapPlaces(shown.slice(0, 151), [gap]).size, 0);
  const later = { ...gap, olderId: "1500", olderMs: rows[500].ms, newerId: "1550", newerMs: rows[550].ms };
  const two = withGap(withGap([], later), gap);
  assert.deepStrictEqual(two.map((g) => g.olderId), ["1150", "1500"], "gaps kept oldest first");
  // A break-off further back runs into the gap that stood: one gap, counts and heights summed.
  const further = gapForRun(rows, { first: 101, last: 150 }, 500);
  const joined = withGap([gap], { ...further, newerId: gap.newerId, newerMs: gap.newerMs });
  assert.deepStrictEqual(joined, [{ olderId: "1100", olderMs: rows[100].ms, newerId: "1450", newerMs: rows[450].ms, count: 349, heightPx: 30410 }]);
  assert.equal(withGap([{ ...gap, count: null }], { ...further, newerId: gap.newerId, newerMs: gap.newerMs })[0].count, null,
    "an uncounted gap joined stays uncounted");
});

test("`#2426` R2: a fill narrows a gap from the side it came from and closes it on contact or when the read is exhausted", () => {
  const rows = held(600);
  const gap = gapForRun(rows, { first: 151, last: 449 }, 2990);
  // From the older side (the reader came down from the island): 50 rows below its edge.
  const down = narrowGap(gap, "older", Array.from({ length: 50 }, (_, i) => message(151 + i)), false);
  assert.deepStrictEqual([down.olderId, down.newerId, down.count, down.heightPx], ["1200", "1450", 249, 2490]);
  // From the newer side (the reader came up from the newest window): 50 rows above its edge.
  const up = narrowGap(down, "newer", Array.from({ length: 50 }, (_, i) => message(400 + i)), false);
  assert.deepStrictEqual([up.olderId, up.newerId, up.count], ["1200", "1400", 199]);
  // A fill that reaches the other edge closes it.
  assert.equal(narrowGap(up, "older", Array.from({ length: 201 }, (_, i) => message(201 + i)), false), null);
  // An exhausted read closes it too; an empty one that is not leaves it as it was.
  assert.equal(narrowGap(up, "older", [], true), null);
  assert.equal(narrowGap(up, "older", [], false), up);
  // An uncounted gap stays uncounted.
  const loose = narrowGap({ ...gap, count: null, heightPx: null }, "older", [message(160)], false);
  assert.deepStrictEqual([loose.olderId, loose.count, loose.heightPx], ["1160", null, null]);
});

test("`#2426` R2: a far-back reader's island lets the rows older than it go; a pin older than it stops the trim", () => {
  const rows = held(600);
  assert.equal(planTopTrim(rows, 599, new Set(), BUDGET), null, "at the foot: the residency layer's discard, not this");
  assert.equal(planTopTrim(held(240), 100, new Set(), BUDGET), null, "what is held fits");
  assert.equal(planTopTrim(rows, 30, new Set(), BUDGET), null, "the island already reaches the top");
  // Island: 100 rows around index 300 (49 above): keep from 251.
  assert.equal(planTopTrim(rows, 300, new Set(), BUDGET), 251);
  assert.equal(planTopTrim(rows, 300, new Set(["1100"]), BUDGET), 100, "the oldest pin older than the island stops it");
  assert.equal(planTopTrim(rows, 300, new Set(["1000"]), BUDGET), null, "a pin at the very top keeps everything");
  for (let trial = 0; trial < 200; trial += 1) {
    const n = 1 + ((trial * 37) % 800);
    const anchor = (trial * 53) % n;
    const at = planTopTrim(held(n), anchor, new Set(), BUDGET);
    if (at !== null) assert.ok(at > 0 && at <= anchor, `trim at ${at} would take the row being read (${anchor})`);
  }
});

test("`#2426` R2: a late reply riding with its root does not close a gap; only top-level messages move its edge", () => {
  const rows = held(600);
  const gap = gapForRun(rows, { first: 151, last: 449 }, null);
  const root = { ...message(160), thread: { id: "t160", is_root: true } };
  const lateReply = { id: "9999", timestamp: new Date(T0 + 590 * 60000).toISOString(), content: "late", thread: { id: "t160", is_root: false } };
  const next = narrowGap(gap, "older", [root, lateReply], false);
  assert.ok(next !== null, "a late reply past the newer edge closed the gap");
  assert.equal(next.olderId, "1160");
});

test("`#2426` R2: residency giving up the far-back island raises the floor past its seam, and the seam goes", () => {
  const rows = held(600);
  const far = gapForRun(rows, { first: 101, last: 299 }, null);
  const near = gapForRun(rows, { first: 401, last: 449 }, null);
  assert.deepStrictEqual(gapsAboveFloor([far, near], null), [far, near], "no floor: every gap stands");
  assert.deepStrictEqual(gapsAboveFloor([far, near], rows[350].ms), [near], "the gap under the floor went");
  assert.deepStrictEqual(gapsAboveFloor([far, near], rows[300].ms), [near], "a floor on the newer edge: the gap is under it");
  assert.deepStrictEqual(gapsAboveFloor([far], rows[299].ms), [far], "a floor inside the gap leaves it standing");
  assert.deepStrictEqual(gapsAboveFloor(undefined, rows[10].ms), []);
});

test("`#2426` R3: a link's stretch lands under the floor as a new island, grows the held top, or splits or narrows a gap", () => {
  const all = held(1000);
  const rows = all.slice(600);
  // Under everything held: a new island, floor down to it, an uncounted gap above it.
  const below = placeStretch(rows, [], all.slice(200, 221));
  assert.equal(below.lowersFloor, true);
  assert.equal(below.floorMs, all[200].ms);
  assert.deepStrictEqual(below.gaps.map((g) => [g.olderId, g.newerId, g.count]), [["1220", "1600", null]]);
  // Reaching the oldest row held: the held stretch grows down, no gap.
  const grows = placeStretch(rows, [], all.slice(580, 601));
  assert.deepStrictEqual([grows.lowersFloor, grows.floorMs, grows.gaps.length], [true, all[580].ms, 0]);
  // Inside a gap, touching neither edge: two gaps around a new island.
  const gap = gapForRun(all, { first: 701, last: 899 }, 9000);
  const kept = all.filter((_, at) => at <= 700 || at >= 900);
  const split = placeStretch(kept.slice(600), [gap], all.slice(790, 811));
  assert.deepStrictEqual(split.gaps.map((g) => [g.olderId, g.newerId, g.count]), [["1700", "1790", null], ["1810", "1900", null]]);
  // Touching the older edge: the gap narrows from it.
  const narrowed = placeStretch(kept.slice(600), [gap], all.slice(690, 721));
  assert.deepStrictEqual(narrowed.gaps.map((g) => [g.olderId, g.newerId]), [["1720", "1900"]]);
  // Among held rows: nothing.
  assert.deepStrictEqual(placeStretch(rows, [gap], all.slice(950, 960)).gaps, [gap]);
});

test("`#2426` R3: a link's box is as tall as the median message measured near it, within its bounds", () => {
  assert.equal(typicalRowPx([], 84, 500), 84, "nothing measured: the fallback");
  assert.equal(typicalRowPx([216, 150, 268], 84, 500), 216);
  assert.equal(typicalRowPx([100, 200, 300, 400], 84, 500), 250);
  assert.equal(typicalRowPx([40, 50, 60], 84, 500), 84, "never under the fallback");
  assert.equal(typicalRowPx([900, 1000, 1100], 84, 500), 500, "never over the cap");
  assert.equal(typicalRowPx([0, NaN, 216], 84, 500), 216, "unmeasured rows are left out");
});

test("`#2426` (B)(a): seams below the reader add their counts; an uncounted one makes the count a floor", () => {
  assert.deepStrictEqual(seamsBelow([], 300), { count: 0, open: false });
  assert.deepStrictEqual(seamsBelow([{ top: 100, count: 50 }, { top: 400, count: 19 }], 300), { count: 19, open: false }, "a seam above the reader is not below");
  assert.deepStrictEqual(seamsBelow([{ top: 400, count: 19 }, { top: 900, count: null }], 300), { count: 19, open: true });
  assert.deepStrictEqual(seamsBelow([{ top: 299.5, count: 7 }], 300), { count: 7, open: false }, "a seam at the reading row's foot is below it");
});

test("`#2426` R5b: a gap counted from the server's copy says how many, with a + while the copy may hold fewer", () => {
  const gap = { olderId: "1000", olderMs: T0, newerId: "1300", newerMs: T0 + 300 * 60000, count: null, heightPx: null };
  assert.equal(GAP_COUNT_FLOOR_PLUS, true, "liaison 1348: N+ while the total is not exact");
  assert.equal(gapLine({ ...gap, count: 299, countExact: true }), "299 messages not loaded");
  assert.equal(gapLine({ ...gap, count: 299, countExact: false }), "299+ messages not loaded");
  assert.equal(gapLine({ ...gap, count: 1, countExact: false }), "1+ messages not loaded", "a floor of one is still messages");
  assert.equal(gapLine({ ...gap, count: 1, countExact: true }), "1 message not loaded");
  assert.equal(gapLine({ ...gap, count: 299 }), "299 messages not loaded", "a count the page made itself is exact");
  assert.equal(gapLine(gap), "Messages not loaded", "no count: no number, never 0 or NaN");
  assert.equal(gapLine({ ...gap, count: 299, countExact: false }, true), "299+ messages not loaded · tap to load");
  assert.equal(gapCountWords(0, true), "0 messages not loaded", "the words alone; no seam says it: an exact 0 closes its gap");
});

test("`#2426` R5b (liaison 1373): an exact 0 closes the gap; a copy's 0 that may hold fewer says no number", () => {
  const gap = { olderId: "1000", olderMs: T0, newerId: "1300", newerMs: T0 + 300 * 60000, count: null, heightPx: null };
  assert.equal(countClosesGap({ count: 0, exact: true }), true, "the copy holds the view whole: the edges are adjacent");
  assert.equal(countClosesGap({ count: 0, exact: false }), false, "the copy may lack what lies between");
  assert.equal(countClosesGap({ count: 1, exact: true }), false);
  assert.equal(countClosesGap({ count: 3, exact: false }), false);
  assert.equal(gapCountShown({ ...gap, count: 0, countExact: false }), null);
  assert.equal(gapLine({ ...gap, count: 0, countExact: false }), "Messages not loaded", "never \"0+ messages\"");
  assert.equal(gapLine({ ...gap, count: 0, countExact: false }, true), "Messages not loaded · tap to load");
  assert.equal(gapCountShown({ ...gap, count: 7, countExact: false }), 7);
  assert.equal(gapCountShown({ ...gap, count: 7 }), 7, "a count the page made itself is exact");
  assert.equal(gapCountShown(gap), null);
});

test("`#2426` R5b: a gap's count is the older edge's place less the newer edge's, less the edge itself", () => {
  // newer: how many of the view's messages are at or newer than each edge (the R5a layout route).
  assert.equal(gapCountFrom(901, 600), 300, "edges at places 900 and 599 from the newest: 300 between");
  assert.equal(gapCountFrom(601, 600), 0, "adjacent edges: nothing between");
  assert.equal(gapCountFrom(600, 600), null, "edges out of order are no answer");
  assert.equal(gapCountFrom(Number.NaN, 600), null);
  assert.equal(gapCountFrom(900.5, 600), null);
});

test("`#2867`: a gap's blank is min(actual height, one medium message), born at the chunk, floored at a tap target", () => {
  assert.equal(GAP_BLANK_MIN_PX, 48, "one tap target");
  assert.equal(gapBlankPx(29910, 84), 84, "a huge gap draws one medium message, not its whole height");
  assert.equal(gapBlankPx(200, 84), 84, "over the cap");
  assert.equal(gapBlankPx(84, 84), 84, "at the cap");
  assert.equal(gapBlankPx(60, 84), 60, "a small actual draws itself");
  assert.equal(gapBlankPx(30, 84), 48, "under a tap target: the floor");
  assert.equal(gapBlankPx(0, 84), 48, "no height had: the floor, never 0");
  assert.equal(gapBlankPx(null, 84), 84, "no actual had yet: born at the chunk, never a crease");
  assert.equal(gapBlankPx(Number.NaN, 84), 84, "an unusable actual is no actual");
  assert.equal(gapBlankPx(-5, 84), 84);
  assert.equal(gapBlankPx(120.6, 200), 121, "whole pixels");
  assert.equal(gapBlankPx(500, 0), 84, "no medium measured: the named fallback");
  assert.equal(gapBlankPx(500, Number.NaN), 84);
  assert.equal(gapBlankPx(500, 30), 48, "a medium under the tap target still floors");
});

test("`#2867`: a priced actual re-prices by the median's ratio when the width changes", () => {
  assert.equal(gapActualAt(100, 84, 84), 100, "same width: itself");
  assert.equal(gapActualAt(100, 84, 126), 150, "a wider median scales the sum up");
  assert.equal(gapActualAt(100, 126, 84), 67, "a narrower median scales it down, whole pixels");
  assert.equal(gapActualAt(100, 0, 84), 100, "no base had: as priced");
  assert.equal(gapActualAt(100, 84, Number.NaN), 100);
  assert.equal(gapActualAt(-1, 84, 84), 0, "an unusable height is no height");
  assert.equal(gapActualAt(Number.NaN, 84, 84), 0);
});

test("`#2867`: a gap's actual prices from its layout entries, stopping at the cap", () => {
  // Entries newest first, as a chunk below the newer edge answers them. At base 100, by the
  // estimator's rule: a short body prices 100 (up to three lines is the base), a 400-char body
  // prices 226 (ten lines), and a long body folds to four lines and prices 118.
  const entries = {
    length_utf16: [10, 400, 4000, 10, 10],
    lines: [1, 1, 20, 1, 1],
    flags: [0, 0, 1, 0, 0],
  };
  const all = gapHeightFromLayout(entries, 5, 100, 100000);
  assert.equal(all.priced, 5, "every message of the gap priced");
  assert.equal(all.complete, true);
  // 100 (short) + 226 (400 chars = 10 lines) + 118 (long, folded to 4 lines) + 100 + 100.
  assert.equal(all.heightPx, 644);
  const capped = gapHeightFromLayout(entries, 5, 100, 250);
  assert.deepStrictEqual([capped.priced, capped.complete], [2, false], "pricing stops once the sum reaches the cap");
  assert.equal(capped.heightPx, 326, "the floor sum: past the cap, so the blank is the cap");
  const atCap = gapHeightFromLayout(entries, 5, 100, 100);
  assert.deepStrictEqual([atCap.priced, atCap.complete, atCap.heightPx], [1, false, 100], "one entry settles a cap of one base");
  const one = gapHeightFromLayout(entries, 1, 100, 100);
  assert.deepStrictEqual([one.priced, one.complete, one.heightPx], [1, true, 100], "a one-message gap prices whole");
  const short = gapHeightFromLayout({ length_utf16: [10], lines: [1], flags: [0] }, 3, 100, 100000);
  assert.deepStrictEqual([short.priced, short.complete], [1, false], "the copy holds fewer entries than the count: a floor, not whole");
  assert.deepStrictEqual(gapHeightFromLayout(entries, 0, 100, 84), { heightPx: 0, priced: 0, complete: true }, "no messages: no height");
  assert.equal(gapHeightFromLayout(entries, -1, 100, 84), null, "a negative count is no answer");
  assert.equal(gapHeightFromLayout(entries, 2.5, 100, 84), null);
  assert.equal(gapHeightFromLayout(entries, Number.NaN, 100, 84), null);
  const ragged = gapHeightFromLayout({ length_utf16: [10, 10], lines: [1], flags: [0, 0] }, 2, 100, 100000);
  assert.deepStrictEqual([ragged.priced, ragged.complete], [1, false], "ragged arrays price only their common length");
});
