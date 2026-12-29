// Tests for web/src/core/outbox/ on its own: the module built as the page build builds it and held
// directly, with no page around it (`#624 voice-page-modularity`). The page's behaviour over the
// same module is tested in ../voice_page.test.mjs.

import { test } from "node:test";
import assert from "node:assert/strict";

import { moduleForTests } from "../../../web/build.mjs";

/** The outbox: what waits to be sent, and what became of each send (web/src/core/outbox). */
const OUTBOX = await moduleForTests("src/core/outbox/index.ts");

test("`#624 voice-page-modularity`: when a lost send goes out again by itself, and the waits, from the module alone", () => {
  const { nextRetryAt, outgoingRetryWait, retriesItself, OUTGOING_RETRY_ATTEMPTS } = OUTBOX;
  const once = () => true;
  const never = () => false;
  assert.deepStrictEqual([0, 1, 2, 3, 4, 5].map(outgoingRetryWait), [3000, 6000, 12000, 20000, 20000, 20000]);
  const keyed = { keyedOnly: true, channel: "c" };
  assert.deepStrictEqual([retriesItself(keyed, once), retriesItself(keyed, never), retriesItself({ channel: "c" }, once)], [true, false, false]);
  assert.equal(retriesItself({ ...keyed, postedCount: 1, replyTo: "9" }, once), false, "a remainder starting with the reply went again");
  assert.equal(retriesItself({ ...keyed, postedCount: 1, replyTo: "9", continueIn: "t" }, once), true);
  // From when the failed attempt started, never sooner than the floor; no attempt cap (`#2614`).
  assert.equal(nextRetryAt(keyed, 1000, 1500, once), 4000);
  assert.equal(nextRetryAt(keyed, 1000, 60000, once), 61000, "a slow failure waited a full wait again");
  assert.equal(nextRetryAt({ ...keyed, retriesUsed: OUTGOING_RETRY_ATTEMPTS }, 0, 0, once), 20000,
    "a transient failure stopped at a count instead of retrying until posted or refused");
  assert.equal(nextRetryAt({ channel: "c" }, 0, 0, once), null, "a send that may post twice went again");
  assert.equal(nextRetryAt({ channel: "c" }, 0, 0, never, true), 3000, "an attempt that posted nothing did not go again");
  // `#2614 vibe-talk-send-auto-retry`: proof, not the provider alone, decides a repeat.
  assert.equal(nextRetryAt({ channel: "c" }, 0, 0, never, "not-posted"), 3000,
    "a positively not-posted send did not go again on a service that honours no key");
  assert.equal(nextRetryAt(keyed, 0, 0, once, "unknown"), null,
    "an unknown outcome went again on its own and could post twice");
  assert.equal(nextRetryAt(keyed, 0, 0, once, "keyed", 45000), 45000,
    "a Retry-After answer did not win over the backoff");
});

test("`#624 voice-page-modularity`: the recently dismissed, kept, pruned and saved, from the module alone", () => {
  const { createDismissedSends, DISMISSED_SENDS_LIMIT, DISMISSED_SENDS_DAYS } = OUTBOX;
  const day = 24 * 60 * 60 * 1000;
  const saved = new Map();
  const record = { refuse: 0, roomMade: 0 };
  const storage = {
    getItem: (key) => saved.get(key) ?? null,
    // A full quota refuses the next `refuse` writes without a word; the read back is what notices.
    setItem: (key, value) => { if (record.refuse > 0) record.refuse -= 1; else saved.set(key, value); },
    removeItem: (key) => saved.delete(key),
  };
  let now = 100 * day;
  const owner = () => createDismissedSends({
    storage, now: () => now, makeRoom: () => { record.roomMade += 1; },
    decode: (entry) => (entry && typeof entry.id === "string" ? { ...entry } : null),
  });
  const sends = owner();
  assert.equal(sends.add({ id: "a", text: "one" }), true);
  now += 1;
  assert.equal(sends.add({ id: "b", text: "two" }), true);
  now += 1;
  assert.equal(sends.add({ id: "a", text: "one again" }), true);
  assert.deepStrictEqual(sends.list().map((held) => held.entry.text), ["one again", "two"], "not newest first, or a copy kept twice");
  assert.equal(sends.find("b").at, 100 * day + 1);
  assert.deepStrictEqual(JSON.parse(saved.get("vibe-talk.dismissed-sends")), sends.list());
  // Another page of the same device reads it back.
  const again = owner();
  again.load();
  assert.deepStrictEqual(again.list(), sends.list());
  // The quota full once: the saved rows go, and the second write stands.
  record.refuse = 1;
  assert.equal(sends.remove(sends.find("b")), true);
  assert.equal(record.roomMade, 1);
  record.refuse = 2;
  assert.equal(sends.add({ id: "c" }), false, "a copy the device refused was reported kept");
  assert.equal(record.roomMade, 2);
  // Only the newest DISMISSED_SENDS_LIMIT, none older than DISMISSED_SENDS_DAYS.
  for (let i = 0; i < DISMISSED_SENDS_LIMIT + 3; i += 1) sends.add({ id: `n${i}` });
  assert.equal(sends.list().length, DISMISSED_SENDS_LIMIT);
  assert.equal(sends.list()[0].entry.id, `n${DISMISSED_SENDS_LIMIT + 2}`);
  now += DISMISSED_SENDS_DAYS * day;
  sends.prune();
  assert.deepStrictEqual(sends.list(), [], "a send past its days was kept");
  assert.notEqual(saved.get("vibe-talk.dismissed-sends"), undefined, "a prune alone rewrote the device's copy");
  // Loading prunes, and saves what it pruned; a damaged entry or copy is nothing.
  const late = owner();
  late.load();
  assert.deepStrictEqual(late.list(), []);
  assert.equal(saved.has("vibe-talk.dismissed-sends"), false);
  saved.set("vibe-talk.dismissed-sends", JSON.stringify([{ entry: { id: "x" }, at: now }, { entry: null, at: now }, { entry: { id: "y" }, at: "soon" }]));
  late.load();
  assert.deepStrictEqual(late.list().map((held) => held.entry.id), ["x"]);
  saved.set("vibe-talk.dismissed-sends", "{not json");
  late.load();
  assert.deepStrictEqual(late.list(), []);
  assert.equal(late.clear(), true);
});

test("`#624 voice-page-modularity`: the page's own posts, kept in their grace and shared by the device's windows, from the module alone", () => {
  const { createOwnPosts, OWN_POST_GRACE_MS } = OUTBOX;
  const saved = new Map();
  let full = false;
  const storage = {
    getItem: (key) => saved.get(key) ?? null,
    setItem: (key, value) => { if (full) throw new Error("quota"); saved.set(key, value); },
    removeItem: (key) => saved.delete(key),
  };
  let now = 1000;
  const owner = () => createOwnPosts({ storage, now: () => now });
  const page = owner();
  page.noteSent(["a", "b"]);
  assert.deepStrictEqual(JSON.parse(saved.get("vibe-talk.own-posts")), { a: 1000, b: 1000 });
  // Another window adds its own to what this one saved; a reload takes back both.
  now = 2000;
  const other = owner();
  other.noteSent(["c"]);
  assert.deepStrictEqual(JSON.parse(saved.get("vibe-talk.own-posts")), { a: 1000, b: 1000, c: 2000 });
  const reloaded = owner();
  reloaded.load();
  assert.equal(reloaded.stands("c"), true);
  assert.equal(reloaded.sentAt("a"), 1000);
  assert.equal(reloaded.sentFromHere("a"), false, "a post of an earlier page counted as sent from this one");
  assert.equal(page.sentFromHere("a"), true);
  // A removal upstream: kept no longer, here or on the device.
  reloaded.removed("b");
  assert.equal(reloaded.stands("b"), false);
  assert.deepStrictEqual(Object.keys(JSON.parse(saved.get("vibe-talk.own-posts"))).sort(), ["a", "c"]);
  // Past the grace: forgotten as it is asked, though sent from this page it still is.
  now = 1000 + OWN_POST_GRACE_MS;
  assert.equal(page.stands("a"), false);
  assert.equal(page.sentAt("a"), undefined);
  assert.equal(page.sentFromHere("a"), true);
  const late = owner();
  late.load();
  assert.deepStrictEqual([late.stands("a"), late.stands("c")], [false, true]);
  // A full quota or a damaged copy costs only the device's copy.
  full = true;
  page.noteSent(["d"]);
  assert.equal(page.stands("d"), true);
  full = false;
  saved.set("vibe-talk.own-posts", "{not json");
  const damaged = owner();
  damaged.load();
  assert.equal(damaged.stands("c"), false);
  now += OWN_POST_GRACE_MS;
  page.removed("zz");
  damaged.noteSent([]);
  assert.equal(saved.has("vibe-talk.own-posts"), false, "nothing in its grace was still saved");
});

test("`#624 voice-page-modularity`: an outbox entry read back from the device, from the module alone", () => {
  const { outgoingFromSaved, savedWire } = OUTBOX;
  let asked = 0;
  const now = () => { asked += 1; return 5000; };
  const base = { id: "e1", channel: "c", text: " hi ", createdAt: 100, state: "failed", detail: "Refused." };
  for (const bad of [null, 7, "x", {}, { ...base, id: 1 }, { ...base, channel: "" }, { ...base, text: null }, { ...base, state: "posting" }]) {
    assert.equal(outgoingFromSaved(bad, now), null, `read back as an entry: ${JSON.stringify(bad)}`);
  }
  const failed = outgoingFromSaved(base, now);
  assert.deepStrictEqual(
    [failed.state, failed.remaining, failed.originView, failed.marksRead, failed.sendStartedAt, failed.detail, failed.mayHavePosted],
    ["failed", "hi", "main", null, 100, "Refused.", false]);
  assert.equal(asked, 0, "the clock was asked where no saved time was missing");
  // The page closed mid-send: only a POST that had started may have been delivered.
  const posting = outgoingFromSaved({ ...base, state: "sending", phase: "posting", createdAt: undefined }, now);
  assert.deepStrictEqual([posting.state, posting.mayHavePosted, posting.createdAt, posting.detail],
    ["unconfirmed", true, 5000, "This page closed before delivery was confirmed."]);
  for (const phase of ["queued", "placing"]) {
    const waiting = outgoingFromSaved({ ...base, state: "sending", phase }, now);
    assert.deepStrictEqual([waiting.state, waiting.mayHavePosted, waiting.detail],
      ["failed", false, "This page closed before this message was sent."]);
  }
  // An entry saved before marksRead marks what it answers; parts and wire keep only what is whole.
  const reply = outgoingFromSaved({ ...base, state: "sent", replyTo: "r", originView: "thread",
    parts: [{ id: "p", content: "a" }, { id: 2, content: "b" }, null], observedParts: ["p", 3],
    wire: { text: "w", replyTo: "", threadId: "t" }, serverMs: "12", upstreamMs: "soon", sentAt: 9 }, now);
  assert.deepStrictEqual(
    [reply.marksRead, reply.originView, reply.parts, reply.observedParts, reply.wire, reply.serverMs, reply.upstreamMs, reply.sentAt],
    ["r", "thread", [{ id: "p", content: "a" }], ["p"], { text: "w", replyTo: null, threadId: "t", postToMain: false, raw: false }, 12, null, 9]);
  // `#1052 post-to-main`: a saved top-level ask reads back as one; absent is an ordinary post.
  assert.equal(reply.postToMain, false);
  assert.equal(outgoingFromSaved({ ...base, postToMain: true }, now).postToMain, true);
  assert.deepStrictEqual(savedWire({ text: "w", postToMain: true }),
    { text: "w", replyTo: null, threadId: null, postToMain: true, raw: false });
  assert.equal(outgoingFromSaved({ ...base, replyTo: "r", marksRead: null }, now).marksRead, null);
  // `#3470 vibe-talk-system-messages`: the thread the marked message stands in reads back
  // beside it, post-to-main's null destination and all. An entry an earlier page saved has
  // none to remember, and a damaged one reads as none rather than as a thread.
  assert.equal(outgoingFromSaved({ ...base, replyTo: "r", marksRead: "r", marksReadThread: "weekly", postToMain: true }, now).marksReadThread, "weekly");
  assert.equal(reply.marksReadThread, null);
  assert.equal(outgoingFromSaved({ ...base, marksReadThread: 7 }, now).marksReadThread, null);
  assert.equal(outgoingFromSaved({ ...base, marksReadThread: "" }, now).marksReadThread, null);
  assert.equal(savedWire({ text: 3 }), null);
});

test("`#624 voice-page-modularity`: the message boxes' drafts, saved and taken back, from the module alone", () => {
  const { createChannelDrafts } = OUTBOX;
  const saved = new Map();
  let refuse = 0;
  let roomMade = 0;
  const storage = {
    getItem: (key) => saved.get(key) ?? null,
    setItem: (key, value) => { if (refuse > 0) refuse -= 1; else saved.set(key, value); },
    removeItem: (key) => saved.delete(key),
  };
  const make = () => createChannelDrafts({ storage, makeRoom: () => { roomMade += 1; } });
  const drafts = make();
  drafts.set('["c",null]', "hello");
  drafts.set('["c","t"]', "in a thread");
  assert.equal(saved.has("vibe-talk.channel-drafts"), false, "a set wrote to the device before a save");
  assert.equal(drafts.save(), true);
  assert.deepStrictEqual(JSON.parse(saved.get("vibe-talk.channel-drafts")), { '["c",null]': "hello", '["c","t"]': "in a thread" });
  // A full quota: the saved channel rows go once, and a second refusal is reported.
  drafts.delete('["c","t"]');
  refuse = 1;
  assert.equal(drafts.save(), true);
  assert.equal(roomMade, 1);
  refuse = 2;
  drafts.set('["d",null]', "lost");
  assert.equal(drafts.save(), false);
  assert.equal(roomMade, 2);
  // Another page takes back what the device kept; anything not a string is not a draft, and nor are blank
  // words (`#846 draft-chip-honest`).
  saved.set("vibe-talk.channel-drafts", JSON.stringify({ a: "kept", b: 3, c: "", d: " \n\t " }));
  const again = make();
  again.load();
  assert.deepStrictEqual([again.get("a"), again.get("b"), again.get("c"), again.get("d")], ["kept", undefined, undefined, undefined]);
  saved.set("vibe-talk.channel-drafts", "{not json");
  const damaged = make();
  damaged.load();
  assert.equal(damaged.get("a"), undefined);
});

test("`#624 voice-page-modularity`: what a send can do, and when its receipt goes, from the module alone", () => {
  const { editableSend, waitingItsTurn, unsentText, underDraft, sendSnippet, sentReceiptRetires, SENT_RECEIPT_MS, OWN_POST_GRACE_MS } = OUTBOX;
  const send = { id: "e", channel: "c", text: "all of it", parts: [], observedParts: [] };
  assert.equal(unsentText({ ...send, postedCount: 1, remaining: "the rest" }), "the rest");
  assert.equal(unsentText(send), "all of it");
  const queued = { ...send, state: "sending", phase: "queued" };
  assert.deepStrictEqual([waitingItsTurn(queued, false), waitingItsTurn(queued, true), waitingItsTurn({ ...queued, phase: "posting" }, false)],
    [true, false, false]);
  assert.deepStrictEqual([editableSend({ ...send, state: "failed" }, false), editableSend(queued, false), editableSend(queued, true)],
    [true, true, false]);
  assert.equal(editableSend({ ...send, state: "failed", mayHavePosted: true }, false), false, "a send that may have landed was editable");
  assert.equal(editableSend({ ...send, state: "unconfirmed" }, false), false);
  assert.deepStrictEqual([underDraft("draft  \n", "text"), underDraft("  ", "text"), underDraft(undefined, "text")],
    ["draft\n\ntext", "text", "text"]);
  assert.equal(sendSnippet("short  one"), "short one");
  assert.equal(sendSnippet("the quick brown fox jumps over the lazy dog"), "the quick brown fox jumps…");
  assert.equal(sendSnippet("abcdefghijklmnopqrstuvwxyz0123456789"), "abcdefghijklmnopqrstuvwxyz0…");
  // A receipt: gone once read back whole, or past the grace; where the store keeps own posts, once
  // shown long enough and every part is drawn or stored in the selected channel.
  let now = 1000;
  const view = (over = {}) => ({ now: () => now, keepsOwnPosts: () => true, selectedChannel: () => "c", storedIn: () => new Set(["p2"]), ...over });
  const sent = { ...send, state: "sent", sentAt: 1000, parts: [{ id: "p1" }, { id: "p2" }] };
  const none = new Set();
  assert.equal(sentReceiptRetires({ ...sent, state: "failed" }, none, view()), false);
  assert.equal(sentReceiptRetires({ ...sent, parts: [] }, none, view()), false);
  assert.equal(sentReceiptRetires({ ...sent, observedParts: ["p1", "p2"] }, none, view()), true);
  now = 1000 + SENT_RECEIPT_MS - 1;
  assert.equal(sentReceiptRetires(sent, new Set(["p1"]), view()), false, "a receipt went before it was shown long enough");
  now = 1000 + SENT_RECEIPT_MS;
  assert.equal(sentReceiptRetires(sent, new Set(["p1"]), view()), true);
  assert.equal(sentReceiptRetires(sent, none, view()), false, "a part neither drawn nor stored retired its receipt");
  assert.equal(sentReceiptRetires(sent, new Set(["p1"]), view({ keepsOwnPosts: () => false })), false);
  assert.equal(sentReceiptRetires(sent, new Set(["p1", "p2"]), view({ selectedChannel: () => "other" })), false);
  assert.equal(sentReceiptRetires(sent, new Set(["p1"]), view({ storedIn: () => null })), false);
  now = 1000 + OWN_POST_GRACE_MS;
  assert.equal(sentReceiptRetires(sent, none, view({ keepsOwnPosts: () => false })), true);
});

test("`#624 voice-page-modularity`: the outbox's entries, order, changes and saved copy, from the module alone", () => {
  const { createOutboxStore } = OUTBOX;
  const saved = new Map();
  let refuse = 0;
  let roomMade = 0;
  const storage = {
    getItem: (key) => saved.get(key) ?? null,
    setItem: (key, value) => { if (refuse > 0) refuse -= 1; else saved.set(key, value); },
    removeItem: (key) => saved.delete(key),
  };
  const outbox = createOutboxStore({ storage, makeRoom: () => { roomMade += 1; }, keepsOwnPosts: (channel) => channel === "threaded" });
  const a = { id: "a", channel: "flat", state: "failed", createdAt: 1 };
  const b = { id: "b", channel: "threaded", state: "sent", createdAt: 2 };
  const c = { id: "c", channel: "threaded", state: "sending", createdAt: 3 };
  outbox.add(a);
  outbox.add(c);
  outbox.add(b);
  assert.deepStrictEqual([...outbox.ids()], ["a", "c", "b"], "not in the order written");
  assert.equal(outbox.get("c"), c, "the outbox held a copy, not the page's own entry");
  assert.deepStrictEqual([outbox.has("b"), outbox.size(), outbox.version()], [true, 3, 0]);
  // A save moves the version and leaves out a confirmed send where the store keeps own posts.
  assert.equal(outbox.save(), true);
  assert.deepStrictEqual(JSON.parse(saved.get("vibe-talk.outgoing-messages")).map((entry) => entry.id), ["a", "c"]);
  assert.deepStrictEqual([outbox.version(), outbox.storageOkay()], [1, true]);
  outbox.touch();
  assert.equal(outbox.version(), 2);
  // Removing while walking passes the removed entry over; putting one back puts it where it was written.
  for (const entry of outbox.values()) if (entry.id === "a") outbox.remove("c");
  assert.deepStrictEqual([...outbox.ids()], ["a", "b"]);
  outbox.remove("a");
  outbox.putBackInOrder(a);
  outbox.putBackInOrder(c);
  assert.deepStrictEqual([...outbox.ids()], ["a", "b", "c"]);
  // A full quota gives up the saved rows once; a second refusal is reported, and remembered. (The
  // copy already there is cleared each time: a refused write that reads back the same copy stands.)
  saved.clear();
  refuse = 1;
  assert.equal(outbox.save(), true);
  assert.equal(roomMade, 1);
  saved.clear();
  refuse = 2;
  assert.equal(outbox.save(), false);
  assert.deepStrictEqual([roomMade, outbox.storageOkay()], [2, false]);
  assert.equal(outbox.save(), true);
  assert.deepStrictEqual(outbox.saved().map((entry) => entry.id), ["a", "c"]);
  outbox.refused();
  assert.equal(outbox.storageOkay(), false);
  saved.set("vibe-talk.outgoing-messages", "{not json");
  assert.throws(() => outbox.saved());
});

test("`#624 voice-page-modularity`: the reply drafts are kept by message id, and a new thread's tick only for this session", () => {
  const { createReplyDrafts, DRAFTS_KEY } = OUTBOX;
  assert.equal(DRAFTS_KEY, "vibe-talk.voice.drafts");
  const kept = new Map([[DRAFTS_KEY, JSON.stringify({ 101: "half a thought", 102: "", 103: 7, 105: "  \n " })]]);
  let full = false;
  let roomMade = 0;
  const storage = {
    getItem: (key) => kept.get(key) ?? null,
    setItem: (key, value) => { if (full) throw new Error("quota"); kept.set(key, value); },
    removeItem: (key) => kept.delete(key),
  };
  const drafts = createReplyDrafts({ storage, makeRoom: () => { roomMade += 1; full = false; } });
  drafts.load();
  assert.deepStrictEqual([drafts.has("101"), drafts.get("101"), drafts.has("102"), drafts.has("103"), drafts.has("105")],
    [true, "half a thought", false, false, false], "an empty, blank (#846 draft-chip-honest) or non-text draft was taken back");
  drafts.set("104", "another");
  drafts.delete("101");
  assert.equal(drafts.save(), true);
  assert.deepStrictEqual(JSON.parse(kept.get(DRAFTS_KEY)), { 104: "another" });
  full = true;
  assert.equal(drafts.save(), true, "the saved rows' room was not given up for the drafts");
  assert.equal(roomMade, 1);
  storage.setItem = () => { throw new Error("refused"); };
  assert.equal(drafts.save(), false, "a refused write said the drafts were kept");
  assert.equal(drafts.get("104"), "another", "a refused write lost the draft for this page");
  // The tick goes with the draft, only for this session.
  assert.equal(drafts.startsThread("104"), false);
  drafts.setStartsThread("104", true);
  assert.equal(drafts.startsThread("104"), true);
  drafts.setStartsThread("104", false);
  assert.equal(drafts.startsThread("104"), false);
  // A record that does not parse leaves none.
  const broken = createReplyDrafts({ storage: { getItem: () => "{not json", setItem() {}, removeItem() {} }, makeRoom() {} });
  broken.load();
  assert.equal(broken.has("101"), false);
});

test("`#624 voice-page-modularity`: the threads sends in the outbox go into, counted once for each change", () => {
  const { createPendingThreads } = OUTBOX;
  let version = 1;
  let channel = "c";
  let threadReplies = true;
  let worked = 0;
  const sends = [
    { channel: "c", threadId: "t1", remaining: 1, createdAt: 10 },
    { channel: "c", continueIn: "t2", remaining: 1, createdAt: 30 },
    { channel: "c", replyTo: "m1", remaining: 1, createdAt: 20 },
    { channel: "c", threadId: "t1", remaining: 1, createdAt: 40, state: "sent" },
    { channel: "c", threadId: "t1", remaining: 0, createdAt: 50 },
    { channel: "c", threadId: "t1", remaining: 1, createdAt: 60, echoed: true },
    { channel: "d", threadId: "t1", remaining: 1, createdAt: 70 },
    { channel: "c", replyTo: "m2", remaining: 1, createdAt: 80 },
  ];
  const store = { channel: "c", messages: [{ id: "m1", thread: { id: "t1" } }, { id: "m2" }] };
  const pending = createPendingThreads({
    channel: () => channel,
    outboxVersion: () => version,
    sends: () => { worked += 1; return sends; },
    store: () => store,
    repliesInThread: () => threadReplies,
    threadRecordOf: (message) => message.thread || null,
    idOf: (message) => message.id,
  });
  assert.equal(pending.threadOf(sends[2]), "t1", "a thread reply did not go into its message's thread");
  assert.equal(pending.threadOf(sends[7]), null, "a message with no thread record was given one");
  assert.deepStrictEqual([pending.into("t1"), pending.into("t2"), pending.into("t9")], [2, 1, 0]);
  assert.deepStrictEqual([...pending.times()], [["t1", 20], ["t2", 30]]);
  assert.equal(pending.key(), "c t1=2 t2=1");
  // `#624 voice-page-modularity`: the rows passed over for it once, and not again until the key moves.
  assert.deepStrictEqual([pending.noteDrawn(), pending.noteDrawn()], [true, false]);
  pending.into("t1");
  assert.equal(worked, 1, "the counts were worked out again with nothing changed");
  version = 2;
  threadReplies = false;
  assert.equal(pending.into("t1"), 1, "a reply on a service without thread replies counted in a thread");
  assert.equal(worked, 2);
  channel = "d";
  assert.equal(pending.into("t1"), 1);
  assert.equal(pending.key(), "d t1=1");
});

test("`#624 voice-page-modularity`: a dismissed send's Undo is offered for SEND_UNDO_MS, one at a time", () => {
  const { createSendUndo, SEND_UNDO_MS } = OUTBOX;
  const timers = [];
  let ended = 0;
  const undo = createSendUndo({
    clock: { setTimeout: (run, ms) => { timers.push({ run, ms }); return timers.length; }, clearTimeout: (h) => { timers[h - 1] = null; } },
    ended: () => { ended += 1; },
  });
  assert.equal(undo.current(), null);
  undo.offer({ id: "o1", hold: null, at: 1 });
  assert.deepStrictEqual({ ...undo.current(), timer: undefined }, { id: "o1", hold: null, at: 1, timer: undefined });
  assert.equal(timers[0].ms, SEND_UNDO_MS);
  undo.offer({ id: "o2", hold: { at: 5 }, at: 2 });
  assert.equal(timers[0], null, "a new offer replaces the one up");
  assert.equal(undo.current().id, "o2");
  timers[1].run();
  assert.equal(undo.current(), null, "the chip's time ran out");
  assert.equal(ended, 1);
  undo.offer({ id: "o3", hold: null, at: 3 });
  undo.end();
  assert.equal(timers[2], null);
  assert.equal(ended, 2);
});

test("`#819 voice-page-quoted-reply-and-draft-chip`: the draft ledger finds a channel's live drafts newest first, across a reload", () => {
  const { createDraftLedger, createChannelDrafts, DRAFT_LEDGER_KEY, QUICK_DRAFTS_KEY } = OUTBOX;
  const saved = new Map();
  const storage = { getItem: (key) => (saved.has(key) ? saved.get(key) : null), setItem: (key, value) => saved.set(key, String(value)), removeItem: (key) => saved.delete(key) };
  let clock = 1000;
  const ledger = createDraftLedger({ storage, makeRoom() {}, now: () => clock });
  ledger.touch("composer", '["c1",null]', "c1");
  clock = 2000;
  ledger.touch("reply", "m1", "c1");
  clock = 3000;
  ledger.touch("quick", "c1\nm2\nwords", "c1");
  ledger.touch("reply", "m9", "c2");
  const live = new Set(['["c1",null]', "m1", "c1\nm2\nwords", "m9"]);
  assert.deepStrictEqual(ledger.inChannel("c1", (entry) => live.has(entry.key)).map((entry) => entry.kind), ["quick", "reply", "composer"]);
  live.delete("m1");
  assert.deepStrictEqual(ledger.inChannel("c1", (entry) => live.has(entry.key)).map((entry) => entry.key), ["c1\nm2\nwords", '["c1",null]'],
    "a draft its store no longer holds is not offered");
  ledger.drop("quick", "c1\nm2\nwords");
  assert.equal(ledger.has("quick", "c1\nm2\nwords"), false);
  ledger.prune((entry) => entry.key !== "m9");
  assert.equal(ledger.has("reply", "m9"), false, "a draft its store no longer holds is let go of");
  assert.equal(ledger.has("reply", "m1"), true);
  assert.equal(ledger.save(), true);
  assert.ok(saved.has(DRAFT_LEDGER_KEY));
  const again = createDraftLedger({ storage, makeRoom() {}, now: () => 0 });
  again.load();
  assert.deepStrictEqual(again.inChannel("c1", () => true).map((entry) => [entry.kind, entry.at]), [["reply", 2000], ["composer", 1000]]);
  saved.set(DRAFT_LEDGER_KEY, "{broken");
  const broken = createDraftLedger({ storage, makeRoom() {}, now: () => 0 });
  broken.load();
  assert.deepStrictEqual(broken.inChannel("c1", () => true), [], "a damaged record leaves an empty ledger");
  // The quick replies' drafts: the boxes' kind of store under their own key.
  const quick = createChannelDrafts({ storage, makeRoom() {}, key: QUICK_DRAFTS_KEY });
  quick.set("c1\nm2\nwords", "half a thought");
  assert.equal(quick.save(), true);
  assert.deepStrictEqual(JSON.parse(saved.get(QUICK_DRAFTS_KEY)), { "c1\nm2\nwords": "half a thought" });
  assert.deepStrictEqual(quick.keys(), ["c1\nm2\nwords"]);
});

test("`#819 voice-page-quoted-reply-and-draft-chip`: the Draft chip's round goes newest first, on from the last, and starts again in another channel", () => {
  const { createDraftRound } = OUTBOX;
  const round = createDraftRound();
  const drafts = [{ kind: "reply", key: "m2" }, { kind: "quick", key: "c1\nm1\nq" }, { kind: "composer", key: '["c1",null]' }];
  assert.equal(round.next([], "c1"), null);
  assert.deepStrictEqual([0, 1, 2, 3].map(() => round.next(drafts, "c1").key), ["m2", "c1\nm1\nq", '["c1",null]', "m2"]);
  assert.equal(round.next(drafts, "c2").key, "m2", "another channel starts at its newest");
  assert.equal(round.next(drafts.slice(1), "c2").key, "c1\nm1\nq", "the last one gone, the round starts at the newest");
  // `#846 draft-chip-honest`. The drafts on screen are passed over, and the round keeps its place among them all:
  // the one just opened is on screen, and the next tap goes on from it, not back to the newest.
  const offered = createDraftRound();
  let onScreen = new Set(['["c1",null]']);
  const offers = (draft) => !onScreen.has(draft.key);
  assert.equal(offered.next(drafts, "c1", offers).key, "m2");
  onScreen = new Set(["m2"]);
  assert.equal(offered.next(drafts, "c1", offers).key, "c1\nm1\nq", "the round went back to the newest");
  onScreen = new Set(["m2", "c1\nm1\nq"]);
  assert.equal(offered.next(drafts, "c1", offers).key, '["c1",null]', "a draft off screen again was not offered");
  onScreen = new Set(drafts.map((draft) => draft.key));
  assert.equal(offered.next(drafts, "c1", offers), null, "with every draft on screen there is nothing to offer");
});

test("`#624 voice-page-modularity`: the outbox pump runs one pass at a time, going round again for a pass asked during one", () => {
  const { createOutboxPump, createSendNumbers } = OUTBOX;
  const pump = createOutboxPump();
  const passes = [];
  let asks = 2;
  const pass = () => {
    passes.push(passes.length);
    if (asks > 0) {
      asks -= 1;
      pump.pump(() => passes.push("nested"));
    }
  };
  pump.pump(pass);
  assert.deepStrictEqual(passes, [0, 1, 2], "a pass asked during one made it go round, never nesting");
  assert.throws(() => pump.pump(() => { throw new Error("start failed"); }), /start failed/);
  pump.pump(() => passes.push("after"));
  assert.equal(passes.at(-1), "after", "a throw leaves the pump idle for the next");
  const numbers = createSendNumbers();
  assert.deepStrictEqual([numbers.next(), numbers.next()], [1, 2]);
});

test("unconfirmed sends: every id in the outbox asked once per load, a later call asks nothing", () => {
  const ids = new Set(["a", "b"]);
  const asked = [];
  const sends = OUTBOX.createUnconfirmedSends({
    ids: () => ids.values(),
    settle: (id) => {
      asked.push(id);
      // An id that turns up during the walk is not part of it: the walk is over the ids as they were.
      if (id === "a") ids.add("a2");
    },
  });
  sends.settleOnce();
  assert.deepStrictEqual(asked, ["a", "b"], "a copy of the ids is walked, so an entry added by an ask is not asked about");
  ids.add("c");
  sends.settleOnce();
  assert.deepStrictEqual(asked, ["a", "b"], "once per load");
});

test("`#892 voice-page-optimistic-done`: the Done writes not yet answered are kept on the device, each page its own, and handed over once a page has gone: its owner's, none older than a day", () => {
  const { createInboxWriteLedger, INBOX_WRITES_KEY, INBOX_PAGE_GONE_MS } = OUTBOX;
  const kept = new Map();
  const storage = { getItem: (k) => kept.get(k) ?? null, setItem: (k, v) => kept.set(k, v), removeItem: (k) => kept.delete(k) };
  let now = 1_000_000_000;
  let roomMade = 0;
  const ledgerOf = (page, store = storage) => createInboxWriteLedger({ storage: store, now: () => now, makeRoom: () => { roomMade += 1; }, page });
  const saved = () => (JSON.parse(kept.get(INBOX_WRITES_KEY) || "{}").writes || []).map((one) => [one.page, one.kind, one.messages, one.owner]);
  const a = ledgerOf("a");
  const done = a.add("dismiss", "c1", ["1", "2"], "me");
  const back = a.add("restore", "c1", ["2"], "me");
  assert.notEqual(done, back, "two writes were given one id");
  assert.deepStrictEqual(saved(), [["a", "dismiss", ["1", "2"], "me"], ["a", "restore", ["2"], "me"]], "a write was not on the device at once, in order");
  a.settle(done);
  assert.deepStrictEqual(saved(), [["a", "restore", ["2"], "me"]], "an answered write is still kept");
  assert.equal(a.size(), 1);

  // Page b opens beside a, which is still here: a's writes are a's, and b's own go beside them.
  const b = ledgerOf("b");
  assert.deepStrictEqual(b.takeLeftOver("me"), [], "a page took the writes of a page still here");
  b.add("dismiss", "c1", ["3"], "me");
  assert.deepStrictEqual(saved(), [["a", "restore", ["2"], "me"], ["b", "dismiss", ["3"], "me"]], "one page's write wrote over another's");
  // a goes quiet past the limit, still signing while it sends (`beat`) until then.
  now += INBOX_PAGE_GONE_MS;
  a.beat();
  assert.deepStrictEqual(ledgerOf("c").takeLeftOver("me"), [], "a page that signed just now was taken for gone");
  now += INBOX_PAGE_GONE_MS + 1;
  b.beat();
  const c = ledgerOf("c");
  const left = c.takeLeftOver("me");
  assert.deepStrictEqual(left.map((one) => [one.page, one.messages]), [["a", ["2"]]], "the writes of a page gone quiet were not handed over");
  assert.deepStrictEqual(saved(), [["b", "dismiss", ["3"], "me"]], "a page still here lost its writes, or a taken one stayed");
  assert.deepStrictEqual(ledgerOf("d").takeLeftOver("me"), [], "what was left over was handed over twice");
  // Kept again as it is sent, under the time it was first made, so a write never outlives its day.
  c.add(left[0].kind, left[0].channel, left[0].messages, left[0].owner, left[0].at);
  assert.equal(JSON.parse(kept.get(INBOX_WRITES_KEY)).writes.at(-1).at, left[0].at, "a write sent again took a new birthday");
  // A page going hands its own over at once.
  b.leave();
  assert.deepStrictEqual(ledgerOf("e").takeLeftOver("me").map((one) => one.messages), [["3"]], "a page that left kept its writes from the next");

  // Only the owner's, none stale, none malformed; the rest forgotten.
  kept.set(INBOX_WRITES_KEY, JSON.stringify({ beats: {}, writes: [
    { id: "w1", kind: "dismiss", channel: "c1", messages: ["7"], at: now - 1000, owner: "me", page: "old" },
    { id: "w2", kind: "dismiss", channel: "c1", messages: ["8"], at: now - 1000, owner: "someone else", page: "old" },
    { id: "w3", kind: "dismiss", channel: "c1", messages: ["9"], at: now - 25 * 60 * 60 * 1000, owner: "me", page: "old" },
    { id: "w4", kind: "sideways", channel: "c1", messages: ["10"], at: now, owner: "me", page: "old" },
    { id: "w5", kind: "restore", channel: "c2", messages: [], at: now, owner: "me", page: "old" },
  ] }));
  assert.deepStrictEqual(ledgerOf("f").takeLeftOver("me").map((one) => one.id), ["w1"], "another owner's, a stale or a malformed write was handed over");
  assert.deepStrictEqual(saved(), [], "what was not handed over was kept");
  const g = ledgerOf("g");
  g.add("dismiss", "c1", ["11"], "me");
  g.clear();
  assert.deepStrictEqual(saved(), [], "another credential found this one's writes");

  // A full device: room is made once, and the write kept after it.
  let full = true;
  const tight = { getItem: storage.getItem, removeItem: storage.removeItem,
    setItem: (k, v) => { if (full) { full = false; throw new Error("QuotaExceededError"); } kept.set(k, v); } };
  ledgerOf("h", tight).add("dismiss", "c1", ["13"], "me");
  assert.equal(roomMade, 1, "a full device did not make room");
  assert.deepStrictEqual(saved().at(-1), ["h", "dismiss", ["13"], "me"], "the write was not kept once room was made");
});

test("`#892 voice-page-optimistic-done`: a write the server never answered goes again by itself, waiting 1 s and doubling to 30 s; the server's own refusal is thrown at once", async () => {
  const { retryingWrite, transientWriteFailure, inboxRetryWait } = OUTBOX;
  assert.deepStrictEqual([1, 2, 3, 4, 5, 6, 7, 20].map(inboxRetryWait), [1000, 2000, 4000, 8000, 16000, 30000, 30000, 30000]);
  assert.equal(transientWriteFailure({ network: true }), true, "a request that never reached the server does not go again");
  assert.equal(transientWriteFailure({ gatewayStatus: 502 }), true, "a proxy's page in the server's place does not go again");
  for (const status of [408, 429, 503, 504]) assert.equal(transientWriteFailure({ status }), true, `${status} does not go again`);
  for (const status of [400, 401, 403, 404, 409, 500, 502]) assert.equal(transientWriteFailure({ status }), false, `the server's ${status} went again instead of being taken back`);
  assert.equal(transientWriteFailure(null), false);
  const waits = [];
  const waiting = [];
  let failures = [{ network: true }, { status: 503 }];
  const answer = await retryingWrite(async () => {
    const failure = failures.shift();
    if (failure) throw Object.assign(new Error("unanswered"), failure);
    return "taken";
  }, { stands: () => true, wait: async (ms) => { waits.push(ms); }, waiting: (_error, attempt) => waiting.push(attempt) });
  assert.deepStrictEqual([answer, waits, waiting], ["taken", [1000, 2000], [1, 2]]);
  failures = [{ network: true }, { status: 502 }];
  await assert.rejects(retryingWrite(async () => { throw Object.assign(new Error("refused"), failures.shift()); },
    { stands: () => true, wait: async () => {}, waiting: () => {} }), /refused/, "the server's refusal was not thrown");
});

test("`#2884 vibe-talk-scheduled-send-and-drafts-list`: the ledger lists every channel's live drafts newest first, and the queries add the stores' unnamed drafts with their channel", () => {
  const { createDraftLedger, createDraftQueries } = OUTBOX;
  const saved = new Map();
  const storage = { getItem: (key) => (saved.has(key) ? saved.get(key) : null), setItem: (key, value) => saved.set(key, String(value)), removeItem: (key) => saved.delete(key) };
  let clock = 1000;
  const ledger = createDraftLedger({ storage, makeRoom() {}, now: () => clock });
  ledger.touch("composer", '["c1",null]', "c1");
  clock = 2000;
  ledger.touch("reply", "m9", "c2");
  clock = 3000;
  ledger.touch("quick", "c1\nm2\nwords", "c1");
  const live = new Set(['["c1",null]', "m9", "c1\nm2\nwords"]);
  assert.deepStrictEqual(ledger.all((entry) => live.has(entry.key)).map((entry) => [entry.kind, entry.channel]),
    [["quick", "c1"], ["reply", "c2"], ["composer", "c1"]], "the ledger does not list every channel, newest first");
  live.delete("m9");
  assert.deepStrictEqual(ledger.all((entry) => live.has(entry.key)).map((entry) => entry.key), ["c1\nm2\nwords", '["c1",null]'],
    "a draft its store no longer holds is listed");

  // The stores hold drafts the ledger does not name: a box in channel c3, a quick reply in c4, and a
  // reply to a message the channel on screen (c1) holds; a reply to a message it does not hold is left out.
  const composer = new Map([['["c1",null]', "here"], ['["c3","t7"]', "in a thread there"]]);
  const quick = new Map([["c1\nm2\nwords", "quoted"], ["c4\nm5\nquote", "quoted there"]]);
  const reply = new Map([["m9", "answer"], ["m11", "answer held here"], ["m12", "answer nowhere"]]);
  const queries = createDraftQueries({
    ledger,
    composerDraft: (key) => composer.get(key), composerDraftKeys: () => composer.keys(),
    replyDraft: (key) => reply.get(key), replyDraftIds: () => reply.keys(),
    quickDraft: (key) => quick.get(key), quickDraftKeys: () => quick.keys(),
    quickDraftMessage: (key) => key.split("\n")[1],
    storeNow: () => ({ channel: "c1", removed: new Set(), messages: [{ id: "m11" }] }),
    selectedChannelId: () => "c1",
  });
  assert.deepStrictEqual(queries.draftsEverywhere().map((draft) => [draft.kind, draft.key, draft.channel]), [
    ["quick", "c1\nm2\nwords", "c1"],
    ["reply", "m9", "c2"],
    ["composer", '["c1",null]', "c1"],
    ["composer", '["c3","t7"]', "c3"],
    ["quick", "c4\nm5\nquote", "c4"],
    ["reply", "m11", "c1"],
  ], "every channel's drafts, the ledger's first, then the stores' with their channel");
  assert.deepStrictEqual(queries.draftsHere().map((draft) => draft.key), ["c1\nm2\nwords", '["c1",null]', "m11"],
    "the channel on screen's drafts changed");
});

test("`#624 voice-page-modularity`: loading restores a saved send as decoded and never replays it, from the module alone", () => {
  const { createOutboxLoads, createDraftQueries, createOutboxStore } = OUTBOX;
  const saved = new Map([["vibe-talk.outgoing-messages", JSON.stringify([{
      id: "key-1", channel: "c", threadId: null, placement: null, replyTo: null, marksRead: null,
      originView: "main", text: "hello", remaining: "hello", state: "failed", phase: "",
      createdAt: 1, postedCount: 0, parts: [], observedParts: [], keyedOnly: true,
      mayHavePosted: false, continueIn: null, wire: null, sentAt: 0, sendStartedAt: 0,
      serverMs: null, upstreamMs: null, postToMain: true, futureField: { keep: 1 },
    }])]]);
  const storage = {
    getItem: (key) => saved.get(key) ?? null,
    setItem: (key, value) => saved.set(key, value),
    removeItem: (key) => saved.delete(key),
  };
  const store = createOutboxStore({ storage, makeRoom: () => {}, keepsOwnPosts: () => true });
  let scheduled = 0;
  const loads = createOutboxLoads({
    store, now: () => 1000, clock: { setTimeout: () => 0, clearTimeout: () => {} },
    blocker: () => null, credential: () => "cred", noteQueuedUnder: () => {}, keepsOwnPosts: () => true,
    selectedChannel: () => "c", storedIn: () => new Set(),
    schedule: () => { scheduled += 1; }, retryPending: () => false,
    testKey: (id) => id.startsWith("key-"), onChange: () => {},
    observations: new Map(),
  });
  loads.load();
  const [entry] = [...store.values()];
  assert.equal(entry.state, "failed");
  // Unknown saved fields are saved.ts decode's business (#1052 extends it for postToMain);
  // loading itself stores the decoded entry as-is and only touches state/phase/detail.
  assert.equal(scheduled, 0, "loading must never replay a POST");
  const queries = createDraftQueries({
    ledger: { inChannel: () => [], all: () => [] },
    composerDraft: () => "words", composerDraftKeys: () => [],
    replyDraft: () => undefined, replyDraftIds: () => [],
    quickDraft: () => undefined, quickDraftKeys: () => [],
    quickDraftMessage: () => "", storeNow: () => ({ channel: "c", removed: new Set(), messages: [] }),
    selectedChannelId: () => "c",
  });
  assert.equal(queries.draftHeld({ kind: "composer", key: "k", channel: "c", at: 0 }), true);
});

test("`#624 voice-page-modularity`: dispatch arms its own retries at 3 s, 6 s, 12 s and 20 s, while a send behind it has no retry of its own", async () => {
  const { createOutboxDispatch, createOutboxStore } = OUTBOX;
  assert.equal(typeof createOutboxDispatch, "function", "the send service is not a module yet");
  let now = 100000;
  const timers = [];
  const clock = {
    setTimeout: (run, ms) => {
      const timer = { run, ms, at: now + ms, cleared: false };
      timers.push(timer);
      return timer;
    },
    clearTimeout: (timer) => { if (timer) timer.cleared = true; },
  };
  const advanceTo = (at) => {
    now = at;
    for (const timer of timers.filter((one) => !one.cleared && one.at <= now).sort((a, b) => a.at - b.at)) {
      timer.cleared = true;
      timer.run();
    }
  };
  const flush = async () => { for (let i = 0; i < 30; i += 1) await Promise.resolve(); };
  const saved = new Map();
  const storage = {
    getItem: (key) => saved.get(key) ?? null,
    setItem: (key, value) => saved.set(key, value),
    removeItem: (key) => saved.delete(key),
  };
  const store = createOutboxStore({ storage, makeRoom: () => {}, keepsOwnPosts: () => false });
  const calls = [];
  let aAttempts = 0;
  const api = async (_path, options) => {
    calls.push(options.body);
    if (options.body.text === "A" && aAttempts++ < 4) {
      return { error: "post_failed", detail: "the service did not answer" };
    }
    return { parts: [{ id: `${options.body.text}-1`, content: options.body.text, channel_id: "c", author_id: "me" }] };
  };
  let placed = 0;
  const dispatch = createOutboxDispatch({
    store, observations: new Map(), now: () => now, clock,
    cancellation: { create: () => { let aborted = false; return { signal: { get aborted() { return aborted; } }, abort() { aborted = true; } }; } },
    random: () => 0.5, api, token: () => "tok", identity: () => "me", online: () => true, serverBoot: () => "boot-test",
    channelWritable: () => true, originView: () => "main", persist: () => store.save(),
    renderOutgoing: () => {}, renderRows: () => {},
    placeReplyTarget: async () => { placed += 1; return "thread"; },
    postsOnce: () => true, serviceOf: () => "upstream",
    readableFailure: (error) => String(error.message || ""), readableCause: (detail) => String(detail || ""),
    refusalWords: () => "", redact: (text) => text, threadOf: () => null,
    noteOwnSent: () => {}, armSentReceipt: () => {}, selectedChannel: () => "c", inDiscord: () => false,
    followsNewest: () => false, noteSelfAuthor: () => {}, noteStartsRead: () => {}, appendPart: () => {},
    scrollToNewest: () => {}, markSentRead: () => {}, reportColumnReply: () => {},
    columnReplies: new Map(), quietly: (run) => run(),
  });
  const request = (text) => ({ channel: "c", threadId: null, replyTo: null, text, marksRead: null });
  void dispatch.queue(request("A"));
  await flush();
  const [a] = [...store.values()];
  void dispatch.queue(request("B"));
  await flush();
  const b = [...store.values()].find((entry) => entry.text === "B");
  assert.deepStrictEqual(calls.map((body) => body.text), ["A"], "B went before A");
  assert.equal(dispatch.blocker(b), a, "B was not waiting behind A");
  assert.equal(dispatch.retryOf(b.id), undefined, "a blocked send was armed with a retry of its own");

  const armedAt = [];
  let previousAt = 100000;
  for (const wait of [3000, 6000, 12000, 20000]) {
    const retry = dispatch.retryOf(a.id);
    assert.ok(retry, "A's automatic retry was not armed");
    armedAt.push(retry.at - previousAt);
    previousAt = retry.at;
    assert.deepStrictEqual(calls.map((body) => body.text).filter((text) => text === "B"), [], "B went while A waited to retry");
    advanceTo(retry.at);
    await flush();
    assert.equal(dispatch.retryOf(b.id), undefined, "B acquired its own retry while blocked");
    void wait;
  }
  assert.deepStrictEqual(armedAt, [3000, 6000, 12000, 20000], "the automatic waits were not 3 s, 6 s, 12 s, then 20 s");
  assert.deepStrictEqual(calls.map((body) => body.text), ["A", "A", "A", "A", "A", "B"],
    "A did not land before the send written behind it");
  assert.equal(placed, 0);
});

test("`#1052 post-to-main`: dispatch does not place a ticked top-level reply, and keeps its flag on the wire", async () => {
  const { createOutboxDispatch, createOutboxStore } = OUTBOX;
  assert.equal(typeof createOutboxDispatch, "function", "the send service is not a module yet");
  const saved = new Map();
  const storage = {
    getItem: (key) => saved.get(key) ?? null,
    setItem: (key, value) => saved.set(key, value),
    removeItem: (key) => saved.delete(key),
  };
  const store = createOutboxStore({ storage, makeRoom: () => {}, keepsOwnPosts: () => false });
  const calls = [];
  const marked = [];
  let placed = 0;
  const dispatch = createOutboxDispatch({
    store, observations: new Map(), now: () => 100000,
    clock: { setTimeout: () => ({}), clearTimeout: () => {} },
    cancellation: { create: () => null }, random: () => 0.5,
    api: async (_path, options) => {
      calls.push(options.body);
      return { parts: [{ id: `p${calls.length}`, content: options.body.text, channel_id: "c", author_id: "me" }] };
    },
    token: () => "tok", identity: () => "me", online: () => true, serverBoot: () => "boot-test",
    channelWritable: () => true, originView: () => "main", persist: () => store.save(),
    renderOutgoing: () => {}, renderRows: () => {},
    placeReplyTarget: async (entry) => { placed += 1; return entry.replyTo === "m3" ? null : "thread"; },
    postsOnce: () => true, serviceOf: () => "upstream",
    readableFailure: (error) => String(error.message || ""), readableCause: (detail) => String(detail || ""),
    refusalWords: () => "", redact: (text) => text, threadOf: () => null,
    noteOwnSent: () => {}, armSentReceipt: () => {}, selectedChannel: () => "c", inDiscord: () => false,
    followsNewest: () => false, noteSelfAuthor: () => {}, noteStartsRead: () => {}, appendPart: () => {},
    scrollToNewest: () => {},
    markSentRead: (entry) => marked.push({ marksRead: entry.marksRead, marksReadThread: entry.marksReadThread, threadId: entry.threadId }),
    reportColumnReply: () => {},
    columnReplies: new Map(), quietly: (run) => run(),
  });
  // `#3470 vibe-talk-system-messages`: a reply the stream left unplaced learns its target's
  // thread from placement, the first moment anything could name it, and its mark carries it.
  await dispatch.queue({
    channel: "c", threadId: null, replyTo: "m0", text: "placed", marksRead: "m0", marksReadThread: null,
    placement: "unknown",
  });
  assert.equal(placed, 1, "the premise is an unplaced reply placed");
  assert.deepStrictEqual(marked, [{ marksRead: "m0", marksReadThread: "thread", threadId: "thread" }],
    "placement didn't teach the entry which thread its mark stands in");
  await dispatch.queue({
    channel: "c", threadId: null, replyTo: "m1", text: "promoted", marksRead: "m1", marksReadThread: "weekly",
    placement: "unknown", postToMain: true,
  });
  const entry = [...store.values()].find((one) => one.text === "promoted");
  assert.equal(placed, 1, "a post-to-main send was placed into a thread first");
  assert.deepStrictEqual(calls.at(-1), { text: "promoted", reply_to: "m1", post_to_main: true, idempotency_key: entry.id });
  assert.equal(entry.postToMain, true);
  assert.equal(entry.wire.postToMain, true);
  // Its destination is known, so dispatch never places it — the thread captured at queue
  // time is the only one its mark will ever have.
  assert.deepStrictEqual(marked.at(-1), { marksRead: "m1", marksReadThread: "weekly", threadId: null });
  // Placement read the channel itself, so it corrects a guard captured earlier
  // too. A root answers null, and that takes nothing away from a guard that
  // already names the thread it heads.
  await dispatch.queue({
    channel: "c", threadId: null, replyTo: "m2", text: "stale", marksRead: "m2", marksReadThread: "stale-X",
    placement: "unknown",
  });
  assert.deepStrictEqual(marked.at(-1), { marksRead: "m2", marksReadThread: "thread", threadId: "thread" },
    "placement left a stale guard standing beside the thread it found");
  await dispatch.queue({
    channel: "c", threadId: null, replyTo: "m3", text: "root", marksRead: "m3", marksReadThread: "weekly",
    placement: "unknown",
  });
  assert.deepStrictEqual(marked.at(-1), { marksRead: "m3", marksReadThread: "weekly", threadId: null },
    "a root's null placement took its guard away");
});

test("`#1135 raw-message-page`: a raw ask rides the wire once, is pinned there, and reads back from the device", async () => {
  const { createOutboxDispatch, createOutboxStore, outgoingFromSaved, savedWire } = OUTBOX;
  const saved = new Map();
  const storage = {
    getItem: (key) => saved.get(key) ?? null,
    setItem: (key, value) => saved.set(key, value),
    removeItem: (key) => saved.delete(key),
  };
  const store = createOutboxStore({ storage, makeRoom: () => {}, keepsOwnPosts: () => false });
  const calls = [];
  const dispatch = createOutboxDispatch({
    store, observations: new Map(), now: () => 100000,
    clock: { setTimeout: () => ({}), clearTimeout: () => {} },
    cancellation: { create: () => null }, random: () => 0.5,
    api: async (_path, options) => {
      calls.push(options.body);
      return { parts: [{ id: "p1", content: options.body.text, channel_id: "c", author_id: "me" }] };
    },
    token: () => "tok", identity: () => "me", online: () => true, serverBoot: () => "boot-test",
    channelWritable: () => true, originView: () => "main", persist: () => store.save(),
    renderOutgoing: () => {}, renderRows: () => {},
    placeReplyTarget: async () => "thread",
    postsOnce: () => true, serviceOf: () => "upstream",
    readableFailure: (error) => String(error.message || ""), readableCause: (detail) => String(detail || ""),
    refusalWords: () => "", redact: (text) => text, threadOf: () => null,
    noteOwnSent: () => {}, armSentReceipt: () => {}, selectedChannel: () => "c", inDiscord: () => false,
    followsNewest: () => false, noteSelfAuthor: () => {}, noteStartsRead: () => {}, appendPart: () => {},
    scrollToNewest: () => {}, markSentRead: () => {}, reportColumnReply: () => {},
    columnReplies: new Map(), quietly: (run) => run(),
  });
  // Unticked, the body is what it always was: no marker at all.
  await dispatch.queue({ channel: "c", threadId: null, replyTo: null, text: "ordinary", marksRead: null });
  const [plain] = [...store.values()];
  assert.deepStrictEqual(calls, [{ text: "ordinary", idempotency_key: plain.id }], "an ordinary send changed");
  assert.equal(plain.wire.raw, false);
  // Ticked, raw rides, and the first attempt pins it for every later one.
  await dispatch.queue({ channel: "c", threadId: null, replyTo: null, text: "/compact", marksRead: null, raw: true });
  const entry = [...store.values()].find((held) => held.text === "/compact");
  assert.deepStrictEqual(calls.at(-1), { text: "/compact", raw: true, idempotency_key: entry.id });
  assert.equal(entry.raw, true);
  assert.equal(entry.wire.raw, true);
  // Saved and read back, as after a reload: raw survives; absent is an ordinary post.
  const now = () => 5000;
  const base = { id: "x", channel: "c", text: "w", state: "failed" };
  assert.equal(outgoingFromSaved({ ...base, raw: true }, now).raw, true);
  assert.equal(outgoingFromSaved(base, now).raw, false, "an entry saved before raw posts raw");
  assert.deepStrictEqual(savedWire({ text: "w", raw: true }),
    { text: "w", replyTo: null, threadId: null, postToMain: false, raw: true });
  assert.equal(savedWire({ text: "w" }).raw, false);
});

test("`#2859 vibe-talk-composer-at-autocomplete`: a picked mention goes real on the wire, the row keeps @Name, raw keeps both", async () => {
  const { createOutboxDispatch, createOutboxStore, outgoingFromSaved } = OUTBOX;
  const saved = new Map();
  const storage = {
    getItem: (key) => saved.get(key) ?? null,
    setItem: (key, value) => saved.set(key, value),
    removeItem: (key) => saved.delete(key),
  };
  const store = createOutboxStore({ storage, makeRoom: () => {}, keepsOwnPosts: () => false });
  const calls = [];
  const dispatch = createOutboxDispatch({
    store, observations: new Map(), now: () => 100000,
    clock: { setTimeout: () => ({}), clearTimeout: () => {} },
    cancellation: { create: () => null }, random: () => 0.5,
    api: async (_path, options) => {
      calls.push(options.body);
      return { parts: [{ id: `p${calls.length}`, content: options.body.text, channel_id: "c", author_id: "me" }] };
    },
    token: () => "tok", identity: () => "me", online: () => true, serverBoot: () => "boot-test",
    channelWritable: () => true, originView: () => "main", persist: () => store.save(),
    renderOutgoing: () => {}, renderRows: () => {},
    placeReplyTarget: async () => "thread",
    postsOnce: () => true, serviceOf: () => "upstream",
    readableFailure: (error) => String(error.message || ""), readableCause: (detail) => String(detail || ""),
    refusalWords: () => "", redact: (text) => text, threadOf: () => null,
    noteOwnSent: () => {}, armSentReceipt: () => {}, selectedChannel: () => "c", inDiscord: () => false,
    followsNewest: () => false, noteSelfAuthor: () => {}, noteStartsRead: () => {}, appendPart: () => {},
    scrollToNewest: () => {}, markSentRead: () => {}, reportColumnReply: () => {},
    columnReplies: new Map(), quietly: (run) => run(),
  });
  const ada = [{ id: "U1", name: "Ada Lovelace" }];
  await dispatch.queue({ channel: "c", threadId: null, replyTo: null, text: "ask @Ada Lovelace and @Bo", marksRead: null, mentions: ada });
  const [picked] = [...store.values()];
  assert.deepStrictEqual(calls.map((body) => body.text), ["ask <@U1> and @Bo"], "the wire did not carry exactly the picked mention");
  assert.equal(picked.text, "ask @Ada Lovelace and @Bo", "the entry lost the words as written");
  assert.equal(picked.remaining, "ask <@U1> and @Bo");
  assert.deepStrictEqual(picked.mentions, ada);
  // A raw send goes exactly as typed, picks included in that.
  await dispatch.queue({ channel: "c", threadId: null, replyTo: null, text: "ask @Ada Lovelace", marksRead: null, raw: true, mentions: ada });
  assert.equal(calls.at(-1).text, "ask @Ada Lovelace", "a raw send converted its mention");
  assert.equal(calls.at(-1).raw, true);
  // Saved and read back, as after a reload: the picks survive; absent is none.
  const now = () => 5000;
  const base = { id: "x", channel: "c", text: "w", state: "failed" };
  assert.deepStrictEqual(outgoingFromSaved({ ...base, mentions: ada }, now).mentions, ada);
  assert.deepStrictEqual(outgoingFromSaved(base, now).mentions, [], "an entry saved before picks grew some");
  assert.deepStrictEqual(outgoingFromSaved({ ...base, mentions: [{ id: "U1" }, "junk"] }, now).mentions, [],
    "a malformed saved pick survived the read back");
});

test("`#2859 vibe-talk-composer-at-autocomplete`: picks are kept by draft key on the device and let go with the draft", () => {
  const { createMentionPicks } = OUTBOX;
  const saved = new Map();
  const storage = {
    getItem: (key) => saved.get(key) ?? null,
    setItem: (key, value) => saved.set(key, value),
    removeItem: (key) => saved.delete(key),
  };
  const picks = createMentionPicks({ storage, makeRoom: () => {} });
  picks.load();
  assert.deepStrictEqual(picks.get("k1"), []);
  picks.add("k1", { id: "U1", name: "Ada Lovelace" });
  picks.add("k1", { id: "U2", name: "Bo" });
  picks.add("k2", { id: "U3", name: "Cy" });
  assert.deepStrictEqual(picks.get("k1"), [{ id: "U1", name: "Ada Lovelace" }, { id: "U2", name: "Bo" }]);
  // A reload reads them back under the same keys.
  const again = createMentionPicks({ storage, makeRoom: () => {} });
  again.load();
  assert.deepStrictEqual(again.get("k1"), picks.get("k1"));
  assert.deepStrictEqual(again.get("k2"), [{ id: "U3", name: "Cy" }]);
  again.set("k1", [{ id: "U9", name: "Di" }]);
  assert.deepStrictEqual(again.get("k1"), [{ id: "U9", name: "Di" }], "a replaced draft kept its old picks");
  again.delete("k1");
  assert.deepStrictEqual(again.get("k1"), []);
  assert.deepStrictEqual(again.get("k2"), [{ id: "U3", name: "Cy" }], "letting one draft go took another's picks");
  again.set("k2", []);
  assert.deepStrictEqual(JSON.parse(saved.get("vibe-talk.mention-picks")), {}, "emptied picks stayed on the device");
});

test("`#2730 offline-send`: a browser that reports offline does not stop a send to a server that answers; a real failure still holds", async () => {
  const { createOutboxDispatch, createOutboxStore } = OUTBOX;
  const saved = new Map();
  const storage = {
    getItem: (key) => saved.get(key) ?? null,
    setItem: (key, value) => saved.set(key, value),
    removeItem: (key) => saved.delete(key),
  };
  const store = createOutboxStore({ storage, makeRoom: () => {}, keepsOwnPosts: () => false });
  const calls = [];
  let reachable = true;
  const dispatch = createOutboxDispatch({
    store, observations: new Map(), now: () => 100000,
    clock: { setTimeout: () => ({}), clearTimeout: () => {} },
    cancellation: { create: () => null }, random: () => 0.5,
    api: async (_path, options) => {
      calls.push(options.body);
      // What the page's api wrapper throws when the request never reached the server.
      if (!reachable) throw Object.assign(new TypeError("Failed to fetch"), { network: true });
      return { parts: [{ id: `p${calls.length}`, content: options.body.text, channel_id: "c", author_id: "me" }] };
    },
    // What a phone browser can report while the server is reachable: navigator.onLine === false.
    token: () => "tok", identity: () => "me", online: () => false, serverBoot: () => "boot-test",
    channelWritable: () => true, originView: () => "main", persist: () => store.save(),
    renderOutgoing: () => {}, renderRows: () => {},
    placeReplyTarget: async () => "thread",
    postsOnce: () => true, serviceOf: () => "upstream",
    readableFailure: (error) => String(error.message || ""), readableCause: (detail) => String(detail || ""),
    refusalWords: () => "", redact: (text) => text, threadOf: () => null,
    noteOwnSent: () => {}, armSentReceipt: () => {}, selectedChannel: () => "c", inDiscord: () => false,
    followsNewest: () => false, noteSelfAuthor: () => {}, noteStartsRead: () => {}, appendPart: () => {},
    scrollToNewest: () => {}, markSentRead: () => {}, reportColumnReply: () => {},
    columnReplies: new Map(), quietly: (run) => run(),
  });
  await dispatch.queue({ channel: "c", threadId: null, replyTo: null, text: "from the phone", marksRead: null });
  assert.deepStrictEqual(calls.map((body) => body.text), ["from the phone"],
    "the send was held as offline instead of being attempted");
  const sent = [...store.values()].find((held) => held.text === "from the phone");
  assert.equal(sent.state, "sent", "the send did not post");
  assert.equal(dispatch.retryOf(sent.id), undefined, "the posted send was held for the connection");
  // A real network failure still holds the send for the connection, as before.
  reachable = false;
  await dispatch.queue({ channel: "c", threadId: null, replyTo: null, text: "into a tunnel", marksRead: null });
  assert.equal(calls[1].text, "into a tunnel", "the second send was not attempted");
  const lost = [...store.values()].find((held) => held.text === "into a tunnel");
  assert.ok(lost, "a failed send left the outbox");
  const retry = dispatch.retryOf(lost.id);
  assert.ok(retry, "a failed send was not held to go again");
  assert.equal(retry.offline, true, "a failed send was not held for the connection");
});

test("`#2730 offline-send`: a send held for the connection is tried again on its own wait, and the send behind it follows", async () => {
  const { createOutboxDispatch, createOutboxStore } = OUTBOX;
  const saved = new Map();
  const storage = {
    getItem: (key) => saved.get(key) ?? null,
    setItem: (key, value) => saved.set(key, value),
    removeItem: (key) => saved.delete(key),
  };
  const store = createOutboxStore({ storage, makeRoom: () => {}, keepsOwnPosts: () => false });
  const calls = [];
  const timers = [];
  let reachable = false;
  const dispatch = createOutboxDispatch({
    store, observations: new Map(), now: () => 100000,
    clock: { setTimeout: (fn) => { const timer = { fn }; timers.push(timer); return timer; },
      clearTimeout: (timer) => { const at = timers.indexOf(timer); if (at >= 0) timers.splice(at, 1); } },
    cancellation: { create: () => null }, random: () => 0.5,
    api: async (_path, options) => {
      calls.push(options.body);
      if (!reachable) throw Object.assign(new TypeError("Failed to fetch"), { network: true });
      return { parts: [{ id: `p${calls.length}`, content: options.body.text, channel_id: "c", author_id: "me" }] };
    },
    // The browser still says offline, and no `online` event will come to wake the hold.
    token: () => "tok", identity: () => "me", online: () => false, serverBoot: () => "boot-test",
    channelWritable: () => true, originView: () => "main", persist: () => store.save(),
    renderOutgoing: () => {}, renderRows: () => {},
    placeReplyTarget: async () => "thread",
    postsOnce: () => true, serviceOf: () => "upstream",
    readableFailure: (error) => String(error.message || ""), readableCause: (detail) => String(detail || ""),
    refusalWords: () => "", redact: (text) => text, threadOf: () => null,
    noteOwnSent: () => {}, armSentReceipt: () => {}, selectedChannel: () => "c", inDiscord: () => false,
    followsNewest: () => false, noteSelfAuthor: () => {}, noteStartsRead: () => {}, appendPart: () => {},
    scrollToNewest: () => {}, markSentRead: () => {}, reportColumnReply: () => {},
    columnReplies: new Map(), quietly: (run) => run(),
  });
  await dispatch.queue({ channel: "c", threadId: null, replyTo: null, text: "A", marksRead: null });
  const a = [...store.values()].find((held) => held.text === "A");
  assert.ok(dispatch.retryOf(a.id), "the failed send was not held");
  // Not awaited: it settles only once B has gone, which is what is in question.
  void dispatch.queue({ channel: "c", threadId: null, replyTo: null, text: "B", marksRead: null });
  const b = [...store.values()].find((held) => held.text === "B");
  assert.equal(dispatch.blocker(b), a, "B was not waiting behind A");
  // The server answers again; the hold's own wait runs out.
  reachable = true;
  const keyA = a.id;
  assert.ok(timers.length > 0, "the hold for the connection armed no wait of its own");
  for (const timer of timers.splice(0)) timer.fn();
  for (let turn = 0; turn < 50 && b.state !== "sent"; turn += 1) await new Promise((done) => setImmediate(done));
  assert.equal(a.state, "sent", "the held send never went again");
  assert.equal(b.state, "sent", "the send behind the held one never went");
  const posted = calls.filter((body) => body.text === "A");
  assert.ok(posted.every((body) => body.idempotency_key === keyA), "A went again under a new key");
  assert.deepStrictEqual(calls.filter((body) => body.text === "B").length, 1);
});

test("`#2869 vibe-talk-sends-not-stuck-offline`: an accepted send with no confirmation holds to ask again, and asking never re-posts", async () => {
  const { createOutboxDispatch, createOutboxStore } = OUTBOX;
  const saved = new Map();
  const storage = {
    getItem: (key) => saved.get(key) ?? null,
    setItem: (key, value) => saved.set(key, value),
    removeItem: (key) => saved.delete(key),
  };
  const store = createOutboxStore({ storage, makeRoom: () => {}, keepsOwnPosts: () => false });
  const calls = [];
  const timers = [];
  let reachable = true;
  let outcomeAsks = 0;
  const dispatch = createOutboxDispatch({
    store, observations: new Map(), now: () => 100000,
    clock: { setTimeout: (fn) => { const timer = { fn }; timers.push(timer); return timer; },
      clearTimeout: (timer) => { const at = timers.indexOf(timer); if (at >= 0) timers.splice(at, 1); } },
    cancellation: { create: () => null }, random: () => 0.5,
    api: async (path, options) => {
      calls.push({ path, body: options.body });
      if (path.includes("/reply/outcome")) {
        outcomeAsks += 1;
        if (outcomeAsks === 1) {
          reachable = false;
          throw Object.assign(new TypeError("Failed to fetch"), { network: true });
        }
        reachable = true;
        return { parts: [{ id: "p1", content: options.body.text, channel_id: "c", author_id: "me" }] };
      }
      reachable = true;
      return { state: "accepted", server_ms: 3 };
    },
    token: () => "tok", identity: () => "me", online: () => reachable, serverBoot: () => "boot-test",
    channelWritable: () => true, originView: () => "main", persist: () => store.save(),
    renderOutgoing: () => {}, renderRows: () => {},
    placeReplyTarget: async () => "thread",
    postsOnce: () => false, serviceOf: () => "upstream",
    readableFailure: (error) => String(error.message || ""), readableCause: (detail) => String(detail || ""),
    refusalWords: () => "", redact: (text) => text, threadOf: () => null,
    noteOwnSent: () => {}, armSentReceipt: () => {}, selectedChannel: () => "c", inDiscord: () => false,
    followsNewest: () => false, noteSelfAuthor: () => {}, noteStartsRead: () => {}, appendPart: () => {},
    scrollToNewest: () => {}, markSentRead: () => {}, reportColumnReply: () => {},
    columnReplies: new Map(), quietly: (run) => run(),
  });
  await dispatch.queue({ channel: "c", threadId: null, replyTo: null, text: "accepted, then silence", marksRead: null });
  const entry = [...store.values()].find((held) => held.text === "accepted, then silence");
  assert.equal(entry.state, "unconfirmed", "the accepted send did not wait for its confirmation");
  const hold = dispatch.retryOf(entry.id);
  assert.ok(hold, "the accepted send was left with no wait to ask again");
  assert.equal(hold.confirmOnly, true, "the wait would re-post instead of asking");
  assert.equal(hold.offline, true, "the wait did not follow the ask that never reached the server");
  assert.equal(calls.filter((call) => !call.path.includes("/reply/outcome")).length, 1, "the send was posted twice");
  for (const timer of timers.splice(0)) timer.fn();
  for (let turn = 0; turn < 50 && entry.state !== "sent"; turn += 1) await new Promise((done) => setImmediate(done));
  assert.equal(entry.state, "sent", "asking again did not settle the accepted send");
  assert.equal(outcomeAsks, 2, "the confirmation was not asked exactly once more");
  assert.equal(calls.filter((call) => !call.path.includes("/reply/outcome")).length, 1, "asking again posted the send again");
});

// --- a send that may have posted holds nobody (`#3507 uncertain-send-blocks-later`) -----------------
//
// The page walks in ../page/sending.mjs cover the queue, the reload and the rows. These two hold
// the dispatch shapes a page walk can't reach cleanly: a reply still to be placed behind an
// uncertain send, a retry hold that goes away without an attempt, and offline confirmation asks.

/** Dispatch over a fake transport, with its timers, credential and channel under the test. */
function dispatchWalk(answer) {
  const { createOutboxDispatch, createOutboxStore } = OUTBOX;
  const saved = new Map();
  const storage = {
    getItem: (key) => saved.get(key) ?? null,
    setItem: (key, value) => saved.set(key, value),
    removeItem: (key) => saved.delete(key),
  };
  const store = createOutboxStore({ storage, makeRoom: () => {}, keepsOwnPosts: () => false });
  const calls = [];
  const timers = [];
  const page = { token: "tok", identity: "me", writable: true, online: true, placed: [] };
  const dispatch = createOutboxDispatch({
    store, observations: new Map(), now: () => 100000,
    clock: { setTimeout: (fn) => { const timer = { fn }; timers.push(timer); return timer; },
      clearTimeout: (timer) => { const at = timers.indexOf(timer); if (at >= 0) timers.splice(at, 1); } },
    cancellation: { create: () => null }, random: () => 0.5,
    api: async (path, options) => {
      calls.push({ path, body: options.body });
      return answer(path, options.body, calls);
    },
    token: () => page.token, identity: () => page.identity, online: () => page.online, serverBoot: () => "boot-test",
    channelWritable: () => page.writable, originView: () => "main", persist: () => store.save(),
    renderOutgoing: () => {}, renderRows: () => {},
    placeReplyTarget: async (entry) => { page.placed.push(entry.text); return "thread"; },
    parentThreadOf: () => "thread",
    postsOnce: () => false, serviceOf: () => "upstream",
    readableFailure: (error) => String(error.message || ""), readableCause: (detail) => String(detail || ""),
    refusalWords: () => "", redact: (text) => text, threadOf: () => null,
    noteOwnSent: () => {}, armSentReceipt: () => {}, selectedChannel: () => "c", inDiscord: () => false,
    followsNewest: () => false, noteSelfAuthor: () => {}, noteStartsRead: () => {}, appendPart: () => {},
    scrollToNewest: () => {}, markSentRead: () => {}, reportColumnReply: () => {},
    columnReplies: new Map(), quietly: (run) => run(),
  });
  const flush = async () => { for (let turn = 0; turn < 50; turn += 1) await new Promise((done) => setImmediate(done)); };
  const entry = (text) => [...store.values()].find((held) => held.text === text);
  const posts = () => calls.filter((call) => !call.path.includes("/reply/outcome")).map((call) => call.body.text);
  return { dispatch, store, calls, timers, page, flush, entry, posts };
}

test("`#3507 uncertain-send-blocks-later`: a reply still to be placed places and posts behind an uncertain send in its thread", async () => {
  const walk = dispatchWalk((path, body) => {
    if (path.includes("/reply/outcome")) {
      throw Object.assign(new Error("no record"), { status: 404, code: "post_unknown", body: {} });
    }
    if (body.text === "A, maybe posted") {
      throw Object.assign(new Error("gateway"), { gatewayStatus: 504 });
    }
    return { parts: [{ id: "p-b", content: body.text, channel_id: "c", author_id: "me" }] };
  });
  await walk.dispatch.queue({ channel: "c", threadId: "thread", replyTo: "m1", text: "A, maybe posted", marksRead: null });
  await walk.flush();
  const a = walk.entry("A, maybe posted");
  assert.equal(a.state, "unconfirmed");
  assert.equal(walk.dispatch.retryOf(a.id), undefined, "the premise: nothing is armed for the uncertain send");

  // The stream left this reply's parent unplaced, and placement finds the thread A went to.
  void walk.dispatch.queue({
    channel: "c", threadId: null, replyTo: "m1", text: "B, unplaced", marksRead: null, placement: "unknown",
  });
  await walk.flush();
  assert.deepStrictEqual(walk.page.placed, ["B, unplaced"], "the reply was never placed");
  assert.deepStrictEqual(walk.posts(), ["A, maybe posted", "B, unplaced"],
    "a placed reply waited behind a send that may already be in its thread");
  assert.equal(walk.calls.at(-1).body.thread_id, "thread");
  assert.equal(walk.entry("B, unplaced").state, "sent");
  assert.equal(a.state, "unconfirmed", "the uncertain send was settled or sent by the reply behind it");
});

test("`#3507 uncertain-send-blocks-later`: a retry hold dropped without an attempt lets the queue behind it be judged", async () => {
  // Both ways a hold can go away with no attempt behind it. The head stays unconfirmed either
  // way; what stood behind it must not stand queued behind a blocker that no longer blocks.
  for (const [name, spoil, detail] of [
    ["the sign-in changed", (page) => { page.token = "other"; page.identity = "someone-else"; },
      "Sign-in changed before this message was sent. Sign in and retry when ready."],
    ["the channel turned read-only", (page) => { page.writable = false; }, "This channel is read-only."],
  ]) {
    const walk = dispatchWalk((path, body) => {
      if (body.text === "A, not posted") return { error: "post_failed", detail: "the service did not answer" };
      return { parts: [{ id: "p-b", content: body.text, channel_id: "c", author_id: "me" }] };
    });
    await walk.dispatch.queue({ channel: "c", threadId: null, replyTo: null, text: "A, not posted", marksRead: null });
    await walk.flush();
    const a = walk.entry("A, not posted");
    assert.ok(walk.dispatch.retryOf(a.id), `${name}: the premise is a retry armed on a positive not-posted`);
    void walk.dispatch.queue({ channel: "c", threadId: null, replyTo: null, text: "B, behind it", marksRead: null });
    await walk.flush();
    const b = walk.entry("B, behind it");
    assert.equal(walk.dispatch.blocker(b), a, `${name}: B wasn't waiting behind the armed retry`);

    spoil(walk.page);
    for (const timer of walk.timers.splice(0)) timer.fn();
    await walk.flush();
    assert.equal(a.state, "unconfirmed", `${name}: the head didn't stay uncertain`);
    assert.equal(walk.dispatch.retryOf(a.id), undefined, `${name}: the hold wasn't dropped`);
    assert.equal(b.state, "failed", `${name}: B stood queued behind a send nothing will move`);
    assert.equal(b.detail, detail, `${name}: B wasn't judged on its own terms`);
    assert.deepStrictEqual(walk.posts(), ["A, not posted"], `${name}: something posted anyway`);
  }
});

test("`#3507 uncertain-send-blocks-later`: confirmation asks that never reach the server don't spend the budget", async () => {
  // `#2869`'s confirm-on-reconnect, kept. The page walk spends the budget on 503s, but it can't
  // hold an offline ask still, because any answer at all fires an offline hold (`#2730`).
  const walk = dispatchWalk((path, body) => {
    if (path.includes("/reply/outcome")) {
      throw Object.assign(new Error("the outcome could not be read"), { status: 503, code: "chat_error" });
    }
    if (body.text === "A, accepted") return { state: "accepted", server_ms: 3 };
    return { parts: [{ id: "p-b", content: body.text, channel_id: "c", author_id: "me" }] };
  });
  const asks = () => walk.calls.filter((call) => call.path.includes("/reply/outcome?wait=") && !call.path.endsWith("wait=0")).length;
  const fire = async () => { for (const timer of walk.timers.splice(0)) timer.fn(); await walk.flush(); };
  walk.page.online = false;
  await walk.dispatch.queue({ channel: "c", threadId: null, replyTo: null, text: "A, accepted", marksRead: null });
  await walk.flush();
  const a = walk.entry("A, accepted");
  void walk.dispatch.queue({ channel: "c", threadId: null, replyTo: null, text: "B, behind it", marksRead: null });
  await walk.flush();
  assert.deepStrictEqual(walk.posts(), ["A, accepted"], "the premise: B waits behind the confirmation");

  // Far more offline asks than any budget in the tuning band allows.
  for (let round = 0; round < 20; round += 1) await fire();
  assert.ok(asks() > 12, `the offline asks didn't keep coming: ${asks()}`);
  assert.ok(walk.dispatch.retryOf(a.id), "offline asks spent the confirmation budget");
  assert.equal(a.outcomeUnknown, false, "a tunnel turned the accepted send into the reader's row");
  assert.deepStrictEqual(walk.posts(), ["A, accepted"], "B went while nothing could reach the server");

  // Reachable again, and still unconfirmable: now the asks count, and the queue frees itself.
  walk.page.online = true;
  const askedOffline = asks();
  for (let round = 0; round < 20 && walk.dispatch.retryOf(a.id); round += 1) await fire();
  assert.equal(walk.dispatch.retryOf(a.id), undefined, "reachable asks never spent the budget");
  assert.ok(asks() - askedOffline >= 2 && asks() - askedOffline <= 12,
    `the reachable budget is ${asks() - askedOffline} asks, outside its tuning band`);
  assert.equal(a.state, "unconfirmed");
  assert.equal(a.outcomeUnknown, true, "the row didn't go to the reader as may-have-posted");
  assert.deepStrictEqual(walk.posts(), ["A, accepted", "B, behind it"],
    "the queue didn't drain, or stopping the asks re-posted the accepted send");
  assert.equal(walk.entry("B, behind it").state, "sent");
});

test("`#624 voice-page-modularity`: the outbox composition makes the store, the dismissed sends and the Undo together, and the connection coming back resumes retries", () => {
  const { createOutboxComposition } = OUTBOX;
  const log = [];
  const storage = () => ({ getItem: () => null, setItem: () => {}, removeItem: () => {} });
  const composition = createOutboxComposition({
    intoView: () => {},
    storage,
    makeRoom: () => log.push("room"),
    keepsOwnPosts: () => false,
    now: () => 123,
    lookup: (id) => ({ id }),
    channelLabel: (id) => id,
    styled: () => ({}),
    writeClipboard: async () => true,
    copyRefused: () => "refused",
    putBackDismissed: (id) => log.push(`putback:${id}`),
    scheduleBackSync: () => {},
    mountDismissedSends: (deps) => { log.push(["mount", typeof deps.store]); return { render() {}, open() {}, close: () => true, trapTab() {}, copy: async () => {}, restore() {} }; },
    clock: { now: () => 0, setTimeout: () => 0, clearTimeout: () => {} },
    sendUndoEnded: () => log.push("undo-ended"),
    resumeRetries: () => log.push("resume"),
  });
  assert.ok(composition.outbox, "the composition made no outbox");
  assert.equal(composition.outbox.size(), 0);
  assert.equal(composition.outgoingObservations.size, 0);
  assert.equal(composition.outgoingFromSaved(null), null, "nothing saved read back as an entry");
  assert.ok(composition.dismissedSends, "the composition made no dismissed sends");
  assert.ok(composition.sendUndo, "the composition made no send Undo");
  assert.deepStrictEqual(log, [["mount", "function"]]);
  composition.resumeOnOnline();
  assert.equal(log.at(-1), "resume", "the connection coming back did not resume retries");
});

test("`#2858 vibe-talk-discord-bridge-open-threads`: a title pins to the wire under one key, drops off a 207 remainder, and names the opened thread", async () => {
  const { createOutboxDispatch, createOutboxStore, outgoingFromSaved, savedWire } = OUTBOX;
  const saved = new Map();
  const storage = {
    getItem: (key) => saved.get(key) ?? null,
    setItem: (key, value) => saved.set(key, value),
    removeItem: (key) => saved.delete(key),
  };
  const store = createOutboxStore({ storage, makeRoom: () => {}, keepsOwnPosts: () => false });
  const calls = [];
  const opened = [];
  let refuseTitled = true;
  const dispatch = createOutboxDispatch({
    store, observations: new Map(), now: () => 100000,
    clock: { setTimeout: () => ({}), clearTimeout: () => {} },
    cancellation: { create: () => null }, random: () => 0.5,
    api: async (_path, options) => {
      calls.push(options.body);
      if (options.body.text === "first words" && refuseTitled) {
        refuseTitled = false;
        return { error: "partially_posted", posted: 0, unsent: "first words", uncertain: false,
          retryable: false, resumable: true, detail: "missing permission" };
      }
      if (options.body.text === "long words") {
        return { error: "partially_posted", posted: 1, thread_id: "t2", unsent: "the rest",
          uncertain: false, retryable: false, resumable: true, detail: "a part failed" };
      }
      const thread = options.body.open_thread_title ? "t1" : options.body.thread_id;
      return { parts: [{ id: `p${calls.length}`, content: options.body.text, channel_id: "c", author_id: "me",
        ...(thread ? { thread: { id: thread, is_root: Boolean(options.body.open_thread_title) } } : {}) }] };
    },
    token: () => "tok", identity: () => "me", online: () => true, serverBoot: () => "boot-test",
    channelWritable: () => true, originView: () => "main", persist: () => store.save(),
    renderOutgoing: () => {}, renderRows: () => {},
    placeReplyTarget: async () => "thread",
    postsOnce: () => true, serviceOf: () => "upstream",
    readableFailure: (error) => String(error.message || ""), readableCause: (detail) => String(detail || ""),
    refusalWords: () => "", redact: (text) => text, threadOf: (part) => part.thread?.id ?? null,
    noteOwnSent: () => {}, armSentReceipt: () => {}, selectedChannel: () => "c", inDiscord: () => false,
    followsNewest: () => false, noteSelfAuthor: () => {}, noteStartsRead: () => {}, appendPart: () => {},
    scrollToNewest: () => {}, markSentRead: () => {},
    openedThread: (entry, threadId) => opened.push([entry.id, threadId]),
    reportColumnReply: () => {}, columnReplies: new Map(), quietly: (run) => run(),
  });
  // Ordinary: the body it always was, no title pinned, nothing opened.
  await dispatch.queue({ channel: "c", threadId: null, replyTo: null, text: "ordinary", marksRead: null });
  const [plain] = [...store.values()];
  assert.deepStrictEqual(calls, [{ text: "ordinary", idempotency_key: plain.id }]);
  assert.equal("threadTitle" in plain.wire, false);
  assert.deepStrictEqual(opened, []);
  // A 207 that posted nothing (the permission refusal): the retry is the same request,
  // same key and title, so the server's dedupe can answer it with the one thread.
  await dispatch.queue({ channel: "c", threadId: null, replyTo: null, text: "first words", marksRead: null, threadTitle: "A title" });
  const titled = [...store.values()].find((held) => held.text === "first words");
  assert.equal(titled.state, "failed");
  assert.equal(titled.detail, "missing permission");
  await dispatch.retry(titled.id);
  const titledBody = { text: "first words", open_thread_title: "A title", idempotency_key: titled.id };
  assert.deepStrictEqual(calls.slice(1), [titledBody, titledBody], "the retry was not the same titled request");
  assert.equal(titled.wire.threadTitle, "A title");
  assert.deepStrictEqual(opened, [[titled.id, "t1"]], "success did not name the root's thread once");
  // Saved and read back: title and pinned wire survive; absent stays absent.
  const back = outgoingFromSaved(JSON.parse(JSON.stringify(titled)), () => 5000);
  assert.equal(back.threadTitle, "A title");
  assert.equal(back.wire.threadTitle, "A title");
  assert.equal("threadTitle" in savedWire({ text: "w" }), false);
  assert.equal("threadTitle" in outgoingFromSaved({ id: "x", channel: "c", text: "w", state: "failed" }, () => 5000), false);
  // A 207 naming the opened thread: the remainder goes into it with no title again.
  await dispatch.queue({ channel: "c", threadId: null, replyTo: null, text: "long words", marksRead: null, threadTitle: "Long" });
  const long = [...store.values()].find((held) => held.text === "long words");
  await dispatch.retry(long.id);
  assert.deepStrictEqual(calls.at(-1), { text: "the rest", thread_id: "t2", idempotency_key: long.id },
    "the remainder tried to open a second thread");
  assert.equal("threadTitle" in long.wire, false, "the remainder's wire pinned the title again");
  assert.deepStrictEqual(opened.at(-1), [long.id, "t2"]);
});

test("`#3469` fold: a retry sleeping when the credential goes wakes stale, and a forget owes an ask only", async () => {
  const { retryingWrite } = OUTBOX;
  let stands = true;
  const sends = [];
  let waiting = 0;
  await assert.rejects(retryingWrite(async () => {
    sends.push("send");
    throw Object.assign(new Error("unanswered"), { network: true });
  }, {
    stands: () => stands,
    // The transient failure landed before the forget, which is the whole hole:
    // a stale error was never retried as such, so only the timing was wrong.
    wait: async () => { stands = false; },
    waiting: () => { waiting += 1; },
  }), (error) => error.credentialStale === true);
  assert.deepStrictEqual([sends.length, waiting], [1, 1],
    "the retry sent again under whatever credential stood when it woke");

  // An answer the wire judged keeps its shape, a direct refusal included.
  stands = true;
  await assert.rejects(retryingWrite(async () => {
    stands = false;
    throw Object.assign(new Error("HTTP 401"), { status: 401, refusal: "invalid" });
  }, { stands: () => stands, wait: async () => {}, waiting: () => {} }),
    (error) => error.status === 401 && !error.credentialStale);

  const asked = [];
  const unconfirmed = OUTBOX.createUnconfirmedSends({
    ids: () => ["a", "b"].values(),
    settle: (id, askOnly) => asked.push([id, askOnly]),
  });
  unconfirmed.settleOnce();
  assert.deepStrictEqual(asked, [["a", false], ["b", false]],
    "the load's settle lost its own behaviour");
  unconfirmed.settleOnce();
  assert.equal(asked.length, 2, "a later sign-in with nothing owed asked again");
  unconfirmed.forget();
  unconfirmed.forget();
  unconfirmed.settleOnce();
  assert.deepStrictEqual(asked.slice(2), [["a", true], ["b", true]],
    "a forget's settle wasn't ask-only, or two forgets owed two asks");
  unconfirmed.settleOnce();
  assert.equal(asked.length, 4);

  // A forget before the first proof makes even that ask ask-only.
  const early = [];
  const before = OUTBOX.createUnconfirmedSends({
    ids: () => ["a"].values(), settle: (id, askOnly) => early.push([id, askOnly]),
  });
  before.forget();
  before.settleOnce();
  assert.deepStrictEqual(early, [["a", true]]);
});

// --- ask-only is the entry's (`#3469` fold) ----------------------------------------------------
//
// The page tests stage the stream echo, Undo, Edit and the reload. These hold
// the dispatch branches those can't reach as cleanly — placing an ask, a
// failure while landing its answer, a hold that fires as if by hand — and
// what a load makes of a marked entry that was queued when the page closed.

/** Dispatch and loads over one store, with the wire and every timer recorded. */
function markedOutbox(options = {}) {
  const { createOutboxDispatch, createOutboxStore, createOutboxLoads } = OUTBOX;
  const saved = new Map();
  const storage = {
    getItem: (key) => saved.get(key) ?? null,
    setItem: (key, value) => saved.set(key, value),
    removeItem: (key) => saved.delete(key),
  };
  const store = createOutboxStore({ storage, makeRoom: () => {}, keepsOwnPosts: () => false });
  const calls = [];
  const timers = [];
  const marked = [];
  const dispatch = createOutboxDispatch({
    store, observations: new Map(), now: () => 100000,
    clock: { setTimeout: (fn, ms) => { const timer = { fn, ms }; timers.push(timer); return timer; },
      clearTimeout: (timer) => { const at = timers.indexOf(timer); if (at >= 0) timers.splice(at, 1); } },
    cancellation: { create: () => null }, random: () => 0.5,
    api: async (path, request) => {
      calls.push({ path, body: request.body });
      if (path.includes("/reply/outcome")) return options.outcome(request.body);
      if (options.post) return options.post(request.body);
      return { parts: [{ id: "p9", content: request.body.text, channel_id: "c", author_id: "me" }] };
    },
    token: () => "tok-b", identity: () => "b", online: () => true, serverBoot: () => "boot-1",
    channelWritable: () => true, originView: () => "main", persist: () => store.save(),
    renderOutgoing: () => {}, renderRows: () => {},
    placeReplyTarget: options.place ?? (async () => null),
    postsOnce: () => true, serviceOf: () => "upstream",
    readableFailure: (error) => String(error.message || ""), readableCause: (detail) => String(detail || ""),
    refusalWords: () => "", redact: (text) => text, threadOf: () => null,
    noteOwnSent: () => {}, armSentReceipt: () => {}, selectedChannel: () => "c", inDiscord: () => false,
    followsNewest: () => false, noteSelfAuthor: () => {}, noteStartsRead: () => {},
    appendPart: options.append ?? (() => {}),
    scrollToNewest: () => {}, markSentRead: (entry) => marked.push(entry.id), reportColumnReply: () => {},
    columnReplies: new Map(), quietly: (run) => run(),
  });
  const loads = createOutboxLoads({
    store, now: () => 100000, clock: { setTimeout: () => ({}), clearTimeout: () => {} },
    blocker: (entry) => dispatch.blocker(entry), credential: () => dispatch.credential(),
    noteQueuedUnder: (id) => dispatch.noteQueuedUnder(id), keepsOwnPosts: () => false,
    selectedChannel: () => "c", storedIn: () => null,
    schedule: (entry) => dispatch.schedule(entry), retryPending: (id) => dispatch.retryPending(id),
    testKey: (id) => dispatch.testKey(id), observations: new Map(), onChange: () => {},
  });
  const settle = async () => { for (let turn = 0; turn < 20; turn += 1) await new Promise((done) => setImmediate(done)); };
  return {
    store, dispatch, loads, calls, timers, marked, saved, settle,
    posts: () => calls.filter((call) => /\/reply(\?|$)/.test(call.path)),
    fire: (ms) => {
      const due = timers.filter((timer) => timer.ms === ms);
      for (const timer of due) { timers.splice(timers.indexOf(timer), 1); timer.fn(); }
      return due.length;
    },
    add: (extra = {}) => {
      const entry = {
        id: "outgoing-1", channel: "c", threadId: null, replyTo: null, marksRead: "m0",
        text: "whole", remaining: "whole", mentions: [], state: "unconfirmed", phase: "",
        detail: "unconfirmed", parts: [], observedParts: [], postedCount: 0, keyedOnly: true,
        mayHavePosted: true, continueIn: null, wire: null, sentAt: 0, sendStartedAt: 0,
        serverMs: null, upstreamMs: null, serverTick: false, upstreamTick: false,
        tickFailed: false, showTimes: false, createdAt: 1, originView: "main", placement: null,
        ...extra,
      };
      store.add(entry);
      return entry;
    },
  };
}

const partlyPosted = () => ({
  error: "partially_posted", posted: 1, unsent: "the remainder", uncertain: true,
  retryable: true, resumable: true, detail: "part failed",
});

test("`#3469` fold: placing an ask-only ask again still ends in asking, and its 207 posts nothing", async () => {
  let places = 0;
  const outbox = markedOutbox({
    outcome: partlyPosted,
    place: async () => {
      places += 1;
      if (places === 1) throw Object.assign(new Error("the read failed"), { network: true });
      return "t1";
    },
  });
  const entry = outbox.add({ placement: "unknown", replyTo: "m0" });
  outbox.dispatch.stop();
  assert.equal(entry.askOnly, true, "stopping the sends didn't mark the entry");
  outbox.loads.settleFromServer(entry.id, true);
  await outbox.settle();
  // The placing read failed for a moment, so the ask holds to place again.
  // That branch armed a plain retry hold with no idea what it was holding.
  const hold = outbox.dispatch.retryOf(entry.id);
  assert.ok(hold, "fixture: the failed placing armed no hold");
  assert.equal(hold.askOnly, true, "the hold didn't inherit the entry's mark");
  assert.equal(outbox.fire(3000), 1, "the placing hold wasn't armed for its wait");
  await outbox.settle();
  assert.equal(places, 2, "the hold didn't place the reply, so this test proves nothing");
  assert.equal(outbox.calls.filter((call) => call.path.includes("/reply/outcome")).length, 1,
    "the placed ask didn't ask the outcome route");
  assert.equal(outbox.fire(3000), 0, "the 207 armed the remainder");
  assert.deepStrictEqual(outbox.posts(), [], "placing an ask turned it into a post");
  assert.deepStrictEqual(outbox.marked, [], "a Done write went behind a send the ask found");
});

test("`#3469` fold: a failure while landing an ask's answer arms no post, and nor does a hold that fires as if by hand", async () => {
  const landed = markedOutbox({
    outcome: () => ({ parts: [{ id: "p1", content: "whole", channel_id: "c", author_id: "me" }] }),
    append: () => { throw Object.assign(new Error("the connection failed"), { network: true }); },
  });
  const entry = landed.add();
  landed.dispatch.stop();
  landed.loads.settleFromServer(entry.id, true);
  await landed.settle();
  // The answer said it sent, and landing it threw a network-shaped failure.
  // The catch branch read that shape alone and would have held a post the
  // ask never made to go again on its own.
  assert.equal(entry.state, "unconfirmed");
  assert.equal(landed.dispatch.retryOf(entry.id), undefined, "the failure held a post to retry");
  assert.equal(landed.fire(3000), 0, "an automatic retry was armed");
  assert.deepStrictEqual(landed.posts(), [], "the ask posted");
  assert.deepStrictEqual(landed.marked, []);

  // An unsent hold spends no automatic attempt, so it fires with
  // `automatic` false — the same shape as the reader pressing Retry, which
  // is the one act that clears the mark. Nobody pressed anything here.
  const held = markedOutbox({ outcome: partlyPosted });
  const failed = held.add({ state: "failed", mayHavePosted: false });
  held.dispatch.stop();
  held.dispatch.hold(failed, { at: 100000, offline: false, unsent: true });
  assert.equal(held.dispatch.retryOf(failed.id).askOnly, true, "the hold didn't inherit the mark");
  assert.equal(held.fire(0), 1, "fixture: the unsent hold wasn't armed");
  await held.settle();
  assert.equal(held.dispatch.retry(failed.id, true), undefined, "an automatic retry started");
  await held.settle();
  assert.deepStrictEqual(held.calls, [], "a hold sent a marked entry, or asked about one that never went");
  assert.equal(failed.askOnly, true, "a hold cleared the mark as if the reader had pressed Retry");
  // The reader really pressing it does clear the mark, and posts.
  await held.dispatch.retry(failed.id);
  assert.equal(failed.askOnly, false);
  assert.equal(held.posts().length, 1, "the reader's Retry didn't post");
});

test("`#3469` fold: a load doesn't restore a marked entry to the queue, and dismissed sends take the mark too", async () => {
  const outbox = markedOutbox({ outcome: partlyPosted });
  const base = {
    threadId: null, replyTo: null, marksRead: null, originView: "main", text: "words",
    remaining: "words", phase: "", postedCount: 0, parts: [], observedParts: [],
    keyedOnly: true, mayHavePosted: false, continueIn: null, wire: null, sentAt: 0, detail: "",
  };
  // A marked ask queued behind a failed send when the page closed, beside
  // an ordinary message queued behind another in a second channel.
  outbox.saved.set("vibe-talk.outgoing-messages", JSON.stringify([
    { ...base, id: "outgoing-a", channel: "c", state: "failed", createdAt: 1 },
    { ...base, id: "outgoing-b", channel: "c", state: "sending", phase: "queued",
      createdAt: 2, askOnly: true, mayHavePosted: true },
    { ...base, id: "outgoing-c", channel: "d", state: "failed", createdAt: 3 },
    { ...base, id: "outgoing-d", channel: "d", state: "sending", phase: "queued", createdAt: 4 },
  ]));
  outbox.loads.load();
  const marked = outbox.store.get("outgoing-b");
  assert.equal(OUTBOX.outgoingFromSaved({ id: "x", channel: "c", text: "w", state: "failed" }, () => 1).askOnly,
    false, "an entry no forget met read back marked");
  assert.deepStrictEqual([marked.askOnly, marked.state, marked.phase], [true, "unconfirmed", ""],
    "the load handed a later pump a queued post, or lost the ask it owed");
  assert.deepStrictEqual([outbox.store.get("outgoing-d").state, outbox.store.get("outgoing-d").phase],
    ["sending", "queued"], "an ordinary message lost its place in the queue");
  // Once the send ahead of it goes, a plain settle asks and stops there.
  outbox.dispatch.drop("outgoing-a");
  outbox.loads.settleFromServer(marked.id);
  await outbox.settle();
  assert.equal(outbox.calls.filter((call) => call.path.includes("/reply/outcome")).length, 1,
    "the plain settle didn't ask, so this test proves nothing");
  assert.equal(outbox.fire(3000), 0, "the 207 armed the remainder");
  assert.deepStrictEqual(outbox.posts(), [], "a reload posted a marked remainder");

  // Dismissed before the credential went, so the outbox couldn't mark them.
  const saved = new Map();
  const dismissed = OUTBOX.createDismissedSends({
    storage: { getItem: (key) => saved.get(key) ?? null,
      setItem: (key, value) => saved.set(key, value), removeItem: (key) => saved.delete(key) },
    now: () => 1000, makeRoom: () => {}, decode: (entry) => entry,
  });
  dismissed.add({ id: "outgoing-x", state: "unconfirmed" });
  dismissed.add({ id: "outgoing-y", state: "sent" });
  assert.equal(dismissed.markAskOnly(), true);
  assert.deepStrictEqual(dismissed.list().map((held) => [held.entry.id, held.entry.askOnly ?? false]),
    [["outgoing-y", false], ["outgoing-x", true]]);
  assert.ok(saved.get("vibe-talk.dismissed-sends").includes('"askOnly":true'),
    "the device's copy didn't keep the mark");
});

test("`#3469`: an owed ask-only settle asks about the marked send and leaves the replacement's new work alone", async () => {
  let releaseFirst;
  const heldFirst = new Promise((resolve) => { releaseFirst = resolve; });
  const answer = (text) => ({ parts: [{ id: `p-${text}`, content: text, channel_id: "c", author_id: "me" }] });
  const outbox = markedOutbox({
    outcome: partlyPosted,
    post: (body) => (body.text === "first new" ? heldFirst : answer(body.text)),
  });
  // The old unconfirmed send stands in a second channel, so it blocks
  // nothing the reader writes next. The forget marks it and owes an ask,
  // and that ask can land arbitrarily late: a transient client-config
  // failure leaves the main screen up while recovery asks again, and
  // sending doesn't wait for the config.
  const old = outbox.add({ id: "outgoing-old", channel: "d" });
  outbox.dispatch.stop();
  const unconfirmed = OUTBOX.createUnconfirmedSends({
    ids: () => outbox.store.ids(),
    settle: (id, askOnly) => outbox.loads.settleFromServer(id, askOnly),
  });
  unconfirmed.forget();
  // Two messages to one destination during that recovery, under the
  // replacement: the first is held on the wire, the second queues behind it.
  const firstDone = outbox.dispatch.queue({ channel: "c", threadId: null, replyTo: null, text: "first new", marksRead: null });
  const secondDone = outbox.dispatch.queue({ channel: "c", threadId: null, replyTo: null, text: "second new", marksRead: null });
  const [first, second] = [...outbox.store.values()].filter((held) => held !== old);
  assert.deepStrictEqual([first.phase, second.phase], ["posting", "queued"],
    "fixture: the second message isn't queued behind a held first, so this test proves nothing");
  unconfirmed.settleOnce();
  await outbox.settle();
  assert.deepStrictEqual(
    outbox.calls.filter((call) => call.path.includes("/reply/outcome")).map((call) => call.body.idempotency_key),
    [old.id], "the owed settle didn't ask about the marked send exactly once, and only it");
  // The mark is the forget's, taken when the credential went. An entry
  // without one at proof time is work the replacement wrote, so the settle
  // has nothing to say about either new message.
  assert.deepStrictEqual([first.askOnly ?? false, second.askOnly ?? false], [false, false],
    "the owed settle marked sends written under the replacement");
  assert.deepStrictEqual([first.phase, second.phase], ["posting", "queued"],
    "the owed settle disturbed the replacement's queue");
  releaseFirst(answer("first new"));
  await Promise.all([firstDone, secondDone]);
  await outbox.settle();
  // Where the settle marked them, the pump failed the second with the
  // sign-in sentence the moment its turn came, and new work shouldn't need
  // a Retry to recover words nobody took away.
  assert.deepStrictEqual(outbox.posts().map((call) => call.body.text), ["first new", "second new"],
    "the second message didn't go on its own, in the order written");
  assert.deepStrictEqual([first.state, second.state], ["sent", "sent"]);
  assert.deepStrictEqual([first.detail, second.detail], ["", ""],
    "a sign-in sentence landed on work the replacement wrote");
});

test("`#3469`: a stopped placing job gives its entry back, and its stale read can't overwrite the fresh Retry", async () => {
  const reads = [];
  const outbox = markedOutbox({
    outcome: partlyPosted,
    place: () => new Promise((resolve, reject) => reads.push({ resolve, reject })),
  });
  void outbox.dispatch.queue({ channel: "c", threadId: null, replyTo: "m0", text: "a reply", marksRead: null, placement: "unknown" });
  const [entry] = [...outbox.store.values()];
  assert.deepStrictEqual([entry.state, entry.phase, reads.length], ["sending", "placing", 1],
    "fixture: the reply isn't being placed, so this test proves nothing");
  // The credential goes while the placing read stands. That read posts
  // nothing and has no cancel to end it early, so stopping has to give the
  // entry back itself; otherwise the dead job owns it until the read
  // answers, however long that takes.
  outbox.dispatch.stop();
  assert.deepStrictEqual([entry.state, entry.phase], ["failed", ""]);
  const retried = outbox.dispatch.retry(entry.id);
  assert.ok(retried, "the reader's Retry started nothing");
  let waiterResolved = false;
  void retried.then(() => { waiterResolved = true; });
  // Both reads stay held. Holding the second is what makes this
  // discriminate: a fresh attempt that finished first would leave the old
  // continuation nothing to overwrite, and the bug would pass unnoticed.
  assert.equal(reads.length, 2, "the stopped placing job still owns the entry, so the Retry never started");
  assert.deepStrictEqual([entry.state, entry.phase], ["sending", "placing"]);
  reads[0].reject(Object.assign(new Error("the credential changed"), { credentialStale: true }));
  await outbox.settle();
  // A stopped job touches nothing. Its `finally` used to clear the fresh
  // attempt's phase, and the closure that ends the job then failed an entry
  // that was sending and still unplaced, resolving Retry's waiter by id.
  assert.deepStrictEqual([entry.state, entry.phase, entry.detail], ["sending", "placing", ""],
    "the stale placing read overwrote the fresh attempt");
  assert.equal(waiterResolved, false, "the stopped job settled the fresh Retry's waiter");
  assert.deepStrictEqual(outbox.calls, [], "the stale read sent something");
  reads[1].resolve("t1");
  await retried;
  await outbox.settle();
  assert.deepStrictEqual(outbox.posts().map((call) => [call.body.text, call.body.thread_id]),
    [["a reply", "t1"]], "the fresh attempt didn't send exactly once, where its own read placed it");
  assert.equal(entry.state, "sent");
  assert.equal(waiterResolved, true);
});

test("`#3469`: a stopped posting job touches nothing either, and ending it still pumps the Retry queued behind it", async () => {
  const outbox = markedOutbox({ outcome: () => new Promise(() => {}) });
  const entry = outbox.add();
  outbox.loads.settleFromServer(entry.id);
  assert.deepStrictEqual([entry.state, entry.phase, entry.confirming], ["sending", "posting", true],
    "fixture: the outcome ask isn't standing, so this test proves nothing");
  // One rule for both kinds of job, because two rules are harder to review
  // than one. A posting job stays in the map — its cancel aborts the wire —
  // so a caller that stops and retries in one stack queues the fresh
  // attempt behind it. Stopping clears the old attempt's flags and ask
  // marker itself, so the dead continuation needn't touch the queued
  // entry to tidy up after itself. Ending the job still pumps,
  // though, since nothing else would ever start the Retry.
  outbox.dispatch.stop();
  const retried = outbox.dispatch.retry(entry.id);
  assert.ok(retried, "the reader's Retry started nothing");
  await outbox.settle();
  assert.deepStrictEqual(outbox.posts().map((call) => call.body.text), ["whole"],
    "the Retry queued behind the stopped posting job never went, or went as another ask");
  assert.equal(outbox.calls.filter((call) => call.path.includes("/reply/outcome")).length, 1,
    "the stopped attempt's ask marker turned the reader's Retry into a second ask");
  assert.deepStrictEqual([entry.state, entry.confirming, entry.resolveOnly], ["sent", false, null]);
  await retried;
});
