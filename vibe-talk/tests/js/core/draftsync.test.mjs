// Tests for synced composer drafts (`#1840 vibe-talk-draft-sync-across-devices`):
// the module built as the page build builds it, two fake devices over one fake
// server, an injected timer — no wall-clock anywhere.

import { test } from "node:test";
import assert from "node:assert/strict";

import { moduleForTests } from "../../../web/build.mjs";

const OUTBOX = await moduleForTests("src/core/outbox/index.ts");
const {
  createDraftSync,
  decideDraftOffer,
  draftAgeWords,
  DRAFT_AUTOSYNC_IDLE_MS,
} = OUTBOX;

/** One fake server: the drafts routes over a map, as the Rust store keeps them. */
function fakeServer() {
  const rows = new Map();
  const idOf = (channel, thread, scope) => `${channel}\n${thread}\n${scope}`;
  return {
    rows,
    transport: {
      async getDrafts(channel) {
        return {
          drafts: [...rows.values()].filter((row) => row.channel_id === channel),
        };
      },
      async putDraft(channel, body) {
        const key = idOf(channel, body.thread_id ?? "", body.scope);
        const previous = rows.get(key) ?? null;
        if (!body.text.trim()) {
          rows.delete(key);
          return { draft: null, replaced: previous };
        }
        const draft = {
          channel_id: channel,
          thread_id: body.thread_id ?? "",
          scope: body.scope,
          text: body.text,
          ...(body.mentions?.length ? { mentions: body.mentions } : {}),
          device_id: body.device_id,
          device_label: body.device_label,
          updated_ms: (previous?.updated_ms ?? 0) + 1,
          version: (previous?.version ?? 0) + 1,
        };
        rows.set(key, draft);
        return {
          draft,
          replaced: previous && previous.text !== body.text ? previous : null,
        };
      },
      async deleteDraft(channel, body) {
        rows.delete(idOf(channel, body.thread_id ?? "", body.scope));
        return {};
      },
    },
  };
}

/** A device: a sync with a hand-driven timer queue over the shared server. */
function fakeDevice(server, deviceId, label, autosync = true) {
  const timers = new Map();
  let nextHandle = 0;
  const saved = [];
  // `#3469` fold: the device's credential, moved by a test as a forget moves it.
  const credential = { generation: 0, live: true };
  const sync = createDraftSync({
    captureCredential: () => {
      const generation = credential.generation;
      return () => credential.live && credential.generation === generation;
    },
    transport: server.transport,
    deviceId: () => deviceId,
    deviceLabel: () => label,
    autosync: () => autosync,
    schedule(run, ms) {
      const handle = (nextHandle += 1);
      timers.set(handle, { run, ms });
      return handle;
    },
    cancel(handle) {
      timers.delete(handle);
    },
    onSaved(key, replaced) {
      saved.push({ key, replaced });
    },
  });
  return {
    sync,
    saved,
    timers,
    credential,
    runTimers() {
      const due = [...timers.values()];
      timers.clear();
      for (const timer of due) timer.run();
    },
  };
}

const KEY = { channel: "c1", thread: "", scope: "main" };

test("#1840: a draft typed on device A is the continue offer on device B, and sending clears it", async () => {
  const server = fakeServer();
  const phone = fakeDevice(server, "device-a", "phone");
  const laptop = fakeDevice(server, "device-b", "laptop");
  // A types and sits idle; nothing syncs before the idle wait runs out.
  phone.sync.noteTyped(KEY, "a long half-written message");
  assert.equal(server.rows.size, 0);
  assert.equal([...phone.timers.values()][0].ms, DRAFT_AUTOSYNC_IDLE_MS);
  phone.runTimers();
  await new Promise((resolve) => setImmediate(resolve));
  assert.equal(server.rows.size, 1);
  assert.deepEqual(phone.saved.length, 1);
  // B opens the channel: the words arrive as an offer beside its empty box.
  const drafts = await laptop.sync.fetchChannel("c1");
  assert.equal(drafts.length, 1);
  const decision = decideDraftOffer(drafts[0], "", "device-b");
  assert.equal(decision.kind, "adopt");
  assert.equal(decision.draft.text, "a long half-written message");
  assert.equal(decision.draft.device_label, "phone");
  // B sends: the server copy goes with the send.
  await laptop.sync.clear(KEY);
  assert.equal(server.rows.size, 0);
  assert.deepEqual(await laptop.sync.fetchChannel("c1"), []);
});

test("#1840: two devices editing never silently lose words", async () => {
  const server = fakeServer();
  const phone = fakeDevice(server, "device-a", "phone");
  await phone.sync.saveNow(KEY, "words from the phone");
  const remote = (await phone.sync.fetchChannel("c1"))[0];
  // The laptop holds different unsent words: an offer, never an overwrite.
  assert.equal(decideDraftOffer(remote, "my own half sentence", "device-b").kind, "offer");
  // Its own echo and identical words are nothing at all.
  assert.equal(decideDraftOffer(remote, "words from the phone", "device-b").kind, "none");
  assert.equal(decideDraftOffer(remote, "", "device-a").kind, "none");
  // The offer's age reads off the server stamp.
  assert.equal(draftAgeWords(0, 3 * 60000), "3 min ago");
});

test("#1840: auto-sync off still saves by button, and a failed sync retries", async () => {
  const server = fakeServer();
  const quiet = fakeDevice(server, "device-a", "phone", false);
  quiet.sync.noteTyped(KEY, "typed with auto-sync off");
  quiet.runTimers();
  await new Promise((resolve) => setImmediate(resolve));
  assert.equal(server.rows.size, 0, "idle typing did not sync");
  await quiet.sync.saveNow(KEY, "typed with auto-sync off");
  assert.equal(server.rows.size, 1, "the button synced at once");
  // A refused write keeps the latest words for the next flush.
  const realPut = server.transport.putDraft;
  server.transport.putDraft = () => Promise.reject(new Error("offline"));
  await quiet.sync.saveNow(KEY, "newer words while offline");
  server.transport.putDraft = realPut;
  await quiet.sync.flushPending();
  const held = (await quiet.sync.fetchChannel("c1"))[0];
  assert.equal(held.text, "newer words while offline");
});

test("#2859: mention picks ride with the synced draft, and a refused sync keeps them", async () => {
  const server = fakeServer();
  const phone = fakeDevice(server, "device-a", "phone");
  const laptop = fakeDevice(server, "device-b", "laptop");
  const picks = [{ id: "U1", name: "Ada Lovelace" }, { id: "U2", name: "Bo" }];
  phone.sync.noteTyped(KEY, "ask @Ada Lovelace and @Bo", picks);
  phone.runTimers();
  await new Promise((resolve) => setImmediate(resolve));
  const offered = (await laptop.sync.fetchChannel("c1"))[0];
  assert.equal(offered.text, "ask @Ada Lovelace and @Bo");
  assert.deepStrictEqual(offered.mentions, picks, "the picks did not reach the other device");
  // Newer words with no picks replace both.
  await phone.sync.saveNow(KEY, "plain words now", []);
  const plain = (await laptop.sync.fetchChannel("c1"))[0];
  assert.equal(plain.text, "plain words now");
  assert.deepStrictEqual(plain.mentions ?? [], [], "stale picks survived a plainer draft");
  // A refused write keeps the picks for the retry, latest only.
  const realPut = server.transport.putDraft;
  server.transport.putDraft = () => Promise.reject(new Error("offline"));
  await phone.sync.saveNow(KEY, "ask @Bo again", [{ id: "U2", name: "Bo" }]);
  server.transport.putDraft = realPut;
  await phone.sync.flushPending();
  const retried = (await laptop.sync.fetchChannel("c1"))[0];
  assert.equal(retried.text, "ask @Bo again");
  assert.deepStrictEqual(retried.mentions, [{ id: "U2", name: "Bo" }], "the retry lost the picks");
});

test("#3469 fold: pending draft words don't cross a credential, however the sync was waiting", async () => {
  let generation = 0;
  let live = true;
  const puts = [];
  const saved = [];
  const timers = new Map();
  let next = 0;
  let hold = null;
  let failing = false;
  const sync = createDraftSync({
    captureCredential: () => { const at = generation; return () => live && generation === at; },
    transport: {
      getDrafts: async () => ({ drafts: [] }),
      putDraft: async (channel, body) => {
        puts.push([channel, body.text, generation]);
        if (hold) await hold;
        if (failing) throw new Error("draft sync is not available yet");
        return { draft: null, replaced: null };
      },
      deleteDraft: async (channel, body) => { puts.push([channel, "DELETE", generation]); return {}; },
    },
    deviceId: () => "device-a", deviceLabel: () => "phone", autosync: () => true,
    schedule: (run, ms) => { timers.set(++next, run); return next; },
    cancel: (handle) => timers.delete(handle),
    onSaved: () => saved.push("saved"),
  });
  const key = (channel) => ({ channel, thread: "", scope: "main" });

  // A debounce the forget cancels, and typing again under the replacement.
  sync.noteTyped(key("c1"), "typed under the first token");
  generation += 1;
  sync.forget();
  assert.equal(timers.size, 0, "the forget left a debounce armed");
  await sync.flushPending();
  assert.deepStrictEqual(puts, [], "a pending sync crossed the credential");
  sync.noteTyped(key("c1"), "typed under the first token");
  for (const run of [...timers.values()]) run();
  await new Promise((resolve) => setImmediate(resolve));
  assert.deepStrictEqual(puts, [["c1", "typed under the first token", 1]],
    "typing again didn't sync the same words under the replacement");

  // A flush walking its snapshot: the first sync is held on the wire, the
  // credential goes, and the second entry isn't sent when the first lands.
  puts.length = 0; saved.length = 0;
  let release;
  hold = new Promise((resolve) => { release = resolve; });
  sync.noteTyped(key("c2"), "first in the flush");
  sync.noteTyped(key("c3"), "second in the flush");
  for (const handle of [...timers.keys()]) timers.delete(handle);
  const flushing = sync.flushPending();
  await new Promise((resolve) => setImmediate(resolve));
  generation += 1;
  sync.forget();
  release();
  await flushing;
  assert.deepStrictEqual(puts.map((one) => one[0]), ["c2"],
    "the flush's snapshot sent an entry the forget had emptied");
  assert.deepStrictEqual(saved, [], "a stale landing said the draft was saved");
  hold = null;

  // The transport gate's trap: the config is unapplied, the sync throws, and
  // the catch mustn't keep the words for the next online flush.
  puts.length = 0;
  failing = true;
  sync.noteTyped(key("c4"), "kept by a catch-all once");
  generation += 1;
  await sync.flushPending();
  failing = false;
  await sync.flushPending();
  assert.deepStrictEqual(puts, [], "words a failed sync kept went out under the replacement");

  // A failure that lands after the credential went, rather than before it.
  let releaseFailure;
  hold = new Promise((resolve) => { releaseFailure = resolve; });
  failing = true;
  const saving = sync.saveNow(key("c5"), "in flight when it went");
  await new Promise((resolve) => setImmediate(resolve));
  generation += 1;
  sync.forget();
  releaseFailure();
  await saving;
  hold = null; failing = false; puts.length = 0;
  await sync.flushPending();
  assert.deepStrictEqual(puts, [], "an in-flight failure put itself back as pending");

  // Nowhere to land: no pending words, no Save, and no DELETE either.
  live = false;
  sync.noteTyped(key("c6"), "typed with no token");
  await sync.saveNow(key("c6"), "typed with no token");
  await sync.clear(key("c6"));
  live = true;
  await sync.flushPending();
  assert.deepStrictEqual(puts, [], "a draft with nowhere to land was sent anyway");
});

test("#3469 fold: a sync cleared while it was on the wire doesn't put its words back", async () => {
  const server = fakeServer();
  const phone = fakeDevice(server, "device-a", "phone");
  const puts = [];
  let release;
  let answer;
  server.transport.putDraft = async (channel, body) => {
    puts.push([channel, body.text]);
    await new Promise((resolve) => { release = resolve; });
    if (answer === "fail") throw new Error("offline");
    return { draft: null, replaced: null };
  };

  // Sent while its sync was in flight, and the sync then failed. The catch
  // used to read a missing pending entry as room to keep the words, and the
  // next online flush PUT a draft the reader had already sent.
  answer = "fail";
  const failing = phone.sync.saveNow(KEY, "words the reader then sent");
  await new Promise((resolve) => setImmediate(resolve));
  assert.deepStrictEqual(puts, [["c1", "words the reader then sent"]], "fixture: nothing was on the wire");
  await phone.sync.clear(KEY);
  release();
  await failing;
  await phone.sync.flushPending();
  assert.equal(puts.length, 1, "the cleared draft was put back as pending and sent again");
  assert.equal(server.rows.size, 0);

  // The same clear, with the sync landing instead: nothing says "saved"
  // over words that went. What the server took first is the wire's business,
  // named where the sync lands.
  answer = "land";
  const landing = phone.sync.saveNow(KEY, "discarded while saving");
  await new Promise((resolve) => setImmediate(resolve));
  await phone.sync.clear(KEY);
  release();
  await landing;
  await phone.sync.flushPending();
  assert.deepStrictEqual(phone.saved, [], "a cleared draft was reported saved");
  assert.equal(puts.length, 2, "the landing left something pending to flush");
});
