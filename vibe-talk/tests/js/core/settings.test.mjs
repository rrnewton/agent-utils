// Tests for web/src/core/settings/ on its own: the module built as the page build builds it and
// held directly, with no page around it (`#624 voice-page-modularity`). The page's behaviour over
// the same module is tested in ../voice_page.test.mjs.

import { test } from "node:test";
import assert from "node:assert/strict";

import { moduleForTests } from "../../../web/build.mjs";

/** The device's settings and, on its own handle, its token (web/src/core/settings). */
const SETTINGS = await moduleForTests("src/core/settings/index.ts");

test("`#624 voice-page-modularity`: the token is kept, read and forgotten on its own handle, and a refusing device says so the way the page relies on", () => {
  const kept = new Map();
  const storage = { getItem: (key) => kept.get(key) ?? null, setItem: (key, value) => kept.set(key, value), removeItem: (key) => kept.delete(key) };
  const credentials = SETTINGS.createCredentials(storage);
  assert.equal(credentials.token(), "", "no token reads as none");
  assert.equal(credentials.signedOutByRename(), false);
  kept.set("gent-talk.token", "old-token-aaaaaaaaaaaa");
  assert.equal(credentials.signedOutByRename(), true, "a token under the old name is a sign-out by the rename");
  credentials.keep("write-token-aaaaaaaaaaaaaaaa");
  assert.deepStrictEqual([credentials.token(), kept.get("vibe-talk.token"), credentials.signedOutByRename()],
    ["write-token-aaaaaaaaaaaaaaaa", "write-token-aaaaaaaaaaaaaaaa", false]);
  credentials.forget();
  assert.deepStrictEqual([credentials.token(), kept.has("vibe-talk.token")], ["", false]);
  // Storage turned off: reading the token throws, as the page's callers expect; the sign-in path's
  // question does not.
  const refused = () => { throw new Error("SecurityError"); };
  const off = SETTINGS.createCredentials({ getItem: refused, setItem: refused, removeItem: refused });
  assert.throws(() => off.token(), /SecurityError/);
  assert.throws(() => off.keep("x"), /SecurityError/);
  assert.equal(off.signedOutByRename(), false);
});

test("`#624 voice-page-modularity`: the settings sync runs on its own ports: the first read, the seed, a local change pushed, a refusal kept local", async () => {
  const KEY = "vibe-talk.voice.read-mode";
  const kept = new Map([[KEY, "hide"], ["vibe-talk.voice.combine", "1"]]);
  const storage = { getItem: (k) => kept.get(k) ?? null, setItem: (k, v) => kept.set(k, v), removeItem: (k) => kept.delete(k) };
  const asked = [];
  const timers = [];
  let held = [{ key: KEY, value: "show", updated_ms: 7 }];
  let refuse = null;
  const applied = [];
  const statuses = [];
  const sync = SETTINGS.createSettingsSync({
    storage,
    clock: { setTimeout: (run, ms) => timers.push({ run, ms }), clearTimeout: () => {} },
    decoded: async (type, path, options) => {
      asked.push({ type, path, method: options?.method ?? "GET", body: options?.body });
      if (refuse) throw refuse;
      if (options?.method === "PUT") {
        for (const entry of [...options.body.seed, ...options.body.set]) held = held.filter((h) => h.key !== entry.key).concat([{ ...entry, updated_ms: 9 }]);
      }
      return { settings: held };
    },
    token: () => "tok",
    tokenScope: () => "write",
    apply: (key) => applied.push([key, kept.get(key) ?? null]),
    status: (text) => statuses.push(text),
    landed: () => {},
  });
  // Nothing goes out before the server is said to keep settings, nor before the token is proven.
  await sync.syncOnce();
  assert.equal(asked.length, 0, "asked before either");
  sync.setSupported(true);
  await sync.syncOnce();
  assert.equal(asked.length, 0, "asked with an unproven token");
  sync.forget();
  assert.equal(sync.start(), true, "the first start is the caller's to make the first pass of");
  await sync.syncOnce();
  assert.equal(asked.length, 0, "asked of a server not said to keep settings");
  sync.setSupported(true);
  await sync.syncOnce();
  // The server's held value wins over one that never moved; the one it does not hold is seeded.
  assert.deepStrictEqual(asked.map((a) => a.method), ["GET", "PUT"]);
  assert.deepStrictEqual(asked[1].body, { set: [], seed: [{ key: "vibe-talk.voice.combine", value: "1", updated_ms: 0 }] });
  assert.deepStrictEqual(applied, [[KEY, "show"]]);
  assert.deepStrictEqual(sync.agreed(KEY), { value: "show", updatedMs: 7 });
  // A change here is pushed on the next pass.
  kept.set(KEY, "hide");
  await sync.syncOnce();
  assert.deepStrictEqual(asked[2].body, { set: [{ key: KEY, value: "hide", updated_ms: 0 }], seed: [] });
  // The timer reschedules itself after each pass, on the clock port: armed once, and again only
  // once the pass it ran has ended.
  sync.keepPassing();
  assert.deepStrictEqual(timers.map((t) => t.ms), [1750]);
  timers[0].run();
  assert.equal(timers.length, 1, "the next pass was armed before this one ended");
  for (let i = 0; i < 5 && timers.length === 1; i += 1) await Promise.resolve();
  assert.deepStrictEqual(timers.map((t) => t.ms), [1750, 1750], "the timer did not re-arm after its pass");
  // A permanent refusal keeps everything local and stops asking.
  refuse = Object.assign(new Error("HTTP 404"), { status: 404 });
  kept.set(KEY, "show");
  await sync.syncOnce();
  assert.equal(statuses.at(-1), "This server does not keep settings, so yours stay on this device.");
  const before = asked.length;
  await sync.syncOnce();
  assert.equal(asked.length, before, "a server that keeps no settings was asked again");
  assert.equal(kept.get(KEY), "show", "a refusal cost this device its value");
});

test("`#3469` fold: a preference changed while the token was refused stands, and a gateway's 403 doesn't disable sync", async () => {
  const KEY = "vibe-talk.voice.read-mode";
  const kept = new Map([[KEY, "show"]]);
  const storage = { getItem: (k) => kept.get(k) ?? null, setItem: (k, v) => kept.set(k, v), removeItem: (k) => kept.delete(k) };
  const asked = [];
  let held = [{ key: KEY, value: "show", updated_ms: 7 }];
  let refuse = null;
  let token = "old-token";
  const applied = [];
  const sync = SETTINGS.createSettingsSync({
    storage,
    clock: { setTimeout: () => 1, clearTimeout: () => {} },
    decoded: async (type, path, options) => {
      asked.push({ method: options?.method ?? "GET", token, body: options?.body });
      if (refuse) throw refuse;
      if (options?.method === "PUT") {
        for (const entry of [...options.body.seed, ...options.body.set]) {
          held = held.filter((h) => h.key !== entry.key).concat([{ ...entry, updated_ms: 9 }]);
        }
      }
      return { settings: held };
    },
    token: () => token, tokenScope: () => "write",
    apply: (key) => applied.push([key, kept.get(key) ?? null]),
    status: () => {}, landed: () => {},
  });
  sync.setSupported(true);
  assert.equal(sync.start(), true);
  await sync.syncOnce();
  assert.deepStrictEqual(sync.agreed(KEY), { value: "show", updatedMs: 7 });
  // The normal replacement ordering, not a same-token re-save (`#3469` core
  // review). The credential goes, the reader moves the preference while it's
  // refused, and Save then forgets again before storing the replacement.
  // That second forget used to retake the snapshot, so the changed value
  // equalled its own line and the server's older value won.
  sync.forget();
  kept.set(KEY, "hide");
  sync.forget();
  token = "new-token";
  sync.setSupported(true);
  assert.equal(sync.start(), false, "the timer was armed a second time");
  await new Promise((resolve) => setImmediate(resolve));
  assert.equal(kept.get(KEY), "hide", "the server's older value took a change made while refused");
  assert.deepStrictEqual(applied.filter(([key]) => key === KEY), [],
    "the older value was applied over the reader's change");
  // And it travels on the next pass, as a local change on its way.
  await sync.syncOnce();
  assert.deepStrictEqual(asked.map((a) => a.body === undefined ? [a.method, a.token] : [a.method, a.token, a.body]),
    [["GET", "old-token"], ["GET", "new-token"],
      ["PUT", "new-token", { set: [{ key: KEY, value: "hide", updated_ms: 0 }], seed: [] }]],
    "the whole wire wasn't the old read, then the replacement's read and push");

  // A gateway's uncoded 403 is nobody's judgement of the token, so sync asks
  // again; this server's scoped one is permanent until a token is proved.
  kept.set(KEY, "show");
  refuse = Object.assign(new Error("HTTP 403 error: (no detail)"), { status: 403, code: "error" });
  await sync.syncOnce();
  const gateway = asked.length;
  await sync.syncOnce();
  assert.ok(asked.length > gateway, "an uncoded gateway 403 disabled settings sync");
  refuse = Object.assign(new Error("HTTP 403 test_read_route_refused: no"),
    { status: 403, code: "test_read_route_refused", refusal: "scoped" });
  await sync.syncOnce();
  const scoped = asked.length;
  await sync.syncOnce();
  assert.equal(asked.length, scoped, "a scoped refusal was asked again every pass");
});

/**
 * `#3469` core review: a settings sync whose every request is held on a wire
 * the test answers by hand. `decoded` awaits an inner promise, as the real
 * client's hops do, so releasing an answer and queueing a forget in the same
 * turn stages the probe's gap exactly: the client's last check has passed,
 * and the forget runs before the sync's continuation.
 */
function heldSettingsSync(entries = [], hooks = {}) {
  const kept = new Map(entries);
  const wire = [];
  const applied = [];
  const statuses = [];
  const landed = [];
  let token = "A";
  let scope = "write";
  // The session in miniature, where a test asks for one (`#3469`): a
  // capture that notices another tab's token runs the forget before it
  // answers, and `stands` does the same where its generation hasn't
  // moved. Opt-in, because the older tests move the token and call
  // `sync.forget()` by hand, which is the forget without the session's
  // invalidation beside it.
  let seen = "A";
  let generation = 0;
  const notice = () => {
    if (seen === token) return false;
    seen = token;
    generation += 1;
    sync.forget();
    return true;
  };
  const h = { kept, wire, applied, statuses, landed };
  const sync = SETTINGS.createSettingsSync({
    storage: { getItem: (k) => kept.get(k) ?? null, setItem: (k, v) => kept.set(k, v), removeItem: (k) => kept.delete(k) },
    clock: { setTimeout: () => 1, clearTimeout: () => {} },
    decoded: async (type, path, options) => await new Promise((resolve, reject) => {
      wire.push({ type, path, method: options?.method ?? "GET", token, body: options?.body, resolve, reject });
    }),
    token: () => token, tokenScope: () => scope,
    apply: (key) => { applied.push([key, kept.get(key) ?? null]); hooks.apply?.(key, h); },
    ...(hooks.credential ? {
      captureCredential: () => {
        if (notice() || !token) return () => false;
        const mine = { generation, token };
        return () => mine.generation === generation && !notice() && mine.token === seen;
      },
    } : {}),
    status: (text) => statuses.push(text), landed: () => landed.push("landed"),
  });
  return Object.assign(h, { sync, setToken: (next) => { token = next; }, setScope: (next) => { scope = next; },
    // Another tab's token, noticed by a capture inside the act the test
    // stages: the session moves first, then the page's forget runs.
    noticeReplacement: (next = "B") => { token = next; notice(); } });
}

/** The whole wire, token and body included: one token's share can't see an old one travelling. */
const settingsWire = (h) => h.wire.map((one) =>
  one.body === undefined ? [one.method, one.token, one.path] : [one.method, one.token, one.path, one.body]);
const flushSettings = () => new Promise((resolve) => setImmediate(resolve));

/** Prove a token, land its first read, and hand the pass back settled. */
async function landSettings(h, settings) {
  h.sync.setSupported(true);
  assert.equal(h.sync.start(), true);
  const pass = h.sync.syncOnce();
  h.wire.at(-1).resolve({ settings });
  await pass;
}

/** Forget, then prove the replacement, whose first read `start` makes itself. */
function replaceSettings(h) {
  h.setToken("B");
  h.sync.forget();
  h.sync.setSupported(true);
  assert.equal(h.sync.start(), false);
}

test("`#3469` core review: a forget in the first read's or the seed's gap lands nothing, and recovery asks under the replacement", async () => {
  const KEY = "vibe-talk.voice.read-mode";
  const COMBINE = "vibe-talk.voice.combine";
  const ROUTE = "/api/v1/client-settings";
  // The probe's gap: the answer is released, and the real forget is queued
  // behind the client's tail but ahead of the sync's continuation.
  {
    const h = heldSettingsSync([[KEY, "mine"], [COMBINE, "1"]]);
    h.sync.setSupported(true);
    assert.equal(h.sync.start(), true);
    const pass = h.sync.syncOnce();
    h.wire[0].resolve({ settings: [{ key: KEY, value: "old-A", updated_ms: 7 }] });
    queueMicrotask(() => { h.setToken("B"); h.sync.forget(); });
    await pass;
    assert.deepStrictEqual(settingsWire(h), [["GET", "A", ROUTE]],
      "the stale first read sent its seed under the replacement");
    assert.deepStrictEqual([h.kept.get(KEY), h.sync.agreed(KEY), h.kept.has(SETTINGS.SETTINGS_RECORD_KEY), h.applied, h.statuses],
      ["mine", undefined, false, [], []], "the stale first read landed something of the old archive");
    // Recovery asks again under B, because nothing marked the sync ready.
    h.sync.setSupported(true);
    assert.equal(h.sync.start(), false);
    assert.deepStrictEqual(settingsWire(h), [["GET", "A", ROUTE], ["GET", "B", ROUTE]]);
    h.wire[1].resolve({ settings: [{ key: KEY, value: "from-B", updated_ms: 3 }] });
    await flushSettings();
    assert.deepStrictEqual(settingsWire(h).at(-1),
      ["PUT", "B", ROUTE, { set: [], seed: [{ key: COMBINE, value: "1", updated_ms: 0 }] }]);
    h.wire[2].resolve({ settings: [{ key: KEY, value: "from-B", updated_ms: 3 }, { key: COMBINE, value: "1", updated_ms: 4 }] });
    await flushSettings();
    assert.deepStrictEqual([h.kept.get(KEY), h.sync.agreed(KEY)], ["from-B", { value: "from-B", updatedMs: 3 }]);
  }
  // The seed's answer, held while the replacement's read goes out beside it.
  {
    const h = heldSettingsSync([[KEY, "mine"], [COMBINE, "1"]]);
    h.sync.setSupported(true);
    h.sync.start();
    const pass = h.sync.syncOnce();
    h.wire[0].resolve({ settings: [{ key: KEY, value: "show", updated_ms: 7 }] });
    await flushSettings();
    assert.deepStrictEqual(settingsWire(h).at(-1),
      ["PUT", "A", ROUTE, { set: [], seed: [{ key: COMBINE, value: "1", updated_ms: 0 }] }]);
    replaceSettings(h);
    assert.deepStrictEqual(settingsWire(h).at(-1), ["GET", "B", ROUTE],
      "the old seed's busy flag kept recovery from asking under B");
    h.wire[1].resolve({ settings: [{ key: KEY, value: "old-A", updated_ms: 9 }, { key: COMBINE, value: "1", updated_ms: 9 }] });
    await pass;
    assert.deepStrictEqual([h.kept.get(KEY), h.sync.agreed(KEY)], ["show", undefined],
      "the stale seed answer rebuilt the cleared archive");
    h.wire[2].resolve({ settings: [{ key: KEY, value: "from-B", updated_ms: 3 }, { key: COMBINE, value: "1", updated_ms: 3 }] });
    await flushSettings();
    assert.deepStrictEqual(settingsWire(h).map(([method, token]) => [method, token]),
      [["GET", "A"], ["PUT", "A"], ["GET", "B"]]);
    assert.equal(h.kept.get(KEY), "from-B");
  }
});

test("`#3469` core review: a stale push, re-read, refresh or failure touches neither the replacement's busy flag, its sent values, nor its status", async () => {
  const KEY = "vibe-talk.voice.read-mode";
  const COMBINE = "vibe-talk.voice.combine";
  const ROUTE = "/api/v1/client-settings";
  // A push on the wire when the credential goes. Recovery doesn't wait for
  // it, and its late answer must not clear what the new pass holds.
  {
    const h = heldSettingsSync([[KEY, "show"]]);
    await landSettings(h, [{ key: KEY, value: "show", updated_ms: 7 }]);
    h.kept.set(KEY, "hide");
    const old = h.sync.syncOnce();
    assert.deepStrictEqual(settingsWire(h).at(-1),
      ["PUT", "A", ROUTE, { set: [{ key: KEY, value: "hide", updated_ms: 0 }], seed: [] }]);
    replaceSettings(h);
    assert.deepStrictEqual(settingsWire(h).at(-1), ["GET", "B", ROUTE],
      "busy stayed with the old pass, so start() asked nothing under B");
    // B seeds a second key, which the reader then takes back while the seed
    // travels: only B's sent value says that deletion is still pending.
    h.kept.set(COMBINE, "1");
    h.wire[2].resolve({ settings: [{ key: KEY, value: "show", updated_ms: 3 }] });
    await flushSettings();
    assert.deepStrictEqual(settingsWire(h).at(-1),
      ["PUT", "B", ROUTE, { set: [], seed: [{ key: COMBINE, value: "1", updated_ms: 0 }] }]);
    h.kept.delete(COMBINE);
    const statuses = [...h.statuses];
    h.wire[1].resolve({ settings: [{ key: KEY, value: "old-A", updated_ms: 9 }] });
    await old;
    assert.deepStrictEqual([h.kept.get(KEY), h.statuses], ["hide", statuses],
      "the stale push landed, or worded the replacement's status");
    await h.sync.syncOnce();
    assert.equal(h.wire.length, 4, "the stale finally cleared the new pass's busy flag");
    h.wire[3].resolve({ settings: [{ key: KEY, value: "show", updated_ms: 3 }, { key: COMBINE, value: "1", updated_ms: 4 }] });
    await flushSettings();
    assert.equal(h.kept.has(COMBINE), false,
      "the stale finally cleared the new pass's sent values, so its seed undid the reader");
    const next = h.sync.syncOnce();
    assert.deepStrictEqual(settingsWire(h), [
      ["GET", "A", ROUTE],
      ["PUT", "A", ROUTE, { set: [{ key: KEY, value: "hide", updated_ms: 0 }], seed: [] }],
      ["GET", "B", ROUTE],
      ["PUT", "B", ROUTE, { set: [], seed: [{ key: COMBINE, value: "1", updated_ms: 0 }] }],
      ["PUT", "B", ROUTE, { set: [{ key: KEY, value: "hide", updated_ms: 0 }, { key: COMBINE, value: null, updated_ms: 0 }], seed: [] }],
    ]);
    h.wire[4].resolve({ settings: [{ key: KEY, value: "hide", updated_ms: 5 }] });
    await next;
  }
  // The slow re-read and a refocus refresh share the shape, so both get the
  // real forget while their answer is held.
  for (const how of ["reread", "refresh"]) {
    const h = heldSettingsSync([[KEY, "show"]]);
    await landSettings(h, [{ key: KEY, value: "show", updated_ms: 7 }]);
    let old;
    if (how === "reread") {
      for (let pass = 0; pass < 33; pass += 1) await h.sync.syncOnce();
      assert.equal(h.wire.length, 1, "a quiet pass re-read early");
      old = h.sync.syncOnce();
    } else {
      old = h.sync.refresh();
    }
    assert.deepStrictEqual(settingsWire(h).at(-1), ["GET", "A", ROUTE], `${how} never went out`);
    replaceSettings(h);
    assert.deepStrictEqual(settingsWire(h).at(-1), ["GET", "B", ROUTE], `the old ${how} held busy`);
    const statuses = [...h.statuses];
    h.wire[1].resolve({ settings: [{ key: KEY, value: "old-A", updated_ms: 9 }] });
    await old;
    assert.deepStrictEqual([h.kept.get(KEY), h.sync.agreed(KEY), h.statuses], ["show", undefined, statuses],
      `the stale ${how} landed over the clear`);
    h.wire[2].resolve({ settings: [{ key: KEY, value: "from-B", updated_ms: 3 }] });
    await flushSettings();
    assert.deepStrictEqual(settingsWire(h), [["GET", "A", ROUTE], ["GET", "A", ROUTE], ["GET", "B", ROUTE]]);
    assert.equal(h.kept.get(KEY), "from-B");
  }
  // A permanent refusal of the old pass, arriving after B stands proven:
  // proven alone can't judge it, because B is proven too.
  {
    const h = heldSettingsSync([[KEY, "show"]]);
    await landSettings(h, [{ key: KEY, value: "show", updated_ms: 7 }]);
    h.kept.set(KEY, "hide");
    const old = h.sync.syncOnce();
    replaceSettings(h);
    h.wire[2].resolve({ settings: [{ key: KEY, value: "show", updated_ms: 3 }] });
    await flushSettings();
    const statuses = [...h.statuses];
    h.wire[1].reject(Object.assign(new Error("HTTP 404"), { status: 404 }));
    await old;
    assert.deepStrictEqual(h.statuses, statuses, "the stale failure worded B's status");
    const next = h.sync.syncOnce();
    assert.deepStrictEqual(settingsWire(h).at(-1),
      ["PUT", "B", ROUTE, { set: [{ key: KEY, value: "hide", updated_ms: 0 }], seed: [] }],
      "the stale 404 marked B's server unsupported");
    h.wire.at(-1).resolve({ settings: [{ key: KEY, value: "hide", updated_ms: 5 }] });
    await next;
  }
});

test("`#3469` core review: a change still pending when the credential goes stands, and a seed candidate still doesn't beat the replacement", async () => {
  const KEY = "vibe-talk.voice.read-mode";
  const COMBINE = "vibe-talk.voice.combine";
  const ROUTE = "/api/v1/client-settings";
  const h = heldSettingsSync([[KEY, "show"]]);
  await landSettings(h, [{ key: KEY, value: "show", updated_ms: 7 }]);
  // Less than one pass after moving it, the credential goes. The snapshot's
  // line for a key already in flight is what was agreed, not the new local
  // value, or the change would equal its own snapshot exactly as finding 4's did.
  h.kept.set(KEY, "hide");
  h.sync.forget();
  h.sync.forget();
  h.setToken("B");
  h.sync.setSupported(true);
  h.sync.start();
  h.wire.at(-1).resolve({ settings: [{ key: KEY, value: "show", updated_ms: 3 }, { key: COMBINE, value: "1", updated_ms: 3 }] });
  await flushSettings();
  assert.equal(h.kept.get(KEY), "hide", "the pending change lost to the older agreed value");
  const next = h.sync.syncOnce();
  assert.deepStrictEqual(settingsWire(h).at(-1),
    ["PUT", "B", ROUTE, { set: [{ key: KEY, value: "hide", updated_ms: 0 }], seed: [] }]);
  h.wire.at(-1).resolve({ settings: [{ key: KEY, value: "hide", updated_ms: 5 }, { key: COMBINE, value: "1", updated_ms: 3 }] });
  await next;

  // And a value nobody moved stays a migration candidate: the first forget
  // before any proof sets its line, later ones leave it, and B's held value
  // still wins. A change after that first forget does cross the line, which
  // is a token refused at boot, where sync was never proven at all.
  const boot = heldSettingsSync([[KEY, "mine"], [COMBINE, "1"]]);
  boot.sync.forget();
  boot.kept.set(KEY, "hide");
  boot.sync.forget();
  boot.setToken("B");
  boot.sync.setSupported(true);
  assert.equal(boot.sync.start(), true);
  const pass = boot.sync.syncOnce();
  boot.wire[0].resolve({ settings: [{ key: KEY, value: "show", updated_ms: 3 }, { key: COMBINE, value: "0", updated_ms: 3 }] });
  await pass;
  assert.deepStrictEqual([boot.kept.get(KEY), boot.kept.get(COMBINE)], ["hide", "0"],
    "a boot refusal lost the reader's change, or let a stale copy beat B");
  assert.deepStrictEqual(settingsWire(boot), [["GET", "B", ROUTE]]);

  // A read-scope token leaves a seed candidate exactly where it found one,
  // so pending must not be read off the archive alone: nobody chose that
  // copy over B's. Choosing it, though, is a change like any other.
  for (const [moved, stands] of [[false, "0"], [true, "2"]]) {
    const read = heldSettingsSync([[COMBINE, "1"]]);
    read.setScope("read");
    await landSettings(read, []);
    if (moved) read.kept.set(COMBINE, "2");
    read.sync.forget();
    read.setToken("B");
    read.setScope("write");
    read.sync.setSupported(true);
    read.sync.start();
    read.wire.at(-1).resolve({ settings: [{ key: COMBINE, value: "0", updated_ms: 3 }] });
    await flushSettings();
    assert.equal(read.kept.get(COMBINE), stands,
      moved ? "a change to a key A didn't hold was lost" : "a seed candidate beat B's held value");
    assert.deepStrictEqual(settingsWire(read), [["GET", "A", ROUTE], ["GET", "B", ROUTE]]);
  }

  // Nothing agreed yet, because the first read is still on the wire when
  // the reader moves a preference and the credential goes: the line
  // `start` took is the only one that can tell that change apart.
  const flying = heldSettingsSync([[KEY, "show"]]);
  flying.sync.setSupported(true);
  assert.equal(flying.sync.start(), true);
  const flyingPass = flying.sync.syncOnce();
  flying.kept.set(KEY, "hide");
  flying.sync.forget();
  flying.setToken("B");
  flying.sync.setSupported(true);
  flying.sync.start();
  flying.wire[0].resolve({ settings: [{ key: KEY, value: "old-A", updated_ms: 9 }] });
  await flyingPass;
  flying.wire[1].resolve({ settings: [{ key: KEY, value: "show", updated_ms: 3 }] });
  await flushSettings();
  assert.equal(flying.kept.get(KEY), "hide",
    "a change made during the first read became its own snapshot");
  assert.deepStrictEqual(settingsWire(flying), [["GET", "A", ROUTE], ["GET", "B", ROUTE]]);
});

test("`#3469`: a forget inside a settings landing stops it where it stands, and the key in flight isn't the reader's change", async () => {
  const KEY = "vibe-talk.voice.read-mode";
  const COMBINE = "vibe-talk.voice.combine";
  const ROUTE = "/api/v1/client-settings";
  const frame = (settings) => ({ data: JSON.stringify({ settings }) });
  // Recovery, whose first read `start` makes: B's document, then no
  // push behind it, which is how a test can tell a value wasn't left
  // pending over the replacement.
  const recover = async (h, settings) => {
    h.sync.setSupported(true);
    assert.equal(h.sync.start(), false);
    assert.deepStrictEqual(settingsWire(h).at(-1), ["GET", "B", ROUTE],
      "recovery didn't read again, so something marked the sync ready");
    h.wire.at(-1).resolve({ settings });
    await flushSettings();
    await h.sync.syncOnce();
  };

  // A frame, where the system-messages key's own apply reaches the
  // toggle and its pins notice the replacement. The landing used to
  // keep applying the old document into the cleared archive and
  // persist it scoped to B.
  {
    let armed = false;
    const h = heldSettingsSync([[KEY, "show"], [COMBINE, "1"]], { credential: true,
      apply: (key, held) => { if (armed && key === KEY) { armed = false; held.noticeReplacement(); } } });
    await landSettings(h, [{ key: KEY, value: "show", updated_ms: 7 }, { key: COMBINE, value: "1", updated_ms: 7 }]);
    armed = true;
    h.sync.onFrame(frame([{ key: KEY, value: "hide", updated_ms: 9 }, { key: COMBINE, value: "0", updated_ms: 9 }]));
    assert.deepStrictEqual([h.applied, h.sync.agreed(KEY), h.sync.agreed(COMBINE),
      h.kept.get(COMBINE), h.kept.has(SETTINGS.SETTINGS_RECORD_KEY), h.landed],
      [[[KEY, "hide"]], undefined, undefined, "1", false, ["landed"]],
      "the frame landed past the forget it ran inside");
    await recover(h, [{ key: KEY, value: "show", updated_ms: 3 }, { key: COMBINE, value: "0", updated_ms: 3 }]);
    assert.deepStrictEqual([h.kept.get(KEY), h.kept.get(COMBINE), settingsWire(h)],
      ["show", "0", [["GET", "A", ROUTE], ["GET", "B", ROUTE]]]);
  }

  // The whole-absent loop, with the apply writing its default back over
  // the forgotten key. That default is the sharpest half: the forget
  // took its line from the archive's null, so storage's "show" read to
  // B's first read as a change in flight and won over B's own value.
  {
    let armed = false;
    const h = heldSettingsSync([[KEY, "hide"]], { credential: true,
      apply: (key, held) => {
        if (!armed || key !== KEY) return;
        armed = false;
        held.kept.set(KEY, "show");
        held.noticeReplacement();
      } });
    await landSettings(h, [{ key: KEY, value: "hide", updated_ms: 7 }]);
    armed = true;
    const refresh = h.sync.refresh();
    h.wire.at(-1).resolve({ settings: [] });
    await refresh;
    assert.deepStrictEqual([h.applied, h.kept.has(KEY), h.sync.agreed(KEY),
      h.kept.has(SETTINGS.SETTINGS_RECORD_KEY), h.landed],
      [[[KEY, null]], false, undefined, false, ["landed"]],
      "a default written back survived as the reader's pending change");
    await recover(h, [{ key: KEY, value: "from-B", updated_ms: 3 }]);
    assert.deepStrictEqual([h.kept.get(KEY), settingsWire(h)],
      ["from-B", [["GET", "A", ROUTE], ["GET", "A", ROUTE], ["GET", "B", ROUTE]]],
      "the interrupted landing overwrote the replacement's setting");
  }

  // A value the apply canonicalized, which is this page's reading and
  // not a new choice: the archive held the server's form when the line
  // was taken, and storage held the canonical one.
  {
    let armed = false;
    const h = heldSettingsSync([[KEY, "show"]], { credential: true,
      apply: (key, held) => {
        if (!armed || key !== KEY) return;
        armed = false;
        held.kept.set(KEY, "hide");
        held.noticeReplacement();
      } });
    await landSettings(h, [{ key: KEY, value: "show", updated_ms: 7 }]);
    armed = true;
    h.sync.onFrame(frame([{ key: KEY, value: " hide ", updated_ms: 9 }]));
    assert.equal(h.kept.get(KEY), "hide");
    await recover(h, [{ key: KEY, value: "show", updated_ms: 3 }]);
    assert.deepStrictEqual([h.kept.get(KEY), settingsWire(h)],
      ["show", [["GET", "A", ROUTE], ["GET", "B", ROUTE]]],
      "a canonicalized value pushed itself over the replacement");
  }

  // A swap nothing in the landing captured. An epoch doesn't notice
  // anything, so this is the case the epoch alone left open: the apply
  // only moves the token, and asking the capture behind it is what
  // runs the forget. A timer pass that meets the swap first asks
  // nothing at all for the replacement.
  {
    let armed = false;
    const h = heldSettingsSync([[KEY, "show"], [COMBINE, "1"]], { credential: true,
      apply: (key, held) => { if (armed && key === KEY) { armed = false; held.setToken("B"); } } });
    await landSettings(h, [{ key: KEY, value: "show", updated_ms: 7 }, { key: COMBINE, value: "1", updated_ms: 7 }]);
    armed = true;
    h.sync.onFrame(frame([{ key: KEY, value: "hide", updated_ms: 9 }, { key: COMBINE, value: "0", updated_ms: 9 }]));
    assert.deepStrictEqual([h.applied, h.sync.agreed(KEY), h.kept.get(COMBINE),
      h.kept.has(SETTINGS.SETTINGS_RECORD_KEY), h.landed],
      [[[KEY, "hide"]], undefined, "1", false, ["landed"]],
      "a swap nothing captured still applied the old document");
    await recover(h, [{ key: KEY, value: "show", updated_ms: 3 }, { key: COMBINE, value: "0", updated_ms: 3 }]);
    assert.deepStrictEqual([h.kept.get(KEY), h.kept.get(COMBINE)], ["show", "0"]);

    const timer = heldSettingsSync([[KEY, "show"]], { credential: true });
    await landSettings(timer, [{ key: KEY, value: "show", updated_ms: 7 }]);
    timer.setToken("B");
    timer.kept.set(KEY, "hide");
    await timer.sync.syncOnce();
    assert.deepStrictEqual([settingsWire(timer), timer.sync.agreed(KEY)],
      [[["GET", "A", ROUTE]], undefined],
      "a pass that met the swap first pushed the old archive under B");
  }
});

test("`#624 voice-page-modularity`: each device setting reads, keeps and refuses as its own reader and writer always did", () => {
  const { DEVICE_SETTINGS, createDeviceSettings } = SETTINGS;
  const THROWN = Symbol("thrown");
  // [name, key, nothing kept, [[a value, what it keeps (null: forgotten)], ...], a refused read].
  const onOff = (name, key, absent, refused) => [name, key, absent, [[true, "1"], [false, "0"]], refused];
  const table = [
    onOff("inAppLinks", "vibe-talk.voice.in-app-links", true, THROWN),
    onOff("summarizeCollapsed", "vibe-talk.voice.summarize-collapsed", false, false),
    ["linksRaw", "vibe-talk.voice.link-raw-urls", false, [[true, "on"], [false, null]], false],
    onOff("composerGrow", "vibe-talk.voice.composer-grow", false, false),
    onOff("readerHidden", "vibe-talk.voice.reader-hidden", false, false),
    // `#3220`: the old words keep their choices ("1" forward, "0" off), and reverse is its own.
    ["autoplay", "vibe-talk.voice.autoplay", "off", [["forward", "1"], ["reverse", "reverse"], ["off", "0"]], "off"],
    onOff("enterSends", "vibe-talk.voice.enter-sends", true, THROWN),
    onOff("draftAutosync", "vibe-talk.draft-autosync", true, THROWN),
    onOff("singleKeys", "vibe-talk.voice.single-keys", true, true),
    onOff("richHeaders", "vibe-talk.voice.rich-headers", true, true),
    onOff("markOwnRead", "vibe-talk.voice.mark-own-read", true, THROWN),
    onOff("hideEmptyMessages", "vibe-talk.voice.hide-empty", true, THROWN),
    // `#3469`: off unless it says "1", a refused read included — hidden is the feature.
    onOff("showSystemMessages", "vibe-talk.voice.show-system-messages", false, false),
    onOff("combineMessages", "vibe-talk.voice.combine", true, THROWN),
    ["openInView", "vibe-talk.voice.open-in-view", "flat", [["main", "main"], ["flat", "flat"]], THROWN],
    ["afterDone", "vibe-talk.voice.after-done", "stay", [["next", "next"], ["unread", "unread"], ["stay", "stay"]], "stay"],
    ["appearance", "vibe-talk.voice.appearance", "system", [["light", "light"], ["dark", "dark"], ["system", "system"]], "system"],
    ["colourTheme", "vibe-talk.voice.colour-theme", "blue", [["teal", "teal"], ["plum", "plum"], ["amber", "amber"], ["blue-hc", "blue-hc"], ["blue", "blue"]], "blue"],
    ["themeLight", "vibe-talk.voice.theme-light", { mode: "default", style: "standard", preset: "legacy", tokens: {} }, [[{ mode: "custom", style: "standard", preset: "legacy", tokens: { "--bg": "#000000" } }, '{"mode":"custom","style":"standard","preset":"legacy","tokens":{"--bg":"#000000"}}'], [{ mode: "default", style: "standard", preset: "legacy", tokens: {} }, null]], { mode: "default", style: "standard", preset: "legacy", tokens: {} }],
    ["themeDark", "vibe-talk.voice.theme-dark", { mode: "default", style: "standard", preset: "legacy", tokens: {} }, [[{ mode: "default", style: "extra", preset: "extra", tokens: {} }, '{"mode":"default","style":"extra","preset":"extra","tokens":{}}'], [{ mode: "default", style: "standard", preset: "legacy", tokens: {} }, null]], { mode: "default", style: "standard", preset: "legacy", tokens: {} }],
    ["documentsReactPolicy", "vibe-talk.voice.documents-react-policy", "mention", [["discussion", "discussion"], ["mention", "mention"]], "mention"],
    ["readAudioSource", "vibe-talk.voice.read-audio-source", null, [["agent", "agent"], ["device", "device"], ["wit", "wit"]], null],
    ["witVoice", "vibe-talk.voice.wit-voice", "", [["Charlie", "Charlie"], ["", null]], ""],
    ["readSteerOffset", "vibe-talk.voice.read-steer-offset", null, [[{ x: 3, y: -4 }, '{"x":3,"y":-4}'], [null, null]], null],
    ["readSteerWidth", "vibe-talk.voice.read-steer-width", 544, [[700, "700"], [360, "360"]], 544],
    ["slackOpen", "vibe-talk.voice.slack-open", "browser", [["app", "app"], ["browser", "browser"]], "browser"],
    ["threadsMain", "vibe-talk.voice.threads-main", false, [[true, "on"], [false, "off"]], false],
    ["threadCardFolded", "vibe-talk.voice.thread-card-folded", false, [[true, "on"], [false, "off"]], false],
    ["keyboardDebug", "vibe-talk.voice.keyboard-debug", false, [[true, "1"], [false, null]], false],
    ["scrollTrace", "vibe-talk.voice.scroll-trace", false, [[true, "1"], [false, null]], false],
    ["clientDebug", "vibe-talk.voice.client-debug", false, [[true, "1"], [false, null]], false],
    ["keyTiming", "vibe-talk.voice.key-timing", false, [[true, "1"], [false, null]], false],
    ["msgScale", "vibe-talk.voice.msg-scale", 100, [[120, "120"], [80, "80"]], THROWN],
    ["readingWidth", "vibe-talk.voice.width", 72, [[90, "90"], [45, "45"]], THROWN],
    ["collapsedLines", "vibe-talk.voice.collapsed-lines", 3, [[0, "0"], [8, "8"]], THROWN],
    ["cardMaxLines", "vibe-talk.voice.thread-card-max-lines", 5, [[1, "1"], [12, "12"]], 5],
    ["quoteReadPercent", "vibe-talk.voice.quote-read-percent", 5, [[0, "0"], [100, "100"]], 5],
    onOff("markReadOnReply", "vibe-talk.voice.mark-read-on-reply", true, THROWN),
    onOff("markReadQuoteGuard", "vibe-talk.voice.mark-read-quote-guard", false, false),
    onOff("markReadFoldGuard", "vibe-talk.voice.mark-read-fold-guard", true, THROWN),
    onOff("markReadNonquote", "vibe-talk.voice.mark-read-nonquote", true, THROWN),
    onOff("markReadFinalGuard", "vibe-talk.voice.mark-read-final-guard", true, THROWN),
    onOff("markReadFirstGuard", "vibe-talk.voice.mark-read-first-guard", true, THROWN),
    ["markReadFirstPercent", "vibe-talk.voice.mark-read-first-percent", 50, [[0, "0"], [100, "100"]], 50],
    ["markReadLongWords", "vibe-talk.voice.mark-read-long-words", 0, [[0, "0"], [5000, "5000"]], 0],
    ["readPrerollMs", "vibe-talk.voice.read-preroll-ms", 300, [[0, "0"], [450, "450"], [2000, "2000"]], 300],
    ["readKeepAliveMs", "vibe-talk.voice.read-keep-alive-ms", 25000, [[0, "0"], [30000, "30000"]], 25000],
    ["readSpeed", "vibe-talk.voice.read-speed", null, [[150, "150"], [null, null]], THROWN],
    ["twoColumnSplit", "vibe-talk.voice.two-column-split", 50, [[30, "30"], [70, "70"]], THROWN],
    ["discussWidth", "vibe-talk.voice.discuss-width", 560, [[700, "700"], [320, "320"]], 560],
    ["discussSheetFull", "vibe-talk.voice.discuss-sheet-full", false, [[true, "1"], [false, null]], false],
    ["discussMode", "vibe-talk.voice.discuss-mode", "overlay", [["docked", "docked"], ["maximized", "maximized"], ["overlay", "overlay"]], "overlay"],
    ["discussDockedHeight", "vibe-talk.voice.discuss-docked-height", 50, [[65, "65"], [20, "20"]], 50],
    // `#2263 vibe-talk-discuss-split-pane`: the timeline pane's kept px (null: the default share) and fold.
    ["discussTimelineHeight", "vibe-talk.voice.discuss-timeline-height", null, [[180, "180"], [48, "48"], [null, null]], null],
    ["discussTimelineCollapsed", "vibe-talk.voice.discuss-timeline-collapsed", null, [[true, "1"], [false, "0"], [null, null]], null],
    ["discussFolds", "vibe-talk.voice.discuss-folds", null, [[{ record: "chan-1||1700000000000", open: ["Beta"] }, "{\"record\":\"chan-1||1700000000000\",\"open\":[\"Beta\"]}"], [null, null]], null],
    ["discussPanel", "vibe-talk.voice.discuss-panel", null, [[{ open: true, channelId: "chan-1", threadId: null, view: "flat" }, "{\"open\":true,\"channelId\":\"chan-1\",\"threadId\":null,\"view\":\"flat\"}"], [{ open: false, channelId: "chan-1", threadId: "t9", view: "main" }, "{\"open\":false,\"channelId\":\"chan-1\",\"threadId\":\"t9\",\"view\":\"main\"}"], [null, null]], null],
    ["discussCoverage", "vibe-talk.voice.discuss-coverage", {}, [[{ "chan-1:main": { ranges: [{ start: 100, end: 200 }] } }, "{\"chan-1:main\":{\"ranges\":[{\"start\":100,\"end\":200}]}}"]], {}],
    // `#2385 vibe-talk-thread-open-layout-first`: the pending-reply boxes' kill switch, on unless "0".
    ["threadReplyBoxes", "vibe-talk.voice.thread-reply-boxes", true, [[false, "0"], [true, "1"]], true],
    ["dataReachBack", "vibe-talk.voice.data-reach-back", 0, [[5000, "5000"], [0, "0"]], 0],
    // `#2427 vibe-talk-windowed-default-on`: the rows each channel view keeps resident; 0 = default.
    ["residentRows", "vibe-talk.voice.resident-rows", 0, [[200, "200"], [0, "0"]], 0],
    // `#2862 vibe-talk-windowed-lists-setting`: Message loading, Balanced unless kept otherwise.
    ["messageLoading", "vibe-talk.voice.message-loading", "balanced", [["lazy", "lazy"], ["eager", "eager"], ["balanced", "balanced"]], "balanced"],
  ];
  const refused = () => { throw new Error("SecurityError"); };
  const off = createDeviceSettings({ getItem: refused, setItem: refused, removeItem: refused });
  for (const [name, key, absent, values, whenRefused] of table) {
    const kept = new Map();
    const settings = createDeviceSettings({ getItem: (k) => kept.get(k) ?? null, setItem: (k, v) => kept.set(k, v), removeItem: (k) => kept.delete(k) });
    const setting = DEVICE_SETTINGS[name];
    assert.equal(setting.key, key, name);
    assert.deepStrictEqual(settings.get(setting), absent, `${name}: nothing kept`);
    for (const [value, keeps] of values) {
      settings.keep(setting, value);
      assert.deepStrictEqual([kept.get(key) ?? null, settings.get(setting)], [keeps, value], `${name}: ${JSON.stringify(value)}`);
      assert.equal(settings.keptAs(setting, value), true, `${name}: the read-back of ${JSON.stringify(value)}`);
    }
    if (whenRefused === THROWN) assert.throws(() => off.get(setting), /SecurityError/, `${name}: a refusal was swallowed`);
    else assert.deepStrictEqual(off.get(setting), whenRefused, `${name}: refused`);
    assert.throws(() => off.keep(setting, values[0][0]), /SecurityError/, `${name}: a refused write was swallowed`);
  }
  // What a reader made of a value it does not know, as before: the default, never the stray text.
  const stray = createDeviceSettings({ getItem: () => "{nonsense", setItem: () => {}, removeItem: () => {} });
  assert.deepStrictEqual([stray.get(DEVICE_SETTINGS.readAudioSource), stray.get(DEVICE_SETTINGS.openInView),
    stray.get(DEVICE_SETTINGS.slackOpen), stray.get(DEVICE_SETTINGS.readSteerOffset)], [null, "flat", "browser", null]);
  // `#2862`: an unknown Message loading is Balanced, never the stray text.
  const createKeptText = (text) => createDeviceSettings({ getItem: () => text, setItem: () => {}, removeItem: () => {} });
  assert.equal(stray.get(DEVICE_SETTINGS.messageLoading), "balanced");
  assert.equal(createKeptText("Eager").get(DEVICE_SETTINGS.messageLoading), "balanced", "a near-miss spelling chose a profile");
  // `#1821 vibe-talk-discuss-state-persists`: a damaged panel entry is no entry, never a throw.
  assert.equal(stray.get(DEVICE_SETTINGS.discussPanel), null);
  assert.equal(createDeviceSettings({ getItem: () => "{\"open\":\"yes\",\"channelId\":7}", setItem: () => {}, removeItem: () => {} })
    .get(DEVICE_SETTINGS.discussPanel), null);
  // `#1497 discuss-fold-state-persist`: a damaged folds entry is no entry, never a throw.
  assert.equal(stray.get(DEVICE_SETTINGS.discussFolds), null);
  assert.equal(createDeviceSettings({ getItem: () => "{\"record\":7,\"open\":\"Beta\"}", setItem: () => {}, removeItem: () => {} })
    .get(DEVICE_SETTINGS.discussFolds), null);
  // ...and a number out of its range, or not a number at all, as the clamps always read it: held to
  // the range; the default, or for the pace no preference; a blank the default, never zero.
  const keptText = (text) => createDeviceSettings({ getItem: () => text, setItem: () => {}, removeItem: () => {} });
  assert.deepStrictEqual([keptText("4000").get(DEVICE_SETTINGS.readingWidth), keptText("1").get(DEVICE_SETTINGS.msgScale),
    keptText("99").get(DEVICE_SETTINGS.collapsedLines), keptText("0").get(DEVICE_SETTINGS.cardMaxLines),
    keptText("999").get(DEVICE_SETTINGS.readSpeed)], [120, 80, 8, 1, 999]);
  assert.deepStrictEqual([stray.get(DEVICE_SETTINGS.readingWidth), stray.get(DEVICE_SETTINGS.msgScale),
    stray.get(DEVICE_SETTINGS.collapsedLines), stray.get(DEVICE_SETTINGS.cardMaxLines), stray.get(DEVICE_SETTINGS.readSpeed)],
  [72, 100, 3, 5, null]);
  assert.deepStrictEqual([keptText("  ").get(DEVICE_SETTINGS.collapsedLines), keptText("").get(DEVICE_SETTINGS.readingWidth)], [3, 72]);
  assert.deepStrictEqual(Object.keys(DEVICE_SETTINGS).sort(), table.map(([name]) => name).sort(), "a setting with no row here");
});

test("`#728 vt-quote-read-threshold`: the share a quote must cover is whole percentages from 0 to 100, 5 for anything unusable, kept synced", () => {
  const { clampQuoteReadPercent, DEFAULT_QUOTE_READ_PERCENT, DEVICE_SETTINGS, SYNCED_SETTING_KEYS } = SETTINGS;
  assert.equal(DEFAULT_QUOTE_READ_PERCENT, 5);
  for (const [given, want] of [[null, 5], ["", 5], ["x", 5], [" 12 ", 12], [2.4, 2], [-3, 0], [250, 100], [0, 0], ["100", 100]]) {
    assert.equal(clampQuoteReadPercent(given), want, `${JSON.stringify(given)}`);
  }
  const setting = DEVICE_SETTINGS.quoteReadPercent;
  assert.equal(setting.read(null), 5);
  assert.equal(setting.read("40"), 40);
  assert.equal(setting.write(7), "7");
  assert.equal(setting.refused.value, 5);
  assert.ok(SYNCED_SETTING_KEYS.includes(setting.key));
});

test("`#624 voice-page-modularity`: the message limits in force start at their defaults, apply clamped, draw what they apply, and keep only through persist", () => {
  const { createCardMaxLines, createCollapsedLines, createDeviceSettings, createQuoteReadPercent } = SETTINGS;
  const kept = new Map();
  const device = createDeviceSettings({ getItem: (k) => kept.get(k) ?? null, setItem: (k, v) => kept.set(k, v), removeItem: (k) => kept.delete(k) });
  const refused = () => { throw new Error("SecurityError"); };
  const off = createDeviceSettings({ getItem: refused, setItem: refused, removeItem: refused });
  // A browser that accepts a write and keeps nothing: only the read-back can tell.
  const forgetful = createDeviceSettings({ getItem: () => null, setItem: () => {}, removeItem: () => {} });
  const drawn = [];

  // `#425 collapsed-lines`.
  const lines = createCollapsedLines({ deviceSettings: () => device, render: (n) => drawn.push(["lines", n]) });
  assert.deepStrictEqual([lines.current(), lines.stored()], [3, 3], "the default, and nothing kept reads as it");
  assert.deepStrictEqual(drawn, [], "nothing is drawn until the page applies a count");
  assert.equal(lines.apply("99"), 8, "the count applied is the clamped one");
  assert.deepStrictEqual([lines.current(), drawn, kept.size], [8, [["lines", 8]], 0], "applying draws the count and keeps nothing");
  assert.equal(lines.persist(8), true);
  assert.deepStrictEqual([kept.get("vibe-talk.voice.collapsed-lines"), lines.stored()], ["8", 8]);
  assert.equal(createCollapsedLines({ deviceSettings: () => forgetful, render: () => {} }).persist(5), false, "a write kept nowhere was taken as kept");
  assert.equal(createCollapsedLines({ deviceSettings: () => off, render: () => {} }).persist(5), false, "a refused write was taken as kept");

  // `#522 thread-card-max-lines`: K, and the cards drawn again only when it changes.
  const redrawn = [];
  const cards = createCardMaxLines({ deviceSettings: () => device, render: (n) => drawn.push(["cards", n]), redraw: () => redrawn.push(cards.current()) });
  assert.equal(cards.current(), 5);
  assert.equal(cards.apply(5), 5);
  assert.deepStrictEqual(redrawn, [], "the K already in force drew the cards again");
  assert.equal(cards.apply(0), 1, "K applied is the clamped one");
  assert.deepStrictEqual(redrawn, [1], "a changed K draws the cards again, once it is in force");
  assert.equal(cards.apply(7, false), 7);
  assert.deepStrictEqual([cards.current(), redrawn], [7, [1]], "at load K is put on and nothing is drawn again");
  assert.deepStrictEqual(drawn.filter(([what]) => what === "cards").map(([, n]) => n), [5, 1, 7], "every K applied is drawn");
  assert.equal(kept.has("vibe-talk.voice.thread-card-max-lines"), false, "applying K kept it");
  assert.equal(cards.persist(7), true);
  assert.deepStrictEqual([kept.get("vibe-talk.voice.thread-card-max-lines"), cards.stored()], ["7", 7]);
  assert.equal(createCardMaxLines({ deviceSettings: () => off, render: () => {}, redraw: () => {} }).stored(), 5, "a refused read is the default");
  assert.equal(createCardMaxLines({ deviceSettings: () => off, render: () => {}, redraw: () => {} }).persist(5), false);

  // `#728 vt-quote-read-threshold`.
  const share = createQuoteReadPercent({ deviceSettings: () => device, render: (n) => drawn.push(["share", n]) });
  assert.deepStrictEqual([share.current(), share.stored()], [5, 5]);
  assert.equal(share.apply(250), 100, "the share applied is the clamped one");
  assert.equal(share.apply("x"), 5, "a share that is not a number is the default");
  assert.deepStrictEqual([share.current(), drawn.filter(([what]) => what === "share").map(([, n]) => n)], [5, [100, 5]]);
  assert.equal(kept.has("vibe-talk.voice.quote-read-percent"), false, "applying the share kept it: keeping is Settings'");
  kept.set("vibe-talk.voice.quote-read-percent", "40");
  assert.equal(share.stored(), 40);
  assert.equal(createQuoteReadPercent({ deviceSettings: () => off, render: () => {} }).stored(), 5, "a refused read is the default");

  // Two owners hold two values.
  const other = createCollapsedLines({ deviceSettings: () => device, render: () => {} });
  assert.deepStrictEqual([other.current(), lines.current()], [3, 8], "a second owner shares the first one's count");
});

test("`#624 voice-page-modularity`: Message links, Enter to send and the single-key shortcuts are on until turned off, kept as they are turned, and honoured where storage is refused", () => {
  const { createDeviceSettings, createEnterSends, createInAppLinks, createSingleKeys } = SETTINGS;
  const kept = new Map();
  const device = createDeviceSettings({ getItem: (k) => kept.get(k) ?? null, setItem: (k, v) => kept.set(k, v), removeItem: (k) => kept.delete(k) });
  const refused = () => { throw new Error("SecurityError"); };
  const off = createDeviceSettings({ getItem: refused, setItem: refused, removeItem: refused });
  const said = [];

  // `#543 in-app-message-links`: drawn, then kept.
  const LINKS = "vibe-talk.voice.in-app-links";
  const links = createInAppLinks({ deviceSettings: () => device, render: (on) => said.push(["links", on, kept.get(LINKS) ?? null]) });
  assert.deepStrictEqual([links.current(), links.stored(), said], [true, true, []], "absent means on, and nothing is drawn yet");
  links.apply(0);
  assert.deepStrictEqual([links.current(), said, kept.get(LINKS), links.stored()], [false, [["links", false, null]], "0", false],
    "the switch is drawn before it is kept, and kept as turned");

  // `#225 enter-to-send`: kept, then said.
  const ENTER = "vibe-talk.voice.enter-sends";
  const enter = createEnterSends({ deviceSettings: () => device, render: () => said.push(["enter", enter.current(), kept.get(ENTER) ?? null]) });
  assert.equal(enter.current(), true);
  enter.apply("");
  assert.deepStrictEqual([said.at(-1), enter.stored()], [["enter", false, "0"], false], "Enter to send is kept, then said");
  enter.apply(true);
  assert.deepStrictEqual([said.at(-1), enter.stored()], [["enter", true, "1"], true]);

  // `#224 keyboard-shortcuts`: kept, then the keys said; restored at load without either.
  const KEYS = "vibe-talk.voice.single-keys";
  const keys = createSingleKeys({ deviceSettings: () => device, render: () => said.push(["keys", keys.current(), kept.get(KEYS) ?? null]) });
  keys.apply(false);
  assert.deepStrictEqual([said.at(-1), keys.stored()], [["keys", false, "0"], false], "the switch is kept, then the keys said");
  const fresh = createSingleKeys({ deviceSettings: () => device, render: () => said.push(["restored"]) });
  assert.equal(fresh.current(), true, "on until restored");
  const before = said.length;
  fresh.restore();
  assert.deepStrictEqual([fresh.current(), said.length, kept.get(KEYS)], [false, before, "0"], "restoring takes what was kept, and neither says nor keeps it");

  // Storage refused: each choice still holds for the session.
  const offLinks = createInAppLinks({ deviceSettings: () => off, render: () => {} });
  const offEnter = createEnterSends({ deviceSettings: () => off, render: () => {} });
  const offKeys = createSingleKeys({ deviceSettings: () => off, render: () => {} });
  offLinks.apply(false);
  offEnter.apply(false);
  offKeys.apply(false);
  assert.deepStrictEqual([offLinks.current(), offEnter.current(), offKeys.current()], [false, false, false],
    "a browser that refuses storage did not honour the choice for the session");
  offKeys.restore();
  assert.equal(offKeys.current(), true, "a refused read of the single keys is on");
  assert.throws(() => offLinks.stored(), /SecurityError/, "a refused read of Message links was swallowed, which its reader never did");
  assert.throws(() => offEnter.stored(), /SecurityError/, "a refused read of Enter to send was swallowed, which its reader never did");
});

test("`#624 voice-page-modularity`: a switch kept on the device is on at first or as kept, drawn before it is kept, and holds for the session where storage is refused", () => {
  const { createKeptSwitch, createDeviceSettings, DEVICE_SETTINGS } = SETTINGS;
  const kept = new Map();
  const device = createDeviceSettings({ getItem: (k) => kept.get(k) ?? null, setItem: (k, v) => kept.set(k, v), removeItem: (k) => kept.delete(k) });
  const seen = [];
  const combine = createKeptSwitch({ setting: DEVICE_SETTINGS.combineMessages, deviceSettings: () => device, initial: true,
    render: (on) => seen.push([on, kept.get("vibe-talk.voice.combine") ?? null]) });
  assert.equal(combine.on(), true);
  assert.deepStrictEqual([seen, kept.size], [[], 0], "made, it drew and kept nothing");
  assert.equal(combine.stored(), true, "absent means on");
  combine.apply(0);
  assert.equal(combine.on(), false);
  assert.deepStrictEqual(seen, [[false, null]], "it was not drawn before it was kept");
  assert.deepStrictEqual([kept.get("vibe-talk.voice.combine"), combine.stored()], ["0", false]);
  combine.apply("yes");
  assert.deepStrictEqual([combine.on(), kept.get("vibe-talk.voice.combine")], [true, "1"]);
  // With no first value: what the device keeps, read once as it is made. Set and keep are apart.
  kept.set("vibe-talk.voice.threads-main", "on");
  let reads = 0;
  const main = createKeptSwitch({ setting: DEVICE_SETTINGS.threadsMain, deviceSettings: () => { reads += 1; return device; } });
  assert.deepStrictEqual([main.on(), reads], [true, 1]);
  main.set(false);
  assert.deepStrictEqual([main.on(), kept.get("vibe-talk.voice.threads-main")], [false, "on"], "set kept something");
  main.keep(false);
  assert.equal(kept.get("vibe-talk.voice.threads-main"), "off");
  // A refusing device: the choice holds for the session, and the stored read is the setting's to answer.
  const refused = () => { throw new Error("SecurityError"); };
  const off = createDeviceSettings({ getItem: refused, setItem: refused, removeItem: refused });
  const own = createKeptSwitch({ setting: DEVICE_SETTINGS.markOwnRead, deviceSettings: () => off, initial: true, render: () => {} });
  own.apply(false);
  assert.equal(own.on(), false, "a refused keep undid the choice");
  assert.throws(() => own.stored(), /SecurityError/, "a setting with no refused value lets the refusal be thrown, as before");
  const fold = createKeptSwitch({ setting: DEVICE_SETTINGS.threadCardFolded, deviceSettings: () => off });
  assert.equal(fold.on(), false, "a refused read of the fold is open");
  fold.keep(true);
  assert.equal(fold.on(), false, "keeping it changed it");
});

test("`#1845 vibe-talk-appearance-setting`: Appearance defaults to System, resolves against the system, and is synced", () => {
  const { appearanceOf, effectiveTheme, themeColorFor, DEVICE_SETTINGS, SYNCED_SETTING_KEYS } = SETTINGS;
  assert.equal(appearanceOf(null), "system");
  assert.equal(appearanceOf("light"), "light");
  assert.equal(appearanceOf("dark"), "dark");
  assert.equal(appearanceOf("sepia"), "system", "an unknown kept value is System, never a third theme");
  assert.equal(effectiveTheme("light", true), "light", "Light overrides a dark system");
  assert.equal(effectiveTheme("dark", false), "dark", "Dark overrides a light system");
  assert.equal(effectiveTheme("system", true), "dark", "System follows a dark system");
  assert.equal(effectiveTheme("system", false), "light", "System follows a light system");
  assert.equal(themeColorFor("dark"), "#14161a");
  assert.equal(themeColorFor("light"), "#f6f7f9");
  assert.equal(DEVICE_SETTINGS.appearance.key, "vibe-talk.voice.appearance");
  assert.ok(SYNCED_SETTING_KEYS.includes(DEVICE_SETTINGS.appearance.key), "the choice is not synced");
});

test("`#1961 vibe-talk-colour-themes`: presets resolve, blue is today's tokens, and every non-default pair is AA", () => {
  const { colourThemeOf, COLOUR_PRESETS, THEME_TOKENS, DEVICE_SETTINGS, SYNCED_SETTING_KEYS } = SETTINGS;
  assert.equal(colourThemeOf(null), "blue");
  assert.equal(colourThemeOf("teal"), "teal");
  assert.equal(colourThemeOf("sepia"), "blue", "an unknown kept value is blue, never a fifth family");
  assert.equal(DEVICE_SETTINGS.colourTheme.key, "vibe-talk.voice.colour-theme");
  assert.ok(SYNCED_SETTING_KEYS.includes(DEVICE_SETTINGS.colourTheme.key), "the preset is not synced");
  const luminance = (hex) => {
    const [r, g, b] = [1, 3, 5].map((at) => parseInt(hex.slice(at, at + 2), 16) / 255)
      .map((c) => (c <= 0.04045 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4));
    return 0.2126 * r + 0.7152 * g + 0.0722 * b;
  };
  const contrast = (a, b) => {
    const [hi, lo] = [luminance(a), luminance(b)].sort((x, y) => y - x);
    return (hi + 0.05) / (lo + 0.05);
  };
  for (const theme of ["dark", "light"]) {
    // The default preset is the page's existing scheme, token for token.
    for (const [name, value] of Object.entries(COLOUR_PRESETS.blue[theme])) {
      if (name in THEME_TOKENS[theme]) assert.equal(value, THEME_TOKENS[theme][name], `blue ${theme} ${name} drifted from today's token`);
    }
    assert.equal(COLOUR_PRESETS.blue[theme]["--discuss-head-bg"], THEME_TOKENS[theme]["--panel"], "the default Discuss header is the panel colour");
  }
  // WCAG AA (4.5:1) for words on the accent and the accent as words on the panel, in both
  // themes, for every preset except the one documented default: blue in dark keeps white on
  // #5b9dd9 (2.9:1), the look the owner already has; `blue-hc` is that pair repaired.
  for (const [preset, themes] of Object.entries(COLOUR_PRESETS)) {
    for (const [theme, tokens] of Object.entries(themes)) {
      const panel = THEME_TOKENS[theme]["--panel"];
      if (!(preset === "blue" && theme === "dark")) {
        assert.ok(contrast(tokens["--on-accent"], tokens["--accent"]) >= 4.5, `${preset} ${theme}: words on accent under AA`);
      }
      assert.ok(contrast(tokens["--accent"], panel) >= 4.5, `${preset} ${theme}: accent on panel under AA`);
      assert.ok(contrast(tokens["--muted-on-mine"], tokens["--mine"]) >= 4.5, `${preset} ${theme}: quiet words on the owner's row under AA`);
    }
  }
  assert.ok(contrast("#ffffff", COLOUR_PRESETS.blue.dark["--accent"]) < 4.5, "the documented blue-dark exception is not measured as one");
  assert.ok(contrast(COLOUR_PRESETS["blue-hc"].dark["--on-accent"], COLOUR_PRESETS["blue-hc"].dark["--accent"]) >= 4.5, "blue-hc does not repair the pair");
});

test("`#2426 vibe-talk-sparse-loading-program`: one loading strategy — the data budget alone, deep on a desk, overridable; no render window", () => {
  const { createDeviceSettings, windowedConfig, reachBackExcess, DATA_REACH_DESKTOP, DATA_REACH_PHONE } = SETTINGS;
  const kept = new Map();
  const storage = { getItem: (k) => kept.get(k) ?? null, setItem: (k, v) => kept.set(k, v), removeItem: (k) => kept.delete(k) };
  const settings = createDeviceSettings(storage);
  const phone = windowedConfig(settings, true);
  const desk = windowedConfig(settings, false);
  assert.deepEqual([phone.dataReach, desk.dataReach], [DATA_REACH_PHONE, DATA_REACH_DESKTOP]);
  assert.deepEqual(Object.keys(desk).sort(), ["dataMaxBytes", "dataReach"], "a render-window field is back in the configuration");
  // A device that turned the retired windowed lists on keeps the key; nothing reads it.
  kept.set("vibe-talk.voice.windowed-lists", "1");
  assert.deepEqual(windowedConfig(settings, false), desk, "a stored windowed-lists key changed the configuration");
  for (const gone of ["windowedLists", "windowedListsOff", "renderPrefetchPx", "renderRowCap"]) {
    assert.equal(gone in SETTINGS.DEVICE_SETTINGS, false, `${gone} is a device setting again`);
  }
  settings.keep(SETTINGS.DEVICE_SETTINGS.dataReachBack, 42);
  assert.equal(windowedConfig(settings, false).dataReach, 42, "a kept reach-back did not override the desk default");
  assert.equal(reachBackExcess(6000, 6000 * 1500, desk), 1000);
  assert.equal(reachBackExcess(10, 10, desk), 0);
});

test("`#2155 vibe-talk-theme-settings-pane`: groups cover every token once, Extra is true black, Custom seeds and overrides", () => {
  const { THEME_GROUPS, THEME_TOKEN_NAMES, EXTRA_DARK_TOKENS, themeConfigOf, themeConfigRaw, defaultTokensFor, tokensForConfig } = SETTINGS;
  const grouped = THEME_GROUPS.flatMap((g) => g.tokens);
  assert.deepStrictEqual([...grouped].sort(), [...THEME_TOKEN_NAMES].sort(), "every paintable token in exactly one group");
  assert.equal(THEME_GROUPS.length, 14, "13 colour groups plus Code colours");
  assert.equal(EXTRA_DARK_TOKENS["--bg"], "#000000");
  assert.equal(EXTRA_DARK_TOKENS["--discuss-head-bg"], "#2e2340", "the second highlight, distinct from the accent");
  assert.equal(defaultTokensFor("dark", "blue", "extra")["--bg"], "#000000");
  assert.equal(defaultTokensFor("dark", "blue", "standard")["--bg"], "#14161a");
  assert.equal(defaultTokensFor("light", "blue", "extra")["--bg"], "#f6f7f9", "Extra touches dark only");
  const seeded = defaultTokensFor("dark", "teal", "standard");
  assert.equal(seeded["--discuss-head-bg"], "#1d4a42", "Custom seeds from the effective Default, preset included");
  const custom = themeConfigOf(themeConfigRaw({ mode: "custom", style: "standard", tokens: { "--bg": "#010203", "--hl-keyword": "#aabbcc", "--bogus": "#000000", "--edge": "red" } }));
  assert.deepStrictEqual(custom.tokens, { "--bg": "#010203", "--hl-keyword": "#aabbcc" }, "unknown or unusable tokens are dropped");
  assert.equal(tokensForConfig(custom, "dark", "blue")["--bg"], "#010203");
  assert.equal(tokensForConfig(custom, "dark", "blue")["--hl-keyword"], "#aabbcc", "code colours are themeable");
  assert.equal(defaultTokensFor("dark", "blue", "discord-dark")["--bg"], "#313338", "premade palettes paint their scheme");
  assert.equal(defaultTokensFor("dark", "blue", "vscode-dark")["--hl-keyword"], "#c678dd", "premade themes set code colours");
  assert.equal(themeConfigOf('{"mode":"default","style":"extra","tokens":{}}').preset, "extra", "kept Extra style migrates to the preset");
  assert.equal(themeConfigOf("not json").mode, "default");
  assert.equal(themeConfigOf(null).mode, "default");
});

test("`#2576 settings-sync-stale-echo`: a choice moved back while its push is in flight stands against that push's answer and its late frame: the latest local choice wins over an older echo", async () => {
  // The Discuss walk's "the cloud read prepared []" (#2175): the reader turned the cloud voice off, a sync pass pushed
  // "device", the reader turned it back on, and the push's answer arrived after: local "agent" equalled the value agreed
  // before the push, so it read as nothing pending, and the stale "device" was applied over the reader's newer choice.
  const KEY = "vibe-talk.voice.read-audio-source";
  const kept = new Map([[KEY, "agent"]]);
  const storage = { getItem: (k) => kept.get(k) ?? null, setItem: (k, v) => kept.set(k, v), removeItem: (k) => kept.delete(k) };
  let held = [{ key: KEY, value: "agent", updated_ms: 7 }];
  let stamp = 7;
  let holdNext = false;
  let release = null;
  const puts = [];
  const applied = [];
  const sync = SETTINGS.createSettingsSync({
    storage,
    clock: { setTimeout: () => {}, clearTimeout: () => {} },
    decoded: async (type, path, options) => {
      if (options?.method === "PUT") {
        puts.push(options.body.set.map((entry) => entry.value));
        for (const entry of [...options.body.seed, ...options.body.set]) {
          stamp += 1;
          held = held.filter((h) => h.key !== entry.key).concat([{ ...entry, updated_ms: stamp }]);
        }
        const answer = { settings: held.map((h) => ({ ...h })) };
        if (holdNext) {
          holdNext = false;
          await new Promise((done) => { release = done; });
        }
        return answer;
      }
      return { settings: held.map((h) => ({ ...h })) };
    },
    token: () => "tok",
    tokenScope: () => "write",
    apply: (key) => applied.push([key, kept.get(key) ?? null]),
    status: () => {},
    landed: () => {},
  });
  sync.forget();
  sync.start();
  sync.setSupported(true);
  await sync.syncOnce();
  assert.deepStrictEqual(sync.agreed(KEY), { value: "agent", updatedMs: 7 }, "the first read did not agree the server's value");
  // The reader turns the cloud voice off; the pass pushes "device", and its answer is held.
  kept.set(KEY, "device");
  holdNext = true;
  const pass = sync.syncOnce();
  for (let i = 0; i < 20 && release === null; i += 1) await Promise.resolve();
  assert.notEqual(release, null, "the push of the reader's choice never went out");
  assert.deepStrictEqual(puts.at(-1), ["device"]);
  // ...and turns it back on while that push is in flight. Then its answer lands, and its frame after it.
  kept.set(KEY, "agent");
  release();
  await pass;
  assert.equal(kept.get(KEY), "agent", "the answer to an older push overwrote the reader's newer choice");
  sync.onFrame({ data: JSON.stringify({ settings: [{ key: KEY, value: "device", updated_ms: stamp }] }) });
  assert.equal(kept.get(KEY), "agent", "the older push's late frame overwrote the reader's newer choice");
  assert.deepStrictEqual(applied.filter(([key]) => key === KEY), [], "the stale value was applied to the page");
  // The newer choice is pushed on the next pass, and the server ends on it.
  await sync.syncOnce();
  assert.deepStrictEqual(puts.at(-1), ["agent"], "the reader's newer choice was not pushed after the stale answer");
  assert.equal(held.find((h) => h.key === KEY).value, "agent");
});

/**
 * `#2576 settings-sync-stale-echo`: a server that stamps writes in arrival order and streams every change to every
 * tab, and tabs on it, each with its own replica. A PUT is taken by the server when sent; its answer (the whole
 * document as the write left it) can be held, and each tab's frames wait until the test delivers them, so a case
 * can put the answers and frames in any order the wire allows.
 */
function settingsWorld() {
  const server = new Map();
  let stamp = 100;
  const tabs = [];
  const flush = () => new Promise((done) => setImmediate(done));
  const doc = () => ({ settings: [...server].map(([key, held]) => ({ key, value: held.value, updated_ms: held.updated_ms })) });
  function write(key, value) {
    stamp += 1;
    server.set(key, { value, updated_ms: stamp });
    return { key, value, updated_ms: stamp };
  }
  /**
   * A page on a device. `kept` shares one device's storage between pages (two tabs, or the page before and after a
   * reload); `load` takes what the page found at load (`#2577`) before `boot`, the sign-in's own writes, runs.
   */
  function tab(name, initial, { kept = new Map(initial), load = false, boot = null, scope = "server-a\ntok", token = "tok" } = {}) {
    const writes = [];
    const timers = [];
    const storage = {
      getItem: (k) => kept.get(k) ?? null,
      setItem: (k, v) => { writes.push(k); kept.set(k, v); },
      removeItem: (k) => { writes.push(k); kept.delete(k); },
    };
    const atLoad = load ? SETTINGS.captureSettingsAtLoad?.(storage) : undefined;
    if (boot) boot(kept);
    const answers = [];
    const frames = [];
    const puts = [];
    const applied = [];
    let holdNext = false;
    const sync = SETTINGS.createSettingsSync({
      storage,
      atLoad,
      recordScope: () => scope,
      clock: { setTimeout: (run, ms) => timers.push(ms), clearTimeout: () => {} },
      decoded: async (type, path, options) => {
        if (options?.method !== "PUT") return doc();
        puts.push(options.body.set.map((entry) => [entry.key, entry.value]));
        const changed = [];
        for (const entry of options.body.seed) if (!server.has(entry.key)) changed.push(write(entry.key, entry.value));
        for (const entry of options.body.set) changed.push(write(entry.key, entry.value));
        const answer = doc();
        if (changed.length > 0) for (const other of tabs) other.frames.push({ data: JSON.stringify({ settings: changed }) });
        if (!holdNext) return answer;
        holdNext = false;
        return new Promise((done) => answers.push(() => done(answer)));
      },
      token: () => token,
      tokenScope: () => "write",
      apply: (key) => applied.push([key, kept.get(key) ?? null]),
      status: () => {},
      landed: () => {},
    });
    const self = {
      name, kept, sync, puts, applied, frames, writes, timers,
      /** Begin a pass; with `held`, its PUT's answer waits for `answer()`. Resolves once the pass has gone as far as it can. */
      async pass(held = false) {
        holdNext = held;
        const running = sync.syncOnce();
        await flush();
        return running;
      },
      async answer() {
        assert.ok(answers.length > 0, `${name}: no answer is held`);
        answers.shift()();
        await flush();
      },
      deliver(count = frames.length) {
        for (let i = 0; i < count; i += 1) sync.onFrame(frames.shift());
      },
    };
    tabs.push(self);
    return self;
  }
  /** A page closed (or reloaded away): it takes no more frames. */
  function retire(gone) {
    tabs.splice(tabs.indexOf(gone), 1);
  }
  return { server, write, tab, retire, flush, tabs };
}

/** The cases of `#2576`'s table, each run once per synced key: `(world, key, A, B, C)`; each returns what must stand. */
const STALE_ECHO_CASES = {
  async "A -> B -> A with B in flight, its answer before its frame"(world, key, A, B) {
    const [tab] = world.tabs;
    tab.kept.set(key, B);
    const pass = tab.pass(true);
    await world.flush();
    tab.kept.set(key, A);
    await tab.answer();
    await pass;
    assert.equal(tab.kept.get(key), A, "the answer to the older push overwrote the newer choice");
    tab.deliver();
    assert.equal(tab.kept.get(key), A, "the older push's frame overwrote the newer choice");
    return A;
  },
  async "A -> B -> A with B in flight, its frame before its answer"(world, key, A, B) {
    const [tab] = world.tabs;
    tab.kept.set(key, B);
    const pass = tab.pass(true);
    await world.flush();
    tab.kept.set(key, A);
    tab.deliver();
    assert.equal(tab.kept.get(key), A, "the older push's frame overwrote the newer choice");
    await tab.answer();
    await pass;
    assert.equal(tab.kept.get(key), A, "the answer to the older push overwrote the newer choice");
    return A;
  },
  async "A -> B -> C with B in flight, answered in order"(world, key, A, B, C) {
    const [tab] = world.tabs;
    tab.kept.set(key, B);
    const pass = tab.pass(true);
    await world.flush();
    tab.kept.set(key, C);
    await tab.answer();
    await pass;
    tab.deliver();
    assert.equal(tab.kept.get(key), C, "B's answer or frame overwrote the newer C");
    await tab.pass();
    tab.deliver();
    assert.equal(tab.kept.get(key), C, "C's own answer or frame moved it");
    return C;
  },
  async "A -> B -> C with B in flight, C answered before B's late frame"(world, key, A, B, C) {
    const [tab] = world.tabs;
    tab.kept.set(key, B);
    const pass = tab.pass(true);
    await world.flush();
    tab.kept.set(key, C);
    await tab.answer();
    await pass;
    await tab.pass();
    assert.deepStrictEqual(tab.puts.at(-1), [[key, C]], "the next pass did not push C");
    assert.equal(tab.kept.get(key), C, "C's answer moved it");
    tab.deliver();
    assert.equal(tab.kept.get(key), C, "B's late frame, after C's answer, overwrote C");
    return C;
  },
  async "a frame carrying the value agreed before the push, met during the push"(world, key, A, B) {
    const [tab] = world.tabs;
    const before = tab.sync.agreed(key);
    tab.kept.set(key, B);
    const pass = tab.pass(true);
    await world.flush();
    tab.frames.unshift({ data: JSON.stringify({ settings: [{ key, value: before.value, updated_ms: before.updatedMs }] }) });
    tab.deliver(1);
    assert.equal(tab.kept.get(key), B, "a frame of the old value overwrote the change on its way");
    await tab.answer();
    await pass;
    tab.deliver();
    assert.equal(tab.kept.get(key), B, "the push's own answer or frame moved it");
    return B;
  },
  async "two tabs: the other tab's newer change, met in a frame after our own echo during our push, wins at once"(world, key, A, B, C) {
    const [mine, other] = world.tabs;
    mine.kept.set(key, B);
    const pass = mine.pass(true);
    await world.flush();
    other.deliver();
    other.kept.set(key, C);
    await other.pass();
    mine.deliver();
    assert.equal(mine.kept.get(key), C, "the newer change after our echo was held back");
    await mine.answer();
    await pass;
    assert.equal(mine.kept.get(key), C, "our older answer overwrote the other tab's newer change");
    return C;
  },
  async "two tabs: the other tab's newer change, met in a frame during our push with our echo missed, wins once our push is answered"(world, key, A, B, C) {
    // A stream that subscribed after our write, or lagged past it, carries the other tab's change and not our echo.
    const [mine, other] = world.tabs;
    mine.kept.set(key, B);
    const pass = mine.pass(true);
    await world.flush();
    other.deliver();
    other.kept.set(key, C);
    await other.pass();
    mine.frames.shift();
    mine.deliver();
    assert.equal(mine.kept.get(key), B, "a frame applied over our push before its answer said where it stood");
    await mine.answer();
    await pass;
    assert.equal(mine.kept.get(key), C, "our answer did not let the other tab's newer change in");
    return C;
  },
  async "two tabs: the other tab's newer change, met on one stream before our echo on the other, wins once our push is answered"(world, key, A, B, C) {
    // Both live streams carry settings frames, each in order, but nothing orders one stream against the other.
    const [mine, other] = world.tabs;
    mine.kept.set(key, B);
    const pass = mine.pass(true);
    await world.flush();
    other.deliver();
    other.kept.set(key, C);
    await other.pass();
    mine.frames.reverse();
    mine.deliver();
    assert.equal(mine.kept.get(key), B, "a frame applied over our push before its answer said where it stood");
    await mine.answer();
    await pass;
    assert.equal(mine.kept.get(key), C, "our answer did not let the other tab's newer change in");
    return C;
  },
  async "two tabs: the other tab's change, taken before our push, loses to it"(world, key, A, B, C) {
    const [mine, other] = world.tabs;
    other.kept.set(key, C);
    await other.pass();
    mine.kept.set(key, B);
    const pass = mine.pass(true);
    await world.flush();
    mine.deliver();
    assert.equal(mine.kept.get(key), B, "the older change from the other tab overwrote ours on its way");
    await mine.answer();
    await pass;
    assert.equal(mine.kept.get(key), B, "the answer gave our value up to an older one");
    return B;
  },
  async "two tabs: the other tab's newer change, met after our push is answered, wins"(world, key, A, B, C) {
    const [mine, other] = world.tabs;
    mine.kept.set(key, B);
    const pass = mine.pass(true);
    await world.flush();
    other.deliver();
    other.kept.set(key, C);
    await other.pass();
    await mine.answer();
    await pass;
    mine.deliver();
    assert.equal(mine.kept.get(key), C, "the other tab's newer change was not applied");
    return C;
  },
};

test("`#2576 settings-sync-stale-echo`: for every synced key, the latest choice wins over an older echo, whatever the order of answers and frames, and nothing is left pending", async (t) => {
  for (const [name, run] of Object.entries(STALE_ECHO_CASES)) {
    await t.test(name, async () => {
      const failed = [];
      for (const key of SETTINGS.SYNCED_SETTING_KEYS) {
        const [A, B, C] = ["a", "b", "c"].map((letter) => `${letter}:${key}`);
        try {
          const world = settingsWorld();
          world.write(key, A);
          const tabs = [world.tab("mine", [[key, A]]), world.tab("other", [[key, A]])];
          for (const tab of tabs) {
            tab.sync.forget();
            tab.sync.start();
            tab.sync.setSupported(true);
            await tab.pass();
            assert.deepStrictEqual(tab.puts, [], `${tab.name}: the first read pushed`);
            assert.equal(tab.sync.agreed(key)?.value, A, `${tab.name}: the first read did not agree`);
          }
          const wins = await run(world, key, A, B, C);
          // Quiet the wire: every tab passes and takes its frames until no pass pushes anything.
          for (let round = 0; round < 4; round += 1) for (const tab of tabs) { await tab.pass(); tab.deliver(); }
          const held = world.server.get(key)?.value;
          assert.equal(held, wins, `the server ends at ${held}, not ${wins}`);
          for (const tab of tabs) {
            // No stuck pending: the replica, the archive and the server agree, and a pass has nothing to push.
            assert.equal(tab.kept.get(key), held, `${tab.name}: ends at ${tab.kept.get(key)}, the server at ${held}`);
            assert.equal(tab.sync.agreed(key)?.value, held, `${tab.name}: the archive ends at ${tab.sync.agreed(key)?.value}`);
            const pushes = tab.puts.length;
            await tab.pass();
            assert.equal(tab.puts.length, pushes, `${tab.name}: a quiet pass still pushed ${JSON.stringify(tab.puts.at(-1))}`);
            assert.ok(tab.applied.every(([k, value]) => k !== key || value !== null), `${tab.name}: a value was dropped`);
          }
        } catch (error) {
          failed.push(`${key}: ${error.message.split("\n")[0]}`);
        }
      }
      assert.deepStrictEqual(failed, [], `${failed.length} of ${SETTINGS.SYNCED_SETTING_KEYS.length} keys:\n${failed.slice(0, 3).join("\n")}`);
    });
  }
});

test("`#2576 settings-sync-stale-echo`: for every synced key, a seed another device beat this one to replaces the local copy it outraced, and is not pushed over", async () => {
  const failed = [];
  for (const key of SETTINGS.SYNCED_SETTING_KEYS) {
    const [A, C] = ["a", "c"].map((letter) => `${letter}:${key}`);
    try {
      const world = settingsWorld();
      const mine = world.tab("mine", [[key, A]]);
      mine.sync.forget();
      mine.sync.start();
      mine.sync.setSupported(true);
      // The first read finds nothing held; another device's choice lands before this one's seed does.
      const read = mine.sync.syncOnce();
      world.write(key, C);
      await read;
      await world.flush();
      assert.equal(world.server.get(key)?.value, C, "the seed moved the other device's choice");
      assert.equal(mine.kept.get(key), C, `the local copy ${mine.kept.get(key)} stood against the other device's choice`);
      const pushes = mine.puts.length;
      await mine.pass();
      assert.equal(mine.puts.length, pushes, `the next pass pushed ${JSON.stringify(mine.puts.at(-1))} over it`);
      assert.equal(world.server.get(key)?.value, C, "the other device's choice was overwritten");
    } catch (error) {
      failed.push(`${key}: ${error.message.split("\n")[0]}`);
    }
  }
  assert.deepStrictEqual(failed, [], `${failed.length} of ${SETTINGS.SYNCED_SETTING_KEYS.length} keys:\n${failed.slice(0, 3).join("\n")}`);
});

/** `#2577 settings-reload-loses-change`: where this device records what it last agreed with the server. */
const RECORD_KEY = "vibe-talk.settings-sync.record";

/** A fresh load of the page on a device: what it found is taken at load, the sign-in proves the token, the first read lands. */
async function loadPage(world, name, kept, options = {}) {
  const page = world.tab(name, [], { kept, load: true, ...options });
  page.sync.start();
  page.sync.setSupported(true);
  await page.pass();
  return page;
}

/** Quiet the wire, then every page agrees with the server on `key` and a pass has nothing to push. */
async function settledOn(world, key) {
  for (let round = 0; round < 4; round += 1) for (const page of world.tabs) { await page.pass(); page.deliver(); }
  const held = world.server.get(key)?.value;
  for (const page of world.tabs) {
    assert.equal(page.kept.get(key), held, `${page.name}: ends at ${page.kept.get(key)}, the server at ${held}`);
    assert.equal(page.sync.agreed(key)?.value, held, `${page.name}: the archive ends at ${page.sync.agreed(key)?.value}`);
    const pushes = page.puts.length;
    await page.pass();
    assert.equal(page.puts.length, pushes, `${page.name}: a quiet pass still pushed ${JSON.stringify(page.puts.at(-1))}`);
  }
  return held;
}

const frameOf = (entry) => ({ data: JSON.stringify({ settings: [entry] }) });
const recordOf = (kept) => { try { return JSON.parse(kept.get(RECORD_KEY)); } catch (_error) { return null; } };

/** The cases of `#2577`'s table, each run once per synced key: `(world, key, other, A, B, C)`; each returns what must stand. */
const RELOAD_CASES = {
  async "a change made less than one pass before a reload stands after it, and the next pass pushes it"(world, key, other, A, B) {
    const device = new Map([[key, A]]);
    const before = await loadPage(world, "before", device);
    before.kept.set(key, B);
    world.retire(before);
    const after = await loadPage(world, "after", device);
    assert.equal(device.get(key), B, "the first read after the reload put the server's older value back");
    await after.pass();
    assert.deepStrictEqual(after.puts.at(-1), [[key, B]], "the next pass did not push the change");
    return B;
  },
  async "a newer write from another device made before the reload wins over the change"(world, key, other, A, B, C) {
    const device = new Map([[key, A]]);
    const before = await loadPage(world, "before", device);
    before.kept.set(key, B);
    world.retire(before);
    world.write(key, C);
    await loadPage(world, "after", device);
    assert.equal(device.get(key), C, "a change older than another device's write was kept over it");
    return C;
  },
  async "a value the sign-in rewrites as the page loads is not a change, and is not pushed"(world, key, other, A) {
    const device = new Map([[key, A]]);
    const before = await loadPage(world, "before", device);
    world.retire(before);
    const after = await loadPage(world, "after", device, { boot: (kept) => kept.set(key, `${A}:as-this-page-reads-it`) });
    assert.deepStrictEqual(after.puts, [], "the sign-in's own rewrite was pushed as a change");
    assert.equal(world.server.get(key)?.value, A, "the server's value moved because a page loaded");
    return A;
  },
  async "a record from another server is ignored and cleared"(world, key, other, A, B) {
    const device = new Map([[key, A]]);
    const before = await loadPage(world, "before", device, { scope: "server-a\ntok" });
    const old = recordOf(device);
    assert.ok(old !== null && typeof old.scope === "string", "no record was kept");
    before.kept.set(key, B);
    world.retire(before);
    await loadPage(world, "after", device, { scope: "server-b\ntok" });
    assert.equal(device.get(key), A, "another server's record was applied");
    assert.notEqual(recordOf(device)?.scope, old.scope, "another server's record was not cleared");
    return A;
  },
  async "a record kept under another token is ignored and cleared"(world, key, other, A, B) {
    const device = new Map([[key, A]]);
    const before = await loadPage(world, "before", device, { scope: "server-a\ntok", token: "tok" });
    const old = recordOf(device);
    assert.ok(old !== null, "no record was kept");
    before.kept.set(key, B);
    world.retire(before);
    await loadPage(world, "after", device, { scope: "server-a\ntok2", token: "tok2" });
    assert.equal(device.get(key), A, "another token's record was applied");
    assert.notEqual(recordOf(device)?.scope, old.scope, "another token's record was not cleared");
    return A;
  },
  async "signing out clears the record at once"(world, key, other, A) {
    const device = new Map([[key, A]]);
    const page = await loadPage(world, "page", device);
    assert.ok(recordOf(device) !== null, "no record was kept");
    page.sync.forget();
    assert.equal(device.has(RECORD_KEY), false, "the record outlived the sign-out");
    world.retire(page);
    await loadPage(world, "again", device);
    return A;
  },
  async "a record from an older page, or an unreadable one, is ignored and cleared"(world, key, other, A, B) {
    const device = new Map([[key, A]]);
    const before = await loadPage(world, "before", device);
    before.kept.set(key, B);
    world.retire(before);
    device.set(RECORD_KEY, JSON.stringify({ v: 0, keys: {} }).slice(0, 9));
    await loadPage(world, "after", device);
    assert.equal(device.get(key), A, "an unreadable record was applied");
    assert.equal(recordOf(device)?.v, 1, "the unreadable record was not replaced");
    return A;
  },
  async "two tabs: another key's frame makes one tab write the record while the other holds a change; the other reloads and its change stands"(world, key, other, A, B) {
    const device = new Map([[key, A], [other, "o1"]]);
    const x = await loadPage(world, "x", device);
    const y = await loadPage(world, "y", device);
    y.kept.set(key, B);
    const writes = x.writes.filter((k) => k === RECORD_KEY).length;
    x.frames.push(frameOf(world.write(other, "o2")));
    x.deliver();
    assert.ok(x.writes.filter((k) => k === RECORD_KEY).length > writes, "taking a frame did not write the record");
    world.retire(y);
    await loadPage(world, "y-again", device);
    assert.equal(device.get(key), B, "the change the other tab held was lost to the reload");
    return B;
  },
  async "two tabs: a third device's newer write reaches one tab while the other holds a change; the other reloads and its change stands, as it would have in the page"(world, key, other, A, B, C) {
    const device = new Map([[key, A], [other, "o1"]]);
    const x = await loadPage(world, "x", device);
    const y = await loadPage(world, "y", device);
    y.kept.set(key, B);
    x.frames.push(frameOf(world.write(key, C)));
    x.deliver();
    assert.equal(device.get(key), B, "the tab holding no change of its own applied the newer write over the shared change");
    world.retire(y);
    await loadPage(world, "y-again", device);
    assert.equal(device.get(key), B, "the reload lost a change the page would have pushed after the newer write");
    return B;
  },
  async "two tabs: a tab with an older view writes the record after the other agreed a newer value; the other's next change still stands across a reload"(world, key, other, A, B, C) {
    const device = new Map([[key, A], [other, "o1"]]);
    const x = await loadPage(world, "x", device);
    const y = await loadPage(world, "y", device);
    y.kept.set(key, B);
    await y.pass();
    assert.equal(world.server.get(key)?.value, B, "the change was not pushed");
    y.kept.set(key, C);
    x.frames.length = 0;
    x.frames.push(frameOf(world.write(other, "o2")));
    x.deliver();
    world.retire(y);
    await loadPage(world, "y-again", device);
    assert.equal(device.get(key), C, "the older tab's record put the newer agreement back, and the change was lost");
    return C;
  },
};

test("`#2577 settings-reload-loses-change`: for every synced key, a change made just before a reload stands across it, unless a newer write landed first; the record is scoped, cleared and shared safely between tabs", async (t) => {
  for (const [name, run] of Object.entries(RELOAD_CASES)) {
    await t.test(name, async () => {
      const failed = [];
      for (const key of SETTINGS.SYNCED_SETTING_KEYS) {
        const other = SETTINGS.SYNCED_SETTING_KEYS.find((one) => one !== key);
        const [A, B, C] = ["a", "b", "c"].map((letter) => `${letter}:${key}`);
        try {
          const world = settingsWorld();
          world.write(key, A);
          world.write(other, "o1");
          const wins = await run(world, key, other, A, B, C);
          const held = await settledOn(world, key);
          assert.equal(held, wins, `the server ends at ${held}, not ${wins}`);
        } catch (error) {
          failed.push(`${key}: ${error.message.split("\n")[0]}`);
        }
      }
      assert.deepStrictEqual(failed, [], `${failed.length} of ${SETTINGS.SYNCED_SETTING_KEYS.length} keys:\n${failed.slice(0, 3).join("\n")}`);
    });
  }
});

test("`#2577 settings-reload-loses-change`: the record is written with the archive and never on its own: no write on a quiet pass, one with a frame, and no timer", async () => {
  const KEY = SETTINGS.SYNCED_SETTING_KEYS[0];
  const world = settingsWorld();
  world.write(KEY, "a");
  const page = await loadPage(world, "page", new Map([[KEY, "a"]]));
  const recordWrites = () => page.writes.filter((k) => k === RECORD_KEY).length;
  assert.ok(recordWrites() >= 1, "the first read did not write the record");
  const before = recordWrites();
  await page.pass();
  assert.equal(recordWrites(), before, "a quiet pass wrote the record");
  page.frames.push(frameOf(world.write(KEY, "b")));
  page.deliver();
  assert.equal(recordWrites(), before + 1, "a frame did not write the record exactly once");
  assert.deepStrictEqual(page.timers, [], "the record set a timer");
});

test("`#2720 vibe-talk-summaries-banner-dismiss`: a summariser warning's identity is its class and kind, not its volatile words", () => {
  const identity = SETTINGS.summarizerWarningIdentity;
  assert.equal(identity("thread names delayed: rate limit"), "rate-limit");
  assert.equal(identity("thread names delayed: Slack rate limit"), "rate-limit", "an older server's wording still classifies");
  assert.equal(
    identity("thread names delayed: 3 threads unnamed, naming paused on 1 channels"),
    "thread-names-starved",
  );
  assert.equal(
    identity("thread names delayed: 9 threads unnamed, naming paused on 5 channels"),
    "thread-names-starved",
    "changed counts changed the identity, so the same failure would re-open a dismissed banner",
  );
  assert.equal(
    identity("using muse-spark-1.4-internal for message: small-elk-internal failed: gateway refused"),
    "fallback:message",
  );
  assert.equal(
    identity("summaries degraded for message: small-elk-internal failed: gateway refused"),
    "degraded:message",
  );
  assert.equal(identity("summaries degraded for thread_name: a failed: b"), "degraded:thread_name");
  assert.notEqual(
    identity("summaries degraded for message: x failed: y"),
    identity("using z for message: x failed: y"),
    "degraded and fallback for one kind share an identity, so a new failure would stay dismissed",
  );
  assert.equal(identity("some new words entirely"), "other:some new words entirely");
});

test("`#2720 vibe-talk-summaries-banner-dismiss`: the banner decision shows, holds, re-shows and clears", () => {
  const decide = SETTINGS.healthBannerDecision;
  const degraded = "summaries degraded for message: small-elk-internal failed: gateway refused";
  const dismissed = SETTINGS.summarizerWarningIdentity(degraded);
  // Nothing dismissed: the banner shows, no marker, nothing to clear.
  assert.deepStrictEqual(decide(degraded, null), { showBanner: true, showMarker: false, clearDismissal: false });
  // The same failure: hidden, marker stands in, dismissal kept.
  assert.deepStrictEqual(decide(degraded, dismissed), { showBanner: false, showMarker: true, clearDismissal: false });
  // The same class with volatile words moved: still the same failure.
  assert.deepStrictEqual(
    decide("thread names delayed: 9 threads unnamed, naming paused on 5 channels", "thread-names-starved"),
    { showBanner: false, showMarker: true, clearDismissal: false },
  );
  // A new failure: shows, and the stale dismissal is cleared.
  assert.deepStrictEqual(
    decide("using muse-spark-1.4-internal for message: small-elk-internal failed: gateway refused", dismissed),
    { showBanner: true, showMarker: false, clearDismissal: true },
  );
  // One full healthy refresh: everything hides and the dismissal clears, so a recurrence shows.
  assert.deepStrictEqual(decide("", dismissed), { showBanner: false, showMarker: false, clearDismissal: true });
  assert.deepStrictEqual(decide("", null), { showBanner: false, showMarker: false, clearDismissal: false });
  // The dismissal is one of the synced owner settings, so phone and desktop agree.
  assert.equal(SETTINGS.SUMMARIZER_BANNER_DISMISSED_KEY, "vibe-talk.voice.summarizer-banner-dismissed");
  assert.ok(
    SETTINGS.SYNCED_SETTING_KEYS.includes(SETTINGS.SUMMARIZER_BANNER_DISMISSED_KEY),
    "the dismissal key is not among the synced settings",
  );
});
