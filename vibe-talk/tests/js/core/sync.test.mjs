// Tests for web/src/core/sync/ on its own: the module built as the page build builds it and held
// directly, with no page around it (`#624 voice-page-modularity`). The page's behaviour over the
// same module is tested in ../voice_page.test.mjs.

import { test } from "node:test";
import assert from "node:assert/strict";

import { moduleForTests } from "../../../web/build.mjs";

/** How the page keeps its channels current: reads, streams and their order (web/src/core/sync). */
const SYNC = await moduleForTests("src/core/sync/index.ts");
/** The credential session both streams share with the REST client (`#3469` review). */
const API = await moduleForTests("src/core/api/index.ts");

test("`#624 voice-page-modularity`: a Server-Sent Events stream read into frames, across chunk boundaries, from the module alone", async () => {
  const { parseEventFrame, readEventStream } = SYNC;
  assert.deepStrictEqual(parseEventFrame("id: 7\nevent: message_create\ndata: {\"a\":\ndata: 1}\r"),
    { id: "7", event: "message_create", data: '{"a":\n1}' });
  assert.deepStrictEqual(parseEventFrame(": keep-alive"), { id: null, event: "message", data: "" }, "a comment was a frame with data");
  assert.deepStrictEqual(parseEventFrame("data"), { id: null, event: "message", data: "" });
  const reading = (chunks, { stopAfter = Infinity } = {}) => {
    let read = 0;
    let cancelled = 0;
    const reader = {
      read: async () => (read < chunks.length ? { done: false, value: chunks[read++] } : { done: true }),
      cancel: () => { cancelled += 1; return Promise.reject(new Error("refused")); },
    };
    const frames = [];
    const decoder = { decode: (bytes, options) => { assert.deepStrictEqual(options, { stream: true }); return bytes; } };
    const done = readEventStream(reader, () => read <= stopAfter, (frame) => {
      frames.push(frame);
      return frame.event === "reset" ? "reset" : undefined;
    }, decoder);
    return done.then((how) => ({ how, frames, cancelled: () => cancelled }));
  };
  // A frame split across chunks waits for its blank line; a partial last frame is never handed on.
  const split = await reading(["data: one\n", "\nid: 2\nda", "ta: two\n\n: ping\n\ndata: partial"]);
  assert.deepStrictEqual(split.frames.map((frame) => [frame.id, frame.data]), [[null, "one"], ["2", "two"], [null, ""]]);
  assert.equal(split.how, "ended");
  assert.equal((await reading(["event: reset\n\n", "data: after\n\n"])).how, "reset", "a reset frame did not end the read as a reset");
  // Stopped: the reader is cancelled, its refusal swallowed, and no later frame is handed on.
  const stopped = await reading(["data: a\n\n", "data: b\n\n"], { stopAfter: 1 });
  assert.deepStrictEqual(stopped.frames.map((frame) => frame.data), ["a"]);
  assert.deepStrictEqual([stopped.how, stopped.cancelled()], ["ended", 1]);
});

test("`#624 voice-page-modularity`: a read asked for while another is out joins the one queued, and streams' generations, from the module alone", () => {
  const { joinQueuedReads, createStreamGeneration } = SYNC;
  assert.deepStrictEqual(joinQueuedReads({ reason: "reset" }, { reason: "live", keepPosition: true }),
    { reason: ["reset", "live"], keepPosition: true }, "a reason was dropped, or the newest options lost");
  assert.deepStrictEqual(joinQueuedReads({ reason: ["poll", "live"] }, { reason: "live" }), { reason: ["poll", "live"] });
  assert.deepStrictEqual(joinQueuedReads({ reason: "poll" }, { reason: "poll" }), { reason: "poll" }, "one reason was not left as one");
  assert.deepStrictEqual(joinQueuedReads({ reason: "view", quiet: true, readAs: "old" }, { reason: "poll", readAs: "new" }),
    { reason: ["view", "poll"], readAs: "new", quiet: true }, "quiet was not kept from the read already queued");
  assert.deepStrictEqual(joinQueuedReads(undefined, undefined), { reason: undefined });
  const generation = createStreamGeneration();
  const started = generation.current();
  generation.bump();
  assert.deepStrictEqual([started, generation.current()], [0, 1]);
});

test("`#624 voice-page-modularity`: the live events counted per channel, from the module alone", () => {
  const { createLiveEvents } = SYNC;
  const live = createLiveEvents();
  assert.deepStrictEqual([live.seen("c"), live.news("c"), live.removals("c")], [0, 0, 0]);
  live.noteEvent("c");
  live.noteEvent("c");
  live.noteNews("c");
  live.noteRemoval("d");
  assert.deepStrictEqual([live.seen("c"), live.news("c"), live.removals("c"), live.removals("d"), live.seen("d")], [2, 1, 0, 1, 0],
    "one channel's or one kind's events were counted as another's");
});

test("`#624 voice-page-modularity`: views held unpolled after a read given up on, from the module alone", () => {
  const { createReadHolds, SERVER_READ_BOUND_MS } = SYNC;
  let now = 1000;
  const holds = createReadHolds({ now: () => now });
  const hold = holds.hold("c main", "c", 1000);
  holds.hold("c threads", "c", 1000);
  holds.hold("d main", "d", 1000);
  // Only a read whose every reason is the poll waits.
  assert.deepStrictEqual([holds.held("c main", "poll"), holds.held("c main", ["poll", "poll"]), holds.held("c main", ["poll", "reset"]),
    holds.held("c main", undefined), holds.held("e main", "poll")], [true, true, false, false, false]);
  assert.equal(holds.channelWaits("c"), true);
  // An answer takes away its own hold, not one set again since.
  holds.release("c main", { channel: "c", until: 0 });
  assert.equal(holds.held("c main", "poll"), true, "an answer took away a hold that was not its own");
  holds.release("c main", hold);
  assert.equal(holds.held("c main", "poll"), false);
  // Live news ends a channel's holds; the server's bound ends the rest.
  holds.liftChannel("c");
  assert.deepStrictEqual([holds.channelWaits("c"), holds.channelWaits("d")], [false, true]);
  now = 1000 + SERVER_READ_BOUND_MS;
  assert.equal(holds.held("d main", "poll"), false, "a hold past the server's bound still held the poll");
  holds.hold("d main", "d", 1000);
  assert.equal(holds.channelWaits("d"), false, "a hold past its bound kept the placing read waiting");
});

test("`#624 voice-page-modularity`: which replayed events still wait for a read, from the module alone", () => {
  const { createReplayLedger } = SYNC;
  const ledger = createReplayLedger();
  assert.deepStrictEqual([ledger.started(), ledger.start(), ledger.start(), ledger.started()], [0, 1, 2, 2]);
  ledger.noteAttached();
  assert.equal(ledger.attachedAfter(), 2);
  // Nothing landed yet: both wait.
  assert.equal(ledger.awaitRead("m1", "c", 2), false);
  assert.equal(ledger.awaitRead("message_update:m2", "c", 2), false);
  assert.deepStrictEqual([ledger.waiting(), ledger.mutationAwaits()], [2, true]);
  // A delta of additions begun after them answers the new message, not the edit.
  const read = ledger.start();
  ledger.settle(read, { messages: [], threads: [], delta: { complete: false } }, "c");
  assert.deepStrictEqual([ledger.waiting(), ledger.mutationAwaits()], [1, true], "an incomplete delta answered an edit");
  // A failed read answers for nothing; a complete one answers the edit.
  ledger.settle(ledger.start(), null, "c");
  assert.equal(ledger.waiting(), 1);
  ledger.settle(ledger.start(), { messages: [], delta: null }, "c");
  assert.deepStrictEqual([ledger.waiting(), ledger.mutationAwaits()], [0, false]);
  // Once a read past an arrival has landed, a later replay of it needs no read; another channel's is forgotten.
  assert.equal(ledger.awaitRead("m3", "c", 3), true, "a landed read did not answer an event it began after");
  assert.equal(ledger.awaitRead("m4", "other", 99), false);
  ledger.settle(ledger.start(), null, "c");
  assert.equal(ledger.waiting(), 0, "an event of a channel no longer on screen still waited");
  // A page that holds it answers it, though the read began before it arrived.
  assert.equal(ledger.awaitRead("m5", "c", 99), false);
  ledger.settle(4, { messages: [{ id: "m5" }] }, "c");
  assert.equal(ledger.waiting(), 0);
});

test("`#624 voice-page-modularity`: the order timeline reads were sent in, from the module alone", () => {
  const { createReadOrder } = SYNC;
  const order = createReadOrder();
  const first = {};
  const second = {};
  const unasked = {};
  assert.deepStrictEqual([order.asked(), order.now()], [0, 0.5]);
  const firstNumber = order.asked();
  order.noteAsked();
  const secondNumber = order.asked();
  order.noteAsked();
  // The second read's answer lands first: each still stands where its read was sent.
  order.noteSent(second, secondNumber);
  order.noteSent(first, firstNumber);
  assert.deepStrictEqual([order.sentNumberOf(first), order.sentNumberOf(second)], [0, 1]);
  assert.equal(order.sentNumberOf(unasked), 2, "a payload no read sent did not stand after every read so far");
  assert.equal(order.now(), 2.5, "something put in now did not stand between reads");
});

test("`#1227 poll-storm-stale-thread`: a stand-in read never shortens the poll, from the module alone", () => {
  const { createStandInRetries, DISCORD_POLL_MS } = SYNC;
  const retries = createStandInRetries();
  assert.equal(retries.take(DISCORD_POLL_MS), DISCORD_POLL_MS, "a poll came early with no stand-in read before it");
  // However many stale answers land in a row, the wait stays the normal cadence.
  for (let read = 0; read < 5; read += 1) {
    assert.equal(retries.noteRead(true), false, "a stand-in read wanted a sooner poll");
    assert.equal(retries.take(DISCORD_POLL_MS), DISCORD_POLL_MS, "the poll was shortened after a stand-in read");
  }
  assert.equal(retries.take(1000), 1000, "a shorter wait already armed was lengthened");
  assert.equal(retries.noteRead(false), false);
  assert.equal(retries.take(DISCORD_POLL_MS), DISCORD_POLL_MS);
});

test("`#624 voice-page-modularity`: which read a refresh makes, and how fresh it is, from the module alone", () => {
  const { deltaCursor, isCursorRefusal, isMutationKey, staleAsOf, STALE_AS_OF_MS, TIMELINE_RECONCILE_MS } = SYNC;
  let now = 10 * TIMELINE_RECONCILE_MS;
  const facts = (over = {}) => ({
    storeChannel: () => "c", selectedChannel: () => "c", complete: () => true, mutationAwaits: () => false, now: () => now,
    cover: () => ({ live: true, newest: "cur", fullAt: now - 1000 }), ...over,
  });
  assert.equal(deltaCursor("poll", facts()), "cur");
  assert.equal(deltaCursor("enter", facts()), null, "a reason no delta serves read a delta");
  assert.equal(deltaCursor(undefined, facts()), null);
  assert.equal(deltaCursor("poll", facts({ storeChannel: () => "other" })), null, "another channel's cursor was used");
  assert.equal(deltaCursor("poll", facts({ cover: () => ({ live: false, newest: "cur", fullAt: now }) })), null);
  assert.equal(deltaCursor("poll", facts({ cover: () => ({ live: true, newest: "cur", fullAt: now - TIMELINE_RECONCILE_MS }) })), null,
    "a view past its reconcile read a delta");
  // Edits and removals need complete deltas; a replay only while one is waiting for a read.
  assert.deepStrictEqual(["mutation", "replay", "poll", "live"].map((reason) => deltaCursor(reason, facts({ complete: () => false }))),
    [null, "cur", null, "cur"]);
  assert.equal(deltaCursor("replay", facts({ complete: () => false, mutationAwaits: () => true })), null);
  // A queued read standing for several reasons is a delta only if every one could be.
  assert.equal(deltaCursor(["poll", "live"], facts()), "cur");
  assert.equal(deltaCursor(["poll", "enter"], facts()), null);
  assert.equal(deltaCursor([], facts()), null);
  assert.deepStrictEqual([isCursorRefusal({ status: 410, code: "cursor_expired" }), isCursorRefusal({ status: 400, code: "cursor_mismatch" }),
    isCursorRefusal({ status: 410, code: "other" }), isCursorRefusal(null)], [true, true, false, false]);
  assert.deepStrictEqual([isMutationKey("message_update:1"), isMutationKey("message_delete:1"), isMutationKey("message:1")], [true, true, false]);
  // Freshness: now, unless the server says its copy is old enough to say so, or it answered from its own copy.
  const at = (ms) => new Date(ms).toISOString();
  now = Date.parse("2026-10-29T12:00:00Z");
  const clock = () => now;
  assert.equal(staleAsOf({ as_of: at(now - STALE_AS_OF_MS) }, false, clock), null);
  assert.equal(staleAsOf({ as_of: at(now - STALE_AS_OF_MS - 1000) }, false, clock), now - STALE_AS_OF_MS - 1000);
  assert.equal(staleAsOf({}, false, clock), null);
  assert.equal(staleAsOf({ as_of: at(now - 5000) }, true, clock), now - 5000, "a stand-in copy was taken for a current one");
  assert.equal(staleAsOf({ as_of: at(now + 5000) }, true, clock), now, "a stand-in copy dated ahead claimed to be newer than now");
  assert.equal(staleAsOf(null, true, clock), now);
});

test("`#624 voice-page-modularity`: following a channel's stream attaches, keeps its cursor, retries, and stops", async () => {
  const { createChannelFollow, LIVE_RETRY_MS } = SYNC;
  const timers = new Map();
  let next = 0;
  const clock = {
    setTimeout: (run, ms) => { next += 1; timers.set(next, { run, ms }); return next; },
    clearTimeout: (handle) => timers.delete(handle),
  };
  const fire = (ms) => {
    for (const [handle, timer] of [...timers]) if (timer.ms === ms) { timers.delete(handle); timer.run(); }
  };
  const opened = [];
  const said = [];
  const frames = [];
  let token = "t0k";
  let delivery = "push";
  let chunks = [];
  let respond = null;
  const encode = (text) => text;
  const follow = createChannelFollow({
    clock,
    token: () => token,
    delivery: () => delivery,
    open: (path, headers) => {
      opened.push([path, { ...headers }]);
      return new Promise((resolve) => { respond = resolve; });
    },
    decoder: () => ({ decode: (bytes) => (bytes === undefined ? "" : String(bytes)) }),
    frame: (frame) => { frames.push(frame); },
    attached: () => said.push("attached"),
    changed: () => said.push("changed"),
    dropped: (why) => said.push(`dropped: ${why}`),
    guard: (run) => { run().catch((error) => said.push(`threw: ${error.message}`)); },
  });
  const settle = () => new Promise((resolve) => setImmediate(resolve));
  const body = () => {
    const queue = chunks;
    let release;
    const ended = new Promise((resolve) => { release = resolve; });
    return {
      release,
      response: { ok: true, status: 200, body: { getReader: () => ({
        read: async () => (queue.length ? { done: false, value: encode(queue.shift()) } : (await ended, { done: true })),
      }) } },
    };
  };
  // Off on the server: nothing attaches, and Settings is told.
  delivery = "off";
  follow.start("42");
  assert.deepStrictEqual([follow.channel(), opened.length, said.slice(-1)[0]], [null, 0, "changed"]);
  delivery = "push";
  // Attaching.
  follow.start("4 2");
  assert.equal(follow.channel(), "4 2");
  assert.deepStrictEqual(opened[0], ["/api/v1/channels/4%202/stream", { Authorization: "Bearer t0k" }]);
  chunks = ["id: 7\nevent: message\ndata: {}\n\n"];
  const first = body();
  respond(first.response);
  await settle();
  assert.equal(follow.attached(), true);
  assert.equal(follow.resumed(), false);
  assert.equal(follow.lastEventId(), "7");
  assert.deepStrictEqual(frames.map((frame) => frame.event), ["message"]);
  // The response ends: not attached, and a retry after LIVE_RETRY_MS resumes from the cursor.
  first.release();
  await settle();
  assert.equal(follow.attached(), false);
  fire(LIVE_RETRY_MS);
  await settle();
  assert.deepStrictEqual(opened[1][1], { Authorization: "Bearer t0k", "Last-Event-ID": "7" });
  chunks = ["event: reset\ndata:\n\n"];
  const second = body();
  respond(second.response);
  await settle();
  assert.equal(follow.resumed(), true);
  assert.equal(follow.lastEventId(), null, "a reset kept the cursor");
  // Stopped and restarted from a cursor.
  const generation = follow.generation();
  follow.stop();
  assert.ok(follow.generation() > generation);
  assert.deepStrictEqual([follow.channel(), follow.attached(), follow.lastEventId()], [null, false, null]);
  second.release();
  await settle();
  follow.start("9", "41");
  assert.deepStrictEqual(opened[2][1], { Authorization: "Bearer t0k", "Last-Event-ID": "41" });
  // A refusal is recorded and retried, and releases nothing twice.
  respond({ ok: false, status: 503, body: null });
  await settle();
  assert.ok(said.includes("dropped: the live stream was refused (HTTP 503)"));
  // Stopped while waiting to retry: the retry does not reopen.
  follow.stop();
  fire(LIVE_RETRY_MS);
  await settle();
  assert.equal(opened.length, 3, "a stopped stream retried");
  // No credential: nothing is followed.
  token = "";
  follow.start("9");
  assert.equal(follow.channel(), null);
});

test("`#3469 system-messages-page`: a stream's generation is asked for every frame and after the open", async () => {
  // The chunk was the unit before, and the open wasn't a wait anybody asked
  // about. One chunk can hold a whole burst, so a synced toggle in it ended
  // the generation while the frames behind it — drawn under the old flag —
  // still landed and moved the replacement's cursor; and an open that a
  // toggle overtook set the attached and resumed flags for a stream nobody
  // followed. The watch-all stream already asked after its open.
  const { createChannelFollow } = SYNC;
  const settle = () => new Promise((resolve) => setImmediate(resolve));
  const harness = (onFrame = () => {}) => {
    const opened = [];
    const waiting = [];
    const said = [];
    const frames = [];
    const shown = { on: true };
    let follow;
    follow = createChannelFollow({
      clock: { setTimeout: () => 1, clearTimeout: () => {} },
      token: () => "t0k",
      delivery: () => "push",
      systemShown: () => shown.on,
      open: (path, headers) => {
        opened.push([path, { ...headers }]);
        return new Promise((resolve) => waiting.push(resolve));
      },
      decoder: () => ({ decode: (bytes) => (bytes === undefined ? "" : String(bytes)) }),
      frame: (frame) => { frames.push(frame); onFrame(frame, () => follow); },
      attached: () => said.push("attached"),
      changed: () => said.push("changed"),
      dropped: (why) => said.push(`dropped: ${why}`),
      guard: (run) => { run().catch((error) => said.push(`threw: ${error.message}`)); },
    });
    const body = (chunks) => {
      const queue = [...chunks];
      let cancelled = 0;
      return { cancelled: () => cancelled, response: { ok: true, status: 200, body: { getReader: () => ({
        read: async () => (queue.length ? { done: false, value: queue.shift() } : { done: true }),
        cancel: () => { cancelled += 1; },
      }) } } };
    };
    return { follow, opened, waiting, said, frames, body, shown };
  };

  // Per frame: the toggle and the row it hides arrive together.
  const burst = harness((frame, follow) => {
    if (frame.data === "toggle") { burst.shown.on = false; follow().start("42"); }
  });
  burst.follow.start("42");
  const shown = burst.body(["id: 8\ndata: toggle\n\nid: 9\ndata: weekly\n\n"]);
  burst.waiting[0](shown.response);
  await settle();
  assert.deepStrictEqual(burst.frames.map((frame) => frame.data), ["toggle"],
    "a frame behind the toggle in the same chunk still landed");
  assert.equal(burst.follow.lastEventId(), null,
    "an overtaken stream moved its replacement's cursor");
  assert.equal(shown.cancelled(), 1, "the overtaken reader wasn't cancelled");
  assert.deepStrictEqual(burst.opened.map(([path]) => path),
    ["/api/v1/channels/42/stream?include_system=true", "/api/v1/channels/42/stream"]);

  // After the open: the shown open is still on the wire when hiding starts
  // its replacement, and its answer — a good body or a refusal — is nobody's.
  for (const answer of ["body", "refusal"]) {
    const fx = harness();
    fx.follow.start("42", "41");
    fx.shown.on = false;
    fx.follow.start("42");
    assert.equal(fx.waiting.length, 2, "fixture: the replacement didn't open");
    const stale = fx.body(["id: 9\ndata: weekly\n\n"]);
    fx.waiting[0](answer === "body" ? stale.response : { ...stale.response, ok: false, status: 503 });
    await settle();
    assert.equal(stale.cancelled(), 1,
      `an overtaken ${answer} kept its held-open connection for the life of the page`);
    assert.equal(fx.follow.attached(), false,
      `an overtaken ${answer} reported the replacement attached`);
    assert.equal(fx.follow.resumed(), false, `an overtaken ${answer} kept its resumed flag`);
    assert.deepStrictEqual(fx.frames, [], `an overtaken ${answer} handed frames on`);
    assert.deepStrictEqual(fx.said.filter((one) => one !== "changed"), [],
      `an overtaken ${answer} noted an attach or a drop: ${fx.said}`);
    // The replacement's own open is what attaches.
    fx.waiting[1](fx.body(["id: 10\ndata: ordinary\n\n"]).response);
    await settle();
    assert.deepStrictEqual(fx.frames.map((frame) => frame.data), ["ordinary"]);
    assert.ok(fx.said.includes("attached"), "the replacement never attached");
  }
});

test("`#624 voice-page-modularity`: the channel's poll is armed, held while the page is hidden, and taken up again", () => {
  const { createChannelPoll, DISCORD_POLL_MS } = SYNC;
  const timers = new Map();
  let next = 0;
  let now = 1000;
  let hidden = false;
  let onChannel = true;
  let polls = 0;
  const poll = createChannelPoll({
    clock: { setTimeout: (run, ms) => { next += 1; timers.set(next, { run, ms }); return next; }, clearTimeout: (h) => timers.delete(h) },
    now: () => now,
    hidden: () => hidden,
    onChannel: () => onChannel,
    take: (delay) => delay,
    poll: () => { polls += 1; },
  });
  const fire = () => { for (const [h, t] of [...timers]) { timers.delete(h); t.run(); } };
  poll.schedule();
  assert.deepStrictEqual([poll.armed(), poll.dueAt(), [...timers.values()][0].ms], [true, 1000 + DISCORD_POLL_MS, DISCORD_POLL_MS]);
  fire();
  assert.equal(polls, 1);
  // Hidden when armed: held, nothing on the clock.
  hidden = true;
  poll.schedule(5000);
  assert.deepStrictEqual([poll.armed(), poll.paused(), timers.size], [false, true, 0]);
  // Shown again: the rest of the wait.
  hidden = false;
  now = 3000;
  poll.resume("rest");
  assert.deepStrictEqual([poll.paused(), [...timers.values()][0].ms], [false, 3000]);
  // Hidden while armed: the poll stops and waits.
  poll.pause();
  assert.deepStrictEqual([poll.armed(), poll.paused()], [false, true]);
  poll.resume("now");
  assert.equal(polls, 2);
  // Come due while hidden: held when it fires.
  poll.schedule(10);
  hidden = true;
  fire();
  assert.deepStrictEqual([polls, poll.paused()], [2, true]);
  hidden = false;
  poll.resume("fresh");
  assert.equal([...timers.values()][0].ms, DISCORD_POLL_MS);
  // Another view: the poll that fires does nothing, and resuming arms nothing.
  onChannel = false;
  fire();
  assert.equal(polls, 2);
  poll.pause();
  poll.stop();
  assert.equal(poll.paused(), false, "stopping kept a held wait");
  poll.resume("now");
  assert.equal(polls, 2);
});

test("`#624 voice-page-modularity`: a hidden page lets its stream go after LIVE_HIDDEN_CLOSE_MS with no call, keeps where it was, and coming back takes what arrived", () => {
  const { createHiddenStream, LIVE_HIDDEN_CLOSE_MS } = SYNC;
  const timers = new Map();
  let next = 0;
  let channel = "C1";
  let generation = 4;
  let hidden = true;
  let call = false;
  let stops = 0;
  const stream = createHiddenStream({
    clock: { setTimeout: (run, ms) => { next += 1; timers.set(next, { run, ms }); return next; }, clearTimeout: (h) => timers.delete(h) },
    follow: { channel: () => channel, lastEventId: () => "e9", generation: () => generation },
    hidden: () => hidden,
    callListening: () => call,
    stop: () => { stops += 1; channel = null; generation += 1; },
  });
  const fire = () => { for (const [h, t] of [...timers]) { timers.delete(h); t.run(); } };
  stream.hide();
  stream.hide();
  assert.deepStrictEqual([...timers.values()].map((t) => t.ms), [LIVE_HIDDEN_CLOSE_MS], "hidden twice arms one timer");
  call = true;
  fire();
  assert.equal(stops, 0, "a call listening keeps the stream");
  assert.equal(stream.takeResume(), null);
  call = false;
  stream.hide();
  fire();
  assert.equal(stops, 1);
  assert.deepStrictEqual(stream.takeResume(), { channel: "C1", from: "e9", generation: 5 });
  assert.equal(stream.takeResume(), null, "a resume is taken once");
  stream.noteMessage();
  stream.noteMutation();
  assert.deepStrictEqual(stream.takeArrivals(() => false), { mutation: true, arrived: true });
  assert.deepStrictEqual(stream.takeArrivals(() => false), { mutation: false, arrived: false }, "what arrived is taken once");
  assert.deepStrictEqual(stream.takeArrivals(() => true), { mutation: false, arrived: true }, "replays waiting are an arrival");
  channel = "C1";
  stream.hide();
  stream.takeArrivals(() => false);
  assert.equal(timers.size, 0, "coming back stops the timer");
  hidden = false;
  stream.hide();
  fire();
  assert.equal(stops, 1, "a page shown again when the timer runs keeps its stream");
});

test("`#624 voice-page-modularity`: a burst of live edits is one re-read, one arriving during it is one more, and a read in flight is waited out", async () => {
  const { createMutationRefresh } = SYNC;
  const timers = [];
  let busy = true;
  let reads = 0;
  let release = null;
  let launched = null;
  const refresh = createMutationRefresh({
    clock: { setTimeout: (run, ms) => { timers.push({ run, ms }); return timers.length; }, clearTimeout: () => {} },
    busy: () => busy,
    read: () => { reads += 1; return new Promise((resolve) => { release = resolve; }); },
    launch: (run) => { launched = run(); },
  });
  const settle = () => new Promise((resolve) => setImmediate(resolve));
  refresh.request();
  refresh.request();
  await settle();
  assert.equal(reads, 0, "an ordinary read in flight is waited for");
  assert.deepStrictEqual(timers.map((t) => t.ms), [50]);
  busy = false;
  timers.shift().run();
  await settle();
  assert.equal(reads, 1, "two edits before the read began are one read");
  refresh.request();
  refresh.request();
  release();
  await settle();
  assert.equal(reads, 2, "edits during the read are one read more");
  release();
  await launched;
  assert.equal(reads, 2);
  refresh.request();
  await settle();
  assert.equal(reads, 3, "the loop ended, a new edit starts it again");
  release();
  await launched;
});

test("`#3469` fold: a refresh asked for while the old generation's loop was leaving still runs", async () => {
  const { createMutationRefresh } = SYNC;
  const timers = [];
  let busy = false;
  let reads = 0;
  let release = null;
  const launches = [];
  const refresh = createMutationRefresh({
    clock: { setTimeout: (run, ms) => { timers.push({ run, ms }); return timers.length; }, clearTimeout: () => {} },
    busy: () => busy,
    read: () => { reads += 1; return new Promise((resolve) => { release = resolve; }); },
    launch: (run) => { launches.push(run()); },
  });
  const settle = () => new Promise((resolve) => setImmediate(resolve));
  // The wedge: a mutation arriving while the old loop was reading set `needed`
  // and returned, the loop then left on its generation, and nobody looked at
  // the flag again.
  refresh.request();
  await settle();
  assert.equal(reads, 1);
  refresh.forget();
  refresh.request();
  release();
  await settle();
  assert.equal(reads, 2, "the refresh owed under the next credential never ran");
  release();
  await Promise.all(launches);
  // The busy wait answers to the generation too, rather than spinning behind
  // a read whose answer nobody will use.
  busy = true;
  refresh.request();
  await settle();
  assert.deepEqual(timers.map((t) => t.ms), [50]);
  refresh.forget();
  timers.shift().run();
  await settle();
  assert.deepEqual([reads, timers.length], [2, 0],
    "a forgotten loop kept waiting, or read after all");
  await Promise.all(launches);
});

test("`#624 voice-page-modularity`: one channel read on the wire, the view it is for, and one joined read queued per column", () => {
  const { createChannelReads } = SYNC;
  const reads = createChannelReads();
  const [left, right] = [{ name: "main" }, { name: "side" }];
  assert.deepStrictEqual([reads.busy(), reads.readContext()], [false, null]);
  assert.equal(reads.claim("ctx-main"), true);
  assert.deepStrictEqual([reads.busy(), reads.readContext()], [true, "ctx-main"]);
  assert.equal(reads.claim("ctx-all"), false, "one read at a time");
  assert.equal(reads.readContext(), "ctx-main", "and the refused one changes nothing");
  reads.queue(right, { reason: "poll" });
  reads.queue(left, { reason: "live", quiet: true });
  reads.queue(left, { reason: "reset", keepPosition: true });
  assert.deepStrictEqual(reads.pending(left), { reason: ["live", "reset"], keepPosition: true, quiet: true }, "joined");
  assert.deepStrictEqual(reads.release([left, right]), { column: left, options: { reason: ["live", "reset"], keepPosition: true, quiet: true } });
  assert.deepStrictEqual([reads.busy(), reads.readContext(), reads.queued(left), reads.queued(right)], [false, null, false, true]);
  assert.equal(reads.claim(null), true);
  reads.drop(right);
  assert.equal(reads.release([left, right]), null, "nothing queued");
  assert.equal(reads.busy(), false);
});

test("`#624 voice-page-modularity`: a live page with more above and no cursor owes the walk one, until it is paid", () => {
  const { createChannelReads } = SYNC;
  const reads = createChannelReads();
  assert.equal(reads.cursorOwed(), false);
  reads.oweCursor(true);
  assert.equal(reads.cursorOwed(), true);
  reads.payCursor();
  assert.equal(reads.cursorOwed(), false);
  reads.oweCursor(true);
  reads.oweCursor(false);
  assert.equal(reads.cursorOwed(), false, "a later page with a cursor owes none");
});

test("`#624 voice-page-modularity`: one read of a kind on the wire per channel, and the count of arrivals left unplaced", () => {
  const { createChannelInFlight, createArrivalCount } = SYNC;
  const flight = createChannelInFlight();
  assert.deepStrictEqual([flight.busy(), flight.channel(), flight.isFor("c1")], [false, null, false]);
  flight.begin("c1");
  assert.deepStrictEqual([flight.busy(), flight.channel(), flight.isFor("c1"), flight.isFor("c2")], [true, "c1", true, false]);
  flight.end("c2");
  assert.equal(flight.channel(), "c1", "another channel's end leaves this one's read on the wire");
  flight.end("c1");
  assert.equal(flight.busy(), false);
  flight.begin("c2");
  flight.end();
  assert.equal(flight.busy(), false, "an end naming no channel ends whatever is on the wire");
  const arrivals = createArrivalCount();
  assert.deepStrictEqual([arrivals.count(), arrivals.next(), arrivals.next(), arrivals.count()], [0, 1, 2, 2]);
});

test("`#624 voice-page-modularity`: a reopen owes one read, taken once, and kept for later where nothing newer is owed", () => {
  const { createReopenRead } = SYNC;
  const reopen = createReopenRead();
  assert.equal(reopen.take(), null);
  reopen.owe(3);
  const owed = reopen.take();
  assert.deepStrictEqual([owed, reopen.take()], [{ after: 3 }, null]);
  reopen.keep(owed);
  assert.deepStrictEqual(reopen.take(), { after: 3 }, "kept for the next sign-in");
  reopen.owe(5);
  reopen.keep(owed);
  assert.deepStrictEqual(reopen.take(), { after: 5 }, "a newer debt is not replaced by the old one");
});

test("`#624 voice-page-modularity`: the rows on screen belong to the credential they were last claimed for", () => {
  const { createScreenIdentity } = SYNC;
  const identity = createScreenIdentity("aaaa");
  assert.equal(identity.belongsTo("aaaa"), true);
  assert.equal(identity.belongsTo("bbbb"), false, "rows read for one token belong to another");
  identity.claim("bbbb");
  assert.deepStrictEqual([identity.belongsTo("aaaa"), identity.belongsTo("bbbb")], [false, true]);
  // No token at all is a credential of its own: rows drawn signed out are not a token's.
  assert.equal(createScreenIdentity("").belongsTo("aaaa"), false);
});

test("away clock: the first hide counts, coming back says how long and starts over", () => {
  const clock = SYNC.createAwayClock();
  assert.equal(clock.show(500), 0, "a page that was never hidden was not away");
  clock.hide(1000);
  clock.hide(4000);
  assert.equal(clock.show(6000), 5000, "a second hide keeps the first time");
  assert.equal(clock.show(9000), 0, "the clock starts over once visible");
});

test("`#624 voice-page-modularity`: the stream of every channel attaches, resumes from its cursor, starts again at once after a reset, lets its attach go, and asks a server without it once", async () => {
  const { createWatchAll, LIVE_RETRY_MS } = SYNC;
  const timers = new Map();
  let next = 0;
  const clock = {
    setTimeout: (run, ms) => { next += 1; timers.set(next, { run, ms }); return next; },
    clearTimeout: (handle) => timers.delete(handle),
  };
  const fire = (ms) => {
    for (const [handle, timer] of [...timers]) if (timer.ms === ms) { timers.delete(handle); timer.run(); }
  };
  const opened = [];
  const said = [];
  const frames = [];
  const aborted = [];
  let handles = 0;
  let token = "t0k";
  let delivery = "push";
  let chunks = [];
  let respond = null;
  const watch = createWatchAll({
    clock,
    token: () => token,
    delivery: () => delivery,
    abortable: () => {
      handles += 1;
      const id = handles;
      return { id, abort: () => aborted.push(id) };
    },
    open: (path, headers, abort) => {
      opened.push([path, { ...headers }, abort ? abort.id : null]);
      return new Promise((resolve) => { respond = resolve; });
    },
    decoder: () => ({ decode: (bytes) => (bytes === undefined ? "" : String(bytes)) }),
    frame: (frame) => {
      frames.push(frame.event);
      return frame.event === "reset" ? "reset" : undefined;
    },
    dropped: (why) => said.push(`dropped: ${why}`),
    unsupported: () => said.push("unsupported"),
    guard: (run) => { run().catch((error) => said.push(`threw: ${error.message}`)); },
  });
  const settle = () => new Promise((resolve) => setImmediate(resolve));
  const body = () => {
    const queue = chunks;
    let release;
    const ended = new Promise((resolve) => { release = resolve; });
    return {
      release,
      response: { ok: true, status: 200, body: { getReader: () => ({
        read: async () => (queue.length ? { done: false, value: queue.shift() } : (await ended, { done: true })),
      }) } },
    };
  };
  // Off on the server, or no credential: nothing is asked for.
  delivery = "off";
  watch.start();
  token = "";
  delivery = "push";
  watch.start();
  assert.equal(opened.length, 0, "the stream of every channel was asked for with nothing to deliver or no credential");
  token = "t0k";
  // A call's first attach resumes from nothing, and is not attached until the body opens.
  watch.start();
  assert.deepStrictEqual(opened[0], ["/api/v1/live/stream", { Authorization: "Bearer t0k" }, 1]);
  assert.equal(watch.attached(), false);
  chunks = ["id: w.7\nevent: message\ndata: {}\n\n"];
  const first = body();
  respond(first.response);
  await settle();
  assert.deepStrictEqual([watch.attached(), watch.resumed(), frames], [true, false, ["message"]]);
  // It ends: not attached, and the retry after LIVE_RETRY_MS resumes from the cursor.
  first.release();
  await settle();
  assert.equal(watch.attached(), false);
  assert.equal(opened.length, 1, "a dropped stream was asked for again before the retry delay");
  fire(LIVE_RETRY_MS);
  await settle();
  assert.deepStrictEqual(opened[1][1], { Authorization: "Bearer t0k", "Last-Event-ID": "w.7" });
  chunks = ["event: reset\ndata:\n\n"];
  const second = body();
  respond(second.response);
  await settle();
  assert.equal(watch.resumed(), true, "an attach from a cursor was not said to have resumed");
  // A reset: the stream starts again at once, from now, not over the gap.
  second.release();
  await settle();
  assert.equal(opened.length, 3, "a reset waited out the retry delay");
  assert.deepStrictEqual(opened[2][1], { Authorization: "Bearer t0k" }, "a reset kept the cursor");
  // The call ends: the attach now open is let go, and what it answers later reaches nothing.
  watch.stop();
  assert.deepStrictEqual(aborted, [3]);
  assert.equal(watch.attached(), false);
  respond({ ok: false, status: 503, body: null });
  await settle();
  fire(LIVE_RETRY_MS);
  await settle();
  assert.equal(opened.length, 3, "a stopped stream was asked for again");
  assert.deepStrictEqual(said, [], "a stopped stream's answer was reported");
  // A refusal is reported and retried; a new call starts from no cursor.
  watch.start();
  assert.deepStrictEqual(opened[3][1], { Authorization: "Bearer t0k" }, "a new call resumed the last call's stream");
  respond({ ok: false, status: 503, body: null });
  await settle();
  assert.deepStrictEqual(said, ["dropped: it was refused (HTTP 503)"]);
  fire(LIVE_RETRY_MS);
  await settle();
  assert.equal(opened.length, 5);
  // A server without it answers 404 once, and is not asked again, by a retry or by the next call.
  respond({ ok: false, status: 404, body: null });
  await settle();
  assert.deepStrictEqual(said.slice(1), ["unsupported"]);
  fire(LIVE_RETRY_MS);
  watch.start();
  await settle();
  assert.equal(opened.length, 5, "a server that said 404 was asked again");
  assert.deepStrictEqual(aborted, [3, 5], "a start did not let the last attach go first");
  // Where the browser has no way to let an attach go, it is asked for without one, and stopping is quiet.
  // The open still on the wire then carries the whole weight (`#3469` review): nothing
  // aborted it, so its body is what has to be cancelled when it answers nobody's call.
  const plain = [];
  let plainRespond;
  let plainCancelled = 0;
  const bare = createWatchAll({
    clock,
    token: () => "t0k",
    delivery: () => "push",
    abortable: () => null,
    open: (path, headers, abort) => {
      plain.push(abort);
      return new Promise((resolve) => { plainRespond = resolve; });
    },
    decoder: () => ({ decode: () => "" }),
    frame: () => undefined,
    dropped: () => {},
    unsupported: () => {},
    guard: (run) => { run().catch(() => {}); },
  });
  bare.start();
  bare.stop();
  assert.deepStrictEqual(plain, [null]);
  plainRespond({ ok: true, status: 200, body: { getReader: () => ({
    read: async () => new Promise(() => {}),
    cancel: () => { plainCancelled += 1; },
  }) } });
  await settle();
  assert.equal(plainCancelled, 1, "a stream nobody follows kept its connection open");
});

test("`#624 voice-page-modularity`: a timeline read is counted as it is sent and joins its deltas oldest-first, from the module alone", async () => {
  const { createTimelineReader } = SYNC;
  const noted = [];
  let epoch = 5;
  const ledger = { epoch: () => epoch, noteSent: (p, s) => noted.push([p, s]), sentEpochOf: (p) => p.__epoch ?? 0 };
  let askedCount = 0;
  const order = { asked: () => ++askedCount, noteSent: (p, n) => { p.__number = n; } };
  const reader = createTimelineReader({
    decoded: async (path) => ({ path, messages: [], threads: [], dismissed: [] }),
    ledger, order, pageLimit: 50,
    channelId: () => "c/1", view: () => "flat", threadId: () => null,
    withThreadQuery: (path) => path, searchWalkActive: () => false,
    storeChannel: () => "c/1", selectedChannel: () => "c/1",
    cover: () => undefined, complete: () => null, mutationAwaits: () => false,
    refreshFailed: () => false, now: () => 100000,
  });
  const payload = await reader.readTimeline("/x");
  assert.equal(payload.__number, 1, "the read was not counted as it was sent");
  assert.deepStrictEqual(noted, [[payload, 5]]);
  assert.equal(reader.timelinePath("9", null, "poll"), "/api/v1/channels/c%2F1/timeline?view=flat&limit=50&before=9&reason=poll");
  assert.equal(reader.readReasonOf({ reason: ["poll", "live"] }), "poll");
  assert.equal(reader.readReasonOf({ readAs: "side", reason: "poll" }), "side");
  assert.equal(reader.readReasonOf({}), null);
  assert.equal(reader.withReadReason("/a?x=1", { reason: "enter" }), "/a?x=1&reason=enter");
  assert.equal(reader.olderReadReason(), "older");
  const a = { messages: [{ id: "1" }], threads: [], dismissed: [], __epoch: 3 };
  const b = { messages: [{ id: "2" }], threads: [{ id: "t" }], dismissed: ["9"], __epoch: 7 };
  const joined = reader.joinedDeltas([a, b]);
  assert.deepStrictEqual(joined.messages.map((m) => m.id), ["1", "2"]);
  assert.deepStrictEqual(noted[noted.length - 1], [joined, 3], "joined deltas were not as old as their oldest page");
  assert.equal(reader.landedAnswer([]), null);
  assert.equal(reader.landedAnswer([a]).delta, null);
});

test("`#2582 freshness-pill-blames-provider`: a stale as_of is blamed only on the server's stated reason", () => {
  const { createTimelineReader } = SYNC;
  const NOW = 1800000000000;
  const reader = createTimelineReader({
    decoded: async () => ({ messages: [], threads: [], dismissed: [] }),
    ledger: { epoch: () => 0, noteSent: () => {}, sentEpochOf: () => 0 },
    order: { asked: () => 0, noteSent: () => {} },
    pageLimit: 50,
    channelId: () => "c/1", view: () => "flat", threadId: () => null,
    withThreadQuery: (path) => path, searchWalkActive: () => false,
    storeChannel: () => "c/1", selectedChannel: () => "c/1",
    cover: () => undefined, complete: () => null, mutationAwaits: () => false,
    refreshFailed: (payload) => Boolean(payload && payload.refresh_failed), now: () => NOW,
  });
  const old = new Date(NOW - 5 * 60000).toISOString();
  const recent = new Date(NOW - 30000).toISOString();
  // Current, and a young stand-in copy: fresh either way.
  assert.equal(reader.freshDecision({}).freshness, "fresh");
  assert.equal(reader.freshDecision({ as_of: recent, refresh_failed: "copy" }).freshness, "fresh");
  // `#3219`: a refresh that couldn't run is said at once, however young the copy.
  assert.equal(reader.freshDecision({ as_of: recent, refresh_failed: "copy", stale_reason: "provider_rate_limited" }).freshness, "failed");
  assert.equal(reader.freshDecision({ as_of: recent, refresh_failed: "copy", stale_reason: "refreshing" }).freshness, "fresh");
  // An old copy the server could not refresh: a refresh failure, as before.
  assert.equal(reader.freshDecision({ as_of: old, refresh_failed: "copy" }).freshness, "failed");
  // The newest end read just now, and an old thread not read in full: nothing failed, and it says so.
  const short = { as_of: old, refresh_failed: "copy", newest_read_ms: NOW - 1000 };
  assert.deepEqual(reader.freshDecision(short),
    { asOf: Date.parse(old), freshAt: NOW - 1000, failed: true, staleReason: "replies_unread", freshness: "fresh" });
  assert.equal(reader.freshDecision({ ...short, stale_reason: "refreshing" }).freshness, "fresh");
  assert.equal(reader.freshDecision({ ...short, stale_reason: "provider_timeout" }).freshness, "failed");
  assert.equal(reader.freshDecision({ ...short, newest_read_ms: NOW - 600000 }).freshness, "failed", "an old read passed for a new one");
  // Stale with no reason — an older server sends no stale_reason — is never the provider's fault.
  const bare = reader.freshDecision({ as_of: old });
  assert.equal(bare.freshness, "stale", "a bare stale as_of was blamed as slow");
  assert.equal(bare.staleReason, null);
  // Each server reason, and what an unrecognised one falls back to.
  assert.deepEqual([reader.freshDecision({ as_of: old, stale_reason: "not_scheduled" }).freshness,
    reader.freshDecision({ as_of: old, stale_reason: "not_scheduled" }).staleReason], ["stale", "not_scheduled"]);
  assert.deepEqual([reader.freshDecision({ as_of: old, stale_reason: "refreshing" }).freshness,
    reader.freshDecision({ as_of: old, stale_reason: "refreshing" }).staleReason], ["stale", "refreshing"]);
  assert.deepEqual([reader.freshDecision({ as_of: old, stale_reason: "provider_rate_limited" }).freshness,
    reader.freshDecision({ as_of: old, stale_reason: "provider_rate_limited" }).staleReason],
    ["stale", "provider_rate_limited"]);
  assert.deepEqual([reader.freshDecision({ as_of: old, stale_reason: "provider_timeout" }).freshness,
    reader.freshDecision({ as_of: old, stale_reason: "provider_timeout" }).staleReason], ["slow", "provider_timeout"]);
  assert.deepEqual([reader.freshDecision({ as_of: old, stale_reason: "provider_refused" }).freshness,
    reader.freshDecision({ as_of: old, stale_reason: "provider_refused" }).staleReason], ["slow", "provider_refused"]);
  const unknown = reader.freshDecision({ as_of: old, stale_reason: "something-else" });
  assert.equal(unknown.freshness, "stale", "an unrecognised reason was blamed");
  assert.equal(unknown.staleReason, null);
});
test("`#624 voice-page-modularity`: reads given up on hold their view and their late answers stand or not, from the module alone", async () => {
  const { createAbandonedReads, createLiveEvents, createReadHolds } = SYNC;
  let now = 1000;
  const page = { threading: true, hiding: false, context: '["c","main",null]',
    selected: "c", store: { channel: "c" }, asked: 7, generation: 3 };
  const live = createLiveEvents();
  const holds = createReadHolds({ now: () => now });
  const reads = createAbandonedReads({ holds, live,
    threading: () => page.threading, hiding: () => page.hiding,
    contextKey: () => page.context, selectedChannel: () => page.selected,
    currentStore: () => page.store, asked: () => page.asked, generation: () => page.generation });
  const read = (over = {}) => ({ key: reads.holdKey(), channel: "c", sentAt: now,
    live: live.seen("c"), news: live.news("c"), canon: page.store, number: page.asked,
    generation: page.generation, ...over });
  const deferred = () => { let resolve, reject;
    const promise = new Promise((res, rej) => { resolve = res; reject = rej; });
    return { promise, resolve, reject }; };

  // holdKey: the to-do list is its own view only without threads, while read is hidden.
  assert.equal(reads.holdKey(), page.context);
  page.threading = false; page.hiding = true;
  assert.equal(reads.holdKey(), `${page.context} todo`);
  page.hiding = false;
  assert.equal(reads.holdKey(), page.context);
  page.threading = true;

  // No news since it was sent: the view is held, the hold goes before the answer is used,
  // and settled hears of it after, with nothing unused.
  const a = deferred(); const landed = []; const settledA = [];
  reads.abandon(a.promise, read(), (p) => {
    assert.equal(reads.held(reads.holdKey(), { reason: "poll" }), false,
      "the hold was still up while its answer was being landed");
    landed.push(p);
  }, (ok, unused) => settledA.push([ok, unused]));
  assert.equal(reads.held(reads.holdKey(), { reason: "poll" }), true);
  assert.equal(reads.held(reads.holdKey(), { reason: "reset" }), false, "a non-poll read waited");
  assert.equal(reads.held(reads.holdKey()), false);
  a.resolve("page");
  await a.promise; await Promise.resolve();
  assert.deepStrictEqual([landed, settledA], [["page"], [[true, null]]]);

  // A failure releases the hold too, lands nothing, and settled says so.
  const b = deferred(); const settledB = [];
  reads.abandon(b.promise, read(), () => assert.fail("a failed read landed"),
    (ok, unused) => settledB.push([ok, unused]));
  assert.equal(reads.held(reads.holdKey(), { reason: "poll" }), true);
  b.reject(new Error("slow"));
  await b.promise.catch(() => {}); await Promise.resolve();
  assert.deepStrictEqual(settledB, [[false, null]]);
  assert.equal(reads.held(reads.holdKey(), { reason: "poll" }), false);

  // News after it was sent: no hold at all, and the answer still lands while nothing
  // newer has replaced it.
  const c = read();
  live.noteNews("c");
  const landedC = [];
  reads.abandon(Promise.resolve("late"), c, (p) => landedC.push(p));
  assert.equal(reads.held(c.key, { reason: "poll" }), false, "news did not prevent the hold");
  await Promise.resolve(); await Promise.resolve();
  assert.deepStrictEqual(landedC, ["late"]);
});

test("`#3205`: preemption queues the successor first, aborts the holder, and requeues only a still-current victim with its reasons merged", () => {
  const { createChannelReads } = SYNC;
  const reads = createChannelReads();
  const [main, side] = [{ name: "main" }, { name: "side" }];
  let aborted = 0;
  let current = true;
  const holder = { column: main, identity: "main-ctx", options: { reason: "reset", keepPosition: true },
    cancellation: { signal: { aborted: false }, abort() { aborted += 1; this.signal.aborted = true; } },
    preempted: false, stillCurrent: () => current };
  assert.equal(reads.claim("main-ctx", holder), true);
  // Background other-column and same-identity reads never preempt.
  assert.equal(reads.preempt(side, "thread-ctx", { reason: "poll" }), false);
  assert.equal(reads.preempt(main, "main-ctx", { reason: "enter", ownAct: true }), false);
  assert.equal(aborted, 0);
  reads.queue(main, { reason: "live", keepPosition: true });
  assert.equal(reads.preempt(side, "thread-ctx", { reason: "enter", ownAct: true }), true);
  assert.deepStrictEqual([aborted, holder.preempted], [1, true]);
  // The successor first, although main is named first; the victim behind it,
  // its reset merged into the queued live read whose options win.
  assert.equal(reads.release([main, side]).column, side);
  const victim = reads.pending(main);
  assert.deepStrictEqual([...victim.reason].sort(), ["live", "reset"], "the victim's reset was collapsed away");
  // A superseded victim is not requeued.
  const other = createChannelReads();
  current = false;
  const gone = { ...holder, preempted: false, cancellation: { signal: { aborted: false }, abort() { this.signal.aborted = true; } } };
  other.claim("main-ctx", gone);
  assert.equal(other.preempt(main, "all-ctx", { reason: "poll" }), true, "same column, another identity, any reason");
  assert.equal(other.release([main, side]).column, main);
  assert.equal(other.queued(main), false, "a superseded victim was requeued");
});

test("`#3469` review: a timeline payload carries the epoch and number of the attempt that produced it", async () => {
  const { createTimelineReader, createReadOrder } = SYNC;
  const order = createReadOrder();
  order.noteAsked();
  order.noteAsked();
  let epoch = 5;
  const epochs = new WeakMap();
  const ledger = { epoch: () => epoch,
    noteSent: (payload, sent) => epochs.set(payload, sent),
    sentEpochOf: (payload) => epochs.get(payload) ?? epoch };
  // The client's own contract, as `decoded` keeps it: each physical
  // attempt is counted before it reaches the wire, and the reader's
  // asking is called after that count. The gates let the test move the
  // epoch and send other reads between one attempt and the next.
  const gates = [];
  const wire = [];
  const reader = createTimelineReader({
    decoded: async (path, wireOptions) => {
      for (let attempt = 0; attempt < 2; attempt += 1) {
        order.noteAsked();
        wireOptions.asking();
        wire.push({ path, signal: wireOptions.signal, number: order.asked() });
        let release;
        await new Promise((resolve) => { release = resolve; gates.push(release); });
      }
      return { messages: [{ id: "fresh" }], threads: [], dismissed: [] };
    },
    ledger, order, pageLimit: 50,
    channelId: () => "c", view: () => "flat", threadId: () => null,
    withThreadQuery: (path) => path, searchWalkActive: () => false,
    storeChannel: () => "c", selectedChannel: () => "c",
    cover: () => undefined, complete: () => null, mutationAwaits: () => false,
    refreshFailed: () => false, now: () => 100000,
  });
  const signal = { aborted: false };
  const callerSaw = [];
  const reading = reader.readTimeline("/api/v1/channels/c/timeline?view=flat",
    { signal, asking: () => callerSaw.push([order.asked(), epoch]) });
  assert.deepStrictEqual([wire.map((one) => one.number), callerSaw], [[3], [[3, 5]]]);

  // While the first attempt travels, a bookmark settles and another
  // timeline read goes out. The toggle then overtakes this one, so its
  // replacement is read number five at epoch nine — a bookmark settled
  // between the two speaks over the first and not over the second.
  epoch = 9;
  order.noteAsked();
  gates[0]();
  await Promise.resolve();
  await Promise.resolve();
  assert.deepStrictEqual([wire.map((one) => one.number), callerSaw],
    [[3, 5], [[3, 5], [5, 9]]],
    "the caller's asking didn't run per attempt, after the number was taken");
  assert.ok(wire.every((one) => one.signal === signal),
    "the reader dropped the caller's cancellation on the way through");

  // Reading either figure when the answer lands wouldn't do either:
  // another read and another write get in first, and both belong to
  // work that happened after the producing request went out.
  epoch = 12;
  order.noteAsked();
  gates[1]();
  const payload = await reading;
  assert.equal(order.sentNumberOf(payload), 5,
    "the payload stands where the overtaken read went out, or where it landed");
  assert.equal(ledger.sentEpochOf(payload), 9,
    "the payload carries an epoch no request of its own was sent at");
  assert.deepStrictEqual([order.asked(), epoch], [6, 12]);
});

test("`#3469` review: a re-issue redraws an abandoned read's hold and doesn't move its number", async () => {
  const { createAbandonedReads, createLiveEvents, createReadHolds, SERVER_READ_BOUND_MS } = SYNC;
  let now = 1000;
  const page = { threading: true, hiding: false, context: '["c","main",null]',
    selected: "c", store: { channel: "c" }, asked: 7, generation: 3 };
  const live = createLiveEvents();
  const holds = createReadHolds({ now: () => now });
  const reads = createAbandonedReads({ holds, live,
    threading: () => page.threading, hiding: () => page.hiding,
    contextKey: () => page.context, selectedChannel: () => page.selected,
    currentStore: () => page.store, asked: () => page.asked, generation: () => page.generation });
  const settle = async () => { for (let i = 0; i < 10; i += 1) await Promise.resolve(); };
  const deferred = () => { let resolve, reject;
    const promise = new Promise((res, rej) => { resolve = res; reject = rej; });
    return { promise, resolve, reject }; };
  const read = (over = {}) => ({ key: reads.holdKey(), channel: "c", sentAt: now,
    live: live.seen("c"), news: live.news("c"), canon: page.store, number: page.asked,
    generation: page.generation, ...over });
  const pollHeld = (key = page.context) => reads.held(key, { reason: "poll" });

  // Given up on, then re-issued by the toggle. The client counted the
  // replacement as the newer timeline read it is before the caller's
  // asking ran, which is what `page.asked` says here.
  const held = read();
  const answer = deferred();
  const landed = [];
  const settled = [];
  reads.abandon(answer.promise, held, (payload) => landed.push(payload),
    (ok, unused) => settled.push([ok, unused]));
  assert.equal(pollHeld(), true);
  page.asked = 8;
  reads.askedAgain(held, 41_000);
  assert.deepStrictEqual([held.sentAt, held.number], [41_000, 7],
    "the read didn't say when the attempt now out was sent, or its number moved with it");
  assert.equal(reads.stands(held), false,
    "the abandoned read still stood, so its late answer could land over the toggle's reset");
  // The old hold runs out at 51,000, well inside what the replacement
  // may still spend at the server. Standing exactly there is the point.
  now = 1000 + SERVER_READ_BOUND_MS;
  assert.equal(pollHeld(), true,
    "the hold ran out while the replacement may still have been running");
  now = 41_000 + SERVER_READ_BOUND_MS - 1;
  assert.equal(pollHeld(), true);
  // Settling takes away the redrawn hold, not the one abandonment set:
  // a release closed over the first would leave the poll waiting here.
  answer.resolve("replacement page");
  await settle();
  assert.equal(pollHeld(), false, "the redrawn hold outlived the answer that set it");
  assert.deepStrictEqual([landed, settled], [[], [[true, "replacement page"]]],
    "a read something newer replaced landed anyway");

  // Its own bound still ends it where nothing settles, drawn from the
  // replacement rather than stretched for ever.
  now = 100_000;
  const expiring = read();
  reads.abandon(new Promise(() => {}), expiring, () => assert.fail("nothing landed"));
  page.asked = 9;
  reads.askedAgain(expiring, 140_000);
  now = 140_000 + SERVER_READ_BOUND_MS - 1;
  assert.equal(pollHeld(), true);
  now += 1;
  assert.equal(pollHeld(), false, "the redrawn hold had no bound of its own");

  // Nobody has given up on this one yet. A re-issue needs nothing
  // beyond the date, and the hold a later timeout sets reads it then.
  now = 200_000;
  page.asked = 10;
  const early = read();
  page.asked = 11;
  reads.askedAgain(early, 219_000);
  assert.deepStrictEqual([early.sentAt, early.number, pollHeld()], [219_000, 10, false],
    "a read still being waited for held its view's poll");
  const earlyAnswer = deferred();
  reads.abandon(earlyAnswer.promise, early, () => assert.fail("something newer replaced it"));
  now = 200_000 + SERVER_READ_BOUND_MS;
  assert.equal(pollHeld(), true,
    "the timeout's hold was drawn from the attempt the toggle overtook");
  earlyAnswer.reject(new Error("slow"));
  await settle();
  assert.equal(pollHeld(), false);

  // Live news kept this one unheld at abandonment, since the service
  // was answering. A re-issue doesn't invent a hold the news refused.
  now = 300_000;
  page.asked = 12;
  const answering = read();
  live.noteNews("c");
  reads.abandon(new Promise(() => {}), answering, () => {});
  assert.equal(pollHeld(), false);
  page.asked = 13;
  reads.askedAgain(answering, 320_000);
  assert.deepStrictEqual([answering.sentAt, answering.number, pollHeld()],
    [320_000, 12, false], "a re-issue held a view live news had left unheld");

  // News after the page gave the read up (`#3469` review). That news
  // lifted the hold, through the same path the stream handler takes,
  // and the object the read carries outlived it — so a re-issue used
  // to draw the hold again over a service plainly answering.
  now = 400_000;
  page.asked = 14;
  const lifted = read();
  reads.abandon(new Promise(() => {}), lifted, () => {});
  assert.equal(pollHeld(), true);
  reads.noteLiveEvent("c", false);
  assert.equal(pollHeld(), false, "fixture: the news didn't lift the hold");
  page.asked = 15;
  reads.askedAgain(lifted, 420_000);
  assert.deepStrictEqual([lifted.sentAt, lifted.number, pollHeld()], [420_000, 14, false],
    "a re-issue redrew a hold live news had lifted");
  reads.askedAgain(lifted, 430_000);
  assert.equal(pollHeld(), false, "a second re-issue revived the lifted hold");

  // A replay tail is old news, so its hold stands and redraws.
  now = 500_000;
  page.asked = 16;
  const tail = read();
  const tailAnswer = deferred();
  reads.abandon(tailAnswer.promise, tail, () => {});
  reads.noteLiveEvent("c", true);
  assert.equal(pollHeld(), true, "replayed news lifted a hold");
  page.asked = 17;
  reads.askedAgain(tail, 520_000);
  now = 500_000 + SERVER_READ_BOUND_MS;
  assert.equal(pollHeld(), true, "the replay tail's hold wasn't drawn again");
  tailAnswer.resolve("tail page");
  await settle();
  assert.equal(pollHeld(), false);

  // A hold that simply ran out, with no news behind it, redraws too.
  // That's the case a map-presence check would get wrong, and it's
  // exactly when the replacement needs a hold of its own.
  now = 700_000;
  page.asked = 18;
  const ranOut = read();
  reads.abandon(new Promise(() => {}), ranOut, () => {});
  now = 700_000 + SERVER_READ_BOUND_MS;
  assert.equal(pollHeld(), false, "fixture: the hold hadn't run out");
  page.asked = 19;
  reads.askedAgain(ranOut, now);
  assert.equal(pollHeld(), true, "a hold that ran out left the replacement unheld");
});

test("`#3469` review: both streams are credential transports — a 401 forgets, a scoped 403 stands down, and buffered frames die with the generation", async () => {
  const { createChannelFollow, createWatchAll, LIVE_RETRY_MS } = SYNC;
  const settle = () => new Promise((resolve) => setImmediate(resolve));
  const refusal = (status, code) => ({ ok: false, status, body: null,
    text: async () => JSON.stringify({ error: code, detail: "refused" }) });
  const harness = (make) => {
    const timers = [];
    const opened = [];
    const waiting = [];
    const frames = [];
    let forgets = 0;
    let held = "old-token";
    const credential = API.createCredentialSession(() => held, () => { forgets += 1; });
    const common = {
      clock: { setTimeout: (run, ms) => { timers.push({ run, ms }); return timers.length; },
        clearTimeout: () => {} },
      token: () => held,
      delivery: () => "push",
      credential,
      open: (path, headers) => {
        opened.push([path, { ...headers }]);
        return new Promise((resolve, reject) => waiting.push({ resolve, reject }));
      },
      decoder: () => ({ decode: (bytes) => (bytes === undefined ? "" : String(bytes)) }),
      frame: (frame) => { frames.push(frame); },
      dropped: () => {},
      guard: (run) => { run().catch(() => {}); },
    };
    return { stream: make(common), timers, opened, waiting, frames, credential,
      forgets: () => forgets, replace: (token) => { held = token; },
      fire() { for (const timer of timers.splice(0)) if (timer.ms === LIVE_RETRY_MS) timer.run(); } };
  };
  const bodyOf = (chunks) => {
    const queue = [...chunks];
    return { ok: true, status: 200, body: { getReader: () => ({
      read: async () => (queue.length ? { done: false, value: queue.shift() } : { done: true }),
    }) } };
  };

  for (const [name, make, start] of [
    ["channel", (common) => createChannelFollow({ ...common, attached: () => {}, changed: () => {} }),
      (stream) => stream.start("42")],
    ["watch-all", (common) => createWatchAll({ ...common, abortable: () => null, unsupported: () => {} }),
      (stream) => stream.start()],
  ]) {
    // A reconnect meeting the 401: the session forgets once and the stream
    // doesn't retry behind it, where a dropped connection used to answer next.
    const gone = harness(make);
    start(gone.stream);
    gone.waiting[0].resolve(refusal(401, "unauthenticated"));
    await settle();
    gone.fire();
    await settle();
    assert.equal(gone.forgets(), 1, `${name}: the 401 didn't end the credential`);
    assert.equal(gone.opened.length, 1, `${name}: a refused stream retried`);
    // A start under the refused token attaches nothing and spends no clear
    // (`#3469` fold): refused is where the loop ends, where a throw would read
    // as a dropped connection and retry it every five seconds.
    start(gone.stream);
    await settle();
    gone.fire();
    await settle();
    assert.deepEqual([gone.opened.length, gone.forgets()], [1, 1],
      `${name}: a refused token attached, or spent another clear`);

    // Another tab swapped the token while the stream was down, with nothing in
    // flight for an old capture to compare. The reconnect used to attach with
    // the replacement while the old rows stood; now the capture notices, the
    // forget runs, and the noticing attach never goes out.
    const swapped = harness(make);
    start(swapped.stream);
    swapped.waiting[0].resolve(bodyOf([]));
    await settle();
    swapped.replace("new-token");
    swapped.fire();
    await settle();
    assert.deepEqual([swapped.opened.length, swapped.forgets()], [1, 1],
      `${name}: the reconnect attached over the old credential's rows`);
    start(swapped.stream);
    assert.equal(swapped.opened.length, 2, `${name}: recovery couldn't attach`);
    assert.equal(swapped.opened[1][1].Authorization, "Bearer new-token");

    // The test credential outside its allowlist: nothing forgotten, nothing
    // retried, and not remembered as a server without the stream — a later
    // start under a proved credential asks afresh.
    const scoped = harness(make);
    start(scoped.stream);
    scoped.waiting[0].resolve(refusal(403, "test_read_route_refused"));
    await settle();
    scoped.fire();
    await settle();
    assert.deepEqual([scoped.forgets(), scoped.opened.length], [0, 1], name);
    start(scoped.stream);
    assert.equal(scoped.opened.length, 2, `${name}: a scoped refusal stuck to the server`);

    // Frames buffered behind a revocation, and an open the forget overtook.
    const burst = harness(make);
    start(burst.stream);
    burst.waiting[0].resolve(bodyOf([
      "id: 1\nevent: message\ndata: {}\n\nid: 2\nevent: message\ndata: {}\n\n"]));
    // The generation ends as the first frame lands, as a REST 401 would end it.
    const frames = burst.frames;
    const push = frames.push.bind(frames);
    frames.push = (frame) => { const count = push(frame); burst.credential.invalidate(); return count; };
    await settle();
    assert.equal(frames.length, 1, `${name}: a buffered frame landed after the credential went`);
    burst.fire();
    await settle();
    assert.equal(burst.opened.length, 1, `${name}: the gone generation retried`);

    const late = harness(make);
    start(late.stream);
    late.credential.invalidate();
    late.replace("new-token");
    late.waiting[0].resolve(refusal(401, "unauthenticated"));
    await settle();
    assert.equal(late.forgets(), 0, `${name}: an old token's 401 wiped the new token`);
  }
});

test("`#3469` review: a lost credential ends the queued reads and the holds behind them", () => {
  const { createChannelReads, createReadHolds } = SYNC;
  const reads = createChannelReads();
  const main = { id: "main" };
  const side = { id: "side" };
  const holder = { column: main, identity: "a", options: { reason: "poll" },
    cancellation: { signal: { aborted: false }, abort() {} }, preempted: true,
    stillCurrent: () => true };
  assert.equal(reads.claim("a", holder), true);
  reads.queue(side, { reason: "enter" });
  reads.forgetQueued();
  assert.equal(reads.release([main, side]), null,
    "a read queued behind the refusal went out with the refused token");
  const holds = createReadHolds({ now: () => 1000 });
  holds.hold("view", "42", 1000);
  holds.forget();
  assert.equal(holds.channelWaits("42"), false);
});
