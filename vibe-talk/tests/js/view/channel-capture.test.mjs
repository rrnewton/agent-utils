// Tests for `#3469 system-messages-page`, fourth round: a call that doesn't
// look like a request can still take a credential capture, and asking a
// capture is what notices another tab's swap. Each owner here is held
// directly, with a credential double that behaves as the session does —
// capturing or asking notices a swap and runs the forget nested inside
// the act, and a capture taken before the swap never stands again.

import { test } from "node:test";
import assert from "node:assert/strict";

import { moduleForTests } from "../../../web/build.mjs";

const CHANNEL_VIEW = await moduleForTests("src/view/channel/index.ts");

function credential(forget = () => {}) {
  let token = "old";
  let seen = "old";
  const notice = () => {
    if (token === seen) return false;
    seen = token;
    forget();
    return true;
  };
  return {
    swap: () => { token = "new"; },
    capture() {
      if (notice()) return () => false;
      const held = seen;
      return () => { notice(); return held === seen && token === held; };
    },
  };
}

const flush = () => new Promise((done) => setTimeout(done, 0));

function element() {
  const el = {
    children: [], style: { setProperty() {}, removeProperty() {} }, dataset: {}, classList: { add() {}, remove() {}, toggle() {}, contains: () => false }, hidden: false, disabled: false, value: "", title: "",
    className: "", textContent: "", scrollTop: 0, scrollHeight: 0, clientHeight: 0,
    offsetHeight: 0, offsetWidth: 0, listeners: {},
    attrs: new Map(),
    append(...kids) { this.children.push(...kids); },
    replaceChildren(...kids) { this.children = kids; },
    setAttribute(name, value) { this.attrs.set(name, String(value)); },
    getAttribute(name) { return this.attrs.get(name) ?? null; },
    hasAttribute(name) { return this.attrs.has(name); },
    removeAttribute(name) { this.attrs.delete(name); },
    addEventListener(name, fn) { (this.listeners[name] ??= []).push(fn); },
    getBoundingClientRect: () => ({ left: 0, top: 0, bottom: 0, right: 0, height: 0, width: 0 }),
    querySelectorAll: () => [], querySelector: () => null, focus() {},
  };
  return el;
}

function directoryHarness() {
  const fetches = [];
  const folded = [];
  const saves = [];
  const pinReads = [];
  let owner = null;
  const cred = credential(() => owner.forgetReadState());
  const select = element();
  const known = {
    selectedChannelId: () => "c1",
    threading: () => true,
    currentCanon: () => ({ scope: null, channel: "c1", views: new Map(), messages: [], threads: [] }),
    threadsViewKey: () => "threads",
    currentComplete: () => true,
    reconcileMs: () => 60000,
    pageLimit: 50,
    fetchTimeline: (path) => new Promise((resolve, reject) => fetches.push({ path, resolve, reject })),
    foldTimelinePage: (payload) => folded.push(payload),
    foldTimelineDelta: () => true,
    refreshFailed: () => false,
    isCursorRefusal: () => false,
    clock: { setTimeout: () => 1, clearTimeout: () => {} },
    guardQuietly: (run) => run,
    byId: (id) => (id === "thread-select" ? select : element()),
    leftById: () => element(),
    selection: () => ({ view: "main", threadId: null }),
    pendingThreadTimes: () => new Map(),
    captureCredential: () => cred.capture(),
    saveChannelScope: () => saves.push("save"),
    // The central client, as far as this read can tell: it captures
    // synchronously, so a swap nothing noticed yet runs the whole
    // forget nested inside whoever started the read.
    readThreadPins: (channel) => {
      pinReads.push(channel);
      const stands = cred.capture();
      return stands() ? Promise.resolve({ records: [] }) : Promise.reject(new Error("stale"));
    },
  };
  const deps = new Proxy(known, {
    get: (target, name) => (name in target ? target[name] : () => undefined),
  });
  owner = CHANNEL_VIEW.createThreadList(deps);
  return { owner, cred, fetches, folded, saves, pinReads, select };
}

async function primeDirectory(harness) {
  const savedDocument = globalThis.document;
  const savedWindow = globalThis.window;
  globalThis.document = {
    createElement: () => element(), createElementNS: () => element(),
    documentElement: { ...element(), clientHeight: 800, clientWidth: 1200 },
    querySelector: () => null, addEventListener() {},
  };
  globalThis.window = { scrollY: 0, scrollX: 0, addEventListener() {} };
  try {
    harness.owner.renderThreadSelect();
    for (const fn of harness.select.listeners.pointerdown ?? []) fn({ preventDefault() {} });
    await flush();
  } finally {
    if (savedDocument === undefined) delete globalThis.document; else globalThis.document = savedDocument;
    if (savedWindow === undefined) delete globalThis.window; else globalThis.window = savedWindow;
  }
  assert.equal(harness.pinReads.length, 1, "fixture: opening the picker didn't read the pin records");
  const first = harness.owner.refreshThreadDirectory();
  harness.fetches[0].resolve({
    threads: [{ id: "t1" }], messages: [], has_more: false, next_before: null,
    thread_pins_revision: 1,
  });
  assert.notEqual(await first, false, "fixture: the first directory read didn't stand");
  harness.folded.length = 0;
  harness.saves.length = 0;
  harness.owner.forgetDirectoryRead("c1");
}

test("`#3469`: a directory landing whose pin read forgets nested in it folds and saves nothing", async () => {
  const harness = directoryHarness();
  await primeDirectory(harness);
  const reading = harness.owner.refreshThreadDirectory();
  // Another tab writes in the landing's own synchronous stretch, after
  // the client's last check and before the moved revision ensures the
  // pins. The getter is that write: nothing outside the stretch can
  // land between the two, which is exactly why the landing has to ask
  // its own capture again behind the ensure.
  const payload = { threads: [{ id: "old" }], messages: [], has_more: false, next_before: null };
  Object.defineProperty(payload, "thread_pins_revision", {
    get: () => { harness.cred.swap(); return 2; },
  });
  harness.fetches[1].resolve(payload);
  const stood = await reading;
  assert.deepStrictEqual(harness.folded, [], "the old list folded into the store the forget opened");
  assert.equal(stood, false, "the directory answered as though its credential stood");
  assert.deepStrictEqual(harness.saves, [], "the old list was saved into the replacement's envelope");
  assert.equal(harness.owner.threadListLandedAt("c1"), undefined,
    "the forgotten list stamped itself landed, so recovery's read would wait out its minute");
});

test("`#3469`: an unnoticed swap can't fold or save the directory, revision moved or not", async () => {
  const harness = directoryHarness();
  await primeDirectory(harness);
  const reading = harness.owner.refreshThreadDirectory();
  harness.fetches[1].resolve({
    threads: [{ id: "old" }], messages: [], has_more: false, next_before: null,
    thread_pins_revision: 1,
  });
  // Behind the client's last stands check, before this landing runs:
  // the generation never moved, because nothing has captured yet.
  harness.cred.swap();
  const stood = await reading;
  assert.deepStrictEqual(harness.folded, [], "an unnoticed swap folded the old list under the replacement");
  assert.equal(stood, false);
  assert.deepStrictEqual(harness.saves, [], "an unnoticed swap saved the old list under the replacement");
});

test("`#3469`: the bookmark and the labels sit behind the pins noting", () => {
  const make = (act) => {
    const calls = [];
    let cred;
    cred = credential(() => calls.push("forget"));
    const fresh = CHANNEL_VIEW.createFreshRead({
      timelineReader: { freshDecision: () => ({ freshAt: 1, failed: false, freshness: "fresh" }) },
      standInRetries: { noteRead: () => false },
      ownPosts: { sentFromHere: () => false, load: () => {}, stands: () => false },
      loadState: () => ({ freshAt: 0 }),
      channelPoll: () => ({ armed: () => false, dueAt: () => 0 }),
      scheduleDiscordPoll: () => calls.push("poll"),
      setChannelFreshness: () => {},
      notePinsRevision: () => { calls.push("pins"); act("pins", cred); },
      noteBookmark: () => { calls.push("bookmark"); act("bookmark", cred); },
      noteLabels: () => calls.push("labels"),
      captureCredential: () => cred.capture(),
      providerOfChannel: () => null,
      providerFacts: { threading: () => true },
      selectedChannelId: () => "c1",
    });
    return { fresh, calls, cred };
  };

  // Noting a moved revision starts the pins load, whose capture can
  // forget nested here. The bookmark used to land in the emptied store.
  const pins = make((where, cred) => { if (where === "pins") { cred.swap(); cred.capture(); } });
  const pinsStood = pins.fresh.noteFreshRead({ pins_revision: 2 });
  assert.deepStrictEqual(pins.calls, ["pins", "forget"],
    "the bookmark or the labels were noted behind the forget the pins ran");
  assert.equal(pinsStood, false);

  // The labels taking the same check, rather than riding the bookmark's:
  // a swap during the bookmark's own noting stops them too.
  const labels = make((where, cred) => { if (where === "bookmark") cred.swap(); });
  const labelsStood = labels.fresh.noteFreshRead({ pins_revision: 2 });
  assert.deepStrictEqual(labels.calls, ["pins", "bookmark", "forget"],
    "the labels were noted for a read whose credential had gone");
  assert.equal(labelsStood, false);

  const whole = make(() => {});
  assert.equal(whole.fresh.noteFreshRead({ pins_revision: 2 }), true);
  assert.deepStrictEqual(whole.calls, ["pins", "bookmark", "labels"],
    "a standing read didn't note the whole of what it said");
});

test("`#3469`: the side column answers for its credential, and the poll doesn't re-arm behind it", async () => {
  const side = (options) => {
    const cred = credential();
    const known = {
      sideColumnUp: () => true,
      sideMode: () => options.mode,
      inSideColumn: (act) => act(),
      captureCredential: () => cred.capture(),
      loadSideDiscord: async () => options.read,
      refreshThreadDirectory: async () => options.read,
      channelContextKey: () => "ctx",
      activeColumn: () => "side",
      forwardCursor: () => null,
    };
    const owner = CHANNEL_VIEW.createSideThreadActs(new Proxy(known, {
      get: (target, name) => (name in target ? target[name] : () => undefined),
    }));
    return { owner, cred };
  };
  // `loadDiscord`'s boolean, no longer thrown away, in both modes.
  assert.equal(await side({ mode: "thread", read: false }).owner.readSideColumn("poll", null), false);
  assert.equal(await side({ mode: "cards", read: false }).owner.readSideColumn("poll", null), false);
  assert.equal(await side({ mode: "thread", read: true }).owner.readSideColumn("poll", null), true);
  // A thread already answered since reads nothing, so no boolean covers
  // it: the column's own capture is what notices the swap.
  const answered = side({ mode: "thread", read: true });
  answered.owner.columnReadsSent.set("side", { context: "ctx", read: 9, full: true });
  answered.cred.swap();
  assert.equal(await answered.owner.readSideColumn("poll", 5), false,
    "a side column that read nothing answered as though its credential stood");

  const poll = async (sideAnswer, swapDuring = false) => {
    const cred = credential();
    const scheduled = [];
    const known = {
      channelPoll: { schedule: (ms) => scheduled.push(ms), stop() {}, pause() {}, resume() {}, armed: () => false, dueAt: () => 0 },
      channelReads: { queue() {}, release: () => null, busy: () => false },
      hiddenStream: { hide() {}, show() {}, noteArrivals() {}, takeArrivals: () => ({ mutation: false, arrived: false }) },
      columns: { main: "main", side: "side" },
      columnWork: { active: () => "main" },
      inColumn: (_column, act) => act(),
      configApplied: () => true,
      replayStarted: () => 1,
      loadDiscord: async () => true,
      readSideColumn: async () => { if (swapDuring) cred.swap(); return sideAnswer; },
      captureCredential: () => cred.capture(),
      screensView: () => "discord",
      discordPollMs: 30000,
      refreshQuietly: (run) => run,
      liveFollow: { generation: () => 0, channel: () => null },
      providerFacts: { threading: () => true },
    };
    const owner = CHANNEL_VIEW.createChannelRefresh(new Proxy(known, {
      get: (target, name) => (name in target ? target[name] : () => undefined),
    }));
    owner.pollDiscord();
    await flush();
    return scheduled;
  };
  assert.deepStrictEqual(await poll(false), [],
    "the poll re-armed the timer a forget in the side read had stopped");
  assert.deepStrictEqual(await poll(true, true), [],
    "a swap in the gap behind the side read still re-armed the poll");
  assert.deepStrictEqual(await poll(true), [30000], "an ordinary poll didn't arm the next one");
});
