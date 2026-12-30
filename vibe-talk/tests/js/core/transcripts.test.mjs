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
function transcriptFixture(dayAnswers, indexAnswers = null) {
  const element = () => {
    const el = {
      children: [], listeners: {}, dataset: {}, attributes: {}, hidden: false, disabled: false,
      className: "", value: "", scrollTop: 0, scrollHeight: 1000, clientHeight: 500,
      style: { setProperty() {} },
      classList: { add(name) {
        if (!el.className.split(/\s+/).includes(name)) el.className = `${el.className} ${name}`.trim();
      } },
      append(...kids) { for (const kid of kids) kid.parentNode = el; el.children.push(...kids); },
      replaceChildren(...kids) {
        for (const kid of kids) kid.parentNode = el;
        el.children = [...kids];
      },
      addEventListener(type, run) { (el.listeners[type] ||= []).push(run); },
      setAttribute(name, value) { el.attributes[name] = String(value); },
      getAttribute(name) { return name in el.attributes ? el.attributes[name] : null; },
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
  const intervals = [];
  let interval = null;
  let levels = 0;
  const savedDocument = globalThis.document;
  const savedCss = globalThis.CSS;
  globalThis.document = {
    createElement: () => element(),
    createTextNode: (text) => ({ children: [], dataset: {}, textContent: String(text) }),
  };
  globalThis.CSS = { escape: (value) => String(value) };
  const view = VIEW.createTranscriptsView({
    el: (id) => els[id],
    api: (path) => {
      calls.push(path);
      if (path === "/api/v1/transcripts") {
        // Scripted where a test needs the index held on the wire (`#3469`
        // fold); the day tests just want their one row.
        if (!indexAnswers) return Promise.resolve({ transcripts: [rows[1]] });
        const answer = indexAnswers.length > 1 ? indexAnswers.shift() : indexAnswers[0];
        return typeof answer === "function" ? answer(path) : Promise.resolve(answer);
      }
      const answer = dayAnswers.length > 1 ? dayAnswers.shift() : dayAnswers[0];
      return typeof answer === "function" ? answer(path) : Promise.resolve(answer);
    },
    setStatus: (text) => statuses.push(text),
    every: (ms, run) => {
      interval = { ms, run, stopped: false };
      intervals.push(interval);
      const own = interval;
      return () => { own.stopped = true; };
    },
    onLevelChange: () => { levels += 1; },
  });
  return {
    view, els, calls, statuses, intervals,
    levels: () => levels,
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

// `#3469 system-messages-page` review: a day read under one flag. The answers
// below are settled by hand, so each test can stand in the interval a slow
// re-read leaves open — that's where the old day used to keep accepting work.
const deferredAnswer = () => {
  let resolve, reject;
  const promise = new Promise((res, rej) => { resolve = res; reject = rej; });
  return { promise, resolve, reject, answer: () => promise };
};
const settleView = async () => { for (let i = 0; i < 20; i += 1) await Promise.resolve(); };
const shownChunks = (fx) =>
  fx.els["transcripts-log"].children.map((kid) => kid.dataset.transcriptMessage);
async function openListedDay(fx) {
  await fx.view.open();
  fx.els["transcripts-list"].children[0].children[0].listeners.click[0]();
  await settleView();
}

test("#3469 review: rereading a day clears it at once, so nothing old can merge around the replacement", async () => {
  const older = deferredAnswer();
  const reread = deferredAnswer();
  const spare = { messages: [dayChunk("spare", 9)], has_more: false, next_before: null };
  const fx = transcriptFixture([
    { messages: [dayChunk("hidden-ref", 3), dayChunk("m4", 4)],
      has_more: true, next_before: "cur-old" },
    older.answer,
    reread.answer,
    { messages: [dayChunk("m1", 1)], has_more: false, next_before: null },
    spare,
  ]);
  try {
    await openListedDay(fx);
    assert.deepEqual(shownChunks(fx), ["hidden-ref", "m4"]);
    // A step back is already on the wire under the old cursor when the
    // toggle moves. The central client may re-issue that request under
    // the new flag, but its `before` still describes the old day.
    const stepping = fx.view.loadOlder();
    assert.ok(fx.calls.at(-1).includes("before=cur-old"));
    assert.equal(fx.els["transcripts-older"].disabled, true);
    const levels = fx.levels();
    const follow = fx.interval();

    fx.view.rereadDay();

    // Synchronously, before the replacement can possibly answer: no
    // chunks, no way back, and no timer. The day itself stays open
    // under its title, because Back hasn't gained a level.
    assert.deepEqual(shownChunks(fx), [],
      "what the reader just hid stayed up for the length of the re-read");
    assert.equal(fx.els["transcripts-older"].hidden, true, "the old cursor survived the clear");
    assert.equal(follow.stopped, true, "the old follow timer survived the clear");
    assert.equal(fx.intervals.length, 1, "a timer was started over the empty day");
    assert.deepEqual([fx.view.dayOpen(), fx.els["transcripts-day"].hidden,
      fx.els["transcripts-list"].hidden, fx.els["transcripts-title"].textContent],
      [true, false, true, "coordx · 2026-11-15"]);
    assert.equal(fx.levels(), levels, "clearing the day invented a history level");
    assert.ok(fx.calls.at(-1).includes("/t1?limit=50") && !fx.calls.at(-1).includes("before="),
      `the replacement didn't read the day whole: ${fx.calls}`);
    // Neither a scroll up nor the stopped interval finds anything to do.
    const calls = fx.calls.length;
    await fx.view.loadOlder();
    await fx.tick();
    assert.equal(fx.calls.length, calls, "the cleared day still sent a read of its own");

    // The overtaken window lands next. Merging never deletes, so letting
    // it in would rebuild hidden references around whatever follows.
    older.resolve({ messages: [dayChunk("ancient", 1), dayChunk("hidden-ref", 3)],
      has_more: true, next_before: "cur-ancient" });
    await stepping;
    await settleView();
    assert.deepEqual(shownChunks(fx), [], "an overtaken window merged into the cleared day");
    assert.equal(fx.els["transcripts-older"].hidden, true,
      "an overtaken window put its cursor back");

    reread.resolve({ messages: [dayChunk("m4", 4)], has_more: true, next_before: "cur-new" });
    await settleView();
    assert.deepEqual(shownChunks(fx), ["m4"]);
    assert.equal(fx.intervals.length, 2, "the landed day didn't start its own follow timer");
    assert.equal(fx.interval().stopped, false);
    // The step back takes the replacement's cursor, never the old one
    // or the ancient one the overtaken window offered.
    await fx.view.loadOlder();
    assert.ok(fx.calls.at(-1).includes("before=cur-new"), `the cursor wasn't the new day's: ${fx.calls}`);
    assert.deepEqual(shownChunks(fx), ["m1", "m4"]);
  } finally { fx.restore(); }
});

test("#3469 review: a failed reread leaves an empty open day, says so, and starts no timer", async () => {
  const reread = deferredAnswer();
  const fx = transcriptFixture([
    { messages: [dayChunk("hidden-ref", 3), dayChunk("m4", 4)],
      has_more: true, next_before: "cur-old" },
    reread.answer,
    { messages: [dayChunk("m4", 4)], has_more: false, next_before: null },
    { messages: [dayChunk("spare", 9)], has_more: false, next_before: null },
  ]);
  try {
    await openListedDay(fx);
    fx.view.rereadDay();
    assert.deepEqual(shownChunks(fx), []);
    reread.reject(new Error("the server is slow"));
    await settleView();
    // The status is also what proves one generation ran through the
    // clear and the open: had `openDay` bumped it again, this failure
    // would have looked stale to the caller's own catch and said nothing.
    assert.deepEqual(fx.statuses, ["That transcript couldn't be read again."]);
    assert.deepEqual(shownChunks(fx), [],
      "a failure brought the hidden day back to merge around");
    assert.deepEqual([fx.view.dayOpen(), fx.els["transcripts-day"].hidden,
      fx.els["transcripts-older"].hidden, fx.els["transcripts-title"].textContent],
      [true, false, true, "coordx · 2026-11-15"]);
    // Follow merges without adopting a cursor, so no timer may restart
    // here; one would rebuild a day with no way back.
    assert.equal(fx.intervals.length, 1);
    assert.equal(fx.interval().stopped, true);
    const calls = fx.calls.length;
    await fx.tick();
    await fx.view.loadOlder();
    assert.equal(fx.calls.length, calls, "the failed day kept reading on its own");

    // Another toggle is one of the two ways out, and it still works.
    fx.view.rereadDay();
    await settleView();
    assert.deepEqual(shownChunks(fx), ["m4"]);
    assert.equal(fx.intervals.length, 2);
    assert.equal(fx.interval().stopped, false);
  } finally { fx.restore(); }
});

test("#3469 review: only a window's own generation unlocks the step back", async () => {
  const overtaken = deferredAnswer();
  const current = deferredAnswer();
  const fx = transcriptFixture([
    { messages: [dayChunk("m4", 4)], has_more: true, next_before: "cur-old" },
    overtaken.answer,
    { messages: [dayChunk("m4", 4)], has_more: true, next_before: "cur-new" },
    current.answer,
    { messages: [dayChunk("spare", 9)], has_more: false, next_before: null },
  ]);
  try {
    await openListedDay(fx);
    const oldStep = fx.view.loadOlder();
    // The replacement lands while the overtaken window is still out, and
    // the reader steps back in the new generation at once. This ordering
    // is the whole test: the flag has to be held by somebody else before
    // the overtaken window's `finally` runs, or clearing it proves nothing.
    fx.view.rereadDay();
    await settleView();
    const newStep = fx.view.loadOlder();
    assert.ok(fx.calls.at(-1).includes("before=cur-new"));
    assert.equal(fx.els["transcripts-older"].disabled, true);

    overtaken.resolve({ messages: [dayChunk("ancient", 1)],
      has_more: true, next_before: "cur-ancient" });
    await oldStep;
    await settleView();
    assert.deepEqual(shownChunks(fx), ["m4"], "the overtaken window merged after all");
    assert.equal(fx.els["transcripts-older"].disabled, true,
      "an overtaken window unlocked its replacement's step back");
    assert.equal(fx.els["transcripts-older"].textContent, "Loading earlier chunks…");
    const calls = fx.calls.length;
    await fx.view.loadOlder();
    assert.equal(fx.calls.length, calls,
      "a second walk went out beside the one already on the wire");

    // Its own generation settling is what unlocks it.
    current.resolve({ messages: [dayChunk("m2", 2)], has_more: true, next_before: "cur-2" });
    await newStep;
    assert.deepEqual(shownChunks(fx), ["m2", "m4"]);
    assert.equal(fx.els["transcripts-older"].disabled, false);
    assert.equal(fx.els["transcripts-older"].textContent, "Earlier chunks");
  } finally { fx.restore(); }
});

test("#3469 review: leaving the view unlocks a kept day, and a toggle behind it lets the day go", async () => {
  const inFlight = deferredAnswer();
  const fx = transcriptFixture([
    { messages: [dayChunk("m4", 4)], has_more: true, next_before: "cur-1" },
    inFlight.answer,
    { messages: [dayChunk("m2", 2)], has_more: false, next_before: null },
    { messages: [dayChunk("spare", 9)], has_more: false, next_before: null },
  ]);
  try {
    // No day open: the index isn't flagged, so a toggle reads nothing.
    await fx.view.open();
    fx.view.rereadDay();
    await settleView();
    assert.deepEqual(fx.calls, ["/api/v1/transcripts"]);
    assert.equal(fx.els["transcripts-list"].children.length, 1);
    fx.els["transcripts-list"].children[0].children[0].listeners.click[0]();
    await settleView();
    const stepping = fx.view.loadOlder();
    fx.view.close();
    // The window belongs to the generation that just ended, so it won't
    // unlock the step itself; closing has to, or the kept day comes back
    // with its Earlier button dead until that window happens to land.
    await fx.view.open();
    assert.equal(fx.els["transcripts-older"].disabled, false);
    await fx.view.loadOlder();
    assert.ok(fx.calls.at(-1).includes("before=cur-1"));
    assert.deepEqual(shownChunks(fx), ["m2", "m4"]);
    inFlight.resolve({ messages: [dayChunk("ancient", 1)],
      has_more: true, next_before: "cur-ancient" });
    await stepping;
    assert.deepEqual(shownChunks(fx), ["m2", "m4"]);

    // Left behind when the toggle moves, the day isn't read again for
    // nobody. It's let go, so coming back meets the index.
    fx.view.close();
    const calls = fx.calls.length;
    fx.view.rereadDay();
    await settleView();
    assert.equal(fx.calls.length, calls, "an inactive day was read again");
    assert.equal(fx.view.dayOpen(), false);
    await fx.view.open();
    assert.deepEqual([fx.els["transcripts-day"].hidden, fx.els["transcripts-list"].hidden,
      shownChunks(fx)], [true, false, []],
      "the view came back on a day it had let go, with the index hidden");
    assert.equal(fx.els["transcripts-list"].children.length, 1);
  } finally { fx.restore(); }
});

test("#3469 review: a system reference in a day wears the word, and its sent card closes rather than dismisses", async () => {
  const stamp = { kind: "glossary_definitions", source: "title" };
  const fx = transcriptFixture([{
    messages: [
      // An ordinary chunk: the chip stands in the frame and says nothing.
      dayChunk("plain", 1),
      // Infrastructure standing in the day itself, stamped on the message.
      { ...dayChunk("sys", 2), system: stamp },
      // The shown reference that brought it here unmarked: a sent entry
      // whose own copy lost the stamp, leaving only its thread's.
      { ...dayChunk("ref", 3), content: "the weekly definitions", author: "coordx",
        sent_vestigial: true, thread: { id: "st", hue: 200, system: stamp } },
      { ...dayChunk("own", 4), content: "an ordinary send", author: "coordx",
        sent_vestigial: true, thread: { id: "pt", hue: 20 } },
    ],
    has_more: false, next_before: null,
  }, { messages: [], has_more: false, next_before: null }]);
  const find = (node, name) => {
    if (String(node.className || "").split(/\s+/).includes(name)) return node;
    for (const kid of node.children || []) { const found = find(kid, name); if (found) return found; }
    return null;
  };
  const all = (node, name, found = []) => {
    if (String(node.className || "").split(/\s+/).includes(name)) found.push(node);
    for (const kid of node.children || []) all(kid, name, found);
    return found;
  };
  const row = (id) => fx.els["transcripts-log"].children
    .find((kid) => kid.dataset.transcriptMessage === id);
  const mark = (id) => {
    const chip = find(row(id), "system-chip");
    assert.ok(chip, `${id} has no system chip in its frame`);
    return [row(id).getAttribute("data-system"), chip.hidden, chip.textContent,
      chip.getAttribute("title")];
  };
  try {
    await openListedDay(fx);
    const said = "This server's own infrastructure (glossary_definitions). It carries no read state.";
    assert.deepEqual(mark("plain"), ["false", true, "", ""]);
    assert.deepEqual(mark("own"), ["false", true, "", ""]);
    assert.deepEqual(mark("sys"), ["true", false, "System", said],
      "infrastructure stood in the day unmarked in words");
    assert.deepEqual(mark("ref"), ["true", false, "System", said],
      "the reference that reached this view wasn't marked from its thread's stamp");
    // The vestigial quietness stays, since that's where the entry stands
    // rather than a read state it hasn't got.
    assert.ok(row("ref").className.includes("transcript-sent"));

    // Opened out, the card keeps Thread and Reply — replying is how the
    // owner surfaces the thing — while the fold says Close. It never
    // dismissed anything, and infrastructure shouldn't meet a read-state
    // word in the one place it stands.
    row("ref").listeners.click[0]();
    assert.deepEqual(mark("ref"), ["true", false, "System", said],
      "opening the card dropped its mark");
    const buttons = all(row("ref"), "transcript-sent-actions")[0].children
      .map((kid) => kid.textContent);
    assert.deepEqual(buttons, ["Thread", "Reply", "Close"]);
    assert.ok(row("ref").className.includes("discord-message"));
    assert.ok(row("ref").textContent.includes("the weekly definitions"));

    // Every sent card, not only a system one: one word for one act.
    row("own").listeners.click[0]();
    assert.deepEqual(all(row("own"), "transcript-sent-actions")[0].children
      .map((kid) => kid.textContent), ["Thread", "Reply", "Close"]);
    assert.deepEqual(mark("own"), ["false", true, "", ""]);
  } finally { fx.restore(); }
});

test("#3469 review: a pending poll the toggle overtook doesn't unlock the replacement day's poll", async () => {
  // The step back beside it already worked this way. `pendingReading` was
  // cleared before the generation was asked, on both the answer and the
  // failure, so a poll settling late let the next tick put a second poll out
  // beside the one the replacement day was already waiting on.
  const oldPoll = deferredAnswer();
  const newPoll = deferredAnswer();
  const spare = { messages: [dayChunk("spare", 9)], has_more: false, next_before: null };
  const fx = transcriptFixture([pendingDay, oldPoll.answer, pendingDay, newPoll.answer, spare]);
  try {
    await openListedDay(fx);
    await fx.tick();
    const dayCalls = () => fx.calls.filter((path) => path.includes("/t1")).length;
    assert.equal(dayCalls(), 2, "fixture: the pending poll isn't on the wire");
    fx.view.rereadDay();
    await settleView();
    assert.equal(dayCalls(), 3, "fixture: the replacement day wasn't read");
    await fx.tick();
    assert.equal(dayCalls(), 4, "fixture: the replacement poll isn't on the wire");
    oldPoll.resolve(pendingDay);
    await settleView();
    await fx.tick();
    assert.equal(dayCalls(), 4,
      "a poll the toggle overtook unlocked its replacement, and a tick started another");
    newPoll.resolve({ messages: [dayChunk("m1", 1)], has_more: false, next_before: null });
    await settleView();
    assert.deepEqual(shownChunks(fx), ["m1"], "the replacement poll's day never landed");
  } finally { fx.restore(); }
});

test("#3469 fold: a toggle during the first index read keeps the index it promises to keep", async () => {
  // The regression the day's guard brought with it. `rereadDay` bumps the
  // day's generation before it asks whether a day is open, and it has to:
  // a day read can be on the wire with `openRow` still null. The index
  // borrowed that generation, so this exact ordering discarded an index
  // the toggle doesn't flag, and nothing re-asked.
  const index = deferredAnswer();
  const fx = transcriptFixture(
    [{ messages: [dayChunk("m1", 1)], has_more: false, next_before: null }],
    [index.answer],
  );
  try {
    const opening = fx.view.open();
    assert.deepEqual(fx.calls, ["/api/v1/transcripts"], "fixture: the index isn't on the wire");
    fx.view.rereadDay();
    index.resolve({ transcripts: [rows[1]] });
    await opening;
    assert.equal(fx.els["transcripts-list"].children.length, 1,
      "a toggle discarded the index, and the reader got an empty one");
    assert.equal(fx.els["transcripts-list"].textContent.includes("coordx"), true);
    assert.deepEqual(fx.calls, ["/api/v1/transcripts"],
      "the toggle read something of its own, or the index had to be asked twice");
    // Loaded, too, rather than merely drawn: leaving and coming back asks
    // nothing, and the day still opens from the kept row.
    fx.view.close();
    await fx.view.open();
    assert.deepEqual(fx.calls, ["/api/v1/transcripts"]);
    fx.els["transcripts-list"].children[0].children[0].listeners.click[0]();
    await settleView();
    assert.deepEqual(shownChunks(fx), ["m1"]);
  } finally { fx.restore(); }
});

test("#3469 fold: an index landing after the reader left is kept without drawing over what's up", async () => {
  const index = deferredAnswer();
  const fx = transcriptFixture(
    [{ messages: [dayChunk("m1", 1)], has_more: false, next_before: null }],
    [index.answer],
  );
  try {
    const opening = fx.view.open();
    fx.view.close();
    index.resolve({ transcripts: [rows[1]] });
    await opening;
    await settleView();
    // Nothing drawn for a view nobody stands in, and no day carried in
    // behind it either.
    assert.equal(fx.els["transcripts-list"].children.length, 0,
      "the index drew itself over whatever the reader left for");
    assert.deepEqual(shownChunks(fx), []);
    assert.equal(fx.intervals.length, 0, "a follow timer started for a day nobody opened");
    // Kept, though: the next visit draws it and asks nothing.
    await fx.view.open();
    assert.equal(fx.els["transcripts-list"].children.length, 1,
      "the kept index didn't draw on the next visit");
    assert.deepEqual(fx.calls, ["/api/v1/transcripts"],
      "coming back re-read an index the page already held");
  } finally { fx.restore(); }
});

test("#3469 fold: forgetting transcripts takes the index, the day and the timer, and a late index marks nothing loaded", async () => {
  const fx = transcriptFixture(
    [{ messages: [dayChunk("m4", 4)], has_more: true, next_before: "cur-1" },
      { messages: [dayChunk("spare", 9)], has_more: false, next_before: null }],
    [{ transcripts: [rows[1]] }, { transcripts: [rows[2]] }],
  );
  try {
    await openListedDay(fx);
    assert.deepEqual(shownChunks(fx), ["m4"]);
    assert.equal(fx.interval().stopped, false, "fixture: no follow timer stands to stop");

    fx.view.forget();

    assert.equal(fx.interval().stopped, true, "the follow timer survived the forget");
    assert.equal(fx.view.dayOpen(), false);
    assert.deepEqual([fx.els["transcripts-list"].children.length, shownChunks(fx),
      fx.els["transcripts-title"].textContent, fx.els["transcripts-day"].hidden,
      fx.els["transcripts-list"].hidden], [0, [], "", true, false],
      "the index or the day stood in the DOM after the forget");
    const calls = fx.calls.length;
    await fx.tick();
    await fx.view.loadOlder();
    assert.equal(fx.calls.length, calls, "the forgotten view kept reading on its own");
    // `loaded` went with the rows, so standing in the view reads the new
    // credential's index rather than drawing an empty one it believes in.
    await fx.view.open();
    assert.equal(fx.calls.filter((path) => path === "/api/v1/transcripts").length, 2);
    assert.equal(fx.els["transcripts-list"].textContent.includes("lane-a"), true,
      "the old index came back instead of the new answer");
  } finally { fx.restore(); }

  // An index on the wire across the forget is the other half, and it's what
  // the index's own generation is for besides the toggle.
  const late = deferredAnswer();
  const second = transcriptFixture(
    [{ messages: [], has_more: false, next_before: null }],
    [late.answer, { transcripts: [rows[2]] }],
  );
  try {
    const opening = second.view.open();
    second.view.forget();
    late.resolve({ transcripts: [rows[1]] });
    await opening;
    await settleView();
    assert.equal(second.els["transcripts-list"].children.length, 0,
      "an index read with the old credential landed over the clear");
    await second.view.open();
    assert.equal(second.calls.filter((path) => path === "/api/v1/transcripts").length, 2,
      "the late index marked itself loaded, so nothing read the new one");
    assert.equal(second.els["transcripts-list"].textContent.includes("lane-a"), true);
  } finally { second.restore(); }
});
