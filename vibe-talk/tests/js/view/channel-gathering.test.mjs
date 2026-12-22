// Tests for web/src/view/channel/messagedetails.ts and startsread.ts on their own (`#624
// voice-page-modularity`): the details sheet's lines and bookmark, whether the reader's
// own messages start read, and what is still to do. The page over the same factories is
// in ../page/.

import { test } from "node:test";
import assert from "node:assert/strict";

import { moduleForTests } from "../../../web/build.mjs";

const CHANNEL = await moduleForTests("src/view/channel/index.ts");
const PRESENT_TIME = await moduleForTests("src/present/time/index.ts");
const ANNOTATIONS = await moduleForTests("src/core/annotations/index.ts");

function fakeElement(tag) {
  return {
    tag, className: "", textContent: "", children: [], listeners: {},
    setAttribute(name, value) { this[name] = value; },
    append(...kids) { this.children.push(...kids); },
    addEventListener(kind, fn) { this.listeners[kind] = fn; },
  };
}
globalThis.document = { createElement: (tag) => fakeElement(tag) };

const message = (extra = {}) => ({
  id: "m1", channel_id: "c1", author: "Ann", author_id: "a1", author_is_bot: false,
  content: "hi", timestamp: "2026-01-01T00:00:00Z", spoken_time: "midnight", reply_to: null, ...extra,
});

test("the details sheet names who and when, every id, and bookmarks above the row", () => {
  const calls = [];
  const details = CHANNEL.createMessageDetails({
    bookmarkAbove: () => false,
    toggleBookmarkAt: () => calls.push("toggleBookmark"),
    inThisColumn: (act) => act,
    // `#2279`: the long-press sheet's Label… opens the picker.
    openLabelPicker: (messages, _row, anchor) => calls.push(`labels ${messages.map((m) => m.id).join("+")} ${anchor.textContent}`),
  });
  const row = fakeElement("li");
  row.removeChild = (kid) => { row.children = row.children.filter((held) => held !== kid); };
  details.toggleMessageDetails(row, [message(), message({ id: "m2" })]);
  assert.equal(row.children.length, 1);
  const sheet = row.children[0];
  assert.equal(sheet.className, "msg-details");
  assert.deepEqual(sheet.children.map((kid) => kid.textContent), [
    "Ann",
    sheet.children[1].textContent,
    "id m1 + m2",
    "Bookmark above",
    "Label…",
  ]);
  sheet.children[4].listeners.click();
  assert.deepEqual(calls, ["labels m1+m2 Label…"], "Label… did not open the picker for the row's messages");
  calls.length = 0;
  assert.equal(sheet.children[1].textContent, PRESENT_TIME.fullLocalTime(message()), "the when line is the full local time");
  sheet.children[3].listeners.click();
  assert.deepEqual(calls, ["toggleBookmark"]);
  assert.equal(row.children.length, 0, "bookmarking closes the sheet");
  details.toggleMessageDetails(row, [message({ author_is_bot: true })]);
  assert.equal(row.children[0].children[0].textContent, "Ann (bot)");
  details.toggleMessageDetails(row, [message()]);
  assert.equal(row.children.length, 0, "a second toggle takes the sheet away");
});

function makeStarts() {
  const state = {
    on: true, choice: undefined, owner: false, self: false, agents: new Set(),
    threading: true, channel: "c1", held: null, hidden: new Set(),
  };
  const readLedger = ANNOTATIONS.createReadLedger();
  const canon = { channel: "c1", dismissed: new Set() };
  const done = { archived: new Set() };
  const starts = CHANNEL.createStartsRead({
    ownReadSwitch: { on: () => state.on },
    whoIsWho: () => ({
      choiceOf: () => state.choice,
      isOwnerId: () => state.owner,
      isSelfId: () => state.self,
      codingAgentsOf: () => ({ ids: state.agents }),
    }),
    messageChannel: (m) => m.channel_id,
    providerFacts: { threading: () => state.threading },
    heldMessage: () => state.held,
    readLedger,
    selectedChannelId: () => state.channel,
    channelStore: { current: () => canon, open: () => canon },
    doneState: () => done,
    hiddenEmpty: (m) => state.hidden.has(String(m.id)),
  });
  return { starts, state, canon, done, readLedger };
}

test("own messages start read by the server's own order, and only with the switch on", () => {
  const { starts, state } = makeStarts();
  assert.equal(starts.startsRead(message()), false, "nobody has said this one is his");
  state.choice = "me";
  assert.equal(starts.startsRead(message()), true);
  state.choice = "agent";
  assert.equal(starts.startsRead(message()), false, "who-is-who's choice comes first");
  state.choice = undefined; state.owner = true;
  assert.equal(starts.startsRead(message()), true);
  state.owner = false; state.self = true;
  assert.equal(starts.startsRead(message()), true);
  state.agents = new Set(["a1"]);
  assert.equal(starts.startsRead(message()), false, "the bridge's account named a coding agent does not count");
  state.on = false; state.agents = new Set();
  assert.equal(starts.startsRead(message()), false, "the switch off changes the start, nothing else");
  assert.equal(starts.startsRead(null), false);
});

test("noting a start draws it read in the store and Done marks, once", () => {
  const { starts, state, canon, done, readLedger } = makeStarts();
  state.self = true;
  starts.noteStartsRead([message(), message({ id: "m2", channel_id: "c2" })]);
  assert.deepEqual([...canon.dismissed], ["m1"], "only the channel on screen goes into its store");
  assert.deepEqual([...done.archived], ["m1"], "another channel's own message is seeded, not marked");
  assert.equal(readLedger.written("m2"), true, "its start is held as a write made here");
  assert.equal(readLedger.written("m1"), true, "the start is held as a write made here");
  canon.dismissed.clear(); done.archived.clear();
  starts.noteStartsRead([message()]);
  assert.deepEqual([...done.archived], [], "a message already written of is not started again");
});

test("still to do is not done, not noise and not hidden away", () => {
  const { starts, state, done } = makeStarts();
  assert.equal(starts.stillToDo(message()), true);
  done.archived.add("m1");
  assert.equal(starts.stillToDo(message()), false);
  assert.equal(starts.stillToDo(message(), new Set()), true, "another read state can be asked");
  state.hidden.add("m1");
  assert.equal(starts.stillToDo(message(), new Set()), false, "a hidden empty message is not to do");
});

test("`#1976 vibe-talk-client-perf`: a row's arrow and chip are read by reference, never walked for again", () => {
  const { replyArrowOf, threadRepliesChipOf, gutterPiece, idsOf } = CHANNEL;
  const node = (className, children = [], attrs = {}) => {
    const made = {
      className, children, attrs, parentNode: null,
      getAttribute: (name) => (name in attrs ? attrs[name] : null),
      removeChild(kid) { this.children = this.children.filter((held) => held !== kid); kid.parentNode = null; },
      replaceChildren(...kids) { this.children = kids; for (const kid of kids) kid.parentNode = this; },
    };
    for (const child of children) child.parentNode = made;
    return made;
  };
  // A row no walk may touch: any read of its children is the pass this removes.
  const unwalkable = (row) => Object.defineProperty(row, "children", {
    configurable: true,
    get() { throw new Error("the row was walked"); },
  });

  const arrow = node("reply-jump");
  const chip = node("thread-replies");
  const dressed = node("discord-message", [arrow, node("thread-reply-row", [chip])], { "data-reply-to": "m0" });
  dressed.replyArrowButton = arrow;
  dressed.threadRepliesChip = chip;
  unwalkable(dressed);
  assert.equal(replyArrowOf(dressed), arrow, "the builder's arrow, with no walk");
  assert.equal(threadRepliesChipOf(dressed), chip, "the builder's chip, with no walk");

  const plain = node("discord-message");
  plain.replyArrowButton = null;
  plain.threadRepliesChip = null;
  unwalkable(plain);
  assert.equal(replyArrowOf(plain), null, "a settled null is not walked for again");
  assert.equal(threadRepliesChipOf(plain), null, "nor a settled chipless row");

  const unanswered = node("discord-message");
  unwalkable(unanswered);
  assert.equal(replyArrowOf(unanswered), null, "no data-reply-to, no arrow could stand, no walk");
  assert.equal(unanswered.replyArrowButton, null, "and that is remembered");

  // A row no builder dressed is walked once, and the answer remembered.
  const manualArrow = node("reply-jump");
  const manualChip = node("thread-replies");
  const manual = node("discord-message", [node("meta"), manualArrow, node("thread-reply-row", [manualChip])],
    { "data-reply-to": "m0" });
  assert.equal(replyArrowOf(manual), manualArrow);
  assert.equal(threadRepliesChipOf(manual), manualChip);
  unwalkable(manual);
  assert.equal(replyArrowOf(manual), manualArrow, "the walk's answer stands");
  assert.equal(threadRepliesChipOf(manual), manualChip);

  // A reference taken out of the row is stale: settled again, never dressed off-page.
  const standingArrow = node("reply-jump");
  const standingChip = node("thread-replies");
  const stale = node("discord-message", [standingArrow, standingChip], { "data-reply-to": "m0" });
  stale.replyArrowButton = node("reply-jump");
  stale.threadRepliesChip = node("thread-replies");
  assert.equal(replyArrowOf(stale), standingArrow, "a detached arrow gives way to the one standing");
  assert.equal(threadRepliesChipOf(stale), standingChip, "and a detached chip likewise");

  // The gutter's pieces wear one class exactly; the pack triangle is not the X.
  const pack = node("reply-ungather unpack-pack");
  const bridge = node("reply-bridge");
  const gutter = node("discord-message", [pack, bridge]);
  gutterPiece(gutter, "reply-ungather", false, () => node("reply-ungather"));
  assert.deepEqual(gutter.children, [pack, bridge], "the pack triangle was not taken for the X");
  gutterPiece(gutter, "reply-bridge", false, () => node("reply-bridge"));
  assert.deepEqual(gutter.children, [pack], "the bridge itself goes");
  gutterPiece(gutter, "reply-bridge", true, () => bridge);
  assert.deepEqual(gutter.children, [bridge, pack], "and stands again at the head");
  // `#1976`: settled pieces, the standing bridge and the absent X alike, are not walked for again.
  unwalkable(gutter);
  gutterPiece(gutter, "reply-bridge", true, () => node("reply-bridge"));
  gutterPiece(gutter, "reply-ungather", false, () => node("reply-ungather"));

  // The ids are the attribute's, split once per string it stands under.
  const grouped = node("discord-message", [], { "data-ids": "m1 m2" });
  assert.deepEqual(idsOf(grouped), ["m1", "m2"]);
  assert.equal(idsOf(grouped), idsOf(grouped), "the same split, not a new one per ask");
  grouped.attrs["data-ids"] = "m3";
  assert.deepEqual(idsOf(grouped), ["m3"], "a regrouped row asks under its new attribute");
  assert.deepEqual(idsOf(null), []);
});

test("`#3363 vibe-talk-reply-bridges`: consecutive replies to one message share a bridge, and nothing else does", () => {
  const { replyArrowPlaces } = CHANNEL;
  // Rows as the pass reads them: ids, the reply pointer, whether an arrow
  // stands in the gutter, and the marks a filter or a seam leaves.
  const row = (id, extra = {}) => {
    const attrs = { "data-id": id, "data-ids": extra.ids || id, ...(extra.attrs || {}) };
    if (extra.to) attrs["data-reply-to"] = extra.to;
    const made = {
      className: extra.hidden ? "discord-message search-hidden" : "discord-message",
      hidden: Boolean(extra.gone), children: [], parentNode: null,
      getAttribute: (name) => (name in attrs ? attrs[name] : null),
      hasAttribute: (name) => name in attrs,
    };
    // An arrow stands wherever a pointer does, unless the case says it doesn't.
    made.replyArrowButton = extra.to && !extra.arrowless
      ? { className: "reply-jump", parentNode: made } : null;
    return made;
  };
  const places = (rows, stacked = []) => {
    const found = replyArrowPlaces(rows, new Set(stacked));
    return rows.map((one) => {
      const place = found.get(one);
      return place ? [one.getAttribute("data-id"), place.adjacent ? "adjacent" : "disconnected", place.run] : null;
    }).filter(Boolean);
  };

  // The parent directly above: one adjacent bridge, every member adjacent,
  // so the circle's pass joins them to the parent together.
  assert.deepEqual(places([
    row("p"), row("a", { to: "p" }), row("b", { to: "p" }), row("c", { to: "p" }), row("z"),
  ]), [["a", "adjacent", "first"], ["b", "adjacent", "middle"], ["c", "adjacent", "last"]]);
  // The parent further up, hidden, or above the loaded stretch entirely:
  // the same run, disconnected, pointing at nothing drawn.
  assert.deepEqual(places([
    row("p"), row("x"), row("a", { to: "p" }), row("b", { to: "p" }),
  ]), [["a", "disconnected", "first"], ["b", "disconnected", "last"]],
  "replies separated from their parent in All didn't bridge");
  assert.deepEqual(places([
    row("p", { hidden: true }), row("a", { to: "p" }), row("b", { to: "p" }),
  ]), [["a", "disconnected", "first"], ["b", "disconnected", "last"]], "a hidden parent was met");
  assert.deepEqual(places([row("a", { to: "p" }), row("b", { to: "p" })]),
    [["a", "disconnected", "first"], ["b", "disconnected", "last"]],
    "a run at the head of the loaded stretch, its parent unloaded, didn't bridge");
  // A combined row above holds the parent as a constituent.
  assert.deepEqual(places([
    row("p", { ids: "p q" }), row("a", { to: "q" }), row("b", { to: "q" }),
  ]), [["a", "adjacent", "first"], ["b", "adjacent", "last"]]);

  // What breaks a run: a message between, a reply to something else, a seam
  // with no ids, a gap seam's unloaded stretch, a collapsed read run's line,
  // a gathered row, and a row with no arrow in its gutter.
  assert.deepEqual(places([
    row("a", { to: "p" }), row("x"), row("b", { to: "p" }),
  ]), [["a", "disconnected", null], ["b", "disconnected", null]], "a message between didn't break the run");
  assert.deepEqual(places([
    row("a", { to: "p" }), row("b", { to: "q" }), row("c", { to: "p" }), row("d", { to: "p" }),
  ]), [["a", "disconnected", null], ["b", "disconnected", null],
    ["c", "disconnected", "first"], ["d", "disconnected", "last"]],
  "mixed replies bridged across another conversation");
  const seam = row("", { ids: "" });
  assert.deepEqual(places([row("a", { to: "p" }), seam, row("b", { to: "p" })]),
    [["a", "disconnected", null], ["b", "disconnected", null]]);
  const island = row("", { ids: "", attrs: { "data-island-gap": "true" } });
  assert.deepEqual(places([row("a", { to: "p" }), island, row("b", { to: "p" }), row("c", { to: "p" })]),
    [["a", "disconnected", null], ["b", "disconnected", "first"], ["c", "disconnected", "last"]],
    "a bridge crossed messages that aren't loaded");
  // A search's unmatched line is only room above a row: what it hides was
  // already skipped, and the adjacent arrow has always crossed it.
  assert.deepEqual(places([
    row("p"), row("a", { to: "p", attrs: { "data-seam": "gap" } }), row("b", { to: "p" }),
  ]), [["a", "adjacent", "first"], ["b", "adjacent", "last"]]);
  assert.deepEqual(places([
    row("a", { to: "p" }), row("r", { to: "p", attrs: { "data-read-run": "head" } }), row("b", { to: "p" }),
  ]).filter(([id]) => id !== "r"), [["a", "disconnected", null], ["b", "disconnected", null]],
  "a collapsed read run's line joined a bridge");
  const gathered = row("g", { to: "p" });
  assert.deepEqual(places([row("a", { to: "p" }), gathered, row("b", { to: "p" })], [gathered])
    .filter(([id]) => id !== "g"), [["a", "disconnected", null], ["b", "disconnected", null]],
  "a gathered row grew a second bridge");
  assert.deepEqual(places([
    row("a", { to: "p" }), row("n", { to: "p", arrowless: true }), row("b", { to: "p" }),
  ]), [["a", "disconnected", null], ["b", "disconnected", null]]);

  // The parent in the run — a combined row holding it, or a cycle: that row
  // breaks the run, and the replies below meet it as their parent instead.
  assert.deepEqual(places([
    row("a", { to: "p" }), row("m", { ids: "m p", to: "p" }), row("b", { to: "p" }), row("c", { to: "p" }),
  ]), [["a", "disconnected", null], ["m", "disconnected", null],
    ["b", "adjacent", "first"], ["c", "adjacent", "last"]]);
  assert.deepEqual(places([row("a", { to: "a" }), row("b", { to: "a" }), row("c", { to: "a" })]),
    [["a", "disconnected", null], ["b", "adjacent", "first"], ["c", "adjacent", "last"]],
    "a message answering itself joined its own replies");

  // What isn't shown neither joins nor breaks: search-hidden rows and a
  // collapsed run's hidden members leave their neighbours consecutive, and
  // a hidden reply keeps a style of its own rather than a place in the run.
  assert.deepEqual(places([
    row("p"), row("a", { to: "p" }), row("x", { hidden: true }),
    row("h", { to: "p", gone: true, attrs: { "data-read-run": "member" } }), row("b", { to: "p" }),
  ]), [["a", "adjacent", "first"], ["h", "disconnected", null], ["b", "adjacent", "last"]]);
  // Folds are only height, so folded and open rows run together; a day's
  // rule between members is only room, unlike a gap.
  assert.deepEqual(places([
    row("a", { to: "p", attrs: { "data-collapsed": "true" } }),
    row("b", { to: "p", attrs: { "data-collapsed": "false", "data-seam": "day" } }),
    row("c", { to: "p", attrs: { "data-bookmark": "above" } }),
  ]), [["a", "disconnected", "first"], ["b", "disconnected", "middle"], ["c", "disconnected", "last"]]);
});
