// Tests for `#1608 agent-transcripts-timeline`: the Transcripts core
// (agent · day labels, scoped filtering) and the server search keeping
// transcript hits apart from the raw feed's hits, hidden by default.

import { test } from "node:test";
import assert from "node:assert/strict";

import { moduleForTests } from "../../../web/build.mjs";

const CORE = await moduleForTests("src/core/transcripts/index.ts");
const SEARCH = await moduleForTests("src/core/search/index.ts");
const VIEW = await moduleForTests("src/view/transcript/index.ts");

function testClock() {
  const timers = new Map();
  let next = 1;
  return {
    setTimeout: (run, ms) => { timers.set(next, { run, ms }); return next++; },
    clearTimeout: (handle) => { timers.delete(handle); },
    fire: () => { const due = [...timers.values()]; timers.clear(); for (const { run } of due) run(); },
  };
}

const rows = [
  { channel: { id: "C1" }, thread_id: "t2", agent: "lane-b", team: null, day: "2026-11-14", source: "title" },
  { channel: { id: "C1" }, thread_id: "t1", agent: "coordx", team: "team-a", day: "2026-11-15", source: "metadata" },
  { channel: { id: "C1" }, thread_id: "t3", agent: "lane-a", team: null, day: "2026-11-15", source: "metadata" },
];

test("transcripts list as agent · day, newest day first, never a thread name", () => {
  const sorted = CORE.sortTranscripts(rows);
  assert.deepEqual(sorted.map((row) => CORE.transcriptLabel(row)), [
    "coordx · 2026-11-15",
    "lane-a · 2026-11-15",
    "lane-b · 2026-11-14",
  ]);
  for (const row of sorted) assert.ok(!CORE.transcriptLabel(row).includes(":"), "no slug: description");
});

test("the scoped search filters by agent, day and team only", () => {
  assert.equal(CORE.filterTranscripts(rows, "coordx").length, 1);
  assert.equal(CORE.filterTranscripts(rows, "2026-11-15").length, 2);
  assert.equal(CORE.filterTranscripts(rows, "team-a")[0].agent, "coordx");
  assert.equal(CORE.filterTranscripts(rows, "").length, 3);
  assert.equal(CORE.chunkMatches("the cache key ignored the region", "cache region"), true);
  assert.equal(CORE.chunkMatches("the cache key", "region"), false);
});

test("server search keeps transcript hits apart and clears them on a new search", async () => {
  const clock = testClock();
  const hit = (id) => ({ id, channel_id: "C1", timestamp: "2026-11-15T10:00:00Z" });
  const answers = [
    () => Promise.resolve({ hits: [hit("m1")], transcript_hits: [hit("x1")], scopes: [], resume_below_ms: null }),
    () => Promise.resolve({ hits: [], transcript_hits: [], scopes: [], resume_below_ms: null }),
  ];
  const owner = SEARCH.createServerSearch({
    clock,
    pathFor: () => "/search",
    fetchAnswer: () => answers.shift()(),
    render: () => {},
    guard: (fn) => { fn(); },
  });
  owner.schedule("key-1", true);
  clock.fire();
  await new Promise((resolve) => setImmediate(resolve));
  assert.deepEqual(owner.state().hits.map((one) => one.id), ["m1"]);
  assert.deepEqual(owner.state().transcriptHits.map((one) => one.id), ["x1"]);
  owner.schedule("key-2", true);
  assert.deepEqual(owner.state().transcriptHits, [], "a new search forgets the old transcript hits");
});

test("part A: a transcript message is known by its class or its root title, and only then", () => {
  const klass = { agent: "liaison", team: null, day: "2026-11-19", source: "metadata" };
  // Classed root and classed entry.
  assert.equal(CORE.isTranscriptMessage({ content: "anything", thread: { id: "t1", is_root: true, class: klass } }), true);
  assert.equal(CORE.isTranscriptMessage({ content: "thinking", thread: { id: "t1", is_root: false, class: klass } }), true);
  // A fresh daily root with no metadata: its whole text is the trace title.
  assert.equal(CORE.isTranscriptMessage({ content: "liaison main session trace, 2026-11-19 ET", thread: { id: "t2", is_root: true } }), true);
  // Near misses stay ordinary conversation.
  assert.equal(CORE.isTranscriptMessage({ content: "liaison main session trace, 2026-11-19 ET and more", thread: { id: "t3", is_root: true } }), false);
  assert.equal(CORE.isTranscriptMessage({ content: "liaison main session trace, 2026-11-19 ET", thread: { id: "t4", is_root: false } }), false);
  assert.equal(CORE.isTranscriptMessage({ content: "hello", thread: { id: "t5", is_root: true } }), false);
  assert.equal(CORE.isTranscriptMessage({ content: "hello" }), false);
  assert.equal(CORE.isTranscriptSummary({ id: "t1", class: klass }), true);
  assert.equal(CORE.isTranscriptSummary({ id: "t1" }), false);
});

test("part A: live folds, saved copies and restores keep transcript threads out of the raw feed", async () => {
  const CHANNELS = await moduleForTests("src/core/channels/index.ts");
  const { emptyCanon, foldLiveIn, createCopyOrder, restoreCanon, savedTimelineOf } = CHANNELS;
  const at = (s) => `2026-11-19T00:00:${String(s).padStart(2, "0")}Z`;
  const klass = { agent: "liaison", team: null, day: "2026-11-19", source: "metadata" };
  const root = { id: "r", timestamp: at(1), content: "liaison main session trace, 2026-11-19 ET", thread: { id: "tr", is_root: true, reply_count: 1, reply_count_exact: true, class: klass } };
  const entry = { id: "e", timestamp: at(2), content: "thinking", thread: { id: "tr", is_root: false, class: klass } };
  const plain = { id: "p", timestamp: at(3), content: "hello", thread: { id: "tp", is_root: true, reply_count: 0, reply_count_exact: true } };
  const canon = emptyCanon("c");
  let arrivals = 0;
  const deps = { ledger: createCopyOrder(), orderNow: () => 1, nextArrival: () => ++arrivals };
  foldLiveIn(canon, root, true, false, null, deps);
  foldLiveIn(canon, entry, true, false, null, deps);
  foldLiveIn(canon, plain, true, false, null, deps);
  assert.deepEqual(canon.messages.map((m) => m.id), ["p"], "a live transcript root or entry folded into the store");
  assert.equal(canon.threads.length, 0, "a live transcript entry moved a thread summary");
  // A store saved with transcript rows (an older build) restores without them.
  const polluted = emptyCanon("c");
  restoreCanon(polluted, {
    mode: "timeline", usedAt: 1, hasThreads: true, scope: null,
    messages: [root, entry, plain],
    threads: [{ id: "tr", updated_at: at(2), class: klass }, { id: "tp", updated_at: at(3) }],
    views: {}, dismissed: [], unplaced: [], removed: [], replyGaps: {}, passedOver: [], settledByDone: {},
  });
  assert.deepEqual(polluted.messages.map((m) => m.id), ["p"], "a restored saved copy brought transcript rows back");
  assert.deepEqual(polluted.threads.map((t) => t.id), ["tp"], "a restored saved copy brought the transcript summary back");
  // And a store holding them does not save them again.
  const held = emptyCanon("c");
  held.messages = [root, entry, plain];
  held.threads = [{ id: "tr", updated_at: at(2), class: klass }, { id: "tp", updated_at: at(3) }];
  const saved = savedTimelineOf(held, 1, null);
  assert.deepEqual(saved.messages.map((m) => m.id), ["p"]);
  assert.deepEqual(saved.threads.map((t) => t.id), ["tp"]);
});

test("part B: day windows merge in reading order with no chunk twice", () => {
  const at = (s) => `2026-11-19T00:00:${String(s).padStart(2, "0")}Z`;
  const chunk = (id, s) => ({ id: String(id), timestamp: at(s), content: `chunk ${id}` });
  const held = [chunk(3, 3), chunk(4, 4), chunk(5, 5)];
  // An older window prepends; a newer window appends; overlaps stand once.
  assert.deepEqual(CORE.mergeChunks(held, [chunk(1, 1), chunk(2, 2), chunk(3, 3)]).map((c) => c.id),
    ["1", "2", "3", "4", "5"]);
  assert.deepEqual(CORE.mergeChunks(held, [chunk(5, 5), chunk(6, 6)]).map((c) => c.id),
    ["3", "4", "5", "6"]);
  assert.deepEqual(CORE.sortChunks([chunk(9, 9), chunk(7, 7), chunk(8, 8)]).map((c) => c.id),
    ["7", "8", "9"]);
  assert.equal(CORE.chunkHeld(held, "4"), true);
  assert.equal(CORE.chunkHeld(held, "9"), false);
});

test("a chunk's time is said the channel rows' way in Eastern, never as a raw ISO stamp", () => {
  const was = process.env.TZ;
  process.env.TZ = "America/New_York";
  try {
    // 16:30 UTC is 12:30 PM in America/New_York (the zone this test pins).
    const said = VIEW.chunkWhen({ timestamp: "2026-10-12T16:30:00.000Z" });
    assert.equal(said, "10/12 12:30 PM");
    assert.ok(!said.includes("T16:30"), "a raw ISO stamp reached the screen");
    // A time that cannot be parsed shows the raw value, by the owner's rule.
    assert.equal(VIEW.chunkWhen({ timestamp: "not-a-time" }), "not-a-time");
    assert.equal(VIEW.chunkWhen({ timestamp: "" }), "");
  } finally {
    if (was === undefined) delete process.env.TZ;
    else process.env.TZ = was;
  }
});

test("#2153: the anchor pick is the first chunk reaching the scroller's top edge", () => {
  const geo = [
    { id: "a", top: 0, bottom: 50 },
    { id: "b", top: 50, bottom: 110 },
    { id: "c", top: 110, bottom: 170 },
  ];
  assert.deepEqual(CORE.pickAnchor(geo, 0), { id: "a", offset: 0 });
  assert.deepEqual(CORE.pickAnchor(geo, 60), { id: "b", offset: -10 });
  assert.deepEqual(CORE.pickAnchor(geo, 110), { id: "c", offset: 0 });
  assert.equal(CORE.pickAnchor(geo, 500), null);
  assert.equal(CORE.pickAnchor([], 0), null);
});

test("#2153: a saved transcript place is checked at the storage boundary", () => {
  const place = { channel: "C1", thread: "t1", anchor: "m9", atNewest: false, offset: -12 };
  assert.equal(CORE.validTranscriptPlace(place), true);
  assert.equal(CORE.validTranscriptPlace({ ...place, anchor: null, atNewest: true }), true);
  assert.equal(CORE.validTranscriptPlace({ ...place, thread: "" }), true);
  assert.equal(CORE.validTranscriptPlace({ ...place, offset: Number.NaN }), false);
  assert.equal(CORE.validTranscriptPlace({ ...place, anchor: 9 }), false);
  assert.equal(CORE.validTranscriptPlace({ ...place, channel: 9 }), false);
  assert.equal(CORE.validTranscriptPlace(null), false);
  assert.equal(CORE.validTranscriptPlace("C1"), false);
});

// `#3203 vibe-talk-transcript-pending-open`: the view over a small fake
// DOM, its follow interval captured and fired by hand (counts and order,
// never a wall clock).
function transcriptFixture(dayAnswers) {
  const element = () => {
    const el = {
      children: [], listeners: {}, dataset: {}, hidden: false, disabled: false,
      className: "", value: "", scrollTop: 0, scrollHeight: 1000, clientHeight: 500,
      style: { setProperty() {} },
      classList: { add() {} },
      append(...kids) { el.children.push(...kids); },
      replaceChildren(...kids) { el.children = [...kids]; },
      addEventListener(type, run) { (el.listeners[type] ||= []).push(run); },
      setAttribute() {},
      getBoundingClientRect: () => ({ top: 0, bottom: 50 }),
      querySelectorAll: () => el.children.filter((kid) => kid.dataset.transcriptMessage),
      querySelector: (selector) => el.children.find(
        (kid) => selector.includes(`"${kid.dataset.transcriptMessage}"`)) || null,
    };
    let text = "";
    Object.defineProperty(el, "textContent", {
      get: () => text + el.children.map((kid) => kid.textContent).join(" "),
      set: (value) => { text = String(value ?? ""); if (value) el.children = []; },
    });
    return el;
  };
  const els = {};
  for (const id of ["transcripts-view", "scroll-area", "transcripts-list", "transcripts-note",
    "transcripts-log", "transcripts-search", "transcripts-title", "transcripts-day",
    "transcripts-older"]) els[id] = element();
  const calls = [];
  const statuses = [];
  let interval = null;
  const savedDocument = globalThis.document;
  const savedCss = globalThis.CSS;
  globalThis.document = { createElement: () => element() };
  globalThis.CSS = { escape: (value) => String(value) };
  const view = VIEW.createTranscriptsView({
    el: (id) => els[id],
    api: (path) => {
      calls.push(path);
      if (path === "/api/v1/transcripts") return Promise.resolve({ transcripts: [rows[1]] });
      const answer = dayAnswers.length > 1 ? dayAnswers.shift() : dayAnswers[0];
      return typeof answer === "function" ? answer(path) : Promise.resolve(answer);
    },
    setStatus: (text) => statuses.push(text),
    every: (ms, run) => {
      interval = { ms, run, stopped: false };
      const own = interval;
      return () => { own.stopped = true; };
    },
  });
  return {
    view, els, calls, statuses,
    interval: () => interval,
    async tick() {
      if (interval && !interval.stopped) interval.run();
      for (let i = 0; i < 10; i += 1) await Promise.resolve();
    },
    restore() {
      if (savedDocument === undefined) delete globalThis.document; else globalThis.document = savedDocument;
      if (savedCss === undefined) delete globalThis.CSS; else globalThis.CSS = savedCss;
    },
  };
}

const pendingDay = { classification_pending: true, messages: [], has_more: false, next_before: null };
const dayChunk = (id, s) => ({ id, timestamp: `2026-11-15T00:00:${String(s).padStart(2, "0")}Z`, content: `chunk ${id}` });

test("#3203: a pending day retries on the follow interval and adopts the landed window whole", async () => {
  // A search target (not following): pending empty, then a newest window
  // with a way back, then the older window holding the target. The retry
  // must fire although the day is not followed, and the landed cursor
  // must be adopted or the target walk has nowhere to go.
  const fx = transcriptFixture([
    pendingDay,
    { messages: [dayChunk("m3", 3)], has_more: true, next_before: "cur-1" },
    { messages: [dayChunk("m1", 1), dayChunk("m2", 2)], has_more: false, next_before: null },
  ]);
  try {
    await fx.view.open();
    await fx.view.openAt({ channel_id: "C1", thread: { id: "t1" }, id: "m1" });
    assert.equal(fx.els["transcripts-log"].children.length, 0);
    assert.equal(fx.interval().ms, 4000, "the follow interval is reused");
    await fx.tick();
    assert.ok(fx.calls.some((path) => path.includes("before=cur-1")), `the landed cursor was not adopted: ${fx.calls}`);
    assert.deepEqual(
      fx.els["transcripts-log"].children.map((kid) => kid.dataset.transcriptMessage),
      ["m1", "m2", "m3"],
    );
  } finally { fx.restore(); }
});

test("#3203: an always-pending day stops at its cap with a visible status", async () => {
  const fx = transcriptFixture([pendingDay]);
  try {
    await fx.view.open();
    fx.els["transcripts-list"].children[0].children[0].listeners.click[0]();
    for (let i = 0; i < 10; i += 1) await Promise.resolve();
    for (let i = 0; i < 60 && !fx.interval().stopped; i += 1) await fx.tick();
    assert.equal(fx.calls.filter((path) => path.includes("/t1")).length, 46, "the open plus forty-five retries");
    assert.equal(fx.interval().stopped, true);
    assert.ok(fx.statuses.some((text) => /still/.test(text)), `no visible status: ${fx.statuses}`);
  } finally { fx.restore(); }
});

test("#3203: a 404 during pending is shown once and stops", async () => {
  const gone = new Error("not a transcript thread");
  gone.status = 404;
  const fx = transcriptFixture([pendingDay, () => Promise.reject(gone)]);
  try {
    await fx.view.open();
    fx.els["transcripts-list"].children[0].children[0].listeners.click[0]();
    for (let i = 0; i < 10; i += 1) await Promise.resolve();
    await fx.tick();
    await fx.tick();
    assert.equal(fx.calls.filter((path) => path.includes("/t1")).length, 2, "the 404 was retried");
    assert.equal(fx.interval().stopped, true);
    assert.equal(fx.statuses.filter((text) => /not a transcript/.test(text)).length, 1);
  } finally { fx.restore(); }
});
