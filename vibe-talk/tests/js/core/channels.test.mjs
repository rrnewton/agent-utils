// Tests for web/src/core/channels/ on its own: the module built as the page build builds it and
// held directly, with no page around it (`#624 voice-page-modularity`). The page's behaviour over
// the same module is tested in ../voice_page.test.mjs.

import { test } from "node:test";
import assert from "node:assert/strict";

import { moduleForTests } from "../../../web/build.mjs";

/** One store per channel and its views' rules (web/src/core/channels). */
const CHANNELS = await moduleForTests("src/core/channels/index.ts");

test("`#624 voice-page-modularity`: the channel store's rules hold from the module alone: views, time order, threads", () => {
  const { emptyCanon, inTimeOrder, inViewOf, sameMessage, threadOf, timeOf, viewOfKey } = CHANNELS;
  const a = emptyCanon(42);
  const b = emptyCanon();
  assert.equal(a.channel, "42");
  assert.equal(b.channel, "");
  assert.notEqual(a.views, b.views, "two stores share a map");
  assert.deepStrictEqual([a.scope, a.complete, a.hasThreads, a.messages, a.threads], [null, null, false, [], []]);
  assert.deepStrictEqual(viewOfKey("thread:t1"), { view: "thread", thread: "t1" });
  assert.deepStrictEqual(viewOfKey("main"), { view: "main", thread: null });
  assert.ok(Number.isNaN(timeOf(null, "timestamp")) && Number.isNaN(timeOf({ timestamp: "never" }, "timestamp")));
  // Stable by time where every row has one; the server's order where one has none.
  const rows = [{ id: "b", timestamp: "2026-10-01T00:00:02Z" }, { id: "a", timestamp: "2026-10-01T00:00:01Z" },
    { id: "c", timestamp: "2026-10-01T00:00:01Z" }];
  assert.deepStrictEqual(inTimeOrder(rows, "timestamp").map((row) => row.id), ["a", "c", "b"]);
  const unknown = [...rows, { id: "d" }];
  assert.equal(inTimeOrder(unknown, "timestamp"), unknown, "a row with no time did not leave the order as given");
  // The server's timeline rule: All everything, a thread its own, Main roots and unthreaded, and in a
  // scoped channel its one conversation whole.
  const root = { id: "1", thread: { id: "t", is_root: true } };
  const reply = { id: "2", thread: { id: "t", is_root: false } };
  const plain = { id: "3" };
  assert.deepStrictEqual([root, reply, plain].map((m) => inViewOf(m, "main", null, null)), [true, false, true]);
  assert.deepStrictEqual([root, reply, plain].map((m) => inViewOf(m, "thread", "t", null)), [true, true, false]);
  assert.deepStrictEqual([root, reply, plain].map((m) => inViewOf(m, "flat", null, null)), [true, true, true]);
  assert.equal(inViewOf(reply, "main", null, "t"), true, "a scoped channel's reply is not on its Main");
  assert.deepStrictEqual([threadOf(reply), threadOf(plain), threadOf(null), threadOf({ thread: { id: 7 } })], ["t", null, null, null]);
  assert.equal(sameMessage({ id: "1", content: "x" }, { id: "1", content: "x" }), true);
  assert.equal(sameMessage({ content: "x", id: "1" }, { id: "1", content: "x" }), false, "fields in another order are another copy");
  assert.equal(sameMessage(undefined, undefined), false, "nothing held is never the arriving copy");
  // `#1839`: the server version alone is not a change - a copy fetched upstream is
  // stamped with its read's start, so two serves of one message differ only there.
  assert.equal(sameMessage({ id: "1", content: "x", observed_ms: 100 }, { id: "1", content: "x", observed_ms: 200 }), true,
    "a re-observed copy was taken for a changed message");
  assert.equal(sameMessage({ id: "1", content: "x", observed_ms: 100 }, { id: "1", content: "y", observed_ms: 100 }), false,
    "a changed message was taken for a re-observed one");
});

test("`#624 voice-page-modularity`: folding a page into a store, from the module alone: a newest page's window, older pages, removals below it", () => {
  const { emptyCanon, mergeIntoCanon, upsertThreadSummary, heldCopies } = CHANNELS;
  const at = (s) => `2026-10-01T00:00:${String(s).padStart(2, "0")}Z`;
  const m = (id, s) => ({ id, timestamp: at(s), content: `m${id}` });
  const canon = emptyCanon("c");
  canon.messages = [m("1", 1), m("2", 2), m("3", 3), m("4", 4)];
  const kept = canon.messages[2];
  // A newest page reaching back to 3 that says there is more: 4 is gone upstream; 1 and 2 are below it.
  mergeIntoCanon(canon, "messages", [m("3", 3), m("5", 5)], false, true, () => true);
  assert.deepStrictEqual(canon.messages.map((x) => x.id), ["1", "2", "3", "5"]);
  assert.equal(canon.messages[2], kept, "a copy held word for word did not keep the store's object");
  // `#1839`: a newest page that only re-observed its rows (a fresh `observed_ms` on
  // each, as a provider fetch stamps them) keeps every store object, so the rows
  // drawn from them are kept too and a no-change refresh replaces zero rows.
  const beforeRows = [...canon.messages];
  mergeIntoCanon(canon, "messages", beforeRows.map((x) => ({ ...x, observed_ms: 9999 })), false, false, () => true);
  assert.deepStrictEqual(canon.messages, beforeRows, "a re-observed page replaced a store object");
  // ...but a message removed upstream below the window goes with the next newest page.
  canon.removed.set("1", 9);
  mergeIntoCanon(canon, "messages", [m("3", 3), m("5", 5)], false, true, () => true);
  assert.deepStrictEqual(canon.messages.map((x) => x.id), ["2", "3", "5"]);
  // An older page only adds; a newest page with nothing more answers for everything of its view.
  mergeIntoCanon(canon, "messages", [m("0", 0)], true, true, () => true);
  assert.deepStrictEqual(canon.messages.map((x) => x.id), ["0", "2", "3", "5"]);
  mergeIntoCanon(canon, "messages", [m("5", 5)], false, false, (x) => x.id !== "2");
  assert.deepStrictEqual(canon.messages.map((x) => x.id), ["2", "5"], "rows of another view were taken, or rows of this one kept");
  // A copy that lost its upstream address keeps the held one's.
  canon.messages = [{ ...m("7", 7), upstream_url: "https://example.com/7" }];
  mergeIntoCanon(canon, "messages", [{ ...m("7", 7), content: "edited" }], false, false, () => true);
  assert.deepStrictEqual([canon.messages[0].content, canon.messages[0].upstream_url], ["edited", "https://example.com/7"]);
  assert.deepStrictEqual([...heldCopies(canon, [{ id: "7" }, { id: "8" }]).keys()], ["7"]);
  // A thread summary replaces the one held by id, in time order.
  upsertThreadSummary(canon, { id: "t1", updated_at: at(5) });
  upsertThreadSummary(canon, { id: "t2", updated_at: at(3) });
  upsertThreadSummary(canon, { id: "t1", updated_at: at(1) });
  assert.deepStrictEqual(canon.threads.map((t) => t.id), ["t1", "t2"]);
});

test("`#624 voice-page-modularity`: the server's versions decide copies and absences, from the module alone", () => {
  const { serverVersions, pageCopyNewer, goneByAbsence, refreshFailed, exactCount, allPageAnswersFor, emptyCanon } = CHANNELS;
  assert.equal(serverVersions({}), null, "an older server's page has versions");
  assert.deepStrictEqual(serverVersions({ observed_ms: 10, settled_below_ms: 5 }), { observed: 10, settledBelow: 5 });
  assert.deepStrictEqual(serverVersions({ observed_ms: 10 }), { observed: 10, settledBelow: null });
  const versions = { observed: 100, settledBelow: Date.parse("2026-10-01T00:00:10Z") };
  assert.equal(pageCopyNewer(undefined, {}, versions), null);
  assert.equal(pageCopyNewer({ id: "1" }, {}, versions), null, "a copy that does not say how new it is was decided");
  assert.equal(pageCopyNewer({ observed_ms: 50, edited_timestamp: "2026-10-01T00:00:09Z" },
    { edited_timestamp: "2026-10-01T00:00:08Z" }, versions), false, "an earlier edit replaced a later one");
  assert.equal(pageCopyNewer({ observed_ms: 150 }, {}, versions), false);
  assert.equal(pageCopyNewer({ observed_ms: 50 }, {}, versions), true);
  assert.equal(goneByAbsence({ observed_ms: 50, timestamp: "2026-10-01T00:00:05Z" }, versions), true);
  assert.equal(goneByAbsence({ observed_ms: 150, timestamp: "2026-10-01T00:00:05Z" }, versions), false, "a copy newer than the read was taken away");
  assert.equal(goneByAbsence({ observed_ms: 50, timestamp: "2026-10-01T00:00:15Z" }, versions), false, "the unsettled band was taken as settled");
  assert.equal(goneByAbsence({ observed_ms: 50 }, { observed: 100, settledBelow: null }), false);
  assert.deepStrictEqual([refreshFailed({ refresh_failed: "x" }), refreshFailed({}), refreshFailed(null)], [true, false, false]);
  assert.deepStrictEqual([exactCount({ reply_count: 3 }), exactCount({ reply_count: 3, reply_count_exact: false }), exactCount(null)], [3, null, null]);
  // All's page answers for every reply of a thread it carries whole, and for the rest from its oldest carried reply up.
  const canon = emptyCanon("c");
  const t = (id, root, s, count) => ({ id, timestamp: `2026-10-01T00:00:0${s}Z`,
    thread: { id, is_root: root, reply_count: count ?? null, reply_count_exact: count !== undefined } });
  const page = [t("a", true, 1, 1), { ...t("a", false, 2), id: "a1" }, t("b", true, 3, 5), { ...t("b", false, 6), id: "b2" }];
  const answers = allPageAnswersFor(canon, page, true);
  assert.equal(answers({ ...t("a", false, 1), id: "a0" }), true, "a thread carried whole was not answered for");
  assert.equal(answers({ ...t("b", false, 4), id: "b1" }), false, "a reply below the oldest carried was answered for");
  assert.equal(answers({ ...t("c", false, 4), id: "c1" }), false, "a thread the page carries nothing of was answered for");
  canon.scope = "c";
  assert.equal(answers({ ...t("c", false, 4), id: "c1" }), true, "the scope was not read when the question was asked");
  // A removal as of the read numbered 5 is newer than reads up to 5, and older than read 6.
  const { removedSince, heldNow, deltaSideState } = CHANNELS;
  canon.removed.set("9", 5);
  assert.deepStrictEqual([removedSince(canon, "9", 5), removedSince(canon, "9", 6), removedSince(canon, "8", 0)], [true, false, false]);
  canon.messages = [{ id: 1 }, { id: "2" }];
  assert.deepStrictEqual([...heldNow(canon).keys()], ["1", "2"]);
  const before = deltaSideState(canon, { id: "t" });
  canon.replyGaps.set("t", 1);
  assert.notEqual(deltaSideState(canon, { id: "t" }), before, "a changed gap was not part of what a delta can change");
});

test("`#624 voice-page-modularity`: a view shows the store only from where its own pages reached, from the module alone", () => {
  const { emptyCanon, coverViewOf, projectionOf } = CHANNELS;
  const at = (s) => `2026-10-01T00:00:${String(s).padStart(2, "0")}Z`;
  const m = (id, s, thread) => ({ id, timestamp: at(s), ...(thread ? { thread } : {}) });
  const canon = emptyCanon("c");
  canon.messages = [m("1", 1), m("2", 2, { id: "t", is_root: false }), m("3", 3, { id: "t", is_root: true }), m("4", 4)];
  assert.equal(projectionOf(canon, "main", "main", null), null, "a view no page covered projected rows");
  // Main's newest page reached back to 3 and says there is more: 1 is below its floor, 2 is not Main's.
  coverViewOf(canon, "main", "main", [m("3", 3), m("4", 4)], false, true, "");
  const main = canon.views.get("main");
  assert.deepStrictEqual([main.floor, main.more, main.live, main.cursor, main.top], [Date.parse(at(3)), true, true, null, Date.parse(at(4))]);
  assert.deepStrictEqual(projectionOf(canon, "main", "main", null).map((x) => x.id), ["3", "4"]);
  // A step back to 1 lowers the floor; a refresh that stops short keeps the history already walked back to.
  coverViewOf(canon, "main", "main", [m("1", 1)], true, true, "");
  assert.equal(canon.views.get("main").floor, Date.parse(at(1)));
  coverViewOf(canon, "main", "main", [m("4", 4)], false, true, "");
  assert.equal(canon.views.get("main").floor, Date.parse(at(1)), "a refresh threw away history walked back to");
  assert.deepStrictEqual(projectionOf(canon, "main", "main", null).map((x) => x.id), ["1", "3", "4"]);
  // A newest page with nothing more: the whole view, and Main's own coverage proves nothing of All.
  coverViewOf(canon, "main", "main", [m("4", 4)], false, false, "a notice");
  assert.deepStrictEqual([canon.views.get("main").floor, canon.views.get("main").more, canon.views.get("main").notice], [null, false, "a notice"]);
  assert.equal(projectionOf(canon, "flat", "flat", null), null);
  coverViewOf(canon, "thread:t", "thread", [m("2", 2), m("3", 3)], false, false, "");
  assert.deepStrictEqual(projectionOf(canon, "thread:t", "thread", "t").map((x) => x.id), ["2", "3"]);
});

test("`#624 voice-page-modularity`: a channel's store saved and restored, from the module alone: what is kept, what is not, what is not trusted", () => {
  const { emptyCanon, savedTimelineOf, restoreCanon } = CHANNELS;
  const canon = emptyCanon("c");
  canon.messages = [{ id: "1", thread: { id: "t", is_root: true } }, { id: "2" }];
  canon.threads = [{ id: "t" }];
  canon.views.set("main", { floor: 5, more: true, notice: "", top: 9, dense: NaN, at: 7, live: true, cursor: "cur",
    newest: "next", fullAt: 3, fullSent: 2 });
  canon.dismissed = new Set(["1", "gone"]);
  canon.unplaced = new Set(["2", "gone"]);
  canon.removed = new Map([["2", 4], ["gone", 4]]);
  canon.replyGaps = new Map([["t", 3], ["other", 1]]);
  canon.passedOver = new Set(["t", "other"]);
  canon.settledByDone = new Map([["t", 2]]);
  canon.scope = null;
  const saved = savedTimelineOf(canon, 1234, { at: "2" });
  // Only what the store still holds, of messages and of threads; no cursor; a NaN is a null.
  assert.deepStrictEqual(saved.views, { main: { floor: 5, more: true, at: 7, notice: "", top: 9, dense: null } });
  assert.deepStrictEqual([saved.dismissed, saved.unplaced, saved.removed, saved.replyGaps, saved.passedOver, saved.settledByDone],
    [["1"], ["2"], ["2"], { t: 3 }, ["t"], { t: 2 }]);
  assert.deepStrictEqual([saved.mode, saved.usedAt, saved.bookmark], ["timeline", 1234, { at: "2" }]);
  assert.notEqual(saved.messages, canon.messages, "the save shares the store's list");
  const back = emptyCanon("c");
  restoreCanon(back, JSON.parse(JSON.stringify(saved)));
  assert.deepStrictEqual([...back.dismissed], ["1"]);
  assert.deepStrictEqual([...back.removed], [["2", 0]], "a removal came back with its old place in the order of reads");
  assert.deepStrictEqual(back.views.get("main"), { floor: 5, more: true, at: 7, notice: "", top: 9, dense: null, live: false, cursor: null });
  assert.deepStrictEqual([...back.replyGaps], [["t", 3]]);
  // A save from before passed-over threads and Done's settling were kept: its gaps, and All's cover, are not trusted.
  const old = { ...JSON.parse(JSON.stringify(saved)), views: { ...saved.views, flat: saved.views.main } };
  delete old.passedOver;
  delete old.settledByDone;
  const older = emptyCanon("c");
  restoreCanon(older, old);
  assert.deepStrictEqual([older.replyGaps.size, older.settledByDone.size, older.views.has("flat"), older.views.has("main")], [0, 0, false, true]);
});

test("`#624 voice-page-modularity`: the replies a store lacks for being old, by thread, from the module alone", () => {
  const { emptyCanon, noteReplyGapsIn, allReachesThread } = CHANNELS;
  const at = (s) => `2026-10-01T00:00:${String(s).padStart(2, "0")}Z`;
  const root = (id, s, count) => ({ id: `r${id}`, timestamp: at(s), thread: { id, is_root: true, reply_count: count, reply_count_exact: true } });
  const reply = (id, n, s) => ({ id: `${id}-${n}`, timestamp: at(s), thread: { id, is_root: false, reply_count: null, reply_count_exact: false } });
  const canon = emptyCanon("c");
  const readAll = () => {};
  // A thread's own newest page with its count sets the gap: its count less the replies held.
  canon.messages = [root("t", 1, 5), reply("t", 1, 2), reply("t", 2, 3)];
  noteReplyGapsIn(canon, { messages: [], thread: { id: "t", reply_count: 5, reply_count_exact: true } }, "thread", false, false, new Map(), readAll);
  assert.equal(canon.replyGaps.get("t"), 3);
  // A step back that brings one more reply lowers it by one.
  canon.messages.push(reply("t", 3, 1));
  noteReplyGapsIn(canon, { messages: [reply("t", 3, 1)] }, "thread", true, false, new Map(), readAll);
  assert.equal(canon.replyGaps.get("t"), 2);
  // Main's newest page, with no read of All: no gap is set for a thread it is first to name.
  // (Until `#1986` slice 2 that also asked for a read of All behind Main; the server counts
  // the thread onto its root's record now, and nothing is asked.)
  canon.messages.push(root("u", 6, 4));
  noteReplyGapsIn(canon, { messages: [root("u", 6, 4)] }, "main", false, false, new Map(), readAll);
  assert.deepStrictEqual([canon.replyGaps.has("u")], [false]);
  // A scoped channel, or the thread list, says nothing of gaps.
  canon.scope = "u";
  noteReplyGapsIn(canon, { messages: [root("u", 6, 4)] }, "main", false, false, new Map(), readAll);
  canon.scope = null;
  // All's cover reaches a thread whose root is no older than its floor, or All is the whole channel.
  assert.equal(allReachesThread(canon, "u", null), false, "All reached a thread with no read of All");
  canon.views.set("flat", { floor: Date.parse(at(4)), more: true, notice: "", top: null, dense: null, at: 0, live: true, cursor: null });
  assert.deepStrictEqual([allReachesThread(canon, "u", null), allReachesThread(canon, "t", null)], [true, false]);
  canon.views.get("flat").more = false;
  assert.equal(allReachesThread(canon, "t", null), true);
});

test("`#624 voice-page-modularity`: the copy-order ledger, from the module alone: where a copy stands, what it was built on, what says it as posted", () => {
  const { createCopyOrder, emptyCanon } = CHANNELS;
  const ledger = createCopyOrder();
  const read = { id: "1" };
  ledger.place(read, 5);
  assert.deepStrictEqual([ledger.copyOlderThan(read, "1", 6, new Map()), ledger.copyOlderThan(read, "1", 5, new Map())], [true, false]);
  // Later only: an older read does not move a copy back.
  ledger.orderCopy(read, 3);
  assert.equal(ledger.copyOlderThan(read, "1", 4, new Map()), false, "an older read moved the copy back");
  // A copy built on another stands where that one stood, and inherits "as posted".
  const live = { id: "2" };
  ledger.place(live, 2);
  ledger.markPosted(live);
  const counted = { id: "2", thread: {} };
  ledger.buildCopyOn(counted, live);
  assert.deepStrictEqual([ledger.isPosted(counted), ledger.copyOlderThan(counted, "2", 3, new Map())], [true, true]);
  assert.equal(ledger.copyOlderThan(counted, "2", 1, new Map(), true), true, "a posted copy was not older in what it says");
  // A read that brings the copy speaks for it from then on: no longer built on, as new as the read.
  const canon = emptyCanon("c");
  canon.messages = [counted];
  ledger.orderCopiesRead(canon, [{ id: "2" }], 9);
  assert.equal(ledger.copyOlderThan(counted, "2", 9, new Map()), false);
  // A copy with no place (saved on the device) is older exactly when the store held it as the read was sent.
  const saved = { id: "3" };
  assert.deepStrictEqual([ledger.copyOlderThan(saved, "3", 1, new Map([["3", saved]])), ledger.copyOlderThan(saved, "3", 1, new Map())], [true, false]);
  // Two ledgers share nothing.
  assert.equal(createCopyOrder().isPosted(live), false);
});

test("`#624 voice-page-modularity`: what a page may fold, from the module alone, with the page's questions injected", () => {
  const { emptyCanon, pageFoldIn, createCopyOrder } = CHANNELS;
  const canon = emptyCanon("c");
  const asked = [];
  const deps = (over = {}) => ({
    number: 5, ledger: createCopyOrder(),
    removedAfterRead: () => false,
    newerPageSpeaksFor: (_canon, message) => { asked.push(message.id); return message.id === "spoken"; },
    ownPostStands: (id) => id === "mine",
    ...over,
  });
  // No store as it was sent: every copy taken; every message answered for, but a fresh own post.
  const plain = pageFoldIn(canon, { messages: [] }, null, deps());
  assert.deepStrictEqual([plain.takes({ id: "1" }), plain.answers({ id: "1" }), plain.answers({ id: "mine" })], [true, true, false]);
  // A removal newer than the read: never taken, always answered for, whatever the page carries.
  canon.removed.set("gone", 7);
  assert.deepStrictEqual([plain.takes({ id: "gone" }), plain.answers({ id: "gone" })], [false, true]);
  // With the store as it was sent: a message never held is taken unless a newer page speaks for it.
  const late = pageFoldIn(canon, { messages: [] }, new Map(), deps());
  assert.deepStrictEqual([late.takes({ id: "new" }), late.takes({ id: "spoken" })], [true, false]);
  assert.deepStrictEqual(asked, ["new", "spoken"]);
  // The server's record of removals is asked too.
  const removedLate = pageFoldIn(canon, { messages: [] }, null, deps({ removedAfterRead: (_c, id) => id === "x" }));
  assert.deepStrictEqual([removedLate.takes({ id: "x" }), removedLate.answers({ id: "x" })], [false, true]);
});

test("`#624 voice-page-modularity`: the record of removals, from the module alone: by the order of reads and by the server's clock", () => {
  const { emptyCanon, createRemovals, forgetUnplaced } = CHANNELS;
  const removals = createRemovals();
  const canon = emptyCanon("c");
  canon.unplaced.add("1");
  canon.unplacedSince.set("1", 3);
  removals.noteRemoved(canon, "1", 4, 1000);
  assert.deepStrictEqual([canon.unplaced.has("1"), canon.unplacedSince.has("1"), canon.removed.get("1")], [false, false, 4]);
  // The server observed the removal at 1000: a page whose read began at or before then is older than it.
  assert.deepStrictEqual([removals.removedAfterRead(canon, "1", { observed: 900, settledBelow: null }),
    removals.removedAfterRead(canon, "1", { observed: 1100, settledBelow: null }), removals.removedAfterRead(canon, "1", null)], [true, false, false]);
  // A read sent after the removal that still carries the message believes it; one sent before does not.
  let asked = 0;
  removals.believeCarried(canon, { messages: [{ id: "1" }] }, () => { asked += 1; return 3; });
  assert.equal(canon.removed.has("1"), true, "a read sent before the removal brought the message back");
  removals.believeCarried(canon, { messages: [{ id: "1" }], observed_ms: 900 }, () => 9);
  assert.equal(canon.removed.has("1"), true, "a read begun before the server observed the removal brought it back");
  removals.believeCarried(canon, { messages: [{ id: "1" }], observed_ms: 1100 }, () => 9);
  assert.equal(canon.removed.has("1"), false, "a read sent after the removal that carries the message was not believed");
  assert.equal(removals.removedAfterRead(canon, "1", { observed: 900, settledBelow: null }), false, "the server's record of a believed message stayed");
  // Nothing removed: the read's place in the order is not even asked.
  removals.believeCarried(emptyCanon("d"), { messages: [{ id: "1" }] }, () => { asked += 1; return 0; });
  assert.equal(asked, 1);
  forgetUnplaced(canon, "nothing");
});

test("`#2265`: the record of removals tells its watcher the ids that moved, and a watcher's slip never stops it", () => {
  const { emptyCanon, createRemovals } = CHANNELS;
  const told = [];
  const removals = createRemovals((ids) => told.push([...ids]));
  const canon = emptyCanon("c");
  removals.noteRemoved(canon, "1", 4, 1000);
  removals.noteRemoved(canon, "2", 4, 1000);
  assert.deepStrictEqual(told, [["1"], ["2"]], "a removal was not told by id");
  // A read before the removal changes nothing, so it tells nothing.
  removals.believeCarried(canon, { messages: [{ id: "1" }], observed_ms: 900 }, () => 9);
  assert.equal(told.length, 2, "a read that changed nothing was told");
  // Carried after all: told, as one batch, only the ids that came back.
  removals.believeCarried(canon, { messages: [{ id: "1" }, { id: "2" }, { id: "3" }], observed_ms: 1100 }, () => 9);
  assert.deepStrictEqual(told.at(-1), ["1", "2"], "the ids carried after all were not told");
  // A watcher that throws: the record still stands.
  const throwing = createRemovals(() => { throw new Error("watcher slip"); });
  const other = emptyCanon("d");
  throwing.noteRemoved(other, "9", 1, null);
  assert.equal(other.removed.get("9"), 1, "a throwing watcher stopped the record");
  // No watcher: as before.
  createRemovals().noteRemoved(other, "8", 1, null);
  assert.equal(other.removed.get("8"), 1);
});

test("`#624 voice-page-modularity`: a delta folded into a store, from the module alone, the page's part injected", () => {
  const { emptyCanon, foldDeltaIn, createCopyOrder, createRemovals } = CHANNELS;
  const at = (s) => `2026-10-01T00:00:${String(s).padStart(2, "0")}Z`;
  const canon = emptyCanon("c");
  const held = { id: "1", timestamp: at(1), content: "a" };
  canon.messages = [held, { id: "2", timestamp: at(2), content: "b" }];
  canon.views.set("main", { floor: null, more: false, notice: "", top: null, dense: null, at: 0, live: false, cursor: null, newest: "cur" });
  const seen = [];
  const deps = {
    ledger: createCopyOrder(), removals: createRemovals(),
    numberOf: () => 7, readsSent: () => 6,
    forgetArchived: (id) => seen.push(["archived", id]),
    foldReadState: () => { seen.push(["read"]); return false; },
    noteReplyGaps: (before) => seen.push(["gaps", [...before.keys()]]),
    markUnchanged: () => seen.push(["unchanged"]),
    staleAsOf: () => null,
  };
  const delta = (over) => ({ messages: [], delta: { deleted: [], removed_threads: [], complete: true }, next_after: "next", ...over });
  // A cursor the cover no longer holds: nothing touched.
  assert.equal(foldDeltaIn(canon, delta({}), "old", "main", "main", deps), false);
  assert.deepStrictEqual(seen, []);
  // A deletion, an edit and a copy held word for word.
  const changed = delta({ messages: [{ ...held }, { id: "2", timestamp: at(2), content: "edited" }],
    delta: { deleted: ["9"], removed_threads: [], complete: true } });
  canon.messages.push({ id: "9", timestamp: at(9), content: "gone" });
  assert.equal(foldDeltaIn(canon, changed, "cur", "main", "main", deps), true);
  assert.deepStrictEqual(canon.messages.map((m) => m.content), ["a", "edited"]);
  assert.equal(canon.messages[0], held, "a copy held word for word lost the store's object");
  assert.deepStrictEqual([canon.removed.get("9"), canon.complete, canon.views.get("main").newest, canon.views.get("main").live], [6, true, "next", true]);
  assert.deepStrictEqual(seen, [["archived", "9"], ["read"], ["gaps", ["1", "2"]]], "the page's part came in another order");
  // A delta that changes nothing is marked so.
  seen.length = 0;
  assert.equal(foldDeltaIn(canon, delta({ messages: [] }), "next", "main", "main", deps), true);
  assert.deepStrictEqual(seen.map(([what]) => what), ["read", "gaps", "unchanged"]);
});

test("`#2812 vibe-talk-thread-card-bound-agent`: a delta's newest pins strike the held card in place", () => {
  const { emptyCanon, foldDeltaIn, createCopyOrder, createRemovals } = CHANNELS;
  const at = (s) => `2026-10-01T00:00:${String(s).padStart(2, "0")}Z`;
  const canon = emptyCanon("c");
  const pinned = { agent: "fake-agent", state: "pinned", source: "root" };
  const rootA = { id: "100", timestamp: at(1), content: "!@fake-agent a",
    thread: { id: "ta", is_root: true, reply_count: 1, reply_count_exact: true, binding: pinned } };
  canon.messages = [rootA];
  canon.threads = [{ id: "ta", updated_at: at(1), reply_count: 1, reply_count_exact: true, binding: pinned, root: rootA }];
  canon.views.set("main", { floor: null, more: false, notice: "", top: null, dense: null, at: 0, live: false, cursor: null, newest: "cur" });
  const seen = [];
  const deps = {
    ledger: createCopyOrder(), removals: createRemovals(),
    numberOf: () => 7, readsSent: () => 6,
    forgetArchived: () => {},
    foldReadState: () => false,
    noteReplyGaps: () => {},
    markUnchanged: () => seen.push("unchanged"),
    staleAsOf: () => null,
  };
  const newRoot = { id: "300", timestamp: at(3), content: "!@fake-agent newer",
    thread: { id: "tc", is_root: true, reply_count: 0, reply_count_exact: true, binding: pinned } };
  const payload = {
    messages: [newRoot], threads: [], thread: null, next_after: "next",
    delta: { deleted: [], removed_threads: [], complete: true },
    newest_pins: [{ agent: "fake-agent", thread_id: "tc", root_message_id: "300", root_micros: Date.parse(at(3)) * 1000 }],
  };
  assert.equal(foldDeltaIn(canon, payload, "cur", "main", "main", deps), true);
  // The held summary and root record strike in place; the delta is not "unchanged".
  assert.equal(canon.threads.find((s) => s.id === "ta").binding.state, "superseded");
  assert.equal(canon.threads.find((s) => s.id === "ta").binding.superseded_by, "tc");
  assert.equal(canon.messages.find((m) => m.id === "100").thread.binding.state, "superseded");
  assert.deepStrictEqual(seen, [], "a striking delta was marked unchanged");
  // A delta carrying ONLY newest_pins (no messages) still strikes, and is not unchanged:
  // the strike alone must keep markUnchanged from firing.
  const bare = emptyCanon("c");
  bare.messages = [{ ...rootA, thread: { ...rootA.thread, binding: pinned } }];
  bare.threads = [{ id: "ta", updated_at: at(1), reply_count: 1, reply_count_exact: true, binding: pinned, root: bare.messages[0] }];
  bare.views.set("main", { floor: null, more: false, notice: "", top: null, dense: null, at: 0, live: false, cursor: null, newest: "cur" });
  const bareSeen = [];
  const bareDeps = { ...deps, markUnchanged: () => bareSeen.push("unchanged") };
  assert.equal(foldDeltaIn(bare, {
    messages: [], threads: [], thread: null, next_after: "next",
    delta: { deleted: [], removed_threads: [], complete: true },
    newest_pins: [{ agent: "fake-agent", thread_id: "tc", root_message_id: "300", root_micros: Date.parse(at(3)) * 1000 }],
  }, "cur", "main", "main", bareDeps), true);
  assert.equal(bare.threads[0].binding.state, "superseded");
  assert.deepStrictEqual(bareSeen, [], "a pins-only striking delta was marked unchanged");
});

test("`#624 voice-page-modularity`: a live arrival folded into a store, from the module alone", () => {
  const { emptyCanon, foldLiveIn, createCopyOrder, namedRecord } = CHANNELS;
  const at = (s) => `2026-10-01T00:00:${String(s).padStart(2, "0")}Z`;
  const canon = emptyCanon("c");
  let arrivals = 0;
  const ledger = createCopyOrder();
  const deps = { ledger, orderNow: () => 4.5, nextArrival: () => ++arrivals };
  const root = { id: "r", timestamp: at(1), thread: { id: "t", is_root: true, reply_count: 2, reply_count_exact: true, display_name: "Plans", summary: "s" },
    reactions: [{ emoji: "x", count: 1 }], edited_timestamp: at(2), upstream_url: "https://example.com/r" };
  canon.messages = [root];
  canon.threads = [{ id: "t", updated_at: at(1), reply_count: 2, reply_count_exact: true }];
  // The stream's copy of the root, bare: it keeps the store's thread record, reactions, edit mark, address and name.
  const bare = { id: "r", timestamp: at(1), content: "root" };
  const kept = foldLiveIn(canon, bare, true, false, null, deps);
  assert.deepStrictEqual([kept.thread.id, kept.reactions.length, kept.edited_timestamp, kept.upstream_url, kept.thread.display_name],
    ["t", 1, at(2), "https://example.com/r", "Plans"]);
  assert.equal(ledger.isPosted(kept), true, "the stream's copy does not say the message as it was posted");
  // A new reply from the stream counts on its thread's summary and on the root's copy.
  const reply = { id: "1", timestamp: at(5), thread: { id: "t", is_root: false, reply_count: null, reply_count_exact: false } };
  foldLiveIn(canon, reply, true, false, null, deps);
  assert.deepStrictEqual([canon.threads[0].reply_count, canon.messages.find((m) => m.id === "r").thread.reply_count], [3, 3]);
  // ...but a replayed copy does not.
  foldLiveIn(canon, { ...reply, id: "2", timestamp: at(6) }, true, true, null, deps);
  assert.equal(canon.threads[0].reply_count, 3);
  // A bare live copy of a message no page placed is unplaced, numbered in the order of arrivals.
  foldLiveIn(canon, { id: "u", timestamp: at(7) }, true, false, null, deps);
  assert.deepStrictEqual([canon.unplaced.has("u"), canon.unplacedSince.get("u")], [true, 1]);
  assert.deepStrictEqual([namedRecord(root), namedRecord(reply), namedRecord(null)], [root.thread, null, null]);
});

test("`#2812 vibe-talk-thread-card-bound-agent`: newest pins strike held cards, and a live copy without the key keeps a held binding", () => {
  const { emptyCanon, foldLiveIn, foldDeltaIn, createCopyOrder, createRemovals, applyNewestPins } = CHANNELS;
  const at = (s) => `2026-10-01T00:00:${String(s).padStart(2, "0")}Z`;
  const ms = (s) => Date.parse(at(s));
  const canon = emptyCanon("c");
  const ledger = createCopyOrder();
  let arrivals = 0;
  const deps = { ledger, orderNow: () => 4.5, nextArrival: () => ++arrivals };
  const pinned = { agent: "fake-agent", state: "pinned", source: "root" };
  const rootA = { id: "100", timestamp: at(1), content: "!@fake-agent a",
    thread: { id: "ta", is_root: true, reply_count: 1, reply_count_exact: true, binding: pinned } };
  const rootB = { id: "200", timestamp: at(2), content: "!@fake-agent b",
    thread: { id: "tb", is_root: true, reply_count: 1, reply_count_exact: true, binding: pinned } };
  canon.messages = [rootA, rootB];
  canon.threads = [
    { id: "ta", updated_at: at(1), reply_count: 1, reply_count_exact: true, binding: pinned, root: rootA },
    { id: "tb", updated_at: at(2), reply_count: 1, reply_count_exact: true, binding: pinned, root: rootB },
    { id: "tc", updated_at: at(1), reply_count: 1, reply_count_exact: true,
      binding: { agent: "fake-agent", state: "live", source: "bridge" } },
  ];
  // A delta's newest pin (thread tc's root at +3s) strikes both older root-pinned cards;
  // the bridge-sourced live card is never struck by root inference.
  const pins = [{ agent: "fake-agent", thread_id: "tc", root_message_id: "300", root_micros: ms(3) * 1000 }];
  assert.equal(applyNewestPins(canon, pins), true);
  assert.deepStrictEqual(canon.threads.map((s) => s.binding.state), ["superseded", "superseded", "live"]);
  assert.equal(canon.threads[0].binding.superseded_by, "tc");
  assert.equal(canon.messages.find((m) => m.id === "100").thread.binding.state, "superseded");
  // Again: nothing left to strike.
  assert.equal(applyNewestPins(canon, pins), false);
  // A NaN start is never struck: td's summary holds no root to date it by, and the
  // same-agent pin still leaves it pinned (the NaN branch itself, not an agent mismatch).
  canon.threads.push({ id: "td", updated_at: at(1), binding: pinned });
  assert.equal(applyNewestPins(canon, pins), false);
  assert.equal(canon.threads.at(-1).binding.state, "pinned");
  // Another agent's pin strikes nothing either.
  assert.equal(applyNewestPins(canon, [{ agent: "other-agent", thread_id: "te", root_message_id: "400", root_micros: ms(4) * 1000 }]), false);
  assert.equal(canon.threads.at(-1).binding.state, "pinned");
  // The strike is this canon's alone: another channel's store, folded with its own
  // pins-free answer, keeps its pinned card (the fold path, not construction alone).
  const other = emptyCanon("other");
  other.threads = [{ id: "ta", updated_at: at(1), binding: pinned, root: rootA }];
  other.messages = [{ ...rootA, thread: { ...rootA.thread, binding: pinned } }];
  other.views.set("main", { floor: null, more: false, notice: "", top: null, dense: null, at: 0, live: false, cursor: null, newest: "cur" });
  const otherDeps = {
    ledger: createCopyOrder(), removals: createRemovals(),
    numberOf: () => 7, readsSent: () => 6, forgetArchived: () => {},
    foldReadState: () => false, noteReplyGaps: () => {}, markUnchanged: () => {}, staleAsOf: () => null,
  };
  assert.equal(foldDeltaIn(other, {
    messages: [], threads: [], thread: null, next_after: "next",
    delta: { deleted: [], removed_threads: [], complete: true },
  }, "cur", "main", "main", otherDeps), true);
  assert.equal(other.threads[0].binding.state, "pinned", "another channel's answer struck this channel's card");
  // A live copy of a root without the binding key keeps the held (struck) binding; a
  // facts copy with explicit null clears it.
  const struck = canon.messages.find((m) => m.id === "100");
  const kept = foldLiveIn(canon, { id: "100", timestamp: at(1), content: "!@fake-agent a",
    thread: { id: "ta", is_root: true, reply_count: 2, reply_count_exact: true } }, true, false, null, deps);
  assert.equal(kept.thread.binding.state, "superseded");
  assert.equal(struck.thread.binding.state, "superseded");
  const cleared = foldLiveIn(canon, { id: "100", timestamp: at(1), content: "edited, pin gone",
    thread: { id: "ta", is_root: true, reply_count: 2, reply_count_exact: true, binding: null } }, true, false, null, deps);
  assert.equal(cleared.thread.binding, null);
});

test("`#624 voice-page-modularity`: an unplaced message placed by a read, and which newer pages speak for it, from the module alone", () => {
  const { emptyCanon, placeFromPageIn, newerPage, newerPageSpeaksFor, answeredThread, createCopyOrder } = CHANNELS;
  const canon = emptyCanon("c");
  const reply = { id: "1", timestamp: "2026-10-01T00:00:01Z", thread: { id: "t", is_root: false } };
  const bare = { id: "1", timestamp: "2026-10-01T00:00:01Z" };
  assert.deepStrictEqual([answeredThread(reply), answeredThread(bare), answeredThread({ id: "r", thread: { id: "t", is_root: true } })], ["t", null, null]);
  canon.views.set("thread:t", { floor: null, more: false, notice: "", top: null, dense: null, at: 0, live: true, cursor: null, fullSent: 5 });
  assert.deepStrictEqual([newerPage(canon, "thread", 4, "t"), newerPage(canon, "thread", 5, "t"), newerPage(canon, "main", 0)], [true, false, false]);
  assert.deepStrictEqual([newerPageSpeaksFor(canon, reply, 4), newerPageSpeaksFor(canon, bare, 4)], [true, false]);
  // The stream's bare copy, unplaced; a read's answer carrying its thread record places it.
  const ledger = createCopyOrder();
  canon.messages = [bare];
  canon.unplaced.add("1");
  assert.equal(placeFromPageIn({ messages: [reply] }, canon, 6, null, ledger), true);
  assert.deepStrictEqual([canon.unplaced.has("1"), canon.messages[0].thread.id], [false, "t"]);
  // Nothing unplaced: nothing placed.
  assert.equal(placeFromPageIn({ messages: [reply] }, canon, 6, null, ledger), false);
  // One the store lost, put back unless a newer page that speaks for it has landed.
  canon.messages = [];
  canon.unplaced.add("1");
  assert.equal(placeFromPageIn({ messages: [reply] }, canon, 4, null, ledger), false, "a reply a newer thread page speaks for came back");
  canon.unplaced.add("1");
  assert.equal(placeFromPageIn({ messages: [reply] }, canon, 6, null, ledger), true);
  assert.deepStrictEqual(canon.messages.map((m) => m.id), ["1"]);
});

test("`#624 voice-page-modularity`: a page folded into a store, from the module alone, the page's part injected in order", () => {
  const { emptyCanon, foldPageIn, createCopyOrder, createRemovals } = CHANNELS;
  const at = (s) => `2026-10-01T00:00:${String(s).padStart(2, "0")}Z`;
  const canon = emptyCanon("c");
  const seen = [];
  const deps = {
    ledger: createCopyOrder(), removals: createRemovals(), numberOf: () => 3,
    foldOf: (held) => { seen.push(["fold", held]); return { takes: () => true, answers: () => true }; },
    scopeChanged: () => seen.push(["scope"]),
    staleAsOf: () => null,
    foldReadState: () => seen.push(["read"]),
    noteReplyGaps: (before) => seen.push(["gaps", before.size]),
  };
  const page = { messages: [{ id: "1", timestamp: at(1) }, { id: "2", timestamp: at(2) }], has_more: true, has_threads: true,
    next_after: "cur", thread: { id: "t" } };
  foldPageIn(canon, page, false, "main", null, "main", null, deps);
  assert.deepStrictEqual(canon.messages.map((m) => m.id), ["1", "2"]);
  assert.deepStrictEqual([canon.scope, canon.hasThreads], ["t", true], "a page naming its thread did not scope the channel");
  const cover = canon.views.get("main");
  assert.deepStrictEqual([cover.newest, cover.fullSent, cover.more, cover.floor], ["cur", 3, true, Date.parse(at(1))]);
  assert.deepStrictEqual(seen, [["scope"], ["fold", null], ["read"], ["gaps", 0]], "the page's part came in another order");
  // A page the server answered from its own copy moves no cover, cursor or full read.
  seen.length = 0;
  foldPageIn(canon, { ...page, refresh_failed: "slow", next_after: "other" }, false, "main", null, "main", null, deps);
  assert.equal(canon.views.get("main").newest, "cur", "a failed refresh moved the forward cursor");
  assert.deepStrictEqual(seen.map(([what]) => what), ["fold", "read", "gaps"], "a scope that did not change asked for columns");
});

test("`#2843`: a dated empty page or delta clears no known envelope and makes no empty cover, and a dated page with rows still covers first", () => {
  const { emptyCanon, foldPageIn, foldDeltaIn, createCopyOrder, createRemovals } = CHANNELS;
  const pageDeps = (seen = []) => ({
    ledger: createCopyOrder(), removals: createRemovals(), numberOf: () => 3,
    foldOf: () => ({ takes: () => true, answers: () => true }),
    scopeChanged: () => seen.push("scope"), staleAsOf: () => null,
    foldReadState: () => {}, noteReplyGaps: () => {},
  });
  const canon = emptyCanon("c");
  canon.scope = "t";
  canon.hasThreads = true;
  canon.threadContainer = true;
  canon.complete = true;
  canon.messages = [{ id: "1", timestamp: "2026-10-01T00:00:01Z" }];
  const seen = [];
  // A gated, cold or copy-less answer: dated, empty, and saying nothing of the
  // envelope. Its false and absent fields are unknown, not facts.
  foldPageIn(canon, { messages: [], threads: [], thread: null, has_more: true, has_threads: false,
    thread_container: false, refresh_failed: "being read" }, false, "flat", null, "flat", null, pageDeps(seen));
  assert.deepStrictEqual([canon.scope, canon.hasThreads, canon.threadContainer], ["t", true, true],
    "a dated empty page cleared known envelope facts");
  assert.deepStrictEqual(seen, [], "a dated empty page said the scope changed");
  assert.equal(canon.views.has("flat"), false, "a dated empty page poisoned the view with an empty cover");
  assert.deepStrictEqual(canon.messages.map((m) => m.id), ["1"], "a dated empty page took held rows out");

  // The forward twin: an empty, incomplete dated delta at the same cursor.
  canon.views.set("main", { floor: null, more: false, notice: "kept", top: null, dense: null, at: 0,
    live: true, cursor: null, newest: "cur" });
  assert.equal(foldDeltaIn(canon, { messages: [], threads: [], thread: null, notice: "", has_threads: false,
    thread_container: false, refresh_failed: "being read", next_after: "cur",
    delta: { deleted: [], removed_threads: [], complete: false, more: false } }, "cur", "main", "main", {
    ledger: createCopyOrder(), removals: createRemovals(), numberOf: () => 4, readsSent: () => 4,
    forgetArchived: () => {}, foldReadState: () => false, noteReplyGaps: () => {},
    markUnchanged: () => {}, staleAsOf: () => null,
  }), true);
  assert.deepStrictEqual([canon.scope, canon.hasThreads, canon.threadContainer, canon.complete,
    canon.views.get("main").notice, canon.views.get("main").newest], ["t", true, true, true, "kept", "cur"],
  "a dated empty delta cleared known envelope, completeness, notice or cursor");

  // Rows a dated copy does hold are useful: they make the first cover, place
  // what they carry, and their positive envelope facts are taken.
  const fresh = emptyCanon("c");
  fresh.unplaced.add("2");
  fresh.unplaced.add("3");
  foldPageIn(fresh, { messages: [{ id: "2", timestamp: "2026-10-01T00:00:02Z" }], threads: [], thread: null,
    has_more: true, has_threads: true, thread_container: true, refresh_failed: "from the copy" },
  false, "flat", null, "flat", null, pageDeps());
  assert.equal(fresh.views.has("flat"), true, "a dated page with rows made no first cover");
  assert.deepStrictEqual([fresh.hasThreads, fresh.threadContainer], [true, true]);
  assert.deepStrictEqual([...fresh.unplaced], ["3"], "a dated page did not place the row it carried, or placed one it lacked");
});

test("`#1985 vibe-talk-windowed-all-view-fixes`: a flat page's own thread summaries are held at once, so its chips paint on first render", () => {
  const { emptyCanon, foldPageIn, createCopyOrder, createRemovals } = CHANNELS;
  const canon = emptyCanon("c");
  const deps = {
    ledger: createCopyOrder(), removals: createRemovals(), numberOf: () => 1,
    foldOf: () => ({ takes: () => true, answers: () => true }),
    scopeChanged: () => {}, staleAsOf: () => null, foldReadState: () => {}, noteReplyGaps: () => {},
  };
  const summary = { id: "t1", display_name: "my-thread-slug", reply_count: 7, reply_count_exact: true, updated_at: "2026-10-01T00:00:02Z" };
  foldPageIn(canon, { messages: [{ id: "1", timestamp: "2026-10-01T00:00:01Z", thread: { id: "t1", is_root: true } }],
    threads: [summary], has_more: false, has_threads: true }, false, "flat", null, "flat", null, deps);
  assert.deepStrictEqual(canon.threads.map((held) => held.id), ["t1"], "a flat page's thread summaries were discarded");
  assert.equal(canon.threads[0].display_name, "my-thread-slug");
  assert.equal(canon.threads[0].reply_count, 7);
});

test("`#624 voice-page-modularity`: what a store holds of every thread's replies, and what their counts say, from the module alone", () => {
  const { emptyCanon, replyTallyOf, exactReplyCount, tallyRecord, unseenRepliesIn, emptyTally } = CHANNELS;
  const canon = emptyCanon("c");
  const root = { id: "r", thread: { id: "t", is_root: true, reply_count: 4, reply_count_exact: true } };
  const reply = (id) => ({ id, thread: { id: "t", is_root: false } });
  canon.messages = [root, reply("1"), reply("2")];
  canon.threads = [{ id: "t", reply_count: 3, reply_count_exact: true, root: { id: "r" } }];
  canon.dismissed = new Set(["1"]);
  const tally = replyTallyOf(canon, (message, done) => !done.has(String(message.id)));
  assert.deepStrictEqual(tally.threads.get("t"), { held: 2, unread: 1 });
  assert.equal(tally.byRoot.get("r").id, "t");
  // The highest exact count of summary, the store's record and the one given; a count not said exact is none.
  assert.equal(exactReplyCount("t", root, tally), 4);
  assert.equal(exactReplyCount("t", root, tally, { reply_count: 9, reply_count_exact: true }), 9);
  assert.equal(exactReplyCount("x", null, emptyTally()), null);
  // Unseen: the count less what is held and what is known old.
  assert.equal(unseenRepliesIn(canon, "t", root, tally), 2);
  canon.replyGaps.set("t", 1);
  assert.equal(unseenRepliesIn(canon, "t", root, tally), 1);
  // A root whose copy came without a record has its summary's.
  assert.deepStrictEqual(tallyRecord({ id: "r" }, { ...emptyTally(), byRoot: new Map([["r", { id: "t", reply_count: 3, reply_count_exact: true }]]) }),
    { id: "t", root_message_id: "r", is_root: true, reply_count: 3, reply_count_exact: true,
      unread_count: undefined, unread_exact: undefined, last_reply_at: undefined,
      last_reply_author: undefined, last_reply_author_id: undefined, last_reply_excerpt: undefined,
      participants: undefined, participants_more: undefined, pinned: undefined,
      root_done: undefined, replies_done: undefined });
  // A scoped channel's replies are not a thread's.
  canon.scope = "t";
  assert.equal(replyTallyOf(canon, () => true).threads.has("t"), false);
});

test("`#2632 vibe-talk-thread-unread-count-one-fold`: the one unread fold is seeded by the server's count and moved by local held flips since", () => {
  const { emptyCanon, replyTallyOf, threadUnreadOf } = CHANNELS;
  const canon = emptyCanon("c");
  const root = { id: "r", thread: { id: "t", is_root: true, reply_count: 2, reply_count_exact: true, unread_count: 2, unread_exact: true } };
  const reply = (id) => ({ id, thread: { id: "t", is_root: false } });
  canon.messages = [root, reply("1"), reply("2")];
  canon.threads = [{ id: "t", reply_count: 2, reply_count_exact: true, unread_count: 2, unread_exact: true, root: { id: "r" } }];
  const tallyOf = () => replyTallyOf(canon, (message, done) => !done.has(String(message.id)));
  // Both held and unread: the fold says 2, as the server's count does.
  assert.deepStrictEqual(threadUnreadOf(canon, "t", root, tallyOf()), { unread: 2, unseen: 0, serverExact: true });
  // Marked read locally, with no fold of any page since: the fold follows at once, though the
  // server's count on the root and the summary still says 2.
  canon.dismissed = new Set(["1", "2"]);
  assert.deepStrictEqual(threadUnreadOf(canon, "t", root, tallyOf()), { unread: 0, unseen: 0, serverExact: true });

  // The server counts replies the page does not hold: 7 unread of 120, 2 held and unread.
  // Marking both held replies read moves the fold to 5 at once — the unheld 5 stay counted.
  const big = emptyCanon("c");
  const bigRoot = { id: "r", thread: { id: "t", is_root: true, reply_count: 120, reply_count_exact: true, unread_count: 7, unread_exact: true } };
  big.messages = [bigRoot, reply("1"), reply("2")];
  big.threads = [{ id: "t", reply_count: 120, reply_count_exact: true, unread_count: 7, unread_exact: true, root: { id: "r" } }];
  big.replyGaps.set("t", 118);
  const bigTallyOf = () => replyTallyOf(big, (message, done) => !done.has(String(message.id)));
  assert.deepStrictEqual(threadUnreadOf(big, "t", bigRoot, bigTallyOf()), { unread: 7, unseen: 0, serverExact: true });
  big.dismissed = new Set(["1", "2"]);
  assert.deepStrictEqual(threadUnreadOf(big, "t", bigRoot, bigTallyOf()), { unread: 5, unseen: 0, serverExact: true });
  // A store that holds none of the replies: the server's count stands, with its exactness.
  const cold = emptyCanon("c");
  cold.messages = [bigRoot];
  cold.threads = big.threads;
  assert.deepStrictEqual(threadUnreadOf(cold, "t", bigRoot,
    replyTallyOf(cold, (message, done) => !done.has(String(message.id)))),
    { unread: 7, unseen: 120, serverExact: true });
});

test("`#624 voice-page-modularity`: the channel store's owner opens a channel afresh and answers the current store", () => {
  const { createChannelStore } = CHANNELS;
  const store = createChannelStore();
  const first = store.current();
  assert.equal(first.channel, "");
  first.messages.push({ id: "1" });
  const opened = store.open(42);
  assert.equal(store.current(), opened);
  assert.deepStrictEqual([opened.channel, opened.messages.length], ["42", 0], "a channel opened did not start afresh");
  assert.equal(store.open().channel, "");
  assert.notEqual(createChannelStore().current(), store.current(), "two owners share a store");
});

test("`#624 voice-page-modularity`: Done in the store at once, and taken back exactly when its write fails, from the module alone", () => {
  const { emptyCanon, markDoneIn, settleDoneIn } = CHANNELS;
  const unread = (message, done) => !done.has(String(message.id));
  const canon = emptyCanon("c");
  const root = { id: "r", thread: { id: "t", is_root: true, reply_count: 3, reply_count_exact: true } };
  canon.messages = [root, { id: "1", thread: { id: "t", is_root: false } }];
  canon.dismissed = new Set(["1"]);
  // Done on the root, from Main: the store at once, and its thread's unplaced replies settled.
  const mark = markDoneIn(canon, ["r", "1"], true, true, unread);
  assert.deepStrictEqual([mark.flipped, [...canon.dismissed].sort(), mark.settled], [["r"], ["1", "r"], [["t", 2]]]);
  assert.deepStrictEqual([canon.replyGaps.get("t"), canon.settledByDone.get("t")], [2, 2]);
  // The write failed: exactly what it changed goes back.
  settleDoneIn(mark, false);
  assert.deepStrictEqual([[...canon.dismissed], canon.replyGaps.has("t"), canon.settledByDone.has("t")], [["1"], false, false]);
  // Succeeded: nothing taken back.
  const kept = markDoneIn(canon, ["r"], true, true, unread);
  settleDoneIn(kept, true);
  assert.equal(canon.dismissed.has("r"), true);
  // Put back takes back what Done settled; failing, it is settled again.
  const back = markDoneIn(canon, ["r"], false, false, unread);
  assert.deepStrictEqual([canon.dismissed.has("r"), canon.replyGaps.has("t"), back.unsettled], [false, false, [["t", 2]]]);
  settleDoneIn(back, false);
  assert.deepStrictEqual([canon.dismissed.has("r"), canon.replyGaps.get("t")], [true, 2]);
  // No store for the channel on screen: nothing changed, nothing to take back.
  const none = markDoneIn(null, ["x"], true, true, unread);
  assert.deepStrictEqual([none.flipped, none.settled, none.unsettled, none.canon], [[], [], [], null]);
  settleDoneIn(none, false);
});

test("`#2507` (review F2): the identities revision moves with every change to who \"me\" is, and with nothing else", () => {
  const { createIdentities } = CHANNELS;
  const kept = new Map();
  const storage = { getItem: (key) => kept.get(key) ?? null, setItem: (key, value) => kept.set(key, value),
    removeItem: (key) => kept.delete(key) };
  const who = createIdentities({ storage: () => storage, identityKey: "choices", providerOf: () => null });
  const revisions = [who.revision()];
  const moved = (what) => {
    revisions.push(who.revision());
    assert.ok(revisions.at(-1) > revisions.at(-2), `${what} did not move the revision`);
  };
  who.load(); moved("load");
  who.choose("7", "me"); moved("a choice in Settings");
  who.replaceChoices({ 7: "human" }); moved("another device's choices");
  who.noteSelfAuthor("11"); moved("our own account learned");
  who.setOwnerAuthorId("12"); moved("the owner's account configured");
  who.learnOwnerIds(["13"]); moved("the owner's accounts learned");
  who.learnProviderAccounts([{ self_author_id: "14" }]); moved("a provider's accounts learned");
  const still = who.revision();
  who.noteSelfAuthor("11");
  who.noteAuthor("c1", "5", "agent", true);
  who.bucketFor("5", true, "c1");
  assert.equal(who.revision(), still, "the same self account again, a census note or a read moved the revision");
});

test("`#624 voice-page-modularity`: who is who has one owner: choices beat guesses, us is `me`, the sole other bot is the coder", () => {
  const { createIdentities, AUTHORS_KEY, LEGACY_AUTHORS_KEY, SELF_ID_KEY, BUCKETS } = CHANNELS;
  const kept = new Map([
    ["choices", JSON.stringify({ 7: "human", 8: "nonsense" })],
    [AUTHORS_KEY, JSON.stringify({ c1: { 5: { name: "agent", bot: true } }, broken: [1] })],
    [LEGACY_AUTHORS_KEY, "{}"],
    [SELF_ID_KEY, "9"],
  ]);
  const storage = { getItem: (key) => kept.get(key) ?? null, setItem: (key, value) => kept.set(key, value),
    removeItem: (key) => kept.delete(key) };
  const providers = new Map();
  const who = createIdentities({ storage: () => storage, identityKey: "choices", providerOf: (id) => providers.get(id) ?? null });
  assert.deepStrictEqual([...who.buckets()], ["me", "coder", "human", "bot"]);
  assert.equal(who.buckets(), BUCKETS);
  // Nothing known until load: the bridge's own account is not yet ours.
  assert.equal(who.bucketFor("9", true, "c1"), "unknown", "before load, the census is empty and nothing is ours");
  who.load();
  assert.ok(!kept.has(LEGACY_AUTHORS_KEY), "the flat census was not shed");
  assert.deepStrictEqual(who.seenIn("broken"), {}, "a corrupt channel entry survived");
  assert.equal(who.choiceOf("8"), undefined, "a bucket that is not ours survived");
  assert.equal(who.choiceOf("7"), "human");
  assert.ok(who.chosen("7") && !who.chosen("5"));
  // 1. The reader said so; 2. us; 3. a person; 6. the only other bot in the channel.
  assert.equal(who.bucketFor("7", true, "c1"), "human");
  assert.equal(who.bucketFor("9", true, "c1"), "me");
  assert.equal(who.bucketFor("3", false, "c1"), "human");
  assert.equal(who.bucketFor("5", true, "c1"), "coder");
  // A second bot in the channel makes it a coin toss; in another channel the first is alone again.
  assert.ok(who.noteAuthor("c1", "6", "other", true));
  assert.ok(!who.noteAuthor("c1", "6", "other", true), "the same author twice is news");
  assert.equal(who.bucketFor("5", true, "c1"), "unknown");
  assert.ok(who.noteAuthor("c2", "5", "agent", true));
  assert.equal(who.bucketFor("5", true, "c2"), "coder");
  who.keepSeen();
  assert.deepStrictEqual(Object.keys(JSON.parse(kept.get(AUTHORS_KEY))).sort(), ["c1", "c2"]);
  // The owner's accounts, configured three ways.
  who.setOwnerAuthorId("40");
  who.learnOwnerIds(["41", "", 42]);
  who.learnProviderAccounts([{ self_author_id: "50", owner_author_id: "43" }]);
  assert.deepStrictEqual(["40", "41", "42", "43"].map((id) => who.isOwnerId(id)), [true, true, false, true]);
  assert.ok(who.isSelfId("50") && who.isSelfId("9") && !who.isSelfId(""));
  who.setOwnerAuthorId("");
  assert.ok(!who.isOwnerId("40"));
  // 4 and 5. A named coding agent, and where only named ones may be: the provider's, else the deployment's.
  who.setDeploymentCodingAgents({ coding_agent_ids: ["6"], coding_agents_named_only: true });
  assert.equal(who.bucketFor("6", true, "c1"), "coder");
  assert.equal(who.bucketFor("5", true, "c2"), "unknown");
  providers.set("c2", { coding_agent_ids: [] });
  assert.equal(who.bucketFor("5", true, "c2"), "coder", "a described provider did not carry its own");
  assert.equal(who.codingAgentsOf("c2").namedOnly, false);
  // A choice is kept; another device's replace them.
  who.choose("5", "bot");
  assert.deepStrictEqual(JSON.parse(kept.get("choices")), { 7: "human", 5: "bot" });
  who.replaceChoices({ 9: "coder" });
  assert.equal(who.bucketFor("9", true, "c1"), "coder");
  assert.equal(who.choiceOf("7"), undefined);
  // The account this bridge posts as: news once, and kept.
  assert.ok(who.noteSelfAuthor("51"));
  assert.ok(!who.noteSelfAuthor("51") && !who.noteSelfAuthor(""));
  assert.equal(kept.get(SELF_ID_KEY), "51");
});

test("`#624 voice-page-modularity`: summaries are asked once per row, two at a time, and their failures said once", async () => {
  const { createSummaries, summaryKey, SUMMARY_IN_FLIGHT } = CHANNELS;
  assert.equal(SUMMARY_IN_FLIGHT, 2);
  assert.equal(summaryKey({ id: "a", also: ["b", "c"] }), "a b c");
  const timers = [];
  const answers = new Map();
  const asked = [];
  const said = [];
  let renders = 0;
  let askedAgain = 0;
  let channel = "c1";
  const rows = createSummaries({
    clock: { setTimeout: (run) => timers.push(run), clearTimeout: () => {} },
    channel: () => channel,
    threadOf: () => null,
    fetch: (where, id, also) => {
      asked.push([where, id, ...also].join(" "));
      return new Promise((resolve, reject) => answers.set(id, { resolve, reject }));
    },
    render: () => { renders += 1; },
    failuresReported: (count, why) => said.push(`${count} ${why}`),
    askAgain: () => { askedAgain += 1; },
  });
  const settle = () => new Promise((resolve) => setImmediate(resolve));
  // Off, nothing is asked.
  rows.ask([{ id: "1" }]);
  assert.deepStrictEqual(asked, []);
  assert.deepStrictEqual(rows.setMode(true), { entered: true, recheck: false });
  // The row asked about while off was queued, then left behind by the mode: asked again now.
  rows.ask([{ id: "1", also: ["1b"] }, { id: "2" }, { id: "3" }, { id: "2" }]);
  assert.deepStrictEqual(asked, ["c1 1 1b", "c1 2"], "more than two on the wire, or a row asked twice");
  rows.ask([{ id: "2" }]);
  assert.equal(asked.length, 2);
  answers.get("1").resolve({ summary: "short", backend: "model", generated_in_ms: 1200 });
  await settle();
  assert.deepStrictEqual(rows.held("1 1b"), { text: "short" });
  assert.equal(rows.backend(), "model");
  assert.deepStrictEqual(rows.times(), [1200]);
  assert.deepStrictEqual(asked, ["c1 1 1b", "c1 2", "c1 3"], "the queue did not move on");
  answers.get("2").resolve({ state: "below_threshold" });
  answers.get("3").reject({ code: "summarizer_error", message: "vendor down" });
  await settle();
  assert.deepStrictEqual(rows.held("2"), { text: null });
  assert.equal(rows.held("3").failed, true);
  assert.deepStrictEqual(said, [], "a failure said before the turn ended");
  timers.shift()();
  assert.deepStrictEqual(said, ["1 vendor down"]);
  // Re-entering forgets failures, not settled answers.
  rows.setMode(false);
  rows.setMode(true);
  assert.equal(rows.held("3"), undefined);
  assert.deepStrictEqual(rows.held("2"), { text: null });
  rows.ask([{ id: "2" }, { id: "3" }]);
  assert.deepStrictEqual(asked.slice(3), ["c1 3"]);
  // A server with no summariser: the note's reason, no pill, and a re-check is one request.
  answers.get("3").reject({ code: "summarizer_not_configured", message: "HTTP 503 ...", detail: "no key" });
  await settle();
  timers.shift()();
  assert.equal(rows.unavailable(), "no key");
  assert.deepStrictEqual(said, ["1 vendor down"], "a deployment-level refusal went to the pill");
  assert.deepStrictEqual(rows.setMode(true), { entered: true, recheck: true });
  assert.equal(rows.unavailable(), "");
  rows.ask([{ id: "3" }, { id: "4" }], 1);
  assert.deepStrictEqual(asked.slice(4), ["c1 3"]);
  answers.get("3").resolve({ summary: "back" });
  await settle();
  assert.equal(askedAgain, 1, "a healthy re-check did not ask about the rest");
  // The owner's setting off at the server: asked again only once it holds it on.
  rows.ask([{ id: "5" }]);
  answers.get("5").reject({ code: "summaries_off" });
  await settle();
  assert.equal(rows.settingLanded(() => false), false);
  assert.equal(rows.settingLanded(() => true), true);
  assert.equal(rows.settingLanded(() => assert.fail("read the server's setting with nothing refused")), false);
  rows.ask([{ id: "5" }]);
  assert.equal(asked.filter((one) => one === "c1 5").length, 2);
  // A row queued for another channel is forgotten, not sent.
  answers.get("5").resolve({ summary: "x" });
  rows.ask([{ id: "6" }, { id: "7" }, { id: "8" }]);
  channel = "c2";
  answers.get("6").resolve({ summary: "x" });
  await settle();
  assert.ok(!asked.includes("c1 8") && !asked.includes("c2 8"), "a request left behind by its channel was sent");
  // The server disabled it: not entered.
  rows.setDisabledByServer("off here");
  assert.deepStrictEqual(rows.setMode(true), { entered: false, recheck: false });
  assert.ok(renders > 0);
});

test("`#3469` review: a forgotten credential's summaries go whole, the pump sends nothing behind a stale answer, and the reader's mode stands", async () => {
  const { createSummaries } = CHANNELS;
  const timers = [];
  const answers = [];
  const asked = [];
  const said = [];
  let renders = 0;
  const rows = createSummaries({
    clock: {
      setTimeout: (run) => { const timer = { run, cleared: false }; timers.push(timer); return timer; },
      clearTimeout: (timer) => { timer.cleared = true; },
    },
    channel: () => "c1",
    threadOf: () => null,
    fetch: (where, id) => {
      asked.push(id);
      return new Promise((resolve, reject) => answers.push({ id, resolve, reject }));
    },
    render: () => { renders += 1; },
    failuresReported: (count, why) => said.push(`${count} ${why}`),
    askAgain: () => assert.fail("a forgotten re-check asked about the rest"),
  });
  const settle = () => new Promise((resolve) => setImmediate(resolve));
  rows.setMode(true);
  rows.ask([{ id: "1" }, { id: "2" }, { id: "3" }, { id: "4" }, { id: "5" }]);
  assert.deepStrictEqual(asked, ["1", "2"], "more than two on the wire");
  answers[0].resolve({ summary: "old words", backend: "old model", generated_in_ms: 900 });
  await settle();
  assert.deepStrictEqual(asked, ["1", "2", "3"]);
  // One failure waiting on its timer, two requests on the wire, one row queued.
  answers[1].reject({ code: "summarizer_error", message: "vendor down" });
  await settle();
  assert.deepStrictEqual(asked, ["1", "2", "3", "4"]);
  rows.setDisabledByServer("off here");
  rows.forget();
  assert.deepStrictEqual(
    [rows.held("1"), rows.held("2"), rows.backend(), rows.times(), rows.unavailable(), rows.disabledByServer(), rows.mode()],
    [undefined, undefined, "", [], "", "", true],
    "the cache kept something the server said, or the reader's mode was switched off");
  assert.equal(timers[0].cleared, true, "the failure timer still standing");
  timers[0].run();
  // The wire answers late, one with words and one with a stale refusal: neither
  // lands, neither is said, and the pump behind them sends nothing at all.
  const rendersAtForget = renders;
  answers[2].resolve({ summary: "late words", backend: "late model", generated_in_ms: 10 });
  const stale = Object.assign(new Error("stale"), { credentialStale: true });
  answers[3].reject(stale);
  await settle();
  assert.deepStrictEqual(asked, ["1", "2", "3", "4"], "the pump sent a queued row under the next credential");
  assert.deepStrictEqual([rows.held("3"), rows.held("4"), said, renders], [undefined, undefined, [], rendersAtForget]);
  // The same rows are asked about afresh, two at a time, without the mode moving.
  rows.ask([{ id: "1" }, { id: "2" }, { id: "3" }]);
  assert.deepStrictEqual(asked.slice(4), ["1", "2"], "an asked row wasn't asked again, or the old count held the pump");
  answers[4].resolve({ summary: "new words" });
  await settle();
  assert.deepStrictEqual(asked.slice(4), ["1", "2", "3"]);
  assert.deepStrictEqual(rows.held("1"), { text: "new words" });
});

test("`#624 voice-page-modularity`: the channel directory holds what the server said the channels and services are", () => {
  const { createChannelDirectory } = CHANNELS;
  const directory = createChannelDirectory();
  assert.deepStrictEqual([directory.channels(), directory.hidden(), directory.known("1"), directory.providerOf("1")],
    [[], [], null, null]);
  // The two empties, side by side (`#3417 docs-channel-filter`). Nothing adopted yet
  // proves nothing about a channel, while an adopted empty list is the server really
  // listing none — the last one removed, or an older server sending no channels.
  assert.equal(directory.channelIds(), null, "an unloaded directory claimed the server lists no channels");
  directory.setChannels([]);
  assert.deepStrictEqual(directory.channelIds(), [], "an adopted empty list still read as unloaded");
  assert.deepStrictEqual(directory.capabilities(), { threading: false, broadcast: false, upstreamReadMark: false, upstreamClear: false,
    idempotentPosts: false, repliesInThread: false, liveDelivery: "off", livePollSeconds: 0 });
  const kept = directory.learnProviders([{ key: "slack" }, null, { key: 3 }, { key: "discord" }, { key: "slack", name: "again" }]);
  assert.deepStrictEqual(kept.map((one) => one.key), ["slack", "discord", "slack"], "every provider that passes is kept");
  assert.deepStrictEqual([...directory.providers().keys()], ["slack", "discord"]);
  assert.equal(directory.providers().get("slack").name, "again", "the later description of a key did not win");
  assert.deepStrictEqual(directory.learnProviders("not a list"), []);
  assert.equal(directory.providers().size, 0, "learning replaces what was known");
  directory.learnProviders([{ key: "slack" }]);
  const list = [{ id: 1, label: "one", provider: "slack" }, { id: "2", label: "two" }];
  directory.setChannels(list);
  assert.equal(directory.channels(), list);
  assert.deepStrictEqual(directory.channelIds(), ["1", "2"], "the adopted ids aren't strings");
  assert.equal(directory.known("1"), list[0], "ids are compared as strings");
  assert.equal(directory.providerOf(1).key, "slack");
  assert.equal(directory.providerOf("2"), null);
  directory.replaceChannel({ id: "1", label: "renamed", provider: "slack" });
  assert.deepStrictEqual(directory.channels().map((one) => one.label), ["renamed", "two"]);
  assert.notEqual(directory.channels(), list, "a replacement changed the server's list in place");
  directory.setHidden([{ id: "9" }]);
  assert.deepStrictEqual(directory.hidden(), [{ id: "9" }]);
  directory.setCapability("threading", true);
  directory.setCapability("liveDelivery", "push");
  assert.equal(directory.capabilities().threading && directory.capabilities().liveDelivery === "push", true);
  directory.setRegistrationSupported(true);
  directory.setDiscoverySupported(true);
  directory.setProviderName("Example Chat");
  assert.deepStrictEqual([directory.registrationSupported(), directory.discoverySupported(), directory.providerName()],
    [true, true, "Example Chat"]);
});

test("`#624 voice-page-modularity`: the store's rules for messages the stream left unplaced, from the module alone", () => {
  const { emptyCanon, unplacedToAsk, answerUnplaced, heldAsSent, heldNow } = CHANNELS;
  const canon = emptyCanon("c");
  for (const id of ["a", "b", "c", "d"]) canon.unplaced.add(id);
  canon.unplacedSince.set("a", 1);
  canon.unplacedSince.set("b", 5);
  canon.removed.set("d", 1);
  assert.deepStrictEqual(unplacedToAsk(canon), ["a", "b", "c"], "a message removed upstream is asked for");
  // A read sent at arrival 3 answers for "a" (arrived at 1) and "c" (saved before a reload), not "b".
  answerUnplaced(canon, 3);
  assert.deepStrictEqual([...canon.unplacedAnswered].sort(), ["a", "c", "d"]);
  assert.deepStrictEqual(unplacedToAsk(canon), ["b"]);
  // Placed since: forgotten by the next answer.
  canon.unplaced.delete("a");
  answerUnplaced(canon, 3);
  assert.ok(!canon.unplacedAnswered.has("a") && !canon.unplacedSince.has("a"));
  const one = { id: "1" };
  const two = { id: "2" };
  canon.messages = [one, two];
  const held = heldNow(canon);
  assert.equal(heldAsSent(canon, held), true);
  canon.messages = [one, { ...two }];
  assert.equal(heldAsSent(canon, held), false, "a replaced copy reads as held");
  canon.messages = [one];
  assert.equal(heldAsSent(canon, held), false, "a message taken out reads as held");
});

test("`#624 voice-page-modularity`: unpacking reads each thread once, three at a time, and again only once it has grown", async () => {
  const { createUnpackReads, UNPACK_READS_AT_ONCE } = CHANNELS;
  assert.equal(UNPACK_READS_AT_ONCE, 3);
  const pending = new Map();
  const ended = [];
  let landed = true;
  const reads = createUnpackReads({
    fetch: (id) => new Promise((resolve, reject) => pending.set(id, { resolve, reject })),
    land: (_id, fetched) => fetched,
    ended: (id) => ended.push(id),
    guard: (run) => { run(); },
  });
  const settle = () => new Promise((resolve) => setImmediate(resolve));
  // Owed: replies short of the count, and no cover saying all is held.
  assert.equal(reads.owed({ id: "t1", count: 5 }, 2, undefined), true);
  assert.equal(reads.owed({ id: "t1", count: 5 }, 2, { more: false }), false, "a thread held whole is owed a read");
  assert.equal(reads.owed({ id: "t1" }, 0, undefined), true, "a thread with no count and nothing held is not owed");
  assert.equal(reads.owed({ id: "t1" }, 0, { more: true }), false);
  for (const id of ["t1", "t2", "t3", "t4", "t1"]) reads.queue(id);
  reads.queue("");
  assert.deepStrictEqual([...pending.keys()], ["t1", "t2", "t3"], "more than three read at once, or one twice");
  assert.equal(reads.state("t4"), "queued");
  assert.equal(reads.owed({ id: "t1", count: 5 }, 2, undefined), false, "a thread being read is owed again");
  pending.get("t1").resolve(true);
  await settle();
  assert.deepStrictEqual([reads.state("t1"), ended], ["done", ["t1"]]);
  assert.ok(pending.has("t4"), "the queue did not move on");
  pending.get("t2").reject(new Error("down"));
  landed = false;
  pending.get("t3").resolve(landed);
  await settle();
  assert.deepStrictEqual([reads.state("t2"), reads.state("t3")], ["failed", undefined]);
  assert.equal(reads.owed({ id: "t2", count: 9 }, 0, undefined), false, "a failed read is asked again");
  // Done: owed again only once its count has grown past the one it had when it landed.
  assert.equal(reads.owed({ id: "t1", count: 5 }, 3, undefined), false);
  assert.equal(reads.owed({ id: "t1", count: 6 }, 3, undefined), true);
  assert.equal(reads.state("t1"), undefined, "a grown thread kept its done read");
  reads.forget();
  assert.equal(reads.state("t4"), undefined);
});

test("`#3469 system-messages-page`: a forgotten unpack read lands nothing and doesn't settle its replacement", async () => {
  // The toggle forgets the queue whole, and a thread it hid can be asked for
  // again in the new state while its old read is still on the wire — the
  // central client re-issues that request under the new flag, so the answer
  // isn't even the one that was asked for. The generation guard stood
  // untested: without it the old answer lands over the reset and marks the
  // thread done while its own read is still running, and a failure marks it
  // failed, which nothing asks again.
  const { createUnpackReads } = CHANNELS;
  const settle = () => new Promise((resolve) => setImmediate(resolve));
  for (const ending of ["answer", "failure"]) {
    const pending = [];
    const landed = [];
    const reads = createUnpackReads({
      fetch: (id) => new Promise((resolve, reject) => pending.push({ id, resolve, reject })),
      land: (id, fetched) => { landed.push([id, fetched]); return true; },
      ended: () => {},
      guard: (run) => { run(); },
    });
    reads.queue("weekly");
    reads.forget();
    reads.queue("weekly");
    assert.equal(pending.length, 2, "fixture: the replacement didn't start beside the old read");
    if (ending === "answer") pending[0].resolve("shown");
    else pending[0].reject(new Error("down"));
    await settle();
    assert.deepStrictEqual(landed, [], `a forgotten read's ${ending} landed`);
    assert.equal(reads.state("weekly"), "reading",
      `a forgotten read's ${ending} settled its replacement`);
    pending[1].resolve("hidden");
    await settle();
    assert.deepStrictEqual(landed, [["weekly", "hidden"]]);
    assert.equal(reads.state("weekly"), "done");
  }
});

test("`#3469 system-messages-page`: an unpack queue behind a full cap moves when the old reads free the room, whichever way they were left behind", async () => {
  // The real shape, not the idle one that already worked. The
  // `finally` decremented the running count but skipped the pump
  // wherever the ending read didn't stand, while `forget`
  // deliberately doesn't reset the count, because those reads are
  // still on the wire. Three old reads therefore freed the room
  // without pumping, and `queue` returned early for the same id on
  // every later render, so the tail stayed queued for good. Both
  // ways a read stops standing are staged — the generation moving
  // and its capture going — with the cap checked at every step,
  // since pumping with a reset count would put five reads out at
  // once and look like a fix here.
  const { createUnpackReads } = CHANNELS;
  const settle = () => new Promise((resolve) => setImmediate(resolve));
  const make = (captureCredential) => {
    const pending = [];
    const ended = [];
    const reads = createUnpackReads({
      fetch: (id) => new Promise((resolve, reject) => pending.push({ id, resolve, reject })),
      land: () => true,
      ended: (id) => ended.push(id),
      guard: (run) => { run(); },
      ...(captureCredential ? { captureCredential } : {}),
    });
    return { pending, ended, reads, fetches: () => pending.map((one) => one.id) };
  };

  for (const shape of ["forget", "credential"]) {
    let token = "old";
    const { pending, ended, reads, fetches } = make(
      shape === "credential" ? () => { const held = token; return () => token === held; } : null);
    for (const id of ["a", "b", "c"]) reads.queue(id);
    assert.deepStrictEqual(fetches(), ["a", "b", "c"], `${shape}: fixture: the cap isn't full`);
    if (shape === "forget") reads.forget();
    else token = "new";
    reads.queue("d");
    reads.queue("e");
    assert.deepStrictEqual(fetches(), ["a", "b", "c"],
      `${shape}: a thread queued behind three reads on the wire started anyway`);
    assert.deepStrictEqual([reads.state("d"), reads.state("e")], ["queued", "queued"]);
    // One old read ends: exactly one new one takes its place. The old
    // read draws nothing, which is the half that was already right.
    pending[0].resolve(true);
    await settle();
    assert.deepStrictEqual(fetches(), ["a", "b", "c", "d"],
      `${shape}: the queue didn't move when room freed, or it broke the cap moving`);
    assert.deepStrictEqual([reads.state("d"), reads.state("e"), ended], ["reading", "queued", []],
      `${shape}: an old read drew, or the tail didn't wait for its own room`);
    // A failure frees room exactly as an answer does.
    pending[1].reject(new Error("down"));
    await settle();
    assert.deepStrictEqual(fetches(), ["a", "b", "c", "d", "e"], `${shape}: the tail stayed queued`);
    assert.equal(reads.state("e"), "reading");
    // The new reads land and draw as ordinary ones, under the fresh
    // capture the pump took rather than the ending read's.
    pending[2].resolve(true);
    pending[3].resolve(true);
    pending[4].resolve(true);
    await settle();
    assert.deepStrictEqual([reads.state("d"), reads.state("e"), ended], ["done", "done", ["d", "e"]],
      `${shape}: a read started by the pump didn't settle as its own`);
  }

  // The belt beside the braces: queueing an id that already stands
  // pumps too, so a redraw unstrands a queue however it got stranded.
  // A capture that wouldn't stand is how one strands with room free.
  let standing = false;
  const { reads, fetches } = make(() => () => standing);
  reads.queue("a");
  assert.deepStrictEqual([fetches(), reads.state("a")], [[], "queued"],
    "fixture: a read started under a capture that doesn't stand");
  standing = true;
  reads.queue("a");
  assert.deepStrictEqual([fetches(), reads.state("a")], [["a"], "reading"],
    "a redraw queueing the same id again didn't pump");
});

test("`#624 voice-page-modularity`: a plain channel's rows are one stretch until a newest read leaves older rows scattered below it", () => {
  const reach = CHANNELS.createPlainReach();
  assert.equal(reach.gapFrom(), null);
  reach.noteNewest(false, 3, 3, 50, "2026-11-02T10:00:00Z");
  assert.equal(reach.gapFrom(), Date.parse("2026-11-02T10:00:00Z"), "every row kept is older than the page: a gap");
  reach.noteNewest(false, 3, 3, 50, "2026-11-02T09:00:00Z");
  assert.equal(reach.gapFrom(), Date.parse("2026-11-02T10:00:00Z"), "once a gap, always one, at the newest such edge");
  reach.noteNewest(false, 2, 3, 50, "2026-11-02T11:00:00Z");
  assert.equal(reach.gapFrom(), Date.parse("2026-11-02T10:00:00Z"), "a page that reached some of the rows leaves the gap as it was");
  reach.noteNewest(true, 0, 3, 50, "2026-11-02T11:00:00Z");
  assert.equal(reach.gapFrom(), null, "a fresh list is one stretch");
  assert.equal(reach.saved(), true);
  reach.restore(42);
  assert.equal(reach.gapFrom(), 42);
  reach.restore("garbage");
  assert.equal(reach.gapFrom(), null);
  reach.noteNewest(false, 3, 3, 0, "2026-11-02T10:00:00Z");
  assert.equal(reach.gapFrom(), null, "an empty page says nothing of a gap");
});

test("`#624 voice-page-modularity`: the selected service's facts come from its provider, else the deployment, else nothing", () => {
  const facts = CHANNELS.createProviderFacts();
  assert.deepStrictEqual([facts.threading(), facts.upstreamReadMark(), facts.liveDelivery(), facts.livePollSeconds()], [false, false, "off", 0]);
  facts.fromConfig({ live_poll_seconds: 45, upstream_read_mark_supported: true });
  assert.deepStrictEqual([facts.liveDelivery(), facts.livePollSeconds(), facts.upstreamReadMark()], ["poll", 45, true], "a server that polls and says no delivery delivers by poll");
  facts.fromConfig({ live_delivery: "push", live_poll_seconds: 0 });
  assert.equal(facts.liveDelivery(), "push");
  facts.fromConfig({ live_delivery: "carrier pigeon" });
  assert.equal(facts.liveDelivery(), "off", "an unknown delivery with no poll is off");
  const deployment = { threading: true, upstreamReadMark: false, upstreamClear: false, idempotentPosts: false, repliesInThread: false, liveDelivery: "poll", livePollSeconds: 30 };
  facts.fromProvider(null, deployment);
  assert.deepStrictEqual([facts.threading(), facts.liveDelivery(), facts.livePollSeconds()], [true, "poll", 30], "no provider described: the deployment speaks");
  facts.fromProvider({ threading_supported: false, live_delivery: "push", live_poll_seconds: "12", upstream_read_mark_supported: true }, deployment);
  assert.deepStrictEqual([facts.threading(), facts.upstreamReadMark(), facts.liveDelivery(), facts.livePollSeconds()], [false, true, "push", 12]);
  facts.fromProvider({ live_delivery: "smoke" }, deployment);
  assert.equal(facts.liveDelivery(), "poll", "a provider's unknown delivery falls back to the deployment's");
  facts.setThreading(true);
  assert.equal(facts.threading(), true);
});

test("thread presence: what the last page said, yes while a thread is open, nothing after a channel change", () => {
  const presence = CHANNELS.createThreadPresence();
  assert.equal(presence.any(), false, "nothing is known before a page");
  presence.note(true, false);
  assert.equal(presence.any(), true);
  presence.note("yes", false);
  assert.equal(presence.any(), false, "only a literal true says the channel has threads");
  presence.note(undefined, true);
  assert.equal(presence.any(), true, "a page read in an open thread proves one");
  presence.forget();
  assert.equal(presence.any(), false);
});

test("`#624 voice-page-modularity`: a step back's pure questions and the unpacked held rows, from the module alone", () => {
  const { createOlderPager, emptyCanon, unpackHeldMessages, unpackMessages, unpackReadSignature } = CHANNELS;
  const pager = createOlderPager();
  assert.equal(pager.normaliseHasMore(true), true);
  assert.equal(pager.normaliseHasMore(1), undefined);
  assert.equal(pager.loadedIsWhole(undefined), undefined);
  assert.equal(pager.loadedIsWhole(false), true);
  assert.equal(pager.snowflakeOlder("9", "10"), true);
  assert.equal(pager.snowflakeOlder("10", "9"), false);
  const canon = emptyCanon("c");
  const root = { id: "1", timestamp: "2026-01-01T00:00:00Z", thread: { id: "t", is_root: true } };
  const reply = { id: "2", timestamp: "2026-01-01T00:01:00Z", thread: { id: "t", is_root: false } };
  canon.messages = [root, reply];
  const choice = { id: "t", root };
  assert.deepStrictEqual(unpackHeldMessages(canon, choice, false), []);
  assert.deepStrictEqual(unpackHeldMessages(canon, choice, true).map((m) => m.id), ["1", "2"]);
  const filter = { empty: () => false, hiding: () => false, keeps: () => () => true, toDo: () => true };
  assert.deepStrictEqual(unpackMessages(choice, [root, reply], false, filter).map((m) => m.id), ["2"]);
  assert.equal(unpackReadSignature([root], new Set(), filter), "-1-");
});

test("`#624 voice-page-modularity`: the saved rows' envelope is scoped to its token and trimmed, from the module alone", () => {
  const { createMessageCache, MESSAGE_CACHE_KEY } = CHANNELS;
  const store = new Map();
  const storage = { getItem: (k) => store.get(k) ?? null, setItem: (k, v) => store.set(k, v), removeItem: (k) => store.delete(k) };
  const cache = createMessageCache({ storage, token: () => "tok-a", channels: () => [], stillToDo: () => true });
  assert.equal(cache.readMessageCache().identity.length > 0, true);
  const envelope = cache.readMessageCache();
  cache.writeMessageCache(envelope, "c");
  const stored = JSON.parse(store.get(MESSAGE_CACHE_KEY));
  assert.equal(stored.identity, envelope.identity, "the envelope was not stored under its token's fingerprint");
  const other = createMessageCache({ storage, token: () => "tok-b", channels: () => [], stillToDo: () => true });
  assert.notEqual(other.readMessageCache().identity, envelope.identity, "another token kept this token's identity");
  cache.dropMessageCache();
  assert.equal(store.has(MESSAGE_CACHE_KEY), false, "dropping the cache left the envelope on the device");
});

test("`#2812 vibe-talk-thread-card-bound-agent`: a cached summary saved before the binding field is brought forward, not dropped", () => {
  const { createMessageCache } = CHANNELS;
  const store = new Map();
  const storage = { getItem: (k) => store.get(k) ?? null, setItem: (k, v) => store.set(k, v), removeItem: (k) => store.delete(k) };
  const cache = createMessageCache({ storage, token: () => "tok-a", channels: () => [], stillToDo: () => true });
  const summary = { id: "t1", root: null, title: "Thread", reply_count: 1, reply_count_exact: true,
    updated_at: "2026-10-01T00:00:00Z" };
  const envelope = cache.readMessageCache();
  envelope.scopes.c = { mode: "timeline", usedAt: 1, messages: [], threads: [summary], dismissed: [],
    views: {}, hasThreads: true, scope: null };
  assert.equal(cache.writeMessageCache(envelope, "c"), true);
  // The stored summary has no binding key (a pre-deploy save); reading brings it forward.
  const reread = createMessageCache({ storage, token: () => "tok-a", channels: () => [], stillToDo: () => true });
  const kept = reread.readMessageCache().scopes.c;
  assert.ok(kept, "the pre-deploy cache entry was dropped");
  assert.equal(kept.threads[0].binding, null);
  // A malformed binding still drops the entry, as any damaged row does.
  kept.threads[0].binding = { agent: 7, state: "pinned", source: "root" };
  reread.writeMessageCache({ ...reread.readMessageCache(), scopes: { c: kept } }, "c");
  const dropped = createMessageCache({ storage, token: () => "tok-a", channels: () => [], stillToDo: () => true });
  assert.equal(dropped.readMessageCache().scopes.c, undefined);
});

test("channelPostsOnce: each channel answers by its own provider, else the deployment's", () => {
  const { channelPostsOnce } = CHANNELS;
  const deployment = (idempotentPosts) => ({ threading: true, upstreamReadMark: false, upstreamClear: false,
    idempotentPosts, repliesInThread: false, liveDelivery: "poll", livePollSeconds: 30 });
  const providers = new Map([["slack", { idempotent_posts_supported: true }], ["chat", { idempotent_posts_supported: false }]]);
  const ofChannel = (channel) => providers.get(channel);
  assert.equal(channelPostsOnce("slack", ofChannel, providers.size, deployment(false)), true,
    "a described provider that posts once was not believed");
  assert.equal(channelPostsOnce("chat", ofChannel, providers.size, deployment(true)), false,
    "a described provider without the guarantee borrowed the deployment's");
  assert.equal(channelPostsOnce("other", ofChannel, providers.size, deployment(true)), false,
    "a channel with no provider described was given another provider's guarantee");
  assert.equal(channelPostsOnce("slack", ofChannel, 0, deployment(true)), true,
    "no providers described: the deployment did not speak");
  assert.equal(channelPostsOnce("slack", ofChannel, 0, deployment(false)), false);
});

test("`#1846 vibe-talk-windowed-rendering` step 1: live and delta updates touch only their ids; the rest keep object, place and version", () => {
  const { emptyCanon, foldLiveIn, createCopyOrder, createRemovals, foldDeltaIn,
    clockOf, versionOf, changedIdsSince, upsertMessage, filterCachedMessages, cacheDataBytes } = CHANNELS;
  const at = (s) => `2026-10-01T00:00:${String(s).padStart(2, "0")}Z`;
  const m = (id, s, content) => ({ id, timestamp: at(s), content: content || `m${id}`, author: "a" });
  const canon = emptyCanon("c");
  for (let i = 1; i <= 50; i += 1) upsertMessage(canon, m(String(i), i % 60));
  assert.equal(canon.messages.length, 50);
  const before = clockOf(canon);
  const untouched = canon.messages.find((x) => String(x.id) === "10");
  // A word-for-word copy advances nothing and keeps the object (budget B1's data half).
  const again = upsertMessage(canon, m("10", 10));
  assert.equal(again, untouched, "a no-change copy replaced the store's object");
  assert.equal(clockOf(canon), before, "a no-change copy advanced the clock");
  assert.deepEqual(changedIdsSince(canon, before), []);
  // One edit touches exactly one id.
  upsertMessage(canon, m("10", 10, "edited"));
  assert.deepEqual(changedIdsSince(canon, before), ["10"]);
  assert.ok(versionOf(canon, "10") > versionOf(canon, "11"));
  // A live arrival inserts one, in order, leaving neighbours identical.
  const ledger = createCopyOrder();
  const deps = { ledger, orderNow: () => 1, nextArrival: () => 1 };
  const neighbour = canon.messages.find((x) => String(x.id) === "20");
  foldLiveIn(canon, m("99", 30), true, false, null, deps);
  assert.equal(canon.messages.filter((x) => String(x.id) === "99").length, 1);
  assert.equal(canon.messages.find((x) => String(x.id) === "20"), neighbour, "a live arrival rebuilt a neighbour");
  assert.ok(changedIdsSince(canon, before).includes("99"));
  // Filtering runs over the cache data, not the DOM: 50 held, one hit, nothing mounted here at all.
  assert.deepEqual(filterCachedMessages(canon, "edited").map((x) => String(x.id)), ["10"]);
  assert.deepEqual(filterCachedMessages(canon, "  "), []);
  assert.ok(cacheDataBytes(canon) > 0);
});

test("`#1846` step 1: a no-change page merge keeps the array; one changed row bumps one version (5000-row cache)", () => {
  const { emptyCanon, mergeIntoCanon, clockOf, changedIdsSince } = CHANNELS;
  const canon = emptyCanon("big");
  const rows = [];
  for (let i = 0; i < 5000; i += 1) {
    rows.push({ id: String(i), timestamp: new Date(1700000000000 + i * 1000).toISOString(), content: `row ${i}`, author: "a" });
  }
  mergeIntoCanon(canon, "messages", rows.slice(0, 50), false, true, () => true, rows.slice(0, 50));
  canon.messages = rows;
  const { reindexCanon } = CHANNELS;
  reindexCanon(canon);
  const arrayBefore = canon.messages;
  const clockBefore = clockOf(canon);
  mergeIntoCanon(canon, "messages", rows.slice(100, 150).map((r) => ({ ...r })), true, true, () => true, rows.slice(100, 150));
  assert.equal(canon.messages, arrayBefore, "a no-change merge replaced the store's array");
  assert.equal(clockOf(canon), clockBefore, "a no-change merge advanced versions");
  const changed = rows.slice(100, 150).map((r) => ({ ...r }));
  changed[0] = { ...changed[0], content: "changed" };
  mergeIntoCanon(canon, "messages", changed, true, true, () => true, changed);
  assert.deepEqual(changedIdsSince(canon, clockBefore), [String(changed[0].id)], "one edit bumped more than its row");
  // Local filtering over the deep desktop cache finds by data alone.
  assert.deepEqual(CHANNELS.filterCachedMessages(canon, "changed").map((x) => String(x.id)), [String(changed[0].id)]);
});

test("`#1846` step 2: heights are measured per bucket, estimated by class median, and spacers sum estimates", () => {
  const { emptyCanon, noteMeasured, heightFor, rangeHeight, correctionFor, rowClassOf, DEFAULT_ROW_PX } = CHANNELS;
  const canon = emptyCanon("h");
  const m = (id, content) => ({ id, timestamp: "2026-10-01T00:00:01Z", content, author: "a" });
  // Nothing measured: the default.
  assert.equal(heightFor(canon, m("1", "hi"), "phone", false), DEFAULT_ROW_PX);
  noteMeasured(canon, "1", 100, "phone", "plain");
  noteMeasured(canon, "2", 120, "phone", "plain");
  // Measured wins for its own row; the class median (120, upper median) estimates others.
  assert.equal(heightFor(canon, m("1", "hi"), "phone", false), 100);
  assert.equal(heightFor(canon, m("9", "hi"), "phone", false), 120);
  // Another bucket knows nothing yet.
  assert.equal(heightFor(canon, m("9", "hi"), "desk", false), DEFAULT_ROW_PX);
  // Spacer math and the correction the anchor will apply.
  const rows = [m("1", "hi"), m("2", "hi"), m("3", "hi")];
  assert.equal(rangeHeight(canon, rows, 0, 3, "phone", () => false), 100 + 120 + 120);
  assert.equal(correctionFor(120, 90), -30);
  assert.equal(rowClassOf({ ...m("1", "x"), thread: { is_root: true } }, false), "root");
  assert.equal(rowClassOf(m("1", "x"), true), "collapsed");
});

test("`#2385 vibe-talk-thread-open-layout-first`: the boxes for a thread's replies on their way, from the module alone", () => {
  const { PENDING_REPLY_BOXES_MAX, PENDING_REPLY_PX_DEFAULT, pendingRepliesLine, pendingReplyPx, planPendingReplies } = CHANNELS;
  // One line for the set, in the reader's words, singular for one.
  assert.equal(pendingRepliesLine(8), "8 more replies loading");
  assert.equal(pendingRepliesLine(1), "1 more reply loading");
  // A box is priced from the thread's replies on screen: their median, so one long reply does not
  // size every box; the default with none to measure, and nothing unmeasurable counts.
  assert.equal(pendingReplyPx([]), PENDING_REPLY_PX_DEFAULT);
  assert.equal(pendingReplyPx([66, 70, 400]), 70);
  assert.equal(pendingReplyPx([0, NaN, -5, 65.9]), 66);
  // Boxes only while a read that brings the replies is on its way, never with the switch off,
  // never for nothing missing; at most the bodies read's page of them.
  assert.deepStrictEqual(planPendingReplies(8, true, true, [66]), { count: 8, px: 66, line: "8 more replies loading" });
  assert.equal(planPendingReplies(8, false, true, [66]), null, "boxes with no read on its way say loading of nothing");
  assert.equal(planPendingReplies(8, true, false, [66]), null, "the kill switch drew boxes");
  assert.equal(planPendingReplies(0, true, true, [66]), null);
  assert.equal(planPendingReplies(Number.NaN, true, true, [66]), null);
  assert.equal(planPendingReplies(500, true, true, []).count, PENDING_REPLY_BOXES_MAX);
});

test("`#2385` S-t1: each box priced from its own reply's layout entry, from the module alone", () => {
  const { LAYOUT_FOLDED_LINES, PENDING_REPLY_BOXES_MAX, PENDING_REPLY_PX_DEFAULT, layoutReplyPx, planLayoutReplies } = CHANNELS;
  const entry = (id, length, lines = 1, flags = {}) => ({ id, length_utf16: length, lines, flags: { attachments: false, long: false, ...flags } });
  // Up to three lines (forty characters a line, or its own breaks) is the base; each line past that a
  // step of the base, as the height estimator prices an unmeasured row (heights.ts `heightFor`).
  assert.equal(layoutReplyPx(entry("a", 12), 80), 80);
  assert.equal(layoutReplyPx(entry("a", 120), 80), 80);
  assert.equal(layoutReplyPx(entry("a", 200), 80), Math.round(80 * (1 + 2 * 0.18)));
  assert.equal(layoutReplyPx(entry("a", 10, 7), 80), Math.round(80 * (1 + 4 * 0.18)), "line breaks count as lines");
  // A long body is drawn folded, so priced as the folded row, however long.
  const folded = Math.round(80 * (1 + (LAYOUT_FOLDED_LINES - 3) * 0.18));
  assert.equal(layoutReplyPx(entry("a", 4000, 1, { long: true }), 80), folded);
  assert.equal(layoutReplyPx(entry("b", 290, 1, { long: true }), 80), folded);
  // A file is a line of the body already: the flag adds nothing of its own.
  assert.equal(layoutReplyPx(entry("a", 60, 3, { attachments: true }), 80), 80);
  // No base to price from: the default box.
  assert.equal(layoutReplyPx(entry("a", 12), Number.NaN), PENDING_REPLY_PX_DEFAULT);

  // The boxes are the replies listed after the last one the page holds, each its own height, in order.
  const held = new Set(["r1", "r2"]);
  const has = (id) => held.has(id);
  const entries = [entry("r1", 10), entry("r2", 10), entry("r3", 12), entry("r4", 200), entry("r5", 900, 1, { long: true })];
  const plan = planLayoutReplies(entries, has, 3, 80);
  assert.deepStrictEqual(plan, { count: 3, px: 80, line: "3 more replies loading",
    heights: [80, Math.round(80 * 1.36), folded] });
  // A reply listed above the last one held lands above the rows: no box stands for it below.
  const gap = planLayoutReplies([entry("r1", 10), entry("x", 10), entry("r2", 10), entry("r3", 12)], has, 2, 80);
  assert.deepStrictEqual(gap && gap.heights, [80]);
  // More missing than the copy lists: the rest stand after them at the base.
  assert.deepStrictEqual(planLayoutReplies(entries, has, 5, 80).heights, [80, Math.round(80 * 1.36), folded, 80, 80]);
  // Nothing listed past the rows held: the count's boxes stand as they are.
  assert.equal(planLayoutReplies([entry("r1", 10), entry("r2", 10)], has, 4, 80), null);
  assert.equal(planLayoutReplies([], has, 4, 80), null);
  // At most a page of boxes, the newest kept.
  const many = Array.from({ length: 70 }, (_, k) => entry(`n${k}`, k === 69 ? 900 : 10, 1, { long: k === 69 }));
  const capped = planLayoutReplies(many, () => false, 70, 80);
  assert.equal(capped.count, PENDING_REPLY_BOXES_MAX);
  assert.equal(capped.heights[capped.heights.length - 1], folded, "the newest reply's box is kept");
});

test("`#3206`: an edit frame merges onto the held copy, a tail edit is judged by version, and a delta sent before an edit does not regress it", () => {
  const { emptyCanon, foldDeltaIn, createCopyOrder, createRemovals, mergedEditCopy, tailEditNewer } = CHANNELS;
  const at = (s) => `2026-10-01T00:00:${String(s).padStart(2, "0")}Z`;
  const held = { id: "1", timestamp: at(1), content: "old", content_html: "<p>old</p>", labels: ["kept"],
    thread: { id: "t", is_root: true, reply_count: 3 }, reactions: [{ emoji: "x", count: 1 }], observed_ms: 1000 };
  const edit = { id: "1", timestamp: at(1), content: "new", edited_timestamp: at(5), observed_ms: 2000,
    thread: { id: "t", is_root: true, reply_count: 0 } };
  const merged = mergedEditCopy(held, edit);
  assert.deepStrictEqual([merged.content, merged.content_html, merged.labels, merged.thread.reply_count, merged.reactions.length],
    ["new", undefined, ["kept"], 3, 1], "the frame replaced what only a read knows, or kept the old rendered body");
  assert.equal(tailEditNewer(held, edit), true);
  assert.equal(tailEditNewer(merged, { ...edit, content: "older", observed_ms: 1500, edited_timestamp: at(4) }), false);
  assert.equal(tailEditNewer(held, { ...edit, observed_ms: undefined }), false, "an unversioned tail edit was believed");
  // The delta was sent (observed 1500) before the edit was observed (2000):
  // its stale copy must not take the edited words back.
  const canon = emptyCanon("c");
  canon.messages = [merged];
  canon.views.set("main", { floor: null, more: false, notice: "", top: null, dense: null, at: 0, live: false, cursor: null, newest: "cur" });
  const deps = { ledger: createCopyOrder(), removals: createRemovals(), numberOf: () => 7, readsSent: () => 6,
    forgetArchived: () => {}, foldReadState: () => false, noteReplyGaps: () => {}, markUnchanged: () => {}, staleAsOf: () => null };
  assert.equal(foldDeltaIn(canon, { messages: [{ ...held, observed_ms: 1000 }], observed_ms: 1500,
    delta: { deleted: [], removed_threads: [], complete: true }, next_after: "next" }, "cur", "main", "main", deps), true);
  assert.equal(canon.messages[0].content, "new", "a delta sent before the edit regressed it");
});

test("`#3208 vt-channel-alpha`: channels alphabetical by shown name, stable on ties", async () => {
  const { channelsAlphabetical } = await moduleForTests("src/foundation/index.ts");
  const rows = [
    { id: "9", name: "Zulu" }, { id: "2", name: "builds10" }, { id: "1", name: "Builds2" },
    { id: "3", name: "alpha" }, { id: "5", name: "Alpha" }, { id: "4", name: "alpha" },
    { id: "6", name: "@owner" }, { id: "7", name: "éclair" },
  ];
  const sorted = channelsAlphabetical(rows, (r) => r.name);
  // The rule, not the locale's punctuation place: alpha ties by name then id,
  // numbers numeric, accents with their letter, and the input untouched.
  assert.deepStrictEqual(sorted.filter((r) => r.name.toLowerCase() === "alpha").map((r) => r.id), ["5", "3", "4"]);
  assert.ok(sorted.findIndex((r) => r.id === "1") < sorted.findIndex((r) => r.id === "2"), "builds10 before Builds2");
  assert.ok(sorted.findIndex((r) => r.id === "7") < sorted.findIndex((r) => r.id === "9"), "éclair not with e");
  assert.equal(rows[0].id, "9", "the server's order was mutated");
});

test("`#3418 hide-channel`: picker-hidden ids parse, bound and persist as one synced value", () => {
  const { PICKER_HIDDEN_KEY, PICKER_HIDDEN_KEPT, createPickerHidden, parsePickerHidden } = CHANNELS;
  // Unreadable is nothing hidden, never a guess; entries that aren't ids go, and the
  // picker's own submenu entries can never be hidden.
  assert.deepStrictEqual(parsePickerHidden(null), []);
  assert.deepStrictEqual(parsePickerHidden("not json"), []);
  assert.deepStrictEqual(parsePickerHidden('{"a":1}'), []);
  assert.deepStrictEqual(parsePickerHidden('["a", 2, "", " two words ", "*hidden", "*channels", "b", "a"]'),
    ["two words", "b", "a"], "an id a service really gives was refused for its shape");
  assert.equal(parsePickerHidden(JSON.stringify(Array.from({ length: PICKER_HIDDEN_KEPT + 9 }, (_, n) => `c${n}`))).length,
    PICKER_HIDDEN_KEPT);

  const kept = new Map();
  const storage = {
    getItem: (key) => kept.get(key) ?? null,
    setItem: (key, value) => kept.set(key, value),
    removeItem: (key) => kept.delete(key),
  };
  const hidden = createPickerHidden(storage);
  hidden.set("a", true);
  hidden.set("b", true);
  assert.equal(kept.get(PICKER_HIDDEN_KEY), '["a","b"]');
  assert.deepStrictEqual([...hidden.ids()], ["a", "b"]);
  assert.equal(hidden.hidden("a"), true);
  // Every read is the kept value, so a synced value from another device just stands.
  kept.set(PICKER_HIDDEN_KEY, '["c"]');
  assert.deepStrictEqual([...hidden.ids()], ["c"], "a synced hide needed a reload step");
  // A choice that didn't change writes nothing, so a redraw pushes no setting.
  kept.delete(PICKER_HIDDEN_KEY);
  hidden.set("c", false);
  assert.equal(kept.has(PICKER_HIDDEN_KEY), false);
  // Nothing hidden is no value at all: the default, carried as a forget.
  hidden.set("a", true);
  hidden.set("a", false);
  assert.equal(kept.has(PICKER_HIDDEN_KEY), false, "an empty list was kept instead of the default");
  // Storage refused: the session still knows.
  const refused = createPickerHidden({ getItem: () => { throw new Error("no"); }, setItem: () => { throw new Error("no"); }, removeItem: () => {} });
  refused.set("x", true);
  assert.equal(refused.hidden("x"), true);
  // A full quota: reads work, writes throw, and Hide doesn't appear to do nothing.
  const full = createPickerHidden({ getItem: () => null, setItem: () => { throw new Error("quota"); }, removeItem: () => {} });
  full.set("y", true);
  assert.equal(full.hidden("y"), true);
});

test("`#3510 discord-short-links`: a moved stamp asks again for every address and citation it could place", () => {
  const { linkSensitive } = CHANNELS;
  const sensitive = (content, content_html) => linkSensitive({ id: "1", content, content_html });
  // The hosts stand apart from the citation words, so each one has to answer
  // for itself here rather than riding the others.
  for (const words of [
    "https://discord.com/channels/1/2/3",
    "https://discordapp.com/channels/1/2/3",
    "https://example.slack.com/archives/C1/p1",
    "slack://channel?team=T1&id=C1",
    "https://chat.google.com/room/AAA",
    "https://mail.google.com/mail/u/0/#chat/space/AAA",
    ":thread:42",
    "🧵 42",
    "✉️942",
    "message 942",
  ]) assert.equal(sensitive(words), true, words);
  assert.equal(sensitive("ordinary words", '<a data-msg="1">x</a>'), true);
  assert.equal(sensitive("ordinary words", '<span class="shortref-unknown">x</span>'), true);
  assert.equal(sensitive("the build is green and the queue is draining"), false);
  assert.equal(sensitive("https://example.com/channels/1/2/3"), false);
});

test("`#3469 system-messages-page`: the stamp answers from whichever copy a surface holds, and an unknown kind is still infrastructure", () => {
  const { isSystemMessage, isSystemThread, systemKind } = CHANNELS;
  const stamp = { kind: "glossary_definitions", source: "title" };
  // The message carries its own precisely so an unanswered weekly root, which has no
  // thread record yet, isn't invisible; a synthetic copy that kept only its record answers too.
  assert.equal(isSystemMessage({ id: "1", system: stamp }), true);
  assert.equal(isSystemMessage({ id: "1", thread: { id: "t", system: stamp } }), true);
  assert.equal(isSystemMessage({ id: "1", content: "vibe-talk glossary definitions, week of 2026-12-21" }),
    false, "text decided the class");
  assert.deepStrictEqual([null, undefined, "t", { thread: null }].map(isSystemMessage),
    [false, false, false, false]);
  // A card may hold its stamp in its summary, its named record or its root, and its summary
  // may be words rather than a record.
  assert.equal(isSystemThread({ system: stamp }), true);
  assert.equal(isSystemThread({ summary: { system: stamp } }), true);
  assert.equal(isSystemThread({ named: { system: stamp } }), true);
  assert.equal(isSystemThread({ summary: "words about it", root: { system: stamp } }), true);
  assert.equal(isSystemThread({ summary: "words", root: { id: "1" } }), false);
  // Any stamp at all: a kind this page has never heard of is still infrastructure, and the
  // kind is only ever a tooltip, so nothing decides anything by matching one.
  assert.equal(isSystemMessage({ system: { kind: "something_new", source: "x" } }), true);
  assert.equal(systemKind({ system: { kind: "something_new", source: "x" } }), "something_new");
  assert.equal(systemKind({ summary: { system: stamp } }), "glossary_definitions");
  assert.equal(systemKind({ summary: "words", root: { thread: { system: stamp } } }),
    "glossary_definitions");
  assert.equal(systemKind({ system: {} }), "system", "a stamp with no kind still has a word");
  assert.equal(systemKind({ id: "1" }), null);
});

test("`#3469 system-messages-page`: leaving system traffic out takes the whole thread, and a store with none keeps its own lists", () => {
  const { withoutSystem, systemThreadIds } = CHANNELS;
  const stamp = { kind: "glossary_definitions", source: "title" };
  const root = { id: "s1", system: stamp, thread: { id: "st", is_root: true, system: stamp } };
  // A reply whose own copy lost its stamp is infrastructure by where it stands.
  const reply = { id: "s2", thread: { id: "st", is_root: false } };
  const real = { id: "p1" };
  const realRoot = { id: "p2", thread: { id: "pt", is_root: true } };
  const summaries = [{ id: "st", system: stamp }, { id: "pt", root: realRoot }];
  assert.deepStrictEqual([...systemThreadIds([root, reply, real], summaries)], ["st"]);
  const clean = withoutSystem([root, reply, real, realRoot], summaries);
  assert.deepStrictEqual(clean.messages.map((m) => m.id), ["p1", "p2"]);
  assert.deepStrictEqual(clean.threads.map((t) => t.id), ["pt"]);
  assert.deepStrictEqual([...clean.dropped], ["st"]);
  // A summary alone classes its thread, which is a rootless card's only copy.
  assert.deepStrictEqual(withoutSystem([reply, real], [{ id: "st", system: stamp }])
    .messages.map((m) => m.id), ["p1"]);
  // A threadless envelope goes although no thread was dropped with it.
  assert.deepStrictEqual(withoutSystem([{ id: "s0", system: stamp }, real], []).messages
    .map((m) => m.id), ["p1"]);
  // Nothing to leave out: the caller's own lists, since a copy per fold would churn every
  // identity the rows are kept by.
  const messages = [real, realRoot];
  const kept = withoutSystem(messages, summaries.slice(1));
  assert.equal(kept.messages, messages);
});

test("`#3469 system-messages-page`: a purge takes the rows and everything kept beside them, and the device cache never holds either", () => {
  const { emptyCanon, purgeSystem, savedTimelineOf, restoreCanon } = CHANNELS;
  const stamp = { kind: "glossary_definitions", source: "title" };
  const at = (s) => `2026-10-01T00:00:${String(s).padStart(2, "0")}Z`;
  const canon = emptyCanon("c");
  canon.messages = [
    { id: "s1", timestamp: at(1), content: "", system: stamp,
      thread: { id: "st", is_root: true, system: stamp } },
    { id: "s2", timestamp: at(2), content: "", thread: { id: "st", is_root: false } },
    { id: "p1", timestamp: at(3), content: "", thread: { id: "pt", is_root: true } },
  ];
  canon.threads = [{ id: "st", system: stamp }, { id: "pt" }];
  canon.views.set("thread:st", { floor: null, more: false, at: 1, notice: "", live: true, cursor: null });
  canon.views.set("flat", { floor: 1, more: true, at: 1, notice: "", live: true, cursor: "x" });
  canon.replyGaps.set("st", 2);
  canon.replyGaps.set("pt", 1);
  canon.passedOver.add("st");
  canon.settledByDone.set("st", 1);
  canon.unreadSeeds.set("st", { count: 2, held: 0, exact: true });
  canon.dismissed.add("s1");
  canon.dismissed.add("p1");
  canon.unplaced.add("s2");
  canon.removed.set("s2", 4);
  canon.scope = "st";

  // The save first, while the thread stands in the store: that's the case that matters,
  // since a cache written only after a purge wouldn't prove the cache never held it.
  const saved = savedTimelineOf(canon, 1, null);
  assert.deepStrictEqual(saved.messages.map((m) => m.id), ["p1"]);
  assert.deepStrictEqual(saved.threads.map((t) => t.id), ["pt"]);
  assert.deepStrictEqual(Object.keys(saved.views), ["flat"],
    "a cover alone would make the store claim it knows the thread");
  assert.deepStrictEqual([saved.replyGaps, saved.passedOver, saved.settledByDone, saved.dismissed,
    saved.unplaced, saved.removed, saved.scope],
    [{ pt: 1 }, [], {}, ["p1"], [], [], null],
    "system ids survived in the records trimming doesn't filter twice");
  // Both directions take it, so a copy an older or buggier page saved can't bring it back.
  const stale = emptyCanon("c");
  restoreCanon(stale, { ...saved, messages: canon.messages, threads: canon.threads,
    views: { ...saved.views, "thread:st": saved.views.flat } });
  assert.deepStrictEqual(stale.messages.map((m) => m.id), ["p1"],
    "a saved system row came back on a reload");
  assert.equal(stale.views.has("thread:st"), false);

  assert.deepStrictEqual([...purgeSystem(canon)], ["st"]);
  assert.deepStrictEqual(canon.messages.map((m) => m.id), ["p1"]);
  assert.deepStrictEqual(canon.threads.map((t) => t.id), ["pt"]);
  assert.deepStrictEqual([...canon.views.keys()], ["flat"],
    "the thread's own cover stayed, or an ordinary one went with it");
  // A reply gap or an unread seed with no card under it is a count waiting to be wrong
  // when the thread is shown again.
  assert.deepStrictEqual([canon.replyGaps.get("pt"), canon.replyGaps.has("st"),
    canon.passedOver.size, canon.settledByDone.size, canon.unreadSeeds.size,
    [...canon.dismissed], canon.unplaced.size, canon.removed.size, canon.scope],
    [1, false, 0, 0, 0, ["p1"], 0, 0, null]);
});

test("`#3469 system-messages-page`: a fold scrubs system traffic while it's hidden, and an absent answer means shown", () => {
  const { emptyCanon, foldDeltaIn, createCopyOrder, createRemovals } = CHANNELS;
  const stamp = { kind: "glossary_definitions", source: "title" };
  const at = (s) => `2026-10-01T00:00:${String(s).padStart(2, "0")}Z`;
  const envelope = { id: "s1", timestamp: at(2), content: "weekly", system: stamp,
    thread: { id: "st", is_root: true, system: stamp } };
  const build = (systemShown) => {
    const canon = emptyCanon("c");
    // Held already, as a live arrival could have left it: a fold heals the store too.
    canon.messages = [{ id: "p1", timestamp: at(1), content: "a" }, { ...envelope }];
    canon.views.set("main", { floor: null, more: false, notice: "", top: null, dense: null,
      at: 0, live: false, cursor: null, newest: "cur" });
    const payload = { messages: [{ ...envelope, content: "weekly, edited" },
      { id: "p2", timestamp: at(3), content: "b" }],
      threads: [{ id: "st", system: stamp }], thread: { id: "st", system: stamp },
      delta: { deleted: [], removed_threads: [], complete: true }, next_after: "next" };
    foldDeltaIn(canon, payload, "cur", "main", "main", {
      ledger: createCopyOrder(), removals: createRemovals(), numberOf: () => 7,
      readsSent: () => 6, forgetArchived: () => {}, foldReadState: () => false,
      noteReplyGaps: () => {}, markUnchanged: () => {}, staleAsOf: () => null,
      ...(systemShown === undefined ? {} : { systemShown: () => systemShown }),
    });
    return { canon, payload };
  };
  // The epoch is the real guard; this catches a page a longer read was already holding.
  const hidden = build(false);
  assert.deepStrictEqual(hidden.canon.messages.map((m) => m.id), ["p1", "p2"],
    "a late page folded infrastructure into a hidden store");
  assert.deepStrictEqual([hidden.payload.threads, hidden.payload.thread], [[], null]);
  // Shown, and absent — a double that doesn't know about the toggle keeps its old behaviour.
  for (const shown of [true, undefined]) {
    assert.ok(build(shown).canon.messages.some((m) => m.id === "s1"),
      `the scrub ran where it shouldn't (${shown})`);
  }
});

test("`#3469 system-messages-page`: the unread fold answers nothing for infrastructure, while the physical question stays physical", () => {
  const { emptyCanon, emptyTally, replyTallyOf, threadUnreadOf, unseenRepliesIn, channelLayoutFlags } = CHANNELS;
  const stamp = { kind: "glossary_definitions", source: "title" };
  const canon = emptyCanon("c");
  const root = { id: "s1", system: stamp,
    thread: { id: "st", is_root: true, reply_count: 5, reply_count_exact: true, system: stamp } };
  canon.messages = [root, { id: "s2", system: stamp, thread: { id: "st", is_root: false } }];
  const tally = replyTallyOf(canon, () => true);
  // One held reply counted unread by the injected rule and four the store hasn't brought:
  // absent counts mean "infer it" everywhere below the guard, so both halves have to go.
  assert.deepStrictEqual(threadUnreadOf(canon, "st", root, tally),
    { unread: 0, unseen: 0, serverExact: null });
  assert.equal(unseenRepliesIn(canon, "st", root, tally), 4,
    "the pending boxes lost their size, and entry lost whether it owes a read");
  // From a summary alone, and from a record built out of one.
  assert.deepStrictEqual(threadUnreadOf(canon, "st", null, emptyTally(),
    { id: "st", system: stamp, reply_count: 5, reply_count_exact: true }),
    { unread: 0, unseen: 0, serverExact: null });
  // The control: the same shape unstamped infers exactly what the guard withheld.
  const real = { id: "p1", thread: { id: "pt", is_root: true, reply_count: 5, reply_count_exact: true } };
  const other = emptyCanon("c");
  other.messages = [real, { id: "p2", thread: { id: "pt", is_root: false } }];
  assert.deepStrictEqual(threadUnreadOf(other, "pt", real, replyTallyOf(other, () => true)),
    { unread: 1, unseen: 4, serverExact: null });

  // Layout's bit 9: a shown placeholder carries its third state, and it isn't Done.
  assert.equal(channelLayoutFlags(512).system, true);
  assert.equal(channelLayoutFlags(512).done, false,
    "a system placeholder was decoded as read, which is the claim the bit exists to avoid");
  assert.equal(channelLayoutFlags(1).system, false);
});

test("`#3469` review: infrastructure is never arrival news, summaries in the Threads list included", () => {
  const { newsRows, newestNewsId, isSystemMessage } = CHANNELS;
  const stamp = { kind: "glossary_definitions", source: "title" };
  const at = (s) => `2026-10-01T00:00:${String(s).padStart(2, "0")}Z`;
  // Threads hands the arrival bookkeeping summaries cast as messages,
  // and a weekly reply moves its summary to the foot there exactly as
  // it moves a reply to the foot of All. The summary whose own stamp a
  // copy dropped is the case that decides the filter: it isn't a system
  // message by any reading, and it's still infrastructure by its root.
  const rootless = { id: "rt", updated_at: at(3),
    root: { id: "r1", timestamp: at(1), system: stamp,
      thread: { id: "rt", is_root: true, system: stamp } } };
  assert.equal(isSystemMessage(rootless), false,
    "this fixture no longer tells a message filter from a thread one");
  const rows = [
    { id: "p1", timestamp: at(1), content: "ordinary" },
    { id: "s1", timestamp: at(2), content: "weekly", system: stamp,
      thread: { id: "st", is_root: true, system: stamp } },
    rootless,
    { id: "pt", updated_at: at(4),
      root: { id: "p2", timestamp: at(4), thread: { id: "pt", is_root: true } } },
    { id: "s2", timestamp: at(5), content: "a definition",
      thread: { id: "st", is_root: false, system: stamp } },
    // Newest of all, because the reply above moved it there.
    { id: "st", updated_at: at(5), system: stamp,
      root: { id: "s1", timestamp: at(2), system: stamp } },
  ];
  assert.deepStrictEqual(newsRows(rows).map((row) => row.id), ["p1", "pt"],
    "infrastructure could still be news in one of the copies a surface holds");
  assert.equal(newestNewsId(rows), "pt",
    "a weekly reply moved the arrival baseline to its own summary");
  // The toggle itself invents nothing either way: showing the traffic
  // leaves the baseline where it stood, and a mixed read after that
  // counts only its ordinary half, however the rows interleave.
  const hidden = rows.filter((row) => ["p1", "pt"].includes(row.id));
  assert.equal(newestNewsId(hidden), newestNewsId(rows));
  assert.equal(newestNewsId([...rows, { id: "p3", timestamp: at(6) },
    { id: "st", updated_at: at(7), system: stamp }]), "p3");
  assert.deepStrictEqual(newsRows([rows[3], rootless]).map((row) => row.id), ["pt"]);

  // Card copies too, since the stamp may be the one the summary or the
  // named record still carries; an unknown kind is no exception.
  assert.deepStrictEqual(newsRows([
    { id: "a", summary: { id: "a", system: stamp } },
    { id: "b", named: { id: "b", system: { kind: "something_new", source: "x" } } },
    { id: "c", summary: "words about it", root: { id: "c1", system: stamp } },
    { id: 42, summary: "words", root: { id: "d1" } },
  ]).map((row) => row.id), [42]);
  // Nothing that can be news has no newest, and an id is said as a string.
  assert.equal(newestNewsId(rows.slice(1, 3)), null);
  assert.equal(newestNewsId([]), null);
  assert.deepStrictEqual(newsRows([]), []);
  assert.equal(newestNewsId([{ id: 42 }]), "42");
  // The rows themselves aren't touched: they're all drawn either way,
  // and a chip's count below the reading position follows them whole.
  assert.equal(rows.length, 6);
});

test("`#3469` review: saved thread presence is only what the kept rows can still support", () => {
  const { emptyCanon, savedTimelineOf, restoreCanon } = CHANNELS;
  const stamp = { kind: "glossary_definitions", source: "title" };
  const at = (s) => `2026-10-01T00:00:${String(s).padStart(2, "0")}Z`;
  const weekly = { id: "s1", timestamp: at(1), content: "weekly", system: stamp,
    thread: { id: "st", is_root: true, system: stamp } };
  const plain = { id: "p1", timestamp: at(2), content: "ordinary" };
  // Each case runs in both directions. A copy an older or buggier page
  // saved carries the same unsupported fact a fresh save would, and
  // trusting it on a reload is the same bug a day later.
  const presence = ({ messages = [], threads = [], hasThreads = true, scope = null }) => {
    const canon = emptyCanon("c");
    canon.messages = messages;
    canon.threads = threads;
    canon.hasThreads = hasThreads;
    canon.scope = scope;
    const saved = savedTimelineOf(canon, 1, null);
    const restored = emptyCanon("c");
    restoreCanon(restored, { mode: "timeline", usedAt: 1, messages, threads,
      views: {}, hasThreads, scope, dismissed: [], unplaced: [], removed: [],
      replyGaps: {}, passedOver: [], settledByDone: {} });
    return { saved, restored,
      said: [saved.hasThreads, restored.hasThreads] };
  };

  // The channel's only thread is the weekly one, and the rows beside
  // `hasThreads` no longer hold it at all. Presence goes back to
  // unknown, which both owners already say as false.
  const only = presence({ messages: [weekly, plain], threads: [{ id: "st", system: stamp }] });
  assert.deepStrictEqual(only.said, [false, false],
    "a channel claimed threads on the strength of traffic its cache never held");
  assert.deepStrictEqual([only.saved.messages.map((m) => m.id),
    only.restored.messages.map((m) => m.id)], [["p1"], ["p1"]]);
  // A summary alone can be the whole of the evidence that went.
  assert.deepStrictEqual(
    presence({ messages: [plain], threads: [{ id: "st", system: stamp }] }).said,
    [false, false]);

  // Ordinary evidence keeps the fact, in either copy the store may hold
  // it: a summary with no rows read yet, or a row naming its thread
  // where no summary stands.
  assert.deepStrictEqual(presence({ messages: [weekly, plain],
    threads: [{ id: "st", system: stamp }, { id: "pt", updated_at: at(3) }] }).said,
    [true, true], "an ordinary summary didn't support the presence beside it");
  assert.deepStrictEqual(presence({ messages: [weekly,
    { id: "p2", timestamp: at(3), content: "", thread: { id: "pt", is_root: true } }] }).said,
    [true, true], "a row naming an ordinary thread didn't support it either");

  // A scoped channel's one conversation isn't a thread it holds, so its
  // rows and summary don't rescue a fact the weekly thread set. The
  // scope itself goes where the scope was the traffic dropped.
  const scoped = presence({ scope: "one", messages: [weekly,
    { id: "p2", timestamp: at(3), content: "", thread: { id: "one", is_root: false } }],
    threads: [{ id: "st", system: stamp }, { id: "one" }] });
  assert.deepStrictEqual(scoped.said, [false, false],
    "the channel's own conversation passed for a thread inside it");
  assert.deepStrictEqual([scoped.saved.scope, scoped.restored.scope], ["one", "one"]);
  const scopeGone = presence({ scope: "st", messages: [weekly, plain],
    threads: [{ id: "st", system: stamp }] });
  assert.deepStrictEqual([scopeGone.said, scopeGone.saved.scope, scopeGone.restored.scope],
    [[false, false], null, null]);

  // Where the dropping took nothing, the fact stands whole. An ordinary
  // thread too far back to have been read is exactly what it remembers,
  // so neither a threadless page nor an empty store contradicts it.
  assert.deepStrictEqual(presence({ messages: [plain] }).said, [true, true],
    "a page with no threads in sight forgot the ones behind it");
  assert.deepStrictEqual(presence({}).said, [true, true]);
  assert.deepStrictEqual(presence({ scope: "one",
    messages: [{ id: "p2", timestamp: at(3), content: "",
      thread: { id: "one", is_root: false } }] }).said, [true, true],
    "nothing was dropped, yet the scoped channel's fact was rejudged");
  // And nothing here invents presence a read didn't claim.
  assert.deepStrictEqual(presence({ hasThreads: false,
    messages: [{ id: "p2", timestamp: at(3), content: "",
      thread: { id: "pt", is_root: true } }], threads: [{ id: "pt" }] }).said,
    [false, false]);
});
