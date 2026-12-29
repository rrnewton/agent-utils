// Tests for web/src/view/voice/watchframe.ts on its own (`#624 voice-page-modularity`):
// what one frame of the stream of every channel means — a reset, settings, a message for
// the call, and the page's own send settling. The page over the same factory is in
// ../page/.

import { test } from "node:test";
import assert from "node:assert/strict";

import { moduleForTests } from "../../../web/build.mjs";

const VOICE = await moduleForTests("src/view/voice/index.ts");
const OUTBOX = await moduleForTests("src/core/outbox/index.ts");

function makeFrames() {
  const calls = [];
  const state = { canSend: true, relay: "on", resumed: false };
  const owner = VOICE.createWatchFrame({
    watchAll: () => ({
      start: () => calls.push("start"),
      stop: () => calls.push("stop"),
      resumed: () => state.resumed,
    }),
    refreshServerSettings: async () => { calls.push("refreshSettings"); },
    voiceCall: () => ({
      canSendText: () => state.canSend,
      reportUnrelayed: (ids, why) => calls.push(["unrelayed", ids, why]),
      relayToAgent: (message, selfPosted, replayed, options) =>
        calls.push(["relay", message.id, selfPosted, replayed, options]),
    }),
    relayMode: () => state.relay,
    onSettingsFrame: () => calls.push("settings"),
    onSummariesHealthEvent: (event) => calls.push(["summariesHealth", event.overall]),
    noteSelfAuthor: (id) => calls.push(["selfAuthor", id]),
    settleFromServer: (key) => calls.push(["settle", key]),
  });
  return { owner, calls, state };
}

const messageFrame = (extra = {}) => ({
  event: "message",
  data: JSON.stringify({
    message: { id: "m1", channel_id: "c1", author: "Ann", author_id: "a1", author_is_bot: false, content: "hi", timestamp: "2026-01-01T00:00:00Z", spoken_time: "midnight", reply_to: null },
    self_posted: false, replayed: false, from_tail: false, untrusted_content_notice: "untrusted", ...extra,
  }),
});

test("start and stop follow the stream handed in", () => {
  const { owner, calls } = makeFrames();
  owner.startWatchAll();
  owner.stopWatchAll();
  assert.deepEqual(calls, ["start", "stop"]);
});

test("a reset refreshes settings and reports the gap to a call that can hear it", () => {
  const { owner, calls, state } = makeFrames();
  assert.equal(owner.onWatchAllFrame({ event: "reset", data: "" }), "reset");
  assert.deepEqual(calls, ["refreshSettings", ["unrelayed", [], "gap"]]);
  calls.length = 0;
  state.relay = "off";
  assert.equal(owner.onWatchAllFrame({ event: "reset", data: "" }), "reset");
  assert.deepEqual(calls, ["refreshSettings"], "with relay off nothing is reported");
  assert.equal(owner.onWatchAllFrame({ event: "settings", data: "" }), undefined);
  assert.deepEqual(calls, ["refreshSettings", "settings"]);
});

test("a summaries_health frame reaches the health owner; junk is dropped", () => {
  // `#2722` (liaison 1756): the watch-all stream is the only stream a page
  // with no channel open has, so the standing rides it too.
  const { owner, calls } = makeFrames();
  owner.onWatchAllFrame({
    event: "summaries_health",
    data: JSON.stringify({ overall: "degraded", headline: "summaries degraded" }),
  });
  owner.onWatchAllFrame({ event: "summaries_health", data: "not json" });
  owner.onWatchAllFrame({ event: "summaries_health", data: "{}" });
  assert.deepEqual(calls, [["summariesHealth", "degraded"]]);
});

test("a message frame is relayed with its tail and resume marks; junk is dropped", () => {
  const { owner, calls, state } = makeFrames();
  state.resumed = true;
  assert.equal(owner.onWatchAllFrame(messageFrame({ from_tail: true })), undefined);
  assert.deepEqual(calls, [["relay", "m1", false, false, { fromTail: true, resumed: true }]]);
  calls.length = 0;
  owner.onWatchAllFrame(messageFrame({ self_posted: true, client_key: "k1" }));
  assert.deepEqual(calls, [
    ["selfAuthor", "a1"], ["settle", "k1"],
    ["relay", "m1", true, false, { fromTail: false, resumed: true }],
  ], "the page's own send settles before it is relayed");
  calls.length = 0;
  owner.onWatchAllFrame({ event: "message", data: "not json" });
  owner.onWatchAllFrame({ event: "message", data: "{}" });
  owner.onWatchAllFrame({ event: "other", data: "{}" });
  assert.deepEqual(calls, [], "unparseable and shapeless frames go nowhere");
});

test("`#3469` fold: an echo on the stream of every channel asks about a marked entry and posts no remainder", async () => {
  // The channel stream's echo has a page test; this stream only attaches
  // in a call, so here the real frame owner meets the real outbox instead.
  // Both settle plainly, and the entry carries the mark either way.
  const saved = new Map();
  const storage = { getItem: (key) => saved.get(key) ?? null,
    setItem: (key, value) => saved.set(key, value), removeItem: (key) => saved.delete(key) };
  const store = OUTBOX.createOutboxStore({ storage, makeRoom: () => {}, keepsOwnPosts: () => false });
  const calls = [];
  const timers = [];
  const marked = [];
  const dispatch = OUTBOX.createOutboxDispatch({
    store, observations: new Map(), now: () => 100000,
    clock: { setTimeout: (fn, ms) => { const timer = { fn, ms }; timers.push(timer); return timer; },
      clearTimeout: (timer) => { const at = timers.indexOf(timer); if (at >= 0) timers.splice(at, 1); } },
    cancellation: { create: () => null }, random: () => 0.5,
    api: async (path, request) => {
      calls.push({ path, body: request.body });
      if (path.includes("/reply/outcome")) {
        return { error: "partially_posted", posted: 1, unsent: "the remainder", uncertain: true,
          retryable: true, resumable: true, detail: "part failed" };
      }
      return { parts: [{ id: "p9", content: request.body.text, channel_id: "c1", author_id: "me" }] };
    },
    token: () => "tok-b", identity: () => "b", online: () => true, serverBoot: () => "boot-1",
    channelWritable: () => true, originView: () => "main", persist: () => store.save(),
    renderOutgoing: () => {}, renderRows: () => {}, placeReplyTarget: async () => null,
    postsOnce: () => true, serviceOf: () => "upstream",
    readableFailure: (error) => String(error.message || ""), readableCause: (detail) => String(detail || ""),
    refusalWords: () => "", redact: (text) => text, threadOf: () => null,
    noteOwnSent: () => {}, armSentReceipt: () => {}, selectedChannel: () => "c1", inDiscord: () => false,
    followsNewest: () => false, noteSelfAuthor: () => {}, noteStartsRead: () => {}, appendPart: () => {},
    scrollToNewest: () => {}, markSentRead: (entry) => marked.push(entry.id), reportColumnReply: () => {},
    columnReplies: new Map(), quietly: (run) => run(),
  });
  const loads = OUTBOX.createOutboxLoads({
    store, now: () => 100000, clock: { setTimeout: () => ({}), clearTimeout: () => {} },
    blocker: (entry) => dispatch.blocker(entry), credential: () => dispatch.credential(),
    noteQueuedUnder: (id) => dispatch.noteQueuedUnder(id), keepsOwnPosts: () => false,
    selectedChannel: () => "c1", storedIn: () => null,
    schedule: (entry) => dispatch.schedule(entry), retryPending: (id) => dispatch.retryPending(id),
    testKey: (id) => dispatch.testKey(id), observations: new Map(), onChange: () => {},
  });
  const entry = {
    id: "outgoing-1", channel: "c1", threadId: null, replyTo: null, marksRead: "m0",
    text: "whole", remaining: "whole", mentions: [], state: "unconfirmed", phase: "",
    detail: "unconfirmed", parts: [], observedParts: [], postedCount: 0, keyedOnly: true,
    mayHavePosted: true, continueIn: null, wire: null, sentAt: 0, sendStartedAt: 0,
    serverMs: null, upstreamMs: null, serverTick: false, upstreamTick: false,
    tickFailed: false, showTimes: false, createdAt: 1, originView: "main", placement: null,
  };
  store.add(entry);
  const settle = async () => { for (let turn = 0; turn < 20; turn += 1) await new Promise((done) => setImmediate(done)); };
  // The credential goes, the replacement's settle gets the 207, and the
  // entry stands unconfirmed with no hold — what an echo settles plainly.
  dispatch.stop();
  loads.settleFromServer(entry.id, true);
  await settle();
  assert.equal(calls.length, 1, "fixture: the forget's settle didn't ask exactly once");
  assert.equal(entry.remaining, "the remainder");
  assert.equal(dispatch.retryOf(entry.id), undefined, "fixture: a hold would keep the echo out");

  const owner = VOICE.createWatchFrame({
    watchAll: () => ({ start: () => {}, stop: () => {}, resumed: () => true }),
    refreshServerSettings: async () => {},
    voiceCall: () => ({ canSendText: () => true, reportUnrelayed: () => {}, relayToAgent: () => {} }),
    relayMode: () => "on", onSettingsFrame: () => {}, noteSelfAuthor: () => {},
    settleFromServer: (key) => loads.settleFromServer(key),
  });
  owner.onWatchAllFrame(messageFrame({ self_posted: true, client_key: entry.id, replayed: true }));
  await settle();
  assert.equal(calls.filter((call) => call.path.includes("/reply/outcome")).length, 2,
    "the echo didn't ask, so this test proves nothing");
  assert.equal(timers.filter((timer) => timer.ms === 3000).length, 0, "the echo armed the remainder");
  assert.deepEqual(calls.filter((call) => /\/reply(\?|$)/.test(call.path)), [],
    "the remainder posted under the replacement");
  assert.deepEqual(marked, [], "a Done write went behind the send");
  assert.equal(entry.state, "unconfirmed");
});
